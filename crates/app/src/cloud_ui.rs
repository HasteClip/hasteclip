//! Cloud storage in the app (see `cloud.rs`): backing clips up as they
//! come (with a plan, and Back up clips automatically on), their mark on
//! their cards, Back up and Remove from this computer, and the library's
//! Cloud storage page: every clip in the cloud, from every computer, with
//! Download, Share and Delete, and Recently deleted.
//!
//! A clip removed from this computer keeps its place in the cloud and its
//! link. A clip deleted here (and only here: its cloud copy is the same
//! clip) goes to Recently deleted in the cloud too, once Undo's had its
//! moment, and comes back with Undo.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use egui::{Rect, Sense, vec2};

use crate::App;
use crate::cloud::{self, Details, Doing, Done, Entry, Job, Remote, Storage};
use crate::links::Version;
use crate::theme::{self, W, icon};
use crate::ui_kit::{self, Btn, Kind, Row};

/// A picture of a clip in the cloud, for its row on the Cloud page.
enum Picture {
    Loading(Receiver<Result<Vec<u8>, String>>),
    Ready(egui::TextureHandle),
    None,
}

/// The room and the list, as the server answered.
type Looked = (Result<Storage, String>, Result<Vec<Remote>, String>);

/// Cloud storage's side of the app.
pub(crate) struct CloudState {
    pub index: cloud::Index,
    job: Option<Job>,
    /// Clips waiting to go up, the next first.
    queue: VecDeque<PathBuf>,
    /// The account's clips in the cloud and its room, as last heard.
    pub remote: Option<Vec<Remote>>,
    pub storage: Option<Storage>,
    looked: Option<Instant>,
    looking: Option<Receiver<Looked>>,
    /// When the library was last looked through for clips to back up.
    scanned: Option<Instant>,
    /// Clips that didn't go up this time (not tried again until the app
    /// starts again, or Back up is chosen).
    failed: HashSet<PathBuf>,
    pictures: HashMap<String, Picture>,
    /// Removed from this computer just now: what Undo puts back.
    removed: Vec<(PathBuf, Entry, Option<crate::links::Link>)>,
    /// Requests running (deletes, restores, renames): what each is for.
    side: Vec<(String, Receiver<Result<(), String>>)>,
    /// Storage's full: said once, and nothing more goes up by itself.
    full: bool,
}

impl CloudState {
    pub fn load(lib: &Path) -> Self {
        Self {
            index: cloud::Index::load(lib),
            job: None,
            queue: VecDeque::new(),
            remote: None,
            storage: None,
            looked: None,
            looking: None,
            scanned: None,
            failed: HashSet::new(),
            pictures: HashMap::new(),
            removed: Vec::new(),
            side: Vec::new(),
            full: false,
        }
    }

    /// The clips in the cloud now (not in Recently deleted).
    pub fn count(&self) -> usize {
        self.remote.as_ref().map_or(0, |r| r.iter().filter(|c| c.deleted_at.is_none()).count())
    }

    /// Look again soon (something changed).
    fn look_soon(&mut self) {
        self.looked = None;
    }
}

/// How a clip's card shows it's in the cloud, or going up.
pub(crate) enum Mark {
    Up,
    Going(f32),
}

