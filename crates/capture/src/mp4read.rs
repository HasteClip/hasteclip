//! Reading an MP4's index: where each video frame's bytes are, which frames
//! are keyframes, and the decoder's setup (SPS/PPS), so a frame can be handed
//! straight to the decoder without a file reader in between: on Windows,
//! Media Foundation's (whose seek costs ~30 ms of a ~40 ms jump); on macOS
//! AVFoundation's, which can't hand frames to our own decoder at all.
//!
//! Only what H.264 video in a plain (not fragmented) MP4 needs; anything
//! else is an error, and the caller falls back to another way.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::held::Source;

/// One video frame in the file.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    /// Presentation time, in the track's timescale.
    pub pts: i64,
    pub key: bool,
}

/// Codec-specific metadata extracted from an MP4 `stsd` video sample entry.
#[derive(Debug, Clone)]
pub(crate) enum TrackCodec {
    H264 {
        /// Bytes in each NAL unit's length prefix.
        #[cfg_attr(not(windows), allow(dead_code))]
        nal_length: usize,
        #[cfg_attr(not(windows), allow(dead_code))]
        sps: Vec<Vec<u8>>,
        #[cfg_attr(not(windows), allow(dead_code))]
        pps: Vec<Vec<u8>>,
        /// The `avcC` box's body as stored: what a decoder setup takes whole.
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        avcc: Vec<u8>,
    },
    Av1 {
        /// The `av1C` box's body as stored (4-byte header + configOBUs).
        #[cfg_attr(not(any(windows, target_os = "macos", target_os = "linux")), allow(dead_code))]
        av1c: Vec<u8>,
    },
}

#[derive(Debug, Clone)]
pub struct Index {
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
    /// In decode order.
    pub samples: Vec<Sample>,
    pub(crate) codec: TrackCodec,
    /// The colour matrix the file states (ISO 23091-2 numbers: 1 BT.709,
    /// 5/6 BT.601), if it does: in its `colr` box, else in its SPS / sequence header.
    pub matrix: Option<u16>,
}

impl Index {
    /// The video track of `path`.
    pub fn read(path: &Path) -> Result<Self> {
        let mut f = Source::open(path)?;
        let len = f.size()?;
        let moov = find_top(&mut f, len, b"moov")?.context("no moov box (a fragmented or unfinished file?)")?;
        for trak in children(&moov, b"trak") {
            let Some(mdia) = child(trak, b"mdia") else { continue };
            let Some(hdlr) = child(mdia, b"hdlr") else { continue };
            if hdlr.get(8..12) != Some(b"vide") {
                continue;
            }
            return parse_video(mdia);
        }
        bail!("no video track")
    }

    /// Indices (into `samples`) of the keyframes, in decode order.
    pub fn keyframes(&self) -> Vec<usize> {
        self.samples.iter().enumerate().filter(|(_, s)| s.key).map(|(i, _)| i).collect()
    }
}

