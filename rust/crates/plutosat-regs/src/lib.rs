//! # plutosat-regs
//!
//! Register maps of the PlutoSAT PL cores, generated at build time from the
//! register descriptions `regs/*.toml` of the PlutoSAT repository (the
//! parent of the `station/` checkout; override the directory with the
//! environment variable `PLUTOSAT_REGS`). See `regs/README.md` there for
//! the format.
//!
//! Every core becomes a module (`dvbs2_tx`, `dvbs2_rx`, `rx_awgn`, `nbiq`,
//! ...) with:
//!
//! * `CORE`: a [`Core`] (UIO name, size, ID / version, maps, all registers),
//! * `map::<NAME>`: UIO map indices,
//! * one [`Reg`] constant per register (`dvbs2_rx::CTRL`) and a module of
//!   its [`Field`]s (`dvbs2_rx::ctrl::SLOT_EN`), with a module of enum
//!   values per field that has them (`dvbs2_rx::slot::fs_state::state::LOCKED`),
//! * one module per register array (`nbiq::ch`, `dvbs2_rx::slot`) holding `ARRAY` (an
//!   [`Array`]) and the element registers with offsets relative to the
//!   element,
//! * one [`Window`] constant per memory window (`nbiq::COEF`),
//! * the constants of `[[const]]` (`dvbs2_rx::PKT_BYTES`, `u32`),
//! * `pkt::<packet>` modules of [`PktField`]s for DMA packet header words.

/// Register / field access type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Rw,
    Ro,
    Wo,
    /// write 1 to clear
    W1c,
    /// read clears
    Rc,
}

impl Access {
    pub const fn readable(self) -> bool {
        !matches!(self, Access::Wo)
    }
    pub const fn writable(self) -> bool {
        !matches!(self, Access::Ro | Access::Rc)
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Access::Rw => "rw",
            Access::Ro => "ro",
            Access::Wo => "wo",
            Access::W1c => "w1c",
            Access::Rc => "rc",
        }
    }
}

/// A bit field of a 32-bit register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub lsb: u32,
    pub width: u32,
    pub signed: bool,
    pub access: Access,
    pub doc: &'static str,
}

impl Field {
    /// Mask of the field's bits in place.
    pub const fn mask(self) -> u32 {
        (u32::MAX >> (32 - self.width)) << self.lsb
    }
    /// Largest unsigned field value.
    pub const fn max(self) -> u32 {
        u32::MAX >> (32 - self.width)
    }
    /// The field's value in a register value.
    pub const fn get(self, reg: u32) -> u32 {
        (reg & self.mask()) >> self.lsb
    }
    /// The field's value, sign-extended (two's complement of `width` bits).
    pub const fn get_signed(self, reg: u32) -> i32 {
        let sh = 32 - self.width;
        ((self.get(reg) << sh) as i32) >> sh
    }
    /// `v` shifted into place, truncated to the field width (negative
    /// values of signed fields become their two's complement).
    pub const fn val(self, v: u32) -> u32 {
        (v << self.lsb) & self.mask()
    }
    /// Signed variant of [`Field::val`].
    pub const fn val_signed(self, v: i32) -> u32 {
        self.val(v as u32)
    }
    /// `reg` with this field replaced by `v`.
    pub const fn set(self, reg: u32, v: u32) -> u32 {
        (reg & !self.mask()) | self.val(v)
    }
    /// Whether `v` fits the field (signed fields: -2^(w-1) .. 2^(w-1)-1).
    pub const fn fits(self, v: i64) -> bool {
        if self.signed {
            let h = 1i64 << (self.width - 1);
            v >= -h && v < h
        } else {
            v >= 0 && v <= self.max() as i64
        }
    }
}

/// A bit field of a 64-bit (or 32-bit) DMA packet header word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PktField {
    pub name: &'static str,
    pub lsb: u32,
    pub width: u32,
    pub signed: bool,
    pub doc: &'static str,
}

