//! The multiplexed WebSocket `/ws` (api.md section 3): one reader (client
//! requests) and one writer (drains the client's queue) per connection.

use crate::api::{role_of, ApiError};
use crate::app::App;
use crate::auth::Role;
use crate::hub::{Client, SpecOpts, Stream, SLOTS};
use crate::proto::{mono_us, recv_us, SpecFormat};
use crate::spectrum::info_json;
use crate::util::{round, unix_time};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub async fn handler(State(app): State<Arc<App>>, headers: HeaderMap, RawQuery(q): RawQuery, ws: WebSocketUpgrade) -> Response {
    let role = role_of(&app, &headers, q.as_deref());
    if role < Role::User {
        return ApiError(StatusCode::UNAUTHORIZED, "not logged in".into()).into_response();
    }
    ws.on_upgrade(move |sock| client(app, sock, role))
}

fn all_streams() -> Vec<String> {
    let mut v = vec![];
    for n in 0..SLOTS {
        for s in [Stream::Status(n), Stream::Constellation(n), Stream::Video(n), Stream::Audio(n)] {
            v.push(s.name());
        }
    }
    v.extend(["spectrum", "radio", "events"].map(String::from));
    v
}

fn text(v: Value) -> Message {
    Message::Text(v.to_string().into())
}

async fn client(app: Arc<App>, sock: WebSocket, role: Role) {
    let c = app.hub.add(role);
    tracing::debug!(client = c.id, "connected");
    c.send_control(text(json!({
        "type": "hello", "protocol": 1, "server": concat!("plutosatd ", env!("CARGO_PKG_VERSION")),
        "role": role.as_str(), "streams": all_streams(),
    })));
    let stall = Duration::from_secs_f64(app.cfg.lock().unwrap().ws.stall_s.max(1.0));
    let (mut tx, mut rx) = sock.split();
    let writer = async {
        while let Some(m) = c.next().await {
            let t = if let Message::Binary(b) = &m { recv_us(b) } else { None };
            match tokio::time::timeout(stall, tx.send(m)).await {
                Ok(Ok(())) => {
                    if let Some(t) = t {
                        app.latency.lock().unwrap().record(mono_us() - t);
                    }
                }
                Ok(Err(_)) => break,
                Err(_) => {
                    tracing::info!(client = c.id, "client stalled: disconnecting");
                    break;
                }
            }
        }
        let _ = tx.send(Message::Close(None)).await;
    };
    let reader = async {
        while let Some(Ok(msg)) = rx.next().await {
            match msg {
                Message::Text(t) => request(&app, &c, t.as_str()),
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
    app.hub.remove(c.id);
    tracing::debug!(client = c.id, "disconnected");
}

fn error(c: &Client, msg: String) {
    c.send_control(text(json!({"type": "error", "message": msg})));
}

/// One client request.
fn request(app: &App, c: &Client, t: &str) {
    let v: Value = match serde_json::from_str(t) {
        Ok(v) => v,
        Err(e) => return error(c, format!("bad JSON: {e}")),
    };
    let streams = |v: &Value| -> Vec<String> {
        v["streams"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    match v["type"].as_str().unwrap_or("") {
        "subscribe" => {
            if let Some(o) = v.get("spectrum") {
                let bins = o["bins"].as_u64().unwrap_or(4096) as usize;
                if ![4096, 2048, 1024, 512].contains(&bins) {
                    return error(c, format!("spectrum bins {bins} (4096, 2048, 1024 or 512)"));
                }
                let fmt = match o["format"].as_str().unwrap_or("f32") {
                    "f32" => SpecFormat::F32,
                    "u8" => SpecFormat::U8,
                    f => return error(c, format!("spectrum format '{f}' (f32 or u8)")),
                };
                c.set_spec_opts(SpecOpts { bins, fmt });
            }
            for name in streams(&v) {
                let Some(s) = Stream::parse(&name) else {
                    error(c, format!("unknown stream '{name}'"));
                    continue;
                };
                c.subscribe(s);
                initial(app, c, s);
            }
            subscribed(c);
        }
        "unsubscribe" => {
            for name in streams(&v) {
                if let Some(s) = Stream::parse(&name) {
                    c.unsubscribe(s);
                }
            }
            subscribed(c);
        }
        "ping" => {
            let (bytes, st) = c.queue_info();
            c.send_control(text(json!({
                "type": "pong", "id": v.get("id").cloned().unwrap_or(Value::Null), "time": round(unix_time(), 6),
                "mono_us": mono_us(),
                "queue": {"bytes": bytes, "video_dropped": st.video_dropped, "audio_dropped": st.audio_dropped, "gaps": st.gaps},
            })));
        }
        other => error(c, format!("unknown message type '{other}'")),
    }
}

fn subscribed(c: &Client) {
    let s: Vec<String> = c.subscriptions().iter().map(|s| s.name()).collect();
    c.send_control(text(json!({"type": "subscribed", "streams": s})));
}

/// What a new subscriber gets at once.
fn initial(app: &App, c: &Client, s: Stream) {
    match s {
        Stream::Status(n) => {
            let st = app.slots[n as usize].shared.status.lock().unwrap().to_string();
            c.send_latest(s, Message::Text(st.into()));
        }
        Stream::Video(n) | Stream::Audio(n) => {
            let m = app.slots[n as usize].shared.media.lock().unwrap().clone();
            if !m.is_empty() {
                c.send_control(Message::Text(m.into()));
            }
        }
        Stream::Spectrum => c.send_control(text(info_json(&app.spectrum.info.lock().unwrap()))),
        Stream::Radio => {
            let mut v = app.radio.state(&app.radio_cfg());
            v["type"] = "radio".into();
            c.send_control(text(v));
        }
        _ => {}
    }
}