fn parse_video(mdia: &[u8]) -> Result<Index> {
    let mdhd = child(mdia, b"mdhd").context("no mdhd")?;
    let timescale = if mdhd[0] == 1 { be32(&mdhd[20..]) } else { be32(&mdhd[12..]) };
    let stbl = child(mdia, b"minf").and_then(|m| child(m, b"stbl")).context("no stbl")?;

    // Sample description: avc1/avc3 with avcC, or av01 with av1C.
    let stsd = child(stbl, b"stsd").context("no stsd")?;
    let entry = stsd.get(8..).context("short stsd")?;
    let (kind, body) = boxes(entry).next().context("empty stsd")?;
    ensure!(body.len() >= 78, "short sample entry");
    let (width, height) = (be16(&body[24..]) as u32, be16(&body[26..]) as u32);
    let colr = child(&body[78..], b"colr")
        .filter(|c| c.get(..4) == Some(b"nclx") && c.len() >= 10)
        .map(|c| be16(&c[8..]))
        .filter(|&m| m != 2);

    let (codec, matrix) = if kind == *b"avc1" || kind == *b"avc3" {
        let avcc = child(&body[78..], b"avcC").context("no avcC")?;
        ensure!(avcc.len() >= 7, "short avcC");
        let nal_length = (avcc[4] & 3) as usize + 1;
        let mut at = 6;
        let list = |at: &mut usize, count: usize| -> Result<Vec<Vec<u8>>> {
            let mut out = Vec::new();
            for _ in 0..count {
                let n = be16(avcc.get(*at..).context("short avcC")?) as usize;
                out.push(avcc.get(*at + 2..*at + 2 + n).context("short avcC")?.to_vec());
                *at += 2 + n;
            }
            Ok(out)
        };
        let sps = list(&mut at, (avcc[5] & 31) as usize)?;
        let n_pps = *avcc.get(at).context("short avcC")? as usize;
        at += 1;
        let pps = list(&mut at, n_pps)?;
        // As players read it: the `colr` box's, else the stream's own (x264
        // and ffmpeg write it only there).
        let matrix = colr.or_else(|| sps.first().and_then(|s| crate::h264::sps_matrix(s)).map(u16::from));
        (TrackCodec::H264 { nal_length, sps, pps, avcc: avcc.to_vec() }, matrix)
    } else if kind == *b"av01" {
        let av1c = child(&body[78..], b"av1C").context("no av1C")?;
        ensure!(av1c.len() >= 4, "short av1C");
        let matrix = colr.or_else(|| crate::av1::av1c_matrix(av1c).map(u16::from));
        (TrackCodec::Av1 { av1c: av1c.to_vec() }, matrix)
    } else {
        bail!("unsupported video track ({})", String::from_utf8_lossy(&kind));
    };

    // Sizes.
    let stsz = child(stbl, b"stsz").context("no stsz")?;
    let fixed = be32(&stsz[4..]);
    let count = be32(&stsz[8..]) as usize;
    let sizes: Vec<u32> = if fixed != 0 { vec![fixed; count] } else { (0..count).map(|i| be32(&stsz[12 + 4 * i..])).collect() };

    // Chunk offsets, and how many samples each chunk holds.
    let offsets: Vec<u64> = if let Some(stco) = child(stbl, b"stco") {
        (0..be32(&stco[4..]) as usize).map(|i| be32(&stco[8 + 4 * i..]) as u64).collect()
    } else {
        let co64 = child(stbl, b"co64").context("no chunk offsets")?;
        (0..be32(&co64[4..]) as usize).map(|i| be64(&co64[8 + 8 * i..])).collect()
    };
    let stsc = child(stbl, b"stsc").context("no stsc")?;
    let runs: Vec<(u32, u32)> = (0..be32(&stsc[4..]) as usize).map(|i| (be32(&stsc[8 + 12 * i..]), be32(&stsc[12 + 12 * i..]))).collect();
    let mut sample_offsets = Vec::with_capacity(count);
    for (chunk, &base) in offsets.iter().enumerate() {
        let n = runs.iter().rev().find(|r| r.0 as usize <= chunk + 1).map_or(0, |r| r.1);
        let mut off = base;
        for _ in 0..n {
            if sample_offsets.len() == count {
                break;
            }
            sample_offsets.push(off);
            off += sizes[sample_offsets.len() - 1] as u64;
        }
    }
    ensure!(sample_offsets.len() == count, "chunks hold {} samples, not {count}", sample_offsets.len());

    // Times: decode times from stts, plus ctts' offsets when frames are reordered.
    let stts = child(stbl, b"stts").context("no stts")?;
    let mut dts = Vec::with_capacity(count);
    let mut t = 0i64;
    for i in 0..be32(&stts[4..]) as usize {
        let (n, delta) = (be32(&stts[8 + 8 * i..]), be32(&stts[12 + 8 * i..]));
        for _ in 0..n {
            dts.push(t);
            t += delta as i64;
        }
    }
    ensure!(dts.len() >= count, "stts covers {} samples, not {count}", dts.len());
    let mut pts = dts;
    if let Some(ctts) = child(stbl, b"ctts") {
        let mut i = 0;
        for e in 0..be32(&ctts[4..]) as usize {
            let (n, off) = (be32(&ctts[8 + 8 * e..]), be32(&ctts[12 + 8 * e..]) as i32);
            for _ in 0..n {
                if i < count {
                    pts[i] += off as i64;
                }
                i += 1;
            }
        }
    }
    // Keyframes: all of them when there's no stss.
    let keys: Option<Vec<u32>> = child(stbl, b"stss").map(|s| (0..be32(&s[4..]) as usize).map(|i| be32(&s[8 + 4 * i..])).collect());
    let samples = (0..count)
        .map(|i| Sample {
            offset: sample_offsets[i],
            size: sizes[i],
            pts: pts[i],
            key: keys.as_ref().is_none_or(|k| k.binary_search(&(i as u32 + 1)).is_ok()),
        })
        .collect();
    Ok(Index { width, height, timescale, samples, codec, matrix })
}

