//! MPEG-TS demuxer and muxer against FFmpeg: real H.264 / H.265 / AV1 +
//! AAC streams made by ffmpeg are demuxed (access units, timestamps and
//! key frames must agree with ffprobe), remuxed at a constant rate, and
//! the result must parse and decode in ffmpeg without errors. Skipped when
//! ffmpeg / the encoder is not installed.

use plutosat_dsp::mpegts::{AccessUnit, Codec, Demux, MuxConfig, Muxer};
use plutosat_dsp::TS_LEN;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plutosat-dsp-mpegts");
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

/// (pts, dts, keyframe) of a stream per ffprobe.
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

fn demux(ts: &[u8]) -> (Demux, Vec<AccessUnit>) {
    let mut d = Demux::new();
    let mut aus = Vec::new();
    for p in ts.chunks_exact(TS_LEN) {
        d.push(p, &mut |au| aus.push(au));
    }
    d.flush(&mut |au| aus.push(au));
    (d, aus)
}

fn check(enc: &str, codec: Codec, extra: &[&str]) {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("SKIP: no ffmpeg");
        return;
    }
    let src = tmp(&format!("src_{enc}.ts"));
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000", "-t", "4", "-c:v", enc, "-g", "25"])
        .args(extra)
        .args(["-b:v", "300k", "-c:a", "aac", "-b:a", "64k", "-f", "mpegts"])
        .arg(&src)
        .status()
        .unwrap();
    if !st.success() {
        eprintln!("SKIP: ffmpeg cannot make {enc} in MPEG-TS");
        return;
    }
    let ts = std::fs::read(&src).unwrap();
    let (d, aus) = demux(&ts);
    assert_eq!(d.stats.cc_errors, 0);
    let pmt = d.pmt.clone().unwrap();
    let vpid = pmt.streams.iter().find(|e| e.codec.is_video()).unwrap().pid;
    let apid = pmt.streams.iter().find(|e| !e.codec.is_video()).unwrap().pid;
    assert_eq!(pmt.streams.iter().find(|e| e.pid == vpid).unwrap().codec, codec);
    let v: Vec<&AccessUnit> = aus.iter().filter(|a| a.pid == vpid).collect();
    let a: Vec<&AccessUnit> = aus.iter().filter(|a| a.pid == apid).collect();
    let pv = probe(&src, "v");
    assert_eq!(v.len(), pv.len(), "{enc}: video access units");
    for (au, p) in v.iter().zip(&pv) {
        assert_eq!(au.pts.unwrap() as i64, p.0);
        assert_eq!(au.dts.unwrap() as i64, p.1);
        assert_eq!(au.keyframe, p.2, "{enc}: key frame flag at pts {}", p.0);
    }
    assert!(pv.iter().filter(|p| p.2).count() >= 4);
    // ffmpeg packs several AAC frames per PES; we compare PES units
    assert!(!a.is_empty());

    // remux at a constant 1 Mbit/s, in real time order
    let rate = 1e6;
    let cfg = MuxConfig {
        rate_bps: rate,
        video: Some((0x100, codec)),
        audio: Some((0x101, Codec::Aac)),
        service: Some(("test".into(), enc.into())),
        ..Default::default()
    };
    let mut mux = Muxer::new(cfg);
    let mut order: Vec<&AccessUnit> = aus.iter().collect();
    order.sort_by_key(|a| a.dts.unwrap());
    let t0 = order[0].dts.unwrap();
    let mut out = Vec::new();
    for au in &order {
        let due = ((au.dts.unwrap() - t0) as f64 / 90000.0 * rate / 1504.0) as u64;
        if due > mux.packets() {
            mux.fill((due - mux.packets()) as usize, &mut out);
        }
        if au.pid == vpid {
            mux.push_video(&au.data, au.pts.unwrap(), au.dts, au.keyframe);
        } else {
            mux.push_audio(&au.data, au.pts.unwrap());
        }
    }
    mux.fill(4000, &mut out);
    let mine = tmp(&format!("remux_{enc}.ts"));
    std::fs::write(&mine, &out).unwrap();
    let pm = probe(&mine, "v");
    assert_eq!(pm.len(), pv.len());
    let off = pm[0].1 - pv[0].1;
    for (m, p) in pm.iter().zip(&pv) {
        assert_eq!((m.0 - off, m.1 - off, m.2), *p, "{enc}: remuxed timestamps / key frames");
    }
    let dec = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&mine).args(["-f", "null", "-"]).output().unwrap();
    let err = String::from_utf8_lossy(&dec.stderr);
    assert!(dec.status.success() && err.trim().is_empty(), "{enc}: ffmpeg decode errors: {err}");
    // our own demuxer reads it back too
    let (d2, aus2) = demux(&out);
    assert_eq!(d2.stats.cc_errors, 0);
    assert_eq!(d2.sdt.unwrap().name, enc);
    assert_eq!(aus2.iter().filter(|a| a.pid == 0x100).count(), v.len());
    assert_eq!(aus2.iter().filter(|a| a.pid == 0x101).count(), a.len());
}

