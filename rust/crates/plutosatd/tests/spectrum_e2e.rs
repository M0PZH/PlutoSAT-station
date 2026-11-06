//! Spectrum transform lengths end to end (api.md 2 "Spectrum", 6.2): the
//! daemon with the simulated FFT, the wideband view and the narrowband
//! overview at N != 4096 (the messages carry N bins; a reduced request
//! keeps the bin-centre convention), a live change of N, and an FFT core
//! 1.0 (`hardware.sim_fft = "1.0"`: 4096 only) where `GET /api/spectrum`,
//! `PUT` and `nb.config` report the length in use, not the configured one.

use futures_util::{SinkExt, StreamExt};
use plutosatd::app::{App, Hardware};
use plutosatd::config::Config;
use plutosatd::proto::{Header, KIND_SPECTRUM};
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
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len());
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let txt = String::from_utf8_lossy(&out).to_string();
    let code = txt[9..12].parse().unwrap();
    let body = txt.split("\r\n\r\n").nth(1).unwrap_or("");
    // chunked bodies: the JSON object between the first '{' / '[' and the last '}' / ']'
    let start = body.find(['{', '[']).unwrap_or(0);
    let end = body.rfind(['}', ']']).map(|e| e + 1).unwrap_or(body.len());
    (code, serde_json::from_str(&body[start..end]).unwrap_or(Value::Null))
}

struct Daemon {
    addr: SocketAddr,
    app: Arc<App>,
    tok: String,
}

async fn daemon(f: impl FnOnce(&mut Config)) -> Daemon {
    let mut cfg = Config::default();
    cfg.auth.admin_password = "secret".into();
    cfg.hardware.mode = "sim".into();
    f(&mut cfg);
    let hw = Hardware::sim(&cfg).unwrap();
    let app = App::new(cfg, hw);
    app.auto_start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });
    let (_, l) = http(addr, "POST", "/api/login", None, Some(json!({"password": "secret"}))).await;
    Daemon { addr, app, tok: l["token"].as_str().unwrap().to_string() }
}

async fn ws(addr: SocketAddr, sub: Value) -> Ws {
    let (mut w, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    w.send(WsMsg::Text(sub.to_string().into())).await.unwrap();
    w
}

/// The next spectrum message of `source` within `secs`: (bins, centre, bin width, values).
async fn spectrum(w: &mut Ws, source: u8, secs: f64) -> Option<(usize, f64, f64, Vec<f32>)> {
    let t = Instant::now();
    while t.elapsed().as_secs_f64() < secs {
        let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(500), w.next()).await else { continue };
        let WsMsg::Binary(b) = m else { continue };
        let h = Header::parse(&b).unwrap();
        if h.kind != KIND_SPECTRUM || h.source != source {
            continue;
        }
        let n = h.extra as usize;
        let centre = f64::from_le_bytes(b[24..32].try_into().unwrap());
        let bin = f64::from_le_bytes(b[32..40].try_into().unwrap());
        let p = &b[h.hdr_len as usize..];
        let v: Vec<f32> = p.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(v.len(), n, "the payload holds the N of the header");
        return Some((n, centre, bin, v));
    }
    None
}

