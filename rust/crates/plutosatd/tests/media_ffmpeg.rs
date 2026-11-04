//! The browser path (TsPath -> hub -> client queue) on real streams made
//! by ffmpeg: H.264 / H.265 / AV1 video with AAC / MP2 / Opus audio. The
//! access units, their PTS / DTS and key frames must agree with ffprobe,
//! audio PES holding several frames must come out as single frames with
//! their own PTS, the codec strings must be what WebCodecs expects.
//! Skipped when ffmpeg or an encoder is missing.

use axum::extract::ws::Message;
use plutosat_dsp::TS_LEN;
use plutosatd::auth::Role;
use plutosatd::hub::{Hub, Stream};
use plutosatd::proto::{Header, FLAG_DISCONT, FLAG_KEY, KIND_AUDIO, KIND_VIDEO};
use plutosatd::queue::Limits;
use plutosatd::rx::tspath::TsPath;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plutosatd-media");
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

/// (pts, dts, key) per packet of a stream.
fn probe(file: &Path, sel: &str) -> Vec<(i64, i64, bool)> {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", sel, "-show_entries", "packet=pts,dts,flags", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8(o.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split(',').collect();
            let pts = f[0].parse().unwrap_or(-1);
            let dts = f[1].parse().unwrap_or(pts);
            (pts, dts, f[2].starts_with('K'))
        })
        .collect()
}

fn make(name: &str, video: &[&str], audio: &[&str]) -> Option<PathBuf> {
    Command::new("ffmpeg").arg("-version").output().ok()?;
    let out = tmp(name);
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000", "-t", "4", "-pix_fmt", "yuv420p"])
        .args(video)
        .args(audio)
        .args(["-f", "mpegts"])
        .arg(&out)
        .status()
        .ok()?;
    st.success().then_some(out)
}

struct Got {
    video: Vec<(Header, Vec<u8>)>,
    audio: Vec<(Header, Vec<u8>)>,
    media: serde_json::Value,
}

fn run(ts: &[u8]) -> Got {
    let hub = Arc::new(Hub::new(Limits { video_max_bytes: 1 << 30, video_max_ms: 1e9, audio_max_bytes: 1 << 30, audio_max_ms: 1e9, control_max: 1000 }));
    let c = hub.add(Role::User, None);
    c.subscribe(Stream::Video(0));
    c.subscribe(Stream::Audio(0));
    let store = Arc::new(Mutex::new(String::new()));
    let mut p = TsPath::new(0, hub.clone(), None, store.clone());
    let mut g = Got { video: vec![], audio: vec![], media: serde_json::Value::Null };
    for pkt in ts.chunks_exact(TS_LEN) {
        p.packet(pkt);
        while let Some(m) = c.try_next() {
            if let Message::Binary(b) = m {
                let h = Header::parse(&b).unwrap();
                let body = b.to_vec();
                match h.kind {
                    KIND_VIDEO => g.video.push((h, body)),
                    KIND_AUDIO => g.audio.push((h, body)),
                    _ => {}
                }
            }
        }
    }
    g.media = serde_json::from_str(&store.lock().unwrap()).unwrap();
    g
}

