//! What the Windows backend asks the system: COM and Media Foundation setup,
//! the host clock, monitors, running processes, and the apps worth offering
//! as audio sources.

use std::collections::HashMap;
use std::sync::OnceLock;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::STGM_READ;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFStartup};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, GetLogicalDrives, QueryDosDeviceW, VerQueryValueW};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClientRect, GetWindow, GetWindowLongW, GetWindowRect, InternalGetWindowText,
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Interface, PCWSTR};

use crate::Device;

/// Join the multithreaded COM apartment (if this thread isn't in one already —
/// a UI thread stays in its single-threaded one, which works just as well).
///
/// The apartment is also kept alive for the whole process. Otherwise it's torn
/// down whenever its last thread ends (a preview or meters capture stopping),
/// which invalidates the WinRT factories windows-rs caches process-wide — the
/// next capture would crash using one.
pub(crate) fn com_init() {
    static KEEP_MTA: OnceLock<()> = OnceLock::new();
    KEEP_MTA.get_or_init(|| {
        // The cookie is never released: the apartment lives until exit.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Have Windows' multimedia scheduler (MMCSS) run this thread as `task`
/// ("Audio", "Capture": tasks Windows defines): it's woken on time even
/// while a game keeps every core busy. For threads that mostly sleep: a
/// thread that doesn't is held back by the scheduler. Lasts as long as the
/// thread. `HASTECLIP_NO_MMCSS=1` leaves threads as they are. A failure is
/// logged (the logger never waits: this is called from the threads that
/// can't, audio's and the frame pacer).
pub(crate) fn multimedia_thread(task: &str) {
    if std::env::var_os("HASTECLIP_NO_MMCSS").is_some() {
        return;
    }
    let mut index = 0u32;
    if let Err(e) = unsafe { windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW(&windows::core::HSTRING::from(task), &mut index) } {
        log::warn!("thread priority ({task}): {e}");
    }
}

/// Start Media Foundation, once per process.
pub(crate) fn mf_startup() -> Result<()> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| e.message()))
        .clone()
        .map_err(|e| anyhow!("Media Foundation isn't available ({e}) — on Windows N, install the Media Feature Pack"))
}

/// Host time in seconds: QueryPerformanceCounter, in the 100 ns units that
/// WASAPI and WGC timestamps use, so every source lands on one clock.
pub(crate) fn host_now() -> f64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0;
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1)
    });
    let mut now = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut now) };
    (now as i128 * 10_000_000 / freq as i128) as f64 / 1e7
}

// ---------------------------------------------------------------------------
// Monitors
// ---------------------------------------------------------------------------

struct Monitor {
    handle: HMONITOR,
    /// GDI device name, e.g. `\\.\DISPLAY1` — stable while the setup is.
    device: String,
    primary: bool,
    width: u32,
    height: u32,
    /// Refresh rate, Hz (0: not known).
    hz: u32,
}

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(handle: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<HMONITOR>) };
        out.push(handle);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize)) };
    let mut out: Vec<Monitor> = handles
        .into_iter()
        .filter_map(|handle| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            unsafe { GetMonitorInfoW(handle, &mut info as *mut _ as *mut MONITORINFO) }.ok().ok()?;
            let device = from_wide(&info.szDevice);
            // The mode's real pixels, whatever this process's DPI awareness.
            let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            let (width, height, hz) = if unsafe { EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool() {
                // 0 or 1 means the hardware's default: not known.
                (mode.dmPelsWidth, mode.dmPelsHeight, if mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 0 })
            } else {
                let r = info.monitorInfo.rcMonitor;
                ((r.right - r.left) as u32, (r.bottom - r.top) as u32, 0)
            };
            Some(Monitor { handle, device, primary: info.monitorInfo.dwFlags & 1 != 0, width, height, hz })
        })
        .collect();
    // The main display first: it's the default choice.
    out.sort_by_key(|m| !m.primary);
    out
}

/// Screens to capture; ids are GDI device names.
pub fn list_screens() -> Vec<Device> {
    monitors()
        .into_iter()
        .map(|m| {
            let n = m.device.trim_start_matches(r"\\.\DISPLAY");
            let main = if m.primary { ", main" } else { "" };
            Device { name: format!("Display {n} ({}×{}{main})", m.width, m.height), id: m.device }
        })
        .collect()
}

/// A display's refresh rate, by device name; `None`: the fastest display's
/// (a game can be on any of them).
pub(crate) fn display_refresh(id: Option<&str>) -> Option<u32> {
    let all = monitors();
    match id.filter(|id| !id.is_empty()) {
        Some(id) => all.iter().find(|m| m.device == id).map(|m| m.hz),
        None => all.iter().map(|m| m.hz).max(),
    }
    .filter(|&hz| hz > 0)
}

/// A monitor's size in pixels, by device name (`None`: the main one), else
/// the main one's.
pub(crate) fn display_pixels(id: Option<&str>) -> Option<(u32, u32)> {
    let all = monitors();
    let m = id.and_then(|id| all.iter().find(|m| m.device == id)).or_else(|| all.iter().find(|m| m.primary)).or(all.first())?;
    Some((m.width, m.height))
}

/// Display `id` (a GDI device name), if it's connected: not while it's gone
/// (a monitor that sleeps can go, as if unplugged).
pub(crate) fn connected_monitor(id: &str) -> Option<HMONITOR> {
    monitors().into_iter().find(|m| m.device == id).map(|m| m.handle)
}

