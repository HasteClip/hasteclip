#![cfg(target_os = "windows")]

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use capture::{
    BlendShape, EncodeSettings, EncoderMode, Framing, Mode, Recorder, ScreenPlacement, VideoCodec, VideoSize, VideoSource,
    WinRecorder, av1_decode_available, av1_support, decode::Decoder, list_screens, mixer::LiveAudio,
};

fn ffprobe_codec(path: &Path) -> String {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,nb_read_frames", "-count_frames", "-of", "default=nw=1"])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
#[ignore = "captures desktop with AV1 Record + ReplayBuffer: cargo test -p capture win_recorder_av1_record_and_replay -- --ignored --nocapture"]
fn win_recorder_av1_record_and_replay() {
    assert!(av1_support().hardware, "hardware AV1 encoder unavailable");
    assert!(av1_decode_available(), "AV1 decoder unavailable");
    let screen = list_screens().into_iter().next().expect("primary screen");
    let dir = std::env::temp_dir().join(format!("hc-win-av1-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let settings = EncodeSettings {
        output_dir: dir.clone(),
        container_ext: "mp4".into(),
        fps: 60,
        blend_samples: 1,
        blend_shape: BlendShape::Even,
        video_bitrate_kbps: 9000,
        size: VideoSize { short_side: Some(1080), shape: None, exact: None },
        codec: VideoCodec::Av1,
        encoder: EncoderMode::HardwareOnly,
        replay_seconds: 10,
        video: VideoSource::Screen {
            id: screen.id,
            hook: capture::GameHook { auto: false, allowed: Vec::new() },
            method: Default::default(),
        },
        away_screen: None,
        webcam: None,
        layers: capture::layers::main_only(),
        screen: Arc::new(Mutex::new(ScreenPlacement::whole(Framing::Fit))),
        sources: Vec::new(),
        stream: None,
    };

    let mut rec = WinRecorder::new(Arc::new(LiveAudio::default()));
    rec.start(Mode::Record, &settings).expect("start Record");
    rec.start(Mode::ReplayBuffer, &settings).expect("start ReplayBuffer");
    std::thread::sleep(Duration::from_millis(2500));
    let clip = rec.save_clip(&dir).expect("save_clip").finish().expect("finish clip");
    let recording = rec.stop(Mode::Record, None).expect("stop Record").expect("recording path");
    rec.stop(Mode::ReplayBuffer, None).expect("stop ReplayBuffer");

    for path in [&recording, &clip] {
        assert!(path.is_file(), "missing output file {}", path.display());
        let info = ffprobe_codec(path);
        eprintln!("probed {}:\n{info}", path.display());
        assert!(info.contains("codec_name=av1"), "{info}");

        let mut dec = Decoder::open_direct(path, 1280, None).expect("open direct AV1 decoder");
        assert_eq!(dec.way(), "direct");
        let first = dec.next().expect("decode first").expect("first frame");
        assert_eq!(first.index, 0);
        let mut count = 1usize;
        while dec.next().expect("decode next").is_some() {
            count += 1;
        }
        assert!(count > 30, "expected > 30 decoded frames, got {count}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
