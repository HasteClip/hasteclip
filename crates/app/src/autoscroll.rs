//! Middle-click scrolling, as browsers have it: click the wheel on anything
//! that scrolls and it scrolls the way the pointer moves from there, faster
//! the further it goes, till a click, Esc or the wheel. Held down instead,
//! it stops when it's let go.
//!
//! While it runs egui is told the pointer stays where it was clicked, so what
//! was under it keeps scrolling wherever the pointer goes, and nothing on the
//! way lights up or is clicked.

use egui::{Event, Key, PointerButton, Pos2, Stroke, Vec2, vec2};

/// Nearer than this to where it was clicked, nothing moves.
const STILL: f32 = 15.0;
/// Asked of what's under the pointer, to see which ways it scrolls: too
/// little to see.
const PROBE: f32 = 0.01;
/// The mark's size.
const MARK: f32 = 14.0;

#[derive(Default)]
pub struct AutoScroll {
    on: Option<On>,
    /// Buttons whose press was kept from the app: their release is too.
    eaten: Vec<PointerButton>,
    /// Just stopped: where the pointer really is, for egui to hear of (none:
    /// it left the window).
    back: Option<Option<Pos2>>,
}

struct On {
    from: Pos2,
    at: Pos2,
    /// The pointer's out of the window: it goes on as it was.
    gone: bool,
    /// The wheel's still down since the click that started it.
    held: bool,
    /// It has been far enough from `from` to scroll.
    moved: bool,
    /// Which ways what's under it scrolls (sideways, up and down).
    axes: [bool; 2],
    /// Frames asked so far: down and right, then up and left; then it runs.
    asked: u8,
    /// What this frame was given to scroll by, and when.
    given: Vec2,
    time: f64,
}

impl On {
    fn running(&self) -> bool {
        self.asked >= 2
    }

    /// Points a second, the way the content moves.
    fn speed(&self) -> Vec2 {
        let d = self.at - self.from;
        let one = |on: bool, d: f32| if on && d.abs() > STILL { -speed(d.abs()) * d.signum() } else { 0.0 };
        vec2(one(self.axes[0], d.x), one(self.axes[1], d.y))
    }
}

/// Points a second, `d` points from where it was clicked: Chrome's curve
/// (100 points away: 200 a second; 300: 2,300).
fn speed(d: f32) -> f32 {
    d.powf(2.2) * 0.008
}

