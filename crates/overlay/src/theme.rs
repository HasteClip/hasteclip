//! The look: HasteClip's own colours, type and controls (its dark theme),
//! on panels the game shows through, and the few widgets everything's made of.
//!
//! As in HasteClip a colour means one thing: green clips, red records or
//! deletes, amber wants attention, purple streams. What's clicked is grey,
//! and the main action near-white.

use egui::epaint::{Mesh, RectShape};
use egui::{Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Id, Painter, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
pub use egui_phosphor::regular as icon;

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const fn ca(hex: u32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied_const((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, alpha)
}

/// Over the whole game while the overlay's open.
pub const VEIL: Color32 = Color32::from_black_alpha(72);
/// A window, and the bar: the game's seen through it.
pub const GLASS: Color32 = ca(0x101114, 222);
/// What opens over those, and has to be read there.
pub const POP: Color32 = ca(0x1a1b1f, 244);
pub const CONTROL: Color32 = ca(0x28292e, 230);
pub const CONTROL_H: Color32 = c(0x35363d);
/// The chosen one of a few.
pub const SEG_ON: Color32 = c(0x43444c);
/// Under the mouse, or chosen, in a list.
pub const SEL: Color32 = ca(0xffffff, 22);
pub const LINE: Color32 = ca(0xffffff, 18);
pub const LINE2: Color32 = ca(0xffffff, 34);
pub const TEXT: Color32 = c(0xececee);
pub const TEXT2: Color32 = c(0xb4b6bd);
/// Lighter than HasteClip's: it's read over a game.
pub const TEXT3: Color32 = c(0x92959d);
pub const PRIMARY: Color32 = c(0xf2f2f3);
pub const PRIMARY_FG: Color32 = c(0x141518);
pub const LIVE: Color32 = c(0x3dd68c);
pub const REC: Color32 = c(0xff5050);
pub const STREAM: Color32 = c(0xa970ff);
pub const WARN: Color32 = c(0xf2b544);
pub const WELL: Color32 = ca(0x000000, 92);
pub const STAGE: Color32 = c(0x0a0a0b);
/// Over what isn't kept of a clip.
pub const DIM: Color32 = ca(0x0a0a0c, 158);
pub const WAVE: Color32 = c(0xaab6d6);
/// The timeline's line: where there's a recording, and where there's none.
pub const BLUE: Color32 = c(0x3b8cff);
pub const NONE: Color32 = c(0x50525a);
/// A track's level, apart from its sound's shape.
pub const AMBER: Color32 = c(0xffc448);

pub const TITLE_H: f32 = 48.0;
pub const RADIUS: f32 = 6.0;
pub const WINDOW_RADIUS: f32 = 11.0;
/// How tall buttons are.
pub const BUTTON_H: f32 = 30.0;

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t)
}

pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn install(ctx: &egui::Context) {
    // A button held for long is still clicked: while a game keeps the graphics
    // card busy, a quick click can take as long.
    ctx.options_mut(|o| {
        o.input_options.max_click_duration = f64::INFINITY;
        // Ctrl and the wheel, + or − are the timeline's.
        o.zoom_with_keyboard = false;
    });
    fonts(ctx, crate::lang::now().code == "zh");
    ctx.all_styles_mut(|s| {
        s.interaction.tooltip_delay = 0.35;
        s.interaction.selectable_labels = false;
        s.spacing.menu_margin = egui::Margin::symmetric(9, 6);
        s.visuals = egui::Visuals::dark();
        s.visuals.window_fill = POP;
        s.visuals.panel_fill = Color32::TRANSPARENT;
        s.visuals.popup_shadow = egui::Shadow::NONE;
        s.visuals.window_stroke = Stroke::new(1.0, LINE2);
        s.visuals.menu_corner_radius = RADIUS.into();
        s.visuals.override_text_color = Some(TEXT);
    });
}

