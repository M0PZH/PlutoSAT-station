//! Test transport stream for loopback tests, port of `awgn/sw/ts_prbs.c`.
//!
//! Packet: 0x47, PID 0x0100, CC = seq & 15 (payload only), then the 32-bit
//! big-endian sequence number and 180 bytes from an xorshift32 seeded by it.
//! The checker counts good, bad (corrupted, or a 188-byte block without a
//! sync byte) and lost packets (gaps in the sequence numbers, less the bad
//! packets seen inside the gap, so a corrupted packet is not counted twice).
//! Other PIDs (null packets) are ignored.
//!
//! Time is an input ([`Checker::push`] takes a timestamp in seconds), so the
//! checker is a pure state machine; the caller decides when to stop.

use crate::TS_LEN;

/// PID of the test packets.
pub const PID: u16 = 0x0100;

/// The 184 bytes after the TS header for sequence number `seq`.
pub fn payload(seq: u32, p: &mut [u8; 184]) {
    let mut x = seq.wrapping_mul(2654435761) ^ 0xA5A5_A5A5;
    if x == 0 {
        x = 1;
    }
    p[..4].copy_from_slice(&seq.to_be_bytes());
    for b in p[4..].iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
}

/// Test packet `seq`.
pub fn packet(seq: u32) -> [u8; TS_LEN] {
    let mut pkt = [0u8; TS_LEN];
    pkt[0] = 0x47;
    pkt[1] = (PID >> 8) as u8;
    pkt[2] = PID as u8;
    pkt[3] = 0x10 | (seq & 15) as u8;
    let mut pl = [0u8; 184];
    payload(seq, &mut pl);
    pkt[4..].copy_from_slice(&pl);
    pkt
}

/// Endless (or `n`-packet) generator, as `ts-prbs gen [-n N]`.
#[derive(Debug, Clone)]
pub struct Generator {
    seq: u32,
    limit: Option<u32>,
}

impl Generator {
    pub fn new(limit: Option<u32>) -> Generator {
        Generator { seq: 0, limit }
    }

    /// Sequence number of the next packet.
    pub fn next_seq(&self) -> u32 {
        self.seq
    }

    /// Fill `buf` with whole packets (as many as fit and remain); returns
    /// the number of bytes written.
    pub fn fill(&mut self, buf: &mut [u8]) -> usize {
        let mut n = 0;
        for chunk in buf.chunks_exact_mut(TS_LEN) {
            match self.next() {
                Some(p) => {
                    chunk.copy_from_slice(&p);
                    n += TS_LEN;
                }
                None => break,
            }
        }
        n
    }
}

impl Iterator for Generator {
    type Item = [u8; TS_LEN];

    fn next(&mut self) -> Option<[u8; TS_LEN]> {
        if let Some(l) = self.limit {
            if self.seq >= l {
                return None;
            }
        }
        let p = packet(self.seq);
        self.seq = self.seq.wrapping_add(1);
        Some(p)
    }
}

/// Counters of the checker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CheckStats {
    pub ok: u64,
    pub bad: u64,
    pub lost: u64,
}

impl CheckStats {
    /// `(bad + lost) / (ok + bad + lost)`, 1 when nothing was counted.
    pub fn error_rate(&self) -> f64 {
        let tot = self.ok + self.bad + self.lost;
        if tot > 0 {
            (self.bad + self.lost) as f64 / tot as f64
        } else {
            1.0
        }
    }

    /// The line `ts-prbs check` prints, `ok N bad N lost N per X`.
    pub fn report(&self) -> String {
        format!("ok {} bad {} lost {} per {}", self.ok, self.bad, self.lost, crate::cfmt::g(self.error_rate(), 3))
    }
}

/// Packet checker (`ts-prbs check`), fed with arbitrary byte chunks.
#[derive(Debug, Clone)]
pub struct Checker {
    warm: f64,
    buf: [u8; TS_LEN],
    fill: usize,
    last: u32,
    have: bool,
    counting: bool,
    bad_since: u64,
    t0: Option<f64>,
    tc: f64,
    pub stats: CheckStats,
}

impl Checker {
    /// `warm`: seconds from the first good packet before counting starts
    /// (the tool's -w, default 2; 0 counts from the first good packet).
    pub fn new(warm: f64) -> Checker {
        Checker {
            warm,
            buf: [0; TS_LEN],
            fill: 0,
            last: 0,
            have: false,
            counting: false,
            bad_since: 0,
            t0: None,
            tc: 0.0,
            stats: CheckStats::default(),
        }
    }

    /// Counting has started (warm-up over).
    pub fn counting(&self) -> bool {
        self.counting
    }

    /// Time counting started (valid when [`counting`](Self::counting)).
    pub fn counting_since(&self) -> f64 {
        self.tc
    }

    /// Feed bytes received at time `t` (seconds, monotonic).
    pub fn push(&mut self, mut data: &[u8], t: f64) {
        while !data.is_empty() {
            let take = (TS_LEN - self.fill).min(data.len());
            self.buf[self.fill..self.fill + take].copy_from_slice(&data[..take]);
            self.fill += take;
            data = &data[take..];
            if self.fill < TS_LEN {
                break;
            }
            self.fill = 0;
            self.block(t);
        }
    }

    fn block(&mut self, t: f64) {
        let pkt = self.buf;
        if pkt[0] != 0x47 {
            if self.counting {
                self.stats.bad += 1;
            }
            self.bad_since += 1;
            if let Some(s) = pkt[1..].iter().position(|&b| b == 0x47) {
                let s = s + 1;
                self.fill = TS_LEN - s;
                self.buf.copy_within(s.., 0);
            }
            return;
        }
        if ((((pkt[1] & 0x1F) as u16) << 8) | pkt[2] as u16) != PID {
            return;
        }
        let seq = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        let mut r = [0u8; 184];
        payload(seq, &mut r);
        let good = r[..] == pkt[4..];
        if !self.counting {
            if good && self.t0.is_none() {
                self.t0 = Some(t);
            }
            if let Some(t0) = self.t0 {
                if t - t0 >= self.warm {
                    self.counting = true;
                    self.tc = t;
                }
            }
        }
        if !good {
            if self.counting {
                self.stats.bad += 1;
            }
            self.bad_since += 1;
            return;
        }
        let d = seq.wrapping_sub(self.last);
        if self.counting && self.have && d > 1 && d < 1 << 30 {
            let gap = (d - 1) as u64;
            self.stats.lost += gap.saturating_sub(self.bad_since);
        }
        self.bad_since = 0;
        if self.counting {
            self.stats.ok += 1;
        }
        self.last = seq;
        self.have = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_errors() {
        let mut full: Vec<u8> = Generator::new(Some(100)).flatten().collect();
        full[10 * TS_LEN + 100] ^= 1;
        let mut v = full[..20 * TS_LEN].to_vec();
        v.extend_from_slice(&full[23 * TS_LEN..50 * TS_LEN]);
        v.extend_from_slice(&[1, 2, 3, 4, 5]);
        v.extend_from_slice(&full[50 * TS_LEN..]);
        let mut c = Checker::new(0.0);
        for chunk in v.chunks(1000) {
            c.push(chunk, 0.0);
        }
        // 1 corrupted (not also lost), 3 lost, 1 garbage block (resync onto
        // packet 50, which then arrives complete)
        assert_eq!(c.stats.bad, 2);
        assert_eq!(c.stats.lost, 3);
        assert_eq!(c.stats.ok, 100 - 1 - 3);
    }
}
