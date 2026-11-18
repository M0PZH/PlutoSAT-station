/* PlutoSAT RADE V1 streaming wrapper: speech <-> RADE modem audio, for the
   browser (WebAssembly) and the host reference build.

   It is rade_c's rade_tx_wav.c / rade_rx_wav.c turned into push-style
   streams with a rational resampler on each side, so the caller deals in
   its own audio rates:

     TX  speech (any rate, float +-1) -> LPCNet features (16 kHz, 10 ms)
         -> rade_tx (120 ms modem frames) -> real modem audio (8 kHz,
         Re{IQ} * 0.5, i.e. rade_tx_wav's int16 scaling as float)
         -> resampled to the caller's modem rate.
     RX  real modem audio (any rate, float +-1, e.g. an SSB receiver's
         audio) -> 8 kHz -> rade_rx (x4: rade_rx_wav's real-input scaling)
         -> features -> FARGAN (16 kHz) -> resampled to the speech rate.

   Rates must be 8000 * k / m with small k, m (8, 12, 16, 24, 44.1 is not
   supported, 48 kHz are). Every function returns how many samples it wrote
   into the stream's output buffer (radew_*_out), valid until the next call. */

#include "config.h"
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include "rade_api.h"
#include "rade_dsp.h"
#include "lpcnet.h"
#include "fargan.h"
#include "rade_wasm.h"

#if defined(__wasm__)
#define EXPORT __attribute__((visibility("default")))
#else
#define EXPORT
#endif

/* ---------------------------------------------------------------- resampler */

/* Polyphase rational resampler (up L, down M), windowed-sinc (Kaiser)
   prototype at L * fs_in with its cutoff at 0.45 * min(fs_in, fs_out). */
#define RS_TAPS_PER_PHASE 32

typedef struct {
    int L, M;
    int phase;           /* output position, in units of 1/L input samples, mod L */
    int ntaps;           /* RS_TAPS_PER_PHASE */
    float *h;            /* L phases x ntaps, h[p * ntaps + k] */
    float *hist;         /* last ntaps inputs, newest last */
    int pos;             /* next input index relative to the history window */
} resamp;

static int gcd(int a, int b) { while (b) { int t = a % b; a = b; b = t; } return a; }

static double bessel_i0(double x)
{
    double s = 1.0, t = 1.0;
    for (int k = 1; k < 40; k++) { t *= (x / (2.0 * k)) * (x / (2.0 * k)); s += t; }
    return s;
}

static int resamp_init(resamp *r, int fs_in, int fs_out)
{
    int g = gcd(fs_in, fs_out);
    memset(r, 0, sizeof *r);
    r->L = fs_out / g;
    r->M = fs_in / g;
    if (r->L > 64 || r->M > 64) return -1;
    r->ntaps = RS_TAPS_PER_PHASE;
    if (r->L == 1 && r->M == 1) return 0;
    int n = r->L * r->ntaps;
    r->h = calloc((size_t)n, sizeof(float));
    r->hist = calloc((size_t)r->ntaps, sizeof(float));
    if (!r->h || !r->hist) return -1;
    double fmin = fs_in < fs_out ? fs_in : fs_out;
    double fc = 0.45 * fmin / ((double)fs_in * r->L);   /* cycles per prototype sample */
    double beta = 8.0, i0b = bessel_i0(beta), c = (n - 1) / 2.0;
    for (int i = 0; i < n; i++) {
        double t = i - c;
        double sinc = t == 0.0 ? 2.0 * fc : sin(2.0 * M_PI * fc * t) / (M_PI * t);
        double w = (2.0 * i) / (n - 1) - 1.0;
        double v = sinc * bessel_i0(beta * sqrt(1.0 - w * w)) / i0b * r->L;
        /* polyphase: phase p uses taps p, p + L, p + 2L, ... */
        r->h[(i % r->L) * r->ntaps + i / r->L] = (float)v;
    }
    return 0;
}

static void resamp_free(resamp *r) { free(r->h); free(r->hist); r->h = r->hist = NULL; }

/* Upper bound of the outputs for n inputs. */
static int resamp_max_out(const resamp *r, int n) { return (int)(((long long)n * r->L) / r->M) + 2; }

/* Resample n inputs into out[]; returns the number of outputs. */
static int resamp_run(resamp *r, const float *in, int n, float *out)
{
    if (r->L == 1 && r->M == 1) { memmove(out, in, (size_t)n * sizeof(float)); return n; }
    int nt = r->ntaps, nout = 0;
    for (int i = 0; i < n; i++) {
        memmove(r->hist, r->hist + 1, (size_t)(nt - 1) * sizeof(float));
        r->hist[nt - 1] = in[i];
        /* outputs whose time falls in [i, i+1) input samples: phase < L */
        while (r->phase < r->L) {
            const float *h = r->h + r->phase * nt;
            float acc = 0.0f;
            for (int k = 0; k < nt; k++) acc += h[k] * r->hist[nt - 1 - k];
            out[nout++] = acc;
            r->phase += r->M;
        }
        r->phase -= r->L;
    }
    return nout;
}

