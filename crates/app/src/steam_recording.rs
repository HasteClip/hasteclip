//! Steam's own game recording, for "Pause while Steam records" (#94): while
//! Steam records a game (Steam → Settings → Game Recording), clipping stops,
//! so the game isn't captured twice, and it starts again when Steam is done,
//! if it was clipping.
//!
//! Steam can't be asked whether it's recording, so it's read from what it
//! writes, the same on Windows, macOS and Linux. Each recording goes into a
//! folder of its own in the recording folder's `video`:
//! `bg_<game>_<date>_<time>` in the background, `fg_…` when started by hand.
//! Steam writes it as it goes, a piece every few seconds
//! (`chunk-stream0-00001.m4s`, `-00002`, …; the names are in Steam's
//! `video64.dll`, which writes them as ffmpeg's DASH does). So a folder that
//! keeps getting new pieces is being recorded into, and one that stops
//! getting them isn't. Only new pieces count: Steam also writes to a
//! recording's folder as it ends, trims its oldest pieces and deletes it.
//!
//! A look every two seconds, while the setting is on, reads each folder's
//! time; only one that changed is looked into, for the next piece's name
//! (listed once, the first time).
//!
//! The recording folder is Steam's setting (`localconfig.vdf`,
//! GameRecording → BackgroundRecordPath), else
//! `userdata/<account>/gamerecordings`, for each account on this computer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How often Steam's folders are looked at.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How long a recording can go without a new piece and still be going, at
/// least (three of its gaps between pieces, when that's longer)…
const QUIET: Duration = Duration::from_secs(20);
/// …and at most.
const MOST_QUIET: Duration = Duration::from_secs(60);
/// Where pieces are named otherwise: changes at most this far apart are a
/// recording.
const CLOSE: Duration = Duration::from_secs(60);
/// How often Steam's settings (where it records to, and when) are read again.
const REREAD: Duration = Duration::from_secs(30);

/// What Steam's Game Recording is set to (for the account that was signed in
/// last), as Steam's settings say: 0 never, 1 always, 2 by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// No Steam here.
    NoSteam,
    Off,
    /// Records the whole time a game is open.
    Background,
    /// Records when it's started (its shortcut, or the overlay).
    Manual,
}

/// Steam's recording now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    /// Its game's name, where it's known (an installed Steam game's).
    pub game: Option<String>,
}

/// Looks whether Steam is recording a game, on a thread of its own, while
/// it's asked to.
#[derive(Clone)]
pub struct Watcher {
    state: Arc<Mutex<State>>,
    /// What looking keeps, held for a whole look (so two never run at once,
    /// and the state above is never held while files are read).
    looks: Arc<Mutex<Looks>>,
}

#[derive(Default)]
struct State {
    /// Looking (the setting is on).
    on: bool,
    /// Turned on or off since the last look: it starts over.
    reset: bool,
    /// The folder being recorded into now, and what it's of.
    now: Option<(PathBuf, Recording)>,
    mode: Option<Mode>,
    /// When the settings page last asked what Steam is set to.
    asked_at: Option<Instant>,
}

#[derive(Default)]
struct Looks {
    folders: Folders,
    /// Steam's recording folders, as last read, and when.
    roots: Vec<PathBuf>,
    read_at: Option<Instant>,
}