/// Bytes read from the file at a time ([`Blocks`]): a few dozen frames.
const BLOCK: usize = 4 << 20;

/// A video's frames read from its file a block at a time ([`BLOCK`]): one
/// read per few dozen frames, not per frame. The decoders' reader, on every
/// platform.
///
/// Played ([`Self::read_ahead`]), the block after the one being decoded is
/// read on a thread of its own meanwhile, so decoding waits on the disk only
/// when reading a block takes longer than playing one: 1.3 s of a 26 Mb/s
/// clip. (Read when it was needed, a read held up the frames after it: on a
/// hard drive busy reading the clip's sound and the filmstrip's pictures
/// from elsewhere in the file, 40 to 130 ms a block, measured.) Reading a
/// frame from elsewhere (a jump) reads there at once, as ever.
pub(crate) struct Blocks {
    path: std::path::PathBuf,
    file: Source,
    len: u64,
    /// The bytes read last, from `at` in the file.
    block: Vec<u8>,
    at: u64,
    /// Reading ahead, once played.
    ahead: bool,
    /// The block after `block`, being read: where it starts, and the read.
    next: Option<(u64, std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>)>,
    /// The file as the reads ahead have it open (their own handle: on
    /// Windows, reads through one handle wait for each other).
    other: Option<std::sync::Arc<Source>>,
}

impl Blocks {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let file = Source::open(path)?;
        let len = file.size()?;
        Ok(Self { path: path.to_path_buf(), file, len, block: Vec::new(), at: 0, ahead: false, next: None, other: None })
    }

    /// From now on, read the next block ahead while one's decoded (playback,
    /// which reads on in order).
    pub(crate) fn read_ahead(&mut self) {
        self.ahead = true;
    }

    /// Have bytes `offset..offset + size` in memory, for [`Self::slice`].
    pub(crate) fn fill(&mut self, offset: u64, size: u32) -> Result<()> {
        let end = offset + size as u64;
        let held = self.at + self.block.len() as u64;
        if offset >= self.at && end <= held {
            return Ok(());
        }
        // Reading on: from this block, or a little past it.
        let on = !self.block.is_empty() && offset >= self.at && offset <= held + BLOCK as u64 / 2;
        let next = self.next.take();
        let got = match next {
            Some((from, rx)) if on && from <= offset.max(held) => match rx.recv() {
                Ok(Ok(bytes)) if end <= from + bytes.len() as u64 => {
                    if offset >= from {
                        // All in the block read ahead.
                        self.block = bytes;
                        self.at = from;
                    } else {
                        // The end of this one, then the block read ahead.
                        let mut joined = self.block.split_off((offset - self.at) as usize);
                        joined.extend_from_slice(&bytes);
                        self.block = joined;
                        self.at = offset;
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if !got {
            let len = (BLOCK as u64).max(size as u64).min(self.len.saturating_sub(offset)).max(size as u64) as usize;
            self.block.resize(len, 0);
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.read_exact(&mut self.block)?;
            self.at = offset;
        }
        if self.ahead {
            self.read_next();
        }
        Ok(())
    }

    /// Bytes `offset..offset + size`, after [`Self::fill`] for them.
    pub(crate) fn slice(&self, offset: u64, size: u32) -> &[u8] {
        let at = (offset - self.at) as usize;
        &self.block[at..at + size as usize]
    }

    /// Start reading the block after this one, on a thread of its own.
    fn read_next(&mut self) {
        let from = self.at + self.block.len() as u64;
        let len = (BLOCK as u64).min(self.len.saturating_sub(from)) as usize;
        if len == 0 {
            return;
        }
        if self.other.is_none() {
            self.other = Source::open(&self.path).ok().map(std::sync::Arc::new);
        }
        let Some(file) = self.other.clone() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("read ahead".into()).spawn(move || {
            let mut bytes = vec![0u8; len];
            let _ = tx.send(file.read_at(&mut bytes, from).map(|()| bytes));
        });
        if spawned.is_ok() {
            self.next = Some((from, rx));
        }
    }
}

/// Fill `buf` from `offset` in `file`, wherever the file's cursor is.
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            match file.seek_read(&mut buf[done..], offset + done as u64)? {
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

/// A top-level box's body, read into memory.
fn find_top(f: &mut Source, len: u64, kind: &[u8; 4]) -> Result<Option<Vec<u8>>> {
    let mut at = 0u64;
    while at + 8 <= len {
        f.seek(SeekFrom::Start(at))?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8])?;
        let mut size = be32(&h) as u64;
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16])?;
            size = be64(&h[8..]);
            header = 16;
        } else if size == 0 {
            size = len - at;
        }
        ensure!(size >= header, "bad box size");
        if &h[4..8] == kind {
            let mut body = vec![0u8; (size - header) as usize];
            f.read_exact(&mut body)?;
            return Ok(Some(body));
        }
        at += size;
    }
    Ok(None)
}

