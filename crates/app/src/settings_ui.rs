//! The Settings page: a panel of panes on the left, as Clips has its games,
//! and the chosen pane's settings beside it. Panes are grouped by what you're
//! trying to do rather than by codec jargon, and a pane's settings come in
//! groups under headings, each short enough to take in at once (Video's:
//! the picture's size, its motion, the file, and how it's captured).
//! Changes apply (and save) immediately; there's no Save button.
//!
//! Each setting is a row: what it is (and a line on why you'd change it) on the
//! left, the control on the right. In a narrow window the control moves under
//! its label, and the panes move into a menu on the heading. The search looks
//! through every pane: what it finds shows under its group's name, and the
//! panel dims the panes with nothing found. Things that reset or remove come
//! last on their pane.

use crate::ui_kit::Dismissed as _;
use egui::{Align2, Color32, FontId, Pos2, Rect, vec2};

use crate::settings::{self, Container, Encoder, OutputResolution, ShortcutAction, StreamDestination, StreamService};
use crate::theme::{self, W, icon};
use crate::ui_kit::{self, Btn, Choice, ChoiceField, Chosen, FIELD_W, Item, Kind, Preset, Row, Seg, ValueField};
use crate::{App, Page, export_ui, reveal_label, shortcuts, video_form};

/// Replay lengths offered as one-click choices (seconds).
pub(crate) const REPLAY_CHOICES: [u32; 8] = [15, 30, 60, 120, 300, 600, 1200, 1800];
/// The lengths a Save clip shortcut offers besides all that's kept (seconds).
const CLIP_LENGTHS: [u32; 7] = [15, 30, 60, 120, 300, 600, 1800];
/// The settings column's width.
const COLUMN: f32 = 680.0;

/// A pane of Settings, as the panel lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Pane {
    #[default]
    Clipping,
    Video,
    /// Going live: where to, and the stream's picture (where it's here:
    /// `capture::STREAMING`).
    Streaming,
    Clips,
    Shortcuts,
    #[cfg(target_os = "macos")]
    Permissions,
    App,
    /// Signing in, the plan (see `account_ui.rs`).
    Account,
    /// The library in the cloud: its room, backing up, what stays on this
    /// computer (see `cloud_ui.rs`).
    Cloud,
}

impl Pane {
    #[cfg(target_os = "macos")]
    pub(crate) const ALL: [Pane; 9] = [Pane::Clipping, Pane::Video, Pane::Streaming, Pane::Clips, Pane::Shortcuts, Pane::Permissions, Pane::App, Pane::Account, Pane::Cloud];
    #[cfg(not(target_os = "macos"))]
    pub(crate) const ALL: [Pane; 8] = [Pane::Clipping, Pane::Video, Pane::Streaming, Pane::Clips, Pane::Shortcuts, Pane::App, Pane::Account, Pane::Cloud];

    /// The panes there are here (Streaming only where it streams).
    pub(crate) fn here() -> impl Iterator<Item = Pane> {
        Self::ALL.into_iter().filter(|p| *p != Pane::Streaming || capture::STREAMING)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Pane::Clipping => "Clipping",
            Pane::Video => "Video",
            Pane::Streaming => "Streaming",
            Pane::Clips => "Clips",
            Pane::Shortcuts => "Shortcuts",
            #[cfg(target_os = "macos")]
            Pane::Permissions => "Permissions",
            Pane::App => "App",
            Pane::Account => "Account",
            Pane::Cloud => "Cloud storage",
        }
    }

    /// Its icon in the panel (filled, as the library's are).
    fn icon(self) -> &'static str {
        use egui_phosphor::fill as f;
        match self {
            Pane::Clipping => f::TIMER,
            Pane::Video => f::VIDEO_CAMERA,
            Pane::Streaming => f::BROADCAST,
            Pane::Clips => f::FOLDER_SIMPLE,
            Pane::Shortcuts => f::KEYBOARD,
            #[cfg(target_os = "macos")]
            Pane::Permissions => f::SHIELD_CHECK,
            Pane::App => f::APP_WINDOW,
            Pane::Account => f::USER_CIRCLE,
            Pane::Cloud => f::CLOUD,
        }
    }

    /// Its groups, top to bottom: the first goes by the pane's name (on
    /// the heading), the others under their own.
    fn groups(self) -> &'static [&'static str] {
        match self {
            Pane::Clipping => &["Clipping", "Saved sound", "Voice"],
            Pane::Video => &["Video", "Motion", "File", "Capture"],
            Pane::Streaming => &["Streaming"],
            Pane::Clips => &["Clips", "Screenshots"],
            Pane::Shortcuts => &["Shortcuts"],
            #[cfg(target_os = "macos")]
            Pane::Permissions => &["Permissions"],
            Pane::App => &["App", "About"],
            Pane::Account => &["Account"],
            Pane::Cloud => &["Cloud storage"],
        }
    }
}

/// A group's rows, filtered by the search: each row says its words, and the
/// group shows only matching rows.
pub(crate) struct Filter {
    q: String,
}

impl Filter {
    pub(crate) fn shows(&self, words: &[&str]) -> bool {
        self.q.is_empty() || words.iter().any(|w| w.to_lowercase().contains(&self.q))
    }
}

/// What finds the overlay's switch.
const OVERLAY_WORDS: &[&str] = &["in-game overlay", "overlay", "look back", "rewind", "instant replay", "what just happened"];

/// Whether a group has rows the search finds (with nothing typed, whether
/// it's on this system at all).
fn group_matches(name: &str, f: &Filter) -> bool {
    match name {
        "Clipping" => f.shows(&["clip length", "replay buffer duration", "start clipping when hasteclip opens", "auto start", "memory"]) || f.shows(STEAM_WORDS),
        "Video" => f.shows(RESOLUTION_WORDS) || f.shows(SHAPE_WORDS),
        "Motion" => f.shows(FPS_WORDS) || capture::frame_blending() && f.shows(BLEND_WORDS),
        "File" => f.shows(CODEC_WORDS) || f.shows(QUALITY_WORDS) || f.shows(ENCODER_WORDS) || f.shows(FORMAT_WORDS),
        "Capture" => SCREEN_CAPTURE && f.shows(SCREEN_CAPTURE_WORDS),
        "Streaming" => capture::STREAMING && f.shows(STREAM_WORDS),
        "Clips" => f.shows(&["clips folder", "location", "directory", "folder per game", "name clips after what happened", "game events", "osu", "names", "delete", "trash", "permanently", "output", "titles", "recycle", "keep the library under", "size", "limit", "space", "auto delete", "oldest", "storage", "full"]),
        "Screenshots" => capture::SCREENSHOTS && f.shows(&["screenshots", "take a screenshot", "shortcut", "hotkey", "format", "png", "jpg", "jpeg", "copy", "clipboard", "paste", "keyboard"]),
        "Saved sound" => f.shows(&["play a sound when a clip is saved", "sound", "volume", "record the sound", "in clip", "add your own"]),
        "Shortcuts" => f.shows(&["shortcuts", "hotkey", "keyboard", "save clip", "take a screenshot", "start or stop clipping", "start or stop recording", "fullscreen games", "input monitoring", "permission", "system settings"]),
        #[cfg(target_os = "macos")]
        "Permissions" => crate::setup::Need::ALL.iter().any(|n| f.shows(n.words()) || f.shows(&[n.label()])) || f.shows(&["permissions", "privacy", "allow"]),
        "Voice" => f.shows(&["save by voice", "hasteclip that", "speech", "command", "voice samples", "review", "keep", "improve", "listen to", "microphone"]),
        "App" => (overlay::OFFERED && f.shows(OVERLAY_WORDS)) || (crate::elevate::OFFERED && f.shows(&["run as administrator", "administrator", "admin", "elevated", "shortcuts in games"])) || f.shows(&["appearance", "theme", "dark", "light", "system", "clock", "time", "12-hour", "24-hour", "am", "pm", "open at login", "autostart", "startup", "start with", "start in the tray", "start in the menu bar", "start minimized", "start minimised", "closing the window", "tray", "menu bar", "quit", "discord", "activity", "rich presence"]),
        "About" => f.shows(&["update", "version", "what's new", "license", "licence", "about", "source code", "copyright", "open source", "reset", "defaults"]),
        "Account" => f.shows(crate::account_ui::ACCOUNT_WORDS),
        "Cloud storage" => f.shows(crate::cloud_ui::CLOUD_WORDS),
        _ => false,
    }
}

impl App {
    /// Settings at `pane`, as the panel opens it: the search cleared and
    /// Clip names closed.
    pub(crate) fn open_settings(&mut self, pane: Pane) {
        self.page = Page::Settings;
        self.settings_pane = pane;
        self.settings_query.clear();
        self.naming_open = false;
    }

