//! What's cut is made later, or at least out of the way. Cutting encodes the
//! part anew, which a game would feel: so while one's running it waits for
//! that to end, and else it's done behind everything, by a program of its
//! own (this one, started with [`WORKER`]) at a low priority.
//!
//! The list is on disk too: what isn't made when the overlay ends is made
//! the next time. Each cut has a second name for its clip (a hard link, which
//! takes no room), so the clip itself can be deleted.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use media::TrackEdit;
use serde::{Deserialize, Serialize};

use crate::library::{self, Mark};
use crate::win::{self, Game};

const WORKER: &str = "--overlay-cut";
/// In the library, where neither HasteClip nor the overlay looks for clips.
const HELD: &str = ".overlay";
/// How often it's looked whether the game's still there.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    /// Given by [`Later::add`].
    pub id: u64,
    /// What it's cut from: the clip, and once it's added its second name.
    pub source: PathBuf,
    pub part: (f64, f64),
    pub tracks: Vec<TrackEdit>,
    pub marks: Vec<Mark>,
    pub dest: PathBuf,
    pub lib: PathBuf,
    /// The game it waits for the end of.
    pub game: Option<Game>,
    /// It didn't work, and isn't tried again until it's asked for.
    pub failed: bool,
}

struct Queue {
    jobs: Vec<Job>,
    /// The one being made, and how far it is.
    running: Option<(u64, f32)>,
    /// The number the newest one was given.
    last: u64,
}

struct Shared {
    dir: PathBuf,
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// How things are with what's still to be made.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Standing {
    pub jobs: usize,
    pub failed: usize,
    pub progress: Option<f32>,
    /// The game that's waited for.
    pub game: Option<String>,
}

#[derive(Clone)]
pub struct Later(Arc<Shared>);

pub type Finished = Receiver<(Job, Result<(), String>)>;

