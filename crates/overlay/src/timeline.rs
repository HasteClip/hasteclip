//! The timeline: a line that's blue where there's a recording and grey where
//! there's none, its times and marks over it, its pictures under it. The
//! wheel moves along it, with Ctrl it zooms. Cutting, the part kept is framed,
//! and every track is there with its level, as in HasteClip's editor: a line
//! to drag, points on it, mute and solo.

use egui::{Align2, Color32, CornerRadius, CursorIcon, Id, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use egui_phosphor::fill;
use media::{SILENT_DB, TrackEdit, VolumePoint, fader_db, fader_pos, from_db, to_db};

use crate::lang::tr;
use crate::library::MarkKind;
use crate::strip::Wave;
use crate::theme::{self, glyph, icon, line, solid, text, text_width, tip};
use crate::view::{Act, Drag, Menu, SHORTEST, View};

const RULER_H: f32 = 38.0;
const LINE_H: f32 = 8.0;
const FILM_H: f32 = 44.0;
/// Under it all: what part of it is shown.
const FOOT_H: f32 = 16.0;
/// Cutting, that's under how long the clip is.
const LENGTH_H: f32 = 18.0;
/// The tracks' names, left of the tracks.
const NAMES_W: f32 = 148.0;
const LANE_GAP: f32 = 4.0;
/// The ends of what's cut out are this wide, outside it.
const HANDLE: f32 = 7.0;

/// The tracks' lanes: how high one is, and how much of each there is (one
/// with nothing on it folds away).
struct Lanes {
    h: f32,
    there: Vec<f32>,
}

impl Lanes {
    fn height(&self) -> f32 {
        self.there.iter().map(|f| (self.h + LANE_GAP) * f).sum()
    }
}

fn level_y(lane: Rect, db: f32) -> f32 {
    lane.bottom() - 4.0 - fader_pos(db) * (lane.height() - 8.0)
}

fn moved(db: f32, by: f32) -> f32 {
    fader_db(fader_pos(db) + by)
}

/// "+3.0 дБ", "−12.5 дБ", "−∞ дБ".
fn db_text(db: f32) -> String {
    let unit = tr("dB");
    let sign = if db > 0.049 { "+" } else if db < -0.049 { "−" } else { "" };
    if db <= SILENT_DB { format!("−∞ {unit}") } else { format!("{sign}{:.1} {unit}", db.abs()) }
}

/// HasteClip's names for its own tracks; an app's track has the app's.
fn track_name(label: &str) -> String {
    match label {
        "Microphone" => tr("Microphone").into(),
        "Desktop" => tr("Desktop").into(),
        "Game" => tr("Game").into(),
        l => l.strip_prefix("Track ").map_or(l.to_owned(), |n| format!("{} {n}", tr("Track"))),
    }
}

fn track_icon(label: &str) -> &'static str {
    let n = label.to_lowercase();
    match () {
        _ if n.contains("mic") => icon::MICROPHONE,
        _ if n.contains("discord") => icon::DISCORD_LOGO,
        _ if n.contains("desktop") || n.contains("game") || n.contains("system") => icon::SPEAKER_HIFI,
        _ => icon::WAVEFORM,
    }
}

/// HasteClip's names for kills, in the overlay's language.
fn kill_name(label: &str) -> String {
    match label {
        "" | "Kill" => tr("Kill").into(),
        "Headshot" => tr("Headshot").into(),
        other => other.into(),
    }
}

fn level_is_unset(t: &TrackEdit) -> bool {
    t.points.is_empty() && (t.gain - 1.0).abs() < 0.005
}

/// A track's level: faint till it's set, then clear, with its points.
fn draw_level(p: &Painter, lane: Rect, t: &TrackEdit, (from, to): (f64, f64), x: impl Fn(f64) -> f32, lit: Option<Drag>, i: usize) {
    let ink = if t.muted { theme::TEXT3 } else { theme::AMBER };
    let hot = lit == Some(Drag::Line(i));
    let mut pts = vec![pos2(x(from), level_y(lane, t.db_at(from)))];
    pts.extend(t.points.iter().map(|q| pos2(x(q.t), level_y(lane, q.db))));
    pts.push(pos2(x(to), level_y(lane, t.db_at(to))));
    // (Zoomed in, points before what's shown make it go back: the clip hides it.)
    pts.sort_by(|a, b| a.x.total_cmp(&b.x));
    let unset = level_is_unset(t);
    if !unset || hot {
        p.add(Shape::line(pts.clone(), Stroke::new(4.5, Color32::from_black_alpha(170))));
    }
    p.add(Shape::line(pts, Stroke::new(if hot { 2.0 } else { 1.5 }, ink.gamma_multiply(if hot { 1.0 } else if unset { 0.4 } else { 0.9 }))));
    for (k, q) in t.points.iter().enumerate() {
        let c = pos2(x(q.t), level_y(lane, q.db));
        let d = if lit == Some(Drag::Point(i, k)) { 6.5 } else { 4.5 };
        p.add(Shape::convex_polygon(vec![c - vec2(0.0, d), c + vec2(d, 0.0), c + vec2(0.0, d), c - vec2(d, 0.0)], ink, Stroke::new(1.5, Color32::from_black_alpha(200))));
    }
}

