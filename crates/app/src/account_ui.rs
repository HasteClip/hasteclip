//! The account in the app: Settings' Account pane, the Plans dialog, and
//! what signing in and buying a plan say as they go (see `account.rs`).
//!
//! Nothing here stands in the way of anything else: signed out, the pane
//! says what an account is for and offers to sign in; the plans say what
//! they add. Buying happens in the browser, and the app shows it's waiting,
//! then switches over by itself once the plan's there.

use egui::{Rect, Sense, Stroke, vec2};

use crate::account::{self, Event, MyPlan, Plan};
use crate::theme::{self, W, icon};
use crate::ui_kit::{self, Btn, Row};
use crate::App;

/// The Plans dialog, while it's open.
#[derive(Default)]
pub(crate) struct PlansDialog {
    /// Prices a year (else a month).
    yearly: bool,
    /// A plan bought while it was open: it says so.
    bought: Option<String>,
}

/// The plans as this version of the app knows them, until the server says
/// (offline, the dialog still shows them).
fn known_plans() -> Vec<Plan> {
    vec![
        Plan { key: "plus".into(), name: "Plus".into(), storage: 500_000_000_000, month: 500, year: 5000 },
        Plan { key: "pro".into(), name: "Pro".into(), storage: 1_000_000_000_000, month: 900, year: 9000 },
    ]
}

/// What every plan adds.
const PLAN_LINES: [&str; 3] = ["Links that never stop working", "Links in original quality", "Free up disk space"];