    pub(crate) fn settings_page(&mut self, ui: &mut egui::Ui) {
        // ⌘F: search.
        if !ui_kit::overlay_open(ui.ctx()) && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            ui.memory_mut(|m| m.request_focus(egui::Id::new("settings_search")));
        }
        let f = Filter { q: self.settings_query.trim().to_lowercase() };
        let searching = !f.q.is_empty();
        // The panel where Clips has its own, from the rail's edge (the
        // page's margin is inside it); the pane beside it.
        let full = ui.max_rect();
        let wide = full.width() >= crate::library_view::PANEL_FROM;
        let edge = full.left() - ui_kit::PAGE_MARGIN as f32;
        let panel = Rect::from_min_max(Pos2::new(edge, full.top()), Pos2::new(edge + crate::library_view::PANEL_W, full.bottom()));
        let page = Rect::from_min_max(Pos2::new(if wide { panel.right() + 24.0 } else { full.left() }, full.top()), full.max);
        let mut page_ui = ui.new_child(egui::UiBuilder::new().max_rect(page).layout(egui::Layout::top_down(egui::Align::Min)));
        self.settings_head(&mut page_ui, wide, searching);
        ui_kit::arrive(&mut page_ui, |ui| {
            if self.naming_open && !searching {
                self.naming_page(ui);
            } else {
                self.settings_content(ui, &f);
            }
        });
        if wide {
            let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel).layout(egui::Layout::top_down(egui::Align::Min)));
            self.settings_panel(&mut panel_ui, &f);
        }
        self.reset_dialog(ui.ctx());
    }

    /// The panel: the title and search, then the card of panes. While
    /// searching, none is chosen and those with nothing found are dimmed.
    fn settings_panel(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let p = theme::pal(ui);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, p.base);
        // As the library's: the card's rows line up with the page title,
        // the same gap below the card as beside it.
        let side = ui_kit::PAGE_MARGIN as f32 - 10.0;
        let inner = Rect::from_min_max(rect.min + vec2(side, 0.0), rect.max - vec2(0.0, side));
        let head = Rect::from_min_size(inner.min, vec2(inner.width(), crate::shell::HEAD_H));
        crate::shell::drag_window_area(ui, Rect::from_min_size(head.min, vec2(70.0, head.height())), "settings_panel_head");
        let title_x = rect.left() + ui_kit::PAGE_MARGIN as f32;
        let mut hui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(Pos2::new(title_x, head.top()), head.max)).layout(egui::Layout::left_to_right(egui::Align::Center)));
        hui.label(theme::text("Settings", 20.0, W::Semibold).color(p.text));
        hui.add_space(6.0);
        hui.allocate_ui(vec2(ui_kit::SEARCH_W.min(hui.available_width()), ui_kit::CONTROL_H), |ui| crate::library_view::search_field(ui, "settings_search", &mut self.settings_query, "Search"));
        let card = Rect::from_min_max(Pos2::new(inner.left(), head.bottom()), inner.max);
        ui.painter().rect_filled(card, ui_kit::CARD_RADIUS, p.raise);
        let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(card.shrink(6.0)).layout(egui::Layout::top_down(egui::Align::Min)));
        cui.spacing_mut().item_spacing.y = 2.0;
        let searching = !f.q.is_empty();
        let locked = self.locked_while();
        for pane in Pane::here() {
            let chosen = !searching && self.settings_pane == pane;
            let found = searching.then(|| pane.groups().iter().any(|g| group_matches(g, f)));
            let lock = if pane == Pane::Video { locked.as_deref() } else { None };
            if pane_row(&mut cui, pane, chosen, found, lock).clicked() {
                self.open_settings(pane);
            }
        }
    }

    /// The heading beside the panel: the pane's name (Video's says it's
    /// locked while capturing), Clip names with the way back, or Results
    /// while searching. Narrow, the panes are in a menu on it, beside the
    /// search.
    fn settings_head(&mut self, ui: &mut egui::Ui, wide: bool, searching: bool) {
        let mut back = false;
        self.page_head_folding(ui, "", |app, ui, tight| {
            let p = theme::pal(ui);
            if app.naming_open && !searching {
                back = Btn::icon(Kind::Ghost, icon::CARET_LEFT).tip("Back  (Esc)").show(ui).clicked();
                ui.label(theme::text("Clip names", 15.0, W::Semibold).color(p.text));
                return;
            }
            let title = if searching { "Results" } else { app.settings_pane.label() };
            if wide {
                ui.label(theme::text(title, 15.0, W::Semibold).color(p.text));
            } else {
                app.pane_menu(ui, title);
                ui.allocate_ui(vec2(ui_kit::SEARCH_W.min(ui.available_width()), ui_kit::CONTROL_H), |ui| crate::library_view::search_field(ui, "settings_search", &mut app.settings_query, "Search"));
            }
            if !searching && app.settings_pane == Pane::Video {
                app.video_lock(ui, tight);
            }
        });
        if back {
            self.naming_open = false;
        }
    }

    /// The panes in a menu on the heading, when the window is too narrow for
    /// the panel.
    fn pane_menu(&mut self, ui: &mut egui::Ui, title: &str) {
        let r = Btn::ghost(title).trail(icon::CARET_DOWN).id("settings_pane_menu").show(ui);
        let searching = !self.settings_query.trim().is_empty();
        let mut picked = None;
        ui_kit::menu_popup(&r, true, 200.0, |ui| {
            for pane in Pane::here() {
                if Item::new(pane.label()).check(!searching && self.settings_pane == pane).show(ui).clicked() {
                    picked = Some(pane);
                }
            }
        });
        if let Some(pane) = picked {
            self.open_settings(pane);
        }
    }

    /// The pane's groups, or what the search finds in every pane, each group
    /// under its name.
    fn settings_content(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let searching = !f.q.is_empty();
        // Each pane keeps its place, and the results theirs.
        let id = if searching { "settings_results".to_owned() } else { format!("settings_{}", self.settings_pane.label()) };
        ui_kit::scroll(ui, &id, |ui| {
            let width = ui.available_width().min(COLUMN);
            ui.vertical(|ui| {
                ui.set_width(width);
                if searching {
                    let found: Vec<&str> = Pane::here().flat_map(|p| p.groups().iter().copied()).filter(|g| group_matches(g, f)).collect();
                    // Video's lock by the first of its groups found, as on its pane's heading.
                    let locked_at = found.iter().position(|g| Pane::Video.groups().contains(g));
                    for (i, name) in found.iter().enumerate() {
                        self.group_head(ui, name, i == 0, locked_at == Some(i));
                        self.settings_group(ui, name, f);
                    }
                    if found.is_empty() {
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| {
                            let p = theme::pal(ui);
                            ui.label(theme::text(format!("No settings match “{}”", self.settings_query.trim()), 15.0, W::Semibold).color(p.text));
                            ui.add_space(4.0);
                            ui.label(theme::text("Try a word like frame rate, folder or shortcut.", 13.5, W::Regular).color(p.text3));
                        });
                    }
                } else {
                    ui_kit::gap(ui, 4.0);
                    for (i, name) in self.settings_pane.groups().iter().filter(|g| group_matches(g, f)).enumerate() {
                        if i > 0 {
                            self.group_head(ui, name, false, false);
                        }
                        self.settings_group(ui, name, f);
                    }
                }
                ui.add_space(28.0);
            });
        });
    }

    /// One group's rows, filtered by the search.
    fn settings_group(&mut self, ui: &mut egui::Ui, name: &str, f: &Filter) {
        match name {
            "Clipping" => self.clipping_group(ui, f),
            "Video" => self.video_group(ui, f),
            "Motion" => self.motion_group(ui, f),
            "File" => self.file_group(ui, f),
            "Capture" => self.capture_group(ui, f),
            "Streaming" => self.streaming_group(ui, f),
            "Clips" => self.clips_group(ui, f),
            "Screenshots" => self.screenshots_group(ui, f),
            "Saved sound" => self.sound_group(ui, f),
            "Shortcuts" => self.shortcuts_group(ui, f),
            #[cfg(target_os = "macos")]
            "Permissions" => self.permissions_group(ui, f),
            "Voice" => self.voice_group(ui, f),
            "App" => self.app_group(ui, f),
            "About" => self.about_group(ui, f),
            "Account" => self.account_group(ui, f),
            "Cloud storage" => self.cloud_group(ui, f),
            _ => {}
        }
    }

    /// A group's heading (a pane's first group has the pane's own). `lock`:
    /// Video's lock beside it, saying why.
    fn group_head(&mut self, ui: &mut egui::Ui, name: &str, first: bool, lock: bool) {
        ui_kit::section_head(ui, name, first, |ui| {
            if lock {
                self.video_lock(ui, false);
            }
        });
    }

    /// Video's settings are fixed when capture starts: while capturing, by
    /// its name, the lock and why (`tight`: the lock, why on hover). Stopping
    /// is the clipping bar's, not here too.
    fn video_lock(&self, ui: &mut egui::Ui, tight: bool) {
        let Some(why) = self.locked_while() else { return };
        let p = theme::pal(ui);
        ui.add_space(4.0);
        if tight {
            ui.label(theme::ic(icon::LOCK_SIMPLE, 13.0).color(p.text3)).on_hover_text(why);
        } else {
            ui.label(theme::text(format!("{}  {why}", icon::LOCK_SIMPLE), 12.5, W::Regular).color(p.text3));
        }
    }

    /// "Locked while clipping" (or recording, or streaming), while a
    /// setting fixed at capture start can't change.
    fn locked_while(&self) -> Option<String> {
        (!self.rec_state.idle()).then(|| format!("Locked while {}", self.rec_state.words()))
    }

    /// Why a setting fixed at capture start is locked now, if it is.
    fn lock(&self) -> Option<String> {
        (!self.rec_state.idle()).then(|| format!("Stop {} to change this", self.rec_state.words()))
    }

    /// Frame blending's lock: none where it changes while capturing (it's
    /// taken up at the next frame), else as the rest of Video's.
    fn blend_lock(&self) -> Option<String> {
        if capture::BLEND_WHILE_CAPTURING { None } else { self.lock() }
    }

    fn clipping_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let bytes = self.estimated_bytes(self.settings.replay_seconds as f64);
        let heavy = capture::total_memory().is_some_and(|t| bytes > t as f64 / 4.0);
        let note = format!("Save clip keeps the last {}. About {} in memory.", length_words(self.settings.replay_seconds), human_bytes(bytes));
        let note = if heavy { format!("{note} That's over a quarter of this computer's memory: games may slow down.") } else { note };
        ui_kit::list(ui, "clipping", |l| {
            if f.shows(&["clip length", "replay buffer duration", "memory"]) {
                l.row(Row::new("Clip length").tip("Clip length", "How far back Save clip reaches. While clipping, that much is kept in memory, so a longer or sharper clip uses more of it.").note(note).warn(heavy), |ui| {
                    self.length_field(ui);
                });
            }
            if f.shows(&["start clipping when hasteclip opens", "auto start"]) {
                l.row(Row::new("Start clipping when HasteClip opens"), |ui| ui_kit::switch(ui, &mut self.settings.auto_start_buffer));
            }
            if f.shows(STEAM_WORDS) {
                l.row(Row::new("Pause while Steam records").tip("Pause while Steam records", STEAM_TIP).note(self.steam_note()), |ui| ui_kit::switch(ui, &mut self.settings.pause_for_steam));
            }
        });
    }

    /// Pause while Steam records' note: what Steam is recording now, or
    /// what its Game Recording is set to.
    fn steam_note(&self) -> String {
        use crate::steam_recording::Mode;
        let mode = self.steam.mode();
        if let Some(r) = self.steam.recording() {
            let game = r.game.unwrap_or_else(|| "a game".into());
            return if self.steam_pause.paused() { format!("Steam is recording {game}, so clipping is paused") } else { format!("Steam is recording {game}") };
        }
        match mode {
            None => String::new(),
            Some(Mode::NoSteam) => "Steam isn't installed".into(),
            Some(Mode::Off) => "Steam's Game Recording is off".into(),
            Some(Mode::Background) => "Steam records in the background".into(),
            Some(Mode::Manual) => "Steam records when you start it".into(),
        }
    }

    /// Video's first group: the picture's size and shape.
    fn video_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let lock = self.lock();
        let size = self.recorded_size();
        let native = capture::frame_size(&self.video_source(), capture::VideoSize { shape: self.settings.capture_shape(), ..Default::default() });
        let screen = capture::frame_size(&self.video_source(), Default::default());
        let res_note = match (size, native) {
            // A custom size: its boxes say it.
            _ if self.settings.resolution.exact().is_some() => String::new(),
            (Some((w, h)), Some((nw, nh))) if self.settings.resolution.short_side().is_some_and(|t| t > nw.min(nh)) => format!("Records at {w}×{h}: your display's size, it isn't made bigger"),
            (Some((w, h)), _) => format!("Records at {w}×{h}"),
            _ => String::new(),
        };
        let mut locked_click = false;
        ui_kit::list(ui, "video", |l| {
            if f.shows(RESOLUTION_WORDS) {
                let (_, c) = l.row(Row::new("Resolution").tip("Resolution", RESOLUTION_TIP).note(res_note.clone()).locked(lock.clone()), |ui| self.resolution_field(ui));
                locked_click |= c;
            }
            // What Fit, Fill or Stretch does to the screen, said, and where
            // that's changed: how it sits in the video is the screen's, on
            // Sources. In the screen's own shape, for when it changes.
            if f.shows(SHAPE_WORDS) {
                let placed = self.settings.screen.placed.is_some();
                let what = if self.settings.screen_placement().crop.is_some() { "crop" } else { "screen" };
                let framing = (!placed).then_some(self.settings.framing);
                let apps = matches!(self.settings.capture, settings::CaptureTarget::Apps { .. });
                // The video's shape: one of its own, else the screen's.
                let own = self.settings.capture_shape();
                let video = own.or_else(|| screen.map(|(w, h)| capture::Shape { w, h, framing: capture::Framing::Fill }));
                let shaped = video.zip(self.screen_picture());
                let note = match shaped {
                    Some((shape, size)) if own.is_none() && same_shape(shape, size) => changed_shape_note(framing, apps),
                    Some((shape, size)) => framing_note(framing, shape, size, what),
                    None => String::new(),
                };
                let go = shaped.is_some_and(|(shape, size)| own.is_none() || !same_shape(shape, size)).then_some(SHAPE_GO);
                let (_, c) = l.row(Row::new("Aspect ratio").tip("Aspect ratio", SHAPE_TIP).note(note).go(go).locked(lock.clone()), |ui| self.shape_field(ui, screen));
                locked_click |= c;
                if ui_kit::take_row_go(l.ui.ctx(), "Aspect ratio") {
                    self.show_screen_card();
                }
            }
        });
        self.say_locked(locked_click, lock);
    }

    /// How the video looks, as this page's Video pane has it: its size,
    /// motion and quality. The Sources page's video dialog shows them (the
    /// size over its preview opens it).
    pub(crate) fn video_look_rows(&mut self, ui: &mut egui::Ui) {
        let all = Filter { q: String::new() };
        self.video_group(ui, &all);
        ui_kit::gap(ui, 8.0);
        self.motion_group(ui, &all);
        ui_kit::gap(ui, 8.0);
        let lock = self.lock();
        let clicked = ui_kit::list(ui, "video_quality", |l| self.quality_row(l, &lock));
        self.say_locked(clicked, lock);
    }

    /// Video's motion: the frame rate, and frame blending's motion blur
    /// made from faster captures than it.
    fn motion_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let lock = self.lock();
        let blend_lock = self.blend_lock();
        let max_blend = capture::max_blend_rate(&self.video_source());
        let blends = settings::blend_choices(self.settings.fps, max_blend);
        let samples = self.settings.blend_samples();
        let blend_note = if blends.is_empty() {
            max_blend.map_or(String::new(), |hz| format!("Your display shows {hz} pictures a second: blending needs {} fps or less", hz / 2))
        } else if samples > 1 && !self.rec_state.idle() && capture::BLEND_WHILE_CAPTURING {
            format!("Captured at {} fps, blended down to {}. Changes take effect at once", self.settings.fps * samples, self.settings.fps)
        } else if samples > 1 {
            format!("Captured at {} fps, blended down to {}", self.settings.fps * samples, self.settings.fps)
        } else {
            String::new()
        };
        let fps_note = max_blend.filter(|hz| self.settings.fps > *hz).map_or(String::new(), |hz| format!("More than your display shows ({hz} Hz). Fine for games running faster."));
        let mut locked_click = false;
        ui_kit::list(ui, "video_motion", |l| {
            if f.shows(FPS_WORDS) {
                let (_, c) = l.row(Row::new("Frame rate").note(fps_note.clone()).locked(lock.clone()), |ui| self.fps_field(ui));
                locked_click |= c;
            }
            if capture::frame_blending() && f.shows(BLEND_WORDS) {
                let (_, c) = l.row(Row::new("Frame blending").tip("Frame blending", "Captures faster than the frame rate and averages the pictures into each frame, for smooth motion like motion blur. It goes into clips, recordings and the stream alike. On macOS and Linux, up to your display's refresh rate.").note(blend_note.clone()).locked(blend_lock.clone()), |ui| self.blend_field(ui, &blends, blend_note));
                locked_click |= c;
            }
        });
        self.say_locked(locked_click, lock);
    }

    /// Quality's row: a level for the picture and frame rate recorded, or a
    /// bitrate of your own, and what that comes to. Whether it was clicked
    /// while it's locked.
    fn quality_row(&mut self, l: &mut ui_kit::List, lock: &Option<String>) -> bool {
        const ABOUT: &str = "How much detail each second gets. Fast motion needs more, and files grow with it. Balanced looks good in fast motion at this size and frame rate.";
        let note = format!("About {} per minute", human_bytes(self.estimated_bytes(60.0)));
        let levels = self.recommended_mbps().map(presets_for);
        let (_, clicked) = l.row(Row::new("Quality").tip("Quality", ABOUT).note(note).locked(lock.clone()), |ui| {
            if let Some(mbps) = video_form::recording_quality(self.settings.video_bitrate_mbps, levels).show(ui, "video_quality") {
                self.settings.video_bitrate_mbps = mbps;
            }
        });
        clicked
    }

    /// Video's file: how much detail it keeps (and so how big it is), its
    /// codec, what encodes it, and its format.
    fn file_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let lock = self.lock();
        // Found out at start, off this thread: until then, the choice as it is.
        let av1 = capture::av1_support_now();
        let mut locked_click = false;
        ui_kit::list(ui, "video_file", |l| {
            if f.shows(QUALITY_WORDS) {
                locked_click |= self.quality_row(l, &lock);
            }
            // Not on macOS: no Mac encodes AV1 (VideoToolbox has none), so
            // recordings there are H.264 and there's nothing to pick. AV1
            // clips from other computers still play and export.
            if capture::AV1_RECORDING && f.shows(CODEC_WORDS) {
                let (note, warn) = codec_note(self.settings.codec, self.settings.encoder, av1);
                let row = Row::new("Codec")
                    .tip(
                        "Codec",
                        "H.264 plays in every app and browser. AV1 keeps the same detail in smaller files on newer graphics cards (RTX 40-series, RX 7000-series, Intel Arc). Live streams always use H.264.",
                    )
                    .note(note)
                    .warn(warn)
                    .locked(lock.clone());
                let (_, c) = l.row(row, |ui| {
                    let chosen = usize::from(self.settings.codec == settings::VideoCodec::Av1);
                    let opts = [Seg::from("H.264"), Seg::from("AV1")];
                    // AV1 can be picked where something here records it; set
                    // where nothing does (settings brought from another
                    // computer), H.264 can be picked back (the note says why).
                    let can = av1.is_some_and(|a| a.any()) || self.settings.codec == settings::VideoCodec::Av1;
                    if let Some(i) = ui_kit::segmented_opts(ui, "video_codec", &opts, chosen, Some(FIELD_W), ui.is_enabled() && can) {
                        let next = if i == 0 { settings::VideoCodec::H264 } else { settings::VideoCodec::Av1 };
                        if next != self.settings.codec {
                            let old_rec = self.recommended_mbps();
                            self.settings.codec = next;
                            let new_rec = self.recommended_mbps();
                            self.settings.video_bitrate_mbps = carry_over_preset_mbps(self.settings.video_bitrate_mbps, old_rec, new_rec);
                        }
                    }
                });
                locked_click |= c;
            }
            if f.shows(ENCODER_WORDS) {
                let (_, c) = l.row(Row::new("Encoder").tip("Encoder", "Hardware encoding barely affects your game's frame rate. Software is slower and uses the CPU.").locked(lock.clone()), |ui| {
                    let r = ui_kit::select(ui, self.settings.encoder.label(), FIELD_W);
                    ui_kit::menu_popup(&r, false, 260.0, |ui| {
                        for e in [Encoder::Auto, Encoder::Hardware, Encoder::Software] {
                            if Item::new(e.label()).check(self.settings.encoder == e).show(ui).clicked() {
                                self.settings.encoder = e;
                            }
                        }
                    });
                });
                locked_click |= c;
            }
            if f.shows(FORMAT_WORDS) {
                // MP4 while recordings are AV1 (ffmpeg writes no AV1 into
                // MOV); the format chosen is kept for H.264.
                let av1_locked = self.recording_codec() == settings::VideoCodec::Av1;
                let mut row = Row::new("File format").tip("File format", "MP4 plays everywhere. MOV is for QuickTime and Final Cut.").locked(lock.clone());
                if av1_locked {
                    row = row.note("AV1 recordings are saved as MP4");
                }
                let (_, c) = l.row(row, |ui| {
                    let chosen = if av1_locked { 0 } else { usize::from(self.settings.container == Container::Mov) };
                    if let Some(i) = ui_kit::segmented_opts(ui, "container", &[Seg::from("MP4"), Seg::from("MOV")], chosen, Some(FIELD_W), ui.is_enabled() && !av1_locked) {
                        self.settings.container = if i == 0 { Container::Mp4 } else { Container::Mov };
                    }
                });
                locked_click |= c;
            }
        });
        self.say_locked(locked_click, lock);
    }

    /// How the screen's captured (Windows). Game capture is the Screen
    /// source's own (its settings, on the Sources page).
    fn capture_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let lock = self.lock();
        let mut locked_click = false;
        ui_kit::list(ui, "video_capture", |l| {
            if SCREEN_CAPTURE && f.shows(SCREEN_CAPTURE_WORDS) {
                let apps = matches!(self.settings.capture, settings::CaptureTarget::Apps { .. });
                let (note, warn) = screen_capture_note(self.settings.screen_capture, apps, capture::screen_capture_in_use(), capture::screen_capture_auto_duplicates());
                let (_, c) = l.row(Row::new("Screen capture").tip("Screen capture", SCREEN_CAPTURE_TIP).note(note).warn(warn).locked(lock.clone()), |ui| {
                    let r = ui_kit::select(ui, self.settings.screen_capture.label(), FIELD_W);
                    ui_kit::menu_popup(&r, false, 260.0, |ui| {
                        for m in settings::ScreenCapture::ALL {
                            if Item::new(m.label()).check(self.settings.screen_capture == m).show(ui).clicked() {
                                self.settings.screen_capture = m;
                            }
                        }
                    });
                });
                locked_click |= c;
            }
        });
        self.say_locked(locked_click, lock);
    }

    /// Where Go live streams to: each place with its stream key (dots
    /// unless shown), on or off, and what it's sent (its own size, frame
    /// rate and bitrate: Twitch takes less than YouTube), then adding one.
    /// Locked while live: what the stream was started with stays.
    fn streaming_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let live = self.rec_state.streaming;
        let lock = live.then(|| "End the stream to change this".to_owned());
        let status = if live { self.stream_status.get() } else { Vec::new() };
        let recorded = self.recorded_size();
        let rec_fps = self.settings.fps;
        let rates = capture::stream::stream_rates(rec_fps);
        let looks = self.settings.blend_samples();
        let mut remove = None;
        let mut add = None;
        let mut locked_click = false;
        // Two of a service are told apart: "Twitch", "Twitch 2".
        let names: Vec<String> = {
            let ds = &self.settings.stream.destinations;
            ds.iter()
                .enumerate()
                .map(|(i, d)| {
                    let n = ds[..i].iter().filter(|e| e.name() == d.name()).count();
                    if n == 0 { d.name() } else { format!("{} {}", d.name(), n + 1) }
                })
                .collect()
        };
        // Going live takes all of the bitrate, for each place at once.
        let upload: u32 = self.settings.stream.ready().map(|d| d.kbps + 192).sum();
        let places = self.settings.stream.ready().count();
        // The stream's destinations, in order: the ready ones went.
        let mut sent = status.iter();
        ui_kit::list(ui, "streaming", |l| {
            if !f.shows(STREAM_WORDS) {
                return;
            }
            if self.settings.stream.destinations.is_empty() {
                l.row(Row::new("Nowhere to stream to yet").note("Add Twitch, YouTube, Kick or a server of your own, with its stream key. Go live sends to all of them at once."), |_| {});
            }
            for (i, d) in self.settings.stream.destinations.iter_mut().enumerate() {
                let went = (live && d.enabled && d.missing().is_none()).then(|| sent.next()).flatten();
                let note = match (went, d.missing()) {
                    (Some(s), _) => crate::shell::link_words(s),
                    (None, Some(what)) => format!("Add {what}, from {}", d.service.key_from()),
                    (None, None) if d.enabled => "Goes live with Go live".to_owned(),
                    (None, None) => "Off: Go live leaves it out".to_owned(),
                };
                let warn = went.is_some_and(|s| matches!(s.link, capture::stream::Link::Waiting { .. }));
                let (_, c) = l.row(Row::new(&names[i]).note(note).warn(warn).locked(lock.clone()), |ui| {
                    if Btn::icon(Kind::Ghost, icon::TRASH).small().tip("Remove").show(ui).clicked() {
                        remove = Some(i);
                    }
                    ui_kit::switch(ui, &mut d.enabled);
                    let shown_id = egui::Id::new(("stream_key_shown", i));
                    let shown = ui.data(|m| m.get_temp::<bool>(shown_id)).unwrap_or(false);
                    if Btn::icon(Kind::Ghost, if shown { icon::EYE_SLASH } else { icon::EYE }).small().tip(if shown { "Hide the key" } else { "Show the key" }).show(ui).clicked() {
                        ui.data_mut(|m| m.insert_temp(shown_id, !shown));
                    }
                    let width = (ui.available_width() - 8.0).clamp(120.0, 220.0);
                    ui_kit::secret_field(ui, egui::Id::new(("stream_key", i)), &mut d.key, "Stream key", shown, width);
                });
                locked_click |= c;
                // Where it goes (Kick's and another server's own), and what
                // it's sent: under it while it's on.
                l.well(("stream_well", i), d.enabled, |l| {
                    if d.service.server().is_none() {
                        let hint = if d.service == StreamService::Kick { "rtmps://….live-video.net/app" } else { "rtmp://server/app" };
                        let (_, c) = l.row(Row::new("Server").kid().locked(lock.clone()), |ui| {
                            let width = (ui.available_width() - 8.0).clamp(160.0, 300.0);
                            ui.allocate_ui(vec2(width, ui_kit::CONTROL_H), |ui| ui_kit::text_field(ui, &mut d.server, hint));
                        });
                        locked_click |= c;
                    }
                    let size = recorded.map(|(w, h)| capture::output_size(w, h, d.quality().short_side));
                    let res_note = size.map_or(String::new(), |(w, h)| format!("Streams at {w}×{h}"));
                    let (_, c) = l.row(Row::new("Resolution").kid().note(res_note).locked(lock.clone()), |ui| stream_resolution_field(ui, i, d, recorded));
                    locked_click |= c;
                    let fps = capture::stream::stream_rate(rec_fps, d.fps);
                    let (_, c) = l.row(Row::new("Frame rate").tip("Stream frame rate", STREAM_FPS_TIP).kid().note(stream_fps_note(rec_fps, fps, looks)).locked(lock.clone()), |ui| stream_fps_field(ui, i, d, &rates, rec_fps));
                    locked_click |= c;
                    let (note, over) = stream_bitrate_note(d);
                    let (_, c) = l.row(Row::new("Bitrate").tip("Stream bitrate", STREAM_BITRATE_TIP).kid().note(note).warn(over).locked(lock.clone()), |ui| stream_bitrate_field(ui, i, d));
                    locked_click |= c;
                });
            }
            let note = (places > 1).then(|| format!("Going live takes about {} Mbps of your upload in all", mbps_words(f64::from(upload) / 1000.0)));
            let (_, c) = l.row(Row::new("Add a place to stream to").note(note.unwrap_or_default()).locked(lock.clone()), |ui| {
                let r = Btn::normal("Add").with_icon(icon::PLUS).trail(icon::CARET_DOWN).small().id("add_stream_destination").show(ui);
                ui_kit::menu_popup(&r, false, 200.0, |ui| {
                    for s in StreamService::ALL {
                        if Item::new(s.label()).show(ui).clicked() {
                            add = Some(s);
                        }
                    }
                });
            });
            locked_click |= c;
        });
        if let Some(i) = remove {
            let gone = self.settings.stream.destinations.remove(i);
            self.toast_icon(icon::TRASH, format!("Removed {}", gone.name()));
        }
        if let Some(s) = add {
            self.settings.stream.destinations.push(StreamDestination::new(s));
        }
        self.say_locked(locked_click, lock);
    }

    /// A locked row's control was clicked: why it's locked, in a toast.
    pub(crate) fn say_locked(&mut self, clicked: bool, why: Option<String>) {
        if clicked && let Some(why) = why {
            self.toast_icon(icon::LOCK_SIMPLE, why);
        }
    }

    fn clips_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let p = theme::pal(ui);
        let t = &self.settings.game_titles;
        let example = if t.cs2 { "3 kills on Mirage".to_owned() } else if t.osu { crate::osu_plays::example(t) } else if t.league { "Pentakill as Jinx".to_owned() } else { "Rampage as Juggernaut".to_owned() };
        ui_kit::list(ui, "clips", |l| {
            if f.shows(&["clips folder", "location", "directory", "output"]) {
                let path = self.settings.output_dir.display().to_string();
                let home = dirs::home_dir().map(|h| h.display().to_string()).unwrap_or_default();
                let short = if !home.is_empty() && path.starts_with(&home) { format!("~{}", &path[home.len()..]) } else { path.clone() };
                l.row(Row::new("Clips folder"), |ui| {
                    if Btn::icon(Kind::Ghost, icon::FOLDER_OPEN).small().tip(reveal_label()).show(ui).clicked() {
                        let _ = std::fs::create_dir_all(&self.settings.output_dir);
                        let _ = crate::clips::open_in_default_app(&self.settings.output_dir);
                    }
                    if Btn::normal("Change").small().show(ui).clicked()
                        && let Some(dir) = rfd::FileDialog::new().set_directory(&self.settings.output_dir).pick_folder()
                    {
                        self.settings.output_dir = dir;
                        self.refresh_clips();
                    }
                    let room = (ui.available_width() - 8.0).clamp(60.0, 240.0);
                    // Laid out here: a label would lay a job out again with
                    // its own wrapping, and show all of a long path.
                    let shown = ui.painter().layout_job(ui_kit::single_line_job(&short, theme::font(13.0, W::Regular), p.text2, room));
                    ui.label(shown).on_hover_text(&path);
                });
            }
            if f.shows(&["import", "other apps", "nvidia", "shadowplay", "medal", "discord", "obs", "steam", "outplayed", "amd"]) {
                l.row(Row::new("Import clips").note(crate::import_apps::FROM), |ui| {
                    if Btn::normal("Import…").small().id("settings_import").show(ui).clicked() {
                        self.open_import();
                    }
                });
            }
            if f.shows(&["folder per game"]) {
                l.row(Row::new("Folder per game").tip("Folder per game", "Clips go in a folder named after the game, like osu!. Clips with no game go in Desktop."), |ui| ui_kit::switch(ui, &mut self.settings.folder_per_game));
            }
            if f.shows(&["name clips after what happened", "game events", "osu", "names", "titles", "tosu"]) {
                let note = if self.settings.game_details { format!("Like “{example}”") } else { "Clips are named by the time they were saved".to_owned() };
                l.row(Row::new("Name clips after what happened").tip("Name clips after what happened", "Clips get names like “3 kills on Mirage” or “412pp 98.52% FC FREEDOM DiVE”. Clips where nothing happened keep their time.").note(note), |ui| {
                    ui_kit::switch(ui, &mut self.settings.game_details);
                    let shown = theme::toggle(ui.ctx(), egui::Id::new("names_customize"), self.settings.game_details, theme::NORMAL);
                    if shown > 0.0 {
                        ui.multiply_opacity(shown);
                        if Btn::normal("Customize").trail(icon::CARET_RIGHT).small().show(ui).clicked() && self.settings.game_details {
                            self.naming_open = true;
                        }
                    }
                });
            }
            if f.shows(&["keep the library under", "size", "limit", "space", "auto delete", "oldest", "storage", "full"]) {
                let limit = self.settings.library_limit_gb;
                let (note, warn) = match limit.map(|gb| (gb, self.limit_plan(gb))) {
                    None => ("No limit: clips stay till you delete them.".to_owned(), false),
                    Some((gb, plan)) if plan.short => (format!("Your library is {}. The clips that are kept come to more than {}.", crate::clips::human_bytes(plan.size), crate::library_limit::gb_words(gb)), true),
                    Some((_, plan)) => (format!("Your library is {}. Past this, the oldest clips are deleted for good.", crate::clips::human_bytes(plan.size)), false),
                };
                let tip = "When your clips come to more than this, the oldest are deleted for good (the Recycle Bin or Trash would keep their room), till they're under it. A clip that's backed up stays in your library, from the cloud. Clips in a collection, shared with a link, or edited are kept, and so are screenshots.";
                l.row(Row::new("Keep the library under").tip("Keep the library under", tip).note(note).warn(warn), |ui| {
                    let sizes = crate::library_limit::SIZES;
                    let mut choices = vec![Choice::new("No limit")];
                    choices.extend(sizes.iter().map(|&gb| Choice::new(crate::library_limit::gb_words(gb))));
                    let now = match limit {
                        None => Some(0),
                        Some(gb) => sizes.iter().position(|&s| s == gb).map(|i| i + 1),
                    };
                    let field = ChoiceField { id: "library_limit", choices, custom: Some(ui_kit::Custom { unit: "GB", range: 5..=100_000, note: "any size" }), width: 120.0 };
                    match field.show(ui, now, limit.unwrap_or(200)) {
                        Some(Chosen::Choice(0)) => self.choose_limit(None),
                        Some(Chosen::Choice(i)) => self.choose_limit(Some(sizes[i - 1])),
                        Some(Chosen::Number(gb)) => self.choose_limit(Some(gb)),
                        None => {}
                    }
                });
            }
            if f.shows(&["delete", "trash", "recycle", "permanently"]) {
                let bin = crate::store::bin_name();
                l.row(Row::new("When you delete a clip"), |ui| {
                    let opts = [Seg::from(&*format!("Move to {bin}").leak()), Seg::from("Delete for good")];
                    if let Some(i) = ui_kit::segmented_opts(ui, "delete_mode", &opts, usize::from(self.settings.delete_permanently), None, true) {
                        self.settings.delete_permanently = i == 1;
                    }
                });
            }
        });
    }

    fn screenshots_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        use crate::settings::ScreenshotFormat;
        ui_kit::list(ui, "screenshots", |l| {
            // The key is set under Shortcuts, with the others; it's off
            // until chosen, so it's shown here too, a click from choosing it.
            if f.shows(&["screenshots", "shortcut", "hotkey", "keyboard"]) {
                let action = ShortcutAction::Screenshot;
                let keys = self.shortcut_keys(action);
                // Off says itself (its button reads Choose a key).
                let note = if keys.is_none() { "" } else { "Set under Shortcuts" };
                l.row(Row::new("Shortcut").note(note), |ui| {
                    if Btn::normal(if keys.is_none() { "Choose a key" } else { "Change" }).small().show(ui).clicked() {
                        self.recording_shortcut = Some((action, None));
                        self.open_settings(Pane::Shortcuts);
                    }
                    if let Some(k) = &keys {
                        ui_kit::keycaps(ui, k, false);
                    }
                });
            }
            if f.shows(&["screenshots", "format", "png", "jpg", "jpeg"]) {
                let jpg = self.settings.screenshot_format == ScreenshotFormat::Jpg;
                let note = if jpg { "About a quarter of the size, for sharing" } else { "Every pixel as it was" };
                let tip = "Screenshots go in your clips folder, with the game's clips. PNG keeps every pixel as it was. JPG files are about a quarter of the size, and keep every pixel's colour so text stays sharp.";
                l.row(Row::new("Format").tip("Format", tip).note(note), |ui| {
                    let opts = [Seg::from("PNG"), Seg::from("JPG")];
                    if let Some(i) = ui_kit::segmented_opts(ui, "screenshot_format", &opts, usize::from(jpg), None, true) {
                        self.settings.screenshot_format = if i == 1 { ScreenshotFormat::Jpg } else { ScreenshotFormat::Png };
                    }
                });
            }
            if f.shows(&["screenshots", "copy", "clipboard", "paste"]) {
                l.row(Row::new("Also copy it").tip("Also copy it", "A screenshot also goes on the clipboard as you take it, to paste right away.").note("Paste it straight into Discord or a chat"), |ui| ui_kit::switch(ui, &mut self.settings.copy_screenshots));
            }
        });
    }

    fn sound_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let mut add = false;
        ui_kit::list(ui, "sound", |l| {
            l.row(Row::new("Play a sound when a clip is saved"), |ui| ui_kit::switch(ui, &mut self.settings.save_sound.enabled));
            let on = self.settings.save_sound.enabled;
            l.well("save_sound_well", on, |l| {
                let cfg = &mut self.settings.save_sound;
                l.row(Row::new("Sound").kid(), |ui| {
                    let name = crate::sound::BUILTIN.iter().find(|(id, _)| *id == cfg.sound).map(|(_, n)| n.to_string()).or_else(|| cfg.custom.iter().find(|c| crate::sound::id_of(c) == cfg.sound).map(|c| c.name.clone())).unwrap_or_else(|| cfg.sound.clone());
                    let r = ui_kit::select(ui, &name, 150.0);
                    let mut remove = None;
                    ui_kit::menu_popup(&r, false, 240.0, |ui| {
                        for (id, n) in crate::sound::BUILTIN {
                            if Item::new(n).check(cfg.sound == id).show(ui).clicked() {
                                cfg.sound = id.to_owned();
                                crate::sound::preload(id);
                                crate::sound::play(id, cfg.volume, cfg.recorded);
                            }
                        }
                        for (i, c) in cfg.custom.iter().enumerate() {
                            let id = crate::sound::id_of(c);
                            ui_kit::submenu(ui, Item::new(c.name.clone()).check(cfg.sound == id), |ui| {
                                if Item::new("Use it").icon(icon::CHECK).show(ui).clicked() {
                                    cfg.sound = id.clone();
                                    crate::sound::play(&id, cfg.volume, cfg.recorded);
                                }
                                if Item::new("Remove").icon(icon::TRASH).danger().show(ui).clicked() {
                                    remove = Some(i);
                                }
                            });
                        }
                        ui_kit::menu_sep(ui);
                        if Item::new("Add your own…").icon(icon::PLUS).tip("Any audio file: MP3, WAV, OGG, FLAC…").show(ui).clicked() {
                            add = true;
                        }
                    });
                    if let Some(i) = remove {
                        let gone = cfg.custom.remove(i);
                        if cfg.sound == crate::sound::id_of(&gone) {
                            cfg.sound = crate::settings::SaveSound::default().sound;
                        }
                        crate::sound::remove_custom(&gone);
                    }
                    if Btn::icon(Kind::Ghost, egui_phosphor::fill::PLAY).small().tip("Hear it").show(ui).clicked() {
                        crate::sound::play(&cfg.sound, cfg.volume, cfg.recorded);
                    }
                });
                l.row(Row::new("Volume").kid(), |ui| {
                    let p = theme::pal(ui);
                    ui.label(theme::text(format!("{:.0}%", cfg.volume * 100.0), 13.0, W::Regular).color(p.text2));
                    let r = crate::transport::slider(ui, &mut cfg.volume, 150.0).on_hover_text("Let go to hear it");
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        crate::sound::play(&cfg.sound, cfg.volume, cfg.recorded);
                    }
                });
                l.row(Row::new("Also put it in the clip").kid().tip("Sound in the clip", "The saved sound is also heard in the clip itself, at the moment you saved it (in clips and recordings made after it)."), |ui| ui_kit::switch(ui, &mut cfg.recorded));
            });
        });
        let _ = f;
        if add {
            let picked = rfd::FileDialog::new().add_filter("Audio", &["mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac", "wma"]).pick_file();
            if let Some(path) = picked {
                let cfg = &mut self.settings.save_sound;
                match crate::sound::add_custom(&path, &cfg.custom) {
                    Ok(c) => {
                        cfg.sound = crate::sound::id_of(&c);
                        crate::sound::play(&cfg.sound, cfg.volume, cfg.recorded);
                        cfg.custom.push(c);
                    }
                    Err(e) => self.toast_error(e),
                }
            }
        }
    }

    fn shortcuts_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let p = theme::pal(ui);
        if let Err(e) = &self.hotkeys {
            ui.label(theme::text(format!("Shortcuts are unavailable: {e}"), 12.5, W::Regular).color(p.warn));
            ui.add_space(6.0);
        }
        // The desktop keeps the keys (Wayland, but KDE Plasma, where they're
        // set from here): it may ask to confirm them, and has the last word.
        let desktop = self.hotkeys.as_ref().is_ok_and(|h| h.via_desktop() && !h.keys_set_here());
        let mut add = false;
        ui_kit::list(ui, "shortcuts", |l| {
            let actions: Vec<ShortcutAction> = self.settings.shortcuts.actions().into_iter().filter(|a| a.available()).collect();
            let clips = actions.iter().filter(|a| a.saves_clip()).count();
            for (n, action) in actions.into_iter().enumerate() {
                // Save clip's shortcuts, then a way to add another.
                if n == clips && self.settings.shortcuts.more_clips.len() < settings::MAX_MORE_CLIPS && f.shows(&["save clip", "shortcut", "hotkey", "keyboard", "length", "add"]) {
                    l.row(Row::new("Add a Save clip shortcut").note("Each saves its own length from the same clipping, up to Clip length"), |ui| {
                        add = Btn::normal("Add").with_icon(icon::PLUS).small().id("add_clip_shortcut").show(ui).clicked();
                    });
                }
                let label = match action {
                    ShortcutAction::MoreClip(i) => format!("Save clip {}", u32::from(i) + 2),
                    a => a.label().to_owned(),
                };
                if !f.shows(&[label.as_str(), "shortcut", "hotkey", "keyboard"]) {
                    continue;
                }
                let off = self.settings.shortcuts.get(action).is_empty();
                let note = match action {
                    ShortcutAction::SaveClip if desktop => "Works everywhere. Your desktop looks after it, and may ask you to confirm. While recording, it marks the moment.",
                    ShortcutAction::SaveClip => "Works everywhere, even in a game. While recording, it marks the moment.",
                    // Off says itself: its keys read Off.
                    ShortcutAction::Screenshot if off => "",
                    ShortcutAction::Screenshot => "Works everywhere, even in a game",
                    _ => "",
                };
                let problem = self.shortcut_problem(action);
                // A length clipping doesn't keep: what it saves till it does.
                let short = self.clip_shortfall(action);
                let note = problem.clone().or(short).unwrap_or_else(|| note.to_owned());
                l.row(Row::new(&label).note(note).warn(problem.is_some()), |ui| self.shortcut_editor(ui, action));
            }
            // On Wayland the desktop keeps the keys (the user's, once set):
            // they're changed in its own editor.
            if desktop && self.hotkeys.as_ref().is_ok_and(|h| h.desktop_configurable()) && f.shows(&["shortcut", "hotkey", "keyboard", "system settings"]) {
                let mut open = false;
                l.row(Row::new("Keys").note("Your desktop decides these shortcuts' keys. Set or change them in its window, opened from here."), |ui| {
                    open = Btn::normal("Set up keys").small().show(ui).clicked();
                });
                if open && let Ok(h) = &self.hotkeys {
                    h.configure_desktop();
                }
            }
        });
        if add {
            // Its length: the first common one no other Save clip shortcut has.
            let s = &self.settings.shortcuts;
            let taken: Vec<Option<u32>> = s.actions().into_iter().filter(|a| a.saves_clip()).map(|a| s.clip_secs(a)).collect();
            let secs = CLIP_LENGTHS.into_iter().find(|l| !taken.contains(&Some(*l))).unwrap_or(30);
            self.settings.shortcuts.more_clips.push(settings::ClipShortcut { keys: String::new(), secs: Some(secs) });
            // Its keys next: listening for them.
            let i = self.settings.shortcuts.more_clips.len() - 1;
            self.recording_shortcut = Some((ShortcutAction::MoreClip(i as u8), None));
        }
    }

    /// What a Save clip shortcut saves while its length is more than
    /// clipping keeps: all it keeps (it never does nothing).
    fn clip_shortfall(&self, action: ShortcutAction) -> Option<String> {
        let secs = self.settings.shortcuts.clip_secs(action)?;
        let kept = self.settings.replay_seconds;
        (secs > kept).then(|| format!("Saves {} until Clip length is longer", length_words(kept)))
    }

    /// How far back a Save clip shortcut reaches: Clip length (all that's
    /// kept), one of the common lengths, or one of your own (Custom, in
    /// seconds), as Settings' Resolution offers a height of your own.
    fn clip_length_field(&mut self, ui: &mut egui::Ui, action: ShortcutAction) {
        let secs = self.settings.shortcuts.clip_secs(action);
        let kept = self.settings.replay_seconds;
        let mut choices = vec![Choice::new("Clip length").note(length_words(kept))];
        choices.extend(CLIP_LENGTHS.iter().map(|&s| Choice::new(length_words(s)).note(if s > kept { "longer than kept" } else { "" })));
        let now = match secs {
            None => Some(0),
            Some(s) => CLIP_LENGTHS.iter().position(|l| *l == s).map(|i| i + 1),
        };
        let id = format!("clip_length_{action:?}");
        let field = ChoiceField { id: &id, choices, custom: Some(ui_kit::Custom { unit: "s", range: 5..=3600, note: "any length" }), width: 150.0 };
        match field.show(ui, now, secs.unwrap_or(kept)) {
            Some(Chosen::Choice(0)) => self.settings.shortcuts.set_clip_secs(action, None),
            Some(Chosen::Choice(k)) => self.settings.shortcuts.set_clip_secs(action, Some(CLIP_LENGTHS[k - 1])),
            Some(Chosen::Number(s)) => self.settings.shortcuts.set_clip_secs(action, Some(s)),
            None => {}
        }
    }

    /// macOS: what HasteClip needs macOS to allow, whether it's allowed,
    /// and a way to allow what isn't. Nothing here nags: a permission left
    /// off only shows as off when someone looks.
    #[cfg(target_os = "macos")]
    fn permissions_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        use crate::setup::Need;
        let p = theme::pal(ui);
        let mut ask = None;
        let mut all = true;
        ui_kit::list(ui, "permissions", |l| {
            for need in Need::ALL {
                let mut words = vec![need.label(), "permission", "privacy", "allow"];
                words.extend_from_slice(need.words());
                if !f.shows(&words) {
                    continue;
                }
                let allowed = need.allowed();
                all &= allowed;
                l.row(Row::new(need.label()).note(need.why()), |ui| {
                    if allowed {
                        ui.label(theme::text(format!("{}  Allowed", icon::CHECK), 13.0, W::Medium).color(p.text2));
                    } else if Btn::normal("Allow").small().show(ui).clicked() {
                        ask = Some(need);
                    }
                });
            }
        });
        if let Some(need) = ask {
            need.ask();
            if need == Need::Keys {
                self.start_key_tap();
            }
        }
        if !all {
            // Back from System Settings, it shows as allowed.
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
    }

    fn voice_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let problem = self.voice.problem.lock().unwrap().clone();
        let note = if self.settings.voice_clip {
            match (problem, self.voice_mic().is_none()) {
                (Some(p), _) => format!("Can't listen: {p}"),
                (None, true) => "Add a microphone on the Sources page to use it".to_owned(),
                _ => "Say “HasteClip that”".to_owned(),
            }
        } else {
            "Say “HasteClip that”".to_owned()
        };
        let (to_hear, all) = self.voice_review.summary();
        let mut review = false;
        // The microphones it can listen to, as (id, name, device), and the
        // one it does.
        let mics: Vec<(String, String, String)> = self
            .voice_mics()
            .iter()
            .map(|s| {
                let device = match &s.kind {
                    settings::SourceKind::Microphone { device } if device == capture::audio::DEFAULT_DEVICE => "System default".to_owned(),
                    settings::SourceKind::Microphone { device } => device.clone(),
                    _ => String::new(),
                };
                (s.id.clone(), s.name.clone(), device)
            })
            .collect();
        let heard = self.voice_mic();
        let voice_on = self.settings.voice_clip;
        let mut listen_to = None;
        ui_kit::list(ui, "voice", |l| {
            if f.shows(&["save by voice", "hasteclip that", "speech", "command", "voice", "listen to", "microphone"]) {
                l.row(Row::new("Save by voice").tip("Save by voice", "While clipping, say “HasteClip that” to save a clip; while recording, to mark the moment. Listening happens on this computer, for this phrase only. It isn't taken while HasteClip plays a clip, which may say it.").note(note), |ui| ui_kit::switch(ui, &mut self.settings.voice_clip));
                l.well("voice_well", voice_on && !mics.is_empty(), |l| {
                    let name = mics.iter().find(|m| heard.as_ref() == Some(&m.0)).map(|m| m.1.clone()).unwrap_or_default();
                    let tip = "The microphone the command is heard through: the one you speak into. One that also hears what the computer plays (an audio interface's playback, or speakers without headphones) hears clips and games say it too.";
                    l.row(Row::new("Listen to").kid().tip("Listen to", tip), |ui| {
                        let r = ui_kit::select(ui, &name, 150.0);
                        ui_kit::menu_popup(&r, false, 260.0, |ui| {
                            for (id, name, device) in &mics {
                                if Item::new(name.clone()).value(device.clone()).check(heard.as_ref() == Some(id)).show(ui).clicked() {
                                    listen_to = Some(id.clone());
                                }
                            }
                        });
                    });
                });
            }
            if f.shows(&["voice samples", "keep", "review", "improve"]) {
                l.row(Row::new("Keep voice samples").tip("Keep voice samples", "Keeps about 6 seconds of your microphone each time the command saves a clip or nearly does. You can listen to them and mark which should have saved a clip, to help improve the detector. They stay on this computer."), |ui| ui_kit::switch(ui, &mut self.settings.voice_samples));
                let open = self.settings.voice_samples || all > 0;
                l.well("samples_well", open, |l| {
                    let label = if to_hear > 0 { format!("{to_hear} samples to listen to") } else if all > 0 { format!("{all} samples") } else { "No samples yet".to_owned() };
                    l.row(Row::new(&label).kid(), |ui| {
                        review = Btn::normal("Review").small().enabled(all > 0).show(ui).clicked();
                    });
                });
            }
        });
        if let Some(id) = listen_to {
            self.settings.voice_source = Some(id);
        }
        if review {
            self.open_voice_review();
        }
    }

    fn app_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        let mut restart_admin = false;
        ui_kit::list(ui, "app", |l| {
            if f.shows(&["appearance", "theme", "dark", "light", "system"]) {
                l.row(Row::new("Appearance"), |ui| {
                    let chosen = settings::Theme::ALL.iter().position(|t| *t == self.settings.theme).unwrap_or(0);
                    let opts = [Seg { icon: Some(icon::LAPTOP), label: "System", tip: None }, Seg { icon: Some(icon::SUN), label: "Light", tip: None }, Seg { icon: Some(icon::MOON), label: "Dark", tip: None }];
                    if let Some(i) = ui_kit::segmented_opts(ui, "theme", &opts, chosen, None, true) {
                        self.settings.theme = settings::Theme::ALL[i];
                        ui.ctx().set_theme(self.settings.theme.preference());
                    }
                });
            }
            if f.shows(&["clock", "time", "12-hour", "24-hour", "am", "pm"]) {
                let note = if self.settings.clock == settings::Clock::System { format!("Times like {}, as your system shows them", crate::clock::hm(&chrono::NaiveTime::from_hms_opt(14, 30, 0).unwrap_or_default())) } else { String::new() };
                l.row(Row::new("Clock").note(note), |ui| {
                    let chosen = settings::Clock::ALL.iter().position(|c| *c == self.settings.clock).unwrap_or(0);
                    let opts = [Seg::from("System"), Seg::from("24-hour"), Seg::from("12-hour")];
                    if let Some(i) = ui_kit::segmented_opts(ui, "clock", &opts, chosen, None, true) {
                        self.settings.clock = settings::Clock::ALL[i];
                        crate::clock::set(self.settings.clock);
                    }
                });
            }
            if f.shows(&["open at login", "autostart", "startup", "start with", "start in the tray", "start in the menu bar", "start minimized", "start minimised"]) {
                let mut on = crate::autostart::is_on();
                let (r, _) = l.row(Row::new(crate::autostart::label()), |ui| ui_kit::switch(ui, &mut on));
                if r.changed()
                    && let Err(e) = crate::autostart::set(on)
                {
                    on = !on;
                    self.toast_error(format!("Couldn't change that: {e}"));
                }
                // Where it starts. Only with a tray: without one, its window
                // opens all the same (see `main`).
                let place = if cfg!(target_os = "macos") { "menu bar" } else { "tray" };
                let label = format!("Start in the {place}");
                let tip = format!("Started with the computer, it waits in the {place}: clipping and shortcuts work, and the window stays closed. Off: the window opens.");
                l.well("autostart_well", on && self.tray.is_some(), |l| {
                    l.row(Row::new(&label).kid().tip(&label, &tip), |ui| ui_kit::switch(ui, &mut self.settings.start_in_tray));
                });
            }
            if overlay::OFFERED && f.shows(OVERLAY_WORDS) {
                let tip = format!("{} opens it over the game (another shortcut can be picked in it): what just happened, on a timeline, to look through and cut a clip out of, while the game and the recording go on. It isn't in your clips. A game that's exclusively fullscreen covers it: use borderless.", overlay::SHORTCUT);
                l.row(Row::new("In-game overlay").tip("In-game overlay", &tip), |ui| ui_kit::switch(ui, &mut self.settings.overlay));
            }
            if crate::elevate::OFFERED && f.shows(&["run as administrator", "administrator", "admin", "elevated", "shortcuts in games"]) {
                let elevated = crate::elevate::is_elevated();
                let turning = self.admin_turning.as_ref().map(|t| t.0);
                let note = match (self.settings.run_as_admin, elevated) {
                    _ if turning.is_some() => "Waiting for you to allow it in Windows' prompt",
                    (true, true) => "Running as administrator",
                    (true, false) => "Starts as administrator the next time HasteClip starts",
                    (false, true) => "Running as administrator now: it was started that way",
                    (false, false) => "",
                };
                let tip = "A game that runs as administrator keeps its keys and its picture from programs that don't: HasteClip's shortcuts don't work while it's in front, and game capture can't get into it. As administrator, they do. Windows asks once to allow it, and again to turn it off; HasteClip then starts this way by itself. While it runs as administrator, files can't be dropped into it from other programs.";
                let mut on = turning.unwrap_or(self.settings.run_as_admin);
                let (r, _) = l.row(Row::new("Run as administrator").tip("Run as administrator", tip).note(note), |ui| ui_kit::switch(ui, &mut on));
                if r.changed() && turning.is_none() {
                    self.turn_admin(on);
                }
                let busy = if self.rec_state.streaming {
                    Some("End your stream first".to_owned())
                } else {
                    self.rec_state.recording.then(|| "Finish your recording first".to_owned())
                };
                l.well("admin_well", self.settings.run_as_admin && !elevated, |l| {
                    l.row(Row::new("Restart as administrator").kid(), |ui| {
                        restart_admin = Btn::normal("Restart now").small().locked(busy.clone()).show(ui).clicked();
                    });
                });
            }
            if self.tray.is_some() && f.shows(&["closing the window", "tray", "menu bar", "quit"]) {
                let place = if cfg!(target_os = "macos") { "menu bar" } else { "tray" };
                l.row(Row::new("Closing the window").tip("Closing the window", "In the menu bar or tray, clipping and shortcuts keep working, so you can still save clips."), |ui| {
                    let keep = format!("Keeps it in the {place}");
                    let opts = [Seg::from(&*keep.leak()), Seg::from("Quits")];
                    if let Some(i) = ui_kit::segmented_opts(ui, "close_mode", &opts, usize::from(!self.settings.close_to_tray), None, true) {
                        self.settings.close_to_tray = i == 0;
                        self.settings.close_asked = true;
                    }
                });
            }
            if f.shows(&["discord", "activity", "rich presence"]) {
                let clipping_a_game = !self.rec_state.idle() && self.clipped_game.is_some();
                let note = match (self.settings.discord_presence, clipping_a_game) {
                    (false, _) => "",
                    (true, false) => "Shows while you clip a game",
                    (true, true) if self.presence.connected() => "Showing on Discord",
                    (true, true) => "Discord isn't running",
                };
                let tip = "While HasteClip clips a game, your Discord profile shows “Clipping osu! with HasteClip”, with a button for others to get HasteClip. Needs Discord running.";
                l.row(Row::new("Discord activity").tip("Discord activity", tip).note(note), |ui| ui_kit::switch(ui, &mut self.settings.discord_presence));
            }
        });
        if restart_admin && crate::elevate::start_elevated(false) {
            self.quit(ui.ctx());
        }
    }

    /// Turn Run as administrator on or off, in the background: Windows asks
    /// first, and the window keeps drawing till it's answered.
    fn turn_admin(&mut self, on: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.ctx();
        std::thread::spawn(move || {
            let _ = tx.send(crate::elevate::set(on));
            ctx.request_repaint();
        });
        self.admin_turning = Some((on, rx));
    }

    /// Run as administrator turned on or off: kept, or why it couldn't be.
    pub(crate) fn pump_admin(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some((on, rx)) = &self.admin_turning else { return };
        let on = *on;
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(r) => r,
            Err(TryRecvError::Disconnected) => Err("something went wrong".to_owned()),
        };
        self.admin_turning = None;
        match result {
            Ok(()) => self.settings.run_as_admin = on,
            Err(e) => {
                let which = if on { "on" } else { "off" };
                log::warn!("admin: couldn't turn Run as administrator {which}: {e}");
                self.toast_error(format!("Couldn't turn it {which}: {e}"));
            }
        }
    }

    /// The version and its updates, the license, and going back to the
    /// defaults, last.
    fn about_group(&mut self, ui: &mut egui::Ui, f: &Filter) {
        use crate::update::Status;
        let status = self.updater.status();
        let line = match &status {
            Status::Unavailable => "Development build: updates only come to the installed app.".to_owned(),
            Status::Idle => "Updates install when you quit, never mid-game.".to_owned(),
            Status::Checking => "Checking for updates…".to_owned(),
            Status::Downloading(p) => format!("Downloading an update… {p}%"),
            Status::UpToDate => "You have the latest version.".to_owned(),
            Status::Ready(v) => format!("Version {v} is ready and installs when you quit HasteClip."),
            Status::Failed(e) => e.clone(),
        };
        let idle = self.rec_state.idle();
        ui_kit::list(ui, "about", |l| {
            if f.shows(&["update", "version", "what's new"]) {
                let title = format!("HasteClip {}", self.updater.version());
                l.row(Row::new(&title).note(line.clone()), |ui| {
                    if Btn::ghost("What's new").small().show(ui).clicked() {
                        self.open_whats_new(ui.ctx());
                    }
                    match status {
                        Status::Ready(_) => {
                            let busy = if self.rec_state.streaming {
                                Some("End your stream first".to_owned())
                            } else {
                                self.rec_state.recording.then(|| "Finish your recording first".to_owned())
                            };
                            if Btn::normal("Restart now").small().tip("Restart into the new version").locked(busy).show(ui).clicked() && self.updater.install_on_exit(true) {
                                self.quit(ui.ctx());
                            }
                        }
                        Status::Unavailable => {}
                        _ => {
                            let busy = matches!(status, Status::Checking | Status::Downloading(_));
                            if Btn::normal("Check now").small().enabled(!busy).show(ui).clicked() {
                                self.updater.check();
                            }
                        }
                    }
                });
                l.row(Row::new("Update automatically"), |ui| ui_kit::switch(ui, &mut self.settings.auto_update));
            }
            // The copyright notice the GPL asks copies to keep showing.
            if f.shows(&["license", "licence", "about", "source code", "copyright", "open source"]) {
                l.row(Row::new("License").note("© Kaillr. Free software under the GNU GPL, version 3 or later."), |ui| {
                    if Btn::ghost("Source code").small().show(ui).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(crate::update::REPO));
                    }
                });
            }
            if f.shows(&["reset", "defaults"]) {
                l.row(Row::new("Reset all settings").note("Your clips, folders, sources and stream keys are kept."), |ui| {
                    let b = Btn::new(Kind::DangerText, "Reset…").small().tip("Back to the defaults").locked((!idle).then(|| "Stop capturing first".to_owned()));
                    if b.show(ui).clicked() {
                        self.confirm_reset = true;
                    }
                });
            }
        });
    }

    /// The clip length: type any length (digits fill the clock: "230" is 2:30)
    /// or pick one.
    fn length_field(&mut self, ui: &mut egui::Ui) {
        let field = ValueField {
            id: egui::Id::new("vf_length"),
            value: f64::from(self.settings.replay_seconds),
            decimals: 0,
            range: 5.0..=3600.0,
            unit: "",
            width: 116.0,
            // ↑ ↓ aren't in the text font: the icon font's arrows stand in.
            hint: &format!("Type the digits: 230 is 2:30. {} {} change the part chosen", theme::icon::ARROW_UP, theme::icon::ARROW_DOWN),
            presets: REPLAY_CHOICES.iter().map(|&s| Preset::new(length_words(s), f64::from(s))).collect(),
        };
        if let Some(v) = field.show_time(ui) {
            self.settings.replay_seconds = v.round() as u32;
        }
    }

    /// The aspect ratio recordings are made in: picked, nothing to type (the
    /// screen's, or a common one), or two numbers of your own (Custom), each
    /// in its own box.
    fn shape_field(&mut self, ui: &mut egui::Ui, screen: Option<(u32, u32)>) {
        // A custom size is its own shape: shown, not picked.
        if let Some((w, h)) = self.settings.resolution.exact() {
            ui.add_enabled_ui(false, |ui| ui_kit::select(ui, &ratio_label(w, h), FIELD_W)).inner.on_disabled_hover_text("Your custom size sets it. Pick a resolution in p to choose one.");
            return;
        }
        // Custom starts from the screen's own shape: nothing changes till it's typed.
        let same = screen.map_or(String::new(), |(w, h)| format!("{w}×{h}"));
        let from = screen.map_or([16, 9], |(w, h)| ui_kit::ratio_of(w as f64 / h.max(1) as f64));
        if let Some(shape) = ui_kit::ratio_field(ui, "video_shape", FIELD_W, (SAME_AS_SCREEN, &same), self.settings.shape, from) {
            self.settings.shape = shape;
        }
    }

    /// The resolution: Native or one in p, in the aspect ratio chosen,
    /// picked from its menu; or a size of its own, its width and height in
    /// boxes beside it (the shape kept, if its link's on).
    fn resolution_field(&mut self, ui: &mut egui::Ui) {
        let r = self.settings.resolution;
        let exact = r.exact();
        // Native in the aspect ratio chosen (a custom size isn't one).
        let aspect = capture::VideoSize { shape: self.settings.aspect_shape(), ..Default::default() };
        let native = capture::frame_size(&self.video_source(), aspect);
        let shown = if exact.is_some() { "Custom".to_owned() } else { r.label() };
        let menu = ui_kit::select(ui, &shown, if exact.is_some() { 110.0 } else { FIELD_W });
        let mut picked = None;
        ui_kit::menu_popup(&menu, false, 260.0, |ui| {
            for p in OutputResolution::PRESETS {
                let note = match (p, native) {
                    (OutputResolution::Native, Some((w, h))) => format!("{w}×{h}"),
                    _ => p.note().to_owned(),
                };
                if Item::new(p.label()).check(exact.is_none() && p.short_side() == r.short_side()).value(note).show(ui).clicked() {
                    picked = Some(p);
                }
            }
            ui_kit::menu_sep(ui);
            // From the size it records at now, the width chosen to type over.
            if Item::new("Custom size…").check(exact.is_some()).value("any width and height").show(ui).clicked() && exact.is_none() {
                let (w, h) = self.recorded_size().unwrap_or((1920, 1080));
                picked = Some(OutputResolution::Exact(w & !1, h & !1));
                ui_kit::type_in_size(ui.ctx(), "res_size");
            }
        });
        if let Some(p) = picked {
            self.settings.resolution = p;
        }
        if let Some(size) = self.settings.resolution.exact()
            && let Some((w, h)) = ui_kit::size_field(ui, "res_size", size, 144..=capture::MAX_SIDE, 144..=capture::MAX_SIDE)
        {
            self.settings.resolution = OutputResolution::Exact(w, h);
        }
    }

    fn fps_field(&mut self, ui: &mut egui::Ui) {
        let fps = self.settings.fps;
        let hz = capture::display_refresh(&self.video_source());
        let choices = settings::fps_choices(hz);
        let max = settings::MAX_FPS;
        let hint = format!("Any frame rate from 10 to {max}");
        let field = ValueField {
            id: egui::Id::new("vf_fps"),
            value: f64::from(fps),
            decimals: 0,
            range: 10.0..=f64::from(max),
            unit: "fps",
            width: FIELD_W,
            hint: &hint,
            presets: choices.iter().map(|&f| Preset::new(format!("{f} fps"), f64::from(f)).note(hz.filter(|hz| f > *hz).map_or(String::new(), |hz| format!("above {hz} Hz")))).collect(),
        };
        if let Some(v) = field.show(ui) {
            self.settings.fps = v as u32;
        }
    }

    /// Frame blending: Off, or one of the `rates` it can capture at (whole
    /// multiples of the frame rate, so there's nothing of your own to
    /// type), and how the pictures in each frame are weighed. `why_not`:
    /// said where there are none.
    fn blend_field(&mut self, ui: &mut egui::Ui, rates: &[u32], why_not: String) {
        use settings::BlendShape::{Even, Soft};
        let fps = self.settings.fps;
        let samples = self.settings.blend_samples();
        // After the frame rate changed: the nearest multiple of it.
        if samples > 1 {
            self.settings.blend_fps = fps * samples;
        }
        let now = rates.iter().copied().filter(|&r| r <= fps * samples).max().filter(|_| samples > 1);
        let blending = video_form::Blending::of(rates, fps, now, why_not);
        if let Some((from, soft)) = blending.show(ui, self.settings.blend_shape == Soft) {
            self.settings.blend_fps = from.unwrap_or(0);
            self.settings.blend_shape = if soft { Soft } else { Even };
        }
    }

    /// What's wrong with a shortcut, if anything.
    fn shortcut_problem(&self, action: ShortcutAction) -> Option<String> {
        let listening = self.recording_shortcut.map(|(a, _)| a) == Some(action);
        match (listening, self.recording_shortcut.and_then(|(_, e)| e)) {
            (true, Some(e)) => Some(e.to_owned()),
            (false, _) => {
                if let Some(e) = self.hotkeys.as_ref().ok().and_then(|h| h.error_for(action)) {
                    return Some(format!("Not working: {e}."));
                }
                // The desktop has the last word on Wayland: say if it chose
                // differently (where it isn't told from here).
                if self.hotkeys.as_ref().is_ok_and(|h| h.keys_set_here()) {
                    return None;
                }
                let current = self.settings.shortcuts.get(action).to_owned();
                let keys = self.hotkeys.as_ref().ok().and_then(|h| h.assigned(action))?;
                let asked = shortcuts::label(&current);
                let same = |a: &str, b: &str| a.replace([' ', '+'], "").eq_ignore_ascii_case(&b.replace([' ', '+'], ""));
                (!same(&asked, &keys)).then(|| format!("Your desktop set it to {keys}"))
            }
            _ => None,
        }
    }

    /// The size recordings come out at with the chosen resolution, when the
    /// display is known.
    pub(crate) fn recorded_size(&self) -> Option<(u32, u32)> {
        capture::frame_size(&self.video_source(), self.settings.video_size())
    }

    /// A bitrate that looks good for the recorded size, frame rate, and the
    /// codec chosen, in Mbps, rounded to something readable.
    fn recommended_mbps(&self) -> Option<u32> {
        let (w, h) = self.recorded_size()?;
        Some(recommended_mbps_for(w, h, self.settings.fps, self.settings.codec))
    }

    /// The codec recordings use: AV1 where it's chosen and something here
    /// records it with the encoder chosen ([`records_av1`]), else H.264 (the
    /// note under Codec says so). Not found out yet (it is at start):
    /// AV1, and the capture makes H.264 itself where no AV1 encoder starts.
    pub(crate) fn recording_codec(&self) -> settings::VideoCodec {
        match (self.settings.codec, capture::av1_support_now()) {
            (settings::VideoCodec::Av1, Some(av1)) if !records_av1(av1, self.settings.encoder) => settings::VideoCodec::H264,
            (codec, _) => codec,
        }
    }

    /// The bitrate recordings use, in Mbps: the one set, or where AV1 is set
    /// but recordings are H.264 ([`Self::recording_codec`]), its H.264 match:
    /// a quality preset the same preset, any other bitrate the same detail.
    pub(crate) fn recording_mbps(&self) -> u32 {
        let (set, used) = (self.settings.codec, self.recording_codec());
        let mbps = self.settings.video_bitrate_mbps;
        if set == used {
            return mbps;
        }
        let rec = |c| self.recorded_size().map(|(w, h)| recommended_mbps_for(w, h, self.settings.fps, c));
        match (rec(set).and_then(|r| preset_index(mbps, r)), rec(used)) {
            (Some(i), Some(r)) => presets_for(r)[i],
            _ => ((mbps as f64 * bits_per_pixel(used) / bits_per_pixel(set)).round() as u32).max(1),
        }
    }

    /// One shortcut: its keys as keycaps (click, then press new ones), and
    /// a menu to turn it off or back to the default (to take it away, for
    /// one of the more Save clip ones). A Save clip one has its length
    /// between the two.
    fn shortcut_editor(&mut self, ui: &mut egui::Ui, action: ShortcutAction) {
        let listening = self.recording_shortcut.map(|(a, _)| a) == Some(action);
        let current = self.settings.shortcuts.get(action).to_owned();
        let default = settings::Shortcuts::default().get(action).to_owned();
        if listening {
            if Btn::ghost("Cancel").small().show(ui).clicked() {
                self.recording_shortcut = None;
            }
        } else {
            // Off by default: turning it off is going back.
            let added = matches!(action, ShortcutAction::MoreClip(_));
            let tip = if added { "Turn off, or remove" } else if default.is_empty() { "Turn off" } else { "Turn off, or back to the default" };
            let more = Btn::icon(Kind::Ghost, icon::DOTS_THREE).small().tip(tip).show(ui);
            ui_kit::menu_popup(&more, false, 240.0, |ui| {
                if Item::new("Turn off").icon(icon::PROHIBIT).enabled(!current.is_empty()).show(ui).clicked() {
                    self.settings.shortcuts.set(action, String::new());
                }
                let def = shortcuts::keys(&default).map(|k| ui_kit::key_text(&k)).unwrap_or_default();
                if !default.is_empty() && Item::new("Back to the default").icon(icon::ARROW_COUNTER_CLOCKWISE).enabled(current != default).value(def).show(ui).clicked() {
                    self.settings.shortcuts.set(action, default.clone());
                }
                if let ShortcutAction::MoreClip(i) = action
                    && Item::new("Remove").icon(icon::TRASH).danger().show(ui).clicked()
                {
                    let i = usize::from(i);
                    if i < self.settings.shortcuts.more_clips.len() {
                        self.settings.shortcuts.more_clips.remove(i);
                    }
                    // The ones after it move up a place.
                    self.recording_shortcut = None;
                }
            });
        }
        if action.saves_clip() {
            self.clip_length_field(ui, action);
        }
        let keys = shortcuts::keys(&current).unwrap_or_default();
        let tip = if listening { "Press the new shortcut. Esc cancels." } else { "Click, then press the new shortcut" };
        let r = ui_kit::keycaps(ui, &keys, listening).on_hover_text(tip);
        if r.clicked() {
            self.recording_shortcut = if listening { None } else { Some((action, None)) };
        }
        if listening {
            self.listen_for_shortcut(ui, action);
        }
    }

    /// While recording a shortcut: take the next key press (with its modifiers).
    fn listen_for_shortcut(&mut self, ui: &mut egui::Ui, action: ShortcutAction) {
        let pressed = ui.input_mut(|i| {
            let mut found = None;
            i.events.retain(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } if found.is_none() => {
                    found = Some((*key, *modifiers));
                    false
                }
                _ => true,
            });
            found
        });
        let Some((key, mods)) = pressed else { return };
        if key == egui::Key::Escape && mods.is_none() {
            self.recording_shortcut = None;
            return;
        }
        match shortcuts::from_press(key, mods) {
            Ok(text) => {
                // Taking a shortcut another action uses moves it here.
                for other in self.settings.shortcuts.actions() {
                    if other != action && self.settings.shortcuts.get(other) == text {
                        self.settings.shortcuts.set(other, String::new());
                    }
                }
                self.settings.shortcuts.set(action, text);
                self.recording_shortcut = None;
                self.toast_icon(icon::KEYBOARD, "Shortcut changed");
            }
            Err(e) => self.recording_shortcut = Some((action, Some(e))),
        }
    }

    /// Expected size of `secs` of capture: video at the target bitrate plus every
    /// audio track the current sources record. The encoder aims for that bitrate
    /// on average, spending less on a still screen and more on fast motion.
    fn estimated_bytes(&self, secs: f64) -> f64 {
        let tracks = capture::sources::track_layout(&self.capture_sources()).0.len() as f64;
        let bits_per_s = self.recording_mbps() as f64 * 1e6 + tracks * capture::AUDIO_BITRATE as f64;
        // ~1% for the container.
        bits_per_s / 8.0 * secs * 1.01
    }

    fn reset_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_reset {
            return;
        }
        let modal = ui_kit::dialog(ctx, "reset_settings", 400.0, |ui| {
            ui_kit::dialog_title(ui, "Reset all settings?");
            ui_kit::dialog_text(ui, "Clipping, video, saving and shortcuts go back to their defaults. Your clips, folders, presets with their scenes, sources and sound, and where you stream to are kept.");
            ui_kit::dialog_buttons(ui, |ui| {
                if ui.add(ui_kit::danger_button("Reset")).clicked() {
                    let mut fresh = settings::RecordSettings::default();
                    fresh.output_dir = self.settings.output_dir.clone();
                    fresh.game_folders = std::mem::take(&mut self.settings.game_folders);
                    fresh.keep_presets_from(&mut self.settings);
                    fresh.camera_controls = std::mem::take(&mut self.settings.camera_controls);
                    fresh.save_sound.custom = std::mem::take(&mut self.settings.save_sound.custom);
                    fresh.library_sort = self.settings.library_sort;
                    fresh.stream.destinations = std::mem::take(&mut self.settings.stream.destinations);
                    // Not a setting: a star asked for and answered stays answered.
                    fresh.star = std::mem::take(&mut self.settings.star);
                    self.settings = fresh;
                    self.confirm_reset = false;
                    ui.ctx().set_theme(self.settings.theme.preference());
                    crate::clock::set(self.settings.clock);
                    self.toast_icon(icon::ARROW_COUNTER_CLOCKWISE, "Settings reset to defaults");
                }
                if ui.add(ui_kit::button("Cancel", false).ghost()).clicked() {
                    self.confirm_reset = false;
                }
            });
        });
        if modal.dismissed() {
            self.confirm_reset = false;
        }
    }

    /// Clip names, a page of the Clips pane's (its heading has the way
    /// back): what your clips will be called, then a card per game you turn
    /// on, with what it needs; osu!'s parts in the order they're joined,
    /// dragged or moved with the arrows, each on or off.
    fn naming_page(&mut self, ui: &mut egui::Ui) {
        // Esc, or the panel, goes back.
        if !ui_kit::overlay_open(ui.ctx()) && !ui.ctx().egui_wants_keyboard_input() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.naming_open = false;
        }
        let width = ui.available_width().min(COLUMN);
        ui_kit::scroll(ui, "naming_page", |ui| {
            ui.vertical(|ui| {
                ui.set_width(width);
                let p = theme::pal(ui);
                let t = self.settings.game_titles.clone();
                ui.add(egui::Label::new(theme::text("Clips get named after what happened in the game, for games that tell HasteClip. Clips where nothing happened keep their time.", 13.5, W::Regular).color(p.text2)).wrap());
                ui.add_space(18.0);
                ui.label(theme::text("Your clips will be called", 13.0, W::Semibold).color(p.text2));
                ui.add_space(6.0);
                egui::Frame::new().fill(p.raise).corner_radius(8).inner_margin(egui::Margin::symmetric(0, 4)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let examples = [
                        ("Counter-Strike 2", t.cs2, "3 kills on Mirage".to_owned()),
                        ("Dota 2", t.dota2, "Rampage as Juggernaut".to_owned()),
                        ("League of Legends", t.league, "Pentakill as Jinx".to_owned()),
                        ("osu!", t.osu, crate::osu_plays::example(&t)),
                    ];
                    for (game, on, ex) in examples {
                        ui.horizontal(|ui| {
                            ui.set_min_height(38.0);
                            ui.add_space(16.0);
                            let text = if on && !ex.is_empty() { ex } else { "14.51.07".to_owned() };
                            let c = if on { p.text } else { p.text3 };
                            let room = (ui.available_width() - 150.0).max(60.0);
                            ui.label(ui_kit::single_line_job(&text, theme::font(13.5, if on { W::Medium } else { W::Regular }), c, room));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(16.0);
                                ui.label(theme::text(game, 12.0, W::Regular).color(p.text3));
                            });
                        });
                    }
                });
                ui.add_space(22.0);
                ui.label(theme::text("Games", 13.0, W::Semibold).color(p.text2));
                ui.add_space(6.0);
                let tt = &mut self.settings.game_titles;
                game_card(ui, "Counter-Strike 2", &mut tt.cs2, "Kills, headshots and aces", Some("A small file goes in the game's cfg folder. Restart the game after turning this on."));
                game_card(ui, "Dota 2", &mut tt.dota2, "Kills and streaks", Some("Restart the game after turning this on, and add -gamestateintegration to its launch options."));
                game_card(ui, "League of Legends", &mut tt.league, "Kills and multikills", None);
                game_card(ui, "osu!", &mut tt.osu, "The play on screen longest in the clip", Some("Scores need tosu running. Without it, osu! stable clips get the map's name only."));
                let shown = theme::toggle(ui.ctx(), egui::Id::new("osu_parts_shown"), tt.osu, theme::NORMAL);
                if shown > 0.0 {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(theme::text("In osu! names", 12.5, W::Semibold).color(p.text2));
                        ui.label(theme::text("in the order they're joined", 12.5, W::Regular).color(p.text3));
                    });
                    ui.add_space(6.0);
                    ui.scope(|ui| {
                        ui.multiply_opacity(shown);
                        osu_parts_editor(ui, tt);
                    });
                }
                ui.add_space(28.0);
            });
        });
    }
}

