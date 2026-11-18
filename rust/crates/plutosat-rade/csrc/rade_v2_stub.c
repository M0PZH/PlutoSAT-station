/* RADE V2 stubs: this build carries RADE V1 only (the waveform FreeDV 2.0
   uses on air). rade_c's V2 is still a development waveform and its weights
   would add about 6 MB to the WebAssembly module, so rade_api.c's V2 calls
   resolve to these stubs and rade_open(RADE_MODE_V2) fails cleanly. */
#include "rade_api.h"

int rade_tx_v2_init(rade_tx_v2_state *tx, int bpf_en) { (void)tx; (void)bpf_en; return -1; }
int rade_tx_v2_n_features_in(void) { return 0; }
int rade_tx_v2_n_samples_out(void) { return 0; }
int rade_tx_v2_n_eoo_out(void) { return 0; }
int rade_tx_v2_process(rade_tx_v2_state *tx, RADE_COMP *tx_out, const float *features_in) { (void)tx; (void)tx_out; (void)features_in; return 0; }
int rade_tx_v2_eoo(rade_tx_v2_state *tx, RADE_COMP *tx_out) { (void)tx; (void)tx_out; return 0; }
void rade_tx_v2_set_data_symbol(rade_tx_v2_state *tx, float symbol) { (void)tx; (void)symbol; }
int rade_rx_v2_init(rade_rx_v2_state *rx, int bpf_en) { (void)rx; (void)bpf_en; return -1; }
int rade_rx_v2_nin(const rade_rx_v2_state *rx) { (void)rx; return 0; }
int rade_rx_v2_nin_max(void) { return 0; }
int rade_rx_v2_n_features_out(void) { return 0; }
int rade_rx_v2_process(rade_rx_v2_state *rx, float *features_out, const RADE_COMP *rx_in) { (void)rx; (void)features_out; (void)rx_in; return 0; }
float rade_rx_v2_clock_offset_ppm(const rade_rx_v2_state *rx) { (void)rx; return 0.0f; }
int rade_rx_v2_mistune(const rade_rx_v2_state *rx) { (void)rx; return 0; }
float rade_rx_v2_get_data_symbol(const rade_rx_v2_state *rx) { (void)rx; return 0.0f; }
