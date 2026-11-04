//! 77-bit message source encoding of FT8 / FT4 (WSJT-X 2.x "77-bit
//! messages"): text <-> bits for all message types defined in the QEX
//! paper "The FT4 and FT8 Communication Protocols" (Franke, Somerville,
//! Taylor, 2020), Table 1:
//!
//! | i3.n3 | type | example |
//! |---|---|---|
//! | 0.0 | free text | `TNX BOB 73 GL` |
//! | 0.1 | DXpedition | `K1ABC RR73; W9XYZ <KH1/KH7Z> -08` |
//! | 0.3, 0.4 | ARRL Field Day | `K1ABC W9XYZ 6A WI`, `W9XYZ K1ABC R 17B EMA` |
//! | 0.5 | telemetry | `123456789ABCDEF012` |
//! | 1 | standard | `CQ K1ABC FN42`, `K1ABC/R W9XYZ/R R EN37`, `W9XYZ K1ABC -11` |
//! | 2 | EU VHF /P | `G4ABC/P PA9XYZ JO22` |
//! | 3 | ARRL RTTY Roundup | `K1ABC W9XYZ 579 WI`, `TU; KA0DEF K1ABC R 569 MA` |
//! | 4 | nonstandard call | `<W9XYZ> PJ4/K1ABC RRR`, `CQ PJ4/K1ABC` |
//! | 5 | EU VHF contest | `<G4ABC> <PA9XYZ> R 570007 JO22DB` |
//!
//! Other i3.n3 values decode as [`MessageKind::Unknown`]. Callsigns that
//! do not fit the 28-bit standard form travel as 22-, 12- or 10-bit
//! hashes; [`CallHashes`] remembers the full calls seen so far to resolve
//! them (unresolved hashes print as `<...>`).
//!
//! Written from the protocol description and the public-domain example
//! programs published with the paper; ft8_lib (MIT, Karlis Goba) served as
//! a cross-check.

use std::collections::{HashMap, VecDeque};
use std::fmt;

/// Number of payload bits.
pub const PAYLOAD_BITS: usize = 77;
/// Payload bits, 0/1 values, MSB first.
pub type Payload = [u8; PAYLOAD_BITS];

const NTOKENS: u32 = 2_063_592;
const MAX22: u32 = 4_194_304;
const MAXGRID4: u32 = 32_400;

const A1: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const A2: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const A3: &[u8] = b"0123456789";
const A4: &[u8] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const C38: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
const F42: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?";

/// ARRL / RAC sections (Field Day), as published with the protocol paper
/// (`arrl_rac_sections.txt`); index + 1 is the S7 value.
pub const ARRL_SECTIONS: [&str; 84] = [
    "AB", "AK", "AL", "AR", "AZ", "BC", "CO", "CT", "DE", "EB", "EMA", "ENY", "EPA", "EWA", "GA",
    "GTA", "IA", "ID", "IL", "IN", "KS", "KY", "LA", "LAX", "MAR", "MB", "MDC", "ME", "MI", "MN",
    "MO", "MS", "MT", "NC", "ND", "NE", "NFL", "NH", "NL", "NLI", "NM", "NNJ", "NNY", "NT", "NTX",
    "NV", "OH", "OK", "ONE", "ONN", "ONS", "OR", "ORG", "PAC", "PR", "QC", "RI", "SB", "SC", "SCV",
    "SD", "SDG", "SF", "SFL", "SJV", "SK", "SNJ", "STX", "SV", "TN", "UT", "VA", "VI", "VT", "WCF",
    "WI", "WMA", "WNY", "WPA", "WTX", "WV", "WWA", "WY", "DX",
];

/// US states and Canadian provinces (RTTY Roundup), as published with the
/// paper (`states_provinces.txt`); 8000 + index + 1 is the s13 value.
pub const STATES_PROVINCES: [&str; 65] = [
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "FL", "GA", "HI", "ID", "IL", "IN", "IA", "KS",
    "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM", "NY",
    "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA", "WV",
    "WI", "WY", "NB", "NS", "QC", "ON", "MB", "SK", "AB", "BC", "NWT", "NF", "LB", "NU", "YT",
    "PEI", "DC",
];

// ------------------------------------------------------------------ hashes

/// 22-bit hash of a callsign (up to 11 characters of
/// `" 0-9A-Z/"`), or None if it cannot be hashed. The 12- and 10-bit
/// hashes are its top bits.
pub fn hash22(call: &str) -> Option<u32> {
    let c = call
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .as_bytes();
    if c.is_empty() || c.len() > 11 {
        return None;
    }
    let mut n: u64 = 0;
    for i in 0..11 {
        let ch = c.get(i).copied().unwrap_or(b' ');
        let j = C38.iter().position(|&x| x == ch.to_ascii_uppercase())? as u64;
        n = n * 38 + j;
    }
    Some((47_055_833_459u64.wrapping_mul(n) >> (64 - 22)) as u32)
}

/// Remembers callsigns by their hashes so hashed calls can be printed.
#[derive(Debug, Clone)]
pub struct CallHashes {
    by22: HashMap<u32, String>,
    order: VecDeque<u32>,
    capacity: usize,
}

impl Default for CallHashes {
    fn default() -> Self {
        CallHashes::new(4096)
    }
}

