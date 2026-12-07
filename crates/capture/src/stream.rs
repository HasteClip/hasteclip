//! Going live: what's captured, sent as it happens to each place it's
//! streamed to (Twitch, YouTube, Kick, a server of your own), all at once.
//!
//! The picture comes from an encoder of its own (the backend's: at the
//! stream's size, frame rate and bitrate, constant bitrate and a keyframe
//! every two seconds, as the services ask), so clips and recordings keep
//! theirs; the sound is the clip's mix track as it's encoded for the file
//! (AAC). Each destination has a thread and a connection of its own
//! ([`rtmp`](crate::rtmp)), which publishes the pictures and sound as they
//! are, over RTMP or RTMPS. A destination that drops (its connection lost,
//! its server gone away) is connected again, from the next keyframe, while
//! the others go on; one whose connection can't keep up has frames left out
//! up to the next keyframe, never the others', and it's said (in the log,
//! and by how it's doing).
//!
//! The stream key is part of a destination's address: it's taken out of
//! whatever is said about a destination ([`Destination::secret`]), and the
//! address is never logged.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::rtmp::{self, Amf, Kind};

/// The sound's AudioSpecificConfig: AAC-LC, 48 kHz, stereo (as the files
/// have it: `mp4mux`).
const AAC_CONFIG: [u8; 2] = [0x11, 0x90];
/// The sound's rate (`mixer::RATE`).
const AUDIO_RATE: f64 = 48_000.0;

/// Where a stream goes, and how each place gets it.
#[derive(Debug, Clone)]
pub struct StreamSettings {
    pub destinations: Vec<Destination>,
    /// How each destination is doing, kept up to date for the app.
    pub status: Arc<Status>,
}

/// What a destination is sent: a picture of its own size, frame rate and
/// bitrate (Twitch takes less than YouTube).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Quality {
    /// The picture's short side brought down to this (never up): 1080 is
    /// 1080p. None keeps the size the capture records at.
    pub short_side: Option<u32>,
    /// Frames a second, at most: the capture's own rate, or a whole fraction
    /// of it ([`stream_rate`]).
    pub fps: u32,
    pub kbps: u32,
}

/// Where a stream goes.
#[derive(Clone, PartialEq, Eq)]
pub struct Destination {
    /// What it's called when it's said how it's doing: "Twitch".
    pub name: String,
    /// The RTMP or RTMPS address, the stream key on it.
    pub url: String,
    /// The secret part of `url` (its stream key): never said or logged.
    pub secret: String,
    pub quality: Quality,
}

/// Its address, the key on it, never printed.
impl std::fmt::Debug for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Destination").field("name", &self.name).finish_non_exhaustive()
    }
}

impl Destination {
    /// `text` (something ffmpeg said) with the stream key and the address
    /// it's in taken out.
    pub fn hide(&self, text: &str) -> String {
        let mut out = text.replace(&self.url, &self.name);
        if self.secret.len() >= 4 {
            out = out.replace(&self.secret, "••••");
        }
        out
    }
}

/// A server and a stream key as one address: `rtmp://host/app` and `key`
/// make `rtmp://host/app/key`. A server that already ends in its key (or
/// no key) is kept as it is.
pub fn join(server: &str, key: &str) -> String {
    let server = server.trim();
    let key = key.trim().trim_start_matches('/');
    if key.is_empty() || server.ends_with(key) {
        return server.to_owned();
    }
    format!("{}/{key}", server.trim_end_matches('/'))
}

/// The frame rate a stream is sent at, for a capture at `fps` and a stream
/// of at most `most`: the capture's own rate when it's no more, else the
/// largest whole fraction of it that is (each stream frame one of the
/// capture's: 144 sends 48, 120 sends 60). Never more than 60 (what the
/// services take).
pub fn stream_rate(fps: u32, most: u32) -> u32 {
    let most = most.clamp(1, 60);
    let fps = fps.max(1);
    (1..=fps).find(|n| fps.is_multiple_of(*n) && fps / n <= most).map_or(1, |n| fps / n)
}

/// The frame rates a stream can be sent at from a capture at `fps`, fastest
/// first: its whole fractions from 60 down to 20 (each stream frame one of
/// its frames, so motion stays even), at most four. A capture slower than
/// 20 has only its own.
pub fn stream_rates(fps: u32) -> Vec<u32> {
    let fps = fps.max(1);
    let rates: Vec<u32> = (1..=fps).filter(|n| fps.is_multiple_of(*n)).map(|n| fps / n).filter(|r| (20..=60).contains(r)).take(4).collect();
    if rates.is_empty() { vec![stream_rate(fps, 60)] } else { rates }
}

