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

use std::collections::{HashMap, HashSet, VecDeque};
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
        from.read_exact(&mut buf[..len]).map_err(|e| format!("the connection dropped ({e})"))?;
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

/// The clip asked about isn't in the cloud (deleted for good, or another
/// account's).
pub(crate) const NOT_THERE: &str = "it isn't in your cloud storage now";

/// A request the server turned away for coming too fast (429) goes again
/// when it says (`Retry-After`; a second if it doesn't), a few times, so a
/// burst (a computer signing in to a big library) is slowed, not failed.
/// Off the UI thread, as every call here is.
fn patiently(mut send: impl FnMut() -> Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<ureq::http::Response<ureq::Body>, String> {
    for _ in 0..4 {
        let res = send().map_err(|_| OFFLINE.to_owned())?;
        if res.status() != 429 {
            return Ok(res);
        }
        let wait = res.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok()).unwrap_or(1);
        std::thread::sleep(Duration::from_secs(wait.clamp(1, 10)));
    }
    send().map_err(|_| OFFLINE.to_owned())
}

fn call<T: serde::de::DeserializeOwned>(method: &str, path: &str, body: Option<serde_json::Value>) -> Result<T, String> {
    let token = token()?;
    let url = format!("{}{path}", api());
    let a = agent(60);
    let auth = format!("Bearer {token}");
    let mut res = patiently(|| match (method, &body) {
        ("GET", _) => a.get(&url).header("Authorization", &auth).call(),
        ("DELETE", _) => a.delete(&url).header("Authorization", &auth).call(),
        ("PATCH", Some(b)) => a.patch(&url).header("Authorization", &auth).send_json(b),
        ("PUT", Some(b)) => a.put(&url).header("Authorization", &auth).send_json(b),
        (_, Some(b)) => a.post(&url).header("Authorization", &auth).send_json(b),
        (_, None) => a.post(&url).header("Authorization", &auth).send_empty(),
    })?;
    if res.status() == 401 {
        crate::account::lost(&token);
        return Err("you're signed out".into());
    }
    if res.status() == 404 {
        return Err(NOT_THERE.into());
    }
    if !res.status().is_success() {
        return Err(error_of(&mut res));
    }
    if res.status() == 204 {
        return serde_json::from_str("null").map_err(|e| e.to_string());
    }
    res.body_mut().read_json().map_err(|e| e.to_string())
}

/// The account's cloud change count, once it moves past `since` (the server
/// answers as soon as it does, or after 50 s with nothing; at once with no
/// `since`). Kept open on a thread of its own (`cloud_ui.rs`): the list is
/// fetched when the count moves, not every few minutes.
pub(crate) fn changes(since: Option<i64>) -> Result<i64, String> {
    #[derive(Deserialize)]
    struct Count {
        version: i64,
    }
    let token = token()?;
    let path = since.map_or_else(|| "/v1/cloud/changes".to_owned(), |n| format!("/v1/cloud/changes?since={n}"));
    let mut res = agent(75).get(&format!("{}{path}", api())).header("Authorization", &format!("Bearer {token}")).call().map_err(|_| OFFLINE.to_owned())?;
    match res.status().as_u16() {
        401 => {
            crate::account::lost(&token);
            Err("you're signed out".into())
        }
        404 => Err(NOT_THERE.into()),
        s if !(200..300).contains(&s) => Err(error_of(&mut res)),
        _ => res.body_mut().read_json::<Count>().map(|c| c.version).map_err(|e| e.to_string()),
    }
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
    /// The account's change count when the server answered (see
    /// [`changes`]): a look that asks for this first, then the list, has
    /// every change up to it (none from an older server).
    #[serde(default)]
    pub version: Option<i64>,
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
    /// The versions it replaced (edits), gone now: a computer that knew one
    /// of them knows this one.
    #[serde(default)]
    pub replaced: Vec<String>,
    /// Of `size`, its original recording's (an edited clip's).
    #[serde(default)]
    pub original_size: i64,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    /// Its details as they went up: where it goes in the library, its
    /// collections and markers.
    #[serde(default)]
    pub meta: Option<Details>,
    /// It has a waveform for the web player.
    #[serde(default)]
    pub has_wave: bool,
    /// In Recently deleted from everywhere (the computers that have it put
    /// theirs in the Bin), not only from the cloud (they keep theirs).
    #[serde(default = "everywhere")]
    pub deleted_everywhere: bool,
    /// The account's other computers that have it, as it is in the cloud,
    /// by their names.
    #[serde(default)]
    pub held_on: Vec<String>,
    /// Its details' version: a change made from it is saved only if it's
    /// still the latest (else the server says so, and it's merged first).
    #[serde(default)]
    pub meta_version: i64,
}

fn everywhere() -> bool {
    true
}

impl Remote {
    /// Uploaded, and not in Recently deleted.
    pub fn live(&self) -> bool {
        self.state == "ready" && self.deleted_at.is_none()
    }

    /// When it was recorded: its file's time when it went up.
    pub fn recorded(&self) -> Option<std::time::SystemTime> {
        let t = chrono::DateTime::parse_from_rfc3339(self.recorded_at.as_deref()?).ok()?;
        Some(t.into())
    }
}

/// A collection in the cloud, as the server lists it (deleted ones too, so
/// every computer that knew one learns it's gone).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct RemoteCollection {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub deleted: bool,
}

pub(crate) fn collections() -> Result<Vec<RemoteCollection>, String> {
    call("GET", "/v1/cloud/collections", None)
}

/// Make collection `id` in the cloud, or rename it.
pub(crate) fn put_collection(id: &str, name: &str) -> Result<(), String> {
    call::<serde_json::Value>("PUT", &format!("/v1/cloud/collections/{id}"), Some(serde_json::json!({ "name": name }))).map(drop)
}

/// Delete collection `id` in the cloud (its clips stay).
pub(crate) fn delete_collection(id: &str) -> Result<(), String> {
    call::<serde_json::Value>("DELETE", &format!("/v1/cloud/collections/{id}"), None).map(drop)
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
    let (a, url, auth) = (agent(30), format!("{}/v1/cloud/clips/{id}/thumb", api()), format!("Bearer {token}"));
    let mut res = patiently(|| a.get(&url).header("Authorization", &auth).call())?;
    if !res.status().is_success() {
        return Err(error_of(&mut res));
    }
    let mut out = Vec::new();
    res.body_mut().as_reader().read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Into Recently deleted, deleted everywhere (`now`: gone for good).
pub(crate) fn delete(id: &str, now: bool) -> Result<(), String> {
    let path = if now { format!("/v1/cloud/clips/{id}?now=1") } else { format!("/v1/cloud/clips/{id}") };
    call::<serde_json::Value>("DELETE", &path, None).map(drop)
}

/// Into Recently deleted, only from the cloud: the computers that have it
/// keep it (the server takes it only for a clip one of them has said it
/// has).
pub(crate) fn delete_from_cloud(id: &str) -> Result<(), String> {
    call::<serde_json::Value>("DELETE", &format!("/v1/cloud/clips/{id}?from=cloud"), None).map(drop)
}

/// The clips this computer has, as they are in the cloud (all of them).
pub(crate) fn put_held(ids: &[String]) -> Result<(), String> {
    call::<serde_json::Value>("PUT", "/v1/cloud/held", Some(serde_json::json!({ "clips": ids }))).map(drop)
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
/// it was, on any computer. (Anything missing is left empty: older
/// versions of the app sent less.)
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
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
    /// The collections it's in, by id (see `cloud_sync.rs`; clips sent up
    /// before collections were kept in the cloud have their names).
    #[serde(default)]
    pub collections: Vec<String>,
    /// Its original recording (an edited clip's), as it went up.
    #[serde(default)]
    pub original: Option<Original>,
    /// An edited clip's parts of the recording, and how long the recording
    /// is: its moments are in the recording's time, and this is how the web
    /// player places them on the clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditSpan>,
}

/// What an edit kept of its recording (in the recording's seconds), and the
/// recording's length (kills are kept counted back from its end).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct EditSpan {
    pub parts: Vec<(f64, f64)>,
    pub recording: f64,
}

