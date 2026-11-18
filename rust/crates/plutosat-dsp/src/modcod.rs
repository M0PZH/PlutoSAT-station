//! DVB-S2 MODCOD tables: QPSK (MODCOD 1..11) and 8PSK (12..17), normal
//! (64800-bit) and short (16200-bit) FECFRAMEs, the modes the PL cores
//! implement (8PSK and short frames: TX from 1.2, RX from 2.1).
//!
//! The *rate index* `0..=10` used by the cores and the C tools is the code
//! rate 1/4 .. 9/10 (QPSK: MODCOD - 1; 8PSK 3/5 .. 9/10: 4, 5, 6, 8, 9,
//! 10). Short frames have no 9/10 code. A [`Modcod`] is a MODCOD number and
//! the frame size, i.e. one code of the cores.
//! Values from EN 302 307-1 Tables 5a / 5b, identical to
//! `dvbs2/model/tables.json` and `dvbs2/sw/bbframe.c`.

use std::fmt;
use std::str::FromStr;

/// LDPC codeword length of a normal FECFRAME.
pub const NLDPC: u32 = 64800;
/// LDPC codeword length of a short FECFRAME.
pub const NLDPC_SHORT: u32 = 16200;
/// PLHEADER length in symbols.
pub const PLHEADER_SYMBOLS: u32 = 90;
/// Pilot block length in symbols (one block every 16 slots).
pub const PILOT_BLOCK_SYMBOLS: u32 = 36;
/// Dummy PLFRAME length in symbols (header + 36 slots).
pub const DUMMY_PLFRAME_SYMBOLS: u32 = 90 + 36 * 90;
/// The largest MODCOD the cores implement (8PSK 9/10).
pub const MODCOD_MAX: u32 = 17;

/// One code rate of one frame size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Rate index 0..=10 (normal), 0..=9 (short).
    pub index: u8,
    /// "1/4" .. "9/10" (the nominal rate; short codes differ, e.g. 1/4 is 1/5).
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

/// The eleven normal-frame code rates (Table 5a).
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

/// The ten short-frame code rates (Table 5b: BCH over GF(2^14), t = 12;
/// no 9/10).
pub const RATES_SHORT: [Rate; 10] = [
    Rate { index: 0, rate: "1/4", kbch: 3072, kldpc: 3240, bch_t: 12, q: 36 },
    Rate { index: 1, rate: "1/3", kbch: 5232, kldpc: 5400, bch_t: 12, q: 30 },
    Rate { index: 2, rate: "2/5", kbch: 6312, kldpc: 6480, bch_t: 12, q: 27 },
    Rate { index: 3, rate: "1/2", kbch: 7032, kldpc: 7200, bch_t: 12, q: 25 },
    Rate { index: 4, rate: "3/5", kbch: 9552, kldpc: 9720, bch_t: 12, q: 18 },
    Rate { index: 5, rate: "2/3", kbch: 10632, kldpc: 10800, bch_t: 12, q: 15 },
    Rate { index: 6, rate: "3/4", kbch: 11712, kldpc: 11880, bch_t: 12, q: 12 },
    Rate { index: 7, rate: "4/5", kbch: 12432, kldpc: 12600, bch_t: 12, q: 10 },
    Rate { index: 8, rate: "5/6", kbch: 13152, kldpc: 13320, bch_t: 12, q: 8 },
    Rate { index: 9, rate: "8/9", kbch: 14232, kldpc: 14400, bch_t: 12, q: 5 },
];

/// Rate index of the 8PSK MODCODs 12..17 (3/5, 2/3, 3/4, 5/6, 8/9, 9/10).
const PSK8_RATE: [u8; 6] = [4, 5, 6, 8, 9, 10];

