# plutosatd API (protocol version 1.1)

`plutosatd` is the PlutoSAT back-end daemon on the board. It owns the PL
cores it drives (DVB-S2 RX, narrowband IQ channels, spectrum FFT), sets up
the AD9363, and serves

* a REST API (JSON) under `/api/` for configuration and control,
* one multiplexed WebSocket at `/ws` for all live data: JSON text messages
  (status, events, control replies) and binary messages (video / audio
  access units, constellation, spectrum) with a small header naming the
  stream,
* optionally the front-end build (static files, `http.web_root`).

Default listen address `0.0.0.0:8080` (config `http.listen`), plain HTTP
or HTTPS (`http.tls`, section 5: browsers give WebCodecs and AudioWorklet
only to secure contexts, which `http://<board>` is not; `localhost` is).
With TLS the WebSocket is `wss://<board>:8080/ws`. All JSON is
UTF-8, field names `snake_case`, frequencies in Hz, rates in S/s or bit/s,
times in seconds unless the name says otherwise (`_ms`, `_us`). Binary
values are little-endian.

Milestone M3 implements DATV receive slot 0. Slot 1 exists in the API and
reports `available: false` until the second PL receiver is in the
bitstream. Milestone M4 adds narrowband receive (section 6): up to four
users' SSB / CW receivers with 12 kHz audio, and the narrowband overview
waterfall. TX (M5) will be added as new endpoints and streams; clients
must ignore unknown JSON fields, unknown message types and unknown binary
kinds.

The protocol version is 1, minor version 1 (`hello.protocol_minor`, see
the changelog): additions only; a 1.0 client that reads the header length
of the binary messages (as section 3.4 asks) keeps working.

---

## 1. Authentication and roles

Roles, in increasing order: `none` < `user` < `admin`.

| What | Role needed |
|---|---|
| `GET /api/info`, `GET /api/session`, `POST /api/login` | none |
| reading anything else, `/ws` streams | user |
| DATV RX slot config / start / stop | user (config `auth.rx_control_role`, default `user`) |
| a narrowband session for one's own WebSocket connection (section 6) | user |
| AD9363 settings (`PUT /api/radio`), TS UDP output, spectrum settings, the narrowband overview (`PUT /api/nb`) | admin |

Passwords come from the config file (`[auth] user_password`,
`admin_password`). If `user_password` is empty, every client is `user`
without logging in (LAN receive for everyone); `admin` always needs the
admin password.

### `POST /api/login`

Request `{"password": "..."}`. The admin password gives `admin`, the user
password `user`.

* `200` `{"role": "admin", "token": "3f6c...", "expires_in": 604800}`
  and `Set-Cookie: plutosat_session=<token>; Path=/; HttpOnly; SameSite=Lax; Max-Age=604800`
* `401` `{"error": "wrong password"}` (after a 1 s delay)

The token is sent back either as the cookie (browsers) or as
`Authorization: Bearer <token>`; for `/ws` also as the query parameter
`/ws?token=<token>` (clients that cannot set headers on a WebSocket and
have no cookie). Sessions expire after `auth.session_ttl_h` hours
(default 168) without use; the daemon keeps them in memory only (a restart
logs everyone out).

### `POST /api/logout`

Ends the session, clears the cookie. `200 {}`.

### `GET /api/session`

`{"role": "user", "login_required": false, "admin_available": true}`
(`login_required`: the user password is set; `role` is what this request
has, `none` if not logged in and a password is needed).

### Errors

Every error is a JSON body `{"error": "text"}` with the status:
`400` bad request / invalid value, `401` not logged in, `403` role too
low, `404` no such slot, `409` conflict (e.g. slot not available, core
busy), `503` hardware not available.

---

## 2. REST endpoints

### `GET /api/info`

```json
{
  "server": "plutosatd 0.1.0",
  "protocol": 1,
  "adc_rate_hz": 12000000,
  "hardware": "board",                 // "board" or "sim" (simulated cores)
  "rx_slots": [ {"slot": 0, "available": true}, {"slot": 1, "available": false} ],
  "modcods": ["qpsk1/4", "qpsk1/3", "qpsk2/5", "qpsk1/2", "qpsk3/5", "qpsk2/3",
              "qpsk3/4", "qpsk4/5", "qpsk5/6", "qpsk8/9", "qpsk9/10"],
  "rolloffs": [0.35, 0.25, 0.20],
  "sym_rate": {"min": 5859.375, "max": 2400000,
               "rule": "adc_rate / (2 x sym_rate) within 100 ppm of an integer decimation R x D (1..1024) the DDC supports"},
  "spectrum": {"source": "pl", "bins": 4096, "fps_max": 60},
  "clock": {"mono_us": 5123456789, "wall_us": 1730730000123456}
}
```

`spectrum.source` is `"pl"` (the PL FFT core) or `"sim"` (simulated
spectrum, when the bitstream has no FFT core).

`clock`: the daemon's monotonic clock (CLOCK_MONOTONIC, µs) and its wall
clock (µs since the epoch), read together: `wall_us - mono_us` converts
the receive time stamps of the media messages (section 3.4) to wall
clock. (The board's wall clock may be wrong without NTP; for latency
measurements compare against `pong.mono_us` instead, section 3.3.)

Symbol rates: the ADC runs at a fixed 12 MS/s; the RX core decimates by
an integer *d* = R x D (ADC samples per 2 symbols: a CIC stage R and the
FIR decimation D, chosen by the daemon), so the supported rates are
6 MS/s / *d*: 2 M, 1.5 M, 1.2 M, 1 M, 857.1 k, ... 333.3 k (d = 18), 250 k
(24), 125 k (48), 66.67 k (90), 33.33 k (180), ... A requested rate within
0.5 % of one of these (e.g. 333000, 33000) runs at that exact rate (the
timing loop takes up the difference); the slot status reports the exact
rate in `sym_rate` (the configured one in `sym_rate_config`) and the
decimation (`decimation`: `{"cic": 2, "fir": 9, "total": 18, "text": "2 x 9"}`).
Others are rejected with `400`.

### AD9363: `GET /api/radio`, `PUT /api/radio` (admin)

```json
{
  "rx_lo_hz": 744500000,
  "adc_rate_hz": 12000000,          // read-only
  "rf_bandwidth_hz": 12000000,
  "gain_mode": "slow_attack",       // "manual" | "slow_attack" | "fast_attack" | "hybrid"
  "gain_db": 40,                    // used (and settable) in manual mode; read back otherwise
  "rssi_db": 92.5,                  // read-only, may be null (rx0)
  "rssi1_db": 90.1,                 // read-only, may be null (rx1, the narrowband polarisation)
  "lnb_lo_hz": 9750000000           // LNB LO: downlink (RF) = IF + lnb_lo_hz; only for display, one plan for all users
}
```

The default RX LO is 744.5 MHz: the QO-100 wideband transponder
(10491..10499 MHz, IF 741..749 MHz) and the narrowband transponder
(10489.5..10490.0 MHz, IF 739.5..740.0 MHz, -5.0..-4.5 MHz from the LO) are
both in the 12 MS/s band. The gain mode and manual gain apply to both RX
channels.

