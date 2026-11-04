//! CRC-14 and the (174,91) LDPC code of FT8/FT4: systematic encoder,
//! belief-propagation (sum-product) decoder and an ordered-statistics
//! decoder (OSD) used as a fallback.
//!
//! Bits are `u8` 0/1 values. Log-likelihood ratios are `log(P(1)/P(0))`,
//! i.e. positive means "probably 1".
//!
//! The belief-propagation decoder follows `bp_decode()` of ft8_lib by
//! Karlis Goba (MIT licence, see `constants.rs` and the crate's NOTICE),
//! with exact `tanh`/`atanh` replaced by clamped rational approximations
//! of the same kind. The OSD is an independent implementation of the
//! textbook algorithm (Fossorier and Lin, 1995).

use crate::constants::{LDPC_GENERATOR, LDPC_K, LDPC_M, LDPC_N, LDPC_NM};
use std::sync::OnceLock;

/// CRC-14 generator polynomial 0x6757 without its leading bit.
const CRC14_POLY: u16 = 0x2757;

/// CRC-14 of the first `bits.len()` bits (0/1 values, MSB first).
pub fn crc14_bits(bits: &[u8]) -> u16 {
    let mut r: u16 = 0;
    for &b in bits {
        let top = ((r >> 13) & 1) as u8 ^ (b & 1);
        r = (r << 1) & 0x3fff;
        if top != 0 {
            r ^= CRC14_POLY;
        }
    }
    r
}

/// The CRC of a 77-bit payload as FT8/FT4 define it: computed over the
/// payload zero-extended to 82 bits.
pub fn crc14_payload(payload77: &[u8]) -> u16 {
    let mut b = [0u8; 82];
    b[..77].copy_from_slice(&payload77[..77]);
    crc14_bits(&b)
}

/// 77 payload bits -> 91 bits (payload + CRC-14).
pub fn add_crc(payload77: &[u8]) -> [u8; LDPC_K] {
    let mut m = [0u8; LDPC_K];
    m[..77].copy_from_slice(&payload77[..77]);
    let c = crc14_payload(payload77);
    for i in 0..14 {
        m[77 + i] = ((c >> (13 - i)) & 1) as u8;
    }
    m
}

/// Checks the CRC of a 91-bit message.
pub fn check_crc(m91: &[u8]) -> bool {
    let mut c = 0u16;
    for &b in &m91[77..91] {
        c = (c << 1) | b as u16;
    }
    c == crc14_payload(&m91[..77])
}

#[inline]
fn gen_bit(row: usize, col: usize) -> u8 {
    (LDPC_GENERATOR[row][col / 8] >> (7 - col % 8)) & 1
}

/// Systematic encoding: codeword = message (91) followed by 83 parity bits.
pub fn encode(m91: &[u8]) -> [u8; LDPC_N] {
    let mut cw = [0u8; LDPC_N];
    cw[..LDPC_K].copy_from_slice(&m91[..LDPC_K]);
    for i in 0..LDPC_M {
        let mut p = 0u8;
        for (j, &b) in m91.iter().enumerate().take(LDPC_K) {
            p ^= b & gen_bit(i, j);
        }
        cw[LDPC_K + i] = p;
    }
    cw
}

/// Number of unsatisfied parity checks of a hard-decision codeword.
pub fn parity_errors(cw: &[u8]) -> usize {
    let t = tables();
    let mut e = 0;
    for m in 0..LDPC_M {
        let mut x = 0u8;
        for &n in &t.nm[m][..t.nrw[m] as usize] {
            x ^= cw[n as usize];
        }
        e += x as usize;
    }
    e
}

struct Tables {
    /// Check m -> its bits (0-based).
    nm: [[u8; 7]; LDPC_M],
    nrw: [u8; LDPC_M],
    /// Bit n -> its three checks, and the bit's index within each check row.
    mn: [[(u8, u8); 3]; LDPC_N],
    /// Generator rows as bitsets over the 174 codeword positions.
    grows: [[u64; 3]; LDPC_K],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut nm = [[0u8; 7]; LDPC_M];
        let mut nrw = [0u8; LDPC_M];
        let mut mn = [[(0u8, 0u8); 3]; LDPC_N];
        let mut cnt = [0usize; LDPC_N];
        for m in 0..LDPC_M {
            let mut k = 0;
            for &v in &LDPC_NM[m] {
                if v == 0 {
                    continue;
                }
                let n = v as usize - 1;
                nm[m][k] = n as u8;
                mn[n][cnt[n]] = (m as u8, k as u8);
                cnt[n] += 1;
                k += 1;
            }
            nrw[m] = k as u8;
        }
        assert!(cnt.iter().all(|&c| c == 3), "LDPC column weight must be 3");
        let mut grows = [[0u64; 3]; LDPC_K];
        for (i, row) in grows.iter_mut().enumerate() {
            let mut set = |c: usize| row[c / 64] |= 1u64 << (c % 64);
            set(i);
            for p in 0..LDPC_M {
                if gen_bit(p, i) != 0 {
                    set(LDPC_K + p);
                }
            }
        }
        Tables { nm, nrw, mn, grows }
    })
}

