#![recursion_limit = "256"]
//! # plutosatd
//!
//! The PlutoSAT station daemon: owns the PL cores it uses (DVB-S2 RX,
//! spectrum FFT) and the AD9363 settings, and serves the REST + WebSocket
//! API of `station/docs/api.md`.
//!
//! | module | what |
//! |---|---|
//! | [`config`] | TOML configuration, run-time config objects, partial updates |
//! | [`auth`] | password login, session tokens, roles |
//! | [`rx`] | DATV slots: core driver, simulated core, MODCOD scan, TS path |
//! | [`media`] | codec strings, audio frame splitting (browser path) |
//! | [`queue`], [`hub`] | per-client queues and their drop policies, fan-out |
//! | [`proto`] | binary WebSocket message layout |
//! | [`spectrum`], [`fftsched`] | spectrum sources (PL FFT, simulation), FFT time-sharing, broadcast |
//! | [`tx`] | DATV transmit: TX core driver, simulated core, plan, browser uplink, slot thread |
//! | [`nb`] | narrowband receive: nbiq driver, simulated core, channel allocation, sessions, demodulation |
//! | [`nbtx`] | narrowband transmit: SSB / CW / FT8 / FT4 / tones through the iqtx core, `/ws/nbtx` |
//! | [`dac`] | which transmit path holds the DAC (DATV or narrowband) |
//! | [`ft8d`] | the background FT8 / FT4 decoder |
//! | [`beacon`] | QO-100 beacon lock: the LNB's drift taken out of every receiver |
//! | [`recorder`] | the background narrowband recorder (SSB, CW, RADE) |
//! | [`radio`] | AD9363 settings |
//! | [`api`], [`ws`] | HTTP routes and the `/ws` protocol |
//! | [`tls`] | HTTPS (rustls): configured or self-signed certificate, HTTP redirect |

pub mod api;
pub mod app;
pub mod auth;
pub mod beacon;
pub mod config;
pub mod dac;
pub mod fftsched;
pub mod ft8d;
pub mod recorder;
pub mod hub;
pub mod media;
pub mod nb;
pub mod nbtx;
pub mod proto;
pub mod queue;
pub mod radio;
pub mod rx;
pub mod spectrum;
pub mod tls;
pub mod tx;
pub mod util;
pub mod ws;
pub mod ws_tx;
