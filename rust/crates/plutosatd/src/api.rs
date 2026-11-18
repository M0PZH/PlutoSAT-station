//! HTTP routes: the REST API of api.md section 2, `/ws`, and the static
//! front-end files.

use crate::app::App;
use crate::auth::{token_from, Role, COOKIE};
use crate::config::{patched, sym_rate_min, RadioCfg, RxConfig, SpectrumCfg, UdpCfg, SYM_RATE_MAX};
use crate::hub::{Stream, SLOTS};
use crate::proto::mono_us;
use crate::spectrum::info_json;
use crate::util::{round, unix_us};
use axum::extract::ws::Message;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use plutosat_dsp::modcod::Modcod;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// An error response `{"error": ...}`.
#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn bad(e: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.into())
}

pub type ApiResult = Result<Response, ApiError>;

fn ok(v: Value) -> ApiResult {
    Ok(Json(v).into_response())
}

/// The role of a request.
pub fn role_of(app: &App, headers: &HeaderMap, query: Option<&str>) -> Role {
    app.sessions.role(token_from(headers, query).as_deref())
}

pub(crate) fn require(app: &App, headers: &HeaderMap, need: Role) -> Result<Role, ApiError> {
    let r = role_of(app, headers, None);
    if r >= need {
        Ok(r)
    } else if r == Role::None {
        Err(ApiError(StatusCode::UNAUTHORIZED, "not logged in".into()))
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, format!("needs the {} role", need.as_str())))
    }
}

fn slot_index(n: u8) -> Result<usize, ApiError> {
    if n < SLOTS {
        Ok(n as usize)
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, format!("no slot {n}")))
    }
}

pub fn router(app: Arc<App>) -> Router {
    let web_root = app.cfg.lock().unwrap().http.web_root.clone();
    let r = Router::new()
        .route("/api/info", get(info))
        .route("/api/session", get(session))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/radio", get(radio_get).put(radio_put))
        .route("/api/rx", get(rx_list))
        .route("/api/rx/{n}", get(rx_get))
        .route("/api/rx/{n}/config", get(rx_config_get).put(rx_config_put))
        .route("/api/rx/{n}/start", post(rx_start))
        .route("/api/rx/{n}/stop", post(rx_stop))
        .route("/api/rx/{n}/status", get(rx_status))
        .route("/api/rx/{n}/udp", get(udp_get).put(udp_put))
        .route("/api/spectrum", get(spectrum_get).put(spectrum_put))
        .route("/api/stats", get(stats))
        .route("/api/nb", get(nb_get).put(nb_put))
        .route("/api/nb/sessions", get(nb_sessions).post(nb_open))
        .route("/api/nb/sessions/{id}", get(nb_session_get).put(nb_session_put).delete(nb_session_delete))
        .route("/api/ft8", get(ft8_get).put(ft8_put))
        .route("/api/ft8/decodes", get(ft8_decodes))
        .route("/api/beacon", get(beacon_get).put(beacon_put))
        .route("/api/recorder", get(crate::recorder::rest::get).put(crate::recorder::rest::put))
        .route("/api/recorder/overs", get(crate::recorder::rest::overs))
        .route("/api/recorder/overs/{id}", get(crate::recorder::rest::over_get).delete(crate::recorder::rest::over_delete))
        .route("/api/recorder/overs/{id}/decode", post(crate::recorder::rest::over_decode))
        .route("/api/recorder/overs/{id}/redemod", post(crate::recorder::rest::over_redemod))
        .route("/api/recorder/overs/{id}/files/{name}", get(crate::recorder::rest::over_file))
        .route("/api/tx", get(tx_list))
        .route("/api/tx/plan", get(tx_plan))
        .route("/api/tx/plan/table", get(tx_plan_table))
        .route("/api/tx/{n}", get(tx_get))
        .route("/api/tx/{n}/config", get(tx_config_get).put(tx_config_put))
        .route("/api/tx/{n}/status", get(tx_status))
        .route("/api/tx/{n}/off", post(tx_off))
        .route("/api/nbtx", get(crate::nbtx::rest::get))
        .route("/api/nbtx/config", get(crate::nbtx::rest::config_get).put(crate::nbtx::rest::config_put))
        .route("/api/nbtx/status", get(crate::nbtx::rest::status))
        .route("/api/nbtx/off", post(crate::nbtx::rest::off))
        .route("/cert.pem", get(cert_pem))
        .route("/cert.crt", get(cert_crt))
        .route("/ws", get(crate::ws::handler))
        .route("/ws/tx", get(crate::ws_tx::handler))
        .route("/ws/nbtx", get(crate::nbtx::ws::handler));
    let r = if web_root.is_empty() {
        r.fallback(|| async { ApiError(StatusCode::NOT_FOUND, "not found".into()) })
    } else {
        r.fallback(move |uri: Uri| static_file(web_root.clone(), uri))
    };
    r.with_state(app)
}

