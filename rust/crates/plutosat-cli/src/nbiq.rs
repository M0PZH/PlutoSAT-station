//! `plutosat nbiq`: run the PL narrowband IQ channels and stream their
//! samples to files, stdout or UDP (port of nbiq/sw/nbiq.c).
//!
//!   nbiq [options] -c CH:OFFSET:RATE[:rx1] [-c ...]
//!
//! The channel count, the largest R and FIR length come from the core's
//! INFO register; offsets from the generated register map. Ring layout and
//! FIR budget follow the core's major version: 1.x (4 channels): one quarter
//! of the buffer per channel, a quarter of the FIR engine each; 2.x: rings
//! of Q at c * Q for channels 0..3 and 4 Q at 4 Q for channel 4 (Q the
//! largest power of two <= buffer / 8), the engine shared by the channels
//! in use.

use crate::common::*;
use plutosat_dsp::nbiq::{design, finc_for, DesignOptions, NbiqDesign, NbiqLimits};
use plutosat_hw::{stop, Ad9361, CoreDev, DmaBuf, LockMode, RegIo, RegIoExt, SysRoot, UioMap};
use plutosat_regs::nbiq as reg;
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

const CLK_HZ: f64 = 100e6;
const FIR_LOAD: f64 = 0.9 * CLK_HZ;

#[derive(clap::Args, Clone, Debug)]
pub struct NbiqArgs {
    /// channel CH:OFFSET:RATE[:rx1]: OFFSET Hz from the LO (k/M suffix,
    /// may be negative), output RATE = fs/(2R); source rx0 unless ":rx1"
    #[arg(short = 'c', allow_hyphen_values = true)]
    pub chan: Vec<String>,
    /// "-" (stdout, one channel), a file name ("%d" becomes the channel) or udp:HOST:PORT (channel c to PORT + c)
    #[arg(short = 'o', default_value = "nbiq%d.iq")]
    pub target: String,
    /// sample format s16 (int16 I, Q) or cf32
    #[arg(short = 'f', default_value = "s16", value_parser = ["s16", "cf32"])]
    pub format: String,
    /// output LSBs per ADC LSB
    #[arg(short = 'g', default_value = "8")]
    pub gain: f64,
    /// ADC sample rate (default: from ad9361-phy)
    #[arg(short = 'F', value_parser = parse_hz)]
    pub fs: Option<f64>,
    /// stop after this many seconds
    #[arg(short = 'n')]
    pub secs: Option<f64>,
    /// no status line
    #[arg(short = 'q')]
    pub quiet: bool,
    /// print the filter design for R (all channels in use) and exit
    #[arg(short = 'D')]
    pub design_r: Option<u32>,
}

/// What INFO / VERSION say about the core.
#[derive(Clone, Copy, Debug)]
struct Info {
    nch: usize,
    npairs_max: usize,
    r_max: u32,
    major: u32,
}

fn read_info(d: &CoreDev) -> Info {
    let v = d.rd(reg::INFO);
    Info {
        nch: reg::info::CHANNELS.get(v) as usize,
        npairs_max: reg::info::NPAIRS_MAX.get(v) as usize,
        r_max: reg::info::R_MAX.get(v),
        major: d.version() >> 16,
    }
}

fn limits(info: &Info, in_use: usize) -> NbiqLimits {
    let mut l = NbiqLimits::new(info.nch, 2, info.r_max, info.npairs_max, CLK_HZ);
    // 1.x: a fixed quarter of the engine per channel; 2.x: shared by the channels in use
    l.fir_budget = if info.major >= 2 { FIR_LOAD / in_use as f64 } else { FIR_LOAD / info.nch as f64 };
    l
}

struct Chan {
    c: usize,
    src: u32,
    off: f64,
    rate: f64,
    d: Option<NbiqDesign>,
    out: Out,
    rp: u32,
    total: u64,
    lost: u64,
    last_total: u64,
    ring_off: usize,
    size: u32,
}

enum Out {
    None,
    Fd(std::fs::File),
    Udp(UdpSocket, SocketAddr),
}

