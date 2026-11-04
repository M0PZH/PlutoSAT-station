//! `plutosat selftest`: end-to-end loopback test of the PL DVB-S2
//! transmitter and receiver (port of awgn/sw/dvbs2-selftest): PRBS
//! transport stream -> TX core -> AD9363 loopback -> PL noise source
//! (rx-awgn, sets Es/N0) -> RX core -> packet check, all in one process.
//!
//!   -L digital   AD9363 data-port loopback TX1 -> RX1 (BIST loopback 1):
//!                exact samples, no RF, nothing radiated (default)
//!   -L rf        external RF loopback: TX1 cabled to RX1 through an
//!                attenuator (30 dB or more); TX and RX LO at -f (RX LO + -d),
//!                TX attenuation -a, RX gain -G (default AGC). Without a cable
//!                it relies on coupling between the ports: it transmits.
//!
//! Prints per point: Es/N0 set, packets ok / bad / lost, packet error rate,
//! and the receiver's last locked status (frequency, Es/N0) and summary.

use crate::common::*;
use crate::prbs::TimedCheck;
use crate::{awgn, rx, tx};
use plutosat_dsp::cfmt;
use plutosat_dsp::dvbs2::rx::RxParams;
use plutosat_dsp::dvbs2::tx::TxParams;
use plutosat_dsp::modcod::Modcod;
use plutosat_hw::{stop, Ad9361, CoreDev};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(clap::Args, Clone, Debug)]
pub struct SelftestArgs {
    /// loopback: digital (AD9363 BIST) or rf (external cable)
    #[arg(short = 'L', default_value = "digital", value_parser = ["digital", "rf"])]
    pub lb: String,
    /// symbol rate, 12 MS/s / (2 x 1..32): the transmitter interpolates by
    /// at most 64, the receiver supports all of these
    #[arg(short = 's', default_value = "1000000", value_parser = parse_hz)]
    pub sym_rate: f64,
    #[arg(short = 'm', default_value = "qpsk1/4")]
    pub modcod: Modcod,
    /// pilots
    #[arg(short = 'p')]
    pub pilots: bool,
    /// Es/N0 points in dB, "off" for no added noise
    #[arg(short = 'e', default_value = "off 1 0 -1 -2", allow_hyphen_values = true)]
    pub points: String,
    /// counting time per point, s
    #[arg(short = 't', default_value = "10")]
    pub secs: f64,
    /// warm-up, s
    #[arg(short = 'w', default_value = "3")]
    pub warm: f64,
    /// transmitter NCO offset (a carrier offset the receiver is not told about), Hz
    #[arg(short = 'o', default_value = "0", allow_hyphen_values = true, value_parser = parse_hz)]
    pub nco: f64,
    /// roll-off 0.35, 0.25 or 0.20
    #[arg(short = 'r', default_value = "0.35")]
    pub rolloff: f64,
    /// LO frequency (rf), Hz
    #[arg(short = 'f', default_value = "2400250000", value_parser = parse_hz)]
    pub lo: f64,
    /// RX LO offset from the TX LO (rf), Hz
    #[arg(short = 'd', default_value = "0", allow_hyphen_values = true, value_parser = parse_hz)]
    pub dlo: f64,
    /// TX attenuation (rf), dB
    #[arg(short = 'a', default_value = "40")]
    pub atten: f64,
    /// RX gain (rf), dB (default AGC)
    #[arg(short = 'G', allow_hyphen_values = true)]
    pub gain: Option<f64>,
}

const FS: f64 = 12e6;

static TX_QUIT: AtomicBool = AtomicBool::new(false);

