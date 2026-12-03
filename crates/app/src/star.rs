//! Asking for a star on GitHub, the free way to help HasteClip: a card at
//! the top of the library, once HasteClip has been used for real.
//!
//! - **When**: ten clips or screenshots saved here, and a week since this
//!   HasteClip first ran. Saves are counted as they're made: imported clips
//!   get our names and keep their dates, so the library can't tell a week
//!   of use from an afternoon's import.
//! - **Where**: above the clips, scrolling away with them. It's there when
//!   you come to the library (or back to the window), never one that turns
//!   up while you look. Not while recording or streaming, while searching,
//!   or with a notice of what stops clipping. Never a dialog or a badge, and
//!   it covers nothing.
//! - **For how long**: Star on GitHub or × ends it for good, and × says in
//!   a toast where starring stays (Feedback's menu always has it). Left
//!   alone, it goes by itself after the third day it was seen on.
//!
//! Nothing checks whether you starred: that would take signing in to GitHub.

use chrono::NaiveDate;
use egui::{Rect, vec2};
use serde::{Deserialize, Serialize};

use crate::App;
use crate::theme::{self, W, icon};
use crate::ui_kit::{self, Btn, Kind};

/// Clips and screenshots saved before it's asked.
const SAVES: u32 = 10;
/// Days after HasteClip first ran here.
const AFTER_DAYS: u64 = 7;
/// The days it's seen on before it goes by itself.
const SEEN_DAYS: u32 = 3;
/// Between the card and the first day's heading (which keeps its own space
/// above too): as far as one day's clips are from the next day's heading.
const GAP: f32 = 6.0;
/// The words' narrowest beside the buttons: any narrower, the button goes
/// under them.
const MIN_WORDS: f32 = 280.0;

const TITLE: &str = "Like HasteClip? Give it a star";
const WHY: &str = "Stars on GitHub help other people find it, and all it takes is a free account.";
/// After ×: where starring stays.
const CLOSED: &str = "You can star HasteClip from Feedback any time";
/// GitHub's mark in the button, this many points wide: the size of an icon
/// beside its words.
const MARK_W: f32 = 16.0;

/// GitHub's mark, the Invertocat, as GitHub gives it:
/// `GitHub_Invertocat_White.png` from brand.github.com's `GitHub_Logos.zip`,
/// unchanged. GitHub's rules for it: white or black only, never another
/// colour, never redrawn, stretched or otherwise changed; a button that
/// links to a project on GitHub is one of the uses they list.
static INVERTOCAT: &[u8] = include_bytes!("../assets/github-invertocat.png");

/// Where asking stands, kept with the settings (and by Reset all settings:
/// a no stays a no).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    /// Clips and screenshots saved here, counted up to [`SAVES`].
    pub saved: u32,
    /// The day HasteClip first ran here (this version or a later one), as
    /// `YYYY-MM-DD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// How many days the card was seen on, and the last of them.
    pub days: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
    /// Starred (or gone to), or closed: never asked again.
    pub done: bool,
}

impl Ask {
    /// HasteClip runs today: the first time, it's counted from today.
    pub fn running(&mut self, today: NaiveDate) {
        if day(self.since.as_deref()).is_none() {
            self.since = Some(stamp(today));
        }
    }

    /// A clip or screenshot was saved.
    pub fn saved_one(&mut self) {
        // No further: the settings don't change with every save after.
        if self.saved < SAVES {
            self.saved += 1;
        }
    }

    /// The card's due today: used for real, not answered, and seen on fewer
    /// than [`SEEN_DAYS`] days (or today is one of them).
    pub fn due(&self, today: NaiveDate) -> bool {
        let weeks = day(self.since.as_deref()).and_then(|d| d.checked_add_days(chrono::Days::new(AFTER_DAYS))).is_some_and(|d| d <= today);
        let days_left = self.days < SEEN_DAYS || day(self.last.as_deref()) == Some(today);
        !self.done && self.saved >= SAVES && weeks && days_left
    }

