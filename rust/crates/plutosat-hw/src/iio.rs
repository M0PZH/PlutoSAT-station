//! AD9363 control through the ADI IIO sysfs / debugfs attributes of
//! `ad9361-phy` and the DDS core (`cf-ad9361-dds-core-lpc`), without libiio.

use crate::error::{io_err, Error, Result};
use crate::uio::{find_by_name, read_trim, SysRoot};
use std::path::PathBuf;

/// One IIO device (`/sys/bus/iio/devices/iio:deviceN`).
#[derive(Clone, Debug)]
pub struct IioDev {
    pub index: u32,
    pub name: String,
    pub sysfs: PathBuf,
    pub debugfs: PathBuf,
}

impl IioDev {
    pub fn find(root: &SysRoot, name: &str) -> Result<IioDev> {
        let index = find_by_name(&root.sys.join("bus/iio/devices"), "iio:device", name)
            .ok_or_else(|| Error::NotFound(format!("no IIO device named {name}")))?;
        Ok(IioDev {
            index,
            name: name.to_string(),
            sysfs: root.sys.join(format!("bus/iio/devices/iio:device{index}")),
            debugfs: root.debugfs.join(format!("iio/iio:device{index}")),
        })
    }

    /// Read a sysfs attribute (trailing newline removed).
    pub fn attr(&self, attr: &str) -> Result<String> {
        read_trim(&self.sysfs.join(attr))
    }

    /// Write a sysfs attribute.
    pub fn set(&self, attr: &str, val: &str) -> Result<()> {
        let p = self.sysfs.join(attr);
        std::fs::write(&p, val).map_err(io_err(p))
    }

    pub fn attr_f64(&self, attr: &str) -> Result<f64> {
        let s = self.attr(attr)?;
        // e.g. "71.000000 dB" for hardwaregain
        s.split_whitespace()
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Error::Invalid(format!("{}/{attr}: not a number: '{s}'", self.sysfs.display())))
    }

    pub fn debug_attr(&self, attr: &str) -> Result<String> {
        read_trim(&self.debugfs.join(attr))
    }

    pub fn debug_set(&self, attr: &str, val: &str) -> Result<()> {
        let p = self.debugfs.join(attr);
        std::fs::write(&p, val).map_err(io_err(p))
    }

    /// Write a device register through debugfs `direct_reg_access`.
    pub fn reg_write(&self, addr: u32, val: u32) -> Result<()> {
        self.debug_set("direct_reg_access", &format!("0x{addr:x} 0x{val:x}"))
    }

    /// Read a device register through debugfs `direct_reg_access`.
    pub fn reg_read(&self, addr: u32) -> Result<u32> {
        self.debug_set("direct_reg_access", &format!("0x{addr:x}"))?;
        let s = self.debug_attr("direct_reg_access")?;
        crate::uio::parse_num(&s)
            .map(|v| v as u32)
            .ok_or_else(|| Error::Invalid(format!("direct_reg_access: '{s}'")))
    }
}

/// RX gain control mode (`in_voltageN_gain_control_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GainMode {
    Manual,
    SlowAttack,
    FastAttack,
    Hybrid,
}

impl GainMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GainMode::Manual => "manual",
            GainMode::SlowAttack => "slow_attack",
            GainMode::FastAttack => "fast_attack",
            GainMode::Hybrid => "hybrid",
        }
    }
}

/// DAC data source of a DDS core channel (DAC_DDS_SEL, register 0x418 + 0x40 * ch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DacSource {
    /// internal DDS tones
    Dds = 0,
    /// the core's sed pattern
    Pattern = 1,
    /// DMA / PL input (dac_data from the fabric: DVB-S2 TX)
    Dma = 2,
    /// zero
    Zero = 3,
}

/// The AD9363: `ad9361-phy` plus (if present) the DDS core.
pub struct Ad9361 {
    pub phy: IioDev,
    pub dds: Option<IioDev>,
    root: SysRoot,
}

/// Format a frequency / rate the way the C tools do (`%.0f`).
fn hz(v: f64) -> String {
    format!("{v:.0}")
}

impl Ad9361 {
    pub fn open() -> Result<Ad9361> {
        Self::open_in(&SysRoot::default())
    }

    pub fn open_in(root: &SysRoot) -> Result<Ad9361> {
        let phy = IioDev::find(root, "ad9361-phy").map_err(|_| Error::NotFound("AD9363 IIO device not found".into()))?;
        let dds = IioDev::find(root, "cf-ad9361-dds-core-lpc").ok();
        Ok(Ad9361 { phy, dds, root: root.clone() })
    }

