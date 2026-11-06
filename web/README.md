# PlutoSAT web front end

The browser UI of the PlutoSAT station: DATV receive (milestone M3),
narrowband SSB / CW receive (M4), FT8 / FT4 decoding of the narrowband
receiver's sound in the browser, and DATV transmit from the browser (M5). Plain JavaScript (ES modules), built with
Vite, served by `plutosatd` (`http.web_root`). It talks to the daemon only
through the protocol in [`../docs/api.md`](../docs/api.md) (version 1.2):
REST under `/api/`, the multiplexed WebSocket `/ws` and, for transmitting,
the uplink WebSocket `/ws/tx`.

Three views, switched in the toolbar (each its own dashboard layout):

* **DATV RX**: wideband spectrum with the channel strip, video and sound,
  receiver status, constellation, settings of the selected receive slot
  (RX 0 / RX 1 in the toolbar; RX 1 with RX core 2.0, protocol 1.6: both
  slots run at once, the other running slot shows as a dim marker on the
  spectrum).
* **Narrowband**: the narrowband transponder overview (600 kHz waterfall
  with the band plan and everyone's receivers), this browser's receiver
  (VFO, mode, filter, AGC, S-meter, sound, FT8 / FT4 decoding), its zoom,
  the FT8 / FT4 decodes, and who listens where. Entering the view opens a receiver on the station, leaving it
  closes it (see "Narrowband receive").
* **NB TX** (admins only): narrowband transmit (api.md section 8): the
  transmit card (mode USB / LSB / RADE / CW / FT8 / FT4 / tone / 2-tone,
  dial with TX = RX, attenuation, level, microphone and its meters, Arm /
  PTT / OFF), the CW keyer, a WSJT-X-like FT8 / FT4 QSO panel (double
  click a decode to answer, CQ, auto sequence to RR73) and the receiver,
  the overview and the decodes, to hear the own signal. RADE is the
  daemon's USB with this browser's RADE encoder in place of the
  microphone (docs/rade.md). DATV and narrowband transmit are exclusive
  (one DAC).
* **DATV TX** (admins only; not offered to users): the transmitter, its
  source and encoders, settings, status, plan, and a preview of what is
  on air (see "DATV transmit"). The toolbar shows **ON AIR** / **TX
  ARMED** in every view and to every user, with **TX OFF** for admins.

UI framework: [HamUI](https://github.com/M0PZH/HamUI) (spectrum, waterfall,
channel strip, constellation, MER meter, lock steps, the video panel, forms,
dark theme), its `hamui/media` entry (A/V sync, the streamed audio player,
PTS helpers) and [HamUI-Dashboard](https://github.com/M0PZH/HamUI-Dashboard)
(the card layout: users can rearrange, resize, add and remove cards; the
layout is kept per browser, separately for wide and narrow screens).

### What comes from HamUI

Pinned in `package.json`: HamUI `63bb659`, HamUI-Dashboard `4ac253a`.
The video panel and the media core started in this front end and moved to
HamUI at `6f8f1c9`; `cfe9232` added what this front end still lacked
(arrival times for `AudioStreamPlayer`, `setAudioAvailable`,
`statsPosition`, `analyserLevel`, the split stylesheet); `80910fe` and
`a89e2c3` the narrowband requests (the QO-100 NB band plan, `SyncCore`
epochs, gap filling and `startReserve` in `AudioStreamPlayer`, wheel
tuning, shared-receiver markers, the endless knob, narrow fixed channels);
`63bb659` the fixes this front end had patched on its instances (marker
labels over the dial, the waterfall overlay only over the rows with data,
DecodeList selection scrolling only the list, no "-0.0" DT).
Nothing is copied here.

* `VideoPanel` (`hamui`): the video card's canvas, title, message and stats
  overlays, the "Turn sound on" chip, and the control bar with mute, volume,
  level meter, Stats and full screen (keys M and F). Used with
  `aspect: 'fill'` and `statsPosition: 'bottom-right'` (at the top the stats
  cover the title in narrow cards); `setAudioAvailable(false, reason)`
  disables mute and volume when the stream has no playable sound. The card
  listens to `ham:volume` and `ham:unmute`.
* `hamui/media`:
  * `AudioStreamPlayer`: the audio output and the A/V master clock
    (`position()`): AudioWorklet ring buffer, drift control, jitter-adaptive
    target, gain, the level meter (`level()`, HamUI's `analyserLevel`). The
    player notes each encoded audio frame's arrival with `noteArrival()` and
    pushes the decoded PCM with `arrival: false` (see "How playback works").
  * `SyncCore` (timelines, resync rules, the protocol 1.1 epochs), `ArrivalClock`, `VideoQueue`,
    `backlogPolicy`, the PTS helpers.
  * Their unit tests live in HamUI (`npm test` there); `test/unit` here pins
    the parts of the `AudioStreamPlayer` contract the player relies on.
* Styles: `hamui/css` is aliased (`vite.config.js`) to HamUI's
  `src/css/hamui-core.css` (its `hamui/css/core`, without the VideoPanel and
  DecodeList styles), and `hamui/css/video` to `src/css/ham/video.css`. The
  DecodeList styles are not shipped.
* `bandplans.qo100Wideband` (the alias for the newest plan, currently
  `qo100Wideband2021v3`) for the channel strip.
* Narrowband: `bandplans.qo100Narrowband` (alias of
  `qo100Narrowband2020`, the AMSAT-DL plan of 2020-02-14; its regions and
  fixed channels carry `data.mode`, the mode a click there suggests;
  `regionAt(plan, hz)`), `Panadapter` (overview and zoom; `setMarkers`
  with HamUI's shared-receiver markers: this browser's receiver `own`, the
  others `dim`, each with its passband relative to its dial; `wheelTune`
  on the zoom), `FrequencyDisplay` (the VFO digits), `Knob` (the endless
  Tune knob, volume), `Meter` type `s` (the S-meter, `set(dBm)`),
  `Segmented`, and `AudioStreamPlayer` with 12 kHz `Int16Array` input
  (`fillGaps` up to 250 ms, `startReserve: 0`).
* FT8 / FT4: `DecodeList` (the decodes card and the list under the
  receiver's S-meter; `ham:select` with the parsed message) and its
  stylesheet (`hamui/css/decodes`, aliased to `src/css/ham/decodes.css`).
  The decoder itself is [`plutosat-ft8`](../rust/crates/plutosat-ft8)
  (Rust, built for `wasm32-unknown-unknown`): its `js/ft8-worker.js`,
  `js/ft8.js` and `plutosat_ft8.wasm` are imported from the crate.
* RADE digital voice (FreeDV's radio autoencoder, V1): `src/nb/rade.js`
  decodes the receiver's sound in [`plutosat-rade`](../rust/crates/plutosat-rade)'s
  worker (rade_c + opus FARGAN compiled to wasm32) and plays the speech
  through its own `AudioStreamPlayer` (16 kHz `Float32Array`, 120 ms
  bursts); `src/nb/rade-tx.js` is the encoder for the narrowband
  transmitter. See [`../docs/rade.md`](../docs/rade.md).

## Requirements

* Node.js 20 or newer (developed with Node.js 24.21.0) and npm.
* Rust with the `wasm32-unknown-unknown` target (`rustup target add
  wasm32-unknown-unknown`) for the FT8 / FT4 decoder: `npm run wasm` (run
  by itself before `npm run dev`, `npm run build` and `npm test`) builds
  `../rust/crates/plutosat-ft8/js/plutosat_ft8.wasm` with cargo (2 s when
  up to date). Without cargo an existing build is used.
* RADE needs the third-party C sources (rade_c, opus; ~270 MB downloaded
  once, ~80 MB unpacked), clang with the wasm32 target and llvm-ar:
  `npm run wasm:rade` fetches them and builds
  `../rust/crates/plutosat-rade/js/plutosat_rade.wasm`; afterwards `npm run
  dev / build / test` rebuild it. Without it the page works, RADE reports
  the module missing. RADE needs WebAssembly SIMD (Chrome 91, Firefox 89,
  Safari 16.4).
* FT8 / FT4 needs a module Worker and WebAssembly (every current browser)
  and a browser clock on UTC (NTP; the operating systems do this by
  default), see "FT8 / FT4 decoding".
* For video and sound the browser needs WebCodecs (`VideoDecoder`,
  `AudioDecoder`) and `AudioWorklet` (the narrowband sound too). Browsers
  only offer these on a **secure context**: HTTPS, or `http://localhost`.
  Plain HTTP to the board's LAN address works for everything except video
  and sound (the page says so). Serve HTTPS from the board (next section),
  or use an SSH tunnel: `ssh -L 8080:localhost:8080 root@<board>` and open
  `http://localhost:8080`.
* Codecs: whatever the browser's WebCodecs offers. Chrome / Edge on desktop:
  H.264, H.265 (with hardware support), AV1; AAC, Opus, MP3/MP2. Safari:
  H.264, H.265, AV1 on recent hardware; `AudioDecoder` only in recent
  versions (without it the page plays video only and says so). The page
  checks `isConfigSupported` and names what is missing.

## HTTPS on the board

In `/etc/plutosat/plutosatd.toml`:

```toml
[http]
tls = "auto"                     # a self-signed certificate, made once
redirect_listen = "0.0.0.0:80"   # http://<board> redirects to https://<board>:8080
```

With `tls = "auto"` and no `tls_cert` / `tls_key`, the daemon makes a
self-signed certificate on its first start (for `localhost`, the host name,
`<name>.local` and every interface address) and keeps it next to the config
(`plutosatd-tls-cert.pem`, `plutosatd-tls-key.pem`). It makes a new one when
the board gets a new address or name; then the browsers ask again. Open
`https://<board>:8080` (or `http://<board>`, which redirects). The page and
its WebSocket (`wss://`) use the same certificate. A real certificate (your
own CA, or one for a public name): `tls = "on"`, `tls_cert`, `tls_key`.

Accepting the self-signed certificate once per browser:

* **Chrome / Edge** (macOS, Windows, Linux, Android): "Your connection is
  not private" → *Advanced* → *Proceed to <board> (unsafe)*. Chrome keeps
  the exception for a while (days to weeks, or until it is restarted with
  cleared data); then click through again. For a permanent trust, add the
  certificate to the system store (macOS: below; Windows: `certmgr`,
  "Trusted Root Certification Authorities").
* **Safari on macOS**: "This Connection Is Not Private" → *Show Details* →
  *visit this website* → *Visit Website*, then confirm with the Mac's
  password: Safari stores the certificate in the login keychain as trusted
  for this host (Chrome on the Mac then trusts it too). Alternatively import
  `plutosatd-tls-cert.pem` in Keychain Access and set *Trust* → *Always
  Trust*.
* **iPhone / iPad** (Safari, and Chrome, which uses Safari's engine there):
  the page's *Show Details* → *visit this website* exception does not always
  carry over to the WebSocket, so install the certificate instead: copy
  `plutosatd-tls-cert.pem` from the board (`scp
  root@<board>:/etc/plutosat/plutosatd-tls-cert.pem .`) and AirDrop or mail
  it to the device, open it ("Profile Downloaded"), install it under
  *Settings* → *General* → *VPN & Device Management*, then turn on full
  trust under *Settings* → *General* → *About* → *Certificate Trust
  Settings*. Repeat when the daemon has made a new certificate.

## Develop

```sh
npm install
# a simulated station on this PC (see "Simulated daemon" below), then:
PLUTOSATD=http://127.0.0.1:18080 npm run dev     # default target http://127.0.0.1:8080
```

`npm run dev` serves the page on http://127.0.0.1:5173 and proxies `/api` and
`/ws` to the daemon. Set `HOST=0.0.0.0` to reach it from a phone (remember
the secure-context rule above: use a tunnel or a browser flag for video).

`HAMUI_DIR=../../../HamUI` and `HAMUI_DASHBOARD_DIR=...` build against local
checkouts instead of the pinned git dependencies.

## Build

```sh
npm run build        # -> dist/ (about 313 kB JS / 104 kB gzipped, 61 kB CSS / 11 kB gzipped; no web fonts, no CDN)
                     #    + the FT8 worker (4 kB) and plutosat_ft8.wasm (244 kB, 95 kB gzipped),
                     #    loaded only when decoding is switched on
                     #    + the RADE worker (3 kB) and plutosat_rade.wasm (3.5 MB, 2.8 MB gzipped),
                     #    loaded only when RADE is switched on
```

Point `plutosatd` at it: `[http] web_root = "/path/to/station/web/dist"`
(on the board the default is `/usr/share/plutosat/web`).

## Test

```sh
npm test             # unit tests (node:test): binary frames (NB audio / meter, the media epoch), sequence gaps,
                     # subscriptions, reconnect, server clock, frequency and symbol-rate helpers, the
                     # narrowband arithmetic (S-meter, click-to-tune, mode changes, passbands), the NB
                     # audio timeline and gap filling, HamUI's NB band plan, the epoch rules of HamUI's
                     # SyncCore, the hamui/media imports and the AudioStreamPlayer contract the player uses,
                     # FT8: slot timing, the counter -> UTC mapping, the worker stream, the decode rows,
                     # and a synthesized slot through NbFt8 and plutosat-ft8's worker with the wasm;
                     # RADE: an over encoded by the wasm through NbRade and plutosat-rade's worker
                     # (sync, end of over, decoded speech, feature loss), the TX encoder's framing;
                     # TX: the uplink header, tx.stream, /ws/tx requests / errors / heartbeats (a fake
                     # WebSocket), band and offset checks, encoder settings from the plan, codec strings,
                     # the rate control and frame thinning, the audio time stamps, the clock code, the
                     # confirmation summary, the glass-to-air estimate, rx0 settings for the own signal
npm run make-test-ts # test-ts/{av1_opus,av1_mp2,h264_aac,h265_mp2}.ts with ffmpeg (30 s, 640x360, 25 fps)
npm run build
npm run e2e -- --daemon ../rust/target/debug/plutosatd --ts test-ts/av1_opus.ts --shots /tmp/shots
npm run e2e:nb -- --daemon ../rust/target/debug/plutosatd --shots /tmp/shots
npm run e2e:tx -- --daemon ../rust/target/debug/plutosatd --shots /tmp/shots [--rates 1000000,125000] [--quick]
npm run e2e:nbtx -- --daemon ../rust/target/debug/plutosatd --shots /tmp/shots [--quick]
```

The end-to-end test starts a fresh `plutosatd --sim` (its own config with
passwords `user` / `admin`, serving `dist/`), drives headless Chromium
(`playwright-core`; it uses the Chromium that Playwright has cached in
`~/.cache/ms-playwright`, run `npx playwright-core install chromium` if there
is none) through login, tuning (settings form and a click on the spectrum),
lock, sound on (the panel's chip), decoded video, audio clock and A/V offset,
level meter, mute / unmute, the stats overlay position, the resync at the discontinuity when the
simulated TS file loops, admin login, and the phone and
tablet layouts, and saves screenshots. Headless Chromium has no H.264, H.265
or AAC decoders: use the AV1 + Opus file for the decode checks; with the other
files the test checks that the page explains the missing codec and disables
mute and volume (with the reason as their tooltip) for the undecodable audio.
`--url http://host:port` runs against an already running daemon instead.

The narrowband test (`test/e2e/nb.mjs`) drives up to nine browser contexts
against the simulated transponder: the view opens a receiver; the overview,
zoom, audio and meter streams arrive at their rates; CW mode and a click on
the overview and then on the zoom put the simulated CW station's carrier
on the dial (within 60 Hz, inside the 500 Hz passband); the sound plays
(`AudioStreamPlayer` stats: no underruns or drops after the start-up), the
S-meter follows the keying; USB and a click into a voice station put the
dial 1 kHz below the click; a second browser gets a second session on
another channel and the first one shows its marker; the eighth browser gets
"no free channel" with the seven holders listed (nbiq 2.1: channels 0..3
and 5..7, the overview on 4), can watch the overview only
and gets a receiver when another browser leaves the view; the phone layout
puts the waterfall and the receiver (VFO, S-meter, sound) first. FT8: the
simulated transponder has no FT8 signals, so the test synthesizes a slot
with three messages (plutosat-ft8's encoder, `test/e2e/ft8-slot.mjs`) and
feeds it as kind-5 blocks of a fake session into the page's decoder (from
`NbFt8.push` on: the UTC mapping, the bundled worker and wasm, the
DecodeList, a click highlighting the signal), with the callsign set in
Settings; on the phone the list opens under the S-meter.

The transmit test (`test/e2e/tx.mjs`) uses Chromium's fake camera and
microphone and the simulated TX core of `--sim` (it consumes the DMA at
the symbol rate and loops the signal into the simulated receiver): a user
gets no TX view and a 403 on the TX config; the admin's view connects
`/ws/tx` and falls back to the codecs the browser encodes (headless
Chromium: AV1 and Opus only); the settings refuse a signal outside the
band and apply a new symbol rate (the plan follows); Arm shows the
daemon's summary (frequency, downlink, LO, rate, MODCOD, attenuation,
band, callsign), Go on air needs the checkbox, Cancel switches off; on
air: PLFRAMEs, the uplink takes video and audio, nothing dropped, the
video rate near the target, the tx0 preview plays and the clock code is
read back; rx0 tuned to the transmission locks on the own service;
PTT toggle and hold; the watchdogs (heartbeat stopped: off after 2.9 s;
REST emergency off from a second admin, who sees ON AIR like a user;
take-over; page hidden; page closed; arm timeout; time limit), each
shown in the controlling browser; the phone layout. `--rates` measures
the latency per symbol rate (`--latency-only --url ... --path loopback`
does only that, e.g. against the board through an SSH tunnel). Against a
board with TX1 cabled to RX1 through an attenuator, `--url ... --path
cable` runs the whole test over RF (the daemon as the test expects:
passwords `user` / `admin`, `callsign = "M0TEST"`, `arm_timeout_s = 15`,
the default TX offset of 1 MHz, `radio.rx_lo_hz` at the TX LO, 2404.5
MHz, and the loopback off).

### Simulated daemon

```toml
# sim.toml
[http]
listen = "127.0.0.1:18080"
web_root = "/path/to/station/web/dist"
[auth]
user_password = "user"
admin_password = "admin"
[hardware]
mode = "sim"
sim_ts = "/path/to/station/web/test-ts/av1_opus.ts"
[rx0]
sym_rate = 333000
modcod = "auto"
auto_start = true
```

`cargo build -p plutosatd` in `../rust`, then `plutosatd -c sim.toml --sim`.
The simulated channel carries about 440 kbit/s (333 kS/s QPSK 2/3), so test
streams must stay below that (the generator uses a 400 kbit/s mux rate).
`tools/ws-probe.mjs` logs in, subscribes and prints what the daemon sends.

## Structure

```
index.html, vite.config.js
src/main.js              boot: theme, session, login page or the station
src/station.js           REST state + /ws connection -> the dashboard store; actions (tune, start, radio)
src/freq.js              downlink <-> IF <-> slot offset, symbol rate presets and rules, formatting
src/tx/
  controller.js          the transmitter: /ws/tx, sources, encoders, arm / confirm / PTT / off, page hide, store keys
  uplink.js              uplink messages (kinds 16 / 17, 32-byte header), tx.stream, TxLink (/ws/tx)
  capture.js             picture (pattern, camera, screen) into a canvas at the encoder size; sound (mic worklet, tone)
  encoder.js             WebCodecs VideoEncoder / AudioEncoder with the low-latency settings, codec probing
  plan.js                band / offset checks, encoder settings from the plan, rate control, audio stamps (pure)
  pattern.js, clockcode.js  the test pattern; the clock code (capture time as cells) and its reader (pure)
src/nb/
  controller.js          the narrowband session: nb.open / nb.set / nb.close, replies, the channel table
  tuning.js              S-meter, click-to-tune, mode changes, passbands (pure)
  audio.js, timeline.js  12 kHz PCM into AudioStreamPlayer, the sample-counter / restart rules
  ft8.js                 FT8 / FT4: the session's audio into plutosat-ft8's worker, the decodes
  ft8-time.js            slot timing, sample counter -> UTC, the contiguous stream for the worker (pure)
  ft8-status.js          what the decodes card says about this browser's and the station's decoder (pure)
src/api/
  rest.js                REST client, ServerClock (daemon monotonic clock -> performance.now())
  socket.js              /ws: reconnect with backoff, resubscribe, ping, sequence gaps
  frames.js              binary message parser (api.md 3.4)
src/media/
  player.js              one Player per slot: VideoDecoder, AudioDecoder, the audio output
                         (hamui/media AudioStreamPlayer), canvas, stats
  codecs.js              codec ids, codec strings from SPS / sequence headers, ADTS, MPEG audio, Opus
src/ui/
  app.js                 dashboard, toolbar (slot, connection, login, settings, theme), layouts
  login.js               login page and admin dialog
  theatre.js, theatre-logic.js, theatre.css
                         DATV RX theatre mode (pictures, RX switch, bottom sheet; rules unit-tested)
  slot-video.js          one slot's Player in a VideoPanel (the video card and the theatre)
  widgets/               dashboard cards: spectrum, video, status, constellation, control, radio, events;
                         nb-overview, nb-receiver, nb-zoom, nb-decodes, nb-users (narrowband);
                         tx-control, tx-preview, tx-source, tx-settings, tx-status, tx-plan (transmit)
  levels.js              the spectrum views' dB range: Auto, reference level and range, per view (pure)
  scope.js               the panadapters' level control, channel strip only in span
src/css/app.css          page layout and card internals
test/unit/               node:test unit tests
test/e2e/e2e.mjs         headless browser test against plutosatd --sim (DATV)
test/e2e/nb.mjs          the same for the narrowband view (and FT8: ft8-slot.mjs synthesizes a slot)
test/e2e/tx.mjs          the same for the transmit view (and the latency per symbol rate)
test/e2e/nbtx.mjs        the same for the narrowband transmit view (tone, SSB microphone, CW, FT8 CQ)
test/e2e/theatre.mjs     the DATV RX theatre mode (two slots), desktop and phone
tools/                   make-test-ts.mjs, ws-probe.mjs, build-ft8-wasm.mjs
```

## How playback works

One `Player` per receive slot owns both decoders and one clock. The sync
rules, the clocks and the audio output (`AudioStreamPlayer`) are HamUI's
`hamui/media` classes; `player.js` wires them to WebCodecs and the daemon's
messages.

* **Audio is the master clock.** Decoded audio goes to `AudioStreamPlayer`,
  whose AudioWorklet reads it from a queue of PTS-stamped buffers through a
  linear-interpolation resampler. Its `position()` (the PTS of the sample
  being played, reported with the AudioContext time and mapped through
  `getOutputTimestamp()`, so the output latency is included) is the clock.
* **Drift and jitter.** A slow PI controller on the buffer fill sets the
  resampling ratio (within ±0.5 %), so a transmitter clock some hundred ppm
  off neither grows the latency nor runs the buffer dry. On an underrun the
  worklet outputs silence and restarts at the target fill; above 3x the target
  (a burst after a stall) it drops the oldest audio back to the target in one
  step. The target is the user's setting (default 120 ms, 40-500 ms in the
  video card's options), raised automatically to cover the measured arrival
  jitter of the last 10 s. The jitter is measured on the encoded audio frame
  when it arrives (`noteArrival()`), not when the decoder delivers PCM or
  when audio held for a key frame is released (pushed with `arrival: false`):
  those would read as bursts.
* **Sound** starts only from a click or tap (the panel's "Turn sound on"
  chip, or unmuting in its control bar). Mute and volume only set the output
  gain: a muted stream keeps the audio clock.
* **Video** frames are shown when their PTS comes due on the audio clock;
  frames later than one frame interval are dropped; every `VideoFrame` is
  closed. AUs are held encoded and given to the decoder (`optimizeForLatency`)
  shortly before they are due, so the decoder never holds more than a few
  frames; if its queue still grows, non-reference frames and then everything
  up to the next key frame are skipped.
* **Without audio** (video-only service, audio codec not decodable, sound not
  switched on) the clock follows the arrival times: a PI-controlled delay that
  keeps a small jitter margin, with the same anti-growth rules.
* **Timelines.** PTS are unwrapped (33 bit). The daemon (protocol 1.1)
  numbers its timelines: the epoch at offset 48 of every video / audio
  message changes on a new timeline (acquisition, MODCOD, service / PMT, PCR
  or PTS discontinuity), not when data was dropped. So:
  * a **new epoch** starts a new timeline: decoder reset, old frames and
    buffered audio dropped, both streams restart together at the next key
    frame (audio from the key frame's stream time);
  * the discontinuity flag with the **same epoch** (this client's queue
    dropped video GOPs, or audio frames, or TS packets were lost) keeps the
    timeline: the audio plays on, video resyncs at the key frame the server
    resumes with (the decoder restarts there), and the PTS step of the
    dropped data is not taken for a jump. (Before 1.1 such a video drop
    restarted both streams and skipped the audio forward to the key frame.)
  * Without epochs (a 1.0 daemon, 48-byte headers) the old rules apply: a
    video discontinuity flag or a PTS jump over 1 s starts a new timeline;
    an audio discontinuity with a continuous PTS is only a gap.

  Video starts at the first key frame and audio at the same stream time.
  The frames carry their `epoch` into HamUI's `SyncCore`, which applies
  these rules (frames of the previous epoch that still arrive are dropped);
  its `resync` result restarts the decoder at the key frame.
* **Stats** (the video panel's Stats button): bit rates, frames shown / late /
  skipped, audio buffer fill and target, resampling ratio in ppm, underruns and
  drops, A/V offset, arrival jitter, latency from arrival in the browser to
  screen and speaker, and from the daemon's receive time stamp (`recv_us`,
  mapped with `/api/info` `clock` and `pong.mono_us`), PTS minus PCR, server
  queue drops and sequence gaps.

## Theatre mode

The DATV RX view's **Theatre** button (or the T key) gives the pictures the
whole window, always dark. The top bar carries the connection badge, ON AIR,
the RX 0 / RX 1 switch, full screen and Leave (Esc); it and the picture
titles fade after 3 s without pointer movement. There is one picture per
running slot (two only when both run, side by side or stacked, whichever is
larger: HamUI `VideoStage`). A press on the RX switch (or 0 / 1) selects that
slot; pressing the selected one again closes its picture (the last one
stays); a closed one opens again. A click on a picture selects it. The
selected picture is the selected slot (the dashboard's too) and has the
sound; the others are muted. A double click / tap on a picture makes it full
screen, F the whole theatre.

The bottom sheet (HamUI `BottomSheet`: drag or click the handle, or I)
moves between hidden, a peek line of the selected slot (state, lock steps,
MER against the MODCOD's QEF line, MODCOD, symbol rate, offset, TS rate; the
MODCOD search text while searching) and open, with tabs that mount the
dashboard's widgets again: Receiver (status with counters and the MER
history, constellation), Receiver settings (with the theatre's Automatic /
Custom playback buffer), Spectrum, Playback (the statistics rows of the
selected picture) and Events. The tab widgets are mounted only while the
sheet is open. The sheet position, the tab and the buffer are kept in
`localStorage` (`plutosat-theatre`); the widgets' options start from the
dashboard's and are kept in `plutosat-theatre-widgets`.

## Spectrum views

The wideband spectrum, the narrowband overview and the receiver zoom share
`src/ui/scope.js`:

* **dB range.** The small button at the top right of the trace shows the
  scale in use and opens the level control: **Auto** (default) puts the
  bottom 10 dB under the noise floor (20th percentile of each frame,
  smoothed) and the top 5 dB over the strongest signal: at once when a
  signal rises, back down at 3 dB/s once it has fallen 8 dB; at least
  50 dB (zoom 40 dB), in 5 dB steps, so the scale (and the waterfall,
  which repaints its history on a change) does not flicker. ▲ / ▼ set a
  reference level (top of the scale, 5 dB steps) and the range button
  cycles 30 .. 120 dB (Shift: back); either switches to manual, starting
  from the scale shown. Kept per view in this browser (`localStorage`
  `plutosat-levels`). The waterfall's colour map follows the scale: from
  10 % above its bottom to 12 % under its top (noise dark, the strongest
  signals near the top of the map instead of a white block).
* **Channel strip** (wideband plan, NB band plan): drawn only while the
  plan has something in the received span (with another RX LO or LNB LO
  the strip was an empty band between the trace and the frequency axis).
  With the strip, the trace keeps at least 56 px.

## Narrowband receive

* **Session.** Entering the Narrowband view sends `nb.open` with this
  browser's last settings (kept in the browser); leaving it sends
  `nb.close` (the channel is free for others at once). The session belongs
  to the WebSocket connection: after a reconnect the page opens a new one.
  `nb.set` carries every change, at most every 40 ms while dragging (the
  newest values merged). The page shows the wanted settings at once; the
  daemon's reply to the newest request is adopted (it may clamp or default
  something). The other users' sessions are polled (`GET /api/nb`, 2 s).
* **Tuning.** Frequencies are shown as downlink (IF + LNB LO). The dial is
  the suppressed carrier in USB / LSB and the carrier heard at the CW pitch
  in CW (api.md 6.1). A click on the overview or the zoom puts the clicked
  signal at the mode's pitch: USB dial = click - 1 kHz, LSB click + 1 kHz
  (the SSB click pitch is a setting), CW: the carrier itself. On the
  overview, pressing and dragging keeps tuning; on the zoom a drag moves the
  dial with the pointer, the wheel / two-finger scroll (HamUI's
  `wheelTune`) and the arrow keys tune in 10 Hz (CW) or 50 Hz (SSB) steps
  (arrow keys with Shift: x10; Shift + wheel pans, Ctrl + wheel zooms).
  The frequency digits tune per digit (wheel, drag, keys), the endless Tune
  knob one fine step per detent (drag, wheel, arrow keys).
* **Markers.** The overview shows this browser's receiver as HamUI's `own`
  marker (accent dial, shaded passband, "You · USB" in the top label row)
  and the other users' as `dim` markers (grey, dashed, their passbands
  shaded on the spectrum and edged on the waterfall); labels stack in three
  rows, then "+n". The zoom shows the others the same way. A mode change keeps the signal heard at the pitch where it
  was (USB -> CW moves the dial up by the CW pitch, and back). The band
  plan strip's beacons tune with their mode.
* **S-meter.** From the 10 Hz meter messages: the passband level in dBFS,
  shown as dBm = dBFS + calibration on HamUI's S scale (S9 = -73 dBm, 6 dB
  per S unit). The calibration is a setting (Settings → Narrowband),
  default -24 dB: the band noise of the simulated transponder (-93.5 dBFS
  in USB 2.7 kHz) then reads S1-S2. The board does not know the level at
  the antenna; set the calibration so that the empty band reads S1-S2.
* **Sound.** The 12 kHz int16 blocks go to `AudioStreamPlayer` with their
  arrival time (the socket stamps each message) and the sample counter as
  the stream time; its jitter-adaptive target starts at 80 ms (the
  receiver card's option, 40-300 ms; `startReserve: 0`, so it applies from
  the start). A gap (the flag, or a counter that skips) of up to 250 ms is
  played as silence at its place (`AudioStreamPlayer` `fillGaps`, counted
  in its `gaps` / `gapSeconds`); after a longer one the blocks play on
  (the buffer has run dry and restarts at the target); a new session or a
  counter going back flushes the buffer. Retunes and mode changes are no
  gaps. Clicking the Narrowband tab starts
  the sound (a user gesture); otherwise the receiver shows "Turn sound on".
* **No free channel.** With all receivers taken, `nb.open` fails
  (`no_free_channel`): the receiver card lists who holds them and offers
  "Watch the overview only" (the overview and the markers stay live) and
  "Try again".

## FT8 / FT4 decoding

The browser decodes the foreground user's receiver (this browser's
narrowband session); the daemon can also decode one background channel on
the board's ARM (`docs/api.md` 6.5, set up by an admin over the REST
API). While this browser's decoder is off, the decodes card shows the
daemon's decodes instead (the `ft8` WebSocket stream; nothing if its
decoder is not running). The card says which: "Showing the station's
background decoder (FT8 at 10489.5440 USB) ... This browser's decoder is
off", the list's subtitle "... · station decoder" and the status
"station decoder · FT8 10489.5440 · n decodes"; with this browser's decoder
on, "FT8 · in this browser · ...". "Decoding is off" only when neither
runs; a waiting or failing station decoder is named as such.

* **On / off.** "Decode: Off · FT8 · FT4" in the receiver card (kept in the
  browser). Turning it on switches the receiver to USB if it was in LSB or
  CW (the decoder searches 100 - 3100 Hz of audio; the 3 kHz filter is
  best, a slow AGC better than a fast one). The decoder runs while the
  Narrowband view is shown, whether the sound is on or not: it takes the
  same 12 kHz kind-5 blocks that go to `AudioStreamPlayer`.
* **The decoder.** plutosat-ft8's module Worker (`js/ft8-worker.js`, the
  wasm loaded by `js/ft8.js`) collects the audio, cuts it at the UTC slot
  boundaries (15 s FT8, 7.5 s FT4) and decodes each slot when it is
  complete (some 20-100 ms in a desktop browser). The worker and the
  wasm are only fetched when decoding is turned on.