    /// The card was seen today.
    pub fn seen(&mut self, today: NaiveDate) {
        if day(self.last.as_deref()) != Some(today) {
            self.days += 1;
            self.last = Some(stamp(today));
        }
    }

    /// Due today, whatever was counted (`HASTECLIP_OPEN_STAR`).
    pub fn due_now(today: NaiveDate) -> Self {
        let since = today.checked_sub_days(chrono::Days::new(AFTER_DAYS)).unwrap_or(today);
        Self { saved: SAVES, since: Some(stamp(since)), ..Self::default() }
    }
}

fn day(s: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s?, "%Y-%m-%d").ok()
}

fn stamp(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

/// The card on this visit to the library.
#[derive(Default)]
pub(crate) struct Visit {
    /// Shown on this visit; `None` until it's decided, as you come to the
    /// library, so it never turns up while you look.
    show: Option<bool>,
    /// The pass the library was last drawn in, whether the window had the
    /// focus then, and when it last went to the tray (`App::tray_frame`). A
    /// pass without the library, the focus coming back, or a trip to the
    /// tray: you've come to it again.
    pass: u64,
    focused: bool,
    tray: u64,
}

impl Visit {
    /// Whether the card shows in this pass of the library, `due` saying
    /// whether it's due now. That's only asked as you come to the library
    /// with the window in front: a card not shown then waits for the next
    /// time.
    fn shows(&mut self, pass: u64, focused: bool, tray: u64, due: impl FnOnce() -> bool) -> bool {
        let came = pass > self.pass + 1 || (focused && !self.focused) || tray != self.tray;
        (self.pass, self.focused, self.tray) = (pass, focused, tray);
        if came && focused && self.show != Some(true) {
            self.show = Some(due());
        }
        self.show == Some(true)
    }
}

/// What was chosen in the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Star,
    Close,
}

impl App {
    /// The star card, at the top of the clips when it's due (see the
    /// module's doc). `searching`: a search is typed.
    pub(crate) fn star_card(&mut self, ui: &mut egui::Ui, searching: bool) {
        let ctx = ui.ctx().clone();
        let today = chrono::Local::now().date_naive();
        let pass = ctx.cumulative_pass_nr();
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let quiet = !(self.rec_state.recording || self.rec_state.streaming || searching || self.notice_up());
        let star = &self.settings.star;
        if !self.star_visit.shows(pass, focused, self.tray_frame, || quiet && star.due(today)) {
            return;
        }
        let id = egui::Id::new("star_card");
        // Answered, or put away while recording or searching: it folds up.
        let on = quiet && self.settings.star.due(today);
        let t = theme::toggle(&ctx, id, on, theme::NORMAL);
        if t <= 0.0 {
            self.star_visit.show = Some(false);
            theme::forget_value(&ctx, id);
            return;
        }
        // Drawn whole, cut to its share of its height as it folds.
        let width = ui.available_width();
        let top = ui.cursor().min;
        let was = ctx.data(|d| d.get_temp::<f32>(id.with("h"))).unwrap_or(0.0);
        let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(top, vec2(width, 2000.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        if t < 1.0 {
            cui.set_clip_rect(Rect::from_min_size(top, vec2(width, was * t)).intersect(ui.clip_rect()));
            cui.multiply_opacity(t);
        }
        let answer = card(&mut cui);
        let height = cui.min_rect().height();
        ctx.data_mut(|d| d.insert_temp(id.with("h"), height));
        ui.allocate_space(vec2(width, (height + GAP) * t));
        // On its way out, a click on it does nothing.
        if !on {
            return;
        }
        // Seen: on the screen, in the window you're in.
        if t >= 1.0 && focused && ui.is_rect_visible(Rect::from_min_size(top, vec2(width, height))) {
            self.settings.star.seen(today);
        }
        match answer {
            Some(Answer::Star) => {
                self.settings.star.done = true;
                ctx.open_url(egui::OpenUrl::new_tab(crate::update::REPO));
            }
            Some(Answer::Close) => {
                self.settings.star.done = true;
                self.toast_icon(icon::STAR, CLOSED);
            }
            None => {}
        }
    }
}

/// GitHub's mark `width` points wide, white on the dark look and black on
/// the light one: a texture with as many pixels as it's drawn on, and its
/// size in points.
fn invertocat(ctx: &egui::Context, width: f32, dark: bool) -> (egui::TextureId, egui::Vec2) {
    let ppp = ctx.pixels_per_point();
    let w = (width * ppp).round().max(1.0) as u32;
    let key = egui::Id::new(("invertocat", w, dark));
    let tex = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)).unwrap_or_else(|| {
        let img = invertocat_pixels(w, dark);
        let img = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
        let tex = ctx.load_texture("invertocat", img, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(key, tex.clone()));
        tex
    });
    (tex.id(), tex.size_vec2() / ppp)
}

