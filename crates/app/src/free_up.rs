//! Free up space: make clips take less room, from the library and the
//! player (a clip, or every one selected). Two ways, in one dialog:
//!
//! - **Their original recordings**: an edited clip keeps the recording it
//!   was cut from, so the edit can be changed. Keep it, trim it to what the
//!   edit uses, or delete it (see [`store::free_up`]).
//! - **Make them smaller**: encode the clips again at a lower resolution,
//!   frame rate or quality, with the video settings every export has
//!   (`video_form.rs`). An edited clip is made again from its original (the
//!   best it can look); one never edited is replaced by its smaller
//!   version.
//!
//! The dialog says what the clips take now and what they would after,
//! worked out for each clip as the choices change. The editor has the
//! originals' ways as the last step of an edit instead, under Save ▾, and
//! its own export settings for the quality.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use media::{ClipInfo, Edit};

use crate::export_ui;
use crate::store::{self, FreeUp};
use crate::theme::icon;
use crate::ui_kit::{self, Btn, FIELD_W, List, Row, Seg};
use crate::video_form::{self, Bitrates, Blending, Codecs, Of, Quality};
use crate::{App, RenderDone, RenderJob};

/// A clip re-encoded smaller has to come out at most this share of what it
/// is, else it's left as it is (encoding again for little loses quality
/// for nothing).
const WORTH: f64 = 0.85;

/// How "Make them smaller" makes them: at most this height and frame rate
/// (`None`: each clip's own), at this quality.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Smaller {
    codec: Option<media::OutputCodec>,
    height: Option<u32>,
    fps: Option<u32>,
    /// With a lower frame rate, the frames left out are blended in: from
    /// this rate at most ([`u32::MAX`]: from every frame a clip has).
    blend: Option<u32>,
    soft: bool,
    quality: Quality,
}

impl Default for Smaller {
    /// 1080p at Low: worth it for clips recorded at Settings' defaults.
    fn default() -> Self {
        Self { codec: None, height: Some(1080), fps: None, blend: None, soft: false, quality: Quality::Level(2) }
    }
}

/// What's known of a clip asked about, read in the background.
struct Item {
    target: store::EditTarget,
    /// The recording the clip is made from: its original once edited.
    info: ClipInfo,
    /// Its edit (as recorded, if it was never edited). `None`: edited, but
    /// its edit is missing, so it can't be made again.
    edit: Option<Edit>,
    edited: bool,
    clip_bytes: u64,
    /// All that's kept beside it: its original and edit.
    kept_bytes: u64,
    /// About what trimming its original frees.
    trim_bytes: u64,
}

/// What's done to one clip, and about what it frees.
#[derive(Clone)]
struct Plan {
    /// Made again with this edit (its output smaller).
    render: Option<Edit>,
    /// Then its original trimmed or deleted.
    then: Option<FreeUp>,
    frees: u64,
}

impl Item {
    /// The picture and frame rate the clip has now: the recording's, or
    /// what its edit made of them.
    fn now(&self) -> (u32, u32) {
        let o = self.edit.as_ref().map(|e| e.output).unwrap_or_default();
        (o.size(&self.info).1, o.frame_rate(&self.info).round() as u32)
    }

    /// The codec the clip's in now.
    fn codec_now(&self) -> media::VideoCodec {
        match &self.edit {
            Some(e) if self.edited => e.output.resolved_codec(&self.info),
            _ => self.info.codec,
        }
    }

    /// The clip's edit, its picture made no bigger than `s` allows (never
    /// bigger than it's set to already; a size limit gives way to the
    /// quality chosen here).
    fn capped(&self, s: &Smaller) -> Option<Edit> {
        let mut e = self.edit.clone()?;
        // The picture a size limit left it, and never bigger.
        e.output = e.output.fitted(&self.info, &e);
        let (_, fps) = self.now();
        let o = &mut e.output;
        o.max_mb = None;
        if s.codec.is_some() {
            o.codec = s.codec;
        }
        if let Some(h) = s.height {
            o.height = Some(o.height.map_or(h, |x| x.min(h)));
        }
        // Frames left out here are blended in as chosen here; else as its
        // edit has it.
        if let Some(f) = s.fps.filter(|&f| f < fps) {
            o.fps = Some(f);
            o.blend_fps = s.blend.and_then(|most| video_form::nearest_blend(&media::blend_rates(f, self.info.fps), most));
            o.blend_shape = video_form::shape(s.soft);
        }
        Some(e)
    }

    /// The clip's edit, made to come out `s`, if that's worth it: and about
    /// how big it comes out.
    fn smaller(&self, s: &Smaller) -> Option<(Edit, u64)> {
        let mut e = self.capped(s)?;
        let kbps = match s.quality {
            Quality::Original => None,
            Quality::Level(i) => Some(export_ui::levels(&self.info, &e.output)[i]),
            Quality::Kbps(k) => Some(k),
        };
        let o = &mut e.output;
        // (Never more than its edit gave it.)
        o.video_kbps = o.video_kbps.into_iter().chain(kbps).min();
        let bytes = e.output.estimate_bytes(&self.info, &e)?;
        ((bytes as f64) < self.clip_bytes as f64 * WORTH).then_some((e, bytes))
    }

