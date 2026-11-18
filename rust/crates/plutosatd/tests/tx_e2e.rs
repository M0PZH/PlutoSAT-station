//! TX end to end on the host: the daemon with the simulated TX core looped
//! into the simulated RX core (as `--sim` and the AD9363's digital
//! loopback), driven like the front end: `/ws/tx` (arm, confirmation, on
//! air, heartbeat, media: an ffmpeg H.265 + Opus stream, or synthetic units
//! without ffmpeg) and `/ws` (the RX slot's video / audio, the TX preview,
//! tx0.status). Checks the decoded loop, the TS on the fake air
//! (continuity, PCR), the service, the heartbeat stop, the hard timeout, a
//! dropped connection, the carrier-only tone, the roles.

use futures_util::{SinkExt, StreamExt};
use plutosat_dsp::mpegts::Codec;
use plutosatd::app::{App, Hardware};
use plutosatd::config::{Config, ModcodSel};
use plutosatd::proto::{Header, KIND_AUDIO, KIND_VIDEO};
use plutosatd::rx::fake::{FakeRxDevice, FakeSignal, Synth, TsSource};
use plutosatd::tx::uplink::{codec_id, units_from_ts, up_msg, EsUnit, KIND_UP_AUDIO, KIND_UP_VIDEO};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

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

fn json_of(m: &WsMsg) -> Option<Value> {
    match m {
        WsMsg::Text(t) => serde_json::from_str(t.as_str()).ok(),
        _ => None,
    }
}

/// The uplink connection: replies, heartbeats while waiting.
struct Up {
    ws: Ws,
    hb: bool,
    next_hb: Instant,
    seen: Vec<Value>,
}

impl Up {
    async fn connect(addr: SocketAddr, tok: &str) -> Up {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/tx?token={tok}")).await.unwrap();
        Up { ws, hb: true, next_hb: Instant::now(), seen: vec![] }
    }

    async fn send(&mut self, v: Value) {
        self.ws.send(WsMsg::Text(v.to_string().into())).await.unwrap();
    }

    async fn beat(&mut self) {
        if self.hb && Instant::now() >= self.next_hb {
            self.next_hb = Instant::now() + Duration::from_millis(500);
            self.send(json!({"type": "tx.heartbeat"})).await;
        }
    }

