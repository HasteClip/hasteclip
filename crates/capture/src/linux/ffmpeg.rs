//! Encoding with ffmpeg, which the app needs anyway (editing, thumbnails):
//! H.264 from NV12 frames, AAC from the mixer's PCM, each in its own ffmpeg
//! process fed through a pipe. ffmpeg gives us the GPU's encoder where there
//! is one — VA-API on AMD and Intel, NVENC on NVIDIA where ours (`nvenc`)
//! can't start — and x264 or OpenH264 otherwise, whichever the installed
//! ffmpeg has.
//!
//! What comes back is a raw stream (H.264 Annex B with an access unit
//! delimiter before each frame, AAC in ADTS frames), cut into packets here and
//! timed by us — frame N of the video is N/fps, as on the other platforms —
//! then muxed by our own MP4 writer like on Windows.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, anyhow, bail};

use crate::EncodeSettings;
use crate::mixer::RATE;
use crate::mp4file::{EncodedFrame, VideoFrame};
use crate::mp4mux::{AvcConfig, VideoConfig, annexb_to_avcc};
use crate::stream::StreamFrame;
use crate::mixer::TrackBlock;
use crate::writer::{AacPacket, Command as WriterCommand, Media, TrackSound};

/// The ffmpeg to run: one shipped next to the app wins over the one on `PATH`
/// (as the editor does it). It dies with the thread that starts it — the
/// capture's, or the app if that crashes or is killed — rather than living on
/// and, for a webcam, keeping the camera busy.
pub(crate) fn ffmpeg() -> Command {
    use std::os::unix::process::CommandExt;
    let bundled = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("ffmpeg"))).filter(|p| p.is_file());
    let mut cmd = Command::new(bundled.unwrap_or_else(|| PathBuf::from("ffmpeg")));
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
    // SAFETY: prctl is async-signal-safe, and touches nothing of ours.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    cmd
}

// ---------------------------------------------------------------------------
// Picking an H.264 encoder
// ---------------------------------------------------------------------------

/// A video encoder ffmpeg has, and how to run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Nvenc,
    Vaapi,
    X264,
    OpenH264,
    Av1Nvenc,
    Av1Vaapi,
    SvtAv1,
}

