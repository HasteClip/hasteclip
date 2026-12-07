//! Game capture through OBS Studio's hook: for games Windows Graphics Capture
//! can't see properly. Exclusive fullscreen OpenGL (osu! stable) never
//! reaches Windows' compositor, so WGC records one frozen frame; Geometry
//! Dash loses its cursor while WGC captures it (a Windows bug).
//!
//! OBS's `graphics-hook64/32.dll` is loaded into the game by its
//! `inject-helper` (through `SetWindowsHookEx`, OBS's "anti-cheat
//! compatibility" way) and copies each frame the game presents (D3D9-12,
//! OpenGL) into a texture shared with us. They're OBS's own files, unchanged
//! and signed, shipped next to the app in `game-hook\` (see
//! `scripts/fetch-game-hook.ps1`) and run as separate programs. We speak
//! their protocol (OBS's `graphics-hook-info.h`, hook version 1): named
//! events, mutexes and shared memory, all ending in the game's process id.
//!
//! The hook doesn't draw the cursor (OBS draws it itself), so neither does
//! this; [`super::cursor`] puts it on.
//!
//! Anti-cheat software lets OBS's hook in by its signature, so a game with
//! anti-cheat is hooked like any other. Not one that doesn't allow it
//! ([`NOT_ALLOWED`]), nor one it can't get into: one that keeps other
//! programs out of its process, runs as administrator while we don't, or
//! kept the hook out each time it was tried (see `HookFailures`). Which
//! anti-cheat a game uses (`anticheat.rs`) only goes into saying why.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, HANDLE, HWND, RECT, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile};
use windows::Win32::System::Threading::{
    CreateMutexW, EVENT_MODIFY_STATE, IsWow64Process, OpenEventW, OpenMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetWindowThreadProcessId};
use windows::core::PCWSTR;

use super::d3d::{CaptureRate, Gpu, Latest};
use super::quad::{Placement, Quad, fit_within};

/// The hook's files, next to the app (`game-hook\`), or in `target\game-hook`
/// for a development build (`scripts/fetch-game-hook.ps1`).
pub(crate) fn files() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        // Next to the app; for a build in target\debug (or its examples\), a
        // folder or two up.
        let exe = std::env::current_exe().ok()?;
        exe.ancestors().skip(1).take(3).map(|d| d.join("game-hook")).find(|d| d.join("graphics-hook64.dll").is_file())
    })
    .as_deref()
}

/// Whether the hook can be used at all (its files are there).
pub fn available() -> bool {
    files().is_some()
}

/// Games known to need the hook: Windows' capture records osu! stable in
/// fullscreen as one frozen frame, and loses the cursor in Geometry Dash.
const NEEDS_HOOK: &[&str] = &["osu!.exe", "GeometryDash.exe"];

/// Games that don't allow the hook, by executable: never hooked, even where
/// it's needed. Counter-Strike 2's Trusted Mode lets nothing else into the
/// game, and Valve says software that tries during a match can disconnect
/// you from it, with a cooldown that can't be lifted (CS:GO had the same
/// mode). Roblox's anti-cheat has kept OBS's hook out since 2023, and
/// Bungie says Destiny 2 doesn't support it.
const NOT_ALLOWED: &[&str] = &["cs2.exe", "csgo.exe", "RobloxPlayerBeta.exe", "destiny2.exe"];

/// Whether game `exe` doesn't allow the hook (see [`NOT_ALLOWED`]).
fn not_allowed(exe: &str) -> bool {
    NOT_ALLOWED.iter().any(|n| n.eq_ignore_ascii_case(exe))
}

/// Why the hook can't be used on the game `window` is of, which keeps it
/// out: its anti-cheat, named where it can be told.
pub(crate) fn kept_out(window: HWND) -> crate::HookBlocked {
    crate::HookBlocked::KeptOut { anticheat: super::system::window_app_path(window).and_then(|p| super::anticheat::anticheat(&p)) }
}

/// How to capture a game's window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    /// The hook, from the start: a game known to need it.
    Hook,
    /// Windows' capture (or Desktop Duplication), switching to the hook if
    /// the game's pictures stop reaching it.
    Watch,
    /// Windows' capture (or Desktop Duplication): the hook can't be used on
    /// this game (`why`). Its pictures are watched as `Watch`'s are, so a
    /// game that needs the hook (`needed`: known to, or they stop) is said
    /// to (see [`crate::game_capture_now`]).
    Blocked { why: crate::HookBlocked, needed: bool },
    /// Windows' capture (or Desktop Duplication): game capture is off, or
    /// its files aren't there.
    Wgc,
}

impl Plan {
    /// Whether the game's pictures are watched for stopping (exclusive
    /// fullscreen): to hook it, or to say why it can't be.
    pub(crate) fn watches(&self) -> bool {
        matches!(self, Plan::Watch | Plan::Blocked { .. })
    }

    /// Why the hook can't be used on this game, if it can't.
    pub(crate) fn blocked(&self) -> Option<crate::HookBlocked> {
        match self {
            Plan::Blocked { why, .. } => Some(why.clone()),
            _ => None,
        }
    }

    /// Whether the hook's for this game: it's known to need it, or it's
    /// watched and its pictures stopped reaching the capture (`unseen`).
    pub(crate) fn hooks(&self, unseen: bool) -> bool {
        match self {
            Plan::Hook => true,
            Plan::Watch => unseen,
            Plan::Blocked { .. } | Plan::Wgc => false,
        }
    }
}