impl Watcher {
    pub fn new() -> Self {
        let w = Self { state: Default::default(), looks: Default::default() };
        let t = w.clone();
        std::thread::Builder::new()
            .name("steam recording".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(LOOK_EVERY);
                    t.look();
                }
            })
            .expect("spawn steam recording thread");
        w
    }

    /// Look, or stop looking (then nothing is recording, as far as this
    /// knows). Turned on again, it starts over.
    pub fn watch(&self, on: bool) {
        let mut s = self.state.lock().unwrap();
        if s.on != on {
            s.on = on;
            s.reset = true;
            s.now = None;
        }
    }

    /// What Steam is recording now, if it is (and this is looking).
    pub fn recording(&self) -> Option<Recording> {
        self.state.lock().unwrap().now.as_ref().map(|(_, r)| r.clone())
    }

    /// What Steam's Game Recording is set to, once it's been read (and
    /// read again while it's asked for).
    pub fn mode(&self) -> Option<Mode> {
        let mut s = self.state.lock().unwrap();
        s.asked_at = Some(Instant::now());
        s.mode
    }

    /// One look: Steam's settings again when they're due, then its
    /// recordings' folders (while on). Also at launch, on the app's thread,
    /// before clipping starts by itself.
    pub fn look(&self) {
        let mut looks = self.looks.lock().unwrap();
        let (on, asked) = {
            let mut s = self.state.lock().unwrap();
            if std::mem::take(&mut s.reset) {
                looks.folders = Folders::default();
            }
            (s.on, s.asked_at.is_some_and(|t| t.elapsed() < REREAD))
        };
        if (on || asked) && looks.read_at.is_none_or(|t| t.elapsed() >= REREAD) {
            let (roots, mode) = read_steam();
            if looks.roots != roots {
                // Another folder (moved in Steam's settings): what's in it
                // was there before, not made as a recording started.
                looks.folders = Folders::default();
                looks.roots = roots;
            }
            looks.read_at = Some(Instant::now());
            self.state.lock().unwrap().mode = Some(mode);
        }
        if !on {
            return;
        }
        let found = list_folders(&looks.roots);
        let now = Instant::now();
        looks.folders.update(found, now, SystemTime::now(), newest_piece);
        let live = looks.folders.recording(now).map(Path::to_path_buf);
        drop(looks);
        let was = self.state.lock().unwrap().now.as_ref().map(|(d, _)| d.clone());
        let next = match live {
            None => {
                if let Some(dir) = was {
                    crate::logfile::tell(&format!("Steam stopped recording into {}", dir.display()));
                }
                None
            }
            Some(dir) if was.as_ref() == Some(&dir) => return,
            Some(dir) => {
                // Its game's name, once per recording.
                let app_id = game_id(&dir);
                let game = app_id.as_ref().and_then(|id| crate::import_apps::steam_game_names().remove(id));
                crate::logfile::tell(&format!("Steam is recording {} into {}", game.as_deref().or(app_id.as_deref()).unwrap_or("a game"), dir.display()));
                Some((dir, Recording { game }))
            }
        };
        let mut s = self.state.lock().unwrap();
        if s.on && !s.reset {
            s.now = next;
        }
    }
}

/// Steam's recording folders, and what its Game Recording is set to.
fn read_steam() -> (Vec<PathBuf>, Mode) {
    let Some(steam) = crate::game_events::steam_dir() else { return (Vec::new(), Mode::NoSteam) };
    // The account signed in last: its settings were written last.
    let newest = std::fs::read_dir(steam.join("userdata"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|u| u.path().join("config").join("localconfig.vdf"))
        .filter_map(|f| Some((std::fs::metadata(&f).ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t);
    let mode = newest.and_then(|(_, f)| std::fs::read_to_string(f).ok()).map_or(Mode::Off, |text| mode_of(&text));
    (crate::import_apps::steam_folders(), mode)
}

/// What an account's `localconfig.vdf` sets Game Recording to (never set:
/// off, as Steam starts).
fn mode_of(localconfig: &str) -> Mode {
    match crate::import_apps::vdf_value(localconfig, "BackgroundRecordMode").as_deref() {
        Some("1") => Mode::Background,
        Some("2") => Mode::Manual,
        _ => Mode::Off,
    }
}

/// The recordings' folders in Steam's recording folders, each with its last
/// write: the folder's own time (read from the folder itself: on Windows, a
/// listing's copy of a folder's time can lag), or its list of pieces'
/// (`session.mpd`) when that's later.
fn list_folders(roots: &[PathBuf]) -> Vec<(PathBuf, SystemTime)> {
    let mut out = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root.join("video")) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            let Ok(mut written) = meta.modified() else { continue };
            if !meta.is_dir() {
                continue;
            }
            if let Ok(list) = std::fs::metadata(path.join("session.mpd")).and_then(|m| m.modified()) {
                written = written.max(list);
            }
            out.push((path, written));
        }
    }
    out
}