#[inline]
fn fast_tanh(x: f32) -> f32 {
    if x < -4.97 {
        return -1.0;
    }
    if x > 4.97 {
        return 1.0;
    }
    let x2 = x * x;
    let a = x * (945.0 + x2 * (105.0 + x2));
    let b = 945.0 + x2 * (420.0 + x2 * 15.0);
    a / b
}

#[inline]
fn fast_atanh(x: f32) -> f32 {
    let x2 = x * x;
    let a = x * (945.0 + x2 * (-735.0 + x2 * 64.0));
    let b = 945.0 + x2 * (-1050.0 + x2 * 225.0);
    a / b
}

/// Result of a decoder run.
#[derive(Debug, Clone)]
pub struct LdpcResult {
    pub codeword: [u8; LDPC_N],
    /// Unsatisfied parity checks (0 = a valid codeword).
    pub parity_errors: usize,
    pub iterations: usize,
}

/// Sum-product belief propagation. `llr`: 174 channel LLRs (log P1/P0).
pub fn bp_decode(llr: &[f32], max_iters: usize) -> LdpcResult {
    let t = tables();
    let mut tov = [[0f32; 3]; LDPC_N];
    let mut toc = [[0f32; 7]; LDPC_M];
    let mut plain = [0u8; LDPC_N];
    let mut best = LdpcResult {
        codeword: [0; LDPC_N],
        parity_errors: LDPC_M,
        iterations: 0,
    };
    let mut stall = 0;
    for iter in 0..max_iters {
        let mut ones = 0;
        for n in 0..LDPC_N {
            let s = llr[n] + tov[n][0] + tov[n][1] + tov[n][2];
            plain[n] = (s > 0.0) as u8;
            ones += plain[n] as usize;
        }
        if ones == 0 {
            break; // converged to all-zero, which is not a valid message
        }
        let errors = parity_errors(&plain);
        if errors < best.parity_errors {
            best.parity_errors = errors;
            best.codeword = plain;
            best.iterations = iter;
            if errors == 0 {
                break;
            }
            stall = 0;
        } else {
            stall += 1;
            // hopeless: no progress for a while and still far from a codeword
            if stall >= 5 && iter >= 10 && errors > 15 {
                break;
            }
        }
        // bits -> checks
        for m in 0..LDPC_M {
            for k in 0..t.nrw[m] as usize {
                let n = t.nm[m][k] as usize;
                let mut tnm = llr[n];
                for j in 0..3 {
                    if t.mn[n][j].0 as usize != m {
                        tnm += tov[n][j];
                    }
                }
                toc[m][k] = fast_tanh(-tnm / 2.0);
            }
        }
        // checks -> bits
        for n in 0..LDPC_N {
            for j in 0..3 {
                let (m, kk) = t.mn[n][j];
                let (m, kk) = (m as usize, kk as usize);
                let mut tmn = 1.0f32;
                for k in 0..t.nrw[m] as usize {
                    if k != kk {
                        tmn *= toc[m][k];
                    }
                }
                tov[n][j] = -2.0 * fast_atanh(tmn);
            }
        }
    }
    best
}

#[inline]
fn bset(b: &mut [u64; 3], i: usize) {
    b[i / 64] |= 1u64 << (i % 64);
}
#[inline]
fn bget(b: &[u64; 3], i: usize) -> bool {
    (b[i / 64] >> (i % 64)) & 1 != 0
}
#[inline]
fn bxor(a: &[u64; 3], b: &[u64; 3]) -> [u64; 3] {
    [a[0] ^ b[0], a[1] ^ b[1], a[2] ^ b[2]]
}

/// Result of [`osd_decode`].
#[derive(Debug, Clone)]
pub struct OsdResult {
    pub codeword: [u8; LDPC_N],
    /// Soft distance: sum of |llr| over bits that disagree with the hard decisions.
    pub distance: f32,
    /// Number of bits that disagree with the hard decisions.
    pub hard_errors: usize,
}

