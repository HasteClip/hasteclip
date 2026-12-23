//! Keep the library under a size (Settings' "Keep the library under"):
//! past it, the oldest clips go, until it's under again. Checked now and
//! then, and as soon as the size is chosen (which asks first, saying what
//! goes, when that's any).
//!
//! - **What goes**: the oldest videos first. One backed up to the cloud
//!   only leaves this computer (it stays in the library, from the cloud);
//!   any other is deleted for good: the Recycle Bin or Trash would keep
//!   its room.
//! - **What stays, always**: clips in a collection, shared with a link, or
//!   edited (time was put into them), screenshots (they're small), the
//!   clip open in the player or the editor, and one still saving an edit.
//!   With cloud backup on, a clip waits till it's up.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::App;
use crate::clips::{Clip, human_bytes};
use crate::ui_kit::{self, Dismissed as _};

/// How often the library's size is looked at.
const EVERY: Duration = Duration::from_secs(60);

/// The sizes offered, in GB.
pub(crate) const SIZES: [u32; 5] = [50, 100, 250, 500, 1000];

/// GB as the library shows sizes ([`human_bytes`]'s).
const GB: u64 = 1 << 30;

/// What keeping the library under a size takes now.
#[derive(Default)]
pub(crate) struct Plan {
    /// The library's size here now, in bytes.
    pub size: u64,
    /// Deleted for good, oldest first.
    pub delete: Vec<PathBuf>,
    /// Kept only in the cloud.
    pub to_cloud: Vec<PathBuf>,
    /// What that frees.
    pub frees: u64,
    /// The oldest and newest of them, as the library dates them.
    pub span: Option<(chrono::NaiveDateTime, chrono::NaiveDateTime)>,
    /// Even with them gone it's over: the clips that stay come to more.
    pub short: bool,
}

impl Plan {
    pub fn count(&self) -> usize {
        self.delete.len() + self.to_cloud.len()
    }
}

/// A size in GB as it's said: "250 GB", "1 TB".
pub(crate) fn gb_words(gb: u32) -> String {
    if gb >= 1000 && gb.is_multiple_of(1000) { format!("{} TB", gb / 1000) } else { format!("{gb} GB") }
}

/// Settings' limit being chosen, waiting for a yes: it deletes clips now.
pub(crate) struct Asking {
    gb: u32,
    plan: Plan,
}

#[derive(Default)]
pub(crate) struct Limit {
    /// When the size was last looked at.
    checked: Option<Instant>,
    pub(crate) asking: Option<Asking>,
}

impl App {
    /// What keeping the library under `gb` takes now.
    pub(crate) fn limit_plan(&self, gb: u32) -> Plan {
        let limit = u64::from(gb) * GB;
        let here: Vec<&Clip> = self.clips.iter().filter(|c| !c.cloud_only()).collect();
        let size: u64 = here.iter().map(|c| c.size_bytes + c.kept_bytes).sum();
        let mut plan = Plan { size, ..Plan::default() };
        if size <= limit {
            return plan;
        }
        let open: Vec<PathBuf> = self.viewer.as_ref().map(|v| v.clip().to_path_buf()).into_iter().chain(self.editor.as_ref().map(|e| e.clip().to_path_buf())).collect();
        let waits_for_backup = self.settings.cloud_backup && self.can_back_up();
        let mut oldest: Vec<&Clip> = here
            .into_iter()
            .filter(|c| !c.is_image() && c.id.is_none() && c.original.is_none())
            .filter(|c| !self.collections.list().iter().any(|k| self.collections.contains(&k.id, &c.path)))
            .filter(|c| self.links.get(&c.path).is_none())
            .filter(|c| !open.contains(&c.path) && !self.renders.iter().any(|j| j.source == c.path))
            .collect();
        oldest.sort_by_key(|c| c.captured_at());
        let mut left = size;
        for c in oldest {
            if left <= limit {
                break;
            }
            let to_cloud = self.can_keep_only_in_cloud(c);
            // Not deleted for good while it's up, or ever was (deleting it
            // here would take its cloud copy too): only to the cloud only,
            // once the cloud's said it has it as it is.
            if !to_cloud && (waits_for_backup || self.cloud.index.get(&c.path).is_some()) {
                continue;
            }
            (if to_cloud { &mut plan.to_cloud } else { &mut plan.delete }).push(c.path.clone());
            let bytes = c.size_bytes + c.kept_bytes;
            left -= bytes.min(left);
            plan.frees += bytes;
            let at = c.captured_at();
            plan.span = Some(plan.span.map_or((at, at), |(a, b)| (a.min(at), b.max(at))));
        }
        plan.short = left > limit;
        plan
    }

