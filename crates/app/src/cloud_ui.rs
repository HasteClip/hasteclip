//! Cloud storage in the app (see `cloud.rs`): one library that lives in the
//! cloud, on every computer you sign in on.
//!
//! - **Clips go up** as they're saved (with a plan, and Back up clips
//!   automatically on; never while a game's being played, recorded or
//!   streamed), each encrypted here with a key of its own. An edit goes up
//!   as the clip's new version, keeping the original that's up already.
//! - **Clips only in the cloud** are cards like any other: in their game's
//!   folder, their collections, search, with a cloud on them. One plays at
//!   once from the cloud while a copy comes down to a cache, which the
//!   player moves onto (scrubbing is then as quick as for any clip).
//!   Download brings one here to stay; Edit does, and opens the editor.
//! - **Keep only in the cloud** frees a clip's room here for good, once the server
//!   says, just then, that it has it as it is here. Its card stays where it
//!   is. Keep on this computer does it by itself for clips not opened in a
//!   while.
//! - **Delete everywhere** is the clip, everywhere (see `library.rs`): to
//!   the Bin here, to Recently deleted in the cloud at once (Undo restores
//!   it), and to the Bin on the account's other computers that have it, once
//!   they've seen it for half a minute (`cloud_sync::plan_elsewhere`).
//! - **Delete from cloud** frees a clip's cloud storage: to Recently deleted
//!   there, kept on the computers that have it (not backed up again by
//!   itself; Back up brings it back). Only for a clip one of them has: each
//!   says which clips it has (`send_held`), and the list names them.
//! - **Another computer's changes** come here: a newer version (an edit)
//!   comes down in place of the clip here, never mid-game; new names,
//!   folders, markers and collections apply here (see `cloud_sync.rs`). A
//!   clip edited both here and there keeps both.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use egui::{Rect, Sense, vec2};

use crate::App;
use crate::clips::Clip;
use crate::cloud::{self, Details, Doing, Done, Entry, Job, Remote, RemoteCollection, Storage, Why};
use crate::links::Version;
use crate::theme::{self, W, icon};
use crate::ui_kit::Dismissed as _;
use crate::ui_kit::{self, Btn, Kind, Row};

/// A card's cloud mark ([`App::cloud_mark`]): its icon and words, what it
/// means, whether it's a warning (its icon in amber), and how far it's come
/// while going up or coming down (a bar along the picture's bottom).
pub(crate) struct CloudMark {
    pub glyph: &'static str,
    pub words: String,
    pub tip: String,
    pub warn: bool,
    pub progress: Option<f32>,
}

/// What finds the Cloud storage pane in Settings' search.
pub(crate) const CLOUD_WORDS: &[&str] = &[
    "cloud", "storage", "back up", "backup", "automatic", "upload", "sync", "keep on this computer", "free up", "space", "room", "download",
    "recently deleted", "originals", "web", "browser", "plan",
];

/// Keep on this computer's choices: every clip, the ones opened (or saved)
/// in the last so many days, or none (each once it's up, see
/// [`KEPT_OPEN_FOR`]).
pub(crate) const KEEP_DAYS: [Option<u32>; 6] = [None, Some(90), Some(30), Some(7), Some(1), Some(0)];
const KEEP_LABELS: [&str; 6] = ["All clips", "Last 90 days", "Last 30 days", "Last 7 days", "Last 24 hours", "None"];

/// How often Keep on this computer looks for clips to free.
const FREE_EVERY: Duration = Duration::from_secs(10 * 60);

/// A clip's changed details wait this long for more before going up, and
/// this long again when the server can't be reached. A few clips' go at a
/// time (renaming a collection changes all of its clips').
const DETAILS_WAIT: Duration = Duration::from_millis(1500);
const DETAILS_RETRY: Duration = Duration::from_secs(30);
const DETAILS_AT_ONCE: usize = 4;
/// Details only go up with the list this new at most (and newer than a
/// send that didn't get there): what another computer changed meanwhile is
/// merged in first, not overwritten.
const DETAILS_FRESH: Duration = Duration::from_secs(30);

/// With Keep on this computer at None, a clip opened (or downloaded) stays
/// this long after.
const KEPT_OPEN_FOR: u64 = 60 * 60;

/// What a clip's details are to send, now.
enum Outgoing {
    Send(Box<Details>),
    /// Not yet: its new version's on its way down, or the cloud has changes
    /// to them that aren't here yet (they're merged first, see
    /// `sync_details`).
    Wait,
    /// Nothing to send: the cloud has them as they are, or the clip's gone.
    Done,
}

/// How much the cache of clips played from the cloud keeps.
const CACHE_KEEPS: u64 = 3 << 30;

/// A picture of a clip in Recently deleted, for its row.
enum Picture {
    Loading(Receiver<Result<Vec<u8>, String>>),
    Ready(egui::TextureHandle),
    None,
}

/// The room and the list, as the server answered.
type Looked = (Result<Storage, String>, Result<Vec<Remote>, String>, Result<Vec<RemoteCollection>, String>);

/// Clips to remove from this computer, once a look that starts after
/// `asked` says the cloud has them as they are here.
struct Removing {
    asked: Instant,
    paths: Vec<PathBuf>,
}

/// What the thread waiting for the cloud's changes says.
enum Watched {
    /// Something changed (the account's change count is this now): the list
    /// is fetched, unless a look had it already.
    Changed(i64),
    /// Connected, nothing changed.
    Live,
    /// The server can't be reached: asked again in a while.
    Down,
    /// The server doesn't say when things change (an older one): the list
    /// is fetched every few minutes, as before.
    Unsupported,
}

/// Changes heard of that no look has had yet: the newest change count, and
/// when the first and the last of them came. They're looked at together,
/// once they settle: a backup's or a delete's few steps (each a change) are
/// one look, not one each.
struct Heard {
    version: i64,
    first: Instant,
    last: Instant,
}

/// How long changes settle before they're looked at (a moment: a rename on
/// another computer still shows here at once), and the longest the first of
/// them waits while more keep coming.
const SETTLE: Duration = Duration::from_millis(300);
const SETTLE_AT_MOST: Duration = Duration::from_secs(2);