impl CallHashes {
    /// A table keeping the `capacity` most recently added calls.
    pub fn new(capacity: usize) -> CallHashes {
        CallHashes {
            by22: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// Adds (or refreshes) a callsign.
    pub fn insert(&mut self, call: &str) {
        let call = call
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_ascii_uppercase();
        if call.len() < 3 || call == "..." {
            return;
        }
        let Some(h) = hash22(&call) else { return };
        if self.by22.insert(h, call).is_some() {
            if let Some(p) = self.order.iter().position(|&x| x == h) {
                self.order.remove(p);
            }
        }
        self.order.push_back(h);
        while self.order.len() > self.capacity {
            if let Some(old) = self.order.pop_front() {
                self.by22.remove(&old);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.by22.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by22.is_empty()
    }

    pub fn clear(&mut self) {
        self.by22.clear();
        self.order.clear();
    }

    /// Looks up a hash of `bits` (22, 12 or 10) bits; the most recently
    /// added match wins.
    pub fn lookup(&self, hash: u32, bits: u32) -> Option<&str> {
        if bits == 22 {
            return self.by22.get(&hash).map(|s| s.as_str());
        }
        let shift = 22 - bits;
        self.order
            .iter()
            .rev()
            .find(|&&h| h >> shift == hash)
            .and_then(|h| self.by22.get(h))
            .map(|s| s.as_str())
    }

    fn show(&self, hash: u32, bits: u32) -> String {
        match self.lookup(hash, bits) {
            Some(c) => format!("<{c}>"),
            None => "<...>".to_string(),
        }
    }
}

// ------------------------------------------------------------------ fields

/// Message type (i3.n3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MessageKind {
    /// 0.0
    #[default]
    FreeText,
    /// 0.1
    Dxpedition,
    /// 0.3 / 0.4
    FieldDay,
    /// 0.5
    Telemetry,
    /// 1 (2 with /P calls)
    Standard,
    /// 3
    RttyRoundup,
    /// 4
    NonStandard,
    /// 5
    EuVhf,
    /// anything else (reserved types)
    Unknown,
}

impl MessageKind {
    pub fn name(self) -> &'static str {
        match self {
            MessageKind::FreeText => "free_text",
            MessageKind::Dxpedition => "dxpedition",
            MessageKind::FieldDay => "field_day",
            MessageKind::Telemetry => "telemetry",
            MessageKind::Standard => "standard",
            MessageKind::RttyRoundup => "rtty_roundup",
            MessageKind::NonStandard => "nonstandard",
            MessageKind::EuVhf => "eu_vhf",
            MessageKind::Unknown => "unknown",
        }
    }
}

/// The parsed content of a message. Callsigns appear as printed
/// (hashed ones in angle brackets, `<...>` when unknown).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields {
    pub kind: MessageKind,
    pub i3: u8,
    pub n3: u8,
    /// Addressee: a callsign, `CQ`, `CQ <modifier>`, `QRZ` or `DE`.
    pub call_to: Option<String>,
    /// Sender.
    pub call_de: Option<String>,
    /// DXpedition mode: the second addressee (gets `report`).
    pub call_to2: Option<String>,
    /// 4- or 6-character Maidenhead locator.
    pub grid: Option<String>,
    /// Signal report (dB; RST for the contest types).
    pub report: Option<i32>,
    /// `R` (roger) before the grid / report / exchange.
    pub roger: bool,
    /// `RRR`, `RR73` or `73`.
    pub ack: Option<String>,
    /// Contest exchange: Field Day class + section (`6A WI`), RTTY
    /// state/province or serial, EU VHF serial.
    pub exchange: Option<String>,
    /// RTTY Roundup `TU;`.
    pub tu: bool,
    /// Free text, or the telemetry hex digits.
    pub text: Option<String>,
}

impl Fields {
    /// True for a CQ (any modifier).
    pub fn is_cq(&self) -> bool {
        self.call_to
            .as_deref()
            .map(|c| c == "CQ" || c.starts_with("CQ "))
            .unwrap_or(false)
    }
}

/// A decoded message.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// Human-readable form, as WSJT-X prints it.
    pub text: String,
    pub fields: Fields,
}

/// Why a text could not be packed.
#[derive(Debug, Clone, PartialEq)]
pub struct PackError(pub String);

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PackError {}

// ------------------------------------------------------------------ bits

struct BitWriter {
    bits: Vec<u8>,
}

impl BitWriter {
    fn new() -> BitWriter {
        BitWriter {
            bits: Vec::with_capacity(PAYLOAD_BITS),
        }
    }
    fn put(&mut self, v: u64, n: usize) {
        for i in (0..n).rev() {
            self.bits.push(((v >> i) & 1) as u8);
        }
    }
    fn finish(self) -> Payload {
        assert_eq!(
            self.bits.len(),
            PAYLOAD_BITS,
            "message layout must be 77 bits"
        );
        let mut p = [0u8; PAYLOAD_BITS];
        p.copy_from_slice(&self.bits);
        p
    }
}

struct BitReader<'a> {
    bits: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn get(&mut self, n: usize) -> u64 {
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 1) | (self.bits[self.pos] & 1) as u64;
            self.pos += 1;
        }
        v
    }
}

/// Payload bits -> 10 bytes (MSB first, last 3 bits zero).
pub fn payload_to_bytes(p: &Payload) -> [u8; 10] {
    let mut b = [0u8; 10];
    for (i, &bit) in p.iter().enumerate() {
        b[i / 8] |= (bit & 1) << (7 - i % 8);
    }
    b
}

/// 10 bytes -> payload bits.
pub fn payload_from_bytes(b: &[u8; 10]) -> Payload {
    let mut p = [0u8; PAYLOAD_BITS];
    for (i, bit) in p.iter_mut().enumerate() {
        *bit = (b[i / 8] >> (7 - i % 8)) & 1;
    }
    p
}

// ------------------------------------------------------------------ helpers

fn idx(table: &[u8], c: u8) -> Option<u32> {
    table.iter().position(|&x| x == c).map(|p| p as u32)
}

fn is_digit(c: u8) -> bool {
    c.is_ascii_digit()
}

fn is_letter(c: u8) -> bool {
    c.is_ascii_uppercase()
}