    /// Read until `f` (heartbeats go out meanwhile).
    async fn until(&mut self, secs: f64, mut f: impl FnMut(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < end {
            self.beat().await;
            if let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(100), self.ws.next()).await {
                if let Some(v) = json_of(&m) {
                    self.seen.push(v.clone());
                    if f(&v) {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    async fn request(&mut self, v: Value) -> Value {
        let id = v["id"].clone();
        self.send(v).await;
        self.until(5.0, |r| (r["request_id"] == id && !id.is_null()) || (r["type"] == "error" && r["id"] == id)).await.expect("reply")
    }

    async fn arm_on_air(&mut self) -> Value {
        let a = self.request(json!({"type": "tx.arm", "id": 1})).await;
        assert_eq!(a["type"], "tx.armed", "{a}");
        let r = self.request(json!({"type": "tx.on_air", "id": 2, "confirm": a["nonce"]})).await;
        assert_eq!(r["state"], "on_air", "{r}");
        a
    }
}

/// H.265 + Opus from ffmpeg (None without ffmpeg / x265 / libopus).
fn ffmpeg_units(secs: u32, size: &str, vbps: &str, abps: &str) -> Option<Vec<EsUnit>> {
    let d = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("plutosatd-tx");
    std::fs::create_dir_all(&d).ok()?;
    let f = d.join(format!("up-{size}-{vbps}.ts"));
    if !f.exists() {
        let st = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("testsrc=size={size}:rate=25"), "-f", "lavfi", "-i", "sine=frequency=700:sample_rate=48000"])
            .args(["-t", &secs.to_string(), "-pix_fmt", "yuv420p", "-c:v", "libx265", "-x265-params", "log-level=error:keyint=50:bframes=0:repeat-headers=1", "-b:v", vbps])
            .args(["-c:a", "libopus", "-b:a", abps, "-frame_duration", "20", "-f", "mpegts"])
            .arg(&f)
            .status()
            .ok()?;
        if !st.success() {
            return None;
        }
    }
    Some(units_from_ts(&std::fs::read(&f).ok()?))
}

fn synthetic_units(secs: f64) -> Vec<EsUnit> {
    let mut v = Vec::new();
    for k in 0..(secs * 25.0) as i64 {
        let key = k % 50 == 0;
        let mut au = vec![0, 0, 0, 1, if key { 0x26 } else { 0x02 }, 1];
        au.extend((0..if key { 9000 } else { 2500 }).map(|i| (i as u8) ^ (k as u8) | 1));
        v.push(EsUnit { video: true, codec: Codec::H265, t_us: k * 40_000, duration_us: 40_000, key, data: au });
    }
    for k in 0..(secs * 50.0) as i64 {
        let mut f = vec![0xFCu8];
        f.extend((0..79).map(|i| i as u8 ^ k as u8));
        v.push(EsUnit { video: false, codec: Codec::Opus, t_us: k * 20_000, duration_us: 20_000, key: true, data: f });
    }
    v.sort_by_key(|u| u.t_us);
    v
}

/// Send the units in real time (looped), heartbeats in between; returns the
/// send instants of the video payloads.
async fn send_media(up: &mut Up, units: &[EsUnit], secs: f64, sent: &Mutex<HashMap<Vec<u8>, Instant>>) {
    let t0 = Instant::now();
    let span = units.last().map(|u| u.t_us + 40_000).unwrap_or(1);
    let (mut seq_v, mut seq_a) = (0u32, 0u32);
    let mut lap = 0i64;
    'outer: loop {
        for u in units {
            let t = u.t_us + lap * span;
            if t as f64 / 1e6 > secs {
                break 'outer;
            }
            let due = t0 + Duration::from_micros(t as u64);
            while Instant::now() < due {
                up.beat().await;
                // drain replies (tx.status, tx.keyframe ...) so nothing backs up
                if let Ok(Some(Ok(m))) = tokio::time::timeout(due.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)), up.ws.next()).await {
                    if let Some(v) = json_of(&m) {
                        up.seen.push(v);
                    }
                }
            }
            let (kind, seq) = if u.video { (KIND_UP_VIDEO, &mut seq_v) } else { (KIND_UP_AUDIO, &mut seq_a) };
            let m = up_msg(kind, codec_id(u.codec), *seq, u.key, t, u.duration_us, &u.data);
            *seq += 1;
            if u.video {
                sent.lock().unwrap().entry(u.data.clone()).or_insert_with(Instant::now);
            }
            up.ws.send(WsMsg::Binary(m.into())).await.unwrap();
        }
        lap += 1;
    }
}

struct Daemon {
    addr: SocketAddr,
    app: Arc<App>,
    tok: String,
}

async fn daemon(f: impl FnOnce(&mut Config)) -> Daemon {
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: "qpsk1/2".parse().unwrap(),
        pilots: false,
        sym_rate: 333_333.333,
        gold: 0,
        offset_hz: 0.0,
        esn0_db: 9.0,
        adc_rate: 12e6,
        ts: TsSource::Synth(Box::new(Synth::new(400e3))),
    });
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    f(&mut cfg);
    let app = App::new(cfg, Hardware::with_fake(fake));
    app.auto_start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    Daemon { addr, app, tok: l["token"].as_str().unwrap().to_string() }
}

