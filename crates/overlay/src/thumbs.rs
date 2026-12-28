//! Small pictures of clips and screenshots, and how long clips are: made on
//! threads of their own, kept on disk between runs.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use egui::{ColorImage, TextureHandle, TextureOptions};

use crate::library::{Item, Kind, Times};

const WIDTH: u32 = 384;

pub struct Thumb {
    pub picture: Option<TextureHandle>,
    pub duration: Option<f64>,
    pub times: Option<Times>,
}

type Key = (PathBuf, std::time::SystemTime);
type Made = (Key, Option<ColorImage>, Option<f64>, Option<Times>);

#[derive(Default)]
struct Wanted {
    list: Mutex<Vec<(Key, Item)>>,
    more: Condvar,
}

pub struct Thumbs {
    ctx: egui::Context,
    wanted: Arc<Wanted>,
    made: Receiver<Made>,
    /// `None`: asked for, not there yet.
    have: HashMap<Key, Option<Thumb>>,
}

impl Thumbs {
    pub fn new(ctx: &egui::Context) -> Self {
        let wanted: Arc<Wanted> = Default::default();
        let (tx, made) = channel();
        for _ in 0..2 {
            let (w, tx, ctx) = (wanted.clone(), tx.clone(), ctx.clone());
            std::thread::Builder::new().name("thumbs".into()).spawn(move || work(&w, &tx, &ctx)).expect("spawn thumbs");
        }
        Self { ctx: ctx.clone(), wanted, made, have: HashMap::new() }
    }

    /// Take in what's been made since.
    pub fn update(&mut self) {
        while let Ok((key, picture, duration, times)) = self.made.try_recv() {
            let picture = picture.map(|p| self.ctx.load_texture("thumb", p, TextureOptions::LINEAR));
            self.have.insert(key, Some(Thumb { picture, duration, times }));
        }
    }

    /// An item's picture, if it's there; it's made if not. The last asked for
    /// comes first: it's what's on screen now.
    pub fn get(&mut self, item: &Item) -> Option<&Thumb> {
        let key = (item.path.clone(), item.modified);
        if !self.have.contains_key(&key) {
            self.have.insert(key.clone(), None);
            self.wanted.list.lock().unwrap().push((key.clone(), item.clone()));
            self.wanted.more.notify_one();
        }
        self.have[&key].as_ref()
    }
}

fn work(w: &Wanted, tx: &Sender<Made>, ctx: &egui::Context) {
    loop {
        let (key, item) = {
            let mut list = w.list.lock().unwrap();
            loop {
                match list.pop() {
                    Some(next) => break next,
                    None => list = w.more.wait(list).unwrap(),
                }
            }
        };
        let duration = (item.kind == Kind::Video).then(|| media::probe(&key.0).ok().map(|i| i.duration)).flatten();
        let picture = picture(&key, item.kind, duration).inspect_err(|e| log::warn!("no picture for a clip: {e:#}")).ok();
        if tx.send((key, picture, duration, duration.and_then(|d| item.times(d)))).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn picture(key: &Key, kind: Kind, duration: Option<f64>) -> anyhow::Result<ColorImage> {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    let cached = crate::config::local_dir().join("thumbs").join(format!("{:016x}.jpg", h.finish()));
    if let Ok(img) = image::open(&cached) {
        return Ok(to_image(&img.to_rgb8()));
    }
    let small = match kind {
        Kind::Image => image::open(&key.0)?.thumbnail(WIDTH, WIDTH).to_rgb8(),
        Kind::Video => {
            // The end's where it happened: that's why it was saved then.
            let f = media::frame_at(&key.0, duration.unwrap_or(0.0) * 0.8, WIDTH)?;
            let rgba = image::RgbaImage::from_raw(f.width, f.height, f.rgba).ok_or_else(|| anyhow::anyhow!("a short frame"))?;
            image::DynamicImage::ImageRgba8(rgba).to_rgb8()
        }
    };
    if let Some(dir) = cached.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = small.save(&cached);
    Ok(to_image(&small))
}

fn to_image(img: &image::RgbImage) -> ColorImage {
    ColorImage::from_rgb([img.width() as usize, img.height() as usize], img)
}

/// A screenshot, whole.
pub fn load_image(path: &Path) -> anyhow::Result<ColorImage> {
    let img = image::open(path)?;
    // As big as graphics cards take.
    let img = if img.width().max(img.height()) > 8192 { img.thumbnail(8192, 8192) } else { img };
    Ok(to_image(&img.to_rgb8()))
}
