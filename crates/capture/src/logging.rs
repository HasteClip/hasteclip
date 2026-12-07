//! The log: what HasteClip did and decided, for whoever finds out why
//! something didn't work, from a log someone sent (an issue's
//! `hasteclip.log`). The app's `logfile` says where it's kept.
//!
//! # Logging guide
//!
//! Every crate logs with the `log` crate's macros (`log::info!` and the
//! rest), never `eprintln!`: clippy turns that away outside tests. The
//! logger here puts each line in one shape,
//!
//! ```text
//! 20:22:56.120 INFO  win::hook: game hook: capturing 1920×1080 (shared texture) after 435 ms
//! ```
//!
//! its time to the millisecond (local; the log's first line has the date
//! and the UTC offset, and a new day gets a line of its own), how much it
//! matters, where it's from (the module without its crate: `win::hook` is
//! `capture::win::hook`, `service` the app's), and what happened.
//!
//! How much it matters:
//! - `error!`: something failed that the person will notice or lose: a
//!   clip, a recording or a stream that didn't start or didn't finish, a
//!   crash.
//! - `warn!`: something went wrong that HasteClip worked around, or that
//!   may explain a problem later: a fallback, a retry, frames left out, a
//!   device gone.
//! - `info!`: what HasteClip does and why: what it captures and how,
//!   starts and stops and what asked for them, what's saved where, settings
//!   changed. One line for each thing that happens, never one a frame.
//! - `debug!`, `trace!`: details for looking into one thing, written only
//!   when asked for (below). `trace!` for what comes many times a second.
//!
//! What a line says:
//! - Enough to act on without the code: the values that decided it, the
//!   whole error (`{e:#}`), sizes and rates with their units.
//! - What's private stays out: stream keys and tokens (a destination's
//!   `hide`), window titles, the account. The logger writes the home folder
//!   as `~`.
//! - A state that holds is said when it starts and when it ends, not each
//!   time it's checked; numbers that come again and again (a capture's
//!   rates) are said when something's off, else now and then as a summary.
//!   A line that comes again right after itself is written once, with how
//!   many more times it came.
//!
//! Seeing more: `HASTECLIP_LOG=debug` logs everything of ours from `debug`
//! on; by place, `HASTECLIP_LOG=win::hook=debug,video=trace` (a place
//! covers what's in it: `win` is all of `capture::win`); other crates'
//! (`wgpu_core=info`) the same way, theirs are kept from `warn` on. The
//! older switches still work, each turning on its places' `debug`:
//! `HASTECLIP_DEBUG_VIDEO`, `HASTECLIP_DEBUG_SCRUB`, `HASTECLIP_DEBUG_VOICE`,
//! `HASTECLIP_VOICE_TRACE`, `HASTECLIP_ENCODE_LOG`, `HASTECLIP_BLEND_LOG`,
//! `HASTECLIP_HOOK_LOG`, `HASTECLIP_WGC_LOG`, `HASTECLIP_DUPL_LOG` and
//! `HASTECLIP_CURSOR_LOG`.

// Where the log meets stderr, the one place that writes to it.
#![allow(clippy::print_stderr)]

use std::io::Write;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Our crates: kept from `info` on unless asked otherwise. Every other
/// crate's lines are kept from `warn` on.
const OURS: [&str; 3] = ["hasteclip", "capture", "media"];

/// The thread that writes the app's lines.
const WRITER: &str = "log";

/// Past this many bytes in a session's file, only warnings and errors go in
/// (a bug saying the same thing over and over must not fill the disk), and
/// past `FULL`, nothing more.
const QUIET: u64 = 32 << 20;
const FULL: u64 = 64 << 20;

/// Lines another crate may write a minute: the rest are counted, and said
/// as a number.
const THEIRS_A_MINUTE: u32 = 30;

/// How long [`flush`] waits for the lines said before it to be written.
const FLUSH_WAIT: Duration = Duration::from_secs(1);

/// Start the app's log: from here on, `log`'s lines go to a thread of their
/// own, which writes them to stderr until [`write_to`] says where (the
/// frame pacer can't wait for a file: a line written straight there held it
/// up 43 ms). `spec` says what more to log (`HASTECLIP_LOG`'s, see the
/// guide above). A panic is logged with where it happened, and a crash
/// (Windows' exceptions, Unix's signals) with what it was, before the
/// process ends.
pub fn start(spec: Option<&str>) {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name(WRITER.into()).spawn(move || write_lines(rx));
    if spawned.is_err() {
        return to_stderr();
    }
    let out = Out::Thread(tx);
    let _ = OUT.set(out.clone());
    let logger = Logger { filter: Filter::new(spec), out };
    let max = logger.filter.max();
    let Ok(()) = log::set_boxed_logger(Box::new(logger)) else { return };
    log::set_max_level(max);
    let _ = STARTED.set(());
    std::panic::set_hook(Box::new(panicked));
    native::catch_crashes();
}

/// Lines from here on straight to stderr, written by whoever says them
/// (`eprintln!`, so a test's output shows them): for tests, tools and the
/// app's helper processes. `HASTECLIP_LOG` says what more to log. Does
/// nothing once a log is started.
pub fn to_stderr() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let spec = std::env::var("HASTECLIP_LOG").ok();
        let logger = Logger { filter: Filter::new(spec.as_deref()), out: Out::Stderr };
        let max = logger.filter.max();
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(max);
        }
    });
}