#[tokio::test]
async fn wideband_and_overview_at_other_lengths() {
    let d = daemon(|c| {
        c.spectrum.fft_len = 1024;
        c.nb.fft_len = 2048;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.clone());
    let (c, s) = http(addr, "GET", "/api/spectrum", None, None).await;
    assert_eq!(c, 200);
    assert_eq!((s["fft_len"].as_u64(), s["fft_len_config"].as_u64(), s["bins"].as_u64()), (Some(1024), Some(1024), Some(1024)), "{s}");
    let (_, nb) = http(addr, "GET", "/api/nb", None, None).await;
    assert_eq!((nb["bins"].as_u64(), nb["fft_len"].as_u64(), nb["bin_hz"].as_f64()), (Some(2048), Some(2048), Some(600e3 / 2048.0)), "{nb}");

    // the full length, and a reduced request (512 of 1024: 2 bins each)
    let mut a = ws(addr, json!({"type": "subscribe", "streams": ["spectrum", "nb.spectrum"]})).await;
    let (n, centre, bin, full) = spectrum(&mut a, 0, 5.0).await.expect("wideband spectrum");
    assert_eq!((n, bin), (1024, 12e6 / 1024.0));
    let (n, _, nb_bin, _) = spectrum(&mut a, 20, 5.0).await.expect("overview");
    assert_eq!((n, nb_bin), (2048, 600e3 / 2048.0));
    let mut b = ws(addr, json!({"type": "subscribe", "streams": ["spectrum"], "spectrum": {"bins": 512, "format": "f32"}})).await;
    let (n, c2, bin2, red) = spectrum(&mut b, 0, 5.0).await.expect("reduced");
    assert_eq!((n, bin2), (512, 2.0 * bin));
    // bin j centred at centre + (j - N/2) x bin, for the reduced bins too:
    // reduced bin j covers full bins 2j, 2j + 1, centred half a full bin above 2j
    assert!((c2 - (centre + bin / 2.0)).abs() < 1e-6, "reduced centre {c2} vs {centre} + half a bin");
    // the simulated carrier at the LO (offset 0): the peaks coincide in frequency
    let peak = |v: &[f32]| v.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).unwrap().0 as f64;
    let f_full = (peak(&full) - 512.0) * bin;
    let f_red = c2 - centre + (peak(&red) - 256.0) * bin2;
    assert!((f_full - f_red).abs() <= bin, "peak at {f_full} Hz (full) and {f_red} Hz (reduced)");
    // a request above N gets N
    let mut c4 = ws(addr, json!({"type": "subscribe", "streams": ["spectrum"], "spectrum": {"bins": 4096}})).await;
    assert_eq!(spectrum(&mut c4, 0, 5.0).await.unwrap().0, 1024);

    // live: the wideband view to 512, the overview to 4096
    let (c, s) = http(addr, "PUT", "/api/spectrum", Some(&tok), Some(json!({"fft_len": 512}))).await;
    assert_eq!((c, s["fft_len"].as_u64()), (200, Some(512)), "{s}");
    let (c, nb) = http(addr, "PUT", "/api/nb", Some(&tok), Some(json!({"fft_len": 4096}))).await;
    assert_eq!((c, nb["bins"].as_u64()), (200, Some(4096)), "{nb}");
    let t = Instant::now();
    let mut got = (0, 0);
    while t.elapsed().as_secs_f64() < 5.0 && got != (512, 4096) {
        if let Some((n, _, _, _)) = spectrum(&mut a, 0, 1.0).await {
            got.0 = n;
        }
        if let Some((n, _, _, _)) = spectrum(&mut a, 20, 1.0).await {
            got.1 = n;
        }
    }
    assert_eq!(got, (512, 4096));
    let a2 = d.app.clone();
    tokio::task::spawn_blocking(move || a2.shutdown()).await.unwrap();
}

