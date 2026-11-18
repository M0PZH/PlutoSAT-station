//! `plutosat tx`: feed the PL DVB-S2 transmitter (port of dvbs2/sw/dvbs2_tx.c).
//!
//!   TS (UDP, file/stdin or the built-in PRBS generator) -> BBFRAMEs ->
//!   DMA buffer -> axi_dmac -> dvbs2_tx core -> AD9363 channel 0

use crate::common::*;
use plutosat_dsp::bbframe::BbFramer;
use plutosat_dsp::dvbs2::tx::{dma_frame, TxParams, TxSetup};
use plutosat_dsp::modcod::Modcod;
use plutosat_dsp::ts_prbs::Generator;
use plutosat_dsp::TS_LEN;
use plutosat_hw::{stop, Ad9361, AxiDmac, CoreDev, DacSource, DmaBuf, RegIo, TxRing};
use plutosat_regs::dvbs2_tx as reg;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};

const SLOT_BYTES: usize = 8192;
const NSLOTS: usize = 16;
/// Air time of BBFRAMEs that have not started on air beyond which the next
/// one waits (at least 2 frames), as dvbs2-tx: at low symbol rates a frame
/// lasts up to ~1 s and the DMA and core buffers alone would hold seconds.
pub const QUEUE_S: f64 = 0.5;

/// PLFRAME duration, s.
pub fn frame_s(p: &TxParams, s: &TxSetup) -> f64 {
    p.modcod.plframe_symbols(p.pilots) as f64 / s.sym_rate
}

/// BBFRAMEs queued ahead of the one on air (dvbs2-tx's max_queued).
pub fn max_queued(p: &TxParams, s: &TxSetup) -> u32 {
    ((QUEUE_S / frame_s(p, s)).ceil() as u32).max(2)
}

/// UDP receive buffer: about 1 s of channel capacity, 8 kB .. 4 MB (data
/// arriving faster than the channel carries is dropped by the kernel
/// instead of piling up latency).
pub fn udp_rcvbuf(p: &TxParams, s: &TxSetup) -> usize {
    let cap = plutosat_dsp::modcod::ts_bitrate(p.modcod, p.pilots, s.sym_rate) / 8.0;
    cap.clamp(8192.0, (4 << 20) as f64) as usize
}

#[derive(clap::Args, Clone, Debug)]
pub struct TxArgs {
    /// symbol rate in S/s: fs/SR an integer (to 100 ppm), 2..64, or P x R with
    /// P <= 64, R 2..32 (the TX CIC: e.g. 96, 182, 360)
    #[arg(short = 's', long = "sym-rate", default_value = "500000", value_parser = parse_hz)]
    pub sym_rate: f64,
    /// AD9363 sample rate
    #[arg(short = 'F', long = "fs", default_value = "12000000", value_parser = parse_hz)]
    pub fs: f64,
    /// qpsk1/4 .. qpsk9/10, 8psk3/5 .. 8psk9/10 (8PSK: core >= 1.2 / 2.1)
    #[arg(short = 'm', long, default_value = "qpsk1/2")]
    pub modcod: Modcod,
    /// pilots on
    #[arg(short = 'p', long)]
    pub pilots: bool,
    /// short FECFRAMEs (16200 bits; no 9/10; core >= 1.2)
    #[arg(short = 'S', long)]
    pub short: bool,
    /// roll-off 0.35, 0.25 or 0.20
    #[arg(short = 'r', long, default_value = "0.35")]
    pub rolloff: f64,
    /// PL scrambling Gold code
    #[arg(short = 'g', long, default_value = "0", value_parser = parse_u32)]
    pub gold: u32,
    /// digital frequency offset (NCO), Hz
    #[arg(short = 'o', long, default_value = "0", allow_hyphen_values = true, value_parser = parse_hz)]
    pub offset: f64,
    /// TX LO frequency (default: leave unchanged)
    #[arg(short = 'f', long, value_parser = parse_hz)]
    pub freq: Option<f64>,
    /// TX attenuation in dB (default: leave unchanged)
    #[arg(short = 'a', long)]
    pub atten: Option<f64>,
    /// read TS from this UDP port
    #[arg(short = 'u', long, default_value = "1234")]
    pub udp: u16,
    /// read TS from FILE ('-' = stdin, 'prbs' = built-in ts-prbs generator) instead of UDP
    #[arg(short = 'i', long)]
    pub input: Option<String>,
    /// send a partly filled BBFRAME after MS without data
    #[arg(short = 't', long = "flush-ms", default_value = "100")]
    pub flush_ms: u64,
    /// do not touch the AD9363 / DAC data source
    #[arg(short = 'n', long = "no-iio")]
    pub no_iio: bool,
    /// carrier only: an unmodulated test tone at --offset, or at OFFSET_HZ if
    /// given (needs a non-zero offset; no TS input, no DMA; a negative
    /// OFFSET_HZ as a plain number, e.g. -T -1248500)
    #[arg(short = 'T', long, num_args = 0..=1, value_name = "OFFSET_HZ", allow_negative_numbers = true, value_parser = parse_hz)]
    pub tone: Option<Option<f64>>,
    /// print the shaping setup and exit (no hardware access): 'P R CIC_SHIFT',
    /// the P x 16 taps in COEF_DATA order, 'GOLD_XA GOLD_XB', NCO_FINC
    #[arg(long = "dump-coefs")]
    pub dump_coefs: bool,
}