impl Codec {
    fn ffmpeg_name(self) -> &'static str {
        match self {
            Codec::Nvenc => "h264_nvenc",
            Codec::Vaapi => "h264_vaapi",
            Codec::X264 => "libx264",
            Codec::OpenH264 => "libopenh264",
            Codec::Av1Nvenc => "av1_nvenc",
            Codec::Av1Vaapi => "av1_vaapi",
            Codec::SvtAv1 => "libsvtav1",
        }
    }

    /// For the UI: what does the encoding.
    pub fn label(self) -> &'static str {
        match self {
            Codec::Nvenc => "NVIDIA NVENC",
            Codec::Vaapi => "VA-API (GPU)",
            Codec::X264 => "x264 (CPU)",
            Codec::OpenH264 => "OpenH264 (CPU)",
            Codec::Av1Nvenc => "NVIDIA NVENC (AV1)",
            Codec::Av1Vaapi => "VA-API (AV1)",
            Codec::SvtAv1 => "SVT-AV1 (CPU)",
        }
    }

    pub fn is_hardware(self) -> bool {
        matches!(self, Codec::Nvenc | Codec::Vaapi | Codec::Av1Nvenc | Codec::Av1Vaapi)
    }

    fn is_vaapi(self) -> bool {
        matches!(self, Codec::Vaapi | Codec::Av1Vaapi)
    }

    fn is_av1(self) -> bool {
        matches!(self, Codec::Av1Nvenc | Codec::Av1Vaapi | Codec::SvtAv1)
    }

    /// ffmpeg's arguments to encode NV12 `input` big from stdin to H.264
    /// Annex B or AV1 IVF on stdout, `output` big.
    fn args(self, input: (u32, u32), output: (u32, u32), fps: u32, kbps: u32, gop: u32, stream: bool) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        let mut push = |s: &[&str]| a.extend(s.iter().map(|s| s.to_string()));
        if self.is_vaapi() {
            let device = render_node().unwrap_or_else(|| "/dev/dri/renderD128".into());
            push(&["-init_hw_device", &format!("vaapi=va:{device}"), "-filter_hw_device", "va"]);
        }
        push(&["-f", "rawvideo", "-pix_fmt", "nv12", "-video_size", &format!("{}x{}", input.0, input.1), "-framerate", &fps.to_string()]);
        push(&["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
        push(&["-i", "pipe:0"]);
        let mut filters = Vec::new();
        if input != output {
            filters.push(format!("scale={}:{}:flags=area", output.0, output.1));
        }
        if self.is_vaapi() {
            filters.push("format=nv12,hwupload".to_owned());
        }
        if !filters.is_empty() {
            push(&["-vf", &filters.join(",")]);
        }
        push(&["-c:v", self.ffmpeg_name()]);
        let (rate, max, buf) = match stream {
            true => (format!("{kbps}k"), format!("{kbps}k"), format!("{kbps}k")),
            false => (format!("{kbps}k"), format!("{}k", kbps * 3 / 2), format!("{}k", kbps * 2)),
        };
        match self {
            Codec::Nvenc => push(&[
                "-preset", "p4", "-tune", "ll", "-rc", if stream { "cbr" } else { "vbr" }, "-b:v", &rate, "-maxrate", &max, "-bufsize", &buf,
                "-profile:v", "high", "-zerolatency", "1",
            ]),
            Codec::Vaapi => push(&["-rc_mode", if stream { "CBR" } else { "VBR" }, "-b:v", &rate, "-maxrate", &max, "-bufsize", &buf, "-profile:v", "high"]),
            Codec::X264 => {
                push(&["-preset", "veryfast", "-tune", "zerolatency", "-b:v", &rate, "-maxrate", &max, "-bufsize", &buf, "-profile:v", "high"]);
                if stream {
                    push(&["-x264-params", "nal-hrd=cbr"]);
                }
            }
            Codec::OpenH264 => push(&["-rc_mode", "bitrate", "-allow_skip_frames", "0", "-b:v", &rate, "-maxrate", &max]),
            // At the bitrate, as H.264's: a `-cq` would put NVENC in
            // constant-quality mode, which drops the bitrate (and Quality
            // with it), keeping only the peak.
            Codec::Av1Nvenc => push(&[
                "-preset", "p4", "-tune", "ull", "-rc", if stream { "cbr" } else { "vbr" }, "-b:v", &rate, "-maxrate", &max, "-bufsize", &buf, "-spatial-aq", "1",
            ]),
            Codec::Av1Vaapi => push(&["-rc_mode", "VBR", "-b:v", &rate, "-maxrate", &max]),
            Codec::SvtAv1 => push(&["-preset", "9", "-svtav1-params", "pred-struct=1:rc=2", "-b:v", &rate]),
        }
        push(&["-g", &gop.to_string(), "-bf", "0", "-fps_mode", "passthrough"]);
        push(&["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
        if self.is_av1() {
            push(&["-flush_packets", "1", "-f", "ivf", "pipe:1"]);
        } else {
            push(&["-bsf:v", "h264_metadata=aud=insert", "-flush_packets", "1", "-f", "h264", "pipe:1"]);
        }
        a
    }
}

/// The GPU's render node for VA-API.
fn render_node() -> Option<String> {
    let mut nodes: Vec<String> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("renderD"))
        .collect();
    nodes.sort();
    nodes.first().map(|n| format!("/dev/dri/{n}"))
}

/// The AV1 encoders this ffmpeg has that work here: the card's (NVENC,
/// VA-API), looked for only with `card`, and SVT-AV1 on the CPU. Tried with
/// a few frames each (a second or two): asked once (`crate::av1_support`).
pub fn av1_support(card: bool) -> crate::Av1Support {
    let listed = ffmpeg().arg("-encoders").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let has = |c: Codec| listed.split_whitespace().any(|w| w == c.ffmpeg_name()) && works(c);
    crate::Av1Support { hardware: card && (has(Codec::Av1Nvenc) || has(Codec::Av1Vaapi)), software: has(Codec::SvtAv1) }
}

/// The best encoder that actually works here for `video_codec` and `mode`.
pub fn encoder(video_codec: crate::VideoCodec, mode: crate::EncoderMode) -> Result<Codec> {
    static FOUND: Mutex<[[Option<Codec>; 3]; 2]> = Mutex::new([[None; 3]; 2]);
    let c_idx = usize::from(video_codec == crate::VideoCodec::Av1);
    let m_idx = match mode {
        crate::EncoderMode::Auto => 0,
        crate::EncoderMode::HardwareOnly => 1,
        crate::EncoderMode::Software => 2,
    };
    if let Some(c) = FOUND.lock().unwrap()[c_idx][m_idx] {
        return Ok(c);
    }
    let candidates: &[Codec] = match (video_codec, mode) {
        (crate::VideoCodec::H264, crate::EncoderMode::Auto) => &[Codec::Nvenc, Codec::Vaapi, Codec::X264, Codec::OpenH264],
        (crate::VideoCodec::H264, crate::EncoderMode::HardwareOnly) => &[Codec::Nvenc, Codec::Vaapi],
        (crate::VideoCodec::H264, crate::EncoderMode::Software) => &[Codec::X264, Codec::OpenH264],
        (crate::VideoCodec::Av1, crate::EncoderMode::Auto) => &[Codec::Av1Nvenc, Codec::Av1Vaapi, Codec::SvtAv1],
        (crate::VideoCodec::Av1, crate::EncoderMode::HardwareOnly) => &[Codec::Av1Nvenc, Codec::Av1Vaapi],
        (crate::VideoCodec::Av1, crate::EncoderMode::Software) => &[Codec::SvtAv1],
    };
    // A card that didn't encode AV1 when the app looked ([`av1_support`])
    // has no AV1 encoder (most don't), rather than a moment's hiccup: not
    // tried again at every start, a second or two each.
    let no_card_av1 = video_codec == crate::VideoCodec::Av1 && !crate::av1_support().hardware;
    let candidates: Vec<Codec> = candidates.iter().copied().filter(|c| !(no_card_av1 && c.is_hardware())).collect();
    let listed = ffmpeg().arg("-encoders").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let found = candidates.iter().copied().filter(|c| listed.split_whitespace().any(|w| w == c.ffmpeg_name())).find(|c| {
        works(*c) || (c.is_hardware() && {
            thread::sleep(Duration::from_millis(300));
            works(*c)
        })
    });
    let allow_hw = mode != crate::EncoderMode::Software;
    let has_gpu_encoder = allow_hw && candidates.iter().any(|c| c.is_hardware() && listed.split_whitespace().any(|w| w == c.ffmpeg_name()));
    if found.is_some_and(|c| !allow_hw || c.is_hardware() || !has_gpu_encoder) {
        FOUND.lock().unwrap()[c_idx][m_idx] = found;
    }
    found.ok_or_else(|| match video_codec {
        crate::VideoCodec::H264 => anyhow!(
            "ffmpeg can't encode H.264 here: install an ffmpeg with libx264 (on Fedora, RPM Fusion's `ffmpeg`), \
             or the GPU's VA-API or NVENC driver"
        ),
        crate::VideoCodec::Av1 => anyhow!(
            "ffmpeg can't encode AV1 here: install an ffmpeg with libsvtav1 or a GPU AV1 encoder (av1_nvenc / av1_vaapi)"
        ),
    })
}

/// Encode a few frames with `codec`, to see that it really works.
fn works(codec: Codec) -> bool {
    let (w, h) = (320, 180);
    let mut child = match ffmpeg()
        .args(codec.args((w, h), (w, h), 30, 1000, 30, false))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let errors = {
        let mut stderr = child.stderr.take().unwrap();
        thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    };
    let frame = vec![128u8; (w * h * 3 / 2) as usize];
    let mut stdin = child.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        for _ in 0..5 {
            if stdin.write_all(&frame).is_err() {
                break;
            }
        }
    });
    let mut out = Vec::new();
    let _ = child.stdout.take().unwrap().read_to_end(&mut out);
    let _ = writer.join();
    let frames_ok = if codec.is_av1() {
        let mut cur = std::io::Cursor::new(&out);
        let mut pkt = Vec::new();
        let mut count = 0usize;
        if crate::av1::read_ivf_header(&mut cur).is_ok() {
            while crate::av1::read_ivf_frame(&mut cur, &mut pkt).ok().flatten().is_some() {
                count += 1;
            }
        }
        count == 5
    } else {
        split_access_units(&mut out, true).len() == 5
    };
    let ok = child.wait().is_ok_and(|s| s.success()) && frames_ok;
    if !ok {
        let why = errors.join().unwrap_or_default();
        log::warn!("video encoder {} didn't work: {}", codec.ffmpeg_name(), why_encoder_failed(&why));
    }
    ok
}