/// A piece of a recording, `chunk-stream<stream>-<number>.m4s`: its stream
/// and number (`None`: not a finished piece).
fn piece_of(name: &str) -> Option<(u32, u64)> {
    let (stream, number) = name.strip_prefix("chunk-stream")?.strip_suffix(".m4s")?.split_once('-')?;
    Some((stream.parse().ok()?, number.parse().ok()?))
}

/// A recording folder's newest piece: from the one known before, by the
/// names that come after it, or else from a listing (`None`: it has none
/// named as Steam names them).
fn newest_piece(dir: &Path, known: Option<(u32, u64)>) -> Option<(u32, u64)> {
    if let Some((stream, mut n)) = known {
        // Two seconds' worth since the last look, a few more after a pause.
        for _ in 0..64 {
            if !dir.join(format!("chunk-stream{stream}-{:05}.m4s", n + 1)).is_file() {
                return Some((stream, n));
            }
            n += 1;
        }
    }
    std::fs::read_dir(dir).ok()?.flatten().filter_map(|e| piece_of(&e.file_name().to_string_lossy())).max_by_key(|(_, n)| *n)
}

/// The game a recording's folder is of: `bg_<appid>_<date>_<time>` (or
/// `fg_…`).
fn game_id(folder: &Path) -> Option<String> {
    let name = folder.file_name()?.to_str()?;
    let id = name.split('_').nth(1)?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_owned())
}

/// Steam's recordings' folders as last seen, to tell which one is being
/// recorded into.
#[derive(Debug, Default)]
struct Folders {
    /// A look has been taken: a folder there at the first look is judged by
    /// its time, one that turns up later was made as a recording started.
    looked: bool,
    seen: HashMap<PathBuf, Seen>,
}

#[derive(Debug)]
struct Seen {
    /// Its last write as last seen.
    written: SystemTime,
    /// Its newest piece, once it's been looked into: `None` before, or when
    /// none is named as Steam names them (then any change counts as one).
    newest: Option<(u32, u64)>,
    /// It's been looked into: a folder from before is only looked into once
    /// it changes (there can be many, and big), and what it holds then was
    /// there before.
    read: bool,
    /// When its last two new pieces were seen, the newest last.
    pieces: [Option<Instant>; 2],
    /// Made as a recording started (or written just before the first look):
    /// recorded into until it goes quiet, before it gets a piece.
    new: bool,
}

impl Seen {
    fn live(&self, now: Instant) -> bool {
        let Some(last) = self.pieces[1] else { return false };
        let gap = self.pieces[0].map(|prev| last.saturating_duration_since(prev));
        let quiet = gap.map_or(QUIET, |g| (g * 3).clamp(QUIET, MOST_QUIET));
        // A new piece is only written while recording; a change, where the
        // pieces are named otherwise, only counts with another close by.
        now.saturating_duration_since(last) <= quiet && (self.new || self.newest.is_some() || gap.is_some_and(|g| g <= CLOSE))
    }

    /// Changed since the last look: whether it got a piece. `newest`: its
    /// newest piece now (looked into).
    fn changed(&mut self, newest: Option<(u32, u64)>, now: Instant) {
        let grew = match (self.newest, newest) {
            (Some((_, before)), Some((_, n))) => n > before,
            // Its first pieces, or what was there before it was read.
            (None, Some(_)) => self.read,
            // Its pieces deleted.
            (Some(_), None) => false,
            // Pieces named otherwise: any change.
            (None, None) => self.read,
        };
        self.newest = newest;
        self.read = true;
        if grew {
            self.pieces = [self.pieces[1], Some(now)];
            self.new = false;
        }
    }
}

