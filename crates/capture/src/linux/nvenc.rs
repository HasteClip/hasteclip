//! Recording with NVIDIA's video encoder (NVENC) directly (`nvenc.c`)
//! instead of through an ffmpeg process. Where the frame is made on the
//! graphics card (`super::gpu_frame`), it's made straight into memory NVENC
//! reads (Vulkan's, shared with CUDA), so no frame comes down to the CPU,
//! through a pipe to another process and back up to the card. Frames made
//! on the CPU (the screen read without the card) are copied up once.
//!
//! The pacer puts each frame in a free slot and goes on; a thread of ours
//! makes every call to the encoder (NVIDIA's driver lets one call wait on
//! another's: a frame handed in while the last one is being taken out
//! waited for it): it hands each frame to the card as it comes, with a few
//! in flight so the encoder never waits for the next, and takes each one's
//! bitstream out when it's done, in order, for the writer. A frame is
//! skipped only when every slot is busy.
//!
//! H.264 needs NVIDIA's driver 470.57 or newer (NVENC API 11.1); AV1, a card
//! that encodes it (RTX 40-series on) and API 12.0, which all their drivers
//! (520 on) take. The C side is built once for each (`nvenc_av1.c`).

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use anyhow::{Result, bail};

use super::gpu_frame::{Nv12Source, Nv12Target, nv12_len};
use crate::VideoCodec;
use crate::av1::Av1Config;
use crate::mp4file::{EncodedFrame, VideoFrame};
use crate::mp4mux::{AvcConfig, VideoConfig, annexb_to_avcc};
use crate::writer::{Command as WriterCommand, Media};

type Open = unsafe extern "C" fn(
    uuid: *const u8,
    width: c_int,
    height: c_int,
    fps: c_int,
    kbps: c_int,
    max_kbps: c_int,
    buf_kbits: c_int,
    gop: c_int,
    preset: c_int,
    quality: c_int,
    bframes: *mut c_int,
    code: *mut c_int,
    err: *mut c_char,
    errlen: c_int,
) -> *mut c_void;
type AddShared = unsafe extern "C" fn(e: *mut c_void, fd: c_int, alloc: u64, size: u64, pitch: c_int, err: *mut c_char, errlen: c_int) -> c_int;
type AddOwn = unsafe extern "C" fn(e: *mut c_void, pitch: c_int, err: *mut c_char, errlen: c_int) -> c_int;
type Upload = unsafe extern "C" fn(e: *mut c_void, slot: c_int, nv12: *const u8, err: *mut c_char, errlen: c_int) -> c_int;
type Encode = unsafe extern "C" fn(e: *mut c_void, slot: c_int, pts: i64, err: *mut c_char, errlen: c_int) -> c_int;
type Lock = unsafe extern "C" fn(e: *mut c_void, slot: c_int, data: *mut *const u8, len: *mut u32, pts: *mut i64, key: *mut c_int, err: *mut c_char, errlen: c_int) -> c_int;
type Unlock = unsafe extern "C" fn(e: *mut c_void, slot: c_int, locked: c_int);
type Slotted = unsafe extern "C" fn(e: *mut c_void, slot: c_int);
type Whole = unsafe extern "C" fn(e: *mut c_void);

