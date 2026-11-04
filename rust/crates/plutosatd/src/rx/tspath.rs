//! What happens to the TS packets of a slot: UDP output, demultiplexing
//! (plutosat-dsp `Demux`) and the browser messages (video access units,
//! audio frames split from their PES with their own PTS, `rx.media`), with
//! the discontinuity rules of api.md 3.4.

use crate::config::UdpCfg;
use crate::hub::{Hub, Stream};
use crate::media::{codec_id, codec_name, opus_channels, split_audio, video_codec_string, AudioInfo};
use crate::proto::{self, FLAG_DISCONT};
use crate::queue::{pts_diff, Media};
use axum::body::Bytes;
use axum::extract::ws::Message;
use plutosat_dsp::mpegts::{AccessUnit, Codec, Demux, Packet};
use plutosat_dsp::TS_LEN;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// TS to UDP: up to 7 packets per datagram, flushed per BBFRAME.
pub struct UdpOut {
    sock: UdpSocket,
    dest: SocketAddr,
    per: usize,
    buf: Vec<u8>,
    pub datagrams: u64,
    pub errors: u64,
}

impl UdpOut {
    pub fn new(c: &UdpCfg) -> Result<UdpOut, String> {
        let dest = c
            .dest
            .to_socket_addrs()
            .map_err(|e| format!("{}: {e}", c.dest))?
            .next()
            .ok_or_else(|| format!("cannot resolve {}", c.dest))?;
        let sock = UdpSocket::bind(if dest.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).map_err(|e| e.to_string())?;
        sock.set_nonblocking(true).map_err(|e| e.to_string())?;
        if let SocketAddr::V4(a) = dest {
            if a.ip().is_multicast() {
                sock.set_multicast_ttl_v4(c.ttl).map_err(|e| e.to_string())?;
                if let Some(i) = &c.interface {
                    let ip: std::net::Ipv4Addr = i.parse().map_err(|_| format!("bad interface {i}"))?;
                    set_multicast_if(&sock, ip)?;
                }
            } else {
                sock.set_ttl(c.ttl.max(1)).map_err(|e| e.to_string())?;
            }
        }
        Ok(UdpOut { sock, dest, per: c.packets_per_datagram.clamp(1, 7), buf: Vec::with_capacity(7 * TS_LEN), datagrams: 0, errors: 0 })
    }

