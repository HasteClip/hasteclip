//! Clips' details between computers (see `cloud_ui.rs`): a name, folder,
//! markers or collections changed on another computer apply here, and one
//! changed here goes up ([`App::push_details`]).
//!
//! Each clip here keeps the details last agreed with the cloud. What differs
//! from them on each side is what changed there; where both changed the same
//! thing, this computer's change wins (it's the one in front of you).
//! Collections merge one by one, so a clip added to one collection here and
//! another there ends up in both.
//!
//! Collections are kept in the cloud as themselves: an id and a name each
//! ([`App::sync_collections`]), merged the same way from those last agreed
//! on. A clip's details say which it's in by id, so renaming or deleting a
//! collection is one change, made the same on every computer and on the web.
//! A collection here and one of the same name in the cloud are one (it takes
//! the cloud's id). Clips sent up before collections were kept in the cloud
//! say theirs by name: those are read as the collections of those names, and
//! go up again by id.
//!
//! What's agreed on only ever moves to what the cloud has: what got there
//! from here (once it's there), or the cloud's own when the two are merged.
//! So a change that didn't get to the cloud (offline) is still a change here
//! next time, and goes up then; it's never taken back by the merge.
//!
//! A clip only in the cloud has its card here, merged the same way from the
//! details last agreed for it (kept with where the card sits): its
//! collections and markers, and where it sits (it moves when it's moved or
//! renamed on another computer). Its version is always the cloud's.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::App;
use crate::clips::Clip;
use crate::cloud::{self, Details, Entry, Remote, RemoteCollection};

impl App {
    /// The list came in: other computers' changes to clips' details,
    /// applied here. Every time it comes in, not only when it changed: a
    /// clip left for later (open then, or its own details on their way up)
    /// has its turn. One whose details the cloud has as agreed on is passed
    /// over quickly.
    pub(crate) fn sync_details(&mut self, ctx: &egui::Context) {
        let Some(remote) = self.cloud.remote.clone() else { return };
        let by_id: HashMap<&str, &Remote> = remote.iter().map(|r| (r.id.as_str(), r)).collect();
        let mut moved = false;
        // Clips here.
        let here: Vec<(PathBuf, Entry)> = self.cloud.index.all().map(|(p, e)| (p, e.clone())).collect();
        for (path, entry) in here {
            let Some(r) = by_id.get(entry.id.as_str()) else { continue };
            // Coming down whole (a newer version), or not there now: as it is.
            let Some(raw) = r.meta.clone().filter(|_| r.live() && !entry.behind) else { continue };
            // Its collections by id (an older app's said them by name: those
            // go up again, by id).
            let theirs = self.with_collection_ids(raw.clone());
            let by_name = !same_details(&theirs, &raw);
            // Unchanged in the cloud since it was agreed on: what changed
            // here (if anything) goes up as it is.
            if !by_name && entry.synced.as_ref().is_some_and(|s| same_details(s, &theirs)) {
                continue;
            }
            // Its own on their way up: once they're there.
            if self.pushing(&entry.id) || self.busy_with(&path) {
                continue;
            }
            let Some(clip) = self.clips.iter().find(|c| c.path == path && !c.cloud_only()).cloned() else { continue };
            let ours = self.cloud_details(&clip);
            // Never agreed on (backed up by an older version of the app):
            // what's here is the clip as it is.
            let base = match entry.synced.clone() {
                Some(s) => self.with_collection_ids(s),
                None => ours.clone(),
            };
            if same_details(&theirs, &base) && !by_name {
                continue;
            }
            let merged = merge(&base, &ours, &theirs);
            if let Some(to) = self.apply_details(ctx, &clip, &ours, &merged) {
                moved |= to != clip.path;
                // Agreed on: what the cloud has. What's merged in from here
                // goes up (and collections said by name, by id).
                self.cloud.index.update(&to, |e| e.synced = Some(theirs.clone()));
                if !same_details(&merged, &raw) {
                    self.details_due(&entry.id, Duration::ZERO);
                }
            }
        }
        // Clips only in the cloud: their cards here are merged the same way
        // (where they sit, their collections and markers).
        let only: Vec<Clip> = self.clips.iter().filter(|c| c.cloud_only()).cloned().collect();
        for clip in only {
            let Some(id) = clip.cloud.clone() else { continue };
            let Some(raw) = by_id.get(id.as_str()).filter(|r| r.live()).and_then(|r| r.meta.clone()) else { continue };
            let theirs = self.with_collection_ids(raw.clone());
            // Said by name (an older app's): they go up by id.
            let by_name = !same_details(&theirs, &raw);
            let synced = self.cloud.index.home_synced(&id).cloned().map(|s| self.with_collection_ids(s));
            if self.pushing(&id) || (!by_name && synced.as_ref().is_some_and(|s| same_details(s, &theirs))) {
                continue;
            }
            match synced {
                Some(base) => {
                    let ours = self.card_details(&clip, &base);
                    let mut merged = merge(&base, &ours, &theirs);
                    // The version is the cloud's: there's none here.
                    merged.edit_id.clone_from(&theirs.edit_id);
                    merged.original.clone_from(&theirs.original);
                    moved |= self.apply_to_card(ctx, &clip, &id, &merged);
                    if !same_details(&merged, &raw) {
                        self.details_due(&id, Duration::ZERO);
                    }
                }
                // Never agreed on here (first seen, or by an older version
                // of the app): as the cloud has it, unless it was changed
                // here and that's not up yet.
                None if self.cloud.details_waiting(&id) => continue,
                None => {
                    moved |= self.apply_to_card(ctx, &clip, &id, &theirs);
                    if by_name {
                        self.details_due(&id, Duration::ZERO);
                    }
                }
            }
            self.cloud.index.set_home_synced(&id, theirs);
        }
        if moved {
            self.refresh_clips();
        }
    }