impl App {
    /// Each frame: signing in and buying, as they go.
    pub(crate) fn pump_account(&mut self, ctx: &egui::Context) {
        for e in self.account.pump(ctx) {
            match e {
                Event::SignedIn(email) => {
                    // This computer's links went along to the account.
                    self.links.claim(&email);
                    self.links.look_now();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.toast_icon(icon::USER_CIRCLE_CHECK, format!("Signed in as {email}"));
                }
                Event::SignedOut => {
                    self.toast_error("You were signed out of your HasteClip account. Sign in again under Settings, Account");
                }
                Event::Bought(name) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    match &mut self.plans_dialog {
                        Some(d) => d.bought = Some(name),
                        None => self.toast_icon(icon::SEAL_CHECK, format!("You're on {name}. Thanks for supporting HasteClip")),
                    }
                }
                Event::PaymentFailed(name) => {
                    self.toast_error(format!("Your last payment for {name} didn't go through. Check your card under Settings, Account, Manage plan"));
                }
                Event::Error(e) => self.toast_error(e),
            }
        }
    }

    pub(crate) fn open_plans(&mut self, _ctx: &egui::Context) {
        // Monthly, unless they pay yearly already.
        let yearly = self.account.plan().is_some_and(|p| p.interval == "year");
        self.plans_dialog = Some(PlansDialog { yearly, bought: None });
    }

    /// Settings' Account pane.
    pub(crate) fn account_group(&mut self, ui: &mut egui::Ui, f: &crate::settings_ui::Filter) {
        let ctx = ui.ctx().clone();
        let signing_in = self.account.signing_in.is_some();
        ui_kit::list(ui, "account", |l| {
            if !f.shows(&["account", "sign in", "sign out", "log in", "email", "plan", "plans", "subscription", "upgrade", "plus", "pro", "billing", "links"]) {
                return;
            }
            match self.account.email().map(str::to_owned) {
                None => {
                    // Signing in already: the button opens its page again.
                    let note = if signing_in {
                        "Finish signing in in your browser."
                    } else {
                        "For a plan, and links that follow you to every computer. Recording, clipping and sharing never need one."
                    };
                    l.row(Row::new("Not signed in").note(note), |ui| {
                        if Btn::primary("Sign in").small().tip("Opens your browser to sign in").show(ui).clicked() {
                            self.account.sign_in(&ctx);
                        }
                    });
                }
                Some(email) => {
                    let note = if self.account.offline { "Signed in on this computer. HasteClip's server can't be reached right now." } else { "Signed in on this computer" };
                    l.row(Row::new(&email).note(note), |ui| {
                        if Btn::ghost("Sign out").small().tip("Your plan and links stay with your account").show(ui).clicked() {
                            self.account.sign_out();
                            self.toast_icon(icon::SIGN_OUT, "Signed out. Your plan and links stay with your account");
                        }
                    });
                }
            }
            let (note, warn) = plan_note(self.account.plan());
            let plan_name = self.account.plan().map_or_else(|| "Free".to_owned(), |p| p.name.clone());
            let label = format!("Plan: {plan_name}");
            l.row(Row::new(&label).note(note).warn(warn), |ui| {
                if self.account.me.as_ref().is_some_and(|m| m.manageable) {
                    let b = Btn::normal("Manage plan").small().tip("Change your plan or card, or cancel, on Stripe").enabled(!self.account.opening());
                    if b.show(ui).clicked() {
                        self.account.manage(&ctx);
                    }
                }
                let see = if self.account.plan().is_some() { Btn::ghost("Plans").small() } else { Btn::primary("See plans").small() };
                if see.show(ui).clicked() {
                    self.open_plans(&ctx);
                }
            });
            self.cloud_rows(l);
            if let Some(me) = self.account.me.clone() {
                let lasting = if me.links.never_expire { "They never stop working." } else { "Each stops working after 90 days without a view." };
                let note = match me.links.used {
                    0 => format!("Nothing shared yet. {lasting}"),
                    used => format!("{} of {} shared, from all your computers. {lasting}", human_gb(used), human_gb(me.links.limit)),
                };
                l.row(Row::new("Shared links").note(note), |_| {});
                l.row(Row::new("Account page").note("Your computers, ways to sign in, and deleting your account"), |ui| {
                    if Btn::ghost("Open").small().show(ui).clicked() {
                        account::open(ui.ctx(), format!("{}/account", me.account_url));
                    }
                });
            }
        });
    }

    /// The Plans dialog: Free, Plus and Pro side by side, monthly or yearly,
    /// and choosing one (Checkout opens in the browser).
    pub(crate) fn plans_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.plans_dialog else { return };
        let (yearly, bought) = (d.yearly, d.bought.clone());
        self.account.want_plans(ctx);
        let plans = self.account.plans.as_ref().map_or_else(known_plans, |p| p.plans.clone());
        let buyable = self.account.plans.as_ref().is_none_or(|p| p.buyable);
        let current = self.account.plan().map(|p| p.key.clone());
        let opening = self.account.opening();
        let mut close = false;
        let mut pick: Option<Pick> = None;
        let modal = ui_kit::dialog(ctx, "plans", 700.0, |ui| {
            let p = theme::pal(ui);
            if let Some(name) = &bought {
                ui_kit::dialog_title(ui, &format!("You're on {name}"));
                ui_kit::dialog_text(ui, "Thanks for supporting HasteClip. Your share links never stop working now, from every computer you sign in on.");
                ui_kit::dialog_buttons(ui, |ui| {
                    if ui.add(ui_kit::button("Done", true)).clicked() {
                        close = true;
                    }
                });
                return;
            }
            ui_kit::dialog_title(ui, "Plans");
            ui_kit::dialog_text(ui, "Everything in HasteClip is free. Plans add cloud storage for your clips, and share links that never stop working.");
            ui.add_space(12.0);
            let yearly_label = format!("Yearly (save {}%)", yearly_saving(&plans));
            let opts = [ui_kit::Seg::from("Monthly"), ui_kit::Seg::from(yearly_label.as_str())];
            if let Some(i) = ui_kit::segmented_opts(ui, "plans_interval", &opts, usize::from(yearly), None, true) {
                pick = Some(Pick::Yearly(i == 1));
            }
            ui.add_space(12.0);
            let gap = 10.0;
            let w = (ui.available_width() - 2.0 * gap) / 3.0;
            let h = 270.0;
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
            for i in 0..3 {
                let r = Rect::from_min_size(row.min + vec2(i as f32 * (w + gap), 0.0), vec2(w, h));
                let featured = i == 2;
                let stroke = if featured { Stroke::new(1.5, p.line2) } else { Stroke::new(1.0, p.line) };
                ui.painter().rect(r, 10.0, p.raise, stroke, egui::StrokeKind::Inside);
                let inner = r.shrink2(vec2(14.0, 14.0));
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
                c.spacing_mut().item_spacing.y = 2.0;
                let plan = (i > 0).then(|| plans.get(i - 1)).flatten();
                let (name, price, per, note, lines): (String, String, &str, String, Vec<String>) = match plan {
                    None => ("Free".into(), "$0".into(), "", "No account needed.".into(), vec!["Recording, clipping and editing".into(), "Share links up to 100 MB each".into(), "Links stay up while they're watched".into()]),
                    Some(pl) => {
                        let (price, per, note) = if yearly {
                            (account::dollars(pl.year), "a year", format!("{} a month, billed yearly", account::dollars((pl.year + 6) / 12)))
                        } else {
                            (account::dollars(pl.month), "a month", "Billed monthly. Cancel any time.".to_owned())
                        };
                        let mut lines = vec![format!("{} of cloud storage", account::storage(pl.storage))];
                        lines.extend(PLAN_LINES.iter().map(|s| (*s).to_owned()));
                        (pl.name.clone(), price, per, note, lines)
                    }
                };
                // The plan they're on says so by its name.
                let theirs = match plan {
                    None => current.is_none(),
                    Some(pl) => current.as_deref() == Some(pl.key.as_str()),
                };
                c.horizontal(|ui| {
                    ui.label(theme::text(&name, 14.5, W::Semibold).color(p.text));
                    if theirs {
                        ui.label(theme::text("Your plan", 12.0, W::Medium).color(p.text3));
                    }
                });
                c.add_space(4.0);
                c.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(theme::text(&price, 26.0, W::Bold).color(p.text));
                    if !per.is_empty() {
                        ui.label(theme::text(per, 13.0, W::Regular).color(p.text3));
                    }
                });
                c.label(theme::text(&note, 12.0, W::Regular).color(p.text3));
                c.add_space(10.0);
                for line in &lines {
                    c.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(theme::text(icon::CHECK, 12.5, W::Regular).color(p.text2));
                        ui.add(egui::Label::new(theme::text(line, 12.5, W::Regular).color(p.text2)).wrap());
                    });
                }
                // Its button, along the bottom.
                let b = Rect::from_min_max(egui::pos2(inner.left(), inner.bottom() - 30.0), inner.max);
                let mut bu = ui.new_child(egui::UiBuilder::new().max_rect(b).layout(egui::Layout::left_to_right(egui::Align::Center)));
                match plan {
                    None => {}
                    Some(pl) => {
                        let this = current.as_deref() == Some(pl.key.as_str());
                        let btn = if this {
                            Btn::normal("Manage plan").small()
                        } else if current.is_some() {
                            Btn::normal(format!("Switch to {}", pl.name)).small()
                        } else {
                            Btn::primary(format!("Choose {}", pl.name)).small()
                        };
                        let why_not = (!buyable).then(|| "Plans can't be bought yet".to_owned());
                        let btn = btn.exact_width(b.width()).locked(why_not).enabled(!opening);
                        if btn.show(&mut bu).clicked() {
                            pick = Some(if current.is_some() { Pick::Manage } else { Pick::Buy(pl.key.clone()) });
                        }
                    }
                }
            }
            ui.add_space(12.0);
            ui_kit::dialog_text(ui, "Prices in US dollars, VAT included. Stripe handles the payment, and you can cancel any time.");
            ui_kit::dialog_buttons(ui, |ui| {
                if ui.add(ui_kit::button("Close", false)).clicked() {
                    close = true;
                }
            });
        });
        match pick {
            Some(Pick::Yearly(y)) => {
                if let Some(d) = &mut self.plans_dialog {
                    d.yearly = y;
                }
            }
            Some(Pick::Buy(key)) => {
                let interval = if yearly { "year" } else { "month" };
                self.account.buy(ctx, &key, interval);
            }
            Some(Pick::Manage) => self.account.manage(ctx),
            None => {}
        }
        if close || modal.should_close() {
            self.plans_dialog = None;
        }
    }
}

