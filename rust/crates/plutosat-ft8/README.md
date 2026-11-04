# plutosat-ft8

FT8 and FT4 decoder and encoder in pure Rust, with no dependencies. The
same code serves two uses:

- **on the board** (Zynq-7020, Cortex-A9 at 667 MHz, static
  `armv7-unknown-linux-musleabihf` build): a background channel that
  decodes the 12 kHz audio of `plutosat-dsp::nbdemod` slot by slot;
- **in the browser** (`wasm32-unknown-unknown`, plain `extern "C"` API, no
  wasm-bindgen): decoding the foreground user's WebAudio in a Worker, with
  the JavaScript glue in [`js/`](js/).

What it covers: all 77-bit message types, LDPC(174,91) + CRC-14, GFSK
synthesis, a test-signal generator, and a multi-pass decoder (BP + OSD,
signal subtraction).

## Design

```text
 12 kHz audio, one slot (15 s FT8 / 7.5 s FT4)
  ├─ spectrogram: |FFT|² of symbol-long frames, 1/4-symbol steps,
  │  1/2-tone (FT4: 1/4-tone) bins
  │   └─ Costas sync score for every start time (-2.0..+2.5 s) and frequency,
  │      normalised by the 40th percentile over frequency
  │      ─ candidates (score >= 1.4, de-duplicated, best 300 / 200)
  └─ one real FFT of the whole slot
      └─ per candidate: cut ~10 tones around it out of the spectrum, inverse FFT
         ─ complex baseband at 32 samples per symbol (200 Hz FT8, 667 Hz FT4)
         ─ fine time (1 sample + parabolic) and frequency (0.08 tone + parabolic)
           search on the Costas symbols; fractional-sample re-cut
         ─ hard Costas check (> 6 of 21 / > 4 of 16 right)
         ─ per-symbol tone DFTs ─ soft bit metrics from coherent blocks of
           1, 2 and 3 symbols (FT4: 1, 2, 4) ─ belief propagation on each set
           ─ if all fail: ordered-statistics decoding (order 2), accepted only
           below a soft-distance threshold ─ CRC-14 ─ unpack
         ─ time / frequency refined from the phases of the decoded symbols
         ─ SNR against the noise baseline of the spectrum (2500 Hz convention)
  ─ subtract every decoded signal (regenerated GFSK waveform, complex
    amplitude tracked over ±1 symbol), next pass; 3 passes by default.
    Later passes retry only candidates near the subtracted signals.
```

The structure follows the published descriptions of the WSJT-X decoder
(QEX paper, section 7) and ft8_lib; the implementation is independent
(see [NOTICE](NOTICE)).

| module | what |
|---|---|
| `message` | text <-> 77 bits for all types, callsign hash table (22/12/10-bit hashes) |
| `ldpc` | CRC-14, systematic encoder, sum-product BP, OSD |
| `wave` | modes, tones, GFSK pulse / phase, waveform synthesis, AWGN test slots |
| `decode` | the decoder (`Decoder`, `DecoderConfig`, `Decode`) |
| `fft` | mixed-radix Stockham FFT (2, 3, 4, 5), real-input FFT |
| `ffi` | `extern "C"` API returning JSON (the wasm interface; also usable from C) |
| `wav` | WAV read / write, windowed-sinc resampler and decimator |

## Rust API (for the daemon)

```rust
use plutosat_ft8::{Decoder, DecoderConfig, Mode};

let mut dec = Decoder::new(DecoderConfig::new(Mode::Ft8)); // keep it: the hash table persists
dec.hashes().insert("M0ABC");                                // own call, so <M0ABC> resolves
// audio: 12 kHz, audio[0] at the slot boundary (UTC seconds % 15 == 0),
// e.g. the i16 output of plutosat_dsp::nbdemod::Demod::process for that slot
for d in dec.decode_i16(&audio, slot_utc) {
    println!("{} {:+3.0} {:+4.1} {:6.1} {}", d.slot_time, d.snr_db, d.dt, d.freq_hz, d.message.text);
    // d.message.fields: kind, call_to, call_de, grid, report, roger, ack, ...
}
let json = plutosat_ft8::ffi::decodes_to_json(&results); // same JSON as the browser API
```

