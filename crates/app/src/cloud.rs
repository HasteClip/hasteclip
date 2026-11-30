//! Cloud storage (with a plan): clips kept online, to free up room here and
//! have them on every computer signed in to the account.
//!
//! A clip goes up as up to four files, each encrypted here first with a key
//! of the clip's own (the server keeps that key, wrapped by a key of its
//! own): the clip as it is, a copy that plays in any browser and chat (the
//! one share links play), its picture, and an edited clip's edit folder
//! with the recording it was cut from. Its details go too: name, game,
//! markers, collections. Encrypting streams into the upload, so a long
//! recording needs no room of its own to go up.
//!
//! Which clips are up is kept in the library's `.hasteclip/cloud.json`, by
//! the clip's path in the library (like its links: renaming or moving it
//! keeps its place), with the version of the file that went up. A clip
//! changed since (edited) goes up again, as a new version that takes over
//! the old one's link.
//!
//! The format of an encrypted file is the server's (`crypt.rs` there), and
//! both test the same bytes.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use serde::{Deserialize, Serialize};

use crate::links::{Progress, Version};

const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const HEADER: usize = 16;

/// The encrypted size of `plain` bytes.
pub fn encrypted_len(plain: u64) -> u64 {
    HEADER as u64 + plain.div_ceil(CHUNK as u64).max(1) * TAG as u64 + plain
}

fn nonce(prefix: &[u8; 8], i: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(prefix);
    n[8..].copy_from_slice(&(i as u32).to_be_bytes());
    n
}

/// Encrypts what it reads, as it reads it: the header, then each chunk.
struct Encrypting<R> {
    from: R,
    cipher: Aes256Gcm,
    prefix: [u8; 8],
    chunk: u64,
    chunks: u64,
    /// Encrypted bytes not yet handed out.
    ready: VecDeque<u8>,
}

impl<R: Read> Encrypting<R> {
    fn new(from: R, key: &[u8; 32], plain: u64) -> Self {
        let prefix: [u8; 8] = random_bytes();
        let mut ready = VecDeque::with_capacity(CHUNK + TAG);
        ready.extend(b"HCE1");
        ready.extend((CHUNK as u32).to_be_bytes());
        ready.extend(prefix);
        Self { from, cipher: Aes256Gcm::new(key.into()), prefix, chunk: 0, chunks: plain.div_ceil(CHUNK as u64).max(1), ready }
    }

    /// The next `n` encrypted bytes (fewer at the end).
    fn take(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.ready.len() < n && self.chunk < self.chunks {
            let mut plain = vec![0u8; CHUNK];
            let mut got = 0;
            while got < CHUNK {
                match self.from.read(&mut plain[got..]).map_err(|e| e.to_string())? {
                    0 => break,
                    k => got += k,
                }
            }
            plain.truncate(got);
            let last = self.chunk == self.chunks - 1;
            if !last && got < CHUNK {
                return Err("the file got shorter while it was uploading".into());
            }
            let sealed = self
                .cipher
                .encrypt(&Nonce::from(nonce(&self.prefix, self.chunk)), Payload { msg: &plain, aad: &[u8::from(last)] })
                .map_err(|_| "couldn't encrypt it".to_owned())?;
            self.ready.extend(sealed);
            self.chunk += 1;
        }
        let k = n.min(self.ready.len());
        Ok(self.ready.drain(..k).collect())
    }
}

