//! End to end on the host: the daemon (router, slots, spectrum) against
//! the simulated DVB-S2 receiver (MockRegs register / DMA models carrying
//! a real H.265 + AAC transport stream made by ffmpeg, or the generated
//! test stream without ffmpeg), driven over HTTP and the WebSocket like
//! the front end: login and roles, MODCOD auto scan, status, constellation,
//! spectrum, video / audio access units, TS over UDP, loss of signal and
//! re-acquisition, a core held by another process, shutdown.

use futures_util::{SinkExt, StreamExt};
use plutosat_dsp::modcod::{ts_bitrate, Modcod};
use plutosatd::app::{App, Hardware};
use plutosatd::config::Config;
use plutosatd::proto::{Header, FLAG_DISCONT, FLAG_KEY, KIND_AUDIO, KIND_CONSTELLATION, KIND_SPECTRUM, KIND_VIDEO};
use plutosatd::rx::fake::{FakeRxDevice, FakeSignal, Synth, TsSource};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;

const SYM_RATE: f64 = 2e6;

fn truth() -> (Modcod, bool) {
    ("qpsk3/4".parse().unwrap(), true)
}

/// H.265 + AAC, 640x360, 300 kbit/s video (None without ffmpeg / x265).
fn h265_ts() -> Option<Vec<u8>> {
    let d = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("plutosatd-e2e");
    std::fs::create_dir_all(&d).ok()?;
    let f = d.join("h265.ts");
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=640x360:rate=25", "-f", "lavfi", "-i", "sine=frequency=800:sample_rate=48000"])
        .args(["-t", "8", "-pix_fmt", "yuv420p", "-c:v", "libx265", "-x265-params", "log-level=error:keyint=25", "-b:v", "300k"])
        .args(["-c:a", "aac", "-b:a", "64k", "-f", "mpegts", "-muxrate", "500k"])
        .arg(&f)
        .status()
        .ok()?;
    st.success().then(|| std::fs::read(&f).ok()).flatten()
}

async fn http(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value, String) {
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
    (code, serde_json::from_str(body).unwrap_or(Value::Null), head.to_string())
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn send(ws: &mut Ws, v: Value) {
    ws.send(WsMsg::Text(v.to_string().into())).await.unwrap();
}

/// Read messages until `f` says done (or the timeout).
async fn until(ws: &mut Ws, secs: f64, mut f: impl FnMut(&WsMsg) -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        let left = end - Instant::now();
        match tokio::time::timeout(left, ws.next()).await {
            Ok(Some(Ok(m))) => {
                if f(&m) {
                    return true;
                }
            }
            _ => return false,
        }
    }
    false
}

fn json_of(m: &WsMsg) -> Option<Value> {
    match m {
        WsMsg::Text(t) => serde_json::from_str(t.as_str()).ok(),
        _ => None,
    }
}

