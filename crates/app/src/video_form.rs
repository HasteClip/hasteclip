//! The video settings of a clip that's made again: the same rows, with the
//! same names, in the same order, wherever that's done. The editor's Export
//! settings, Share with a link and Free up space all draw these. (Settings'
//! Quality and Frame blending are these menus too, for what's recorded.)
//!
//! - **What a row shows is what comes out.** Original says what it is
//!   ("Original (1440p)"). While a size limit lowers the picture or the
//!   bitrate, it says Auto, and what it's lowered to ("Auto (720p)"). The
//!   frame rate is never lowered by itself.
//! - **Every row stays where it is.** One with nothing to do yet (frame
//!   blending at the clip's own frame rate) is dimmed, and says why.
//! - **What it comes to** is above the rows ([`size_card`]): the size now
//!   and after, as bars, and the picture in words.
//!
//! What each row can be set to is worked out apart from drawing it
//! ([`Menu`], [`Making::rows`]), so it's tested without a window.

use egui::{Align2, Pos2, Rect, Sense, vec2};
use media::{BlendShape, ClipInfo, Crop, Edit, Output, OutputCodec, VideoCodec};

use crate::export_ui::{self, LEVELS, human_bytes, mbps};
use crate::theme::{self, W};
use crate::ui_kit::{self, Btn, Choice, ChoiceField, Chosen, Custom, FIELD_W, Item, List, RATIOS, Row, Seg, common_ratio};

/// Common heights, offered when smaller than the picture.
const HEIGHTS: [u32; 6] = [2160, 1440, 1080, 720, 480, 360];
/// Common frame rates, offered when slower than the clip.
const RATES: [u32; 4] = [120, 60, 30, 24];
/// Common size limits, in MB.
const SIZES: [u32; 5] = [10, 20, 50, 100, 500];
/// The most a size limit can be, in MB.
const MAX_MB: u32 = 9999;
/// The smallest height that can be typed.
const MIN_HEIGHT: u32 = 144;
/// The highest bitrate that can be typed, in Mbps, as in Settings.
const MAX_MBPS: u32 = 300;

/// How a blended frame's pictures are weighed: on the choices themselves.
const EVEN_TIP: &str = "Every picture counts the same: each frame's trail ends sharply";
const SOFT_TIP: &str = "The middle of each frame counts most, fading into the frames either side: smoother, a little blurrier";

/// What frame blending does, and a size limit: on their rows' ⓘ.
const BLEND_ABOUT: &str = "With a lower frame rate, the frames left out are blended into the ones that stay, like motion blur, so motion stays smooth. Off just leaves them out.";
const LIMIT_ABOUT: &str = "The most the file can take, for places with a limit. Where the clip would be bigger, its quality is lowered to fit, then its resolution. Its frame rate never is.";

/// How good a clip looks, whatever its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Quality {
    /// As recorded.
    Original,
    /// One of [`LEVELS`], worked out for the picture it comes out with.
    Level(usize),
    /// A bitrate of your own, in kbps.
    Kbps(u32),
}

/// A row's menu: its choices with what each sets, which one it's at, and a
/// number of your own.
pub(crate) struct Menu<T> {
    choices: Vec<(Choice, T)>,
    /// The choice it's at. `None`: a number of your own.
    now: Option<usize>,
    /// What it is as a number: what Custom…'s box starts from.
    number: u32,
    custom: Custom<'static>,
    /// What a number typed sets.
    typed: Box<dyn Fn(u32) -> T>,
}

impl<T: Copy> Menu<T> {
    /// Drawn as the row's control. What it's set to, when that changes.
    pub(crate) fn show(self, ui: &mut egui::Ui, id: &str) -> Option<T> {
        let (choices, sets): (Vec<Choice>, Vec<T>) = self.choices.into_iter().unzip();
        let field = ChoiceField { id, choices, custom: Some(self.custom), width: FIELD_W };
        Some(match field.show(ui, self.now, self.number)? {
            Chosen::Choice(i) => sets[i],
            Chosen::Number(n) => (self.typed)(n),
        })
    }

    /// What it says while closed.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> String {
        match self.now.map(|i| &self.choices[i].0) {
            Some(c) => c.shown.clone().unwrap_or_else(|| c.label.clone()),
            None => format!("{} {}", self.number, self.custom.unit),
        }
    }

    /// Its choices, by name.
    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<&str> {
        self.choices.iter().map(|(c, _)| c.label.as_str()).collect()
    }

    /// What the choice called `name` sets.
    #[cfg(test)]
    pub(crate) fn pick(&self, name: &str) -> T {
        self.choices.iter().find(|(c, _)| c.label == name).unwrap_or_else(|| panic!("no {name} in {:?}", self.names())).1
    }
}

/// Which clips a menu is for: one, whose own value is known and said, or
/// several, each with its own.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Of {
    One,
    Many,
}

impl Of {
    /// Original: `what` it is for one clip.
    fn original(self, what: Option<String>) -> Choice {
        match (self, what) {
            (Of::One, Some(what)) => Choice::new("Original").shown(format!("Original ({what})")).note(what),
            (Of::One, None) => Choice::new("Original"),
            (Of::Many, _) => Choice::new("Original").note("each clip's own"),
        }
    }

    /// A value: for several clips, the most each comes out at.
    fn at_most(self, what: String) -> Choice {
        if self == Of::One { Choice::new(what) } else { Choice::new(format!("Up to {what}")) }
    }
}

/// A resolution: Original (the picture's own, `own` high), a common height
/// below it, or any height of your own. `auto`: what a size limit lowers it
/// to while none is chosen; it's called Auto then, and Original keeps the
/// picture whole all the same.
pub(crate) fn resolution(of: Of, own: u32, now: Option<u32>, auto: Option<u32>) -> Menu<Option<u32>> {
    let whole = auto.map(|_| own);
    let mut choices = Vec::new();
    if let Some(h) = auto {
        choices.push((Choice::new("Auto").shown(format!("Auto ({h}p)")).note(format!("{h}p, for the size limit")), None));
    }
    choices.push((of.original(Some(format!("{own}p"))), whole));
    choices.extend(HEIGHTS.into_iter().filter(|&h| h < own).map(|h| (of.at_most(format!("{h}p")), Some(h))));
    let now = now.filter(|&h| h < own).or(now.and(whole));
    Menu {
        now: choices.iter().position(|c| c.1 == now),
        choices,
        number: now.or(auto).unwrap_or(own),
        custom: Custom { unit: "p", range: MIN_HEIGHT.min(own)..=own, note: "any height" },
        // Video sides are even.
        typed: Box::new(move |h| if h >= own { whole } else { Some(h / 2 * 2) }),
    }
}