/// What in ffmpeg's errors says why an encoder didn't work: its own lines,
/// without the ones ffmpeg adds whatever the reason ("Nothing was written
/// into output file", "Task finished with error code"…).
fn why_encoder_failed(stderr: &str) -> String {
    const GENERIC: &[&str] = &[
        "Error while opening encoder",
        "Error sending frames to consumers",
        "Task finished with error code",
        "Terminating thread with return code",
        "Could not open encoder before EOF",
        "Nothing was written into output file",
        "Error parsing global options",
    ];
    let lines: Vec<&str> =
        stderr.lines().map(str::trim).filter(|l| !l.is_empty() && !GENERIC.iter().any(|g| l.contains(g))).collect();
    match lines.as_slice() {
        [] => stderr.lines().last().unwrap_or("no output").trim().to_string(),
        _ => lines.join(" | "),
    }
}

// ---------------------------------------------------------------------------
// H.264
// ---------------------------------------------------------------------------

/// Frames waiting for ffmpeg before the pacer starts dropping them: a
/// quarter of a second's, so a busy moment (a compile on every core) is
/// waited out instead of dropped. Only taken while ffmpeg is behind.
fn queue_len(fps: u32) -> usize {
    (fps as usize / 4).clamp(4, 60)
}

/// A running video encoder (H.264 or AV1) via ffmpeg.
pub(crate) struct Video {
    tx: Option<SyncSender<(Vec<u8>, i64)>>,
    /// Frame buffers to reuse.
    spare: Receiver<Vec<u8>>,
    spare_tx: Sender<Vec<u8>>,
    feeder: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
    child: Arc<Mutex<Child>>,
}

