//! Narrowband transmit end to end on the host: the daemon with the
//! simulated iqtx core, whose output the simulated nbiq core receives as
//! the transponder would return it (`--sim`). Driven like the front end:
//! `/ws/nbtx` (arm, confirmation, on air, heartbeat, microphone audio, CW
//! text, FT8 / FT4 messages) and `/ws` (a narrowband session tuned to the
//! downlink of the transmission, its audio; the background FT4 decoder).
//! Checks the tone / SSB / CW audio that comes back, PA gating, the
//! exclusive DAC against DATV transmit, the watchdogs, the roles, and that
//! an FT4 message sent in its slot is decoded.

use futures_util::{SinkExt, StreamExt};
use plutosatd::app::{App, Hardware};
use plutosatd::config::Config;
use plutosatd::nb::band::Band;
use plutosatd::nb::dsp::peak_freq;
use plutosatd::nb::fake::FakeNbiq;
use plutosatd::nbtx::ws::mic_msg;
use plutosatd::proto::{Header, KIND_NB_AUDIO};
use plutosatd::rx::fake::{FakeRxDevice, FakeSignal, TsSource};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Uplink dial 2400.280 MHz: downlink 10489.780 MHz, IF 739.78 MHz.
const TX_HZ: f64 = 2_400_280_000.0;
const IF_HZ: f64 = TX_HZ + 8_089_500_000.0 - 9_750_000_000.0;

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

/// A WebSocket that keeps a heartbeat going while it waits, and collects
/// the narrowband audio it receives.
struct Conn {
    ws: Ws,
    hb: Option<&'static str>,
    next_hb: Instant,
    seen: Vec<Value>,
    audio: Vec<i16>,
}

impl Conn {
    async fn open(addr: SocketAddr, path: &str, tok: &str, hb: Option<&'static str>) -> Conn {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{path}?token={tok}")).await.unwrap();
        Conn { ws, hb, next_hb: Instant::now(), seen: vec![], audio: vec![] }
    }

    async fn send(&mut self, v: Value) {
        self.ws.send(WsMsg::Text(v.to_string().into())).await.unwrap();
    }

    async fn beat(&mut self) {
        if let Some(t) = self.hb {
            if Instant::now() >= self.next_hb {
                self.next_hb = Instant::now() + Duration::from_millis(500);
                self.send(json!({"type": t})).await;
            }
        }
    }

