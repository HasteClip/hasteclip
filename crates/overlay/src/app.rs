//! The overlay: a window over the game that's only there while it's open, or
//! while there's something to tell.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, Id, Key, Rect, Sense, Stroke, StrokeKind, TextureOptions, Ui, Vec2, pos2, vec2};
use egui_phosphor::fill;
use serde_json::{Value, json};

use crate::config::Config;
use crate::control::{Client, Event, Sound, State};
use crate::lang::{self, tr};
use crate::later::{self, Job, Later};
use crate::library::{self, Item, Kind, Mark, MarkKind, Times};
use crate::player::Player;
use crate::replay;
use crate::theme::{self, Look, Win, button, button_width, clock, cover, glyph, icon, icon_button, line, menu_row, solid, text};
use crate::thumbs::Thumbs;
use crate::view::{Act, Live, View};
use crate::watch::{self, Found};
use crate::win::{self, Cmd, Hotkey, Place};

/// Everything is laid out for a screen this high, and drawn bigger or
/// smaller on others.
const SCREEN_H: f32 = 900.0;
const BAR_H: f32 = 52.0;
/// The bar floats this far from the screen's edges.
const MARGIN: f32 = 14.0;
/// What just happened goes back this many seconds at first, some 6 MB for
/// each: few are there at once. More is brought when it's looked for (see
/// [`reach`]).
const REPLAY_SECS: u32 = 15;
const TOAST: Vec2 = vec2(330.0, 70.0);
const TOAST_GAP: f32 = 10.0;
const TOAST_SECS: f32 = 5.0;
/// Pictures are decoded this wide, except fullscreen.
const PLAYER_WIDTH: u32 = 1280;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Hidden,
    /// Only toasts, in a corner: the game keeps the mouse and keyboard.
    Toasts(usize),
    Open,
}

struct Toast {
    title: String,
    text: String,
    icon: &'static str,
    item: Option<Item>,
    since: Instant,
}

/// Something slow, done.
enum Done {
    Copied,
    Failed(String),
}

/// What just happened, on its way.
struct Coming {
    found: Receiver<Result<PathBuf, String>>,
    asked: Instant,
    /// How many seconds; `None`: all that's kept.
    secs: Option<u32>,
    /// It's to go on from what's in view; else it's shown from its end.
    carry_on: bool,
}

/// A screen to show the overlay on.
struct Screen {
    id: String,
    place: Place,
}