/// Decrypt an encrypted file of `plain` bytes as it's read, writing it out.
fn decrypt_into(mut from: impl Read, to: &mut impl Write, key: &[u8; 32], plain: u64, progress: &Progress) -> Result<(), String> {
    let mut head = [0u8; HEADER];
    from.read_exact(&mut head).map_err(|e| format!("couldn't read it: {e}"))?;
    if &head[..4] != b"HCE1" || head[4..8] != (CHUNK as u32).to_be_bytes() {
        return Err("it isn't one of HasteClip's encrypted files".into());
    }
    let prefix: [u8; 8] = head[8..16].try_into().expect("8 bytes");
    let cipher = Aes256Gcm::new(key.into());
    let chunks = plain.div_ceil(CHUNK as u64).max(1);
    let mut buf = vec![0u8; CHUNK + TAG];
    for i in 0..chunks {
        progress.cancelled()?;
        let last = i == chunks - 1;
        let len = if last { (plain - i * CHUNK as u64) as usize + TAG } else { CHUNK + TAG };
        from.read_exact(&mut buf[..len]).map_err(|e| format!("couldn't download it: {e}"))?;
        let opened = cipher
            .decrypt(&Nonce::from(nonce(&prefix, i)), Payload { msg: &buf[..len], aad: &[u8::from(last)] })
            .map_err(|_| "it didn't decrypt: it was changed, or isn't this clip's".to_owned())?;
        to.write_all(&opened).map_err(|e| e.to_string())?;
        progress.sent.fetch_add(len as u64, Ordering::Relaxed);
    }
    Ok(())
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let mut filled = 0;
    while filled < N {
        let b = uuid::Uuid::new_v4().into_bytes();
        let k = (N - filled).min(16);
        out[filled..filled + k].copy_from_slice(&b[..k]);
        filled += k;
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            out.push(if i <= chunk.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut n, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        n = (n << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

// Talking to the server.

fn api() -> String {
    crate::links::api()
}

fn agent(secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(secs))).http_status_as_error(false).build().into()
}

const OFFLINE: &str = "HasteClip's server can't be reached. Check your connection";

fn token() -> Result<String, String> {
    crate::account::token().ok_or_else(|| "you're signed out".to_owned())
}

/// The server's words for what went wrong, or its status.
fn error_of(res: &mut ureq::http::Response<ureq::Body>) -> String {
    #[derive(Deserialize)]
    struct E {
        error: String,
    }
    let status = res.status();
    res.body_mut().read_json::<E>().map(|e| e.error.trim_end_matches('.').to_owned()).unwrap_or_else(|_| format!("the server answered {status}"))
}

fn call<T: serde::de::DeserializeOwned>(method: &str, path: &str, body: Option<serde_json::Value>) -> Result<T, String> {
    let token = token()?;
    let url = format!("{}{path}", api());
    let a = agent(60);
    let auth = format!("Bearer {token}");
    let res = match (method, body) {
        ("GET", _) => a.get(&url).header("Authorization", &auth).call(),
        ("DELETE", _) => a.delete(&url).header("Authorization", &auth).call(),
        ("PATCH", Some(b)) => a.patch(&url).header("Authorization", &auth).send_json(b),
        (_, Some(b)) => a.post(&url).header("Authorization", &auth).send_json(b),
        (_, None) => a.post(&url).header("Authorization", &auth).send_empty(),
    };
    let mut res = res.map_err(|_| OFFLINE.to_owned())?;
    if res.status() == 401 {
        crate::account::lost(&token);
        return Err("you're signed out".into());
    }
    if !res.status().is_success() {
        return Err(error_of(&mut res));
    }
    if res.status() == 204 {
        return serde_json::from_str("null").map_err(|e| e.to_string());
    }
    res.body_mut().read_json().map_err(|e| e.to_string())
}

/// The account's room, as the server says.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct Storage {
    pub used: i64,
    pub quota: i64,
    /// It has a plan now: it can upload.
    pub writable: bool,
    /// Its plan ended: its clips go then.
    pub kept_until: Option<String>,
}

/// A clip in the cloud, as the server lists it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct Remote {
    pub id: String,
    pub state: String,
    pub title: String,
    pub game: Option<String>,
    pub recorded_at: Option<String>,
    pub duration_ms: i32,
    pub size: i64,
    pub deleted_at: Option<String>,
    pub link: Option<String>,
}

pub(crate) fn storage() -> Result<Storage, String> {
    call("GET", "/v1/cloud", None)
}

pub(crate) fn list() -> Result<Vec<Remote>, String> {
    call("GET", "/v1/cloud/clips", None)
}

