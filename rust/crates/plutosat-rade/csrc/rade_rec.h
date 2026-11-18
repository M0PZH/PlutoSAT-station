/* PlutoSAT RADE V1 recorder primitives (rade_rec.c): the receiver split into
   its modem front end (acquisition, sync, OFDM demodulation: no neural
   network) and its back end (RADE decoder + FARGAN), for plutosatd's
   background recorder. Native builds only (host and armv7). */
#ifndef PLUTOSAT_RADE_REC_H
#define PLUTOSAT_RADE_REC_H

/* Latent floats per modem frame (3 latent vectors of 80), EOO soft bits,
   feature floats per modem frame (12 frames of 36), samples. */
#define RADEREC_NZ 240
#define RADEREC_NEOO 180
#define RADEREC_NFEAT (12 * 36)
#define RADEREC_NMF 960

typedef struct raderec_fe raderec_fe;
typedef struct raderec_dec raderec_dec;

/* One front-end step's result. */
typedef struct {
    int flags;          /* RADEREC_F_* */
    int state;          /* 0 search, 1 candidate, 2 sync (after this step) */
    int pilots_ok;      /* sync: this frame's pilots passed the check */
    float snr_db;       /* smoothed SNR estimate (3 kHz) */
    float freq_hz;      /* frequency offset estimate */
    long long pos;      /* input sample index of the frame's pilot symbol (8 kHz) */
    float z[RADEREC_NZ];        /* RADEREC_F_FRAME: the demodulated latents */
    float eoo[RADEREC_NEOO];    /* RADEREC_F_EOO: the end-of-over soft bits */
} raderec_frame;

#define RADEREC_F_FRAME 1   /* z[] holds a modem frame's latents */
#define RADEREC_F_EOO 2     /* end of over: eoo[] holds its soft bits */
#define RADEREC_F_SYNCED 4  /* the receiver went into sync in this step */
#define RADEREC_F_LOST 8    /* the receiver lost sync in this step (not EOO) */

raderec_fe *raderec_fe_new(void);
void raderec_fe_free(raderec_fe *f);
void raderec_fe_reset(raderec_fe *f);
/* Samples the next raderec_fe_process call takes (8 kHz complex). */
int raderec_fe_nin(raderec_fe *f);
/* One step on exactly raderec_fe_nin() samples (rade_rx's input scaling:
   real audio as x 2 / RADE_INT16_SCALE on int16, imag 0). Returns flags. */
int raderec_fe_process(raderec_fe *f, const float *iq, raderec_frame *out);
/* Input samples consumed so far. */
long long raderec_fe_total(raderec_fe *f);
/* Re-demodulate up to max frames immediately before the frame at pilot
   position first_pos (with the current timing and frequency estimate),
   going back while their pilots pass and the frame starts after floor_pos
   and is still in the history (3 s). Writes them in time order to z
   (max x RADEREC_NZ), their positions to pos and SNRs to snr; returns the
   count. */
int raderec_fe_backfill(raderec_fe *f, long long first_pos, long long floor_pos, int max,
                        float *z, long long *pos, float *snr);

raderec_dec *raderec_dec_new(void);
void raderec_dec_free(raderec_dec *d);
/* A new over: decoder GRU state and FARGAN start again. */
void raderec_dec_reset(raderec_dec *d);
/* RADE decoder: one modem frame's latents -> 12 feature frames of 36
   floats. Returns the unique-word errors seen in its 3 aux symbols. */
int raderec_dec_frame(raderec_dec *d, const float *z, float *features);
/* FARGAN: one feature frame -> 160 speech samples at 16 kHz (float +-1);
   returns 0 for the first 5 frames of an over (the warm-up) and 160 after. */
int raderec_dec_synth(raderec_dec *d, const float *features36, float *pcm);

/* Tests and the simulator: 16 kHz speech -> RADE V1 modem signal as
   complex baseband at 8 kHz (the analytic signal; the real modem audio is
   its real part), the last frame zero-padded, then the EOO frame (eoo_bits:
   RADEREC_NEOO soft bits or NULL). out holds at most max samples; features
   (if not NULL) receives the encoded feature frames (36 floats each, at
   most max_feat floats). Returns the samples written (or -1), *nfeat the
   feature floats. */
int raderec_encode_iq(const float *speech, int n, const float *eoo_bits, float *out_iq, int max,
                      float *features, int max_feat, int *nfeat);
#endif
