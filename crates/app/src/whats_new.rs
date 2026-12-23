//! What's new: a version's release notes, read in the app. Opened from
//! Settings' About ("What's new") and from "Update ready" in the header,
//! so what an update brings is seen before restarting into it. The notes
//! are the GitHub releases' own, read when it opens (a GitHub page in the
//! browser if they can't be).

use std::sync::{Arc, Mutex};

use egui::text::LayoutJob;
use egui::{Rect, vec2};

use crate::theme::{self, W};
use crate::ui_kit::{self, Btn, Dismissed as _, Kind};
use crate::{App, update};

/// GitHub's API for the repo's releases: as many as it gives at once, so
/// every version since yours is there.
const RELEASES: &str = "https://api.github.com/repos/hasteclip/hasteclip/releases?per_page=100";
/// How wide the dialog is, and how tall its notes are at most.
const WIDTH: f32 = 600.0;
const NOTES_H: f32 = 560.0;
/// The notes' text, and how tall a line of it is.
const TEXT: f32 = 13.5;
const LINE_H: f32 = 20.0;

/// The notes, as far as they've come.
#[derive(Default)]
enum Notes {
    #[default]
    NotAsked,
    Reading,
    Read(Vec<Release>),
    Failed,
}

/// A release's notes.
#[derive(Clone)]
struct Release {
    /// "0.10.0".
    version: String,
    /// When it came out: "2026-12-04T07:33:22Z".
    published: String,
    /// Its notes, in GitHub's Markdown.
    body: String,
}

/// The dialog and what it shows.
#[derive(Default)]
pub struct WhatsNew {
    open: bool,
    notes: Arc<Mutex<Notes>>,
    reading: Reading,
}

/// Where in the notes it's scrolled to.
#[derive(Default)]
struct Reading {
    /// Just opened: from the top.
    top: bool,
    /// Which of the versions shown is being read.
    at: usize,
    /// The one to scroll to, picked above the notes.
    go: Option<usize>,
}

/// What the dialog shows.
struct View<'a> {
    current: &'a str,
    /// The version that's downloaded.
    ready: Option<&'a str>,
    notes: &'a Notes,
    /// Why it can't restart now.
    busy: Option<String>,
    restart_tip: &'a str,
}

#[derive(Clone, Copy, PartialEq)]
enum Pressed {
    Restart,
    Close,
    OnGitHub,
}

impl WhatsNew {
    /// Open it, reading the notes if they aren't here (or didn't come last
    /// time).
    pub fn open(&mut self, ctx: &egui::Context) {
        self.open = true;
        self.reading = Reading { top: true, ..Default::default() };
        let mut notes = self.notes.lock().unwrap();
        if matches!(*notes, Notes::NotAsked | Notes::Failed) {
            *notes = Notes::Reading;
            let (into, ctx) = (self.notes.clone(), ctx.clone());
            std::thread::Builder::new()
                .name("whats-new".into())
                .spawn(move || {
                    let read = read().inspect_err(|e| log::warn!("what's new: couldn't read the release notes: {e:#}"));
                    *into.lock().unwrap() = read.map_or(Notes::Failed, Notes::Read);
                    ctx.request_repaint();
                })
                .ok();
        }
    }
}

/// The releases' notes, newest first (none that's a draft or a test).
fn read() -> anyhow::Result<Vec<Release>> {
    use anyhow::Context as _;
    #[derive(serde::Deserialize)]
    struct GhRelease {
        tag_name: String,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        published_at: Option<String>,
        draft: bool,
        prerelease: bool,
    }
    let url = std::env::var("HASTECLIP_RELEASES").unwrap_or_else(|_| RELEASES.to_owned());
    let releases: Vec<GhRelease> = ureq::get(&url)
        .header("User-Agent", "HasteClip")
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("GitHub didn't answer")?
        .body_mut()
        .read_json()
        .context("GitHub's answer didn't make sense")?;
    let mut all: Vec<Release> = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .map(|r| Release { version: r.tag_name.trim_start_matches('v').to_owned(), published: r.published_at.unwrap_or_default(), body: r.body.unwrap_or_default() })
        .collect();
    all.sort_by_key(|r| std::cmp::Reverse(parts(&r.version)));
    Ok(all)
}

/// A version's numbers, to put them in order.
fn parts(v: &str) -> Vec<u64> {
    v.split(['.', '-']).map(|p| p.parse().unwrap_or(0)).collect()
}

