//! File writing on Windows and Linux: the `FileWriter` behind `crate::writer`,
//! on our own MP4 muxer (`crate::mp4mux`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::mixer::RATE;
use crate::mp4mux::{Data, Muxer, Spec, VideoConfig};
use crate::writer::{AacPacket, Media};

/// An encoded video frame (AVCC for H.264, normalized OBUs for AV1), shared
/// between the replay ring and the clips being saved from it.
#[derive(Clone)]
pub(crate) struct VideoFrame(pub Arc<EncodedFrame>);

pub(crate) struct EncodedFrame {
    pub data: Data,
    /// Parameter sets (`avcC`) or sequence header (`av1C`); keyframes carry them.
    pub config: Option<VideoConfig>,
}

/// What the writer needs to create its outputs.
#[derive(Clone)]
pub(crate) struct Layout {
    pub spec: Spec,
}

/// What an audio track's packets are: AAC-LC, 48 kHz stereo, all alike.
#[derive(Clone, Copy)]
pub(crate) struct TrackFormat;

impl Layout {
    pub(crate) fn audio_tracks(&self) -> usize {
        self.spec.audio_titles.len()
    }

    /// One more audio track, at the end.
    pub(crate) fn add_track(&mut self, title: String, _format: TrackFormat) {
        self.spec.audio_titles.push(title);
    }

    /// This, with only the audio tracks `picks` (in that order), and the
    /// file comment `comment`.
    pub(crate) fn pick(&self, picks: &[usize], comment: String) -> Layout {
        let audio_titles = picks.iter().map(|&k| self.spec.audio_titles[k].clone()).collect();
        Layout { spec: Spec { audio_titles, comment, ..self.spec.clone() } }
    }
}

pub(crate) struct FileWriter {
    path: PathBuf,
    spec: Spec,
    /// Capture time of the file's first frame; written as t=0.
    start: f64,
    /// Recording (crash-safe fragments) rather than a clip.
    live: bool,
    /// Opened at the first keyframe, which carries the parameter sets.
    mux: Option<Muxer>,
}

impl FileWriter {
    pub(crate) fn create(path: &Path, layout: &Layout, start: f64, _fps: u32, live: bool) -> Result<Self> {
        if !crate::held::is_held(path) {
            let _ = std::fs::remove_file(path);
        }
        Ok(Self { path: path.to_path_buf(), spec: layout.spec.clone(), start, live, mux: None })
    }

    pub(crate) fn append(&mut self, media: &Media) -> Result<()> {
        match media {
            Media::Video { frame, pts, key } => {
                if self.mux.is_none() {
                    if !key {
                        return Ok(());
                    }
                    let config = frame.0.config.clone().context("the encoder gave no video configuration")?;
                    self.mux = Some(Muxer::create(&self.path, &self.spec, config, self.live)?);
                }
                self.mux.as_mut().unwrap().video(frame.0.data.clone(), pts - self.start, *key)
            }
            Media::Audio { track, packet, .. } => self.append_audio(*track, packet),
            // The stream's own pictures never go in a file.
            Media::Stream(_) => Ok(()),
        }
    }

    /// An AAC packet for the file's audio track `track`.
    pub(crate) fn append_audio(&mut self, track: usize, packet: &AacPacket) -> Result<()> {
        let Some(mux) = self.mux.as_mut() else { return Ok(()) };
        let frame = packet.frame - (self.start * RATE as f64).round() as i64;
        if frame < 0 {
            return Ok(());
        }
        mux.audio(track, Arc::from(packet.data.as_slice()), frame)
    }

    pub(crate) fn finish(self) -> Result<()> {
        match self.mux {
            Some(mux) => mux.finish().with_context(|| format!("couldn't finish {}", self.path.display())),
            None => bail!("nothing was recorded"),
        }
    }
}
