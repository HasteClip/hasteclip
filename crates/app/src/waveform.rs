//! Audio waveforms for the timelines, drawn the way editors do: the signed
//! peaks (min/max) as a lighter outline, the RMS (how loud it actually sounds)
//! solid inside it. Heights are on a dB scale like the meters (down to
//! [`FLOOR_DB`]), so quiet tracks are still readable, and the RMS layer keeps
//! the shape of the sound visible even where the peaks are always high: a
//! shot's spike, a voice's syllables, a quiet patch.
//!
//! The track is summarised once into a pyramid of min/max/RMS buckets (16
//! samples at the finest, 4× coarser per level). Drawing picks the level that
//! fits the zoom, so every pixel column summarises exactly its own slice of
//! time: no stair steps when zoomed in, no work proportional to the clip's
//! length when zoomed out. Columns are joined into one filled mesh, so edges
//! are smooth instead of a row of 1 px bars.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, epaint::Mesh};

/// Bottom of the height scale, dBFS.
const FLOOR_DB: f32 = -54.0;

/// Amplitude to height (0..=1), sign kept: dB above [`FLOOR_DB`].
pub(crate) fn scale(v: f32) -> f32 {
    let db = 20.0 * v.abs().max(1e-9).log10();
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0).copysign(v)
}

