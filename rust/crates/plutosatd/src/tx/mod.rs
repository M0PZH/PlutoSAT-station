//! DATV transmit (api.md section 7): the PL DVB-S2 TX core driver, the
//! simulated core, the transmission plan (capacity, overhead, target bit
//! rates), the browser's media uplink and the slot thread (state machine,
//! muxer -> BBFRAMEs -> DMA pacing).

pub mod driver;
pub mod fake;
pub mod plan;
pub mod power;
pub mod slot;
pub mod uplink;
