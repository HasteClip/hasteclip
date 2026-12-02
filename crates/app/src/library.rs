//! The clip library: a thumbnail grid grouped by day, newest first.
//!
//! Click a card to play it; hover for a Share button; right-click for everything
//! else. While a capture is running a placeholder card stands in for the clip, so
//! a half-written file never shows up as if it were finished.
//!
//! A sidebar picks what's shown: every clip, one game's (the library's
//! folders), or one of your collections — your own groups of clips, like
//! "Awesome ace clutches" (`collections`). A narrow window puts the same list
//! in a menu on the page's title.
//!
//! Dragging clips works like a file manager: inside the window they can be
//! dropped on a game (moved there) or a collection (added to it); taken out of
//! the window, they're handed to the OS to drop into any app.
//!
//! Selecting works like Photos and Finder: the check circle on a card, ⌘-click
//! or Shift-click start a selection; while one is active a plain click toggles a
//! card instead of playing it, and a bar on top acts on all of them.

use crate::ui_kit::Dismissed as _;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{Pos2, Sense};

use crate::collections::Collections;
use crate::theme;
use crate::ui_kit;
use crate::{App, clips, share, store};


/// The "Rename clip" dialog, or "Rename folder" for one of the library's folders.
pub(crate) struct Rename {
    path: PathBuf,
    name: String,
    error: Option<String>,
    focused: bool,
    folder: bool,
}

/// Which clips the library shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Filter {
    #[default]
    All,
    /// The clips in this folder of the library (a game's).
    Folder(String),
    /// The clips in the library itself, in no folder.
    Loose,
    /// One of your collections, by id.
    Collection(String),
    /// The clips shared with a link: what anyone with their links can watch.
    Shared,
    /// The clips on this computer (screenshots too): what plays without the
    /// internet, and edits at once.
    Here,
    /// The clips only in the cloud: they play from there.
    CloudOnly,
    /// Recently deleted: clips deleted from the cloud, kept there for 30
    /// days (its own page).
    Deleted,
}

/// Whether the library shows clips, screenshots or both: picked on the
/// heading's count where both are (see `App::kind_counts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ShowKind {
    #[default]
    All,
    Clips,
    Screenshots,
}

impl ShowKind {
    pub(crate) fn matches(self, clip: &clips::Clip) -> bool {
        match self {
            ShowKind::All => true,
            ShowKind::Clips => !clip.is_image(),
            ShowKind::Screenshots => clip.is_image(),
        }
    }
}

impl Filter {
    pub(crate) fn matches(&self, clip: &clips::Clip, cols: &Collections, links: &crate::links::Links) -> bool {
        match self {
            Filter::All => true,
            Filter::Folder(name) => clip.folder.as_ref() == Some(name),
            Filter::Loose => clip.folder.is_none(),
            Filter::Collection(id) => cols.contains(id, &clip.path),
            Filter::Shared => links.get(&clip.path).is_some(),
            Filter::Here => !clip.cloud_only(),
            Filter::CloudOnly => clip.cloud_only(),
            Filter::Deleted => false,
        }
    }

    /// Back to all clips once there's nothing left to show: the last clip of a
    /// game moved or deleted, the last link stopped, or the collection
    /// deleted. (An emptied collection stays: you may be about to fill it.)
    pub fn retain(&mut self, clips: &[clips::Clip], cols: &Collections, links: &crate::links::Links) {
        let gone = match self {
            Filter::Collection(id) => cols.get(id).is_none(),
            // Its own page, which says when it's empty.
            Filter::Deleted => false,
            _ => !clips.iter().any(|c| self.matches(c, cols, links)),
        };
        if gone {
            *self = Filter::All;
        }
    }

    /// Make sure the clip at `path` is shown: all clips, if it isn't here.
    pub fn reveal(&mut self, clips: &[clips::Clip], cols: &Collections, links: &crate::links::Links, path: &Path) {
        if clips.iter().any(|c| c.path == path && !self.matches(c, cols, links)) {
            *self = Filter::All;
        }
    }
}

/// Something to show in the library, as the sidebar lists it.
#[derive(Clone)]
pub(crate) struct View {
    pub filter: Filter,
    pub label: String,
    pub count: usize,
}

/// What the sidebar lists: the games (the library's folders, by name, with
/// Desktop and then Other — clips in no folder — last, as they aren't games)
/// and the collections (by name). No games when the library has no folders.
/// The collections' counts are left at 0: the grid counts them its own,
/// quicker way (`library_grid::Shown`).
pub(crate) fn views_without_counts(clips: &[clips::Clip], cols: &Collections) -> (Vec<View>, Vec<View>) {
    let mut games: Vec<View> = Vec::new();
    let mut loose = 0;
    // Newest first, so a folder's place is its newest clip's.
    for clip in clips {
        match &clip.folder {
            Some(f) => match games.iter_mut().find(|c| &c.label == f) {
                Some(c) => c.count += 1,
                None => games.push(View { filter: Filter::Folder(f.clone()), label: f.clone(), count: 1 }),
            },
            None => loose += 1,
        }
    }
    // A fixed order, so nothing moves when a clip is saved.
    games.sort_by_key(|v| (v.label == clips::DESKTOP, v.label.to_lowercase()));
    if !games.is_empty() && loose > 0 {
        games.push(View { filter: Filter::Loose, label: "Other".into(), count: loose });
    }
    let mut collections: Vec<View> = cols
        .list()
        .iter()
        .map(|c| {
            let filter = Filter::Collection(c.id.clone());
            View { filter, label: c.name.clone(), count: 0 }
        })
        .collect();
    collections.sort_by_key(|v| v.label.to_lowercase());
    (games, collections)
}

/// Clips being dragged inside the window.
pub(crate) struct CardDrag {
    pub files: Vec<PathBuf>,
    /// The clip the drag started on, for the picture under the pointer.
    pub clip: PathBuf,
    /// What dropping now would do, as the panel found it this frame.
    pub target: Option<(DropOn, String)>,
}

/// Where dragged clips can go.
#[derive(Clone)]
pub(crate) enum DropOn {
    View(Filter),
    NewCollection,
}

/// The "New collection", "Rename collection" or "Delete collection" dialog.
pub(crate) struct CollectionDialog {
    kind: CollectionDialogKind,
    name: String,
    error: Option<String>,
    focused: bool,
}

enum CollectionDialogKind {
    /// Make one, with these clips in it.
    New(Vec<PathBuf>),
    Rename(String),
    Delete(String),
}

/// Clips picked for a bulk action.
#[derive(Default)]
pub(crate) struct Selection {
    pub paths: HashSet<PathBuf>,
    /// Last card clicked, where a Shift-click range starts.
    anchor: Option<PathBuf>,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn clear(&mut self) {
        self.paths.clear();
        self.anchor = None;
    }

    /// Forget clips that are gone (trashed, renamed, deleted in Finder).
    pub fn retain(&mut self, clips: &[clips::Clip]) {
        self.paths.retain(|p| clips.iter().any(|c| &c.path == p));
        if self.anchor.as_ref().is_some_and(|a| !self.paths.contains(a)) {
            self.anchor = None;
        }
    }

    pub fn toggle(&mut self, path: &PathBuf) {
        if !self.paths.remove(path) {
            self.paths.insert(path.clone());
        }
        self.anchor = Some(path.clone());
    }