/// A frame rate: Original (the clip's own), a common rate below it, or any
/// of your own. A size limit never picks it.
pub(crate) fn frame_rate(of: Of, own: u32, now: Option<u32>) -> Menu<Option<u32>> {
    let mut choices = vec![(of.original(Some(format!("{own} fps"))), None)];
    choices.extend(RATES.into_iter().filter(|&f| f < own).map(|f| (of.at_most(format!("{f} fps")), Some(f))));
    let now = now.filter(|&f| f < own);
    Menu {
        now: choices.iter().position(|c| c.1 == now),
        choices,
        number: now.unwrap_or(own),
        custom: Custom { unit: "fps", range: 1..=own.max(1), note: "any frame rate" },
        typed: Box::new(move |f| (f < own).then_some(f)),
    }
}

/// What a clip's quality menu goes by: its own bitrate in the picture it
/// comes out with (in kbps, if it says), whether a size limit lowered that
/// (it's called Auto then), and what each level comes to.
#[derive(Clone, Copy)]
pub(crate) struct Bitrates {
    pub own: Option<u32>,
    pub auto: bool,
    pub levels: [u32; 3],
}

impl Bitrates {
    /// Whether `kbps` is less than it has: only that changes anything.
    fn below(&self, kbps: u32) -> bool {
        self.own.is_none_or(|own| kbps < own)
    }

    /// The levels it can be lowered to, best first.
    fn offered(&self) -> Vec<usize> {
        apart(self.levels).filter(|&i| self.below(self.levels[i])).collect()
    }
}

/// Which of `levels` to offer, best first: two that come to the same (a
/// small picture's) are one, Balanced before the others.
fn apart(levels: [u32; 3]) -> impl Iterator<Item = usize> {
    (0..LEVELS.len()).filter(move |&i| export_ui::level_at(levels, levels[i]) == Some(i))
}

/// One clip's quality: Original (Auto while a size limit lowers it), the
/// levels below that, or any bitrate of your own, each with about how big
/// it makes the file (`size`, by the bitrate; `None`: Original's).
pub(crate) fn quality(now: Quality, b: Bitrates, size: impl Fn(Option<u32>) -> Option<u64>) -> Menu<Quality> {
    let words = |kbps: Option<u32>, bytes: Option<u64>| [kbps.map(mbps), bytes.map(about)].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let first = if b.auto { "Auto" } else { "Original" };
    let first = Choice::new(first).shown(b.own.map_or(first.to_owned(), |k| format!("{first} ({})", mbps(k)))).note(words(b.own, size(None)));
    let mut choices = vec![(first, Quality::Original)];
    let offered = b.offered();
    choices.extend(offered.iter().map(|&i| {
        let (name, k) = (LEVELS[i].0, b.levels[i]);
        (Choice::new(name).shown(format!("{name} ({})", mbps(k))).note(words(Some(k), size(Some(k)))), Quality::Level(i))
    }));
    // At or over what it has (or what fits), it's that.
    let kbps = match now {
        Quality::Original => None,
        Quality::Level(i) => Some(b.levels[i]),
        Quality::Kbps(k) => Some(k),
    }
    .filter(|&k| b.below(k));
    let own = b.own.map(|k| k / 1000);
    Menu {
        now: match kbps {
            None => Some(0),
            Some(k) => offered.iter().position(|&i| b.levels[i] == k).map(|at| at + 1),
        },
        choices,
        number: kbps.or(b.own).map_or(8, |k| (k as f64 / 1000.0).round() as u32).max(1),
        custom: Custom { unit: "Mbps", range: 1..=own.unwrap_or(MAX_MBPS).max(1), note: "any bitrate" },
        typed: Box::new(move |m| if own.is_some_and(|own| m >= own) { Quality::Original } else { Quality::Kbps(m * 1000) }),
    }
}

/// Several clips' quality: a level is worked out for each one's picture.
pub(crate) fn quality_of_many(now: Quality) -> Menu<Quality> {
    let mut choices = vec![(Of::Many.original(None), Quality::Original)];
    choices.extend(LEVELS.iter().enumerate().map(|(i, &(name, _, like))| (Choice::new(name).note(like), Quality::Level(i))));
    Menu {
        now: choices.iter().position(|c| c.1 == now),
        choices,
        number: if let Quality::Kbps(k) = now { (k / 1000).max(1) } else { 8 },
        custom: Custom { unit: "Mbps", range: 1..=MAX_MBPS, note: "the same for every clip" },
        typed: Box::new(|m| Quality::Kbps(m * 1000)),
    }
}

/// How good recordings look, in Mbps (Settings): one of the `levels` for the
/// picture they're recorded in (`None`: its size isn't known yet), or a
/// bitrate of your own.
pub(crate) fn recording_quality(mbps: u32, levels: Option<[u32; 3]>) -> Menu<u32> {
    let choices: Vec<(Choice, u32)> = levels
        .into_iter()
        .flat_map(|l| apart(l).map(move |i| (LEVELS[i].0, l[i])))
        .map(|(name, k)| (Choice::new(name).shown(format!("{name} ({k} Mbps)")).note(format!("{k} Mbps")), k))
        .collect();
    Menu {
        now: choices.iter().position(|c| c.1 == mbps),
        choices,
        number: mbps,
        custom: Custom { unit: "Mbps", range: 1..=MAX_MBPS, note: "any bitrate" },
        typed: Box::new(|m| m),
    }
}

/// A size limit, in MB: none, a common one, or one of your own. `most`:
/// what an upload can take at the most, whatever's chosen: that's its none.
pub(crate) fn size_limit(now: Option<u32>, most: Option<u32>) -> Menu<Option<u32>> {
    let mut choices: Vec<(Choice, Option<u32>)> = Vec::new();
    if most.is_none() {
        choices.push((Choice::new("None"), None));
    }
    choices.extend(SIZES.into_iter().filter(|&s| most.is_none_or(|m| s < m)).map(|s| (Choice::new(format!("{s} MB")), Some(s))));
    if let Some(m) = most {
        choices.push((Choice::new(format!("{m} MB")).note("the most"), None));
    }
    let now = now.filter(|&mb| most.is_none_or(|m| mb < m));
    Menu {
        now: choices.iter().position(|c| c.1 == now),
        choices,
        number: now.or(most).unwrap_or(100),
        custom: Custom { unit: "MB", range: 1..=most.unwrap_or(MAX_MB), note: "any size" },
        typed: Box::new(move |mb| Some(mb).filter(|&mb| most.is_none_or(|m| mb < m))),
    }
}