/// A pane in the panel: its icon and name, as Clips lists its games, the
/// chosen one a shade darker than the card. `found`, while searching: whether
/// the search found something in it (it's lit, else dimmed). `locked`: why
/// its settings can't change now (a lock at its end).
fn pane_row(ui: &mut egui::Ui, pane: Pane, chosen: bool, found: Option<bool>, locked: Option<&str>) -> egui::Response {
    let p = theme::pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), egui::Sense::hover());
    let resp = ui.interact(rect, egui::Id::new(("settings_pane", pane.label())), egui::Sense::click());
    let hv = theme::toggle(ui.ctx(), resp.id.with("hv"), resp.hovered(), theme::FAST);
    let on = theme::toggle(ui.ctx(), resp.id.with("on"), chosen, theme::NORMAL);
    let lit = theme::toggle(ui.ctx(), resp.id.with("lit"), found == Some(true), theme::FAST);
    let dim = theme::toggle(ui.ctx(), resp.id.with("dim"), found == Some(false), theme::FAST);
    if hv > 0.0 && !chosen {
        ui.painter().rect_filled(rect, ui_kit::RADIUS, theme::fade(p.sb_hover, hv));
    }
    if on > 0.0 {
        ui.painter().rect_filled(rect, ui_kit::RADIUS, theme::fade(p.sb_sel, on));
    }
    let rest = theme::mix(theme::mix(p.text2, p.text3, dim), p.text, lit);
    let text = theme::mix(theme::mix(rest, p.text, hv), p.text, on);
    let lead = Pos2::new(rect.left() + 8.0 + 11.0, rect.center().y);
    ui.painter().text(lead, Align2::CENTER_CENTER, pane.icon(), FontId::new(17.0, theme::fill_family()), text);
    let w = if chosen { W::Medium } else { W::Regular };
    ui.painter().text(Pos2::new(lead.x + 22.0, rect.center().y), Align2::LEFT_CENTER, pane.label(), theme::font(13.5, w), text);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    match locked {
        Some(why) => {
            ui.painter().text(Pos2::new(rect.right() - 12.0, rect.center().y), Align2::RIGHT_CENTER, icon::LOCK_SIMPLE, FontId::proportional(13.0), p.text3);
            resp.on_hover_text(why)
        }
        None => resp,
    }
}

