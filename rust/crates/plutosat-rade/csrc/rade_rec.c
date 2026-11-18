/* PlutoSAT RADE V1 recorder primitives: rade_c's receiver (rade_rx.c,
   rade_rx_process) split at the latents.

   rade_rx_process does, per modem frame (120 ms, 960 samples at 8 kHz):
     1. input band-pass filter;
     2. search / candidate: pilot correlation over +-50 Hz (rade_acq);
        sync: timing and frequency refinement, pilot check, timing slips;
     3. sync: frequency correction and OFDM demodulation with pilot EQ
        (rade_ofdm_demod_frame) -> 3 latent vectors of 80 floats + SNR;
     4. sync, not EOO: the RADE decoder network (rade_core_decoder) on each
        latent vector -> 4 feature frames each; its 21st output is an aux
        "unique word" symbol, and more than 7 UW errors in a second of
        sync drop the sync (rade_rx_sum_uw_errors / uw_fail);
     5. EOO frame: rade_ofdm_demod_eoo -> 180 soft bits;
     6. the state machine: search -> candidate (pilots found) -> sync after
        4 consistent candidates; sync is lost after 3 s without valid
        pilots, at an EOO, or on uw_fail.

   The front end here is steps 1-3, 5 and 6 without the uw_fail exit (the
   only part that needs the network): raderec_fe_process is rade_rx_process
   with step 4 and the verbose output taken out. The UW check moves to the
   back end (raderec_dec_frame returns the errors; the caller applies the
   rule). The back end is step 4 plus FARGAN, as rade_rx_wav.c / rade_wasm.c
   drive it.

   Copyright (C) 2024 David Rowe (rade_rx.c, BSD-2-Clause); the changes
   for PlutoSAT under the same licence. */

#include "config.h"
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include "rade_rx.h"
#include "rade_tx.h"
#include "rade_dec_data.h"
#include "lpcnet.h"
#include "fargan.h"
#include "rade_rec.h"

/* Front-end history for raderec_fe_backfill: 3 s of filtered input. */
#define HIST (3 * RADE_FS + RADE_RX_BUF_SIZE)

/* rade_c's copy of kiss_fft (src/kiss_fft.c; unscaled transforms). */
#include "kiss_fft.h"
typedef kiss_fft_cpx plutosat_cpx;

struct raderec_fe {
    rade_rx_state rx;
    long long total;          /* input samples consumed */
    RADE_COMP *hist;          /* filtered input, hist[abs % HIST] */
    int dt_cached;            /* acq.Dt2 holds the last search's second-pilot correlations */
    kiss_fft_cfg fft, ifft;   /* fast correlation (corr_pilots) */
    plutosat_cpx *H, *fy, *fY, *fc;
};

/* FFT length of the coarse search's fast correlation: >= Nmf + 2 M - 1. */
#define CORR_N 2048

/* The coarse search's correlations D[t][k] = sum_n conj(rx[base + t + n])
   p_w[k][n], t < Nmf, every frequency offset k, as rade_c computes them
   directly (Nmf x 40 x M complex MACs, about 6 M per call: 1.2 x real time
   of an A9 core alone), here by fast convolution: one forward and 40
   inverse FFTs of 2048 (the same values to float rounding). */
static void corr_pilots(raderec_fe *f, const RADE_COMP *rx, int base, RADE_COMP D[RADE_NMF][RADE_ACQ_NFREQ])
{
    const rade_acq *acq = &f->rx.acq;
    const int M = acq->m, Nmf = acq->nmf, nf = acq->n_fcoarse;
    plutosat_cpx *y = f->fy, *Y = f->fY, *c = f->fc;
    for (int m = 0; m < CORR_N; m++) {
        if (m < Nmf + M) { y[m].r = rx[base + m].real; y[m].i = -rx[base + m].imag; }
        else y[m].r = y[m].i = 0.0f;
    }
    kiss_fft(f->fft, y, Y);
    for (int k = 0; k < nf; k++) {
        const plutosat_cpx *H = &f->H[k * CORR_N];
        for (int m = 0; m < CORR_N; m++) {
            y[m].r = Y[m].r * H[m].r - Y[m].i * H[m].i;
            y[m].i = Y[m].r * H[m].i + Y[m].i * H[m].r;
        }
        kiss_fft(f->ifft, y, c);
        for (int t = 0; t < Nmf; t++) { D[t][k].real = c[t + M - 1].r; D[t][k].imag = c[t + M - 1].i; }
    }
}

