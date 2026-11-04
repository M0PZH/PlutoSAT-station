//! DATV receive: the PL DVB-S2 RX core driver, the simulated core, the
//! MODCOD scan, the false-lock watchdog, the TS path and the slot thread.

pub mod driver;
pub mod fake;
pub mod scan;
pub mod slot;
pub mod tspath;
pub mod watchdog;