/// The place in the library a clip's details give it: its folder and file.
pub(crate) fn place_of(d: &Details) -> String {
    format!("{}/{}", d.folder.as_deref().unwrap_or_default(), d.file)
}

/// An edited clip's original recording, as it went up: it doesn't change
/// when the clip's edited again, so a new version keeps the one that's up
/// when it's the same file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Original {
    /// Its name in the edit folder (`original.mp4`).
    pub file: String,
    pub size: u64,
    /// When it was last changed, in seconds since 1970.
    pub modified: Option<u64>,
}

impl Original {
    /// The edit folder's original, as it is now.
    pub fn of(dir: &Path) -> Option<(PathBuf, Self)> {
        let path = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| is_original(p))?;
        let meta = std::fs::metadata(&path).ok()?;
        let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        let file = path.file_name()?.to_string_lossy().into_owned();
        Some((path, Self { file, size: meta.len(), modified }))
    }
}

fn is_original(p: &Path) -> bool {
    p.file_stem().is_some_and(|s| s == "original")
}

/// Links that play a clip here (its player, its editor), for a while: the
/// clip, and the recording it was cut from if it's edited. Whoever has one
/// can play it, so they're never kept or shown.
pub(crate) fn play_links(id: &str) -> Result<(String, Option<String>), String> {
    #[derive(Deserialize)]
    struct Links {
        video: String,
        original: Option<String>,
    }
    let l: Links = call("POST", &format!("/v1/cloud/clips/{id}/play"), None)?;
    let base = api();
    Ok((format!("{base}{}", l.video), l.original.map(|o| format!("{base}{o}"))))
}

/// The clip's details were saved since the version a change was made from
/// (on another computer, or the web): merged with those first, it goes
/// again.
pub(crate) const MOVED_ON: &str = "its details changed elsewhere meanwhile";

/// New details for clip `id`, made from `version` of its details (the
/// list's): saved since, it's [`MOVED_ON`].
pub(crate) fn rename(id: &str, details: &Details, version: Option<i64>) -> Result<(), String> {
    let token = token()?;
    let body = serde_json::json!({ "meta": details, "version": version });
    let mut res = agent(60).patch(&format!("{}/v1/cloud/clips/{id}", api())).header("Authorization", &format!("Bearer {token}")).send_json(body).map_err(|_| OFFLINE.to_owned())?;
    match res.status().as_u16() {
        401 => {
            crate::account::lost(&token);
            Err("you're signed out".into())
        }
        404 => Err(NOT_THERE.into()),
        409 => Err(MOVED_ON.into()),
        s if !(200..300).contains(&s) => Err(error_of(&mut res)),
        _ => Ok(()),
    }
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
    #[serde(default)]
    original: Option<Parts>,
}

/// The version a new one replaces, if it's still there: [`NOT_THERE`] when
/// it's gone (edited on another computer meanwhile, or deleted for good).
/// What the new version keeps of it: its key, when its original is the
/// same file (it isn't uploaded again then).
fn kept_original(replaces: &str, original: Option<&Original>) -> Result<Option<[u8; 32]>, String> {
    let d: Downloading = call("GET", &format!("/v1/cloud/clips/{replaces}/download"), None)?;
    if original.is_none() || d.original.is_none() || d.meta.original.as_ref() != original {
        return Ok(None);
    }
    Ok(unbase64(&d.key).and_then(|k| k.try_into().ok()))
}

/// Back up `clip`, with `details`, as a new version of `replaces` if given
/// (and still there): its id in the cloud.
pub(crate) fn back_up(clip: &crate::clips::Clip, details: &Details, replaces: Option<&str>, progress: &Progress) -> Result<String, String> {
    let info = media::probe(&clip.path).map_err(|e| e.to_string())?;
    // The version it replaces: what it keeps of it. Gone (edited on another
    // computer meanwhile, or deleted for good): this one's a clip of its
    // own, so neither edit is lost.
    let (replaces, kept) = match replaces {
        Some(old) => match kept_original(old, details.original.as_ref()) {
            Ok(kept) => (Some(old), kept),
            Err(e) if e == NOT_THERE => (None, None),
            Err(e) => return Err(e),
        },
        None => (None, None),
    };
    let work = std::env::temp_dir().join(format!("hasteclip-cloud-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        // Its lighter version, for slower connections, chats and any
        // browser (the players start with the clip itself): none when the
        // clip already is that.
        let video_size = std::fs::metadata(&clip.path).map_err(|e| e.to_string())?.len();
        let web = crate::links::light_version(&clip.path, &info, video_size, &work, progress)?;
        let web_picture = match &web {
            Some(w) => media::probe(w).map(|i| Some((i.width, i.height))).map_err(|e| e.to_string())?,
            None => None,
        };
        let thumb = work.join("thumb.jpg");
        let thumb = crate::links::picture(&clip.path, info.duration, &thumb).then_some(thumb);
        // An edited clip's edit folder: its original recording on its own
        // (kept when a new version's is the same), the rest as a zip.
        let dir = details.edit_id.as_ref().map(|id| crate::store::assets_dir(&crate::store::library_of(&clip.path), id)).filter(|d| d.is_dir());
        let original = dir.as_deref().and_then(Original::of).map(|(path, _)| path);
        let assets = match &dir {
            Some(dir) => zip_dir(dir, &work.join("assets.zip"))?,
            None => None,
        };
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).map_err(|e| e.to_string());
        let web_size = web.as_deref().map(size).transpose()?;
        let thumb_size = thumb.as_deref().map(size).transpose()?;
        let assets_size = assets.as_deref().map(size).transpose()?;
        let original_size = match (&original, kept) {
            (Some(p), None) => Some(size(p)?),
            _ => None,
        };
        let key: [u8; 32] = kept.unwrap_or_else(random_bytes);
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
                "codec": codec_name(info.codec),
                "video_size": video_size,
                "web_size": web_size,
                "web_width": web_picture.map(|p| p.0),
                "web_height": web_picture.map(|p| p.1),
                "thumb_size": thumb_size,
                "assets_size": assets_size,
                "original_size": original_size,
                "replaces": replaces,
                "keep_original": kept.is_some(),
            })),
        )?;
        let total = [&up.video].into_iter().chain(&up.web).chain(&up.assets).chain(&up.original).map(|p| p.size).sum::<u64>() + up.thumb.as_ref().map_or(0, |p| p.size);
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
        if let (Some(p), Some(file), Some(n)) = (&up.original, &original, original_size) {
            etags.insert("original", upload(&lane, file, n, &key, p, progress)?);
        }
        if let (Some(put), Some(file), Some(n)) = (&up.thumb, &thumb, thumb_size) {
            let mut enc = Encrypting::new(std::fs::File::open(file).map_err(|e| e.to_string())?, &key, n);
            let bytes = enc.take(put.size as usize)?;
            crate::links::put(&lane, &put.url, &bytes, Some("application/octet-stream"), progress)?;
        }
        call::<serde_json::Value>("POST", &format!("/v1/cloud/clips/{}/complete", up.id), Some(serde_json::json!({ "etags": etags })))?;
        // Its waveform, for the web player: not worth failing the backup
        // over (it goes up later instead, see `App::send_waves`).
        if let Err(e) = wave_of(&clip.path).and_then(|w| send_wave(&up.id, &w)) {
            log::warn!("cloud: {}'s waveform didn't go up: {e}", up.id);
        }
        Ok(up.id)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// A clip's codec as the server's told it (ffprobe's names): the web player