/// How to capture `exe`'s window (see [`crate::GameHook`]), and why, for the
/// log.
pub(crate) fn plan(exe: &str, window: HWND, settings: &crate::GameHook) -> (Plan, String) {
    if !available() {
        return (Plan::Wgc, "the hook's files aren't there; a build of your own gets them with scripts/fetch-game-hook.ps1".into());
    }
    // For testing: `HASTECLIP_FORCE_HOOK=<exe>[,…]` hooks those whatever they are.
    if std::env::var("HASTECLIP_FORCE_HOOK").is_ok_and(|v| v.split(',').any(|e| e.eq_ignore_ascii_case(exe))) {
        return (Plan::Hook, "forced (HASTECLIP_FORCE_HOOK)".into());
    }
    if !settings.auto {
        return (Plan::Wgc, "game capture is off".into());
    }
    let needed = NEEDS_HOOK.iter().any(|n| n.eq_ignore_ascii_case(exe));
    let blocked = |why| Plan::Blocked { why, needed };
    if not_allowed(exe) {
        return (blocked(crate::HookBlocked::NotAllowed), "the game doesn't allow game capture".into());
    }
    // Opening the game's process is the hook's first step: a game that keeps
    // every other program out of it can't have the hook.
    let pid = super::system::window_pid(window);
    if !super::system::can_open(pid) {
        return (blocked(kept_out(window)), "it keeps other programs out of its process, as anti-cheat does".into());
    }
    // Windows keeps a program's hooks out of programs running above it.
    if super::system::runs_elevated(pid) == Some(true) && !super::system::elevated() {
        return (blocked(crate::HookBlocked::Administrator), "it runs as administrator, and HasteClip doesn't".into());
    }
    if needed {
        return (Plan::Hook, "a game that needs it".into());
    }
    (Plan::Watch, "hooked if it turns out to be exclusive fullscreen".into())
}

// ---------------------------------------------------------------------------
// OBS's shared structures (graphics-hook-info.h, `#pragma pack(8)`)
// ---------------------------------------------------------------------------

const HOOK_VER_MAJOR: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct GraphicsOffsets {
    d3d8_present: u32,
    d3d9_present: u32,
    d3d9_present_ex: u32,
    d3d9_present_swap: u32,
    d3d9_clsoff: u32,
    d3d9_is_d3d9ex_clsoff: u32,
    dxgi_present: u32,
    dxgi_resize: u32,
    dxgi_present1: u32,
    ddraw: [u32; 8],
    dxgi2_release: u32,
    d3d12_execute_command_lists: u32,
}

#[repr(C)]
struct HookInfo {
    hook_ver_major: u32,
    hook_ver_minor: u32,
    /// 0: shared memory, 1: shared texture.
    capture_type: u32,
    window: u32,
    format: u32,
    cx: u32,
    cy: u32,
    unused_base_cx: u32,
    unused_base_cy: u32,
    pitch: u32,
    map_id: u32,
    map_size: u32,
    flip: bool,
    frame_interval: u64,
    unused_use_scale: bool,
    force_shmem: bool,
    capture_overlay: bool,
    allow_srgb_alias: bool,
    offsets: GraphicsOffsets,
    reserved: [u32; 126],
}
const _: () = assert!(std::mem::size_of::<HookInfo>() == 648);

#[repr(C)]
struct ShmemData {
    last_tex: i32,
    tex1_offset: u32,
    tex2_offset: u32,
}

/// Where to hook D3D9 and DXGI in this Windows' system DLLs, as OBS's
/// `get-graphics-offsets32/64.exe` say (they change with Windows updates, so
/// asked once a run, for 32- and 64-bit games each). OpenGL needs none.
///
/// The tool takes a while (here the 64-bit one half a second, the 32-bit one
/// that osu! stable needs 1-3 s), and the hook can't be told to start till
/// it has answered. So it's asked once: a capture that needs the answer
/// while it's being asked waits for it rather than asking again. (Two
/// sources starting on one game each ran the tool at once, and the one whose
/// run was slower had its picture seconds after the other's.)
fn offsets(is64: bool) -> GraphicsOffsets {
    *OFFSETS[is64 as usize].get_or_init(|| {
        files()
            .and_then(|dir| {
                let exe = dir.join(if is64 { "get-graphics-offsets64.exe" } else { "get-graphics-offsets32.exe" });
                let out = crate::win::system::hidden_command(&exe).output().ok()?;
                Some(parse_offsets(&String::from_utf8_lossy(&out.stdout)))
            })
            .unwrap_or_default()
    })
}

/// [`offsets`], once known, for 32-bit games and 64-bit ones.
static OFFSETS: [OnceLock<GraphicsOffsets>; 2] = [OnceLock::new(), OnceLock::new()];

/// Start asking for [`offsets`] in the background, unless they're known:
/// asked while the hook loads into the game, they're there (or nearer) by
/// the time it's ready for them.
fn offsets_ahead(is64: bool) {
    if OFFSETS[is64 as usize].get().is_none() {
        let _ = thread::Builder::new().name("graphics offsets".into()).spawn(move || {
            offsets(is64);
        });
    }
}