/// TS input: a file descriptor (file, stdin, UDP socket) or the generator.
pub enum TsSource {
    Fd { fd: RawFd, udp: bool, _keep: Option<Box<dyn AsRawFd + Send>> },
    Gen(Generator),
}

pub struct TsIn {
    src: TsSource,
    buf: Vec<u8>,
    len: usize,
    pos: usize,
    pub eof: bool,
}

impl TsIn {
    pub fn new(src: TsSource) -> TsIn {
        TsIn { src, buf: vec![0; 65536], len: 0, pos: 0, eof: false }
    }

    /// ts_fill(): wait up to `timeout_ms` for input; true if data came.
    pub fn fill(&mut self, timeout_ms: i32) -> bool {
        if self.eof {
            return false;
        }
        if let TsSource::Fd { fd, .. } = &self.src {
            if !poll_in(*fd, timeout_ms) {
                return false;
            }
        }
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.len, 0);
            self.len -= self.pos;
            self.pos = 0;
        }
        let room = self.buf.len() - self.len;
        if room == 0 {
            return false; // full: let the framer drain it first
        }
        let r = match &mut self.src {
            TsSource::Gen(g) => {
                if room < TS_LEN {
                    return false;
                }
                let n = g.fill(&mut self.buf[self.len..]);
                if n == 0 {
                    self.eof = true;
                }
                n as isize
            }
            TsSource::Fd { fd, udp, .. } => {
                let p = self.buf[self.len..].as_mut_ptr() as *mut libc::c_void;
                // SAFETY: reading into the free tail of our buffer
                unsafe {
                    if *udp {
                        libc::recv(*fd, p, room, 0)
                    } else {
                        libc::read(*fd, p, room)
                    }
                }
            }
        };
        if r <= 0 {
            if let TsSource::Fd { udp: false, .. } = self.src {
                if r == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    self.eof = true;
                }
            }
            return false;
        }
        self.len += r as usize;
        true
    }

    /// ts_next(): the next packet, resynchronising on the 0x47 sync byte.
    pub fn next(&mut self, pkt: &mut [u8; TS_LEN]) -> bool {
        while self.len - self.pos >= TS_LEN && self.buf[self.pos] != 0x47 {
            self.pos += 1;
        }
        if self.len - self.pos < TS_LEN {
            return false;
        }
        pkt.copy_from_slice(&self.buf[self.pos..self.pos + TS_LEN]);
        self.pos += TS_LEN;
        true
    }

    pub fn avail(&self) -> usize {
        self.len - self.pos
    }
}