impl Folders {
    /// Take in a look: each recording's folder with its last write. `wall`:
    /// the time now, for those already there at the first look. `newest`
    /// finds a folder's newest piece from the one known before.
    fn update(&mut self, found: Vec<(PathBuf, SystemTime)>, now: Instant, wall: SystemTime, mut newest: impl FnMut(&Path, Option<(u32, u64)>) -> Option<(u32, u64)>) {
        let first = !std::mem::replace(&mut self.looked, true);
        let mut seen = HashMap::with_capacity(found.len());
        for (path, written) in found {
            let s = match self.seen.remove(&path) {
                Some(mut s) => {
                    if s.written != written {
                        s.written = written;
                        let n = newest(&path, s.newest);
                        s.changed(n, now);
                    }
                    s
                }
                None => {
                    // Made since the last look, or written just before the
                    // first (or the clocks disagree): being recorded into.
                    let recent = !first || wall.duration_since(written).map_or(true, |ago| ago <= QUIET);
                    let n = if recent { newest(&path, None) } else { None };
                    Seen { written, newest: n, read: recent, pieces: [None, recent.then_some(now)], new: recent }
                }
            };
            seen.insert(path, s);
        }
        self.seen = seen;
    }

    /// The folder being recorded into now, if one is (the one that got a
    /// piece last).
    fn recording(&self, now: Instant) -> Option<&Path> {
        self.seen.iter().filter(|(_, s)| s.live(now)).max_by_key(|(_, s)| s.pieces[1]).map(|(p, _)| p.as_path())
    }
}

/// What the app should do now.
#[derive(Debug, PartialEq, Eq)]
pub enum Do {
    Nothing,
    /// Stop clipping: Steam started recording.
    Pause,
    /// Start clipping again: Steam is done, or the setting was turned off.
    Resume,
}

/// Clipping, as Steam's recordings come and go: clipping that runs as one
/// starts is stopped, and started again as it ends. Started by hand
/// meanwhile, it's yours: it goes on, and is only stopped at Steam's next
/// recording. Recording and going live are never stopped.
#[derive(Debug, Default)]
pub struct Pause {
    /// Clipping was stopped for Steam's recording, to start again after it.
    paused: bool,
    /// Steam's recording now has been seen to (clipping paused for it, or
    /// nothing to pause).
    met: bool,
}

impl Pause {
    /// What to do now. `on`: the setting is on (and can work); `steam`:
    /// Steam is recording; `clipping`: clipping runs; `can_stop`: clipping
    /// can be stopped now (not while a clip is being saved from it).
    pub fn step(&mut self, on: bool, steam: bool, clipping: bool, can_stop: bool) -> Do {
        if !on {
            // Turned off: clipping paused for Steam starts again.
            let paused = std::mem::take(self).paused;
            return if paused && !clipping { Do::Resume } else { Do::Nothing };
        }
        if !steam {
            self.met = false;
            return if std::mem::take(&mut self.paused) && !clipping { Do::Resume } else { Do::Nothing };
        }
        if self.paused {
            // Started by hand meanwhile: it's yours.
            if clipping {
                self.paused = false;
            }
            return Do::Nothing;
        }
        if self.met || (clipping && !can_stop) {
            return Do::Nothing;
        }
        self.met = true;
        if clipping {
            self.paused = true;
            return Do::Pause;
        }
        Do::Nothing
    }

    /// At launch, with Steam recording: clipping that would start now waits
    /// until Steam is done.
    pub fn wait(&mut self) {
        self.paused = true;
        self.met = true;
    }

