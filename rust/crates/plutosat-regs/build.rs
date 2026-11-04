//! Generates `$OUT_DIR/regs.rs` from the register descriptions `regs/*.toml`
//! of the PlutoSAT repository: by default `../../../../regs` from this crate
//! (station/rust/crates/plutosat-regs -> PlutoSAT/regs), or the directory in
//! the environment variable `PLUTOSAT_REGS`.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

type R<T> = Result<T, String>;

fn regs_dir() -> PathBuf {
    if let Ok(d) = std::env::var("PLUTOSAT_REGS") {
        return PathBuf::from(d);
    }
    let m = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    m.join("../../../../regs")
}

fn get<'a>(t: &'a Table, k: &str, w: &str) -> R<&'a Value> {
    t.get(k).ok_or_else(|| format!("{w}: missing '{k}'"))
}
fn int(t: &Table, k: &str, w: &str) -> R<i64> {
    get(t, k, w)?.as_integer().ok_or_else(|| format!("{w}: '{k}' must be an integer"))
}
fn string(t: &Table, k: &str, w: &str) -> R<String> {
    Ok(get(t, k, w)?.as_str().ok_or_else(|| format!("{w}: '{k}' must be a string"))?.to_string())
}
fn opt_int(t: &Table, k: &str) -> Option<i64> {
    t.get(k).and_then(|v| v.as_integer())
}
fn tables<'a>(t: &'a Table, k: &str) -> R<Vec<&'a Table>> {
    match t.get(k) {
        None => Ok(vec![]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_table().ok_or_else(|| format!("'{k}' entries must be tables")))
            .collect(),
        Some(_) => Err(format!("'{k}' must be an array of tables")),
    }
}

fn access(s: &str, w: &str) -> R<&'static str> {
    Ok(match s {
        "rw" => "Rw",
        "ro" => "Ro",
        "wo" => "Wo",
        "w1c" => "W1c",
        "rc" => "Rc",
        _ => return Err(format!("{w}: bad access '{s}'")),
    })
}

fn check_name(n: &str, w: &str) -> R<()> {
    let ok = n.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && n.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(format!("{w}: name '{n}' must be UPPER_SNAKE"))
    }
}

/// lower-case module name, avoiding Rust keywords
fn module(n: &str) -> String {
    let l = n.to_ascii_lowercase();
    const KW: &[&str] = &[
        "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for", "if",
        "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static",
        "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "async", "await",
        "dyn", "abstract", "become", "box", "do", "final", "macro", "override", "priv", "typeof", "unsized",
        "virtual", "yield", "try", "gen", "map", "pkt", "core", "std",
    ];
    if KW.contains(&l.as_str()) {
        format!("{l}_")
    } else {
        l
    }
}

fn q(s: &str) -> String {
    format!("{s:?}")
}