/// A game on the Clip names page: its switch, what it names, what it needs.
fn game_card(ui: &mut egui::Ui, game: &str, on: &mut bool, what: &str, setup: Option<&str>) {
    let p = theme::pal(ui);
    let frame = egui::Frame::new().fill(p.raise).corner_radius(8).inner_margin(egui::Margin { left: 16, right: 16, top: 12, bottom: 12 });
    ui_kit::eased_frame(ui, egui::Id::new(("game_card", game)), frame, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(theme::text(game, 14.0, W::Medium).color(if *on { p.text } else { p.text2 }));
                ui.label(theme::text(what, 12.5, W::Regular).color(p.text3));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui_kit::switch(ui, on));
        });
        if let (Some(s), true) = (setup, *on) {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(theme::ic(icon::INFO, 13.0).color(p.text3));
                ui.add(egui::Label::new(theme::text(s, 12.5, W::Regular).color(p.text3)).wrap());
            });
        }
    });
    ui.add_space(8.0);
}

/// The parts of an osu! clip's name, in a recessed list: each on or off,
/// in the order they're joined. Drag a row by its grip (the others slide out
/// of the way), or move it with the arrows that show on hover.
fn osu_parts_editor(ui: &mut egui::Ui, t: &mut crate::settings::GameTitles) {
    use crate::settings::OsuPart;
    const ROW: f32 = 42.0;
    let p = theme::pal(ui);
    let parts = t.osu_parts();
    let drag_id = egui::Id::new("osu_parts_drag");
    // The part being dragged, and how far below its top it was grabbed.
    let mut dragging: Option<(OsuPart, f32)> = ui.data(|d| d.get_temp(drag_id));
    let mut order = parts.clone();
    let mut swap: Option<(usize, usize)> = None;
    egui::Frame::new().fill(p.well).corner_radius(6).inner_margin(egui::Margin::same(3)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let w = ui.available_width();
        let (area, _) = ui.allocate_exact_size(egui::vec2(w, ROW * parts.len() as f32), egui::Sense::hover());
        let top = area.top();
        let pointer_y = ui.input(|i| i.pointer.latest_pos()).map(|p| p.y);
        for (i, part) in parts.iter().enumerate() {
            // Where it sits: it slides there (the dragged one follows the pointer).
            let target = top + i as f32 * ROW;
            let is_drag = dragging.is_some_and(|(d, _)| d == *part);
            let y = match (dragging, pointer_y) {
                (Some((d, grab)), Some(py)) if d == *part => (py - grab).clamp(top, top + (parts.len() - 1) as f32 * ROW),
                _ => theme::value(ui.ctx(), egui::Id::new(("osu_part_y", *part as u8)), target - top, theme::NORMAL) + top,
            };
            let rect = egui::Rect::from_min_size(egui::pos2(area.left(), y), egui::vec2(w, ROW));
            let hovered = ui.rect_contains_pointer(rect) && dragging.is_none();
            let hv = theme::toggle(ui.ctx(), egui::Id::new(("osu_part_hv", *part as u8)), hovered, theme::FAST);
            let layer = if is_drag { egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("osu_drag")) } else { ui.layer_id() };
            let painter = ui.ctx().layer_painter(layer);
            if is_drag {
                let shadow = egui::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(90) };
                painter.add(shadow.as_shape(rect, 5));
                painter.rect_filled(rect, 5, p.pop);
            } else if hv > 0.0 {
                painter.rect_filled(rect, 5, theme::fade(p.sel, hv));
            }
            if i > 0 && dragging.is_none() {
                painter.hline(rect.left() + 34.0..=rect.right() - 8.0, rect.top(), egui::Stroke::new(1.0, p.line));
            }
            // The grip.
            let grip = egui::Rect::from_min_size(rect.min + egui::vec2(4.0, 6.0), egui::vec2(22.0, 30.0));
            let gr = ui.interact(grip, egui::Id::new(("osu_grip", *part as u8)), egui::Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab).on_hover_text("Drag to reorder");
            painter.text(grip.center(), egui::Align2::CENTER_CENTER, icon::DOTS_SIX_VERTICAL, egui::FontId::proportional(16.0), if gr.hovered() || is_drag { p.text2 } else { p.text3 });
            if gr.drag_started()
                && let Some(py) = pointer_y
            {
                dragging = Some((*part, py - target));
            }
            let on = t.osu_on(*part);
            // The part as it reads, then its name.
            let sample = match part {
                OsuPart::Pp => "412pp",
                OsuPart::Misses => "FC",
                OsuPart::Accuracy => "98.52%",
                OsuPart::Mods => "+HDDT",
                OsuPart::Stars => "7.83★",
                OsuPart::Map if t.osu_artist => "xi - FREEDOM DiVE",
                OsuPart::Map => "FREEDOM DiVE",
            };
            let sc = if on { p.text } else { p.text3 };
            let sg = painter.layout_no_wrap(sample.to_owned(), theme::font(13.0, if on { W::Semibold } else { W::Medium }), sc);
            let sx = rect.left() + 34.0;
            let sw = sg.size().x;
            painter.galley(egui::pos2(sx, rect.center().y - sg.size().y / 2.0), sg, sc);
            if !on {
                painter.hline(sx..=sx + sw, rect.center().y, egui::Stroke::new(1.0, p.line2));
            }
            painter.text(egui::pos2(sx + 150.0, rect.center().y), egui::Align2::LEFT_CENTER, part.label(), theme::font(12.5, W::Regular), p.text3);
            // Its switch, "With the artist" for the map, and ↑ ↓ on hover.
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(8.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
            cui.spacing_mut().item_spacing.x = 4.0;
            let mut v = on;
            if ui_kit::switch(&mut cui, &mut v).changed() {
                *t.osu_on_mut(*part) = v;
            }
            if *part == OsuPart::Map && on {
                cui.add_space(4.0);
                let artist = t.osu_artist;
                if Btn::new(if artist { Kind::On } else { Kind::Ghost }, "With the artist").small().show(&mut cui).clicked() {
                    t.osu_artist = !artist;
                }
            }
            if hv > 0.0 {
                cui.multiply_opacity(hv);
                if Btn::icon(Kind::Ghost, icon::ARROW_DOWN).small().enabled(i + 1 < parts.len()).tip("Move down").show(&mut cui).clicked() {
                    swap = Some((i, i + 1));
                }
                if Btn::icon(Kind::Ghost, icon::ARROW_UP).small().enabled(i > 0).tip("Move up").show(&mut cui).clicked() {
                    swap = Some((i, i - 1));
                }
            }
        }
        // While dragging, the part moves to where the pointer is.
        if let Some((part, grab)) = dragging {
            if ui.input(|i| i.pointer.primary_down()) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if let (Some(py), Some(from)) = (pointer_y, order.iter().position(|p| *p == part)) {
                    let to = (((py - grab - top) / ROW).round().max(0.0) as usize).min(order.len() - 1);
                    if to != from {
                        let moved = order.remove(from);
                        order.insert(to, moved);
                        t.osu_order = order.clone();
                    }
                }
            } else {
                dragging = None;
            }
        }
    });
    if let Some((a, b)) = swap {
        order.swap(a, b);
        t.osu_order = order;
    }
    ui.data_mut(|d| match dragging {
        Some(v) => {
            d.insert_temp(drag_id, v);
        }
        None => d.remove::<(OsuPart, f32)>(drag_id),
    });
}