/// A clip's picture, decrypted by the server (for the Cloud view).
pub(crate) fn picture(id: &str) -> Result<Vec<u8>, String> {
    let token = token()?;
    let mut res = agent(30)
        .get(format!("{}/v1/cloud/clips/{id}/thumb", api()))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .map_err(|_| OFFLINE.to_owned())?;
    if !res.status().is_success() {
        return Err(error_of(&mut res));
    }
    let mut out = Vec::new();
    res.body_mut().as_reader().read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Into Recently deleted (`now`: gone for good).
pub(crate) fn delete(id: &str, now: bool) -> Result<(), String> {
    let path = if now { format!("/v1/cloud/clips/{id}?now=1") } else { format!("/v1/cloud/clips/{id}") };
    call::<serde_json::Value>("DELETE", &path, None).map(drop)
}

pub(crate) fn restore(id: &str) -> Result<(), String> {
    call::<serde_json::Value>("POST", &format!("/v1/cloud/clips/{id}/restore"), None).map(drop)
}

/// A share link of the cloud clip: there at once.
pub(crate) fn link(id: &str) -> Result<(String, String), String> {
    #[derive(Deserialize)]
    struct Linked {
        id: String,
        url: String,
    }
    let l: Linked = call("POST", &format!("/v1/cloud/clips/{id}/link"), None)?;
    Ok((l.id, l.url))
}

/// A clip's details as they go up with it: what's needed to put it back as
/// it was, on any computer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Details {
    pub title: String,
    pub game: Option<String>,
    /// Its file's name, and its library folder (its game's).
    pub file: String,
    pub folder: Option<String>,
    /// Its edit's id, if it's edited (its edit folder is named after it).
    pub edit_id: Option<String>,
    #[serde(default)]
    pub moments: crate::moments::Moments,
    /// The collections it's in, by name.
    #[serde(default)]
    pub collections: Vec<String>,
}

pub(crate) fn rename(id: &str, details: &Details) -> Result<(), String> {
    call::<serde_json::Value>("PATCH", &format!("/v1/cloud/clips/{id}"), Some(serde_json::json!({ "meta": details }))).map(drop)
}

#[derive(Deserialize)]
struct Parts {
    size: u64,
    part_size: u64,
    parts: Vec<String>,
}

#[derive(Deserialize)]
struct Put {
    size: u64,
    url: String,
}

#[derive(Deserialize)]
struct Uploading {
    id: String,
    video: Parts,
    web: Option<Parts>,
    thumb: Option<Put>,
    assets: Option<Parts>,
}