/// A clip's sound as the cloud keeps it for the web player to draw (from
/// `media::audio_summary`): format 1, then three bytes a point: the lowest
/// and the highest peak on the height scale above, as signed bytes (126 the
/// top; 127 where it clips), then the loudness (RMS), 0 to 255. No points:
/// a clip with no sound.
pub(crate) fn wave_bytes(points: &[[f32; 3]]) -> Vec<u8> {
    let peak = |v: f32| {
        let clipped = v.abs() >= 0.999;
        let h = if clipped { 127.0 } else { (scale(v).abs() * 126.0).round().min(126.0) };
        (h.copysign(v) as i8) as u8
    };
    let mut out = Vec::with_capacity(1 + points.len() * 3);
    out.push(1);
    for &[lo, hi, ms] in points {
        // Drawn as the app draws a column: down from the middle to the
        // lowest below it, up to the highest above it.
        out.push(peak(lo.min(0.0)));
        out.push(peak(hi.max(0.0)));
        out.push((scale(ms.max(0.0).sqrt()) * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    out
}

/// Samples per bucket at the finest level.
const BASE: usize = 16;
/// Each level's buckets cover this many of the level below.
const FACTOR: usize = 4;

#[derive(Clone, Copy)]
struct Bucket {
    min: f32,
    max: f32,
    /// Mean square, for RMS.
    ms: f32,
    /// Finest buckets in it with sound in (none: not decoded yet).
    n: u32,
}

impl Bucket {
    const EMPTY: Bucket = Bucket { min: f32::MAX, max: f32::MIN, ms: 0.0, n: 0 };

    /// What `buckets` hold between them (only those with sound in).
    fn merge(buckets: &[Bucket]) -> Bucket {
        let mut b = Bucket::EMPTY;
        for x in buckets.iter().filter(|x| x.n > 0) {
            b.min = b.min.min(x.min);
            b.max = b.max.max(x.max);
            b.ms += x.ms * x.n as f32;
            b.n += x.n;
        }
        if b.n > 0 {
            b.ms /= b.n as f32;
        }
        b
    }
}

pub struct Waveform {
    /// Sample frames per second.
    rate: f64,
    /// `levels[0]` is the finest. A bucket of each level for every stretch
    /// it covers so far, empty where the sound isn't decoded yet: it's
    /// decoded from where it's played first, not from the start (see
    /// `media::pcm`).
    levels: Vec<Vec<Bucket>>,
    /// Fed in order ([`Self::extend`]): samples not yet a whole finest
    /// bucket, and the frame the next one starts at.
    pending: Vec<f32>,
    next: usize,
    /// Finest buckets with sound in.
    filled: usize,
    /// Goes up whenever more of the sound is in.
    version: usize,
}

impl Waveform {
    /// From interleaved stereo at `rate` Hz (channels are combined: peaks from
    /// either side, loudness from both).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(stereo: &[f32], rate: u32) -> Self {
        let mut w = Self::empty(rate);
        w.extend(stereo);
        w.finish();
        w
    }

    /// Nothing yet: fed with [`Self::put`] (or [`Self::extend`]) as the
    /// sound is decoded.
    pub fn empty(rate: u32) -> Self {
        Self { rate: rate as f64, levels: vec![Vec::new()], pending: Vec::new(), next: 0, filled: 0, version: 0 }
    }

    /// The next samples (interleaved stereo, after what came before).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn extend(&mut self, stereo: &[f32]) {
        self.pending.extend_from_slice(stereo);
        let whole = self.pending.len() / (BASE * 2) * (BASE * 2);
        if whole == 0 {
            return;
        }
        let samples: Vec<f32> = self.pending.drain(..whole).collect();
        self.put(self.next, &samples);
        self.next += whole / 2;
    }

    /// The end of what's fed in order: its last, partial bucket too.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn finish(&mut self) {
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            self.put(self.next, &rest);
            self.next += rest.len() / 2;
        }
    }

    /// Samples (interleaved stereo) from frame `at` (a finest bucket's
    /// start: a multiple of [`BASE`]), wherever that is. Only the buckets
    /// over them are redone, at each level: putting the sound in a piece
    /// at a time costs the same as building it at once.
    pub fn put(&mut self, at: usize, stereo: &[f32]) {
        let new: Vec<Bucket> = media::sample_peaks(stereo, BASE * 2).into_iter().map(|[min, max, ms]| Bucket { min, max, ms, n: 1 }).collect();
        if new.is_empty() {
            return;
        }
        let a = at / BASE;
        let b = a + new.len();
        let finest = &mut self.levels[0];
        if finest.len() < b {
            finest.resize(b, Bucket::EMPTY);
        }
        for (slot, bucket) in finest[a..b].iter_mut().zip(new) {
            self.filled += usize::from(slot.n == 0);
            *slot = bucket;
        }
        self.version += 1;
        self.redo_above(a, b);
    }

    /// Redo the coarser levels' buckets over finest buckets `a..b`.
    fn redo_above(&mut self, mut a: usize, mut b: usize) {
        let mut l = 0;
        while self.levels[l].len() > 1 {
            if self.levels.len() == l + 1 {
                self.levels.push(Vec::new());
            }
            let (below, above) = self.levels.split_at_mut(l + 1);
            let (below, above) = (&below[l], &mut above[0]);
            let len = below.len().div_ceil(FACTOR);
            above.resize(len, Bucket::EMPTY);
            (a, b) = (a / FACTOR, b.div_ceil(FACTOR).min(len));
            for (p, slot) in above.iter_mut().enumerate().take(b).skip(a) {
                *slot = Bucket::merge(&below[p * FACTOR..((p + 1) * FACTOR).min(below.len())]);
            }
            l += 1;
        }
        self.levels.truncate(l + 1);
    }

    pub fn is_empty(&self) -> bool {
        self.filled == 0
    }

    /// Summary of `t0..t1` seconds, from the coarsest level that still has a
    /// few buckets in the range: none where nothing's decoded.
    fn range(&self, t0: f64, t1: f64) -> Option<Bucket> {
        let (s0, s1) = (t0.max(0.0) * self.rate, t1.max(0.0) * self.rate);
        let mut size = BASE as f64;
        let mut level = 0;
        while level + 1 < self.levels.len() && (s1 - s0) / (size * FACTOR as f64) >= 2.0 {
            size *= FACTOR as f64;
            level += 1;
        }
        let l = &self.levels[level];
        let a = (s0 / size).floor() as usize;
        let b = ((s1 / size).ceil() as usize).max(a + 1).min(l.len());
        (a < b).then(|| Bucket::merge(&l[a..b])).filter(|m| m.n > 0)
    }

    /// Draw `(from, span)` seconds into `lane`, mirrored around its middle, with
    /// `gain_at(t)` applied and each column coloured by `color(peak, rms)`.
    pub fn paint(&self, p: &Painter, lane: Rect, view: (f64, f64), gain_at: impl Fn(f64) -> f32, color: impl Fn(f32, f32) -> Color32) {
        p.extend(self.shapes(p.pixels_per_point(), lane, view, gain_at, color));
    }

    /// What [`Self::paint`] draws.
    fn shapes(&self, pixels_per_point: f32, lane: Rect, (from, span): (f64, f64), gain_at: impl Fn(f64) -> f32, color: impl Fn(f32, f32) -> Color32) -> Vec<Shape> {
        if self.is_empty() || span <= 0.0 {
            return Vec::new();
        }
        let mid = lane.center().y;
        let half = lane.height() / 2.0 - 2.0;
        // One column per physical pixel.
        let step = 1.0 / pixels_per_point;
        let cols = (lane.width() / step).ceil() as usize;
        let per_col = span / cols as f64;
        let mut peaks = Mesh::default();
        let mut body = Mesh::default();
        let mut clipped = Vec::new();
        for c in 0..=cols {
            let x = lane.left() + c as f32 * step;
            let t0 = from + c as f64 * per_col;
            let (lo, hi, rms, peak) = match self.range(t0, t0 + per_col) {
                Some(b) => {
                    let g = gain_at(t0 + per_col / 2.0);
                    let (lo, hi) = (b.min * g, b.max * g);
                    let peak = lo.abs().max(hi.abs());
                    (lo, hi, b.ms.sqrt() * g, peak)
                }
                None => (0.0, 0.0, 0.0, 0.0),
            };
            if peak >= 0.999 {
                clipped.push(x);
            }
            let col = color(peak, rms);
            // At least a hairline, so silence still reads as a track.
            let y = |v: f32| mid - scale(v) * half;
            let (top, bottom) = (y(hi.max(0.0)).min(mid - 0.5), y(lo.min(0.0)).max(mid + 0.5));
            let r = (scale(rms) * half).min(mid - top).min(bottom - mid);
            push_column(&mut peaks, x, top, bottom, col.gamma_multiply(0.55), step);
            push_column(&mut body, x, mid - r, mid + r, col, step);
        }
        let mut shapes = vec![Shape::mesh(peaks), Shape::mesh(body)];
        // Clipping: a red tick at the top and bottom where it happens.
        let red = Stroke::new(step.max(1.0), crate::theme::DARK.meter_r);
        for x in clipped {
            shapes.push(Shape::vline(x, lane.top()..=lane.top() + 3.0, red));
            shapes.push(Shape::vline(x, lane.bottom() - 3.0..=lane.bottom(), red));
        }
        shapes
    }

    /// Changes whenever more of the sound is in.
    fn version(&self) -> usize {
        self.version
    }
}