/* ---------------------------------------------------------------- buffers */

typedef struct { float *p; int cap; } fbuf;

static int fbuf_reserve(fbuf *b, int n)
{
    if (n <= b->cap) return 0;
    int cap = b->cap ? b->cap : 1024;
    while (cap < n) cap *= 2;
    float *p = realloc(b->p, (size_t)cap * sizeof(float));
    if (!p) return -1;
    b->p = p;
    b->cap = cap;
    return 0;
}

/* ---------------------------------------------------------------- TX */

struct radew_tx {
    struct rade *r;
    LPCNetEncState *enc;
    resamp in_rs, out_rs;
    int frames_per_mf, n_features, n_tx, n_eoo;
    float pcm[LPCNET_FRAME_SIZE];   /* 16 kHz speech waiting for a whole 10 ms frame */
    int npcm;
    float *features;
    int nfeat;                      /* feature frames buffered */
    RADE_COMP *iq;
    fbuf s16k, m8k, out;
    long long frames;               /* modem frames sent */
    int log_features;               /* tests: keep every feature frame sent */
    fbuf flog;
    int nflog;
};

static int log_append(fbuf *b, int *n, const float *f, int count)
{
    if (fbuf_reserve(b, *n + count)) return -1;
    memcpy(b->p + *n, f, (size_t)count * sizeof(float));
    *n += count;
    return 0;
}

static int tx_modem(radew_tx *t, const RADE_COMP *iq, int n, int *nout)
{
    if (fbuf_reserve(&t->m8k, n) || fbuf_reserve(&t->out, *nout + resamp_max_out(&t->out_rs, n))) return -1;
    for (int i = 0; i < n; i++) t->m8k.p[i] = iq[i].real * (RADE_INT16_SCALE / 32768.0f);
    *nout += resamp_run(&t->out_rs, t->m8k.p, n, t->out.p + *nout);
    return 0;
}

EXPORT void radew_tx_free(radew_tx *t)
{
    if (!t) return;
    if (t->r) rade_close(t->r);
    if (t->enc) lpcnet_encoder_destroy(t->enc);
    resamp_free(&t->in_rs);
    resamp_free(&t->out_rs);
    free(t->features); free(t->iq);
    free(t->s16k.p); free(t->m8k.p); free(t->out.p); free(t->flog.p);
    free(t);
}

/* speech_rate: rate of the speech pushed in; modem_rate: rate of the modem
   audio given out. */
EXPORT radew_tx *radew_tx_new(int speech_rate, int modem_rate)
{
    radew_tx *t = calloc(1, sizeof *t);
    if (!t) return NULL;
    rade_initialize();
    t->r = rade_open("", RADE_VERBOSE_0);
    t->enc = lpcnet_encoder_create();
    if (!t->r || !t->enc || resamp_init(&t->in_rs, speech_rate, RADE_FS_SPEECH)
        || resamp_init(&t->out_rs, RADE_FS, modem_rate)) { radew_tx_free(t); return NULL; }
    t->n_features = rade_n_features_in_out(t->r);
    t->frames_per_mf = t->n_features / RADE_NB_TOTAL_FEATURES;
    t->n_tx = rade_n_tx_out(t->r);
    t->n_eoo = rade_n_tx_eoo_out(t->r);
    t->features = calloc((size_t)t->n_features, sizeof(float));
    t->iq = calloc((size_t)(t->n_tx > t->n_eoo ? t->n_tx : t->n_eoo), sizeof(RADE_COMP));
    if (!t->features || !t->iq) { radew_tx_free(t); return NULL; }
    return t;
}

EXPORT float *radew_tx_out(radew_tx *t) { return t->out.p; }

