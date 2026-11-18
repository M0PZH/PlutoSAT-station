/* Host reference for the RADE wrapper (rade_wasm.c): speech WAV -> RADE TX
   -> modem audio (optionally with noise) -> RADE RX -> speech WAV, the
   feature loss between the encoded and the decoded features (radae's
   loss.py), and the real-time factor. Built by build-native.sh with the
   same sources as the WebAssembly module, so the two can be compared.

   rade_native_test in.wav out.wav [modem.wav] [--modem-rate R] [--speech-rate R]
                    [--snr dB] [--features-tx f32] [--features-rx f32] */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <math.h>
#include <time.h>
#include "rade_wasm.h"

static float *read_wav(const char *fn, int *rate, long *n)
{
    FILE *f = fopen(fn, "rb");
    if (!f) { perror(fn); exit(1); }
    unsigned char h[12];
    if (fread(h, 1, 12, f) != 12 || memcmp(h, "RIFF", 4) || memcmp(h + 8, "WAVE", 4)) { fprintf(stderr, "%s: not a WAV\n", fn); exit(1); }
    int ch = 0, bits = 0;
    for (;;) {
        unsigned char c[8];
        if (fread(c, 1, 8, f) != 8) { fprintf(stderr, "%s: no data\n", fn); exit(1); }
        uint32_t len = c[4] | c[5] << 8 | c[6] << 16 | (uint32_t)c[7] << 24;
        if (!memcmp(c, "fmt ", 4)) {
            unsigned char b[64];
            if (len > sizeof b || fread(b, 1, len, f) != len) exit(1);
            ch = b[2] | b[3] << 8;
            *rate = b[4] | b[5] << 8 | b[6] << 16 | b[7] << 24;
            bits = b[14] | b[15] << 8;
        } else if (!memcmp(c, "data", 4)) {
            if (ch != 1 || bits != 16) { fprintf(stderr, "%s: need mono int16\n", fn); exit(1); }
            *n = len / 2;
            int16_t *s = malloc(len);
            *n = (long)fread(s, 2, (size_t)*n, f);
            float *x = malloc(sizeof(float) * (size_t)*n);
            for (long i = 0; i < *n; i++) x[i] = s[i] / 32768.0f;
            free(s);
            fclose(f);
            return x;
        } else {
            fseek(f, len + (len & 1), SEEK_CUR);
        }
    }
}

static void write_wav(const char *fn, int rate, const float *x, long n)
{
    FILE *f = fopen(fn, "wb");
    if (!f) { perror(fn); exit(1); }
    uint32_t d = (uint32_t)n * 2;
    unsigned char h[44] = "RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0........\x02\0\x10\0data....";
#define P32(o, v) do { h[o] = (v) & 255; h[o + 1] = ((v) >> 8) & 255; h[o + 2] = ((v) >> 16) & 255; h[o + 3] = ((v) >> 24) & 255; } while (0)
    P32(4, 36 + d); P32(24, (uint32_t)rate); P32(28, (uint32_t)rate * 2); P32(40, d);
    fwrite(h, 1, 44, f);
    for (long i = 0; i < n; i++) {
        float v = x[i] * 32768.0f;
        if (v > 32767.0f) v = 32767.0f;
        if (v < -32767.0f) v = -32767.0f;
        int16_t s = (int16_t)floorf(0.5f + v);
        fwrite(&s, 2, 1, f);
    }
    fclose(f);
}

/* radae distortion_loss on the first 20 features, time-aligned like loss.py */
static double frame_loss(const float *y, const float *p)
{
    double s = 0;
    for (int i = 0; i < 18; i++) s += (double)(p[i] - y[i]) * (p[i] - y[i]);
    double pitch = 2.0 * (p[18] - y[18]);
    double w = y[19] + 0.5 > 0 ? (y[19] + 0.5) * (y[19] + 0.5) : 0;
    double corr = p[19] - y[19];
    s += 3.0 * (10.0 / 18.0) * fabs(pitch) * w + (1.0 / 18.0) * corr * corr;
    return s / 20.0;
}

double rade_feature_loss(const float *tx, long ntx, const float *rx, long nrx, double *acq_time)
{
    const int pad = 100; /* 1 s either side, like loss.py */
    long n = ntx + 2 * pad;
    if (nrx >= n || nrx == 0) return -1;
    float *y = calloc((size_t)n * 36, sizeof(float));
    memcpy(y + pad * 36, tx, (size_t)ntx * 36 * sizeof(float));
    double best = 1e30;
    long best_start = 0;
    for (long st = 0; st < n - nrx; st++) {
        double s = 0;
        for (long f = 0; f < nrx; f++) s += frame_loss(y + (st + f) * 36, rx + f * 36);
        s /= nrx;
        if (s < best) { best = s; best_start = st; }
    }
    free(y);
    *acq_time = best_start * 0.01 - pad * 0.01;
    return best;
}