/* The transforms of the time-reversed frequency-shifted pilots, / N (the
   inverse transform's scale). */
static int corr_init(raderec_fe *f)
{
    const rade_acq *acq = &f->rx.acq;
    const int M = acq->m, nf = acq->n_fcoarse;
    f->fft = kiss_fft_alloc(CORR_N, 0, NULL, NULL);
    f->ifft = kiss_fft_alloc(CORR_N, 1, NULL, NULL);
    f->H = malloc(sizeof(plutosat_cpx) * CORR_N * RADE_ACQ_NFREQ);
    f->fy = malloc(sizeof(plutosat_cpx) * CORR_N);
    f->fY = malloc(sizeof(plutosat_cpx) * CORR_N);
    f->fc = malloc(sizeof(plutosat_cpx) * CORR_N);
    if (!f->fft || !f->ifft || !f->H || !f->fy || !f->fY || !f->fc) return -1;
    for (int k = 0; k < nf; k++) {
        for (int m = 0; m < CORR_N; m++) {
            if (m < M) { f->fy[m].r = acq->p_w[k][M - 1 - m].real; f->fy[m].i = acq->p_w[k][M - 1 - m].imag; }
            else f->fy[m].r = f->fy[m].i = 0.0f;
        }
        kiss_fft(f->fft, f->fy, &f->H[k * CORR_N]);
        for (int m = 0; m < CORR_N; m++) { f->H[k * CORR_N + m].r /= CORR_N; f->H[k * CORR_N + m].i /= CORR_N; }
    }
    return 0;
}

/* rade_acq_detect_pilots with a cache: in search the buffer moves on by
   exactly one modem frame per step, so this step's first-pilot correlation
   Dt1[t] (over rx[t..]) is the last step's Dt2[t] (over the old
   rx[t + Nmf..]): the same inputs, half the work. The correlations are
   corr_pilots' (fast convolution); the rest is rade_c's code. */
static int fe_detect_pilots(raderec_fe *f, const RADE_COMP *rx, int *tmax, float *fmax)
{
    rade_acq *acq = &f->rx.acq;
    const int M = acq->m, Nmf = acq->nmf, nf = acq->n_fcoarse;
    (void)M;
    if (f->dt_cached) memcpy(acq->Dt1, acq->Dt2, sizeof acq->Dt1);
    else corr_pilots(f, rx, 0, acq->Dt1);
    corr_pilots(f, rx, Nmf, acq->Dt2);
    float Dtmax12 = 0.0f, f_max = 0.0f, sum1 = 0.0f, sum2 = 0.0f;
    int f_ind_max = 0, t_max = 0, count = 0;
    for (int t = 0; t < Nmf; t++) {
        for (int k = 0; k < nf; k++) {
            float abs1 = rade_cabs(acq->Dt1[t][k]), abs2 = rade_cabs(acq->Dt2[t][k]), Dt12 = abs1 + abs2;
            if (Dt12 > Dtmax12) { Dtmax12 = Dt12; f_ind_max = k; f_max = acq->fcoarse_range[k]; t_max = t; }
            sum1 += abs1;
            sum2 += abs2;
            count++;
        }
    }
    float sigma_r = ((sum1 / count) / sqrtf(M_PI / 2.0f) + (sum2 / count) / sqrtf(M_PI / 2.0f)) / 2.0f;
    acq->Dthresh = 2.0f * sigma_r * sqrtf(-logf(acq->Pacq_error1 / 5.0f));
    acq->Dtmax12 = Dtmax12;
    acq->f_ind_max = f_ind_max;
    *tmax = t_max;
    *fmax = f_max;
    f->dt_cached = 1;
    return (Dtmax12 > acq->Dthresh) ? 1 : 0;
}

