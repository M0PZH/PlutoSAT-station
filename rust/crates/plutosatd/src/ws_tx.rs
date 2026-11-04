//! The uplink WebSocket `/ws/tx` (api.md section 7.3): admin only. The
//! connection that arms the TX slot controls it: it sends the media
//! (binary kinds 16 / 17), the heartbeat and the on-air requests, and gets
//! `tx.status` at 5 Hz, `tx.rate`, `tx.keyframe` and `tx.state`. When it
//! closes, TX stops.

use crate::api::{role_of, ApiError};
use crate::app::App;
use crate::auth::Role;
use crate::hub::Client;
use crate::proto::mono_us;
use crate::tx::slot::{TxError, TxSlot};
use crate::tx::uplink::{parse_up, StreamDecl};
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
    if role == Role::None {
        return ApiError(StatusCode::UNAUTHORIZED, "not logged in".into()).into_response();
    }
    if role < Role::Admin {
        return ApiError(StatusCode::FORBIDDEN, "the uplink needs the admin role".into()).into_response();
    }
    let token = crate::auth::token_from(&headers, q.as_deref());
    ws.max_message_size(16 << 20).on_upgrade(move |sock| client(app, sock, role, token))
}

fn text(v: Value) -> Message {
    Message::Text(v.to_string().into())
}

fn slot(app: &App) -> &TxSlot {
    &app.tx[0]
}

async fn client(app: Arc<App>, sock: WebSocket, role: Role, token: Option<String>) {
    let c = app.hub.add_kind(role, token, true);
    tracing::debug!(client = c.id, "uplink connected");
    let s = slot(&app);
    c.send_control(text(json!({
        "type": "tx.hello", "protocol": 1, "protocol_minor": crate::proto::PROTOCOL_MINOR,
        "server": concat!("plutosatd ", env!("CARGO_PKG_VERSION")), "role": role.as_str(), "client": c.id,
        "slot": s.shared.json(),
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
                    let s = slot(&app);
                    if s.shared.controller() != Some(c.id) {
                        if !warned {
                            warned = true;
                            c.send_control(text(json!({"type": "error", "code": "not_controller",
                                "message": "media from a connection that does not control the TX slot (tx.arm first) is discarded"})));
                        }
                        continue;
                    }
                    match parse_up(&b) {
                        Ok(m) => s.shared.uplink.lock().unwrap().push(&m, mono_us()),
                        Err(e) => {
                            s.shared.uplink.lock().unwrap().stats.bad += 1;
                            if !warned {
                                warned = true;
                                c.send_control(text(json!({"type": "error", "code": "invalid", "message": e})));
                            }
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
    slot(&app).client_gone(c.id);
    app.hub.remove(c.id);
    tracing::debug!(client = c.id, "uplink disconnected");
}

fn error_to(c: &Client, req: &Value, e: &TxError) {
    c.send_control(text(json!({"type": "error", "message": e.message, "code": e.code,
        "request": req["type"], "id": req.get("id").cloned().unwrap_or(Value::Null)})));
}

fn ok_to(c: &Client, req: &Value, mut v: Value) {
    v["request"] = req["type"].clone();
    if let Some(id) = req.get("id") {
        v["request_id"] = id.clone();
    }
    c.send_control(text(v));
}

async fn request(app: &App, c: &Client, t: &str) {
    let v: Value = match serde_json::from_str(t) {
        Ok(v) => v,
        Err(e) => return c.send_control(text(json!({"type": "error", "code": "invalid", "message": format!("bad JSON: {e}")}))),
    };
    let s = slot(app);
    let state = |s: &TxSlot| json!({"type": "tx.ok", "state": s.shared.state().as_str()});
    match v["type"].as_str().unwrap_or("") {
        "tx.heartbeat" => {
            if !s.heartbeat(c.id) {
                error_to(c, &v, &TxError::new(409, "not_controller", "this connection does not control the TX slot"));
            }
        }
        "tx.stream" => {
            let ctl = s.shared.controller();
            if ctl.is_some_and(|x| x != c.id) {
                return error_to(c, &v, &TxError::new(409, "not_controller", "another connection controls the TX slot"));
            }
            match StreamDecl::from_json(&v) {
                Ok(d) => {
                    s.shared.uplink.lock().unwrap().declare(d);
                    ok_to(c, &v, state(s));
                }
                Err(e) => error_to(c, &v, &TxError::new(400, "invalid", e)),
            }
        }
        "tx.arm" => match s.arm(c.id, v["force"].as_bool().unwrap_or(false)).await {
            Ok(mut a) => {
                a["type"] = "tx.armed".into();
                ok_to(c, &v, a);
            }
            Err(e) => error_to(c, &v, &e),
        },
        "tx.on_air" => {
            let confirm = v["confirm"].as_str().unwrap_or("").to_string();
            match s.on_air(c.id, confirm).await {
                Ok(()) => ok_to(c, &v, state(s)),
                Err(e) => error_to(c, &v, &e),
            }
        }
        "tx.release" => match s.release(c.id).await {
            Ok(()) => ok_to(c, &v, state(s)),
            Err(e) => error_to(c, &v, &e),
        },
        "tx.off" => match s.off("off").await {
            Ok(()) => ok_to(c, &v, state(s)),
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
