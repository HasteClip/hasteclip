//! The player's sound tracks: each sound's volume and mute, for a clip with
//! its sounds on tracks of their own (or just the one, to make it louder),
//! without the editor ("Tracks", in the player's bar). Heard as it's changed; Save puts it in the clip, as the
//! editor's Save would (sound only: the picture is copied, not encoded
//! again), so it's shared like that too.
//!
//! The player plays the clip's mix (track 1) until the tracks are wanted:
//! opening Tracks reads each source's track, and from then on it plays
//! those, mixed as they're set. An edited clip's tracks already have its
//! edit's volumes in them, so what's set is heard against those; a track
//! the edit muted, or whose volume changes over the clip, is changed in
//! the editor (from the original, which still has its sound).
//!
//! Under the tracks, the mix: its left and right levels with their clip
//! lights (the saved mix isn't limited, so what lights here distorts in the
//! file too).

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use media::pcm::Pcm;
use media::{ClipInfo, TrackEdit};

use crate::meter::MeterState;
use crate::player::Player;
use crate::sources_ui::{FADER_MAX_DB, FADER_MIN_DB, fader, from_db, mute_button, volume_value};
use crate::theme::{self, W};
use crate::ui_kit::{self, Btn, Kind};

/// One source's track.
struct Row {
    label: String,
    /// Its volume (linear) and mute: as set now, and as the clip has them.
    gain: f32,
    muted: bool,
    saved: (f32, bool),
    /// The volume it already has in the file (an edited clip's), which
    /// what's set is heard against; `None`: it can't be heard otherwise
    /// here (see the module's notes), with why.
    baked: Result<f32, &'static str>,
    meter: MeterState,
}

/// What a clip's sound tracks are set to, and the player playing them.
pub struct TrackMix {
    /// The file's audio streams: the mix, if the sounds have tracks beside
    /// it (`beside`), then each source's. With no more than one, that's it.
    streams: Vec<usize>,
    /// The first stream is those sounds mixed, not one to set.
    beside: bool,
    rows: Vec<Row>,
    /// The mix's level, left and right.
    master_meter: MeterState,
    /// Each stream's sound, once Tracks has been opened; handed to the
    /// player once it's all read (`adopted`).
    pcm: Option<Arc<Pcm>>,
    adopted: bool,
    open: bool,
    /// The clip's length, in seconds.
    duration: f64,
}

/// What [`TrackMix::button`] asks for.
pub enum Asked {
    Nothing,
    /// Put this in the clip: each source track's gain and mute, in order.
    Save(Vec<(f32, bool)>),
}

fn to_db(gain: f32) -> f32 {
    if gain <= 0.0 { FADER_MIN_DB } else { (20.0 * gain.log10()).clamp(FADER_MIN_DB, FADER_MAX_DB) }
}

impl TrackMix {
    /// For `clip` (playing from `source`), when its sounds are on tracks of
    /// their own beside their mix, or all it has is one track, and it's here
    /// to be saved.
    pub fn of(clip: &Path, source: &Path, info: &ClipInfo) -> Option<Self> {
        let has_mix = info.audio.first().and_then(|a| a.title.as_deref()) == Some("Mix");
        let beside = has_mix && info.audio.len() > 1;
        let sources = info.source_tracks();
        if source != clip || !(beside || sources.len() == 1) {
            return None;
        }
        // The mix alone, or a track with no name (another program's clip).
        let name = |a: &media::AudioStream| if beside { a.label() } else { "Sound".to_owned() };
        let target = crate::store::EditTarget::of(clip);
        let edit = if target.source == target.clip { None } else { crate::store::load_edit(&target) };
        let rows: Vec<Row> = match &edit {
            // Never edited: each track as recorded, in the mix or not.
            None => sources.iter().map(|a| Row { label: name(a), gain: 1.0, muted: !a.in_mix, saved: (1.0, !a.in_mix), baked: Ok(1.0), meter: MeterState::default() }).collect(),
            // Edited: its tracks are the edit's, one for one.
            Some(e) if e.tracks.len() == sources.len() => sources
                .iter()
                .zip(&e.tracks)
                .map(|(a, t)| {
                    let baked = if t.muted {
                        Err("Muted in the editor: unmute it there, where its sound still is")
                    } else if !t.points.is_empty() {
                        Err("Its volume changes over the clip: change it in the editor")
                    } else {
                        Ok(t.gain)
                    };
                    Row { label: name(a), gain: t.gain, muted: t.muted, saved: (t.gain, t.muted), baked, meter: MeterState::default() }
                })
                .collect(),
            Some(_) => return None,
        };
        let streams = info.audio.iter().take(sources.len() + usize::from(beside)).map(|a| a.index).collect();
        Some(Self { streams, beside, rows, master_meter: MeterState::default(), pcm: None, adopted: false, open: false, duration: info.duration })
    }

