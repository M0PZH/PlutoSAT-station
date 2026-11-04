//! A test client for plutosatd's /ws: subscribes to a slot's streams,
//! prints per-second counts and the status, checks the media framing,
//! and writes the video access units to a file (Annex B / OBU stream) so
//! that ffmpeg can check they decode.
//!
//!   cargo run --example wsclient -- ws://HOST:8080/ws [SECONDS] [VIDEO_OUT] [TOKEN]

use futures_util::{SinkExt, StreamExt};
use plutosatd::proto::{Header, FLAG_DISCONT, FLAG_KEY, KIND_AUDIO, KIND_CONSTELLATION, KIND_SPECTRUM, KIND_VIDEO};
use std::io::Write;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let url = a.get(1).cloned().unwrap_or("ws://127.0.0.1:8080/ws".into());
    let secs: f64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(20.0);
    let out = a.get(3).cloned();
    let url = match a.get(4) {
        Some(t) => format!("{url}?token={t}"),
        None => url,
    };
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.expect("connect");
    let sub = r#"{"type":"subscribe","streams":["rx0.status","rx0.video","rx0.audio","rx0.constellation","spectrum"],"spectrum":{"bins":1024,"format":"u8"}}"#;
    ws.send(Message::Text(sub.into())).await.unwrap();
    let mut file = out.as_ref().map(|p| std::fs::File::create(p).unwrap());
    let t0 = Instant::now();
    let mut tick = Instant::now();
    let (mut v, mut au, mut c, mut s, mut vb, mut ab) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut tv, mut ta, mut keys, mut discs, mut vgaps) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut last_vseq: Option<u32> = None;
    let mut started = false;
    let mut status = String::new();
    let mut spec = String::new();
    while t0.elapsed().as_secs_f64() < secs {
        let m = match tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(_) => break,
            Err(_) => continue,
        };
        match m {
            Message::Binary(b) => {
                let h = Header::parse(&b).expect("header");
                let body = &b[h.hdr_len as usize..];
                match h.kind {
                    KIND_VIDEO => {
                        if !started {
                            assert!(h.flags & FLAG_KEY != 0, "video must start on a key frame");
                            started = true;
                        }
                        if let Some(p) = last_vseq {
                            if h.seq != p.wrapping_add(1) {
                                vgaps += 1;
                            }
                        }
                        last_vseq = Some(h.seq);
                        keys += (h.flags & FLAG_KEY != 0) as u64;
                        discs += (h.flags & FLAG_DISCONT != 0) as u64;
                        if h.flags & FLAG_DISCONT != 0 {
                            assert!(h.flags & FLAG_KEY != 0, "discontinuous video must be a key frame");
                            println!("{:5.1} s: video discontinuity (key frame, seq {})", t0.elapsed().as_secs_f64(), h.seq);
                        }
                        v += 1;
                        vb += body.len() as u64;
                        tv += 1;
                        if let Some(f) = file.as_mut() {
                            f.write_all(body).unwrap();
                        }
                    }
                    KIND_AUDIO => {
                        au += 1;
                        ab += body.len() as u64;
                        ta += 1;
                    }
                    KIND_CONSTELLATION => c += 1,
                    KIND_SPECTRUM => {
                        s += 1;
                        // u8 dB = -140 + 0.5 v: median (floor), peak, bins 10 dB above the floor
                        let mut v: Vec<u8> = body.to_vec();
                        v.sort_unstable();
                        let med = v[v.len() / 2] as f64 * 0.5 - 140.0;
                        let max = *v.last().unwrap() as f64 * 0.5 - 140.0;
                        let bw = body.iter().filter(|&&x| x as f64 * 0.5 - 140.0 > med + 10.0).count() as f64
                            * f64::from_le_bytes(b[32..40].try_into().unwrap());
                        spec = format!("floor {med:.1} dBFS peak {max:.1} dBFS, {:.2} MHz above floor+10 dB, navg {}", bw / 1e6, u16::from_le_bytes([b[48], b[49]]));
                    }
                    _ => {}
                }
            }
            Message::Text(t) => {
                let j: serde_json::Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                match j["type"].as_str() {
                    Some("rx.status") => {
                        status = format!(
                            "{} {} {}{} Es/N0 {} MER {} BER {} f {} TS {} pps",
                            j["state"], j["fs_state"], j["modcod"], if j["pilots"] == true { " pilots" } else { "" },
                            j["esn0_db"], j["mer_db"], j["ber_pre"], j["freq_hz"], j["ts_rate_pps"]
                        )
                    }
                    Some("rx.media") => println!("media: {}", j),
                    Some("event") => println!("event: {}", j["message"]),
                    Some("error") => println!("error: {}", j["message"]),
                    _ => {}
                }
            }
            _ => {}
        }
        if tick.elapsed() >= Duration::from_secs(1) {
            tick = Instant::now();
            println!(
                "{:5.1} s: video {v}/s ({:.0} kbit/s), audio {au}/s ({:.0} kbit/s), const {c}/s, spectrum {s}/s | {status} | {spec}",
                t0.elapsed().as_secs_f64(),
                vb as f64 * 8e-3,
                ab as f64 * 8e-3
            );
            (v, au, c, s, vb, ab) = (0, 0, 0, 0, 0, 0);
        }
    }
    println!("total: {tv} video AUs ({keys} key, {discs} discontinuities, {vgaps} sequence gaps), {ta} audio frames");
}
