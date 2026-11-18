//! DVB-S2 mode adaptation for one MPEG-TS stream (EN 302 307-1 5.1) and its
//! inverse. Port of `dvbs2/sw/bbframe.c` and `dvbs2/sw/bbdeframe.c`, same
//! output byte for byte and the same statistics.
//!
//! A BBFRAME is a 10-byte BBHEADER and a data field; the sync byte of each
//! user packet carries the CRC-8 of the previous packet, and packets are
//! split freely across BBFRAMEs.

use crate::modcod::Modcod;
use crate::TS_LEN;

/// BBHEADER length in bytes.
pub const BBHEADER_BYTES: usize = 10;
/// Largest BBFRAME (QPSK 9/10) in bytes.
pub const BBFRAME_MAX_BYTES: usize = 58192 / 8;
/// UPL for 188-byte TS packets, in bits.
pub const UPL_TS: u16 = (TS_LEN * 8) as u16;

/// DVB-S2 CRC-8: g(x) = x^8 + x^7 + x^6 + x^4 + x^2 + 1, MSB first, init 0.
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0xD5 } else { crc << 1 };
        }
    }
    crc
}

/// Roll-off field of MATYPE-1 the way the C framer picks it:
/// `> 0.3` -> 0 (0.35), `> 0.22` -> 1 (0.25), else 2 (0.20).
pub fn rolloff_code(rolloff: f64) -> u8 {
    if rolloff > 0.3 {
        0
    } else if rolloff > 0.22 {
        1
    } else {
        2
    }
}

/// TS -> BBFRAME framer (`struct bbframer`).
#[derive(Clone)]
pub struct BbFramer {
    kbch: usize,
    matype1: u8,
    last_crc: u8,
    pkt: [u8; TS_LEN],
    pkt_pos: usize,
    have_pkt: bool,
}

impl BbFramer {
    /// `bbframer_init()`: TS, single input stream, CCM, no ISSYI, no NPD.
    pub fn new(modcod: Modcod, rolloff: f64) -> BbFramer {
        BbFramer {
            kbch: modcod.kbch() as usize,
            matype1: 0xF0 | rolloff_code(rolloff),
            last_crc: 0,
            pkt: [0; TS_LEN],
            pkt_pos: 0,
            have_pkt: false,
        }
    }

    /// BBFRAME length in bits.
    pub fn kbch(&self) -> usize {
        self.kbch
    }

    /// BBFRAME length in bytes (the size of `out` in [`build`](Self::build)).
    pub fn frame_bytes(&self) -> usize {
        self.kbch / 8
    }

    /// Data field capacity in bytes.
    pub fn data_field_bytes(&self) -> usize {
        self.kbch / 8 - BBHEADER_BYTES
    }

    /// Bytes of a packet that is partly in an earlier frame and still to be
    /// sent (`bf.have_pkt ? TS_LEN - bf.pkt_pos : 0` in dvbs2_tx.c).
    pub fn pending_bytes(&self) -> usize {
        if self.have_pkt {
            TS_LEN - self.pkt_pos
        } else {
            0
        }
    }

