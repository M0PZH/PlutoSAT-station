//! The narrowband uplink WebSocket `/ws/nbtx` (api.md section 8.3): admin
//! only. The connection that arms controls narrowband transmit: it sends
//! the heartbeat, the on-air requests, the microphone audio (binary kind
//! 18), CW text and FT8 / FT4 messages, and gets `nbtx.status` at 5 Hz,
//! `nbtx.state`, `nbtx.ft8_tx` / `nbtx.ft8_done`. When it closes, TX stops.

use super::slot::NbTx;
use super::source::{ft8_check, Ft8Wave};
use crate::api::{role_of, ApiError};
use crate::app::App;
use crate::auth::Role;
use crate::hub::Client;
use crate::proto::mono_us;
use crate::tx::slot::{TxError, TxState};
use crate::util::{round, unix_time};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Binary kind of a microphone block (client -> server).
pub const KIND_UP_MIC: u8 = 18;
/// Header length of the uplink messages (api.md 7.3).
pub const UP_HDR: usize = 32;
/// Codec ids of a microphone block: 0 (as declared: s16le) or 1.
pub const MIC_S16: u16 = 1;

/// A microphone block: (sequence number, samples).
pub fn parse_mic(b: &[u8]) -> Result<(u32, Vec<i16>), String> {
    if b.len() < UP_HDR {
        return Err(format!("binary message of {} bytes: shorter than the header", b.len()));
    }
    if b[0] != 1 {
        return Err(format!("binary message version {}", b[0]));
    }
    if b[1] != KIND_UP_MIC {
        return Err(format!("binary kind {} (18: microphone audio)", b[1]));
    }
    let hl = u16::from_le_bytes([b[4], b[5]]) as usize;
    if hl < UP_HDR || hl > b.len() {
        return Err(format!("header length {hl} (at least {UP_HDR}, at most the message)"));
    }
    let codec = u16::from_le_bytes([b[6], b[7]]);
    if codec != 0 && codec != MIC_S16 {
        return Err(format!("microphone codec {codec} (1: int16 PCM, 12 kHz mono)"));
    }
    let p = &b[hl..];
    if !p.len().is_multiple_of(2) || p.len() > 2 * 12000 {
        return Err(format!("microphone payload of {} bytes (int16 samples, at most 1 s)", p.len()));
    }
    let seq = u32::from_le_bytes(b[8..12].try_into().unwrap());
    Ok((seq, p.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()))
}

