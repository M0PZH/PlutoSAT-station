//! `plutosat rx`: run the PL DVB-S2 receiver (port of dvbs2/sw/dvbs2_rx.c).
//!
//!   AD9363 channel 0 -> DDC -> demodulator -> LDPC/BCH -> axi_dmac (one
//!   packet per BBFRAME) -> DMA buffer -> BBFRAME de-adaptation -> TS

use crate::common::*;
use plutosat_dsp::dvbs2::rx::{
    status_line, AdcRate, BerMeter, FrameTracker, PacketHeader, PlsAction, PlsDetector, PlsRegs, PlsStatus, RxParams, RxSetup, RxStatus,
    StatusRegs, FS_STATES, VERSION_PLS,
};
use plutosat_dsp::modcod::Modcod;
use plutosat_dsp::TS_LEN;
use plutosat_hw::{stop, Ad9361, AxiDmac, CoreDev, DmaBuf, GainMode, RegIo, RxRing, UioMap};
use plutosat_regs::dvbs2_rx as reg;
use std::io::Write;
use std::os::fd::AsRawFd;

const NSLOTS: usize = 64;
const PKT_BYTES: usize = reg::PKT_BYTES as usize;

#[derive(clap::Args, Clone, Debug)]
pub struct RxArgs {
    /// symbol rate, S/s
    #[arg(short = 's', long = "sym-rate", default_value = "500000", value_parser = parse_hz)]
    pub sym_rate: f64,
    /// ADC sample rate, Hz (default 12e6, the system's fixed rate):
    /// decimation = rate / (2 x sym-rate), which must be (within 100 ppm) an
    /// integer the DDC supports (1..32, larger ones with its CIC, e.g. 180 =
    /// 6 x 30 for 33.33 kS/s); 'auto': the lowest rate >= 2.1 MS/s with a
    /// supported decimation
    #[arg(short = 'F', long = "adc-rate", value_parser = parse_adc_rate)]
    pub adc_rate: Option<AdcRate>,
    /// ADC samples per 2 symbols instead (ADC rate 2 x sym-rate x N)
    #[arg(short = 'd', long)]
    pub decim: Option<u32>,
    /// qpsk1/4 .. qpsk9/10
    #[arg(short = 'm', long, default_value = "qpsk1/2")]
    pub modcod: Modcod,
    /// frames have pilots
    #[arg(short = 'p', long)]
    pub pilots: bool,
    /// roll-off 0.35, 0.25 or 0.20
    #[arg(short = 'r', long, default_value = "0.35")]
    pub rolloff: f64,
    /// PL scrambling Gold code
    #[arg(short = 'g', long, default_value = "0", value_parser = parse_u32)]
    pub gold: u32,
    /// RX LO frequency, Hz
    #[arg(short = 'f', long, value_parser = parse_hz)]
    pub freq: Option<f64>,
    /// signal offset from the LO, removed by the DDC NCO, Hz
    #[arg(short = 'o', long, default_value = "0", allow_hyphen_values = true, value_parser = parse_hz)]
    pub offset: f64,
    /// manual RX gain, dB (default: slow_attack AGC)
    #[arg(short = 'G', long, allow_hyphen_values = true)]
    pub gain: Option<f64>,
    /// DDC gain 2^N, 0..8
    #[arg(short = 'S', long = "ddc-gain", default_value = "4")]
    pub ddc_gain: u32,
    /// LDPC iterations
    #[arg(short = 'I', long, default_value = "30")]
    pub iterations: u32,
    /// send TS over UDP to host:port
    #[arg(short = 'u', long, default_value = "127.0.0.1:1234")]
    pub udp: String,
    /// write TS to FILE ('-': stdout) instead of UDP
    #[arg(short = 'O', long)]
    pub output: Option<String>,
    /// no status line
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// leave the AD9363 alone
    #[arg(short = 'n', long = "no-iio")]
    pub no_iio: bool,
    /// write 1024 symbols ("I Q" lines) to FILE every second
    #[arg(short = 'C', long)]
    pub constellation: Option<String>,
    /// ... the timing loop output instead of the carrier output
    #[arg(long = "constellation-raw")]
    pub constellation_raw: bool,
    /// print the filter coefficients and exit
    #[arg(long = "dump-coefs")]
    pub dump_coefs: bool,
    /// detect the MODCOD and pilots from the PLHEADERs: start with -m/-p,
    /// reconfigure to what the decodes say (or the other pilots after 10
    /// frames without), print them (stdout: "MODCOD name pilots short
    /// offset_hz") and exit 0 after --detect-count equal decodes of the
    /// configured one, exit 1 after --detect-timeout (core >= 1.2)
    #[arg(long)]
    pub detect: bool,
    /// equal decodes in a row
    #[arg(long = "detect-count", default_value = "3", value_parser = clap::value_parser!(u32).range(1..))]
    pub detect_count: u32,
    /// seconds
    #[arg(long = "detect-timeout", default_value = "30")]
    pub detect_timeout: f64,
    /// PLS decoder frequency hypotheses -H..H x 0.004 cycles/symbol (core
    /// default 32; 2H + 2 hypotheses x ~14 us must fit in a dummy frame)
    #[arg(long = "pls-grid")]
    pub pls_grid: Option<u32>,
}