async fn info(State(app): State<Arc<App>>) -> ApiResult {
    let cfg = app.cfg.lock().unwrap().clone();
    let fs = cfg.radio.adc_rate_hz;
    let spec = app.spectrum.info.lock().unwrap().clone();
    ok(json!({
        "server": concat!("plutosatd ", env!("CARGO_PKG_VERSION")),
        "protocol": 1,
        "adc_rate_hz": fs,
        "hardware": app.hardware,
        "rx_slots": app.slots.iter().map(|s| json!({"slot": s.shared.slot, "available": s.shared.available})).collect::<Vec<_>>(),
        // what the receiver core decodes (1.14: 8PSK and short frames from RX core 2.1)
        "modcods": Modcod::all().filter(|&m| app.rx_receives(m)).map(|m| m.name()).collect::<Vec<_>>(),
        "short_frames": app.rx_receives(Modcod::DEFAULT.with_short(true).unwrap()),
        "rolloffs": [0.35, 0.25, 0.20],
        "sym_rate": {"min": round(sym_rate_min(fs), 3), "max": SYM_RATE_MAX,
                     "rule": "adc_rate / (2 x sym_rate) within 100 ppm of an integer decimation R x D (1..1024) the DDC supports",
                     "total_max": plutosat_dsp::dvbs2::rx::SYM_RATE_TOTAL_MAX},
        "rx_core": app.rx_version.map(|v| json!({
            "version": format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF),
            "version_reg": format!("0x{v:08x}"),
            "slots": plutosat_dsp::dvbs2::rx::core_slots(v),
        })),
        "spectrum": {"source": spec.kind, "bins": spec.bins, "fps_max": 60},
        "tx_slots": app.tx.iter().map(|t| json!({"slot": t.shared.slot, "available": t.shared.available})).collect::<Vec<_>>(),
        // 1.14: the transmitter core (null: not read)
        "tx_core": app.tx_version.map(|v| json!({
            "version": format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF),
            "version_reg": format!("0x{v:08x}"),
            "modcods": Modcod::all().filter(|&m| plutosat_dsp::dvbs2::tx::core_transmits(v, m)).map(|m| m.name()).collect::<Vec<_>>(),
            "short_frames": plutosat_dsp::dvbs2::tx::core_transmits(v, Modcod::DEFAULT.with_short(true).unwrap()),
        })),
        "tx_sym_rates": crate::config::TX_SYM_RATES,
        "nbtx": {"available": app.nbtx.shared.available},
        "clock": {"mono_us": mono_us(), "wall_us": unix_us()},
    }))
}

async fn session(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    let r = role_of(&app, &headers, None);
    ok(json!({"role": r.as_str(), "login_required": app.sessions.login_required(), "admin_available": app.sessions.admin_available()}))
}

fn cookie(token: &str, max_age: u64) -> HeaderValue {
    HeaderValue::from_str(&format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}")).unwrap()
}

async fn login(State(app): State<Arc<App>>, Json(body): Json<Value>) -> ApiResult {
    let pw = body["password"].as_str().unwrap_or("");
    match app.sessions.check_password(pw) {
        Some(role) => {
            let token = app.sessions.create(role);
            let ttl = app.sessions.ttl().as_secs();
            let mut r = Json(json!({"role": role.as_str(), "token": token, "expires_in": ttl})).into_response();
            r.headers_mut().insert(header::SET_COOKIE, cookie(&token, ttl));
            Ok(r)
        }
        None => {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            Err(ApiError(StatusCode::UNAUTHORIZED, "wrong password".into()))
        }
    }
}

