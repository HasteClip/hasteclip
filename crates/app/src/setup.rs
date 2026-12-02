//! macOS: what HasteClip needs macOS to allow, shown once at launch so
//! nobody has to find it in Settings after something didn't work.
//!
//! - **Screen Recording**: without it nothing can be clipped.
//! - **Input Monitoring**: without it, shortcuts don't reach HasteClip while
//!   a game in true fullscreen holds the screen (see `key_tap`).
//!
//! Both are granted in System Settings, which macOS opens from here; neither
//! takes effect until it is, so each row shows what's allowed now and is
//! checked again as the window comes back.

use crate::theme::{self, W, icon};

/// The permissions screen shows at launch until it's been closed in this
/// round. Raised when a release needs everyone to allow them again.
/// 1: the first, with the switch from ad hoc signing (macOS forgot what
/// each version was allowed) to HasteClip's own certificate (it doesn't).
pub(crate) const SETUP_ROUND: u32 = 1;
use crate::ui_kit::{self, Btn, Dismissed as _};
use crate::App;

impl App {
    /// Shown once, until it's closed.
    pub(crate) fn setup_dialog(&mut self, ctx: &egui::Context) {
        if !self.setup_open {
            return;
        }
        let screen = self.permission != capture::Permission::Denied;
        // Asked as it's drawn: cheap, and what's allowed changes while
        // System Settings is open.
        let keys = crate::key_tap::allowed();
        if keys {
            self.start_key_tap();
        }
        let (mut ask_screen, mut ask_keys, mut done) = (false, false, false);
        let modal = ui_kit::dialog(ctx, "setup", 460.0, |ui| {
            let p = theme::pal(ui);
            ui_kit::dialog_title(ui, "Before you start");
            ui_kit::dialog_text(ui, "HasteClip needs macOS to allow two things. You can change them later in System Settings, under Privacy & Security.");
            ui.add_space(10.0);
            ask_screen = permission_row(ui, icon::MONITOR, "Screen Recording", "Needed to clip anything.", screen);
            ui.add_space(10.0);
            ask_keys = permission_row(
                ui,
                icon::KEYBOARD,
                "Input Monitoring",
                "Some games take over the whole screen when they run in fullscreen, and macOS doesn't let shortcuts through to other apps while they do. Allow this so your shortcuts keep working in those games.",
                keys,
            );
            if (ask_screen || ask_keys) || ui.ctx().input(|i| i.viewport().focused) == Some(false) {
                // Back from System Settings: what's allowed is asked again.
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
            if !screen || !keys {
                ui.add_space(10.0);
                ui.add(egui::Label::new(theme::text("macOS may ask you to quit and reopen HasteClip after you allow something.", 12.5, W::Regular).color(p.text3)).wrap());
            }
            ui_kit::dialog_buttons(ui, |ui| {
                // Without Screen Recording there's nothing to start: the
                // library's banner keeps asking.
                let label = match (screen, keys) {
                    (true, true) => "Start clipping",
                    (true, false) => "Start without it",
                    (false, _) => "Not now",
                };
                done = ui.add(ui_kit::button(label, screen && keys)).clicked();
            });
        });
        if ask_screen {
            capture::request_screen_permission();
            open_screen_settings();
        }
        if ask_keys && crate::key_tap::request() {
            self.start_key_tap();
        }
        if done || modal.dismissed() {
            self.setup_open = false;
            self.settings.setup_shown = SETUP_ROUND;
            // Clipping starts as it would have at launch, now it can.
            if self.settings.auto_start_buffer && !self.rec_state.clipping && capture::screen_permission() != capture::Permission::Denied {
                self.start_clipping_at_launch();
            }
        }
    }

    /// Start the key tap, if allowed and the shortcuts are up.
    pub(crate) fn start_key_tap(&mut self) -> bool {
        self.hotkeys.as_mut().is_ok_and(|h| h.start_key_tap())
    }
}

/// What HasteClip may need macOS to allow, for Settings' Permissions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    Screen,
    Keys,
    Microphone,
    Camera,
}