/// `-F`: a rate in Hz (k/M suffix allowed) or "auto".
fn parse_adc_rate(s: &str) -> Result<AdcRate, String> {
    if s == "auto" {
        Ok(AdcRate::Auto)
    } else {
        parse_hz(s).map(AdcRate::Hz)
    }
}

impl RxArgs {
    pub fn params(&self) -> RxParams {
        RxParams {
            sym_rate: self.sym_rate,
            adc_rate: self.adc_rate.unwrap_or(AdcRate::System),
            decim: self.decim,
            modcod: self.modcod,
            pilots: self.pilots,
            rolloff: self.rolloff,
            gold: self.gold,
            offset_hz: self.offset,
            ddc_gain: self.ddc_gain,
            iterations: self.iterations,
            requested_rate: None,
            pls_grid: self.pls_grid,
        }
    }
}

/// AD9363 receive side: ADC rate, RF bandwidth, LO, gain.
pub fn setup_iio(s: &RxSetup, freq: Option<f64>, gain: Option<f64>) -> Res<()> {
    let ad = Ad9361::open()?;
    warn_on(ad.set_rx_sample_rate(s.fs), "in_voltage_sampling_frequency");
    // at the system rate (12 MS/s) the analog filter is shared with nbiq and
    // the spectrum core: leave it; narrow it only for a rate chosen for this
    // receiver (-F, -d)
    if let Some(bw) = s.rf_bandwidth {
        warn_on(ad.set_rx_rf_bandwidth(bw), "in_voltage_rf_bandwidth");
    }
    if let Some(f) = freq.filter(|f| *f > 0.0) {
        warn_on(ad.set_rx_lo(f), "out_altvoltage0_RX_LO_frequency");
    }
    match gain {
        None => warn_on(ad.set_gain_mode(0, GainMode::SlowAttack), "in_voltage0_gain_control_mode"),
        Some(g) => {
            warn_on(ad.set_gain_mode(0, GainMode::Manual), "in_voltage0_gain_control_mode");
            warn_on(ad.set_rx_gain(0, g), "in_voltage0_hardwaregain");
        }
    }
    Ok(())
}

/// Called by [`Rx::run`] while idle, with the status once a second; false stops.
pub type Tick<'a> = dyn FnMut(&Rx, Option<(&RxStatus, String)>) -> bool + 'a;

/// The opened receiver.
pub struct Rx {
    pub dev: CoreDev,
    pub setup: RxSetup,
    pub params: RxParams,
    ring: RxRing<UioMap, UioMap>,
}

/// Result of a run.
pub struct RxSummary {
    pub ts_packets: u64,
    pub frames: u64,
    pub bad: u64,
    pub lost: u64,
    pub crc_errors: u64,
}

impl RxSummary {
    pub fn line(&self) -> String {
        format!(
            "{} TS packets, {} BBFRAMEs, {} bad/failed, {} lost, {} CRC errors",
            self.ts_packets, self.frames, self.bad, self.lost, self.crc_errors
        )
    }
}

impl Rx {
    pub fn open(p: RxParams, s: RxSetup) -> Res<Rx> {
        let dev = CoreDev::open(&reg::CORE)?;
        let dmac = dev.map("dmac")?;
        let bufmap = dev.map("buffer")?;
        if bufmap.size() < NSLOTS * PKT_BYTES {
            return fail(format!("DMA buffer too small ({})", bufmap.size()));
        }
        let phys = bufmap.phys();
        // decimations with the CIC need core version >= 1.1 (DDC_CIC)
        s.check_version(dev.version()).map_err(|e| CliError { code: 1, msg: e.0 })?;
        let ring = RxRing::new(AxiDmac::new(dmac), DmaBuf::new(bufmap, phys), PKT_BYTES, NSLOTS)?;
        Ok(Rx { dev, setup: s, params: p, ring })
    }

