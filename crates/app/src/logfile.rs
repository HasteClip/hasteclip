//! The app's log file: where it's kept, and what it starts with. How lines
//! are written, and what goes in them, is `capture::logging`'s (its
//! "Logging guide").
//!
//! A release build on Windows has no console, and an app started from the
//! menu or Finder on Linux and macOS has nowhere to print: the log goes to
//! a file, for someone to send when something doesn't work.
//!
//! - Windows: `%LOCALAPPDATA%\hasteclip\logs\hasteclip.log`
//! - macOS: `~/Library/Logs/HasteClip/hasteclip.log` (Console shows it too)
//! - Linux: `~/.local/share/hasteclip/logs/hasteclip.log`
//!
//! Each HasteClip that runs starts it afresh; the four sessions before are
//! kept beside it, the last as `hasteclip.previous.log`, older ones as
//! `hasteclip.previous-2.log` to `-4` (a launch that only installs an
//! update and starts the new version is a session too, so one wasn't
//! enough: issue #95's previous log was one line). A launch that only shows
//! the one running leaves the logs alone (see `main`). A development build
//! logs to the terminal it runs in, and to the file too with
//! `HASTECLIP_LOG` (which can also ask for more: see the guide); a
//! development test instance (`HASTECLIP_SETTINGS` and the like) to its own
//! folder, `logs/test-instance`, leaving the installed app's logs alone.
//!
//! Its first lines say what HasteClip it is and what it runs on, and
//! everything a report would ask (see [`header`]).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The sessions kept: this one and the four before.
const KEPT: usize = 5;

pub fn dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return dirs::home_dir().map(|h| h.join("Library").join("Logs").join("HasteClip"));
    #[allow(unreachable_code)]
    dirs::data_local_dir().map(|d| d.join("hasteclip").join("logs"))
}

/// The file of the session `back` sessions ago (0: this one).
fn file_name(back: usize) -> String {
    match back {
        0 => "hasteclip.log".into(),
        1 => "hasteclip.previous.log".into(),
        n => format!("hasteclip.previous-{n}.log"),
    }
}

/// The file this HasteClip logs to, once it does (a release build; a
/// development build with `HASTECLIP_LOG`).
static CURRENT: OnceLock<PathBuf> = OnceLock::new();

pub fn current() -> Option<&'static Path> {
    CURRENT.get().map(PathBuf::as_path)
}

/// Start this session's file: the sessions before move back a place (the
/// oldest goes), the log's lines go into it (and still to the terminal it
/// was run from, if it was), and so does whatever else is written to
/// stderr (a library's own complaints, a crash Rust says itself). A test
/// instance's go in a folder of their own.
pub fn start(test_instance: bool) {
    let Some(dir) = dir().map(|d| if test_instance { d.join("test-instance") } else { d }) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for back in (1..KEPT).rev() {
        let _ = std::fs::rename(dir.join(file_name(back - 1)), dir.join(file_name(back)));
    }
    let path = dir.join(file_name(0));
    // Appended to, from here and from stderr's thread, a line at a time.
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
    let _ = file.set_len(0);
    let terminal = stderr_into(&file);
    capture::logging::write_to(file.try_clone().ok(), terminal);
    let _ = CURRENT.set(path);
}

/// Send what's written to stderr into `file` too: what the terminal it went
/// to is, if any (Windows: the log takes stderr over, so `eprintln!` and a
/// crash Rust says itself go to the file).
#[cfg(windows)]
fn stderr_into(file: &std::fs::File) -> Option<std::fs::File> {
    use std::os::windows::io::{FromRawHandle, IntoRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, SetStdHandle};
    // A release build has no console of its own, but one run from a
    // terminal (`cargo run --release`) is handed the terminal's.
    // SAFETY: only asks which handle stderr has.
    let before = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.ok().filter(|h| !h.is_invalid() && !h.0.is_null());
    // Rust's stderr asks Windows for the handle on every write: this takes
    // it over from here on. Kept open for the life of the process.
    let handle = HANDLE(file.try_clone().ok()?.into_raw_handle());
    // SAFETY: a valid, open file handle, never closed.
    unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) }.ok()?;
    // SAFETY: stderr's handle at launch, kept open for the process (the
    // log never lets go of it).
    before.map(|h| unsafe { std::fs::File::from_raw_handle(h.0) })
}