unsafe extern "C" {
    fn hcnv_open(
        uuid: *const u8,
        width: c_int,
        height: c_int,
        fps: c_int,
        kbps: c_int,
        max_kbps: c_int,
        buf_kbits: c_int,
        gop: c_int,
        preset: c_int,
        quality: c_int,
        bframes: *mut c_int,
        code: *mut c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut c_void;
    fn hcnv_add_shared(e: *mut c_void, fd: c_int, alloc: u64, size: u64, pitch: c_int, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_add_own(e: *mut c_void, pitch: c_int, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_upload(e: *mut c_void, slot: c_int, nv12: *const u8, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_encode(e: *mut c_void, slot: c_int, pts: i64, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_lock(e: *mut c_void, slot: c_int, data: *mut *const u8, len: *mut u32, pts: *mut i64, key: *mut c_int, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_unlock(e: *mut c_void, slot: c_int, locked: c_int);
    fn hcnv_release(e: *mut c_void, slot: c_int);
    fn hcnv_end(e: *mut c_void);
    fn hcnv_close(e: *mut c_void);

    fn hcnv_av1_open(
        uuid: *const u8,
        width: c_int,
        height: c_int,
        fps: c_int,
        kbps: c_int,
        max_kbps: c_int,
        buf_kbits: c_int,
        gop: c_int,
        preset: c_int,
        quality: c_int,
        bframes: *mut c_int,
        code: *mut c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut c_void;
    fn hcnv_av1_add_shared(e: *mut c_void, fd: c_int, alloc: u64, size: u64, pitch: c_int, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_av1_add_own(e: *mut c_void, pitch: c_int, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_av1_upload(e: *mut c_void, slot: c_int, nv12: *const u8, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_av1_encode(e: *mut c_void, slot: c_int, pts: i64, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_av1_lock(e: *mut c_void, slot: c_int, data: *mut *const u8, len: *mut u32, pts: *mut i64, key: *mut c_int, err: *mut c_char, errlen: c_int) -> c_int;
    fn hcnv_av1_unlock(e: *mut c_void, slot: c_int, locked: c_int);
    fn hcnv_av1_release(e: *mut c_void, slot: c_int);
    fn hcnv_av1_end(e: *mut c_void);
    fn hcnv_av1_close(e: *mut c_void);
}

/// One build of the C side: H.264's (NVENC API 11.1) or AV1's (12.0).
struct Api {
    open: Open,
    add_shared: AddShared,
    add_own: AddOwn,
    upload: Upload,
    encode: Encode,
    lock: Lock,
    unlock: Unlock,
    release: Slotted,
    end: Whole,
    close: Whole,
}

static H264_API: Api = Api {
    open: hcnv_open,
    add_shared: hcnv_add_shared,
    add_own: hcnv_add_own,
    upload: hcnv_upload,
    encode: hcnv_encode,
    lock: hcnv_lock,
    unlock: hcnv_unlock,
    release: hcnv_release,
    end: hcnv_end,
    close: hcnv_close,
};

static AV1_API: Api = Api {
    open: hcnv_av1_open,
    add_shared: hcnv_av1_add_shared,
    add_own: hcnv_av1_add_own,
    upload: hcnv_av1_upload,
    encode: hcnv_av1_encode,
    lock: hcnv_av1_lock,
    unlock: hcnv_av1_unlock,
    release: hcnv_av1_release,
    end: hcnv_av1_end,
    close: hcnv_av1_close,
};

impl Api {
    fn of(codec: VideoCodec) -> &'static Api {
        match codec {
            VideoCodec::H264 => &H264_API,
            VideoCodec::Av1 => &AV1_API,
        }
    }
}

/// `hcnv_open`'s codes for "no NVIDIA driver here" and "this card doesn't
/// encode the codec" (AV1 before the RTX 40-series).
const NO_DRIVER: c_int = 1;
const NO_CODEC: c_int = 3;

/// Room for the C side to say what went wrong.
struct Why([c_char; 512]);

impl Why {
    fn new() -> Self {
        Self([0; 512])
    }

    fn buf(&mut self) -> *mut c_char {
        self.0.as_mut_ptr()
    }

    fn room(&self) -> c_int {
        self.0.len() as c_int
    }

    fn text(&self) -> String {
        // SAFETY: zeroed to begin with, and the C side writes terminated strings.
        unsafe { CStr::from_ptr(self.0.as_ptr()) }.to_string_lossy().trim().to_owned()
    }
}

/// The C side's encoder (and which build of it): frames go in on the
/// pacer's thread and come out on ours at the same time, which NVIDIA's
/// synchronous mode allows (each call makes the session's CUDA context
/// current on its own thread).
struct Session(*mut c_void, &'static Api);

// SAFETY: see above; the pointer is only freed on drop, when no one else has it.
unsafe impl Send for Session {}
// SAFETY: as above.
unsafe impl Sync for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: ours, and every frame has been taken.
        unsafe { (self.1.close)(self.0) };
    }
}

/// One frame's memory.
struct Slot {
    index: c_int,
    /// Where the card makes the frame; `None`: CUDA's own memory, the frame
    /// copied into it from ours.
    target: Option<Nv12Target>,
    /// Which picture it holds (`Picture::version`): a still screen isn't
    /// made or copied again.
    holds: Option<u64>,
}

/// How many frames can be in flight: a twentieth of a second's, so a slow
/// moment doesn't skip frames, at least 6, at most 32 (each is a frame's
/// memory on the card, 5.5 MB at 1440p).
fn slots(fps: u32) -> usize {
    (fps as usize / 20).clamp(6, 32)
}

/// NVIDIA's preset for this many pixels a second (1 fastest, 7 best): the
/// slower presets compress better, but one encoder only gets through so
/// many pixels a second with each, and past that frames are skipped. An RTX
/// 4060 Ti's (one encoder, moving pictures) takes ~1 billion a second at P4
/// (1080p 475 fps, 1440p 275) and ~1.3 billion at P2 (1080p 612, 1440p
/// 386); older cards' fewer, so each step leaves room.
fn preset(width: u32, height: u32, fps: u32) -> c_int {
    let rate = width as u64 * height as u64 * fps as u64;
    match rate {
        r if r <= 1920 * 1080 * 144 => 4,
        r if r <= 2560 * 1440 * 165 => 3,
        r if r <= 2560 * 1440 * 240 => 2,
        _ => 1,
    }
}

/// A running encoder.
pub(crate) struct Nvenc {
    /// Slots free for the next frame, and where they come back to.
    free: Receiver<Slot>,
    free_tx: Sender<Slot>,
    /// Frames to encode, to the thread that does.
    frames: Option<SyncSender<(Slot, i64)>>,
    worker: Option<JoinHandle<()>>,
    session: Option<Arc<Session>>,
    /// Encoding stopped working (said once): every frame since is skipped.
    broken: Arc<AtomicBool>,
    /// Bytes in a frame from the CPU.
    nv12_len: usize,
}

impl Nvenc {
    /// Start encoding `width`×`height` frames at `fps` and `kbps` into
    /// `out` as `codec`: made on the card by `picture`, or (`None`) handed
    /// in from the CPU. For an `export` (not live: frames can take longer)
    /// tuned for quality, H.264 with B-frames (frames then reach `out` in
    /// decode order, up to 3 before the frames shown first: see
    /// `Spec::reorder`), for a better picture in as many bits. `Ok(None)`
    /// where there's no NVIDIA driver, or the card doesn't encode `codec`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(width: u32, height: u32, fps: u32, kbps: u32, codec: VideoCodec, out: Sender<WriterCommand>, picture: Option<&dyn Nv12Source>, export: bool) -> Result<Option<Self>> {
        // Exports too: slower presets made the same picture (P6 against P4,
        // tuned for quality, within 0.01 dB SSIM) at two thirds the speed.
        let preset = preset(width, height, fps);
        let started = Self::open(width, height, fps, kbps, codec, preset, export, out, picture);
        if let Ok(Some(_)) = &started {
            let from = if picture.is_some() { "made in the card's memory" } else { "copied up from ours" };
            log::info!("video encoder: NVIDIA NVENC, {} ({width}x{height} at {fps} fps, preset P{preset}, frames {from})", codec.label());
        }
        started
    }

    #[allow(clippy::too_many_arguments)]
    fn open(width: u32, height: u32, fps: u32, kbps: u32, codec: VideoCodec, preset: c_int, export: bool, out: Sender<WriterCommand>, picture: Option<&dyn Nv12Source>) -> Result<Option<Self>> {
        let api = Api::of(codec);
        let kbps = kbps.max(100);
        // A file to watch, not to cut clips from: keyframes every few
        // seconds (as x264's), the bitrate free to follow the picture.
        let (gop, max_kbps, buf_kbits) = if export { ((fps * 4).min(600), kbps * 3, kbps * 6) } else { (crate::keyframe_every(fps), kbps * 3 / 2, kbps * 2) };
        // In bits, NVIDIA's rates are 32-bit.
        let (max_kbps, buf_kbits) = (max_kbps.min(4_000_000), buf_kbits.min(4_000_000));
        let uuid = picture.map(|p| p.gpu().uuid);
        let (mut why, mut code, mut bframes) = (Why::new(), 0, 0);
        // SAFETY: valid arguments, and room for the error.
        let raw = unsafe {
            (api.open)(
                uuid.as_ref().map_or(std::ptr::null(), |u| u.as_ptr()),
                width as c_int,
                height as c_int,
                fps as c_int,
                kbps as c_int,
                max_kbps as c_int,
                buf_kbits as c_int,
                gop as c_int,
                preset,
                c_int::from(export),
                &mut bframes,
                &mut code,
                why.buf(),
                why.room(),
            )
        };
        if raw.is_null() {
            if code == NO_DRIVER || code == NO_CODEC {
                return Ok(None);
            }
            bail!("{}", why.text());
        }
        let session = Arc::new(Session(raw, api));
        let (free_tx, free) = mpsc::channel();
        // B-frames wait on the card for the frame after them, and their
        // bitstreams come out in another order: more frames are out at once.
        let count = slots(fps).max(IN_FLIGHT + 2 * bframes as usize + 2);
        let (frames, frames_rx) = mpsc::sync_channel(count);
        // Made now, so that dropping it on the way out frees everything in order.
        let mut enc = Self {
            free,
            free_tx: free_tx.clone(),
            frames: Some(frames),
            worker: None,
            session: Some(session.clone()),
            broken: Arc::new(AtomicBool::new(false)),
            nv12_len: nv12_len(width, height),
        };
        // Rows aligned for the encoder where the card makes the frame; as
        // they come where it's copied from ours.
        let pitch = if picture.is_some() { width.next_multiple_of(256) } else { width };
        for _ in 0..count {
            let mut why = Why::new();
            let slot = match picture {
                Some(p) => {
                    let size = (pitch as u64 * height as u64 * 3 / 2).next_multiple_of(4);
                    let (buffer, fd, allocated) = p.gpu().shared_buffer(size)?;
                    // SAFETY: the session is open; the fd is handed over.
                    let index = unsafe { (api.add_shared)(raw, fd.into_raw_fd(), allocated, size, pitch as c_int, why.buf(), why.room()) };
                    Slot { index, target: Some(p.nv12_target(buffer, pitch, (width, height), None)), holds: None }
                }
                // SAFETY: the session is open.
                None => Slot { index: unsafe { (api.add_own)(raw, pitch as c_int, why.buf(), why.room()) }, target: None, holds: None },
            };
            let failed = slot.index < 0;
            let _ = free_tx.send(slot);
            if failed {
                bail!("{}", why.text());
            }
        }
        let broken = enc.broken.clone();
        let packer = Packer::new(codec);
        enc.worker = Some(thread::Builder::new().name("nvenc".into()).spawn(move || encode_frames(&session, frames_rx, free_tx, &broken, fps, packer, out))?);
        Ok(Some(enc))
    }

    /// Encode frame `n`, made on the card by `picture` (its picture number
    /// `version`). False if it's skipped: every slot is busy, or encoding
    /// stopped working.
    pub(crate) fn encode_gpu(&self, picture: &dyn Nv12Source, version: u64, n: i64) -> bool {
        let Some(mut slot) = self.slot() else { return false };
        if slot.holds != Some(version) {
            if let Some(target) = &slot.target {
                picture.nv12_to(target);
            }
            slot.holds = Some(version);
        }
        self.hand_in(slot, n)
    }

    /// Encode frame `n`, `nv12` from the CPU (its picture number `version`).
    pub(crate) fn encode_cpu(&self, nv12: &[u8], version: u64, n: i64) -> bool {
        if nv12.len() < self.nv12_len {
            return false;
        }
        let Some(mut slot) = self.slot() else { return false };
        if slot.holds != Some(version) {
            let mut why = Why::new();
            let copied = match &self.session {
                Some(s) if slot.target.is_none() => {
                    // SAFETY: a slot of CUDA's own memory, free; `nv12` is a whole frame.
                    let done = unsafe { (s.1.upload)(s.0, slot.index, nv12.as_ptr(), why.buf(), why.room()) };
                    done == 0
                }
                _ => false,
            };
            if !copied {
                stop(&self.broken, &why);
                let _ = self.free_tx.send(slot);
                return false;
            }
            slot.holds = Some(version);
        }
        self.hand_in(slot, n)
    }

    /// A free slot, if encoding still works.
    fn slot(&self) -> Option<Slot> {
        if self.broken.load(Ordering::Relaxed) {
            return None;
        }
        self.free.try_recv().ok()
    }

    fn hand_in(&self, slot: Slot, n: i64) -> bool {
        match &self.frames {
            Some(frames) => frames.send((slot, n)).is_ok(),
            None => false,
        }
    }

    /// Whether encoding stopped working.
    pub(crate) fn failed(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// Encode what's handed in and wait for the last frame.
    pub(crate) fn finish(mut self) {
        drop(self.frames.take());
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        // The encoding thread finishes first (it has the session), then the
        // session closes, letting go of the slots' memory, and only then is
        // that memory freed.
        drop(self.frames.take());
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
        let slots: Vec<Slot> = self.free.try_iter().collect();
        drop(self.session.take());
        drop(slots);
    }
}

/// Frames in flight on the card at most: enough that it always has the
/// next one when it finishes a frame (handing one in takes ~0.1 ms).
const IN_FLIGHT: usize = 3;

fn stop(broken: &AtomicBool, why: &Why) {
    if !broken.swap(true, Ordering::Relaxed) {
        log::error!("video encoder (NVENC) stopped: {}", why.text());
    }
}

/// A frame handed to the card: its slot, its number, whether its slot's
/// bitstream has been taken out (the next one out when it went in, in the
/// order frames are decoded: with B-frames, maybe another frame's), and
/// whether its own frame has (then its picture is no longer needed).
struct Flying {
    slot: Slot,
    n: i64,
    taken: bool,
    encoded: bool,
}

/// Each bitstream taken out made into what the MP4 holds, with the setup
/// it needs (H.264's parameter sets, AV1's sequence header) kept from the
/// last keyframe that had it.
enum Packer {
    H264(Option<AvcConfig>),
    Av1(Option<Av1Config>),
}

impl Packer {
    fn new(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::H264 => Self::H264(None),
            VideoCodec::Av1 => Self::Av1(None),
        }
    }

    /// `bitstream` as an MP4 sample, whether it's a keyframe, and (one is)
    /// the setup to start a file with.
    fn pack(&mut self, bitstream: &[u8]) -> (Vec<u8>, bool, Option<VideoConfig>) {
        match self {
            Self::H264(config) => {
                let frame = annexb_to_avcc(bitstream);
                if let Some(c) = frame.config {
                    *config = Some(c);
                }
                let setup = if frame.idr { config.clone().map(VideoConfig::Avc) } else { None };
                (frame.data, frame.idr, setup)
            }
            // Temporal delimiters dropped, every OBU with its size, and
            // each keyframe with the sequence header in it, so a clip cut
            // at any keyframe plays (NVENC repeats it, but in case).
            Self::Av1(config) => {
                let sample = crate::av1::pack_sample(bitstream);
                if let Some(c) = sample.config {
                    *config = Some(c);
                }
                let data = match (&*config, sample.key) {
                    (Some(c), true) => crate::av1::with_sequence_header(sample.data, c.record()),
                    _ => sample.data,
                };
                let setup = if sample.key { config.clone().map(VideoConfig::Av1) } else { None };
                (data, sample.key, setup)
            }
        }
    }
}

/// Hand each frame to the card as it comes, and take the bitstreams out
/// when they're done, in order: the oldest when [`IN_FLIGHT`] are being
/// encoded, or when no new frame is waiting. B-frames wait for the frame
/// after them before any of them is encoded. Each frame is passed to the
/// writer as the frame number it went in with, and slots are freed once
/// their bitstream and their frame are both out.
fn encode_frames(session: &Session, frames: Receiver<(Slot, i64)>, free: Sender<Slot>, broken: &AtomicBool, fps: u32, mut packer: Packer, out: Sender<WriterCommand>) {
    let api = session.1;
    let mut flight: VecDeque<Flying> = VecDeque::new();
    // In `flight`: the next bitstream to take out, and the end of those
    // being encoded (the ones after wait for more frames).
    let (mut next_out, mut encoding) = (0usize, 0usize);
    let mut writer_gone = false;
    let (mut ended, mut flushed) = (false, false);
    loop {
        let next = if ended {
            None
        } else if next_out == encoding {
            match frames.recv() {
                Ok(f) => Some(f),
                Err(_) => {
                    ended = true;
                    None
                }
            }
        } else {
            match frames.try_recv() {
                Ok(f) => Some(f),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    ended = true;
                    None
                }
            }
        };
        if let Some((slot, n)) = next {
            if broken.load(Ordering::Relaxed) {
                let _ = free.send(slot);
                continue;
            }
            let mut why = Why::new();
            // SAFETY: a slot with a frame in it, not on the card.
            match unsafe { (api.encode)(session.0, slot.index, n, why.buf(), why.room()) } {
                0 => {
                    flight.push_back(Flying { slot, n, taken: false, encoded: false });
                    encoding = flight.len();
                }
                1 => flight.push_back(Flying { slot, n, taken: false, encoded: false }),
                _ => {
                    stop(broken, &why);
                    let _ = free.send(slot);
                    continue;
                }
            }
            if encoding - next_out < IN_FLIGHT {
                continue;
            }
        }
        if ended && !flushed {
            // SAFETY: the session is open; frames waiting get encoded.
            unsafe { (api.end)(session.0) };
            flushed = true;
            encoding = flight.len();
        }
        if next_out == encoding {
            if ended {
                break;
            }
            continue;
        }
        // Take out the oldest bitstream.
        let index = flight[next_out].slot.index;
        next_out += 1;
        let (mut data, mut len, mut pts, mut key) = (std::ptr::null(), 0u32, 0i64, 0);
        let mut why = Why::new();
        // SAFETY: the oldest bitstream, being encoded.
        let locked = unsafe { (api.lock)(session.0, index, &mut data, &mut len, &mut pts, &mut key, why.buf(), why.room()) } == 0;
        // SAFETY: locked, the bitstream is `len` bytes at `data` until unlocked.
        let frame = locked.then(|| packer.pack(unsafe { std::slice::from_raw_parts(data, len as usize) }));
        // SAFETY: as above; the bitstream isn't read after this.
        unsafe { (api.unlock)(session.0, index, c_int::from(locked)) };
        flight[next_out - 1].taken = true;
        // The frame in it is encoded: its picture can go. (Failed: the one
        // that went in with it, so every slot still comes back.)
        let done = if locked { flight.iter().position(|f| f.n == pts && !f.encoded) } else { None }.unwrap_or(next_out - 1);
        // SAFETY: that frame is no longer on the card.
        unsafe { (api.release)(session.0, flight[done].slot.index) };
        flight[done].encoded = true;
        while flight.front().is_some_and(|f| f.taken && f.encoded) {
            let f = flight.pop_front().expect("a frame");
            let _ = free.send(f.slot);
            next_out -= 1;
            encoding -= 1;
        }
        let Some((data, key, config)) = frame else {
            stop(broken, &why);
            continue;
        };
        if data.is_empty() || writer_gone {
            continue;
        }
        let media = Media::Video { frame: VideoFrame(Arc::new(EncodedFrame { data: Arc::from(data), config })), pts: pts as f64 / fps as f64, key };
        writer_gone = out.send(WriterCommand::Media(media)).is_err();
    }
    // Anything left (encoding failed on the way): its picture goes too.
    for f in flight {
        if !f.encoded {
            // SAFETY: the session is open; nothing more is encoded.
            unsafe { (api.release)(session.0, f.slot.index) };
        }
        let _ = free.send(f.slot);
    }
}

/// Whether NVIDIA's encoder makes AV1 here (a card with an AV1 encoder,
/// RTX 40-series on): a few frames encoded the first time it's asked
/// (about a second), then kept.
pub(crate) fn av1_works() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        let (w, h) = (640, 360);
        let (tx, rx) = mpsc::channel();
        let enc = match Nvenc::open(w, h, 30, 2000, VideoCodec::Av1, preset(w, h, 30), false, tx, None) {
            Ok(Some(e)) => e,
            Ok(None) => return false,
            Err(e) => {
                log::warn!("NVIDIA's AV1 encoder didn't start: {e:#}");
                return false;
            }
        };
        let grey = vec![128u8; nv12_len(w, h)];
        let frames = 5;
        for n in 0..frames {
            let t = std::time::Instant::now();
            while !enc.encode_cpu(&grey, 0, n) {
                if enc.failed() || t.elapsed() > std::time::Duration::from_secs(2) {
                    return false;
                }
                thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        let failed = enc.failed();
        enc.finish();
        let made: Vec<_> = rx.try_iter().filter_map(|c| match c {
            WriterCommand::Media(Media::Video { frame, key, .. }) => Some((key, frame.0.config.is_some())),
            _ => None,
        }).collect();
        let works = !failed && made.len() == frames as usize && made[0] == (true, true);
        if !works {
            log::info!("NVIDIA's AV1 encoder made {} frames of {frames}", made.len());
        }
        works
    })
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::{Duration, Instant};

    use super::super::gpu;
    use super::super::gpu_frame::GpuPicture;
    use super::super::image::Canvas;
    use super::super::screen::{Frame, Order};
    use super::*;

    const W: u32 = 640;
    const H: u32 = 360;

    /// A picture that moves: gradients shifting with `i`.
    pub(in super::super) fn picture(i: u32) -> Frame {
        let mut data = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                data.extend_from_slice(&[((x + y) / 2 + i * 3) as u8, (y + i * 2) as u8, (x + i * 4) as u8, 255]);
            }
        }
        Frame { width: W, height: H, stride: W as usize * 4, order: Order::Bgr, data, texture: None }
    }

    /// The frames the writer got from an encoder, as `codec`, put in an MP4
    /// by our own writer (`mp4mux`) and decoded by ffmpeg: each as NV12,
    /// with its time and whether it's a keyframe. The first must be a
    /// keyframe with the stream's setup.
    pub(in super::super) fn decoded(rx: &Receiver<WriterCommand>, codec: VideoCodec, (w, h): (u32, u32), fps: u32) -> (Vec<Vec<u8>>, Vec<(f64, bool)>) {
        let frames: Vec<(VideoFrame, f64, bool)> = rx
            .try_iter()
            .filter_map(|c| match c {
                WriterCommand::Media(Media::Video { frame, pts, key }) => Some((frame, pts, key)),
                _ => None,
            })
            .collect();
        let config = frames.first().and_then(|(f, ..)| f.0.config.clone()).expect("the first frame has the stream's setup");
        assert_eq!(config.codec(), codec);
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("hc-encoded-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.mp4");
        let spec = crate::mp4mux::Spec { width: w, height: h, fps, audio_titles: Vec::new(), audio_bitrate: 0, comment: String::new(), mov: false, reorder: 0 };
        let mut mux = crate::mp4mux::Muxer::create(&file, &spec, config, false).unwrap();
        for (frame, pts, key) in &frames {
            mux.video(frame.0.data.clone(), *pts, *key).unwrap();
        }
        mux.finish().unwrap();
        let out = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(&file)
            .args(["-f", "rawvideo", "-pix_fmt", "nv12", "-"])
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "ffmpeg reads it: {}", String::from_utf8_lossy(&out.stderr));
        let pictures = out.stdout.chunks(nv12_len(w, h)).map(<[u8]>::to_vec).collect();
        (pictures, frames.iter().map(|(_, pts, key)| (*pts, *key)).collect())
    }

    /// How far `got` is from `want`, on average per byte.
    pub(in super::super) fn mean_off(got: &[u8], want: &[u8]) -> f64 {
        let off: u64 = got.iter().zip(want).map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as u64).sum();
        off as f64 / want.len() as f64
    }

    /// Hand a frame in, waiting while every slot is busy.
    fn hand_in(mut encode: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !encode() {
            assert!(Instant::now() < until, "the encoder took no frame for 5 s");
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// What NVENC makes of frames from the card and from the CPU is what
    /// went in, give or take a little compression, in H.264 and (on a card
    /// that encodes it) AV1; frame N is at N/fps, the first a keyframe with
    /// the stream's setup, and the MP4 our writer makes of them plays.
    #[test]
    #[ignore = "uses NVIDIA's encoder: cargo test -p capture nvenc -- --ignored"]
    fn encodes_what_it_is_given() {
        let card = gpu::gpu().expect("a graphics card");
        let place = crate::ScreenPlacement::whole(crate::Framing::Fit);
        let n = 30u32;
        for codec in [VideoCodec::H264, VideoCodec::Av1] {
            for on_card in [true, false] {
                let mut pic = GpuPicture::new(card.clone(), W, H, place);
                let (tx, rx) = mpsc::channel();
                let Some(enc) = Nvenc::start(W, H, 60, 20_000, codec, tx, on_card.then_some(&pic), false).unwrap() else {
                    eprintln!("{}: no NVIDIA driver, or a card that doesn't encode it: nothing to test", codec.label());
                    continue;
                };
                let mut wanted = Vec::new();
                for i in 0..n {
                    let frame = picture(i);
                    let mut want = Vec::new();
                    if on_card {
                        assert!(pic.draw(&frame, i as u64 + 1));
                        pic.nv12(&mut want);
                        hand_in(|| enc.encode_gpu(&pic, i as u64, i as i64));
                    } else {
                        let mut canvas = Canvas::new(W, H);
                        canvas.draw_screen(&frame, &place, false);
                        canvas.to_nv12(&mut want);
                        hand_in(|| enc.encode_cpu(&want, i as u64, i as i64));
                    }
                    wanted.push(want);
                }
                enc.finish();
                let (pictures, frames) = decoded(&rx, codec, (W, H), 60);
                assert_eq!(frames.len(), n as usize, "every frame came out");
                assert!(frames[0].1, "the first is a keyframe");
                for (i, (pts, _)) in frames.iter().enumerate() {
                    assert!((pts - i as f64 / 60.0).abs() < 1e-9, "frame {i} at {pts}");
                }
                assert_eq!(pictures.len(), n as usize, "every frame decodes");
                let way = if on_card { "card" } else { "CPU" };
                for (i, (got, want)) in pictures.iter().zip(&wanted).enumerate() {
                    let mean = mean_off(got, want);
                    assert!(mean < 2.0, "{} from the {way}: frame {i} off by {mean:.2} on average", codec.label());
                }
                eprintln!("{} from the {way}: {n} frames match", codec.label());
            }
        }
    }

    /// How many frames a second NVENC takes from the card at each preset,
    /// and the CPU time each costs us: the frames are 8 different pictures
    /// already on the card, as a game's are, scaled and made NV12 there.
    /// H.264's; HC_CODEC=av1 for AV1's.
    #[test]
    #[ignore = "uses NVIDIA's encoder, takes a minute: cargo test --release -p capture nvenc_throughput -- --ignored --nocapture"]
    fn nvenc_throughput() {
        let codec = if std::env::var("HC_CODEC").as_deref() == Ok("av1") { VideoCodec::Av1 } else { VideoCodec::H264 };
        let card = gpu::gpu().expect("a graphics card");
        let place = crate::ScreenPlacement::whole(crate::Framing::Fit);
        let cpu_time = || {
            let mut u = unsafe { std::mem::zeroed::<libc::rusage>() };
            // SAFETY: a valid rusage to fill.
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
            (u.ru_utime.tv_sec + u.ru_stime.tv_sec) as f64 + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) as f64 / 1e6
        };
        for (w, h) in [(1920u32, 1080u32), (2560, 1440)] {
            // Pictures on the card, as the screen's arrive.
            let textures: Vec<Frame> = (0..8)
                .map(|k| {
                    let t = card.device.create_texture(&wgpu::TextureDescriptor {
                        label: None,
                        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    let data: Vec<u8> = (0..w * h).flat_map(|p| {
                        let (x, y) = (p % w, p / w);
                        [((x + y) / 4 + k * 9) as u8, (y / 2 + k * 5) as u8, ((x ^ y) / 8 + k * 3) as u8, 255]
                    }).collect();
                    card.queue.write_texture(
                        t.as_image_copy(),
                        &data,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                    Frame { width: w, height: h, stride: 0, order: Order::Bgr, data: Vec::new(), texture: Some(t) }
                })
                .collect();
            for preset in [1, 2, 3, 4] {
                let mut pic = GpuPicture::new(card.clone(), w, h, place);
                let (tx, rx) = mpsc::channel();
                let Some(enc) = Nvenc::open(w, h, 540, 50_000, codec, preset, false, tx, Some(&pic)).unwrap() else {
                    eprintln!("no NVIDIA driver, or a card that doesn't encode {}", codec.label());
                    return;
                };
                let frames = 1620u32;
                let (t0, c0) = (Instant::now(), cpu_time());
                let mut waited = 0u32;
                for i in 0..frames {
                    assert!(pic.draw(&textures[(i % 8) as usize], i as u64 + 1));
                    while !enc.encode_gpu(&pic, i as u64, i as i64) {
                        waited += 1;
                        std::thread::sleep(Duration::from_micros(100));
                    }
                }
                enc.finish();
                let (secs, cpu) = (t0.elapsed().as_secs_f64(), cpu_time() - c0);
                let out = rx.try_iter().filter(|c| matches!(c, WriterCommand::Media(_))).count();
                assert_eq!(out, frames as usize);
                eprintln!(
                    "{} {w}x{h} P{preset}: {:.0} fps, {:.2} ms CPU a frame ({:.0}% of a core at 540 fps), waited for a slot {waited} times",
                    codec.label(),
                    frames as f64 / secs,
                    cpu * 1000.0 / frames as f64,
                    cpu * 1000.0 / frames as f64 * 54.0
                );
            }
        }
    }
}