static double gauss(void)
{
    double u1 = (rand() + 1.0) / (RAND_MAX + 2.0), u2 = (rand() + 1.0) / (RAND_MAX + 2.0);
    return sqrt(-2 * log(u1)) * cos(2 * M_PI * u2);
}

int main(int argc, char **argv)
{
    const char *in = NULL, *out = NULL, *modem_fn = NULL, *ftx = NULL, *frx = NULL;
    int modem_rate = 8000, speech_rate = 16000;
    double snr = 100;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--modem-rate")) modem_rate = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--speech-rate")) speech_rate = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--snr")) snr = atof(argv[++i]);
        else if (!strcmp(argv[i], "--features-tx")) ftx = argv[++i];
        else if (!strcmp(argv[i], "--features-rx")) frx = argv[++i];
        else if (!in) in = argv[i];
        else if (!out) out = argv[i];
        else modem_fn = argv[i];
    }
    if (!in || !out) { fprintf(stderr, "usage: %s in.wav out.wav [modem.wav] [--modem-rate R] [--speech-rate R] [--snr dB]\n", argv[0]); return 1; }
    int rate; long n;
    float *speech = read_wav(in, &rate, &n);

    radew_tx *tx = radew_tx_new(rate, modem_rate);
    radew_rx *rx = radew_rx_new(modem_rate, speech_rate);
    if (!tx || !rx) { fprintf(stderr, "open failed\n"); return 1; }
    radew_tx_log_features(tx, 1);
    radew_rx_log_features(rx, 1);

    long cap = n * (modem_rate / 1000 + 1) / (rate / 1000) + modem_rate * 2, nm = 0;
    float *modem = malloc(sizeof(float) * (size_t)cap);
    clock_t t0 = clock();
    for (long i = 0; i < n; i += 480) {
        int k = radew_tx_push(tx, speech + i, (int)(n - i < 480 ? n - i : 480));
        memcpy(modem + nm, radew_tx_out(tx), sizeof(float) * (size_t)k); nm += k;
    }
    int k = radew_tx_end(tx);
    memcpy(modem + nm, radew_tx_out(tx), sizeof(float) * (size_t)k); nm += k;
    double t_tx = (double)(clock() - t0) / CLOCKS_PER_SEC;

    /* 1 s of silence either side, then AWGN at the given SNR (3 kHz noise
       bandwidth, signal power measured over the over) */
    long lead = modem_rate, ntot = nm + 2 * lead;
    float *ch = calloc((size_t)ntot, sizeof(float));
    memcpy(ch + lead, modem, sizeof(float) * (size_t)nm);
    if (snr < 99) {
        double p = 0; for (long i = 0; i < nm; i++) p += modem[i] * modem[i]; p /= nm;
        double sigma = sqrt(p / pow(10, snr / 10) * (modem_rate / 2.0) / 3000.0);
        srand(1);
        for (long i = 0; i < ntot; i++) ch[i] += (float)(sigma * gauss());
    }
    if (modem_fn) write_wav(modem_fn, modem_rate, ch, ntot);

    float *sp = malloc(sizeof(float) * (size_t)(ntot / (modem_rate / 1000) * (speech_rate / 1000) + speech_rate));
    long ns = 0;
    int eoo = 0;
    t0 = clock();
    for (long i = 0; i < ntot; i += 480) {
        int m = radew_rx_push(rx, ch + i, (int)(ntot - i < 480 ? ntot - i : 480));
        memcpy(sp + ns, radew_rx_out(rx), sizeof(float) * (size_t)m); ns += m;
    }
    eoo = radew_rx_eoo_count(rx);
    double t_rx = (double)(clock() - t0) / CLOCKS_PER_SEC;
    write_wav(out, speech_rate, sp, ns);

    long ntxf = radew_tx_n_logged(tx) / 36, nrxf = radew_rx_n_logged(rx) / 36;
    if (ftx) { FILE *f = fopen(ftx, "wb"); fwrite(radew_tx_logged(tx), 4, (size_t)ntxf * 36, f); fclose(f); }
    if (frx) { FILE *f = fopen(frx, "wb"); fwrite(radew_rx_logged(rx), 4, (size_t)nrxf * 36, f); fclose(f); }
    double acq = 0, loss = rade_feature_loss(radew_tx_logged(tx), ntxf, radew_rx_logged(rx), nrxf, &acq);
    double dur = (double)n / rate;
    printf("speech %.2f s  modem %ld samples  features tx %ld rx %ld  eoo %d  snr_est %.1f dB\n",
           dur, nm, ntxf, nrxf, eoo, radew_rx_snr(rx));
    printf("loss %.3f  acq_time %.2f s  tx %.3f s (RTF %.3f)  rx %.3f s (RTF %.3f)\n",
           loss, acq, t_tx, t_tx / dur, t_rx, t_rx / ((double)ntot / modem_rate));
    radew_tx_free(tx);
    radew_rx_free(rx);
    return 0;
}