    pub fn rx_sample_rate(&self) -> Result<f64> {
        self.phy.attr_f64("in_voltage_sampling_frequency")
    }
    pub fn set_rx_sample_rate(&self, fs: f64) -> Result<()> {
        self.phy.set("in_voltage_sampling_frequency", &hz(fs))
    }
    pub fn tx_sample_rate(&self) -> Result<f64> {
        self.phy.attr_f64("out_voltage_sampling_frequency")
    }
    pub fn set_tx_sample_rate(&self, fs: f64) -> Result<()> {
        self.phy.set("out_voltage_sampling_frequency", &hz(fs))
    }
    pub fn rx_lo(&self) -> Result<f64> {
        self.phy.attr_f64("out_altvoltage0_RX_LO_frequency")
    }
    pub fn set_rx_lo(&self, f: f64) -> Result<()> {
        self.phy.set("out_altvoltage0_RX_LO_frequency", &hz(f))
    }
    pub fn tx_lo(&self) -> Result<f64> {
        self.phy.attr_f64("out_altvoltage1_TX_LO_frequency")
    }
    pub fn set_tx_lo(&self, f: f64) -> Result<()> {
        self.phy.set("out_altvoltage1_TX_LO_frequency", &hz(f))
    }
    pub fn set_rx_rf_bandwidth(&self, bw: f64) -> Result<()> {
        self.phy.set("in_voltage_rf_bandwidth", &hz(bw))
    }
    pub fn set_tx_rf_bandwidth(&self, bw: f64) -> Result<()> {
        self.phy.set("out_voltage_rf_bandwidth", &hz(bw))
    }
    pub fn gain_mode(&self, ch: u32) -> Result<String> {
        self.phy.attr(&format!("in_voltage{ch}_gain_control_mode"))
    }
    pub fn set_gain_mode(&self, ch: u32, m: GainMode) -> Result<()> {
        self.phy.set(&format!("in_voltage{ch}_gain_control_mode"), m.as_str())
    }
    /// RX gain in dB (manual mode to set it).
    pub fn rx_gain(&self, ch: u32) -> Result<f64> {
        self.phy.attr_f64(&format!("in_voltage{ch}_hardwaregain"))
    }
    pub fn set_rx_gain(&self, ch: u32, db: f64) -> Result<()> {
        self.phy.set(&format!("in_voltage{ch}_hardwaregain"), &format!("{db:.0}"))
    }
    /// TX attenuation in dB (positive; the attribute holds -atten).
    pub fn tx_attenuation(&self, ch: u32) -> Result<f64> {
        Ok(-self.phy.attr_f64(&format!("out_voltage{ch}_hardwaregain"))?)
    }
    pub fn set_tx_attenuation(&self, ch: u32, db: f64) -> Result<()> {
        if db < 0.0 {
            return Err(Error::Invalid(format!("TX attenuation {db} dB < 0")));
        }
        self.phy.set(&format!("out_voltage{ch}_hardwaregain"), &format!("{:.2}", -db))
    }
    pub fn set_rx_port(&self, ch: u32, port: &str) -> Result<()> {
        self.phy.set(&format!("in_voltage{ch}_rf_port_select"), port)
    }
    pub fn set_tx_port(&self, ch: u32, port: &str) -> Result<()> {
        self.phy.set(&format!("out_voltage{ch}_rf_port_select"), port)
    }
    /// RSSI of an RX channel in dB.
    pub fn rssi(&self, ch: u32) -> Result<f64> {
        self.phy.attr_f64(&format!("in_voltage{ch}_rssi"))
    }

    /// Mount debugfs if needed (as `dvbs2-selftest` does).
    pub fn ensure_debugfs(&self) -> Result<()> {
        if self.root.debugfs != std::path::Path::new("/sys/kernel/debug") {
            return Ok(());
        }
        let mounted = std::fs::read_to_string("/proc/mounts")
            .map(|m| m.lines().any(|l| l.split_whitespace().nth(1) == Some("/sys/kernel/debug")))
            .unwrap_or(false);
        if mounted {
            return Ok(());
        }
        let r = unsafe {
            // SAFETY: constant NUL-terminated strings
            libc::mount(
                c"none".as_ptr(),
                c"/sys/kernel/debug".as_ptr(),
                c"debugfs".as_ptr(),
                0,
                std::ptr::null(),
            )
        };
        if r != 0 {
            return Err(io_err("/sys/kernel/debug")(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    /// BIST loopback (debugfs `loopback`): 0 off, 1 digital TX -> RX
    /// (data port), 2 RF RX -> TX.
    pub fn bist_loopback(&self) -> Result<u32> {
        let s = self.phy.debug_attr("loopback")?;
        s.trim().parse().map_err(|_| Error::Invalid(format!("loopback: '{s}'")))
    }
    pub fn set_bist_loopback(&self, mode: u32) -> Result<()> {
        self.phy.debug_set("loopback", &mode.to_string())
    }

    fn dds(&self) -> Result<&IioDev> {
        self.dds.as_ref().ok_or_else(|| Error::NotFound("no IIO device named cf-ad9361-dds-core-lpc".into()))
    }

    /// DDS core register write (debugfs `direct_reg_access`).
    pub fn dds_reg_write(&self, addr: u32, val: u32) -> Result<()> {
        self.dds()?.reg_write(addr, val)
    }
    pub fn dds_reg_read(&self, addr: u32) -> Result<u32> {
        self.dds()?.reg_read(addr)
    }

    /// Data source of DAC channel `ch` (0 = TX1 I, 1 = TX1 Q, ...).
    pub fn set_dac_source(&self, ch: u32, src: DacSource) -> Result<()> {
        self.dds_reg_write(0x418 + 0x40 * ch, src as u32)
    }
    pub fn dac_source(&self, ch: u32) -> Result<u32> {
        Ok(self.dds_reg_read(0x418 + 0x40 * ch)? & 0xF)
    }
}
