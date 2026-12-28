//! Videos held in memory instead of in a file: the last seconds, to look
//! back at without anything written to the drive.
//!
//! [`Memory`] is a piece of memory another app of the same user can open by
//! its name (a named section, which Windows lets no other user open), so a
//! controller asks for the last seconds (`look_back`, in `docs/control.md`)
//! and reads them where HasteClip put them, without a copy.
//!
//! What reads a video goes by its path, so one held here has a path too
//! ([`new_path`]), of a kind no file has. [`Source::open`] opens either.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// What a held video's path starts with. (`*` is in no file's name.)
const PREFIX: &str = "*held*";

/// The videos held now, by their paths.
static HELD: Mutex<BTreeMap<PathBuf, Arc<Memory>>> = Mutex::new(BTreeMap::new());

fn next() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// A path for a video that's held in memory.
pub fn new_path() -> PathBuf {
    PathBuf::from(format!("{PREFIX}{}.mp4", next()))
}

/// Whether `path` is that of a video held in memory.
pub fn is_held(path: &Path) -> bool {
    path.to_str().is_some_and(|p| p.starts_with(PREFIX))
}

/// `memory` is the video at `path` from now on, until [`release`].
pub fn hold(path: &Path, memory: Arc<Memory>) {
    HELD.lock().unwrap().insert(path.to_owned(), memory);
}

pub fn get(path: &Path) -> Option<Arc<Memory>> {
    if !is_held(path) {
        return None;
    }
    HELD.lock().unwrap().get(path).cloned()
}

/// Let go of the video at `path`. Its memory is free again once nothing
/// reads it any more, here or in another app.
pub fn release(path: &Path) -> Option<Arc<Memory>> {
    if !is_held(path) {
        return None;
    }
    HELD.lock().unwrap().remove(path)
}

/// Memory with a name, for apps of the same user.
pub struct Memory {
    name: String,
    at: *mut u8,
    len: usize,
    #[cfg(windows)]
    section: windows::Win32::Foundation::HANDLE,
}

