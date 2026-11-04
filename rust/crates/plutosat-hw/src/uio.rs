//! UIO devices: discovery by name in `/sys/class/uio`, an exclusive per-core
//! lock (`flock` on `/dev/uioN`), memory maps and interrupts.

use crate::error::{io_err, Error, Result};
use crate::regio::{RegIo, RegIoExt};
use plutosat_regs::Core;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Where sysfs, devfs and debugfs live (tests use a fake tree).
#[derive(Clone, Debug)]
pub struct SysRoot {
    pub sys: PathBuf,
    pub dev: PathBuf,
    pub debugfs: PathBuf,
}

impl Default for SysRoot {
    fn default() -> Self {
        SysRoot { sys: "/sys".into(), dev: "/dev".into(), debugfs: "/sys/kernel/debug".into() }
    }
}

pub(crate) fn read_trim(path: &Path) -> Result<String> {
    let s = std::fs::read_to_string(path).map_err(io_err(path))?;
    Ok(s.trim_end_matches(['\n', ' ', '\0']).to_string())
}

pub(crate) fn parse_num(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

/// Find `<dir>/<prefix>N` whose `name` file holds `name`; returns N.
pub(crate) fn find_by_name(dir: &Path, prefix: &str, name: &str) -> Option<u32> {
    let mut found: Vec<u32> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let f = e.file_name().into_string().ok()?;
            let n: u32 = f.strip_prefix(prefix)?.parse().ok()?;
            (read_trim(&e.path().join("name")).ok()? == name).then_some(n)
        })
        .collect();
    found.sort();
    found.first().copied()
}

/// One memory map of a UIO device, from `maps/mapN/{addr,size,offset,name}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapInfo {
    pub index: usize,
    pub name: String,
    /// physical address
    pub addr: u64,
    pub size: usize,
    /// offset of the region in the first page (normally 0)
    pub offset: usize,
}

/// How [`Uio::open`] takes the core lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMode {
    /// fail with [`Error::Busy`] when another process holds the core
    TryExclusive,
    /// wait for the lock
    Exclusive,
    /// no lock (read-only inspection, e.g. `plutosat regs`)
    None,
}

/// An open UIO device.
///
/// Opening takes an exclusive `flock` on `/dev/uioN` (released when the
/// device and all its maps are dropped, or the process exits): the daemon
/// and the CLI never drive the same core at once.
pub struct Uio {
    pub index: u32,
    pub name: String,
    pub dev_path: PathBuf,
    file: Arc<File>,
    maps: Vec<MapInfo>,
}

impl Uio {
    /// UIO index of the device with this name.
    pub fn find(root: &SysRoot, name: &str) -> Option<u32> {
        find_by_name(&root.sys.join("class/uio"), "uio", name)
    }

    /// Open the device named `name` (exclusive, non-blocking lock).
    pub fn open(name: &str) -> Result<Uio> {
        Self::open_in(&SysRoot::default(), name, LockMode::TryExclusive)
    }