/// Names of MODCOD 1..17 as the C tools spell them (`dvbs2_modcod_name`).
const NAMES: [&str; 17] = [
    "qpsk1/4", "qpsk1/3", "qpsk2/5", "qpsk1/2", "qpsk3/5", "qpsk2/3", "qpsk3/4", "qpsk4/5", "qpsk5/6", "qpsk8/9",
    "qpsk9/10", "8psk3/5", "8psk2/3", "8psk3/4", "8psk5/6", "8psk8/9", "8psk9/10",
];

/// One code of the cores: a MODCOD (QPSK 1..11, 8PSK 12..17) and the frame
/// size. Parses and prints as the C tools' names, `qpsk1/4` .. `qpsk9/10`,
/// `8psk3/5` .. `8psk9/10`, with ` short` after the name for a short
/// FECFRAME ([`Modcod::name`] alone has no frame size).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Modcod {
    /// MODCOD 1..=17.
    mc: u8,
    short: bool,
}

impl Modcod {
    /// The C tools' default, QPSK 1/2 (normal frames).
    pub const DEFAULT: Modcod = Modcod { mc: 4, short: false };

    /// QPSK, normal frames, from a rate index 0..=10.
    pub fn from_index(index: usize) -> Option<Modcod> {
        (index < RATES.len()).then_some(Modcod { mc: index as u8 + 1, short: false })
    }

    /// From the DVB-S2 MODCOD number 1..=17, normal frames.
    pub fn from_modcod(modcod: u32) -> Option<Modcod> {
        Modcod::from_code(modcod, false)
    }

    /// From the MODCOD number 1..=17 and the frame size, if the code exists
    /// (short frames: no 9/10; `dvbs2_modcod_valid`).
    pub fn from_code(modcod: u32, short: bool) -> Option<Modcod> {
        (1..=MODCOD_MAX).contains(&modcod).then_some(Modcod { mc: modcod as u8, short }).filter(|m| m.valid())
    }

    /// From the TX frame header's fields: rate index, 8PSK, short frame
    /// (None: a code that does not exist, e.g. 8PSK 1/2 or short 9/10).
    pub fn from_rate_index(rate_index: usize, psk8: bool, short: bool) -> Option<Modcod> {
        let mc = if psk8 { 12 + PSK8_RATE.iter().position(|&r| r as usize == rate_index)? as u32 } else { rate_index as u32 + 1 };
        (rate_index <= 10).then_some(()).and_then(|_| Modcod::from_code(mc, short))
    }

    fn valid(self) -> bool {
        !(self.short && self.rate_index() == 10)
    }

    /// The same MODCOD with this frame size (None: it has no short code).
    pub fn with_short(self, short: bool) -> Option<Modcod> {
        Modcod::from_code(self.mc as u32, short)
    }

    /// Code rate index 0..=10 (what the TX DMA frame header carries).
    pub fn rate_index(self) -> usize {
        if self.mc <= 11 {
            self.mc as usize - 1
        } else {
            PSK8_RATE[self.mc as usize - 12] as usize
        }
    }

    /// DVB-S2 MODCOD number 1..=17 (what the RX MODCOD register takes).
    pub fn modcod(self) -> u32 {
        self.mc as u32
    }

    /// Short FECFRAME (16200 bits).
    pub fn short(self) -> bool {
        self.short
    }

    /// 8PSK (MODCOD 12..17).
    pub fn psk8(self) -> bool {
        self.mc >= 12
    }

    /// QPSK, normal frames: what every core version implements (8PSK and
    /// short frames need TX 1.2 / RX 2.1).
    pub fn basic(self) -> bool {
        !self.psk8() && !self.short
    }

    /// Bits per symbol: 2 (QPSK) or 3 (8PSK).
    pub fn bits_per_symbol(self) -> u32 {
        if self.psk8() {
            3
        } else {
            2
        }
    }

