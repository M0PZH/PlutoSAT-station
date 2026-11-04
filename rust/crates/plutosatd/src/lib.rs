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
//! | [`spectrum`] | spectrum sources (PL FFT, simulation) and broadcast |
//! | [`radio`] | AD9363 settings |
//! | [`api`], [`ws`] | HTTP routes and the `/ws` protocol |

pub mod api;
pub mod app;
pub mod auth;
pub mod config;
pub mod hub;
pub mod media;
pub mod proto;
pub mod queue;
pub mod radio;
pub mod rx;
pub mod spectrum;
pub mod util;
pub mod ws;