/// get-graphics-offsets' output: `[section]` then `key=0x…` lines.
fn parse_offsets(text: &str) -> GraphicsOffsets {
    let mut o = GraphicsOffsets::default();
    let mut section = "";
    for line in text.lines().map(str::trim) {
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let Ok(v) = u32::from_str_radix(value.trim_start_matches("0x"), if value.starts_with("0x") { 16 } else { 10 }) else { continue };
        let field = match (section, key.trim()) {
            ("d3d8", "present") => &mut o.d3d8_present,
            ("d3d9", "present") => &mut o.d3d9_present,
            ("d3d9", "present_ex") => &mut o.d3d9_present_ex,
            ("d3d9", "present_swap") => &mut o.d3d9_present_swap,
            ("d3d9", "d3d9_clsoff") => &mut o.d3d9_clsoff,
            ("d3d9", "is_d3d9ex_clsoff") => &mut o.d3d9_is_d3d9ex_clsoff,
            ("dxgi", "present") => &mut o.dxgi_present,
            ("dxgi", "present1") => &mut o.dxgi_present1,
            ("dxgi", "resize") => &mut o.dxgi_resize,
            ("dxgi", "release") => &mut o.dxgi2_release,
            _ => continue,
        };
        *field = v;
    }
    o
}

// ---------------------------------------------------------------------------
// Win32 handles
// ---------------------------------------------------------------------------

/// A handle closed when dropped.
struct Owned(HANDLE);
unsafe impl Send for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}
impl Owned {
    fn signalled(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_event(name: &str) -> Option<Owned> {
    let name = wide(name);
    unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }.ok().map(Owned)
}

fn open_mutex(name: &str) -> Option<Owned> {
    let name = wide(name);
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }.ok().map(Owned)
}

/// A view of named shared memory, unmapped when dropped.
struct View {
    _map: Owned,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}
unsafe impl Send for View {}
impl View {
    fn open(name: &str, size: usize) -> Option<Self> {
        let w = wide(name);
        let map = Owned(unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(w.as_ptr())) }.ok()?);
        let view = unsafe { MapViewOfFile(map.0, FILE_MAP_ALL_ACCESS, 0, 0, size) };
        (!view.Value.is_null()).then_some(Self { _map: map, view })
    }
    fn ptr<T>(&self) -> *mut T {
        self.view.Value.cast()
    }
}
impl Drop for View {
    fn drop(&mut self) {
        let _ = unsafe { UnmapViewOfFile(self.view) };
    }
}

// ---------------------------------------------------------------------------
// The capture
// ---------------------------------------------------------------------------

/// A running hook capture of one game window, copying its frames into
/// `latest` on its own thread.
pub(crate) struct HookCapture {
    stop: Arc<AtomicBool>,
    /// Over: the game closed, or the hook failed (why).
    ended: Arc<Mutex<Option<Ended>>>,
    thread: Option<JoinHandle<()>>,
}

/// Why a hook capture is over (see [`HookCapture::ended`]).
#[derive(Debug, Clone)]
pub(crate) struct Ended {
    pub(crate) why: String,
    /// The hook never got into the game, and trying again soon won't
    /// change that (see [`KeptOut`]).
    pub(crate) kept_out: bool,
}

/// The hook didn't get into the game though it had every chance: its helper
/// failed, or the game took messages all along (the hook loads at the next
/// one) and the hook still never came up. Something keeps it out
/// (anti-cheat), and each try is another knock: OBS's endless tries froze
/// Vanguard's games while it turned the hook away. Unlike a game still
/// loading, too busy to take the hook in time (issue #46), which is worth
/// trying again.
#[derive(Debug)]
struct KeptOut(String);

impl std::fmt::Display for KeptOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KeptOut {}

impl HookCapture {
    pub(crate) fn start(gpu: &Gpu, window: HWND, latest: &Arc<Latest>, rate: CaptureRate) -> Result<Self> {
        let dir = files().context("the game capture hook's files aren't there")?.to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(Mutex::new(None));
        let (stop2, ended2, gpu, latest) = (stop.clone(), ended.clone(), gpu.clone(), latest.clone());
        let window = super::d3d::Shared(window);
        let thread = thread::Builder::new().name("game hook".into()).spawn(move || {
            // On time, like the pacer: a look that comes late times a game
            // picture late, and it can land in the frame after its own.
            super::system::multimedia_thread("Capture");
            let window = window;
            let result = run(&dir, &gpu, window.0, &latest, rate, &stop2);
            let end = match result {
                Ok(()) => Ended { why: "stopped".to_owned(), kept_out: false },
                Err(e) => {
                    log::warn!("game hook: {e:#}");
                    Ended { why: format!("{e:#}"), kept_out: e.downcast_ref::<KeptOut>().is_some() }
                }
            };
            *ended2.lock().unwrap() = Some(end);
        })?;
        Ok(Self { stop, ended, thread: Some(thread) })
    }

    /// The capture is over (the game closed, or the hook failed): why.
    pub(crate) fn ended(&self) -> Option<Ended> {
        self.ended.lock().unwrap().clone()
    }
}

impl Drop for HookCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// How long the hook gets to come up in the game. It loads when the game's
/// window thread next handles a message, then waits for the game's next
/// frame. (A guess; OBS retries forever.)
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// While the hook's helper nudges the game (OBS's: 4 s), how often to ask
/// whether the game takes messages, and how long it gets to: a game that
/// doesn't is busy, and the hook can't load in it yet.
const ASK_EVERY: Duration = Duration::from_millis(500);
const ASK_WITHIN: Duration = Duration::from_millis(250);