/// Each graphics card, for the log: its name, memory and driver version
/// ("NVIDIA GeForce RTX 4060 Ti, 8.0 GB, driver 32.0.15.6614"), the one
/// Windows lists first (what draws the desktop, usually) first.
pub(crate) fn about_graphics_cards() -> Vec<String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIDevice, IDXGIFactory1};
    // SAFETY: plain DXGI queries.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return vec!["graphics cards: Windows wouldn't list them".into()] };
    // Windows can list one card more than once (after its driver was
    // reset or updated, its old entry stays till a restart): said once,
    // with how many times it's listed.
    struct Card {
        /// Vendor, device, subsystem and revision: what it is.
        id: (u32, u32, u32, u32),
        line: String,
        times: u32,
    }
    let mut cards: Vec<Card> = Vec::new();
    for adapter in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let name = from_wide(&desc.Description);
        // The driver's version, as Device Manager shows it.
        let driver = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.map_or_else(
            |_| String::new(),
            |v| {
                let v = v as u64;
                format!(", driver {}.{}.{}.{}", v >> 48, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
            },
        );
        let memory = desc.DedicatedVideoMemory as f64 / (1u64 << 30) as f64;
        let line = format!("graphics card: {name}, {memory:.1} GB{driver}");
        let id = (desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision);
        match cards.iter_mut().find(|c| c.id == id && c.line == line) {
            Some(c) => c.times += 1,
            None => cards.push(Card { id, line, times: 1 }),
        }
    }
    cards.into_iter().map(|c| if c.times > 1 { format!("{} (Windows lists this card {} times)", c.line, c.times) } else { c.line }).collect()
}

/// Each display, for the log: its name, size, refresh rate, scale, how
/// it's connected and whether HDR's on ("display \\.\DISPLAY1: DELL U2723QE,
/// 3840×2160 at 59.94 Hz, 150% scale, main, DisplayPort, HDR off"). How
/// it's connected matters: a display that sleeps over HDMI can go away as
/// if unplugged (issue #34 asked).
pub(crate) fn about_displays() -> Vec<String> {
    use windows::Win32::Devices::Display::*;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    // What Windows' display set-up says of each, by GDI name.
    struct Known {
        gdi: String,
        name: String,
        link: &'static str,
        hz: Option<f64>,
        hdr: Option<bool>,
    }
    let mut known: Vec<Known> = Vec::new();
    let (mut paths_n, mut modes_n) = (0u32, 0u32);
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_n, &mut modes_n) }.is_ok() {
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_n as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_n as usize];
        if unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut paths_n, paths.as_mut_ptr(), &mut modes_n, modes.as_mut_ptr(), None) }.is_ok() {
            paths.truncate(paths_n as usize);
            for p in &paths {
                let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: p.sourceInfo.adapterId,
                        id: p.sourceInfo.id,
                    },
                    ..Default::default()
                };
                if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
                    continue;
                }
                let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                        size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                        adapterId: p.targetInfo.adapterId,
                        id: p.targetInfo.id,
                    },
                    ..Default::default()
                };
                let named = unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0;
                let name = if named { from_wide(&target.monitorFriendlyDeviceName) } else { String::new() };
                let link = match p.targetInfo.outputTechnology {
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI => "HDMI",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL => "DisplayPort",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS => "built in",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI => "DVI",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15 => "VGA",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED => "UDI",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST => "Miracast (wireless)",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED => "an adapter (USB or dock)",
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL => "virtual",
                    _ => "a connection Windows doesn't name",
                };
                let r = p.targetInfo.refreshRate;
                let hz = (r.Denominator != 0).then(|| f64::from(r.Numerator) / f64::from(r.Denominator));
                let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                        size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                        adapterId: p.targetInfo.adapterId,
                        id: p.targetInfo.id,
                    },
                    ..Default::default()
                };
                // Bit 1: advanced colour (HDR) on.
                let hdr = (unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0).then_some(unsafe { color.Anonymous.value } & 2 != 0);
                known.push(Known { gdi: from_wide(&source.viewGdiDeviceName), name, link, hz, hdr });
            }
        }
    }
    monitors()
        .into_iter()
        .map(|m| {
            let found = known.iter().find(|k| k.gdi == m.device);
            let name = found.map(|k| k.name.as_str()).filter(|n| !n.is_empty()).map_or(String::new(), |n| format!(" {n},"));
            let hz = match found.and_then(|k| k.hz) {
                Some(hz) if (hz - hz.round()).abs() < 0.005 => format!("{hz:.0} Hz"),
                Some(hz) => format!("{hz:.2} Hz"),
                None => format!("{} Hz", m.hz),
            };
            let (mut dx, mut dy) = (0u32, 0u32);
            let scale = unsafe { GetDpiForMonitor(m.handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.map_or(String::new(), |()| format!(", {}% scale", dx * 100 / 96));
            let main = if m.primary { ", main" } else { "" };
            let link = found.map_or(String::new(), |k| format!(", {}", k.link));
            let hdr = match found.and_then(|k| k.hdr) {
                Some(true) => ", HDR on",
                Some(false) => ", HDR off",
                None => "",
            };
            format!("display {}:{name} {}×{} at {hz}{scale}{main}{link}{hdr}", m.device, m.width, m.height)
        })
        .collect()
}

/// How many times the displays have turned back on after Windows turned them
/// off (to save power, or with the PC asleep), or the PC woke from sleep,
/// from when this was first asked. Each of those, and the displays turning
/// off and the PC going to sleep, is said in the log as it happens, with its
/// time: what a recording that froze after one went through (issue #34).
pub(crate) fn display_wakes() -> u64 {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use windows::Win32::System::Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, POWERBROADCAST_SETTING, PowerRegisterSuspendResumeNotification, PowerSettingRegisterNotification};
    use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE};
    // The displays' state as Windows tells it: 0 off, 1 on, 2 dimmed
    // (`GUID_CONSOLE_DISPLAY_STATE`, without the big module it's in).
    const DISPLAY_STATE: windows::core::GUID = windows::core::GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
    static STATE: AtomicU32 = AtomicU32::new(1);
    static WAKES: AtomicU64 = AtomicU64::new(0);
    static ASKED: std::sync::Once = std::sync::Once::new();
    unsafe extern "system" fn told(_: *const c_void, kind: u32, setting: *const c_void) -> u32 {
        if kind != PBT_POWERSETTINGCHANGE || setting.is_null() {
            return 0;
        }
        let s = setting as *const POWERBROADCAST_SETTING;
        // SAFETY: Windows hands a setting with `DataLength` bytes of data.
        unsafe {
            if (*s).PowerSetting == DISPLAY_STATE && (*s).DataLength >= 4 {
                let data = (s as *const u8).add(std::mem::offset_of!(POWERBROADCAST_SETTING, Data));
                let now = std::ptr::read_unaligned(data as *const u32);
                match (STATE.swap(now, Ordering::AcqRel), now) {
                    (was, 0) if was != 0 => log::info!("the displays turned off"),
                    (0, now) if now != 0 => {
                        log::info!("the displays turned back on");
                        WAKES.fetch_add(1, Ordering::AcqRel);
                    }
                    _ => {}
                }
            }
        }
        0
    }
    unsafe extern "system" fn slept(_: *const c_void, kind: u32, _: *const c_void) -> u32 {
        match kind {
            PBT_APMSUSPEND => log::info!("the PC is going to sleep"),
            // Sent at every wake (and another one too when it's by a person).
            PBT_APMRESUMEAUTOMATIC => {
                log::info!("the PC woke up");
                WAKES.fetch_add(1, Ordering::AcqRel);
            }
            _ => {}
        }
        0
    }
    ASKED.call_once(|| {
        // Kept for good: Windows is told where they are.
        let recipient = |callback: unsafe extern "system" fn(*const c_void, u32, *const c_void) -> u32| {
            let params = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(callback), Context: std::ptr::null_mut() }));
            windows::Win32::Foundation::HANDLE(params as *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS as *mut c_void)
        };
        let mut handle = std::ptr::null_mut();
        if let Err(e) = unsafe { PowerSettingRegisterNotification(&DISPLAY_STATE, DEVICE_NOTIFY_CALLBACK, recipient(told), &mut handle) }.ok() {
            log::warn!("can't tell when the displays turn back on: {e}");
        }
        let mut handle = std::ptr::null_mut();
        if let Err(e) = unsafe { PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, recipient(slept), &mut handle) }.ok() {
            log::warn!("can't tell when the PC sleeps: {e}");
        }
    });
    WAKES.load(Ordering::Acquire)
}