`PUT` takes any subset of the writable fields and returns the new state.
Changes are applied immediately and broadcast as a `radio` message.
Changing `rx_lo_hz` moves every DATV slot's signal (slots keep their
offset relative to the LO). The narrowband overview and the users'
sessions keep their absolute frequencies (their nbiq channels are retuned;
a session that falls outside the band is closed, `nb.closed` reason
`radio`).

### DATV receive slots

`GET /api/rx` → `[slot, slot]`, `GET /api/rx/{n}` → one slot:

```json
{
  "slot": 0,
  "available": true,
  "running": true,
  "config": { ... see below ... },
  "status": { ... the latest rx.status message, section 3.3 ... }
}
```

Slot configuration (`config`), all fields optional on `PUT`:

```json
{
  "offset_hz": 1250000,      // signal centre relative to the RX LO, |offset| < adc_rate / 2
  "sym_rate": 333000,        // S/s, see /api/info (runs at the exact rate of the decimation)
  "modcod": "auto",          // "qpsk1/4" .. "qpsk9/10" or "auto"
  "pilots": false,           // ignored when modcod is "auto" (the scan tries both)
  "rolloff": 0.35,           // 0.35 | 0.25 | 0.20
  "gold": 0,                 // PL scrambling Gold code 0..262142
  "iterations": 30,          // LDPC iterations 1..63
  "ddc_gain": 4,             // DDC gain 2^N, 0..8
  "scan": {                  // MODCOD "auto" timing (section 4)
    "dwell_frames": 8,
    "min_dwell_s": 0.3,
    "max_dwell_s": 12.0,
    "fail_frames": 4,
    "relock_s": 5.0,
    "order": ["qpsk2/3", "qpsk3/4", "qpsk1/2", "qpsk4/5", "qpsk5/6", "qpsk3/5",
              "qpsk8/9", "qpsk9/10", "qpsk2/5", "qpsk1/3", "qpsk1/4"]
  },
  "auto_start": false        // start this slot when the daemon starts
}
```

* `PUT /api/rx/{n}/config` (user): validates and stores (in memory only;
  the config file is not rewritten); if the slot is running it is
  restarted with the new configuration (~10 ms of register writes, then a
  new acquisition). Returns the slot object. `400` on an invalid value
  with the reason.
* `POST /api/rx/{n}/start`, `POST /api/rx/{n}/stop` (user): returns the
  slot object. Start on an unavailable slot: `409`; when the RX core is
  locked by another process (e.g. the `plutosat rx` CLI): `409`
  `{"error": "dvbs2-rx is in use by another process ..."}`.
* `GET /api/rx/{n}/status`: the latest status (section 3.3).

TS output to UDP: `GET /api/rx/{n}/udp`, `PUT /api/rx/{n}/udp` (admin):

```json
{
  "enabled": true,
  "dest": "239.255.10.1:1234",   // unicast or multicast host:port
  "ttl": 1,                      // multicast TTL
  "interface": null,             // multicast: local IPv4 address of the interface, null = default
  "packets_per_datagram": 7      // 1..7 TS packets per datagram
}
```

The full TS of the slot (every packet the deframer delivers, null packets
included) goes to the destination while the slot runs and is locked.

### Spectrum: `GET /api/spectrum`, `PUT /api/spectrum` (admin)

```json
{
  "source": "rx0",          // the wideband view: "rx0" (the AD9363 channel 0 at 12 MS/s)
  "fps": 30,                // target frames per second, 1..60
  "navg": 23,               // read-only: spectra averaged per frame now (fps and the FFT time-sharing decide it)
  "bins": 4096,             // read-only
  "bin_hz": 2929.6875,      // read-only
  "centre_hz": 744500000,   // read-only: the RX LO
  "kind": "pl",             // read-only: "pl" or "sim"
  "sources": [              // read-only: every source the FFT serves now
    {"name": "wide", "stream": "spectrum", "id": 0, "centre_hz": 744500000, "fs": 12000000, "bin_hz": 2929.6875,
     "fps_target": 30, "fps_sched": 30, "fps": 30.0, "navg": 23, "load": 0.69},
    {"name": "nb", "stream": "nb.spectrum", "id": 20, "centre_hz": 739750000, "fs": 600000, "bin_hz": 146.484375,
     "fps_target": 30, "fps_sched": 30, "fps": 30.0, "navg": 1, "load": 0.26}
  ],
  "fft_load": 0.95,         // fraction of the FFT time in use
  "overhead_ms": 1.19,      // per frame beyond the averaging (registers, result readout)
  "readout_ms": 0.87,       // reading the 4096 result words (AXI-Lite)
  "cpu_pct": 9.8            // the spectrum thread, % of one A9 core
}
```

`PUT` takes `source` and `fps`.

**Time-sharing.** The one PL FFT serves the wideband view (`spectrum`) and
the narrowband overview (`nb.spectrum`, section 6), each only while
someone subscribes. Every active source gets an equal share of the FFT
time (95 % in all, per-frame overhead included); a source that cannot use
its share (the 600 kS/s overview: one FFT frame is 7.4 ms, so at 30 fps
NAVG 1 or 2) leaves the rest to the others; NAVG follows (the wideband
view alone: NAVG 33 at 30 fps; with the overview: about 23). The sources
take turns, earliest deadline first; switching sources costs nothing
extra. `fps` is the achieved rate over the last 3 s. A source that cannot
reach its rate with NAVG 1 gets its share at a lower rate (`fps_sched`).
The 48 kHz zoom (`nb.zoom`) is computed on the ARM, not on the PL FFT.

Per client only the number of bins and the sample format differ
(`subscribe` options, section 3.2).

### `GET /api/stats` (user)

```json
{"clients": 1, "hardware": "board",
 "media_latency": {"count": 3220, "mean_ms": 1.21, "p50_ms": 1.5, "p99_ms": 4.0, "max_ms": 11.3},
 "nb_audio_latency": {"count": 4930, "mean_ms": 1.65, "p50_ms": 1.5, "p99_ms": 6.5, "max_ms": 9.0},
 "per_client": [
   {"id": 3, "role": "user", "queued_bytes": 0, "streams": ["rx0.video", "rx0.audio"],
    "queue": {"video_dropped": 0, "audio_dropped": 0, "latest_replaced": 12, "control_dropped": 0, "gaps": 0}}
 ],
 "slots": [
   {"slot": 0, "epoch": 4, "ts_packets": 330000, "video_aus": 2500, "video_bytes": 1830000, "video_skipped": 12,
    "audio_frames": 4700, "audio_bytes": 610000, "discontinuities": 3, "pts_jumps": 0, "cc_errors": 0,
    "cc_stream_errors": 0, "service": {"name": "M0XYZ", "provider": "QO-100"}},
   {"slot": 1}
 ],
 "nb": { ... "stats" of GET /api/nb ... },
 "spectrum": {"fft_load": 0.95, "sources": [ ... as GET /api/spectrum ... ]}}
```

`media_latency`: for every video / audio message sent, the time from
reading the DMA packet that completed the access unit to the end of the
WebSocket write (all clients, since the daemon started; percentiles in
0.5 ms steps). `nb_audio_latency`: the same for narrowband audio, from
reading the nbiq ring to the end of the WebSocket write. `per_client`:
each connection's queue and what it dropped (section 3.5). `slots`: the
media counters of each slot's TS path (since the slot started; `epoch`
since the daemon started; `video_skipped`: video waiting for a key frame).

