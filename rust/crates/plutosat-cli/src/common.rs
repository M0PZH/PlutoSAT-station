//! Helpers shared by the subcommands.

use std::fmt;
use std::io::Write;
use std::net::{ToSocketAddrs, UdpSocket};
use std::os::fd::RawFd;
use std::time::Instant;

/// An error with the process exit code (2: usage, 1: runtime), like the C tools.
#[derive(Debug)]
pub struct CliError {
    pub code: i32,
    pub msg: String,
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

pub type Res<T> = Result<T, CliError>;

pub fn usage<T>(msg: impl Into<String>) -> Res<T> {
    Err(CliError { code: 2, msg: msg.into() })
}

pub fn fail<T>(msg: impl Into<String>) -> Res<T> {
    Err(CliError { code: 1, msg: msg.into() })
}

impl From<plutosat_hw::Error> for CliError {
    fn from(e: plutosat_hw::Error) -> Self {
        CliError { code: 1, msg: e.to_string() }
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError { code: 1, msg: e.to_string() }
    }
}

/// Warn about a failed AD9363 setting and go on (as the C tools' iio_set).
pub fn warn_on(r: plutosat_hw::Result<()>, what: &str) {
    if let Err(e) = r {
        eprintln!("warning: cannot set {what}: {e}");
    }
}

/// A frequency / rate: a number with an optional k, M or G suffix.
pub fn parse_hz(s: &str) -> Result<f64, String> {
    let t = s.trim();
    let (num, mul) = match t.chars().last() {
        Some('k') | Some('K') => (&t[..t.len() - 1], 1e3),
        Some('M') => (&t[..t.len() - 1], 1e6),
        Some('G') => (&t[..t.len() - 1], 1e9),
        _ => (t, 1.0),
    };
    num.parse::<f64>().map(|v| v * mul).map_err(|_| format!("not a number: '{s}'"))
}

/// An unsigned number, decimal or 0x hex (strtoul base 0).
pub fn parse_u32(s: &str) -> Result<u32, String> {
    let t = s.trim();
    let r = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(h, 16)
    } else {
        t.parse()
    };
    r.map_err(|_| format!("not a number: '{s}'"))
}

/// Seconds since the first call (monotonic).
pub fn now() -> f64 {
    use std::sync::OnceLock;
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub fn sleep_s(s: f64) {
    std::thread::sleep(std::time::Duration::from_secs_f64(s));
}

/// poll() one fd for input; true if readable (or hung up).
pub fn poll_in(fd: RawFd, timeout_ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd
    unsafe { libc::poll(&mut p, 1, timeout_ms) > 0 }
}

/// read(2) into a buffer: Ok(0) at EOF, Err(EINTR) passed up.
pub fn read_fd(fd: RawFd, buf: &mut [u8]) -> std::io::Result<usize> {
    // SAFETY: reading into a live buffer of that length
    let r = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut _, buf.len()) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(r as usize)
    }
}

/// write(2) everything; EINTR retried.
pub fn write_all_fd(fd: RawFd, mut b: &[u8]) -> std::io::Result<()> {
    while !b.is_empty() {
        // SAFETY: writing from a live buffer
        let r = unsafe { libc::write(fd, b.as_ptr() as *const _, b.len()) };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        b = &b[r as usize..];
    }
    Ok(())
}

/// A UDP destination "host:port".
pub fn udp_to(spec: &str) -> Res<(UdpSocket, std::net::SocketAddr)> {
    let Some(colon) = spec.rfind(':') else { return usage(format!("bad UDP destination '{spec}' (host:port)")) };
    if colon == 0 {
        return usage(format!("bad UDP destination '{spec}' (host:port)"));
    }
    let addr = spec
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .ok_or_else(|| CliError { code: 1, msg: format!("cannot resolve {spec}") })?;
    let bind = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let s = UdpSocket::bind(bind)?;
    Ok((s, addr))
}

/// Open an output file ('-' = stdout).
pub fn open_out(path: &str) -> Res<std::fs::File> {
    if path == "-" {
        // SAFETY: dup of stdout gives a new fd we own
        let fd = unsafe { libc::dup(1) };
        if fd < 0 {
            return fail("dup stdout");
        }
        use std::os::fd::FromRawFd;
        // SAFETY: fd is ours
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    } else {
        std::fs::File::create(path).map_err(|e| CliError { code: 1, msg: format!("{path}: {e}") })
    }
}

/// Status line on stderr, rewritten in place ("\r...").
pub fn status(line: &str) {
    let mut e = std::io::stderr().lock();
    let _ = write!(e, "\r{line}");
    let _ = e.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(parse_hz("48k").unwrap(), 48e3);
        assert_eq!(parse_hz("-3.5k").unwrap(), -3500.0);
        assert_eq!(parse_hz("2.4G").unwrap(), 2.4e9);
        assert_eq!(parse_hz("12000000").unwrap(), 12e6);
        assert_eq!(parse_hz("1e6").unwrap(), 1e6);
        assert!(parse_hz("x").is_err());
        assert_eq!(parse_u32("0x10").unwrap(), 16);
        assert_eq!(parse_u32("777").unwrap(), 777);
    }
}