/// One picture a stream sends, made by an encoder of its own: as many as
/// there are different ones among the destinations (two of the same share).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rendition {
    pub short_side: Option<u32>,
    /// Frames a second, as sent (see [`stream_rate`]).
    pub fps: u32,
    pub kbps: u32,
}

/// The pictures a stream needs from a capture at `fps`, and which of them
/// each destination is sent (by its place in the list).
pub(crate) fn renditions(s: &StreamSettings, fps: u32) -> (Vec<Rendition>, Vec<usize>) {
    let mut list: Vec<Rendition> = Vec::new();
    let mut of = Vec::with_capacity(s.destinations.len());
    for d in &s.destinations {
        let r = Rendition { short_side: d.quality.short_side, fps: stream_rate(fps, d.quality.fps), kbps: d.quality.kbps.max(100) };
        let i = match list.iter().position(|x| *x == r) {
            Some(i) => i,
            None => {
                list.push(r);
                list.len() - 1
            }
        };
        of.push(i);
    }
    (list, of)
}

/// How a destination is doing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Link {
    /// Connecting: the first time (`attempt` 0), or again.
    Connecting { attempt: u32 },
    /// Sending, since then.
    Live { since: Instant },
    /// Lost, or couldn't connect: trying again then.
    Waiting { attempt: u32, at: Instant },
    /// Stopped.
    Ended,
}

/// One destination's state, for the app.
#[derive(Debug, Clone)]
pub struct DestinationStatus {
    pub name: String,
    pub link: Link,
    /// What went wrong last, in a few words (the key taken out).
    pub problem: Option<String>,
    /// Frames left out because its connection couldn't keep up.
    pub dropped: u64,
    /// When the last of them was.
    pub dropped_at: Option<Instant>,
}

/// How each destination of a stream is doing, shared between the stream
/// and the app (as `mixer::LiveAudio` is).
#[derive(Debug, Default)]
pub struct Status(Mutex<Vec<DestinationStatus>>);

impl Status {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Each destination, in the order they were given.
    pub fn get(&self) -> Vec<DestinationStatus> {
        self.0.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// The stream starts: these destinations, connecting.
    fn begin(&self, names: impl Iterator<Item = String>) {
        if let Ok(mut s) = self.0.lock() {
            *s = names.map(|name| DestinationStatus { name, link: Link::Connecting { attempt: 0 }, problem: None, dropped: 0, dropped_at: None }).collect();
        }
    }

    fn set(&self, i: usize, f: impl FnOnce(&mut DestinationStatus)) {
        if let Ok(mut s) = self.0.lock()
            && let Some(d) = s.get_mut(i)
        {
            f(d);
        }
    }
}

/// A picture of the stream's own (from its encoder): H.264, NAL units with
/// 4-byte lengths.
#[derive(Clone)]
pub(crate) struct StreamFrame {
    /// Which of the stream's pictures it is ([`renditions`]).
    pub rendition: usize,
    pub data: Arc<[u8]>,
    /// The decoder's set-up for it (an `avcC` record): on every keyframe.
    pub avcc: Option<Arc<[u8]>>,
    pub pts: f64,
    pub key: bool,
}

/// What goes to a destination's thread.
#[derive(Clone)]
enum Packet {
    Video(StreamFrame),
    /// An AAC packet and its time.
    Audio(Arc<[u8]>, f64),
}

/// The ffmpeg shipped next to the app, else the one on `PATH`; on Windows,
/// without a console window (the app is a GUI program). The tests' (the
/// stream itself doesn't use ffmpeg any more): they make pictures with it,
/// and stand it up as a server.
#[cfg(test)]
pub(crate) fn ffmpeg() -> std::process::Command {
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("ffmpeg").with_extension(std::env::consts::EXE_EXTENSION)))
        .filter(|p| p.is_file());
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(bundled.as_deref().unwrap_or(std::path::Path::new("ffmpeg")));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

// ---------------------------------------------------------------------------
// The stream, in the writer: one feed per destination
// ---------------------------------------------------------------------------

/// A running stream: what the writer hands its pictures and sound to.
pub(crate) struct Sink {
    feeds: Vec<Feed>,
    /// The sound goes too: there's a mix track.
    audio: bool,
    status: Arc<Status>,
}

struct Feed {
    tx: Option<SyncSender<Packet>>,
    thread: Option<JoinHandle<()>>,
    /// Left out until the next keyframe: its queue was full (its connection
    /// can't keep up).
    skipping: bool,
    index: usize,
    /// Which of the stream's pictures it's sent.
    rendition: usize,
    /// What it's called, to say frames were left out.
    name: String,
    /// When a frame was last left out, when it was last said, and how many
    /// have been since.
    left_out_at: Option<Instant>,
    said_at: Instant,
    unsaid: u64,
}

