# plutosatd API (protocol version 1)

`plutosatd` is the PlutoSAT back-end daemon on the board. It owns the PL
cores it drives (DVB-S2 RX, spectrum FFT), sets up the AD9363, and serves

* a REST API (JSON) under `/api/` for configuration and control,
* one multiplexed WebSocket at `/ws` for all live data: JSON text messages
  (status, events, control replies) and binary messages (video / audio
  access units, constellation, spectrum) with a small header naming the
  stream,
* optionally the front-end build (static files, `http.web_root`).

Default listen address `0.0.0.0:8080` (config `http.listen`). All JSON is
UTF-8, field names `snake_case`, frequencies in Hz, rates in S/s or bit/s,
times in seconds unless the name says otherwise (`_ms`, `_us`). Binary
values are little-endian.

Milestone M3 implements DATV receive slot 0. Slot 1 exists in the API and
reports `available: false` until the second PL receiver is in the
bitstream. Narrowband channels (M4) and TX (M5) will be added as new
endpoints and streams; clients must ignore unknown JSON fields, unknown
message types and unknown binary kinds.

---

## 1. Authentication and roles

Roles, in increasing order: `none` < `user` < `admin`.

| What | Role needed |
|---|---|
| `GET /api/info`, `GET /api/session`, `POST /api/login` | none |
| reading anything else, `/ws` streams | user |
| DATV RX slot config / start / stop | user (config `auth.rx_control_role`, default `user`) |
| AD9363 settings (`PUT /api/radio`), TS UDP output, spectrum settings | admin |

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
  "sym_rate": {"min": 187500, "max": 2400000,
               "rule": "adc_rate / (2 x sym_rate) within 0.5 % of an integer 1..32"},
  "spectrum": {"source": "pl", "bins": 4096, "fps_max": 25},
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
an integer *d* (ADC samples per 2 symbols, 1..32), so the supported rates
are 6 MS/s / *d*: 2 M, 1.5 M, 1.2 M, 1 M, 857.1 k, 750 k, 666.7 k, 600 k,
545.5 k, 500 k, ... 333.3 k (d = 18), 250 k (24), 200 k (30), 187.5 k (32).
Rates within 0.5 % of one of these (e.g. 333 kS/s) are accepted (the timing
loop takes up the difference). Rates below 187.5 kS/s (QO-100's 33 k, 66 k,
125 k) need a further PL decimator and are rejected with `400` for now.

### AD9363: `GET /api/radio`, `PUT /api/radio` (admin)

```json
{
  "rx_lo_hz": 739750000,
  "adc_rate_hz": 12000000,          // read-only
  "rf_bandwidth_hz": 10000000,
  "gain_mode": "slow_attack",       // "manual" | "slow_attack" | "fast_attack" | "hybrid"
  "gain_db": 40,                    // used (and settable) in manual mode; read back otherwise
  "rssi_db": 92.5                   // read-only, may be null
}
```

`PUT` takes any subset of the writable fields and returns the new state.
Changes are applied immediately and broadcast as a `radio` message.
Changing `rx_lo_hz` moves every DATV slot's signal (slots keep their
offset relative to the LO).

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
  "sym_rate": 333000,        // S/s, see /api/info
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
  "source": "rx0",          // "rx0" (wideband, the AD9363 channel 0 at 12 MS/s); later "rx1", "nb0".."nb4"
  "fps": 15,                // frames per second, 1..25
  "navg": 76,               // read-only: spectra averaged per frame (fps and the FFT rate decide it)
  "bins": 4096,             // read-only
  "bin_hz": 2929.6875,      // read-only
  "centre_hz": 739750000,   // read-only: the RX LO
  "kind": "pl"              // read-only: "pl" or "sim"
}
```

The single PL FFT is shared by all views; per client only the number of
bins and the sample format differ (`subscribe` options, section 3.2). The
FFT core only runs while at least one client subscribes to `spectrum`.

### `GET /api/stats` (user)

```json
{"clients": 1, "hardware": "board",
 "media_latency": {"count": 3220, "mean_ms": 1.21, "p50_ms": 1.5, "p99_ms": 4.0, "max_ms": 11.3}}