/// Frame blending: Off, then the rates it can blend from.
pub(crate) struct Blending {
    choices: Vec<(Choice, Option<u32>)>,
    now: usize,
    /// Why there's nothing to blend, when there isn't: it's dimmed then.
    pub why_not: Option<String>,
}

impl Blending {
    /// What it can be when each frame is made of `rates` (whole multiples
    /// of the `out` fps it comes out at), blending from `now`; and what to
    /// say when there are none.
    pub(crate) fn of(rates: &[u32], out: u32, now: Option<u32>, why_not: String) -> Self {
        let mut choices = vec![(Choice::new("Off"), None)];
        choices.extend(rates.iter().map(|&r| (Choice::new(format!("From {r} fps")).note(format!("{} frames in each", r / out.max(1))), Some(r))));
        let now = choices.iter().position(|c| c.1 == now).unwrap_or(0);
        Self { choices, now, why_not: rates.is_empty().then_some(why_not) }
    }

    /// A clip's (`clip`: its own frame rate), brought down to `out` fps.
    pub(crate) fn from(rates: &[u32], out: u32, clip: u32, now: Option<u32>) -> Self {
        Self::of(rates, out, now, Self::why_not(out, clip))
    }

    /// The same for several clips, each blended from all the frames it has:
    /// off or on. `out`: the frame rate they're brought down to, `fastest`
    /// the fastest one's own.
    pub(crate) fn of_many(out: Option<u32>, fastest: u32, on: bool) -> Self {
        let out = out.unwrap_or(fastest);
        let why_not = media::blend_rates(out, f64::from(fastest)).is_empty().then(|| Self::why_not(out, fastest));
        let choices = vec![(Choice::new("Off"), None), (Choice::new("On").note("from all their frames"), Some(u32::MAX))];
        Self { choices, now: usize::from(on && why_not.is_none()), why_not }
    }

    fn why_not(out: u32, clip: u32) -> String {
        if out < clip && clip >= 2 {
            format!("Each frame has to blend at least two: choose {} fps or less", clip / 2)
        } else {
            "Choose a lower frame rate first: the frames left out are blended into the ones that stay".to_owned()
        }
    }

    /// The rate chosen (`None`: Off) and whether it's soft, when one of
    /// them changes.
    pub(crate) fn show(self, ui: &mut egui::Ui, soft: bool) -> Option<(Option<u32>, bool)> {
        let now = self.choices[self.now].1;
        let (choices, rates): (Vec<Choice>, Vec<Option<u32>>) = self.choices.into_iter().unzip();
        let picked = match self.why_not {
            None => blend_menu(ui, &choices, self.now, soft),
            Some(why) => {
                let dimmed = ui.add_enabled_ui(false, |ui| ui_kit::select(ui, "Off", FIELD_W)).inner;
                dimmed.on_disabled_hover_text(why);
                None
            }
        };
        picked.map(|p| match p {
            BlendPick::Rate(i) => (rates[i], soft),
            BlendPick::Soft(soft) => (now, soft),
        })
    }
}

/// What was picked in a [`blend_menu`].
enum BlendPick {
    /// The choice (0: Off).
    Rate(usize),
    Soft(bool),
}

/// Frame blending's menu: Off and the rates it can blend from (`choices`,
/// `now` the one it's at), and under them how the frames in each are
/// weighed.
fn blend_menu(ui: &mut egui::Ui, choices: &[Choice], now: usize, soft: bool) -> Option<BlendPick> {
    let on = now > 0;
    let shown = format!("{}{}", choices[now].label, if on && soft { ", soft" } else { "" });
    let r = ui_kit::select(ui, &shown, FIELD_W);
    let mut out = None;
    ui_kit::menu_popup(&r, false, 240.0, |ui| {
        for (i, c) in choices.iter().enumerate() {
            let mut item = Item::new(c.label.clone()).check(now == i);
            if !c.note.is_empty() {
                item = item.value(c.note.clone());
            }
            if item.show(ui).clicked() {
                out = Some(BlendPick::Rate(i));
            }
        }
        ui_kit::menu_sep(ui);
        for (name, is_soft, note, tip) in [("Even", false, "crisp trails", EVEN_TIP), ("Soft", true, "trails fade out", SOFT_TIP)] {
            if Item::new(name).check(on && soft == is_soft).enabled(on).value(note).tip(tip).show(ui).clicked() {
                out = Some(BlendPick::Soft(is_soft));
            }
        }
    });
    out
}

/// The rates `o`'s frames can be blended from: none unless it has fewer
/// frames than `info`'s clip.
fn blend_rates(info: &ClipInfo, o: &Output) -> Vec<u32> {
    let out = o.frame_rate(info);
    if out < info.fps - 0.5 { media::blend_rates(out.round() as u32, info.fps) } else { Vec::new() }
}

/// The nearest of `rates` to blend from in place of `wanted`: the fastest
/// that's no faster, else the slowest there is.
pub(crate) fn nearest_blend(rates: &[u32], wanted: u32) -> Option<u32> {
    rates.iter().rev().find(|&&r| r <= wanted).or(rates.first()).copied()
}

/// Frame blending stays on when the frame rate changes, or the clip does,
/// from the nearest rate it can still blend from. (With none, it's left as
/// it was, for when there is one again.)
pub(crate) fn settle_blend(info: &ClipInfo, o: &mut Output) {
    let rates = blend_rates(info, o);
    if let Some(b) = o.blend_fps.filter(|_| !rates.is_empty()) {
        o.blend_fps = nearest_blend(&rates, b);
    }
}

/// The most an upload can take, whatever's chosen.
#[derive(Clone, Copy)]
pub(crate) struct Cap {
    pub mb: u32,
    /// As it's set now, the clip goes up as it is, not made again: this
    /// many bytes. (It fits, also where a copy, made to come out a little
    /// under, wouldn't have all its bitrate.)
    pub as_it_is: Option<u64>,
}

/// A clip being made as `edit` says: what it comes out as, and what each
/// choice would make of it.
#[derive(Clone, Copy)]
pub(crate) struct Making<'a> {
    pub info: &'a ClipInfo,
    pub edit: &'a Edit,
    pub cap: Option<Cap>,
}

/// What each row of a clip's settings can be, and is.
struct Rows {
    resolution: Menu<Option<u32>>,
    frame_rate: Menu<Option<u32>>,
    blending: Blending,
    quality: Menu<Quality>,
    size_limit: Menu<Option<u32>>,
}