/// The thread waiting for word of the cloud's changes (`cloud::changes`),
/// and whether that's coming now. Let go of, it stops.
struct Watch {
    rx: Receiver<Watched>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    live: bool,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Watch {
    /// Wait for changes, on a thread of its own: each answer said here, the
    /// window woken for it.
    fn start(ctx: &egui::Context) -> Self {
        use std::sync::atomic::Ordering;
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (stopped, ctx) = (stop.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("cloud changes".into()).spawn(move || {
            let mut since = None;
            let mut pause = 2;
            while !stopped.load(Ordering::Relaxed) {
                let said = match cloud::changes(since) {
                    Ok(v) => {
                        pause = 2;
                        let moved = since != Some(v);
                        since = Some(v);
                        if moved { Watched::Changed(v) } else { Watched::Live }
                    }
                    Err(e) if e == cloud::NOT_THERE => Watched::Unsupported,
                    Err(e) if e == "you're signed out" => break,
                    Err(_) => Watched::Down,
                };
                let down = matches!(said, Watched::Down);
                let unsupported = matches!(said, Watched::Unsupported);
                if tx.send(said).is_err() || unsupported {
                    break;
                }
                ctx.request_repaint();
                // Not reachable: again in a moment, then less and less often.
                if down {
                    for _ in 0..pause * 10 {
                        if stopped.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    pause = (pause * 2).min(60);
                }
            }
        });
        Self { rx, stop, live: false }
    }
}

/// Cloud storage's side of the app.
pub(crate) struct CloudState {
    pub index: cloud::Index,
    /// Going up, one at a time, and what's waiting to (the next first).
    up: Option<Job>,
    queue: VecDeque<PathBuf>,
    /// Of those, the ones backed up by hand (Back up): they go up whatever
    /// the setting. The rest go once clips stop backing up by themselves.
    asked: HashSet<PathBuf>,
    /// Coming down, one at a time, and what's waiting to.
    down: Option<Job>,
    down_queue: VecDeque<Doing>,
    /// The account's clips in the cloud and its room, as last heard.
    pub remote: Option<Vec<Remote>>,
    pub storage: Option<Storage>,
    looked: Option<Instant>,
    /// A look on its way, and when it started.
    looking: Option<(Instant, Receiver<Looked>)>,
    /// When the library was last looked through for clips to back up.
    scanned: Option<Instant>,
    /// Clips that didn't go up this time, and why (not tried again until the
    /// app starts again, or Back up is chosen).
    failed: HashMap<PathBuf, String>,
    /// Recently deleted's pictures.
    pictures: HashMap<String, Picture>,
    /// Cloud-only cards' pictures on their way, by id, and the ids whose
    /// pictures are kept with the others already.
    thumbs: HashMap<String, Receiver<Option<Vec<u8>>>>,
    pictured: HashSet<String>,
    removing: Option<Removing>,
    /// Clips being made smaller to free up room: their cloud copies stay
    /// as they are (the better ones).
    keep_cloud_copy: HashSet<PathBuf>,
    /// Requests running (deletes, restores, details): what each is for.
    side: Vec<(String, Receiver<Result<(), String>>)>,
    /// Storage's full: said once, and nothing more goes up by itself.
    full: bool,
    /// A backup was stopped on purpose (for a game: it starts again after;
    /// or clips stopped backing up by themselves): not an error.
    paused: bool,
    /// When Keep on this computer last looked for clips to free.
    freed: Option<Instant>,
    /// Deletes the server didn't take (unreachable), by id: tried again
    /// after a while.
    delete_failed: HashMap<String, Instant>,
    /// Details to go up (the index's pending ones), by id: not before this
    /// (a change waits a moment for more, one the server didn't take a
    /// while). One with no time here goes now.
    details_due: HashMap<String, Instant>,
    /// Details on their way up, by id: what the cloud has once they're in.
    details_sent: HashMap<String, Details>,
    /// Details that got to the cloud, by id, and when: a list asked for
    /// before then has them as they were before, and gets these instead.
    details_landed: HashMap<String, (Instant, Details)>,
    /// When the look that brought the list in started, and when details
    /// last didn't get to the cloud.
    listed: Option<Instant>,
    details_failed: Option<Instant>,
    /// Clips whose waveforms were sent up this run, or tried (not again
    /// until the app starts again).
    waves_tried: HashSet<String>,
    /// The account's collections in the cloud, as last heard (see
    /// `cloud_sync.rs`), and those on their way up, by id: the name sent,
    /// or none for a delete.
    pub(crate) remote_collections: Option<Vec<RemoteCollection>>,
    pub(crate) collections_sent: HashMap<String, Option<String>>,
    /// Whether the window was in front last frame, and when it last came
    /// to the front and looked.
    focused: bool,
    focus_looked: Option<Instant>,
    /// Clips deleted everywhere elsewhere (another computer, the web), by
    /// id: when that was first seen here (see `cloud_sync::plan_elsewhere`),
    /// and when that was last looked at.
    deleted_seen: HashMap<String, Instant>,
    elsewhere_at: Option<Instant>,
    /// The clips this computer said it has, and when; those on their way;
    /// and when they were last counted.
    held_sent: Option<(Vec<String>, Instant)>,
    held_sending: Option<Vec<String>>,
    held_checked: Option<Instant>,
    /// Word of the cloud's changes as they happen (none: not started, or
    /// signed out), and whether the server doesn't give it (an older one).
    watch: Option<Watch>,
    unwatched: bool,
    /// The change count the last look had every change up to (see
    /// `Storage::version`), and changes heard of since, not looked at yet.
    seen: Option<i64>,
    heard: Option<Heard>,
    /// Clips asked to be backed up before the list was in.
    back_up_waiting: Vec<PathBuf>,
    /// Files of clips in the cloud that went from this computer without the
    /// app (a file manager), and since when (see `files_gone`).
    missing: HashMap<PathBuf, Instant>,
    missing_checked: Option<Instant>,
    /// Which of them aren't there, being looked at on a thread of its own.
    missing_looked: Option<Receiver<Vec<(PathBuf, String)>>>,
    /// Clips in Recently deleted waiting for "Delete for good?" (by id).
    pub(crate) confirm_purge: Option<Vec<String>>,
    /// The clips picked in Recently deleted (by id), and the last one picked
    /// or let go, where a Shift-click's range starts.
    deleted_picked: HashSet<String>,
    deleted_anchor: Option<String>,
}

impl CloudState {
    pub fn load(lib: &Path) -> Self {
        Self {
            index: cloud::Index::load(lib),
            up: None,
            queue: VecDeque::new(),
            asked: HashSet::new(),
            down: None,
            down_queue: VecDeque::new(),
            remote: None,
            storage: None,
            looked: None,
            looking: None,
            scanned: None,
            failed: HashMap::new(),
            pictures: HashMap::new(),
            thumbs: HashMap::new(),
            pictured: HashSet::new(),
            removing: None,
            keep_cloud_copy: HashSet::new(),
            side: Vec::new(),
            full: false,
            paused: false,
            freed: None,
            delete_failed: HashMap::new(),
            details_due: HashMap::new(),
            details_sent: HashMap::new(),
            details_landed: HashMap::new(),
            listed: None,
            details_failed: None,
            waves_tried: HashSet::new(),
            remote_collections: None,
            collections_sent: HashMap::new(),
            focused: true,
            focus_looked: None,
            deleted_seen: HashMap::new(),
            elsewhere_at: None,
            held_sent: None,
            held_sending: None,
            held_checked: None,
            watch: None,
            unwatched: false,
            seen: None,
            heard: None,
            back_up_waiting: Vec::new(),
            missing: HashMap::new(),
            missing_checked: None,
            missing_looked: None,
            confirm_purge: None,
            deleted_picked: HashSet::new(),
            deleted_anchor: None,
        }
    }

    /// Whether word of the cloud's changes is coming as they happen: then
    /// the list's fetched when one does, not every few minutes.
    fn live(&self) -> bool {
        self.watch.as_ref().is_some_and(|w| w.live)
    }

    /// The clips in the cloud now (not in Recently deleted).
    pub fn count(&self) -> usize {
        self.remote.as_ref().map_or(0, |r| r.iter().filter(|c| c.live()).count())
    }

    /// The clips in Recently deleted.
    pub fn deleted_count(&self) -> usize {
        self.remote.as_ref().map_or(0, |r| r.iter().filter(|c| c.state == "ready" && c.deleted_at.is_some()).count())
    }

    /// Look again soon (something changed).
    pub fn look_soon(&mut self) {
        self.looked = None;
    }

    pub fn remote_of(&self, id: &str) -> Option<&Remote> {
        self.remote.as_ref()?.iter().find(|c| c.id == id)
    }

    /// Whether clip `id`'s details are on their way up from here.
    pub fn pushing(&self, id: &str) -> bool {
        let what = format!("details:{id}");
        self.side.iter().any(|(w, _)| *w == what)
    }

    /// Whether clip `id`'s details changed here and aren't in the cloud
    /// yet: waiting to go, or on their way.
    pub fn details_waiting(&self, id: &str) -> bool {
        self.index.is_pending(id) || self.pushing(id)
    }

    /// Whether the list is new enough for details to go up (see
    /// [`DETAILS_FRESH`]).
    fn list_fresh(&self) -> bool {
        self.listed.is_some_and(|t| t.elapsed() < DETAILS_FRESH && self.details_failed.is_none_or(|f| t > f))
    }

    /// The list from a look that started at `started`, with the details
    /// that got to the cloud since (it has them as they were before).
    fn with_landed(&mut self, mut list: Vec<Remote>, started: Instant) -> Vec<Remote> {
        for c in &mut list {
            if let Some((at, d)) = self.details_landed.get(&c.id)
                && *at > started
            {
                c.meta = Some(d.clone());
            }
        }
        // Those that got there before it started are in it.
        self.details_landed.retain(|_, (at, _)| *at > started);
        list
    }

    /// Whether something's going up or coming down now.
    pub fn busy(&self) -> bool {
        self.up.is_some() || self.down.is_some()
    }
}

impl App {
    /// Each frame: what's come back, and what's next.
    pub(crate) fn pump_cloud(&mut self, ctx: &egui::Context) {
        if self.cloud.index.library() != self.settings.output_dir {
            self.cloud = CloudState::load(&self.settings.output_dir);
        }
        if !self.account.signed_in() {
            // Signed out: the clips only in the cloud leave the library, and
            // nothing waits for the cloud's changes (the next account counts
            // its own).
            self.cloud.watch = None;
            self.cloud.seen = None;
            self.cloud.heard = None;
            if self.cloud.remote.take().is_some() {
                self.cloud.storage = None;
                self.refresh_clips();
            }
            return;
        }
        self.watch_changes(ctx);
        // Back in front (from the web app, say): what changed elsewhere,
        // now (not more than every few seconds). Word of changes coming as
        // they happen, there's nothing to ask.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.cloud.focused && !self.cloud.live() && cloud::due(self.cloud.focus_looked, Duration::from_secs(5)) {
            self.cloud.focus_looked = Some(Instant::now());
            self.cloud.look_soon();
        }
        self.cloud.focused = focused;
        self.look(ctx);
        self.side_requests();
        self.send_details(ctx);
        self.send_waves(ctx);
        self.due_deletes(ctx);
        self.deleted_elsewhere(ctx);
        self.send_held(ctx);
        self.files_gone();
        self.jobs_done(ctx);
        self.made_smaller();
        self.queue_backups();
        self.auto_backup_off();
        self.start_jobs(ctx);
        self.keep_on_this_computer();
        if self.cloud.busy() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// The list and the room, now and then (and soon after a change).
    fn look(&mut self, ctx: &egui::Context) {
        let every = if self.cloud.live() { cloud::LOOK_EVERY_LIVE } else { cloud::LOOK_EVERY };
        if self.cloud.looking.is_none() && cloud::due(self.cloud.looked, every) {
            let now = Instant::now();
            self.cloud.looked = Some(now);
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx2 = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send((cloud::storage(), cloud::list(), cloud::collections()));
                ctx2.request_repaint();
            });
            self.cloud.looking = Some((now, rx));
        }
        let Some((started, rx)) = &self.cloud.looking else { return };
        let Ok((storage, list, collections)) = rx.try_recv() else { return };
        let started = *started;
        self.cloud.looking = None;
        if let Ok(s) = storage {
            if s.writable && s.used < s.quota {
                self.cloud.full = false;
            }
            // The plan changed (more room, or none): the account's looked at
            // again, whatever brought this look.
            if self.cloud.storage.as_ref().is_some_and(|old| (old.quota, old.writable, &old.kept_until) != (s.quota, s.writable, &s.kept_until)) {
                self.account.look_now();
            }
            if let Some(v) = s.version {
                self.cloud.seen = Some(self.cloud.seen.map_or(v, |seen| seen.max(v)));
            }
            self.cloud.storage = Some(s);
        }
        // Changes heard of: this look has them if it started after the last
        // came, or the server says it has them. Ones that came while it was
        // on its way are looked at once they settle.
        if list.is_ok()
            && let Some(h) = &mut self.cloud.heard
        {
            if started >= h.last || self.cloud.seen.is_some_and(|seen| seen >= h.version) {
                self.cloud.heard = None;
            } else {
                h.first = Instant::now();
            }
        }
        let fresh = self.cloud.removing.as_ref().is_some_and(|r| started >= r.asked);
        match list {
            Ok(l) => {
                let l = self.cloud.with_landed(l, started);
                // Clips edited on another computer: their new versions.
                self.cloud.index.follow_versions(&l);
                let changed = self.cloud.remote.as_ref() != Some(&l);
                self.cloud.remote = Some(l);
                self.cloud.listed = Some(started);
                if changed {
                    self.refresh_clips();
                }
                // The account's collections first: clips' details say which
                // they're in by id.
                if let Ok(c) = collections {
                    self.cloud.remote_collections = Some(c);
                    self.sync_collections(ctx);
                }
                self.sync_details(ctx);
                if changed {
                    self.queue_newer();
                    // Keep on this computer at None: the clips just up go.
                    if self.settings.keep_local_days == Some(0) {
                        self.cloud.freed = None;
                    }
                }
                if fresh && let Some(r) = self.cloud.removing.take() {
                    self.finish_removing(&r.paths);
                }
                // Backed up before the list was in.
                if !self.cloud.back_up_waiting.is_empty() {
                    let waiting = std::mem::take(&mut self.cloud.back_up_waiting);
                    self.back_up(&waiting);
                }
            }
            Err(e) if fresh => {
                self.cloud.removing = None;
                self.toast_error(format!("Couldn't free that room: {e}"));
            }
            Err(_) => {}
        }
        // Asked while this look was on its way: one more.
        if self.cloud.removing.is_some() {
            self.cloud.look_soon();
        }
    }

    /// Word of the cloud's changes, as they happen, once the account has
    /// cloud storage: a change fetches the list now. Without it (the server
    /// can't be reached, or doesn't give it), the list's fetched every few
    /// minutes and when the window comes to the front, as before.
    fn watch_changes(&mut self, ctx: &egui::Context) {
        if self.cloud.watch.is_none() && !self.cloud.unwatched && self.cloud.storage.is_some() {
            self.cloud.watch = Some(Watch::start(ctx));
        }
        let Some(w) = &mut self.cloud.watch else { return };
        let mut counts = Vec::new();
        while let Ok(said) = w.rx.try_recv() {
            match said {
                Watched::Changed(v) => {
                    w.live = true;
                    counts.push(v);
                }
                Watched::Live => w.live = true,
                Watched::Down => w.live = false,
                Watched::Unsupported => {
                    w.live = false;
                    self.cloud.unwatched = true;
                }
            }
        }
        if self.cloud.unwatched {
            self.cloud.watch = None;
        }
        let now = Instant::now();
        for v in counts {
            // A look had it already: this computer's own change, mostly
            // (a backup, its waveform, which clips it has), looked at as it
            // was made.
            if self.cloud.seen.is_some_and(|seen| v <= seen) {
                continue;
            }
            let h = self.cloud.heard.get_or_insert(Heard { version: v, first: now, last: now });
            h.version = h.version.max(v);
            h.last = now;
        }
        if let Some(h) = &self.cloud.heard
            && self.cloud.looking.is_none()
        {
            let wait = SETTLE.saturating_sub(h.last.elapsed()).min(SETTLE_AT_MOST.saturating_sub(h.first.elapsed()));
            if wait.is_zero() {
                self.cloud.look_soon();
                // A plan change is one too: the account's looked at again.
                self.account.look_now();
            } else {
                ctx.request_repaint_after(wait);
            }
        }
    }

    /// Clips in the cloud whose files went from this computer without the
    /// app (deleted in a file manager, say): gone for ten seconds, their
    /// cards stay, as clips only in the cloud (their files put back, they're
    /// those clips again); ones the cloud doesn't have now are forgotten.
    /// Not while the library's folder isn't there (a drive taken out), nor
    /// when most of them are gone at once (a network folder away).
    ///
    /// Whether each file's there is asked on a thread of its own: a file
    /// at a time for every clip in the cloud (383 of them here, on a hard
    /// drive), on the UI thread it held up a frame every five seconds,
    /// playing a clip too, and more while the drive was busy.
    fn files_gone(&mut self) {
        let looked = match self.cloud.missing_looked.as_ref().map(Receiver::try_recv) {
            Some(Ok(gone)) => Some(gone),
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return,
            _ => None,
        };
        self.cloud.missing_looked = None;
        let Some(gone) = looked else {
            if !cloud::due(self.cloud.missing_checked, Duration::from_secs(5)) {
                return;
            }
            self.cloud.missing_checked = Some(Instant::now());
            if self.cloud.remote.is_none() {
                self.cloud.missing.clear();
                return;
            }
            let entries: Vec<(PathBuf, String)> = self.cloud.index.all().map(|(p, e)| (p, e.id.clone())).collect();
            let library = self.settings.output_dir.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let looking = std::thread::Builder::new().name("missing clips".into()).spawn(move || {
                // The library's folder not there (a drive taken out): none
                // count as gone.
                let gone = if library.is_dir() { entries.into_iter().filter(|(p, _)| !p.exists()).collect() } else { Vec::new() };
                let _ = tx.send(gone);
            });
            if looking.is_ok() {
                self.cloud.missing_looked = Some(rx);
            }
            return;
        };
        let coming = |p: &Path| self.cloud.down.as_ref().is_some_and(|j| matches!(&j.doing, Doing::Download { to, .. } if to == p));
        // Still not there, and not on their way (a download, a save).
        let gone: Vec<(PathBuf, String)> = gone.into_iter().filter(|(p, _)| !coming(p) && !self.renders.iter().any(|r| &r.dest == p || &r.source == p) && self.cloud.index.get(p).is_some()).collect();
        if gone.len() > 3 && gone.len() * 2 > self.cloud.index.all().count() {
            self.cloud.missing.clear();
            return;
        }
        let now = Instant::now();
        self.cloud.missing.retain(|p, _| gone.iter().any(|(g, _)| g == p));
        let mut changed = false;
        for (p, id) in gone {
            let since = *self.cloud.missing.entry(p.clone()).or_insert(now);
            if now.duration_since(since) < Duration::from_secs(10) {
                continue;
            }
            self.cloud.missing.remove(&p);
            if self.cloud.remote_of(&id).is_some_and(Remote::live) {
                let place = place_in_library(&self.settings.output_dir, &p);
                self.cloud.index.file_gone(&p, place);
            } else {
                self.cloud.index.forget(&p);
            }
            changed = true;
        }
        if changed {
            self.refresh_clips();
        }
    }

    /// Deletes, restores and details as they finish.
    fn side_requests(&mut self) {
        let mut i = 0;
        while i < self.cloud.side.len() {
            match self.cloud.side[i].1.try_recv() {
                Ok(r) => {
                    let (what, _) = self.cloud.side.remove(i);
                    if let Some(id) = what.strip_prefix("delete:").map(str::to_owned) {
                        match r {
                            Ok(()) if self.cloud.index.delete_sent(&id) => self.mark_deleted(&id, true),
                            // Undone while it went: back out of Recently deleted.
                            Ok(()) => {
                                let ctx = self.ctx();
                                self.restore(&ctx, id);
                            }
                            Err(e) if e == cloud::NOT_THERE => self.cloud.index.forget_deleted(&id),
                            Err(_) => {
                                self.cloud.delete_failed.insert(id, Instant::now());
                            }
                        }
                    } else if let Some(id) = what.strip_prefix("details:").map(str::to_owned) {
                        let sent = self.cloud.details_sent.remove(&id);
                        match r {
                            // The list has them now (see `details_landed`):
                            // nothing to look at.
                            Ok(()) => {
                                if let Some(d) = sent {
                                    self.details_landed(&id, d);
                                }
                                continue;
                            }
                            // Deleted, or replaced by a new version, meanwhile.
                            Err(e) if e == cloud::NOT_THERE => self.cloud.index.set_pending(&id, false),
                            // Saved elsewhere since (another computer, the
                            // web): a new list now, merged, then it goes
                            // again, so both changes are kept.
                            Err(e) if e == cloud::MOVED_ON => {
                                self.cloud.details_failed = Some(Instant::now());
                                self.cloud.details_due.insert(id, Instant::now());
                                self.cloud.look_soon();
                            }
                            // Not reachable: again in a while (a newer change
                            // goes when it's due), with a new list.
                            Err(_) => {
                                self.cloud.details_failed = Some(Instant::now());
                                self.cloud.details_due.entry(id).or_insert_with(|| Instant::now() + DETAILS_RETRY);
                            }
                        }
                    } else if let Some(id) = what.strip_prefix("collection:").map(str::to_owned) {
                        self.collection_sent(&id, r);
                        continue;
                    } else if what == "held" {
                        // Quietly: said again in a while if it didn't get there.
                        let sent = self.cloud.held_sending.take();
                        if r.is_ok() {
                            self.cloud.held_sent = sent.map(|s| (s, Instant::now()));
                        }
                        continue;
                    } else if let Some(ids) = what.strip_prefix("unload:").map(str::to_owned) {
                        // Didn't go: as it was (the next look says what did).
                        if let Err(e) = r {
                            for id in ids.split(',') {
                                if let Some((path, _)) = self.cloud.index.find(id) {
                                    self.cloud.index.update(&path, |e| e.kept_out = false);
                                }
                                self.mark_deleted(id, false);
                            }
                            self.refresh_clips();
                            self.toast_error(format!("Couldn't delete it from the cloud: {e}"));
                        }
                    } else if let Some(ids) = what.strip_prefix("restore:") {
                        match r {
                            Ok(()) => {
                                let ids: Vec<&str> = ids.split(',').collect();
                                let words = match ids.as_slice() {
                                    [one] => match self.cloud.remote_of(one).map(|c| c.title.clone()).filter(|t| !t.trim().is_empty()) {
                                        Some(t) => format!("{t} is back in your library"),
                                        None => "It's back in your library".to_owned(),
                                    },
                                    many => format!("{} clips are back in your library", many.len()),
                                };
                                self.toast_icon(icon::ARROW_COUNTER_CLOCKWISE, words);
                            }
                            Err(e) => self.toast_error(e),
                        }
                    } else if let Some(id) = what.strip_prefix("wave:") {
                        // Quietly: the clip's fine without one. Marked as
                        // there, not looked for (one a clip, many clips).
                        if r.is_ok()
                            && let Some(c) = self.cloud.remote.as_mut().and_then(|l| l.iter_mut().find(|c| c.id == id))
                        {
                            c.has_wave = true;
                        }
                        continue;
                    } else if let Err(e) = r {
                        self.toast_error(e);
                    }
                    self.cloud.look_soon();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => i += 1,
                Err(_) => {
                    self.cloud.side.remove(i);
                }
            }
        }
    }

    /// Clips in the cloud without a waveform for the web player (backed up
    /// before there were any, or it didn't go up) whose file here is the one
    /// up there: theirs go up, one at a time, never while a game's played.
    fn send_waves(&mut self, ctx: &egui::Context) {
        if self.playing() || self.cloud.side.iter().any(|(w, _)| w.starts_with("wave:")) {
            return;
        }
        let Some(remote) = &self.cloud.remote else { return };
        let next = remote.iter().filter(|r| r.live() && !r.has_wave && !self.cloud.waves_tried.contains(&r.id)).find_map(|r| {
            let (path, e) = self.cloud.index.find(&r.id)?;
            (!e.behind && e.version.is_some() && Version::of(&path) == e.version).then(|| (r.id.clone(), path))
        });
        let Some((id, path)) = next else { return };
        self.cloud.waves_tried.insert(id.clone());
        self.cloud_request(ctx, format!("wave:{id}"), move || cloud::wave_of(&path).and_then(|w| cloud::send_wave(&id, &w)));
    }

    /// Clips just deleted: their cloud copies to Recently deleted, at once
    /// (Undo restores them). One the server didn't take is tried again in a
    /// while.
    fn due_deletes(&mut self, ctx: &egui::Context) {
        self.cloud.index.forget_old_deletes();
        for id in self.cloud.index.unsent_deletes() {
            let what = format!("delete:{id}");
            let waiting = self.cloud.delete_failed.get(&id).is_some_and(|at| at.elapsed() < Duration::from_secs(30));
            if !waiting && !self.cloud.side.iter().any(|(w, _)| *w == what) {
                self.cloud.delete_failed.remove(&id);
                self.cloud_request(ctx, what, move || cloud::delete(&id, false));
            }
        }
    }

    /// The cloud's list says it at once: clip `id` in Recently deleted, or
    /// out of it (the server says so too on its next look).
    fn mark_deleted(&mut self, id: &str, deleted: bool) {
        if let Some(c) = self.cloud.remote.as_mut().and_then(|l| l.iter_mut().find(|c| c.id == id)) {
            c.deleted_at = deleted.then(|| chrono::Utc::now().to_rfc3339());
            c.deleted_everywhere = true;
        }
    }

    /// The same, deleted from the cloud only.
    fn mark_deleted_from_cloud(&mut self, id: &str) {
        if let Some(c) = self.cloud.remote.as_mut().and_then(|l| l.iter_mut().find(|c| c.id == id)) {
            c.deleted_at = Some(chrono::Utc::now().to_rfc3339());
            c.deleted_everywhere = false;
        }
    }

    /// The clips this computer has as they are in the cloud (by id): their
    /// files here are the versions there, deleted from it or not.
    fn held_ids(&self) -> Vec<String> {
        let files: HashMap<&Path, &Clip> = self.clips.iter().filter(|c| !c.cloud_only()).map(|c| (c.path.as_path(), c)).collect();
        let mut ids: Vec<String> =
            self.cloud.index.all().filter_map(|(p, e)| files.get(p.as_path()).filter(|c| !e.behind && e.version == Some(Version::of_clip(c))).map(|_| e.id.clone())).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Say which clips this computer has, when that changed (and once a
    /// day): the web says where a clip stays when it's deleted from the
    /// cloud, and offers that only for a clip a computer has.
    fn send_held(&mut self, ctx: &egui::Context) {
        if self.cloud.remote.is_none() || self.cloud.held_sending.is_some() || !cloud::due(self.cloud.held_checked, Duration::from_secs(10)) {
            return;
        }
        self.cloud.held_checked = Some(Instant::now());
        let ids = self.held_ids();
        if self.cloud.held_sent.as_ref().is_some_and(|(sent, at)| *sent == ids && at.elapsed() < Duration::from_secs(12 * 60 * 60)) {
            return;
        }
        self.cloud.held_sending = Some(ids.clone());
        self.cloud_request(ctx, "held".into(), move || cloud::put_held(&ids));
    }

    /// Clips here whose cloud copies were deleted elsewhere (on another
    /// computer, or the web), or came back: deleted everywhere, the copy here
    /// goes to the Bin; from the cloud only, it stays, not backed up again by
    /// itself (see `cloud_sync::plan_elsewhere`). Every second or so.
    fn deleted_elsewhere(&mut self, ctx: &egui::Context) {
        if !cloud::due(self.cloud.elsewhere_at, Duration::from_secs(1)) {
            return;
        }
        self.cloud.elsewhere_at = Some(Instant::now());
        let Some(remote) = self.cloud.remote.clone() else { return };
        let now = Instant::now();
        let everywhere: HashSet<&str> = remote.iter().filter(|r| r.deleted_at.is_some() && r.deleted_everywhere).map(|r| r.id.as_str()).collect();
        self.cloud.deleted_seen.retain(|id, _| everywhere.contains(id.as_str()));
        for id in &everywhere {
            self.cloud.deleted_seen.entry((*id).to_owned()).or_insert(now);
        }
        let any = remote.iter().any(|r| r.deleted_at.is_some()) || self.cloud.index.all().any(|(_, e)| e.kept_out);
        if !any {
            return;
        }
        let files: HashMap<&Path, &Clip> = self.clips.iter().filter(|c| !c.cloud_only()).map(|c| (c.path.as_path(), c)).collect();
        let open = self.viewer.as_ref().map(|v| v.clip().to_path_buf());
        let entries: Vec<(PathBuf, Entry)> = self.cloud.index.all().filter(|(p, _)| files.contains_key(p.as_path())).map(|(p, e)| (p, e.clone())).collect();
        let mine: Vec<crate::cloud_sync::Mine> = entries
            .iter()
            .map(|(p, e)| {
                let asked = |w: &str| ["restore:", "unload:"].iter().any(|k| w.strip_prefix(k).is_some_and(|ids| ids.split(',').any(|i| i == e.id)));
                let busy = open.as_ref() == Some(p)
                    || self.renders.iter().any(|r| &r.source == p || &r.dest == p)
                    || self.backing_up_soon(p)
                    || self.cloud.down.as_ref().is_some_and(|j| matches!(&j.doing, Doing::Download { to, .. } if to == p))
                    || self.cloud.side.iter().any(|(w, _)| asked(w));
                crate::cloud_sync::Mine { path: p, entry: e, unchanged: files.get(p.as_path()).is_some_and(|c| e.version == Some(Version::of_clip(c))), busy }
            })
            .collect();
        let mut bin = Vec::new();
        for step in crate::cloud_sync::plan_elsewhere(&mine, &remote, &self.cloud.deleted_seen, now) {
            match step {
                crate::cloud_sync::Elsewhere::KeepOut(p) => self.cloud.index.update(&p, |e| e.kept_out = true),
                crate::cloud_sync::Elsewhere::Clear(p) => self.cloud.index.update(&p, |e| e.kept_out = false),
                // The file as the index has it, read again now (not as the
                // library last found it): only then does it go.
                crate::cloud_sync::Elsewhere::Bin(p) => {
                    if self.cloud.index.get(&p).is_some_and(|e| e.version.is_some() && e.version == Version::of(&p)) {
                        bin.push(p);
                    } else {
                        self.cloud.index.update(&p, |e| e.kept_out = true);
                    }
                }
            }
        }
        if !bin.is_empty() {
            self.bin_deleted_elsewhere(&bin);
        }
        // One still waiting its moment: looked at again then.
        if mine.iter().any(|m| self.cloud.deleted_seen.contains_key(&m.entry.id)) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    pub(crate) fn cloud_request(&mut self, ctx: &egui::Context, what: String, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let said = what.clone();
        std::thread::spawn(move || {
            let result = work();
            if let Err(e) = &result {
                log::warn!("cloud: {said} didn't work: {e}");
            }
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.cloud.side.push((what, rx));
    }

    /// A game's being played (or recorded, or streamed): nothing goes up,
    /// and newer versions wait.
    fn playing(&self) -> bool {
        self.rec_state.recording || self.rec_state.streaming || (self.rec_state.clipping && self.clipped_game.is_some())
    }

    /// Whether clips go up by themselves now: the setting's on, there's a
    /// plan, and room.
    fn backing_up(&self) -> bool {
        self.settings.cloud_backup && self.cloud.storage.as_ref().is_some_and(|s| s.writable) && !self.cloud.full
    }

    /// Clips that aren't up (or have changed since), into the queue, newest
    /// first; every few seconds.
    fn queue_backups(&mut self) {
        if !self.backing_up() || !cloud::due(self.cloud.scanned, Duration::from_secs(5)) {
            return;
        }
        self.cloud.scanned = Some(Instant::now());
        let busy = self.cloud.up.as_ref().map(|j| j.doing.clone());
        let mut clips: Vec<&Clip> = self.clips.iter().filter(|c| !c.is_image() && !c.cloud_only()).collect();
        clips.sort_by_key(|c| std::cmp::Reverse(c.modified));
        for c in clips {
            if self.cloud.queue.contains(&c.path) || self.cloud.failed.contains_key(&c.path) || self.cloud.keep_cloud_copy.contains(&c.path) || busy == Some(Doing::BackUp(c.path.clone())) {
                continue;
            }
            // Being saved (an edit): once it's done.
            if self.renders.iter().any(|r| r.dest == c.path || r.source == c.path) {
                continue;
            }
            let up = self.cloud.index.get(&c.path).cloned();
            // A newer version's on its way here: this one isn't what changed.
            // Deleted from the cloud, kept here: not backed up by itself.
            if up.as_ref().is_some_and(|e| e.behind || e.kept_out) {
                continue;
            }
            // Each file as the library last found it (its scan sees a
            // change): a look at all of them, 400 clips, took 15 ms of the
            // window's time every 5 s, a late frame each time, and the
            // clip being played waited for whatever was reading it (see
            // `in_cloud`).
            let now = Version::of_clip(c);
            // Put back from the Bin where it was, as it was: its clip again,
            // not a new one.
            if up.is_none() && self.cloud.index.put_back(&c.path, now).is_some() {
                continue;
            }
            if up.is_none_or(|e| e.version.is_some() && e.version != Some(now)) {
                self.cloud.queue.push_back(c.path.clone());
            }
        }
    }

    /// Clips no longer back up by themselves (the setting's off): those
    /// waiting to go up by themselves don't, and the one going up stops.
    /// Those backed up by hand carry on.
    fn auto_backup_off(&mut self) {
        if self.settings.cloud_backup {
            return;
        }
        let asked = &self.cloud.asked;
        self.cloud.queue.retain(|p| asked.contains(p));
        if let Some(job) = &self.cloud.up
            && let Doing::BackUp(path) = &job.doing
            && !asked.contains(path)
        {
            job.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.cloud.paused = true;
        }
    }

    /// A clip's details, as they go up with it.
    pub(crate) fn cloud_details(&self, clip: &Clip) -> Details {
        let lib = crate::store::library_of(&clip.path);
        let edit_id = clip.id.clone().filter(|id| crate::store::assets_dir(&lib, id).is_dir());
        let collections = self.collections.list().iter().filter(|c| self.collections.contains(&c.id, &clip.path)).map(|c| c.id.clone()).collect();
        let original = edit_id.as_ref().and_then(|id| cloud::Original::of(&crate::store::assets_dir(&lib, id)));
        // How the edit maps the recording's moments onto the clip (the
        // recording's length read from its index: under a millisecond).
        let edit = edit_id.as_ref().and_then(|id| {
            let e = crate::store::load_edit_of(&lib, id)?;
            let recording = original.as_ref().and_then(|(path, _)| media::probe(path).ok()).map_or(e.end, |i| i.duration);
            Some(cloud::EditSpan { parts: e.kept(), recording })
        });
        let original = original.map(|(_, o)| o);
        Details {
            // As its link's page and the web call it ("Ace on Mirage").
            title: crate::links::page_title(clip),
            game: clip.folder.clone(),
            file: clip.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            folder: clip.folder.clone(),
            edit_id,
            moments: crate::moments::of(&clip.path),
            collections,
            original,
            edit,
        }
    }

    fn start_backup(&mut self, ctx: &egui::Context, path: PathBuf) {
        let Some(clip) = self.clips.iter().find(|c| c.path == path && !c.cloud_only()).cloned() else { return };
        let details = self.cloud_details(&clip);
        let replaces = self.cloud.index.get(&path).map(|e| e.id.clone());
        let version = Version::of(&path);
        self.cloud.up = Some(Job::start(ctx, Doing::BackUp(path.clone()), move |p| {
            cloud::back_up(&clip, &details, replaces.as_deref(), p).map(|id| Done::BackedUp { path, id, version, details })
        }));
    }

    /// What's next: up (never mid-game) and down (what was asked for at
    /// once; newer versions of clips here not mid-game).
    fn start_jobs(&mut self, ctx: &egui::Context) {
        let playing = self.playing();
        if playing {
            if let Some(job) = &self.cloud.up
                && let Doing::BackUp(path) = &job.doing
            {
                job.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                let path = path.clone();
                if !self.cloud.queue.contains(&path) {
                    self.cloud.queue.push_front(path);
                }
                self.cloud.paused = true;
            }
        } else if self.cloud.up.is_none()
            && let Some(path) = self.cloud.queue.pop_front()
        {
            self.cloud.paused = false;
            self.start_backup(ctx, path);
        }
        if self.cloud.down.is_none() {
            let next = self.cloud.down_queue.iter().position(|d| !matches!(d, Doing::Download { why: Why::Newer, .. }) || !playing && !self.in_use(d));
            if let Some(doing) = next.and_then(|i| self.cloud.down_queue.remove(i)) {
                self.start_down(ctx, doing);
            }
        }
    }

    /// Whether a newer version can't take a clip's place now: it's open, or
    /// being saved.
    fn in_use(&self, d: &Doing) -> bool {
        let Doing::Download { to, .. } = d else { return false };
        self.viewer.as_ref().is_some_and(|v| v.clip() == to) || self.editor.as_ref().is_some_and(|e| e.clip() == to) || self.renders.iter().any(|r| &r.source == to || &r.dest == to)
    }

    fn start_down(&mut self, ctx: &egui::Context, doing: Doing) {
        let lib = self.settings.output_dir.clone();
        let job = match doing.clone() {
            Doing::Download { id, to, why } => {
                // Dated as its card was: when it was recorded, not today.
                let recorded = self.cloud.remote_of(&id).and_then(Remote::recorded);
                Job::start(ctx, doing, move |p| cloud::download(&id, &lib, &to, recorded, p).map(|(path, details)| Done::Downloaded { id, path, details, why }))
            }
            Doing::Cache(id) => Job::start(ctx, doing, move |p| cloud::cache(&id, CACHE_KEEPS, p).map(|path| Done::Cached { id, path })),
            Doing::BackUp(_) => return,
        };
        self.cloud.down = Some(job);
    }

    fn jobs_done(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.cloud.up.as_ref().and_then(Job::poll) {
            let doing = self.cloud.up.take().map(|j| j.doing);
            if let Some(Doing::BackUp(path)) = &doing
                && !self.cloud.queue.contains(path)
            {
                self.cloud.asked.remove(path);
            }
            self.up_done(doing, r);
        }
        if let Some(r) = self.cloud.down.as_ref().and_then(Job::poll) {
            let job = self.cloud.down.take();
            // Stopped on purpose (it stepped aside, or the editor waiting
            // for it was left): nothing went wrong, and nothing's to be done.
            if r.is_err() && job.as_ref().is_some_and(|j| j.progress.cancelled_now()) {
                return;
            }
            self.down_done(ctx, job.map(|j| j.doing), r);
        }
    }

    fn up_done(&mut self, doing: Option<Doing>, result: Result<Done, String>) {
        match result {
            Ok(Done::BackedUp { path, id, version, details }) if !path.exists() => {
                // Deleted while it went up: its cloud copy goes too (to
                // Recently deleted), as the clip went everywhere.
                let _ = details;
                let _ = version;
                let ctx = self.ctx();
                self.cloud_request(&ctx, format!("gone:{id}"), move || cloud::delete(&id, false));
            }
            Ok(Done::BackedUp { path, id, version, details }) => {
                // When it was last used stays (backing it up isn't using
                // it), or it's now if it's open.
                let used = if self.busy_with(&path) { Some(cloud_now()) } else { self.cloud.index.get(&path).and_then(|e| e.used) };
                // Changed while it went up (put in a collection, say): those
                // go up now.
                let changed = self.clips.iter().find(|c| c.path == path && !c.cloud_only()).is_some_and(|c| !crate::cloud_sync::same_details(&self.cloud_details(c), &details));
                self.cloud.index.set(&path, Entry { id: id.clone(), version, synced: Some(details), used, behind: false, kept_out: false });
                if changed {
                    self.details_due(&id, Duration::ZERO);
                }
                self.cloud.look_soon();
            }
            Ok(_) => {}
            // Stopped for a game (it's in the queue again), or as clips
            // stopped backing up by themselves.
            Err(_) if self.cloud.paused => {}
            Err(e) => {
                let Some(Doing::BackUp(path)) = doing else { return };
                let title = self.clips.iter().find(|c| c.path == path).map(Clip::title).unwrap_or_default();
                self.cloud.failed.insert(path, e.clone());
                if e.contains("full") {
                    if !self.cloud.full {
                        self.toast_error("Your cloud storage is full. Clips stay on this computer until there's room");
                    }
                    self.cloud.full = true;
                    self.cloud.queue.clear();
                    self.cloud.asked.clear();
                } else if !e.is_empty() {
                    self.toast_error(format!("Couldn't back up {title}: {e}"));
                }
            }
        }
    }

    fn down_done(&mut self, ctx: &egui::Context, doing: Option<Doing>, result: Result<Done, String>) {
        match result {
            Ok(Done::Downloaded { id, path, details, why }) => {
                // The editor waiting for it opens it.
                let editing = self.editor.as_ref().is_some_and(|e| e.downloading_id() == Some(id.as_str()));
                // Renamed or moved while it came down: it goes where its card
                // is now (where it came down, its old name would go up again).
                let path = match self.clips.iter().find(|c| c.cloud_only() && c.cloud.as_deref() == Some(id.as_str())) {
                    Some(c) if c.path != path && !c.path.exists() => {
                        let to = c.path.clone();
                        match to.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| crate::clips::rename(&path, &to)) {
                            Ok(()) => to,
                            Err(e) => {
                                log::warn!("cloud: {id} came down as {}, and couldn't go where it is now, {}: {e:#}", path.display(), to.display());
                                path
                            }
                        }
                    }
                    _ => path,
                };
                // What it was opened for, kept: Keep on this computer counts
                // from now.
                let before = self.cloud.index.get(&path).cloned();
                let used = if why == Why::Newer { before.as_ref().and_then(|e| e.used) } else { Some(cloud_now()) };
                // A newer version in place of the one here: its details are
                // still agreed on as they were, so what changed here since
                // is merged into its (just below).
                let synced = if why == Why::Newer { before.and_then(|e| e.synced).unwrap_or_else(|| details.clone()) } else { details.clone() };
                self.cloud.index.set(&path, Entry { id, version: Version::of(&path), synced: Some(synced), used, behind: false, kept_out: false });
                if why != Why::Newer {
                    crate::moments::put(&path, details.moments.clone());
                    self.put_in_cloud_collections(&path, &details.collections);
                }
                self.refresh_clips();
                if editing {
                    if let Some(ed) = &mut self.editor {
                        ed.arrived(ctx, &path);
                    }
                    return;
                }
                match why {
                    Why::Asked => self.toast_icon(icon::CLOUD_CHECK, format!("{} is on this computer", details.title)),
                    // The editor was left as it finished: nothing to say.
                    Why::Edit => {}
                    Why::Newer => self.sync_details(ctx),
                }
            }
            Ok(Done::Cached { id, path }) => {
                // Playing it from the cloud: on from its copy here, where it is.
                if let Some(v) = &mut self.viewer
                    && v.cloud_id() == Some(id.as_str())
                {
                    v.play_from(ctx, &path);
                }
            }
            Ok(Done::BackedUp { .. }) => {}
            Err(e) => match doing {
                // The editor waiting for it says why.
                Some(Doing::Download { id, .. }) if self.editor.as_ref().is_some_and(|ed| ed.downloading_id() == Some(id.as_str())) => {
                    if let Some(ed) = &mut self.editor {
                        ed.not_downloaded(e);
                    }
                }
                Some(Doing::Download { why, to, .. }) if why != Why::Newer => {
                    let title = self.clips.iter().find(|c| c.path == to).map(Clip::title).unwrap_or_else(|| "it".into());
                    self.toast_error(format!("Couldn't download {title}: {e}"));
                }
                _ => {}
            },
        }
    }

    /// Put a clip that came down in the collections its details say (by
    /// id, or by name from before collections were kept in the cloud).
    pub(crate) fn put_in_cloud_collections(&mut self, path: &Path, entries: &[String]) {
        for id in self.collection_ids(entries) {
            self.collections.add(&id, &[path.to_path_buf()]);
        }
    }

    /// Clips here the cloud has newer versions of: into the queue, to take
    /// their places.
    fn queue_newer(&mut self) {
        // Not one that's in Recently deleted (deleted after it was made):
        // what's here then is the deleted clip's to keep or put in the Bin.
        let behind: Vec<(PathBuf, String)> =
            self.cloud.index.all().filter(|(_, e)| e.behind && self.cloud.remote_of(&e.id).is_some_and(Remote::live)).map(|(p, e)| (p, e.id.clone())).collect();
        for (to, id) in behind {
            let doing = Doing::Download { id, to, why: Why::Newer };
            if !self.cloud.down_queue.contains(&doing) && self.cloud.down.as_ref().is_none_or(|j| j.doing != doing) {
                self.cloud.down_queue.push_back(doing);
            }
        }
    }

    /// Clips made smaller to free up room, once they're saved: their cloud
    /// copies stay as they are.
    fn made_smaller(&mut self) {
        if self.cloud.keep_cloud_copy.is_empty() {
            return;
        }
        let done: Vec<PathBuf> = self.cloud.keep_cloud_copy.iter().filter(|p| !self.renders.iter().any(|r| &r.source == *p)).cloned().collect();
        for p in done {
            self.cloud.keep_cloud_copy.remove(&p);
            self.cloud.index.same_clip(&p);
        }
    }

    /// These clips are about to be made smaller (Free up space): the cloud
    /// keeps the copies it has.
    pub(crate) fn keep_cloud_copies(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if self.in_cloud(&p) {
                self.cloud.keep_cloud_copy.insert(p);
            }
        }
    }

    /// The library's clips that are only in the cloud, as cards: where each
    /// was when it was last here (else where its details put it), clear of
    /// the files that are here.
    pub(crate) fn cloud_only_clips(&self, here: &[Clip]) -> Vec<Clip> {
        let Some(remote) = &self.cloud.remote else { return Vec::new() };
        if !self.account.signed_in() {
            return Vec::new();
        }
        let lib = self.cloud.index.library().to_path_buf();
        let mut taken: HashSet<PathBuf> = here.iter().map(|c| c.path.clone()).collect();
        let here_ids = self.cloud.index.ids();
        let mut out = Vec::new();
        for r in remote.iter().filter(|r| r.live()) {
            if here_ids.contains(r.id.as_str()) || self.cloud.index.deleting(&r.id) {
                continue;
            }
            let meta = r.meta.clone().unwrap_or_default();
            let home = self.cloud.index.home_of(&r.id).unwrap_or_else(|| home_in_library(&lib, &meta, &r.title));
            let path = cloud::free_name_among(&home, |p| taken.contains(p) || p.exists());
            taken.insert(path.clone());
            let folder = path.parent().filter(|d| *d != lib).and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned());
            let recorded = r.recorded().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push(Clip {
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                modified: recorded,
                created: None,
                size_bytes: (r.size - r.original_size).max(0) as u64,
                id: None,
                original: None,
                folder,
                kept_bytes: r.original_size.max(0) as u64,
                cloud: Some(r.id.clone()),
                path,
            });
        }
        out
    }

    /// The mark on a clip's card, with cloud storage: only what isn't as
    /// usual, in words. As usual, no mark: backed up while clips back up by
    /// themselves, only on this computer while they don't (then the ones
    /// backed up say so). Where a clip is, here or only in the cloud, isn't
    /// marked: the library's views show it, and its size says it on hover
    /// ([`Self::where_tip`]). Marked: going up or coming down (how far, and a
    /// bar), waiting to go up, and not backed up (why: a failure in amber).
    pub(crate) fn cloud_mark(&self, clip: &Clip) -> Option<CloudMark> {
        let pct = |f: f32| ((f * 100.0) as u32).min(99);
        let mark = |glyph: &'static str, words: String, tip: &str, warn: bool, progress: Option<f32>| Some(CloudMark { glyph, words, tip: tip.to_owned(), warn, progress });
        if let Some(job) = &self.cloud.up
            && job.doing == Doing::BackUp(clip.path.clone())
        {
            let f = job.progress.fraction();
            return mark(icon::CLOUD_ARROW_UP, format!("{}%", pct(f)), "Backing up to the cloud", false, Some(f));
        }
        if let Some(job) = &self.cloud.down
            && matches!(&job.doing, Doing::Download { id, to, why } if (*to == clip.path || clip.cloud.as_ref() == Some(id)) && *why != Why::Newer)
            && !job.progress.cancelled_now()
        {
            let f = job.progress.fraction();
            return mark(icon::CLOUD_ARROW_DOWN, format!("{}%", pct(f)), "Downloading to this computer", false, Some(f));
        }
        // Screenshots stay here; a clip only in the cloud is in it.
        if clip.cloud_only() || clip.is_image() {
            return None;
        }
        if let Some(why) = self.cloud.failed.get(&clip.path) {
            return mark(icon::WARNING, "Not backed up".into(), &format!("Didn't back up: {why}. Back up (in its menu) tries again"), true, None);
        }
        let waiting = |tip: &str| mark(icon::CLOUD_ARROW_UP, "Waiting".into(), tip, false, None);
        if self.cloud.queue.contains(&clip.path) {
            return waiting(if self.playing() { "Backs up when you're done playing" } else { "Backs up in a moment" });
        }
        let up = self.backed_up(clip);
        let auto = self.can_back_up() && self.settings.cloud_backup;
        match (auto, up) {
            (true, true) | (false, false) => None,
            (false, true) => mark(icon::CLOUD_CHECK, "Backed up".into(), "On this computer and in the cloud", false, None),
            (true, false) => {
                let e = self.cloud.index.get(&clip.path);
                if e.is_some_and(|e| e.kept_out) {
                    return mark(icon::CLOUD_SLASH, "Not backed up".into(), "Not backed up: it was deleted from the cloud. Back up (in its menu) puts it back", false, None);
                }
                // A newer version on its way here, or an edit being saved (its
                // card says so), or made smaller with its cloud copy kept:
                // nothing to say. Else it's about to be found, and goes up.
                let busy = e.is_some_and(|e| e.behind) || self.cloud.keep_cloud_copy.contains(&clip.path) || self.renders.iter().any(|r| r.dest == clip.path || r.source == clip.path);
                if busy { None } else { waiting("Backs up in a moment") }
            }
        }
    }

    /// Whether the clip here is in the cloud as it is now (as the library
    /// last found its file).
    pub(crate) fn backed_up(&self, clip: &Clip) -> bool {
        self.cloud.index.get(&clip.path).is_some_and(|e| e.version == Some(Version::of_clip(clip)) && self.cloud.remote.as_ref().is_some_and(|r| r.iter().any(|c| c.id == e.id && c.live())))
    }

    /// Where a clip is, in words, said on hover over its size: only in the
    /// cloud, here and in the cloud, or (with cloud storage) only here.
    pub(crate) fn where_tip(&self, clip: &Clip) -> Option<&'static str> {
        if clip.cloud_only() {
            return Some("Only in the cloud: it plays from there. Download keeps it on this computer");
        }
        if clip.is_image() {
            return self.can_back_up().then_some("Screenshots stay on this computer");
        }
        if self.backed_up(clip) {
            return Some("On this computer and in the cloud");
        }
        self.can_back_up().then_some("Only on this computer")
    }

    /// The library's backup in a line (the foot of the Clips panel), with
    /// cloud storage: clips going up, ones that didn't, or how many are
    /// backed up. Its icon and words, what it means, and whether it's a
    /// warning.
    pub(crate) fn backup_summary(&self) -> Option<(&'static str, String, &'static str, bool)> {
        if !self.can_back_up() {
            return None;
        }
        let clips: Vec<&Clip> = self.clips.iter().filter(|c| !c.is_image()).collect();
        let n = clips.len();
        if n == 0 {
            return None;
        }
        let words = |n: usize| if n == 1 { "1 clip".to_owned() } else { format!("{n} clips") };
        let going = self.cloud.queue.len() + usize::from(self.cloud.up.as_ref().is_some_and(|j| matches!(j.doing, Doing::BackUp(_))));
        if going > 0 {
            return Some((icon::CLOUD_ARROW_UP, format!("Backing up {}", words(going)), "One at a time, never while you're playing", false));
        }
        let failed = clips.iter().filter(|c| self.cloud.failed.contains_key(&c.path)).count();
        if failed > 0 {
            return Some((icon::WARNING, format!("{} didn't back up", words(failed)), "Their cards say why. Back up, in a clip's menu, tries again", true));
        }
        // Each clip's check, against the cloud's clips found once.
        let live: HashSet<&str> = self.cloud.remote.as_ref().map(|r| r.iter().filter(|c| c.live()).map(|c| c.id.as_str()).collect()).unwrap_or_default();
        let up = clips.iter().filter(|c| c.cloud_only() || self.cloud.index.get(&c.path).is_some_and(|e| e.version == Some(Version::of_clip(c)) && live.contains(e.id.as_str()))).count();
        let (glyph, text) = if up == n { (icon::CLOUD_CHECK, format!("All {} backed up", words(n))) } else { (icon::CLOUD, format!("{up} of {} backed up", words(n))) };
        Some((glyph, text, "Cloud storage, in Settings", false))
    }

    /// A cloud-only card's picture: asked for from the cloud the first time
    /// it's shown, then kept with the others.
    pub(crate) fn want_cloud_thumb(&mut self, ctx: &egui::Context, clip: &Clip) {
        let Some(id) = &clip.cloud else { return };
        if self.cloud.pictured.contains(id) {
            return;
        }
        if let Some(rx) = self.cloud.thumbs.get(id) {
            match rx.try_recv() {
                Ok(jpeg) => {
                    self.cloud.thumbs.remove(id);
                    let secs = self.cloud.remote_of(id).map(|r| Duration::from_millis(r.duration_ms.max(0) as u64));
                    if let Some(jpeg) = jpeg {
                        self.thumbs.put(clip, &jpeg, secs);
                    }
                    // Without a picture in the cloud, it's asked for once.
                    self.cloud.pictured.insert(id.clone());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => {
                    self.cloud.thumbs.remove(id);
                }
            }
            return;
        }
        if crate::thumbs::cached_jpeg(clip).is_some() {
            self.cloud.pictured.insert(id.clone());
            return;
        }
        // At most a few at once.
        if self.cloud.thumbs.len() >= 4 {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (i, ctx2) = (id.clone(), ctx.clone());
        std::thread::spawn(move || {
            let small = cloud::picture(&i).ok().and_then(|bytes| crate::thumbs::small_jpeg(&bytes));
            let _ = tx.send(small);
            ctx2.request_repaint();
        });
        self.cloud.thumbs.insert(id.clone(), rx);
    }

    /// Whether a clip is in the cloud as it is here: up, not changed since,
    /// and there now (as the server last said). Only then can its room here
    /// be freed.
    ///
    /// Looks at the file again (its size and date): for what's done once.
    /// What's drawn every frame asks [`Self::backed_up`]: on Windows a look
    /// at a clip's file waits while another thread is reading it, and the
    /// player's decoders read it from a hard drive 50-230 ms at a time
    /// (measured, 2026-12-07); asked every frame of the player page, that
    /// froze the picture as long, again and again.
    pub(crate) fn in_cloud(&self, path: &Path) -> bool {
        let Some(e) = self.cloud.index.get(path) else { return false };
        e.version.is_some() && e.version == Version::of(path) && self.cloud.remote.as_ref().is_some_and(|r| r.iter().any(|c| c.id == e.id && c.live()))
    }

    /// Whether clips can be backed up from here now: there's a plan. Never
    /// from a development test instance (`HASTECLIP_OPEN_VIEWER` and the
    /// like, which saves no settings) to the real cloud: one on a scratch
    /// library started backing up the copies it played, as new clips of
    /// the account's. To a development server (`HASTECLIP_API`) it may.
    pub(crate) fn can_back_up(&self) -> bool {
        (self.persist_settings || cloud::other_server()) && self.cloud.storage.as_ref().is_some_and(|s| s.writable)
    }

    /// Whether a clip is going up, or waiting to.
    fn backing_up_soon(&self, path: &Path) -> bool {
        self.cloud.queue.iter().any(|p| p == path) || self.cloud.up.as_ref().is_some_and(|j| j.doing == Doing::BackUp(path.to_path_buf()))
    }

    /// Whether "Back up" is offered for a clip: there's a plan, it's here,
    /// and it isn't up as it is, or on its way.
    pub(crate) fn can_back_up_clip(&self, clip: &Clip) -> bool {
        self.can_back_up() && !clip.cloud_only() && !clip.is_image() && !self.backed_up(clip) && !self.backing_up_soon(&clip.path)
    }

    /// Whether "Keep only in the cloud" is offered for a clip: it's here, in
    /// the cloud as it is, with a plan (once a plan ends, the cloud's copies
    /// go: nothing's taken off here then).
    pub(crate) fn can_keep_only_in_cloud(&self, clip: &Clip) -> bool {
        !clip.cloud_only() && self.can_back_up() && self.backed_up(clip)
    }

    /// Back these clips up now (whatever the setting). One deleted from the
    /// cloud and kept here comes back out of Recently deleted, if it's there
    /// as it is here; otherwise it goes up again.
    pub(crate) fn back_up(&mut self, paths: &[PathBuf]) {
        // What the cloud has isn't known yet (just started): once it is,
        // one in Recently deleted comes back out instead of going up again.
        if self.cloud.remote.is_none() {
            self.cloud.back_up_waiting.extend(paths.iter().cloned());
            self.cloud.look_soon();
            return;
        }
        let ctx = self.ctx();
        for p in paths {
            self.cloud.failed.remove(p);
            let here = self.clips.iter().any(|c| &c.path == p && !c.cloud_only());
            if !here || self.in_cloud(p) || self.backing_up_soon(p) {
                continue;
            }
            let entry = self.cloud.index.get(p).cloned();
            self.cloud.index.update(p, |e| e.kept_out = false);
            if let Some(e) = entry
                && e.version.is_some()
                && e.version == Version::of(p)
                && self.cloud.remote_of(&e.id).is_some_and(|r| r.state == "ready" && r.deleted_at.is_some())
            {
                self.restore(&ctx, e.id);
                continue;
            }
            self.cloud.queue.push_front(p.clone());
            self.cloud.asked.insert(p.clone());
        }
        self.cloud.full = false;
    }

    /// Whether "Delete from cloud…" is offered for a clip: it's here and in
    /// the cloud as it is, or it's only in the cloud and another of the
    /// account's computers has it (it stays there).
    pub(crate) fn can_delete_from_cloud(&self, clip: &Clip) -> bool {
        match &clip.cloud {
            Some(id) => self.cloud.remote_of(id).is_some_and(|r| r.live() && !r.held_on.is_empty()),
            None => !clip.is_image() && self.backed_up(clip),
        }
    }

    /// Where a clip deleted from the cloud stays: "this computer", or the
    /// other computers that have it.
    pub(crate) fn kept_on(&self, clip: &Clip) -> String {
        match clip.cloud.as_ref().and_then(|id| self.cloud.remote_of(id)) {
            Some(r) => crate::inspector_ui::and_list(&r.held_on),
            None => "this computer".into(),
        }
    }

    /// Remove clips from the cloud only: into Recently deleted there, kept
    /// on the computers that have them (here, for those here, where they
    /// aren't backed up again by themselves). At once, with no question: the
    /// toast says what happened and offers Undo. The server takes it only for
    /// a clip a computer has said it has: this computer says so first.
    pub(crate) fn delete_from_cloud(&mut self, paths: &[PathBuf]) {
        let ctx = self.ctx();
        let mut ids = Vec::new();
        let mut kept = Vec::new();
        let (mut here, mut linked) = (false, 0);
        for p in paths {
            let Some(clip) = self.clips.iter().find(|c| &c.path == p).cloned() else { continue };
            if !self.can_delete_from_cloud(&clip) {
                continue;
            }
            let id = match &clip.cloud {
                Some(id) => id.clone(),
                None => {
                    let Some(e) = self.cloud.index.get(p) else { continue };
                    let id = e.id.clone();
                    self.cloud.index.update(p, |e| e.kept_out = true);
                    id
                }
            };
            kept.push(self.kept_on(&clip));
            here |= !clip.cloud_only();
            if self.links.get(p).is_some_and(|l| l.cloud.is_some()) || self.cloud.remote_of(&id).is_some_and(|r| r.link.is_some()) {
                linked += 1;
            }
            self.mark_deleted_from_cloud(&id);
            ids.push(id);
        }
        if ids.is_empty() {
            return;
        }
        let held = self.held_ids();
        self.cloud.held_sent = Some((held.clone(), Instant::now()));
        let what = format!("unload:{}", ids.join(","));
        let sending = ids.clone();
        self.cloud_request(&ctx, what, move || {
            cloud::put_held(&held)?;
            sending.iter().try_for_each(|id| cloud::delete_from_cloud(id))
        });
        self.refresh_clips();
        kept.sort();
        kept.dedup();
        let stays = match (ids.len(), kept.as_slice()) {
            (1, [on]) => format!("It stays on {on}"),
            (_, [on]) => format!("They stay on {on}"),
            _ => "They stay on the computers that have them".to_owned(),
        };
        let one = ids.len() == 1;
        let what = if one { "it".to_owned() } else { format!("{} clips", ids.len()) };
        let unsafe_now = if !here { "" } else if one { ", and isn't backed up now" } else { ", and aren't backed up now" };
        let links = match (linked, one) {
            (0, _) => "",
            (_, true) => ". Its link stopped working",
            (1, false) => ". One's link stopped working",
            _ => ". Their links stopped working",
        };
        self.toast_action(icon::CLOUD, format!("Removed {what} from the cloud. {stays}{unsafe_now}{links}"), "Undo", crate::shell::ToastAction::Restore(ids));
    }

    /// Whether clips are on their way to the cloud only (see
    /// [`Self::keep_only_in_cloud`]).
    pub(crate) fn leaving_for_cloud(&self) -> bool {
        self.cloud.removing.is_some()
    }

    /// Free the room these clips take here, keeping them in the library from
    /// the cloud: once the server says, now, that it has them as they are
    /// here.
    pub(crate) fn keep_only_in_cloud(&mut self, paths: &[PathBuf]) {
        let paths: Vec<PathBuf> = paths.iter().filter(|p| self.clips.iter().any(|c| &c.path == *p && !c.cloud_only())).cloned().collect();
        if paths.is_empty() {
            return;
        }
        match &mut self.cloud.removing {
            Some(r) => {
                r.asked = Instant::now();
                r.paths.extend(paths);
            }
            None => self.cloud.removing = Some(Removing { asked: Instant::now(), paths }),
        }
        self.cloud.look_soon();
    }

    /// The server's just said what it has: off this computer, for good, the
    /// clips it has as they are here.
    fn finish_removing(&mut self, paths: &[PathBuf]) {
        let (sure, not): (Vec<PathBuf>, Vec<PathBuf>) = paths.iter().cloned().partition(|p| self.in_cloud(p));
        if !sure.is_empty() {
            self.delete_as(&sure, crate::library::Deleting::Download);
        }
        match not.len() {
            0 => {}
            1 if sure.is_empty() => self.toast_error("It's still here: the cloud doesn't have it as it is now. It goes up first"),
            n => self.toast_error(format!("{n} clips are still here: the cloud doesn't have them as they are now. They go up first")),
        }
    }

    /// Bring clips that are only in the cloud to this computer, to stay.
    pub(crate) fn download_clips(&mut self, paths: &[PathBuf]) {
        for p in paths {
            let Some(id) = self.clips.iter().find(|c| &c.path == p).and_then(|c| c.cloud.clone()) else { continue };
            let doing = Doing::Download { id, to: p.clone(), why: Why::Asked };
            if !self.cloud.down_queue.contains(&doing) && self.cloud.down.as_ref().is_none_or(|j| j.doing != doing) {
                // What was asked for first, before newer versions coming by
                // themselves.
                let at = self.cloud.down_queue.iter().position(|d| matches!(d, Doing::Download { why: Why::Newer, .. })).unwrap_or(self.cloud.down_queue.len());
                self.cloud.down_queue.insert(at, doing);
            }
        }
    }

    /// Clips dragged out that are only in the cloud: there's no file here to
    /// hand over yet. Download, on the toast, brings them here.
    pub(crate) fn only_in_cloud_toast(&mut self, clips: Vec<PathBuf>) {
        let words = match clips.len() {
            0 => return,
            1 => "It's only in the cloud. Download it to drag it out".to_owned(),
            n => format!("{n} clips are only in the cloud. Download them to drag them out"),
        };
        self.toast_action(icon::CLOUD_ARROW_DOWN, words, "Download", crate::shell::ToastAction::Download(clips));
    }

    /// Bring cloud clip `id` (only in the cloud, at `path`) to this
    /// computer for the editor, which waits for it: before anything else
    /// that comes down. Its own copy to play from, coming down as it was
    /// played, carries on: the download takes it from there (see
    /// `cloud::download`). What else came down by itself (another clip's
    /// copy to play from, a newer version) steps aside for it.
    pub(crate) fn download_to_edit(&mut self, path: &Path, id: &str) {
        let this = |d: &Doing| matches!(d, Doing::Download { id: i, .. } if i == id);
        // Coming down already (and not being stopped): it carries on.
        if self.cloud.down.as_ref().is_some_and(|j| this(&j.doing) && !j.progress.cancelled_now()) {
            return;
        }
        // Its copy to play from, not started: the clip comes down instead.
        self.cloud.down_queue.retain(|d| !matches!(d, Doing::Cache(c) if c == id));
        // Asked for already (Download): that one goes first, still to stay.
        let asked = self.cloud.down_queue.iter().position(this).and_then(|i| self.cloud.down_queue.remove(i));
        self.cloud.down_queue.push_front(asked.unwrap_or_else(|| Doing::Download { id: id.to_owned(), to: path.to_path_buf(), why: Why::Edit }));
        if let Some(j) = &self.cloud.down
            && (matches!(&j.doing, Doing::Cache(c) if c != id) || matches!(j.doing, Doing::Download { why: Why::Newer, .. }))
            && !j.progress.cancelled_now()
        {
            j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            // A newer version comes after; a copy to play from is asked for
            // again if it's played.
            if matches!(j.doing, Doing::Download { .. }) {
                self.cloud.down_queue.push_back(j.doing.clone());
            }
        }
    }

    /// The editor waiting for cloud clip `id` was left before it was here:
    /// its download stops, unless it was asked for (Download).
    pub(crate) fn stop_download_to_edit(&mut self, id: &str) {
        let for_edit = |d: &Doing| matches!(d, Doing::Download { id: i, why: Why::Edit, .. } if i == id);
        self.cloud.down_queue.retain(|d| !for_edit(d));
        if let Some(j) = &self.cloud.down
            && for_edit(&j.doing)
        {
            log::info!("cloud: the editor waiting for {id} was left: its download stops");
            j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// How the clip the editor waits for is coming down, if it waits for
    /// one. Nothing bringing it (stopped by something else), it's asked
    /// for again.
    pub(crate) fn edit_coming(&mut self) -> Option<crate::editor::Coming> {
        use std::sync::atomic::Ordering::Relaxed;
        let ed = self.editor.as_ref()?;
        let id = ed.downloading_id()?.to_owned();
        let this = |d: &Doing| matches!(d, Doing::Download { id: i, .. } if *i == id);
        if let Some(j) = &self.cloud.down
            && !j.progress.cancelled_now()
        {
            let p = &j.progress;
            let (got, total) = (p.sent.load(Relaxed), p.total.load(Relaxed));
            if this(&j.doing) {
                return Some(crate::editor::Coming::Going { got, total, left: p.left() });
            }
            // Its copy to play from, still coming down: the download takes
            // it from there, so it's counted, of all that comes (an edited
            // clip's original and edit too, which the cloud's list adds up).
            if matches!(&j.doing, Doing::Cache(c) if *c == id) {
                let all = if total == 0 { 0 } else { total + self.cloud.remote_of(&id).map_or(0, |r| (r.size.max(0) as u64).saturating_sub(total)) };
                return Some(crate::editor::Coming::Going { got, total: all, left: p.left_of(all) });
            }
        }
        if !self.cloud.down_queue.iter().any(this) {
            let clip = ed.clip().to_path_buf();
            self.download_to_edit(&clip, &id);
        }
        // A download that was asked for is on first; else it starts in a
        // moment (what's on now is stopping for it, or was its copy to play
        // from, just here).
        let asked = self.cloud.down.as_ref().is_some_and(|j| matches!(j.doing, Doing::Download { why: Why::Asked | Why::Edit, .. }) && !j.progress.cancelled_now());
        Some(if asked { crate::editor::Coming::Queued } else { crate::editor::Coming::Going { got: 0, total: 0, left: None } })
    }

    /// A viewer for a clip only in the cloud: from its copy here if it was
    /// played before, else from the cloud at once while a copy comes down.
    pub(crate) fn cloud_viewer(&mut self, clip: &Path, id: &str, resume: Option<crate::viewer::Resume>, handoff: crate::handoff::Handoff) -> crate::viewer::Viewer {
        if let Some(copy) = cloud::cached(id) {
            return crate::viewer::Viewer::open_cloud(&self.ctx(), clip, id, Some(copy), resume, handoff);
        }
        let doing = Doing::Cache(id.to_owned());
        // Only the clip open now: one skipped past isn't fetched.
        self.cloud.down_queue.retain(|d| !matches!(d, Doing::Cache(_)));
        let coming = self.cloud.down.as_ref().is_some_and(|j| (j.doing == doing || matches!(&j.doing, Doing::Download { id: i, .. } if i == id)) && !j.progress.cancelled_now());
        if !coming {
            self.cloud.down_queue.push_front(doing);
        }
        crate::viewer::Viewer::open_cloud(&self.ctx(), clip, id, None, resume, handoff)
    }

    /// Undo put a clip back: its cloud copy comes out of Recently deleted
    /// (if it got there).
    /// `entry`: its place in the cloud's index when it was deleted (and
    /// whether it had a file here). Its record there gone (Undo after the
    /// delete was long sent, or a delete made elsewhere), that's put back,
    /// and its cloud copy comes out of Recently deleted all the same.
    pub(crate) fn cloud_undeleted(&mut self, path: &Path, entry: Option<(Entry, bool)>) {
        let ctx = self.ctx();
        match self.cloud.index.undeleted(path) {
            Some((id, true)) => self.restore(&ctx, id),
            Some((_, false)) => {}
            None => {
                if let Some((e, file)) = entry {
                    let id = e.id.clone();
                    if file {
                        self.cloud.index.set(path, Entry { kept_out: false, ..e });
                    }
                    if self.cloud.remote_of(&id).is_some_and(|r| r.deleted_at.is_some()) {
                        self.restore(&ctx, id);
                    }
                }
            }
        }
    }

    /// A clip was renamed or moved: what's kept of it in the cloud's index
    /// follows (the cloud is told after, by [`App::push_details`]).
    pub(crate) fn follow_cloud(&mut self, from: &Path, to: &Path) {
        self.cloud.index.follow(from, to);
        if let Some(id) = self.clips.iter().find(|c| c.path == from).and_then(|c| c.cloud.clone()) {
            let place = place_in_library(&self.settings.output_dir, to);
            self.cloud.index.set_home(&id, to, place);
        }
    }

    /// A clip's details changed here (its name, folder, collections or
    /// markers): the cloud's copy gets them too, in a moment (more changes
    /// meanwhile go with them).
    pub(crate) fn push_details(&mut self, path: &Path) {
        let Some(clip) = self.clips.iter().find(|c| c.path == path) else { return };
        let id = match clip.cloud.clone() {
            Some(id) => {
                // Only in the cloud: its card stays where it is now.
                let place = place_in_library(&self.settings.output_dir, path);
                self.cloud.index.set_home(&id, path, place);
                id
            }
            None => match self.cloud.index.get(path) {
                Some(e) => e.id.clone(),
                // Not up yet: its details go up with it.
                None => return,
            },
        };
        self.details_due(&id, DETAILS_WAIT);
    }

    /// Clip `id`'s details are to go up, `wait` from now.
    pub(crate) fn details_due(&mut self, id: &str, wait: Duration) {
        self.cloud.index.set_pending(id, true);
        self.cloud.details_due.insert(id.to_owned(), Instant::now() + wait);
    }

    /// Details that are due go up: each clip's as they are now, a few clips
    /// at a time, and one request at a time for a clip (they land in the
    /// order they were made).
    fn send_details(&mut self, ctx: &egui::Context) {
        // Not before the list's in: the details of a clip only in the cloud
        // are the list's, with what changed here.
        if self.cloud.remote.is_none() {
            return;
        }
        let now = Instant::now();
        let mut going = self.cloud.side.iter().filter(|(w, _)| w.starts_with("details:")).count();
        let due: Vec<String> =
            self.cloud.index.pending().filter(|id| !self.cloud.pushing(id) && self.cloud.details_due.get(*id).is_none_or(|t| *t <= now)).map(str::to_owned).collect();
        // A new list first (merged as it comes in): then they go.
        if !due.is_empty() && !self.cloud.list_fresh() {
            if self.cloud.looking.is_none() && self.cloud.looked.is_none_or(|t| t.elapsed() >= DETAILS_RETRY) {
                self.cloud.look_soon();
                ctx.request_repaint();
            }
            ctx.request_repaint_after(DETAILS_RETRY);
            return;
        }
        for id in due {
            if going >= DETAILS_AT_ONCE {
                // The rest when one's done (that wakes the app).
                return;
            }
            self.cloud.details_due.remove(&id);
            match self.outgoing(&id) {
                Outgoing::Send(details) => {
                    let details = *details;
                    self.cloud.details_sent.insert(id.clone(), details.clone());
                    let i = id.clone();
                    // Made from the cloud's details as the list has them.
                    let version = self.cloud.remote_of(&id).map(|r| r.meta_version);
                    self.cloud_request(ctx, format!("details:{id}"), move || cloud::rename(&i, &details, version));
                    going += 1;
                }
                Outgoing::Wait => {
                    self.cloud.details_due.insert(id, now + DETAILS_RETRY);
                }
                Outgoing::Done => self.cloud.index.set_pending(&id, false),
            }
        }
        // Woken for the next one that's waiting.
        let next = self.cloud.index.pending().filter(|id| !self.cloud.pushing(id)).filter_map(|id| self.cloud.details_due.get(id)).min().copied();
        if let Some(at) = next {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }

    /// What clip `id`'s details are to send now: the clip's as they are
    /// here, or for one only in the cloud, the cloud's with what changed
    /// here.
    fn outgoing(&self, id: &str) -> Outgoing {
        if let Some(clip) = self.clips.iter().find(|c| c.cloud.as_deref() == Some(id)) {
            let Some(r) = self.cloud.remote_of(id).filter(|r| r.live()) else { return Outgoing::Done };
            let theirs = r.meta.clone().unwrap_or_default();
            let known = r.meta.is_some();
            // Changed in the cloud too since it was agreed on: both, once
            // that's merged into the card (sending this would undo it).
            // Agreed on by collection id (the cloud's may say them by name).
            let theirs_by_id = self.with_collection_ids(theirs.clone());
            if known && self.cloud.index.home_synced(id).is_some_and(|s| !crate::cloud_sync::same_details(&self.with_collection_ids(s.clone()), &theirs_by_id)) {
                return Outgoing::Wait;
            }
            let ours = self.card_details(clip, &theirs);
            return if known && crate::cloud_sync::same_details(&theirs, &ours) { Outgoing::Done } else { Outgoing::Send(Box::new(ours)) };
        }
        let Some((path, entry)) = self.cloud.index.find(id) else { return Outgoing::Done };
        // Its new version's on its way down: what changed here is merged
        // into it once it's here (see `sync_details`).
        if entry.behind {
            return Outgoing::Wait;
        }
        let Some(clip) = self.clips.iter().find(|c| c.path == path && !c.cloud_only()) else { return Outgoing::Done };
        // Not in the list yet (just up) is fine; in Recently deleted, it's not.
        let remote = self.cloud.remote_of(id);
        if remote.is_some_and(|r| !r.live()) {
            return Outgoing::Done;
        }
        let theirs = remote.and_then(|r| r.meta.as_ref());
        // Changed on another computer too, since they were last agreed on:
        // both, once that's merged here (sending these would undo it).
        // Agreed on by collection id (the cloud's may say them by name).
        if let (Some(theirs), Some(synced)) = (theirs, entry.synced.as_ref())
            && !crate::cloud_sync::same_details(&self.with_collection_ids(theirs.clone()), &self.with_collection_ids(synced.clone()))
        {
            return Outgoing::Wait;
        }
        let here = self.cloud_details(clip);
        if theirs.is_some_and(|t| crate::cloud_sync::same_details(t, &here)) { Outgoing::Done } else { Outgoing::Send(Box::new(here)) }
    }

    /// Clip `id`'s details got to the cloud: agreed on (what the next merge
    /// starts from), and done, unless they changed again meanwhile.
    fn details_landed(&mut self, id: &str, sent: Details) {
        self.cloud.details_landed.insert(id.to_owned(), (Instant::now(), sent.clone()));
        match self.cloud.index.find(id).map(|(p, _)| p) {
            Some(path) => self.cloud.index.update(&path, |e| e.synced = Some(sent.clone())),
            // A card of a clip only in the cloud.
            None => self.cloud.index.set_home_synced(id, sent.clone()),
        }
        if let Some(r) = self.cloud.remote.as_mut().and_then(|l| l.iter_mut().find(|c| c.id == id)) {
            r.meta = Some(sent);
        }
        if matches!(self.outgoing(id), Outgoing::Done) {
            self.cloud.index.set_pending(id, false);
        }
    }

    /// Restore a clip from Recently deleted: back in the library at once.
    pub(crate) fn restore(&mut self, ctx: &egui::Context, id: String) {
        self.restore_all(ctx, vec![id]);
    }

    /// Restore clips from Recently deleted: back in the library at once, and
    /// told to the cloud one after another.
    pub(crate) fn restore_all(&mut self, ctx: &egui::Context, ids: Vec<String>) {
        for id in &ids {
            self.mark_deleted(id, false);
        }
        self.refresh_clips();
        self.cloud_request(ctx, format!("restore:{}", ids.join(",")), move || each_clip(&ids, cloud::restore, "restored"));
    }

    /// Delete clips in Recently deleted for good (asked first, see
    /// [`Self::purge_dialog`]): gone from it at once, and told to the cloud
    /// one after another.
    pub(crate) fn delete_for_good(&mut self, ctx: &egui::Context, ids: Vec<String>) {
        if let Some(l) = self.cloud.remote.as_mut() {
            l.retain(|c| !ids.contains(&c.id));
        }
        self.cloud_request(ctx, format!("remove:{}", ids.join(",")), move || each_clip(&ids, |id| cloud::delete(id, true), "deleted"));
    }

    /// "Delete for good?", while clips in Recently deleted wait for it: what
    /// can't be undone, where they stay, and links that won't come back.
    /// Enter confirms.
    pub(crate) fn purge_dialog(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.cloud.confirm_purge.clone() else { return };
        let picked: Vec<Remote> = ids.iter().filter_map(|id| self.cloud.remote_of(id).cloned()).collect();
        if picked.is_empty() {
            self.cloud.confirm_purge = None;
            return;
        }
        let stays: Vec<String> = picked.iter().filter_map(|c| self.still_on(c)).collect();
        let linked = picked.iter().filter(|c| c.link.is_some()).count();
        let (title, body) = match picked.as_slice() {
            [one] => {
                let name = if one.title.trim().is_empty() { "This clip".to_owned() } else { format!("“{}”", one.title) };
                let mut body = format!("{name} is deleted from the cloud and can't be restored.");
                if let Some(on) = stays.first() {
                    body.push_str(&format!(" It stays on {on}."));
                }
                if linked > 0 {
                    body.push_str(" Its link won't work again.");
                }
                ("Delete for good?".to_owned(), body)
            }
            many => {
                let mut body = "They're deleted from the cloud and can't be restored.".to_owned();
                if !stays.is_empty() {
                    body.push_str(" The ones still on a computer stay there.");
                }
                match linked {
                    0 => {}
                    1 => body.push_str(" One is shared with a link, which won't work again."),
                    _ => body.push_str(" Their links won't work again."),
                }
                (format!("Delete {} clips for good?", many.len()), body)
            }
        };
        let (mut yes, mut no) = (false, false);
        let modal = ui_kit::dialog(ctx, "confirm_purge", 380.0, |ui| {
            ui_kit::dialog_title(ui, &title);
            ui_kit::dialog_text(ui, &body);
            ui_kit::dialog_buttons(ui, |ui| {
                yes = ui.add(ui_kit::danger_button("Delete for good")).clicked();
                no = ui.add(ui_kit::button("Cancel", false).ghost()).clicked();
            });
            yes |= ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        if yes {
            self.cloud.confirm_purge = None;
            let n = ids.len();
            self.delete_for_good(ctx, ids);
            self.toast_icon(icon::TRASH, if n == 1 { "Deleted for good".to_owned() } else { format!("Deleted {n} clips for good") });
        } else if no || modal.dismissed() {
            self.cloud.confirm_purge = None;
        }
    }

    /// Keep on this computer: clips here not opened (nor saved) in as many
    /// days as it says go to the cloud only, every so often. At None, each
    /// once it's up, unless it was opened in the last hour. Never one that's
    /// open.
    fn keep_on_this_computer(&mut self) {
        let Some(days) = self.settings.keep_local_days else { return };
        if !self.can_back_up() || self.cloud.removing.is_some() || self.playing() || !cloud::due(self.cloud.freed, FREE_EVERY) {
            return;
        }
        self.cloud.freed = Some(Instant::now());
        let now = cloud_now();
        let before = now.saturating_sub(u64::from(days) * 24 * 60 * 60);
        let old: Vec<PathBuf> = self
            .clips
            .iter()
            .filter(|c| !c.cloud_only() && !c.is_image())
            .filter(|c| {
                let used = self.cloud.index.get(&c.path).and_then(|e| e.used).unwrap_or(0);
                if days == 0 {
                    return used + KEPT_OPEN_FOR < now;
                }
                let made = c.modified.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                made.max(used) < before
            })
            .filter(|c| self.in_cloud(&c.path) && !self.busy_with(&c.path) && !self.in_use(&Doing::Download { id: String::new(), to: c.path.clone(), why: Why::Newer }))
            .map(|c| c.path.clone())
            .collect();
        if !old.is_empty() {
            self.keep_only_in_cloud(&old);
        }
    }

    /// Settings' Cloud storage pane: the room, and how clips go up and stay
    /// here.
    pub(crate) fn cloud_group(&mut self, ui: &mut egui::Ui, f: &crate::settings_ui::Filter) {
        if !f.shows(CLOUD_WORDS) {
            return;
        }
        let ctx = ui.ctx().clone();
        let p = theme::pal(ui);
        let pitch = |ui: &mut egui::Ui, title: &str, text: &str| {
            ui.add_space(4.0);
            ui.label(theme::text(title, 17.0, W::Semibold).color(p.text));
            ui.add_space(4.0);
            ui.add(egui::Label::new(theme::text(text, 13.5, W::Regular).color(p.text2)).wrap());
            ui.add_space(14.0);
        };
        const WHAT: &str = "Every clip goes up to the cloud as you save it. They stay in your library on every computer you sign in on, play straight from the cloud, and free up room here.";
        if !self.account.signed_in() {
            ui_kit::card(ui, "cloud_out", |ui| {
                pitch(ui, "Your library, in the cloud", WHAT);
                if Btn::primary("Sign in").tip("Opens your browser to sign in").show(ui).clicked() {
                    self.account.sign_in(&ctx);
                }
                ui.add_space(4.0);
            });
            return;
        }
        let Some(s) = self.cloud.storage.clone() else {
            ui_kit::card(ui, "cloud_looking", |ui| {
                ui.label(theme::text("Looking at your cloud storage…", 13.5, W::Regular).color(p.text3));
            });
            return;
        };
        if s.quota == 0 && s.kept_until.is_none() {
            ui_kit::card(ui, "cloud_pitch", |ui| {
                pitch(ui, "Your library, in the cloud", WHAT);
                if Btn::primary("See plans").show(ui).clicked() {
                    self.open_plans(&ctx);
                }
                ui.add_space(4.0);
            });
            return;
        }
        // The plan ended: what's left, until when, and what to do.
        if let Some(until) = &s.kept_until {
            let only_there = self.clips.iter().filter(|c| c.cloud_only()).count();
            ui_kit::card(ui, "cloud_ended", |ui| {
                ui.label(theme::text("Your plan ended", 15.0, W::Semibold).color(p.warn));
                ui.add_space(4.0);
                let date = crate::account::date_of(until).unwrap_or_default();
                ui.add(egui::Label::new(theme::text(format!("Your clips stay in the cloud until {date}. Download the ones you want to keep, or take a plan again."), 13.5, W::Regular).color(p.text2)).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if Btn::primary("See plans").show(ui).clicked() {
                        self.open_plans(&ctx);
                    }
                    if only_there > 0 && Btn::normal(format!("Download all {only_there}")).tip("Every clip only in the cloud, to this computer").show(ui).clicked() {
                        let all: Vec<PathBuf> = self.clips.iter().filter(|c| c.cloud_only()).map(|c| c.path.clone()).collect();
                        self.download_clips(&all);
                    }
                });
                ui.add_space(2.0);
            });
            ui.add_space(10.0);
        }
        self.storage_card(ui, &s);
        ui.add_space(10.0);
        let deleted = self.cloud.deleted_count();
        let account_url = self.account.me.as_ref().map(|m| m.account_url.clone());
        ui_kit::list(ui, "cloud_rows", |l| {
            if s.writable {
                l.row(
                    Row::new("Back up clips automatically").tip("Back up clips automatically", "New clips go up as they're saved, and an edited one again as its new version. Never while you're playing. Off: only the ones you back up yourself (a clip's menu, Back up)."),
                    |ui| ui_kit::switch(ui, &mut self.settings.cloud_backup),
                );
                let keep_note = match self.settings.keep_local_days {
                    None => "Every clip stays here too.".to_owned(),
                    Some(0) => "Each clip is only in the cloud once it's backed up, and plays from there. One you open or download stays an hour.".to_owned(),
                    Some(1) => "Clips not opened in 24 hours are only in the cloud, and play from there.".to_owned(),
                    Some(d) => format!("Clips not opened in {d} days are only in the cloud, and play from there."),
                };
                l.row(Row::new("Keep on this computer").note(keep_note), |ui| {
                    let choices = KEEP_LABELS.iter().map(|l| ui_kit::Choice::new(*l)).collect();
                    let now = KEEP_DAYS.iter().position(|d| *d == self.settings.keep_local_days);
                    let field = ui_kit::ChoiceField { id: "keep_local", choices, custom: None, width: 140.0 };
                    if let Some(ui_kit::Chosen::Choice(i)) = field.show(ui, now, 0) {
                        self.settings.keep_local_days = KEEP_DAYS[i];
                        self.cloud.freed = None;
                    }
                });
            }
            if deleted > 0 {
                let note = if deleted == 1 { "1 clip, kept 30 days after it's deleted".to_owned() } else { format!("{deleted} clips, each kept 30 days after it's deleted") };
                l.row(Row::new("Recently deleted").note(note), |ui| {
                    if Btn::ghost("Show").small().show(ui).clicked() {
                        self.page = crate::Page::Clips;
                        self.library_filter = crate::library::Filter::Deleted;
                    }
                });
            }
            if let Some(url) = &account_url {
                l.row(Row::new("On the web").note("Watch, download and share your clips from any browser"), |ui| {
                    if Btn::ghost("Open").small().show(ui).clicked() {
                        crate::account::open(ui.ctx(), format!("{url}/"));
                    }
                });
            }
        });
    }

    /// How full the storage is, what fills it, and what it saves here.
    fn storage_card(&mut self, ui: &mut egui::Ui, s: &Storage) {
        let p = theme::pal(ui);
        let live = self.cloud.count();
        let originals: i64 = self.cloud.remote.as_ref().map_or(0, |r| r.iter().filter(|c| c.live()).map(|c| c.original_size.max(0)).sum::<i64>()).min(s.used);
        let clips = (s.used - originals).max(0);
        let freed: u64 = self.clips.iter().filter(|c| c.cloud_only()).map(|c| c.size_bytes + c.kept_bytes).sum();
        let quota = s.quota.max(1);
        let full = s.used as f64 / quota as f64;
        ui_kit::card(ui, "cloud_storage", |ui| {
            ui.add_space(2.0);
            // How much, the number big, along one line's bottom.
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), egui::Layout::left_to_right(egui::Align::Max), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(theme::text(size_words(s.used), 22.0, W::Bold).color(p.text));
                ui.add_space(0.0);
                ui.label(theme::text(format!("of {} used", crate::account::storage(s.quota)), 13.5, W::Regular).color(p.text3));
            });
            ui.add_space(10.0);
            // The bar: the clips, then the originals kept for editing, then
            // what's free. Amber once it's nearly full.
            let w = ui.available_width();
            let (r, _) = ui.allocate_exact_size(vec2(w, 10.0), Sense::hover());
            let painter = ui.painter().with_clip_rect(r);
            painter.rect_filled(r, 4.0, p.control);
            let width_of = |bytes: i64| if bytes <= 0 { 0.0 } else { ((bytes as f64 / quota as f64) as f32 * w).max(3.0) };
            let (clip_w, orig_w) = (width_of(clips), width_of(originals));
            let tone = if full >= 0.9 { p.warn } else { p.text2 };
            if clip_w + orig_w > 0.0 {
                painter.rect_filled(Rect::from_min_size(r.min, vec2((clip_w + orig_w).min(w), r.height())), 4.0, p.text3);
                if clip_w > 0.0 {
                    let square = if orig_w > 0.0 { 0 } else { 4 };
                    painter.rect_filled(Rect::from_min_size(r.min, vec2(clip_w.min(w), r.height())), egui::CornerRadius { nw: 4, sw: 4, ne: square, se: square }, tone);
                }
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                legend(ui, tone, "Clips", clips);
                if originals > 0 {
                    legend(ui, p.text3, "Originals kept for editing", originals);
                }
                legend(ui, p.control, "Free", (s.quota - s.used).max(0));
            });
            ui.add_space(14.0);
            ui_kit::divider(ui, 0.0);
            ui.add_space(12.0);
            // What the cloud does for this computer.
            ui.columns(2, |cols| {
                stat(&mut cols[0], &live.to_string(), if live == 1 { "clip in the cloud" } else { "clips in the cloud" });
                stat(&mut cols[1], &size_words(freed as i64), "freed on this computer");
            });
            ui.add_space(2.0);
        });
    }

    /// The library's Recently deleted page: clips deleted from the cloud,
    /// kept 30 days, the last deleted first. Each with Restore and Delete
    /// now, and all of them at once while there are several.
    pub(crate) fn deleted_page(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.page_head(ui, "Recently deleted", |_, _| {});
        let p = theme::pal(ui);
        let mut deleted: Vec<Remote> = self.cloud.remote.as_ref().map(|r| r.iter().filter(|c| c.state == "ready" && c.deleted_at.is_some()).cloned().collect()).unwrap_or_default();
        // The one you may want back first.
        deleted.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at));
        ui.add_space(4.0);
        if deleted.is_empty() {
            deleted_empty(ui);
            return;
        }
        ui.add(egui::Label::new(theme::text("Clips deleted from your library go for good 30 days after they're deleted. Restored, they're back in your library, and their links work again.", 13.5, W::Regular).color(p.text3)).wrap());
        ui.add_space(12.0);
        // Picked ones that went (restored, or deleted for good) aren't.
        self.cloud.deleted_picked.retain(|id| deleted.iter().any(|c| &c.id == id));
        let several = deleted.len() > 1;
        // Cmd/Ctrl+A picks them all, Esc lets them go: as in the library, not while
        // a box is typed in or a dialog's up (whose Esc it is).
        if several && !ui_kit::overlay_open(ui.ctx()) && !ui.ctx().egui_wants_keyboard_input() {
            let picking = !self.cloud.deleted_picked.is_empty();
            let (all_keys, esc) = ui.ctx().input_mut(|i| (i.consume_key(egui::Modifiers::COMMAND, egui::Key::A), picking && i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)));
            if all_keys {
                self.cloud.deleted_picked = deleted.iter().map(|c| c.id.clone()).collect();
            } else if esc {
                self.cloud.deleted_picked.clear();
            }
        }
        let picked: Vec<String> = deleted.iter().filter(|c| self.cloud.deleted_picked.contains(&c.id)).map(|c| c.id.clone()).collect();
        let selecting = !picked.is_empty();
        // All of them at once while there are several, or the ones picked.
        let mut all: Option<DeletedPick> = None;
        if several {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if selecting {
                    ui.label(theme::text(format!("{} selected", picked.len()), 13.5, W::Medium).color(p.text));
                    if picked.len() < deleted.len() && Btn::ghost("Select all").small().tip("Every clip here").keys(Some(crate::shortcuts::command("A"))).show(ui).clicked() {
                        all = Some(DeletedPick::Select { range: false });
                    }
                    if Btn::ghost("Deselect").small().tip("Let them go").keys(Some(vec!["Esc".to_owned()])).show(ui).clicked() {
                        all = Some(DeletedPick::Play);
                    }
                } else {
                    ui.label(theme::text(format!("{} clips", deleted.len()), 13.5, W::Medium).color(p.text2));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (delete, restore, gone, back) = if selecting {
                        ("Delete…", "Restore", "Gone for good: they can't be restored", "Back in your library, with their links")
                    } else {
                        ("Delete all…", "Restore all", "Gone for good: they can't be restored", "Back in your library, with their links")
                    };
                    if Btn::new(Kind::DangerText, delete).small().tip(gone).show(ui).clicked() {
                        all = Some(DeletedPick::DeleteNow);
                    }
                    if Btn::normal(restore).small().tip(back).show(ui).clicked() {
                        all = Some(DeletedPick::Restore);
                    }
                });
            });
            ui.add_space(6.0);
        }
        let mut pick: Option<(String, DeletedPick)> = None;
        ui_kit::scroll(ui, "deleted_page", |ui| {
            for c in &deleted {
                let detail = clip_words(c, self.still_on(c).map(|on| format!("Still on {on}")));
                let look = RowLook { several, selecting, picked: self.cloud.deleted_picked.contains(&c.id) };
                if let Some(x) = self.deleted_row(ui, c, &detail, look) {
                    pick = Some((c.id.clone(), x));
                }
            }
            ui.add_space(28.0);
        });
        // What the bar does: to the ones picked, else to all of them.
        let ids = if selecting { picked.clone() } else { deleted.iter().map(|c| c.id.clone()).collect::<Vec<_>>() };
        match all {
            Some(DeletedPick::Restore) => {
                self.restore_all(&ctx, ids);
                self.cloud.deleted_picked.clear();
            }
            Some(DeletedPick::DeleteNow) => self.cloud.confirm_purge = Some(ids),
            Some(DeletedPick::Select { .. }) => self.cloud.deleted_picked = deleted.iter().map(|c| c.id.clone()).collect(),
            Some(DeletedPick::Play) => self.cloud.deleted_picked.clear(),
            None => {}
        }
        match pick {
            Some((id, DeletedPick::Play)) => self.play_deleted(&id),
            Some((id, DeletedPick::Restore)) => self.restore(&ctx, id),
            Some((id, DeletedPick::DeleteNow)) => self.cloud.confirm_purge = Some(vec![id]),
            Some((id, DeletedPick::Select { range })) => self.pick_deleted(&deleted, id, range),
            None => {}
        }
    }

    /// Pick a clip in Recently deleted, or let it go; with Shift, every clip
    /// from the last one picked to it.
    fn pick_deleted(&mut self, deleted: &[Remote], id: String, range: bool) {
        let at = |id: &str| deleted.iter().position(|c| c.id == id);
        let span = self.cloud.deleted_anchor.as_deref().and_then(at).zip(at(&id)).filter(|_| range);
        match span {
            Some((a, b)) => {
                let (a, b) = (a.min(b), a.max(b));
                self.cloud.deleted_picked.extend(deleted[a..=b].iter().map(|c| c.id.clone()));
            }
            None => {
                if !self.cloud.deleted_picked.remove(&id) {
                    self.cloud.deleted_picked.insert(id.clone());
                }
            }
        }
        self.cloud.deleted_anchor = Some(id);
    }

    /// Where a clip in Recently deleted goes back to in the library: where
    /// it was, else where its details say.
    pub(crate) fn deleted_place(&self, id: &str) -> Option<PathBuf> {
        let r = self.cloud.remote_of(id)?;
        let lib = self.cloud.index.library().to_path_buf();
        Some(self.cloud.index.home_of(id).unwrap_or_else(|| home_in_library(&lib, &r.meta.clone().unwrap_or_default(), &r.title)))
    }

    /// Watch a clip in Recently deleted: it plays from the cloud, with
    /// Restore beside it.
    fn play_deleted(&mut self, id: &str) {
        let Some(path) = self.deleted_place(id) else { return };
        self.listen_as_set();
        let viewer = self.cloud_viewer(&path, id, None, crate::handoff::Handoff::default());
        self.viewer = Some(viewer);
        self.page = crate::Page::View;
    }

    /// One clip in Recently deleted: its picture (with the days it has
    /// left), name and details, Delete now and Restore. Clicked on (not its
    /// buttons), it plays; while clips are picked, a click picks it (as the
    /// library's cards do), and its own buttons step aside for the bar's.
    fn deleted_row(&mut self, ui: &mut egui::Ui, c: &Remote, detail: &str, look: RowLook) -> Option<DeletedPick> {
        let p = theme::pal(ui);
        let tex = self.deleted_picture(ui.ctx(), &c.id);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::hover());
        if look.picked {
            ui.painter().rect_filled(rect.expand2(vec2(6.0, 0.0)), ui_kit::RADIUS, p.sb_sel);
        }
        let pic = Rect::from_min_size(rect.left_top() + vec2(0.0, 4.0), vec2(96.0, 54.0));
        ui.painter().rect_filled(pic, ui_kit::RADIUS, p.raise);
        if let Some(t) = tex {
            egui::Image::from_texture((t.id(), pic.size())).corner_radius(ui_kit::RADIUS).paint_at(ui, pic);
        }
        // How long it has left, on its picture: amber in its last days.
        let left = days_left(c.deleted_at.as_deref());
        let soon = left.is_some_and(|d| d <= 3);
        let g = ui.painter().layout_no_wrap(left_words(left), theme::font(11.5, W::Semibold), if soon { p.warn } else { egui::Color32::WHITE });
        let tag = Rect::from_min_size(pic.left_bottom() + vec2(4.0, -4.0 - g.size().y - 2.0), g.size() + vec2(10.0, 2.0));
        let text_left = pic.right() + 12.0;
        let mut out = None;
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(egui::pos2(text_left, rect.top()), rect.max)).layout(egui::Layout::right_to_left(egui::Align::Center)));
        row.spacing_mut().item_spacing.x = 6.0;
        if !look.selecting {
            if Btn::new(Kind::DangerText, "Delete now…").small().tip("Gone for good: it can't be restored").show(&mut row).clicked() {
                out = Some(DeletedPick::DeleteNow);
            }
            if Btn::normal("Restore").small().tip("Back in your library, with its link").show(&mut row).clicked() {
                out = Some(DeletedPick::Restore);
            }
        }
        // Its picture and words play it (or pick it).
        let right = if look.selecting { rect.right() } else { row.min_rect().left() - 8.0 };
        let play = Rect::from_min_max(rect.min, egui::pos2(right, rect.max.y));
        let resp = ui.interact(play, ui.id().with(("deleted_row", &c.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let (shift, command) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
        if resp.hovered() && !look.selecting {
            ui.painter().rect_filled(pic, ui_kit::RADIUS, egui::Color32::from_black_alpha(90));
            ui.painter().text(pic.center(), egui::Align2::CENTER_CENTER, egui_phosphor::fill::PLAY, egui::FontId::new(20.0, theme::fill_family()), egui::Color32::WHITE);
        }
        ui.painter().rect_filled(tag, 4, egui::Color32::from_black_alpha(158));
        ui.painter().galley(tag.min + vec2(5.0, 1.0), g, egui::Color32::WHITE);
        ui.interact(tag, ui.id().with(("deleted_left", &c.id)), Sense::hover()).on_hover_text(gone_words(c.deleted_at.as_deref()));
        // Its circle, to pick it: always while picking, on hover otherwise.
        let show = theme::toggle(ui.ctx(), ui.id().with(("deleted_chk", &c.id)), look.several && (resp.hovered() || look.selecting), theme::FAST);
        let mut circle_hit = false;
        if show > 0.0 {
            let at = pic.left_top() + vec2(16.0, 16.0);
            let r = ui.interact(Rect::from_center_size(at, egui::Vec2::splat(28.0)), ui.id().with(("deleted_pick", &c.id)), Sense::click());
            let sel = theme::toggle(ui.ctx(), ui.id().with(("deleted_sel", &c.id)), look.picked, theme::FAST);
            crate::library_view::check_circle(ui.painter(), at, sel, r.hovered(), show);
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if look.picked { "Deselect" } else { "Select" }).clicked() {
                circle_hit = true;
                out = Some(DeletedPick::Select { range: shift });
            }
        }
        if resp.clicked() && !circle_hit {
            out = Some(if look.several && (look.selecting || command) { DeletedPick::Select { range: shift } } else { DeletedPick::Play });
        }
        let room = (row.min_rect().left() - text_left - 12.0).max(40.0);
        let title = ui.painter().layout_job(ui_kit::single_line_job(&c.title, theme::font(14.0, W::Medium), p.text, room));
        ui.painter().galley(egui::pos2(text_left, rect.center().y - 18.0), title, p.text);
        let sub = ui.painter().layout_job(ui_kit::single_line_job(detail, theme::font(12.5, W::Regular), p.text3, room));
        ui.painter().galley(egui::pos2(text_left, rect.center().y + 2.0), sub, p.text3);
        out
    }

    fn deleted_picture(&mut self, ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
        match self.cloud.pictures.get(id) {
            Some(Picture::Ready(t)) => return Some(t.clone()),
            Some(Picture::None) => return None,
            Some(Picture::Loading(rx)) => {
                let got = match rx.try_recv() {
                    Ok(Ok(bytes)) => image::load_from_memory(&bytes)
                        .ok()
                        .map(|img| {
                            let rgba = img.to_rgba8();
                            let size = [rgba.width() as usize, rgba.height() as usize];
                            ctx.load_texture(format!("cloud-{id}"), egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()), egui::TextureOptions::LINEAR)
                        })
                        .map_or(Picture::None, Picture::Ready),
                    Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => Picture::None,
                    Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                };
                self.cloud.pictures.insert(id.to_owned(), got);
                return self.deleted_picture(ctx, id);
            }
            None => {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (i, ctx2) = (id.to_owned(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(cloud::picture(&i).and_then(|b| crate::thumbs::small_jpeg(&b).ok_or_else(|| "not a picture".to_owned())));
            ctx2.request_repaint();
        });
        self.cloud.pictures.insert(id.to_owned(), Picture::Loading(rx));
        None
    }
}

/// `work` for each clip, one after another (the server takes a few at a
/// time): one clip's error as it is, else how many didn't go.
fn each_clip(ids: &[String], work: impl Fn(&str) -> Result<(), String>, done: &str) -> Result<(), String> {
    let errors: Vec<String> = ids.iter().filter_map(|id| work(id).err()).collect();
    match (errors.first(), ids.len()) {
        (None, _) => Ok(()),
        (Some(e), 1) => Err(e.clone()),
        (Some(_), n) => Err(format!("{} of {n} clips couldn't be {done}. Try again in a moment", errors.len())),
    }
}

/// What's done with a clip in Recently deleted (or, from the bar above
/// them, with all of them or the ones picked: Play lets them go).
enum DeletedPick {
    Play,
    Restore,
    DeleteNow,
    /// Pick it, or let it go; `range`, with Shift, from the last one picked.
    Select { range: bool },
}

/// How a row in Recently deleted is drawn: with others to pick among,
/// while some are picked, and whether it is.
#[derive(Clone, Copy)]
struct RowLook {
    several: bool,
    selecting: bool,
    picked: bool,
}

/// Where a clip only in the cloud goes in the library, from its details:
/// its folder and file name, when they're plain names.
pub(crate) fn home_in_library(lib: &Path, meta: &Details, title: &str) -> PathBuf {
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains(['/', '\\', ':']) && s != "..";
    let file = Path::new(&meta.file).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| plain(n)).unwrap_or_else(|| {
        let name: String = title.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')).collect();
        format!("{}.mp4", if name.trim().is_empty() { "Clip" } else { name.trim() })
    });
    match meta.folder.as_deref().filter(|f| plain(f)) {
        Some(f) => lib.join(f).join(file),
        None => lib.join(file),
    }
}

