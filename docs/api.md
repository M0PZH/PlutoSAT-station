# plutosatd API (protocol version 1.15)

`plutosatd` is the PlutoSAT back-end daemon on the board. It owns the PL
cores it drives (DVB-S2 RX and TX, narrowband IQ channels, spectrum FFT),
sets up the AD9363, and serves

* a REST API (JSON) under `/api/` for configuration and control,
* one multiplexed WebSocket at `/ws` for all live data: JSON text messages
  (status, events, control replies) and binary messages (video / audio
  access units, constellation, spectrum) with a small header naming the
  stream,
* the uplink WebSocket `/ws/tx` (admin) that carries the browser's encoded
  video and audio to the transmitter (section 7),
* the narrowband uplink WebSocket `/ws/nbtx` (admin): microphone audio,
  CW text and FT8 / FT4 messages for narrowband transmit (section 8),
* optionally the front-end build (static files, `http.web_root`).

Default listen address `0.0.0.0:8080` (config `http.listen`), plain HTTP
or HTTPS (`http.tls`, section 5: browsers give WebCodecs and AudioWorklet
only to secure contexts, which `http://<board>` is not; `localhost` is).
With TLS the WebSocket is `wss://<board>:8080/ws`. All JSON is
UTF-8, field names `snake_case`, frequencies in Hz, rates in S/s or bit/s,
times in seconds unless the name says otherwise (`_ms`, `_us`). Binary
values are little-endian.

Milestone M3 implements DATV receive slot 0; with RX core 2.0 (the
two-slot receiver, VERSION 0x0002_0000, protocol 1.6) slot 1 runs too,
both on the AD9363's rx0 (section 2, "DATV receive slots"). With a 1.x
core slot 1 exists in the API and reports `available: false`. Milestone M4 adds narrowband receive (section 6): up to four
users' SSB / CW receivers with 12 kHz audio, and the narrowband overview
waterfall. Milestone M5 adds DATV transmit (section 7): one TX slot fed by
the browser's WebCodecs encoders over `/ws/tx`, muxed into a constant-rate
TS at the channel capacity. Protocol 1.11 adds narrowband transmit
(section 8): SSB, CW, FT8 / FT4 and test tones through the PL IQ
transmitter, exclusive with DATV transmit. Protocol 1.12 adds the
QO-100 beacon lock (section 6.7): a narrowband channel parked on a beacon
measures the LNB's drift, and every receiver takes it out. Protocol 1.13
adds the background recorder (section 6.6): unattended recording of a
narrowband channel (SSB, CW, RADE digital voice). Protocol 1.14 adds
8PSK and short FECFRAMEs to DATV receive (RX core 2.1, VERSION
0x0002_0100) and transmit (TX core 1.2, VERSION 0x0001_0002): the field
`short` next to `modcod` and `pilots`. Protocol 1.15 follows the nbiq
2.1 core (eight channels, VERSION 0x0002_0100): seven narrowband user
channels instead of four. Clients must ignore unknown JSON fields,
unknown message types and unknown binary kinds.

The protocol version is 1, minor version 15 (`hello.protocol_minor`, see
the changelog): additions only; a 1.0 client that reads the header length
of the binary messages (as section 3.4 asks) keeps working.

---

## 1. Authentication and roles

Roles, in increasing order: `none` < `user` < `admin`.

| What | Role needed |
|---|---|
| `GET /api/info`, `GET /api/session`, `POST /api/login`, `GET /cert.pem` | none |
| reading anything else, `/ws` streams | user |
| DATV RX slot config / start / stop | user (config `auth.rx_control_role`, default `user`) |
| a narrowband session for one's own WebSocket connection (section 6) | user |
| AD9363 settings (`PUT /api/radio`), TS UDP output, spectrum settings, the narrowband overview (`PUT /api/nb`) | admin |
| DATV transmit: `PUT /api/tx/0/config`, `POST /api/tx/0/off`, the uplink `/ws/tx` (section 7) | admin |
| reading the TX slot, its status and plan, `tx0.*` streams | user |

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
  "rx_slots": [ {"slot": 0, "available": true}, {"slot": 1, "available": true} ],   // rx1: RX core 2.0
  "rx_core": {"version": "2.0.0", "version_reg": "0x00020000", "slots": 2},       // 1.6; null: not read
  "modcods": ["qpsk1/4", "qpsk1/3", "qpsk2/5", "qpsk1/2", "qpsk3/5", "qpsk2/3",
              "qpsk3/4", "qpsk4/5", "qpsk5/6", "qpsk8/9", "qpsk9/10",
              "8psk3/5", "8psk2/3", "8psk3/4", "8psk5/6", "8psk8/9", "8psk9/10"],   // what the RX core decodes (1.14: 8PSK from 2.1)
  "short_frames": true,                // 1.14: the RX core decodes short FECFRAMEs (2.1)
  "rolloffs": [0.35, 0.25, 0.20],
  "sym_rate": {"min": 5859.375, "max": 2400000,
               "rule": "adc_rate / (2 x sym_rate) within 100 ppm of an integer decimation R x D (1..1024) the DDC supports",
               "total_max": 2280000},          // 1.6: both receive slots together
  "spectrum": {"source": "pl", "bins": 4096, "fps_max": 60},
  "tx_slots": [ {"slot": 0, "available": true} ],     // 1.2: false without a dvbs2-tx core
  "tx_core": {"version": "1.0.2", "version_reg": "0x00010002",   // 1.14; null: not read
              "modcods": ["qpsk1/4", ..., "qpsk9/10", "8psk3/5", ..., "8psk9/10"], "short_frames": true},
  "tx_sym_rates": [33000, 66000, 125000, 250000, 333000, 500000, 1000000, 1500000, 2000000],
  "clock": {"mono_us": 5123456789, "wall_us": 1730730000123456}
}
```

`spectrum.source` is `"pl"` (the PL FFT core) or `"sim"` (simulated
spectrum, when the bitstream has no FFT core).

`rx_core` (1.6): the DVB-S2 receiver core's VERSION, read when the daemon
starts (`null` without a `dvbs2-rx` device): `slots` is 2 from 2.0 (then
`rx_slots[1].available`), 1 before. `sym_rate.total_max`: what both
receive slots may run at together (below).

`modcods` / `short_frames` (1.14: `modcods` lists what the receiver core
decodes; before, always the 11 QPSK MODCODs): the QPSK MODCODs and normal
frames on every core, 8PSK (MODCOD 12..17: 3/5, 2/3, 3/4, 5/6, 8/9, 9/10)
and short FECFRAMEs (16200 bits; every code rate but 9/10) from RX core
2.1 (VERSION 0x0002_0100). `tx_core` (1.14) is the same for the
transmitter (8PSK and short frames from TX core 1.2, VERSION
0x0001_0002; `null` without a `dvbs2-tx` device). 16APSK and 32APSK are
not implemented.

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
timing loop takes up the difference, +-1000 ppm; on cores from VERSION
0x0001_0200 on (1.2) the daemon starts the timing integrator at the
requested rate, `TIMING_INTEG` = round(2 (exact / requested - 1) 2^24),
so the acquisition needs no extra frames); the slot status reports the exact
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
  "tx2_atten_db": 89.75,            // read-only, may be null: the unused second TX output (below)
  "loopback": "off",                // read-only: the AD9363 BIST loopback (debugfs loopback), below
  "lnb_lo_hz": 9750000000,          // LNB LO: downlink (RF) = IF + lnb_lo_hz; only for display, one plan for all users
  "beacon": {"enabled": true, "state": "locked", "locked": true,      // 1.12, read-only: the beacon lock (6.7)
             "correction_hz": 12.3, "snr_db": 34.0, "beacon": "centre"}
}
```

The default RX LO is 744.5 MHz: the QO-100 wideband transponder
(10491..10499 MHz, IF 741..749 MHz) and the narrowband transponder
(10489.5..10490.0 MHz, IF 739.5..740.0 MHz, -5.0..-4.5 MHz from the LO) are
both in the 12 MS/s band. The gain mode and manual gain apply to both RX
channels.

`loopback` (protocol 1.4) tells where rx0 sees the own transmission
(7.6): `"digital"` (debugfs `loopback` = 1: the AD9363 feeds the TX
baseband to the receiver, rx0 at `offset_hz` = `tx.offset_hz`, no
QO-100), `"off"` (0: the downlink via QO-100), `"rx_to_tx"` (2: the
received data are transmitted), `"mode N"` for other values, `null` when
it cannot be read. The daemon only reads it (it is set for tests, e.g.
`plutosat selftest -L digital`, or by hand). `--sim` reports
`"digital"`: the simulated TX core feeds the simulated receiver.

`tx2_atten_db` (protocol 1.5): the attenuation of the AD9363's second TX
output (`out_voltage1_hardwaregain`, negated), which the station does not
use. With `radio.manage = true` the daemon sets it to the maximum,
89.75 dB, at start, on a `PUT` that finds it lower, and every time it sets
the TX1 attenuation (arming, on air, idle): at the driver's default
(10 dB) its LO-related spurs raised the noise rx1 sees by about 10 dB even
with TX1 idle at 89.75 dB. `null` when it cannot be read (1R1T mode);
`--sim` reports 89.75 when managed.

TX1 at start (1.15): with `radio.manage = true` the daemon also sets the
TX1 attenuation (`out_voltage0_hardwaregain`) to the idle value (the
larger of `tx.idle_atten_db` and `nbtx.idle_atten_db`, 89.75 dB) when it
finds it lower: after a reboot the driver leaves it at 10 dB, and the TX
LO leaked out until the first transmission set it. It leaves it alone
while a PL transmitter (the DVB-S2 TX or the IQ TX core) is enabled by
another process.

`PUT` takes any subset of the writable fields and returns the new state.
Changes are applied immediately and broadcast as a `radio` message.
Changing `rx_lo_hz` moves every DATV slot's signal (slots keep their
offset relative to the LO). The narrowband overview and the users'
sessions keep their absolute frequencies (their nbiq channels are retuned;
a session that falls outside the band is closed, `nb.closed` reason
`radio`).

### DATV receive slots

`GET /api/rx` → `[slot, slot]`, `GET /api/rx/{n}` → one slot:

Two receive slots, rx0 and rx1, with RX core 2.0 (1.6; a 1.x core: rx0
only, rx1 `available: false`). Both receive from the AD9363's channel 0
(rx0 at 12 MS/s, the spectrum's source): each has its own frequency
offset, symbol rate, MODCOD (or scan), pilots, Gold code, iterations,
UDP output, status, constellation, video and audio, and starts, restarts
and stops without disturbing the other. They share the PL receiver's
front end and LDPC decoder, so **the two symbol rates together must not
exceed 2.28 MS/s** (`/api/info` `sym_rate.total_max`; 2.27 MS/s is the
practical total): `PUT /api/rx/{n}/config` with a rate that does not fit
with the other slot running answers `400` (`"rx1 at 333333 S/s with rx0
at 2000000 S/s: the symbol rates together (2333333 S/s) exceed the
receiver's 2280000 S/s"`), and a start that would exceed it `409`. Their
frames share the decoder through the core's DDR LLR queue: while more
frames wait than the slots running + 1 (`QHI`), frames stop at the
iterations the decoder can give every frame of both slots
(`MAX_IT_LO`, docs/rx2_design.md 6.2 of the main repository; `rx.status`
`llrq`); a frame dropped because a slot's ring was full counts in
`llrq.dropped`. The receiver core is opened (and locked against the
`plutosat rx` CLI) when the first slot starts and released when the last
one stops.

Measured on pluto2 (2026-11-04, AD9363 digital loopback, plutosatd's own
TX at 1 MS/s QPSK 2/3 pilots, `offset_hz` 1.25 MHz, H.265 + AAC): RX core
2.0 (`plutosat-rx20b`), rx0 (MODCOD auto) and rx1 (fixed qpsk2/3 pilots)
both on the signal: both locked, MER 41-43 dB, no lost / bad / CRC / CC
errors, `llrq` `qhi` 3, `max_it_lo` 38, at most 2 frames waiting, none
dropped; rx1 stopped and started again while rx0 ran: rx0 received all
1125 video access units byte-identical (uplink -> rx0 latency median
121 ms) without a discontinuity, and rx1 locked again. A 1.5 MS/s rx0 next
to the 1 MS/s rx1: `400`. RX core 1.4.1 (the default bitstream): rx1
`available: false` (start `409`), rx0 as before (1125 of 1125 AUs, median
119 ms).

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
  "modcod": "auto",          // "qpsk1/4" .. "qpsk9/10", "8psk3/5" .. "8psk9/10" (RX core 2.1) or "auto"
  "pilots": false,           // ignored when modcod is "auto" (the search tries both)
  "short": false,            // 1.14: short FECFRAMEs (RX core 2.1; no 9/10); ignored when modcod is "auto"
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
              "qpsk8/9", "qpsk9/10", "qpsk2/5", "qpsk1/3", "qpsk1/4"],   // 1.14: also "8psk2/3", "qpsk1/2 short", ... (section 4)
    "pls": true,             // take hints from the RX core's PLS decoder (core >= 1.2), section 4
    "pls_count": 3,          // PLS decodes that count as a detection (dvbs2-rx --detect-count), 1..100
    "sweep_after": 3         // 1.10: header search passes without a usable PLS header before one
                             //   full MODCOD x pilots sweep, 0..100 (0: always the sweep, as <= 1.8)
  },
  "watchdog": {              // fixed MODCOD: restart on a false lock of the frame sync (section 4, 1.5)
    "enabled": true,
    "frames": 12,            // frames of lock without a decoded frame or PLS header, 2..1000
    "min_s": 0.5             // the timeout is at least this long, 0..600 s
  },
  "auto_start": false        // start this slot when the daemon starts
}
```

* `PUT /api/rx/{n}/config` (user): validates and stores (in memory only;
  the config file is not rewritten); if the slot is running it is
  restarted with the new configuration (~10 ms of register writes, then a
  new acquisition). Returns the slot object. `400` on an invalid value
  with the reason; also (1.14) for a fixed 8PSK MODCOD or `short` on a
  receiver core before 2.1 (`"8psk2/3: 8PSK and short FECFRAMEs need RX
  core 2.1 (VERSION >= 0x00020100; this one 0x00020000)"`) and for short
  9/10 (`"modcod qpsk9/10: no short FECFRAME ..."`). `modcod` names the
  MODCOD only: `"8psk2/3 short"` is refused, the frame size is `short`.
* `POST /api/rx/{n}/start`, `POST /api/rx/{n}/stop` (user): returns the
  slot object. Start on an unavailable slot: `409`; when the RX core is
  locked by another process (e.g. the `plutosat rx` CLI): `409`
  `{"error": "dvbs2-rx is in use by another process ..."}`; when both
  symbol rates together would exceed `sym_rate.total_max`: `409`. Stop
  leaves the other slot running.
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
  "display": {"auto": true, "min_db": -110, "max_db": -40, "wf_min_db": -103, "wf_max_db": -48, "occupancy_threshold_db": 3, "occupancy_hysteresis_db": 2}, // 1.8
  "fft_len": 4096,          // read-only: the transform length N in use (= bins; 1.4)
  "fft_len_config": 4096,   // the configured N (PUT fft_len): 512, 1024, 2048, 4096; a 1.0 core uses 4096 (1.4)
  "navg": 23,               // read-only: spectra averaged per frame now (fps and the FFT time-sharing decide it)
  "bins": 4096,             // read-only: the N in use (a 1.0 core: always 4096)
  "bin_hz": 2929.6875,      // read-only
  "centre_hz": 744500000,   // read-only: the RX LO
  "kind": "pl",             // read-only: "pl" or "sim"
  "sources": [              // read-only: every source the FFT serves now
    {"name": "wide", "stream": "spectrum", "id": 0, "centre_hz": 744500000, "fs": 12000000, "bins": 4096, "bin_hz": 2929.6875,
     "fps_target": 30, "fps_sched": 30, "fps": 30.0, "navg": 23, "load": 0.69},
    {"name": "nb", "stream": "nb.spectrum", "id": 20, "centre_hz": 739750000, "fs": 600000, "bins": 4096, "bin_hz": 146.484375,
     "fps_target": 30, "fps_sched": 30, "fps": 30.0, "navg": 1, "load": 0.26}
  ],
  "fft_load": 0.95,         // fraction of the FFT time in use
  "overhead_ms": 1.19,      // per frame beyond the averaging (registers, result readout)
  "readout_ms": 0.23,       // reading the N result words (DMA ring or AXI-Lite)
  "cpu_pct": 5.1,           // the spectrum thread, % of one A9 core
  "readout": "dma",         // "dma" (FFT core >= 1.1: the result stream) or "axi-lite"; null: simulated
  "fft_lens": [512, 1024, 2048, 4096]   // lengths the FFT computes ([4096] on a 1.0 core)
}
```

`PUT` takes `source`, `fps` and `fft_len` (the configured N, kept in
`fft_len_config`; `fft_len` and `bins` report the N the FFT computes of it:
the largest of `fft_lens` up to it, so 4096 on a 1.0 core). The narrowband
overview's length is `nb.fft_len` (section 6.1). A shorter N gives coarser
bins (`bin_hz` = fs / N) and, for the same FFT time, a larger NAVG; the
spectrum messages carry their bin count (section 3.4), clients must not
assume 4096. A `bins` option (3.2) above N gets N bins; below it, each
sent bin is the maximum of N / bins adjacent ones and the message's
centre is moved by (N / bins - 1) / 2 full bins (1.4; before: the
reduced spectrum sat that much low), so bin k is always centred at
centre + (k - bins / 2) x `bin_hz` of the message.

**Readout.** With FFT core >= 1.1 (and `spectrum.dma`, default true, in
the config file) the core streams each result (16-byte header + 4 N
bytes) through its axi_dmac into a DDR ring; the daemon keeps two
transfers queued, starts one average per frame (CMD.START) and takes the
packet whose SEQ follows the AVGS it read before the start (older packets
are skipped). Older cores, or a device tree without the `dmac` / `ring`
maps, use the AXI-Lite RESULT window (N reads per frame).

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
 "spectrum": {"fft_load": 0.95, "sources": [ ... as GET /api/spectrum ... ]},
 "tx": [{"slot": 0, "state": "on_air", "uplink": {...}, "mux": {...}, "latency": {...}, "cpu_pct": 6.1}]}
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
| `rx0.constellation`, `rx1.constellation` | 1024 symbols | binary kind 3 | 5 Hz while running (both slots running: they take turns on the core's one snapshot buffer, ~2.5 Hz each) |
| `rx0.video`, `rx1.video` | video access units | binary kind 1 (+ JSON `rx.media`) | as received (25-30/s) |
| `rx0.audio`, `rx1.audio` | audio frames | binary kind 2 (+ JSON `rx.media`) | as received (~20-50/s) |
| `spectrum` | wideband power spectrum (rx0) | binary kind 4 (+ JSON `spectrum.config`) | `fps` (default 30) |
| `nb.spectrum` | narrowband overview (600 kHz, 146 Hz bins) | binary kind 4, source 20 (+ JSON `nb.config`) | `nb.fps` (default 30) |
| `nb.zoom` | the client's own NB channel (48 kHz, 11.7 Hz bins) | binary kind 4, source 16..19 | `nb.zoom_fps` (11.7) |
| (session) | NB audio of the client's session | binary kind 5 | 33 per s (30 ms) |
| (session) | NB signal meter of the client's session | binary kind 6 | 10 per s |
| `radio` | AD9363 settings | JSON `radio` | on change |
| `events` | log-style events | JSON `event` | on occurrence |
| `ft8` | the background FT8 / FT4 decoder (section 6.5) | JSON `ft8.decodes` (+ `ft8.status`) | one per slot (15 s / 7.5 s) |
| `beacon` | the beacon lock (section 6.7, 1.12) | JSON `beacon.status` | 1 per s (latest only), and on a change |
| `tx0.status` | transmitter status (section 7.5) | JSON `tx.status` | 5 Hz while armed / on air, 1 Hz off |
| `tx0.video`, `tx0.audio` | preview: the TS being sent, demultiplexed (section 7.6) | binary kinds 1, 2, source 128 (+ JSON `tx.media`) | as sent |

`rx.config` messages (slot config / running changed), `nb.config` (the
narrowband overview changed), `nb.sessions` (a narrowband session opened,
closed or retuned), `tx.state`, `tx.config` and `event`s are sent to every
client without subscribing. A client's narrowband session (section 6) sends its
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
{"type": "hello", "protocol": 1, "protocol_minor": 8, "server": "plutosatd 0.1.0", "role": "user",
 "client": 7,
 "streams": ["rx0.status", "rx0.constellation", "rx0.video", "rx0.audio",
             "rx1.status", ..., "spectrum", "nb.spectrum", "nb.zoom", "radio", "events", ..., "ft8"]}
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
  "short": false,                  // 1.14: short FECFRAMEs (with modcod and pilots: the code loaded)
  "modcod_auto": true,
  "scan": null,                    // or, while searching (section 4):
                                   //   {"mode": "headers", "index": 1, "count": 2, "pass": 1,
                                   //    "modcod": "qpsk2/3", "pilots": true, "short": false, "dwell_s": 0.36, "elapsed_s": 0.2,
                                   //    "pls": true, "detected": false, "unsupported": null,
                                   //    "quiet_passes": 0, "sweep_after": 3,
                                   //    "last_decode": {"modcod": "qpsk3/4", "pilots": true, "short": false,
                                   //      "supported": true, "confident": true, "run": 3, "age_s": 0.1}}
  "pls": { ... },                  // the PLS decoder, see below (null: core < 1.2)
  "sym_rate": 333000,
  "offset_hz": 1250000,
  "offset_applied_hz": 1250012.3,  // 1.12: what the DDC removes: offset_hz + lnb_correction_hz (DDC_FINC resolution 2.8 mHz)
  "lnb_correction_hz": 12.3,       // 1.12: the beacon lock's correction the slot applies (6.7; 0 without)
  "beacon": { ... },               // 1.12: the beacon lock's short status (as in GET /api/radio), null: none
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
    "carrier_acq": 2, "false_lock": 0, "retype": 0, "overflows": 0, "watchdog": 0,
    "bad": 1, "lost": 0, "crc_errors": 0, "ts_packets": 330000,
    "ts_cc_errors": 0, "discontinuities": 2, "udp_datagrams": 47140, "udp_errors": 0,
    "stale": 0                     // 1.6: packets of the configuration before a restart, dropped
  },
  "llrq": {                        // 1.6: the DDR LLR queue (RX core 2.0; null: 1.x)
    "frames": 51234,               // frames through the queue, both slots (16 bits, wrap)
    "depth": 0, "depth_max": 2,    // frames waiting now / at most since the receiver's reset
    "dropped": 0,                  // this slot's frames dropped (its ring full), since the slot was started
    "axi_errors": 0,               // AXI error responses of the queue's DDR port
    "qhi": 3, "max_it_lo": 35      // the iteration cap in effect: frames stop at max_it_lo while more than qhi wait
  },
  "service": {"name": "M0XYZ", "provider": "QO-100"},   // from the SDT, null if none
  "error": null                    // text when state is "error"
}
```