impl Making<'_> {
    /// `o` as it's made: within the cap, its picture what the size limit
    /// leaves the part that's kept.
    fn made(&self, o: Output) -> Output {
        let max_mb = match self.cap {
            Some(c) => Some(o.max_mb.map_or(c.mb, |mb| mb.min(c.mb))),
            None => o.max_mb,
        };
        Output { max_mb, ..o }.fitted(self.info, self.edit)
    }

    fn as_it_is(&self) -> Option<u64> {
        self.cap.and_then(|c| c.as_it_is)
    }

    /// The clip's bitrates in the picture it comes out with. (The levels
    /// are for the picture asked for: one a size limit lowers has less than
    /// any of them already.)
    pub(crate) fn bitrates(&self) -> Bitrates {
        let (info, edit) = (self.info, self.edit);
        let whole = Output { video_kbps: None, ..self.made(edit.output) };
        let levels = export_ui::levels(info, &edit.output);
        if self.as_it_is().is_some() {
            return Bitrates { own: info.video_kbps, auto: false, levels };
        }
        // Its picture is settled, so without the limit it's what that
        // picture would have.
        let own = whole.video_kbps_for(info, edit);
        let free = Output { max_mb: None, ..whole }.video_kbps_for(info, edit);
        Bitrates { own, auto: whole.max_mb.is_some() && own != free, levels }
    }

    /// About how big it comes out, in bytes, and its picture in words
    /// ("1920×1080 · 60 fps · 15 Mbps").
    pub(crate) fn comes_to(&self) -> (Option<u64>, String) {
        let info = self.info;
        let o = self.made(self.edit.output);
        let (size, fps, kbps, bytes) = match self.as_it_is() {
            Some(bytes) => ((info.width, info.height), info.fps, info.video_kbps, Some(bytes)),
            None => (o.size(info), o.frame_rate(info), o.video_kbps_for(info, self.edit), o.estimate_bytes(info, self.edit)),
        };
        let kbps = kbps.map_or(String::new(), |k| format!(" · {}", mbps(k)));
        (bytes, format!("{}×{} · {fps:.0} fps{kbps}", size.0, size.1))
    }

    /// A size limit decides what it comes out as: a smaller picture, or
    /// less bitrate, than it would have without.
    pub(crate) fn limited(&self) -> bool {
        let (info, o) = (self.info, self.edit.output);
        let made = self.made(o);
        // (Its picture settled, what that would have without the limit.)
        let free = Output { max_mb: None, ..made };
        self.as_it_is().is_none() && made.max_mb.is_some() && (made.size(info).1 < Output { max_mb: None, ..o }.size(info).1 || made.video_kbps_for(info, self.edit) != free.video_kbps_for(info, self.edit))
    }

    /// The size limit it can't come out under however low its quality is
    /// (it's too long for it), in MB.
    pub(crate) fn over_the_limit(&self) -> Option<u32> {
        let mb = self.made(self.edit.output).max_mb?;
        self.comes_to().0.filter(|&b| b > u64::from(mb) << 20).map(|_| mb)
    }

    fn rows(&self) -> Rows {
        let (info, o) = (self.info, self.edit.output);
        let own_h = o.picture(info).1;
        // What a size limit would make of the picture, if it's up to it.
        let auto_h = self.made(Output { height: None, ..o }).size(info).1;
        let auto = Some(auto_h).filter(|&h| h < own_h && self.as_it_is().is_none());
        let bitrates = self.bitrates();
        let size = |kbps: Option<u32>| match (kbps, self.as_it_is()) {
            (None, Some(bytes)) => Some(bytes),
            _ => Output { video_kbps: kbps, ..self.made(o) }.estimate_bytes(info, self.edit),
        };
        let own_fps = info.fps.round() as u32;
        let out = o.frame_rate(info).round() as u32;
        Rows {
            resolution: resolution(Of::One, own_h, o.height, auto),
            frame_rate: frame_rate(Of::One, own_fps, o.fps),
            blending: Blending::from(&blend_rates(info, &o), out, own_fps, o.blend_fps),
            quality: quality(o.video_kbps.map_or(Quality::Original, Quality::Kbps), bitrates, size),
            size_limit: size_limit(o.max_mb, self.cap.map(|c| c.mb)),
        }
    }
}

/// `was` changed to `now` in a form for `info`'s clip: what follows from it.
/// A quality level is that level for the new picture too (Balanced at 720p
/// is less than at 1440p), and frame blending stays on.
fn followed(info: &ClipInfo, was: Output, now: Output) -> Output {
    let mut o = now;
    settle_blend(info, &mut o);
    if o.video_kbps == was.video_kbps
        && let Some(level) = export_ui::level_of(info, &was)
    {
        o.video_kbps = Some(export_ui::levels(info, &o)[level]);
    }
    o
}

/// Which of a clip's settings are shown besides the ones every form has.
pub(crate) struct Form<'a> {
    /// Its menus' ids begin with this: each form keeps its own (a number of
    /// your own typed in one isn't another's).
    pub id: &'a str,
    /// The crop, and where choosing it on the picture is asked for (the
    /// editor's crop tool). `None`: no crop.
    pub crop: Option<&'a mut bool>,
    /// The file's codec and sound tracks. An upload's aren't a choice.
    pub file: bool,
    /// The most it can take, whatever's chosen (an upload). `None`: any.
    pub cap: Option<Cap>,
}

