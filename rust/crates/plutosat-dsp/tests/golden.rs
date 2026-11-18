//! Golden tests: run the C tools and Python models of the main PlutoSAT
//! repository on the host and compare with this crate, bit for bit.
//!
//! The repository is found at `$PLUTOSAT_FW`, or four levels up from this
//! crate (station/rust/crates/plutosat-dsp in the main repo). The C
//! references are built with `$CC` (default gcc) into Cargo's
//! CARGO_TARGET_TMPDIR, never into the source directories. Python is
//! `$PLUTOSAT_PYTHON`, default `<repo>/dvbs2/.venv/bin/python` (numpy; the
//! gr-dtv test needs gnuradio). A test whose reference is missing prints
//! "SKIP" and passes, unless `PLUTOSAT_GOLDEN_REQUIRED=1`.

use plutosat_dsp::bbframe::{BbDeframer, BbFramer};
use plutosat_dsp::dvbs2::rx::{self, AdcRate, BerMeter, RxParams, RxStatus, StatusRegs};
use plutosat_dsp::dvbs2::{gold_init, tx};
use plutosat_dsp::modcod::{Modcod, RATES};
use plutosat_dsp::nbiq::{self, DesignOptions, NbiqLimits};
use plutosat_dsp::ts_prbs::{self, Checker};
use plutosat_dsp::TS_LEN;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

// ------------------------------------------------------------------ environment

fn fw_root() -> Option<PathBuf> {
    let p = std::env::var_os("PLUTOSAT_FW")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.."));
    p.join("dvbs2/sw/bbframe.c").exists().then(|| p.canonicalize().unwrap())
}

fn skip(what: &str) {
    if std::env::var("PLUTOSAT_GOLDEN_REQUIRED").as_deref() == Ok("1") {
        panic!("reference not available: {what}");
    }
    eprintln!("SKIP: {what}");
}

fn python() -> Option<PathBuf> {
    let p = std::env::var_os("PLUTOSAT_PYTHON")
        .map(PathBuf::from)
        .or_else(|| fw_root().map(|r| r.join("dvbs2/.venv/bin/python")))?;
    p.exists().then_some(p)
}

fn tmpdir() -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plutosat-dsp-golden");
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Build a C tool once per test process (tests run in parallel threads).
/// None (the test skips) only when a source file or the compiler is
/// missing; a compile error of present sources fails the test: a harness
/// that no longer builds against the C tree must not pass silently.
fn build(name: &str, srcs: &[PathBuf], extra: &[&str]) -> Option<PathBuf> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let exe = tmpdir().join(name);
    static BUILT: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    let built = BUILT.get_or_init(|| Mutex::new(Vec::new()));
    if built.lock().unwrap().iter().any(|n| n == name) {
        return Some(exe);
    }
    if let Some(m) = srcs.iter().find(|s| !s.exists()) {
        eprintln!("{name}: {} missing", m.display());
        return None;
    }
    let cc = std::env::var("CC").unwrap_or_else(|_| "gcc".into());
    let mut cmd = Command::new(&cc);
    cmd.args(["-O2", "-std=gnu11", "-o"]).arg(&exe).args(srcs).args(extra).arg("-lm");
    match cmd.output() {
        Ok(o) if o.status.success() => {
            built.lock().unwrap().push(name.to_string());
            Some(exe)
        }
        Ok(o) => panic!("{name}: {cc} failed on {srcs:?}:\n{}", String::from_utf8_lossy(&o.stderr)),
        Err(e) => {
            eprintln!("{name}: cannot run {cc}: {e}");
            None
        }
    }
}

fn write_tmp(name: &str, content: &str) -> PathBuf {
    let p = tmpdir().join(name);
    std::fs::write(&p, content).unwrap();
    p
}

struct Out {
    stdout: Vec<u8>,
    stderr: String,
}

fn run(exe: &Path, args: &[&str], input: &[u8]) -> Out {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn reference");
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let o = child.wait_with_output().unwrap();
    w.join().unwrap();
    assert!(o.status.success() || exe.ends_with("ts-prbs"), "{exe:?} {args:?} failed: {}", String::from_utf8_lossy(&o.stderr));
    Out { stdout: o.stdout, stderr: String::from_utf8_lossy(&o.stderr).into_owned() }
}