`counters`: `frames` .. `overflows` are the RX core's own counters, summed
over the core restarts of the run (each restart clears them in the core);
`ldpc_failed` counts frames whose LDPC decoding did not converge within the iteration limit — no loss by itself, BCH decides (`bch_failed`; e.g. a parity bit hit by an interference burst at high SNR before RX core 1.4.2); `carrier_acq` its carrier frequency acquisitions, `false_lock` the core's
`CARRIER_ACQ[31:16]`: with pilots the carrier loop's 1/1476 false-lock
corrections; without pilots (RX core 2.1.1 and later, QPSK) the steps of
the lock detector's frequency search after the acquisition, so it counts
up on a normal pilots-off lock and is no sign of a false lock there (the
web UI shows it as "corrections"), `retype` the frame types changed by its coherent
decision. `watchdog` (1.5) counts the daemon's restarts of the core on a
suspected false lock of the frame sync (frame sync locked, frames failing,
no PLS header decoded): the fixed-MODCOD watchdog's and the scan's
restarts in place (section 4). `bad` .. `udp_errors` are the daemon's
(deframer, TS, UDP). `stale` (1.6) counts decoded frames that still
carried the MODCOD / pilots of the slot's previous configuration after a
restart and were dropped: with RX core 2.0 the DMA ring is not reset when
one slot restarts (the other may run), so packets completed before the
restart can still be waiting there (the core itself drops the slot's
frames and packets from before its reset that had not reached the DMA).

`pls` (RX cores >= 1.2; `null` on older ones): what the PLHEADERs of the
received frames say, whatever MODCOD the receiver is set to. Counters
since the last core restart (a configuration change or a scan step):

```json
"pls": {
  "data": {                        // the last confident decode of a data header (null: none yet)
    "modcod": "qpsk3/4",           // "dummy", "qpsk1/4" .. "qpsk9/10", "8psk3/5" .. "32apsk9/10", "reserved29".."31"
    "pilots": true, "short": false,
    "supported": true,             // this receiver decodes it: QPSK normal frames; RX core 2.1 (1.14): QPSK and 8PSK, normal and short
    "matches": true,               // equals the configured MODCOD / pilots (dvbs2-rx: no "!")
    "confident": true,
    "carrier": true,               // decided at the carrier loop's frequency (else the grid's)
    "grid": false                  // the frequency grid was searched
  },
  "last": { ... },                 // the last decode, data or dummy, confident or not (no "matches"), null: none
  "data_decodes": 812,             // confident data decodes (16 bits, wrap)
  "decodes": 815,                  // all decodes (16 bits, wrap)
  "freq_hz": -1834.2,              // signal frequency from the DDC by the last confident decode, null if none
  "best": 1460, "second": 210,     // metrics of the last decode (noise alone <= ~220)
  "diff_modcod": 0, "diff_pilots": 0,  // confident data decodes unlike the configuration (wrap)
  "skipped": 0,                    // headers the decoder skipped (busy; wrap)
  "seen": ["dummy", "qpsk3/4"],    // MODCODs of confident normal-frame decodes since the restart (the core's PLS_SEEN)
  "seen_short": ["8psk2/3"]        // 1.14: MODCODs of confident short-frame data decodes the daemon read since the restart
}
```

`state`:

| state | meaning |
|---|---|
| `idle` | not running |
| `searching` | fixed MODCOD, frame sync not locked |
| `searching_modcod` | MODCOD auto: searching (`scan` says how: PLS headers with the pilots off / on, or the MODCOD sweep) |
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
| 2 | u8 | source: RX slot (kinds 1-3), 128 + TX slot for the TX preview (kinds 1, 2; 1.2), spectrum source id (kind 4: 0 = rx0, 1 = rx1, 16 + c = nbiq channel c: 16..19 and 21..23 (1.15) a user's zoom, 20 the NB overview), nbiq channel 0..3, 5..7 (kinds 5, 6; 5..7: 1.15) |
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
* **Narrowband audio** is real time and has its own queue per client
  (1.2): it goes out right after the control messages, before DATV video /
  audio and the "latest" streams, so on a slow link it never waits behind
  queued video. When the queued audio spans more than `nb.audio_max_ms`
  (default 200 ms), the oldest blocks are dropped; the next one carries the
  gap flag and its sample counter (and sequence number) shows how much is
  missing.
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

The PL receiver must be told the MODCOD, frame size and pilot setting
(its frame sync correlates the expected PLHEADER and predicts the next one
a frame length later). With `modcod: "auto"` the daemon searches. Without the PLS decoder (RX core < 1.2, or `scan.pls: false`) it
sweeps all hypotheses (`scan.mode: "sweep"`):

* While not locked it cycles through the hypotheses: the 11 QPSK MODCODs
  in `scan.order`, each with pilots off and on (22 hypotheses, pilots-off
  first for each MODCOD), then starts over (`pass` + 1). (1.14: 8PSK and
  short codes only when `scan.order` lists them and the core is 2.1,
  below.)
* Each hypothesis gets `dwell = clamp(dwell_frames x T_frame, min_dwell_s,
  max_dwell_s)`, with `T_frame = plframe_symbols / sym_rate` of the
  hypothesis (QPSK 32490 or 33282 symbols: 97.6 ms at 333 kS/s, 32.5 ms
  at 1 MS/s; 8PSK 21690 / 22194, QPSK short 8190 / 8370, 8PSK short
  5490 / 5598). If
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

**With the PLS decoder** (RX core >= 1.2 and `scan.pls`, the default) the
core reads MODCOD, frame size and pilots from every PLHEADER the frame sync
finds. It needs the right pilots for that (they set the frame length);
with the wrong ones it may tag symbols that are not headers, whose decodes
can look confident. The scan takes the decodes as hints, not as the answer,
by the rule of `dvbs2-rx --detect` (`plutosat rx --detect`):

* The header search (1.10, `scan.mode: "headers"`, `count` 2) sets the
  pilots the frame sync needs to find the data headers: it alternates two
  probes, the found MODCOD (else the first of `scan.order`) with its pilots
  and with the other ones, and waits for the decoder to name the code
  (the MODCOD itself comes from the header; the frame sync finds the
  headers of any QPSK code rate with the right pilots, and in its search
  those of 8PSK and short frames too). Each probe gets the
  dwell above lengthened by `pls_count` frames, with the early move after
  `fail_frames + pls_count` failed frames, so the decoder is heard first.
* A pass of the two probes without a usable header decode (no hint tried,
  no decode confirming the probe: a signal too weak for the decoder, a
  false lock, a code read as one this receiver cannot decode) is quiet
  (`scan.quiet_passes`); after `scan.sweep_after` quiet passes in a row
  (default 3) the daemon sweeps all 22 hypotheses once (`scan.mode:
  "sweep"`, hints still taken; event `no usable PLS header in 3 header
  search passes: trying every MODCOD x pilots (22)`), then searches the
  headers again. A hint the decoder confirms whose frames do not decode (a
  misread code: the decoder names it again) starts the sweep at once.
  `sweep_after: 0` sweeps all the time (the scan of 1.8 and before).
* `scan.last_decode` is the last confident data header decode heard while
  searching (any code, any pilots, also from a probe with the wrong
  pilots): `modcod`, `pilots`, `short`, `supported` (this receiver decodes
  it), `confident`, `run` (equal decodes in a row) and `age_s`.
* A confident decode of a code the core receives (QPSK normal frames; RX
  core 2.1: QPSK and 8PSK, normal and short frames) other than the loaded
  one (the first since the core was loaded, or the same one twice in a row
  after a decode of the loaded one) is a hint: that code is tried at once
  (event `PLS hint: trying qpsk3/4 pilots`, `scan.detected: true`), in any
  state, also when the transmitter changes its MODCOD while the slot is
  locked.
* A decode of the loaded code confirms it. A hint, or a confirmed
  hypothesis, is not ended early by failed frames (after a restart the
  first frames often fail while the loops settle): a hint gets
  `max(10 frames, 0.5 s, dwell)` to be confirmed, a confirmed hypothesis
  3 dwells, ending earlier when the confirming decodes stop for that long.
  Either counts only when its frames decode (`locked`, as any hypothesis).
* A hint that does not lock goes back to the hypothesis it interrupted.
  Without a confirming decode (with nearly identical frames, e.g. a TS of
  null packets, RX core 1.3 goes wrong in about half the restarts with the
  right MODCOD and pilots: the frame sync locks at once, every frame fails
  and no header decodes, for seconds) it is tried again when
  the decoder names it again, up to 8 times per round (the header search
  passes and the sweep that ends them); confirmed but not decoding (a
  misread code) it is not tried again in this round.
* After a loss of lock the found code is kept for `relock_s` as above; with
  the PLS decoder its pilots are flipped after every 10 frames (at least
  0.5 s) without a decode of the loaded code (the transmitter switched its
  pilots: the frame sync needs the new ones to find its headers). Event
  `locked again: qpsk3/4 pilots (0.6 s after the loss)`.
* A code this receiver cannot decode (16APSK, 32APSK; 8PSK and short
  frames on a core before 2.1) is not tried: after `2 x pls_count` equal
  decodes in a row `scan.unsupported` names it (e.g. `"8psk2/3"`,
  `"qpsk1/2 short"`) and a `warn` event says so once.

**8PSK and short FECFRAMEs** (1.14, RX core 2.1) are found by hints, not
by probes of their own: the header search keeps its two QPSK
normal-frame probes, so QPSK takes the same steps and time as before
(`rx/scan.rs` `psk8_and_short_by_hints`: every QPSK hypothesis identical
on a 2.0 and a 2.1 core). With the right pilots the frame sync's search
finds the headers of any code (its differential correlation keeps the
SOF and the pilot-bit differentials; a short frame's header differs from
the normal one in a single differential) and has each decoded, although
it cannot track a frame length other than the loaded one; the decode is a
hint, and loaded with its own code the core locks. 8PSK needs Es/N0 >=
about 5.5 dB (3/5), far above the PLS decoder's limit (no errors from
0 dB, 2e-4 at -2 dB on the grid), so an 8PSK signal the receiver can
decode always names itself; a short QPSK frame's header is as robust as a
normal one's. The sweep tries the codes of `scan.order` only: by default
the 11 QPSK normal-frame ones (unchanged; a sweep with every 8PSK and short
hypothesis would be 64 instead of 22 dwells, about 13 s more per pass at
1 MS/s, all of it before a missed QPSK signal is tried again). Codes listed
in `scan.order` (`"8psk2/3"`, `"qpsk1/2 short"`, `"8psk3/4 short"`) are
swept on a 2.1 core (8PSK with pilots on first; ignored on older cores):
with `scan.pls: false` the sweep is the only way to them. Simulated
(`plutosatd --sim`, `tests/e2e.rs`): 8PSK and short-frame signals were
found from the QPSK probes by a hint each.

**On the board this does not hold yet** (pluto2, 2026-11-18, RX core
0x0002_0100, AD9363 digital loopback, 1 MS/s, tx0 with null packets;
`examples/scanclient.rs`, 10 starts each, 20-25 s limit): 8psk2/3 short
pilots locked in 4 of 10 starts (6.9-22.2 s), 8psk3/5 pilots in 5 of 10
(4.1-16.3 s), 8psk9/10 pilots in none (at 33 kS/s 8psk2/3 short
pilots in none of 3 within 40 s); QPSK normal frames as before
(qpsk2/3, 1/4, 9/10: 0.44-0.45 s, qpsk3/4 pilots 0.65 s, every start).
`dvbs2-rx --detect` (PRBS from `dvbs2-tx`) does no better: 8psk2/3 short
pilots 6 of 10, 8psk3/5 pilots 3 of 6, qpsk1/2 short pilots 5 of 6 but
0.75-15.7 s (qpsk3/4 pilots 0.8 s every time). With a QPSK normal-frame
probe on an 8PSK signal the frame sync tags about 10 positions a second,
nearly all of them not headers: the PLS decoder's best metric there is
160-285 (a real header at this SNR: ~1950) and still passes as confident
(> 2 x the second, > 2^8), so the hints name random codes (`32apsk8/9`,
`reserved29`, `qpsk2/5`, `8psk5/6 pilots short`, ...). A fixed code locks
at once (8PSK normal and short, pilots on or off: 0.25 s at 1 MS/s; 8psk2/3
short pilots at 33 kS/s: 0.5-1.1 s), and a locked 8PSK slot follows a
pilots change of the transmitter (1.0 s). Until the hints are fixed, set
8PSK and short-frame signals as a fixed `modcod` / `pilots` / `short`.

Measured on pluto2 (2026-11-04, RX core 0x0001_0300, AD9363 digital
loopback, 1 MS/s; `examples/scanclient.rs`: rx0 stopped and started 3-4
times per case, the time from the start to an `rx.status` locked on the
transmitted code, 0.2 s steps; the 9 cases qpsk2/3, 1/4, 1/2, 3/4, 9/10
with and without pilots), with two transmitters: `plutosat tx -i prbs`
(every frame different) and tx0 with no media (null packets, PSI, PCR:
consecutive PLFRAMEs nearly identical, which the RX core's frame sync can
lock on falsely, see below); then tx0's pilots switched while locked, the
time from tx0 on air again:

| | this scan | the previous rule |
|---|---|---|
| PRBS, start: median / mean / max (36 starts) | 0.45 / 0.61 / 1.87 s | 0.55 / 0.68 / 1.87 s |
| null packets, start: median / mean / max | 1.05 / 1.47 / 7.6 s (36), 1 over 5 s | 2.5 / 6.0 / 29.3 s (27), 11 over 5 s |
| null packets, pilots switched while locked: median / max (9) | 0.90 / 2.5 s | 6.6 / 14.7 s |

With PRBS (s, this scan): qpsk2/3 0.24, qpsk1/4 0.25-0.44, qpsk1/4 pilots
0.64-0.84, qpsk1/2 0.44, qpsk1/2 pilots 0.85-1.25, qpsk3/4 0.25-0.45,
qpsk3/4 pilots 0.65-0.85, qpsk9/10 0.44, qpsk9/10 pilots 0.64-1.87. At
333 kS/s with null packets: 1.8-4.1 s, twice 14 and 22 s (runs of up to 6
false acquisitions in a row). The false acquisitions come from the core,
not the scan: with a fixed MODCOD rx0 locked within 0.25 s in 10 of 10
starts on qpsk9/10 pilots from `plutosat tx -i prbs`, but from tx0's
null packets in 1-20 s (once not within 30 s); qpsk2/3 without pilots
locked within 0.3 s from either. (The previous rule, `pls_count` equal
decodes in a row and the early move on failed frames for hints too,
dropped the right hint in those starts and found it only in the next
pass; earlier measurements on core 1.2 at 500 kS/s: qpsk1/4 pilots
1.5-1.6 s, qpsk9/10 pilots 1.5-1.7 s, qpsk2/3 0.2-0.5 s.)

`scan.pls: false`, or a core < 1.2, gives the 22-hypothesis scan above.
(The measurements above were taken with the sweep of 1.8 underneath, the
equivalent of `sweep_after: 0`; for the header search see the end of this
section.)

**False locks** (1.5). With nearly identical consecutive PLFRAMEs (a TS
of null packets, PSI and PCR) RX core 1.3 often acquires wrongly after a
restart: the frame sync reports `locked` within 2-3 frames, every frame
fails (LDPC / BCH) and the PLS decoder decodes no header, for seconds
(`state` stays `acquiring`). Another restart has the usual chance of
acquiring right, so the daemon restarts the core (a full restart, as on a
configuration change) when it sees that signature; `counters.watchdog`
counts the restarts:

* Fixed MODCOD (`watchdog`, slot configuration): after the frame sync has
  been locked for `max(watchdog.frames x T_frame, watchdog.min_s)`
  (default 12 frames, at least 0.5 s: 0.5 s at 1 MS/s, 1.2 s at 333 kS/s,
  12 s at 33 kS/s) with at least half as many failed frames, no frame that
  decodes and (core >= 1.2) no confident PLS decode of the loaded code
  (MODCOD and pilots). A decode of the loaded code only defers the restart,
  for up to 6 timeouts without a decoded frame: a false lock reads the same
  wrong symbols in every frame and may decode them consistently as some
  code (seen on the board with qpsk9/10 pilots loaded: `8psk3/5`,
  `reserved31`, qpsk9/10 without pilots, and qpsk5/6 pilots for 9.6 s).
  Decodes of other codes count for nothing: a transmitter on another code
  rate gets restarts that do not help but cost nothing either (the slot
  could not decode it anyway; `pls.data` names its code). On the board
  most right acquisitions decode their first header 0.1-0.4 s after the
  start (a slow tail up to about 0.9 s) and their first frame at most
  1.7 s after the first header; a locked signal that fades keeps decoding
  its headers far below the threshold of its frames, so a fade restarts
  the core only after 6 timeouts without a frame (one that takes the
  headers too while the frame sync flywheels costs a re-acquisition when
  the signal is back). Without the PLS decoder only decoded frames count,
  with twice the timeout. A run of restarts without a decoded frame in
  between (the frame sync locking on noise, on another code rate, on a
  signal it cannot decode) doubles the timeout from the 6th restart on, up
  to 8 x. Event (once per run of restarts): `false lock suspected: frame
  sync locked 0.6 s without a decoded frame or PLS header: restarting the
  receiver`.
* MODCOD auto (PLS decoder): the scan owns the restarts. A hint that ends
  its dwell unconfirmed with the signature (frame sync locked,
  `fail_frames` failed frames, no PLS decode of a QPSK code with its
  pilots since it was loaded) is restarted in place, up to 4 times in a
  row (each counts as one of its
  8 tries), instead of going back to the interrupted hypothesis (which,
  with the same pilots, tends to lock falsely too). While lost, the found
  code with the signature is restarted in place once before its pilots
  are flipped. Event per restart: `false lock suspected: frame sync locked
  without a decoded frame or PLS header: restarting qpsk1/4 pilots`.

Measured on pluto2 (2026-11-04, RX core 0x0001_0300, digital loopback,
tx0 sending null packets; `examples/scanclient.rs`, the time from the
start to an `rx.status` locked on the transmitted code, a trial without a
lock within 25 s counted as 25 s), before (03de2cf) and with the
watchdog:

| case | starts | before: median / mean / max | with: median / mean / max | restarts |
|---|---|---|---|---|
| fixed qpsk9/10 pilots, 1 MS/s | 20 / 20 | 0.86 / 2.29 / 12.5 s | 1.07 / 1.04 / 3.9 s | 15 |
| fixed qpsk1/4 pilots, 1 MS/s | 20 / 20 | 0.46 / 0.65 / 3.2 s | 0.45 / 0.70 / 2.5 s | 4 |
| fixed qpsk9/10 pilots, 333 kS/s | 20 / 20 | 0.76 / 4.30 / > 25 s (1 not locked) | 0.78 / 1.66 / 6.6 s | 11 |
| auto, qpsk9/10 pilots, 1 MS/s | 10 / 20 | 1.76 / 2.45 / 6.1 s | 1.77 / 1.93 / 4.3 s | 24 |
| auto, qpsk1/4 pilots, 1 MS/s | 10 / 20 | 1.87 / 1.82 / 2.9 s | 1.58 / 1.81 / 3.9 s | 9 |
| auto, qpsk9/10 pilots, 333 kS/s | 8 / 8 | 9.1 / 8.9 / 17.6 s | 2.6 / 4.4 / 9.4 s | 0 |
| auto, qpsk1/4 pilots, 333 kS/s | 8 / 8 | 10.8 / 13.0 / > 25 s (2 not locked) | 3.7 / 5.3 / 12.1 s | 9 |

(Earlier runs of the same fixed cases before: qpsk9/10 pilots up to
19.6 s and once not within 30 s, qpsk1/4 pilots over 8 s in 2 of 10. The
medians move with the luck of the first acquisition; the watchdog cuts
the tail. Auto at 1 MS/s: 10 of the 20 starts with a test build whose
signature counted any PLS decode.) With `plutosat tx -i prbs` (every
frame different) fixed qpsk9/10 pilots and qpsk1/4 pilots locked in
0.25 s (max 0.66 s, 20 starts) without a restart. On a good signal,
locked: no restart and no loss of lock in the 3 s after each of the 60
fixed starts above and the 20 PRBS starts, nor in 8 x 120 s (null
packets: qpsk9/10 pilots, qpsk2/3 and qpsk1/4 without pilots); none in
160 further holds with the test builds either. What remains is the
core's own runs of false acquisitions (a test build needed 5 restarts in
a row once, 8.2 s at 333 kS/s), and in the scan the time to the first
hint: the scan's own steps with the right pilots lock falsely as well and
then decode no header that names the code (at 333 kS/s up to 7.6 s
before the first hint).

---