impl Need {
    pub(crate) const ALL: [Need; 4] = [Need::Screen, Need::Keys, Need::Microphone, Need::Camera];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Need::Screen => "Screen Recording",
            Need::Keys => "Input Monitoring",
            Need::Microphone => "Microphone",
            Need::Camera => "Camera",
        }
    }

    /// What it's for, as the row's note.
    pub(crate) fn why(self) -> &'static str {
        match self {
            Need::Screen => "Needed to clip anything.",
            Need::Keys => "Keeps your shortcuts working in games that take over the whole screen in fullscreen.",
            Need::Microphone => "For a microphone in your clips, and saving by voice.",
            Need::Camera => "For your webcam in your clips.",
        }
    }

    /// The words Settings' search finds it by.
    pub(crate) fn words(self) -> &'static [&'static str] {
        match self {
            Need::Screen => &["screen recording", "capture"],
            Need::Keys => &["input monitoring", "shortcuts", "fullscreen games", "keyboard"],
            Need::Microphone => &["microphone", "mic", "voice"],
            Need::Camera => &["camera", "webcam"],
        }
    }

    /// Allowed now. Cheap enough to ask as Settings is drawn.
    pub(crate) fn allowed(self) -> bool {
        match self {
            Need::Screen => capture::screen_permission() != capture::Permission::Denied,
            Need::Keys => crate::key_tap::allowed(),
            Need::Microphone => capture::macos::media_access(false) == capture::macos::Access::Allowed,
            Need::Camera => capture::macos::media_access(true) == capture::macos::Access::Allowed,
        }
    }

    /// Ask for it: macOS's prompt if it's never been asked, else System
    /// Settings at its list, where it's turned on.
    pub(crate) fn ask(self) {
        use capture::macos::{Access, media_access, request_media_access};
        match self {
            Need::Screen => {
                capture::request_screen_permission();
                open_screen_settings();
            }
            Need::Keys => {
                crate::key_tap::request();
            }
            Need::Microphone | Need::Camera => {
                let camera = self == Need::Camera;
                if media_access(camera) == Access::NotAsked {
                    request_media_access(camera);
                } else {
                    let pane = if camera { "Privacy_Camera" } else { "Privacy_Microphone" };
                    let _ = std::process::Command::new("open").arg(format!("x-apple.systempreferences:com.apple.preference.security?{pane}")).spawn();
                }
            }
        }
    }
}

impl App {
    /// The library's notice while Screen Recording isn't allowed: what it's
    /// for, and the one thing to do about it. A build from source started
    /// from another app (a terminal) says which app macOS asks about.
    pub(crate) fn screen_notice(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        let (title, why, action) = screen_words();
        let mut clicked = false;
        egui::Frame::new().fill(p.raise).corner_radius(ui_kit::CARD_RADIUS).inner_margin(egui::Margin::symmetric(16, 14)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // The words take what the icon and the button leave.
            let button = ui.painter().layout_no_wrap(action.to_owned(), theme::font(13.5, W::Medium), p.text).size().x + 32.0;
            let words = (ui.available_width() - 20.0 - 12.0 - 16.0 - button).max(160.0);
            // The icon beside the title; the button in the middle, top to
            // bottom.
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(theme::text(icon::MONITOR, 20.0, W::Regular).color(p.warn));
                let block = ui
                    .allocate_ui_with_layout(egui::vec2(words, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(theme::text(&title, 14.0, W::Semibold).color(p.text));
                        ui.add(egui::Label::new(theme::text(&why, 13.0, W::Regular).color(p.text2)).wrap());
                    })
                    .response
                    .rect;
                // As tall as the words, so it sits in their middle.
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), block.height().max(30.0)), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    clicked = Btn::normal(action).show(ui).clicked();
                });
            });
        });
        if clicked {
            Need::Screen.ask();
        }
    }

    /// Inside the video's preview while Screen Recording isn't allowed: the
    /// same, in its place, instead of the error capture gave.
    pub(crate) fn screen_preview_notice(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let p = theme::pal(ui);
        let (title, why, action) = screen_words();
        let width = (rect.width() - 48.0).clamp(120.0, 420.0);
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_center_size(rect.center(), egui::vec2(width, rect.height()))).layout(egui::Layout::top_down(egui::Align::Center)));
        // Centred top to bottom: what it takes, laid out once and measured.
        let tall = 20.0 + 6.0 + 18.0 + 4.0 + inner.painter().layout(why.clone(), theme::font(13.0, W::Regular), p.text2, width).size().y + 14.0 + 30.0;
        inner.add_space(((rect.height() - tall) / 2.0).max(8.0));
        inner.spacing_mut().item_spacing.y = 0.0;
        inner.label(theme::text(icon::MONITOR, 20.0, W::Regular).color(p.warn));
        inner.add_space(6.0);
        inner.label(theme::text(&title, 14.0, W::Semibold).color(p.text));
        inner.add_space(4.0);
        inner.add(egui::Label::new(theme::text(&why, 13.0, W::Regular).color(p.text2)).wrap().halign(egui::Align::Center));
        inner.add_space(14.0);
        if Btn::normal(action).show(&mut inner).clicked() {
            Need::Screen.ask();
        }
    }
}