static STARTED: OnceLock<()> = OnceLock::new();

/// Where the app's lines go from here on: into `file`, and to `terminal`
/// (the terminal a build was run from), each where there's one. Before
/// this, they go to stderr.
pub fn write_to(file: Option<std::fs::File>, terminal: Option<std::fs::File>) {
    native::note_targets(file.as_ref(), terminal.as_ref());
    if let Some(Out::Thread(tx)) = logger_out() {
        let _ = tx.send(Msg::To(Sinks { file, terminal: terminal.map(|t| Box::new(t) as Box<dyn Write + Send>), stderr: false }));
    }
}

/// Wait until every line said before this is written (a second at most):
/// before the process ends, so its last lines are in.
pub fn flush() {
    if std::thread::current().name() == Some(WRITER) {
        return;
    }
    if let Some(Out::Thread(tx)) = logger_out() {
        let (done_tx, done_rx) = mpsc::channel();
        if tx.send(Msg::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(FLUSH_WAIT);
        }
    }
}

/// The started logger's way out, to tell it things.
fn logger_out() -> Option<&'static Out> {
    STARTED.get()?;
    OUT.get()
}

/// The started logger's channel, kept apart from it (`log` only hands out
/// `&dyn Log`).
static OUT: OnceLock<Out> = OnceLock::new();

struct Logger {
    filter: Filter,
    out: Out,
}

#[derive(Clone)]
enum Out {
    /// To the writer thread (the app).
    Thread(Sender<Msg>),
    /// Straight to stderr (tests, tools, helpers).
    Stderr,
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= self.filter.level(m.target())
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let line = Line { at: SystemTime::now(), level: r.level(), target: r.target().to_owned(), text: r.args().to_string() };
        match &self.out {
            Out::Thread(tx) => {
                if let Err(mpsc::SendError(Msg::Line(line))) = tx.send(Msg::Line(line)) {
                    // The writer's gone (the process is ending): here, then.
                    eprint!("{}", line.text());
                }
            }
            Out::Stderr => eprint!("{}", line.text()),
        }
    }

    fn flush(&self) {
        flush();
    }
}

/// Which lines are kept: ours from `info` on and other crates' from `warn`
/// on, unless `HASTECLIP_LOG` (and the older switches) say otherwise for
/// some places.
struct Filter {
    /// Each place asked about (a target, or the start of one) and its
    /// level: the longest that fits a line's target decides.
    places: Vec<(String, LevelFilter)>,
    ours: LevelFilter,
    theirs: LevelFilter,
}

impl Filter {
    fn new(spec: Option<&str>) -> Self {
        let mut f = Self { places: Vec::new(), ours: LevelFilter::Info, theirs: LevelFilter::Warn };
        f.add(spec.unwrap_or(""));
        // The switches from before levels, each its places' debug.
        const SWITCHES: [(&str, &str); 10] = [
            ("HASTECLIP_DEBUG_VIDEO", "video,proxy,scrub,viewer,editor,filmstrip,player,gpu_frames,win::decode,win::direct,media::pcm,app"),
            ("HASTECLIP_DEBUG_SCRUB", "scrub=trace"),
            ("HASTECLIP_DEBUG_VOICE", "voice"),
            ("HASTECLIP_VOICE_TRACE", "voice=trace"),
            ("HASTECLIP_ENCODE_LOG", "win,mac::blend"),
            ("HASTECLIP_BLEND_LOG", "win"),
            ("HASTECLIP_HOOK_LOG", "win::changes"),
            ("HASTECLIP_WGC_LOG", "win::d3d"),
            ("HASTECLIP_DUPL_LOG", "win::dupl"),
            ("HASTECLIP_CURSOR_LOG", "cursor"),
        ];
        for (switch, places) in SWITCHES {
            if std::env::var_os(switch).is_some() {
                for place in places.split(',') {
                    f.add(&if place.contains('=') { place.to_owned() } else { format!("{place}=debug") });
                }
            }
        }
        f
    }

    /// Take `spec`'s parts (comma-separated): a level on its own is ours
    /// (`debug`), `place=level` a place's. Anything else (`1`: just the
    /// log file) says nothing about levels.
    fn add(&mut self, spec: &str) {
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('=') {
                Some((place, level)) => {
                    if let Ok(level) = level.trim().parse::<LevelFilter>() {
                        let place = place.trim().to_owned();
                        self.places.retain(|(p, _)| *p != place);
                        self.places.push((place, level));
                    }
                }
                None => {
                    if let Ok(level) = part.parse::<LevelFilter>() {
                        self.ours = level;
                    }
                }
            }
        }
    }

    fn level(&self, target: &str) -> LevelFilter {
        let shown = shown(target);
        let fits = |place: &str| within(target, place) || within(shown, place);
        match self.places.iter().filter(|(p, _)| fits(p)).max_by_key(|(p, _)| p.len()) {
            Some((_, level)) => *level,
            None if ours(target) => self.ours,
            None => self.theirs,
        }
    }

    /// The most any line can be logged at, for `log`'s quick check.
    fn max(&self) -> LevelFilter {
        self.places.iter().map(|(_, l)| *l).chain([self.ours, self.theirs]).max().unwrap_or(LevelFilter::Info)
    }
}

