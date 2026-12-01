//! RTMP and RTMPS, the sending side: what a stream goes to Twitch, YouTube,
//! Kick or a server of your own over (`stream.rs` says what's sent).
//!
//! It's sent as OBS sends it: messages cut into chunks of 4,096 bytes (the
//! server's told so first), each message in one write, and over RTMPS
//! sealed in as few TLS records as fit (rustls, with Mozilla's roots, as the
//! updater reaches GitHub). ffmpeg, which sent streams before, keeps the
//! 128-byte chunks a server leaves it (YouTube's does) and writes each on
//! its own: a core's worth of system calls at 40 Mb/s, and over RTMPS a TLS
//! record for every chunk and every chunk marker, a third more upload
//! (issue #95).
//!
//! What the server says is looked at between messages, without waiting:
//! its pings are answered and its window acknowledged (with the next
//! message), and an error or a close ends the stream, in its words.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection};

/// The size messages are cut into, once the server's told: OBS's.
const CHUNK: usize = 4096;
/// A handshake packet's size (C1, C2, S1, S2).
const HANDSHAKE: usize = 1536;
/// How long connecting may take, and each answer while setting up.
const ANSWER: Duration = Duration::from_secs(10);
/// A write that gets nowhere this long: the connection's gone.
const STALLED: Duration = Duration::from_secs(15);
/// How often what the server says is looked at while streaming.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// What publishes, as the server's told: an encoder, as OBS says it.
const FLASH_VER: &str = "FMLE/3.0 (compatible; HasteClip)";

// Message types.
const SET_CHUNK_SIZE: u8 = 1;
const ABORT: u8 = 2;
const ACKNOWLEDGEMENT: u8 = 3;
const USER_CONTROL: u8 = 4;
const WINDOW_ACK_SIZE: u8 = 5;
const AUDIO: u8 = 8;
const VIDEO: u8 = 9;
const COMMAND_AMF3: u8 = 17;
const DATA: u8 = 18;
const COMMAND: u8 = 20;

// Chunk streams, as ffmpeg has them: control, commands, sound (and the
// stream's description), pictures, and publish.
const CONTROL_CS: u8 = 2;
const COMMAND_CS: u8 = 3;
const AUDIO_CS: u8 = 4;
const VIDEO_CS: u8 = 6;
const PUBLISH_CS: u8 = 8;

// ---------------------------------------------------------------------------
// Addresses
// ---------------------------------------------------------------------------

/// Where a stream goes, from its address: `rtmp[s]://host[:port]/app/name`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Address {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// The application on the server: "live2", "app".
    pub app: String,
    /// What's published: the stream key, mostly. Never said.
    pub name: String,
}

/// Its server and app, never its name (the key).
impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Address").field("tls", &self.tls).field("host", &self.host).field("port", &self.port).field("app", &self.app).finish_non_exhaustive()
    }
}

impl Address {
    pub fn parse(url: &str) -> Result<Self, String> {
        let url = url.trim();
        let scheme = url.find("://").map(|i| url[..i].to_ascii_lowercase());
        let tls = match scheme.as_deref() {
            Some("rtmps") => true,
            Some("rtmp") => false,
            _ => return Err("the address doesn't start with rtmp:// or rtmps://".into()),
        };
        let rest = &url[url.find("://").map_or(0, |i| i + 3)..];
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        // A name and password before the host aren't used (nor ever said).
        let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        let (host, port) = split_host(authority)?;
        if host.is_empty() {
            return Err("the address has no server".into());
        }
        let (app, name) = split_path(path);
        Ok(Self { tls, host, port: port.unwrap_or(if tls { 443 } else { 1935 }), app, name })
    }

    /// Its server and port, to say what went wrong: never its key.
    pub fn server(&self) -> String {
        format!("{}:{}", self.host_in_url(), self.port)
    }

    fn host_in_url(&self) -> String {
        if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() }
    }

    /// The application's address (`tcUrl`), its port in, as ffmpeg sent it.
    fn tc_url(&self) -> String {
        format!("{}://{}:{}/{}", if self.tls { "rtmps" } else { "rtmp" }, self.host_in_url(), self.port, self.app)
    }
}

/// `host`, `host:port` or `[v6 address]:port`.
fn split_host(a: &str) -> Result<(String, Option<u16>), String> {
    let port = |p: &str| p.parse::<u16>().map_err(|_| "the address's port isn't a number".to_string());
    if let Some(rest) = a.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or("the address's server isn't complete")?;
        return match after.strip_prefix(':') {
            Some(p) => Ok((host.to_owned(), Some(port(p)?))),
            None if after.is_empty() => Ok((host.to_owned(), None)),
            None => Err("the address's server isn't complete".into()),
        };
    }
    match a.rsplit_once(':') {
        Some((host, p)) => Ok((host.to_owned(), Some(port(p)?))),
        None => Ok((a.to_owned(), None)),
    }
}

/// The app and the name in an address's path, split as ffmpeg splits them
/// (servers set up for it work the same): the app is the first part, or
/// the first two when there are three or more ("app/instance/key"), unless
/// the second has a ':' in it.
fn split_path(path: &str) -> (String, String) {
    match path.split_once('/') {
        None => (path.to_owned(), String::new()),
        Some((first, rest)) => match rest.find('/') {
            Some(slash) if !rest[..slash].contains(':') => (format!("{first}/{}", &rest[..slash]), rest[slash + 1..].to_owned()),
            _ => (first.to_owned(), rest.to_owned()),
        },
    }
}

// ---------------------------------------------------------------------------
// The connection
// ---------------------------------------------------------------------------

/// The TLS RTMPS goes over: rustls with ring and Mozilla's roots, as the
/// updater's (ureq's). Made once.
fn tls_config() -> Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            #[allow(unused_mut)]
            let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            #[cfg(test)]
            tests::trust_test_ca(&mut roots);
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("ring has TLS 1.2 and 1.3");
            Arc::new(config.with_root_certificates(roots).with_no_client_auth())
        })
        .clone()
}

/// What messages go over: TCP, sealed with TLS for RTMPS.
struct Wire {
    tcp: TcpStream,
    tls: Option<Box<ClientConnection>>,
    /// The socket's not waiting (what's come is being looked at).
    nonblocking: bool,
}