/// Back up `clip`, with `details`, as a new version of `replaces` if given:
/// its id in the cloud.
pub(crate) fn back_up(clip: &crate::clips::Clip, details: &Details, replaces: Option<&str>, progress: &Progress) -> Result<String, String> {
    let info = media::probe(&clip.path).map_err(|e| e.to_string())?;
    let work = std::env::temp_dir().join(format!("hasteclip-cloud-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        // The copy that plays in browsers and chats: the clip itself when it
        // already does (none goes up then).
        let web = crate::links::made_to_upload(&clip.path, &work, &crate::links::default_output(), progress)?;
        let web = (web != clip.path).then_some(web);
        let thumb = work.join("thumb.jpg");
        let thumb = crate::links::picture(&clip.path, info.duration, &thumb).then_some(thumb);
        // An edited clip's edit folder, with the recording it was cut from.
        let assets = match &details.edit_id {
            Some(id) => {
                let dir = crate::store::assets_dir(&crate::store::library_of(&clip.path), id);
                if dir.is_dir() { Some(zip_dir(&dir, &work.join("assets.zip"))?) } else { None }
            }
            None => None,
        };
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).map_err(|e| e.to_string());
        let video_size = size(&clip.path)?;
        let web_size = web.as_deref().map(size).transpose()?;
        let thumb_size = thumb.as_deref().map(size).transpose()?;
        let assets_size = assets.as_deref().map(size).transpose()?;
        let key: [u8; 32] = random_bytes();
        let recorded = chrono::DateTime::<chrono::Local>::from(clip.modified).to_rfc3339();
        let up: Uploading = call(
            "POST",
            "/v1/cloud/clips",
            Some(serde_json::json!({
                "key": base64(&key),
                "meta": details,
                "recorded_at": recorded,
                "duration_ms": (info.duration * 1000.0).round().max(1.0) as i64,
                "width": info.width,
                "height": info.height,
                "fps": info.fps,
                "video_size": video_size,
                "web_size": web_size,
                "thumb_size": thumb_size,
                "assets_size": assets_size,
                "replaces": replaces,
            })),
        )?;
        let total = up.video.size + up.web.as_ref().map_or(0, |p| p.size) + up.assets.as_ref().map_or(0, |p| p.size) + up.thumb.as_ref().map_or(0, |p| p.size);
        progress.total.store(total, Ordering::Relaxed);
        let lane = crate::upload_watch::Lane::new();
        let mut etags = HashMap::new();
        etags.insert("video", upload(&lane, &clip.path, video_size, &key, &up.video, progress)?);
        if let (Some(p), Some(file), Some(n)) = (&up.web, &web, web_size) {
            etags.insert("web", upload(&lane, file, n, &key, p, progress)?);
        }
        if let (Some(p), Some(file), Some(n)) = (&up.assets, &assets, assets_size) {
            etags.insert("assets", upload(&lane, file, n, &key, p, progress)?);
        }
        if let (Some(put), Some(file), Some(n)) = (&up.thumb, &thumb, thumb_size) {
            let mut enc = Encrypting::new(std::fs::File::open(file).map_err(|e| e.to_string())?, &key, n);
            let bytes = enc.take(put.size as usize)?;
            crate::links::put(&lane, &put.url, &bytes, Some("application/octet-stream"), progress)?;
        }
        call::<serde_json::Value>("POST", &format!("/v1/cloud/clips/{}/complete", up.id), Some(serde_json::json!({ "etags": etags })))?;
        Ok(up.id)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Upload a file encrypted, part by part as it's read.
fn upload(lane: &crate::upload_watch::Lane, file: &Path, plain: u64, key: &[u8; 32], parts: &Parts, progress: &Progress) -> Result<Vec<String>, String> {
    let mut enc = Encrypting::new(std::fs::File::open(file).map_err(|e| e.to_string())?, key, plain);
    let mut etags = Vec::with_capacity(parts.parts.len());
    let mut left = parts.size;
    for url in &parts.parts {
        progress.cancelled()?;
        let bytes = enc.take(parts.part_size.min(left) as usize)?;
        left -= bytes.len() as u64;
        etags.push(crate::links::put(lane, url, &bytes, None, progress)?);
    }
    if left != 0 {
        return Err("it didn't all upload".into());
    }
    Ok(etags)
}

/// A folder as a zip, nothing compressed (a video doesn't shrink).
fn zip_dir(dir: &Path, out: &Path) -> Result<PathBuf, String> {
    use zip::write::SimpleFileOptions;
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true);
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| e.to_string())?));
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok(out.to_path_buf())
}

#[derive(Deserialize)]
struct File {
    url: String,
    size: u64,
}

#[derive(Deserialize)]
struct Downloading {
    key: String,
    meta: Details,
    video: File,
    assets: Option<File>,
}

