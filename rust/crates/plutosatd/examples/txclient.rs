//! A test client for plutosatd's transmit path, as the front end will drive
//! it: sends the H.265 / H.264 / AV1 + Opus / AAC elementary streams of a
//! TS file (made with ffmpeg on the host) over `/ws/tx` in real time
//! (looped) with heartbeats, after `tx.stream`, `tx.arm` and the confirmed
//! `tx.on_air`; watches rx0 (the loopback) and tx0 on `/ws`; reports the
//! video access units that came back byte-identical, the uplink -> RX
//! latency, and the TX status; writes the received video to a file.
//!
//!   cargo run --example txclient -- http://HOST:8080 PASSWORD FILE.ts SECONDS [options]
//!     --config JSON     PUT /api/tx/0/config first (e.g. '{"sym_rate":1000000}')
//!     --rx JSON         PUT /api/rx/0/config and start rx0 first
//!     --out FILE        the received rx0 video access units (Annex B / OBUs)
//!     --hb-stop S       stop the heartbeats after S seconds (watch TX stop)
//!     --au-log FILE     per video AU: send / receive times (host wall clock),
//!                       sizes, latency, whether it came back
//!     --tone            carrier only: no media (config carrier_only = true)
//!     --arm-only S      arm, print tx.status (state, arm_expires_in_s,
//!                       loopback) every second for S seconds (with
//!                       heartbeats), switch off

use futures_util::{SinkExt, StreamExt};
use plutosatd::proto::{Header, KIND_AUDIO, KIND_VIDEO};
use plutosatd::tx::uplink::{codec_id, units_from_ts, up_msg, KIND_UP_AUDIO, KIND_UP_VIDEO};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

