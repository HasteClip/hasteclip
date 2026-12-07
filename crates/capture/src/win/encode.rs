//! H.264 and AV1 encoding with Media Foundation and FFmpeg (`libsvtav1`), on its own thread.
//!
//! Hardware encoders (NVENC, AMF, Quick Sync behind their MFTs) take the NV12
//! textures straight from the GPU; they're asynchronous MFTs, driven by their
//! "need input" / "have output" events. A texture goes back to the pool when
//! the encoder releases its sample (tracked samples).
//!
//! Software H.264 uses Microsoft's synchronous MFT fed from a CPU copy of each
//! frame. Software AV1 uses `ffmpeg` (`libsvtav1`) piped raw NV12 / IVF.
//!
//! H.264 output is Annex B converted to AVCC (`VideoConfig::Avc`); AV1 output is
//! normalized OBU samples (`VideoConfig::Av1`), with parameter sets / `av1C`
//! attached to every keyframe so a clip can start on any of them.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use windows::Win32::Foundation::{E_NOTIMPL, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::{Interface, implement};

use super::d3d::{Gpu, TexturePool};
use crate::mp4file::{EncodedFrame, VideoFrame};
use crate::mp4mux::{VideoConfig, annexb_to_avcc};
use crate::writer::{Command as WriterCommand, Media};
use crate::{Av1Support, EncodeSettings, EncoderMode, VideoCodec};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Frames waiting for the encoder before the pacer starts dropping them, at
/// `fps`: a tenth of a second's, at least 8 (enough for the pacer's bursts
/// after a stall at high rates: 4 skipped 10% of a 540 fps recording; 8,
/// 0.4%), at most 24. Measured at 240 fps: the encoder now and then held a
/// frame 43 ms, and 8 frames (33 ms) overflowed, 18 dropped at once.
fn queue_len(fps: u32) -> usize {
    (fps as usize / 10).clamp(8, 24)
}

/// One frame to encode: pool slot `slot`, presented at `n / fps`.
pub(crate) struct Frame {
    pub slot: usize,
    pub n: i64,
}

/// How an encoder is set up.
#[derive(Clone, Copy)]
pub(crate) struct Setup {
    pub codec: VideoCodec,
    pub mode: EncoderMode,
    pub fps: u32,
    pub kbps: u32,
    /// For a file to watch, not a recording: hardware-only (x264 / SVT-AV1 in
    /// `media` does better on the CPU), keyframes seconds apart.
    pub export: bool,
    /// For a stream (`crate::stream`): always H.264 CBR with 2 s keyframes.
    pub stream: Option<usize>,
}

/// The encoder thread.
pub(crate) struct Encoder {
    tx: Option<SyncSender<Frame>>,
    thread: Option<JoinHandle<()>>,
    pub pool: Arc<TexturePool>,
    /// Which encoder it is (its own name for itself).
    pub name: String,
    /// Encoding stopped on the way (said in the log).
    failed: Arc<AtomicBool>,
}

impl Encoder {
    pub(crate) fn start(gpu: &Gpu, width: u32, height: u32, s: &EncodeSettings, out: Sender<WriterCommand>) -> Result<Self> {
        Self::start_with(
            gpu,
            width,
            height,
            Setup { codec: s.codec, mode: s.encoder, fps: s.fps, kbps: s.video_bitrate_kbps, export: false, stream: None },
            out,
        )
    }

    pub(crate) fn start_with(gpu: &Gpu, width: u32, height: u32, mut setup: Setup, out: Sender<WriterCommand>) -> Result<Self> {
        if setup.stream.is_some() {
            setup.codec = VideoCodec::H264;
        }
        // Enough to ride out the GPU being taken by a game for a while: even
        // with our raised GPU priority (`d3d::raise_gpu_priority`), CS2 kept
        // a frame's work waiting up to ~230 ms now and then; 8 frames (133 ms
        // at 60 fps) ran out and frames were skipped. The queue's and 8 more:
        // 16 at 60 fps, 32 from 240 fps up. ~3 MB each at 1080p.
        let queue = queue_len(setup.fps);
        let pool = TexturePool::new(gpu, width, height, queue + 8)?;
        let (tx, rx) = mpsc::sync_channel::<Frame>(queue);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(String, Setup)>>();
        let failed = Arc::new(AtomicBool::new(false));
        let (gpu2, pool2, failed2) = (gpu.clone(), pool.clone(), failed.clone());
        let thread = thread::spawn(move || {
            super::system::com_init();
            if !setup.export {
                super::system::multimedia_thread("Capture");
            }
            let (backend, name) = match open(&gpu2, width, height, &mut setup) {
                Ok(b) => b,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let _ = ready_tx.send(Ok((name, setup)));
            let mut run = Run {
                gpu: gpu2,
                pool: pool2,
                codec: setup.codec,
                fps: setup.fps,
                out,
                config: None,
                width,
                height,
                staging: None,
                export: setup.export,
                last_out: None,
                stream: setup.stream,
            };
            if let Err(e) = run.run(backend, rx) {
                log::error!("video encoder stopped: {e:#}");
                failed2.store(true, Ordering::Relaxed);
            }
        });
        let (name, used) = ready_rx.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow!("the video encoder didn't start"))??;
        let what = match (used.export, used.stream) {
            (true, _) => "the export",
            (false, Some(_)) => "a stream",
            (false, None) => "the capture",
        };
        let how = if used.export {
            String::new()
        } else {
            format!(", {} frames queued at most{}", queue, if low_latency(&used) { ", low latency (it reordered frames before)" } else { "" })
        };
        log::info!("video encoder for {what}: {name}, {} {width}×{height} at {} fps, {} kb/s{how}", used.codec.label(), used.fps, used.kbps);
        Ok(Self { tx: Some(tx), thread: Some(thread), pool, name, failed })
    }