    /// Add every clip from the anchor to `path`, in library order.
    pub fn extend_to(&mut self, path: &PathBuf, clips: &[clips::Clip]) {
        let at = |p: &PathBuf| clips.iter().position(|c| &c.path == p);
        match (self.anchor.as_ref().and_then(at), at(path)) {
            (Some(a), Some(b)) => {
                for c in &clips[a.min(b)..=a.max(b)] {
                    self.paths.insert(c.path.clone());
                }
            }
            _ => {
                self.paths.insert(path.clone());
                self.anchor = Some(path.clone());
            }
        }
    }
}

pub(crate) enum Action {
    /// Back these clips up to cloud storage now.
    BackUp(Vec<PathBuf>),
    /// Keep these clips only in the cloud, freeing their room here: they
    /// stay in the library, and play from there.
    KeepOnlyInCloud(Vec<PathBuf>),
    /// Bring these clips that are only in the cloud to this computer.
    Download(Vec<PathBuf>),
    /// Drag the file out of the window (to another app / the desktop).
    DragOut(Vec<PathBuf>, Option<PathBuf>),
    /// Start dragging clips inside the window (from this clip's card).
    StartDrag(Vec<PathBuf>, PathBuf),
    /// Dragged clips were dropped here.
    Drop(Vec<PathBuf>, DropOn),
    Share(PathBuf, ShareChoice),
    /// Write these clips, with their edits, markers and collections, to a
    /// `.hasteclip` file (for another library).
    Export(Vec<PathBuf>),
    /// Ask for `.hasteclip` files and import their clips.
    Import,
    Rename(PathBuf),
    Open(PathBuf),
    /// Play it in the OS default video player instead.
    OpenExternal(PathBuf),
    Edit(PathBuf),
    Trash(PathBuf),
    /// Move clips to this folder of the library (`None`: out of any folder).
    MoveTo(Vec<PathBuf>, Option<String>),
    MoveSelectedTo(Option<String>),
    Filter(Filter),
    /// Show clips, screenshots or both.
    Kind(ShowKind),
    RenameFolder(String),
    RevealFolder(String),
    /// Ask for a name, then make a collection with these clips in it.
    NewCollection(Vec<PathBuf>),
    /// Put these clips in the collection, or take them out (`false`).
    InCollection(Vec<PathBuf>, String, bool),
    RenameCollection(String),
    DeleteCollection(String),
    /// Toggle a card's selection, or (`range`) select up to it from the anchor.
    Select { path: PathBuf, range: bool },
    SelectAll,
    Deselect,
    /// Delete the selected clips.
    TrashSelected,
    /// Settings' Cloud storage pane (from the backup line under the views).
    CloudSettings,
    /// Ask how to free up the space these edited clips' originals take.
    FreeUp(Vec<PathBuf>),
    /// "Delete from the cloud?" for these clips.
    DeleteFromCloud(Vec<PathBuf>),
}

impl App {
    /// Delete clips the way the setting says: to the Recycle Bin, or for good.
    /// Asks first only when deleting for good: to the Bin, the toast says
    /// where they went and offers Undo instead of asking twice.
    pub(crate) fn delete_clips(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        if self.settings.delete_permanently {
            self.confirm_delete = Some(paths.to_vec());
        } else {
            self.delete_now(paths);
        }
    }

