//! The player's window: the picture, the transport under it, and the timeline
//! (`timeline.rs`). To look through, it's a small player; cutting, the tracks
//! come up under it as in HasteClip's editor, and the part chosen is saved.

use std::time::Instant;

use egui::{Align2, Color32, Key, Modifiers, Pos2, Rect, Sense, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2};
use egui_phosphor::fill;
use media::{Edit, TrackEdit};

use crate::lang::tr;
use crate::library::{Item, Kind, Mark, MarkKind};
use crate::player::{Player, SPEEDS};
use crate::strip::{Film, Wave};
use crate::theme::{self, Look, button, button_width, glyph, icon, icon_button, line, menu_row, solid, text, text_width, tip};

pub const TRANSPORT_H: f32 = 52.0;
/// The shortest clip that's cut.
pub const SHORTEST: f64 = 0.5;
/// Play, at the end of what just happened, goes back this far first.
const LOOK_BACK: f64 = 10.0;
/// The buttons beside Play go this far.
const JUMP: f64 = 10.0;

/// What the window asks the app to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Previous,
    Next,
    AddMarker(f64),
    RemoveMarker(f64),
    SaveClip,
    Copy,
    Reveal,
    Link,
    Volume(f32, bool),
    /// Bring more of what's kept: somewhere before what's here is wanted.
    Earlier,
    /// What just happened once more, up to now.
    Now,
}

