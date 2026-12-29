//! The overlay's texts. They're English in the code; the other languages are
//! in `lang/`, by the English text. It's Windows' language unless another is
//! chosen in the bar.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Lang {
    pub code: &'static str,
    /// What it calls itself.
    pub name: &'static str,
    /// Windows' name for it, for dates.
    locale: &'static str,
    /// Its number in Windows (the low 10 bits of a language's).
    windows: u16,
    pub texts: &'static str,
}

macro_rules! lang {
    ($code:literal, $name:literal, $locale:literal, $n:literal) => {
        Lang { code: $code, name: $name, locale: $locale, windows: $n, texts: include_str!(concat!("../lang/", $code, ".json")) }
    };
}

pub const ALL: [Lang; 10] = [
    Lang { code: "en", name: "English", locale: "en-US", windows: 0x09, texts: "{}" },
    lang!("de", "Deutsch", "de-DE", 0x07),
    lang!("es", "Español", "es-ES", 0x0a),
    lang!("fr", "Français", "fr-FR", 0x0c),
    lang!("pl", "Polski", "pl-PL", 0x15),
    lang!("pt", "Português", "pt-BR", 0x16),
    lang!("tr", "Türkçe", "tr-TR", 0x1f),
    lang!("uk", "Українська", "uk-UA", 0x22),
    lang!("ru", "Русский", "ru-RU", 0x19),
    lang!("zh", "中文", "zh-CN", 0x04),
];

/// The one in use, once it's known.
static NOW: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Use the language `code`; Windows' for `None`, or one there isn't.
pub fn set(code: Option<&str>) {
    let known = code.and_then(|c| ALL.iter().position(|l| l.code == c));
    NOW.store(known.unwrap_or_else(windows_own), Ordering::Relaxed);
}

/// Windows' language; English if it isn't one of these.
fn windows_own() -> usize {
    // SAFETY: no arguments, no memory involved.
    let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3ff;
    ALL.iter().position(|l| l.windows == id).unwrap_or(0)
}

fn index() -> usize {
    if NOW.load(Ordering::Relaxed) == usize::MAX {
        set(std::env::var("HASTECLIP_OVERLAY_LANG").ok().as_deref());
    }
    NOW.load(Ordering::Relaxed)
}

pub fn now() -> &'static Lang {
    &ALL[index()]
}

fn texts(i: usize) -> &'static HashMap<String, String> {
    static TEXTS: [OnceLock<HashMap<String, String>>; ALL.len()] = [const { OnceLock::new() }; ALL.len()];
    TEXTS[i].get_or_init(|| serde_json::from_str(ALL[i].texts).expect("checked by the tests"))
}

/// `en` in the language in use.
pub fn tr(en: &'static str) -> &'static str {
    texts(index()).get(en).map_or(en, |s| s)
}

/// "1 clip", "3 clips".
pub fn clips(n: usize) -> String {
    let slavic = |one: bool| match (n % 10, n % 100) {
        _ if one => "#one",
        (2..=4, x) if !(12..=14).contains(&x) => "#few",
        _ => "#many",
    };
    let form = match now().code {
        "ru" | "uk" => slavic(n % 10 == 1 && n % 100 != 11),
        "pl" => slavic(n == 1),
        _ if n == 1 => "#one",
        _ => "#many",
    };
    match tr(form) {
        "#one" => format!("{n} clip"),
        "#many" => format!("{n} clips"),
        s => format!("{n} {s}"),
    }
}

/// "18 December", as it's said where the language is; with its year if it's
/// not `year`.
pub fn day(d: chrono::NaiveDate, year: i32) -> String {
    use chrono::Datelike;
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{DATE_MONTHDAY, GetDateFormatEx};
    use windows::core::HSTRING;
    let date = SYSTEMTIME { wYear: d.year() as u16, wMonth: d.month() as u16, wDay: d.day() as u16, ..Default::default() };
    let mut buf = [0u16; 80];
    // SAFETY: a valid date, string and buffer, which knows its length.
    let n = unsafe { GetDateFormatEx(&HSTRING::from(now().locale), DATE_MONTHDAY, Some(&date), None, Some(&mut buf), None) };
    let name = if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { d.format("%B %-d").to_string() };
    match now().code {
        _ if d.year() == year => name,
        "zh" => format!("{}年{name}", d.year()),
        _ => format!("{name} {}", d.year()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text in the code is in every language, and none that isn't.
    #[test]
    fn every_text_is_there_in_every_language() {
        let mut wanted: Vec<String> = ["#one", "#few", "#many"].map(String::from).into();
        for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap().flatten() {
            let code = std::fs::read_to_string(f.path()).unwrap();
            for (i, _) in code.match_indices("tr(\"") {
                if !code[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                    wanted.push(serde_json::from_str(&code[i + 3..i + 5 + code[i + 4..].find('"').unwrap()]).unwrap());
                }
            }
        }
        wanted.sort();
        wanted.dedup();
        assert!(wanted.len() > 140, "{}", wanted.len());
        for (i, l) in ALL.iter().enumerate().skip(1) {
            let mut has: Vec<&String> = texts(i).keys().collect();
            has.sort();
            assert_eq!(has, wanted.iter().collect::<Vec<_>>(), "{}", l.code);
            assert!(texts(i).values().all(|t| !t.trim().is_empty()));
        }
    }
}
