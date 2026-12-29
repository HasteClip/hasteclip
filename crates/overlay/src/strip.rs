//! What a clip's timeline is made of, as in HasteClip: a strip of its
//! pictures, and the shape of its sound.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use capture::decode::Decoder;
use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, ColorImage, Painter, Pos2, Rect, TextureHandle, TextureOptions, pos2};
use media::ClipInfo;
use media::pcm::{BLOCK, Pcm};

use crate::theme;

/// Pictures to a clip, more to a long one: a power of two, so that every
/// second one, every fourth and so on are as evenly spread.
fn cells_for(duration: f64) -> usize {
    if duration > 90.0 { 64 } else { 32 }
}
const WIDTH: u32 = 160;

/// Pictures all along a clip, decoded one after another on a thread of their
/// own.
pub struct Film {
    cells: Arc<Mutex<Vec<Option<TextureHandle>>>>,
    aspect: f32,
    gone: Arc<AtomicBool>,
}

impl Film {
    pub fn new(ctx: &egui::Context, path: &Path, info: &ClipInfo) -> Self {
        let aspect = info.width as f32 / info.height.max(1) as f32;
        let count = cells_for(info.duration);
        let cells = Arc::new(Mutex::new(vec![None; count]));
        let gone = Arc::new(AtomicBool::new(false));
        let (c, g, ctx, path, info) = (cells.clone(), gone.clone(), ctx.clone(), path.to_owned(), info.clone());
        let work = move || -> anyhow::Result<()> {
            let mut dec = Decoder::open(&path, WIDTH, None)?;
            dec.set_fps(info.fps);
            for k in order(count) {
                if g.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let t = (k as f64 + 0.5) / count as f64 * info.duration;
                if let Some(pic) = dec.frame(info.frame_index(t))? {
                    let img = ColorImage::from_rgba_premultiplied([pic.width as usize, pic.height as usize], &pic.rgba);
                    c.lock().unwrap()[k] = Some(ctx.load_texture("film", img, TextureOptions::LINEAR));
                    ctx.request_repaint();
                }
            }
            Ok(())
        };
        std::thread::Builder::new()
            .name("film".into())
            .spawn(move || {
                if let Err(e) = work() {
                    log::warn!("no strip of pictures: {e:#}");
                }
            })
            .expect("spawn film");
        Self { cells, aspect, gone }
    }

    /// Draw `from..to` (shares of the clip) into `lane`.
    pub fn paint(&self, p: &Painter, lane: Rect, from: f64, to: f64) {
        let p = p.with_clip_rect(lane.intersect(p.clip_rect()));
        let cells = self.cells.lock().unwrap();
        let count = cells.len();
        let x = |at: f64| lane.left() + ((at - from) / (to - from)) as f32 * lane.width();
        let wide = lane.height() * self.aspect;
        let slot = lane.width() / ((to - from) * count as f64) as f32;
        let mut step = 1;
        while step < count && step as f32 * slot < wide * 0.7 {
            step *= 2;
        }
        for k in (0..count).step_by(step) {
            let cell = Rect::from_x_y_ranges(x(k as f64 / count as f64)..=x((k + step) as f64 / count as f64), lane.y_range());
            // The one from the middle of what it stands for.
            let Some(t) = cells[k + step / 2].as_ref().or(cells[k].as_ref()).filter(|_| cell.intersects(lane)) else { continue };
            // Zoomed in it's as wide as several: the same again.
            let n = (cell.width() / wide).round().max(1.0);
            for i in 0..n as usize {
                let w = cell.width() / n;
                theme::cover(&p, t, Rect::from_min_size(pos2(cell.left() + i as f32 * w, cell.top()), egui::vec2(w, cell.height())), 0.0, Color32::WHITE);
            }
        }
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Relaxed);
    }
}

/// Far apart ones first: the strip's full early, and then gets finer.
fn order(count: usize) -> Vec<usize> {
    let mut all: Vec<usize> = (0..count).collect();
    all.sort_by_key(|k| std::cmp::Reverse(if *k == 0 { u32::MAX } else { k.trailing_zeros() }));
    all
}

/// How loud a stretch is: its peak and its mean, `None` till it's decoded.
type Column = Option<(f32, f32)>;

/// The shape of one of a clip's tracks, filled in as that's decoded.
pub struct Wave {
    columns: Arc<Mutex<Vec<Column>>>,
}

