use std::path::Path;
use std::process::Command;

use media::{Edit, Output, OutputCodec, VideoCodec};

fn ffprobe_streams(path: &Path) -> String {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_type,codec_name,width,height", "-of", "default=nw=1"])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn moov_before_mdat(path: &Path) -> bool {
    let bytes = std::fs::read(path).expect("read mp4");
    let mut off = 0usize;
    while off + 8 <= bytes.len() {
        let mut size = u32::from_be_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
        let kind = &bytes[off + 4..off + 8];
        if kind == b"moov" {
            return true;
        }
        if kind == b"mdat" {
            return false;
        }
        if size == 1 && off + 16 <= bytes.len() {
            size = u64::from_be_bytes(bytes[off + 8..off + 16].try_into().unwrap()) as usize;
        }
        if size < 8 {
            break;
        }
        off += size;
    }
    false
}

#[test]
#[ignore = "GPU AV1 export + AV1->H264 web share transcode + lossless trim: cargo test -p media media_av1_gpu_export_and_web_share_transcode -- --ignored --nocapture"]
fn media_av1_gpu_export_and_web_share_transcode() {
    let dir = std::env::temp_dir().join(format!("hc-media-av1-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("source_av1.mp4");

    // Generate a 2.5 s 1920x1080@60fps AV1 + AAC clip (with 1 s keyframes).
    let enc = if capture::av1_support().hardware && cfg!(windows) {
        "av1_nvenc"
    } else {
        "libsvtav1"
    };
    let make = media::ffmpeg()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1920x1080:r=60:d=2.5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2.5",
            "-map",
            "0",
            "-map",
            "1",
            "-c:v",
            enc,
            "-g",
            "60",
            "-b:v",
            "8000k",
            "-pix_fmt",
            "yuv420p",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-b:a",
            "160k",
        ])
        .arg(&src)
        .status()
        .expect("run ffmpeg");
    let ok = if !make.success() && enc != "libsvtav1" {
        media::ffmpeg()
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=1920x1080:r=60:d=2.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=2.5",
                "-map",
                "0",
                "-map",
                "1",
                "-c:v",
                "libsvtav1",
                "-preset",
                "9",
                "-g",
                "60",
                "-b:v",
                "8000k",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-ac",
                "2",
                "-b:a",
                "160k",
            ])
            .arg(&src)
            .status()
            .unwrap()
            .success()
    } else {
        make.success()
    };
    assert!(ok, "failed to create test AV1 source clip");

    let info = media::probe(&src).expect("probe AV1 clip");
    assert_eq!(info.codec, VideoCodec::Av1);

    // 1. Native GPU AV1 Export (trim + 720p)
    let export_out = dir.join("export_720_av1.mp4");
    let mut edit = Edit::new(&info);
    edit.start = 0.2;
    edit.end = 1.8;
    edit.output = Output { codec: Some(OutputCodec::Av1), height: Some(720), ..Default::default() };
    media::render_with_progress(&src, &info, &edit, &export_out, None, |_| {}).expect("AV1 GPU export");
    let exp_info = media::probe(&export_out).expect("probe exported AV1");
    assert_eq!(exp_info.codec, VideoCodec::Av1);
    assert_eq!((exp_info.width, exp_info.height), (1280, 720));
    assert!((exp_info.duration - 1.6).abs() < 0.25, "duration {}", exp_info.duration);

    // 2. Web Share H.264 Transcode
    let share_out = dir.join("share_h264.mp4");
    let mut share_edit = Edit::new(&info);
    share_edit.output = Output { codec: Some(OutputCodec::H264), mix_only: true, max_mb: Some(100), ..Default::default() };
    media::render_with_progress(&src, &info, &share_edit, &share_out, None, |_| {}).expect("Web share H.264 transcode");
    let share_info = media::probe(&share_out).expect("probe share H.264");
    assert_eq!(share_info.codec, VideoCodec::H264);
    let streams = ffprobe_streams(&share_out);
    assert!(streams.contains("codec_name=h264") && streams.contains("codec_name=aac"), "{streams}");
    assert!(moov_before_mdat(&share_out), "web share copy must be fast-start (moov before mdat)");

    // 3. Lossless Keyframe Trim
    let trim_out = dir.join("trimmed_av1.mp4");
    media::trim_copy(&src, 1.0, 2.5, &trim_out).expect("trim_copy AV1");
    let trim_info = media::probe(&trim_out).expect("probe trimmed AV1");
    assert_eq!(trim_info.codec, VideoCodec::Av1);
    let verify_decode = media::ffmpeg()
        .args(["-v", "error", "-i"])
        .arg(&trim_out)
        .args(["-f", "null", "-"])
        .status()
        .expect("ffmpeg decode check");
    assert!(verify_decode.success(), "trimmed AV1 clip failed decode");

    let _ = std::fs::remove_dir_all(&dir);
}