    /// Set otherwise than the clip has it.
    pub fn changed(&self) -> bool {
        self.rows.iter().any(|r| (r.gain, r.muted) != r.saved)
    }

    /// Each track's volume and mute to save.
    fn to_save(&self) -> Vec<(f32, bool)> {
        self.rows.iter().map(|r| (r.gain, r.muted)).collect()
    }

    /// Back as the clip has it.
    fn reset(&mut self) {
        for r in &mut self.rows {
            (r.gain, r.muted) = r.saved;
        }
    }

    /// The first of the streams with a row.
    fn first(&self) -> usize {
        usize::from(self.beside)
    }

    /// The player's gains: the mix silent, each source as set (against
    /// what's in the file already).
    fn gains(&self) -> Vec<TrackEdit> {
        let mix = self.beside.then(|| TrackEdit { index: self.streams[0], gain: 0.0, muted: true, points: Vec::new() });
        let sources = self.rows.iter().zip(&self.streams[self.first()..]).map(|(r, &index)| {
            let gain = match r.baked {
                Ok(b) if b > 0.0 && !r.muted => r.gain / b,
                _ => 0.0,
            };
            TrackEdit { index, gain, muted: gain == 0.0, points: Vec::new() }
        });
        mix.into_iter().chain(sources).collect()
    }

