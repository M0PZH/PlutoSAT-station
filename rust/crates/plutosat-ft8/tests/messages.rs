//! Message packing round trips over all message types, with the example
//! messages of the QEX paper "The FT4 and FT8 Communication Protocols"
//! (Table 1) and the usual QSO sequences of the WSJT-X user guide.
use plutosat_ft8::message::{hash22, normalize, pack, unpack, CallHashes, MessageKind};

/// (message, i3, n3 (for i3 = 0), kind, expected text after unpacking or
/// "" for identical)
const CASES: &[(&str, u8, u8, MessageKind, &str)] = &[
    // QEX paper, Table 1
    ("TNX BOB 73 GL", 0, 0, MessageKind::FreeText, ""),
    (
        "K1ABC RR73; W9XYZ <KH1/KH7Z> -08",
        0,
        1,
        MessageKind::Dxpedition,
        "",
    ),
    ("K1ABC W9XYZ 6A WI", 0, 3, MessageKind::FieldDay, ""),
    ("W9XYZ K1ABC R 17B EMA", 0, 4, MessageKind::FieldDay, ""),
    ("123456789ABCDEF012", 0, 5, MessageKind::Telemetry, ""),
    ("K1ABC/R W9XYZ/R R EN37", 1, 0, MessageKind::Standard, ""),
    ("G4ABC/P PA9XYZ JO22", 2, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ 579 WI", 3, 0, MessageKind::RttyRoundup, ""),
    ("<W9XYZ> PJ4/K1ABC RRR", 4, 0, MessageKind::NonStandard, ""),
    (
        "<G4ABC> <PA9XYZ> R 570007 JO22DB",
        5,
        0,
        MessageKind::EuVhf,
        "",
    ),
    // a standard QSO
    ("CQ K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ EN37", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC -11", 1, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ R-09", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC RRR", 1, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ 73", 1, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ RR73", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC +05", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC R+00", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC +30", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC -30", 1, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ", 1, 0, MessageKind::Standard, ""),
    ("K1ABC W9XYZ R FN42", 1, 0, MessageKind::Standard, ""),
    // CQ variants and tokens
    ("CQ DX K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("CQ FD K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("CQ TEST K1ABC/R FN42", 1, 0, MessageKind::Standard, ""),
    ("CQ POTA W9XYZ EN37", 1, 0, MessageKind::Standard, ""),
    ("CQ 290 K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("CQ A K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("QRZ K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("DE K1ABC FN42", 1, 0, MessageKind::Standard, ""),
    ("CQ K1ABC", 1, 0, MessageKind::Standard, ""),
    // rover / portable
    ("K1ABC/R W9XYZ EN37", 1, 0, MessageKind::Standard, ""),
    ("W9XYZ K1ABC/R R FN42", 1, 0, MessageKind::Standard, ""),
    ("K1ABC/R W9XYZ RR73", 1, 0, MessageKind::Standard, ""),
    ("CQ G4ABC/P IO91", 2, 0, MessageKind::Standard, ""),
    ("PA9XYZ G4ABC/P RR73", 2, 0, MessageKind::Standard, ""),
    // special prefixes and short calls
    ("CQ 3DA0XYZ KG53", 1, 0, MessageKind::Standard, ""),
    ("CQ 3XA0XYZ IJ69", 1, 0, MessageKind::Standard, ""),
    ("K1ABC 7A1B JO21", 1, 0, MessageKind::Standard, ""),
    ("CQ K1A FN42", 1, 0, MessageKind::Standard, ""),
    ("CQ 9A9A JN75", 1, 0, MessageKind::Standard, ""),
    // nonstandard calls (user guide sequence)
    ("CQ PJ4/K1ABC", 4, 0, MessageKind::NonStandard, ""),
    ("<PJ4/K1ABC> W9XYZ", 4, 0, MessageKind::NonStandard, ""),
    ("W9XYZ <PJ4/K1ABC> -11", 1, 0, MessageKind::Standard, ""),
    ("<PJ4/K1ABC> W9XYZ R-09", 1, 0, MessageKind::Standard, ""),
    ("PJ4/K1ABC <W9XYZ> 73", 4, 0, MessageKind::NonStandard, ""),
    ("<W9XYZ> PJ4/K1ABC RR73", 4, 0, MessageKind::NonStandard, ""),
    ("CQ YW18FIFA", 4, 0, MessageKind::NonStandard, ""),
    ("CQ W9XYZ/VE4", 4, 0, MessageKind::NonStandard, ""),
    // ARRL RTTY Roundup
    ("W9XYZ K1ABC R 589 MA", 3, 0, MessageKind::RttyRoundup, ""),
    ("K1ABC KA0DEF 559 MO", 3, 0, MessageKind::RttyRoundup, ""),
    (
        "TU; KA0DEF K1ABC R 569 MA",
        3,
        0,
        MessageKind::RttyRoundup,
        "",
    ),
    ("KA1ABC G3AAA 529 0013", 3, 0, MessageKind::RttyRoundup, ""),
    (
        "TU; G3AAA K1ABC R 559 MA",
        3,
        0,
        MessageKind::RttyRoundup,
        "",
    ),
    ("K1ABC W9XYZ 599 NWT", 3, 0, MessageKind::RttyRoundup, ""),
    // Field Day
    ("K1ABC W9XYZ 32A EMA", 0, 4, MessageKind::FieldDay, ""),
    ("K1ABC W9XYZ 1F DX", 0, 3, MessageKind::FieldDay, ""),
    ("W9XYZ K1ABC R 16E WWA", 0, 3, MessageKind::FieldDay, ""),
    // EU VHF
    (
        "<PA9XYZ> <G4ABC/P> 590001 IO91NP",
        5,
        0,
        MessageKind::EuVhf,
        "",
    ),
    (
        "<G4ABC/P> <PA9XYZ> R 522047 JO22DB",
        5,
        0,
        MessageKind::EuVhf,
        "",
    ),
    // DXpedition
    (
        "W9XYZ RR73; K1ABC <KH1/KH7Z> +32",
        0,
        1,
        MessageKind::Dxpedition,
        "",
    ),
    (
        "W9XYZ RR73; K1ABC <KH1/KH7Z> -30",
        0,
        1,
        MessageKind::Dxpedition,
        "",
    ),
    // telemetry (leading zeros are not printed)
    (
        "0123456789ABCDEF01",
        0,
        5,
        MessageKind::Telemetry,
        "123456789ABCDEF01",
    ),
    ("7FFFFFFFFFFFFFFFFF", 0, 5, MessageKind::Telemetry, ""),
    // free text
    ("HELLO WORLD", 0, 0, MessageKind::FreeText, ""),
    ("A/B-C.D?E+F 1", 0, 0, MessageKind::FreeText, ""),
    ("73 GL", 0, 0, MessageKind::FreeText, ""),
    ("tnx  fer   qso", 0, 0, MessageKind::FreeText, "TNX FER QSO"),
];

#[test]
fn round_trips() {
    for &(msg, i3, n3, kind, want) in CASES {
        let mut h = CallHashes::default();
        let p = pack(msg, &mut h).unwrap_or_else(|e| panic!("pack '{msg}': {e}"));
        let got_i3 = p[74] << 2 | p[75] << 1 | p[76];
        let got_n3 = p[71] << 2 | p[72] << 1 | p[73];
        assert_eq!(got_i3, i3, "i3 of '{msg}'");
        if i3 == 0 {
            assert_eq!(got_n3, n3, "n3 of '{msg}'");
        }
        let m = unpack(&p, &mut h).unwrap_or_else(|| panic!("unpack '{msg}'"));
        let want = if want.is_empty() {
            normalize(msg)
        } else {
            want.to_string()
        };
        assert_eq!(m.text, want, "round trip of '{msg}'");
        assert_eq!(m.fields.kind, kind, "kind of '{msg}'");
        // packing the printed text again gives the same bits
        let p2 = pack(&m.text, &mut h).unwrap();
        assert_eq!(p, p2, "re-pack of '{msg}'");
    }
}

#[test]
fn fields() {
    let mut h = CallHashes::default();
    let m = unpack(&pack("W9XYZ K1ABC R-09", &mut h).unwrap(), &mut h).unwrap();
    assert_eq!(m.fields.call_to.as_deref(), Some("W9XYZ"));
    assert_eq!(m.fields.call_de.as_deref(), Some("K1ABC"));
    assert_eq!(m.fields.report, Some(-9));
    assert!(m.fields.roger);
    let m = unpack(&pack("CQ DX K1ABC FN42", &mut h).unwrap(), &mut h).unwrap();
    assert!(m.fields.is_cq());
    assert_eq!(m.fields.call_to.as_deref(), Some("CQ DX"));
    assert_eq!(m.fields.grid.as_deref(), Some("FN42"));
    let m = unpack(&pack("K1ABC W9XYZ RR73", &mut h).unwrap(), &mut h).unwrap();
    assert_eq!(m.fields.ack.as_deref(), Some("RR73"));
    assert_eq!(m.fields.grid, None);
    let m = unpack(
        &pack("K1ABC RR73; W9XYZ <KH1/KH7Z> -08", &mut h).unwrap(),
        &mut h,
    )
    .unwrap();
    assert_eq!(m.fields.call_to2.as_deref(), Some("W9XYZ"));
    assert_eq!(m.fields.call_de.as_deref(), Some("<KH1/KH7Z>"));
    assert_eq!(m.fields.report, Some(-8));
}

#[test]
fn hashes_resolve_only_when_known() {
    let mut tx = CallHashes::default();
    let p = pack("<W9XYZ> PJ4/K1ABC RRR", &mut tx).unwrap();
    // a receiver that has never seen W9XYZ
    let mut rx = CallHashes::default();
    assert_eq!(unpack(&p, &mut rx).unwrap().text, "<...> PJ4/K1ABC RRR");
    // ... but learnt PJ4/K1ABC from the full call
    let p2 = pack("W9XYZ <PJ4/K1ABC> -11", &mut tx).unwrap();
    assert_eq!(unpack(&p2, &mut rx).unwrap().text, "W9XYZ <PJ4/K1ABC> -11");
    // after hearing W9XYZ in full, its hash resolves
    rx.insert("W9XYZ");
    assert_eq!(unpack(&p, &mut rx).unwrap().text, "<W9XYZ> PJ4/K1ABC RRR");
    // hashcodes.f90 convention: 22-bit hash, 12 and 10 bits are its top bits
    let h = hash22("PJ4/K1ABC").unwrap();
    assert!(h < 1 << 22);
    assert_eq!(rx.lookup(h >> 10, 12), Some("PJ4/K1ABC"));
    assert_eq!(rx.lookup(h >> 12, 10), Some("PJ4/K1ABC"));
}

#[test]
fn rejects_bad_input() {
    let mut h = CallHashes::default();
    assert!(pack("THIS TEXT IS FAR TOO LONG FOR FT8", &mut h).is_err());
    assert!(pack("HELLO@WORLD", &mut h).is_err());
    assert!(pack("", &mut h).is_err());
}

#[test]
fn random_standard_messages() {
    // many random calls / grids / reports
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let a36 = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for _ in 0..2000 {
        let call = |r: &mut dyn FnMut(u64) -> u64| {
            let mut s = String::new();
            let pl = 1 + r(2) as usize;
            for i in 0..pl {
                // the first prefix character must be a letter for 1-char prefixes
                let c = if i == 0 {
                    b'A' + r(26) as u8
                } else {
                    a36[r(36) as usize]
                };
                s.push(c as char);
            }
            s.push((b'0' + r(10) as u8) as char);
            for _ in 0..1 + r(3) {
                s.push((b'A' + r(26) as u8) as char);
            }
            s
        };
        let a = call(&mut rnd);
        let b = call(&mut rnd);
        let extra = match rnd(4) {
            0 => format!(
                "{}{}{}{}",
                (b'A' + rnd(18) as u8) as char,
                (b'A' + rnd(18) as u8) as char,
                rnd(10),
                rnd(10)
            ),
            1 => format!("{}{:02}", if rnd(2) == 0 { "-" } else { "+" }, rnd(31)),
            2 => format!("R-{:02}", 1 + rnd(30)),
            _ => ["RRR", "RR73", "73"][rnd(3) as usize].to_string(),
        };
        let msg = format!("{a} {b} {extra}");
        if msg.starts_with('Q') || msg.contains(" Q") || extra == "+00" || extra == "-00" {
            continue; // Q.. prints as 3X.. (Guinea work-around); +/-00 prints as +00
        }
        let mut h = CallHashes::default();
        let p = pack(&msg, &mut h).unwrap_or_else(|e| panic!("{msg}: {e}"));
        let m = unpack(&p, &mut h).unwrap_or_else(|| panic!("unpack {msg}"));
        assert_eq!(m.text, msg);
    }
}
