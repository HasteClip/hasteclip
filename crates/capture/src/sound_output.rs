//! A sound output that stays open on the default output device through
//! device changes: what the player plays through (the app's `player`), and
//! what "Listen" plays a microphone through ([`crate::monitor`]; on Linux
//! PipeWire moves its stream to the new default by itself).
//!
//! A stream on the default device stops when that device goes away
//! (Bluetooth headphones drop their stereo endpoint when something opens
//! their mic, or go to another device), or has to be opened again when
//! another device becomes the default. A thread of the output's own ([`Kept`])
//! keeps its stream ([`keep`]): it opens it again, on the default, and while
//! that fails, tries again now and then.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// What a stream tells its keeper ([`keep`]).
pub enum Wake {
    /// The stream opened `n`th reported this (cpal says it from the
    /// stream's own thread, which mustn't wait on the log).
    Error(u64, cpal::Error),
    /// Let go of the stream, and end.
    Stop,
}

/// When a stream last called back, playing or not: one that stops calling
/// back is opened again ([`Keeping::silent`]). Its callback says so, every
/// time ([`Heard::now`]).
#[derive(Debug, Default)]
pub struct Heard(AtomicU64);

impl Heard {
    /// It called back just now.
    pub fn now(&self) {
        self.0.store(clock_us() as u64, Ordering::Relaxed);
    }

    /// When it last called back ([`clock_us`]); 0: never.
    pub fn at(&self) -> f64 {
        self.0.load(Ordering::Relaxed) as f64
    }
}

/// µs since the first look at this clock: what [`Heard`] goes by.
pub fn clock_us() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1e6
}

/// How [`keep`] goes about it.
#[derive(Debug, Clone, Copy)]
pub struct Keeping {
    /// How often it looks at the stream.
    pub look: Duration,
    /// A stream that hasn't called back for this long has stopped (cpal
    /// doesn't always say: a WASAPI stream whose device went away can wait
    /// for its next buffer forever). Callbacks come every 10-100 ms on
    /// every system, playing or not.
    pub silent: Duration,
    /// After an output that wouldn't open (or opened and never called
    /// back): the first wait before the next try, doubling up to `most`.
    pub retry: Duration,
    pub most: Duration,
    /// An output that has opened before says why it won't open again only
    /// once it's failed this long: a device changing over opens again in a
    /// moment, without the words saying there's no sound flashing up (and
    /// what's under them jumping). One that never opened says it at once.
    pub quiet: Duration,
}

pub const KEEPING: Keeping = Keeping {
    look: Duration::from_millis(250),
    silent: Duration::from_secs(3),
    retry: Duration::from_millis(250),
    most: Duration::from_secs(5),
    quiet: Duration::from_secs(1),
};

/// The error callback [`keep`] hands each stream it opens.
pub type Errors = Box<dyn FnMut(cpal::Error) + Send + 'static>;

/// A sound output kept open by a thread of its own ([`keep`]). Dropped, it
/// stops: its thread lets go of the stream (at once, unless it's opening
/// one just then).
pub struct Kept {
    tell: Sender<Wake>,
}

impl Kept {
    /// Keep an output open: `open(n, errors)` opens the `n`th stream (with
    /// `errors` as its error callback), on this thread, and says what it
    /// opened (for the log); its callbacks say so to `heard`. `report` is
    /// told why there's no sound (`None` once there is again), as it
    /// changes. `name` is what the log calls it.
    pub fn start<S: 'static>(
        name: &'static str,
        heard: Arc<Heard>,
        mut open: impl FnMut(u64, Errors) -> Result<(S, String), String> + Send + 'static,
        report: impl FnMut(Option<&str>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tell, wake) = mpsc::channel();
        let errors = tell.clone();
        std::thread::Builder::new().name(name.into()).spawn(move || {
            let open = |n: u64| {
                let errors = errors.clone();
                open(n, Box::new(move |e| {
                    let _ = errors.send(Wake::Error(n, e));
                }))
            };
            keep(name, &heard, &wake, KEEPING, open, report);
        })?;
        Ok(Self { tell })
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let _ = self.tell.send(Wake::Stop);
    }
}

#[cfg(test)]
impl Kept {
    /// Tell it its `n`th stream stopped, as cpal would.
    pub(crate) fn stopped(&self, n: u64, kind: cpal::ErrorKind) {
        let _ = self.tell.send(Wake::Error(n, cpal::Error::new(kind)));
    }
}