/// While a destination's frames are being left out, how often it's said.
const SAY_EVERY: Duration = Duration::from_secs(10);

impl Sink {
    /// Start sending to each destination (each connects on the first
    /// keyframe of its picture), from a capture at `fps`. `audio`: whether
    /// there's a mix track to send.
    pub(crate) fn start(s: &StreamSettings, audio: bool, fps: u32) -> Self {
        s.status.begin(s.destinations.iter().map(|d| d.name.clone()));
        let (list, of) = renditions(s, fps);
        let feeds = s
            .destinations
            .iter()
            .zip(of)
            .enumerate()
            .map(|(index, (dest, rendition))| {
                let r = list[rendition];
                // A few seconds of pictures and sound wait for a connection
                // that's slow (or still connecting) before frames are left out.
                let queue = ((r.fps.max(1) + 50) * 4) as usize;
                let meta = Meta { width: 0, height: 0, fps: r.fps, kbps: r.kbps, audio };
                let (tx, rx) = mpsc::sync_channel(queue);
                let (dest, status) = (dest.clone(), s.status.clone());
                let name = dest.name.clone();
                let thread = thread::Builder::new().name("stream".into()).spawn(move || send_loop(dest, rx, status, index, meta)).ok();
                Feed { tx: Some(tx), thread, skipping: false, index, rendition, name, left_out_at: None, said_at: Instant::now(), unsaid: 0 }
            })
            .collect();
        Self { feeds, audio, status: s.status.clone() }
    }

    /// One of the stream's pictures: to the destinations sent that one.
    pub(crate) fn video(&mut self, frame: &StreamFrame) {
        for f in self.feeds.iter_mut().filter(|f| f.rendition == frame.rendition) {
            if f.skipping && !frame.key {
                f.left_out(&self.status);
                continue;
            }
            f.skipping = false;
            if !f.send(Packet::Video(frame.clone())) {
                f.skipping = true;
                f.left_out(&self.status);
            }
        }
    }

    /// A packet of the mix track's sound, `frame` its first sample.
    pub(crate) fn audio(&mut self, data: &[u8], frame: i64) {
        if !self.audio {
            return;
        }
        let packet = Packet::Audio(Arc::from(data), frame as f64 / AUDIO_RATE);
        for f in &mut self.feeds {
            // Sound between pictures left out goes too, if it fits: it's
            // only the pictures that can't start anywhere.
            if !f.skipping && !f.send(packet.clone()) {
                f.skipping = true;
            }
        }
    }

    /// End the stream: each destination is told it's over (it ends the
    /// stream properly, its server told), waited for a few seconds in all;
    /// one still connecting (or stuck writing) is let go, and ends by
    /// itself.
    pub(crate) fn stop(mut self) {
        for f in &mut self.feeds {
            f.tx = None;
        }
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && self.feeds.iter().any(|f| f.thread.as_ref().is_some_and(|t| !t.is_finished())) {
            thread::sleep(Duration::from_millis(20));
        }
        for f in &mut self.feeds {
            if let Some(t) = f.thread.take().filter(|t| t.is_finished()) {
                let _ = t.join();
            }
        }
        for d in self.status.get() {
            if d.dropped > 0 {
                log::warn!("stream to {}: {} frames left out in all", d.name, d.dropped);
            }
        }
    }
}

impl Feed {
    /// A frame left out (its connection can't keep up): counted, and said
    /// in the log when it starts, then now and then while it goes on.
    fn left_out(&mut self, status: &Status) {
        let now = Instant::now();
        status.set(self.index, |d| {
            d.dropped += 1;
            d.dropped_at = Some(now);
        });
        let fresh = self.left_out_at.is_none_or(|t| now - t > SAY_EVERY);
        self.left_out_at = Some(now);
        if fresh {
            log::warn!("stream to {}: its connection can't keep up: frames left out", self.name);
            (self.said_at, self.unsaid) = (now, 0);
            return;
        }
        self.unsaid += 1;
        if now - self.said_at >= SAY_EVERY {
            log::warn!("stream to {}: {} more frames left out in {} s", self.name, self.unsaid, (now - self.said_at).as_secs());
            (self.said_at, self.unsaid) = (now, 0);
        }
    }

    /// Queue a packet for the destination's thread; false when its queue
    /// is full (or it's gone).
    fn send(&self, p: Packet) -> bool {
        match self.tx.as_ref().map(|tx| tx.try_send(p)) {
            Some(Ok(())) => true,
            Some(Err(TrySendError::Full(_))) => false,
            // Its thread ended (it can't: only if it panicked).
            Some(Err(TrySendError::Disconnected(_))) | None => true,
        }
    }
}

