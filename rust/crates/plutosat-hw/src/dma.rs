//! DMA buffers (copy-in / copy-out only) and the ADI axi_dmac controller.

use crate::error::{Error, Result};
use crate::regio::RegIo;
use std::collections::VecDeque;

/// A reserved, uncached DMA buffer (a UIO map).
///
/// The memory is mapped as device memory: unaligned accesses (including
/// those `memcpy` makes) raise SIGBUS. So the buffer is never exposed as a
/// slice or pointer; data moves only through these copies, which use
/// aligned 64-bit accesses where the offset allows and 32-bit ones
/// otherwise. Offsets must be 4-byte aligned; a length that is not a
/// multiple of 4 is handled with a read-modify-write of the last word.
pub struct DmaBuf<M: RegIo> {
    mem: M,
    phys: u64,
}

impl<M: RegIo> DmaBuf<M> {
    pub fn new(mem: M, phys: u64) -> Self {
        DmaBuf { mem, phys }
    }
    /// Physical address of byte 0.
    pub fn phys(&self) -> u64 {
        self.phys
    }
    pub fn len(&self) -> usize {
        self.mem.size()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn check(&self, off: usize, n: usize) {
        assert!(off % 4 == 0, "DMA buffer offset {off:#x} not 4-byte aligned");
        assert!(off + n <= self.len(), "DMA buffer access {off:#x}+{n:#x} beyond {:#x}", self.len());
    }

    /// Copy `data` into the buffer at byte offset `off`.
    pub fn copy_in(&self, off: usize, data: &[u8]) {
        self.check(off, data.len());
        let mut o = off;
        let mut d = data;
        if o % 8 == 4 && d.len() >= 4 {
            self.mem.write32(o, u32::from_le_bytes(d[..4].try_into().unwrap()));
            o += 4;
            d = &d[4..];
        }
        let mut c = d.chunks_exact(8);
        for w in &mut c {
            self.mem.write64(o, u64::from_le_bytes(w.try_into().unwrap()));
            o += 8;
        }
        let mut r = c.remainder();
        if r.len() >= 4 {
            self.mem.write32(o, u32::from_le_bytes(r[..4].try_into().unwrap()));
            o += 4;
            r = &r[4..];
        }
        if !r.is_empty() {
            let mut b = self.mem.read32(o).to_le_bytes();
            b[..r.len()].copy_from_slice(r);
            self.mem.write32(o, u32::from_le_bytes(b));
        }
    }

    /// Copy `out.len()` bytes from byte offset `off` of the buffer.
    pub fn copy_out(&self, off: usize, out: &mut [u8]) {
        self.check(off, out.len());
        let mut o = off;
        let mut d: &mut [u8] = out;
        if o % 8 == 4 && d.len() >= 4 {
            d[..4].copy_from_slice(&self.mem.read32(o).to_le_bytes());
            o += 4;
            d = &mut d[4..];
        }
        let mut c = d.chunks_exact_mut(8);
        for w in &mut c {
            w.copy_from_slice(&self.mem.read64(o).to_le_bytes());
            o += 8;
        }
        let mut r = c.into_remainder();
        if r.len() >= 4 {
            r[..4].copy_from_slice(&self.mem.read32(o).to_le_bytes());
            o += 4;
            r = &mut r[4..];
        }
        if !r.is_empty() {
            let n = r.len();
            r.copy_from_slice(&self.mem.read32(o).to_le_bytes()[..n]);
        }
    }

    /// 32-bit words in / out (offset 4-byte aligned).
    pub fn copy_in_u32(&self, off: usize, data: &[u32]) {
        self.check(off, 4 * data.len());
        for (i, w) in data.iter().enumerate() {
            self.mem.write32(off + 4 * i, *w);
        }
    }
    pub fn copy_out_u32(&self, off: usize, out: &mut [u32]) {
        self.check(off, 4 * out.len());
        for (i, w) in out.iter_mut().enumerate() {
            *w = self.mem.read32(off + 4 * i);
        }
    }
    /// 64-bit words in / out (offset 8-byte aligned).
    pub fn copy_in_u64(&self, off: usize, data: &[u64]) {
        self.check(off, 8 * data.len());
        for (i, w) in data.iter().enumerate() {
            self.mem.write64(off + 8 * i, *w);
        }
    }
    pub fn copy_out_u64(&self, off: usize, out: &mut [u64]) {
        self.check(off, 8 * out.len());
        for (i, w) in out.iter_mut().enumerate() {
            *w = self.mem.read64(off + 8 * i);
        }
    }
    /// One 64-bit word (offset 8-byte aligned).
    pub fn read_u64(&self, off: usize) -> u64 {
        self.check(off, 8);
        self.mem.read64(off)
    }
    /// One 32-bit word.
    pub fn read_u32(&self, off: usize) -> u32 {
        self.check(off, 4);
        self.mem.read32(off)
    }
}

/// axi_dmac registers (ADI `axi_dmac`, register map version 4.x).
pub mod reg {
    pub const VERSION: usize = 0x000;
    pub const IDENTIFICATION: usize = 0x00C;
    pub const INTERFACE_DESCRIPTION: usize = 0x010;
    pub const IRQ_MASK: usize = 0x080;
    pub const IRQ_PENDING: usize = 0x084;
    pub const IRQ_SOURCE: usize = 0x088;
    pub const CONTROL: usize = 0x400;
    pub const TRANSFER_ID: usize = 0x404;
    pub const TRANSFER_SUBMIT: usize = 0x408;
    pub const FLAGS: usize = 0x40C;
    pub const DEST_ADDRESS: usize = 0x410;
    pub const SRC_ADDRESS: usize = 0x414;
    pub const X_LENGTH: usize = 0x418;
    pub const Y_LENGTH: usize = 0x41C;
    pub const DEST_STRIDE: usize = 0x420;
    pub const SRC_STRIDE: usize = 0x424;
    pub const TRANSFER_DONE: usize = 0x428;
    pub const ACTIVE_TRANSFER_ID: usize = 0x42C;
    pub const STATUS: usize = 0x430;

