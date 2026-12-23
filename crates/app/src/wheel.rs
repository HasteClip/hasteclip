//! The mouse wheel: how far a notch scrolls a page (`match_system`), and
//! input that glides, for what isn't a page: each notch eases out over a few frames and
//! slows down, the same however long the app sat idle before it.
//!
//! egui's own smoothing (`smooth_scroll_delta`, and the zoom it makes of
//! Ctrl+wheel) eases by the time since the last frame. The app redraws only
//! when something changes, so after a moment idle the first frame of a notch
//! saw 80-140 ms pass and applied ~90% of it at once: a jump. Here every frame
//! takes the same share of what's left, at the screen's measured frame time.

use egui::{Vec2, vec2};

/// Time constant of the glide: ~95% of a notch is applied within three.
const EASE: f32 = 0.05;

/// A notch, in points, to what the wheel scrubs, zooms or steps (`read`):
/// the same whatever it scrolls a page by.
pub const NOTCH: f32 = 40.0;

/// Lines a notch scrolls where the system hasn't been told otherwise.
#[cfg(not(target_os = "macos"))]
const LINES: u32 = 3;

/// Call from the app's `raw_input_hook`: a notch scrolls pages as far as it
/// does in other apps (egui's own 40 points is under half that). Windows'
/// "lines to scroll" is read as the wheel turns, so a change to it counts at
/// once; winit doesn't pass it on.
pub fn match_system(ctx: &egui::Context, raw: &egui::RawInput) {
    if !raw.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, .. })) {
        return;
    }
    // macOS speeds its lines up itself as the wheel turns faster, and
    // browsers take each as 40 points there.
    #[cfg(target_os = "macos")]
    let by = NOTCH;
    #[cfg(not(target_os = "macos"))]
    let by = notch_points(system_lines(), raw.screen_rect.map_or_else(|| ctx.content_rect().height(), |r| r.height()));
    ctx.options_mut(|o| o.input_options.line_scroll_speed = by);
}

/// How far a notch of `lines` scrolls a page, in points: a line as browsers
/// have it, so the usual three are 100. Windows' "one screen at a time"
/// (`u32::MAX`) is most of the window's `height`, to keep your place.
#[cfg(not(target_os = "macos"))]
fn notch_points(lines: u32, height: f32) -> f32 {
    let screen = height * 0.875;
    if lines == u32::MAX { screen } else { (lines as f32 * 100.0 / 3.0).min(screen) }
}

/// Lines a notch scrolls, as the system has it.
#[cfg(not(target_os = "macos"))]
fn system_lines() -> u32 {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::WindowsAndMessaging::{SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
        let mut lines = 0u32;
        // SAFETY: the call writes one u32 where it's pointed.
        if unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some((&raw mut lines).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok() {
            return lines;
        }
    }
    LINES
}

/// This frame's wheel and trackpad movement, unsmoothed.
#[derive(Default, Clone, Copy)]
pub struct Input {
    /// In points, content direction (as egui's). Shift turns it sideways.
    pub scroll: Vec2,
    /// Ctrl+wheel, in points (positive zooms in).
    pub zoom: f32,
    /// Trackpad pinch: a factor (1 = none).
    pub pinch: f32,
}

pub fn read(ctx: &egui::Context) -> Input {
    let page = ctx.content_rect().height();
    ctx.input(|i| {
        let mut out = Input { pinch: 1.0, ..Default::default() };
        for e in &i.raw.events {
            match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } => {
                    let d = match unit {
                        egui::MouseWheelUnit::Point => *delta,
                        egui::MouseWheelUnit::Line => *delta * NOTCH,
                        egui::MouseWheelUnit::Page => *delta * page,
                    };
                    if modifiers.command {
                        out.zoom += d.x + d.y;
                    } else if modifiers.shift {
                        out.scroll.x += d.x + d.y;
                    } else {
                        out.scroll += d;
                    }
                }
                egui::Event::Zoom(f) => out.pinch *= f,
                _ => {}
            }
        }
        out
    })
}

/// Movement still to apply, eased out frame by frame.
pub struct Glide {
    left: Vec2,
    /// The screen's frame time while gliding.
    frame_dt: f32,
    gliding: bool,
}

impl Default for Glide {
    fn default() -> Self {
        Self { left: Vec2::ZERO, frame_dt: 1.0 / 60.0, gliding: false }
    }
}

impl Glide {
    /// Add `input` and return this frame's share of what's left. Keeps the app
    /// redrawing until the glide is done.
    pub fn step(&mut self, ctx: &egui::Context, input: Vec2) -> Vec2 {
        self.left += input;
        let was_gliding = std::mem::replace(&mut self.gliding, self.left != Vec2::ZERO);
        if self.left == Vec2::ZERO {
            return Vec2::ZERO;
        }
        let since = ctx.input(|i| i.unstable_dt);
        let dt = if was_gliding {
            self.frame_dt = since.min(0.05);
            self.frame_dt
        } else {
            // Sat idle: the time since the last frame says nothing. The glide's
            // frame time, or less if the app has been busy drawing.
            since.min(self.frame_dt)
        };
        let share = 1.0 - (-dt / EASE).exp();
        let mut out = self.left * share;
        for d in 0..2 {
            if self.left[d].abs() < 0.5 {
                out[d] = self.left[d];
            }
        }
        self.left -= out;
        ctx.request_repaint();
        out
    }

    /// One number (e.g. a zoom amount), glided the same way.
    pub fn step1(&mut self, ctx: &egui::Context, input: f32) -> f32 {
        self.step(ctx, vec2(input, 0.0)).x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How far a page scrolls for a notch down, and what `read` gives for it.
    fn notch(lines_to_points: f32) -> (f32, f32) {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.input_options.line_scroll_speed = lines_to_points);
        let (mut at, mut wheel) = (0.0, 0.0);
        for frame in 0..60 {
            let mut events = vec![egui::Event::PointerMoved(egui::pos2(100.0, 100.0))];
            if frame == 5 {
                events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, -1.0), modifiers: Default::default(), phase: egui::TouchPhase::Move });
            }
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), time: Some(f64::from(frame) / 60.0), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                wheel += read(ui.ctx()).scroll.y;
                at = egui::ScrollArea::vertical().show(ui, |ui| ui.allocate_space(vec2(100.0, 5000.0))).state.offset.y;
            });
            out.textures_delta.clear();
        }
        (at, wheel)
    }

    /// A notch scrolls a page as far as asked, and still scrubs, zooms and
    /// steps by the same.
    #[test]
    fn a_notch_scrolls_the_page_not_the_scrub_further() {
        for by in [40.0, 100.0] {
            let (page, wheel) = notch(by);
            assert!((page - by).abs() < 0.5, "{page} points for {by}");
            assert_eq!(wheel, -NOTCH);
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_notch_is_as_far_as_in_browsers() {
        assert_eq!(notch_points(LINES, 900.0), 100.0);
        assert_eq!(notch_points(0, 900.0), 0.0);
        // A screen at a time, and never past it.
        assert_eq!(notch_points(u32::MAX, 800.0), 700.0);
        assert_eq!(notch_points(100, 800.0), 700.0);
    }
}