    /// `bbframer_build()`: build one BBFRAME into `out[..frame_bytes()]`,
    /// pulling packets from `src` (which fills a 188-byte packet and returns
    /// false when none is available now). If the source runs dry the data
    /// field is shortened (DFL) and zero padded. Returns DFL in bits; 0 means
    /// nothing to send and `out` untouched.
    pub fn build<F>(&mut self, mut src: F, out: &mut [u8]) -> usize
    where
        F: FnMut(&mut [u8; TS_LEN]) -> bool,
    {
        let df_bytes = self.data_field_bytes();
        let frame_bytes = self.frame_bytes();
        assert!(out.len() >= frame_bytes, "BBFRAME buffer too small");
        let mut n = 0usize;
        let mut syncd = 0xFFFFusize;
        while n < df_bytes {
            if !self.have_pkt {
                if !src(&mut self.pkt) {
                    break;
                }
                self.have_pkt = true;
                self.pkt_pos = 0;
            }
            if self.pkt_pos == 0 {
                if syncd == 0xFFFF {
                    syncd = n * 8;
                }
                let crc_prev = self.last_crc;
                self.last_crc = crc8(&self.pkt[1..]);
                self.pkt[0] = crc_prev;
            }
            let take = (TS_LEN - self.pkt_pos).min(df_bytes - n);
            let df = BBHEADER_BYTES + n;
            out[df..df + take].copy_from_slice(&self.pkt[self.pkt_pos..self.pkt_pos + take]);
            n += take;
            self.pkt_pos += take;
            if self.pkt_pos == TS_LEN {
                self.have_pkt = false;
            }
        }
        if n == 0 {
            return 0;
        }
        let dfl = n * 8;
        out[0] = self.matype1;
        out[1] = 0;
        out[2] = (UPL_TS >> 8) as u8;
        out[3] = UPL_TS as u8;
        out[4] = (dfl >> 8) as u8;
        out[5] = dfl as u8;
        out[6] = 0x47;
        out[7] = (syncd >> 8) as u8;
        out[8] = syncd as u8;
        out[9] = crc8(&out[..9]);
        out[BBHEADER_BYTES + n..frame_bytes].fill(0);
        dfl
    }

    /// Convenience: frame a byte slice of whole TS packets (sync bytes are
    /// not checked) into complete BBFRAMEs only, like `bbframe-cli`: the
    /// trailing partial frame is not produced and its packets stay pending
    /// in the framer.
    pub fn frame_all(&mut self, ts: &[u8]) -> Vec<u8> {
        let fb = self.frame_bytes();
        let full = self.kbch - 80;
        let mut chunks = ts.chunks_exact(TS_LEN);
        let mut out = Vec::new();
        let mut frame = vec![0u8; fb];
        loop {
            let dfl = self.build(
                |p| match chunks.next() {
                    Some(c) => {
                        p.copy_from_slice(c);
                        true
                    }
                    None => false,
                },
                &mut frame,
            );
            if dfl != full {
                break;
            }
            out.extend_from_slice(&frame);
        }
        out
    }
}

/// Deframer statistics (`struct bbdeframer` counters).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeframerStats {
    pub frames: u64,
    pub bad_header: u64,
    pub packets: u64,
    pub crc_errors: u64,
    pub resyncs: u64,
}

/// Why a BBFRAME was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadHeader;

/// BBFRAME -> TS de-adaptation (`struct bbdeframer`).
#[derive(Clone)]
pub struct BbDeframer {
    pkt: [u8; TS_LEN],
    pkt_len: usize,
    last_crc: u8,
    have_last: bool,
    pub stats: DeframerStats,
}

impl Default for BbDeframer {
    fn default() -> Self {
        Self::new()
    }
}

impl BbDeframer {
    pub fn new() -> BbDeframer {
        BbDeframer { pkt: [0; TS_LEN], pkt_len: 0, last_crc: 0, have_last: false, stats: DeframerStats::default() }
    }

    /// `bbdeframer_gap()`: a BBFRAME was lost; drop the packet in progress
    /// and the CRC chain.
    pub fn gap(&mut self) {
        if self.pkt_len != 0 || self.have_last {
            self.stats.resyncs += 1;
        }
        self.pkt_len = 0;
        self.have_last = false;
    }

    fn finish<S: FnMut(&[u8; TS_LEN])>(&mut self, sink: &mut S) {
        let crc = crc8(&self.pkt[1..]);
        if self.have_last && self.pkt[0] != self.last_crc {
            self.stats.crc_errors += 1;
        }
        self.last_crc = crc;
        self.have_last = true;
        self.pkt[0] = 0x47;
        sink(&self.pkt);
        self.stats.packets += 1;
        self.pkt_len = 0;
    }

