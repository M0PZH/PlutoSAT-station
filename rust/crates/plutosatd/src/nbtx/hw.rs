//! The board driver of the PL IQ transmitter (`iqtx`, register map
//! `regs/iqtx.toml`, UIO device `iqtx`).
//!
//! The core is being written in parallel (superproject worktree `iqtx`,
//! `iqtx/README.md`); until its register map is in `regs/` this build
//! has no board driver and narrowband transmit is available in `--sim`
//! only. What the driver will do (from the core's model, `iqtx/model/iqtx.py`):
//!
//! * ring: base / mask (power of two, 64-byte aligned) in the reserved DDR,
//!   samples `{Q, I}` int16 as one little-endian 32-bit word (I in the low
//!   half); the driver advances WPTR (bytes) in whole 64-byte blocks (16
//!   pairs), the core's RPTR counts what it fetched;
//! * RATE = 50 (12 MS/s / (5 x 50) = 48 kS/s), GAIN 0x4000 (1.0), FINC
//!   (NCO step = nco_hz / 12 MS/s x 2^32), the ramp length;
//! * start: drop, then run (the core ramps up); stop: ramp down, wait for
//!   the flush, run off, the TX source mux back to the DVB-S2 core.

use super::driver::IqTxFactory;

/// The board's iqtx core, if this build and the bitstream have one.
pub fn board_factory() -> Option<IqTxFactory> {
    let root = plutosat_hw::SysRoot::default();
    if plutosat_hw::Uio::find(&root, "iqtx").is_some() {
        tracing::warn!("iqtx UIO device found, but this plutosatd has no iqtx driver yet: narrowband transmit not available");
    } else {
        tracing::info!("no iqtx UIO device: narrowband transmit not available");
    }
    None
}
