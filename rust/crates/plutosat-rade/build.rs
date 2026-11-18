//! Compiles the RADE C sources (csrc/sources.txt, from fetch-sources.sh)
//! for wasm32 with clang and links them whole into the crate; the wrapper's
//! functions (csrc/rade_wasm.h) are exported from the cdylib. Nothing to do
//! on other targets.
//!
//! Environment: RADE_CC (default clang-18, then clang), RADE_AR (default
//! llvm-ar-18, then llvm-ar).
use std::path::PathBuf;
use std::process::Command;

fn find(var: &str, names: &[&str]) -> String {
    if let Ok(v) = std::env::var(var) {
        return v;
    }
    for n in names {
        if Command::new(n)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return n.to_string();
        }
    }
    panic!("{var}: none of {names:?} found");
}

fn main() {
    println!("cargo:rerun-if-changed=csrc");
    println!("cargo:rerun-if-changed=third_party/.complete");
    println!("cargo:rerun-if-env-changed=RADE_CC");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") {
        return;
    }
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let tp = here.join("third_party");
    if !tp.join(".complete").exists() {
        panic!(
            "RADE sources missing: run {}",
            here.join("fetch-sources.sh").display()
        );
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let cc = find("RADE_CC", &["clang-18", "clang"]);
    let ar = find("RADE_AR", &["llvm-ar-18", "llvm-ar"]);
    let csrc = here.join("csrc");
    let opus = tp.join("opus");
    let opus_inc: Vec<PathBuf> = ["dnn", "celt", "silk", "include", ""]
        .iter()
        .map(|d| opus.join(d))
        .collect();
    let common = [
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

    let list = std::fs::read_to_string(csrc.join("sources.txt")).unwrap();
    let mut srcs: Vec<(PathBuf, bool)> = list
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| (tp.join(l.trim()), l.starts_with("opus/")))
        .collect();
    for f in ["rade_wasm.c", "rade_v2_stub.c", "libc_shim.c"] {
        srcs.push((csrc.join(f), false));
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
        c.args(common)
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
