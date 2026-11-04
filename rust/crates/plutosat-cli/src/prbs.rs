//! `plutosat prbs`: test transport stream for loopback tests (port of
//! awgn/sw/ts_prbs.c).
//!
//!   prbs gen [-n PACKETS]          write packets to stdout (forever by default)
//!   prbs check [-t SEC] [-w SEC]   read packets from stdin; after the warm-up
//!                                  (-w, from the first good packet) count for
//!                                  -t seconds (default: until EOF), then print
//!                                  "ok N bad N lost N per X"

use crate::common::*;
use plutosat_dsp::ts_prbs::{Checker, Generator};
use plutosat_dsp::TS_LEN;
use plutosat_hw::stop;

#[derive(clap::Subcommand, Clone, Debug)]
pub enum PrbsCmd {
    /// write test packets to stdout
    Gen {
        /// number of packets (default: forever)
        #[arg(short = 'n')]
        packets: Option<u32>,
    },
    /// check test packets from stdin
    Check {
        /// counting time, seconds (default: until EOF)
        #[arg(short = 't', default_value = "0")]
        secs: f64,
        /// warm-up from the first good packet, seconds
        #[arg(short = 'w', default_value = "2")]
        warm: f64,
    },
}

pub fn gen(n: Option<u32>) -> Res<()> {
    stop::ignore_sigpipe();
    let mut g = Generator::new(n);
    let mut buf = vec![0u8; TS_LEN * 64];
    loop {
        let k = g.fill(&mut buf);
        if k == 0 {
            return Ok(());
        }
        if let Err(e) = write_all_fd(1, &buf[..k]) {
            if e.raw_os_error() == Some(libc::EPIPE) {
                return Ok(());
            }
            return fail(format!("write: {e}"));
        }
    }
}

/// A checker with the time limits of `ts-prbs check`: the result comes
/// after `secs` of counting, or `warm + secs + 10` s after the start when
/// nothing arrives (`secs` 0: until the input ends).
pub struct TimedCheck {
    pub c: Checker,
    secs: f64,
    deadline: Option<f64>,
    armed: bool,
    pub done: bool,
}

impl TimedCheck {
    pub fn new(secs: f64, warm: f64) -> TimedCheck {
        let deadline = (secs > 0.0).then(|| now() + (warm + secs + 10.0).trunc());
        TimedCheck { c: Checker::new(warm), secs, deadline, armed: false, done: false }
    }

    /// Feed bytes; packet by packet so the counting time is checked after
    /// each one, as the C tool does.
    pub fn push(&mut self, data: &[u8]) {
        for p in data.chunks(TS_LEN) {
            if self.done {
                return;
            }
            let t = now();
            self.c.push(p, t);
            if self.c.counting() && !self.armed {
                self.armed = true;
                if self.secs > 0.0 {
                    self.deadline = Some(t + (self.secs + 0.999).trunc());
                }
            }
            if self.c.counting() && self.secs > 0.0 && t - self.c.counting_since() >= self.secs {
                self.done = true;
            }
        }
    }

    /// Check the alarm; true when finished.
    pub fn expired(&mut self) -> bool {
        if let Some(d) = self.deadline {
            if now() >= d {
                self.done = true;
            }
        }
        self.done
    }

    /// Seconds until the alarm (for poll), or None.
    pub fn remaining(&self) -> Option<f64> {
        self.deadline.map(|d| (d - now()).max(0.0))
    }

    pub fn report(&self) -> String {
        self.c.stats.report()
    }
}

pub fn check(secs: f64, warm: f64) -> Res<bool> {
    stop::install_handlers();
    let mut tc = TimedCheck::new(secs, warm);
    let mut buf = vec![0u8; TS_LEN * 32];
    while !stop::stopped() && !tc.expired() {
        let ms = tc.remaining().map(|r| (r * 1000.0).ceil() as i32).unwrap_or(-1);
        if !poll_in(0, ms.min(1000).max(if ms < 0 { -1 } else { 0 })) {
            continue;
        }
        match read_fd(0, &mut buf) {
            Ok(0) => break,
            Ok(n) => tc.push(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        if tc.done {
            break;
        }
    }
    println!("{}", tc.report());
    Ok(tc.c.counting())
}

pub fn main(c: PrbsCmd) -> Res<i32> {
    match c {
        PrbsCmd::Gen { packets } => gen(packets).map(|_| 0),
        PrbsCmd::Check { secs, warm } => check(secs, warm).map(|ok| if ok { 0 } else { 1 }),
    }
}