/// A small dark label by the mouse.
fn readout(p: &Painter, at: Pos2, s: &str) {
    let w = text_width(p, s, theme::medium(11.5));
    let r = Rect::from_min_size(at + vec2(10.0, -26.0), vec2(w + 12.0, 19.0));
    p.rect_filled(r, 4, Color32::from_black_alpha(210));
    text(p, r.center(), Align2::CENTER_CENTER, s, theme::medium(11.5), Color32::WHITE);
}

impl View {
    fn lanes(&self, ui: &Ui, room: f32) -> Lanes {
        if self.cut.is_none() {
            return Lanes { h: 0.0, there: Vec::new() };
        }
        let pcm = self.player.as_ref().and_then(|p| p.tracks());
        let there: Vec<f32> = (0..self.tracks.len())
            .map(|i| {
                let silent = pcm.and_then(|p| p.tracks().get(i)).is_some_and(|t| t.is_silent());
                ui.ctx().animate_value_with_time(Id::new(("lane", &self.item.path, i)), if silent { 0.0 } else { 1.0 }, 0.25)
            })
            .collect();
        let n: f32 = there.iter().sum::<f32>().max(1.0);
        Lanes { h: (room * 0.36 / n - LANE_GAP).clamp(26.0, 46.0), there }
    }

    pub(crate) fn timeline_height(&self, ui: &Ui, room: f32) -> f32 {
        let lanes = self.lanes(ui, room);
        RULER_H + LINE_H + 5.0 + FILM_H + FOOT_H + if self.cut.is_some() { lanes.height() + LANE_GAP + LENGTH_H } else { 0.0 }
    }

    pub(crate) fn timeline(&mut self, ui: &mut Ui, r: Rect, acts: &mut Vec<Act>) {
        let Some(player) = &self.player else { return };
        let (info, playing) = (player.info.clone(), player.playing());
        let (d, frame) = (info.duration, info.frame_duration());
        let cutting = self.cut.is_some();
        if cutting && self.waves.is_empty()
            && let Some(pcm) = player.tracks() {
                self.waves = (0..pcm.len()).map(|i| Wave::new(ui.ctx(), pcm, i, d)).collect();
            }
        // (The room it was given back from its height.)
        let lanes = {
            let mut l = self.lanes(ui, 0.0);
            let n: f32 = l.there.iter().sum::<f32>().max(1.0);
            l.h = ((r.height() - RULER_H - LINE_H - 5.0 - FILM_H - FOOT_H - LANE_GAP - LENGTH_H) / n - LANE_GAP).max(0.0);
            l
        };
        let ruler = Rect::from_min_max(pos2(r.left() + if cutting { NAMES_W } else { 18.0 }, r.top()), pos2(r.right() - 18.0, r.top() + RULER_H));
        let track = Rect::from_min_size(ruler.left_bottom(), vec2(ruler.width(), LINE_H));
        let film = Rect::from_min_size(track.left_bottom() + vec2(0.0, 5.0), vec2(ruler.width(), FILM_H));
        let mut y = film.bottom() + LANE_GAP;
        let rects: Vec<Rect> = lanes
            .there
            .iter()
            .map(|f| {
                let lane = Rect::from_min_size(pos2(film.left(), y), vec2(film.width(), lanes.h * f));
                y += (lanes.h + LANE_GAP) * f;
                lane
            })
            .collect();
        let body = Rect::from_min_max(film.min, pos2(film.right(), if cutting { y - LANE_GAP } else { film.bottom() }));

        // The wheel moves along it; with Ctrl, it's nearer or farther.
        let wheel = ui.interact(r, ui.id().with("wheel"), Sense::hover());
        let time = ui.input(|i| i.time);
        if wheel.contains_pointer() && self.menu.is_none() {
            let (scroll, zoom, at) = ui.input(|i| (i.smooth_scroll_delta(), i.zoom_delta() as f64, i.pointer.hover_pos()));
            let (a, b) = self.range;
            let share = at.map_or(0.5, |p| ((p.x - film.left()) / film.width()).clamp(0.0, 1.0)) as f64;
            let by = (scroll.x + scroll.y) as f64;
            if zoom != 1.0 {
                self.zoom((b - a) / zoom.powf(1.4), a + share * (b - a));
                self.wheeled = time;
            } else if by != 0.0 && self.drag.is_none() {
                if b - a < d - self.earliest() - frame {
                    self.look_at(a - by * 2.0 / film.width() as f64 * (b - a), b - a);
                } else {
                    // It's all in view: the playhead moves, a second a notch.
                    self.head_for(self.now() - by / 50.0);
                }
                self.wheeled = time;
            }
        }
        let now = self.now();
        // Zoomed in and playing, it turns the page to keep up.
        if playing && self.drag.is_none() && !(self.range.0..=self.range.1).contains(&now) {
            self.look_at(now, self.range.1 - self.range.0);
        }
        // (What's kept moves on: its beginning goes.)
        self.look_at(self.range.0, self.range.1 - self.range.0);
        let (a, b) = self.range;
        let earliest = self.earliest();
        let x = move |t: f64| film.left() + ((t - a) / (b - a)) as f32 * film.width();
        let raw = move |x: f32| a + ((x - film.left()) / film.width()) as f64 * (b - a);
        let t_at = move |x: f32| raw(x).clamp(earliest, d);
        let per_s = film.width() as f64 / (b - a);
        // What's before the start is brought once it's come into view.
        if let Some(l) = self.live.filter(|l| !l.all && !l.coming && self.drag.is_none() && a < -0.12 * (b - a)) {
            let _ = l;
            if time - self.wheeled > 0.3 {
                acts.push(Act::Earlier);
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(310));
            }
        }