/// The typefaces; `chinese`: Windows' own for it too (20 MB, so only once
/// there's some to write).
pub fn fonts(ctx: &egui::Context, chinese: bool) {
    use egui::epaint::text::{FontTweak, VariationCoords};
    if chinese && ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or(Id::new("chinese"), false), true)) {
        return;
    }
    let mut f = FontDefinitions::default();
    let fallback = f.families[&FontFamily::Proportional].clone();
    // HasteClip's typeface has no Cyrillic: that's its nearest relative's.
    let faces: [(&str, &'static [u8]); 2] = [("hanken", include_bytes!("../../app/assets/fonts/HankenGrotesk.ttf")), ("onest", include_bytes!("../assets/fonts/Onest.ttf"))];
    f.font_data.insert("outlines".into(), FontData::from_static(egui_phosphor::Variant::Regular.font_bytes()).into());
    f.font_data.insert("solid".into(), FontData::from_static(egui_phosphor::Variant::Fill.font_bytes()).into());
    let chinese = chinese && {
        let dir = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let found = ["msyh.ttc", "simsun.ttc"].iter().find_map(|n| std::fs::read(std::path::Path::new(&dir).join("Fonts").join(n)).ok());
        found.map(|b| f.font_data.insert("chinese".into(), FontData::from_owned(b).into())).is_some()
    };
    for (family, weight) in [(FontFamily::Proportional, 400.0), (FontFamily::Name("medium".into()), 500.0), (FontFamily::Name("bold".into()), 600.0)] {
        let mut keys = Vec::new();
        for (name, bytes) in faces {
            let key = format!("{name}-{weight}");
            let tweak = FontTweak { coords: VariationCoords::new([(b"wght", weight)]), ..Default::default() };
            f.font_data.insert(key.clone(), FontData::from_static(bytes).tweak(tweak).into());
            keys.push(key);
        }
        if chinese {
            keys.push("chinese".into());
        }
        keys.push("outlines".into());
        keys.extend(fallback.iter().cloned());
        f.families.insert(family, keys);
    }
    f.families.insert(FontFamily::Name("outlines".into()), vec!["outlines".into()]);
    f.families.insert(FontFamily::Name("solid".into()), vec!["solid".into()]);
    ctx.set_fonts(f);
}

/// A panel over the game: rounded, with a thin light edge and a soft shadow
/// round it (not under it: the game's seen there).
pub fn panel(p: &Painter, r: Rect, radius: f32, fill: Color32) {
    for i in 0..10 {
        let out = i as f32 * 1.6;
        p.rect_stroke(r.expand(out), radius + out, Stroke::new(1.7, Color32::from_black_alpha(30 - i * 3)), StrokeKind::Outside);
    }
    p.rect_filled(r, radius, fill);
    p.rect_stroke(r, radius, Stroke::new(1.0, LINE2), StrokeKind::Inside);
}

pub fn text(p: &Painter, at: Pos2, align: Align2, s: impl ToString, f: FontId, color: Color32) -> Rect {
    p.text(at, align, s, f, color)
}

pub fn text_width(p: &Painter, s: &str, f: FontId) -> f32 {
    p.layout_no_wrap(s.to_owned(), f, TEXT).size().x
}

/// One line round the height of `at`, cut with "…" at `width`.
pub fn line(p: &Painter, at: Pos2, width: f32, s: &str, f: FontId, color: Color32) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(s.to_owned(), f, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    let g = p.layout_job(job);
    let r = Rect::from_min_size(at - vec2(0.0, g.size().y / 2.0), g.size());
    p.galley(r.min, g, color);
    r
}

pub fn glyph(p: &Painter, at: Pos2, g: &str, size: f32, color: Color32) {
    p.text(at, Align2::CENTER_CENTER, g, FontId::new(size, FontFamily::Name("outlines".into())), color);
}

/// A filled icon, with the middle of its ink at `at`, moved right by `nudge`
/// of its width (a play mark looks centred a little to the right).
pub fn solid(p: &Painter, at: Pos2, g: &str, size: f32, color: Color32, nudge: f32) {
    let g = p.layout_no_wrap(g.to_owned(), FontId::new(size, FontFamily::Name("solid".into())), color);
    let ink = g.rows.iter().map(|r| r.visuals.mesh_bounds.translate(r.pos.to_vec2())).fold(Rect::NOTHING, |a, b| a.union(b));
    if ink.is_positive() {
        p.galley(at - ink.center().to_vec2() + vec2(ink.width() * nudge, 0.0), g, color);
    }
}

pub fn tip(r: Response, s: &str) -> Response {
    if s.is_empty() { r } else { r.on_hover_text(egui::RichText::new(s).font(font(12.5))) }
}

/// Something to click at `rect`, and how much it's lit (0 to 1).
pub fn hit(ui: &Ui, rect: Rect, id: impl std::hash::Hash + std::fmt::Debug, on: bool) -> (Response, f32) {
    let id = ui.id().with(Id::new(id));
    let r = ui.interact(rect, id, if on { Sense::click() } else { Sense::hover() });
    let lit = ui.ctx().animate_bool_with_time(id, on && r.hovered(), 0.12);
    (if on { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r }, lit)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Grey,
    /// The main thing to do here.
    Primary,
    /// Recording, or deleting.
    Red,
    /// On air.
    Stream,
    /// No box until the mouse is over it.
    Bare,
    /// As `Bare`, and on.
    Chosen,
}

/// A button with an icon (or "") and a label, in the middle of `rect`.
pub fn button(ui: &Ui, rect: Rect, g: &str, label: &str, look: Look, on: bool, hint: &str) -> bool {
    let (r, lit) = hit(ui, rect, (label, g, rect.min.x as i32, rect.min.y as i32), on);
    let (fill, ink) = match look {
        Look::Grey => (mix(CONTROL, CONTROL_H, lit), TEXT),
        Look::Primary => (mix(PRIMARY, Color32::WHITE, lit), PRIMARY_FG),
        Look::Red => (mix(REC, Color32::WHITE, lit * 0.1), Color32::WHITE),
        Look::Stream => (mix(STREAM, Color32::WHITE, lit * 0.1), Color32::WHITE),
        Look::Bare => (SEL.gamma_multiply(lit), mix(TEXT2, TEXT, lit)),
        Look::Chosen => (mix(SEG_ON, Color32::WHITE, lit * 0.06), TEXT),
    };
    let (fill, ink) = if on { (fill, ink) } else { (fill.gamma_multiply(0.6), ink.gamma_multiply(0.38)) };
    let at = if r.is_pointer_button_down_on() { rect.shrink(0.5) } else { rect };
    let p = ui.painter();
    p.rect_filled(at, RADIUS, fill);
    let w = if label.is_empty() { 0.0 } else { text_width(p, label, medium(13.0)) };
    let gw = if g.is_empty() { 0.0 } else if label.is_empty() { 16.0 } else { 23.0 };
    let x = rect.center().x - (w + gw) / 2.0;
    if !g.is_empty() {
        glyph(p, pos2(x + 8.0, rect.center().y), g, 16.0, ink);
    }
    text(p, pos2(x + gw, rect.center().y), Align2::LEFT_CENTER, label, medium(13.0), ink);
    tip(r, hint).clicked()
}

/// How wide [`button`] wants to be.
pub fn button_width(ui: &Ui, g: &str, label: &str) -> f32 {
    text_width(ui.painter(), label, medium(13.0)) + if g.is_empty() { 0.0 } else { 23.0 } + 24.0
}

/// A square button with only an icon.
pub fn icon_button(ui: &Ui, at: Pos2, g: &str, on: bool, hint: &str) -> bool {
    button(ui, Rect::from_center_size(at, Vec2::splat(BUTTON_H)), g, "", Look::Bare, on, hint)
}

/// The same with a filled icon.
pub fn solid_button(ui: &Ui, at: Pos2, g: &str, on: bool, hint: &str) -> bool {
    let r = Rect::from_center_size(at, Vec2::splat(BUTTON_H));
    let (r, lit) = hit(ui, r, ("solid", g), on);
    ui.painter().rect_filled(r.rect, RADIUS, SEL.gamma_multiply(lit));
    solid(ui.painter(), at, g, 15.0, mix(TEXT2, TEXT, lit).gamma_multiply(if on { 1.0 } else { 0.38 }), 0.0);
    tip(r, hint).clicked()
}

fn segment_widths(p: &Painter, labels: &[String]) -> Vec<f32> {
    labels.iter().map(|l| text_width(p, l, medium(13.0)) + 22.0).collect()
}

/// How wide [`segmented`] is.
pub fn segmented_width(p: &Painter, labels: &[String]) -> f32 {
    segment_widths(p, labels).iter().sum::<f32>() + 2.0 * (labels.len() as f32 - 1.0) + 4.0
}

/// One of a few, side by side from `at` (its left, middle). Returns what was
/// picked.
pub fn segmented(ui: &Ui, at: Pos2, id: &str, labels: &[String], chosen: Option<usize>) -> Option<usize> {
    let p = ui.painter();
    let widths = segment_widths(p, labels);
    let r = Rect::from_min_size(at - vec2(0.0, BUTTON_H / 2.0), vec2(segmented_width(p, labels), BUTTON_H));
    p.rect_filled(r, RADIUS, CONTROL);
    let mut x = r.left() + 2.0;
    let spots: Vec<Rect> = widths
        .iter()
        .map(|w| {
            let s = Rect::from_min_size(pos2(x, r.top() + 2.0), vec2(*w, BUTTON_H - 4.0));
            x += w + 2.0;
            s
        })
        .collect();
    if let Some(i) = chosen {
        // It slides to the one chosen.
        let ease = |what: &str, to: f32| ui.ctx().animate_value_with_time(ui.id().with((id, what)), to, 0.16);
        let on = Rect::from_min_size(pos2(r.left() + ease("x", spots[i].left() - r.left()), spots[i].top()), vec2(ease("w", widths[i]), BUTTON_H - 4.0));
        p.rect_filled(on.translate(vec2(0.0, 1.0)), 4, Color32::from_black_alpha(56));
        p.rect_filled(on, 4, SEG_ON);
    }
    let mut picked = None;
    for (i, (s, label)) in spots.iter().zip(labels).enumerate() {
        let (h, lit) = hit(ui, *s, (id, i), true);
        text(p, s.center(), Align2::CENTER_CENTER, label, medium(13.0), if chosen == Some(i) { TEXT } else { mix(TEXT2, TEXT, lit) });
        if h.clicked() {
            picked = Some(i);
        }
    }
    picked
}

/// A row of a popup menu; `mark` puts a tick at its end.
pub fn menu_row(ui: &Ui, rect: Rect, g: &str, label: &str, mark: bool) -> bool {
    let (r, lit) = hit(ui, rect, ("row", label), true);
    let p = ui.painter();
    p.rect_filled(rect, 5, SEL.gamma_multiply(lit));
    let x = rect.left() + if g.is_empty() { 11.0 } else { 34.0 };
    glyph(p, pos2(rect.left() + 18.0, rect.center().y), g, 16.0, mix(TEXT2, TEXT, lit));
    line(p, pos2(x, rect.center().y), rect.right() - x - if mark { 32.0 } else { 10.0 }, label, font(13.5), TEXT);
    if mark {
        glyph(p, pos2(rect.right() - 17.0, rect.center().y), icon::CHECK, 14.0, TEXT);
    }
    r.clicked()
}

/// A slider from 0 to 1. Returns where it was put, while it's dragged.
pub fn slider(ui: &Ui, rect: Rect, id: &str, at: f32, on: bool) -> (Option<f32>, Response) {
    let r = ui.interact(rect, ui.id().with(id), if on { Sense::click_and_drag() } else { Sense::hover() });
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 4.0));
    let put = r.interact_pointer_pos().filter(|_| r.dragged() || r.clicked()).map(|p| ((p.x - track.left()) / track.width()).clamp(0.0, 1.0));
    let x = track.left() + track.width() * put.unwrap_or(at).clamp(0.0, 1.0);
    let p = ui.painter();
    let ink = PRIMARY.gamma_multiply(if on { 1.0 } else { 0.38 });
    p.rect_filled(track, 2, LINE2);
    p.rect_filled(Rect::from_min_max(track.min, pos2(x, track.max.y)), 2, ink.gamma_multiply(0.8));
    let lit = ui.ctx().animate_bool_with_time(r.id, on && (r.hovered() || r.dragged()), 0.12);
    p.circle_filled(pos2(x, track.center().y), 6.0 + lit, if on { PRIMARY } else { TEXT3 });
    (put, r)
}