#[tokio::test]
async fn fft_core_1_0_reports_the_length_in_use() {
    let d = daemon(|c| {
        c.hardware.sim_fft = "1.0".into();
        c.spectrum.fft_len = 1024;
        c.nb.fft_len = 1024;
    })
    .await;
    let (addr, tok) = (d.addr, d.tok.clone());
    let (_, s) = http(addr, "GET", "/api/spectrum", None, None).await;
    assert_eq!(s["fft_lens"], json!([4096]));
    assert_eq!((s["fft_len"].as_u64(), s["fft_len_config"].as_u64(), s["bins"].as_u64()), (Some(4096), Some(1024), Some(4096)), "{s}");
    let (_, nb) = http(addr, "GET", "/api/nb", None, None).await;
    assert_eq!((nb["bins"].as_u64(), nb["fft_len"].as_u64(), nb["fft_len_config"].as_u64()), (Some(4096), Some(4096), Some(1024)), "{nb}");
    assert_eq!(nb["bin_hz"].as_f64(), Some(600e3 / 4096.0));
    // nb.config on /ws (subscribing to nb.spectrum sends it) and a PUT
    let mut a = ws(addr, json!({"type": "subscribe", "streams": ["nb.spectrum", "spectrum"]})).await;
    let (_, c) = http(addr, "PUT", "/api/nb", Some(&tok), Some(json!({"fft_len": 512}))).await;
    assert_eq!((c["fft_len"].as_u64(), c["fft_len_config"].as_u64()), (Some(4096), Some(512)), "{c}");
    let t = Instant::now();
    let mut cfg = Value::Null;
    while t.elapsed().as_secs_f64() < 3.0 {
        let Ok(Some(Ok(WsMsg::Text(m)))) = tokio::time::timeout(Duration::from_millis(500), a.next()).await else { continue };
        let v: Value = serde_json::from_str(&m).unwrap();
        if v["type"] == "nb.config" && v["fft_len_config"] == 512 {
            cfg = v;
            break;
        }
    }
    assert_eq!((cfg["bins"].as_u64(), cfg["fft_len"].as_u64()), (Some(4096), Some(4096)), "nb.config: {cfg}");
    let (_, s) = http(addr, "PUT", "/api/spectrum", Some(&tok), Some(json!({"fft_len": 2048}))).await;
    assert_eq!((s["fft_len"].as_u64(), s["fft_len_config"].as_u64(), s["bins"].as_u64()), (Some(4096), Some(2048), Some(4096)), "{s}");
    assert_eq!(spectrum(&mut a, 0, 5.0).await.unwrap().0, 4096);
    assert_eq!(spectrum(&mut a, 20, 5.0).await.unwrap().0, 4096);
    let a2 = d.app.clone();
    tokio::task::spawn_blocking(move || a2.shutdown()).await.unwrap();
}

#[tokio::test]
async fn display_defaults_validate_merge_and_broadcast() {
    let d = daemon(|c| {
        c.spectrum.display.auto = false;
        c.spectrum.display.min_db = -125.0;
    }).await;
    let (_, initial) = http(d.addr, "GET", "/api/spectrum", None, None).await;
    assert_eq!(initial["display"]["min_db"], -125.0);
    assert_eq!(initial["display"]["occupancy_threshold_db"], 3.0);
    assert_eq!(initial["display"]["occupancy_hysteresis_db"], 2.0);
    let mut w = ws(d.addr, json!({"type":"subscribe", "streams":["spectrum"]})).await;
    let (code, _) = http(d.addr, "PUT", "/api/spectrum", Some(&d.tok), Some(json!({"display":{"max_db":-130}}))).await;
    assert_eq!(code, 400);
    for patch in [json!({"occupancy_threshold_db": -1}), json!({"occupancy_threshold_db": 61}),
        json!({"occupancy_hysteresis_db": -1}), json!({"occupancy_hysteresis_db": 31})] {
        let (code, _) = http(d.addr, "PUT", "/api/spectrum", Some(&d.tok), Some(json!({"display": patch}))).await;
        assert_eq!(code, 400);
    }
    let (code, changed) = http(d.addr, "PUT", "/api/spectrum", Some(&d.tok), Some(json!({"display":{"max_db":-25,"wf_min_db":-115,"occupancy_threshold_db":7,"occupancy_hysteresis_db":2.5}}))).await;
    assert_eq!(code, 200);
    assert_eq!(changed["display"]["min_db"], -125.0);
    assert_eq!(changed["display"]["max_db"], -25.0);
    assert_eq!(changed["display"]["auto"], false);
    let broadcast = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(Ok(m)) = w.next().await {
            if let WsMsg::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "spectrum.config" && v["display"]["max_db"] == -25.0 { return v; }
            }
        }
        panic!("missing display broadcast");
    }).await.unwrap();
    assert_eq!(broadcast["display"]["wf_min_db"], -115.0);
    assert_eq!(broadcast["display"]["occupancy_threshold_db"], 7.0);
    assert_eq!(broadcast["display"]["occupancy_hysteresis_db"], 2.5);
    let (_, current) = http(d.addr, "GET", "/api/spectrum", None, None).await;
    assert_eq!(current["display"], changed["display"]);
    w.close(None).await.ok();
    d.app.shutdown();
}