enum Pick {
    Yearly(bool),
    Buy(String),
    Manage,
}

/// How much less a year costs than twelve months, in percent: the most any
/// plan saves.
fn yearly_saving(plans: &[Plan]) -> i64 {
    plans.iter().filter(|p| p.month > 0).map(|p| ((12 * p.month - p.year) * 100 + 6 * p.month) / (12 * p.month)).max().unwrap_or(0)
}

/// What the Plan row says: the plan and when it renews or ends, or a payment
/// that didn't go through (`true`: said as a warning).
fn plan_note(plan: Option<&MyPlan>) -> (String, bool) {
    let Some(p) = plan else {
        return ("Share links stay up while they're watched. Plans add cloud storage, and links that never stop working.".into(), false);
    };
    if p.past_due {
        return ("Your last payment didn't go through. Stripe will try again: check your card under Manage plan.".into(), true);
    }
    let what = format!("{} of cloud storage, and links that never stop working.", account::storage(p.storage));
    match p.period_end.as_deref().and_then(account::date_of) {
        Some(d) if p.cancels => (format!("{what} It ends on {d}."), false),
        Some(d) => (format!("{what} Renews on {d}."), false),
        None => (what, false),
    }
}

/// Bytes as `2.4 GB` (binary, as the server's link limit is).
fn human_gb(bytes: i64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if gb >= 100.0 || gb == gb.trunc() { format!("{gb:.0} GB") } else { format!("{gb:.1} GB") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plus(period_end: Option<&str>, cancels: bool, past_due: bool) -> MyPlan {
        MyPlan {
            key: "plus".into(),
            name: "Plus".into(),
            interval: "year".into(),
            storage: 500_000_000_000,
            period_end: period_end.map(str::to_owned),
            cancels,
            past_due,
        }
    }

    #[test]
    fn the_plan_row_says_what_matters_now() {
        assert!(plan_note(None).0.starts_with("Share links stay up"));
        let renews = plan_note(Some(&plus(Some("2027-11-30T10:00:00Z"), false, false))).0;
        assert!(renews.starts_with("500 GB of cloud storage") && renews.contains("Renews on") && renews.ends_with("2027."), "{renews}");
        assert!(plan_note(Some(&plus(Some("2027-11-30T10:00:00Z"), true, false))).0.contains("It ends on"));
        let (late, warn) = plan_note(Some(&plus(None, false, true)));
        assert!(warn && late.contains("didn't go through"));
    }

    #[test]
    fn a_year_saves_what_it_saves() {
        assert_eq!(yearly_saving(&known_plans()), 17);
        let two_months = Plan { key: "x".into(), name: "X".into(), storage: 0, month: 1000, year: 10_000 };
        assert_eq!(yearly_saving(&[two_months]), 17);
        let none = Plan { key: "x".into(), name: "X".into(), storage: 0, month: 1000, year: 12_000 };
        assert_eq!(yearly_saving(&[none]), 0);
    }

    #[test]
    fn link_room_reads_plainly() {
        assert_eq!(human_gb(10 << 30), "10 GB");
        assert_eq!(human_gb(2_576_980_378), "2.4 GB");
        assert_eq!(human_gb(500_000_000_000), "466 GB");
    }
}