    /// A card's details: `onto` (the cloud's), with what the card here
    /// says (where it sits, its collections and markers).
    pub(crate) fn card_details(&self, clip: &Clip, onto: &Details) -> Details {
        let here = self.cloud_details(clip);
        let mut d = onto.clone();
        d.title = here.title;
        d.file = here.file;
        d.game = here.folder.clone();
        d.folder = here.folder;
        d.moments = here.moments;
        d.collections = here.collections;
        d
    }

    /// Make a clip only in the cloud's card as `to` says: where it sits (it
    /// moves when it was moved or renamed on another computer), its
    /// collections and markers. Whether it moved.
    fn apply_to_card(&mut self, ctx: &egui::Context, clip: &Clip, id: &str, to: &Details) -> bool {
        let lib = self.settings.output_dir.clone();
        let place = cloud::place_of(to);
        let mut at = clip.path.clone();
        let mut moved = false;
        match self.cloud.index.home_from(id) {
            // Moved or renamed on another computer: its card follows.
            Some(from) if from != place => {
                let home = crate::cloud_ui::home_in_library(&lib, to, &clip.title());
                let taken: Vec<PathBuf> = self.clips.iter().filter(|c| c.path != clip.path).map(|c| c.path.clone()).collect();
                let dest = cloud::free_name_among(&home, |p| taken.iter().any(|t| t == p) || p.exists());
                if dest != clip.path {
                    self.follow_rename(ctx, &clip.path, &dest);
                    at = dest.clone();
                    moved = true;
                }
                self.cloud.index.set_home(id, &dest, place);
            }
            Some(_) => {}
            // First seen here: it stays where it's put.
            None => self.cloud.index.set_home(id, &clip.path, place),
        }
        self.set_collections(&at, &to.collections);
        if crate::moments::of(&at) != to.moments {
            crate::moments::forget(std::slice::from_ref(&at));
            crate::moments::put(&at, to.moments.clone());
        }
        moved
    }