impl Video {
    /// Start encoding `width`×`height` frames into `out`.
    pub(crate) fn start(width: u32, height: u32, s: &EncodeSettings, out: Sender<WriterCommand>) -> Result<Self> {
        let (codec, kbps) = match encoder(s.codec, s.encoder) {
            Ok(codec) => (codec, s.video_bitrate_kbps),
            // No AV1 encoder works here: H.264, at the bitrate that keeps the
            // same detail, rather than no recording.
            Err(e) if s.codec == crate::VideoCodec::Av1 => {
                log::warn!("{e:#}: recording H.264");
                (encoder(crate::VideoCodec::H264, s.encoder)?, crate::VideoCodec::Av1.equivalent_kbps(s.video_bitrate_kbps, crate::VideoCodec::H264))
            }
            Err(e) => return Err(e),
        };
        log::info!("video encoder: {} ({}x{} at {} fps)", codec.label(), width, height, s.fps);
        let gop = crate::keyframe_every(s.fps);
        let args = codec.args((width, height), (width, height), s.fps, kbps.max(100), gop, false);
        Self::spawn(codec, args, s.fps, None, out)
    }

    pub(crate) fn stream(input: (u32, u32), output: (u32, u32), fps: u32, kbps: u32, hardware: bool, rendition: usize, out: Sender<WriterCommand>) -> Result<Self> {
        let mode = if hardware { crate::EncoderMode::Auto } else { crate::EncoderMode::Software };
        let codec = encoder(crate::VideoCodec::H264, mode)?;
        let kbps = kbps.max(100);
        let args = codec.args(input, output, fps, kbps, fps.max(1) * 2, true);
        let encoder = Self::spawn(codec, args, fps, Some(rendition), out)?;
        log::info!("stream: {} at {}x{}, {fps} fps, {kbps} kb/s", codec.label(), output.0, output.1);
        Ok(encoder)
    }