/// Fields of a register: returns (names of the Field constants, module code)
fn fields(out: &mut String, regw: &str, reg: &Table, reg_access: &str, width: u32, pkt: bool) -> R<Vec<String>> {
    let mut names = vec![];
    let mut seen = HashSet::new();
    for f in tables(reg, "field")? {
        let name = string(f, "name", regw)?;
        let w = format!("{regw}.{name}");
        check_name(&name, &w)?;
        if !seen.insert(name.clone()) {
            return Err(format!("{w}: duplicate field"));
        }
        let bits = get(f, "bits", &w)?.as_array().ok_or(format!("{w}: bits = [lsb, msb]"))?;
        let (lsb, msb) = match bits.as_slice() {
            [a, b] => (a.as_integer().unwrap_or(-1), b.as_integer().unwrap_or(-1)),
            _ => return Err(format!("{w}: bits = [lsb, msb]")),
        };
        if !(0 <= lsb && lsb <= msb && msb < width as i64) {
            return Err(format!("{w}: bits [{lsb}, {msb}] outside 0..{}", width - 1));
        }
        let doc = string(f, "doc", &w)?;
        let signed = f.get("signed").and_then(|v| v.as_bool()).unwrap_or(false);
        let n = msb - lsb + 1;
        writeln!(out, "        /// [{msb}:{lsb}] {doc}").unwrap();
        if pkt {
            writeln!(
                out,
                "        pub const {name}: PktField = PktField {{ name: {}, lsb: {lsb}, width: {n}, signed: {signed}, doc: {} }};",
                q(&name),
                q(&doc)
            )
            .unwrap();
        } else {
            let acc = match f.get("access").and_then(|v| v.as_str()) {
                Some(a) => access(a, &w)?,
                None => reg_access,
            };
            writeln!(
                out,
                "        pub const {name}: Field = Field {{ name: {}, lsb: {lsb}, width: {n}, signed: {signed}, access: Access::{acc}, doc: {} }};",
                q(&name),
                q(&doc)
            )
            .unwrap();
        }
        if let Some(Value::Table(e)) = f.get("enum") {
            writeln!(out, "        pub mod {} {{", module(&name)).unwrap();
            for (k, v) in e {
                check_name(k, &w)?;
                let v = v.as_integer().ok_or(format!("{w}: enum values must be integers"))?;
                if v < 0 || v >= 1 << n {
                    return Err(format!("{w}: enum {k} = {v} does not fit"));
                }
                writeln!(out, "            pub const {k}: u32 = {v};").unwrap();
            }
            writeln!(out, "        }}").unwrap();
        }
        names.push(name);
    }
    Ok(names)
}

/// Registers of a core or array: Reg constants and field modules.
fn regs(out: &mut String, w: &str, list: &[&Table], limit: i64, used: &mut HashSet<String>) -> R<Vec<String>> {
    let mut names = vec![];
    for r in list {
        let name = string(r, "name", w)?;
        let rw = format!("{w} {name}");
        check_name(&name, &rw)?;
        let off = int(r, "offset", &rw)?;
        if off % 4 != 0 || off < 0 || off >= limit {
            return Err(format!("{rw}: bad offset {off:#x}"));
        }
        let acc = access(&string(r, "access", &rw)?, &rw)?;
        let doc = string(r, "doc", &rw)?;
        let reset = match opt_int(r, "reset") {
            Some(v) => format!("Some({:#x})", v as u32),
            None => "None".into(),
        };
        let m = module(&name);
        if !used.insert(name.clone()) || !used.insert(format!("mod {m}")) {
            return Err(format!("{rw}: name used twice"));
        }
        let mut fm = String::new();
        let fnames = fields(&mut fm, &rw, r, acc, 32, false)?;
        writeln!(out, "    /// {doc}").unwrap();
        writeln!(
            out,
            "    pub const {name}: Reg = Reg {{ name: {}, offset: {off:#x}, access: Access::{acc}, reset: {reset}, doc: {}, fields: &[{}] }};",
            q(&name),
            q(&doc),
            fnames.iter().map(|f| format!("{m}::{f}")).collect::<Vec<_>>().join(", ")
        )
        .unwrap();
        writeln!(out, "    #[allow(unused_imports)]\n    pub mod {m} {{\n        use crate::*;").unwrap();
        out.push_str(&fm);
        writeln!(out, "    }}").unwrap();
        names.push(name);
    }
    Ok(names)
}