    /// Load the configuration and start the core and the DMA.
    pub fn start(&mut self) {
        let (d, s) = (&self.dev, &self.setup);
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        sleep_s(10e-6);
        d.wr(reg::MODCOD, s.modcod_reg);
        d.wr(reg::GOLD_XA, s.gold_xa);
        d.wr(reg::GOLD_XB, s.gold_xb);
        d.wr(reg::DDC_FINC, s.ddc_finc);
        d.wr(reg::DDC_CFG, s.ddc_cfg);
        if RxSetup::has_cic_register(d.version()) {
            d.wr(reg::DDC_CIC, s.ddc_cic);
        }
        d.wr(reg::DDC_COEF_ADDR, 0);
        for w in &s.ddc_words {
            d.wr(reg::DDC_COEF_DATA, reg::ddc_coef_data::DATA.val(*w));
        }
        d.wr(reg::RRC_COEF_ADDR, 0);
        for w in &s.rrc_words {
            d.wr(reg::RRC_COEF_DATA, reg::rrc_coef_data::DATA.val(*w));
        }
        d.wr(reg::TIMING_GAINS, s.timing_gains);
        d.wr(reg::FS_THRESH, s.fs_thresh);
        d.wr(reg::PLL_KP, s.pll_kp);
        d.wr(reg::PLL_KI, s.pll_ki);
        d.wr(reg::LDPC_MAX_IT, s.ldpc_max_it);
        if let (Some(v), true) = (s.pls_cfg, RxSetup::has_pls(d.version())) {
            d.wr(reg::PLS_CFG, v);
        }
        self.ring.dmac.start();
        // soft reset again so the core starts with the new configuration
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        sleep_s(10e-6);
        d.wr(reg::CTRL, reg::ctrl::ENABLE.val(1));
    }

    pub fn status_regs(&self) -> StatusRegs {
        let d = &self.dev;
        StatusRegs {
            fs_state: d.rd(reg::FS_STATE),
            fs_found: d.rd(reg::FS_FOUND),
            fs_flywheel: d.rd(reg::FS_FLYWHEEL),
            fs_lost: d.rd(reg::FS_LOST),
            freq: d.rd(reg::FREQ),
            amp: d.rd(reg::AMP),
            energy: d.rd(reg::ENERGY),
            agc_gain: d.rd(reg::AGC_GAIN),
            frames: d.rd(reg::FRAMES),
            ldpc_frames: d.rd(reg::LDPC_FRAMES),
            ldpc_failed: d.rd(reg::LDPC_FAILED),
            pkt_dropped: d.rd(reg::PKT_DROPPED),
            carrier_acq: d.rd(reg::CARRIER_ACQ),
            carrier_retype: d.rd(reg::CARRIER_RETYPE),
            bch: d.rd(reg::BCH),
            raw_err: d.rd(reg::RAW_ERR),
            raw_bits: d.rd(reg::RAW_BITS),
            bch_biterr: d.rd(reg::BCH_BITERR),
            in_ovf: d.rd(reg::IN_OVERFLOWS),
            ddc_dropped: d.rd(reg::DDC_DROPPED),
            pls: RxSetup::has_pls(d.version()).then(|| PlsRegs {
                last: d.rd(reg::PLS_LAST),
                data: d.rd(reg::PLS_DATA),
                freq: d.rd(reg::PLS_FREQ),
                best: d.rd(reg::PLS_BEST),
                second: d.rd(reg::PLS_SECOND),
                diff: d.rd(reg::PLS_DIFF),
                seen: d.rd(reg::PLS_SEEN),
                skipped: d.rd(reg::PLS_SKIPPED),
            }),
        }
    }

    /// Configure the core to another MODCOD / pilots (MODCOD register, soft
    /// reset; dvbs2-rx's configure()).
    fn configure(&self, modcod: Modcod, pilots: bool) {
        let d = &self.dev;
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        sleep_s(10e-6);
        d.wr(reg::MODCOD, modcod.modcod() | (pilots as u32) << 8);
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        sleep_s(10e-6);
        d.wr(reg::CTRL, reg::ctrl::ENABLE.val(1));
    }

