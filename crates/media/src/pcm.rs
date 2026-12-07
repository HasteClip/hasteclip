//! A clip's sound, decoded into memory while it's already being played.
//!
//! Decoding a whole track takes the time to read the whole file (sound and
//! picture are interleaved in it): ~0.6 s for 5 minutes from the disk cache,
//! seconds from a hard drive (4 s for a 2-minute 26 Mb/s clip). Waiting for it
//! held up opening the player. Here every track fills in a block at a time
//! ([`BLOCK`]), and what's decoded is readable at once: playback starts with
//! the first block.
//!
//! It's decoded from where it's played ([`Pcm::playing_at`]), on from there
//! to the end, then what came before. Played somewhere not decoded yet (a
//! click ahead of where the decoding has got to), decoding starts over
//! there, once the playhead has settled: the sound comes within a moment,
//! instead of when the decoding from the start got there (it was silent
//! till then). Each run of decoding stops where it meets what's decoded
//! already. And it stops altogether once nothing has the sound any more (a
//! clip stepped past in the player): it read the rest of a clip that was no
//! longer playing, beside the next one's reading, on the same disk.
//!
//! No locks, so the audio callback never waits on the decoder: samples are
//! stored as `AtomicU32` (two 16-bit samples), and a block's bit is set once
//! all its frames are stored.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::PREVIEW_RATE;

/// Frames in a block: what's decoded is known a block at a time (21 ms).
pub const BLOCK: usize = 1024;

/// A run of decoding that starts part way decodes this many frames before
/// where it's wanted (0.1 s) and throws them away: a decoder starting part
/// way gets its first frames wrong (AAC's first one is half of an overlap
/// with the frame before, which it never had).
const PREROLL: usize = 4800;

/// Played somewhere not decoded yet, that the run under way won't get to
/// within this much of the sound (frames: 2 s, well under a tenth of a
/// second's decoding), ...
const NEAR: usize = 2 * PREVIEW_RATE as usize;

/// ... and the playhead has stayed within [`NEAR`] of where it went for this
/// long (it's played or paused there, not dragged through it): decoding
/// starts over there.
const SETTLE: Duration = Duration::from_millis(120);

/// Debug log (`HASTECLIP_DEBUG_VIDEO`, as the player's): when runs start
/// and how soon the sound they're for is there.
fn debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HASTECLIP_DEBUG_VIDEO").is_some())
}

/// Seconds a frame of the sound is at.
fn secs(frame: usize) -> f64 {
    frame as f64 / PREVIEW_RATE as f64
}

/// Sound being decoded right now, by any clip.
static DECODING: AtomicUsize = AtomicUsize::new(0);

/// Files whose sound is being decoded, and the flag that stops it.
static RUNNING: std::sync::Mutex<Vec<(std::path::PathBuf, Arc<AtomicBool>)>> = std::sync::Mutex::new(Vec::new());

