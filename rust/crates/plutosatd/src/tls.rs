//! HTTPS: browsers give WebCodecs and AudioWorklet only to secure contexts,
//! and `http://<board>` is not one. The daemon serves TLS (rustls, ring)
//! with a configured PEM certificate and key, or with a self-signed one it
//! generates once (`http.tls = "auto"`) and keeps next to the config file
//! (regenerated when the host's names / addresses are no longer all in it).
//! Optionally a plain-HTTP port redirects to the HTTPS one.

use crate::config::HttpCfg;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

/// Names the self-signed certificate is made for: localhost, the host
/// name (and `.local`), every interface address.
pub fn host_names() -> Vec<String> {
    let mut v = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string()];
    let mut buf = [0u8; 256];
    // SAFETY: gethostname into a live buffer of its length
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(h) = std::str::from_utf8(&buf[..n]) {
            if !h.is_empty() {
                v.push(h.to_string());
                if !h.contains('.') {
                    v.push(format!("{h}.local"));
                }
            }
        }
    }
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs / freeifaddrs pair; the list is only read in between
    unsafe {
        if libc::getifaddrs(&mut ifa) == 0 {
            let mut p = ifa;
            while !p.is_null() {
                let a = (*p).ifa_addr;
                if !a.is_null() {
                    match (*a).sa_family as i32 {
                        libc::AF_INET => {
                            let s = &*(a as *const libc::sockaddr_in);
                            v.push(std::net::Ipv4Addr::from(u32::from_be(s.sin_addr.s_addr)).to_string());
                        }
                        libc::AF_INET6 => {
                            let s = &*(a as *const libc::sockaddr_in6);
                            let ip = std::net::Ipv6Addr::from(s.sin6_addr.s6_addr);
                            // link-local addresses need a zone in URLs: skip
                            if (ip.segments()[0] & 0xffc0) != 0xfe80 {
                                v.push(ip.to_string());
                            }
                        }
                        _ => {}
                    }
                }
                p = (*p).ifa_next;
            }
            libc::freeifaddrs(ifa);
        }
    }
    v.sort();
    v.dedup();
    v
}

/// The certificate and key files of `auto` next to the config file.
pub fn auto_paths(cfg_path: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let dir = cfg_path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    (dir.join("plutosatd-tls-cert.pem"), dir.join("plutosatd-tls-key.pem"), dir.join("plutosatd-tls-names.txt"))
}

/// Make (or reuse) the self-signed certificate; returns (cert, key) paths.
pub fn ensure_self_signed(cfg_path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let (cert, key, names_f) = auto_paths(cfg_path);
    let names = host_names();
    let have: Vec<String> = std::fs::read_to_string(&names_f).unwrap_or_default().lines().map(String::from).collect();
    if cert.exists() && key.exists() && names.iter().all(|n| have.contains(n)) {
        return Ok((cert, key));
    }
    let ck = rcgen::generate_simple_self_signed(names.clone()).map_err(|e| format!("certificate: {e}"))?;
    let write = |p: &Path, s: &str, mode: u32| -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(p).map_err(|e| format!("{}: {e}", p.display()))?;
        std::io::Write::write_all(&mut f, s.as_bytes()).map_err(|e| format!("{}: {e}", p.display()))
    };
    write(&key, &ck.signing_key.serialize_pem(), 0o600)?;
    write(&cert, &ck.cert.pem(), 0o644)?;
    write(&names_f, &(names.join("\n") + "\n"), 0o644)?;
    tracing::info!("TLS: self-signed certificate for {} written to {}", names.join(", "), cert.display());
    Ok((cert, key))
}

/// The rustls server configuration from PEM files.
pub fn server_config(cert: &Path, key: &Path) -> Result<Arc<ServerConfig>, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("{}: {e}", cert.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    let mut c = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("TLS certificate / key: {e}"))?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

/// The certificate file in use (for GET /cert.pem), None without TLS.
pub fn cert_path(http: &HttpCfg, cfg_path: &Path) -> Option<PathBuf> {
    match (http.tls.as_str(), http.tls_cert.is_empty()) {
        ("off", _) => None,
        (_, false) => Some(PathBuf::from(&http.tls_cert)),
        _ => Some(auto_paths(cfg_path).0),
    }
}