    /// Run ffmpeg with `args`, its frames to `out` (`stream`: as one of the
    /// stream's pictures, which), frame N at N/`fps`.
    fn spawn(codec: Codec, args: Vec<String>, fps: u32, stream: Option<usize>, out: Sender<WriterCommand>) -> Result<Self> {
        let mut child = ffmpeg()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("couldn't run ffmpeg for the video encoder")?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let errors = spawn_stderr(stderr);
        let (tx, rx) = mpsc::sync_channel::<(Vec<u8>, i64)>(queue_len(fps));
        let (spare_tx, spare) = mpsc::channel();
        // The frame numbers sent, in order: the Nth packet back is the Nth sent.
        let sent = Arc::new(Mutex::new(VecDeque::<i64>::new()));
        let feeder = {
            let (sent, spare_tx) = (sent.clone(), spare_tx.clone());
            thread::Builder::new().name("h264-in".into()).spawn(move || feed(stdin, rx, sent, spare_tx))?
        };
        let child = Arc::new(Mutex::new(child));
        let reader = thread::Builder::new().name("video-out".into()).spawn(move || {
            if let Err(e) = read_video(stdout, codec, fps, &sent, &out, stream) {
                let detail = errors.join().unwrap_or_default();
                let what = if stream.is_some() { "the stream's video encoder" } else { "video encoder" };
                log::error!("{what} ({}) stopped: {e:#}{}", codec.ffmpeg_name(), detail.map(|d| format!("\n{d}")).unwrap_or_default());
            }
        })?;
        Ok(Self { tx: Some(tx), spare, spare_tx, feeder: Some(feeder), reader: Some(reader), child })
    }

    /// An empty frame buffer to fill (reused when there is one).
    pub(crate) fn buffer(&self) -> Vec<u8> {
        self.spare.try_recv().unwrap_or_default()
    }

    /// Queue `nv12` as frame `n`. Returns false if the encoder is behind and
    /// the frame was dropped instead of stalling capture.
    pub(crate) fn encode(&self, nv12: Vec<u8>, n: i64) -> bool {
        let Some(tx) = &self.tx else { return false };
        match tx.try_send((nv12, n)) {
            Ok(()) => true,
            Err(TrySendError::Full((buf, _)) | TrySendError::Disconnected((buf, _))) => {
                let _ = self.spare_tx.send(buf);
                false
            }
        }
    }

    /// Encode what's queued and wait for the last packet.
    pub(crate) fn finish(mut self) {
        drop(self.tx.take());
        if let Some(t) = self.feeder.take() {
            let _ = t.join();
        }
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
        let _ = self.child.lock().unwrap().wait();
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        if self.tx.is_some() {
            drop(self.tx.take());
            let _ = self.child.lock().unwrap().kill();
        }
    }
}

/// Write frames to ffmpeg until the sender goes away, then close its input
/// so it finishes.
fn feed(mut stdin: ChildStdin, rx: Receiver<(Vec<u8>, i64)>, sent: Arc<Mutex<VecDeque<i64>>>, spare: Sender<Vec<u8>>) {
    while let Ok((frame, n)) = rx.recv() {
        sent.lock().unwrap().push_back(n);
        let failed = stdin.write_all(&frame).is_err();
        let _ = spare.send(frame);
        if failed {
            break;
        }
    }
}