async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    if let Some(t) = token_from(&headers, None) {
        app.sessions.remove(&t);
    }
    let mut r = Json(json!({})).into_response();
    r.headers_mut().insert(header::SET_COOKIE, cookie("", 0));
    Ok(r)
}

fn radio_json(app: &App) -> Value {
    let cfg = app.radio_cfg();
    let mut v = app.radio.state(&cfg);
    v["beacon"] = app.nb.shared.beacon.summary();
    v
}

async fn radio_get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(radio_json(&app))
}

async fn radio_put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let old = app.radio_cfg();
    let mut patch = body.clone();
    if let Some(o) = patch.as_object_mut() {
        for ro in ["adc_rate_hz", "rssi_db", "rssi1_db", "tx2_atten_db", "loopback", "managed", "beacon"] {
            o.remove(ro);
        }
    }
    let new: RadioCfg = patched(&old, &patch).map_err(bad)?;
    new.validate().map_err(bad)?;
    let radio = app.radio.clone();
    let (n2, o2) = (new.clone(), old.clone());
    tokio::task::spawn_blocking(move || radio.apply(&n2, Some(&o2)))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, e))?;
    let spec = {
        let mut c = app.cfg.lock().unwrap();
        c.radio = new.clone();
        c.spectrum.clone()
    };
    if new.rx_lo_hz != old.rx_lo_hz {
        app.spectrum.configure(&spec, new.adc_rate_hz, new.rx_lo_hz);
        if let Some(f) = &app.fake_nbiq {
            f.set_lo(new.rx_lo_hz);
        }
    }
    app.nb.radio_changed(&new);
    if new.lnb_lo_hz != old.lnb_lo_hz {
        // the presets' IF moves with the LNB LO
        app.nb.beacon_changed();
    }
    let mut v = radio_json(&app);
    let msg = {
        let mut m = v.clone();
        m["type"] = "radio".into();
        m.to_string()
    };
    app.hub.publish_control(&[Stream::Radio], Message::Text(msg.into()));
    v["type"] = Value::Null;
    v.as_object_mut().unwrap().remove("type");
    ok(v)
}

fn slot_json(app: &App, n: usize) -> Value {
    let s = &app.slots[n].shared;
    json!({
        "slot": s.slot,
        "available": s.available,
        "running": s.running.load(Ordering::SeqCst),
        "config": *s.cfg.lock().unwrap(),
        "status": s.status.lock().unwrap().clone(),
    })
}

async fn rx_list(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(Value::Array((0..app.slots.len()).map(|n| slot_json(&app, n)).collect()))
}

async fn rx_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(slot_json(&app, slot_index(n)?))
}

async fn rx_config_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let n = slot_index(n)?;
    ok(json!(*app.slots[n].shared.cfg.lock().unwrap()))
}

fn conflict(e: String) -> ApiError {
    if e.contains("not available") || e.contains("in use") || e.contains("symbol rates together") {
        ApiError(StatusCode::CONFLICT, e)
    } else {
        ApiError(StatusCode::SERVICE_UNAVAILABLE, e)
    }
}

async fn rx_config_put(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, app.sessions.rx_control_role())?;
    let n = slot_index(n)?;
    let slot = &app.slots[n];
    let cur = slot.shared.cfg.lock().unwrap().clone();
    let new: RxConfig = patched(&cur, &body).map_err(bad)?;
    new.validate(slot.shared.adc_rate).map_err(bad)?;
    app.check_rx_code(&new).map_err(bad)?;
    // the two slots share the receiver's front end (RX core 2.0)
    app.check_sym_rate_total(n, &new).map_err(bad)?;
    slot.configure(new.clone()).await.map_err(conflict)?;
    if !slot.shared.running.load(Ordering::SeqCst) {
        crate::rx::slot::publish_config(&slot.shared, &app.hub);
    }
    ok(slot_json(&app, n))
}