    /// `bbdeframer_frame()`: one BBFRAME (Kbch/8 bytes). Complete packets
    /// (sync byte restored to 0x47) go to `sink`. Returns the number of
    /// packets, or `BadHeader` (CRC, MATYPE not TS, UPL != 1504, DFL/SYNCD
    /// inconsistent).
    pub fn frame<S: FnMut(&[u8; TS_LEN])>(&mut self, f: &[u8], mut sink: S) -> Result<usize, BadHeader> {
        let before = self.stats.packets;
        self.stats.frames += 1;
        let len = f.len();
        if len < BBHEADER_BYTES
            || crc8(&f[..9]) != f[9]
            || (f[0] >> 6) != 3
            || (((f[2] as usize) << 8) | f[3] as usize) != TS_LEN * 8
        {
            self.stats.bad_header += 1;
            self.gap();
            return Err(BadHeader);
        }
        let dfl = ((f[4] as usize) << 8) | f[5] as usize;
        let syncd = ((f[7] as usize) << 8) | f[8] as usize;
        if !dfl.is_multiple_of(8)
            || dfl / 8 > len - BBHEADER_BYTES
            || (syncd != 0xFFFF && (!syncd.is_multiple_of(8) || syncd > dfl))
        {
            self.stats.bad_header += 1;
            self.gap();
            return Err(BadHeader);
        }
        let df = &f[BBHEADER_BYTES..];
        let n = dfl / 8;
        let cont = if syncd == 0xFFFF { n } else { syncd / 8 };
        if self.pkt_len != 0 {
            if self.pkt_len + cont > TS_LEN || (syncd != 0xFFFF && self.pkt_len + cont != TS_LEN) {
                self.gap();
            } else {
                self.pkt[self.pkt_len..self.pkt_len + cont].copy_from_slice(&df[..cont]);
                self.pkt_len += cont;
                if self.pkt_len == TS_LEN {
                    self.finish(&mut sink);
                }
            }
        }
        let mut pos = cont;
        while pos < n {
            let take = (n - pos).min(TS_LEN);
            self.pkt[..take].copy_from_slice(&df[pos..pos + take]);
            self.pkt_len = take;
            pos += take;
            if take == TS_LEN {
                self.finish(&mut sink);
            }
        }
        Ok((self.stats.packets - before) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(n: usize, seed: u32) -> Vec<u8> {
        let mut x = seed | 1;
        let mut v = Vec::with_capacity(n * TS_LEN);
        for _ in 0..n {
            for i in 0..TS_LEN {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                v.push(if i == 0 { 0x47 } else { x as u8 });
            }
        }
        v
    }

    #[test]
    fn crc8_known() {
        // CRC-8/DVB-S2 check value for "123456789"
        assert_eq!(crc8(b"123456789"), 0xBC);
    }

    #[test]
    fn roundtrip_all_rates() {
        for m in Modcod::all_codes() {
            let input = ts(5 * m.kbch() as usize / 1504 + 3, m.modcod() + 7 + 20 * m.short() as u32);
            let mut fr = BbFramer::new(m, 0.35);
            let frames = fr.frame_all(&input);
            assert!(frames.len() / m.kbch_bytes() >= 4);
            let mut d = BbDeframer::new();
            let mut out = Vec::new();
            for f in frames.chunks_exact(m.kbch_bytes()) {
                d.frame(f, |p| out.extend_from_slice(p)).unwrap();
            }
            assert!(!out.is_empty());
            assert_eq!(&out[..], &input[..out.len()]);
            assert_eq!(d.stats.crc_errors, 0);
            assert_eq!(d.stats.bad_header, 0);
        }
    }

    #[test]
    fn partial_frame() {
        let m = Modcod::DEFAULT;
        let input = ts(3, 1);
        let mut fr = BbFramer::new(m, 0.20);
        let mut out = vec![0xAAu8; m.kbch_bytes()];
        let mut it = input.chunks_exact(TS_LEN);
        let dfl = fr.build(
            |p| it.next().map(|c| p.copy_from_slice(c)).is_some(),
            &mut out,
        );
        assert_eq!(dfl, 3 * 1504);
        assert_eq!(out[0], 0xF2);
        assert!(out[BBHEADER_BYTES + 3 * TS_LEN..].iter().all(|&b| b == 0));
        assert_eq!(fr.build(|_| false, &mut out), 0);
    }
}