/// Read ffmpeg's H.264 Annex B or AV1 IVF output, one frame at a time, and pass
/// each to the writer as frame `sent[k]`.
fn read_video(mut stdout: impl Read, codec: Codec, fps: u32, sent: &Mutex<VecDeque<i64>>, out: &Sender<WriterCommand>, stream: Option<usize>) -> Result<()> {
    if codec.is_av1() {
        crate::av1::read_ivf_header(&mut stdout).context("reading AV1 IVF header from ffmpeg")?;
        let mut pkt = Vec::new();
        let mut config: Option<crate::av1::Av1Config> = None;
        let mut last = -1i64;
        while let Some(_ivf_pts) = crate::av1::read_ivf_frame(&mut stdout, &mut pkt).context("reading AV1 IVF frame from ffmpeg")? {
            let sample = crate::av1::pack_sample(&pkt);
            // A packet a frame: its number taken even when nothing of it is
            // kept, so the frames after keep their times.
            let n = sent.lock().unwrap().pop_front().unwrap_or(last + 1);
            last = n;
            if sample.data.is_empty() {
                continue;
            }
            if let Some(c) = sample.config {
                config = Some(c);
            }
            let key = sample.key;
            let mut data = sample.data;
            if key
                && let Some(c) = &config
            {
                data = crate::av1::with_sequence_header(data, c.record());
            }
            let pts = n as f64 / fps as f64;
            let media = Media::Video {
                frame: VideoFrame(Arc::new(EncodedFrame {
                    data: Arc::from(data),
                    config: if key { config.clone().map(VideoConfig::Av1) } else { None },
                })),
                pts,
                key,
            };
            if out.send(WriterCommand::Media(media)).is_err() {
                bail!("the file writer stopped");
            }
        }
        return Ok(());
    }
    let mut pending = Vec::with_capacity(1 << 20);
    let mut chunk = vec![0u8; 1 << 18];
    let mut config: Option<AvcConfig> = None;
    let mut last = -1i64;
    loop {
        let n = stdout.read(&mut chunk).context("reading from ffmpeg")?;
        let eof = n == 0;
        pending.extend_from_slice(&chunk[..n]);
        for au in split_access_units(&mut pending, eof) {
            let frame = annexb_to_avcc(&au);
            if frame.data.is_empty() {
                continue;
            }
            if let Some(c) = frame.config {
                config = Some(c);
            }
            let n = sent.lock().unwrap().pop_front().unwrap_or(last + 1);
            last = n;
            let key = frame.idr;
            let pts = n as f64 / fps as f64;
            let media = match stream {
                Some(rendition) => Media::Stream(StreamFrame { rendition, data: Arc::from(frame.data), avcc: config.as_ref().filter(|_| key).map(|c| Arc::from(c.record())), pts, key }),
                None => Media::Video {
                    frame: VideoFrame(Arc::new(EncodedFrame { data: Arc::from(frame.data), config: if key { config.clone().map(VideoConfig::Avc) } else { None } })),
                    pts,
                    key,
                },
            };
            if out.send(WriterCommand::Media(media)).is_err() {
                bail!("the file writer stopped");
            }
        }
        if eof {
            return Ok(());
        }
    }
}

/// Take the complete access units off the front of an Annex B stream (each
/// starts with an access unit delimiter, NAL type 9). At the end of the stream
/// the last one is complete too.
fn split_access_units(buf: &mut Vec<u8>, eof: bool) -> Vec<Vec<u8>> {
    // Where each delimiter's start code begins.
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 && buf[i + 3] & 0x1F == 9 {
            starts.push(if i > 0 && buf[i - 1] == 0 { i - 1 } else { i });
            i += 4;
        } else {
            i += 1;
        }
    }
    if eof && !buf.is_empty() {
        starts.push(buf.len());
    }
    let mut units = Vec::new();
    for pair in starts.windows(2) {
        if pair[1] > pair[0] {
            units.push(buf[pair[0]..pair[1]].to_vec());
        }
    }
    let consumed = if eof { buf.len() } else { starts.last().copied().unwrap_or(0) };
    buf.drain(..consumed);
    units
}

/// Collect what ffmpeg says on stderr (it's quiet unless something's wrong),
/// to explain a failure.
fn spawn_stderr(mut stderr: impl Read + Send + 'static) -> JoinHandle<Option<String>> {
    thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        // The last lines say what went wrong.
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        Some(tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
    })
}

// ---------------------------------------------------------------------------
// AAC
// ---------------------------------------------------------------------------

/// Samples per AAC packet.
const AAC_FRAMES: i64 = 1024;

