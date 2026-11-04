//! A process-wide stop flag set by SIGINT / SIGTERM (and optionally
//! SIGPIPE). The handlers are installed without SA_RESTART, so a blocking
//! read or poll returns EINTR and the loop can look at [`stopped`].

use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install(sig: libc::c_int) {
    // SAFETY: sigaction with a handler that only stores an atomic
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(sig, &sa, std::ptr::null_mut());
    }
}

/// Install the handlers for SIGINT and SIGTERM.
pub fn install_handlers() {
    install(libc::SIGINT);
    install(libc::SIGTERM);
}

/// Also stop on SIGPIPE (output pipe closed) instead of dying.
pub fn stop_on_sigpipe() {
    install(libc::SIGPIPE);
}

/// Ignore SIGPIPE (writes return EPIPE).
pub fn ignore_sigpipe() {
    // SAFETY: setting a disposition
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
}

/// Stop on SIGALRM, and arm an alarm in `secs` seconds (0 cancels).
pub fn alarm(secs: u32) {
    install(libc::SIGALRM);
    // SAFETY: plain syscall
    unsafe { libc::alarm(secs) };
}

pub fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Request a stop from inside the program.
pub fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
}