    /// Read until `f` (or the timeout); also between other work.
    async fn until(&mut self, secs: f64, mut f: impl FnMut(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < end {
            self.beat().await;
            let wait = end.saturating_duration_since(Instant::now()).min(Duration::from_millis(20));
            if let Ok(Some(Ok(m))) = tokio::time::timeout(wait, self.ws.next()).await {
                match &m {
                    WsMsg::Binary(b) => {
                        let h = Header::parse(b).unwrap();
                        if h.kind == KIND_NB_AUDIO {
                            self.audio.extend(b[h.hdr_len as usize..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
                        }
                    }
                    _ => {
                        if let Some(v) = json_of(&m) {
                            self.seen.push(v.clone());
                            if f(&v) {
                                return Some(v);
                            }
                        }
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
        let a = self.request(json!({"type": "nbtx.arm", "id": 1})).await;
        assert_eq!(a["type"], "nbtx.armed", "{a}");
        let r = self.request(json!({"type": "nbtx.on_air", "id": 2, "confirm": a["nonce"]})).await;
        assert_eq!(r["state"], "on_air", "{r}");
        a
    }

    /// Wait `secs` (heartbeats and audio go on).
    async fn idle(&mut self, secs: f64) {
        self.until(secs, |_| false).await;
    }
}

struct Daemon {
    addr: SocketAddr,
    app: Arc<App>,
    tok: String,
}

async fn daemon(f: impl FnOnce(&mut Config)) -> Daemon {
    let fake = FakeRxDevice::new(FakeSignal {
        modcod: "qpsk2/3".parse().unwrap(),
        pilots: false,
        sym_rate: 1e6,
        gold: 0,
        offset_hz: 0.0,
        esn0_db: 9.0,
        adc_rate: 12e6,
        ts: TsSource::Null,
    });
    // an empty band: only the transmitter's signal (and a little noise)
    let nb = FakeNbiq::new(Band { noise_dbfs_hz: -150.0, signals: vec![] }, 744.5e6, 12e6);
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    cfg.nbtx.tx.freq_hz = TX_HZ;
    cfg.nbtx.tx.atten_db = 20.0;
    f(&mut cfg);
    let app = App::new(cfg, Hardware::with_fakes(fake, nb));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    Daemon { addr, app, tok: l["token"].as_str().unwrap().to_string() }
}

/// A receiver on `/ws` tuned to the downlink of the transmission.
async fn receiver(d: &Daemon, mode: &str, freq: f64) -> Conn {
    let mut rx = Conn::open(d.addr, "/ws", &d.tok, None).await;
    rx.until(5.0, |v| v["type"] == "hello").await.unwrap();
    rx.send(json!({"type": "nb.open", "id": 1, "freq_hz": freq, "mode": mode, "agc": "medium"})).await;
    let s = rx.until(5.0, |v| v["type"] == "nb.session" || v["type"] == "error").await.unwrap();
    assert_eq!(s["type"], "nb.session", "{s}");
    rx
}

/// RMS of 12 kHz audio at `f` (Hz) relative to the whole RMS, dB.
fn tone_share_db(a: &[i16], f: f64) -> f64 {
    let n = a.len();
    let (mut re, mut im, mut tot) = (0.0f64, 0.0f64, 0.0f64);
    for (k, &s) in a.iter().enumerate() {
        let p = 2.0 * std::f64::consts::PI * f * k as f64 / 12e3;
        re += s as f64 * p.cos();
        im += s as f64 * p.sin();
        tot += (s as f64).powi(2);
    }
    10.0 * ((2.0 * (re * re + im * im) / n as f64) / tot.max(1e-9)).log10()
}

#[tokio::test]
async fn tones_ssb_cw_come_back_and_dac_is_exclusive() {
    let d = daemon(|_| {}).await;
    let (addr, tok) = (d.addr, d.tok.as_str());

    // ---- REST: config, limits, roles
    let (c, v) = http(addr, "GET", "/api/nbtx", None, None).await;
    assert_eq!(c, 200);
    assert_eq!(v["available"], true);
    assert_eq!(v["state"], "off");
    assert_eq!(v["limits"]["band_min_hz"], 2_400_000_000.0);
    assert_eq!(v["config"]["mode"], "usb");
    let (c, _) = http(addr, "PUT", "/api/nbtx/config", None, Some(json!({"mode": "tone"}))).await;
    assert_eq!(c, 403, "admin only");
    let (c, e) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"freq_hz": 2_400_499_000.0}))).await;
    assert_eq!(c, 400, "out of band: {e}");
    let (c, v) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"mode": "tone", "tone_hz": 1000}))).await;
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["rf_range_hz"][0], TX_HZ + 990.0);
    let (_, info) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!(info["nbtx"]["available"], true);
    // the uplink socket is admin only
    assert!(tokio_tungstenite::connect_async(format!("ws://{addr}/ws/nbtx")).await.is_err());

    let mut rx = receiver(&d, "usb", IF_HZ).await;
    let mut up = Conn::open(addr, "/ws/nbtx", tok, Some("nbtx.heartbeat")).await;
    let h = up.until(5.0, |v| v["type"] == "nbtx.hello").await.unwrap();
    assert_eq!(h["nbtx"]["available"], true);

    // ---- media and requests before arming are refused
    up.ws.send(WsMsg::Binary(mic_msg(0, 0, &[0; 240]).into())).await.unwrap();
    let e = up.until(3.0, |v| v["type"] == "error").await.unwrap();
    assert_eq!(e["code"], "not_controller");
    let e = up.request(json!({"type": "nbtx.cw", "id": 9, "text": "TEST"})).await;
    assert_eq!(e["code"], "not_armed", "{e}");

    // ---- tone: arm, wrong confirmation, on air; 1000 Hz comes back in USB
    let a = up.request(json!({"type": "nbtx.arm", "id": 1})).await;
    assert_eq!(a["type"], "nbtx.armed", "{a}");
    assert_eq!(a["summary"]["mode"], "tone");
    assert_eq!(a["summary"]["downlink_hz"], TX_HZ + 8_089_500_000.0);
    assert_eq!(a["summary"]["tx_lo_hz"], TX_HZ + 1e6);
    let e = up.request(json!({"type": "nbtx.on_air", "id": 2, "confirm": "nope"})).await;
    assert_eq!(e["code"], "not_confirmed");
    // DATV cannot arm meanwhile: the DAC is taken
    let mut dv = Conn::open(addr, "/ws/tx", tok, Some("tx.heartbeat")).await;
    let e = dv.request(json!({"type": "tx.arm", "id": 1})).await;
    assert_eq!(e["code"], "busy", "{e}");
    assert!(e["message"].as_str().unwrap().contains("narrowband"), "{e}");
    let r = up.request(json!({"type": "nbtx.on_air", "id": 3, "confirm": a["nonce"]})).await;
    assert_eq!(r["state"], "on_air", "{r}");
    rx.idle(0.3).await;
    rx.audio.clear();
    rx.idle(1.5).await;
    up.idle(0.01).await;
    let (f, _) = peak_freq(&rx.audio[rx.audio.len() / 2..], 12e3, 200.0, 3000.0);
    assert!((f - 1000.0).abs() < 2.0, "tone at {f} Hz");
    assert!(tone_share_db(&rx.audio[rx.audio.len() / 2..], 1000.0) > -1.0);
    let st = up.until(2.0, |v| v["type"] == "nbtx.status" && v["state"] == "on_air").await.unwrap();
    assert_eq!(st["pa"], "on");
    assert_eq!(st["atten_db"], 20.0);
    assert!((st["levels"]["out_peak_db"].as_f64().unwrap() - -6.0).abs() < 0.3, "{st}"); // the default level_db
    assert!(st["core"]["read"].as_u64().unwrap() > 48000, "{st}");
    // the mode cannot change on air
    let (c, _) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"mode": "usb"}))).await;
    assert_eq!(c, 409);
    // the dial moves on air (NCO only): the tone follows
    let (c, _) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"freq_hz": TX_HZ + 500.0}))).await;
    assert_eq!(c, 200);
    rx.idle(0.4).await;
    rx.audio.clear();
    rx.idle(1.0).await;
    let (f, _) = peak_freq(&rx.audio, 12e3, 200.0, 3000.0);
    assert!((f - 1500.0).abs() < 2.0, "retuned tone at {f} Hz");
    let (c, _) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"freq_hz": TX_HZ}))).await;
    assert_eq!(c, 200);

    // ---- SSB: release, USB, the microphone (700 Hz) in 20 ms blocks
    let r = up.request(json!({"type": "nbtx.release", "id": 4})).await;
    assert_eq!(r["state"], "armed");
    let (c, v) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"mode": "usb"}))).await;
    assert_eq!(c, 200, "{v}");
    let r = up.request(json!({"type": "nbtx.on_air", "id": 5, "confirm": a["nonce"]})).await;
    assert_eq!(r["state"], "on_air", "{r}");
    let t0 = Instant::now();
    let mut seq = 0u32;
    rx.audio.clear();
    while t0.elapsed() < Duration::from_secs(3) {
        let due = Duration::from_millis(20 * seq as u64);
        if t0.elapsed() >= due {
            let block: Vec<i16> =
                (0..240).map(|k| ((2.0 * std::f64::consts::PI * 700.0 * (seq as f64 * 240.0 + k as f64) / 12e3).sin() * 8000.0) as i16).collect();
            up.ws.send(WsMsg::Binary(mic_msg(seq, seq as i64 * 20_000, &block).into())).await.unwrap();
            seq += 1;
        }
        up.idle(0.005).await;
        rx.idle(0.005).await;
    }
    let tail = &rx.audio[rx.audio.len() / 2..];
    let (f, _) = peak_freq(tail, 12e3, 200.0, 3000.0);
    assert!((f - 700.0).abs() < 2.0, "SSB audio at {f} Hz");
    let share = tone_share_db(tail, 700.0);
    // the status while the microphone was sending
    let st = up.seen.iter().rev().find(|v| v["type"] == "nbtx.status" && v["mode"] == "usb" && v["levels"]["mic_peak_db"].is_number()).unwrap().clone();
    assert!(st["mic"]["stats"]["blocks"].as_u64().unwrap() > 100, "{st}");
    assert_eq!(st["mic"]["stats"]["underruns"], 0, "{st}");
    assert!(share > -1.0, "700 Hz is {share:.1} dB of the audio; {}", st["mic"]);
    let mic = st["levels"]["mic_peak_db"].as_f64().unwrap_or(-99.0);
    assert!((mic - 20.0 * (8000.0f64 / 32768.0).log10()).abs() < 0.5, "mic peak {mic}");

    // ---- CW: PA gating, text, the keyed carrier as the CW pitch
    let r = up.request(json!({"type": "nbtx.release", "id": 7})).await;
    assert_eq!(r["state"], "armed");
    let (c, v) = http(addr, "PUT", "/api/nbtx/config", Some(tok), Some(json!({"mode": "cw", "cw_wpm": 30}))).await;
    assert_eq!(c, 200, "{v}");
    rx.send(json!({"type": "nb.set", "mode": "cw", "freq_hz": IF_HZ})).await;
    let r = up.request(json!({"type": "nbtx.on_air", "id": 8, "confirm": a["nonce"]})).await;
    assert_eq!(r["state"], "on_air");
    let st = up.until(2.0, |v| v["type"] == "nbtx.status" && v["mode"] == "cw").await.unwrap();
    assert_eq!(st["pa"], "idle", "nothing keyed yet: {st}");
    let r = up.request(json!({"type": "nbtx.cw", "id": 10, "text": "TEST TEST"})).await;
    assert_eq!(r["cw"]["queued"], 9, "{r}");
    let st = up.until(2.0, |v| v["type"] == "nbtx.status" && v["pa"] == "on").await;
    assert!(st.is_some(), "PA on while keying");
    rx.audio.clear();
    let st = up.until(8.0, |v| v["type"] == "nbtx.status" && v["cw"]["sent"] == "TEST TEST" && v["cw"]["keyed"] == false).await;
    assert!(st.is_some(), "CW sent");
    rx.idle(0.3).await;
    let (f, _) = peak_freq(&rx.audio, 12e3, 300.0, 1200.0);
    assert!((f - 700.0).abs() < 5.0, "CW pitch {f}");
    let st = up.until(3.0, |v| v["type"] == "nbtx.status" && v["pa"] == "idle").await;
    assert!(st.is_some(), "PA idle after the hang time");
    assert_eq!(d.app.radio.tx_state()["atten_db"], 89.75);

    // ---- off: the DAC is free for DATV, then nbtx is busy
    let r = up.request(json!({"type": "nbtx.off", "id": 11})).await;
    assert_eq!(r["state"], "off");
    let a2 = dv.request(json!({"type": "tx.arm", "id": 2})).await;
    assert_eq!(a2["type"], "tx.armed", "{a2}");
    let e = up.request(json!({"type": "nbtx.arm", "id": 12})).await;
    assert_eq!(e["code"], "busy", "{e}");
    assert!(e["message"].as_str().unwrap().contains("DATV"), "{e}");
    let (_, v) = http(addr, "GET", "/api/nbtx", None, None).await;
    assert_eq!(v["dac_owner"], "tx0");
    dv.request(json!({"type": "tx.off", "id": 3})).await;
    let (_, v) = http(addr, "GET", "/api/nbtx", None, None).await;
    assert_eq!(v["dac_owner"], Value::Null);
    d.app.shutdown();
}