/// Download cloud clip `id` into `lib`, decrypted: where it is now, and its
/// details (for its markers and collections).
pub(crate) fn download(id: &str, lib: &Path, progress: &Progress) -> Result<(PathBuf, Details), String> {
    let d: Downloading = call("GET", &format!("/v1/cloud/clips/{id}/download"), None)?;
    let key: [u8; 32] = unbase64(&d.key).and_then(|k| k.try_into().ok()).ok_or("its key isn't right")?;
    progress.total.store(encrypted_len(d.video.size) + d.assets.as_ref().map_or(0, |a| encrypted_len(a.size)), Ordering::Relaxed);
    let folder = d.meta.folder.as_deref().filter(|f| !f.contains(['/', '\\']) && *f != ".." && !f.is_empty());
    let dir = folder.map_or_else(|| lib.to_path_buf(), |f| lib.join(f));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file_name = Path::new(&d.meta.file).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{}.mp4", d.meta.title));
    let to = free_name(&dir.join(file_name));
    let part = to.with_extension("download");
    let got = fetch(&d.video.url, &part, &key, d.video.size, progress);
    if let Err(e) = got {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    // The edit folder first: the clip finds it by its id once it's there.
    if let (Some(a), Some(edit)) = (&d.assets, &d.meta.edit_id) {
        let zip = std::env::temp_dir().join(format!("hasteclip-cloud-{}.zip", uuid::Uuid::new_v4()));
        let unzipped = fetch(&a.url, &zip, &key, a.size, progress).and_then(|()| unzip(&zip, &crate::store::assets_dir(lib, edit)));
        let _ = std::fs::remove_file(&zip);
        if let Err(e) = unzipped {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    }
    std::fs::rename(&part, &to).map_err(|e| e.to_string())?;
    Ok((to, d.meta))
}

fn fetch(url: &str, to: &Path, key: &[u8; 32], plain: u64, progress: &Progress) -> Result<(), String> {
    let mut res = agent(6 * 60 * 60).get(url).call().map_err(|_| OFFLINE.to_owned())?;
    if !res.status().is_success() {
        return Err(format!("the storage answered {}", res.status()));
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(to).map_err(|e| e.to_string())?);
    decrypt_into(res.body_mut().as_reader(), &mut out, key, plain, progress)?;
    out.flush().map_err(|e| e.to_string())
}

fn unzip(zip: &Path, dir: &Path) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(|e| e.to_string())?;
        // Only plain names: nothing goes outside the folder.
        let Some(name) = f.enclosed_name().and_then(|p| p.file_name().map(|n| n.to_owned())) else { continue };
        let mut out = std::fs::File::create(dir.join(name)).map_err(|e| e.to_string())?;
        std::io::copy(&mut f, &mut out).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `path`, or `name (2).mp4` and so on if it's taken.
fn free_name(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| path.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).expect("a free name")
}

// Which clips are up.

/// A clip of this library that's in the cloud.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Entry {
    pub id: String,
    /// The file that went up (a changed one goes up again).
    pub version: Option<Version>,
}

/// A clip deleted here whose cloud copy goes to Recently deleted, once
/// Undo's had its moment.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Gone {
    key: String,
    entry: Entry,
    at: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct IndexFile {
    clips: HashMap<String, Entry>,
    #[serde(default)]
    deleted: Vec<Gone>,
}

/// The library's clips in the cloud.
#[derive(Default)]
pub(crate) struct Index {
    lib: PathBuf,
    clips: HashMap<String, Entry>,
    deleted: Vec<Gone>,
    pub changes: u64,
}

const UNDO_FOR: Duration = Duration::from_secs(20);

