/* PlutoSAT RADE V1 streaming wrapper (rade_wasm.c). */
#ifndef PLUTOSAT_RADE_WASM_H
#define PLUTOSAT_RADE_WASM_H
typedef struct radew_tx radew_tx;
typedef struct radew_rx radew_rx;

radew_tx *radew_tx_new(int speech_rate, int modem_rate);
void radew_tx_free(radew_tx *t);
float *radew_tx_out(radew_tx *t);
int radew_tx_push(radew_tx *t, const float *speech, int n);
int radew_tx_end(radew_tx *t);
int radew_tx_n_eoo_bits(radew_tx *t);
void radew_tx_set_eoo_bits(radew_tx *t, float *bits);
void radew_tx_log_features(radew_tx *t, int on);
float *radew_tx_logged(radew_tx *t);
int radew_tx_n_logged(radew_tx *t);

radew_rx *radew_rx_new(int modem_rate, int speech_rate);
void radew_rx_free(radew_rx *x);
float *radew_rx_out(radew_rx *x);
int radew_rx_push(radew_rx *x, const float *modem, int n);
int radew_rx_sync(radew_rx *x);
float radew_rx_snr(radew_rx *x);
float radew_rx_freq_offset(radew_rx *x);
int radew_rx_eoo_count(radew_rx *x);
int radew_rx_n_eoo_bits(radew_rx *x);
float *radew_rx_eoo_bits(radew_rx *x);
void radew_rx_log_features(radew_rx *x, int on);
float *radew_rx_logged(radew_rx *x);
int radew_rx_n_logged(radew_rx *x);
#endif
