//! # plutosat-hw
//!
//! Hardware access for the PlutoSAT PL cores from user space (no async):
//!
//! * [`uio`]: UIO devices found by name in `/sys/class/uio`, map sizes and
//!   addresses from sysfs, an exclusive per-core `flock` on `/dev/uioN`,
//!   interrupts ([`Uio::irq_enable`], [`Uio::wait_irq`]); [`CoreDev`] opens a
//!   core described by `plutosat_regs` and checks its ID.
//! * [`regio`]: the [`RegIo`] trait (aligned volatile 32/64-bit accesses),
//!   typed helpers with the generated register maps ([`RegIoExt`]) and a
//!   mock ([`MockRegs`]) for host tests.
//! * [`dma`]: DMA buffers exposed only through copy-in / copy-out
//!   ([`DmaBuf`]: the UIO maps are uncached device memory, where unaligned
//!   accesses, `memcpy` included, raise SIGBUS), the axi_dmac driver
//!   ([`AxiDmac`]) and packet rings for both directions.
//! * [`iio`]: the AD9363 through the sysfs / debugfs attributes of
//!   `ad9361-phy` and the DDS core ([`Ad9361`]).
//! * [`stop`]: SIGINT / SIGTERM stop flag for the tool loops.

pub mod dma;
pub mod error;
pub mod iio;
pub mod regio;
pub mod stop;
pub mod uio;

pub use dma::{AxiDmac, DmaBuf, RxRing, TransferId, TxRing};
pub use error::{Error, Result};
pub use iio::{Ad9361, DacSource, GainMode, IioDev};
pub use plutosat_regs as regs;
pub use regio::{MockOp, MockRegs, RegIo, RegIoExt};
pub use uio::{CoreDev, LockMode, MapInfo, SysRoot, Uio, UioMap};