impl Wave {
    pub fn new(ctx: &egui::Context, pcm: &Arc<Pcm>, track: usize, duration: f64) -> Self {
        let n = (duration * 100.0).ceil().clamp(1.0, 40000.0) as usize;
        let columns = Arc::new(Mutex::new(vec![None; n]));
        // Not kept: decoding stops when the player's gone.
        let (cols, pcm, ctx) = (columns.clone(), Arc::downgrade(pcm), ctx.clone());
        std::thread::Builder::new()
            .name("wave".into())
            .spawn(move || {
                let per = duration * media::PREVIEW_RATE as f64 / n as f64;
                let mut left: Vec<usize> = (0..n).collect();
                while let Some(pcm) = pcm.upgrade() {
                    let last = pcm.is_done();
                    let made: Vec<(usize, Column)> = left.iter().map(|&i| (i, column(&pcm, track, (i as f64 * per) as usize, ((i + 1) as f64 * per) as usize))).filter(|(_, c)| c.is_some()).collect();
                    drop(pcm);
                    if !made.is_empty() {
                        let mut all = cols.lock().unwrap();
                        for (i, c) in made {
                            all[i] = c;
                        }
                        left.retain(|i| all[*i].is_none());
                        ctx.request_repaint();
                    }
                    if last || left.is_empty() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(80));
                }
            })
            .expect("spawn wave");
        Self { columns }
    }

    /// Draw `from..to` (shares of the clip) into `lane`, as loud as `gain`
    /// makes it there.
    pub fn paint(&self, p: &Painter, lane: Rect, from: f64, to: f64, color: Color32, gain: impl Fn(f64) -> f32) {
        let cols = self.columns.lock().unwrap();
        let px = 1.0 / p.pixels_per_point();
        let n = (lane.width() / px).ceil() as usize;
        let (mid, half) = (lane.center().y, lane.height() / 2.0 - 1.0);
        let (mut peaks, mut body) = (Mesh::default(), Mesh::default());
        for i in 0..=n {
            let at = |i: usize| from + (to - from) * i as f64 / n as f64;
            if !(0.0..1.0).contains(&at(i)) {
                continue;
            }
            let (a, b) = ((at(i) * cols.len() as f64) as usize, (at(i + 1) * cols.len() as f64).ceil() as usize);
            let b = b.clamp(a + 1, cols.len().max(a + 1));
            let part = cols.get(a..b).unwrap_or_default();
            // Not decoded yet isn't silence.
            if part.iter().all(Option::is_none) {
                continue;
            }
            let (peak, mean) = part.iter().flatten().fold((0f32, 0f32), |m, c| (m.0.max(c.0), m.1.max(c.1)));
            let x = lane.left() + i as f32 * px;
            let g = gain(at(i));
            let (peak, mean) = ((peak * g).min(1.0), (mean * g).min(1.0));
            // At least a hairline: silence is a track too.
            strip(&mut peaks, x, mid, (height(peak) * half).max(0.5), color.gamma_multiply(0.55), px);
            strip(&mut body, x, mid, height(mean) * half, color, px);
        }
        p.add(peaks);
        p.add(body);
    }
}

fn column(pcm: &Pcm, track: usize, from: usize, to: usize) -> Column {
    let to = to.max(from + 1);
    let t = pcm.tracks().get(track)?;
    let ready = t.end().is_some_and(|e| from >= e) || (from / BLOCK..=(to - 1) / BLOCK).all(|b| t.has_block(b) || t.end().is_some_and(|e| b * BLOCK >= e));
    if !ready {
        return None;
    }
    let (mut peak, mut sum, mut n) = (0f32, 0f32, 0f32);
    for i in (from..to).step_by(4) {
        let (l, r) = t.frame(i).unwrap_or_default();
        peak = peak.max(l.abs()).max(r.abs());
        sum += (l * l + r * r) / 2.0;
        n += 1.0;
    }
    Some((peak.min(1.0), (sum / n).sqrt().min(1.0)))
}

/// How high a sound's drawn, 0 to 1: by its decibels, down to −54.
fn height(v: f32) -> f32 {
    ((20.0 * v.max(1e-9).log10() + 54.0) / 54.0).clamp(0.0, 1.0)
}

/// Add a column to a shape `r` high both ways from `mid`, soft at its edges.
fn strip(m: &mut Mesh, x: f32, mid: f32, r: f32, color: Color32, soft: f32) {
    let i = m.vertices.len() as u32;
    for (y, c) in [(mid - r - soft, Color32::TRANSPARENT), (mid - r, color), (mid + r, color), (mid + r + soft, Color32::TRANSPARENT)] {
        m.vertices.push(Vertex { pos: Pos2::new(x, y), uv: WHITE_UV, color: c });
    }
    if i >= 4 {
        for k in 0..3 {
            let (a, b) = (i - 4 + k, i + k);
            m.add_triangle(a, a + 1, b);
            m.add_triangle(a + 1, b + 1, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn film_fills_in_evenly() {
        assert_eq!(order(32)[..4], [0, 16, 8, 24]);
        assert_eq!(order(64).len(), 64);
    }

    #[test]
    fn sound_has_a_shape() {
        // Half a second of a loud tone, then silence.
        let tone: Vec<f32> = (0..96000).map(|i| if i < 48000 { ((i / 2) as f32 * 0.06).sin() * 0.5 } else { 0.0 }).collect();
        let pcm = Pcm::from_tracks(vec![tone]);
        let (peak, mean) = column(&pcm, 0, 0, 480).unwrap();
        assert!((peak - 0.5).abs() < 0.01 && (mean - 0.354).abs() < 0.02, "{peak} {mean}");
        assert_eq!(column(&pcm, 0, 30000, 30480), Some((0.0, 0.0)));
        // Past its end there's nothing, and that's known.
        assert_eq!(column(&pcm, 0, 60000, 60480), Some((0.0, 0.0)));
        assert_eq!((height(1.0), height(0.0)), (1.0, 0.0));
    }
}