#[test]
fn h264_ffmpeg() {
    check("libx264", Codec::H264, &["-bf", "2"]);
}

#[test]
fn h265_ffmpeg() {
    check("libx265", Codec::H265, &["-x265-params", "log-level=error"]);
}

/// AV1: real temporal units from an IVF file, key frames per ffprobe vs
/// `is_keyframe`, then through our muxer and demuxer; and FFmpeg's own
/// AV1 MPEG-TS (stream_type 0x06 private data without the 'AV01'
/// registration, which ffprobe itself reads as bin_data): our demuxer must
/// recognise it as AV1 and give back the same temporal units.
#[test]
fn av1_ffmpeg() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("SKIP: no ffmpeg");
        return;
    }
    let ivf = tmp("av1.ivf");
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25", "-t", "4", "-c:v", "libsvtav1", "-g", "25", "-b:v", "300k", "-f", "ivf"])
        .arg(&ivf)
        .status()
        .unwrap();
    if !st.success() {
        eprintln!("SKIP: no AV1 encoder");
        return;
    }
    let b = std::fs::read(&ivf).unwrap();
    let hl = u16::from_le_bytes([b[6], b[7]]) as usize;
    let mut pos = hl;
    let mut tus = Vec::new();
    while pos + 12 <= b.len() {
        let n = u32::from_le_bytes(b[pos..pos + 4].try_into().unwrap()) as usize;
        let ts = u64::from_le_bytes(b[pos + 4..pos + 12].try_into().unwrap());
        tus.push((ts, b[pos + 12..pos + 12 + n].to_vec()));
        pos += 12 + n;
    }
    let pv = probe(&ivf, "v");
    assert_eq!(tus.len(), pv.len());
    for (k, ((_, tu), p)) in tus.iter().zip(&pv).enumerate() {
        assert_eq!(plutosat_dsp::mpegts::is_keyframe(Codec::Av1, tu), p.2, "AV1 temporal unit {k}");
    }
    assert!(pv.iter().filter(|p| p.2).count() >= 4);
    let mut mux = Muxer::new(MuxConfig { rate_bps: 1e6, video: Some((0x100, Codec::Av1)), audio: None, ..Default::default() });
    let mut out = Vec::new();
    for (k, (_, tu)) in tus.iter().enumerate() {
        let pts = k as u64 * 3600;
        mux.push_video(tu, pts, None, plutosat_dsp::mpegts::is_keyframe(Codec::Av1, tu));
        mux.fill((1e6 / 25.0 / 1504.0) as usize, &mut out);
    }
    mux.fill(2000, &mut out);
    let (d, aus) = demux(&out);
    assert_eq!(d.pmt.unwrap().streams[0].codec, Codec::Av1);
    assert_eq!(aus.len(), tus.len());
    for ((_, tu), (au, p)) in tus.iter().zip(aus.iter().zip(&pv)) {
        assert_eq!(&au.data, tu);
        assert_eq!(au.keyframe, p.2);
    }

    // FFmpeg's AV1 in MPEG-TS, the same temporal units (stream copy) plus AAC
    let ffts = tmp("av1_ffmpeg.ts");
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&ivf)
        .args(["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000", "-t", "4", "-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac", "-f", "mpegts"])
        .arg(&ffts)
        .status()
        .unwrap();
    assert!(st.success());
    let (d, aus) = demux(&std::fs::read(&ffts).unwrap());
    let pmt = d.pmt.clone().unwrap();
    let v = pmt.streams.iter().find(|e| e.stream_type == 0x06).expect("AV1 as stream_type 0x06");
    assert_eq!(v.codec, Codec::Other(0x06), "ffmpeg writes no registration descriptor");
    assert_eq!(d.codec(v.pid), Some(Codec::Av1));
    let a_pid = pmt.streams.iter().find(|e| e.codec == Codec::Aac).unwrap().pid;
    assert_eq!(d.codec(a_pid), Some(Codec::Aac));
    let vaus: Vec<&AccessUnit> = aus.iter().filter(|a| a.pid == v.pid).collect();
    assert_eq!(vaus.len(), tus.len());
    // the first access unit is decided before the stream is recognised
    assert_eq!(vaus[0].codec, Codec::Av1);
    for (k, ((_, tu), (au, p))) in tus.iter().zip(vaus.iter().zip(&pv)).enumerate() {
        assert_eq!(&au.data, tu, "temporal unit {k}");
        assert_eq!(au.codec, Codec::Av1);
        assert_eq!(au.keyframe, p.2, "key frame flag of temporal unit {k}");
    }
    assert!(aus.iter().any(|a| a.pid == a_pid));
}
