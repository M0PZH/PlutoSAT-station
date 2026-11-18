//! A test client for the MODCOD "auto" scan on the board: transmits on
//! tx0 (null packets: no media) and receives it on rx0 (the AD9363 digital
//! loopback, or a cable), and times the scan.
//!
//!   cargo run --example scanclient -- http://HOST:8080 PASSWORD SYM_RATE OFFSET_HZ TRIALS CASE...
//!
//! CASE is `qpsk1/4` (pilots off) or `qpsk1/4p` (pilots on), with `s` before
//! the `p` for short FECFRAMEs (protocol 1.14, RX core 2.1 / TX core 1.2):
//! `8psk2/3sp` is 8PSK 2/3 short frames with pilots. For each case:
//! tx0 on air with it, then TRIALS times rx0 stopped and started with
//! `modcod: "auto"`: the time to the `found ... after X s` event (the
//! daemon's own figure) and to an `rx.status` that is locked on the case.
//! Then the pilots change while locked: tx0 off, the other pilots, on air
//! again; the time from on air to rx0 locked on the new pilots. Prints a
//! table and the rx0 events of each run; leaves tx0 off. With
//! `SCAN_FIXED=1` rx0 is set to the case instead (the acquisition alone;
//! no pilots change then); with `SCAN_NO_TX=1` tx0 stays off (another
//! transmitter sends the case).
//! `SCAN_LIMIT` (s, default 30): the wait for a lock per trial;
//! `SCAN_HOLD` (s, default 0): after each lock, watch the locked slot that
//! long and count the receiver restarts (`counters.watchdog`) and lock
//! losses on the good signal. Each trial also prints the restarts until the
//! lock; a summary (median / mean / max per case) follows the table. After
//! each hold: the slot's frame rate and loss counters (`pkt_dropped`,
//! `llrq`, ...).
//! `SCAN_SWEEP_AFTER` (protocol 1.9): rx0's `scan.sweep_after` (0: the
//! full MODCOD sweep of 1.8 underneath the PLS hints, for comparisons;
//! default: the daemon's). Each trial also prints the scan modes seen.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

async fn http(host: &str, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut s = tokio::net::TcpStream::connect(host).await.expect("connect");
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
        b.len()
    );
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

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn reply(ws: &mut Ws, id: i64) -> Value {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Ok(Some(Ok(Message::Text(t)))) = tokio::time::timeout(Duration::from_millis(200), ws.next()).await {
            let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
            if v["request_id"] == id || (v["type"] == "error" && v["id"] == id) {
                return v;
            }
        }
    }
    panic!("no reply to request {id}");
}

#[derive(Default)]
struct Seen {
    /// (time, message) of rx0 events since the last clear.
    events: Vec<(Instant, String)>,
    status: Value,
    status_t: Option<Instant>,
    /// Scan modes seen ("headers", "sweep"), in order, since the last clear.
    modes: Vec<String>,
}

fn watchdog(st: &Value) -> u64 {
    st["counters"]["watchdog"].as_u64().unwrap_or(0)
}

/// (MODCOD, pilots, short) of a CASE: `qpsk1/4`, `qpsk1/4p`, `8psk2/3s`, `8psk2/3sp`.
fn case(s: &str) -> (String, bool, bool) {
    let (s, p) = match s.strip_suffix('p') {
        Some(m) => (m, true),
        None => (s, false),
    };
    match s.strip_suffix('s') {
        Some(m) => (m.to_string(), p, true),
        None => (s.to_string(), p, false),
    }
}

/// As the daemon names a code in its events (`rx/scan.rs`).
fn name(m: &str, p: bool, sh: bool) -> String {
    format!("{m}{}{}", if p { " pilots" } else { "" }, if sh { " short" } else { "" })
}