raderec_fe *raderec_fe_new(void)
{
    raderec_fe *f = calloc(1, sizeof *f);
    if (!f) return NULL;
    f->hist = calloc(HIST, sizeof(RADE_COMP));
    if (!f->hist || rade_rx_init(&f->rx, NULL, 3, 1, 1) != 0 || corr_init(f) != 0) { raderec_fe_free(f); return NULL; }
    f->rx.verbose = 0;
    return f;
}

void raderec_fe_free(raderec_fe *f)
{
    if (!f) return;
    free(f->hist);
    free(f->fft); free(f->ifft);
    free(f->H); free(f->fy); free(f->fY); free(f->fc);
    free(f);
}

void raderec_fe_reset(raderec_fe *f)
{
    rade_rx_reset(&f->rx);
    f->total = 0;
    f->dt_cached = 0;
    memset(f->hist, 0, HIST * sizeof(RADE_COMP));
}

int raderec_fe_nin(raderec_fe *f) { return f->rx.nin; }
long long raderec_fe_total(raderec_fe *f) { return f->total; }

/* Frequency-correct the Nmf + M + Ncp samples from buf[tmax - Ncp] (phase
   continued from *phase) into out. */
static void freq_correct(const RADE_COMP *buf, int tmax, float fmax, RADE_COMP *phase, RADE_COMP *out)
{
    float w = 2.0f * M_PI * fmax / (float)RADE_FS;
    RADE_COMP ph = *phase;
    for (int n = 0; n < RADE_NMF + RADE_M + RADE_NCP; n++) {
        ph = rade_cmul(*phase, rade_cexp(-w * (n + 1)));
        out[n] = rade_cmul(buf[tmax - RADE_NCP + n], ph);
    }
    float mag = rade_cabs(ph);
    *phase = rade_cscale(ph, 1.0f / mag);
}