- `Decoder::decode(&[f32], slot_time)` / `decode_i16(&[i16], slot_time)`:
  one slot; shorter input is zero padded, longer is cut. The scale does
  not matter. Results are sorted by frequency.
- `Decoder::decode_at(audio, slot_time, freq_hz, dt)`: decode at a known
  frequency / time (a QSO partner) without the candidate search.
- `Decoder::stats()`: candidates, BP / OSD runs and stage times of the last
  decode (no times on wasm).
- `DecoderConfig` (defaults by `DecoderConfig::new(mode)`): `freq_min` /
  `freq_max` (100 / 3100 Hz), `dt_min` / `dt_max`, `time_osr` (4),
  `freq_osr` (2 FT8, 4 FT4), `sync_min` (1.4), `max_candidates` (300 / 200),
  `ldpc_iterations` (30), `osd_order` (2) / `osd_pairs` (20) /
  `osd_max_hard_errors` (40) / `osd_max_distance` (0.065), `passes` (3).
- Encoder: `plutosat_ft8::encode(mode, text, &mut hashes) -> (payload, tones)`,
  `synthesize(mode, text, f0, amp) -> Vec<f32>` (12 kHz, start it 0.5 s
  after the slot boundary), `message::pack` / `unpack`,
  `wave::generate_slot` for test slots (several signals, SNR, dt, drift).

`Decode`: `mode`, `slot_time` (passed in), `dt` (s, relative to the
nominal 0.5 s start; FT4: of the first ramp symbol), `freq_hz` (tone 0),
`snr_db` (2500 Hz bandwidth, floor -24 dB as WSJT-X), `message` (`text` as
WSJT-X prints it + parsed `fields`), `payload` (77 bits, 10 bytes),
`crc_ok` (always true for reported decodes), `hard_errors` (channel hard
decisions that disagree with the codeword), `osd` (found by OSD, BP
failed), `suspect` (OSD close to its acceptance limit: show with "?"),
`nsym`, `pass`, `sync`.

**Daemon set-up notes.** nbdemod in USB with a 3 kHz filter
(`DemodConfig::ssb(Mode::Usb, 3000.0)`, 150..3150 Hz) matches the default
search range. A slow or manual AGC is best (the decoder tracks slow gain
changes, but a fast AGC pumping on a strong signal modulates everybody
else). Call `decode` once the slot is complete (FT8 signals end by
13.2 s + dt); the decode itself takes 0.5 - 5 s on one A9 core (below).
Decoding on the second core (a thread per decoder) keeps it off the
real-time path.

## Browser API

Build (no wasm-bindgen / wasm-pack needed):

```sh
rustup target add wasm32-unknown-unknown   # once
crates/plutosat-ft8/js/build-wasm.sh       # -> js/plutosat_ft8.wasm (244 kB, 94 kB gzipped)
```

The module imports nothing. [`js/ft8.js`](js/ft8.js) (ES module) wraps it:

```js
import { loadFt8 } from './ft8.js';
const ft8 = await loadFt8('plutosat_ft8.wasm');   // URL, or the bytes
const dec = ft8.decoder('FT8');                    // or 'FT4'
dec.addCall('M0ABC');
const results = dec.decode(samples, 48000, slotUnixSeconds); // any rate, resampled inside
// streaming: dec.push(block, 48000) ... dec.decodeBuffer(slotUnixSeconds)
const pcm = dec.encode('CQ M0ABC IO91', 1500);     // 12 kHz Float32Array
```

[`js/ft8-worker.js`](js/ft8-worker.js) is a module Worker that collects
audio blocks (`{type:'audio', samples, sampleRate, time}` with `time` the
UTC of the first sample), cuts them into slots by their time stamps
([`js/ft8-slots.js`](js/ft8-slots.js): integer sample arithmetic, exact at
Unix-epoch times; jitter, gaps and clock steps handled; tests:
`node --test js/ft8-slots.test.mjs`) and posts
`{type:'decodes', slot, mode, results, ms}` at the end of every slot;
[`js/ft8-capture-worklet.js`](js/ft8-capture-worklet.js) is an
AudioWorklet that feeds it, and [`js/example.html`](js/example.html) a
test page (microphone / line input, WAV files, a self test). Serve the
`js/` directory over HTTP after building. `js/node-test.mjs` runs the
module in Node.

Each result is one JSON object:

```json
{"mode":"FT8","slot":1700000000,"dt":0.12,"freq":1234.6,"snr":-15,
 "text":"CQ DX K1ABC FN42","kind":"standard","i3":1,"n3":0,
 "to":"CQ DX","de":"K1ABC","grid":"FN42",
 "payload":"…20 hex digits…","crc_ok":true,"hard_errors":21,"osd":false,
 "suspect":false,"nsym":1,"pass":1,"sync":5.3}
```

Optional keys: `to`, `de`, `to2` (DXpedition), `grid`, `report`,
`roger`, `ack` (`RRR`/`RR73`/`73`), `exchange` (contest), `tu`, `free`
(free text / telemetry). `kind`: `standard`, `nonstandard`, `free_text`,
`dxpedition`, `field_day`, `telemetry`, `rtty_roundup`, `eu_vhf`.

C exports: `ft8_alloc`, `ft8_free`, `ft8_decoder_new(mode)`,
`ft8_decoder_free`, `ft8_configure`, `ft8_add_call`, `ft8_decode`,
`ft8_push`, `ft8_decode_buffer`, `ft8_encode`, `ft8_mode` (see `src/ffi.rs`).

## Sensitivity

`cargo test --release -p plutosat-ft8 --test snr_curve -- --ignored --nocapture`
(100 slots per step, one signal at a random frequency 300..2700 Hz and
dt -0.5..+0.5 s, AWGN, one pass, BP + OSD):

| SNR (dB) | -24 | -23 | -22 | -21 | -20 | -19 | -18 | -17 | -16 | -15 | -14 | -13 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| FT8 P(decode) | 0.00 | 0.00 | 0.04 | 0.28 | 0.72 | 0.98 | 1.00 | 1.00 | 1.00 | | | |
| FT4 P(decode) | | | | | 0.00 | 0.00 | 0.02 | 0.09 | 0.42 | 0.74 | 0.96 | 1.00 |

50 % points: **FT8 -20.5 dB** (WSJT-X: -20.3 BP, -20.8 BP+OSD, QEX paper
Table 5), **FT4 -15.8 dB** (WSJT-X -16.9 / -17.5). No false decodes in
these 1800 slots except one at FT4 -15 dB.

Other measurements (`examples/ft8_sim`): dt -1.0, +1.0 and +2.0 s cost
nothing; a linear drift of 2 Hz over the transmission costs ~0.2 dB, 4 Hz
~1 dB, 6 Hz ~2 dB; 20 signals in one slot (random 200..3000 Hz, some
overlapping, -18..-2 dB) all decode (`tests/decode.rs`). The SNR estimate
is within 0.5 dB (sd 0.4) between -24 and 0 dB and compresses above
(+20 dB reads +16).

**Real recordings**: the 69 recordings of ft8_lib's test set (FT8, 20 m
and WebSDR, busy bands, with the decodes of WSJT-X) give 95.5 % of
WSJT-X's 1298 decodes plus ~100 decodes WSJT-X did not list (most look
genuine; 30 are OSD). SNR differs from WSJT-X by +0.8 dB mean, 3.6 dB sd;
dt by 0.02 s sd. Every received payload re-packs from its text to the same
77 bits. The recordings are not part of this repository; put them in a
directory and run
`FT8_WAV_DIR=… cargo test --release -p plutosat-ft8 --test wav -- --nocapture`.

## Performance

Decode time per slot, default settings (3 passes), one core:

| audio | host (EPYC 7K62, shared, loaded) | Cortex-A9 667 MHz (board) |
|---|---|---|
| FT8 noise only (1 pass) | 0.02 - 0.05 s | 0.48 s |
| FT8 one signal | 0.04 s | 0.94 s |
| FT8 real slot, 4 decodes | 0.12 s | 1.50 s (1 pass: 0.99 s) |
| FT8 20 synthetic signals | 0.18 - 0.25 s | 2.61 s |
| FT8 real 20 m slot, 16 decodes | 0.17 s | 3.33 s |
| FT8 real busy 20 m slot, 27 decodes | 0.25 s | 4.18 s (2 passes: 3.17 s, 1 pass: 1.48 s / 19 decodes) |
| FT8 real busy 20 m slot, 34 decodes | 0.32 s | 4.77 s |
| FT4 one signal | 0.04 - 0.06 s | 0.83 s |
| FT4 15 synthetic signals | 0.10 - 0.18 s | 2.11 s |