async fn wait_state(addr: SocketAddr, state: &str, secs: f64) -> (bool, f64, Value) {
    let t = Instant::now();
    let mut v = Value::Null;
    while t.elapsed().as_secs_f64() < secs {
        v = http(addr, "GET", "/api/tx/0", None, None).await.1;
        if v["state"] == state {
            return (true, t.elapsed().as_secs_f64(), v);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (false, t.elapsed().as_secs_f64(), v)
}

#[tokio::test]
async fn tx_loop_into_rx_slot() {
    let sr = 1e6;
    let d = daemon(|c| {
        c.tx.tx.sym_rate = sr;
        c.tx.tx.offset_hz = 1.25e6;
        c.tx.tx.callsign = "M0XYZ".into();
        c.rx0.rx.sym_rate = sr;
        c.rx0.rx.offset_hz = 1.25e6;
        c.rx0.rx.modcod = ModcodSel::Fixed("qpsk2/3".parse().unwrap());
        c.rx0.rx.auto_start = true;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.clone());
    let (units, real) = match ffmpeg_units(8, "640x360", "600k", "32k") {
        Some(u) => (u, true),
        None => {
            eprintln!("no ffmpeg / x265 / libopus: synthetic units");
            (synthetic_units(8.0), false)
        }
    };

    // ---- REST: the plan, the slot
    let (c, plan) = http(addr, "GET", "/api/tx/plan?sym_rate=1000000", None, None).await;
    assert_eq!(c, 200);
    assert_eq!(plan["recommended"]["width"], 960);
    let (c, slot) = http(addr, "GET", "/api/tx/0", None, None).await;
    assert_eq!((c, slot["state"].as_str()), (200, Some("off")));
    assert_eq!(slot["available"], true);
    let (c, _) = http(addr, "PUT", "/api/tx/0/config", None, Some(json!({"atten_db": 10}))).await;
    assert_eq!(c, 403, "TX config needs admin");
    let (c, e) = http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"freq_hz": 2400.2e6}))).await;
    assert_eq!(c, 400, "outside the uplink band: {e}");
    let (c, _) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!(c, 200);
    // the uplink needs admin
    assert!(tokio_tungstenite::connect_async(format!("ws://{addr}/ws/tx")).await.is_err());

    // ---- /ws: the RX slot's media, the TX preview and status
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws.send(WsMsg::Text(json!({"type": "subscribe", "streams": ["rx0.status", "rx0.video", "rx0.audio", "tx0.status", "tx0.video", "tx0.audio"]}).to_string().into()))
        .await
        .unwrap();
    #[derive(Default)]
    struct Seen {
        rx_video: Vec<(Vec<u8>, Instant)>,
        rx_audio: u64,
        tx_video: u64,
        tx_audio: u64,
        rx_status: Value,
        tx_status: Value,
        states: Vec<String>,
        media: Value,
    }
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    let reader = tokio::spawn(async move {
        while let Some(Ok(m)) = ws.next().await {
            let mut s = s2.lock().unwrap();
            match &m {
                WsMsg::Binary(b) => {
                    let h = Header::parse(b).unwrap();
                    let body = b[h.hdr_len as usize..].to_vec();
                    match (h.kind, h.source) {
                        (KIND_VIDEO, 0) => s.rx_video.push((body, Instant::now())),
                        (KIND_AUDIO, 0) => s.rx_audio += 1,
                        (KIND_VIDEO, 0x80) => s.tx_video += 1,
                        (KIND_AUDIO, 0x80) => s.tx_audio += 1,
                        _ => {}
                    }
                }
                m => {
                    if let Some(v) = json_of(m) {
                        match v["type"].as_str().unwrap_or("") {
                            "rx.status" => s.rx_status = v,
                            "tx.status" => s.tx_status = v,
                            "tx.state" => s.states.push(v["state"].as_str().unwrap_or("").into()),
                            "rx.media" => s.media = v,
                            _ => {}
                        }
                    }
                }
            }
        }
    });

    // ---- uplink: declare, arm (confirmation), on air
    let mut up = Up::connect(addr, &tok).await;
    let hello = up.until(2.0, |v| v["type"] == "tx.hello").await.unwrap();
    assert_eq!(hello["slot"]["state"], "off");
    let r = up.request(json!({"type": "tx.stream", "id": 0, "video": {"codec": "h265"}, "audio": {"codec": "opus", "sample_rate": 48000, "channels": 2}})).await;
    assert_eq!(r["type"], "tx.ok");
    let bad = up.request(json!({"type": "tx.on_air", "id": 9, "confirm": "x"})).await;
    assert_eq!(bad["code"], "not_armed");
    let a = up.request(json!({"type": "tx.arm", "id": 1})).await;
    assert_eq!(a["type"], "tx.armed");
    assert_eq!(a["summary"]["tx_lo_hz"], 2405.5e6 - 1.25e6);
    assert!(!d.app.fake_tx.as_ref().unwrap().enabled(), "armed: nothing on air");
    let bad = up.request(json!({"type": "tx.on_air", "id": 3, "confirm": "wrong"})).await;
    assert_eq!(bad["code"], "not_confirmed");
    // a second uplink cannot take it without force
    let mut up2 = Up::connect(addr, &tok).await;
    let b = up2.request(json!({"type": "tx.arm", "id": 4})).await;
    assert_eq!(b["code"], "busy");
    drop(up2);
    let r = up.request(json!({"type": "tx.on_air", "id": 2, "confirm": a["nonce"]})).await;
    assert_eq!(r["state"], "on_air");
    assert!(up.until(2.0, |v| v["type"] == "tx.rate").await.is_some() || up.seen.iter().any(|v| v["type"] == "tx.rate"));
    let fake_tx = d.app.fake_tx.clone().unwrap();
    assert!(fake_tx.enabled());

    // ---- media for 8 s
    let sent = Mutex::new(HashMap::new());
    let t_media = Instant::now();
    send_media(&mut up, &units, 8.0, &sent).await;
    up.until(1.5, |_| false).await;
    let media_s = t_media.elapsed().as_secs_f64();

    // ---- what came back through the loop
    let st = d.app.tx[0].shared.status.lock().unwrap().clone();
    let (rxv, rxa, txv, txa, rxs, media, states) = {
        let s = seen.lock().unwrap();
        (s.rx_video.clone(), s.rx_audio, s.tx_video, s.tx_audio, s.rx_status.clone(), s.media.clone(), s.states.clone())
    };
    let sent = sent.into_inner().unwrap();
    let mut lat: Vec<f64> = rxv.iter().filter_map(|(b, t)| sent.get(b).map(|s| (*t - *s).as_secs_f64() * 1e3)).collect();
    lat.sort_by(f64::total_cmp);
    let matched = lat.len();
    eprintln!(
        "loop at {sr} S/s ({}): {} video AUs sent, RX {} video ({matched} identical to a sent AU) / {rxa} audio, preview {txv} video / {txa} audio in {media_s:.1} s; \
         uplink->RX video latency median {:.0} ms, max {:.0} ms",
        if real { "ffmpeg H.265 + Opus" } else { "synthetic" },
        sent.len(),
        rxv.len(),
        lat.get(matched / 2).copied().unwrap_or(f64::NAN),
        lat.last().copied().unwrap_or(f64::NAN),
    );
    eprintln!("tx.status: rates {} mux {} latency {} frames {}", st["rates"], st["mux"], st["latency"], st["frames"]);
    assert_eq!(rxs["locked"], true, "{rxs}");
    assert_eq!(rxs["service"]["name"], "M0XYZ");
    assert_eq!(media["video"]["codec"], "h265");
    assert_eq!(media["audio"]["codec"], "opus");
    assert!(rxv.len() > 150, "{}", rxv.len());
    assert!(matched as f64 > 0.95 * rxv.len() as f64, "AUs come back byte-identical: {matched} of {}", rxv.len());
    assert!(rxa > 300, "{rxa}");
    assert!(txv > 150 && txa > 100, "preview {txv} {txa}");
    assert!(lat[matched / 2] < 600.0, "median {}", lat[matched / 2]);
    assert!(states.contains(&"on_air".to_string()));
    assert_eq!(st["state"], "on_air");
    assert_eq!(st["frames"]["len_errors"], 0);
    assert_eq!(st["uplink"]["video_dropped"], 0, "{}", st["uplink"]);
    let ts_out = st["rates"]["ts_out_bps"].as_f64().unwrap();
    let cap = st["rates"]["ts_capacity_bps"].as_f64().unwrap();
    assert!((ts_out / cap - 1.0).abs() < 0.03, "TS out {ts_out} vs capacity {cap}");
    fake_tx.with_check(|c| {
        eprintln!("fake air: {} packets, {} null, cc errors {}, PCR backwards {}, PCR jitter {:.2} ms, service {:?}", c.packets, c.nulls, c.cc_errors, c.pcr_backwards, c.pcr_jitter_s() * 1e3, c.service());
        assert_eq!(c.cc_errors, 0);
        assert_eq!(c.pcr_backwards, 0);
        assert_eq!(c.service(), Some(("M0XYZ".into(), "M0XYZ".into())));
    });

    // ---- release (PTT), the carrier-only tone, off
    let r = up.request(json!({"type": "tx.release", "id": 5})).await;
    assert_eq!(r["state"], "armed");
    assert!(!fake_tx.enabled());
    let (c, _) = http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"carrier_only": true}))).await;
    assert_eq!(c, 200);
    let r = up.request(json!({"type": "tx.on_air", "id": 6, "confirm": a["nonce"]})).await;
    assert_eq!(r["state"], "on_air");
    assert!(fake_tx.carrier_only());
    assert!((fake_tx.loaded().1 - 1.25e6).abs() < 0.01, "the tone at the NCO offset");
    let r = up.request(json!({"type": "tx.off", "id": 7})).await;
    assert_eq!(r["state"], "off");
    assert!(!fake_tx.enabled());
    // ---- a dropped uplink stops TX at once
    http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"carrier_only": false}))).await;
    up.arm_on_air().await;
    assert!(fake_tx.enabled());
    drop(up);
    let (ok, t, v) = wait_state(addr, "off", 3.0).await;
    assert!(ok && v["reason"] == "disconnected", "{v}");
    eprintln!("uplink dropped: off after {:.0} ms", t * 1e3);
    assert!(!fake_tx.enabled());
    reader.abort();
    let a = d.app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}