async fn rx_start(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, app.sessions.rx_control_role())?;
    let n = slot_index(n)?;
    app.slots[n].start().await.map_err(conflict)?;
    ok(slot_json(&app, n))
}

async fn rx_stop(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, app.sessions.rx_control_role())?;
    let n = slot_index(n)?;
    app.slots[n].stop().await.map_err(conflict)?;
    ok(slot_json(&app, n))
}

async fn rx_status(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let n = slot_index(n)?;
    ok(app.slots[n].shared.status.lock().unwrap().clone())
}

async fn udp_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let n = slot_index(n)?;
    ok(json!(*app.slots[n].shared.udp.lock().unwrap()))
}

async fn udp_put(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let n = slot_index(n)?;
    let cur = app.slots[n].shared.udp.lock().unwrap().clone();
    let new: UdpCfg = patched(&cur, &body).map_err(bad)?;
    app.slots[n].set_udp(new.clone()).map_err(bad)?;
    ok(json!(new))
}

async fn spectrum_get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let mut v = info_json(&app.spectrum.info.lock().unwrap());
    v.as_object_mut().unwrap().remove("type");
    ok(v)
}

async fn spectrum_put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let cur = app.cfg.lock().unwrap().spectrum.clone();
    let mut patch = body.clone();
    if let Some(o) = patch.as_object_mut() {
        o.retain(|k, _| k == "source" || k == "fps" || k == "fft_len" || k == "display");
    }
    let new: SpectrumCfg = patched(&cur, &patch).map_err(bad)?;
    new.validate().map_err(bad)?;
    let radio = {
        let mut c = app.cfg.lock().unwrap();
        c.spectrum = new.clone();
        c.radio.clone()
    };
    app.spectrum.configure(&new, radio.adc_rate_hz, radio.rx_lo_hz);
    // the thread applies it; report what was asked for (the length: what
    // the FFT computes of it)
    let (mut v, n) = {
        let i = app.spectrum.info.lock().unwrap();
        (info_json(&i), crate::spectrum::fit_len(new.fft_len, i.fft_lens))
    };
    v["fps"] = json!(new.fps);
    v["fft_len"] = json!(n);
    v["fft_len_config"] = json!(new.fft_len);
    v["bins"] = json!(n);
    v["bin_hz"] = json!(radio.adc_rate_hz / n as f64);
    v.as_object_mut().unwrap().remove("type");
    ok(v)
}

async fn stats(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let slots: Vec<Value> = app.slots.iter().map(|s| s.shared.media_stats.lock().unwrap().clone()).collect();
    ok(json!({
        "clients": app.hub.clients(),
        "media_latency": app.latency.lock().unwrap().json(),
        "nb_audio_latency": app.nb_latency.lock().unwrap().json(),
        "hardware": app.hardware,
        "per_client": app.hub.client_stats(),
        "slots": slots,
        "nb": app.nb.shared.stats.lock().unwrap().clone(),
        "spectrum": {"fft_load": app.spectrum.info.lock().unwrap().fft_load, "sources": app.spectrum.info.lock().unwrap().sources.clone()},
        "tx": app.tx.iter().map(|t| {
            let st = t.shared.status.lock().unwrap();
            json!({"slot": t.shared.slot, "state": st["state"], "uplink": st["uplink"], "mux": st["mux"], "latency": st["latency"], "cpu_pct": st["cpu_pct"]})
        }).collect::<Vec<_>>(),
    }))
}

// ------------------------------------------------------------------ narrowband

fn nb_err(e: crate::nb::NbError) -> Response {
    let st = StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (st, Json(json!({"error": e.message, "code": e.code}))).into_response()
}

fn nb_result(r: Result<Value, crate::nb::NbError>) -> ApiResult {
    Ok(match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => nb_err(e),
    })
}