**Header search** (1.9). Lock times on the simulated channel of the unit
tests (`rx/scan.rs` `header_search_*`: frame sync locked 3 frames after
every load, every header decoded with the transmitted pilots, each of the
22 hypotheses transmitted; null packets: half the loads with the right
pilots acquire falsely, 20 runs per hypothesis), the header search
against the sweep of 1.8 (`sweep_after: 0`), median / mean / max:

| case | header search | sweep (1.8) |
|---|---|---|
| 1 MS/s, every frame different | 0.48 / 0.43 / 0.62 s | 0.48 / 0.43 / 0.62 s |
| 1 MS/s, null packets | 0.76 / 0.86 / 2.12 s | 0.76 / 0.86 / 2.12 s |
| 333 kS/s, every frame different | 1.40 / 1.25 / 1.80 s | 1.40 / 1.25 / 1.80 s |
| 333 kS/s, null packets | 1.86 / 2.20 / 5.10 s | 1.86 / 2.20 / 5.10 s |
| 1 MS/s, no header decoded (frames decode) | 5.92 / 5.48 / 9.32 s | 3.88 / 3.65 / 7.28 s |
| 333 kS/s, no header decoded (frames decode) | 17.4 / 16.2 / 27.4 s | 11.4 / 10.8 / 21.4 s |

Wherever the decoder names the code the two find it in the same steps
(the sweep's first two steps are the probes, and both follow the hints);
the header search costs its `sweep_after` quiet passes (6 probes) when
no header decodes. In `plutosatd --sim` (`tests/e2e.rs`) a transmitter
switching to a code the decoder misreads as 8PSK was found 8.5 s after
the switch (sweep: 6.5 s; both include `relock_s`). Not yet measured on
the board.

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
modcod = "auto"               # or e.g. "8psk2/3" with pilots = true, short = true (RX core 2.1)
auto_start = false
[rx0.udp]
enabled = false
dest = "239.255.10.1:1234"

[rx1]                         # the second receive slot (RX core 2.0), the same keys as [rx0];
sym_rate = 333000             # rx0 + rx1 symbol rates together <= 2.28 MS/s (an auto_start
offset_hz = 1250000           # that does not fit fails with an error event; offset and dest here: e.g.)
modcod = "auto"
auto_start = false
[rx1.udp]
enabled = false
dest = "239.255.10.1:1235"

[spectrum]
source = "rx0"
fps = 30
fft_len = 4096                # wideband transform length: 512, 1024, 2048, 4096 (FFT core >= 1.1)
dma = true                    # results through the FFT's DMA (core >= 1.1); false: AXI-Lite

[spectrum.display]
# Shared browser defaults. Users can override these in their own widget settings.
auto = false
min_db = -110
max_db = -40
wf_min_db = -103
wf_max_db = -48
# Channel mean above the noise floor; clear occupied below threshold - hysteresis.
occupancy_threshold_db = 3.0
occupancy_hysteresis_db = 2.0

[nb]                          # narrowband receive (section 6)
enabled = true
source = "rx1"                # AD9363 channel of the narrowband polarisation
centre_hz = 739750000         # overview centre (IF; admin: PUT /api/nb)
fps = 30                      # overview waterfall
fft_len = 4096                # overview transform length: 512, 1024, 2048, 4096 (FFT core >= 1.1)
zoom_fps = 11.7               # a user's zoom (4096 points of 48 kHz; above 11.7 the frames overlap)
user_channels = 7             # 1..7 (1.15; was 1..4): nbiq channels for users and background tasks (an nbiq 2.0 core: at most 4)
audio_block_ms = 30
audio_max_ms = 200            # per-client real-time audio queue
meter_hz = 10
recentre_hz = 12000           # fine tuning range before the nbiq channel is moved
linger_s = 3                  # keep the core this long after the last user
smeter_cal_db = -24           # station S-meter calibration (front end: dBm = dBFS + this)

[ft8]                         # background FT8 / FT4 decoder (section 6.5; admin: PUT /api/ft8)
enabled = false
mode = "FT8"                  # "FT8" or "FT4"
source = "channel"            # "channel": a narrowband channel of its own; "session": a user's USB session at freq_hz
freq_hz = 739544000           # USB dial (IF; 10489.544 MHz with the 9750 MHz LNB)
filter_hz = 3000              # channel source: SSB filter and AGC
agc = "slow"
passes = 2                    # decode / subtract passes, 1..3
max_candidates = 0            # per pass (0: 300 FT8, 200 FT4)
freq_min_hz = 100             # audio range searched
freq_max_hz = 3100
history = 1000                # decodes kept for GET /api/ft8/decodes
nice = 10                     # of the decoder thread

[beacon]                      # QO-100 beacon lock (section 6.7; admin: PUT /api/beacon)
enabled = false
beacon = "centre"             # "lower" (CW, 10489.500 MHz), "centre" (400 bit/s BPSK, 10489.750), "upper" (CW, 10490.000), "custom"
freq_hz = 739750000           # custom: nominal frequency, IF Hz
modulation = "bpsk"           # custom: "carrier" (plain or on-off keyed), "fsk" (F1A) or "bpsk"
fsk_shift_hz = -400           # F1A beacons: the key-up tone relative to the nominal (key-down) one
time_constant_s = 20          # loop time constant
avg_s = 1.0                   # tracking: averaging per measurement
track_hz = 200                # tracking: +- span around the prediction
search_avg_s = 2.0            # search: averaging per attempt
search_hz = 10000             # search: +- span around the nominal frequency (BPSK <= 10 kHz, else <= 18 kHz)
max_step_hz = 0.05            # largest correction step per 10 ms (drift + catch-up; 0.001 .. 0.1)
slew_hz_s = 0.5               # catch-up rate on top of the drift
hysteresis_hz = 0.25          # catch up once the correction is this far off
max_correction_hz = 20000     # largest correction
min_snr_db = 10               # measurements below: misses (dB per estimator bin)
lost_s = 60                   # without a good measurement this long: search again
apply_datv = true             # correct the DATV receive slots too
[recorder]                    # background recorder (section 6.6; admin: PUT /api/recorder)
dir = "/var/lib/plutosat/recordings"   # one directory per over
max_mb = 2000                 # storage limit (10^6 bytes): oldest overs deleted first
retention_days = 30           # older overs deleted (0: no age limit)
nice = 19                     # of the post-processing (RADE decoding) thread
decode = true                 # decode new RADE overs automatically
[[recorder.channels]]         # each enabled one takes a narrowband channel of its own
id = "rade"                   # 1..16 of a-z 0-9 - _
enabled = false
mode = "rade"                 # "rade" (RADE V1 in USB, recorded while in sync), "usb", "lsb", "cw" (while over the noise floor)
freq_hz = 739640000           # dial (IF; 10489.640 MHz with the 9750 MHz LNB)
filter_hz = 0                 # 0: the mode's (RADE 3000, SSB 2700, CW 500)
agc = "slow"
cw_pitch_hz = 700
pre_roll_s = 2.0              # audio kept before the signal (0..3; RADE: latents re-demodulated as far back)
post_roll_s = 1.5             # and after it (0..10)
open_db = 8                   # power gate (usb, lsb, cw): opens this far over the noise floor,
close_db = 4                  #   signal present while this far over it,
hang_s = 0                    #   closes after this long without (0: SSB 3 s, CW 5 s)
min_s = 1.0                   # overs with less signal are not kept
max_s = 600                   # longer overs are split

[tx]                          # DATV transmit (section 7): the slot config, plus
enabled = true                # false: no DATV transmit at all (file only; the Debian package ships false)
freq_hz = 2405500000          # carrier (uplink) centre
offset_hz = 1000000           # NCO offset; TX LO = freq_hz - offset_hz
sym_rate = 333000
modcod = "qpsk2/3"            # 8psk3/5 .. 8psk9/10 and short = true need TX core 1.2
atten_db = 30
callsign = "N0CALL"           # SDT service name and provider
band_min_hz = 2401500000      # the signal must lie in this band (file only)
band_max_hz = 2409500000
idle_atten_db = 89.75         # attenuation while armed / off (file only)
arm_timeout_s = 120           # armed without going on air: off (file only)
keyframe_mode = "auto"        # key-frame buffer: "auto" (measured) or "manual" (keyframe_ms), 7.4
# keyframe_ms = 500           # manual: the air time a key frame may take
# [tx.power_cal]              # output power calibration (7.8); without it no dBm is shown
# dbm_0dbfs = 7.0             #   dBm of a 0 dBFS signal at 0 dB attenuation
# note = "TX1 SMA, power meter"

[nbtx]                        # narrowband transmit (section 8): the settings, plus
enabled = true                # false: no narrowband transmit at all (file only; the Debian package ships false)
freq_hz = 2400250000          # dial (uplink RF)
mode = "usb"                  # usb | lsb | cw | ft8 | ft4 | tone | two_tone
offset_hz = -1000000          # TX LO = freq_hz - offset_hz at arming (|offset| 10 kHz .. 4 MHz)
atten_db = 40                 # on air
level_db = -6                 # peak IQ level, dBFS (-6: AD9363 IMD3 about -66 dBc; -1: about -50 dBc)
band_min_hz = 2400000000      # the signal must lie in this band (file only)
band_max_hz = 2400500000
idle_atten_db = 89.75         # armed / off / PA-gated pauses (file only)
arm_timeout_s = 120           # (file only)
xpdr_offset_hz = 8089500000   # downlink - uplink of the transponder (file only)
gate_hang_s = 1.0             # PA gating hang time, CW and FT8 / FT4 (file only)

[ws]
video_max_bytes = 1500000
video_max_ms = 1500
audio_max_ms = 2000
audio_max_bytes = 512000
stall_s = 30

[hardware]
mode = "board"                # "board" or "sim" (simulated cores, for front-end development on a PC)
# sim_ts = "/path/to/file.ts" # sim: TS played through the simulated receiver
# sim_fft = "1.1"             # sim: the FFT core: "1.1" (512..4096 points) or "1.0" (4096 only)
# sim_rx_core = "2.1"         # sim: the RX core: "2.1" (two slots, 8PSK, short frames; 1.14), "2.0" (two slots) or "1.4" (rx0 only)
# sim_tx_core = "1.2"         # sim: the TX core: "1.2" (8PSK, short frames; 1.14) or "1.1"
# sim_nbiq_core = "2.1"       # sim: the nbiq core: "2.1" (eight channels; 1.15) or "2.0" (five channels)
# sim_modcod = "qpsk2/3"      # sim: the simulated signal (sim_pilots, sim_sym_rate, sim_offset_hz, sim_esn0_db;
#                             #   " short" after the MODCOD for short frames, e.g. "8psk2/3 short")
# sim2_enabled = true         # sim: a second signal on the air, e.g. for rx1:
# sim2_modcod = "qpsk3/4"     #   sim2_pilots = true, sim2_sym_rate = 333000,
# sim2_offset_hz = 1250000    #   sim2_esn0_db = 7
# sim_nbtx_loss_db = 30       # sim: narrowband TX full scale at 0 dB attenuation reaches the receiver at -30 dBFS
# sim_lnb_offset_hz = 0       # sim: the LNB's frequency error (6.7): every downlink signal arrives this far off,
# sim_lnb_drift_hz_s = 0      #   drifting this fast, plus a random walk of this RMS per sqrt(s)
# sim_lnb_walk_hz = 0
# sim_rade_speech = "brian_g8sez.wav"  # sim: a RADE V1 station sending this speech (16 kHz mono WAV) on the narrowband band,
# sim_rade_downlink_hz = 10489640000   #   at this dial, level and repeat period
# sim_rade_level_dbfs = -86            #   (the receiver estimates about 5 dB SNR)
# sim_rade_period_s = 20
```

`plutosatd --sim` runs the whole daemon against simulated hardware on a
Linux host (macOS untested) (a fake DVB-S2 receiver that "receives" `sim_ts` or a
generated test stream, a simulated spectrum, a fake AD9363, a fake nbiq
core with a synthetic QO-100 narrowband transponder: the CW beacons at
10489.500 / 10490.000 MHz (F1A, 400 Hz shift; 1.12, before: on-off keyed at
10489.505 / 10489.995), the 400 bit/s BPSK beacon at 10489.750, keyed CW and
voice-like SSB stations, FT8 / FT4 near 10489.545 (section 6.5) over
noise; its overview and zooms are FFTs of the
simulated channel samples), with the same API, for front-end development.

**HTTPS.** With `tls = "auto"` and no `tls_cert` / `tls_key`, the daemon
makes a self-signed certificate on the first start, for `localhost`, the
host name (and `<name>.local`) and every interface address, and keeps it
next to the config file (`plutosatd-tls-cert.pem`, `plutosatd-tls-key.pem`
(mode 0600), `plutosatd-tls-names.txt`); it makes a new one when an
address or name is no longer in it. Browsers ask once to accept it.
`tls = "on"` needs `tls_cert` and `tls_key`. The board's config should use
`tls = "auto"` and `redirect_listen = "0.0.0.0:80"`.

**Debian package.** The `plutosatd` package (built by the firmware
repo's `boards/fishball/debian/build-debs.sh`) installs this file as a
conffile: web UI on `0.0.0.0:443` with `tls = "auto"`, port 80
redirecting, `web_root = "/usr/share/plutosat/web"`, a random admin
password made at installation (printed once), and **transmit disabled**
(`[tx] enabled = false`, `[nbtx] enabled = false`). The packaged
default stays readable as `/usr/share/plutosatd/plutosatd.toml.default`.

**Certificate download** (1.2): `GET /cert.pem` (`application/x-pem-file`)
and `GET /cert.crt` (`application/x-x509-ca-cert`, what iOS installs as a
profile) return the certificate in use (PEM, no key), without a login, on
the HTTPS listener and on `redirect_listen` (which redirects everything
else); `404` without TLS.

---

## 6. Narrowband receive

The narrowband polarisation (AD9363 `rx1` by default, `nb.source`) feeds
the PL narrowband core (nbiq 2.1): eight channels, each with its own NCO
and filters, written to rings in DDR. The daemon uses them like this:

| nbiq channel | rate | use |
|---|---|---|
| 0..3, 5..7 | 48 kS/s | the users' receivers: one channel per session, at most 7 at once (`nb.user_channels`); background owners (the FT8 decoder, 6.5; recorder channels, 6.6; the beacon lock, 6.7) take one each |
| 4 | 600 kS/s | the overview of the transponder: the PL FFT's `nb.spectrum` (146.5 Hz bins, 600 kHz span) |

All eight channels get the same FIR length, the longest the core's FIR
engine takes for the whole plan (nbiq `allocate()`: 190 taps at 12 MS/s,
the engine 90 % loaded; alias rejection 60 dB over 80 % of the band).
Channels are given out lowest first, skipping 4.

An nbiq 2.0 core (VERSION 0x0002_0000, five channels; bitstreams before
nbiq 2.1) still works: user channels 0..3 only (at most 4 sessions), 224
taps, the rings aligned for its address rule (the overview's ring 1 MB).
The daemon learns the core's version when it first opens it, so `channels`
in `GET /api/nb` says 7 until then.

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
connection; an eighth one while seven are open (a fifth while four are
open on a 2.0 core) gets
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
  "cw_pitch_hz": 700,       // 300..1200
  "name": "M0ABC"           // 1.2, optional: shown to the other users (a callsign); up to 16 characters,
                            //   letters, digits, space and / - _ . (others are removed), "" = none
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
  "created": 1730730000.123,
  "name": "M0ABC"                             // 1.2: null without a name
}
```

**Tuning.** A change of `freq_hz` inside the channel is done by the
fine-tune NCO on the ARM (phase-continuous: dragging the VFO gives no
clicks or gaps). When the passband centre gets more than `recentre_hz`
(12 kHz) from the channel centre, the channel's NCO is moved to it (one
register write, phase-continuous in the core, applied in the audio at the
sample where it takes effect); the other channels are never touched (the
filters of all the core's channels are designed once, for all of them in
use).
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
  "fft_len": 4096, "fft_len_config": 4096,   // 1.4: the overview's N in use, the configured one
  "vfo_min_hz": 739450000, "vfo_max_hz": 740050000,
  "channels": 7, "channels_free": 5, "channel_rate_hz": 48000,   // channels: the user channels (1.15: 7; a 2.0 core: 4)
  "zoom": {"rate_hz": 48000, "bins": 4096, "bin_hz": 11.71875, "fps": 11.7, "computed": "arm"},
  "audio": {"rate": 12000, "format": "s16le", "channels": 1, "block_samples": 360, "max_queue_ms": 200},
  "meter_hz": 10, "recentre_hz": 12000,
  "modes": ["usb", "lsb", "cw"],
  "filters": {"usb": [2400, 2700, 3000], "lsb": [2400, 2700, 3000], "cw": [200, 500]},
  "agc": ["fast", "medium", "slow", "off"],
  "defaults": { ... session settings ... },
  "smeter_cal_db": -24,     // 1.2: station S-meter calibration, admin (PUT /api/nb); the front end shows dBFS + this as dBm
  "beacon": { ... },        // 1.12: the beacon lock's short status (as in GET /api/radio)
  "channel_table": [
    {"channel": 0, "state": "session", "owner": {"kind": "session", "id": 3}, "session": 3},
    {"channel": 1, "state": "free", "owner": null},
    {"channel": 2, "state": "reserved", "owner": {"kind": "background", "name": "ft8"}},
    {"channel": 3, "state": "free", "owner": null},
    {"channel": 4, "state": "overview"},
    {"channel": 5, "state": "free", "owner": null},       // 1.15: channels 5..7 (nbiq 2.1)
    {"channel": 6, "state": "free", "owner": null},
    {"channel": 7, "state": "free", "owner": null}
  ],
  "sessions": [ ... session objects ... ],
  "stats": {"cpu_pct": 15.2, "periods_per_s": 100, "fir_load": 0.899, "fir_taps": 190,   // 1.15: fir_taps
            "core_drops": [0, 0, 0, 0, 0, 0, 0, 0],                                         // per nbiq channel (a 2.0 core: 5)
            "sessions": [{"id": 3, "channel": 0, "cpu_pct": 3.4, "lost_samples": 0, "audio_blocks": 1137, "recentres": 0}]}
}
```

(`stats.cpu_pct`: the narrowband thread, % of one A9 core: ring reads,
demodulation, zooms; per session its share.)

`PUT /api/nb` (admin): `centre_hz` (the overview stays within LO +-
5.7 MHz, else `400`), `source` (`"rx0"` / `"rx1"`: all narrowband
channels restart on the new input, the sessions keep running with a gap),
`fps`, `fft_len` (the overview's N, 512..4096: `bins` / `bin_hz` follow;
1.3; the object's `fft_len` / `bins` are the N in use, `fft_len_config` the
configured one, which differ on a 1.0 FFT core: 1.4), `zoom_fps`, `smeter_cal_db` (1.2). Returns the object above; every client gets `nb.config`.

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

`nb.sessions` (1.2), to every client when a session opens, closes or
changes frequency, mode, filter or name (so the front end need not poll
`GET /api/nb`):

```json
{"type": "nb.sessions", "sessions": [ ... session objects ... ], "channels_free": 2,
 "channel_table": [ ... as GET /api/nb ... ]}
```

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

### 6.5 Background FT8 / FT4 decoder

One FT8 or FT4 decoder runs in the daemon, independent of any browser
(off by default: `[ft8] enabled`, or `PUT /api/ft8` as admin). It
decodes the USB audio at a dial frequency `ft8.freq_hz` (IF Hz; default
739.544 MHz = 10489.544 MHz with the 9750 MHz LNB) slot by slot and sends
the decodes to the clients that subscribed to the WebSocket stream `ft8`;
the last `ft8.history` (1000) decodes are kept for `GET /api/ft8/decodes`.
The front end shows them in its decode list while its own (browser)
decoder is off.

**Audio source** (`ft8.source`):

* `"channel"` (default): a narrowband channel of its own, one of the seven
  user channels (four on an nbiq 2.0 core; channel table: `"reserved"`, owner
  `{"kind": "background", "name": "ft8"}`; then six users fit, and
  `nb.user_channels` can keep channels out of the users' reach). USB at
  `freq_hz` with `filter_hz` (3000) and `agc` (`"slow"`). It is not a
  session (not in `nb.sessions`, no client) and keeps the core open while
  enabled. With all user channels taken it waits (`state: "error"`, the
  allocator's message) and takes the next one that becomes free (retried
  every 3 s).
* `"session"`: no channel of its own; the audio of a user's USB session
  tuned to `freq_hz` (+-1 Hz) is decoded as well (the user's filter and
  AGC apply). Without such a session the decoder waits
  (`state: "waiting"`).

**Timing.** Slots are aligned to UTC by the board's **system clock**, so
the board must run NTP (`chronyd` or `systemd-timesyncd`): FT8 tolerates
about +-1 s of clock error (the decoder searches -2.0 .. +2.5 s around the
nominal start), FT4 about +-0.5 s. `clock` in the status reports what the
kernel knows (adjtimex: `synchronized`, `esterror_ms`, `maxerror_ms`, a
`warning` while unsynchronised); the daemon does not set the clock. The
narrowband thread stamps each 30 ms audio block with the system clock when
it read the ring data that completed it; the decoder takes the UTC of
the session's sample counter as the earliest stamp of the last 10 s minus
the demodulator delay (stamps are only ever late), follows a step of the
clock of more than 1 s at once, and cuts the slots in integer sample
numbers (the rules of the browser worker's `ft8-slots.js`: jitter up to
10 ms is ignored, gaps are silence, a step back of up to 2 s overwrites,
more starts over). A slot with less than 40 % of its audio (the first one,
a gap) is not decoded (`slots_skipped`).

**CPU.** Decoding runs in its own thread (`ft8d`, nice `ft8.nice` = 10:
the receive threads come first) on one A9 core at the end of each slot;
the narrowband thread only queues the audio (2048 blocks; `blocks_dropped`
counts what did not fit). `ft8.passes` (2) bounds the decode / subtract
passes; each pass that finds nothing new ends the decode. Measured on the
board, section 6.8.

`GET /api/ft8` (user): the status.

```json
{
  "enabled": true, "state": "running",         // "off" | "waiting" | "running" | "error"
  "error": null, "mode": "FT8", "slot_seconds": 15,
  "freq_hz": 739544000, "downlink_hz": 10489544000,
  "source": {"kind": "channel", "channel": 0, "session": 1},   // session: the nb session id fed to it
  "clock": {"source": "system", "synchronized": true, "esterror_ms": 0.5, "maxerror_ms": 12.0, "warning": null},
  "slots": 240, "slots_skipped": 1, "decodes": 37, "last_slot": 1793785800,
  "last": {"slot": 1793785800, "decodes": 1, "cpu_ms": 1070.2, "wall_ms": 1083.0, "coverage": 1.0},
  "cpu_ms": {"mean": 1071.0, "max": 1110.9, "slots": 20},   // CPU time per decoded slot, the last 20 (one setting)
  "wall_ms": {"mean": 1083.3, "max": 1161.2},
  "cpu_pct": 7.14,                                          // mean CPU ms / slot length: % of one core
  "blocks_dropped": 0, "history": 37,
  "config": { ... the [ft8] keys ... }
}
```

`PUT /api/ft8` (admin): any of the `[ft8]` keys (section 5; `mode` and
`source` in any case); `400` for invalid values. Applied at once (a mode,
dial or source change drops the slot being collected); returns the status;
the `ft8` subscribers get it as `ft8.status`. The change is not written to
the configuration file.

`GET /api/ft8/decodes?since=<UTC s>&limit=<n>` (user): `{"decodes":
[...], "total": n}`, oldest first: the decodes of slots after `since`
(default: all), at most the last `limit` (500).

**WebSocket**: subscribe to `ft8`. On subscribing, and after `PUT
/api/ft8`, `{"type": "ft8.status", ...the status...}`. After each decoded
slot (also when nothing was decoded):

```json
{"type": "ft8.decodes", "slot": 1793785800, "mode": "FT8", "freq_hz": 739544000, "downlink_hz": 10489544000,
 "cpu_ms": 1070.2, "wall_ms": 1083.0, "coverage": 1.0,
 "decodes": [
   {"mode": "FT8", "slot": 1793785800, "dt": 0.0, "freq": 1000.0, "snr": -1, "text": "CQ DL1SIM JO62",
    "kind": "standard", "i3": 1, "n3": 0, "to": "CQ", "de": "DL1SIM", "grid": "JO62",
    "payload": "00000023446416113f88", "crc_ok": true, "hard_errors": 0, "osd": false, "suspect": false,
    "nsym": 1, "pass": 1, "sync": 21.4,
    "rf_hz": 739545000.0, "downlink_hz": 10489545000.0}
 ]}