    /// `--detect` (dvbs2-rx's detect(), [`PlsDetector`]): start with -m/-p,
    /// reconfigure the core to what the PLS decodes say (or the other pilots
    /// after 10 frames without a decode of the configured code), stop after
    /// `count` equal decodes of the configured code; print it on stdout
    /// ("MODCOD name pilots short offset_hz"). Exit code 1 on a timeout.
    pub fn detect(&self, count: u32, timeout: f64) -> Res<()> {
        let d = &self.dev;
        let (m0, p0) = (self.params.modcod, self.params.pilots);
        let t0 = now();
        let mut det = PlsDetector::new(count, self.setup.sym_rate, timeout, m0, p0, d.rd(reg::PLS_DATA), 0.0);
        let pil = |p: bool| if p { " pilots" } else { "" };
        eprintln!("plutosat rx: detecting ({count} equal PLS decodes, {timeout:.0} s), {m0}{}", pil(p0));
        let mut found = None;
        while !stop::stopped() {
            let s = det.update(d.rd(reg::PLS_DATA), now() - t0);
            if let Some((c, n)) = s.decode {
                eprintln!("PLS {}{}{} ({n})", c.name(), pil(c.pilots), if c.short { " short" } else { "" });
            }
            match s.action {
                Some(PlsAction::Detected(c)) => {
                    found = Some(c);
                    break;
                }
                Some(PlsAction::Timeout) => break,
                Some(PlsAction::Configure { modcod, pilots }) => {
                    eprintln!("plutosat rx: trying {modcod}{}", pil(pilots));
                    self.configure(modcod, pilots);
                    if det.configured(d.rd(reg::PLS_DATA), now() - t0).is_some() {
                        break;
                    }
                }
                None => {}
            }
            sleep_s(2e-3);
        }
        let Some(code) = found else {
            return Err(CliError {
                code: 1,
                msg: format!(
                    "no MODCOD detected ({} configurations, now {}{}: fs {}, {} PLS decodes, {} confident data decodes)",
                    det.configurations(),
                    det.modcod(),
                    pil(det.pilots()),
                    FS_STATES[(d.rd(reg::FS_STATE) & 3) as usize],
                    d.rd(reg::PLS_LAST) >> 16,
                    d.rd(reg::PLS_DATA) >> 16
                ),
            });
        };
        let r = self.status_regs();
        let st = RxStatus::decode(&r, self.setup.sym_rate);
        let pls = st.pls.unwrap_or_else(|| PlsStatus::decode(&PlsRegs::default(), self.setup.sym_rate));
        // dvbs2-rx: -o plus the carrier's estimate if the last decode used
        // it, else the decoder's hypothesis (if confident)
        let off = self.params.offset_hz + pls.signal_freq_hz(st.freq_hz).unwrap_or(0.0);
        eprintln!(
            "plutosat rx: detected {}{}{}, signal at {:+.0} Hz from the LO ({:.1} s)",
            code.name(),
            pil(code.pilots),
            if code.short { " short frames (not supported)" } else { "" },
            off,
            now() - t0
        );
        println!("{} {} {} {} {:.0}", code.modcod, code.name(), code.pilots as u32, code.short as u32, off);
        Ok(())
    }

    /// Constellation snapshot: write the captured symbols to `path` if a
    /// capture is complete, then arm again.
    pub fn snapshot(&self, path: &str, raw: bool) {
        let d = &self.dev;
        let st = d.rd(reg::SNAP_CTRL);
        let (busy, done) = (reg::snap_ctrl::BUSY.get(st), reg::snap_ctrl::DONE.get(st));
        if busy == 0 && done == 1 {
            if let Ok(mut f) = std::fs::File::create(path) {
                d.wr(reg::SNAP_ADDR, 0);
                let mut s = String::with_capacity(16 * reg::SNAP_SYMBOLS as usize);
                for _ in 0..reg::SNAP_SYMBOLS {
                    let v = d.rd(reg::SNAP_DATA);
                    s += &format!("{} {}\n", reg::snap_data::I.get_signed(v), reg::snap_data::Q.get_signed(v));
                }
                let _ = f.write_all(s.as_bytes());
            }
        }
        if reg::snap_ctrl::BUSY.get(d.rd(reg::SNAP_CTRL)) == 0 {
            d.wr(reg::SNAP_CTRL, reg::snap_ctrl::ARM.val(1) | reg::snap_ctrl::SOURCE.val(raw as u32));
        }
    }