/// May this request act for WebSocket client `client`? (its own login, or admin)
fn may_act_for(app: &App, headers: &HeaderMap, role: Role, client: u64) -> Result<(), ApiError> {
    let c = app.hub.get(client).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no WebSocket client {client}")))?;
    if role >= Role::Admin || c.token.is_none() || c.token == token_from(headers, None) {
        Ok(())
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, "not your WebSocket connection".into()))
    }
}

fn nb_json(app: &App) -> Value {
    let sh = &app.nb.shared;
    let mut v = sh.config_json();
    v["channel_table"] = sh.channels_json();
    v["sessions"] = Value::Array(sh.sessions.lock().unwrap().clone());
    v["stats"] = sh.stats.lock().unwrap().clone();
    v
}

async fn nb_get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(nb_json(&app))
}

async fn nb_put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let cur = app.cfg.lock().unwrap().nb.clone();
    let mut patch = body.clone();
    if let Some(o) = patch.as_object_mut() {
        o.retain(|k, _| ["source", "centre_hz", "fps", "fft_len", "zoom_fps", "smeter_cal_db"].contains(&k.as_str()));
    }
    let new: crate::config::NbCfg = patched(&cur, &patch).map_err(bad)?;
    new.validate().map_err(bad)?;
    new.check_centre(&app.radio_cfg()).map_err(bad)?;
    app.cfg.lock().unwrap().nb = new.clone();
    *app.nb.shared.cfg.lock().unwrap() = new;
    app.nb.overview_changed();
    let mut m = app.nb.shared.config_json();
    m["type"] = "nb.config".into();
    app.hub.broadcast(Message::Text(m.to_string().into()));
    ok(nb_json(&app))
}

async fn nb_sessions(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(Value::Array(app.nb.shared.sessions.lock().unwrap().clone()))
}

fn session_owner(app: &App, id: u32) -> Result<u64, ApiError> {
    app.nb
        .shared
        .session(id)
        .and_then(|s| s["client"].as_u64())
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no session {id}")))
}

async fn nb_open(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    let role = require(&app, &headers, Role::User)?;
    let client = body["client"].as_u64().ok_or_else(|| bad("client: the WebSocket client id (from hello) is needed"))?;
    may_act_for(&app, &headers, role, client)?;
    let mut patch = body.clone();
    patch.as_object_mut().map(|o| o.remove("client"));
    let r = app.nb.open(client, &patch).await;
    if let Ok(v) = &r {
        notify_session(&app, client, v);
        let mut resp = Json(v.clone()).into_response();
        *resp.status_mut() = StatusCode::CREATED;
        return Ok(resp);
    }
    nb_result(r)
}

/// The owner's WebSocket learns about a change made over REST.
fn notify_session(app: &App, client: u64, v: &Value) {
    if let Some(c) = app.hub.get(client) {
        let mut m = v.clone();
        m["type"] = "nb.session".into();
        c.send_control(Message::Text(m.to_string().into()));
    }
}

async fn nb_session_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<u32>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    app.nb.shared.session(id).map(|v| Json(v).into_response()).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no session {id}")))
}

async fn nb_session_put(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<u32>, Json(body): Json<Value>) -> ApiResult {
    let role = require(&app, &headers, Role::User)?;
    let client = session_owner(&app, id)?;
    may_act_for(&app, &headers, role, client)?;
    let r = app.nb.update(id, &body).await;
    if let Ok(v) = &r {
        notify_session(&app, client, v);
    }
    nb_result(r)
}

async fn nb_session_delete(State(app): State<Arc<App>>, headers: HeaderMap, Path(id): Path<u32>) -> ApiResult {
    let role = require(&app, &headers, Role::User)?;
    let client = session_owner(&app, id)?;
    may_act_for(&app, &headers, role, client)?;
    match app.nb.close(id).await {
        Ok(()) => ok(json!({})),
        Err(e) => Ok(nb_err(e)),
    }
}