    /// IDENTIFICATION value "DMAC"
    pub const IDENT: u32 = 0x444D_4143;
    pub const CONTROL_ENABLE: u32 = 1 << 0;
    pub const CONTROL_PAUSE: u32 = 1 << 1;
    pub const FLAGS_CYCLIC: u32 = 1 << 0;
    /// TLAST: the transfer is one whole packet (stream end at its end)
    pub const FLAGS_TLAST: u32 = 1 << 1;
    pub const IRQ_SOT: u32 = 1 << 0;
    pub const IRQ_EOT: u32 = 1 << 1;
}

/// Number of transfer IDs (queue depth) of axi_dmac.
pub const NIDS: u32 = 4;

/// A submitted transfer: axi_dmac transfer ID (0..3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferId(pub u32);

/// Driver for one axi_dmac (memory -> stream or stream -> memory).
pub struct AxiDmac<M: RegIo> {
    regs: M,
}

impl<M: RegIo> AxiDmac<M> {
    pub fn new(regs: M) -> Self {
        AxiDmac { regs }
    }

    /// Check the IDENTIFICATION register.
    pub fn probe(regs: M) -> Result<Self> {
        let id = regs.read32(reg::IDENTIFICATION);
        if id != reg::IDENT {
            return Err(Error::Invalid(format!("axi_dmac not found (IDENTIFICATION {id:08x})")));
        }
        Ok(AxiDmac { regs })
    }

    pub fn version(&self) -> u32 {
        self.regs.read32(reg::VERSION)
    }

    /// Reset (drops queued transfers), mask interrupts, enable.
    pub fn start(&self) {
        self.regs.write32(reg::CONTROL, 0);
        self.regs.write32(reg::IRQ_MASK, reg::IRQ_SOT | reg::IRQ_EOT);
        self.regs.write32(reg::CONTROL, reg::CONTROL_ENABLE);
    }

    /// Disable (aborts transfers).
    pub fn stop(&self) {
        self.regs.write32(reg::CONTROL, 0);
    }

    /// No room for another submission.
    pub fn queue_full(&self) -> bool {
        self.regs.read32(reg::TRANSFER_SUBMIT) & 1 != 0
    }

    fn check_len(len: usize) -> Result<()> {
        if len == 0 || len % 8 != 0 || len > 1 << 24 {
            return Err(Error::Invalid(format!("DMA length {len} must be a positive multiple of 8")));
        }
        Ok(())
    }

    /// Queue a stream -> memory transfer of `len` bytes to `dest`. Returns
    /// `Ok(None)` when the queue is full.
    ///
    /// TLAST is always set: each transfer is one whole packet. Without it
    /// axi_dmac takes the packet's tlast for an early end of the transfer
    /// and its data mover stops accepting data after the first packet.
    pub fn submit_to_mem(&self, dest: u64, len: usize) -> Result<Option<TransferId>> {
        Self::check_len(len)?;
        if self.queue_full() {
            return Ok(None);
        }
        let id = self.regs.read32(reg::TRANSFER_ID) & (NIDS - 1);
        self.regs.write32(reg::FLAGS, reg::FLAGS_TLAST);
        self.regs.write32(reg::DEST_ADDRESS, dest as u32);
        self.regs.write32(reg::X_LENGTH, (len - 1) as u32);
        self.regs.write32(reg::Y_LENGTH, 0);
        self.regs.write32(reg::TRANSFER_SUBMIT, 1);
        Ok(Some(TransferId(id)))
    }

    /// Queue a memory -> stream transfer of `len` bytes from `src`, ending
    /// the stream packet (TLAST) at its end. `Ok(None)` when the queue is full.
    pub fn submit_from_mem(&self, src: u64, len: usize) -> Result<Option<TransferId>> {
        Self::check_len(len)?;
        if self.queue_full() {
            return Ok(None);
        }
        let id = self.regs.read32(reg::TRANSFER_ID) & (NIDS - 1);
        self.regs.write32(reg::FLAGS, reg::FLAGS_TLAST);
        self.regs.write32(reg::SRC_ADDRESS, src as u32);
        self.regs.write32(reg::X_LENGTH, (len - 1) as u32);
        self.regs.write32(reg::Y_LENGTH, 0);
        self.regs.write32(reg::TRANSFER_SUBMIT, 1);
        Ok(Some(TransferId(id)))
    }