int raderec_fe_process(raderec_fe *f, const float *iq, raderec_frame *out)
{
    rade_rx_state *rx = &f->rx;
    const int M = RADE_M, Ncp = RADE_NCP, Nmf = RADE_NMF;
    int nin = rx->nin;
    RADE_COMP x[RADE_NMF + RADE_M];
    RADE_COMP xf[RADE_NMF + RADE_M];
    memcpy(x, iq, sizeof(RADE_COMP) * (size_t)nin);
    rade_bpf_process(&rx->bpf, xf, x, nin);
    int h = (int)(f->total % HIST);
    for (int i = 0; i < nin; i++) { f->hist[h] = xf[i]; if (++h == HIST) h = 0; }
    f->total += nin;

    const int buf_size = RADE_RX_BUF_SIZE;
    memmove(rx->rx_buf, &rx->rx_buf[nin], sizeof(RADE_COMP) * (size_t)(buf_size - nin));
    memcpy(&rx->rx_buf[buf_size - nin], xf, sizeof(RADE_COMP) * (size_t)nin);

    int candidate = 0, endofover = 0, flags = 0;
    out->flags = 0;
    out->pilots_ok = 0;

    if (rx->state == RADE_STATE_SEARCH || rx->state == RADE_STATE_CANDIDATE) {
        if (nin != Nmf) f->dt_cached = 0;
        candidate = fe_detect_pilots(f, rx->rx_buf, &rx->tmax, &rx->fmax);
    } else {
        f->dt_cached = 0;   /* check_pilots writes into Dt1 / Dt2 */
        float fmax_hat = rx->fmax;
        int tfs = (rx->tmax > 8) ? (rx->tmax - 8) : 0;
        rade_acq_refine(&rx->acq, rx->rx_buf, &rx->tmax, &fmax_hat, tfs, rx->tmax + 8,
                        rx->fmax - 1.0f, rx->fmax + 1.0f, 0.1f);
        rx->fmax = 0.9f * rx->fmax + 0.1f * fmax_hat;
        rade_acq_check_pilots(&rx->acq, rx->rx_buf, rx->tmax, rx->fmax, &candidate, &endofover);
        rx->nin = Nmf;
        if (rx->tmax >= Nmf - M) { rx->nin = Nmf + M; rx->tmax -= M; }
        if (rx->tmax < M) { rx->nin = Nmf - M; rx->tmax += M; }
        rx->synced_count++;

        RADE_COMP rc[RADE_NMF + RADE_M + RADE_NCP];
        freq_correct(rx->rx_buf, rx->tmax, rx->fmax, &rx->rx_phase, rc);
        float snr_est = 0.0f;
        out->pos = f->total - buf_size + rx->tmax;
        out->pilots_ok = candidate;
        if (!endofover) {
            rade_ofdm_demod_frame(&rx->ofdm, out->z, rc, rx->time_offset, 0, rx->coarse_mag, &snr_est);
            rx->snrdB_3k_est = 0.9f * rx->snrdB_3k_est + 0.1f * snr_est;
            flags |= RADEREC_F_FRAME;
        } else {
            rade_ofdm_demod_eoo(&rx->ofdm, out->eoo, rc, rx->time_offset);
            flags |= RADEREC_F_EOO;
        }
    }

    int next = rx->state;
    if (rx->state == RADE_STATE_SEARCH) {
        if (candidate) {
            next = RADE_STATE_CANDIDATE;
            rx->tmax_candidate = rx->tmax;
            rx->valid_count = 1;
        }
    } else if (rx->state == RADE_STATE_CANDIDATE) {
        if (candidate && abs(rx->tmax - rx->tmax_candidate) < Ncp) {
            if (++rx->valid_count > 3) {
                next = RADE_STATE_SYNC;
                rx->synced_count = 0;
                rx->uw_errors = 0;
                rx->valid_count = rx->Nmf_unsync;
                int tfs = (rx->tmax > 1) ? (rx->tmax - 1) : 0;
                rade_acq_refine(&rx->acq, rx->rx_buf, &rx->tmax, &rx->fmax, tfs, rx->tmax + 2,
                                rx->fmax - 10.0f, rx->fmax + 10.0f, 0.25f);
                flags |= RADEREC_F_SYNCED;
            }
        } else {
            next = RADE_STATE_SEARCH;
        }
    } else {
        if (candidate) {
            rx->valid_count = rx->Nmf_unsync;
        } else if (--rx->valid_count == 0) {
            next = RADE_STATE_SEARCH;
            flags |= RADEREC_F_LOST;
        }
        if (endofover) next = RADE_STATE_SEARCH;
    }
    rx->state = next;
    if (rx->state == RADE_STATE_SEARCH) rx->nin = Nmf;
    rx->mf++;
    out->flags = flags;
    out->state = rx->state;
    out->snr_db = rx->snrdB_3k_est;
    out->freq_hz = rx->fmax;
    return flags;
}