/// Whether this session is locked (its lock screen up), if Windows says.
pub(crate) fn session_locked() -> Option<bool> {
    use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx};
    let mut buf = windows::core::PWSTR::null();
    let mut bytes = 0u32;
    unsafe { WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut bytes) }.ok()?;
    // SAFETY: Windows hands a WTSINFOEXW of `bytes`, freed below.
    let flags = unsafe {
        let info = buf.0 as *const WTSINFOEXW;
        let flags = (!info.is_null() && bytes as usize >= std::mem::size_of::<WTSINFOEXW>() && (*info).Level == 1).then(|| (*info).Data.WTSInfoExLevel1.SessionFlags as u32);
        WTSFreeMemory(buf.0 as *mut std::ffi::c_void);
        flags
    };
    match flags? {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// The monitor with this device name, else the main one.
pub(crate) fn find_monitor(id: &str) -> HMONITOR {
    monitors()
        .into_iter()
        .find(|m| m.device == id)
        .map(|m| m.handle)
        .unwrap_or_else(|| unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

/// Where a display is on the desktop, by device name: its left, top, width
/// and height, in the desktop's pixels. `None` if it isn't there.
pub fn display_bounds(id: &str) -> Option<[i32; 4]> {
    let m = monitors().into_iter().find(|m| m.device == id)?;
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(m.handle, &mut info) }.ok().ok()?;
    let r = info.rcMonitor;
    Some([r.left, r.top, r.right - r.left, r.bottom - r.top])
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Process {
    pub pid: u32,
    pub parent: u32,
    /// Executable file name, e.g. `Discord.exe`.
    pub exe: String,
}

/// Every running process.
pub(crate) fn processes() -> Vec<Process> {
    let mut out = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return out };
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
    while ok {
        out.push(Process { pid: entry.th32ProcessID, parent: entry.th32ParentProcessID, exe: from_wide(&entry.szExeFile) });
        ok = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snap) };
    out
}

/// Processes by pid, for walking up parent chains.
pub(crate) struct ProcessTree {
    by_pid: HashMap<u32, Process>,
}

impl ProcessTree {
    pub(crate) fn snapshot() -> Self {
        Self::of(processes())
    }

    pub(crate) fn of(processes: Vec<Process>) -> Self {
        Self { by_pid: processes.into_iter().map(|p| (p.pid, p)).collect() }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Process> {
        self.by_pid.values()
    }

    pub(crate) fn get(&self, pid: u32) -> Option<&Process> {
        self.by_pid.get(&pid)
    }

    /// `pid`'s parent, grandparent, … (stops at a loop or after a sane depth,
    /// since pids get reused).
    pub(crate) fn ancestors(&self, pid: u32) -> impl Iterator<Item = &Process> {
        let mut cur = self.by_pid.get(&pid).map(|p| p.parent);
        let mut depth = 0;
        std::iter::from_fn(move || {
            let p = self.by_pid.get(&cur?)?;
            depth += 1;
            if depth > 32 || p.pid == 0 || Some(p.parent) == Some(p.pid) {
                cur = None;
            } else {
                cur = Some(p.parent);
            }
            (depth <= 32).then_some(p)
        })
    }

    /// Whether `pid` is `exe` or was started (directly or not) by it — what a
    /// process-tree capture of that app would include.
    pub(crate) fn belongs_to(&self, pid: u32, exe: &str) -> bool {
        self.get(pid).is_some_and(|p| p.exe.eq_ignore_ascii_case(exe)) || self.ancestors(pid).any(|p| p.exe.eq_ignore_ascii_case(exe))
    }

    /// The top processes of an app: those running `exe` whose parent isn't
    /// also `exe`. Capturing their trees captures the whole app once.
    pub(crate) fn roots_of(&self, exe: &str) -> Vec<u32> {
        let mut roots: Vec<u32> = self
            .iter()
            .filter(|p| p.exe.eq_ignore_ascii_case(exe))
            .filter(|p| !self.ancestors(p.pid).any(|a| a.exe.eq_ignore_ascii_case(exe)))
            .map(|p| p.pid)
            .collect();
        roots.sort_unstable();
        roots
    }
}

/// Processes that have an audio session on any output device — the ones that
/// play (or have played) sound.
pub(crate) fn audio_session_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    let result = (|| -> windows::core::Result<()> {
        let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
        for i in 0..unsafe { devices.GetCount()? } {
            let Ok(device) = (unsafe { devices.Item(i) }) else { continue };
            let Ok(manager) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else { continue };
            let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else { continue };
            for k in 0..unsafe { sessions.GetCount()? } {
                let Ok(session) = (unsafe { sessions.GetSession(k) }) else { continue };
                let Ok(session) = session.cast::<IAudioSessionControl2>() else { continue };
                // S_OK (0) means it *is* the system sounds session.
                if unsafe { session.IsSystemSoundsSession() }.0 == 0 {
                    continue;
                }
                if let Ok(pid) = unsafe { session.GetProcessId() } {
                    if pid != 0 {
                        pids.push(pid);
                    }
                }
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        log::warn!("couldn't list audio sessions: {e}");
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// The id of the output device called `name` (its name as
/// [`crate::audio::list_audio_devices`] gives it, which is cpal's: the
/// endpoint's friendly name), or of the default one for
/// [`crate::audio::DEFAULT_DEVICE`]. None if it isn't connected.
pub(crate) fn render_device_id(name: &str) -> Option<String> {
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    let id_of = |device: &windows::Win32::Media::Audio::IMMDevice| -> Option<String> {
        let id = unsafe { device.GetId() }.ok()?;
        let text = unsafe { id.to_string() }.ok();
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(id.0 as *const _)) };
        text
    };
    if name == crate::audio::DEFAULT_DEVICE {
        return id_of(&unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?);
    }
    let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }.ok()?;
    for i in 0..unsafe { devices.GetCount() }.ok()? {
        let Ok(device) = (unsafe { devices.Item(i) }) else { continue };
        let Ok(props) = (unsafe { device.OpenPropertyStore(STGM_READ) }) else { continue };
        let Ok(value) = (unsafe { props.GetValue(&PKEY_Device_FriendlyName) }) else { continue };
        if value.to_string() == name {
            return id_of(&device);
        }
    }
    None
}

/// What to call the program `exe`, running as `pid`: its file description
/// ("FxSound"), else its executable without ".exe".
pub(crate) fn program_name(pid: u32, exe: &str) -> String {
    image_path(pid)
        .and_then(|path| file_description(&path))
        .unwrap_or_else(|| exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe).to_owned())
}

// ---------------------------------------------------------------------------
// Apps
// ---------------------------------------------------------------------------

/// Shell and system processes that own windows but aren't apps anyone records.
const NOT_APPS: [&str; 9] = [
    "explorer.exe",
    "ApplicationFrameHost.exe",
    "SystemSettings.exe",
    "TextInputHost.exe",
    "ShellExperienceHost.exe",
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "LockApp.exe",
    "ShellHost.exe",
];

/// Top-level windows a person would call "the app's window": visible,
/// unowned, titled, not a tool window, and not cloaked (hidden by Windows
/// without being minimized: suspended Store apps, other virtual desktops).
fn app_windows() -> Vec<(HWND, u32)> {
    unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<(HWND, u32)>) };
        unsafe {
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if IsWindowVisible(hwnd).as_bool()
                && !owned
                && cloaked == 0
                && ex_style & WS_EX_TOOLWINDOW.0 == 0
                // Has a title. Read without asking the window (which waits
                // for it: one of ours, busy, held up the capture for as long).
                && InternalGetWindowText(hwnd, &mut [0u16; 2]) > 0
            {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                out.push((hwnd, pid));
            }
        }
        true.into()
    }
    let mut out = Vec::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut out as *mut _ as isize)) };
    out
}

