//! What Windows does for the overlay: the shortcut, the window over the
//! game, and the system's own folders. The overlay is an ordinary window on
//! top: nothing is put into the game.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PWSTR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    /// The shortcut: open, or close.
    Toggle,
    /// The shortcut couldn't be registered: another program has it.
    HotkeyTaken,
}

/// Programs that use Ctrl+Shift+Tab themselves (the tab before): in front,
/// they keep it.
const KEEP_THEIR_KEYS: &[&str] = &[
    "chrome", "msedge", "firefox", "opera", "brave", "vivaldi", "browser", "arc", "zen", "code", "cursor", "devenv", "windowsterminal", "notepad", "notepad++", "explorer",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub vk: u16,
}

impl Hotkey {
    pub const DEFAULT: Self = Self { ctrl: true, shift: true, alt: false, vk: VK_TAB.0 };

    pub fn parse(s: &str) -> Option<Self> {
        let mut h = Self { ctrl: false, shift: false, alt: false, vk: 0 };
        for part in s.split('+') {
            match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" => h.ctrl = true,
                "shift" => h.shift = true,
                "alt" => h.alt = true,
                key => h.vk = vk(key)?,
            }
        }
        h.usable().then_some(h)
    }

    /// Not a key that's typed or played with on its own.
    pub fn usable(self) -> bool {
        let f_key = (VK_F1.0..=VK_F24.0).contains(&self.vk);
        self.vk != 0 && (f_key || self.ctrl || self.alt)
    }
}

impl std::fmt::Display for Hotkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (on, name) in [(self.ctrl, "Ctrl+"), (self.shift, "Shift+"), (self.alt, "Alt+")] {
            if on {
                f.write_str(name)?;
            }
        }
        match self.vk {
            v if (VK_F1.0..=VK_F24.0).contains(&v) => write!(f, "F{}", v - VK_F1.0 + 1),
            v if v == VK_TAB.0 => f.write_str("Tab"),
            v if v == VK_SPACE.0 => f.write_str("Space"),
            v if v == VK_OEM_3.0 => f.write_str("Backtick"),
            v => write!(f, "{}", char::from(v as u8)),
        }
    }
}

/// A key by its name (as [`Hotkey`] shows it, and egui names it).
pub fn vk(name: &str) -> Option<u16> {
    let name = name.to_ascii_uppercase();
    match name.as_str() {
        "TAB" => Some(VK_TAB.0),
        "SPACE" => Some(VK_SPACE.0),
        "BACKTICK" => Some(VK_OEM_3.0),
        n if n.len() == 1 && n.as_bytes()[0].is_ascii_alphanumeric() => Some(n.as_bytes()[0] as u16),
        n => n.strip_prefix('F')?.parse::<u16>().ok().filter(|n| (1..=24).contains(n)).map(|n| VK_F1.0 + n - 1),
    }
}

const REHOOK: u32 = WM_APP + 1;
static HOTKEY: Mutex<Hotkey> = Mutex::new(Hotkey::DEFAULT);
static THREAD: AtomicU32 = AtomicU32::new(0);

/// Use this shortcut from now on.
pub fn set_hotkey(h: Hotkey) {
    *HOTKEY.lock().unwrap() = h;
    post(REHOOK);
}

fn post(msg: u32) {
    // SAFETY: posting to a thread by id; a wrong or gone id is just an error.
    let _ = unsafe { PostThreadMessageW(THREAD.load(Ordering::Acquire), msg, WPARAM(0), LPARAM(0)) };
}

/// Registers the shortcut, on a thread of its own, for as long as a program
/// that uses it itself isn't in front.
pub fn watch_hotkey(tx: Sender<Cmd>, wake: impl Fn() + Send + 'static) {
    unsafe extern "system" fn front_changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
        post(REHOOK);
    }
    std::thread::Builder::new()
        .name("hotkey".into())
        .spawn(move || {
            // SAFETY: plain Win32 calls on this thread, which owns the message
            // queue they need; `msg` outlives each call that's given it.
            unsafe {
                let mut msg = MSG::default();
                // Makes the queue, before anyone posts to it.
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                THREAD.store(GetCurrentThreadId(), Ordering::Release);
                SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(front_changed), 0, 0, WINEVENT_OUTOFCONTEXT);
                let mut registered: Option<Hotkey> = None;
                let mut told = None;
                post(REHOOK);
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    match msg.message {
                        WM_HOTKEY => {
                            let _ = tx.send(Cmd::Toggle);
                            wake();
                        }
                        REHOOK => {
                            let h = *HOTKEY.lock().unwrap();
                            // Its own keys are only in the way of the default one.
                            let theirs = h == Hotkey::DEFAULT && program_in_front().is_some_and(|p| KEEP_THEIR_KEYS.contains(&p.as_str()));
                            let want = (!theirs).then_some(h);
                            if want != registered {
                                if registered.take().is_some() {
                                    let _ = UnregisterHotKey(None, 1);
                                }
                                if let Some(h) = want {
                                    let mut mods = MOD_NOREPEAT;
                                    for (on, m) in [(h.ctrl, MOD_CONTROL), (h.shift, MOD_SHIFT), (h.alt, MOD_ALT)] {
                                        if on {
                                            mods |= m;
                                        }
                                    }
                                    if RegisterHotKey(None, 1, mods, h.vk as u32).is_ok() {
                                        registered = Some(h);
                                    } else if told != Some(h) {
                                        told = Some(h);
                                        let _ = tx.send(Cmd::HotkeyTaken);
                                        wake();
                                    }
                                }
                            }
                        }
                        _ => {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
            }
        })
        .expect("spawn hotkey");
}