impl App {
    /// Each frame: what's come back, and what's next.
    pub(crate) fn pump_cloud(&mut self, ctx: &egui::Context) {
        if self.cloud.index.library() != self.settings.output_dir {
            self.cloud = CloudState::load(&self.settings.output_dir);
        }
        if !self.account.signed_in() {
            self.cloud.remote = None;
            self.cloud.storage = None;
            return;
        }
        // The list and the room, now and then (and soon after a change).
        if self.cloud.looking.is_none() && cloud::due(self.cloud.looked, cloud::LOOK_EVERY) {
            self.cloud.looked = Some(Instant::now());
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx2 = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send((cloud::storage(), cloud::list()));
                ctx2.request_repaint();
            });
            self.cloud.looking = Some(rx);
        }
        if let Some(rx) = &self.cloud.looking
            && let Ok((storage, list)) = rx.try_recv()
        {
            self.cloud.looking = None;
            if let Ok(s) = storage {
                if s.writable && s.used < s.quota {
                    self.cloud.full = false;
                }
                self.cloud.storage = Some(s);
            }
            if let Ok(l) = list {
                self.cloud.remote = Some(l);
            }
        }
        // Deletes, restores and renames as they finish.
        let mut i = 0;
        while i < self.cloud.side.len() {
            match self.cloud.side[i].1.try_recv() {
                Ok(r) => {
                    let (what, _) = self.cloud.side.remove(i);
                    if let Some(id) = what.strip_prefix("delete:") {
                        if r.is_ok() {
                            self.cloud.index.forget_deleted(id);
                        }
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
        // Clips deleted here a while ago: their cloud copies to Recently deleted.
        for id in self.cloud.index.due_deletes() {
            let what = format!("delete:{id}");
            if !self.cloud.side.iter().any(|(w, _)| *w == what) {
                self.cloud_request(ctx, what, move || cloud::delete(&id, false));
            }
        }
        self.cloud_job_done();
        self.queue_backups();
        // The next one up.
        if self.cloud.job.is_none()
            && let Some(path) = self.cloud.queue.pop_front()
        {
            self.start_backup(ctx, path);
        }
        if self.cloud.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn cloud_request(&mut self, ctx: &egui::Context, what: String, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        self.cloud.side.push((what, rx));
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
        let busy = self.cloud.job.as_ref().map(|j| j.doing.clone());
        let mut clips: Vec<&crate::clips::Clip> = self.clips.iter().filter(|c| !c.is_image()).collect();
        clips.sort_by_key(|c| std::cmp::Reverse(c.modified));
        for c in clips {
            if self.cloud.queue.contains(&c.path) || self.cloud.failed.contains(&c.path) || busy == Some(Doing::BackUp(c.path.clone())) {
                continue;
            }
            // Being saved (an edit): once it's done.
            if self.renders.iter().any(|r| r.dest == c.path || r.source == c.path) {
                continue;
            }
            let up = self.cloud.index.get(&c.path);
            if up.is_none_or(|e| e.version.is_some() && e.version != Version::of(&c.path)) {
                self.cloud.queue.push_back(c.path.clone());
            }
        }
    }

    /// A clip's details, as they go up with it.
    fn cloud_details(&self, clip: &crate::clips::Clip) -> Details {
        let lib = crate::store::library_of(&clip.path);
        let edit_id = clip.id.clone().filter(|id| crate::store::assets_dir(&lib, id).is_dir());
        let collections = self.collections.list().iter().filter(|c| self.collections.contains(&c.id, &clip.path)).map(|c| c.name.clone()).collect();
        Details {
            title: clip.title(),
            game: clip.folder.clone(),
            file: clip.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            folder: clip.folder.clone(),
            edit_id,
            moments: crate::moments::of(&clip.path),
            collections,
        }
    }

    fn start_backup(&mut self, ctx: &egui::Context, path: PathBuf) {
        let Some(clip) = self.clips.iter().find(|c| c.path == path).cloned() else { return };
        let details = self.cloud_details(&clip);
        let replaces = self.cloud.index.get(&path).map(|e| e.id.clone());
        let version = Version::of(&path);
        self.cloud.job = Some(Job::start(ctx, Doing::BackUp(path.clone()), move |p| {
            cloud::back_up(&clip, &details, replaces.as_deref(), p).map(|id| Done::BackedUp { path, id, version })
        }));
    }

    fn cloud_job_done(&mut self) {
        let Some(job) = &self.cloud.job else { return };
        let Some(result) = job.poll() else { return };
        let doing = job.doing.clone();
        self.cloud.job = None;
        match result {
            Ok(Done::BackedUp { path, id, version }) => {
                self.cloud.index.set(&path, Entry { id, version });
                self.cloud.look_soon();
            }
            Ok(Done::Downloaded { id, path, details }) => {
                self.refresh_clips();
                self.cloud.index.set(&path, Entry { id, version: Version::of(&path) });
                crate::moments::put(&path, details.moments.clone());
                for name in &details.collections {
                    let existing = self.collections.list().iter().find(|c| &c.name == name).map(|c| c.id.clone());
                    let col = existing.unwrap_or_else(|| self.collections.create(name));
                    self.collections.add(&col, std::slice::from_ref(&path));
                }
                self.refresh_clips();
                self.toast_icon(icon::CLOUD_CHECK, format!("{} is on this computer again", details.title));
            }
            Err(e) => match doing {
                Doing::BackUp(path) => {
                    let title = self.clips.iter().find(|c| c.path == path).map(|c| c.title()).unwrap_or_default();
                    self.cloud.failed.insert(path);
                    if e.contains("full") {
                        if !self.cloud.full {
                            self.toast_error("Your cloud storage is full. Clips stay on this computer until there's room");
                        }
                        self.cloud.full = true;
                        self.cloud.queue.clear();
                    } else if !e.is_empty() {
                        self.toast_error(format!("Couldn't back up {title}: {e}"));
                    }
                }
                Doing::Download(_) => self.toast_error(format!("Couldn't download it: {e}")),
            },
        }
    }

    /// How a clip's card shows the cloud: up, or going up.
    pub(crate) fn cloud_mark(&self, path: &Path) -> Option<Mark> {
        if let Some(job) = &self.cloud.job
            && job.doing == Doing::BackUp(path.to_path_buf())
        {
            return Some(Mark::Going(job.progress.fraction()));
        }
        self.cloud.index.get(path).map(|_| Mark::Up)
    }

    /// Whether a clip is up in the cloud (and can be removed from here).
    pub(crate) fn in_cloud(&self, path: &Path) -> bool {
        self.cloud.index.get(path).is_some()
    }

    /// Whether clips can be backed up from here now.
    pub(crate) fn can_back_up(&self) -> bool {
        self.cloud.storage.as_ref().is_some_and(|s| s.writable)
    }

    /// Back these clips up now (whatever the setting).
    pub(crate) fn back_up(&mut self, paths: &[PathBuf]) {
        for p in paths {
            self.cloud.failed.remove(p);
            if !self.cloud.queue.contains(p) && !self.in_cloud(p) {
                self.cloud.queue.push_front(p.clone());
            }
        }
        self.cloud.full = false;
    }

    /// Remove clips from this computer: they stay in the cloud, and their
    /// links keep working. (Only those that are up.)
    pub(crate) fn remove_here(&mut self, paths: &[PathBuf]) {
        let up: Vec<PathBuf> = paths.iter().filter(|p| self.in_cloud(p)).cloned().collect();
        for p in &up {
            if let Some(e) = self.cloud.index.get(p).cloned() {
                let link = self.links.get(p).cloned();
                self.cloud.removed.push((p.clone(), e, link));
                self.cloud.index.forget(p);
                self.links.remove(p);
            }
        }
        self.delete_now(&up);
        self.cloud.look_soon();
    }

    /// Undo put a clip back: its cloud copy stays as it was.
    pub(crate) fn cloud_undeleted(&mut self, path: &Path) {
        if let Some(i) = self.cloud.removed.iter().position(|(p, _, _)| p == path) {
            let (p, e, link) = self.cloud.removed.remove(i);
            self.cloud.index.set(&p, e);
            if let Some(l) = link {
                self.links.set(&p, l);
            }
        } else {
            self.cloud.index.undeleted(path);
        }
    }

    /// A clip was renamed or moved: its place in the cloud follows, and its
    /// name there.
    pub(crate) fn follow_cloud(&mut self, ctx: &egui::Context, from: &Path, to: &Path) {
        self.cloud.index.follow(from, to);
        if let (Some(e), Some(clip)) = (self.cloud.index.get(to).cloned(), self.clips.iter().find(|c| c.path == to).cloned()) {
            let details = self.cloud_details(&clip);
            self.cloud_request(ctx, format!("rename:{}", e.id), move || cloud::rename(&e.id, &details));
        }
    }

    fn download(&mut self, ctx: &egui::Context, id: String) {
        if self.cloud.job.is_some() {
            self.toast_icon(icon::CLOUD_ARROW_DOWN, "It downloads once the clip going up now is done");
            return;
        }
        let lib = self.settings.output_dir.clone();
        let i = id.clone();
        self.cloud.job = Some(Job::start(ctx, Doing::Download(id), move |p| {
            cloud::download(&i, &lib, p).map(|(path, details)| Done::Downloaded { id: i.clone(), path, details })
        }));
    }

    /// Settings' Account pane: the room, and backing up by itself.
    pub(crate) fn cloud_rows(&mut self, l: &mut ui_kit::List) {
        let Some(s) = self.cloud.storage.clone() else { return };
        if s.quota == 0 && self.cloud.count() == 0 {
            return;
        }
        let note = match &s.kept_until {
            Some(until) => format!(
                "Your plan ended. Your {} clips stay until {}: download them, or take a plan again.",
                self.cloud.count(),
                crate::account::date_of(until).unwrap_or_default()
            ),
            None => format!("{} of {} used.", size_words(s.used), crate::account::storage(s.quota)),
        };
        l.row(Row::new("Cloud storage").note(note), |ui| {
            if Btn::ghost("Show clips").small().show(ui).clicked() {
                self.page = crate::Page::Clips;
                self.library_filter = crate::library::Filter::Cloud;
            }
        });
        if s.writable {
            l.row(
                Row::new("Back up clips automatically").tip("Back up clips automatically", "New clips go up by themselves, and an edited one again as its new version. Off: only the ones you back up yourself (a clip's menu, Back up)."),
                |ui| ui_kit::switch(ui, &mut self.settings.cloud_backup),
            );
        }
    }

    /// The library's Cloud storage page.
    pub(crate) fn cloud_page(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.page_head(ui, "Cloud storage", |app, ui| {
            if let Some(s) = &app.cloud.storage
                && s.quota > 0
            {
                ui.label(theme::text(format!("{} of {} used", size_words(s.used), crate::account::storage(s.quota)), 13.0, W::Regular).color(theme::pal(ui).text3));
            }
        });
        let p = theme::pal(ui);
        let say = |ui: &mut egui::Ui, title: &str, text: &str| {
            ui.add_space(40.0);
            ui.label(theme::text(title, 17.0, W::Semibold).color(p.text));
            ui.add_space(6.0);
            ui.add(egui::Label::new(theme::text(text, 14.0, W::Regular).color(p.text2)).wrap());
            ui.add_space(14.0);
        };
        if !self.account.signed_in() {
            say(ui, "Sign in for your cloud storage", "With a plan, your clips go up to the cloud: they free up room here, and come back on any computer.");
            if Btn::primary("Sign in").show(ui).clicked() {
                self.account.sign_in(&ctx);
            }
            return;
        }
        let Some(list) = self.cloud.remote.clone() else {
            say(ui, "Looking at your cloud storage…", "");
            return;
        };
        let writable = self.cloud.storage.as_ref().is_some_and(|s| s.writable);
        if let Some(until) = self.cloud.storage.as_ref().and_then(|s| s.kept_until.clone()) {
            ui.add_space(8.0);
            ui.add(egui::Label::new(theme::text(format!("Your plan ended. These clips stay until {}: download the ones you want, or take a plan again.", crate::account::date_of(&until).unwrap_or_default()), 13.5, W::Regular).color(p.warn)).wrap());
        }
        // What's going on: the clip going up or coming down, and how many wait.
        if let Some(job) = &self.cloud.job {
            let f = job.progress.fraction();
            let what = match &job.doing {
                Doing::BackUp(path) => format!("Backing up {}", self.clips.iter().find(|c| &c.path == path).map(|c| c.title()).unwrap_or_default()),
                Doing::Download(id) => format!("Downloading {}", list.iter().find(|c| &c.id == id).map(|c| c.title.as_str()).unwrap_or("a clip")),
            };
            let waiting = match self.cloud.queue.len() {
                0 => String::new(),
                1 => ", then 1 more".to_owned(),
                n => format!(", then {n} more"),
            };
            ui.add_space(8.0);
            ui.label(theme::text(format!("{what}… {}%{waiting}", (f * 100.0) as u32), 13.5, W::Medium).color(p.text));
            ui_kit::progress_bar(ui, ui.available_width().min(420.0), Some(f));
        }
        let (live, deleted): (Vec<Remote>, Vec<Remote>) = list.into_iter().filter(|c| c.state == "ready").partition(|c| c.deleted_at.is_none());
        if live.is_empty() && deleted.is_empty() {
            if writable {
                let auto = if self.settings.cloud_backup { "Your clips go up by themselves as you save them." } else { "Back up a clip from its menu: Back up." };
                say(ui, "Nothing here yet", auto);
            } else {
                say(ui, "Cloud storage comes with a plan", "Your clips go up to the cloud, free up room on this computer, and come back on any computer you sign in on.");
                if Btn::primary("See plans").show(ui).clicked() {
                    self.open_plans(&ctx);
                }
            }
            return;
        }
        let mut pick: Option<(String, Pick)> = None;
        ui_kit::scroll(ui, "cloud_page", |ui| {
            ui.add_space(8.0);
            for c in &live {
                let here = self.cloud.index.path_of(&c.id).is_some();
                let detail = clip_words(c, if here { "On this computer" } else { "Only in the cloud" });
                if let Some(x) = self.cloud_row(ui, c, &detail, |ui| {
                    let mut x = None;
                    if Btn::new(Kind::DangerText, "Delete").small().tip("Into Recently deleted, for 30 days. Its link stops working.").show(ui).clicked() {
                        x = Some(Pick::Delete);
                    }
                    let share = if c.link.is_some() { "Copy link" } else { "Share" };
                    if Btn::ghost(share).small().tip("A link that plays it in any browser, and right in chats").show(ui).clicked() {
                        x = Some(Pick::Link);
                    }
                    if !here && Btn::normal("Download").small().tip("Back to this computer, as it was").show(ui).clicked() {
                        x = Some(Pick::Download);
                    }
                    x
                }) {
                    pick = Some((c.id.clone(), x));
                }
            }
            if !deleted.is_empty() {
                ui.add_space(20.0);
                ui.label(theme::text("Recently deleted", 15.0, W::Semibold).color(p.text));
                ui.add_space(2.0);
                ui.label(theme::text("Deleted clips go for good 30 days after they're deleted. Their links work again if you restore them.", 13.0, W::Regular).color(p.text3));
                ui.add_space(8.0);
                for c in &deleted {
                    let detail = clip_words(c, &gone_words(c.deleted_at.as_deref()));
                    if let Some(x) = self.cloud_row(ui, c, &detail, |ui| {
                        let mut x = None;
                        if Btn::new(Kind::DangerText, "Delete now").small().tip("Gone for good: it can't be restored").show(ui).clicked() {
                            x = Some(Pick::DeleteNow);
                        }
                        if Btn::normal("Restore").small().show(ui).clicked() {
                            x = Some(Pick::Restore);
                        }
                        x
                    }) {
                        pick = Some((c.id.clone(), x));
                    }
                }
            }
            ui.add_space(28.0);
        });
        if let Some((id, x)) = pick {
            match x {
                Pick::Download => self.download(&ctx, id),
                Pick::Delete => self.cloud_request(&ctx, format!("remove:{id}"), move || cloud::delete(&id, false)),
                Pick::DeleteNow => self.cloud_request(&ctx, format!("remove:{id}"), move || cloud::delete(&id, true)),
                Pick::Restore => self.cloud_request(&ctx, format!("restore:{id}"), move || cloud::restore(&id)),
                Pick::Link => {
                    // A link it has: copied. None yet: made (at once), then copied.
                    match self.cloud.remote.as_ref().and_then(|r| r.iter().find(|c| c.id == id)).and_then(|c| c.link.clone()) {
                        Some(url) => {
                            ctx.copy_text(url);
                            self.toast_icon(icon::LINK, format!("Link copied: paste it anywhere ({})", crate::hotkey_label_cmd("V")));
                        }
                        None => match cloud::link(&id) {
                            Ok((_, url)) => {
                                ctx.copy_text(url);
                                self.toast_icon(icon::LINK, format!("Shared, and its link copied: paste it anywhere ({})", crate::hotkey_label_cmd("V")));
                                self.cloud.look_soon();
                            }
                            Err(e) => self.toast_error(format!("Couldn't share it: {e}")),
                        },
                    }
                }
            }
        }
    }

    /// One clip's row: its picture, name and what's known of it, and its
    /// buttons (on the right).
    fn cloud_row(&mut self, ui: &mut egui::Ui, c: &Remote, detail: &str, buttons: impl FnOnce(&mut egui::Ui) -> Option<Pick>) -> Option<Pick> {
        let p = theme::pal(ui);
        let tex = self.cloud_picture(ui.ctx(), &c.id);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::hover());
        let pic = Rect::from_min_size(rect.left_top() + vec2(0.0, 4.0), vec2(96.0, 54.0));
        ui.painter().rect_filled(pic, ui_kit::RADIUS, p.raise);
        if let Some(t) = tex {
            egui::Image::from_texture((t.id(), pic.size())).corner_radius(ui_kit::RADIUS).paint_at(ui, pic);
        }
        let text_left = pic.right() + 12.0;
        let mut out = None;
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(egui::pos2(text_left, rect.top()), rect.max)).layout(egui::Layout::right_to_left(egui::Align::Center)));
        row.spacing_mut().item_spacing.x = 6.0;
        if let Some(x) = buttons(&mut row) {
            out = Some(x);
        }
        let room = (row.min_rect().left() - text_left - 12.0).max(40.0);
        let title = ui.painter().layout_job(ui_kit::single_line_job(&c.title, theme::font(14.0, W::Medium), p.text, room));
        ui.painter().galley(egui::pos2(text_left, rect.center().y - 18.0), title, p.text);
        let sub = ui.painter().layout_job(ui_kit::single_line_job(detail, theme::font(12.5, W::Regular), p.text3, room));
        ui.painter().galley(egui::pos2(text_left, rect.center().y + 2.0), sub, p.text3);
        out
    }

    fn cloud_picture(&mut self, ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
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
                return self.cloud_picture(ctx, id);
            }
            None => {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (i, ctx2) = (id.to_owned(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(cloud::picture(&i));
            ctx2.request_repaint();
        });
        self.cloud.pictures.insert(id.to_owned(), Picture::Loading(rx));
        None
    }
}