/// Whether `target` is `place` or inside it (`win::hook` is inside `win`).
fn within(target: &str, place: &str) -> bool {
    target.strip_prefix(place).is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

/// Whether a line's from one of our crates.
fn ours(target: &str) -> bool {
    OURS.iter().any(|c| within(target, c))
}

/// A target as the log shows it: our crates' modules without the crate
/// (`capture::win::hook` is `win::hook`, the app's `hasteclip::service` is
/// `service`, its `main.rs` is `app`); others' as they are.
fn shown(target: &str) -> &str {
    if target == "hasteclip" {
        return "app";
    }
    ["hasteclip::", "capture::"].iter().find_map(|p| target.strip_prefix(p)).unwrap_or(target)
}

/// One line said.
struct Line {
    at: SystemTime,
    level: Level,
    target: String,
    text: String,
}

impl Line {
    /// The line as it's written: time, level, place and what it says, a
    /// line of it that's more than one indented under it.
    fn text(&self) -> String {
        let at: chrono::DateTime<chrono::Local> = self.at.into();
        let mut out = format!("{} {:<5} {}: ", at.format("%H:%M:%S%.3f"), self.level, shown(&self.target));
        for (i, line) in hide_home(&self.text).lines().enumerate() {
            if i > 0 {
                out.push_str("\n    ");
            }
            out.push_str(line);
        }
        out.push('\n');
        out
    }

    fn same(&self, other: &Line) -> bool {
        self.level == other.level && self.target == other.target && self.text == other.text
    }
}

/// What the writer thread's told.
enum Msg {
    Line(Line),
    To(Sinks),
    Flush(Sender<()>),
}

/// Where the writer writes.
struct Sinks {
    file: Option<std::fs::File>,
    terminal: Option<Box<dyn Write + Send>>,
    /// To stderr (until it's told where else).
    stderr: bool,
}

/// The writer thread: each line to where it goes, as it comes.
fn write_lines(rx: Receiver<Msg>) {
    let mut w = Writer {
        sinks: Sinks { file: None, terminal: None, stderr: true },
        last: None,
        again: 0,
        again_at: SystemTime::now(),
        day: chrono::Local::now().date_naive(),
        written: 0,
        theirs: Vec::new(),
    };
    loop {
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Msg::Line(line)) => w.line(line),
            Ok(Msg::To(sinks)) => {
                w.said_again();
                // The terminal it was run from stays open for the process.
                if let Some(old) = std::mem::replace(&mut w.sinks, sinks).terminal {
                    std::mem::forget(old);
                }
            }
            Ok(Msg::Flush(done)) => {
                w.said_again();
                w.flush();
                let _ = done.send(());
            }
            Err(RecvTimeoutError::Timeout) => w.said_again(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    w.said_again();
    w.flush();
}

struct Writer {
    sinks: Sinks,
    /// The last line written, and how many times it came again right after.
    last: Option<Line>,
    again: u32,
    again_at: SystemTime,
    /// The day of the last line (a new one gets a line of its own).
    day: chrono::NaiveDate,
    /// Bytes written to this session's file.
    written: u64,
    /// Other crates' lines this minute: by target, when the minute started,
    /// how many came and how many weren't written.
    theirs: Vec<(String, Instant, u32, u32)>,
}

impl Writer {
    fn line(&mut self, line: Line) {
        if self.last.as_ref().is_some_and(|l| l.same(&line)) {
            self.again += 1;
            self.again_at = line.at;
            return;
        }
        self.said_again();
        if !ours(&line.target) && !self.theirs_allowed(&line.target) {
            return;
        }
        let at: chrono::DateTime<chrono::Local> = line.at.into();
        native::note_offset(at.offset().local_minus_utc());
        if at.date_naive() != self.day {
            self.day = at.date_naive();
            self.write(Level::Info, &format!("--- {} ---\n", at.format("%A %Y-%m-%d")));
        }
        self.write(line.level, &line.text());
        self.last = Some(line);
    }

    /// Another crate's line: whether it's within its minute's lines (when
    /// a new minute starts, those left out of the last are said).
    fn theirs_allowed(&mut self, target: &str) -> bool {
        let now = Instant::now();
        let i = match self.theirs.iter().position(|(t, ..)| t == target) {
            Some(i) => i,
            None => {
                self.theirs.push((target.to_owned(), now, 0, 0));
                self.theirs.len() - 1
            }
        };
        let (_, start, n, left_out) = &mut self.theirs[i];
        if now.duration_since(*start) >= Duration::from_secs(60) {
            let said = std::mem::take(left_out);
            (*start, *n) = (now, 0);
            if said > 0 {
                let text = Line { at: SystemTime::now(), level: Level::Warn, target: target.to_owned(), text: format!("({said} more lines from here left out in the minute before)") }.text();
                self.write(Level::Warn, &text);
            }
        }
        let (_, _, n, left_out) = &mut self.theirs[i];
        *n += 1;
        if *n > THEIRS_A_MINUTE {
            *left_out += 1;
            return false;
        }
        true
    }

    /// The last line came again: say how many times, once something else
    /// comes (or it's quiet a while, or the log's flushed).
    fn said_again(&mut self) {
        if self.again == 0 {
            return;
        }
        let Some(last) = &self.last else { return };
        let at: chrono::DateTime<chrono::Local> = self.again_at.into();
        let times = if self.again == 1 { "once more".to_owned() } else { format!("{} more times", self.again) };
        let text = Line { at: self.again_at, level: last.level, target: last.target.clone(), text: format!("(the line above came {times}, the last at {})", at.format("%H:%M:%S%.3f")) }.text();
        let level = last.level;
        self.write(level, &text);
        self.again = 0;
        // What comes next is new, even the same line again.
        self.last = None;
    }

    fn write(&mut self, level: Level, text: &str) {
        if let Some(t) = &mut self.sinks.terminal {
            let _ = t.write_all(text.as_bytes());
        }
        if self.sinks.stderr {
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
        let Some(file) = &mut self.sinks.file else { return };
        let before = self.written;
        if before >= FULL || (before >= QUIET && level > Level::Warn) {
            return;
        }
        if file.write_all(text.as_bytes()).is_ok() {
            self.written += text.len() as u64;
        }
        let note = if self.written >= FULL {
            Some("the log is full: nothing more is written to it this session")
        } else if before < QUIET && self.written >= QUIET {
            Some("the log is big: only warnings and errors are written to it from here on")
        } else {
            None
        };
        if let Some(note) = note {
            let text = Line { at: SystemTime::now(), level: Level::Warn, target: "capture::logging".into(), text: note.into() }.text();
            let _ = file.write_all(text.as_bytes());
        }
    }

    fn flush(&mut self) {
        if let Some(t) = &mut self.sinks.terminal {
            let _ = t.flush();
        }
        if let Some(f) = &mut self.sinks.file {
            let _ = f.flush();
        }
    }
}

/// `text` with the home folder written as `~`: a log is often posted where
/// anyone can read it, and the folder's name is often a person's.
fn hide_home(text: &str) -> std::borrow::Cow<'_, str> {
    static HOMES: OnceLock<Vec<String>> = OnceLock::new();
    let homes = HOMES.get_or_init(|| {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let Some(home) = std::env::var(var).ok().map(|h| h.trim_end_matches(['/', '\\']).to_owned()).filter(|h| h.len() > 3) else { return Vec::new() };
        let mut all = vec![home.clone()];
        if cfg!(windows) {
            all.push(home.replace('\\', "/"));
        }
        all
    });
    let mut out = std::borrow::Cow::Borrowed(text);
    for home in homes {
        let mut at = 0;
        while let Some(found) = find_from(&out, home, at) {
            let end = found + home.len();
            // Only the whole name: not the start of a longer one.
            if out[end..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.') {
                at = end;
                continue;
            }
            let mut s = out.into_owned();
            s.replace_range(found..end, "~");
            at = found + 1;
            out = std::borrow::Cow::Owned(s);
        }
    }
    out
}

/// Where `needle` is in `hay` from byte `from` on: on Windows, whatever its
/// letters' case (paths are said both ways).
fn find_from(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let rest = hay.get(from..)?;
    if cfg!(windows) {
        let (h, n) = (rest.as_bytes(), needle.as_bytes());
        (0..h.len().checked_sub(n.len())? + 1).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n) && rest.is_char_boundary(i)).map(|i| from + i)
    } else {
        rest.find(needle).map(|i| from + i)
    }
}