impl Wire {
    fn open(addr: &Address) -> Result<Self, String> {
        let server = addr.server();
        let found: Vec<SocketAddr> = (addr.host.as_str(), addr.port).to_socket_addrs().map_err(|_| format!("couldn't find {}", addr.host))?.collect();
        let mut failed = None;
        let mut tcp = None;
        for a in &found {
            match TcpStream::connect_timeout(a, ANSWER) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => failed = Some(e),
            }
        }
        let tcp = tcp.ok_or_else(|| match failed {
            Some(e) if e.kind() == ErrorKind::ConnectionRefused => format!("{server} refused the connection"),
            Some(e) if is_timeout(&e) => format!("{server} didn't answer"),
            Some(e) => format!("couldn't connect to {server} ({e})"),
            None => format!("couldn't find {}", addr.host),
        })?;
        // Each write is a whole message: sent as it's written.
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(ANSWER));
        let _ = tcp.set_write_timeout(Some(STALLED));
        let mut wire = Self { tcp, tls: None, nonblocking: false };
        if addr.tls {
            let name = ServerName::try_from(addr.host.clone()).map_err(|_| format!("{} can't be checked for a secure connection", addr.host))?;
            let mut c = ClientConnection::new(tls_config(), name).map_err(|e| format!("couldn't start a secure connection to {server} ({e})"))?;
            while c.is_handshaking() {
                c.complete_io(&mut wire.tcp).map_err(|e| match e.kind() {
                    _ if is_timeout(&e) => format!("{server} didn't answer"),
                    ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => format!("{server} closed the connection before it was secure"),
                    _ => format!("couldn't make a secure connection to {server} ({e})"),
                })?;
            }
            wire.tls = Some(Box::new(c));
        }
        Ok(wire)
    }

    fn set_nonblocking(&mut self, on: bool) -> io::Result<()> {
        if self.nonblocking != on {
            self.tcp.set_nonblocking(on)?;
            self.nonblocking = on;
        }
        Ok(())
    }

    /// Write all of `buf`, waiting while the connection takes it (up to
    /// [`STALLED`] without progress).
    fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        self.set_nonblocking(false)?;
        let Some(c) = &mut self.tls else { return self.tcp.write_all(buf) };
        while !buf.is_empty() {
            let n = c.writer().write(buf)?;
            buf = &buf[n..];
            if n == 0 && !c.wants_write() {
                return Err(ErrorKind::WriteZero.into());
            }
            // What's sealed goes out before more is taken: rustls keeps
            // only so much.
            while c.wants_write() {
                c.write_tls(&mut self.tcp)?;
            }
        }
        Ok(())
    }

    /// Some of what the server's sent, into `buf`. `wait`: up to the read
    /// timeout for some to come; else WouldBlock when none has.
    fn read(&mut self, buf: &mut [u8], wait: bool) -> io::Result<usize> {
        self.set_nonblocking(!wait)?;
        let closed = || io::Error::new(ErrorKind::UnexpectedEof, "the connection closed");
        let Some(c) = &mut self.tls else {
            return match self.tcp.read(buf) {
                Ok(0) => Err(closed()),
                r => r,
            };
        };
        loop {
            match c.reader().read(buf) {
                Ok(0) => return Err(closed()),
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            if c.read_tls(&mut self.tcp)? == 0 {
                return Err(closed());
            }
            c.process_new_packets().map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
        }
    }

    /// The end: TLS's close said, what's left of the server's read for a
    /// moment (so nothing it hasn't read is cut off), then closed.
    fn close(&mut self) {
        let _ = self.set_nonblocking(false);
        let _ = self.tcp.set_write_timeout(Some(Duration::from_secs(1)));
        if let Some(c) = &mut self.tls {
            c.send_close_notify();
            while c.wants_write() {
                if c.write_tls(&mut self.tcp).is_err() {
                    break;
                }
            }
        }
        let _ = self.tcp.shutdown(Shutdown::Write);
        let _ = self.tcp.set_read_timeout(Some(Duration::from_millis(500)));
        let mut sink = [0u8; 4096];
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until && matches!(self.tcp.read(&mut sink), Ok(n) if n > 0) {}
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
}

/// What went wrong reading from `server`, in a few words.
fn read_problem(server: &str, e: &io::Error) -> String {
    match e.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => format!("{server} closed the connection"),
        ErrorKind::InvalidData => format!("the secure connection to {server} failed ({e})"),
        _ => format!("lost the connection to {server} ({e})"),
    }
}

/// What went wrong writing to `server`, in a few words.
pub(crate) fn write_problem(server: &str, e: &io::Error) -> String {
    if is_timeout(e) { format!("{server} stopped taking the stream") } else { read_problem(server, e) }
}

// ---------------------------------------------------------------------------
// Chunks
// ---------------------------------------------------------------------------

/// A message as chunks: a full header (type 0) first, then the body in
/// pieces of `chunk` bytes, each after the first marked as the message's
/// continuation (type 3). Times from 16,777,215 ms (4 h 40 min) on go in
/// the extended field, after every chunk's header, as ffmpeg and OBS read
/// them.
fn message(out: &mut Vec<u8>, cs: u8, typ: u8, stream: u32, ms: u32, body: &[u8], chunk: usize) {
    let extended = ms >= 0xFF_FFFF;
    out.reserve(body.len() + 16 + body.len() / chunk * 5);
    out.push(cs);
    out.extend_from_slice(&(if extended { 0xFF_FFFF } else { ms }).to_be_bytes()[1..]);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    out.push(typ);
    out.extend_from_slice(&stream.to_le_bytes());
    if extended {
        out.extend_from_slice(&ms.to_be_bytes());
    }
    for (i, part) in body.chunks(chunk).enumerate() {
        if i > 0 {
            out.push(0xC0 | cs);
            if extended {
                out.extend_from_slice(&ms.to_be_bytes());
            }
        }
        out.extend_from_slice(part);
    }
}

/// A whole message, from its chunks.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Message {
    pub typ: u8,
    pub stream: u32,
    pub body: Vec<u8>,
}

/// Messages put back together from chunks as they come, however they're
/// cut: each chunk stream remembers its last header, as the other side
/// leaves out what's the same.
pub(crate) struct Reader {
    buf: Vec<u8>,
    /// The size the other side cuts its messages into (it says when it
    /// changes).
    chunk: usize,
    open: HashMap<u32, Partial>,
}

#[derive(Default)]
struct Partial {
    len: usize,
    typ: u8,
    stream: u32,
    /// Its header had an extended time: so do its continuations.
    extended: bool,
    body: Vec<u8>,
}

