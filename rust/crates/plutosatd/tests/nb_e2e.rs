//! Narrowband receive end to end on the host: the daemon against the
//! simulated nbiq core (MockRegs registers, ring memory filled from a
//! synthetic band of carriers), driven over HTTP and the WebSocket like the
//! front end: users open sessions and tune, get audio and meter messages,
//! an eighth user is refused (seven user channels around the overview), the
//! overview / zoom / wideband spectra share the FFT, a disconnect frees the
//! channel. A 2.0 core (five channels) gives four user channels.

use futures_util::{SinkExt, StreamExt};
use plutosatd::app::{App, Hardware};
use plutosatd::config::Config;
use plutosatd::nb::band::{Band, Kind, Signal};
use plutosatd::nb::dsp::peak_freq;
use plutosatd::nb::fake::FakeNbiq;
use plutosatd::proto::{Header, FLAG_DISCONT, KIND_NB_AUDIO, KIND_NB_METER, KIND_SPECTRUM};
use plutosatd::rx::fake::{FakeRxDevice, FakeSignal, TsSource};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn http(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", b.len());
    if !b.is_empty() {
        req += "Content-Type: application/json\r\n";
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

async fn send(ws: &mut Ws, v: Value) {
    ws.send(WsMsg::Text(v.to_string().into())).await.unwrap();
}

fn json_of(m: &WsMsg) -> Option<Value> {
    match m {
        WsMsg::Text(t) => serde_json::from_str(t.as_str()).ok(),
        _ => None,
    }
}

/// Read until `f` says done (or the timeout).
async fn until(ws: &mut Ws, secs: f64, mut f: impl FnMut(&WsMsg) -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        match tokio::time::timeout(end - Instant::now(), ws.next()).await {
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

/// The next JSON message of a type.
async fn reply(ws: &mut Ws, types: &[&str]) -> Value {
    let mut out = Value::Null;
    assert!(
        until(ws, 5.0, |m| {
            if let Some(v) = json_of(m) {
                if types.iter().any(|t| v["type"] == *t) {
                    out = v;
                    return true;
                }
            }
            false
        })
        .await,
        "no {types:?}"
    );
    out
}

async fn connect(addr: SocketAddr) -> (Ws, u64) {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let h = reply(&mut ws, &["hello"]).await;
    assert!(h["streams"].as_array().unwrap().iter().any(|s| s == "nb.spectrum"));
    (ws, h["client"].as_u64().unwrap())
}

#[derive(Default)]
struct Rx {
    audio: Vec<i16>,
    msgs: Vec<Header>,
    meters: Vec<(f32, f32)>,
    spectra: Vec<(u8, f64, f64)>,
}

/// Collect NB audio / meter / spectrum messages for `secs`.
async fn collect(ws: &mut Ws, secs: f64) -> Rx {
    let mut r = Rx::default();
    until(ws, secs, |m| {
        if let WsMsg::Binary(b) = m {
            let h = Header::parse(b).unwrap();
            match h.kind {
                KIND_NB_AUDIO => {
                    let p = &b[h.hdr_len as usize..];
                    assert_eq!(p.len(), 2 * h.extra as usize);
                    r.audio.extend(p.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
                    r.msgs.push(h);
                }
                KIND_NB_METER => {
                    let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                    r.meters.push((f(24), f(36)));
                }
                KIND_SPECTRUM => {
                    let c = f64::from_le_bytes(b[24..32].try_into().unwrap());
                    let w = f64::from_le_bytes(b[32..40].try_into().unwrap());
                    r.spectra.push((h.source, c, w));
                }
                _ => {}
            }
        }
        false
    })
    .await;
    r
}

fn carrier(f: f64, level: f64) -> Signal {
    Signal { freq_hz: f, level_dbfs: level, kind: Kind::Carrier, seed: 0 }
}

/// Audio frequency in the second half of what was collected.
fn tone(r: &Rx) -> f64 {
    let a = &r.audio[r.audio.len() / 2..];
    peak_freq(a, 12e3, 200.0, 3000.0).0
}

#[tokio::test]
async fn narrowband_sessions_end_to_end() {
    let lo = 744.5e6;
    let band = Band { noise_dbfs_hz: -140.0, signals: vec![carrier(739.6e6, -50.0), carrier(739.9e6, -60.0), carrier(739.65e6, -55.0)] };
    let nb = FakeNbiq::new(band, lo, 12e6);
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
    let app = App::new(Config::default(), Hardware::with_fakes(fake, nb.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });

    let (c, info) = http(addr, "GET", "/api/nb", None).await;
    assert_eq!(c, 200);
    assert_eq!(info["available"], true);
    assert_eq!(info["channels"], 7);
    assert_eq!(info["centre_hz"], 739.75e6);
    assert_eq!(info["offset_hz"], 739.75e6 - lo);
    assert!((info["bin_hz"].as_f64().unwrap() - 146.484375).abs() < 1e-9);
    assert_eq!(info["running"], false, "nothing runs before someone uses it");
    let (c, _) = http(addr, "PUT", "/api/nb", Some(json!({"centre_hz": 739.8e6}))).await;
    assert_eq!(c, 403, "the overview is admin only");

    // ---- seven users
    let mut users = Vec::new();
    for _ in 0..8 {
        users.push(connect(addr).await);
    }
    // A: USB, dial 1 kHz below the 739.6 MHz carrier -> 1000 Hz
    let (wa, ida) = &mut users[0];
    let ida = *ida;
    send(wa, json!({"type": "nb.open", "id": 1, "freq_hz": 739.6e6 - 1000.0, "mode": "usb", "name": " M0ABC<script>!"})).await;
    let sa = reply(wa, &["nb.session", "error"]).await;
    assert_eq!(sa["type"], "nb.session", "{sa}");
    assert_eq!(sa["name"], "M0ABCscript", "sanitised");
    assert_eq!(sa["request_id"], 1);
    assert_eq!(sa["channel"], 0);
    assert_eq!(sa["client"], ida);
    assert!(nb.enabled(0) && nb.enabled(4), "user channel and overview on");
    // every client learns about it (nb.sessions)
    let (we8, _) = &mut users[7];
    let ss = reply(we8, &["nb.sessions"]).await;
    assert_eq!(ss["sessions"][0]["name"], "M0ABCscript", "{ss}");
    assert_eq!(ss["channels_free"], 6);
    // B: LSB, dial 1.5 kHz above the 739.9 MHz carrier -> 1500 Hz
    let (wb, _) = &mut users[1];
    send(wb, json!({"type": "nb.open", "freq_hz": 739.9e6 + 1500.0, "mode": "lsb", "filter_hz": 2400})).await;
    let sb = reply(wb, &["nb.session", "error"]).await;
    assert_eq!(sb["channel"], 1, "{sb}");
    assert_eq!(sb["passband_hz"], json!([739.9e6 + 1500.0 - 2700.0, 739.9e6 + 1500.0 - 300.0]));
    // channel 4 is the overview's: users 5..7 get channels 5..7
    for (k, f, ch) in [(2, 739.7e6, 2), (3, 739.8e6, 3), (4, 739.62e6, 5), (5, 739.68e6, 6), (6, 739.72e6, 7)] {
        let (w, _) = &mut users[k];
        send(w, json!({"type": "nb.open", "freq_hz": f, "mode": "cw"})).await;
        let s = reply(w, &["nb.session", "error"]).await;
        assert_eq!(s["channel"], ch, "{s}");
        assert_eq!(s["filter_hz"], 500.0, "the mode's default filter");
    }
    assert!((0..8).all(|c| nb.enabled(c)), "all eight channels on");
    let (_, info) = http(addr, "GET", "/api/nb", None).await;
    let table: Vec<(u64, String)> = info["channel_table"].as_array().unwrap().iter().map(|c| (c["channel"].as_u64().unwrap(), c["state"].as_str().unwrap().to_string())).collect();
    assert_eq!(table.iter().map(|c| c.0).collect::<Vec<_>>(), (0..8).collect::<Vec<_>>(), "{info}");
    assert_eq!(table[4].1, "overview");
    // the eighth is refused, over the WebSocket and over REST
    let (we, ide) = &mut users[7];
    let ide = *ide;
    send(we, json!({"type": "nb.open", "id": "x", "freq_hz": 739.75e6})).await;
    let e = reply(we, &["nb.session", "error"]).await;
    assert_eq!((e["type"].as_str(), e["code"].as_str(), e["id"].as_str()), (Some("error"), Some("no_free_channel"), Some("x")), "{e}");
    assert!(e["message"].as_str().unwrap().contains("no free narrowband channel"));
    let (c, e) = http(addr, "POST", "/api/nb/sessions", Some(json!({"client": ide, "freq_hz": 739.75e6}))).await;
    assert_eq!((c, e["code"].as_str()), (409, Some("no_free_channel")), "{e}");
    let (c, e) = http(addr, "POST", "/api/nb/sessions", Some(json!({"client": 999, "freq_hz": 739.75e6}))).await;
    assert_eq!(c, 404, "{e}");
    let (_, info) = http(addr, "GET", "/api/nb", None).await;
    assert_eq!(info["channels_free"], 0);
    assert_eq!(info["sessions"].as_array().unwrap().len(), 7);
    // invalid settings
    let (wa, _) = &mut users[0];
    send(wa, json!({"type": "nb.set", "freq_hz": 741e6})).await;
    let e = reply(wa, &["nb.session", "error"]).await;
    assert_eq!(e["code"], "invalid", "{e}");

    // ---- audio: A and B at the same time
    let (a, b) = {
        let (x, y) = users.split_at_mut(1);
        let wa = &mut x[0].0;
        let wb = &mut y[0].0;
        tokio::join!(collect(wa, 2.5), collect(wb, 2.5))
    };
    for (name, r, f, lvl) in [("A", &a, 1000.0, -50.0), ("B", &b, 1500.0, -60.0)] {
        let n = r.msgs.len();
        eprintln!(
            "{name}: {n} audio messages ({} samples), {} meter readings, tone {:.1} Hz, level {:?}",
            r.audio.len(),
            r.meters.len(),
            tone(r),
            r.meters.last()
        );
        assert!((70..=90).contains(&n), "{name}: ~33 messages/s: {n}");
        assert!(r.msgs.iter().all(|h| h.extra == 360 && h.source <= 1));
        assert!(r.msgs[1..].iter().all(|h| h.flags & FLAG_DISCONT == 0), "{name}: no gaps");
        assert!(r.msgs.windows(2).all(|w| w[1].seq == w[0].seq + 1 && w[1].ts == w[0].ts + 360), "{name}: sequence and sample counter");
        assert!((tone(r) - f).abs() <= 2.0, "{name}: tone {}", tone(r));
        assert!((20..=30).contains(&r.meters.len()), "{name}: meter ~10 Hz: {}", r.meters.len());
        let m = r.meters.last().unwrap();
        assert!((m.0 as f64 - lvl).abs() < 1.5, "{name}: meter {m:?}");
    }

    // ---- fine tuning inside the channel, then a move that re-centres it
    let (wa, _) = &mut users[0];
    send(wa, json!({"type": "nb.set", "freq_hz": 739.6e6 - 2500.0})).await;
    let s = reply(wa, &["nb.session", "error"]).await;
    assert_eq!(s["recentres"], 0, "{s}");
    let r = collect(wa, 1.5).await;
    assert!((tone(&r) - 2500.0).abs() <= 2.0, "fine tune: {}", tone(&r));
    send(wa, json!({"type": "nb.set", "freq_hz": 739.65e6 - 800.0})).await;
    let s = reply(wa, &["nb.session", "error"]).await;
    assert_eq!(s["recentres"], 1, "{s}");
    assert!((nb.centre(0) - s["channel_centre_hz"].as_f64().unwrap()).abs() < 1.0);
    let r = collect(wa, 1.5).await;
    assert!((tone(&r) - 800.0).abs() <= 2.0, "re-centred: {}", tone(&r));
    assert!(r.msgs.iter().all(|h| h.flags & FLAG_DISCONT == 0), "a retune is not a gap");
    // REST update of another user's session: allowed (no login configured), notified on its WebSocket
    let id_b = b.msgs[0].source;
    assert_eq!(id_b, 1);
    let sid_b = sb["id"].as_u64().unwrap();
    let (c, v) = http(addr, "PUT", &format!("/api/nb/sessions/{sid_b}"), Some(json!({"agc": "slow"}))).await;
    assert_eq!((c, v["agc"].as_str()), (200, Some("slow")), "{v}");
    let (wb, _) = &mut users[1];
    let n = reply(wb, &["nb.session"]).await;
    assert_eq!(n["agc"], "slow");

    // ---- spectra: overview + zoom (A) and the wideband view (C) share the FFT
    let (wa, _) = &mut users[0];
    send(wa, json!({"type": "subscribe", "streams": ["nb.spectrum", "nb.zoom"], "spectrum": {"bins": 1024, "format": "u8"}})).await;
    let (wc, _) = &mut users[2];
    send(wc, json!({"type": "subscribe", "streams": ["spectrum"]})).await;
    let (ra, rc) = {
        let (x, y) = users.split_at_mut(2);
        tokio::join!(collect(&mut x[0].0, 4.0), collect(&mut y[0].0, 4.0))
    };
    let ov: Vec<_> = ra.spectra.iter().filter(|s| s.0 == 0x14).collect();
    let zoom: Vec<_> = ra.spectra.iter().filter(|s| s.0 == 0x10).collect();
    let wide: Vec<_> = rc.spectra.iter().filter(|s| s.0 == 0).collect();
    eprintln!("4 s: {} overview, {} zoom, {} wideband frames", ov.len(), zoom.len(), wide.len());
    assert!(ov.len() >= 110, "overview ~30 fps: {}", ov.len());
    assert!(zoom.len() >= 42, "zoom ~11.7 fps (ARM): {}", zoom.len());
    assert!(wide.len() >= 110, "wideband ~30 fps: {}", wide.len());
    // 1024 of 4096 bins: each the max of 4, the centre 1.5 full bins up (bin k at centre + (k - 512) x 4 bins)
    assert!((ov[0].1 - (739.75e6 + 1.5 * 146.484375)).abs() < 1.0 && (ov[0].2 - 4.0 * 146.484375).abs() < 1e-6, "{:?}", ov[0]);
    assert!((zoom[0].1 - (nb.centre(0) + 1.5 * 48e3 / 4096.0)).abs() < 1.0 && (zoom[0].2 - 4.0 * 48e3 / 4096.0).abs() < 1e-6, "{:?}", zoom[0]);
    let (_, sp) = http(addr, "GET", "/api/spectrum", None).await;
    let srcs = sp["sources"].as_array().unwrap();
    eprintln!("FFT sources: {}", serde_json::to_string(srcs).unwrap());
    assert_eq!(srcs.len(), 2, "wideband and overview on the PL FFT: {sp}");
    for x in srcs {
        assert!(x["fps"].as_f64().unwrap() > 28.0, "{x}");
    }

    // ---- a user leaves: the channel is free for the eighth
    let (wa, _) = users.remove(0);
    drop(wa);
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let (_, info) = http(addr, "GET", "/api/nb", None).await;
        if info["channels_free"] == 1 {
            break;
        }
        assert!(Instant::now() < end, "channel not freed: {info}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!nb.enabled(0), "the channel is disabled");
    let (we, _) = &mut users[6];
    send(we, json!({"type": "nb.open", "freq_hz": 739.6e6 - 1000.0})).await;
    let s = reply(we, &["nb.session", "error"]).await;
    assert_eq!(s["channel"], 0, "{s}");
    let r = collect(we, 0.5).await;
    assert!(r.msgs[0].flags & FLAG_DISCONT != 0 && r.msgs[0].ts == 0, "the first block starts a timeline: {:?}", r.msgs[0]);
    send(we, json!({"type": "nb.close"})).await;
    let s = reply(we, &["nb.closed"]).await;
    assert_eq!(s["reason"], "closed");

    // ---- latency through the daemon, CPU
    let (_, st) = http(addr, "GET", "/api/stats", None).await;
    eprintln!("NB audio latency (host): {}\nNB stats: {}", st["nb_audio_latency"], st["nb"]);
    assert!(st["nb_audio_latency"]["count"].as_u64().unwrap() > 100);
    assert!(st["per_client"].as_array().unwrap().len() >= 4);

    // ---- everyone gone: the core is released after the linger time
    drop(users);
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        let (_, info) = http(addr, "GET", "/api/nb", None).await;
        if info["running"] == false {
            break;
        }
        assert!(Instant::now() < end, "core not released: {info}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(!nb.enabled(4));
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}

#[tokio::test]
async fn narrowband_on_a_2_0_core() {
    let lo = 744.5e6;
    let band = Band { noise_dbfs_hz: -140.0, signals: vec![carrier(739.6e6, -50.0)] };
    let nb = FakeNbiq::new(band, lo, 12e6);
    // five channels, the ring address RING_BASE | offset
    nb.set_core(0x0002_0000, 5);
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
    let app = App::new(Config::default(), Hardware::with_fakes(fake, nb.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let r = plutosatd::api::router(app.clone());
    tokio::spawn(async move { axum::serve(listener, r).await });

    let mut users = Vec::new();
    for _ in 0..5 {
        users.push(connect(addr).await);
    }
    for (k, f) in [(0, 739.6e6 - 1000.0), (1, 739.7e6), (2, 739.8e6), (3, 739.65e6)] {
        let (w, _) = &mut users[k];
        send(w, json!({"type": "nb.open", "freq_hz": f, "mode": "usb"})).await;
        let s = reply(w, &["nb.session", "error"]).await;
        assert_eq!(s["channel"], k, "{s}");
    }
    let (we, _) = &mut users[4];
    send(we, json!({"type": "nb.open", "freq_hz": 739.75e6})).await;
    let e = reply(we, &["nb.session", "error"]).await;
    assert_eq!(e["code"], "no_free_channel", "{e}");
    let (_, info) = http(addr, "GET", "/api/nb", None).await;
    assert_eq!((info["channels"].as_u64(), info["channels_free"].as_u64()), (Some(4), Some(0)), "{info}");
    assert_eq!(info["channel_table"].as_array().unwrap().len(), 5, "{info}");
    assert!(!nb.enabled(5) && nb.enabled(4));
    // the overview's ring: 1 MB at 0x3ED00000, aligned for the 2.0 rule
    let ch4 = 0x100 + 0x40 * 4;
    assert_eq!((nb.regs().peek(ch4 + 0x10), nb.regs().peek(ch4 + 0x14)), (0x3ED0_0000, 0x000F_FFFF));
    // 2 x 112 taps (allocate() over 4 x 48 k + 600 k)
    assert_eq!(nb.regs().peek(0x100 + 0x0C) & 0x7F, 112);
    let (wa, _) = &mut users[0];
    let r = collect(wa, 1.5).await;
    assert!((tone(&r) - 1000.0).abs() <= 2.0, "tone {}", tone(&r));
    drop(users);
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.shutdown()).await.unwrap();
}