    /// Now and then: past the size chosen, the oldest clips go (see the
    /// module's notes).
    pub(crate) fn keep_under_limit(&mut self) {
        let Some(gb) = self.settings.library_limit_gb else { return };
        if self.limit.checked.is_some_and(|t| t.elapsed() < EVERY) || self.limit.asking.is_some() || self.clips.is_empty() {
            return;
        }
        self.limit.checked = Some(Instant::now());
        // Some are on their way to the cloud only: once they're gone.
        if self.leaving_for_cloud() {
            return;
        }
        let plan = self.limit_plan(gb);
        if plan.count() == 0 {
            return;
        }
        log::info!(
            "library: {} is over its limit of {}: {} of the oldest clips go ({}), {} of them to the cloud only",
            human_bytes(plan.size),
            gb_words(gb),
            plan.count(),
            human_bytes(plan.frees),
            plan.to_cloud.len()
        );
        self.make_room(&plan, gb);
    }

    /// Free what `plan` says, saying so.
    fn make_room(&mut self, plan: &Plan, gb: u32) {
        if !plan.to_cloud.is_empty() {
            self.keep_only_in_cloud(&plan.to_cloud);
        }
        if !plan.delete.is_empty() {
            self.delete_as(&plan.delete, crate::library::Deleting::ForRoom);
            // Any that couldn't go: delete_as has said why.
            let left = plan.delete.iter().filter(|p| self.clips.iter().any(|c| &c.path == *p)).count();
            if left > 0 {
                log::error!("library: {left} of the {} oldest clips couldn't be deleted to keep it under {}", plan.delete.len(), gb_words(gb));
            } else {
                let what = if plan.delete.len() == 1 { "the oldest clip".to_owned() } else { format!("the {} oldest clips", plan.delete.len()) };
                self.toast_icon(egui_phosphor::regular::TRASH, format!("Deleted {what} to keep your library under {}", gb_words(gb)));
            }
        }
    }

    /// Settings' limit picked: kept at once, unless it deletes clips now,
    /// which is asked first.
    pub(crate) fn choose_limit(&mut self, gb: Option<u32>) {
        let plan = gb.map(|gb| self.limit_plan(gb)).unwrap_or_default();
        match gb {
            Some(gb) if plan.count() > 0 => self.limit.asking = Some(Asking { gb, plan }),
            _ => {
                self.settings.library_limit_gb = gb;
                self.limit.checked = None;
            }
        }
    }

    /// Asking before a limit chosen deletes clips.
    pub(crate) fn limit_dialog(&mut self, ctx: &egui::Context) {
        let Some(asking) = &self.limit.asking else { return };
        let (gb, n) = (asking.gb, asking.plan.count());
        let clips = if n == 1 { "1 clip".to_owned() } else { format!("{n} clips") };
        let when = asking.plan.span.map(|(a, b)| {
            let day = |d: chrono::NaiveDateTime| d.format("%-d %B %Y").to_string();
            if a.date() == b.date() { format!(", from {}", day(a)) } else { format!(", from {} to {}", day(a), day(b)) }
        });
        let gone = match (asking.plan.delete.len(), asking.plan.to_cloud.len()) {
            (_, 0) => format!("They're deleted for good, not moved to the {}.", crate::store::bin_name()),
            (0, _) => "They're backed up, so they stay in your library, from the cloud.".to_owned(),
            (d, c) => format!("{c} of them stay in your library, from the cloud; the other {d} are deleted for good."),
        };
        let mut yes = false;
        let mut no = false;
        let modal = ui_kit::dialog(ctx, "library_limit", 420.0, |ui| {
            ui_kit::dialog_title(ui, &format!("Delete {clips} to keep your library under {}?", gb_words(gb)));
            ui_kit::dialog_text(ui, &format!("Your library is {} now. Keeping it under {} takes the {} oldest ({}){}. {gone}", human_bytes(asking.plan.size), gb_words(gb), clips, human_bytes(asking.plan.frees), when.unwrap_or_default()));
            ui_kit::dialog_text(ui, "Clips in a collection, shared with a link, or edited are kept, and so are screenshots. From now on, the oldest go whenever the library grows past this.");
            ui_kit::dialog_buttons(ui, |ui| {
                if ui.add(ui_kit::danger_button(format!("Delete {clips}"))).clicked() {
                    yes = true;
                }
                if ui.add(ui_kit::button("Cancel", false).ghost()).clicked() {
                    no = true;
                }
            });
        });
        if yes {
            let Asking { gb, .. } = self.limit.asking.take().expect("asking");
            self.settings.library_limit_gb = Some(gb);
            // Worked out again: the library may have changed while asking.
            let plan = self.limit_plan(gb);
            log::info!("library: kept under {} from now on; {} of the oldest clips go now ({})", gb_words(gb), plan.count(), human_bytes(plan.frees));
            self.make_room(&plan, gb);
            self.limit.checked = Some(Instant::now());
        } else if no || modal.dismissed() {
            self.limit.asking = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::gb_words;

    #[test]
    fn sizes_in_words() {
        assert_eq!(gb_words(250), "250 GB");
        assert_eq!(gb_words(1000), "1 TB");
        assert_eq!(gb_words(1500), "1500 GB");
    }
}