    /// Each frame: once the tracks are read, the player plays them (true
    /// the frame it starts to: its speed is to be set again); then at the
    /// gains set.
    pub fn tick(&mut self, ctx: &egui::Context, player: &mut Player, source: &Path) -> bool {
        let Some(pcm) = &self.pcm else { return false };
        if !self.adopted {
            if !pcm.is_done() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return false;
            }
            self.adopted = player.adopt(ctx, source, pcm.clone(), self.gains());
            if self.adopted {
                log::info!("player: playing the clip's {} sound tracks, as set in Tracks", self.rows.len());
            }
            return self.adopted;
        }
        player.set_mix(self.gains());
        false
    }

    /// Tracks, in the player's bar, and its panel. What it asks for.
    pub fn button(&mut self, ui: &mut egui::Ui, player: &Player, source: &Path) -> Asked {
        let changed = self.changed();
        let kind = if changed { Kind::On } else { Kind::Ghost };
        let tip = match (self.rows.len(), changed) {
            (1, false) => "The clip's sound: how loud it is",
            (1, true) => "The clip's sound: set otherwise than the clip has it",
            (_, false) => "Sound tracks: each sound's volume",
            (_, true) => "Sound tracks: set otherwise than the clip has them",
        };
        let b = Btn::new(kind, "Tracks").with_icon(egui_phosphor::regular::FADERS_HORIZONTAL).small().id("viewer_tracks").tip(tip).show(ui);
        if b.clicked() {
            self.open = !self.open;
        }
        if self.open && self.pcm.is_none() {
            let streams = self.streams.clone();
            let src = source.to_path_buf();
            self.pcm = Some(media::pcm::decode_streaming(&src, &streams, self.duration, |r| {
                if let Err(e) = r {
                    log::warn!("player: reading the sound tracks: {e:#}");
                }
            }));
        }
        // Levels, while it plays them.
        let (levels, _) = player.levels();
        let stereo = player.master_stereo();
        let now = Instant::now();
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let playing = player.is_playing() && self.adopted;
        let first = self.first();
        for (i, r) in self.rows.iter_mut().enumerate() {
            let (peak, rms) = levels.get(i + first).copied().filter(|_| playing).unwrap_or((0.0, 0.0));
            r.meter.update(capture::mixer::Levels { peak: [peak, peak], rms: [rms, rms] }, now, dt);
        }
        // The mix: what plays, the clip's own until the tracks are read.
        self.master_meter.update(if player.is_playing() { stereo } else { Default::default() }, now, dt);
        if self.open && playing {
            ui_kit::repaint_after(ui.ctx(), std::time::Duration::from_millis(16));
        }
        // Kept open while its own popups (a typed volume) are, closed by a
        // click outside it (as the editor's Export).
        let mut asked = Asked::Nothing;
        let mut open = self.open;
        let shown = egui::Popup::from_response(&b)
            .open_bool(&mut open)
            .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
            .align(egui::RectAlign::TOP_END)
            .gap(8.0)
            .frame(ui_kit::pop_frame(ui).inner_margin(egui::Margin::same(14)))
            .show(|ui| self.panel(ui, &mut asked));
        self.open = open && !matches!(asked, Asked::Save(_));
        if shown.is_some_and(|r| r.response.clicked_elsewhere()) && !b.clicked() {
            self.open = false;
        }
        asked
    }

    fn panel(&mut self, ui: &mut egui::Ui, asked: &mut Asked) {
        let p = theme::pal(ui);
        ui.set_width(380.0);
        ui.label(theme::text(if self.rows.len() == 1 { "The clip's sound" } else { "Sound tracks" }, 13.5, W::Semibold).color(p.text));
        ui.add_space(8.0);
        for (i, r) in self.rows.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.set_height(28.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                let (name, _) = ui.allocate_exact_size(egui::vec2(110.0, 22.0), egui::Sense::hover());
                let job = ui_kit::single_line_job(&r.label, theme::font(13.0, W::Medium), if r.muted { p.text3 } else { p.text }, name.width());
                let g = ui.painter().layout_job(job);
                ui.painter().galley(egui::pos2(name.left(), name.center().y - g.size().y / 2.0), g, p.text);
                let why = r.baked.err();
                let controls = ui.add_enabled_ui(why.is_none(), |ui| {
                    let mut db = to_db(r.gain);
                    let before = db;
                    let id = format!("viewer_track_{i}");
                    let f = fader(ui, &mut db, &r.meter, r.muted, 150.0, &id);
                    volume_value(ui, &mut db, f.secondary_clicked(), &id);
                    if db != before {
                        r.gain = from_db(db);
                    }
                    mute_button(ui, &mut r.muted);
                });
                if let Some(why) = why {
                    ui.interact(controls.response.rect, ui.id().with(("track_locked", i)), egui::Sense::hover()).on_hover_text(why);
                }
            });
        }
        // The mix: its loudest recent peak, then its levels.
        ui.add_space(2.0);
        let line = ui.available_rect_before_wrap().x_range();
        ui.painter().hline(line, ui.cursor().top(), egui::Stroke::new(1.0, p.line));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.set_height(22.0);
            let m = &self.master_meter;
            ui.label(theme::text("Mix", 13.0, W::Semibold).color(p.text)).on_hover_text("What the clip plays and is shared with: every sound in it together");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(theme::text(m.readout(), 11.5, W::Medium).color(m.readout_color(ui.visuals()))).on_hover_text("The mix's loudest peak in the last few seconds (dB)");
            });
        });
        crate::meter::stereo(ui, egui::Id::new("viewer_mix_meter"), &self.master_meter, &crate::meter::Style { bar_h: 5.0, gap: 2.0, scale: true, dimmed: false });
        if self.master_meter.clipped() {
            ui.add_space(6.0);
            let it = if self.rows.len() == 1 { "it" } else { "the tracks" };
            ui.add(egui::Label::new(theme::text(format!("Too loud: it distorts where the lights come on. Turn {it} down until they stay out."), 12.0, W::Medium).color(p.danger)).wrap());
        }
        ui.add_space(8.0);
        let changed = self.changed();
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if Btn::primary("Save").small().enabled(changed).tip("Put this mix in the clip: the picture's copied, not encoded again").show(ui).clicked() {
                    *asked = Asked::Save(self.to_save());
                }
                if Btn::ghost("Reset").small().enabled(changed).tip("Back as the clip has it").show(ui).clicked() {
                    self.reset();
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(titles: &[Option<&str>]) -> ClipInfo {
        let audio = titles.iter().enumerate().map(|(index, t)| media::AudioStream { index, title: t.map(str::to_owned), in_mix: true }).collect();
        ClipInfo { duration: 10.0, fps: 60.0, width: 1920, height: 1080, codec: media::VideoCodec::H264, video_kbps: None, audio, id: None, bt601: false }
    }

    /// One sound is enough to have its volume here (issue: "in case you just
    /// want to increase the audio levels a bit"): on a track beside the mix,
    /// as the mix alone, or another program's single track. Several tracks
    /// with no mix aren't offered: which of them play isn't known.
    #[test]
    fn one_sound_is_enough() {
        let at = Path::new("no such clip.mp4");
        let of = |titles: &[Option<&str>]| TrackMix::of(at, at, &clip(titles));
        let heard = |m: &TrackMix| m.gains().iter().map(|g| (g.index, g.muted)).collect::<Vec<_>>();
        let two = of(&[Some("Mix"), Some("Microphone"), Some("Desktop")]).expect("two sounds");
        assert_eq!(heard(&two), [(0, true), (1, false), (2, false)], "the mix makes way for its tracks");
        let one = of(&[Some("Mix"), Some("Desktop")]).expect("one, beside the mix");
        assert_eq!((heard(&one), one.rows.len()), (vec![(0, true), (1, false)], 1));
        for alone in [Some("Mix"), None] {
            let m = of(&[alone]).expect("one track");
            assert_eq!((heard(&m), m.rows[0].label.as_str()), (vec![(0, false)], "Sound"), "{alone:?}: heard itself");
        }
        assert!(of(&[]).is_none(), "no sound");
        assert!(of(&[None, None]).is_none(), "another program's tracks");
        assert!(TrackMix::of(at, Path::new("original.mp4"), &clip(&[Some("Mix"), Some("Desktop")])).is_none(), "not here to be saved");
    }
}