/// Send what's written to stderr into `file` too, still printing it where it
/// went (a terminal, when started from one): stderr becomes a pipe, read by
/// a thread that writes each piece to both. What the terminal it went to
/// is.
#[cfg(unix)]
fn stderr_into(file: &std::fs::File) -> Option<std::fs::File> {
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    let mut fds = [0; 2];
    // SAFETY: a fresh pipe, both ends ours (kept from programs started
    // later, but stderr's own copy); the old stderr is duplicated before
    // it's replaced, and the write end is kept open as stderr.
    let terminal = unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return None;
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let old = libc::dup(libc::STDERR_FILENO);
        if old < 0 || libc::dup2(fds[1], libc::STDERR_FILENO) < 0 {
            libc::close(fds[0]);
            libc::close(fds[1]);
            return None;
        }
        libc::fcntl(old, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::close(fds[1]);
        std::fs::File::from_raw_fd(old)
    };
    // SAFETY: the read end, owned by the thread from here on.
    let mut pipe = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let mut to_file = file.try_clone().ok()?;
    let mut to_terminal = terminal.try_clone().ok();
    std::thread::Builder::new()
        .name("stderr".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = to_file.write_all(&buf[..n]);
                if let Some(t) = &mut to_terminal {
                    let _ = t.write_all(&buf[..n]);
                }
            }
        })
        .ok()?;
    Some(terminal)
}

/// The log's first lines: what HasteClip this is, on what, started how;
/// then (from another thread: some of it takes a moment) what the computer
/// is (`capture::about`), and where the clips go and how much room's left.
/// `background`: started with the computer, into the tray.
pub fn header(background: bool, clips: &Path) {
    let now = chrono::Local::now();
    let release = env!("CARGO_PKG_VERSION");
    let version = match crate::feedback::version(release) {
        v if v == release => v,
        built => format!("{release} ({built})"),
    };
    log::info!(target: "hasteclip::system", "HasteClip {version} on {}, started {} (UTC{})", system(), now.format("%Y-%m-%d %H:%M:%S"), now.format("%:z"));
    log::info!(target: "hasteclip::system", "{}", if background { "started with the computer, into the tray" } else { "started by hand" });
    // A development build's or test instance's switches: what's set decides
    // what's logged and what runs.
    let set: Vec<String> = std::env::vars()
        .filter(|(k, _)| k.starts_with("HASTECLIP_") || k == "RUST_BACKTRACE" || k == "WGPU_VALIDATION")
        .map(|(k, v)| if ["TOKEN", "KEY", "SECRET", "PASSWORD"].iter().any(|s| k.contains(s)) { format!("{k}=(hidden)") } else { format!("{k}={v}") })
        .collect();
    if !set.is_empty() {
        log::info!(target: "hasteclip::system", "set for this run: {}", set.join(", "));
    }
    let clips = clips.to_path_buf();
    let _ = std::thread::Builder::new().name("about".into()).spawn(move || {
        for line in capture::about::computer() {
            log::info!(target: "hasteclip::system", "{line}");
        }
        let room = crate::import_apps::free_space(&clips).map_or_else(|| "room left not known".to_owned(), |free| format!("{} free", capture::logging::Bytes(free)));
        log::info!(target: "hasteclip::system", "clips go to {} ({room})", clips.display());
    });
}