#[tokio::test]
async fn daemon_end_to_end() {
    let (m, pilots) = truth();
    let rate = ts_bitrate(m, pilots, SYM_RATE);
    let real = h265_ts();
    let ts = match real.clone() {
        Some(d) => TsSource::file(d, 500e3),
        None => {
            eprintln!("no ffmpeg/x265: generated test stream");
            TsSource::Synth(Box::new(Synth::new(rate)))
        }
    };
    let fake = FakeRxDevice::new(FakeSignal { modcod: m, pilots, sym_rate: SYM_RATE, gold: 0, offset_hz: 15e3, esn0_db: 9.0, adc_rate: 12e6, ts });
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });

    // ---- REST: info, roles
    let (c, info, _) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!(c, 200);
    assert_eq!(info["hardware"], "sim");
    // RX core 2.1 (the simulated core's default): two receive slots, 8PSK
    // and short frames; TX core 1.2
    assert_eq!(info["rx_slots"][1]["available"], true);
    assert_eq!(info["rx_core"]["slots"], 2);
    assert_eq!(info["rx_core"]["version"], "2.1.0");
    assert_eq!(info["modcods"].as_array().unwrap().len(), 17);
    assert_eq!((info["modcods"][11].as_str(), info["short_frames"].as_bool()), (Some("8psk3/5"), Some(true)));
    assert_eq!((info["tx_core"]["version_reg"].as_str(), info["tx_core"]["short_frames"].as_bool()), (Some("0x00010002"), Some(true)));
    assert_eq!(info["tx_core"]["modcods"].as_array().unwrap().len(), 17);
    assert_eq!(info["sym_rate"]["total_max"], 2.28e6);
    assert!(info["clock"]["mono_us"].as_i64().unwrap() > 0);
    let (c, s, _) = http(addr, "GET", "/api/session", None, None).await;
    assert_eq!((c, s["role"].as_str()), (200, Some("user")));
    let (c, _, _) = http(addr, "PUT", "/api/radio", None, Some(json!({"rx_lo_hz": 1e9}))).await;
    assert_eq!(c, 403, "radio needs admin");
    let (c, _, _) = http(addr, "POST", "/api/login", None, Some(json!({"password": "nope"}))).await;
    assert_eq!(c, 401);
    let (c, l, head) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    assert_eq!((c, l["role"].as_str()), (200, Some("admin")));
    assert!(head.contains("plutosat_session="));
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());
    let (c, r, _) = http(addr, "PUT", "/api/radio", t, Some(json!({"rx_lo_hz": 745e6, "gain_mode": "manual", "gain_db": 30}))).await;
    assert_eq!((c, r["rx_lo_hz"].as_f64()), (200, Some(745e6)));
    // 12 MS/s / (2 x 1.1 MS/s) = 5.45: no integer decimation near it
    let (c, e, _) = http(addr, "PUT", "/api/rx/0/config", t, Some(json!({"sym_rate": 1100000}))).await;
    assert_eq!(c, 400);
    assert!(e["error"].as_str().unwrap().contains("sym_rate"), "{e}");
    let (c, e, _) = http(addr, "GET", "/api/info", None, None).await;
    assert!(c == 200 && e["sym_rate"]["min"].as_f64().unwrap() < 33334.0, "the DDC's CIC: low rates: {e}");
    let (c, _, _) = http(addr, "GET", "/api/rx/7", t, None).await;
    assert_eq!(c, 404);

    // ---- configure: MODCOD auto, offset; UDP output
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let uaddr = udp.local_addr().unwrap();
    let (c, _, _) = http(addr, "PUT", "/api/rx/0/udp", t, Some(json!({"enabled": true, "dest": uaddr.to_string()}))).await;
    assert_eq!(c, 200);
    let (c, cfgv, _) = http(
        addr,
        "PUT",
        "/api/rx/0/config",
        t,
        Some(json!({"sym_rate": SYM_RATE, "offset_hz": 15e3, "modcod": "auto", "scan": {"min_dwell_s": 0.3}})),
    )
    .await;
    assert_eq!(c, 200, "{cfgv}");

    // ---- WebSocket
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws?token={tok}")).await.unwrap();
    let mut hello = Value::Null;
    until(&mut ws, 2.0, |m| {
        hello = json_of(m).unwrap_or_default();
        true
    })
    .await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["role"], "admin");
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status", "rx0.constellation", "rx0.video", "rx0.audio", "spectrum", "nope"],
                         "spectrum": {"bins": 1024, "format": "u8"}}))
    .await;
    let t0 = Instant::now();
    let (c, _, _) = http(addr, "POST", "/api/rx/0/start", t, None).await;
    assert_eq!(c, 200);

    // scan until locked
    let mut saw_scan = false;
    let mut status = Value::Null;
    let mut got_error = false;
    let mut first_video: Option<Header> = None;
    let locked = until(&mut ws, 30.0, |m| {
        if let WsMsg::Binary(b) = m {
            let h = Header::parse(b).unwrap();
            if h.kind == KIND_VIDEO && first_video.is_none() {
                first_video = Some(h);
            }
        }
        if let Some(v) = json_of(m) {
            if v["type"] == "error" {
                got_error = true;
            }
            if v["type"] == "rx.status" {
                if v["state"] == "searching_modcod" && v["scan"].is_object() {
                    saw_scan = true;
                }
                if v["locked"] == true {
                    status = v;
                    return true;
                }
            }
        }
        false
    })
    .await;
    assert!(locked, "no lock");
    let lock_s = t0.elapsed().as_secs_f64();
    assert!(saw_scan && got_error);
    assert_eq!(status["modcod"], m.name());
    assert_eq!(status["pilots"], pilots);
    assert_eq!(status["modcod_auto"], true);
    eprintln!("MODCOD auto: locked {} pilots {} after {lock_s:.2} s", status["modcod"], status["pilots"]);

    // ---- streams: video (key first, discontinuity), audio, constellation, spectrum, media info, status
    let (mut nv, mut na, mut nc, mut ns) = (0, 0, 0, 0);
    let mut media = Value::Null;
    let mut last = Value::Null;
    let mut vbytes = 0usize;
    until(&mut ws, 4.0, |m| {
        match m {
            WsMsg::Binary(b) => {
                let h = Header::parse(b).unwrap();
                match h.kind {
                    KIND_VIDEO => {
                        if first_video.is_none() {
                            first_video = Some(h);
                        } else {
                            assert!(h.flags & FLAG_DISCONT == 0, "no discontinuity while locked (seq {})", h.seq);
                        }
                        nv += 1;
                        vbytes += b.len() - h.hdr_len as usize;
                    }
                    KIND_AUDIO => na += 1,
                    KIND_CONSTELLATION => {
                        assert_eq!(h.extra, 1024);
                        assert_eq!(b.len(), 24 + 4096);
                        nc += 1;
                    }
                    KIND_SPECTRUM => {
                        assert_eq!(h.extra, 1024);
                        assert_eq!(b.len(), 56 + 1024);
                        assert_eq!(b[51] & 1, 1, "simulated");
                        ns += 1;
                    }
                    _ => {}
                }
            }
            m => {
                if let Some(v) = json_of(m) {
                    if v["type"] == "rx.media" {
                        media = v;
                    } else if v["type"] == "rx.status" {
                        last = v;
                    }
                }
            }
        }
        false
    })
    .await;
    eprintln!("4 s: {nv} video AUs ({vbytes} bytes), {na} audio frames, {nc} constellations, {ns} spectra");
    let fv = first_video.expect("no video");
    assert!(fv.flags & FLAG_KEY != 0 && fv.flags & FLAG_DISCONT != 0, "video starts on a key frame with the flag");
    assert!(nv >= 60 && na >= 100, "{nv} {na}");
    assert!((15..=25).contains(&nc), "constellation ~5 Hz: {nc}");
    assert!(ns >= 30, "spectrum ~15 Hz: {ns}");
    if real.is_some() {
        assert_eq!(media["video"]["codec"], "h265");
        assert!(media["video"]["codec_string"].as_str().unwrap().starts_with("hev1.1.6.L"), "{media}");
        assert_eq!(media["audio"]["codec_string"], "mp4a.40.2");
    } else {
        assert_eq!(media["video"]["codec"], "h264");
        assert_eq!(media["service"]["name"], "SIM");
    }
    assert_eq!(last["state"], "locked");
    assert!(last["llrq"]["frames"].as_u64().unwrap() > 0, "{}", last["llrq"]);
    assert_eq!(last["llrq"]["qhi"], 2, "{}", last["llrq"]);
    // rx0 runs at 2 MS/s: rx1 at 333 kS/s would exceed what the two slots
    // take together (2.28 MS/s); 250 kS/s fits
    let (c, e, _) = http(addr, "PUT", "/api/rx/1/config", t, Some(json!({"sym_rate": 333000}))).await;
    assert_eq!(c, 400, "{e}");
    assert!(e["error"].as_str().unwrap().contains("together"), "{e}");
    let (c, e, _) = http(addr, "POST", "/api/rx/1/start", t, None).await;
    assert_eq!(c, 409, "{e}");
    let (c, e, _) = http(addr, "PUT", "/api/rx/1/config", t, Some(json!({"sym_rate": 250000}))).await;
    assert_eq!(c, 200, "{e}");
    let (c, e, _) = http(addr, "POST", "/api/rx/1/start", t, None).await;
    assert_eq!((c, e["running"].as_bool()), (200, Some(true)), "{e}");
    let (c, e, _) = http(addr, "POST", "/api/rx/1/stop", t, None).await;
    assert_eq!(c, 200, "{e}");
    assert!(fake.slot_enabled(0) && !fake.slot_enabled(1), "rx0 runs on");
    assert!((last["freq_hz"].as_f64().unwrap()).abs() < 1.0, "offset compensated: {}", last["freq_hz"]);
    assert!((last["esn0_db"].as_f64().unwrap() - 9.0).abs() < 0.5);
    assert!(last["mer_db"].as_f64().unwrap() > 7.0);
    assert!(last["ber_pre"].as_f64().unwrap() > 0.0);
    assert!(last["ts_rate_pps"].as_f64().unwrap() > 1000.0, "{}", last["ts_rate_pps"]);
    assert_eq!(last["counters"]["crc_errors"], 0);
    assert_eq!(last["counters"]["lost"], 0);

    // ---- UDP output
    let mut buf = [0u8; 2048];
    let n = tokio::time::timeout(Duration::from_secs(2), udp.recv(&mut buf)).await.unwrap().unwrap();
    assert_eq!(n % 188, 0);
    assert!(buf[..n].chunks(188).all(|p| p[0] == 0x47));

    // ---- loss of signal and re-acquisition (MODCOD kept: no rescan)
    fake.set_present(false);
    assert!(until(&mut ws, 5.0, |m| json_of(m).is_some_and(|v| v["type"] == "rx.status" && v["locked"] == false)).await);
    fake.set_present(true);
    let mut relocked = false;
    let mut disc_after = false;
    until(&mut ws, 10.0, |m| {
        if let Some(v) = json_of(m) {
            if v["type"] == "rx.status" && v["locked"] == true {
                assert_eq!(v["modcod"], m_name());
                relocked = true;
            }
        }
        if let WsMsg::Binary(b) = m {
            let h = Header::parse(b).unwrap();
            if relocked && h.kind == KIND_VIDEO {
                disc_after = h.flags & FLAG_DISCONT != 0 && h.flags & FLAG_KEY != 0;
                return true;
            }
        }
        false
    })
    .await;
    assert!(relocked && disc_after, "relock {relocked}, discontinuity {disc_after}");

    // ---- latency stats
    let (_, st, _) = http(addr, "GET", "/api/stats", t, None).await;
    eprintln!("latency (host): {}", st["media_latency"]);
    assert!(st["media_latency"]["count"].as_u64().unwrap() > 50);

    // ---- stop; the core is in use by another process
    let (c, _, _) = http(addr, "POST", "/api/rx/0/stop", t, None).await;
    assert_eq!(c, 200);
    assert!(!fake.enabled());
    fake.busy.store(true, std::sync::atomic::Ordering::SeqCst);
    let (c, e, _) = http(addr, "POST", "/api/rx/0/start", t, None).await;
    assert_eq!(c, 409, "{e}");
    fake.busy.store(false, std::sync::atomic::Ordering::SeqCst);
    let (c, _, _) = http(addr, "POST", "/api/rx/0/start", t, None).await;
    assert_eq!(c, 200);
    assert!(fake.enabled());

    // ---- shutdown leaves the core idle
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
    assert!(!fake.enabled());
    let _ = Arc::strong_count(&app);
}