impl AutoScroll {
    /// Call from the app's `raw_input_hook`.
    pub fn input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if raw.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        if let Some(at) = self.back.take() {
            raw.events.insert(0, at.map_or(Event::PointerGone, Event::PointerMoved));
        }
        let mut out = Vec::with_capacity(raw.events.len() + 1);
        for e in std::mem::take(&mut raw.events) {
            if let Event::PointerButton { button, pressed: false, .. } = e
                && let Some(i) = self.eaten.iter().position(|b| *b == button)
            {
                self.eaten.swap_remove(i);
                if button == PointerButton::Middle
                    && let Some(on) = &mut self.on
                {
                    on.held = false;
                    if on.moved {
                        self.stop_into(&mut out);
                    }
                }
                continue;
            }
            let Some(on) = &mut self.on else {
                match e {
                    Event::PointerButton { pos, button: PointerButton::Middle, pressed: true, .. } if !ctx.input(|i| i.pointer.any_down()) => {
                        self.eaten.push(PointerButton::Middle);
                        self.on = Some(On { from: pos, at: pos, gone: false, held: true, moved: false, axes: [false; 2], asked: 0, given: Vec2::ZERO, time: 0.0 });
                        out.push(Event::PointerMoved(pos));
                        // What was being typed in is done with, as for any
                        // click elsewhere.
                        ctx.memory_mut(|m| {
                            if let Some(id) = m.focused() {
                                m.surrender_focus(id);
                            }
                        });
                    }
                    e => out.push(e),
                }
                continue;
            };
            match e {
                Event::PointerMoved(p) => {
                    on.at = p;
                    on.gone = false;
                    on.moved |= p.distance(on.from) > STILL;
                }
                Event::PointerGone => on.gone = true,
                Event::PointerButton { button, pressed: true, .. } => {
                    self.eaten.push(button);
                    self.stop_into(&mut out);
                }
                Event::Key { key: Key::Escape, pressed: true, .. } => self.stop_into(&mut out),
                Event::MouseWheel { .. } | Event::WindowFocused(false) => {
                    self.stop_into(&mut out);
                    out.push(e);
                }
                e => out.push(e),
            }
        }
        // Tips stay away while something scrolls: the pointer isn't where
        // they think it is.
        if self.on.is_some() {
            out.push(Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: Vec2::ZERO, phase: egui::TouchPhase::Move, modifiers: Default::default() });
        }
        raw.events = out;
    }

    fn stop_into(&mut self, events: &mut Vec<Event>) {
        if let Some(on) = self.on.take() {
            events.push(if on.gone { Event::PointerGone } else { Event::PointerMoved(on.at) });
        }
    }

    /// Something else is showing now: there's nothing left to scroll.
    pub fn stop(&mut self, ctx: &egui::Context) {
        if let Some(on) = self.on.take() {
            self.back = Some((!on.gone).then_some(on.at));
            ctx.request_repaint();
        }
    }

    /// Call before the UI: what it scrolls by this frame.
    pub fn begin(&mut self, ctx: &egui::Context) {
        let Some(on) = &mut self.on else { return };
        let time = ctx.input(|i| i.time);
        // Never a leap after a frame that took long.
        let dt = (time - on.time).clamp(0.0, 0.05) as f32;
        on.time = time;
        on.given = match on.asked {
            0 => Vec2::splat(-PROBE),
            1 => Vec2::splat(PROBE),
            _ => on.speed() * dt,
        };
        ctx.input_mut(|i| i.smooth_scroll_delta = on.given);
    }

    /// Call after the UI: sees what scrolled, and marks where it was clicked.
    pub fn end(&mut self, ctx: &egui::Context) {
        let Some(on) = &mut self.on else { return };
        if !on.running() {
            // What scrolls takes what it was given.
            let left = ctx.input(|i| i.smooth_scroll_delta);
            for d in 0..2 {
                on.axes[d] |= left[d] == 0.0;
            }
            on.asked += 1;
            ctx.request_repaint();
            if on.running() && on.axes == [false; 2] {
                // Nothing here scrolls.
                self.stop(ctx);
            }
            return;
        }
        if on.speed() != Vec2::ZERO {
            ctx.request_repaint();
        }
        ctx.set_cursor_icon(egui::CursorIcon::AllScroll);
        mark(ctx, on);
    }
}

