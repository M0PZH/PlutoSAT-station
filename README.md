# PlutoSAT station

Software for the PlutoSAT ground station (QO-100 DATV + narrowband on a
Zynq-7020 / AD9363 board): a Rust back end and a HamUI web front end.

```
rust/   Cargo workspace
          plutosat-regs   register maps generated from ../regs/*.toml (PlutoSAT)
          plutosat-hw     UIO / DMA / IIO access to the PL cores
          plutosat-dsp    filter design, BBFRAME / TS, narrowband demodulation
          plutosatd       daemon: sessions, REST + WebSocket, TS routing
          plutosat-cli    command-line tools (work without the daemon)
web/    front end (Vite + HamUI + HamUI-Dashboard)
```

This repository is a submodule of [M0PZH/PlutoSAT](https://github.com/M0PZH/PlutoSAT)
at `station/`; the register descriptions live there in `regs/`.

## Native iOS client

The native iPhone/iPad app is in [`ios/`](ios/README.md). Open `ios/PlutoSAT.xcodeproj` to build. It includes DATV receive, narrowband and on-device FT8/FT4 decoding, transmit controls, station administration, and a **Video call** tab for simultaneous phone-camera TX and RX playback.
