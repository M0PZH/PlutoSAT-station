//! The background FT8 / FT4 decoder end to end on the host:
//!
//! * the daemon with simulated hardware (`--sim`): the decoder enabled
//!   over REST (admin) takes a narrowband channel of its own, decodes the
//!   simulated band's FT4 CQ (keyed by the wall clock) and sends it to the
//!   `ft8` subscribers; then it follows a user's session instead, and is
//!   switched off (real time: about one to two FT4 slots);
//! * the decoder fed faster than real time from the simulated band through
//!   the channel demodulator, with a fixed clock: the FT8 CQ and its answer
//!   in consecutive slots.

use futures_util::{SinkExt, StreamExt};
use plutosatd::app::{App, Hardware};
use plutosatd::config::{Config, Ft8Cfg, NbCfg, RadioCfg};
use plutosatd::ft8d::{Block, Ft8d};
use plutosatd::hub::Hub;
use plutosatd::nb::band::{Band, Generator};
use plutosatd::nb::dsp::{ChannelDsp, Out};
use plutosatd::nb::session::SessionCfg;
use plutosatd::nb::Nb;
use plutosatd::queue::Limits;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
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

/// The next JSON message `f` accepts, within `secs`.
async fn wait_json(ws: &mut Ws, secs: f64, mut f: impl FnMut(&Value) -> bool) -> Option<Value> {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        match tokio::time::timeout(end - Instant::now(), ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                if let Ok(v) = serde_json::from_str::<Value>(t.as_str()) {
                    if f(&v) {
                        return Some(v);
                    }
                }
            }
            Ok(Some(Ok(_))) => {}
            _ => return None,
        }
    }
    None
}

fn channel_state(nb: &Value, ch: usize) -> Value {
    nb["channel_table"][ch].clone()
}