impl Index {
    pub fn load(lib: &Path) -> Self {
        let file: IndexFile = std::fs::read(index_path(lib)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { lib: lib.to_path_buf(), clips: file.clips, deleted: file.deleted, changes: 0 }
    }

    pub fn library(&self) -> &Path {
        &self.lib
    }

    fn key(&self, clip: &Path) -> Option<String> {
        let rel = clip.strip_prefix(&self.lib).ok()?;
        Some(rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
    }

    pub fn get(&self, clip: &Path) -> Option<&Entry> {
        self.clips.get(&self.key(clip)?)
    }

    /// The clip here that's cloud clip `id`, if one is.
    pub fn path_of(&self, id: &str) -> Option<PathBuf> {
        self.clips.iter().find(|(_, e)| e.id == id).map(|(k, _)| self.lib.join(k))
    }

    pub fn set(&mut self, clip: &Path, entry: Entry) {
        if let Some(k) = self.key(clip) {
            self.clips.insert(k, entry);
            self.changes += 1;
            self.save();
        }
    }

    /// The clip left this computer, its cloud copy staying (Remove from this
    /// computer).
    pub fn forget(&mut self, clip: &Path) {
        if let Some(k) = self.key(clip)
            && self.clips.remove(&k).is_some()
        {
            self.changes += 1;
            self.save();
        }
    }

    pub fn follow(&mut self, from: &Path, to: &Path) {
        let (Some(from), Some(to)) = (self.key(from), self.key(to)) else { return };
        if let Some(e) = self.clips.remove(&from) {
            self.clips.insert(to, e);
            self.changes += 1;
            self.save();
        }
    }

    /// Deleted here: its cloud copy goes to Recently deleted after Undo's
    /// moment.
    pub fn deleted(&mut self, clip: &Path) {
        let Some(key) = self.key(clip) else { return };
        if let Some(entry) = self.clips.remove(&key) {
            self.deleted.push(Gone { key, entry, at: now_secs() });
            self.changes += 1;
            self.save();
        }
    }

    pub fn undeleted(&mut self, clip: &Path) {
        let Some(key) = self.key(clip) else { return };
        if let Some(i) = self.deleted.iter().position(|g| g.key == key) {
            let g = self.deleted.remove(i);
            self.clips.insert(key, g.entry);
            self.changes += 1;
            self.save();
        }
    }

    /// Cloud copies whose Undo's moment has passed: to put in Recently
    /// deleted.
    pub fn due_deletes(&self) -> Vec<String> {
        let now = now_secs();
        self.deleted.iter().filter(|g| now.saturating_sub(g.at) >= UNDO_FOR.as_secs()).map(|g| g.entry.id.clone()).collect()
    }

    pub fn forget_deleted(&mut self, id: &str) {
        let before = self.deleted.len();
        self.deleted.retain(|g| g.entry.id != id);
        if self.deleted.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        let path = index_path(&self.lib);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let file = IndexFile { clips: self.clips.clone(), deleted: self.deleted.clone() };
        if let Ok(json) = serde_json::to_vec_pretty(&file) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Another server (`HASTECLIP_API`) keeps its own list, as its links do.
fn index_path(lib: &Path) -> PathBuf {
    let name = if std::env::var_os("HASTECLIP_API").is_some() { "cloud-dev.json" } else { "cloud.json" };
    lib.join(crate::store::DIR).join(name)
}

// Work in the background.

/// What's being done, one at a time.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Doing {
    BackUp(PathBuf),
    Download(String),
}

pub(crate) struct Job {
    pub doing: Doing,
    pub progress: Arc<Progress>,
    done: std::sync::mpsc::Receiver<Result<Done, String>>,
}

pub(crate) enum Done {
    BackedUp { path: PathBuf, id: String, version: Option<Version> },
    Downloaded { id: String, path: PathBuf, details: Details },
}

impl Job {
    pub fn start(ctx: &egui::Context, doing: Doing, work: impl FnOnce(&Progress) -> Result<Done, String> + Send + 'static) -> Self {
        let progress = Arc::new(Progress::default());
        let (tx, done) = std::sync::mpsc::channel();
        let (p, ctx) = (progress.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work(&p));
            ctx.request_repaint();
        });
        Self { doing, progress, done }
    }

    pub fn poll(&self) -> Option<Result<Done, String>> {
        match self.done.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("it stopped unexpectedly".into())),
        }
    }
}

/// How often the cloud's list and room are looked at.
pub(crate) const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);