fn run(dir: &Path, gpu: &Gpu, window: HWND, latest: &Arc<Latest>, rate: CaptureRate, stop: &AtomicBool) -> Result<()> {
    super::system::com_init();
    // The cursor's position and the window's size in physical pixels.
    unsafe {
        windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut pid = 0u32;
    let thread_id = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == 0 || thread_id == 0 {
        bail!("the game's window is gone");
    }
    let process = Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }.context("can't open the game's process")?);
    let is64 = {
        let mut wow = windows::core::BOOL(0);
        unsafe { IsWow64Process(process.0, &mut wow) }.context("can't tell whether the game is 32- or 64-bit")?;
        !wow.as_bool()
    };
    // Where the hook goes in the system's graphics DLLs: asked while it
    // loads, not after (see `offsets`).
    offsets_ahead(is64);

    // While this mutex exists the hook keeps capturing; it checks every few
    // seconds and stops by itself once it's gone (we closed, or crashed).
    let keepalive = {
        let name = wide(&format!("CaptureHook_KeepAlive{pid}"));
        Owned(unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.context("can't create the hook's keepalive")?)
    };
    let _log = LogPipe::start(pid);
    let began = Instant::now();

    // Already in the game (captured before, by us or OBS): ask it to start
    // again. Else load it.
    let mut helper = match open_event(&format!("CaptureHook_Restart{pid}")) {
        Some(restart) => {
            unsafe { SetEvent(restart.0) }.context("can't restart the hook")?;
            None
        }
        None => Some(inject(dir, is64, thread_id)?),
    };

    // The hook's objects appear once it's loaded. The helper keeps nudging the
    // game's window thread for a few seconds after (to be sure); no need to
    // wait for it, only to hear if it failed. Meanwhile, whether the game
    // takes messages: the hook loads at the next one it takes, so one that
    // took them all along and still has no hook was kept out (`KeptOut`).
    let deadline = Instant::now() + START_TIMEOUT;
    let injected = helper.is_some();
    let mut busy = false;
    let mut ask_at = Instant::now();
    let (mutexes, info) = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(status) = helper.as_mut().and_then(|h| h.try_wait().ok().flatten()) {
            helper = None;
            if status.code() != Some(0) {
                // inject-library.h: -1 the injection failed, -2 bad
                // arguments, -3 the game's process couldn't be opened, -4 the
                // helper couldn't load the hook itself; else a Windows error
                // code (5: access denied, a game above us).
                return Err(KeptOut(format!("the hook couldn't be loaded into the game (its helper said {:?})", status.code())).into());
            }
        }
        if helper.is_some() && Instant::now() >= ask_at {
            ask_at = Instant::now() + ASK_EVERY;
            busy |= !super::system::responding(window, ASK_WITHIN);
        }
        let found = (|| {
            let m1 = open_mutex(&format!("CaptureHook_TextureMutex1{pid}"))?;
            let m2 = open_mutex(&format!("CaptureHook_TextureMutex2{pid}"))?;
            let info = View::open(&format!("CaptureHook_HookInfo{pid}"), std::mem::size_of::<HookInfo>())?;
            Some(([m1, m2], info))
        })();
        if let Some(found) = found {
            log::info!("game hook: ready in {:.1?}", began.elapsed());
            break found;
        }
        if Instant::now() > deadline {
            if let Some(mut h) = helper {
                let _ = h.kill();
            }
            if injected && !busy {
                return Err(KeptOut("the hook didn't load in the game, though the game took messages all along (its anti-cheat keeps it out?)".into()).into());
            }
            bail!("the hook didn't load in the game{}", if busy { ", which was too busy to take it (still loading?)" } else { "" });
        }
        thread::sleep(Duration::from_millis(50));
    };
    let hook_info = info.ptr::<HookInfo>();
    // Without blending, copy at up to four times the frame rate as before;
    // with blending, scale more gently (~1.7x the look rate, capped at 1200/s,
    // never under one per look) so high blend rates don't force the game's
    // hook to copy every frame.
    let interval = (1_000_000_000.0 / rate.hook_copies_per_second()) as u64;
    unsafe {
        (*hook_info).offsets = offsets(is64);
        (*hook_info).capture_overlay = false;
        (*hook_info).force_shmem = false;
        (*hook_info).unused_use_scale = false;
        (*hook_info).allow_srgb_alias = true;
        (*hook_info).frame_interval = interval;
    }
    let event = |name: &str| open_event(&format!("{name}{pid}")).with_context(|| format!("the hook has no {name} event"));
    let (hook_stop, hook_init, hook_exit) = (event("CaptureHook_Stop")?, event("CaptureHook_Initialize")?, event("CaptureHook_Exit")?);
    unsafe { SetEvent(hook_init.0) }?;

    // Which of the hook's pictures was opened last (see `picture_number`),
    // and a newer one seen on the look before: opened a look after it shows
    // up, by when the hook has said how big it is (it says that after).
    let mut opened = picture_number(hook_info);
    let mut noticed = None;
    // Already capturing for someone else (a preview closing as a recording
    // starts, or OBS): its picture, until the hook starts over.
    let mut source: Option<Source> = opened.and_then(|_| Source::open(gpu, unsafe { &*hook_info }, window).ok().flatten());
    if let Some(s) = &source {
        log::info!("game hook: capturing {}×{} ({}), already running", s.cx, s.cy, s.kind());
    }
    // Nothing yet a few seconds in, from a hook that has a picture this
    // couldn't open: asking it to stop makes it start over. (Not one that's
    // still coming up, slow to hook OpenGL (3-7 s seen here): it'd keep the
    // stop and let go of its first picture for it.)
    let mut nudged = false;
    // The picture (its number) the hook was last asked to start over from
    // because the window it copies from was gone (see `Source::orphaned`):
    // asked once.
    let mut restarted: Option<u32> = None;
    let quad = Quad::new(gpu)?;
    let target = super::quad::target_view(gpu, &latest.texture)?;
    let mut cursor = super::cursor::CursorLayer::new();
    let every = Duration::from_secs_f64(1.0 / reads_per_second(rate));
    let mut changes = super::changes::Changes::new(gpu, latest.width, latest.height, 1.0 / (2.0 * rate.looks_per_second().max(1) as f64))?;
    let mut next = Instant::now();
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        if process.signalled() || hook_exit.signalled() {
            break Ok(());
        }
        // The game made the window it draws in anew (a video restart, a map
        // change): the hook is still on the old one, which no picture will
        // come from again (see `Source::orphaned`). Asked to stop, it lets go
        // of it at the game's next frame and starts over on the window that
        // frame is drawn in, a new picture this capture opens, or the one
        // that follows the game to its new window does. Whatever else keeps
        // it going too: it's as stuck for them.
        if let Some(s) = &source
            && restarted != Some(s.number)
            && s.orphaned(pid)
        {
            log::info!("game hook: the window it copied the game from is gone (the game made it anew, as on a video restart, or is closing); starting it over on the window the game draws in now");
            restarted = Some(s.number);
            let _ = unsafe { SetEvent(hook_stop.0) };
        }
        if !super::system::window_alive(window) {
            break Ok(());
        }
        keep_pace(hook_info, interval);
        // A new picture to copy from: the first, or the hook started over
        // (the game resized or reset its graphics, or a capturer asked).
        let number = picture_number(hook_info).filter(|n| opened != Some(*n));
        if number.is_some() && number == noticed {
            opened = number;
            match Source::open(gpu, unsafe { &*hook_info }, window) {
                Ok(Some(s)) => {
                    log::info!("game hook: capturing {}×{} ({}) after {:.1?}", s.cx, s.cy, s.kind(), began.elapsed());
                    source = Some(s);
                }
                // Gone already: the hook let go of it since and is starting
                // over on another (a stop it was sent before this picture
                // was up, which it keeps till it has one: OBS sends one each
                // time it stops capturing). That one is opened once it's up,
                // the last picture kept meanwhile. (This was taken for
                // another graphics card than ours, and the capture went
                // through the CPU for good.)
                Ok(None) => {}
                Err(e) if !unsafe { (*hook_info).force_shmem } => {
                    // Likely on another graphics card than ours: through the
                    // CPU instead. Stopping makes the hook start over.
                    log::warn!("game hook: {e:#}; trying shared memory");
                    source = None;
                    unsafe { (*hook_info).force_shmem = true };
                    let _ = unsafe { SetEvent(hook_stop.0) };
                }
                Err(e) => break Err(e),
            }
        } else if let Some(n) = number {
            noticed = Some(n);
        } else if source.is_none() {
            if Instant::now() > deadline {
                break Err(anyhow::anyhow!("the hook loaded but sent no picture (is the game drawing?)"));
            }
            if !nudged && began.elapsed() > Duration::from_secs(3) && has_picture(unsafe { &*hook_info }, window) {
                nudged = true;
                let _ = unsafe { SetEvent(hook_stop.0) };
            }
        }
        // Minimized or tabbed out: the game draws nothing new, and the away
        // screen (or the last picture) is up instead.
        if let Some(s) = source.as_ref().filter(|_| !super::system::window_hidden(window)) {
            // Into a slot of its own: whether it's new is known a few
            // milliseconds on (`Changes`), and the picture is kept till then.
            // None: every slot is still waiting on a comparison (the graphics
            // card is behind), so this look is skipped, not its pictures.
            if let Some((i, picture, slot_target)) = changes.slot(gpu) {
                let mut at = windows::Win32::Foundation::POINT::default();
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut at) };
                match &s.signature_view {
                    // Copied only if it changed.
                    Some(view) => {
                        let mut failed = None;
                        changes.read(gpu, &quad, i, view, (s.cx, s.cy), (at.x, at.y), &mut || {
                            s.copy(gpu, &quad, &slot_target, &picture, &mutexes).unwrap_or_else(|e| {
                                failed = Some(e);
                                None
                            })
                        });
                        if let Some(e) = failed {
                            log::warn!("game hook: {e:#}");
                        }
                    }
                    None => match s.copy(gpu, &quad, &slot_target, &picture, &mutexes) {
                        Ok(Some(size)) => {
                            changes.submit(gpu, &quad, i, size, (at.x, at.y));
                            unsafe { gpu.context.Flush() };
                        }
                        Ok(None) => {}
                        Err(e) => log::warn!("game hook: {e:#}"),
                    },
                }
            }
        }
        // What's new goes up, with the cursor drawn on it.
        changes.resolve(gpu, latest, &target, &mut |rtv, size| cursor.draw(gpu, &quad, latest, rtv, window, pid, size));
        next += every;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            next = now;
        }
    };
    // Stopped, unless something else still keeps it capturing (OBS, or our
    // capture taking over from this one): stopping makes it start over, and
    // that one's picture would stop meanwhile. Only while it has a picture,
    // and not again if it was just asked to start over: it keeps a stop till
    // it next has one, and one it let go of by itself (the game deleted its
    // GL context with its window, or released its swap chain) it's starting
    // over from already: the stop took that new picture away from the
    // capture following the game (it showed the last one for 3 s here).
    drop(keepalive);
    let asked = source.as_ref().is_some_and(|s| restarted == Some(s.number));
    if !asked && has_picture(unsafe { &*hook_info }, window) && open_mutex(&format!("CaptureHook_KeepAlive{pid}")).is_none() {
        let _ = unsafe { SetEvent(hook_stop.0) };
    }
    result
}