    pub fn rate(self) -> &'static Rate {
        if self.short {
            &RATES_SHORT[self.rate_index()]
        } else {
            &RATES[self.rate_index()]
        }
    }

    /// BBFRAME length in bits.
    pub fn kbch(self) -> u32 {
        self.rate().kbch
    }

    /// BBFRAME length in bytes (`dvbs2_kbch_bytes_x()`).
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

    /// LDPC codeword length (64800 or 16200).
    pub fn nldpc(self) -> u32 {
        if self.short {
            NLDPC_SHORT
        } else {
            NLDPC
        }
    }

    /// 90-symbol slots of the FECFRAME: 360 / 240 (normal), 90 / 60 (short).
    pub fn slots(self) -> u32 {
        self.nldpc() / self.bits_per_symbol() / 90
    }

    /// Data PLFRAME length in symbols (header, slots, a pilot block after
    /// every 16 slots but the last; `dvbs2_plframe_symbols()`): QPSK
    /// 32490 / 33282, 8PSK 21690 / 22194, QPSK short 8190 / 8370, 8PSK
    /// short 5490 / 5598 (pilots off / on).
    pub fn plframe_symbols(self, pilots: bool) -> u32 {
        let s = self.slots();
        PLHEADER_SYMBOLS + 90 * s + if pilots { PILOT_BLOCK_SYMBOLS * ((s - 1) / 16) } else { 0 }
    }

    /// MODCOD name as the C tools spell it, e.g. `qpsk1/2`, `8psk2/3`
    /// (without the frame size).
    pub fn name(self) -> &'static str {
        NAMES[self.mc as usize - 1]
    }

    /// The seventeen MODCODs, normal frames.
    pub fn all() -> impl Iterator<Item = Modcod> {
        (1..=MODCOD_MAX as u8).map(|mc| Modcod { mc, short: false })
    }

    /// Every code: the seventeen normal-frame ones, then the fifteen short
    /// ones (no 9/10).
    pub fn all_codes() -> impl Iterator<Item = Modcod> {
        Modcod::all().chain(Modcod::all().filter_map(|m| m.with_short(true)))
    }
}

impl fmt::Display for Modcod {
    /// The name, ` short` after it for a short FECFRAME.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())?;
        if self.short {
            f.write_str(" short")?;
        }
        Ok(())
    }
}

/// Error for an unknown MODCOD name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownModcod(pub String);

impl fmt::Display for UnknownModcod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown MODCOD '{}' (qpsk1/4 .. qpsk9/10, 8psk3/5 .. 8psk9/10)", self.0)
    }
}

impl std::error::Error for UnknownModcod {}

impl FromStr for Modcod {
    type Err = UnknownModcod;

    /// Exactly the C tools' names (`qpsk1/2`, `8psk2/3`); also accepts a
    /// bare rate (`1/2`: QPSK), any letter case, and ` short` after the
    /// name for a short FECFRAME (as [`Modcod`] prints it; short 9/10 does
    /// not exist).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let l = s.trim().to_ascii_lowercase();
        let (name, short) = match l.strip_suffix("short") {
            Some(n) if n.ends_with(char::is_whitespace) => (n.trim_end(), true),
            _ => (l.as_str(), false),
        };
        let name = if name.contains("psk") { name.to_string() } else { format!("qpsk{name}") };
        NAMES
            .iter()
            .position(|n| *n == name)
            .and_then(|i| Modcod::from_code(i as u32 + 1, short))
            .ok_or_else(|| UnknownModcod(s.to_string()))
    }
}