/// The settings of a clip made as `edit` says, a row each.
pub(crate) fn rows(l: &mut List, info: &ClipInfo, edit: &mut Edit, form: Form) {
    let av1 = media::can_export_av1();
    // AV1 where it can't be made (an edit saved on another computer, an AV1
    // clip here) is H.264, as the export makes it.
    if form.file && av1 == Some(false) && edit.output.resolved_codec(info) == VideoCodec::Av1 {
        edit.output.codec = Some(OutputCodec::H264);
    }
    let was = edit.output;
    let mut o = was;
    let id = |what: &str| format!("{}_{what}", form.id);
    let r = Making { info, edit, cap: form.cap }.rows();
    if let Some(on_picture) = form.crop {
        l.row(Row::new("Crop").kid(), |ui| crop_menu(ui, info, &mut o.crop, on_picture));
    }
    if let (Some(h), _) = l.row(Row::new("Resolution").kid(), |ui| r.resolution.show(ui, &id("height"))) {
        o.height = h;
    }
    if let (Some(f), _) = l.row(Row::new("Frame rate").kid(), |ui| r.frame_rate.show(ui, &id("fps"))) {
        o.fps = f;
    }
    let soft = o.blend_shape == BlendShape::Soft;
    if let (Some((from, soft)), _) = l.row(blend_row(), |ui| r.blending.show(ui, soft)) {
        o.blend_fps = from;
        o.blend_shape = shape(soft);
    }
    if let (Some(q), _) = l.row(Row::new("Quality").kid(), |ui| r.quality.show(ui, &id("kbps"))) {
        o.video_kbps = match q {
            Quality::Original => None,
            Quality::Level(i) => Some(export_ui::levels(info, &o)[i]),
            Quality::Kbps(k) => Some(k),
        };
    }
    if let (Some(mb), _) = l.row(Row::new("Size limit").tip("Size limit", LIMIT_ABOUT).kid(), |ui| r.size_limit.show(ui, &id("size"))) {
        o.max_mb = mb;
    }
    if form.file {
        if let Some(codecs) = Codecs::of(info.codec, av1)
            && let (Some(c), _) = l.row(Row::new("Codec").kid(), |ui| codecs.show(ui, &id("codec"), o.codec))
        {
            o.codec = c;
        }
        if edit.tracks.len() > 1 {
            l.row(Row::new("Sound").kid(), |ui| {
                let opts = [
                    Seg { icon: None, label: "All tracks", tip: Some("The mix, then each source on its own track, to rebalance later") },
                    Seg { icon: None, label: "Mix only", tip: Some("Just what you hear: smaller, and some apps only play one track anyway") },
                ];
                if let Some(i) = ui_kit::segmented_opts(ui, id("sound"), &opts, usize::from(o.mix_only), Some(FIELD_W), true) {
                    o.mix_only = i == 1;
                }
            });
        }
    }
    if o != was {
        edit.output = followed(info, was, o);
        // What was drawn before the change (the size above) shows it too.
        l.ui.ctx().request_repaint();
    }
}

/// Frame blending's row, the same everywhere.
pub(crate) fn blend_row() -> Row<'static> {
    Row::new("Frame blending").tip("Frame blending", BLEND_ABOUT).kid()
}

pub(crate) fn shape(soft: bool) -> BlendShape {
    if soft { BlendShape::Soft } else { BlendShape::Even }
}

/// The codecs a clip can be made in, side by side: the one it's in is just
/// that ("H.264", not "Original"), unless it's neither of the two.
pub(crate) struct Codecs {
    /// Each name with what it sets (`None`: the clip's own kept).
    opts: Vec<(&'static str, Option<OutputCodec>)>,
    /// AV1 can't be made here: dimmed.
    no_av1: bool,
}

impl Codecs {
    /// For a clip in `own`, where AV1 can be made (`av1`; `None`: not found
    /// out yet, as it is just after starting). `None`: nothing to choose.
    pub(crate) fn of(own: VideoCodec, av1: Option<bool>) -> Option<Self> {
        let can = av1 == Some(true);
        let (h264, to_av1) = (("H.264", Some(OutputCodec::H264)), ("AV1", Some(OutputCodec::Av1)));
        let opts = match own {
            VideoCodec::H264 if can => vec![("H.264", None), to_av1],
            VideoCodec::H264 => return None,
            VideoCodec::Av1 => vec![h264, ("AV1", None)],
            VideoCodec::Other if can => vec![("Original", None), h264, to_av1],
            VideoCodec::Other => vec![("Original", None), h264],
        };
        Some(Self { opts, no_av1: own == VideoCodec::Av1 && av1 == Some(false) })
    }

    /// Several clips': `own` when they're all in one, else each in its own.
    pub(crate) fn of_many(own: Option<VideoCodec>, av1: Option<bool>) -> Option<Self> {
        match own {
            Some(own) => Self::of(own, av1),
            None => Self::of(VideoCodec::Other, av1),
        }
    }

    /// Which one `codec` is. (The clip's own by name is its own.)
    fn at(&self, codec: Option<OutputCodec>) -> usize {
        let name = match codec {
            None => return self.opts.iter().position(|o| o.1.is_none()).unwrap_or(0),
            Some(OutputCodec::H264) => "H.264",
            Some(OutputCodec::Av1) => "AV1",
        };
        self.opts.iter().position(|o| o.0 == name).unwrap_or(0)
    }

