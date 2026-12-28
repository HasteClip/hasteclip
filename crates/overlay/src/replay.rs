//! What just happened: the last of what HasteClip keeps while it clips, or
//! of the recording it's making, to look through while that goes on.
//!
//! What's clipped comes through memory HasteClip shares (`look_back` in
//! docs/control.md); the end of a recording is copied out of its file.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use capture::held::{self, Memory};
use serde_json::Value;

/// The last seconds, where HasteClip's answer to `look_back` says they are:
/// in memory it shares, so nothing's written to the drive.
pub fn in_memory(answer: &Receiver<Value>) -> Result<PathBuf> {
    let a = answer.recv_timeout(Duration::from_secs(20)).ok().context("HasteClip didn't answer")?;
    ensure!(a["ok"] == true, "{}", crate::app::refusal(a["why"].as_str().unwrap_or_default()));
    let (name, len) = a["memory"].as_str().zip(a["bytes"].as_u64()).context("HasteClip's answer wasn't understood")?;
    let memory = Memory::open(name, len as usize).context("HasteClip's memory can't be read")?;
    let path = held::new_path();
    held::hold(&path, Arc::new(memory));
    // Within the library, whatever's answered.
    let folder = PathBuf::from(a["folder"].as_str().unwrap_or_default());
    let inside = folder.components().all(|c| matches!(c, std::path::Component::Normal(_)));
    let kills = a["kills"].as_array().into_iter().flatten().filter_map(|k| Some((k[0].as_f64()?, k[1].as_str()?.to_owned()))).collect();
    LOOKS.lock().unwrap().push(Look { path: path.clone(), folder: if inside { folder } else { PathBuf::new() }, kills });
    Ok(path)
}

/// What's looked at in memory.
struct Look {
    path: PathBuf,
    folder: PathBuf,
    /// Seconds before its end, and what.
    kills: Vec<(f64, String)>,
}

static LOOKS: Mutex<Vec<Look>> = Mutex::new(Vec::new());

fn look<T: Default>(path: &Path, f: impl FnOnce(&Look) -> T) -> T {
    LOOKS.lock().unwrap().iter().find(|l| l.path == path).map(f).unwrap_or_default()
}

/// Where in the library a clip of what's looked at in memory goes.
pub fn folder(path: &Path) -> PathBuf {
    look(path, |l| l.folder.clone())
}

/// The kills in what's looked at in memory: seconds before its end, and what.
pub fn kills(path: &Path) -> Vec<(f64, String)> {
    look(path, |l| l.kills.clone())
}

/// Let go of what's in memory. (A player still on it has it till it ends.)
pub fn let_go(which: impl Fn(&Path) -> bool) {
    LOOKS.lock().unwrap().retain(|l| {
        let goes = which(&l.path);
        if goes {
            held::release(&l.path);
        }
        !goes
    });
}

/// Where copies of a recording's end are, for as long as they're looked at.
fn copies() -> PathBuf {
    crate::config::local_dir().join("replay")
}

pub fn is_copy(path: &Path) -> bool {
    path.starts_with(copies())
}

/// The last `secs` of the recording being made, `so_far` long, copied out.
pub fn from_recording(lib: &Path, so_far: f64, secs: f64) -> Result<PathBuf> {
    let file = being_recorded(lib).context("the recording's file isn't there")?;
    let dir = copies();
    std::fs::create_dir_all(&dir)?;
    // Those from before; one that's still open stays till next time.
    for e in std::fs::read_dir(&dir)?.flatten() {
        let _ = std::fs::remove_file(e.path());
    }
    let to = dir.join(format!("{}.mp4", SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis()));
    copy_end(&file, (so_far - secs).max(0.0), &to)?;
    Ok(to)
}

fn copy_end(file: &Path, from: f64, to: &Path) -> Result<()> {
    let out = media::ffmpeg().args(["-v", "error", "-y", "-ss", &format!("{from:.3}"), "-i"]).arg(file).args(["-map", "0", "-c", "copy"]).arg(to).stdin(std::process::Stdio::null()).output()?;
    ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// The recording being written: in a hidden folder, whole up to its last
/// second.
fn being_recorded(lib: &Path) -> Option<PathBuf> {
    let dirs = std::iter::once(lib.to_owned()).chain(std::fs::read_dir(lib).ok()?.flatten().map(|e| e.path()));
    dirs.flat_map(|d| std::fs::read_dir(d.join(".writing")).into_iter().flatten().flatten())
        .filter(|e| e.file_name().to_string_lossy().starts_with("recording_"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording that's still being written: in fragments, its index empty,
    /// its last fragment cut short.
    #[test]
    fn copies_the_end_of_an_unfinished_recording() {
        let l = std::env::temp_dir().join(format!("rewind-replay-{}", std::process::id()));
        std::fs::create_dir_all(&l).unwrap();
        let whole = l.join("whole.mp4");
        let ok = media::ffmpeg()
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=30", "-f", "lavfi", "-i", "sine=440:d=30", "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "frag_keyframe+empty_moov+default_base_moof"])
            .arg(&whole)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let bytes = std::fs::read(&whole).unwrap();
        let part = l.join(".writing");
        std::fs::create_dir_all(&part).unwrap();
        std::fs::write(part.join("recording_2026-12-01_10-00-00.mp4"), &bytes[..bytes.len() - 4000]).unwrap();
        let file = being_recorded(&l).unwrap();
        let to = l.join("end.mp4");
        copy_end(&file, 20.0, &to).unwrap();
        let info = media::probe(&to).unwrap();
        assert!((8.0..=11.0).contains(&info.duration), "{}", info.duration);
        assert_eq!(info.audio.len(), 1);
        std::fs::remove_dir_all(l).unwrap();
    }
}