/* Push n speech samples; returns the modem samples now in radew_tx_out(). */
EXPORT int radew_tx_push(radew_tx *t, const float *speech, int n)
{
    int nout = 0;
    if (fbuf_reserve(&t->s16k, resamp_max_out(&t->in_rs, n))) return -1;
    int n16 = resamp_run(&t->in_rs, speech, n, t->s16k.p);
    for (int i = 0; i < n16; i++) {
        t->pcm[t->npcm++] = t->s16k.p[i];
        if (t->npcm < LPCNET_FRAME_SIZE) continue;
        t->npcm = 0;
        /* float -> int16 as rade_tx_wav.c does */
        opus_int16 pcm[LPCNET_FRAME_SIZE];
        for (int k = 0; k < LPCNET_FRAME_SIZE; k++) {
            float v = t->pcm[k] * 32768.0f;
            if (v > 32767.0f) v = 32767.0f;
            if (v < -32767.0f) v = -32767.0f;
            pcm[k] = (opus_int16)floor(0.5 + (double)v);
        }
        lpcnet_compute_single_frame_features(t->enc, pcm, &t->features[t->nfeat * RADE_NB_TOTAL_FEATURES], 0);
        if (++t->nfeat < t->frames_per_mf) continue;
        t->nfeat = 0;
        if (t->log_features && log_append(&t->flog, &t->nflog, t->features, t->n_features)) return -1;
        int nm = rade_tx(t->r, t->iq, t->features);
        if (tx_modem(t, t->iq, nm, &nout)) return -1;
        t->frames++;
    }
    return nout;
}

/* End of over: the partial modem frame (zero-padded) and the EOO frame.
   The stream can be used again afterwards. */
EXPORT int radew_tx_end(radew_tx *t)
{
    int nout = 0;
    if (t->nfeat > 0) {
        memset(&t->features[t->nfeat * RADE_NB_TOTAL_FEATURES], 0,
               (size_t)(t->frames_per_mf - t->nfeat) * RADE_NB_TOTAL_FEATURES * sizeof(float));
        if (t->log_features && log_append(&t->flog, &t->nflog, t->features, t->n_features)) return -1;
        int nm = rade_tx(t->r, t->iq, t->features);
        if (tx_modem(t, t->iq, nm, &nout)) return -1;
        t->nfeat = 0;
        t->frames++;
    }
    int ne = rade_tx_eoo(t->r, t->iq);
    if (tx_modem(t, t->iq, ne, &nout)) return -1;
    t->npcm = 0;
    return nout;
}

/* Tests: keep every feature vector encoded (36 floats per 10 ms frame). */
EXPORT void radew_tx_log_features(radew_tx *t, int on) { t->log_features = on; }
EXPORT float *radew_tx_logged(radew_tx *t) { return t->flog.p; }
EXPORT int radew_tx_n_logged(radew_tx *t) { return t->nflog; }

/* V1 EOO payload: rade_n_eoo_bits() soft bits (+-1) sent in the next EOO. */
EXPORT int radew_tx_n_eoo_bits(radew_tx *t) { return rade_n_eoo_bits(t->r); }
EXPORT void radew_tx_set_eoo_bits(radew_tx *t, float *bits) { rade_tx_set_eoo_bits(t->r, bits); }

/* ---------------------------------------------------------------- RX */

struct radew_rx {
    struct rade *r;
    FARGANState *fargan;
    resamp in_rs, out_rs;
    int nin_max, n_features, n_eoo_bits;
    RADE_COMP *rx;                  /* 8 kHz modem samples waiting for rade_nin() */
    int nrx;
    float *feat, *eoo;
    float cont[5 * NB_TOTAL_FEATURES];
    int ncont, fargan_ready, was_sync;
    fbuf m8k, s16k, out;
    /* status */
    int eoo_count, has_eoo, frames_valid;
    float snr, foff;
    int log_features;
    fbuf flog;
    int nflog;
};

EXPORT void radew_rx_free(radew_rx *x)
{
    if (!x) return;
    if (x->r) rade_close(x->r);
    free(x->fargan);
    resamp_free(&x->in_rs);
    resamp_free(&x->out_rs);
    free(x->rx); free(x->feat); free(x->eoo);
    free(x->m8k.p); free(x->s16k.p); free(x->out.p); free(x->flog.p);
    free(x);
}

EXPORT radew_rx *radew_rx_new(int modem_rate, int speech_rate)
{
    radew_rx *x = calloc(1, sizeof *x);
    if (!x) return NULL;
    rade_initialize();
    x->r = rade_open("", RADE_VERBOSE_0);
    x->fargan = calloc(1, sizeof *x->fargan);
    if (!x->r || !x->fargan || resamp_init(&x->in_rs, modem_rate, RADE_FS)
        || resamp_init(&x->out_rs, RADE_FS_SPEECH, speech_rate)) { radew_rx_free(x); return NULL; }
    x->nin_max = rade_nin_max(x->r);
    x->n_features = rade_n_features_in_out(x->r);
    x->n_eoo_bits = rade_n_eoo_bits(x->r);
    x->rx = calloc((size_t)x->nin_max, sizeof(RADE_COMP));
    x->feat = calloc((size_t)x->n_features, sizeof(float));
    x->eoo = calloc((size_t)(x->n_eoo_bits ? x->n_eoo_bits : 1), sizeof(float));
    if (!x->rx || !x->feat || !x->eoo) { radew_rx_free(x); return NULL; }
    fargan_init(x->fargan);
    return x;
}