/// Wait until rx0 is locked on `m` / `p`: (time to the "found" event or
/// None, time to the locked status) from `t0`.
async fn wait_lock(seen: &Arc<Mutex<Seen>>, t0: Instant, m: &str, p: bool, sh: bool, limit: f64) -> (Option<f64>, Option<f64>, Option<f64>) {
    let mut found = None;
    let mut daemon = None;
    while t0.elapsed().as_secs_f64() < limit {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let s = seen.lock().unwrap();
        if found.is_none() {
            if let Some((t, msg)) = s.events.iter().find(|(t, e)| *t >= t0 && e.starts_with(&format!("found {} after", name(m, p, sh)))) {
                found = Some((*t - t0).as_secs_f64());
                daemon = msg.rsplit("after ").next().and_then(|x| x.trim_end_matches(" s").parse::<f64>().ok());
            }
        }
        let st = &s.status;
        if st["locked"] == true && st["modcod"] == m && st["pilots"] == p && st["short"].as_bool().unwrap_or(false) == sh {
            if let Some(ts) = s.status_t.filter(|ts| *ts > t0) {
                return (found, daemon, Some((ts - t0).as_secs_f64()));
            }
        }
    }
    (found, daemon, None)
}

fn events_since(seen: &Arc<Mutex<Seen>>, t0: Instant) -> String {
    let s = seen.lock().unwrap();
    s.events
        .iter()
        .filter(|(t, _)| *t >= t0)
        .map(|(t, m)| format!("{:.2} {m}", (*t - t0).as_secs_f64()))
        .collect::<Vec<_>>()
        .join("; ")
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 7 {
        eprintln!("usage: scanclient http://HOST:PORT PASSWORD SYM_RATE OFFSET_HZ TRIALS CASE...");
        std::process::exit(2);
    }
    let host = a[1].trim_start_matches("http://").trim_end_matches('/').to_string();
    let sr: f64 = a[3].parse().unwrap();
    let off: f64 = a[4].parse().unwrap();
    let trials: usize = a[5].parse().unwrap();
    let (c, l) = http(&host, "POST", "/api/login", None, Some(json!({"password": a[2]}))).await;
    assert_eq!(c, 200, "login: {l}");
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{host}/ws?token={tok}")).await.expect("ws");
    ws.send(Message::Text(json!({"type": "subscribe", "streams": ["rx0.status"]}).to_string().into())).await.unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        while let Some(Ok(m)) = ws.next().await {
            if let Message::Text(t) = m {
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                let mut s = s2.lock().unwrap();
                match v["type"].as_str().unwrap_or("") {
                    "rx.status" if v["slot"] == 0 => {
                        if let Some(md) = v["scan"]["mode"].as_str() {
                            if s.modes.last().map(|x| x.as_str()) != Some(md) {
                                s.modes.push(md.to_string());
                            }
                        }
                        s.status = v;
                        s.status_t = Some(Instant::now());
                    }
                    "event" if v["source"] == "rx0" => s.events.push((Instant::now(), v["message"].as_str().unwrap_or("").to_string())),
                    _ => {}
                }
            }
        }
    });

    let (mut up, _) = tokio_tungstenite::connect_async(format!("ws://{host}/ws/tx?token={tok}")).await.expect("ws/tx");
    up.send(Message::Text(json!({"type": "tx.stream", "id": 1, "video": {"codec": "h265"}, "audio": {"codec": "opus", "sample_rate": 48000, "channels": 2}}).to_string().into()))
        .await
        .unwrap();
    reply(&mut up, 1).await;
    let (up_tx, mut up_rx) = futures_util::StreamExt::split(up);
    let up_tx = Arc::new(tokio::sync::Mutex::new(up_tx));
    // heartbeats
    let hb = up_tx.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if hb.lock().await.send(Message::Text(json!({"type": "tx.heartbeat"}).to_string().into())).await.is_err() {
                break;
            }
        }
    });
    // replies from /ws/tx
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let r2 = replies.clone();
    tokio::spawn(async move {
        while let Some(Ok(Message::Text(t))) = up_rx.next().await {
            r2.lock().unwrap().push(serde_json::from_str(t.as_str()).unwrap_or_default());
        }
    });
    let mut next_id = 10i64;
    let mut send = async |v: Value| -> Value {
        next_id += 1;
        let id = next_id;
        let mut v = v;
        v["id"] = json!(id);
        up_tx.lock().await.send(Message::Text(v.to_string().into())).await.unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(2)).await;
            let r = replies.lock().unwrap();
            if let Some(x) = r.iter().find(|x| x["request_id"] == id || (x["type"] == "error" && x["id"] == id)) {
                return x.clone();
            }
        }
        panic!("no reply to {v}");
    };

    let mut table = Vec::new();
    let limit: f64 = std::env::var("SCAN_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(30.0);
    let hold: f64 = std::env::var("SCAN_HOLD").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let mut holds: Vec<(String, u64, u32)> = Vec::new();
    // SCAN_NO_TX=1: another transmitter (e.g. plutosat tx) sends the case
    let no_tx = std::env::var("SCAN_NO_TX").as_deref() == Ok("1");
    for c in &a[6..] {
        let (m, p, sh) = case(c);
        if !no_tx {
            let cfg = json!({"sym_rate": sr, "offset_hz": off, "modcod": m, "pilots": p, "short": sh, "carrier_only": false});
            let (code, r) = http(&host, "PUT", "/api/tx/0/config", t, Some(cfg)).await;
            assert_eq!(code, 200, "tx config: {r}");
            let armed = send(json!({"type": "tx.arm"})).await;
            assert_eq!(armed["type"], "tx.armed", "{armed}");
            let on = send(json!({"type": "tx.on_air", "confirm": armed["nonce"]})).await;
            assert_eq!(on["type"], "tx.ok", "{on}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        // SCAN_FIXED=1: rx0 set to the case (no scan): the acquisition alone
        let fixed = std::env::var("SCAN_FIXED").as_deref() == Ok("1");
        let mut rxcfg = if fixed {
            json!({"sym_rate": sr, "offset_hz": off, "modcod": m, "pilots": p, "short": sh})
        } else {
            json!({"sym_rate": sr, "offset_hz": off, "modcod": "auto"})
        };
        if let Some(n) = std::env::var("SCAN_SWEEP_AFTER").ok().and_then(|v| v.parse::<u32>().ok()) {
            rxcfg["scan"] = json!({"sweep_after": n});
        }
        let (code, r) = http(&host, "PUT", "/api/rx/0/config", t, Some(rxcfg)).await;
        assert_eq!(code, 200, "rx config: {r}");
        for k in 0..trials {
            http(&host, "POST", "/api/rx/0/stop", t, None).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            seen.lock().unwrap().modes.clear();
            let t0 = Instant::now();
            let (code, r) = http(&host, "POST", "/api/rx/0/start", t, None).await;
            assert_eq!(code, 200, "rx start: {r}");
            let (f, d, l) = wait_lock(&seen, t0, &m, p, sh, limit).await;
            let wd = watchdog(&seen.lock().unwrap().status);
            // (one lock per statement: `events_since` locks `seen` too)
            let modes = seen.lock().unwrap().modes.clone();
            println!(
                "{} trial {k}: found event {:?} s (daemon: {:?} s), locked status {:?} s, restarts {wd}, modes {:?}; events: {}",
                name(&m, p, sh),
                f.map(|x| (x * 1000.0).round() / 1000.0),
                d,
                l.map(|x| (x * 1000.0).round() / 1000.0),
                modes,
                events_since(&seen, t0)
            );
            if hold > 0.0 && l.is_some() {
                // the good signal, locked: restarts and lock losses
                let th = Instant::now();
                let (mut losses, mut was, mut last) = (0, true, wd);
                while th.elapsed().as_secs_f64() < hold {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let s = seen.lock().unwrap();
                    let lk = s.status["locked"] == true;
                    if was && !lk {
                        losses += 1;
                    }
                    was = lk;
                    last = watchdog(&s.status);
                }
                println!("{} hold {k}: {hold} s locked: {} restarts, {losses} lock losses", name(&m, p, sh), last - wd);
                {
                    // the slot's losses over the run so far (counters since the start)
                    let st = &seen.lock().unwrap().status;
                    let c = &st["counters"];
                    println!(
                        "{} hold {k}: frame_rate {} ts_bitrate {} frames {} bch_failed {} pkt_dropped {} lost {} overflows {} crc_errors {} ts_cc_errors {} llrq {}",
                        name(&m, p, sh),
                        st["frame_rate"],
                        st["ts_bitrate"],
                        c["frames"],
                        c["bch_failed"],
                        c["pkt_dropped"],
                        c["lost"],
                        c["overflows"],
                        c["crc_errors"],
                        c["ts_cc_errors"],
                        st["llrq"]
                    );
                }
                holds.push((name(&m, p, sh), last - wd, losses));
            }
            table.push((name(&m, p, sh), "start".to_string(), f, l));
        }
        if no_tx || fixed {
            // (a fixed MODCOD does not follow a pilots change)
            if !no_tx {
                let off_r = send(json!({"type": "tx.off"})).await;
                assert_eq!(off_r["type"], "tx.ok", "{off_r}");
            }
            http(&host, "POST", "/api/rx/0/stop", t, None).await;
            continue;
        }
        // the pilots change while locked
        let off_r = send(json!({"type": "tx.off"})).await;
        assert_eq!(off_r["type"], "tx.ok", "{off_r}");
        let cfg = json!({"pilots": !p});
        let (code, r) = http(&host, "PUT", "/api/tx/0/config", t, Some(cfg)).await;
        assert_eq!(code, 200, "tx config: {r}");
        let armed = send(json!({"type": "tx.arm"})).await;
        let on = send(json!({"type": "tx.on_air", "confirm": armed["nonce"]})).await;
        assert_eq!(on["type"], "tx.ok", "{on}");
        let t1 = Instant::now();
        let (f, _, l) = wait_lock(&seen, t1, &m, !p, sh, 30.0).await;
        println!(
            "{} -> {}: locked status {:?} s after on air (found event {:?}); events: {}",
            name(&m, p, sh),
            name(&m, !p, sh),
            l.map(|x| (x * 1000.0).round() / 1000.0),
            f.map(|x| (x * 1000.0).round() / 1000.0),
            events_since(&seen, t1)
        );
        table.push((name(&m, p, sh), format!("-> {}", if p { "no pilots" } else { "pilots" }), f, l));
        let off_r = send(json!({"type": "tx.off"})).await;
        assert_eq!(off_r["type"], "tx.ok", "{off_r}");
        http(&host, "POST", "/api/rx/0/stop", t, None).await;
    }
    println!("\n| case | run | found event, s | locked status, s |\n|---|---|---|---|");
    for (c, run, d, l) in &table {
        let f = |x: &Option<f64>| x.map(|v| format!("{v:.2}")).unwrap_or("-".into());
        println!("| {c} | {run} | {} | {} |", f(d), f(l));
    }
    // per case: the starts' times to the locked status (a trial without a
    // lock counts as the limit)
    println!("\n| case | starts | median, s | mean, s | max, s | not locked |\n|---|---|---|---|---|---|");
    let mut cases: Vec<&String> = table.iter().map(|x| &x.0).collect();
    cases.dedup();
    for c in cases {
        let mut v: Vec<f64> = table.iter().filter(|x| &x.0 == c && x.1 == "start").map(|x| x.3.unwrap_or(limit)).collect();
        let miss = table.iter().filter(|x| &x.0 == c && x.1 == "start" && x.3.is_none()).count();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = v.len();
        let med = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
        let mean = v.iter().sum::<f64>() / n as f64;
        println!("| {c} | {n} | {med:.2} | {mean:.2} | {:.2} | {miss} |", v[n - 1]);
    }
    if !holds.is_empty() {
        let (r, l): (u64, u32) = holds.iter().fold((0, 0), |a, h| (a.0 + h.1, a.1 + h.2));
        println!("\nhold: {} x {hold} s locked: {r} restarts, {l} lock losses", holds.len());
    }
}