fn is_grid4(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() == 4
        && (b'A'..=b'R').contains(&b[0])
        && (b'A'..=b'R').contains(&b[1])
        && is_digit(b[2])
        && is_digit(b[3])
        && w != "RR73"
}

fn is_grid6(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() == 6
        && is_grid4(&w[..4])
        && (b'A'..=b'X').contains(&b[4])
        && (b'A'..=b'X').contains(&b[5])
}

fn is_cq_token(s: &str) -> bool {
    s == "CQ" || s.starts_with("CQ ")
}

fn bracketed(w: &str) -> Option<&str> {
    w.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
}

/// Signal report "+dd" / "-dd" (no R).
fn parse_report(w: &str) -> Option<i32> {
    let b = w.as_bytes();
    if b.len() < 2
        || b.len() > 3
        || !(b[0] == b'+' || b[0] == b'-')
        || !b[1..].iter().all(|&c| is_digit(c))
    {
        return None;
    }
    w.parse::<i32>().ok()
}

fn fmt_report(r: i32) -> String {
    if r < 0 {
        format!("-{:02}", -r)
    } else {
        format!("+{r:02}")
    }
}

/// The 6-character standard-call layout ("AB0XYZ", right-padded; one
/// leading blank for a 1-character prefix), or None.
fn std_layout(call: &str) -> Option<[u8; 6]> {
    let mut c = call.as_bytes().to_vec();
    // 3DA0XYZ -> 3D0XYZ, 3XA0XYZ (Guinea) -> QA0XYZ
    if c.len() > 4 && c.len() <= 7 && c.starts_with(b"3DA0") {
        c = [b"3D0".as_slice(), &c[4..]].concat();
    } else if c.len() >= 3 && c.len() <= 7 && c.starts_with(b"3X") && is_letter(c[2]) {
        c = [b"Q".as_slice(), &c[2..]].concat();
    }
    let mut s = [b' '; 6];
    if c.len() >= 3 && is_digit(c[2]) && c.len() <= 6 {
        s[..c.len()].copy_from_slice(&c);
    } else if c.len() >= 2 && is_digit(c[1]) && c.len() <= 5 {
        s[1..1 + c.len()].copy_from_slice(&c);
    } else {
        return None;
    }
    // suffix: letters only, no gaps; prefix must contain a letter or digit
    let suf = &s[3..];
    let n = suf.iter().take_while(|&&x| x != b' ').count();
    if suf[n..].iter().any(|&x| x != b' ') || !suf[..n].iter().all(|&x| is_letter(x)) {
        return None;
    }
    if idx(A1, s[0]).is_none() || idx(A2, s[1]).is_none() || idx(A3, s[2]).is_none() {
        return None;
    }
    Some(s)
}

/// True if `call` (no /R, /P) packs as a standard 28-bit callsign.
pub fn is_standard_call(call: &str) -> bool {
    std_layout(call).is_some()
}

fn pack_basecall(call: &str) -> Option<u32> {
    let s = std_layout(call)?;
    let mut n = idx(A1, s[0])?;
    n = n * 36 + idx(A2, s[1])?;
    n = n * 10 + idx(A3, s[2])?;
    n = n * 27 + idx(A4, s[3])?;
    n = n * 27 + idx(A4, s[4])?;
    n = n * 27 + idx(A4, s[5])?;
    Some(n)
}

/// "CQ" modifier: 3 digits or 1-4 letters -> c28 value.
fn cq_modifier(w: &str) -> Option<u32> {
    let b = w.as_bytes();
    if b.len() == 3 && b.iter().all(|&c| is_digit(c)) {
        return Some(3 + w.parse::<u32>().ok()?);
    }
    if !b.is_empty() && b.len() <= 4 && b.iter().all(|&c| is_letter(c)) {
        let mut m = 0u32;
        for &c in b {
            m = m * 27 + (c - b'A' + 1) as u32;
        }
        return Some(1003 + m);
    }
    None
}

/// c28 + r1/p1 suffix flag for a word (callsign, token, <hashed call>).
/// Returns (n28, suffix bit, suffix kind 'R'/'P'/' ').
fn pack28(w: &str, hashes: &mut CallHashes) -> Option<(u32, u8, u8)> {
    match w {
        "DE" => return Some((0, 0, b' ')),
        "QRZ" => return Some((1, 0, b' ')),
        "CQ" => return Some((2, 0, b' ')),
        _ => {}
    }
    if let Some(m) = w.strip_prefix("CQ ") {
        return cq_modifier(m).map(|v| (v, 0, b' '));
    }
    if let Some(inner) = bracketed(w) {
        let h = hash22(inner)?;
        hashes.insert(inner);
        return Some((NTOKENS + h, 0, b' '));
    }
    let (base, sfx) = if let Some(b) = w.strip_suffix("/R") {
        (b, b'R')
    } else if let Some(b) = w.strip_suffix("/P") {
        (b, b'P')
    } else {
        (w, b' ')
    };
    let n = pack_basecall(base)?;
    hashes.insert(w);
    Some((NTOKENS + MAX22 + n, (sfx != b' ') as u8, sfx))
}