So a decode takes at most about a third of the FT8 slot (15 s) and of the
FT4 slot (7.5 s) on one A9 core. On the A9 about 0.19 s per pass go to the
spectrogram FFTs, 0.15 s to the sync search, ~3 ms to each candidate
(baseband IFFT, fine sync, symbol DFTs), ~30 ms to each subtraction.
Measured on pluto2 with `examples/ft8_decode` and `examples/ft8_bench`
(the board is the reference; no emulator counting was needed). Host times
vary with the load of the shared host.

**WebAssembly**: not measured — there is no JavaScript or wasm runtime on
the build host (Node is not installed). Expect roughly 1.3 - 2x the host
native times in a current browser (0.05 - 0.6 s per slot); run
`node js/node-test.mjs [file.wav]` or the self test of `js/example.html` to
measure.

**Sizes**: `plutosat_ft8.wasm` 244 kB (94 kB gzipped); a static armv7
binary with the decoder (`examples/ft8_decode`) is 582 kB, about 150 kB
more than a minimal static binary of the workspace. Memory: 11 MB peak
RSS for the whole `ft8_decode` process on a busy FT8 slot (spectrogram and
sync sums ~3 MB, slot FFT buffers ~2 MB, audio copies).

## Interoperability notes

Checked against the received payloads of real WSJT-X transmissions:

- `RR73` is sent as the locator value RR73 (32373), not as the reserved
  g15 value; both decode as `RR73`.
- Type 4 (nonstandard call): the 58-bit call is right-aligned (some other
  programs left-align it; both decode the same), and `CQ <call>` carries
  the call's own 12-bit hash in the h12 field.
- Free text is packed right-aligned as in `free_text_to_f71.f90`
  (receivers trim either way).
- Reports print as WSJT-X does (`-08`, `+00`, `R-11`); reports outside
  -30..+99 are clamped.
- The ARRL section list is the one published with the QEX paper (84
  entries); newer WSJT-X versions have a few more sections.
- FT4 `dt` is reported for the start of the transmission (the ramp
  symbol) relative to 0.5 s after the slot start.

## Tests and tools

```sh
cargo test -p plutosat-ft8                         # unit, message round trips, decode, C API
cargo test --release -p plutosat-ft8 --test snr_curve -- --ignored --nocapture
FT8_WAV_DIR=… cargo test --release -p plutosat-ft8 --test wav -- --nocapture
cargo run --release -p plutosat-ft8 --example ft8_decode -- [--ft4] [--passes N] [--json] FILE.wav...
cargo run --release -p plutosat-ft8 --example ft8_sim -- ft8 -23 -17 100 [passes] [osd] [nsig]
cargo run --release -p plutosat-ft8 --example ft8_bench -- ft8 20 -12 3 3
cargo run --release -p plutosat-ft8 --example ft8_subtract -- ft8   # subtraction residual
cargo build --release --target armv7-unknown-linux-musleabihf -p plutosat-ft8 --example ft8_decode
```

The message tests use the example messages of the QEX paper (Table 1) and
the QSO sequences of the WSJT-X user guide, plus 2000 random standard
messages; the bit-level reference is the set of real received payloads
(`tests/wav.rs`).

## Open issues

- FT4 is ~1.5 dB short of WSJT-X (-15.8 vs -17.5 dB); single-symbol BP
  matches WSJT-X (-15.3 dB), the gain from 2/4-symbol blocks is smaller
  than in WSJT-X. FT8 matches.
- No a-priori (AP) decoding yet (WSJT-X gains 1-2 dB for expected
  messages in a QSO); `decode_at` is the hook for it.
- Frequency drift is not compensated (2 Hz costs ~0.2 dB, 6 Hz ~2 dB).
- The wasm build has not been run here (no runtime on the host).
- Decoding is single-threaded; on the board a second-core thread per
  decoder is the obvious next step if several channels decode at once.
- FT4 slot/dt conventions should be checked against a real FT4 recording.

## Licence

MIT. The LDPC tables and the BP decoder are derived from ft8_lib by
Kārlis Goba (MIT); its copyright notice is kept in `src/constants.rs`,
`src/ldpc.rs` and [NOTICE](NOTICE). No GPL code (WSJT-X) was used.
