//! The beacon lock end to end on the host, in real time: the daemon on the
//! simulated cores with a drifting simulated LNB (every downlink signal
//! moves), a user's USB session on a PSK31 signal, the background FT8
//! decoder, DATV slot rx0 running. First about 32 s without the lock (the
//! stations are received off by the LNB's shift), then the lock is
//! switched on while everything runs: it finds the beacon, and the
//! correction catches up at 0.5 Hz/s and follows the drift.
//!
//! Checked: the PSK31 signal is decoded without a bit error before, during
//! and after the correction's ramp (against the simulated band's data);
//! FT8 decodes in every slot, also those during the ramp; at the end the
//! station sounds at its dial frequency again (PSK31 within 1 Hz, the FT8
//! decodes at their audio frequencies); the correction matches the LNB's
//! shift; rx0's DDC follows (offset + correction, steps of at most
//! `max_step_hz`), and rx0 stays locked.

use futures_util::{SinkExt, StreamExt};
use plutosatd::app::{App, Hardware};
use plutosatd::beacon::sim::SimLnb;
use plutosatd::config::Config;
use plutosatd::nb::band::{bpsk_symbol, Band, Kind, Signal};
use plutosatd::nb::fake::FakeNbiq;
use plutosatd::proto::{Header, KIND_NB_AUDIO};
use plutosatd::rx::fake::{FakeRxDevice, FakeSignal, TsSource};
use serde_json::{json, Value};
use std::f64::consts::PI;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;

const PSK_HZ: f64 = 739.570e6;
const PSK_SEED: u64 = 77;
const BAUD: f64 = 31.25;
const FS: f64 = 12000.0;
const SPS: usize = 384;

