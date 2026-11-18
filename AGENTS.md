# AGENTS.md: PlutoSAT station

This repo is the `station` submodule of PlutoSAT
(`git@github.com:M0PZH/PlutoSAT.git`). The handover notes cover the board,
the PL cores, the build host and the working rules, and they live in the
superproject's `AGENTS.md`: read that first.

Station specifics:

- **Rust workspace `rust/`:**
  - `plutosat-regs` (generated from the superproject's `regs/*.toml`);
  - `plutosat-hw` (UIO/DMA);
  - `plutosat-dsp` (Rust ports of the C tools, golden-tested against them);
  - `plutosat-cli` (`plutosat`);
  - `plutosatd` (daemon);
  - `plutosat-ft8`;
  - `plutosat-rade` (RADE V1: wasm for the browser, native for plutosatd's recorder, `docs/rade.md`).
- **Building:** set `PLUTOSAT_REGS` and `PLUTOSAT_FW` to the superproject (or a worktree of it), plus `PLUTOSAT_PYTHON` to its `dvbs2/.venv/bin/python`. Test with `PLUTOSAT_GOLDEN_REQUIRED=1 cargo test --workspace --release`. plutosatd's `rade` feature (the recorder's RADE mode, default) compiles rade_c + opus with clang: run `crates/plutosat-rade/fetch-sources.sh` once (pinned, checksummed, into the gitignored `third_party/`). Without the sources or clang it builds without RADE (a cargo warning, the RADE mode reports itself unavailable, its tests skip); `PLUTOSAT_RADE_REQUIRED=1` makes that an error (use it with `PLUTOSAT_GOLDEN_REQUIRED=1`).
- **Web `web/`:**
  - built on HamUI (`github:M0PZH/HamUI#<commit>`): fix HamUI bugs upstream and repin; don't patch around them;
  - `npm ci && npm test && npm run build`;
  - the e2e drivers in `web/test/e2e/` run against `plutosatd --sim`, which emulates RX core 2.1 (8PSK, short frames), 2.0 or 1.4 (`sim_rx_core`) with two signals, TX core 1.2 or 1.1 (`sim_tx_core`), and nbiq 2.1 (eight channels) or 2.0 (five; `sim_nbiq_core`).
- **iOS:** `ios/` is a native iOS client (Xcode project, TestFlight export) added by another contributor; it talks to the same API.
- **The API (`docs/api.md`) is the contract.** Bump the protocol minor version and add a changelog entry for every wire or config change. Keep its measured tables marked with the core version they were taken on.
- **Deployment to the fishball board:** `boards/fishball/debian/deploy.sh --station` in the superproject (systemd service `plutosatd`, `/etc/plutosat/plutosatd.toml`).