#[tokio::test]
async fn sim_daemon_decodes_ft4_end_to_end() {
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    cfg.hardware.mode = "sim".into();
    let app = App::new(cfg.clone(), Hardware::sim(&cfg).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });

    let (c, st) = http(addr, "GET", "/api/ft8", None, None).await;
    assert_eq!(c, 200);
    assert_eq!((st["enabled"].as_bool(), st["state"].as_str()), (Some(false), Some("off")), "{st}");
    assert!(st["clock"]["synchronized"].is_boolean() || st["clock"]["error"].is_string(), "{st}");
    let (c, _) = http(addr, "PUT", "/api/ft8", None, Some(json!({"enabled": true}))).await;
    assert_eq!(c, 403, "admin only");
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());
    let (c, e) = http(addr, "PUT", "/api/ft8", t, Some(json!({"mode": "JT65"}))).await;
    assert_eq!(c, 400, "{e}");

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let hello = wait_json(&mut ws, 5.0, |v| v["type"] == "hello").await.unwrap();
    assert!(hello["streams"].as_array().unwrap().iter().any(|s| s == "ft8"));
    ws.send(WsMsg::Text(json!({"type": "subscribe", "streams": ["ft8"]}).to_string().into())).await.unwrap();
    let s0 = wait_json(&mut ws, 5.0, |v| v["type"] == "ft8.status").await.unwrap();
    assert_eq!(s0["state"], "off");

    // ---- on, FT4, a channel of its own (lower-case mode accepted)
    let (c, st) = http(addr, "PUT", "/api/ft8", t, Some(json!({"enabled": true, "mode": "ft4"}))).await;
    assert_eq!(c, 200, "{st}");
    assert_eq!((st["mode"].as_str(), st["slot_seconds"].as_f64()), (Some("FT4"), Some(7.5)));
    assert_eq!(st["freq_hz"], 739.544e6);
    let s1 = wait_json(&mut ws, 5.0, |v| v["type"] == "ft8.status").await.unwrap();
    assert_eq!(s1["enabled"], true);
    let t0 = Instant::now();
    let mut chan = Value::Null;
    while t0.elapsed() < Duration::from_secs(5) {
        let (_, nb) = http(addr, "GET", "/api/nb", None, None).await;
        chan = channel_state(&nb, 0);
        if chan["state"] == "reserved" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(chan["owner"], json!({"kind": "background", "name": "ft8"}), "{chan}");
    let (_, sessions) = http(addr, "GET", "/api/nb/sessions", None, None).await;
    assert_eq!(sessions, json!([]), "the decoder's channel is no user session");

    // ---- the simulated FT4 CQ (every 7.5 s slot of the wall clock)
    let d = wait_json(&mut ws, 25.0, |v| {
        v["type"] == "ft8.decodes" && v["decodes"].as_array().unwrap().iter().any(|d| d["text"] == "CQ DL2SIM JO31")
    })
    .await
    .expect("no FT4 decode in 25 s");
    eprintln!("ft8.decodes: {d}");
    let slot = d["slot"].as_f64().unwrap();
    assert_eq!(slot % 7.5, 0.0);
    assert!((plutosatd::util::unix_time() - slot - 7.5).abs() < 5.0, "decoded at the end of slot {slot}");
    assert_eq!(d["mode"], "FT4");
    let r = d["decodes"].as_array().unwrap().iter().find(|d| d["text"] == "CQ DL2SIM JO31").unwrap().clone();
    assert!((r["freq"].as_f64().unwrap() - 2200.0).abs() < 2.0, "{r}");
    assert!(r["dt"].as_f64().unwrap().abs() < 0.1, "{r}");
    assert!((r["rf_hz"].as_f64().unwrap() - 739.5462e6).abs() < 2.0, "{r}");
    assert!((r["downlink_hz"].as_f64().unwrap() - 10489.5462e6).abs() < 2.0, "{r}");
    assert_eq!(r["slot"], slot);
    assert_eq!((r["de"].as_str(), r["grid"].as_str()), (Some("DL2SIM"), Some("JO31")));
    assert!(d["cpu_ms"].as_f64().unwrap() > 0.0);

    let (_, st) = http(addr, "GET", "/api/ft8", None, None).await;
    assert_eq!(st["state"], "running", "{st}");
    assert_eq!(st["source"], json!({"kind": "channel", "channel": 0, "session": st["source"]["session"]}));
    assert!(st["slots"].as_u64().unwrap() >= 1 && st["decodes"].as_u64().unwrap() >= 1, "{st}");
    assert!(st["cpu_ms"]["mean"].as_f64().unwrap() > 0.0, "{st}");
    let (_, h) = http(addr, "GET", "/api/ft8/decodes?limit=50", None, None).await;
    assert!(h["decodes"].as_array().unwrap().iter().any(|x| x["text"] == "CQ DL2SIM JO31" && x["slot"] == slot), "{h}");
    let (_, h) = http(addr, "GET", &format!("/api/ft8/decodes?since={slot}"), None, None).await;
    assert!(h["decodes"].as_array().unwrap().iter().all(|x| x["slot"].as_f64().unwrap() > slot));
    let (c, _) = http(addr, "GET", "/api/ft8/decodes?since=x", None, None).await;
    assert_eq!(c, 400);

    // ---- a user's session as the source: the channel is given back
    let (c, st) = http(addr, "PUT", "/api/ft8", t, Some(json!({"source": "session"}))).await;
    assert_eq!(c, 200, "{st}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, nb) = http(addr, "GET", "/api/nb", None, None).await;
    assert_eq!(channel_state(&nb, 0)["state"], "free", "{nb}");
    let (_, st) = http(addr, "GET", "/api/ft8", None, None).await;
    assert_eq!(st["source"]["session"], Value::Null, "no session at the dial yet: {st}");
    ws.send(WsMsg::Text(json!({"type": "nb.open", "freq_hz": 739.544e6, "mode": "usb"}).to_string().into())).await.unwrap();
    let s = wait_json(&mut ws, 5.0, |v| v["type"] == "nb.session" || v["type"] == "error").await.unwrap();
    assert_eq!(s["type"], "nb.session", "{s}");
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (_, st) = http(addr, "GET", "/api/ft8", None, None).await;
    assert_eq!(st["source"]["session"], s["id"], "{st}");
    assert_eq!(st["state"], "running", "{st}");

    // ---- off
    let (c, st) = http(addr, "PUT", "/api/ft8", t, Some(json!({"enabled": false}))).await;
    assert_eq!((c, st["state"].as_str()), (200, Some("off")));
    app.shutdown();
}

#[test]
fn ft8_pipeline_faster_than_real_time() {
    // the decoder's own channel at the default dial, as the narrowband thread runs it
    let fc = Ft8Cfg { enabled: true, ..Default::default() };
    let hub = Arc::new(Hub::new(Limits::from(&plutosatd::config::WsCfg::default())));
    let nb = Nb::new(NbCfg::default(), RadioCfg::default(), hub.clone(), None);
    let ft8 = Ft8d::new(fc.clone(), hub, nb.shared.clone());
    let link = nb.shared.ft8.lock().unwrap().clone().unwrap();
    let sc = SessionCfg { freq_hz: fc.freq_hz, filter_hz: fc.filter_hz, agc: fc.agc.clone(), ..Default::default() };
    let centre = sc.rf_centre().round();
    let mut dsp = ChannelDsp::new(sc.demod_config(), sc.freq_hz - centre, 360, 1200).unwrap();
    // from 1 s before an even FT8 slot (the CQ) to the end of the next one (the answer)
    let t0 = 1_762_250_400.0 - 1.0;
    let band = Band::qo100(RadioCfg::default().lnb_lo_hz);
    let mut g = Generator::with_clock(&band, centre, 48e3, 0.0, t0);
    let delay_us = (dsp.delay_ms() * 1000.0) as i64;
    let mut iq = Vec::new();
    let mut read_s = 0.0;
    for _ in 0..(31.5 / 0.01) as usize {
        iq.clear();
        g.generate(480, &mut iq);
        read_s += 0.01;
        let read_us = ((t0 + read_s) * 1e6) as i64 + 2_000; // read 2 ms after the samples arrived
        dsp.process(&iq, &mut |o| {
            if let Out::Audio { counter, samples, .. } = o {
                link.push(Block { src: 1, counter, samples: samples.to_vec(), read_us, delay_us });
            }
        });
    }
    let end = Instant::now() + Duration::from_secs(120);
    let mut h = Value::Null;
    while Instant::now() < end {
        h = ft8.decodes_json(None, 100);
        let st = ft8.status_json();
        if st["slots"].as_u64().unwrap() + st["slots_skipped"].as_u64().unwrap() >= 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let st = ft8.status_json();
    eprintln!("{st}");
    assert_eq!((st["slots"].as_u64(), st["slots_skipped"].as_u64()), (Some(2), Some(1)), "the partial first slot is not decoded: {st}");
    let d = h["decodes"].as_array().unwrap();
    let find = |text: &str| d.iter().find(|x| x["text"] == text).unwrap_or_else(|| panic!("no {text}: {h}"));
    let cq = find("CQ DL1SIM JO62");
    assert_eq!(cq["slot"].as_f64(), Some(t0 + 1.0));
    assert!(cq["dt"].as_f64().unwrap().abs() < 0.05, "{cq}");
    assert!((cq["rf_hz"].as_f64().unwrap() - 739.545e6).abs() < 2.0, "{cq}");
    let re = find("DL1SIM G4SIM IO91");
    assert_eq!(re["slot"].as_f64(), Some(t0 + 16.0));
    assert_eq!(st["blocks_dropped"], 0);
    ft8.shutdown();
}