/// What a waveform was drawn for: the same again draws the same shapes.
#[derive(PartialEq)]
struct Drawn {
    lane: [u32; 4],
    view: (u64, u64),
    pixels_per_point: u32,
    version: usize,
    style: u64,
}

/// Add a column (top and bottom vertex) and join it to the previous one.
/// Add a column and join it to the previous one: solid from `top` to
/// `bottom`, fading out over `feather` beyond each (anti-aliased edges, so a
/// column's height shows to a fraction of a pixel).
fn push_column(mesh: &mut Mesh, x: f32, top: f32, bottom: f32, color: Color32, feather: f32) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(Pos2::new(x, top - feather), Color32::TRANSPARENT);
    mesh.colored_vertex(Pos2::new(x, top), color);
    mesh.colored_vertex(Pos2::new(x, bottom), color);
    mesh.colored_vertex(Pos2::new(x, bottom + feather), Color32::TRANSPARENT);
    if i >= 4 {
        // Three bands (fade, solid, fade) between this column and the last.
        for k in 0..3 {
            let (a, b) = (i - 4 + k, i + k);
            mesh.add_triangle(a, a + 1, b);
            mesh.add_triangle(a + 1, b + 1, b);
        }
    }
}

/// A waveform drawn as its sound is decoded: filled in by a thread that
/// follows the decoder, so the graph grows with the sound instead of
/// appearing all at once after it (from where it's played, as the sound is
/// decoded).
pub struct Live {
    wave: std::sync::Mutex<Waveform>,
    done: std::sync::atomic::AtomicBool,
    /// The shapes drawn last time, and what for: drawn again as they are
    /// while nothing changes (building them is a column per pixel, every
    /// redraw of a playing clip).
    drawn: std::sync::Mutex<Option<(Drawn, Vec<Shape>)>>,
}

