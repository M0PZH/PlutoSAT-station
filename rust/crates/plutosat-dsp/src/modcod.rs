//! DVB-S2 MODCOD tables (QPSK, normal FECFRAMEs, the only mode the PL cores
//! implement).
//!
//! The *rate index* `0..=10` used throughout (and by the C tools) is QPSK
//! 1/4 .. 9/10; the DVB-S2 MODCOD number is `rate index + 1`.
//! Values from EN 302 307-1 Table 5a, identical to `dvbs2/model/tables.json`
//! and `dvbs2/sw/bbframe.c`.

use std::fmt;
use std::str::FromStr;

/// LDPC codeword length of a normal FECFRAME.
pub const NLDPC: u32 = 64800;
/// PLHEADER length in symbols.
pub const PLHEADER_SYMBOLS: u32 = 90;
/// Pilot block length in symbols (one block every 16 slots).
pub const PILOT_BLOCK_SYMBOLS: u32 = 36;
/// Dummy PLFRAME length in symbols (header + 36 slots).
pub const DUMMY_PLFRAME_SYMBOLS: u32 = 90 + 36 * 90;

/// One QPSK code rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Rate index 0..=10 (MODCOD - 1).
    pub index: u8,
    /// "1/4" .. "9/10".
    pub rate: &'static str,
    /// BBFRAME length in bits (BCH information bits).
    pub kbch: u32,
    /// LDPC information bits (= BCH codeword length Nbch).
    pub kldpc: u32,
    /// BCH error-correcting capability t.
    pub bch_t: u32,
    /// LDPC parity table constant q.
    pub q: u32,
}

/// The eleven QPSK normal-frame rates in MODCOD order.
pub const RATES: [Rate; 11] = [
    Rate { index: 0, rate: "1/4", kbch: 16008, kldpc: 16200, bch_t: 12, q: 135 },
    Rate { index: 1, rate: "1/3", kbch: 21408, kldpc: 21600, bch_t: 12, q: 120 },
    Rate { index: 2, rate: "2/5", kbch: 25728, kldpc: 25920, bch_t: 12, q: 108 },
    Rate { index: 3, rate: "1/2", kbch: 32208, kldpc: 32400, bch_t: 12, q: 90 },
    Rate { index: 4, rate: "3/5", kbch: 38688, kldpc: 38880, bch_t: 12, q: 72 },
    Rate { index: 5, rate: "2/3", kbch: 43040, kldpc: 43200, bch_t: 10, q: 60 },
    Rate { index: 6, rate: "3/4", kbch: 48408, kldpc: 48600, bch_t: 12, q: 45 },
    Rate { index: 7, rate: "4/5", kbch: 51648, kldpc: 51840, bch_t: 12, q: 36 },
    Rate { index: 8, rate: "5/6", kbch: 53840, kldpc: 54000, bch_t: 10, q: 30 },
    Rate { index: 9, rate: "8/9", kbch: 57472, kldpc: 57600, bch_t: 8, q: 20 },
    Rate { index: 10, rate: "9/10", kbch: 58192, kldpc: 58320, bch_t: 8, q: 18 },
];

/// A QPSK MODCOD (rate index 0..=10). Parses and prints as the C tools'
/// names, `qpsk1/4` .. `qpsk9/10`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Modcod(u8);

impl Modcod {
    /// The C tools' default, QPSK 1/2.
    pub const DEFAULT: Modcod = Modcod(3);

    /// From a rate index 0..=10.
    pub fn from_index(index: usize) -> Option<Modcod> {
        (index < RATES.len()).then_some(Modcod(index as u8))
    }

    /// From the DVB-S2 MODCOD number 1..=11.
    pub fn from_modcod(modcod: u32) -> Option<Modcod> {
        (1..=11).contains(&modcod).then(|| Modcod(modcod as u8 - 1))
    }

    /// Rate index 0..=10 (what the TX DMA frame header carries).
    pub fn index(self) -> usize {
        self.0 as usize
    }

    /// DVB-S2 MODCOD number 1..=11 (what the RX MODCOD register takes).
    pub fn modcod(self) -> u32 {
        self.0 as u32 + 1
    }