/// Apps the user could add as an audio source: processes with a real window
/// or an audio session, by executable, named by their file description.
pub fn list_apps() -> Vec<Device> {
    com_init();
    let mut pids: Vec<u32> = app_windows().into_iter().map(|(_, pid)| pid).collect();
    pids.extend(audio_session_pids());
    apps_of(pids, true)
}

/// Apps whose window can be recorded ([`crate::VideoSource::Apps`]).
pub fn list_windowed_apps() -> Vec<Device> {
    apps_of(app_windows().into_iter().map(|(_, pid)| pid).collect(), false)
}

/// The executable of the app in focus (`osu!.exe`).
pub fn foreground_exe() -> Option<String> {
    foreground_app().map(|f| f.exe)
}

/// Processes as apps: by executable, named by their file description, without
/// shell processes (or HasteClip itself, unless `with_own`), sorted by name.
fn apps_of(mut pids: Vec<u32>, with_own: bool) -> Vec<Device> {
    let own = std::process::id();
    if with_own {
        // Listed whether or not it's playing anything right now.
        pids.push(own);
    }
    let mut seen = std::collections::HashSet::new();
    let mut apps: Vec<Device> = pids
        .into_iter()
        .filter(|&pid| (with_own || pid != own) && pid != 0 && seen.insert(pid))
        .filter_map(|pid| {
            let path = image_path(pid)?;
            let exe = std::path::Path::new(&path).file_name()?.to_string_lossy().into_owned();
            if NOT_APPS.iter().any(|n| n.eq_ignore_ascii_case(&exe)) {
                return None;
            }
            let name = file_description(&path).unwrap_or_else(|| exe.trim_end_matches(".exe").to_owned());
            Some(Device { id: exe, name })
        })
        .collect();
    if !with_own {
        let own_exe = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        apps.retain(|a| own_exe.as_deref().is_none_or(|own| !a.id.eq_ignore_ascii_case(own)));
    }
    apps.sort_by_key(|d| (d.name.to_lowercase(), d.id.to_lowercase()));
    apps.dedup_by(|a, b| a.id.eq_ignore_ascii_case(&b.id));
    apps
}

// ---------------------------------------------------------------------------
// App windows to record
// ---------------------------------------------------------------------------