impl Live {
    /// Paint what's there (see [`Waveform::paint`]). `style` must change
    /// whenever `gain_at` or `color` would give something else (a volume
    /// change, mute): the shapes are kept until then.
    pub fn paint(&self, p: &Painter, lane: Rect, view: (f64, f64), style: u64, gain_at: impl Fn(f64) -> f32, color: impl Fn(f32, f32) -> Color32) {
        let Ok(w) = self.wave.lock() else { return };
        let key = Drawn {
            lane: [lane.min.x, lane.min.y, lane.max.x, lane.max.y].map(f32::to_bits),
            view: (view.0.to_bits(), view.1.to_bits()),
            pixels_per_point: p.pixels_per_point().to_bits(),
            version: w.version(),
            style,
        };
        let mut drawn = self.drawn.lock().unwrap();
        if drawn.as_ref().is_none_or(|(k, _)| *k != key) {
            *drawn = Some((key, w.shapes(p.pixels_per_point(), lane, view, gain_at, color)));
        }
        // Meshes are shared, not copied.
        p.extend(drawn.as_ref().map(|(_, s)| s.clone()).unwrap_or_default());
    }

    /// Fully decoded, and there's no sound at all.
    pub fn is_silent_file(&self) -> bool {
        self.done.load(std::sync::atomic::Ordering::Acquire) && self.wave.lock().is_ok_and(|w| w.is_empty())
    }
}

/// The most samples a [`Live`] waveform takes in at once: ~22 s of stereo
/// at 48 kHz, 8 MB as it's worked on.
///
/// What had been decoded since it last looked went in at once, with the
/// waveform held, which the timeline waits for to draw it. While the sound
/// is decoding that's a little at a time, but opening a clip whose sound is
/// already decoded (open in the editor before, issue #39) handed it all of
/// it: a 4-hour clip's track was copied out as 5.5 GB at once, and the
/// window stood still ("Not responding") while it was summarised.
const PIECE: usize = 1 << 21;

/// Follow track `track` of `pcm` as it's decoded.
pub fn follow(pcm: std::sync::Arc<media::pcm::Pcm>, track: usize, ctx: &egui::Context) -> std::sync::Arc<Live> {
    follow_in(pcm, track, ctx, PIECE)
}