/// What HasteClip runs on, as the log's first line says it ("Windows 11
/// 24H2 (build 26100.4061)").
pub fn system() -> String {
    #[cfg(windows)]
    return windows_version();
    #[cfg(target_os = "linux")]
    return format!("{} ({})", linux_version(), linux_session());
    #[cfg(target_os = "macos")]
    return mac_version();
    #[allow(unreachable_code)]
    std::env::consts::OS.to_owned()
}

/// "macOS 15.1", from `sw_vers`.
#[cfg(target_os = "macos")]
fn mac_version() -> String {
    let version = std::process::Command::new("sw_vers").arg("-productVersion").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).filter(|v| !v.is_empty());
    let arch = if cfg!(target_arch = "aarch64") { "Apple silicon" } else { "Intel" };
    version.map_or_else(|| format!("macOS ({arch})"), |v| format!("macOS {v} ({arch})"))
}

/// "Fedora Linux 42 (KDE Plasma Desktop Edition)", from os-release.
#[cfg(target_os = "linux")]
fn linux_version() -> String {
    let text = std::fs::read_to_string("/etc/os-release").or_else(|_| std::fs::read_to_string("/usr/lib/os-release")).unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim_matches('"').to_owned())
        .unwrap_or_else(|| "Linux".into())
}

/// "KDE on wayland": the desktop and session type, which decide how the
/// screen is recorded.
#[cfg(target_os = "linux")]
fn linux_session() -> String {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown desktop".into());
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown session".into());
    format!("{desktop} on {session}")
}

/// The cursor ten times a second, logged when it changes — shown or not,
/// which image, which app has focus — to find out why it vanishes in some
/// games while HasteClip runs (`HASTECLIP_LOG=cursor=debug`, or
/// `HASTECLIP_CURSOR_LOG=1`).
#[cfg(windows)]
pub fn log_cursor() {
    if !log::log_enabled!(target: "hasteclip::cursor", log::Level::Debug) {
        return;
    }
    std::thread::spawn(|| {
        let mut last = None;
        loop {
            let now = (capture::win_cursor_state(), capture::foreground_exe());
            if last.as_ref() != Some(&now) {
                let (cursor, app) = &now;
                let cursor = match cursor {
                    Some((true, image)) => format!("shown (image {image:#x})"),
                    Some((false, image)) => format!("HIDDEN (image {image:#x})"),
                    None => "unknown".to_owned(),
                };
                log::debug!(target: "hasteclip::cursor", "cursor {cursor}, focus: {}", app.as_deref().unwrap_or("-"));
                last = Some(now);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
}

/// "Windows 11 24H2 (build 26100.4061)", from the registry (the version APIs
/// say whatever the app's manifest claims to support).
#[cfg(windows)]
fn windows_version() -> String {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, PCWSTR};

    let key = HSTRING::from(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let text = |name: &str| -> Option<String> {
        let mut buf = [0u16; 128];
        let mut size = (buf.len() * 2) as u32;
        let name = HSTRING::from(name);
        // SAFETY: the buffer and its size in bytes match.
        unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) }
            .ok()
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    };
    let ubr = {
        let mut value = 0u32;
        let mut size = 4u32;
        let name = HSTRING::from("UBR");
        // SAFETY: a u32 and its size in bytes.
        let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_DWORD, None, Some((&mut value as *mut u32).cast()), Some(&mut size)) }.is_ok();
        ok.then_some(value)
    };
    let build = text("CurrentBuild").unwrap_or_default();
    // The registry still says "Windows 10" on 11; the build tells them apart.
    let product = text("ProductName").unwrap_or_else(|| "Windows".into());
    let product = if build.parse::<u32>().is_ok_and(|b| b >= 22000) { product.replace("Windows 10", "Windows 11") } else { product };
    let release = text("DisplayVersion").unwrap_or_default();
    match ubr {
        Some(ubr) => format!("{product} {release} (build {build}.{ubr})"),
        None => format!("{product} {release} (build {build})"),
    }
}