fn parse_chan(s: &str) -> Res<(usize, f64, f64, u32)> {
    let t: Vec<&str> = s.split(':').collect();
    if t.len() < 3 {
        return usage(format!("bad channel '{s}' (CH:OFFSET:RATE[:rx1])"));
    }
    let c: usize = t[0].parse().map_err(|_| CliError { code: 2, msg: format!("bad channel '{s}'") })?;
    let off = parse_hz(t[1]).map_err(|e| CliError { code: 2, msg: e })?;
    let rate = parse_hz(t[2]).map_err(|e| CliError { code: 2, msg: e })?;
    Ok((c, off, rate, (t.len() > 3 && t[3] == "rx1") as u32))
}

fn emit(ch: &Chan, cf32: bool, p: &[u8]) -> Res<()> {
    let udp = matches!(ch.out, Out::Udp(..));
    let mut fbuf: Vec<u8> = Vec::new();
    let max = if udp { 1024 } else if cf32 { 4 * 2048 } else { p.len().max(1) };
    for chunk in p.chunks(max) {
        let data: &[u8] = if cf32 {
            fbuf.clear();
            for s in chunk.chunks_exact(2) {
                let v = i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0;
                fbuf.extend_from_slice(&v.to_le_bytes());
            }
            &fbuf
        } else {
            chunk
        };
        match &ch.out {
            Out::Udp(s, to) => {
                if let Err(e) = s.send_to(data, to) {
                    if e.raw_os_error() != Some(libc::ENOBUFS) {
                        return fail(format!("sendto: {e}"));
                    }
                }
            }
            Out::Fd(f) => {
                if let Err(e) = write_all_fd(f.as_raw_fd(), data) {
                    if e.raw_os_error() == Some(libc::EPIPE) {
                        stop::request_stop();
                        return Ok(());
                    }
                    return fail(format!("write: {e}"));
                }
            }
            Out::None => {}
        }
    }
    Ok(())
}

