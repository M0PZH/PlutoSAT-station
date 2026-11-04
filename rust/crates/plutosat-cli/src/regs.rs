//! `plutosat regs`: inspect the PL cores through the generated register maps.
//!
//!   regs                       list the cores and whether they are present
//!   regs CORE                  dump the readable registers with their fields
//!   regs CORE NAME             read one register (NAME or ARRAY[i].NAME)
//!   regs CORE NAME VALUE       write it (takes the core's lock)

use crate::common::*;
use plutosat_hw::{CoreDev, LockMode, RegIo, SysRoot, Uio};
use plutosat_regs::{Access, Core, Reg, ALL};

#[derive(clap::Args, Clone, Debug)]
pub struct RegsArgs {
    /// core name (dvbs2_tx, dvbs2_rx, rx_awgn, nbiq, ...) or UIO name
    pub core: Option<String>,
    /// register
    pub reg: Option<String>,
    /// value to write
    #[arg(value_parser = parse_u32)]
    pub value: Option<u32>,
}

fn find(name: &str) -> Res<&'static Core> {
    ALL.iter()
        .copied()
        .find(|c| c.name == name || c.uio == name)
        .ok_or_else(|| CliError { code: 2, msg: format!("unknown core {name}") })
}

/// Reading has no side effect (no read-clear, no auto-increment).
fn safe_to_read(r: &Reg) -> bool {
    r.access.readable() && r.access != Access::Rc && !r.doc.contains("++")
}

fn show(r: &Reg, off: usize, v: u32) {
    print!("0x{off:03X} {:<16} 0x{v:08X} {v:>10}", r.name);
    let f: Vec<String> = r
        .fields
        .iter()
        .filter(|f| f.access.readable())
        .map(|f| if f.signed { format!("{}={}", f.name, f.get_signed(v)) } else { format!("{}={}", f.name, f.get(v)) })
        .collect();
    if !f.is_empty() {
        print!("  {}", f.join(" "));
    }
    println!();
}

/// A 1.x DVB-S2 receiver behind the 2.0 register map: one slot, the 1.x
/// map at SLOT[0]'s offsets, an 8-bit address (0x1xx and 0x2xx alias it,
/// so the shared bank and SLOT[1] are not there).
fn rx_1x(core: &Core, d: &CoreDev) -> bool {
    core.name == "dvbs2_rx" && d.regs.read32(0) < plutosat_dsp::dvbs2::rx::VERSION_SLOTS
}

pub fn main(a: RegsArgs) -> Res<()> {
    let root = SysRoot::default();
    let Some(cn) = a.core else {
        for c in ALL {
            let st = match CoreDev::open_in(&root, c, LockMode::None) {
                Ok(d) => format!("uio{} version 0x{:08X}", d.uio.index, d.version()),
                Err(e) => e.to_string(),
            };
            println!("{:<10} {:<10} {}: {st}", c.name, c.uio, c.title);
        }
        return Ok(());
    };
    let core = find(&cn)?;
    let lock = if a.value.is_some() { LockMode::TryExclusive } else { LockMode::None };
    let d = CoreDev::open_in(&root, core, lock)?;
    let one_slot = rx_1x(core, &d);
    match (a.reg, a.value) {
        (None, _) => {
            if one_slot {
                println!("(RX core 1.x, version 0x{:08X}: slot 0 only, the 1.x map at SLOT[0])", d.regs.read32(0));
            }
            for r in core.regs.iter().filter(|r| safe_to_read(r) && !one_slot) {
                show(r, r.offset, d.regs.read32(r.offset));
            }
            for arr in core.arrays {
                for i in 0..if one_slot { 1 } else { arr.count } {
                    for r in arr.regs.iter().filter(|r| safe_to_read(r)) {
                        let off = arr.at(i, *r);
                        let mut rr = *r;
                        let name = format!("{}[{i}].{}", arr.name, r.name);
                        rr.name = Box::leak(name.into_boxed_str());
                        show(&rr, off, d.regs.read32(off));
                    }
                }
            }
            if let Ok(u) = Uio::open_in(&root, core.uio, LockMode::None) {
                for m in u.maps() {
                    println!("map{} {:<8} 0x{:08X} 0x{:X}", m.index, core.maps.get(m.index).unwrap_or(&"?"), m.addr, m.size);
                }
            }
        }
        (Some(rn), v) => {
            let (mut off, mut r) = core
                .resolve(&rn)
                .ok_or_else(|| CliError { code: 2, msg: format!("{}: no register {rn}", core.name) })?;
            if one_slot && off >= 0x100 {
                // 1.x: VERSION, ID, CTRL, SNAP_* ... are slot 0's (the 1.x map)
                (off, r) = core
                    .resolve(&format!("SLOT[0].{}", r.name))
                    .ok_or_else(|| CliError { code: 2, msg: format!("{rn}: not in an RX core 1.x (slot 0 only, the 1.x map at SLOT[0])") })?;
            }
            if let Some(v) = v {
                if !r.access.writable() {
                    return usage(format!("{} is read-only", r.name));
                }
                d.regs.write32(off, v);
            }
            if r.access.readable() {
                show(&r, off, d.regs.read32(off));
            }
        }
    }
    Ok(())
}