/// The window to record for an app: its biggest window that isn't minimized,
/// else its biggest window at all (a minimized game keeps its last picture).
pub(crate) fn find_app_window(exe: &str) -> Option<HWND> {
    let mut exes: HashMap<u32, Option<String>> = HashMap::new();
    let mut best: Option<(bool, i64, HWND)> = None;
    for (hwnd, pid) in app_windows() {
        let matches = exes
            .entry(pid)
            .or_insert_with(|| image_path(pid).and_then(|p| Some(std::path::Path::new(&p).file_name()?.to_string_lossy().into_owned())))
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(exe));
        if !matches {
            continue;
        }
        let shown = !unsafe { IsIconic(hwnd) }.as_bool();
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(hwnd, &mut r) };
        let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
        if best.is_none_or(|(s, a, _)| (shown, area) > (s, a)) {
            best = Some((shown, area, hwnd));
        }
    }
    best.map(|(_, _, h)| h)
}

/// The window in focus.
pub(crate) struct Foreground {
    pub hwnd: HWND,
    /// Its app's executable.
    pub exe: String,
    /// A main window (the kind [`find_app_window`] picks), not a dialog or popup.
    pub main: bool,
}

/// Whether Windows is showing the cursor, and which cursor image it uses
/// (for the cursor log).
pub fn cursor_state() -> Option<(bool, usize)> {
    use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};
    let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    // SAFETY: a CURSORINFO with its size set.
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    Some((info.flags.0 & CURSOR_SHOWING.0 != 0, info.hCursor.0 as usize))
}

/// The focused window's app: its executable's name and full path.
pub fn foreground_app_path() -> Option<(String, std::path::PathBuf)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return None;
        }
        let path = std::path::PathBuf::from(image_path(pid)?);
        Some((path.file_name()?.to_string_lossy().into_owned(), path))
    }
}

/// The window in focus, if one is.
pub(crate) fn foreground_window() -> Option<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_invalid()).then_some(hwnd)
}

pub(crate) fn foreground_app() -> Option<Foreground> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let exe = exe_of(pid)?;
        let main = app_windows().iter().any(|(h, _)| *h == hwnd);
        Some(Foreground { hwnd, exe, main })
    }
}

/// A process's executable name, cached (asked ten times a second for the
/// focused window).
fn exe_of(pid: u32) -> Option<String> {
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, HashMap<u32, Option<String>>)>> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    // Pids get reused: forget everything now and then.
    if cache.as_ref().is_none_or(|(t, _)| t.elapsed() > std::time::Duration::from_secs(10)) {
        *cache = Some((std::time::Instant::now(), HashMap::new()));
    }
    let map = &mut cache.as_mut().unwrap().1;
    map.entry(pid)
        .or_insert_with(|| image_path(pid).and_then(|p| Some(std::path::Path::new(&p).file_name()?.to_string_lossy().into_owned())))
        .clone()
}

/// Whether a window isn't showing: minimized, hidden, or cloaked (Windows
/// hides it without minimizing, as on another virtual desktop). Its capture
/// then delivers nothing new.
pub(crate) fn window_hidden(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || cloaked != 0
    }
}

/// Whether a window is minimized.
pub(crate) fn window_minimized(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd) }.as_bool()
}

/// Whether a window still exists.
pub(crate) fn window_alive(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// The size any window on any display fits in: the widest display's width by
/// the tallest display's height (a portrait monitor is taller than the main one).
pub(crate) fn largest_display_box() -> (u32, u32) {
    monitors().iter().fold((2, 2), |(w, h), m| (w.max(m.width), h.max(m.height)))
}

/// The main display and its size.
pub(crate) fn primary_monitor() -> (HMONITOR, u32, u32) {
    monitor_with_size(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

fn monitor_with_size(handle: HMONITOR) -> (HMONITOR, u32, u32) {
    let (w, h) = monitors().into_iter().find(|m| m.handle == handle).map_or((1920, 1080), |m| (m.width, m.height));
    (handle, w, h)
}

/// Where a window's client area (the picture, without title bar and borders)
/// sits inside a capture of the whole window, in pixels: (x, y, width, height).
/// WGC captures the window's visible frame bounds, which is the origin here.
pub(crate) fn client_area_in_capture(hwnd: HWND) -> Option<(u32, u32, u32, u32)> {
    unsafe {
        // Physical pixels whatever this thread's DPI awareness, so client and
        // frame coordinates agree with each other and with the captured image.
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = (|| {
            let mut frame = RECT::default();
            DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).ok()?;
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client).ok()?;
            let mut origin = POINT::default();
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return None;
            }
            let x = (origin.x - frame.left).max(0) as u32;
            let y = (origin.y - frame.top).max(0) as u32;
            Some((x, y, client.right.max(0) as u32, client.bottom.max(0) as u32))
        })();
        SetThreadDpiAwarenessContext(previous);
        result
    }
}

/// App `exe`'s main window's inside (see [`find_app_window`]), in pixels,
/// if it's open and not minimized.
pub fn app_window_size(exe: &str) -> Option<(u32, u32)> {
    let hwnd = find_app_window(exe).filter(|h| !window_minimized(*h))?;
    let (_, _, w, h) = client_area_in_capture(hwnd)?;
    (w >= 2 && h >= 2).then_some((w, h))
}

/// The full path of the app a window belongs to.
pub(crate) fn window_app_path(hwnd: HWND) -> Option<std::path::PathBuf> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    image_path(pid).map(Into::into)
}

/// The process a window belongs to.
pub(crate) fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Where a window is on the desktop (left, top, right, bottom), to tell
/// whether it moved or changed size.
pub(crate) fn window_place(hwnd: HWND) -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    (r.left, r.top, r.right, r.bottom)
}

/// The display a window is on (most of it).
pub(crate) fn window_monitor(hwnd: HWND) -> HMONITOR {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
}

/// Whether a window covers `monitor` (a fullscreen game on it).
pub(crate) fn fullscreen_on(hwnd: HWND, monitor: HMONITOR) -> bool {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    let on = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) } == monitor;
    on && covers_display(hwnd)
}

/// Whether a window covers its whole display (a fullscreen game).
pub(crate) fn covers_display(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut r = RECT::default();
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let covers = GetWindowRect(hwnd, &mut r).is_ok()
            && GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
            && r.left <= info.rcMonitor.left
            && r.top <= info.rcMonitor.top
            && r.right >= info.rcMonitor.right
            && r.bottom >= info.rcMonitor.bottom;
        SetThreadDpiAwarenessContext(previous);
        covers
    }
}