/// Keep a sound output open until told to stop (on `wake`): open it with
/// `open(n)` (the `n`th stream; its errors come back on `wake` as
/// [`Wake::Error`]`(n, ..)`; its callbacks say so to `heard`), and open it
/// again when it stops working. `report`: why there's no sound, as that
/// changes (`None`: there is). `name`: what the log calls it.
///
/// Every error cpal reports has it opened again but a dropout (`Xrun`),
/// the default device changing with the stream following it
/// (`DeviceChanged`, macOS) and real-time priority refused: the others end
/// the stream, or say it must be opened again. Windows says the latter
/// whenever the default device changes, as it does when AirPods' mic opens:
/// their stereo endpoint goes, and a stream on it stops calling back.
/// Linux (ALSA) and macOS say "not available" when the device is gone (on
/// macOS, the default, with none to take its place).
pub fn keep<S>(name: &str, heard: &Heard, wake: &Receiver<Wake>, keeping: Keeping, mut open: impl FnMut(u64) -> Result<(S, String), String>, mut report: impl FnMut(Option<&str>)) {
    // The stream, which it is, and when it opened (µs, `clock_us`).
    let mut stream: Option<(u64, S, f64)> = None;
    let mut opened = 0u64;
    let mut next_try = Instant::now();
    // Before the try after one that fails: 0 while the output works.
    let mut wait = Duration::ZERO;
    // The last stream was let go of: say so when one's open again.
    let mut lost = false;
    // The last failure to open logged, to log each once.
    let mut said = String::new();
    // What `report` was last told.
    let mut reported: Option<String> = None;
    // A stream has opened; since when opening has failed, if it is.
    let mut ever = false;
    let mut failing_since: Option<Instant> = None;
    let backoff = |wait: &mut Duration| {
        *wait = (*wait * 2).clamp(keeping.retry, keeping.most);
        *wait
    };
    loop {
        if stream.is_none() && Instant::now() >= next_try {
            opened += 1;
            match open(opened) {
                Ok((s, what)) => {
                    if std::mem::take(&mut lost) {
                        eprintln!("{} {name}: open again, on {what}", clock_time());
                    }
                    said.clear();
                    (ever, failing_since) = (true, None);
                    stream = Some((opened, s, clock_us()));
                    if reported.take().is_some() {
                        report(None);
                    }
                }
                Err(e) => {
                    if e != said {
                        eprintln!("{} {name}: {e}", clock_time());
                        said = e.clone();
                    }
                    next_try = Instant::now() + backoff(&mut wait);
                    let since = *failing_since.get_or_insert_with(Instant::now);
                    if (!ever || since.elapsed() >= keeping.quiet) && reported.as_deref() != Some(e.as_str()) {
                        report(Some(&e));
                        reported = Some(e);
                    }
                }
            }
        }
        let timeout = match stream {
            Some(_) => keeping.look,
            None => next_try.saturating_duration_since(Instant::now()).min(keeping.look),
        };
        let why = match wake.recv_timeout(timeout) {
            Ok(Wake::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Wake::Error(n, e)) if stream.as_ref().is_some_and(|(m, ..)| *m == n) => match e.kind() {
                cpal::ErrorKind::Xrun => continue,
                cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied => {
                    eprintln!("{} {name}: {e}", clock_time());
                    continue;
                }
                _ => format!("stopped ({e})"),
            },
            // An earlier stream's, let go of already.
            Ok(Wake::Error(..)) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let Some((_, _, at)) = &stream else { continue };
                if clock_us() - heard.at().max(*at) < keeping.silent.as_secs_f64() * 1e6 {
                    continue;
                }
                format!("stopped calling back for {} s", keeping.silent.as_secs_f64())
            }
        };
        // Let go of it here (cpal waits for its thread: never from its
        // own callbacks), and open it again on the default device: at once
        // if it worked, later and later if it never called back (one that
        // stops as it opens isn't opened over and over without a pause).
        let worked = stream.take().is_some_and(|(_, _, at)| heard.at() > at);
        next_try = Instant::now()
            + if worked {
                wait = Duration::ZERO;
                wait
            } else {
                backoff(&mut wait)
            };
        eprintln!("{} {name} {why}. Opening it again on the default device.", clock_time());
        lost = true;
    }
}