/// A panic: logged as an error with where it happened and the calls that
/// led to it, then the log's flushed (the process may end right after).
fn panicked(info: &std::panic::PanicHookInfo) {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("without a name");
    let what = info.payload().downcast_ref::<&str>().copied().or_else(|| info.payload().downcast_ref::<String>().map(String::as_str)).unwrap_or("(says nothing)");
    let at = info.location().map_or_else(|| "a place it doesn't say".to_owned(), |l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    let text = format!("panicked on thread {name} at {at}: {what}\ncalls that led to it:\n{}", native::calls());
    // The writer itself: it can't write this, so it's written here.
    if thread.name() == Some(WRITER) {
        let line = Line { at: SystemTime::now(), level: Level::Error, target: "hasteclip::crash".into(), text };
        eprint!("{}", line.text());
        return;
    }
    log::error!(target: "hasteclip::crash", "{text}");
    flush();
}

/// Crashes the process doesn't survive: said in the log by what's safe to
/// do then (no allocating, no locks), straight to its file.
#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// The log file's and the terminal's handles, for a crash to be said in.
    static FILE: AtomicUsize = AtomicUsize::new(0);
    static TERMINAL: AtomicUsize = AtomicUsize::new(0);

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *mut ExceptionRecord,
        address: *mut c_void,
        params: u32,
        info: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut c_void,
    }

    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }

    type Filter = unsafe extern "system" fn(*const ExceptionPointers) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetUnhandledExceptionFilter(filter: Option<Filter>) -> Option<Filter>;
        fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
        fn WriteFile(file: *mut c_void, buf: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
        fn GetLocalTime(time: *mut SystemTime);
        fn GetCurrentThreadId() -> u32;
        fn GetStdHandle(which: u32) -> *mut c_void;
    }

    const STD_ERROR: u32 = -12i32 as u32;
    const FROM_ADDRESS: u32 = 0x4;
    const UNCHANGED_REFCOUNT: u32 = 0x2;

    pub(super) fn catch_crashes() {
        // SAFETY: the filter does only what's safe in a crash.
        unsafe { SetUnhandledExceptionFilter(Some(crashed)) };
    }

    pub(super) fn note_targets(file: Option<&std::fs::File>, terminal: Option<&std::fs::File>) {
        use std::os::windows::io::AsRawHandle;
        FILE.store(file.map_or(0, |f| f.as_raw_handle() as usize), Ordering::Release);
        TERMINAL.store(terminal.map_or(0, |f| f.as_raw_handle() as usize), Ordering::Release);
    }

    pub(super) fn note_offset(_: i32) {}

    /// Text into a buffer on the stack (a crash can't allocate).
    struct Buf {
        bytes: [u8; 3072],
        len: usize,
    }

    impl Buf {
        fn new() -> Self {
            Self { bytes: [0; 3072], len: 0 }
        }

        fn as_str(&self) -> &str {
            std::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
        }
    }

    impl std::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let mut n = s.len().min(self.bytes.len() - self.len);
            while !s.is_char_boundary(n) {
                n -= 1;
            }
            self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }

    /// `address` as the module it's in and how far into it:
    /// `nvwgf2umx.dll+0x1a2b3c`.
    fn place(out: &mut Buf, address: usize) {
        let mut module = std::ptr::null_mut();
        // SAFETY: asks which module holds an address; its count left alone.
        let found = unsafe { GetModuleHandleExW(FROM_ADDRESS | UNCHANGED_REFCOUNT, address as *const c_void, &mut module) } != 0;
        if !found || module.is_null() {
            let _ = write!(out, "{address:#x}");
            return;
        }
        let mut name = [0u16; 260];
        // SAFETY: the buffer and its length match.
        let len = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
        let name = &name[..len.min(name.len())];
        let file = name.rsplit(|&c| c == u16::from(b'\\') || c == u16::from(b'/')).next().unwrap_or(name);
        for c in char::decode_utf16(file.iter().copied()) {
            let _ = out.write_char(c.unwrap_or('?'));
        }
        let _ = write!(out, "+{:#x}", address - module as usize);
    }

    /// The calls that led here, each as the module it's in and how far into
    /// it (a release has no names for them; its symbols turn them into
    /// some).
    fn calls_into(out: &mut Buf, skip: u32) {
        let mut frames = [std::ptr::null_mut::<c_void>(); 40];
        // SAFETY: room for as many as asked.
        let n = unsafe { RtlCaptureStackBackTrace(skip, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        for (i, f) in frames[..n].iter().enumerate() {
            let _ = out.write_str(if i == 0 { "    " } else { " < " });
            place(out, *f as usize);
        }
    }

    pub(super) fn calls() -> String {
        if cfg!(debug_assertions) {
            return std::backtrace::Backtrace::force_capture().to_string();
        }
        let mut out = Buf::new();
        calls_into(&mut out, 3);
        out.as_str().to_owned()
    }

    fn name(code: u32) -> &'static str {
        match code {
            0xC000_0005 => "access violation",
            0xC000_001D => "illegal instruction",
            0xC000_0094 => "integer division by zero",
            0xC000_00FD => "stack overflow",
            0xC000_0409 => "stack buffer overrun (fail fast)",
            0xC000_0374 => "heap corruption",
            0x8000_0003 => "breakpoint",
            0xC000_0006 => "page fault reading a file (in page error)",
            0xC000_0025 => "noncontinuable exception",
            0xE06D_7363 => "C++ exception",
            _ => "exception",
        }
    }

    unsafe extern "system" fn crashed(p: *const ExceptionPointers) -> i32 {
        static ONCE: AtomicBool = AtomicBool::new(false);
        if ONCE.swap(true, Ordering::AcqRel) || p.is_null() {
            return 0;
        }
        let mut out = Buf::new();
        let mut t = SystemTime::default();
        // SAFETY: fills the struct.
        unsafe { GetLocalTime(&mut t) };
        let _ = write!(out, "{:02}:{:02}:{:02}.{:03} ERROR crash: HasteClip crashed: ", t.hour, t.minute, t.second, t.ms);
        // SAFETY: Windows hands the exception's record.
        if let Some(r) = unsafe { (*p).record.as_ref() } {
            let _ = write!(out, "{} ({:#010x}) at ", name(r.code), r.code);
            place(&mut out, r.address as usize);
            if r.code == 0xC000_0005 && r.params >= 2 {
                let how = match r.info[0] {
                    0 => "reading",
                    1 => "writing",
                    8 => "running code at",
                    _ => "touching",
                };
                let _ = write!(out, ", {how} {:#x}", r.info[1]);
            }
        }
        // SAFETY: no arguments.
        let _ = write!(out, ", on thread {}\n    calls that led to it:\n", unsafe { GetCurrentThreadId() });
        calls_into(&mut out, 0);
        let _ = out.write_str("\n");
        say(out.as_str());
        // What was said just before it, if the writer can still write it.
        super::flush();
        0
    }

    fn say(text: &str) {
        let mut targets = [FILE.load(Ordering::Acquire), TERMINAL.load(Ordering::Acquire)];
        if targets == [0, 0] {
            // SAFETY: asks for a handle.
            targets[0] = unsafe { GetStdHandle(STD_ERROR) } as usize;
        }
        for t in targets.into_iter().filter(|&t| t != 0) {
            let mut written = 0;
            // SAFETY: an open handle, and the text's bytes.
            unsafe { WriteFile(t as *mut c_void, text.as_ptr(), text.len() as u32, &mut written, std::ptr::null_mut()) };
        }
    }
}