    pub(crate) fn encode_waiting(&self, slot: usize, n: i64) -> bool {
        match self.tx.as_ref().map(|tx| tx.send(Frame { slot, n })) {
            Some(Ok(())) => true,
            _ => {
                self.pool.give(slot);
                false
            }
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub(crate) fn encode(&self, slot: usize, n: i64) -> bool {
        let Some(tx) = &self.tx else { return false };
        match tx.try_send(Frame { slot, n }) {
            Ok(()) => true,
            Err(TrySendError::Full(f)) | Err(TrySendError::Disconnected(f)) => {
                self.pool.give(f.slot);
                false
            }
        }
    }

    pub(crate) fn finish(mut self) -> bool {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            // It waits on the encoder's events: one that went quiet mustn't
            // hold up stopping for good.
            let since = Instant::now();
            while !t.is_finished() && since.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                log::warn!("video encoder didn't finish in 5 s; left behind");
                return false;
            }
        }
        !self.failed()
    }
}

/// Probe hardware and software AV1 encoder availability (cached).
pub fn av1_support() -> Av1Support {
    static SUPPORT: OnceLock<Av1Support> = OnceLock::new();
    *SUPPORT.get_or_init(|| {
        super::system::com_init();
        let hardware = super::system::mf_startup().is_ok()
            && super::d3d::Gpu::for_capture().is_ok_and(|gpu| {
                let setup = Setup {
                    codec: VideoCodec::Av1,
                    mode: EncoderMode::HardwareOnly,
                    fps: 60,
                    kbps: 2000,
                    export: false,
                    stream: None,
                };
                enum_encoders(VideoCodec::Av1, true, gpu.adapter_luid())
                    .into_iter()
                    .any(|act| configure_hardware(&act, &gpu, 256, 256, &setup).is_ok())
            });
        Av1Support { hardware, software: has_svtav1() }
    })
}

/// Whether the ffmpeg we run has SVT-AV1 (asked once). The one shipped
/// with the app on Windows (Gyan's essentials build) doesn't.
fn has_svtav1() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        ffmpeg_cmd()
            .args(["-hide_banner", "-encoders"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).split_whitespace().any(|w| w == "libsvtav1"))
    })
}

fn ffmpeg_cmd() -> Command {
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("ffmpeg").with_extension(std::env::consts::EXE_EXTENSION)))
        .filter(|p| p.is_file());
    let mut cmd = Command::new(bundled.unwrap_or_else(|| PathBuf::from("ffmpeg")));
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// An opened and configured encoder backend.
enum Backend {
    Async { mft: IMFTransform, events: IMFMediaEventGenerator, _manager: IMFDXGIDeviceManager },
    Sync { mft: IMFTransform },
    Ffmpeg(SwAv1),
}

struct SwAv1 {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<JoinHandle<String>>,
}

/// The best encoder that takes `s`, and its name. AV1 with no encoder for it
/// here (no graphics card's started, and no SVT-AV1): H.264 instead, `s`
/// changed to say so.
fn open(gpu: &Gpu, width: u32, height: u32, s: &mut Setup) -> Result<(Backend, String)> {
    super::system::mf_startup()?;
    let mut errors = Vec::new();
    if s.mode != EncoderMode::Software {
        for activate in enum_encoders(s.codec, true, gpu.adapter_luid()) {
            match configure_hardware(&activate, gpu, width, height, s) {
                Ok(b) => return Ok((b, friendly_name(&activate))),
                Err(e) => errors.push(format!("{}: {e:#}", friendly_name(&activate))),
            }
        }
        if s.export {
            bail!(
                "no hardware {} encoder works here ({})",
                s.codec.label(),
                if errors.is_empty() { "there's none".to_owned() } else { errors.join("; ") }
            );
        }
        if s.mode == EncoderMode::HardwareOnly {
            if s.codec == VideoCodec::Av1 {
                bail!("no hardware AV1 encoder works on this graphics card (NVIDIA RTX 40+, AMD RX 7000+, or Intel Arc required)");
            }
            bail!(
                "no hardware H.264 encoder works on this graphics card ({})",
                if errors.is_empty() { "there's none".to_owned() } else { errors.join("; ") }
            );
        }
        if !errors.is_empty() {
            log::warn!("hardware {} encoders failed, using software: {}", s.codec.label(), errors.join("; "));
        }
    }

    match s.codec {
        VideoCodec::H264 => {
            for activate in enum_encoders(VideoCodec::H264, false, None) {
                let result = unsafe { activate.ActivateObject::<IMFTransform>() }
                    .map_err(anyhow::Error::from)
                    .and_then(|mft| configure(&mft, width, height, s, false).map(|()| Backend::Sync { mft }));
                match result {
                    Ok(b) => return Ok((b, friendly_name(&activate))),
                    Err(e) => errors.push(format!("{}: {e:#}", friendly_name(&activate))),
                }
            }
            bail!("no H.264 encoder works on this PC ({})", errors.join("; "))
        }
        VideoCodec::Av1 => {
            if s.export {
                bail!("hardware AV1 export is unavailable");
            }
            if !has_svtav1() {
                // A recording with no picture would be worse: H.264, at the
                // bitrate that keeps the same detail.
                let card = match () {
                    () if s.mode == EncoderMode::Software => "the CPU's asked for".to_owned(),
                    () if errors.is_empty() => "no graphics card encoder for it".to_owned(),
                    () => errors.join("; "),
                };
                log::info!("no AV1 encoder works here ({card}, and this ffmpeg has no SVT-AV1): recording H.264");
                s.kbps = VideoCodec::Av1.equivalent_kbps(s.kbps, VideoCodec::H264);
                s.codec = VideoCodec::H264;
                return open(gpu, width, height, s);
            }
            let sw = spawn_svtav1(width, height, s)?;
            Ok((Backend::Ffmpeg(sw), "SVT-AV1 (ffmpeg)".to_owned()))
        }
    }
}