/// The mark's pixels, `w` wide: GitHub's file's edges (its alpha), every
/// pixel pure white or pure black, as GitHub's two files are. (Its clear
/// pixels are stored black, which would darken a white mark's edges as it's
/// made smaller.)
fn invertocat_pixels(w: u32, dark: bool) -> image::RgbaImage {
    let mut img = image::load_from_memory_with_format(INVERTOCAT, image::ImageFormat::Png).expect("the bundled GitHub mark is a PNG").to_rgba8();
    let colour = if dark { 255 } else { 0 };
    img.pixels_mut().for_each(|p| p.0[..3].fill(colour));
    let h = (f64::from(w) * f64::from(img.height()) / f64::from(img.width())).round().max(1.0) as u32;
    let mut img = image::imageops::resize(&img, w, h, image::imageops::FilterType::Lanczos3);
    // (Lanczos rings: back to the one colour where it strayed.)
    img.pixels_mut().for_each(|p| p.0[..3].fill(colour));
    img
}

/// The card itself, as wide as `ui`: the star, what's asked and why, and
/// the buttons, beside the words or, where that leaves them too narrow,
/// under them (× stays at the top right). What was chosen in it.
pub(crate) fn card(ui: &mut egui::Ui) -> Option<Answer> {
    let p = theme::pal(ui);
    let (mark, mark_size) = invertocat(ui.ctx(), MARK_W, p.dark);
    let star = || Btn::normal("Star on GitHub").with_image(mark, mark_size).tip("Opens HasteClip on GitHub, where Star is at the top right");
    let close = || Btn::icon(Kind::Ghost, icon::X).tip("Close");
    let mut answer = None;
    egui::Frame::new().fill(p.raise).corner_radius(ui_kit::CARD_RADIUS).inner_margin(egui::Margin::symmetric(16, 14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.label(egui::RichText::new(egui_phosphor::fill::STAR).font(egui::FontId::new(20.0, theme::fill_family())).color(p.meter_y));
            let (star_w, close_w) = (star().width(ui), close().width(ui));
            let beside = ui.available_width() - star_w - 6.0 - close_w - 12.0;
            let side = beside >= MIN_WORDS;
            let words = if side { beside } else { ui.available_width() - close_w - 12.0 };
            let block = ui
                .allocate_ui_with_layout(vec2(words, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(egui::Label::new(theme::text(TITLE, 14.0, W::Semibold).color(p.text)).wrap());
                    ui.add(egui::Label::new(theme::text(WHY, 13.0, W::Regular).color(p.text2)).wrap());
                    if !side {
                        ui.add_space(10.0);
                        if star().show(ui).clicked() {
                            answer = Some(Answer::Star);
                        }
                    }
                })
                .response
                .rect;
            // Beside the words, in their middle; or × alone, at the top.
            let (height, align) = if side { (block.height().max(30.0), egui::Align::Center) } else { (0.0, egui::Align::Min) };
            ui.allocate_ui_with_layout(vec2(ui.available_width(), height), egui::Layout::right_to_left(align), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if close().show(ui).clicked() {
                    answer = Some(Answer::Close);
                }
                if side && star().show(ui).clicked() {
                    answer = Some(Answer::Star);
                }
            });
        });
    });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        day(Some(s)).unwrap()
    }

    fn used() -> Ask {
        Ask { saved: SAVES, since: Some("2026-11-01".into()), ..Ask::default() }
    }

    #[test]
    fn asked_once_used_for_real() {
        let mut a = Ask::default();
        a.running(d("2026-12-01"));
        for _ in 0..SAVES - 1 {
            a.saved_one();
        }
        assert!(!a.due(d("2026-12-20")), "nine saves");
        a.saved_one();
        assert!(!a.due(d("2026-12-07")), "six days");
        assert!(a.due(d("2026-12-08")), "ten saves and a week");
        // Running again doesn't move the start.
        a.running(d("2026-12-09"));
        assert_eq!(a.since.as_deref(), Some("2026-12-01"));
        // Counted no further, so later saves leave the settings as they are.
        a.saved_one();
        assert_eq!(a.saved, SAVES);
        // A clock set back doesn't make it due.
        assert!(!a.due(d("2026-11-20")));
    }

    #[test]
    fn three_days_seen_then_gone() {
        let mut a = used();
        for day in ["2026-12-01", "2026-12-03", "2026-12-04"] {
            assert!(a.due(d(day)), "{day}");
            a.seen(d(day));
            a.seen(d(day));
            assert!(a.due(d(day)), "still {day}");
        }
        assert_eq!(a.days, 3, "each day once");
        assert!(!a.due(d("2026-12-05")));
    }

    #[test]
    fn an_answer_is_for_good() {
        let mut a = used();
        a.done = true;
        assert!(!a.due(d("2026-12-01")));
    }

    /// It only turns up as you come to the library: from another page, from
    /// another app, or out of the tray. Never while you look.
    #[test]
    fn shown_only_as_you_come() {
        let mut v = Visit::default();
        assert!(!v.shows(10, true, 0, || false));
        assert!(!v.shows(11, true, 0, || true), "due while you look");
        assert!(v.shows(13, true, 0, || true), "back from another page");
        assert!(v.shows(14, true, 0, || false), "once shown, it's the card that goes (see `star_card`)");
        let mut v = Visit::default();
        assert!(!v.shows(10, true, 0, || false));
        assert!(!v.shows(11, false, 0, || true), "another app in front");
        assert!(v.shows(12, true, 0, || true), "back in the window");
        let mut v = Visit::default();
        assert!(!v.shows(10, true, 0, || false));
        assert!(v.shows(11, true, 7, || true), "out of the tray");
        // Never decided without the window in front.
        let mut v = Visit::default();
        assert!(!v.shows(10, false, 0, || true));
        assert!(v.show.is_none());
    }

    #[test]
    fn due_now_is_due() {
        assert!(Ask::due_now(d("2026-12-03")).due(d("2026-12-03")));
    }

    /// Settings from before have none: nothing counted, not asked. What's
    /// counted is kept as it was.
    #[test]
    fn kept_with_the_settings() {
        let s: crate::settings::RecordSettings = serde_json::from_str(r#"{"fps":60}"#).unwrap();
        assert_eq!(s.star, Ask::default());
        let a = Ask { days: 1, last: Some("2026-12-02".into()), ..used() };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, r#"{"saved":10,"since":"2026-11-01","days":1,"last":"2026-12-02","done":false}"#);
        assert_eq!(serde_json::from_str::<Ask>(&json).unwrap(), a);
    }

    /// What [`frame`] calls a picture it found.
    const PICTURE: &str = "<picture>";

    /// One frame of the card `width` wide: what was chosen, and each text
    /// (and picture) drawn with its rect and the part of the screen it may
    /// show in.
    fn frame(ctx: &egui::Context, width: f32, events: Vec<egui::Event>) -> (Option<Answer>, Vec<(String, Rect, Rect)>) {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 400.0));
        let raw = egui::RawInput { screen_rect: Some(screen), max_texture_side: Some(8192), events, ..Default::default() };
        let mut answer = None;
        let mut out = ctx.run_ui(raw, |ui| {
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(egui::pos2(20.0, 20.0), vec2(width, 360.0))).layout(egui::Layout::top_down(egui::Align::Min)));
            answer = card(&mut cui);
        });
        out.textures_delta.clear();
        fn texts(shape: &egui::Shape, clip: Rect, found: &mut Vec<(String, Rect, Rect)>) {
            match shape {
                egui::Shape::Text(t) => found.push((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()), clip)),
                // A picture (not the fonts' texture): GitHub's mark.
                egui::Shape::Mesh(m) if m.texture_id != egui::TextureId::default() => found.push((PICTURE.to_owned(), m.calc_bounds(), clip)),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, clip, found)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        out.shapes.iter().for_each(|c| texts(&c.shape, c.clip_rect, &mut found));
        (answer, found)
    }

    fn click(at: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
            egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
        ]
    }

    /// GitHub's mark as GitHub's files have it: every pixel pure white or
    /// pure black, the shape the file's, not stretched.
    #[test]
    fn the_github_mark_as_github_draws_it() {
        let file = image::load_from_memory(INVERTOCAT).unwrap();
        assert_eq!((file.width(), file.height()), (294, 288), "GitHub_Invertocat_White.png");
        for dark in [true, false] {
            let colour = if dark { 255 } else { 0 };
            for w in [16, 32, 294] {
                let img = invertocat_pixels(w, dark);
                assert_eq!(img.height(), (f64::from(w) * 288.0 / 294.0).round() as u32, "stretched at {w}");
                assert!(img.pixels().all(|p| p.0[..3] == [colour; 3]), "a colour besides white or black at {w}");
                assert!(img.pixels().any(|p| p.0[3] == 255) && img.pixels().any(|p| p.0[3] == 0), "no mark at {w}");
            }
            // Full size, its edges are the file's.
            let full = invertocat_pixels(294, dark);
            let same = full.pixels().zip(file.to_rgba8().pixels()).filter(|(a, b)| a.0[3].abs_diff(b.0[3]) <= 2).count();
            assert!(same as f64 / f64::from(294 * 288) > 0.99, "only {same} of its pixels as in GitHub's file");
        }
    }

    /// Wide, the button's beside the words; narrow (the smallest window's
    /// library), under them. Either way all the words show, and each button
    /// answers.
    #[test]
    fn the_card_wide_and_narrow() {
        for (width, beside) in [(900.0, true), (420.0, false)] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            frame(&ctx, width, vec![]);
            let (_, texts) = frame(&ctx, width, vec![]);
            let find = |s: &str| texts.iter().find(|(t, ..)| t == s).unwrap_or_else(|| panic!("{s:?} isn't drawn at {width}"));
            let (title, why, button) = (find(TITLE), find(WHY), find("Star on GitHub"));
            for (t, rect, clip) in [title, why, button] {
                assert!(clip.contains_rect(*rect), "{t:?} is cut off at {width}: {rect:?} in {clip:?}");
            }
            if beside {
                assert!(button.1.left() > why.1.right(), "not beside the words at {width}");
            } else {
                assert!(button.1.top() > why.1.bottom(), "not under the words at {width}");
            }
            // GitHub's mark before the button's words, as wide as asked, level with them.
            let mark = find(PICTURE).1;
            assert!(mark.right() < button.1.left() && button.1.left() - mark.right() < 10.0, "the mark isn't just before the words at {width}: {mark:?}");
            assert!((mark.width() - MARK_W).abs() < 0.6, "{mark:?}");
            assert!((mark.center().y - button.1.center().y).abs() < 1.5, "not level with the words: {mark:?}");
            let (answer, _) = frame(&ctx, width, click(button.1.center()));
            assert_eq!(answer, Some(Answer::Star), "at {width}");
            let close = find(icon::X).1.center();
            frame(&ctx, width, vec![egui::Event::PointerGone]);
            let (answer, _) = frame(&ctx, width, click(close));
            assert_eq!(answer, Some(Answer::Close), "at {width}");
        }
    }
}