        let p = ui.painter().clone();
        let inside = p.with_clip_rect(Rect::from_min_max(pos2(film.left(), r.top()), pos2(film.right(), r.bottom())));
        // The ends stand out a little.
        let whole = p.with_clip_rect(Rect::from_min_max(pos2(film.left() - HANDLE - 1.0, r.top()), pos2(film.right() + HANDLE + 1.0, r.bottom())));
        self.times(&p, ruler, (a, b), x);

        // The line: grey, and blue where there's something.
        inside.rect_filled(track, 4, theme::NONE);
        let there = Rect::from_x_y_ranges(x(0.0)..=x(d), track.y_range());
        let kept = self.live.filter(|l| !l.all).map(|_| Rect::from_x_y_ranges(x(earliest)..=x(0.0), track.y_range()));
        let quiet = if cutting { 0.45 } else { 1.0 };
        if let Some(k) = kept {
            inside.rect_filled(k, 0, theme::mix(theme::NONE, theme::BLUE, 0.55 * quiet));
        }
        inside.rect_filled(there, 0, theme::mix(theme::NONE, theme::BLUE, quiet));
        if let Some((s, e)) = self.cut {
            inside.rect_filled(Rect::from_x_y_ranges(x(s)..=x(e), track.y_range()), 0, theme::BLUE);
        }

        p.rect_filled(film, 4, theme::WELL);
        if let Some(f) = &self.film {
            f.paint(&inside, film, a / d, b / d);
        }
        let before = Rect::from_x_y_ranges(x(earliest).max(film.left())..=x(0.0).min(film.right()), film.y_range());
        if before.width() > 0.0 {
            let says = match self.live {
                Some(l) if l.coming => tr("On its way…"),
                Some(l) if l.all => tr("Nothing recorded"),
                _ => tr("There's more: click to see it"),
            };
            if text_width(&p, says, theme::font(12.0)) + 16.0 < before.width() {
                text(&inside, before.center(), Align2::CENTER_CENTER, says, theme::font(12.0), theme::TEXT3);
            }
        }

        // The mouse: what it's over, or has hold of.
        let area = ui.interact(Rect::from_min_max(pos2(film.left() - 12.0, r.top()), pos2(r.right(), r.bottom() - 10.0)), ui.id().with("timeline"), Sense::click_and_drag());
        let on_lane = |pos: Pos2| rects.iter().position(|l| l.height() > 20.0 && l.contains(pos));
        let grab = |v: &Self, pos: Pos2| -> Option<Drag> {
            let (s, e) = v.cut?;
            let held = |out: f32| (-3.0..=HANDLE + 5.0).contains(&out);
            if (film.top() - 6.0..=body.bottom() + 6.0).contains(&pos.y) {
                if held(pos.x - x(e)) {
                    return Some(Drag::End);
                }
                if held(x(s) - pos.x) {
                    return Some(Drag::Start);
                }
            }
            let t = raw(pos.x);
            if pos.y > body.bottom() || ui.input(|i| i.modifiers.shift) && on_lane(pos).is_none() {
                return (s..=e).contains(&t).then_some(Drag::Selection(t - s));
            }
            let i = on_lane(pos)?;
            let level = v.tracks.get(i)?;
            let near = |q: &VolumePoint| pos.distance(pos2(x(q.t), level_y(rects[i], q.db)));
            if let Some((k, _)) = level.points.iter().enumerate().filter(|(_, q)| near(q) < 8.0).min_by(|a, b| near(a.1).total_cmp(&near(b.1))) {
                return Some(Drag::Point(i, k));
            }
            ((pos.y - level_y(rects[i], level.db_at(t))).abs() < 5.0).then_some(Drag::Line(i))
        };
        let over = area.hover_pos().filter(|_| self.drag.is_none()).and_then(|pos| grab(self, pos));
        if let Some(c) = match self.drag.or(over) {
            Some(Drag::Start | Drag::End) => Some(CursorIcon::ResizeHorizontal),
            Some(Drag::Line(_)) => Some(CursorIcon::ResizeVertical),
            Some(Drag::Point(..) | Drag::Selection(_)) => Some(if self.drag.is_some() { CursorIcon::Grabbing } else { CursorIcon::Grab }),
            _ => None,
        } {
            ui.ctx().set_cursor_icon(c);
        }
        let mut say: Option<(Pos2, String)> = None;
        if let Some(pos) = area.hover_pos().filter(|_| self.drag.is_none() && self.menu.is_none()) {
            match (over, on_lane(pos)) {
                (Some(Drag::Point(i, k)), _) => say = self.tracks[i].points.get(k).map(|q| (pos, db_text(q.db))),
                (Some(Drag::Line(i)), _) => say = Some((pos, db_text(self.tracks[i].db_at(t_at(pos.x))))),
                (None, None) if pos.y < body.bottom() => say = Some((pos2(pos.x - 28.0, r.top() + 24.0), self.told(t_at(pos.x)))),
                _ => {}
            }
        }

