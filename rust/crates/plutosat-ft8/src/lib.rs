//! # plutosat-ft8
//!
//! FT8 and FT4 in pure Rust: message packing (all 77-bit message types),
//! LDPC(174,91) / CRC-14 coding, GFSK synthesis, a test-signal generator
//! and a multi-pass decoder with signal subtraction. No dependencies; the
//! same code runs on the board's Cortex-A9 (static musl build) and in the
//! browser (wasm32, see [`ffi`] and `js/`).
//!
//! ```no_run
//! use plutosat_ft8::{Decoder, DecoderConfig, Mode};
//! let audio: Vec<f32> = vec![0.0; 180_000]; // one 15 s slot at 12 kHz
//! let mut dec = Decoder::new(DecoderConfig::new(Mode::Ft8));
//! for d in dec.decode(&audio, 1_700_000_000) {
//!     println!("{:+4.0} {:+5.1} {:6.1} {}", d.snr_db, d.dt, d.freq_hz, d.message.text);
//! }
//! ```
//!
//! | module | what |
//! |---|---|
//! | [`message`] | text <-> 77 bits, callsign hash table |
//! | [`ldpc`] | CRC-14, LDPC encoder, BP and OSD decoders |
//! | [`wave`] | modes, tones, GFSK waveform, test signals |
//! | [`decode`] | the decoder |
//! | [`fft`] | mixed-radix FFT used by the decoder |
//! | [`ffi`] | `extern "C"` API (wasm and other hosts) |
//! | [`wav`] | minimal WAV file reading / writing |

// index loops over parallel arrays read better than iterator chains in DSP code
#![allow(clippy::needless_range_loop)]

pub mod constants;
pub mod decode;
pub mod ffi;
pub mod fft;
pub mod ldpc;
pub mod message;
pub mod wav;
pub mod wave;

pub use decode::{Decode, Decoder, DecoderConfig, Stats};
pub use message::{CallHashes, Fields, Message, MessageKind, PackError, Payload};
pub use wave::{Mode, TestSignal, SAMPLE_RATE, TX_START};

/// Packs a message text and returns its payload and channel tones.
pub fn encode(
    mode: Mode,
    text: &str,
    hashes: &mut CallHashes,
) -> Result<(Payload, Vec<u8>), PackError> {
    let p = message::pack(text, hashes)?;
    Ok((p, wave::tones(mode, &p)))
}

/// The audio of one transmission of `text` (12 kHz, tone 0 at `f0`,
/// peak amplitude `amp`), to be started 0.5 s after the slot boundary.
pub fn synthesize(mode: Mode, text: &str, f0: f32, amp: f32) -> Result<Vec<f32>, PackError> {
    let (_, t) = encode(mode, text, &mut CallHashes::default())?;
    Ok(wave::synthesize(mode, &t, f0, amp))
}