/// System Settings, at Screen Recording's list.
fn open_screen_settings() {
    let _ = std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture").spawn();
}

/// What the Screen Recording notice says: its title, why, and its button.
fn screen_words() -> (String, String, &'static str) {
    match asked_instead() {
        None => (
            "Allow Screen Recording to start clipping".into(),
            "macOS needs your OK before HasteClip can capture anything. It may ask you to reopen HasteClip after.".into(),
            "Allow",
        ),
        Some(app) => (
            format!("Allow Screen Recording for {app}"),
            format!("This build of HasteClip runs inside {app}, so macOS asks about {app}, not HasteClip. To give it permission of its own, start it with scripts/run-mac.sh."),
            "Open System Settings",
        ),
    }
}

/// The app macOS asks about this HasteClip's Screen Recording, when it isn't
/// HasteClip itself: a build from source started from a terminal (or from
/// any other app) is that app's, as far as macOS's permissions go. HasteClip
/// started as an app (from Finder, the Dock, `open`) is its own.
pub(crate) fn asked_instead() -> Option<&'static str> {
    static APP: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    APP.get_or_init(responsible_app).as_deref()
}

/// The outermost app among this process's parents, by name: the one macOS
/// holds responsible for it. None when its parent is launchd (it was started
/// as an app of its own).
fn responsible_app() -> Option<String> {
    let mut pid = std::process::id() as libc::pid_t;
    let mut outermost = None;
    // A chain this long is a loop or a mistake: stop.
    for _ in 0..64 {
        let parent = parent_of(pid)?;
        if parent <= 1 {
            break;
        }
        if let Some(name) = path_of(parent).as_deref().and_then(app_of) {
            outermost = Some(name);
        }
        pid = parent;
    }
    outermost
}

/// A process's parent.
fn parent_of(pid: libc::pid_t) -> Option<libc::pid_t> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (got == size).then_some(info.pbi_ppid as libc::pid_t)
}

/// A process's executable.
fn path_of(pid: libc::pid_t) -> Option<std::path::PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(std::path::PathBuf::from(String::from_utf8(buf).ok()?))
}

/// The app an executable is in, by name: the first bundle on its path
/// (`/Applications/Ghostty.app/Contents/MacOS/ghostty` is Ghostty's, and a
/// helper bundled inside an app is that app's).
fn app_of(exe: &std::path::Path) -> Option<String> {
    exe.components().find_map(|c| c.as_os_str().to_str()?.strip_suffix(".app").filter(|n| !n.is_empty()).map(str::to_owned))
}

/// One permission: what it's for, and whether it's allowed (or a button to
/// allow it). Whether the button was clicked.
fn permission_row(ui: &mut egui::Ui, glyph: &str, title: &str, why: &str, allowed: bool) -> bool {
    let p = theme::pal(ui);
    let mut clicked = false;
    egui::Frame::new().fill(p.raise).corner_radius(ui_kit::CARD_RADIUS).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.label(theme::text(glyph, 20.0, W::Regular).color(p.text2));
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::text(title, 14.0, W::Semibold).color(p.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if allowed {
                            ui.label(theme::text(format!("{}  Allowed", icon::CHECK), 13.0, W::Medium).color(p.text2));
                        } else {
                            clicked = Btn::normal("Allow").small().show(ui).clicked();
                        }
                    });
                });
                ui.add_space(2.0);
                ui.add(egui::Label::new(theme::text(why, 13.0, W::Regular).color(p.text2)).wrap());
            });
        });
    });
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_an_executable_is_in() {
        assert_eq!(app_of(std::path::Path::new("/Applications/Ghostty.app/Contents/MacOS/ghostty")).as_deref(), Some("Ghostty"));
        assert_eq!(app_of(std::path::Path::new("/Applications/Claude.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper")).as_deref(), Some("Claude"));
        assert_eq!(app_of(std::path::Path::new("/bin/zsh")), None);
        assert_eq!(app_of(std::path::Path::new("/Users/me/.app/thing")), None);
    }

    /// Tests run from a terminal (or an editor): this process is that app's.
    #[test]
    fn a_test_run_is_its_parents() {
        assert!(parent_of(std::process::id() as libc::pid_t).is_some_and(|p| p > 1));
        assert!(path_of(std::process::id() as libc::pid_t).is_some());
    }
}