    /// Drawn at `now`. The one picked, when it changes.
    pub(crate) fn show(&self, ui: &mut egui::Ui, id: &str, now: Option<OutputCodec>) -> Option<Option<OutputCodec>> {
        let segs: Vec<Seg> = self
            .opts
            .iter()
            .map(|&(label, _)| Seg {
                icon: None,
                label,
                tip: match label {
                    "AV1" if self.no_av1 => Some("No AV1 encoder works on this computer"),
                    "AV1" => Some("Smaller files for the same quality, on newer devices"),
                    "H.264" => Some("Plays everywhere"),
                    _ => Some("Its own codec, where nothing else changes its video"),
                },
            })
            .collect();
        // Two share the menus' width; three take what they need.
        let full = (segs.len() == 2).then_some(FIELD_W);
        ui_kit::segmented_each(ui, id, &segs, self.at(now), full, |i| !(self.no_av1 && self.opts[i].0 == "AV1")).map(|i| self.opts[i].1)
    }
}

/// The part of the picture kept: all of it, a common shape, or one of your
/// own, adjusted on the picture (`on_picture`: asked for).
fn crop_menu(ui: &mut egui::Ui, info: &ClipInfo, crop: &mut Option<Crop>, on_picture: &mut bool) {
    let now = crop.and_then(|c| c.within(info.width, info.height));
    let shown = match now {
        None => "None".to_owned(),
        Some(c) => match common_ratio(c.w, c.h) {
            Some(i) => format!("{}:{} ({}×{})", RATIOS[i].0, RATIOS[i].1, c.w, c.h),
            None => format!("{}×{}", c.w, c.h),
        },
    };
    let r = ui_kit::select(ui, &shown, FIELD_W);
    ui_kit::menu_popup(&r, false, 240.0, |ui| {
        if Item::new("None").check(now.is_none()).value("the whole picture").show(ui).clicked() {
            *crop = None;
        }
        // Each shape the biggest it can be, where the crop is (else in the
        // middle); not one the picture already is.
        let centre = now.map_or((info.width as f64 / 2.0, info.height as f64 / 2.0), |c| c.centre());
        for (i, &(w, h, note)) in RATIOS.iter().enumerate() {
            let Some(c) = Crop::largest(info.width, info.height, w, h, centre).within(info.width, info.height) else { continue };
            if Item::new(format!("{w}:{h}")).check(now.and_then(|c| common_ratio(c.w, c.h)) == Some(i)).value(note).show(ui).clicked() {
                *crop = Some(c);
            }
        }
        ui_kit::menu_sep(ui);
        if Item::new("Adjust on the picture…").icon(egui_phosphor::regular::CROP).keys(Some(vec!["C".into()])).tip("Drag its corners and move it over the picture").show(ui).clicked() {
            *on_picture = true;
        }
    });
}

/// Back to how it is with nothing chosen: at the end of the settings'
/// heading, dimmed when there's nothing to put back.
pub(crate) fn reset(ui: &mut egui::Ui, changed: bool) -> bool {
    Btn::ghost("Reset").small().enabled(changed).show(ui).clicked()
}

// --- What it comes to ---

/// What a [`size_card`] says.
pub(crate) struct Sizes<'a> {
    /// What the two are: "Now" and "After", or "Clip" and "Upload".
    pub names: [&'a str; 2],
    pub now: Option<u64>,
    pub after: Option<u64>,
    /// `after` is worked out, not known: "~111 MB".
    pub about: bool,
    /// What it comes out as, or what's wrong with it (`trouble`).
    pub words: &'a str,
    pub trouble: bool,
    /// Why, where it isn't plain.
    pub why: Option<&'a str>,
    /// How far in from its edges it is: as the rows under it are.
    pub pad: f32,
}

/// "73% smaller": how much less `after` is than `now`, when it's less.
fn less(now: Option<u64>, after: Option<u64>) -> Option<String> {
    let (now, after) = (now?, after?);
    let percent = ((now.saturating_sub(after)) as f64 / now.max(1) as f64 * 100.0).round() as u32;
    (percent > 0).then(|| format!("{percent}% smaller"))
}

/// An estimated size: "~111 MB".
fn about(bytes: u64) -> String {
    format!("~{}", human_bytes(bytes))
}

/// What making the clip again comes to: its size now and after, as a bar
/// each to compare at a glance, and what it comes out as in words. Always
/// above the settings, in the same place.
pub(crate) fn size_card(ui: &mut egui::Ui, id: &str, s: &Sizes) {
    let p = theme::pal(ui);
    let id = egui::Id::new(("size_card", id));
    // Set off from the dialog in light too, where a list's white isn't.
    let fill = if p.dark { p.raise } else { p.well };
    let frame = egui::Frame::new().fill(fill).corner_radius(ui_kit::CARD_RADIUS).inner_margin(egui::Margin::symmetric(s.pad as i8, 11));
    ui_kit::eased_frame(ui, id, frame, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        let name_font = theme::font(13.0, W::Regular);
        let amount_font = theme::font(13.0, W::Semibold);
        let painter = ui.painter().clone();
        let measure = |t: &str, f: &egui::FontId| painter.layout_no_wrap(t.to_owned(), f.clone(), p.text).size().x;
        let amounts = [s.now.map(human_bytes), s.after.map(if s.about { about } else { human_bytes })].map(|a| a.unwrap_or("…".to_owned()));
        let name_w = s.names.iter().map(|n| measure(n, &name_font)).fold(0.0, f32::max) + 14.0;
        // Room for any size, so the bars keep their length as it changes.
        let amount_w = amounts.iter().map(|a| measure(a, &amount_font)).fold(measure("~888 MB", &amount_font), f32::max) + 14.0;
        let most = s.now.max(s.after).unwrap_or(0).max(1) as f32;
        for (i, (bytes, color)) in [(s.now, p.text3), (s.after, p.text)].into_iter().enumerate() {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
            let y = r.center().y;
            ui.painter().text(Pos2::new(r.left(), y), Align2::LEFT_CENTER, s.names[i], name_font.clone(), p.text2);
            ui.painter().text(Pos2::new(r.right(), y), Align2::RIGHT_CENTER, &amounts[i], amount_font.clone(), if i == 0 { p.text2 } else { p.text });
            let track = Rect::from_min_max(Pos2::new(r.left() + name_w, y - 3.0), Pos2::new(r.right() - amount_w, y + 3.0));
            ui.painter().rect_filled(track, 3, p.meter_bg);
            let share = theme::value(ui.ctx(), id.with(i), bytes.map_or(0.0, |b| b as f32 / most), theme::NORMAL);
            if share > 0.0 {
                // Never thinner than it's round.
                let w = (track.width() * share).clamp(6.0_f32.min(track.width()), track.width());
                ui.painter().rect_filled(Rect::from_min_size(track.min, vec2(w, track.height())), 3, color);
            }
        }
        ui.add_space(6.0);
        let small = theme::font(12.5, W::Regular);
        let words = |ui: &mut egui::Ui, text: &str, color| ui.add(egui::Label::new(egui::RichText::new(text).font(small.clone()).color(color)).wrap());
        // How much smaller, at the end of the first line of words: drawn
        // beside them, so nothing under them moves when it comes and goes.
        let line = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 0.0));
        let less = less(s.now, s.after).filter(|_| !s.trouble);
        let room = line.width() - less.as_ref().map_or(0.0, |t| measure(t, &small) + 12.0);
        ui.allocate_ui_with_layout(vec2(room, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| words(ui, s.words, if s.trouble { p.warn } else { p.text3 }));
        if let Some(less) = less {
            ui.painter().text(line.right_top(), Align2::RIGHT_TOP, less, small.clone(), p.text3);
        }
        if let Some(why) = s.why {
            ui.add_space(4.0);
            words(ui, why, p.text3);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minute of 1440p at 240 fps, 48 Mbit/s, with two sources.
    fn clip(secs: f64) -> ClipInfo {
        let sound = |index, title: &str| media::AudioStream { index, title: Some(title.into()), in_mix: true };
        ClipInfo {
            duration: secs,
            fps: 240.0,
            width: 2560,
            height: 1440,
            codec: VideoCodec::H264,
            video_kbps: Some(48_000),
            audio: vec![sound(0, "Mix"), sound(1, "Desktop"), sound(2, "Microphone")],
            id: None,
            bt601: false,
        }
    }

    fn made(info: &ClipInfo, output: Output) -> Edit {
        Edit { output, ..Edit::new(info) }
    }

    /// With nothing chosen, every row says what the clip is, and offers
    /// only what's less.
    #[test]
    fn as_recorded() {
        let info = clip(60.0);
        let edit = made(&info, Output::default());
        let r = Making { info: &info, edit: &edit, cap: None }.rows();
        assert_eq!(r.resolution.shown(), "Original (1440p)");
        assert_eq!(r.resolution.names(), ["Original", "1080p", "720p", "480p", "360p"]);
        assert_eq!(r.frame_rate.shown(), "Original (240 fps)");
        assert_eq!(r.frame_rate.names(), ["Original", "120 fps", "60 fps", "30 fps", "24 fps"]);
        assert_eq!(r.quality.shown(), "Original (48 Mbps)");
        assert_eq!(r.size_limit.shown(), "None");
        assert!(r.blending.why_not.is_some_and(|w| w.starts_with("Choose a lower frame rate first")), "nothing to blend yet");
        // High is over the clip's own (90 Mbps at 240 fps), so it's not one
        // of its choices.
        assert_eq!(r.quality.names(), ["Original", "Balanced", "Low"]);
    }

    /// Every choice sets what it says, and a number typed is one of your
    /// own, or the clip's own when it's no less.
    #[test]
    fn choices_and_numbers() {
        let h = resolution(Of::One, 1440, Some(720), None);
        assert_eq!((h.shown(), h.pick("Original"), h.pick("1080p")), ("720p".to_owned(), None, Some(1080)));
        assert_eq!(((h.typed)(901), (h.typed)(1440), (h.typed)(2000)), (Some(900), None, None), "even, and the picture's own is Original");
        assert_eq!(resolution(Of::One, 1440, Some(900), None).shown(), "900 p");
        assert_eq!(resolution(Of::One, 1080, Some(1440), None).shown(), "Original (1080p)", "kept from a bigger clip");
        let f = frame_rate(Of::One, 240, Some(60));
        assert_eq!((f.shown(), f.pick("Original"), (f.typed)(100), (f.typed)(240)), ("60 fps".to_owned(), None, Some(100), None));
        // Several clips: at most this, each one's own said as that.
        let many = resolution(Of::Many, 1440, Some(1080), None);
        assert_eq!((many.shown(), many.names()[0]), ("Up to 1080p".to_owned(), "Original"));
        assert_eq!(resolution(Of::Many, 1440, None, None).shown(), "Original", "no one height to say");
    }

    /// A size limit that decides says so: Auto, and what it comes to.
    /// Original can be kept all the same.
    #[test]
    fn a_size_limit_says_what_it_does() {
        let info = clip(60.0);
        let edit = made(&info, Output { max_mb: Some(50), ..Default::default() });
        let r = Making { info: &info, edit: &edit, cap: None }.rows();
        assert_eq!(r.size_limit.shown(), "50 MB");
        assert_eq!(r.resolution.shown(), "Auto (720p)");
        assert_eq!(r.resolution.pick("Original"), Some(1440), "kept whole");
        assert!(r.quality.shown().starts_with("Auto (5."), "{}", r.quality.shown());
        assert_eq!(r.frame_rate.shown(), "Original (240 fps)", "never lowered by itself");
        // The picture kept whole: Auto's still there to go back to.
        let edit = made(&info, Output { height: Some(1440), ..edit.output });
        let r = Making { info: &info, edit: &edit, cap: None }.rows();
        assert_eq!((r.resolution.shown().as_str(), r.resolution.pick("Auto")), ("Original (1440p)", None));
        // A limit that changes nothing: Original, not Auto.
        let edit = made(&info, Output { max_mb: Some(500), ..Default::default() });
        let r = Making { info: &info, edit: &edit, cap: None }.rows();
        assert_eq!((r.resolution.shown().as_str(), r.quality.shown().as_str()), ("Original (1440p)", "Original (48 Mbps)"));
        // Ten minutes in 10 MB: too long for it, however it looks.
        let long = clip(600.0);
        let edit = made(&long, Output { max_mb: Some(10), ..Default::default() });
        assert_eq!(Making { info: &long, edit: &edit, cap: None }.over_the_limit(), Some(10));
        let short = Edit { end: 10.0, ..edit };
        assert_eq!(Making { info: &long, edit: &short, cap: None }.over_the_limit(), None, "ten seconds of it fit");
    }

    /// An upload's most is there without being chosen, and is no size limit
    /// of your own. A clip that goes up as it is says what it is.
    #[test]
    fn an_uploads_most() {
        let m = size_limit(None, Some(100));
        assert_eq!(m.names(), ["10 MB", "20 MB", "50 MB", "100 MB"]);
        assert_eq!((m.shown(), m.pick("100 MB"), m.pick("50 MB")), ("100 MB".to_owned(), None, Some(50)));
        assert_eq!(((m.typed)(100), (m.typed)(35)), (None, Some(35)));
        assert_eq!(size_limit(Some(35), Some(100)).shown(), "35 MB");
        let info = clip(60.0);
        let edit = made(&info, Output { mix_only: true, ..Default::default() });
        let capped = Making { info: &info, edit: &edit, cap: Some(Cap { mb: 100, as_it_is: None }) };
        assert_eq!(capped.rows().quality.shown(), "Auto (12 Mbps)", "353 MB as recorded");
        let short = clip(16.0);
        let edit = made(&short, Output { mix_only: true, ..Default::default() });
        let as_it_is = Making { info: &short, edit: &edit, cap: Some(Cap { mb: 100, as_it_is: Some(95 << 20) }) };
        assert_eq!(as_it_is.rows().quality.shown(), "Original (48 Mbps)", "95 MB goes up whole");
        assert_eq!(as_it_is.comes_to(), (Some(95 << 20), "2560×1440 · 240 fps · 48 Mbps".to_owned()));
    }

    /// Blending is from whole multiples of the frame rate, stays on as that
    /// changes, and says why when there's nothing to blend.
    #[test]
    fn blending_follows_the_frame_rate() {
        let info = clip(60.0);
        let at = |o: Output| {
            let edit = made(&info, o);
            Making { info: &info, edit: &edit, cap: None }.rows().blending
        };
        let sixty = Output { fps: Some(60), blend_fps: Some(240), ..Default::default() };
        let b = at(sixty);
        assert!(b.why_not.is_none());
        let labels: Vec<&str> = b.choices.iter().map(|c| c.0.label.as_str()).collect();
        assert_eq!((labels, b.now), (vec!["Off", "From 120 fps", "From 180 fps", "From 240 fps"], 3));
        assert_eq!(b.choices[3].0.note, "4 frames in each");
        let to = |fps: Option<u32>| followed(&info, sixty, Output { fps, ..sixty }).blend_fps;
        assert_eq!((to(Some(30)), to(Some(50))), (Some(240), Some(200)), "50 fps has no 240: the nearest under it");
        assert_eq!(to(None), Some(240), "kept for when there's something to blend");
        assert!(at(Output { fps: Some(200), ..sixty }).why_not.is_some_and(|w| w.contains("120 fps or less")));
        // Another clip: 144 fps has no 240 either.
        let other = ClipInfo { fps: 144.0, ..clip(60.0) };
        let mut o = sixty;
        settle_blend(&other, &mut o);
        assert_eq!(o.blend_fps, Some(120));
        // Several clips: off or on.
        assert_eq!(Blending::of_many(Some(60), 240, true).now, 1);
        assert!(Blending::of_many(None, 240, true).why_not.is_some());
    }

    /// A level is that level for whatever picture it comes out with; a
    /// bitrate of your own stays what it is.
    #[test]
    fn levels_follow_the_picture() {
        let info = clip(60.0);
        let levels = |o: Output| export_ui::levels(&info, &o);
        let balanced = Output { video_kbps: Some(levels(Output::default())[1]), ..Default::default() };
        let small = followed(&info, balanced, Output { height: Some(720), ..balanced });
        assert_eq!(small.video_kbps, Some(levels(Output { height: Some(720), ..Default::default() })[1]));
        assert!(small.video_kbps < balanced.video_kbps);
        assert_eq!(followed(&info, small, Output { height: None, ..small }), balanced, "and back");
        // A crop has fewer pixels too.
        let crop = Some(Crop::largest(2560, 1440, 1, 1, (1280.0, 720.0)));
        assert!(followed(&info, balanced, Output { crop, ..balanced }).video_kbps < balanced.video_kbps);
        // A size limit that comes and goes leaves it that level.
        let limited = followed(&info, balanced, Output { max_mb: Some(20), ..balanced });
        assert_eq!(limited.video_kbps, balanced.video_kbps);
        let edit = made(&info, limited);
        assert!(Making { info: &info, edit: &edit, cap: None }.rows().quality.shown().starts_with("Auto ("), "less than any level fits");
        let own = Output { video_kbps: Some(11_000), ..Default::default() };
        assert_eq!(followed(&info, own, Output { height: Some(720), ..own }).video_kbps, Some(11_000));
    }

    /// Quality says what each choice comes to, and leaves out levels that
    /// are the same.
    #[test]
    fn quality_says_its_size() {
        let b = Bitrates { own: Some(48_000), auto: false, levels: [30_000, 15_000, 8_000] };
        let size = |k: Option<u32>| Some(u64::from(k.unwrap_or(48_000)) * 1000 / 8 * 60);
        let m = quality(Quality::Level(1), b, size);
        assert_eq!((m.shown().as_str(), m.choices[2].0.note.as_str()), ("Balanced (15 Mbps)", "15 Mbps · ~107 MB"));
        assert_eq!((m.pick("Original"), m.pick("Low")), (Quality::Original, Quality::Level(2)));
        assert_eq!(((m.typed)(20), (m.typed)(48)), (Quality::Kbps(20_000), Quality::Original));
        assert_eq!(quality(Quality::Kbps(20_000), b, size).shown(), "20 Mbps");
        assert_eq!(quality(Quality::Kbps(60_000), b, size).shown(), "Original (48 Mbps)", "no more than it has");
        // A size limit leaves it 9 Mbps: only Low is under that.
        let tight = Bitrates { own: Some(9_000), auto: true, ..b };
        let m = quality(Quality::Level(1), tight, size);
        assert_eq!((m.shown().as_str(), m.names()), ("Auto (9 Mbps)", vec!["Auto", "Low"]));
        // A tiny picture's Balanced and Low are both 2 Mbps.
        let tiny = Bitrates { own: Some(12_000), auto: false, levels: [3_000, 2_000, 2_000] };
        assert_eq!(quality(Quality::Level(2), tiny, size).names(), ["Original", "High", "Balanced"]);
        assert_eq!(quality(Quality::Level(2), tiny, size).shown(), "Balanced (2 Mbps)");
        assert_eq!(quality_of_many(Quality::Level(2)).shown(), "Low");
    }

    /// Settings' quality: the levels for the picture recorded, or a bitrate
    /// of your own; only that until the picture's size is known.
    #[test]
    fn recordings_quality() {
        let m = recording_quality(15, Some([30, 15, 8]));
        assert_eq!((m.shown().as_str(), m.names()), ("Balanced (15 Mbps)", vec!["High", "Balanced", "Low"]));
        assert_eq!((m.pick("High"), (m.typed)(42)), (30, 42));
        assert_eq!(recording_quality(42, Some([30, 15, 8])).shown(), "42 Mbps");
        assert_eq!(recording_quality(2, Some([4, 2, 2])).names(), ["High", "Balanced"]);
        let unknown = recording_quality(15, None);
        assert_eq!((unknown.shown().as_str(), unknown.names().len()), ("15 Mbps", 0));
    }

    /// The codec a clip's in goes by its name; choosing it is choosing
    /// nothing.
    #[test]
    fn codecs_by_name() {
        let names = |c: &Codecs| c.opts.iter().map(|o| o.0).collect::<Vec<_>>();
        assert!(Codecs::of(VideoCodec::H264, Some(false)).is_none() && Codecs::of(VideoCodec::H264, None).is_none(), "nothing to choose");
        let h264 = Codecs::of(VideoCodec::H264, Some(true)).unwrap();
        assert_eq!((names(&h264), h264.at(None), h264.at(Some(OutputCodec::H264)), h264.at(Some(OutputCodec::Av1))), (vec!["H.264", "AV1"], 0, 0, 1));
        assert_eq!(h264.opts[0].1, None);
        let av1 = Codecs::of(VideoCodec::Av1, Some(false)).unwrap();
        assert!((av1.at(None), av1.at(Some(OutputCodec::H264)), av1.no_av1) == (1, 0, true), "it says why it can't be AV1 here");
        assert_eq!(names(&Codecs::of_many(None, Some(true)).unwrap()), ["Original", "H.264", "AV1"]);
    }

    #[test]
    fn how_much_smaller() {
        assert_eq!(less(Some(400), Some(100)), Some("75% smaller".to_owned()));
        assert_eq!(less(Some(400), Some(400)), None);
        assert_eq!(less(Some(400), Some(500)), None, "bigger: the numbers say it");
        assert_eq!(less(None, Some(500)), None);
    }
}