    /// Whether the clip's details are on their way up from here (what the
    /// cloud says of them now is from before).
    fn pushing(&self, id: &str) -> bool {
        self.cloud.pushing(id)
    }

    /// Whether a clip is open or being saved: what's on its file waits.
    pub(crate) fn busy_with(&self, path: &Path) -> bool {
        self.viewer.as_ref().is_some_and(|v| v.clip() == path) || self.editor.as_ref().is_some_and(|e| e.clip() == path) || self.renders.iter().any(|r| r.source == path || r.dest == path)
    }

    /// Make the clip here as `to` says (from `now`): its name and folder
    /// (the file moves), markers and collections. Where it is after.
    fn apply_details(&mut self, ctx: &egui::Context, clip: &Clip, now: &Details, to: &Details) -> Option<PathBuf> {
        let mut at = clip.path.clone();
        if cloud::place_of(to) != cloud::place_of(now) {
            let lib = self.settings.output_dir.clone();
            let home = crate::cloud_ui::home_in_library(&lib, to, &to.title);
            let dest = cloud::free_name_among(&home, |p| p != clip.path.as_path() && (p.exists() || self.clips.iter().any(|c| c.path == p)));
            if let Some(dir) = dest.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            match self.place_clip_as(ctx, &clip.path, &dest, false) {
                Ok(()) => at = dest,
                Err(e) => {
                    log::warn!("couldn't move {} as another computer did: {e}", clip.path.display());
                    return None;
                }
            }
        }
        if to.moments != now.moments {
            crate::moments::forget(std::slice::from_ref(&at));
            crate::moments::put(&at, to.moments.clone());
        }
        self.set_collections(&at, &to.collections);
        Some(at)
    }

    /// The clip at `path` is in these collections (by id), and no others.
    /// One that isn't here (deleted meanwhile) is passed over.
    fn set_collections(&mut self, path: &Path, ids: &[String]) {
        let one = [path.to_path_buf()];
        let here: Vec<String> = self.collections.list().iter().map(|c| c.id.clone()).collect();
        for id in &here {
            let inside = self.collections.contains(id, path);
            let wanted = ids.contains(id);
            if inside && !wanted {
                self.collections.remove(id, &one);
            } else if wanted && !inside {
                self.collections.add(id, &one);
            }
        }
    }

    /// A clip's details with its collections by id: one said by name (sent
    /// up by an older version of the app) is the collection of that name,
    /// here or in the cloud.
    pub(crate) fn with_collection_ids(&self, mut d: Details) -> Details {
        d.collections = self.collection_ids(&d.collections);
        d
    }

    /// Collections, by id or by name, as ids: of collections here or in the
    /// cloud now. One that isn't (deleted, or a name a collection had before
    /// it was renamed) is left out: never made again from a name, or a
    /// deleted collection would come back, and a renamed one twice. (A clip
    /// stays in its collections here: those are by id, and merged in.)
    pub(crate) fn collection_ids(&self, entries: &[String]) -> Vec<String> {
        let cloud = self.cloud.remote_collections.as_deref().unwrap_or_default();
        let mut out: Vec<String> = Vec::new();
        for e in entries {
            let here = self.collections.get(e).is_some();
            let live = cloud.iter().any(|c| &c.id == e && !c.deleted);
            let id = if here || live {
                Some(e.clone())
            } else if cloud.iter().any(|c| &c.id == e) || looks_like_id(e) {
                None
            } else {
                let lower = e.to_lowercase();
                self.collections
                    .list()
                    .iter()
                    .find(|c| c.name.to_lowercase() == lower)
                    .map(|c| c.id.clone())
                    .or_else(|| cloud.iter().find(|c| !c.deleted && c.name.to_lowercase() == lower).map(|c| c.id.clone()))
            };
            if let Some(id) = id
                && !out.contains(&id)
            {
                out.push(id);
            }
        }
        out
    }

