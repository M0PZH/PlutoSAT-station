//! The AD9363 transmitter (DAC channel 0, TX LO, attenuation) belongs to one
//! transmit path at a time: the DATV slot (`tx0`, DVB-S2 core) or
//! narrowband transmit (`nbtx`, iqtx core). Each takes the [`DacOwner`]
//! while it holds its core (from arming until off); the other one's arm
//! fails with `busy` until then. The PL's TX source mux follows the owner
//! (the iqtx driver selects its own output while running and gives the DAC
//! back to the DVB-S2 core when it stops).

use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct DacOwner {
    cur: Mutex<Option<&'static str>>,
}

/// Holding the DAC; dropping it releases it.
pub struct DacGuard {
    owner: Arc<DacOwner>,
    who: &'static str,
}

impl std::fmt::Debug for DacGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DacGuard({})", self.who)
    }
}

/// Human-readable name of an owner.
pub fn describe(who: &str) -> &'static str {
    match who {
        "tx0" => "DATV transmit (tx0)",
        "nbtx" => "narrowband transmit (nbtx)",
        _ => "another transmit path",
    }
}

impl DacOwner {
    pub fn new() -> Arc<DacOwner> {
        Arc::new(DacOwner::default())
    }

    /// Take the DAC for `who`, or say who holds it.
    pub fn acquire(self: &Arc<Self>, who: &'static str) -> Result<DacGuard, String> {
        let mut c = self.cur.lock().unwrap();
        match *c {
            Some(o) if o != who => Err(format!("the transmitter is in use by {}: switch that off first", describe(o))),
            Some(_) => Err(format!("{} already holds the transmitter", describe(who))),
            None => {
                *c = Some(who);
                Ok(DacGuard { owner: self.clone(), who })
            }
        }
    }

    /// The current owner.
    pub fn owner(&self) -> Option<&'static str> {
        *self.cur.lock().unwrap()
    }
}

impl Drop for DacGuard {
    fn drop(&mut self) {
        let mut c = self.owner.cur.lock().unwrap();
        if *c == Some(self.who) {
            *c = None;
        }
    }
}

/// The DATV slot's core factory, wrapped so that opening the core takes
/// the DAC (and closing it gives it back). The DATV slot code is unchanged:
/// a failed take is the factory's error, which its arm reports as `busy`.
pub fn guard_tx_factory(f: crate::tx::slot::TxFactory, owner: Arc<DacOwner>) -> crate::tx::slot::TxFactory {
    use crate::tx::driver::{TxHw, TxRegs};
    use plutosat_dsp::dvbs2::tx::TxSetup;
    struct Guarded {
        hw: Box<dyn TxHw>,
        _g: DacGuard,
    }
    impl TxHw for Guarded {
        fn start(&mut self, s: &TxSetup, fs: f64, carrier_only: bool) -> Result<(), String> {
            self.hw.start(s, fs, carrier_only)
        }
        fn send(&mut self, pkt: &[u8]) -> Result<bool, String> {
            self.hw.send(pkt)
        }
        fn set_nco(&mut self, finc: u32, ctrl: u32) {
            self.hw.set_nco(finc, ctrl)
        }
        fn status(&self) -> TxRegs {
            self.hw.status()
        }
        fn stop(&mut self) {
            self.hw.stop()
        }
    }
    Arc::new(move || {
        let g = owner.acquire("tx0")?;
        let hw = f()?;
        Ok(Box::new(Guarded { hw, _g: g }) as Box<dyn TxHw>)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_owner_at_a_time() {
        let o = DacOwner::new();
        let g = o.acquire("tx0").unwrap();
        assert_eq!(o.owner(), Some("tx0"));
        let e = o.acquire("nbtx").unwrap_err();
        assert!(e.contains("DATV transmit"), "{e}");
        assert!(o.acquire("tx0").is_err());
        drop(g);
        assert_eq!(o.owner(), None);
        let _n = o.acquire("nbtx").unwrap();
        assert!(o.acquire("tx0").unwrap_err().contains("narrowband"));
    }
}