/// Start making what's on the list in `dir`, and what's added to it. `make`
/// makes one, telling how far it is.
pub fn start(dir: PathBuf, lib: Option<&Path>, make: impl Fn(&Job, &dyn Fn(f32)) -> Result<()> + Send + 'static, wake: impl Fn() + Send + 'static) -> (Later, Finished) {
    let jobs: Vec<Job> = std::fs::read(dir.join("later.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    // Names held for cuts that aren't on the list (any more).
    for held in lib.map(|l| l.join(HELD)).into_iter().chain([dir.join("later")]) {
        for e in std::fs::read_dir(held).into_iter().flatten().flatten() {
            if !jobs.iter().any(|j| j.source == e.path()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let later = Later(Arc::new(Shared { dir, queue: Mutex::new(Queue { jobs, running: None, last: 0 }), changed: Condvar::new() }));
    let (tx, finished) = channel();
    let mine = later.clone();
    std::thread::Builder::new()
        .name("later".into())
        .spawn(move || {
            loop {
                let job = mine.next();
                wake();
                let done = mine.run(&job, &make, &wake);
                if let Err(e) = &done {
                    log::warn!("{} wasn't made: {e:#}", job.dest.display());
                }
                mine.over(&job, done.is_ok());
                if tx.send((job, done.map_err(|e| format!("{e:#}")))).is_err() {
                    return;
                }
                wake();
            }
        })
        .expect("spawn later");
    (later, finished)
}

impl Later {
    /// Have it made. Its clip isn't needed any more once this returns.
    pub fn add(&self, job: Job) -> Result<()> {
        self.keep(job, |from, held| {
            // (Some disks have no second names: there it's a copy.)
            std::fs::hard_link(from, held).or_else(|_| std::fs::copy(from, held).map(drop))
        })
    }

    /// As [`Self::add`], for one that's only in memory.
    pub fn add_held(&self, job: Job, clip: &[u8]) -> Result<()> {
        self.keep(job, |_, held| std::fs::write(held, clip))
    }

    fn keep(&self, mut job: Job, put: impl FnOnce(&Path, &Path) -> std::io::Result<()>) -> Result<()> {
        let dir = if job.source.starts_with(&job.lib) { job.lib.join(HELD) } else { self.0.dir.join("later") };
        std::fs::create_dir_all(&dir)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        job.id = {
            let mut q = self.0.queue.lock().unwrap();
            q.last = (q.last + 1).max(now).max(q.jobs.iter().map(|j| j.id + 1).max().unwrap_or(0));
            q.last
        };
        let held = dir.join(job.id.to_string()).with_extension(job.source.extension().unwrap_or_default());
        put(&job.source, &held).inspect_err(|_| drop(std::fs::remove_file(&held))).context("the clip couldn't be held on to")?;
        job.source = held;
        let mut q = self.0.queue.lock().unwrap();
        q.jobs.push(job);
        if let Err(e) = self.note(&q) {
            let job = q.jobs.pop().expect("just added");
            let _ = std::fs::remove_file(job.source);
            return Err(e.context("the list couldn't be written"));
        }
        self.0.changed.notify_all();
        Ok(())
    }

    /// Don't wait any longer; what failed is tried again.
    pub fn now(&self) {
        self.change(|q| {
            for j in &mut q.jobs {
                (j.game, j.failed) = (None, false);
            }
        });
    }

    /// Forget all but the one being made.
    pub fn forget(&self) {
        self.change(|q| {
            let running = q.running.map(|r| r.0);
            q.jobs.retain(|j| {
                let stays = Some(j.id) == running;
                if !stays {
                    let _ = std::fs::remove_file(&j.source);
                }
                stays
            });
        });
    }

    /// The files that are still to come.
    pub fn names(&self) -> Vec<PathBuf> {
        self.0.queue.lock().unwrap().jobs.iter().map(|j| j.dest.clone()).collect()
    }

    pub fn standing(&self) -> Standing {
        let q = self.0.queue.lock().unwrap();
        Standing {
            jobs: q.jobs.len(),
            failed: q.jobs.iter().filter(|j| j.failed).count(),
            progress: q.running.map(|r| r.1),
            game: q.jobs.iter().filter(|j| !j.failed).find_map(|j| Some(j.game.as_ref()?.name.clone())),
        }
    }

    fn change(&self, f: impl FnOnce(&mut Queue)) {
        let mut q = self.0.queue.lock().unwrap();
        f(&mut q);
        if let Err(e) = self.note(&q) {
            log::warn!("what's to be cut wasn't noted: {e:#}");
        }
        self.0.changed.notify_all();
    }

    fn note(&self, q: &Queue) -> Result<()> {
        std::fs::create_dir_all(&self.0.dir)?;
        let (part, file) = (self.0.dir.join("later.part"), self.0.dir.join("later.json"));
        std::fs::write(&part, serde_json::to_vec(&q.jobs)?)?;
        Ok(std::fs::rename(part, file)?)
    }

    /// Wait for one that can be made.
    fn next(&self) -> Job {
        let mut q = self.0.queue.lock().unwrap();
        loop {
            if let Some(j) = q.jobs.iter().find(|j| !j.failed && j.game.as_ref().is_none_or(Game::ended)).cloned() {
                q.running = Some((j.id, 0.0));
                return j;
            }
            q = if q.jobs.iter().any(|j| !j.failed) { self.0.changed.wait_timeout(q, LOOK).unwrap().0 } else { self.0.changed.wait(q).unwrap() };
        }
    }

    fn run(&self, job: &Job, make: &impl Fn(&Job, &dyn Fn(f32)) -> Result<()>, wake: &impl Fn()) -> Result<()> {
        // It may have been done just as the overlay ended.
        if !job.dest.exists() {
            make(job, &|f| {
                if let Some(r) = &mut self.0.queue.lock().unwrap().running {
                    r.1 = f;
                }
                wake();
            })?;
        }
        if let Err(e) = library::carry_moments(&job.lib, &job.marks, job.part, &job.dest) {
            log::warn!("the new clip has no moments: {e:#}");
        }
        Ok(())
    }

    fn over(&self, job: &Job, done: bool) {
        self.change(|q| {
            q.running = None;
            // Without what it's cut from there's no use in trying again.
            if done || !job.source.exists() {
                q.jobs.retain(|j| j.id != job.id);
                let _ = std::fs::remove_file(&job.source);
                // Only if nothing else is in it.
                let _ = job.source.parent().map(std::fs::remove_dir);
            } else if let Some(j) = q.jobs.iter_mut().find(|j| j.id == job.id) {
                j.failed = true;
            }
        });
    }
}

/// Make one in a program of its own, which ends when this one does.
pub fn in_own_program(job: &Job, progress: &dyn Fn(f32)) -> Result<()> {
    // What's half made is put here; what was left there is from one that ended.
    let work = crate::config::local_dir().join("work");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    // (A test's own program can't.)
    let other = std::env::var_os("HASTECLIP_OVERLAY_EXE").filter(|_| cfg!(test));
    let mut cmd = Command::new(other.map_or_else(std::env::current_exe, |p| Ok(p.into()))?);
    cmd.arg(WORKER).env("TMP", &work).env("TEMP", &work).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    win::behind_everything(&mut cmd);
    let mut child = cmd.spawn()?;
    win::end_with_this(&child);
    let mut to = child.stdin.take().expect("piped");
    to.write_all(&serde_json::to_vec(job)?)?;
    drop(to);
    let mut last = String::new();
    for l in BufReader::new(child.stdout.take().expect("piped")).lines().map_while(Result::ok) {
        match l.parse() {
            Ok(f) => progress(f),
            Err(_) => last = l,
        }
    }
    let ok = child.wait()?.success();
    let _ = std::fs::remove_dir_all(&work);
    if !ok {
        bail!("{}", if last.is_empty() { "the program that cuts ended" } else { &last });
    }
    Ok(())
}

/// Whether this run is only to cut something; it's done then.
pub fn worked() -> bool {
    if !std::env::args().nth(1).is_some_and(|a| a == WORKER) {
        return false;
    }
    let work = || -> Result<()> {
        let job: Job = serde_json::from_reader(std::io::stdin().lock())?;
        cut(&job, &|f| {
            let _ = writeln!(std::io::stdout(), "{f}");
        })
    };
    if let Err(e) = work() {
        let _ = writeln!(std::io::stdout(), "{}", format!("{e:#}").replace(['\r', '\n'], " "));
        std::process::exit(1);
    }
    true
}

fn cut(job: &Job, progress: &dyn Fn(f32)) -> Result<()> {
    library::cut(&job.source, &media::probe(&job.source)?, job.part, &job.tracks, &job.dest, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("rewind-later-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let lib = d.join("lib");
        std::fs::create_dir_all(lib.join("Game")).unwrap();
        (d.join("local"), lib)
    }

    fn job(lib: &Path, name: &str, game: Option<Game>) -> Job {
        let source = lib.join("Game").join(format!("{name}.mp4"));
        std::fs::write(&source, name).unwrap();
        Job { id: 0, source, part: (0.0, 1.0), tracks: vec![], marks: vec![], dest: lib.join("Game").join(format!("{name}-cut.mp4")), lib: lib.to_owned(), game, failed: false }
    }

    fn copy(j: &Job, progress: &dyn Fn(f32)) -> Result<()> {
        progress(0.5);
        std::fs::copy(&j.source, &j.dest)?;
        Ok(())
    }

    const WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn makes_it_once_the_game_has_ended() {
        let (local, lib) = place("game");
        // A program that runs until its input ends.
        let more = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join("more.com");
        let mut playing = Command::new(more).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let game = Game::of(playing.id()).unwrap();
        assert!(!game.ended() && game.name == "more");
        let (later, finished) = start(local.clone(), Some(&lib), copy, || {});
        let j = job(&lib, "a", Some(game));
        later.add(j.clone()).unwrap();
        // The clip can go: it's held on to, out of sight.
        std::fs::remove_file(&j.source).unwrap();
        assert_eq!(library::scan(&lib).len(), 0);
        assert!(finished.recv_timeout(LOOK + Duration::from_millis(500)).is_err() && !j.dest.exists());
        assert_eq!(later.standing(), Standing { jobs: 1, failed: 0, progress: None, game: Some("more".into()) });
        assert_eq!(later.names(), std::slice::from_ref(&j.dest));
        // One that doesn't wait goes first.
        let b = job(&lib, "b", None);
        later.add(b.clone()).unwrap();
        assert_eq!(finished.recv_timeout(WAIT).unwrap().0.dest, b.dest);
        drop(playing.stdin.take());
        playing.wait().unwrap();
        let (made, done) = finished.recv_timeout(WAIT).unwrap();
        assert!(made.dest == j.dest && done.is_ok());
        assert_eq!(std::fs::read(&j.dest).unwrap(), b"a");
        assert_eq!(later.standing(), Standing::default());
        assert!(!lib.join(HELD).exists() && b.source.exists());
        std::fs::remove_dir_all(lib.parent().unwrap()).unwrap();
    }

    #[test]
    fn goes_on_after_the_overlay_ended() {
        let (local, lib) = place("again");
        let me = Game::of(std::process::id()).unwrap();
        let (a, b) = (job(&lib, "a", Some(me.clone())), job(&lib, "b", Some(me)));
        {
            let (later, _finished) = start(local.clone(), Some(&lib), copy, || {});
            later.add(a.clone()).unwrap();
            later.add(b.clone()).unwrap();
            // The program that was it is gone by the next time, and another
            // may have its number.
            later.change(|q| q.jobs.iter_mut().for_each(|j| j.game.as_mut().unwrap().began += 1));
            // (Taken from its thread, which goes on: only the file counts.)
            std::fs::copy(local.join("later.json"), local.join("kept")).unwrap();
        }
        let (again, _) = place("again-2");
        std::fs::create_dir_all(&again).unwrap();
        std::fs::copy(local.join("kept"), again.join("later.json")).unwrap();
        let (_later, finished) = start(again.clone(), None, copy, || {});
        let mut made: Vec<PathBuf> = (0..2).map(|_| finished.recv_timeout(WAIT).unwrap().0.dest).collect();
        made.sort();
        assert_eq!(made, [a.dest, b.dest]);
        std::fs::remove_dir_all(lib.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(again.parent().unwrap()).unwrap();
    }

    #[test]
    fn what_failed_isnt_lost() {
        let (local, lib) = place("fails");
        let tries = std::sync::atomic::AtomicU32::new(0);
        let make = move |j: &Job, p: &dyn Fn(f32)| if tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 { bail!("no room") } else { copy(j, p) };
        let (later, finished) = start(local, Some(&lib), make, || {});
        let j = job(&lib, "a", None);
        later.add(j.clone()).unwrap();
        assert_eq!(finished.recv_timeout(WAIT).unwrap().1, Err("no room".into()));
        assert_eq!((later.standing().jobs, later.standing().failed), (1, 1));
        later.now();
        assert_eq!(finished.recv_timeout(WAIT).unwrap().1, Ok(()));
        assert!(j.dest.exists() && later.standing().jobs == 0);
        // And what isn't wanted any more goes.
        let c = job(&lib, "c", Game::of(std::process::id()));
        later.add(c.clone()).unwrap();
        later.forget();
        assert!(later.standing().jobs == 0 && !c.dest.exists() && c.source.exists() && std::fs::read_dir(lib.join(HELD)).unwrap().count() == 0);
        std::fs::remove_dir_all(lib.parent().unwrap()).unwrap();
    }

    /// `HASTECLIP_OVERLAY_CLIP`, `HASTECLIP_OVERLAY_EXE`: how long the program that cuts takes.
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_cut_takes() {
        let clip = PathBuf::from(std::env::var_os("HASTECLIP_OVERLAY_CLIP").expect("HASTECLIP_OVERLAY_CLIP"));
        let info = media::probe(&clip).unwrap();
        let dest = std::env::temp_dir().join(format!("rewind-cut-{}.mp4", std::process::id()));
        let job = Job { id: 1, source: clip, part: (5.0, 15.0), tracks: media::Edit::new(&info).tracks, marks: vec![], dest: dest.clone(), lib: PathBuf::new(), game: None, failed: false };
        let began = std::time::Instant::now();
        let told = std::cell::Cell::new(0);
        in_own_program(&job, &|f| {
            told.set(told.get() + 1);
            // To see that it ends with this one.
            if f > 0.2 && std::env::var_os("HASTECLIP_OVERLAY_QUIT").is_some() {
                std::process::exit(0);
            }
        })
        .unwrap();
        let made = media::probe(&dest).unwrap();
        println!("{:.1} s cut out in {:?}, told {} times how far", made.duration, began.elapsed(), told.get());
        assert!((made.duration - 10.0).abs() < 0.1 && made.audio.len() == info.audio.len());
        std::fs::remove_file(dest).unwrap();
    }
}
