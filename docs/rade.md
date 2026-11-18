# RADE digital voice in the browser

RADE ("Radio Autoencoder") is FreeDV's machine-learning digital voice mode.
RADE V1 is the mode FreeDV 2.0 uses on the air. This document covers two
things:

- the feasibility study for running RADE V1 in the station web UI, as
  WebAssembly, on the QO-100 narrowband (SSB) path;
- what has been built: the `plutosat-rade` crate, the receive path in the
  web UI, and the transmit encoder the narrowband transmitter can use.

## Verdict

RADE V1 is feasible in the browser and is built: RX is in the UI, TX is
ready for the narrowband transmitter to call.

| | |
|---|---|
| Code | `freedv/rade_c`, the official C port, BSD-2, plus opus's FARGAN vocoder and LPCNet feature extractor, BSD-3, all plain C |
| Toolchain | the host's clang-18, Rust's `wasm32-unknown-unknown` target and llvm-ar; no emscripten, no wasi-sdk |
| Module | 3.5 MB (2.8 MB gzipped), loaded only when RADE is switched on |
| Memory | about 10 MiB of linear memory for one TX and one RX |
| Compute (Chromium 131, one core of an AMD EPYC 7K62) | real-time factor: RX 0.046, TX 0.010 |
| Compute with Chromium's CPU throttling | ×4: RX 0.19; ×8: RX 0.37 (≈ an old phone); there is ample headroom |
| Codec latency | speech in → speech out 0.27–0.37 s, no channel or network; output comes in 120 ms bursts |
| Interoperability | rade_c's own `rade_tx_wav` → our RX, and our TX → `rade_rx_wav`: feature loss 0.084 / 0.083, the same as rade_c with itself (0.083) |

## What RADE V1 is

The transmit pipeline:

```
TX  speech 16 kHz ─ LPCNet features (opus lpcnet_enc + PitchDNN)
    ─ 10 ms frames, 36 floats, 20 used
    ─ RADE encoder (GRU/conv network, 12 frames → one 120 ms modem frame of 80-dim latents)
    ─ OFDM
    ─ 8 kHz modem signal

RX  8 kHz ─ acquisition (pilots, ±50 Hz search) ─ OFDM demod + pilot EQ
    ─ RADE decoder ─ features ─ FARGAN vocoder ─ speech 16 kHz
```

The OFDM signal (RADE V1, `rade_c/src/rade_dsp.h`):

- 30 carriers, 50 Hz apart, centred on 1500 Hz, so it occupies 750–2250 Hz;
- 120 ms modem frames, pilots and a cyclic prefix;
- an end-of-over (EOO) frame, which can carry 180 soft bits (FreeDV uses
  them for the callsign);
- peak-to-average about 4 dB.

The weights, counted from the generated C tables:

| Network | Parameters | Bytes (int8 weights, float biases and scales) |
|---|---|---|
| RADE encoder | 0.93 M | 1.23 MB |
| RADE decoder | 0.90 M | 1.22 MB |
| FARGAN | 0.82 M | 0.87 MB |
| PitchDNN | 0.07 M | 0.07 MB |

These are the int8 weights, the same as the default opus build that rade_c
uses (`DISABLE_DEBUG_FLOAT`). The float copies of those tables would add
about 10 MB, and rade_c's own build does not use them either.

### Which implementation

- **`drowe67/radae`** is the reference implementation: PyTorch for
  training and the reference. It can't run in a browser.
- **`freedv/rade_c`** (CMake project `radae_nopy`) is the C port that FreeDV
  deploys. It contains:
  - V1 and V2;
  - the weights as C arrays;
  - a `rade_api.h` streaming API;
  - opus at a pinned commit, built with FARGAN/DRED, with a two-line patch.
  
  Licences: BSD-2 (rade_c) and BSD-3 (opus and its model data). We build this one.
- **RADE V2** is in rade_c too. Its README says it is under active
  development, not compatible between versions and "not recommended" on
  the air, so this build carries **V1 only**:
  - V2 is stubbed out (`csrc/rade_v2_stub.c`);
  - its weights would add about 6 MB.

## How it is built

The crate is `rust/crates/plutosat-rade`:

| File | What |
|---|---|
| `fetch-sources.sh` | downloads rade_c (commit `be66f39`), opus (`940d4e5`, rade_c's pin) and opus's model data (sha256 `4ed9445b…`, the hash in opus's `autogen.sh`), checks each SHA-256, unpacks what is used into `third_party/` (gitignored, 79 MB), applies rade_c's opus patch and ours. About 270 MB to download; the files are deleted after unpacking unless you pass a cache directory. |
| `csrc/sources.txt` | the 26 C files: 11 from rade_c, 15 from opus `dnn/` + `celt/` |
| `csrc/include/config.h` | opus's configuration as rade_c's build has it (`FLOAT_APPROX`, `DISABLE_DEBUG_FLOAT`), generic C |
| `csrc/libc/`, `csrc/libc_shim.c`, `src/lib.rs` | the libc the C code needs, instead of wasi-libc: <ul><li>headers;</li><li>stdio that drops its output;</li><li>`strcmp` & co.;</li><li>`malloc` on Rust's allocator;</li><li>the maths from Rust's compiler-builtins (musl's libm).</li></ul> |
| `csrc/rade_wasm.c` / `.h` | the API: rade_c's `rade_tx_wav.c` / `rade_rx_wav.c` as push-style streams, with rational polyphase resamplers so the caller uses its own rates (TX 48 kHz → 12 kHz; RX 12 kHz → 16 kHz) |
| `csrc/include/rade_vec_wasm.h`, `csrc/opus-vec-wasm.diff` | wasm SIMD128 versions of opus's two int8 matrix products. They took 68 % of RX time; RX is now 3.8× faster. The sums are exact, so the results match the generic C. |
| `build.rs` | for `wasm32` only: compiles the C files with clang (`-O3 -msimd128`), archives them, links them into the cdylib and exports the `radew_*` functions; the crate is empty on other targets |
| `js/rade.js`, `js/rade-worker.js` | the loader and wrapper, the Worker |
| `js/node-test.mjs` | round trips (below) |
| `csrc/build-native.sh`, `csrc/rade_native_test.c` | a host build of the same sources and the same round trip, as a reference |

To build:

```sh
cd web && npm run wasm:rade        # fetch the sources once (then npm run dev / build / test rebuild it)
# or: rust/crates/plutosat-rade/js/build-wasm.sh
```

Needs: clang (`clang-18`, or `RADE_CC`) with the wasm32 target, `llvm-ar`
(`llvm-ar-18`, or `RADE_AR`), `rustup target add wasm32-unknown-unknown`,
curl, unzip, patch. On this host the clang build takes about 7 s.

The browser needs WebAssembly SIMD: Chrome 91, Firefox 89, Safari 16.4.

## Verification

`node js/node-test.mjs` runs the TX → channel → RX path and checks the
feature loss, using radae's `loss.py` metric: time-aligned, first 20
features, below 0.3 at the operating point. It also checks the
end-of-over and reports the real-time factors.

Results with `brian_g8sez.wav` (9.8 s):

| Case | Loss | Note |
|---|---|---|
| 16 kHz speech / 8 kHz modem, clean | 0.083 | rade_c's `rade_tx_wav` → `rade_rx_wav`: 0.083 |
| 48 kHz speech / 12 kHz modem (the browser's rates) | 0.089 | the resamplers |
| 48 kHz / 48 kHz | 0.089 | |
| AWGN, 3 dB SNR in 3 kHz | 0.121 | SNR estimate 2.1 dB |
| level −30 dB, AWGN 3 dB | 0.114 | V1's pilot EQ: level doesn't matter over at least 40 dB |
| mistuned ±45 Hz | 0.084 | estimate ±45.0 Hz; at +60 Hz it fails, as the search range is ±50 Hz |
| `rade_tx_wav` modem WAV → wasm RX | 0.084 | `--ref-modem/--ref-features` |
| wasm TX → `rade_rx_wav` | 0.083 | |

Further checks:

- **Against the host build of the same sources** (`csrc/build-native.sh`):
  the TX features are bit-identical, and the RX features differ by at most
  2e-6.
- **Against rade_c's x86 build**, which used opus's AVX2 kernels: the TX
  features differ by 1.5e-4 on average. A few frames' pitch estimates
  differ.
- **Web unit tests** (`web/test/unit/rade.test.js`): an over encoded by the
  wasm goes, as 12 kHz int16 kind-5 blocks, through `NbRade` and the worker
  into a fake player. They also check the TX encoder's framing.
- **`web/test/e2e/rade.mjs`** runs in headless Chromium against `plutosatd
  --sim`, with the Vite build's worker and wasm, using the real
  `NbRade.push` path. 10/10 checks pass:
  - sync and SNR are shown;
  - the EOO is received;
  - 9.4 s of the 9.8 s over is decoded and played.

### Latency

The latency budget, speech in → speech out:

| Stage | Delay |
|---|---|
| TX: collect one modem frame of features | 120 ms (the first modem sample comes after 0.12 s of speech) |
| RX: wait for a whole frame, decode 12 feature frames, FARGAN | so that each burst arrives 0.27–0.37 s after its speech in total (measured, 10 ms blocks) |
| Speech player buffer | 0.2 s target, to bridge the 120 ms bursts |
| The station's own paths | the narrowband audio buffer (80 ms), the uplink's microphone buffer and the SSB filters |

Expect about 0.6–0.8 s mouth to ear through the satellite. That is similar
to FreeDV on HF.

## How it fits PlutoSAT

### Receive (built)

- The receiver card has a **Voice: Off / RADE** switch. Turning it on
  selects USB.
- With RADE on, `NbController.onAudio` also gives each kind-5 block to
  `NbRade.push` (`web/src/nb/rade.js`).
- The worker returns the decoded speech (16 kHz) and the status: sync, SNR,
  frequency offset, end of over.
- The speech plays through its own `AudioStreamPlayer`, which follows the
  receiver's volume and mute. The receiver's own sound (the modem hiss) is
  muted while RADE is on (`NbAudio.suppressed`).
- **Tuning.** Put the dial 1.5 kHz below the signal's centre, i.e. click
  the signal in USB as for voice. RADE pulls in ±50 Hz by itself.
  - QO-100 downlink drift is normally well inside that with a locked LNB
    or beacon tracking.
  - A free-running LNB can drift outside the window. Then retune: the
    status shows the offset while in sync.
- **Level.** V1 has no AGC but doesn't need one (see the table). The
  narrowband AGC can stay on.

### Transmit

Used by the narrowband transmitter (api.md section 8, `web/src/nbtx/`):
RADE is a mode of the NB TX card; the daemon sends USB with `compress_db`
0, `mic_gain_db` 0 and `mic_buffer_ms` 200, the microphone runs at 48 kHz
into the encoder, the modem audio goes up as binary kind 18, and at PTT
release the last frame and the EOO frame are sent and the release waits
until they have played out (their length + the buffer + 150 ms).

`web/src/nb/rade-tx.js`, `RadeTxEncoder`:

```js
const enc = new RadeTxEncoder({ inputRate: audioContext.sampleRate, outputRate: 12000 });
await enc.ready;
const modem = await enc.encode(micFloat32);  // 12 kHz modem audio: send it where the mic audio would go
const tail = await enc.end();                // at PTT release: last frame + EOO; key up after sending it
```

The hook for the SSB transmitter. It sends the RADE modem audio in place of
the microphone audio:

- **Mode.** USB. The signal is 750–2250 Hz, so a 300–2700 Hz passband
  carries it whole.
- **Linear.** No compressor, no clipper, no microphone EQ:
  - `compress_db = 0`, `mic_gain_db = 0`;
  - the modem audio peaks near 0.6 of full scale, and its peak-to-average
    is about 4 dB;
  - set the drive with the IQ level and the attenuation.
- **Bursts.** Output comes in 120 ms frames (1440 samples at 12 kHz).
  - `encode()` often returns an empty array.
  - Send everything it returns, in order, back to back.
  - The uplink's jitter buffer (`mic_buffer_ms`) should be at least
    150 ms. A gap inside an over costs the far end its sync.
- **End of over.** `end()` gives the last frame (zero-padded) and the EOO
  frame, about 264 ms in all. Unkey only after they are on the air.
- **Rates.** The input rate must be a rational multiple of 8 kHz with a
  small numerator and denominator (8–48 kHz). 44.1 kHz is not supported:
  open the AudioContext at 48 kHz.

## Open items

- **Not tested on air or on the board loop.** Do a cable test (board TX1 →
  RX1, USB) once the narrowband transmitter is in, then QO-100. Cross-check
  with FreeDV 2.x on a PC, which receives through an SDR or the station's
  own audio.
- **Callsign in the EOO.** FreeDV puts a callsign into V1's 180 EOO bits,
  with its own text coding (in freedv-gui, not in rade_c). The API for the
  bits is there (`radew_tx_set_eoo_bits`, `RadeRx.eooBits()`). The coding
  itself is not ported yet.
- **RADE V2:** add it when FreeDV declares it stable. That means another
  ~6 MB of weights; the wrapper would only need the `RADE_MODE_V2` flag.
- **FARGAN restart:** when a new over syncs, FARGAN is warmed up again (the
  first 50 ms of the over are not played). This is the same as rade_c's
  WAV tool at the start of a file.
- **Squelch:** without sync nothing plays. An option to hear the raw audio
  while not in sync could help tuning.
- **Mobile:** measured only with Chromium's CPU throttling, not on a real
  phone. The worker runs off the main thread. Each 120 ms frame is one
  compute burst of about 6 ms on a desktop.