    /// What this clip's quality can be, made `s`.
    fn bitrates(&self, s: &Smaller) -> Option<Bitrates> {
        let e = self.capped(s)?;
        Some(Bitrates { own: e.output.video_kbps_for(&self.info, &e), auto: false, levels: export_ui::levels(&self.info, &e.output) })
    }

    /// About how big it comes out made `s`, at `kbps` (`None`: as much as
    /// its picture has now).
    fn sized(&self, s: &Smaller, kbps: Option<u32>) -> Option<u64> {
        let mut e = self.capped(s)?;
        if kbps.is_some() {
            e.output.video_kbps = kbps;
        }
        e.output.estimate_bytes(&self.info, &e)
    }

    fn plan(&self, originals: Option<FreeUp>, smaller: Option<&Smaller>) -> Plan {
        let render = smaller.and_then(|s| self.smaller(s));
        // Never edited, made smaller: the clip as it was goes (it would be
        // kept as its original otherwise, and free nothing).
        let then = if self.edited { originals } else { render.as_ref().map(|_| FreeUp::Delete) };
        let mut frees = render.as_ref().map_or(0, |(_, b)| self.clip_bytes.saturating_sub(*b));
        if self.edited {
            frees += match then {
                Some(FreeUp::Trim) => self.trim_bytes,
                Some(FreeUp::Delete) => self.kept_bytes,
                None => 0,
            };
        }
        Plan { render: render.map(|(e, _)| e), then, frees }
    }
}

/// Clips asked about in the library or the player.
pub(crate) struct Ask {
    /// The video clips asked about, in library order.
    paths: Vec<PathBuf>,
    /// Of those asked about, how many are left out (screenshots, clips
    /// still saving an edit).
    skipped: usize,
    /// How many keep an original, and what all of them take.
    with_original: usize,
    kept: u64,
    /// What each clip is, read in the background.
    items: Arc<OnceLock<Vec<Item>>>,
    /// What's done to the originals: `None` keeps them.
    originals: Option<FreeUp>,
    /// Make them smaller, and how.
    smaller_on: bool,
    smaller: Smaller,
    /// What the choices come to, worked out when they change.
    outcome: Option<Outcome>,
}

/// What's chosen: for the originals, and how the clips are made smaller.
type Choices = (Option<FreeUp>, Option<Smaller>);

/// What `choices` come to for the clips asked about.
struct Outcome {
    choices: Choices,
    /// Each clip's, in their order.
    plans: Vec<Plan>,
    /// What they take now, originals and all, and what's freed of it.
    now: u64,
    frees: u64,
    /// How many are made smaller, would be but are about that small
    /// already, and can't be (their edit's missing).
    smaller: usize,
    small_already: usize,
    lost: usize,
    /// How many of those made smaller were never edited: replaced.
    replaced: usize,
}

impl Outcome {
    fn of(items: &[Item], choices: Choices) -> Self {
        let (originals, smaller) = choices;
        let plans: Vec<Plan> = items.iter().map(|i| i.plan(originals, smaller.as_ref())).collect();
        let count = |f: &dyn Fn(&Item, &Plan) -> bool| items.iter().zip(&plans).filter(|(i, p)| f(i, p)).count();
        Self {
            choices,
            now: items.iter().map(|i| i.clip_bytes + i.kept_bytes).sum(),
            frees: plans.iter().map(|p| p.frees).sum(),
            smaller: count(&|_, p| p.render.is_some()),
            small_already: if smaller.is_some() { count(&|i, p| p.render.is_none() && i.edit.is_some()) } else { 0 },
            lost: if smaller.is_some() { count(&|i, _| i.edit.is_none()) } else { 0 },
            replaced: count(&|i, p| !i.edited && p.render.is_some()),
            plans,
        }
    }

    /// What becomes of the clips themselves, in words. `picture`: what the
    /// only one asked about comes out as.
    fn words(&self, picture: Option<String>) -> String {
        let clips = |n: usize| if n == 1 { "1 clip".to_owned() } else { format!("{n} clips") };
        let left = self.small_already + self.lost;
        match (self.choices.1.is_some(), self.plans.len()) {
            (false, 1) => "The clip itself stays as it is".to_owned(),
            (false, _) => "The clips themselves stay as they are".to_owned(),
            (true, 1) if self.lost == 1 => "It can't be made again: its edit is missing".to_owned(),
            (true, 1) if self.smaller == 0 => "Already about this small, so it stays as it is".to_owned(),
            (true, 1) => picture.unwrap_or_default(),
            (true, _) if self.smaller == 0 => "All already about this small, so they stay as they are".to_owned(),
            (true, _) if left == 0 => format!("{} made smaller", clips(self.smaller)),
            (true, _) => format!("{} made smaller, {left} already small enough", clips(self.smaller)),
        }
    }
}

/// What was clicked in the dialog.
#[derive(Clone, Copy, PartialEq)]
enum Pressed {
    Go,
    Cancel,
}

impl Ask {
    fn many(&self) -> bool {
        self.paths.len() > 1
    }

    fn choices(&self) -> Choices {
        (self.originals.filter(|_| self.with_original > 0), self.smaller_on.then_some(self.smaller))
    }