---

## 3. WebSocket `/ws`

One connection per browser tab carries everything. Authentication as in
section 1 (cookie, `Authorization` header or `?token=`); without at least
`user` the upgrade is refused with `401`.

Text messages are JSON objects with a `type`. Binary messages are stream
data with the header of section 3.4.

### 3.1 Streams

| Stream name | Content | Message | Rate |
|---|---|---|---|
| `rx0.status`, `rx1.status` | receiver status | JSON `rx.status` | 5 Hz while running, 1 Hz idle |
| `rx0.constellation` | 1024 symbols | binary kind 3 | 5 Hz while running |
| `rx0.video` | video access units | binary kind 1 (+ JSON `rx.media`) | as received (25-30/s) |
| `rx0.audio` | audio frames | binary kind 2 (+ JSON `rx.media`) | as received (~20-50/s) |
| `spectrum` | wideband power spectrum (rx0) | binary kind 4 (+ JSON `spectrum.config`) | `fps` (default 30) |
| `nb.spectrum` | narrowband overview (600 kHz, 146 Hz bins) | binary kind 4, source 20 (+ JSON `nb.config`) | `nb.fps` (default 30) |
| `nb.zoom` | the client's own NB channel (48 kHz, 11.7 Hz bins) | binary kind 4, source 16..19 | `nb.zoom_fps` (11.7) |
| (session) | NB audio of the client's session | binary kind 5 | 33 per s (30 ms) |
| (session) | NB signal meter of the client's session | binary kind 6 | 10 per s |
| `radio` | AD9363 settings | JSON `radio` | on change |
| `events` | log-style events | JSON `event` | on occurrence |

`rx.config` messages (slot config / running changed), `nb.config` (the
narrowband overview changed) and `event`s are sent to every client
without subscribing. A client's narrowband session (section 6) sends its
audio and meter messages to that client without subscribing.

### 3.2 Client → server

```json
{"type": "subscribe", "streams": ["rx0.status", "rx0.video", "rx0.audio"]}
{"type": "subscribe", "streams": ["spectrum"], "spectrum": {"bins": 1024, "format": "u8"}}
{"type": "unsubscribe", "streams": ["rx0.video"]}
{"type": "ping", "id": 17}
{"type": "nb.open", "id": 3, "freq_hz": 739700000, "mode": "usb"}      // section 6
{"type": "nb.set", "freq_hz": 739701500}
{"type": "nb.close"}
```

* `subscribe` adds streams (an unknown or unavailable stream gives an
  `error` message and is skipped). Subscribing to a status stream sends
  the current status at once; subscribing to `rxN.video` / `rxN.audio`
  sends the current `rx.media`, and video starts at the next key frame.
* spectrum options: `bins` = 4096 (default), 2048, 1024 or 512 (the
  server takes the maximum of adjacent bins, so narrow carriers stay
  visible), `format` = `"f32"` (default) or `"u8"`. They apply to the
  spectrum streams (`spectrum`, `nb.spectrum`, `nb.zoom`) named in the same
  `subscribe` (to `spectrum` if it names none); each stream keeps its own.
  Sending `subscribe` again with new options changes them.
* `ping` → `pong` with the same `id` and the client's queue statistics.

### 3.3 Server → client JSON

`hello` (first message after the upgrade):

```json
{"type": "hello", "protocol": 1, "protocol_minor": 1, "server": "plutosatd 0.1.0", "role": "user",
 "client": 7,
 "streams": ["rx0.status", "rx0.constellation", "rx0.video", "rx0.audio",
             "rx1.status", ..., "spectrum", "nb.spectrum", "nb.zoom", "radio", "events"]}
```

`client`: this connection's id (a narrowband session belongs to it; REST
calls for the session name it, section 6).

`subscribed` / `unsubscribed`: `{"type": "subscribed", "streams": [...]}`
(the effective set of subscriptions after the request).

`pong`:

```json
{"type": "pong", "id": 17, "time": 1730730000.123, "mono_us": 5123456789,
 "queue": {"bytes": 12034, "video_dropped": 0, "audio_dropped": 0, "gaps": 0}}
```

`mono_us` is the daemon's monotonic clock when it answered: with the
round-trip time of the ping the front end can map the media receive
stamps (section 3.4) to its own clock.

`error`: `{"type": "error", "message": "unknown stream 'rx3.video'"}`.
Errors of `nb.*` requests also carry `code` (section 6), `request` (the
request's type) and `id` (the request's `id`, null without one).

`rx.status` (stream `rxN.status`):

```json
{
  "type": "rx.status",
  "slot": 0,
  "time": 1730730000.123,          // server time, s since the epoch
  "running": true,
  "state": "locked",               // see below
  "fs_state": "locked",            // frame sync: "search" | "check" | "locked"
  "locked": true,                  // frame sync locked and frames decode (BCH ok)
  "modcod": "qpsk2/3",             // what the core is set to now (fixed, the scan hypothesis, or the found one)
  "pilots": false,
  "modcod_auto": true,
  "scan": null,                    // or, while searching: {"index": 3, "count": 22, "pass": 1,
                                   //   "modcod": "qpsk1/2", "pilots": true, "dwell_s": 1.2, "elapsed_s": 0.4}
  "sym_rate": 333000,
  "offset_hz": 1250000,
  "freq_hz": -1834.2,              // carrier frequency offset the receiver tracks (null when not locked)
  "esn0_db": 9.4,                  // from the symbol amplitude / energy (null when not locked)
  "mer_db": 9.1,                   // from the constellation snapshot (null when not locked)
  "ber_pre": 0.0123,               // channel BER before LDPC over the last ~1 s (null: no frames)
  "ber_post": 0.0,                 // BER after LDPC (bits corrected by BCH), null: no frames
  "agc_gain": 1.31,                // digital AGC gain (linear)
  "frame_rate": 10.25,             // decoded BBFRAMEs per second
  "ts_rate_pps": 266.2,            // TS packets per second
  "ts_bitrate": 400345,            // bit/s, including null packets
  "counters": {                    // since the slot was started
    "frames": 1234, "ldpc_frames": 1230, "ldpc_failed": 2,
    "bch_corrected": 15, "bch_failed": 1, "pkt_dropped": 0,
    "fs_found": 3, "fs_flywheel": 12, "fs_lost": 1,
    "carrier_acq": 2, "false_lock": 0, "retype": 0, "overflows": 0,
    "bad": 1, "lost": 0, "crc_errors": 0, "ts_packets": 330000,
    "ts_cc_errors": 0, "discontinuities": 2, "udp_datagrams": 47140, "udp_errors": 0
  },
  "service": {"name": "M0XYZ", "provider": "QO-100"},   // from the SDT, null if none
  "error": null                    // text when state is "error"
}
```

`state`:

| state | meaning |
|---|---|
| `idle` | not running |
| `searching` | fixed MODCOD, frame sync not locked |
| `searching_modcod` | MODCOD auto: trying hypotheses (`scan` says which) |
| `acquiring` | frame sync locked, waiting for frames that decode |
| `locked` | frames decode |
| `lost` | was locked, lost it; MODCOD auto keeps the found MODCOD for `relock_s` before scanning again |
| `error` | the slot could not start or the hardware failed (`error`) |

`rx.media` (to `rxN.video` / `rxN.audio` subscribers, on subscribe and
whenever the PMT or a stream's parameters change):

```json
{
  "type": "rx.media",
  "slot": 0,
  "program": 1,
  "service": {"name": "M0XYZ", "provider": "QO-100"},
  "pcr_pid": 256,
  "video": {"pid": 256, "codec": "h265", "codec_id": 2,
            "codec_string": "hev1.1.6.L60.90"},          // WebCodecs codec string, null until known
  "audio": {"pid": 257, "codec": "aac", "codec_id": 16,
            "codec_string": "mp4a.40.2", "sample_rate": 48000, "channels": 2}
}
```

`video` / `audio` are `null` when the program has no such stream.
`codec_string` is derived from the bitstream (H.264 SPS, H.265 SPS
profile_tier_level, AV1 sequence header) when the first key frame
arrives; until then it is `null` (start the decoder on the first key
frame, when it is known).

`spectrum.config`: the object of `GET /api/spectrum` with
`"type": "spectrum.config"`, sent on subscribe and on change.

`radio`: the object of `GET /api/radio` with `"type": "radio"`.

`rx.config`: `{"type": "rx.config", "slot": 0, "running": true, "config": {...}}`.

`event`: `{"type": "event", "time": 1730730000.1, "level": "info", "source": "rx0", "message": "locked qpsk2/3 (scan 7.4 s)"}`
(levels `info`, `warn`, `error`).

### 3.4 Binary messages

Every binary message starts with this header (little-endian):

| Offset | Size | Field |
|---|---|---|
| 0 | u8 | version = 1 |
| 1 | u8 | kind: 1 video AU, 2 audio frame, 3 constellation, 4 spectrum, 5 NB audio, 6 NB meter |
| 2 | u8 | source: RX slot (kinds 1-3), spectrum source id (kind 4: 0 = rx0, 1 = rx1, 16 + c = nbiq channel c: 16..19 a user's zoom, 20 the NB overview), nbiq channel 0..3 (kinds 5, 6) |
| 3 | u8 | flags (below) |
| 4 | u16 | header length H; the payload starts at byte H (read it, do not assume the sizes below: later versions may append fields) |
| 6 | u16 | codec id (kinds 1, 2) or sample format (kinds 3, 4, 5) |
| 8 | u32 | sequence number, per stream, +1 per message the server produced (gaps = messages dropped for this client) |
| 12 | u32 | kind-specific (below) |
| 16 | i64 | timestamp: kinds 1, 2: PTS in 90 kHz units (33-bit value as in the TS, -1 = none); kinds 3, 4: server time in µs since the epoch; kinds 5, 6: audio sample counter (below) |

Flags: bit 0 key frame (video; always set for audio, NB audio), bit 1
discontinuity (NB audio: gap, section 6.4), bit 2 constellation source is
the timing loop output (before carrier recovery).

Discontinuity (bit 1) on video / audio: the front end must reset its
timeline (audio clock, A/V offset) and, for video, its decoder. It is set
on the first message of a stream

* after subscribing to it (the start of this client's timeline),
* on both streams after: the TS `discontinuity_indicator` on the video,
  audio or PCR PID; a PCR jump (backwards, or more than 1 s between two
  PCRs); loss of lock and re-acquisition; a MODCOD change (scan or
  config); a PMT / service change; a (re)start of the slot,
* on one stream only after: a PTS (video: DTS) jump of that stream
  (backwards, or forward by more than 2 s); lost TS packets on its PID
  (continuity counter error),
* after messages this client's queue dropped (section 3.5).

Around a timeline jump in the TS (e.g. a looped transmission) audio may
carry the flag twice: on the first frame after the PCR jump, and again on
the first frame of the new timeline if frames of the old one were still in
flight.

Video after a discontinuity always resumes on a key frame (the server
skips video up to the next key frame), so a discontinuous video message is
a key frame; audio resumes with the next frame.

**Timeline epoch** (1.1, offset 48 of kinds 1 and 2): a per-slot counter,
+1 whenever a new timeline starts: (re)acquisition after a loss of lock, a
(re)start of the slot or a MODCOD change, a PMT / service change, the TS
`discontinuity_indicator`, a PCR jump, a PTS / DTS jump of either stream.
It is *not* changed by queue drops (3.5) or lost TS packets (CC errors):
those only set the discontinuity flag. So a front end that sees the flag
with the *same* epoch knows the timeline is intact (some video or audio
was dropped: keep the audio playing, wait for the key frame), and with a
*new* epoch that it must reset both (audio clock, A/V offset, decoder).
The counter continues across slot restarts (it starts at 1 with the first
media message after the daemon started) and wraps at 2^32.

Codec ids: 0 unknown, 1 H.264, 2 H.265, 3 AV1, 4 MPEG-2 video,
16 AAC (ADTS), 17 AAC LATM, 18 MPEG audio (MP2/MP3), 19 Opus, 20 AC-3.

**Kind 1, video access unit** (H = 56; 48 in 1.0):

| Offset | Size | Field |
|---|---|---|
| 12 | u32 | PID |
| 24 | i64 | DTS, 90 kHz (-1 = none, then DTS = PTS) |
| 32 | i64 | PCR: the last PCR of the program before this access unit, in 90 kHz units (PCR base, same clock as PTS), -1 = none yet |
| 40 | i64 | receive time: the daemon's monotonic clock (µs, see `/api/info` `clock`) when it read the DMA packet that completed this access unit |
| 48 | u32 | timeline epoch (above) |
| 52 | u32 | reserved (0) |

Payload: one access unit as carried in the PES: H.264 / H.265 in Annex B
byte-stream format (start codes, parameter sets in band before key
frames); AV1 as a temporal unit of OBUs in the low-overhead format. This is
what WebCodecs `EncodedVideoChunk` takes for `avc1` / `hev1` / `av01`
without a `description`. PTS values wrap at 2^33 (26.5 h).

**Kind 2, audio frame** (H = 56; 48 in 1.0):

| Offset | Size | Field |
|---|---|---|
| 12 | u32 | PID |
| 24 | u32 | sample rate, Hz (0 = unknown) |
| 28 | u16 | channels (0 = unknown) |
| 30 | u16 | samples per channel in this frame (0 = unknown) |
| 32 | i64 | PCR as for video (90 kHz, -1 = none) |
| 40 | i64 | receive time as for video (monotonic µs) |
| 48 | u32 | timeline epoch (above) |
| 52 | u32 | reserved (0) |

Payload: one codec frame. AAC: one ADTS frame with its header (WebCodecs
`mp4a.40.x` without `description` takes ADTS). Opus: one Opus packet (the
TS control header removed). MPEG audio: one frame with its header. A PES
holding several frames is split by the server; each frame gets its own
PTS (PES PTS + preceding samples). AAC LATM and AC-3 are passed as whole
PES payloads (no WebCodecs support; the front end may ignore them).

**Kind 3, constellation** (H = 24):

| Offset | Size | Field |
|---|---|---|
| 6 | u16 | format = 1 (i16 pairs) |
| 12 | u32 | number of symbols N (1024) |

Payload: N x (i16 I, i16 Q), consecutive symbols. Scale: the receiver's
AGC holds the symbol power at 2^25, so ideal QPSK points sit near
(±4096, ±4096); full scale ±32767.

**Kind 4, spectrum** (H = 56):

| Offset | Size | Field |
|---|---|---|
| 6 | u16 | format: 1 = f32 dB, 2 = u8 |
| 12 | u32 | number of bins N |
| 24 | f64 | centre frequency, Hz (RX LO for rx0) |
| 32 | f64 | bin width, Hz (the span is N x bin width) |
| 40 | f32 | u8 format: dB of value 0 (offset); f32: 0 |
| 44 | f32 | u8 format: dB per step; f32: 1 |
| 48 | u16 | spectra averaged (NAVG) |
| 50 | u8 | unit: 0 = dBFS (0 dB = a full-scale tone in one bin) |
| 51 | u8 | flags: bit 0 simulated, bit 1 overflow in the FFT, bit 2 saturated |
| 52 | u32 | reserved |

Payload: N values, lowest frequency first; bin k (0..N-1) is centred at
`centre + (k - N/2) x bin_width`. f32: dB directly. u8: dB = offset + v x
step (the server uses offset -140 dB, step 0.5 dB: -140..-12.5 dBFS; 0
also means "at or below the offset"). Every source has the same reference
(0 dBFS = a full-scale ADC tone in one bin); the narrowband sources carry
their own centre (the overview's or the user channel's centre, absolute
IF Hz) and bin width (146.48 Hz, 11.72 Hz). The sequence number counts per
source.

**Kind 5, narrowband audio** (H = 48), only to the session's client:

| Offset | Size | Field |
|---|---|---|
| 2 | u8 | nbiq channel of the session (0..3) |
| 3 | u8 | flags: bit 0 always, bit 1 gap (audio before this message is missing) |
| 6 | u16 | format = 1: int16 little-endian, mono |
| 8 | u32 | sequence number: +1 per message the session produced (gaps = messages dropped for this client) |
| 12 | u32 | number of samples N |
| 16 | i64 | sample counter: index of the first sample at 12 kHz since the session opened (it counts lost samples too, so it is a time axis: 12000 per second) |
| 24 | u32 | sample rate, Hz (12000) |
| 28 | u16 | channels (1) |
| 30 | u16 | reserved |
| 32 | i64 | receive time: the daemon's monotonic clock (µs) when it read the nbiq ring data that completed this block |
| 40 | u32 | session id |
| 44 | u32 | reserved |

Payload: N int16 samples (360 = 30 ms by default, `nb.audio_block_ms`).
Full scale ±32767; the AGC aims at peaks of about -10 dBFS.

**Kind 6, narrowband signal meter** (H = 48, no payload), 10 per second
(`nb.meter_hz`), to the session's client; "latest only" in the queue:

| Offset | Size | Field |
|---|---|---|
| 2 | u8 | nbiq channel (0..3) |
| 8 | u32 | sequence number |
| 12 | u32 | session id |
| 16 | i64 | audio sample counter at the end of the interval (as kind 5) |
| 24 | f32 | level in the receive passband, dBFS (RMS over the interval) |
| 28 | f32 | peak in the passband, dBFS |
| 32 | f32 | power of the whole 48 kHz channel, dBFS |
| 36 | f32 | AGC gain, dB (the manual gain with the AGC off) |
| 40 | i64 | daemon monotonic time (µs) of the ring read |

dBFS here is the spectra's reference: 0 dBFS = a full-scale ADC tone (the
passband level of a carrier is its level in the spectrum). The passband
level is measured on the demodulated audio before the AGC (the audio
power divided by the AGC gain), so it includes the receive filter: a
carrier inside the passband reads its own level, noise reads the noise in
the filter bandwidth. S units are up to the front end.

### 3.5 Per-client queues (what a slow client sees)

Each client has one bounded send queue; the receiver and the other
clients are never blocked by it. Video and audio of a slot are in ONE
ordered queue, interleaved in TS arrival order (the order in which the
access units complete in the demultiplexer), and are sent in that order:
audio and video cannot drift apart in the server.

* **Video**: when the queued video of a slot exceeds `ws.video_max_bytes`
  (default 1.5 MB) or spans more than `ws.video_max_ms` (default 1500 ms
  of PTS), the server removes the oldest video access units up to the next
  queued key frame (whole GOPs). Only video is removed: the audio frames
  between them stay, in order. If no key frame is queued, all queued video
  is removed and new video is skipped until the next key frame. The first
  video message after a drop carries the discontinuity flag (and is a key
  frame).
* **Audio** is not dropped in that case; it is capped separately at
  `ws.audio_max_ms` (default 2000 ms) / `ws.audio_max_bytes` (512 kB),
  beyond which the oldest frames are dropped (discontinuity flag on the
  next one).
* **Narrowband audio** is real time: when a client's queued audio of its
  session spans more than `nb.audio_max_ms` (default 200 ms), the oldest
  blocks are dropped; the next one carries the gap flag and its sample
  counter (and sequence number) shows how much is missing. It shares the
  ordered media queue with DATV video and audio (a client watching DATV on
  a slow link gets the NB audio after the video queued before it).
* **Status, constellation, spectrum, NB meter**: only the newest message
  of each stream is queued; an unsent older one is replaced.
* **JSON control messages** (replies, events, config) are always queued
  (at most 256; then the oldest are dropped) and go before everything else.
* A client that does not read at all for `ws.stall_s` (default 30 s) is
  disconnected.

### 3.6 Latency

* Each access unit is queued the moment the demultiplexer completes it and
  written to the socket at once: no batching timers, TCP_NODELAY on every
  connection. The receiver reads the DMA every half frame, at most every
  5 ms.
* An audio PES carries its length, so it completes with its last TS
  packet. A video PES in DVB is normally unbounded (PES_packet_length 0):
  it is complete only when the next PES of that PID starts, i.e. about one
  frame period (40 ms at 25 fps) after its last byte arrived. This is
  inherent in the TS; every demultiplexer has it.
* Measured on the board (1 MS/s QPSK 2/3, H.265 640x360 + AAC, one client
  on all streams, PL FFT spectrum): DMA read -> end of the WebSocket write
  1.17 ms mean, 3 ms p99, 7.4 ms max (`GET /api/stats`).
* Narrowband audio: the daemon reads the nbiq rings every 10 ms (the core's
  interrupt) and sends a block as soon as it has 360 samples (30 ms).
  From the antenna: the nbiq filters (~1.3 ms), up to 10 ms in the ring,
  the demodulator's filters and the AGC look-ahead (~9 ms for SSB,
  `audio_delay_ms` of the session), the block (up to 30 ms, 15 ms on
  average), then ring read -> end of the WebSocket write: measured on the
  board with four sessions and both spectra 1.65 ms mean, 6.5 ms p99,
  9 ms max (`nb_audio_latency`).

---

## 4. MODCOD "auto"

The PL receiver must be told the MODCOD and pilot setting (its frame sync
correlates the expected PLHEADER). With `modcod: "auto"` the daemon scans:

* While not locked it cycles through the hypotheses: the 11 QPSK MODCODs
  in `scan.order`, each with pilots off and on (22 hypotheses, pilots-off
  first for each MODCOD), then starts over (`pass` + 1).
* Each hypothesis gets `dwell = clamp(dwell_frames x T_frame, min_dwell_s,
  max_dwell_s)`, with `T_frame = plframe_symbols(pilots) / sym_rate`
  (32490 or 33282 symbols: 97.6 ms at 333 kS/s, 32.5 ms at 1 MS/s). If
  frame sync locks but `fail_frames` frames in a row fail to decode, it moves
  on early. (On the board the PL frame sync locks on every hypothesis of the
  right symbol rate and Gold code, whatever MODCOD and pilots it was told,
  so only decoding tells them apart.)
* It stops on the first hypothesis where frames decode (BCH ok); `state`
  becomes `locked` and `modcod`/`pilots` report the result.
* After a loss of lock it keeps the found MODCOD for `relock_s` (default
  5 s), then scans again starting with the last found MODCOD.

Measured on the board at 1 MS/s (digital loopback): qpsk2/3 (first in the
order) 0.26 s, qpsk1/2 1.5 s, qpsk1/4 pilots off 7.4 s, qpsk1/4 pilots on
(the last hypothesis) 7.0 s (once 13.9 s: found only in the second pass).
At 333 kS/s expect up to about 3x that.

---

## 5. Configuration file

`/etc/plutosat/plutosatd.toml` (option `-c`); every key has a default.

```toml
[http]
listen = "0.0.0.0:8080"
web_root = "/usr/share/plutosat/web"   # serve the front end ("" = off)
tls = "off"                   # "off", "on" (tls_cert + tls_key), "auto" (those, or a self-signed certificate)
tls_cert = ""                 # PEM certificate chain
tls_key = ""                  # PEM private key
redirect_listen = ""          # with TLS: plain HTTP here redirects to HTTPS (e.g. "0.0.0.0:80")

[auth]
user_password = ""            # empty: no login needed to receive
admin_password = "change-me"
session_ttl_h = 168
rx_control_role = "user"      # "user" or "admin"

[radio]
rx_lo_hz = 744500000
adc_rate_hz = 12000000
rf_bandwidth_hz = 12000000
gain_mode = "slow_attack"     # rx0 and rx1
gain_db = 40
manage = true                 # false: leave the AD9363 alone
lnb_lo_hz = 9750000000        # display only: downlink = IF + lnb_lo_hz

[rx0]                         # same keys as the slot config of section 2
sym_rate = 333000
offset_hz = 0
modcod = "auto"
auto_start = false
[rx0.udp]
enabled = false
dest = "239.255.10.1:1234"

[spectrum]
source = "rx0"
fps = 30

[nb]                          # narrowband receive (section 6)
enabled = true
source = "rx1"                # AD9363 channel of the narrowband polarisation
centre_hz = 739750000         # overview centre (IF; admin: PUT /api/nb)
fps = 30                      # overview waterfall
zoom_fps = 11.7               # a user's zoom (4096 points of 48 kHz; above 11.7 the frames overlap)
user_channels = 4             # 1..4 (the rest is left for background decoders)
audio_block_ms = 30
audio_max_ms = 200            # per-client real-time audio queue
meter_hz = 10
recentre_hz = 12000           # fine tuning range before the nbiq channel is moved
linger_s = 3                  # keep the core this long after the last user

[ws]
video_max_bytes = 1500000
video_max_ms = 1500
audio_max_ms = 2000
audio_max_bytes = 512000
stall_s = 30

[hardware]
mode = "board"                # "board" or "sim" (simulated cores, for front-end development on a PC)
# sim_ts = "/path/to/file.ts" # sim: TS played through the simulated receiver
```

`plutosatd --sim` runs the whole daemon against simulated hardware on a
Linux host (macOS untested) (a fake DVB-S2 receiver that "receives" `sim_ts` or a
generated test stream, a simulated spectrum, a fake AD9363, a fake nbiq
core with a synthetic QO-100 narrowband transponder: the CW beacons at
10489.505 / 10489.995 MHz, a PSK beacon at 10489.750, keyed CW and
voice-like SSB stations over noise; its overview and zooms are FFTs of the
simulated channel samples), with the same API, for front-end development.

**HTTPS.** With `tls = "auto"` and no `tls_cert` / `tls_key`, the daemon
makes a self-signed certificate on the first start, for `localhost`, the
host name (and `<name>.local`) and every interface address, and keeps it
next to the config file (`plutosatd-tls-cert.pem`, `plutosatd-tls-key.pem`
(mode 0600), `plutosatd-tls-names.txt`); it makes a new one when an
address or name is no longer in it. Browsers ask once to accept it.
`tls = "on"` needs `tls_cert` and `tls_key`. The board's config should use
`tls = "auto"` and `redirect_listen = "0.0.0.0:80"`.

---

## 6. Narrowband receive

The narrowband polarisation (AD9363 `rx1` by default, `nb.source`) feeds
the PL narrowband core (nbiq): five channels, each with its own NCO and
filters, written to rings in DDR. The daemon uses them like this:

| nbiq channel | rate | use |
|---|---|---|
| 0..3 | 48 kS/s | the users' receivers: one channel per session, at most 4 at once |
| 4 | 600 kS/s | the overview of the transponder: the PL FFT's `nb.spectrum` (146.5 Hz bins, 600 kHz span) |

A session demodulates on the ARM (USB, LSB, CW; AGC) and sends 12 kHz
mono int16 audio to its client (192 kbit/s; no codec). The browser plays
it (WebAudio) with its own volume / mute.

All frequencies are AD9363 RF (IF) Hz, as the LO: the transponder
10489.5..10490.0 MHz is 739.5..740.0 MHz with the 9750 MHz LNB. The
downlink frequency is IF + `radio.lnb_lo_hz` (one plan for everyone);
the daemon reports `downlink_hz` / `downlink_centre_hz` for convenience.

**Sessions** belong to a WebSocket connection (`hello.client`): its audio
and meter go there, and the session ends when the connection closes. Any
logged-in user may open one for their own connection (WebSocket
`nb.open`, or REST with the `client` id: the request must carry the same
login token as the connection, or come from an admin). One session per
connection; a fifth one while four are open gets
`{"code": "no_free_channel"}` (WebSocket `error`, REST `409`). The core
is owned by the daemon while a session exists or someone watches the
overview, and released 3 s (`nb.linger_s`) after that (so `plutosat nbiq`
can use it then; while the CLI holds it, `nb.open` fails with code `busy`).

### 6.1 Session settings

```json
{
  "freq_hz": 739700000,     // dial: the (suppressed) carrier for USB / LSB; the carrier that sounds at the pitch for CW.
                            //   Within the overview (centre_hz +- 300 kHz); 0 or missing on nb.open: the overview centre
  "mode": "usb",            // "usb" | "lsb" | "cw"
  "filter_hz": 2700,        // SSB 2400 | 2700 | 3000 (audio 300..2700, 200..2900, 150..3150 Hz); CW 200 | 500 (around the pitch).
                            //   A mode change without filter_hz picks the mode's default (2700, 500) if the old one does not fit
  "agc": "medium",          // "fast" | "medium" | "slow" | "off"
  "manual_gain_db": 50,     // gain with "off": audio = IQ x gain
  "cw_pitch_hz": 700        // 300..1200
}
```

AGC presets: attack (look-ahead) 4 ms; hang / decay: fast 100 / 100 ms,
medium 300 / 250 ms, slow 1000 / 500 ms; the gain is limited to 70 dB.

The session object (`nb.session`, REST):

```json
{
  "id": 3, "client": 7, "channel": 1,
  "config": { ... the settings above ... },
  "freq_hz": 739700000, "downlink_hz": 10489700000, "mode": "usb", "filter_hz": 2700, "agc": "medium",
  "passband_hz": [739700200, 739702900],     // RF passband: draw it on the waterfall
  "audio_passband_hz": [200, 2900],
  "channel_centre_hz": 739701550.4,          // the nbiq channel's centre (the zoom's centre)
  "tune_hz": -1550.4,                         // dial - channel centre
  "recentres": 0,                             // times the nbiq channel was moved
  "lost_samples": 0,                          // 48 kHz samples lost (ring overruns)
  "audio_delay_ms": 9.3,                      // demodulator filters + AGC look-ahead
  "created": 1730730000.123
}
```

**Tuning.** A change of `freq_hz` inside the channel is done by the
fine-tune NCO on the ARM (phase-continuous: dragging the VFO gives no
clicks or gaps). When the passband centre gets more than `recentre_hz`
(12 kHz) from the channel centre, the channel's NCO is moved to it (one
register write, phase-continuous in the core, applied in the audio at the
sample where it takes effect); the other channels are never touched (the
filters of all five channels are designed once, for all of them in use).
Mode / filter changes keep the audio running (the channel filter restarts:
a few ms); an AGC change restarts the demodulator.