#[cfg(unix)]
mod native {
    use std::fmt::Write as _;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};

    static FILE: AtomicI32 = AtomicI32::new(-1);
    static TERMINAL: AtomicI32 = AtomicI32::new(-1);
    /// Local time's offset from UTC (seconds), as the writer last saw it: a
    /// crash can't ask for it.
    static OFFSET: AtomicI64 = AtomicI64::new(i64::MIN);

    const SIGNALS: [(libc::c_int, &str); 6] = [
        (libc::SIGSEGV, "SIGSEGV (bad memory access)"),
        (libc::SIGBUS, "SIGBUS (bad memory access)"),
        (libc::SIGILL, "SIGILL (illegal instruction)"),
        (libc::SIGFPE, "SIGFPE (arithmetic error)"),
        (libc::SIGABRT, "SIGABRT (aborted)"),
        (libc::SIGTRAP, "SIGTRAP (trap)"),
    ];

    /// What each signal did before ours: called after ours says the crash.
    static BEFORE: OnceLock<[libc::sigaction; 6]> = OnceLock::new();

    pub(super) fn catch_crashes() {
        if OFFSET.load(Ordering::Acquire) == i64::MIN {
            note_offset(chrono::Local::now().offset().local_minus_utc());
        }
        // SAFETY: zeroed sigactions are valid "nothing"s, filled below.
        let mut before: [libc::sigaction; 6] = unsafe { std::mem::zeroed() };
        for (i, (sig, _)) in SIGNALS.iter().enumerate() {
            // SAFETY: installs a handler that does only what's safe in one,
            // keeping what was there to call after it.
            unsafe {
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = crashed as *const () as usize;
                new.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut new.sa_mask);
                libc::sigaction(*sig, &new, &mut before[i]);
            }
        }
        let _ = BEFORE.set(before);
    }

    pub(super) fn note_targets(file: Option<&std::fs::File>, terminal: Option<&std::fs::File>) {
        use std::os::fd::AsRawFd;
        FILE.store(file.map_or(-1, |f| f.as_raw_fd()), Ordering::Release);
        TERMINAL.store(terminal.map_or(-1, |f| f.as_raw_fd()), Ordering::Release);
    }

    pub(super) fn note_offset(seconds: i32) {
        OFFSET.store(i64::from(seconds), Ordering::Release);
    }

    pub(super) fn calls() -> String {
        std::backtrace::Backtrace::force_capture().to_string()
    }

    /// Text into a buffer on the stack (a signal handler can't allocate).
    struct Buf {
        bytes: [u8; 512],
        len: usize,
    }

    impl std::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let n = s.len().min(self.bytes.len() - self.len);
            self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }

    extern "C" fn crashed(sig: libc::c_int, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
        static ONCE: AtomicBool = AtomicBool::new(false);
        let Some(i) = SIGNALS.iter().position(|(s, _)| *s == sig) else { return };
        if !ONCE.swap(true, Ordering::AcqRel) {
            let mut out = Buf { bytes: [0; 512], len: 0 };
            let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: fills the struct; safe in a signal handler.
            unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) };
            let offset = OFFSET.load(Ordering::Acquire);
            let secs = (now.tv_sec + if offset == i64::MIN { 0 } else { offset }).rem_euclid(86_400);
            let zone = if offset == i64::MIN { " UTC" } else { "" };
            let _ = write!(out, "{:02}:{:02}:{:02}.{:03}{zone} ERROR crash: HasteClip crashed: {}", secs / 3600, secs / 60 % 60, secs % 60, now.tv_nsec / 1_000_000, SIGNALS[i].1);
            if matches!(sig, libc::SIGSEGV | libc::SIGBUS) && !info.is_null() {
                // SAFETY: the kernel hands this signal's info.
                let _ = write!(out, " at address {:#x}", unsafe { fault_address(info) });
            }
            let _ = out.write_str(if cfg!(target_os = "macos") { " (macOS keeps a crash report in Console, under Crash Reports)\n" } else { "\n" });
            let mut targets = [FILE.load(Ordering::Acquire), TERMINAL.load(Ordering::Acquire)];
            if targets == [-1, -1] {
                targets[0] = libc::STDERR_FILENO;
            }
            for fd in targets.into_iter().filter(|&fd| fd >= 0) {
                // SAFETY: write(2) is safe in a signal handler.
                unsafe { libc::write(fd, out.bytes.as_ptr().cast(), out.len) };
            }
        }
        // Then what was there before: Rust's own (a stack overflow said),
        // or the default, which ends the process as the signal would have.
        match BEFORE.get().map(|b| b[i]) {
            Some(before) if before.sa_sigaction != libc::SIG_DFL && before.sa_sigaction != libc::SIG_IGN => {
                if before.sa_flags & libc::SA_SIGINFO != 0 {
                    // SAFETY: it was installed as this kind of handler.
                    let f: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) = unsafe { std::mem::transmute(before.sa_sigaction) };
                    f(sig, info, context);
                } else {
                    // SAFETY: it was installed as this kind of handler.
                    let f: extern "C" fn(libc::c_int) = unsafe { std::mem::transmute(before.sa_sigaction) };
                    f(sig);
                }
            }
            _ => {
                // SAFETY: back to the default, which ends the process when
                // the fault happens again (or the abort goes on).
                unsafe {
                    let mut dfl: libc::sigaction = std::mem::zeroed();
                    dfl.sa_sigaction = libc::SIG_DFL;
                    libc::sigaction(sig, &dfl, std::ptr::null_mut());
                    if !matches!(sig, libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGFPE) {
                        libc::raise(sig);
                    }
                }
            }
        }
    }

    /// The address a bad memory access was at.
    unsafe fn fault_address(info: *mut libc::siginfo_t) -> usize {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: the caller hands the signal's info.
            unsafe { (*info).si_addr() as usize }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: the caller hands the signal's info.
            unsafe { (*info).si_addr as usize }
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod native {
    pub(super) fn catch_crashes() {}
    pub(super) fn note_targets(_: Option<&std::fs::File>, _: Option<&std::fs::File>) {}
    pub(super) fn note_offset(_: i32) {}
    pub(super) fn calls() -> String {
        std::backtrace::Backtrace::force_capture().to_string()
    }
}

/// A thing that's looked at again and again (a check, a device): told in
/// the log when it changes, not each time, with how the state before it
/// went.
pub struct Changes<T> {
    last: Option<(T, Instant, u32)>,
}

impl<T> Default for Changes<T> {
    fn default() -> Self {
        Self { last: None }
    }
}

/// What [`Changes::now`] found.
#[derive(Debug)]
pub enum Change<T> {
    /// As it was: nothing to tell.
    Same,
    /// The first time it's looked at.
    First,
    /// It was this, so long, this many times.
    From(T, Before),
}

impl<T: PartialEq> Changes<T> {
    /// It's `now`.
    pub fn now(&mut self, now: T) -> Change<T> {
        if let Some((last, _, times)) = &mut self.last
            && *last == now
        {
            *times += 1;
            return Change::Same;
        }
        match self.last.replace((now, Instant::now(), 1)) {
            Some((was, since, times)) => Change::From(was, Before { lasted: since.elapsed(), times }),
            None => Change::First,
        }
    }
}

/// How a state that ended went ([`Changes::now`]).
#[derive(Debug, Clone, Copy)]
pub struct Before {
    pub lasted: Duration,
    /// How many times it was found (1: just once).
    pub times: u32,
}

impl std::fmt::Display for Before {
    /// "for 42 min 0 s, 21 times".
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "for {}", Ago(self.lasted))?;
        if self.times > 1 {
            write!(f, ", {} times", self.times)?;
        }
        Ok(())
    }
}

