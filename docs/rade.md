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
| `build.rs` | for `wasm32`: compiles the C files with clang (`-O3 -msimd128`), archives them, links them into the cdylib and exports the `radew_*` functions. With the `native` feature (plutosatd's `rade` feature, on by default): the same sources plus `rade_rec.c` and rade_c's `kiss_fft.c` for the host or the board (`armv7`: `-mcpu=cortex-a9 -mfpu=neon`, opus's NEON kernels), against the crate's libc headers (`PLUTOSAT_RADE_NATIVE`: stdio dropped inline) and the target's own libc and libm. Otherwise the crate is empty. |
| `csrc/rade_rec.c` / `.h`, `src/native.rs` | the recorder's receiver split (section "Recorder"): front end, start re-demodulation, decoder + FARGAN, an IQ encoder for tests and `--sim` |
| `examples/rade_bench.rs` | the recorder parts' real-time factors (run on the board) |
| `js/rade.js`, `js/rade-worker.js` | the loader and wrapper, the Worker |
| `js/node-test.mjs` | round trips (below) |
| `csrc/build-native.sh`, `csrc/rade_native_test.c` | a host build of the same sources and the same round trip, as a reference |

plutosatd's RADE (its default `rade` feature) needs the sources too:
`crates/plutosat-rade/fetch-sources.sh` once, and clang (`RADE_CC`) and
llvm-ar (`RADE_AR`) with the ARM target for the board build. Without
them `build.rs` prints a cargo warning and builds the crate without the C
code (`native::AVAILABLE` false): plutosatd runs, the recorder's RADE
mode reports itself unavailable (`rade_available: false`, the channel in
state `"error"`), SSB / CW recording works. `PLUTOSAT_RADE_REQUIRED=1`
turns the warning into an error (the superproject's `deploy.sh --station`
fetches the sources and sets it).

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

## Recorder

plutosatd's background recorder (api.md 6.6) records RADE traffic on a
narrowband channel unattended: the modem front end runs in real time on
the board, the neural networks later in batch.

### Where rade_c's receiver splits

`rade_rx_process` (`rade_c/src/rade_rx.c`) does, per 120 ms modem frame
(960 samples at 8 kHz):

1. the input band-pass filter (101 taps, complex);
2. search / candidate: pilot correlation over +-50 Hz in 2.5 Hz steps and
   one frame of timing (`rade_acq_detect_pilots`); in sync: timing and
   frequency refinement, the pilot check, timing slips;
3. in sync: frequency correction and OFDM demodulation with pilot
   equalisation (`rade_ofdm_demod_frame`): **3 latent vectors of 80
   floats** and an SNR estimate;
4. in sync, not EOO: the RADE decoder network (`rade_core_decoder`) on
   each latent vector, 4 feature frames each; its 21st output is an aux
   "unique word" symbol;
5. at an EOO frame: `rade_ofdm_demod_eoo`, 180 soft bits;
6. the state machine: search -> candidate (pilots found) -> sync after 4
   consistent candidates; sync is lost after 3 s without valid pilots, at
   an EOO, or when more than 7 UW errors arrive in a second of sync
   (`uw_fail`).

The **front end** is steps 1-3, 5 and 6. It needs no network, with one
exception: the UW part of step 6 uses the decoder's aux output. So the
real-time part (`csrc/rade_rec.c`, `raderec_fe_process`: rade_c's code
with step 4 taken out) keeps sync on the pilots alone, and the UW rule
moves to the batch decode (`raderec_dec_frame` returns the UW errors; the
recorder restarts the decoder where rade_c would have dropped sync and
rejects an over whose first second fails and that fails in most seconds:
a false sync). Sync detection itself does not use the decoder. On a clean
channel the split receiver's features match rade_c's own receiver to 1e-4
(`plutosat-rade` test `split_receiver_matches_direct_decode`).

What is stored per modem frame: the 240 latents (what
`rade_core_decoder` takes, 3 x 80) as IEEE half floats, plus position,
SNR, frequency offset and flags: 496 bytes per 120 ms, **4.1 kB/s**; the
EOO frame's 180 soft bits (372 bytes). Half floats change the decoded
features by far less than the channel noise (feature loss unchanged to
the third decimal in the tests).

**Storage while in sync** (and during pre- and post-roll for the audio):

| | rate | per hour of RADE traffic |
|---|---|---|
| audio, 8 kHz 16-bit WAV | 16.0 kB/s | 58 MB |
| latents (`rade.sym`) | 4.1 kB/s | 15 MB |
| decoded speech, 16 kHz 16-bit WAV (after the batch decode) | 32.0 kB/s | 115 MB |

The audio is kept so an over can be demodulated again offline (below)
and listened to as received; it could be dropped or compressed later if
space matters more.

### Additions to the receiver

- **Start of an over.** The receiver needs 4-5 frames (0.5-0.6 s) to get
  into sync, and rade_c decodes nothing before. The front end keeps 3 s of
  its filtered input; at sync it demodulates the frames before the first
  synced one again (`raderec_fe_backfill`) with the sync's timing and
  frequency, going back while their pilots pass, up to the pre-roll, and
  not past a frame 10 dB below the best SNR so far (the frame before the
  signal passes the pilot check on its second pilot alone). When rade_c
  slips its timing by a symbol at the first synced frame, the frame
  before it is Nmf +- M earlier: the first step tries the three. So the
  stored symbols start with the over (3-4 frames recovered in the tests).
- **End of an over.** Without an EOO the receiver holds sync for 3 s
  after the signal; frames whose pilots fail are kept only if a good one
  follows, and the over (with its post-roll) ends at the last good frame.
- **Frequency ramps.** The beacon lock (api.md 6.7) retunes every
  narrowband channel, the recorder's too. The receiver's tracking (+-1 Hz
  refinement per frame, smoothed 0.9 / 0.1) follows up to 1 Hz/s; at
  1.5 Hz/s it falls behind and the speech is lost (test
  `follows_a_frequency_ramp`). The lock's default catch-up rate is
  0.5 Hz/s, and it does not jump while a recorder records an over.
- **Re-demodulation** (`POST /api/recorder/overs/<id>/redemod`): the
  stored audio through a fresh front end, with the start re-demodulation
  at every sync and optional frequency shifts (analytic signal, 127-tap
  Hilbert FIR) to reach signals outside the +-50 Hz pull-in; the shift
  with the most good frames wins.

### Cost on the board's Cortex-A9

**Measured** on pluto2 (Zynq-7020, 2 x A9 at 667 MHz, 2026-11-18;
`examples/rade_bench.rs` cross-built for `armv7-unknown-linux-musleabihf`,
clang 18 `-O3 -mcpu=cortex-a9 -mfpu=neon`, opus's NEON int8 kernels;
rade_c's speech sample, 9.98 s; real-time factor = thread CPU time / audio
time, one core). The plutosatd service was stopped, another plutosatd
instance (a user's, about 8 % of a core) was running.

| | real-time factor |
|---|---|
| front end, searching (noise only), rade_c's acquisition | 2.69 |
| front end, searching, reusing the last step's correlations | 1.20 |
| front end, searching, + fast correlation (below) | **0.36** |
| front end, in sync | **0.31** |
| RADE decoder network | 0.11 |
| FARGAN vocoder | 0.87 |
| batch decode (network + FARGAN) | **0.98** |

rade_c's coarse search correlates the pilot at 960 timings x 40
frequencies x 160 samples x 2 pilots every frame (12 M complex MACs per
120 ms): more than two A9 cores. The recorder's front end computes the
same correlations (to float rounding) with two changes: in search the
buffer moves on by exactly one frame per step, so the first pilot's
correlations are the last step's second pilot's; and the rest is done by
fast convolution, one forward and 40 inverse 2048-point FFTs (rade_c's
kiss_fft) instead of the direct sums. In sync the cost is the pilot check
(`rade_acq_check_pilots` correlates 48 random timings over all 40
frequencies per frame, kept as rade_c has it) and the refinement.

**In the daemon** (`plutosatd --sim` on the board, the simulated RADE
station sending 9.8 s every 15 s at about 5 dB SNR, 60 s, thread CPU from
/proc, % of one core): `rec-rade` (resampling, front end, files) 35 %,
`recpost` (batch decode, nice 19) 61 % (rtf 1.04 per over, i.e. a
continuously busy channel builds a backlog of a few percent), the
simulated band generator in the `nbiq` thread 39 % (simulation only). On
the host (one EPYC 7K62 core, generic C without x86 SIMD): front end 0.02,
batch decode 0.22.

So one RADE recorder channel costs a third of one core all the time, and
decoding takes about as long as the speech. More channels would need
cheaper acquisition (a NEON FFT, or searching only every other frame
while idle and relying on the re-demodulation of the start) or a lighter
duty.

### Tests

- `plutosat-rade` (`cargo test -p plutosat-rade --features native`):
  the split receiver against rade_c's (features to 1e-4), the EOO bits on
  a clean channel, the start re-demodulation for several lead-ins,
  frequency ramps. These and plutosatd's RADE tests skip (a message) when
  the crate is built without the C code; `PLUTOSAT_RADE_REQUIRED=1` makes
  that an error, at build time too.
- `plutosatd` `tests/recorder_e2e.rs`: two RADE overs (one without EOO)
  with noise gaps at 8 dB SNR through the recorder's link: exactly the two
  overs stored, with pre-roll and post-roll, nothing of the noise; the
  latents start with the over; decoded feature loss 0.095 and 0.094
  against rade_c's receiver on the same audio 0.094 (over 2; over 1's
  direct decode includes the 3 s it holds sync: 0.58); at least 80 % of
  the EOO bits right at 8 dB (uncoded QPSK with a simple phase EQ; 100 %
  on a clean channel); re-demodulation from the stored audio gives the
  same frames. Also the SSB power gate.
- `plutosatd` `tests/recorder_sim.rs`: the daemon with `--sim` and the
  simulated RADE station: REST, the WebSocket stream, the files, the
  re-demodulation.

## Open items

- **Recorder:** not tested on air or the board's loop with real RF (only
  `--sim` on the board). The acquisition is the heaviest part; see "Cost".
  The EOO callsign coding is not decoded (the bits are stored).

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