/// The certificate's PEM, without any private key block.
pub fn cert_pem(http: &HttpCfg, cfg_path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(cert_path(http, cfg_path)?).ok()?;
    let mut out = String::new();
    let mut keep = false;
    for l in s.lines() {
        if l.starts_with("-----BEGIN CERTIFICATE") {
            keep = true;
        }
        if keep {
            out += l;
            out += "\n";
        }
        if l.starts_with("-----END CERTIFICATE") {
            keep = false;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The TLS configuration `http` asks for (None: plain HTTP).
pub fn from_config(http: &HttpCfg, cfg_path: &Path) -> Result<Option<Arc<ServerConfig>>, String> {
    let (cert, key) = match (http.tls.as_str(), http.tls_cert.is_empty(), http.tls_key.is_empty()) {
        ("off", ..) => return Ok(None),
        (_, false, false) => (PathBuf::from(&http.tls_cert), PathBuf::from(&http.tls_key)),
        ("auto", true, true) => ensure_self_signed(cfg_path)?,
        ("on", ..) | ("auto", ..) => return Err("http.tls_cert and http.tls_key go together (or neither, with tls = \"auto\")".into()),
        (m, ..) => return Err(format!("http.tls '{m}' (off, on, auto)")),
    };
    server_config(&cert, &key).map(Some)
}

/// A TLS listener for `axum::serve`: TCP accepts with TCP_NODELAY, the
/// handshakes in their own tasks (a slow client never blocks the others).
pub struct TlsListener {
    rx: tokio::sync::mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

impl TlsListener {
    pub fn new(tcp: TcpListener, cfg: Arc<ServerConfig>) -> TlsListener {
        let local = tcp.local_addr().expect("local address");
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let acc = TlsAcceptor::from(cfg);
        tokio::spawn(async move {
            loop {
                let (s, a) = match tcp.accept().await {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::debug!("accept: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = s.set_nodelay(true);
                let (acc, tx) = (acc.clone(), tx.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(Duration::from_secs(10), acc.accept(s)).await {
                        Ok(Ok(t)) => {
                            let _ = tx.send((t, a)).await;
                        }
                        Ok(Err(e)) => tracing::debug!("TLS handshake from {a}: {e}"),
                        Err(_) => tracing::debug!("TLS handshake from {a}: timeout"),
                    }
                });
            }
        });
        TlsListener { rx, local }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(x) => x,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        Ok(self.local)
    }
}

/// Plain HTTP that sends every request to the HTTPS port, except the
/// certificate download (`/cert.pem`, `/cert.crt`: a device installs the
/// certificate before it trusts the HTTPS site).
pub fn redirect_router(https_port: u16, cert: Option<String>) -> axum::Router {
    let (c1, c2) = (cert.clone(), cert);
    axum::Router::new()
        .route("/cert.pem", axum::routing::get(move || async move { crate::api::cert_response(c1, "application/x-pem-file") }))
        .route("/cert.crt", axum::routing::get(move || async move { crate::api::cert_response(c2, "application/x-x509-ca-cert") }))
        .fallback(move |req: Request| async move {
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("localhost").to_string();
        // strip a port (IPv6 literals keep their brackets)
        let name = match host.rfind(':') {
            Some(i) if !host[i..].contains(']') => host[..i].to_string(),
            _ => host,
        };
        let pq = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let port = if https_port == 443 { String::new() } else { format!(":{https_port}") };
        let to = format!("https://{name}{port}{pq}");
        (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, to)]).into_response() as Response
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_signed_once_and_loadable() {
        let d = std::env::temp_dir().join(format!("plutosatd-tls-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let cfg = d.join("plutosatd.toml");
        let (c, k) = ensure_self_signed(&cfg).unwrap();
        let m0 = std::fs::metadata(&c).unwrap().modified().unwrap();
        let (c2, _) = ensure_self_signed(&cfg).unwrap();
        assert_eq!(c, c2);
        assert_eq!(std::fs::metadata(&c).unwrap().modified().unwrap(), m0, "reused, not regenerated");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&k).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(server_config(&c, &k).is_ok());
        let http = HttpCfg { tls: "auto".into(), ..Default::default() };
        assert!(from_config(&http, &cfg).unwrap().is_some());
        let off = HttpCfg::default();
        assert!(from_config(&off, &cfg).unwrap().is_none());
        let half = HttpCfg { tls: "on".into(), tls_cert: c.display().to_string(), ..Default::default() };
        assert!(from_config(&half, &cfg).is_err());
        assert!(host_names().contains(&"localhost".to_string()));
        let pem = cert_pem(&http, &cfg).unwrap();
        assert!(pem.starts_with("-----BEGIN CERTIFICATE") && !pem.contains("PRIVATE"));
        assert!(cert_pem(&off, &cfg).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