fn spawn_svtav1(width: u32, height: u32, s: &Setup) -> Result<SwAv1> {
    let gop = if s.export { (s.fps * 4).min(600) } else { crate::keyframe_every(s.fps) };
    let preset = if s.export { "6" } else { "9" };
    let size = format!("{width}x{height}");
    let fps_str = s.fps.max(1).to_string();
    let gop_str = gop.to_string();
    let rate = format!("{}k", s.kbps.max(100));

    let mut child = ffmpeg_cmd()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "-s",
            &size,
            "-r",
            &fps_str,
            "-i",
            "pipe:0",
            "-an",
            "-c:v",
            "libsvtav1",
            "-preset",
            preset,
            "-svtav1-params",
            "pred-struct=1:rc=2",
            "-g",
            &gop_str,
            "-b:v",
            &rate,
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-f",
            "ivf",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't start ffmpeg for SVT-AV1 software encoding")?;

    let stdin = child.stdin.take();
    let stdout = child.stdout.take().context("missing ffmpeg stdout")?;
    let mut stderr = child.stderr.take().context("missing ffmpeg stderr")?;
    let stderr_handle = thread::spawn(move || {
        let mut msg = String::new();
        let _ = stderr.read_to_string(&mut msg);
        msg
    });

    Ok(SwAv1 { child, stdin, stdout: Some(stdout), stderr: Some(stderr_handle) })
}

/// H.264 / AV1 encoder MFTs taking NV12, best first.
fn enum_encoders(codec: VideoCodec, hardware: bool, luid: Option<u64>) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let subtype = match codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Av1 => MFVideoFormat_AV1,
    };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let flags = if hardware {
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
    } else {
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        // On multi-GPU machines, only the encoders on the GPU we capture with.
        let by_luid = luid.and_then(|luid| {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1).ok()?;
            let attrs = attrs?;
            attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid.to_le_bytes()).ok()?;
            MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &attrs, &mut list, &mut count).ok()
        });
        if by_luid.is_none() && MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count).is_err() {
            return Vec::new();
        }
        take_activates(list, count)
    }
}

pub(crate) unsafe fn take_activates(list: *mut Option<IMFActivate>, count: u32) -> Vec<IMFActivate> {
    if list.is_null() {
        return Vec::new();
    }
    let out = (0..count as usize).filter_map(|i| unsafe { std::ptr::read(list.add(i)) }).collect();
    unsafe { CoTaskMemFree(Some(list as *const _)) };
    out
}

fn friendly_name(activate: &IMFActivate) -> String {
    let mut buf = [0u16; 256];
    let mut len = 0u32;
    unsafe { activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len)) }
        .map(|()| String::from_utf16_lossy(&buf[..len as usize]))
        .unwrap_or_else(|_| "encoder".into())
}

/// Whether the graphics card's encoder works in low latency: a frame out for
/// each in, the next taken only once the last is done. Not for exports
/// (they're done fastest several at once), nor for recordings and streams,
/// unless one of their encoders put out frames out of order since (see
/// `process_output`).
///
/// One at a time, an encoder keeps up only while a frame takes it less than a
/// frame's time. AMD's does its part of a frame's work on the graphics card,
/// behind the game's: with a game holding the card at 100%, a frame took it
/// 20-90 ms (now and then a second), and it took that many fewer: issue #127's
/// log has frames encoded × the time it held each = the whole 5 s, window
/// after window, and 40-80% of a 60 fps recording skipped as "queue full".
/// Not in low latency, it works on several at once (as OBS's AMF encoder
/// does) and keeps up as long as the card gets through them at all, each a few
/// frames later into the file, which a recording doesn't mind. NVIDIA's held
/// each frame the same ~17 ms either way, and gave them in order.
fn low_latency(s: &Setup) -> bool {
    !s.export && REORDERED.load(Ordering::Relaxed)
}

/// A recording's or stream's encoder put out frames out of order (see
/// `low_latency`).
static REORDERED: AtomicBool = AtomicBool::new(false);

fn configure_hardware(activate: &IMFActivate, gpu: &Gpu, width: u32, height: u32, s: &Setup) -> Result<Backend> {
    unsafe {
        let mft: IMFTransform = activate.ActivateObject()?;
        let attrs = mft.GetAttributes()?;
        if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
            bail!("not an asynchronous encoder");
        }
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        if low_latency(s) {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        let mut token = 0u32;
        let mut manager = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.context("no device manager")?;
        manager.ResetDevice(&gpu.device, token)?;
        mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
        configure(&mft, width, height, s, true)?;
        let events: IMFMediaEventGenerator = mft.cast()?;
        Ok(Backend::Async { mft, events, _manager: manager })
    }
}

fn make_output_type(codec: VideoCodec, width: u32, height: u32, fps: u32, bitrate: u32, with_profile: bool) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        match codec {
            VideoCodec::H264 => {
                out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                if with_profile {
                    out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
                }
            }
            VideoCodec::Av1 => {
                out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_AV1)?;
                if with_profile {
                    out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncAV1VProfile_Main_420_8.0 as u32)?;
                }
            }
        }
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        video_type_common(&out, width, height, fps)?;
        Ok(out)
    }
}