/// Resolution's tip.
const RESOLUTION_TIP: &str = "Lower makes smaller files that are quicker to share. Native keeps every pixel of your display. 1080p is 1920×1080 widescreen and 1080×1920 upright. A custom size records at exactly the width and height you give it, whatever your display is.";

/// A custom size's shape, as a ratio when it's a readable one ("16:9",
/// "64:27"), else to two places ("1.78:1").
fn ratio_label(w: u32, h: u32) -> String {
    let gcd = |mut a: u32, mut b: u32| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a.max(1)
    };
    let g = gcd(w, h);
    let (rw, rh) = (w / g, h / g);
    if rw <= 99 && rh <= 99 { format!("{rw}:{rh}") } else { format!("{:.2}:1", w as f64 / h.max(1) as f64) }
}

/// Aspect ratio's way to Sources, where the screen's put in the video.
const SHAPE_GO: &str = "Fit, fill or stretch it on Sources";

/// Aspect ratio's tip.
const SHAPE_TIP: &str = "Record in another aspect ratio than your screen's: 16:9 out of an ultrawide screen, say, or 9:16 for phones. Every recording and clip is made in it. A custom size has a shape of its own. How your screen sits in it is on the Sources page: drag it on the preview to show another part of it or make it smaller (Shift stretches it), or right-click it to fit all of it in, fill the video, or stretch it. With Same as screen, Fit, Fill and Stretch are for when a game changes your screen's resolution while recording, as playing at a stretched resolution does.";

