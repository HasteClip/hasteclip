//! Run as administrator (Windows only, Settings' App pane): a game that
//! runs as administrator keeps other programs' hands off it. Its keys
//! reach no program below it (HasteClip's shortcuts don't work while it's
//! in front), and game capture can't get into it. HasteClip running as
//! administrator too, they do.
//!
//! How: a task in Windows' Task Scheduler starts HasteClip with the highest
//! rights, without asking each time. Making the task, or removing it, asks
//! once (Windows' own prompt). Started any other way (the Start menu, with
//! the computer, an update), HasteClip starts that task and leaves it to
//! the one it starts; if the task can't be started, it runs as it is.
//!
//! macOS and Linux have nothing like it to need: shortcuts there reach
//! HasteClip whatever runs in front, so it isn't offered.

/// Whether it's offered here.
pub const OFFERED: bool = cfg!(windows);

/// What the copy started by the task is given: so it knows it's that one.
pub const FROM_TASK: &str = "--from-admin-task";

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod stub {
    pub fn is_elevated() -> bool {
        false
    }
    pub fn set(_on: bool) -> Result<(), String> {
        Err("not on this system".into())
    }
    pub fn start_elevated(_background: bool) -> bool {
        false
    }
    pub fn take_background() -> bool {
        false
    }
}
#[cfg(not(windows))]
pub use stub::*;

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt as _;
    use std::path::PathBuf;
    use std::process::Command;

    /// The task's name, in the Task Scheduler's library.
    const TASK: &str = "HasteClip (administrator)";
    /// No console window for `schtasks`.
    const NO_WINDOW: u32 = 0x0800_0000;
    /// How long a start passed on to the task may still say to start in
    /// the tray (the one it starts reads it within a second or two).
    const BACKGROUND_FRESH: std::time::Duration = std::time::Duration::from_secs(60);

    /// Whether HasteClip runs as administrator now.
    pub fn is_elevated() -> bool {
        capture::win::elevated()
    }

    /// Make the task (`on`) or remove it. Windows asks first, in its own
    /// prompt, and this waits for the answer (so never on the window's
    /// thread): said no to, it's an error saying so.
    pub fn set(on: bool) -> Result<(), String> {
        if on {
            let exe = std::env::current_exe().map_err(|e| format!("can't find HasteClip's program: {e}"))?;
            let xml = task_xml(&exe);
            let file = std::env::temp_dir().join(format!("hasteclip-admin-task-{}.xml", std::process::id()));
            // Windows' Task Scheduler reads its XML as UTF-16.
            let mut bytes = vec![0xFF, 0xFE];
            bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
            std::fs::write(&file, bytes).map_err(|e| format!("can't write the task: {e}"))?;
            let r = run_elevated("schtasks.exe", &format!("/create /tn \"{TASK}\" /xml \"{}\" /f", file.display()));
            let _ = std::fs::remove_file(&file);
            r?;
            log::info!("admin: the task that starts HasteClip as administrator is made");
        } else {
            if !task_exists() {
                return Ok(());
            }
            run_elevated("schtasks.exe", &format!("/delete /tn \"{TASK}\" /f"))?;
            log::info!("admin: the task that starts HasteClip as administrator is removed");
        }
        Ok(())
    }

    /// Whether the task is there.
    fn task_exists() -> bool {
        Command::new("schtasks.exe").args(["/query", "/tn", TASK]).creation_flags(NO_WINDOW).output().is_ok_and(|o| o.status.success())
    }

    /// Start HasteClip as administrator through the task, `background`
    /// (started with the computer: to the tray) or not. Whether it started:
    /// then this copy has nothing more to do.
    pub fn start_elevated(background: bool) -> bool {
        let marker = background_marker();
        if background {
            let _ = std::fs::write(&marker, b"");
        }
        match Command::new("schtasks.exe").args(["/run", "/tn", TASK]).creation_flags(NO_WINDOW).output() {
            Ok(o) if o.status.success() => {
                log::info!("admin: started HasteClip as administrator, through its task{}", if background { ", to the tray" } else { "" });
                true
            }
            r => {
                let _ = std::fs::remove_file(&marker);
                let why = match r {
                    Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_owned(),
                    Err(e) => format!("{e:#}"),
                };
                log::warn!("admin: couldn't start HasteClip as administrator ({why}); running as it is");
                false
            }
        }
    }

    /// In the copy the task started: whether the one that started it was
    /// started with the computer (so this goes to the tray too).
    pub fn take_background() -> bool {
        let marker = background_marker();
        let fresh = std::fs::metadata(&marker).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age < BACKGROUND_FRESH);
        let _ = std::fs::remove_file(&marker);
        fresh
    }

    fn background_marker() -> PathBuf {
        std::env::temp_dir().join("hasteclip-admin-start-in-tray")
    }

    /// The task: HasteClip, as this user, with the highest rights, when
    /// asked (never by itself), at normal priority (a task's own is below
    /// normal, too low to capture games), never stopped for running long or
    /// on battery.
    fn task_xml(exe: &std::path::Path) -> String {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
            (Ok(d), Ok(u)) => format!("<UserId>{}</UserId>", esc(&format!("{d}\\{u}"))),
            (_, Ok(u)) => format!("<UserId>{}</UserId>", esc(&u)),
            _ => String::new(),
        };
        let dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Starts HasteClip as administrator, so its shortcuts and game capture work in games that run as administrator. Made by HasteClip (Settings, Run as administrator), which removes it when that's turned off.</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      {user}
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{}</Command>
      <Arguments>{}</Arguments>
      <WorkingDirectory>{}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
            esc(&exe.display().to_string()),
            super::FROM_TASK,
            esc(&dir),
        )
    }

    /// Run `program` with `args` as administrator, Windows asking first,
    /// and wait for it: an error if it was said no to, or failed.
    fn run_elevated(program: &str, args: &str) -> Result<(), String> {
        use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        use windows::core::{HSTRING, w};
        let (file, params) = (HSTRING::from(program), HSTRING::from(args));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: windows::core::PCWSTR(file.as_ptr()),
            lpParameters: windows::core::PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: the strings outlive the call; the process handle asked
        // for is closed below. The shell wants COM on the thread it's called
        // on, let go of again if it was started here.
        let started = unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let started = ShellExecuteExW(&mut info);
            if com.is_ok() {
                CoUninitialize();
            }
            started
        };
        if let Err(e) = started {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() { "Windows wasn't allowed to".to_owned() } else { format!("{e}") });
        }
        if info.hProcess.is_invalid() {
            return Err("it didn't start".into());
        }
        // SAFETY: the handle ShellExecuteExW gave, closed once read.
        let code = unsafe {
            let waited = WaitForSingleObject(info.hProcess, 30_000);
            let mut code = 1u32;
            let read = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
            if waited != WAIT_OBJECT_0 || read.is_err() { None } else { Some(code) }
        };
        match code {
            Some(0) => Ok(()),
            Some(c) => Err(format!("Windows' Task Scheduler said no (code {c})")),
            None => Err("Windows' Task Scheduler didn't answer".into()),
        }
    }
}
