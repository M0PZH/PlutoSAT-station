//! The multiplexed WebSocket `/ws` (api.md section 3): one reader (client
//! requests) and one writer (drains the client's queue) per connection.

use crate::api::{role_of, ApiError};
use crate::app::App;
use crate::auth::Role;
use crate::hub::{Client, SpecOpts, Stream, SLOTS};
use crate::proto::{mono_us, recv_stamp, SpecFormat, KIND_NB_AUDIO};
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
    let token = crate::auth::token_from(&headers, q.as_deref());
    ws.on_upgrade(move |sock| client(app, sock, role, token))
}

fn all_streams() -> Vec<String> {
    let mut v = vec![];
    for n in 0..SLOTS {
        for s in [Stream::Status(n), Stream::Constellation(n), Stream::Video(n), Stream::Audio(n)] {
            v.push(s.name());
        }
    }
    v.extend(["spectrum", "nb.spectrum", "nb.zoom", "radio", "events", "ft8", "beacon", "recorder"].map(String::from));
    for n in 0..crate::hub::TX_SLOTS {
        for s in [Stream::TxStatus(n), Stream::TxVideo(n), Stream::TxAudio(n)] {
            v.push(s.name());
        }
    }
    v
}

fn text(v: Value) -> Message {
    Message::Text(v.to_string().into())
}

async fn client(app: Arc<App>, sock: WebSocket, role: Role, token: Option<String>) {
    let c = app.hub.add(role, token);
    tracing::debug!(client = c.id, "connected");
    c.send_control(text(json!({
        "type": "hello", "protocol": 1, "protocol_minor": crate::proto::PROTOCOL_MINOR,
        "server": concat!("plutosatd ", env!("CARGO_PKG_VERSION")),
        "role": role.as_str(), "client": c.id, "streams": all_streams(),
    })));
    let stall = Duration::from_secs_f64(app.cfg.lock().unwrap().ws.stall_s.max(1.0));
    let (mut tx, mut rx) = sock.split();
    let writer = async {
        while let Some(m) = c.next().await {
            // (the TX preview's stamps are not receive times: not counted)
            let t = if let Message::Binary(b) = &m { recv_stamp(b).filter(|_| b[2] & crate::hub::TX_SOURCE == 0) } else { None };
            match tokio::time::timeout(stall, tx.send(m)).await {
                Ok(Ok(())) => match t {
                    Some((KIND_NB_AUDIO, t)) => app.nb_latency.lock().unwrap().record(mono_us() - t),
                    Some((_, t)) => app.latency.lock().unwrap().record(mono_us() - t),
                    None => {}
                },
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
                Message::Text(t) => request(&app, &c, t.as_str()).await,
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
    app.nb.client_gone(c.id);
    for t in &app.tx {
        t.client_gone(c.id);
    }
    app.hub.remove(c.id);
    tracing::debug!(client = c.id, "disconnected");
}

fn error(c: &Client, msg: String) {
    c.send_control(text(json!({"type": "error", "message": msg})));
}

/// An error reply to a request (`code`, the request type and its `id`).
fn error_to(c: &Client, req: &Value, e: &crate::nb::NbError) {
    c.send_control(text(json!({"type": "error", "message": e.message, "code": e.code,
        "request": req["type"], "id": req.get("id").cloned().unwrap_or(Value::Null)})));
}

/// A reply object with the request's `id`.
fn reply(c: &Client, req: &Value, mut v: Value, ty: &str) {
    v["type"] = ty.into();
    if let Some(id) = req.get("id") {
        v["request_id"] = id.clone();
    }
    c.send_control(text(v));
}

/// The narrowband requests (api.md section 6).
async fn nb_request(app: &App, c: &Client, v: &Value) {
    let mut patch = v.clone();
    if let Some(o) = patch.as_object_mut() {
        o.remove("type");
        o.remove("id");
    }
    match v["type"].as_str().unwrap_or("") {
        "nb.open" => match app.nb.open(c.id, &patch).await {
            Ok(s) => reply(c, v, s, "nb.session"),
            Err(e) => error_to(c, v, &e),
        },
        "nb.set" => {
            let Some(id) = app.nb.session_of(c.id).and_then(|s| s["id"].as_u64()) else {
                return error_to(c, v, &crate::nb::NbError { status: 404, code: "no_session", message: "no narrowband session (nb.open first)".into() });
            };
            match app.nb.update(id as u32, &patch).await {
                Ok(s) => reply(c, v, s, "nb.session"),
                Err(e) => error_to(c, v, &e),
            }
        }
        "nb.close" => {
            if let Some(id) = app.nb.session_of(c.id).and_then(|s| s["id"].as_u64()) {
                // nb.closed comes from the engine
                if let Err(e) = app.nb.close(id as u32).await {
                    error_to(c, v, &e);
                }
            } else {
                reply(c, v, json!({"id": null, "reason": "closed"}), "nb.closed");
            }
        }
        _ => {}
    }
}

/// One client request.
async fn request(app: &App, c: &Client, t: &str) {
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
                // the options apply to the spectrum streams of this request
                // (to "spectrum" when it names none)
                let spec: Vec<Stream> = streams(&v)
                    .iter()
                    .filter_map(|n| Stream::parse(n))
                    .filter(|s| matches!(s, Stream::Spectrum | Stream::NbSpectrum | Stream::NbZoom))
                    .collect();
                for s in if spec.is_empty() { vec![Stream::Spectrum] } else { spec } {
                    c.set_spec_opts(s, SpecOpts { bins, fmt });
                }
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
        "nb.open" | "nb.set" | "nb.close" => nb_request(app, c, &v).await,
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
        Stream::NbSpectrum | Stream::NbZoom => {
            let mut v = app.nb.shared.config_json();
            v["type"] = "nb.config".into();
            c.send_control(text(v));
        }
        Stream::TxStatus(n) => {
            let st = app.tx[n as usize].shared.status.lock().unwrap().to_string();
            c.send_latest(s, Message::Text(st.into()));
        }
        Stream::TxVideo(n) | Stream::TxAudio(n) => {
            let m = app.tx[n as usize].shared.media.lock().unwrap().clone();
            if !m.is_empty() {
                c.send_control(Message::Text(m.into()));
            }
        }
        Stream::Ft8 => {
            let mut v = app.ft8.status_json();
            v["type"] = "ft8.status".into();
            c.send_control(text(v));
        }
        Stream::Beacon => {
            let mut v = app.nb.shared.beacon.status_now();
            v["type"] = "beacon.status".into();
            c.send_latest(s, text(v));
        }
        Stream::Recorder => {
            let mut v = app.recorder.status_json();
            v["type"] = "recorder.status".into();
            c.send_control(text(v));
        }
        Stream::Radio => {
            let mut v = app.radio.state(&app.radio_cfg());
            v["type"] = "radio".into();
            c.send_control(text(v));
        }
        _ => {}
    }
}
