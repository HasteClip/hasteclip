//! A running capture's frame blending in the log (frame timing, when it
//! doesn't blend): for each source the frames show, how many pictures it
//! showed, how many different ones each frame got, and how many came too
//! late. A pacer counts them for a few seconds at a time; here they're
//! summed up and said once a minute (and for the first few seconds of each
//! source, to say how it started). A pacer that fell behind and skipped
//! frames to catch up is said at once. Said every few seconds instead, they
//! were nine lines in ten of a long session's log (issues #34 and #127).

use std::time::{Duration, Instant};

/// How often a source's rates are said.
const EVERY: Duration = Duration::from_secs(60);

/// One source's counts over a few seconds (a pacer's window).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub secs: f64,
    /// New pictures the source showed.
    pub pictures: u32,
    /// Frames made, and of those, how many had a different picture for each
    /// of their looks, and the fewest and most different pictures a frame
    /// had.
    pub frames: u32,
    pub full: u32,
    pub fewest: u32,
    pub most: u32,
    /// Pictures that came too late for their frame.
    pub late: u32,
    /// The longest the looks waited for late pictures, where it's known (s).
    pub waited: Option<f64>,
    /// Frames skipped to catch up, and how far behind it was at most (s).
    pub caught_up: u32,
    pub behind: f64,
}

// Counted here on Linux; Windows and macOS count their own.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Window {
    /// A window with nothing counted yet.
    pub(crate) const NONE: Window = Window { secs: 0.0, pictures: 0, frames: 0, full: 0, fewest: u32::MAX, most: 0, late: 0, waited: None, caught_up: 0, behind: 0.0 };

    /// A frame's own looks are in: `different` pictures among `looks`.
    pub(crate) fn frame(&mut self, different: u32, looks: u32) {
        self.frames += 1;
        self.full += u32::from(different == looks);
        self.fewest = self.fewest.min(different);
        self.most = self.most.max(different);
    }
}

/// A source's windows, summed up between the lines that say them.
pub(crate) struct Rates {
    /// Whose: "the main capture", "window osu!.exe".
    who: String,
    said: bool,
    since: Instant,
    sum: Sum,
}

#[derive(Default)]
struct Sum {
    secs: f64,
    pictures: u64,
    frames: u64,
    full: u64,
    fewest: Option<u32>,
    most: u32,
    late: u64,
    waited: Option<f64>,
    caught_up: u64,
    behind: f64,
    /// The fewest and most pictures a second in a window.
    slowest: Option<f64>,
    fastest: f64,
}

impl Rates {
    pub(crate) fn new(who: impl Into<String>) -> Self {
        Self { who: who.into(), said: false, since: Instant::now(), sum: Sum::default() }
    }

    /// A window's counts, at `looks` looks a frame: said when it's time.
    pub(crate) fn add(&mut self, w: Window, looks: u32) {
        if w.frames == 0 || w.secs <= 0.0 {
            return;
        }
        let kind = if looks > 1 { "frame blending" } else { "frame timing" };
        if w.caught_up > 0 {
            log::warn!("{kind} of {}: fell up to {:.2} s behind, and skipped {} frames to catch up (in {:.0} s)", self.who, w.behind, w.caught_up, w.secs);
        }
        let s = &mut self.sum;
        let rate = f64::from(w.pictures) / w.secs;
        s.secs += w.secs;
        s.pictures += u64::from(w.pictures);
        s.frames += u64::from(w.frames);
        s.full += u64::from(w.full);
        if w.fewest != u32::MAX {
            s.fewest = Some(s.fewest.map_or(w.fewest, |f| f.min(w.fewest)));
        }
        s.most = s.most.max(w.most);
        s.late += u64::from(w.late);
        s.waited = w.waited.map(|x| s.waited.map_or(x, |y| y.max(x))).or(s.waited);
        s.caught_up += u64::from(w.caught_up);
        s.behind = s.behind.max(w.behind);
        s.slowest = Some(s.slowest.map_or(rate, |r| r.min(rate)));
        s.fastest = s.fastest.max(rate);
        if self.said && self.since.elapsed() < EVERY {
            return;
        }
        log::info!("{}", self.line(looks));
        self.said = true;
        self.since = Instant::now();
        self.sum = Sum::default();
    }

    /// "frame blending of the main capture over the last 60 s: 142-156
    /// pictures/s (150 on average); 4 looks a frame, 2-3 different
    /// pictures in each, 0% of frames with 4; 3 pictures too late (waited
    /// up to 12 ms); 3600 frames".
    fn line(&self, looks: u32) -> String {
        let s = &self.sum;
        let when = if self.said { format!("the last {:.0} s", s.secs) } else { format!("its first {:.0} s", s.secs) };
        let (slowest, fastest) = (s.slowest.unwrap_or(0.0), s.fastest);
        let rate = if fastest - slowest < 0.5 { format!("{fastest:.0} pictures/s") } else { format!("{slowest:.0}-{fastest:.0} pictures/s ({:.0} on average)", s.pictures as f64 / s.secs) };
        let share = |n: u64| n as f64 * 100.0 / s.frames.max(1) as f64;
        let looks_part = if looks > 1 {
            format!("{looks} looks a frame, {}-{} different pictures in each, {:.0}% of frames with {looks}", s.fewest.unwrap_or(0), s.most, share(s.full))
        } else {
            format!("{:.0}% of frames with a new picture", share(s.full))
        };
        let waited = s.waited.map_or(String::new(), |w| format!(" (waited up to {:.0} ms)", w * 1000.0));
        let behind = if s.caught_up > 0 { format!("; fell up to {:.2} s behind, skipped {} frames to catch up", s.behind, s.caught_up) } else { String::new() };
        let kind = if looks > 1 { "frame blending" } else { "frame timing" };
        format!("{kind} of {} over {when}: {rate}; {looks_part}; {} pictures too late{waited}; {} frames{behind}", self.who, s.late, s.frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(pictures: u32, frames: u32, full: u32) -> Window {
        Window { secs: 5.0, pictures, frames, full, fewest: 2, most: 4, late: 1, waited: Some(0.012), caught_up: 0, behind: 0.0 }
    }

    #[test]
    fn the_first_window_then_a_minute_at_a_time() {
        let mut r = Rates::new("the main capture");
        assert!(!r.said);
        r.add(window(750, 300, 150), 4);
        assert!(r.said, "the first window is said at once");
        assert_eq!(r.sum.frames, 0, "and counting starts again");
        r.add(window(700, 300, 150), 4);
        assert_eq!(r.sum.frames, 300, "not a minute yet: summed");
        r.add(window(800, 300, 150), 4);
        assert_eq!(r.sum.frames, 600);
        assert_eq!(r.line(4), "frame blending of the main capture over the last 10 s: 140-160 pictures/s (150 on average); 4 looks a frame, 2-4 different pictures in each, 50% of frames with 4; 2 pictures too late (waited up to 12 ms); 600 frames");
    }

    #[test]
    fn without_blending_it_says_new_pictures() {
        let mut r = Rates::new("window osu!.exe");
        r.sum = Sum { secs: 5.0, pictures: 300, frames: 300, full: 297, fewest: Some(0), most: 1, slowest: Some(60.0), fastest: 60.0, ..Sum::default() };
        assert_eq!(r.line(1), "frame timing of window osu!.exe over its first 5 s: 60 pictures/s; 99% of frames with a new picture; 0 pictures too late; 300 frames");
    }

    #[test]
    fn a_window_without_frames_is_nothing() {
        let mut r = Rates::new("the main capture");
        r.add(Window::NONE, 4);
        assert!(!r.said);
    }
}