    /// Whether the transfer with this ID has completed (valid until the ID
    /// is reused by a later submission).
    pub fn is_done(&self, id: TransferId) -> bool {
        (self.regs.read32(reg::TRANSFER_DONE) >> id.0) & 1 != 0
    }

    /// Direct register access (diagnostics).
    pub fn regs(&self) -> &M {
        &self.regs
    }
}

/// Stream -> memory packet ring: `slots` fixed-size slots in a [`DmaBuf`],
/// up to [`NIDS`] transfers queued, completed in order (dvbs2-rx).
pub struct RxRing<M: RegIo, B: RegIo> {
    pub dmac: AxiDmac<M>,
    pub buf: DmaBuf<B>,
    slot_bytes: usize,
    slots: usize,
    next: usize,
    queue: VecDeque<(usize, TransferId)>,
}

impl<M: RegIo, B: RegIo> RxRing<M, B> {
    pub fn new(dmac: AxiDmac<M>, buf: DmaBuf<B>, slot_bytes: usize, slots: usize) -> Result<Self> {
        if slot_bytes % 8 != 0 || slots == 0 || slot_bytes * slots > buf.len() {
            return Err(Error::Invalid(format!(
                "DMA buffer too small ({} bytes for {slots} x {slot_bytes})",
                buf.len()
            )));
        }
        Ok(RxRing { dmac, buf, slot_bytes, slots, next: 0, queue: VecDeque::new() })
    }

    /// Reset the controller and queue transfers.
    pub fn start(&mut self) -> Result<()> {
        self.queue.clear();
        self.dmac.start();
        self.fill()
    }

    /// Keep the controller's queue full.
    pub fn fill(&mut self) -> Result<()> {
        while self.queue.len() < NIDS as usize {
            let phys = self.buf.phys() + (self.next * self.slot_bytes) as u64;
            match self.dmac.submit_to_mem(phys, self.slot_bytes)? {
                Some(id) => {
                    self.queue.push_back((self.next, id));
                    self.next = (self.next + 1) % self.slots;
                }
                None => break,
            }
        }
        Ok(())
    }

    /// If the oldest transfer is done: its slot's byte offset in the buffer
    /// (read it with `buf`, then call [`RxRing::release`]).
    pub fn poll(&self) -> Option<usize> {
        let (slot, id) = *self.queue.front()?;
        self.dmac.is_done(id).then_some(slot * self.slot_bytes)
    }

    /// The oldest transfer has been read: drop it from the queue and refill.
    pub fn release(&mut self) -> Result<()> {
        self.queue.pop_front();
        self.fill()
    }

    pub fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }
}

/// Memory -> stream packet ring (dvbs2-tx): packets are copied into
/// rotating slots and submitted; waits while the controller's queue is full.
pub struct TxRing<M: RegIo, B: RegIo> {
    pub dmac: AxiDmac<M>,
    pub buf: DmaBuf<B>,
    slot_bytes: usize,
    slots: usize,
    next: usize,
}

impl<M: RegIo, B: RegIo> TxRing<M, B> {
    pub fn new(dmac: AxiDmac<M>, buf: DmaBuf<B>, slot_bytes: usize, slots: usize) -> Result<Self> {
        // more slots than queue entries + the active one: a slot is never
        // rewritten while the controller may still read it
        if slot_bytes % 8 != 0 || slots <= NIDS as usize + 1 || slot_bytes * slots > buf.len() {
            return Err(Error::Invalid(format!(
                "DMA buffer too small ({} bytes for {slots} x {slot_bytes})",
                buf.len()
            )));
        }
        Ok(TxRing { dmac, buf, slot_bytes, slots, next: 0 })
    }

    pub fn start(&mut self) {
        self.dmac.start();
    }

    /// Copy `pkt` (length a multiple of 8, <= slot size) into the next slot
    /// and submit it; `wait` is called while the queue is full and returns
    /// false to give up (returns Ok(false) then).
    pub fn send(&mut self, pkt: &[u8], mut wait: impl FnMut() -> bool) -> Result<bool> {
        if pkt.len() > self.slot_bytes {
            return Err(Error::Invalid(format!("packet of {} bytes > slot {}", pkt.len(), self.slot_bytes)));
        }
        while self.dmac.queue_full() {
            if !wait() {
                return Ok(false);
            }
        }
        let off = self.next * self.slot_bytes;
        self.buf.copy_in(off, pkt);
        match self.dmac.submit_from_mem(self.buf.phys() + off as u64, pkt.len())? {
            Some(_) => {
                self.next = (self.next + 1) % self.slots;
                Ok(true)
            }
            None => Err(Error::Invalid("axi_dmac queue full after the check".into())),
        }
    }
}