/// The time of day, for the log.
fn clock_time() -> impl std::fmt::Display {
    chrono::Local::now().format("%H:%M:%S")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU32;

    /// Wait (up to 2 s) until `done`.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let t = Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(2), "{what}: not after 2 s");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Stands in for a sound output's stream: counts those let go of.
    struct FakeStream(Arc<AtomicU32>);

    impl Drop for FakeStream {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    const QUICK: Keeping = Keeping {
        look: Duration::from_millis(5),
        silent: Duration::from_secs(60),
        retry: Duration::from_millis(20),
        most: Duration::from_millis(80),
        quiet: Duration::from_millis(150),
    };

    /// A [`keep`] running on a thread with [`FakeStream`]s.
    struct Keeper {
        tell: Sender<Wake>,
        thread: Option<std::thread::JoinHandle<()>>,
        heard: Arc<Heard>,
        opened: Arc<AtomicU32>,
        closed: Arc<AtomicU32>,
        /// What it last reported.
        error: Arc<Mutex<Option<String>>>,
    }

    impl Keeper {
        /// Opening on the tries (counted from 1) that `opens` says do,
        /// failing on the others.
        fn start(keeping: Keeping, opens: impl Fn(u32) -> bool + Send + 'static) -> Self {
            let (tell, wake) = mpsc::channel();
            let (heard, opened, closed, error) = (Arc::new(Heard::default()), Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)), Arc::new(Mutex::new(None)));
            let thread = {
                let (heard, opened, closed, error) = (heard.clone(), opened.clone(), closed.clone(), error.clone());
                let mut tries = 0;
                std::thread::spawn(move || {
                    let open = |_: u64| {
                        tries += 1;
                        if !opens(tries) {
                            return Err("no audio output device".to_owned());
                        }
                        opened.fetch_add(1, Ordering::SeqCst);
                        Ok((FakeStream(closed.clone()), "a fake output".to_owned()))
                    };
                    keep("test output", &heard, &wake, keeping, open, |e| *error.lock().unwrap() = e.map(str::to_owned));
                })
            };
            Self { tell, thread: Some(thread), heard, opened, closed, error }
        }

        fn error(&self, n: u64, kind: cpal::ErrorKind) {
            self.tell.send(Wake::Error(n, cpal::Error::new(kind))).unwrap();
        }

        fn opened(&self) -> u32 {
            self.opened.load(Ordering::SeqCst)
        }

        fn closed(&self) -> u32 {
            self.closed.load(Ordering::SeqCst)
        }

        fn reported(&self) -> Option<String> {
            self.error.lock().unwrap().clone()
        }

        fn stop(mut self) {
            self.tell.send(Wake::Stop).unwrap();
            self.thread.take().unwrap().join().unwrap();
        }
    }

    /// A stream that says it's stopped (its device gone) or must be opened
    /// again (the default device changed) is let go of and opened again; a
    /// dropout, the default changing with the stream following it, or an
    /// error from a stream let go of already changes nothing. Told to stop,
    /// it lets go of the stream.
    #[test]
    fn a_stream_that_stops_is_opened_again() {
        let k = Keeper::start(QUICK, |_| true);
        wait_until("opened", || k.opened() == 1);
        k.error(1, cpal::ErrorKind::Xrun);
        k.error(1, cpal::ErrorKind::DeviceChanged);
        k.error(1, cpal::ErrorKind::RealtimeDenied);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!((k.opened(), k.closed()), (1, 0), "plays on through those");
        k.error(1, cpal::ErrorKind::StreamInvalidated);
        wait_until("opened again", || k.opened() == 2);
        assert_eq!(k.closed(), 1);
        k.error(1, cpal::ErrorKind::DeviceNotAvailable);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(k.opened(), 2, "the first stream's error, after it was let go of");
        k.error(2, cpal::ErrorKind::DeviceNotAvailable);
        wait_until("opened a third time", || k.opened() == 3);
        assert_eq!(k.reported(), None);
        let closed = k.closed.clone();
        k.stop();
        assert_eq!(closed.load(Ordering::SeqCst), 3, "every stream let go of");
    }

    /// An output that won't open (no device) is tried again, later and
    /// later, and says why meanwhile; once it opens, it says nothing.
    #[test]
    fn an_output_that_wont_open_is_tried_again() {
        let started = Instant::now();
        let k = Keeper::start(QUICK, |n| n > 3);
        wait_until("says why", || k.reported().is_some());
        assert_eq!(k.reported().as_deref(), Some("no audio output device"));
        wait_until("opened", || k.opened() == 1);
        // Tried again after 20, 40 and 80 ms.
        assert!(started.elapsed() >= Duration::from_millis(140), "after {:?}", started.elapsed());
        wait_until("says nothing", || k.reported().is_none());
        k.stop();
    }

    /// A stream that stops calling back without a word (cpal doesn't always
    /// say) is opened again; one that keeps calling back isn't.
    #[test]
    fn a_stream_that_stops_calling_back_is_opened_again() {
        let k = Keeper::start(Keeping { silent: Duration::from_millis(150), ..QUICK }, |_| true);
        wait_until("opened", || k.opened() == 1);
        // Its callbacks, every 10 ms for 0.4 s.
        for _ in 0..40 {
            k.heard.now();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(k.opened(), 1, "called back all along");
        wait_until("opened again", || k.opened() == 2);
        assert_eq!(k.closed(), 1);
        k.stop();
    }

    /// An output that worked and won't open again for a moment (a device
    /// changing over) says nothing; one that keeps failing longer than
    /// `quiet` (150 ms here) says why.
    #[test]
    fn a_reopen_that_fails_a_moment_says_nothing() {
        // Fails twice, 20 and 60 ms after it stopped; opens at 140 ms.
        let k = Keeper::start(QUICK, |n| n == 1 || n >= 4);
        wait_until("opened", || k.opened() == 1);
        k.error(1, cpal::ErrorKind::StreamInvalidated);
        wait_until("opened again", || {
            assert_eq!(k.reported(), None, "said why for a moment's failure");
            k.opened() == 2
        });
        k.stop();
        // Never opens again.
        let k = Keeper::start(QUICK, |n| n == 1);
        wait_until("opened", || k.opened() == 1);
        let lost = Instant::now();
        k.error(1, cpal::ErrorKind::DeviceNotAvailable);
        wait_until("says why", || k.reported().is_some());
        assert!(lost.elapsed() >= Duration::from_millis(150), "said after {:?}", lost.elapsed());
        k.stop();
    }

    /// A real output (the default device, silent) told its stream stopped,
    /// as cpal tells it when the device goes away or, on Windows, the
    /// default changes: it lets go of it and opens another on the default
    /// device, which calls back.
    #[test]
    #[ignore = "needs a sound output"]
    fn a_real_output_opens_again() {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let heard = Arc::new(Heard::default());
        let called = heard.clone();
        let kept = Kept::start(
            "test output",
            heard.clone(),
            move |_, errors| {
                let device = cpal::default_host().default_output_device().ok_or("no audio output device")?;
                let config = device.default_output_config().map_err(|e| e.to_string())?;
                let called = called.clone();
                let stream = device
                    .build_output_stream::<f32, _, _>(
                        config.config(),
                        move |out: &mut [f32], _| {
                            out.fill(0.0);
                            called.now();
                        },
                        errors,
                        Some(Duration::from_secs(5)),
                    )
                    .map_err(|e| e.to_string())?;
                stream.play().map_err(|e| e.to_string())?;
                Ok((stream, format!("{device}")))
            },
            |_| {},
        )
        .unwrap();
        wait_until("it calls back", || heard.at() > 0.0);
        kept.stopped(1, cpal::ErrorKind::StreamInvalidated);
        // Let go of at once, on its thread: what calls back from here on is
        // the stream opened in its place.
        std::thread::sleep(Duration::from_millis(100));
        let since = heard.at();
        wait_until("the new stream calls back", || heard.at() > since);
    }

    /// [`Kept`] runs `open` on its own thread, hands each stream an error
    /// callback that reaches it, and stops when dropped.
    #[test]
    fn kept_opens_again_on_its_streams_errors_and_stops_when_dropped() {
        let (opened, closed) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let callbacks: Arc<Mutex<Vec<Errors>>> = Default::default();
        let kept = {
            let (opened, closed, callbacks) = (opened.clone(), closed.clone(), callbacks.clone());
            Kept::start(
                "test output",
                Arc::new(Heard::default()),
                move |_, errors| {
                    opened.fetch_add(1, Ordering::SeqCst);
                    callbacks.lock().unwrap().push(errors);
                    Ok((FakeStream(closed.clone()), "a fake output".to_owned()))
                },
                |_| {},
            )
            .unwrap()
        };
        wait_until("opened", || opened.load(Ordering::SeqCst) == 1);
        // What cpal does when the device goes: the stream's error callback.
        {
            let mut callbacks = callbacks.lock().unwrap();
            (callbacks[0])(cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        }
        wait_until("opened again", || opened.load(Ordering::SeqCst) == 2);
        drop(kept);
        wait_until("let go of", || closed.load(Ordering::SeqCst) == 2);
    }
}