fn m_name() -> &'static str {
    truth().0.name()
}

#[tokio::test]
async fn fixed_modcod_and_login_required() {
    let (m, pilots) = ("qpsk1/2".parse::<Modcod>().unwrap(), false);
    let rate = ts_bitrate(m, pilots, SYM_RATE);
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m,
        pilots,
        sym_rate: SYM_RATE,
        gold: 7,
        offset_hz: 0.0,
        esn0_db: 6.0,
        adc_rate: 12e6,
        ts: TsSource::Synth(Box::new(Synth::new(rate))),
    });
    let mut cfg = Config::default();
    cfg.auth.user_password = "u".into();
    cfg.auth.admin_password = "a".into();
    cfg.rx0.rx.sym_rate = SYM_RATE;
    cfg.rx0.rx.modcod = plutosatd::config::ModcodSel::Fixed(m);
    cfg.rx0.rx.gold = 7;
    cfg.rx0.rx.auto_start = true;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    app.auto_start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (c, _, _) = http(addr, "GET", "/api/rx/0", None, None).await;
    assert_eq!(c, 401);
    assert!(tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.is_err(), "ws needs a login");
    let (_, l, _) = http(addr, "POST", "/api/login", None, Some(json!({"password": "u"}))).await;
    assert_eq!(l["role"], "user");
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());
    let (c, _, _) = http(addr, "PUT", "/api/rx/0/udp", t, Some(json!({"enabled": false}))).await;
    assert_eq!(c, 403, "UDP output needs admin");
    // fixed MODCOD: locked within a few frames, no scan
    let end = Instant::now() + Duration::from_secs(5);
    let mut st = Value::Null;
    while Instant::now() < end {
        st = http(addr, "GET", "/api/rx/0/status", t, None).await.1;
        if st["locked"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(st["locked"], true, "{st}");
    assert_eq!(st["modcod_auto"], false);
    assert!(st["scan"].is_null());
    assert_eq!(st["service"]["name"], "SIM");
    // a wrong Gold code: no lock
    let (c, _, _) = http(addr, "PUT", "/api/rx/0/config", t, Some(json!({"gold": 8}))).await;
    assert_eq!(c, 200);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let st = http(addr, "GET", "/api/rx/0/status", t, None).await.1;
    assert_eq!(st["state"], "searching", "{st}");
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
    assert!(!fake.enabled());
}

/// Regression (found with `plutosatd --sim` and a `sim_ts` file): retune
/// away and back within about a second; the slot locks again and the
/// service and media information must come back. (They stayed null: the
/// simulated receiver's file pacing restarted its clock with every core
/// restart but kept its packet count, so only null packets went out.)
#[tokio::test]
async fn quick_retune_recovers_service_and_media() {
    let (m, pilots) = ("qpsk2/3".parse::<Modcod>().unwrap(), false);
    let sr = 333_333.0;
    let rate = ts_bitrate(m, pilots, sr);
    // a TS "file": 6 s of the generated stream at 80 % of the channel
    let mut syn = Synth::new(rate * 0.8);
    let mut file = Vec::new();
    let mut p = [0u8; 188];
    for _ in 0..(6.0 * rate * 0.8 / 8.0 / 188.0) as usize {
        syn.next_packet(&mut p);
        file.extend_from_slice(&p);
    }
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m,
        pilots,
        sym_rate: sr,
        gold: 0,
        offset_hz: 0.0,
        esn0_db: 9.0,
        adc_rate: 12e6,
        ts: TsSource::file(file, rate * 0.8),
    });
    let mut cfg = Config::default();
    cfg.rx0.rx.sym_rate = 333000.0;
    cfg.rx0.rx.auto_start = true;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    app.auto_start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status", "rx0.video", "rx0.audio"]})).await;
    let (ok, st, media) = service_back(&mut ws, 30.0).await;
    assert!(ok, "first lock: {st} {media}");
    // run a while: the old pacing bug then gave as many seconds of null packets
    tokio::time::sleep(Duration::from_secs(5)).await;
    for (away, wait_ms) in [(1.2e6, 1000u64), (-700e3, 400), (2.5e6, 2000)] {
        let (c, _, _) = http(addr, "PUT", "/api/rx/0/config", None, Some(json!({"offset_hz": away}))).await;
        assert_eq!(c, 200);
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        let (c, _, _) = http(addr, "PUT", "/api/rx/0/config", None, Some(json!({"offset_hz": 0.0}))).await;
        assert_eq!(c, 200);
        let t = Instant::now();
        // the restart's rx.config, then a fresh rx.media
        assert!(until(&mut ws, 2.0, |m| json_of(m).is_some_and(|v| v["type"] == "rx.config" && v["config"]["offset_hz"] == 0.0)).await);
        let (ok, st, media) = service_back(&mut ws, 3.0).await;
        assert!(ok, "after retune to {away} for {wait_ms} ms: no service / media within 3 s: {st} {media}");
        eprintln!("retune {away:+} Hz for {wait_ms} ms: service back after {:.2} s", t.elapsed().as_secs_f64());
    }
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}