/// The program whose window is in front: its file's name, small, without ".exe".
fn program_in_front() -> Option<String> {
    let mut pid = 0;
    // SAFETY: `pid` is there to be written to.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    program(pid)
}

/// A process's program, named the same way.
pub fn program(pid: u32) -> Option<String> {
    // SAFETY: the buffer and its length are ours, and the handle is closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        ok.ok()?;
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        Some(path.file_stem()?.to_string_lossy().to_lowercase())
    }
}

/// A program that fills the screen, as a game does.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Game {
    pid: u32,
    /// When it was started: numbers are used again. 0: Windows won't say.
    pub(crate) began: u64,
    pub name: String,
}

impl Game {
    /// The one whose window `w` is, if it has the whole screen to itself.
    pub fn in_window(w: Window) -> Option<Self> {
        if w == desktop() {
            return None;
        }
        let (at, screen) = (w.place()?, screen_of(w));
        // SAFETY: only asks.
        let style = unsafe { GetWindowLongPtrW(w.hwnd(), GWL_STYLE) } as u32;
        let whole = at.x <= screen.x && at.y <= screen.y && at.x + at.w >= screen.x + screen.w && at.y + at.h >= screen.y + screen.h;
        if !whole || style & WS_CAPTION.0 == WS_CAPTION.0 {
            return None;
        }
        let mut pid = 0;
        // SAFETY: `pid` is there to be written to.
        unsafe { GetWindowThreadProcessId(w.hwnd(), Some(&mut pid)) };
        Self::of(pid).filter(|g| pid != std::process::id() && g.name != "explorer")
    }

    pub fn of(pid: u32) -> Option<Self> {
        (pid != 0).then(|| Self { pid, began: began(pid).unwrap_or(0), name: program(pid).unwrap_or_default() })
    }

    pub fn ended(&self) -> bool {
        // SAFETY: the handle's ours, and closed.
        unsafe {
            match OpenProcess(PROCESS_SYNCHRONIZE, false, self.pid) {
                Ok(process) => {
                    let ended = WaitForSingleObject(process, 0) == WAIT_OBJECT_0;
                    let _ = CloseHandle(process);
                    ended || self.began != 0 && began(self.pid).is_some_and(|b| b != self.began)
                }
                // One that won't be looked at is there all the same.
                Err(e) => e.code() != windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult(),
            }
        }
    }
}

fn began(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    let (mut start, mut end, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: all four are ours; the handle's closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let ok = GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        ok.ok()?;
    }
    Some((start.dwHighDateTime as u64) << 32 | start.dwLowDateTime as u64)
}

/// Started so, a program has no window, and gets what others leave of the
/// processor; so do those it starts.
pub fn behind_everything(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0);
}

/// `child`, and what it starts from now on, is ended when this program ends.
pub fn end_with_this(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    // Its handle's never closed: Windows does that at the end, which ends them.
    static JOB: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
    let job = JOB.get_or_init(|| {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is what's said it is, and its size.
        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32).ok()?;
            Some(job.0 as isize)
        }
    });
    // SAFETY: both handles are open.
    if let Some(job) = job
        && let Err(e) = unsafe { AssignProcessToJobObject(HANDLE(*job as _), HANDLE(child.as_raw_handle())) }
    {
        log::warn!("the program that cuts may outlive the overlay: {e}");
    }
}

/// Left of any screen there may be.
pub const AWAY: i32 = -20000;

/// The overlay's window.
#[derive(Clone, Copy, PartialEq)]
pub struct Window(pub isize);