async fn http(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", b.len());
    if !b.is_empty() {
        req += "Content-Type: application/json\r\n";
    }
    if let Some(t) = token {
        req += &format!("Authorization: Bearer {t}\r\n");
    }
    req += "\r\n";
    req += &b;
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let code: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// The audio of the session by sample counter, and when blocks arrived.
#[derive(Default)]
struct Audio {
    x: Vec<f64>,
    marks: Vec<(Instant, u64)>,
}

/// |sum x[n]^2 e^{-j 2 pi f n / fs}|^2: the squared PSK signal's line at 2 f.
fn line_power(x: &[f64], f2: f64) -> f64 {
    let w = 2.0 * PI * f2 / FS;
    let (c, s) = (w.cos(), w.sin());
    let (mut re, mut im, mut pr, mut pi) = (0.0, 0.0, 1.0f64, 0.0f64);
    for v in x {
        let q = v * v;
        re += q * pr;
        im -= q * pi;
        (pr, pi) = (pr * c - pi * s, pr * s + pi * c);
    }
    re * re + im * im
}

/// The PSK31 carrier's audio frequency in a block (squared signal, 0.5 Hz
/// grid around 900..1100 Hz, parabola through the peak).
fn carrier_hz(x: &[f64]) -> f64 {
    let grid: Vec<f64> = (0..=800).map(|k| 1800.0 + k as f64 * 0.5).collect();
    let p: Vec<f64> = grid.iter().map(|f| line_power(x, *f)).collect();
    let k = (1..p.len() - 1).max_by(|&a, &b| p[a].total_cmp(&p[b])).unwrap();
    let (a, b, c) = (p[k - 1].ln(), p[k].ln(), p[k + 1].ln());
    let d = a - 2.0 * b + c;
    let o = if d < 0.0 { 0.5 * (a - c) / d } else { 0.0 };
    (grid[k] + o * 0.5) / 2.0
}

/// Differential PSK31 decode of USB audio: per 1 s block the carrier is
/// measured; the audio mixed to 0 with it (phase-continuous), matched
/// filtered (half-sine), timed; returns the phase reversals (true = a
/// reversal) of symbols 1.. and the carrier per block.
fn psk31(x: &[f64]) -> (Vec<bool>, Vec<f64>) {
    let blk = FS as usize;
    let fc: Vec<f64> = x.chunks(blk).filter(|c| c.len() == blk).map(carrier_hz).collect();
    // baseband
    let mut ph = 0.0;
    let bb: Vec<(f64, f64)> = x
        .iter()
        .enumerate()
        .map(|(n, v)| {
            let f = fc[(n / blk).min(fc.len() - 1)];
            ph += 2.0 * PI * f / FS;
            (v * ph.cos(), -v * ph.sin())
        })
        .collect();
    let mf: Vec<f64> = (0..SPS).map(|m| (PI * (m as f64 + 0.5) / SPS as f64).sin()).collect();
    let sym = |tau: usize, k: usize| -> (f64, f64) {
        let o = tau + k * SPS;
        let mut y = (0.0, 0.0);
        for m in 0..SPS {
            let v = bb[o + m];
            y.0 += v.0 * mf[m];
            y.1 += v.1 * mf[m];
        }
        y
    };
    let nsym = (bb.len() - SPS) / SPS - 1;
    let tau = (0..SPS)
        .step_by(4)
        .max_by(|&a, &b| {
            let e = |t: usize| (0..300.min(nsym)).map(|k| { let y = sym(t, k); y.0 * y.0 + y.1 * y.1 }).sum::<f64>();
            e(a).total_cmp(&e(b))
        })
        .unwrap();
    let y: Vec<(f64, f64)> = (0..nsym).map(|k| sym(tau, k)).collect();
    let z: Vec<(f64, f64)> = (1..nsym).map(|k| (y[k].0 * y[k - 1].0 + y[k].1 * y[k - 1].1, y[k].1 * y[k - 1].0 - y[k].0 * y[k - 1].1)).collect();
    // the residual rotation per 32 symbols (the data squared away)
    let mut out = Vec::with_capacity(z.len());
    for c in z.chunks(32) {
        let (sr, si) = c.iter().fold((0.0, 0.0), |a, v| (a.0 + v.0 * v.0 - v.1 * v.1, a.1 + 2.0 * v.0 * v.1));
        let phi = si.atan2(sr) / 2.0;
        for v in c {
            out.push(v.0 * phi.cos() + v.1 * phi.sin() < 0.0);
        }
    }
    // the decoded reversal i belongs to the symbol starting at sample tau + (i + 1) SPS
    (out, fc)
}

/// The band's reversals: symbol k against k - 1.
fn expected(k: i64) -> bool {
    bpsk_symbol(PSK_SEED, k) != bpsk_symbol(PSK_SEED, k - 1)
}

#[tokio::test]
async fn beacon_lock_follows_the_lnb_without_disturbing_the_receivers() {
    let lo = 744.5e6;
    let mut band = Band::qo100(9750e6);
    band.signals.push(Signal { freq_hz: PSK_HZ, level_dbfs: -90.0, kind: Kind::Bpsk { baud: BAUD }, seed: PSK_SEED });
    let nb = FakeNbiq::new(band, lo, 12e6);
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: "qpsk2/3".parse().unwrap(),
        pilots: false,
        sym_rate: 333e3,
        gold: 0,
        offset_hz: 1.25e6,
        esn0_db: 9.0,
        adc_rate: 12e6,
        ts: TsSource::Null,
    });
    let mut hw = Hardware::with_fakes(fake.clone(), nb.clone());
    // the LNB: 8 Hz off at the start, drifting 0.25 Hz/s
    let lnb = Arc::new(SimLnb::new(8.0, 0.25, 0.0, 1));
    hw.set_sim_lnb(lnb.clone());
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    let app = App::new(cfg, hw);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());

    let (c, st) = http(addr, "GET", "/api/beacon", None, None).await;
    assert_eq!(c, 200);
    assert_eq!((st["enabled"].as_bool(), st["state"].as_str()), (Some(false), Some("off")), "{st}");
    let (c, _) = http(addr, "PUT", "/api/beacon", None, Some(json!({"enabled": true}))).await;
    assert_eq!(c, 403, "admin only");
    let (c, e) = http(addr, "PUT", "/api/beacon", t, Some(json!({"beacon": "middle"}))).await;
    assert_eq!(c, 400, "{e}");

    // ---- DATV rx0 on the simulated signal; the FT8 decoder; a user on PSK31
    let (c, e) = http(addr, "PUT", "/api/rx/0/config", t, Some(json!({"offset_hz": 1250000, "sym_rate": 333000, "modcod": "qpsk2/3"}))).await;
    assert_eq!(c, 200, "{e}");
    let (c, e) = http(addr, "POST", "/api/rx/0/start", t, None).await;
    assert_eq!(c, 200, "{e}");
    let (c, e) = http(addr, "PUT", "/api/ft8", t, Some(json!({"enabled": true}))).await;
    assert_eq!(c, 200, "{e}");
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws.send(WsMsg::Text(json!({"type": "subscribe", "streams": ["beacon"]}).to_string().into())).await.unwrap();
    ws.send(WsMsg::Text(json!({"type": "nb.open", "id": 1, "freq_hz": PSK_HZ - 1000.0, "mode": "usb", "agc": "slow"}).to_string().into()))
        .await
        .unwrap();
    let audio = Arc::new(Mutex::new(Audio::default()));
    let beacon_msgs = Arc::new(Mutex::new(Vec::<Value>::new()));
    {
        let (audio, bm) = (audio.clone(), beacon_msgs.clone());
        tokio::spawn(async move {
            while let Some(Ok(m)) = ws.next().await {
                match m {
                    WsMsg::Binary(b) => {
                        let h = Header::parse(&b).unwrap();
                        if h.kind == KIND_NB_AUDIO {
                            let p = &b[h.hdr_len as usize..];
                            let mut a = audio.lock().unwrap();
                            let at = h.ts as usize;
                            if a.x.len() < at {
                                let n = at;
                                a.x.resize(n, 0.0);
                            }
                            a.x.truncate(at);
                            a.x.extend(p.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f64));
                            a.marks.push((Instant::now(), h.ts as u64));
                        }
                    }
                    WsMsg::Text(s) => {
                        let v: Value = serde_json::from_str(s.as_str()).unwrap();
                        if v["type"] == "beacon.status" {
                            bm.lock().unwrap().push(v);
                        }
                    }
                    _ => {}
                }
            }
        });
    }
    // rx0's DDC: every value written (polled every millisecond)
    let ddc = Arc::new(Mutex::new(Vec::<(Instant, f64)>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let poller = {
        let (ddc, stop, fake) = (ddc.clone(), stop.clone(), fake.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let v = fake.ddc_offset_hz(0);
                let mut d = ddc.lock().unwrap();
                if d.last().is_none_or(|l| l.1 != v) {
                    d.push((Instant::now(), v));
                }
                drop(d);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };

    // ---- 32 s without the lock
    let t0 = Instant::now();
    tokio::time::sleep(Duration::from_secs(32)).await;
    let err0 = fake.freq_error_hz(0, 0);
    assert!((err0 - lnb.shift_now()).abs() < 0.5, "rx0 sees the LNB's shift: {err0}");
    let (_, s) = http(addr, "GET", "/api/rx/0", None, None).await;
    assert_eq!(s["status"]["locked"], true, "{}", s["status"]);

    // ---- the lock on, everything running
    let t_on = Instant::now();
    let unix_on = plutosatd::util::unix_time();
    let (c, st) = http(addr, "PUT", "/api/beacon", t, Some(json!({"enabled": true}))).await;
    assert_eq!(c, 200, "{st}");
    let mut locked_at = None;
    let mut rx0_unlocked = 0;
    let mut chan = Value::Null;
    while t0.elapsed() < Duration::from_secs(100) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (_, b) = http(addr, "GET", "/api/beacon", None, None).await;
        if locked_at.is_none() && b["state"] == "locked" {
            locked_at = Some(t_on.elapsed().as_secs_f64());
            eprintln!("locked after {:.1} s: {b}", t_on.elapsed().as_secs_f64());
            let (_, n) = http(addr, "GET", "/api/nb", None, None).await;
            chan = n["channel_table"].clone();
        }
        let (_, s) = http(addr, "GET", "/api/rx/0", None, None).await;
        if s["status"]["locked"] != true {
            rx0_unlocked += 1;
        }
    }
    let locked_at = locked_at.expect("the beacon lock never locked");
    assert!(locked_at < 10.0, "locked after {locked_at:.1} s");
    assert!(chan.as_array().unwrap().iter().any(|c| c["owner"] == json!({"kind": "background", "name": "beacon"})), "{chan}");
    assert_eq!(rx0_unlocked, 0, "rx0 stayed locked");

    // ---- the correction matches the LNB, rx0's DDC follows
    let (_, b) = http(addr, "GET", "/api/beacon", None, None).await;
    eprintln!("beacon: {b}");
    let corr = b["correction_hz"].as_f64().unwrap();
    let shift = lnb.shift_now();
    assert_eq!(b["state"], "locked");
    assert!((corr - shift).abs() < 1.0, "correction {corr:.3} vs the LNB's shift {shift:.3}");
    assert!(b["snr_db"].as_f64().unwrap() > 20.0, "{b}");
    assert!((b["drift_hz_s"].as_f64().unwrap() - 0.25).abs() < 0.1, "{b}");
    assert!(!beacon_msgs.lock().unwrap().is_empty(), "beacon.status messages");
    let err1 = fake.freq_error_hz(0, 0);
    assert!(err1.abs() < 1.0, "rx0's frequency error {err1:.3} Hz (was {err0:.3})");
    let (_, s) = http(addr, "GET", "/api/rx/0", None, None).await;
    let st = &s["status"];
    // (rx.status is up to 200 ms old)
    assert!((st["lnb_correction_hz"].as_f64().unwrap() - corr).abs() < 0.2, "{st}");
    assert!((st["offset_applied_hz"].as_f64().unwrap() - 1.25e6 - st["lnb_correction_hz"].as_f64().unwrap()).abs() < 0.01, "{st}");
    assert_eq!(st["beacon"]["state"], "locked");
    stop.store(true, Ordering::Relaxed);
    poller.join().unwrap();
    let d = ddc.lock().unwrap().clone();
    let quantum = 12e6 / 4294967296.0;
    let max_step = d.windows(2).map(|w| (w[1].1 - w[0].1).abs()).fold(0.0, f64::max);
    assert!(max_step <= 0.05 + 2.0 * quantum, "largest DDC step {max_step:.4} Hz");
    assert!(d.len() > 100, "the DDC moved in small steps: {} writes", d.len());
    let (_, n) = http(addr, "GET", "/api/nb", None, None).await;
    assert_eq!(n["beacon"]["state"], "locked", "{}", n["beacon"]);
    let sess = &n["sessions"][0];
    assert_eq!(sess["freq_hz"], PSK_HZ - 1000.0);
    assert!((sess["tune_hz"].as_f64().unwrap() + sess["channel_centre_hz"].as_f64().unwrap() - (PSK_HZ - 1000.0)).abs() < 0.01, "{sess}");

    // ---- PSK31: no bit errors before, during or after the ramp
    let a = std::mem::take(&mut *audio.lock().unwrap());
    let (rev, fc) = psk31(&a.x);
    let first = 64;
    let kmax = (t0.elapsed().as_secs_f64() * BAUD) as i64 + 400;
    let k0 = (0..kmax)
        .max_by_key(|&k| (0..first).filter(|&i| rev[i] == expected(k + i as i64)).count())
        .unwrap();
    let errors: Vec<usize> = (0..rev.len()).filter(|&i| rev[i] != expected(k0 + i as i64)).collect();
    let sample_at = |at: Instant| {
        a.marks.iter().min_by_key(|m| if m.0 > at { m.0 - at } else { at - m.0 }).map(|m| m.1 as f64).unwrap()
    };
    let (s_on, s_lock) = (sample_at(t_on), sample_at(t_on + Duration::from_secs_f64(locked_at)));
    eprintln!(
        "PSK31: {} reversals decoded, {} errors {:?}; carrier {:.2} Hz at the start, {:.2} at the lock, {:.2} at the end",
        rev.len(),
        errors.len(),
        &errors[..errors.len().min(10)],
        fc[2],
        fc[(s_lock / FS) as usize],
        fc[fc.len() - 1]
    );
    assert!(rev.len() as f64 > 90.0 * BAUD, "{} symbols", rev.len());
    // (the first symbols: the timing search and the AGC settling)
    assert!(errors.iter().all(|&i| i < 10), "bit errors at {errors:?} (the lock went on at symbol {:.0})", s_on / SPS as f64);
    // the station sounded off by the LNB's shift before, at its dial at the end
    assert!((fc[2] - 1000.0 - lnb.shift_at(lnb.t_of(t0) + 2.5)).abs() < 1.0, "{}", fc[2]);
    assert!((fc[fc.len() - 1] - 1000.0).abs() < 1.0, "the PSK31 carrier at the end: {:.2} Hz", fc[fc.len() - 1]);
    // the catch-up was gentle: the carrier moved at most about 0.5 Hz/s + the drift's rest
    let dmax = fc.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max);
    assert!(dmax < 1.0, "the carrier moved {dmax:.2} Hz in a second");

    // ---- FT8: a decode in every slot, also while the correction ramps
    let (_, h) = http(addr, "GET", "/api/ft8/decodes", None, None).await;
    let ds = h["decodes"].as_array().unwrap();
    let slots: Vec<f64> = ds.iter().map(|d| d["slot"].as_f64().unwrap()).collect();
    eprintln!("FT8 decodes: {:?}", ds.iter().map(|d| (d["slot"].clone(), d["text"].clone(), d["freq"].clone())).collect::<Vec<_>>());
    let now = plutosatd::util::unix_time();
    let first_slot = ((unix_on - 32.0) / 15.0).ceil() * 15.0 + 15.0;
    let mut s = first_slot;
    let mut in_ramp = 0;
    while s + 15.0 < now - 1.0 {
        assert!(slots.contains(&s), "no FT8 decode in slot {s} (the lock went on at {unix_on:.1}): {slots:?}");
        if s > unix_on {
            in_ramp += 1;
        }
        s += 15.0;
    }
    assert!(in_ramp >= 3, "{in_ramp} slots after the lock went on");
    // at the end the decodes are at their audio frequencies again
    let last = ds.last().unwrap();
    let want = if last["text"] == "CQ DL1SIM JO62" { 1000.0 } else { 1600.0 };
    assert!((last["freq"].as_f64().unwrap() - want).abs() < 1.5, "{last}");
}