impl PktField {
    pub const fn mask(self) -> u64 {
        (u64::MAX >> (64 - self.width)) << self.lsb
    }
    pub const fn get(self, word: u64) -> u64 {
        (word & self.mask()) >> self.lsb
    }
    pub const fn val(self, v: u64) -> u64 {
        (v << self.lsb) & self.mask()
    }
    pub const fn set(self, word: u64, v: u64) -> u64 {
        (word & !self.mask()) | self.val(v)
    }
}

/// A 32-bit register. In an [`Array`] the offset is relative to the element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reg {
    pub name: &'static str,
    pub offset: usize,
    pub access: Access,
    pub reset: Option<u32>,
    pub doc: &'static str,
    pub fields: &'static [Field],
}

impl Reg {
    /// The field of this register with the given name.
    pub fn field(&self, name: &str) -> Option<Field> {
        self.fields.iter().copied().find(|f| f.name.eq_ignore_ascii_case(name))
    }
}

/// A block of registers repeated per element (e.g. per channel).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Array {
    pub name: &'static str,
    pub offset: usize,
    pub stride: usize,
    pub count: usize,
    pub doc: &'static str,
    pub regs: &'static [Reg],
}

impl Array {
    /// Byte offset of register `reg` (relative offset) of element `i`.
    pub const fn at(&self, i: usize, reg: Reg) -> usize {
        self.offset + self.stride * i + reg.offset
    }
}

/// A memory region in the register space (e.g. filter taps), optionally one
/// per element (`count`, `stride`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub name: &'static str,
    pub offset: usize,
    pub stride: usize,
    pub count: usize,
    pub words: usize,
    pub width: u32,
    pub signed: bool,
    pub access: Access,
    pub doc: &'static str,
}

impl Window {
    /// Byte offset of word `i` of window `c`.
    pub const fn at(&self, c: usize, i: usize) -> usize {
        self.offset + self.stride * c + 4 * i
    }
    /// A value truncated to the window's word width.
    pub const fn word(&self, v: i32) -> u32 {
        (v as u32) & (u32::MAX >> (32 - self.width))
    }
}

/// A named number of a core (`[[const]]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Const {
    pub name: &'static str,
    pub value: i64,
    pub doc: &'static str,
}

/// One PL core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Core {
    /// identifier (`dvbs2_rx`)
    pub name: &'static str,
    pub title: &'static str,
    /// UIO device name
    pub uio: &'static str,
    /// bytes of register space (UIO map 0)
    pub size: usize,
    pub id_offset: usize,
    pub id_value: u32,
    pub version_offset: usize,
    pub version_value: u32,
    /// RTL file (relative to the PlutoSAT repository)
    pub rtl: &'static str,
    /// UIO map names in order
    pub maps: &'static [&'static str],
    pub regs: &'static [Reg],
    pub arrays: &'static [Array],
    pub windows: &'static [Window],
    pub consts: &'static [Const],
}

impl Core {
    /// Index of the UIO map with this name.
    pub fn map(&self, name: &str) -> Option<usize> {
        self.maps.iter().position(|m| *m == name)
    }
    /// Top-level register by name (case-insensitive).
    pub fn reg(&self, name: &str) -> Option<Reg> {
        self.regs.iter().copied().find(|r| r.name.eq_ignore_ascii_case(name))
    }
    pub fn array(&self, name: &str) -> Option<Array> {
        self.arrays.iter().copied().find(|a| a.name.eq_ignore_ascii_case(name))
    }
    /// Resolve `NAME` or `ARRAY[i].NAME` (or `ARRAY.i.NAME`) to a byte
    /// offset and the register.
    pub fn resolve(&self, path: &str) -> Option<(usize, Reg)> {
        if let Some(r) = self.reg(path) {
            return Some((r.offset, r));
        }
        let p = path.replace(['[', ']'], ".");
        let parts: Vec<&str> = p.split('.').filter(|s| !s.is_empty()).collect();
        if parts.len() != 3 {
            return None;
        }
        let a = self.array(parts[0])?;
        let i: usize = parts[1].parse().ok()?;
        if i >= a.count {
            return None;
        }
        let r = a.regs.iter().copied().find(|r| r.name.eq_ignore_ascii_case(parts[2]))?;
        Some((a.at(i, r), r))
    }
}