/// A file of the front-end build (`http.web_root`); `/` and unknown
/// paths without an extension give index.html (single-page app).
async fn static_file(root: String, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.split('/').any(|c| c == ".." || c.starts_with('.')) {
        return ApiError(StatusCode::NOT_FOUND, "not found".into()).into_response();
    }
    let mut p = std::path::Path::new(&root).join(path);
    if path.is_empty() || p.is_dir() || (p.extension().is_none() && !p.exists()) {
        p = std::path::Path::new(&root).join("index.html");
    }
    let ct = match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "woff2" => "font/woff2",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    };
    match tokio::fs::read(&p).await {
        Ok(b) => ([(header::CONTENT_TYPE, ct)], b).into_response(),
        Err(_) => ApiError(StatusCode::NOT_FOUND, "not found".into()).into_response(),
    }
}


// ------------------------------------------------------------------ transmit

fn tx_index(app: &App, n: u8) -> Result<usize, ApiError> {
    if (n as usize) < app.tx.len() {
        Ok(n as usize)
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, format!("no TX slot {n}")))
    }
}

fn tx_err(e: crate::tx::slot::TxError) -> ApiError {
    ApiError(StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), e.message)
}

// ------------------------------------------------------------------ beacon lock

async fn beacon_get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.nb.shared.beacon.status_now())
}

async fn beacon_put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let cur = app.cfg.lock().unwrap().beacon.clone();
    let new: crate::beacon::BeaconCfg = patched(&cur, &body).map_err(bad)?;
    new.validate().map_err(bad)?;
    let b = &app.nb.shared.beacon;
    if new.enabled && !b.available.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(ApiError(StatusCode::CONFLICT, "the beacon lock needs narrowband receive (no nbiq core, or [nb] disabled)".into()));
    }
    app.cfg.lock().unwrap().beacon = new.clone();
    *b.cfg.lock().unwrap() = new;
    if !b.available.load(std::sync::atomic::Ordering::SeqCst) {
        *b.status.lock().unwrap() = b.idle_status(Some("narrowband receive is not available"));
    }
    app.nb.beacon_changed();
    // the narrowband thread publishes the new status; answer with the configuration taken
    let mut v = b.status_now();
    v["config"] = serde_json::to_value(&*b.cfg.lock().unwrap()).unwrap_or(Value::Null);
    v["enabled"] = v["config"]["enabled"].clone();
    ok(v)
}

// ------------------------------------------------------------------ FT8 / FT4 decoder

async fn ft8_get(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.ft8.status_json())
}

async fn ft8_put(State(app): State<Arc<App>>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let cur = app.cfg.lock().unwrap().ft8.clone();
    let new: crate::config::Ft8Cfg = patched(&cur, &body).map_err(bad)?;
    let new = new.normalised();
    new.validate().map_err(bad)?;
    app.cfg.lock().unwrap().ft8 = new.clone();
    app.ft8.set_config(new);
    let mut m = app.ft8.status_json();
    m["type"] = "ft8.status".into();
    app.hub.publish_control(&[Stream::Ft8], Message::Text(m.to_string().into()));
    ok(app.ft8.status_json())
}

async fn ft8_decodes(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let since = match q.get("since") {
        Some(s) => Some(s.parse::<f64>().map_err(|_| bad(format!("since '{s}': UTC seconds")))?),
        None => None,
    };
    let limit = match q.get("limit") {
        Some(s) => s.parse::<usize>().map_err(|_| bad(format!("limit '{s}'")))?,
        None => 500,
    };
    ok(app.ft8.decodes_json(since, limit))
}

async fn tx_list(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(Value::Array(app.tx.iter().map(|t| t.shared.json()).collect()))
}

async fn tx_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.tx[tx_index(&app, n)?].shared.json())
}

async fn tx_config_get(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(json!(app.tx[tx_index(&app, n)?].shared.config()))
}

async fn tx_config_put(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>, Json(body): Json<Value>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let t = &app.tx[tx_index(&app, n)?];
    let cur = t.shared.config();
    let new: crate::config::TxConfig = patched(&cur, &body).map_err(bad)?;
    let band = t.shared.cfg.lock().unwrap().band();
    new.validate(t.shared.fs, band).map_err(bad)?;
    app.check_tx_code(&new).map_err(bad)?;
    t.configure(new).await.map_err(tx_err)?;
    let mut v = t.shared.json();
    let m = json!({"type": "tx.config", "slot": t.shared.slot, "config": v["config"], "plan": v["plan"]});
    app.hub.broadcast(Message::Text(m.to_string().into()));
    v.as_object_mut().map(|o| o.remove("status"));
    ok(v)
}