/// Something to look at again soon.
pub(crate) fn due(at: Option<Instant>, every: Duration) -> bool {
    at.is_none_or(|t| t.elapsed() >= every)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    fn encrypt_all(plain: &[u8]) -> Vec<u8> {
        let mut enc = Encrypting::new(plain, &KEY, plain.len() as u64);
        enc.take(encrypted_len(plain.len() as u64) as usize).unwrap()
    }

    #[test]
    fn matches_the_server() {
        // The server's crypt_known.txt: "HasteClip" under key 7…7, prefix
        // 1..8. The prefix is random here, so the header's checked apart and
        // the rest is decrypted with the server's prefix.
        let known = "48434531000100000102030405060708";
        let enc = encrypt_all(b"HasteClip");
        assert_eq!(enc.len() as u64, encrypted_len(9));
        assert_eq!(&enc[..8], &hex(known)[..8]);
        let server = hex(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/cloud_known.txt")).unwrap());
        let mut out = Vec::new();
        decrypt_into(server.as_slice(), &mut out, &KEY, 9, &Progress::default()).unwrap();
        assert_eq!(out, b"HasteClip");
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.trim().len()).step_by(2).map(|i| u8::from_str_radix(&s.trim()[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn encrypted_files_come_back_the_same() {
        for len in [0usize, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 17] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            // Taken in parts of odd sizes, as uploads are.
            let mut enc = Encrypting::new(plain.as_slice(), &KEY, len as u64);
            let mut all = Vec::new();
            loop {
                let part = enc.take(100_003).unwrap();
                if part.is_empty() {
                    break;
                }
                all.extend(part);
            }
            assert_eq!(all.len() as u64, encrypted_len(len as u64), "{len}");
            let mut out = Vec::new();
            decrypt_into(all.as_slice(), &mut out, &KEY, len as u64, &Progress::default()).unwrap();
            assert_eq!(out, plain, "{len}");
            // Changed, it's refused.
            if !all.is_empty() {
                let mut bad = all.clone();
                let at = bad.len() - 1;
                bad[at] ^= 1;
                assert!(decrypt_into(bad.as_slice(), &mut Vec::new(), &KEY, len as u64, &Progress::default()).is_err());
            }
        }
    }

    #[test]
    fn base64_round_trips() {
        for n in 0..40 {
            let b: Vec<u8> = (0..n).map(|i| (i * 7) as u8).collect();
            assert_eq!(unbase64(&base64(&b)).unwrap(), b);
        }
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"fo"), "Zm8=");
    }

    #[test]
    fn the_index_follows_and_holds_deletes_for_undo() {
        let dir = std::env::temp_dir().join(format!("hasteclip-cloud-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut idx = Index::load(&dir);
        let a = dir.join("CS2").join("ace.mp4");
        idx.set(&a, Entry { id: "c1".into(), version: None });
        let b = dir.join("CS2").join("clutch.mp4");
        idx.follow(&a, &b);
        assert!(idx.get(&a).is_none());
        assert_eq!(Index::load(&dir).get(&b).unwrap().id, "c1");
        assert_eq!(idx.path_of("c1"), Some(b.clone()));
        idx.deleted(&b);
        assert!(idx.due_deletes().is_empty(), "not before Undo's moment");
        idx.undeleted(&b);
        assert_eq!(idx.get(&b).unwrap().id, "c1");
        idx.forget(&b);
        assert!(idx.get(&b).is_none() && idx.due_deletes().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a server of its own (`HASTECLIP_API`, with cloud storage),
    /// signed in to an account with a plan (`HASTECLIP_TEST_TOKEN`): an
    /// edited clip goes up, plays from its link (the clip itself, byte for
    /// byte, as Original quality), comes back down whole with its edit
    /// folder, and goes for good.
    #[test]
    #[ignore = "needs a server: HASTECLIP_API and HASTECLIP_TEST_TOKEN"]
    fn a_clip_goes_up_and_comes_back() {
        let token = std::env::var("HASTECLIP_TEST_TOKEN").expect("HASTECLIP_TEST_TOKEN");
        assert!(std::env::var_os("HASTECLIP_API").is_some(), "point HASTECLIP_API at a server that isn't the real one");
        crate::account::sign_in_for_tests(&token, "cloudapp@example.com");
        let root = std::env::temp_dir().join(format!("hasteclip-cloud-e2e-{}", uuid::Uuid::new_v4()));
        let lib = root.join("here");
        std::fs::create_dir_all(lib.join("Counter-Strike 2")).unwrap();
        let path = lib.join("Counter-Strike 2").join("clip_2026-11-30_10-00-00 - Ace.mp4");
        let made = media::ffmpeg()
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=duration=8:size=1920x1080:rate=60", "-f", "lavfi", "-i", "sine=frequency=440:duration=8"])
            .args(["-c:v", "libx264", "-preset", "veryfast", "-b:v", "40M", "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "+faststart"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        // Its edit folder: the recording it was cut from, and the edit.
        let edit_dir = crate::store::assets_dir(&lib, "e2eedit");
        std::fs::create_dir_all(&edit_dir).unwrap();
        std::fs::write(edit_dir.join("original.mp4"), vec![7u8; 300_000]).unwrap();
        std::fs::write(edit_dir.join("edit.json"), br#"{"trim":[1.0,7.0]}"#).unwrap();
        crate::store::set_library(&lib);
        let meta = std::fs::metadata(&path).unwrap();
        let clip = crate::clips::Clip {
            path: path.clone(),
            name: "Ace".into(),
            modified: meta.modified().unwrap(),
            created: None,
            size_bytes: meta.len(),
            id: Some("e2eedit".into()),
            original: None,
            folder: Some("Counter-Strike 2".into()),
            kept_bytes: 0,
        };
        let details = Details {
            title: "Ace".into(),
            game: Some("Counter-Strike 2".into()),
            file: path.file_name().unwrap().to_string_lossy().into_owned(),
            folder: Some("Counter-Strike 2".into()),
            edit_id: Some("e2eedit".into()),
            moments: crate::moments::Moments { kills: Vec::new(), markers: vec![2.5] },
            collections: vec!["Best".into()],
        };
        let progress = Progress::default();
        let before = storage().unwrap().used;
        let id = back_up(&clip, &details, None, &progress).expect("it goes up");
        assert!(progress.fraction() > 0.99, "{}", progress.fraction());
        let listed = list().unwrap().into_iter().find(|c| c.id == id).expect("listed");
        assert_eq!((listed.title.as_str(), listed.game.as_deref()), ("Ace", Some("Counter-Strike 2")));
        assert!(storage().unwrap().used > before);

        // Its link plays the clip itself as Original quality, byte for byte.
        let (_, url) = link(&id).unwrap();
        let mut res = agent(60).get(format!("{url}.mp4?original=1")).call().unwrap();
        let mut got = Vec::new();
        res.body_mut().as_reader().read_to_end(&mut got).unwrap();
        assert_eq!(got, std::fs::read(&path).unwrap(), "Original quality is the clip");
        // Under what a link plays (100 MB), no smaller copy goes up: the
        // link plays the clip itself.
        let mut res = agent(60).get(format!("{url}.mp4")).call().unwrap();
        let mut web = Vec::new();
        res.body_mut().as_reader().read_to_end(&mut web).unwrap();
        assert_eq!(web, got);

        // On another computer: back as it was, with its edit folder.
        let there = root.join("there");
        let (back, d) = download(&id, &there, &Progress::default()).expect("it comes back");
        assert_eq!(back, there.join("Counter-Strike 2").join(path.file_name().unwrap()));
        assert_eq!(std::fs::read(&back).unwrap(), std::fs::read(&path).unwrap());
        assert_eq!(d, details);
        let restored = crate::store::assets_dir(&there, "e2eedit");
        assert_eq!(std::fs::read(restored.join("original.mp4")).unwrap(), vec![7u8; 300_000]);
        assert_eq!(std::fs::read(restored.join("edit.json")).unwrap(), br#"{"trim":[1.0,7.0]}"#);

        delete(&id, true).unwrap();
        assert!(list().unwrap().iter().all(|c| c.id != id));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn free_names_dont_overwrite() {
        let dir = std::env::temp_dir().join(format!("hasteclip-cloud-names-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("Ace.mp4");
        assert_eq!(free_name(&p), p);
        std::fs::write(&p, b"x").unwrap();
        assert_eq!(free_name(&p), dir.join("Ace (2).mp4"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