    /// Work out what's chosen, once the clips are read and when it changes.
    fn work_out(&mut self) {
        let items = self.items.clone();
        let Some(items) = items.get() else { return };
        // Trimming that frees nothing isn't offered.
        if trim_frees(items) == 0 && self.originals == Some(FreeUp::Trim) {
            self.originals = None;
        }
        let choices = self.choices();
        if self.outcome.as_ref().is_none_or(|o| o.choices != choices) {
            self.outcome = Some(Outcome::of(items, choices));
        }
    }

    fn frees(&self) -> u64 {
        self.outcome.as_ref().map_or(0, |o| o.frees)
    }

    /// What's to be done to each clip that anything is.
    fn work(&self) -> Vec<(store::EditTarget, ClipInfo, Plan)> {
        let items = self.items.get().into_iter().flatten();
        let plans = self.outcome.iter().flat_map(|o| &o.plans);
        items.zip(plans).filter(|(_, p)| p.render.is_some() || p.then.is_some()).map(|(i, p)| (i.target.clone(), i.info.clone(), p.clone())).collect()
    }

    /// What's in the dialog: `one`, the clip when it's only one, with its
    /// picture.
    fn ui(&mut self, ui: &mut egui::Ui, one: Option<(&crate::clips::Clip, Option<&egui::TextureHandle>)>, permanently: bool) -> Option<Pressed> {
        let many = self.many();
        let items = self.items.clone();
        let items = items.get().map(Vec::as_slice);
        ui_kit::dialog_title(ui, "Free up space");
        match one {
            Some((c, tex)) => {
                let under = if c.kept_bytes > 0 { format!("{}, and {} for its original recording", c.human_size(), crate::clips::human_bytes(c.kept_bytes)) } else { c.human_size() };
                crate::library::clip_row(ui, c, tex, Some(&under));
            }
            None => {
                let left_out = match self.skipped {
                    0 => String::new(),
                    n => format!(" {n} more selected {} left out: screenshots, and clips still saving.", if n == 1 { "is" } else { "are" }),
                };
                ui_kit::dialog_text(ui, &format!("{} clips.{left_out}", self.paths.len()));
            }
        }
        ui.add_space(12.0);

        // What it comes to.
        let o = self.outcome.as_ref();
        let picture = items.filter(|i| i.len() == 1).zip(o).and_then(|(i, o)| {
            let edit = o.plans[0].render.as_ref()?;
            Some(video_form::Making { info: &i[0].info, edit, cap: None }.comes_to().1)
        });
        let words = o.map_or("Working it out…".to_owned(), |o| o.words(picture));
        let sizes = video_form::Sizes {
            names: ["Now", "After"],
            now: o.map(|o| o.now),
            after: o.map(|o| o.now.saturating_sub(o.frees)),
            // (Deleting, and leaving them as they are, is known.)
            about: o.is_some_and(|o| o.smaller > 0 || (o.frees > 0 && o.choices.0 == Some(FreeUp::Trim))),
            words: &words,
            trouble: false,
            why: None,
            pad: ui_kit::ROW_PAD,
        };
        video_form::size_card(ui, "free_up", &sizes);
        ui.add_space(10.0);

        // How.
        let costs = costs_words(self.paths.len(), o.map_or(0, |o| o.replaced), permanently);
        const SLOW: &str = "Encoding takes a while. It goes on in the background, and clips show as saving until they're done. An edited clip is made again from its original recording, the best it can look.";
        ui_kit::list(ui, "free_up", |l| {
            if self.with_original == 0 {
                // Making them smaller is all there is to do.
                let label = if many { "Make the clips smaller" } else { "Make the clip smaller" };
                l.row(Row::new(label).note(costs).tip("Making clips smaller", SLOW), |_| ());
                l.well("free_up_smaller", true, |l| smaller_rows(l, items, &mut self.smaller));
                return;
            }
            self.originals_row(l, items.map(trim_frees), permanently);
            let label = if many { "Make the clips smaller too" } else { "Make the clip smaller too" };
            l.row(Row::new(label).note(costs).tip("Making clips smaller", SLOW), |ui| ui_kit::switch(ui, &mut self.smaller_on));
            l.well("free_up_smaller", self.smaller_on, |l| smaller_rows(l, items, &mut self.smaller));
        });

        let mut pressed = None;
        ui_kit::dialog_buttons(ui, |ui| {
            let frees = Some(self.frees()).filter(|&f| f > 0);
            let label = frees.map_or("Free up space".to_owned(), |f| format!("Free up {}", export_ui::human_bytes(f)));
            let go = if self.choices().0 == Some(FreeUp::Delete) { Btn::new(ui_kit::Kind::Stop, label).with_icon(icon::TRASH) } else { Btn::primary(label) };
            if go.enabled(frees.is_some()).show(ui).clicked() {
                pressed = Some(Pressed::Go);
            }
            if ui.add(ui_kit::button("Cancel", false).ghost()).clicked() {
                pressed = Some(Pressed::Cancel);
            }
        });
        pressed
    }