/// Useful TS bit rate (bit/s) at a symbol rate: Kbch - 80 BBHEADER bits per
/// PLFRAME. Upper bound for the TS rate the transmitter can carry.
pub fn ts_bitrate(modcod: Modcod, pilots: bool, sym_rate: f64) -> f64 {
    sym_rate * (modcod.kbch() - 80) as f64 / modcod.plframe_symbols(pilots) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_names() {
        for m in Modcod::all_codes() {
            assert_eq!(m.to_string().parse::<Modcod>().unwrap(), m);
            assert_eq!(m.name().parse::<Modcod>().unwrap(), m.with_short(false).unwrap());
            assert_eq!(m.rate().index as usize, m.rate_index());
            assert_eq!(Modcod::from_code(m.modcod(), m.short()), Some(m));
        }
        assert_eq!(Modcod::all().count(), 17);
        assert_eq!(Modcod::all_codes().count(), 32);
        assert_eq!("QPSK3/4".parse::<Modcod>().unwrap().rate_index(), 6);
        assert_eq!("9/10".parse::<Modcod>().unwrap().modcod(), 11);
        assert!("qpsk7/8".parse::<Modcod>().is_err());
        assert!("qpsk9/10 short".parse::<Modcod>().is_err());
        assert!("8psk9/10 short".parse::<Modcod>().is_err());
        assert!("8psk1/2".parse::<Modcod>().is_err());
        assert!("qpsk1/2short".parse::<Modcod>().is_err());
        let m = "8PSK2/3  Short".parse::<Modcod>().unwrap();
        assert_eq!((m.modcod(), m.short(), m.psk8(), m.rate_index(), m.to_string()), (13, true, true, 5, "8psk2/3 short".into()));
        assert_eq!(Modcod::DEFAULT.name(), "qpsk1/2");
        assert_eq!(Modcod::from_modcod(4), Some(Modcod::DEFAULT));
        assert_eq!(Modcod::from_modcod(18), None);
        assert_eq!(Modcod::from_code(11, true), None);
        let r: Vec<usize> = (12..=17).map(|mc| Modcod::from_modcod(mc).unwrap().rate_index()).collect();
        assert_eq!(r, [4, 5, 6, 8, 9, 10]);
        for m in Modcod::all_codes() {
            assert_eq!(Modcod::from_rate_index(m.rate_index(), m.psk8(), m.short()), Some(m));
        }
        assert_eq!(Modcod::from_rate_index(3, true, false), None);
        assert_eq!(Modcod::from_rate_index(10, false, true), None);
        assert_eq!(Modcod::from_rate_index(11, false, false), None);
        assert!(Modcod::DEFAULT.basic() && !m.basic() && !Modcod::DEFAULT.with_short(true).unwrap().basic());
    }

    #[test]
    fn frame_sizes() {
        let q = |s: &str| s.parse::<Modcod>().unwrap();
        // the design notes (8psk_short_design.md section 1)
        for (m, off, on) in [("qpsk1/2", 32490, 33282), ("qpsk1/2 short", 8190, 8370), ("8psk2/3", 21690, 22194), ("8psk2/3 short", 5490, 5598)] {
            assert_eq!((q(m).plframe_symbols(false), q(m).plframe_symbols(true)), (off, on), "{m}");
        }
        assert_eq!(Modcod::DEFAULT.kbch_bytes(), 4026);
        assert_eq!(q("qpsk1/4 short").kbch_bytes(), 384);
        assert_eq!(q("8psk8/9 short").kbch_bytes(), 1779);
        for r in RATES {
            assert_eq!(r.kbch % 8, 0);
            assert_eq!((NLDPC - r.kldpc) % 360, 0);
            assert_eq!(r.q, (NLDPC - r.kldpc) / 360);
            assert_eq!(r.kldpc - r.kbch, 16 * r.bch_t);
        }
        for (i, r) in RATES_SHORT.iter().enumerate() {
            assert_eq!((r.index as usize, r.rate), (i, RATES[i].rate));
            assert_eq!(r.kbch % 8, 0);
            assert_eq!(r.q, (NLDPC_SHORT - r.kldpc) / 360);
            assert_eq!(r.kldpc - r.kbch, 14 * r.bch_t);
        }
        // the 8PSK codes are the normal-frame codes of their rates
        assert_eq!(q("8psk3/5").kbch(), q("qpsk3/5").kbch());
        assert_eq!(q("8psk9/10").kldpc(), q("qpsk9/10").kldpc());
    }
}
