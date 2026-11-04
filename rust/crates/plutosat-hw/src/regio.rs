//! Register access: the [`RegIo`] trait (volatile 32-bit accesses to a
//! memory-mapped region), typed helpers ([`RegIoExt`]) and a mock for host
//! tests ([`MockRegs`]).

use plutosat_regs::{Array, Field, Reg, Window};
use std::sync::{Arc, Mutex};

/// A region of 32-bit device registers or uncached device memory.
///
/// Offsets are in bytes and must be aligned to the access size; accesses
/// beyond [`RegIo::size`] panic. Implementations make every access a single
/// volatile load or store of exactly that width: device memory takes no
/// unaligned or byte accesses (SIGBUS).
pub trait RegIo {
    fn read32(&self, off: usize) -> u32;
    fn write32(&self, off: usize, v: u32);
    /// Region size in bytes.
    fn size(&self) -> usize;
    /// 64-bit read (offset 8-byte aligned); default: two 32-bit reads, low word first.
    fn read64(&self, off: usize) -> u64 {
        assert!(off % 8 == 0, "unaligned 64-bit read at {off:#x}");
        self.read32(off) as u64 | (self.read32(off + 4) as u64) << 32
    }
    /// 64-bit write (offset 8-byte aligned); default: two 32-bit writes, low word first.
    fn write64(&self, off: usize, v: u64) {
        assert!(off % 8 == 0, "unaligned 64-bit write at {off:#x}");
        self.write32(off, v as u32);
        self.write32(off + 4, (v >> 32) as u32);
    }
}

impl<T: RegIo + ?Sized> RegIo for &T {
    fn read32(&self, off: usize) -> u32 {
        (**self).read32(off)
    }
    fn write32(&self, off: usize, v: u32) {
        (**self).write32(off, v)
    }
    fn size(&self) -> usize {
        (**self).size()
    }
    fn read64(&self, off: usize) -> u64 {
        (**self).read64(off)
    }
    fn write64(&self, off: usize, v: u64) {
        (**self).write64(off, v)
    }
}

impl<T: RegIo + ?Sized> RegIo for Arc<T> {
    fn read32(&self, off: usize) -> u32 {
        (**self).read32(off)
    }
    fn write32(&self, off: usize, v: u32) {
        (**self).write32(off, v)
    }
    fn size(&self) -> usize {
        (**self).size()
    }
    fn read64(&self, off: usize) -> u64 {
        (**self).read64(off)
    }
    fn write64(&self, off: usize, v: u64) {
        (**self).write64(off, v)
    }
}

impl<T: RegIo + ?Sized> RegIo for Box<T> {
    fn read32(&self, off: usize) -> u32 {
        (**self).read32(off)
    }
    fn write32(&self, off: usize, v: u32) {
        (**self).write32(off, v)
    }
    fn size(&self) -> usize {
        (**self).size()
    }
    fn read64(&self, off: usize) -> u64 {
        (**self).read64(off)
    }
    fn write64(&self, off: usize, v: u64) {
        (**self).write64(off, v)
    }
}

/// Typed access with the generated register map (`plutosat_regs`).
pub trait RegIoExt: RegIo {
    fn rd(&self, r: Reg) -> u32 {
        self.read32(r.offset)
    }
    fn wr(&self, r: Reg, v: u32) {
        self.write32(r.offset, v)
    }
    /// One field of a register (unsigned).
    fn rd_field(&self, r: Reg, f: Field) -> u32 {
        f.get(self.read32(r.offset))
    }
    /// Read-modify-write.
    fn modify(&self, r: Reg, f: impl FnOnce(u32) -> u32) {
        let v = self.read32(r.offset);
        self.write32(r.offset, f(v))
    }
    /// Register `r` of array element `i`.
    fn rd_at(&self, a: Array, i: usize, r: Reg) -> u32 {
        assert!(i < a.count, "{}[{i}] out of range", a.name);
        self.read32(a.at(i, r))
    }
    fn wr_at(&self, a: Array, i: usize, r: Reg, v: u32) {
        assert!(i < a.count, "{}[{i}] out of range", a.name);
        self.write32(a.at(i, r), v)
    }
    /// Word `i` of window `c` (truncated to the window width).
    fn wr_window(&self, w: Window, c: usize, i: usize, v: i32) {
        assert!(c < w.count && i < w.words, "{}[{c}][{i}] out of range", w.name);
        self.write32(w.at(c, i), w.word(v))
    }
}

impl<T: RegIo + ?Sized> RegIoExt for T {}

/// One access seen by [`MockRegs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MockOp {
    Read(usize, u32),
    Write(usize, u32),
}

type Hook = Box<dyn FnMut(&mut [u32], MockOp) + Send>;

struct MockInner {
    words: Vec<u32>,
    log: Vec<MockOp>,
    hook: Option<Hook>,
}

/// A register region in normal memory for host tests: records every access
/// and optionally calls a hook that can model the device (on a write after
/// the value is stored, on a read before it is returned).
pub struct MockRegs {
    size: usize,
    inner: Mutex<MockInner>,
}

impl MockRegs {
    pub fn new(size: usize) -> Self {
        assert!(size % 4 == 0);
        MockRegs { size, inner: Mutex::new(MockInner { words: vec![0; size / 4], log: vec![], hook: None }) }
    }
    /// With a device model.
    pub fn with_hook(size: usize, hook: impl FnMut(&mut [u32], MockOp) + Send + 'static) -> Self {
        let m = Self::new(size);
        m.inner.lock().unwrap().hook = Some(Box::new(hook));
        m
    }
    /// Set a word without logging it (preset read values).
    pub fn poke(&self, off: usize, v: u32) {
        self.inner.lock().unwrap().words[off / 4] = v;
    }
    /// A word without logging.
    pub fn peek(&self, off: usize) -> u32 {
        self.inner.lock().unwrap().words[off / 4]
    }
    /// The accesses so far.
    pub fn log(&self) -> Vec<MockOp> {
        self.inner.lock().unwrap().log.clone()
    }
    /// The writes so far.
    pub fn writes(&self) -> Vec<(usize, u32)> {
        self.log()
            .into_iter()
            .filter_map(|o| match o {
                MockOp::Write(a, v) => Some((a, v)),
                _ => None,
            })
            .collect()
    }
    pub fn clear_log(&self) {
        self.inner.lock().unwrap().log.clear();
    }
}

impl RegIo for MockRegs {
    fn read32(&self, off: usize) -> u32 {
        assert!(off % 4 == 0 && off < self.size, "bad mock read at {off:#x}");
        let mut g = self.inner.lock().unwrap();
        let inner = &mut *g;
        let v0 = inner.words[off / 4];
        if let Some(h) = inner.hook.as_mut() {
            h(&mut inner.words, MockOp::Read(off, v0));
        }
        let v = inner.words[off / 4];
        inner.log.push(MockOp::Read(off, v));
        v
    }
    fn write32(&self, off: usize, v: u32) {
        assert!(off % 4 == 0 && off < self.size, "bad mock write at {off:#x}");
        let mut g = self.inner.lock().unwrap();
        let inner = &mut *g;
        inner.words[off / 4] = v;
        inner.log.push(MockOp::Write(off, v));
        if let Some(h) = inner.hook.as_mut() {
            h(&mut inner.words, MockOp::Write(off, v));
        }
    }
    fn size(&self) -> usize {
        self.size
    }
}