/// Keep the hook copying the game's pictures at least every `interval` ns.
/// Another capturer of the same game sets its own pace: OBS's Game Capture
/// sets it back to twice OBS's frame rate every 2 s (its
/// `reset_frame_interval`, read in OBS's source): with OBS at 60 fps, 120
/// pictures a second at most, whatever the game draws, far too few to blend
/// from. Both take their pictures from the same copy, so the quicker pace
/// serves both: it's set back whenever it's slower.
fn keep_pace(info: *mut HookInfo, interval: u64) {
    // Written by the other capturer at any time.
    let pace = unsafe { &raw mut (*info).frame_interval };
    if unsafe { pace.read_volatile() } > interval {
        unsafe { pace.write_volatile(interval) };
    }
}

/// The number of the picture the hook copies the game's into, once it has
/// one: it goes up each time the hook starts over. Told by the hook's info,
/// not its "ready" signal: only one capturer gets that, and with another one
/// capturing the game too (OBS, or another HasteClip), this one waited for a
/// picture that never came, and the recording stayed frozen (issue #11).
fn picture_number(info: *const HookInfo) -> Option<u32> {
    // Written by the hook, in the game's process, at any time.
    let (major, number) = unsafe { ((&raw const (*info).hook_ver_major).read_volatile(), (&raw const (*info).map_id).read_volatile()) };
    (major != 0).then_some(number)
}