```

`media_latency`: for every video / audio message sent, the time from
reading the DMA packet that completed the access unit to the end of the
WebSocket write (all clients, since the daemon started; percentiles in
0.5 ms steps).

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
| `spectrum` | power spectrum | binary kind 4 (+ JSON `spectrum.config`) | `fps` (default 15) |
| `radio` | AD9363 settings | JSON `radio` | on change |
| `events` | log-style events | JSON `event` | on occurrence |

`rx.config` messages (slot config / running changed) and `event`s are
sent to every client without subscribing.

### 3.2 Client → server

```json
{"type": "subscribe", "streams": ["rx0.status", "rx0.video", "rx0.audio"]}
{"type": "subscribe", "streams": ["spectrum"], "spectrum": {"bins": 1024, "format": "u8"}}
{"type": "unsubscribe", "streams": ["rx0.video"]}
{"type": "ping", "id": 17}
```

* `subscribe` adds streams (an unknown or unavailable stream gives an
  `error` message and is skipped). Subscribing to a status stream sends
  the current status at once; subscribing to `rxN.video` / `rxN.audio`
  sends the current `rx.media`, and video starts at the next key frame.
* spectrum options: `bins` = 4096 (default), 2048, 1024 or 512 (the
  server takes the maximum of adjacent bins, so narrow carriers stay
  visible), `format` = `"f32"` (default) or `"u8"`. Sending `subscribe`
  again with new options changes them.
* `ping` → `pong` with the same `id` and the client's queue statistics.

### 3.3 Server → client JSON

`hello` (first message after the upgrade):

```json
{"type": "hello", "protocol": 1, "server": "plutosatd 0.1.0", "role": "user",
 "streams": ["rx0.status", "rx0.constellation", "rx0.video", "rx0.audio",
             "rx1.status", "spectrum", "radio", "events"]}
```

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

`error`: `{"type": "error", "message": "unknown stream 'rx3.video'"}`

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
| 1 | u8 | kind: 1 video AU, 2 audio frame, 3 constellation, 4 spectrum |
| 2 | u8 | source: RX slot (kinds 1-3), spectrum source id (kind 4: 0 = rx0) |
| 3 | u8 | flags (below) |
| 4 | u16 | header length H; the payload starts at byte H (read it, do not assume the sizes below: later versions may append fields) |
| 6 | u16 | codec id (kinds 1, 2) or sample format (kinds 3, 4) |
| 8 | u32 | sequence number, per stream, +1 per message the server produced (gaps = messages dropped for this client) |
| 12 | u32 | kind-specific (below) |
| 16 | i64 | timestamp: kinds 1, 2: PTS in 90 kHz units (33-bit value as in the TS, -1 = none); kinds 3, 4: server time in µs since the epoch |

Flags: bit 0 key frame (video; always set for audio), bit 1
discontinuity, bit 2 constellation source is the timing loop output
(before carrier recovery).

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

Codec ids: 0 unknown, 1 H.264, 2 H.265, 3 AV1, 4 MPEG-2 video,
16 AAC (ADTS), 17 AAC LATM, 18 MPEG audio (MP2/MP3), 19 Opus, 20 AC-3.

**Kind 1, video access unit** (H = 48):

| Offset | Size | Field |
|---|---|---|
| 12 | u32 | PID |
| 24 | i64 | DTS, 90 kHz (-1 = none, then DTS = PTS) |
| 32 | i64 | PCR: the last PCR of the program before this access unit, in 90 kHz units (PCR base, same clock as PTS), -1 = none yet |
| 40 | i64 | receive time: the daemon's monotonic clock (µs, see `/api/info` `clock`) when it read the DMA packet that completed this access unit |

Payload: one access unit as carried in the PES: H.264 / H.265 in Annex B
byte-stream format (start codes, parameter sets in band before key
frames); AV1 as a temporal unit of OBUs in the low-overhead format. This is
what WebCodecs `EncodedVideoChunk` takes for `avc1` / `hev1` / `av01`
without a `description`. PTS values wrap at 2^33 (26.5 h).

**Kind 2, audio frame** (H = 48):

| Offset | Size | Field |
|---|---|---|
| 12 | u32 | PID |
| 24 | u32 | sample rate, Hz (0 = unknown) |
| 28 | u16 | channels (0 = unknown) |
| 30 | u16 | samples per channel in this frame (0 = unknown) |
| 32 | i64 | PCR as for video (90 kHz, -1 = none) |
| 40 | i64 | receive time as for video (monotonic µs) |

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
also means "at or below the offset").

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
* **Status, constellation, spectrum**: only the newest message of each
  stream is queued; an unsent older one is replaced.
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

[auth]
user_password = ""            # empty: no login needed to receive
admin_password = "change-me"
session_ttl_h = 168
rx_control_role = "user"      # "user" or "admin"

[radio]
rx_lo_hz = 739750000
adc_rate_hz = 12000000
rf_bandwidth_hz = 10000000
gain_mode = "slow_attack"
gain_db = 40
manage = true                 # false: leave the AD9363 alone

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
fps = 15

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
generated test stream, a simulated spectrum, a fake AD9363), with the same
API, for front-end development.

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