    /// "Move … to the Recycle Bin?" or "Delete … for good?", while clips wait
    /// for it, with the clip's picture and name when it's one. Enter confirms.
    pub(crate) fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(paths) = self.confirm_delete.clone() else { return };
        let permanently = self.settings.delete_permanently;
        let bin = store::bin_name();
        let one = match paths.as_slice() {
            [one] => self.clips.iter().find(|c| &c.path == one).cloned(),
            _ => None,
        };
        let what = if paths.len() == 1 { "it" } else { "them" };
        let shared = paths.iter().filter(|p| self.links.get(p).is_some()).count();
        let in_cloud = paths.iter().filter(|p| self.in_places(p) || self.clips.iter().any(|c| c.path == **p && c.cloud_only())).count();
        let title = match (permanently, paths.len()) {
            (true, 1) => "Delete for good?".to_owned(),
            (true, n) => format!("Delete {n} clips for good?"),
            (false, 1) => format!("Move to the {bin}?"),
            (false, n) => format!("Move {n} clips to the {bin}?"),
        };
        let tex = one.as_ref().and_then(|c| self.thumbs.get(ctx, c).and_then(|t| t.texture.clone()));
        let (mut yes, mut no) = (false, false);
        let modal = ui_kit::dialog(ctx, "confirm_delete", 380.0, |ui| {
            ui_kit::dialog_title(ui, &title);
            if let Some(c) = &one {
                clip_row(ui, c, tex.as_ref(), None);
                ui.add_space(8.0);
            }
            ui_kit::dialog_text(ui, &if permanently { format!("You can't get {what} back.") } else { format!("You can get {what} back from the {bin}.") });
            // Other people may be using its link.
            match (shared, paths.len()) {
                (0, _) => {}
                (_, 1) => ui_kit::dialog_text(ui, "It's shared with a link: the link stops working too."),
                (1, _) => ui_kit::dialog_text(ui, "One of them is shared with a link: that link stops working too."),
                (n, _) => ui_kit::dialog_text(ui, &format!("{n} of them are shared with a link: those links stop working too.")),
            }
            // Its cloud copy is the same clip: it goes too (for 30 days).
            match (in_cloud, paths.len()) {
                (0, _) => {}
                (_, 1) => ui_kit::dialog_text(ui, "It's deleted from your other computers too, and Recently deleted keeps it in the cloud for 30 days. To free up space here and keep it, choose Keep only in the cloud instead."),
                (n, _) => ui_kit::dialog_text(ui, &format!("{n} of them are deleted from your other computers too, and Recently deleted keeps them in the cloud for 30 days.")),
            }
            ui_kit::dialog_buttons(ui, |ui| {
                let label = if permanently { "Delete".to_owned() } else { format!("Move to {bin}") };
                yes = ui.add(ui_kit::danger_button(label)).clicked();
                no = ui.add(ui_kit::button("Cancel", false).ghost()).clicked();
            });
            // Enter deletes, as the default action of a confirmation.
            yes |= ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        if yes {
            self.confirm_delete = None;
            self.delete_now(&paths);
        } else if no || modal.dismissed() {
            self.confirm_delete = None;
        }
    }

    /// Delete clips now, everywhere: here, and their cloud copies (to
    /// Recently deleted at once, Undo restoring them). The player moves on to
    /// the next clip if it was showing one of them.
    pub(crate) fn delete_now(&mut self, paths: &[PathBuf]) {
        self.delete_as(paths, Deleting::Everywhere);
    }

    /// Delete clips: everywhere, or (`Deleting::Download`) only the files
    /// here, for good, the clips staying in the library from the cloud.
    pub(crate) fn delete_as(&mut self, paths: &[PathBuf], how: Deleting) {
        let permanently = how == Deleting::Download || self.settings.delete_permanently;
        // Where the player goes if its clip goes: the next clip in what's
        // shown, else the one before.
        let after = self.viewer.as_ref().map(|v| v.clip().to_path_buf()).filter(|c| paths.contains(c)).map(|current| {
            let shown: Vec<&clips::Clip> = self.clips.iter().filter(|c| self.library_filter.matches(c, &self.collections, &self.links)).collect();
            let at = shown.iter().position(|c| c.path == current);
            let left = |c: &&&clips::Clip| !paths.contains(&c.path);
            at.and_then(|i| shown[i + 1..].iter().find(left).or_else(|| shown[..i].iter().rev().find(left))).map(|c| c.path.clone())
        });
        // Let go of the clips first: Windows won't delete a file that's open,
        // and while a clip loads its sound decoders, scrub preview and the
        // player all have it open.
        if after.is_some() {
            self.viewer = None;
        }
        for p in paths {
            media::pcm::release(p);
            crate::proxy::release(p);
        }
        // Which are in the cloud, counted before their files go (a file
        // that's gone has no version to compare).
        let was_in_cloud: Vec<PathBuf> = paths.iter().filter(|p| self.in_cloud(p)).cloned().collect();
        let mut library = self.clips.clone();
        let (mut moved, mut busy) = (Vec::new(), 0);
        let mut error = None;
        // What's needed to put them back: what went to the Bin, and the
        // collections and moments they were in.
        let mut binned = Binned::default();
        let mut freed = 0;
        for path in paths {
            let Some(i) = library.iter().position(|c| &c.path == path) else { continue };
            // Only in the cloud: no file here. Deleted, its cloud copy goes to
            // Recently deleted at once (Undo restores it).
            if let Some(id) = library[i].cloud.clone() {
                if how == Deleting::Everywhere {
                    let clip = library.remove(i);
                    let kept = (crate::moments::of(&clip.path), self.collections.list().iter().filter(|c| self.collections.contains(&c.id, &clip.path)).map(|c| c.id.clone()).collect::<Vec<_>>());
                    binned.entries.push((clip.path.clone(), crate::cloud::Entry::new(id.clone(), None), false));
                    self.cloud.index.deleted_cloud_only(&clip.path, &id);
                    binned.clips.push((clip.path.clone(), kept.0, kept.1));
                    binned.cloud.push(clip.path.clone());
                    moved.push(clip.path);
                }
                continue;
            }
            if self.renders.iter().any(|j| &j.source == path) {
                busy += 1;
                continue;
            }
            // Trash against what's left, so duplicates sharing assets let go of them
            // with the last copy.
            let clip = library.remove(i);
            let kept = (crate::moments::of(&clip.path), self.collections.list().iter().filter(|c| self.collections.contains(&c.id, &clip.path)).map(|c| c.id.clone()).collect::<Vec<_>>());
            let bytes = clip.size_bytes + clip.kept_bytes;
            match delete_when_free(&clip, &library, permanently) {
                Ok(trashed) => {
                    binned.items.extend(trashed);
                    binned.clips.push((clip.path.clone(), kept.0, kept.1));
                    moved.push(clip.path);
                    freed += bytes;
                }
                Err(e) => {
                    library.insert(i, clip);
                    error = Some(e);
                }
            }
        }
        let what = match moved.as_slice() {
            [one] => crate::clips::title_for_stem(&one.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
            _ => format!("{} clips", moved.len()),
        };
        // Only the files here: the clips stay where they are in the library,
        // in their collections, with their markers and links, playing from
        // the cloud.
        if how == Deleting::Download {
            for p in &moved {
                let place = crate::cloud_ui::place_in_library(&self.settings.output_dir, p);
                self.cloud.index.moved_to_cloud(p, place);
            }
            self.selection.clear();
            self.refresh_clips();
            if let Some(e) = error {
                self.toast_error(format!("Couldn't remove it from this computer: {e}"));
            } else if busy > 0 {
                self.toast_error("Clips that are still saving an edit were kept.");
            } else if !moved.is_empty() {
                let is = if moved.len() == 1 { "is" } else { "are" };
                self.toast_icon(crate::theme::icon::CLOUD_CHECK, format!("Freed {} on this computer. {what} {is} still in your library, from the cloud", crate::clips::human_bytes(freed)));
            }
            return;
        }
        self.collections.forget(&moved);
        crate::moments::forget(&moved);
        // Their links stop once Undo has had its moment. A cloud clip's link
        // is its cloud copy's: it pauses with it in Recently deleted, and
        // comes back if it's restored.
        let shared = moved.iter().filter(|p| self.links.get(p).is_some()).count();
        let in_cloud = moved.iter().filter(|p| was_in_cloud.contains(p) || binned.cloud.contains(p)).count();
        for p in &moved {
            match self.links.get(p).cloned() {
                Some(l) if l.cloud.is_some() => {
                    binned.links.push((p.clone(), l));
                    self.links.remove(p);
                }
                _ => self.links.deleted(p),
            }
            // Its cloud copy too (it's the same clip): to Recently deleted.
            if let Some(e) = self.cloud.index.get(p) {
                binned.entries.push((p.clone(), e.clone(), true));
            }
            self.cloud.index.deleted(p);
        }
        let bin = store::bin_name();
        let links = match (shared, moved.len()) {
            (0, _) => "",
            (_, 1) => ". Its link stops working",
            _ => ". Their links stop working",
        };
        let here_too = binned.cloud.len() < moved.len();
        if let Some(e) = error {
            self.toast_error(format!("Couldn't delete: {e}"));
        } else if busy > 0 {
            self.toast_error("Clips that are still saving an edit were kept.");
        } else if !moved.is_empty() && in_cloud > 0 {
            let here = match (here_too, permanently) {
                (false, _) => String::new(),
                (true, true) => " from this computer".to_owned(),
                (true, false) => format!(" to the {bin}"),
            };
            let also = if here_too { ", and to Recently deleted in the cloud" } else { " to Recently deleted in the cloud" };
            self.toast_action(egui_phosphor::regular::TRASH, format!("Moved {what}{here}{also}{links}"), "Undo", crate::shell::ToastAction::Undelete(binned));
        } else if !moved.is_empty() && permanently {
            self.toast_icon(egui_phosphor::regular::TRASH, format!("Deleted {what}{links}"));
        } else if !moved.is_empty() {
            self.toast_action(egui_phosphor::regular::TRASH, format!("Moved {what} to the {bin}{links}"), "Undo", crate::shell::ToastAction::Undelete(binned));
        }
        self.selection.clear();
        self.refresh_clips();
        if let Some(next) = after {
            match next {
                Some(clip) => self.open_viewer(clip),
                None => {
                    self.viewer = None;
                    self.page = crate::Page::Clips;
                }
            }
        }
    }

    /// Undo: put clips just moved to the Bin back, in their collections, with
    /// their moments.
    pub(crate) fn undelete(&mut self, binned: Binned) {
        match store::restore(&binned.items) {
            Ok(()) => {
                for (path, moments, collections) in binned.clips {
                    crate::moments::put(&path, moments);
                    for id in collections {
                        self.collections.add(&id, std::slice::from_ref(&path));
                    }
                    // Its link too, if it hasn't stopped yet, and its place
                    // in the cloud (and its cloud copy back out of Recently
                    // deleted, however long ago that went).
                    self.links.undeleted(&path);
                    let entry = binned.entries.iter().find(|(p, ..)| *p == path).map(|(_, e, file)| (e.clone(), *file));
                    self.cloud_undeleted(&path, entry);
                }
                for (path, link) in binned.links {
                    self.links.set(&path, link);
                }
                self.refresh_clips();
            }
            Err(e) => self.toast_error(format!("Couldn't put it back: {e}")),
        }
    }

    /// Whether a clip is in more than one place: here and in the cloud, or
    /// only in the cloud and on another of the account's computers too.
    /// Deleting it deletes it everywhere.
    pub(crate) fn in_places(&self, path: &Path) -> bool {
        match self.clips.iter().find(|c| c.path == path).and_then(|c| c.cloud.clone()) {
            Some(id) => self.cloud.remote_of(&id).is_some_and(|r| r.live() && !r.held_on.is_empty()),
            None => self.in_cloud(path),
        }
    }

    /// What deleting these clips says: "Delete" for clips in the cloud (from
    /// the library everywhere: [`Self::delete_tip`] says so), else "Move to
    /// Recycle Bin"; "…" where it asks first (deleting for good).
    pub(crate) fn delete_word(&self, paths: &[PathBuf]) -> String {
        let n = paths.len();
        let asks = if self.settings.delete_permanently { "…" } else { "" };
        let cloud_only = paths.iter().all(|p| self.clips.iter().any(|c| c.path == *p && c.cloud_only()));
        if paths.iter().any(|p| self.in_places(p)) {
            return if n == 1 { format!("Delete{asks}") } else { format!("Delete {n} clips{asks}") };
        }
        match (self.settings.delete_permanently || cloud_only, n) {
            (true, 1) => format!("Delete{asks}"),
            (true, n) => format!("Delete {n} clips{asks}"),
            (false, 1) => format!("Move to {}", store::bin_name()),
            (false, n) => format!("Move {n} clips to {}", store::bin_name()),
        }
    }

    /// What deleting clips in the cloud does, said on hover: gone from the
    /// library everywhere, kept 30 days in Recently deleted. (A clip only
    /// here says "Move to Recycle Bin", which needs no more.)
    pub(crate) fn delete_tip(&self, paths: &[PathBuf]) -> Option<String> {
        let cloud_only = paths.iter().all(|p| self.clips.iter().any(|c| c.path == *p && c.cloud_only()));
        let (it, they) = if paths.len() == 1 { ("it", "It's") } else { ("them", "They're") };
        if paths.iter().any(|p| self.in_places(p)) {
            Some(format!("From your library on every computer, and the cloud. Recently deleted keeps {it} 30 days"))
        } else if cloud_only {
            Some(format!("{they} in Recently deleted for 30 days, then gone for good"))
        } else {
            None
        }
    }

    /// Clips deleted everywhere elsewhere (on another computer, or on the
    /// web): their copies here to the Bin (always: they're in Recently
    /// deleted in the cloud), leaving the library, their collections and
    /// markers, as a delete here does. Nothing goes to the cloud (it has
    /// it), and Undo brings back the files and their cloud copies.
    pub(crate) fn bin_deleted_elsewhere(&mut self, paths: &[PathBuf]) {
        let library = self.clips.clone();
        let mut binned = Binned::default();
        let mut moved = Vec::new();
        for path in paths {
            let Some(clip) = library.iter().find(|c| &c.path == path) else { continue };
            media::pcm::release(path);
            crate::proxy::release(path);
            let rest: Vec<clips::Clip> = library.iter().filter(|c| &c.path != path).cloned().collect();
            let kept = (crate::moments::of(&clip.path), self.collections.list().iter().filter(|c| self.collections.contains(&c.id, &clip.path)).map(|c| c.id.clone()).collect::<Vec<_>>());
            match delete_when_free(clip, &rest, false) {
                Ok(trashed) => {
                    binned.items.extend(trashed);
                    binned.clips.push((clip.path.clone(), kept.0, kept.1));
                    if let Some(e) = self.cloud.index.forget(path) {
                        binned.entries.push((path.clone(), e, true));
                    }
                    moved.push(path.clone());
                }
                // Not now (in use): looked at again in a moment.
                Err(e) => eprintln!("couldn't put {} in the Bin as it was deleted everywhere: {e}", path.display()),
            }
        }
        if moved.is_empty() {
            return;
        }
        self.collections.forget(&moved);
        crate::moments::forget(&moved);
        for p in &moved {
            match self.links.get(p).cloned() {
                Some(l) if l.cloud.is_some() => {
                    binned.links.push((p.clone(), l));
                    self.links.remove(p);
                }
                _ => self.links.deleted(p),
            }
        }
        self.selection.paths.retain(|p| !moved.contains(p));
        self.refresh_clips();
        let bin = store::bin_name();
        let words = match moved.as_slice() {
            [one] => {
                let title = crate::clips::title_for_stem(&one.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                format!("{title} was deleted elsewhere, so it's in the {bin} here too")
            }
            _ => format!("{} clips were deleted elsewhere, so they're in the {bin} here too", moved.len()),
        };
        self.toast_action(egui_phosphor::regular::TRASH, words, "Undo", crate::shell::ToastAction::Undelete(binned));
    }

    /// "Delete from the cloud?", while clips wait for it: where they stay,
    /// the room it frees, and a link that stops. Enter confirms.
    pub(crate) fn delete_from_cloud_dialog(&mut self, ctx: &egui::Context) {
        let Some(paths) = self.confirm_from_cloud.clone() else { return };
        let picked: Vec<clips::Clip> = paths.iter().filter_map(|p| self.clips.iter().find(|c| &c.path == p).cloned()).collect();
        let one = match picked.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        let mut on: Vec<String> = picked.iter().map(|c| self.kept_on(c)).collect();
        on.sort();
        on.dedup();
        let room: i64 = picked.iter().filter_map(|c| c.cloud.clone().or_else(|| self.cloud.index.get(&c.path).map(|e| e.id.clone()))).filter_map(|id| self.cloud.remote_of(&id).map(|r| r.size)).sum();
        let shared = picked.iter().filter(|c| self.links.get(&c.path).is_some_and(|l| l.cloud.is_some()) || c.cloud.as_ref().is_some_and(|id| self.cloud.remote_of(id).is_some_and(|r| r.link.is_some()))).count();
        let title = if picked.len() == 1 { "Remove from the cloud?".to_owned() } else { format!("Remove {} clips from the cloud?", picked.len()) };
        let tex = one.as_ref().and_then(|c| self.thumbs.get(ctx, c).and_then(|t| t.texture.clone()));
        let (mut yes, mut no) = (false, false);
        let modal = ui_kit::dialog(ctx, "confirm_from_cloud", 380.0, |ui| {
            ui_kit::dialog_title(ui, &title);
            if let Some(c) = &one {
                clip_row(ui, c, tex.as_ref(), None);
                ui.add_space(8.0);
            }
            let (it, stays) = if picked.len() == 1 { ("It", "stays") } else { ("They", "stay") };
            let where_ = match on.as_slice() {
                [only] => format!("{it} {stays} on {only}"),
                _ => format!("{it} {stays} on the computers that have them"),
            };
            let here = picked.iter().any(|c| c.cloud.is_none());
            let again = if here { ", and isn't backed up again unless you choose Back up" } else { "" };
            ui_kit::dialog_text(ui, &format!("{where_}{again}. Its {} of cloud storage is free now, and Recently deleted keeps the cloud copy for 30 days.", crate::cloud_ui::size_words(room)));
            match shared {
                0 => {}
                1 if picked.len() == 1 => ui_kit::dialog_text(ui, "It's shared with a link: the link stops working too."),
                1 => ui_kit::dialog_text(ui, "One of them is shared with a link: that link stops working too."),
                n => ui_kit::dialog_text(ui, &format!("{n} of them are shared with a link: those links stop working too.")),
            }
            ui_kit::dialog_buttons(ui, |ui| {
                yes = ui.add(ui_kit::button("Remove from cloud", true)).clicked();
                no = ui.add(ui_kit::button("Cancel", false).ghost()).clicked();
            });
            yes |= ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        if yes {
            self.confirm_from_cloud = None;
            self.delete_from_cloud(&paths);
        } else if no || modal.dismissed() {
            self.confirm_from_cloud = None;
        }
    }


    /// Ask for a name for a new collection with these clips in it.
    pub(crate) fn new_collection_with(&mut self, paths: Vec<PathBuf>) {
        self.collection_dialog = Some(CollectionDialog { kind: CollectionDialogKind::New(paths), name: String::new(), error: None, focused: false });
    }

    /// Put clips in a collection, or take them out.
    pub(crate) fn put_in_collection(&mut self, paths: &[PathBuf], id: &str, add: bool) {
        let Some(name) = self.collections.get(id).map(|c| c.name.clone()) else { return };
        if add {
            let n = self.collections.add(id, paths);
            match (paths.len(), n) {
                (_, 0) => self.toast_icon(egui_phosphor::regular::FOLDER_PLUS, format!("Already in {name}")),
                (1, _) => self.toast_icon(egui_phosphor::regular::FOLDER_PLUS, format!("Added to {name}")),
                _ => self.toast_icon(egui_phosphor::regular::FOLDER_PLUS, format!("Added {n} clips to {name}")),
            }
        } else {
            self.collections.remove(id, paths);
            self.toast_icon(egui_phosphor::regular::MINUS_CIRCLE, if paths.len() == 1 { format!("Removed from {name}") } else { format!("Removed {} clips from {name}", paths.len()) });
        }
        // Their copies in the cloud are in it (or out of it) too.
        for path in paths {
            self.push_details(path);
        }
        self.selection.clear();
    }

    /// The clips in collection `id`, where they are.
    fn collection_clips(&self, id: &str) -> Vec<PathBuf> {
        let lib = self.collections.library();
        self.collections.get(id).map(|c| c.clips.iter().map(|k| lib.join(k)).collect()).unwrap_or_default()
    }

    /// Delete collection `id`. Its clips stay in the library, and their
    /// copies in the cloud aren't in it anymore either.
    pub(crate) fn commit_collection_delete(&mut self, id: &str) {
        let clips = self.collection_clips(id);
        self.collections.delete(id);
        self.library_filter.retain(&self.clips, &self.collections, &self.links);
        for path in &clips {
            self.push_details(path);
        }
        // Gone from the cloud too, and so from every computer.
        self.cloud.look_soon();
    }

    /// Rename collection `id` to `name` (checked by
    /// [`crate::collections::check_name`]): renamed in the cloud too, and so
    /// on every computer (its clips say it by id: they don't change).
    pub(crate) fn commit_collection_rename(&mut self, id: &str, name: &str) {
        self.collections.rename(id, name);
        self.cloud.look_soon();
    }

    pub(crate) fn rename_collection(&mut self, id: String) {
        let name = self.collections.get(&id).map(|c| c.name.clone()).unwrap_or_default();
        self.collection_dialog = Some(CollectionDialog { kind: CollectionDialogKind::Rename(id), name, error: None, focused: false });
    }

    pub(crate) fn delete_collection(&mut self, id: String) {
        self.collection_dialog = Some(CollectionDialog { kind: CollectionDialogKind::Delete(id), name: String::new(), error: None, focused: false });
    }

    /// The "New collection", "Rename collection" and "Delete collection" dialogs.
    pub(crate) fn collection_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.collection_dialog else { return };
        let (mut close, mut submit) = (false, false);
        let modal = ui_kit::dialog(ctx, "collection_dialog", 380.0, |ui| {
            if let CollectionDialogKind::Delete(id) = &d.kind {
                let c = self.collections.get(id);
                ui_kit::dialog_title(ui, &format!("Delete “{}”?", c.map_or("", |c| c.name.as_str())));
                ui_kit::dialog_text(ui, "The collection goes away. Its clips stay in your library.");
                ui_kit::dialog_buttons(ui, |ui| {
                    submit = ui.add(ui_kit::danger_button("Delete collection")).clicked();
                    close = ui.add(ui_kit::button("Cancel", false).ghost()).clicked();
                });
                submit |= ui.input(|i| i.key_pressed(egui::Key::Enter));
                return;
            }
            let (heading, button) = match &d.kind {
                CollectionDialogKind::New(clips) if clips.len() == 1 => ("New collection".to_owned(), "Create and add the clip".to_owned()),
                CollectionDialogKind::New(clips) if !clips.is_empty() => ("New collection".to_owned(), format!("Create and add {} clips", clips.len())),
                CollectionDialogKind::New(_) => ("New collection".to_owned(), "Create".to_owned()),
                _ => ("Rename collection".to_owned(), "Rename".to_owned()),
            };
            ui_kit::dialog_title(ui, &heading);
            let out = ui_kit::text_field(ui, &mut d.name, "Like “Best of the week”");
            if !d.focused {
                out.response.request_focus();
                let mut state = out.state.clone();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(d.name.chars().count()))));
                state.store(ui.ctx(), out.response.id);
                d.focused = true;
            }
            submit = out.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if let Some(e) = &d.error {
                ui.add_space(4.0);
                ui.label(theme::text(e, 12.5, theme::W::Regular).color(theme::pal(ui).danger));
            }
            ui_kit::dialog_buttons(ui, |ui| {
                if ui.add(ui_kit::button(button, true)).clicked() {
                    submit = true;
                }
                if ui.add(ui_kit::button("Cancel", false).ghost()).clicked() {
                    close = true;
                }
            });
        });
        if submit {
            let d = self.collection_dialog.as_mut().unwrap();
            match &d.kind {
                CollectionDialogKind::Delete(id) => {
                    let id = id.clone();
                    self.commit_collection_delete(&id);
                    close = true;
                }
                CollectionDialogKind::Rename(id) => match crate::collections::check_name(&self.collections, &d.name, Some(id)) {
                    Ok(name) => {
                        let id = id.clone();
                        self.commit_collection_rename(&id, &name);
                        close = true;
                    }
                    Err(e) => d.error = Some(e),
                },
                CollectionDialogKind::New(paths) => match crate::collections::check_name(&self.collections, &d.name, None) {
                    Ok(name) => {
                        let paths = paths.clone();
                        let id = self.collections.create(&name);
                        // In the cloud too, empty or not.
                        self.cloud.look_soon();
                        if paths.is_empty() {
                            // Made to fill: show it, with how to.
                            self.library_filter = Filter::Collection(id);
                            self.selection.clear();
                        } else {
                            self.put_in_collection(&paths, &id, true);
                        }
                        close = true;
                    }
                    Err(e) => d.error = Some(e),
                },
            }
        }
        if close || (!submit && modal.dismissed()) {
            self.collection_dialog = None;
        }
    }

    /// The game's picture for one of the library's folders, when Discord knows
    /// the game (also after the folder's been renamed).
    pub(crate) fn folder_icon(&mut self, ctx: &egui::Context, folder: &str) -> Option<egui::TextureHandle> {
        let game = self.settings.game_folders.iter().find(|(_, f)| *f == folder).map_or(folder, |(game, _)| game.as_str());
        let url = crate::discord::game_for_folder(game)?.icon?;
        self.web_images.icon(ctx, &url)
    }

    /// Move clips to another folder of the library (`None`: the library
    /// itself). Their edits follow by id. Clips busy saving an edit or
    /// uploading stay where they are.
    pub(crate) fn move_clips(&mut self, ctx: &egui::Context, paths: &[PathBuf], folder: Option<String>) {
        let lib = self.settings.output_dir.clone();
        let dir = folder.as_ref().map_or(lib.clone(), |f| lib.join(f));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.toast_error(format!("Couldn't move: {e}"));
            return;
        }
        let (mut moved, mut busy, mut error) = (0, 0, None);
        for path in paths {
            if path.parent() == Some(dir.as_path()) {
                continue;
            }
            if self.renders.iter().any(|j| &j.source == path) {
                busy += 1;
                continue;
            }
            let Some(name) = path.file_name() else { continue };
            let to = clips::free_path(&dir, &name.to_string_lossy());
            match self.place_clip(ctx, path, &to) {
                Ok(()) => moved += 1,
                Err(e) => error = Some(e.to_string()),
            }
        }
        let place = folder.as_deref().unwrap_or("Other");
        if let Some(e) = error {
            self.toast_error(format!("Couldn't move: {e}"));
        } else if busy > 0 {
            self.toast_error("Clips that are still saving an edit or uploading were kept where they are.");
        } else if moved == 1 {
            self.toast_icon(egui_phosphor::regular::FOLDERS, format!("Moved to {place}"));
        } else if moved > 1 {
            self.toast_icon(egui_phosphor::regular::FOLDERS, format!("Moved {moved} clips to {place}"));
        }
        self.selection.clear();
        self.refresh_clips();
    }