/// A length of time as the log says it: "850 ms", "4.2 s", "12 min",
/// "3 h 5 min".
pub struct Ago(pub Duration);

impl std::fmt::Display for Ago {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let s = self.0.as_secs_f64();
        match s {
            _ if s < 1.0 => write!(f, "{} ms", self.0.as_millis()),
            _ if s < 60.0 => write!(f, "{s:.1} s"),
            _ if s < 3600.0 => write!(f, "{} min {} s", s as u64 / 60, s as u64 % 60),
            _ => write!(f, "{} h {} min", s as u64 / 3600, s as u64 / 60 % 60),
        }
    }
}

/// A file size as the log says it: "812 KB", "45.3 MB", "2.10 GB".
pub struct Bytes(pub u64);

impl std::fmt::Display for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let b = self.0 as f64;
        match self.0 {
            n if n < 1_000 => write!(f, "{n} B"),
            n if n < 1_000_000 => write!(f, "{:.0} KB", b / 1e3),
            n if n < 1_000_000_000 => write!(f, "{:.1} MB", b / 1e6),
            _ => write!(f, "{:.2} GB", b / 1e9),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_levels() {
        let f = Filter::new(Some("debug,win::hook=trace,wgpu_core=info,stream=warn"));
        assert_eq!(f.level("capture::win::hook"), LevelFilter::Trace);
        assert_eq!(f.level("capture::win::hook::more"), LevelFilter::Trace);
        assert_eq!(f.level("capture::win"), LevelFilter::Debug, "ours, as a level on its own says");
        assert_eq!(f.level("capture::stream"), LevelFilter::Warn);
        assert_eq!(f.level("hasteclip::service"), LevelFilter::Debug);
        assert_eq!(f.level("wgpu_core::device"), LevelFilter::Info);
        assert_eq!(f.level("naga::front"), LevelFilter::Warn, "others' from warn on");
        assert_eq!(f.level("capture::win::hooks"), LevelFilter::Debug, "a place is a whole name");
        assert_eq!(f.max(), LevelFilter::Trace);
        let plain = Filter::new(Some("1"));
        assert_eq!(plain.level("media"), LevelFilter::Info);
        assert_eq!(plain.max(), LevelFilter::Info);
    }

    #[test]
    fn targets_as_shown() {
        assert_eq!(shown("capture::win::hook"), "win::hook");
        assert_eq!(shown("hasteclip::service"), "service");
        assert_eq!(shown("hasteclip"), "app");
        assert_eq!(shown("media"), "media");
        assert_eq!(shown("wgpu_hal::dx12"), "wgpu_hal::dx12");
        assert!(ours("media") && ours("hasteclip::crash") && !ours("capturex") && !ours("wgpu_core"));
    }

    #[test]
    fn a_line_and_its_more_lines() {
        let line = Line { at: SystemTime::now(), level: Level::Warn, target: "capture::win::hook".into(), text: "first\nsecond".into() };
        let text = line.text();
        let (head, rest) = text.split_once(' ').unwrap();
        assert_eq!(head.len(), "12:34:56.789".len());
        assert_eq!(rest, "WARN  win::hook: first\n    second\n");
    }

    #[test]
    fn the_home_folder_is_a_tilde() {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let Ok(home) = std::env::var(var) else { return };
        let home = home.trim_end_matches(['/', '\\']).to_owned();
        if home.len() <= 3 {
            return;
        }
        let text = format!("saved {home}{}clip.mp4, not {home}x", std::path::MAIN_SEPARATOR);
        let hidden = hide_home(&text);
        assert_eq!(hidden, format!("saved ~{}clip.mp4, not {home}x", std::path::MAIN_SEPARATOR));
        if cfg!(windows) {
            assert_eq!(hide_home(&home.to_uppercase()), "~");
        }
    }

    #[test]
    fn changes_are_told_once() {
        let mut c = Changes::default();
        assert!(matches!(c.now("403"), Change::First));
        assert!(matches!(c.now("403"), Change::Same));
        assert!(matches!(c.now("403"), Change::Same));
        let Change::From(was, before) = c.now("ok") else { panic!("a change") };
        assert_eq!((was, before.times), ("403", 3));
    }

    #[test]
    fn sizes_and_times_in_words() {
        assert_eq!(Bytes(812_000).to_string(), "812 KB");
        assert_eq!(Bytes(45_300_000).to_string(), "45.3 MB");
        assert_eq!(Ago(Duration::from_millis(850)).to_string(), "850 ms");
        assert_eq!(Ago(Duration::from_secs_f64(4.24)).to_string(), "4.2 s");
        assert_eq!(Ago(Duration::from_secs(12 * 60 + 5)).to_string(), "12 min 5 s");
        assert_eq!(Ago(Duration::from_secs(3 * 3600 + 5 * 60)).to_string(), "3 h 5 min");
    }
}

