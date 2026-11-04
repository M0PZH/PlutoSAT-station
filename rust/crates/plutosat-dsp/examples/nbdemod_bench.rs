//! Throughput of the narrowband demodulator: `cargo run --release
//! --example nbdemod_bench [seconds]`. Feeds noise plus tones at 48 kHz in
//! 1024-sample blocks (the way the FPGA ring is read) and reports the CPU
//! time per second of signal for each mode, i.e. the fraction of one core
//! a channel takes on this machine.

use plutosat_dsp::nbdemod::{Demod, DemodConfig, Mode, FS_IN};
use std::time::Instant;

fn main() {
    let secs: f64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(20.0);
    let n = (secs * FS_IN) as usize;
    let mut x = 0x2545F4914F6CDD1Du64;
    let mut iq = Vec::with_capacity(2 * n);
    for k in 0..n {
        let p = 2.0 * std::f64::consts::PI * 1234.0 * k as f64 / FS_IN;
        for v in [p.cos(), p.sin()] {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let noise = ((x >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 2000.0;
            iq.push((v * 3000.0 + noise) as i16);
        }
    }
    let cases: [(&str, DemodConfig); 7] = [
        ("USB 2.7k no AGC", DemodConfig { agc: plutosat_dsp::nbdemod::AgcConfig::manual(20.0), ..DemodConfig::ssb(Mode::Usb, 2700.0) }),
        ("USB 2.4k", DemodConfig::ssb(Mode::Usb, 2400.0)),
        ("USB 2.7k", DemodConfig::ssb(Mode::Usb, 2700.0)),
        ("LSB 3.0k", DemodConfig::ssb(Mode::Lsb, 3000.0)),
        ("CW 500", DemodConfig::cw(500.0)),
        ("CW 200", DemodConfig::cw(200.0)),
        ("USB 2.7k tuned", DemodConfig { tune_hz: 5000.0, ..DemodConfig::ssb(Mode::Usb, 2700.0) }),
    ];
    println!("{:>15}  {:>9}  {:>9}  {:>10}  {:>6}  {:>8}", "mode", "mult/smp", "LPF", "us per s", "% core", "delay ms");
    for (name, cfg) in cases {
        let mut d = Demod::new(cfg).unwrap();
        let mut out = Vec::with_capacity(n / 4 + 16);
        let t = Instant::now();
        for block in iq.chunks(2048) {
            d.process(block, &mut out);
        }
        let el = t.elapsed().as_secs_f64();
        let c = d.cost();
        std::hint::black_box(&out);
        println!(
            "{:>15}  {:>9.0}  {:>4} taps @{:>5.0}  {:>10.0}  {:>6.3}  {:>8.1}",
            name,
            c.mults,
            c.lpf_taps,
            c.lpf_rate,
            el / secs * 1e6,
            el / secs * 100.0,
            c.delay_ms
        );
    }
}