/// Rate control, GOP and latency, then the media types, then start streaming.
/// `hardware`: the graphics card's encoder (see `low_latency`); Windows' own
/// works in low latency for recordings and streams, as before.
fn configure(mft: &IMFTransform, width: u32, height: u32, s: &Setup, hardware: bool) -> Result<()> {
    let bitrate = s.kbps.saturating_mul(1000);
    // A recording: keyframes often (a clip starts on one), the bitrate held
    // near its mean. An export, a file to watch: keyframes every few
    // seconds and peaks of three times the bitrate, as Linux's NVENC export.
    // A stream: a keyframe every two seconds, the bitrate held to it.
    let (gop, peak) = if s.export {
        ((s.fps * 4).min(600), bitrate.saturating_mul(3))
    } else if s.stream.is_some() {
        (s.fps * 2, bitrate)
    } else {
        (crate::keyframe_every(s.fps), bitrate.saturating_mul(3) / 2)
    };
    unsafe {
        if let Ok(api) = mft.cast::<ICodecAPI>() {
            // Each is best effort: encoders support different subsets.
            let set = |key: &windows::core::GUID, v: VARIANT| {
                let _ = api.SetValue(key, &v);
            };
            // A stream's bitrate is constant: what the services ask for, and
            // what a connection can be counted on to carry.
            let rate = if s.stream.is_some() {
                eAVEncCommonRateControlMode_CBR
            } else {
                eAVEncCommonRateControlMode_PeakConstrainedVBR
            };
            if api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &variant_u32(rate.0 as u32)).is_err() {
                set(&CODECAPI_AVEncCommonRateControlMode, variant_u32(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32));
            }
            set(&CODECAPI_AVEncCommonMeanBitRate, variant_u32(bitrate));
            set(&CODECAPI_AVEncCommonMaxBitRate, variant_u32(peak));
            if s.export {
                // Over a buffer of six seconds' worth (in bits), as Linux's.
                // Its speed preset is left as it is: NVIDIA's slowest
                // (quality against speed 100) made a 1080p export no better
                // (+0.007 dB SSIM) at 1.7 times the time.
                set(&CODECAPI_AVEncCommonBufferSize, variant_u32(bitrate.saturating_mul(6)));
            } else if s.stream.is_some() {
                // A second's worth: no burst the connection can't carry.
                set(&CODECAPI_AVEncCommonBufferSize, variant_u32(bitrate));
            }
            set(&CODECAPI_AVEncMPVGOPSize, variant_u32(gop));
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, variant_u32(0));
            set(&CODECAPI_AVLowLatencyMode, variant_bool(if hardware { low_latency(s) } else { !s.export }));
        }

        let out = make_output_type(s.codec, width, height, s.fps, bitrate, true)?;
        if let Err(err) = mft.SetOutputType(0, &out, 0) {
            if s.codec == VideoCodec::Av1 {
                let out_no_profile = make_output_type(s.codec, width, height, s.fps, bitrate, false)?;
                mft.SetOutputType(0, &out_no_profile, 0).context("encoder rejected the output format")?;
            } else {
                return Err(err).context("encoder rejected the output format");
            }
        }

        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        video_type_common(&input, width, height, s.fps)?;
        mft.SetInputType(0, &input, 0).context("encoder rejected the input format")?;

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }
    Ok(())
}

fn video_type_common(t: &IMFMediaType, width: u32, height: u32, fps: u32) -> windows::core::Result<()> {
    unsafe {
        t.SetUINT64(&MF_MT_FRAME_SIZE, (width as u64) << 32 | height as u64)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (fps as u64) << 32 | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    }
    Ok(())
}

fn variant_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = v;
    }
    var
}

fn variant_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if v { VARIANT_TRUE } else { windows::Win32::Foundation::VARIANT_FALSE };
    }
    var
}

// ---------------------------------------------------------------------------
// The encoding loop
// ---------------------------------------------------------------------------

struct Run {
    gpu: Gpu,
    pool: Arc<TexturePool>,
    codec: VideoCodec,
    fps: u32,
    out: Sender<WriterCommand>,
    config: Option<VideoConfig>,
    width: u32,
    height: u32,
    staging: Option<ID3D11Texture2D>,
    /// An export (its frames must come out in order, see `process_output`).
    export: bool,
    /// The last frame out.
    last_out: Option<i64>,
    stream: Option<usize>,
}

impl Run {
    fn run(&mut self, backend: Backend, rx: Receiver<Frame>) -> Result<()> {
        match backend {
            Backend::Async { mft, events, .. } => {
                self.config = sequence_header(&mft, self.codec);
                self.run_async(&mft, &events, rx)
            }
            Backend::Sync { mft } => {
                self.config = sequence_header(&mft, self.codec);
                self.run_sync(&mft, rx)
            }
            Backend::Ffmpeg(sw) => self.run_ffmpeg(sw, rx),
        }
    }