        let started = area.drag_started();
        if started || area.clicked() {
            let pos = ui.input(|i| i.pointer.press_origin()).or(area.interact_pointer_pos()).unwrap_or(film.min);
            let got = grab(self, pos).filter(|g| started || !matches!(g, Drag::Line(_) | Drag::Point(..) | Drag::Selection(_)));
            self.drag = Some(got.unwrap_or(Drag::Playhead { was_playing: playing }));
            self.held = Some(self.was());
            self.pulled = Vec2::ZERO;
        }
        if let (Some(drag), Some(pos)) = (self.drag, area.interact_pointer_pos().filter(|_| area.dragged() || area.clicked())) {
            // Past an end of what's shown, it moves along.
            let past = (pos.x - film.right()).max(0.0) + (pos.x - film.left()).min(0.0);
            if past != 0.0 && area.dragged() && !matches!(drag, Drag::Line(_) | Drag::Point(..)) {
                self.look_at(a + past as f64 / film.width() as f64 * (b - a) * 0.1, b - a);
                ui.ctx().request_repaint();
            }
            // Shift: finer.
            let fine = if ui.input(|i| i.modifiers.shift) { 0.2 } else { 1.0 };
            let by = if started { ui.input(|i| i.pointer.press_origin()).map_or(Vec2::ZERO, |o| pos - o) } else { area.drag_delta() };
            self.pulled += by * fine;
            let t = t_at(pos.x);
            let before = self.held.clone().unwrap_or_else(|| self.was());
            let pause = |v: &Self, t: f64| {
                if let Some(p) = &v.player {
                    p.pause();
                    p.seek(t);
                }
            };
            match (drag, self.cut) {
                (Drag::Playhead { .. }, _) => {
                    if playing && area.dragged() {
                        pause(self, t);
                    }
                    self.head_for(t);
                }
                (Drag::Start, Some((_, e))) => {
                    let s = info.snap(t.min(e - SHORTEST).max(0.0));
                    self.cut = Some((s, e));
                    pause(self, s);
                }
                (Drag::End, Some((s, _))) => {
                    let e = t.max(s + SHORTEST).min(d);
                    self.cut = Some((s, e));
                    pause(self, e);
                }
                (Drag::Selection(held), Some((s, e))) => {
                    let from = info.snap((raw(pos.x) - held).clamp(0.0, d - (e - s)));
                    self.cut = Some((from, from + e - s));
                    pause(self, from);
                }
                (Drag::Line(i), _) => {
                    let up = -self.pulled.y / (rects[i].height() - 8.0);
                    let (track, was) = (&mut self.tracks[i], &before.tracks[i]);
                    if was.points.is_empty() {
                        let db = moved(to_db(was.gain), up);
                        // It holds on to 0 a little.
                        track.gain = if (level_y(rects[i], db) - level_y(rects[i], 0.0)).abs() < 1.2 * fine { 1.0 } else { from_db(db) };
                    } else {
                        for (q, from) in track.points.iter_mut().zip(&was.points) {
                            q.db = moved(from.db, up);
                        }
                    }
                    say = Some((pos, db_text(track.db_at(t))));
                    self.mixed();
                }
                (Drag::Point(i, k), _) => {
                    let track = &mut self.tracks[i];
                    if let Some(from) = before.tracks[i].points.get(k).filter(|_| k < track.points.len()) {
                        let lo = k.checked_sub(1).map_or(0.0, |j| track.points[j].t + frame);
                        let hi = track.points.get(k + 1).map_or(d, |q| q.t - frame).max(lo);
                        let db = moved(from.db, -self.pulled.y / (rects[i].height() - 8.0));
                        let db = if (level_y(rects[i], db) - level_y(rects[i], 0.0)).abs() < 1.2 * fine { 0.0 } else { db };
                        track.points[k] = VolumePoint { t: info.snap(from.t + self.pulled.x as f64 / per_s).clamp(lo, hi), db };
                        say = Some((pos, db_text(db)));
                    }
                    self.mixed();
                }
                _ => {}
            }
        }
        if area.drag_stopped() || area.clicked() {
            let drag = self.drag.take();
            if let Some(was) = self.held.take() {
                self.changed(was);
            }
            let short = drag == Some(Drag::Start) && area.interact_pointer_pos().is_some_and(|p| t_at(p.x) < 0.0) && self.live.is_some_and(|l| !l.all);
            if self.wanted.is_some() || short {
                acts.push(Act::Earlier);
            } else if let (Some(Drag::Playhead { was_playing: true }), Some(p)) = (drag, &self.player)
                && !p.playing() {
                    p.play();
                }
        }
        if let Some((i, pos)) = area.interact_pointer_pos().and_then(|pos| Some((on_lane(pos)?, pos))).filter(|_| cutting) {
            if area.double_clicked() {
                // A point where there's none; one that's there goes.
                let was = self.was();
                let hit = grab(self, pos);
                let track = &mut self.tracks[i];
                if let Some(Drag::Point(_, k)) = hit {
                    remove_point(track, k);
                } else {
                    let t = info.snap(t_at(pos.x).max(0.0));
                    let db = track.db_at(t);
                    if !track.points.iter().any(|q| (q.t - t).abs() < frame / 2.0) {
                        track.gain = 1.0;
                        track.points.insert(track.points.partition_point(|q| q.t < t), VolumePoint { t, db });
                    }
                }
                self.changed(was);
            } else if area.secondary_clicked() {
                self.menu = Some(match grab(self, pos) {
                    Some(Drag::Point(i, k)) => Menu::Point(i, k, pos),
                    _ => Menu::Track(i, pos),
                });
            }
        }
        // Playing what's being cut stops at its end.
        if let (Some((s, e)), true, None, Some(p)) = (self.cut, playing, self.drag, &self.player)
            && now >= e && now < e + 0.25 && now > s {
                p.pause();
                p.seek(e);
            }