/// What finds Resolution in the search.
const RESOLUTION_WORDS: &[&str] = &["resolution", "height", "width", "size", "custom size", "native"];
/// What finds Aspect ratio in the search.
const SHAPE_WORDS: &[&str] = &["aspect ratio", "shape", "same as screen", "16:9", "21:9", "9:16", "4:3", "ultrawide", "vertical", "crop", "fill", "fit", "stretched res", "stretch res", "black bars"];
/// What finds Frame rate in the search.
const FPS_WORDS: &[&str] = &["frame rate", "fps"];
/// What finds Codec in the search.
const CODEC_WORDS: &[&str] = &["video codec", "codec", "av1", "h.264", "h264", "avc"];
/// What finds Quality in the search.
const QUALITY_WORDS: &[&str] = &["quality", "bitrate", "mbps"];
/// What finds Frame blending in the search.
const BLEND_WORDS: &[&str] = &["frame blending", "motion blur"];
/// What finds where to stream, and what each place is sent, in the search.
const STREAM_WORDS: &[&str] = &["streaming", "go live", "live", "twitch", "youtube", "kick", "stream key", "rtmp", "rtmps", "server", "multistream", "restream", "broadcast", "stream quality", "stream resolution", "stream frame rate", "stream bitrate", "kbps"];
/// What finds Encoder in the search.
const ENCODER_WORDS: &[&str] = &["encoder", "hardware", "software", "gpu"];
/// What finds File format in the search.
const FORMAT_WORDS: &[&str] = &["file format", "mp4", "mov", "container"];
/// What finds Pause while Steam records in the search.
const STEAM_WORDS: &[&str] = &["pause while steam records", "steam", "game recording", "background recording"];
const STEAM_TIP: &str = "While Steam's own Game Recording is recording a game, HasteClip stops clipping, so the game isn't recorded twice. When Steam stops, clipping starts again, if it was on. Start clipping yourself to clip anyway: it stays on until Steam's next recording. Recording and going live aren't paused.";

