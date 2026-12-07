//! What this computer is, for the start of the log: what so many bug
//! reports turn on and leave out, or get wrong. Its processor and memory,
//! its graphics cards and their drivers, its displays (how they're
//! connected, how fast, HDR or not) and its default sound devices (a sound
//! "enhancer" set as the output records everything twice: issue #41).
//! Nothing here asks the person for anything (no permission dialog), and
//! it can take a moment: ask it off the UI thread.

/// A line for each part of the computer.
pub fn computer() -> Vec<String> {
    let mut lines = Vec::new();
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
    let memory = match (crate::total_memory(), free_memory()) {
        (Some(total), Some(free)) => format!("; {} of memory, {} free", gb(total), gb(free)),
        (Some(total), None) => format!("; {} of memory", gb(total)),
        _ => String::new(),
    };
    lines.push(format!("processor: {}, {threads} threads{memory}", processor().unwrap_or_else(|| "not known".into())));
    lines.extend(platform::graphics_cards());
    lines.extend(platform::displays());
    lines.push(sound());
    lines.extend(platform::more());
    lines
}

/// "31.9 GB".
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

/// The processor's name, as it says it.
fn processor() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        // Every x86-64 processor answers these.
        if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
            let mut bytes = Vec::with_capacity(48);
            for leaf in 0x8000_0002u32..=0x8000_0004 {
                let r = __cpuid(leaf);
                for word in [r.eax, r.ebx, r.ecx, r.edx] {
                    bytes.extend_from_slice(&word.to_le_bytes());
                }
            }
            let name = String::from_utf8_lossy(&bytes).trim_matches(char::from(0)).split_whitespace().collect::<Vec<_>>().join(" ");
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 128];
        let mut len = buf.len();
        // SAFETY: a buffer and its length, as sysctlbyname takes.
        if unsafe { libc::sysctlbyname(c"machdep.cpu.brand_string".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } == 0 {
            let name = String::from_utf8_lossy(&buf[..len.min(buf.len())]).trim_matches(char::from(0)).trim().to_owned();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let info = std::fs::read_to_string("/proc/cpuinfo").ok()?;
        return info.lines().find_map(|l| l.strip_prefix("model name").and_then(|r| r.split_once(':')).map(|(_, n)| n.trim().to_owned()));
    }
    #[allow(unreachable_code)]
    None
}

/// Memory free for programs now, in bytes.
fn free_memory() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: a struct with its size set, as it takes.
        unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
        Some(status.ullAvailPhys)
    }
    #[cfg(target_os = "linux")]
    {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kb * 1024)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    None
}

/// The sound devices the system uses now, and how many there are.
fn sound() -> String {
    let d = crate::audio::list_audio_devices();
    let or = |name: &Option<String>| name.clone().unwrap_or_else(|| "none".into());
    format!(
        "sound: output {}, input {} (the system's defaults; {} outputs, {} inputs in all)",
        or(&d.default_output),
        or(&d.default_input),
        d.outputs.len(),
        d.inputs.len()
    )
}

#[cfg(target_os = "windows")]
mod platform {
    pub(super) fn graphics_cards() -> Vec<String> {
        crate::win::system::about_graphics_cards()
    }

    pub(super) fn displays() -> Vec<String> {
        crate::win::system::about_displays()
    }

    pub(super) fn more() -> Vec<String> {
        crate::win::system::elevated().then(|| "HasteClip runs as administrator".to_owned()).into_iter().collect()
    }
}

#[cfg(target_os = "linux")]
mod platform {
    /// Each card's driver and what it is (its name is in the app's line
    /// about the card it draws with), and NVIDIA's driver version.
    pub(super) fn graphics_cards() -> Vec<String> {
        let mut out = Vec::new();
        let Ok(cards) = std::fs::read_dir("/sys/class/drm") else { return out };
        let mut names: Vec<String> = cards.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("card") && !n.contains('-')).collect();
        names.sort();
        for name in names {
            let Ok(uevent) = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/uevent")) else { continue };
            let field = |key: &str| uevent.lines().find_map(|l| l.strip_prefix(key)).map(str::to_owned);
            let driver = field("DRIVER=").unwrap_or_else(|| "no".into());
            let id = field("PCI_ID=").unwrap_or_default();
            let maker = match id.split(':').next().unwrap_or("") {
                "10DE" => "NVIDIA",
                "1002" => "AMD",
                "8086" => "Intel",
                _ => "a",
            };
            out.push(format!("graphics card: {maker} card ({id}), {driver} driver"));
        }
        if let Ok(v) = std::fs::read_to_string("/proc/driver/nvidia/version")
            && let Some(line) = v.lines().next()
        {
            out.push(format!("NVIDIA driver: {}", line.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
        out
    }

    pub(super) fn displays() -> Vec<String> {
        crate::list_screens()
            .into_iter()
            .map(|s| {
                let hz = crate::linux::display_refresh(Some(s.id.as_str())).map_or(String::new(), |hz| format!(" at {hz} Hz"));
                format!("display {}: {}{hz}", s.id, s.name)
            })
            .collect()
    }

    pub(super) fn more() -> Vec<String> {
        let mut out = Vec::new();
        // SAFETY: a struct for the answer, as uname takes.
        let mut u: libc::utsname = unsafe { std::mem::zeroed() };
        if unsafe { libc::uname(&mut u) } == 0 {
            let text = |f: &[libc::c_char]| f.iter().take_while(|&&c| c != 0).map(|&c| c as u8 as char).collect::<String>();
            out.push(format!("kernel: Linux {}", text(&u.release)));
        }
        // SAFETY: no arguments.
        if unsafe { libc::geteuid() } == 0 {
            out.push("HasteClip runs as root".to_owned());
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod platform {
    /// The app's line about the card it draws with names it (Metal).
    pub(super) fn graphics_cards() -> Vec<String> {
        Vec::new()
    }

    /// Without ScreenCaptureKit, which could ask for the screen recording
    /// permission.
    pub(super) fn displays() -> Vec<String> {
        crate::mac::about_displays()
    }

    pub(super) fn more() -> Vec<String> {
        Vec::new()
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
mod platform {
    pub(super) fn graphics_cards() -> Vec<String> {
        Vec::new()
    }
    pub(super) fn displays() -> Vec<String> {
        Vec::new()
    }
    pub(super) fn more() -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    /// The computer's lines: its processor and sound are always there.
    #[test]
    fn says_what_the_computer_is() {
        let lines = super::computer();
        eprintln!("{}", lines.join("\n"));
        assert!(lines.iter().any(|l| l.starts_with("processor: ")), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("sound: ")), "{lines:?}");
    }
}