/// A disc where it was clicked, with an arrow each way it can scroll; the
/// ones it's going are brighter.
fn mark(ctx: &egui::Context, on: &On) {
    let style = ctx.global_style();
    let pal = crate::theme::of(&style.visuals);
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("autoscroll")));
    p.circle(on.from, MARK, pal.raise2, Stroke::new(1.0, pal.line2));
    p.circle_filled(on.from, 1.75, pal.text);
    let speed = on.speed();
    for (d, way) in [(0, vec2(1.0, 0.0)), (0, vec2(-1.0, 0.0)), (1, vec2(0.0, 1.0)), (1, vec2(0.0, -1.0))] {
        if on.axes[d] {
            let going = speed.dot(way) < 0.0;
            let (tip, side) = (on.from + way * 9.5, way.rot90() * 3.0);
            let back = way * 3.0;
            p.line(vec![tip - back + side, tip, tip - back - side], Stroke::new(1.5, if going { pal.text } else { pal.text3 }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page 5,000 tall in a window 300 tall, with nothing that scrolls
    /// beside it, and a button on it.
    #[derive(Default)]
    struct Window {
        ctx: egui::Context,
        auto: AutoScroll,
        frame: u32,
        offset: f32,
        clicks: u32,
    }

    impl Window {
        fn frame(&mut self, events: Vec<Event>) {
            self.frame += 1;
            let mut raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))), time: Some(f64::from(self.frame) / 60.0), events, ..Default::default() };
            self.auto.input(&self.ctx, &mut raw);
            let ctx = self.ctx.clone();
            let mut out = ctx.run_ui(raw, |ui| {
                self.auto.begin(ui.ctx());
                let mut left = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(Pos2::ZERO, vec2(200.0, 300.0))));
                self.offset = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(&mut left, |ui| {
                        let (_, resp) = ui.allocate_exact_size(vec2(180.0, 5000.0), egui::Sense::click());
                        self.clicks += u32::from(resp.clicked());
                    })
                    .state
                    .offset
                    .y;
                self.auto.end(ui.ctx());
            });
            out.textures_delta.clear();
        }

        fn frames(&mut self, n: u32) {
            for _ in 0..n {
                self.frame(vec![]);
            }
        }

        fn to(&mut self, x: f32, y: f32) {
            self.frame(vec![Event::PointerMoved(Pos2::new(x, y))]);
        }

        fn button(&mut self, button: PointerButton, pressed: bool, x: f32, y: f32) {
            self.frame(vec![Event::PointerButton { pos: Pos2::new(x, y), button, pressed, modifiers: Default::default() }]);
        }

        fn click(&mut self, button: PointerButton, x: f32, y: f32) {
            self.button(button, true, x, y);
            self.button(button, false, x, y);
        }

        fn started(x: f32) -> Self {
            let mut w = Self::default();
            w.frames(3);
            w.to(x, 100.0);
            w.click(PointerButton::Middle, x, 100.0);
            w.frames(3);
            w
        }
    }

    #[test]
    fn scrolls_the_way_the_pointer_goes_till_a_click() {
        let mut w = Window::started(100.0);
        assert!(w.offset.abs() < 0.1, "still where it was clicked: {}", w.offset);
        // Down, and off what's scrolling: it goes on, 200 points a second.
        w.to(300.0, 200.0);
        w.frames(60);
        assert!((150.0..260.0).contains(&w.offset), "{}", w.offset);
        // Back up.
        let was = w.offset;
        w.to(100.0, 20.0);
        w.frames(10);
        assert!(w.offset < was);
        // A click stops it and does nothing else; the next one clicks.
        w.click(PointerButton::Primary, 100.0, 20.0);
        let was = w.offset;
        w.frames(10);
        assert_eq!((w.offset, w.clicks), (was, 0));
        w.click(PointerButton::Primary, 100.0, 20.0);
        w.frames(2);
        assert_eq!(w.clicks, 1);
    }

    #[test]
    fn held_it_stops_when_let_go() {
        let mut w = Window::default();
        w.frames(3);
        w.to(100.0, 100.0);
        w.button(PointerButton::Middle, true, 100.0, 100.0);
        w.frames(3);
        w.to(100.0, 250.0);
        w.frames(10);
        assert!(w.offset > 10.0);
        w.button(PointerButton::Middle, false, 100.0, 250.0);
        let was = w.offset;
        w.frames(10);
        assert_eq!(w.offset, was);
        assert!(w.auto.on.is_none());
    }

    #[test]
    fn esc_and_the_wheel_stop_it() {
        let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, -1.0), phase: egui::TouchPhase::Move, modifiers: Default::default() };
        let esc = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        for e in [wheel, esc] {
            let mut w = Window::started(100.0);
            assert!(w.auto.on.is_some());
            w.frame(vec![e]);
            assert!(w.auto.on.is_none());
        }
    }

    #[test]
    fn nothing_starts_where_nothing_scrolls() {
        let w = Window::started(300.0);
        assert!(w.auto.on.is_none());
        assert!(w.auto.eaten.is_empty());
    }
}