fn py(args: &[&str]) -> Option<String> {
    let root = fw_root()?;
    let p = python()?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/ref.py");
    let o = Command::new(p).arg(script).arg(&root).args(args).output().ok()?;
    if !o.status.success() {
        eprintln!("ref.py {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        return None;
    }
    Some(String::from_utf8(o.stdout).unwrap())
}

fn ints(s: &str) -> Vec<i64> {
    s.split_whitespace().map(|v| v.parse().unwrap()).collect()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn random_ts(rng: &mut Rng, n: usize) -> Vec<u8> {
    let mut v = rng.bytes(n * TS_LEN);
    for k in 0..n {
        v[k * TS_LEN] = 0x47;
    }
    v
}

// ------------------------------------------------------------------ DVB-S2 TX

fn tx_tool() -> Option<PathBuf> {
    let sw = fw_root()?.join("dvbs2/sw");
    build("dvbs2-tx", &[sw.join("dvbs2_tx.c"), sw.join("bbframe.c")], &[])
}

/// `dvbs2-tx --dump-coefs` with `args` (exit code, stdout, stderr) vs
/// TxParams::setup: the same output, or the same refusal.
fn tx_compare(exe: &Path, args: &[String], p: &tx::TxParams) -> bool {
    let o = Command::new(exe).args(args).output().unwrap();
    let (out, err) = (String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap());
    match p.setup() {
        Ok(s) => {
            assert!(o.status.success(), "{args:?}: C refuses ({}) but we accept", err.trim());
            assert_eq!(s.dump_coefs(), out, "{args:?}");
            true
        }
        Err(e) => {
            assert_eq!(o.status.code(), Some(2), "{args:?}: we refuse ({}) but C accepts", e.0);
            assert_eq!(err.trim(), e.0, "{args:?}");
            false
        }
    }
}

#[test]
fn tx_dump_coefs_vs_dvbs2_tx_c() {
    let Some(exe) = tx_tool() else { return skip("dvbs2-tx") };
    let mut n = 0;
    let mut ok = 0;
    // every samples-per-symbol 1..2100 at 12 MS/s (RRC alone, RRC x CIC, unsupported)
    for sps in 1..=2100u32 {
        let ro = ["0.35", "0.25", "0.20"][sps as usize % 3];
        let gold = [0u32, 1, 7, 1000, 131071, 262142][sps as usize % 6];
        let off = [0.0, -1.5e6, 123456.789, 5.99e6][sps as usize % 4];
        let sr = 12e6 / sps as f64;
        let args: Vec<String> =
            ["--dump-coefs", "-s", &format!("{sr:?}"), "-r", ro, "-g", &gold.to_string(), "-o", &format!("{off:?}")].iter().map(|s| s.to_string()).collect();
        let p = tx::TxParams { sym_rate: sr, rolloff: ro.parse().unwrap(), gold, offset_hz: off, ..Default::default() };
        ok += tx_compare(&exe, &args, &p) as u32;
        n += 1;
    }
    // the 100 ppm rule, other DAC rates, Gold out of range
    for (sr, fs) in [(33333.0, 12e6), (33000.0, 12e6), (32967.0, 12e6), (66667.0, 12e6), (65934.0, 12e6), (333000.0, 12e6), (333300.0, 12e6),
                     (125e3, 12e6), (500e3, 30.72e6), (480e3, 30.72e6), (1e6, 61.44e6), (2e6, 12e6), (5e6, 12e6), (6e6, 12e6), (7e6, 12e6)] {
        for gold in [0u32, 262143] {
            let args: Vec<String> = ["--dump-coefs", "-s", &format!("{sr:?}"), "-F", &format!("{fs:?}"), "-g", &gold.to_string()].iter().map(|s| s.to_string()).collect();
            let p = tx::TxParams { sym_rate: sr, fs, gold, ..Default::default() };
            ok += tx_compare(&exe, &args, &p) as u32;
            n += 1;
        }
    }
    eprintln!("dvbs2-tx --dump-coefs: {n} option sets identical (output or error message), {ok} supported");
}

#[test]
fn tx_vs_txmodel_py() {
    let mut cfg = Vec::new();
    for sps in [2usize, 3, 4, 8, 12, 16, 24, 25, 48, 64, 66, 96, 128, 180, 182, 360, 364, 2048] {
        for ro in [0.35, 0.25, 0.2] {
            cfg.push((sps, ro));
        }
    }
    let golds = [0u32, 1, 7, 1000, 131071, 262142];
    let a = format!("[{}]", cfg.iter().map(|(s, r)| format!("[{s},{r}]")).collect::<Vec<_>>().join(","));
    let g = format!("{golds:?}");
    let Some(out) = py(&["txmodel", &a, &g]) else { return skip("txmodel.py") };
    let mut lines = out.lines();
    let mut ties = 0;
    for &(sps, ro) in &cfg {
        let l = lines.next().unwrap();
        let py = ints(l.strip_prefix("cfg ").unwrap());
        let (p, r) = tx::tx_split(sps as u32).unwrap();
        assert_eq!(&py[..3], &[p as i64, r as i64, tx::cic_shift_for(r) as i64], "tx_config({sps})");
        let py = py[3..].to_vec();
        let ours: Vec<i64> = tx::rrc_coefs(p as usize, r, ro).iter().map(|&c| c as i64).collect();
        assert_eq!(py.len(), ours.len());
        // the model rounds half to even, the C tool half away from zero
        for (a, b) in py.iter().zip(&ours) {
            if a != b {
                assert_eq!((a - b).abs(), 1);
                ties += 1;
            }
        }
    }
    assert_eq!(ties, 0, "rounding ties between txmodel.py and dvbs2_tx.c");
    for &gc in &golds {
        let l = lines.next().unwrap();
        let v = ints(l.strip_prefix("gold ").unwrap());
        let (a, b) = gold_init(gc);
        assert_eq!(v, vec![a as i64, b as i64]);
    }
    for r in RATES {
        let l = lines.next().unwrap();
        let f: Vec<&str> = l.split_whitespace().collect();
        assert_eq!(f[1], r.rate);
        assert_eq!(ints(&f[2..].join(" ")), vec![r.kbch as i64, r.kldpc as i64, r.bch_t as i64, r.q as i64]);
    }
}

// ------------------------------------------------------------------ DVB-S2 RX

/// Whether the repository's dvbs2_rx.c is the two-slot tool (core 2.0:
/// `struct rxslot`, per-slot status / configure / detect) rather than the
/// 1.x one.
fn rx_c_two_slots(sw: &Path) -> bool {
    std::fs::read_to_string(sw.join("dvbs2_rx.c")).is_ok_and(|t| t.contains("struct rxslot {"))
}

/// Whether the repository's C tools know 8PSK and short FECFRAMEs (RX core
/// 2.1, TX 1.2: `dvbs2_modcod_parse`, `struct rxslot` with `modcod` /
/// `short_fr`).
fn c_8psk(sw: &Path) -> bool {
    std::fs::read_to_string(sw.join("bbframe.h")).is_ok_and(|t| t.contains("dvbs2_modcod_parse"))
}

/// The codes to test against this C tree: every code with 8PSK / short
/// frames, else the QPSK normal-frame ones.
fn c_codes(sw: &Path) -> Vec<Modcod> {
    if c_8psk(sw) {
        Modcod::all_codes().collect()
    } else {
        Modcod::all().filter(|m| m.basic()).collect()
    }
}

fn rx_tool() -> Option<PathBuf> {
    let r = fw_root()?;
    let sw = r.join("dvbs2/sw");
    build("dvbs2-rx", &[sw.join("dvbs2_rx.c"), sw.join("bbdeframe.c"), sw.join("bbframe.c")], &[])
}

/// dvbs2-rx with args (exit code, stdout, stderr) vs RxParams::setup.
fn rx_compare(exe: &Path, args: &[String], p: &RxParams) -> bool {
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let o = Command::new(exe).args(&a).output().unwrap();
    let (out, err) = (String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap());
    match p.setup() {
        Ok(s) => {
            assert!(o.status.success(), "{args:?}: C refuses ({}) but we accept", err.trim());
            assert_eq!(s.dump_coefs(), out, "{args:?}");
            true
        }
        Err(e) => {
            assert_eq!(o.status.code(), Some(2), "{args:?}: we refuse ({}) but C says {}", e.0, out.len());
            assert_eq!(err.trim(), e.0, "{args:?}");
            false
        }
    }
}

fn rx_args(sr: f64, extra: &[&str]) -> Vec<String> {
    let mut v = vec!["--dump-coefs".to_string(), "-s".into(), format!("{sr:?}")];
    v.extend(extra.iter().map(|s| s.to_string()));
    v
}

#[test]
fn rx_dump_coefs_vs_dvbs2_rx_c() {
    let Some(exe) = rx_tool() else { return skip("dvbs2-rx") };
    // every total decimation 1..=1030 at the 12 MS/s ADC (-d), supported or not
    let mut ok = 0;
    for dec in 1..=1030u32 {
        let sr = 6e6 / dec as f64;
        let p = RxParams { sym_rate: sr, decim: Some(dec), ..Default::default() };
        ok += rx_compare(&exe, &rx_args(sr, &["-d", &dec.to_string()]), &p) as u32;
    }
    eprintln!("dvbs2-rx --dump-coefs -d 1..1030: identical, {ok} supported");
    // the ADC-rate rules: default (12 MS/s), -F HZ, -F auto, -d, both
    let mut n = 0;
    for sr in [20e3, 25e3, 33333.0, 33333.33, 50e3, 66666.67, 100e3, 125e3, 187.5e3, 250e3, 333e3, 333333.0, 500e3, 1e6, 1.5e6, 2e6, 3e6, 4e6, 6e6, 7e6, 10e6] {
        let opts: [(&[&str], AdcRate, Option<u32>, u32); 13] = [
            (&[], AdcRate::System, None, 4),
            (&["-F", "auto"], AdcRate::Auto, None, 4),
            (&["-F", "12e6"], AdcRate::Hz(12e6), None, 4),
            (&["-F", "30.72e6"], AdcRate::Hz(30.72e6), None, 4),
            (&["-F", "61.44e6"], AdcRate::Hz(61.44e6), None, 4),
            (&["-d", "3"], AdcRate::System, Some(3), 4),
            (&["-d", "180"], AdcRate::System, Some(180), 4),
            (&["-d", "3", "-F", "3e6"], AdcRate::Hz(3e6), Some(3), 4),
            (&["-d", "4", "-F", "12e6"], AdcRate::Hz(12e6), Some(4), 4),
            (&["-F", "auto", "-d", "5"], AdcRate::Auto, Some(5), 4),
            (&["-d", "0"], AdcRate::System, Some(0), 4),
            (&["-S", "0"], AdcRate::System, None, 0),
            (&["-S", "8", "-r", "0.2", "-g", "77"], AdcRate::System, None, 8),
        ];
        for (args, adc_rate, decim, g) in opts {
            let mut p = RxParams { sym_rate: sr, adc_rate, decim, ddc_gain: g, ..Default::default() };
            if args.contains(&"-r") {
                p.rolloff = 0.2;
                p.gold = 77;
            }
            rx_compare(&exe, &rx_args(sr, args), &p);
            n += 1;
        }
    }
    // roll-offs / Gold codes on a few rates
    for (sr, ro, gold) in [(500e3, "0.25", 7u32), (33333.0, "0.20", 262142), (125e3, "0.35", 1000)] {
        let p = RxParams { sym_rate: sr, rolloff: ro.parse().unwrap(), gold, ..Default::default() };
        rx_compare(&exe, &rx_args(sr, &["-r", ro, "-g", &gold.to_string()]), &p);
        n += 1;
    }
    // the PLS grid's range check
    for h in [0u32, 32, 63, 64, 100] {
        let p = RxParams { pls_grid: Some(h), ..Default::default() };
        assert_eq!(rx_compare(&exe, &rx_args(500e3, &["--pls-grid", &h.to_string()]), &p), h <= 63);
        n += 1;
    }
    eprintln!("dvbs2-rx --dump-coefs: {n} option sets identical (output or error message)");
}

/// dvbs2-rx built with `printf` hooked in its --dump-coefs branch: before
/// the dump it prints fs, sr (main's own variables, after the ADC-rate
/// rules), DDC_FINC and the RF bandwidth decision as main computes them.
/// The hook macro is inserted right before `main` (functions above it,
/// --detect's output for one, have no fs/sr in scope); `#line` keeps the
/// compiler's messages pointing into dvbs2_rx.c.
fn rx_rates_tool() -> Option<PathBuf> {
    let r = fw_root()?;
    let sw = r.join("dvbs2/sw");
    let c = sw.join("dvbs2_rx.c");
    let text = std::fs::read_to_string(&c).ok()?;
    let at = text.find("\nint main(int argc").expect("dvbs2_rx.c: no main(int argc, ...)") + 1;
    let main_line = text[..at].lines().count() + 1;
    // main's own variables in its --dump-coefs branch: the 2.0 tool keeps
    // them per slot (`x`, the slot dumped)
    let vars = if rx_c_two_slots(&sw) { "x->fs, x->sr, x->offset, x->rolloff" } else { "fs, sr, offset, rolloff" };
    let src = write_tmp(
        "rx_rates_harness.c",
        &format!(
            r#"#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
static int hooked;
static int hook(double fs, double sr, double offset, double rolloff, const char *fmt, ...)
{{
	if (!hooked) {{
		hooked = 1;
		printf("%.17g %.17g %u ", fs, sr, (uint32_t)(int64_t)llround(-offset / fs * 4294967296.0));
		if (fabs(fs - 12e6) > 1.0)
			printf("%.0f\n", fmax(sr * (1 + rolloff) * 1.2, 200e3));
		else
			printf("none\n");
	}}
	va_list ap;
	va_start(ap, fmt);
	int n = vprintf(fmt, ap);
	va_end(ap);
	return n;
}}
#line 1 "{path}"
{head}
#define printf(...) hook({vars}, __VA_ARGS__)
#line {main_line} "{path}"
{tail}"#,
            path = c.display(),
            head = &text[..at],
            tail = &text[at..],
            vars = vars,
        ),
    );
    build("rx_rates_harness", &[src, sw.join("bbdeframe.c"), sw.join("bbframe.c")], &["-I", sw.to_str().unwrap()])
}

#[test]
fn rx_rates_vs_dvbs2_rx_c() {
    let Some(exe) = rx_rates_tool() else { return skip("dvbs2-rx rates harness") };
    let mut n = 0;
    for sr in [20e3, 33333.0, 33333.33, 66666.67, 100e3, 187.5e3, 250e3, 333333.0, 500e3, 1e6, 1.5e6, 2e6, 3e6, 4e6] {
        for (args, adc_rate, decim) in [
            (&[][..], AdcRate::System, None),
            (&["-F", "auto"][..], AdcRate::Auto, None),
            (&["-F", "30.72e6"][..], AdcRate::Hz(30.72e6), None),
            (&["-F", "12000300"][..], AdcRate::Hz(12000300.0), None),
            (&["-d", "3"][..], AdcRate::System, Some(3)),
            (&["-d", "180"][..], AdcRate::System, Some(180)),
            (&["-d", "4", "-F", "12e6"][..], AdcRate::Hz(12e6), Some(4)),
        ] {
            for (off, ro) in [(0.0, "0.35"), (-123456.7, "0.25"), (1.5e6, "0.20")] {
                let mut a = rx_args(sr, args);
                a.extend(["-o".to_string(), format!("{off:?}"), "-r".into(), ro.into()]);
                let p = RxParams { sym_rate: sr, adc_rate, decim, offset_hz: off, rolloff: ro.parse().unwrap(), ..Default::default() };
                let av: Vec<&str> = a.iter().map(|s| s.as_str()).collect();
                let o = Command::new(&exe).args(&av).output().unwrap();
                let out = String::from_utf8(o.stdout).unwrap();
                match p.setup() {
                    Ok(s) => {
                        assert!(o.status.success(), "{a:?}");
                        let (first, rest) = out.split_once('\n').unwrap();
                        let f: Vec<&str> = first.split_whitespace().collect();
                        assert_eq!(f[0].parse::<f64>().unwrap(), s.fs, "{a:?}: fs");
                        assert_eq!(f[1].parse::<f64>().unwrap(), s.sym_rate, "{a:?}: symbol rate");
                        assert_eq!(f[2].parse::<u32>().unwrap(), s.ddc_finc, "{a:?}: DDC_FINC");
                        let rf = s.rf_bandwidth.map(|b| plutosat_dsp::cfmt::f(b, 0, false)).unwrap_or("none".into());
                        assert_eq!(f[3], rf, "{a:?}: RF bandwidth");
                        assert_eq!(rest, s.dump_coefs(), "{a:?}");
                        n += 1;
                    }
                    Err(_) => assert_eq!(o.status.code(), Some(2), "{a:?}"),
                }
            }
        }
    }
    eprintln!("dvbs2-rx fs / symbol rate / DDC_FINC / RF bandwidth: {n} configurations identical");
}

#[test]
fn rx_vs_rxfixed_py() {
    let ros = [0.35, 0.25, 0.2];
    let decs: Vec<u32> = (1..=32).collect();
    let totals: Vec<u32> = (1..=1030).collect();
    let Some(out) = py(&["rxfixed", &format!("{ros:?}"), &format!("{decs:?}"), &format!("{totals:?}")]) else {
        return skip("rxfixed.py");
    };
    let mut lines = out.lines();
    for ro in ros {
        let v = ints(lines.next().unwrap().strip_prefix("timing ").unwrap());
        let bank = rx::rrc_bank(ro);
        let ours: Vec<i64> = bank.iter().flat_map(|r| r[..rx::RRC_NT].iter().map(|&c| c as i64)).collect();
        assert_eq!(v, ours, "rrc bank rolloff {ro}");
    }
    for d in decs {
        let v = ints(lines.next().unwrap().strip_prefix("ddc ").unwrap());
        let ours: Vec<i64> = rx::ddc_coefs(d as usize).iter().map(|&c| c as i64).collect();
        assert_eq!(v, ours, "ddc dec {d}");
    }
    let mut supported = 0;
    for d in totals {
        let l = lines.next().unwrap().strip_prefix("cfg ").unwrap();
        let ours = rx::ddc_config(d, 4);
        if l == "none" {
            assert!(ours.is_none(), "ddc_config({d}): the model refuses it");
            assert!(rx::ddc_split(d).is_none());
            continue;
        }
        let c = ours.unwrap_or_else(|| panic!("ddc_config({d}): the model supports it"));
        let v = ints(l);
        assert_eq!(&v[..4], &[c.r as i64, c.d as i64, c.cic_shift as i64, c.shift as i64], "ddc_config({d})");
        assert_eq!(&v[4..], &c.coefs.iter().map(|&x| x as i64).collect::<Vec<_>>()[..], "ddc_config({d}) coefs");
        supported += 1;
    }
    eprintln!("rxfixed.ddc_config: 1..1030 identical, {supported} supported");
    let g = ints(lines.next().unwrap().strip_prefix("gains ").unwrap());
    let (tk, ti) = rx::timing_gains(0.002);
    let (pk, pi) = rx::pll_gains(0.002);
    assert_eq!(g, vec![tk as i64, ti as i64, pk as i64, pi as i64, rx::fs_threshold(0.2) as i64]);
    assert_eq!((tk, ti, pk, pi), (rx::TIMING_KP, rx::TIMING_KI, rx::PLL_KP, rx::PLL_KI));
}

const STATUS_REGS: [(&str, u32); 31] = [
    ("fs_state", 0x60), ("fs_found", 0x64), ("fs_flywheel", 0x68), ("fs_lost", 0x6C), ("freq", 0x70),
    ("amp", 0x74), ("energy", 0x78), ("agc_gain", 0x58), ("frames", 0x80), ("ldpc_frames", 0x84),
    ("ldpc_failed", 0x88), ("pkt_dropped", 0x8C), ("carrier_acq", 0x94), ("carrier_retype", 0x98),
    ("bch", 0x9C), ("raw_err", 0xAC), ("raw_bits", 0xB0), ("bch_biterr", 0xB4), ("in_ovf", 0x50),
    ("ddc_dropped", 0x54), ("pls_last", 0xB8), ("pls_data", 0xBC), ("pls_freq", 0xC0), ("pls_best", 0xC4),
    ("pls_second", 0xC8), ("pls_diff", 0xCC), ("pls_seen", 0xD0), ("pls_skipped", 0xD8),
    // the LLR queue (core 2.0: shared LLRQ_STAT, LLRQ_AXI_ERR; slot 0's LLRQ_DROPPED)
    ("llrq_stat", 0x2E8), ("llrq_dropped", 0xEC), ("llrq_axi_err", 0x2F0),
];

fn regs_from(v: &[u32; 31], has_pls: bool, llrq: bool) -> StatusRegs {
    StatusRegs {
        fs_state: v[0], fs_found: v[1], fs_flywheel: v[2], fs_lost: v[3], freq: v[4], amp: v[5],
        energy: v[6], agc_gain: v[7], frames: v[8], ldpc_frames: v[9], ldpc_failed: v[10],
        pkt_dropped: v[11], carrier_acq: v[12], carrier_retype: v[13], bch: v[14], raw_err: v[15],
        raw_bits: v[16], bch_biterr: v[17], in_ovf: v[18], ddc_dropped: v[19],
        pls: has_pls.then_some(rx::PlsRegs {
            last: v[20], data: v[21], freq: v[22], best: v[23], second: v[24], diff: v[25], seen: v[26],
            skipped: v[27],
        }),
        llrq: llrq.then_some(rx::LlrqRegs { stat: v[28], dropped: v[29], axi_err: v[30] }),
    }
}

#[test]
fn rx_status_line_vs_dvbs2_rx_c() {
    let Some(root) = fw_root() else { return skip("repo") };
    let sw = root.join("dvbs2/sw");
    // the 2.0 tool: status_str() of slot 0 (the one-slot line), with the LLR
    // queue's part on a two-slot core; 1.x: status(), 28 registers
    let two = rx_c_two_slots(&sw);
    // 2.1: the slot's MODCOD and frame size instead of the rate index
    let x8 = c_8psk(&sw);
    let codes = c_codes(&sw);
    let nregs = if two { STATUS_REGS.len() } else { 28 };
    let body = if two {
        r#"	static struct rxslot x;
	int rate_idx, pil, hp, lq;
	double sr;
	unsigned long ts, crc, bad;
	regs = fake;
	while (scanf("%d %d %d %d %lf %lu %lu %lu", &rate_idx, &pil, &hp, &lq, &sr, &ts, &crc, &bad) == 8) {
		READ_REGS
		has_pls = hp;
		v2 = llrq = lq;
		SET_CODE
		x.pilots = pil;
		x.sr = sr;
		x.d.crc_errors = crc;
		x.bad = bad;
		char buf[1024];
		status_str(0, &x, ts, 1, buf, sizeof(buf));
		printf("%s\n", buf);
	}"#
    } else {
        r#"	int rate_idx, pil, hp, lq;
	double sr;
	unsigned long ts, crc, bad;
	regs = fake;
	dup2(1, 2);
	while (scanf("%d %d %d %d %lf %lu %lu %lu", &rate_idx, &pil, &hp, &lq, &sr, &ts, &crc, &bad) == 8) {
		READ_REGS
		has_pls = hp;
		struct bbdeframer d = { 0 };
		d.crc_errors = crc;
		status(rate_idx, pil, sr, ts, &d, bad);
		fprintf(stderr, "\n");
	}"#
    };
    let read_regs = format!(
        "for (int i = 0; i < {nregs}; i++) {{\n\t\t\tunsigned off, v;\n\t\t\tif (scanf(\"%x %u\", &off, &v) != 2)\n\t\t\t\treturn 1;\n\t\t\tfake[off / 4] = v;\n\t\t}}"
    );
    // (2.1: the first number is MODCOD | short << 8)
    let set_code = if x8 { "x.modcod = rate_idx & 0xFF;\n\t\tx.short_fr = rate_idx >> 8;" } else { "x.rate_idx = rate_idx;" };
    let src = write_tmp(
        "rx_status_harness.c",
        &format!(
            r#"#define main dvbs2_rx_main
#include "{}/dvbs2_rx.c"
#undef main
/* stdin lines: rate_idx (2.1: MODCOD | short << 8) pilots has_pls llrq sym_rate ts_pkts crc bad, then {nregs}
 * "offset value" pairs */
static uint32_t fake[0x300 / 4];
int main(void)
{{
{}
	return 0;
}}
"#,
            sw.display(),
            body.replace("READ_REGS", &read_regs).replace("SET_CODE", set_code)
        ),
    );
    let Some(exe) = build("rx_status_harness", &[src, sw.join("bbdeframe.c"), sw.join("bbframe.c")], &[]) else {
        return skip("status harness");
    };
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let mut input = String::new();
    let mut expect = Vec::new();
    let mut ber = BerMeter::default();
    let mut prev_bits = 0u32;
    let (mut n_pls, mut n_pls_none, mut n_bang, mut n_llrq) = (0, 0, 0, 0);
    for k in 0..600 {
        let m = codes[rng.below(codes.len() as u64) as usize];
        let pilots = rng.below(2) == 1;
        let has_pls = k % 5 != 0;
        let llrq = two && k % 3 != 0;
        let sr = [125e3, 333e3, 500e3, 1e6, 2e6][rng.below(5) as usize];
        let (ts, crc, bad) = (rng.below(1 << 40), rng.below(1000), rng.below(1000));
        let mut v = [0u32; 31];
        for (i, x) in v.iter_mut().enumerate() {
            *x = match (i, rng.below(4)) {
                (5, _) => rng.below(5000) as u32,                     // amp
                (6, 0) => 0,                                          // energy: no noise estimate
                (6, _) => rng.below(5_000_000) as u32,
                (16, 0) => 0,                                         // raw_bits unchanged -> nan
                (20 | 21, 0) => rng.next() as u32 & !rx::PLS_VALID,   // no decode yet
                // the configured code, or a random one
                (20 | 21, 1) => (m.modcod() | (pilots as u32) << 8 | (m.short() as u32) << 9 | rx::PLS_VALID | rx::PLS_CONF) | (rng.next() as u32) << 16,
                (20 | 21, _) => rng.next() as u32 | rx::PLS_VALID,
                (_, 0) => rng.next() as u32,
                _ => rng.below(100_000) as u32,
            };
        }
        if k % 7 == 3 {
            v[16] = prev_bits; // no new bits since the last line
        }
        prev_bits = v[16];
        let code = if x8 { m.modcod() | (m.short() as u32) << 8 } else { m.rate_index() as u32 };
        input += &format!("{} {} {} {} {} {} {} {}", code, pilots as u32, has_pls as u32, llrq as u32, sr, ts, crc, bad);
        for (i, (_, off)) in STATUS_REGS.iter().take(nregs).enumerate() {
            input += &format!(" {off:x} {}", v[i]);
        }
        input.push('\n');
        let r = regs_from(&v, has_pls, llrq);
        let s = RxStatus::decode(&r, sr);
        let line = rx::status_line(m, pilots, &s, ber.update(&r), ts, crc, bad);
        n_pls += line.contains(", PLS ") as u32;
        n_pls_none += line.contains(", PLS -") as u32;
        n_bang += line.split(", LLRQ ").next().unwrap().trim_end().ends_with('!') as u32;
        n_llrq += line.contains(", LLRQ ") as u32;
        expect.push(line);
    }
    assert!(n_pls > 300 && n_pls_none > 50 && n_bang > 100 && n_pls - n_pls_none - n_bang > 50, "{n_pls} {n_pls_none} {n_bang}");
    assert!(!two || n_llrq > 300, "{n_llrq}");
    let out = String::from_utf8(run(&exe, &[], input.as_bytes()).stdout).unwrap();
    let got: Vec<&str> = out.lines().map(|l| l.trim_start_matches('\r')).collect();
    assert_eq!(got.len(), expect.len());
    for (g, e) in got.iter().zip(&expect) {
        assert_eq!(g, e);
    }
    eprintln!("dvbs2-rx status line: {} lines identical ({n_pls} with PLS, {n_llrq} with the LLR queue, {} codes)", expect.len(), codes.len());
}

/// dvbs2-rx's LDPC iteration budget of the two-slot receiver (it_budget(),
/// docs/rx2_design.md 6.2) against [`rx::iteration_budget`], for random
/// pairs of slots (or one), as it sets LLRQ_CFG.MAX_IT_LO.
#[test]
fn rx_iteration_budget_vs_dvbs2_rx_c() {
    let Some(root) = fw_root() else { return skip("repo") };
    let sw = root.join("dvbs2/sw");
    if !rx_c_two_slots(&sw) {
        // a 1.x tree: no shared decoder, nothing to compare
        eprintln!("dvbs2_rx.c is the 1.x tool: no iteration budget");
        return;
    }
    let x8 = c_8psk(&sw);
    let codes = c_codes(&sw);
    let src = write_tmp(
        "rx_budget_harness.c",
        &format!(
            r#"#define main dvbs2_rx_main
#include "{}/dvbs2_rx.c"
#undef main
/* stdin lines: used0 code0 pilots0 sr0 used1 code1 pilots1 sr1 (code: the
 * rate index; 2.1: MODCOD | short << 8) */
int main(void)
{{
	static struct rxslot sl[2];
	for (;;) {{
		int code;
		for (int s = 0; s < 2; s++) {{
			if (scanf("%d %d %d %lf", &sl[s].used, &code, &sl[s].pilots, &sl[s].sr) != 4)
				return 0;
			{}
		}}
		printf("%d\n", it_budget(sl));
	}}
}}
"#,
            sw.display(),
            if x8 { "sl[s].modcod = code & 0xFF;\n\t\t\tsl[s].short_fr = code >> 8;" } else { "sl[s].rate_idx = code;" }
        ),
    );
    let Some(exe) = build("rx_budget_harness", &[src, sw.join("bbdeframe.c"), sw.join("bbframe.c")], &[]) else {
        return skip("budget harness");
    };
    let mut rng = Rng(0xB0D6_E7B0_D6E7_0001);
    let (mut input, mut expect) = (String::new(), Vec::new());
    for k in 0..2000 {
        let mut slots = Vec::new();
        for s in 0..2 {
            let used = s == 0 || k % 4 != 0;
            let m = codes[rng.below(codes.len() as u64) as usize];
            let pilots = rng.below(2) == 1;
            let sr = 20e3 + rng.below(2_260_000) as f64;
            let code = if x8 { m.modcod() | (m.short() as u32) << 8 } else { m.rate_index() as u32 };
            input += &format!("{} {code} {} {sr:?} ", used as u32, pilots as u32);
            if used {
                slots.push((m, pilots, sr));
            }
        }
        input.push('\n');
        expect.push(rx::iteration_budget(&slots).to_string());
    }
    let out = String::from_utf8(run(&exe, &[], input.as_bytes()).stdout).unwrap();
    let got: Vec<&str> = out.lines().collect();
    assert_eq!(got.len(), expect.len());
    for (i, (g, e)) in got.iter().zip(&expect).enumerate() {
        assert_eq!(g, e, "case {i}");
    }
    let capped = expect.iter().filter(|e| *e != "63").count();
    eprintln!("dvbs2-rx it_budget: {} pairs identical ({capped} below 63, {} codes)", expect.len(), codes.len());
}

/// dvbs2-rx's detect() against [`rx::PlsDetector`]: the C function runs on
/// a fake register file and clock. At each of its sleeps the harness asks
/// the test (stdout "S" for the 2 ms poll sleep, "R <MODCOD register>" for
/// the 10 us sleeps after a soft reset) and reads back the time that passes
/// beyond the sleep and the new PLS_DATA value. The test plays the core (a
/// random channel that reacts to the configuration) for both and checks
/// that the C rule and the detector take the same steps at the same
/// readings: the reconfigurations, the decode log, the result or timeout.
#[test]
fn pls_detect_vs_dvbs2_rx_c() {
    use rx::{PlsAction, PlsDetector, PLS_CONF, PLS_PILOTS, PLS_SHORT, PLS_VALID};
    use std::io::{BufRead, BufReader};
    let Some(root) = fw_root() else { return skip("repo") };
    let sw = root.join("dvbs2/sw");
    let text = std::fs::read_to_string(sw.join("dvbs2_rx.c")).unwrap();
    // 2.0: configure() / detect() take the slot first (slot 0 here); 2.1:
    // and the frame size after the pilots, has_8psk the core's 8PSK
    let x8 = text.contains("static void configure(int s, int modcod, int pilots, int short_fr)");
    let two = x8 || text.contains("static void configure(int s, int modcod, int pilots)");
    if !two && !text.contains("static void configure(int modcod, int pilots)") {
        return skip("dvbs2_rx.c without the reconfiguring --detect (9af0ee8)");
    }
    let slot_arg = if two { "0, " } else { "" };
    let (short_arg, set_8psk) = if x8 { ("short_fr, ", "has_8psk = atoi(argv[8]);") } else { ("", "") };
    let src = write_tmp(
        "rx_detect_harness.c",
        &format!(
            r#"#define _GNU_SOURCE
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
static long long sim_ns = 1000000000000LL;
static int fake_usleep(unsigned us);
static int fake_clock(clockid_t c, struct timespec *ts)
{{
	(void)c;
	ts->tv_sec = sim_ns / 1000000000;
	ts->tv_nsec = sim_ns % 1000000000;
	return 0;
}}
#define usleep(us) fake_usleep(us)
#define clock_gettime(c, t) fake_clock(c, t)
#define main dvbs2_rx_main
#include "{}/dvbs2_rx.c"
#undef main
static uint32_t fake[0x300 / 4];
static int fake_usleep(unsigned us)
{{
	long long extra;
	unsigned v;
	sim_ns += us * 1000LL;
	if (us == 10 && fake[R_CTRL / 4] == CTRL_RESET)
		printf("R %u\n", fake[R_MODCOD / 4]);
	else if (us == 2000)
		printf("S\n");
	else
		return 0;
	fflush(stdout);
	if (scanf("%lld %u", &extra, &v) != 2)
		exit(3);
	sim_ns += extra;
	fake[R_PLS_DATA / 4] = v;
	return 0;
}}
/* argv: sym_rate modcod (| short << 8) pilots count timeout pls_data start_ns has_8psk */
int main(int argc, char **argv)
{{
	if (argc != 9)
		return 2;
	regs = fake;
	int modcod = atoi(argv[2]) & 0xFF, short_fr = atoi(argv[2]) >> 8, pilots = atoi(argv[3]);
	(void)short_fr;
	{set_8psk}
	fake[R_MODCOD / 4] = (uint32_t)modcod | (uint32_t)pilots << 8 | (uint32_t)short_fr << 9;
	fake[R_PLS_DATA / 4] = (uint32_t)strtoul(argv[6], NULL, 0);
	sim_ns += atoll(argv[7]);
	return detect({slot_arg}atof(argv[1]), 0.0, modcod, pilots, {short_arg}atoi(argv[4]), atof(argv[5]));
}}
"#,
            sw.display()
        ),
    );
    let Some(exe) = build("rx_detect_harness", &[src, sw.join("bbdeframe.c"), sw.join("bbframe.c")], &[]) else {
        return skip("detect harness");
    };

    /// The core as the PLS decoder sees the channel: a header decode per
    /// frame after an acquisition of 3 frames; with the transmitter's
    /// pilots mostly the transmitted code, with the wrong ones sometimes a
    /// confident decode of something that is not a header (often the same
    /// "ghost" code).
    struct Chan {
        truth: Option<u32>,
        ghost: u32,
        tf: f64,
        reg: u32,
        since: f64,
        next: f64,
        count: u16,
        value: u32,
    }
    impl Chan {
        fn reset(&mut self, reg: u32, t: f64) {
            self.reg = reg;
            self.since = t;
            self.next = t + 3.0 * self.tf;
        }
        fn at(&mut self, t: f64, rng: &mut Rng) -> u32 {
            while self.next <= t {
                self.next += self.tf;
                let right = self.truth.is_some_and(|c| (c ^ self.reg) & PLS_PILOTS == 0);
                let r = rng.below(100);
                let random = (1 + (rng.next() % 31) as u32) | (rng.next() as u32 & (PLS_PILOTS | PLS_SHORT));
                let code = match (right, r) {
                    (true, 0..=84) => self.truth,
                    (true, 85..=91) | (false, 0..=24) => Some(self.ghost),
                    (true, _) | (false, 25..=44) => Some(random),
                    _ => None,
                };
                if let Some(c) = code {
                    self.count = self.count.wrapping_add(1);
                    self.value = c | PLS_VALID | PLS_CONF | (self.count as u32) << 16;
                }
            }
            self.value
        }
    }

    let mut rng = Rng(0x0DE7_EC70_5EED_0001);
    let (mut n_qpsk, mut n_unsup, mut n_timeout, mut n_cfg, mut n_wrong, mut n_ext) = (0, 0, 0, 0u32, 0, 0);
    let codes = c_codes(&sw);
    let reg_of = |m: Modcod, p: bool| m.modcod() | (p as u32) << 8 | (m.short() as u32) << 9;
    for case in 0..800 {
        // a 2.1 tool: with or without has_8psk (a 2.1 or an older core)
        let psk8 = x8 && rng.below(3) != 0;
        let sr: f64 = [33e3, 125e3, 333333.0, 1e6, 2e6][rng.below(5) as usize];
        let tf = 33282.0 / sr;
        let count = 1 + rng.below(4) as u32;
        let timeout = [0.2, 0.6, 1.5, 3.0, 6.0, 12.0][rng.below(6) as usize] * PlsDetector::dwell_s(sr);
        let m0 = if psk8 { codes[rng.below(codes.len() as u64) as usize] } else { Modcod::from_index(rng.below(11) as usize).unwrap() };
        let p0 = rng.below(2) == 1;
        let truth = match rng.below(12) {
            0 => None,                                                   // no signal
            1 => Some(13 | (rng.below(2) as u32) << 8),                  // 8psk2/3
            2 => Some((1 + rng.below(11) as u32) | PLS_SHORT),           // short frames
            3 => Some((12 + rng.below(6) as u32) | PLS_SHORT | (rng.below(2) as u32) << 8), // 8PSK short
            4 => Some(19 | (rng.below(2) as u32) << 8),                  // 16apsk3/4
            _ => Some((1 + rng.below(11) as u32) | (rng.below(2) as u32) << 8),
        };
        let ghost = (1 + rng.below(31) as u32) | (rng.below(2) as u32) << 8;
        let mut ch = Chan { truth, ghost, tf, reg: 0, since: 0.0, next: 0.0, count: rng.next() as u16, value: 0 };
        ch.value = (rng.next() as u32 & 0x31F) | (ch.count as u32) << 16;
        ch.reset(reg_of(m0, p0), 0.0);
        let start_ns = rng.below(1_000_000_000);
        let cur0 = ch.value;
        let errf = tmpdir().join("rx_detect_harness.err");
        let mut child = Command::new(&exe)
            .args([
                format!("{sr}"),
                (m0.modcod() | (m0.short() as u32) << 8).to_string(),
                (p0 as u32).to_string(),
                count.to_string(),
                format!("{timeout}"),
                cur0.to_string(),
                start_ns.to_string(),
                (psk8 as u32).to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&errf).unwrap())
            .spawn()
            .unwrap();
        let mut to_c = child.stdin.take().unwrap();
        let mut from_c = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let mut next_line = |l: &mut String| {
            l.clear();
            from_c.read_line(l).unwrap();
            l.trim_end().to_string()
        };
        let sec = |ns: i64| ns as f64 * 1e-9;
        let mut t_ns: i64 = 0;
        let mut cur = cur0;
        let mut det = PlsDetector::new(count, sr, timeout, m0, p0, cur, 0.0).with_8psk(psk8);
        let mut log = Vec::new();
        let ctx = format!("case {case}: sr {sr} count {count} timeout {timeout} start {m0} {p0} truth {truth:?} 8psk {psk8}");
        let found = loop {
            let s = det.update(cur, sec(t_ns));
            if let Some((d, n)) = s.decode {
                log.push(format!("PLS {}{}{} ({n})", d.name(), if d.pilots { " pilots" } else { "" }, if d.short { " short" } else { "" }));
            }
            match s.action {
                Some(PlsAction::Detected(d)) => break Some(d),
                Some(PlsAction::Timeout) => break None,
                Some(PlsAction::Configure { modcod, pilots }) => {
                    log.push(format!("dvbs2-rx: trying {}{}{}", modcod.name(), if pilots { " pilots" } else { "" }, if modcod.short() { " short" } else { "" }));
                    n_cfg += 1;
                    n_ext += !modcod.basic() as u32;
                    for reg in [ch.reg, reg_of(modcod, pilots)] {
                        assert_eq!(next_line(&mut line), format!("R {reg}"), "{ctx}");
                        t_ns += 10_000;
                        ch.reset(reg, sec(t_ns));
                        cur = ch.at(sec(t_ns), &mut rng);
                        writeln!(to_c, "0 {cur}").unwrap();
                    }
                    if det.configured(cur, sec(t_ns)) == Some(PlsAction::Timeout) {
                        break None;
                    }
                }
                None => {}
            }
            assert_eq!(next_line(&mut line), "S", "{ctx}");
            // the poll sleep, longer by 0..0.8 ms of scheduling
            let extra = rng.below(800_000) as i64;
            t_ns += 2_000_000 + extra;
            cur = ch.at(sec(t_ns), &mut rng);
            writeln!(to_c, "{extra} {cur}").unwrap();
        };
        let result = next_line(&mut line);
        drop(to_c);
        let status = child.wait().unwrap();
        let err = std::fs::read_to_string(&errf).unwrap();
        let c_log: Vec<&str> = err.lines().filter(|l| l.starts_with("PLS ") || l.starts_with("dvbs2-rx: trying")).collect();
        assert_eq!(c_log, log, "{ctx}");
        match found {
            Some(d) => {
                assert_eq!(status.code(), Some(0), "{ctx}");
                assert_eq!(result, format!("{} {} {} {} 0", d.modcod, d.name(), d.pilots as u32, d.short as u32), "{ctx}");
                if d.receivable(psk8).is_some() {
                    n_qpsk += 1;
                    n_wrong += (Some(d.code()) != truth) as u32;
                } else {
                    n_unsup += 1;
                }
            }
            None => {
                assert_eq!(status.code(), Some(1), "{ctx}: {result}");
                assert_eq!(result, "", "{ctx}");
                n_timeout += 1;
            }
        }
    }
    assert!(n_qpsk > 100 && n_unsup > 20 && n_timeout > 20 && n_cfg > 300, "{n_qpsk} {n_unsup} {n_timeout} {n_cfg}");
    assert!(!x8 || n_ext > 50, "{n_ext}");
    eprintln!(
        "dvbs2-rx --detect: 800 runs identical ({n_qpsk} detections of receivable codes, {n_wrong} of them not the \
         transmitted code, {n_unsup} unsupported, {n_timeout} timeouts, {n_cfg} reconfigurations, {n_ext} to 8PSK / short)"
    );
}

// ------------------------------------------------------------------ BBFRAME

fn bb_tools() -> Option<(PathBuf, PathBuf)> {
    let r = fw_root()?;
    let sw = r.join("dvbs2/sw");
    let f = build("bbframe-cli", &[sw.join("bbframe_cli.c"), sw.join("bbframe.c")], &[])?;
    let d = build("bbdeframe-cli", &[sw.join("bbdeframe_cli.c"), sw.join("bbdeframe.c"), sw.join("bbframe.c")], &[])?;
    Some((f, d))
}

#[test]
fn bbframe_vs_bbframe_cli() {
    let Some((frame, _)) = bb_tools() else { return skip("bbframe-cli") };
    let sw = fw_root().unwrap().join("dvbs2/sw");
    let mut rng = Rng(77);
    // every code rate and frame size (8PSK has the codes of its rates)
    for m in c_codes(&sw).into_iter().filter(|m| !m.psk8()) {
        for ro in ["0.35", "0.25", "0.20"] {
            let ts = random_ts(&mut rng, 4 * m.kbch() as usize / 1504 + 3);
            let c = run(&frame, &[&m.rate_index().to_string(), ro, if m.short() { "1" } else { "0" }], &ts).stdout;
            let ours = BbFramer::new(m, ro.parse().unwrap()).frame_all(&ts);
            assert!(c.len() >= 3 * m.kbch_bytes());
            assert_eq!(c, ours, "{m} rolloff {ro}");
        }
    }
}

#[test]
fn bbframe_partial_frames_vs_c() {
    // bbframer_build with a source that runs dry: a harness that offers at
    // most counts[i] packets to build call i.
    let Some(root) = fw_root() else { return skip("repo") };
    let sw = root.join("dvbs2/sw");
    // 2.1: RATE = rate index | short << 8
    let x8 = c_8psk(&sw);
    let init = if x8 {
        "bbframer_init_x(&b, atoi(argv[1]) & 0xFF, atoi(argv[1]) >> 8, atof(argv[2]));"
    } else {
        "bbframer_init(&b, atoi(argv[1]), atof(argv[2]));"
    };
    let src = write_tmp(
        "bbframe_harness.c",
        &r#"#include <stdio.h>
#include <stdlib.h>
#include "bbframe.h"
static int budget;
static int src(void *ctx, uint8_t pkt[TS_LEN])
{
	(void)ctx;
	if (budget <= 0)
		return 0;
	budget--;
	return fread(pkt, 1, TS_LEN, stdin) == TS_LEN;
}
/* bbframe_harness RATE ROLLOFF COUNT...: per call DFL (4 bytes LE) + frame */
int main(int argc, char **argv)
{
	struct bbframer b;
	uint8_t out[BBFRAME_MAX_BYTES];
	INIT
	for (int a = 3; a < argc; a++) {
		budget = atoi(argv[a]);
		unsigned dfl = bbframer_build(&b, src, NULL, out);
		fwrite(&dfl, 4, 1, stdout);
		if (dfl)
			fwrite(out, 1, b.kbch / 8, stdout);
	}
	return 0;
}
"#
        .replace("INIT", init),
    );
    let Some(exe) = build("bbframe_harness", &[src, sw.join("bbframe.c")], &[&format!("-I{}", sw.display())]) else {
        return skip("bbframe harness");
    };
    let mut rng = Rng(4242);
    let mut codes = vec![Modcod::from_index(0).unwrap(), Modcod::DEFAULT, Modcod::from_index(10).unwrap()];
    if x8 {
        codes.extend(["qpsk1/4 short", "8psk8/9 short"].map(|c| c.parse::<Modcod>().unwrap()));
    }
    for m in codes {
        let counts: Vec<usize> = (0..40).map(|_| [0, 1, 2, 5, 30, 100][rng.below(6) as usize]).collect();
        let total: usize = counts.iter().sum();
        let ts = random_ts(&mut rng, total);
        let code = if x8 { m.rate_index() | (m.short() as usize) << 8 } else { m.rate_index() };
        let args: Vec<String> = [code.to_string(), "0.25".into()].into_iter().chain(counts.iter().map(|c| c.to_string())).collect();
        let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let c = run(&exe, &a, &ts).stdout;
        let mut ours = Vec::new();
        let mut fr = BbFramer::new(m, 0.25);
        let mut pkts = ts.chunks_exact(TS_LEN);
        let mut out = vec![0u8; m.kbch_bytes()];
        for &n in &counts {
            let mut budget = n;
            let dfl = fr.build(
                |p| {
                    if budget == 0 {
                        return false;
                    }
                    budget -= 1;
                    pkts.next().map(|c| p.copy_from_slice(c)).is_some()
                },
                &mut out,
            );
            ours.extend_from_slice(&(dfl as u32).to_le_bytes());
            if dfl > 0 {
                ours.extend_from_slice(&out);
            }
        }
        assert_eq!(c, ours, "{m}");
    }
}

#[test]
fn bbdeframe_vs_bbdeframe_cli() {
    let Some((_, deframe)) = bb_tools() else { return skip("bbdeframe-cli") };
    let mut rng = Rng(99);
    // (bbdeframe_cli takes a normal-frame rate index)
    for m in Modcod::all().filter(|m| m.basic()) {
        for trial in 0..4 {
            let ts = random_ts(&mut rng, 12 * m.kbch() as usize / 1504 + 5);
            let mut frames = BbFramer::new(m, 0.35).frame_all(&ts);
            let fb = m.kbch_bytes();
            let nf = frames.len() / fb;
            // corrupt: a header byte (bad header), data bytes (CRC errors)
            if trial > 0 {
                for _ in 0..trial * 2 {
                    let f = rng.below(nf as u64) as usize;
                    let pos = if rng.below(3) == 0 { rng.below(10) as usize } else { 10 + rng.below((fb - 10) as u64) as usize };
                    frames[f * fb + pos] ^= 1 << rng.below(8);
                }
            }
            // and a garbage header with a valid CRC but impossible DFL
            if trial == 3 {
                let f = &mut frames[fb..2 * fb];
                f[4] = 0xFF;
                f[5] = 0xF8;
                f[9] = plutosat_dsp::bbframe::crc8(&f[..9]);
            }
            let lost: Vec<usize> = (0..trial).map(|_| rng.below(nf as u64) as usize).collect();
            let mut args = vec![m.rate_index().to_string()];
            args.extend(lost.iter().map(|l| l.to_string()));
            let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let c = run(&deframe, &a, &frames);
            let mut d = BbDeframer::new();
            let mut out = Vec::new();
            for (k, f) in frames.chunks_exact(fb).enumerate() {
                if lost.contains(&k) {
                    d.gap();
                } else {
                    let _ = d.frame(f, |p| out.extend_from_slice(p));
                }
            }
            assert_eq!(c.stdout, out, "{m} trial {trial}");
            let s = d.stats;
            assert_eq!(
                c.stderr.trim(),
                format!(
                    "frames {} bad_header {} packets {} crc_errors {} resyncs {}",
                    s.frames, s.bad_header, s.packets, s.crc_errors, s.resyncs
                ),
                "{m} trial {trial}"
            );
        }
    }
}

#[test]
fn bbframe_vs_gr_dtv() {
    // the vectors of dvbs2/sw/test_bbframe.py and test_bbdeframe.py
    let mut cases: Vec<(usize, f64, usize)> = Vec::new();
    for (i, (r, ro)) in (0..11).flat_map(|r| [0.35, 0.25, 0.20].map(move |ro| (r, ro))).enumerate() {
        if i % 2 == 0 {
            cases.push((r, ro, 4)); // test_bbframe: 4 * kb // 1504 + 3 packets, seed rate_idx
        }
    }
    for r in [0usize, 3, 7, 10] {
        cases.push((r, 0.35, 6)); // test_bbdeframe test_gr_frames
    }
    let dir = tmpdir();
    for (r, ro, mult) in cases {
        let m = Modcod::from_index(r).unwrap();
        let npkt = mult * m.kbch() as usize / 1504 + 3;
        let tsf = dir.join(format!("gr_ts_{r}_{ro}_{mult}"));
        let frf = dir.join(format!("gr_frames_{r}_{ro}_{mult}"));
        let args = [
            "grframes".to_string(), r.to_string(), ro.to_string(), npkt.to_string(), r.to_string(),
            tsf.display().to_string(), frf.display().to_string(),
        ];
        let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        if py(&a).is_none() {
            return skip("gnuradio (grref.py)");
        }
        let ts = std::fs::read(&tsf).unwrap();
        let gr = std::fs::read(&frf).unwrap();
        let ours = BbFramer::new(m, ro).frame_all(&ts);
        let nf = gr.len().min(ours.len()) / m.kbch_bytes();
        assert!(nf >= 3);
        assert_eq!(&gr[..nf * m.kbch_bytes()], &ours[..nf * m.kbch_bytes()], "{m} rolloff {ro}");
        let mut d = BbDeframer::new();
        let mut out = Vec::new();
        for f in gr.chunks_exact(m.kbch_bytes()) {
            d.frame(f, |p| out.extend_from_slice(p)).unwrap();
        }
        assert!(out.len() / TS_LEN >= nf * (m.kbch() as usize - 80) / 1504 - 1);
        assert_eq!(&out[..], &ts[..out.len()]);
        assert_eq!((d.stats.crc_errors, d.stats.bad_header), (0, 0));
    }
}

// ------------------------------------------------------------------ ts-prbs

fn ts_prbs_tool() -> Option<PathBuf> {
    let r = fw_root()?;
    build("ts-prbs", &[r.join("awgn/sw/ts_prbs.c")], &[])
}

#[test]
fn ts_prbs_gen_vs_c() {
    let Some(exe) = ts_prbs_tool() else { return skip("ts-prbs") };
    let c = run(&exe, &["gen", "-n", "5000"], b"").stdout;
    let ours: Vec<u8> = ts_prbs::Generator::new(Some(5000)).flatten().collect();
    assert_eq!(c, ours);
    // around the 2^32 wrap of the multiplier seed, and seq = 0 special case
    for seq in [0u32, 1, 0xFFFF_FFFF, 0x9E37_79B1, 12345678] {
        let p = ts_prbs::packet(seq);
        assert_eq!(&p[4..8], &seq.to_be_bytes());
    }
}

#[test]
fn ts_prbs_check_vs_c() {
    let Some(exe) = ts_prbs_tool() else { return skip("ts-prbs") };
    let mut rng = Rng(2024);
    for trial in 0..40 {
        let n = 300 + rng.below(700) as u32;
        let mut stream = Vec::new();
        let mut seq = rng.below(1 << 31) as u32;
        if trial == 1 {
            seq = 0xFFFF_FF00; // sequence number wrap
        }
        let mut i = 0;
        while i < n {
            let mut p = ts_prbs::packet(seq);
            match rng.below(40) {
                0 => {
                    seq = seq.wrapping_add(1 + rng.below(5) as u32); // lost packets
                    continue;
                }
                1 => p[4 + rng.below(184) as usize] ^= 1 << rng.below(8), // corrupted (maybe its seq)
                2 => {
                    let k = 1 + rng.below(200) as usize;
                    stream.extend(rng.bytes(k).iter().map(|&b| if b == 0x47 { 0 } else { b })); // garbage
                }
                3 => {
                    let mut null = [0xFFu8; TS_LEN];
                    null[0] = 0x47;
                    null[1] = 0x1F;
                    null[2] = 0xFF;
                    stream.extend_from_slice(&null); // null packet
                }
                4 => p[0] = 0x00, // sync byte lost
                5 => stream.extend_from_slice(&ts_prbs::packet(seq.wrapping_sub(3))), // a late duplicate
                6 => {
                    // a run of corrupted packets inside a gap
                    for _ in 0..rng.below(4) {
                        let mut q = ts_prbs::packet(seq);
                        q[100] ^= 0x55;
                        stream.extend_from_slice(&q);
                        seq = seq.wrapping_add(1);
                    }
                    seq = seq.wrapping_add(rng.below(3) as u32);
                    p = ts_prbs::packet(seq);
                }
                _ => {}
            }
            stream.extend_from_slice(&p);
            seq = seq.wrapping_add(1);
            i += 1;
        }
        if trial == 2 {
            stream.truncate(stream.len() - 50); // partial packet at the end
        }
        let c = run(&exe, &["check", "-w", "0"], &stream);
        let mut ck = Checker::new(0.0);
        let mut pos = 0;
        while pos < stream.len() {
            let k = (1 + rng.below(3000) as usize).min(stream.len() - pos);
            ck.push(&stream[pos..pos + k], 0.0);
            pos += k;
        }
        assert_eq!(String::from_utf8(c.stdout).unwrap().trim(), ck.stats.report(), "trial {trial}");
    }
}

// ------------------------------------------------------------------ nbiq

#[test]
fn nbiq_design_vs_nbiq_py() {
    let fs_list = [12e6, 30.72e6, 61.44e6];
    let def = NbiqLimits::default();
    type Case = (f64, f64, f64, Option<usize>, f64, Option<f64>);
    let mut cases: Vec<Case> = Vec::new();
    for r in 1..=130u32 {
        cases.push((12e6, 12e6 / (2.0 * r as f64), 8.0, None, 70.0, None));
    }
    for &fs in &fs_list[1..] {
        for r in [2u32, 5, 12, 32, 64, 100, 125, 128] {
            cases.push((fs, fs / (2.0 * r as f64), 8.0, None, 70.0, None));
        }
    }
    for (gain, np, atten) in [(1.0, None, 70.0), (64.0, Some(20), 70.0), (8.0, Some(127), 40.0), (2.0, Some(1), 90.0), (8.0, Some(64), 50.0)] {
        for r in [3u32, 12, 60, 125] {
            cases.push((12e6, 12e6 / (2.0 * r as f64), gain, np, atten, None));
        }
    }
    // the budget for k channels of one rate in use
    for k in 1..=8 {
        for r in [6u32, 12, 25, 125] {
            cases.push((12e6, 12e6 / (2.0 * r as f64), 8.0, None, 70.0, Some(def.budget_for(k))));
        }
    }
    cases.push((12e6, 333e3, 8.0, None, 70.0, None));
    let fincs = [(1e6, 12e6), (-1e6, 12e6), (123456.7, 12e6), (-2.5e6, 30.72e6), (0.0, 12e6), (3e6, 12e6), (-6e6, 12e6), (0.5, 4294967296.0), (1.5, 4294967296.0)];
    // channel sets for fir_check: (output rates, pairs)
    let checks: Vec<(Vec<f64>, Vec<usize>)> = vec![
        (vec![48e3; 4], vec![127; 4]),
        (vec![48e3, 48e3, 48e3, 48e3, 500e3], vec![127, 127, 127, 127, 35]),
        (vec![1e6, 1e6], vec![44, 44]),
        (vec![1e6; 5], vec![17; 5]),
        (vec![1e6; 5], vec![30; 5]),
        (vec![100e3, 48e3, 250e3], vec![120, 127, 60]),
        (vec![48e3, 48e3, 48e3, 48e3, 600e3, 48e3, 48e3, 48e3], vec![95; 8]),
        (vec![48e3, 48e3, 48e3, 48e3, 600e3, 48e3, 48e3, 48e3], vec![96; 8]),
        (vec![600e3, 48e3], vec![127, 127]),
        (vec![600e3, 48e3], vec![126, 126]),
        (vec![1e6; 8], vec![10; 8]),
    ];
    let allocs = nbiq_rate_sets();
    let a = format!(
        "[{}]",
        cases
            .iter()
            .map(|(fs, r, g, n, at, b)| {
                let n = n.map(|v| v.to_string()).unwrap_or("null".into());
                let b = b.map(|v| format!("{v:?}")).unwrap_or("null".into());
                format!("[{fs:?},{r:?},{g:?},{n},{at:?},{b}]")
            })
            .collect::<Vec<_>>()
            .join(",")
    );
    let b = format!("[{}]", fincs.iter().map(|(f, s)| format!("[{f:?},{s:?}]")).collect::<Vec<_>>().join(","));
    let c = format!("[{}]", checks.iter().map(|(f, p)| format!("[{f:?},{p:?}]")).collect::<Vec<_>>().join(","));
    let d = format!("[{}]", allocs.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>().join(","));
    let Some(out) = py(&["nbiq", &a, &b, &c, &d]) else { return skip("nbiq.py") };
    let lines: Vec<&str> = out.lines().collect();
    // the model's limits; NbiqLimits::default() must follow nbiq.py
    let l: Vec<&str> = lines.last().unwrap().split_whitespace().collect();
    let num = |s: &str| s.parse::<f64>().ok();
    let model = NbiqLimits {
        nch: num(l[1]).map(|v| v as usize).unwrap_or(def.nch),
        r_min: num(l[2]).map(|v| v as u32).unwrap_or(def.r_min),
        r_max: num(l[3]).map(|v| v as u32).unwrap_or(def.r_max),
        npairs_max: num(l[4]).map(|v| v as usize).unwrap_or(def.npairs_max),
        cic_n: num(l[5]).map(|v| v as u32).unwrap_or(def.cic_n),
        clk_hz: num(l[6]).unwrap_or(def.clk_hz),
        fir_budget: num(l[7]).unwrap_or(def.fir_budget),
        fir_load: l.get(8).and_then(|v| num(v)).unwrap_or(def.fir_load),
        fir_pairs: l.get(9).and_then(|v| num(v)).map(|v| v as usize).unwrap_or(def.fir_pairs),
        fir_jq: l.get(10).and_then(|v| num(v)).map(|v| v as usize).unwrap_or(def.fir_jq),
    };
    assert_eq!(def, model, "NbiqLimits::default() differs from nbiq.py");
    let lim = model;
    let mut designs = 0;
    for (i, &(fs, rate, gain, npairs, atten, budget)) in cases.iter().enumerate() {
        let ours = nbiq::design(fs, rate, &DesignOptions { gain, npairs, atten, budget }, &lim);
        let f: Vec<&str> = lines[i].split_whitespace().collect();
        if f[0] == "error" {
            assert!(ours.is_err(), "case {i}: model rejects {rate} at {fs}");
            continue;
        }
        let d = ours.unwrap_or_else(|e| panic!("case {i}: {e}"));
        let v = ints(&f[1..5].join(" "));
        assert_eq!(v, vec![d.r as i64, d.cshift as i64, d.oshift as i64, d.npairs as i64], "case {i}");
        assert_eq!(f[5].parse::<f64>().unwrap(), d.fout);
        let h = ints(&f[6..].join(" "));
        let ours: Vec<i64> = d.h.iter().map(|&c| c as i64).collect();
        assert_eq!(h, ours, "case {i}: fs {fs} rate {rate} gain {gain} npairs {npairs:?} atten {atten} budget {budget:?}");
        designs += 1;
    }
    let mut k = cases.len();
    for &(f, s) in fincs.iter() {
        let v = ints(lines[k].strip_prefix("finc ").unwrap());
        assert_eq!(v, vec![nbiq::finc_for(f, s) as i64], "finc {f} {s}");
        k += 1;
    }
    let lut = ints(lines[k].strip_prefix("lut ").unwrap());
    assert_eq!(lut, nbiq::lut().iter().map(|&v| v as i64).collect::<Vec<_>>());
    k += 1;
    for (fo, np) in &checks {
        let f: Vec<&str> = lines[k].split_whitespace().collect();
        k += 1;
        if f[1] == "None" {
            continue;
        }
        let (load, jq, ok) = nbiq::fir_check(fo, np, &lim);
        assert_eq!(f[1].parse::<f64>().unwrap(), load, "fir_check load {fo:?} {np:?}");
        assert_eq!((f[2].parse::<usize>().unwrap(), f[3] == "1"), (jq, ok), "fir_check {fo:?} {np:?}");
    }
    let mut allocated = 0;
    for fo in &allocs {
        let f: Vec<&str> = lines[k].split_whitespace().collect();
        k += 1;
        assert_eq!(f[0], "allocate");
        assert_ne!(f[1], "None", "nbiq.py has no allocate()");
        match nbiq::allocate(fo, &lim) {
            Ok(p) => assert_eq!(f[1], p.to_string(), "allocate {fo:?}"),
            Err(e) => assert_eq!(f[1], "error", "allocate {fo:?}: {e}"),
        }
        allocated += 1;
    }
    eprintln!("nbiq: {designs} designs, {allocated} allocations identical");
}

/// Output rate sets for the FIR allocation tests: the station's plans,
/// edge cases, and random mixes of 1..8 channels at 12 MS/s.
fn nbiq_rate_sets() -> Vec<Vec<f64>> {
    let fo = |r: u32| 12e6 / (2.0 * r as f64);
    let mut v: Vec<Vec<f64>> = vec![
        vec![48e3, 48e3, 48e3, 48e3, 600e3, 48e3, 48e3, 48e3],
        vec![48e3, 48e3, 48e3, 48e3, 600e3],
        vec![600e3, 48e3],
        vec![600e3],
        vec![48e3; 8],
        vec![fo(2); 8],
        vec![fo(2); 2],
        vec![fo(2)],
        vec![1e6; 5],
        vec![1e6; 8],
        vec![3e6, 48e3, 48e3, 48e3, 48e3, 48e3, 48e3, 48e3],
        vec![48e3, 48e3, 48e3, 48e3, 600e3, 1e6, 250e3, 100e3],
        vec![500e3, 500e3, 500e3, 500e3, 48e3, 48e3, 48e3, 48e3],
        vec![fo(128); 8],
    ];
    let mut rng = Rng(0x6e62_6971_0021);
    for _ in 0..300 {
        let k = 1 + rng.below(8) as usize;
        // mostly narrow channels, some wide ones
        v.push((0..k).map(|_| fo(if rng.below(3) == 0 { 2 + rng.below(20) as u32 } else { 2 + rng.below(127) as u32 })).collect());
    }
    v
}

#[test]
fn nbiq_allocate_vs_nbiq_c() {
    let Some(root) = fw_root() else { return skip("nbiq.c") };
    let src = root.join("nbiq/sw/nbiq.c");
    let Some(exe) = build("nbiq", &[src], &[]) else { return skip("nbiq.c") };
    let lim = NbiqLimits::default();
    let mut n = 0;
    for fo in nbiq_rate_sets() {
        let rates = fo.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>().join(",");
        let o = Command::new(&exe).args(["-F", "12e6", "-P", &rates]).output().unwrap();
        let out = String::from_utf8(o.stdout).unwrap();
        match nbiq::allocate(&fo, &lim) {
            Ok(p) => {
                assert!(o.status.success(), "{rates}: nbiq.c refuses: {}", String::from_utf8_lossy(&o.stderr));
                let (load, jq, ok) = nbiq::fir_check(&fo, &vec![p; fo.len()], &lim);
                assert!(ok);
                assert_eq!(out.trim(), format!("npairs {p} load {load:.6} jq {jq}"), "{rates}");
            }
            Err(e) => assert!(!o.status.success(), "{rates}: we refuse ({e}) but nbiq.c gives {out}"),
        }
        n += 1;
    }
    eprintln!("nbiq -P: {n} allocations identical");
}