/// A place on the desktop, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Window {
    fn hwnd(self) -> HWND {
        HWND(self.0 as _)
    }

    /// Kept out of recordings and screenshots, or not: an open overlay isn't
    /// in the clips.
    pub fn hide_from_capture(self, hide: bool) {
        // SAFETY: our own window.
        if let Err(e) = unsafe { SetWindowDisplayAffinity(self.hwnd(), if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) } {
            log::warn!("the overlay will be in recordings: {e}");
        }
    }

    /// Show it over everything at `at`; `focus` takes the keyboard and mouse.
    pub fn show(self, at: Place, focus: bool) {
        // SAFETY: our own window, on its own thread.
        unsafe {
            let _ = SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), at.x, at.y, at.w, at.h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
            if focus {
                let _ = SetForegroundWindow(self.hwnd());
            }
        }
    }

    /// Where it is now.
    pub fn place(self) -> Option<Place> {
        let mut r = RECT::default();
        // SAFETY: `r` is ours.
        unsafe { GetWindowRect(self.hwnd(), &mut r) }.ok()?;
        Some(Place { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top })
    }

    /// Away from every screen, but not hidden: a hidden window isn't painted,
    /// so nothing would wake the program up for the next toast.
    pub fn put_away(self) {
        // SAFETY: as above.
        let _ = unsafe { SetWindowPos(self.hwnd(), None, AWAY, 0, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER) };
    }

    /// Without the line along the top that a window's shadow comes with, and
    /// Windows 11's round corners.
    pub fn no_border(self) {
        use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
        unsafe extern "system" fn all_client(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
            if msg == WM_NCCALCSIZE && w.0 != 0 {
                // All of the window is its picture.
                return LRESULT(0);
            }
            // SAFETY: passed on as it came.
            unsafe { DefSubclassProc(h, msg, w, l) }
        }
        let corners = DWMWCP_DONOTROUND.0;
        // SAFETY: our own window, on its own thread. Windows 10 doesn't know
        // about corners, and says so.
        unsafe {
            let _ = SetWindowSubclass(self.hwnd(), Some(all_client), 1, 0);
            let _ = DwmSetWindowAttribute(self.hwnd(), DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corners).cast(), size_of_val(&corners) as u32);
        }
    }

    /// Not among the windows of Alt+Tab and the taskbar, and without the
    /// frame and close button Windows else shows through where it's clear.
    /// Asked for again and again: changing how it takes the mouse puts its
    /// usual style back.
    pub fn keep_plain(self) {
        // SAFETY: our own window, on its own thread.
        unsafe {
            let h = self.hwnd();
            let (style, ex) = (GetWindowLongPtrW(h, GWL_STYLE), GetWindowLongPtrW(h, GWL_EXSTYLE));
            let plain = (style | WS_POPUP.0 as isize) & !((WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0 as isize);
            let unlisted = (ex | WS_EX_TOOLWINDOW.0 as isize) & !((WS_EX_APPWINDOW | WS_EX_WINDOWEDGE).0 as isize);
            if (style, ex) != (plain, unlisted) {
                SetWindowLongPtrW(h, GWL_STYLE, plain);
                SetWindowLongPtrW(h, GWL_EXSTYLE, unlisted);
                let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    pub fn focused(self) -> bool {
        // SAFETY: no memory involved. A dialog of ours counts too.
        unsafe {
            let front = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(front, Some(&mut pid));
            front == self.hwnd() || pid == GetCurrentProcessId()
        }
    }

    pub fn focus(self) {
        // SAFETY: a window that's gone by now is just an error.
        let _ = unsafe { SetForegroundWindow(self.hwnd()) };
    }
}

// So a system dialog opens over the overlay, not under it.
impl raw_window_handle::HasWindowHandle for Window {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let h = std::num::NonZeroIsize::new(self.0).ok_or(raw_window_handle::HandleError::Unavailable)?;
        // SAFETY: the overlay's window is there for as long as the program is.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::Win32WindowHandle::new(h).into()) })
    }
}

impl raw_window_handle::HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}

/// The desktop: what's in front when nothing else is.
pub fn desktop() -> Window {
    // SAFETY: no arguments.
    Window(unsafe { GetShellWindow() }.0 as isize)
}

pub fn in_front() -> Window {
    // SAFETY: no arguments.
    Window(unsafe { GetForegroundWindow() }.0 as isize)
}

/// The screen a window's on (the game's), all of it.
pub fn screen_of(w: Window) -> Place {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is ours, its size filled in.
    let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(w.hwnd(), MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool();
    let RECT { left, top, right, bottom } = info.rcMonitor;
    if ok { Place { x: left, y: top, w: right - left, h: bottom - top } } else { Place { x: 0, y: 0, w: 1920, h: 1080 } }
}

pub fn videos_folder() -> Option<PathBuf> {
    // SAFETY: the string is copied, then freed as documented.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        path
    }
}

/// Show a file in Explorer, selected.
pub fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_read_back() {
        for s in ["Ctrl+Shift+Tab", "F9", "Alt+Z", "Ctrl+Shift+Alt+F12", "Ctrl+Backtick", "Ctrl+5"] {
            assert_eq!(Hotkey::parse(s).unwrap().to_string(), s);
        }
        assert_eq!(Hotkey::parse("ctrl+shift+tab"), Some(Hotkey::DEFAULT));
        // Typed or played with: never taken from everything else.
        for s in ["W", "Shift+Tab", "Ctrl", "", "Ctrl+F99", "Ctrl+Ж"] {
            assert_eq!(Hotkey::parse(s), None, "{s}");
        }
    }
}