/// Whether version `a` comes after `b` ("1.10.0" after "1.9.2").
fn newer(a: &str, b: &str) -> bool {
    parts(a) > parts(b)
}

/// The releases to show, newest first: those after `current` up to `ready`
/// (the update that's downloaded), or after `current` and `current` itself
/// when none is; the newest when none of those is there (a build of your
/// own).
fn shown(all: &[Release], current: &str, ready: Option<&str>) -> Vec<Release> {
    let picked: Vec<Release> = all
        .iter()
        .filter(|r| match ready {
            Some(ready) => newer(&r.version, current) && !newer(&r.version, ready),
            None => !newer(current, &r.version),
        })
        .cloned()
        .collect();
    if picked.is_empty() { all.iter().take(1).cloned().collect() } else { picked }
}

impl App {
    /// The What's new dialog, while it's open.
    pub(crate) fn whats_new_dialog(&mut self, ctx: &egui::Context) {
        if !self.whats_new.open {
            return;
        }
        let current = self.updater.version();
        let ready = match self.updater.status() {
            update::Status::Ready(v) => Some(v),
            _ => None,
        };
        let busy = if self.rec_state.streaming {
            Some("End your stream first".to_owned())
        } else {
            self.rec_state.recording.then(|| "Finish your recording first".to_owned())
        };
        let restart_tip = match (self.rec_state.clipping, self.settings.auto_start_buffer) {
            (true, true) => "Restart into the new version: clipping starts again, empty",
            (true, false) => "Restart into the new version: clipping stops",
            (false, _) => "Restart into the new version",
        };
        let notes = self.whats_new.notes.clone();
        let reading = &mut self.whats_new.reading;
        let modal = ui_kit::dialog(ctx, "whats_new", WIDTH, |ui| {
            let view = View { current: &current, ready: ready.as_deref(), notes: &notes.lock().unwrap(), busy, restart_tip };
            contents(ui, &view, reading)
        });
        match modal.inner {
            Some(Pressed::OnGitHub) => ctx.open_url(egui::OpenUrl::new_tab(format!("{}/releases", update::REPO))),
            Some(Pressed::Restart) => {
                if self.updater.install_on_exit(true) {
                    self.whats_new.open = false;
                    // Really quit (not to the tray): the update goes in, then it starts again.
                    self.quit(ctx);
                }
            }
            Some(Pressed::Close) => self.whats_new.open = false,
            None if modal.dismissed() => self.whats_new.open = false,
            None => {}
        }
    }

    /// Open What's new.
    pub(crate) fn open_whats_new(&mut self, ctx: &egui::Context) {
        self.whats_new.open(ctx);
    }
}

