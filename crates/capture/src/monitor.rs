//! Hear a microphone live ("Listen" on the Sources page), to check it works
//! and how it sounds. (Linux: `linux::monitor`.)
//!
//! The mic goes straight to the default output, not through the mixer (which
//! runs deliberately behind, for the meters and the recording): its own input
//! stream, a short queue, and an output stream, both asking for 5 ms buffers.
//! The queue is kept short — anything past [`MAX_QUEUE`] is dropped — so the
//! delay can't build up. The source's volume and mute apply, so you hear
//! what goes into clips.
//!
//! The output is kept open on the default device through device changes
//! ([`crate::sound_output`]): it stopped for good when its device went away
//! or the default changed, and Bluetooth headphones do both as their own
//! mic opens (they drop their stereo endpoint for the hands-free one).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::mixer::Channel;
use crate::sound_output::{Errors, Heard, Kept};

/// Buffers asked of both devices (they may give more): 5 ms.
const BUFFER_SECS: f32 = 0.005;
/// Most sound waiting to be played before the oldest is dropped (a guess: a
/// little over the two buffers, so a late callback doesn't click).
const MAX_QUEUE: f32 = 0.02;

/// The input's error handler.
fn input_errors(device: &str) -> impl FnMut(cpal::Error) + Send + 'static {
    crate::sources::quiet_xruns(format!("{device} (Listen)"))
}

/// [`BUFFER_SECS`] at `rate`, as near as a device with these sizes takes.
fn small(range: &cpal::SupportedBufferSize, rate: f32) -> cpal::BufferSize {
    match range {
        cpal::SupportedBufferSize::Range { min, max } => cpal::BufferSize::Fixed(((rate * BUFFER_SECS) as u32).clamp(*min, *max)),
        cpal::SupportedBufferSize::Unknown => cpal::BufferSize::Default,
    }
}

/// A microphone being played live; stops when dropped.
pub struct MicMonitor {
    _input: cpal::Stream,
    /// The output, kept open on the default device by a thread of its own.
    _output: Kept,
    /// Mic to ear, in µs, as the devices report their timing (0 until known).
    latency_us: Arc<AtomicU32>,
    /// Why there's no sound output, while there's none.
    output_error: Arc<Mutex<Option<String>>>,
}

