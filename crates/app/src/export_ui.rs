//! How a clip is exported: its quality levels and bitrates, what's kept of
//! one export's settings for the next, and the editor's Export settings
//! (a crop, a smaller picture, a size limit). Saved with the edit, so they
//! come back when the clip is opened again. The settings' rows are
//! `video_form.rs`'s, shared with everything else that makes a clip again.

use media::{ClipInfo, Edit, Output, VideoCodec};

use crate::settings::ExportKept;
use crate::theme::{self, W};
use crate::ui_kit::{self, RATIOS, common_ratio};
use crate::video_form;

/// Quality levels, as Settings has them for recording: a share of
/// Balanced, about 0.12 bits a pixel each frame (looks good in fast game
/// footage). Their name, share, and what they're like. (Kept by their
/// place: [`ExportKept::level`].)
pub(crate) const LEVELS: [(&str, f64, &str); 3] = [("High", 2.0, "sharpest"), ("Balanced", 1.0, "good in fast motion"), ("Low", 0.5, "softer, smallest files")];

/// A level's bitrate for a `w`×`h` picture at `fps` and `codec`, in kbps
/// (rounded as Settings rounds it).
pub(crate) fn level_kbps(w: u32, h: u32, fps: f64, codec: VideoCodec, share: f64) -> u32 {
    let bpp = if codec == VideoCodec::Av1 { 0.075 } else { 0.12 };
    crate::settings_ui::round_mbps(w as f64 * h as f64 * crate::settings_ui::frames_cost(fps) * bpp * share / 1e6) * 1000
}

/// What each level comes to for `info`'s clip made `o`, in kbps: for the
/// picture and frame rate asked for, whatever a size limit makes of them.
pub(crate) fn levels(info: &ClipInfo, o: &Output) -> [u32; 3] {
    let asked = Output { max_mb: None, ..*o };
    let (w, h) = asked.size(info);
    LEVELS.map(|(_, share, _)| level_kbps(w, h, asked.frame_rate(info), asked.resolved_codec(info), share))
}

/// Which of `levels` is `kbps`, if one: Balanced, before the others, where
/// two come to the same (a small picture's).
pub(crate) fn level_at(levels: [u32; 3], kbps: u32) -> Option<usize> {
    [1, 0, 2].into_iter().find(|&i| levels[i] == kbps)
}

/// The quality level `o` is at for `info`'s clip, if it's one.
pub(crate) fn level_of(info: &ClipInfo, o: &Output) -> Option<usize> {
    level_at(levels(info, o), o.video_kbps?)
}

/// What's kept of an export of `info`'s clip for the next clip's: all of
/// it but the crop (this clip's picture), and its quality as a level when
/// it's one.
pub(crate) fn remember(info: &ClipInfo, o: &Output) -> ExportKept {
    ExportKept { output: Output { crop: None, ..*o }, level: level_of(info, o) }
}

/// An export kept from another clip, for `info`'s: its quality level
/// worked out for this picture, and blended from the nearest rate this one
/// can be. (Sizes and rates at or above the clip's change nothing: see
/// `Output::effective`.)
pub(crate) fn recall(info: &ClipInfo, kept: &ExportKept) -> Output {
    let mut o = kept.output;
    video_form::settle_blend(info, &mut o);
    if let Some(l) = kept.level.filter(|&l| l < LEVELS.len()) {
        o.video_kbps = Some(levels(info, &o)[l]);
    }
    o
}

/// A one-line summary, where the settings are opened: "Original quality",
/// or what changes ("1080p · 30 fps · under 10 MB", "Under 10 MB",
/// "H.264 · original quality").
pub fn summary(info: &ClipInfo, edit: &Edit) -> String {
    let o = edit.output;
    let mut parts = Vec::new();
    let codec = (o.codec.is_some() && o.resolved_codec(info) != info.codec).then(|| match o.resolved_codec(info) {
        VideoCodec::Av1 => "AV1".to_owned(),
        _ => "H.264".to_owned(),
    });
    if let Some(c) = o.crop.and_then(|c| c.within(info.width, info.height)) {
        parts.push(common_ratio(c.w, c.h).map_or("Cropped".into(), |i| format!("{}:{} crop", RATIOS[i].0, RATIOS[i].1)));
    }
    let e = o.effective(info);
    if let Some(h) = o.height.filter(|&h| h < o.picture(info).1) {
        parts.push(format!("{h}p"));
    }
    if let Some(f) = e.fps {
        parts.push(if e.blend_fps.is_some() { format!("{f} fps, blended") } else { format!("{f} fps") });
    }
    if let Some(mb) = o.max_mb {
        parts.push(format!("under {mb} MB"));
    } else if let Some(k) = e.video_kbps {
        parts.push(mbps(k));
    }
    if o.mix_only && edit.tracks.len() > 1 {
        parts.push("mix only".into());
    }
    if parts.is_empty() {
        parts.push("original quality".into());
    }
    // The first word of what it says, whichever part that is.
    let mut s = codec.into_iter().chain(parts).collect::<Vec<_>>().join(" · ");
    if let Some(first) = s.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    s
}

