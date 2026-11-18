//! The recorder through the daemon with simulated hardware (`--sim`, real
//! time, about 30 s): the simulated band carries a RADE station
//! (`hardware.sim_rade_speech`: rade_c's speech sample, an over every
//! 14 s); the recorder, enabled over REST (admin), takes a narrowband
//! channel of its own, records the over, decodes it, and serves the over
//! list, the audio and the speech; `recorder` subscribers get the overs.
#![cfg(feature = "rade")]

use futures_util::{SinkExt, StreamExt};
use plutosatd::app::{App, Hardware};
use plutosatd::config::Config;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn http_raw(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<Value>, extra: &str) -> (u16, String, Vec<u8>) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n{extra}", b.len());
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
    let k = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&out[..k]).to_string();
    let code: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, head, out[k + 4..].to_vec())
}

async fn http(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let (c, _, b) = http_raw(addr, method, path, token, body, "").await;
    (c, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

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

#[tokio::test]
async fn sim_daemon_records_and_decodes_a_rade_station() {
    let dir = std::env::temp_dir().join(format!("plutosatd-recsim-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    cfg.hardware.mode = "sim".into();
    cfg.hardware.sim_rade_speech = concat!(env!("CARGO_MANIFEST_DIR"), "/../plutosat-rade/third_party/rade_c/wav/brian_g8sez.wav").into();
    cfg.hardware.sim_rade_period_s = 14.0;
    cfg.recorder.dir = dir.to_string_lossy().into();
    let app = App::new(cfg.clone(), Hardware::sim(&cfg).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });

    let (c, st) = http(addr, "GET", "/api/recorder", None, None).await;
    assert_eq!(c, 200);
    assert_eq!(st["channels"][0]["state"], "off", "{st}");
    if !plutosat_rade::native::test_available("sim_daemon_records_and_decodes_a_rade_station") {
        // built without the C code: the RADE mode says so; the daemon runs
        assert_eq!(st["rade_available"], false);
        let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
        let t = l["token"].as_str().map(String::from);
        let (c, st) = http(addr, "PUT", "/api/recorder", t.as_deref(), Some(json!({"channels": [{"id": "rade", "enabled": true}]}))).await;
        assert_eq!(c, 200, "{st}");
        assert_eq!(st["channels"][0]["state"], "error", "{st}");
        assert!(st["channels"][0]["error"].as_str().unwrap().contains("not available"), "{st}");
        app.shutdown();
        return;
    }
    assert_eq!(st["rade_available"], true);
    let (c, _) = http(addr, "PUT", "/api/recorder", None, Some(json!({"channels": [{"id": "rade", "enabled": true}]}))).await;
    assert_eq!(c, 403, "admin only");
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    let tok = l["token"].as_str().unwrap().to_string();
    let t = Some(tok.as_str());
    let (c, e) = http(addr, "PUT", "/api/recorder", t, Some(json!({"channels": [{"id": "rade", "mode": "fm"}]}))).await;
    assert_eq!(c, 400, "{e}");

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws.send(WsMsg::Text(json!({"type": "subscribe", "streams": ["recorder"]}).to_string().into())).await.unwrap();
    let s0 = wait_json(&mut ws, 5.0, |v| v["type"] == "recorder.status").await.unwrap();
    assert_eq!(s0["channels"][0]["enabled"], false);

    // on: the default channel (RADE at 10489.640 MHz, where the simulated station is)
    let (c, st) = http(addr, "PUT", "/api/recorder", t, Some(json!({"channels": [{"id": "rade", "enabled": true}]}))).await;
    assert_eq!(c, 200, "{st}");
    let t0 = Instant::now();
    let mut ch = Value::Null;
    while t0.elapsed() < Duration::from_secs(5) {
        let (_, st) = http(addr, "GET", "/api/recorder", None, None).await;
        ch = st["channels"][0].clone();
        if ch["state"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(ch["state"], "running", "{ch}");
    let (_, nb) = http(addr, "GET", "/api/nb", None, None).await;
    let c0 = &nb["channel_table"][ch["channel"].as_u64().unwrap() as usize];
    assert_eq!(c0["owner"], json!({"kind": "background", "name": "rec:rade"}), "{c0}");

    // a whole over (9.8 s, every 14 s from the start), decoded: within 35 s
    let done = wait_json(&mut ws, 40.0, |v| v["type"] == "recorder.over" && v["over"]["post"]["state"] == "done" && v["over"]["info"]["frames"].as_u64().unwrap_or(0) > 70)
        .await
        .expect("no decoded over");
    let o = &done["over"];
    eprintln!("{o:#}");
    assert_eq!(o["mode"], "rade");
    assert_eq!(o["downlink_hz"], 10_489.640e6);
    assert_eq!(o["info"]["eoo"], true);
    assert!(o["info"]["snr_db"]["median"].as_f64().unwrap() > 3.0);
    assert!(o["post"]["info"]["speech_s"].as_f64().unwrap() > 9.0);
    let id = o["id"].as_str().unwrap();
    let (c, list) = http(addr, "GET", "/api/recorder/overs?recorder=rade", None, None).await;
    assert_eq!(c, 200);
    assert!(list["overs"].as_array().unwrap().iter().any(|x| x["id"] == id), "{list}");
    // the files, a range of the audio
    let (c, head, b) = http_raw(addr, "GET", &format!("/api/recorder/overs/{id}/files/speech.wav"), None, None, "").await;
    assert_eq!(c, 200, "{head}");
    assert!(head.to_ascii_lowercase().contains("content-type: audio/wav"));
    assert!(b.len() > 16000 * 2 * 9);
    let (c, head, b) = http_raw(addr, "GET", &format!("/api/recorder/overs/{id}/files/audio.wav"), None, None, "Range: bytes=0-43\r\n").await;
    assert_eq!(c, 206, "{head}");
    assert_eq!(&b[..4], b"RIFF");
    assert_eq!(b.len(), 44);
    let (c, _, _) = http_raw(addr, "GET", &format!("/api/recorder/overs/{id}/files/meta.json"), None, None, "").await;
    assert_eq!(c, 404);
    let (c, _) = http(addr, "GET", "/api/recorder/overs/..%2Fetc", None, None).await;
    assert_eq!(c, 404);
    // re-demodulation (admin), then delete
    let (c, _) = http(addr, "POST", &format!("/api/recorder/overs/{id}/redemod"), None, None).await;
    assert_eq!(c, 403);
    let (c, m) = http(addr, "POST", &format!("/api/recorder/overs/{id}/redemod"), t, Some(json!({"shifts_hz": [0]}))).await;
    assert_eq!(c, 200, "{m}");
    let re = wait_json(&mut ws, 20.0, |v| v["type"] == "recorder.over" && v["over"]["id"] == id && v["over"]["post"]["state"] == "done")
        .await
        .expect("no re-demodulation");
    assert_eq!(re["over"]["info"]["redemod"]["shift_hz"], 0.0);
    let (c, _) = http(addr, "DELETE", &format!("/api/recorder/overs/{id}"), t, None).await;
    assert_eq!(c, 200);
    let (c, _) = http(addr, "GET", &format!("/api/recorder/overs/{id}"), None, None).await;
    assert_eq!(c, 404);
    // off: the channel is given back
    let (c, _) = http(addr, "PUT", "/api/recorder", t, Some(json!({"channels": [{"id": "rade", "enabled": false}]}))).await;
    assert_eq!(c, 200);
    let t0 = Instant::now();
    let mut owner = Value::Null;
    while t0.elapsed() < Duration::from_secs(5) {
        let (_, nb) = http(addr, "GET", "/api/nb", None, None).await;
        owner = nb["channel_table"].as_array().unwrap().iter().find(|c| c["owner"]["name"] == "rec:rade").cloned().unwrap_or(Value::Null);
        if owner.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(owner.is_null(), "{owner}");
    app.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
