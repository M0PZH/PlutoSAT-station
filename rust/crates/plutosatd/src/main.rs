//! plutosatd: the PlutoSAT station daemon (see station/docs/api.md).
//!
//!   plutosatd [-c CONFIG] [--sim] [--listen ADDR] [--log LEVEL]

use plutosatd::app::{App, Hardware};
use plutosatd::config::Config;
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str = "usage: plutosatd [-c CONFIG] [--sim] [--listen ADDR] [--log error|warn|info|debug|trace]
  -c CONFIG       configuration file (default /etc/plutosat/plutosatd.toml; missing = defaults)
  --sim           simulated hardware (fake DVB-S2 receiver, spectrum, radio)
  --listen ADDR   override http.listen
  --log LEVEL     log level (default info)";

fn main() {
    let mut cfg_path = PathBuf::from("/etc/plutosat/plutosatd.toml");
    let mut sim = false;
    let mut listen = None;
    let mut level = tracing::Level::INFO;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => cfg_path = args.next().map(PathBuf::from).unwrap_or_else(|| die(USAGE)),
            "--sim" => sim = true,
            "--listen" => listen = Some(args.next().unwrap_or_else(|| die(USAGE))),
            "--log" => level = args.next().and_then(|l| l.parse().ok()).unwrap_or_else(|| die(USAGE)),
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            "-V" | "--version" => {
                println!("plutosatd {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => die(USAGE),
        }
    }
    tracing_subscriber::fmt().with_max_level(level).with_target(false).with_ansi(false).init();
    let mut cfg = Config::load(&cfg_path).unwrap_or_else(|e| die(&e));
    if let Some(l) = listen {
        cfg.http.listen = l;
    }
    if sim {
        cfg.hardware.mode = "sim".into();
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    rt.block_on(run(cfg, cfg_path));
}

fn die(msg: &str) -> ! {
    eprintln!("plutosatd: {msg}");
    std::process::exit(2)
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

async fn run(cfg: Config, cfg_path: PathBuf) {
    let hw = match cfg.hardware.mode.as_str() {
        "sim" => Hardware::sim(&cfg).unwrap_or_else(|e| die(&e)),
        "board" => Hardware::board(&cfg),
        m => die(&format!("hardware.mode '{m}' (board or sim)")),
    };
    let listen = cfg.http.listen.clone();
    let tls = plutosatd::tls::from_config(&cfg.http, &cfg_path).unwrap_or_else(|e| die(&format!("TLS: {e}")));
    let redirect = cfg.http.redirect_listen.clone();
    let listener = tokio::net::TcpListener::bind(&listen).await.unwrap_or_else(|e| die(&format!("{listen}: {e}")));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(443);
    tracing::info!(
        "plutosatd {} on {}://{listen} ({} hardware)",
        env!("CARGO_PKG_VERSION"),
        if tls.is_some() { "https" } else { "http" },
        hw.kind
    );
    let cert = plutosatd::tls::cert_pem(&cfg.http, &cfg_path).filter(|_| tls.is_some());
    let app = App::new(cfg, hw);
    *app.cert_pem.lock().unwrap() = cert.clone();
    app.auto_start().await;
    let a2 = app.clone();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let shutdown = async move {
        shutdown_signal().await;
        tracing::info!("shutting down");
        a2.hub.close_all();
        let _ = stop_tx.send(true);
    };
    let router = plutosatd::api::router(app.clone());
    if tls.is_some() && !redirect.is_empty() {
        match tokio::net::TcpListener::bind(&redirect).await {
            Ok(l) => {
                tracing::info!("plain HTTP on {redirect} redirects to HTTPS port {port}");
                let mut rx = stop_rx.clone();
                tokio::spawn(async move {
                    let _ = axum::serve(l, plutosatd::tls::redirect_router(port, cert.clone()))
                        .with_graceful_shutdown(async move {
                            let _ = rx.wait_for(|s| *s).await;
                        })
                        .await;
                });
            }
            Err(e) => tracing::error!("{redirect}: {e} (no HTTP redirect)"),
        }
    }
    use axum::serve::ListenerExt;
    let r = match tls {
        Some(t) => axum::serve(plutosatd::tls::TlsListener::new(listener, t), router).with_graceful_shutdown(shutdown).await,
        None => {
            let listener = listener.tap_io(|tcp| {
                let _ = tcp.set_nodelay(true);
            });
            axum::serve(listener, router).with_graceful_shutdown(shutdown).await
        }
    };
    if let Err(e) = r {
        tracing::error!("server: {e}");
    }
    // the hardware is left idle: cores disabled, DMA stopped, FFT stopped
    let a3 = app.clone();
    let _ = tokio::time::timeout(Duration::from_secs(5), tokio::task::spawn_blocking(move || a3.shutdown())).await;
    tracing::info!("stopped");
}