    /// Clipping is stopped for Steam's recording.
    pub fn paused(&self) -> bool {
        self.paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BG: &str = "bg_730_20261201_120000";
    const OLD: &str = "bg_570_20261130_200000";

    /// Steam's folders, made up: each one's last write and newest piece,
    /// looked at as `Folders` would, on a made-up clock.
    struct Run {
        f: Folders,
        now: Instant,
        wall: SystemTime,
        folders: HashMap<&'static str, (SystemTime, Option<u64>)>,
    }

    impl Run {
        /// Steam's folders at the first look: each written `ago` seconds
        /// before, with this many pieces.
        fn new(there: &[(&'static str, u64, Option<u64>)]) -> Self {
            let wall = SystemTime::now();
            let folders = there.iter().map(|(name, ago, pieces)| (*name, (wall - Duration::from_secs(*ago), *pieces))).collect();
            let mut r = Self { f: Folders::default(), now: Instant::now(), wall, folders };
            r.look();
            r
        }

        fn look(&mut self) {
            let found = self.folders.iter().map(|(n, (t, _))| (PathBuf::from(n), *t)).collect();
            let folders = &self.folders;
            self.f.update(found, self.now, self.wall, |p, _| folders[p.to_str().unwrap()].1.map(|n| (0, n)));
        }

        /// What's recorded into, `secs` later, at a look.
        fn at(&mut self, secs: u64) -> Option<String> {
            self.now += Duration::from_secs(secs);
            self.wall += Duration::from_secs(secs);
            self.look();
            self.f.recording(self.now).map(|p| p.to_string_lossy().into_owned())
        }

        /// `name` written to (made, if it's new) just now, its newest piece
        /// now `pieces`.
        fn write(&mut self, name: &'static str, pieces: Option<u64>) {
            self.folders.insert(name, (self.wall, pieces));
        }

        /// `name` getting a piece every `every` seconds for `secs`, looked
        /// at every two: whether it was seen recording at each look.
        fn record(&mut self, name: &'static str, every: u64, secs: u64) -> Vec<bool> {
            (1..=secs / 2)
                .map(|i| {
                    if (i * 2) % every == 0 {
                        let n = self.folders.get(name).and_then(|f| f.1).unwrap_or(0);
                        self.wall += Duration::from_millis(1);
                        self.write(name, Some(n + 1));
                    }
                    self.at(2).as_deref() == Some(name)
                })
                .collect()
        }
    }

    #[test]
    fn a_recording_is_a_folder_that_keeps_getting_pieces() {
        let mut r = Run::new(&[]);
        // Steam makes its folder as it starts recording: at once.
        r.write(BG, None);
        assert_eq!(r.at(2).as_deref(), Some(BG));
        // A piece every 4 seconds.
        assert!(r.record(BG, 4, 60).iter().all(|on| *on));
        // Stopped: going for a while yet, then not.
        assert_eq!(r.at(2).as_deref(), Some(BG));
        assert_eq!(r.at(QUIET.as_secs() - 4).as_deref(), Some(BG));
        assert_eq!(r.at(4), None);
        // Its list written once more as it ends, its oldest pieces trimmed:
        // no new piece.
        let n = r.folders[BG].1;
        r.write(BG, n);
        assert_eq!(r.at(2), None);
        r.write(BG, n);
        assert_eq!(r.at(2), None);
    }

    #[test]
    fn old_recordings_changing_arent_recording() {
        let mut r = Run::new(&[(BG, 3600, Some(1200)), (OLD, 86_400, Some(900))]);
        assert_eq!(r.at(2), None);
        // Trimmed, then deleted piece by piece: written to, no new piece.
        r.write(BG, Some(1200));
        assert_eq!(r.at(2), None);
        for _ in 0..5 {
            r.write(OLD, Some(900));
            assert_eq!(r.at(2), None);
        }
        r.write(OLD, None);
        assert_eq!(r.at(2), None);
    }

    #[test]
    fn being_recorded_into_at_the_first_look() {
        // Written just now: Steam is recording as the app opens.
        let mut r = Run::new(&[(BG, 1, Some(40))]);
        assert_eq!(r.f.recording(r.now).map(|p| p.to_string_lossy().into_owned()).as_deref(), Some(BG));
        assert!(r.record(BG, 4, 20).iter().all(|on| *on));
        // Written a while before: done.
        let mut r = Run::new(&[(BG, 600, Some(40))]);
        assert_eq!(r.at(2), None);
        // Then written once, with what was there: still done.
        r.write(BG, Some(40));
        assert_eq!(r.at(2), None);
    }

    #[test]
    fn an_old_folder_recorded_into_again() {
        let mut r = Run::new(&[(BG, 600, Some(40))]);
        // Its first change is read as it was; the pieces after it count.
        let seen = r.record(BG, 2, 10);
        assert_eq!(seen, [false, true, true, true, true]);
    }

    #[test]
    fn slow_pieces_wait_longer() {
        let mut r = Run::new(&[]);
        r.write(BG, None);
        r.at(2);
        // A piece every 12 seconds: never taken as stopped between them.
        assert!(r.record(BG, 12, 120).iter().all(|on| *on));
        // Three gaps after the last one, it's done.
        assert_eq!(r.at(34).as_deref(), Some(BG));
        assert_eq!(r.at(4), None);
    }

    #[test]
    fn pieces_named_otherwise_count_any_change() {
        let mut r = Run::new(&[]);
        r.write(BG, None);
        r.at(2);
        for _ in 0..10 {
            r.wall += Duration::from_millis(1);
            r.write(BG, None);
            assert_eq!(r.at(2).as_deref(), Some(BG));
        }
    }

    #[test]
    fn the_game_switched_to_is_the_one_recording() {
        let mut r = Run::new(&[]);
        r.write(BG, None);
        r.at(2);
        r.record(BG, 4, 12);
        let other = "bg_570_20261201_121000";
        r.write(other, None);
        assert_eq!(r.at(2).as_deref(), Some(other));
        assert!(r.record(other, 4, 12).iter().all(|on| *on));
    }

    #[test]
    fn games_pieces_and_modes() {
        assert_eq!(game_id(Path::new(BG)).as_deref(), Some("730"));
        assert_eq!(game_id(Path::new("fg_322170_20261201_120000")).as_deref(), Some("322170"));
        assert_eq!(game_id(Path::new("something")), None);
        assert_eq!(piece_of("chunk-stream0-00042.m4s"), Some((0, 42)));
        assert_eq!(piece_of("chunk-stream1-123456.m4s"), Some((1, 123_456)));
        assert_eq!(piece_of("chunk-stream0-00043.m4s.tmp"), None);
        assert_eq!(piece_of("init-stream0.m4s"), None);
        assert_eq!(piece_of("session.mpd"), None);
        let vdf = |mode: &str| format!("\"UserLocalConfigStore\"\n{{\n\t\"GameRecording\"\n\t{{\n\t\t\"BackgroundRecordMode\"\t\t\"{mode}\"\n\t}}\n}}\n");
        assert_eq!(mode_of(&vdf("0")), Mode::Off);
        assert_eq!(mode_of(&vdf("1")), Mode::Background);
        assert_eq!(mode_of(&vdf("2")), Mode::Manual);
        assert_eq!(mode_of("\"UserLocalConfigStore\"\n{\n}\n"), Mode::Off);
    }

    #[test]
    fn reads_the_folders_and_pieces() {
        let root = std::env::temp_dir().join(format!("hc-steam-rec-{}", std::process::id()));
        let video = root.join("video");
        let dir = video.join(BG);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["session.mpd", "init-stream0.m4s", "init-stream1.m4s"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        std::fs::write(video.join("stray.txt"), "").unwrap();
        let found = list_folders(std::slice::from_ref(&root));
        let list = std::fs::metadata(dir.join("session.mpd")).unwrap().modified().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, dir);
        assert!(found[0].1 >= list);
        assert!(list_folders(&[root.join("missing")]).is_empty());

        // No pieces yet; then three, listed; then one more, found by its name.
        assert_eq!(newest_piece(&dir, None), None);
        for n in 1..=3 {
            for s in 0..2 {
                std::fs::write(dir.join(format!("chunk-stream{s}-{n:05}.m4s")), "").unwrap();
            }
        }
        assert_eq!(newest_piece(&dir, None).map(|(_, n)| n), Some(3));
        std::fs::write(dir.join("chunk-stream0-00004.m4s"), "").unwrap();
        std::fs::write(dir.join("chunk-stream0-00005.m4s.tmp"), "").unwrap();
        assert_eq!(newest_piece(&dir, Some((0, 3))), Some((0, 4)));
        // The oldest trimmed: still the same newest.
        std::fs::remove_file(dir.join("chunk-stream0-00001.m4s")).unwrap();
        assert_eq!(newest_piece(&dir, Some((0, 4))), Some((0, 4)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `Pause` and what the app would do between its steps.
    struct App {
        p: Pause,
        clipping: bool,
    }

    impl App {
        fn new(clipping: bool) -> Self {
            Self { p: Pause::default(), clipping }
        }

        fn step(&mut self, on: bool, steam: bool) -> Do {
            let d = self.p.step(on, steam, self.clipping, true);
            match d {
                Do::Pause => self.clipping = false,
                Do::Resume => self.clipping = true,
                Do::Nothing => {}
            }
            d
        }
    }

    #[test]
    fn clipping_waits_while_steam_records() {
        let mut a = App::new(true);
        assert_eq!(a.step(true, false), Do::Nothing);
        assert_eq!(a.step(true, true), Do::Pause);
        assert!(a.p.paused());
        assert_eq!(a.step(true, true), Do::Nothing);
        assert_eq!(a.step(true, false), Do::Resume);
        assert!(a.clipping && !a.p.paused());
        assert_eq!(a.step(true, false), Do::Nothing);
    }

    #[test]
    fn not_clipping_stays_so() {
        let mut a = App::new(false);
        assert_eq!(a.step(true, true), Do::Nothing);
        assert!(!a.p.paused());
        assert_eq!(a.step(true, false), Do::Nothing);
        assert!(!a.clipping);
        // Started by hand while Steam records: left be, until its next
        // recording.
        a.step(true, true);
        a.clipping = true;
        assert_eq!(a.step(true, true), Do::Nothing);
        assert_eq!(a.step(true, false), Do::Nothing);
        assert_eq!(a.step(true, true), Do::Pause);
    }

    #[test]
    fn started_by_hand_while_paused_is_yours() {
        let mut a = App::new(true);
        a.step(true, true);
        a.clipping = true;
        assert_eq!(a.step(true, true), Do::Nothing);
        assert!(!a.p.paused());
        assert_eq!(a.step(true, true), Do::Nothing);
        assert!(a.clipping);
        // Steam's done: it goes on; the next recording pauses it.
        assert_eq!(a.step(true, false), Do::Nothing);
        assert_eq!(a.step(true, true), Do::Pause);
    }

    #[test]
    fn turned_off_while_paused_clips_again() {
        let mut a = App::new(true);
        a.step(true, true);
        assert_eq!(a.step(false, true), Do::Resume);
        assert_eq!(a.step(false, true), Do::Nothing);
        // On again, while Steam still records: paused again.
        assert_eq!(a.step(true, true), Do::Pause);
    }

    #[test]
    fn waits_for_a_clip_being_saved() {
        let mut p = Pause::default();
        assert_eq!(p.step(true, true, true, false), Do::Nothing);
        assert_eq!(p.step(true, true, true, true), Do::Pause);
    }

    #[test]
    fn opened_while_steam_records() {
        let mut a = App::new(false);
        a.p.wait();
        assert_eq!(a.step(true, true), Do::Nothing);
        assert_eq!(a.step(true, false), Do::Resume);
        assert!(a.clipping);
    }
}