/// A command for a helper program, run without a console window (this is a
/// GUI app: each run would otherwise flash one).
pub(crate) fn hidden_command(exe: &std::path::Path) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new(exe);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Full path of a process's executable. Asked of the process when it lets
/// us open it, else of the system. Some processes keep every other program
/// out: anti-cheat does that with its game, and such a game was missing from
/// every list of apps and never recorded (issue #62).
pub(crate) fn image_path(pid: u32) -> Option<String> {
    opened_image_path(pid).or_else(|| system_image_path(pid))
}

/// A process's executable's path, asked of the process itself.
fn opened_image_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(handle);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// A process's executable's path, asked of the system, which tells anyone
/// without the process being opened. It says it as a device path
/// (`\Device\HarddiskVolume3\…`), given here on its drive (see [`drive_path`]).
fn system_image_path(pid: u32) -> Option<String> {
    windows_core::link!("ntdll.dll" "system" fn NtQuerySystemInformation(class: i32, info: *mut core::ffi::c_void, len: u32, returned: *mut u32) -> i32);
    // UNICODE_STRING: its lengths are in bytes.
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }
    // SYSTEM_PROCESS_ID_INFORMATION: a pid in, its executable's path out.
    #[repr(C)]
    struct ProcessIdInformation {
        pid: usize,
        image_name: UnicodeString,
    }
    const SYSTEM_PROCESS_ID_INFORMATION: i32 = 88;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    let mut buf = vec![0u16; 512];
    // A path longer than the room given: the room it needs comes back, and
    // it's asked again with that.
    for _ in 0..2 {
        let mut info = ProcessIdInformation {
            pid: pid as usize,
            image_name: UnicodeString { length: 0, maximum_length: (buf.len() * 2) as u16, buffer: buf.as_mut_ptr() },
        };
        // SAFETY: the structure this class takes, its text going into `buf`,
        // whose size in bytes it says.
        let status = unsafe {
            NtQuerySystemInformation(SYSTEM_PROCESS_ID_INFORMATION, (&raw mut info).cast(), std::mem::size_of::<ProcessIdInformation>() as u32, std::ptr::null_mut())
        };
        let needed = (info.image_name.maximum_length as usize).div_ceil(2).min(u16::MAX as usize / 2);
        if status == STATUS_INFO_LENGTH_MISMATCH && needed > buf.len() {
            buf = vec![0u16; needed];
            continue;
        }
        let len = (info.image_name.length as usize / 2).min(buf.len());
        if status < 0 || len == 0 {
            return None;
        }
        return Some(drive_path(&String::from_utf16_lossy(&buf[..len]), &drives()));
    }
    None
}

/// Each drive letter with the device it stands for (`C:`,
/// `\Device\HarddiskVolume3`).
fn drives() -> Vec<(String, String)> {
    // SAFETY: no arguments.
    let letters = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| letters & (1u32 << i) != 0)
        .filter_map(|i| {
            let drive = format!("{}:", (b'A' + i) as char);
            let name: Vec<u16> = drive.encode_utf16().chain([0]).collect();
            let mut buf = [0u16; 512];
            // SAFETY: a NUL-terminated name and room for the answer: the
            // devices it stands for, each ending in a NUL, the first in use.
            let len = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buf)) };
            (len > 0).then(|| (drive, from_wide(&buf))).filter(|(_, device)| !device.is_empty())
        })
        .collect()
}

/// A device path (`\Device\HarddiskVolume3\Games\x.exe`) as the usual kind:
/// on its drive's letter (`C:\Games\x.exe`, its device matched whole, so
/// Volume1 isn't taken for Volume10), or as a network share's
/// (`\\server\share\…`), else in the form Windows' file functions take a
/// device path in (`\\?\GLOBALROOT\Device\…`).
fn drive_path(device_path: &str, drives: &[(String, String)]) -> String {
    // What follows `device` in the path, when the path is on it.
    let on = |device: &str| {
        let rest = device_path.get(device.len()..)?;
        (!device.is_empty() && device_path[..device.len()].eq_ignore_ascii_case(device) && rest.starts_with('\\')).then_some(rest)
    };
    if let Some((drive, rest)) = drives.iter().find_map(|(drive, device)| Some((drive, on(device)?))) {
        return format!("{drive}{rest}");
    }
    if let Some(rest) = on(r"\Device\Mup") {
        return format!(r"\{rest}");
    }
    format!(r"\\?\GLOBALROOT{device_path}")
}

/// Whether process `pid` lets us open it, as the game capture hook does
/// first (see `hook::HookCapture::start`). Anti-cheat keeps every other
/// program out of its game's process.
pub(crate) fn can_open(pid: u32) -> bool {
    // SAFETY: a handle closed as soon as it's had.
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(handle) => {
            let _ = unsafe { CloseHandle(handle) };
            true
        }
        Err(_) => false,
    }
}

/// Whether process `pid` runs as administrator (elevated): `None` when its
/// token can't be read. The game capture hook can't get into one from a
/// program that doesn't (Windows keeps hooks out of programs above them).
pub(crate) fn runs_elevated(pid: u32) -> Option<bool> {
    // SAFETY: a handle closed as soon as it's had.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let elevated = token_elevated(process);
    let _ = unsafe { CloseHandle(process) };
    elevated
}

/// Whether HasteClip itself runs as administrator.
pub(crate) fn elevated() -> bool {
    static OWN: OnceLock<bool> = OnceLock::new();
    *OWN.get_or_init(|| token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false))
}