impl Reader {
    pub fn new() -> Self {
        Self { buf: Vec::new(), chunk: 128, open: HashMap::new() }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, once its last chunk has come.
    pub fn next(&mut self) -> Result<Option<Message>, &'static str> {
        loop {
            let Some((used, done)) = self.chunk_at()? else { return Ok(None) };
            self.buf.drain(..used);
            let Some(m) = done else { continue };
            let word = || m.body.get(..4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            match m.typ {
                SET_CHUNK_SIZE => {
                    let size = word().ok_or("a chunk size without a size")? & 0x7FFF_FFFF;
                    if size == 0 {
                        return Err("a chunk size of 0");
                    }
                    self.chunk = (size as usize).min(1 << 24);
                }
                ABORT => {
                    if let Some(cs) = word() {
                        self.open.remove(&cs);
                    }
                }
                _ => {}
            }
            return Ok(Some(m));
        }
    }

    /// The chunk at the start of what's come, if it's all there: how many
    /// bytes it took, and the message it completed.
    fn chunk_at(&mut self) -> Result<Option<(usize, Option<Message>)>, &'static str> {
        let b = &self.buf;
        let Some(&first) = b.first() else { return Ok(None) };
        let fmt = first >> 6;
        let (cs, mut at) = match first & 0x3F {
            0 => match b.get(1) {
                Some(&x) => (64 + x as u32, 2),
                None => return Ok(None),
            },
            1 => match b.get(1..3) {
                Some(x) => (64 + x[0] as u32 + 256 * x[1] as u32, 3),
                None => return Ok(None),
            },
            n => (n as u32, 1),
        };
        let header = [11, 7, 3, 0][fmt as usize];
        let Some(h) = b.get(at..at + header) else { return Ok(None) };
        at += header;
        let (mut len, mut typ, mut stream, mut extended, had) = self.open.get(&cs).map_or((0, 0, 0, false, None), |p| (p.len, p.typ, p.stream, p.extended, Some(p.body.len())));
        if fmt == 3 && had.is_none() {
            return Err("a chunk continuing nothing");
        }
        if fmt <= 2 {
            extended = h[..3] == [0xFF, 0xFF, 0xFF];
            if fmt <= 1 {
                len = u32::from_be_bytes([0, h[3], h[4], h[5]]) as usize;
                typ = h[6];
            }
            if fmt == 0 {
                stream = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
            }
        }
        if extended {
            at += 4;
        }
        // A new header starts a new message; a continuation adds to the one
        // open (or starts the next, the same as the last: a whole message's
        // been handed on, its body with it).
        let have = if fmt == 3 { had.unwrap_or(0) } else { 0 };
        let take = self.chunk.min(len.saturating_sub(have));
        let Some(data) = b.get(at..at + take) else { return Ok(None) };
        at += take;
        let p = self.open.entry(cs).or_default();
        if fmt < 3 {
            p.body.clear();
        }
        (p.len, p.typ, p.stream, p.extended) = (len, typ, stream, extended);
        p.body.extend_from_slice(data);
        if p.body.len() < len {
            return Ok(Some((at, None)));
        }
        let body = std::mem::take(&mut p.body);
        Ok(Some((at, Some(Message { typ, stream, body }))))
    }
}

// ---------------------------------------------------------------------------
// AMF0: what commands are made of
// ---------------------------------------------------------------------------

/// An AMF0 value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Amf {
    Number(f64),
    Bool(bool),
    Str(String),
    /// An object, or an ECMA array (as `onMetaData`'s is): its fields.
    Object(Vec<(String, Amf)>),
    Null,
    /// Anything else (undefined, an array, a date): read past, not kept.
    Other,
}

/// `v` written out (an object as an object).
pub(crate) fn put(b: &mut Vec<u8>, v: &Amf) {
    match v {
        Amf::Number(n) => {
            b.push(0x00);
            b.extend_from_slice(&n.to_be_bytes());
        }
        Amf::Bool(on) => b.extend_from_slice(&[0x01, *on as u8]),
        Amf::Str(s) if s.len() > 0xFFFF => {
            b.push(0x0C);
            b.extend_from_slice(&(s.len() as u32).to_be_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        Amf::Str(s) => {
            b.push(0x02);
            put_key(b, s);
        }
        Amf::Object(fields) => {
            b.push(0x03);
            put_fields(b, fields.iter().map(|(k, v)| (k.as_str(), v)));
        }
        Amf::Null => b.push(0x05),
        Amf::Other => b.push(0x06),
    }
}

/// An ECMA array of `fields`: how `onMetaData` is written.
pub(crate) fn put_ecma(b: &mut Vec<u8>, fields: &[(&str, Amf)]) {
    b.push(0x08);
    b.extend_from_slice(&(fields.len() as u32).to_be_bytes());
    put_fields(b, fields.iter().map(|(k, v)| (*k, v)));
}

fn put_key(b: &mut Vec<u8>, s: &str) {
    let s = &s.as_bytes()[..s.len().min(0xFFFF)];
    b.extend_from_slice(&(s.len() as u16).to_be_bytes());
    b.extend_from_slice(s);
}

fn put_fields<'a>(b: &mut Vec<u8>, fields: impl Iterator<Item = (&'a str, &'a Amf)>) {
    for (k, v) in fields {
        put_key(b, k);
        put(b, v);
    }
    b.extend_from_slice(&[0, 0, 9]);
}

/// The values in `body`, up to the first that can't be read.
fn amf_all(mut body: &[u8]) -> Vec<Amf> {
    let mut out = Vec::new();
    while !body.is_empty() {
        match amf_read(&mut body, 0) {
            Some(v) => out.push(v),
            None => break,
        }
    }
    out
}

fn amf_read(b: &mut &[u8], depth: u8) -> Option<Amf> {
    if depth > 16 {
        return None;
    }
    let (&kind, rest) = b.split_first()?;
    *b = rest;
    Some(match kind {
        0x00 => Amf::Number(f64::from_be_bytes(take(b, 8)?.try_into().ok()?)),
        0x01 => Amf::Bool(take(b, 1)?[0] != 0),
        0x02 => Amf::Str(amf_str(b, 2)?),
        0x0C => Amf::Str(amf_str(b, 4)?),
        0x03 => Amf::Object(amf_fields(b, depth)?),
        0x08 => {
            take(b, 4)?;
            Amf::Object(amf_fields(b, depth)?)
        }
        0x05 => Amf::Null,
        0x06 => Amf::Other,
        0x0A => {
            let n = u32::from_be_bytes(take(b, 4)?.try_into().ok()?);
            for _ in 0..n {
                amf_read(b, depth + 1)?;
            }
            Amf::Other
        }
        0x0B => {
            take(b, 10)?;
            Amf::Other
        }
        _ => return None,
    })
}

fn amf_fields(b: &mut &[u8], depth: u8) -> Option<Vec<(String, Amf)>> {
    let mut out = Vec::new();
    loop {
        let key = amf_str(b, 2)?;
        if key.is_empty() && b.first() == Some(&0x09) {
            *b = &b[1..];
            return Some(out);
        }
        out.push((key, amf_read(b, depth + 1)?));
    }
}

fn amf_str(b: &mut &[u8], len_bytes: usize) -> Option<String> {
    let len = take(b, len_bytes)?.iter().fold(0usize, |n, &x| n << 8 | x as usize);
    Some(String::from_utf8_lossy(take(b, len)?).into_owned())
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    if b.len() < n {
        return None;
    }
    let (x, rest) = b.split_at(n);
    *b = rest;
    Some(x)
}

/// A command the server sent: its name, transaction, and what came with
/// it.
#[derive(Debug)]
struct Said {
    name: String,
    txn: f64,
    args: Vec<Amf>,
}

impl Said {
    /// A field of the status object that came with it: "code", "level",
    /// "description".
    fn field(&self, key: &str) -> Option<&str> {
        self.args.iter().find_map(|a| match a {
            Amf::Object(fields) => fields.iter().find(|(k, _)| k == key).and_then(|(_, v)| match v {
                Amf::Str(s) => Some(s.as_str()),
                _ => None,
            }),
            _ => None,
        })
    }

    /// What it said, in its words: its description, else its code.
    fn words(&self) -> String {
        match (self.field("description").filter(|d| !d.trim().is_empty()), self.field("code")) {
            (Some(d), Some(c)) if !d.contains(c) => format!("{} ({c})", d.trim()),
            (Some(d), _) => d.trim().to_owned(),
            (None, Some(c)) => c.to_owned(),
            (None, None) => "no reason given".into(),
        }
    }
}

// ---------------------------------------------------------------------------
// Publishing
// ---------------------------------------------------------------------------

/// What a stream's message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Audio,
    Video,
    /// The stream's description (`@setDataFrame` `onMetaData`).
    Data,
}

