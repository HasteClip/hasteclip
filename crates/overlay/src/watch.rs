//! Keeps the list of what's in the library up to date, and tells what's new.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, SystemTime};

use notify::{EventKind, RecursiveMode, Watcher};

use crate::library::{self, Item, Settling};

pub struct Found {
    pub items: Vec<Item>,
    /// Recorded just now.
    pub new: Vec<Item>,
}

pub fn start(lib: PathBuf, wake: impl Fn() + Send + 'static) -> Receiver<Found> {
    let (tx, found) = channel();
    std::thread::Builder::new()
        .name("library".into())
        .spawn(move || {
            let (events, changed) = channel::<notify::Result<notify::Event>>();
            // Kept for as long as the thread runs.
            let watcher = notify::recommended_watcher(events).and_then(|mut w| w.watch(&lib, RecursiveMode::Recursive).map(|()| w));
            if let Err(e) = &watcher {
                log::warn!("the library isn't watched: {e}");
            }
            let mut known: Option<HashSet<PathBuf>> = None;
            let mut settling = Settling::default();
            let mut writing: HashSet<PathBuf> = HashSet::new();
            let mut stale = true;
            loop {
                if stale && writing.is_empty() {
                    stale = false;
                    let items = library::scan(&lib);
                    let new = known.as_ref().map(|k| items.iter().filter(|i| !k.contains(&i.path) && recent(i.modified)).cloned().collect()).unwrap_or_default();
                    known = Some(items.iter().map(|i| i.path.clone()).collect());
                    if tx.send(Found { items, new }).is_err() {
                        return;
                    }
                    wake();
                }
                let wait = if writing.is_empty() { Duration::from_secs(3600) } else { Duration::from_millis(250) };
                match changed.recv_timeout(wait) {
                    Ok(Ok(e)) => {
                        for p in e.paths.iter().filter(|p| shown(&lib, p)) {
                            stale = true;
                            if !matches!(e.kind, EventKind::Remove(_)) {
                                writing.insert(p.clone());
                            }
                        }
                    }
                    Ok(Err(e)) => log::warn!("watching the library: {e}"),
                    Err(RecvTimeoutError::Timeout) => writing.retain(|p| p.exists() && !settling.settled(p)),
                    // Not watched: look now and then.
                    Err(RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(Duration::from_secs(5));
                        stale = true;
                    }
                }
            }
        })
        .expect("spawn library");
    found
}

/// A file the library shows, or a folder that may hold some; and the
/// moments, which its kill counts come from.
fn shown(lib: &Path, p: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(lib) else { return false };
    if rel == Path::new(".hasteclip/moments.json") {
        return true;
    }
    let hidden = rel.components().next().is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.'));
    !hidden && (library::kind_of(p).is_some() || (p.extension().is_none() && rel.components().count() == 1 && !p.is_dir()))
}

fn recent(t: SystemTime) -> bool {
    t.elapsed().map_or(true, |e| e < Duration::from_secs(90))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_what_is_new_once_it_is_whole() {
        let lib = std::env::temp_dir().join(format!("rewind-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        std::fs::create_dir_all(lib.join("Game")).unwrap();
        std::fs::write(lib.join("Game").join("old.mp4"), b"x").unwrap();
        let found = start(lib.clone(), || {});
        let wait = Duration::from_secs(6);
        let first = found.recv_timeout(wait).unwrap();
        assert_eq!((first.items.len(), first.new.len()), (1, 0));
        std::thread::sleep(Duration::from_millis(200));
        // Written aside, then given its name, in a folder that's new too.
        std::fs::create_dir_all(lib.join("Other")).unwrap();
        let part = lib.join("Other").join(".clip.mp4");
        std::fs::write(&part, b"clip").unwrap();
        std::fs::rename(&part, lib.join("Other").join("clip.mp4")).unwrap();
        let new: Vec<String> = std::iter::from_fn(|| found.recv_timeout(wait).ok()).map(|f| f.new).find(|n| !n.is_empty()).unwrap().into_iter().map(|i| i.title).collect();
        assert_eq!(new, ["clip"]);
        std::fs::remove_file(lib.join("Other").join("clip.mp4")).unwrap();
        let after = found.recv_timeout(wait).unwrap();
        assert_eq!((after.items.len(), after.new.len()), (1, 0));
        std::fs::remove_dir_all(lib).unwrap();
    }
}