fn gen_core(path: &Path) -> R<(String, String)> {
    let w = path.file_name().unwrap().to_string_lossy().to_string();
    let text = std::fs::read_to_string(path).map_err(|e| format!("{w}: {e}"))?;
    let spec: Table = text.parse().map_err(|e| format!("{w}: {e}"))?;
    let core = get(&spec, "core", &w)?.as_table().ok_or(format!("{w}: [core]"))?;
    let name = string(core, "name", &w)?;
    let size = int(core, "size", &w)?;
    let idv = |k: &str| -> R<(i64, i64)> {
        let t = get(core, k, &w)?.as_table().ok_or(format!("{w}: core.{k}"))?;
        Ok((int(t, "offset", &w)?, int(t, "value", &w)?))
    };
    let (id_off, id_val) = idv("id")?;
    let (ver_off, ver_val) = idv("version")?;
    let maps: Vec<String> = get(core, "maps", &w)?
        .as_array()
        .ok_or(format!("{w}: core.maps"))?
        .iter()
        .map(|v| v.as_str().unwrap_or("?").to_string())
        .collect();

    let mut o = String::new();
    let mut used = HashSet::new();
    writeln!(o, "/// {} (`{}`)", string(core, "title", &w)?, name).unwrap();
    writeln!(o, "#[allow(clippy::all)]\npub mod {} {{\n    #[allow(unused_imports)]\n    use crate::*;", name).unwrap();
    writeln!(o, "    /// UIO map indices\n    pub mod map {{").unwrap();
    for (i, m) in maps.iter().enumerate() {
        writeln!(o, "        pub const {}: usize = {i};", m.to_ascii_uppercase()).unwrap();
    }
    writeln!(o, "    }}").unwrap();

    let mut consts = vec![];
    for c in tables(&spec, "const")? {
        let n = string(c, "name", &w)?;
        check_name(&n, &w)?;
        let v = int(c, "value", &w)?;
        let d = string(c, "doc", &w)?;
        if !used.insert(n.clone()) {
            return Err(format!("{w}: const {n} name used twice"));
        }
        writeln!(o, "    /// {d}\n    pub const {n}: u32 = {v};").unwrap();
        consts.push(format!("Const {{ name: {}, value: {v}, doc: {} }}", q(&n), q(&d)));
    }

    let top = tables(&spec, "reg")?;
    let reg_names = regs(&mut o, &w, &top, size, &mut used)?;

    let mut arrays = vec![];
    for a in tables(&spec, "array")? {
        let an = string(a, "name", &w)?;
        let aw = format!("{w} array {an}");
        check_name(&an, &aw)?;
        let off = int(a, "offset", &aw)?;
        let stride = int(a, "stride", &aw)?;
        let count = int(a, "count", &aw)?;
        let doc = a.get("doc").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let m = module(&an);
        if !used.insert(format!("mod {m}")) {
            return Err(format!("{aw}: name used twice"));
        }
        if off + stride * count > size {
            return Err(format!("{aw}: beyond the register space"));
        }
        writeln!(o, "    /// {doc}\n    pub mod {m} {{\n        #[allow(unused_imports)]\n        use crate::*;").unwrap();
        let mut inner = String::new();
        let mut au = HashSet::new();
        let rn = regs(&mut inner, &aw, &tables(a, "reg")?, stride, &mut au)?;
        o.push_str(&inner.replace("\n    ", "\n        ").replacen("    ", "        ", 1));
        writeln!(
            o,
            "        pub const ARRAY: Array = Array {{ name: {}, offset: {off:#x}, stride: {stride:#x}, count: {count}, doc: {}, regs: &[{}] }};",
            q(&an),
            q(&doc),
            rn.join(", ")
        )
        .unwrap();
        writeln!(o, "        pub const COUNT: usize = {count};").unwrap();
        writeln!(o, "        /// Byte offset of register `r` of element `i`.\n        pub const fn at(i: usize, r: Reg) -> usize {{ ARRAY.at(i, r) }}").unwrap();
        writeln!(o, "    }}").unwrap();
        arrays.push(format!("{m}::ARRAY"));
    }

    let mut windows = vec![];
    for x in tables(&spec, "window")? {
        let n = string(x, "name", &w)?;
        let ww = format!("{w} window {n}");
        check_name(&n, &ww)?;
        let off = int(x, "offset", &ww)?;
        let words = int(x, "words", &ww)?;
        let count = opt_int(x, "count").unwrap_or(1);
        let stride = opt_int(x, "stride").unwrap_or(4 * words);
        let width = opt_int(x, "width").unwrap_or(32);
        let signed = x.get("signed").and_then(|v| v.as_bool()).unwrap_or(false);
        let acc = access(&string(x, "access", &ww)?, &ww)?;
        let doc = string(x, "doc", &ww)?;
        if !used.insert(n.clone()) {
            return Err(format!("{ww}: name used twice"));
        }
        if off + stride * (count - 1) + 4 * words > size || !(1..=32).contains(&width) {
            return Err(format!("{ww}: beyond the register space or bad width"));
        }
        writeln!(
            o,
            "    /// {doc}\n    pub const {n}: Window = Window {{ name: {}, offset: {off:#x}, stride: {stride:#x}, count: {count}, words: {words}, width: {width}, signed: {signed}, access: Access::{acc}, doc: {} }};",
            q(&n),
            q(&doc)
        )
        .unwrap();
        windows.push(n);
    }

    let pkts = tables(&spec, "packet")?;
    if !pkts.is_empty() {
        writeln!(o, "    /// DMA packet header words\n    pub mod pkt {{\n        #[allow(unused_imports)]\n        use crate::*;").unwrap();
        for p in pkts {
            let n = string(p, "name", &w)?;
            let pw = format!("{w} packet {n}");
            let width = int(p, "width", &pw)?;
            if width != 32 && width != 64 {
                return Err(format!("{pw}: width 32 or 64"));
            }
            writeln!(o, "        /// {}\n        pub mod {} {{\n        use crate::*;", string(p, "doc", &pw)?, module(&n)).unwrap();
            writeln!(o, "        pub const WIDTH: u32 = {width};").unwrap();
            fields(&mut o, &pw, p, "Ro", width as u32, true)?;
            writeln!(o, "        }}").unwrap();
        }
        writeln!(o, "    }}").unwrap();
    }

    writeln!(
        o,
        "    pub const CORE: Core = Core {{ name: {}, title: {}, uio: {}, size: {size:#x}, id_offset: {id_off:#x}, id_value: {:#x}, version_offset: {ver_off:#x}, version_value: {:#x}, rtl: {}, maps: &[{}], regs: &[{}], arrays: &[{}], windows: &[{}], consts: &[{}] }};",
        q(&name),
        q(&string(core, "title", &w)?),
        q(&string(core, "uio", &w)?),
        id_val as u32,
        ver_val as u32,
        q(&string(core, "rtl", &w)?),
        maps.iter().map(|m| q(m)).collect::<Vec<_>>().join(", "),
        reg_names.join(", "),
        arrays.join(", "),
        windows.join(", "),
        consts.join(", ")
    )
    .unwrap();
    writeln!(o, "}}").unwrap();
    Ok((name, o))
}

fn main() {
    let dir = regs_dir();
    println!("cargo:rerun-if-env-changed=PLUTOSAT_REGS");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect(),
        Err(e) => panic!(
            "plutosat-regs: cannot read the register descriptions in {} ({e}); \
             build inside the PlutoSAT checkout or set PLUTOSAT_REGS",
            dir.display()
        ),
    };
    files.sort();
    let mut code = String::from("// Generated by plutosat-regs/build.rs; do not edit.\n");
    let mut names = vec![];
    for f in &files {
        println!("cargo:rerun-if-changed={}", f.display());
        match gen_core(f) {
            Ok((n, c)) => {
                code.push_str(&c);
                names.push(n);
            }
            Err(e) => panic!("plutosat-regs: {e}"),
        }
    }
    writeln!(
        code,
        "/// All cores found in regs/*.toml\npub const ALL: &[&Core] = &[{}];",
        names.iter().map(|n| format!("&{n}::CORE")).collect::<Vec<_>>().join(", ")
    )
    .unwrap();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("regs.rs");
    std::fs::write(out, code).unwrap();
}
