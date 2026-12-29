//! Plays one clip: pictures from HasteClip's decoder on a thread of their
//! own, a few ahead of the clock, and the sound following the same clock.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use capture::decode::{Decoder, Picture};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use media::{ClipInfo, TrackEdit};
use media::pcm::{self, Pcm};

pub const SPEEDS: [f32; 6] = [0.25, 0.5, 1.0, 1.25, 1.5, 2.0];
/// Pictures decoded ahead: playing, and paused (so play starts at once).
const AHEAD: usize = 6;
const AHEAD_PAUSED: usize = 2;
/// The sound is put right once it's this far (seconds) from the picture.
const DRIFT: f64 = 0.06;

/// Where playing is: a time, and when it was that.
#[derive(Clone, Copy)]
struct Clock {
    at: f64,
    since: Option<Instant>,
    speed: f32,
}

impl Clock {
    fn now(&self) -> f64 {
        self.at + self.since.map_or(0.0, |s| s.elapsed().as_secs_f64() * self.speed as f64)
    }
}

#[derive(Default)]
struct Queue {
    seek: Option<u64>,
    ready: VecDeque<Picture>,
    playing: bool,
    /// The picture on time now, for the decoder to catch up with.
    due: u64,
    quit: bool,
    error: Option<String>,
}

