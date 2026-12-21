use std::time::{Duration, Instant};

/// A window can disappear temporarily during a resolution change or a launcher handoff.
const GRACE: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct Idle {
    absent_since: Option<Instant>,
    pub waiting: bool,
}

#[derive(Debug, PartialEq)]
pub enum Action { None, Pause, Resume }

impl Idle {
    /// Only resume a buffer we stopped ourselves. An unknown window list
    /// never counts as evidence that the last window has gone away.
    pub fn step(&mut self, now: Instant, open: Option<bool>, clipping: bool, saving: bool) -> Action {
        if clipping {
            self.waiting = false;
        }
        if open != Some(false) || !clipping {
            self.absent_since = None;
        }
        if open == Some(true) && std::mem::take(&mut self.waiting) {
            return Action::Resume;
        }
        if open == Some(false) && clipping {
            let since = self.absent_since.get_or_insert(now);
            if !saving && now.duration_since(*since) >= GRACE {
                self.waiting = true;
                self.absent_since = None;
                return Action::Pause;
            }
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waits_for_exit_defers_during_save_and_resumes_once() {
        let mut idle = Idle::default();
        let t = Instant::now();
        assert_eq!(idle.step(t, Some(false), true, false), Action::None);
        assert_eq!(idle.step(t + GRACE, Some(false), true, true), Action::None);
        assert_eq!(idle.step(t + GRACE, Some(false), true, false), Action::Pause);
        assert_eq!(idle.step(t + GRACE, None, false, false), Action::None);
        assert_eq!(idle.step(t + GRACE, Some(true), false, false), Action::Resume);
        assert_eq!(idle.step(t + GRACE, Some(true), false, false), Action::None);
    }
    #[test]
    fn switching_windows_resets_the_timer() {
        let t = Instant::now();
        let mut idle = Idle::default();
        for (secs, present) in [(0,false),(10,true),(11,false),(20,false),(21,true)] {
            assert_eq!(idle.step(t + Duration::from_secs(secs), Some(present), true, false), Action::None);
        }
    }
    #[test]
    fn manual_stop_cancels_wait() {
        let mut idle = Idle::default();
        let t = Instant::now();
        idle.step(t, Some(false), true, false);
        assert_eq!(idle.step(t + GRACE, Some(false), true, false), Action::Pause);
        idle = Idle::default();
        assert_eq!(idle.step(t + GRACE, Some(true), false, false), Action::None);
    }
}