/// A stream being published: connected, and the server's said it's
/// taking it.
pub(crate) struct Publisher {
    wire: Wire,
    from: Reader,
    /// Its server, to say what went wrong.
    server: String,
    /// What's published (the key): in commands only, never said.
    name: String,
    /// The published stream's id, the server's.
    stream: u32,
    /// The next command's transaction number.
    txn: f64,
    /// The size what's sent is cut into: 128 until the server's told ours.
    chunk: usize,
    /// The server's acknowledgement window, and what's come from it.
    window: u64,
    received: u64,
    acked: u64,
    /// Answers waiting to go with the next message: pongs, acknowledgements.
    replies: Vec<u8>,
    /// The next message's bytes, made here (kept, not made anew each time).
    out: Vec<u8>,
    looked: Instant,
}

impl Publisher {
    /// Connect to `addr` and start publishing: done once the server says
    /// it's taking the stream. Err says what went wrong (never the key).
    pub fn connect(addr: &Address) -> Result<Self, String> {
        let wire = Wire::open(addr)?;
        let server = addr.server();
        let mut p = Self {
            wire,
            from: Reader::new(),
            server: server.clone(),
            name: addr.name.clone(),
            stream: 0,
            txn: 1.0,
            chunk: 128,
            window: 0,
            received: 0,
            acked: 0,
            replies: Vec::new(),
            out: Vec::new(),
            looked: Instant::now(),
        };
        p.handshake()?;
        let fail = |e: io::Error| write_problem(&server, &e);
        // Our chunk size first: everything after goes in big chunks.
        p.write(CONTROL_CS, SET_CHUNK_SIZE, 0, 0, &(CHUNK as u32).to_be_bytes()).map_err(fail)?;
        p.chunk = CHUNK;
        let app = Amf::Object(vec![
            ("app".into(), Amf::Str(addr.app.clone())),
            ("type".into(), Amf::Str("nonprivate".into())),
            ("flashVer".into(), Amf::Str(FLASH_VER.into())),
            ("tcUrl".into(), Amf::Str(addr.tc_url())),
        ]);
        let connect = p.command(0, COMMAND_CS, "connect", &[app]).map_err(fail)?;
        p.answer(|s| match s.name.as_str() {
            "_result" if s.txn == connect => Some(Ok(())),
            "_error" if s.txn == connect => Some(Err(format!("{server} turned the connection down: {}", s.words()))),
            _ => None,
        })?;
        let name = Amf::Str(p.name.clone());
        p.command(0, COMMAND_CS, "releaseStream", &[Amf::Null, name.clone()]).map_err(fail)?;
        p.command(0, COMMAND_CS, "FCPublish", &[Amf::Null, name.clone()]).map_err(fail)?;
        let create = p.command(0, COMMAND_CS, "createStream", &[Amf::Null]).map_err(fail)?;
        p.stream = p.answer(|s| match s.name.as_str() {
            "_result" if s.txn == create => Some(
                s.args.iter().find_map(|a| if let Amf::Number(n) = a { Some(*n as u32) } else { None }).ok_or_else(|| format!("{server} gave no stream to publish to")),
            ),
            "_error" if s.txn == create => Some(Err(format!("{server} wouldn't make a stream: {}", s.words()))),
            _ => None,
        })?;
        let publish = p.command(p.stream, PUBLISH_CS, "publish", &[Amf::Null, name, Amf::Str("live".into())]).map_err(fail)?;
        p.answer(|s| match s.name.as_str() {
            "onStatus" if s.field("code") == Some("NetStream.Publish.Start") => Some(Ok(())),
            "onStatus" if s.field("level") == Some("error") => Some(Err(format!("{server} turned the stream down: {}", s.words()))),
            "_error" if s.txn == publish => Some(Err(format!("{server} turned the stream down: {}", s.words()))),
            "close" => Some(Err(format!("{server} closed the stream"))),
            _ => None,
        })?;
        Ok(p)
    }

    /// Its server, to say what went wrong: never its key.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// A message of the stream at `ms`: `body` as FLV has it (a tag's
    /// body), written at once.
    pub fn send(&mut self, kind: Kind, ms: u32, body: &[u8]) -> io::Result<()> {
        if body.len() > 0xFF_FFFF {
            return Err(io::Error::new(ErrorKind::InvalidInput, "a message over 16 MB"));
        }
        let (cs, typ) = match kind {
            Kind::Audio => (AUDIO_CS, AUDIO),
            Kind::Video => (VIDEO_CS, VIDEO),
            Kind::Data => (AUDIO_CS, DATA),
        };
        self.write(cs, typ, self.stream, ms, body)
    }