async fn service_back(ws: &mut Ws, secs: f64) -> (bool, Value, Value) {
    let mut st = Value::Null;
    let mut media = Value::Null;
    let ok = until(ws, secs, |msg| {
        if let Some(v) = json_of(msg) {
            if v["type"] == "rx.status" {
                st = v;
            } else if v["type"] == "rx.media" {
                media = v;
            }
        }
        st["locked"] == true && st["service"]["name"] == "SIM" && media["service"]["name"] == "SIM" && !media["video"].is_null()
    })
    .await;
    (ok, st, media)
}

/// MODCOD auto with the PLS decoder (core 1.2) and without it (1.1): the
/// same signal (qpsk1/4 pilots, the last of the 22 hypotheses) is found
/// both ways, with PLS by the hint after the header search's second step
/// (pilots on); a misread (8PSK) hint is not tried and the sweep after
/// the quiet header search passes finds the code.
#[tokio::test]
async fn modcod_auto_with_and_without_pls() {
    let (m, pilots) = ("qpsk1/4".parse::<Modcod>().unwrap(), true);
    let sr = 1e6;
    let rate = ts_bitrate(m, pilots, sr);
    let mut times = Vec::new();
    for version in [0x0002_0000u32, 0x0001_0200, 0x0001_0100] {
        let fake = FakeRxDevice::new(FakeSignal {
            modcod: m,
            pilots,
            sym_rate: sr,
            gold: 0,
            offset_hz: 0.0,
            esn0_db: 9.0,
            adc_rate: 12e6,
            ts: TsSource::Synth(Box::new(Synth::new(rate))),
        });
        fake.set_version(version);
        let mut cfg = Config::default();
        cfg.rx0.rx.sym_rate = sr;
        cfg.rx0.rx.auto_start = true;
        let app = App::new(cfg, Hardware::with_fake(fake.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let r = plutosatd::api::router(app.clone());
        tokio::spawn(async move { axum::serve(listener, r).await });
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status"]})).await;
        let t0 = Instant::now();
        app.auto_start().await;
        let (mut st, mut scan, mut events) = (Value::Null, Value::Null, Vec::new());
        let ok = until(&mut ws, 20.0, |msg| {
            if let Some(v) = json_of(msg) {
                if v["type"] == "event" {
                    events.push(v["message"].as_str().unwrap_or("").to_string());
                }
                if v["type"] == "rx.status" {
                    if v["scan"].is_object() {
                        scan = v["scan"].clone();
                    }
                    if v["locked"] == true {
                        st = v;
                        return true;
                    }
                }
            }
            false
        })
        .await;
        let dt = t0.elapsed().as_secs_f64();
        assert!(ok, "core {version:x}: no lock: {st} {events:?}");
        assert_eq!((st["modcod"].as_str(), st["pilots"].as_bool()), (Some(m.name()), Some(pilots)));
        if version >= 0x0001_0200 {
            assert_eq!(scan["pls"], true, "{scan}");
            assert_eq!((scan["mode"].as_str(), scan["count"].as_u64()), (Some("headers"), Some(2)), "{scan}");
            assert!(events.iter().any(|e| e.contains("PLS hint: trying qpsk1/4 pilots")), "{events:?}");
            let p = &st["pls"];
            assert_eq!(p["data"]["modcod"], "qpsk1/4", "{p}");
            assert_eq!((p["data"]["pilots"].as_bool(), p["data"]["matches"].as_bool()), (Some(true), Some(true)), "{p}");
            assert!(p["seen"].as_array().unwrap().iter().any(|s| s == "qpsk1/4"), "{p}");
        } else {
            assert_eq!(scan["pls"], false, "{scan}");
            assert_eq!((scan["mode"].as_str(), scan["count"].as_u64()), (Some("sweep"), Some(22)), "{scan}");
            assert!(st["pls"].is_null(), "no PLS decoder: {st}");
        }
        eprintln!("core {version:08x}: qpsk1/4 pilots found after {dt:.2} s");
        times.push(dt);
        if version >= 0x0001_0200 {
            // the transmitter switches to qpsk2/3 without pilots, and the
            // decoder misreads it as 8PSK: the hint is not tried, the scan
            // finds qpsk2/3 itself; the status shows the decoder's reading
            fake.set_pls_code(Some(13));
            fake.set_modcod("qpsk2/3".parse().unwrap(), false);
            let t1 = Instant::now();
            let (mut st2, mut last, mut sweep) = (Value::Null, Value::Null, false);
            until(&mut ws, 25.0, |msg| {
                if let Some(v) = json_of(msg) {
                    if v["type"] == "rx.status" && v["scan"]["last_decode"].is_object() {
                        last = v["scan"]["last_decode"].clone();
                    }
                    sweep |= v["type"] == "rx.status" && v["scan"]["mode"] == "sweep";
                    if v["type"] == "rx.status" && v["locked"] == true && v["modcod"] == "qpsk2/3" && v["pls"]["data"]["modcod"] == "8psk2/3" {
                        st2 = v;
                        return true;
                    }
                }
                false
            })
            .await;
            assert!(!st2.is_null(), "qpsk2/3 not found");
            assert!(sweep, "found by the sweep");
            assert_eq!((last["modcod"].as_str(), last["supported"].as_bool()), (Some("8psk2/3"), Some(false)), "{last}");
            let p = &st2["pls"]["data"];
            assert_eq!((p["supported"].as_bool(), p["matches"].as_bool()), (Some(false), Some(false)), "{p}");
            eprintln!("MODCOD change with a misread PLS: qpsk2/3 found after {:.2} s", t1.elapsed().as_secs_f64());
        }
        let a = app.clone();
        tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
    }
    assert!(times[0] < times[2] && times[1] < times[2], "PLS scan not faster: {times:?}");
}

/// MODCOD auto with the PLS decoder hearing no header (a signal below its
/// confidence whose frames still decode): the header search (pilots off /
/// on) runs `sweep_after` quiet passes, then the full sweep finds the code
/// (qpsk3/4 pilots: its 4th step); the status says which mode runs.
#[tokio::test]
async fn modcod_auto_header_search_falls_back_to_the_sweep() {
    let (m, pilots) = ("qpsk3/4".parse::<Modcod>().unwrap(), true);
    let sr = 1e6;
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m,
        pilots,
        sym_rate: sr,
        gold: 0,
        offset_hz: 0.0,
        esn0_db: 9.0,
        adc_rate: 12e6,
        ts: TsSource::Synth(Box::new(Synth::new(ts_bitrate(m, pilots, sr)))),
    });
    fake.set_pls_quiet(true);
    let mut cfg = Config::default();
    cfg.rx0.rx.sym_rate = sr;
    cfg.rx0.rx.auto_start = true;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status"]})).await;
    let t0 = Instant::now();
    app.auto_start().await;
    let (mut st, mut modes, mut events, mut quiet) = (Value::Null, Vec::<String>::new(), Vec::new(), 0);
    let ok = until(&mut ws, 20.0, |msg| {
        if let Some(v) = json_of(msg) {
            if v["type"] == "event" {
                events.push(v["message"].as_str().unwrap_or("").to_string());
            }
            if v["type"] == "rx.status" {
                if let Some(md) = v["scan"]["mode"].as_str() {
                    if modes.last().map(|x| x.as_str()) != Some(md) {
                        modes.push(md.to_string());
                    }
                    quiet = quiet.max(v["scan"]["quiet_passes"].as_u64().unwrap_or(0));
                    assert!(v["scan"]["last_decode"].is_null(), "{v}");
                }
                if v["locked"] == true {
                    st = v;
                    return true;
                }
            }
        }
        false
    })
    .await;
    let dt = t0.elapsed().as_secs_f64();
    assert!(ok, "no lock: {events:?}");
    assert_eq!((st["modcod"].as_str(), st["pilots"].as_bool()), (Some(m.name()), Some(pilots)));
    assert_eq!(modes, ["headers", "sweep"], "{events:?}");
    assert_eq!(quiet, 2, "the third quiet pass starts the sweep");
    assert!(events.iter().any(|e| e.starts_with("no usable PLS header in 3 header search passes")), "{events:?}");
    eprintln!("no PLS header: qpsk3/4 pilots found by the sweep after {dt:.2} s");
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}

