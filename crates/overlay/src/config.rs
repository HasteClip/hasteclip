//! What the overlay itself remembers. Everything about recording is
//! HasteClip's own to keep.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const NAME: &str = "hasteclip";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hotkey: String,
    pub volume: f32,
    pub muted: bool,
    /// The screen the overlay's shown on, by the name Windows has for it;
    /// empty: the one the game's on. `None`: it hasn't been asked yet.
    pub screen: Option<String>,
    /// The language chosen, by its code; `None`: Windows' own.
    pub language: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self { hotkey: crate::win::Hotkey::DEFAULT.to_string(), volume: 0.8, muted: false, screen: None, language: None }
    }
}

fn dir(var: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(std::env::temp_dir, PathBuf::from).join(NAME)
}

pub fn local_dir() -> PathBuf {
    dir("LOCALAPPDATA").join("overlay")
}

fn path() -> PathBuf {
    dir("APPDATA").join("overlay.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let write = || {
            std::fs::create_dir_all(dir("APPDATA"))?;
            std::fs::write(path(), serde_json::to_vec_pretty(self)?)
        };
        if let Err(e) = write() {
            log::warn!("settings weren't saved: {e}");
        }
    }
}