/// c28 -> text. `sfx_bit` with i3 1 adds /R, with 2 /P.
fn unpack28(n28: u32, sfx_bit: u8, i3: u8, hashes: &mut CallHashes) -> Option<String> {
    if n28 < NTOKENS {
        return match n28 {
            0 => Some("DE".into()),
            1 => Some("QRZ".into()),
            2 => Some("CQ".into()),
            3..=1002 => Some(format!("CQ {:03}", n28 - 3)),
            1003..=532_443 => {
                let mut n = n28 - 1003;
                let mut s = [b' '; 4];
                for i in (0..4).rev() {
                    s[i] = A4[(n % 27) as usize];
                    n /= 27;
                }
                let t = std::str::from_utf8(&s).ok()?.trim();
                // letters must be contiguous
                if t.contains(' ') || t.is_empty() {
                    return None;
                }
                Some(format!("CQ {t}"))
            }
            _ => None,
        };
    }
    let n = n28 - NTOKENS;
    if n < MAX22 {
        return Some(hashes.show(n, 22));
    }
    let mut n = n - MAX22;
    let mut s = [b' '; 6];
    s[5] = A4[(n % 27) as usize];
    n /= 27;
    s[4] = A4[(n % 27) as usize];
    n /= 27;
    s[3] = A4[(n % 27) as usize];
    n /= 27;
    s[2] = A3[(n % 10) as usize];
    n /= 10;
    s[1] = A2[(n % 36) as usize];
    n /= 36;
    if n >= 37 {
        return None;
    }
    s[0] = A1[n as usize];
    let raw = std::str::from_utf8(&s).ok()?.trim().to_string();
    if raw.len() < 3 || raw.contains(' ') {
        return None;
    }
    let mut call = if let Some(rest) = raw.strip_prefix("3D0") {
        if rest.is_empty() {
            raw.clone()
        } else {
            format!("3DA0{rest}")
        }
    } else if raw.as_bytes()[0] == b'Q' && is_letter(raw.as_bytes()[1]) {
        format!("3X{}", &raw[1..])
    } else {
        raw
    };
    if sfx_bit != 0 {
        match i3 {
            1 => call.push_str("/R"),
            2 => call.push_str("/P"),
            _ => return None,
        }
    }
    hashes.insert(&call);
    Some(call)
}

fn pack58(call: &str) -> Option<u64> {
    let c = call.as_bytes();
    if c.len() < 3 || c.len() > 11 {
        return None;
    }
    // right-aligned in 11 characters: that is what WSJT-X transmits (the
    // example program published with the paper left-aligns; receivers
    // trim either way)
    let mut n = 0u64;
    for &ch in c {
        n = n * 38 + idx(C38, ch)? as u64;
    }
    Some(n)
}

fn unpack58(mut n: u64) -> Option<String> {
    let mut s = [b' '; 11];
    for i in (0..11).rev() {
        s[i] = C38[(n % 38) as usize];
        n /= 38;
    }
    let t = std::str::from_utf8(&s).ok()?.trim().to_string();
    if t.len() < 3 || t.contains(' ') {
        return None;
    }
    Some(t)
}

fn pack_grid4(g: &str) -> u32 {
    pack_grid4_unchecked(g.as_bytes())
}

fn pack_grid4_unchecked(b: &[u8]) -> u32 {
    (((b[0] - b'A') as u32 * 18 + (b[1] - b'A') as u32) * 10 + (b[2] - b'0') as u32) * 10
        + (b[3] - b'0') as u32
}

fn unpack_grid4(mut n: u32) -> String {
    let d3 = (n % 10) as u8;
    n /= 10;
    let d2 = (n % 10) as u8;
    n /= 10;
    let l1 = (n % 18) as u8;
    n /= 18;
    let l0 = n as u8;
    String::from_utf8(vec![b'A' + l0, b'A' + l1, b'0' + d2, b'0' + d3]).unwrap()
}

fn pack_grid6(g: &str) -> u32 {
    let b = g.as_bytes();
    pack_grid4(&g[..4]) * 24 * 24 + (b[4] - b'A') as u32 * 24 + (b[5] - b'A') as u32
}

fn unpack_grid6(n: u32) -> Option<String> {
    let g4 = n / 576;
    if g4 >= MAXGRID4 {
        return None;
    }
    let r = n % 576;
    let mut s = unpack_grid4(g4);
    s.push((b'A' + (r / 24) as u8) as char);
    s.push((b'A' + (r % 24) as u8) as char);
    Some(s)
}

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

// ------------------------------------------------------------------ pack

/// Normalises a message text: upper case, single blanks.
pub fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase()
}

/// Packs a message text into 77 bits, choosing the message type the way
/// WSJT-X does. Hashed callsigns used in the message are added to
/// `hashes`.
pub fn pack(text: &str, hashes: &mut CallHashes) -> Result<Payload, PackError> {
    let t = normalize(text);
    if t.is_empty() {
        return Err(PackError("empty message".into()));
    }
    let w: Vec<&str> = t.split(' ').collect();
    type Packer<'a> = &'a dyn Fn(&[&str], &mut CallHashes) -> Option<Payload>;
    let attempts: [Packer; 7] = [
        &pack_dxpedition,
        &pack_rtty,
        &pack_field_day,
        &pack_eu_vhf,
        &pack_standard,
        &pack_nonstandard,
        &pack_telemetry,
    ];
    for f in attempts {
        if let Some(p) = f(&w, hashes) {
            return Ok(p);
        }
    }
    pack_free_text(&t)
}

/// Free text (type 0.0): up to 13 characters of `0-9 A-Z +-./?` and blank.
pub fn pack_free_text(text: &str) -> Result<Payload, PackError> {
    let t = text.trim_end();
    if t.len() > 13 {
        return Err(PackError(format!(
            "free text longer than 13 characters: '{t}'"
        )));
    }
    // 71-bit number, as 72-bit big integer in u128
    // right-aligned in 13 characters, as free_text_to_f71 does
    let padded = format!("{t:>13}");
    let mut n: u128 = 0;
    for &c in padded.as_bytes() {
        let j = idx(F42, c).ok_or_else(|| {
            PackError(format!(
                "character '{}' not allowed in free text",
                c as char
            ))
        })?;
        n = n * 42 + j as u128;
    }
    let mut w = BitWriter::new();
    w.put((n >> 64) as u64, 7);
    w.put(n as u64, 64);
    w.put(0, 3);
    w.put(0, 3);
    Ok(w.finish())
}