    /// The hardware encoder's loop: waits for the encoder's events (blocked,
    /// woken by each), and when it asks for a frame, for the pacer's next.
    /// Frames queue in the channel meanwhile (the pacer skips one when it's
    /// full). An encoded frame ready while it waits for the pacer is taken
    /// with the next: the writer doesn't mind. Looking for the events every
    /// millisecond instead held a 1080p recording to ~365 fps however fast it
    /// was asked for (540, 1000: the rest were skipped), with the encoder
    /// holding each frame only 3 ms.
    fn run_async(&mut self, mft: &IMFTransform, events: &IMFMediaEventGenerator, rx: Receiver<Frame>) -> Result<()> {
        loop {
            let event = unsafe { events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))? };
            let kind = MF_EVENT_TYPE(unsafe { event.GetType()? } as i32);
            if kind == METransformNeedInput {
                match rx.recv() {
                    Ok(frame) => self.input_hardware(mft, frame)?,
                    // The pacer is done: finish what's in.
                    Err(_) => break,
                }
            } else if kind == METransformHaveOutput {
                self.process_output(mft)?;
            } else if kind == METransformDrainComplete {
                return Ok(());
            }
        }
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        // Not blocked here: an encoder that never finishes mustn't hold up
        // stopping.
        let since = Instant::now();
        loop {
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    let kind = MF_EVENT_TYPE(unsafe { event.GetType()? } as i32);
                    if kind == METransformHaveOutput {
                        self.process_output(mft)?;
                    } else if kind == METransformDrainComplete {
                        return Ok(());
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if since.elapsed() > Duration::from_secs(3) {
                        bail!("the encoder didn't finish");
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn run_sync(&mut self, mft: &IMFTransform, rx: Receiver<Frame>) -> Result<()> {
        let size = self.width as usize * self.height as usize * 3 / 2;
        for frame in rx {
            // Copied once, straight into the encoder's buffer.
            let sample = (|| -> Result<IMFSample> {
                unsafe {
                    let buffer = MFCreateMemoryBuffer(size as u32)?;
                    let mut dst = std::ptr::null_mut();
                    buffer.Lock(&mut dst, None, None)?;
                    let copied = self.readback_nv12(frame.slot, std::slice::from_raw_parts_mut(dst, size));
                    buffer.Unlock()?;
                    copied?;
                    buffer.SetCurrentLength(size as u32)?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&buffer)?;
                    self.stamp(&sample, frame.n)?;
                    Ok(sample)
                }
            })();
            self.pool.give(frame.slot);
            unsafe { mft.ProcessInput(0, &sample?, 0)? };
            while self.process_output(mft)? {}
        }
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        while self.process_output(mft)? {}
        Ok(())
    }

    fn run_ffmpeg(&mut self, mut sw: SwAv1, rx: Receiver<Frame>) -> Result<()> {
        let mut stdin = sw.stdin.take().context("missing ffmpeg stdin")?;
        let mut stdout = sw.stdout.take().context("missing ffmpeg stdout")?;
        let out = self.out.clone();
        let fps = self.fps.max(1);
        let sent = Arc::new(Mutex::new(VecDeque::<i64>::new()));
        let sent_reader = sent.clone();
        let reader = thread::spawn(move || -> Result<()> {
            crate::av1::read_ivf_header(&mut stdout).context("reading SVT-AV1 IVF header")?;
            let mut pkt = Vec::new();
            let mut cfg: Option<crate::av1::Av1Config> = None;
            let mut last = -1i64;
            while let Some(_ivf_pts) = crate::av1::read_ivf_frame(&mut stdout, &mut pkt).context("reading SVT-AV1 IVF frame")? {
                let sample = crate::av1::pack_sample(&pkt);
                // A packet a frame: its number taken even when nothing of
                // it is kept, so the frames after keep their times.
                let n = sent_reader.lock().unwrap().pop_front().unwrap_or(last + 1);
                last = n;
                if sample.data.is_empty() {
                    continue;
                }
                if let Some(c) = sample.config {
                    cfg = Some(c);
                }
                let key = sample.key;
                let mut data = sample.data;
                if key
                    && let Some(c) = &cfg
                {
                    data = crate::av1::with_sequence_header(data, c.record());
                }
                let config = if key { cfg.clone().map(VideoConfig::Av1) } else { None };
                let pts = n as f64 / fps as f64;
                if out
                    .send(WriterCommand::Media(Media::Video {
                        frame: VideoFrame(Arc::new(EncodedFrame { data: Arc::from(data), config })),
                        pts,
                        key,
                    }))
                    .is_err()
                {
                    bail!("the file writer stopped");
                }
            }
            Ok(())
        });

        let mut buf = vec![0u8; self.width as usize * self.height as usize * 3 / 2];
        for frame in rx {
            let res = self.readback_nv12(frame.slot, &mut buf);
            self.pool.give(frame.slot);
            res?;
            sent.lock().unwrap().push_back(frame.n);
            if let Err(e) = stdin.write_all(&buf) {
                drop(stdin);
                let _ = reader.join();
                let _ = sw.child.wait();
                let err = sw.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
                bail!("writing frame to SVT-AV1 failed: {e}{}", if err.trim().is_empty() { String::new() } else { format!(" ({})", err.trim()) });
            }
        }
        drop(stdin);
        let read_res = reader.join().map_err(|_| anyhow!("SVT-AV1 reader panicked"))?;
        let status = sw.child.wait()?;
        let err = sw.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        if !status.success() {
            bail!("SVT-AV1 exited with {status}{}", if err.trim().is_empty() { String::new() } else { format!(": {}", err.trim()) });
        }
        read_res
    }

    fn input_hardware(&mut self, mft: &IMFTransform, frame: Frame) -> Result<()> {
        let result = (|| -> Result<()> {
            unsafe {
                let tracked = MFCreateTrackedSample()?;
                let sample: IMFSample = tracked.cast()?;
                let tex = &self.pool.textures[frame.slot];
                let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
                if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                    buffer.SetCurrentLength(b2.GetContiguousLength()?)?;
                }
                sample.AddBuffer(&buffer)?;
                self.stamp(&sample, frame.n)?;
                let release: IMFAsyncCallback = Release { pool: self.pool.clone(), slot: frame.slot, given: Instant::now() }.into();
                tracked.SetAllocator(&release, None)?;
                {
                    use std::sync::atomic::Ordering::Relaxed;
                    let now = HELD_NOW.fetch_add(1, Relaxed) + 1;
                    HELD_PEAK.fetch_max(now, Relaxed);
                }
                mft.ProcessInput(0, &sample, 0)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.pool.give(frame.slot);
        }
        result
    }

    /// Copy an NV12 GPU texture slot into CPU memory (`buf`).
    /// Copy frame `slot` to memory for a CPU encoder, into `dst`: NV12 with
    /// its rows packed, `width × height × 3/2` bytes.
    fn readback_nv12(&mut self, slot: usize, dst: &mut [u8]) -> Result<()> {
        let (w, h) = (self.width as usize, self.height as usize);
        ensure!(dst.len() >= w * h * 3 / 2, "a frame's buffer is too small");
        if self.staging.is_none() {
            self.staging = Some(self.gpu.texture(self.width, self.height, DXGI_FORMAT_NV12, 0, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32)?);
        }
        let staging = self.staging.as_ref().unwrap();
        unsafe {
            self.gpu.context.CopyResource(staging, &self.pool.textures[slot]);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let src = mapped.pData as *const u8;
            // Y plane, then the interleaved UV plane (half height), which
            // follows the Y plane's rows in the mapped texture.
            for row in 0..h + h / 2 {
                std::ptr::copy_nonoverlapping(src.add(row * pitch), dst.as_mut_ptr().add(row * w), w);
            }
            self.gpu.context.Unmap(staging, 0);
        }
        Ok(())
    }

    fn stamp(&self, sample: &IMFSample, n: i64) -> windows::core::Result<()> {
        let fps = self.fps.max(1) as i64;
        unsafe {
            sample.SetSampleTime(n * 10_000_000 / fps)?;
            sample.SetSampleDuration(10_000_000 / fps)
        }
    }

    fn process_output(&mut self, mft: &IMFTransform) -> Result<bool> {
        unsafe {
            let info = mft.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
            let own = if provides {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(self.width * self.height))?)?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let result = mft.ProcessOutput(0, &mut buf, &mut status);
            let sample = ManuallyDrop::take(&mut buf[0].pSample);
            drop(ManuallyDrop::take(&mut buf[0].pEvents));
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = mft.GetOutputAvailableType(0, 0)?;
                    mft.SetOutputType(0, &t, 0)?;
                    if let Some(c) = sequence_header(mft, self.codec) {
                        self.config = Some(c);
                    }
                    return Ok(true);
                }
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { return Ok(true) };
            let n = ((sample.GetSampleTime().unwrap_or(0) as f64) * self.fps as f64 / 1e7).round() as i64;
            // The writer takes frames in the order they're shown. One asked
            // for none but making B-frames anyway (in the order they're
            // decoded) would play out of order: an export stops, and ffmpeg
            // makes it; a recording goes on, and the next ones' encoders work
            // in low latency, which never reorders (see `low_latency`).
            if let Some(last) = self.last_out.filter(|&l| n <= l) {
                if self.export {
                    bail!("the encoder gave frame {n} after frame {last}: B-frames, though asked for none");
                }
                if !REORDERED.swap(true, Ordering::Relaxed) {
                    log::warn!("the encoder gave frame {n} after frame {last}: B-frames, though asked for none; from the next recording on, it works in low latency");
                }
            }
            self.last_out = Some(n);
            let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let raw = std::slice::from_raw_parts(ptr, len as usize);

            let (data, key, frame_cfg) = match self.codec {
                VideoCodec::H264 => {
                    let frame = annexb_to_avcc(raw);
                    (frame.data, frame.idr || clean, frame.config.map(VideoConfig::Avc))
                }
                VideoCodec::Av1 => {
                    let packed = crate::av1::pack_sample(raw);
                    (packed.data, packed.key || clean, packed.config.map(VideoConfig::Av1))
                }
            };
            buffer.Unlock()?;

            if data.is_empty() {
                return Ok(true);
            }
            if let Some(c) = frame_cfg {
                self.config = Some(c);
            }
            let mut out_data = data;
            if self.codec == VideoCodec::Av1
                && key
                && let Some(VideoConfig::Av1(cfg)) = &self.config
            {
                out_data = crate::av1::with_sequence_header(out_data, cfg.record());
            }
            let config = if key { self.config.clone() } else { None };
            let pts = n as f64 / self.fps as f64;
            let media = if let Some(rendition) = self.stream {
                let avcc = match config {
                    Some(VideoConfig::Avc(c)) => Some(Arc::from(c.record())),
                    _ => None,
                };
                Media::Stream(crate::stream::StreamFrame { rendition, data: Arc::from(out_data), avcc, pts, key })
            } else {
                Media::Video { frame: VideoFrame(Arc::new(EncodedFrame { data: Arc::from(out_data), config })), pts, key }
            };
            if self.out.send(WriterCommand::Media(media)).is_err() {
                bail!("the file writer stopped");
            }
            Ok(true)
        }
    }
}