/// Whether `process`'s token says it's elevated.
fn token_elevated(process: windows::Win32::Foundation::HANDLE) -> Option<bool> {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    let mut token = windows::Win32::Foundation::HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    let read = unsafe { GetTokenInformation(token, TokenElevation, Some((&raw mut elevation).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len) };
    let _ = unsafe { CloseHandle(token) };
    read.ok().map(|()| elevation.TokenIsElevated != 0)
}

/// One run of a game: its process, and when it started (Windows gives a
/// process's number to another once it's gone).
pub(crate) type Launch = (u32, u64);

/// The run of the program a window belongs to (see [`Launch`]), if its
/// process lets us ask.
pub(crate) fn launch_of(hwnd: HWND) -> Option<Launch> {
    use windows::Win32::Foundation::FILETIME;
    let pid = window_pid(hwnd);
    // SAFETY: a handle closed as soon as it's had.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    let read = unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    Some((pid, (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)))
}

/// Whether a window's program takes messages within `within`: it isn't
/// busy (a game still loading may not). The game capture hook loads when
/// the game's window takes its next message.
pub(crate) fn responding(hwnd: HWND, within: std::time::Duration) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};
    let ms = within.as_millis().min(u128::from(u32::MAX)) as u32;
    unsafe { SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, ms, None) }.0 != 0
}

/// What a window's program calls itself (its file description, as Task
/// Manager shows it), else its executable's name without `.exe`.
pub(crate) fn window_app_name(hwnd: HWND, exe: &str) -> String {
    let stem = exe.len().checked_sub(4).filter(|&n| exe.get(n..).is_some_and(|e| e.eq_ignore_ascii_case(".exe"))).map_or(exe, |n| &exe[..n]);
    window_app_path(hwnd).and_then(|p| file_description(&p.to_string_lossy())).unwrap_or_else(|| stem.to_owned())
}

/// The "File description" from an executable's version info — what Task
/// Manager shows ("Discord", "Spotify"), unlike the exe name. Cached: reading
/// it from disk for every app each time a list opens is slow.
fn file_description(path: &str) -> Option<String> {
    static CACHE: std::sync::Mutex<Option<HashMap<String, Option<String>>>> = std::sync::Mutex::new(None);
    if let Some(known) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(path) {
        return known.clone();
    }
    let found = read_file_description(path);
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(path.to_owned(), found.clone());
    found
}

fn read_file_description(path: &str) -> Option<String> {
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr().cast()).ok()?;
        let query = |key: &str| -> Option<(*const u8, u32)> {
            let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            VerQueryValueW(data.as_ptr().cast(), PCWSTR(key.as_ptr()), &mut ptr, &mut len)
                .as_bool()
                .then_some((ptr as *const u8, len))
                .filter(|(p, len)| !p.is_null() && *len > 0)
        };
        let (ptr, len) = query(r"\VarFileInfo\Translation")?;
        let translations = std::slice::from_raw_parts(ptr as *const u16, (len / 2) as usize);
        let candidates = translations.chunks_exact(2).map(|t| (t[0], t[1])).chain([(0x0409, 0x04B0), (0x0409, 0x04E4)]);
        for (lang, cp) in candidates {
            if let Some((ptr, len)) = query(&format!(r"\StringFileInfo\{lang:04x}{cp:04x}\FileDescription")) {
                // The length said can be too long (see `version_string`):
                // never read past the end of `data` for it.
                let room = (data.as_ptr_range().end as usize).saturating_sub(ptr as usize) / 2;
                let text = std::slice::from_raw_parts(ptr as *const u16, (len as usize).min(room));
                if let Some(s) = version_string(text) {
                    return Some(s);
                }
            }
        }
        None
    }
}