/// "[ Start" and "End ]" are apart from the buttons beside them by this.
pub fn vrule(p: &Painter, at: Pos2) {
    p.vline(at.x, at.y - 9.0..=at.y + 9.0, Stroke::new(1.0, LINE2));
}

/// A picture filling `r`, cut to its shape.
pub fn cover(p: &Painter, t: &egui::TextureHandle, r: Rect, radius: f32, tint: Color32) {
    let size = t.size_vec2();
    let scale = (r.width() / size.x).max(r.height() / size.y);
    let part = vec2(r.width() / (size.x * scale), r.height() / (size.y * scale));
    p.add(RectShape::filled(r, radius, tint).with_texture(t.id(), Rect::from_center_size(pos2(0.5, 0.5), part)));
}

/// Darker towards `to`, as under fullscreen's controls.
pub fn shade(p: &Painter, r: Rect, from: u8, to: u8) {
    let mut m = Mesh::default();
    for (at, a) in [(r.left_top(), from), (r.right_top(), from), (r.right_bottom(), to), (r.left_bottom(), to)] {
        m.colored_vertex(at, Color32::from_black_alpha(a));
    }
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    p.add(m);
}

/// One of the overlay's windows: where it is, and whether it's there.
pub struct Win {
    pub rect: Rect,
    pub open: bool,
    /// Fills the screen; where it goes back to is `rect`.
    pub full: bool,
}