* **UTC.** The board's wall clock is not used (it may say 2024). Each
  sample's UTC is derived from the browser's clock and the daemon's
  monotonic stamps (`src/nb/ft8-time.js`): the kind-5 receive stamp
  (`recvUs`, when the ring data that completed the block was read) is
  mapped to the browser's `performance.now()` with the daemon clock offset
  (`/api/info` `clock.mono_us`, `pong.mono_us`; half the round trip taken
  as the one-way delay), then to UTC with `Date.now() - performance.now()`;
  the demodulator delay (`audio_delay_ms`) is subtracted, and the sample
  counter (12000 per second) places every sample. Stamps can only be late,
  so the estimate is the minimum over the last 10 s, which also follows the
  drift between the board's sample clock and the browser's. Before the
  daemon offset is known, or without `recvUs`, the blocks' arrival times
  in the browser are used (the status line says which). **Assumption: the
  browser's clock is on UTC (NTP), as WSJT-X assumes of the PC's clock**;
  FT8 tolerates about ±2 s (the decodes' DT shows the error). The stream to
  the worker is kept contiguous (it counts samples): lost blocks and
  counter gaps are filled with silence, a clock estimate moving back drops
  as many samples.
* **Decodes.** In the "FT8 / FT4 decodes" card (HamUI `DecodeList`: rows
  per slot, CQ and messages to your call highlighted, All / CQ / To me) and,
  the newest one in a strip under the receiver's S-meter. On phones the
  layout has no decodes card: a tap on the strip opens the list under the
  S-meter (in place of the controls), another tap closes it. Clicking a
  decode selects it: its signal (tone 0 at dial + audio frequency) is
  marked on the zoom and the overview, no retune needed (no transmit).
* **My callsign** (Settings, kept in the browser): messages to it are
  highlighted, and the decoder resolves hashed calls (`<...>`) to it.
* **Quick-tune buttons**: none. The AMSAT-DL narrowband plan
  (2020-02-14) defines digimode segments (10489.540-.580 MHz up to 500 Hz,
  10489.580-.650 MHz up to 2.7 kHz) but no FT8 or FT4 frequencies; the
  segment the dial is in shows in the receiver card's status.

## DATV transmit

The DATV TX view drives the daemon's transmit slot `tx0` (api.md section
7). Everything about transmitting needs the admin role; the view is not
offered to users (the daemon refuses `/ws/tx` and the TX config to them
anyway).