    pub fn rate(self) -> &'static Rate {
        &RATES[self.0 as usize]
    }

    /// BBFRAME length in bits.
    pub fn kbch(self) -> u32 {
        self.rate().kbch
    }

    /// BBFRAME length in bytes (`dvbs2_kbch_bytes()`).
    pub fn kbch_bytes(self) -> usize {
        (self.rate().kbch / 8) as usize
    }

    /// BBFRAME data field capacity in bytes (Kbch/8 - 10).
    pub fn data_field_bytes(self) -> usize {
        self.kbch_bytes() - crate::bbframe::BBHEADER_BYTES
    }

    /// LDPC information bits.
    pub fn kldpc(self) -> u32 {
        self.rate().kldpc
    }

    /// Name as the C tools spell it, e.g. `qpsk1/2`.
    pub fn name(self) -> &'static str {
        NAMES[self.0 as usize]
    }

    /// All eleven MODCODs.
    pub fn all() -> impl Iterator<Item = Modcod> {
        (0..11u8).map(Modcod)
    }
}

const NAMES: [&str; 11] = [
    "qpsk1/4", "qpsk1/3", "qpsk2/5", "qpsk1/2", "qpsk3/5", "qpsk2/3", "qpsk3/4", "qpsk4/5",
    "qpsk5/6", "qpsk8/9", "qpsk9/10",
];

impl fmt::Display for Modcod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Error for an unknown MODCOD name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownModcod(pub String);

impl fmt::Display for UnknownModcod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown MODCOD '{}' (qpsk1/4 .. qpsk9/10)", self.0)
    }
}

impl std::error::Error for UnknownModcod {}

impl FromStr for Modcod {
    type Err = UnknownModcod;

    /// Exactly the C tools' names (`qpsk1/2`); also accepts a bare rate
    /// (`1/2`), any letter case.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let l = s.trim().to_ascii_lowercase();
        let bare = l.strip_prefix("qpsk").unwrap_or(&l);
        RATES
            .iter()
            .position(|r| r.rate == bare)
            .map(|i| Modcod(i as u8))
            .ok_or_else(|| UnknownModcod(s.to_string()))
    }
}

/// Data PLFRAME length in symbols (QPSK normal frame): 90 + 32400 + pilots.
pub fn plframe_symbols(pilots: bool) -> u32 {
    PLHEADER_SYMBOLS + NLDPC / 2 + if pilots { 22 * PILOT_BLOCK_SYMBOLS } else { 0 }
}

/// Useful TS bit rate (bit/s) at a symbol rate: Kbch - 80 BBHEADER bits per
/// PLFRAME. Upper bound for the TS rate the transmitter can carry.
pub fn ts_bitrate(modcod: Modcod, pilots: bool, sym_rate: f64) -> f64 {
    sym_rate * (modcod.kbch() - 80) as f64 / plframe_symbols(pilots) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_names() {
        for m in Modcod::all() {
            assert_eq!(m.name().parse::<Modcod>().unwrap(), m);
            assert_eq!(m.rate().index as usize, m.index());
        }
        assert_eq!("QPSK3/4".parse::<Modcod>().unwrap().index(), 6);
        assert_eq!("9/10".parse::<Modcod>().unwrap().modcod(), 11);
        assert!("qpsk7/8".parse::<Modcod>().is_err());
        assert_eq!(Modcod::DEFAULT.name(), "qpsk1/2");
        assert_eq!(Modcod::from_modcod(4), Some(Modcod::DEFAULT));
    }

    #[test]
    fn frame_sizes() {
        assert_eq!(plframe_symbols(false), 32490);
        assert_eq!(plframe_symbols(true), 33282);
        assert_eq!(Modcod::DEFAULT.kbch_bytes(), 4026);
        for r in RATES {
            assert_eq!(r.kbch % 8, 0);
            assert_eq!((NLDPC - r.kldpc) % 360, 0);
            assert_eq!(r.q, (NLDPC - r.kldpc) / 360);
            assert_eq!(r.kldpc - r.kbch, 16 * r.bch_t);
        }
    }
}