/// What a connection says about the stream, up front.
#[derive(Clone, Copy)]
struct Meta {
    width: u32,
    height: u32,
    fps: u32,
    kbps: u32,
    audio: bool,
}

/// How long a destination waits before trying again after its `attempt`th
/// failure in a row: 2, 4, 8 and 15 seconds, then every 30.
fn retry_after(attempt: u32) -> Duration {
    Duration::from_secs(match attempt {
        0 | 1 => 2,
        2 => 4,
        3 => 8,
        4 => 15,
        _ => 30,
    })
}

/// A connection live this long has made it: the next failure is the first
/// in a row again.
const STEADY: Duration = Duration::from_secs(10);

/// A destination's thread: connects at a keyframe, sends what comes, and
/// connects again after a failure, until the stream ends.
fn send_loop(dest: Destination, rx: Receiver<Packet>, status: Arc<Status>, i: usize, mut meta: Meta) {
    let mut conn: Option<Conn> = None;
    let mut attempt = 0u32;
    let mut retry_at: Option<Instant> = None;
    let mut avcc: Option<Arc<[u8]>> = None;
    // Every connection's time live and bytes sent, and how many there were.
    let mut totals = (Duration::ZERO, 0u64, 0u32);
    let fail = |conn: &mut Option<Conn>, attempt: &mut u32, retry_at: &mut Option<Instant>, totals: &mut (Duration, u64, u32), problem: String| {
        // One that was live a while made it: this failure is the first in a
        // row again. (Dropped: its connection's closed.)
        let was = conn.take();
        if was.as_ref().is_some_and(|c| c.opened.elapsed() >= STEADY) {
            *attempt = 0;
        }
        *attempt += 1;
        let at = Instant::now() + retry_after(*attempt);
        *retry_at = Some(at);
        let problem = dest.hide(&problem);
        let what = match &was {
            Some(c) => {
                let lasted = c.opened.elapsed();
                totals.0 += lasted;
                totals.1 += c.sent;
                format!("lost after {}, {} sent ({:.0} kb/s)", crate::logging::Ago(lasted), crate::logging::Bytes(c.sent), c.sent as f64 * 8.0 / 1000.0 / lasted.as_secs_f64().max(0.001))
            }
            None => "couldn't connect".to_owned(),
        };
        log::warn!("stream to {}: {what}, trying again in {} s ({problem})", dest.name, retry_after(*attempt).as_secs());
        let attempt = *attempt;
        status.set(i, |d| {
            d.link = Link::Waiting { attempt, at };
            d.problem = Some(problem);
        });
    };
    loop {
        let packet = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(p) => Some(p),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // What the server's said meanwhile: it may have ended the stream.
        if let Some(c) = &mut conn
            && let Err(problem) = c.look()
        {
            fail(&mut conn, &mut attempt, &mut retry_at, &mut totals, problem);
        }
        let Some(packet) = packet else { continue };
        if let Packet::Video(f) = &packet
            && let Some(c) = &f.avcc
        {
            avcc = Some(c.clone());
        }
        if let Some(c) = &mut conn {
            if let Err(problem) = c.send(&packet) {
                fail(&mut conn, &mut attempt, &mut retry_at, &mut totals, problem);
            }
            continue;
        }
        // Not connected: once it's time, at a keyframe.
        if retry_at.is_some_and(|at| Instant::now() < at) {
            continue;
        }
        let (Packet::Video(frame), Some(config)) = (&packet, &avcc) else { continue };
        if !frame.key {
            continue;
        }
        if let Some((w, h)) = avc_size(config) {
            (meta.width, meta.height) = (w, h);
        }
        status.set(i, |d| d.link = Link::Connecting { attempt });
        match Conn::open(&dest, meta, config, frame.pts).and_then(|mut c| c.send(&packet).map(|()| c)) {
            Ok(c) => {
                let over = if dest.url.starts_with("rtmps") { "RTMPS" } else { "RTMP" };
                log::info!("stream to {}: live over {over} to {} ({}×{} at {} fps, {} kb/s)", dest.name, c.rtmp.server(), meta.width, meta.height, meta.fps, meta.kbps);
                totals.2 += 1;
                conn = Some(c);
                let since = Instant::now();
                status.set(i, |d| {
                    d.link = Link::Live { since };
                    d.problem = None;
                });
            }
            Err(problem) => fail(&mut conn, &mut attempt, &mut retry_at, &mut totals, problem),
        }
    }
    if let Some(c) = conn {
        totals.0 += c.opened.elapsed();
        totals.1 += c.sent;
        c.finish();
    }
    status.set(i, |d| d.link = Link::Ended);
    let (live, sent, connections) = totals;
    log::info!(
        "stream to {}: ended; live {} in all, over {connections} connection{}, {} sent ({:.0} kb/s on average)",
        dest.name,
        crate::logging::Ago(live),
        if connections == 1 { "" } else { "s" },
        crate::logging::Bytes(sent),
        sent as f64 * 8.0 / 1000.0 / live.as_secs_f64().max(0.001)
    );
}