    /// A clip's file moved (renamed, or to another folder): the player, the
    /// editor and the "new" highlight follow it.
    /// Move or rename a clip: its file, or (one only in the cloud) its place
    /// in the library. Everything that goes by its place follows it, and the
    /// cloud's copy has its new name and folder.
    pub(crate) fn place_clip(&mut self, ctx: &egui::Context, from: &Path, to: &Path) -> std::io::Result<()> {
        self.place_clip_as(ctx, from, to, true)
    }

    /// [`App::place_clip`]; `tell`: the cloud's copy is told (not when the
    /// change came from the cloud).
    pub(crate) fn place_clip_as(&mut self, ctx: &egui::Context, from: &Path, to: &Path, tell: bool) -> std::io::Result<()> {
        if !self.clips.iter().any(|c| c.path == from && c.cloud_only()) {
            clips::rename(from, to)?;
        }
        self.follow_rename(ctx, from, to);
        self.refresh_clips();
        if tell {
            self.push_details(to);
        }
        Ok(())
    }

    pub(crate) fn follow_rename(&mut self, ctx: &egui::Context, from: &Path, to: &Path) {
        self.collections.follow(from, to);
        crate::moments::follow(from, to);
        self.follow_links(from, to);
        self.follow_cloud(from, to);
        if let Some((p, _)) = &mut self.last_saved
            && p == from
        {
            *p = to.to_path_buf();
        }
        if let Some(v) = &mut self.viewer {
            v.renamed(ctx, from, to);
        }
        if let Some(e) = &mut self.editor {
            e.renamed(ctx, from, to);
        }
    }
}