/// How wide the editor's Export settings are.
const WIDTH: f32 = 440.0;

/// The editor's Export settings, in a popover with `room` under its button:
/// what saving the clip comes to next to its file now, and its settings.
/// `clip` and `original`: how big the clip's file is, and the recording it's
/// made from (what it is with nothing changed). `crop_on_picture`: set when
/// the crop is to be chosen on the picture (the crop tool).
pub fn ui(ui: &mut egui::Ui, info: &ClipInfo, edit: &mut Edit, (clip, original): (Option<u64>, u64), room: f32, crop_on_picture: &mut bool) {
    ui_kit::popover_body(ui, "export", WIDTH, room, |ui| {
        let pal = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.set_min_height(ui_kit::SMALL_H);
            ui.label(theme::text("Export settings", 14.5, W::Semibold).color(pal.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if video_form::reset(ui, edit.output != Output::default()) {
                    edit.output = Output::default();
                }
            });
        });
        ui.add_space(8.0);
        let making = video_form::Making { info, edit, cap: None };
        let (about, words) = making.comes_to();
        // Nothing changed: the recording as it is.
        let as_it_is = edit.is_identity(info);
        let trouble = making.over_the_limit().map(|mb| format!("It's too long to fit in {mb} MB. Trim it, or raise the size limit."));
        let sizes = video_form::Sizes {
            names: ["Now", "After"],
            now: clip,
            after: if as_it_is { Some(original) } else { about },
            about: !as_it_is,
            words: trouble.as_deref().unwrap_or(&words),
            trouble: trouble.is_some(),
            why: None,
            pad: ui_kit::WELL_ROW_PAD,
        };
        video_form::size_card(ui, "export", &sizes);
        ui.add_space(10.0);
        ui_kit::list(ui, "export_rows", |l| {
            video_form::rows(l, info, edit, video_form::Form { id: "export", crop: Some(crop_on_picture), file: true, cap: None });
        });
    });
}

pub(crate) fn mbps(kbps: u32) -> String {
    format!("{} Mbps", mbps_number(kbps))
}

/// A bitrate in Mbps, without its unit: "8", "8.5", "12".
pub(crate) fn mbps_number(kbps: u32) -> String {
    let m = kbps as f64 / 1000.0;
    if m >= 10.0 || (m - m.round()).abs() < 0.05 { format!("{:.0}", m) } else { format!("{m:.1}") }
}