        // The tracks, as they'll sound.
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        self.meters.resize(self.tracks.len(), 0.0);
        for (i, lane) in rects.iter().enumerate().filter(|(_, l)| l.height() > 1.0) {
            let lp = inside.with_clip_rect(lane.intersect(inside.clip_rect()));
            p.rect_filled(*lane, 4, theme::WELL);
            let heard = !self.tracks[i].muted && self.solo.is_none_or(|s| s == i);
            if let Some(w) = self.waves.get(i) {
                let t = &self.tracks[i];
                // Muted, its shape still shows, dim.
                let loud = TrackEdit { muted: false, ..t.clone() };
                w.paint(&lp, *lane, a / d, b / d, theme::WAVE.gamma_multiply(if heard { 1.0 } else { 0.3 }), |s| loud.gain_at(s * d));
            }
        }
        if let Some((s, e)) = self.cut {
            let (xs, xe) = (x(s), x(e));
            for gone in [Rect::from_x_y_ranges(film.left()..=xs.min(film.right()), body.y_range()), Rect::from_x_y_ranges(xe.max(film.left())..=film.right(), body.y_range())] {
                if gone.is_positive() {
                    p.rect_filled(gone, 0, theme::DIM);
                }
            }
        }
        let lit = self.drag.or(over);
        for (i, lane) in rects.iter().enumerate().filter(|(_, l)| l.height() > 20.0) {
            draw_level(&inside.with_clip_rect(lane.expand2(vec2(0.0, 2.0)).intersect(inside.clip_rect())), *lane, &self.tracks[i], (a, b), x, lit, i);
        }
        if let Some((s, e)) = self.cut {
            let (xs, xe) = (x(s), x(e));
            // A white frame, thick at its ends: those are taken hold of.
            let frame = Rect::from_min_max(pos2(xs - HANDLE, body.top() - 2.0), pos2(xe + HANDLE, body.bottom() + 2.0));
            whole.rect_stroke(frame, 4, Stroke::new(2.0, theme::PRIMARY), StrokeKind::Inside);
            for (l, left) in [(xs - HANDLE, true), (xe, false)] {
                let round = if left { CornerRadius { nw: 4, sw: 4, ne: 0, se: 0 } } else { CornerRadius { nw: 0, sw: 0, ne: 4, se: 4 } };
                whole.rect_filled(Rect::from_min_size(pos2(l, frame.top()), vec2(HANDLE, frame.height())), round, theme::PRIMARY);
                whole.vline(l + HANDLE / 2.0, frame.center().y - 7.0..=frame.center().y + 7.0, Stroke::new(1.5, theme::PRIMARY_FG.gamma_multiply(0.6)));
            }
            let length = theme::fine_clock(e - s);
            let w = text_width(&p, &length, theme::medium(12.5)) / 2.0;
            text(&p, pos2(((xs + xe) / 2.0).clamp(film.left() + w, film.right() - w), body.bottom() + 12.0), Align2::CENTER_CENTER, length, theme::medium(12.5), theme::TEXT);
        }