/// What's in the dialog: which update it is, the notes (scrolling), and the
/// buttons, always in sight.
fn contents(ui: &mut egui::Ui, v: &View, reading: &mut Reading) -> Option<Pressed> {
    let p = theme::pal(ui);
    let releases = if let Notes::Read(all) = v.notes { shown(all, v.current, v.ready) } else { Vec::new() };
    let several = releases.len() > 1;
    match v.ready {
        Some(ready) => {
            title(ui, &format!("HasteClip {ready} is ready"));
            let brings = if several { format!("You have {}, so this brings {} updates at once.", v.current, releases.len()) } else { format!("You have {}.", v.current) };
            ui_kit::dialog_text(ui, &format!("{brings} It installs when you quit, or restart into it now."));
        }
        None => {
            title(ui, "What's new");
            ui_kit::dialog_text(ui, &format!("You have HasteClip {}.", v.current));
        }
    }
    // The versions: which one is being read, and a way to each.
    if several {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for (i, r) in releases.iter().enumerate() {
                let kind = if i == reading.at { Kind::Normal } else { Kind::Ghost };
                if Btn::new(kind, r.version.clone()).small().id(("whats_new_version", i)).show(ui).clicked() {
                    reading.go = Some(i);
                }
            }
        });
    }
    ui.add_space(6.0);
    let edge = ui.available_rect_before_wrap();
    ui.painter().hline(edge.x_range(), edge.top(), egui::Stroke::new(1.0, p.line));
    let top = std::mem::take(&mut reading.top);
    ui_kit::dialog_reading(ui, "whats_new_notes", NOTES_H, top, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        match v.notes {
            Notes::NotAsked | Notes::Reading => {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| ui.spinner());
            }
            Notes::Failed => {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| ui.label(theme::text("The notes couldn't be read just now. They're on GitHub too.", TEXT, W::Regular).color(p.text2)));
            }
            Notes::Read(_) => {
                let (view_top, go) = (ui.clip_rect().top(), reading.go.take());
                let mut at = 0;
                for (i, r) in releases.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(28.0);
                    }
                    let start = ui.cursor().min;
                    // Read from when it's near the top.
                    if start.y < view_top + 80.0 {
                        at = i;
                    }
                    if go == Some(i) {
                        ui.scroll_to_rect(Rect::from_min_size(start, vec2(1.0, 1.0)), Some(egui::Align::TOP));
                    }
                    ui.add_space(16.0);
                    release(ui, r);
                }
                // The last one may be too short to reach the top.
                if ui.cursor().top() < ui.clip_rect().bottom() + 1.0 {
                    at = releases.len().saturating_sub(1);
                }
                if at != reading.at {
                    reading.at = at;
                    ui.ctx().request_repaint();
                }
                ui.add_space(16.0);
            }
        }
    });
    let edge = ui.available_rect_before_wrap();
    ui.painter().hline(edge.x_range(), edge.top(), egui::Stroke::new(1.0, p.line));
    let mut pressed = None;
    ui_kit::dialog_buttons(ui, |ui| {
        if v.ready.is_some() {
            if Btn::primary("Restart now").tip(v.restart_tip).locked(v.busy.clone()).show(ui).clicked() {
                pressed = Some(Pressed::Restart);
            }
            if Btn::normal("Later").show(ui).clicked() {
                pressed = Some(Pressed::Close);
            }
        } else if Btn::primary("Close").show(ui).clicked() {
            pressed = Some(Pressed::Close);
        }
        // Away from the others: it leaves the app.
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            // (Its words in line with the notes, its padding outside them.)
            ui.add_space(-12.0);
            if Btn::ghost("On GitHub").trail(egui_phosphor::regular::ARROW_SQUARE_OUT).show(ui).clicked() {
                pressed = Some(Pressed::OnGitHub);
            }
        });
    });
    pressed
}

fn title(ui: &mut egui::Ui, text: &str) {
    ui.label(theme::text(text, 18.0, W::Semibold).color(theme::pal(ui).text));
    ui.add_space(4.0);
}

/// One version: its number and date, what it is in short (set off, as
/// that's all most people read), then all of it.
fn release(ui: &mut egui::Ui, r: &Release) {
    let p = theme::pal(ui);
    ui.horizontal(|ui| {
        ui.label(theme::text(&r.version, 17.0, W::Semibold).color(p.text));
        ui.add_space(2.0);
        if let Some(date) = crate::account::date_of(&r.published) {
            ui.label(theme::text(date, 13.0, W::Regular).color(p.text3));
        }
    });
    ui.add_space(10.0);
    let (short, rest) = in_short(&r.body);
    if !short.trim().is_empty() {
        egui::Frame::new().fill(if p.dark { p.raise } else { p.well }).corner_radius(ui_kit::CARD_RADIUS).inner_margin(egui::Margin { left: 16, right: 16, top: 13, bottom: 5 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            markdown(ui, short);
        });
    }
    markdown(ui, rest);
}

/// The notes before their first heading, which say what's new in short, and
/// the rest.
fn in_short(body: &str) -> (&str, &str) {
    if body.starts_with("## ") {
        return ("", body);
    }
    body.find("\n## ").map_or((body, ""), |at| body.split_at(at + 1))
}