/// What just happened is part of something longer that goes on.
#[derive(Clone, Copy)]
pub struct Live {
    /// When what's shown ends.
    pub end: Instant,
    /// It's everything there was.
    pub all: bool,
    /// How many seconds back from now there's something, as far as is known.
    pub kept: f64,
    /// More of it is on its way.
    pub coming: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Drag {
    Playhead { was_playing: bool },
    Start,
    End,
    /// The whole selection, held this far from its start.
    Selection(f64),
    /// A track's level, all of it.
    Line(usize),
    /// One point of a track's level.
    Point(usize, usize),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Menu {
    /// What else to do with the recording.
    Ways,
    /// A track, opened there.
    Track(usize, Pos2),
    Point(usize, usize, Pos2),
}

/// What Undo goes back to.
#[derive(Clone)]
pub struct Was {
    pub cut: Option<(f64, f64)>,
    pub tracks: Vec<TrackEdit>,
}

impl Was {
    fn same(&self, cut: Option<(f64, f64)>, tracks: &[TrackEdit]) -> bool {
        self.cut == cut && self.tracks.len() == tracks.len() && self.tracks.iter().zip(tracks).all(|(a, b)| a.gain == b.gain && a.muted == b.muted && a.points == b.points)
    }
}

pub struct View {
    pub item: Item,
    pub player: Option<Player>,
    pub marks: Vec<Mark>,
    pub picture: Option<TextureHandle>,
    pub error: Option<String>,
    /// The part of it being cut out.
    pub cut: Option<(f64, f64)>,
    /// How loud its tracks are in what's cut out.
    pub tracks: Vec<TrackEdit>,
    /// The one track that's heard, if not all are.
    pub solo: Option<usize>,
    pub menu: Option<Menu>,
    pub full: bool,
    /// It's what just happened, told by how long ago.
    pub live: Option<Live>,
    /// Where to go once what's before the start is here (below zero).
    pub wanted: Option<f64>,
    /// What the timeline shows, in seconds.
    pub(crate) range: (f64, f64),
    pub(crate) drag: Option<Drag>,
    /// How things were as a drag began, and how far a level's been dragged.
    pub(crate) held: Option<Was>,
    pub(crate) pulled: Vec2,
    undo: Vec<Was>,
    redo: Vec<Was>,
    /// Fullscreen, the controls go away after a while: when the mouse moved.
    moved: f64,
    /// When the wheel last turned over the timeline.
    pub(crate) wheeled: f64,
    pub(crate) film: Option<Film>,
    pub(crate) waves: Vec<Wave>,
    /// The tracks' meters, falling slowly.
    pub(crate) meters: Vec<f32>,
}

impl View {
    pub fn new(item: Item) -> Self {
        Self {
            item,
            player: None,
            marks: Vec::new(),
            picture: None,
            error: None,
            cut: None,
            tracks: Vec::new(),
            solo: None,
            menu: None,
            full: false,
            live: None,
            wanted: None,
            range: (0.0, 1.0),
            drag: None,
            held: None,
            pulled: Vec2::ZERO,
            undo: Vec::new(),
            redo: Vec::new(),
            moved: 0.0,
            wheeled: 0.0,
            film: None,
            waves: Vec::new(),
            meters: Vec::new(),
        }
    }

    pub fn set_player(&mut self, ctx: &egui::Context, p: Player) {
        self.film = Some(Film::new(ctx, &p.path, &p.info));
        self.range = (0.0, p.info.duration);
        self.tracks = Edit::new(&p.info).tracks;
        self.player = Some(p);
    }

    pub fn duration(&self) -> f64 {
        self.player.as_ref().map_or(1.0, |p| p.info.duration)
    }

    /// Where the timeline begins: before zero while more is kept than is here.
    pub fn earliest(&self) -> f64 {
        self.live.map_or(0.0, |l| (self.duration() + l.end.elapsed().as_secs_f64() - l.kept).min(0.0))
    }

    /// Where it is now, or is about to be.
    pub fn now(&self) -> f64 {
        self.wanted.or(self.player.as_ref().map(Player::time)).unwrap_or(0.0)
    }

    /// Go to `t`; before the start, that's asked for first.
    pub fn go(&mut self, t: f64, acts: &mut Vec<Act>) {
        self.head_for(t);
        if self.wanted.is_some() {
            acts.push(Act::Earlier);
        }
    }

    pub(crate) fn head_for(&mut self, t: f64) {
        let earliest = self.earliest();
        let Some(p) = &self.player else { return };
        let before = t < 0.0 && self.live.is_some_and(|l| !l.all);
        self.wanted = before.then(|| t.max(earliest));
        if before {
            p.pause();
        } else if p.info.snap(t.clamp(0.0, p.last())) != p.info.snap(p.time()) {
            p.seek(t);
        }
    }

    /// The same, with the timeline following.
    fn jump(&mut self, t: f64, acts: &mut Vec<Act>) {
        self.go(t, acts);
        self.reveal(self.now());
    }

    fn step(&mut self, frames: f64, acts: &mut Vec<Act>) {
        let Some(p) = &self.player else { return };
        p.pause();
        // (A little into the frame, not to round into the one before.)
        let t = p.info.snap(self.now()) + (frames + 0.1) * p.info.frame_duration();
        self.jump(t, acts);
    }

    fn reveal(&mut self, t: f64) {
        let (a, b) = self.range;
        if !(a..=b).contains(&t) {
            self.look_at(t - (b - a) / 2.0, b - a);
        }
    }

    /// Show `span` seconds of the timeline from `from`, as far as there are.
    pub(crate) fn look_at(&mut self, from: f64, span: f64) {
        let (lo, hi) = (self.earliest(), self.duration());
        let span = span.clamp(self.closest(), hi - lo);
        let from = from.clamp(lo, hi - span);
        self.range = (from, from + span);
    }

    /// The least the timeline shows: a couple of dozen frames.
    fn closest(&self) -> f64 {
        self.player.as_ref().map_or(1.0, |p| (24.0 * p.info.frame_duration()).min(p.info.duration))
    }

    /// Show `span` seconds of the timeline, `at` staying where it is.
    pub(crate) fn zoom(&mut self, span: f64, at: f64) {
        let span = span.clamp(self.closest(), self.duration() - self.earliest());
        let share = ((at - self.range.0) / (self.range.1 - self.range.0)).clamp(0.0, 1.0);
        self.look_at(at - span * share, span);
    }

    /// Round the playhead, if it's in view.
    fn zoom_by(&mut self, by: f64) {
        let (a, b) = self.range;
        let now = self.now();
        self.zoom((b - a) * by, if (a..=b).contains(&now) { now } else { (a + b) / 2.0 });
    }

    /// Start cutting: a part round where it is now.
    pub fn start_cut(&mut self) {
        let Some(p) = &self.player else { return };
        let (d, seen) = (p.info.duration, self.range.1 - self.range.0);
        let half = (d.min(seen) * 0.25).min(15.0);
        let at = p.time().clamp(half, d - half);
        let part = (p.info.snap(at - half), at + half);
        self.wanted = None;
        self.cut_out(part);
        if part.0 < self.range.0 || part.1 > self.range.1 {
            self.look_at((part.0 + part.1 - seen) / 2.0, seen);
        }
    }

    pub(crate) fn cut_out(&mut self, part: (f64, f64)) {
        if self.cut.is_none() {
            self.menu = None;
            if let Some(p) = &mut self.player {
                p.take_apart();
            }
            self.mixed();
        }
        self.cut = Some(part);
    }

    /// Back to looking through; nothing's kept of what was set.
    pub fn stop_cut(&mut self) {
        self.cut = None;
        self.solo = None;
        self.menu = None;
        self.drag = None;
        self.undo.clear();
        self.redo.clear();
        if let Some(p) = &self.player {
            self.tracks = Edit::new(&p.info).tracks;
        }
        self.mixed();
    }

    /// The levels changed: they're heard at once.
    pub(crate) fn mixed(&self) {
        if let Some(p) = &self.player {
            p.set_mix(&self.tracks, self.solo);
        }
    }

    pub(crate) fn was(&self) -> Was {
        Was { cut: self.cut, tracks: self.tracks.clone() }
    }

    /// Something was changed since `was`: Undo goes back there.
    pub(crate) fn changed(&mut self, was: Was) {
        self.mixed();
        if was.cut.is_some() && !was.same(self.cut, &self.tracks) {
            self.undo.push(was);
            self.redo.clear();
        }
    }

    fn undo(&mut self, back: bool) {
        let now = self.was();
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        if let Some(w) = from.pop() {
            to.push(now);
            (self.cut, self.tracks) = (w.cut, w.tracks);
            self.mixed();
        }
    }

    /// Go on from `old`, which showed the same, but `by` seconds less far back.
    pub fn carry_on(&mut self, old: View, by: f64) {
        let Some(p) = &self.player else { return };
        let d = p.info.duration;
        self.full = old.full;
        if old.cut.is_some() {
            self.solo = old.solo;
            // As they were, if it's got the same tracks.
            if old.tracks.len() == self.tracks.len() {
                self.tracks = old.tracks;
                self.tracks.iter_mut().flat_map(|t| &mut t.points).for_each(|q| q.t += by);
            }
            let (s, e) = old.cut.unwrap_or_default();
            let e = (e + by).clamp(SHORTEST.min(d), d);
            self.cut_out(((s + by).clamp(0.0, (e - SHORTEST).max(0.0)), e));
        }
        let at = old.wanted.or(old.player.as_ref().map(Player::time)).unwrap_or(d) + by;
        let playing = old.player.as_ref().is_some_and(Player::playing);
        self.look_at(old.range.0 + by, old.range.1 - old.range.0);
        self.picture = old.picture;
        if let Some(p) = &self.player {
            p.seek(at);
            if playing {
                p.play();
            }
        }
    }

    fn jump_mark(&mut self, on: bool) {
        let Some(p) = &self.player else { return };
        let now = p.time();
        let to = if on { self.marks.iter().find(|m| m.t > now + 0.1) } else { self.marks.iter().rev().find(|m| m.t < now - if p.playing() { 1.0 } else { 0.1 }) };
        if let Some(t) = to.map(|m| m.t) {
            self.jump(t, &mut Vec::new());
        }
    }

    /// The marker the playhead's at.
    fn marker_here(&self) -> Option<f64> {
        let now = self.now();
        // About as near as it looks.
        let near = ((self.range.1 - self.range.0) * 0.006).clamp(0.05, 0.6);
        self.marks.iter().filter(|m| m.kind == MarkKind::Marker).map(|m| m.t).filter(|t| (t - now).abs() < near).min_by(|a, b| (a - now).abs().total_cmp(&(b - now).abs()))
    }

    /// Puts a marker here, or takes the one here away.
    fn mark(&self, acts: &mut Vec<Act>) {
        acts.push(self.marker_here().map_or(Act::AddMarker(self.now()), Act::RemoveMarker));
    }

    fn toggle(&self) {
        if let Some(p) = &self.player {
            if p.playing() {
                p.pause();
                return;
            }
            if self.wanted.is_some() {
                return;
            }
            // What's being cut plays from its start, unless it's in it.
            if let Some((s, e)) = self.cut.filter(|(s, e)| !(s - 0.02..e - 0.05).contains(&p.time())) {
                debug_assert!(s < e);
                p.seek(s);
            }
            // From now there's only back.
            if self.live.is_some() && self.cut.is_none() && p.time() >= p.last() - 0.05 {
                p.seek(p.last() - LOOK_BACK);
            }
            p.play();
        }
    }

    /// The keys HasteClip's own player has. Escape's told by what it closed.
    pub fn keys(&mut self, ui: &Ui, acts: &mut Vec<Act>, volume: (f32, bool)) -> bool {
        let held = |m: Modifiers, k: Key| ui.input_mut(|i| i.consume_key(m, k));
        let key = |k: Key| held(Modifiers::NONE, k);
        if key(Key::Escape) {
            if self.menu.is_some() {
                self.menu = None;
            } else if self.full {
                self.full = false;
            } else if self.cut.is_some() {
                self.stop_cut();
            } else {
                return true;
            }
        }
        if key(Key::F) {
            self.full = !self.full;
        }
        if key(Key::Q) {
            acts.push(Act::Previous);
        }
        if key(Key::E) {
            acts.push(Act::Next);
        }
        if self.player.is_none() {
            return false;
        }
        if held(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || held(Modifiers::COMMAND, Key::Y) {
            self.undo(false);
        }
        if held(Modifiers::COMMAND, Key::Z) {
            self.undo(true);
        }
        if key(Key::Space) || key(Key::K) {
            self.toggle();
        }
        for (k, by) in [(Key::ArrowLeft, -5.0), (Key::ArrowRight, 5.0), (Key::J, -JUMP), (Key::L, JUMP)] {
            if key(k) {
                self.jump(self.now() + by, acts);
            }
        }
        for (k, by) in [(Key::Comma, -1.0), (Key::Period, 1.0)] {
            if key(k) {
                self.step(by, acts);
            }
        }
        for (k, by) in [(Key::Plus, 0.7), (Key::Equals, 0.7), (Key::Minus, 1.0 / 0.7)] {
            if key(k) {
                self.zoom_by(by);
            }
        }
        if key(Key::Home) {
            self.jump(0.0, acts);
        }
        if key(Key::End) {
            if let Some(p) = &self.player {
                p.pause();
            }
            self.jump(self.duration(), acts);
        }
        if key(Key::B) {
            self.mark(acts);
        }
        if key(Key::Delete) {
            acts.extend(self.marker_here().map(Act::RemoveMarker));
        }
        if key(Key::OpenBracket) {
            self.jump_mark(false);
        }
        if key(Key::CloseBracket) {
            self.jump_mark(true);
        }
        if key(Key::M) {
            acts.push(Act::Volume(volume.0, !volume.1));
        }
        for (k, start) in [(Key::I, true), (Key::O, false)] {
            if key(k) {
                self.set_end(start, self.now());
            }
        }
        false
    }

    fn set_end(&mut self, start: bool, t: f64) {
        let was = self.was();
        let d = self.duration();
        let (a, b) = self.cut.unwrap_or((0.0, d));
        let gap = SHORTEST.min(d);
        // Past the other end, that one goes along.
        self.cut_out(if start {
            let a = t.clamp(0.0, d - gap);
            (a, if b < a + gap { (a + (b - a).abs().max(5.0)).min(d) } else { b })
        } else {
            let b = t.clamp(gap, d);
            (if a > b - gap { (b - 5.0).max(0.0) } else { a }, b)
        });
        self.changed(was);
    }

    /// `head`: what's free of the window's header (fullscreen has one of its
    /// own). `place`: which of how many recordings it is.
    pub fn show(&mut self, ui: &mut Ui, head: Rect, r: Rect, acts: &mut Vec<Act>, volume: (f32, bool), place: Option<(usize, usize)>) {
        let still = self.item.kind == Kind::Image;
        if let Some(p) = &self.player {
            if let Some(pic) = p.picture() {
                let img = egui::ColorImage::from_rgba_premultiplied([pic.width as usize, pic.height as usize], &pic.rgba);
                match &mut self.picture {
                    Some(t) => t.set(img, TextureOptions::LINEAR),
                    None => self.picture = Some(ui.ctx().load_texture("video", img, TextureOptions::LINEAR)),
                }
            }
            if p.playing() {
                ui.ctx().request_repaint();
            }
            if self.error.is_none() {
                self.error = p.error();
            }
        }
        let controls_h = if self.player.is_some() { TRANSPORT_H + self.timeline_height(ui, r.height()) } else if still && !self.full { theme::WINDOW_RADIUS } else { TRANSPORT_H };
        let controls = Rect::from_min_max(pos2(r.left(), r.bottom() - controls_h), r.max);
        // Fullscreen, the picture's under the controls, unless they're worked with.
        let over = self.full && self.cut.is_none();
        let stage = if over { r } else { Rect::from_min_max(r.min + vec2(0.0, if self.full { theme::TITLE_H } else { 0.0 }), pos2(r.right(), controls.top())) };
        let p = ui.painter().clone();
        if self.full {
            p.rect_filled(r, 0, theme::STAGE);
        }
        if let Some(t) = &self.picture {
            let size = t.size_vec2();
            let size = size * (stage.width() / size.x).min(stage.height() / size.y);
            let dim = if self.wanted.is_some() { 0.35 } else { 1.0 };
            p.image(t.id(), Rect::from_center_size(stage.center(), size), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE.gamma_multiply(dim));
        }
        if self.wanted.is_some() {
            ui.put(Rect::from_center_size(stage.center() - vec2(0.0, 16.0), Vec2::splat(26.0)), egui::Spinner::new().size(26.0).color(theme::TEXT));
            text(&p, stage.center() + vec2(0.0, 18.0), Align2::CENTER_CENTER, tr("Bringing what was before"), theme::medium(13.5), theme::TEXT);
        }
        if let Some(e) = &self.error {
            text(&p, stage.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, tr("This recording can't be played"), theme::bold(16.0), theme::TEXT);
            text(&p, stage.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, e, theme::font(12.5), theme::TEXT3);
        }
        let on_stage = ui.interact(stage, ui.id().with("stage"), Sense::click());
        if on_stage.double_clicked() {
            self.full = !self.full;
        } else if on_stage.clicked() && self.menu.is_none() {
            self.toggle();
        }
        // Fullscreen, the controls are there while the mouse moves.
        let now = ui.input(|i| i.time);
        if ui.input(|i| i.pointer.is_moving() || i.pointer.any_down()) || self.menu.is_some() || self.cut.is_some() {
            self.moved = now;
        }
        let playing = self.player.as_ref().is_some_and(Player::playing);
        if self.full && playing && now - self.moved > 2.0 {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            return;
        }
        let mut head = head;
        if self.full {
            head = Rect::from_min_size(r.min, vec2(r.width(), theme::TITLE_H));
            if over {
                theme::shade(&p, Rect::from_min_size(r.min, vec2(r.width(), 90.0)), 190, 0);
                theme::shade(&p, Rect::from_min_max(pos2(r.left(), controls.top() - 60.0), controls.right_top()), 0, 190);
                p.rect_filled(controls, 0, Color32::from_black_alpha(190));
            }
            ui.interact(head, ui.id().with("head"), Sense::click());
            let name = if self.live.is_some() { tr("Just now") } else { &self.item.title };
            line(&p, pos2(head.left() + 22.0, head.center().y), head.width() * 0.3, name, theme::bold(15.0), theme::TEXT);
            head.max.x -= 16.0;
        }
        ui.interact(controls, ui.id().with("controls"), Sense::click());
        self.header(ui, head, r.center().x, acts, place);
        if self.player.is_some() {
            let under = Rect::from_min_max(pos2(controls.left(), controls.top() + TRANSPORT_H), controls.max);
            self.timeline(ui, under, acts);
            self.transport(ui, Rect::from_min_size(controls.min, vec2(controls.width(), TRANSPORT_H)), acts, volume);
        } else if self.full && icon_button(ui, pos2(controls.right() - 31.0, controls.center().y), icon::CORNERS_IN, true, tr("Fullscreen (F)")) {
            self.full = false;
        }
    }

    /// A time, as it's told here: how long ago, for what just happened.
    pub(crate) fn told(&self, t: f64) -> String {
        if self.live.is_some() { format!("−{}", theme::clock(self.duration() - t)) } else { theme::clock(t) }
    }

    /// Which recording it is, in the middle; what to do with it, on the right.
    fn header(&mut self, ui: &mut Ui, r: Rect, cx: f32, acts: &mut Vec<Act>, place: Option<(usize, usize)>) {
        let y = r.center().y;
        let p = ui.painter().clone();
        let cutting = self.cut.is_some();
        if let Some((at, of)) = place.filter(|_| !cutting) {
            let count = format!("{at} {} {of}", tr("of"));
            let w = text_width(&p, &count, theme::font(13.0));
            text(&p, pos2(cx, y), Align2::CENTER_CENTER, count, theme::font(13.0), theme::TEXT3);
            if icon_button(ui, pos2(cx - w / 2.0 - 22.0, y), icon::CARET_LEFT, at < of, tr("Previous recording (Q)")) {
                acts.push(Act::Previous);
            }
            if icon_button(ui, pos2(cx + w / 2.0 + 22.0, y), icon::CARET_RIGHT, at > 1, tr("Next recording (E)")) {
                acts.push(Act::Next);
            }
        }

        let h = theme::BUTTON_H;
        let spot = |right: f32, w: f32| Rect::from_min_max(pos2(right - w, y - h / 2.0), pos2(right, y + h / 2.0));
        let ways = |v: &mut Self| v.menu = if v.menu == Some(Menu::Ways) { None } else { Some(Menu::Ways) };
        let from;
        if cutting {
            let label = tr("Save");
            let save = spot(r.right(), button_width(ui, "", label));
            if button(ui, save, "", label, Look::Primary, true, tr("A new clip in the library; this recording stays as it is")) {
                acts.push(Act::SaveClip);
            }
            let label = tr("Cancel");
            let cancel = spot(save.left() - 6.0, button_width(ui, "", label));
            if button(ui, cancel, "", label, Look::Bare, true, "") {
                self.stop_cut();
            }
            for (right, g, back, on, hint) in [
                (cancel.left() - 4.0, icon::ARROW_U_UP_RIGHT, false, !self.redo.is_empty(), tr("Redo (Ctrl+Shift+Z)")),
                (cancel.left() - 4.0 - h, icon::ARROW_U_UP_LEFT, true, !self.undo.is_empty(), tr("Undo (Ctrl+Z)")),
            ] {
                if icon_button(ui, spot(right, h).center(), g, on, hint) {
                    self.undo(back);
                }
            }
            return;
        } else if self.player.is_some() {
            // The one thing to do here.
            let label = tr("Cut");
            let cut = spot(r.right(), button_width(ui, icon::SCISSORS, label));
            if button(ui, cut, icon::SCISSORS, label, Look::Primary, self.wanted.is_none(), tr("Choose a part, and save it as a clip")) {
                self.start_cut();
            }
            from = spot(cut.left() - 6.0, h);
            if self.live.is_none() && button(ui, from, icon::DOTS_THREE, "", Look::Bare, true, tr("Share the recording")) {
                ways(self);
            }
        } else {
            let label = tr("Share");
            from = spot(r.right(), button_width(ui, icon::EXPORT, label));
            if button(ui, from, icon::EXPORT, label, Look::Primary, true, "") {
                ways(self);
            }
        }
        if self.menu == Some(Menu::Ways) {
            let mut rows = vec![
                (icon::COPY, tr("Copy to clipboard"), Act::Copy),
                (icon::FOLDER_OPEN, tr("Show in folder"), Act::Reveal),
                (icon::LINK, tr("Create a link in HasteClip…"), Act::Link),
            ];
            let at = pos2(from.right() - 264.0, from.bottom() + 6.0);
            if let Some(i) = self.popup(ui, at, from, &rows.iter().map(|(g, label, _)| (*g, *label)).collect::<Vec<_>>()) {
                acts.push(rows.swap_remove(i).2);
            }
        }
    }

    fn transport(&mut self, ui: &mut Ui, r: Rect, acts: &mut Vec<Act>, (volume, muted): (f32, bool)) {
        let Some(player) = &self.player else { return };
        let y = r.center().y;
        let p = ui.painter().clone();
        let (now, d, last, playing) = (self.now(), player.info.duration, player.last(), player.playing());
        let cutting = self.cut.is_some();
        let h = theme::BUTTON_H;

        // The time, what's after it staying where it is as that changes.
        let widest = |s: &str| text_width(&p, &s.replace(|c: char| c.is_ascii_digit(), "0"), theme::medium(14.0));
        let time = if self.live.is_some() { format!("−{}", theme::fine_clock(last - now)) } else { theme::fine_clock(now) };
        let mut x = r.left() + 22.0;
        let shown = if self.live.is_some() && last - now < 0.005 { tr("Now") } else { &time };
        text(&p, pos2(x, y), Align2::LEFT_CENTER, shown, theme::medium(14.0), theme::TEXT);
        x += widest(&time) + 6.0;
        if self.live.is_none() && !cutting {
            x = text(&p, pos2(x, y), Align2::LEFT_CENTER, format!("/ {}", theme::fine_clock(d)), theme::font(14.0), theme::TEXT3).right();
        }
        if let Some(l) = self.live.filter(|_| !cutting) {
            let label = tr("Up to now");
            let hint = format!("{} {}", tr("Show what's happened since, too:"), theme::clock(l.end.elapsed().as_secs_f64()));
            let at = Rect::from_min_size(pos2(x + 2.0, y - h / 2.0), vec2(button_width(ui, icon::ARROW_LINE_RIGHT, label), h));
            if button(ui, at, icon::ARROW_LINE_RIGHT, label, Look::Bare, !l.coming, &hint) {
                acts.push(Act::Now);
            }
        }

        // A frame, ten seconds, Play, and the same on.
        let c = r.center().x;
        for (off, g, by, hint) in [
            (-88.0, icon::CARET_LEFT, -1.0, tr("A frame back (,)")),
            (88.0, icon::CARET_RIGHT, 1.0, tr("A frame on (.)")),
        ] {
            if icon_button(ui, pos2(c + off, y), g, true, hint) {
                self.step(by, acts);
            }
        }
        for (off, g, by, hint) in [
            (-49.0, icon::ARROW_COUNTER_CLOCKWISE, -JUMP, tr("10 seconds back (J)")),
            (49.0, icon::ARROW_CLOCKWISE, JUMP, tr("10 seconds on (L)")),
        ] {
            let at = pos2(c + off, y);
            let (hit, lit) = theme::hit(ui, Rect::from_center_size(at, Vec2::splat(36.0)), ("jump", off as i32), true);
            p.rect_filled(hit.rect, theme::RADIUS, theme::SEL.gamma_multiply(lit));
            let ink = theme::mix(theme::TEXT2, theme::TEXT, lit);
            glyph(&p, at, g, 27.0, ink);
            text(&p, at + vec2(0.0, 0.5), Align2::CENTER_CENTER, "10", theme::bold(9.5), ink);
            if tip(hit, hint).clicked() {
                self.jump(self.now() + by, acts);
            }
        }
        let (hit, lit) = theme::hit(ui, Rect::from_center_size(pos2(c, y), Vec2::splat(36.0)), "play", true);
        p.circle_filled(pos2(c, y), if hit.is_pointer_button_down_on() { 17.0 } else { 18.0 }, theme::mix(theme::PRIMARY, Color32::WHITE, lit));
        let (g, nudge) = if playing { (fill::PAUSE, 0.0) } else { (fill::PLAY, 1.0 / 6.0) };
        solid(&p, pos2(c, y), g, 16.0, theme::PRIMARY_FG, nudge);
        if tip(hit, if playing { tr("Pause (Space)") } else { tr("Play (Space)") }).clicked() {
            self.toggle();
        }

        let mut rx = r.right() - 31.0;
        if icon_button(ui, pos2(rx, y), if self.full { icon::CORNERS_IN } else { icon::CORNERS_OUT }, true, tr("Fullscreen (F)")) {
            self.full = !self.full;
        }
        rx -= 24.0;
        // How loud it's listened to; a clip's own levels are its tracks'.
        let (put, _) = theme::slider(ui, Rect::from_min_max(pos2(rx - 66.0, y - 10.0), pos2(rx, y + 10.0)), "volume", if muted { 0.0 } else { volume }, true);
        if let Some(v) = put {
            acts.push(Act::Volume(v, v == 0.0));
        }
        rx -= 82.0;
        if icon_button(ui, pos2(rx, y), if muted { icon::SPEAKER_X } else { icon::SPEAKER_HIGH }, true, tr("How loud you listen (M)")) {
            acts.push(Act::Volume(volume, !muted));
        }
        // How near the timeline is.
        rx -= 32.0;
        let (all, least) = (d - self.earliest(), self.closest());
        if icon_button(ui, pos2(rx, y), icon::MAGNIFYING_GLASS_PLUS, true, tr("Zoom in (Ctrl + wheel)")) {
            self.zoom_by(0.5);
        }
        rx -= 14.0;
        let near = ((self.range.1 - self.range.0) / all).ln() / (least / all).ln().min(-1e-6);
        let (put, _) = theme::slider(ui, Rect::from_min_max(pos2(rx - 58.0, y - 10.0), pos2(rx, y + 10.0)), "near", near as f32, true);
        if let Some(z) = put {
            let (a, b) = self.range;
            self.zoom(all * (least / all).powf(z as f64), if (a..=b).contains(&now) { now } else { (a + b) / 2.0 });
        }
        rx -= 72.0;
        if icon_button(ui, pos2(rx, y), icon::MAGNIFYING_GLASS_MINUS, true, tr("Zoom out (Ctrl + wheel)")) {
            self.zoom_by(2.0);
        }
        rx -= 32.0;

        if cutting {
            theme::vrule(&p, pos2(x + 6.0, y));
            x += 10.0;
            for (start, label, hint) in [(true, tr("[ Start"), tr("The clip starts here (I)")), (false, tr("End ]"), tr("The clip ends here (O)"))] {
                let w = button_width(ui, "", label) - 6.0;
                if button(ui, Rect::from_min_size(pos2(x, y - h / 2.0), vec2(w, h)), "", label, Look::Bare, true, hint) {
                    self.set_end(start, now);
                }
                x += w;
            }
            return;
        }
        // At a marker, the same button takes it away.
        let here = self.marker_here().is_some();
        let hint = if here { tr("Remove the marker (B or Delete)") } else { tr("Add a marker (B)") };
        if here {
            let at = pos2(rx, y);
            let (hit, lit) = theme::hit(ui, Rect::from_center_size(at, Vec2::splat(h)), "unmark", true);
            p.rect_filled(hit.rect, theme::RADIUS, theme::WARN.gamma_multiply(0.18 + 0.12 * lit));
            solid(&p, at, fill::BOOKMARK_SIMPLE, 16.0, theme::WARN, 0.0);
            if tip(hit, hint).clicked() {
                self.mark(acts);
            }
        } else if icon_button(ui, pos2(rx, y), icon::BOOKMARK_SIMPLE, true, hint) {
            self.mark(acts);
        }
        rx -= 37.0;
        let Some(player) = &self.player else { return };
        let speed = player.speed();
        let (s, lit) = theme::hit(ui, Rect::from_center_size(pos2(rx, y), vec2(42.0, h)), "speed", true);
        p.rect_filled(s.rect, theme::RADIUS, theme::SEL.gamma_multiply(lit));
        text(&p, pos2(rx, y), Align2::CENTER_CENTER, format!("{speed}×"), theme::medium(13.0), theme::mix(theme::TEXT2, theme::TEXT, lit));
        let i = SPEEDS.iter().position(|s| *s == speed).unwrap_or(2);
        let s = tip(s, tr("Speed. Right-click for slower"));
        if s.clicked() {
            player.set_speed(SPEEDS[(i + 1) % SPEEDS.len()]);
        } else if s.secondary_clicked() {
            player.set_speed(SPEEDS[(i + SPEEDS.len() - 1) % SPEEDS.len()]);
        }
    }

    /// The menu that's open, at `at`; `from` is what opened it. Returns the
    /// row picked.
    pub(crate) fn popup(&mut self, ui: &Ui, at: Pos2, from: Rect, rows: &[(&str, &str)]) -> Option<usize> {
        let size = vec2(264.0, rows.len() as f32 * 34.0 + 10.0);
        let screen = ui.ctx().content_rect().shrink(8.0);
        let r = Rect::from_min_size(pos2(at.x.min(screen.right() - size.x), at.y.min(screen.bottom() - size.y)), size);
        let mut chosen = None;
        egui::Area::new(ui.id().with("menu")).order(egui::Order::Foreground).fixed_pos(r.min).constrain(false).show(ui.ctx(), |ui| {
            ui.allocate_rect(r, Sense::click());
            theme::panel(ui.painter(), r, 8.0, theme::POP);
            for (i, (g, label)) in rows.iter().enumerate() {
                if menu_row(ui, Rect::from_min_size(r.min + vec2(5.0, 5.0 + i as f32 * 34.0), vec2(r.width() - 10.0, 34.0)), g, label, false) {
                    chosen = Some(i);
                }
            }
        });
        let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !r.contains(p) && !from.contains(p)));
        if chosen.is_some() || outside {
            self.menu = None;
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use egui::{Event, MouseWheelUnit, PointerButton, RawInput, Shape};

    /// The window without a screen: what's drawn goes nowhere, or in a file.
    struct Desk {
        ctx: egui::Context,
        win: theme::Win,
        v: View,
        acts: Vec<Act>,
        t: f64,
        mods: Modifiers,
        canvas: crate::shot::Canvas,
        ppp: f32,
    }

    impl Desk {
        fn new(path: &std::path::Path, live: Option<Live>, ppp: f32) -> Self {
            let ctx = egui::Context::default();
            theme::install(&ctx);
            let mut v = View::new(crate::library::single(path.parent().unwrap(), path).unwrap());
            v.live = live;
            v.set_player(&ctx, Player::open(path, 1280, || {}).unwrap());
            v.player.as_ref().unwrap().set_volume(0.0);
            let mut win = theme::Win::new(vec2(980.0, 770.0));
            win.centre_in(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0)), Vec2::ZERO);
            let mut d = Self { ctx, win, v, acts: Vec::new(), t: 0.0, mods: Modifiers::NONE, canvas: Default::default(), ppp };
            d.rest(20);
            d
        }

        fn frame(&mut self, mut events: Vec<Event>, dt: f64) -> egui::FullOutput {
            self.t += dt;
            events.insert(0, Event::ModifiersChanged(self.mods));
            let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(self.t), events, focused: true, ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(self.ppp);
            let ctx = self.ctx.clone();
            let (win, v, acts) = (&mut self.win, &mut self.v, &mut self.acts);
            let mut out = ctx.run_ui(raw, |ui| {
                ui.painter().rect_filled(ui.ctx().content_rect(), 0, theme::VEIL);
                v.keys(ui, acts, (0.0, true));
                let place = v.live.is_none().then_some((3, 24));
                let name = if place.is_some() { ("2 kills on Mirage", "Counter-Strike 2") } else { ("Только что", "") };
                theme::window(ui.ctx(), "player", win, Some(vec2(640.0, 480.0)), Some("back"), (name.0, name.1, 0.3), |ui, head, r| {
                    v.show(ui, head, r, acts, (0.6, false), place);
                });
            });
            self.canvas.textures(&out.textures_delta);
            out.textures_delta.clear();
            out
        }

        fn rest(&mut self, frames: usize) {
            for _ in 0..frames {
                self.frame(vec![], 0.016);
            }
        }

        /// Where the text is that's drawn now.
        fn spot(&mut self, s: &str) -> Option<Pos2> {
            let out = self.frame(vec![], 0.016);
            out.shapes.iter().find_map(|c| match &c.shape {
                Shape::Text(t) if t.galley.text() == s => Some(t.visual_bounding_rect().center()),
                _ => None,
            })
        }

        fn find(&mut self, s: &str) -> Pos2 {
            self.spot(s).unwrap_or_else(|| panic!("no {s:?}"))
        }

        fn press(&mut self, at: Pos2, button: PointerButton, pressed: bool, dt: f64) {
            self.frame(vec![Event::PointerButton { pos: at, button, pressed, modifiers: self.mods }], dt);
        }

        fn hover(&mut self, at: Pos2) {
            self.frame(vec![Event::PointerMoved(at)], 0.016);
            self.rest(1);
        }

        fn click(&mut self, at: Pos2, held: f64) {
            self.hover(at);
            self.press(at, PointerButton::Primary, true, 0.016);
            self.press(at, PointerButton::Primary, false, held);
            // Not a double click with the next one.
            self.frame(vec![], 0.5);
        }

        fn click_on(&mut self, s: &str) {
            let at = self.find(s);
            self.click(at, 0.05);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.hover(from);
            self.press(from, PointerButton::Primary, true, 0.016);
            for i in 1..=8 {
                self.frame(vec![Event::PointerMoved(from.lerp(to, i as f32 / 8.0))], 0.016);
            }
            self.press(to, PointerButton::Primary, false, 0.016);
            self.frame(vec![], 0.5);
        }

        fn wheel(&mut self, at: Pos2, notches: f32, mods: Modifiers) {
            self.hover(at);
            self.mods = mods;
            self.frame(vec![Event::MouseWheel { unit: MouseWheelUnit::Line, delta: vec2(0.0, notches), phase: egui::TouchPhase::Move, modifiers: mods }], 0.016);
            self.rest(30);
            self.mods = Modifiers::NONE;
            self.rest(1);
        }

        fn key(&mut self, key: Key, mods: Modifiers) {
            self.mods = mods;
            for pressed in [true, false] {
                self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods }], 0.016);
            }
            self.mods = Modifiers::NONE;
        }

        fn tap(&mut self, k: Key) {
            self.key(k, Modifiers::NONE);
        }

        fn time(&self) -> f64 {
            self.v.player.as_ref().unwrap().time()
        }

        /// A place on the pictures, `t` seconds in.
        fn on_film(&mut self, t: f64) -> Pos2 {
            let (a, b) = self.v.range;
            let left = self.win.rect.left() + if self.v.cut.is_some() { 148.0 } else { 18.0 };
            let y = match self.v.cut {
                Some(_) => self.find(tr("Video")).y,
                None => self.win.rect.bottom() - 40.0,
            };
            pos2(left + ((t - a) / (b - a)) as f32 * (self.win.rect.right() - 18.0 - left), y)
        }

        fn shot(&mut self, name: &str) {
            let Some(dir) = std::env::var_os("HASTECLIP_OVERLAY_SHOTS") else { return };
            let size = [1600.0, 900.0].map(|s| (s * self.ppp) as u32);
            // A game's in bright and dark patches behind it.
            let back = image::RgbImage::from_fn(size[0], size[1], |x, y| image::Rgb([(60 + x * 90 / size[0]) as u8, (80 + y * 60 / size[1]) as u8, 88]));
            let out = self.frame(vec![], 0.016);
            self.canvas.save(&self.ctx, out, &back, &std::path::Path::new(&dir).join(name));
        }
    }

    fn just_now(all: bool, kept: f64) -> Option<Live> {
        Some(Live { end: Instant::now(), all, kept, coming: false })
    }

    #[test]
    fn cuts_what_just_happened() {
        let path = crate::player::tests::clip("cuts");
        let mut d = Desk::new(&path, just_now(true, 4.0), 1.0);
        // There's the one button, and nothing's saved with it yet.
        assert!(d.spot(tr("Save")).is_none());
        d.click_on(tr("Cut"));
        let (s, e) = d.v.cut.expect("cutting");
        assert!(0.0 <= s && s < e && e <= d.v.duration(), "{s}..{e}");
        assert!(d.spot(icon::CARET_DOWN).is_none(), "one way to save");
        d.click_on(tr("Save"));
        assert_eq!(std::mem::take(&mut d.acts), [Act::SaveClip]);
        d.tap(Key::Escape);
        assert_eq!(d.v.cut, None);

        // It's told back from now, whatever marks are there.
        d.v.marks = vec![Mark { t: 2.0, kind: MarkKind::Kill, label: String::new() }];
        let p = d.v.player.as_ref().unwrap();
        p.seek(p.last());
        d.find(tr("Now"));
        d.find(tr("now"));
        d.find("−0:02.00");
        d.v.player.as_ref().unwrap().seek(1.0);
        let p = d.v.player.as_ref().unwrap();
        let ago = format!("−{}", theme::fine_clock(p.last() - 1.0));
        d.find(&ago);
        d.click_on(tr("Up to now"));
        assert_eq!(std::mem::take(&mut d.acts), [Act::Now]);

        // The part's ends follow I and O, and the mouse; Undo goes back.
        d.v.player.as_ref().unwrap().seek(1.0);
        d.tap(Key::I);
        d.v.player.as_ref().unwrap().seek(3.0);
        d.tap(Key::O);
        let (s, e) = d.v.cut.expect("cutting by keys");
        assert!((s - 1.0).abs() < 0.05 && (e - 3.0).abs() < 0.05, "{s}..{e}");
        let (from, to) = (d.on_film(3.0) + vec2(3.0, 0.0), d.on_film(3.5));
        d.drag(from, to);
        let (s, e) = d.v.cut.unwrap();
        assert!((s - 1.0).abs() < 0.05 && (e - 3.5).abs() < 0.05, "{s}..{e}");
        d.key(Key::Z, Modifiers::COMMAND);
        assert!((d.v.cut.unwrap().1 - 3.0).abs() < 0.05);
        d.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!((d.v.cut.unwrap().1 - 3.5).abs() < 0.05);
        d.click_on(tr("Cancel"));
        assert_eq!(d.v.cut, None);

        // However slow the frames are (a click held for a second).
        let cut = d.find(tr("Cut"));
        d.click(cut, 1.0);
        assert!(d.v.cut.is_some(), "a slow click");
        drop(d);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn moves_along_the_timeline() {
        let path = crate::player::tests::clip_of("moves", 30);
        let mut d = Desk::new(&path, None, 1.0);
        let len = d.v.duration();
        // Ctrl and the wheel: nearer, what's under the mouse staying there.
        let at = d.on_film(20.0);
        d.wheel(at, 5.0, Modifiers::CTRL);
        let (a, b) = d.v.range;
        assert!(b - a < len * 0.5, "{a}..{b}");
        assert!((d.on_film(20.0).x - at.x).abs() < 2.0);
        // The wheel alone: along it, down is later.
        d.wheel(at, 1.0, Modifiers::NONE);
        assert!(d.v.range.0 < a - 0.2, "{:?}", d.v.range);
        d.wheel(at, -2.0, Modifiers::NONE);
        assert!(d.v.range.0 > a + 0.2, "{:?}", d.v.range);
        d.wheel(at, -40.0, Modifiers::CTRL);
        assert!(d.v.range.0 == 0.0 && (d.v.range.1 - len).abs() < 1e-9, "all of it: {:?}", d.v.range);
        // As near as single frames.
        d.wheel(at, 60.0, Modifiers::CTRL);
        assert!((d.v.range.1 - d.v.range.0 - 0.4).abs() < 0.01, "{:?}", d.v.range);
        d.wheel(at, -60.0, Modifiers::CTRL);
        assert!(d.time() < 1e-5, "none of it moved the playhead");

        // A frame, and ten seconds.
        let play = pos2(d.win.rect.center().x, d.win.rect.bottom() - 111.0 - 26.0);
        d.click(play + vec2(49.0, 0.0), 0.05);
        assert!((d.time() - 10.0).abs() < 0.02, "{}", d.time());
        d.click(play + vec2(88.0, 0.0), 0.05);
        assert!((d.time() - 10.0 - 1.0 / 60.0).abs() < 0.001, "{}", d.time());
        d.click(play - vec2(88.0, 0.0), 0.05);
        assert!((d.time() - 10.0).abs() < 0.001, "{}", d.time());
        d.click(play - vec2(49.0, 0.0), 0.05);
        assert!(d.time() < 0.001);
        let to = d.on_film(12.0);
        d.click(to, 0.05);
        assert!((d.time() - 12.0).abs() < 0.05, "{}", d.time());

        // A marker's put where it is, and taken away there or by its cross.
        d.tap(Key::B);
        let t = d.time();
        assert_eq!(std::mem::take(&mut d.acts), [Act::AddMarker(t)]);
        d.v.marks = vec![Mark { t, kind: MarkKind::Marker, label: String::new() }];
        d.tap(Key::B);
        assert_eq!(std::mem::take(&mut d.acts), [Act::RemoveMarker(t)]);
        let pin = pos2(d.on_film(t).x, d.win.rect.bottom() - 111.0 + 25.0);
        d.click(pin + vec2(11.0, -9.0), 0.05);
        assert_eq!(std::mem::take(&mut d.acts), [], "the cross is only there with the mouse on the pin");
        d.v.player.as_ref().unwrap().seek(0.0);
        d.hover(pin);
        d.click(pin + vec2(11.0, -9.0), 0.05);
        assert_eq!(std::mem::take(&mut d.acts), [Act::RemoveMarker(t)]);
        drop(d);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn asks_for_what_was_before() {
        let path = crate::player::tests::clip_of("before", 6);
        // Six seconds are here of the sixty there are.
        let mut d = Desk::new(&path, just_now(false, 60.0), 1.0);
        let len = d.v.duration();
        d.v.player.as_ref().unwrap().seek(len);
        assert!(d.v.range.0 >= 0.0);
        d.tap(Key::ArrowLeft);
        assert!(d.acts.is_empty() && d.v.wanted.is_none());
        d.tap(Key::J);
        let acts = std::mem::take(&mut d.acts);
        assert!(!acts.is_empty() && acts.iter().all(|a| *a == Act::Earlier), "{acts:?}");
        assert!((d.v.wanted.unwrap() + 9.0).abs() < 0.1, "{:?}", d.v.wanted);
        // It's there then: it goes on where it was to go.
        let more = crate::player::tests::clip_of("before-all", 30);
        let mut all = Desk::new(&more, just_now(true, 60.0), 1.0);
        let old = std::mem::replace(&mut d.v, View::new(crate::library::single(more.parent().unwrap(), &more).unwrap()));
        let want = old.wanted.unwrap() + 24.0;
        all.v.carry_on(old, 24.0);
        assert!((all.time() - want).abs() < 0.05, "{} {want}", all.time());

        // So does turning the wheel back there, with a part chosen.
        let mut d = Desk::new(&path, just_now(false, 60.0), 1.0);
        d.v.cut_out((1.0, 3.0));
        d.v.tracks[0].muted = true;
        d.v.tracks[1].points = vec![media::VolumePoint { t: 2.0, db: -6.0 }];
        let at = d.on_film(3.0);
        d.wheel(at, 6.0, Modifiers::NONE);
        d.rest(20);
        assert!(d.acts.iter().all(|a| *a == Act::Earlier) && !d.acts.is_empty());
        let old = std::mem::replace(&mut d.v, View::new(crate::library::single(more.parent().unwrap(), &more).unwrap()));
        all.v.stop_cut();
        all.v.carry_on(old, 24.0);
        assert_eq!(all.v.cut, Some((25.0, 27.0)));
        assert!(all.v.tracks[0].muted && all.v.tracks[1].points[0].t == 26.0);
        drop((d, all));
        let _ = (std::fs::remove_file(path), std::fs::remove_file(more));
    }

    #[test]
    fn sets_how_loud_the_tracks_are() {
        let path = crate::player::tests::clip("levels");
        let mut d = Desk::new(&path, None, 1.0);
        d.click_on(tr("Cut"));
        d.rest(20);
        assert_eq!(d.v.tracks.len(), 2, "the mix isn't one of them");
        let mic = d.find(tr("Microphone"));
        let desktop = d.find(tr("Desktop"));
        assert!(desktop.y > mic.y + 20.0);
        // Its line is dragged: down is quieter.
        let lane = mic.y + 10.0;
        let h = 46.0;
        let zero = lane + h / 2.0 - 4.0 - media::fader_pos(0.0) * (h - 8.0);
        let x = d.on_film(1.3).x;
        d.drag(pos2(x, zero), pos2(x, zero + 8.0));
        let g = d.v.tracks[0].gain;
        assert!(g < 0.6 && g > 0.05, "{g}");
        assert_eq!(d.v.tracks[1].gain, 1.0);
        d.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(d.v.tracks[0].gain, 1.0);
        // Twice clicked, a point comes, and goes.
        for n in [1, 0] {
            d.hover(pos2(x, zero));
            for _ in 0..2 {
                d.press(pos2(x, zero), PointerButton::Primary, true, 0.03);
                d.press(pos2(x, zero), PointerButton::Primary, false, 0.03);
            }
            d.frame(vec![], 0.5);
            assert_eq!(d.v.tracks[0].points.len(), n);
        }
        // Mute, by its button and its menu.
        d.click(pos2(d.win.rect.left() + 14.0 + 29.0 + 10.0, desktop.y + 20.0), 0.05);
        assert!(d.v.tracks[1].muted && !d.v.tracks[0].muted);
        d.hover(desktop);
        d.press(desktop, PointerButton::Secondary, true, 0.016);
        d.press(desktop, PointerButton::Secondary, false, 0.016);
        d.rest(2);
        d.click_on(tr("Unmute the track"));
        assert!(!d.v.tracks[1].muted && d.v.menu.is_none());
        // Nothing's kept of it when it's called off.
        d.v.tracks[0].gain = 0.5;
        d.tap(Key::Escape);
        assert!(d.v.cut.is_none() && d.v.tracks[0].gain == 1.0);
        drop(d);
        let _ = std::fs::remove_file(path);
    }

    /// `HASTECLIP_OVERLAY_SHOTS`: a folder for the pictures; `HASTECLIP_OVERLAY_CLIP`: a clip to
    /// show, else a test one.
    #[test]
    #[ignore = "makes pictures to look at"]
    fn pictures() {
        let made = crate::player::tests::clip_of("pictures", 60);
        let path = std::env::var_os("HASTECLIP_OVERLAY_CLIP").map_or(made.clone(), Into::into);
        let settle = |d: &mut Desk| {
            for _ in 0..60 {
                d.rest(1);
                std::thread::sleep(Duration::from_millis(40));
            }
        };
        let mut d = Desk::new(&path, just_now(false, 300.0), 1.2);
        let len = d.v.duration();
        d.v.marks = [(0.2, MarkKind::Kill), (0.31, MarkKind::Kill), (0.62, MarkKind::Marker)].map(|(at, kind)| Mark { t: at * len, kind, label: String::new() }).into();
        d.v.player.as_ref().unwrap().seek(len * 0.62);
        settle(&mut d);
        d.shot("1-now.png");
        let at = d.on_film(len * 0.5);
        d.wheel(at, -8.0, Modifiers::CTRL);
        d.hover(at - vec2(0.0, 40.0));
        d.shot("2-far.png");
        d.v.live = just_now(true, 300.0);
        d.shot("3-nothing-there.png");
        let mut d = Desk::new(&path, just_now(true, len), 1.2);
        d.v.player.as_ref().unwrap().seek(len * 0.5);
        d.v.start_cut();
        d.v.marks = [(0.4, MarkKind::Kill), (0.62, MarkKind::Marker)].map(|(at, kind)| Mark { t: at * len, kind, label: String::new() }).into();
        settle(&mut d);
        d.shot("4-cut.png");
        d.v.tracks[0].muted = true;
        d.v.tracks[1].points = [(0.3, 0.0), (0.42, -18.0), (0.55, -18.0), (0.63, 6.0)].map(|(at, db)| media::VolumePoint { t: at * len, db }).into();
        d.v.mixed();
        let at = d.on_film(len * 0.5);
        d.wheel(at, 2.0, Modifiers::CTRL);
        d.shot("5-levels.png");
        d.v.menu = Some(Menu::Track(1, pos2(700.0, 640.0)));
        d.rest(12);
        d.shot("6-menu.png");
        d.v.menu = None;
        d.v.full = true;
        d.win.full = true;
        d.rest(12);
        d.shot("7-full.png");
        let mut d = Desk::new(&path, None, 1.2);
        settle(&mut d);
        d.shot("8-library.png");
        drop(d);
        let _ = std::fs::remove_file(made);
    }
}