    /// The cloud's collections came in: theirs and the ones here made the
    /// same, from what was last agreed on (renamed or deleted on one side:
    /// on the other too; renamed on both: this computer's name). One new
    /// there is here now (one of the same name made here takes its id); one
    /// new here goes up.
    pub(crate) fn sync_collections(&mut self, ctx: &egui::Context) {
        let Some(remote) = self.cloud.remote_collections.clone() else { return };
        let here: Vec<(String, String)> = self.collections.list().iter().map(|c| (c.id.clone(), c.name.clone())).collect();
        let sending: HashSet<String> = self.cloud.collections_sent.keys().cloned().collect();
        let steps = plan_collections(&remote, &here, self.cloud.index.agreed_collections(), &sending);
        let mut changed = false;
        for step in steps {
            match step {
                Step::Agree(id, name) => self.cloud.index.set_agreed_collection(&id, name.as_deref()),
                Step::Rename(id, name) => {
                    self.collections.rename(&id, &name);
                    self.cloud.index.set_agreed_collection(&id, Some(&name));
                    changed = true;
                }
                Step::Take { id, name, twin } => {
                    match twin {
                        Some(t) => {
                            self.collections.rekey(&t, &id);
                            self.collections.rename(&id, &name);
                        }
                        None => self.collections.insert(&id, &name),
                    }
                    self.cloud.index.set_agreed_collection(&id, Some(&name));
                    changed = true;
                }
                Step::Delete(id) => {
                    self.collections.delete(&id);
                    self.cloud.index.set_agreed_collection(&id, None);
                    changed = true;
                }
                Step::Send(id, name) => self.send_collection(ctx, &id, name),
            }
        }
        if changed {
            self.library_filter.retain(&self.clips, &self.collections, &self.links);
        }
    }

    /// Collection `id` goes up as `name`, or (`None`) is deleted in the
    /// cloud. One at a time for a collection.
    fn send_collection(&mut self, ctx: &egui::Context, id: &str, name: Option<String>) {
        if self.cloud.collections_sent.contains_key(id) {
            return;
        }
        self.cloud.collections_sent.insert(id.to_owned(), name.clone());
        let i = id.to_owned();
        self.cloud_request(ctx, format!("collection:{id}"), move || match name {
            Some(n) => cloud::put_collection(&i, &n),
            None => cloud::delete_collection(&i),
        });
    }

    /// A collection got to the cloud (or didn't): agreed on as sent. A name
    /// another of the account's has (made on another computer meanwhile)
    /// isn't taken: the cloud's stays. Not reachable: again at the next look.
    pub(crate) fn collection_sent(&mut self, id: &str, result: Result<(), String>) {
        let Some(sent) = self.cloud.collections_sent.remove(id) else { return };
        match result {
            Ok(()) => {
                self.cloud.index.set_agreed_collection(id, sent.as_deref());
                let list = self.cloud.remote_collections.get_or_insert_with(Vec::new);
                match (&sent, list.iter_mut().find(|c| c.id == id)) {
                    (Some(n), Some(c)) => {
                        c.name.clone_from(n);
                        c.deleted = false;
                    }
                    (Some(n), None) => list.push(RemoteCollection { id: id.to_owned(), name: n.clone(), deleted: false }),
                    (None, Some(c)) => c.deleted = true,
                    (None, None) => {}
                }
            }
            Err(e) if sent.is_some() && e.contains("already have a collection") => {
                let theirs = self.cloud.remote_collections.as_ref().and_then(|l| l.iter().find(|c| c.id == id && !c.deleted)).map(|c| c.name.clone());
                if let Some(theirs) = theirs {
                    self.collections.rename(id, &theirs);
                    self.cloud.index.set_agreed_collection(id, Some(&theirs));
                    self.toast_error("Couldn't rename the collection: you already have one with that name");
                }
                self.cloud.look_soon();
            }
            Err(_) => {}
        }
    }
}