/// One connection: the stream published to a destination.
struct Conn {
    rtmp: rtmp::Publisher,
    /// The stream's time at the connection's first keyframe: its 0.
    t0: f64,
    /// The decoder set-up last sent.
    avcc: Arc<[u8]>,
    opened: Instant,
    /// What it's sent (pictures' and sound's bytes), for the log.
    sent: u64,
}

impl Conn {
    /// Connect, start publishing, and send what goes first: the stream's
    /// description, then its pictures' and sound's set-ups.
    fn open(dest: &Destination, meta: Meta, avcc: &Arc<[u8]>, t0: f64) -> Result<Self, String> {
        let addr = rtmp::Address::parse(&dest.url)?;
        let mut publisher = rtmp::Publisher::connect(&addr)?;
        let head = |p: &mut rtmp::Publisher| -> std::io::Result<()> {
            p.send(Kind::Data, 0, &metadata(&meta))?;
            p.send(Kind::Video, 0, &video_body(true, true, avcc))?;
            if meta.audio {
                p.send(Kind::Audio, 0, &audio_body(true, &AAC_CONFIG))?;
            }
            Ok(())
        };
        head(&mut publisher).map_err(|e| rtmp::write_problem(publisher.server(), &e))?;
        Ok(Self { rtmp: publisher, t0, avcc: avcc.clone(), opened: Instant::now(), sent: 0 })
    }

    /// A picture or sound: Err says what went wrong.
    fn send(&mut self, p: &Packet) -> Result<(), String> {
        self.write(p).map_err(|e| rtmp::write_problem(self.rtmp.server(), &e))?;
        self.sent += match p {
            Packet::Video(f) => f.data.len() as u64,
            Packet::Audio(data, _) => data.len() as u64,
        };
        Ok(())
    }

    fn write(&mut self, p: &Packet) -> std::io::Result<()> {
        match p {
            Packet::Video(f) => {
                let ms = ms(f.pts - self.t0);
                // Its set-up changed (the encoder said so): sent again first.
                if let Some(c) = f.avcc.as_ref().filter(|c| c[..] != self.avcc[..]) {
                    self.rtmp.send(Kind::Video, ms, &video_body(true, true, c))?;
                    self.avcc = c.clone();
                }
                self.rtmp.send(Kind::Video, ms, &video_body(f.key, false, &f.data))
            }
            Packet::Audio(data, at) => {
                // Sound from before the connection's first picture is left out.
                if *at < self.t0 {
                    return Ok(());
                }
                self.rtmp.send(Kind::Audio, ms(at - self.t0), &audio_body(false, data))
            }
        }
    }

    /// What the server's said meanwhile: Err once it's ended the stream.
    fn look(&mut self) -> Result<(), String> {
        self.rtmp.look()
    }

    /// The stream's over: its server's told, and the connection closed.
    fn finish(self) {
        self.rtmp.finish();
    }
}

/// Milliseconds from the connection's start, as RTMP counts them.
fn ms(secs: f64) -> u32 {
    (secs.max(0.0) * 1000.0).round() as u32
}

/// The picture's width and height, from its decoder set-up (the SPS in
/// an `avcC` record).
fn avc_size(avcc: &[u8]) -> Option<(u32, u32)> {
    let len = u16::from_be_bytes([*avcc.get(6)?, *avcc.get(7)?]) as usize;
    let sps = avcc.get(8..8 + len)?;
    crate::h264::sps_size(sps)
}

// ---------------------------------------------------------------------------
// What's sent: the bodies of FLV's tags, which RTMP carries as they are
// ---------------------------------------------------------------------------

/// A picture: its NAL units (`set_up`: the decoder's set-up, an `avcC`
/// record, instead).
fn video_body(key: bool, set_up: bool, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(data.len() + 5);
    body.push(if key { 0x17 } else { 0x27 });
    body.push(if set_up { 0 } else { 1 });
    // Shown as decoded: no B-frames.
    body.extend_from_slice(&[0, 0, 0]);
    body.extend_from_slice(data);
    body
}