#[tokio::test]
async fn heartbeat_and_hard_timeout_stop_tx() {
    let d = daemon(|c| {
        c.tx.tx.heartbeat_s = 2.0;
        c.tx.tx.timeout_s = 10.0;
        c.tx.tx.sym_rate = 125000.0;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.clone());
    let fake_tx = d.app.fake_tx.clone().unwrap();
    let mut up = Up::connect(addr, &tok).await;
    up.arm_on_air().await;
    assert!(fake_tx.enabled());
    assert_eq!(fake_tx.loaded().0, 125000.0);
    // heartbeats for 3 s: stays on air
    up.until(3.0, |_| false).await;
    assert_eq!(d.app.tx[0].shared.state().as_str(), "on_air");
    // the client hangs (connection open, no heartbeat)
    up.hb = false;
    let t = Instant::now();
    let mut reason = Value::Null;
    up.until(5.0, |v| {
        if v["type"] == "tx.state" && v["state"] == "off" {
            reason = v["reason"].clone();
            return true;
        }
        false
    })
    .await;
    let stop_s = t.elapsed().as_secs_f64();
    eprintln!("heartbeat stopped: TX off after {stop_s:.2} s (heartbeat_s 2)");
    assert_eq!(reason, "heartbeat");
    assert!(stop_s < 3.0, "{stop_s}");
    assert!(!fake_tx.enabled());
    // the hard timeout with heartbeats going
    up.hb = true;
    up.arm_on_air().await;
    let t = Instant::now();
    let v = up.until(13.0, |v| v["type"] == "tx.state" && v["state"] == "off").await.expect("timeout");
    let tt = t.elapsed().as_secs_f64();
    eprintln!("hard timeout 10 s: off after {tt:.2} s");
    assert_eq!(v["reason"], "timeout");
    assert!((9.5..11.0).contains(&tt), "{tt}");
    assert!(!fake_tx.enabled());
    // REST off by any admin
    up.arm_on_air().await;
    let (c, s) = http(addr, "POST", "/api/tx/0/off", Some(&tok), None).await;
    assert_eq!((c, s["state"].as_str()), (200, Some("off")));
    assert!(!fake_tx.enabled());
    let a = d.app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}

/// What the front end shows around arming (api.md 7.3, 7.5): the band in
/// the `tx.armed` summary, the arm timeout counting down in `tx.status`
/// (`arm_expires_in_s`, null when not armed), the AD9363 loopback in
/// `tx.status` and `/api/radio` (`--sim`: "digital", the simulated TX
/// feeds rx0), and the arm timeout itself.
#[tokio::test]
async fn armed_summary_countdown_loopback() {
    let d = daemon(|c| c.tx.arm_timeout_s = 6.0).await;
    let (addr, tok) = (d.addr, d.tok.clone());
    let (c, r) = http(addr, "GET", "/api/radio", None, None).await;
    assert_eq!((c, r["loopback"].as_str()), (200, Some("digital")), "{r}");
    let mut up = Up::connect(addr, &tok).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let (_, st) = http(addr, "GET", "/api/tx/0/status", None, None).await;
    assert!(st["arm_expires_in_s"].is_null(), "off: {st}");
    assert_eq!(st["loopback"], "digital", "off: {st}");
    let a = up.request(json!({"type": "tx.arm", "id": 1})).await;
    assert_eq!(a["type"], "tx.armed", "{a}");
    let s = &a["summary"];
    assert_eq!((s["band_min_hz"].as_f64(), s["band_max_hz"].as_f64()), (Some(2401.5e6), Some(2409.5e6)), "{a}");
    assert_eq!(s["arm_timeout_s"], 6.0);
    assert_eq!(a["expires_in"], 6.0);
    let first = up.until(2.0, |v| v["type"] == "tx.status" && v["state"] == "armed").await.expect("armed status");
    assert_eq!(first["loopback"], "digital", "{first}");
    let t0 = first["arm_expires_in_s"].as_f64().unwrap();
    assert!(t0 > 4.5 && t0 <= 6.0, "{t0}");
    let tm0 = first["time"].as_f64().unwrap();
    let later = up.until(3.0, |v| v["type"] == "tx.status" && v["time"].as_f64().unwrap() > tm0 + 1.5).await.expect("armed status");
    let t1 = later["arm_expires_in_s"].as_f64().unwrap();
    let dt = later["time"].as_f64().unwrap() - tm0;
    assert!((t0 - t1 - dt).abs() < 0.25, "counts down with the time: {t0} -> {t1} in {dt} s");
    // on air: no countdown; released: it starts again
    let r = up.request(json!({"type": "tx.on_air", "id": 2, "confirm": a["nonce"]})).await;
    assert_eq!(r["state"], "on_air");
    let on = up.until(2.0, |v| v["type"] == "tx.status" && v["state"] == "on_air").await.expect("on-air status");
    assert!(on["arm_expires_in_s"].is_null(), "{on}");
    let r = up.request(json!({"type": "tx.release", "id": 3})).await;
    assert_eq!(r["state"], "armed");
    let rel = up.until(2.0, |v| v["type"] == "tx.status" && v["state"] == "armed").await.expect("armed status");
    assert!(rel["arm_expires_in_s"].as_f64().unwrap() > 4.5, "{rel}");
    // the arm timeout: off
    let off = up.until(8.0, |v| v["type"] == "tx.state" && v["state"] == "off").await.expect("arm timeout");
    assert_eq!(off["reason"], "arm_timeout");
    let a2 = d.app.clone();
    tokio::task::spawn_blocking(move || a2.shutdown()).await.unwrap();
}

/// 8PSK and short FECFRAMEs through the loop (TX core 1.2 into RX core
/// 2.1, 1.14): the plan follows the code, every frame on the fake air is
/// the configured code with its own length and no header error, and the
/// RX slot's MODCOD auto finds 8psk2/3 short pilots by a PLS hint and
/// decodes the media. A TX core 1.1 refuses the code (400).
#[tokio::test]
async fn tx_8psk_short_loop() {
    let sr = 1e6;
    let d = daemon(|c| {
        c.tx.tx.sym_rate = sr;
        c.tx.tx.offset_hz = 1.25e6;
        c.tx.tx.modcod = ModcodSel::Fixed("8psk2/3".parse().unwrap());
        c.tx.tx.pilots = true;
        c.tx.tx.short = true;
        c.rx0.rx.sym_rate = sr;
        c.rx0.rx.offset_hz = 1.25e6;
        c.rx0.rx.auto_start = true;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.clone());
    let (c, plan) = http(addr, "GET", "/api/tx/plan", None, None).await;
    assert_eq!((c, plan["modcod"].as_str(), plan["short"].as_bool(), plan["pilots"].as_bool()), (200, Some("8psk2/3"), Some(true), Some(true)), "{plan}");
    assert_eq!(plan["frame_ms"], 5.598);
    // (10632 - 80) bits per 5598 symbols
    assert_eq!(plan["ts_capacity_bps"], (sr * 10552.0 / 5598.0).round());
    let (c, q) = http(addr, "GET", "/api/tx/plan?modcod=qpsk1/2&short=1&pilots=0", None, None).await;
    assert_eq!((c, q["short"].as_bool(), q["frame_ms"].as_f64()), (200, Some(true), Some(8.19)), "{q}");
    let (c, q) = http(addr, "GET", "/api/tx/plan?modcod=8psk3/4%20short", None, None).await;
    assert_eq!((c, q["modcod"].as_str(), q["short"].as_bool()), (200, Some("8psk3/4"), Some(true)), "{q}");
    let (c, _) = http(addr, "GET", "/api/tx/plan?modcod=qpsk9/10&short=1", None, None).await;
    assert_eq!(c, 400);
    let (c, e) = http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"modcod": "8psk9/10"}))).await;
    assert_eq!(c, 400, "short 9/10: {e}");

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws.send(WsMsg::Text(json!({"type": "subscribe", "streams": ["rx0.status", "rx0.video", "tx0.status"]}).to_string().into()))
        .await
        .unwrap();
    let fake_tx = d.app.fake_tx.clone().unwrap();
    fake_tx.keep_frames(true);
    let mut up = Up::connect(addr, &tok).await;
    let r = up.request(json!({"type": "tx.stream", "id": 0, "video": {"codec": "h265"}, "audio": {"codec": "opus", "sample_rate": 48000, "channels": 2}})).await;
    assert_eq!(r["type"], "tx.ok");
    let a = up.arm_on_air().await;
    assert_eq!((a["summary"]["modcod"].as_str(), a["summary"]["short"].as_bool()), (Some("8psk2/3"), Some(true)), "{a}");
    let units = synthetic_units(6.0);
    let sent = Mutex::new(HashMap::new());
    let reader = tokio::spawn(async move {
        let (mut rx, mut tx, mut video) = (Value::Null, Value::Null, 0u32);
        // (until the media ends: then the heartbeats stop, and the TX)
        let end = Instant::now() + Duration::from_secs_f64(6.2);
        while Instant::now() < end {
            let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(200), ws.next()).await else { continue };
            match &m {
                WsMsg::Binary(b) => video += (Header::parse(b).unwrap().kind == KIND_VIDEO) as u32,
                m => {
                    if let Some(v) = json_of(m) {
                        match v["type"].as_str().unwrap_or("") {
                            "rx.status" if v["locked"] == true => rx = v,
                            "tx.status" if v["state"] == "on_air" => tx = v,
                            _ => {}
                        }
                    }
                }
            }
        }
        (rx, tx, video)
    });
    send_media(&mut up, &units, 6.0, &sent).await;
    let (rx, tx, video) = reader.await.unwrap();
    assert_eq!((tx["modcod"].as_str(), tx["short"].as_bool()), (Some("8psk2/3"), Some(true)), "{tx}");
    assert_eq!((rx["modcod"].as_str(), rx["pilots"].as_bool(), rx["short"].as_bool()), (Some("8psk2/3"), Some(true), Some(true)), "{rx}");
    assert_eq!((rx["counters"]["crc_errors"].as_u64(), rx["counters"]["ts_cc_errors"].as_u64()), (Some(0), Some(0)), "{rx}");
    assert!(video >= 50, "rx0 video access units: {video}");
    let (data, _, len_err, hdr_err) = fake_tx.counters();
    assert_eq!((len_err, hdr_err), (0, 0));
    let frames = fake_tx.frames();
    assert!(data > 500 && frames.iter().all(|f| f.1 == "8psk2/3 short".parse().unwrap() && f.2), "{data} frames");
    // the frames follow each other at the short 8PSK frame's air time
    let w = &frames[frames.len() - 40..];
    let dt = (w[w.len() - 1].0 - w[0].0) / (w.len() - 1) as f64;
    assert!((dt - 5598.0).abs() < 1.0, "{dt} us per frame");
    eprintln!("8psk2/3 short pilots loop: {data} frames, rx0 video {video}");
    up.request(json!({"type": "tx.release", "id": 7})).await;
    let a = d.app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();

    // TX core 1.1: 8PSK and short frames refused
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: "qpsk1/2".parse().unwrap(), pilots: false, sym_rate: 333_333.333, gold: 0, offset_hz: 0.0, esn0_db: 9.0, adc_rate: 12e6,
        ts: TsSource::Synth(Box::new(Synth::new(400e3))),
    });
    let mut hw = Hardware::with_fake(fake);
    hw.fake_tx.as_ref().unwrap().set_version(0x0001_0001);
    hw.tx_version = Some(0x0001_0001);
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    let app = App::new(cfg, hw);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    let tok = l["token"].as_str().unwrap().to_string();
    let (c, info) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!((c, info["tx_core"]["short_frames"].as_bool(), info["tx_core"]["modcods"].as_array().unwrap().len()), (200, Some(false), 11));
    let (c, e) = http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"modcod": "8psk2/3"}))).await;
    assert_eq!(c, 400, "{e}");
    assert!(e["error"].as_str().unwrap().contains("need TX core 1.2"), "{e}");
    let (c, _) = http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"short": true}))).await;
    assert_eq!(c, 400);
    let (c, _) = http(addr, "PUT", "/api/tx/0/config", Some(&tok), Some(json!({"modcod": "qpsk3/4"}))).await;
    assert_eq!(c, 200);
    tokio::task::spawn_blocking(move || app.shutdown()).await.unwrap();
}