/// What a clip's details become, from those last agreed on (`base`), this
/// computer's (`ours`) and the cloud's (`theirs`): each changed thing from
/// where it changed, this computer's where both did; collections name by
/// name.
pub(crate) fn merge(base: &Details, ours: &Details, theirs: &Details) -> Details {
    let mut out = theirs.clone();
    // Where it is and what it's called go together (its file's named after
    // it): moved or renamed here, it's as it is here.
    if cloud::place_of(ours) != cloud::place_of(base) {
        out.file = ours.file.clone();
        out.folder = ours.folder.clone();
        out.game = ours.game.clone();
        out.title = ours.title.clone();
    }
    if ours.moments != base.moments {
        out.moments = ours.moments.clone();
    }
    // The version itself is this one's: the cloud's details are of the same
    // version (a newer one comes down whole instead).
    out.edit_id = ours.edit_id.clone();
    out.original = ours.original.clone();
    out.edit = ours.edit.clone();
    let mut names: Vec<String> = Vec::new();
    for n in base.collections.iter().chain(&ours.collections).chain(&theirs.collections) {
        if names.contains(n) {
            continue;
        }
        let gone_here = base.collections.contains(n) && !ours.collections.contains(n);
        let gone_there = base.collections.contains(n) && !theirs.collections.contains(n);
        if !gone_here && !gone_there {
            names.push(n.clone());
        }
    }
    out.collections = names;
    out
}

/// One thing to do to make the collections here and the cloud's the same.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Agreed on as it is (`None`: gone on both sides).
    Agree(String, Option<String>),
    /// Renamed there: here too.
    Rename(String, String),
    /// New there: here now (`twin`: one of the same name made here, which
    /// takes its id).
    Take { id: String, name: String, twin: Option<String> },
    /// Deleted there: here too.
    Delete(String),
    /// Changed here: up (`None`: its delete).
    Send(String, Option<String>),
}

/// What makes the collections here (`here`: ids and names) and the cloud's
/// (`remote`) the same, from those last agreed on (`agreed`): what changed
/// on one side changes on the other; renamed on both, this computer's name
/// goes up. Ones on their way up (`sending`) wait.
pub(crate) fn plan_collections(remote: &[RemoteCollection], here: &[(String, String)], agreed: &HashMap<String, String>, sending: &HashSet<String>) -> Vec<Step> {
    let name_here = |id: &str| here.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone());
    let in_cloud: HashSet<&str> = remote.iter().map(|c| c.id.as_str()).collect();
    let mut steps = Vec::new();
    let mut twins: HashSet<String> = HashSet::new();
    for c in remote.iter().filter(|c| !c.deleted && !sending.contains(&c.id)) {
        match name_here(&c.id) {
            Some(n) if n == c.name => steps.push(Step::Agree(c.id.clone(), Some(c.name.clone()))),
            Some(n) if agreed.get(&c.id) == Some(&n) => steps.push(Step::Rename(c.id.clone(), c.name.clone())),
            Some(n) => steps.push(Step::Send(c.id.clone(), Some(n))),
            None if agreed.contains_key(&c.id) => steps.push(Step::Send(c.id.clone(), None)),
            None => {
                let lower = c.name.to_lowercase();
                let twin = here.iter().find(|(i, n)| n.to_lowercase() == lower && !in_cloud.contains(i.as_str()) && !twins.contains(i)).map(|(i, _)| i.clone());
                if let Some(t) = &twin {
                    twins.insert(t.clone());
                }
                steps.push(Step::Take { id: c.id.clone(), name: c.name.clone(), twin });
            }
        }
    }
    for c in remote.iter().filter(|c| c.deleted && !sending.contains(&c.id)) {
        if name_here(&c.id).is_some() {
            steps.push(Step::Delete(c.id.clone()));
        } else if agreed.contains_key(&c.id) {
            steps.push(Step::Agree(c.id.clone(), None));
        }
    }
    for (id, name) in here {
        if !in_cloud.contains(id.as_str()) && !twins.contains(id) && !sending.contains(id) {
            steps.push(Step::Send(id.clone(), Some(name.clone())));
        }
    }
    steps
}