/// A clip's place in the library (`folder/file`), as its details give it.
pub(crate) fn place_in_library(lib: &Path, clip: &Path) -> String {
    let file = clip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = clip.parent().filter(|d| *d != lib).and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned());
    format!("{}/{file}", folder.unwrap_or_default())
}

fn cloud_now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A key to the bar: its colour, what it is, how much.
fn legend(ui: &mut egui::Ui, color: egui::Color32, what: &str, bytes: i64) {
    let p = theme::pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
        ui.painter().rect_filled(r, 2.0, color);
        ui.label(theme::text(what, 12.5, W::Medium).color(p.text2));
        ui.label(theme::text(size_words(bytes), 12.5, W::Regular).color(p.text3));
    });
}

/// A number and what it counts.
fn stat(ui: &mut egui::Ui, number: &str, what: &str) {
    let p = theme::pal(ui);
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.label(theme::text(number, 20.0, W::Bold).color(p.text));
    ui.label(theme::text(what, 12.5, W::Regular).color(p.text3));
}

/// What's said under a clip's name: its game, when it was recorded, its
/// length and size, and where it is.
fn clip_words(c: &Remote, where_: Option<String>) -> String {
    let mut parts = Vec::new();
    if let Some(g) = &c.game {
        parts.push(g.clone());
    }
    if let Some(d) = c.recorded_at.as_deref().and_then(crate::account::date_of) {
        parts.push(d);
    }
    parts.push(crate::thumbs::format_duration(Duration::from_millis(c.duration_ms.max(0) as u64)));
    parts.push(size_words(c.size));
    parts.extend(where_);
    parts.join(", ")
}