pub fn main(a: NbiqArgs) -> Res<()> {
    let opt = DesignOptions { gain: a.gain, ..Default::default() };
    let cf32 = a.format == "cf32";
    if let Some(r) = a.design_r {
        // limits from the core if it is there, else from the register map
        let info = CoreDev::open_in(&SysRoot::default(), &reg::CORE, LockMode::None)
            .map(|d| read_info(&d))
            .unwrap_or(Info { nch: reg::ch::COUNT, npairs_max: 127, r_max: 128, major: 2 });
        let fs = a.fs.unwrap_or(12e6);
        let lim = limits(&info, info.nch);
        let d = design(fs, fs / (2.0 * r as f64), &opt, &lim).map_err(|e| CliError { code: 2, msg: e.0 })?;
        println!("R {} cshift {} npairs {} oshift {}", d.r, d.cshift, d.npairs, d.oshift);
        for h in &d.h {
            println!("{h}");
        }
        return Ok(());
    }

    let mut chans: Vec<Chan> = Vec::new();
    for s in &a.chan {
        let (c, off, rate, src) = parse_chan(s)?;
        chans.retain(|x| x.c != c);
        chans.push(Chan {
            c,
            src,
            off,
            rate,
            d: None,
            out: Out::None,
            rp: 0,
            total: 0,
            lost: 0,
            last_total: 0,
            ring_off: 0,
            size: 0,
        });
    }
    chans.sort_by_key(|c| c.c);
    if chans.is_empty() {
        return usage("usage: plutosat nbiq [-o TARGET] [-f s16|cf32] [-g GAIN] [-F FS] [-n SEC] [-q] -c CH:OFFSET:RATE[:rx1] [-c ...]\n       plutosat nbiq -D R [-F FS]");
    }

    let fs = match a.fs.or_else(|| Ad9361::open().ok().and_then(|ad| ad.rx_sample_rate().ok())) {
        Some(f) if f > 0.0 => f,
        _ => return fail("cannot read the ADC rate from ad9361-phy, use -F"),
    };

    let dev = CoreDev::open(&reg::CORE)?;
    let info = read_info(&dev);
    if info.nch == 0 || info.nch > reg::ch::COUNT {
        return fail(format!(
            "nbiq: core reports {} channels, the register map has {} (version {:08x})",
            info.nch,
            reg::ch::COUNT,
            dev.version()
        ));
    }
    if let Some(c) = chans.iter().find(|c| c.c >= info.nch) {
        return usage(format!("channel {}: this core has channels 0..{}", c.c, info.nch - 1));
    }
    let lim = limits(&info, chans.len());
    let mut load = 0.0;
    for ch in chans.iter_mut() {
        let d = design(fs, ch.rate, &opt, &lim).map_err(|_| CliError {
            code: 1,
            msg: format!(
                "channel {}: rate {:.0} is not fs/(2R), R = {}..{} (fs {fs:.0})",
                ch.c, ch.rate, lim.r_min, lim.r_max
            ),
        })?;
        if ch.off.abs() > fs / 2.0 {
            return fail(format!("channel {}: offset beyond +-fs/2", ch.c));
        }
        load += d.fout * (d.npairs + 1) as f64;
        ch.d = Some(d);
    }
    // TODO(plutosat-dsp): the full FIR engine check of nbiq.py fir_check()
    // (job FIFO and sample buffer bounds of the 2.x core); only the load here.
    let max_load = if info.major >= 2 { FIR_LOAD * (1.0 + 1e-12) } else { 0.95e8 };
    if load > max_load {
        return fail(format!("FIR engine overloaded: load {:.0}% of the clock", load / CLK_HZ * 100.0));
    }

    let bufmap: UioMap = dev.map("ring")?;
    let bsz = bufmap.size();
    let bphys = bufmap.phys();
    let ring = DmaBuf::new(bufmap, bphys);
    // ring layout
    let layout: Vec<(usize, u32)> = if info.major >= 2 {
        let mut q = 4096usize;
        while q * 16 <= bsz {
            q *= 2;
        }
        if q * 8 > bsz {
            return fail(format!("nbiq: ring buffer of {bsz} bytes too small"));
        }
        (0..info.nch).map(|c| (c * q, if c < 4 { q as u32 } else { 4 * q as u32 })).collect()
    } else {
        let mut size = 1usize;
        while size * 2 <= bsz / info.nch {
            size *= 2;
        }
        (0..info.nch).map(|c| (c * size, size as u32)).collect()
    };

    // outputs
    let nch = chans.len();
    for ch in chans.iter_mut() {
        ch.out = if let Some(t) = a.target.strip_prefix("udp:") {
            let Some(pc) = t.rfind(':') else { return usage("bad udp:HOST:PORT") };
            let port: u32 = t[pc + 1..].parse().map_err(|_| CliError { code: 2, msg: "bad UDP port".into() })?;
            let (s, to) = udp_to(&format!("{}:{}", &t[..pc], port + ch.c as u32))?;
            Out::Udp(s, to)
        } else if a.target == "-" {
            if nch > 1 {
                return fail("stdout takes one channel");
            }
            Out::Fd(open_out("-")?)
        } else {
            let name = a.target.replace("%d", &ch.c.to_string());
            Out::Fd(open_out(&name)?)
        };
    }

    // program and start
    let arr = reg::ch::ARRAY;
    for c in 0..info.nch {
        dev.regs.wr_at(arr, c, reg::ch::CTRL, 0);
    }
    for ch in chans.iter_mut() {
        let d = ch.d.as_ref().unwrap();
        let c = ch.c;
        dev.regs.wr_at(arr, c, reg::ch::FINC, finc_for(ch.off, fs));
        dev.regs.wr_at(arr, c, reg::ch::CIC, reg::ch::cic::R.val(d.r) | reg::ch::cic::CSHIFT.val(d.cshift));
        dev.regs.wr_at(arr, c, reg::ch::FIR, reg::ch::fir::NPAIRS.val(d.npairs as u32) | reg::ch::fir::OSHIFT.val(d.oshift));
        let (off, size) = layout[c];
        dev.regs.wr_at(arr, c, reg::ch::RING_BASE, (bphys + off as u64) as u32);
        dev.regs.wr_at(arr, c, reg::ch::RING_MASK, size - 1);
        for (i, h) in d.h.iter().enumerate() {
            dev.regs.wr_window(reg::COEF, c, i, *h);
        }
        ch.ring_off = off;
        ch.size = size;
        if !a.quiet {
            eprintln!(
                "ch{c}: rx{} {:+.0} Hz, {:.3} kSPS (R {}, {} taps), ring {} KB",
                ch.src,
                ch.off,
                d.fout / 1e3,
                d.r,
                2 * d.npairs,
                size >> 10
            );
        }
    }
    dev.wr(reg::IRQ_PERIOD, 1_000_000); // 10 ms
    dev.wr(reg::IRQ_STATUS, 1);
    dev.wr(reg::CTRL, reg::ctrl::IRQ_EN.val(1));
    for ch in &chans {
        dev.regs.wr_at(arr, ch.c, reg::ch::CTRL, reg::ch::ctrl::EN.val(1) | reg::ch::ctrl::SRC.val(ch.src));
    }

    stop::install_handlers();
    stop::stop_on_sigpipe();
    let t0 = now();
    let mut tl = t0;
    let mut tmp = vec![0u8; 16384];
    let mut result = Ok(());
    'run: while !stop::stopped() {
        dev.uio.irq_enable()?;
        // a timeout (no interrupt in 500 ms) just reads the rings anyway
        dev.uio.wait_irq(Some(Duration::from_millis(500)))?;
        if stop::stopped() {
            break;
        }
        dev.wr(reg::IRQ_STATUS, 1);
        for ch in chans.iter_mut() {
            let wp = dev.regs.rd_at(arr, ch.c, reg::ch::WPTR);
            let mut n = wp.wrapping_sub(ch.rp);
            if n > ch.size - 4096 {
                // overrun: skip to half a ring behind
                let keep = ch.size / 2;
                ch.lost += ((n - keep) / 4) as u64;
                ch.rp = wp.wrapping_sub(keep);
                n = keep;
            }
            while n > 0 {
                let o = ch.rp & (ch.size - 1);
                let k = n.min(ch.size - o).min(tmp.len() as u32);
                // copy out of the uncached ring with aligned words first
                ring.copy_out(ch.ring_off + o as usize, &mut tmp[..k as usize]);
                if let Err(e) = emit(ch, cf32, &tmp[..k as usize]) {
                    result = Err(e);
                    break 'run;
                }
                ch.rp = ch.rp.wrapping_add(k);
                ch.total += (k / 4) as u64;
                n -= k;
            }
        }
        let tn = now();
        let dt = tn - tl;
        if dt >= 1.0 {
            if !a.quiet {
                let mut line = String::new();
                for ch in chans.iter_mut() {
                    let dr = dev.regs.rd_at(arr, ch.c, reg::ch::DROPS);
                    line += &format!(
                        "ch{} {:7.1} kS/s lost {} drop {}/{}  ",
                        ch.c,
                        (ch.total - ch.last_total) as f64 / dt / 1e3,
                        ch.lost,
                        reg::ch::drops::FIR.get(dr),
                        reg::ch::drops::STAGING.get(dr)
                    );
                    ch.last_total = ch.total;
                }
                eprint!("{line}\r");
            }
            tl = tn;
        }
        if let Some(s) = a.secs.filter(|s| *s > 0.0) {
            if tn - t0 >= s {
                break;
            }
        }
    }
    for c in 0..info.nch {
        dev.regs.wr_at(arr, c, reg::ch::CTRL, 0);
    }
    dev.wr(reg::CTRL, 0);
    if !a.quiet {
        eprintln!();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_spec() {
        assert_eq!(parse_chan("2:-3k:48k:rx1").unwrap(), (2, -3000.0, 48000.0, 1));
        assert_eq!(parse_chan("0:100000:1M").unwrap(), (0, 1e5, 1e6, 0));
        assert!(parse_chan("0:1k").is_err());
    }

    #[test]
    fn budget_by_version() {
        let v1 = Info { nch: 4, npairs_max: 127, r_max: 64, major: 1 };
        let v2 = Info { nch: 5, npairs_max: 127, r_max: 128, major: 2 };
        assert_eq!(limits(&v1, 1).fir_budget, FIR_LOAD / 4.0);
        assert_eq!(limits(&v2, 2).fir_budget, FIR_LOAD / 2.0);
    }
}