/// Whether a collection's entry looks like an id (the app's are 32 hex
/// digits), not a name.
fn looks_like_id(e: &str) -> bool {
    e.len() == 32 && e.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A clip of this computer's, for [`plan_elsewhere`]: where it is, its
/// entry in the cloud's index, whether its file is still the version in the
/// cloud, and whether it's busy now (open, saving an edit, going up or
/// down, a request about it on its way).
pub(crate) struct Mine<'a> {
    pub path: &'a Path,
    pub entry: &'a Entry,
    pub unchanged: bool,
    pub busy: bool,
}

/// What a clip here comes to when its cloud copy was deleted elsewhere, or
/// came back.
#[derive(Debug, PartialEq)]
pub(crate) enum Elsewhere {
    /// Deleted everywhere: the copy here goes to the Bin.
    Bin(PathBuf),
    /// Deleted from the cloud only (or everywhere, but edited here since):
    /// it stays here, not backed up again by itself.
    KeepOut(PathBuf),
    /// Back in the cloud: backed up as any clip again.
    Clear(PathBuf),
}

/// How long a delete made everywhere is seen before a computer puts its
/// copy in the Bin: an Undo straight after costs no computer its copy.
pub(crate) const BIN_AFTER: Duration = Duration::from_secs(30);

/// What this computer does about its clips whose cloud copies were deleted
/// elsewhere (on another computer, or on the web), or came back. `seen`:
/// when each delete made everywhere was first seen here, by id. This
/// computer's own deletes never come here: they leave the index's clips at
/// once.
pub(crate) fn plan_elsewhere(mine: &[Mine], remote: &[Remote], seen: &HashMap<String, Instant>, now: Instant) -> Vec<Elsewhere> {
    let by_id: HashMap<&str, &Remote> = remote.iter().filter(|r| r.state == "ready").map(|r| (r.id.as_str(), r)).collect();
    let mut out = Vec::new();
    for m in mine.iter().filter(|m| !m.busy) {
        let Some(r) = by_id.get(m.entry.id.as_str()) else { continue };
        let path = m.path.to_path_buf();
        if r.deleted_at.is_none() {
            if m.entry.kept_out {
                out.push(Elsewhere::Clear(path));
            }
        } else if !r.deleted_everywhere || !m.unchanged {
            if !m.entry.kept_out {
                out.push(Elsewhere::KeepOut(path));
            }
        } else if seen.get(&r.id).is_some_and(|at| now.duration_since(*at) >= BIN_AFTER) {
            out.push(Elsewhere::Bin(path));
        }
    }
    out
}