int raderec_fe_backfill(raderec_fe *f, long long first_pos, long long floor_pos, int max,
                        float *z, long long *pos, float *snr)
{
    rade_rx_state *rx = &f->rx;
    const int buf_size = RADE_RX_BUF_SIZE;
    int tmax = rx->tmax;
    if (tmax < RADE_NCP) tmax = RADE_NCP;
    RADE_COMP *buf = malloc(sizeof(RADE_COMP) * buf_size);
    float *zz = malloc(sizeof(float) * RADEREC_NZ * (size_t)(max > 0 ? max : 1));
    long long *pp = malloc(sizeof(long long) * (size_t)(max > 0 ? max : 1));
    float *ss = malloc(sizeof(float) * (size_t)(max > 0 ? max : 1));
    if (!buf || !zz || !pp || !ss) { free(buf); free(zz); free(pp); free(ss); return 0; }
    uint32_t rand_state = rx->acq.rand_state;
    float dthresh = rx->acq.Dthresh;
    int n = 0;
    /* The frame before the first one is Nmf earlier, or Nmf +- M when the
       receiver slipped its timing by a symbol at that frame (rade_c moves
       tmax by M and the input by Nmf +- M): the first step tries the three. */
    static const int offs[3] = {0, RADE_M, -RADE_M};
    long long base = first_pos;
    float snr_max = -100.0f;
    for (int k = 1; k <= max; k++) {
        int found = 0;
        for (int o = 0; o < (k == 1 ? 3 : 1) && !found; o++) {
            long long a = base + offs[o] - (long long)k * RADE_NMF;
            long long b0 = a - tmax;                   /* buf[0] */
            if (a - RADE_NCP < floor_pos || b0 < 0 || b0 < f->total - HIST || b0 + buf_size > f->total) continue;
            int h = (int)(b0 % HIST);
            for (int i = 0; i < buf_size; i++) { buf[i] = f->hist[h]; if (++h == HIST) h = 0; }
            int valid = 0, eoo = 0;
            rade_acq_check_pilots(&rx->acq, buf, tmax, rx->fmax, &valid, &eoo);
            if (!valid || eoo) continue;
            found = 1;
            base += offs[o];
            RADE_COMP rc[RADE_NMF + RADE_M + RADE_NCP];
            RADE_COMP phase = rade_cone();
            freq_correct(buf, tmax, rx->fmax, &phase, rc);
            float s = 0.0f;
            rade_ofdm_demod_frame(&rx->ofdm, &zz[n * RADEREC_NZ], rc, rx->time_offset, 0, rx->coarse_mag, &s);
            /* the pilot check passes on the frame before the signal's first
               too (its second pilot is the signal's first): stop at a frame
               10 dB below the best one so far */
            if (n > 0 && s < snr_max - 10.0f) { found = 0; break; }
            if (s > snr_max) snr_max = s;
            pp[n] = a;
            ss[n] = s;
            n++;
        }
        if (!found) break;
    }
    rx->acq.rand_state = rand_state;
    rx->acq.Dthresh = dthresh;
    f->dt_cached = 0;
    /* time order */
    for (int i = 0; i < n; i++) {
        memcpy(&z[i * RADEREC_NZ], &zz[(n - 1 - i) * RADEREC_NZ], sizeof(float) * RADEREC_NZ);
        pos[i] = pp[n - 1 - i];
        snr[i] = ss[n - 1 - i];
    }
    free(buf); free(zz); free(pp); free(ss);
    return n;
}

/* ---------------------------------------------------------------- back end */

struct raderec_dec {
    RADEDec model;
    RADEDecState state;
    FARGANState fargan;
    float cont[5 * NB_TOTAL_FEATURES];
    int ncont, ready;
};

raderec_dec *raderec_dec_new(void)
{
    raderec_dec *d = calloc(1, sizeof *d);
    if (!d) return NULL;
    if (init_radedec(&d->model, radedec_arrays, RADE_NUM_FEATURES_AUX * RADE_FRAMES_PER_STEP) != 0) { free(d); return NULL; }
    raderec_dec_reset(d);
    return d;
}

void raderec_dec_free(raderec_dec *d) { free(d); }

void raderec_dec_reset(raderec_dec *d)
{
    rade_init_decoder(&d->state);
    fargan_init(&d->fargan);
    d->ncont = 0;
    d->ready = 0;
}

int raderec_dec_frame(raderec_dec *d, const float *z, float *features)
{
    int uw = 0;
    memset(features, 0, sizeof(float) * RADEREC_NFEAT);
    for (int c = 0; c < RADE_NZMF; c++) {
        float df[RADE_FRAMES_PER_STEP * RADE_NUM_FEATURES_AUX];
        rade_core_decoder(&d->state, &d->model, df, &z[c * RADE_LATENT_DIM], 0);
        for (int i = 0; i < RADE_FRAMES_PER_STEP; i++)
            for (int j = 0; j < RADE_NUM_FEATURES; j++)
                features[(c * RADE_FRAMES_PER_STEP + i) * RADE_NB_TOTAL_FEATURES + j] = df[i * RADE_NUM_FEATURES_AUX + j];
        if (df[RADE_NUM_FEATURES] > 0) uw++;
    }
    return uw;
}