/// RX core 1.3's false acquisitions (a TS of null packets: frame sync
/// locked, every frame failing, no PLS header decoded), simulated: the
/// fixed-MODCOD watchdog restarts the core until it acquires right; the
/// scan restarts the hint in place; with the watchdog off the slot stays
/// on the false lock.
#[tokio::test]
async fn false_lock_watchdog() {
    let (m, pilots) = ("qpsk9/10".parse::<Modcod>().unwrap(), true);
    let sr = 1e6;
    let rate = ts_bitrate(m, pilots, sr);
    for (case, fixed, watchdog) in [("fixed", true, true), ("scan", false, true), ("fixed, watchdog off", true, false)] {
        let fake = FakeRxDevice::new(FakeSignal {
            modcod: m,
            pilots,
            sym_rate: sr,
            gold: 0,
            offset_hz: 0.0,
            esn0_db: 9.0,
            adc_rate: 12e6,
            ts: TsSource::Synth(Box::new(Synth::new(rate))),
        });
        fake.set_false_locks(2);
        let mut cfg = Config::default();
        cfg.rx0.rx.sym_rate = sr;
        if fixed {
            cfg.rx0.rx.modcod = plutosatd::config::ModcodSel::Fixed(m);
            cfg.rx0.rx.pilots = pilots;
        }
        cfg.rx0.rx.watchdog.enabled = watchdog;
        cfg.rx0.rx.auto_start = true;
        let app = App::new(cfg, Hardware::with_fake(fake.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let r = plutosatd::api::router(app.clone());
        tokio::spawn(async move { axum::serve(listener, r).await });
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status"]})).await;
        let t0 = Instant::now();
        app.auto_start().await;
        let (mut st, mut events, mut acquiring) = (Value::Null, Vec::new(), false);
        let ok = until(&mut ws, if watchdog { 10.0 } else { 3.0 }, |msg| {
            if let Some(v) = json_of(msg) {
                if v["type"] == "event" {
                    events.push(v["message"].as_str().unwrap_or("").to_string());
                }
                if v["type"] == "rx.status" {
                    acquiring |= v["state"] == "acquiring";
                    st = v;
                    return st["locked"] == true;
                }
            }
            false
        })
        .await;
        let dt = t0.elapsed().as_secs_f64();
        let wd = st["counters"]["watchdog"].as_u64();
        if watchdog {
            assert!(ok, "{case}: no lock: {st} {events:?}");
            assert_eq!((st["modcod"].as_str(), st["pilots"].as_bool()), (Some(m.name()), Some(pilots)), "{case}");
            assert_eq!(wd, Some(2), "{case}: {st}");
            let ev = events.iter().filter(|e| e.starts_with("false lock suspected")).count();
            // fixed: one event per run of restarts; the scan: one per restart
            assert_eq!(ev, if fixed { 1 } else { 2 }, "{case}: {events:?}");
            // fixed: 2 x (acquisition + 0.5 s timeout + status period) + the lock
            assert!(dt < if fixed { 2.5 } else { 4.0 }, "{case}: {dt:.2} s");
            eprintln!("{case}: locked after {dt:.2} s, {} restarts", wd.unwrap());
            // locked: no more restarts
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let (c, s2, _) = http(addr, "GET", "/api/rx/0/status", None, None).await;
            assert_eq!(c, 200);
            assert_eq!((s2["locked"].as_bool(), s2["counters"]["watchdog"].as_u64()), (Some(true), Some(2)), "{case}: {s2}");
        } else {
            assert!(!ok, "{case}: locked on a false acquisition: {st}");
            assert!(acquiring, "{case}: frame sync locked, frames failing: {st}");
            assert_eq!(wd, Some(0), "{case}");
            assert_eq!(st["state"], "acquiring", "{case}: {st}");
        }
        let a = app.clone();
        tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
    }
}

/// RX core 2.0: two receive slots on two signals at once (rx0 a fixed
/// MODCOD, rx1 the scan), each with its own status, video and audio; one
/// stops, the other runs on. A 1.x core: rx0 only.
#[tokio::test]
async fn two_receive_slots() {
    let synth = |m: Modcod, pilots: bool, sr: f64| TsSource::Synth(Box::new(Synth::new(ts_bitrate(m, pilots, sr))));
    let (m0, m1) = ("qpsk1/2".parse::<Modcod>().unwrap(), "qpsk3/4".parse::<Modcod>().unwrap());
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m0, pilots: false, sym_rate: 1e6, gold: 0, offset_hz: -2e6, esn0_db: 9.0, adc_rate: 12e6, ts: synth(m0, false, 1e6),
    });
    fake.add_signal(FakeSignal {
        modcod: m1, pilots: true, sym_rate: 333e3, gold: 0, offset_hz: 1.25e6, esn0_db: 8.0, adc_rate: 12e6, ts: synth(m1, true, 333e3),
    });
    let mut cfg = Config::default();
    cfg.rx0.rx.sym_rate = 1e6;
    cfg.rx0.rx.offset_hz = -2e6;
    cfg.rx0.rx.modcod = plutosatd::config::ModcodSel::Fixed(m0);
    cfg.rx1.rx.sym_rate = 333000.0;
    cfg.rx1.rx.offset_hz = 1.25e6;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status", "rx1.status", "rx0.video", "rx1.video", "rx1.audio"]})).await;
    for n in 0..2 {
        let (c, v, _) = http(addr, "POST", &format!("/api/rx/{n}/start"), None, None).await;
        assert_eq!(c, 200, "rx{n}: {v}");
    }
    let mut st: [Value; 2] = [Value::Null, Value::Null];
    let (mut video, mut audio1) = ([0u32; 2], 0u32);
    let ok = until(&mut ws, 30.0, |m| {
        match m {
            WsMsg::Binary(b) => {
                let h = Header::parse(b).unwrap();
                match h.kind {
                    KIND_VIDEO => video[h.source as usize] += 1,
                    KIND_AUDIO => {
                        assert_eq!(h.source, 1);
                        audio1 += 1;
                    }
                    _ => {}
                }
            }
            m => {
                if let Some(v) = json_of(m) {
                    if v["type"] == "rx.status" {
                        let k = v["slot"].as_u64().unwrap() as usize;
                        st[k] = v;
                    }
                }
            }
        }
        st.iter().all(|s| s["locked"] == true) && video.iter().all(|&n| n >= 20) && audio1 >= 20
    })
    .await;
    assert!(ok, "both slots: {} | {} video {video:?} audio {audio1}", st[0], st[1]);
    assert_eq!((st[0]["modcod"].as_str(), st[0]["pilots"].as_bool()), (Some("qpsk1/2"), Some(false)));
    assert_eq!((st[1]["modcod"].as_str(), st[1]["pilots"].as_bool(), st[1]["modcod_auto"].as_bool()), (Some("qpsk3/4"), Some(true), Some(true)));
    for (n, s) in st.iter().enumerate() {
        assert_eq!(s["counters"]["crc_errors"], 0, "rx{n}: {s}");
        assert_eq!(s["counters"]["lost"], 0, "rx{n}: {s}");
        // the iteration cap of two slots: QHI 3
        assert_eq!(s["llrq"]["qhi"], 3, "rx{n}: {s}");
    }
    eprintln!("two slots: rx0 {} rx1 {}, video {video:?}", st[0]["ts_rate_pps"], st[1]["ts_rate_pps"]);

    // rx0 stops: rx1 runs on
    let (c, _, _) = http(addr, "POST", "/api/rx/0/stop", None, None).await;
    assert_eq!(c, 200);
    assert!(!fake.slot_enabled(0) && fake.slot_enabled(1));
    let mut v1 = 0;
    let mut st1 = Value::Null;
    let t_stop = Instant::now();
    let ok = until(&mut ws, 5.0, |m| {
        if let WsMsg::Binary(b) = m {
            let h = Header::parse(b).unwrap();
            // (what was queued for this client before the stop may still come)
            assert!(h.kind != KIND_VIDEO || h.source == 1 || t_stop.elapsed() < Duration::from_millis(500), "no rx0 video after its stop");
            v1 += (h.kind == KIND_VIDEO) as u32;
        } else if let Some(v) = json_of(m) {
            if v["type"] == "rx.status" && v["slot"] == 1 {
                st1 = v;
            }
        }
        v1 >= 30 && st1["locked"] == true
    })
    .await;
    assert!(ok, "rx1 after rx0's stop: {v1} {st1}");
    assert_eq!(st1["llrq"]["qhi"], 2, "{st1}");
    assert_eq!(st1["counters"]["lost"], 0, "{st1}");
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
    assert!(!fake.enabled());

    // a 1.x core: rx1 not available
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m0, pilots: false, sym_rate: 1e6, gold: 0, offset_hz: 0.0, esn0_db: 9.0, adc_rate: 12e6, ts: synth(m0, false, 1e6),
    });
    fake.set_version(0x0001_0401);
    fake.set_llrq_region(None);
    let mut cfg = Config::default();
    cfg.rx0.rx.sym_rate = 1e6;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (_, info, _) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!((info["rx_slots"][0]["available"].as_bool(), info["rx_slots"][1]["available"].as_bool()), (Some(true), Some(false)));
    assert_eq!((info["rx_core"]["version"].as_str(), info["rx_core"]["slots"].as_u64()), (Some("1.4.1"), Some(1)));
    let (c, _, _) = http(addr, "POST", "/api/rx/1/start", None, None).await;
    assert_eq!(c, 409, "rx1 not available");
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status"]})).await;
    let (c, _, _) = http(addr, "POST", "/api/rx/0/start", None, None).await;
    assert_eq!(c, 200);
    let mut st0 = Value::Null;
    assert!(until(&mut ws, 20.0, |m| {
        if let Some(v) = json_of(m) {
            if v["type"] == "rx.status" {
                st0 = v;
            }
        }
        st0["locked"] == true
    })
    .await, "1.x: rx0 {st0}");
    assert!(st0["llrq"].is_null(), "no LLR queue on 1.x: {st0}");
    // nothing beyond slot 0's bank was written (a 1.x core aliases 0x1xx / 0x2xx onto it)
    assert!(fake.regs().writes().iter().all(|w| w.0 < 0x100));
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}