impl App {
    pub(crate) fn rename_clip(&mut self, path: PathBuf) {
        let name = self.clips.iter().find(|c| c.path == path).map(|c| c.editable_name()).unwrap_or_default();
        self.rename = Some(Rename { path, name, error: None, focused: false, folder: false });
    }

    pub(crate) fn rename_folder(&mut self, name: &str) {
        let path = self.settings.output_dir.join(name);
        self.rename = Some(Rename { path, name: name.to_owned(), error: None, focused: false, folder: true });
    }

    /// Rename one of the library's folders. Its game's clips keep going in it.
    fn commit_folder_rename(&mut self, ctx: &egui::Context, from: &Path, name: &str) -> Result<(), String> {
        let to = clips::path_for_folder(&self.settings.output_dir, name, from)?;
        if to == from {
            return Ok(());
        }
        if self.renders.iter().any(|j| j.source.starts_with(from)) {
            return Err("Wait for the edits being saved in it to finish.".into());
        }
        std::fs::rename(from, &to).map_err(|e| format!("Couldn't rename: {e}"))?;
        let inside: Vec<PathBuf> = self.clips.iter().filter(|c| c.path.parent() == Some(from)).map(|c| c.path.clone()).collect();
        let mut moved = Vec::new();
        for path in inside {
            if let Some(file) = path.file_name() {
                let new = to.join(file);
                self.follow_rename(ctx, &path, &new);
                moved.push(new);
            }
        }
        let (old, new) = (file_name_of(from), file_name_of(&to));
        // New clips of its game go in it from now on.
        let folders = &mut self.settings.game_folders;
        let mut followed = false;
        for f in folders.values_mut().filter(|f| **f == old) {
            *f = new.clone();
            followed = true;
        }
        if !followed {
            folders.insert(old.clone(), new.clone());
        }
        folders.retain(|game, f| game != f);
        if self.library_filter == Filter::Folder(old) {
            self.library_filter = Filter::Folder(new);
        }
        self.refresh_clips();
        // Their copies in the cloud are in the renamed folder too.
        for path in moved {
            self.push_details(&path);
        }
        Ok(())
    }