enum Pick {
    Download,
    Delete,
    DeleteNow,
    Restore,
    Link,
}

/// What's said under a clip's name: its game, when it was recorded, its
/// length and size, and where it is.
fn clip_words(c: &Remote, where_: &str) -> String {
    let mut parts = Vec::new();
    if let Some(g) = &c.game {
        parts.push(g.clone());
    }
    if let Some(d) = c.recorded_at.as_deref().and_then(crate::account::date_of) {
        parts.push(d);
    }
    parts.push(crate::thumbs::format_duration(Duration::from_millis(c.duration_ms.max(0) as u64)));
    parts.push(size_words(c.size));
    parts.push(where_.to_owned());
    parts.join(", ")
}

/// When a deleted clip goes for good.
fn gone_words(deleted_at: Option<&str>) -> String {
    let Some(t) = deleted_at.and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok()) else { return "Deleted".into() };
    let gone = t + chrono::Duration::days(30);
    let left = (gone.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days().max(0);
    match left {
        0 => "Goes for good today".into(),
        1 => "Goes for good tomorrow".into(),
        n => format!("Goes for good in {n} days"),
    }
}

/// `225 MB`, `1.4 GB`.
pub(crate) fn size_words(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1e9 {
        let gb = b / 1e9;
        if gb >= 100.0 { format!("{gb:.0} GB") } else { format!("{gb:.1} GB") }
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
        assert_eq!(size_words(500_000_000_000), "500 GB");
        assert_eq!(gone_words(None), "Deleted");
        let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        assert_eq!(gone_words(Some(&yesterday)), "Goes for good in 28 days");
    }
}