/// The same details, collections in any order.
pub(crate) fn same_details(a: &Details, b: &Details) -> bool {
    let mut x = a.clone();
    let mut y = b.clone();
    x.collections.sort();
    y.collections.sort();
    x == y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(file: &str, collections: &[&str], markers: &[f64]) -> Details {
        Details {
            title: file.trim_end_matches(".mp4").into(),
            file: file.into(),
            folder: Some("CS2".into()),
            game: Some("CS2".into()),
            collections: collections.iter().map(|s| (*s).to_owned()).collect(),
            moments: crate::moments::Moments { kills: Vec::new(), markers: markers.to_vec() },
            ..Details::default()
        }
    }

    #[test]
    fn each_side_keeps_what_it_changed() {
        let base = details("Ace.mp4", &["Best"], &[1.0]);
        // Renamed there, a marker added here: both.
        let ours = details("Ace.mp4", &["Best"], &[1.0, 2.0]);
        let theirs = details("Clutch.mp4", &["Best"], &[1.0]);
        let m = merge(&base, &ours, &theirs);
        assert_eq!((m.file.as_str(), m.moments.markers.as_slice()), ("Clutch.mp4", &[1.0, 2.0][..]));
        // Renamed on both: this computer's name.
        let ours = details("Mine.mp4", &["Best"], &[1.0]);
        assert_eq!(merge(&base, &ours, &theirs).file, "Mine.mp4");
    }

    #[test]
    fn collections_merge_name_by_name() {
        let base = details("Ace.mp4", &["Best", "Old"], &[]);
        // Added to Funny here, to Clutches there, taken out of Old there.
        let ours = details("Ace.mp4", &["Best", "Old", "Funny"], &[]);
        let theirs = details("Ace.mp4", &["Best", "Clutches"], &[]);
        let mut got = merge(&base, &ours, &theirs).collections;
        got.sort();
        assert_eq!(got, ["Best", "Clutches", "Funny"]);
        // Taken out here: out.
        let ours = details("Ace.mp4", &["Old"], &[]);
        assert_eq!(merge(&base, &ours, &base).collections, ["Old"]);
    }

    #[test]
    fn a_change_that_didnt_get_up_isnt_taken_back() {
        // Put in Best here, offline: what's agreed on stays what the cloud
        // has until the change is there.
        let agreed = details("Ace.mp4", &[], &[]);
        let here = details("Ace.mp4", &["Best"], &[]);
        // Renamed on another computer meanwhile: both.
        let theirs = details("Clutch.mp4", &[], &[]);
        let m = merge(&agreed, &here, &theirs);
        assert_eq!((m.file.as_str(), m.collections.as_slice()), ("Clutch.mp4", &["Best".to_owned()][..]));
        // Had it moved to the change before it was there, the merge would
        // take the change back.
        assert!(merge(&here, &here, &agreed).collections.is_empty());
    }

    fn remote(id: &str, name: &str, deleted: bool) -> RemoteCollection {
        RemoteCollection { id: id.into(), name: name.into(), deleted }
    }

    fn here(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(i, n)| ((*i).to_owned(), (*n).to_owned())).collect()
    }

    #[test]
    fn collections_change_on_both_sides_as_they_changed_on_one() {
        let agreed: HashMap<String, String> = [("a", "Best"), ("b", "Funny"), ("c", "Old"), ("d", "Gone")].iter().map(|(i, n)| ((*i).into(), (*n).into())).collect();
        let cloud = [
            remote("a", "Best of all", false), // renamed there
            remote("b", "Funny", false),       // renamed here
            remote("c", "Old", false),         // deleted here
            remote("d", "Gone", true),         // deleted there
            remote("e", "New there", false),   // new there
        ];
        let mine = here(&[("a", "Best"), ("b", "Very funny"), ("d", "Gone"), ("f", "New here")]);
        let steps = plan_collections(&cloud, &mine, &agreed, &HashSet::new());
        assert_eq!(steps, vec![
            Step::Rename("a".into(), "Best of all".into()),
            Step::Send("b".into(), Some("Very funny".into())),
            Step::Send("c".into(), None),
            Step::Take { id: "e".into(), name: "New there".into(), twin: None },
            Step::Delete("d".into()),
            Step::Send("f".into(), Some("New here".into())),
        ]);
    }

    #[test]
    fn the_same_name_made_on_two_computers_is_one_collection() {
        // Made here (as "best") before it was in the cloud, where another
        // computer made "Best": it takes the cloud's id, and nothing goes up.
        let steps = plan_collections(&[remote("c1", "Best", false)], &here(&[("local", "best")]), &HashMap::new(), &HashSet::new());
        assert_eq!(steps, vec![Step::Take { id: "c1".into(), name: "Best".into(), twin: Some("local".into()) }]);
        // On its way up already: it waits.
        let sending: HashSet<String> = ["c1".to_owned()].into();
        assert!(plan_collections(&[remote("c1", "Best", false)], &here(&[("c1", "Other")]), &HashMap::new(), &sending).is_empty());
    }

    #[test]
    fn collections_said_by_name_or_id_are_told_apart() {
        assert!(looks_like_id("0123456789abcdef0123456789abcdef"));
        assert!(!looks_like_id("Best"));
        assert!(!looks_like_id("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn the_edit_is_this_versions() {
        let base = details("Ace.mp4", &[], &[]);
        let mut ours = base.clone();
        ours.edit = Some(cloud::EditSpan { parts: vec![(2.0, 5.0), (8.0, 9.0)], recording: 12.0 });
        // The cloud has an older app's details, without it: it goes up.
        assert_eq!(merge(&base, &ours, &base).edit, ours.edit);
    }

    #[test]
    fn details_alike_but_for_order_are_the_same() {
        assert!(same_details(&details("a.mp4", &["x", "y"], &[]), &details("a.mp4", &["y", "x"], &[])));
        assert!(!same_details(&details("a.mp4", &["x"], &[]), &details("a.mp4", &["y"], &[])));
    }

    fn cloud_clip(id: &str, deleted: Option<bool>) -> Remote {
        serde_json::from_value(serde_json::json!({
            "id": id, "state": "ready", "title": id, "game": null, "recorded_at": null, "duration_ms": 1000, "size": 10,
            "deleted_at": deleted.map(|_| "2026-12-01T10:00:00Z"), "link": null, "deleted_everywhere": deleted.unwrap_or(true),
        }))
        .unwrap()
    }

    #[test]
    fn a_delete_made_elsewhere_comes_here_as_it_was_meant() {
        let now = Instant::now();
        let a_while = now.checked_sub(BIN_AFTER + Duration::from_secs(1)).unwrap();
        let ids = ["everywhere", "just", "edited", "cloud", "back", "open", "live", "kept", "unknown"];
        let entries: Vec<Entry> = ids.iter().map(|id| Entry { id: (*id).into(), kept_out: matches!(*id, "back" | "kept"), ..Entry::default() }).collect();
        let paths: Vec<PathBuf> = ids.iter().map(|id| PathBuf::from(format!("/lib/{id}.mp4"))).collect();
        let mine: Vec<Mine> = entries.iter().zip(&paths).map(|(e, p)| Mine { path: p, entry: e, unchanged: e.id != "edited", busy: e.id == "open" }).collect();
        let remote = [
            cloud_clip("everywhere", Some(true)),
            cloud_clip("just", Some(true)),
            cloud_clip("edited", Some(true)),
            cloud_clip("cloud", Some(false)),
            cloud_clip("back", None),
            cloud_clip("open", Some(true)),
            cloud_clip("live", None),
            cloud_clip("kept", Some(false)),
        ];
        let seen: HashMap<String, Instant> = [("everywhere", a_while), ("just", now), ("edited", a_while), ("open", a_while)].iter().map(|(i, t)| ((*i).to_owned(), *t)).collect();
        let p = |id: &str| PathBuf::from(format!("/lib/{id}.mp4"));
        assert_eq!(
            plan_elsewhere(&mine, &remote, &seen, now),
            [
                // Deleted everywhere a while ago: to the Bin ("just" waits its 30 s).
                Elsewhere::Bin(p("everywhere")),
                // Edited here since: it stays, not backed up again.
                Elsewhere::KeepOut(p("edited")),
                // Deleted from the cloud only: it stays.
                Elsewhere::KeepOut(p("cloud")),
                // Restored: backed up as any clip again. ("open" waits; "live",
                // "kept" and one the list doesn't have: nothing to do.)
                Elsewhere::Clear(p("back")),
            ]
        );
    }
}