// SAFETY: plain memory, only written before it's shared (see `Writer`).
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` bytes of new memory.
    #[cfg(windows)]
    fn create(len: usize) -> io::Result<Self> {
        use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, PAGE_READWRITE};
        use windows::core::HSTRING;
        if len == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let name = format!("Local\\hasteclip-held-{}-{}", std::process::id(), next());
        // SAFETY: memory of its own, under a name that's a valid string.
        unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, (len as u64 >> 32) as u32, len as u32, &HSTRING::from(&name))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                // Someone else's: never written to.
                let _ = CloseHandle(section);
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Self::map(name, section, len, FILE_MAP_WRITE)
        }
    }

    /// The memory another app named, to read.
    #[cfg(windows)]
    pub fn open(name: &str, len: usize) -> io::Result<Self> {
        use windows::Win32::System::Memory::{FILE_MAP_READ, OpenFileMappingW};
        use windows::core::HSTRING;
        // SAFETY: a valid string; a length past its end is an error.
        unsafe {
            let section = OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(name))?;
            Self::map(name.to_owned(), section, len, FILE_MAP_READ)
        }
    }

    #[cfg(windows)]
    unsafe fn map(name: String, section: windows::Win32::Foundation::HANDLE, len: usize, how: windows::Win32::System::Memory::FILE_MAP) -> io::Result<Self> {
        // SAFETY: the caller's section, let go of here if it can't be seen.
        unsafe {
            let view = windows::Win32::System::Memory::MapViewOfFile(section, how, 0, 0, len);
            if view.Value.is_null() {
                let e = io::Error::last_os_error();
                let _ = windows::Win32::Foundation::CloseHandle(section);
                return Err(e);
            }
            Ok(Self { name, at: view.Value.cast(), len, section })
        }
    }

    #[cfg(not(windows))]
    fn create(_: usize) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(windows))]
    pub fn open(_: &str, _: usize) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Memory with `bytes` in it.
    pub fn of(bytes: &[u8]) -> io::Result<Arc<Self>> {
        let mut w = Writer::new(bytes.len())?;
        w.write_all(bytes)?;
        Ok(w.done())
    }

    /// What another app opens it by.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl std::ops::Deref for Memory {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: mapped for as long as this is there.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: this one's own view and section.
        unsafe {
            use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast() });
            let _ = windows::Win32::Foundation::CloseHandle(self.section);
        }
    }
}

/// Fills new memory, then hands it over.
pub(crate) struct Writer {
    memory: Memory,
    at: usize,
}

impl Writer {
    pub(crate) fn new(len: usize) -> io::Result<Self> {
        Ok(Self { memory: Memory::create(len)?, at: 0 })
    }

    pub(crate) fn done(self) -> Arc<Memory> {
        Arc::new(self.memory)
    }
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(self.memory.len - self.at);
        // SAFETY: within the memory, which nothing else has yet.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.memory.at.add(self.at), n) };
        self.at += n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A video to read: a file, or one held in memory.
pub enum Source {
    File(std::fs::File),
    Held(Arc<Memory>, u64),
}

impl Source {
    pub fn open(path: &Path) -> io::Result<Self> {
        if is_held(path) {
            return get(path).map(|m| Self::Held(m, 0)).ok_or_else(|| io::ErrorKind::NotFound.into());
        }
        std::fs::File::open(path).map(Self::File)
    }

    /// How many bytes it is.
    pub fn size(&self) -> io::Result<u64> {
        match self {
            Self::File(f) => Ok(f.metadata()?.len()),
            Self::Held(m, _) => Ok(m.len as u64),
        }
    }

    /// Fill `buf` from `offset`, wherever the cursor is.
    pub(crate) fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        match self {
            Self::File(f) => crate::mp4read::read_at(f, buf, offset),
            Self::Held(m, _) => {
                let from = usize::try_from(offset).ok().and_then(|o| m.get(o..)?.get(..buf.len())).ok_or(io::ErrorKind::UnexpectedEof)?;
                buf.copy_from_slice(from);
                Ok(())
            }
        }
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(f) => f.read(buf),
            Self::Held(m, at) => {
                let from = &m[(*at).min(m.len as u64) as usize..];
                let n = from.len().min(buf.len());
                buf[..n].copy_from_slice(&from[..n]);
                *at += n as u64;
                Ok(n)
            }
        }
    }
}

impl Seek for Source {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(f) => f.seek(to),
            Self::Held(m, at) => {
                let new = match to {
                    SeekFrom::Start(n) => Some(n),
                    SeekFrom::End(n) => (m.len as u64).checked_add_signed(n),
                    SeekFrom::Current(n) => at.checked_add_signed(n),
                };
                *at = new.ok_or(io::ErrorKind::InvalidInput)?;
                Ok(*at)
            }
        }
    }
}

/// An address ffmpeg can read the video at `path` from, if it's held in
/// memory: served to this computer only, under a name that can't be guessed.
pub fn address(path: &Path) -> Option<String> {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::OnceLock;
    get(path)?;
    static AT: OnceLock<Option<String>> = OnceLock::new();
    let at = AT.get_or_init(|| {
        let secret = || std::collections::hash_map::RandomState::new().build_hasher().finish();
        let secret = format!("{:016x}{:016x}", secret(), secret());
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).inspect_err(|e| log::warn!("videos in memory can't be served: {e}")).ok()?;
        let at = format!("http://127.0.0.1:{}/{secret}/", listener.local_addr().ok()?.port());
        std::thread::Builder::new()
            .name("held videos".into())
            .spawn(move || {
                for s in listener.incoming().flatten() {
                    let secret = secret.clone();
                    let _ = std::thread::Builder::new().name("held video".into()).spawn(move || drop(serve(s, &secret)));
                }
            })
            .ok()?;
        Some(at)
    });
    Some(format!("{}{}", at.as_ref()?, path.to_str()?.strip_prefix(PREFIX)?))
}

/// One request: the part of a video asked for (ffmpeg asks from where it
/// wants to read on, and hangs up when it's had enough).
fn serve(mut s: std::net::TcpStream, secret: &str) -> io::Result<()> {
    use std::io::BufRead;
    s.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let (mut asked, mut from) = (None, None);
    for line in io::BufReader::new((&s).take(16 << 10)).lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if asked.is_none() {
            asked = line.strip_prefix("GET /").and_then(|l| l.split(' ').next()).and_then(|p| p.strip_prefix(secret)?.strip_prefix('/')).map(|n| PathBuf::from(format!("{PREFIX}{n}")));
        } else if line.to_ascii_lowercase().starts_with("range:") {
            from = line.split_once('=').and_then(|(_, r)| r.split_once('-')).and_then(|(a, _)| a.trim().parse::<usize>().ok());
        }
    }
    let Some(video) = asked.and_then(|p| get(&p)) else {
        return s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    };
    let len = video.len;
    let start = from.unwrap_or(0);
    if start >= len {
        return write!(s, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let status = if from.is_some() { format!("206 Partial Content\r\nContent-Range: bytes {start}-{}/{len}", len - 1) } else { "200 OK".to_owned() };
    write!(s, "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", len - start)?;
    s.write_all(&video[start..])
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn held(bytes: &[u8]) -> PathBuf {
        let mut w = Writer::new(bytes.len()).unwrap();
        w.write_all(bytes).unwrap();
        assert!(w.write_all(b"x").is_err(), "no further than its end");
        let path = new_path();
        hold(&path, w.done());
        path
    }

    /// Another app reads it by its name for as long as it has it open, also
    /// once it's let go of here; then it's gone.
    #[test]
    fn is_read_by_its_name() {
        let path = held(b"the last seconds");
        let (name, len) = get(&path).map(|m| (m.name().to_owned(), m.len())).unwrap();
        let theirs = Memory::open(&name, len).unwrap();
        assert!(release(&path).is_some() && get(&path).is_none());
        assert_eq!(&*theirs, b"the last seconds");
        drop(theirs);
        assert!(Memory::open(&name, len).is_err(), "nobody has it any more");
        assert!(Source::open(&path).is_err());
    }

    #[test]
    fn reads_as_a_file_does() {
        let path = held(b"0123456789");
        let mut s = Source::open(&path).unwrap();
        assert_eq!(s.size().unwrap(), 10);
        s.seek(SeekFrom::Start(7)).unwrap();
        let mut rest = Vec::new();
        s.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"789");
        let mut two = [0; 2];
        s.read_at(&mut two, 3).unwrap();
        assert_eq!(&two, b"34");
        assert!(s.read_at(&mut two, 9).is_err() && s.read_at(&mut two, u64::MAX).is_err());
        release(&path);
    }

    /// ffmpeg's way in: from the start or from a place in it, only under the
    /// secret name, and only while it's held.
    #[test]
    fn is_served_to_ffmpeg() {
        let ask = |url: &str, range: &str| {
            let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
            let mut s = std::net::TcpStream::connect(host).unwrap();
            write!(s, "GET /{path} HTTP/1.1\r\nHost: {host}\r\n{range}\r\n").unwrap();
            let mut got = String::new();
            s.read_to_string(&mut got).unwrap();
            got
        };
        let path = held(b"0123456789");
        let url = address(&path).unwrap();
        assert!(ask(&url, "").starts_with("HTTP/1.1 200") && ask(&url, "").ends_with("\r\n\r\n0123456789"));
        let part = ask(&url, "Range: bytes=6-\r\n");
        assert!(part.starts_with("HTTP/1.1 206") && part.contains("bytes 6-9/10") && part.ends_with("\r\n\r\n6789"), "{part}");
        assert!(ask(&url, "Range: bytes=10-\r\n").starts_with("HTTP/1.1 416"));
        let (host, name) = (url.rsplitn(3, '/').nth(2).unwrap(), url.rsplit('/').next().unwrap());
        assert!(ask(&format!("{host}/guess/{name}"), "").starts_with("HTTP/1.1 404"));
        release(&path);
        assert!(ask(&url, "").starts_with("HTTP/1.1 404") && address(&path).is_none());
    }
}