/// Boxes in `data`: (type, body).
fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let h = data.get(at..at + 8)?;
        let mut size = be32(h) as usize;
        let mut header = 8;
        if size == 1 {
            size = be64(data.get(at + 8..at + 16)?) as usize;
            header = 16;
        } else if size == 0 {
            size = data.len() - at;
        }
        let body = data.get(at + header..at + size)?;
        let kind = h[4..8].try_into().ok()?;
        at += size.max(8);
        Some((kind, body))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| k == kind).map(|(_, b)| b)
}

fn children<'a>(data: &'a [u8], kind: &'a [u8; 4]) -> impl Iterator<Item = &'a [u8]> {
    boxes(data).filter(move |(k, _)| k == kind).map(|(_, b)| b)
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read as a decoder reads frames (pieces of a few bytes to a few
    /// hundred KB, on in order with small gaps where the sound is, some
    /// across blocks, and jumps back and forth), with the file read ahead
    /// or not: every piece is the file's own bytes.
    #[test]
    fn blocks_give_what_the_file_holds() {
        let len = (11 << 20) + 12_345;
        let mut x = 7u32;
        let data: Vec<u8> = (0..len)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        let path = std::env::temp_dir().join(format!("hc-blocks-{}", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        for ahead in [false, true] {
            let mut b = Blocks::open(&path).unwrap();
            if ahead {
                b.read_ahead();
            }
            let mut check = |at: usize, size: usize| {
                b.fill(at as u64, size as u32).unwrap();
                assert!(b.slice(at as u64, size as u32) == &data[at..at + size], "{size} bytes at {at}, ahead {ahead}");
            };
            let (mut at, mut k) = (0usize, 0usize);
            while at < len {
                k += 1;
                let size = ((k * 7919) % 200_000 + 1).min(len - at);
                check(at, size);
                at += size + if k % 3 == 0 { 500 } else { 0 };
            }
            for at in [5 << 20, 100, 9 << 20, (4 << 20) - 10, len - 1000] {
                check(at, 1000);
            }
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// The clip the Linux decoder checks a card's AV1 with
    /// (`linux/check_av1.mp4`, made by ffmpeg with SVT-AV1) reads as that
    /// check takes it: AV1, 640×360, 12 frames, keyframes at 0 and 6.
    #[test]
    fn the_av1_check_clip_reads() {
        let path = std::env::temp_dir().join(format!("hc-check-av1-{}.mp4", std::process::id()));
        std::fs::write(&path, include_bytes!("linux/check_av1.mp4")).unwrap();
        let index = Index::read(&path);
        let _ = std::fs::remove_file(&path);
        let index = index.unwrap();
        assert!(matches!(index.codec, TrackCodec::Av1 { .. }));
        assert_eq!((index.width, index.height, index.samples.len()), (640, 360, 12));
        assert_eq!(index.keyframes(), [0, 6]);
    }
}