/// The screen capture setting shows: Windows, where there's a choice.
const SCREEN_CAPTURE: bool = cfg!(target_os = "windows");
const SCREEN_CAPTURE_WORDS: &[&str] = &["screen capture", "desktop duplication", "dxgi", "windows graphics capture", "yellow border", "capture method"];
const SCREEN_CAPTURE_TIP: &str = "How your screen is recorded. Automatic uses Desktop Duplication on Windows 10, so there's no yellow border, and Windows Graphics Capture on Windows 11, which hides the border itself. Desktop Duplication can't record a display connected to another graphics card (common on laptops); then Windows Graphics Capture is used. Only for recording the screen: games and apps are always recorded with Windows Graphics Capture.";

/// The screen capture setting's note, and whether it's a warning: how the
/// screen is being recorded (`in_use`, while it is), else what the choice
/// means here (`auto_duplicates`: Windows 10, where Automatic picks Desktop
/// Duplication). Recording games and apps (`apps`), the setting doesn't apply.
fn screen_capture_note(choice: settings::ScreenCapture, apps: bool, in_use: Option<capture::ScreenCaptureInUse>, auto_duplicates: bool) -> (String, bool) {
    use settings::ScreenCapture::*;
    if let Some(u) = in_use {
        return match (u.duplication, u.fell_back) {
            (true, _) => ("Recording with Desktop Duplication: no yellow border".into(), false),
            (false, true) => ("Desktop Duplication can't record this display right now, so Windows Graphics Capture is used until it can".into(), true),
            (false, false) if auto_duplicates => ("Recording with Windows Graphics Capture: Windows 10 shows a yellow border".into(), false),
            (false, false) => ("Recording with Windows Graphics Capture".into(), false),
        };
    }
    if apps {
        return ("For recording the screen. Games and apps always use Windows Graphics Capture".into(), false);
    }
    let note = match choice {
        Auto if auto_duplicates => "Uses Desktop Duplication here: no yellow border",
        Auto => "Uses Windows Graphics Capture here",
        Duplication => "No yellow border. Can't record a display on another graphics card",
        Wgc if auto_duplicates => "Windows 10 shows a yellow border around your screen with it",
        Wgc => "What HasteClip has always used",
    };
    (note.into(), false)
}

/// What going into a video of `shape` as `framing` says (`None`: placed by
/// hand) does to a `w`×`h` screen (`what` it is: "screen", "crop"), in
/// words: its middle and what's cut off, or where the bars are.
fn framing_note(framing: Option<settings::Framing>, shape: capture::Shape, (w, h): (u32, u32), what: &str) -> String {
    let Some(framing) = framing else { return "Your screen's placed by hand on the Sources page".to_owned() };
    if same_shape(shape, (w, h)) {
        return format!("Your {w}×{h} {what} is already the video's shape");
    }
    let wider = w as f64 / h.max(1) as f64 > shape.w as f64 / shape.h.max(1) as f64;
    match framing {
        settings::Framing::Fill => {
            let (sw, sh) = capture::Shape { framing: capture::Framing::Fill, ..shape }.of(w, h);
            let cut = if wider { "sides are" } else { "top and bottom are" };
            format!("The middle {sw}×{sh} of your {w}×{h} {what}: its {cut} cut off")
        }
        settings::Framing::Fit => format!("All of your {w}×{h} {what}, with black bars {}", if wider { "above and below" } else { "at its sides" }),
        settings::Framing::Stretch => format!("All of your {w}×{h} {what}, {} to the video's shape", if wider { "squeezed" } else { "stretched" }),
    }
}

/// What Fit, Fill or Stretch (`None`: placed by hand) does in a video of
/// the screen's own shape, in words: it's for a game that changes the
/// screen's resolution while it's recorded, or for a game's window of
/// another shape (recording games and apps, `apps`).
fn changed_shape_note(framing: Option<settings::Framing>, apps: bool) -> String {
    let Some(framing) = framing else { return "Your screen's placed by hand on the Sources page".to_owned() };
    let game = if apps { "A game's window of another shape than your screen" } else { "A game that changes your screen's resolution while recording" };
    let how = match framing {
        settings::Framing::Fit => "is fitted in, with black bars",
        settings::Framing::Fill => "fills the video, its edges cut off",
        settings::Framing::Stretch => "is stretched to fill the video",
    };
    format!("{game} {how}")
}

/// Whether a `w`×`h` picture is the shape's shape, near enough.
fn same_shape(shape: capture::Shape, (w, h): (u32, u32)) -> bool {
    let wanted = shape.w as f64 / shape.h.max(1) as f64;
    (w as f64 / h.max(1) as f64 / wanted - 1.0).abs() < 0.01
}

/// What the aspect ratio is called when it's the screen's own.
const SAME_AS_SCREEN: &str = "Same as screen";

/// "48 MB", "1.2 GB".
/// The stream's frame rate, explained.
const STREAM_FPS_TIP: &str = "The stream's frames are your recording's own frames (or, with frame blending, the blend of all of them in each), so only rates your frame rate divides into evenly are offered: anything else would show some frames longer than others, and motion would stutter. Change the frame rate in Video to have others.";
/// The stream's bitrate, explained.
const STREAM_BITRATE_TIP: &str = "How much the stream sends each second, all the time. More looks better in fast motion, but your upload has to keep up with all of it, for every place at once, with room to spare. It doesn't change the stream's size or frame rate.";

