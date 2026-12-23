//! Times of day as the person reads them: "14:51" or "2:51 PM", as chosen
//! in Settings (the system's way, unless another's picked). Clip titles,
//! "Saved … at", voice samples: every time of day shown goes through here.
//! File names and the log keep 24 hours: they're for sorting, not reading.

use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Timelike;

use crate::settings::Clock;

/// Whether times are shown with AM and PM.
static TWELVE: AtomicBool = AtomicBool::new(false);

/// Show times as `clock` says, from now on (at start-up and when it's
/// changed in Settings).
pub fn set(clock: Clock) {
    let twelve = match clock {
        Clock::System => system_twelve(),
        Clock::H24 => false,
        Clock::H12 => true,
    };
    if TWELVE.swap(twelve, Ordering::Relaxed) != twelve {
        log::info!("clock: times shown in {} hours ({clock:?})", if twelve { 12 } else { 24 });
    }
}

/// Hours, minutes and seconds: "14:51:01", or "2:51:01 PM".
pub fn time(t: &impl Timelike) -> String {
    shown(t.hour(), t.minute(), Some(t.second()), TWELVE.load(Ordering::Relaxed))
}

/// Hours and minutes: "14:51", or "2:51 PM".
pub fn hm(t: &impl Timelike) -> String {
    shown(t.hour(), t.minute(), None, TWELVE.load(Ordering::Relaxed))
}

/// A time of day on a 12-hour clock (with AM or PM) or a 24-hour one.
fn shown(h: u32, m: u32, s: Option<u32>, twelve: bool) -> String {
    let secs = s.map(|s| format!(":{s:02}")).unwrap_or_default();
    if twelve {
        let half = if h < 12 { "AM" } else { "PM" };
        format!("{}:{m:02}{secs} {half}", if h.is_multiple_of(12) { 12 } else { h % 12 })
    } else {
        format!("{h:02}:{m:02}{secs}")
    }
}

/// Whether the system shows times with AM and PM: Windows' short time
/// format (Region settings).
#[cfg(windows)]
fn system_twelve() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;
    let (key, name) = (HSTRING::from(r"Control Panel\International"), HSTRING::from("sShortTime"));
    let mut buf = [0u16; 80];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the buffer and its size in bytes go together.
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    if r.is_err() {
        return false;
    }
    let format = String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1).min(buf.len())]);
    // "h:mm tt" against "HH:mm": a small h is the 12-hour clock's.
    format.contains('h')
}

/// Whether the system shows times with AM and PM: the hour format of the
/// locale, with System Settings' "24-hour time" switch in it.
#[cfg(target_os = "macos")]
fn system_twelve() -> bool {
    use objc2_foundation::{NSDateFormatter, NSLocale, ns_string};
    let locale = NSLocale::currentLocale();
    let format = NSDateFormatter::dateFormatFromTemplate_options_locale(ns_string!("j"), 0, Some(&locale));
    format.is_some_and(|f| f.to_string().contains('a'))
}

/// Whether the system shows times with AM and PM: the time format of the
/// locale times are shown in (`LC_TIME`, else `LANG`), asked without
/// changing the app's own.
#[cfg(target_os = "linux")]
fn system_twelve() -> bool {
    // SAFETY: an empty name is the environment's locale; the one made is
    // only read from, then freed.
    unsafe {
        let loc = libc::newlocale(libc::LC_TIME_MASK, c"".as_ptr(), std::ptr::null_mut());
        if loc.is_null() {
            return false;
        }
        let p = libc::nl_langinfo_l(libc::T_FMT, loc);
        let twelve = !p.is_null() && {
            let f = std::ffi::CStr::from_ptr(p).to_string_lossy();
            // en_US: "%r" (%I:%M:%S %p); en_GB, de_DE: "%T", "%H:%M:%S".
            ["%r", "%I", "%l", "%p"].iter().any(|s| f.contains(s))
        };
        libc::freelocale(loc);
        twelve
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn system_twelve() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::shown;

    #[test]
    fn twelve_and_twenty_four_hours() {
        assert_eq!(shown(14, 5, Some(9), false), "14:05:09");
        assert_eq!(shown(0, 30, None, false), "00:30");
        assert_eq!(shown(14, 5, Some(9), true), "2:05:09 PM");
        assert_eq!(shown(0, 30, None, true), "12:30 AM");
        assert_eq!(shown(12, 0, None, true), "12:00 PM");
        assert_eq!(shown(9, 59, None, true), "9:59 AM");
    }
}
