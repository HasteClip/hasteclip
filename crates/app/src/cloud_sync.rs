//! Clips' details between computers (see `cloud_ui.rs`): a name, folder,
//! markers or collections changed on another computer apply here, and one
//! changed here goes up ([`App::push_details`]).
//!
//! Each clip here keeps the details last agreed with the cloud. What differs
//! from them on each side is what changed there; where both changed the same
//! thing, this computer's change wins (it's the one in front of you).
//! Collections merge name by name, so a clip added to one collection here and
//! another there ends up in both.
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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::App;
use crate::clips::Clip;
use crate::cloud::{self, Details, Entry, Remote};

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
            let Some(theirs) = r.meta.clone().filter(|_| r.live() && !entry.behind) else { continue };
            // Unchanged in the cloud since it was agreed on: what changed
            // here (if anything) goes up as it is.
            if entry.synced.as_ref().is_some_and(|s| same_details(s, &theirs)) {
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
            let base = entry.synced.clone().unwrap_or_else(|| ours.clone());
            if same_details(&theirs, &base) {
                continue;
            }
            let merged = merge(&base, &ours, &theirs);
            if let Some(to) = self.apply_details(ctx, &clip, &ours, &merged) {
                moved |= to != clip.path;
                // Agreed on: what the cloud has. What's merged in from here
                // goes up.
                self.cloud.index.update(&to, |e| e.synced = Some(theirs.clone()));
                if !same_details(&merged, &theirs) {
                    self.details_due(&entry.id, Duration::ZERO);
                }
            }
        }
        // Clips only in the cloud: their cards here are merged the same way
        // (where they sit, their collections and markers).
        let only: Vec<Clip> = self.clips.iter().filter(|c| c.cloud_only()).cloned().collect();
        for clip in only {
            let Some(id) = clip.cloud.clone() else { continue };
            let Some(theirs) = by_id.get(id.as_str()).filter(|r| r.live()).and_then(|r| r.meta.clone()) else { continue };
            let synced = self.cloud.index.home_synced(&id).cloned();
            if synced.as_ref().is_some_and(|s| same_details(s, &theirs)) || self.pushing(&id) {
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
                    if !same_details(&merged, &theirs) {
                        self.details_due(&id, Duration::ZERO);
                    }
                }
                // Never agreed on here (first seen, or by an older version
                // of the app): as the cloud has it, unless it was changed
                // here and that's not up yet.
                None if self.cloud.details_waiting(&id) => continue,
                None => moved |= self.apply_to_card(ctx, &clip, &id, &theirs),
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
                    eprintln!("couldn't move {} as another computer did: {e}", clip.path.display());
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

    /// The clip at `path` is in the collections named, and no others.
    fn set_collections(&mut self, path: &Path, names: &[String]) {
        let one = [path.to_path_buf()];
        let now: Vec<(String, String)> = self.collections.list().iter().map(|c| (c.id.clone(), c.name.clone())).collect();
        for (id, name) in &now {
            let inside = self.collections.contains(id, path);
            let wanted = names.contains(name);
            if inside && !wanted {
                self.collections.remove(id, &one);
            }
        }
        let missing: Vec<String> = names.iter().filter(|n| !now.iter().any(|(id, name)| name == *n && self.collections.contains(id, path))).cloned().collect();
        if !missing.is_empty() {
            self.put_in_named_collections(path, &missing);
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
}