impl MicMonitor {
    /// Play the input device named `device` (a name, not "default") live, at
    /// `channel`'s volume.
    pub fn start(device: &str, channel: Arc<Channel>) -> Result<Self> {
        let host = cpal::default_host();
        let input = host
            .input_devices()?
            .find(|d| d.description().is_ok_and(|desc| desc.name() == device))
            .context("the microphone isn't connected")?;
        let in_config = input.default_input_config()?;
        let in_rate = in_config.sample_rate() as f32;
        let in_channels = in_config.channels() as usize;
        let mut in_stream_config = in_config.config();
        in_stream_config.buffer_size = small(in_config.buffer_size(), in_rate);

        // Mono, at the mic's rate.
        let queue: Arc<Mutex<VecDeque<f32>>> = Default::default();
        let max_queue = (in_rate * MAX_QUEUE) as usize;
        let latency_us = Arc::new(AtomicU32::new(0));
        // The input's buffer: sound is that old when it's handed over.
        let in_buffer = match in_stream_config.buffer_size {
            cpal::BufferSize::Fixed(n) => n as f32 / in_rate,
            cpal::BufferSize::Default => 0.01,
        } + crate::mixer::Denoise::FRAME as f32 / in_rate;

        let q = queue.clone();
        // You hear it as it's recorded: its first two channels (a mono mic's
        // one on both), with Mono as loud as the louder side, and with noise
        // removal, cleaned (switching fades, as in the recording). It always
        // comes a frame, 10 ms, later.
        let mut sides = crate::mixer::Mono::new(channel.mono_flag());
        let mut denoise = crate::mixer::Denoise::new(channel.denoise_mode());
        let mut frames = Vec::new();
        let mut mono = Vec::new();
        // Both streams' threads are taken on by Windows' multimedia
        // scheduler the first time through, as a recording mic's is (see
        // `sources::start_mic`): with 5 ms buffers, they're the first to be
        // late while a game keeps every core busy.
        #[cfg(target_os = "windows")]
        let mut scheduled = false;
        let in_stream = input.build_input_stream::<f32, _, _>(
            in_stream_config,
            move |data, _| {
                #[cfg(target_os = "windows")]
                if !std::mem::replace(&mut scheduled, true) {
                    crate::win::system::multimedia_thread("Audio");
                }
                frames.clear();
                frames.extend(data.chunks(in_channels).map(|f| [f[0], f[1.min(in_channels - 1)]]));
                sides.process(&mut frames);
                mono.clear();
                mono.extend(frames.iter().map(|f| (f[0] + f[1]) * 0.5));
                let out = denoise.process_mono(&mono);
                let mut q = q.lock().unwrap();
                q.extend(out);
                let excess = q.len().saturating_sub(max_queue);
                q.drain(..excess);
            },
            // Windows flags the first packets after a start as a gap (not lost
            // sound): only real dropouts are reported, and at most once a minute.
            input_errors(device),
            None,
        )?;

        // The output, on a thread of its own: it starts with it open (or
        // not at all, saying why, as it always has); after that, a device
        // that goes or a new default has it opened again there.
        let heard = Arc::new(Heard::default());
        let speaker = Speaker { queue, channel, in_rate, in_buffer, latency_us: latency_us.clone(), heard: heard.clone() };
        let output_error: Arc<Mutex<Option<String>>> = Default::default();
        let told = output_error.clone();
        let (first_tx, first_rx) = mpsc::channel();
        let mut first = Some(first_tx);
        let output = Kept::start(
            "Listen (sound output)",
            heard,
            move |_, errors| {
                let opened = speaker.open(errors);
                if let Some(first) = first.take() {
                    let _ = first.send(opened.as_ref().map(|_| ()).map_err(Clone::clone));
                }
                opened
            },
            move |why| *told.lock().unwrap() = why.map(str::to_owned),
        )?;
        first_rx.recv_timeout(Duration::from_secs(6)).map_err(|_| anyhow!("the sound output didn't open"))?.map_err(|e| anyhow!(e))?;
        in_stream.play()?;
        Ok(Self { _input: in_stream, _output: output, latency_us, output_error })
    }

    /// About how long from the mic to your ears: its buffer, the queue, and
    /// the output's lead (the devices' own hardware delay comes on top).
    pub fn latency_ms(&self) -> Option<f32> {
        let us = self.latency_us.load(Ordering::Relaxed);
        (us > 0).then(|| us as f32 / 1000.0)
    }

    /// Why it can't be heard, while it can't: its sound output went, and no
    /// other would open (it's tried again now and then).
    pub fn output_error(&self) -> Option<String> {
        self.output_error.lock().ok()?.clone()
    }
}

/// What the output plays: the mic's sound from the queue, at the source's
/// volume.
struct Speaker {
    queue: Arc<Mutex<VecDeque<f32>>>,
    channel: Arc<Channel>,
    /// The mic's rate, and how old its sound is when it's handed over (s).
    in_rate: f32,
    in_buffer: f32,
    latency_us: Arc<AtomicU32>,
    heard: Arc<Heard>,
}