* **Safety.** *Arm…* sends `tx.stream` and `tx.arm`: the daemon opens the
  core at its idle attenuation (89.75 dB, no signal) and returns a nonce
  and a summary, which the confirmation dialog shows (uplink carrier, the
  QO-100 downlink, the occupied span against the band, TX LO and NCO
  offset, symbol rate, MODCOD, attenuation, callsign, the limits). *Go on
  air* is enabled only with the checkbox ticked (and never for a signal
  outside the band); Cancel, Escape or the arm timeout switch off. The
  state is shown large (OFF / ARMED / ON AIR, red on air), and in the
  toolbar of every view. **OFF** is always there: it sends `tx.off` over
  the uplink and `POST /api/tx/0/off` (which also works from another
  admin's browser without the uplink: the toolbar's *TX OFF*).
* **PTT.** Toggle (a click goes on air, the next one releases) or hold
  (press and hold with the mouse, a finger or Space; letting go, a
  cancelled pointer or the button losing focus releases). Release goes
  back to armed; on air again uses the same confirmation until the slot
  goes off.
* **Watchdogs.** Heartbeats every 0.75 s while armed or on air (the daemon
  stops after `heartbeat_s`, 3 s). The page switches off when it is hidden
  (another tab, the phone locked) or closed (`pagehide`: `tx.off` plus a
  `sendBeacon` of the REST off; the closing uplink stops it anyway). Every
  stop that this browser did not ask for (heartbeat, disconnected, time
  limit, arm timeout, taken over, REST off, error, shutdown, page hidden)
  is shown as an alert in the control card and a toast. Sharing a Chrome
  *tab* with *Screen or window* hides this page and therefore switches
  off: share a window or the screen instead.
