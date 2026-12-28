//! HasteClip's library as it is on disk: the clips and screenshots, their
//! moments (kills and markers), and making a new clip out of part of one.
//! Nothing here ever changes an existing clip.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local, NaiveDateTime};
use media::{ClipInfo, Edit, TrackEdit};
use serde_json::{Value, json};

/// HasteClip's hidden folder at the library's top.
const DIR: &str = ".hasteclip";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Image,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: PathBuf,
    pub kind: Kind,
    /// The folder it's in: its game's. Empty when it's loose in the library.
    pub game: String,
    pub title: String,
    pub modified: SystemTime,
    /// The kills HasteClip keeps for it, in seconds before its recording's
    /// end. Not all are in it: a short clip has those of all that was kept.
    kills: Vec<f64>,
}

impl Item {
    pub fn when(&self) -> DateTime<Local> {
        self.modified.into()
    }

    /// How many kills are in it, its times known.
    pub fn kills(&self, times: &Times) -> usize {
        self.kills.iter().filter(|ago| times.kill(**ago).is_some()).count()
    }

    /// How its times go with its recording's.
    pub fn times(&self, duration: f64) -> Option<Times> {
        let folder = self.path.parent()?;
        Some(Times::of(if self.game.is_empty() { folder } else { folder.parent()? }, &self.path, duration))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MarkKind {
    Kill,
    Marker,
}

/// A moment, where it is in the clip.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Mark {
    pub t: f64,
    pub kind: MarkKind,
    pub label: String,
}

/// The library's folder, as HasteClip's settings have it.
pub fn folder() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HASTECLIP_OVERLAY_LIBRARY") {
        return Some(dir.into());
    }
    let settings = Path::new(&std::env::var_os("APPDATA")?).join("hasteclip").join("settings.json");
    let settings: Value = std::fs::read(settings).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    match settings["output_dir"].as_str() {
        Some(dir) if !dir.is_empty() => Some(dir.into()),
        _ => Some(crate::win::videos_folder()?.join("hasteclip")),
    }
}

/// What kind of file the library shows `path` as, if it does.
pub fn kind_of(path: &Path) -> Option<Kind> {
    if path.file_name()?.to_str()?.starts_with('.') {
        return None;
    }
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" | "mkv" | "mov" | "webm" | "avi" => Some(Kind::Video),
        "png" | "jpg" | "jpeg" | "webp" => Some(Kind::Image),
        _ => None,
    }
}

/// Everything in the library, newest first: loose, or one folder deep.
pub fn scan(lib: &Path) -> Vec<Item> {
    let moments = read_moments(lib).unwrap_or_default();
    let mut items = Vec::new();
    let Ok(top) = std::fs::read_dir(lib) else { return items };
    for entry in top.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let game = entry.file_name().to_string_lossy().into_owned();
            if game.starts_with('.') {
                continue;
            }
            for e in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                items.extend(item(lib, &moments, e.path(), &game));
            }
        } else {
            items.extend(item(lib, &moments, path, ""));
        }
    }
    items.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.path.cmp(&a.path)));
    items
}

fn item(lib: &Path, moments: &Value, path: PathBuf, game: &str) -> Option<Item> {
    let kind = kind_of(&path)?;
    let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file())?;
    let kills = moments["clips"][key(lib, &path)?]["kills"].as_array().into_iter().flatten().filter_map(|k| k[0].as_f64()).collect();
    let title = title(path.file_stem()?.to_str()?);
    Some(Item { kind, game: game.to_owned(), title, modified: meta.modified().ok()?, kills, path })
}