/// Telemetry (type 0.5): up to 18 hex digits, at most 71 bits.
pub fn pack_telemetry_hex(hex: &str) -> Result<Payload, PackError> {
    let h = hex.trim().to_ascii_uppercase();
    if h.is_empty() || h.len() > 18 {
        return Err(PackError("telemetry needs 1..18 hex digits".into()));
    }
    let mut n: u128 = 0;
    for c in h.bytes() {
        n = (n << 4)
            | hex_digit(c)
                .ok_or_else(|| PackError(format!("'{}' is not a hex digit", c as char)))?
                as u128;
    }
    if n >> 71 != 0 {
        return Err(PackError(
            "telemetry exceeds 71 bits (first of 18 digits must be 0..7)".into(),
        ));
    }
    let mut w = BitWriter::new();
    w.put((n >> 64) as u64, 7);
    w.put(n as u64, 64);
    w.put(5, 3);
    w.put(0, 3);
    Ok(w.finish())
}

fn pack_telemetry(w: &[&str], _h: &mut CallHashes) -> Option<Payload> {
    // one word of hex digits, long enough not to be ordinary text
    if w.len() != 1 || w[0].len() < 8 || !w[0].bytes().all(|c| hex_digit(c).is_some()) {
        return None;
    }
    pack_telemetry_hex(w[0]).ok()
}

/// Standard messages (types 1 and 2).
fn pack_standard(w: &[&str], hashes: &mut CallHashes) -> Option<Payload> {
    let mut w: Vec<String> = w.iter().map(|s| s.to_string()).collect();
    // "CQ xxx CALL ..." with a modifier
    if w.len() >= 3 && w[0] == "CQ" && cq_modifier(&w[1]).is_some() && w[2] != "R" {
        let m = format!("CQ {}", w[1]);
        w.splice(0..2, [m]);
    }
    if w.len() < 2 || w.len() > 4 {
        return None;
    }
    let (ir, extra): (u8, Option<&str>) = match w.len() {
        2 => (0, None),
        3 => {
            if let Some(r) = w[2].strip_prefix('R') {
                if parse_report(r).is_some() {
                    (1, Some(r))
                } else {
                    (0, Some(w[2].as_str()))
                }
            } else {
                (0, Some(w[2].as_str()))
            }
        }
        _ => {
            if w[2] != "R" || !is_grid4(&w[3]) {
                return None;
            }
            (1, Some(w[3].as_str()))
        }
    };
    let g15: u32 = match extra {
        None => MAXGRID4 + 1,
        Some("RRR") => MAXGRID4 + 2,
        // WSJT-X sends RR73 as the (mid-ocean) locator RR73, not as the
        // reserved g15 value 32403 (both decode as RR73)
        Some("RR73") => pack_grid4_unchecked(b"RR73"),
        Some("73") => MAXGRID4 + 4,
        Some(g) if is_grid4(g) => pack_grid4(g),
        Some(r) => {
            let v = parse_report(r)?;
            MAXGRID4 + (v.clamp(-30, 99) + 35) as u32
        }
    };
    if ir == 1 && g15 > MAXGRID4 && g15 <= MAXGRID4 + 4 {
        return None;
    }
    let is_cq_like = |s: &str| s == "CQ" || s.starts_with("CQ ") || s == "QRZ" || s == "DE";
    // nonstandard (non-bracketed) calls need type 4
    for c in &w[..2] {
        if !is_cq_like(c) && bracketed(c).is_none() {
            let base = c
                .strip_suffix("/R")
                .or_else(|| c.strip_suffix("/P"))
                .unwrap_or(c);
            if !is_standard_call(base) {
                return None;
            }
        }
    }
    if bracketed(&w[1]).is_some() && bracketed(&w[0]).is_some() {
        return None;
    }
    // "<PJ4/K1ABC> W9XYZ" (no report) goes as type 4, like WSJT-X does
    if w.len() == 2 && (bracketed(&w[0]).is_some() || bracketed(&w[1]).is_some()) {
        return None;
    }
    if is_cq_like(&w[1]) {
        return None;
    }
    let (n28a, sa, ka) = pack28(&w[0], hashes)?;
    let (n28b, sb, kb) = pack28(&w[1], hashes)?;
    let i3 = if ka == b'P' || kb == b'P' {
        if ka == b'R' || kb == b'R' {
            return None;
        }
        2
    } else {
        1
    };
    let mut bw = BitWriter::new();
    bw.put(n28a as u64, 28);
    bw.put(sa as u64, 1);
    bw.put(n28b as u64, 28);
    bw.put(sb as u64, 1);
    bw.put(ir as u64, 1);
    bw.put(g15 as u64, 15);
    bw.put(i3, 3);
    Some(bw.finish())
}