/// [`follow`], taking at most `piece` samples (even: whole frames) at a time.
/// It follows for as long as the waveform's drawn: let go of (the clip
/// closed), it lets go of the sound too, whose decoding then stops.
fn follow_in(pcm: std::sync::Arc<media::pcm::Pcm>, track: usize, ctx: &egui::Context, piece: usize) -> std::sync::Arc<Live> {
    use media::pcm::BLOCK;
    use std::sync::atomic::Ordering;
    let live = std::sync::Arc::new(Live { wave: std::sync::Mutex::new(Waveform::empty(media::PREVIEW_RATE)), done: Default::default(), drawn: Default::default() });
    let (out, ctx) = (std::sync::Arc::downgrade(&live), ctx.clone());
    // Blocks a piece holds.
    let piece = (piece / (2 * BLOCK)).max(1);
    std::thread::Builder::new()
        .name("waveform".into())
        .spawn(move || {
            let Some(t) = pcm.tracks().get(track) else { return };
            let blocks = t.room().div_ceil(BLOCK);
            // The blocks in the waveform already, and where to look on from.
            let mut taken = vec![false; blocks];
            let mut cursor = 0;
            loop {
                let Some(live) = out.upgrade() else { return };
                // Done first: every block decoded by then is looked at.
                let done = pcm.is_done();
                // The next stretch of blocks decoded and not in yet (a piece
                // of it at most), on from the last.
                let mut found = None;
                for k in 0..blocks {
                    let start = (cursor + k) % blocks;
                    if taken[start] || !t.has_block(start) {
                        continue;
                    }
                    let mut b = start;
                    while b < blocks && b - start < piece && !taken[b] && t.has_block(b) {
                        taken[b] = true;
                        b += 1;
                    }
                    cursor = b % blocks;
                    found = Some((start, b));
                    break;
                }
                match found {
                    Some((from, to)) => {
                        let chunk = t.copy(from * BLOCK, to * BLOCK);
                        if let Ok(mut w) = live.wave.lock() {
                            w.put(from * BLOCK, &chunk);
                        }
                        ctx.request_repaint();
                        // More may be there already: on with it, without waiting.
                        continue;
                    }
                    None if done => {
                        live.done.store(true, Ordering::Release);
                        ctx.request_repaint();
                        return;
                    }
                    None => {}
                }
                drop(live);
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
        })
        .expect("spawn waveform thread");
    live
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fed_in_pieces_is_the_same() {
        let stereo: Vec<f32> = (0..2 * 48_000 * 3 + 37).map(|i| ((i as f32) * 0.013).sin() * (i % 7) as f32 / 7.0).collect();
        let whole = Waveform::new(&stereo, 48_000);
        let mut fed = Waveform::empty(48_000);
        // Odd-sized pieces, like the decoder's.
        for piece in stereo.chunks(4097) {
            fed.extend(piece);
        }
        fed.finish();
        assert_eq!(whole.levels.len(), fed.levels.len());
        for (a, b) in whole.levels.iter().zip(&fed.levels) {
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b) {
                assert!((x.min - y.min).abs() < 1e-6 && (x.max - y.max).abs() < 1e-6 && (x.ms - y.ms).abs() < 1e-6);
            }
        }
    }

    /// Sound already decoded is taken in a piece at a time (the waveform
    /// isn't held all the while), and comes out the same as all at once.
    #[test]
    fn decoded_sound_is_followed_a_piece_at_a_time() {
        let stereo: Vec<f32> = (0..2 * 48_000 * 3 + 38).map(|i| ((i as f32) * 0.017).sin() * (i % 5) as f32 / 5.0).collect();
        let pcm = media::pcm::Pcm::from_tracks(vec![stereo]);
        // As stored (16-bit), which is what's followed.
        let whole = Waveform::new(&pcm.tracks()[0].to_vec(), 48_000);
        let live = follow_in(pcm, 0, &egui::Context::default(), 4096);
        let t = std::time::Instant::now();
        while !live.done.load(std::sync::atomic::Ordering::Acquire) {
            assert!(t.elapsed() < std::time::Duration::from_secs(5), "never finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let fed = live.wave.lock().unwrap();
        assert_eq!(whole.levels.len(), fed.levels.len());
        for (a, b) in whole.levels.iter().zip(&fed.levels) {
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b) {
                assert!((x.min - y.min).abs() < 1e-6 && (x.max - y.max).abs() < 1e-6 && (x.ms - y.ms).abs() < 1e-6);
            }
        }
        // 3 s in 4096-sample pieces, with no wait between them.
        assert!(t.elapsed() < std::time::Duration::from_secs(1), "took {:?}", t.elapsed());
    }

    #[test]
    fn the_cloud_keeps_a_summary_it_can_draw() {
        assert_eq!(wave_bytes(&[]), vec![1], "no sound");
        let w = wave_bytes(&[[-0.5, 0.5, 0.25], [0.0, 0.0, 0.0], [-1.0, 1.0, 1.0], [0.2, 0.4, 0.09]]);
        assert_eq!(w.len(), 1 + 4 * 3);
        let (lo, hi, rms) = (w[1] as i8, w[2] as i8, w[3]);
        // Half the full scale is 6 dB down: near the top of the height scale.
        assert!(lo < -100 && hi > 100 && lo == -hi, "{lo} {hi}");
        assert!(rms > 200 && rms < 255, "{rms}");
        // Silence is a flat line.
        assert_eq!((w[4], w[5], w[6]), (0, 0, 0));
        // Full scale clips.
        assert_eq!((w[7] as i8, w[8] as i8), (-127, 127));
        // All above zero: from the middle up only.
        assert_eq!(w[10] as i8, 0);
        assert!(w[11] as i8 > 0);
    }

    #[test]
    fn ranges_summarise_exactly() {
        // 1 s at 1 kHz: silence, then a 0.5 tone burst between 0.5 and 0.6 s.
        let rate = 1000;
        let mut stereo = vec![0.0f32; rate * 2];
        for i in 500..600 {
            let v = if i % 2 == 0 { 0.5 } else { -0.5 };
            stereo[i * 2] = v;
            stereo[i * 2 + 1] = v;
        }
        let w = Waveform::new(&stereo, rate as u32);
        let quiet = w.range(0.0, 0.4).unwrap();
        assert_eq!((quiet.min, quiet.max), (0.0, 0.0));
        let loud = w.range(0.52, 0.58).unwrap();
        assert_eq!((loud.min, loud.max), (-0.5, 0.5));
        assert!((loud.ms.sqrt() - 0.5).abs() < 1e-4);
        // The whole second, from a coarse level, still sees the burst.
        let all = w.range(0.0, 1.0).unwrap();
        assert_eq!(all.max, 0.5);
    }
}