EXPORT float *radew_rx_out(radew_rx *x) { return x->out.p; }

/* One 10 ms feature frame to FARGAN; appends 160 samples at 16 kHz. */
static void rx_synth(radew_rx *x, const float *feat, int *n16)
{
    if (!x->fargan_ready) {
        /* fargan_cont() warm-up on the first 5 frames, as rade_rx_wav.c */
        memcpy(&x->cont[x->ncont * NB_TOTAL_FEATURES], feat, NB_TOTAL_FEATURES * sizeof(float));
        if (++x->ncont < 5) return;
        float packed[5 * NB_FEATURES];
        for (int i = 0; i < 5; i++)
            memcpy(&packed[i * NB_FEATURES], &x->cont[i * NB_TOTAL_FEATURES], NB_FEATURES * sizeof(float));
        float zeros[FARGAN_CONT_SAMPLES];
        memset(zeros, 0, sizeof zeros);
        fargan_cont(x->fargan, zeros, packed);
        x->fargan_ready = 1;
        return;
    }
    fargan_synthesize(x->fargan, &x->s16k.p[*n16], feat);
    *n16 += LPCNET_FRAME_SIZE;
}

/* Push n modem samples; returns the speech samples now in radew_rx_out(). */
EXPORT int radew_rx_push(radew_rx *x, const float *modem, int n)
{
    if (fbuf_reserve(&x->m8k, resamp_max_out(&x->in_rs, n))) return -1;
    int n8 = resamp_run(&x->in_rs, modem, n, x->m8k.p);
    int n16 = 0;
    x->has_eoo = 0;
    for (int i = 0; i < n8; i++) {
        /* real input: x 2 / RADE_INT16_SCALE on int16, i.e. x 4 on float */
        x->rx[x->nrx].real = x->m8k.p[i] * (2.0f * 32768.0f / RADE_INT16_SCALE);
        x->rx[x->nrx].imag = 0.0f;
        if (++x->nrx < rade_nin(x->r)) continue;
        x->nrx = 0;
        int has_eoo = 0;
        int nf = rade_rx(x->r, x->feat, &has_eoo, x->eoo, x->rx);
        if (has_eoo) { x->eoo_count++; x->has_eoo = 1; }
        int sync = rade_sync(x->r);
        if (sync) { x->snr = rade_snrdB_3k_est(x->r); x->foff = rade_freq_offset(x->r); }
        if (sync && !x->was_sync) {
            /* a new over: warm FARGAN up again */
            fargan_init(x->fargan);
            x->fargan_ready = 0;
            x->ncont = 0;
        }
        x->was_sync = sync;
        if (nf > 0) {
            x->frames_valid++;
            if (x->log_features && log_append(&x->flog, &x->nflog, x->feat, nf)) return -1;
            if (fbuf_reserve(&x->s16k, n16 + nf / RADE_NB_TOTAL_FEATURES * LPCNET_FRAME_SIZE)) return -1;
            for (int f = 0; f < nf / RADE_NB_TOTAL_FEATURES; f++) rx_synth(x, &x->feat[f * RADE_NB_TOTAL_FEATURES], &n16);
        }
    }
    if (fbuf_reserve(&x->out, resamp_max_out(&x->out_rs, n16))) return -1;
    return resamp_run(&x->out_rs, x->s16k.p, n16, x->out.p);
}

EXPORT int radew_rx_sync(radew_rx *x) { return rade_sync(x->r); }
EXPORT float radew_rx_snr(radew_rx *x) { return x->snr; }
EXPORT float radew_rx_freq_offset(radew_rx *x) { return x->foff; }
EXPORT int radew_rx_eoo_count(radew_rx *x) { return x->eoo_count; }
/* The EOO soft bits of the last end of over (radew_rx_n_eoo_bits of them). */
EXPORT int radew_rx_n_eoo_bits(radew_rx *x) { return x->n_eoo_bits; }
EXPORT float *radew_rx_eoo_bits(radew_rx *x) { return x->eoo; }
/* Tests: keep every feature vector decoded (36 floats per 10 ms frame). */
EXPORT void radew_rx_log_features(radew_rx *x, int on) { x->log_features = on; }
EXPORT float *radew_rx_logged(radew_rx *x) { return x->flog.p; }
EXPORT int radew_rx_n_logged(radew_rx *x) { return x->nflog; }
EXPORT int radew_rx_frames_valid(radew_rx *x) { return x->frames_valid; }