```

`slot`: the UTC of the slot boundary in seconds (FT4: also x.5). A decode
is plutosat-ft8's JSON object (`crates/plutosat-ft8/README.md`: `dt` s
relative to 0.5 s into the slot, `freq` the audio frequency of tone 0,
`snr` dB in 2500 Hz, the message fields) plus `rf_hz` (IF of tone 0:
dial + `freq`) and `downlink_hz`.

**`--sim`**: the simulated band has three signals around the default
dial, keyed by the host's wall clock: `CQ DL1SIM JO62` (FT8, even slots,
-95 dBFS, audio 1000 Hz), `DL1SIM G4SIM IO91` (FT8, odd slots, -97 dBFS,
1600 Hz) and `CQ DL2SIM JO31` (FT4, every slot, -98 dBFS, 2200 Hz); with
`mode = "FT4"` the decoder finds the FT4 one.

### 6.6 Background recorder

Recorder channels record a narrowband channel unattended, only while there
is a signal, independent of any browser (off by default: `[recorder]`,
section 5, or `PUT /api/recorder` as admin). Each enabled channel takes a
narrowband channel of its own, like the FT8 decoder's (`"channel"`
source): one of the seven user channels (four on an nbiq 2.0 core), channel table owner
`{"kind": "background", "name": "rec:<id>"}`, not a session, retried
every 3 s while all are taken. Several recorder channels can be
configured (at most 8; each enabled one needs a free channel). Like
every narrowband channel, a recorder's follows the beacon lock's
correction (6.7): its dial is the downlink frequency minus the LNB's
drift. While a recorder channel records an over, the lock ramps its
correction instead of jumping (as for a user's session). RADE's receiver
follows ramps of up to 1 Hz/s (plutosat-rade test
`follows_a_frequency_ramp`; at 1.5 Hz/s its frequency tracking falls
behind and the speech is lost): keep `beacon.slew_hz_s` plus the LNB's
drift below that (the default 0.5 Hz/s is).

| `mode` | records while | stores | post-processing |
|---|---|---|---|
| `"usb"`, `"lsb"`, `"cw"` | the passband level (before the AGC) is `open_db` over the noise floor for 300 ms; open while `close_db` over it; closed after `hang_s` without | the audio | none |
| `"rade"` | RADE V1 (FreeDV 2.0, `docs/rade.md`) is in sync | the audio and the demodulated latent symbols | RADE decoder + FARGAN -> speech |

The noise floor is the 10th percentile of the last 5 minutes of level
readings (10 per second); the gate starts working after 5 s. An over is
the signal plus `pre_roll_s` before (from a ring of the last 7 s, not
before the previous over's end) and `post_roll_s` after it; overs with
less than `min_s` of signal are dropped, longer than `max_s` are split.
RADE: the latents of the frames that went by while the receiver acquired
sync are demodulated again at sync, as far back as the pre-roll goes, so
the decoded speech starts with the over; frames whose pilots fail are kept
only if a good frame follows (the receiver holds sync 3 s after a signal
ends: that is not stored). In the post-processing RADE's unique-word check
applies (more than 7 UW errors in a second restarts the decoder); an over
whose first second fails and that fails in most seconds was a false sync
and is deleted (`recorder.deleted`, reason `"false_sync"`).

**Storage** (`recorder.dir`): one directory per over, named by its UTC
start and channel id (`20261118T120102.345Z-rade`): `meta.json` (the over
object), `audio.wav` (8 kHz 16-bit mono: 16 kB/s), RADE also `rade.sym`
(the latents as half floats: 4.1 kB/s, `docs/rade.md`) and, once decoded,
`speech.wav` (16 kHz 16-bit mono, aligned with `audio.wav`). The size
limit `max_mb` and the age limit `retention_days` delete the oldest overs
first (checked after each over and every minute). Overs cut short by a
restart are closed at the next start; pending decodes are resumed.

**Threads.** One per recorder channel in real time (`rec-<id>`, nice 5:
the 12 kHz audio to 8 kHz, the detector, the files); one shared
post-processing thread (`recpost`, nice `recorder.nice` = 19, one core at
most, slower than real time is fine) decodes the RADE overs in order.
CPU on the board: section 6.8.

`GET /api/recorder` (user): the status.

```json
{
  "rade_available": true,                     // built with RADE
  "error": null,                              // e.g. the store directory cannot be created
  "store": {"dir": "/var/lib/plutosat/recordings", "open": true, "overs": 12, "used_mb": 8.4, "max_mb": 2000, "retention_days": 30},
  "channels": [
    {"id": "rade", "mode": "rade", "enabled": true, "state": "running",   // "off" | "waiting" | "running" | "error"
     "error": null, "freq_hz": 739640000, "downlink_hz": 10489640000, "channel": 0, "session": 3,
     "live": {"sync": true, "snr_db": 6.2, "freq_offset_hz": -3.1,          // RADE; power gate: "gate", "level_dbfs", "floor_dbfs"
              "recording": {"id": "20261118T120102.345Z-rade", "duration_s": 4.2, "signal": true, "signal_s": 2.1},
              "overs": 12, "discarded": 1},
     "blocks_dropped": 0}
  ],
  "post": {"pending": 0, "current": {"state": "idle"}},   // or {"id": ..., "job": "decode" | "redemod"}
  "config": { ... the [recorder] keys ... }
}
```

`PUT /api/recorder` (admin): any `[recorder]` keys; `channels`, when
given, replaces the list (each entry completed with the defaults). `400`
for invalid values. Channels whose settings changed start again (an over
being recorded on them is closed); a new `dir` opens that store. Returns
the status; `recorder` subscribers get it as `recorder.status`. The change
is not written to the configuration file.

`GET /api/recorder/overs?recorder=<id>&before=<UTC s>&limit=<n>` (user):
`{"overs": [...], "total": n}`, newest first (default limit 100). An over:

```json
{
  "id": "20261118T120102.345Z-rade", "recorder": "rade", "mode": "rade",
  "state": "done",                           // "recording" | "done"
  "start": 1794974102.345,                   // UTC of the first audio sample (pre-roll included)
  "signal_start": 1794974104.300,            // where the signal was detected
  "duration_s": 13.3, "signal_s": 9.5,       // audio; with signal (gate open / RADE frames x 0.12 s)
  "freq_hz": 739640000, "downlink_hz": 10489640000, "audio_rate": 8000, "bytes": 245760,
  "info": {                                  // RADE:
    "frames": 79, "frames_backfilled": 4, "frames_held": 0, "syncs": 1,
    "snr_db": {"min": -1.2, "median": 6.5, "max": 8.0, "mean": 5.9},
    "freq_offset_hz": {"first": -3.0, "last": -2.8},
    "eoo": true, "eoo_bits": "1001...", "eoo_quality": 0.9    // the 180 end-of-over bits (hard), mean |soft|
                                             // after a re-demodulation also "redemod": {"shift_hz", "shifts_hz", "result"}
  },                                         // power gate: {"level_dbfs": {"mean", "max"}, "floor_dbfs"}
  "post": {"state": "done",                  // "none" | "pending" | "running" | "done" | "failed"
           "error": null, "cpu_s": 8.6, "rtf": 0.91, "at": 1794974130.1,
           "info": {"frames": 79, "segments": 1, "speech_s": 9.4, "uw_seconds": 9, "uw_fail_s": 0}}
}
```

`GET /api/recorder/overs/<id>` (user): the over. `GET
/api/recorder/overs/<id>/files/<name>` (user): `audio.wav`, `speech.wav`
(`audio/wav`), `rade.sym`, `rade.rt.sym` (the real-time symbols kept after
a re-demodulation); HTTP ranges (`206`) for seeking. `DELETE
/api/recorder/overs/<id>` (admin; `409` while it is recorded or decoded).
`POST /api/recorder/overs/<id>/decode` (admin): decode again.
`POST /api/recorder/overs/<id>/redemod` (admin, RADE; body optional
`{"shifts_hz": [0, -90, 90]}`, 1..9 shifts within +-500 Hz): demodulate the
stored audio again offline, once per frequency shift (the receiver pulls in
+-50 Hz; the shifts widen that), with the start re-demodulation at every
sync, keep the shift with the most good frames (the real-time symbols are
kept as `rade.rt.sym`), then decode. For overs the real-time receiver
caught late or mistuned.

**WebSocket**: subscribe to `recorder`. On subscribing and after `PUT`:
`{"type": "recorder.status", ...}`. `{"type": "recorder.over", "over":
{...}}` when an over starts, ends, and its post-processing starts and
ends; `{"type": "recorder.deleted", "id": ..., "reason": "too_short" |
"false_sync" | "retention" | "deleted"}`.

**`--sim`**: `hardware.sim_rade_speech` (a 16 kHz mono WAV, e.g. rade_c's
`wav/brian_g8sez.wav` from `crates/plutosat-rade/fetch-sources.sh`) adds a
RADE V1 station to the simulated band: the speech encoded once at start,
sent in USB at `sim_rade_downlink_hz` (10489.640 MHz, the default
recorder channel's dial) at `sim_rade_level_dbfs` (-86 dBFS: RADE estimates about 5 dB
SNR in 3 kHz) every `sim_rade_period_s` (20 s; the first over begins when
the narrowband core opens).

### 6.7 Beacon lock (1.12)

The LNB's crystal runs free: every downlink signal arrives off by the same
amount `c`, which drifts slowly (thermally: Hz per second at most). The
beacon lock parks a narrowband channel of its own on a beacon of the
narrowband transponder, measures `c` (the beacon's IF minus its nominal
IF) and takes it out of every receiver, so a station at a dial frequency
stays at that dial frequency. **Receive only**: transmit frequencies
(DATV and narrowband) are never corrected, the uplink does not pass the
LNB. Everything runs on the ARM (`[beacon]`, off by default; `PUT
/api/beacon` as admin).

**Beacons** (AMSAT-DL's narrowband plan; `beacon`):

| `beacon` | downlink | modulation | estimator |
|---|---|---|---|
| `"lower"` | 10489.500 MHz | CW, F1A (FSK) with 400 Hz shift | both tones' lines added (a two-line template), their interpolated frequencies averaged by power |
| `"centre"` (default) | 10489.750 MHz | 400 bit/s BPSK | the squared signal's line at twice the offset (squaring removes the data) |
| `"upper"` | 10490.000 MHz | CW, F1A, 400 Hz shift | as `"lower"` |
| `"custom"` | `freq_hz` (IF) | `modulation`: `"carrier"` (plain or on-off keyed), `"fsk"`, `"bpsk"` | as above |

The nominal IF is the downlink minus `radio.lnb_lo_hz`. For the F1A
beacons the nominal frequency is taken as the key-down tone and the
key-up tone as `fsk_shift_hz` (-400) from it; **which tone AMSAT-DL names
the nominal frequency has not been checked on the air**: if it is the
other one, every correction is 400 Hz off (set `fsk_shift_hz = 400`). The
centre beacon has no such ambiguity, hence the default.

**Channel.** One of the seven user channels (four on an nbiq 2.0 core;
channel table: `"reserved"`, owner `{"kind": "background", "name":
"beacon"}`; with the FT8 decoder's channel too, five users fit), on the input of `nb.source`, kept open while
the lock is enabled (the core stays open). It is centred on the nominal
frequency; when the estimate gets more than 8 kHz from the channel centre
the channel moves (to the nominal + the estimate rounded to 1 kHz; the
analysis starts anew). With no channel free the lock waits (`state`
`"waiting"`, the allocator's message in `error`) and retries every 3 s.

**Estimator** (`beacon/est.rs`). Averaged periodograms are indifferent to
the keying and to the data. *Search*: the whole 48 kS/s channel,
8192-point Hann frames (5.9 Hz bins), averaged over `search_avg_s` (2 s),
the strongest template within +-`search_hz` (10 kHz) of the channel
centre. *Tracking*: mixed by the prediction (phase-continuous NCO),
128-tap low-pass, decimated to 6 kS/s, 2048-point Hann frames zero-padded
to 4096 (1.46 Hz grid; BPSK: 0.73 Hz in the offset), averaged over `avg_s`
(1 s), the peak within +-`track_hz` (200 Hz) of the prediction,
interpolated by a parabola through the logarithms of three bins. A
measurement is dated at the middle of its window. `snr_db`: the
template's power over the median bin, dB per bin. Unit tests (simulated
beacons in noise, offsets -9 .. +8.5 kHz): the search within 3 Hz;
tracking within 0.05 Hz (carrier), 0.2 Hz (keyed CW, F1A, BPSK at -80
dBFS over -128 dBFS/Hz), 0.5 Hz (BPSK at about 10 dB SNR in 2.5 kHz, F1A
at -90 dBFS); under a 2 Hz/s drift each measurement is the frequency at
its window's middle within 0.3 Hz.

**Loop** (`beacon/lp.rs`). A critically damped alpha-beta filter (the
fading-memory filter of order 1, discount exp(-dt / `time_constant_s`))
keeps the offset and its drift: a constant drift is followed without lag.
Measurements below `min_snr_db` (10 dB) or more than 20 Hz (+ 2 Hz per
second since the last good one) from the prediction are misses. States:
`"searching"` -> (the search finds the beacon) `"locking"` -> (3 good
tracking measurements in a row) `"locked"`; misses for more than 3 s make
it `"holding"` (the prediction goes on with the last drift), and after
`lost_s` (60 s) without a good measurement it searches again (the
correction stays where it is). A miss while locking goes back to the
search.

**The correction** moves only while locked or holding. Every 10 ms (the
narrowband thread's period) it moves by the estimated drift (so a station
keeps its frequency while the LNB drifts) plus a catch-up towards the
estimate of at most `slew_hz_s` (0.5 Hz/s), which starts once the
correction is more than `hysteresis_hz` (0.25 Hz) off; no step is larger
than `max_step_hz` (0.05 Hz; 0.001 .. 0.1). What a receiver hears move is
the catch-up only: 0.5 Hz/s is 6.3 Hz over an FT8 transmission, which
plutosat-ft8 decodes (10 of 10 with up to 8 Hz of drift over the
transmission, none from 12 Hz: `tests/ft8_drift_survey.rs`). While nothing
receives (no user session, no DATV slot running) the correction takes the
estimate at once (a background decoder's channel may lose one slot to
that). With the lock switched off the correction returns to 0 the same
way. It is clamped to +-`max_correction_hz` (20 kHz; `out_of_range` in
the status).

**Who follows it.** The AD9363's RX LO is never retuned for it:

* the narrowband sessions and background channels (FT8, and any later
  background owner of a channel in the narrowband thread): the dial
  frequency + `c` is received; the fine-tune NCO on the ARM (f64 phasor,
  phase-continuous) takes each step; the channel's nbiq NCO moves only by
  the usual recentring rule (passband more than `recentre_hz` from the
  channel centre): one FINC write, applied in the DSP at the sample where
  it lands;
* the overview: its NCO follows when it is more than 20 Hz off (display
  only: a seventh of a bin);
* the DATV slots (`apply_datv`): the DDC removes `offset_hz` + `c`
  (`rx.status` `offset_applied_hz`, `lnb_correction_hz`); the slot thread
  follows `c` in steps of at most `max_step_hz` per poll (2 .. 5 ms), one
  DDC_FINC write each; a slot that (re)starts takes it at once;
* displayed frequencies are dial frequencies (actual - `c`): the
  wideband and overview spectrum frames' centres, the zoom frames, the
  sessions' `channel_centre_hz` (`tune_hz` relative to it).

The digital offsets absorb any correction up to `max_correction_hz` (20
kHz, at most 100 kHz): the nbiq NCOs and the DDCs cover the whole 12 MS/s
band; a session or DATV signal within the correction of the band's edge
is received clamped to the edge, as it would be without the lock.
Retuning the LO for a larger LNB error is left to the operator (`PUT
/api/radio`).

**Phase continuity of the PL NCOs** (checked in the RTL, 2026-11-18).
nbiq (`nbiq/rtl/nbiq_chan.sv`): `ph <= ph + finc` on every input sample;
only `EN = 0` clears the accumulator; FINC (`nbiq_axi.sv`, channel
+0x04) is one 32-bit register written by one AXI write, so the new
increment applies from one sample on, with no intermediate value. DVB-S2
RX DDC (`dvbs2/rtl/dvbs2_rx_ddc.sv`): the same (`if (take) ph <= ph +
finc`), the accumulator cleared only by the slot's or the core's reset
(`ddc_rst`); DDC_FINC (slot bank +0x20) is one 32-bit register. A
DDC_FINC of exactly 0 selects the bypass (`byp`), which adds 1 to the
cosine (exact unity gain at phase 0) but does not clear the accumulator:
an offset ramping through 0 Hz keeps its phase and changes the gain by
1/32768 for that one value. The station's fine-tune NCO (`nb/dsp.rs`
`TuneNco`) changes only its step. The simulated nbiq core keeps the
signals' phases on small FINC moves too.

`GET /api/beacon` (user): the status; `PUT /api/beacon` (admin): any of
the `[beacon]` keys (`400` for invalid values, `409` to enable it without
narrowband receive); returns the status with the new configuration;
applied at once (a change of the beacon, its modulation or the
estimator's settings restarts the search; the correction stays); not
written to the configuration file.

```json
{
  "enabled": true, "available": true,
  "state": "locked",              // "off" | "waiting" | "error" | "searching" | "locking" | "locked" | "holding"
  "locked": true,
  "beacon": "centre", "modulation": "bpsk",
  "beacon_hz": 739750000, "beacon_downlink_hz": 10489750000,
  "channel": 2, "channel_centre_hz": 739750000.0,   // the beacon's channel (actual IF)
  "correction_hz": 32.356,        // applied now by every receiver
  "estimate_hz": 32.469,          // the loop's estimate now (null before the first lock)
  "drift_hz_s": 0.2117,
  "out_of_range": false,          // the estimate exceeds max_correction_hz
  "snr_db": 34.0,                 // of the last measurement
  "measured_hz": 32.871, "residual_hz": 0.635, "last_age_s": 0.8,   // the last measurement, its residual against the prediction
  "measurements": 65, "misses": 0, "acquisitions": 1, "losses": 0,
  "bin_hz": 0.732,                // the estimator's grid, Hz of offset
  "error": null,
  "config": { ... the [beacon] keys ... }
}
```

WebSocket: subscribe to `beacon`: `{"type": "beacon.status", ...the
status...}` on subscribing, once a second and on a change (latest only).
The short form `{"enabled", "state", "locked", "correction_hz",
"snr_db", "beacon"}` is in `GET /api/radio` / `PUT /api/radio`, `GET
/api/nb` / `nb.config` and `rx.status` (`beacon`).

**`--sim`**: `hardware.sim_lnb_offset_hz`, `sim_lnb_drift_hz_s` and
`sim_lnb_walk_hz` make the simulated LNB's error (an offset, a drift and a
random walk with Gaussian steps once a second); it moves every signal of
the simulated narrowband band and the simulated DATV signals (not the
simulated wideband spectrum's shape). The band carries the three beacons
of the plan (F1A CW and BPSK as above).

Measured in simulation (2026-11-18). The whole lock fed faster than real
time (`beacon::tests`, 10 min each): an LNB 60 Hz off drifting 1.5 Hz/s
with a random walk of 0.05 Hz per sqrt(s): every beacon caught up in
under 300 s, then stayed within 0.54 .. 0.56 Hz (RMS 0.18 Hz); without the
walk within 0.01 .. 0.03 Hz; a rough walk of 0.3 Hz per sqrt(s) wants a
shorter time constant (5 s: within 1.3 Hz; 20 s: 2.6 Hz). An LNB 4.3 kHz
off with nothing receiving: corrected within 15 s. End to end in real
time (`tests/beacon_e2e.rs`: the daemon on the simulated cores, the LNB 8
Hz off drifting 0.25 Hz/s, a USB session on a PSK31 signal, the FT8
decoder, rx0 running; the lock switched on after 32 s): locked 5 s later,
the correction caught up at 0.5 Hz/s; 3130 PSK31 symbols decoded without
an error before, during and after the ramp, the carrier ending at 1000.85
Hz (dial 1000 Hz below it), never moving more than 1 Hz in a second; FT8
decoded in every slot, also during the ramp; rx0 locked throughout, its
DDC moved in steps of at most 0.05 Hz, its frequency error from 17 Hz to
below 1 Hz.

### 6.8 Measured on the board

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

**FT8 / FT4 decoder** (pluto2, 2026-11-04; the board's clock is not
NTP-synchronised, it says 2024: real FT8 signals would be missed, the
simulated ones are keyed by the same clock). CPU time per decoded slot
(`cpu_ms`, thread CPU time of `ft8d`), threads from /proc (% of one A9
core):

| | per slot | `ft8d` | narrowband thread |
|---|---|---|---|
| board hardware, channel source, rx1 at 739.544 MHz, FT8, 2 passes, no decodes | 0.47 s (max 0.51) | 3.3 % | 3.5 % (the decoder's channel 2.9 %) |
| `--sim`, FT8, one decode per slot: 1 pass | 0.72 s | | |
| `--sim`, FT8, one decode per slot: 2 or 3 passes | 1.07 s (max 1.11) | 7.4 % | 15 % (the simulated band) |
| `--sim`, FT4, one decode per slot: 1 / 2 / 3 passes | 0.65 / 1.02 / 0.93 s | | |

Busier slots cost more: plutosat-ft8's own measurements on this board
(`crates/plutosat-ft8/README.md`, "Performance") give 3.2 s for a busy
20 m slot with 27 decodes at 2 passes (1.5 s with 1 pass): about a fifth
of one core over the 15 s slot; FT4 with 15 signals 2.1 s per 7.5 s slot
(28 %). The other core stays free. No blocks were dropped.

---

## 7. DATV transmit

One transmit slot, `tx0` (the API keeps a list for later). It drives the
PL DVB-S2 transmitter (`dvbs2-tx`: RRC x CIC interpolator, NCO, AD9363
TX1) from the browser: the front end encodes with WebCodecs
(`VideoEncoder`, `AudioEncoder`) and sends the encoded access units over
`/ws/tx`; the daemon muxes them into a constant-rate transport stream at
exactly the channel's TS capacity, frames it into BBFRAMEs and paces them
into the TX DMA. Everything about transmitting needs `admin`; reading the
state, the plan and the status needs `user`. The receive slots run at the
same time (their own core and thread): the front end can watch its own
downlink on `rx0` while transmitting.

**Disabled by the station.** `[tx] enabled = false` in the config file
(only there: no API changes it; the Debian package `plutosatd` installs
its config with transmit disabled, section 5) leaves the core alone:
`tx_slots[0].available` and `tx.status.available` are false and `tx.arm`
fails with `409` / code `unavailable` and a message naming the switch
("tx0: DATV transmit is disabled on this station ([tx] enabled = false
in the daemon's config file)"), distinct from a bitstream without the
core ("... no dvbs2-tx core in this bitstream"). The admin enables it
by editing the file and restarting the daemon. `[nbtx] enabled` does the
same for narrowband transmit (section 8).

### 7.1 States

| state | the core | what happens |
|---|---|---|
| `off` | closed (another program, e.g. `plutosat tx`, may use it) | |
| `armed` | opened and locked, not framing; TX LO, DAC rate and DAC source set; attenuation `idle_atten_db` (89.75 dB) | waiting for the confirmation |
| `on_air` | framing; attenuation `atten_db` | media are muxed and sent; null packets (and the core's dummy PLFRAMEs) keep the carrier up when there is no input |

* **Arm** (`tx.arm` on `/ws/tx`): the configuration is checked, the core
  opened (`409` / `busy` when another process holds it, or, 1.11, while
  narrowband transmit holds the DAC: section 8). The reply
  `tx.armed` carries a `nonce` and a `summary` (carrier and TX LO
  frequency, symbol rate, MODCOD, attenuation, callsign, timeouts, the
  allowed band; 7.3) for the front end to show. The connection that armed
  is the **controller**.
* **On air** (`tx.on_air` with `"confirm": nonce`): the confirmation step;
  a wrong or missing nonce gives `not_confirmed`. The core starts, the
  configured attenuation is applied.
* **Release** (`tx.release`, PTT up): back to `armed` (the core stops
  framing, idle attenuation); `tx.on_air` with the same nonce goes on air
  again.
* **Off**: `tx.off`, or `POST /api/tx/0/off` by any admin (an emergency
  stop that needs no uplink connection).
* **Watchdogs**, in the TX thread (independent of the network side):
  * the controller sends `{"type": "tx.heartbeat"}` at least every
    `heartbeat_s` (default 3 s; send one every 0.5-1 s); a missing
    heartbeat in `armed` or `on_air` -> off, reason `heartbeat`;
  * the controller's `/ws/tx` connection closes -> off at once, reason
    `disconnected`;
  * on air for `timeout_s` (default 900 s) in one go -> off, reason
    `timeout` (arm again to go on);
  * armed for `arm_timeout_s` (120 s) without going on air -> off.
* Another admin's `tx.arm` while the slot is armed / on air: `busy`;
  with `"force": true` it takes over (the old controller is told `off`,
  reason `taken over`).

Every state change goes to every `/ws` client and to the controller as
`tx.state` (and as an `event`):

```json
{"type": "tx.state", "slot": 0, "state": "off", "previous": "on_air", "reason": "heartbeat", "controller": null, "time": 1730730000.1}
```

Reasons: `armed`, `on air`, `on air: carrier only`, `released`, `off`,
`off (REST)`, `heartbeat`, `disconnected`, `timeout`, `arm_timeout`,
`taken over`, `config` (the core and muxer restarted for a new
configuration or codec), `error` (`tx.status.error` says what),
`shutdown`.

### 7.2 REST

`GET /api/tx` -> `[slot]`, `GET /api/tx/0`:

```json
{
  "slot": 0, "available": true, "state": "on_air", "controller": 7, "reason": "on air",
  "config": { ... below ... },
  "limits": {"band_min_hz": 2401500000, "band_max_hz": 2409500000, "atten_max_db": 89.75,
             "sym_rates": [33000, 66000, 125000, 250000, 333000, 500000, 1000000, 1500000, 2000000]},
  "plan": { ... section 7.4 ... },
  "status": { ... the latest tx.status, section 7.5 ... }
}
```

Configuration (`GET` / `PUT /api/tx/0/config`, `PUT` admin, partial; the
file's `[tx]` section has the same keys):

```json
{
  "freq_hz": 2405500000,     // carrier centre = uplink frequency (RF). The whole signal, (1 + roll-off) x symbol rate,
                             //   must lie in band_min_hz .. band_max_hz (default the QO-100 wideband uplink 2401.5 .. 2409.5 MHz)
  "offset_hz": 1000000,      // NCO offset: the TX LO is freq_hz - offset_hz (keeps the LO leakage off the signal);
                             //   |offset| + half the signal within 0.45 x 12 MS/s; the status reports tx_lo_hz
  "sym_rate": 333000,        // one of tx_sym_rates (others work if they snap, below)
  "modcod": "qpsk2/3",       // qpsk1/4 .. qpsk9/10, 8psk3/5 .. 8psk9/10 (TX core 1.2) (no "auto")
  "pilots": false,           //   (use pilots with 8PSK: the receiver's 8PSK phase tracking without them needs a clean LO)
  "short": false,            // 1.14: short FECFRAMEs (TX core 1.2; no 9/10): 4 x the frames, a quarter of the frame time
  "rolloff": 0.35,           // 0.35 | 0.25 | 0.20
  "gold": 0,                 // PL scrambling Gold code 0..262142
  "atten_db": 30,            // AD9363 TX attenuation on air, 0 .. 89.75 dB (output power = the board's maximum - atten)
  "carrier_only": false,     // the test tone: an unmodulated carrier at freq_hz (needs offset_hz != 0: the tone is the NCO)
  "callsign": "M0XYZ",       // SDT service name and provider (1..32 printable ASCII)
  "video_codec": "h265",     // what the plan recommends: "h264" | "h265" | "av1" (the uplink's tx.stream decides what is sent)
  "audio_codec": "opus",     // "opus" | "aac"
  "audio_bps": 0,            // audio bit rate the plan assumes; 0 = the table's (section 7.4)
  "mux_delay_ms": 200,       // decoder delay: DTS = capture time + delay (the least; the plan raises it, 7.4)
  "keyframe_mode": "auto",   // the key-frame buffer (7.4): "auto" (measured from the uplink) | "manual" (keyframe_ms) (1.9)
  "keyframe_frames": 0,      // auto: the budget before the first measurement, average frames, 0 .. 30; 0 = by codec (14 H.264 / H.265, 5 AV1) (1.9: was the fixed budget, 14)
  "keyframe_ms": 500,        // manual: the air time a key frame may take, ms, 0 .. 5000 (0: not covered) (1.9)
  "queue_max_ms": 800,       // mux queue bound, in channel time (+ 2 frames: the muxer takes a frame at a time), beyond which video is dropped
  "inflight_ms": 50,         // BBFRAMEs queued ahead of the one on air, in air time (at least 2)
  "rate_margin": 0.05,       // safety margin of the target video bit rate
  "timeout_s": 900,          // hard limit of one transmission, 10 .. 7200
  "heartbeat_s": 3,          // controller heartbeat timeout, 1 .. 30
  "power_cal": null          // output power calibration (7.8), or {"dbm_0dbfs": 7.5, "points": [[2400e6, 7.5], ...], "note": "SMA, power meter"} (1.9)
}
```

`GET /api/tx/0` also carries `power` (1.9): the output estimate for the
configured `atten_db` on air (7.8, the same object as `tx.status.power`).

`PUT` returns the slot object and sends `tx.config` (`{"type": "tx.config",
"slot": 0, "config": {...}, "plan": {...}}`) to every client and `tx.rate`
to the controller. On air, `freq_hz`, `offset_hz` and `atten_db` change
live (TX LO, NCO register, attenuation), and so does `power_cal` (only the
estimate); everything else restarts the core
and the muxer (a short break, a new TS: receivers see a discontinuity).
The `keyframe_*` keys restart it only when they change the key-frame
budget in force (7.4).

**Symbol rates.** The front end offers the standard QO-100 rates (integer
S/s): 33000, 66000, 125000, 250000, 333000, 500000, 1000000, 1500000,
2000000. The DAC runs at 12 MS/s; the core supports *sps* = 12 MS/s /
symbol rate samples per symbol when *sps* <= 64 (the RRC alone) or *sps* =
P x R with P <= 64 and R 2..32 (RRC x CIC, the largest P). A requested
rate runs at the nearest supported *sps* within 0.5 % (searching outwards
when the nearest one is not supported), the receive slots' rule:

| requested | sps | P x R | exact rate |
|---|---|---|---|
| 33000 | 364 | 52 x 7 | 32967.03 |
| 66000 | 182 | 26 x 7 | 65934.07 |
| 125000 | 96 | 48 x 2 | 125000 |
| 250000 | 48 | 48 x 1 | 250000 |
| 333000 | 36 | 36 x 1 | 333333.33 |
| 500000 | 24 | | 500000 |
| 1000000 | 12 | | 1000000 |
| 1500000 | 8 | | 1500000 |
| 2000000 | 6 | | 2000000 |

The status and the plan report the exact rate (`sym_rate`) and the
requested one (`sym_rate_config`). A receive slot given the same requested
rate (e.g. 33000) runs at the same exact rate (decimation 182 = sps / 2).

`GET /api/tx/0/status`: the latest `tx.status`. `POST /api/tx/0/off`
(admin): off at once, returns the slot object.

`GET /api/tx/plan` (user): the plan (7.4) of the current configuration,
or of the query's `sym_rate`, `modcod`, `pilots`, `rolloff`, `audio_bps`,
`audio_codec`, `short` (1.14) (e.g. `/api/tx/plan?sym_rate=125000&modcod=qpsk1/2`).
`GET /api/tx/plan/table` (same query): the plan for every standard rate,
fastest first (the front end's table).

### 7.3 The uplink WebSocket `/ws/tx`

A dedicated WebSocket (authentication as `/ws`; `403` below admin), so
that the heavy upstream media and the TX control stay off `/ws` and the
heartbeat belongs to the connection that sends the media. The first
message is

```json
{"type": "tx.hello", "protocol": 1, "protocol_minor": 2, "server": "plutosatd 0.1.0", "role": "admin", "client": 9,
 "slot": { ... GET /api/tx/0 ... }}