    /// The "Rename clip" dialog, if open.
    pub(crate) fn rename_dialog(&mut self, ctx: &egui::Context) {
        let Some(r) = &mut self.rename else { return };
        let mut close = false;
        let mut submit = false;
        let modal = ui_kit::dialog(ctx, "rename_clip", 380.0, |ui| {
            ui_kit::dialog_title(ui, if r.folder { "Rename folder" } else { "Rename clip" });
            let out = ui_kit::text_field(ui, &mut r.name, "");
            if !r.focused {
                // Open with the whole name selected, ready to type over.
                out.response.request_focus();
                let mut state = out.state.clone();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(r.name.chars().count()))));
                state.store(ui.ctx(), out.response.id);
                r.focused = true;
            }
            submit = out.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if let Some(e) = &r.error {
                ui.add_space(4.0);
                ui.label(theme::text(e, 12.5, theme::W::Regular).color(theme::pal(ui).danger));
            }
            ui_kit::dialog_buttons(ui, |ui| {
                if ui.add(ui_kit::button("Rename", true)).clicked() {
                    submit = true;
                }
                if ui.add(ui_kit::button("Cancel", false).ghost()).clicked() {
                    close = true;
                }
            });
        });
        if submit && r.folder {
            let (from, name) = (r.path.clone(), r.name.clone());
            match self.commit_folder_rename(ctx, &from, &name) {
                Ok(()) => close = true,
                Err(e) => {
                    if let Some(r) = &mut self.rename {
                        r.error = Some(e);
                    }
                }
            }
        } else if submit {
            let ext = r.path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or("mp4".into());
            let dir = r.path.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
            match clips::path_for_name(&dir, &r.name, &ext, Some(&r.path)) {
                Ok(to) if to == r.path => close = true,
                Ok(to) => {
                    // Open in the player or editor: it follows the file.
                    let from = r.path.clone();
                    match self.place_clip(ctx, &from, &to) {
                        Ok(()) => close = true,
                        Err(e) => {
                            if let Some(r) = &mut self.rename {
                                r.error = Some(format!("Couldn't rename: {e}"));
                            }
                        }
                    }
                }
                Err(e) => r.error = Some(e),
            }
        }
        if close || (!submit && modal.dismissed()) {
            self.rename = None;
        }
    }
}