impl Speaker {
    /// Open the default output device, playing the queue; cpal's errors go
    /// to `errors`. With what it opened, for the log.
    fn open(&self, errors: Errors) -> Result<(cpal::Stream, String), String> {
        let output = cpal::default_host().default_output_device().ok_or("no audio output device")?;
        let out_config = output.default_output_config().map_err(|e| e.to_string())?;
        let out_rate = out_config.sample_rate() as f32;
        let out_channels = out_config.channels() as usize;
        let mut out_stream_config = out_config.config();
        out_stream_config.buffer_size = small(out_config.buffer_size(), out_rate);
        let name = output.description().map_or_else(|_| "the default output".to_owned(), |d| d.name().to_owned());
        let what = format!("{name} ({} Hz, {out_channels} channel{})", out_rate as u32, if out_channels == 1 { "" } else { "s" });

        // Mic frames per output frame; the position between two mic frames.
        let step = self.in_rate / out_rate;
        let mut pos = 0.0f32;
        let mut last = 0.0f32;
        // The queue's length swings by a buffer from callback to callback:
        // averaged over about a second, and the number shown only moves when
        // that moves by a whole millisecond.
        let mut smooth = 0.0f32;
        // Another output has another lead: what's shown starts over.
        self.latency_us.store(0, Ordering::Relaxed);
        let (q, lat, channel, heard) = (self.queue.clone(), self.latency_us.clone(), self.channel.clone(), self.heard.clone());
        let (in_rate, in_buffer) = (self.in_rate, self.in_buffer);
        #[cfg(target_os = "windows")]
        let mut scheduled = false;
        let stream = output
            .build_output_stream::<f32, _, _>(
                out_stream_config,
                move |out: &mut [f32], info| {
                    #[cfg(target_os = "windows")]
                    if !std::mem::replace(&mut scheduled, true) {
                        crate::win::system::multimedia_thread("Audio");
                    }
                    heard.now();
                    let gain = channel.gain();
                    let mut q = q.lock().unwrap();
                    let queued = q.len() as f32 / in_rate;
                    for frame in out.chunks_mut(out_channels) {
                        // Linear steps through the mic's samples, at the output's rate.
                        pos += step;
                        while pos >= 1.0 {
                            if let Some(s) = q.pop_front() {
                                last = s;
                            }
                            pos -= 1.0;
                        }
                        let next = q.front().copied().unwrap_or(last);
                        let s = (last + (next - last) * pos) * gain;
                        frame.fill(s);
                    }
                    drop(q);
                    // The mic's buffer, waiting in the queue, then until this
                    // buffer is heard.
                    let ts = info.timestamp();
                    let ahead = ts.playback.duration_since(ts.callback).as_secs_f32();
                    let now = in_buffer + queued + ahead;
                    smooth = if smooth == 0.0 { now } else { smooth + (now - smooth) * 0.02 };
                    let shown = lat.load(Ordering::Relaxed) as f32 / 1e6;
                    if (smooth - shown).abs() >= 0.001 {
                        lat.store(((smooth * 1000.0).round() * 1000.0) as u32, Ordering::Relaxed);
                    }
                },
                errors,
                // Windows waits for the device's activation with no limit
                // otherwise (see the player's output).
                Some(Duration::from_secs(5)),
            )
            .map_err(|e| format!("{name}: {e}"))?;
        stream.play().map_err(|e| format!("{name}: {e}"))?;
        Ok((stream, what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Wait (up to 2 s) until `done`.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let t = Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(2), "{what}: not after 2 s");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Listen's output on the real default device (silent: no mic, nothing
    /// in its queue) plays, says how far behind it is, and told its stream
    /// stopped (as cpal tells it when the device goes away or, on Windows,
    /// the default changes), opens another that plays on.
    #[test]
    #[ignore = "needs a sound output"]
    fn listens_output_opens_again() {
        let heard = Arc::new(Heard::default());
        let latency_us = Arc::new(AtomicU32::new(0));
        let live = crate::mixer::LiveAudio::new();
        let speaker = Speaker { queue: Default::default(), channel: live.channel("mic"), in_rate: 48_000.0, in_buffer: 0.015, latency_us: latency_us.clone(), heard: heard.clone() };
        let kept = Kept::start("test Listen", heard.clone(), move |_, errors| speaker.open(errors), |_| {}).unwrap();
        wait_until("it plays", || latency_us.load(Ordering::Relaxed) > 0);
        kept.stopped(1, cpal::ErrorKind::StreamInvalidated);
        // Let go of at once, on its thread: what calls back from here on is
        // the stream opened in its place.
        std::thread::sleep(Duration::from_millis(100));
        let since = heard.at();
        wait_until("the new stream plays", || heard.at() > since && latency_us.load(Ordering::Relaxed) > 0);
    }
}