### 6.2 REST

`GET /api/nb` (user): the narrowband configuration, the channel table, the
sessions and statistics:

```json
{
  "available": true, "enabled": true, "running": true, "error": null,
  "source": "rx1", "centre_hz": 739750000, "offset_hz": -4750000, "rx_lo_hz": 744500000,
  "lnb_lo_hz": 9750000000, "downlink_centre_hz": 10489750000,
  "rate_hz": 600000, "span_hz": 600000, "bins": 4096, "bin_hz": 146.484375, "fps": 30,
  "vfo_min_hz": 739450000, "vfo_max_hz": 740050000,
  "channels": 4, "channels_free": 2, "channel_rate_hz": 48000,
  "zoom": {"rate_hz": 48000, "bins": 4096, "bin_hz": 11.71875, "fps": 11.7, "computed": "arm"},
  "audio": {"rate": 12000, "format": "s16le", "channels": 1, "block_samples": 360, "max_queue_ms": 200},
  "meter_hz": 10, "recentre_hz": 12000,
  "modes": ["usb", "lsb", "cw"],
  "filters": {"usb": [2400, 2700, 3000], "lsb": [2400, 2700, 3000], "cw": [200, 500]},
  "agc": ["fast", "medium", "slow", "off"],
  "defaults": { ... session settings ... },
  "channel_table": [
    {"channel": 0, "state": "session", "owner": {"kind": "session", "id": 3}, "session": 3},
    {"channel": 1, "state": "free", "owner": null},
    {"channel": 2, "state": "reserved", "owner": {"kind": "background", "name": "ft8"}},
    {"channel": 3, "state": "free", "owner": null},
    {"channel": 4, "state": "overview"}
  ],
  "sessions": [ ... session objects ... ],
  "stats": {"cpu_pct": 15.2, "periods_per_s": 100, "fir_load": 0.798, "core_drops": [0, 0, 0, 0, 0],
            "sessions": [{"id": 3, "channel": 0, "cpu_pct": 3.4, "lost_samples": 0, "audio_blocks": 1137, "recentres": 0}]}
}
```

