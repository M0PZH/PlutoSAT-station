//! REST of the background recorder (api.md 6.6).

use crate::api::{require, ApiError, ApiResult};
use crate::app::App;
use crate::auth::Role;
use crate::config::{patched, RecorderCfg};
use crate::hub::Stream;
use axum::extract::ws::Message;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

fn ok(v: Value) -> ApiResult {
    Ok(Json(v).into_response())
}

fn bad(e: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.into())
}

fn not_found(id: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, format!("no over {id}"))
}

fn publish_status(app: &App) {
    let mut m = app.recorder.status_json();
    m["type"] = "recorder.status".into();
    app.hub.publish_control(&[Stream::Recorder], Message::Text(m.to_string().into()));
}

pub async fn get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.recorder.status_json())
}

/// A partial update; `channels`, when given, replaces the list.
pub async fn put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let cur = app.cfg.lock().unwrap().recorder.clone();
    let mut b = body.clone();
    let chans = b.as_object_mut().and_then(|o| o.remove("channels"));
    let mut new: RecorderCfg = patched(&cur, &b).map_err(bad)?;
    if let Some(c) = chans {
        // each channel object over the defaults (a partial one is completed)
        let arr = c.as_array().ok_or_else(|| bad("channels: expected an array"))?;
        new.channels = arr.iter().map(|v| patched(&crate::config::RecChannelCfg::default(), v)).collect::<Result<_, _>>().map_err(bad)?;
    }
    let new = new.normalised();
    new.validate().map_err(bad)?;
    app.cfg.lock().unwrap().recorder = new.clone();
    let a = app.clone();
    tokio::task::spawn_blocking(move || a.recorder.set_config(new)).await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    publish_status(&app);
    ok(app.recorder.status_json())
}

pub async fn overs(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let before = match q.get("before") {
        Some(s) => Some(s.parse::<f64>().map_err(|_| bad(format!("before '{s}': UTC seconds")))?),
        None => None,
    };
    let limit = match q.get("limit") {
        Some(s) => s.parse::<usize>().map_err(|_| bad(format!("limit '{s}'")))?,
        None => 100,
    };
    ok(app.recorder.overs_json(q.get("recorder").map(|s| s.as_str()), before, limit))
}

pub async fn over_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let m = app.recorder.over(&id).ok_or_else(|| not_found(&id))?;
    ok(json!(m))
}

pub async fn over_delete(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    match app.recorder.delete(&id) {
        Ok(true) => ok(json!({"deleted": id})),
        Ok(false) => Err(not_found(&id)),
        Err(e) => Err(ApiError(StatusCode::CONFLICT, e)),
    }
}

pub async fn over_decode(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let m = app.recorder.decode(&id).map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
    ok(json!(m))
}

/// Body (optional): `{"shifts_hz": [0, -90, 90]}`.
pub async fn over_redemod(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<String>, body: Option<Json<Value>>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let shifts: Vec<f64> = match body.as_ref().and_then(|b| b.get("shifts_hz")) {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| bad(format!("shifts_hz: {e}")))?,
        None => vec![0.0, -90.0, 90.0],
    };
    if shifts.is_empty() || shifts.len() > 9 || shifts.iter().any(|s| !(-500.0..=500.0).contains(s)) {
        return Err(bad("shifts_hz: 1 .. 9 values within +-500 Hz"));
    }
    let m = app.recorder.redemod(&id, shifts).map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
    ok(json!(m))
}

/// `audio.wav`, `speech.wav`, `rade.sym`; with HTTP ranges (seeking).
pub async fn over_file(State(app): State<Arc<App>>, headers: HeaderMap, Path((id, name)): Path<(String, String)>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let ct = match name.as_str() {
        "audio.wav" | "speech.wav" => "audio/wav",
        "rade.sym" | "rade.rt.sym" => "application/octet-stream",
        _ => return Err(ApiError(StatusCode::NOT_FOUND, format!("no file {name}"))),
    };
    let p = app.recorder.file(&id, &name).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("over {id}: no {name}")))?;
    let b = tokio::fs::read(&p).await.map_err(|e| ApiError(StatusCode::NOT_FOUND, e.to_string()))?;
    let len = b.len();
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|r| {
        let (a, z) = r.strip_prefix("bytes=")?.split_once('-')?;
        let a: usize = a.parse().ok()?;
        let z: usize = if z.is_empty() { len.saturating_sub(1) } else { z.parse().ok()? };
        (a <= z && a < len).then(|| (a, z.min(len - 1)))
    });
    let disp = format!("inline; filename=\"{id}-{name}\"");
    Ok(match range {
        Some((a, z)) => (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, ct.to_string()),
                (header::ACCEPT_RANGES, "bytes".into()),
                (header::CONTENT_RANGE, format!("bytes {a}-{z}/{len}")),
                (header::CONTENT_DISPOSITION, disp),
            ],
            b[a..=z].to_vec(),
        )
            .into_response(),
        None => ([(header::CONTENT_TYPE, ct.to_string()), (header::ACCEPT_RANGES, "bytes".into()), (header::CONTENT_DISPOSITION, disp)], b).into_response(),
    })
}