/// A window handle the hook wrote in its info: 32 bits, as window handles
/// are passed between 32- and 64-bit programs, sign-extended.
fn hook_window(window: u32) -> HWND {
    HWND(window as i32 as isize as *mut std::ffi::c_void)
}

/// What the memory telling where the hook's picture is may be named: by the
/// top-level window of the one it copies from, and the picture's number. The
/// hook may have picked another window of the game than ours (`window`).
fn picture_names(info: &HookInfo, window: HWND) -> [String; 3] {
    let roots = [window, hook_window(info.window)].map(|w| unsafe { GetAncestor(w, GA_ROOT) }.0 as usize as u64);
    [roots[0], info.window as u64, roots[1]].map(|w| format!("CaptureHook_Texture_{w}_{}", info.map_id))
}

/// The hook has a picture now: it keeps its memory open while it has one,
/// and closes it as it lets go. (Taken to while shared memory is captured
/// from it, which this keeps open too.)
fn has_picture(info: &HookInfo, window: HWND) -> bool {
    picture_number(info).is_some() && picture_names(info, window).iter().any(|n| View::open(n, std::mem::size_of::<u32>()).is_some())
}

/// How often to look at the hook's copy of the game's picture (see
/// [`CaptureRate::hook_reads_per_second`]).
pub(crate) fn reads_per_second(rate: CaptureRate) -> f64 {
    rate.hook_reads_per_second()
}

/// Start loading the hook into the game with OBS's helper, the way OBS does
/// by default ("anti-cheat compatibility hook": `SetWindowsHookEx` on the
/// window's thread rather than writing into the game's memory).
fn inject(dir: &Path, is64: bool, thread_id: u32) -> Result<std::process::Child> {
    let helper = dir.join(if is64 { "inject-helper64.exe" } else { "inject-helper32.exe" });
    let dll = dir.join(if is64 { "graphics-hook64.dll" } else { "graphics-hook32.dll" });
    super::system::hidden_command(&helper).arg(&dll).arg("1").arg(thread_id.to_string()).spawn().context("can't run the hook's helper")
}

/// Where the hook puts the game's frames, and how they get into `latest`.
struct Source {
    cx: u32,
    cy: u32,
    /// Upside down (OpenGL's are).
    flip: bool,
    /// The game's picture on our GPU: the texture shared with the game, or
    /// ours that shared memory frames are uploaded to.
    input: ID3D11Texture2D,
    /// To draw it, for pictures a plain copy can't take (another format,
    /// upside down, or bigger than the frame).
    view: Option<ID3D11ShaderResourceView>,
    /// Shared memory frames: two buffers the hook alternates between, rows
    /// `pitch` bytes apart.
    memory: Option<(View, u32)>,
    /// To make signatures of the shared texture with (see `Changes::read`);
    /// None for shared memory (uploaded by the copy) or a texture shaders
    /// can't read.
    signature_view: Option<ID3D11ShaderResourceView>,
    /// Its number (see `picture_number`), the window the hook copies the
    /// game's pictures from (the one the game draws in, which can be a child
    /// of the one recorded), and the name of the memory the hook tells where
    /// they are in, which it keeps open for as long as it copies them.
    number: u32,
    window: HWND,
    name: String,
}