/// plays the clip itself only where the browser can. Others aren't named.
fn codec_name(codec: media::VideoCodec) -> Option<&'static str> {
    match codec {
        media::VideoCodec::H264 => Some("h264"),
        media::VideoCodec::Av1 => Some("av1"),
        media::VideoCodec::Other => None,
    }
}

/// How many points a clip's waveform has for the web player: plenty for a
/// timeline across a wide screen.
const WAVE_POINTS: usize = 1024;

/// A clip's sound, summarised for the web player (see
/// [`crate::waveform::wave_bytes`]).
pub(crate) fn wave_of(path: &Path) -> Result<Vec<u8>, String> {
    let info = media::probe(path).map_err(|e| e.to_string())?;
    // Its first sound is the mix in our clips, as the player plays it.
    let Some(stream) = info.audio.first().map(|a| a.index) else { return Ok(crate::waveform::wave_bytes(&[])) };
    let points = media::audio_summary(path, stream, info.duration, WAVE_POINTS).map_err(|e| format!("{e:#}"))?;
    Ok(crate::waveform::wave_bytes(&points))
}

/// Send cloud clip `id`'s waveform up (it's kept with the clip).
pub(crate) fn send_wave(id: &str, wave: &[u8]) -> Result<(), String> {
    let token = token()?;
    let (a, url, auth) = (agent(60), format!("{}/v1/cloud/clips/{id}/wave", api()), format!("Bearer {token}"));
    let mut res = patiently(|| a.put(&url).header("Authorization", &auth).header("Content-Type", "application/octet-stream").send(wave))?;
    match res.status().as_u16() {
        200..=299 => Ok(()),
        401 => {
            crate::account::lost(&token);
            Err("you're signed out".into())
        }
        404 => Err(NOT_THERE.into()),
        _ => Err(error_of(&mut res)),
    }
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

/// An edit folder as a zip, without its original (that goes up on its
/// own) or a render being saved: nothing (`None`) if that's all it has.
fn zip_dir(dir: &Path, out: &Path) -> Result<Option<PathBuf>, String> {
    use zip::write::SimpleFileOptions;
    let files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && !is_original(p) && !p.file_stem().is_some_and(|s| s == "rendering"))
        .collect();
    if files.is_empty() {
        return Ok(None);
    }
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true);
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| e.to_string())?));
    for path in files {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok(Some(out.to_path_buf()))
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
    #[serde(default)]
    original: Option<File>,
}

/// Download cloud clip `id` into `lib`, decrypted, as `to` (its place in
/// the library; a file there already is replaced, once it's all here),
/// dated `recorded` (when it was recorded, as the cloud's list says):
/// where it is, and its details (for its markers and collections).
pub(crate) fn download(id: &str, lib: &Path, to: &Path, recorded: Option<std::time::SystemTime>, progress: &Progress) -> Result<(PathBuf, Details), String> {
    let d: Downloading = call("GET", &format!("/v1/cloud/clips/{id}/download"), None)?;
    let key: [u8; 32] = unbase64(&d.key).and_then(|k| k.try_into().ok()).ok_or("its key isn't right")?;
    progress.total.store([Some(&d.video), d.assets.as_ref(), d.original.as_ref()].into_iter().flatten().map(|f| encrypted_len(f.size)).sum(), Ordering::Relaxed);
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let to = to.to_path_buf();
    let part = to.with_extension("download");
    // Played here, its copy to play from all here (see [`cache`]): that's
    // the clip, so it doesn't come down again. Copied, not moved: a player
    // may still be reading it.
    let played = cached(id).filter(|c| std::fs::metadata(c).is_ok_and(|m| m.len() == d.video.size));
    let got = match played {
        Some(copy) => {
            log::info!("cloud: {id} is here already, as it was played: its copy is taken");
            std::fs::copy(&copy, &part).map(|_| progress.already(encrypted_len(d.video.size))).map_err(|e| format!("couldn't copy it: {e}"))
        }
        None => fetch(&d.video.url, &part, &key, d.video.size, progress),
    };
    if let Err(e) = got {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    // The edit folder first: the clip finds it by its id once it's there.
    if let Some(edit) = d.meta.edit_id.as_deref().filter(|id| crate::store::valid_id(id)) {
        let dir = crate::store::assets_dir(lib, edit);
        let got = (|| {
            if let Some(a) = &d.assets {
                let zip = std::env::temp_dir().join(format!("hasteclip-cloud-{}.zip", uuid::Uuid::new_v4()));
                let unzipped = fetch(&a.url, &zip, &key, a.size, progress).and_then(|()| unzip(&zip, &dir));
                let _ = std::fs::remove_file(&zip);
                unzipped?;
            }
            // Its original, as it was (its time too: the next version
            // keeps the one that's up).
            if let (Some(f), Some(o)) = (&d.original, &d.meta.original) {
                let name = Path::new(&o.file).file_name().filter(|n| is_original(Path::new(n))).ok_or("its original's name isn't right")?;
                crate::store::create_assets_dir(lib, edit).map_err(|e| e.to_string())?;
                let to = dir.join(name);
                fetch(&f.url, &to, &key, f.size, progress)?;
                if let Some(secs) = o.modified {
                    let at = std::time::UNIX_EPOCH + Duration::from_secs(secs);
                    let _ = std::fs::File::options().write(true).open(&to).and_then(|f| f.set_modified(at));
                }
            }
            Ok::<(), String>(())
        })();
        if let Err(e) = got {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    }
    // Its time as it was, before it's in the library: a clip whose name
    // doesn't say when it was recorded is dated by its file's time, which
    // would be the download's.
    if let Some(at) = recorded {
        let _ = std::fs::File::options().write(true).open(&part).and_then(|f| f.set_modified(at));
    }
    std::fs::rename(&part, &to).map_err(|e| e.to_string())?;
    Ok((to, d.meta))
}

/// Where clips played from the cloud are kept, so playing one again (or
/// scrubbing through it) is as quick as for any clip.
fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("hasteclip").join("cloud")
}

/// Cloud clip `id`, played before: its copy here.
pub(crate) fn cached(id: &str) -> Option<PathBuf> {
    let p = cache_dir().join(format!("{id}.mp4"));
    p.is_file().then_some(p)
}

/// Bring cloud clip `id` to the cache (the clip itself, decrypted), to play
/// it from there. The cache keeps the clips played last, up to `keep`
/// bytes.
pub(crate) fn cache(id: &str, keep: u64, progress: &Progress) -> Result<PathBuf, String> {
    let d: Downloading = call("GET", &format!("/v1/cloud/clips/{id}/download"), None)?;
    let key: [u8; 32] = unbase64(&d.key).and_then(|k| k.try_into().ok()).ok_or("its key isn't right")?;
    progress.total.store(encrypted_len(d.video.size), Ordering::Relaxed);
    let dir = cache_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let to = dir.join(format!("{id}.mp4"));
    let part = dir.join(format!("{id}.part"));
    if let Err(e) = fetch(&d.video.url, &part, &key, d.video.size, progress) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &to).map_err(|e| e.to_string())?;
    trim_cache(&dir, keep, &to);
    Ok(to)
}