/// Open the input of `-i` / `-u` (`rcvbuf`: the UDP receive buffer).
pub fn open_input(input: Option<&str>, port: u16, rcvbuf: usize) -> Res<TsIn> {
    let src = match input {
        Some("prbs") => TsSource::Gen(Generator::new(None)),
        Some("-") => TsSource::Fd { fd: 0, udp: false, _keep: None },
        Some(path) => {
            let f = std::fs::File::open(path).map_err(|e| CliError { code: 1, msg: format!("{path}: {e}") })?;
            TsSource::Fd { fd: f.as_raw_fd(), udp: false, _keep: Some(Box::new(f)) }
        }
        None => {
            let s = std::net::UdpSocket::bind(("0.0.0.0", port))
                .map_err(|e| CliError { code: 1, msg: format!("udp: {e}") })?;
            let rcvbuf = rcvbuf as libc::c_int;
            // SAFETY: setsockopt with a live int
            unsafe {
                libc::setsockopt(
                    s.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUF,
                    &rcvbuf as *const _ as *const libc::c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
            TsSource::Fd { fd: s.as_raw_fd(), udp: true, _keep: Some(Box::new(s)) }
        }
    };
    Ok(TsIn::new(src))
}

/// The opened transmitter.
pub struct Tx {
    pub dev: CoreDev,
    pub setup: TxSetup,
    pub params: TxParams,
    ring: TxRing<plutosat_hw::UioMap, plutosat_hw::UioMap>,
}

/// Parameter checks of the C tool (exit code 2).
pub fn params(a: &TxArgs) -> Res<(TxParams, TxSetup)> {
    let mut offset = a.offset;
    if let Some(Some(t)) = a.tone {
        offset = t;
    }
    let modcod = a
        .modcod
        .with_short(a.short || a.modcod.short())
        .ok_or_else(|| CliError { code: 2, msg: format!("{} has no short FECFRAME", a.modcod.name()) })?;
    let p = TxParams {
        sym_rate: a.sym_rate,
        fs: a.fs,
        modcod,
        pilots: a.pilots,
        rolloff: a.rolloff,
        gold: a.gold,
        offset_hz: offset,
    };
    let s = p.setup().map_err(|e| CliError { code: 2, msg: e.0 })?;
    Ok((p, s))
}

/// AD9363 side of the transmitter: TX rate, LO, attenuation, DAC data source.
pub fn setup_iio(fs: f64, freq: Option<f64>, atten: Option<f64>) -> Res<()> {
    let ad = Ad9361::open().map_err(|_| CliError { code: 1, msg: "AD9363 IIO devices not found".into() })?;
    if ad.dds.is_none() {
        return fail("AD9363 IIO devices not found");
    }
    warn_on(ad.set_tx_sample_rate(fs), "out_voltage_sampling_frequency");
    if let Some(f) = freq.filter(|f| *f > 0.0) {
        warn_on(ad.set_tx_lo(f), "out_altvoltage1_TX_LO_frequency");
    }
    if let Some(a) = atten.filter(|a| *a >= 0.0) {
        warn_on(ad.set_tx_attenuation(0, a), "out_voltage0_hardwaregain");
    }
    // DAC channel 0 (TX1 I/Q) takes its data from the PL input (DAC_DDS_SEL = 2)
    if ad.set_dac_source(0, DacSource::Dma).and_then(|_| ad.set_dac_source(1, DacSource::Dma)).is_err() {
        eprintln!("warning: cannot select DAC data source via debugfs direct_reg_access");
    }
    Ok(())
}

impl Tx {
    /// Open (and lock) the core and its DMA; refuses a symbol rate that
    /// needs the CIC on a core without it.
    pub fn open(p: TxParams, s: TxSetup) -> Res<Tx> {
        let dev = CoreDev::open(&reg::CORE)?;
        s.check_version(dev.version(), p.fs).map_err(|e| CliError { code: 1, msg: e.0 })?;
        let dmac = dev.map("dmac")?;
        let bufmap = dev.map("buffer")?;
        if bufmap.size() < NSLOTS * SLOT_BYTES {
            return fail(format!("DMA buffer too small ({})", bufmap.size()));
        }
        let phys = bufmap.phys();
        let ring = TxRing::new(AxiDmac::new(dmac), DmaBuf::new(bufmap, phys), SLOT_BYTES, NSLOTS)?;
        Ok(Tx { dev, setup: s, params: p, ring })
    }

    /// Load the configuration; the core runs (framing dummy PLFRAMEs) when
    /// this returns, with the DMA enabled (or sends a carrier only).
    pub fn configure(&mut self, carrier_only: bool) {
        // a previous run may have left transfers queued in the DMA: stop it
        // before the core reset, or their data reaches the fresh core
        // (one length and one header error, a damaged first frame)
        self.ring.dmac.stop();
        let (dev, s, p) = (&self.dev, &self.setup, &self.params);
        dev.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        sleep_s(10e-6);
        dev.wr(reg::SPS, reg::sps::SPS.val(s.rrc_p));
        if TxSetup::has_cic_register(dev.version()) {
            dev.wr(reg::CIC, s.cic_word);
        }
        dev.wr(reg::GOLD_XA, s.gold_xa);
        dev.wr(reg::GOLD_XB, s.gold_xb);
        dev.wr(reg::NCO_FINC, s.nco_finc);
        dev.wr(reg::COEF_ADDR, 0);
        for w in &s.coef_words {
            dev.wr(reg::COEF_DATA, reg::coef_data::DATA.val(*w));
        }
        let ctrl = reg::ctrl::ENABLE.val(1)
            | reg::ctrl::DAC_SEL.val(1)
            | reg::ctrl::NCO_BYPASS.val((p.offset_hz == 0.0) as u32);
        if carrier_only {
            dev.wr(reg::CTRL, ctrl | reg::ctrl::CARRIER_ONLY.val(1));
            if dev.rd(reg::CTRL) & reg::ctrl::CARRIER_ONLY.mask() == 0 {
                eprintln!("warning: this bitstream has no carrier-only mode");
            }
        } else {
            dev.wr(reg::CTRL, ctrl);
            self.ring.start();
        }
    }

    /// The framing loop of dvbs2-tx: until `quit()` or the input ends.
    /// Returns the number of BBFRAMEs queued.
    pub fn run(&mut self, input: &mut TsIn, flush_ms: u64, quit: &dyn Fn() -> bool) -> Res<u64> {
        let mut bf = BbFramer::new(self.params.modcod, self.params.rolloff);
        let df_bytes = bf.data_field_bytes();
        let mut frame = vec![0u8; bf.frame_bytes()];
        let mut frames = 0u64;
        let max_q = max_queued(&self.params, &self.setup);
        let base = self.dev.rd(reg::DATA_FRAMES);
        let mut last_data = now();
        while !quit() {
            if input.fill(20) {
                last_data = now();
            }
            let idle_ms = (now() - last_data) * 1000.0;
            let mut pending = input.avail() + bf.pending_bytes();
            while !quit() && (pending >= df_bytes || (pending > 0 && idle_ms >= flush_ms as f64)) {
                let dfl = bf.build(|p| input.next(p), &mut frame);
                if dfl == 0 {
                    break;
                }
                let pkt = dma_frame(self.params.modcod, self.params.pilots, &frame);
                // frames not yet on air = submitted - DATA_FRAMES (counted at each frame start)
                while !quit() && (frames as u32).wrapping_sub(self.dev.rd(reg::DATA_FRAMES).wrapping_sub(base)) >= max_q {
                    sleep_s(1e-3);
                }
                let sent = self.ring.send(&pkt, || {
                    if quit() {
                        return false;
                    }
                    sleep_s(100e-6);
                    true
                })?;
                if !sent {
                    break;
                }
                frames += 1;
                pending = input.avail() + bf.pending_bytes();
                if pending < df_bytes {
                    break;
                }
            }
            if input.eof && input.avail() < TS_LEN && bf.pending_bytes() == 0 {
                break;
            }
        }
        Ok(frames)
    }

    pub fn summary(&self, frames: u64) -> String {
        let d = &self.dev;
        format!(
            "{frames} BBFRAMEs queued; core: {} data / {} dummy PLFRAMEs, {} length / {} header errors, {} DAC underruns",
            d.rd(reg::DATA_FRAMES),
            d.rd(reg::DUMMY_FRAMES),
            d.rd(reg::LEN_ERRORS),
            d.rd(reg::HDR_ERRORS),
            d.rd(reg::DAC_UNDERRUN)
        )
    }

    /// Stop framing, give DAC channel 0 back, drop queued DMA transfers.
    pub fn stop(&self) {
        self.dev.wr(reg::CTRL, 0);
        self.ring.dmac.stop();
    }
}

impl Drop for Tx {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn banner(p: &TxParams, s: &TxSetup) -> String {
    format!(
        "{}{}{}, {:.2} S/s (sps {} = RRC {} x CIC {}), roll-off {:.2}, Gold {}, offset {:.0} Hz",
        p.modcod.name(),
        if p.pilots { " pilots" } else { "" },
        if p.modcod.short() { " short" } else { "" },
        s.sym_rate,
        s.sps,
        s.rrc_p,
        s.cic_r,
        p.rolloff,
        p.gold,
        p.offset_hz
    )
}

pub fn main(a: TxArgs) -> Res<()> {
    let (p, s) = params(&a)?;
    if a.dump_coefs {
        print!("{}", s.dump_coefs());
        return Ok(());
    }
    let tone = a.tone.is_some();
    if tone && p.offset_hz == 0.0 {
        return usage("--tone needs a non-zero --offset");
    }
    // the core first (UIO, then IIO, as dvbs2-tx): fail before touching
    // the AD9363 if the core is missing or busy
    let mut tx = Tx::open(p.clone(), s.clone())?;
    if !a.no_iio {
        setup_iio(p.fs, a.freq, a.atten)?;
    }
    stop::install_handlers();
    tx.configure(tone);
    if tone {
        eprintln!("plutosat tx: test tone at {:+.0} Hz (fs {:.0})", p.offset_hz, p.fs);
        while !stop::stopped() {
            sleep_s(0.1);
        }
        tx.stop();
        return Ok(());
    }
    let mut input = open_input(a.input.as_deref(), a.udp, udp_rcvbuf(&p, &s))?;
    eprintln!("plutosat tx: {}", banner(&p, &s));
    let frames = tx.run(&mut input, a.flush_ms, &stop::stopped)?;
    if input.eof {
        sleep_s(1.0);
    }
    eprintln!("plutosat tx: {}", tx.summary(frames));
    tx.stop();
    Ok(())
}

/// A transmitter thread for the self-test: PRBS TS until `quit` is set.
pub fn spawn_prbs(p: TxParams, s: TxSetup, quit: &'static AtomicBool) -> Res<std::thread::JoinHandle<Res<String>>> {
    let mut tx = Tx::open(p, s)?;
    tx.configure(false);
    Ok(std::thread::spawn(move || {
        let mut input = TsIn::new(TsSource::Gen(Generator::new(None)));
        let q = || quit.load(Ordering::SeqCst) || stop::stopped();
        let frames = tx.run(&mut input, 100, &q)?;
        let s = tx.summary(frames);
        tx.stop();
        Ok(s)
    }))
}

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>() {}
    is_send::<Tx>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_input_resyncs_and_ends() {
        // junk, two packets, junk, one packet through a pipe
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let p0 = plutosat_dsp::ts_prbs::packet(0);
        let p1 = plutosat_dsp::ts_prbs::packet(1);
        let mut data = vec![1u8, 2, 3];
        data.extend_from_slice(&p0);
        data.extend_from_slice(&p1);
        data.extend_from_slice(&[9; 5]);
        data.extend_from_slice(&p0);
        write_all_fd(fds[1], &data).unwrap();
        unsafe { libc::close(fds[1]) };
        let mut t = TsIn::new(TsSource::Fd { fd: fds[0], udp: false, _keep: None });
        assert!(t.fill(100));
        let mut pkt = [0u8; TS_LEN];
        assert!(t.next(&mut pkt) && pkt == p0);
        assert!(t.next(&mut pkt) && pkt == p1);
        assert!(t.next(&mut pkt) && pkt == p0);
        assert!(!t.next(&mut pkt));
        t.fill(100);
        assert!(t.eof);
        unsafe { libc::close(fds[0]) };
    }

    #[test]
    fn generator_input_is_endless() {
        let mut t = TsIn::new(TsSource::Gen(Generator::new(None)));
        let mut pkt = [0u8; TS_LEN];
        for k in 0..1000u32 {
            if t.avail() < TS_LEN {
                assert!(t.fill(0));
            }
            assert!(t.next(&mut pkt));
            assert_eq!(pkt, plutosat_dsp::ts_prbs::packet(k));
        }
        assert!(!t.eof);
    }

    #[test]
    fn tone_offset() {
        let a = TxArgs {
            sym_rate: 500e3,
            fs: 12e6,
            modcod: Modcod::DEFAULT,
            pilots: false,
            short: false,
            rolloff: 0.35,
            gold: 0,
            offset: 0.0,
            freq: None,
            atten: None,
            udp: 1234,
            input: None,
            flush_ms: 100,
            no_iio: true,
            tone: Some(Some(-1e6)),
            dump_coefs: false,
        };
        let (p, s) = params(&a).unwrap();
        assert_eq!(p.offset_hz, -1e6);
        assert_eq!(s.nco_finc, (-(1i64 << 32) / 12) as u32);
    }

    #[test]
    fn tone_takes_a_negative_offset() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            tx: TxArgs,
        }
        let c = Cli::try_parse_from(["tx", "-T", "-1248500", "-o", "-1248500"]).unwrap();
        assert_eq!((c.tx.tone, c.tx.offset), (Some(Some(-1248500.0)), -1248500.0));
        // without a value, -T still leaves the next option alone
        let c = Cli::try_parse_from(["tx", "-T", "-o", "-2k"]).unwrap();
        assert_eq!((c.tx.tone, c.tx.offset), (Some(None), -2000.0));
    }

    #[test]
    fn cic_rates_and_pacing() {
        let mk = |sr: f64| TxParams { sym_rate: sr, ..Default::default() };
        let p = mk(33333.0);
        let s = p.setup().unwrap();
        assert_eq!((s.rrc_p, s.cic_r, s.cic_word), (60, 6, 6 | 5 << 8));
        assert!(banner(&p, &s).contains("33333.33 S/s (sps 360 = RRC 60 x CIC 6)"), "{}", banner(&p, &s));
        // ~1 s frames: 2 queued; 2 MS/s (16 ms): 31 = 0.5 s
        assert_eq!(max_queued(&p, &s), 2);
        let p2 = mk(2e6);
        assert_eq!(max_queued(&p2, &p2.setup().unwrap()), 31);
        assert_eq!(udp_rcvbuf(&p, &s), 8192);
        assert!(params(&TxArgs { sym_rate: 12e6 / 67.0, ..args() }).is_err());
        // 8PSK, short frames: the frame time and the queue follow the code
        let q = |m: &str| m.parse::<Modcod>().unwrap();
        let (p, s) = params(&TxArgs { modcod: q("8psk2/3"), short: true, pilots: true, ..args() }).unwrap();
        assert_eq!((p.modcod, s.frame_header), (q("8psk2/3 short"), 0xB500_0075));
        assert!((frame_s(&p, &s) - 5598.0 / 500e3).abs() < 1e-12);
        assert!(banner(&p, &s).starts_with("8psk2/3 pilots short, 500000.00 S/s"), "{}", banner(&p, &s));
        let e = params(&TxArgs { modcod: q("qpsk9/10"), short: true, ..args() }).err().unwrap();
        assert_eq!((e.code, e.msg.as_str()), (2, "qpsk9/10 has no short FECFRAME"));
    }

    fn args() -> TxArgs {
        TxArgs {
            sym_rate: 500e3,
            fs: 12e6,
            modcod: Modcod::DEFAULT,
            pilots: false,
            short: false,
            rolloff: 0.35,
            gold: 0,
            offset: 0.0,
            freq: None,
            atten: None,
            udp: 1234,
            input: None,
            flush_ms: 100,
            no_iio: true,
            tone: None,
            dump_coefs: false,
        }
    }
}