/// A job done in steps that mustn't hang (stopping a capture): their
/// times said in one line once it's done, and the step it's on said if
/// it's still at it after a while (a frozen stop, or quit, then says
/// where). Used by Windows' stop so far.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Steps {
    /// Where it's said from (`module_path!()`).
    target: &'static str,
    what: &'static str,
    started: Instant,
    done: Vec<(&'static str, Duration)>,
    /// The step under way (an index into `names`), and whether all are done.
    at: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
    names: &'static [&'static str],
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Steps {
    /// `what` ("stopping capture") in steps `names`, in order; said if it's
    /// still at one after `patience`.
    pub(crate) fn start(target: &'static str, what: &'static str, names: &'static [&'static str], patience: Duration) -> Self {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let at = std::sync::Arc::new(AtomicUsize::new(0));
        let finished = std::sync::Arc::new(AtomicBool::new(false));
        let (at2, finished2) = (at.clone(), finished.clone());
        let _ = std::thread::Builder::new().name("steps".into()).spawn(move || {
            let until = Instant::now() + patience;
            while Instant::now() < until {
                if finished2.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !finished2.load(Ordering::Acquire) {
                let step = names.get(at2.load(Ordering::Acquire)).copied().unwrap_or("its last step");
                log::warn!(target: target, "{what}: still waiting for {step} after {}", Ago(patience));
            }
        });
        Self { target, what, started: Instant::now(), done: Vec::new(), at, finished, names }
    }

    /// The step under way is done.
    pub(crate) fn step(&mut self) {
        let i = self.done.len();
        if let Some(name) = self.names.get(i) {
            self.done.push((name, self.started.elapsed()));
        }
        self.at.store(i + 1, std::sync::atomic::Ordering::Release);
    }

    /// All done: "stopping capture took 105 ms (the frame pacer 20 ms,
    /// video capture 37 ms, ...)", each step's time counted from the start.
    pub(crate) fn finish(self) {
        self.finished.store(true, std::sync::atomic::Ordering::Release);
        let each: Vec<String> = self.done.iter().map(|(n, t)| format!("{n} {}", t.as_millis())).collect();
        log::info!(target: self.target, "{} took {} (ms since it started: {})", self.what, Ago(self.started.elapsed()), each.join(", "));
    }
}

/// A web address as the log may show it: where it is, without its path or
/// query, which for an overlay (an alert box, a chat) often carry its
/// owner's secret token: "https://streamlabs.com/…".
pub fn site(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return "(an address)".to_owned() };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Never a name and password written into it.
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let more = if rest.len() > authority.len() { "/…" } else { "" };
    format!("{scheme}://{host}{more}")
}

#[cfg(test)]
mod site_tests {
    #[test]
    fn an_address_without_its_secrets() {
        assert_eq!(super::site("https://streamlabs.com/alert-box/v3/ABCDEF123"), "https://streamlabs.com/…");
        assert_eq!(super::site("https://user:pw@example.com"), "https://example.com");
        assert_eq!(super::site("not an address"), "(an address)");
    }
}