        self.pins(ui, ruler, x, acts);
        let px = x(now);
        if (film.left() - 1.0..=film.right() + 1.0).contains(&px) {
            // Near enough to tell frames apart, this one's marked.
            let wide = (frame * per_s) as f32;
            if wide >= 3.0 {
                let from = x(info.snap(now));
                inside.rect_filled(Rect::from_x_y_ranges(from..=from + wide, body.y_range()), 0, Color32::from_white_alpha(26));
            }
            // A line with a tab on top, both on whole pixels.
            let stroke = Stroke::new(2.0, Color32::WHITE);
            let mut px = px;
            stroke.round_center_to_pixel(p.pixels_per_point(), &mut px);
            let t = track.top();
            // Dark round it, to stand out from bright pictures.
            p.vline(px, t..=body.bottom(), Stroke::new(4.0, Color32::from_black_alpha(150)));
            p.vline(px, t..=body.bottom(), stroke);
            p.add(Shape::convex_polygon(vec![pos2(px - 6.0, t - 6.0), pos2(px + 6.0, t - 6.0), pos2(px + 6.0, t - 0.5), pos2(px, t + 4.0), pos2(px - 6.0, t - 0.5)], Color32::WHITE, Stroke::new(1.0, Color32::from_black_alpha(150))));
        }
        if cutting {
            glyph(&p, pos2(r.left() + 27.0, film.center().y), icon::FILM_STRIP, 16.0, theme::TEXT3);
            text(&p, pos2(r.left() + 43.0, film.center().y), Align2::LEFT_CENTER, tr("Video"), theme::medium(13.0), theme::TEXT);
            let names: Vec<String> = info.source_tracks().iter().map(|a| a.label()).collect();
            for (i, lane) in rects.iter().enumerate().filter(|(_, l)| l.height() > 20.0) {
                let head = Rect::from_min_max(pos2(r.left() + 14.0, lane.top()), pos2(film.left() - 14.0, lane.bottom()));
                self.track_head(ui, head, i, names.get(i).map_or("", |s| s), dt);
            }
            self.track_menus(ui);
        }