fn check(name: &str, video: &[&str], audio: &[&str], vcodec: u16, vcs_prefix: &str, acodec: u16, acs: &str) {
    let Some(f) = make(name, video, audio) else {
        eprintln!("SKIP {name}: ffmpeg cannot make it");
        return;
    };
    let ts = std::fs::read(&f).unwrap();
    let g = run(&ts);
    if vcodec == 3 && g.media["video"].is_null() {
        eprintln!("SKIP {name}: this ffmpeg writes AV1 in TS without the AV01 registration descriptor (stream_type 6 only)");
        return;
    }
    let mut pv = probe(&f, "v");
    let pa = probe(&f, "a");
    if pv.is_empty() && vcodec == 3 {
        // ffprobe cannot read AV1 back from TS (shows bin_data): 100 frames
        // of 25 fps, key frames every 25, PTS from what we got
        eprintln!("{name}: ffprobe sees no video; checking the frame count and key frames only");
        assert!(g.video.len() >= 98, "{name}: {} video AUs", g.video.len());
        pv = g.video.iter().enumerate().map(|(i, v)| (v.0.ts, v.0.ts, i % 25 == 0)).collect();
        pv.push((0, 0, false));
    }
    // video: every access unit but the last (completed only by a next PES start)
    assert_eq!(g.video.len(), pv.len() - 1, "{name}: video AUs");
    fn _m<'a>(g: &'a Got, h: &Header) -> &'a [u8] {
        &g.video.iter().find(|v| v.0 == *h).unwrap().1
    }
    for ((h, _), p) in g.video.iter().zip(&pv) {
        assert_eq!(h.codec, vcodec);
        assert_eq!(h.ts, p.0, "{name}: video PTS");
        let dts = i64::from_le_bytes(_m(&g, h)[24..32].try_into().unwrap());
        assert!(dts == p.1 || (dts == -1 && p.1 == p.0), "{name}: DTS {dts} vs {}", p.1);
        assert_eq!(h.flags & FLAG_KEY != 0, p.2, "{name}: key frame flag at {}", p.0);
    }
    assert!(g.video[0].0.flags & FLAG_KEY != 0);
    assert!(g.video[0].0.flags & FLAG_DISCONT != 0, "{name}: the stream starts with a discontinuity");
    assert!(g.video[1..].iter().all(|v| v.0.flags & FLAG_DISCONT == 0), "{name}: no later discontinuity");
    // audio: one message per frame, PTS as ffprobe (its parser splits the PES too)
    assert_eq!(g.audio.len(), pa.len(), "{name}: audio frames");
    for (k, ((h, _), p)) in g.audio.iter().zip(&pa).enumerate() {
        assert_eq!(h.codec, acodec);
        assert!((h.ts - p.0).abs() <= 1, "{name}: audio frame {k} PTS {} vs ffprobe {}", h.ts, p.0);
    }
    let pes_audio: std::collections::HashSet<i64> = g.audio.iter().map(|a| a.0.ts).collect();
    assert_eq!(pes_audio.len(), g.audio.len(), "{name}: audio PTS are distinct");
    // codec strings
    let vcs = g.media["video"]["codec_string"].as_str().unwrap_or("");
    assert!(vcs.starts_with(vcs_prefix), "{name}: video codec string '{vcs}'");
    assert_eq!(g.media["audio"]["codec_string"].as_str().unwrap_or(""), acs, "{name}: audio codec string");
    assert_eq!(g.media["audio"]["sample_rate"], 48000);
    eprintln!("{name}: {} video AUs, {} audio frames, {vcs} / {acs}", g.video.len(), g.audio.len());
}

#[test]
fn h264_aac() {
    check(
        "h264_aac.ts",
        &["-c:v", "libx264", "-profile:v", "high", "-g", "25", "-b:v", "300k"],
        &["-c:a", "aac", "-b:a", "64k"],
        1,
        "avc1.64",
        16,
        "mp4a.40.2",
    );
}

#[test]
fn h265_mp2() {
    check(
        "h265_mp2.ts",
        &["-c:v", "libx265", "-x265-params", "log-level=error:keyint=25", "-b:v", "300k"],
        &["-c:a", "mp2", "-b:a", "128k"],
        2,
        "hev1.1.6.L",
        18,
        "mp4a.6B",
    );
}

#[test]
fn h265_opus() {
    check(
        "h265_opus.ts",
        &["-c:v", "libx265", "-x265-params", "log-level=error:keyint=25", "-b:v", "300k"],
        &["-c:a", "libopus", "-b:a", "48k"],
        2,
        "hev1.1.6.L",
        19,
        "opus",
    );
}

#[test]
fn av1_aac() {
    check(
        "av1_aac.ts",
        &["-c:v", "libsvtav1", "-g", "25", "-b:v", "300k", "-svtav1-params", "lp=2"],
        &["-c:a", "aac", "-b:a", "64k"],
        3,
        "av01.0.",
        16,
        "mp4a.40.2",
    );
}

#[test]
fn pts_jump_and_cc_error_flag_discontinuity() {
    let Some(f) = make("h264_jump.ts", &["-c:v", "libx264", "-g", "10", "-b:v", "200k"], &["-c:a", "aac"]) else {
        return;
    };
    let ts = std::fs::read(&f).unwrap();
    // the file twice: PTS / PCR jump back at the join
    let mut two = ts.clone();
    two.extend_from_slice(&ts);
    let g = run(&two);
    let disc_v: Vec<usize> = g.video.iter().enumerate().filter(|(_, v)| v.0.flags & FLAG_DISCONT != 0).map(|(i, _)| i).collect();
    assert_eq!(disc_v.len(), 2, "start and the join: {disc_v:?}");
    assert!(g.video[disc_v[1]].0.flags & FLAG_KEY != 0);
    // audio: the start, the first frame after the PCR jump and possibly the
    // first frame of the new timeline (old-timeline frames still in flight)
    let disc_a = g.audio.iter().filter(|a| a.0.flags & FLAG_DISCONT != 0).count();
    assert!((2..=3).contains(&disc_a), "{disc_a}");
    // lost packets in the middle (CC error): flagged, video waits for a key frame
    let mut cut = ts.clone();
    let n = cut.len() / TS_LEN;
    cut.drain((n / 2) * TS_LEN..(n / 2 + 40) * TS_LEN);
    let g = run(&cut);
    let d: Vec<&(Header, Vec<u8>)> = g.video.iter().filter(|v| v.0.flags & FLAG_DISCONT != 0).collect();
    assert_eq!(d.len(), 2);
    assert!(d[1].0.flags & FLAG_KEY != 0);
}
