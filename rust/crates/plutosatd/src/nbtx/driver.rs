//! What narrowband transmit needs from the PL IQ transmitter (`iqtx`):
//! a DDR ring of 16-bit I/Q at a low rate (48 kS/s), read by the core over
//! S_AXI_HP0, interpolated to the DAC rate, shifted by an NCO, scaled by a
//! gain and switched onto DAC channel 0 instead of the DVB-S2 core while it
//! runs (the TX source mux). The core ramps its output up at the start and
//! down at the stop (raised cosine), so starting and stopping does not
//! click. The board driver lives in [`super::hw`]; [`super::fake`] is the
//! simulated core.

/// Set-up of a transmission.
#[derive(Debug, Clone, PartialEq)]
pub struct IqTxSetup {
    /// DAC rate, S/s (12 MS/s).
    pub fs: f64,
    /// NCO frequency: baseband 0 Hz goes out at TX LO + this, Hz.
    pub nco_hz: f64,
    /// Digital gain (1.0: a full-scale input sample is a full-scale DAC
    /// sample).
    pub gain: f64,
}

/// The core's counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct IqTxStatus {
    pub version: u32,
    pub running: bool,
    /// Samples written to the ring since the start.
    pub written: u64,
    /// Samples the core has read since the start.
    pub read: u64,
    /// Times the core found the ring empty while running (it sends zeros).
    pub underruns: u64,
}

pub trait IqTxHw: Send {
    /// The input sample rate the core runs at (I/Q pairs per second).
    fn rate(&self) -> f64;
    /// Ring capacity, I/Q pairs.
    fn capacity(&self) -> usize;
    /// Start the core with an empty ring (it ramps up when the first
    /// samples arrive) and switch the DAC to it.
    fn start(&mut self, s: &IqTxSetup) -> Result<(), String>;
    /// Queue interleaved I, Q samples (a multiple of 16 pairs); returns
    /// the pairs taken (fewer when the ring is full).
    fn write(&mut self, iq: &[i16]) -> Result<usize, String>;
    /// Pairs written and not yet read by the core.
    fn queued(&self) -> usize;
    /// A new NCO frequency (phase-continuous).
    fn set_nco(&mut self, nco_hz: f64);
    fn set_gain(&mut self, gain: f64);
    fn status(&self) -> IqTxStatus;
    /// Ramp down, stop, drop what the ring holds and give the DAC back to
    /// the DVB-S2 core.
    fn stop(&mut self);
}

/// Opens the iqtx core (board: UIO; tests / sim: the fake core).
pub type IqTxFactory = std::sync::Arc<dyn Fn() -> Result<Box<dyn IqTxHw>, String> + Send + Sync>;