/// Build a microphone block (tests, example clients).
pub fn mic_msg(seq: u32, capture_us: i64, samples: &[i16]) -> Vec<u8> {
    let mut v = Vec::with_capacity(UP_HDR + 2 * samples.len());
    v.extend_from_slice(&[1, KIND_UP_MIC, 0, 0]);
    v.extend_from_slice(&(UP_HDR as u16).to_le_bytes());
    v.extend_from_slice(&MIC_S16.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&capture_us.to_le_bytes());
    v.extend_from_slice(&((samples.len() as u64 * 1_000_000 / 12000) as u32).to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

pub async fn handler(State(app): State<Arc<App>>, headers: HeaderMap, RawQuery(q): RawQuery, ws: WebSocketUpgrade) -> Response {
    let role = role_of(&app, &headers, q.as_deref());
    if role == Role::None {
        return ApiError(StatusCode::UNAUTHORIZED, "not logged in".into()).into_response();
    }
    if role < Role::Admin {
        return ApiError(StatusCode::FORBIDDEN, "narrowband transmit needs the admin role".into()).into_response();
    }
    let token = crate::auth::token_from(&headers, q.as_deref());
    ws.max_message_size(1 << 20).on_upgrade(move |sock| client(app, sock, role, token))
}

fn text(v: Value) -> Message {
    Message::Text(v.to_string().into())
}

async fn client(app: Arc<App>, sock: WebSocket, role: Role, token: Option<String>) {
    let c = app.hub.add_kind(role, token, true);
    tracing::debug!(client = c.id, "nbtx uplink connected");
    let n = &app.nbtx;
    c.send_control(text(json!({
        "type": "nbtx.hello", "protocol": 1, "protocol_minor": crate::proto::PROTOCOL_MINOR,
        "server": concat!("plutosatd ", env!("CARGO_PKG_VERSION")), "role": role.as_str(), "client": c.id,
        "nbtx": n.shared.json(),
    })));
    let stall = Duration::from_secs_f64(app.cfg.lock().unwrap().ws.stall_s.max(1.0));
    let (mut tx, mut rx) = sock.split();
    let writer = async {
        while let Some(m) = c.next().await {
            match tokio::time::timeout(stall, tx.send(m)).await {
                Ok(Ok(())) => {}
                _ => break,
            }
        }
        let _ = tx.send(Message::Close(None)).await;
    };
    let reader = async {
        let mut warned = false;
        while let Some(Ok(msg)) = rx.next().await {
            match msg {
                Message::Text(t) => request(&app, &c, t.as_str()).await,
                Message::Binary(b) => {
                    let n = &app.nbtx;
                    let err = if n.shared.controller() != Some(c.id) {
                        Some(("not_controller", "audio from a connection that does not control narrowband transmit (nbtx.arm first) is discarded".to_string()))
                    } else {
                        match parse_mic(&b) {
                            Ok((seq, s)) => {
                                let mut m = n.shared.inputs.mic.lock().unwrap();
                                if n.shared.state() == TxState::OnAir {
                                    m.push(seq, &s);
                                } else {
                                    m.stats.not_on_air += 1;
                                }
                                None
                            }
                            Err(e) => Some(("invalid", e)),
                        }
                    };
                    if let Some((code, m)) = err {
                        if !warned {
                            warned = true;
                            c.send_control(text(json!({"type": "error", "code": code, "message": m})));
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
    app.nbtx.client_gone(c.id);
    app.hub.remove(c.id);
    tracing::debug!(client = c.id, "nbtx uplink disconnected");
}

fn error_to(c: &Client, req: &Value, e: &TxError) {
    c.send_control(text(json!({"type": "error", "message": e.message, "code": e.code,
        "request": req["type"], "id": req.get("id").cloned().unwrap_or(Value::Null)})));
}

fn ok_to(c: &Client, req: &Value, mut v: Value) {
    if v.get("type").is_none() {
        v["type"] = "nbtx.ok".into();
    }
    v["request"] = req["type"].clone();
    if let Some(id) = req.get("id") {
        v["request_id"] = id.clone();
    }
    c.send_control(text(v));
}

fn controller_only(n: &NbTx, c: &Client) -> Result<(), TxError> {
    match n.shared.controller() {
        Some(x) if x == c.id => Ok(()),
        Some(_) => Err(TxError::new(409, "not_controller", "another connection controls narrowband transmit")),
        None => Err(TxError::new(409, "not_armed", "arm first (nbtx.arm)")),
    }
}

/// `nbtx.cw`: queue text, or clear.
fn cw(n: &NbTx, v: &Value) -> Result<Value, TxError> {
    let mut k = n.shared.inputs.cw.lock().unwrap();
    if v["clear"].as_bool() == Some(true) {
        k.clear();
    }
    let (queued, dropped) = match v["text"].as_str() {
        Some(t) => k.push_text(t),
        None => (0, 0),
    };
    Ok(json!({"cw": {"queued": queued, "dropped": dropped, "pending": k.pending(), "pending_s": round(k.pending_s(), 2)}}))
}

/// `nbtx.ft8`: message, parity, enable, halt.
fn ft8(n: &NbTx, v: &Value) -> Result<Value, TxError> {
    let cfg = n.shared.config();
    // a new message's waveform is made here, before the transmit thread's
    // lock is taken: making it takes longer than the ring's lead
    let fmode = cfg.mode.ft8_mode().unwrap_or(n.shared.inputs.ft8.lock().unwrap().mode);
    let text = match v.get("text").map(|t| t.as_str()) {
        None => None,
        Some(Some(s)) if !s.trim().is_empty() => {
            let t = ft8_check(fmode, s).map_err(|e| TxError::new(400, "invalid", e))?;
            let w = Ft8Wave::new(fmode, &t, cfg.ft8_audio_hz).map_err(|e| TxError::new(400, "invalid", e))?;
            Some(Some((t, w)))
        }
        Some(_) => Some(None),
    };
    let mut f = n.shared.inputs.ft8.lock().unwrap();
    if let Some(m) = cfg.mode.ft8_mode() {
        f.set_mode(m, cfg.ft8_audio_hz);
    }
    if let Some(t) = text {
        f.text = match t {
            Some((t, w)) => {
                f.offer(w);
                Some(t)
            }
            None => None,
        };
    }
    match v["parity"].as_str() {
        Some("even") => f.parity = 0,
        Some("odd") => f.parity = 1,
        Some(p) => return Err(TxError::new(400, "invalid", format!("parity '{p}' (even, odd)"))),
        None => {}
    }
    if v["halt"].as_bool() == Some(true) {
        f.halt();
    }
    if let Some(e) = v["enabled"].as_bool() {
        if e && cfg.mode.ft8_mode().is_none() {
            return Err(TxError::new(409, "invalid", format!("the mode is {}: set ft8 or ft4 first", cfg.mode.as_str())));
        }
        if e && f.text.is_none() {
            return Err(TxError::new(400, "invalid", "no message to send"));
        }
        f.enabled = e;
    }
    Ok(json!({"ft8": f.json(unix_time())}))
}

async fn request(app: &App, c: &Client, t: &str) {
    let v: Value = match serde_json::from_str(t) {
        Ok(v) => v,
        Err(e) => return c.send_control(text(json!({"type": "error", "code": "invalid", "message": format!("bad JSON: {e}")}))),
    };
    let n = &app.nbtx;
    let state = |n: &NbTx| json!({"state": n.shared.state().as_str()});
    match v["type"].as_str().unwrap_or("") {
        "nbtx.heartbeat" => {
            if !n.heartbeat(c.id) {
                error_to(c, &v, &TxError::new(409, "not_controller", "this connection does not control narrowband transmit"));
            }
        }
        "nbtx.arm" => match n.arm(c.id, v["force"].as_bool().unwrap_or(false)).await {
            Ok(mut a) => {
                a["type"] = "nbtx.armed".into();
                ok_to(c, &v, a);
            }
            Err(e) => error_to(c, &v, &e),
        },
        "nbtx.on_air" => {
            let confirm = v["confirm"].as_str().unwrap_or("").to_string();
            match n.on_air(c.id, confirm).await {
                Ok(()) => ok_to(c, &v, state(n)),
                Err(e) => error_to(c, &v, &e),
            }
        }
        "nbtx.release" => match n.release(c.id).await {
            Ok(()) => ok_to(c, &v, state(n)),
            Err(e) => error_to(c, &v, &e),
        },
        "nbtx.off" => match n.off("off").await {
            Ok(()) => ok_to(c, &v, state(n)),
            Err(e) => error_to(c, &v, &e),
        },
        "nbtx.cw" => match controller_only(n, c).and_then(|_| cw(n, &v)) {
            Ok(r) => ok_to(c, &v, r),
            Err(e) => error_to(c, &v, &e),
        },
        "nbtx.ft8" => match controller_only(n, c).and_then(|_| ft8(n, &v)) {
            Ok(r) => ok_to(c, &v, r),
            Err(e) => error_to(c, &v, &e),
        },
        "ping" => {
            let (bytes, _) = c.queue_info();
            c.send_control(text(json!({"type": "pong", "id": v.get("id").cloned().unwrap_or(Value::Null),
                "time": round(unix_time(), 6), "mono_us": mono_us(), "queue": {"bytes": bytes}})));
        }
        other => error_to(c, &v, &TxError::new(400, "invalid", format!("unknown message type '{other}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_message_round_trip() {
        let m = mic_msg(7, 123, &[1, -2, 3]);
        assert_eq!(parse_mic(&m).unwrap(), (7, vec![1, -2, 3]));
        let mut bad = m.clone();
        bad[1] = 17;
        assert!(parse_mic(&bad).is_err());
        let mut odd = m.clone();
        odd.push(0);
        assert!(parse_mic(&odd).is_err());
        assert!(parse_mic(&m[..10]).is_err());
    }
}