    /// Their original recordings: kept, trimmed (about `trim` bytes less;
    /// `None`: not worked out yet) or deleted.
    fn originals_row(&mut self, l: &mut List, trim: Option<u64>, permanently: bool) {
        let many = self.many();
        let label = if many { "Original recordings" } else { "Original recording" };
        let about = "An edited clip keeps the recording it was cut from, so its edit can be changed later, or undone. It often takes more space than the clip itself.";
        let row = Row::new(label).note(original_words(self.originals, many, trim, permanently)).warn(self.originals == Some(FreeUp::Delete)).tip("Original recordings", about);
        l.row(row, |ui| {
            let nothing = trim == Some(0);
            let trim_tip = if nothing { "Nothing to trim: already about as short as the edit".to_owned() } else { trim.map_or("Working it out…".to_owned(), |b| format!("Frees about {}", export_ui::human_bytes(b))) };
            let delete_tip = format!("Frees {}", export_ui::human_bytes(self.kept));
            let opts = [Seg::from("Keep"), Seg { icon: None, label: "Trim", tip: Some(&trim_tip) }, Seg { icon: None, label: "Delete", tip: Some(&delete_tip) }];
            let ways = [None, Some(FreeUp::Trim), Some(FreeUp::Delete)];
            let now = ways.iter().position(|&w| w == self.originals).unwrap_or(0);
            if let Some(i) = ui_kit::segmented_each(ui, "free_up_originals", &opts, now, Some(FIELD_W), |i| i != 1 || !nothing) {
                self.originals = ways[i];
            }
        });
    }
}

/// About what trimming all the originals to their edits frees.
fn trim_frees(items: &[Item]) -> u64 {
    items.iter().filter(|i| i.edited).map(|i| i.trim_bytes).sum()
}

/// Clips being freed up together: one toast for all of them once they're done.
pub(crate) struct Batch {
    /// The render jobs (one per clip) not done yet.
    jobs: Vec<u64>,
    clips: usize,
    /// What's done: made smaller (some of them), and to the originals.
    smaller: bool,
    how: Option<FreeUp>,
    /// Something went to the Bin (its space comes back once it's emptied).
    binned: bool,
    freed: u64,
    /// Nothing freed (an original already as short as its edit).
    unchanged: usize,
    errors: Vec<String>,
}

impl App {
    /// Ask how to free up the space these clips take. Screenshots and clips
    /// still saving an edit are left out.
    pub(crate) fn ask_free_up(&mut self, paths: &[PathBuf]) {
        let busy = |p: &PathBuf| self.renders.iter().any(|j| &j.source == p);
        let with: Vec<&crate::clips::Clip> = self.clips.iter().filter(|c| paths.contains(&c.path) && !c.is_image() && !busy(&c.path)).collect();
        if with.is_empty() {
            self.toast(if paths.iter().all(|p| crate::clips::is_image(p)) { "Screenshots have no space to free up" } else { "These clips are still saving" });
            return;
        }
        let with_original = with.iter().filter(|c| c.kept_bytes > 0).count();
        let kept = with.iter().map(|c| c.kept_bytes).sum();
        let paths_with: Vec<PathBuf> = with.iter().map(|c| c.path.clone()).collect();
        let items = Arc::new(OnceLock::new());
        let (out, todo, ctx) = (items.clone(), paths_with.clone(), self.ctx());
        // Reading each clip (its recording, edit and sizes): in the
        // background, as there may be many.
        std::thread::spawn(move || {
            let _ = out.set(todo.iter().filter_map(|p| read_item(p)).collect());
            ctx.request_repaint();
        });
        // Their originals are the space freed without losing anything, so
        // trimming them is offered first; clips with none can only be made
        // smaller.
        let (originals, smaller_on) = if with_original > 0 { (Some(FreeUp::Trim), false) } else { (None, true) };
        let smaller = ctx_smaller(&self.ctx());
        self.free_up = Some(Ask { skipped: paths.len() - paths_with.len(), paths: paths_with, with_original, kept, items, originals, smaller_on, smaller, outcome: None });
    }

    /// The Free up space dialog, while it's asked.
    pub(crate) fn free_up_dialog(&mut self, ctx: &egui::Context) {
        let Some(ask) = &mut self.free_up else { return };
        let permanently = self.settings.delete_permanently;
        let one = match ask.paths.as_slice() {
            [one] => self.clips.iter().find(|c| &c.path == one).cloned(),
            _ => None,
        };
        let tex = one.as_ref().and_then(|c| self.thumbs.get(ctx, c).and_then(|t| t.texture.clone()));
        ask.work_out();
        let choices = ask.choices();
        // A value being typed when the frame began: Enter and Esc are its
        // (applying or putting it back), not the dialog's.
        let typing = ctx.memory(|m| m.focused().is_some());
        let modal = ui_kit::dialog(ctx, "free_up_clips", 480.0, |ui| {
            let pressed = ask.ui(ui, one.as_ref().map(|c| (c, tex.as_ref())), permanently);
            // Enter goes, when nothing's being typed.
            let enter = ask.frees() > 0 && !typing && ui.input(|i| i.key_pressed(egui::Key::Enter));
            pressed.or(enter.then_some(Pressed::Go))
        });
        // Changed this frame: it hasn't said yet what that comes to.
        let settled = ask.choices() == choices;
        if !settled {
            ctx.request_repaint();
        }
        let dismissed = ui_kit::Dismissed::dismissed(&modal) && !typing;
        match modal.inner {
            Some(Pressed::Go) if settled => {
                ctx_keep_smaller(ctx, ask.smaller);
                let work = ask.work();
                self.free_up = None;
                self.selection.clear();
                self.start_free_up(work, choices.0);
            }
            Some(Pressed::Cancel) => self.free_up = None,
            _ if dismissed => self.free_up = None,
            _ => {}
        }
    }