fn sequence_header(mft: &IMFTransform, codec: VideoCodec) -> Option<VideoConfig> {
    unsafe {
        let t = mft.GetOutputCurrentType(0).ok()?;
        let read_blob = |key: &windows::core::GUID| -> Option<Vec<u8>> {
            let size = t.GetBlobSize(key).ok()?;
            let mut blob = vec![0u8; size as usize];
            t.GetBlob(key, &mut blob, None).ok()?;
            Some(blob)
        };
        match codec {
            VideoCodec::H264 => {
                let blob = read_blob(&MF_MT_MPEG_SEQUENCE_HEADER)?;
                annexb_to_avcc(&blob).config.map(VideoConfig::Avc)
            }
            VideoCodec::Av1 => {
                let blob = read_blob(&MF_MT_MPEG_SEQUENCE_HEADER).or_else(|| read_blob(&MF_MT_USER_DATA))?;
                crate::av1::pack_sample(&blob)
                    .config
                    .or_else(|| crate::av1::Av1Config::from_record(blob))
                    .map(VideoConfig::Av1)
            }
        }
    }
}

#[implement(IMFAsyncCallback)]
struct Release {
    pool: Arc<TexturePool>,
    slot: usize,
    given: Instant,
}

pub(crate) static HELD_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HELD_SUM_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HELD_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Frames the hardware encoder holds now, and the most it held at once since
/// the frame stats last said (how many it works on together).
pub(crate) static HELD_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static HELD_PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl IMFAsyncCallback_Impl for Release_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, _result: windows::core::Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        let us = self.given.elapsed().as_micros() as u64;
        HELD_MAX_US.fetch_max(us, Relaxed);
        HELD_SUM_US.fetch_add(us, Relaxed);
        HELD_N.fetch_add(1, Relaxed);
        let _ = HELD_NOW.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
        self.pool.give(self.slot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::{Command, Stdio};

    #[test]
    fn a_tenth_of_a_second_waits() {
        let lens: Vec<usize> = [30, 60, 120, 240, 540].into_iter().map(super::queue_len).collect();
        assert_eq!(lens, [8, 8, 12, 24, 24]);
    }

    fn write_synthetic_nv12_frame(w: usize, h: usize, frame: usize, y_plane: &mut [u8], uv_plane: &mut [u8]) {
        // Smooth BT.709 color gradients + moving luminance wave + binary frame-counter blocks.
        let shift = frame * 4;
        for row in 0..h {
            let y_row = &mut y_plane[row * w..(row + 1) * w];
            let v_norm = row as f32 / h as f32;
            for (x, px) in y_row.iter_mut().enumerate() {
                let u_norm = ((x + shift) % w) as f32 / w as f32;
                let wave = 0.5 + 0.25 * (u_norm * std::f32::consts::TAU * 2.0).sin() + 0.25 * (v_norm * std::f32::consts::TAU).cos();
                *px = (24.0 + wave * 200.0) as u8;
            }
        }
        for row in 0..h / 2 {
            let uv_row = &mut uv_plane[row * w..(row + 1) * w];
            let v_norm = row as f32 / (h / 2) as f32;
            for pair in 0..w / 2 {
                let u_norm = ((pair * 2 + shift) % w) as f32 / w as f32;
                let cb = 128.0 + 48.0 * (u_norm * std::f32::consts::TAU).sin();
                let cr = 128.0 + 48.0 * (v_norm * std::f32::consts::TAU).cos();
                uv_row[pair * 2] = cb as u8;
                uv_row[pair * 2 + 1] = cr as u8;
            }
        }
        for bit in 0..8usize {
            let luma = if ((frame >> bit) & 1) != 0 { 220 } else { 32 };
            let x0 = 32 + bit * 40;
            for row in 32..64 {
                for x in x0..x0 + 32 {
                    y_plane[row * w + x] = luma;
                }
            }
        }
    }

    fn encode_synthetic_av1(
        size: (u32, u32),
        fps: u32,
        kbps: u32,
        frames: usize,
        mode: EncoderMode,
        mp4: &Path,
        raw_nv12: Option<&Path>,
    ) -> String {
        let (w, h) = size;
        super::super::system::com_init();
        let gpu = Gpu::for_capture().expect("GPU for capture");
        let spec = crate::mp4mux::Spec {
            width: w,
            height: h,
            fps,
            audio_titles: Vec::new(),
            audio_bitrate: 0,
            comment: String::new(),
            mov: false,
            reorder: 0,
        };
        let (tx, rx) = mpsc::channel::<WriterCommand>();
        let mp4_path = mp4.to_path_buf();
        let writer_thread = thread::spawn(move || -> Result<()> {
            let mut fw = crate::mp4file::FileWriter::create(&mp4_path, &crate::mp4file::Layout { spec }, 0.0, fps, false)?;
            for cmd in rx {
                if let WriterCommand::Media(m) = cmd {
                    fw.append(&m)?;
                }
            }
            fw.finish()
        });

        let setup = Setup { codec: VideoCodec::Av1, mode, fps, kbps, export: false, stream: None };
        let encoder = Encoder::start_with(&gpu, w, h, setup, tx).expect("AV1 encoder start");
        let name = encoder.name.clone();

        let staging = gpu
            .texture(
                w,
                h,
                DXGI_FORMAT_NV12,
                0,
                D3D11_USAGE_STAGING,
                windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_WRITE.0 as u32,
            )
            .expect("staging NV12");
        let (wu, hu) = (w as usize, h as usize);
        let mut y_plane = vec![16u8; wu * hu];
        let mut uv_plane = vec![128u8; wu * hu / 2];
        let mut raw_file = raw_nv12.map(|p| std::io::BufWriter::new(std::fs::File::create(p).unwrap()));

        for f in 0..frames {
            write_synthetic_nv12_frame(wu, hu, f, &mut y_plane, &mut uv_plane);
            if let Some(rf) = raw_file.as_mut() {
                rf.write_all(&y_plane).unwrap();
                rf.write_all(&uv_plane).unwrap();
            }
            let slot = loop {
                if let Some(s) = encoder.pool.take() {
                    break s;
                }
                assert!(!encoder.failed(), "encoder failed mid-run");
                thread::sleep(Duration::from_millis(1));
            };
            unsafe {
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                gpu.context
                    .Map(&staging, 0, windows::Win32::Graphics::Direct3D11::D3D11_MAP_WRITE, 0, Some(&mut mapped))
                    .unwrap();
                let dst = mapped.pData as *mut u8;
                let pitch = mapped.RowPitch as usize;
                for row in 0..hu {
                    std::ptr::copy_nonoverlapping(y_plane[row * wu..].as_ptr(), dst.add(row * pitch), wu);
                }
                let uv_dst = dst.add(hu * pitch);
                for row in 0..hu / 2 {
                    std::ptr::copy_nonoverlapping(uv_plane[row * wu..].as_ptr(), uv_dst.add(row * pitch), wu);
                }
                gpu.context.Unmap(&staging, 0);
                gpu.context.CopyResource(&encoder.pool.textures[slot], &staging);
                gpu.context.Flush();
            }
            assert!(encoder.encode_waiting(slot, f as i64), "encode frame {f}");
        }
        drop(raw_file);
        assert!(encoder.finish(), "encoder finish");
        writer_thread.join().unwrap().expect("mp4 writer finish");
        name
    }

    fn ffprobe_video(mp4: &Path) -> String {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-count_frames",
                "-show_entries",
                "stream=codec_name,width,height,pix_fmt,nb_read_frames",
                "-of",
                "default=nw=1",
            ])
            .arg(mp4)
            .output()
            .expect("run ffprobe");
        assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    #[test]
    #[ignore = "Hardware AV1 encode+decode roundtrip: cargo test -p capture av1_hardware_encode_decode_roundtrip -- --ignored --nocapture"]
    fn av1_hardware_encode_decode_roundtrip() {
        assert!(crate::av1_support().hardware, "hardware AV1 encoder unavailable");
        assert!(crate::av1_decode_available(), "AV1 D3D11 decoder unavailable");
        let dir = std::env::temp_dir().join(format!("hc-hw-av1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("hw_av1.mp4");
        let raw = dir.join("src.nv12");

        let name = encode_synthetic_av1((1920, 1080), 60, 9000, 120, EncoderMode::HardwareOnly, &mp4, Some(&raw));
        eprintln!("hardware AV1 encoder: {name}");
        assert!(name.contains("AV1"), "expected AV1 encoder, got {name}");

        let probe = ffprobe_video(&mp4);
        eprintln!("ffprobe hw_av1:\n{probe}");
        assert!(probe.contains("codec_name=av1"), "{probe}");
        assert!(probe.contains("width=1920") && probe.contains("height=1080"), "{probe}");
        assert!(probe.contains("pix_fmt=yuv420p"), "{probe}");
        assert!(probe.contains("nb_read_frames=120"), "{probe}");

        let mut direct = super::super::decode::Decoder::open(&mp4, 1920, None).expect("open direct AV1 decoder");
        assert_eq!(direct.way(), "direct");
        let mut count = 0usize;
        let mut last_idx = None;
        while let Some(p) = direct.next().unwrap() {
            if let Some(prev) = last_idx {
                assert!(p.index > prev, "non-monotonic index {} after {prev}", p.index);
            }
            last_idx = Some(p.index);
            count += 1;
        }
        assert_eq!(count, 120, "decoded {count} of 120 frames");

        let mut reader = super::super::decode::Decoder::open_file_reader(&mp4, 1920, None).expect("open file reader AV1 decoder");
        for target in [0u64, 60, 95] {
            let a = direct.frame(target).unwrap().expect("direct seek frame");
            let b = reader.frame(target).unwrap().expect("reader seek frame");
            assert_eq!(a.index, b.index);
            assert_eq!(a.rgba.len(), b.rgba.len());
            let max_diff = a.rgba.iter().zip(&b.rgba).map(|(&x, &y)| x.abs_diff(y)).max().unwrap_or(0);
            assert!(max_diff <= 1, "seek frame {target} differed by {max_diff} LSB");
        }

        let psnr_out = Command::new("ffmpeg")
            .args(["-hide_banner", "-i"])
            .arg(&mp4)
            .args([
                "-f", "rawvideo", "-pix_fmt", "nv12", "-s", "1920x1080", "-r", "60",
                "-color_range", "tv", "-colorspace", "bt709", "-i",
            ])
            .arg(&raw)
            .args(["-lavfi", "[0:v]settb=1/60,setpts=N[a];[1:v]settb=1/60,setpts=N[b];[a][b]psnr", "-f", "null", "-"])
            .stdout(Stdio::null())
            .output()
            .expect("ffmpeg psnr");
        assert!(psnr_out.status.success(), "ffmpeg psnr failed");
        let stderr = String::from_utf8_lossy(&psnr_out.stderr);
        eprintln!("hw_av1 bytes: {}", std::fs::metadata(&mp4).unwrap().len());
        if let Some(line) = stderr.lines().find(|l| l.contains("average:")) {
            eprintln!("psnr line: {line}");
        }
        let avg_psnr: f64 = stderr
            .split("average:")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse().ok())
            .expect("parse PSNR average from ffmpeg stderr");
        eprintln!("hw AV1 PSNR average: {avg_psnr:.2} dB");
        assert!(avg_psnr >= 38.0, "PSNR too low: {avg_psnr}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// AV1 asked of the CPU where ffmpeg has no SVT-AV1 (the Windows
    /// release's has none): an H.264 recording, not one without a picture.
    #[test]
    #[ignore = "needs an ffmpeg without SVT-AV1 beside the test: cargo test -p capture av1_without_svt_records_h264 -- --ignored --nocapture"]
    fn av1_without_svt_records_h264() {
        assert!(!has_svtav1(), "this ffmpeg has SVT-AV1: put one without it (the release's) beside the test");
        let dir = std::env::temp_dir().join(format!("hc-no-svt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("fallback.mp4");
        let name = encode_synthetic_av1((1280, 720), 60, 6000, 60, EncoderMode::Software, &mp4, None);
        eprintln!("encoder: {name}");
        assert!(!name.contains("SVT"), "SVT-AV1 started without being there: {name}");
        let probe = ffprobe_video(&mp4);
        assert!(probe.contains("codec_name=h264"), "{probe}");
        assert!(probe.contains("nb_read_frames=60"), "{probe}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "SVT-AV1 software encode+decode roundtrip: cargo test -p capture svtav1_software_encode_roundtrip -- --ignored --nocapture"]
    fn svtav1_software_encode_roundtrip() {
        assert!(crate::av1_support().software, "SVT-AV1 software encoder unavailable");
        assert!(crate::av1_decode_available(), "AV1 decoder unavailable");
        let dir = std::env::temp_dir().join(format!("hc-sw-av1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("sw_av1.mp4");

        let name = encode_synthetic_av1((1280, 720), 60, 6000, 60, EncoderMode::Software, &mp4, None);
        eprintln!("software AV1 encoder: {name}");
        assert!(name.contains("SVT-AV1"), "expected SVT-AV1 encoder, got {name}");

        let probe = ffprobe_video(&mp4);
        eprintln!("ffprobe sw_av1:\n{probe}");
        assert!(probe.contains("codec_name=av1"), "{probe}");
        assert!(probe.contains("width=1280") && probe.contains("height=720"), "{probe}");
        assert!(probe.contains("nb_read_frames=60"), "{probe}");

        let mut direct = super::super::decode::Decoder::open(&mp4, 1280, None).expect("open direct AV1 decoder");
        assert_eq!(direct.way(), "direct");
        let mut count = 0usize;
        let mut last_idx = None;
        while let Some(p) = direct.next().unwrap() {
            if let Some(prev) = last_idx {
                assert!(p.index > prev, "non-monotonic index {} after {prev}", p.index);
            }
            last_idx = Some(p.index);
            count += 1;
        }
        assert_eq!(count, 60, "decoded {count} of 60 frames");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