(`stats.cpu_pct`: the narrowband thread, % of one A9 core: ring reads,
demodulation, zooms; per session its share.)

`PUT /api/nb` (admin): `centre_hz` (the overview stays within LO +-
5.7 MHz, else `400`), `source` (`"rx0"` / `"rx1"`: all narrowband
channels restart on the new input, the sessions keep running with a gap),
`fps`, `zoom_fps`. Returns the object above; every client gets `nb.config`.

`GET /api/nb/sessions` (user): all sessions (everyone may see where the
others listen). `POST /api/nb/sessions` (user):
`{"client": 7, "freq_hz": ..., "mode": ...}` opens a session for
WebSocket connection 7 (`201` and the session object; the connection also
gets `nb.session`). `GET`, `PUT` (partial settings), `DELETE
/api/nb/sessions/{id}`: the owner's login or admin. Errors: `400`
`invalid`, `404` `no_session`, `409` `no_free_channel` / `busy`, `503`
`unavailable`, as `{"error": "...", "code": "..."}`.

### 6.3 WebSocket

Requests (the optional `id` comes back as `request_id` / `id`):

```json
{"type": "nb.open", "id": 1, "freq_hz": 739700000, "mode": "usb", "filter_hz": 2700, "agc": "medium"}
{"type": "nb.set", "id": 2, "freq_hz": 739702100}            // any subset of the settings
{"type": "nb.close"}
```

