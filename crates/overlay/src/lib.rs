//! The overlay: over the game, a press of a shortcut shows what just
//! happened, to look through and cut a clip out of. See the README.
//!
//! It's part of HasteClip's program, but runs as a process of its own
//! (HasteClip started again with [`ARG`]): it draws with OpenGL, which gives
//! a see-through window, and whatever happens to it, the recording goes on.
//! They talk as HasteClip and any other app do (`docs/control.md`).
//! HasteClip starts it, keeps it running and ends it: [`Overlay`].
//!
//! Windows only so far ([`OFFERED`]).

#![deny(clippy::print_stderr, clippy::print_stdout)]

/// Whether it's offered here.
pub const OFFERED: bool = cfg!(windows) && capture::LOOK_BACK;

/// The shortcut that opens it, unless another is picked in it.
pub const SHORTCUT: &str = "Ctrl+Shift+Tab";

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod config;
#[cfg(windows)]
mod control;
#[cfg(windows)]
mod lang;
#[cfg(windows)]
mod later;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod player;
#[cfg(windows)]
mod replay;
#[cfg(windows)]
#[cfg(test)]
mod shot;
#[cfg(windows)]
mod strip;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod thumbs;
#[cfg(windows)]
mod timeline;
#[cfg(windows)]
mod view;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use imp::{Overlay, ran};

#[cfg(windows)]
mod imp {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::channel;
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use crate::{app, config, lang, later, win};

    /// What HasteClip is started with to be the overlay.
    const ARG: &str = "--overlay";
    /// It ended by itself this many times, soon after it started: it's left.
    const TRIES: u32 = 3;
    const SOON: Duration = Duration::from_secs(60);

    /// The overlay's process, as HasteClip looks after it. Ends with it.
    #[derive(Default)]
    pub struct Overlay {
        running: Option<(Child, Instant)>,
        tries: u32,
    }

    impl Overlay {
        /// Called now and then: starts it, or ends it, as it's to be.
        pub fn keep(&mut self, on: bool) {
            if !on {
                if self.running.is_some() {
                    log::info!("the overlay is turned off");
                }
                *self = Self::default();
                return;
            }
            if let Some((child, since)) = &mut self.running {
                let Ok(Some(status)) = child.try_wait() else { return };
                log::warn!("the overlay ended by itself ({status})");
                if since.elapsed() > SOON {
                    self.tries = 0;
                }
                self.running = None;
                if self.tries == TRIES {
                    log::error!("the overlay keeps ending: it isn't started again until it's turned off and on");
                }
            }
            if self.tries >= TRIES {
                return;
            }
            self.tries += 1;
            match start() {
                Ok(child) => {
                    log::info!("the overlay is on");
                    self.running = Some((child, Instant::now()));
                }
                Err(e) => log::error!("the overlay didn't start: {e}"),
            }
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
            if let Some((child, _)) = &mut self.running {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn start() -> std::io::Result<Child> {
        let mut child = Command::new(std::env::current_exe()?).arg(ARG).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        win::end_with_this(&child);
        // What it logs goes into HasteClip's log.
        let said = child.stderr.take().expect("piped");
        let _ = std::thread::Builder::new().name("overlay log".into()).spawn(move || {
            for line in BufReader::new(said).lines().map_while(Result::ok) {
                let (level, text) = told(&line);
                log::log!(target: "overlay", level, "{text}");
            }
        });
        Ok(child)
    }

    /// A line of its log, without its time: how much it matters, and what.
    fn told(line: &str) -> (log::Level, &str) {
        [log::Level::Error, log::Level::Warn, log::Level::Info, log::Level::Debug, log::Level::Trace]
            .into_iter()
            .find_map(|l| Some((l, line.split_once(&format!(" {l} "))?)))
            .filter(|(_, (time, _))| !time.contains(' ') || time.len() < 30)
            .map_or((log::Level::Info, line.trim()), |(l, (_, text))| (l, text.trim()))
    }

    /// Whether this run of HasteClip was only to be the overlay, or to cut a
    /// clip for it. It's done then. Called first of all.
    pub fn ran() -> bool {
        if later::worked() {
            return true;
        }
        if std::env::args().nth(1).is_none_or(|a| a != ARG) {
            return false;
        }
        capture::logging::to_stderr();
        lang::set(config::Config::load().language.as_deref());
        let (tx, cmds) = channel();
        // Wakes the window up, once there's one.
        let ctx: Arc<OnceLock<egui::Context>> = Default::default();
        let wakes = ctx.clone();
        win::watch_hotkey(tx, move || {
            if let Some(c) = wakes.get() {
                c.request_repaint();
            }
        });
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("HasteClip overlay")
                .with_decorations(false)
                .with_transparent(true)
                .with_always_on_top()
                .with_taskbar(false)
                .with_resizable(false)
                .with_active(false)
                .with_visible(false)
                .with_position([win::AWAY as f32, 0.0])
                .with_inner_size([320.0, 200.0]),
            // OpenGL: it gives a see-through window. (The app's own is there too.)
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        };
        let started = eframe::run_native(
            "hasteclip-overlay",
            options,
            Box::new(move |cc| {
                let _ = ctx.set(cc.egui_ctx.clone());
                Ok(Box::new(app::App::new(cc, cmds)?))
            }),
        );
        if let Err(e) = started {
            log::error!("the overlay's window didn't open: {e}");
        }
        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn its_log_is_read_back() {
            assert_eq!(told("12:34:56.789 WARN  win: the shortcut's taken"), (log::Level::Warn, "win: the shortcut's taken"));
            assert_eq!(told("    a second line"), (log::Level::Info, "a second line"));
        }

        /// The tests' own program ends at once when it's started as the
        /// overlay, as one would that can't run.
        #[test]
        fn one_that_keeps_ending_is_left() {
            let mut o = Overlay::default();
            let began = Instant::now();
            while (o.running.is_some() || o.tries < TRIES) && began.elapsed() < Duration::from_secs(20) {
                o.keep(true);
                std::thread::sleep(Duration::from_millis(20));
            }
            o.keep(true);
            assert!(o.running.is_none() && o.tries == TRIES);
            // Turned off and on, it's tried again.
            o.keep(false);
            o.keep(true);
            assert!(o.running.is_some());
        }
    }
}

#[cfg(not(windows))]
pub use stub::*;

#[cfg(not(windows))]
mod stub {
    #[derive(Default)]
    pub struct Overlay;

    impl Overlay {
        pub fn keep(&mut self, _on: bool) {}
    }

    pub fn ran() -> bool {
        false
    }
}