/// Type 4: one nonstandard call sent in full, the other hashed.
fn pack_nonstandard(w: &[&str], hashes: &mut CallHashes) -> Option<Payload> {
    if w.len() == 2 && w[0] == "CQ" {
        if is_standard_call(w[1]) || bracketed(w[1]).is_some() {
            return None;
        }
        let n58 = pack58(w[1])?;
        hashes.insert(w[1]);
        let mut bw = BitWriter::new();
        // WSJT-X puts the call's own 12-bit hash into the unused h12 field
        bw.put((hash22(w[1])? >> 10) as u64, 12);
        bw.put(n58, 58);
        bw.put(0, 1);
        bw.put(0, 2);
        bw.put(1, 1);
        bw.put(4, 3);
        return Some(bw.finish());
    }
    if w.len() < 2 || w.len() > 3 {
        return None;
    }
    let nrpt = match w.get(2).copied() {
        None => 0,
        Some("RRR") => 1,
        Some("RR73") => 2,
        Some("73") => 3,
        _ => return None,
    };
    let (a, b) = (w[0], w[1]);
    // which one is hashed: the bracketed one, else the standard one
    let iflip = match (bracketed(a), bracketed(b)) {
        (Some(_), None) => 0,
        (None, Some(_)) => 1,
        (None, None) => {
            if is_standard_call(a) && !is_standard_call(b) {
                0
            } else if is_standard_call(b) && !is_standard_call(a) {
                1
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let (hashed, full) = if iflip == 0 { (a, b) } else { (b, a) };
    let hashed = bracketed(hashed).unwrap_or(hashed);
    let n12 = hash22(hashed)? >> 10;
    let n58 = pack58(full)?;
    hashes.insert(hashed);
    hashes.insert(full);
    let mut bw = BitWriter::new();
    bw.put(n12 as u64, 12);
    bw.put(n58, 58);
    bw.put(iflip, 1);
    bw.put(nrpt, 2);
    bw.put(0, 1);
    bw.put(4, 3);
    Some(bw.finish())
}

fn std28(w: &str, hashes: &mut CallHashes) -> Option<u32> {
    if !is_standard_call(w) {
        return None;
    }
    pack28(w, hashes).map(|x| x.0)
}

/// Type 0.1: "K1ABC RR73; W9XYZ <KH1/KH7Z> -08".
fn pack_dxpedition(w: &[&str], hashes: &mut CallHashes) -> Option<Payload> {
    if w.len() != 5 || w[1] != "RR73;" {
        return None;
    }
    let a = std28(w[0], hashes)?;
    let b = std28(w[2], hashes)?;
    let h = bracketed(w[3])?;
    let n10 = hash22(h)? >> 12;
    hashes.insert(h);
    let r = parse_report(w[4])?;
    let n5 = ((r.clamp(-30, 32) + 30 + 1) / 2) as u64;
    let mut bw = BitWriter::new();
    bw.put(a as u64, 28);
    bw.put(b as u64, 28);
    bw.put(n10 as u64, 10);
    bw.put(n5, 5);
    bw.put(1, 3);
    bw.put(0, 3);
    Some(bw.finish())
}

/// Types 0.3 / 0.4: "K1ABC W9XYZ 6A WI", "W9XYZ K1ABC R 17B EMA".
fn pack_field_day(w: &[&str], hashes: &mut CallHashes) -> Option<Payload> {
    let (ir, rest) = match w.len() {
        4 => (0, &w[2..]),
        5 if w[2] == "R" => (1, &w[3..]),
        _ => return None,
    };
    let class = rest[0].as_bytes();
    if class.len() < 2 || class.len() > 3 {
        return None;
    }
    let letter = *class.last()?;
    if !(b'A'..=b'F').contains(&letter) {
        return None;
    }
    let ntx: u32 = std::str::from_utf8(&class[..class.len() - 1])
        .ok()?
        .parse()
        .ok()?;
    if !(1..=32).contains(&ntx) {
        return None;
    }
    let isec = ARRL_SECTIONS.iter().position(|&s| s == rest[1])? as u64 + 1;
    let a = std28(w[0], hashes)?;
    let b = std28(w[1], hashes)?;
    let (n3, intx) = if ntx <= 16 {
        (3, ntx - 1)
    } else {
        (4, ntx - 17)
    };
    let mut bw = BitWriter::new();
    bw.put(a as u64, 28);
    bw.put(b as u64, 28);
    bw.put(ir, 1);
    bw.put(intx as u64, 4);
    bw.put((letter - b'A') as u64, 3);
    bw.put(isec, 7);
    bw.put(n3, 3);
    bw.put(0, 3);
    Some(bw.finish())
}

/// Type 3: "[TU;] K1ABC W9XYZ [R] 579 WI|0013".
fn pack_rtty(w: &[&str], hashes: &mut CallHashes) -> Option<Payload> {
    let (tu, w) = if w.first() == Some(&"TU;") {
        (1, &w[1..])
    } else {
        (0, w)
    };
    let (ir, rest) = match w.len() {
        4 => (0, &w[2..]),
        5 if w[2] == "R" => (1, &w[3..]),
        _ => return None,
    };
    let rst = rest[0].as_bytes();
    if rst.len() != 3 || rst[0] != b'5' || rst[2] != b'9' || !(b'2'..=b'9').contains(&rst[1]) {
        return None;
    }
    let r3 = (rst[1] - b'2') as u64;
    let ex = rest[1];
    let s13 = if let Some(p) = STATES_PROVINCES.iter().position(|&s| s == ex) {
        8001 + p as u64
    } else if !ex.is_empty() && ex.len() <= 4 && ex.bytes().all(is_digit) {
        let n: u64 = ex.parse().ok()?;
        if n > 7999 {
            return None;
        }
        n
    } else {
        return None;
    };
    let a = std28(w[0], hashes)?;
    let b = std28(w[1], hashes)?;
    let mut bw = BitWriter::new();
    bw.put(tu, 1);
    bw.put(a as u64, 28);
    bw.put(b as u64, 28);
    bw.put(ir, 1);
    bw.put(r3, 3);
    bw.put(s13, 13);
    bw.put(3, 3);
    Some(bw.finish())
}

/// Type 5: "<G4ABC> <PA9XYZ> [R] 570007 JO22DB".
fn pack_eu_vhf(w: &[&str], hashes: &mut CallHashes) -> Option<Payload> {
    let (ir, rest) = match w.len() {
        4 => (0, &w[2..]),
        5 if w[2] == "R" => (1, &w[3..]),
        _ => return None,
    };
    let a = bracketed(w[0])?;
    let b = bracketed(w[1])?;
    let ex = rest[0].as_bytes();
    if ex.len() != 6
        || !ex.iter().all(|&c| is_digit(c))
        || ex[0] != b'5'
        || !(b'2'..=b'9').contains(&ex[1])
    {
        return None;
    }
    let serial: u64 = rest[0][2..].parse().ok()?;
    if serial > 2047 || !is_grid6(rest[1]) {
        return None;
    }
    let h12 = hash22(a)? >> 10;
    let h22 = hash22(b)?;
    hashes.insert(a);
    hashes.insert(b);
    let mut bw = BitWriter::new();
    bw.put(h12 as u64, 12);
    bw.put(h22 as u64, 22);
    bw.put(ir, 1);
    bw.put((ex[1] - b'2') as u64, 3);
    bw.put(serial, 11);
    bw.put(pack_grid6(rest[1]) as u64, 25);
    bw.put(5, 3);
    Some(bw.finish())
}

// ------------------------------------------------------------------ unpack

/// Unpacks 77 bits. Returns None for reserved / invalid contents. Calls
/// sent in full are added to `hashes`, hashed ones are looked up there.
pub fn unpack(p: &Payload, hashes: &mut CallHashes) -> Option<Message> {
    let i3 = (p[74] << 2 | p[75] << 1 | p[76]) & 7;
    let n3 = (p[71] << 2 | p[72] << 1 | p[73]) & 7;
    let mut r = BitReader { bits: p, pos: 0 };
    let mut f = Fields {
        i3,
        n3: if i3 == 0 { n3 } else { 0 },
        ..Fields::default()
    };
    let text: String;
    match (i3, n3) {
        (0, 0) => {
            let hi = r.get(7) as u128;
            let lo = r.get(64) as u128;
            let mut n = (hi << 64) | lo;
            let mut s = [b' '; 13];
            for i in (0..13).rev() {
                s[i] = F42[(n % 42) as usize];
                n /= 42;
            }
            if n != 0 {
                return None;
            }
            let t = std::str::from_utf8(&s).ok()?.trim().to_string();
            f.kind = MessageKind::FreeText;
            f.text = Some(t.clone());
            text = t;
        }
        (0, 1) => {
            let a = unpack28(r.get(28) as u32, 0, 1, hashes)?;
            let b = unpack28(r.get(28) as u32, 0, 1, hashes)?;
            let h10 = r.get(10) as u32;
            let n5 = r.get(5) as i32;
            if is_cq_token(&a)
                || is_cq_token(&b)
                || a == "DE"
                || a == "QRZ"
                || b == "DE"
                || b == "QRZ"
            {
                return None;
            }
            let dx = hashes.show(h10, 10);
            let rpt = 2 * n5 - 30;
            text = format!("{a} RR73; {b} {dx} {}", fmt_report(rpt));
            f.kind = MessageKind::Dxpedition;
            f.call_to = Some(a);
            f.ack = Some("RR73".into());
            f.call_to2 = Some(b);
            f.call_de = Some(dx);
            f.report = Some(rpt);
        }
        (0, 3) | (0, 4) => {
            let a = unpack28(r.get(28) as u32, 0, 1, hashes)?;
            let b = unpack28(r.get(28) as u32, 0, 1, hashes)?;
            let ir = r.get(1) != 0;
            let intx = r.get(4) as u32;
            let class = r.get(3) as u8;
            let isec = r.get(7) as usize;
            if class > 5 || isec < 1 || isec > ARRL_SECTIONS.len() || is_cq_token(&a) {
                return None;
            }
            let ntx = intx + if n3 == 3 { 1 } else { 17 };
            let ex = format!(
                "{ntx}{} {}",
                (b'A' + class) as char,
                ARRL_SECTIONS[isec - 1]
            );
            text = format!("{a} {b} {}{ex}", if ir { "R " } else { "" });
            f.kind = MessageKind::FieldDay;
            f.call_to = Some(a);
            f.call_de = Some(b);
            f.roger = ir;
            f.exchange = Some(ex);
        }
        (0, 5) => {
            let hi = r.get(7);
            let lo = r.get(64);
            let s = format!("{hi:02X}{lo:016X}");
            let t = s.trim_start_matches('0');
            let t = if t.is_empty() { "0" } else { t }.to_string();
            f.kind = MessageKind::Telemetry;
            f.text = Some(t.clone());
            text = t;
        }
        (1, _) | (2, _) => {
            let n28a = r.get(28) as u32;
            let sa = r.get(1) as u8;
            let n28b = r.get(28) as u32;
            let sb = r.get(1) as u8;
            let ir = r.get(1) != 0;
            let g15 = r.get(15) as u32;
            let a = unpack28(n28a, sa, i3, hashes)?;
            let b = unpack28(n28b, sb, i3, hashes)?;
            if is_cq_token(&b) || b == "QRZ" || b == "DE" {
                return None;
            }
            if (is_cq_token(&a) || a == "QRZ") && n28a < 3 && sa != 0 {
                return None;
            }
            let mut s = format!("{a} {b}");
            if g15 < MAXGRID4 && g15 == pack_grid4_unchecked(b"RR73") && !ir {
                f.ack = Some("RR73".into());
                s.push_str(" RR73");
            } else if g15 < MAXGRID4 {
                let g = unpack_grid4(g15);
                s.push_str(if ir { " R " } else { " " });
                s.push_str(&g);
                f.grid = Some(g);
            } else {
                let irpt = g15 - MAXGRID4;
                match irpt {
                    1 => {}
                    2 => f.ack = Some("RRR".into()),
                    3 => f.ack = Some("RR73".into()),
                    4 => f.ack = Some("73".into()),
                    5..=134 => {
                        let v = irpt as i32 - 35;
                        s.push(' ');
                        if ir {
                            s.push('R');
                        }
                        s.push_str(&fmt_report(v));
                        f.report = Some(v);
                    }
                    _ => return None,
                }
                if let Some(a) = &f.ack {
                    if ir {
                        return None;
                    }
                    s.push(' ');
                    s.push_str(a);
                }
                if ir && irpt == 1 {
                    return None;
                }
            }
            f.kind = MessageKind::Standard;
            f.call_to = Some(a);
            f.call_de = Some(b);
            f.roger = ir;
            text = s;
        }
        (3, _) => {
            let tu = r.get(1) != 0;
            let a = unpack28(r.get(28) as u32, 0, 1, hashes)?;
            let b = unpack28(r.get(28) as u32, 0, 1, hashes)?;
            let ir = r.get(1) != 0;
            let r3 = r.get(3) as u32;
            let s13 = r.get(13) as u32;
            if is_cq_token(&a) || is_cq_token(&b) {
                return None;
            }
            let rst = 529 + 10 * r3;
            let ex = if s13 > 8000 {
                STATES_PROVINCES.get(s13 as usize - 8001)?.to_string()
            } else if s13 <= 7999 {
                format!("{s13:04}")
            } else {
                return None;
            };
            text = format!(
                "{}{a} {b} {}{rst} {ex}",
                if tu { "TU; " } else { "" },
                if ir { "R " } else { "" }
            );
            f.kind = MessageKind::RttyRoundup;
            f.tu = tu;
            f.call_to = Some(a);
            f.call_de = Some(b);
            f.roger = ir;
            f.report = Some(rst as i32);
            f.exchange = Some(ex);
        }
        (4, _) => {
            let n12 = r.get(12) as u32;
            let n58 = r.get(58);
            let iflip = r.get(1) != 0;
            let nrpt = r.get(2) as u32;
            let icq = r.get(1) != 0;
            let full = unpack58(n58)?;
            hashes.insert(&full);
            f.kind = MessageKind::NonStandard;
            if icq {
                text = format!("CQ {full}");
                f.call_to = Some("CQ".into());
                f.call_de = Some(full);
            } else {
                let h = hashes.show(n12, 12);
                let (a, b) = if iflip { (full, h) } else { (h, full) };
                let mut s = format!("{a} {b}");
                let ack = match nrpt {
                    1 => Some("RRR"),
                    2 => Some("RR73"),
                    3 => Some("73"),
                    _ => None,
                };
                if let Some(k) = ack {
                    s.push(' ');
                    s.push_str(k);
                    f.ack = Some(k.into());
                }
                f.call_to = Some(a);
                f.call_de = Some(b);
                text = s;
            }
        }
        (5, _) => {
            let h12 = r.get(12) as u32;
            let h22 = r.get(22) as u32;
            let ir = r.get(1) != 0;
            let r3 = r.get(3) as u32;
            let serial = r.get(11) as u32;
            let g6 = unpack_grid6(r.get(25) as u32)?;
            let a = hashes.show(h12, 12);
            let b = hashes.show(h22, 22);
            let ex = format!("{}{serial:04}", 52 + r3);
            text = format!("{a} {b} {}{ex} {g6}", if ir { "R " } else { "" });
            f.kind = MessageKind::EuVhf;
            f.call_to = Some(a);
            f.call_de = Some(b);
            f.roger = ir;
            f.report = Some(52 + r3 as i32);
            f.exchange = Some(format!("{serial:04}"));
            f.grid = Some(g6);
        }
        _ => {
            f.kind = MessageKind::Unknown;
            return None;
        }
    }
    Some(Message { text, fields: f })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits_str(p: &Payload) -> String {
        p.iter().map(|b| (b'0' + b) as char).collect()
    }

    fn get(p: &Payload, a: usize, n: usize) -> u64 {
        p[a..a + n].iter().fold(0u64, |v, &b| (v << 1) | b as u64)
    }

    #[test]
    fn reference_values() {
        // std_call_to_c28 / hashcodes / grid4_to_g15 conventions (QEX paper)
        let mut h = CallHashes::default();
        let p = pack("CQ K1ABC FN42", &mut h).unwrap();
        assert_eq!(get(&p, 0, 28), 2);
        let k1abc = NTOKENS as u64
            + MAX22 as u64
            + 10 * 27 * 27 * 27 * 20 // ' ' in a1 (0), 'K' in a2 (20)
            + 27 * 27 * 27 // '1'
            + 27 * 27 // 'A'
            + 27 * 2
            + 3;
        assert_eq!(get(&p, 29, 28), k1abc);
        assert_eq!(get(&p, 59, 15), ((5 * 18 + 13) * 10 + 4) * 10 + 2);
        assert_eq!(get(&p, 74, 3), 1);
        // CQ modifiers (Table 7)
        assert_eq!(cq_modifier("000"), Some(3));
        assert_eq!(cq_modifier("999"), Some(1002));
        assert_eq!(cq_modifier("A"), Some(1004));
        assert_eq!(cq_modifier("ZZZZ"), Some(532_443));
        assert_eq!(cq_modifier("AA"), Some(1031));
        assert_eq!(cq_modifier("AAA"), Some(1760));
        assert_eq!(cq_modifier("AAAA"), Some(21443));
        // FT4 scrambling sequence text from the paper equals the table
        let s = "0100101001011110100010011011010010110000100010100111100101010101101111100010100";
        let bytes = crate::constants::FT4_XOR;
        let mut t = String::new();
        for b in bytes {
            t.push_str(&format!("{b:08b}"));
        }
        assert_eq!(&t[..77], &s[..77]);
        let _ = bits_str(&p);
    }

    #[test]
    fn free_text_reference() {
        // free_text_to_f71 "TNX BOB 73 GL": the 71 bits are the base-42 number
        let p = pack_free_text("TNX BOB 73 GL").unwrap();
        let mut n: u128 = 0;
        for c in "TNX BOB 73 GL".bytes() {
            n = n * 42 + idx(F42, c).unwrap() as u128;
        }
        let got = (get(&p, 0, 7) as u128) << 64 | get(&p, 7, 64) as u128;
        assert_eq!(got, n);
    }
}