#[tokio::test]
async fn watchdogs_and_disconnect_stop_nbtx() {
    let d = daemon(|c| {
        c.nbtx.tx.mode = plutosatd::nbtx::NbTxMode::Tone;
        c.nbtx.tx.heartbeat_s = 1.0;
        c.nbtx.tx.timeout_s = 10.0;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.as_str());
    let mut obs = Conn::open(addr, "/ws", tok, None).await;
    let mut up = Conn::open(addr, "/ws/nbtx", tok, Some("nbtx.heartbeat")).await;
    up.arm_on_air().await;
    let s = obs.until(3.0, |v| v["type"] == "nbtx.state" && v["state"] == "on_air").await;
    assert!(s.is_some(), "every /ws client learns the state");
    // heartbeats stop: off within heartbeat_s
    up.hb = None;
    let t = Instant::now();
    let s = up.until(4.0, |v| v["type"] == "nbtx.state" && v["state"] == "off").await.unwrap();
    assert_eq!(s["reason"], "heartbeat");
    assert!(t.elapsed().as_secs_f64() < 2.5);
    assert!(!d.app.fake_iqtx.as_ref().unwrap().is_open(), "the core is closed");
    // the hard timeout
    up.hb = Some("nbtx.heartbeat");
    up.arm_on_air().await;
    let s = up.until(13.0, |v| v["type"] == "nbtx.state" && v["state"] == "off").await.unwrap();
    assert_eq!(s["reason"], "timeout");
    // a dropped connection
    up.arm_on_air().await;
    drop(up);
    // (obs still holds the earlier state messages)
    let s = obs.until(3.0, |v| v["type"] == "nbtx.state" && v["state"] == "off" && v["reason"] == "disconnected").await;
    assert!(s.is_some(), "off when the controller's connection drops");
    // the REST emergency stop
    let mut up = Conn::open(addr, "/ws/nbtx", tok, Some("nbtx.heartbeat")).await;
    up.arm_on_air().await;
    let (c, v) = http(addr, "POST", "/api/nbtx/off", Some(tok), None).await;
    assert_eq!(c, 200);
    assert_eq!(v["state"], "off");
    let (c, _) = http(addr, "POST", "/api/nbtx/off", None, None).await;
    assert_eq!(c, 403);
    d.app.shutdown();
}

/// `[tx] enabled = false` and `[nbtx] enabled = false` (the packaged
/// config's default): both transmitters report unavailable and refuse to
/// arm with a message that names the config switch, not a missing core.
#[tokio::test]
async fn transmit_disabled_in_config_refuses_arm() {
    let d = daemon(|c| {
        c.tx.enabled = false;
        c.nbtx.enabled = false;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.as_str());
    let (_, info) = http(addr, "GET", "/api/info", None, None).await;
    assert_eq!(info["tx_slots"][0]["available"], false, "{info}");
    assert_eq!(info["nbtx"]["available"], false, "{info}");
    let (c, v) = http(addr, "GET", "/api/nbtx", None, None).await;
    assert_eq!(c, 200);
    assert_eq!(v["available"], false);

    let mut up = Conn::open(addr, "/ws/nbtx", tok, Some("nbtx.heartbeat")).await;
    let e = up.request(json!({"type": "nbtx.arm", "id": 1})).await;
    assert_eq!(e["code"], "unavailable", "{e}");
    assert!(e["message"].as_str().unwrap().contains("[nbtx] enabled = false"), "{e}");
    let mut dv = Conn::open(addr, "/ws/tx", tok, Some("tx.heartbeat")).await;
    let e = dv.request(json!({"type": "tx.arm", "id": 2})).await;
    assert_eq!(e["code"], "unavailable", "{e}");
    assert!(e["message"].as_str().unwrap().contains("[tx] enabled = false"), "{e}");
    // nothing was opened
    assert!(!d.app.fake_iqtx.as_ref().unwrap().is_open());
    d.app.shutdown();
}

#[tokio::test]
async fn ft4_message_sent_in_its_slot_is_decoded() {
    // the background decoder on its own channel at the downlink of the dial
    let d = daemon(|c| {
        c.nbtx.tx.mode = plutosatd::nbtx::NbTxMode::Ft4;
        c.nbtx.tx.ft8_audio_hz = 1200.0;
        c.ft8.enabled = true;
        c.ft8.mode = "FT4".into();
        c.ft8.freq_hz = IF_HZ;
        c.ft8.passes = 1;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.as_str());
    let mut obs = Conn::open(addr, "/ws", tok, None).await;
    obs.send(json!({"type": "subscribe", "streams": ["ft8"]})).await;
    let mut up = Conn::open(addr, "/ws/nbtx", tok, Some("nbtx.heartbeat")).await;
    up.arm_on_air().await;
    let e = up.request(json!({"type": "nbtx.ft8", "id": 20, "text": "THIS IS FAR TOO LONG"})).await;
    assert_eq!(e["code"], "invalid", "{e}");
    // even and odd: every slot (FT4 slots are 7.5 s)
    let now = plutosatd::util::unix_time();
    let parity = if ((now / 7.5).ceil() as i64) % 2 == 0 { "even" } else { "odd" };
    let r = up.request(json!({"type": "nbtx.ft8", "id": 21, "text": "cq m0abc io91", "parity": parity, "enabled": true})).await;
    assert_eq!(r["ft8"]["text"], "CQ M0ABC IO91", "{r}");
    assert_eq!(r["ft8"]["enabled"], true);
    let tx = up.until(10.0, |v| v["type"] == "nbtx.ft8_tx").await.expect("nbtx.ft8_tx");
    assert_eq!(tx["text"], "CQ M0ABC IO91");
    assert_eq!(tx["dt"], 0.0, "{tx}");
    assert_eq!(tx["slot"].as_f64().unwrap() % 7.5, 0.0);
    // stop after this one
    up.send(json!({"type": "nbtx.ft8", "enabled": false})).await;
    let done = up.until(10.0, |v| v["type"] == "nbtx.ft8_done").await.expect("nbtx.ft8_done");
    assert_eq!(done["complete"], true);
    let dec = obs
        .until(12.0, |v| v["type"] == "ft8.decodes" && v["decodes"].as_array().unwrap().iter().any(|x| x["text"] == "CQ M0ABC IO91"))
        .await
        .expect("decoded by the background FT4 decoder");
    let x = dec["decodes"].as_array().unwrap().iter().find(|x| x["text"] == "CQ M0ABC IO91").unwrap().clone();
    eprintln!("decode: {x}");
    assert_eq!(dec["slot"].as_f64(), tx["slot"].as_f64());
    assert!((x["freq"].as_f64().unwrap() - 1200.0).abs() < 5.0, "{x}");
    assert!(x["dt"].as_f64().unwrap().abs() < 0.2, "{x}");
    d.app.shutdown();
}