/// A clip in a dialog: its picture and name, and `under` the name when given.
pub(crate) fn clip_row(ui: &mut egui::Ui, clip: &clips::Clip, tex: Option<&egui::TextureHandle>, under: Option<&str>) {
    let p = theme::pal(ui);
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(80.0, 45.0), Sense::hover());
        match tex {
            Some(t) => {
                let uv = crate::filmstrip::crop_uv(t.size_vec2(), r.size());
                egui::Image::from_texture((t.id(), r.size())).uv(uv).corner_radius(4).paint_at(ui, r);
            }
            None => {
                ui.painter().rect_filled(r, 4, p.raise2);
            }
        }
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(egui::Label::new(theme::text(clip.title(), 13.5, theme::W::Medium).color(p.text)).truncate());
            if let Some(under) = under {
                ui.add(egui::Label::new(theme::text(under, 12.5, theme::W::Regular).color(p.text3)).truncate());
            }
        });
    });
}

/// A way to get a clip out, picked from [`share_menu`].
pub(crate) enum ShareChoice {
    /// The Share with a link dialog: upload it for a link, or its link.
    Link,
    /// Copy its link (it's shared already).
    CopyLink,
    Copy,
    /// A screenshot's picture on the clipboard (not its file).
    CopyImage,
    /// The system share sheet, at this window position.
    Sheet(Pos2),
    Reveal,
    Mp3,
    /// To a `.hasteclip` file, with its edit, markers and collections.
    Export,
}

/// The ways to get a clip out, shared by the library's Share button and
/// right-click menu and the player's Share button. `linked`: the clip has a
/// share link. `image`: it's a screenshot.
pub(crate) fn share_menu(ui: &mut egui::Ui, anchor: Pos2, linked: bool, image: bool, cloud_only: bool) -> Option<ShareChoice> {
    crate::library_view::share_items(ui, anchor, linked, image, cloud_only)
}

impl App {
    /// Do what was picked in [`share_menu`] for `file`.
    pub(crate) fn share(&mut self, frame: &eframe::Frame, file: PathBuf, choice: ShareChoice) {
        match choice {
            ShareChoice::Link => self.open_link_dialog(file),
            ShareChoice::CopyLink => self.copy_link(&file),
            ShareChoice::Copy => match share::copy_file(&file) {
                Ok(()) => self.toast(format!("Copied — paste it into any app ({})", crate::hotkey_label_cmd("V"))),
                Err(e) => self.toast_error(format!("Couldn't copy the {}: {e}", if clips::is_image(&file) { "file" } else { "clip" })),
            },
            // Read and put on the clipboard in the background: a 4K PNG takes
            // a moment.
            ShareChoice::CopyImage => {
                let (tx, ctx) = (self.copy_tx.clone(), self.ctx());
                std::thread::spawn(move || {
                    let _ = tx.send(crate::screenshot::copy_file(&file));
                    ctx.request_repaint();
                });
            }
            ShareChoice::Sheet(at) => {
                if let Err(e) = share::share_sheet(frame, &file, at) {
                    self.toast_error(format!("Couldn't open sharing: {e}"));
                }
            }
            ShareChoice::Reveal => {
                if let Err(e) = clips::reveal_in_file_manager(&file) {
                    self.toast_error(format!("Couldn't show the file: {e}"));
                }
            }
            ShareChoice::Mp3 => self.save_mp3(file),
            ShareChoice::Export => self.export_clips(&[file]),
        }
    }

    /// Ask where, then save the clip's sound there as an MP3 in the background.
    fn save_mp3(&mut self, clip: PathBuf) {
        let name = clip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Clip".into());
        let picked = rfd::FileDialog::new()
            .set_title("Save audio as MP3")
            .set_file_name(format!("{name}.mp3"))
            .add_filter("MP3 audio", &["mp3"])
            .save_file();
        let Some(mut out) = picked else { return };
        if !out.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3")) {
            let mut s = out.into_os_string();
            s.push(".mp3");
            out = s.into();
        }
        let (tx, ctx) = (self.mp3_tx.clone(), self.ctx());
        std::thread::spawn(move || {
            let result = share::save_mp3(&clip, &out).map(|()| out);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    /// Finished MP3s and pictures copied: say so.
    pub(crate) fn pump_mp3s(&mut self) {
        while let Ok(result) = self.mp3_rx.try_recv() {
            match result {
                Ok(out) => self.toast(format!("Saved “{}”", out.file_name().unwrap_or_default().to_string_lossy())),
                Err(e) => self.toast_error(format!("Couldn't save the MP3: {e}")),
            }
        }
        while let Ok(result) = self.copy_rx.try_recv() {
            match result {
                Ok(()) => self.toast(format!("Copied — paste it into any app ({})", crate::hotkey_label_cmd("V"))),
                Err(e) => self.toast_error(format!("Couldn't copy the picture: {e}")),
            }
        }
    }

    /// Hand a drag of `files` to the OS, so they can be dropped into any app.
    pub(crate) fn drag_out(&mut self, ctx: &egui::Context, frame: &eframe::Frame, files: Vec<PathBuf>, preview: Option<PathBuf>) {
        // egui must forget its own drag, or what was dragged would stay
        // "grabbed" after the drop.
        ctx.stop_dragging();
        if let Err(e) = share::start_drag(frame, files, preview) {
            self.toast_error(format!("Couldn't start the drag: {e}"));
        }
    }
}

/// Delete a clip, waiting a moment if it's still open (decoders closing
/// after being told to stop: a few ms, rarely more).
fn delete_when_free(clip: &clips::Clip, library: &[clips::Clip], permanently: bool) -> Result<Vec<store::Trashed>, String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match store::delete(clip, library, permanently) {
            // "Used by another process" (os error 32; 0x80070020 through the Recycle Bin).
            Err(e) if (e.contains("os error 32") || e.contains("used by another process") || e.contains("-2147024864")) && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

/// Clips just deleted, for Undo: what went to the Bin (the clips and their
/// edits), per clip its moments and collections, the clips that were only
/// in the cloud, and the cloud clips' links (which go with their clips).
#[derive(Clone, Default)]
pub struct Binned {
    items: Vec<store::Trashed>,
    clips: Vec<(PathBuf, crate::moments::Moments, Vec<String>)>,
    cloud: Vec<PathBuf>,
    links: Vec<(PathBuf, crate::links::Link)>,
    /// The clips' places in the cloud's index (and whether each had a file
    /// here): Undo puts them back and the cloud copies out of Recently
    /// deleted, however long after (a delete sent long ago, or one made
    /// elsewhere).
    entries: Vec<(PathBuf, crate::cloud::Entry, bool)>,
}

/// How clips are deleted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Deleting {
    /// The clip, everywhere: here (to the Bin, or for good, as Settings
    /// says), and its cloud copy to Recently deleted.
    Everywhere,
    /// Only its file here, for good: it's in the cloud, and stays in the
    /// library, playing from there.
    Download,
}

fn file_name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(name: &str) -> clips::Clip {
        clips::Clip {
            path: PathBuf::from(name),
            name: name.into(),
            modified: std::time::SystemTime::UNIX_EPOCH, created: None,
            size_bytes: 0,
            id: None,
            original: None,
            folder: None,
            kept_bytes: 0,
            cloud: None,
        }
    }

    #[test]
    fn select_toggle_range_and_prune() {
        let lib: Vec<_> = ["a", "b", "c", "d", "e"].map(clip).into();
        let p = |n: &str| PathBuf::from(n);
        let mut s = Selection::default();
        s.toggle(&p("b"));
        s.extend_to(&p("d"), &lib);
        assert_eq!(s.paths, ["b", "c", "d"].map(p).into());
        // Ranges work backwards too, and keep what's already selected.
        s.toggle(&p("e"));
        s.extend_to(&p("a"), &lib);
        assert_eq!(s.paths.len(), 5);
        s.toggle(&p("c"));
        assert!(!s.paths.contains(&p("c")));
        // Clips that vanish drop out of the selection.
        s.retain(&lib[..2]);
        assert_eq!(s.paths, ["a", "b"].map(p).into());
        s.clear();
        assert!(s.is_empty());
    }
}

/// The days folded away in the library, kept in its `.hasteclip` folder so
/// they stay folded next time. A new day starts open.
pub(crate) struct FoldedDays {
    lib: PathBuf,
    days: HashSet<chrono::NaiveDate>,
}

impl FoldedDays {
    pub(crate) fn load(lib: &Path) -> Self {
        let days = std::fs::read(Self::file(lib))
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .collect();
        Self { lib: lib.to_path_buf(), days }
    }