/// Release notes in GitHub's Markdown, as the app writes them: headings,
/// paragraphs and lists, with bold. What's only for the release's page is
/// left out: the downloads (the app updates itself), the heading that says
/// they're what's new, and the link to every change.
fn markdown(ui: &mut egui::Ui, body: &str) {
    let p = theme::pal(ui);
    let mut skipping = false;
    let mut para = String::new();
    let flush = |ui: &mut egui::Ui, para: &mut String| {
        if !para.trim().is_empty() {
            ui.add(egui::Label::new(inline(para.trim(), TEXT, p.text2, p.text)).wrap());
            ui.add_space(8.0);
        }
        para.clear();
    };
    for line in body.lines() {
        let t = line.trim();
        if let Some(head) = t.strip_prefix("## ").map(str::trim) {
            flush(ui, &mut para);
            let is = |names: &[&str]| names.iter().any(|n| head.eq_ignore_ascii_case(n));
            skipping = is(&["download", "downloads"]);
            if is(&["what's new", "what's in it"]) {
                ui.add_space(16.0);
            } else if !skipping {
                ui.add_space(16.0);
                ui.label(theme::text(head, 15.0, W::Semibold).color(p.text));
                ui.add_space(8.0);
            }
            continue;
        }
        if skipping || t.starts_with("**Every change:**") {
            continue;
        }
        if let Some(head) = t.strip_prefix("### ") {
            flush(ui, &mut para);
            ui.add_space(16.0);
            ui.label(theme::text(head.trim(), 14.0, W::Semibold).color(p.text));
            ui.add_space(6.0);
        } else if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            flush(ui, &mut para);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (dot, _) = ui.allocate_exact_size(vec2(16.0, LINE_H), egui::Sense::hover());
                ui.painter().circle_filled(egui::pos2(dot.left() + 4.0, dot.center().y), 2.0, p.text3);
                ui.add(egui::Label::new(inline(item, TEXT, p.text2, p.text)).wrap());
            });
            ui.add_space(6.0);
        } else if t.is_empty() || t.starts_with('|') || t.starts_with('#') {
            flush(ui, &mut para);
        } else {
            if !para.is_empty() {
                para.push(' ');
            }
            para.push_str(t);
        }
    }
    flush(ui, &mut para);
}

/// A line of Markdown's text: **bold** in `strong`, the rest in `color`;
/// a link's text without its address, code without its marks.
fn inline(text: &str, size: f32, color: egui::Color32, strong: egui::Color32) -> LayoutJob {
    let plain = without_issues(&links_to_text(text)).replace('`', "");
    let mut job = LayoutJob::default();
    for (i, part) in plain.split("**").enumerate() {
        if part.is_empty() {
            continue;
        }
        let bold = i % 2 == 1;
        let format = egui::TextFormat { font_id: theme::font(size, if bold { W::Semibold } else { W::Regular }), color: if bold { strong } else { color }, line_height: Some(LINE_H), ..Default::default() };
        job.append(part, 0.0, format);
    }
    job
}

/// Without the issues' numbers, "(#112)": they say nothing here.
fn without_issues(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find(" (#") {
        let digits = rest[open + 3..].bytes().take_while(u8::is_ascii_digit).count();
        let end = open + 3 + digits;
        let number = digits > 0 && rest[end..].starts_with(')');
        out.push_str(&rest[..if number { open } else { end }]);
        rest = &rest[if number { end + 1 } else { end }..];
    }
    out.push_str(rest);
    out
}

/// `[text](address)` as its text.
fn links_to_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let Some(close) = rest[open..].find("](").map(|c| open + c) else { break };
        let Some(end) = rest[close..].find(')').map(|e| close + e) else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..close]);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(v: &str) -> Release {
        Release { version: v.into(), published: String::new(), body: String::new() }
    }

    #[test]
    fn which_releases_are_shown() {
        let all = [r("0.11.0"), r("0.10.1"), r("0.10.0"), r("0.9.0")];
        let versions = |v: Vec<Release>| v.into_iter().map(|r| r.version).collect::<Vec<_>>();
        // An update downloaded: what it brings, all the versions skipped too.
        assert_eq!(versions(shown(&all, "0.9.0", Some("0.10.1"))), ["0.10.1", "0.10.0"]);
        // None: this version's, and any newer not downloaded yet.
        assert_eq!(versions(shown(&all, "0.10.1", None)), ["0.11.0", "0.10.1"]);
        // A build of your own, newer than any: the newest release's.
        assert_eq!(versions(shown(&all, "0.12.0", None)), ["0.11.0"]);
    }

    #[test]
    fn notes_in_short() {
        assert_eq!(in_short("Short.\n\n- One\n\n## Fixes\nA"), ("Short.\n\n- One\n\n", "## Fixes\nA"));
        assert_eq!(in_short("## Fixes\nA"), ("", "## Fixes\nA"));
        assert_eq!(in_short("Just this."), ("Just this.", ""));
        assert_eq!(without_issues("**Its sound** (#112). Its (#x) and (#113)"), "**Its sound**. Its (#x) and");
    }

    #[test]
    fn links_lose_their_address() {
        assert_eq!(links_to_text("The [README](https://x.y/z#a) has the steps (#112)."), "The README has the steps (#112).");
        assert_eq!(links_to_text("no [link here"), "no [link here");
    }
}
