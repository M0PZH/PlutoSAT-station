//! Compiles the RADE C sources (csrc/sources.txt, from fetch-sources.sh)
//! with clang:
//!
//! - wasm32: links them whole into the crate; the wrapper's functions
//!   (csrc/rade_wasm.h) are exported from the cdylib;
//! - other targets with the `native` feature (plutosatd's recorder): the
//!   same sources plus csrc/rade_rec.c, for the host or cross-compiled for
//!   the board (armv7, NEON), against the crate's own libc headers and the
//!   target's real libc;
//! - otherwise nothing.
//!
//! Environment: RADE_CC (default clang-18, then clang), RADE_AR (default
//! llvm-ar-18, then llvm-ar).
use std::path::PathBuf;
use std::process::Command;

fn find(var: &str, names: &[&str]) -> Option<String> {
    let given = std::env::var(var).ok();
    let names: Vec<String> = match given {
        Some(v) => vec![v],
        None => names.iter().map(|s| s.to_string()).collect(),
    };
    names
        .iter()
        .find(|n| {
            Command::new(n)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
        .map(|n| n.to_string())
}

/// Without the sources or clang: the wasm build fails; the native build
/// goes on without RADE (src/native.rs: `AVAILABLE` false, stubs) unless
/// PLUTOSAT_RADE_REQUIRED=1.
fn missing(wasm: bool, why: String) {
    let required = std::env::var("PLUTOSAT_RADE_REQUIRED").is_ok_and(|v| v == "1");
    if wasm || required {
        panic!("{why}");
    }
    println!("cargo:warning=plutosat-rade: {why}: building without native RADE (the recorder's RADE mode is unavailable)");
}

fn main() {
    println!("cargo:rerun-if-changed=csrc");
    // the directory (scanned: a restored tree with old times counts too) and the stamp
    println!("cargo:rerun-if-changed=third_party");
    println!("cargo:rerun-if-changed=third_party/.complete");
    println!("cargo:rerun-if-env-changed=RADE_CC");
    println!("cargo:rerun-if-env-changed=RADE_AR");
    println!("cargo:rerun-if-env-changed=PLUTOSAT_RADE_REQUIRED");
    println!("cargo::rustc-check-cfg=cfg(rade_c)");
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32");
    let native = std::env::var_os("CARGO_FEATURE_NATIVE").is_some();
    if !wasm && !native {
        return;
    }
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let tp = here.join("third_party");
    if !tp.join(".complete").exists() {
        return missing(wasm, format!("RADE sources missing (run {})", here.join("fetch-sources.sh").display()));
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let (Some(cc), Some(ar)) = (find("RADE_CC", &["clang-18", "clang"]), find("RADE_AR", &["llvm-ar-18", "llvm-ar"])) else {
        return missing(wasm, "clang (RADE_CC) or llvm-ar (RADE_AR) not found".into());
    };
    let csrc = here.join("csrc");
    let opus = tp.join("opus");
    let opus_inc: Vec<PathBuf> = ["dnn", "celt", "silk", "include", ""]
        .iter()
        .map(|d| opus.join(d))
        .collect();
    let target = std::env::var("TARGET").unwrap();
    let wasm_flags = [
        "--target=wasm32-unknown-unknown",
        "-O3",
        "-msimd128",
        "-mbulk-memory",
        "-mnontrapping-fptoint",
        "-msign-ext",
        "-ffp-contract=off",
        "-fno-stack-protector",
        "-std=gnu11",
        "-DHAVE_CONFIG_H",
        "-nostdlibinc",
        "-w",
    ];
    let mut common: Vec<String> = if wasm {
        wasm_flags.iter().map(|s| s.to_string()).collect()
    } else {
        // the target's libc provides malloc, string and maths functions;
        // the headers are the crate's own (no target sysroot needed)
        let mut v: Vec<String> = [
            "-O3",
            "-ffp-contract=off",
            "-fPIC",
            "-std=gnu11",
            "-DHAVE_CONFIG_H",
            "-DPLUTOSAT_RADE_NATIVE",
            "-ffreestanding",
            "-fbuiltin",
            "-nostdlibinc",
            "-w",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if target.starts_with("armv7") {
            // the board's Cortex-A9: opus's NEON kernels (dnn/vec_neon.h)
            v.extend(["--target=armv7-unknown-linux-musleabihf", "-mcpu=cortex-a9", "-mfpu=neon", "-mfloat-abi=hard"].map(String::from));
        } else {
            v.push(format!("--target={target}"));
            if target.starts_with("x86_64") {
                // generic C as the wasm build (no SSE/AVX dnn paths)
                v.extend(["-U__SSE2__", "-U__AVX__", "-U__SSE__"].map(String::from));
            }
        }
        v
    };
    if let Ok(extra) = std::env::var("RADE_CFLAGS") {
        common.extend(extra.split_whitespace().map(String::from));
    }
    println!("cargo:rerun-if-env-changed=RADE_CFLAGS");

    let list = std::fs::read_to_string(csrc.join("sources.txt")).unwrap();
    let mut srcs: Vec<(PathBuf, bool)> = list
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| (tp.join(l.trim()), l.starts_with("opus/")))
        .collect();
    let own: &[&str] = if wasm { &["rade_wasm.c", "rade_v2_stub.c", "libc_shim.c"] } else { &["rade_wasm.c", "rade_v2_stub.c", "rade_rec.c"] };
    for f in own {
        srcs.push((csrc.join(f), false));
    }
    if !wasm {
        // rade_rec.c's fast correlation
        srcs.push((tp.join("rade_c/src/kiss_fft.c"), false));
    }

    // compile in parallel (the weight tables are large)
    let mut children = Vec::new();
    let mut objs = Vec::new();
    for (i, (src, is_opus)) in srcs.iter().enumerate() {
        let obj = out.join(format!(
            "{i:02}-{}.o",
            src.file_stem().unwrap().to_string_lossy()
        ));
        let mut c = Command::new(&cc);
        c.args(&common)
            .arg("-isystem")
            .arg(csrc.join("libc"))
            .arg("-I")
            .arg(csrc.join("include"));
        if !is_opus {
            c.arg("-I").arg(&csrc).arg("-I").arg(tp.join("rade_c/src"));
        }
        for d in &opus_inc {
            c.arg("-I").arg(d);
        }
        c.arg("-c").arg(src).arg("-o").arg(&obj);
        children.push((src.clone(), c.spawn().expect("clang")));
        objs.push(obj);
    }
    for (src, mut ch) in children {
        assert!(
            ch.wait().unwrap().success(),
            "compiling {} failed",
            src.display()
        );
    }
    let lib = out.join("librade.a");
    let _ = std::fs::remove_file(&lib);
    let st = Command::new(&ar)
        .arg("crs")
        .arg(&lib)
        .args(&objs)
        .status()
        .expect("llvm-ar");
    assert!(st.success());
    println!("cargo:rustc-link-search=native={}", out.display());
    if !wasm {
        println!("cargo:rustc-cfg=rade_c");
        println!("cargo:rustc-link-lib=static=rade");
        if target.contains("-gnu") {
            println!("cargo:rustc-link-lib=m");
        }
        return;
    }
    println!("cargo:rustc-link-lib=static:+whole-archive=rade");

    // export the wrapper's API (every function declared in rade_wasm.h)
    let hdr = std::fs::read_to_string(csrc.join("rade_wasm.h")).unwrap();
    for name in exports(&hdr) {
        println!("cargo:rustc-link-arg=--export={name}");
    }
    println!("cargo:rustc-link-arg=-zstack-size=4194304");
}

fn exports(hdr: &str) -> Vec<String> {
    // the identifier before '(' on each prototype line
    hdr.lines()
        .filter(|l| l.trim_end().ends_with(");"))
        .filter_map(|l| {
            let head = &l[..l.find('(')?];
            let name = head
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .next()?;
            name.starts_with("radew_").then(|| name.to_string())
        })
        .collect()
}