```

Client -> server (replies carry `request` = the request's type and
`request_id` = its `id`; errors are `{"type": "error", "code", "message",
"request", "id"}` with the codes `invalid`, `busy`, `not_armed`,
`not_confirmed`, `not_controller`, `unavailable`, `hardware`, `radio`):

```json
{"type": "tx.stream", "id": 1, "video": {"codec": "h265", "description": null},
                               "audio": {"codec": "opus", "sample_rate": 48000, "channels": 2, "description": null}}
{"type": "tx.arm", "id": 2}                      // -> tx.armed {"nonce", "expires_in", "summary"} (below)
{"type": "tx.on_air", "id": 3, "confirm": "<nonce>"}   // -> tx.ok {"state": "on_air"}
{"type": "tx.heartbeat"}                         // every 0.5-1 s (no reply)
{"type": "tx.release", "id": 4}                  // -> tx.ok {"state": "armed"}
{"type": "tx.off", "id": 5}                      // -> tx.ok {"state": "off"}
{"type": "ping", "id": 6}                        // -> pong (as /ws)
```

The `tx.armed` reply (`expires_in` = `arm_timeout_s`; the countdown is
`tx.status.arm_expires_in_s`):

```json
{"type": "tx.armed", "request": "tx.arm", "request_id": 2, "slot": 0, "nonce": "3f9a1c0e5b7d2a64", "expires_in": 120.0,
 "summary": {"freq_hz": 2405500000, "tx_lo_hz": 2404250000, "offset_hz": 1250000, "sym_rate": 333333.333, "modcod": "qpsk2/3",
             "pilots": false, "short": false, "rolloff": 0.35, "atten_db": 30, "carrier_only": false, "callsign": "M0XYZ",
             "timeout_s": 900, "heartbeat_s": 3, "occupied_hz": 450000,
             "band_min_hz": 2401500000, "band_max_hz": 2409500000,   // the allowed band (1.4; GET /api/tx/0 limits)
             "arm_timeout_s": 120,                                    // 1.4
             "power": { ... 7.8, at atten_db ... }}}                  // 1.9