    pub fn open_in(root: &SysRoot, name: &str, lock: LockMode) -> Result<Uio> {
        let index = Self::find(root, name).ok_or_else(|| {
            Error::NotFound(format!("no UIO device named {name} (wrong bitstream/device tree?)"))
        })?;
        let sysdir = root.sys.join(format!("class/uio/uio{index}"));
        let mut maps = vec![];
        for k in 0.. {
            let d = sysdir.join(format!("maps/map{k}"));
            if !d.exists() {
                break;
            }
            let num = |f: &str| -> Result<u64> {
                let p = d.join(f);
                let s = read_trim(&p)?;
                parse_num(&s).ok_or_else(|| Error::Invalid(format!("{}: bad number '{s}'", p.display())))
            };
            maps.push(MapInfo {
                index: k,
                name: read_trim(&d.join("name")).unwrap_or_default(),
                addr: num("addr")?,
                size: num("size")? as usize,
                offset: num("offset").unwrap_or(0) as usize,
            });
        }
        let dev_path = root.dev.join(format!("uio{index}"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_SYNC | libc::O_CLOEXEC)
            .open(&dev_path)
            .map_err(io_err(&dev_path))?;
        let op = match lock {
            LockMode::TryExclusive => Some(libc::LOCK_EX | libc::LOCK_NB),
            LockMode::Exclusive => Some(libc::LOCK_EX),
            LockMode::None => None,
        };
        if let Some(op) = op {
            loop {
                // SAFETY: plain syscall on an fd we own
                if unsafe { libc::flock(file.as_raw_fd(), op) } == 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EWOULDBLOCK) => {
                        return Err(Error::Busy(format!(
                            "{name} is in use by another process (lock on {})",
                            dev_path.display()
                        )))
                    }
                    _ => return Err(io_err(&dev_path)(e)),
                }
            }
        }
        Ok(Uio { index, name: name.to_string(), dev_path, file: Arc::new(file), maps })
    }

    /// The device's memory maps (from sysfs).
    pub fn maps(&self) -> &[MapInfo] {
        &self.maps
    }

    /// Map number `k` (mmap offset k * page size).
    pub fn map(&self, k: usize) -> Result<UioMap> {
        let info = self
            .maps
            .get(k)
            .ok_or_else(|| Error::Invalid(format!("{}: no map {k}", self.name)))?
            .clone();
        // SAFETY: sysconf has no preconditions
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let len = info.size + info.offset;
        // SAFETY: a fresh shared mapping of the device; the kernel checks the size
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.file.as_raw_fd(),
                (k * page) as libc::off_t,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io_err(&self.dev_path)(std::io::Error::last_os_error()));
        }
        Ok(UioMap { base: p as *mut u8, len, offset: info.offset, info, _file: self.file.clone() })
    }

    /// Map by name in the core's `maps` list (`"regs"`, `"dmac"`, ...).
    pub fn map_named(&self, core: &Core, name: &str) -> Result<UioMap> {
        let k = core
            .map(name)
            .ok_or_else(|| Error::Invalid(format!("{}: no map named {name}", core.name)))?;
        if k >= self.maps.len() {
            return Err(Error::Invalid(format!("{}: no map {k} ({name}) in the device tree ({} maps)", self.name, self.maps.len())));
        }
        self.map(k)
    }

    /// Enable (unmask) the interrupt: write 1 to the device.
    pub fn irq_enable(&self) -> Result<()> {
        self.irq_ctl(1)
    }

    /// Disable (mask) the interrupt.
    pub fn irq_disable(&self) -> Result<()> {
        self.irq_ctl(0)
    }

    fn irq_ctl(&self, v: u32) -> Result<()> {
        let b = v.to_ne_bytes();
        // SAFETY: 4-byte write from a live buffer
        let r = unsafe { libc::write(self.file.as_raw_fd(), b.as_ptr() as *const _, 4) };
        if r != 4 {
            return Err(io_err(&self.dev_path)(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    /// Wait for an interrupt: `Ok(Some(total count))`, or `Ok(None)` on
    /// timeout or a signal. The interrupt must be enabled first and is masked
    /// again by the kernel after it fires (call [`Uio::irq_enable`] again).
    pub fn wait_irq(&self, timeout: Option<Duration>) -> Result<Option<u32>> {
        let fd = self.file.as_raw_fd();
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let ms = timeout.map(|t| t.as_millis().min(i32::MAX as u128) as i32).unwrap_or(-1);
        // SAFETY: one valid pollfd
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::EINTR) { Ok(None) } else { Err(io_err(&self.dev_path)(e)) };
        }
        if r == 0 {
            return Ok(None);
        }
        let mut b = [0u8; 4];
        // SAFETY: 4-byte read into a live buffer
        let n = unsafe { libc::read(fd, b.as_mut_ptr() as *mut _, 4) };
        if n != 4 {
            let e = std::io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::EINTR) { Ok(None) } else { Err(io_err(&self.dev_path)(e)) };
        }
        Ok(Some(u32::from_ne_bytes(b)))
    }
}

/// A mapped UIO region (uncached device memory). Accessed only through
/// [`RegIo`]: aligned volatile 32/64-bit loads and stores, bounds checked;
/// no pointers or slices are handed out.
pub struct UioMap {
    base: *mut u8,
    len: usize,
    offset: usize,
    pub info: MapInfo,
    _file: Arc<File>,
}

