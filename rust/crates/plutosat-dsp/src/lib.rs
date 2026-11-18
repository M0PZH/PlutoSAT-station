//! # plutosat-dsp
//!
//! The pure-computation part of the PlutoSAT back end: everything here runs
//! on the host as well as on the board (Zynq-7020, Cortex-A9) and touches no
//! hardware. Register offsets and device access live in `plutosat-regs` and
//! `plutosat-hw`; this crate computes the *values* that go into the
//! registers and processes the data that comes out.
//!
//! | module | what | reference it is bit-identical to |
//! |---|---|---|
//! | [`modcod`] | DVB-S2 MODCOD tables (QPSK, 8PSK; normal and short FECFRAMEs), name parsing | `dvbs2/sw/bbframe.c`, `dvbs2/model/tables.json` |
//! | [`dvbs2::tx`] | TX core set-up: RRC x CIC split, RRC interpolator (CIC droop compensated), Gold code, NCO step, DMA frame header | `dvbs2/sw/dvbs2_tx.c` |
//! | [`dvbs2::rx`] | RX core set-up: DDC lowpass, 32-phase RRC bank, loop constants, DMA packet parsing, status decoding | `dvbs2/sw/dvbs2_rx.c`, `dvbs2/model/rxfixed.py` |
//! | [`bbframe`] | TS -> BBFRAME (mode adaptation) and back, CRC-8 | `dvbs2/sw/bbframe.c`, `dvbs2/sw/bbdeframe.c` |
//! | [`nbiq`] | narrowband IQ channel filter design (CIC + compensating FIR) | `nbiq/model/nbiq.py` |
//! | [`ts_prbs`] | test transport stream generator / checker | `awgn/sw/ts_prbs.c` |
//! | [`nbdemod`] | 48 kHz IQ -> 12 kHz audio: USB / LSB / CW with AGC | (new) |
//! | [`nbmod`] | 12 kHz audio / keying -> 48 kHz IQ: SSB (Weaver), CW keyer, tones, limiter, interpolator | (new) |
//! | [`mpegts`] | TS packet parsing, PAT/PMT, PES / access units, a CBR muxer | (new) |
//!
//! `cargo test` runs the golden tests against the C tools and Python
//! models of the main repository when it is found (see `tests/golden.rs`).

pub mod bbframe;
pub mod cfmt;
pub mod dvbs2;
pub mod mpegts;
pub mod modcod;
pub mod nbdemod;
pub mod nbmod;
pub mod nbiq;
pub mod numpy;
pub mod ts_prbs;

/// MPEG-TS packet length in bytes.
pub const TS_LEN: usize = 188;