impl Source {
    fn kind(&self) -> &'static str {
        match self.memory {
            None => "shared texture",
            Some(_) => "shared memory",
        }
    }

    /// The window the hook copies from is gone from the game (`pid`):
    /// destroyed, or its handle now another program's. The game made a new
    /// one, and draws there, and the hook is still on the old one: OBS's
    /// OpenGL capture copies only the device context it started on (every
    /// other one the game presents is passed over), and lets go of it only if
    /// the game resizes that window or deletes its GL context. A game that
    /// makes its window anew needn't do either: SDL leaves the GL context of
    /// a window it destroys as it is (ioquake3's `vid_restart` goes that
    /// way), and LWJGL 2 keeps its context for the new window. The hook then
    /// copies nothing, ever, and the picture stays as it last was, for every
    /// capturer; asking it to start over doesn't help while it holds one
    /// (issue #74). Not when it let go by itself, as it does when the game
    /// deletes the context first, or for Direct3D (it lets go of a swap
    /// chain that's released, or presented past for 16 frames): it closes
    /// its memory then. With shared memory, which this keeps open too, it's
    /// taken to still have it.
    fn orphaned(&self, pid: u32) -> bool {
        let gone = !super::system::window_alive(self.window) || super::system::window_pid(self.window) != pid;
        gone && (self.memory.is_some() || View::open(&self.name, std::mem::size_of::<u32>()).is_some())
    }

    /// The hook's picture now, as its info says. None: its memory's gone
    /// already (the hook makes it before it says it's up, so it let go of
    /// it since).
    fn open(gpu: &Gpu, info: &HookInfo, window: HWND) -> Result<Option<Self>> {
        if info.hook_ver_major > HOOK_VER_MAJOR {
            bail!("the hook is version {}.{}, newer than this app knows", info.hook_ver_major, info.hook_ver_minor);
        }
        let (cx, cy) = (info.cx, info.cy);
        if cx < 2 || cy < 2 {
            bail!("the game's picture is {cx}×{cy}");
        }
        let Some((name, view)) = picture_names(info, window).into_iter().find_map(|n| Some((n.clone(), View::open(&n, info.map_size as usize)?))) else {
            return Ok(None);
        };
        let (input, memory) = if info.capture_type == 1 {
            let handle = unsafe { *view.ptr::<u32>() } as usize;
            let mut texture: Option<ID3D11Texture2D> = None;
            unsafe { gpu.device.OpenSharedResource(HANDLE(handle as *mut _), &mut texture) }.context("can't open the game's shared texture")?;
            (texture.context("no shared texture")?, None)
        } else {
            let format = DXGI_FORMAT(info.format as i32);
            let upload = gpu.texture(cx, cy, format, D3D11_BIND_SHADER_RESOURCE.0 as u32, D3D11_USAGE_DEFAULT, 0).with_context(|| format!("can't take frames as {format:?}"))?;
            (upload, Some((view, info.pitch)))
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { input.GetDesc(&mut desc) };
        let copyable = matches!(desc.Format, DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS) && !info.flip;
        let view = if copyable { None } else { Some(super::quad::shader_view(gpu, &input)?) };
        let signature_view = if memory.is_some() { None } else { view.clone().or_else(|| super::quad::shader_view(gpu, &input).ok()) };
        Ok(Some(Self { cx, cy, flip: info.flip, input, view, memory, signature_view, number: info.map_id, window: hook_window(info.window), name }))
    }

    /// Copy the newest frame into `latest` (through `target`, its render
    /// target); its size there. None: no new one yet (shared memory, while
    /// the hook writes it).
    fn copy(&self, gpu: &Gpu, quad: &Quad, target: &ID3D11RenderTargetView, latest: &Latest, mutexes: &[Owned; 2]) -> Result<Option<(u32, u32)>> {
        if let Some((view, pitch)) = &self.memory {
            let data = view.ptr::<ShmemData>();
            let last = unsafe { std::ptr::read_volatile(&(*data).last_tex) };
            if !(0..=1).contains(&last) {
                return Ok(None);
            }
            // The hook writes one buffer while we read the other.
            let mutex = &mutexes[last as usize];
            let got = unsafe { WaitForSingleObject(mutex.0, 0) };
            if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
                return Ok(None);
            }
            let offset = unsafe { if last == 0 { (*data).tex1_offset } else { (*data).tex2_offset } } as usize;
            unsafe {
                gpu.context.UpdateSubresource(&self.input, 0, None, view.ptr::<u8>().add(offset).cast(), *pitch, 0);
                let _ = ReleaseMutex(mutex.0);
            }
        }
        let (w, h) = fit_within(self.cx, self.cy, latest.width, latest.height);
        match &self.view {
            None if (w, h) == (self.cx, self.cy) => {
                let region = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
                unsafe { gpu.context.CopySubresourceRegion(&latest.texture, 0, 0, 0, 0, &self.input, 0, Some(&region)) };
            }
            view => {
                let view = match view {
                    Some(v) => v.clone(),
                    None => super::quad::shader_view(gpu, &self.input)?,
                };
                let at = Placement {
                    dest: [0.0, 0.0, w as f32, h as f32],
                    uv: if self.flip { [0.0, 1.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0, 1.0] },
                    clip: RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 },
                    turns: 0,
                };
                quad.draw(gpu, target, (latest.width, latest.height), &view, &at, true);
            }
        }
        Ok(Some((w, h)))
    }
}