    /// The receive loop of dvbs2-rx. `sink` gets each frame's TS packets
    /// (whole packets, flushed per frame); `tick` is called about every
    /// 2 ms while no packet is waiting, with the status once a second
    /// (Some) and returns false to stop.
    pub fn run(&mut self, sink: &mut dyn FnMut(&[u8]), tick: &mut Tick) -> Res<RxSummary> {
        let (modcod, pilots) = (self.params.modcod, self.params.pilots);
        let mut t = FrameTracker::new(modcod);
        let mut ber = BerMeter::default();
        let mut pkt = vec![0u8; PKT_BYTES];
        let mut out: Vec<u8> = Vec::with_capacity(7 * TS_LEN);
        let mut last = now();
        loop {
            self.ring.fill()?;
            if let Some(off) = self.ring.poll() {
                // the buffer is uncached device memory: copy the packet out
                // with aligned words (DmaBuf), then work on the copy
                let h = PacketHeader::from_u64(self.ring.buf.read_u64(off));
                let n = h.copy_bytes();
                self.ring.buf.copy_out(off, &mut pkt[..n]);
                t.packet(&pkt[..n], |p| {
                    out.extend_from_slice(p);
                    if out.len() == 7 * TS_LEN {
                        sink(&out);
                        out.clear();
                    }
                });
                if !out.is_empty() {
                    sink(&out);
                    out.clear();
                }
                self.ring.release()?;
                continue;
            }
            sleep_s(2e-3);
            let tn = now();
            let st = if tn - last >= 1.0 {
                last = tn;
                let r = self.status_regs();
                let s = RxStatus::decode(&r, self.setup.sym_rate);
                let b = ber.update(&r);
                let line = status_line(modcod, pilots, &s, b, t.ts_packets, t.deframer.stats.crc_errors, t.bad);
                Some((s, line))
            } else {
                None
            };
            if !tick(self, st.as_ref().map(|(s, l)| (s, l.clone()))) {
                break;
            }
        }
        Ok(RxSummary {
            ts_packets: t.ts_packets,
            frames: t.deframer.stats.frames,
            bad: t.bad,
            lost: t.lost,
            crc_errors: t.deframer.stats.crc_errors,
        })
    }

    pub fn stop(&self) {
        self.dev.wr(reg::CTRL, 0);
        self.ring.dmac.stop();
    }
}

impl Drop for Rx {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn banner(p: &RxParams, s: &RxSetup) -> String {
    format!(
        "{}{}, {:.0} S/s, ADC {:.0} S/s (decimation {} = CIC {} x FIR {}, {} taps), roll-off {:.2}, Gold {}, offset {:.0} Hz",
        p.modcod,
        if p.pilots { " pilots" } else { "" },
        s.sym_rate,
        s.fs,
        s.decim,
        s.cic_r,
        s.fir_d,
        s.ddc_coefs.len(),
        p.rolloff,
        p.gold,
        p.offset_hz
    )
}

pub fn main(a: RxArgs) -> Res<()> {
    let p = a.params();
    let s = p.setup().map_err(|e| CliError { code: 2, msg: e.0 })?;
    if a.dump_coefs {
        print!("{}", s.dump_coefs());
        return Ok(());
    }
    let mut rx = Rx::open(p.clone(), s.clone())?;
    let version = rx.dev.version();
    if (a.detect || a.pls_grid.is_some()) && !RxSetup::has_pls(version) {
        return Err(CliError {
            code: 1,
            msg: format!(
                "--detect / --pls-grid need the PLS decoder (core version {version:08x} < {VERSION_PLS:08x}: old bitstream)"
            ),
        });
    }
    if !a.no_iio {
        setup_iio(&s, a.freq, a.gain)?;
    }
    rx.start();
    if a.detect {
        stop::install_handlers();
        let r = rx.detect(a.detect_count, a.detect_timeout);
        rx.stop();
        return r;
    }

    // output
    enum Out {
        File(std::fs::File),
        Udp(std::net::UdpSocket, std::net::SocketAddr),
    }
    let out = match &a.output {
        Some(path) => Out::File(open_out(path)?),
        None => {
            let (s, to) = udp_to(&a.udp)?;
            Out::Udp(s, to)
        }
    };
    stop::install_handlers();
    stop::ignore_sigpipe();
    eprintln!("plutosat rx: {}", banner(&p, &s));
    let mut sink = |b: &[u8]| match &out {
        Out::File(f) => {
            if write_all_fd(f.as_raw_fd(), b).is_err() {
                stop::request_stop();
            }
        }
        Out::Udp(sock, to) => {
            let _ = sock.send_to(b, to);
        }
    };
    let quiet = a.quiet;
    let constel = a.constellation.clone();
    let raw = a.constellation_raw;
    let mut last_snap = 0u64;
    let mut tick = |rx: &Rx, st: Option<(&RxStatus, String)>| {
        if let (false, Some((_, line))) = (quiet, &st) {
            status(line);
        }
        if let Some(c) = &constel {
            let sec = now() as u64;
            if sec != last_snap {
                rx.snapshot(c, raw);
                last_snap = sec;
            }
        }
        !stop::stopped()
    };
    let sum = rx.run(&mut sink, &mut tick)?;
    if !a.quiet {
        eprintln!();
    }
    eprintln!("plutosat rx: {}", sum.line());
    rx.stop();
    Ok(())
}