/// Ordered-statistics decoding: re-encodes the most reliable basis and
/// all patterns of up to `order` flips (order 2 only among the `npair`
/// least reliable basis bits) and returns the codeword with the smallest
/// soft distance whose CRC checks, or None.
pub fn osd_decode(llr: &[f32], order: usize, npair: usize) -> Option<OsdResult> {
    let t = tables();
    // reliability order
    let mut perm: [u8; LDPC_N] = [0; LDPC_N];
    for (i, p) in perm.iter_mut().enumerate() {
        *p = i as u8;
    }
    perm.sort_unstable_by(|&a, &b| {
        llr[b as usize]
            .abs()
            .partial_cmp(&llr[a as usize].abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // generator rows with permuted columns
    let mut rows = [[0u64; 3]; LDPC_K];
    for (r, row) in rows.iter_mut().enumerate() {
        for (j, &p) in perm.iter().enumerate() {
            if bget(&t.grows[r], p as usize) {
                bset(row, j);
            }
        }
    }
    // Gaussian elimination: pivots on the most reliable independent columns
    let mut piv = [0usize; LDPC_K];
    let mut rank = 0;
    for col in 0..LDPC_N {
        if rank == LDPC_K {
            break;
        }
        let Some(r) = (rank..LDPC_K).find(|&r| bget(&rows[r], col)) else {
            continue;
        };
        rows.swap(rank, r);
        let pr = rows[rank];
        for (rr, row) in rows.iter_mut().enumerate() {
            if rr != rank && bget(row, col) {
                *row = bxor(row, &pr);
            }
        }
        piv[rank] = col;
        rank += 1;
    }
    if rank < LDPC_K {
        return None;
    }
    // hard decisions and reliabilities in permuted order
    let mut hard = [0u64; 3];
    let mut rel = [0f32; LDPC_N];
    for (j, &p) in perm.iter().enumerate() {
        if llr[p as usize] > 0.0 {
            bset(&mut hard, j);
        }
        rel[j] = llr[p as usize].abs();
    }
    let mut c0 = [0u64; 3];
    for r in 0..LDPC_K {
        if bget(&hard, piv[r]) {
            c0 = bxor(&c0, &rows[r]);
        }
    }
    let dist = |c: &[u64; 3], limit: f32| -> f32 {
        let mut d = 0.0f32;
        for w in 0..3 {
            let mut x = c[w] ^ hard[w];
            while x != 0 {
                let b = x.trailing_zeros() as usize;
                d += rel[w * 64 + b];
                x &= x - 1;
            }
            if d >= limit {
                return d;
            }
        }
        d
    };
    let unperm = |c: &[u64; 3]| -> [u8; LDPC_N] {
        let mut cw = [0u8; LDPC_N];
        for (j, &p) in perm.iter().enumerate() {
            cw[p as usize] = bget(c, j) as u8;
        }
        cw
    };
    let mut best: Option<([u64; 3], f32)> = None;
    let mut consider = |c: [u64; 3]| {
        let lim = best.map(|b| b.1).unwrap_or(f32::INFINITY);
        let d = dist(&c, lim);
        if d < lim {
            let cw = unperm(&c);
            if check_crc(&cw[..LDPC_K]) && cw.iter().any(|&b| b != 0) {
                best = Some((c, d));
            }
        }
    };
    consider(c0);
    if order >= 1 {
        for r in 0..LDPC_K {
            consider(bxor(&c0, &rows[r]));
        }
    }
    if order >= 2 {
        let lo = LDPC_K - npair.min(LDPC_K);
        for a in lo..LDPC_K {
            let ca = bxor(&c0, &rows[a]);
            for b in a + 1..LDPC_K {
                consider(bxor(&ca, &rows[b]));
            }
        }
    }
    let (c, d) = best?;
    let x = bxor(&c, &hard);
    Some(OsdResult {
        codeword: unperm(&c),
        distance: d,
        hard_errors: (x[0].count_ones() + x[1].count_ones() + x[2].count_ones()) as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_reference() {
        // gen_crc14.f90 example input (published with the QEX paper)
        let s = "00000000000000000000000000100000010011011111110011011100100010100001010000001";
        let bits: Vec<u8> = s.bytes().map(|c| c - b'0').collect();
        let m = add_crc(&bits);
        assert!(check_crc(&m));
        let cw = encode(&m);
        assert_eq!(parity_errors(&cw), 0);
    }

    #[test]
    fn encode_satisfies_parity() {
        let mut x = 12345u32;
        for _ in 0..50 {
            let mut p = [0u8; 77];
            for b in p.iter_mut() {
                x = x.wrapping_mul(1103515245).wrapping_add(12345);
                *b = ((x >> 16) & 1) as u8;
            }
            let cw = encode(&add_crc(&p));
            assert_eq!(parity_errors(&cw), 0);
        }
    }

    #[test]
    fn bp_and_osd_correct_errors() {
        let mut p = [0u8; 77];
        p[3] = 1;
        p[40] = 1;
        p[76] = 1;
        let cw = encode(&add_crc(&p));
        let mut llr: Vec<f32> = cw
            .iter()
            .map(|&b| if b == 1 { 3.0 } else { -3.0 })
            .collect();
        for i in [5usize, 17, 60, 99, 150] {
            llr[i] = -llr[i] * 0.3;
        }
        let r = bp_decode(&llr, 30);
        assert_eq!(r.parity_errors, 0);
        assert_eq!(&r.codeword[..], &cw[..]);
        let o = osd_decode(&llr, 2, 30).unwrap();
        assert_eq!(&o.codeword[..], &cw[..]);
        assert_eq!(o.hard_errors, 5);
    }
}
