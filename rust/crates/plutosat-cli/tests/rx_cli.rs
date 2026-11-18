//! `plutosat rx --dump-coefs`, `plutosat tx --dump-coefs` and `plutosat
//! selftest`'s symbol-rate check against the C tools of the main
//! repository (dvbs2/sw/dvbs2_rx.c, dvbs2_tx.c built with gcc on the host,
//! the rule of awgn/sw/dvbs2-selftest). Runs on the
//! host, no hardware: both stop before touching a device. Skipped when the
//! repository or gcc is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fw_root() -> Option<PathBuf> {
    let p = std::env::var_os("PLUTOSAT_FW")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.."));
    p.join("dvbs2/sw/dvbs2_rx.c").exists().then_some(p)
}

/// Built once per test process (the tests run in parallel threads).
/// The C tools know 8PSK and short FECFRAMEs (main repo with RX 2.1 / TX 1.2).
fn c_8psk() -> bool {
    fw_root().is_some_and(|r| std::fs::read_to_string(r.join("dvbs2/sw/bbframe.h")).is_ok_and(|t| t.contains("dvbs2_modcod_parse")))
}

fn dvbs2_rx() -> Option<PathBuf> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| build("dvbs2-rx", &["dvbs2_rx.c", "bbdeframe.c", "bbframe.c"])).clone()
}

fn dvbs2_tx() -> Option<PathBuf> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| build("dvbs2-tx", &["dvbs2_tx.c", "bbframe.c"])).clone()
}

fn build(name: &str, srcs: &[&str]) -> Option<PathBuf> {
    let root = fw_root()?;
    let sw = root.join("dvbs2/sw");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plutosat-cli-rx");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join(name);
    let ok = Command::new(std::env::var("CC").unwrap_or_else(|_| "gcc".into()))
        .args(["-O2", "-std=gnu11", "-w", "-o"])
        .arg(&exe)
        .args(srcs.iter().map(|s| sw.join(s)))
        .arg("-lm")
        .status()
        .ok()?
        .success();
    ok.then_some(exe)
}

struct Run {
    code: i32,
    out: String,
    err: String,
}

fn run(exe: &Path, args: &[&str]) -> Run {
    let o = Command::new(exe).args(args).output().unwrap();
    Run {
        code: o.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).trim().to_string(),
    }
}

const PLUTOSAT: &str = env!("CARGO_BIN_EXE_plutosat");

#[test]
fn rx_dump_coefs_like_dvbs2_rx() {
    let Some(c) = dvbs2_rx() else {
        eprintln!("SKIP: no repository / gcc");
        return;
    };
    let mut cases: Vec<Vec<String>> = Vec::new();
    for dec in (1..=1030u32).step_by(7).chain([16, 32, 33, 180, 360, 1024, 37, 1021]) {
        cases.push(vec!["-s".into(), format!("{:?}", 6e6 / dec as f64), "-d".into(), dec.to_string()]);
    }
    for sr in ["33333", "50000", "100000", "250000", "333000", "500000", "1000000", "2000000", "7000000"] {
        for extra in [&[][..], &["-F", "auto"], &["-F", "30.72e6"], &["-F", "61.44e6"], &["-d", "180"], &["-d", "4", "-F", "12e6"], &["-S", "0"]] {
            let mut v = vec!["-s".to_string(), sr.to_string()];
            v.extend(extra.iter().map(|s| s.to_string()));
            cases.push(v);
        }
    }
    if c_8psk() {
        for extra in [&["-m", "8psk2/3", "--short", "-p"][..], &["-m", "8psk9/10"], &["-m", "qpsk1/4", "--short"]] {
            cases.push(["-s", "1000000"].iter().chain(extra).map(|s| s.to_string()).collect());
        }
    }
    for args in &cases {
        let mut a: Vec<&str> = vec!["--dump-coefs"];
        a.extend(args.iter().map(|s| s.as_str()));
        let want = run(&c, &a);
        let mut b = vec!["rx"];
        b.extend(&a);
        let got = run(Path::new(PLUTOSAT), &b);
        assert_eq!(got.code, want.code, "{args:?}: exit code ({})", got.err);
        assert_eq!(got.out, want.out, "{args:?}");
        if want.code != 0 {
            assert_eq!(got.err.strip_prefix("plutosat: ").unwrap_or(&got.err), want.err, "{args:?}");
        }
    }
    eprintln!("plutosat rx --dump-coefs = dvbs2-rx --dump-coefs for {} option sets", cases.len());
}