/// AAC-encode one track's PCM (interleaved stereo at 48 kHz) and pass the
/// packets to the writer as audio track `track`. Ends when `rx` closes.
pub(crate) fn spawn_aac(track: usize, bitrate: u32, rx: Receiver<TrackBlock>, out: Sender<WriterCommand>) -> Result<JoinHandle<()>> {
    let mut child = ffmpeg()
        .args(["-f", "f32le", "-ar", &RATE.to_string(), "-ac", "2", "-i", "pipe:0"])
        .args(["-c:a", "aac", "-b:a", &bitrate.to_string(), "-flush_packets", "1", "-f", "adts", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't run ffmpeg for the audio encoder")?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let errors = spawn_stderr(child.stderr.take().unwrap());
    // What's fed, to place and mark what comes out (on another thread).
    let sound = Arc::new(Mutex::new(TrackSound::default()));
    let fed = sound.clone();
    let feeder = thread::spawn(move || {
        let mut bytes = Vec::new();
        while let Ok(block) = rx.recv() {
            fed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).took(&block);
            bytes.clear();
            bytes.extend(block.pcm.iter().flat_map(|s| s.to_le_bytes()));
            if stdin.write_all(&bytes).is_err() {
                break;
            }
        }
    });
    Ok(thread::Builder::new().name("aac".into()).spawn(move || {
        if let Err(e) = read_aac(stdout, track, &sound, &out) {
            let detail = errors.join().unwrap_or_default();
            log::error!("audio encoder stopped: {e:#}{}", detail.map(|d| format!("\n{d}")).unwrap_or_default());
        }
        let _ = feeder.join();
        let _ = child.wait();
    })?)
}

/// Read ADTS frames and pass on their raw AAC. ffmpeg's encoder starts with
/// one packet of priming (its delay), so packets are numbered from -1024:
/// packet k holds the samples from 1024·(k−1) on, and the priming one falls
/// before the file's start.
fn read_aac(mut stdout: impl Read, track: usize, sound: &Mutex<TrackSound>, out: &Sender<WriterCommand>) -> Result<()> {
    let mut pending = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    let mut frame = -AAC_FRAMES;
    loop {
        let n = stdout.read(&mut chunk).context("reading from ffmpeg")?;
        if n == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..n]);
        let mut at = 0;
        loop {
            let rest = &pending[at..];
            if rest.len() >= 2 && (rest[0] != 0xFF || rest[1] & 0xF0 != 0xF0) {
                at += 1; // lost sync (not expected from a pipe): find the next frame
                continue;
            }
            let Some((header, len)) = adts_frame(rest) else { break };
            let packet = AacPacket { data: pending[at + header..at + len].to_vec(), frame };
            frame += AAC_FRAMES;
            at += len;
            let media = sound.lock().unwrap_or_else(std::sync::PoisonError::into_inner).media(track, packet);
            if out.send(WriterCommand::Media(media)).is_err() {
                bail!("the file writer stopped");
            }
        }
        pending.drain(..at);
    }
}

