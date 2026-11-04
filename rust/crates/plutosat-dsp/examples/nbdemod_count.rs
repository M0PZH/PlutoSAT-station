//! Fixed workload for instruction counting under an emulator (A9 cost
//! estimate): `nbdemod_count MODE SECONDS`, MODE 0 = generate only,
//! 1 = USB 2.7k, 2 = CW 500, 3 = CW 200, 4 = USB 2.7k tuned.
use plutosat_dsp::nbdemod::{Demod, DemodConfig, Mode};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode: u32 = a[1].parse().unwrap();
    let secs: f64 = a[2].parse().unwrap();
    let cfg = match mode {
        2 => DemodConfig::cw(500.0),
        3 => DemodConfig::cw(200.0),
        4 => DemodConfig { tune_hz: 5000.0, ..DemodConfig::ssb(Mode::Usb, 2700.0) },
        _ => DemodConfig::ssb(Mode::Usb, 2700.0),
    };
    let mut d = Demod::new(cfg).unwrap();
    let mut x = 0x2545F4914F6CDD1Du64;
    let mut block = vec![0i16; 2048];
    let mut out = Vec::new();
    let mut acc = 0i64;
    for _ in 0..(secs * 48000.0 / 1024.0) as usize {
        for v in block.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *v = (x >> 52) as i16 - 2048;
        }
        if mode == 0 {
            acc += block[7] as i64;
            continue;
        }
        out.clear();
        d.process(&block, &mut out);
        acc += out.iter().map(|&v| v as i64).sum::<i64>();
    }
    println!("{acc}");
}