#[derive(Default)]
struct Pictures {
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// More tracks than this aren't heard (HasteClip records far fewer).
const TRACKS: usize = 16;

/// How loud each track is, and the one that's heard alone.
#[derive(Default)]
struct Mix {
    tracks: Vec<TrackEdit>,
    solo: Option<usize>,
}

impl Mix {
    fn gain(&self, i: usize, t: f64) -> f32 {
        if self.solo.is_some_and(|s| s != i) { 0.0 } else { self.tracks.get(i).map_or(1.0, |e| e.gain_at(t)) }
    }
}

/// What the sound card's thread reads.
struct Sound {
    mix: Mutex<Arc<Mix>>,
    /// The loudest each track was since it was last asked.
    peaks: [AtomicU32; TRACKS],
    pcm: Arc<Pcm>,
    clock: Arc<Mutex<Clock>>,
    volume: AtomicU32,
    heard: AtomicU64,
}

pub struct Player {
    pub path: PathBuf,
    pub info: ClipInfo,
    clock: Arc<Mutex<Clock>>,
    pictures: Arc<Pictures>,
    sound: Option<(Arc<Sound>, cpal::Stream)>,
    /// The sound is every source's track, not the mix as recorded.
    apart: bool,
    width: u32,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Player {
    /// `width`: how wide pictures are decoded.
    pub fn open(path: &Path, width: u32, wake: impl Fn() + Send + Sync + 'static) -> anyhow::Result<Self> {
        let info = media::probe(path)?;
        anyhow::ensure!(info.duration > 0.0 && info.fps > 0.0, "nothing to play");
        let clock = Arc::new(Mutex::new(Clock { at: 0.0, since: None, speed: 1.0 }));
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let pictures = start_pictures(path, &info, width, 0, wake.clone());
        // The mix as recorded, or every track that belongs in it.
        let has_mix = info.audio.first().is_some_and(|a| a.title.as_deref() == Some("Mix"));
        let tracks: Vec<usize> = if has_mix { vec![info.audio[0].index] } else { info.audio.iter().filter(|a| a.in_mix).map(|a| a.index).collect() };
        let sound = (!tracks.is_empty())
            .then(|| start_sound(pcm::decode_streaming(path, &tracks, info.duration, |r| if let Err(e) = r { log::warn!("sound: {e:#}") }), clock.clone()))
            .and_then(|s| s.inspect_err(|e| log::warn!("no sound: {e:#}")).ok());
        Ok(Self { path: path.to_owned(), info, clock, pictures, sound, apart: false, width, wake })
    }

    /// From now on play every source's own track, for their levels to be
    /// set: the ones of [`ClipInfo::source_tracks`], in that order.
    pub fn take_apart(&mut self) {
        let tracks: Vec<usize> = self.info.source_tracks().iter().map(|a| a.index).collect();
        if self.apart || tracks.is_empty() {
            return;
        }
        let pcm = pcm::decode_streaming(&self.path, &tracks, self.info.duration, |r| if let Err(e) = r { log::warn!("sound: {e:#}") });
        match start_sound(pcm, self.clock.clone()) {
            Ok(new) => {
                if let Some((old, _)) = &self.sound {
                    new.0.volume.store(old.volume.load(Ordering::Relaxed), Ordering::Relaxed);
                }
                self.sound = Some(new);
                self.apart = true;
                self.tell_sound();
            }
            Err(e) => log::warn!("no sound: {e:#}"),
        }
    }

    /// How loud the tracks are, once they're apart.
    pub fn set_mix(&self, tracks: &[TrackEdit], solo: Option<usize>) {
        if let Some((s, _)) = self.sound.as_ref().filter(|_| self.apart) {
            *s.mix.lock().unwrap() = Arc::new(Mix { tracks: tracks.to_vec(), solo });
        }
    }

    /// How loud track `i` has been since last asked, 0 to 1.
    pub fn peak(&self, i: usize) -> f32 {
        self.sound.as_ref().filter(|_| self.apart).and_then(|(s, _)| s.peaks.get(i)).map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

    pub fn time(&self) -> f64 {
        self.clock.lock().unwrap().now().min(self.last())
    }

    /// Where the last frame starts.
    pub fn last(&self) -> f64 {
        (self.info.duration - self.info.frame_duration()).max(0.0)
    }

    pub fn playing(&self) -> bool {
        self.clock.lock().unwrap().since.is_some()
    }

    pub fn seek(&self, t: f64) {
        let t = self.info.snap(t.clamp(0.0, self.last())) + 1e-6;
        {
            let mut c = self.clock.lock().unwrap();
            c.at = t;
            c.since = c.since.map(|_| Instant::now());
        }
        let i = self.info.frame_index(t);
        let mut q = self.pictures.queue.lock().unwrap();
        q.seek = Some(i);
        q.due = i;
        q.ready.clear();
        self.pictures.changed.notify_all();
        drop(q);
        self.tell_sound();
    }

    pub fn play(&self) {
        if self.time() >= self.last() - self.info.frame_duration() * 0.5 {
            self.seek(0.0);
        }
        self.clock.lock().unwrap().since = Some(Instant::now());
        self.set_playing(true);
    }

    pub fn pause(&self) {
        {
            let mut c = self.clock.lock().unwrap();
            c.at = c.now();
            c.since = None;
        }
        self.set_playing(false);
    }

    fn set_playing(&self, on: bool) {
        self.pictures.queue.lock().unwrap().playing = on;
        self.pictures.changed.notify_all();
        self.tell_sound();
    }

    /// The sources' tracks, as far as they're decoded, once they're apart.
    pub fn tracks(&self) -> Option<&Arc<Pcm>> {
        self.sound.as_ref().filter(|_| self.apart).map(|(s, _)| &s.pcm)
    }

    pub fn speed(&self) -> f32 {
        self.clock.lock().unwrap().speed
    }

    pub fn set_speed(&self, speed: f32) {
        let mut c = self.clock.lock().unwrap();
        c.at = c.now();
        c.since = c.since.map(|_| Instant::now());
        c.speed = speed;
    }

    pub fn set_volume(&self, v: f32) {
        if let Some((s, _)) = &self.sound {
            s.volume.store(v.to_bits(), Ordering::Relaxed);
        }
    }

    /// Decode pictures this wide from now on (fullscreen, and back).
    pub fn set_width(&mut self, width: u32) {
        if self.width != width {
            self.width = width;
            self.stop_pictures();
            self.pictures = start_pictures(&self.path, &self.info, width, self.info.frame_index(self.time()), self.wake.clone());
            self.pictures.queue.lock().unwrap().playing = self.playing();
        }
    }

    /// Decoding goes first where it's listened to.
    fn tell_sound(&self) {
        if let Some((s, _)) = &self.sound {
            s.pcm.playing_at((self.time() * pcm_rate()) as usize, self.playing());
        }
    }

    /// Call on every redraw. The picture to show from now on, if it's a new
    /// one; at the end it pauses.
    pub fn picture(&self) -> Option<Picture> {
        if self.playing() {
            if self.clock.lock().unwrap().now() >= self.info.duration {
                self.pause();
                self.clock.lock().unwrap().at = self.last();
            }
            self.tell_sound();
        }
        let due = self.info.frame_index(self.time());
        let mut q = self.pictures.queue.lock().unwrap();
        q.due = due;
        let mut found = None;
        // Paused, what's asked for may be numbered a little off (a dropped
        // frame): the first one decoded for it is the one.
        while q.ready.front().is_some_and(|p| p.index <= due) {
            found = q.ready.pop_front();
        }
        if found.is_some() {
            self.pictures.changed.notify_all();
        }
        found
    }

    pub fn error(&self) -> Option<String> {
        self.pictures.queue.lock().unwrap().error.clone()
    }

    #[cfg(test)]
    fn heard(&self) -> u64 {
        self.sound.as_ref().map_or(0, |(s, _)| s.heard.load(Ordering::Relaxed))
    }

    fn stop_pictures(&self) {
        self.pictures.queue.lock().unwrap().quit = true;
        self.pictures.changed.notify_all();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_pictures();
        pcm::release(&self.path);
    }
}

fn pcm_rate() -> f64 {
    media::PREVIEW_RATE as f64
}

fn start_pictures(path: &Path, info: &ClipInfo, width: u32, at: u64, wake: Arc<dyn Fn() + Send + Sync>) -> Arc<Pictures> {
    let pictures = Arc::new(Pictures { queue: Mutex::new(Queue { seek: Some(at), due: at, ..Default::default() }), changed: Condvar::new() });
    let (p, path, width, fps) = (pictures.clone(), path.to_owned(), width.min(info.width), info.fps);
    std::thread::Builder::new()
        .name("pictures".into())
        .spawn(move || {
            if let Err(e) = decode(&p, &path, width, fps, &*wake) {
                log::warn!("picture: {e:#}");
                p.queue.lock().unwrap().error = Some(format!("{e:#}"));
                wake();
            }
        })
        .expect("spawn pictures");
    pictures
}

fn decode(p: &Pictures, path: &Path, width: u32, fps: f64, wake: &(dyn Fn() + Send + Sync)) -> anyhow::Result<()> {
    let mut dec = Decoder::open(path, width, None)?;
    dec.set_fps(fps);
    // There's a picture after the last one decoded.
    let mut more = false;
    loop {
        let seek = {
            let mut q = p.queue.lock().unwrap();
            loop {
                if q.quit {
                    return Ok(());
                }
                if q.seek.is_some() {
                    break q.seek.take();
                }
                if more && q.ready.len() < if q.playing { AHEAD } else { AHEAD_PAUSED } {
                    break None;
                }
                q = p.changed.wait(q).unwrap();
            }
        };
        let picture = match seek {
            Some(i) => {
                let found = dec.frame(i)?;
                // It counts as the one asked for, whatever its number.
                found.map(|f| Picture { index: f.index.min(i), ..f })
            }
            None => dec.next()?,
        };
        more = picture.is_some();
        let mut q = p.queue.lock().unwrap();
        if let Some(pic) = picture.filter(|_| q.seek.is_none()) {
            // Far behind the clock: go straight to where it is.
            if q.playing && (pic.index as f64) < q.due as f64 - fps * 0.5 {
                q.seek = Some(q.due);
            }
            q.ready.push_back(pic);
            drop(q);
            wake();
        }
    }
}

fn start_sound(pcm: Arc<Pcm>, clock: Arc<Mutex<Clock>>) -> anyhow::Result<(Arc<Sound>, cpal::Stream)> {
    let device = cpal::default_host().default_output_device().ok_or_else(|| anyhow::anyhow!("no output device"))?;
    let config = device.default_output_config()?.config();
    let (channels, rate) = (config.channels as usize, config.sample_rate as f64);
    let sound = Arc::new(Sound { mix: Default::default(), peaks: Default::default(), pcm, clock, volume: AtomicU32::new(1f32.to_bits()), heard: AtomicU64::new(0) });
    let s = sound.clone();
    // Where the sound is (stereo frames), and how loud: eased, so starting,
    // stopping and jumping don't click.
    let (mut at, mut gain) = (0f64, 0f32);
    // Each track's own level: it slides to where it's set over a buffer.
    let mut levels = [1f32; TRACKS];
    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let c = *s.clock.lock().unwrap();
            let want = c.now() * pcm_rate();
            let playing = c.since.is_some();
            if (want - at).abs() > DRIFT * pcm_rate() * c.speed.max(1.0) as f64 {
                at = want;
                gain = 0.0;
            }
            let step = pcm_rate() / rate * c.speed as f64;
            let target = if playing { f32::from_bits(s.volume.load(Ordering::Relaxed)) } else { 0.0 };
            let mix = s.mix.lock().unwrap().clone();
            let n = (out.len() / channels).max(1) as f32;
            let slide: [f32; TRACKS] = std::array::from_fn(|i| (mix.gain(i, at / pcm_rate()) - levels[i]) / n);
            let mut peaks = [0f32; TRACKS];
            let mut loud = false;
            for frame in out.chunks_mut(channels) {
                gain += (target - gain) * 0.004;
                let (i, f) = (at as usize, at.fract() as f32);
                let (mut l, mut r) = (0.0, 0.0);
                for (k, t) in s.pcm.tracks().iter().take(TRACKS).enumerate() {
                    levels[k] += slide[k];
                    let a = t.frame(i).unwrap_or_default();
                    let b = t.frame(i + 1).unwrap_or(a);
                    let (tl, tr) = ((a.0 + (b.0 - a.0) * f) * levels[k], (a.1 + (b.1 - a.1) * f) * levels[k]);
                    peaks[k] = peaks[k].max(tl.abs()).max(tr.abs());
                    l += tl;
                    r += tr;
                }
                let (l, r) = ((l * gain).clamp(-1.0, 1.0), (r * gain).clamp(-1.0, 1.0));
                loud |= l != 0.0 || r != 0.0;
                match frame {
                    [one] => *one = (l + r) / 2.0,
                    [a, b, rest @ ..] => {
                        (*a, *b) = (l, r);
                        rest.fill(0.0);
                    }
                    [] => {}
                }
                if playing {
                    at += step;
                }
            }
            if playing {
                for (to, p) in s.peaks.iter().zip(peaks) {
                    to.store(f32::from_bits(to.load(Ordering::Relaxed)).max(p).to_bits(), Ordering::Relaxed);
                }
            }
            if loud {
                s.heard.fetch_add(1, Ordering::Relaxed);
            }
        },
        |e| log::warn!("sound output: {e}"),
        Some(Duration::from_secs(1)),
    )?;
    stream.play()?;
    Ok((sound, stream))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A few seconds of test picture and tone, made by ffmpeg.
    pub(crate) fn clip(name: &str) -> PathBuf {
        clip_of(name, 4)
    }