/// The header length and total length of the ADTS frame at the start of `b`,
/// if it's all there.
fn adts_frame(b: &[u8]) -> Option<(usize, usize)> {
    if b.len() < 7 || b[0] != 0xFF || b[1] & 0xF0 != 0xF0 {
        return None;
    }
    let header = if b[1] & 0x01 == 1 { 7 } else { 9 };
    let len = ((b[3] as usize & 0x03) << 11) | ((b[4] as usize) << 3) | (b[5] as usize >> 5);
    (len >= header && b.len() >= len).then_some((header, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_units_split_at_delimiters() {
        let au = |t: u8| vec![0, 0, 0, 1, 9, 0xF0, 0, 0, 1, t, 1, 2, 3];
        let mut stream = [au(0x65), au(0x41), au(0x41)].concat();
        let units = split_access_units(&mut stream, false);
        assert_eq!(units, vec![au(0x65), au(0x41)]);
        assert_eq!(stream, au(0x41));
        let units = split_access_units(&mut stream, true);
        assert_eq!(units, vec![au(0x41)]);
        assert!(stream.is_empty());
    }

    #[test]
    fn adts_frames_are_measured() {
        // A 7-byte header (no CRC) announcing 10 bytes in all.
        let len = 10usize;
        let mut f = vec![0xFF, 0xF1, 0x50, 0x80 | ((len >> 11) as u8 & 3), (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC];
        f.extend([1, 2, 3]);
        assert_eq!(adts_frame(&f), Some((7, 10)));
        assert_eq!(adts_frame(&f[..9]), None);
    }

    #[test]
    fn encoder_errors_keep_the_reason() {
        // ffmpeg 9's output with no NVIDIA driver loaded.
        let nvenc = "[h264_nvenc @ 0x555d] Cannot load libcuda.so.1
[vost#0:0/h264_nvenc @ 0x555d] [enc:h264_nvenc @ 0x555d] Error while opening encoder - maybe incorrect parameters such as bit_rate, rate, width or height.
[vf#0:0 @ 0x555d] Error sending frames to consumers: Operation not permitted
[vf#0:0 @ 0x555d] Task finished with error code: -1 (Operation not permitted)
[vf#0:0 @ 0x555d] Terminating thread with return code -1 (Operation not permitted)
[vost#0:0/h264_nvenc @ 0x555d] [enc:h264_nvenc @ 0x555d] Could not open encoder before EOF
[vost#0:0/h264_nvenc @ 0x555d] Task finished with error code: -22 (Invalid argument)
[vost#0:0/h264_nvenc @ 0x555d] Terminating thread with return code -22 (Invalid argument)
[out#0/h264 @ 0x555d] Nothing was written into output file, because at least one of its streams received no packets.
";
        assert_eq!(why_encoder_failed(nvenc), "[h264_nvenc @ 0x555d] Cannot load libcuda.so.1");
        // And with no VA-API driver that starts.
        let vaapi = "[VAAPI @ 0x5645] libva: /usr/lib/dri/nouveau_drv_video.so init failed
[VAAPI @ 0x5645] Failed to initialise VAAPI connection: 2 (resource allocation failed).
Device creation failed: -5.
Failed to set value 'vaapi=va:/dev/dri/renderD128' for option 'init_hw_device': Input/output error
Error parsing global options: Input/output error
";
        assert!(why_encoder_failed(vaapi).starts_with("[VAAPI @ 0x5645] libva: /usr/lib/dri/nouveau_drv_video.so init failed | "));
        assert_eq!(why_encoder_failed("Unknown thing\n"), "Unknown thing");
    }

    /// What each AV1 encoder of ffmpeg's that works here makes of frames
    /// piped in is what went in, give or take a little compression: frame N
    /// at N/fps, every frame there, the first a keyframe with the sequence
    /// header, and the MP4 our writer makes of them plays.
    #[test]
    #[ignore = "runs ffmpeg's AV1 encoders (SVT-AV1, and the card's): cargo test -p capture ffmpeg_av1 -- --ignored --nocapture"]
    fn ffmpeg_av1_encodes_what_it_is_given() {
        use super::super::image::Canvas;
        use super::super::nvenc::tests::{decoded, mean_off, picture};
        let (w, h, fps, n) = (640u32, 360u32, 60u32, 30u32);
        let place = crate::ScreenPlacement::whole(crate::Framing::Fit);
        let mut tried = 0;
        for codec in [Codec::SvtAv1, Codec::Av1Nvenc, Codec::Av1Vaapi] {
            if !works(codec) {
                eprintln!("{}: doesn't work here", codec.ffmpeg_name());
                continue;
            }
            tried += 1;
            let (tx, rx) = mpsc::channel();
            let args = codec.args((w, h), (w, h), fps, 20_000, crate::keyframe_every(fps), false);
            let enc = Video::spawn(codec, args, fps, None, tx).unwrap();
            let mut wanted = Vec::new();
            for i in 0..n {
                let mut canvas = Canvas::new(w, h);
                canvas.draw_screen(&picture(i), &place, false);
                let mut want = Vec::new();
                canvas.to_nv12(&mut want);
                let t = std::time::Instant::now();
                while !enc.encode(want.clone(), i as i64) {
                    assert!(t.elapsed().as_secs() < 5, "the encoder took no frame for 5 s");
                    thread::sleep(Duration::from_millis(1));
                }
                wanted.push(want);
            }
            enc.finish();
            let (pictures, frames) = decoded(&rx, crate::VideoCodec::Av1, (w, h), fps);
            assert_eq!(frames.len(), n as usize, "{}: every frame came out", codec.ffmpeg_name());
            assert!(frames[0].1, "the first is a keyframe");
            for (i, (pts, _)) in frames.iter().enumerate() {
                assert!((pts - i as f64 / fps as f64).abs() < 1e-9, "frame {i} at {pts}");
            }
            assert_eq!(pictures.len(), n as usize, "every frame decodes");
            for (i, (got, want)) in pictures.iter().zip(&wanted).enumerate() {
                let mean = mean_off(got, want);
                assert!(mean < 2.0, "{}: frame {i} off by {mean:.2} on average", codec.ffmpeg_name());
            }
            eprintln!("{}: {n} frames match", codec.ffmpeg_name());
        }
        assert!(tried > 0, "no AV1 encoder works here");
    }
}