/// A place's picture size: the same as clips, or a height of its own.
fn stream_resolution_field(ui: &mut egui::Ui, i: usize, d: &mut StreamDestination, recorded: Option<(u32, u32)>) {
    const HEIGHTS: [u32; 5] = [1440, 1080, 900, 720, 480];
    let mut choices = vec![Choice::new("Same as clips").note(recorded.map_or(String::new(), |(w, h)| format!("{w}×{h}")))];
    choices.extend(HEIGHTS.iter().map(|h| Choice::new(format!("{h}p"))));
    let now = if d.height == 0 { Some(0) } else { HEIGHTS.iter().position(|h| *h == d.height).map(|i| i + 1) };
    let number = if d.height == 0 { recorded.map_or(1080, |(w, h)| w.min(h)) } else { d.height };
    let id = format!("stream_resolution_{i}");
    let field = ChoiceField { id: &id, choices, custom: Some(ui_kit::Custom { unit: "p", range: 144..=2160, note: "any height" }), width: FIELD_W };
    match field.show(ui, now, number) {
        Some(Chosen::Choice(0)) => d.height = 0,
        Some(Chosen::Choice(k)) => d.height = HEIGHTS[k - 1],
        Some(Chosen::Number(h)) => d.height = h & !1,
        None => {}
    }
}

/// A place's frame rate: only the rates the recording's divides into
/// evenly (`capture::stream::stream_rates`), so each stream frame is one of
/// its frames (or their blend) and motion stays even.
fn stream_fps_field(ui: &mut egui::Ui, i: usize, d: &mut StreamDestination, rates: &[u32], rec_fps: u32) {
    let now = capture::stream::stream_rate(rec_fps, d.fps);
    let choices = rates.iter().map(|r| Choice::new(format!("{r} fps"))).collect();
    let id = format!("stream_fps_{i}");
    let field = ChoiceField { id: &id, choices, custom: None, width: FIELD_W };
    if let Some(Chosen::Choice(k)) = field.show(ui, rates.iter().position(|r| *r == now), now) {
        d.fps = rates[k];
    }
}

/// What a place's frame rate is, in a few words: what it's made of.
fn stream_fps_note(rec_fps: u32, fps: u32, looks: u32) -> String {
    let every = rec_fps / fps.max(1);
    match (every > 1, looks > 1) {
        (false, true) => format!("Blended from {} fps, like your clips", rec_fps * looks),
        (false, false) => "Same as your clips".to_owned(),
        (true, true) => format!("Each frame blends {every} of your {rec_fps} fps"),
        (true, false) => format!("Each frame one in {every} of your {rec_fps} fps"),
    }
}

/// A place's bitrate: typed, or one of the usual ones.
fn stream_bitrate_field(ui: &mut egui::Ui, i: usize, d: &mut StreamDestination) {
    let field = ValueField {
        id: egui::Id::new(("vf_stream_kbps", i)),
        value: f64::from(d.kbps),
        decimals: 0,
        range: 500.0..=51_000.0,
        unit: "kbps",
        width: FIELD_W,
        hint: "Any bitrate from 500 to 51,000 kbps",
        presets: [3000, 4500, 6000, 8000, 12_000, 20_000].into_iter().map(|k| Preset::new(format!("{k} kbps"), f64::from(k))).collect(),
    };
    if let Some(v) = field.show(ui) {
        d.kbps = v as u32;
    }
}

/// What a place's bitrate takes of your upload (all of it, the whole
/// time, with its sound), and whether it's more than its service takes.
fn stream_bitrate_note(d: &StreamDestination) -> (String, bool) {
    let most = match d.service {
        StreamService::Twitch => Some(6000),
        StreamService::Kick => Some(8000),
        StreamService::YouTube | StreamService::Custom => None,
    };
    match most.filter(|m| d.kbps > *m) {
        Some(m) => (format!("{} takes up to {} kbps from most channels: more may not get through", d.service.label(), m), true),
        None => (format!("Takes about {} Mbps of your upload", mbps_words(f64::from(d.kbps + 192) / 1000.0)), false),
    }
}

/// Megabits a second, as said: "6.2", "18".
fn mbps_words(v: f64) -> String {
    if v < 10.0 { format!("{v:.1}") } else { format!("{v:.0}") }
}

fn human_bytes(b: f64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = MB * 1024.0;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= 10.0 * MB {
        format!("{:.0} MB", b / MB)
    } else {
        format!("{:.1} MB", b / MB)
    }
}

/// A length in words, for sentences: "30 seconds", "2 minutes 30 seconds", "1 hour".
pub(crate) fn length_words(secs: u32) -> String {
    let plural = |n: u32, unit: &str| if n == 1 { format!("1 {unit}") } else { format!("{n} {unit}s") };
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let parts: Vec<String> = [(h, "hour"), (m, "minute"), (s, "second")].into_iter().filter(|(n, _)| *n > 0).map(|(n, u)| plural(n, u)).collect();
    if parts.is_empty() { "0 seconds".into() } else { parts.join(" ") }
}

/// A bitrate rounded to something readable: whole Mbps under 20, else to 5.
pub(crate) fn round_mbps(mbps: f64) -> u32 {
    if mbps < 20.0 { (mbps.round() as u32).max(2) } else { ((mbps / 5.0).round() * 5.0) as u32 }
}

/// Bits a pixel a frame that Balanced gives `codec`.
fn bits_per_pixel(codec: settings::VideoCodec) -> f64 {
    match codec {
        settings::VideoCodec::H264 => 0.12,
        settings::VideoCodec::Av1 => 0.075,
    }
}

pub(crate) fn recommended_mbps_for(w: u32, h: u32, fps: u32, codec: settings::VideoCodec) -> u32 {
    round_mbps(w as f64 * h as f64 * frames_cost(fps as f64) * bits_per_pixel(codec) / 1e6)
}

/// What `fps` frames a second cost in bitrate, as frames at 60 fps: one
/// each up to 60, then less each the faster they come (each changes less
/// from the one before: [`media::rate_cost`]). 240 fps takes 1.7 times
/// 60's bitrate to look as good, not 4: at four times, a 240 fps clip of a
/// couple of minutes came to nearly 2 GB (issue #133).
pub(crate) fn frames_cost(fps: f64) -> f64 {
    if fps <= 60.0 { fps } else { 60.0 * media::rate_cost(fps) }
}

/// The quality levels for the recommended (Balanced) bitrate `r`: High,
/// Balanced and Low, as every clip made again has them
/// ([`export_ui::LEVELS`]).
fn presets_for(r: u32) -> [u32; 3] {
    export_ui::LEVELS.map(|(_, share, _)| round_mbps(f64::from(r) * share))
}

/// Which level `mbps` is for the recommended bitrate `r`: Balanced first
/// where two are the same (a small picture's Low rounds up to 2, as
/// Balanced may), so Balanced carries over as Balanced.
fn preset_index(mbps: u32, r: u32) -> Option<usize> {
    export_ui::level_at(presets_for(r), mbps)
}

fn carry_over_preset_mbps(current: u32, old_rec: Option<u32>, new_rec: Option<u32>) -> u32 {
    let Some((old, new)) = old_rec.zip(new_rec) else { return current };
    preset_index(current, old).map_or(current, |i| presets_for(new)[i])
}

/// Whether AV1 is recorded here with `encoder`: Hardware takes the graphics
/// card's encoder, Software SVT-AV1 on the CPU, Automatic either.
pub(crate) fn records_av1(av1: capture::Av1Support, encoder: settings::Encoder) -> bool {
    match encoder {
        settings::Encoder::Auto => av1.any(),
        settings::Encoder::Hardware => av1.hardware,
        settings::Encoder::Software => av1.software,
    }
}

/// What Codec says under it, and whether it's a warning: where AV1
/// is set but recordings are H.264, why.
fn codec_note(codec: settings::VideoCodec, encoder: settings::Encoder, av1: Option<capture::Av1Support>) -> (&'static str, bool) {
    let av1_set = codec == settings::VideoCodec::Av1;
    let Some(av1) = av1 else { return ("Looking for AV1 encoders…", false) };
    if !av1.any() {
        return (if av1_set { "No AV1 encoder works on this computer: recordings are H.264" } else { "No AV1 encoder works on this computer" }, av1_set);
    }
    match codec {
        settings::VideoCodec::H264 => ("Plays everywhere", false),
        settings::VideoCodec::Av1 => match encoder {
            settings::Encoder::Hardware if !av1.hardware => ("Your graphics card doesn't encode AV1: recordings are H.264 (Automatic or Software under Encoder records AV1 on the CPU)", true),
            settings::Encoder::Auto if !av1.hardware => ("Your graphics card doesn't encode AV1: the CPU encodes it", true),
            settings::Encoder::Software if !av1.software => ("No software AV1 encoder here: recordings are H.264 (Automatic or Hardware under Encoder records AV1)", true),
            _ => ("About 35% smaller files at the same quality", false),
        },
    }
}

#[cfg(test)]
mod length_tests {
    use super::*;

    #[test]
    fn typed_lengths() {
        assert_eq!(length_words(150), "2 minutes 30 seconds");
        assert_eq!(length_words(3600), "1 hour");
        assert_eq!(length_words(1), "1 second");
    }

    #[test]
    fn readable_bitrates() {
        assert_eq!(round_mbps(12.4), 12);
        assert_eq!(round_mbps(26.5), 25);
        assert_eq!(round_mbps(0.4), 2);
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    /// What a stretched-res player types finds the aspect ratio, in the
    /// Video group (the group used to have a list of its own, without it).
    #[test]
    fn searching_finds_the_aspect_ratio() {
        for q in ["aspect", "4:3", "stretched", "stretch res", "black bars"] {
            let f = Filter { q: q.to_owned() };
            assert!(f.shows(SHAPE_WORDS) && group_matches("Video", &f), "{q}");
        }
        // Nothing of Video's finds it.
        let f = Filter { q: "discord".to_owned() };
        assert!(!Pane::Video.groups().iter().any(|g| group_matches(g, &f)));
    }

    /// Video's settings are found in the group they're in on its pane.
    #[test]
    fn video_rows_are_found_in_their_groups() {
        let found = |q: &str| -> Vec<&str> {
            let f = Filter { q: q.to_owned() };
            Pane::Video.groups().iter().copied().filter(|g| group_matches(g, &f)).collect()
        };
        assert_eq!(found("resolution"), ["Video"]);
        assert_eq!(found("fps"), ["Motion"]);
        assert_eq!(found("bitrate"), ["File"]);
        assert_eq!(found("hardware"), ["File"]);
        assert_eq!(found("mp4"), ["File"]);
        assert_eq!(found("av1"), ["File"]);
        assert_eq!(found("codec"), ["File"]);
        if capture::frame_blending() {
            assert_eq!(found("motion blur"), ["Motion"]);
        }
        if SCREEN_CAPTURE {
            assert_eq!(found("yellow border"), ["Capture"]);
        }
    }

    #[test]
    fn codec_bitrate_scaling_and_carryover() {
        let h264 = recommended_mbps_for(1920, 1080, 60, settings::VideoCodec::H264);
        let av1 = recommended_mbps_for(1920, 1080, 60, settings::VideoCodec::Av1);
        assert_eq!(h264, 15);
        assert_eq!(av1, 9);
        assert_eq!(carry_over_preset_mbps(15, Some(h264), Some(av1)), 9);
        assert_eq!(carry_over_preset_mbps(30, Some(h264), Some(av1)), 18);
        assert_eq!(carry_over_preset_mbps(42, Some(h264), Some(av1)), 42);
        // 720p30: AV1's Low rounds up to its Balanced (2 Mbps both), and
        // Balanced still carries over as Balanced, there and back.
        let (h264, av1) = (recommended_mbps_for(1280, 720, 30, settings::VideoCodec::H264), recommended_mbps_for(1280, 720, 30, settings::VideoCodec::Av1));
        assert_eq!((h264, av1), (3, 2));
        assert_eq!(preset_index(2, av1), Some(1));
        assert_eq!(carry_over_preset_mbps(2, Some(av1), Some(h264)), 3);
        assert_eq!(carry_over_preset_mbps(3, Some(h264), Some(av1)), 2);
        // Faster than 60 fps, the bitrate grows slower than the frame rate.
        assert_eq!(recommended_mbps_for(1920, 1080, 240, settings::VideoCodec::H264), 25);
        assert_eq!(recommended_mbps_for(1920, 1080, 144, settings::VideoCodec::H264), 20);
        assert_eq!(recommended_mbps_for(2560, 1440, 60, settings::VideoCodec::H264), 25);
    }

    /// AV1 is recorded with an encoder that has it: Automatic takes either.
    #[test]
    fn which_encoder_records_av1() {
        let card = capture::Av1Support { hardware: true, software: false };
        let cpu = capture::Av1Support { hardware: false, software: true };
        assert!(records_av1(card, settings::Encoder::Auto) && records_av1(card, settings::Encoder::Hardware) && !records_av1(card, settings::Encoder::Software));
        assert!(records_av1(cpu, settings::Encoder::Auto) && !records_av1(cpu, settings::Encoder::Hardware) && records_av1(cpu, settings::Encoder::Software));
        assert!(!records_av1(capture::Av1Support::default(), settings::Encoder::Auto));
    }

    /// Every group is on one pane, and the search finds what moved in with
    /// another group's: Discord activity on App, saving by voice on Clipping.
    #[test]
    fn panes_hold_every_group_once() {
        let groups: Vec<&str> = Pane::ALL.iter().flat_map(|p| p.groups().iter().copied()).collect();
        let mut unique = groups.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), groups.len());
        let on = |q: &str| -> Vec<&str> {
            let f = Filter { q: q.to_owned() };
            Pane::ALL.into_iter().filter(|p| p.groups().iter().any(|g| group_matches(g, &f))).map(Pane::label).collect()
        };
        assert_eq!(on("discord"), ["App"]);
        assert_eq!(on("hasteclip that"), ["Clipping"]);
        assert_eq!(on("license"), ["App"]);
        assert_eq!(on("fps"), ["Video"]);
    }

    /// One aspect ratio and a screen of another shape: the way to Sources.
    #[test]
    fn shapes_alike_or_not() {
        let wide = capture::Shape { w: 16, h: 9, framing: capture::Framing::Fill };
        assert!(same_shape(wide, (1920, 1080)) && same_shape(wide, (1366, 768)));
        assert!(!same_shape(wide, (1280, 960)));
    }
}

#[cfg(test)]
mod ratio_tests {
    use super::*;

    #[test]
    fn exact_sizes_name_their_shape() {
        assert_eq!(ratio_label(1920, 1080), "16:9");
        assert_eq!(ratio_label(1080, 1350), "4:5");
        assert_eq!(ratio_label(2560, 1080), "64:27");
        assert_eq!(ratio_label(1366, 768), "1.78:1");
    }
}

#[cfg(test)]
mod screen_capture_tests {
    use super::*;
    use settings::ScreenCapture::*;

    /// While the screen is recorded, the note says how, and warns when
    /// Desktop Duplication couldn't be used; else what the choice does here.
    #[test]
    fn note_says_what_is_used() {
        let using = |duplication, fell_back| Some(capture::ScreenCaptureInUse { duplication, fell_back });
        assert_eq!(screen_capture_note(Auto, false, using(true, false), true).0, "Recording with Desktop Duplication: no yellow border");
        let (note, warn) = screen_capture_note(Duplication, false, using(false, true), true);
        assert!(warn && note.starts_with("Desktop Duplication can't"), "{note}");
        assert!(screen_capture_note(Wgc, false, using(false, false), true).0.contains("yellow border"));
        assert_eq!(screen_capture_note(Auto, false, None, true).0, "Uses Desktop Duplication here: no yellow border");
        assert_eq!(screen_capture_note(Auto, false, None, false).0, "Uses Windows Graphics Capture here");
        assert!(screen_capture_note(Duplication, true, None, true).0.contains("Games and apps"));
        assert!(!screen_capture_note(Duplication, false, None, false).1);
    }
}