```

The whole signal, `freq_hz` +- `occupied_hz` / 2, lies within
`band_min_hz` .. `band_max_hz` (the arm checks it); a front end shows the
band and refuses the confirmation otherwise.

* `tx.stream` declares the codecs (before arming, or by the controller;
  again when they change: a change of codec on air restarts the muxer).
  `description` (base64) is the WebCodecs `decoderConfig.description` when
  the encoder gives one: avcC / hvcC (then length-prefixed NAL units are
  converted to Annex B, the parameter sets put in band before each key
  frame), av1C (the sequence header added to key frames that lack it),
  the AAC AudioSpecificConfig (raw AAC frames get an ADTS header). The
  simplest encoder settings need none of that: `avc: {format: "annexb"}`,
  `hevc: {format: "annexb"}`, AV1 as it comes (low-overhead OBUs; a
  temporal delimiter is added), Opus, `aac: {format: "adts"}`.
* Media from a connection that is not the controller are discarded (one
  `not_controller` error); media while armed are counted
  (`uplink.not_on_air`) and discarded.

**Binary uplink messages** (client -> server), the common header of 3.4
with the uplink fields; little-endian, header length H = 32:

| Offset | Size | Field |
|---|---|---|
| 0 | u8 | version = 1 |
| 1 | u8 | kind: 16 video access unit, 17 audio frame |
| 2 | u8 | TX slot (0) |
| 3 | u8 | flags: bit 0 key frame (video; set it on WebCodecs `type == "key"`) |
| 4 | u16 | header length H (32; the payload starts at H) |
| 6 | u16 | codec id (3.4: 1 H.264, 2 H.265, 3 AV1, 16 AAC, 19 Opus; 0 = as declared) |
| 8 | u32 | sequence number, per kind, +1 per message (gaps are counted: `uplink.seq_gaps`) |
| 12 | u32 | reserved (0) |
| 16 | i64 | capture time stamp, µs: the `EncodedVideoChunk` / `EncodedAudioChunk` `timestamp` (any clock of the client, the same for audio and video) |
| 24 | u32 | duration, µs (the chunk's `duration`; 0 = unknown) |
| 28 | u32 | reserved (0) |

Payload: video: one access unit (Annex B, or what the description says);
audio: one Opus packet or one AAC frame (ADTS, or raw with the
description).

Server -> client on `/ws/tx`: `tx.status` (5 Hz, "latest only" like the
status streams), `tx.state`, `tx.rate` (the plan of 7.4 with `"type":
"tx.rate"`: on going on air and on a configuration change: the target bit
rates for the encoders), `tx.keyframe` (`{"type": "tx.keyframe", "slot":
0}`: encode the next frame as a key frame, `encoder.encode(frame,
{keyFrame: true})`; sent on going on air and after video was dropped, at
most every 0.5 s), the replies.

**Time stamps.** The daemon maps the capture clock to its own monotonic
clock with one offset per uplink: the smallest (arrival - capture) seen,
followed downwards by at most 2 ms per access unit (so the timeline stays
smooth; restarted when the client's clock jumps by more than 10 s). Audio
and video keep their relative timing. The mux clock (PCR) is the
daemon's monotonic clock from the moment the core was enabled, kept on
the air time across dummy PLFRAMEs; an access unit's PTS = DTS = its
mapped capture time + `delay_ms` (no B-frames: WebCodecs realtime
encoders make none). The 33-bit PTS wrap (26.5 h) is far beyond
`timeout_s`.

**Rate control.** The browser should encode at the plan's `video_bps`
(constant bit rate, `bitrateMode: "constant"`, `latencyMode: "realtime"`)
and `audio_bps`. The mux queue is bounded at `queue_max_ms` of channel
time plus 2 frames (the muxer takes a frame's worth at a time, so the
queue swings by a frame): a video access unit that does not fit is
dropped, and so is every following one up to the next key frame (a key
frame is taken when the queue is at most half full even if it overshoots,
so a large key frame cannot lock the stream out); the client gets
`tx.keyframe`. Audio is never dropped for video; only when the queue is
completely backed up (twice the bound) is the queued video removed first,
then the oldest audio. Without input the muxer sends null packets (and
PCR / PSI), so the carrier stays up; if the TX thread falls behind, the
core sends dummy PLFRAMEs.

### 7.4 The plan

`GET /api/tx/plan`, `tx.rate`, `GET /api/tx/0` `plan`:

```json
{
  "sym_rate": 1000000.0, "sym_rate_config": 1000000, "sps": 12, "modcod": "qpsk2/3", "pilots": false,
  "short": false,                    // 1.14
  "frame_ms": 32.49,                 // the code's PLFRAME (8PSK 21.69, QPSK short 8.19, 8PSK short 5.49 at 1 MS/s)
  "ts_capacity_bps": 1322253,        // the TS rate the channel carries (the muxer runs at exactly this)
  "table_capacity_bps": 1324715,     // Kbch x Rs / PLFRAME symbols (the table's figure)
  "video_bps": 1111663,              // target of the video encoder (elementary stream)
  "audio_bps": 32000, "audio_codec": "opus",
  "overhead": {"psi_bps": 46125, "pcr_bps": 2133, "audio_ts_bps": 55583, "video_pes_bps": 21661, "ts_header_pct": 2.13, "margin": 0.05},
  "mux": {"psi_interval_ms": 100.0, "sdt_interval_ms": 100.0, "pcr_interval_ms": 30.0, "audio_pes_ms": 40.0, "keyframe_ms": 510.9,
          "delay_ms": 692.1, "queue_max_ms": 865.0, "max_queued_frames": 2,
          "keyframe": {"mode": "auto", "source": "default", "frames": 14.0, "ms": 510.9, "ratio": null, "fps": null, "samples": null}},  // 1.9
  "recommended": {"width": 960, "height": 540, "fps": 25.0, "keyint_s": 2.0, "keyint_frames": 50, "opus_bps": 32000, "opus_frame_ms": 20.0,
                  "table_row_sym_rate": 1000000}
}
```

**TS capacity.** A PLFRAME carries one BBFRAME of Kbch bits, of which
the 80-bit BBHEADER is not TS:

  TS capacity = Rs x (Kbch - 80) / S, with S = 32490 symbols per PLFRAME
  (33282 with pilots), Kbch the BBFRAME length of the MODCOD (QPSK 2/3:
  43040).

The default MODCOD is **QPSK 2/3, pilots off**: the plan's table figures
are Rs x Kbch / 32490 at the nominal rates (2 MS/s: 2.65 Mbit/s; 1 MS/s:
1.32; 500 k: 662 k; 333 k: 441 k; 250 k: 331 k; 125 k: 166 k; 66.7 k:
88 k; 33.3 k: 44 k); the exact TS rate is 80 / 43040 = 0.19 % less (and
follows the exact symbol rate).

**Overhead and target.** The muxer sends PAT and PMT together every
`psi_interval_ms` and the SDT with every k-th of them (`sdt_interval_ms`
= k x `psi_interval_ms`): the three tables would take 5 % of the
capacity at 3 x 1504 bit / (5 % of the capacity); that figure, at least
100 ms, at most 500 ms, is the PAT / PMT interval, and at most 2 s,
rounded up to a multiple of it, the SDT interval (the limits of TR 101
290, 1.3 / 1.5 and 3.2; DATV receivers do not mind longer ones, DVB
analysers do). The muxer sends each repetition one packet before the
interval is up (a PCR may delay it by a packet), so no gap exceeds it; at
33 kS/s (34.5 ms per packet): every 448.5 ms, the SDT every 1.79 s, 17 %
of the capacity (below 125 kS/s the tables take more than 5 %). A PCR
every `pcr_interval_ms` = max(30 ms, 3 packets) (in the video packets'
adaptation field: 8 bytes; a PCR-only packet when there is no video to
send). Audio frames are gathered into PES of `audio_pes_ms` (about 500
bytes of payload: 20..500 ms, at most 100 ms from 300 kbit/s and 40 ms
from 600 kbit/s of capacity), each with its PES header and the stuffing
of its last packet (~92 bytes on average); Opus frames carry a 3-byte TS
control header. Then

  video_bps = ((capacity - psi_bps - pcr_bps - audio_ts_bps) x (1 - margin)
               - video_pes_bps) x 184 / 188

with psi_bps the tables' packets at the intervals the muxer keeps,
audio_ts_bps = (audio_bps / 8 + 3 x Opus frames/s + 106 / PES duration) x
8 x 188 / 184 and video_pes_bps = 106 x 8 x fps x 188 / 184.

**Delays.** `max_queued_frames` = max(2, ceil(`inflight_ms` / frame)).
An access unit's last byte must leave the muxer before its DTS (= its
capture time + `delay_ms`). On its way are: the BBFRAMEs built ahead of
the air (`max_queued_frames`), the wait in the uplink queue for the next
BBFRAME to be built (the muxer takes a frame's worth at a time), the
frame's worth of PES ahead of it in the muxer at what the channel has
for media (media = capacity - psi_bps - pcr_bps), 50 ms of slack (uplink
jitter, the TX thread's polling), and then its own air time: for audio
the PES's gathering (`audio_pes_ms`) and its air time in the media
share, for a key frame (the largest video AU) its air time in the video
share (media - audio_ts_bps), `keyframe_ms`, the **key-frame budget**
(below: auto, `keyframe_frames` x video_bps / fps / video share, or
manual, `keyframe_ms` as configured). So

  delay_ms = max(mux_delay_ms, (max_queued_frames + 1) x frame
                 + frame x capacity / media + 50 ms
                 + max(audio_pes_ms + PES air time, keyframe_ms))

A key frame of 14 average frames takes about 14 frame periods at the
target rate (520 ms at 25 fps); browsers' hardware realtime H.264 / H.265
encoders make key frames of about 8-20 average frames (software AV1 and
the host test encoder 3.5-4.6: a budget of 5 suffices for those and
saves 300-800 ms; with too small a budget every frame for a few hundred ms
after a key frame leaves the muxer late, which standard receivers show as
a stutter, and the mux queue runs near its bound, so video is dropped).
The own web player absorbs late frames (about +40 ms there for 14
against 5); standard receivers play at PCR + delay. With a budget of 0
(manual, `keyframe_ms` 0) the key frame is left out (as up to protocol
1.3, delay 220 ms at 1 MS/s) and key frames are late at 1 MS/s
(`late_aus` grows with every key frame); a smaller budget trades late key
frames for less delay.

The mux queue bound (`mux.queue_max_ms`) is the larger of `queue_max_ms`
and 1.25 key-frame budgets, plus 2 frames (1.9): a key frame and the
frames behind it fit.

**The key-frame budget, auto and manual** (1.9, `keyframe_mode`):

* **auto** (default): the daemon measures the encoder. For every video
  access unit from the controller (also while armed, and also those the
  queue drops: it measures the encoder, not the channel) it keeps the
  key frame sizes against the mean size of the other frames between two
  key frames, and the frame rate between them (capture time stamps). A
  GOP counts with at least 5 other frames (a key frame forced right after
  another one is skipped); the window is the last 4 GOPs, and the
  measurement is the GOP with the largest key frame in time
  (ratio / fps). The budget is then ratio x 1.2 (margin) x
  `recommended.fps` / measured fps average frames (an encoder that thins
  its frame rate makes each frame larger), within 3 .. 40. Measuring
  against the other frames rather than the target is conservative (they
  are smaller than the average, which includes the key frames). Before
  the first complete GOP the budget is `keyframe_frames`, or with 0 (the
  default) by codec: 14 for H.264 / H.265, 5 for AV1. The measurement
  is kept across transmissions and starts over when the video codec
  changes. The web client sends its video while armed for this (the
  daemon counts it in `uplink.not_on_air` and discards it), so the first
  transmission already starts with a measured budget.
* **manual**: `keyframe_ms` is the budget: the air time a key frame may
  take, in ms (the time the station buffers for it). `delay_ms` follows
  it one to one once it exceeds the audio PES term.

**When the budget changes.** The budget sets `delay_ms`, and the delay
is part of every PTS / DTS (DTS = capture + delay, against a PCR that
runs at the air time). Changing it within a TS would move every
following time stamp: a larger delay leaves a gap in the PTS (a freeze
and an audio gap, or an audio resync, at standard receivers), a smaller
one makes PTS go backwards against the queued ones. A slow drift instead
(PTS running slower than PCR) stretches playback and makes receivers
resample or drop audio. So the budget is **fixed for a transmission**:
it is taken when the muxer starts (going on air, on air again after PTT
up, a restart for a configuration or codec change) from the measurement
so far, and a newer measurement applies at the next such start. The
uplink queue bound is set with it. `tx.status.keyframe` shows the budget
in force and the one the next transmission would use (`next`); the
slot's `plan` (`GET /api/tx/0`, `tx.config`) is the running
transmission's while on air, else the next one's.

| requested rate | 2 M | 1.5 M | 1 M | 500 k | 333 k | 250 k | 125 k | 66 k | 33 k |
|---|---|---|---|---|---|---|---|---|---|
| TS capacity, bit/s | 2644506 | 1983380 | 1322253 | 661127 | 440751 | 330563 | 165282 | 87182 | 43591 |
| target video, bit/s | 2341570 | 1726700 | 1111663 | 508587 | 338597 | 245595 | 112921 | 50228 | 16565 |
| PAT / PMT interval, ms | 100 | 100 | 100 | 136 | 205 | 273 | 500 | 500 | 500 |
| SDT interval, ms | 100 | 100 | 100 | 136 | 205 | 273 | 1000 | 1500 | 2000 |
| PCR interval, ms | 30 | 30 | 30 | 30 | 30 | 30 | 30 | 52 | 104 |
| audio PES, ms | 40 | 40 | 40 | 40 | 100 | 100 | 250 | 333 | 500 |
| key frame air time, ms | 516 | 514 | 511 | 500 | 620 | 825 | 780 | 1114 | 1154 |
| delay, ms | 664 | 673 | 692 | 814 | 1065 | 1403 | 1886 | 3190 | 5374 |
| queue bound, ms | 833 | 843 | 865 | 930 | 995 | 1291 | 1495 | 2378 | 3414 |

(QPSK 2/3, the table's Opus rate, H.265 with the budget before a
measurement, 14 frames; a PLFRAME lasts 16 ms at 2 MS/s, 1 s
at 33 kS/s.) `tx.status.mux.late_aus` counts access units (video AUs and
audio PES) whose last packet left the muxer after their DTS, as the
muxer sent them (a key frame larger than the budget, a stall of
the TX thread, an encoder above the target): auto corrects the budget at
the next transmission; in manual mode raise `keyframe_ms`, or raise
`mux_delay_ms` if it grows. In the host test of the pipeline (a CBR-like
encoder at the target, key frames of 4.6 average frames, every standard
rate) it stays 0; with encoders whose key frames are 14 x and 4 x the
other frames the auto budget measures 14.0 and 4.0, the next
transmission runs with 16.8 and 4.8 frames (1 MS/s: delay 796 and 357
ms, against 692 ms with the start value 14) and no access unit is late
(starting at 5 frames, the 14 x encoder's first transmission had 133
late video AUs in 20 s).

**Very low rates and browser encoders.** At 33 kS/s the target video
rate is about 17 kbit/s (66 kS/s: 50 kbit/s). That is below what browser
encoders reach at the recommended 320x180, 8 fps: WebCodecs AV1 / H.264 /
H.265 in realtime CBR mode have a floor of roughly 300-500 bytes per P
frame (20-30 kbit/s at 8 fps) and overshoot a lower `bitrate`, so the
mux queue fills and `tx.status.uplink.video_dropped` grows. A client then
thins the frame rate: it encodes only every n-th captured frame (the key
frame interval kept in time), so each frame gets n times the budget and
the stream gets under the target. The web client does this itself: when
its encoder stays above 1.25 x the target at its lowest bit rate setting
for 3 s, it halves the frame rate (every 2nd, then every 4th frame; back
after 6 s below half the target). A client with fixed settings can
encode at a lower `fps` than `recommended.fps` (e.g. 4 fps at 33 kS/s).

**The default video table** (`recommended`): the row whose capacity (at
QPSK 2/3 and the row's exact rate) is the largest that fits the actual
capacity, so another MODCOD picks the row of its capacity (2 MS/s at QPSK
1/4, 0.98 Mbit/s: the 500 kS/s row):

| Symbol rate | TS capacity (table) | Video | fps | Key frame interval | Opus | Opus frame |
|---|---|---|---|---|---|---|
| 2 MS/s | 2.65 Mbps | 1280x720 | 25 | 2 s | 32 kbps | 20 ms |
| 1.5 MS/s (added) | 1.99 Mbps | 1280x720 | 25 | 2 s | 32 kbps | 20 ms |
| 1 MS/s | 1.32 | 960x540 | 25 | 2 s | 32 | 20 ms |
| 500k | 662 kbps | 640x360 | 25 | 2 s | 32 | 20 ms |
| 333k | 441 | 640x360 | 20 | 2 s | 24 | 40 ms |
| 250k | 331 | 640x360 | 15 | 3 s | 24 | 40 ms |
| 125k | 166 | 426x240 | 15 | 3 s | 16 | 60 ms |
| 66.7k | 88 | 426x240 | 10 | 4 s | 12 | 60 ms |
| 33.3k | 44 | 320x180 | 8 | 4 s | 8 | 60 ms |

### 7.5 `tx.status`

5 Hz while armed / on air (1 Hz off) on `tx0.status` and to the
controller:

```json
{
  "type": "tx.status", "slot": 0, "time": 1730730000.1, "available": true,
  "state": "on_air", "controller": 9, "reason": "on air", "carrier_only": false, "error": null,
  "freq_hz": 2405500000, "tx_lo_hz": 2404250000, "offset_hz": 1250000,
  "sym_rate": 1000000.0, "sym_rate_config": 1000000, "sps": {"total": 12, "rrc": 12, "cic": 1, "text": "12 x 1"},
  "modcod": "qpsk2/3", "pilots": false, "short": false, "rolloff": 0.35, "gold": 0, "atten_db": 30,
  "power": {"atten_db": 30, "level_dbfs": -2.99, "carrier_only": false, "rel_db": -32.99, "calibrated": false,
            "cal_dbm_0dbfs": null, "dbm": null, "note": null},                     // 7.8 (1.9)
  "loopback": "off",                                                        // the AD9363 loopback (section 2, /api/radio)
  "radio": {"tx_lo_hz": 2404250000, "atten_db": 30, "tx2_atten_db": 89.75, "dac_rate_hz": 12000000, "loopback": "off"},   // read back from the AD9363
  "on_air_s": 12.4, "timeout_left_s": 887.6, "arm_expires_in_s": null, "heartbeat_age_s": 0.31,
  "frames": {"data": 380, "dummy": 1, "len_errors": 0, "hdr_errors": 0, "underruns": 0, "fifo_level": 32400,
             "fifo_frames": 1, "in_flight": 2, "built": 382, "rate": 30.8, "frame_ms": 32.49},
                 // fifo_level: the core's FIFO_LEVEL (TX core 1.2: FECFRAME bits held or reserved / 2; 1.1: symbols held)
  "rates": {"ts_capacity_bps": 1322253, "ts_out_bps": 1322100, "ts_useful_bps": 1250000, "null_pct": 5.4,
            "in_bps": 1150000, "video_bps": 1090000, "audio_bps": 32000,
            "target_video_bps": 1112598, "target_audio_bps": 32000},
  "mux": {"queue_bytes": 2100, "queue_items": 3, "queue_ms": 12.7, "queue_max_ms": 865, "delay_ms": 692.1,
          "psi_interval_ms": 100, "sdt_interval_ms": 100, "pcr_interval_ms": 30, "audio_pes_ms": 40,
          "ts_packets": 11826, "null_packets": 640, "skipped_packets": 0,
          "video_aus": 299, "audio_pes": 301, "late_aus": 0, "late_video": 0,
          "codecs": {"video": "h265", "audio": "opus"}},
  "uplink": {"video_in": 299, "audio_in": 600, "bytes_in": 365327, "video_accepted": 299, "video_bytes": 288948,
             "audio_bytes": 76379, "video_dropped": 0, "video_skipped": 0, "audio_dropped": 0, "keyframe_requests": 1,
             "not_on_air": 0, "stale": 0, "bad": 0, "clock_resets": 0, "seq_gaps": 0},
  "latency": {"queue_wait_ms": 26.0, "queue_wait_max_ms": 72.2, "air_wait_ms": 64.8, "daemon_to_air_ms": 107.0},
  "keyframe": {"mode": "auto", "source": "measured", "frames": 16.8, "ms": 613.1, "delay_ms": 796.3, "queue_max_ms": 865.0,   // 1.9
               "next": {"source": "measured", "frames": 16.8, "ms": 613.1, "delay_ms": 796.3},
               "measured": {"ratio": 14.03, "fps": 25.0, "samples": 4, "key_frames": 12, "key_bytes": 61200, "delta_bytes": 4360}},
  "cpu_pct": 6.1
}
```

* `keyframe` (1.9; also in the 1 Hz status while off): the key-frame
  budget (7.4) in force (on air; else what the next transmission would
  use): `mode`, `source` (`default`: the start value before a
  measurement, `measured`, `manual`), `frames` (average frames at the
  target), `ms`, the resulting `delay_ms` and queue bound; `next`: the
  budget the next transmission would start with (it differs from the one
  in force when a newer measurement came in on air); `measured`: the
  uplink's key-frame statistics (`ratio` and `fps` of the window's
  measurement, null before a complete GOP; `samples` GOPs in the window;
  `key_frames` seen; the last key frame's size and the mean size of the
  other frames, bytes).
* `power` (1.9): the output estimate at the attenuation in force (7.8);
  null while off.

* `arm_expires_in_s` (1.4): while armed, the seconds until the arm
  timeout switches off (`arm_timeout_s` after arming or the last
  release); null on air and off. `timeout_left_s` is the same for the
  on-air limit (null when not on air). `loopback`: as `/api/radio` (also
  in the 1 Hz status while off).
* `frames`: the core's counters since it was (re)started: data and dummy
  PLFRAMEs, length / header errors, DAC underruns, the FECFRAME buffer
  level (symbols) and frames waiting, BBFRAMEs submitted but not yet on
  air (`in_flight`), the data frame rate.
* `rates` (1 s window): TS to the core (`ts_out_bps`, equal to the
  capacity while no dummy frames are sent) and its non-null part, the
  media bit rate arriving (`in_bps`) and taken into the mux
  (`video_bps`, `audio_bps`: elementary stream), the targets.
* `mux`: the queue (`queue_ms` in channel time), the delays in force, the
  muxer's counters (`skipped_packets`: mux time skipped for dummy frames),
  `late_aus`.
* `uplink`: what came and what was dropped (`video_dropped`: overshoot;
  `video_skipped`: waiting for the key frame after a drop; `stale`:
  captured too long before the transmission began).
* `latency`: arrival -> into the muxer (`queue_wait_ms`), BBFRAME built ->
  its start on air (`air_wait_ms`), and their sum + half a frame
  (`daemon_to_air_ms`). Glass to air = the browser's capture + encode
  time + the uplink network + `daemon_to_air_ms` (+ the access unit's own
  air time, size / capacity).
* `cpu_pct`: the TX thread, % of one A9 core.

### 7.6 Watching the own transmission

* **The downlink**: configure `rx0` to the transmission (same
  `sym_rate` value, MODCOD, `offset_hz` = where the downlink lands in the
  RX band) and start it; TX and RX run concurrently. On the board with the
  AD9363 digital loopback (debugfs `loopback` = 1, `tx.status.loopback` /
  `/api/radio` `loopback` = `"digital"`) the RX sees the TX baseband:
  `rx0.offset_hz` = `tx.offset_hz`; otherwise the downlink comes via
  QO-100 (`rx0.offset_hz` = `freq_hz` + 8089.5 MHz - LNB LO - RX LO).
* **The preview** (`tx0.video`, `tx0.audio`): the TS being sent,
  demultiplexed by the same code as a receive slot (the M3 AU path: kinds
  1 and 2 with source 128, the discontinuity and epoch rules, a
  `tx.media` message like `rx.media`). It shows exactly what is on air
  (what was dropped is missing), costs nothing while nobody subscribes, and
  needs no receiver.
* **`--sim`**: the simulated TX core consumes the DMA at the symbol rate
  and loops its signal into the simulated receiver: while on air, `rx0`
  receives the transmission (when tuned to its rate, MODCOD, Gold code and
  `offset_hz` = `tx.offset_hz`) instead of the simulated test signal, so
  the front end sees its own transmission end to end.

### 7.7 Measured on the board

**Protocol 1.4** (pluto2, 2026-11-04; dvbs2_tx core 0x0001_0001, dvbs2_rx
0x0001_0300; AD9363 digital loopback; QPSK 2/3, `offset_hz` 1.25 MHz on
tx0 and rx0; `examples/txclient.rs` through an SSH tunnel, round trip 15
ms; the received TS captured from rx0's UDP output on the board):

| | 1 MS/s | 333 kS/s | 125 kS/s | 33 kS/s (32967) |
|---|---|---|---|---|
| stream (H.265 + Opus, looped) | 960x540 25 fps 950 k + 32 k / 20 ms | 640x360 20 fps 300 k + 24 k / 40 ms | 426x240 15 fps 100 k + 16 k / 60 ms | 320x180 8 fps 20 k + 8 k / 60 ms |
| on air | 40 s | 40 s | 40 s | 75 s |
| rx0 video AUs, byte-identical to the sent ones | 999 of 999 | 800 of 800 | 600 of 600 | 546 of 546 |
| `delay_ms` / `queue_max_ms` (= the plan, 7.4) | 363.7 / 465 | 667.0 / 595 | 1388.8 / 920 | 4864.8 / 2371 |
| `late_aus` / `late_video` | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| video dropped / skipped | 0 / 0 | 0 / 0 | 0 / 0 | 1 / 31 (the 20 kbit/s stream is above the 1.4 target, 16.6 kbit/s) |
| uplink -> rx0 video, median / p90 / max | 168 / 211 / 272 ms | 426 / 515 / 674 ms | 1029 / 1225 / 1387 ms | 4412 / 5140 / 5669 ms |
| `daemon_to_air_ms` (queue wait + air wait + half a frame) | 117 (36 + 65 + 16) | 344 (101 + 194 + 49) | 856 (211 + 515 + 130) | 3270 (842 + 1936 + 493) |
| received TS: PAT / PMT gap, max (interval) | 97.8 / 99.0 ms (100) | 204.7 / 204.7 ms (204.7) | 491.4 / 491.4 ms (500) | 483.0 / 483.0 ms (500) |
| SDT / PCR gap, max | 99.0 / 29.6 ms | 204.7 / 27.3 ms | 982.8 / 27.3 ms | 1863 / 103.5 ms |
| PAT gap by arrival at the UDP output, max | 132 ms | 295 ms | 525 ms | 990 ms |
| continuity errors, data / dummy PLFRAMEs, DAC underruns | 0, 1275 / 3 / 3 | 0, 425 / 1 / 2 | 0, 160 / 1 / 3 | 0, 78 / 1 / 3 |

The gaps are in TS time (packets x 188 x 8 / TS capacity, nulls
included; the TS arrived complete); by arrival they also contain the
PLFRAME granularity of the receiver (1 s at 33 kS/s). `late_aus` stays 0
at every rate (1.3 at 1 MS/s, delay 220 ms: 2 late). `loopback` was
`"digital"` in `tx.status`, `tx.status.radio` and `/api/radio` while armed
and on air (and in the 1 Hz `tx.status` while off). While armed
(`--arm-only`, with heartbeats) `arm_expires_in_s` counted down 119.0,
117.9, ... 113.5 over 6.7 s (`arm_timeout_s` 120) and was null after
`tx.off`; without heartbeats tx0 went off between 2.3 and 3.4 s after arming
(`heartbeat_s` 3).

**Protocol 1.3** (the M5 run): pluto2 (2026-11-04), dvbs2_tx core 0x0001_0001 (TX CIC), dvbs2_rx
0x0001_0200, AD9363 digital loopback (debugfs `loopback` = 1): the
daemon transmits on tx0 and receives the same signal on rx0 (`offset_hz`
1.25 MHz on both, QPSK 2/3, callsign M5TEST). The client
(`examples/txclient.rs`, as the front end would) runs on a PC and sends
ffmpeg-made H.265 + Opus elementary streams in real time (looped) over
`/ws/tx` through an SSH tunnel (round trip 13-14 ms), and watches rx0 on
`/ws`. CPU: the daemon from /proc (one A9 core = 100 %), TX + rx0 + the
wideband spectrum at 10 fps, two WebSocket clients.

| | 1 MS/s | 125 kS/s | 33 kS/s (32967) |
|---|---|---|---|
| stream | 960x540 25 fps 950 kbit/s + Opus 32 k / 20 ms | 426x240 15 fps 100 k + Opus 16 k / 60 ms | 320x180 8 fps 20 k + Opus 8 k / 60 ms |
| rx0 video AUs, byte-identical to the sent ones | 749 of 749 | 600 of 600 | 385 of 385 |
| decoded by ffmpeg (rx0 video file) | 749 frames | 600 | 385 |
| dropped / skipped / late (1.3: delay 220 ms, `late_aus` estimated) | 0 / 0 / 2 | 0 / 0 / 0 | 0 / 0 / 0 |
| uplink -> rx0 video, median / p90 / max | 166 / 206 / 290 ms | 1027 / 1221 / 1372 ms | 3800 / 4353 / 4734 ms |
| `daemon_to_air_ms` (queue wait + air wait + half a frame) | 115 (34 + 65 + 16) | 859 (214 + 515 + 130) | 3035 (624 + 1919 + 493) |
| data / dummy PLFRAMEs, DAC underruns | 966 / 3 / 3 | 160 / 1 / 3 | 53 / 1 / 2 |
| rx0 MER | 40.5 dB | 40.8 dB | |
| daemon CPU / TX thread | 15 % / 4.7 % | 8.5 % / 3.5 % | 7.5 % / 3.4 % |

(The dummy frames and underruns are those at the start, before the first
BBFRAME.) rx0 locks 0.3-0.6 s after going on air. MER of rx0 at other
offsets: 125 kS/s 43.0 dB (+250 kHz, -1.25 MHz), 333 kS/s 39.5 dB,
pre-LDPC BER 0 throughout.

The uplink -> rx0 time contains the tunnel twice (~14 ms), the time to
air, the PLFRAME on air and its decoding (one frame each: 32 ms at
1 MS/s, 260 ms at 125 kS/s, 1 s at 33 kS/s), and the one frame period an
unbounded video PES waits for the next one in the demultiplexer (3.6).
**Glass to air** (the browser's capture to the frame leaving the antenna)
is about: capture + encode in the browser (30-50 ms for realtime
WebCodecs; not measured here) + the LAN + `daemon_to_air_ms` + the access
unit's own air time (size / capacity: a 5 kB P frame at 1 MS/s, 30 ms):
about 0.2 s at 1 MS/s, 1 s at 125 kS/s, 3.2 s at 33 kS/s (the PLFRAME
duration dominates at low rates).

Heartbeat: with the connection open and the heartbeats stopped (the client
hangs), TX went off 2.7 s later (3.2 s after the last heartbeat,
`heartbeat_s` 3), reason `heartbeat`; rx0 lost lock. Tone
(`carrier_only`): the wideband spectrum's peak at +1250977 Hz (2.93 kHz
bins), -3.4 dBFS. Afterwards: loopback 0, the TX core's CTRL 0.

### 7.8 Output power

The status shows the output honestly: what the station knows exactly,
and dBm only when the station was calibrated.

* `level_dbfs`: the core's mean output power relative to a full-scale
  complex tone (0 dBFS = magnitude 32767 at the DAC input), computed from
  the RRC taps the core is loaded with: random QPSK symbols (+-23170 per
  axis) through the interpolator, the CIC's gain put back (the taps divide
  it out). About -3.0 dBFS at roll-off 0.35 (-3.9 at 0.25, -4.6 at 0.20),
  the same at every symbol rate within 1 dB; the peaks stay below 0.8 of
  full scale per axis. The carrier-only tone is at the same level (an RRC
  passes a random symbol stream at the power of a constant one). The
  protocol 1.3 run (7.7) saw the tone at -3.4 dBFS in the digital
  loopback.
* `rel_db` = `level_dbfs` - `atten_db`: the output relative to a 0 dBFS
  signal at 0 dB attenuation. Without a calibration this is all there is
  (`dbm` null, `calibrated` false): the AD9363's output at full scale
  depends on the frequency, the board's matching and filters, and the
  part (the datasheet's figure is a typical value, not this board's).
* `[tx.power_cal]` (config file, or `power_cal` in `PUT
  /api/tx/0/config`; `null` removes it): `dbm_0dbfs`, the output in dBm of
  a 0 dBFS signal at 0 dB attenuation, at the point where it was measured
  (the SMA, or after an amplifier: say so in `note`); or `points`,
  `[[freq_hz, dbm_0dbfs], ...]` ascending, interpolated linearly and flat
  beyond the ends (they take precedence over `dbm_0dbfs`). Then
  `cal_dbm_0dbfs` is the value at the carrier frequency and `dbm` =
  `cal_dbm_0dbfs` + `rel_db`, an estimate: the attenuator is assumed exact (check its steps
  at a few settings when calibrating), and an external amplifier is only linear below its
  compression point.

```toml
[tx.power_cal]
dbm_0dbfs = 7.0                       # or per frequency:
# points = [[2400e6, 7.0], [2410e6, 6.8]]
note = "TX1 SMA, power meter, 2026-11-18"
```

**Calibrating.**

1. *Power meter or spectrum analyser* (the best): connect it to TX1
   (through an attenuator rated for the power), go on air with the
   carrier-only tone (or the DVB-S2 signal; a thermal power meter reads
   both, a spectrum analyser needs channel power for the modulated
   signal) at an attenuation where the meter is accurate, e.g. 20 dB.
   Read `tx.status.power.rel_db`; then `dbm_0dbfs` = measured dBm +
   the external attenuator's loss - `rel_db`. Repeat at a few
   frequencies for `points`.
2. *The 40 dB cable loop into RX1* (the test board's setup, only as good
   as the receiver's own calibration): with RX gain fixed (manual gain)
   and a receive level calibrated against a known source (signal
   generator), the received power + the pad (40 dB) + the cable loss is
   the TX output; then as in 1. Without a calibrated receiver this gives
   only relative values (useful for checking the attenuator steps, not
   for dBm).

---

## 8. Narrowband transmit

Narrowband transmit (`nbtx`) sends on the QO-100 narrowband uplink
(2400.000 .. 2400.500 MHz) through the PL IQ transmitter (`iqtx`: a DDR
ring of 16-bit I/Q at 48 kS/s, read over S_AXI_HP0, interpolated to the
12 MS/s DAC, shifted by an NCO, switched onto TX1 instead of the DVB-S2
core while it runs). The daemon makes the signal on the ARM:

| mode | what is sent | from |
|---|---|---|
| `usb`, `lsb` | SSB voice, audio `ssb_low_hz` .. `ssb_high_hz` (300 .. 2700) above / below the dial | the browser's microphone (binary kind 18 on `/ws/nbtx`) |
| `cw` | the carrier at the dial, keyed by typed text (type-ahead), raised-cosine edges | `nbtx.cw` |
| `ft8`, `ft4` | a message in its UTC slots, tone 0 at `ft8_audio_hz` above the dial | `nbtx.ft8` |
| `tone` | one steady tone `tone_hz` above the dial | |
| `two_tone` | two tones `two_tone_hz` (0.5 each: the pair's PEP is the level, the mean power 6 dB below; the classic linearity test) | |

RADE V1 digital voice (FreeDV, `docs/rade.md`) needs no mode of its own:
the front end sends the RADE modem audio as the microphone audio in `usb`
with `compress_db` 0, `mic_gain_db` 0 and `mic_buffer_ms` >= 150 (a
linear path), and releases only after the end-of-over frame has played out.

Narrowband and DATV transmit share the DAC, the TX LO and the
attenuator: **one of them at a time**. Each holds the DAC from arming
until off; the other's arm fails with `busy` ("the transmitter is in use
by DATV transmit (tx0): switch that off first"). `GET /api/nbtx`
`dac_owner` says who holds it (`"tx0"`, `"nbtx"`, null).

All frequencies are uplink RF Hz. `freq_hz` is the **dial**: the
suppressed carrier in SSB, the carrier in CW, the frequency the FT8 / FT4
audio offset and the tones count from (as a USB transceiver's dial). The
front end derives it from the receiver: uplink = downlink -
`xpdr_offset_hz` (8089.5 MHz for QO-100).

Signal chain (12 kHz complex baseband, then x4 to the core's 48 kS/s):

* SSB: microphone gain, then either a hard clip at full scale or, with
  `compress_db` > 0, a look-ahead AGC (2 ms attack, raises quiet speech by
  at most `compress_db`) and a soft clipper; a Weaver modulator (65 dB
  Kaiser low-pass, measured opposite-sideband suppression >= 60 dB at
  400 .. 2500 Hz, passband ripple < 1 dB, 80 Hz and 3.3 kHz down > 50 dB).
* CW: PARIS timing (dit = 1.2 / `cw_wpm` s), `cw_rise_ms` (5 ms)
  raised-cosine edges (the element keeps its length between the 50 %
  points); keying sidebands of 30 WPM dits: < -35 dBc beyond 200 Hz,
  < -50 dBc beyond 300 Hz, < -60 dBc beyond 500 Hz. Characters: letters,
  digits, `. , ? / = + - ' ( ) : ; @ " ! &`, prosigns as `<AR>`; others are
  dropped.