/// Stop decoding `source`'s sound (it's about to be deleted: Windows won't
/// delete a file ffmpeg has open). What's decoded stays.
pub fn release(source: &Path) {
    for (path, cancel) in RUNNING.lock().unwrap().iter() {
        if path == source {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Some clip's sound is being decoded. Work that reads whole clips in the
/// background (scrub previews) waits for it: sharing a hard drive, they made
/// each other several times slower (12 s for a 2-minute clip's sound); one
/// after the other, the second reads the file from memory.
pub fn busy() -> bool {
    DECODING.load(Ordering::Relaxed) > 0
}

/// One track: stereo at [`PREVIEW_RATE`], each frame as two 16-bit samples
/// in one atomic (left in the low half). Half the memory of 32-bit floats
/// (a 10-minute clip's four tracks took 920 MB in the editor), and plenty
/// for listening: [`SCALE`] keeps one bit of headroom, so sound over full
/// scale (AAC can decode past it) isn't clipped, with its steps at -84 dBFS,
/// under the AAC sound's own noise.
pub struct PcmTrack {
    frames: Box<[AtomicU32]>,
    /// A bit for each block of [`BLOCK`] frames: decoded.
    filled: Box<[AtomicU64]>,
    /// Where its sound ends (frames), once decoding has got there:
    /// `usize::MAX` till then.
    end: AtomicUsize,
    /// A sample that isn't exactly zero has been decoded. Told before the
    /// samples are rounded to 16 bits, so the quietest real sound (a
    /// microphone's hiss under one step) still counts.
    heard: AtomicBool,
    /// Decoded all through without a fault (not stopped, not failed).
    finished: AtomicBool,
}

/// Full scale (1.0) as a stored sample: values up to ±2.0 fit.
const SCALE: f32 = 16_383.0;

#[inline]
fn pack(l: f32, r: f32) -> u32 {
    let q = |v: f32| (v * SCALE).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16 as u16 as u32;
    q(l) | q(r) << 16
}

#[inline]
fn unpack(v: u32) -> (f32, f32) {
    ((v as u16 as i16) as f32 / SCALE, ((v >> 16) as u16 as i16) as f32 / SCALE)
}

impl PcmTrack {
    /// Room for `frames` stereo frames. The memory is zeroed by the system as
    /// it's first written, not up front: a clip being opened uses only as much
    /// as has been decoded.
    fn with_frames(frames: usize) -> Self {
        let zeroed = vec![0u32; frames].into_boxed_slice();
        // SAFETY: AtomicU32 has the same size, alignment and bit validity as u32.
        let frames_box = unsafe { Box::from_raw(Box::into_raw(zeroed) as *mut [AtomicU32]) };
        let filled = (0..frames.div_ceil(BLOCK).div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        Self { frames: frames_box, filled, end: AtomicUsize::new(usize::MAX), heard: AtomicBool::new(false), finished: AtomicBool::new(false) }
    }

    /// Decoded all through, and every sample in it was exactly zero (or it
    /// had none): nothing was ever recorded on it, as on the track of an app
    /// that wasn't running. Not a loudness test: the faintest real sound,
    /// even a microphone's own noise, isn't silent. False until it's known.
    pub fn is_silent(&self) -> bool {
        self.finished.load(Ordering::Acquire) && !self.heard.load(Ordering::Acquire)
    }

    /// Frames it has room for: the clip's length, and a little more.
    pub fn room(&self) -> usize {
        self.frames.len()
    }

    /// Where its sound ends (frames), once decoding has got there.
    pub fn end(&self) -> Option<usize> {
        Some(self.end.load(Ordering::Acquire)).filter(|&e| e != usize::MAX)
    }

    /// Block `b` (frames `b * BLOCK..`) is decoded.
    #[inline]
    pub fn has_block(&self, b: usize) -> bool {
        self.filled.get(b / 64).is_some_and(|w| w.load(Ordering::Acquire) & (1 << (b % 64)) != 0)
    }

    /// Blocks it has to have decoded: up to its end, once that's known.
    fn blocks(&self) -> usize {
        self.end().unwrap_or(self.frames.len()).min(self.frames.len()).div_ceil(BLOCK)
    }

    /// Stereo frame `i`, if it's decoded.
    #[inline]
    pub fn frame(&self, i: usize) -> Option<(f32, f32)> {
        if !self.has_block(i / BLOCK) || i >= self.end.load(Ordering::Relaxed) {
            return None;
        }
        Some(unpack(self.frames.get(i)?.load(Ordering::Relaxed)))
    }

    /// Frames `from..to` (clamped to its end and room) as interleaved
    /// samples, as they're stored: silence where they aren't decoded.
    pub fn copy(&self, from: usize, to: usize) -> Vec<f32> {
        let to = to.min(self.end.load(Ordering::Relaxed)).min(self.frames.len());
        let from = from.min(to);
        self.frames[from..to].iter().flat_map(|f| {
            let (l, r) = unpack(f.load(Ordering::Relaxed));
            [l, r]
        }).collect()
    }

    /// All of it, as plain samples (once it's decoded to its end).
    pub fn to_vec(&self) -> Vec<f32> {
        self.copy(0, usize::MAX)
    }

    /// Store interleaved stereo `samples` as frames from frame `at`; what's
    /// past the end is dropped. Returns the frames stored.
    fn store(&self, at: usize, samples: &[f32]) -> usize {
        let room = self.frames.len().saturating_sub(at);
        let n = (samples.len() / 2).min(room);
        if !self.heard.load(Ordering::Relaxed) && samples[..n * 2].iter().any(|&v| v != 0.0) {
            self.heard.store(true, Ordering::Release);
        }
        for (k, f) in samples.chunks_exact(2).take(n).enumerate() {
            self.frames[at + k].store(pack(f[0], f[1]), Ordering::Relaxed);
        }
        n
    }

    /// Block `b`'s frames are all stored: they're readable from now on.
    fn set_block(&self, b: usize) {
        if let Some(w) = self.filled.get(b / 64) {
            w.fetch_or(1 << (b % 64), Ordering::Release);
        }
    }

    /// Its sound ends at frame `at` (or before, if that's known already).
    fn ends_at(&self, at: usize) {
        self.end.fetch_min(at, Ordering::AcqRel);
    }
}

/// Every track of a clip, filling in.
pub struct Pcm {
    tracks: Vec<PcmTrack>,
    done: AtomicBool,
    /// Where it's being played (frames): decoded first (see [`Self::playing_at`]).
    at: AtomicUsize,
    /// It's playing there (not paused, nor dragged about).
    playing: AtomicBool,
}

impl Pcm {
    /// Already decoded tracks (tests, or sound from elsewhere).
    pub fn from_tracks(tracks: Vec<Vec<f32>>) -> Arc<Self> {
        let tracks = tracks
            .into_iter()
            .map(|t| {
                let track = PcmTrack::with_frames(t.len() / 2);
                let n = track.store(0, &t);
                (0..n.div_ceil(BLOCK)).for_each(|b| track.set_block(b));
                track.ends_at(n);
                track.finished.store(true, Ordering::Release);
                track
            })
            .collect();
        Arc::new(Self { tracks, done: AtomicBool::new(true), at: AtomicUsize::new(0), playing: AtomicBool::new(false) })
    }

    pub fn tracks(&self) -> &[PcmTrack] {
        &self.tracks
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Decoding is over: every track is decoded all through, or it stopped
    /// (a fault, or [`release`]).
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// It's at stereo frame `at` (scrubbed, or paused there), `playing` on
    /// from there or not: decoding goes there first, at once if it's
    /// playing, else once the playhead's settled there. Cheap: say it on
    /// every redraw.
    pub fn playing_at(&self, at: usize, playing: bool) {
        self.at.store(at, Ordering::Relaxed);
        self.playing.store(playing, Ordering::Relaxed);
    }

    /// The first block to decode next: at or after where it's played, else
    /// from the start; none once every track has all of its own.
    fn next_gap(&self) -> Option<usize> {
        let blocks = self.tracks.iter().map(PcmTrack::blocks).max().unwrap_or(0);
        let at = (self.at.load(Ordering::Relaxed) / BLOCK).min(blocks);
        (at..blocks).chain(0..at).find(|&b| self.missing(b))
    }

    /// Block `b` isn't decoded on a track that has one there.
    fn missing(&self, b: usize) -> bool {
        self.tracks.iter().any(|t| b < t.blocks() && !t.has_block(b))
    }
}

/// Start decoding these audio streams (`indices`, as `0:a:<index>`) of a clip
/// `duration` seconds long. Returns at once; `finished` is called (on a
/// decoding thread) once every track is decoded all through, or decoding
/// failed: not if it was stopped first (see the module's doc).
///
/// One ffmpeg per track, side by side: Windows reads the file once for all of
/// them (they go through it together), and each decodes on its own core —
/// faster to the end than one ffmpeg decoding them all (1.9 s vs 2.6 s for a
/// 2-minute clip on a hard drive), and the start is there as soon.
pub fn decode_streaming(source: &Path, indices: &[usize], duration: f64, finished: impl FnOnce(Result<()>) + Send + 'static) -> Arc<Pcm> {
    // Room for the whole clip and a little more (the duration is the
    // container's, rounded); anything past it is dropped.
    let frames = ((duration.max(0.0) + 2.0) * PREVIEW_RATE as f64) as usize;
    let pcm = Arc::new(Pcm {
        tracks: indices.iter().map(|_| PcmTrack::with_frames(frames)).collect(),
        done: AtomicBool::new(indices.is_empty()),
        at: AtomicUsize::new(0),
        playing: AtomicBool::new(false),
    });
    if indices.is_empty() {
        finished(Ok(()));
        return pcm;
    }
    let (source, indices, weak) = (source.to_path_buf(), indices.to_vec(), Arc::downgrade(&pcm));
    DECODING.fetch_add(1, Ordering::Relaxed);
    let cancel = Arc::new(AtomicBool::new(false));
    RUNNING.lock().unwrap().push((source.clone(), cancel.clone()));
    std::thread::Builder::new()
        .name("decode audio".into())
        .spawn(move || {
            // Where each track's sound starts in the file's time, which a run
            // starting part way needs (see `Run::start`): asked of ffprobe
            // now, beside the first run, not once a jump wants it. Then a
            // jump waited for it: 0.7 s, 1.2 s on a hard drive busy with the
            // clip (measured).
            let starts = Arc::new(std::sync::OnceLock::new());
            let read_starts = {
                let (source, indices) = (source.clone(), indices.clone());
                move || {
                    let t0 = Instant::now();
                    let starts = sound_starts(&source, &indices);
                    if debug() {
                        eprintln!("sound: where each track starts, by ffprobe, in {} ms", t0.elapsed().as_millis());
                    }
                    starts
                }
            };
            {
                let (starts, read_starts) = (starts.clone(), read_starts.clone());
                let _ = std::thread::Builder::new().name("sound starts".into()).spawn(move || {
                    starts.get_or_init(read_starts);
                });
            }
            let result = fill(&indices, &weak, &cancel, &|start| {
                // (Waits for the read above if it's still going.)
                let starts = if start * BLOCK > PREROLL { starts.get_or_init(read_starts.clone()).as_slice() } else { &[] };
                Run::start(&source, &indices, start, starts, &weak, &cancel)
            });
            RUNNING.lock().unwrap().retain(|(_, c)| !Arc::ptr_eq(c, &cancel));
            DECODING.fetch_sub(1, Ordering::Relaxed);
            if let Some(pcm) = weak.upgrade() {
                pcm.done.store(true, Ordering::Release);
            }
            if let Some(result) = result {
                finished(result);
            }
        })
        .expect("spawn audio decoder");
    pcm
}

/// Decode `pcm` a run at a time, each from the block most wanted, with
/// `start` (the block a run starts at). `Some` once it's all decoded, or
/// decoding failed; `None` if it was stopped (`cancel`, or the sound let go
/// of).
fn fill<R: Running>(indices: &[usize], pcm: &Weak<Pcm>, cancel: &AtomicBool, start: &dyn Fn(usize) -> Result<R>) -> Option<Result<()>> {
    // Runs in a row that decoded nothing: a file decoding can't go on in.
    let mut fruitless = 0;
    loop {
        let from = {
            let pcm = pcm.upgrade()?;
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            match pcm.next_gap() {
                Some(b) => b,
                None => {
                    for t in &pcm.tracks {
                        t.finished.store(true, Ordering::Release);
                    }
                    return Some(Ok(()));
                }
            }
        };
        let began = Instant::now();
        let run = match start(from) {
            Ok(r) => r,
            Err(e) => return Some(Err(e)),
        };
        if debug() {
            eprintln!("sound: run from {:.2} s started in {} ms", secs(from * BLOCK), began.elapsed().as_millis());
        }
        // Its first block, in every track (debug log).
        let mut first = !debug();
        // Watch it: until it's done, or the playhead goes somewhere it won't
        // get to soon, and stays.
        let mut away: Option<(Instant, usize)> = None;
        let outcome = loop {
            if let Some(outcome) = run.wait(Duration::from_millis(15)) {
                break Some(outcome);
            }
            let Some(p) = pcm.upgrade().filter(|_| !cancel.load(Ordering::Relaxed)) else {
                run.stop();
                return None;
            };
            if !first && !p.missing(from) {
                first = true;
                eprintln!("sound: {:.2} s there {} ms after its run began", secs(from * BLOCK), began.elapsed().as_millis());
            }
            let at = p.at.load(Ordering::Relaxed);
            let coming = at >= from * BLOCK && at <= run.at().saturating_add(NEAR);
            if coming || !p.missing(at / BLOCK) {
                away = None;
                continue;
            }
            let since = match away {
                Some((since, there)) if at.abs_diff(there) <= NEAR => since,
                _ => away.insert((Instant::now(), at)).0,
            };
            if p.playing.load(Ordering::Relaxed) || since.elapsed() >= SETTLE {
                // Not waited for: a killed ffmpeg ends only once the reads it
                // has in flight come back, and on a hard drive busy with the
                // clip the run for the playhead waited 2.2 s for that
                // (measured). What it still stores is right anyway.
                run.stop();
                if debug() {
                    eprintln!("sound: playhead at {:.2} s ({}): run stopped", secs(at), if p.playing.load(Ordering::Relaxed) { "playing" } else { "settled" });
                }
                // Stopped for the playhead: not a fault.
                break None;
            }
        };
        match outcome {
            Some(o) if o.stored == 0 && !o.ended => {
                fruitless += 1;
                if fruitless >= 3 {
                    return Some(Err(anyhow::anyhow!("couldn't decode the sound of tracks {indices:?}")));
                }
            }
            _ => fruitless = 0,
        }
    }
}

/// Where each of these audio streams (`indices`, as `0:a:<index>`) starts
/// in `source`'s time (frames after the file's start, which `-ss` counts
/// from): a stream decoded from the start begins with its first sample,
/// which may come after the picture's first (18 ms in some of our clips).
/// Zero for any ffprobe doesn't say.
fn sound_starts(source: &Path, indices: &[usize]) -> Vec<usize> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
        format: Option<Format>,
    }
    #[derive(serde::Deserialize)]
    struct Stream {
        start_time: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Format {
        start_time: Option<String>,
    }
    let out = crate::ffprobe()
        .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=start_time:format=start_time", "-of", "json"])
        .arg(source)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let probe: Option<Probe> = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok());
    let secs = |s: &Option<String>| s.as_deref().and_then(|s| s.parse::<f64>().ok());
    let file = probe.as_ref().and_then(|p| p.format.as_ref()).and_then(|f| secs(&f.start_time)).unwrap_or(0.0);
    indices
        .iter()
        .map(|&i| {
            let start = probe.as_ref().and_then(|p| p.streams.get(i)).and_then(|s| secs(&s.start_time)).unwrap_or(file);
            ((start - file) * PREVIEW_RATE as f64).round().max(0.0) as usize
        })
        .collect()
}

/// What a run did, in all its tracks.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Outcome {
    /// Frames it stored.
    stored: usize,
    /// It got to a track's end.
    ended: bool,
}

/// A run of decoding under way.
trait Running {
    /// Done within `wait`: what it did.
    fn wait(&self, wait: Duration) -> Option<Outcome>;
    /// The frame the slowest of its tracks has got to.
    fn at(&self) -> usize;
    /// Stop it (it says so in [`Self::wait`]).
    fn stop(&self);
}

/// A run of decoding: one ffmpeg per track from a block on, each read on a
/// thread of its own.
struct Run {
    children: Vec<Arc<std::sync::Mutex<Child>>>,
    stop: Arc<AtomicBool>,
    /// Where each track's decoding has got to (frames).
    at: Vec<Arc<AtomicUsize>>,
    /// What the readers did, as they end.
    done: std::sync::mpsc::Receiver<Outcome>,
    outcome: std::sync::Mutex<(usize, Outcome)>,
}

impl Run {
    /// Decode `source`'s tracks (`indices`) into `pcm` from block `start`.
    /// `starts`: where each track's sound starts in the file's time (frames,
    /// see [`sound_starts`]), for a run that starts part way.
    fn start(source: &Path, indices: &[usize], start: usize, starts: &[usize], pcm: &Weak<Pcm>, cancel: &Arc<AtomicBool>) -> Result<Self> {
        let at_frame = start * BLOCK;
        // From a little before (thrown away), unless from the very start.
        let from = at_frame.saturating_sub(PREROLL);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, done) = std::sync::mpsc::channel();
        let mut run = Self { children: Vec::new(), stop, at: Vec::new(), done, outcome: std::sync::Mutex::new((0, Outcome { stored: 0, ended: false })) };
        // (Any started already are stopped as `run` drops, if one fails.)
        for (k, &i) in indices.iter().enumerate() {
            let mut cmd = crate::ffmpeg();
            cmd.args(["-hide_banner", "-loglevel", "error", "-vn"]);
            if from > 0 {
                // A track is stored from its own first sound (frame 0 is its
                // first sample, as decoding from the start gives it), and
                // `-ss` goes by the file's time: where its sound starts is
                // added (a clip's sound can start 18 ms after its picture).
                let at = from + starts.get(k).copied().unwrap_or(0);
                cmd.args(["-ss", &format!("{:.6}", at as f64 / PREVIEW_RATE as f64)]);
            }
            let mut child = cmd
                .arg("-i")
                .arg(source)
                .args(["-map", &format!("0:a:{i}"), "-ac", "2", "-ar", &PREVIEW_RATE.to_string()])
                .args(["-f", "f32le", "-"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .context("failed to run ffmpeg")?;
            let stdout = child.stdout.take().context("no ffmpeg output")?;
            let child = Arc::new(std::sync::Mutex::new(child));
            run.children.push(child.clone());
            let reached = Arc::new(AtomicUsize::new(at_frame));
            run.at.push(reached.clone());
            let (pcm, stop, cancel, tx) = (pcm.clone(), run.stop.clone(), cancel.clone(), tx.clone());
            std::thread::Builder::new()
                .name("decode audio track".into())
                .spawn(move || {
                    let stopped = || stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed);
                    // Its end is where its output ended only if ffmpeg got
                    // there without a fault.
                    let clean = || child.lock().unwrap().wait().is_ok_and(|s| s.success());
                    let outcome = read_into(stdout, &pcm, k, from, at_frame, &stopped, &clean, &reached).unwrap_or(Outcome { stored: 0, ended: false });
                    let _ = tx.send(outcome);
                })
                .context("no thread to decode the sound on")?;
        }
        Ok(run)
    }
}

impl Running for Run {
    fn wait(&self, wait: Duration) -> Option<Outcome> {
        let deadline = Instant::now() + wait;
        let mut sum = self.outcome.lock().unwrap();
        while sum.0 < self.at.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.done.recv_timeout(left) {
                Ok(o) => {
                    sum.0 += 1;
                    sum.1 = Outcome { stored: sum.1.stored + o.stored, ended: sum.1.ended || o.ended };
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return None,
                // A reader that never said: as if it stored nothing.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => sum.0 = self.at.len(),
            }
        }
        Some(sum.1)
    }

    fn at(&self) -> usize {
        self.at.iter().map(|a| a.load(Ordering::Relaxed)).min().unwrap_or(0)
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // Its readers wait on ffmpeg's output: stopped, it ends, and so do they.
        for c in &self.children {
            let _ = c.lock().unwrap().kill();
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // Each one's output was read to its end, or it's stopped now; waited
        // for on a thread of its own (see `fill`: a killed one can take
        // seconds to go). A stopped reader never holds a child's lock.
        for c in &self.children {
            let _ = c.lock().unwrap().kill();
        }
        let children = std::mem::take(&mut self.children);
        let _ = std::thread::Builder::new().name("ffmpeg ending".into()).spawn(move || {
            for c in children {
                let _ = c.lock().unwrap().wait();
            }
        });
    }
}

/// Read a track's sound (interleaved stereo `f32`, as ffmpeg gives it, from
/// frame `from`) into track `k` of `pcm`, storing it from frame `start` on
/// (a block's start: what comes before it is thrown away), a block at a time.
/// Stops where it meets a block decoded already, at the end of the sound, or
/// once `stopped`. `clean`: the output ended because the sound did (not a
/// fault), asked once it has. `reached`: where it's got to.
#[allow(clippy::too_many_arguments)]
fn read_into(mut out: impl Read, pcm: &Weak<Pcm>, k: usize, from: usize, start: usize, stopped: &dyn Fn() -> bool, clean: &dyn Fn() -> bool, reached: &AtomicUsize) -> Result<Outcome> {
    // ~170 ms of sound at a time.
    let mut buf = vec![0u8; 64 * 1024];
    let mut samples: Vec<f32> = Vec::with_capacity(buf.len() / 4);
    let mut have = 0usize;
    // The frame the next one out of ffmpeg is.
    let mut pos = from;
    let mut stored = 0;
    loop {
        if stopped() {
            return Ok(Outcome { stored, ended: false });
        }
        let read = out.read(&mut buf[have..])?;
        if read == 0 {
            break;
        }
        have += read;
        let whole = have / 8 * 8;
        let Some(pcm) = pcm.upgrade() else { return Ok(Outcome { stored, ended: false }) };
        let track = &pcm.tracks[k];
        samples.clear();
        samples.extend(buf[..whole].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
        let mut frames = &samples[..];
        // The pre-roll goes.
        if pos < start {
            let skip = (start - pos).min(frames.len() / 2);
            frames = &frames[skip * 2..];
            pos += skip;
        }
        while !frames.is_empty() {
            let b = pos / BLOCK;
            if pos.is_multiple_of(BLOCK) && track.has_block(b) {
                // Met what's decoded already: the rest is there.
                return Ok(Outcome { stored, ended: false });
            }
            if pos >= track.room() {
                break;
            }
            let n = (BLOCK - pos % BLOCK).min(frames.len() / 2);
            let put = track.store(pos, &frames[..n * 2]);
            pos += put;
            stored += put;
            frames = &frames[n * 2..];
            if pos.is_multiple_of(BLOCK) {
                track.set_block(b);
            }
            if put < n {
                break;
            }
        }
        reached.store(pos, Ordering::Relaxed);
        buf.copy_within(whole..have, 0);
        have -= whole;
    }
    // Its end: the last block, partly decoded, is all there is of it.
    let Some(pcm) = pcm.upgrade() else { return Ok(Outcome { stored, ended: false }) };
    if stopped() || !clean() {
        return Ok(Outcome { stored, ended: false });
    }
    let track = &pcm.tracks[k];
    track.ends_at(pos);
    if !pos.is_multiple_of(BLOCK) && pos > start {
        track.set_block(pos / BLOCK);
    }
    reached.store(usize::MAX, Ordering::Relaxed);
    Ok(Outcome { stored, ended: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stored sound comes back within half a step, sound over full scale
    /// included, and frames come back in order.
    #[test]
    fn samples_round_trip() {
        let samples: Vec<f32> = (0..2000).map(|i| ((i as f32) * 0.37).sin() * 1.9).chain([1.0, -1.0, 0.0, 1.5]).collect();
        let pcm = Pcm::from_tracks(vec![samples.clone()]);
        let t = &pcm.tracks()[0];
        assert_eq!(t.end(), Some(samples.len() / 2));
        let back = t.to_vec();
        assert_eq!(back.len(), samples.len());
        let worst = samples.iter().zip(&back).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst <= 0.5 / SCALE + 1e-7, "{worst}");
        assert_eq!(t.frame(1000), Some((back[2000], back[2001])));
        assert_eq!(t.frame(1002), None, "past what's decoded");
        assert_eq!(t.copy(1, 3), back[2..6]);
    }

    /// Silent is exact zeros all through: sound far under a 16-bit step (it
    /// rounds to zero as stored) still isn't.
    #[test]
    fn silent_is_exact_zeros() {
        let zeros = vec![0.0f32; 4000];
        let mut hiss = zeros.clone();
        hiss[3001] = 1e-7;
        let pcm = Pcm::from_tracks(vec![zeros, hiss, Vec::new()]);
        let [zeros, hiss, empty] = pcm.tracks() else { unreachable!() };
        assert!(zeros.is_silent());
        assert!(!hiss.is_silent(), "a faint sound");
        assert_eq!(hiss.to_vec()[3001], 0.0, "rounded away as stored");
        assert!(empty.is_silent(), "no sound at all");
        // Not known till it's all decoded.
        let filling = PcmTrack::with_frames(10);
        filling.store(0, &[0.0; 8]);
        assert!(!filling.is_silent());
    }

    /// `n` frames of a ramp that says where it is: frame `i` is `(i, -i)`
    /// scaled into range, as interleaved `f32` bytes, the way ffmpeg gives
    /// sound. Frame `i`'s left is [`ramp_at`]`(i)`.
    fn ramp(from: usize, n: usize) -> Vec<u8> {
        (from..from + n).flat_map(|i| [ramp_at(i), -ramp_at(i)]).flat_map(f32::to_le_bytes).collect()
    }

    fn ramp_at(i: usize) -> f32 {
        // Steps a 16-bit sample tells apart, repeating every 8192 frames.
        ((i % 8192) as f32 - 4096.0) / 4096.0
    }

    fn empty_pcm(frames: usize) -> Arc<Pcm> {
        Arc::new(Pcm { tracks: vec![PcmTrack::with_frames(frames)], done: AtomicBool::new(false), at: AtomicUsize::new(0), playing: AtomicBool::new(false) })
    }

    /// A run from a block part way stores from that block on (the pre-roll
    /// before it thrown away), a block at a time, and its end too.
    #[test]
    fn a_run_from_part_way_stores_from_its_block() {
        let pcm = empty_pcm(20 * BLOCK);
        let start = 5 * BLOCK;
        let from = start - PREROLL;
        let reached = AtomicUsize::new(0);
        // ffmpeg's sound from `from` to the end, 3.5 blocks past `start`.
        let end = start + 3 * BLOCK + BLOCK / 2;
        let out = std::io::Cursor::new(ramp(from, end - from));
        let o = read_into(out, &Arc::downgrade(&pcm), 0, from, start, &|| false, &|| true, &reached).unwrap();
        assert_eq!(o, Outcome { stored: end - start, ended: true });
        let t = &pcm.tracks()[0];
        assert!(!t.has_block(4), "the pre-roll isn't kept");
        assert!((5..9).all(|b| t.has_block(b)), "its blocks, the last partly");
        assert_eq!(t.end(), Some(end));
        assert_eq!(t.frame(start - 1), None);
        let (l, r) = t.frame(start + 77).unwrap();
        assert!((l - ramp_at(start + 77)).abs() < 1e-3 && (r + ramp_at(start + 77)).abs() < 1e-3, "{l} {r}");
        assert_eq!(t.frame(end), None, "past its end");
    }

    /// A run that comes to a block decoded already stops there: the rest is
    /// there.
    #[test]
    fn a_run_stops_where_it_meets_what_is_decoded() {
        let pcm = empty_pcm(20 * BLOCK);
        let t = &pcm.tracks()[0];
        t.set_block(3);
        let reached = AtomicUsize::new(0);
        let out = std::io::Cursor::new(ramp(0, 10 * BLOCK));
        let o = read_into(out, &Arc::downgrade(&pcm), 0, 0, 0, &|| false, &|| true, &reached).unwrap();
        assert_eq!(o, Outcome { stored: 3 * BLOCK, ended: false });
        assert!((0..4).all(|b| t.has_block(b)));
        assert!(!t.has_block(4));
        assert_eq!(t.end(), None, "its end isn't known");
    }

    /// Decoding goes where it's played, on to the end, then from the start;
    /// played somewhere a run won't get to soon, a new run starts there once
    /// the playhead's settled; it stops once nothing has the sound.
    #[test]
    fn decoding_follows_the_playhead() {
        /// A run that fills its blocks as it's told, recorded.
        struct Fake {
            pcm: Weak<Pcm>,
            at: AtomicUsize,
            stopped: AtomicBool,
        }
        impl Running for Arc<Fake> {
            fn wait(&self, wait: Duration) -> Option<Outcome> {
                std::thread::sleep(wait.min(Duration::from_millis(2)));
                let pcm = self.pcm.upgrade()?;
                let t = &pcm.tracks()[0];
                if self.stopped.load(Ordering::Relaxed) {
                    return Some(Outcome { stored: 1, ended: false });
                }
                // Twenty blocks a look.
                for _ in 0..20 {
                    let pos = self.at.load(Ordering::Relaxed);
                    let b = pos / BLOCK;
                    if b >= t.blocks() {
                        t.ends_at(pos);
                        return Some(Outcome { stored: 1, ended: true });
                    }
                    if t.has_block(b) {
                        return Some(Outcome { stored: 1, ended: false });
                    }
                    t.set_block(b);
                    self.at.store(pos + BLOCK, Ordering::Relaxed);
                }
                None
            }
            fn at(&self) -> usize {
                self.at.load(Ordering::Relaxed)
            }
            fn stop(&self) {
                self.stopped.store(true, Ordering::Relaxed);
            }
        }
        let pcm = empty_pcm(4000 * BLOCK);
        let weak = Arc::downgrade(&pcm);
        let starts = std::sync::Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let begin = |b: usize| -> Result<Arc<Fake>> {
            starts.lock().unwrap().push(b);
            Ok(Arc::new(Fake { pcm: weak.clone(), at: AtomicUsize::new(b * BLOCK), stopped: AtomicBool::new(false) }))
        };
        std::thread::scope(|s| {
            let filling = s.spawn(|| fill(&[0], &weak, &cancel, &begin));
            // Played from the start a while, then a click far ahead, paused.
            std::thread::sleep(Duration::from_millis(30));
            pcm.playing_at(3000 * BLOCK, false);
            let t = Instant::now();
            while !pcm.tracks()[0].has_block(3000) {
                assert!(t.elapsed() < Duration::from_secs(5), "never decoded where it's played");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(t.elapsed() >= SETTLE, "it waited for the playhead to settle");
            let result = filling.join().unwrap();
            assert!(matches!(result, Some(Ok(()))), "all decoded");
        });
        let starts = starts.into_inner().unwrap();
        assert_eq!(starts[..2], [0, 3000], "from the start, then where it's played");
        assert!(starts[2] > 0 && starts[2] < 3000, "then what was left before it: {starts:?}");
        assert!((0..4000).all(|b| pcm.tracks()[0].has_block(b)), "every block");
        assert!(pcm.tracks()[0].finished.load(Ordering::Acquire));

        // Nothing has the sound: decoding stops.
        let pcm = empty_pcm(4000 * BLOCK);
        let weak = Arc::downgrade(&pcm);
        let begin = |b: usize| -> Result<Arc<Fake>> { Ok(Arc::new(Fake { pcm: weak.clone(), at: AtomicUsize::new(b * BLOCK), stopped: AtomicBool::new(false) })) };
        std::thread::scope(|s| {
            let filling = s.spawn(|| fill(&[0], &weak, &cancel, &begin));
            std::thread::sleep(Duration::from_millis(20));
            drop(pcm);
            assert!(filling.join().unwrap().is_none(), "stopped, not finished");
        });
    }

    /// The sound decoded from part way is the sound decoded from the start,
    /// sample for sample: a run starting at a click joins up with the rest
    /// without a seam. Also where the sound starts after the picture (18 ms
    /// in some of our clips; here 79 ms: offset 0.1 s, less the AAC
    /// encoder's own delay), whose start `-ss` counts from.
    #[test]
    fn decoding_from_part_way_matches_from_the_start() {
        let dir = std::env::temp_dir().join(format!("hc-pcm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (k, offset) in ["0", "0.1"].into_iter().enumerate() {
            let file = dir.join(format!("noise{k}.mp4"));
            // Ten seconds of noise in AAC, beside a picture, as in a clip.
            let made = crate::ffmpeg()
                .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=10"])
                .args(["-itsoffset", offset, "-f", "lavfi", "-i", "anoisesrc=d=10:c=pink:r=48000:a=0.3"])
                .args(["-ac", "2", "-c:v", "libx264", "-c:a", "aac", "-shortest"])
                .arg(&file)
                .stdin(Stdio::null())
                .status()
                .unwrap();
            assert!(made.success());
            let whole = {
                let (tx, rx) = std::sync::mpsc::channel();
                let pcm = decode_streaming(&file, &[0], 10.0, move |r| {
                    let _ = tx.send(r.map_err(|e| e.to_string()));
                });
                rx.recv_timeout(Duration::from_secs(30)).expect("decoded in time").unwrap();
                pcm
            };
            // Played from 6.4 s first: decoded from there to the end, then from
            // the start up to there.
            let part = empty_pcm(12 * 48_000);
            part.playing_at(307_200, true);
            let (weak, cancel) = (Arc::downgrade(&part), Arc::new(AtomicBool::new(false)));
            let starts = std::sync::Mutex::new(Vec::new());
            let offsets = sound_starts(&file, &[0]);
            assert_eq!(offsets, [if k == 0 { 0 } else { 3776 }], "where the sound starts");
            let start = |b: usize| {
                starts.lock().unwrap().push(b);
                Run::start(&file, &[0], b, &offsets, &weak, &cancel)
            };
            assert!(matches!(fill(&[0], &weak, &cancel, &start), Some(Ok(()))));
            assert_eq!(*starts.lock().unwrap(), [300, 0]);
            let (a, b) = (&whole.tracks()[0], &part.tracks()[0]);
            assert_eq!(a.end(), b.end(), "sound starting at {offset} s ({offsets:?})");
            let end = a.end().unwrap();
            assert!(end > 9 * 48_000, "{end}");
            let (a, b) = (a.to_vec(), b.to_vec());
            let worst = a.iter().zip(&b).enumerate().map(|(i, (x, y))| ((x - y).abs(), i / 2)).fold((0.0f32, 0), |m, d| if d.0 > m.0 { d } else { m });
            assert!(worst.0 < 1e-3, "sound starting at {offset} s: frame {} differs by {}", worst.1, worst.0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