    /// What the server's said meanwhile, looked at now and then, without
    /// waiting: its pings answered and its window acknowledged (with the
    /// next message). Err, in its words, once it's ended the stream.
    pub fn look(&mut self) -> Result<(), String> {
        if self.looked.elapsed() < LOOK_EVERY {
            return Ok(());
        }
        self.looked = Instant::now();
        let mut buf = [0u8; 8192];
        loop {
            match self.wire.read(&mut buf, false) {
                Ok(n) => self.took(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(read_problem(&self.server, &e)),
            }
        }
        while let Some(m) = self.next_message()? {
            if let Some(s) = self.handle(&m) {
                let error = s.name == "onStatus" && (s.field("level") == Some("error") || s.field("code").is_some_and(|c| c.contains("Unpublish")));
                if error {
                    return Err(format!("{} ended the stream: {}", self.server, s.words()));
                }
                if s.name == "close" {
                    return Err(format!("{} closed the stream", self.server));
                }
            }
        }
        Ok(())
    }

    /// The stream's over: the server's told (FCUnpublish and deleteStream,
    /// as ffmpeg ended a stream), then the connection's closed.
    pub fn finish(mut self) {
        let _ = self.wire.tcp.set_write_timeout(Some(Duration::from_secs(1)));
        let name = Amf::Str(self.name.clone());
        let _ = self.command(0, COMMAND_CS, "FCUnpublish", &[Amf::Null, name]);
        let _ = self.command(0, COMMAND_CS, "deleteStream", &[Amf::Null, Amf::Number(self.stream as f64)]);
        self.wire.close();
    }

    /// The handshake, the simple one (C1's second four bytes zero), as OBS
    /// makes it: C0 and C1, S0 and S1, C2 (S1 back), S2.
    fn handshake(&mut self) -> Result<(), String> {
        let mut c = vec![0u8; 1 + HANDSHAKE];
        c[0] = 3;
        fill_random(&mut c[9..]);
        self.wire.write_all(&c).map_err(|e| write_problem(&self.server, &e))?;
        let s = self.read_exact(1 + HANDSHAKE)?;
        if s[0] != 3 {
            return Err(format!("{} isn't an RTMP server", self.server));
        }
        self.wire.write_all(&s[1..]).map_err(|e| write_problem(&self.server, &e))?;
        self.read_exact(HANDSHAKE)?;
        Ok(())
    }

    /// `n` bytes from the server (the handshake's): what comes after them is
    /// kept for the messages.
    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, String> {
        let until = Instant::now() + ANSWER;
        let mut got = std::mem::take(&mut self.from.buf);
        let mut buf = [0u8; 8192];
        while got.len() < n {
            self.wait_until(until)?;
            match self.wire.read(&mut buf, true) {
                Ok(k) => got.extend_from_slice(&buf[..k]),
                Err(e) if is_timeout(&e) => {}
                Err(e) => return Err(read_problem(&self.server, &e)),
            }
        }
        self.from.buf = got.split_off(n);
        Ok(got)
    }

    /// Wait for what the server sends until `done` has what's waited for
    /// (it says Some), handling the rest (its pings answered), up to
    /// [`ANSWER`].
    fn answer<T>(&mut self, mut done: impl FnMut(&Said) -> Option<Result<T, String>>) -> Result<T, String> {
        let until = Instant::now() + ANSWER;
        let mut buf = [0u8; 8192];
        loop {
            while let Some(m) = self.next_message()? {
                if let Some(said) = self.handle(&m)
                    && let Some(r) = done(&said)
                {
                    return r;
                }
            }
            if !self.replies.is_empty() {
                let replies = std::mem::take(&mut self.replies);
                self.wire.write_all(&replies).map_err(|e| write_problem(&self.server, &e))?;
            }
            self.wait_until(until)?;
            match self.wire.read(&mut buf, true) {
                Ok(n) => self.took(&buf[..n]),
                Err(e) if is_timeout(&e) => {}
                Err(e) => return Err(read_problem(&self.server, &e)),
            }
        }
    }

    /// A read waits no longer than `until`; Err once it's passed.
    fn wait_until(&mut self, until: Instant) -> Result<(), String> {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("{} stopped answering", self.server));
        }
        let _ = self.wire.tcp.set_read_timeout(Some(left.max(Duration::from_millis(1))));
        Ok(())
    }

    fn next_message(&mut self) -> Result<Option<Message>, String> {
        self.from.next().map_err(|e| format!("{} sent what isn't RTMP ({e})", self.server))
    }

    /// Bytes from the server, counted: once its window's worth has come,
    /// it's acknowledged.
    fn took(&mut self, bytes: &[u8]) {
        self.received += bytes.len() as u64;
        self.from.feed(bytes);
        if self.window > 0 && self.received - self.acked >= self.window {
            self.acked = self.received;
            message(&mut self.replies, CONTROL_CS, ACKNOWLEDGEMENT, 0, 0, &(self.received as u32).to_be_bytes(), self.chunk);
        }
    }

    /// A message from the server: its window kept, its pings answered, and
    /// a command handed back.
    fn handle(&mut self, m: &Message) -> Option<Said> {
        match m.typ {
            WINDOW_ACK_SIZE if m.body.len() >= 4 => {
                self.window = u32::from_be_bytes([m.body[0], m.body[1], m.body[2], m.body[3]]) as u64;
                None
            }
            // A ping: answered with its time.
            USER_CONTROL if m.body.len() >= 6 && m.body[..2] == [0, 6] => {
                let pong = [0, 7, m.body[2], m.body[3], m.body[4], m.body[5]];
                message(&mut self.replies, CONTROL_CS, USER_CONTROL, 0, 0, &pong, self.chunk);
                None
            }
            COMMAND | COMMAND_AMF3 => {
                let body = if m.typ == COMMAND_AMF3 { m.body.get(1..)? } else { &m.body[..] };
                let mut values = amf_all(body).into_iter();
                let Some(Amf::Str(name)) = values.next() else { return None };
                let txn = match values.next() {
                    Some(Amf::Number(n)) => n,
                    _ => 0.0,
                };
                Some(Said { name, txn, args: values.collect() })
            }
            _ => None,
        }
    }

    /// A command on chunk stream `cs` of message stream `stream`: its
    /// transaction number.
    fn command(&mut self, stream: u32, cs: u8, name: &str, args: &[Amf]) -> io::Result<f64> {
        let txn = self.txn;
        self.txn += 1.0;
        let mut body = Vec::with_capacity(96);
        put(&mut body, &Amf::Str(name.into()));
        put(&mut body, &Amf::Number(txn));
        for a in args {
            put(&mut body, a);
        }
        self.write(cs, COMMAND, stream, 0, &body)?;
        Ok(txn)
    }

    /// One message, written at once, the answers waiting before it.
    fn write(&mut self, cs: u8, typ: u8, stream: u32, ms: u32, body: &[u8]) -> io::Result<()> {
        let mut out = std::mem::take(&mut self.out);
        out.clear();
        out.append(&mut self.replies);
        message(&mut out, cs, typ, stream, ms, body, self.chunk);
        let written = self.wire.write_all(&out);
        self.out = out;
        written
    }
}