/// The one at `path`; outside the library too.
pub fn single(lib: &Path, path: &Path) -> Option<Item> {
    if capture::held::is_held(path) {
        let game = crate::replay::folder(path).to_string_lossy().into_owned();
        return Some(Item { path: path.to_owned(), kind: Kind::Video, game, title: String::new(), modified: SystemTime::now(), kills: Vec::new() });
    }
    let game = path.parent().filter(|d| *d != lib && d.starts_with(lib)).and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(i) = item(lib, &read_moments(lib).unwrap_or_default(), path.to_owned(), &game) {
        return Some(i);
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(Item { path: path.to_owned(), kind: Kind::Video, game, title: String::new(), modified, kills: Vec::new() })
}

/// A clip's title from its file's name, as HasteClip shows it:
/// "clip_2026-10-01_14-51-01 - 3 kills on Mirage" is "3 kills on Mirage".
pub fn title(stem: &str) -> String {
    let Some(rest) = ["clip_", "recording_", "screenshot_"].iter().find_map(|p| stem.strip_prefix(p)) else { return stem.to_owned() };
    let Some(ts) = rest.get(..19).and_then(|ts| NaiveDateTime::parse_from_str(ts, "%Y-%m-%d_%H-%M-%S").ok()) else { return stem.to_owned() };
    let suffix = rest[19..].trim();
    match suffix.strip_prefix("- ") {
        Some(details) => details.to_owned(),
        None => format!("{} {suffix}", ts.format("%H:%M:%S")).trim_end().to_owned(),
    }
}

/// A clip's name in `moments.json`.
fn key(lib: &Path, clip: &Path) -> Option<String> {
    let rel = clip.strip_prefix(lib).ok()?;
    Some(rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

fn moments_path(lib: &Path) -> PathBuf {
    lib.join(DIR).join("moments.json")
}

/// `moments.json`, whole: what isn't known here is kept when it's written.
/// An error if it's there but can't be read: it's not to be written over.
fn read_moments(lib: &Path) -> Result<Value> {
    match std::fs::read(moments_path(lib)) {
        Ok(b) => {
            let v: Value = serde_json::from_slice(&b)?;
            ensure!(v["clips"].is_object(), "moments.json isn't what's expected");
            Ok(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"clips": {}})),
        Err(e) => Err(e.into()),
    }
}

/// Change one clip's moments: read, changed and swapped in at once, so
/// what HasteClip wrote just before isn't lost.
fn change_moments(lib: &Path, clip: &Path, f: impl FnOnce(&mut Value)) -> Result<()> {
    let key = key(lib, clip).context("not in the library")?;
    let mut all = read_moments(lib)?;
    let m = &mut all["clips"][key];
    if !m.is_object() {
        *m = json!({"kills": [], "markers": []});
    }
    f(m);
    let path = moments_path(lib);
    std::fs::create_dir_all(lib.join(DIR))?;
    let tmp = path.with_extension("json.rewind.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&all)?)?;
    std::fs::rename(&tmp, &path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))?;
    Ok(())
}

/// How a clip's own times go with its recording's, which its moments are
/// kept in: the same, unless it was edited.
pub struct Times {
    edit: Option<Edit>,
    recording: f64,
}

impl Times {
    pub fn of(lib: &Path, clip: &Path, duration: f64) -> Self {
        let edited = || {
            let dir = lib.join(DIR).join(id_of(clip)?);
            let edit: Edit = serde_json::from_slice(&std::fs::read(dir.join("edit.json")).ok()?).ok()?;
            let original = std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| p.file_stem().is_some_and(|s| s == "original"))?;
            Some((edit, media::probe(&original).ok()?.duration))
        };
        match edited() {
            Some((edit, recording)) => Self { edit: Some(edit), recording },
            None => Self { edit: None, recording: duration },
        }
    }

    fn to_clip(&self, t: f64) -> Option<f64> {
        self.edit.as_ref().map_or(Some(t), |e| e.to_output(t))
    }

    /// Where a kill `ago` before the recording's end is, if it's in the clip.
    fn kill(&self, ago: f64) -> Option<f64> {
        self.to_clip(self.recording - ago).filter(|t| *t >= 0.0)
    }

    fn to_recording(&self, t: f64) -> f64 {
        self.edit.as_ref().map_or(t, |e| e.to_source(t))
    }
}

/// The clip's moments, in order.
pub fn marks(lib: &Path, clip: &Path, times: &Times) -> Vec<Mark> {
    let all = read_moments(lib).unwrap_or_default();
    let Some(m) = key(lib, clip).map(|k| &all["clips"][k]) else { return Vec::new() };
    // Kills are kept from the recording's end, markers from its start.
    let kills = m["kills"].as_array().into_iter().flatten().filter_map(|k| {
        let t = times.kill(k[0].as_f64()?)?;
        Some(Mark { t, kind: MarkKind::Kill, label: k[1].as_str().unwrap_or_default().to_owned() })
    });
    let markers = m["markers"].as_array().into_iter().flatten().filter_map(|t| {
        Some(Mark { t: times.to_clip(t.as_f64()?)?, kind: MarkKind::Marker, label: String::new() })
    });
    let mut marks: Vec<Mark> = kills.chain(markers).collect();
    marks.sort_by(|a, b| a.t.total_cmp(&b.t));
    marks
}

pub fn add_marker(lib: &Path, clip: &Path, times: &Times, t: f64) -> Result<()> {
    let t = times.to_recording(t);
    change_moments(lib, clip, |m| {
        let mut markers: Vec<f64> = m["markers"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
        markers.push(t);
        markers.sort_by(f64::total_cmp);
        m["markers"] = json!(markers);
    })
}

pub fn remove_marker(lib: &Path, clip: &Path, times: &Times, t: f64) -> Result<()> {
    let t = times.to_recording(t);
    change_moments(lib, clip, |m| {
        if let Some(a) = m["markers"].as_array_mut() {
            a.retain(|x| x.as_f64().is_none_or(|x| (x - t).abs() > 0.02));
        }
    })
}

/// The clip's permanent id, once it's been edited in HasteClip. It names a
/// folder, so only a plain token counts.
fn id_of(clip: &Path) -> Option<String> {
    let comment = capture::mp4meta::read_comment(clip)?;
    media::parse_clip_tag(&comment).id.filter(|id| (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// A free name beside `clip` for a new one cut from it: "… (edit)",
/// "… (edit 2)", as HasteClip's editor names them. `taken`: names of files
/// that are still to come.
pub fn new_name(clip: &Path, taken: &[PathBuf]) -> PathBuf {
    let stem = clip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = clip.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or("mp4".into());
    (1..)
        .map(|n| clip.with_file_name(if n == 1 { format!("{stem} (edit).{ext}") } else { format!("{stem} (edit {n}).{ext}") }))
        .find(|p| !p.exists() && !taken.contains(p))
        .expect("a free name")
}

/// A name for a clip that's new in `dir`, as HasteClip names its own.
pub fn fresh_name(dir: &Path, ext: &str, taken: &[PathBuf]) -> PathBuf {
    let ts = Local::now().format("%Y-%m-%d_%H-%M-%S");
    (1..).map(|n| dir.join(if n == 1 { format!("clip_{ts}.{ext}") } else { format!("clip_{ts}-{n}.{ext}") })).find(|p| !p.exists() && !taken.contains(p)).expect("a free name")
}

/// Write `from..to` seconds of `clip`, its tracks as loud as `tracks` say, to
/// `dest`, a new file.
pub fn cut(clip: &Path, info: &ClipInfo, (from, to): (f64, f64), tracks: &[TrackEdit], dest: &Path, progress: impl Fn(f32)) -> Result<()> {
    if dest == clip {
        bail!("a clip isn't written over itself");
    }
    let mut edit = Edit::new(info);
    edit.start = info.snap(from.max(0.0));
    edit.end = to.min(info.duration);
    edit.tracks = tracks.to_vec();
    ensure!(edit.end - edit.start >= info.frame_duration(), "nothing selected");
    media::render_with_progress(clip, info, &edit, dest, None, progress)
}

/// Give a clip just cut from `from..to` the moments that were there.
pub fn carry_moments(lib: &Path, marks: &[Mark], (from, to): (f64, f64), dest: &Path) -> Result<()> {
    let inside = |k: MarkKind| marks.iter().filter(move |m| m.kind == k && (from..=to).contains(&m.t));
    let kills: Vec<Value> = inside(MarkKind::Kill).map(|m| json!([to - m.t, m.label])).collect();
    let markers: Vec<f64> = inside(MarkKind::Marker).map(|m| m.t - from).collect();
    if kills.is_empty() && markers.is_empty() {
        return Ok(());
    }
    change_moments(lib, dest, |m| {
        m["kills"] = json!(kills);
        m["markers"] = json!(markers);
    })
}

/// Put a clip in the Recycle Bin, with what HasteClip keeps beside it (its
/// original), unless another copy of the clip uses that too.
pub fn delete(lib: &Path, clip: &Path) -> Result<()> {
    let id = id_of(clip);
    trash::delete(clip)?;
    if let Some(id) = id {
        let assets = lib.join(DIR).join(&id);
        if assets.is_dir() && !scan(lib).iter().any(|i| i.kind == Kind::Video && id_of(&i.path).as_deref() == Some(&id)) {
            trash::delete(assets)?;
        }
    }
    Ok(())
}

/// The items by day, in order: a heading and how many follow it.
pub fn by_day(items: &[&Item], today: chrono::NaiveDate) -> Vec<(String, usize)> {
    let mut days: Vec<(chrono::NaiveDate, usize)> = Vec::new();
    for i in items {
        let d = i.when().date_naive();
        match days.last_mut() {
            Some((day, n)) if *day == d => *n += 1,
            _ => days.push((d, 1)),
        }
    }
    days.into_iter().map(|(d, n)| (day_name(d, today), n)).collect()
}

pub fn day_name(d: chrono::NaiveDate, today: chrono::NaiveDate) -> String {
    use crate::lang::tr;
    use chrono::Datelike;
    match (today - d).num_days() {
        0 => return tr("Today").into(),
        1 => return tr("Yesterday").into(),
        _ => {}
    }
    crate::lang::day(d, today.year())
}

/// Files being written still: their size a moment ago.
#[derive(Default)]
pub struct Settling(HashMap<PathBuf, u64>);

impl Settling {
    /// `path` is as big as last time it was asked about, and not empty.
    pub fn settled(&mut self, path: &Path) -> bool {
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        size > 0 && self.0.insert(path.to_owned(), size) == Some(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rewind-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Game")).unwrap();
        d
    }

    #[test]
    fn titles() {
        assert_eq!(title("clip_2026-10-01_14-51-01"), "14:51:01");
        assert_eq!(title("clip_2026-10-01_14-51-01 - 3 kills on Mirage"), "3 kills on Mirage");
        assert_eq!(title("screenshot_2026-10-01_14-51-01 (2)"), "14:51:01 (2)");
        assert_eq!(title("Ace clutch"), "Ace clutch");
        assert_eq!(title("clip_смешное имя, не дата вовсе"), "clip_смешное имя, не дата вовсе");
    }

    #[test]
    fn scans_one_folder_deep_and_skips_hidden() {
        let l = lib("scan");
        std::fs::create_dir_all(l.join(DIR).join("abc")).unwrap();
        for f in ["Game/clip_2026-10-01_14-51-01.mp4", "Game/.partial.mp4", "Game/notes.txt", "loose.png", ".hasteclip/abc/original.mp4"] {
            std::fs::write(l.join(f), b"x").unwrap();
        }
        let mut found: Vec<_> = scan(&l).into_iter().map(|i| (i.game, i.title, i.kind)).collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(found, [("".into(), "loose".into(), Kind::Image), ("Game".into(), "14:51:01".into(), Kind::Video)]);
        std::fs::remove_dir_all(l).unwrap();
    }

    #[test]
    fn moments_round_trip_and_keep_the_rest() {
        let l = lib("moments");
        std::fs::create_dir_all(l.join(DIR)).unwrap();
        let before = json!({"clips": {"Game/a.mp4": {"kills": [[10.0, "Headshot"]], "markers": [5.0], "later": 1}, "Game/b.mp4": {"kills": [], "markers": [1.0]}}, "version": 3});
        std::fs::write(moments_path(&l), before.to_string()).unwrap();
        let clip = l.join("Game").join("a.mp4");
        let times = Times { edit: None, recording: 60.0 };
        assert_eq!(marks(&l, &clip, &times).iter().map(|m| (m.t, m.kind)).collect::<Vec<_>>(), [(5.0, MarkKind::Marker), (50.0, MarkKind::Kill)]);
        add_marker(&l, &clip, &times, 2.0).unwrap();
        remove_marker(&l, &clip, &times, 5.0).unwrap();
        let mut want = before.clone();
        want["clips"]["Game/a.mp4"]["markers"] = json!([2.0]);
        assert_eq!(read_moments(&l).unwrap(), want);
        // A new clip of 40..55 has the kill 5 seconds before its end.
        let new = l.join("Game").join("c.mp4");
        carry_moments(&l, &marks(&l, &clip, &times), (40.0, 55.0), &new).unwrap();
        assert_eq!(read_moments(&l).unwrap()["clips"]["Game/c.mp4"], json!({"kills": [[5.0, "Headshot"]], "markers": []}));
        std::fs::remove_dir_all(l).unwrap();
    }

    #[test]
    fn a_broken_moments_file_is_left_alone() {
        let l = lib("broken");
        std::fs::create_dir_all(l.join(DIR)).unwrap();
        std::fs::write(moments_path(&l), "{oops").unwrap();
        let times = Times { edit: None, recording: 60.0 };
        assert!(add_marker(&l, &l.join("Game").join("a.mp4"), &times, 2.0).is_err());
        assert_eq!(std::fs::read(moments_path(&l)).unwrap(), b"{oops");
        std::fs::remove_dir_all(l).unwrap();
    }

    #[test]
    fn edited_clips_map_their_moments() {
        // 100 s recorded, 20..50 kept: a kill 60 s before the end is 20 s in.
        let info = ClipInfo { duration: 100.0, fps: 60.0, width: 1, height: 1, codec: media::VideoCodec::H264, video_kbps: None, audio: vec![], id: None, bt601: false };
        let edit = Edit { start: 20.0, end: 50.0, ..Edit::new(&info) };
        let times = Times { edit: Some(edit), recording: 100.0 };
        assert_eq!(times.to_clip(40.0), Some(20.0));
        assert_eq!(times.to_clip(10.0), None);
        assert_eq!(times.to_recording(20.0), 40.0);
        let item = Item { path: "a".into(), kind: Kind::Video, game: "".into(), title: "".into(), modified: SystemTime::now(), kills: vec![60.0, 90.0] };
        assert_eq!(item.kills(&times), 1);
        // The last 30 s of a longer buffer: a kill before them isn't in it.
        assert_eq!(item.kills(&Times { edit: None, recording: 70.0 }), 1);
    }

    #[test]
    fn cuts_with_the_tracks_as_loud_as_set() {
        let clip = crate::player::tests::clip("cut-levels");
        let info = media::probe(&clip).unwrap();
        let mut tracks = Edit::new(&info).tracks;
        assert_eq!(tracks.len(), 2);
        // How loud the new clip's mix is, in the first and the last of its two seconds.
        let loud = |name: &str, tracks: &[TrackEdit]| {
            let dest = clip.with_file_name(format!("rewind-cut-{}-{name}.mp4", std::process::id()));
            cut(&clip, &info, (1.0, 3.0), tracks, &dest, |_| {}).unwrap();
            let made = media::probe(&dest).unwrap();
            assert!((made.duration - 2.0).abs() < 0.1 && made.audio.len() == 3, "{} s, {} tracks", made.duration, made.audio.len());
            let s = media::decode_audio(&dest, 0).unwrap();
            std::fs::remove_file(&dest).unwrap();
            let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
            (rms(&s[9600..86400]), rms(&s[105600..182400]))
        };
        tracks[1].muted = true;
        let as_it_was = loud("same", &tracks);
        tracks[0].gain = 0.5;
        let half = loud("half", &tracks);
        tracks[0].points = vec![media::VolumePoint { t: 1.9, db: 0.0 }, media::VolumePoint { t: 2.0, db: media::SILENT_DB }];
        let fades = loud("fades", &tracks);
        assert!(as_it_was.0 > 0.02, "{as_it_was:?}");
        assert!((half.0 / as_it_was.0 - 0.5).abs() < 0.05, "{half:?} {as_it_was:?}");
        assert!(fades.0 > half.0 && fades.1 < as_it_was.1 * 0.02, "{fades:?}");
        std::fs::remove_file(clip).unwrap();
    }

    #[test]
    fn new_names_are_free() {
        let l = lib("names");
        let clip = l.join("Game").join("a.mp4");
        assert_eq!(new_name(&clip, &[]), l.join("Game").join("a (edit).mp4"));
        std::fs::write(l.join("Game").join("a (edit).mp4"), b"x").unwrap();
        assert_eq!(new_name(&clip, &[]), l.join("Game").join("a (edit 2).mp4"));
        assert_eq!(new_name(&clip, &[l.join("Game").join("a (edit 2).mp4")]), l.join("Game").join("a (edit 3).mp4"));
        std::fs::remove_dir_all(l).unwrap();
    }
}