`nb.open` on a connection that has a session applies the settings to it.
Replies: `{"type": "nb.session", "request_id": 1, ...session object...}`,
or `error` with `code` (`no_free_channel`, `invalid`, `busy`,
`no_session`, `unavailable`), `request` and `id`. The session's
connection also gets `nb.session` when the session changes by other means
(REST, an LO change), and `{"type": "nb.closed", "id": 3, "reason": "closed"}`
when it ends (reasons `closed`, `radio`: the LO moved it out of the band,
`error`: the core failed, `shutdown`).

`nb.config`: the object of `GET /api/nb` without the tables, with
`"type": "nb.config"`; to `nb.spectrum` / `nb.zoom` subscribers on
subscribe, to everyone on change.

Streams: `nb.spectrum` (the overview, binary kind 4, source 20, centre and
bin width in each frame), `nb.zoom` (the client's own session's channel:
source 16 + channel, 48 kHz span around `channel_centre_hz`, 11.7 Hz bins,
computed on the ARM from the session's samples; nothing without a
session). Audio (kind 5) and meter (kind 6) need no subscription.

### 6.4 Playing the audio

* Blocks of 360 samples (30 ms) arrive about every 30 ms (the daemon reads
  the core every 10 ms: blocks come in bursts of 1-2 with 10-20 ms
  jitter). A jitter buffer of 60-100 ms is enough on a LAN.
* The sample counter is the time axis (12000 per second, from 0 at
  `nb.open`); consecutive blocks continue it. A gap (flag bit 1) means
  audio before the block is missing: the first block of a session, a ring
  overrun (`lost_samples`), or blocks dropped in this client's queue
  (more than 200 ms behind; the sequence number shows how many). Play the
  block at its counter position (insert silence or skip ahead), do not
  stretch.