    /// One `secs` long, its tracks as HasteClip records them.
    pub(crate) fn clip_of(name: &str, secs: u32) -> PathBuf {
        let p = std::env::temp_dir().join(format!("rewind-player-{}-{name}.mp4", std::process::id()));
        let ok = media::ffmpeg()
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("testsrc2=s=640x360:r=60:d={secs}"), "-f", "lavfi", "-i", &format!("sine=440:d={secs}"), "-f", "lavfi", "-i", &format!("sine=220:d={secs},volume=0.3*(1+sin(t*2)):eval=frame")])
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "1:a", "-metadata:s:a:0", "handler_name=Mix", "-metadata:s:a:1", "handler_name=Microphone", "-metadata:s:a:2", "handler_name=Desktop"])
            .args(["-c:v", "libx264", "-g", "60", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&p)
            .status()
            .expect("ffmpeg")
            .success();
        assert!(ok);
        p
    }

    /// Whether this computer can decode at all (GitHub's have no graphics
    /// card that does).
    fn decodes(path: &Path) -> bool {
        match Decoder::open(path, 320, None) {
            Err(e) if format!("{e:#}").contains("no video processor") => {
                println!("no graphics card that decodes: skipped");
                false
            }
            opened => opened.map(|_| true).unwrap(),
        }
    }

    fn next(p: &Player) -> Picture {
        let t = Instant::now();
        loop {
            if let Some(f) = p.picture() {
                return f;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "no picture: {:?}", p.error());
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn seeks_plays_and_stops_at_the_end() {
        let path = clip("plays");
        if !decodes(&path) {
            return;
        }
        let p = Player::open(&path, 320, || {}).unwrap();
        p.set_volume(0.0);
        let first = next(&p);
        assert_eq!((first.index, first.width, first.height), (0, 320, 180));
        // Many seeks at once: the last is what's shown.
        for i in 0..40 {
            p.seek(i as f64 * 0.05);
        }
        p.seek(2.0);
        assert_eq!(next(&p).index, 120);
        p.play();
        let (began, mut last, mut shown) = (Instant::now(), 0, 0);
        while began.elapsed() < Duration::from_secs(1) {
            if let Some(f) = p.picture() {
                assert!(f.index > last);
                (last, shown) = (f.index, shown + 1);
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!((170..=190).contains(&last), "a second on it's at {last}");
        assert!(shown > 45, "{shown} pictures in a second");
        p.seek(3.8);
        let began = Instant::now();
        while p.playing() && began.elapsed() < Duration::from_secs(2) {
            p.picture();
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(!p.playing() && (p.time() - p.last()).abs() < 0.01);
        drop(p);
        std::fs::remove_file(path).unwrap();
    }

    /// The last seconds as HasteClip hands them over: pictures and sound
    /// come from memory, there's no file, and it's gone with the player.
    #[test]
    fn plays_from_memory() {
        use capture::held::{self, Memory};
        let file = clip("memory");
        if !decodes(&file) {
            return;
        }
        let path = held::new_path();
        held::hold(&path, Memory::of(&std::fs::read(&file).unwrap()).unwrap());
        std::fs::remove_file(&file).unwrap();
        let mut p = Player::open(&path, 320, || {}).unwrap();
        p.set_volume(0.0);
        p.take_apart();
        p.seek(2.0);
        assert_eq!(next(&p).index, 120);
        p.play();
        let pcm = p.tracks().unwrap().clone();
        let began = Instant::now();
        while !pcm.is_done() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pcm.is_done() && p.error().is_none());
        // As far as its last second, which is asked for from the middle.
        let sound = pcm.tracks()[0].to_vec();
        let end = &sound[(3.0 * pcm_rate()) as usize * 2..(3.8 * pcm_rate()) as usize * 2];
        assert!(end.iter().any(|s| s.abs() > 0.01), "no sound");
        assert!(held::release(&path).is_some());
        drop(p);
        assert!(Player::open(&path, 320, || {}).is_err());
    }

    /// What isn't decoded directly, but through the file reader, comes from
    /// memory too, the same as from its file.
    #[test]
    fn the_file_reader_reads_memory() {
        use capture::held::{self, Memory};
        let file = clip("reader");
        if !decodes(&file) {
            return;
        }
        let path = held::new_path();
        held::hold(&path, Memory::of(&std::fs::read(&file).unwrap()).unwrap());
        let [mut a, mut b] = [&file, &path].map(|p| Decoder::open_file_reader(p, 320, None).unwrap());
        for i in [0, 150, 30, 200] {
            let get = |d: &mut Decoder, from: &str| d.frame(i).unwrap_or_else(|e| panic!("frame {i} from {from}: {e:#}")).unwrap();
            let (a, b) = (get(&mut a, "the file"), get(&mut b, "memory"));
            assert!(a.index == b.index && a.rgba == b.rgba, "frame {i}");
        }
        held::release(&path);
        drop((a, b));
        std::fs::remove_file(file).unwrap();
    }

    /// `HASTECLIP_OVERLAY_CLIP`: how long till its last picture's there.
    #[test]
    #[ignore = "a measurement"]
    fn how_soon_the_end_is_there() {
        let path = PathBuf::from(std::env::var_os("HASTECLIP_OVERLAY_CLIP").expect("HASTECLIP_OVERLAY_CLIP"));
        for _ in 0..4 {
            let began = Instant::now();
            let p = Player::open(&path, 1280, || {}).unwrap();
            let opened = began.elapsed();
            p.seek(p.info.duration);
            while !p.picture().is_some_and(|f| f.index + 2 >= p.info.frame_index(p.last())) {
                assert!(began.elapsed() < Duration::from_secs(20) && p.error().is_none(), "{:?}", p.error());
                std::thread::sleep(Duration::from_millis(1));
            }
            let there = began.elapsed();
            let keys = Decoder::open(&path, 1280, None).unwrap().keyframes();
            println!("open {opened:?}, last picture {there:?}; {:.1} s long, keyframes {:?}", p.info.duration, &keys[keys.len().saturating_sub(4)..]);
        }
    }

    #[test]
    #[ignore = "needs a sound card (nothing can be heard)"]
    fn tracks_have_their_own_levels() {
        let path = clip("apart");
        let mut p = Player::open(&path, 320, || {}).unwrap();
        p.set_volume(0.0);
        p.take_apart();
        let mut tracks = media::Edit::new(&p.info).tracks;
        p.play();
        let listen = |tracks: &[TrackEdit], solo| {
            p.set_mix(tracks, solo);
            std::thread::sleep(Duration::from_millis(150));
            p.peak(0);
            p.peak(1);
            std::thread::sleep(Duration::from_millis(300));
            [p.peak(0), p.peak(1)]
        };
        // The tracks are still being decoded.
        let began = Instant::now();
        while p.peak(1) == 0.0 {
            assert!(began.elapsed() < Duration::from_secs(2), "no sound");
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("sound after {:?}", began.elapsed());
        let both = listen(&tracks, None);
        assert!(both[0] > 0.02 && both[1] > 0.005, "{both:?}");
        // The second one is the steady tone.
        tracks[1].gain = 0.5;
        let half = listen(&tracks, None);
        assert!((half[1] / both[1] - 0.5).abs() < 0.05, "{half:?} {both:?}");
        assert_eq!(listen(&tracks, Some(0))[1], 0.0);
        tracks[1].muted = true;
        let muted = listen(&tracks, None);
        assert!(muted[0] > 0.001 && muted[1] == 0.0, "{muted:?}");
        drop(p);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[ignore = "plays a quiet tone for a moment: needs a sound card"]
    fn is_heard() {
        let path = clip("heard");
        let p = Player::open(&path, 320, || {}).unwrap();
        p.set_volume(0.01);
        p.play();
        std::thread::sleep(Duration::from_millis(900));
        assert!(p.heard() > 5);
        drop(p);
        let _ = std::fs::remove_file(path);
    }
}
