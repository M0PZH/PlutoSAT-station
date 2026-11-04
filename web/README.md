# PlutoSAT web front end

The browser UI of the PlutoSAT station (milestone M3: DATV receive). Plain
JavaScript (ES modules), built with Vite, served by `plutosatd`
(`http.web_root`). It talks to the daemon only through the protocol in
[`../docs/api.md`](../docs/api.md): REST under `/api/` and the multiplexed
WebSocket `/ws`.

UI framework: [HamUI](https://github.com/M0PZH/HamUI) (spectrum, waterfall,
channel strip, constellation, MER meter, lock steps, the video panel, forms,
dark theme), its `hamui/media` entry (A/V sync, the streamed audio player,
PTS helpers) and [HamUI-Dashboard](https://github.com/M0PZH/HamUI-Dashboard)
(the card layout: users can rearrange, resize, add and remove cards; the
layout is kept per browser, separately for wide and narrow screens).

### What comes from HamUI

Pinned in `package.json`: HamUI `cfe9232`, HamUI-Dashboard `4ac253a`.
The video panel and the media core started in this front end and moved to
HamUI at `6f8f1c9`; `cfe9232` added what this front end still lacked
(arrival times for `AudioStreamPlayer`, `setAudioAvailable`,
`statsPosition`, `analyserLevel`, the split stylesheet). Nothing is copied
here.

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
  * `SyncCore` (timelines, resync rules), `ArrivalClock`, `VideoQueue`,
    `backlogPolicy`, the PTS helpers.
  * Their unit tests live in HamUI (`npm test` there); `test/unit` here pins
    the parts of the `AudioStreamPlayer` contract the player relies on.
* Styles: `hamui/css` is aliased (`vite.config.js`) to HamUI's
  `src/css/hamui-core.css` (its `hamui/css/core`, without the VideoPanel and
  DecodeList styles), and `hamui/css/video` to `src/css/ham/video.css`. The
  DecodeList styles are not shipped.
* `bandplans.qo100Wideband` (the alias for the newest plan, currently
  `qo100Wideband2021v3`) for the channel strip.

## Requirements

* Node.js 20 or newer (developed with Node.js 24.21.0) and npm.
* For video and sound the browser needs WebCodecs (`VideoDecoder`,
  `AudioDecoder`) and `AudioWorklet`. Browsers only offer these on a
  **secure context**: HTTPS, or `http://localhost`. Plain HTTP to the
  board's LAN address works for everything except video and sound (the page
  says so). Until the daemon serves HTTPS, use an SSH tunnel:
  `ssh -L 8080:localhost:8080 root@<board>` and open `http://localhost:8080`.
* Codecs: whatever the browser's WebCodecs offers. Chrome / Edge on desktop:
  H.264, H.265 (with hardware support), AV1; AAC, Opus, MP3/MP2. Safari:
  H.264, H.265, AV1 on recent hardware; `AudioDecoder` only in recent
  versions (without it the page plays video only and says so). The page
  checks `isConfigSupported` and names what is missing.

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
npm run build        # -> dist/ (about 168 kB JS / 57 kB gzipped, 50 kB CSS / 10 kB gzipped; no web fonts, no CDN)
```

Point `plutosatd` at it: `[http] web_root = "/path/to/station/web/dist"`
(on the board the default is `/usr/share/plutosat/web`).

## Test

```sh
npm test             # unit tests (node:test): binary frames, sequence gaps, reconnect, server clock,
                     # frequency helpers, the hamui/media imports and the AudioStreamPlayer contract
                     # the player uses (A/V sync and the audio clock control are tested in HamUI)
npm run make-test-ts # test-ts/{av1_opus,h264_aac,h265_mp2}.ts with ffmpeg (30 s, 640x360, 25 fps)
npm run build
npm run e2e -- --daemon ../rust/target/debug/plutosatd --ts test-ts/av1_opus.ts --shots /tmp/shots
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
src/freq.js              downlink <-> IF <-> slot offset, symbol rate rules, formatting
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
  widgets/               dashboard cards: spectrum, video, status, constellation, control, radio, events
src/css/app.css          page layout and card internals
test/unit/               node:test unit tests
test/e2e/e2e.mjs         headless browser test against plutosatd --sim
tools/                   make-test-ts.mjs, ws-probe.mjs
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
* **Timelines.** PTS are unwrapped (33 bit). A video discontinuity flag or a
  PTS jump over 1 s starts a new timeline: decoder reset, old frames and
  buffered audio dropped, both streams restart together at the key frame
  (audio from the key frame's stream time). An audio discontinuity with a
  continuous PTS is only a gap. Video starts at the first key frame and audio
  at the same stream time.
* **Stats** (the video panel's Stats button): bit rates, frames shown / late /
  skipped, audio buffer fill and target, resampling ratio in ppm, underruns and
  drops, A/V offset, arrival jitter, latency from arrival in the browser to
  screen and speaker, and from the daemon's receive time stamp (`recv_us`,
  mapped with `/api/info` `clock` and `pong.mono_us`), PTS minus PCR, server
  queue drops and sequence gaps.

## Notes

* The LNB LO (downlink = IF + LNB LO, default 9750 MHz) is a per-browser
  setting under Settings: the daemon does not know it.
* Admin-only controls (the Radio card) are offered only to admins; the daemon
  enforces the roles anyway.
* Receive slot 1 is shown as unavailable while `/api/info` / `/api/rx` say so.