#[test]
fn tx_dump_coefs_like_dvbs2_tx() {
    let Some(c) = dvbs2_tx() else {
        eprintln!("SKIP: no repository / gcc");
        return;
    };
    let mut n = 0;
    let codes: &[&[&str]] =
        if c_8psk() { &[&["-m", "8psk2/3", "-S", "-p"], &["-m", "8psk9/10"], &["-m", "qpsk9/10", "-S"], &["-m", "8psk9/10", "--short"]] } else { &[] };
    for sr in ["33000", "33333", "65934", "66000", "125000", "250000", "333000", "333333", "500000", "1000000", "1500000", "2000000", "7000000", "179104"] {
        for extra in [&[][..], &["-r", "0.2", "-g", "77", "-o", "-1500000"], &["-F", "30.72e6"], &["-g", "262143"], &["-T", "-o", "1e6"]].iter().chain(codes) {
            let mut a = vec!["--dump-coefs", "-s", sr];
            a.extend(extra.iter());
            let want = run(&c, &a);
            let mut b = vec!["tx"];
            b.extend(&a);
            let got = run(Path::new(PLUTOSAT), &b);
            assert_eq!(got.code, want.code, "{a:?}: exit code ({})", got.err);
            assert_eq!(got.out, want.out, "{a:?}");
            if want.code != 0 {
                assert_eq!(got.err.strip_prefix("plutosat: ").unwrap_or(&got.err), want.err, "{a:?}");
            }
            n += 1;
        }
    }
    eprintln!("plutosat tx --dump-coefs = dvbs2-tx --dump-coefs for {n} option sets");
}

#[test]
fn selftest_accepts_what_dvbs2_selftest_accepts() {
    let (Some(c), Some(t)) = (dvbs2_rx(), dvbs2_tx()) else {
        eprintln!("SKIP: no repository / gcc");
        return;
    };
    const FS: u64 = 12_000_000;
    let mut srs: Vec<u64> = (1..=40).map(|d| FS / (2 * d)).collect();
    srs.extend([333_000, 250_001, 7_000_000, 6_000_000, 100_000, 66_666, 66_667, 33_333, 33_000, 32_967, 65_934, 150_000, 12_000_000, 179_104, 857_142]);
    for sr in srs {
        // the rule of awgn/sw/dvbs2-selftest (shell integer arithmetic)
        let sps = (FS + sr / 2) / sr;
        let err = (sps * sr).abs_diff(FS);
        let shell_ok = sps >= 2
            && err * 10000 <= FS
            && run(&t, &["-F", &FS.to_string(), "-s", &sr.to_string(), "--dump-coefs"]).code == 0
            && run(&c, &["--dump-coefs", "-F", &FS.to_string(), "-s", &sr.to_string()]).code == 0;
        let got = run(Path::new(PLUTOSAT), &["selftest", "-s", &sr.to_string(), "-e", "off", "-t", "1", "-w", "0"]);
        // past the check it needs the AD9363, which the host does not have
        let passed = got.err.contains("ad9361") || got.err.contains("IIO") || got.err.contains("loopback");
        assert_eq!(passed, shell_ok, "symbol rate {sr}: {}", got.err);
        if !shell_ok {
            assert_eq!(got.code, 1, "{}", got.err);
        }
    }
}
