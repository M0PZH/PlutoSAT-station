//! Narrowband test client for plutosatd (board test): opens user sessions
//! tuned to a known carrier, measures each one's audio frequency, meter,
//! message rate, gaps and end-to-end latency (on the same host: the
//! daemon's receive stamp against this process's monotonic clock), the
//! spectrum frame rates, and the daemon's CPU use per thread, in phases:
//!
//!   1. one user                       2. all users (GET /api/nb `channels`:
//!                                        7 on nbiq 2.1, 4 on 2.0)
//!   3. all users + NB overview + DATV wideband spectrum
//!   4. as 3 + a zoom on user 0
//!
//!   nbclient HOST:PORT CARRIER_HZ [PHASE_SECONDS] [DAEMON_PID]

use futures_util::{SinkExt, StreamExt};
use plutosatd::proto::{mono_us, Header, FLAG_DISCONT, KIND_NB_AUDIO, KIND_NB_METER, KIND_SPECTRUM};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn http(addr: &str, method: &str, path: &str, body: Option<Value>) -> Value {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
        b.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let t = String::from_utf8_lossy(&out).to_string();
    serde_json::from_str(t.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("")).unwrap_or(Value::Null)
}

#[derive(Default, Clone)]
struct User {
    msgs: u64,
    gaps: u64,
    seq: Option<u32>,
    audio: Vec<i16>,
    lat: Vec<f64>,
    meter: Option<(f32, f32, f32)>,
    meters: u64,
    spectra: HashMap<u8, (u64, f64, f64, f32, f64)>,
}

/// Goertzel power at f over the samples.
fn goertzel(x: &[i16], f: f64, fs: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * f / fs;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for &v in x {
        let s = v as f64 + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    s1 * s1 + s2 * s2 - c * s1 * s2
}

fn tone(x: &[i16], expect: f64) -> f64 {
    let mut best = (expect, -1.0);
    let mut f = expect - 40.0;
    while f <= expect + 40.0 {
        let p = goertzel(x, f, 12e3);
        if p > best.1 {
            best = (f, p);
        }
        f += 0.25;
    }
    best.0
}

fn cpu_ticks(pid: u32) -> HashMap<String, u64> {
    let mut m = HashMap::new();
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for e in rd.flatten() {
            if let Ok(s) = std::fs::read_to_string(e.path().join("stat")) {
                let (Some(a), Some(b)) = (s.find('('), s.rfind(')')) else { continue };
                let name = s[a + 1..b].to_string();
                let f: Vec<&str> = s[b + 2..].split_whitespace().collect();
                let t = f.get(11).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                *m.entry(name).or_insert(0) += t;
            }
        }
    }
    m
}

fn handle(u: &mut User, m: &Message) {
    let Message::Binary(b) = m else { return };
    let Some(h) = Header::parse(b) else { return };
    match h.kind {
        KIND_NB_AUDIO => {
            let recv = i64::from_le_bytes(b[32..40].try_into().unwrap());
            u.lat.push((mono_us() - recv) as f64 / 1e3);
            if let Some(s) = u.seq {
                if h.seq != s.wrapping_add(1) || h.flags & FLAG_DISCONT != 0 {
                    u.gaps += 1;
                }
            }
            u.seq = Some(h.seq);
            u.msgs += 1;
            let p = &b[h.hdr_len as usize..];
            u.audio.extend(p.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
            let n = u.audio.len();
            if n > 24000 {
                u.audio.drain(..n - 24000);
            }
        }
        KIND_NB_METER => {
            let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            u.meter = Some((f(24), f(32), f(36)));
            u.meters += 1;
        }
        KIND_SPECTRUM => {
            let n = h.extra as usize;
            let c = f64::from_le_bytes(b[24..32].try_into().unwrap());
            let w = f64::from_le_bytes(b[32..40].try_into().unwrap());
            let navg = u16::from_le_bytes([b[48], b[49]]) as f64;
            let v: Vec<f32> = b[h.hdr_len as usize..].chunks_exact(4).take(n).map(|x| f32::from_le_bytes(x.try_into().unwrap())).collect();
            let (k, pk) = v.iter().enumerate().fold((0, f32::MIN), |a, (k, &x)| if x > a.1 { (k, x) } else { a });
            let e = u.spectra.entry(h.source).or_default();
            e.0 += 1;
            e.1 = c + (k as f64 - n as f64 / 2.0) * w;
            e.2 = w;
            e.3 = pk;
            e.4 = navg;
        }
        _ => {}
    }
}

async fn phase(ws: &mut [Ws], secs: f64, pid: Option<u32>) -> (Vec<User>, f64, HashMap<String, f64>) {
    let mut us = vec![User::default(); ws.len()];
    let c0 = pid.map(cpu_ticks).unwrap_or_default();
    let t0 = Instant::now();
    let end = t0 + Duration::from_secs_f64(secs);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let futs = ws.iter_mut().map(|w| Box::pin(w.next()));
        match tokio::time::timeout(left, futures_util::future::select_all(futs)).await {
            Ok((Some(Ok(m)), i, _)) => handle(&mut us[i], &m),
            Ok(_) => break,
            Err(_) => break,
        }
    }
    let dt = t0.elapsed().as_secs_f64();
    let c1 = pid.map(cpu_ticks).unwrap_or_default();
    let tck = 100.0; // USER_HZ
    let cpu: HashMap<String, f64> = c1.iter().map(|(k, v)| (k.clone(), (v - c0.get(k).copied().unwrap_or(0)) as f64 / tck / dt * 100.0)).collect();
    (us, dt, cpu)
}