/// A string from an executable's version info, as `VerQueryValueW` gives it:
/// up to its NUL, trimmed; `None` if that leaves nothing. The length it says
/// can run past the NUL: Spotify's is in bytes, not characters (16 for
/// "Spotify"), so the start of the next entry came with it ("Spotify\0" then
/// "8\u{16}\u{1}FileV") and was saved as the app's name.
fn version_string(text: &[u16]) -> Option<String> {
    let s = from_wide(text);
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// A NUL-terminated UTF-16 buffer as a String.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// The icon of the running app whose executable is `exe` (`Discord.exe`), as
/// `size`×`size` RGBA (straight alpha, rows top to bottom). `None` when it
/// isn't running (only a running one says where its executable is) or has
/// no icon.
pub fn app_icon(exe: &str, size: u32) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HGDIOBJ, SelectObject,
    };
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHDefExtractIconW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};
    let path = processes().into_iter().find(|p| p.exe.eq_ignore_ascii_case(exe)).and_then(|p| image_path(p.pid))?;
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let file = windows::core::PCWSTR(wide.as_ptr());
    // The executable's icon at `size`, made from its biggest picture: the
    // standard "large" icon is 32×32, which blown up showed its pixels (a
    // round icon looked like an octagon).
    let mut icon = HICON::default();
    // SAFETY: a NUL-terminated path and a place for the one icon asked for
    // (the size's high word, the small icon's, is 0: none).
    let sized = unsafe { SHDefExtractIconW(file, 0, 0, Some(&mut icon), None, size & 0xFFFF) };
    if sized.is_err() || sized == windows::Win32::Foundation::S_FALSE || icon.is_invalid() {
        // No icon of its own in the file: the one the shell shows for it.
        let mut info = SHFILEINFOW::default();
        // SAFETY: a NUL-terminated path, and `info` sized for SHFILEINFOW.
        let got = unsafe { SHGetFileInfoW(file, FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON) };
        if got == 0 || info.hIcon.is_invalid() {
            return None;
        }
        icon = info.hIcon;
    }
    let (w, h) = (size as i32, size as i32);
    // Drawn into a 32-bit top-down bitmap we can read.
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let bmi = BITMAPINFO { bmiHeader: header, ..Default::default() };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: GDI objects made here, and released before returning.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let dib = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(_) => {
                let _ = DeleteDC(dc);
                let _ = DestroyIcon(icon);
                return None;
            }
        };
        let old = SelectObject(dc, HGDIOBJ(dib.0));
        let drawn = DrawIconEx(dc, 0, 0, icon, w, h, 0, None, DI_NORMAL).is_ok();
        let n = (w * h * 4) as usize;
        let mut px = if drawn && !bits.is_null() { std::slice::from_raw_parts(bits as *const u8, n).to_vec() } else { Vec::new() };
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        let _ = DestroyIcon(icon);
        if px.is_empty() {
            return None;
        }
        // BGRA, premultiplied, to RGBA with straight alpha. An icon without
        // an alpha channel (old style) draws with alpha 0: opaque then.
        let any_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
            if !any_alpha {
                p[3] = 255;
            } else if p[3] > 0 && p[3] < 255 {
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some(px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// A description ends at its NUL, whatever length was said; one with
    /// nothing in it is none (the exe's name is used then).
    #[test]
    fn a_description_ends_at_its_nul() {
        // Spotify's: 16 characters said for "Spotify", the next entry after it.
        assert_eq!(version_string(&wide("Spotify\u{0}8\u{16}\u{1}FileV")).as_deref(), Some("Spotify"));
        // Its length exactly, with no NUL in it.
        assert_eq!(version_string(&wide("Discord")).as_deref(), Some("Discord"));
        assert_eq!(version_string(&wide(" Discord \u{0}\u{0}")).as_deref(), Some("Discord"));
        assert_eq!(version_string(&wide("\u{0}8\u{16}\u{1}FileV")), None);
        assert_eq!(version_string(&wide("  ")), None);
        assert_eq!(version_string(&[]), None);
    }

    /// A device path comes back on its drive's letter, its device matched
    /// whole and in any case; on the network as a share; else in the form
    /// Windows' file functions take.
    #[test]
    fn device_paths_on_their_drives() {
        let drives = [("C:".to_owned(), r"\Device\HarddiskVolume1".to_owned()), ("D:".to_owned(), r"\Device\HarddiskVolume10".to_owned())];
        assert_eq!(drive_path(r"\Device\HarddiskVolume10\Games\x.exe", &drives), r"D:\Games\x.exe");
        assert_eq!(drive_path(r"\Device\HarddiskVolume1\Windows\x.exe", &drives), r"C:\Windows\x.exe");
        assert_eq!(drive_path(r"\device\harddiskvolume1\x.exe", &drives), r"C:\x.exe");
        assert_eq!(drive_path(r"\Device\Mup\server\share\x.exe", &drives), r"\\server\share\x.exe");
        assert_eq!(drive_path(r"\Device\CdRom0\x.exe", &drives), r"\\?\GLOBALROOT\Device\CdRom0\x.exe");
        // A drive whose device came back empty matches nothing.
        assert_eq!(drive_path(r"\Device\HarddiskVolume1\x.exe", &[("C:".to_owned(), String::new())]), r"\\?\GLOBALROOT\Device\HarddiskVolume1\x.exe");
    }

    /// The system says where this test's own executable is, on its drive.
    #[test]
    fn the_system_says_where_a_process_is() {
        let exe = std::env::current_exe().unwrap().to_string_lossy().to_lowercase();
        assert_eq!(system_image_path(std::process::id()).map(|p| p.to_lowercase()), Some(exe));
    }

    /// A process no other program may open, as anti-cheat makes its game's
    /// (issue #62): it's still found, by where its executable is, and known
    /// to be shut.
    #[test]
    fn a_shut_process_is_still_found() {
        use std::os::windows::io::AsRawHandle;
        // As HasteClip runs: without the right to open any process, which
        // CI's runner gives the tests (and nothing can be shut out from).
        turn_off_debug_privilege();
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let ping = std::path::Path::new(&system).join(r"System32\PING.EXE");
        let mut child = hidden_command(&ping).args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = child.id();
        let open_before = can_open(pid);
        shut_out(windows::Win32::Foundation::HANDLE(child.as_raw_handle()));
        let (open_after, opened, found) = (can_open(pid), opened_image_path(pid), image_path(pid));
        let _ = child.kill();
        let _ = child.wait();
        assert!(open_before);
        assert!(!open_after, "still opens with its access list emptied: does this run with the right to open any process (SeDebugPrivilege)?");
        assert_eq!(opened, None);
        let found = found.expect("found without opening it").to_lowercase();
        assert!(found.ends_with(r"\ping.exe") && found.as_bytes().get(1) == Some(&b':'), "{found}");
    }

    /// Turns off this process's right to open any process whatever its
    /// access list (SeDebugPrivilege), for the rest of the test run. Most
    /// processes never have it on; then this changes nothing.
    fn turn_off_debug_privilege() {
        use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
        use windows::Win32::Security::{
            AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_DEBUG_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_PRIVILEGES_ATTRIBUTES,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        // SAFETY: this process's own token, closed when done with; the
        // privileges asked for live through the call.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token).unwrap();
            let mut luid = LUID::default();
            LookupPrivilegeValueW(windows::core::PCWSTR::null(), SE_DEBUG_NAME, &mut luid).unwrap();
            let off = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: TOKEN_PRIVILEGES_ATTRIBUTES(0) }] };
            AdjustTokenPrivileges(token, false, Some(&raw const off), 0, None, None).unwrap();
            let _ = CloseHandle(token);
        }
    }

    /// Empties a process's access list, so no one may open it any more (its
    /// owner may still change the list): what anti-cheat does with its game.
    fn shut_out(process: windows::Win32::Foundation::HANDLE) {
        use windows::Win32::Security::{
            ACL, ACL_REVISION, DACL_SECURITY_INFORMATION, InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, SECURITY_DESCRIPTOR,
            SetKernelObjectSecurity, SetSecurityDescriptorDacl,
        };
        // SAFETY: an empty list and a descriptor pointing at it, both kept
        // here until the process has taken them.
        unsafe {
            let mut acl = ACL::default();
            InitializeAcl(&mut acl, std::mem::size_of::<ACL>() as u32, ACL_REVISION).unwrap();
            let mut sd = SECURITY_DESCRIPTOR::default();
            let psd = PSECURITY_DESCRIPTOR((&raw mut sd).cast());
            // SECURITY_DESCRIPTOR_REVISION.
            InitializeSecurityDescriptor(psd, 1).unwrap();
            SetSecurityDescriptorDacl(psd, true, Some(&raw const acl), false).unwrap();
            SetKernelObjectSecurity(process, DACL_SECURITY_INFORMATION, psd).unwrap();
        }
    }
}