    fn file(lib: &Path) -> PathBuf {
        lib.join(store::DIR).join("folded-days.json")
    }

    pub(crate) fn library(&self) -> &Path {
        &self.lib
    }

    pub(crate) fn contains(&self, day: &chrono::NaiveDate) -> bool {
        self.days.contains(day)
    }

    /// Fold a day away (`true`) or open it.
    pub(crate) fn set(&mut self, day: chrono::NaiveDate, folded: bool) {
        self.set_all(&[day], folded);
    }

    pub(crate) fn set_all(&mut self, days: &[chrono::NaiveDate], folded: bool) {
        let before = self.days.len();
        for d in days {
            if folded {
                self.days.insert(*d);
            } else {
                self.days.remove(d);
            }
        }
        if self.days.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        let path = Self::file(&self.lib);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut days: Vec<String> = self.days.iter().map(|d| d.format("%Y-%m-%d").to_string()).collect();
        days.sort();
        if let Ok(json) = serde_json::to_vec_pretty(&days) {
            // Written aside, then swapped in: never half a file.
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

#[cfg(test)]
mod folded_tests {
    use super::*;

    #[test]
    fn folded_days_stay_folded() {
        let lib = std::env::temp_dir().join(format!("hc-folded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        let (a, b) = (chrono::NaiveDate::from_ymd_opt(2026, 10, 5).unwrap(), chrono::NaiveDate::from_ymd_opt(2026, 10, 6).unwrap());
        let mut f = FoldedDays::load(&lib);
        f.set_all(&[a, b], true);
        f.set(b, false);
        let again = FoldedDays::load(&lib);
        assert!(again.contains(&a) && !again.contains(&b));
        std::fs::remove_dir_all(&lib).unwrap();
    }
}

#[cfg(test)]
mod scale_tests {
    use super::*;
    use std::time::{Instant, SystemTime};

    /// What the library does every frame, timed on a big library:
    /// `cargo test -p hasteclip library_frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn library_frame_cost() {
        let lib = std::env::temp_dir().join("hc-scale-lib");
        let n = 5000;
        let clips: Vec<clips::Clip> = (0..n)
            .map(|i| {
                let day = 1 + (i / 40) % 28;
                let folder = ["Counter-Strike 2", "osu!", "Desktop", "Dota 2"][i % 4].to_owned();
                clips::Clip {
                    path: lib.join(&folder).join(format!("clip_2026-{:02}-{day:02}_12-{:02}-{:02}.mp4", 1 + i / 1120, (i / 60) % 60, i % 60)),
                    name: String::new(),
                    modified: SystemTime::now(),
                    created: None,
                    size_bytes: 1000 + i as u64,
                    id: None,
                    original: None,
                    folder: Some(folder),
                    kept_bytes: 0,
                    cloud: None,
                }
            })
            .collect();
        let _ = std::fs::create_dir_all(&lib);
        let mut cols = Collections::load(&lib);
        let id = cols.create("Best");
        let some: Vec<PathBuf> = clips.iter().step_by(3).map(|c| c.path.clone()).collect();
        cols.add(&id, &some);
        let time = |what: &str, f: &mut dyn FnMut()| {
            let t = Instant::now();
            for _ in 0..10 {
                f();
            }
            println!("{what}: {:.2} ms", t.elapsed().as_secs_f64() * 100.0);
        };
        let mut shown = crate::library_grid::Shown::default();
        let mut version = 0;
        let update = |shown: &mut crate::library_grid::Shown, f: &Filter, q: &str, v: u64| {
            shown.update(
                crate::library_grid::Inputs { clips: &clips, library_version: v, collections: &cols, filter: f, kind: ShowKind::All, links: &crate::links::Links::default(), query: q, sort: crate::settings::LibrarySort::Newest, lengths_version: 0, placeholders: 0, new_renders: Vec::new(), renders: &[] },
                false,
                |_| None,
            )
        };
        update(&mut shown, &Filter::All, "", 0);
        time("a frame, nothing changed", &mut || {
            update(&mut shown, &Filter::All, "", 0);
        });
        time("another game (worked out again)", &mut || {
            version += 1;
            update(&mut shown, &Filter::Folder("osu!".into()), "", version);
        });
        time("a collection (worked out again)", &mut || {
            version += 1;
            update(&mut shown, &Filter::Collection(id.clone()), "", version);
        });
        time("a search (worked out again)", &mut || {
            version += 1;
            update(&mut shown, &Filter::All, "12-3", version);
        });
        version += 1;
        update(&mut shown, &Filter::All, "", version);
        let groups = &shown.groups;
        println!("{} groups, {} cards", groups.len(), groups.iter().map(|g| g.items.len()).sum::<usize>());
        time("the layout, made again (a change)", &mut || {
            std::hint::black_box(crate::library_grid::Layout::new(groups, crate::library_grid::Metrics::for_width(1200.0), |_| 1.0, |it| crate::library_grid::key_for(it, &clips, &[])));
        });
        let mut layout = crate::library_grid::Layout::new(groups, crate::library_grid::Metrics::for_width(1200.0), |_| 1.0, |it| crate::library_grid::key_for(it, &clips, &[]));
        time("a frame's layout (days placed)", &mut || {
            layout.place_groups(groups, |_| 1.0);
        });
        let mut w = 1200.0;
        time("a frame while resizing (another width)", &mut || {
            w += 3.0;
            layout = layout.resized(groups, crate::library_grid::Metrics::for_width(w), |_| 1.0);
        });
        time("days only", &mut || {
            std::hint::black_box(clips.iter().map(|c| c.day()).count());
        });
    }
}