    /// Trim or delete an edited clip's original, in the background, as
    /// the editor's Save ▾ does when the edit's already saved.
    pub(crate) fn free_up_original(&mut self, target: store::EditTarget, how: FreeUp) {
        let info = media::probe(&target.source).ok();
        let Some(info) = info else {
            self.toast_error("Couldn't free up the space: the original can't be read");
            return;
        };
        self.start_free_up(vec![(target, info, Plan { render: None, then: Some(how), frees: 0 })], Some(how));
    }

    /// Free up clips' space as planned, one after another in the
    /// background (encoding several at once would only slow each down).
    /// Each clip shows as saving meanwhile; one toast says how it went.
    fn start_free_up(&mut self, work: Vec<(store::EditTarget, ClipInfo, Plan)>, how: Option<FreeUp>) {
        if work.is_empty() {
            return;
        }
        // Made smaller here: the cloud keeps the better copy it has.
        self.keep_cloud_copies(work.iter().filter(|(_, _, p)| p.render.is_some()).map(|(t, _, _)| t.clip.clone()));
        let permanently = self.settings.delete_permanently;
        let smaller = work.iter().any(|(_, _, p)| p.render.is_some());
        let binned = !permanently && work.iter().any(|(_, _, p)| p.then == Some(FreeUp::Delete));
        let mut jobs = Vec::new();
        let mut progress = Vec::new();
        for (t, _, plan) in &work {
            let id = self.next_render_id;
            self.next_render_id += 1;
            let p = Arc::new(std::sync::atomic::AtomicU32::new(0));
            self.renders.push(RenderJob { id, source: t.clip.clone(), dest: t.clip.clone(), as_new: false, progress: p.clone() });
            jobs.push(id);
            progress.push(p);
            if plan.render.is_some() {
                // Its file is replaced: nothing may hold it open (Windows
                // won't replace a file that's open).
                media::pcm::release(&t.clip);
                crate::proxy::release(&t.clip);
            }
        }
        // A clip playing in its card, or in the player, lets go of its file
        // too: the player shows it saving until it's done.
        self.hover_play = None;
        if let Some(v) = &self.viewer
            && let Some((t, _, _)) = work.iter().find(|(t, _, p)| p.render.is_some() && t.clip == v.clip())
        {
            let resume = v.resume();
            self.viewer = Some(crate::viewer::Viewer::saving(&t.clip, resume));
        }
        self.free_up_batches.push(Batch { jobs: jobs.clone(), clips: work.len(), smaller, how, binned, freed: 0, unchanged: 0, errors: Vec::new() });
        let tx = self.render_tx.clone();
        let ctx = self.ctx();
        std::thread::spawn(move || {
            for (((target, info, plan), id), progress) in work.into_iter().zip(jobs).zip(progress) {
                let before = footprint(&target.clip);
                let report = |f: f32| {
                    progress.store(f.to_bits(), std::sync::atomic::Ordering::Relaxed);
                    ctx.request_repaint();
                };
                let made = match &plan.render {
                    Some(edit) => crate::render_in_place(&target, &info, edit, report).map(|_| ()),
                    None => Ok(()),
                };
                let freed = made.and_then(|()| match plan.then {
                    // Read again: a clip never edited has an original now.
                    Some(how) => store::free_up(&store::EditTarget::of(&target.clip), how, permanently).map(|_| ()),
                    None => Ok(()),
                });
                let freed = freed.map(|()| before.saturating_sub(footprint(&target.clip)));
                // How it went is the batch's to say: the clip is there either way.
                let _ = tx.send(RenderDone { id, result: Ok(target.clip.clone()), freed: Some((plan.then.unwrap_or(FreeUp::Trim), freed)) });
                ctx.request_repaint();
            }
        });
        self.refresh_clips();
    }

    /// A clip was freed up (render job `id`): counted into its batch, whose
    /// toast shows once all of it is done. `false`: it's not in one (freed
    /// after saving an edit), so the toast is the caller's.
    pub(crate) fn freed_in_batch(&mut self, id: u64, freed: &Result<u64, String>) -> bool {
        let Some(b) = self.free_up_batches.iter().position(|b| b.jobs.contains(&id)) else { return false };
        let batch = &mut self.free_up_batches[b];
        batch.jobs.retain(|&j| j != id);
        match freed {
            Ok(0) => batch.unchanged += 1,
            Ok(bytes) => batch.freed += bytes,
            Err(e) => batch.errors.push(e.clone()),
        }
        if batch.jobs.is_empty() {
            let batch = self.free_up_batches.remove(b);
            if batch.smaller {
                self.smaller_toast(&batch);
            } else {
                self.freed_toast(batch.how.unwrap_or(FreeUp::Trim), batch.clips, batch.freed, batch.unchanged, &batch.errors);
            }
        }
        true
    }