/// A packet of sound (`set_up`: its AudioSpecificConfig instead).
fn audio_body(set_up: bool, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(data.len() + 2);
    // AAC (10), "44 kHz" (always, for AAC), 16-bit, stereo.
    body.push(0xAF);
    body.push(if set_up { 0 } else { 1 });
    body.extend_from_slice(data);
    body
}

/// The stream's description (`@setDataFrame` `onMetaData`, as encoders
/// send it): its size, rate and codecs, so what reads it needn't work them
/// out from the first seconds.
fn metadata(m: &Meta) -> Vec<u8> {
    let mut b = Vec::new();
    rtmp::put(&mut b, &Amf::Str("@setDataFrame".into()));
    rtmp::put(&mut b, &Amf::Str("onMetaData".into()));
    let mut fields: Vec<(&str, Amf)> = Vec::new();
    if m.width > 0 {
        fields.push(("width", Amf::Number(m.width as f64)));
        fields.push(("height", Amf::Number(m.height as f64)));
    }
    fields.extend([("framerate", Amf::Number(m.fps as f64)), ("videocodecid", Amf::Number(7.0)), ("videodatarate", Amf::Number(m.kbps as f64))]);
    if m.audio {
        fields.extend([
            ("audiocodecid", Amf::Number(10.0)),
            ("audiosamplerate", Amf::Number(AUDIO_RATE)),
            ("audiosamplesize", Amf::Number(16.0)),
            ("stereo", Amf::Bool(true)),
        ]);
    }
    fields.push(("encoder", Amf::Str("HasteClip".into())));
    rtmp::put_ecma(&mut b, &fields);
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::{Command, Stdio};

    #[test]
    fn addresses() {
        assert_eq!(join("rtmp://live.twitch.tv/app", "live_123_abc"), "rtmp://live.twitch.tv/app/live_123_abc");
        assert_eq!(join("rtmp://live.twitch.tv/app/", " live_123_abc "), "rtmp://live.twitch.tv/app/live_123_abc");
        assert_eq!(join("rtmps://x.example/app/sk_1", "sk_1"), "rtmps://x.example/app/sk_1", "the key's on it already");
        assert_eq!(join("rtmp://my.server/live/stream", ""), "rtmp://my.server/live/stream");
    }

    /// The key never shows in what's said about a destination, nor the
    /// address it's in.
    #[test]
    fn the_key_is_hidden() {
        let d = Destination { name: "Twitch".into(), url: "rtmp://live.twitch.tv/app/live_123_abc".into(), secret: "live_123_abc".into(), quality: Quality { short_side: None, fps: 60, kbps: 6000 } };
        assert_eq!(d.hide("[rtmp @ 0x1] rtmp://live.twitch.tv/app/live_123_abc: I/O error"), "[rtmp @ 0x1] Twitch: I/O error");
        assert_eq!(d.hide("Server error: bad key live_123_abc"), "Server error: bad key ••••");
    }

    /// Each stream frame is one of the capture's: a whole fraction of its
    /// rate, at most what's asked (and 60).
    #[test]
    fn each_stream_frame_is_one_of_the_captures() {
        assert_eq!(stream_rate(60, 60), 60);
        assert_eq!(stream_rate(120, 60), 60);
        assert_eq!(stream_rate(240, 60), 60);
        assert_eq!(stream_rate(144, 60), 48);
        assert_eq!(stream_rate(165, 60), 55);
        assert_eq!(stream_rate(60, 30), 30);
        assert_eq!(stream_rate(50, 60), 50);
        assert_eq!(stream_rate(30, 60), 30);
        assert_eq!(stream_rate(240, 144), 60, "never over 60");
        assert_eq!(stream_rate(75, 60), 25);
    }

    /// The rates a stream can have are the capture's whole fractions from
    /// 60 down to 20: 60 and 30 from 60, none of them from 144.
    #[test]
    fn rates_offered() {
        assert_eq!(stream_rates(60), [60, 30, 20]);
        assert_eq!(stream_rates(144), [48, 36, 24]);
        assert_eq!(stream_rates(120), [60, 40, 30, 24]);
        assert_eq!(stream_rates(240), [60, 48, 40, 30]);
        assert_eq!(stream_rates(165), [55, 33]);
        assert_eq!(stream_rates(15), [15]);
    }

    /// One encoder per different picture: two places sent the same share
    /// it, whatever rate each asked for that comes out the same.
    #[test]
    fn places_alike_share_a_picture() {
        let d = |name: &str, short_side, fps, kbps| Destination { name: name.into(), url: String::new(), secret: String::new(), quality: Quality { short_side, fps, kbps } };
        let s = StreamSettings {
            destinations: vec![d("Twitch", Some(1080), 60, 6000), d("YouTube", Some(1440), 60, 12000), d("Kick", Some(1080), 50, 6000)],
            status: Status::new(),
        };
        let (list, of) = renditions(&s, 144);
        assert_eq!(list, [Rendition { short_side: Some(1080), fps: 48, kbps: 6000 }, Rendition { short_side: Some(1440), fps: 48, kbps: 12000 }]);
        assert_eq!(of, [0, 1, 0], "50 at most from 144 is 48 too");
    }

    #[test]
    fn retries_slow_down() {
        let secs: Vec<u64> = (1..=7).map(|n| retry_after(n).as_secs()).collect();
        assert_eq!(secs, [2, 4, 8, 15, 30, 30, 30]);
    }

    /// What's sent is what FLV's tags carry: a picture's frame type and
    /// codec, whether it's the set-up, no composition time, then the
    /// picture; sound's format byte, then the packet; the description as
    /// encoders send it.
    #[test]
    fn bodies_as_flv_has_them() {
        assert_eq!(video_body(true, false, &[0, 0, 0, 1, 0x65]), [0x17, 1, 0, 0, 0, 0, 0, 0, 1, 0x65]);
        assert_eq!(video_body(false, false, &[1])[0], 0x27);
        assert_eq!(&video_body(true, true, &[1])[..2], &[0x17, 0]);
        assert_eq!(audio_body(true, &AAC_CONFIG), [0xAF, 0, 0x11, 0x90]);
        assert_eq!(audio_body(false, &[7, 7]), [0xAF, 1, 7, 7]);
        let m = metadata(&Meta { width: 1920, height: 1080, fps: 60, kbps: 6000, audio: true });
        assert!(m.starts_with(b"\x02\x00\x0d@setDataFrame\x02\x00\x0aonMetaData\x08"), "{m:?}");
        let fields = |m: &[u8]| String::from_utf8_lossy(m).into_owned();
        assert!(fields(&m).contains("width") && fields(&m).contains("audiosamplerate"));
        let no_size = metadata(&Meta { width: 0, height: 0, fps: 30, kbps: 3000, audio: false });
        assert!(!fields(&no_size).contains("width") && !fields(&no_size).contains("audiocodecid"));
    }

    /// Pictures and sound as the encoders make them, from ffmpeg: 640×360
    /// at 30 fps, a keyframe a second, and a tone, `secs` long. The
    /// pictures as access units (NAL units with 4-byte lengths, keyframes
    /// with their set-up); the sound as AAC packets.
    fn encoded(dir: &Path, secs: u32) -> (Vec<StreamFrame>, Vec<Vec<u8>>) {
        let (v, a) = (dir.join("v.h264"), dir.join("a.aac"));
        let made = ffmpeg()
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=640x360:rate=30", "-t"])
            .arg(secs.to_string())
            .args(["-c:v", "libx264", "-g", "30", "-bf", "0", "-x264-params", "aud=1", "-f", "h264"])
            .arg(&v)
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-t"])
            .arg(secs.to_string())
            .args(["-map", "1:a", "-ac", "2", "-c:a", "aac", "-f", "adts"])
            .arg(&a)
            .status()
            .unwrap();
        assert!(made.success());
        let es = std::fs::read(&v).unwrap();
        // Access units start at their delimiters (00 00 00 01 09).
        let mut starts: Vec<usize> = es.windows(5).enumerate().filter(|(_, w)| *w == [0, 0, 0, 1, 9]).map(|(i, _)| i).collect();
        starts.push(es.len());
        let frames = starts
            .windows(2)
            .enumerate()
            .map(|(n, w)| {
                let au = crate::mp4mux::annexb_to_avcc(&es[w[0]..w[1]]);
                StreamFrame { rendition: 0, data: Arc::from(au.data), avcc: au.config.map(|c| Arc::from(c.record())), pts: n as f64 / 30.0, key: au.idr }
            })
            .collect();
        // ADTS: a 7-byte header (9 with its checksum) before each packet.
        let adts = std::fs::read(&a).unwrap();
        let mut packets = Vec::new();
        let mut at = 0;
        while at + 7 <= adts.len() {
            let h = &adts[at..];
            let len = ((h[3] as usize & 3) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5);
            let head = if h[1] & 1 == 1 { 7 } else { 9 };
            packets.push(adts[at + head..at + len].to_vec());
            at += len;
        }
        (frames, packets)
    }

    /// The stream, published by us, to an RTMP server that isn't ours (an
    /// ffmpeg listening for it): it says it's live, and what the server got
    /// plays, pictures and sound, as long as what was sent.
    #[test]
    fn streams_to_a_server() {
        streams_to(false);
    }

    /// The same over RTMPS: through a TLS front, as the services' is.
    #[test]
    fn streams_over_rtmps() {
        streams_to(true);
    }

    fn streams_to(tls: bool) {
        if ffmpeg().arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
            eprintln!("no ffmpeg here: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("hc-stream-test-{}-{tls}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (frames, packets) = encoded(&dir, 4);
        assert_eq!(frames.len(), 120);
        assert!(frames[0].key && frames[0].avcc.is_some() && !frames[1].key);
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let listen = format!("rtmp://127.0.0.1:{port}/live/sk_test_key");
        let got = dir.join("got.flv");
        let mut server = ffmpeg().args(["-v", "error", "-y", "-timeout", "20", "-i"]).arg(&listen).args(["-c", "copy"]).arg(&got).stdin(Stdio::null()).spawn().unwrap();
        thread::sleep(Duration::from_millis(700));
        let url = if tls { format!("rtmps://127.0.0.1:{}/live/sk_test_key", crate::rtmp::tests::tls_front(port)) } else { listen };
        let status = Status::new();
        let settings = StreamSettings {
            destinations: vec![Destination { name: "Test".into(), url, secret: "sk_test_key".into(), quality: Quality { short_side: None, fps: 30, kbps: 1000 } }],
            status: status.clone(),
        };
        let mut sink = Sink::start(&settings, true, 30);
        let mut sound = packets.iter().enumerate().peekable();
        for f in &frames {
            sink.video(f);
            // The sound up to this picture, as it comes (it's late, here not).
            while let Some((i, p)) = sound.next_if(|(i, _)| *i as f64 * 1024.0 / AUDIO_RATE <= f.pts) {
                sink.audio(p, i as i64 * 1024);
            }
            thread::sleep(Duration::from_millis(10));
        }
        for (i, p) in sound {
            sink.audio(p, i as i64 * 1024);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(status.get()[0].link, Link::Live { .. }) {
            assert!(Instant::now() < deadline, "never live: {:?}", status.get());
            thread::sleep(Duration::from_millis(50));
        }
        sink.stop();
        assert_eq!(status.get()[0].link, Link::Ended);
        let deadline = Instant::now() + Duration::from_secs(10);
        while server.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the server didn't end");
            thread::sleep(Duration::from_millis(50));
        }
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_name,width,height:format=duration", "-of", "default=nw=1"])
            .arg(&got)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&probe.stdout).to_string();
        assert!(said.contains("codec_name=h264") && said.contains("width=640") && said.contains("height=360"), "{said}");
        assert!(said.contains("codec_name=aac"), "{said}");
        let duration: f64 = said.lines().find_map(|l| l.strip_prefix("duration=")).and_then(|d| d.parse().ok()).unwrap_or(0.0);
        assert!((3.8..4.3).contains(&duration), "{duration} s: {said}");
        assert_eq!(status.get()[0].dropped, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A destination that can't keep up (here: a server that never answers,
    /// so its thread waits): once its few seconds of queue are full, frames
    /// are left out to the next keyframe, counted; and ending the stream
    /// doesn't wait for it.
    #[test]
    fn frames_left_out_are_counted() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = Status::new();
        let settings = StreamSettings {
            destinations: vec![Destination { name: "Slow".into(), url: format!("rtmp://127.0.0.1:{port}/live/k"), secret: "k".into(), quality: Quality { short_side: None, fps: 30, kbps: 1000 } }],
            status: status.clone(),
        };
        let mut sink = Sink::start(&settings, false, 30);
        let config: Arc<[u8]> = Arc::from(&[1u8, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 0][..]);
        for n in 0..1000 {
            let key = n % 60 == 0;
            sink.video(&StreamFrame { rendition: 0, data: Arc::from(&[0u8; 64][..]), avcc: key.then(|| config.clone()), pts: n as f64 / 30.0, key });
        }
        let all = status.get();
        let d = &all[0];
        assert!(d.dropped > 400, "{d:?}");
        assert!(d.dropped_at.is_some());
        let stopping = Instant::now();
        sink.stop();
        assert!(stopping.elapsed() < Duration::from_secs(5), "waited {:?} for a destination stuck connecting", stopping.elapsed());
        drop(listener);
    }

    /// The picture's size is read from its set-up.
    #[test]
    fn size_from_the_set_up() {
        // 1920×1080 High profile SPS (as NVENC makes it).
        let sps = [0x67, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xE0, 0x22, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x79, 0x08];
        let config = crate::mp4mux::AvcConfig { sps: sps.to_vec(), pps: vec![0x68, 0xEE, 0x3C, 0xB0] };
        assert_eq!(avc_size(&config.record()), Some((1920, 1080)));
    }
}