/// Bytes no one need guess (the handshake's): std's random hasher keys,
/// stretched with xorshift.
fn fill_random(b: &mut [u8]) {
    use std::hash::{BuildHasher, Hasher};
    let mut x = std::collections::hash_map::RandomState::new().build_hasher().finish() | 1;
    for part in b.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        part.copy_from_slice(&x.to_le_bytes()[..part.len()]);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    /// A CA of the tests' own, trusted in test builds only, and a
    /// certificate it made for localhost and 127.0.0.1 (both good for a
    /// hundred years): what [`tls_front`] shows.
    const TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBfjCCASSgAwIBAgIUBNlAjx0ZpoIAvclq//EGV+hr41EwCgYIKoZIzj0EAwIw
HDEaMBgGA1UEAwwRSGFzdGVDbGlwIHRlc3QgQ0EwIBcNMjYxMjAxMTg0NjIxWhgP
MjEyNjExMDcxODQ2MjFaMBwxGjAYBgNVBAMMEUhhc3RlQ2xpcCB0ZXN0IENBMFkw
EwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEL5sr8cFx7z41QY//KfSHia+xR9Ky1Nu0
VHrrDjNKcfIjntck8KYx3m246+ub0R6mPZ7CHOlo/ucMDhEeapgJsaNCMEAwDwYD
VR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwHQYDVR0OBBYEFEuhcZ1A/deb
DrtbJ3lIjJsFiIVWMAoGCCqGSM49BAMCA0gAMEUCIQC0GlUWNzU3tVUvaQCaxXAZ
849Ku8IY0vbfKjDNep+ycgIgHeTzjwqZjkZKmTPyhJwk2aCYl+N+J8/Kd9slcAAr
6oA=
-----END CERTIFICATE-----
";
    const TEST_CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBxTCCAWqgAwIBAgIUSH32Mu9J6oxewKpVFxC3vP/GA5MwCgYIKoZIzj0EAwIw
HDEaMBgGA1UEAwwRSGFzdGVDbGlwIHRlc3QgQ0EwIBcNMjYxMjAxMTg0NjIxWhgP
MjEyNjExMDcxODQ2MjFaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49
AgEGCCqGSM49AwEHA0IABMLiziMBNM55w9gc1Luiqxc68CmmsY8DnDRtxegPpZxt
acPvX3SM+ySZ47c+83P3dHSlotwVLDA+ChhVwoFq4HejgY8wgYwwCQYDVR0TBAIw
ADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMw
EYIJbG9jYWxob3N0hwR/AAABMB0GA1UdDgQWBBRkeZ7EeVaRVsG/nHbIyfuaKmnP
tDAfBgNVHSMEGDAWgBRLoXGdQP3Xmw67Wyd5SIybBYiFVjAKBggqhkjOPQQDAgNJ
ADBGAiEAoVmxnAikvWnQxLkjPIXHAc5suwnHYU1VQsQkqGhyPXkCIQCHu6DEBhMH
HZwkS/QdRS8frGFZKsMrRjb8YzODtQ8zhQ==
-----END CERTIFICATE-----
";
    const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgqPJet0trhMV8XqEy
ezrXzlIKxAsMOnyhnJmxi2872iahRANCAATC4s4jATTOecPYHNS7oqsXOvApprGP
A5w0bcXoD6WcbWnD7190jPskmeO3PvNz93R0paLcFSwwPgoYVcKBauB3
-----END PRIVATE KEY-----
";

    pub(super) fn trust_test_ca(roots: &mut rustls::RootCertStore) {
        use rustls::pki_types::{CertificateDer, pem::PemObject};
        roots.add(CertificateDer::from_pem_slice(TEST_CA.as_bytes()).unwrap()).unwrap();
    }

    /// A TLS front for a plain RTMP server on `port`, as a service's RTMPS
    /// is: one connection, sealed with the test certificate, passed on both
    /// ways. Its port.
    pub(crate) fn tls_front(port: u16) -> u16 {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
        let cert = CertificateDer::from_pem_slice(TEST_CERT.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(TEST_KEY.as_bytes()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = Arc::new(rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert], key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let front = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let Ok((mut tcp, _)) = listener.accept() else { return };
            let mut back = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let mut tls = rustls::ServerConnection::new(config).unwrap();
            tcp.set_nonblocking(true).unwrap();
            back.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
            let mut buf = vec![0u8; 1 << 16];
            'pump: loop {
                let mut busy = false;
                match tls.read_tls(&mut tcp) {
                    Ok(0) => break,
                    Ok(_) => {
                        busy = true;
                        if tls.process_new_packets().is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
                loop {
                    match tls.reader().read(&mut buf) {
                        Ok(0) => break 'pump,
                        Ok(n) => {
                            busy = true;
                            if back.write_all(&buf[..n]).is_err() {
                                break 'pump;
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => break 'pump,
                    }
                }
                match back.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        busy = true;
                        tls.writer().write_all(&buf[..n]).unwrap();
                    }
                    Err(e) if is_timeout(&e) => {}
                    Err(_) => break,
                }
                while tls.wants_write() {
                    match tls.write_tls(&mut tcp) {
                        Ok(_) => busy = true,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(1)),
                        Err(_) => break 'pump,
                    }
                }
                if !busy {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            let _ = back.shutdown(Shutdown::Both);
        });
        front
    }

    #[test]
    fn addresses() {
        let a = Address::parse("rtmps://a.rtmps.youtube.com:443/live2/abcd-efgh-ijkl").unwrap();
        assert_eq!((a.tls, a.host.as_str(), a.port, a.app.as_str(), a.name.as_str()), (true, "a.rtmps.youtube.com", 443, "live2", "abcd-efgh-ijkl"));
        assert_eq!(a.tc_url(), "rtmps://a.rtmps.youtube.com:443/live2");
        assert_eq!(a.server(), "a.rtmps.youtube.com:443");
        let t = Address::parse("rtmp://live.twitch.tv/app/live_123_abc?bandwidthtest=true").unwrap();
        assert_eq!((t.tls, t.port, t.app.as_str(), t.name.as_str()), (false, 1935, "app", "live_123_abc?bandwidthtest=true"));
        assert_eq!(Address::parse("RTMPS://x.global-contribute.live-video.net/app/sk_us-west-2_abc").unwrap().port, 443);
        let i = Address::parse("rtmp://my.server:1940/live/instance/key").unwrap();
        assert_eq!((i.port, i.app.as_str(), i.name.as_str()), (1940, "live/instance", "key"), "an app's instance, as ffmpeg splits it");
        let c = Address::parse("rtmp://my.server/vod/mp4:clips/one.mp4").unwrap();
        assert_eq!((c.app.as_str(), c.name.as_str()), ("vod", "mp4:clips/one.mp4"), "a ':' in the second part keeps it in the name");
        let six = Address::parse("rtmp://[::1]:1936/live/k").unwrap();
        assert_eq!((six.host.as_str(), six.port), ("::1", 1936));
        assert_eq!(six.tc_url(), "rtmp://[::1]:1936/live");
        let auth = Address::parse("rtmp://user:secret@my.server/live/k").unwrap();
        assert_eq!(auth.host, "my.server", "a name and password are left out");
        assert!(!format!("{auth:?}").contains("secret") && !format!("{auth:?}").contains("\"k\""), "{auth:?}");
        assert_eq!(Address::parse("rtmp://my.server/live").unwrap().name, "");
        assert!(Address::parse("http://my.server/live/k").is_err());
        assert!(Address::parse("rtmp:///live/k").is_err());
        assert!(Address::parse("rtmp://my.server:port/live/k").is_err());
    }

    /// A message as chunks: its header once, then the body cut at the
    /// chunk size with a one-byte marker between pieces.
    #[test]
    fn messages_as_chunks() {
        let body: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        let mut out = Vec::new();
        message(&mut out, VIDEO_CS, VIDEO, 1, 40, &body, CHUNK);
        assert_eq!(&out[..12], &[6, 0, 0, 40, 0, 0x27, 0x10, 9, 1, 0, 0, 0]);
        assert_eq!(out.len(), 12 + 10_000 + 2, "two markers for three pieces");
        assert_eq!(out[12 + 4096], 0xC6);
        assert_eq!(out[12 + 4096 + 1 + 4096], 0xC6);
        let mut r = Reader::new();
        r.chunk = CHUNK;
        r.feed(&out);
        assert_eq!(r.next().unwrap(), Some(Message { typ: VIDEO, stream: 1, body: body.clone() }));
        // Past 4 h 40 min: the time in the extended field, after every
        // header.
        let late = 0x0100_0000;
        let mut out = Vec::new();
        message(&mut out, AUDIO_CS, AUDIO, 1, late, &body[..5000], CHUNK);
        assert_eq!(&out[1..4], &[0xFF, 0xFF, 0xFF]);
        assert_eq!(&out[12..16], &late.to_be_bytes());
        assert_eq!(&out[16 + 4096..16 + 4096 + 5], &[0xC4, 1, 0, 0, 0]);
        let mut r = Reader::new();
        r.chunk = CHUNK;
        r.feed(&out);
        assert_eq!(r.next().unwrap().unwrap().body, &body[..5000]);
    }

    /// The server's messages, however they're cut and whenever they come:
    /// its chunk size changes, headers that leave out what's the same, two
    /// chunk streams interleaved.
    #[test]
    fn messages_put_back_together() {
        let mut bytes = Vec::new();
        message(&mut bytes, CONTROL_CS, SET_CHUNK_SIZE, 0, 0, &60u32.to_be_bytes(), 128);
        let long: Vec<u8> = (0..150u8).collect();
        // A 150-byte command in 60-byte chunks, an acknowledgement on another
        // chunk stream between its pieces.
        bytes.extend_from_slice(&[COMMAND_CS, 0, 0, 0, 0, 0, 150, COMMAND, 0, 0, 0, 0]);
        bytes.extend_from_slice(&long[..60]);
        bytes.extend_from_slice(&[CONTROL_CS, 0, 0, 0, 0, 0, 4, ACKNOWLEDGEMENT, 0, 0, 0, 0, 0, 0, 0, 9]);
        bytes.push(0xC0 | COMMAND_CS);
        bytes.extend_from_slice(&long[60..120]);
        bytes.push(0xC0 | COMMAND_CS);
        bytes.extend_from_slice(&long[120..]);
        // The same again with a type-1 header (no stream id) and a type-3
        // start (all the same as the last).
        bytes.extend_from_slice(&[0x40 | CONTROL_CS, 0, 0, 1, 0, 0, 4, ACKNOWLEDGEMENT, 0, 0, 0, 10]);
        bytes.extend_from_slice(&[0xC0 | CONTROL_CS, 0, 0, 0, 11]);
        let mut r = Reader::new();
        let mut got = Vec::new();
        // A byte at a time: nothing's taken before it's all there.
        for b in &bytes {
            r.feed(&[*b]);
            while let Some(m) = r.next().unwrap() {
                got.push(m);
            }
        }
        assert_eq!(got.len(), 5, "{got:?}");
        assert_eq!(r.chunk, 60);
        assert_eq!(got[1], Message { typ: ACKNOWLEDGEMENT, stream: 0, body: vec![0, 0, 0, 9] });
        assert_eq!(got[2], Message { typ: COMMAND, stream: 0, body: long });
        assert_eq!(got[3].body, [0, 0, 0, 10]);
        assert_eq!(got[4].body, [0, 0, 0, 11]);
        let mut bad = Reader::new();
        bad.feed(&[0xC5, 1, 2, 3]);
        assert!(bad.next().is_err(), "a continuation of nothing");
    }

    #[test]
    fn amf_both_ways() {
        let values = [
            Amf::Str("_result".into()),
            Amf::Number(1.0),
            Amf::Object(vec![("fmsVer".into(), Amf::Str("FMS/3,5,7,7009".into())), ("capabilities".into(), Amf::Number(31.0))]),
            Amf::Object(vec![("level".into(), Amf::Str("status".into())), ("code".into(), Amf::Str("NetConnection.Connect.Success".into())), ("ok".into(), Amf::Bool(true))]),
            Amf::Null,
        ];
        let mut b = Vec::new();
        for v in &values {
            put(&mut b, v);
        }
        assert_eq!(amf_all(&b), values);
        let mut e = Vec::new();
        put_ecma(&mut e, &[("width", Amf::Number(1920.0))]);
        assert_eq!(&e[..5], &[8, 0, 0, 0, 1]);
        assert_eq!(amf_all(&e), [Amf::Object(vec![("width".into(), Amf::Number(1920.0))])]);
        // A strict array and a date are read past; what can't be read ends it.
        assert_eq!(amf_all(&[0x0A, 0, 0, 0, 1, 0x05, 0x05, 0xFF]), [Amf::Other, Amf::Null]);
    }

    /// What a server of the test's own does with each message the
    /// publisher sends: answers into the Vec, false to hang up.
    type Script = Box<dyn FnMut(&Message, &Said, &mut Vec<u8>) -> bool + Send>;

    /// A server of the test's own on a thread: it answers the handshake,
    /// then hands each message to `script`. What it got, once the
    /// publisher's gone.
    fn server(mut script: Script) -> (u16, JoinHandle<Vec<Message>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut c0c1 = vec![0u8; 1 + HANDSHAKE];
            s.read_exact(&mut c0c1).unwrap();
            assert_eq!(c0c1[0], 3);
            assert_eq!(&c0c1[5..9], &[0, 0, 0, 0], "the simple handshake");
            let mut s0s1s2 = vec![3u8];
            s0s1s2.extend_from_slice(&[7u8; HANDSHAKE]);
            s0s1s2.extend_from_slice(&c0c1[1..]);
            s.write_all(&s0s1s2).unwrap();
            let mut c2 = vec![0u8; HANDSHAKE];
            s.read_exact(&mut c2).unwrap();
            assert_eq!(c2, [7u8; HANDSHAKE], "C2 is S1 back");
            let mut r = Reader::new();
            let mut got = Vec::new();
            let mut buf = [0u8; 65536];
            loop {
                let n = match s.read(&mut buf) {
                    Ok(0) | Err(_) => return got,
                    Ok(n) => n,
                };
                r.feed(&buf[..n]);
                while let Some(m) = r.next().unwrap() {
                    let said = if m.typ == COMMAND {
                        let mut v = amf_all(&m.body).into_iter();
                        let name = match v.next() {
                            Some(Amf::Str(s)) => s,
                            _ => String::new(),
                        };
                        let txn = match v.next() {
                            Some(Amf::Number(n)) => n,
                            _ => 0.0,
                        };
                        Said { name, txn, args: v.collect() }
                    } else {
                        Said { name: String::new(), txn: 0.0, args: Vec::new() }
                    };
                    let mut out = Vec::new();
                    let go_on = script(&m, &said, &mut out);
                    got.push(m);
                    if !out.is_empty() {
                        let _ = s.write_all(&out);
                    }
                    if !go_on {
                        return got;
                    }
                }
            }
        });
        (port, thread)
    }

    fn reply(out: &mut Vec<u8>, stream: u32, values: &[Amf]) {
        let mut b = Vec::new();
        for v in values {
            put(&mut b, v);
        }
        message(out, COMMAND_CS, COMMAND, stream, 0, &b, 128);
    }

    fn status(level: &str, code: &str, description: &str) -> Amf {
        Amf::Object(vec![("level".into(), Amf::Str(level.into())), ("code".into(), Amf::Str(code.into())), ("description".into(), Amf::Str(description.into()))])
    }

    /// Answers as YouTube's ingest does (its window and bandwidth after
    /// connect, no chunk size of its own), but publish answered by `publish`.
    fn like_youtube(mut publish: impl FnMut(&Said, &mut Vec<u8>) -> bool + Send + 'static) -> Script {
        Box::new(move |_: &Message, s: &Said, out: &mut Vec<u8>| {
            match s.name.as_str() {
                "connect" => {
                    message(out, CONTROL_CS, WINDOW_ACK_SIZE, 0, 0, &2_500_000u32.to_be_bytes(), 128);
                    message(out, CONTROL_CS, 6, 0, 0, &[0x03, 0x90, 0, 0, 2], 128);
                    reply(out, 0, &[Amf::Str("_result".into()), Amf::Number(s.txn), Amf::Null, status("status", "NetConnection.Connect.Success", "Connection succeeded.")]);
                }
                "createStream" => reply(out, 0, &[Amf::Str("_result".into()), Amf::Number(s.txn), Amf::Null, Amf::Number(1.0)]),
                "publish" => return publish(s, out),
                _ => {}
            }
            true
        })
    }

    /// The whole set-up against a server that answers like YouTube's: our
    /// chunk size first, connect with its app and tcUrl, the stream key in
    /// releaseStream, FCPublish and publish, publish on the stream the
    /// server made; then a ping answered with the next message, and the
    /// end said.
    #[test]
    fn publishes_as_obs_does() {
        let (port, thread) = server(like_youtube(|_, out| {
            reply(out, 1, &[Amf::Str("onStatus".into()), Amf::Number(0.0), Amf::Null, status("status", "NetStream.Publish.Start", "go")]);
            // A ping, now it's live.
            message(out, CONTROL_CS, USER_CONTROL, 0, 0, &[0, 6, 0, 0, 0x30, 0x39], 128);
            true
        }));
        let addr = Address::parse(&format!("rtmp://127.0.0.1:{port}/live2/sk_secret_key")).unwrap();
        let mut p = Publisher::connect(&addr).unwrap();
        assert_eq!(p.stream, 1);
        p.send(Kind::Video, 0, &[0x17, 0, 0, 0, 0, 1, 2, 3]).unwrap();
        // The ping comes back as a pong with the next message.
        thread::sleep(Duration::from_millis(150));
        p.look().unwrap();
        p.send(Kind::Audio, 21, &[0xAF, 1, 9, 9]).unwrap();
        p.finish();
        let got = thread.join().unwrap();
        assert_eq!(got[0], Message { typ: SET_CHUNK_SIZE, stream: 0, body: 4096u32.to_be_bytes().to_vec() });
        let commands: Vec<(String, Vec<Amf>)> = got
            .iter()
            .filter(|m| m.typ == COMMAND)
            .map(|m| {
                let v = amf_all(&m.body);
                let Amf::Str(name) = &v[0] else { panic!() };
                (name.clone(), v[2..].to_vec())
            })
            .collect();
        let names: Vec<&str> = commands.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["connect", "releaseStream", "FCPublish", "createStream", "publish", "FCUnpublish", "deleteStream"]);
        let Amf::Object(info) = &commands[0].1[0] else { panic!() };
        let field = |k: &str| info.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone());
        assert_eq!(field("app"), Some(Amf::Str("live2".into())));
        assert_eq!(field("tcUrl"), Some(Amf::Str(format!("rtmp://127.0.0.1:{port}/live2"))));
        assert_eq!(commands[4].1, [Amf::Null, Amf::Str("sk_secret_key".into()), Amf::Str("live".into())]);
        let publish = got.iter().find(|m| m.typ == COMMAND && amf_all(&m.body)[0] == Amf::Str("publish".into())).unwrap();
        assert_eq!(publish.stream, 1, "published on the stream the server made");
        let media: Vec<&Message> = got.iter().filter(|m| m.typ == VIDEO || m.typ == AUDIO).collect();
        assert_eq!(media.len(), 2);
        assert!(media.iter().all(|m| m.stream == 1));
        let pong = got.iter().find(|m| m.typ == USER_CONTROL).expect("the ping answered");
        assert_eq!(pong.body, [0, 7, 0, 0, 0x30, 0x39]);
    }

    /// A key the server turns down: its words, and nothing else said.
    #[test]
    fn a_key_turned_down_says_why() {
        let (port, thread) = server(like_youtube(|_, out| {
            reply(out, 1, &[Amf::Str("onStatus".into()), Amf::Number(0.0), Amf::Null, status("error", "NetStream.Publish.BadName", "Invalid stream key")]);
            false
        }));
        let addr = Address::parse(&format!("rtmp://127.0.0.1:{port}/live2/sk_secret_key")).unwrap();
        let why = Publisher::connect(&addr).err().unwrap();
        assert_eq!(why, format!("127.0.0.1:{port} turned the stream down: Invalid stream key (NetStream.Publish.BadName)"));
        thread.join().unwrap();
    }

    /// A server that ends the stream while it's going: said in its words.
    #[test]
    fn a_server_ending_the_stream_is_heard() {
        let (port, thread) = server(like_youtube(|_, out| {
            reply(out, 1, &[Amf::Str("onStatus".into()), Amf::Number(0.0), Amf::Null, status("status", "NetStream.Publish.Start", "go")]);
            reply(out, 1, &[Amf::Str("onStatus".into()), Amf::Number(0.0), Amf::Null, status("error", "NetStream.Publish.Failed", "Stream ended by the server")]);
            true
        }));
        let addr = Address::parse(&format!("rtmp://127.0.0.1:{port}/live2/k")).unwrap();
        let mut p = Publisher::connect(&addr).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let why = loop {
            assert!(Instant::now() < deadline, "never heard it");
            thread::sleep(Duration::from_millis(110));
            if let Err(why) = p.look() {
                break why;
            }
        };
        assert!(why.ends_with("ended the stream: Stream ended by the server (NetStream.Publish.Failed)"), "{why}");
        drop(p);
        thread.join().unwrap();
    }

    /// Nothing listening, or a server that never answers: said, in time.
    #[test]
    fn no_server_says_so() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let why = Publisher::connect(&Address::parse(&format!("rtmp://127.0.0.1:{port}/app/k")).unwrap()).err().unwrap();
        assert!(why.contains("refused") || why.contains("didn't answer"), "{why}");
        // RTMPS to a server that doesn't speak TLS: said, and the key isn't.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            }
        });
        let why = Publisher::connect(&Address::parse(&format!("rtmps://127.0.0.1:{port}/app/sk_secret")).unwrap()).err().unwrap();
        assert!(why.contains(&format!("127.0.0.1:{port}")), "{why}");
        assert!(!why.contains("sk_secret"), "{why}");
    }

    /// RTMPS: the server's certificate checked (the tests' own CA is
    /// trusted, in tests only), then the same set-up and stream, sealed.
    #[test]
    fn publishes_over_tls() {
        let (port, thread) = server(like_youtube(|_, out| {
            reply(out, 1, &[Amf::Str("onStatus".into()), Amf::Number(0.0), Amf::Null, status("status", "NetStream.Publish.Start", "go")]);
            true
        }));
        let front = tls_front(port);
        let addr = Address::parse(&format!("rtmps://127.0.0.1:{front}/live2/k")).unwrap();
        let mut p = Publisher::connect(&addr).unwrap();
        let frame = vec![0x27u8; 100_000];
        p.send(Kind::Video, 33, &frame).unwrap();
        p.finish();
        let got = thread.join().unwrap();
        let video = got.iter().find(|m| m.typ == VIDEO).unwrap();
        assert_eq!(video.body, frame);
    }
}