* FT8 / FT4: plutosat-ft8's encoder and GFSK (the same waveform the
  decoder's tests use; checked against the decoder).
* All modes: `level_db` (peak IQ level), a 2 ms look-ahead peak limiter
  (never above full scale), 70 dB half-band interpolators.

### 8.1 States, interlocks

The states and the interlocks are DATV transmit's (7.1): `off` -> arm
(`nbtx.arm`: the core opened, the DAC taken, the TX LO set at
`idle_atten_db`; the reply `nbtx.armed` has the `nonce` and a `summary`)
-> `nbtx.on_air` with `confirm` = nonce -> `on_air`; `nbtx.release`
(PTT up) -> `armed`; `nbtx.off` / `POST /api/nbtx/off` -> `off`. The
connection that armed controls; heartbeat `nbtx.heartbeat` at least every
`heartbeat_s` (3 s), connection loss, `timeout_s` (600 s) on air in one
go and `arm_timeout_s` (120 s) armed switch off (reasons as 7.1). The
whole signal (`rf_range_hz`) must lie in `band_min_hz` .. `band_max_hz`
(checked by `PUT /api/nbtx/config` and at arming and going on air).

`[nbtx] enabled = false` (config file only) disables narrowband transmit
as `[tx] enabled` does DATV's (section 7): `available` false (`GET
/api/nbtx`, `nbtx.status`, `/api/info` `nbtx`), and `nbtx.arm` fails with
`409` / `unavailable`, "narrowband transmit is disabled on this station
([nbtx] enabled = false in the daemon's config file)"; without the iqtx
core the message says "... no iqtx core in this bitstream".

**Mode changes** only while not on air (`409`, code `on_air`); the dial,
levels, speeds, tones change live on air. The TX LO is set at arming
(`freq_hz - offset_hz`) and stays: tuning on air moves the core's NCO
while the dial is within 4 MHz (`nco_max_hz`) of the LO (beyond, the LO
is retuned).

**PA gating** (`cw`, `ft8`, `ft4`): while on air, the attenuation is
`atten_db` only while something is keyed: it goes to `atten_db` when the
first keyed samples are queued (60 ms before they reach the DAC) and back
to `idle_atten_db` `gate_hang_s` (1 s) after the last keyed sample went
out. So the TX LO leakage is not radiated in CW pauses and between FT8 /
FT4 transmissions. `nbtx.status.pa` is `"on"` or `"idle"`. SSB and the
tones keep `atten_db` while on air.

### 8.2 REST

`GET /api/nbtx` (user):

```json
{
  "available": true, "state": "armed", "controller": 7, "reason": "armed", "dac_owner": "nbtx", "rate": 48000,
  "config": { ... below ... }, "rf_range_hz": [2400250300, 2400252700],
  "limits": {"band_min_hz": 2400000000, "band_max_hz": 2400500000, "atten_max_db": 89.75, "idle_atten_db": 89.75,
             "nco_max_hz": 4000000, "xpdr_offset_hz": 8089500000, "gate_hang_s": 1.0, "arm_timeout_s": 120,
             "modes": ["usb", "lsb", "cw", "ft8", "ft4", "tone", "two_tone"], "mic_rate": 12000,
             "cw_wpm": [5, 60], "level_db": [-40, 0]},
  "status": { ... the latest nbtx.status ... }
}
```

`GET` / `PUT /api/nbtx/config` (`PUT` admin, partial; the file's `[nbtx]`
has the same keys):

```json
{
  "freq_hz": 2400250000,    // dial, uplink RF
  "mode": "usb",            // usb | lsb | cw | ft8 | ft4 | tone | two_tone
  "offset_hz": -1000000,    // TX LO = freq_hz - offset_hz when armed; |offset| 10 kHz .. 4 MHz
  "atten_db": 40,           // AD9363 TX attenuation on air, 0 .. 89.75
  "level_db": -6,           // peak IQ level, dBFS, -40 .. 0 (default -6, 1.13: was -1; 8.7)
  "mic_gain_db": 0,         // SSB: -30 .. 40
  "compress_db": 0,         // SSB: speech compression, 0 (off) .. 24
  "ssb_low_hz": 300, "ssb_high_hz": 2700,   // SSB audio band (low 100 .. 1000, high <= 3000, >= 500 Hz wide)
  "cw_wpm": 20,             // 5 .. 60
  "cw_rise_ms": 5,          // CW edge, 1 .. 15 (at most a dit)
  "ft8_audio_hz": 1500,     // FT8 / FT4 tone 0 above the dial, 100 .. 2900
  "tone_hz": 1000,          // tone mode, 100 .. 3000
  "two_tone_hz": [700, 1900],
  "mic_buffer_ms": 80,      // microphone jitter buffer, 20 .. 1000
  "timeout_s": 600,         // 10 .. 7200
  "heartbeat_s": 3          // 1 .. 30
}
```

`PUT` returns the object above (without `status`) and sends
`{"type": "nbtx.config", "config": {...}, "rf_range_hz": [...]}` to every
`/ws` client and the controller. `400` invalid / out of band, `409` a
mode change on air. `GET /api/nbtx/status`: the latest `nbtx.status`.
`POST /api/nbtx/off` (admin): off at once. `/api/info` has `nbtx:
{"available": bool}`.

### 8.3 The uplink WebSocket `/ws/nbtx`

Authentication as `/ws`; `403` below admin. First message:

```json
{"type": "nbtx.hello", "protocol": 1, "protocol_minor": 11, "server": "plutosatd 0.1.0", "role": "admin", "client": 9,
 "nbtx": { ... GET /api/nbtx ... }}
