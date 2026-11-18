//! REST of narrowband transmit (api.md section 8.2).

use crate::api::{require, ApiError, ApiResult};
use crate::app::App;
use crate::auth::Role;
use crate::config::patched;
use axum::extract::ws::Message;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;

fn err(e: crate::tx::slot::TxError) -> ApiError {
    ApiError(StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), e.message)
}

fn ok(v: Value) -> ApiResult {
    Ok(Json(v).into_response())
}

pub async fn get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.nbtx.shared.json())
}

pub async fn config_get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(json!(app.nbtx.shared.config()))
}

pub async fn config_put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let n = &app.nbtx;
    let cur = n.shared.config();
    let new: super::NbTxConfig = patched(&cur, &body).map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
    n.configure(new).await.map_err(err)?;
    app.cfg.lock().unwrap().nbtx.tx = n.shared.config();
    let mut v = n.shared.json();
    let m = json!({"type": "nbtx.config", "config": v["config"], "rf_range_hz": v["rf_range_hz"]});
    app.hub.broadcast(Message::Text(m.to_string().into()));
    if let Some(c) = n.shared.controller().and_then(|c| app.hub.get(c)) {
        c.send_control(Message::Text(m.to_string().into()));
    }
    v.as_object_mut().map(|o| o.remove("status"));
    ok(v)
}

pub async fn status(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.nbtx.shared.status.lock().unwrap().clone())
}

pub async fn off(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    if app.nbtx.shared.available {
        app.nbtx.off("off (REST)").await.map_err(err)?;
    }
    ok(app.nbtx.shared.json())
}