impl App {
    /// Where a clip in Recently deleted, deleted from the cloud only, stays:
    /// "this computer and Kaillr's PC".
    fn still_on(&self, c: &Remote) -> Option<String> {
        if c.deleted_everywhere {
            return None;
        }
        let here = self.cloud.index.find(&c.id).is_some_and(|(p, e)| e.version.is_some() && e.version == Version::of(&p));
        let mut on: Vec<String> = c.held_on.clone();
        if here {
            on.insert(0, "this computer".into());
        }
        (!on.is_empty()).then(|| crate::inspector_ui::and_list(&on))
    }
}

/// How many whole days a deleted clip has left before it goes for good.
fn days_left(deleted_at: Option<&str>) -> Option<i64> {
    let t = deleted_at.and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())?;
    let gone = t + chrono::Duration::days(30);
    Some((gone.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days().max(0))
}

/// The days a deleted clip has left, as its picture says them.
fn left_words(left: Option<i64>) -> String {
    match left {
        None => "Deleted".into(),
        Some(0) => "Today".into(),
        Some(1) => "Tomorrow".into(),
        Some(n) => format!("{n} days"),
    }
}

/// Recently deleted with nothing in it: what it's for.
fn deleted_empty(ui: &mut egui::Ui) {
    let p = theme::pal(ui);
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.label(egui::RichText::new(egui_phosphor::fill::TRASH).font(egui::FontId::new(34.0, theme::fill_family())).color(p.text3));
        ui.add_space(10.0);
        ui.label(theme::text("Recently deleted is empty", 17.0, W::Semibold).color(p.text));
        ui.add_space(4.0);
        ui.label(theme::text("Clips you delete stay here 30 days, so you can bring them back.", 13.5, W::Regular).color(p.text3));
    });
}