    /// How making clips smaller (and maybe their originals) went.
    fn smaller_toast(&mut self, b: &Batch) {
        let done = b.clips - b.errors.len();
        let bytes = export_ui::human_bytes(b.freed);
        let bin = if b.binned { format!(" (empty the {} to get all of it back)", store::bin_name()) } else { String::new() };
        let what = if done == 1 { "Made the clip smaller".to_owned() } else { format!("Made {done} clips smaller") };
        if let Some(e) = b.errors.first() {
            let also = if done > 0 { format!(" ({what}: freed {bytes})") } else { String::new() };
            let failed = if b.clips == 1 { String::new() } else { format!(" of {} clip{}", b.errors.len(), if b.errors.len() == 1 { "" } else { "s" }) };
            self.toast_error(format!("Couldn't free up the space{failed}: {e}{also}"));
        } else {
            self.toast(format!("{what}: freed {bytes}{bin}"));
        }
    }

    /// How freeing up `clips` clips' originals went.
    pub(crate) fn freed_toast(&mut self, how: FreeUp, clips: usize, freed: u64, unchanged: usize, errors: &[String]) {
        let done = clips - errors.len() - unchanged;
        let bytes = export_ui::human_bytes(freed);
        let bin = if how == FreeUp::Delete && !self.settings.delete_permanently { format!(" (empty the {} to get the space back)", store::bin_name()) } else { String::new() };
        let what = match (how, done) {
            (FreeUp::Trim, 1) => "Trimmed the original".to_owned(),
            (FreeUp::Trim, n) => format!("Trimmed {n} originals"),
            (FreeUp::Delete, 1) => "Deleted the original".to_owned(),
            (FreeUp::Delete, n) => format!("Deleted {n} originals"),
        };
        if let Some(e) = errors.first() {
            let failed = if errors.len() == 1 && clips == 1 { String::new() } else { format!(" of {} clip{}", errors.len(), if errors.len() == 1 { "" } else { "s" }) };
            let also = if done > 0 { format!(" ({what}: freed {bytes})") } else { String::new() };
            self.toast_error(format!("Couldn't free up the space{failed}: {e}{also}"));
        } else if done == 0 {
            self.toast(if clips == 1 { "The original is already as short as this edit" } else { "The originals are already as short as their edits" });
        } else {
            self.toast(format!("{what}: freed {bytes}{bin}"));
        }
    }
}

/// Read what's needed of the clip at `path` (`None` if it can't be read).
fn read_item(path: &Path) -> Option<Item> {
    let target = store::EditTarget::of(path);
    let edited = target.source != target.clip;
    let info = media::probe(&target.source).ok()?;
    let edit = if edited { store::load_edit(&target) } else { Some(Edit::new(&info)) };
    let (kept_bytes, trim_bytes) = if edited { store::free_up_sizes(&target).unwrap_or((0, 0)) } else { (0, 0) };
    let clip_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Some(Item { target, info, edit, edited, clip_bytes, kept_bytes, trim_bytes })
}

/// All a clip takes: its file, and what's kept beside it.
fn footprint(clip: &Path) -> u64 {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let target = store::EditTarget::of(clip);
    let kept = target.id.as_deref().map_or(0, |id| std::fs::read_dir(store::assets_dir(target.library(), id)).map(|d| d.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0));
    size(clip) + kept
}

/// How clips were last made smaller, for the next time it's asked (while
/// the app runs).
fn ctx_smaller(ctx: &egui::Context) -> Smaller {
    ctx.data(|d| d.get_temp::<Smaller>(egui::Id::new("free_up_smaller"))).unwrap_or_default()
}

fn ctx_keep_smaller(ctx: &egui::Context, s: Smaller) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("free_up_smaller"), s));
}

/// What's done to the originals, in words (`trim`: about what trimming
/// them frees).
fn original_words(how: Option<FreeUp>, many: bool, trim: Option<u64>, permanently: bool) -> String {
    match how {
        None if many => "Kept, so the edits can still be changed or undone.".to_owned(),
        None => "Kept, so the edit can still be changed or undone.".to_owned(),
        Some(FreeUp::Trim) => {
            let frees = trim.map_or(String::new(), |b| format!(" Frees about {}.", export_ui::human_bytes(b)));
            format!("Only the part {} uses is kept, so {} can still be changed within that.{frees}", if many { "each edit" } else { "the edit" }, if many { "they" } else { "it" })
        }
        Some(FreeUp::Delete) => {
            let bin = if permanently { String::new() } else { format!(" The {} to the {}.", if many { "recordings go" } else { "recording goes" }, store::bin_name()) };
            format!("The edit{} can't be changed or undone any more.{bin}", if many { "s" } else { "" })
        }
    }
}

