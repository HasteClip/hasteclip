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
//! A clip only in the cloud has no file to agree on: its collections and
//! markers are the cloud's, and its card moves when it's moved or renamed
//! on another computer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::App;
use crate::clips::Clip;
use crate::cloud::{self, Details, Entry, Remote};

impl App {
    /// The list came in with changes: other computers' changes to clips'
    /// details, applied here.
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
            if self.pushing(&entry.id) || self.busy_with(&path) {
                continue;
            }
            let Some(clip) = self.clips.iter().find(|c| c.path == path && !c.cloud_only()).cloned() else { continue };
            let ours = self.cloud_details(&clip);
            // Never agreed on (backed up by an older version of the app):
            // what's here is the clip as it is.
            let base = entry.synced.clone().unwrap_or_else(|| ours.clone());
            if theirs == base {
                continue;
            }
            let merged = merge(&base, &ours, &theirs);
            if let Some(to) = self.apply_details(ctx, &clip, &ours, &merged) {
                moved |= to != clip.path;
                self.cloud.index.update(&to, |e| e.synced = Some(merged.clone()));
                if !same_details(&merged, &theirs) {
                    let (id, d) = (entry.id.clone(), merged.clone());
                    self.cloud_request(ctx, format!("details:{id}"), move || cloud::rename(&id, &d));
                }
            }
        }
        // Clips only in the cloud: where they sit, their collections and
        // markers, as the cloud has them.
        let lib = self.settings.output_dir.clone();
        let only: Vec<Clip> = self.clips.iter().filter(|c| c.cloud_only()).cloned().collect();
        for clip in only {
            let Some(id) = clip.cloud.clone() else { continue };
            let Some(theirs) = by_id.get(id.as_str()).and_then(|r| r.meta.clone()) else { continue };
            if self.pushing(&id) {
                continue;
            }
            let place = cloud::place_of(&theirs);
            let mut at = clip.path.clone();
            match self.cloud.index.home_from(&id) {
                // Moved or renamed on another computer: its card follows.
                Some(from) if from != place => {
                    let home = crate::cloud_ui::home_in_library(&lib, &theirs, &clip.title());
                    let taken: Vec<PathBuf> = self.clips.iter().filter(|c| c.path != clip.path).map(|c| c.path.clone()).collect();
                    let to = cloud::free_name_among(&home, |p| taken.iter().any(|t| t == p) || p.exists());
                    if to != clip.path {
                        self.follow_rename(ctx, &clip.path, &to);
                        at = to.clone();
                        moved = true;
                    }
                    self.cloud.index.set_home(&id, &to, place);
                }
                Some(_) => {}
                // First seen here: it stays where it's put.
                None => self.cloud.index.set_home(&id, &clip.path, place),
            }
            self.set_collections(&at, &theirs.collections);
            if crate::moments::of(&at) != theirs.moments {
                crate::moments::forget(std::slice::from_ref(&at));
                crate::moments::put(&at, theirs.moments.clone());
            }
        }
        if moved {
            self.refresh_clips();
        }
    }

    /// Whether the clip's details are on their way up from here (what the
    /// cloud says of them now is from before).
    fn pushing(&self, id: &str) -> bool {
        self.cloud.pushing(id)
    }

    /// Whether a clip is open or being saved: what's on its file waits.
    fn busy_with(&self, path: &Path) -> bool {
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
fn same_details(a: &Details, b: &Details) -> bool {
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
    fn details_alike_but_for_order_are_the_same() {
        assert!(same_details(&details("a.mp4", &["x", "y"], &[]), &details("a.mp4", &["y", "x"], &[])));
        assert!(!same_details(&details("a.mp4", &["x"], &[]), &details("a.mp4", &["y"], &[])));
    }
}