pub(crate) fn human_bytes(b: u64) -> String {
    let mb = b as f64 / 1024.0 / 1024.0;
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else if mb >= 10.0 { format!("{mb:.0} MB") } else { format!("{mb:.1} MB") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use media::OutputCodec;

    #[test]
    fn bitrates_read_well() {
        assert_eq!(mbps(8000), "8 Mbps");
        assert_eq!(mbps(8500), "8.5 Mbps");
        assert_eq!(mbps(12_400), "12 Mbps");
    }

    #[test]
    fn levels_follow_the_picture() {
        // Balanced at 1080p60 is Settings' 15 Mbps (H.264) or 9 Mbps (AV1).
        assert_eq!(level_kbps(1920, 1080, 60.0, VideoCodec::H264, 1.0), 15_000);
        assert_eq!(level_kbps(1920, 1080, 60.0, VideoCodec::H264, 2.0), 30_000);
        assert_eq!(level_kbps(1280, 720, 30.0, VideoCodec::H264, 0.5), 2_000);
        assert_eq!(level_kbps(1920, 1080, 60.0, VideoCodec::Av1, 1.0), 9_000);
        // A tiny picture's levels round to the same: that's Balanced.
        assert_eq!(level_at([2_000, 1_000, 1_000], 1_000), Some(1));
        assert_eq!(level_at([30_000, 15_000, 8_000], 9_000), None, "a bitrate of your own");
    }

    /// An export kept for the next clip is the same level for its picture,
    /// blended from a rate this one can be.
    #[test]
    fn an_export_kept_fits_the_next_clip() {
        let clip = |w, h, fps| ClipInfo { duration: 10.0, fps, width: w, height: h, codec: VideoCodec::H264, video_kbps: Some(90_000), audio: Vec::new(), id: None, bt601: false };
        let (big, small) = (clip(2560, 1440, 240.0), clip(1920, 1080, 144.0));
        let o = Output { fps: Some(60), blend_fps: Some(240), video_kbps: Some(levels(&big, &Output { fps: Some(60), ..Default::default() })[0]), ..Default::default() };
        let kept = remember(&big, &o);
        assert_eq!(kept.level, Some(0));
        assert_eq!(recall(&big, &kept), o);
        let next = recall(&small, &kept);
        assert_eq!((next.video_kbps, next.blend_fps), (Some(30_000), Some(120)), "High at 1080p60, and 144 fps has no 240");
        // Under a size limit it's still High, for when there's none.
        let limited = Output { max_mb: Some(10), ..o };
        assert_eq!(remember(&big, &limited).level, Some(0));
    }

    #[test]
    fn summary_reflects_cross_codec_and_scaled_bitrate() {
        let h264 = ClipInfo {
            duration: 10.0,
            fps: 60.0,
            width: 1920,
            height: 1080,
            codec: VideoCodec::H264,
            video_kbps: Some(15_000),
            audio: Vec::new(),
            id: None,
            bt601: false,
        };
        let mut edit = Edit::new(&h264);
        assert_eq!(summary(&h264, &edit), "Original quality");
        edit.output.codec = Some(OutputCodec::Av1);
        assert_eq!(summary(&h264, &edit), "AV1 · original quality");
        edit.output.video_kbps = Some(9_000);
        assert_eq!(summary(&h264, &edit), "AV1 · 9 Mbps");
        edit.output = Output { height: Some(720), fps: Some(30), blend_fps: Some(60), max_mb: Some(10), ..Default::default() };
        assert_eq!(summary(&h264, &edit), "720p · 30 fps, blended · under 10 MB");
        edit.output = Output { max_mb: Some(10), ..Default::default() };
        assert_eq!(summary(&h264, &edit), "Under 10 MB");
        // More than keeps the recording's quality in that picture: said as
        // what it is, the recording's quality.
        edit.output = Output { height: Some(720), video_kbps: Some(14_000), ..Default::default() };
        assert_eq!(summary(&h264, &edit), "720p");
    }

    /// Original is never worse than Balanced for a clip recorded at
    /// Balanced, in any smaller picture or at any lower frame rate.
    #[test]
    fn original_keeps_up_with_balanced() {
        // (In kbps, before it's rounded to something readable.)
        let balanced = |(w, h): (u32, u32), fps: f64| w as f64 * h as f64 * crate::settings_ui::frames_cost(fps) * 0.12 / 1000.0;
        for (h, fps) in [(1440, 240.0), (1440, 60.0), (1080, 120.0), (1080, 60.0)] {
            let (width, height) = (h * 16 / 9, h);
            let recorded = balanced((width, height), fps).ceil() as u32;
            let info = ClipInfo { duration: 10.0, fps, width, height, codec: VideoCodec::H264, video_kbps: Some(recorded), audio: Vec::new(), id: None, bt601: false };
            for height in [1440, 1080, 720, 480] {
                for out in [240, 120, 60, 30] {
                    let output = Output { height: Some(height), fps: Some(out), ..Default::default() };
                    let kept = output.video_kbps_for(&info, &Edit { output, ..Edit::new(&info) }).unwrap();
                    let there = balanced(output.size(&info), output.frame_rate(&info));
                    assert!(f64::from(kept) + 1.0 >= there, "{h}p{fps} at {recorded} made {height}p{out}: {kept}, Balanced there is {there:.0}");
                }
            }
        }
    }
}