```

Client -> server (replies carry `request` and `request_id`; errors
`{"type": "error", "code", "message", "request", "id"}`, codes
`invalid`, `busy`, `not_armed`, `not_confirmed`, `not_controller`,
`unavailable`, `hardware`, `radio`):

```json
{"type": "nbtx.arm", "id": 1, "force": false}         // -> nbtx.armed {"nonce", "expires_in", "summary"}
{"type": "nbtx.on_air", "id": 2, "confirm": "<nonce>"} // -> nbtx.ok {"state": "on_air"}
{"type": "nbtx.heartbeat"}                            // every 0.5 .. 1 s
{"type": "nbtx.release", "id": 3}                     // -> nbtx.ok {"state": "armed"}
{"type": "nbtx.off", "id": 4}                         // -> nbtx.ok {"state": "off"}
{"type": "nbtx.cw", "id": 5, "text": "CQ DE M0ABC K", "clear": false}
      // controller: queue text (clear: drop the queue first; {"clear": true} alone stops at once)
      // -> nbtx.ok {"cw": {"queued": 13, "dropped": 0, "pending": "CQ DE M0ABC K", "pending_s": 4.3}}
{"type": "nbtx.ft8", "id": 6, "text": "DL1ABC M0ABC IO91", "parity": "odd", "enabled": true}
      // controller, any subset: text (checked: it must encode; "" = none), parity "even" | "odd",
      // enabled (true needs mode ft8 / ft4 and a text), "halt": true (stop the transmission in progress, 5 ms ramp)
      // -> nbtx.ok {"ft8": {...as nbtx.status ft8...}}
{"type": "ping", "id": 7}
```

The `nbtx.armed` summary: `freq_hz`, `mode`, `rf_low_hz`, `rf_high_hz`,
`downlink_hz` (dial + `xpdr_offset_hz`), `tx_lo_hz`, `offset_hz`,
`atten_db`, `level_db`, `timeout_s`, `heartbeat_s`, `band_min_hz`,
`band_max_hz`, `arm_timeout_s`, `pa_gating`.

**FT8 / FT4 timing.** While `enabled`, the message is sent in every slot
of its parity (even: UTC / period even, i.e. FT8 :00 / :30, FT4 every 15
s from :00), starting 0.5 s after the slot boundary by the board's system
clock (NTP, as for the decoder, 6.5); enabled during the first tenth of a
slot (1.5 s FT8, 0.75 s FT4) it starts at once (late: `dt` > 0). A new
text applies from the next transmission; `enabled: false` lets the one in
progress finish, `halt` ends it. Events to the controller:

```json
{"type": "nbtx.ft8_tx", "slot": 1793785815, "mode": "FT8", "text": "DL1ABC M0ABC IO91", "audio_hz": 1500, "dt": 0.0, "start": 1793785815.5}
{"type": "nbtx.ft8_done", "slot": 1793785815, "text": "DL1ABC M0ABC IO91", "complete": true}
```

**Microphone** (binary, client -> server; the header of 7.3, H = 32):
kind **18**, codec id 1 (or 0): int16 little-endian mono PCM at **12
kHz**, any block length up to 1 s (20 ms recommended), sequence number
+1 per block, capture time stamp as 7.3. Only the controller's blocks
are used, and only on air (others are counted: `mic.stats.not_on_air`).
The daemon holds `mic_buffer_ms` (80 ms) before it starts sending
(silence meanwhile) and again after the buffer ran dry
(`mic.stats.underruns`); more than that + 300 ms is cut back to the target
(`dropped`): the browser's clock and the DAC's may differ.

Server -> client: `nbtx.status` (5 Hz, latest only), `nbtx.state`,
`nbtx.config`, `nbtx.ft8_tx`, `nbtx.ft8_done`, the replies.
`nbtx.state` (and `nbtx.config`) also goes to every `/ws` client:

```json
{"type": "nbtx.state", "state": "on_air", "previous": "armed", "reason": "on air: usb", "controller": 9, "mode": "usb", "time": 1793785800.1}
```

### 8.4 `nbtx.status`

```json
{
  "type": "nbtx.status", "time": 1793785800.2, "available": true, "state": "on_air", "controller": 9, "reason": "on air: usb",
  "mode": "usb", "freq_hz": 2400250000, "rf_range_hz": [2400250300, 2400252700], "downlink_hz": 10489750000,
  "tx_lo_hz": 2401250000, "nco_hz": -1000000,
  "atten_db": 40, "pa": "on", "level_db": -6,
  "levels": {"mic_peak_db": -12.3,          // microphone x gain, dBFS (above 0: clipped; mic_clipping)
             "out_peak_db": -6.0,           // IQ output peak
             "limiter_db": 0.0, "compressor_db": 6.2, "mic_clipping": false},
  "on_air_s": 12.4, "timeout_left_s": 587.6, "arm_expires_in_s": null, "heartbeat_age_s": 0.4,
  "core": {"rate": 48000, "queued_ms": 60.1, "written": 595200, "read": 592320, "underruns": 0, "short_writes": 0, "version": 65536},
  "mic": {"buffer_ms": 82.5, "target_ms": 80, "stats": {"blocks": 620, "samples": 148800, "underruns": 0, "dropped": 0, "seq_gaps": 0, "not_on_air": 0}},
  "cw": {"pending": "DE M0ABC K", "current": "Q", "sent": "CQ CQ", "sent_total": 5, "pending_s": 3.1, "keyed": true, "wpm": 20},
  "ft8": {"mode": "FT8", "enabled": true, "text": "CQ M0ABC IO91", "parity": "even", "audio_hz": 1500,
          "transmitting": {"slot": 1793785800, "text": "CQ M0ABC IO91", "dt": 0.0}, "next_slot": 1793785830, "sent": 3},
  "radio": { ... the AD9363 TX state ... },
  "error": null
}
```

Off: `{"type", "time", "available", "state": "off", "controller", "reason", "arm_expires_in_s": null, "dac_owner", "error"}`.

### 8.5 `--sim`

The simulated iqtx core plays its ring in real time and the simulated
narrowband receiver (6) hears it as the transponder would return it, 50
ms later: at IF = TX RF + `xpdr_offset_hz` - `radio.lnb_lo_hz` (the dial
2400.250 MHz comes back at 10489.750 MHz) and at TX full scale -
attenuation - `hardware.sim_nbtx_loss_db` (30) dBFS. A session tuned to
the downlink hears the own SSB / CW / tones; the background FT8 / FT4
decoder decodes the own messages. (DATV transmit's simulation feeds the
DVB-S2 receiver instead, 7.6.)

### 8.6 Hardware

The board driver (`nbtx/hw.rs`) follows `iqtx/README.md` (core 1.x, UIO
device `iqtx`, registers at 0x7C550000, the 1 MB ring at 0x3E700000): 48
kS/s (RATE 50), a 5.3 ms start / stop ramp (RAMP 8), GAIN 1.0, FINC from
the dial's offset to the TX LO; the TX source mux is switched to IQ at
the start and back to DVB-S2 at the stop. The daemon keeps 60 ms queued
in the ring. Tested against the simulated core (`tests/nbtx_e2e.rs`), a
register mock and on the board (below). A daemon built without
`regs/iqtx.toml` reports `available: false` on the board.

### 8.7 Measured on the board

pluto2 (2026-11-18), iqtx 1.0, TX1 cabled to RX1 through 40 dB, dial
2320.250 MHz, `offset_hz` 250 kHz (TX LO = RX LO = 2320.000 MHz), the
narrowband receiver on `rx0` (configuration: `[radio] rx_lo_hz` 2320 MHz,
`lnb_lo_hz` 0; `[nb] source = "rx0"`; `[nbtx] band_min_hz` / `band_max_hz`
2320.0 / 2320.5 MHz, `xpdr_offset_hz` 0); the RF was also captured with the
nbiq tool (1 MS/s and 100 kS/s channels):

| test | result |
|---|---|
| tone, two-tone | frequency exact to 0.1 mHz (one reference clock); `out_peak_db` = `level_db`; no ring underruns, `queued_ms` 60 |
| two-tone, PEP -1 / -6 dBFS (`atten_db` 20) | IMD3 -50 / -66 dBc, IMD5 -66 / -72 dBc (the AD9363's TX: the same with the `iqtx` tool) |
| USB / LSB, two-tone microphone audio (-1.2 dBFS) | opposite sideband <= -80 dBc, carrier <= -80 dBc, IMD3 -55 dBc at -2.2 dBFS out; microphone buffer 70 ms, no gaps |
| USB, speech (test WAV), `compress_db` 0 and 12 | in band (300..2700 Hz) to the receiver's noise floor |
| CW 20 WPM | 60 / 180 ms elements and the spaces exact, 3.0 ms 10-90 % edges; keying sidebands -46 dBc beyond 200 Hz, -63 beyond 300, -72 beyond 500; PA gating: `atten_db` with the first element (complete), idle 1 s (`gate_hang_s`) after the last |
| FT8, FT4 | decoded by the background decoder on the same dial: SNR +15 / +14 dB, dt 0.01 s, audio offset exact |
| RADE V1 (USB, linear path) | encoded in Node with the browser's wasm and sent as microphone audio: received in sync 9.6 s, SNR 32 dB, end of over seen, feature loss 0.084 (the same as without a channel); browser to browser (the NB TX view with a fake microphone, the receiver's RADE decoder): in sync, SNR 32 dB, the over and 11.7 s of speech decoded, no page errors |
| interlocks | heartbeat stopped: off after 2.5 s (`heartbeat`); connection closed: off (`disconnected`); `timeout_s` 10: off after 10.0 s; DATV armed -> `nbtx.arm` `busy`, and the reverse; after off: iqtx `CTRL` 0, `TX_SRC` 0 (DVB-S2), TX attenuation 89.75 dB |

The AD9363's analog TX limits what reaches the antenna (the core's own
images and NCO spurs, <= -72 dBc, were below what the cable loop
resolves): image -41 dBc (TX quadrature calibration repeated: the same),
LO leakage -30 dBc below a -6 dBFS tone (hence `offset_hz` and PA
gating), the "-3f" product of the modulator -60 dBc at -6 dBFS and -42 dBc
at full scale. On a cable loop keep RX LO and TX LO 100 kHz or more apart
when measuring images: with equal LOs the receiver's quadrature tracking
mixes its own image correction with the TX image (-25 .. -78 dBc, varying
from start to start).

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
* v1.2 (2026-11-04), DATV transmit (M5) and fixes. Additions only:
  * section 7: the TX slot (`/api/tx`, `/api/tx/0`, `/api/tx/0/config`,
    `/api/tx/0/status`, `/api/tx/0/off`, `/api/tx/plan`,
    `/api/tx/plan/table`), states off / armed / on air with the
    confirmation nonce, heartbeat, hard timeout, the carrier-only tone;
    the uplink WebSocket `/ws/tx` (`tx.stream`, `tx.arm`, `tx.on_air`,
    `tx.release`, `tx.off`, `tx.heartbeat`; `tx.hello`, `tx.armed`,
    `tx.ok`, `tx.status`, `tx.rate`, `tx.keyframe`, `tx.state`) with the
    binary uplink kinds 16 (video) and 17 (audio); streams `tx0.status`,
    `tx0.video`, `tx0.audio` (the preview, source 128) on `/ws`;
    `tx.state`, `tx.config` to every client; the TX symbol rates (the
    standard QO-100 list, snapped to the nearest supported samples per
    symbol); the plan (TS capacity formula, overhead, target bit rates,
    the default video table); `/api/info` `tx_slots`, `tx_sym_rates`;
    `/api/stats` `tx`; config `[tx]`;
  * narrowband audio has its own real-time queue per client (3.5): it no
    longer waits behind queued DATV video;
  * `nb.sessions` to every client on session changes; an optional session
    `name` (`nb.open` / `nb.set`, session objects); `nb.smeter_cal_db`
    (default -24, `PUT /api/nb`);
  * `GET /cert.pem`, `/cert.crt`: the HTTPS certificate (also on
    `redirect_listen`);
  * receive slots: on RX cores >= 1.2 the timing integrator starts at the
    requested rate (section 2, symbol rates);
  * removed a duplicated table fragment in 6.6.
* v1.3 (2026-11-04), FT8, PLS, FFT result DMA. Additions only:
  * the background FT8 / FT4 decoder (6.5): `GET` / `PUT /api/ft8`,
    `GET /api/ft8/decodes`, the stream `ft8` (`ft8.decodes`,
    `ft8.status`), config `[ft8]`; the narrowband channel table shows its
    channel as `reserved` (owner `background` / `ft8`); `GET /api/nb`
    `stats.sessions[].background`; FT8 / FT4 signals in the `--sim` band;
  * receive slots on RX cores >= 1.2: `rx.status` `pls` (the PLS
    decoder: last data / last decode, counters, metrics, frequency
    estimate, seen MODCODs, 3.3) and `scan.pls` / `detected` /
    `unsupported`; MODCOD "auto" takes the PLS decoder's result as a hint
    (tried first, accepted when frames decode; section 4), config
    `scan.pls`, `scan.pls_count`;
  * spectrum: `fft_len` (`PUT /api/spectrum`, `PUT /api/nb`, config
    `spectrum.fft_len`, `nb.fft_len`; 512..4096 on FFT cores >= 1.1),
    `GET /api/spectrum` `readout` ("dma" / "axi-lite"), `fft_lens`,
    `sources[].bins`; config `spectrum.dma`; spectrum messages may carry
    fewer than 4096 bins.
* v1.4 (2026-11-04), TX follow-ups. Additions only, but the TX plan's
  numbers change:
  * `/api/radio` and `tx.status` `loopback` (the AD9363 BIST loopback,
    read only: "off" / "digital" / "rx_to_tx"; `--sim`: "digital"; 2,
    7.5, 7.6); the web preview's Auto rx0 path follows it;
  * `tx.armed` summary `band_min_hz`, `band_max_hz`, `arm_timeout_s`
    (7.3); `tx.status` `arm_expires_in_s` (7.5);
  * the TX muxer keeps PAT / PMT within 0.5 s and the SDT within 2 s at
    every rate (TR 101 290): plan `mux.sdt_interval_ms`, `tx.status`
    `mux.sdt_interval_ms`; `psi_bps` as the muxer sends (33 kS/s: video
    target 19.4 -> 16.6 kbit/s; 7.4);
  * the TX delay rule covers a key frame (`keyframe_frames`, default 5;
    plan `mux.keyframe_ms`) and the PES ahead at the media share
    (1 MS/s: 220 -> 364 ms); `late_aus` counted exactly by the muxer
    (7.4);
  * 7.4: browser encoders at very low symbol rates (frame-rate thinning);
  * spectrum: `GET /api/spectrum` / `spectrum.config` `fft_len` (in use)
    and `fft_len_config`; `nb.config` / `GET /api/nb` `bins`, `bin_hz`,
    `fft_len` report the overview's N in use (a 1.0 FFT core: 4096, was
    the configured one), `fft_len_config`; reduced spectra (`bins` < N)
    carry the centre of their bins (2, "Spectrum"); config
    `hardware.sim_fft` (5).
  * MODCOD "auto" with the PLS decoder (4): hints by the reconfiguring
    rule of `dvbs2-rx --detect` (one decode instead of `pls_count` equal
    ones), decodes of the loaded code confirm it (no early move on failed
    frames, up to 3 dwells), unconfirmed hints tried again (up to 8 times
    per pass), the pilots flipped while lost; event `locked again: ...`;
    `scan.pls_count` now counts decodes of the loaded code (codes this
    receiver cannot decode: 2 x `pls_count` equal ones). Measured on RX
    core 1.3 at 1 MS/s: start to lock median 0.45 s (was 0.55 s), from
    a null-packet TS 1.05 s (was 2.5 s, up to 29 s), a switch of the
    transmitter's pilots 0.9 s (was 6.6 s).
* v1.5 (2026-11-04), RX false locks. Additions only:
  * TX defaults `keyframe_frames` 5 -> 14 and `queue_max_ms` 400 -> 800
    (browsers' hardware H.264 / H.265 key frames; 7.4): the mux delay
    grows (1 MS/s 364 -> 692 ms, 333 kS/s 667 -> 1065 ms); the uplink asks
    again for a key frame while video skips to one;
  * `/api/radio` and `tx.status` `radio.tx2_atten_db`: a managed radio
    keeps the unused TX2 output at 89.75 dB attenuation (2);
  * slot configuration `watchdog` (`enabled`, `frames`, `min_s`; 2,
    section 4): a fixed-MODCOD slot restarts the RX core when the frame
    sync is locked without a decoded frame or a PLS decode of the loaded
    code for `max(12 frames, 0.5 s)` (RX core 1.3's false lock on nearly
    identical frames, e.g. a TS of null packets); event `false lock
    suspected: ...`;
  * MODCOD auto: a hint that ends with that signature is restarted in
    place (up to 4 times in a row) instead of going back to the
    interrupted hypothesis; while lost the found code is restarted in
    place once before its pilots flip;
  * `rx.status` `counters.watchdog` (both kinds of restarts); the
    `counters` described (`false_lock` is the carrier loop's 1/1476
    correction count, not this; 3.3). Measured (4): fixed qpsk9/10 pilots
    at 1 MS/s from null packets mean 2.29 -> 1.04 s, max 12.5 -> 3.9 s;
    MODCOD auto at 333 kS/s median 9-11 -> 2.6-3.7 s.
* v1.6 (2026-11-04), two DATV receive slots (RX core 2.0). Additions
  only:
  * rx1 runs with RX core 2.0 (`rx_slots[1].available`; a 1.x core: rx0
    only, as before): both slots on the AD9363's rx0, each with its own
    configuration, status, constellation, video / audio and UDP output
    (`[rx1]` in the config file, 5); their symbol rates together at most
    2.28 MS/s (`/api/info` `sym_rate.total_max`; `PUT
    /api/rx/{n}/config` `400`, start `409`; 2);
  * `/api/info` `rx_core` (`version`, `version_reg`, `slots`);
  * `rx.status` `llrq` (the core's DDR LLR queue: frames, depth,
    depth_max, the slot's dropped frames, AXI errors, the iteration cap
    `qhi` / `max_it_lo`) and `counters.stale` (3.3);
  * `--sim` emulates the two-slot core with a second signal
    (`hardware.sim2_*`) or a 1.x core (`hardware.sim_rx_core = "1.4"`).


* v1.7 (2026-11-06): spectrum display defaults. `[spectrum.display]` in the
  daemon TOML and `display` in `GET /api/spectrum`, admin `PUT /api/spectrum`
  and `spectrum.config` contain `auto` (default true), `min_db` (-110),
  `max_db` (-40), `wf_min_db` (-103), `wf_max_db` (-48). Levels are dBFS;
  each pair requires -200 <= min < max <= 40 and at least 1 dB range.
  Partial updates merge with existing settings, e.g.
  `{"display":{"auto":false,"min_db":-120,"max_db":-30}}`.
  Spectrum dynamic range is `max_db - min_db`; waterfall colour range is
  `wf_max_db - wf_min_db`. Changes broadcast to spectrum subscribers.
  These are rendering defaults for all three web spectrum widgets; binary
  spectrum values and quantisation remain unchanged. Each widget can use
  Server defaults, Automatic, or local Manual levels. Runtime PUTs follow
  the existing API persistence rules; put defaults in TOML for restarts.
  Web playback buffer is configurable from 40 to 3000 ms and applies to
  audio and silent video. Widget options include an independent grid-row
  height (0 follows the size preset), stored in the browser layout.

* v1.8 (2026-11-06): `spectrum.display` also supplies
  `occupancy_threshold_db` (default 3, finite 0..60) and
  `occupancy_hysteresis_db` (default 2, finite 0..30). Channel detection uses
  the mean of the centre 60% of each channel, relative to the frame's 20th
  percentile noise floor. A free channel becomes occupied above threshold;
  an occupied channel becomes free at or below threshold minus hysteresis.
  Hysteresis is per channel; 0 restores a single threshold. This affects
  display only, including channel-selector colours, not receiver scanning.
  All defaults, including spectrum/waterfall min/max, come from the daemon
  TOML and are broadcast in `spectrum.config`. Widget numeric defaults
  update with the server without being written into localStorage. User
  edits save a complete local range/detection group. Selecting Server
  defaults removes that group's local overrides and follows updates again.

* v1.9 (2026-11-18): TX key-frame buffer modes and the output power.
  * `[tx] keyframe_mode` (`"auto"` default, `"manual"`), `keyframe_ms`
    (manual budget, ms, default 500); `keyframe_frames` is now auto's
    start value before a measurement, default 0 = by codec (14 H.264 /
    H.265, 5 AV1; was the fixed budget, 14). Auto measures the encoder's
    key / other frame ratio from the uplink (last 4 GOPs, x 1.2, 3 .. 40
    frames); the budget is fixed per transmission (a new TS: going on air,
    after PTT, a restart), because it is part of every PTS (7.4).
  * The mux queue bound is at least 1.25 key-frame budgets (+ 2 frames):
    at the default budget it grows at 250 kS/s and below (table, 7.4).
  * Plan `mux.keyframe`; the slot's `plan` is the running transmission's
    on air, else the next one's (it follows the measurement);
    `tx.status.keyframe`.
  * `[tx.power_cal]` / `power_cal` (`dbm_0dbfs`, `points`, `note`);
    `tx.status.power`, `GET /api/tx/0` `power`, `tx.armed` `summary.power`
    (7.8): the core's digital level in dBFS, `rel_db`, and `dbm` only
    when calibrated.
  * The web client sends its video while armed (discarded, counted in
    `uplink.not_on_air`) so the first transmission starts measured.
* v1.10 (2026-11-18): MODCOD auto with the PLS decoder searches the headers
  (section 4): it alternates the pilots on two probes (the found MODCOD,
  else the first of `scan.order`) and takes the code from the decoder's
  hints, instead of sweeping all 22 MODCOD x pilots hypotheses underneath.
  The sweep remains for cores without the PLS decoder and as a fallback:
  one pass after `scan.sweep_after` (new, default 3, 0..100; 0: always the
  sweep, as in 1.8) header search passes without a usable header decode,
  or at once after a confirmed hint whose frames fail (a misread code).
  `rx.status` `scan` gained `mode` (`"headers"` | `"sweep"`; `count` is 2
  in the header search), `quiet_passes`, `sweep_after` (0 without the PLS
  decoder) and `last_decode` (the last confident data header decode while
  searching: `modcod`, `pilots`, `short`, `supported`, `confident`, `run`,
  `age_s`; null before the first). Hints that did not lock are counted
  per round (the header search passes and the sweep that ends them)
  instead of per sweep pass. New `info` events when the sweep starts.
* v1.11 (2026-11-18): narrowband transmit (section 8). Additions only:
  `/ws/nbtx` (admin; `nbtx.arm`, `nbtx.on_air`, `nbtx.release`,
  `nbtx.off`, `nbtx.heartbeat`, `nbtx.cw`, `nbtx.ft8`; binary kind 18,
  microphone audio, int16 mono 12 kHz), REST `GET /api/nbtx`, `GET` /
  `PUT /api/nbtx/config`, `GET /api/nbtx/status`, `POST /api/nbtx/off`;
  `nbtx.state` and `nbtx.config` to every `/ws` client; the `[nbtx]`
  config section and `hardware.sim_nbtx_loss_db`; `/api/info` `nbtx`.
  Narrowband and DATV transmit hold the DAC exclusively: arming one while
  the other holds it gives `busy` (also DATV's `tx.arm`).
* v1.12 (2026-11-18): the
  beacon lock (section 6.7). Additions only: `GET` / `PUT /api/beacon`,
  stream `beacon` (`beacon.status`), the `[beacon]` config section and
  `hardware.sim_lnb_offset_hz` / `sim_lnb_drift_hz_s` / `sim_lnb_walk_hz`;
  `beacon` (short status) in `GET /api/radio`, `GET /api/nb` /
  `nb.config` and `rx.status`; `rx.status` `offset_applied_hz` and
  `lnb_correction_hz`; channel table owner `{"kind": "background",
  "name": "beacon"}`. With the lock on, the frequencies the daemon
  reports for received signals are dial frequencies (actual IF minus the
  correction): spectrum / zoom frame centres, `channel_centre_hz`. The
  simulated band's CW beacons moved to the plan's 10489.500 / 10490.000
  MHz and send F1A (FSK, 400 Hz shift).
* v1.13 (2026-11-18): the background
  recorder (section 6.6). Additions only: the `[recorder]` config section
  and `hardware.sim_rade_*`; REST `GET` / `PUT /api/recorder`, `GET
  /api/recorder/overs`, `GET` / `DELETE /api/recorder/overs/<id>`, `GET
  /api/recorder/overs/<id>/files/<name>`, `POST
  /api/recorder/overs/<id>/decode` and `/redemod`; the WebSocket stream
  `recorder` (`recorder.status`, `recorder.over`, `recorder.deleted`).
  Recorder channels own narrowband channels as `rec:<id>` (channel table
  `owner`); `GET /api/stats` narrowband sessions gained `owner` (the
  background owner's name, null for a user's session) next to
  `background`.
  Narrowband transmit's default `level_db` is now -6 dBFS (was -1): the
  AD9363's TX two-tone IMD3 is about -66 dBc there against -50 dBc at
  -1 dBFS (8.7). A config or a saved web setting with its own value keeps it.

  Not a protocol change (the version stays 1.13): the `unavailable`
  refusals of `tx.arm` and `nbtx.arm` now say whether the config file
  disables transmit (`[tx] enabled = false`, `[nbtx] enabled = false`,
  sections 7 and 8.1) or the bitstream lacks the core; the Debian package
  `plutosatd` installs its config with both disabled.

* v1.14 (2026-11-18): 8PSK and short FECFRAMEs (RX core 2.1, VERSION
  0x0002_0100; TX core 1.2, VERSION 0x0001_0002). Additions only:
  * MODCODs `8psk3/5`, `8psk2/3`, `8psk3/4`, `8psk5/6`, `8psk8/9`,
    `8psk9/10`; `short` (bool, default false; no 9/10) next to `modcod` in
    the slot configuration (`PUT /api/rx/{n}/config`, `[rxN]`), the TX
    configuration (`PUT /api/tx/0/config`, `[tx]`), the plan (`short`, the
    query of `/api/tx/plan`), `rx.status` (`short`, `scan.short`),
    `tx.status`, `tx.armed` `summary`. On an older core a fixed 8PSK /
    short code is refused (`400`; a config-file one fails the start).
  * `/api/info`: `modcods` is what the receiver core decodes (17 MODCODs on
    2.1, the 11 QPSK ones before), `short_frames`, `tx_core` (`version`,
    `version_reg`, `modcods`, `short_frames`).
  * MODCOD auto: hints may be 8PSK and short codes on a 2.1 core (no
    longer `unsupported`); `scan.order` may list them (swept on 2.1 only;
    the default order and the QPSK search are unchanged, section 4).
    `pls.*.supported` follows the core; `pls.seen_short` (the short-frame
    MODCODs decoded since the restart; `seen` stays the core's
    normal-frame mask).
  * The transmit plan, frame time, mux queue and capacity follow the code
    (8PSK: 1.5 x the bits per symbol; short frames: Kbch of Table 5b).
  * `--sim`: `hardware.sim_rx_core = "2.1"` (new default) and
    `hardware.sim_tx_core` (`"1.2"`, `"1.1"`); `sim_modcod` takes
    `" short"` after the MODCOD.

* v1.15 (2026-11-18): nbiq 2.1 (VERSION 0x0002_0100, INFO.CHANNELS 8).
  * Narrowband receive has seven user channels, nbiq 0..3 and 5..7 (the
    overview stays on 4): `GET /api/nb` `channels` 7, `channel_table` lists
    channels 0..7, `nb.session` / `nb.sessions` `channel` and the binary
    kinds 5 / 6 `source` may be 5..7, a user's zoom (kind 4) has spectrum
    source id 21..23 for them. Sessions and background owners (FT8
    decoder, recorder channels, beacon lock) share the seven; the eighth
    gets `no_free_channel`.
  * `nb.user_channels` takes 1..7 (default 7; was 1..4, default 4). A
    config file that sets 4 keeps four.
  * Every channel gets the same FIR length, the core's `allocate()` over the
    whole plan (12 MS/s: 190 taps, load 0.899; before: 254 taps for the
    users, 182 for the overview at a load of 0.80); `stats.fir_taps`;
    `stats.core_drops` has one entry per core channel.
  * An nbiq 2.0 core (five channels) keeps working with four user channels
    (`channels` 4 once the core is opened; 224 taps); its overview ring is
    now 1 MB at 0x3ED00000, aligned for the 2.0 address rule (the 2 MB
    ring there was not, so its upper half overwrote the lower one; the
    overview's ring is not read by the daemon, its spectrum comes from the
    FFT tap). An older plutosatd does not open an nbiq 2.1 core
    (`nb.open` fails with code `busy`, `GET /api/nb` `error`: "nbiq:
    version 2.x with 8 channels ..."): update plutosatd with the
    bitstream.
  * `--sim`: `hardware.sim_nbiq_core` (`"2.1"` default, `"2.0"`).
  * Not a protocol change: the DATV status card's counter
    `false_lock` is labelled "corrections" (with RX core 2.1.1 and later
    and pilots off it counts the lock detector's search steps), and
    plutosatd sets the AD9363 TX1 attenuation to the idle value at start
    (section 2, `GET /api/radio`).