impl Win {
    pub fn new(size: Vec2) -> Self {
        Self { rect: Rect::from_min_size(Pos2::ZERO, size), open: false, full: false }
    }

    pub fn centre_in(&mut self, screen: Rect, off: Vec2) {
        let size = self.rect.size().min(screen.size() - vec2(40.0, 130.0));
        self.rect = Rect::from_center_size(screen.center() + off - vec2(0.0, 30.0), size);
    }
}

/// Draw a window: its name on the left of its header, dragged by that and
/// sized by its corner. `title` is the name, something quieter after it, and
/// how much of the width both may take. `body` gets what's free of the
/// header, and what's under it. Returns whether Back was clicked.
pub fn window(ctx: &egui::Context, id: &str, win: &mut Win, min: Option<Vec2>, back: Option<&str>, title: (&str, &str, f32), body: impl FnOnce(&mut Ui, Rect, Rect)) -> bool {
    let screen = ctx.content_rect();
    let shown = if win.full { screen } else { win.rect };
    let mut went_back = false;
    let area = egui::Area::new(Id::new(id)).order(egui::Order::Middle).constrain(false).current_pos(shown.min).fade_in(true);
    area.show(ctx, |ui| {
        ui.set_clip_rect(screen);
        ui.allocate_rect(shown, Sense::click_and_drag());
        let r = shown;
        let p = ui.painter().clone();
        panel(&p, r, if win.full { 0.0 } else { WINDOW_RADIUS }, GLASS);
        let head = Rect::from_min_size(r.min, vec2(r.width(), TITLE_H));
        let drag = ui.interact(head, ui.id().with("head"), Sense::click_and_drag());
        if drag.dragged() && !win.full {
            let mut to = win.rect.translate(drag.drag_delta());
            // Its header stays where it can be caught.
            to = to.translate(vec2((screen.left() + 80.0 - to.right()).max(0.0) + (screen.right() - 80.0 - to.left()).min(0.0), (screen.top() - to.top()).max(0.0) + (screen.bottom() - 60.0 - to.top()).min(0.0)));
            win.rect = to;
        }
        let y = head.center().y;
        let mut x = r.left() + 18.0;
        if let Some(hint) = back {
            went_back = icon_button(ui, pos2(r.left() + 25.0, y), icon::CARET_LEFT, true, hint);
            x = r.left() + 47.0;
        }
        let (name, more, share) = title;
        let end = x + r.width() * share;
        let t = line(&p, pos2(x, y), end - x, name, bold(15.0), TEXT);
        x = t.right();
        if !more.is_empty() && end - x > 40.0 {
            x = line(&p, pos2(x + 9.0, y), end - x - 9.0, more, font(13.0), TEXT3).right();
        }
        let mut right = r.right() - 25.0;
        if icon_button(ui, pos2(right, y), icon::X, true, "") {
            win.open = false;
        }
        right -= BUTTON_H;
        if min.is_some() {
            if icon_button(ui, pos2(right, y), if win.full { icon::ARROWS_IN_SIMPLE } else { icon::ARROWS_OUT_SIMPLE }, true, "") || drag.double_clicked() {
                win.full = !win.full;
            }
            right -= BUTTON_H;
        }
        let free = Rect::from_min_max(pos2(x + 18.0, head.top()), pos2(right + BUTTON_H / 2.0 - 8.0, head.bottom()));
        body(ui, free, Rect::from_min_max(pos2(r.left(), head.bottom()), r.max));
        if let Some(min) = min.filter(|_| !win.full) {
            let corner = Rect::from_min_max(r.max - Vec2::splat(14.0), r.max);
            let g = ui.interact(corner, ui.id().with("size"), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeNwSe);
            if let Some(at) = g.interact_pointer_pos().filter(|_| g.dragged()) {
                win.rect.max = (at + vec2(5.0, 5.0)).max(win.rect.min + min).min(screen.max.max(win.rect.min + min));
            }
        }
    });
    went_back
}