async fn tx_status(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    ok(app.tx[tx_index(&app, n)?].shared.status.lock().unwrap().clone())
}

async fn tx_off(State(app): State<Arc<App>>, headers: HeaderMap, Path(n): Path<u8>) -> ApiResult {
    require(&app, &headers, Role::Admin)?;
    let t = &app.tx[tx_index(&app, n)?];
    if t.shared.available {
        t.off("off (REST)").await.map_err(tx_err)?;
    }
    ok(t.shared.json())
}

/// A TX configuration from the query (`sym_rate`, `modcod`, `pilots`,
/// `short`, `audio_bps`, `audio_codec`, `rolloff` over the current one).
fn plan_cfg(app: &App, q: &std::collections::HashMap<String, String>) -> Result<crate::config::TxConfig, ApiError> {
    let mut c = app.tx.first().map(|t| t.shared.config()).unwrap_or_default();
    let num = |k: &str| q.get(k).map(|v| v.parse::<f64>().map_err(|_| bad(format!("{k}: not a number"))));
    if let Some(v) = num("sym_rate") {
        c.sym_rate = v?;
    }
    if let Some(v) = num("audio_bps") {
        c.audio_bps = v?;
    }
    if let Some(v) = num("rolloff") {
        c.rolloff = v?;
    }
    if let Some(m) = q.get("modcod") {
        // ("8psk2/3 short" sets the frame size too)
        let m = m.parse::<Modcod>().map_err(|e| bad(e.to_string()))?;
        c.short |= m.short();
        c.modcod = crate::config::ModcodSel::Fixed(m.with_short(false).unwrap_or(m));
    }
    if let Some(p) = q.get("pilots") {
        c.pilots = matches!(p.as_str(), "1" | "true" | "on");
    }
    if let Some(p) = q.get("short") {
        c.short = matches!(p.as_str(), "1" | "true" | "on");
    }
    c.modcod.check_short(c.short).map_err(bad)?;
    if let Some(a) = q.get("audio_codec") {
        c.audio_codec = a.clone();
    }
    if !["opus", "aac"].contains(&c.audio_codec.as_str()) {
        return Err(bad(format!("audio_codec '{}' (opus, aac)", c.audio_codec)));
    }
    Ok(c)
}

async fn tx_plan(State(app): State<Arc<App>>, headers: HeaderMap, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let c = plan_cfg(&app, &q)?;
    let fs = app.radio_cfg().adc_rate_hz;
    let p = crate::tx::plan::Plan::new(&c, fs).map_err(bad)?;
    let mut v = p.json();
    v["sym_rate_config"] = json!(c.sym_rate);
    ok(v)
}

async fn tx_plan_table(State(app): State<Arc<App>>, headers: HeaderMap, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>) -> ApiResult {
    require(&app, &headers, Role::User)?;
    let c = plan_cfg(&app, &q)?;
    ok(crate::tx::plan::table_json(&c, app.radio_cfg().adc_rate_hz))
}

// ------------------------------------------------------------------ certificate

/// The HTTPS certificate (public, no login): iOS installs it from here.
async fn cert_pem(State(app): State<Arc<App>>) -> Response {
    cert_response(app.cert_pem.lock().unwrap().clone(), "application/x-pem-file")
}

async fn cert_crt(State(app): State<Arc<App>>) -> Response {
    cert_response(app.cert_pem.lock().unwrap().clone(), "application/x-x509-ca-cert")
}

pub fn cert_response(pem: Option<String>, ct: &'static str) -> Response {
    match pem {
        Some(p) => ([(header::CONTENT_TYPE, ct), (header::CONTENT_DISPOSITION, "attachment; filename=\"plutosat.crt\"")], p).into_response(),
        None => ApiError(StatusCode::NOT_FOUND, "no certificate (http.tls = \"off\")".into()).into_response(),
    }
}
