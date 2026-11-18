//! Real-time factors of the recorder's RADE parts (run on the board):
//!
//!   rade_bench SPEECH_16K.wav
//!
//! - front end on noise (search: the cost while nothing is on the air);
//! - front end on the over (sync: demodulation);
//! - RADE decoder network on the over's latents;
//! - FARGAN on the decoded features.
//!
//! Real-time factor = thread CPU time / audio time.
use plutosat_rade::native::*;
use std::time::Instant;

fn cpu_s() -> f64 {
    let mut t = libc_timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid struct
    unsafe { clock_gettime(3, &mut t) }; // CLOCK_THREAD_CPUTIME_ID
    t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
}

#[repr(C)]
struct libc_timespec {
    tv_sec: std::os::raw::c_long,
    tv_nsec: std::os::raw::c_long,
}
extern "C" {
    fn clock_gettime(clk: i32, t: *mut libc_timespec) -> i32;
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: rade_bench SPEECH_16K.wav");
    let b = std::fs::read(&path).unwrap();
    let speech: Vec<f32> = b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
    let (iq, sent) = encode_iq(&speech, None);
    let over: Vec<f32> = iq.iter().map(|v| v[0] * 0.5).collect();
    let over_s = over.len() as f64 / FS as f64;

    // noise only: 20 s
    let mut seed = 1u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        (seed >> 8) as f32 / 16777216.0 - 0.5
    };
    let noise: Vec<f32> = (0..20 * FS as usize).map(|_| 0.05 * rnd()).collect();
    let mut fe = FrontEnd::new();
    let mut steps = Vec::new();
    let c0 = cpu_s();
    fe.push_real(&noise, &mut steps);
    let fe_noise = (cpu_s() - c0) / 20.0;
    let synced_on_noise = steps.iter().filter(|s| s.synced).count();

    let mut fe = FrontEnd::new();
    steps.clear();
    let mut audio = vec![0f32; 8000];
    audio.extend_from_slice(&over);
    let c0 = cpu_s();
    fe.push_real(&audio, &mut steps);
    let fe_over = (cpu_s() - c0) / (audio.len() as f64 / FS as f64);

    let frames: Vec<&Frame> = steps.iter().filter_map(|s| s.frame.as_ref()).filter(|f| f.eoo.is_none()).collect();
    let mut dec = Decoder::new();
    let mut feats = vec![0f32; frames.len() * NFEAT];
    let c0 = cpu_s();
    for (i, f) in frames.iter().enumerate() {
        dec.frame(&f.z, &mut feats[i * NFEAT..(i + 1) * NFEAT]);
    }
    let t_dec = cpu_s() - c0;
    let mut pcm = vec![0f32; SPEECH_FRAME];
    let mut out = Vec::new();
    let w0 = Instant::now();
    let c0 = cpu_s();
    for f in feats.chunks_exact(FEAT_FRAME) {
        if dec.synth(f, &mut pcm) {
            out.extend_from_slice(&pcm);
        }
    }
    let t_syn = cpu_s() - c0;
    let wall = w0.elapsed().as_secs_f64();
    let dec_s = frames.len() as f64 * 0.12;
    let (loss, _) = feature_loss(&sent, &feats);
    println!("over {over_s:.2} s, {} frames, loss {loss:.3}, false syncs on noise {synced_on_noise}", frames.len());
    println!("RTF front end, noise (search) {fe_noise:.4}");
    println!("RTF front end, over (sync)    {fe_over:.4}");
    println!("RTF RADE decoder network       {:.4}", t_dec / dec_s);
    println!("RTF FARGAN                     {:.4} (wall {:.4})", t_syn / dec_s, wall / dec_s);
    println!("RTF batch decode total         {:.4}", (t_dec + t_syn) / dec_s);
}