* **Sources.** The picture is drawn into a canvas at the encoder's size and
  frame rate (letterboxed), each frame a `VideoFrame` stamped with its
  capture time (`performance.now()`; the camera's own capture time when
  the browser reports it, `requestVideoFrameCallback` `captureTime`):
  the test pattern (colour bars, a moving bar, a flash every full second,
  the clock as text and as the clock code), the camera (`getUserMedia`)
  or a screen / window (`getDisplayMedia`). Sound: a test tone (1 kHz
  beeps of 100 ms at every full second, with the pattern's flash),
  the microphone (no echo cancellation, noise suppression or AGC; an
  AudioWorklet delivers 512-sample blocks, stamped on the sample count
  and kept on the page clock), or silence.
* **Encoders** (WebCodecs, whatever the browser offers; the choices it
  lacks are disabled, a preference it lacks falls back): H.265, H.264
  (High / Main / Constrained Baseline, the level from the picture) or
  AV1; Opus (the plan's frame duration) or AAC-LC (ADTS). `latencyMode:
  "realtime"`, `bitrateMode: "constant"` (variable where constant is not
  supported), H.264 / H.265 `format: "annexb"` (else the avcC / hvcC
  description goes in `tx.stream` and the daemon converts). Frames are
  dropped, not queued, while the encoder is behind. Key frames every
  key-frame interval (default the plan's: 2 s at 2 MS/s .. 4 s at 33 kS/s)
  and on `tx.keyframe`. Picture size, frame rate and key-frame interval
  default to the plan's `recommended`; the user can choose others.
* **Rate control.** The encoder's target is the daemon's `video_bps`
  (`tx.rate`, times the user's *Video rate* of 50-100 %), lowered by 15 %
  when the station drops video, by 5 % steps when its mux queue is more
  than half full (the swing of one PLFRAME not counted), and to what the
  encoder overshoots; it recovers by 2 % per second (reconfigured in steps
  of at least 4 %, down to 60 % of the target). Browser encoders have a
  floor (libaom realtime: ~400 B per P frame at 320x180): when the output
  stays above 1.25 x the target at the lowest rate for 3 s, every 2nd
  (then 4th) frame is encoded, the key-frame interval kept in time; back
  when far below. Without this, 33 kS/s (19 kbit/s of video) dropped video
  every few seconds. A full socket buffer (the uplink slower than the
  stream) drops video, never sound, until the next key frame.
* **Uplink.** Only while on air are the chunks sent (kind 16 / 17, the
  32-byte header with the chunk's capture time stamp and duration, the
  key flag, per-kind sequence numbers).
* **Preview.** *Sent (tx0)* plays `tx0.video` / `tx0.audio` (the TS the
  daemon sends, demultiplexed like a receive slot: what was dropped is
  missing) in the same `Player` as the receive view; *Downlink (rx0)*
  plays rx0. *Tune rx0 to TX* sets rx0 to the transmission (rate, MODCOD,
  pilots, roll-off, Gold code) at the TX offset (*Loopback*: `--sim`, or
  the AD9363 digital loopback), at the uplink frequency (*Cable (RF)*: TX1
  cabled to RX1 through an attenuator, uplink − RX LO; the RX LO moved to
  the uplink band with `PUT /api/radio`) or at the QO-100 downlink (uplink
  + 8089.5 MHz − LNB LO − RX LO); *Auto* takes the loopback as the daemon
  reports it (`loopback`, protocol 1.4), else in `--sim` only.
* **Status.** `tx.status` (5 Hz): PLFRAMEs (data, dummy, underruns,
  errors, in flight), TS capacity / out / useful / null, the media into the
  mux against the targets, the mux queue, the uplink counters and drops,
  the station's latency (queue wait + air wait), the TX thread's CPU; and
  this browser's encoder (configured and actual rate, fps, key frames,
  local drops, thinning, capture -> encoded), the rate control and the
  uplink (sent, socket buffer, round trip).

### Latency

The test pattern carries its capture time as a strip of 26 large cells
(marker, 20 bits of milliseconds, 4 check bits; `clockcode.js`); the
preview reads it back from every frame it shows (one row of the canvas),
so **glass → screen** is measured on the page's own clock. The status
also gives a **glass → air estimate**: capture -> encoded + half the
uplink round trip + the socket buffer + the daemon's `daemon_to_air_ms` +
the access unit's air time. "Glass" is the moment the frame is drawn; a
camera adds its own pipeline before that (not measured).

Measured with `tx.mjs --rates` (headless Chromium, software AV1 + Opus,
the pattern at the plan's size and rate, QPSK 2/3; median ms, p90 in
brackets):

| | 2 M | 1 M | 500 k | 333 k | 250 k | 125 k | 66 k | 33 k |
|---|---|---|---|---|---|---|---|---|
| **pluto2**, glass → tx0 preview | | 224 (234) | | 312 (328) | | 541 (547) | | 1143 (1160) |
| **pluto2**, glass → rx0 downlink screen | | 375 (386) | | 765 (795) | | 1425 (1445) | | 4744 (5431) |
| pluto2, glass → air (estimate) | | 160 | | 395 | | 891 | | 3253 |
| pluto2, `daemon_to_air_ms` | | 120 | | 351 | | 834 | | 3124 |
| `--sim`, glass → tx0 preview | 164 (170) | 245 (249) | 333 (340) | 362 (365) | 446 (450) | 544 (548) | 945 (961) | 1130 (1131) |
| `--sim`, glass → rx0 downlink screen | 249 (255) | 312 (319) | 434 (442) | 512 (515) | 730 (732) | 1344 (1347) | 1910 (1911) | 5213 (5216) |
| `--sim`, glass → air (estimate) | 119 | 154 | 265 | 385 | 495 | 864 | 1548 | 3134 |

pluto2 (2026-11-04): this front end on a PC, the daemon (this branch,
armv7 release) on the board through an SSH tunnel (round trip 14-18 ms,
33 ms at 33 kS/s), the AD9363 digital loopback (debugfs `loopback` = 1
for the session only), TX and rx0 at +1.25 MHz, attenuation 60 dB.
rx0 MER 40.6 / 43.5 / 43.2 / 39.5 dB; no video dropped at 1 M, 333 k and
125 k; at 33 kS/s three drops at the start, then every 2nd frame (the
encoder's floor); capture -> encoded 3-7 ms; TX thread 3.4-5.3 % of a
core. The downlink figure adds, to glass → air, the PLFRAME on air and
its decoding, the one frame period the demultiplexer waits for the end of
a video PES, the WebSocket and the player's playout buffer (its arrival
clock; ~100 ms); the preview figure ends when the TS is muxed (before
the air wait) plus the same player buffer. At low rates the PLFRAME
duration dominates (1 s at 33 kS/s); there the downlink figure moves by
a PLFRAME between runs. In `--sim`, too, 33 kS/s dropped two frames at
the start and then ran with every 2nd frame.

## Notes

* The LNB LO (downlink = IF + LNB LO) comes from the daemon
  (`radio.lnb_lo_hz`, one plan for everyone; an admin changes it in the
  Radio card). Only when a daemon sends none is the Settings field used
  (kept in the browser, default 9750 MHz).
* Symbol rates are chosen from the standard QO-100 values (33, 66, 125, 250,
  333, 500 kS, 1, 1.5, 2 MS), sent as integer kS; the daemon runs the exact
  rate of the nearest decimation of 12 MS/s, which the settings show next to
  the choice ("333 kS (running 333.333 kS/s, 2 x 9)").
* Admin-only controls (the Radio card, the DATV TX view) are offered only to
  admins; the daemon enforces the roles anyway.
* Receive slot 1 is shown as unavailable while `/api/info` / `/api/rx` say so
  (the toolbar's tooltip names the reason: RX core 2.0 needed, `rx_core`).
  The toolbar marks a running slot. The settings refuse a symbol rate that
  does not fit with the other slot running (both together at most
  `sym_rate.total_max`, 2.28 MS/s); the status card shows the LLR queue
  (waiting / dropped) and the iteration cap of the shared decoder.

Card height is independent of the size preset: in edit mode drag a card's
bottom-right corner, or focus it and press Shift + arrow keys. The height
snaps to half cells; the width snaps to the widths of the widget's sizes,
except for the Video and On air cards, which take any whole number of columns
and half-cell rows. Double-click the corner (or pick a size) to go back to the
preset. The height and width are saved with the layout (`h` and `w` of the
item); layouts saved with the earlier "Widget height" option
(`options._height`) are moved to `h` when they load. Live forms keep
full-sized controls and a stable scroll position while status updates arrive,
and the Events list stays on the rows being read while new events arrive.

The three spectrum widgets offer **Display levels**: Server defaults,
Automatic, or Manual. Numeric spectrum and waterfall min/max and dynamic
range fields are linked; editing a value selects Manual. Admins can change
shared defaults in the toolbar Settings, under Station spectrum defaults,
or with `PUT /api/spectrum` (`display`, API 1.7). Put them in
`[spectrum.display]` in the daemon TOML to retain them across daemon restarts.
The compact level buttons update the same saved widget options. Touch
panning and tuning clear hover readouts; mouse hover keeps them.

Video and On air widget options offer **Playback buffer**, 40–3000 ms,
for both audio and silent video. Increase it for bursty arrivals or late
frames; 1200 ms covered the large-key-frame simulator stress test. More
buffer adds the corresponding playback delay. Audio arrival jitter can
raise a smaller target automatically.

Widget regression (after build, optionally with an AV1/Opus test TS):

```sh
node test/e2e/widgets.mjs ../rust/target/release/plutosatd /path/to/av1_opus.ts
node test/e2e/stutter.mjs --daemon ../rust/target/release/plutosatd --audio --buffer-ms 1200 --secs 30
```


Channel-selector detection offers **Occupied threshold** (dB above the frame
noise floor) and **Occupied hysteresis** in widget options. Defaults come
from `spectrum.display.occupancy_threshold_db` (3 dB) and
`occupancy_hysteresis_db` (2 dB) in the daemon config. Thus a channel becomes
occupied above 3 dB and becomes free at or below 1 dB; intermediate values
keep the previous state. This stabilises colours around the boundary.
Detection and display ranges each follow the server until edited. Editing
saves a complete local group in the browser layout; choosing Server defaults
removes that group's overrides. No user override is sent to the daemon.

Playback buffering defaults to **Automatic**, preserving the original
jitter-adaptive audio target (at least 120 ms) and the 120 ms video arrival
clock. **Custom** uses the
entered 40–3000 ms value as a fixed target for sound and silent video,
without adaptive increases. Both Video and On air show the current buffer
in milliseconds next to the codec information; the selected mode and custom
value are saved in the browser widget settings. A layout saved before the
mode existed, with its own playback buffer (not 120 ms), opens in Custom
with that value.

The DATV RX **Channel level** widget shows the selected slot's channel peak
in **dBFS peak/bin**, independently of DVB-S2 lock. Its bandwidth follows
symbol rate and roll-off. It smooths power over 350 ms by default (editable),
shows a resettable Best reading, and clears stale readings after 2 seconds.
This is a calibrated FFT-bin peak, not integrated channel power: reduced
spectrum messages use max-pooling. Partial out-of-span channels and channels
narrower than the available resolution show a reason instead of a number.
For dish alignment, use manual RX gain: AGC can hide changes in input power.
The widget never changes radio settings. Existing saved DATV layouts gain
this card once; removing it afterwards keeps it removed.