fn report(name: &str, us: &[User], dt: f64, cpu: &HashMap<String, f64>, carrier_off: &[f64]) -> Value {
    let users: Vec<Value> = us
        .iter()
        .enumerate()
        .filter(|(_, u)| u.msgs > 0 || !u.spectra.is_empty())
        .map(|(i, u)| {
            let mut lat = u.lat.clone();
            lat.sort_by(|a, b| a.total_cmp(b));
            let q = |p: f64| lat.get(((lat.len() as f64 - 1.0) * p) as usize).copied();
            let expect = carrier_off.get(i).copied().unwrap_or(1000.0);
            let f = (u.audio.len() >= 12000).then(|| tone(&u.audio[u.audio.len() - 12000..], expect));
            json!({
                "user": i, "audio_msgs_per_s": u.msgs as f64 / dt, "gaps": u.gaps,
                "tone_hz": f, "expected_hz": expect,
                "meter_per_s": u.meters as f64 / dt,
                "level_dbfs": u.meter.map(|m| m.0), "channel_dbfs": u.meter.map(|m| m.1), "agc_gain_db": u.meter.map(|m| m.2),
                "latency_ms": {"p50": q(0.5), "p99": q(0.99), "max": q(1.0)},
                "spectra": u.spectra.iter().map(|(s, v)| json!({"source": s, "fps": v.0 as f64 / dt, "peak_hz": v.1, "bin_hz": v.2, "peak_db": v.3, "navg": v.4})).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut c: Vec<(&String, &f64)> = cpu.iter().collect();
    c.sort_by(|a, b| a.0.cmp(b.0));
    let total: f64 = cpu.values().sum();
    json!({"phase": name, "seconds": dt, "users": users, "cpu_pct_total": total, "cpu_pct_threads": c.into_iter().map(|(k, v)| json!([k, (v * 10.0).round() / 10.0])).collect::<Vec<_>>()})
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let addr = a.get(1).cloned().unwrap_or("127.0.0.1:8080".into());
    let carrier: f64 = a.get(2).and_then(|s| s.parse().ok()).expect("CARRIER_HZ");
    let secs: f64 = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(8.0);
    let pid: Option<u32> = a.get(4).and_then(|s| s.parse().ok());
    println!("{}", json!({"nb": http(&addr, "GET", "/api/nb", None).await}));
    if a.get(5).map(|s| s.as_str()) == Some("probe") {
        // the overview alone, then shared with the wideband view
        let mut ws: Vec<Ws> = Vec::new();
        for _ in 0..2 {
            ws.push(tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.expect("connect").0);
        }
        ws[0].send(Message::Text(json!({"type": "subscribe", "streams": ["nb.spectrum"]}).to_string().into())).await.unwrap();
        let _ = phase(&mut ws, 1.0, None).await;
        let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
        println!("{}", report("overview alone", &us, dt, &cpu, &[]));
        ws[1].send(Message::Text(json!({"type": "subscribe", "streams": ["spectrum"]}).to_string().into())).await.unwrap();
        let _ = phase(&mut ws, 1.0, None).await;
        let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
        println!("{}", report("overview + wideband", &us, dt, &cpu, &[]));
        return;
    }
    // as many users as the daemon has channels for (one more connection: the wideband view)
    let n = http(&addr, "GET", "/api/nb", None).await["channels"].as_u64().unwrap_or(4).clamp(1, 7) as usize;
    let mut ws: Vec<Ws> = Vec::new();
    for _ in 0..=n {
        let (w, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.expect("connect");
        ws.push(w);
    }
    // the tone at 1000, 1200, 1400, ... Hz in the sessions (USB)
    let offs: Vec<f64> = (0..n).map(|i| 1000.0 + 200.0 * i as f64).collect();
    let open = |i: usize| json!({"type": "nb.open", "freq_hz": carrier - offs[i], "mode": "usb", "filter_hz": 2700});
    // user 0 opens 30 kHz away, then tunes to the carrier: the nbiq channel is re-centred
    let mut far = open(0);
    far["freq_hz"] = json!(carrier - offs[0] + 30e3);
    ws[0].send(Message::Text(far.to_string().into())).await.unwrap();
    let _ = phase(&mut ws, 0.5, None).await;
    ws[0].send(Message::Text(json!({"type": "nb.set", "freq_hz": carrier - offs[0]}).to_string().into())).await.unwrap();
    let _ = phase(&mut ws, 1.0, None).await; // settle (and keep reading)
    let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
    println!("{}", report("1 user", &us, dt, &cpu, &offs));
    println!("{}", json!({"nb_stats": http(&addr, "GET", "/api/nb", None).await["stats"]}));
    for (i, w) in ws.iter_mut().enumerate().take(n).skip(1) {
        w.send(Message::Text(open(i).to_string().into())).await.unwrap();
    }
    let _ = phase(&mut ws, 1.0, None).await; // settle (and keep reading)
    let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
    println!("{}", report(&format!("{n} users"), &us, dt, &cpu, &offs));
    println!("{}", json!({"nb_stats": http(&addr, "GET", "/api/nb", None).await["stats"]}));
    ws[0].send(Message::Text(json!({"type": "subscribe", "streams": ["nb.spectrum"]}).to_string().into())).await.unwrap();
    ws[n].send(Message::Text(json!({"type": "subscribe", "streams": ["spectrum"]}).to_string().into())).await.unwrap();
    let _ = phase(&mut ws, 1.0, None).await; // settle (and keep reading)
    let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
    println!("{}", report(&format!("{n} users + NB overview + DATV wideband"), &us, dt, &cpu, &offs));
    println!("{}", json!({"spectrum": http(&addr, "GET", "/api/spectrum", None).await}));
    ws[0].send(Message::Text(json!({"type": "subscribe", "streams": ["nb.zoom"]}).to_string().into())).await.unwrap();
    let _ = phase(&mut ws, 1.0, None).await; // settle (and keep reading)
    let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
    println!("{}", report("as before + zoom on user 0", &us, dt, &cpu, &offs));
    println!("{}", json!({"nb_stats": http(&addr, "GET", "/api/nb", None).await["stats"]}));
    // spectra only
    for w in ws.iter_mut().take(n) {
        w.send(Message::Text(json!({"type": "nb.close"}).to_string().into())).await.unwrap();
    }
    ws[0].send(Message::Text(json!({"type": "subscribe", "streams": ["nb.spectrum"]}).to_string().into())).await.unwrap();
    let _ = phase(&mut ws, 1.0, None).await; // settle (and keep reading)
    let (us, dt, cpu) = phase(&mut ws, secs, pid).await;
    println!("{}", report("spectra only (overview + wideband)", &us, dt, &cpu, &offs));
    let st = http(&addr, "GET", "/api/stats", None).await;
    println!("{}", json!({"stats": {"nb_audio_latency": st["nb_audio_latency"], "nb": st["nb"], "spectrum": st["spectrum"]}}));
    println!("{}", json!({"spectrum": http(&addr, "GET", "/api/spectrum", None).await}));
}