/// The cache down to `keep` bytes, the clips played longest ago going
/// first (never `now`, just played).
fn trim_cache(dir: &Path, keep: u64, now: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = entries
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (e.path(), m.len(), m.accessed().or_else(|_| m.modified()).unwrap_or(std::time::UNIX_EPOCH)))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.2);
    for (path, size, _) in files {
        if total <= keep {
            break;
        }
        if path != now && std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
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
#[cfg(test)]
fn free_name(path: &Path) -> PathBuf {
    free_name_among(path, |p| p.exists())
}

/// `path`, or `name (2).mp4` and so on, whichever `taken` says isn't.
pub(crate) fn free_name_among(path: &Path, taken: impl Fn(&Path) -> bool) -> PathBuf {
    if !taken(path) {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| path.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| !taken(p)).expect("a free name")
}

// Which clips are up.

/// A clip of this library that's in the cloud.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Entry {
    /// The version in the cloud that the file here is.
    pub id: String,
    /// The file as it was then (a changed one goes up again).
    pub version: Option<Version>,
    /// Its details as last agreed with the cloud: a change here and one made
    /// on another computer are told apart by them.
    #[serde(default)]
    pub synced: Option<Details>,
    /// When it was last opened, or came here (seconds since 1970): what
    /// Keep on this computer counts from.
    #[serde(default)]
    pub used: Option<u64>,
    /// The cloud has a newer version of it (edited on another computer):
    /// it comes down, in place of this one.
    #[serde(default)]
    pub behind: bool,
    /// Deleted from the cloud, kept here: it isn't backed up again by
    /// itself (Back up puts it back).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kept_out: bool,
}

impl Entry {
    pub fn new(id: String, version: Option<Version>) -> Self {
        Self { id, version, used: Some(now_secs()), ..Self::default() }
    }
}

/// A clip deleted here: its cloud copy goes to Recently deleted at once,
/// and this is kept while Undo's there (Undo restores it).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Gone {
    key: String,
    entry: Entry,
    at: u64,
    /// It was only in the cloud: Undo has no file to put back.
    #[serde(default)]
    cloud_only: bool,
    /// The cloud has it in Recently deleted (else it's on its way, or waits
    /// for the server to be reachable).
    #[serde(default)]
    sent: bool,
}

/// Where a clip only in the cloud sits in the library (`at`), and the place
/// its details gave it then (`from`, folder and file): when its details
/// give it another, it was moved or renamed on another computer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Home {
    pub at: String,
    pub from: String,
    /// Its details as last agreed with the cloud (what a merge starts from,
    /// as a clip's [`Entry::synced`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced: Option<Details>,
    /// The file it was here, when it went from this computer without the
    /// app (deleted in a file manager, say): put back (from the Bin), it's
    /// this clip again, not a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<Version>,
}

#[derive(Default, Serialize, Deserialize)]
struct IndexFile {
    clips: HashMap<String, Entry>,
    #[serde(default)]
    deleted: Vec<Gone>,
    #[serde(default)]
    homes: HashMap<String, Home>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    agreed: HashMap<String, String>,
}

/// The library's clips in the cloud.
#[derive(Default)]
pub(crate) struct Index {
    lib: PathBuf,
    clips: HashMap<String, Entry>,
    deleted: Vec<Gone>,
    /// Where clips only in the cloud sit in the library, by id: their cards
    /// stay put, in their collections, with their markers.
    homes: HashMap<String, Home>,
    /// Clips whose details changed here and are still to go up, by id
    /// (kept, so a change made just before the app quits, or while the
    /// server can't be reached, still goes).
    pending: HashSet<String>,
    /// The collections last agreed with the cloud, by id: their names (what
    /// changed since, on either side, is what changed there).
    agreed: HashMap<String, String>,
    pub changes: u64,
    /// A clip was opened since the index was last saved ([`Self::used`]).
    used_unsaved: std::sync::atomic::AtomicBool,
    /// A test instance's index of the real cloud: never saved. It's the
    /// installed app's file, and this one's copy, loaded at its start, would
    /// write over what that app changed since (a backup it recorded).
    read_only: bool,
}

const UNDO_FOR: Duration = Duration::from_secs(20);