/// "2:07", "1:02:07".
pub fn clock(t: f64) -> String {
    let s = t.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "2:07.45": to the hundredth, as HasteClip's player tells it.
pub fn fine_clock(t: f64) -> String {
    let t = t.max(0.0);
    format!("{}.{:02}", clock(t), (t * 100.0) as u64 % 100)
}

#[cfg(test)]
mod tests {
    /// Every letter of every language is in the typefaces.
    #[test]
    fn writes_every_language() {
        let ctx = egui::Context::default();
        super::install(&ctx);
        super::fonts(&ctx, true);
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        for l in &crate::lang::ALL {
            let all = l.name.to_owned() + l.texts;
            for font in [super::font(13.0), super::medium(13.0), super::bold(13.0)] {
                let missing: String = all.chars().filter(|c| !c.is_whitespace() && !ctx.fonts_mut(|f| f.has_glyph(&font, *c))).collect();
                assert!(missing.is_empty(), "{}: {missing}", l.code);
            }
        }
    }

    #[test]
    fn clocks() {
        assert_eq!([0.4, 67.9, 3727.0].map(super::clock), ["0:00", "1:07", "1:02:07"]);
        assert_eq!([0.0, 67.98, 3727.05].map(super::fine_clock), ["0:00.00", "1:07.98", "1:02:07.05"]);
    }
}