int raderec_dec_synth(raderec_dec *d, const float *feat, float *pcm)
{
    if (!d->ready) {
        memcpy(&d->cont[d->ncont * NB_TOTAL_FEATURES], feat, NB_TOTAL_FEATURES * sizeof(float));
        if (++d->ncont < 5) return 0;
        float packed[5 * NB_FEATURES];
        for (int i = 0; i < 5; i++)
            memcpy(&packed[i * NB_FEATURES], &d->cont[i * NB_TOTAL_FEATURES], NB_FEATURES * sizeof(float));
        float zeros[FARGAN_CONT_SAMPLES];
        memset(zeros, 0, sizeof zeros);
        fargan_cont(&d->fargan, zeros, packed);
        d->ready = 1;
        return 0;
    }
    fargan_synthesize(&d->fargan, pcm, feat);
    return LPCNET_FRAME_SIZE;
}

/* ---------------------------------------------------------------- encoder (tests, sim) */

int raderec_encode_iq(const float *speech, int n, const float *eoo_bits, float *out_iq, int max,
                      float *features, int max_feat, int *nfeat)
{
    rade_tx_state *tx = malloc(sizeof *tx);
    LPCNetEncState *enc = lpcnet_encoder_create();
    if (!tx || !enc || rade_tx_init(tx, NULL, 3, 1, 0) != 0) { free(tx); if (enc) lpcnet_encoder_destroy(enc); return -1; }
    if (eoo_bits) rade_tx_state_set_eoo_bits(tx, eoo_bits);
    const int fpm = RADE_NZMF * RADE_FRAMES_PER_STEP;   /* feature frames per modem frame */
    float feat[12 * RADE_NB_TOTAL_FEATURES];
    RADE_COMP iq[RADE_NEOO > RADE_NMF ? RADE_NEOO : RADE_NMF];
    int nf = 0, nout = 0, nfo = 0, ok = 1;
    int frames = n / LPCNET_FRAME_SIZE;
    for (int fr = 0; fr <= frames && ok; fr++) {
        int last = fr == frames;
        if (!last) {
            opus_int16 pcm[LPCNET_FRAME_SIZE];
            for (int k = 0; k < LPCNET_FRAME_SIZE; k++) {
                float v = speech[fr * LPCNET_FRAME_SIZE + k] * 32768.0f;
                if (v > 32767.0f) v = 32767.0f;
                if (v < -32767.0f) v = -32767.0f;
                pcm[k] = (opus_int16)floor(0.5 + (double)v);
            }
            lpcnet_compute_single_frame_features(enc, pcm, &feat[nf * RADE_NB_TOTAL_FEATURES], 0);
            if (++nf < fpm) continue;
        } else {
            if (nf == 0) break;
            memset(&feat[nf * RADE_NB_TOTAL_FEATURES], 0, (size_t)(fpm - nf) * RADE_NB_TOTAL_FEATURES * sizeof(float));
        }
        nf = 0;
        if (features && nfo + fpm * RADE_NB_TOTAL_FEATURES <= max_feat) {
            memcpy(&features[nfo], feat, sizeof feat);
            nfo += fpm * RADE_NB_TOTAL_FEATURES;
        }
        int nm = rade_tx_process(tx, iq, feat);
        if (nout + nm > max) { ok = 0; break; }
        for (int i = 0; i < nm; i++) { out_iq[2 * (nout + i)] = iq[i].real; out_iq[2 * (nout + i) + 1] = iq[i].imag; }
        nout += nm;
    }
    if (ok) {
        int ne = rade_tx_state_eoo(tx, iq);
        if (nout + ne > max) ok = 0;
        else {
            for (int i = 0; i < ne; i++) { out_iq[2 * (nout + i)] = iq[i].real; out_iq[2 * (nout + i) + 1] = iq[i].imag; }
            nout += ne;
        }
    }
    lpcnet_encoder_destroy(enc);
    free(tx);
    if (nfeat) *nfeat = nfo;
    return ok ? nout : -1;
}