        // What part of it is shown: dragged along when zoomed in.
        let (lo, all) = (earliest, d - earliest);
        if b - a < all - 1e-6 {
            let foot = Rect::from_min_max(pos2(film.left(), r.bottom() - 8.0), pos2(film.right(), r.bottom() - 4.0));
            let at = |t: f64| foot.left() + ((t - lo) / all) as f32 * foot.width();
            let s = ui.interact(foot.expand2(vec2(0.0, 4.0)), ui.id().with("scroll"), Sense::click_and_drag());
            p.rect_filled(foot, 2, theme::LINE);
            p.rect_filled(Rect::from_x_y_ranges(at(a)..=at(b).max(at(a) + 6.0), foot.y_range()), 2, if s.hovered() || s.dragged() { theme::TEXT3 } else { theme::SEG_ON });
            if s.dragged() {
                self.look_at(a + (s.drag_delta().x / foot.width()) as f64 * all, b - a);
                self.wheeled = time;
            }
        }
        if let Some((at, s)) = say {
            let top = p.with_clip_rect(ui.ctx().content_rect());
            readout(&top, at, &s);
        }
    }

    /// The times over the line: a step that leaves room between them.
    fn times(&self, p: &Painter, ruler: Rect, (a, b): (f64, f64), x: impl Fn(f64) -> f32) {
        let step = [0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0].into_iter().find(|s| s / (b - a) * ruler.width() as f64 >= 74.0).unwrap_or(3600.0);
        let small = step / if step >= 1.0 { 5.0 } else { 2.0 };
        // What just happened is told back from now.
        let back = self.live.is_some();
        let zero = if back { self.duration() } else { 0.0 };
        for i in ((a - zero) / small).ceil() as i64..=((b - zero) / small).floor() as i64 {
            let far = i as f64 * small;
            let at = x(zero + far);
            let long = (far / step - (far / step).round()).abs() < 1e-6;
            p.vline(at, ruler.bottom() - if long { 10.0 } else { 7.0 }..=ruler.bottom() - 4.0, Stroke::new(1.0, if long { theme::TEXT3.gamma_multiply(0.6) } else { theme::LINE2 }));
            if !long {
                continue;
            }
            let is_now = back && i == 0;
            let label = match far.abs() {
                _ if is_now => tr("now").to_owned(),
                s => format!("{}{}", if back { "−" } else { "" }, if step < 1.0 { theme::fine_clock(s) } else { theme::clock(s) }),
            };
            let w = text_width(p, &label, theme::font(11.0));
            // Now's at the very end.
            let from = if is_now { at - w - 4.0 } else { at + 4.0 };
            let free = ruler.right() - if back && !is_now && b > zero - 1e-6 { text_width(p, tr("now"), theme::font(11.0)) + 12.0 } else { -10.0 };
            if from + w <= free {
                text(p, pos2(from, ruler.top() + 6.0), Align2::LEFT_CENTER, label, theme::font(11.0), if is_now { theme::TEXT } else { theme::TEXT3 });
            }
        }
    }

    /// Kills and markers, over the line. A marker has a cross to remove it.
    fn pins(&mut self, ui: &Ui, ruler: Rect, x: impl Fn(f64) -> f32, acts: &mut Vec<Act>) {
        let p = ui.painter();
        let mut go = None;
        for m in &self.marks {
            let mx = x(m.t);
            if !(ruler.left() - 1.0..=ruler.right() + 1.0).contains(&mx) {
                continue;
            }
            let at = pos2(mx, ruler.bottom() - 13.0);
            let id = ui.id().with(("mark", (m.t * 1000.0) as i64, m.kind == MarkKind::Kill));
            let resp = ui.interact(Rect::from_center_size(at, Vec2::splat(20.0)), id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            let cross = at + vec2(11.0, -9.0);
            // (Asked about where it was, so it's still there with the mouse on it.)
            let near = ui.input(|i| i.pointer.hover_pos()).is_some_and(|q| q.distance(at) < 11.0 || q.distance(cross) < 9.0 && ui.data(|d| d.get_temp(id).unwrap_or(false)));
            ui.data_mut(|d| d.insert_temp(id, near));
            let lit = ui.ctx().animate_bool_with_time(id, near, 0.12);
            let r = 9.5 * (1.0 + 0.12 * lit);
            p.circle_filled(at, r + 2.0, Color32::from_rgb(0x17, 0x18, 0x1b));
            let hint = match m.kind {
                MarkKind::Kill => {
                    p.circle_filled(at, r, theme::TEXT);
                    glyph(p, at, icon::CROSSHAIR_SIMPLE, 11.5, theme::PRIMARY_FG);
                    kill_name(&m.label)
                }
                MarkKind::Marker => {
                    p.circle_filled(at, r, theme::WARN);
                    solid(p, at, fill::BOOKMARK_SIMPLE, 11.0, Color32::from_rgb(42, 30, 6), 0.0);
                    tr("Marker").to_owned()
                }
            };
            let resp = tip(resp, &format!("{}  {hint}", self.told(m.t)));
            if resp.clicked() {
                go = Some(m.t);
            }
            if m.kind == MarkKind::Marker {
                let mut gone = resp.secondary_clicked();
                if near {
                    let c = ui.interact(Rect::from_center_size(cross, Vec2::splat(15.0)), id.with("x"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    p.circle_filled(cross, 7.5, if c.hovered() { theme::REC } else { theme::CONTROL_H });
                    p.circle_stroke(cross, 7.5, Stroke::new(1.0, Color32::from_black_alpha(160)));
                    glyph(p, cross, icon::X, 9.0, Color32::WHITE);
                    gone |= tip(c, tr("Remove the marker")).clicked();
                }
                if gone {
                    acts.push(Act::RemoveMarker(m.t));
                }
            }
        }
        if let Some(t) = go {
            self.go(t, acts);
        }
    }

    /// A track's name, its level, mute and solo, and how loud it is now.
    fn track_head(&mut self, ui: &Ui, r: Rect, i: usize, label: &str, dt: f32) {
        let p = ui.painter().clone();
        let whole = ui.interact(r, ui.id().with(("track", i)), Sense::click());
        if whole.secondary_clicked() {
            self.menu = Some(Menu::Track(i, whole.interact_pointer_pos().unwrap_or(r.min)));
        }
        let level = &self.tracks[i];
        let muted = level.muted;
        let heard = !muted && self.solo.is_none_or(|s| s == i);
        let two = r.height() >= 36.0;
        let y = if two { r.center().y - 10.0 } else { r.center().y };
        glyph(&p, pos2(r.left() + 13.0, y), track_icon(label), 16.0, theme::TEXT3);
        line(&p, pos2(r.left() + 29.0, y), r.width() - if two { 36.0 } else { 84.0 }, &track_name(label), theme::medium(12.5), if heard { theme::TEXT } else { theme::TEXT3 });
        let (y, left) = if two { (r.center().y + 10.0, r.left() + 29.0) } else { (y, r.right() - 52.0) };
        if two {
            let s = match level.points.len() {
                _ if muted => tr("muted").to_owned(),
                0 => db_text(to_db(level.gain)),
                n => format!("{} {n}", tr("points:")),
            };
            text(&p, pos2(left + 47.0, y), Align2::LEFT_CENTER, s, theme::font(11.0), theme::TEXT3);
        }
        let small = |x: f32, name: &str, on: bool, fill: Color32, hint: &str| {
            let at = Rect::from_center_size(pos2(x + 10.0, y), vec2(20.0, 17.0));
            let (hit, lit) = theme::hit(ui, at, (name, i), true);
            p.rect_filled(at, 4, if on { fill } else { theme::mix(theme::CONTROL, theme::CONTROL_H, lit) });
            text(&p, at.center(), Align2::CENTER_CENTER, name, theme::bold(10.5), if on { theme::PRIMARY_FG } else { theme::TEXT2 });
            tip(hit, hint).clicked()
        };
        let mute = small(left, "M", muted, theme::WARN, if muted { tr("Unmute the track") } else { tr("Mute the track") });
        let solo = small(left + 22.0, "S", self.solo == Some(i), theme::TEXT, tr("Hear only this one (the clip's not changed)"));
        if mute {
            self.mute(i);
        }
        if solo {
            self.solo = if self.solo == Some(i) { None } else { Some(i) };
            self.mixed();
        }
        // How loud it is: down to −60 dB.
        let peak = self.player.as_ref().map_or(0.0, |p| p.peak(i));
        let to = ((to_db(peak) + 60.0) / 60.0).clamp(0.0, 1.0);
        let m = &mut self.meters[i];
        *m = to.max(*m - dt * 1.4).max(0.0);
        let bar = Rect::from_min_max(pos2(r.right() - 1.0, r.top() + 5.0), pos2(r.right() + 2.0, r.bottom() - 5.0));
        p.rect_filled(bar, 2, theme::LINE);
        if *m > 0.0 {
            let ink = if *m > 0.95 { theme::REC } else if *m > 0.8 { theme::WARN } else { theme::LIVE };
            p.rect_filled(Rect::from_min_max(pos2(bar.left(), bar.bottom() - bar.height() * *m), bar.max), 2, ink);
            ui.ctx().request_repaint();
        }
    }

    fn mute(&mut self, i: usize) {
        let was = self.was();
        self.tracks[i].muted = !self.tracks[i].muted;
        self.changed(was);
    }

    fn track_menus(&mut self, ui: &Ui) {
        match self.menu {
            Some(Menu::Track(i, at)) if i < self.tracks.len() => {
                let t = &self.tracks[i];
                let mut rows = vec![
                    (icon::ARROW_COUNTER_CLOCKWISE, tr("Reset to 0 dB")),
                    if t.muted { (icon::SPEAKER_HIGH, tr("Unmute the track")) } else { (icon::SPEAKER_X, tr("Mute the track")) },
                    (icon::HEADPHONES, if self.solo == Some(i) { tr("Hear every track") } else { tr("Hear only this one") }),
                ];
                if !t.points.is_empty() {
                    rows.push((icon::X_CIRCLE, tr("Remove the points")));
                }
                let Some(row) = self.popup(ui, at, Rect::NOTHING, &rows) else { return };
                let was = self.was();
                let now = self.now();
                let t = &mut self.tracks[i];
                match row {
                    0 => (t.gain, t.points) = (1.0, Vec::new()),
                    1 => t.muted = !t.muted,
                    2 => self.solo = if self.solo == Some(i) { None } else { Some(i) },
                    // As loud as it is where the playhead's at.
                    _ => (t.gain, t.points) = (from_db(t.db_at(now)), Vec::new()),
                }
                self.changed(was);
            }
            Some(Menu::Point(i, k, at)) if self.tracks.get(i).is_some_and(|t| k < t.points.len()) => {
                let rows = [(icon::ARROW_COUNTER_CLOCKWISE, tr("Set to 0 dB")), (icon::TRASH, tr("Remove the point"))];
                let Some(row) = self.popup(ui, at, Rect::NOTHING, &rows) else { return };
                let was = self.was();
                if row == 0 {
                    self.tracks[i].points[k].db = 0.0;
                } else {
                    remove_point(&mut self.tracks[i], k);
                }
                self.changed(was);
            }
            Some(Menu::Track(..) | Menu::Point(..)) => self.menu = None,
            _ => {}
        }
    }
}

/// The last point leaves its level to all of the track.
fn remove_point(t: &mut TrackEdit, k: usize) {
    let gone = t.points.remove(k);
    if t.points.is_empty() {
        t.gain = from_db(gone.db);
    }
}