/// The hook's log, which it writes to a pipe named after the game's process:
/// passed on to ours (`game hook: …`).
struct LogPipe {
    name: Vec<u16>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LogPipe {
    fn start(pid: u32) -> Option<Self> {
        let name = wide(&format!(r"\\.\pipe\CaptureHook_Pipe{pid}"));
        // Duplex: the hook opens it for reading and writing.
        let pipe = unsafe {
            CreateNamedPipeW(PCWSTR(name.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT, 1, 1024, 1024, 0, None)
        };
        if pipe.is_invalid() {
            return None;
        }
        let pipe = Owned(pipe);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = thread::Builder::new()
            .name("game hook log".into())
            .spawn(move || {
                let pipe = pipe;
                if let Err(e) = unsafe { ConnectNamedPipe(pipe.0, None) } {
                    // Already connected is fine.
                    if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
                        return;
                    }
                }
                let mut buf = vec![0u8; 1024];
                let mut message = Vec::new();
                while !stop2.load(Ordering::Relaxed) {
                    let mut read = 0u32;
                    let ok = unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut read), None) };
                    message.extend_from_slice(&buf[..read as usize]);
                    match ok {
                        Ok(()) => {
                            if !stop2.load(Ordering::Relaxed) && !message.is_empty() {
                                let text = String::from_utf8_lossy(&message);
                                if let Some(text) = hook_said(text.trim_end_matches(['\0', '\n'])) {
                                    log::info!("game hook: {text}");
                                }
                            }
                            message.clear();
                        }
                        // More of the same message to come.
                        Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {}
                        Err(_) => break,
                    }
                }
            })
            .ok()?;
        Some(Self { name, stop, thread: Some(thread) })
    }
}

impl Drop for LogPipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The thread may be waiting for the hook to connect: connect and hang
        // up to end the wait.
        let me = unsafe {
            CreateFileW(PCWSTR(self.name.as_ptr()), FILE_GENERIC_WRITE.0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None)
        };
        if let Ok(h) = me {
            drop(Owned(h));
        }
        if let Some(t) = self.thread.take() {
            // A hook that stays connected and silent keeps it waiting: let it
            // go rather than hang (it ends when the game closes the pipe).
            let deadline = Instant::now() + Duration::from_millis(200);
            while !t.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

/// What the hook said, as the log has it: a game's swap chain (the hook
/// says it each time it starts on one, fifteen lines of it) on one line,
/// and not again while it's the same one (`None`).
fn hook_said(text: &str) -> Option<String> {
    static LAST_CHAIN: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let Some(rest) = text.strip_prefix("DXGI_SWAP_CHAIN_DESC:") else { return Some(text.to_owned()) };
    let fields: Vec<String> = rest
        .lines()
        .filter_map(|l| l.trim().split_once(':'))
        .map(|(k, v)| format!("{} {}", k.trim().trim_start_matches("BufferDesc."), v.trim()))
        .collect();
    let line = format!("swap chain: {}", fields.join(", "));
    let mut last = LAST_CHAIN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *last == line {
        return None;
    }
    *last = line.clone();
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_from_the_tool() {
        let o = parse_offsets(
            "[d3d8]\npresent=0x0\n[d3d9]\npresent=0x61c40\npresent_ex=0x1c6f0\npresent_swap=0x80a90\nd3d9_clsoff=0x4030\nis_d3d9ex_clsoff=0x55a0\n[dxgi]\npresent=0x19000\npresent1=0x194a0\nresize=0x36c30\nrelease=0x335a0\n",
        );
        assert_eq!(o.d3d9_present, 0x61c40);
        assert_eq!(o.d3d9_is_d3d9ex_clsoff, 0x55a0);
        assert_eq!(o.dxgi_resize, 0x36c30);
        assert_eq!(o.dxgi2_release, 0x335a0);
        assert_eq!(o.d3d8_present, 0);
    }

    #[test]
    fn window_handles_from_the_hook() {
        assert_eq!(hook_window(0x0004_0A2E).0 as isize, 0x0004_0A2E);
        // Sign-extended, as Windows passes them between 32- and 64-bit programs.
        assert_eq!(hook_window(0xFFFF_FFFE).0 as isize, -2);
    }

    #[test]
    fn hook_info_layout() {
        assert_eq!(std::mem::offset_of!(HookInfo, flip), 48);
        assert_eq!(std::mem::offset_of!(HookInfo, frame_interval), 56);
        assert_eq!(std::mem::offset_of!(HookInfo, offsets), 68);
        assert_eq!(std::mem::size_of::<GraphicsOffsets>(), 76);
    }

    /// The games that don't allow the hook, in any case; games with other
    /// anti-cheat aren't among them.
    #[test]
    fn games_that_dont_allow_the_hook() {
        for exe in ["cs2.exe", "CS2.EXE", "csgo.exe", "RobloxPlayerBeta.exe", "robloxplayerbeta.exe", "destiny2.exe"] {
            assert!(not_allowed(exe), "{exe}");
        }
        for exe in ["VALORANT-Win64-Shipping.exe", "FortniteClient-Win64-Shipping.exe", "r5apex.exe", "osu!.exe", "cs2", "dota2.exe"] {
            assert!(!not_allowed(exe), "{exe}");
        }
    }

    /// A failure the game kept the hook out of is told from the others
    /// through the error, whatever context goes round it.
    #[test]
    fn kept_out_is_told_through_context() {
        let e: anyhow::Error = KeptOut("kept out".into()).into();
        assert!(e.downcast_ref::<KeptOut>().is_some());
        let e = e.context("game hook");
        assert!(e.downcast_ref::<KeptOut>().is_some());
        assert!(anyhow::anyhow!("busy").downcast_ref::<KeptOut>().is_none());
    }
}
