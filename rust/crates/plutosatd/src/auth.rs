//! Sessions: password login, a random token (cookie or bearer), roles.

use crate::config::AuthCfg;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const COOKIE: &str = "plutosat_session";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    None,
    User,
    Admin,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "user" => Some(Role::User),
            "admin" => Some(Role::Admin),
            "none" => Some(Role::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::None => "none",
            Role::User => "user",
            Role::Admin => "admin",
        }
    }
}

struct Session {
    role: Role,
    last: Instant,
}

pub struct Sessions {
    cfg: AuthCfg,
    map: Mutex<HashMap<String, Session>>,
}

/// Compare without an early exit.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Sessions {
    pub fn new(cfg: AuthCfg) -> Sessions {
        Sessions { cfg, map: Mutex::new(HashMap::new()) }
    }

    pub fn ttl(&self) -> Duration {
        Duration::from_secs_f64(self.cfg.session_ttl_h.max(0.01) * 3600.0)
    }

    pub fn login_required(&self) -> bool {
        !self.cfg.user_password.is_empty()
    }

    pub fn admin_available(&self) -> bool {
        !self.cfg.admin_password.is_empty()
    }

    /// The role a password gives.
    pub fn check_password(&self, pw: &str) -> Option<Role> {
        if !self.cfg.admin_password.is_empty() && ct_eq(pw.as_bytes(), self.cfg.admin_password.as_bytes()) {
            Some(Role::Admin)
        } else if !self.cfg.user_password.is_empty() && ct_eq(pw.as_bytes(), self.cfg.user_password.as_bytes()) {
            Some(Role::User)
        } else {
            None
        }
    }

    /// A new session token for `role`.
    pub fn create(&self, role: Role) -> String {
        let token = crate::util::random_hex(16);
        let mut m = self.map.lock().unwrap();
        let ttl = self.ttl();
        m.retain(|_, s| s.last.elapsed() < ttl);
        m.insert(token.clone(), Session { role, last: Instant::now() });
        token
    }

    pub fn remove(&self, token: &str) {
        self.map.lock().unwrap().remove(token);
    }

    /// The role of a request with this token (or none): a valid session's
    /// role, else `user` when no user password is set.
    pub fn role(&self, token: Option<&str>) -> Role {
        let base = if self.login_required() { Role::None } else { Role::User };
        let Some(t) = token else { return base };
        let ttl = self.ttl();
        let mut m = self.map.lock().unwrap();
        match m.get_mut(t) {
            Some(s) if s.last.elapsed() < ttl => {
                s.last = Instant::now();
                s.role.max(base)
            }
            Some(_) => {
                m.remove(t);
                base
            }
            None => base,
        }
    }

    pub fn rx_control_role(&self) -> Role {
        Role::parse(&self.cfg.rx_control_role).unwrap_or(Role::User).max(Role::User)
    }
}

/// The session token of a request: cookie, `Authorization: Bearer`, or
/// the `token` query parameter.
pub fn token_from(headers: &axum::http::HeaderMap, query: Option<&str>) -> Option<String> {
    if let Some(a) = headers.get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(t) = a.strip_prefix("Bearer ") {
            return Some(t.trim().to_string());
        }
    }
    for c in headers.get_all(axum::http::header::COOKIE) {
        if let Ok(s) = c.to_str() {
            for kv in s.split(';') {
                if let Some(v) = kv.trim().strip_prefix(COOKIE).and_then(|r| r.strip_prefix('=')) {
                    return Some(v.to_string());
                }
            }
        }
    }
    query.and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=").map(|s| s.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        let s = Sessions::new(AuthCfg { user_password: "u".into(), admin_password: "a".into(), ..Default::default() });
        assert_eq!(s.role(None), Role::None);
        assert_eq!(s.check_password("a"), Some(Role::Admin));
        assert_eq!(s.check_password("u"), Some(Role::User));
        assert_eq!(s.check_password("x"), None);
        let t = s.create(Role::Admin);
        assert_eq!(t.len(), 32);
        assert_eq!(s.role(Some(&t)), Role::Admin);
        s.remove(&t);
        assert_eq!(s.role(Some(&t)), Role::None);
        let open = Sessions::new(AuthCfg { admin_password: "a".into(), ..Default::default() });
        assert_eq!(open.role(None), Role::User);
        assert_eq!(open.check_password(""), None);
    }

    #[test]
    fn tokens() {
        let mut h = axum::http::HeaderMap::new();
        h.insert("cookie", "a=b; plutosat_session=abc; c=d".parse().unwrap());
        assert_eq!(token_from(&h, None).as_deref(), Some("abc"));
        h.insert("authorization", "Bearer xyz".parse().unwrap());
        assert_eq!(token_from(&h, None).as_deref(), Some("xyz"));
        assert_eq!(token_from(&axum::http::HeaderMap::new(), Some("x=1&token=q")).as_deref(), Some("q"));
    }
}