pub fn main(a: SelftestArgs) -> Res<i32> {
    // the transmitter interpolates by FS / SR = 2..64; the receiver's DDC
    // decimation FS / (2 SR) must be one `plutosat rx` supports (the same
    // rules as for -d; dvbs2-selftest asks dvbs2-rx --dump-coefs)
    let dec = (FS / (2.0 * a.sym_rate)).floor();
    if dec * 2.0 * a.sym_rate != FS || !(2.0..=64.0).contains(&(2.0 * dec)) {
        return fail(format!("plutosat selftest: symbol rate must be {FS:.0} / (2 x 1..32) (transmitter: {FS:.0} / SR = 2..64)"));
    }
    let dec = dec as u32;
    if (RxParams { sym_rate: a.sym_rate, decim: Some(dec), ..Default::default() }).setup().is_err() {
        return fail(format!(
            "plutosat selftest: the receiver does not support decimation {dec} (symbol rate {:.0} at {FS:.0})",
            a.sym_rate
        ));
    }
    let rf = a.lb == "rf";
    if rf && a.atten < 30.0 {
        eprintln!("warning: TX attenuation {} dB < 30 dB", a.atten);
    }
    let ad = Ad9361::open().map_err(|_| CliError { code: 1, msg: "plutosat selftest: no ad9361-phy IIO device".into() })?;
    ad.ensure_debugfs()?;
    if ad.bist_loopback().is_err() {
        return fail(format!("plutosat selftest: no {}/loopback", ad.phy.debugfs.display()));
    }
    let noise = CoreDev::open(&plutosat_regs::rx_awgn::CORE)?;
    stop::install_handlers();

    let loopback = |on: bool| {
        if !rf {
            let _ = ad.set_bist_loopback(on as u32);
        }
    };
    let cleanup = |tx: Option<std::thread::JoinHandle<Res<String>>>| {
        TX_QUIT.store(true, Ordering::SeqCst);
        if let Some(t) = tx {
            let _ = t.join();
        }
        let _ = ad.set_bist_loopback(0);
        awgn::off(&noise);
    };

    let _ = ad.set_bist_loopback(0);
    awgn::off(&noise);
    let (rx_lo, rx_gain) = if rf { (Some(a.lo + a.dlo), a.gain) } else { (None, None) };
    if rf {
        println!(
            "RF loopback: TX1 -> RX1, TX LO {:.0} Hz at -{} dB, RX LO {:.0} Hz",
            a.lo,
            a.atten,
            a.lo + a.dlo
        );
    } else {
        println!("digital loopback (AD9363 data port TX1 -> RX1)");
    }
    println!(
        "{}{}, {:.0} S/s, roll-off {}, fs {FS:.0}, TX NCO offset {:.0} Hz, {} s per point",
        a.modcod,
        if a.pilots { " pilots" } else { "" },
        a.sym_rate,
        a.rolloff,
        a.nco,
        a.secs
    );

    let rxp = RxParams {
        sym_rate: a.sym_rate,
        decim: Some(dec),
        modcod: a.modcod,
        pilots: a.pilots,
        rolloff: a.rolloff,
        ..Default::default()
    };
    let rxs = rxp.setup().map_err(|e| CliError { code: 2, msg: e.0 })?;
    // configure the AD9363 receive side once, then the transmitter for the whole run
    rx::setup_iio(&rxs, rx_lo, rx_gain)?;
    let txp = TxParams {
        sym_rate: a.sym_rate,
        fs: FS,
        modcod: a.modcod,
        pilots: a.pilots,
        rolloff: a.rolloff,
        gold: 0,
        offset_hz: a.nco,
    };
    let txs = txp.setup().map_err(|e| CliError { code: 2, msg: e.0 })?;
    if let Err(e) = tx::setup_iio(FS, rf.then_some(a.lo), rf.then_some(a.atten)) {
        cleanup(None);
        return fail(format!("plutosat selftest: transmitter failed: {e}"));
    }
    TX_QUIT.store(false, Ordering::SeqCst);
    let txh = match tx::spawn_prbs(txp, txs, &TX_QUIT) {
        Ok(h) => h,
        Err(e) => {
            cleanup(None);
            return fail(format!("plutosat selftest: transmitter failed: {e}"));
        }
    };
    sleep_s(1.0);
    if txh.is_finished() {
        let r = txh.join();
        cleanup(None);
        return fail(format!("plutosat selftest: transmitter failed: {:?}", r.map(|r| r.map_err(|e| e.msg))));
    }
    loopback(true);
    sleep_s(1.0);

    println!("{:<6} {:<7} result | receiver", "Es/N0", "set");
    for e in a.points.split_whitespace() {
        if stop::stopped() {
            break;
        }
        let set_es = if e == "off" {
            awgn::off(&noise);
            "-".to_string()
        } else {
            let Ok(v) = e.parse::<f64>() else {
                println!("{e}: rx-awgn failed");
                continue;
            };
            match awgn::set_esn0_quiet(&noise, v, a.sym_rate, FS) {
                Ok(x) => format!("{x:.2}"),
                Err(err) => {
                    eprintln!("{err}");
                    println!("{e}: rx-awgn failed");
                    continue;
                }
            }
        };
        // the receiver starts on the noisy signal: acquisition is part of the test
        let (res, rxsum) = match point(&rxp, rx_lo, rx_gain, a.secs, a.warm, &loopback) {
            Ok(r) => r,
            Err(err) => (TimedCheck::new(0.0, 0.0).report(), format!("no lock; {}", err.msg)),
        };
        println!("{e:<6} {set_es:<7} {res} | {rxsum}");
    }
    let interrupted = stop::stopped();
    cleanup(Some(txh));
    Ok(if interrupted { 130 } else { 0 })
}

/// One Es/N0 point: start the receiver, count packets for warm + secs.
fn point(
    p: &RxParams,
    lo: Option<f64>,
    gain: Option<f64>,
    secs: f64,
    warm: f64,
    loopback: &dyn Fn(bool),
) -> Res<(String, String)> {
    let s = p.setup().map_err(|e| CliError { code: 2, msg: e.0 })?;
    let mut r = rx::Rx::open(p.clone(), s.clone())?;
    rx::setup_iio(&s, lo, gain)?;
    r.start();
    loopback(true); // (re)asserted after the receiver's setup
    let mut tc = TimedCheck::new(secs, warm);
    let mut last_locked: Option<String> = None;
    let sum = {
        let tcc = std::cell::RefCell::new(&mut tc);
        let mut sink = |b: &[u8]| tcc.borrow_mut().push(b);
        let mut tick = |_: &rx::Rx, st: Option<(&plutosat_dsp::dvbs2::rx::RxStatus, String)>| {
            if let Some((s, _)) = st {
                if s.fs_state == "locked" {
                    last_locked = Some(format!("{} Hz Es/N0 {} dB", cfmt::f(s.freq_hz, 0, true), cfmt::f(s.esn0_db, 1, false)));
                }
            }
            !(stop::stopped() || tcc.borrow_mut().expired())
        };
        r.run(&mut sink, &mut tick)?
    };
    r.stop();
    Ok((tc.report(), format!("{}; {}", last_locked.as_deref().unwrap_or("no lock"), sum.line())))
}