/// What making `clips` clips smaller costs, in words: `replaced` of them
/// were never edited, and give way to their smaller version.
fn costs_words(clips: usize, replaced: usize, permanently: bool) -> String {
    let gone = |one: bool| match (permanently, one) {
        (true, true) => "is deleted".to_owned(),
        (true, false) => "are deleted".to_owned(),
        (false, true) => format!("goes to the {}", store::bin_name()),
        (false, false) => format!("go to the {}", store::bin_name()),
    };
    const LOST: &str = "Lost detail can't be brought back.";
    match (clips, replaced) {
        (1, 0) => format!("Encodes it again. {LOST}"),
        (1, _) => format!("Encodes it again, and the clip as it is now {}. {LOST}", gone(true)),
        (_, 0) => format!("Encodes them again. {LOST}"),
        (n, r) if n == r => format!("Encodes them again, and the clips as they are now {}. {LOST}", gone(false)),
        (_, r) => format!("Encodes them again. The {r} never edited {} as {} now. {LOST}", gone(r == 1), if r == 1 { "it is" } else { "they are" }),
    }
}

/// The settings the clips are made smaller with: a row each, the same as an
/// export's. For one clip they say what it is and what each choice comes
/// to; for several, the most each one comes out at.
fn smaller_rows(l: &mut List, items: Option<&[Item]>, s: &mut Smaller) {
    let one = items.and_then(|i| if let [one] = i { Some(one) } else { None });
    let of = if one.is_some() { Of::One } else { Of::Many };
    // The tallest picture and fastest rate among them, till they're read
    // anything there could be.
    let top = |f: fn(&Item) -> u32, unread: u32| items.and_then(|i| i.iter().map(f).max()).unwrap_or(unread);
    let (tallest, fastest) = (top(|i| i.now().0, 4320), top(|i| i.now().1, 240));
    if let (Some(h), _) = l.row(Row::new("Resolution").kid(), |ui| video_form::resolution(of, tallest, s.height, None).show(ui, "free_up_height")) {
        s.height = h;
    }
    if let (Some(f), _) = l.row(Row::new("Frame rate").kid(), |ui| video_form::frame_rate(of, fastest, s.fps).show(ui, "free_up_fps")) {
        s.fps = f;
    }
    let blending = match one {
        Some(i) => {
            // From the recording's own frames, which it's made again from.
            let out = s.fps.filter(|&f| f < fastest);
            let rates = out.map_or(Vec::new(), |f| media::blend_rates(f, i.info.fps));
            let from = s.blend.and_then(|most| video_form::nearest_blend(&rates, most));
            Blending::from(&rates, out.unwrap_or(fastest), i.info.fps.round() as u32, from)
        }
        None => Blending::of_many(s.fps, fastest, s.blend.is_some()),
    };
    if let (Some((blend, soft)), _) = l.row(video_form::blend_row(), |ui| blending.show(ui, s.soft)) {
        (s.blend, s.soft) = (blend, soft);
    }
    let quality = match one.and_then(|i| i.bitrates(s).map(|b| (i, b))) {
        Some((i, b)) => video_form::quality(s.quality, b, |kbps| i.sized(s, kbps)),
        None => video_form::quality_of_many(s.quality),
    };
    if let (Some(q), _) = l.row(Row::new("Quality").kid(), |ui| quality.show(ui, "free_up_quality")) {
        s.quality = q;
    }
    // The codec they're all in, if it's one.
    let codec = items.and_then(|i| {
        let first = i.first()?.codec_now();
        i.iter().all(|i| i.codec_now() == first).then_some(first)
    });
    if let Some(codecs) = Codecs::of_many(codec, media::can_export_av1())
        && let (Some(c), _) = l.row(Row::new("Codec").kid(), |ui| codecs.show(ui, "free_up_codec", s.codec))
    {
        s.codec = c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1080p60 clip of a minute at `mbps`, never edited.
    fn item(mbps: u32) -> Item {
        let info = ClipInfo {
            duration: 60.0,
            width: 1920,
            height: 1080,
            fps: 60.0,
            codec: media::VideoCodec::H264,
            video_kbps: Some(mbps * 1000),
            audio: Vec::new(),
            id: None,
            bt601: false,
        };
        let clip_bytes = mbps as u64 * 1_000_000 / 8 * 60;
        Item { target: store::EditTarget::of(Path::new("clip.mp4")), edit: Some(Edit::new(&info)), info, edited: false, clip_bytes, kept_bytes: 0, trim_bytes: 0 }
    }

    #[test]
    fn smaller_only_when_worth_it() {
        let s = Smaller { height: None, quality: Quality::Level(1), ..Default::default() };
        // Recorded at Balanced (15 Mbps): Balanced again frees nothing.
        let plan = item(15).plan(None, Some(&s));
        assert!(plan.render.is_none() && plan.then.is_none() && plan.frees == 0);
        // Recorded at 50 Mbps: made again at 15, the recording as it was goes.
        let plan = item(50).plan(None, Some(&s));
        assert_eq!(plan.then, Some(FreeUp::Delete));
        assert_eq!(plan.render.as_ref().and_then(|e| e.output.video_kbps), Some(15_000));
        assert!(plan.frees > 250_000_000, "frees {}", plan.frees);
        // As much quality as it has: only a smaller picture makes it smaller.
        let whole = Smaller { quality: Quality::Original, ..s };
        assert!(item(50).plan(None, Some(&whole)).render.is_none());
        let small = item(50).plan(None, Some(&Smaller { height: Some(720), ..whole })).render.unwrap();
        assert_eq!((small.output.height, small.output.video_kbps), (Some(720), None));
    }

    #[test]
    fn a_lower_resolution_lowers_the_level() {
        let s = Smaller { height: Some(720), fps: Some(30), quality: Quality::Level(1), ..Default::default() };
        let e = item(15).plan(None, Some(&s)).render.unwrap();
        assert_eq!((e.output.height, e.output.fps), (Some(720), Some(30)));
        // Balanced at 720p30 is about 3 Mbps.
        assert_eq!(e.output.video_kbps, Some(3_000));
    }

    #[test]
    fn av1_shrink_uses_lower_bitrate() {
        let s = Smaller { codec: Some(media::OutputCodec::Av1), height: None, quality: Quality::Level(1), ..Default::default() };
        let plan = item(15).plan(None, Some(&s));
        let e = plan.render.unwrap();
        assert_eq!(e.output.codec, Some(media::OutputCodec::Av1));
        assert_eq!(e.output.video_kbps, Some(9_000));
    }

    /// Frames left out to make a clip smaller are blended into the ones
    /// that stay, from as many as each clip has; an edit's own blending is
    /// its own while its frame rate is.
    #[test]
    fn frames_left_out_are_blended_in() {
        let fast = |fps: f64| {
            let mut i = item(50);
            i.info.fps = fps;
            i
        };
        let s = Smaller { fps: Some(60), blend: Some(u32::MAX), ..Default::default() };
        let blended = |i: &Item, s: &Smaller| i.capped(s).map(|e| (e.output.fps, e.output.effective(&i.info).blend_fps)).unwrap();
        assert_eq!(blended(&fast(240.0), &s), (Some(60), Some(240)));
        assert_eq!(blended(&fast(144.0), &s), (Some(60), Some(120)), "144 fps: two frames in each");
        assert_eq!(blended(&fast(60.0), &s), (None, None), "none left out");
        assert_eq!(blended(&fast(240.0), &Smaller { blend: Some(120), ..s }), (Some(60), Some(120)), "as chosen for one clip");
        assert_eq!(blended(&fast(240.0), &Smaller { blend: None, ..s }), (Some(60), None));
        // Its edit made it 60 fps from 240: left so, and at 30 as chosen here.
        let mut edited = fast(240.0);
        edited.edited = true;
        edited.edit.as_mut().unwrap().output = media::Output { fps: Some(60), blend_fps: Some(240), ..Default::default() };
        assert_eq!(edited.now(), (1080, 60));
        assert_eq!(blended(&edited, &Smaller { blend: None, ..s }), (Some(60), Some(240)));
        assert_eq!(blended(&edited, &Smaller { fps: Some(30), blend: None, ..s }), (Some(30), None));
        assert_eq!(blended(&edited, &Smaller { fps: Some(30), ..s }), (Some(30), Some(240)), "from the recording's own frames");
    }

    #[test]
    fn originals_without_making_smaller() {
        let mut i = item(15);
        (i.edited, i.kept_bytes, i.trim_bytes) = (true, 500, 300);
        assert_eq!(i.plan(Some(FreeUp::Trim), None).frees, 300);
        assert_eq!(i.plan(Some(FreeUp::Delete), None).frees, 500);
        let keep = i.plan(None, None);
        assert!(keep.render.is_none() && keep.then.is_none());
    }

    /// The dialog says what becomes of the clips: made smaller, left as
    /// they are, or not to be made again.
    #[test]
    fn what_becomes_of_the_clips() {
        let s = Smaller { height: None, quality: Quality::Level(1), ..Default::default() };
        let words = |items: &[Item], choices: Choices| Outcome::of(items, choices).words(Some("1920×1080".to_owned()));
        assert_eq!(words(&[item(50)], (None, None)), "The clip itself stays as it is");
        assert_eq!(words(&[item(50)], (None, Some(s))), "1920×1080");
        assert_eq!(words(&[item(15)], (None, Some(s))), "Already about this small, so it stays as it is");
        assert_eq!(words(&[item(50), item(50)], (None, Some(s))), "2 clips made smaller");
        assert_eq!(words(&[item(50), item(15), item(10)], (None, Some(s))), "1 clip made smaller, 2 already small enough");
        let lost = Item { edit: None, edited: true, ..item(50) };
        assert_eq!(words(&[lost], (None, Some(s))), "It can't be made again: its edit is missing");
        let o = Outcome::of(&[item(50), item(15)], (None, Some(s)));
        assert_eq!((o.smaller, o.small_already, o.replaced, o.now), (1, 1, 1, 65 * 60 * 1_000_000 / 8));
        assert!(o.frees > 0 && o.frees < o.now);
        assert_eq!(costs_words(1, 0, true), "Encodes it again. Lost detail can't be brought back.");
        assert_eq!(costs_words(1, 1, true), "Encodes it again, and the clip as it is now is deleted. Lost detail can't be brought back.");
        assert_eq!(costs_words(5, 2, true), "Encodes them again. The 2 never edited are deleted as they are now. Lost detail can't be brought back.");
    }
}