* A retune, mode or filter change is no gap.

### 6.5 Background decoders (later)

FT8 / FT4 decoders are not in this milestone. The channel allocator knows
owners of the kind `background` (shown as `"reserved"` in the channel
table): such a decoder will take one of the four user channels (then three
users fit) and read its ring the same way, once per period, in the same
thread; `nb.user_channels` can keep channels out of the users' reach.

### 6.6 Measured on the board

pluto2 (2026-11-04), digital loopback, a test carrier at -2.0 dBFS,
`nb.source = "rx0"` (the AD9363's digital loopback feeds rx0 only: rx1
delivers zeros then), four USB sessions tuned so that the carrier sounds
at 1000, 1200, 1400, 1600 Hz (session 0 opened 30 kHz away and tuned
there: one re-centre), both spectra at 30 fps; daemon CPU from /proc (one
A9 core = 100 %):

| | CPU (daemon) | narrowband thread |
|---|---|---|
| 1 session | 5.3 % | 3.9 % |
| 4 sessions | 20.7 % | 14.6 % (3.3-3.4 % per session) |
| 4 sessions + overview + wideband spectrum (30 fps each) | 33.6 % | 14.9 % (spectrum thread 9.8 %) |
| as above + a zoom (11.7 fps) | 38.9 % | 19.3 % (the zoom: +4.3 %) |
| spectra only | 13.2 % | 0.7 % (spectrum thread 9.3 %) |

The rest is the network side (the tokio thread: WebSocket writes, about
1.5 % per audio client and per 30 fps f32 spectrum stream). Audio tones
at the expected frequencies (to 0.25 Hz), no gaps, 33.3 messages/s;
meters: passband -1.99 dBFS, channel -2.00 dBFS; ring read -> WebSocket
write 1.56 ms mean, 6.5 ms p99, 8.9 ms max; overview peak -2.24 dBFS
(0.25 dB scalloping), wideband -2.04, zoom -2.01. FFT: wideband NAVG 25,
overview NAVG 1, both at 30.0 fps, 94.5 % of the FFT in use; the result
readout over AXI-Lite takes 0.87 ms per frame (60 frames/s: 5 % of the FFT
time; with the dB conversion and encoding it is the spectrum thread's
9.3 % of a core).

---|---|---|
| 1 session | 5.9 % | 4.3 % |
| 4 sessions | 21.4 % | 15.1 % (3.4-3.8 % per session) |
| 4 sessions + overview + wideband spectrum (30 fps each) | 34.7 % | 15.6 % (spectrum thread 9.8 %) |
| as above + a zoom (11.7 fps) | 39.2 % | 19.6 % (the zoom: +4.4 %) |
| spectra only | 13.1 % | 0.7 % (spectrum thread 9.3 %) |

The rest is the network side (the tokio thread: WebSocket writes, about
1.5 % per audio client and per 30 fps f32 spectrum stream). Audio tones came out at
the expected frequencies (to 0.25 Hz), no gaps, 33.3 messages/s; meters:
passband -3.01 dBFS, channel -3.02 dBFS; ring read -> WebSocket write
1.65 ms mean, 6.5 ms p99, 9 ms max; overview peak -3.27 dBFS (0.25 dB
scalloping), wideband -3.07 dBFS. FFT: wideband NAVG 16-25 and overview
NAVG 1-2, both at 30.0 fps, 95 % of the FFT in use; result readout over
AXI-Lite 0.87 ms per frame (60 frames/s: 5 % of the FFT time, part of the
spectrum thread's 9.8 %).

---

## Changelog

* v1 draft (2026-11-04): first version.
* v1 draft 2 (2026-11-04), A/V sync: video and audio headers are 40 bytes
  (PCR in 90 kHz units added at offset 32 of both); the discontinuity flag
  rules of section 3.4 (TS discontinuity_indicator, PCR / PTS jumps, lost
  data, lock / MODCOD / service changes, queue drops); one ordered
  audio + video queue per client (section 3.5); audio PES split into frames
  with their own PTS.
* v1 draft 3 (2026-11-04), latency: video and audio headers are 48 bytes
  (receive time stamp, monotonic µs, at offset 40); `/api/info` `clock`
  and `pong.mono_us` for mapping it; `GET /api/stats` (measured DMA ->
  WebSocket latency); section 3.6 (no batching, TCP_NODELAY, 5 ms DMA
  poll, the one-frame completion delay of unbounded video PES).
  Discontinuity: also on the first message after subscribing; PTS jumps and
  CC errors flag only their own stream (section 3.4). `counters` gained
  `discontinuities`. Scan defaults `dwell_frames` 8, `fail_frames` 4; the
  frame sync locks on any hypothesis of the right rate (section 4). A
  per-slot TS WebSocket was discussed and is NOT provided (the front end
  uses the access units on `/ws`).
* v1.1 (2026-11-04), narrowband receive (M4) and fixes. Additions only (a
  1.0 client that reads the header length keeps working):
  * section 6: narrowband sessions (REST `/api/nb`, `/api/nb/sessions`;
    WebSocket `nb.open` / `nb.set` / `nb.close`, `nb.session`, `nb.closed`,
    `nb.config`; error `code`s), binary kinds 5 (NB audio, 12 kHz int16
    PCM, 30 ms blocks, sequence number and sample counter, gap flag) and 6
    (signal meter, 10 Hz), streams `nb.spectrum` (the 600 kHz overview,
    source 20) and `nb.zoom` (a session's 48 kHz channel, sources 16..19);
    real-time audio queue of 200 ms per client (3.5);
  * `hello`: `protocol_minor` (1) and `client` (the connection's id);
  * the FFT is time-shared between the wideband view and the overview
    (2, "Spectrum"): 30 fps each by default (`spectrum.fps`, `nb.fps`,
    1..60), NAVG adapted, `GET /api/spectrum` `sources`, `fft_load`,
    `readout_ms`, `cpu_pct`; spectrum options per stream (3.2);
  * video / audio headers 56 bytes: the timeline epoch at offset 48 (3.4):
    it changes on a new timeline (acquisition, MODCOD, service / PMT, PCR
    or PTS discontinuity), not on queue drops or CC errors, which keep
    setting the discontinuity flag;
  * `GET /api/stats`: `per_client` queue drops, `slots` media counters,
    `nb_audio_latency`, `nb`, `spectrum`;
  * `radio`: `lnb_lo_hz` (admin), `rssi1_db`; the default RX LO is
    744.5 MHz; the gain settings apply to rx1 too;
  * HTTPS: `http.tls` ("off" / "on" / "auto": a self-signed certificate
    made once next to the config), `tls_cert`, `tls_key`,
    `redirect_listen` (5);
  * symbol rates down to 33.3 kS/s and below (the RX DDC's CIC): rates
    within 0.5 % of fs / (2 R D) run at that exact rate; the status shows
    `sym_rate` (exact), `sym_rate_config`, `decimation` (R x D);
  * fixed in `--sim`: after a quick retune the simulated receiver sent only
    null packets for as long as the slot had run before (no service, no
    media until a daemon restart): its TS file pacing restarted its clock
    with every core restart.