include!(concat!(env!("OUT_DIR"), "/regs.rs"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_ops() {
        let f = Field { name: "X", lsb: 8, width: 10, signed: true, access: Access::Rw, doc: "" };
        assert_eq!(f.mask(), 0x3FF << 8);
        assert_eq!(f.val_signed(-1), 0x3FF << 8);
        assert_eq!(f.get_signed(0x3FF << 8), -1);
        assert_eq!(f.get_signed(0x1FF << 8), 511);
        assert_eq!(f.set(0xFFFF_FFFF, 0), 0xFFFC_00FF);
        assert!(f.fits(-512) && !f.fits(512) && f.fits(511));
        let g = Field { name: "W", lsb: 0, width: 32, signed: false, access: Access::Ro, doc: "" };
        assert_eq!(g.mask(), u32::MAX);
        assert_eq!(g.get(0xDEAD_BEEF), 0xDEAD_BEEF);
    }

    #[test]
    fn cores_present() {
        for c in ALL {
            assert!(c.size > 0 && !c.uio.is_empty());
            assert!(c.reg("ID").is_some(), "{}", c.name);
        }
    }

    #[test]
    fn dvbs2() {
        assert_eq!(dvbs2_tx::CORE.uio, "dvbs2-tx");
        assert_eq!(dvbs2_tx::ID.offset, 0x04);
        assert_eq!(dvbs2_tx::CORE.id_value, 0x4456_5332);
        assert_eq!(dvbs2_tx::ctrl::CARRIER_ONLY.mask(), 1 << 4);
        assert_eq!(dvbs2_tx::map::BUFFER, 2);
        assert_eq!(dvbs2_rx::slot::RRC_COEF_DATA.offset, 0x34);
        assert_eq!(dvbs2_rx::slot::ddc_cfg::SHIFT.val(12), 12 << 24);
        assert_eq!(dvbs2_rx::slot::fs_state::state::LOCKED, 2);
        assert_eq!(dvbs2_rx::PKT_BYTES, 8192);
        assert_eq!(dvbs2_rx::pkt::hdr::MAGIC.get(0xB500_0000_0000_0000), 0xB5);
        assert_eq!(dvbs2_rx::snap_data::Q.get_signed(0xFFFF_0001), -1);
        assert_eq!(rx_awgn::NSCALE.offset, 0x10);
        assert_eq!(dvbs2_rx::CORE.resolve("slot[1].bch").unwrap().0, 0x19C);
        assert_eq!(dvbs2_rx::slot::at(1, dvbs2_rx::slot::CTRL), 0x110);
        assert_eq!(dvbs2_rx::slot::COUNT, dvbs2_rx::SLOTS as usize);
        assert_eq!(dvbs2_rx::CTRL.offset, 0x210);
        assert_eq!(dvbs2_rx::ctrl::SLOT_EN.mask(), 3 << 8);
        assert_eq!(dvbs2_rx::LLRQ_BASE.offset, 0x2E0);
        assert_eq!(dvbs2_rx::map::LLRQ, 3);
        assert_eq!(dvbs2_rx::pkt::hdr::SLOT.get(1 << 55), 1);
        // a 1.x core has VERSION / ID at 0x000 / 0x004 only: slot 0's bank
        assert_eq!(dvbs2_rx::slot::at(0, dvbs2_rx::slot::VERSION), 0);
        assert_eq!(dvbs2_rx::slot::at(0, dvbs2_rx::slot::ID), 4);
    }
}