async fn http(host: &str, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut s = tokio::net::TcpStream::connect(host).await.expect("connect");
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n", b.len());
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
    let code: u16 = head.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn arg<'a>(a: &'a [String], k: &str) -> Option<&'a str> {
    a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).map(|s| s.as_str())
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn reply(ws: &mut Ws, id: i64, log: &mut Vec<Value>) -> Value {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Ok(Some(Ok(Message::Text(t)))) = tokio::time::timeout(Duration::from_millis(200), ws.next()).await {
            let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
            if v["request_id"] == id || (v["type"] == "error" && v["id"] == id) {
                return v;
            }
            log.push(v);
        }
    }
    panic!("no reply to request {id}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 {
        eprintln!("usage: txclient http://HOST:PORT PASSWORD FILE.ts SECONDS [--config JSON] [--rx JSON] [--out FILE] [--hb-stop S] [--tone]");
        std::process::exit(2);
    }
    let host = a[1].trim_start_matches("http://").trim_end_matches('/').to_string();
    let secs: f64 = a[4].parse().unwrap();
    let tone = a.iter().any(|x| x == "--tone");
    let hb_stop: Option<f64> = arg(&a, "--hb-stop").map(|s| s.parse().unwrap());
    let (c, l) = http(&host, "POST", "/api/login", None, Some(json!({"password": a[2]}))).await;
    assert_eq!(c, 200, "login: {l}");
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());
    let mut cfgv: Value = arg(&a, "--config").map(|s| serde_json::from_str(s).expect("--config JSON")).unwrap_or(json!({}));
    cfgv["carrier_only"] = json!(tone);
    let (c, r) = http(&host, "PUT", "/api/tx/0/config", t, Some(cfgv)).await;
    assert_eq!(c, 200, "tx config: {r}");
    println!("tx0 plan: {}", r["plan"]);
    if let Some(rx) = arg(&a, "--rx") {
        let (c, r) = http(&host, "PUT", "/api/rx/0/config", t, Some(serde_json::from_str(rx).expect("--rx JSON"))).await;
        assert_eq!(c, 200, "rx config: {r}");
        let (c, r) = http(&host, "POST", "/api/rx/0/start", t, None).await;
        assert_eq!(c, 200, "rx start: {r}");
    }
    let units = if tone { vec![] } else { units_from_ts(&std::fs::read(&a[3]).expect("TS file")) };
    let span = units.last().map(|u| u.t_us + 40_000).unwrap_or(1);
    println!("{} units ({} video) from {}, {:.1} s", units.len(), units.iter().filter(|u| u.video).count(), a[3], span as f64 / 1e6);

    // ---- /ws: rx0 (the loopback) and tx0
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{host}/ws?token={tok}")).await.expect("ws");
    ws.send(Message::Text(json!({"type": "subscribe", "streams": ["rx0.status", "rx0.video", "rx0.audio", "tx0.status", "spectrum"]}).to_string().into())).await.unwrap();
    #[derive(Default)]
    struct Seen {
        video: Vec<(Vec<u8>, Instant)>,
        audio: u64,
        rx: Value,
        tx: Value,
        tx_states: Vec<(f64, String, String)>,
        /// The spectrum's peak: (offset from the RX LO Hz, dBFS), latest.
        peak: Option<(f64, f32)>,
    }
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    let t_start = Instant::now();
    let reader = tokio::spawn(async move {
        while let Some(Ok(m)) = ws.next().await {
            let mut s = s2.lock().unwrap();
            match m {
                Message::Binary(b) => {
                    let h = Header::parse(&b).unwrap();
                    if h.source == 0 && h.kind == KIND_VIDEO {
                        s.video.push((b[h.hdr_len as usize..].to_vec(), Instant::now()));
                    } else if h.source == 0 && h.kind == KIND_AUDIO {
                        s.audio += 1;
                    } else if h.kind == plutosatd::proto::KIND_SPECTRUM && h.source == 0 && h.codec == 1 {
                        let n = h.extra as usize;
                        let bin = f64::from_le_bytes(b[32..40].try_into().unwrap());
                        let db: Vec<f32> = b[h.hdr_len as usize..].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
                        if let Some((k, v)) = db.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)) {
                            s.peak = Some(((k as f64 - n as f64 / 2.0) * bin, *v));
                        }
                    }
                }
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                    match v["type"].as_str().unwrap_or("") {
                        "rx.status" => s.rx = v,
                        "tx.status" => s.tx = v,
                        "tx.state" => s.tx_states.push((t_start.elapsed().as_secs_f64(), v["state"].as_str().unwrap_or("").into(), v["reason"].as_str().unwrap_or("").into())),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    });

    // ---- /ws/tx
    let (mut up, _) = tokio_tungstenite::connect_async(format!("ws://{host}/ws/tx?token={tok}")).await.expect("ws/tx");
    let mut log = Vec::new();
    // the network round trip (the uplink and the /ws downlink each take about half)
    let mut rtts = Vec::new();
    for k in 0..5 {
        let t = Instant::now();
        up.send(Message::Text(json!({"type": "ping", "id": 100 + k}).to_string().into())).await.unwrap();
        while let Ok(Some(Ok(Message::Text(m)))) = tokio::time::timeout(Duration::from_secs(3), up.next()).await {
            let v: Value = serde_json::from_str(m.as_str()).unwrap_or_default();
            if v["type"] == "pong" && v["id"] == 100 + k {
                break;
            }
        }
        rtts.push(t.elapsed().as_secs_f64() * 1e3);
    }
    rtts.sort_by(f64::total_cmp);
    println!("network round trip (ping on /ws/tx): median {:.1} ms", rtts[2]);
    let vcodec = units.iter().find(|u| u.video).map(|u| plutosatd::media::codec_name(u.codec)).unwrap_or("h265");
    let acodec = units.iter().find(|u| !u.video).map(|u| plutosatd::media::codec_name(u.codec)).unwrap_or("opus");
    up.send(Message::Text(json!({"type": "tx.stream", "id": 1, "video": {"codec": vcodec}, "audio": {"codec": acodec, "sample_rate": 48000, "channels": 2}}).to_string().into()))
        .await
        .unwrap();
    println!("tx.stream: {}", reply(&mut up, 1, &mut log).await);
    up.send(Message::Text(json!({"type": "tx.arm", "id": 2}).to_string().into())).await.unwrap();
    let armed = reply(&mut up, 2, &mut log).await;
    println!("armed: {}", armed);
    assert_eq!(armed["type"], "tx.armed");
    if let Some(s) = arg(&a, "--arm-only").map(|s| s.parse::<f64>().unwrap()) {
        let t0 = Instant::now();
        while t0.elapsed().as_secs_f64() < s {
            tokio::time::sleep(Duration::from_secs(1)).await;
            up.send(Message::Text(json!({"type": "tx.heartbeat"}).to_string().into())).await.unwrap();
            let (_, st) = http(&host, "GET", "/api/tx/0/status", t, None).await;
            let (_, radio) = http(&host, "GET", "/api/radio", t, None).await;
            println!(
                "{:.1} s: state {} arm_expires_in_s {} timeout_left_s {} loopback {} radio.loopback {} /api/radio loopback {}",
                t0.elapsed().as_secs_f64(),
                st["state"],
                st["arm_expires_in_s"],
                st["timeout_left_s"],
                st["loopback"],
                st["radio"]["loopback"],
                radio["loopback"]
            );
            if st["state"] != "armed" {
                break;
            }
        }
        up.send(Message::Text(json!({"type": "tx.off", "id": 9}).to_string().into())).await.unwrap();
        println!("off: {}", reply(&mut up, 9, &mut log).await);
        let (_, st) = http(&host, "GET", "/api/tx/0/status", t, None).await;
        println!("after off: state {} arm_expires_in_s {} loopback {}", st["state"], st["arm_expires_in_s"], st["loopback"]);
        return;
    }
    up.send(Message::Text(json!({"type": "tx.on_air", "id": 3, "confirm": armed["nonce"]}).to_string().into())).await.unwrap();
    let on = reply(&mut up, 3, &mut log).await;
    println!("on air: {on}");
    let t_air = Instant::now();
    let mut next_hb = Instant::now();
    // every send instant of a payload (the file loops)
    let sent: Mutex<HashMap<Vec<u8>, Vec<Instant>>> = Mutex::new(HashMap::new());
    let (mut seq_v, mut seq_a, mut lap, mut i) = (0u32, 0u32, 0i64, 0usize);
    let mut keyreq = 0;
    let mut hb_stopped_at = None;
    loop {
        let el = t_air.elapsed().as_secs_f64();
        if el >= secs {
            break;
        }
        let hb_on = hb_stop.is_none_or(|s| el < s);
        if !hb_on && hb_stopped_at.is_none() {
            hb_stopped_at = Some(Instant::now());
            println!("heartbeats stopped at {el:.2} s");
        }
        if hb_on && Instant::now() >= next_hb {
            next_hb = Instant::now() + Duration::from_millis(500);
            up.send(Message::Text(json!({"type": "tx.heartbeat"}).to_string().into())).await.unwrap();
        }
        // the next unit due, else wait a little (reading replies)
        let due = units.get(i).map(|u| t_air + Duration::from_micros((u.t_us + lap * span) as u64));
        let wait = due.map(|d| d.saturating_duration_since(Instant::now())).unwrap_or(Duration::from_millis(20)).min(Duration::from_millis(20));
        if let Ok(Some(Ok(Message::Text(t)))) = tokio::time::timeout(wait, up.next()).await {
            let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
            if v["type"] == "tx.keyframe" {
                keyreq += 1;
            } else if v["type"] == "tx.state" {
                println!("{:.2} s: tx.state {} ({})", t_air.elapsed().as_secs_f64(), v["state"], v["reason"]);
                if v["state"] == "off" {
                    if let Some(s) = hb_stopped_at {
                        println!("TX off {:.2} s after the last heartbeat window began", s.elapsed().as_secs_f64());
                    }
                    break;
                }
            }
        }
        if let Some(d) = due {
            if Instant::now() >= d {
                let u = &units[i];
                let tc = u.t_us + lap * span;
                let (kind, seq) = if u.video { (KIND_UP_VIDEO, &mut seq_v) } else { (KIND_UP_AUDIO, &mut seq_a) };
                let m = up_msg(kind, codec_id(u.codec), *seq, u.key, tc, u.duration_us, &u.data);
                *seq += 1;
                if u.video {
                    sent.lock().unwrap().entry(u.data.clone()).or_default().push(Instant::now());
                }
                up.send(Message::Binary(m.into())).await.unwrap();
                i += 1;
                if i == units.len() {
                    i = 0;
                    lap += 1;
                }
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let st = seen.lock().unwrap().tx.clone();
    let peak = seen.lock().unwrap().peak;
    up.send(Message::Text(json!({"type": "tx.off", "id": 9}).to_string().into())).await.unwrap();
    let off = reply(&mut up, 9, &mut log).await;
    println!("off: {off}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    reader.abort();
    let s = seen.lock().unwrap();
    let sent = sent.into_inner().unwrap();
    // the latest send of that payload before it came back
    let mut lat: Vec<f64> =
        s.video.iter().filter_map(|(b, t)| sent.get(b).and_then(|v| v.iter().rev().find(|x| *x <= t)).map(|x| (*t - *x).as_secs_f64() * 1e3)).collect();
    lat.sort_by(f64::total_cmp);
    let n = lat.len();
    let q = |p: f64| lat.get(((n as f64 * p) as usize).min(n.saturating_sub(1))).copied().unwrap_or(f64::NAN);
    println!(
        "sent {} video AUs; rx0: {} video ({n} byte-identical), {} audio; uplink -> rx0 video latency median {:.0} ms, p90 {:.0}, max {:.0}; key-frame requests {keyreq}",
        sent.len(),
        s.video.len(),
        s.audio,
        q(0.5),
        q(0.9),
        q(1.0)
    );
    println!("rx0.status: state {} locked {} modcod {} esn0 {} service {} ts_bitrate {}", s.rx["state"], s.rx["locked"], s.rx["modcod"], s.rx["esn0_db"], s.rx["service"], s.rx["ts_bitrate"]);
    println!("tx0.status: {st}");
    println!("tx states: {:?}", s.tx_states);
    if let Some((f, db)) = peak {
        println!("spectrum peak (on air): {f:+.0} Hz from the RX LO, {db:.1} dBFS");
    }
    if let Some(p) = arg(&a, "--out") {
        let mut f = std::fs::File::create(p).unwrap();
        for (b, _) in &s.video {
            f.write_all(b).unwrap();
        }
        println!("wrote {} video AUs to {p}", s.video.len());
    }
    if let Some(p) = arg(&a, "--au-log") {
        // per video AU, host wall clock (s since the epoch): "rx T BYTES LATENCY_MS"
        // (LATENCY_MS -1: no send of that payload found), "tx T BYTES GOT" (GOT 1:
        // that payload came back after this send)
        let wall = |t: Instant| {
            let now = Instant::now();
            let w = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
            w - now.saturating_duration_since(t).as_secs_f64()
        };
        let mut f = std::fs::File::create(p).unwrap();
        for (b, t) in &s.video {
            let l = sent.get(b).and_then(|v| v.iter().rev().find(|x| *x <= t)).map(|x| (*t - *x).as_secs_f64() * 1e3).unwrap_or(-1.0);
            writeln!(f, "rx {:.4} {} {:.1}", wall(*t), b.len(), l).unwrap();
        }
        for (b, v) in &sent {
            for x in v {
                let got = s.video.iter().any(|(c, t)| c == b && t >= x);
                writeln!(f, "tx {:.4} {} {}", wall(*x), b.len(), got as u8).unwrap();
            }
        }
        println!("wrote the AU log to {p}");
    }
}