// SAFETY: the mapping is process-wide device memory; every access is a
// single volatile load/store, which is what concurrent hardware access needs.
unsafe impl Send for UioMap {}
unsafe impl Sync for UioMap {}

impl UioMap {
    /// Physical address of the region.
    pub fn phys(&self) -> u64 {
        self.info.addr
    }

    #[inline]
    fn ptr(&self, off: usize, n: usize) -> *mut u8 {
        assert!(off % n == 0, "unaligned {}-bit access at {off:#x} of {}", n * 8, self.info.name);
        assert!(off + n <= self.info.size, "access at {off:#x} beyond {} ({:#x} bytes)", self.info.name, self.info.size);
        // SAFETY: within the mapping (checked above)
        unsafe { self.base.add(self.offset + off) }
    }
}

impl RegIo for UioMap {
    #[inline]
    fn read32(&self, off: usize) -> u32 {
        // SAFETY: aligned, in bounds
        unsafe { std::ptr::read_volatile(self.ptr(off, 4) as *const u32) }
    }
    #[inline]
    fn write32(&self, off: usize, v: u32) {
        // SAFETY: aligned, in bounds
        unsafe { std::ptr::write_volatile(self.ptr(off, 4) as *mut u32, v) }
    }
    #[inline]
    fn read64(&self, off: usize) -> u64 {
        // SAFETY: aligned, in bounds
        unsafe { std::ptr::read_volatile(self.ptr(off, 8) as *const u64) }
    }
    #[inline]
    fn write64(&self, off: usize, v: u64) {
        // SAFETY: aligned, in bounds
        unsafe { std::ptr::write_volatile(self.ptr(off, 8) as *mut u64, v) }
    }
    fn size(&self) -> usize {
        self.info.size
    }
}

impl Drop for UioMap {
    fn drop(&mut self) {
        // SAFETY: unmapping our own mapping
        unsafe { libc::munmap(self.base as *mut _, self.len) };
    }
}

/// An opened PL core: its UIO device (locked) and register map.
pub struct CoreDev {
    pub core: &'static Core,
    pub uio: Uio,
    pub regs: UioMap,
}

impl CoreDev {
    /// Open the core's UIO device, lock it, map its registers and check the ID.
    pub fn open(core: &'static Core) -> Result<CoreDev> {
        Self::open_in(&SysRoot::default(), core, LockMode::TryExclusive)
    }

    pub fn open_in(root: &SysRoot, core: &'static Core, lock: LockMode) -> Result<CoreDev> {
        let uio = Uio::open_in(root, core.uio, lock)?;
        // A device tree may lack trailing maps that a newer register map
        // describes (dvbs2-rx map3, the LLR queue of RX core 2.0, is not in
        // a 1.x device tree): those fail when they are asked for
        // ([`CoreDev::map`], [`CoreDev::map_info`]), not here.
        if uio.maps().is_empty() {
            return Err(Error::Invalid(format!("{}: no UIO maps", core.uio)));
        }
        let regs = uio.map(0)?;
        let id = regs.read32(core.id_offset);
        if id != core.id_value {
            return Err(Error::BadId { core: core.uio, got: id, want: core.id_value });
        }
        Ok(CoreDev { core, uio, regs })
    }

    /// Another map of the core by name.
    pub fn map(&self, name: &str) -> Result<UioMap> {
        self.uio.map_named(self.core, name)
    }

    /// Address and size of a map by name, without mapping it (e.g. a
    /// region only the PL uses); an error if the device tree lacks it.
    pub fn map_info(&self, name: &str) -> Result<MapInfo> {
        let k = self.core.map(name).ok_or_else(|| Error::Invalid(format!("{}: no map named {name}", self.core.name)))?;
        self.uio.maps().get(k).cloned().ok_or_else(|| {
            Error::Invalid(format!("{}: no map {k} ({name}) in the device tree ({} maps)", self.core.uio, self.uio.maps().len()))
        })
    }

    /// Core version register.
    pub fn version(&self) -> u32 {
        self.regs.read32(self.core.version_offset)
    }

    pub fn rd(&self, r: plutosat_regs::Reg) -> u32 {
        self.regs.rd(r)
    }
    pub fn wr(&self, r: plutosat_regs::Reg, v: u32) {
        self.regs.wr(r, v)
    }
}