impl Index {
    pub fn load(lib: &Path) -> Self {
        let file: IndexFile = std::fs::read(index_path(lib)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            lib: lib.to_path_buf(),
            clips: file.clips,
            deleted: file.deleted,
            homes: file.homes,
            pending: file.pending.into_iter().collect(),
            agreed: file.agreed,
            changes: 0,
            used_unsaved: Default::default(),
            read_only: crate::test_instance() && !other_server(),
        }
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

    /// The cloud ids of the clips here.
    pub fn ids(&self) -> HashSet<&str> {
        self.clips.values().map(|e| e.id.as_str()).collect()
    }

    /// Every clip here that's in the cloud, and its entry.
    pub fn all(&self) -> impl Iterator<Item = (PathBuf, &Entry)> {
        self.clips.iter().map(|(k, e)| (self.lib.join(k), e))
    }

    /// The clip here that's cloud clip `id`, and its entry.
    pub fn find(&self, id: &str) -> Option<(PathBuf, &Entry)> {
        self.clips.iter().find(|(_, e)| e.id == id).map(|(k, e)| (self.lib.join(k), e))
    }

    /// The collections last agreed with the cloud: their names, by id.
    pub fn agreed_collections(&self) -> &HashMap<String, String> {
        &self.agreed
    }

    /// Collection `id` is agreed on as `name` now, or (`None`) gone on both
    /// sides.
    pub fn set_agreed_collection(&mut self, id: &str, name: Option<&str>) {
        let changed = match name {
            Some(n) => self.agreed.insert(id.to_owned(), n.to_owned()).as_deref() != Some(n),
            None => self.agreed.remove(id).is_some(),
        };
        if changed {
            self.save();
        }
    }

    /// Clips whose details are still to go up.
    pub fn pending(&self) -> impl Iterator<Item = &str> {
        self.pending.iter().map(String::as_str)
    }

    pub fn is_pending(&self, id: &str) -> bool {
        self.pending.contains(id)
    }

    /// Clip `id`'s details are to go up, or are up.
    pub fn set_pending(&mut self, id: &str, pending: bool) {
        let changed = if pending { self.pending.insert(id.to_owned()) } else { self.pending.remove(id) };
        if changed {
            self.save();
        }
    }

    /// Where cloud clip `id`, only in the cloud, sits in the library.
    pub fn home_of(&self, id: &str) -> Option<PathBuf> {
        self.homes.get(id).map(|h| self.lib.join(&h.at))
    }

    /// The place cloud clip `id`'s details gave it when it was put there.
    pub fn home_from(&self, id: &str) -> Option<&str> {
        self.homes.get(id).map(|h| h.from.as_str())
    }

    /// Cloud clip `id`, only in the cloud, sits at `clip` now, its details
    /// saying `from` (see [`place_of`]).
    pub fn set_home(&mut self, id: &str, clip: &Path, from: String) {
        let Some(at) = self.key(clip) else { return };
        let synced = self.homes.get(id).and_then(|h| h.synced.clone());
        let version = self.homes.get(id).and_then(|h| h.version);
        let home = Home { at, from, synced, version };
        if self.homes.get(id) != Some(&home) {
            self.homes.insert(id.to_owned(), home);
            self.changes += 1;
            self.save();
        }
    }

    /// Cloud clip `id`'s details, only in the cloud, as last agreed on.
    pub fn home_synced(&self, id: &str) -> Option<&Details> {
        self.homes.get(id)?.synced.as_ref()
    }

    /// Cloud clip `id`, only in the cloud, is agreed on as `details` now.
    pub fn set_home_synced(&mut self, id: &str, details: Details) {
        if let Some(h) = self.homes.get_mut(id)
            && h.synced.as_ref() != Some(&details)
        {
            h.synced = Some(details);
            self.changes += 1;
            self.save();
        }
    }

    /// The clip at `clip` left this computer for the cloud: its card stays
    /// there.
    pub fn moved_to_cloud(&mut self, clip: &Path, from: String) {
        let Some(k) = self.key(clip) else { return };
        if let Some(e) = self.clips.remove(&k) {
            self.homes.insert(e.id, Home { at: k, from, synced: e.synced, version: None });
            self.changes += 1;
            self.save();
        }
    }

    /// The file at `clip` went from this computer without the app (deleted
    /// in a file manager, say), and its clip's in the cloud: its card stays,
    /// as one only in the cloud, as Keep only in the cloud leaves it. Put
    /// back as it was, it's this clip again ([`Index::put_back`]).
    pub fn file_gone(&mut self, clip: &Path, from: String) {
        let Some(k) = self.key(clip) else { return };
        if let Some(e) = self.clips.remove(&k) {
            self.homes.insert(e.id, Home { at: k, from, synced: e.synced, version: e.version });
            self.changes += 1;
            self.save();
        }
    }

    /// A file at `clip` that's the one a card only in the cloud was when it
    /// went from here (put back from the Bin): that clip here again, by id.
    pub fn put_back(&mut self, clip: &Path, version: Version) -> Option<String> {
        let k = self.key(clip)?;
        let id = self.homes.iter().find(|(_, h)| h.at == k && h.version == Some(version)).map(|(id, _)| id.clone())?;
        let home = self.homes.remove(&id)?;
        self.clips.insert(k, Entry { id: id.clone(), version: Some(version), synced: home.synced, used: Some(now_secs()), ..Entry::default() });
        self.changes += 1;
        self.save();
        Some(id)
    }

    /// It was opened (or came here) just now. Saved with the next change,
    /// or by [`Self::save_used`]: not at once, as the clip opens and its file
    /// is read (on a hard drive busy reading it, writing the index then
    /// took up to 150 ms, measured, and the UI waited).
    pub fn used(&mut self, clip: &Path) {
        if let Some(k) = self.key(clip)
            && let Some(e) = self.clips.get_mut(&k)
        {
            e.used = Some(now_secs());
            self.used_unsaved.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Save when clips were opened ([`Self::used`]), unless that's saved
    /// already.
    pub fn save_used(&self) {
        if self.used_unsaved.load(std::sync::atomic::Ordering::Relaxed) {
            self.save();
        }
    }

    /// A clip that's only in the cloud was deleted (at its card's place):
    /// to Recently deleted at once (Undo restores it).
    pub fn deleted_cloud_only(&mut self, clip: &Path, id: &str) {
        let Some(key) = self.key(clip) else { return };
        // Its collections and markers go from here with it: restored, its
        // card takes the cloud's again (not "agreed on already").
        if let Some(h) = self.homes.get_mut(id) {
            h.synced = None;
        }
        self.deleted.push(Gone { key, entry: Entry::new(id.to_owned(), None), at: now_secs(), cloud_only: true, sent: false });
        self.changes += 1;
        self.save();
    }

    /// Whether cloud clip `id` is on its way to Recently deleted (deleted
    /// just now, Undo still there).
    pub fn deleting(&self, id: &str) -> bool {
        self.deleted.iter().any(|g| g.entry.id == id)
    }

    /// The clip at `clip` isn't in the cloud's index any more (it was
    /// deleted everywhere, from another computer or the web): its entry,
    /// and the place its card had if it was only in the cloud.
    pub fn forget(&mut self, clip: &Path) -> Option<Entry> {
        let k = self.key(clip)?;
        let e = self.clips.remove(&k)?;
        self.homes.remove(&e.id);
        self.changes += 1;
        self.save();
        Some(e)
    }

    /// Change a clip's entry.
    pub fn update(&mut self, clip: &Path, change: impl FnOnce(&mut Entry)) {
        if let Some(k) = self.key(clip)
            && let Some(e) = self.clips.get_mut(&k)
        {
            change(e);
            self.changes += 1;
            self.save();
        }
    }

    pub fn set(&mut self, clip: &Path, entry: Entry) {
        if let Some(k) = self.key(clip) {
            self.homes.remove(&entry.id);
            self.clips.insert(k, entry);
            self.changes += 1;
            self.save();
        }
    }

    /// Clips here whose cloud copies were replaced by new versions (edited
    /// on another computer): a clip unchanged here is behind, and its new
    /// version comes down. One changed here too keeps the version it was
    /// made from: its own goes up as a clip of its own, so neither edit is
    /// lost.
    pub fn follow_versions(&mut self, remote: &[Remote]) {
        let new_of: HashMap<&str, &str> = remote.iter().flat_map(|r| r.replaced.iter().map(move |old| (old.as_str(), r.id.as_str()))).collect();
        if new_of.is_empty() {
            return;
        }
        let mut changed = false;
        // Ids that follow their new versions: details still to go up do too.
        let mut followed: Vec<String> = Vec::new();
        for (k, e) in &mut self.clips {
            if let Some(new) = new_of.get(e.id.as_str())
                && e.version.is_some()
                && Version::of(&self.lib.join(k)) == e.version
            {
                followed.push(std::mem::replace(&mut e.id, (*new).to_owned()));
                e.behind = true;
                changed = true;
            }
        }
        for g in &mut self.deleted {
            if let Some(new) = new_of.get(g.entry.id.as_str()) {
                g.entry.id = (*new).to_owned();
                changed = true;
            }
        }
        for id in self.homes.keys().filter(|id| new_of.contains_key(id.as_str())).cloned().collect::<Vec<_>>() {
            if let Some(home) = self.homes.remove(&id) {
                self.homes.insert(new_of[id.as_str()].to_owned(), home);
                followed.push(id);
                changed = true;
            }
        }
        for old in followed {
            if self.pending.remove(&old) {
                self.pending.insert(new_of[old.as_str()].to_owned());
            }
        }
        if changed {
            self.changes += 1;
            self.save();
        }
    }

    /// The clip changed here, but its cloud copy is still it (made smaller
    /// to free up room: the cloud keeps the better one).
    pub fn same_clip(&mut self, clip: &Path) {
        if let Some(k) = self.key(clip)
            && let Some(e) = self.clips.get_mut(&k)
        {
            e.version = Version::of(clip);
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

    /// Deleted here: its cloud copy goes to Recently deleted at once.
    pub fn deleted(&mut self, clip: &Path) {
        let Some(key) = self.key(clip) else { return };
        if let Some(entry) = self.clips.remove(&key) {
            self.deleted.push(Gone { key, entry, at: now_secs(), cloud_only: false, sent: false });
            self.changes += 1;
            self.save();
        }
    }

    /// Undo: the clip's place in the cloud is back (unless it was only in
    /// the cloud: there's no file here to have one). Its cloud id, and
    /// whether its copy is in Recently deleted already (to restore it).
    pub fn undeleted(&mut self, clip: &Path) -> Option<(String, bool)> {
        let key = self.key(clip)?;
        let i = self.deleted.iter().position(|g| g.key == key)?;
        let g = self.deleted.remove(i);
        let gone = (g.entry.id.clone(), g.sent);
        if !g.cloud_only {
            self.clips.insert(key, g.entry);
        }
        self.changes += 1;
        self.save();
        Some(gone)
    }

    /// Cloud copies deleted here that aren't in Recently deleted yet.
    pub fn unsent_deletes(&self) -> Vec<String> {
        self.deleted.iter().filter(|g| !g.sent).map(|g| g.entry.id.clone()).collect()
    }

    /// Cloud clip `id` is in Recently deleted now. False if its delete was
    /// undone on the way (it's to be restored, then).
    pub fn delete_sent(&mut self, id: &str) -> bool {
        let Some(g) = self.deleted.iter_mut().find(|g| g.entry.id == id) else { return false };
        g.sent = true;
        self.save();
        true
    }

    /// What's been deleted, past Undo's moment, is forgotten (the cloud has
    /// it, in Recently deleted).
    pub fn forget_old_deletes(&mut self) {
        let now = now_secs();
        let before = self.deleted.len();
        self.deleted.retain(|g| !g.sent || now.saturating_sub(g.at) < UNDO_FOR.as_secs());
        if self.deleted.len() != before {
            self.save();
        }
    }

    pub fn forget_deleted(&mut self, id: &str) {
        let before = self.deleted.len();
        self.deleted.retain(|g| g.entry.id != id);
        if self.deleted.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        self.used_unsaved.store(false, std::sync::atomic::Ordering::Relaxed);
        if self.read_only {
            return;
        }
        let path = index_path(&self.lib);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut pending: Vec<String> = self.pending.iter().cloned().collect();
        pending.sort();
        let file = IndexFile { clips: self.clips.clone(), deleted: self.deleted.clone(), homes: self.homes.clone(), pending, agreed: self.agreed.clone() };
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
    let name = if other_server() { "cloud-dev.json" } else { "cloud.json" };
    lib.join(crate::store::DIR).join(name)
}

/// The app talks to another server than the real cloud (`HASTECLIP_API`,
/// a development one).
pub(crate) fn other_server() -> bool {
    std::env::var_os("HASTECLIP_API").is_some()
}

// Work in the background.

/// What's being done: one clip going up at a time, and one coming down.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Doing {
    BackUp(PathBuf),
    /// Cloud clip `id` to this computer, as `to`.
    Download { id: String, to: PathBuf, why: Why },
    /// Cloud clip `id` to the cache, to play from (see [`cache`]).
    Cache(String),
}

/// Why a clip comes down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// Download: to keep on this computer.
    Asked,
    /// Edit: for the editor, which waits for it (and stops it when left).
    Edit,
    /// The cloud has a newer version of the clip here (edited on another
    /// computer): it takes this one's place.
    Newer,
}

pub(crate) struct Job {
    pub doing: Doing,
    pub progress: Arc<Progress>,
    done: std::sync::mpsc::Receiver<Result<Done, String>>,
}

pub(crate) enum Done {
    BackedUp { path: PathBuf, id: String, version: Option<Version>, details: Details },
    Downloaded { id: String, path: PathBuf, details: Details, why: Why },
    Cached { id: String, path: PathBuf },
}

impl Job {
    pub fn start(ctx: &egui::Context, doing: Doing, work: impl FnOnce(&Progress) -> Result<Done, String> + Send + 'static) -> Self {
        let progress = Arc::new(Progress::default());
        let (tx, done) = std::sync::mpsc::channel();
        let (p, ctx) = (progress.clone(), ctx.clone());
        log::info!("cloud: {doing:?}");
        let (said, started) = (doing.clone(), Instant::now());
        std::thread::spawn(move || {
            let result = work(&p);
            let took = capture::logging::Ago(started.elapsed());
            match &result {
                Ok(_) => log::info!("cloud: {said:?} done in {took}"),
                // Told to stop (for a game, for the editor's download, or
                // the editor waiting for it was left): nothing went wrong.
                Err(_) if p.cancelled_now() => log::info!("cloud: {said:?} stopped, after {took}"),
                Err(e) => log::warn!("cloud: {said:?} didn't work, after {took}: {e}"),
            }
            let _ = tx.send(result);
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
/// The same while the server says when anything changes (`changes`): only
/// in case word of one was missed.
pub(crate) const LOOK_EVERY_LIVE: Duration = Duration::from_secs(30 * 60);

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
    fn a_file_gone_without_the_app_stays_a_card_and_comes_back_as_itself() {
        let dir = std::env::temp_dir().join(format!("hasteclip-cloud-gone-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut idx = Index::load(&dir);
        let a = dir.join("CS2").join("ace.mp4");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::write(&a, "ace").unwrap();
        let v = Version::of(&a).unwrap();
        idx.set(&a, Entry::new("c1".into(), Some(v)));
        // Deleted in a file manager: its card stays, only in the cloud.
        idx.file_gone(&a, "CS2/ace.mp4".into());
        assert!(idx.get(&a).is_none() && !idx.ids().contains("c1"));
        assert_eq!(idx.home_of("c1"), Some(a.clone()));
        // A different file there isn't it.
        let other = dir.join("other.mp4");
        std::fs::write(&other, "something else").unwrap();
        assert_eq!(idx.put_back(&a, Version::of(&other).unwrap()), None);
        // Put back from the Bin as it was: that clip again, not a new one.
        assert_eq!(idx.put_back(&a, v).as_deref(), Some("c1"));
        assert_eq!(idx.get(&a).map(|e| (e.id.as_str(), e.version)), Some(("c1", Some(v))));
        assert_eq!(idx.home_of("c1"), None);
    }

    #[test]
    fn a_cloud_card_deleted_here_takes_the_clouds_details_when_restored() {
        let dir = std::env::temp_dir().join(format!("hasteclip-cloud-agreed-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut idx = Index::load(&dir);
        let a = dir.join("CS2").join("ace.mp4");
        idx.set_home("c1", &a, "CS2/ace.mp4".into());
        idx.set_home_synced("c1", Details { title: "Ace".into(), collections: vec!["best".into()], ..Details::default() });
        assert!(idx.home_synced("c1").is_some());
        // Deleted here (its collections and markers go from here with it):
        // nothing's agreed on any more, so restored, it takes the cloud's.
        idx.deleted_cloud_only(&a, "c1");
        assert!(idx.home_synced("c1").is_none());
        assert_eq!(idx.home_of("c1"), Some(a), "its card would come back where it was");
    }

    #[test]
    fn the_index_follows_and_holds_deletes_for_undo() {
        let dir = std::env::temp_dir().join(format!("hasteclip-cloud-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut idx = Index::load(&dir);
        let a = dir.join("CS2").join("ace.mp4");
        idx.set(&a, Entry::new("c1".into(), None));
        let b = dir.join("CS2").join("clutch.mp4");
        idx.follow(&a, &b);
        assert!(idx.get(&a).is_none());
        assert_eq!(Index::load(&dir).get(&b).unwrap().id, "c1");
        assert!(idx.ids().contains("c1"));
        // Deleted: its cloud copy goes to Recently deleted at once.
        idx.deleted(&b);
        assert_eq!(idx.unsent_deletes(), ["c1"]);
        // Undone before the server had it: nothing to restore.
        assert_eq!(idx.undeleted(&b), Some(("c1".to_owned(), false)));
        assert_eq!(idx.get(&b).unwrap().id, "c1");
        // Undone after: it's to be restored.
        idx.deleted(&b);
        assert!(idx.delete_sent("c1") && idx.unsent_deletes().is_empty());
        assert_eq!(idx.undeleted(&b), Some(("c1".to_owned(), true)));
        // Undone while its delete was on the way: it's to be restored when
        // the server answers.
        idx.deleted(&b);
        idx.undeleted(&b);
        assert!(!idx.delete_sent("c1"));
        // Its room here freed: only in the cloud, its card stays where it was.
        idx.moved_to_cloud(&b, "CS2/clutch.mp4".into());
        assert!(idx.get(&b).is_none() && idx.unsent_deletes().is_empty());
        assert_eq!(idx.home_of("c1"), Some(b.clone()));
        assert_eq!(Index::load(&dir).home_from("c1"), Some("CS2/clutch.mp4"));
        // Deleted while only in the cloud: Undo has no file to bring back.
        idx.deleted_cloud_only(&b, "c1");
        assert!(idx.deleting("c1"));
        idx.undeleted(&b);
        assert!(!idx.deleting("c1") && idx.get(&b).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a server of its own (`HASTECLIP_API`, with cloud storage),
    /// signed in to an account with a plan (`HASTECLIP_TEST_TOKEN`): an
    /// edited clip goes up, plays from its link (the clip itself, byte for
    /// byte, as Original quality), comes back down whole with its edit
    /// folder and its date, and goes for good.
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
        // Recorded the day before: it comes down dated then, not today.
        let recorded: std::time::SystemTime = chrono::DateTime::parse_from_rfc3339("2026-11-30T10:00:00+01:00").unwrap().into();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(recorded).unwrap();
        let dated = |p: &Path| {
            let t = std::fs::metadata(p).unwrap().modified().unwrap();
            t.duration_since(recorded).unwrap_or_else(|e| e.duration()) < Duration::from_secs(1)
        };
        // Its edit folder: the recording it was cut from, and the edit.
        let edit_dir = crate::store::assets_dir(&lib, "e2eedit1");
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
            id: Some("e2eedit1".into()),
            original: None,
            folder: Some("Counter-Strike 2".into()),
            kept_bytes: 0,
            cloud: None,
        };
        let details = Details {
            title: "Ace".into(),
            game: Some("Counter-Strike 2".into()),
            file: path.file_name().unwrap().to_string_lossy().into_owned(),
            folder: Some("Counter-Strike 2".into()),
            edit_id: Some("e2eedit1".into()),
            moments: crate::moments::Moments { kills: Vec::new(), markers: vec![2.5] },
            collections: vec!["Best".into()],
            original: Original::of(&edit_dir).map(|(_, o)| o),
            edit: None,
        };
        let progress = Progress::default();
        let before = storage().unwrap().used;
        let id = back_up(&clip, &details, None, &progress).expect("it goes up");
        assert!(progress.fraction() > 0.99, "{}", progress.fraction());
        let first = progress.total.load(Ordering::Relaxed);
        let listed = list().unwrap().into_iter().find(|c| c.id == id).expect("listed");
        assert_eq!((listed.title.as_str(), listed.game.as_deref()), ("Ace", Some("Counter-Strike 2")));
        assert!(storage().unwrap().used > before);

        // Its link plays the clip itself as Original quality, byte for byte.
        let (_, url) = link(&id).unwrap();
        let mut res = agent(60).get(format!("{url}.mp4?original=1")).call().unwrap();
        let mut got = Vec::new();
        res.body_mut().as_reader().read_to_end(&mut got).unwrap();
        assert_eq!(got, std::fs::read(&path).unwrap(), "Original quality is the clip");
        // A 1080p clip at 40 Mbit/s goes up with a 720p version too, but
        // chats play the clip itself (H.264, under 100 MB): its link does.
        let mut res = agent(60).get(format!("{url}.mp4")).call().unwrap();
        let mut web = Vec::new();
        res.body_mut().as_reader().read_to_end(&mut web).unwrap();
        assert_eq!(web, got);
        // Its page's lighter version: 720p.
        let light = root.join("light.mp4");
        let mut res = agent(60).get(format!("{url}.mp4?q=light")).call().unwrap();
        std::io::copy(&mut res.body_mut().as_reader(), &mut std::fs::File::create(&light).unwrap()).unwrap();
        let li = media::probe(&light).unwrap();
        assert_eq!((li.width, li.height, li.codec), (1280, 720, media::VideoCodec::H264));

        // On another computer: back as it was, with its edit folder.
        let there = root.join("there");
        let home = there.join("Counter-Strike 2").join(path.file_name().unwrap());
        let (back, d) = download(&id, &there, &home, listed.recorded(), &Progress::default()).expect("it comes back");
        assert_eq!(back, there.join("Counter-Strike 2").join(path.file_name().unwrap()));
        assert_eq!(std::fs::read(&back).unwrap(), std::fs::read(&path).unwrap());
        assert_eq!(d, details);
        assert!(dated(&back), "dated when it was recorded, not when it came down");
        let restored = crate::store::assets_dir(&there, "e2eedit1");
        assert_eq!(std::fs::read(restored.join("original.mp4")).unwrap(), vec![7u8; 300_000]);
        assert_eq!(std::fs::read(restored.join("edit.json")).unwrap(), br#"{"trim":[1.0,7.0]}"#);

        // Edited again: the new version keeps the original that's up (it
        // doesn't go up again), and replaces the old one.
        std::fs::write(edit_dir.join("edit.json"), br#"{"trim":[2.0,6.0]}"#).unwrap();
        let progress = Progress::default();
        let v2 = back_up(&clip, &details, Some(&id), &progress).expect("its new version goes up");
        // All the first did, the 720p version too, but its 300 KB original.
        let sent = progress.total.load(Ordering::Relaxed);
        assert!(sent < first - 200_000, "the original didn't go up again ({sent} bytes, {first} the first time)");
        let listed = list().unwrap();
        assert!(listed.iter().all(|c| c.id != id), "the old version's gone");
        let v2_listed = listed.iter().find(|c| c.id == v2).expect("the new one's there");
        assert_eq!(v2_listed.replaced, std::slice::from_ref(&id));
        assert_eq!(v2_listed.original_size, 300_000);
        let again = root.join("again");
        let home = again.join("Counter-Strike 2").join(path.file_name().unwrap());
        let (back, _) = download(&v2, &again, &home, v2_listed.recorded(), &Progress::default()).expect("the new version comes down");
        assert!(dated(&back), "an edit is dated as its recording");
        let restored = crate::store::assets_dir(&again, "e2eedit1");
        assert_eq!(std::fs::read(restored.join("original.mp4")).unwrap(), vec![7u8; 300_000], "with the original it kept");
        assert_eq!(std::fs::read(restored.join("edit.json")).unwrap(), br#"{"trim":[2.0,6.0]}"#);
        // It plays from a play link, as the player plays it.
        let (url, original) = play_links(&v2).unwrap();
        assert!(original.is_some(), "and its original plays too (the editor's)");
        let mut res = agent(60).get(&url).header("Range", "bytes=0-99").call().unwrap();
        assert_eq!(res.status(), 206);
        let mut head = Vec::new();
        res.body_mut().as_reader().read_to_end(&mut head).unwrap();
        assert_eq!(head, std::fs::read(&path).unwrap()[..100]);

        delete(&v2, true).unwrap();
        assert!(list().unwrap().iter().all(|c| c.id != v2));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_index_finds_new_versions() {
        let lib = std::env::temp_dir().join(format!("hasteclip-cloud-versions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&lib).unwrap();
        let mut index = Index::load(&lib);
        // Unchanged here since they went up.
        for f in ["a.mp4", "b.mp4", "c.mp4"] {
            std::fs::write(lib.join(f), f).unwrap();
        }
        index.set(&lib.join("a.mp4"), Entry::new("v1".into(), Version::of(&lib.join("a.mp4"))));
        index.set(&lib.join("b.mp4"), Entry::new("other".into(), Version::of(&lib.join("b.mp4"))));
        // Changed here since: keeps the version it was made from, to go up
        // as a clip of its own.
        index.set(&lib.join("c.mp4"), Entry::new("w1".into(), Version::of(&lib.join("c.mp4"))));
        std::fs::write(lib.join("c.mp4"), "c.mp4, edited here").unwrap();
        let remote = |id: &str, replaced: &[&str]| Remote {
            id: id.into(),
            state: "ready".into(),
            title: String::new(),
            game: None,
            recorded_at: None,
            duration_ms: 1,
            size: 1,
            deleted_at: None,
            link: None,
            replaced: replaced.iter().map(|s| (*s).to_owned()).collect(),
            original_size: 0,
            width: 1920,
            height: 1080,
            meta: None,
            has_wave: false,
            deleted_everywhere: true,
            held_on: Vec::new(),
            meta_version: 0,
        };
        // Edited twice on another computer: v1 became v3, w1 became w2.
        index.follow_versions(&[remote("v3", &["v1", "v2"]), remote("other", &[]), remote("w2", &["w1"])]);
        let a = index.get(&lib.join("a.mp4")).unwrap();
        assert_eq!((a.id.as_str(), a.behind), ("v3", true), "it's behind: the new version comes down");
        assert_eq!(index.get(&lib.join("b.mp4")).unwrap().id, "other");
        let c = index.get(&lib.join("c.mp4")).unwrap();
        assert_eq!((c.id.as_str(), c.behind), ("w1", false), "both edited: neither is lost");
        assert_eq!(Index::load(&lib).get(&lib.join("a.mp4")).unwrap().id, "v3", "kept");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn details_still_to_go_up_are_kept_and_follow_new_versions() {
        let lib = std::env::temp_dir().join(format!("hasteclip-cloud-pending-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&lib).unwrap();
        let mut index = Index::load(&lib);
        for f in ["a.mp4", "b.mp4"] {
            std::fs::write(lib.join(f), f).unwrap();
        }
        index.set(&lib.join("a.mp4"), Entry::new("v1".into(), Version::of(&lib.join("a.mp4"))));
        // Edited here too: it stays the version it was made from, and so
        // do its details still to go up.
        index.set(&lib.join("b.mp4"), Entry::new("w1".into(), Version::of(&lib.join("b.mp4"))));
        std::fs::write(lib.join("b.mp4"), "b.mp4, edited here").unwrap();
        // Only in the cloud, its card here.
        index.set_home("k1", &lib.join("CS2").join("k.mp4"), "CS2/k.mp4".into());
        for id in ["v1", "w1", "k1"] {
            index.set_pending(id, true);
        }
        // Kept, for after the app starts again.
        let mut got: Vec<String> = Index::load(&lib).pending().map(str::to_owned).collect();
        got.sort();
        assert_eq!(got, ["k1", "v1", "w1"]);
        // Edited on another computer: what's still to go up goes to the
        // new versions.
        let remote = |id: &str, replaced: &[&str]| Remote {
            id: id.into(),
            state: "ready".into(),
            title: String::new(),
            game: None,
            recorded_at: None,
            duration_ms: 1,
            size: 1,
            deleted_at: None,
            link: None,
            replaced: replaced.iter().map(|s| (*s).to_owned()).collect(),
            original_size: 0,
            width: 1920,
            height: 1080,
            meta: None,
            has_wave: false,
            deleted_everywhere: true,
            held_on: Vec::new(),
            meta_version: 0,
        };
        index.follow_versions(&[remote("v2", &["v1"]), remote("w2", &["w1"]), remote("k2", &["k1"])]);
        let mut got: Vec<String> = Index::load(&lib).pending().map(str::to_owned).collect();
        got.sort();
        assert_eq!(got, ["k2", "v2", "w1"]);
        // Up: done.
        index.set_pending("v2", false);
        assert!(!Index::load(&lib).is_pending("v2"));
        assert_eq!(index.find("v2").map(|(p, _)| p), Some(lib.join("a.mp4")));
        let _ = std::fs::remove_dir_all(&lib);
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