    pub fn push(&mut self, p: &[u8]) {
        self.buf.extend_from_slice(p);
        if self.buf.len() >= self.per * TS_LEN {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        match self.sock.send_to(&self.buf, self.dest) {
            Ok(_) => self.datagrams += 1,
            Err(_) => self.errors += 1,
        }
        self.buf.clear();
    }
}

fn set_multicast_if(sock: &UdpSocket, ip: std::net::Ipv4Addr) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let a = libc::in_addr { s_addr: u32::from_ne_bytes(ip.octets()) };
    // SAFETY: setsockopt with a valid in_addr of the right size
    let r = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &a as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        )
    };
    if r != 0 {
        return Err(format!("IP_MULTICAST_IF {ip}: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

const PCR_WRAP: i64 = (1i64 << 33) * 300;
/// A forward PTS / DTS step larger than this (90 kHz) is a jump.
const PTS_JUMP: i64 = 2 * 90_000;

/// The TS sink of a slot.
pub struct TsPath {
    slot: u8,
    /// The browser streams and the binary source byte: rxN.video /
    /// rxN.audio and N for a receive slot, txN.* and 0x80 + N for the TX
    /// preview.
    vstream: Stream,
    astream: Stream,
    source: u8,
    media_type: &'static str,
    hub: Arc<Hub>,
    pub udp: Option<UdpOut>,
    demux: Demux,
    aus: Vec<AccessUnit>,
    pub ts_packets: u64,
    /// Elementary streams in use: (PID, codec), and the PCR PID.
    video: Option<(u16, Codec)>,
    audio: Option<(u16, Codec)>,
    pcr_pid: Option<u16>,
    vcs: Option<String>,
    ainfo: AudioInfo,
    vseq: u32,
    aseq: u32,
    v_need_key: bool,
    v_discont: bool,
    a_discont: bool,
    last_pcr: Option<u64>,
    last_vdts: Option<u64>,
    last_apts: Option<u64>,
    /// Last continuity counter of the video / audio PID.
    cc: [Option<u8>; 2],
    media_json: String,
    /// Discontinuities signalled.
    pub discontinuities: u64,
    /// Receive time ([`proto::mono_us`]) of the DMA packet being processed.
    pub rx_us: i64,
    media_store: Arc<std::sync::Mutex<String>>,
    /// Timeline epoch of the slot (kept across restarts of the slot): +1 on
    /// every new timeline (acquisition, MODCOD / service change, PCR or PTS
    /// discontinuity); in every video / audio header.
    epoch: Arc<AtomicU32>,
    pending_epoch: bool,
    /// Counters for `GET /api/stats`.
    pub video_aus: u64,
    pub video_bytes: u64,
    pub video_skipped: u64,
    pub audio_frames: u64,
    pub audio_bytes: u64,
    pub pts_jumps: u64,
    pub cc_stream_errors: u64,
}

impl TsPath {
    pub fn new(slot: u8, hub: Arc<Hub>, udp: Option<UdpOut>, media_store: Arc<std::sync::Mutex<String>>) -> TsPath {
        TsPath {
            media_store,
            slot,
            vstream: Stream::Video(slot),
            astream: Stream::Audio(slot),
            source: slot,
            media_type: "rx.media",
            hub,
            udp,
            demux: Demux::new(),
            aus: Vec::new(),
            ts_packets: 0,
            video: None,
            audio: None,
            pcr_pid: None,
            vcs: None,
            ainfo: AudioInfo::default(),
            vseq: 0,
            aseq: 0,
            v_need_key: true,
            v_discont: true,
            a_discont: true,
            last_pcr: None,
            last_vdts: None,
            last_apts: None,
            cc: [None, None],
            media_json: String::new(),
            discontinuities: 0,
            rx_us: 0,
            epoch: Arc::new(AtomicU32::new(0)),
            pending_epoch: true,
            video_aus: 0,
            video_bytes: 0,
            video_skipped: 0,
            audio_frames: 0,
            audio_bytes: 0,
            pts_jumps: 0,
            cc_stream_errors: 0,
        }
    }

    /// The preview of TX slot `slot`: streams txN.video / txN.audio, source
    /// 0x80 + N, `tx.media` messages.
    pub fn for_tx(mut self) -> TsPath {
        self.vstream = Stream::TxVideo(self.slot);
        self.astream = Stream::TxAudio(self.slot);
        self.source = crate::hub::TX_SOURCE + self.slot;
        self.media_type = "tx.media";
        self
    }

    /// Whether anyone watches its video or audio.
    pub fn watched(&self) -> bool {
        self.hub.subscribed(self.vstream) || self.hub.subscribed(self.astream)
    }

    /// Use the slot's epoch counter (it continues across restarts).
    pub fn with_epoch(mut self, e: Arc<AtomicU32>) -> TsPath {
        self.epoch = e;
        self
    }

    /// The current timeline epoch.
    pub fn epoch(&self) -> u32 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// A new timeline starts: the next media message carries the next epoch.
    fn new_epoch(&mut self) {
        self.pending_epoch = true;
    }

    /// The epoch for a message going out now.
    fn take_epoch(&mut self) -> u32 {
        if std::mem::take(&mut self.pending_epoch) {
            self.epoch.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            self.epoch.load(Ordering::Relaxed)
        }
    }

    pub fn stats_json(&self) -> serde_json::Value {
        serde_json::json!({
            "slot": self.slot, "epoch": self.epoch(), "ts_packets": self.ts_packets,
            "video_aus": self.video_aus, "video_bytes": self.video_bytes, "video_skipped": self.video_skipped,
            "audio_frames": self.audio_frames, "audio_bytes": self.audio_bytes,
            "discontinuities": self.discontinuities, "pts_jumps": self.pts_jumps,
            "cc_errors": self.cc_errors(), "cc_stream_errors": self.cc_stream_errors,
            "service": self.service().map(|(n, p)| serde_json::json!({"name": n, "provider": p})),
        })
    }

    /// The timeline breaks here: flag the next audio frame and the next
    /// video key frame (video is skipped until then).
    pub fn discontinuity(&mut self) {
        if !(self.v_need_key && self.v_discont && self.a_discont) {
            self.discontinuities += 1;
        }
        self.v_need_key = true;
        self.v_discont = true;
        self.a_discont = true;
        self.last_vdts = None;
        self.last_apts = None;
        self.last_pcr = None;
        self.new_epoch();
    }

    pub fn cc_errors(&self) -> u64 {
        self.demux.stats.cc_errors
    }

    pub fn service(&self) -> Option<(String, String)> {
        self.demux.sdt.as_ref().map(|s| (s.name.clone(), s.provider.clone()))
    }

    /// One TS packet (188 bytes) from the deframer.
    pub fn packet(&mut self, p: &[u8]) {
        self.ts_packets += 1;
        if let Some(u) = self.udp.as_mut() {
            u.push(p);
        }
        if let Ok(pk) = Packet::parse(p) {
            let is_v = self.video.is_some_and(|v| v.0 == pk.pid);
            let is_a = self.audio.is_some_and(|a| a.0 == pk.pid);
            let disc_ind = pk.af.is_some_and(|a| a.discontinuity);
            if let Some(af) = pk.af {
                if af.discontinuity && (Some(pk.pid) == self.pcr_pid || is_v || is_a) {
                    self.discontinuity();
                }
                if let (Some(pcr), true) = (af.pcr, Some(pk.pid) == self.pcr_pid) {
                    if let Some(prev) = self.last_pcr {
                        let d = (pcr as i64 - prev as i64).rem_euclid(PCR_WRAP);
                        if d > 27_000_000 {
                            // backwards (a large d modulo the wrap) or a gap over 1 s
                            self.discontinuity();
                        }
                    }
                    self.last_pcr = Some(pcr);
                }
            }
            // continuity per elementary stream: lost packets break only that stream
            if (is_v || is_a) && !pk.payload.is_empty() {
                let k = is_a as usize;
                if let Some(prev) = self.cc[k] {
                    if pk.cc != (prev + 1) & 15 && pk.cc != prev && !disc_ind {
                        self.discontinuities += 1;
                        self.cc_stream_errors += 1;
                        if is_v {
                            self.v_need_key = true;
                            self.v_discont = true;
                        } else {
                            self.a_discont = true;
                        }
                    }
                }
                self.cc[k] = Some(pk.cc);
            }
        }
        let mut aus = std::mem::take(&mut self.aus);
        self.demux.push(p, &mut |au| aus.push(au));
        if self.video.is_none() && self.audio.is_none() || !aus.is_empty() {
            self.check_pmt();
        }
        for au in aus.drain(..) {
            self.access_unit(au);
        }
        self.aus = aus;
    }

    /// Flush the UDP datagram in progress (end of a BBFRAME).
    pub fn flush(&mut self) {
        if let Some(u) = self.udp.as_mut() {
            u.flush();
        }
    }

    fn pcr90(&self) -> Option<u64> {
        self.last_pcr.map(|p| p / 300)
    }

    /// Follow the PMT: the first video and the first audio stream.
    fn check_pmt(&mut self) {
        let Some(pmt) = self.demux.pmt.as_ref() else { return };
        let v = pmt.streams.iter().find(|e| e.codec.is_video()).map(|e| (e.pid, e.codec));
        let a = pmt
            .streams
            .iter()
            .find(|e| matches!(e.codec, Codec::Aac | Codec::AacLatm | Codec::MpegAudio | Codec::Opus | Codec::Ac3))
            .map(|e| (e.pid, e.codec));
        let pcr = Some(pmt.pcr_pid);
        if v != self.video || a != self.audio || pcr != self.pcr_pid {
            let first = self.video.is_none() && self.audio.is_none();
            if let Some((_, Codec::Opus)) = a {
                let desc = pmt.streams.iter().find(|e| Some(e.pid) == a.map(|x| x.0)).map(|e| e.descriptors.clone());
                self.ainfo = AudioInfo { channels: desc.and_then(|d| opus_channels(&d)).unwrap_or(0), ..Default::default() };
            } else {
                self.ainfo = AudioInfo::default();
            }
            self.video = v;
            self.audio = a;
            self.pcr_pid = pcr;
            self.vcs = None;
            if !first {
                // service change
                self.discontinuity();
            }
            self.publish_media();
        }
    }

    /// The `rx.media` message.
    pub fn media_json(&self) -> serde_json::Value {
        let pmt = self.demux.pmt.as_ref();
        serde_json::json!({
            "type": self.media_type,
            "slot": self.slot,
            "program": pmt.map(|p| p.program),
            "service": self.service().map(|(n, p)| serde_json::json!({"name": n, "provider": p})),
            "pcr_pid": self.pcr_pid,
            "video": self.video.map(|(pid, c)| serde_json::json!({
                "pid": pid, "codec": codec_name(c), "codec_id": codec_id(c), "codec_string": self.vcs,
            })),
            "audio": self.audio.map(|(pid, c)| serde_json::json!({
                "pid": pid, "codec": codec_name(c), "codec_id": codec_id(c),
                "codec_string": self.ainfo.codec_string,
                "sample_rate": (self.ainfo.sample_rate > 0).then_some(self.ainfo.sample_rate),
                "channels": (self.ainfo.channels > 0).then_some(self.ainfo.channels),
            })),
        })
    }

    /// Publish `rx.media` to the A/V subscribers if it changed.
    pub fn publish_media(&mut self) {
        let j = self.media_json().to_string();
        if j != self.media_json {
            self.media_json = j.clone();
            *self.media_store.lock().unwrap() = j.clone();
            self.hub.publish_control(&[self.vstream, self.astream], Message::Text(j.into()));
        }
    }

    /// Re-check things that change slowly (SDT): called at the status rate.
    pub fn tick(&mut self) {
        self.check_pmt();
        self.publish_media();
    }

    fn access_unit(&mut self, au: AccessUnit) {
        if self.video.is_some_and(|v| v.0 == au.pid) {
            self.video_au(au);
        } else if self.audio.is_some_and(|a| a.0 == au.pid) {
            self.audio_au(au);
        }
    }

    fn video_au(&mut self, au: AccessUnit) {
        let codec = au.codec;
        if au.keyframe && self.vcs.is_none() {
            self.vcs = video_codec_string(codec, &au.data);
            if self.vcs.is_some() {
                self.publish_media(); // before the key frame goes out
            }
        }
        if let (Some(prev), Some(d)) = (self.last_vdts, au.dts.or(au.pts)) {
            let step = pts_diff(prev, d);
            if !(0..=PTS_JUMP).contains(&step) {
                // this stream's timeline jumped: flag it (and restart at a key frame)
                self.v_need_key = true;
                self.v_discont = true;
                self.discontinuities += 1;
                self.pts_jumps += 1;
                self.new_epoch();
            }
        }
        self.last_vdts = au.dts.or(au.pts);
        if self.v_need_key {
            if !au.keyframe {
                self.video_skipped += 1;
                return;
            }
            self.v_need_key = false;
        }
        let disc = std::mem::take(&mut self.v_discont);
        let epoch = self.take_epoch();
        self.video_aus += 1;
        self.video_bytes += au.data.len() as u64;
        if !self.hub.subscribed(self.vstream) {
            return;
        }
        let mut msg = proto::video(self.source, codec_id(codec), self.vseq, au.pid, au.keyframe, au.pts, au.dts, self.pcr90(), self.rx_us, epoch, &au.data);
        if disc {
            msg[3] |= FLAG_DISCONT;
        }
        self.vseq = self.vseq.wrapping_add(1);
        self.hub.publish_media(self.vstream, Media { msg: Bytes::from(msg), key: au.keyframe, pts: au.pts, stream: self.vstream.media_id() });
    }

    fn audio_au(&mut self, au: AccessUnit) {
        let before = self.ainfo.clone();
        let frames = split_audio(au.codec, &au.data, &mut self.ainfo);
        if self.ainfo != before {
            if before.sample_rate != 0 && (before.sample_rate != self.ainfo.sample_rate || before.channels != self.ainfo.channels) {
                self.discontinuity();
            }
            self.publish_media();
        }
        let sub = self.hub.subscribed(self.astream);
        let sr = self.ainfo.sample_rate;
        let mut elapsed = 0u64;
        for f in frames {
            let pts = au.pts.map(|p| {
                let off = if sr > 0 { elapsed * 90_000 / sr as u64 } else { 0 };
                (p + off) & ((1 << 33) - 1)
            });
            elapsed += f.samples as u64;
            if let (Some(prev), Some(p)) = (self.last_apts, pts) {
                let step = pts_diff(prev, p);
                if !(0..=PTS_JUMP).contains(&step) {
                    self.a_discont = true;
                    self.discontinuities += 1;
                    self.pts_jumps += 1;
                    self.new_epoch();
                }
            }
            self.last_apts = pts;
            let disc = std::mem::take(&mut self.a_discont);
            let epoch = self.take_epoch();
            self.audio_frames += 1;
            self.audio_bytes += (f.end - f.start) as u64;
            if !sub {
                continue;
            }
            let mut msg = proto::audio(
                self.source,
                codec_id(au.codec),
                self.aseq,
                au.pid,
                pts,
                self.pcr90(),
                self.rx_us,
                sr,
                self.ainfo.channels,
                f.samples.min(u16::MAX as u32) as u16,
                epoch,
                &au.data[f.start..f.end],
            );
            if disc {
                msg[3] |= FLAG_DISCONT;
            }
            self.aseq = self.aseq.wrapping_add(1);
            self.hub.publish_media(self.astream, Media { msg: Bytes::from(msg), key: true, pts, stream: self.astream.media_id() });
        }
    }
}