pub struct App {
    window: win::Window,
    mode: Mode,
    /// What had the keyboard before, to give it back.
    before: Option<win::Window>,
    opened: Instant,
    screen: Vec2,
    /// Pixels to a point, by the height of the screen it's on.
    scale: f32,
    cmds: Receiver<Cmd>,
    client: Client,
    state: Option<State>,
    config: Config,
    lib: Option<PathBuf>,
    found: Option<Receiver<Found>>,
    items: Vec<Item>,
    /// Files made here, which aren't news.
    ours: Vec<PathBuf>,
    thumbs: Thumbs,
    view: Option<View>,
    times: Option<Times>,
    w_player: Win,
    w_library: Win,
    w_scenes: Win,
    w_sound: Win,
    kind: Option<Kind>,
    game: Option<String>,
    deleting: Option<Item>,
    /// A fader being dragged: the sound and where it is, till HasteClip says so.
    fader: Option<(String, f32, Instant)>,
    /// Waiting for the keys of a new shortcut.
    picking_key: bool,
    picking_screen: bool,
    picking_language: bool,
    screens: Vec<Screen>,
    /// Where the overlay was put, open.
    at: Option<Place>,
    coming: Option<Coming>,
    /// The moments marked in what just happened: they stay as it's brought
    /// anew, and go into the clip that's cut from it.
    marked: Vec<Instant>,
    /// Clipping was turned on then (`None`: before the overlay looked).
    clipping_since: Option<Instant>,
    toasts: Vec<Toast>,
    jobs: (Sender<Done>, Receiver<Done>),
    later: Later,
    finished: later::Finished,
    /// What can be done about the cuts that are still to be made.
    later_menu: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext, cmds: Receiver<Cmd>) -> anyhow::Result<Self> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let RawWindowHandle::Win32(h) = cc.window_handle()?.as_raw() else { anyhow::bail!("not a window") };
        let window = win::Window(h.hwnd.get());
        theme::install(&cc.egui_ctx);
        let wake = |ctx: &egui::Context| {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let config = Config::load();
        win::set_hotkey(Hotkey::parse(&config.hotkey).unwrap_or(Hotkey::DEFAULT));
        window.no_border();
        if cfg!(not(debug_assertions)) || std::env::var_os("HASTECLIP_OVERLAY_SEEN").is_none() {
            window.hide_from_capture(true);
        }
        let lib = library::folder();
        let (later, finished) = later::start(crate::config::local_dir(), lib.as_deref(), later::in_own_program, wake(&cc.egui_ctx));
        Ok(Self {
            window,
            mode: Mode::Hidden,
            before: None,
            opened: Instant::now(),
            screen: Vec2::ZERO,
            scale: 1.0,
            cmds,
            client: Client::start(wake(&cc.egui_ctx)),
            state: None,
            config,
            found: lib.clone().map(|l| watch::start(l, wake(&cc.egui_ctx))),
            lib,
            items: Vec::new(),
            ours: later.names(),
            thumbs: Thumbs::new(&cc.egui_ctx),
            view: None,
            times: None,
            w_player: Win::new(vec2(978.0, 770.0)),
            w_library: Win::new(vec2(1080.0, 720.0)),
            w_scenes: Win::new(vec2(340.0, 460.0)),
            w_sound: Win::new(vec2(400.0, 380.0)),
            kind: None,
            game: None,
            deleting: None,
            fader: None,
            picking_key: false,
            picking_screen: false,
            picking_language: false,
            screens: Vec::new(),
            at: None,
            coming: None,
            marked: Vec::new(),
            clipping_since: None,
            toasts: Vec::new(),
            jobs: channel(),
            later,
            finished,
            later_menu: false,
        })
    }

    // The window, over the game or gone.

    fn open(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Open {
            return;
        }
        let before = win::in_front();
        self.before = (before != self.window).then_some(before);
        self.mode = Mode::Open;
        self.opened = Instant::now();
        ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(false));
        self.screens = capture::list_screens().into_iter().filter_map(|s| Some(Screen { place: place(capture::display_bounds(&s.id)?), id: s.id })).collect();
        // Asked once; after that it's the bar's button.
        self.picking_screen = self.config.screen.is_none() && self.screens.len() > 1;
        let mut at = self.shown_on(before);
        // A pixel more than the screen: some graphics drivers take a window
        // of exactly its size for a fullscreen game, and nothing shows
        // through it then.
        at.h += 1;
        self.scale = at.h as f32 / SCREEN_H;
        self.window.show(at, true);
        self.at = Some(at);
        // What just happened first of all, unless something's being cut.
        if self.view.as_ref().is_none_or(|v| v.cut.is_none()) && self.can_replay() {
            self.what_happened(Some(REPLAY_SECS), false);
        } else if self.view.is_none() && !self.w_library.open {
            self.w_library.open = true;
        }
        ctx.request_repaint();
    }

    /// The screen for the overlay: the one chosen, if it's there; else the
    /// one `w` (the game) is on.
    fn shown_on(&self, w: win::Window) -> Place {
        self.config.screen.as_deref().filter(|id| !id.is_empty()).and_then(capture::display_bounds).map_or_else(|| win::screen_of(w), place)
    }

    fn move_to(&mut self, screen: String) {
        self.config.screen = Some(screen);
        self.config.save();
        self.picking_screen = false;
        let mut at = self.shown_on(self.before.unwrap_or(win::desktop()));
        at.h += 1;
        self.scale = at.h as f32 / SCREEN_H;
        self.window.show(at, false);
        self.at = Some(at);
    }

    // What just happened.

    fn can_replay(&self) -> bool {
        self.lib.is_some() && self.state.as_ref().is_some_and(|s| s.clipping || s.recording)
    }

    /// How far back from now there's something to see, as far as is known.
    fn kept(&self) -> f64 {
        let Some(s) = &self.state else { return 0.0 };
        if s.recording {
            s.recording_secs.min(s.clip_secs)
        } else if !s.clipping {
            0.0
        } else {
             self.clipping_since.map_or(s.clip_secs, |t| t.elapsed().as_secs_f64().min(s.clip_secs))
        }
    }

    /// Have the last `secs` of what's kept (`None`: all of it) brought to look
    /// through: from now back, or (`carry_on`) from where what's in view is.
    fn what_happened(&mut self, secs: Option<u32>, carry_on: bool) {
        let (Some(s), Some(lib)) = (self.state.clone(), self.lib.clone()) else { return };
        if self.coming.is_some() {
            self.w_player.open = true;
            return;
        }
        let (tx, found) = channel();
        // Something else may be looked at by the time it's there.
        let hand_over = move |found: anyhow::Result<PathBuf>| {
            if let Err(e) = tx.send(found.map_err(|e| format!("{e:#}")))
                && let Ok(path) = e.0
            {
                replay::let_go(|p| p == path);
            }
        };
        let secs = secs.filter(|n| (*n as f64) < s.clip_secs);
        if s.recording {
            // It's on disk already.
            std::thread::spawn(move || {
                hand_over(replay::from_recording(&lib, s.recording_secs, secs.map_or(s.clip_secs, f64::from)));
            });
        } else {
            let Some(answer) = self.client.ask_back(json!({"do": "look_back", "secs": secs.unwrap_or(0)})) else { return };
            std::thread::spawn(move || hand_over(replay::in_memory(&answer)));
        }
        self.coming = Some(Coming { found, asked: Instant::now(), secs, carry_on });
        self.w_player.open = true;
        self.w_library.open = false;
        if !self.view.as_ref().is_some_and(|v| v.live.is_some()) {
            self.view = None;
        }
    }

    fn replay_came(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.coming else { return };
        ctx.request_repaint_after(Duration::from_millis(30));
        let Ok(found) = c.found.try_recv() else { return };
        let (asked, secs, carry_on) = (c.asked, c.secs, c.carry_on);
        self.coming = None;
        // Closed meanwhile, or something else is looked at by now.
        if self.mode != Mode::Open || !self.w_player.open || self.view.as_ref().is_some_and(|v| v.live.is_none()) {
            self.let_go();
            return;
        }
        let item = found.and_then(|p| library::single(self.lib.as_deref().unwrap_or(Path::new("")), &p).ok_or_else(|| "gone".to_owned()));
        match item {
            Ok(i) => {
                let speed = self.view.as_ref().and_then(|v| v.player.as_ref()).map_or(1.0, Player::speed);
                let full = self.view.as_ref().is_some_and(|v| v.full);
                let mut v = self.load(ctx, &i, full, speed);
                let (d, kept) = (v.duration(), self.kept());
                // Shorter than was asked for: there's no more.
                let all = kept <= d + 1.0 || secs.is_none_or(|n| d < n as f64 - 3.0);
                v.live = Some(Live { end: asked, all, kept, coming: false });
                match self.view.take().filter(|_| carry_on).and_then(|old| Some((old.live?.end, old))) {
                    Some((end, old)) => {
                        let by = d - old.duration() - asked.saturating_duration_since(end).as_secs_f64();
                        v.carry_on(old, by);
                    }
                    None => {
                        if let Some(p) = &v.player {
                            p.seek(d);
                        }
                    }
                }
                v.marks = marks_of(self.lib.as_deref(), self.times.as_ref(), &self.marked, &v);
                self.view = Some(v);
                self.let_go();
            }
            Err(e) => {
                self.toast(icon::WARNING, tr("The last seconds can't be shown"), e, None);
                self.no_earlier();
                if self.view.is_none() {
                    self.w_player.open = false;
                    self.w_library.open = true;
                }
            }
        }
    }

    /// What was before can't be had: it isn't asked for over and over.
    fn no_earlier(&mut self) {
        if let Some(l) = self.view.as_mut().and_then(|v| v.live.as_mut()) {
            l.all = true;
        }
    }

    /// Let go of what isn't looked at any more.
    fn let_go(&self) {
        if self.coming.is_none() {
            let shown = self.view.as_ref().filter(|v| v.live.is_some()).map(|v| &*v.item.path);
            replay::let_go(|p| Some(p) != shown);
        }
    }

    fn close(&mut self) {
        if self.mode != Mode::Open {
            return;
        }
        if let Some(p) = self.view.as_ref().and_then(|v| v.player.as_ref()) {
            p.pause();
        }
        if let Some(v) = &mut self.view {
            v.menu = None;
        }
        self.picking_key = false;
        self.picking_screen = false;
        self.picking_language = false;
        self.later_menu = false;
        self.deleting = None;
        // Next time it's another moment.
        if self.view.as_ref().is_some_and(|v| v.live.is_some() && v.cut.is_none()) {
            self.view = None;
            self.w_player.open = false;
            self.let_go();
        }
        // The game gets the keyboard back, unless it went elsewhere by itself.
        let had_focus = self.window.focused();
        self.window.put_away();
        self.mode = Mode::Hidden;
        if had_focus {
            self.before.take().unwrap_or(win::desktop()).focus();
            if self.window.focused() {
                win::desktop().focus();
            }
        }
    }

    /// Closed, toasts have a small window of their own size in the corner.
    fn place_toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.since.elapsed().as_secs_f32() < TOAST_SECS);
        let n = self.toasts.len();
        match self.mode {
            Mode::Open => {}
            _ if n == 0 => {
                if self.mode != Mode::Hidden {
                    self.window.put_away();
                    self.mode = Mode::Hidden;
                }
            }
            m if m != Mode::Toasts(n) => {
                let screen = self.shown_on(win::in_front());
                self.scale = screen.h as f32 / SCREEN_H;
                let ppp = self.scale;
                let (w, h) = (((TOAST.x + 20.0) * ppp) as i32, (((TOAST.y + TOAST_GAP) * n as f32 + 20.0) * ppp) as i32);
                ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(true));
                self.window.show(Place { x: screen.x + screen.w - w, y: screen.y + screen.h - h, w, h }, false);
                self.mode = Mode::Toasts(n);
            }
            _ => {}
        }
        if n > 0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn toast(&mut self, icon: &'static str, title: impl Into<String>, text: impl Into<String>, item: Option<Item>) {
        let title = title.into();
        self.toasts.retain(|t| item.is_some() || t.title != title);
        self.toasts.push(Toast { title, text: text.into(), icon, item, since: Instant::now() });
        let extra = self.toasts.len().saturating_sub(4);
        self.toasts.drain(..extra);
    }

    // What happens elsewhere.

    fn news(&mut self, ctx: &egui::Context) {
        while let Ok(cmd) = self.cmds.try_recv() {
            match cmd {
                Cmd::Toggle if self.picking_key => {}
                Cmd::Toggle if self.mode == Mode::Open => self.close(),
                Cmd::Toggle => self.open(ctx),
                Cmd::HotkeyTaken => {
                    let key = self.config.hotkey.clone();
                    self.toast(icon::WARNING, format!("{key} {}", tr("is taken by another app")), tr("Pick another shortcut in the overlay's bar"), None);
                }
            }
        }
        while let Some(e) = self.client.event() {
            // Nothing's coming then. (Should it come after all, it's let go of.)
            if self.coming.take().is_some() {
                self.no_earlier();
                if self.view.is_none() && self.w_player.open {
                    self.w_player.open = false;
                    self.w_library.open = true;
                }
            }
            match e {
                Event::Refused(why) => self.toast(icon::WARNING, "HasteClip", refusal(&why), None),
                Event::Lost => self.toast(icon::PLUGS, tr("HasteClip isn't running"), tr("Recording has stopped"), None),
            }
        }
        self.window.keep_plain();
        let clipping = self.state.as_ref().map(|s| s.clipping);
        self.state = self.client.state();
        match self.state.as_ref().map(|s| s.clipping) {
            Some(true) if clipping == Some(false) => self.clipping_since = Some(Instant::now()),
            Some(true) => {}
            _ => self.clipping_since = None,
        }
        self.replay_came(ctx);
        if self.fader.as_ref().is_some_and(|f| f.2.elapsed() > Duration::from_millis(600)) {
            self.fader = None;
        }
        self.thumbs.update();
        while let Some(f) = self.found.as_ref().and_then(|f| f.try_recv().ok()) {
            self.items = f.items;
            // Its kills may have come a little after it.
            if let Some(v) = self.view.as_mut().filter(|v| v.live.is_some()) {
                v.marks = marks_of(self.lib.as_deref(), self.times.as_ref(), &self.marked, v);
            }
            for i in f.new {
                if self.ours.contains(&i.path) {
                    continue;
                }
                self.thumbs.get(&i);
                let head = match i.kind {
                    Kind::Image => tr("Screenshot saved"),
                    Kind::Video => tr("Clip saved"),
                };
                self.toast(icon::FILM_STRIP, head, i.title.clone(), Some(i));
            }
        }
        while let Ok((job, made)) = self.finished.try_recv() {
            if let Err(e) = made {
                self.toast(icon::WARNING, tr("The cut wasn't saved"), e, None);
                continue;
            }
            let item = library::single(&job.lib, &job.dest);
            if let Some(i) = &item {
                self.thumbs.get(i);
            }
            self.toast(icon::CHECK_CIRCLE, tr("The cut is saved"), file_name(&job.dest), item);
        }
        while let Ok(d) = self.jobs.1.try_recv() {
            match d {
                Done::Copied => {
                    self.toast(icon::COPY, tr("Copied to clipboard"), tr("Paste it in a chat or a folder"), None);
                }
                Done::Failed(e) => self.toast(icon::WARNING, tr("That didn't work"), e, None),
            }
        }
    }

    fn ask(&mut self, request: Value) {
        if !self.client.ask(request) {
            self.toast(icon::PLUGS, tr("HasteClip isn't running"), "", None);
        }
    }

    // Clips.

    pub fn show_item(&mut self, ctx: &egui::Context, item: &Item) {
        let full = self.view.as_ref().is_some_and(|v| v.full);
        let speed = self.view.as_ref().and_then(|v| v.player.as_ref()).map_or(1.0, Player::speed);
        self.coming = None;
        let v = self.load(ctx, item, full, speed);
        if let Some(p) = &v.player {
            p.play();
        }
        self.view = Some(v);
        self.let_go();
        self.w_player.open = true;
        // One at a time: Back opens it again.
        self.w_library.open = false;
        ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, Id::new("player")));
    }

    fn load(&mut self, ctx: &egui::Context, item: &Item, full: bool, speed: f32) -> View {
        let mut v = View::new(item.clone());
        self.times = None;
        match item.kind {
            Kind::Image => match crate::thumbs::load_image(&item.path) {
                Ok(img) => v.picture = Some(ctx.load_texture("image", img, TextureOptions::LINEAR)),
                Err(e) => v.error = Some(format!("{e:#}")),
            },
            Kind::Video => {
                let wake = ctx.clone();
                match Player::open(&item.path, if full { u32::MAX } else { PLAYER_WIDTH }, move || wake.request_repaint()) {
                    Ok(p) => {
                        p.set_volume(if self.config.muted { 0.0 } else { loudness(self.config.volume) });
                        p.set_speed(speed);
                        if let Some(lib) = &self.lib {
                            let times = Times::of(lib, &item.path, p.info.duration);
                            v.marks = library::marks(lib, &item.path, &times);
                            self.times = Some(times);
                        }
                        v.set_player(ctx, p);
                    }
                    Err(e) => v.error = Some(format!("{e:#}")),
                }
            }
        }
        v.full = full;
        v
    }

    /// The items the library shows, by its filters.
    fn listed(&self) -> Vec<&Item> {
        self.items.iter().filter(|i| self.kind.is_none_or(|k| i.kind == k) && self.game.as_ref().is_none_or(|g| *g == i.game)).collect()
    }

    fn step(&mut self, ctx: &egui::Context, by: i64) {
        let Some(v) = &self.view else { return };
        let list = self.listed();
        let next = list.iter().position(|i| i.path == v.item.path).and_then(|i| usize::try_from(i as i64 + by).ok()).and_then(|i| list.get(i)).map(|i| (*i).clone());
        if let Some(i) = next {
            self.show_item(ctx, &i);
        }
    }

    fn act(&mut self, ctx: &egui::Context, act: Act) {
        let Some(item) = self.view.as_ref().map(|v| v.item.clone()) else { return };
        match act {
            // The newest is first: the one before in time is after it.
            Act::Previous => self.step(ctx, 1),
            Act::Next => self.step(ctx, -1),
            // What just happened isn't in the library: they're kept here.
            Act::AddMarker(t) | Act::RemoveMarker(t) if self.view.as_ref().is_some_and(|v| v.live.is_some()) => {
                let Some(v) = &mut self.view else { return };
                let Some((live, d)) = v.live.map(|l| (l, v.duration())) else { return };
                let when = |t: f64| live.end.checked_sub(Duration::from_secs_f64((d - t).max(0.0)));
                if let Some(at) = when(t) {
                    if matches!(act, Act::AddMarker(_)) {
                        self.marked.push(at);
                    } else {
                        self.marked.retain(|m| m.max(&at).duration_since(*m.min(&at)) > Duration::from_millis(20));
                    }
                }
                self.marked.retain(|m| m.elapsed() < Duration::from_secs(3600));
                v.marks = marks_of(self.lib.as_deref(), self.times.as_ref(), &self.marked, v);
            }
            Act::AddMarker(t) | Act::RemoveMarker(t) => {
                let (Some(lib), Some(times)) = (&self.lib, &self.times) else { return };
                let change = if matches!(act, Act::AddMarker(_)) { library::add_marker } else { library::remove_marker };
                let done = change(lib, &item.path, times, t);
                let marks = library::marks(lib, &item.path, times);
                if let Some(v) = &mut self.view {
                    v.marks = marks;
                }
                if let Err(e) = done {
                    self.toast(icon::WARNING, tr("The marker wasn't saved"), format!("{e:#}"), None);
                }
            }
            Act::SaveClip => self.make(),
            Act::Copy => {
                let _ = self.jobs.0.send(copy(&item.path));
                ctx.request_repaint();
            }
            Act::Reveal => {
                self.close();
                win::reveal(&item.path);
            }
            Act::Link => self.go_to_hasteclip(),
            Act::Earlier | Act::Now if self.coming.is_some() => {}
            Act::Earlier => {
                self.what_happened(self.view.as_ref().and_then(reach), true);
                if self.coming.is_none() {
                    self.no_earlier();
                }
            }
            Act::Now => self.what_happened(Some(REPLAY_SECS), false),
            Act::Volume(v, muted) => {
                self.config.volume = v;
                self.config.muted = muted;
                self.config.save();
                if let Some(p) = self.view.as_ref().and_then(|v| v.player.as_ref()) {
                    p.set_volume(if muted { 0.0 } else { loudness(v) });
                }
            }
        }
    }

    /// Have the part selected made into a new clip: later, or behind
    /// everything (see [`later`]). Nothing's waited for.
    fn make(&mut self) {
        let (Some(v), Some(lib)) = (&self.view, &self.lib) else { return };
        let (Some(p), Some(part)) = (&v.player, v.cut) else { return };
        let source = v.item.path.clone();
        let taken = self.later.names();
        let clip = if v.live.is_some() {
            let dir = match source.parent() {
                _ if capture::held::is_held(&source) => lib.join(replay::folder(&source)),
                Some(dir) if !replay::is_copy(&source) => dir.to_owned(),
                _ => lib.clone(),
            };
            let _ = std::fs::create_dir_all(&dir);
            library::fresh_name(&dir, &source.extension().unwrap_or_default().to_string_lossy(), &taken)
        } else {
            library::new_name(&source, &taken)
        };
        p.pause();
        let game = self.before.and_then(win::Game::in_window);
        let waits = game.is_some();
        let job = Job { id: 0, source, part, tracks: v.tracks.clone(), marks: v.marks.clone(), dest: clip.clone(), lib: lib.clone(), game, failed: false };
        let added = match capture::held::get(&job.source) {
            // Only now does it go on the drive. Minutes of it take a moment.
            Some(memory) => {
                let (later, tx) = (self.later.clone(), self.jobs.0.clone());
                std::thread::spawn(move || {
                    if let Err(e) = later.add_held(job, &memory) {
                        let _ = tx.send(Done::Failed(format!("{e:#}")));
                    }
                });
                Ok(())
            }
            None => self.later.add(job),
        };
        if let Err(e) = added {
            self.toast(icon::WARNING, tr("That didn't work"), format!("{e:#}"), None);
            return;
        }
        self.ours.push(clip);
        let when = if waits { tr("It'll be saved when the game's closed") } else { tr("Being saved in the background") };
        self.toast(icon::SCISSORS, tr("Cut out"), when, None);
        if let Some(v) = &mut self.view {
            v.stop_cut();
        }
    }

    fn go_to_hasteclip(&mut self) {
        if self.client.ask(json!({"do": "open"})) {
            self.close();
        }
    }

    fn delete(&mut self, item: &Item) {
        // Its file is let go of first.
        if self.view.as_ref().is_some_and(|v| v.item.path == item.path) {
            self.view = None;
            self.w_player.open = false;
        }
        let (Some(lib), item, tx) = (self.lib.clone(), item.clone(), self.jobs.0.clone()) else { return };
        self.items.retain(|i| i.path != item.path);
        std::thread::spawn(move || {
            // The decoder that just closed may hold it a moment longer.
            let mut tries = 0;
            let done = loop {
                match library::delete(&lib, &item.path) {
                    Err(_) if tries < 10 && item.path.exists() => {
                        tries += 1;
                        std::thread::sleep(Duration::from_millis(150));
                    }
                    r => break r,
                }
            };
            if let Err(e) = done {
                let _ = tx.send(Done::Failed(format!("{e:#}")));
            }
        });
    }

    // The bar along the bottom.

    fn bar(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        ui.interact(r, ui.id().with("bar"), Sense::click());
        theme::panel(&p, r, theme::WINDOW_RADIUS, theme::GLASS);
        let y = r.center().y;
        let h = theme::BUTTON_H;
        let at = |x: f32, w: f32| Rect::from_min_size(pos2(x, y - h / 2.0), vec2(w, h));
        let mut x = r.left() + 11.0;
        let narrow = r.width() < 1500.0;
        let windows = [(2, icon::SLIDERS_HORIZONTAL, tr("Sound")), (1, icon::STACK, tr("Scenes")), (0, icon::FILM_STRIP, tr("Clips"))];
        let window_width = |ui: &Ui, g: &str, label: &str| if narrow { h } else { button_width(ui, g, label) };
        // Which screen's only a question where there are several.
        let icons = 4.0 + (self.screens.len() > 1) as u8 as f32;
        // The cuts that are still to be made.
        let cuts = self.later.standing();
        let cuts_label = match cuts.progress {
            Some(f) => format!("{:.0}%", f * 100.0),
            None => cuts.jobs.to_string(),
        };
        let cuts_width = if cuts.jobs == 0 { 0.0 } else { button_width(ui, icon::SCISSORS, "100%") };

        if let Some(s) = self.state.clone() {
            // What's kept as you play, as HasteClip's own header has it.
            let title = tr("Clipping");
            let sub = if s.clipping { format!("{} {}", tr("last"), span(s.clip_secs)) } else { tr("off").to_owned() };
            let tw = theme::text_width(&p, title, theme::medium(13.0));
            let w = 27.0 + tw + 7.0 + theme::text_width(&p, &sub, theme::font(13.0)) + 10.0;
            p.rect_filled(at(x, w + h), theme::RADIUS, theme::CONTROL);
            if s.clipping {
                p.circle_filled(pos2(x + 15.0, y), 7.0, theme::LIVE.gamma_multiply(0.22));
            }
            p.circle_filled(pos2(x + 15.0, y), 4.0, if s.clipping { theme::LIVE } else { theme::TEXT3 });
            text(&p, pos2(x + 27.0, y), Align2::LEFT_CENTER, title, theme::medium(13.0), theme::TEXT);
            text(&p, pos2(x + 27.0 + tw + 7.0, y), Align2::LEFT_CENTER, sub, theme::font(13.0), theme::TEXT3);
            x += w;
            let (g, hint) = if s.clipping { (fill::STOP, tr("Stop clipping")) } else { (fill::PLAY, tr("Start clipping")) };
            if theme::solid_button(ui, at(x, h).center(), g, true, hint) {
                self.ask(json!({"do": "clipping", "on": !s.clipping}));
            }
            x += h + 8.0;

            let (picked, w) = savers(ui, pos2(x, y), s.clip_secs, s.clipping);
            if let Some(secs) = picked {
                self.ask(json!({"do": "save_clip", "secs": secs}));
            }
            x += w;

            let record = if s.recording { format!("{}  {}", tr("Stop"), clock(s.recording_secs)) } else { tr("Record").to_owned() };
            let stream = if s.streaming { format!("{}  {}", tr("End stream"), clock(s.stream_secs)) } else { tr("Go live").to_owned() };
            let buttons = [
                (icon::RECORD, record, if s.recording { Look::Red } else { Look::Grey }, true, json!({"do": "recording", "on": !s.recording})),
                (icon::BOOKMARK_SIMPLE, tr("Mark").to_owned(), Look::Grey, s.recording, json!({"do": "mark"})),
                (icon::CAMERA, tr("Screenshot").to_owned(), Look::Grey, s.can_screenshot, json!({"do": "screenshot"})),
                (icon::BROADCAST, stream, if s.streaming { Look::Stream } else { Look::Grey }, s.can_stream, json!({"do": "stream", "on": !s.streaming})),
            ];
            // Up to the windows' buttons; without room for it all, the least
            // needed labels go first.
            let replay = window_width(ui, icon::CLOCK_COUNTER_CLOCKWISE, tr("Replay")) + 4.0;
            let room = r.right() - 11.0 - h * icons - cuts_width - 17.0 - replay - windows.iter().map(|(_, g, label)| window_width(ui, g, label) + 4.0).sum::<f32>() - 8.0 - (x + 16.0);
            let order = [2, 1, 3, 0];
            let widths = |gone: usize| -> Vec<f32> { buttons.iter().enumerate().map(|(i, b)| if order[..gone].contains(&i) { h } else { button_width(ui, b.0, &b.1) }).collect() };
            let total = |gone: usize| widths(gone).iter().sum::<f32>() + 6.0 * 3.0;
            let gone = (0..order.len()).find(|n| total(*n) <= room).unwrap_or(order.len());
            let (widths, total) = (widths(gone), total(gone));
            let short = |i: usize| order[..gone].contains(&i);
            let mut bx = (r.center().x - total / 2.0).min(x + 16.0 + room - total).max(x + 16.0);
            for (i, ((g, label, look, on, ask), w)) in buttons.into_iter().zip(widths).enumerate() {
                let hint = match i {
                    1 if !on => tr("Marks are put in while recording"),
                    1 => tr("Mark this moment in the recording"),
                    2 if short(2) => tr("Take a screenshot"),
                    3 => tr("HasteClip's window asks before going live"),
                    _ => "",
                };
                if button(ui, at(bx, w), g, if short(i) { "" } else { &label }, look, on, hint) {
                    let going_live = i == 3 && !s.streaming;
                    if i == 2 {
                        // Of the game, not of this.
                        self.close();
                    }
                    self.ask(ask);
                    if going_live {
                        self.go_to_hasteclip();
                    }
                }
                bx += w + 6.0;
            }
        } else {
            p.circle_filled(pos2(x + 12.0, y), 4.0, theme::WARN);
            text(&p, pos2(x + 26.0, y), Align2::LEFT_CENTER, tr("HasteClip isn't running"), theme::medium(13.5), theme::TEXT);
        }

        let mut x = r.right() - 11.0 - h / 2.0;
        if icon_button(ui, pos2(x, y), icon::X, true, tr("Close (Esc)")) {
            self.close();
        }
        x -= h;
        if icon_button(ui, pos2(x, y), icon::KEYBOARD, true, &format!("{}: {}", tr("The overlay's shortcut"), self.config.hotkey)) {
            self.picking_key = true;
        }
        x -= h;
        if icon_button(ui, pos2(x, y), icon::GLOBE, true, &format!("{}: {}", tr("Language"), lang::now().name)) {
            self.picking_language = !self.picking_language;
            theme::fonts(ui.ctx(), true);
        }
        x -= h;
        if self.screens.len() > 1 {
            if icon_button(ui, pos2(x, y), icon::MONITOR, true, tr("Which screen the overlay's on")) {
                self.picking_screen = !self.picking_screen;
            }
            x -= h;
        }
        if icon_button(ui, pos2(x, y), icon::ARROW_SQUARE_OUT, true, tr("Open HasteClip: settings, editor, cloud")) {
            self.go_to_hasteclip();
        }
        x -= h / 2.0;
        if cuts.jobs > 0 {
            x -= cuts_width;
            let spot = at(x, cuts_width);
            let hint = match &cuts {
                _ if self.later_menu => String::new(),
                c if c.failed > 0 => tr("A cut wasn't saved").to_owned(),
                c if c.progress.is_some() => tr("A cut is being saved in the background").to_owned(),
                c => format!("{} ({})", tr("Cuts are saved when the game's closed"), c.game.as_deref().unwrap_or("?")),
            };
            if button(ui, spot, if cuts.failed > 0 { icon::WARNING } else { icon::SCISSORS }, &cuts_label, if self.later_menu { Look::Chosen } else { Look::Bare }, true, &hint) {
                self.later_menu = !self.later_menu;
            } else if self.later_menu {
                self.later_menu = later_menu(ui, spot, &cuts, &self.later);
            }
        } else {
            self.later_menu = false;
        }
        x -= 9.0;
        theme::vrule(&p, pos2(x, y));
        x -= 8.0;
        let on = self.state.is_some();
        for (i, g, label) in windows {
            let w = window_width(ui, g, label);
            x -= w;
            let win = match i {
                0 => &mut self.w_library,
                1 => &mut self.w_scenes,
                _ => &mut self.w_sound,
            };
            if button(ui, at(x, w), g, if narrow { "" } else { label }, if win.open { Look::Chosen } else { Look::Bare }, on || i == 0, if narrow { label } else { "" }) {
                win.open = !win.open;
                let id = ["library", "scenes", "sound"][i];
                ui.ctx().move_to_top(egui::LayerId::new(egui::Order::Middle, Id::new(id)));
            }
            x -= 4.0;
        }
        let (g, label) = (icon::CLOCK_COUNTER_CLOCKWISE, tr("Replay"));
        let w = window_width(ui, g, label);
        let shown = self.w_player.open && (self.coming.is_some() || self.view.as_ref().is_some_and(|v| v.live.is_some()));
        let hint = if self.can_replay() { tr("What just happened") } else { tr("Clipping or recording has to be on") };
        if button(ui, at(x - w, w), g, if narrow { "" } else { label }, if shown { Look::Chosen } else { Look::Bare }, self.can_replay() || shown, hint) {
            if shown {
                self.w_player.open = false;
            } else {
                self.what_happened(Some(REPLAY_SECS), false);
            }
        }
    }

    // The library.

    fn library(&mut self, ctx: &egui::Context) {
        // Opening one of them closes this, in its stand-in meanwhile.
        let mut w = std::mem::replace(&mut self.w_library, Win { open: true, ..Win::new(Vec2::ZERO) });
        theme::window(ctx, "library", &mut w, Some(vec2(640.0, 380.0)), None, (tr("Clips"), "", 0.3), |ui, head, r| self.library_body(ui, head, r));
        w.open &= self.w_library.open;
        self.w_library = w;
    }

    fn library_body(&mut self, ui: &mut Ui, head: Rect, r: Rect) {
        let p = ui.painter().clone();
        let mut games: Vec<String> = self.items.iter().map(|i| i.game.clone()).collect();
        games.sort();
        games.dedup();
        let label = |g: &str| if g.is_empty() { tr("Other").to_owned() } else { g.to_owned() };
        let names: Vec<String> = std::iter::once(tr("All games").to_owned()).chain(games.iter().map(|g| label(g))).collect();
        let now = self.game.as_ref().and_then(|g| games.iter().position(|x| x == g)).map_or(0, |i| i + 1);
        let y = head.center().y;
        if let Some(i) = dropdown(ui, Rect::from_min_size(pos2(head.left(), y - theme::BUTTON_H / 2.0), vec2(180.0, theme::BUTTON_H)), "game", now, &names) {
            self.game = i.checked_sub(1).map(|i| games[i].clone());
        }
        let kinds = [None, Some(Kind::Video), Some(Kind::Image)];
        let names = [tr("All"), tr("Videos"), tr("Screenshots")].map(str::to_owned);
        if let Some(i) = theme::segmented(ui, pos2(head.left() + 188.0, y), "kind", &names, kinds.iter().position(|k| *k == self.kind)) {
            self.kind = kinds[i];
        }

        let list: Vec<Item> = self.listed().into_iter().cloned().collect();
        let body = r;
        if list.is_empty() {
            glyph(&p, body.center() - vec2(0.0, 34.0), icon::FILM_STRIP, 38.0, theme::TEXT3);
            text(&p, body.center() + vec2(0.0, 8.0), Align2::CENTER_CENTER, tr("No recordings"), theme::bold(15.0), theme::TEXT);
            text(&p, body.center() + vec2(0.0, 32.0), Align2::CENTER_CENTER, tr("Clips and screenshots you save show up here"), theme::font(13.0), theme::TEXT3);
            return;
        }
        let refs: Vec<&Item> = list.iter().collect();
        let days = library::by_day(&refs, chrono::Local::now().date_naive());
        let mut open = None;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(body.min, body.max - vec2(5.0, 8.0))).id_salt("grid"));
        child.set_clip_rect(Rect::from_min_max(body.min, body.max - vec2(5.0, 8.0)));
        egui::ScrollArea::vertical().auto_shrink(false).show(&mut child, |ui| {
            let (pad, gap) = (18.0, 16.0);
            let room = ui.available_width() - pad * 2.0;
            let cols = ((room + gap) / (232.0 + gap)).floor().max(1.0) as usize;
            let cw = (room - gap * (cols - 1) as f32) / cols as f32;
            let card = vec2(cw, (cw * 9.0 / 16.0).round() + 50.0);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let mut from = 0;
            for (day, n) in &days {
                let (_, r) = ui.allocate_space(vec2(ui.available_width(), 42.0));
                let t = text(ui.painter(), pos2(r.left() + pad, r.center().y), Align2::LEFT_CENTER, day, theme::bold(14.5), theme::TEXT);
                text(ui.painter(), pos2(t.right() + 9.0, r.center().y), Align2::LEFT_CENTER, lang::clips(*n), theme::font(13.0), theme::TEXT3);
                for row in list[from..from + n].chunks(cols) {
                    let (_, r) = ui.allocate_space(vec2(ui.available_width(), card.y + gap));
                    if ui.is_rect_visible(r) {
                        for (i, item) in row.iter().enumerate() {
                            let at = Rect::from_min_size(pos2(r.left() + pad + i as f32 * (cw + gap), r.top()), card);
                            if self.card(ui, at, item) {
                                open = Some(item.clone());
                            }
                        }
                    }
                }
                from += n;
            }
        });
        if let Some(i) = open {
            self.show_item(ui.ctx(), &i);
        }
    }

    fn card(&mut self, ui: &Ui, r: Rect, item: &Item) -> bool {
        let p = ui.painter();
        let hit = ui.interact(r, ui.id().with(&item.path), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let lit = ui.ctx().animate_bool_with_time(hit.id, hit.contains_pointer(), 0.12);
        let pic = Rect::from_min_size(r.min, vec2(r.width(), r.height() - 50.0));
        p.rect_filled(pic, 8, theme::STAGE.gamma_multiply(0.7));
        let thumb = self.thumbs.get(item);
        if let Some(t) = thumb.and_then(|t| t.picture.as_ref()) {
            cover(p, t, pic, 8.0, Color32::WHITE);
        }
        let badge = |right: bool, g: &str, s: &str| {
            let w = theme::text_width(p, s, theme::medium(12.0)) + match (g, s) { ("", _) => 12.0, (_, "") => 23.0, _ => 28.0 };
            let x = if right { pic.right() - 7.0 - w } else { pic.left() + 7.0 };
            let b = Rect::from_min_size(pos2(x, pic.bottom() - 27.0), vec2(w, 20.0));
            p.rect_filled(b, 5, Color32::from_black_alpha(190));
            if !g.is_empty() {
                glyph(p, pos2(b.left() + 11.5, b.center().y), g, 12.5, theme::TEXT);
            }
            text(p, pos2(b.right() - 6.0, b.center().y), Align2::RIGHT_CENTER, s, theme::medium(12.0), theme::TEXT);
        };
        if let Some(d) = thumb.and_then(|t| t.duration) {
            badge(true, "", &clock(d));
        } else if item.kind == Kind::Image {
            badge(true, icon::CAMERA, "");
        }
        if let Some(n) = thumb.and_then(|t| t.times.as_ref()).map(|t| item.kills(t)).filter(|n| *n > 0) {
            badge(false, icon::CROSSHAIR_SIMPLE, &n.to_string());
        }
        line(p, pos2(r.left() + 2.0, pic.bottom() + 16.0), r.width() - 4.0, &item.title, theme::medium(13.5), theme::TEXT);
        let more = format!("{} • {}", if item.game.is_empty() { tr("Other") } else { &item.game }, item.when().format("%H:%M"));
        line(p, pos2(r.left() + 2.0, pic.bottom() + 35.0), r.width() - 4.0, &more, theme::font(12.5), theme::TEXT3);
        if lit > 0.0 {
            p.rect_stroke(pic, 8, Stroke::new(1.5, theme::PRIMARY.gamma_multiply(lit * 0.75)), StrokeKind::Inside);
            if item.kind == Kind::Video {
                p.circle_filled(pic.center(), 19.0, theme::PRIMARY.gamma_multiply(lit * 0.95));
                solid(p, pic.center(), fill::PLAY, 16.0, theme::PRIMARY_FG.gamma_multiply(lit), 1.0 / 6.0);
            }
            if button(ui, Rect::from_min_size(pos2(pic.right() - 37.0, pic.top() + 7.0), Vec2::splat(theme::BUTTON_H)), icon::TRASH, "", Look::Grey, true, tr("Delete")) {
                self.deleting = Some(item.clone());
                return false;
            }
        }
        hit.clicked()
    }

    fn confirm_delete(&mut self, ctx: &egui::Context) {
        let Some(item) = self.deleting.clone() else { return };
        let r = Rect::from_center_size(ctx.content_rect().center(), vec2(420.0, 156.0));
        let mut done = None;
        egui::Area::new(Id::new("confirm")).order(egui::Order::Foreground).fixed_pos(ctx.content_rect().min).constrain(false).show(ctx, |ui| {
            let all = ctx.content_rect();
            ui.allocate_rect(all, Sense::click());
            let p = ui.painter().clone();
            theme::panel(&p, r, theme::WINDOW_RADIUS, theme::POP);
            text(&p, r.min + vec2(22.0, 31.0), Align2::LEFT_CENTER, if item.kind == Kind::Video { tr("Delete this clip?") } else { tr("Delete this screenshot?") }, theme::bold(16.0), theme::TEXT);
            line(&p, r.min + vec2(22.0, 60.0), r.width() - 44.0, &item.title, theme::font(13.5), theme::TEXT2);
            text(&p, r.min + vec2(22.0, 82.0), Align2::LEFT_CENTER, tr("It goes to the Recycle Bin."), theme::font(13.0), theme::TEXT3);
            let spot = |right: f32| Rect::from_min_size(pos2(r.right() - right, r.bottom() - 46.0), vec2(96.0, theme::BUTTON_H));
            if button(ui, spot(112.0), "", tr("Delete"), Look::Red, true, "") {
                done = Some(true);
            }
            if button(ui, spot(214.0), "", tr("Cancel"), Look::Grey, true, "") {
                done = Some(false);
            }
        });
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            done = Some(false);
        }
        if let Some(yes) = done {
            self.deleting = None;
            if yes {
                self.delete(&item);
            }
        }
    }

    // Scenes and sound.

    fn scenes(&mut self, ctx: &egui::Context) {
        let Some(s) = self.state.clone() else { return };
        let mut asks = Vec::new();
        let sources: Vec<_> = s.sources.iter().filter(|x| x.in_scene).collect();
        let h = theme::TITLE_H + 132.0 + s.scenes.len().max(1) as f32 * 34.0 + sources.len().max(1) as f32 * 38.0;
        self.w_scenes.rect.max.y = self.w_scenes.rect.min.y + h;
        let mut preset = None;
        theme::window(ctx, "scenes", &mut self.w_scenes, None, None, (tr("Scenes & sources"), "", 0.8), |ui, _, r| {
            let p = ui.painter().clone();
            let (l, w) = (r.left() + 10.0, r.width() - 20.0);
            let head = |y: f32, s: &str| text(&p, pos2(l + 8.0, y), Align2::LEFT_CENTER, s, theme::font(12.5), theme::TEXT3);
            let names: Vec<String> = s.presets.iter().map(|x| x.name.clone()).collect();
            let now = s.presets.iter().position(|x| x.id == s.preset).unwrap_or(0);
            let menu = Rect::from_min_size(pos2(l + 8.0, r.top() + 2.0), vec2(w - 16.0, theme::BUTTON_H));
            let mut y = menu.bottom() + 20.0;
            head(y, tr("Scenes"));
            y += 13.0;
            for scene in &s.scenes {
                let row = Rect::from_min_size(pos2(l, y), vec2(w, 32.0));
                let (hit, lit) = theme::hit(ui, row, ("scene", scene.id), true);
                let on = scene.id == s.scene;
                p.rect_filled(row, theme::RADIUS, theme::SEL.gamma_multiply(if on { 1.3 } else { lit * 0.7 }));
                let ink = if on { theme::TEXT } else { theme::mix(theme::TEXT2, theme::TEXT, lit) };
                glyph(&p, pos2(row.left() + 19.0, row.center().y), icon::STACK, 16.0, ink);
                line(&p, pos2(row.left() + 36.0, row.center().y), w - 46.0, &scene.name, if on { theme::medium(13.5) } else { theme::font(13.5) }, ink);
                if hit.clicked() && !on {
                    asks.push(json!({"do": "scene", "scene": scene.id}));
                }
                y += 34.0;
            }
            y += 16.0;
            head(y, tr("Sources"));
            y += 13.0;
            if sources.is_empty() {
                text(&p, pos2(l + 8.0, y + 16.0), Align2::LEFT_CENTER, tr("Nothing in this scene"), theme::font(13.0), theme::TEXT3);
            }
            for (i, src) in sources.iter().enumerate() {
                let row = Rect::from_min_size(pos2(l, y), vec2(w, 38.0));
                if i > 0 {
                    p.hline(row.left() + 8.0..=row.right() - 8.0, row.top(), Stroke::new(1.0, theme::LINE));
                }
                let ink = if src.on { theme::TEXT } else { theme::TEXT3 };
                glyph(&p, pos2(row.left() + 19.0, row.center().y), source_icon(&src.kind), 16.0, ink);
                line(&p, pos2(row.left() + 36.0, row.center().y), w - 82.0, &src.name, theme::font(13.5), ink);
                if icon_button(ui, pos2(row.right() - 20.0, row.center().y), if src.on { icon::EYE } else { icon::EYE_SLASH }, true, if src.on { tr("Hide") } else { tr("Show") }) {
                    asks.push(json!({"do": "source", "source": src.id, "on": !src.on}));
                }
                y += 38.0;
            }
            preset = dropdown(ui, menu, "preset", now, &names).filter(|i| *i != now).map(|i| s.presets[i].id);
        });
        if let Some(id) = preset {
            self.ask(json!({"do": "preset", "preset": id}));
            if s.clipping && !s.recording && !s.streaming {
                // It asks first, in its own window.
                self.go_to_hasteclip();
            }
        }
        for a in asks {
            self.ask(a);
        }
    }

    fn sound(&mut self, ctx: &egui::Context) {
        let Some(s) = self.state.clone() else { return };
        let sounds: Vec<&Sound> = s.sounds.iter().filter(|x| x.on).collect();
        self.w_sound.rect.max.y = self.w_sound.rect.min.y + theme::TITLE_H + 8.0 + sounds.len().max(1) as f32 * 62.0;
        let mut asks = Vec::new();
        let fader = &mut self.fader;
        theme::window(ctx, "sound", &mut self.w_sound, None, None, (tr("Sound"), "", 0.8), |ui, _, r| {
            let p = ui.painter().clone();
            if sounds.is_empty() {
                text(&p, r.center() - vec2(0.0, 6.0), Align2::CENTER_CENTER, tr("No sound is recorded"), theme::font(13.5), theme::TEXT3);
            }
            for (i, snd) in sounds.iter().enumerate() {
                let row = Rect::from_min_size(pos2(r.left() + 18.0, r.top() + i as f32 * 62.0), vec2(r.width() - 36.0, 62.0));
                if i > 0 {
                    p.hline(row.x_range(), row.top(), Stroke::new(1.0, theme::LINE));
                }
                let ink = if snd.muted { theme::TEXT3 } else { theme::TEXT };
                let db = fader.as_ref().filter(|f| f.0 == snd.id).map_or(snd.db, |f| f.1);
                glyph(&p, row.min + vec2(9.0, 18.0), sound_icon(&snd.kind), 16.0, ink);
                line(&p, row.min + vec2(27.0, 18.0), row.width() - 110.0, &snd.name, theme::medium(13.5), ink);
                text(&p, pos2(row.right(), row.top() + 18.0), Align2::RIGHT_CENTER, db_text(db), theme::font(12.5), theme::TEXT3);
                let y = row.top() + 43.0;
                if icon_button(ui, pos2(row.left() + 9.0, y), if snd.muted { icon::SPEAKER_X } else { icon::SPEAKER_HIGH }, true, if snd.muted { tr("Unmute") } else { tr("Mute") }) {
                    asks.push(json!({"do": "mute", "sound": snd.id, "muted": !snd.muted}));
                }
                let track = Rect::from_min_max(pos2(row.left() + 26.0, y - 10.0), pos2(row.right() + 5.0, y + 10.0));
                let zero = track.left() + 6.0 + (track.width() - 12.0) * at_of(0.0);
                p.vline(zero, y + 5.0..=y + 9.0, Stroke::new(1.0, theme::TEXT3));
                let (put, resp) = theme::slider(ui, track, &snd.id, at_of(db), !snd.muted);
                let to = if resp.double_clicked() { Some(0.0) } else { put.map(db_of) };
                if let Some(to) = to.filter(|to| (to - db).abs() > 0.04) {
                    *fader = Some((snd.id.clone(), to, Instant::now()));
                    asks.push(json!({"do": "volume", "sound": snd.id, "db": to}));
                }
            }
        });
        for a in asks {
            self.ask(a);
        }
    }

    fn pick_key(&mut self, ctx: &egui::Context, bar: Rect) {
        if !self.picking_key {
            return;
        }
        let r = Rect::from_min_size(pos2(bar.right() - 340.0, bar.top() - 112.0), vec2(340.0, 104.0));
        let mut close = false;
        egui::Area::new(Id::new("key")).order(egui::Order::Foreground).fixed_pos(r.min).constrain(false).show(ctx, |ui| {
            ui.allocate_rect(r, Sense::click());
            let p = ui.painter().clone();
            theme::panel(&p, r, theme::WINDOW_RADIUS, theme::POP);
            text(&p, r.min + vec2(16.0, 23.0), Align2::LEFT_CENTER, tr("The overlay's shortcut"), theme::bold(14.0), theme::TEXT);
            text(&p, pos2(r.right() - 16.0, r.top() + 23.0), Align2::RIGHT_CENTER, &self.config.hotkey, theme::font(13.0), theme::TEXT3);
            text(&p, r.min + vec2(16.0, 72.0), Align2::LEFT_CENTER, tr("Press the new keys"), theme::font(13.5), theme::TEXT2);
            close = button(ui, Rect::from_min_size(r.max - vec2(96.0, 47.0), vec2(82.0, theme::BUTTON_H)), "", tr("Cancel"), Look::Grey, true, "");
        });
        let pressed = ctx.input_mut(|i| {
            let found = i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            });
            i.events.retain(|e| !matches!(e, egui::Event::Key { .. }));
            found
        });
        if let Some((key, m)) = pressed {
            if key == Key::Escape {
                close = true;
            } else if let Some(vk) = win::vk(key.name()) {
                let h = Hotkey { ctrl: m.ctrl, shift: m.shift, alt: m.alt, vk };
                if h.usable() {
                    self.config.hotkey = h.to_string();
                    self.config.save();
                    win::set_hotkey(h);
                    close = true;
                }
            }
        }
        self.picking_key = !close;
    }

    /// Every language by its own name, over the bar.
    fn pick_language(&mut self, ctx: &egui::Context, bar: Rect) {
        if !self.picking_language {
            return;
        }
        let size = vec2(210.0, (lang::ALL.len() + 1) as f32 * 32.0 + 10.0);
        let r = Rect::from_min_size(pos2(bar.right() - size.x, bar.top() - 8.0 - size.y), size);
        let mut picked = None;
        egui::Area::new(Id::new("language")).order(egui::Order::Foreground).fixed_pos(r.min).constrain(false).show(ctx, |ui| {
            ui.allocate_rect(r, Sense::click());
            theme::panel(ui.painter(), r, theme::WINDOW_RADIUS, theme::POP);
            let names = std::iter::once((None, tr("As Windows"))).chain(lang::ALL.iter().map(|l| (Some(l.code), l.name)));
            for (i, (code, name)) in names.enumerate() {
                let row = Rect::from_min_size(r.min + vec2(5.0, 5.0 + i as f32 * 32.0), vec2(r.width() - 10.0, 32.0));
                if menu_row(ui, row, "", name, self.config.language.as_deref() == code) {
                    picked = Some(code);
                }
            }
        });
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !r.contains(p) && !bar.contains(p)));
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) || outside || picked.is_some() {
            self.picking_language = false;
        }
        if let Some(code) = picked {
            self.config.language = code.map(str::to_owned);
            self.config.save();
            lang::set(code);
        }
    }

    /// The screens as they stand on the desk, to click the overlay's.
    fn pick_screen(&mut self, ctx: &egui::Context, bar: Rect) {
        if !self.picking_screen || self.screens.is_empty() {
            return;
        }
        let all = self.screens.iter().map(|s| rect_of(s.place)).fold(Rect::NOTHING, |a, b| a.union(b));
        let w = 372.0;
        let scale = ((w - 36.0) / all.width()).min(150.0 / all.height());
        let map = all.size() * scale;
        let r = Rect::from_min_size(pos2(bar.right() - w, bar.top() - 8.0 - 104.0 - map.y), vec2(w, 104.0 + map.y));
        let chosen = self.config.screen.clone().unwrap_or_default();
        let mut picked = None;
        let shown = egui::Area::new(Id::new("screen")).order(egui::Order::Foreground).fixed_pos(r.min).constrain(false).show(ctx, |ui| {
            ui.allocate_rect(r, Sense::click());
            let p = ui.painter().clone();
            theme::panel(&p, r, theme::WINDOW_RADIUS, theme::POP);
            text(&p, r.min + vec2(18.0, 25.0), Align2::LEFT_CENTER, tr("Where should the overlay be?"), theme::bold(14.0), theme::TEXT);
            let origin = pos2(r.center().x - map.x / 2.0, r.top() + 46.0);
            for s in &self.screens {
                let place = rect_of(s.place);
                let at = Rect::from_min_size(origin + (place.min - all.min) * scale, place.size() * scale).shrink(2.5);
                let (hit, lit) = theme::hit(ui, at, &s.id, true);
                let on = chosen == s.id;
                p.rect_filled(at, theme::RADIUS, theme::mix(if on { theme::SEG_ON } else { theme::CONTROL }, theme::CONTROL_H, if on { 0.0 } else { lit }));
                p.rect_stroke(at, theme::RADIUS, if on { Stroke::new(2.0, theme::PRIMARY) } else { Stroke::new(1.0, theme::LINE2) }, StrokeKind::Inside);
                // Its number in Windows' own settings.
                text(&p, at.center() - vec2(0.0, 9.0), Align2::CENTER_CENTER, s.id.trim_start_matches(r"\\.\DISPLAY"), theme::bold(20.0), theme::TEXT);
                text(&p, at.center() + vec2(0.0, 12.0), Align2::CENTER_CENTER, format!("{}×{}", s.place.w, s.place.h), theme::font(11.5), theme::TEXT3);
                if hit.clicked() {
                    picked = Some(s.id.clone());
                }
            }
            let row = Rect::from_min_size(pos2(r.left() + 10.0, r.bottom() - 46.0), vec2(w - 20.0, 36.0));
            if menu_row(ui, row, icon::GAME_CONTROLLER, tr("On the screen the game's on"), chosen.is_empty() && self.config.screen.is_some()) {
                picked = Some(String::new());
            }
        });
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !r.contains(p) && !bar.contains(p)));
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) || outside && !shown.response.contains_pointer() {
            self.picking_screen = false;
        }
        if let Some(id) = picked {
            self.move_to(id);
        }
    }

    fn show_toasts(&mut self, ctx: &egui::Context, bottom: f32) {
        let screen = ctx.content_rect();
        let mut open = None;
        for (i, t) in self.toasts.iter().rev().enumerate() {
            let age = t.since.elapsed().as_secs_f32();
            let there = (age / 0.22).min((TOAST_SECS - age) / 0.3).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - there) * (1.0 - there);
            let min = pos2(screen.right() - TOAST.x - 10.0, bottom - 10.0 - TOAST.y - i as f32 * (TOAST.y + TOAST_GAP) + (1.0 - ease) * 24.0);
            let r = Rect::from_min_size(min, TOAST);
            egui::Area::new(Id::new(("toast", i))).order(egui::Order::Tooltip).fixed_pos(min).constrain(false).show(ctx, |ui| {
                ui.set_opacity(ease);
                ui.allocate_rect(r, Sense::hover());
                let (hit, lit) = theme::hit(ui, r, ("toast", i), t.item.is_some());
                let p = ui.painter();
                theme::panel(p, r, theme::WINDOW_RADIUS, theme::mix(theme::POP, theme::CONTROL_H, lit * 0.6));
                let pic = Rect::from_min_size(r.min + vec2(10.0, 10.0), vec2(if t.item.is_some() { 89.0 } else { 30.0 }, r.height() - 20.0));
                match t.item.as_ref().and_then(|i| self.thumbs.get(i)).and_then(|t| t.picture.as_ref()) {
                    Some(tex) => cover(p, tex, pic, theme::RADIUS, Color32::WHITE.gamma_multiply(ease)),
                    None => glyph(p, pic.center(), t.icon, 21.0, if t.icon == icon::WARNING || t.icon == icon::PLUGS { theme::WARN } else { theme::TEXT }),
                }
                let w = r.right() - pic.right() - 24.0;
                let y = if t.text.is_empty() { r.center().y } else { r.center().y - 10.0 };
                line(p, pos2(pic.right() + 11.0, y), w, &t.title, theme::medium(13.5), theme::TEXT);
                line(p, pos2(pic.right() + 11.0, r.center().y + 10.0), w, &t.text, theme::font(12.5), theme::TEXT3);
                if hit.clicked() {
                    open = t.item.clone();
                }
            });
        }
        if !self.toasts.is_empty() {
            let moving = self.toasts.iter().any(|t| !(0.3..TOAST_SECS - 0.35).contains(&t.since.elapsed().as_secs_f32()));
            ctx.request_repaint_after(Duration::from_millis(if moving { 0 } else { 80 }));
        }
        if let Some(i) = open {
            self.toasts.retain(|t| t.item.as_ref() != Some(&i));
            self.show_item(ctx, &i);
        }
    }

    fn player(&mut self, ctx: &egui::Context) {
        let coming = self.coming.is_some();
        let last = tr("Just now");
        let min = Some(vec2(900.0, 560.0));
        let Some(mut v) = self.view.take() else {
            if coming && self.w_player.open {
                let back = theme::window(ctx, "player", &mut self.w_player, min, Some(tr("To the clips")), (last, "", 0.3), |ui, _, r| {
                    ui.put(Rect::from_center_size(r.center() - vec2(0.0, 24.0), Vec2::splat(26.0)), egui::Spinner::new().size(26.0).color(theme::TEXT2));
                    text(ui.painter(), r.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, tr("The last seconds are on their way"), theme::font(13.5), theme::TEXT2);
                });
                if back {
                    self.w_player.open = false;
                    self.w_library.open = true;
                }
            }
            return;
        };
        let mut acts = Vec::new();
        let volume = (self.config.volume, self.config.muted);
        let mut back = false;
        let list = self.listed();
        let place = v.live.is_none().then(|| (list.iter().position(|i| i.path == v.item.path).map_or(0, |i| i + 1), list.len()));
        if let Some(l) = &mut v.live {
            l.coming = coming;
            // (While HasteClip's gone, as it was.)
            if self.state.is_some() {
                l.kept = self.kept().max(1.0);
            }
            if v.wanted.is_some() && v.drag.is_none() && !coming {
                // It isn't coming after all.
                v.wanted = None;
            }
        }
        if v.full {
            let r = ctx.content_rect();
            egui::Area::new(Id::new("fullscreen")).order(egui::Order::Foreground).fixed_pos(r.min).constrain(false).show(ctx, |ui| {
                ui.allocate_rect(r, Sense::hover());
                v.show(ui, r, r, &mut acts, volume, place);
            });
        } else {
            let (name, game) = if v.live.is_some() { (last.to_owned(), String::new()) } else { (v.item.title.clone(), v.item.game.clone()) };
            back = theme::window(ctx, "player", &mut self.w_player, min, Some(tr("To the clips")), (&name, &game, 0.3), |ui, head, r| v.show(ui, head, r, &mut acts, volume, place));
        }
        let wide = if v.full || self.w_player.full { u32::MAX } else { PLAYER_WIDTH };
        if let Some(p) = &mut v.player {
            p.set_width(wide);
        }
        if back {
            self.w_player.open = false;
            self.w_library.open = true;
        }
        if self.w_player.open {
            self.view = Some(v);
        } else {
            drop(v);
            self.let_go();
        }
        for a in acts {
            self.act(ctx, a);
        }
    }

    fn keys(&mut self, ui: &Ui) {
        if self.picking_key || self.picking_screen || self.picking_language || self.deleting.is_some() || egui::Popup::is_any_open(ui.ctx()) {
            return;
        }
        let mut acts = Vec::new();
        let volume = (self.config.volume, self.config.muted);
        let close = match &mut self.view {
            Some(v) => v.keys(ui, &mut acts, volume),
            None => ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)),
        };
        for a in acts {
            self.act(ui.ctx(), a);
        }
        if close {
            self.close();
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.news(ctx);
        // Went elsewhere (Alt+Tab): the overlay goes too.
        if self.mode == Mode::Open && self.opened.elapsed() > Duration::from_millis(700) && !self.window.focused() {
            self.close();
        }
        // Crossing to a screen of another scale, Windows may give it another
        // size than it was given.
        if let Some(at) = self.at.filter(|at| self.mode == Mode::Open && self.window.place() != Some(*at)) {
            self.window.show(at, false);
        }
        self.place_toasts(ctx);
        if self.mode != Mode::Hidden && (ctx.pixels_per_point() - self.scale).abs() > 0.001 {
            ctx.set_pixels_per_point(self.scale);
        }
        if self.mode == Mode::Open {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let screen = ctx.content_rect();
        if self.mode != Mode::Open {
            if self.mode != Mode::Hidden {
                self.show_toasts(&ctx, screen.bottom());
            }
            return;
        }
        if self.screen != screen.size() && screen.width() > 500.0 {
            self.screen = screen.size();
            self.w_player.centre_in(screen, vec2(0.0, 0.0));
            self.w_library.centre_in(screen, vec2(0.0, 0.0));
            self.w_scenes.centre_in(screen, vec2(screen.width() * 0.32, -170.0));
            self.w_sound.centre_in(screen, vec2(screen.width() * 0.32, 170.0));
        }
        ui.painter().rect_filled(screen, 0, theme::VEIL);
        self.keys(ui);
        if self.w_library.open {
            self.library(&ctx);
        }
        if self.w_scenes.open {
            self.scenes(&ctx);
        }
        if self.w_sound.open {
            self.sound(&ctx);
        }
        let bar = Rect::from_min_max(pos2(screen.left() + MARGIN, screen.bottom() - MARGIN - BAR_H), screen.max - Vec2::splat(MARGIN));
        egui::Area::new(Id::new("dock")).order(egui::Order::Middle).fixed_pos(bar.min).constrain(false).show(&ctx, |ui| {
            ui.allocate_rect(bar, Sense::hover());
            self.bar(ui, bar);
        });
        self.player(&ctx);
        self.pick_key(&ctx, bar);
        self.pick_screen(&ctx, bar);
        self.pick_language(&ctx, bar);
        self.confirm_delete(&ctx);
        self.show_toasts(&ctx, bar.top());
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

}

/// The moments of what's in view: HasteClip's, and for what just happened
/// those marked in the overlay.
fn marks_of(lib: Option<&Path>, times: Option<&Times>, marked: &[Instant], v: &View) -> Vec<Mark> {
    let mut marks = lib.zip(times).map(|(l, t)| library::marks(l, &v.item.path, t)).unwrap_or_default();
    if let Some(l) = v.live {
        marks.extend(replay::kills(&v.item.path).into_iter().map(|(ago, label)| Mark { t: v.duration() - ago, kind: MarkKind::Kill, label }).filter(|m| m.t >= 0.0));
        let ago = |m: &Instant| l.end.saturating_duration_since(*m).as_secs_f64();
        marks.extend(marked.iter().filter(|m| **m <= l.end).map(|m| Mark { t: v.duration() - ago(m), kind: MarkKind::Marker, label: String::new() }));
        marks.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    marks
}

/// How much to bring next: as far back as is looked for, and at least twice
/// what's here, not to be asked at every turn of the wheel. (`None`: all.)
fn reach(v: &View) -> Option<u32> {
    let (d, live) = (v.duration(), v.live?);
    let back = v.wanted.unwrap_or(0.0).min(v.range.0).min(0.0);
    let secs = (d - back + live.end.elapsed().as_secs_f64() + 5.0).max(d * 2.0).max(60.0);
    // Nearly all of it is all of it.
    (secs < live.kept * 0.8).then_some(secs.ceil() as u32)
}

/// What can be done about the cuts still to be made, over their button.
/// Whether it stays open.
fn later_menu(ui: &Ui, from: Rect, cuts: &later::Standing, later: &Later) -> bool {
    let rows: Vec<(&str, &str)> = [
        (cuts.failed > 0).then(|| (icon::ARROW_CLOCKWISE, tr("Try again"))),
        (cuts.failed == 0 && cuts.game.is_some()).then(|| (icon::PLAY, tr("Save now"))),
        (cuts.jobs > cuts.progress.is_some() as usize).then(|| (icon::TRASH, tr("Don't save the cuts"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if rows.is_empty() {
        return false;
    }
    let size = vec2(240.0, rows.len() as f32 * 32.0 + 10.0);
    let menu = Rect::from_min_size(pos2(from.center().x - size.x / 2.0, from.top() - 16.0 - size.y), size);
    let mut stays = true;
    egui::Area::new(Id::new("later menu")).order(egui::Order::Foreground).fixed_pos(menu.min).constrain(false).show(ui.ctx(), |ui| {
        ui.allocate_rect(menu, Sense::click());
        theme::panel(ui.painter(), menu, 8.0, theme::POP);
        for (i, (g, label)) in rows.into_iter().enumerate() {
            let row = Rect::from_min_size(menu.min + vec2(5.0, 5.0 + i as f32 * 32.0), vec2(menu.width() - 10.0, 32.0));
            if menu_row(ui, row, g, label, false) {
                if g == icon::TRASH { later.forget() } else { later.now() }
                stays = false;
            }
        }
    });
    stays && !ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !menu.contains(p) && !from.contains(p)))
}

/// "Save", and a button for each length there's to save: one click saves it.
/// From `at` (its left, middle). Returns the seconds asked for (0: all that's
/// kept) and how wide it is.
fn savers(ui: &Ui, at: egui::Pos2, kept: f64, on: bool) -> (Option<u32>, f32) {
    let p = ui.painter();
    let label = tr("Save");
    let lengths: Vec<(u32, String)> = [15, 30, 60, 120].into_iter().filter(|n| (*n as f64) < kept).map(|n| (n, span(n as f64))).chain([(0, span(kept))]).collect();
    let widths: Vec<f32> = lengths.iter().map(|(_, name)| button_width(ui, "", name) - 4.0).collect();
    let lead = 12.0 + theme::text_width(p, label, theme::medium(13.0)) + 10.0;
    let whole = lead + widths.iter().sum::<f32>() + 3.0 * lengths.len() as f32;
    let h = theme::BUTTON_H;
    p.rect_filled(Rect::from_min_size(at - vec2(0.0, h / 2.0), vec2(whole, h)), theme::RADIUS, theme::CONTROL);
    text(p, at + vec2(12.0, 0.0), Align2::LEFT_CENTER, label, theme::medium(13.0), theme::TEXT2.gamma_multiply(if on { 1.0 } else { 0.38 }));
    let mut x = at.x + lead;
    let mut picked = None;
    for ((secs, name), w) in lengths.iter().zip(widths) {
        let hint = match (on, secs) {
            (false, _) => tr("Clipping has to be on").to_owned(),
            (_, 0) => tr("Save all there is").to_owned(),
            _ => format!("{} {name}", tr("Save the last")),
        };
        if button(ui, Rect::from_min_size(pos2(x, at.y - h / 2.0 + 3.0), vec2(w, h - 6.0)), "", name, Look::Chosen, on, &hint) {
            picked = Some(*secs);
        }
        x += w + 3.0;
    }
    (picked, whole)
}

/// A menu that drops from a button. Returns what was picked.
fn dropdown(ui: &Ui, r: Rect, id: &str, now: usize, names: &[String]) -> Option<usize> {
    let id = ui.id().with(id);
    let (hit, lit) = theme::hit(ui, r, id, true);
    let p = ui.painter();
    p.rect_filled(r, theme::RADIUS, theme::mix(theme::CONTROL, theme::CONTROL_H, lit));
    line(p, pos2(r.left() + 11.0, r.center().y), r.width() - 38.0, names.get(now).map_or("", |s| s), theme::medium(13.0), theme::TEXT);
    glyph(p, pos2(r.right() - 15.0, r.center().y), icon::CARET_DOWN, 12.0, theme::TEXT2);
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    if hit.clicked() {
        open = !open;
    }
    let mut picked = None;
    if open {
        let menu = Rect::from_min_size(r.left_bottom() + vec2(0.0, 5.0), vec2(r.width().max(220.0), names.len() as f32 * 32.0 + 10.0));
        egui::Area::new(id.with("menu")).order(egui::Order::Foreground).fixed_pos(menu.min).constrain(false).show(ui.ctx(), |ui| {
            ui.allocate_rect(menu, Sense::click());
            theme::panel(ui.painter(), menu, 8.0, theme::POP);
            for (i, n) in names.iter().enumerate() {
                let row = Rect::from_min_size(menu.min + vec2(5.0, 5.0 + i as f32 * 32.0), vec2(menu.width() - 10.0, 32.0));
                if menu_row(ui, row, "", n, i == now) {
                    picked = Some(i);
                }
            }
        });
        let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !menu.contains(p) && !r.contains(p)));
        open = !(outside || picked.is_some());
    }
    ui.data_mut(|d| d.insert_temp(id, open));
    picked
}

fn place([x, y, w, h]: [i32; 4]) -> Place {
    Place { x, y, w, h }
}

fn rect_of(p: Place) -> Rect {
    Rect::from_min_size(pos2(p.x as f32, p.y as f32), vec2(p.w as f32, p.h as f32))
}

fn copy(path: &Path) -> Done {
    let files = [path.to_string_lossy().into_owned()];
    let put = || {
        let _open = clipboard_win::Clipboard::new_attempts(10)?;
        clipboard_win::raw::empty()?;
        clipboard_win::raw::set_file_list(&files)
    };
    match put() {
        Ok(()) => Done::Copied,
        Err(e) => Done::Failed(e.to_string()),
    }
}

fn file_name(p: &Path) -> String {
    p.file_stem().map(|s| library::title(&s.to_string_lossy())).unwrap_or_default()
}

/// A slider's middle sounds like half as loud.
fn loudness(v: f32) -> f32 {
    v * v
}

/// HasteClip's faders, −60 to +12 dB, with most of the way for what's used most.
fn at_of(db: f32) -> f32 {
    ((db.clamp(-60.0, 12.0) + 60.0) / 72.0).powf(1.8)
}

fn db_of(at: f32) -> f32 {
    let db = at.clamp(0.0, 1.0).powf(1.0 / 1.8) * 72.0 - 60.0;
    // It holds on to 0 a little.
    if db.abs() < 0.6 { 0.0 } else { (db * 10.0).round() / 10.0 }
}

fn db_text(db: f32) -> String {
    let unit = tr("dB");
    if db <= -60.0 { format!("−∞ {unit}") } else { format!("{}{:.1} {unit}", if db > 0.0 { "+" } else if db < 0.0 { "−" } else { "" }, db.abs()) }
}

fn span(secs: f64) -> String {
    let s = secs as u64;
    if s >= 60 && s.is_multiple_of(60) { format!("{} {}", s / 60, tr("min")) } else { format!("{s} {}", tr("s")) }
}

/// What HasteClip says no with, in the overlay's language where it's known.
pub fn refusal(why: &str) -> String {
    match why {
        "Clipping isn't on" => tr("Clipping isn't on").into(),
        "Not understood" => tr("This HasteClip can't do that").into(),
        other => other.into(),
    }
}

fn source_icon(kind: &str) -> &'static str {
    match kind {
        "screen" | "display" => icon::MONITOR,
        "apps" => icon::GAME_CONTROLLER,
        "webcam" => icon::WEBCAM,
        "window" => icon::APP_WINDOW,
        "image" => icon::IMAGE,
        "text" => icon::TEXT_T,
        "web" => icon::GLOBE,
        "video" => icon::FILM_STRIP,
        _ => icon::STACK,
    }
}

fn sound_icon(kind: &str) -> &'static str {
    match kind {
        "microphone" => icon::MICROPHONE,
        "app" => icon::APP_WINDOW,
        "video" => icon::FILM_STRIP,
        _ => icon::MONITOR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a clipboard of the test's own: whoever's at the computer keeps theirs.
    #[test]
    fn copies_the_file() {
        use windows::Win32::System::StationsAndDesktops::{CreateWindowStationW, GetProcessWindowStation, SetProcessWindowStation};
        // SAFETY: plain calls; the station lives until the process ends.
        let (home, away) = unsafe { (GetProcessWindowStation().unwrap(), CreateWindowStationW(None, 0, 0x37f, None).unwrap()) };
        unsafe { SetProcessWindowStation(away) }.unwrap();
        let path = Path::new("C:\\клип (edit).mp4");
        let done = copy(path);
        let mut files: Vec<PathBuf> = Vec::new();
        {
            let _open = clipboard_win::Clipboard::new_attempts(10).unwrap();
            clipboard_win::raw::get_file_list_path(&mut files).unwrap();
        }
        unsafe { SetProcessWindowStation(home) }.unwrap();
        assert!(matches!(done, Done::Copied));
        assert_eq!(files, [path]);
    }

    #[test]
    fn brings_as_much_as_is_looked_for() {
        let path = std::env::temp_dir().join(format!("rewind-reach-{}.mp4", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let mut v = View::new(library::single(path.parent().unwrap(), &path).unwrap());
        // (There's a second of it, without a player.)
        assert_eq!(reach(&v), None);
        let mut to = |from: f64, wanted: Option<f64>, kept: f64| {
            v.live = Some(Live { end: Instant::now(), all: false, kept, coming: false });
            (v.range, v.wanted) = ((from, from + 10.0), wanted);
            reach(&v)
        };
        assert_eq!(to(-10.0, None, 300.0), Some(60));
        assert!(to(-100.0, None, 300.0).is_some_and(|n| (106..=108).contains(&n)));
        assert!(to(-10.0, Some(-150.0), 300.0).is_some_and(|n| (156..=158).contains(&n)));
        assert_eq!(to(-10.0, Some(-280.0), 300.0), None);
        assert_eq!(to(-10.0, None, 60.0), None);
        std::fs::remove_file(path).unwrap();
    }

    /// `HASTECLIP_OVERLAY_SHOTS`: where to put a picture of it.
    #[test]
    fn a_length_saves_with_one_click() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut canvas = crate::shot::Canvas::default();
        let mut run = |kept: f64, on: bool, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(520.0, 60.0))), events, ..Default::default() };
            let mut picked = None;
            let mut out = ctx.run_ui(raw, |ui| picked = savers(ui, pos2(10.0, 30.0), kept, on).0);
            canvas.textures(&out.textures_delta);
            out.textures_delta.clear();
            let names: Vec<(String, egui::Pos2)> = out.shapes.iter().filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect().center())),
                _ => None,
            }).collect();
            if let Some(dir) = std::env::var_os("HASTECLIP_OVERLAY_SHOTS").filter(|_| on && kept == 300.0) {
                canvas.save(&ctx, out, &image::RgbImage::from_pixel(520, 60, image::Rgb([40, 44, 48])), &Path::new(&dir).join("9-save.png"));
            }
            (picked, names)
        };
        let mut click = |kept: f64, on: bool, name: &str| {
            for _ in 0..3 {
                run(kept, on, vec![]);
            }
            let at = run(kept, on, vec![]).1.into_iter().find(|n| n.0 == name).unwrap_or_else(|| panic!("no {name}")).1;
            let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            run(kept, on, vec![egui::Event::PointerMoved(at)]);
            assert_eq!(run(kept, on, vec![press(true)]).0, None);
            let picked = run(kept, on, vec![press(false)]).0;
            assert_eq!(run(kept, on, vec![]).0, None, "saved once");
            picked
        };
        for (secs, asked) in [(15.0, 15), (30.0, 30), (60.0, 60), (120.0, 120), (300.0, 0)] {
            assert_eq!(click(300.0, true, &span(secs)), Some(asked));
        }
        assert_eq!(click(60.0, true, &span(60.0)), Some(0), "all of it");
        assert_eq!(click(300.0, false, &span(30.0)), None, "clipping's off");
        let names: Vec<String> = run(45.0, true, vec![]).1.into_iter().map(|n| n.0).collect();
        assert_eq!(names, [tr("Save").to_owned(), span(15.0), span(30.0), span(45.0)]);
    }

    #[test]
    fn faders_read_back() {
        for db in [-60.0, -24.0, -6.0, 0.0, 3.5, 12.0] {
            assert!((db_of(at_of(db)) - db).abs() < 0.11, "{db}");
        }
        assert_eq!(db_of(at_of(0.4)), 0.0);
    }
}
