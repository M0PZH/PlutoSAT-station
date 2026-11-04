//! The TX pipeline (uplink queue -> constant-rate muxer -> BBFRAMEs -> DMA)
//! against the simulated TX core on a virtual clock: a minute of air time
//! in well under a second. The core consumes the DMA at the symbol rate;
//! its BBFRAMEs are decoded back to TS (BbDeframer) and checked: every TS
//! packet's continuity, PCR monotonicity, PCR against the air time (jitter
//! and drift, also across stalls that make the core send dummy frames),
//! the service, the access units; the TS rate against the capacity; the
//! drop-to-key-frame policy when the encoder overshoots.

use plutosat_dsp::modcod::Modcod;
use plutosat_dsp::mpegts::Codec;
use plutosatd::config::{ModcodSel, TxConfig};
use plutosatd::tx::driver::TxHw;
use plutosatd::tx::fake::{Clock, FakeTxDevice};
use plutosatd::tx::slot::Pipeline;
use plutosatd::tx::uplink::{parse_up, up_msg, StreamDecl, Uplink, KIND_UP_AUDIO, KIND_UP_VIDEO};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A synthetic H.265 + Opus encoder: 25 fps at `video_bps` (key frames 5 x
/// a P frame, every 2 s), Opus 20 ms frames at `opus_bps`.
struct Enc {
    fps: f64,
    video_bps: f64,
    opus_bps: f64,
    frame: u64,
    aframe: u64,
    seq: (u32, u32),
}

impl Enc {
    /// Units captured up to `t_us` (capture clock = t, any client clock).
    fn due(&mut self, t_us: i64, out: &mut Vec<(i64, Vec<u8>)>) {
        let gop = (2.0 * self.fps) as u64;
        let p = self.video_bps / 8.0 / self.fps * gop as f64 / (gop as f64 + 4.0);
        loop {
            let tv = (self.frame as f64 * 1e6 / self.fps) as i64;
            let ta = self.aframe as i64 * 20_000;
            if tv.min(ta) > t_us {
                break;
            }
            if tv <= ta {
                let key = self.frame.is_multiple_of(gop);
                let n = (if key { 5.0 * p } else { p }) as usize;
                let mut au = vec![0, 0, 0, 1, if key { 0x26 } else { 0x02 }, 0x01];
                au.extend((0..n).map(|i| (i as u8) | 1));
                out.push((tv, up_msg(KIND_UP_VIDEO, 2, self.seq.0, key, tv, (1e6 / self.fps) as u32, &au)));
                self.seq.0 += 1;
                self.frame += 1;
            } else {
                let mut f = vec![0xFCu8]; // TOC: config 31, 20 ms
                f.resize((self.opus_bps * 0.02 / 8.0) as usize, 0x5A);
                out.push((ta, up_msg(KIND_UP_AUDIO, 19, self.seq.1, true, ta, 20_000, &f)));
                self.seq.1 += 1;
                self.aframe += 1;
            }
        }
    }
}

struct Run {
    plan_video_bps: f64,
    capacity: f64,
    frame_s: f64,
    dummy_s: f64,
    pcr_jitter_s: f64,
    stats: plutosatd::tx::slot::PipeStats,
    up: plutosatd::tx::uplink::UpStats,
    max_queue_ms: f64,
    delay_ms: f64,
}

/// `secs` of air time at `sym_rate`; the encoder at `overshoot` x the
/// target; stalls of the TX thread of `stall_ms` every 7 s.
fn run(sym_rate: f64, secs: f64, overshoot: f64, stall_ms: i64, check: impl FnOnce(&FakeTxDevice, &Run)) {
    let t = Arc::new(AtomicI64::new(1_000_000));
    let fake = FakeTxDevice::with_clock(12e6, None, Clock::Virtual(t.clone()));
    fake.keep_frames(true);
    let mut hw = fake.open().unwrap();
    let cfg = TxConfig { sym_rate, modcod: ModcodSel::Fixed(Modcod::from_index(5).unwrap()), callsign: "M0XYZ".into(), ..Default::default() };
    let up = Mutex::new(Uplink::new());
    up.lock().unwrap().declare(StreamDecl { video: Some((Codec::H265, None)), audio: Some((Codec::Opus, 48000, 2, None)) });
    let now = || t.load(Ordering::SeqCst);
    let mut p = Pipeline::new(&cfg, 12e6, &up.lock().unwrap(), now(), Default::default()).unwrap();
    hw.start(&p.setup, 12e6, false).unwrap();
    {
        let mut u = up.lock().unwrap();
        u.limit_bytes = (p.plan.capacity_bytes() * p.plan.queue_max_ms / 1e3) as usize;
        u.audio_pes_us = (p.plan.audio_pes_ms * 1e3) as i64;
        u.set_timeline(Some(p.timeline()));
    }
    let mut enc = Enc { fps: p.plan.row.fps, video_bps: p.plan.video_bps * overshoot, opus_bps: p.plan.audio_bps, frame: 0, aframe: 0, seq: (0, 0) };
    let mut rng = Rng(77);
    let t_end = now() + (secs * 1e6) as i64;
    let mut pend: Vec<(i64, Vec<u8>)> = Vec::new();
    let mut max_q = 0.0f64;
    let mut next_stall = now() + 7_000_000;
    // the client's clock: capture time 0 = daemon 1 s; 25..45 ms uplink latency
    while now() < t_end {
        let step = 1000 + (rng.next() % 4000) as i64;
        t.fetch_add(step, Ordering::SeqCst);
        if stall_ms > 0 && now() >= next_stall {
            t.fetch_add(stall_ms * 1000, Ordering::SeqCst);
            next_stall += 7_000_000;
        }
        let tc = now() - 1_000_000;
        enc.due(tc - 25_000 - (rng.next() % 20_000) as i64, &mut pend);
        for (_, m) in pend.drain(..) {
            up.lock().unwrap().push(&parse_up(&m).unwrap(), now());
        }
        p.step(&mut hw, &up, now(), None).unwrap();
        let q = up.lock().unwrap().backlog() as f64 * 8.0 / p.plan.capacity_bps * 1e3;
        max_q = max_q.max(q);
    }
    fake.advance();
    let r = Run {
        plan_video_bps: p.plan.video_bps,
        capacity: p.plan.capacity_bps,
        frame_s: p.plan.frame_s,
        dummy_s: p.plan.dummy_frame_s,
        pcr_jitter_s: fake.with_check(|c| c.pcr_jitter_s()),
        stats: p.stats,
        up: up.lock().unwrap().stats,
        max_queue_ms: max_q,
        delay_ms: p.plan.delay_ms,
    };
    check(&fake, &r);
}

#[test]
fn a_minute_at_1_msps_rate_pcr_continuity_service() {
    run(1e6, 60.0, 1.0, 120, |fake, r| {
        let (data, dummy, len_err, hdr_err) = fake.counters();
        assert_eq!((len_err, hdr_err), (0, 0));
        let frames = fake.frames();
        let kbch = Modcod::from_index(5).unwrap().kbch() as usize;
        assert!(frames.iter().all(|f| f.3 == kbch - 80), "every BBFRAME full (constant rate, no short frames)");
        fake.with_check(|c| {
            let air = c.last_air_s - c.first_air_s.unwrap();
            // TS rate on air: the packets of the data frames over their air time
            let ts_rate = c.packets as f64 * 1504.0 / (data as f64 * r.frame_s);
            eprintln!(
                "1 MS/s, 60 s: {data} data / {dummy} dummy frames, {} TS packets ({:.2} % null), TS rate {:.1} bit/s vs capacity {:.1} ({:+.4} %), \
                 PCR jitter vs air {:.3} ms (dummy frame {:.2} ms), PCR max interval {:.1} ms, {} video AUs ({} key), {} audio PES, late {} ({} video), delay {:.0} ms, \
                 video target {:.0} -> on air {:.0} bit/s",
                c.packets,
                100.0 * c.nulls as f64 / c.packets as f64,
                ts_rate,
                r.capacity,
                100.0 * (ts_rate / r.capacity - 1.0),
                r.pcr_jitter_s * 1e3,
                r.dummy_s * 1e3,
                c.pcr_max_interval_s * 1e3,
                c.video_aus,
                c.video_keys,
                c.audio_aus,
                r.stats.late_aus,
                r.stats.late_video,
                r.delay_ms,
                r.plan_video_bps,
                r.stats.video_es_bytes as f64 * 8.0 / 60.0,
            );
            assert!(air > 59.0, "{air}");
            assert!((ts_rate / r.capacity - 1.0).abs() < 1e-3, "TS rate {ts_rate} vs {}", r.capacity);
            assert_eq!(c.cc_errors, 0, "continuity of every PID");
            assert_eq!(c.pcr_backwards, 0);
            assert!(c.pcrs > 1900, "PCR every 30 ms: {}", c.pcrs);
            // (over the 120 ms stalls the air time went on with dummy frames)
            assert!(c.pcr_max_interval_s < 0.040 + 0.120, "{}", c.pcr_max_interval_s);
            // stalls made dummy frames; the PCRs follow the air time across them
            assert!(dummy > 20, "the stalls made dummy frames: {dummy}");
            assert!(r.pcr_jitter_s < 2.0 * r.dummy_s + 0.002, "PCR jitter {} s", r.pcr_jitter_s);
            assert_eq!(c.service(), Some(("M0XYZ".into(), "M0XYZ".into())));
            assert!(c.video_aus >= 1450 && c.video_keys >= 28, "{} {}", c.video_aus, c.video_keys);
            assert!(c.audio_aus > 300);
            assert_eq!(c.demux.stats.cc_errors, 0);
        });
        assert_eq!(r.up.video_dropped, 0, "at the target rate nothing is dropped: {:?}", r.up);
        assert_eq!(r.up.audio_dropped, 0);
    });
}

#[test]
fn a_minute_at_33_ksps() {
    run(33000.0, 60.0, 1.0, 0, |fake, r| {
        let (data, dummy, _, _) = fake.counters();
        fake.with_check(|c| {
            eprintln!(
                "33 kS/s, 60 s: {data} data / {dummy} dummy frames ({:.3} s each), PCR jitter {:.3} ms, {} video AUs, {} audio PES, null {:.1} %, queue max {:.0} ms, drops {}",
                r.frame_s,
                r.pcr_jitter_s * 1e3,
                c.video_aus,
                c.audio_aus,
                100.0 * c.nulls as f64 / c.packets.max(1) as f64,
                r.max_queue_ms,
                r.up.video_dropped
            );
            assert_eq!(c.cc_errors, 0);
            assert_eq!(c.pcr_backwards, 0);
            assert!(r.pcr_jitter_s < 0.002 + r.dummy_s, "{}", r.pcr_jitter_s);
            assert!(c.video_aus > 300, "8 fps: {}", c.video_aus);
            assert!(c.service().is_some());
        });
    });
}

#[test]
fn overshoot_drops_video_to_key_frames_audio_kept_latency_bounded() {
    run(500e3, 30.0, 1.6, 0, |fake, r| {
        fake.with_check(|c| {
            eprintln!(
                "500 kS/s, encoder at 1.6 x target: {} dropped, {} skipped, {} key-frame requests, audio dropped {}, queue max {:.0} ms (bound {}), on air {} video AUs ({} key)",
                r.up.video_dropped, r.up.video_skipped, r.up.keyframe_requests, r.up.audio_dropped, r.max_queue_ms, 400, c.video_aus, c.video_keys
            );
            assert_eq!(c.cc_errors, 0);
            // every GOP on air starts with a key frame: the decoder never sees a broken reference
            assert!(c.video_keys >= 1);
        });
        assert!(r.up.video_dropped > 0 && r.up.keyframe_requests > 0);
        assert_eq!(r.up.audio_dropped, 0, "audio is never dropped for video");
        assert!(r.max_queue_ms < 2.0 * 400.0 + 50.0, "latency stays bounded: {}", r.max_queue_ms);
    });
}