/// RX core 2.1 (1.14): 8PSK and short FECFRAMEs. rx0 a fixed 8PSK short
/// code, rx1 MODCOD auto on an 8PSK normal-frame signal (found by a PLS
/// hint from the QPSK probes), then on a short QPSK one; both decode their
/// TS. A 2.0 core refuses the fixed code (400) and reports the scan's
/// signal as unsupported.
#[tokio::test]
async fn psk8_and_short_frames() {
    let q = |s: &str| s.parse::<Modcod>().unwrap();
    let synth = |m: Modcod, pilots: bool, sr: f64| TsSource::Synth(Box::new(Synth::new(ts_bitrate(m, pilots, sr))));
    let (m0, m1) = (q("8psk2/3 short"), q("8psk3/4"));
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m0, pilots: true, sym_rate: 1e6, gold: 0, offset_hz: -2e6, esn0_db: 12.0, adc_rate: 12e6, ts: synth(m0, true, 1e6),
    });
    fake.add_signal(FakeSignal {
        modcod: m1, pilots: true, sym_rate: 333e3, gold: 0, offset_hz: 1.25e6, esn0_db: 11.0, adc_rate: 12e6, ts: synth(m1, true, 333e3),
    });
    let mut cfg = Config::default();
    cfg.rx0.rx.sym_rate = 1e6;
    cfg.rx0.rx.offset_hz = -2e6;
    cfg.rx0.rx.modcod = plutosatd::config::ModcodSel::Fixed(q("8psk2/3"));
    cfg.rx0.rx.pilots = true;
    cfg.rx0.rx.short = true;
    cfg.rx1.rx.sym_rate = 333000.0;
    cfg.rx1.rx.offset_hz = 1.25e6;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status", "rx1.status", "rx0.video", "rx1.video"]})).await;
    let (c, v, _) = http(addr, "GET", "/api/rx/0/config", None, None).await;
    assert_eq!((c, v["modcod"].as_str(), v["short"].as_bool()), (200, Some("8psk2/3"), Some(true)), "{v}");
    // short 9/10 does not exist; the frame size is its own field
    let (c, v, _) = http(addr, "PUT", "/api/rx/0/config", None, Some(json!({"modcod": "8psk9/10"}))).await;
    assert_eq!(c, 400, "{v}");
    let (c, _, _) = http(addr, "PUT", "/api/rx/0/config", None, Some(json!({"modcod": "8psk2/3 short", "short": false}))).await;
    assert_eq!(c, 400);
    for n in 0..2 {
        let (c, v, _) = http(addr, "POST", &format!("/api/rx/{n}/start"), None, None).await;
        assert_eq!(c, 200, "rx{n}: {v}");
    }
    let t0 = Instant::now();
    let mut st: [Value; 2] = [Value::Null, Value::Null];
    let mut video = [0u32; 2];
    let mut events = Vec::new();
    let ok = until(&mut ws, 30.0, |m| {
        match m {
            WsMsg::Binary(b) => {
                let h = Header::parse(b).unwrap();
                if h.kind == KIND_VIDEO {
                    video[h.source as usize] += 1;
                }
            }
            m => {
                if let Some(v) = json_of(m) {
                    if v["type"] == "event" {
                        events.push(v["message"].as_str().unwrap_or("").to_string());
                    }
                    if v["type"] == "rx.status" {
                        let k = v["slot"].as_u64().unwrap() as usize;
                        st[k] = v;
                    }
                }
            }
        }
        st.iter().all(|s| s["locked"] == true) && video.iter().all(|&n| n >= 20)
    })
    .await;
    assert!(ok, "both slots: {} | {} video {video:?} {events:?}", st[0], st[1]);
    let code = |s: &Value| (s["modcod"].as_str().map(String::from), s["pilots"].as_bool(), s["short"].as_bool());
    assert_eq!(code(&st[0]), (Some("8psk2/3".into()), Some(true), Some(true)));
    assert_eq!(code(&st[1]), (Some("8psk3/4".into()), Some(true), Some(false)));
    assert!(events.iter().any(|e| e.contains("PLS hint: trying 8psk3/4 pilots")), "{events:?}");
    assert!(st[0]["pls"]["seen_short"].as_array().unwrap().iter().any(|x| x == "8psk2/3"), "{}", st[0]["pls"]);
    assert_eq!((st[0]["pls"]["data"]["supported"].as_bool(), st[0]["pls"]["data"]["matches"].as_bool()), (Some(true), Some(true)));
    for (n, s) in st.iter().enumerate() {
        assert_eq!((s["counters"]["crc_errors"].as_u64(), s["counters"]["lost"].as_u64()), (Some(0), Some(0)), "rx{n}: {s}");
    }
    // (rx1's probes failed frames before the hint; rx0 none)
    assert_eq!(st[0]["counters"]["bad"], 0, "{}", st[0]);
    eprintln!("8PSK short fixed, 8PSK auto: both locked after {:.2} s", t0.elapsed().as_secs_f64());

    // the transmitter of rx1 switches to short QPSK 1/4 without pilots:
    // a hint again
    fake.set_modcod_of(1, q("qpsk1/4 short"), false);
    let t1 = Instant::now();
    let mut s1 = Value::Null;
    let ok = until(&mut ws, 25.0, |m| {
        if let Some(v) = json_of(m) {
            if v["type"] == "rx.status" && v["slot"] == 1 && v["locked"] == true && v["modcod"] == "qpsk1/4" && v["short"] == true {
                s1 = v;
                return true;
            }
        }
        false
    })
    .await;
    assert!(ok, "qpsk1/4 short not found");
    assert_eq!(s1["pilots"], false);
    eprintln!("rx1: qpsk1/4 short found {:.2} s after the switch", t1.elapsed().as_secs_f64());
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();

    // RX core 2.0: the fixed code is refused, the scan reports the 8PSK
    // signal and does not lock
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: m1, pilots: true, sym_rate: 1e6, gold: 0, offset_hz: 0.0, esn0_db: 11.0, adc_rate: 12e6, ts: synth(m1, true, 1e6),
    });
    fake.set_version(0x0002_0000);
    let mut cfg = Config::default();
    cfg.rx0.rx.sym_rate = 1e6;
    let app = App::new(cfg, Hardware::with_fake(fake.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (c, info, _) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!((c, info["modcods"].as_array().unwrap().len(), info["short_frames"].as_bool()), (200, 11, Some(false)));
    let (c, v, _) = http(addr, "PUT", "/api/rx/0/config", None, Some(json!({"modcod": "8psk3/4", "pilots": true}))).await;
    assert_eq!(c, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("need RX core 2.1"), "{v}");
    let (c, _, _) = http(addr, "PUT", "/api/rx/0/config", None, Some(json!({"modcod": "qpsk1/2", "short": true}))).await;
    assert_eq!(c, 400);
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send(&mut ws, json!({"type": "subscribe", "streams": ["rx0.status"]})).await;
    let (c, _, _) = http(addr, "POST", "/api/rx/0/start", None, None).await;
    assert_eq!(c, 200);
    let (mut unsup, mut locked, mut warned) = (Value::Null, false, false);
    until(&mut ws, 6.0, |m| {
        if let Some(v) = json_of(m) {
            warned |= v["type"] == "event" && v["message"].as_str().unwrap_or("").contains("8psk3/4 detected: not supported by this receiver (QPSK, normal frames)");
            if v["type"] == "rx.status" {
                locked |= v["locked"] == true;
                if v["scan"]["unsupported"].is_string() {
                    unsup = v["scan"]["unsupported"].clone();
                }
            }
        }
        false
    })
    .await;
    assert!(!locked);
    assert_eq!(unsup, "8psk3/4");
    assert!(warned);
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}