/// When a deleted clip goes for good.
fn gone_words(deleted_at: Option<&str>) -> String {
    let Some(left) = days_left(deleted_at) else { return "Deleted".into() };
    match left {
        0 => "Goes for good today".into(),
        1 => "Goes for good tomorrow".into(),
        n => format!("Goes for good in {n} days"),
    }
}

/// `225 MB`, `1.4 GB`, `1 TB`.
pub(crate) fn size_words(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    // One decimal below ten, none from there; never a ".0".
    let words = |n: f64, unit: &str| {
        let s = if n >= 10.0 { format!("{n:.0}") } else { format!("{n:.1}") };
        format!("{} {unit}", s.strip_suffix(".0").unwrap_or(&s))
    };
    if b >= 999.5e9 {
        words(b / 1e12, "TB")
    } else if b >= 1e9 {
        words(b / 1e9, "GB")
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", (b / 1e3).max(1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_times_read_plainly() {
        assert_eq!(size_words(225_000_000), "225 MB");
        assert_eq!(size_words(1_400_000_000), "1.4 GB");
        assert_eq!(size_words(2_000_000_000), "2 GB");
        assert_eq!(size_words(500_000_000_000), "500 GB");
        assert_eq!(size_words(999_996_000_000), "1 TB");
        assert_eq!(size_words(2_500_000_000_000), "2.5 TB");
        assert_eq!(gone_words(None), "Deleted");
        let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        assert_eq!(gone_words(Some(&yesterday)), "Goes for good in 28 days");
    }

    /// Recently deleted: each picture says the days left (its last ones in
    /// amber, from 3), and doing many clips says how many didn't go.
    #[test]
    fn deleted_clips_say_their_days_and_many_go_together() {
        let ago = |days: i64| (chrono::Utc::now() - chrono::Duration::days(days) - chrono::Duration::minutes(1)).to_rfc3339();
        assert_eq!(days_left(Some(&ago(1))), Some(28));
        assert_eq!(left_words(days_left(Some(&ago(1)))), "28 days");
        assert_eq!(left_words(days_left(Some(&ago(28)))), "Tomorrow");
        assert_eq!(left_words(days_left(Some(&ago(29)))), "Today");
        assert_eq!(left_words(days_left(Some(&ago(40)))), "Today");
        assert_eq!(left_words(None), "Deleted");
        let ids: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(each_clip(&ids, |_| Ok(()), "restored"), Ok(()));
        assert_eq!(each_clip(&ids, |id| if id == "b" { Err("offline".into()) } else { Ok(()) }, "restored"), Err("1 of 3 clips couldn't be restored. Try again in a moment".into()));
        assert_eq!(each_clip(&ids[..1], |_| Err("you're signed out".into()), "deleted"), Err("you're signed out".into()));
    }

    #[test]
    fn a_cloud_clip_goes_where_its_details_say() {
        let lib = Path::new("/lib");
        let meta = Details { file: "clip_2026-11-30_10-00-00 - Ace.mp4".into(), folder: Some("Counter-Strike 2".into()), ..Details::default() };
        assert_eq!(home_in_library(lib, &meta, "Ace"), lib.join("Counter-Strike 2").join("clip_2026-11-30_10-00-00 - Ace.mp4"));
        // Nothing that isn't a plain name: no climbing out of the library.
        let sly = Details { file: "../../etc/x.mp4".into(), folder: Some("..".into()), ..Details::default() };
        assert_eq!(home_in_library(lib, &sly, "Ace"), lib.join("x.mp4"));
        let none = Details { file: String::new(), folder: Some(".hasteclip".into()), ..Details::default() };
        assert_eq!(home_in_library(lib, &none, "Ace: on Mirage?"), lib.join("Ace on Mirage.mp4"));
    }
}
