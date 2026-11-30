//! The account in the app: Settings' Account pane, the Plans dialog, and
//! what signing in and buying a plan say as they go (see `account.rs`).
//!
//! Nothing here stands in the way of anything else: signed out, the pane
//! says what an account is for and offers to sign in; the plans say what
//! they add. Buying, and changing plan, happen in the browser on Stripe's
//! pages, and the app switches over by itself once the change is there. A
//! move down waits for the end of the period: until then the plan they're
//! on offers to keep it, and nothing else can be chosen.

use egui::{Rect, Sense, Stroke, vec2};

use crate::account::{self, Event, MyPlan, Plan, billed};
use crate::theme::{self, W, icon};
use crate::ui_kit::{self, Btn};
use crate::App;

/// The Plans dialog, while it's open.
#[derive(Default)]
pub(crate) struct PlansDialog {
    /// Prices a year (else a month).
    yearly: bool,
    /// A plan bought or changed while it was open: it says so (a title, and
    /// what it means).
    done: Option<(String, String)>,
}

/// The plans as this version of the app knows them, until the server says
/// (offline, the dialog still shows them).
fn known_plans() -> Vec<Plan> {
    vec![
        Plan { key: "plus".into(), name: "Plus".into(), storage: 500_000_000_000, month: 500, year: 5000 },
        Plan { key: "pro".into(), name: "Pro".into(), storage: 1_000_000_000_000, month: 900, year: 9000 },
    ]
}

/// What finds the Account pane in Settings' search.
pub(crate) const ACCOUNT_WORDS: &[&str] = &["account", "sign in", "sign out", "log in", "email", "plan", "plans", "subscription", "upgrade", "downgrade", "switch", "change plan", "monthly", "yearly", "plus", "pro", "billing", "manage", "card", "receipt", "cancel", "links", "shared", "price"];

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
                        Some(d) => d.done = Some((format!("You're on {name}"), "Thanks for supporting HasteClip. Your share links never stop working now, from every computer you sign in on.".into())),
                        None => self.toast_icon(icon::SEAL_CHECK, format!("You're on {name}. Thanks for supporting HasteClip")),
                    }
                }
                Event::Changed { name, interval, from } => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    let every = billed(&interval);
                    let (title, text, toast) = match from {
                        None => (format!("You're on {name}, {every}"), "It's yours now, on every computer you sign in on. Stripe emails your receipt.".to_owned(), format!("You're on {name}, {every}")),
                        Some(day) => (format!("Your plan changes on {day}"), format!("You keep what you have until then, and then you're on {name}, {every}."), format!("Your plan changes to {name}, {every}, on {day}")),
                    };
                    match &mut self.plans_dialog {
                        Some(d) => d.done = Some((title, text)),
                        None => self.toast_icon(icon::CALENDAR_CHECK, toast),
                    }
                }
                Event::Kept { name, interval } => {
                    self.toast_icon(icon::SEAL_CHECK, format!("You're staying on {name}, {}", billed(&interval)));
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
        self.plans_dialog = Some(PlansDialog { yearly, done: None });
    }

    /// Settings' Account pane: who's signed in, and their plan.
    pub(crate) fn account_group(&mut self, ui: &mut egui::Ui, f: &crate::settings_ui::Filter) {
        if !f.shows(ACCOUNT_WORDS) {
            return;
        }
        let ctx = ui.ctx().clone();
        let p = theme::pal(ui);
        let Some(email) = self.account.email().map(str::to_owned) else {
            // Signed out: what an account is for, and the way in.
            let signing_in = self.account.signing_in.is_some();
            ui_kit::card(ui, "account_out", |ui| {
                ui.add_space(4.0);
                ui.label(theme::text("Your clips, on every computer", 17.0, W::Semibold).color(p.text));
                ui.add_space(4.0);
                ui.add(egui::Label::new(theme::text("Sign in for cloud storage and share links that follow you. Recording, clipping, editing and sharing never need an account.", 13.5, W::Regular).color(p.text2)).wrap());
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if Btn::primary("Sign in").tip("Opens your browser to sign in").show(ui).clicked() {
                        self.account.sign_in(&ctx);
                    }
                    if signing_in {
                        ui.label(theme::text("Finish signing in in your browser.", 12.5, W::Regular).color(p.text3));
                    }
                });
                ui.add_space(4.0);
            });
            return;
        };
        let me = self.account.me.clone();
        // Who.
        ui_kit::card(ui, "account_who", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let (tile, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                ui.painter().rect_filled(tile, 8.0, p.control);
                let letter = email.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                ui.painter().text(tile.center(), egui::Align2::CENTER_CENTER, letter, theme::font(17.0, W::Semibold), p.text);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add_space(2.0);
                    ui.label(theme::text(&email, 15.0, W::Semibold).color(p.text));
                    let note = if self.account.offline { "Signed in. HasteClip's server can't be reached right now." } else { "Signed in on this computer" };
                    ui.label(theme::text(note, 12.5, W::Regular).color(p.text3));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if Btn::ghost("Sign out").small().tip("Your plan, your clips in the cloud and your links stay with your account").show(ui).clicked() {
                        self.account.sign_out();
                        self.toast_icon(icon::SIGN_OUT, "Signed out. Your plan, clips and links stay with your account");
                    }
                    if let Some(me) = &me
                        && Btn::ghost("Account page").small().tip("Your computers, ways to sign in, and deleting your account, in your browser").show(ui).clicked()
                    {
                        account::open(ui.ctx(), format!("{}/account", me.account_url));
                    }
                });
            });
        });
        // The plan: what it gives, what it costs, and changing it.
        ui_kit::section_head(ui, "Plan", false, |_| {});
        let plan = self.account.plan().cloned();
        let price = plan.as_ref().and_then(|pl| self.plan_price(pl));
        let manageable = me.as_ref().is_some_and(|m| m.manageable);
        let opening = self.account.opening();
        ui_kit::card(ui, "account_plan", |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let name = plan.as_ref().map_or("Free", |pl| pl.name.as_str());
                ui.label(theme::text(name, 17.0, W::Semibold).color(p.text));
                if let Some(price) = &price {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(theme::text(price, 13.0, W::Medium).color(p.text3));
                    });
                }
            });
            ui.add_space(4.0);
            let (note, warn) = plan_note(plan.as_ref());
            ui.add(egui::Label::new(theme::text(note, 13.5, W::Regular).color(if warn { p.warn } else { p.text2 })).wrap());
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                match &plan {
                    None => {
                        if Btn::primary("See plans").show(ui).clicked() {
                            self.open_plans(&ctx);
                        }
                    }
                    Some(pl) => {
                        if Btn::normal("Change plan").tip("Another plan, or monthly or yearly").show(ui).clicked() {
                            self.open_plans(&ctx);
                        }
                        if let Some(n) = &pl.next {
                            let tip = format!("Stay on {}, {}, instead of changing on {}", pl.name, billed(&pl.interval), account::date_of(&n.at).unwrap_or_default());
                            if Btn::normal(keep_label(pl)).tip(tip).enabled(!opening).show(ui).clicked() {
                                self.account.keep_plan(&ctx);
                            }
                        }
                        if manageable && Btn::ghost("Manage plan").tip("Your card, receipts or cancelling, on Stripe").enabled(!opening).show(ui).clicked() {
                            self.account.manage(&ctx);
                        }
                    }
                }
            });
            // Shared links: how much is shared, and how long links last.
            if let Some(me) = &me {
                ui.add_space(14.0);
                ui_kit::divider(ui, 0.0);
                ui.add_space(10.0);
                let lasting = if me.links.never_expire { "They never stop working." } else { "Each stops working after 90 days without a view." };
                let shared = match me.links.used {
                    0 => format!("Nothing shared yet. {lasting}"),
                    used => format!("{} of {} shared, from all your computers. {lasting}", human_gb(used), human_gb(me.links.limit)),
                };
                ui.label(theme::text("Share links", 13.0, W::Medium).color(p.text));
                ui.add(egui::Label::new(theme::text(shared, 12.5, W::Regular).color(p.text3)).wrap());
            }
            ui.add_space(2.0);
        });
    }

    /// What the plan they're on costs, as they pay for it.
    fn plan_price(&self, plan: &MyPlan) -> Option<String> {
        let plans = self.account.plans.as_ref().map_or_else(known_plans, |p| p.plans.clone());
        let known = plans.into_iter().find(|p| p.key == plan.key)?;
        Some(if plan.interval == "year" { format!("{} a year", account::dollars(known.year)) } else { format!("{} a month", account::dollars(known.month)) })
    }

    /// The Plans dialog: Free, Plus and Pro side by side, monthly or yearly,
    /// and choosing one (Checkout opens in the browser), or switching to it
    /// (Stripe's page confirming the change does).
    pub(crate) fn plans_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.plans_dialog else { return };
        let (yearly, done) = (d.yearly, d.done.clone());
        self.account.want_plans(ctx);
        let plans = self.account.plans.as_ref().map_or_else(known_plans, |p| p.plans.clone());
        let buyable = self.account.plans.as_ref().is_none_or(|p| p.buyable);
        let current = self.account.plan().cloned();
        let interval = if yearly { "year" } else { "month" };
        let opening = self.account.opening();
        let mut close = false;
        let mut pick: Option<Pick> = None;
        let modal = ui_kit::dialog(ctx, "plans", 700.0, |ui| {
            let p = theme::pal(ui);
            if let Some((title, text)) = &done {
                ui_kit::dialog_title(ui, title);
                ui_kit::dialog_text(ui, text);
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
                // What it offers; the plan they're on says so by its name, as
                // does the one it changes to.
                let offer = plan.map(|pl| offer(current.as_ref(), pl, interval));
                let tag = match &offer {
                    None if current.is_none() => Some("Your plan".to_owned()),
                    Some(Offer::Theirs | Offer::Keep(_)) => Some("Your plan".to_owned()),
                    Some(Offer::Coming(day)) => Some(format!("From {day}")),
                    _ => None,
                };
                c.horizontal(|ui| {
                    ui.label(theme::text(&name, 14.5, W::Semibold).color(p.text));
                    if let Some(tag) = &tag {
                        ui.label(theme::text(tag, 12.0, W::Medium).color(p.text3));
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
                let not_yet = (!buyable).then(|| "Plans can't be bought yet".to_owned());
                let button = match (plan, offer) {
                    (Some(pl), Some(Offer::Choose)) => Some((Btn::primary(format!("Choose {}", pl.name)).locked(not_yet), Pick::Buy(pl.key.clone()))),
                    (Some(_), Some(Offer::Theirs)) => Some((Btn::normal("Manage plan").tip("Your card, receipts or cancelling, on Stripe"), Pick::Manage)),
                    (Some(_), Some(Offer::Keep(label))) => Some((Btn::normal(label), Pick::Keep)),
                    (Some(pl), Some(Offer::Switch(label, why))) => Some((Btn::normal(label).locked(why.or(not_yet)), Pick::Switch(pl.key.clone()))),
                    _ => None,
                };
                if let Some((btn, then)) = button
                    && btn.small().exact_width(b.width()).enabled(!opening).show(&mut bu).clicked()
                {
                    pick = Some(then);
                }
            }
            ui.add_space(12.0);
            if current.as_ref().is_some_and(|c| c.next.is_none()) {
                ui_kit::dialog_text(ui, "Moving up, you pay only the difference for the rest of this period. Moving down starts when the period ends.");
            }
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
            Some(Pick::Buy(key)) => self.account.buy(ctx, &key, interval),
            Some(Pick::Switch(key)) => self.account.switch(ctx, &key, interval),
            Some(Pick::Keep) => self.account.keep_plan(ctx),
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
    Switch(String),
    Keep,
    Manage,
}

/// What a plan's card offers in the Plans dialog, for the plan they're on
/// (if any), billed every `interval` (the tab shown).
#[derive(Debug, PartialEq)]
enum Offer {
    /// No plan yet: "Choose Plus".
    Choose,
    /// The plan they're on, as it is.
    Theirs,
    /// The plan they're on, changing at the end of the period: the button
    /// calling that off ("Keep Pro", "Keep yearly").
    Keep(String),
    /// What it changes to then, from that day: nothing to press.
    Coming(String),
    /// Another plan, or theirs billed the other way ("Switch to Pro",
    /// "Switch to yearly"), held back while a change waits (`Some(why)`).
    Switch(String, Option<String>),
}

fn offer(current: Option<&MyPlan>, plan: &Plan, interval: &str) -> Offer {
    let Some(c) = current else { return Offer::Choose };
    let theirs = c.key == plan.key && c.interval == interval;
    match &c.next {
        Some(_) if theirs => Offer::Keep(keep_label(c)),
        Some(n) if n.key == plan.key && n.interval == interval => Offer::Coming(account::date_of(&n.at).unwrap_or_default()),
        None if theirs => Offer::Theirs,
        next => {
            let label = if c.key == plan.key { format!("Switch to {}", billed(interval)) } else { format!("Switch to {}", plan.name) };
            let why = next.as_ref().map(|n| format!("Your plan changes on {}. Keep it first to choose another", account::date_of(&n.at).unwrap_or_default()));
            Offer::Switch(label, why)
        }
    }
}

/// The button calling off a change that waits: "Keep Pro", or "Keep yearly"
/// when only how often it's billed changes.
fn keep_label(p: &MyPlan) -> String {
    match &p.next {
        Some(n) if n.key == p.key => format!("Keep {}", billed(&p.interval)),
        _ => format!("Keep {}", p.name),
    }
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
        return ("Recording, clipping, editing, and share links that stay up while they're watched. Plans add cloud storage for your library, and links that never stop working.".into(), false);
    };
    if p.past_due {
        return ("Your last payment didn't go through. Stripe will try again: check your card under Manage plan.".into(), true);
    }
    let what = format!("{} of cloud storage, and links that never stop working.", account::storage(p.storage));
    match (p.period_end.as_deref().and_then(account::date_of), &p.next) {
        (Some(d), _) if p.cancels => (format!("{what} It ends on {d}."), false),
        (_, Some(n)) => (format!("{what} Changes to {}, {}, on {}.", n.name, billed(&n.interval), account::date_of(&n.at).unwrap_or_default()), false),
        (Some(d), None) => (format!("{what} Renews on {d}."), false),
        (None, None) => (what, false),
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
            next: None,
        }
    }

    /// Changing to `key`, billed every `interval`, at the end of the period.
    fn changing(mut p: MyPlan, key: &str, interval: &str) -> MyPlan {
        let name = if key == "pro" { "Pro" } else { "Plus" };
        p.next = Some(account::NextPlan { key: key.into(), name: name.into(), interval: interval.into(), at: "2027-11-30T12:00:00Z".into() });
        p
    }

    #[test]
    fn the_plan_row_says_what_matters_now() {
        assert!(plan_note(None).0.starts_with("Recording, clipping"));
        let renews = plan_note(Some(&plus(Some("2027-11-30T10:00:00Z"), false, false))).0;
        assert!(renews.starts_with("500 GB of cloud storage") && renews.contains("Renews on") && renews.ends_with("2027."), "{renews}");
        assert!(plan_note(Some(&plus(Some("2027-11-30T10:00:00Z"), true, false))).0.contains("It ends on"));
        let (late, warn) = plan_note(Some(&plus(None, false, true)));
        assert!(warn && late.contains("didn't go through"));
        // A change that waits says what to, and when, instead of renewing.
        let changes = plan_note(Some(&changing(plus(Some("2027-11-30T12:00:00Z"), false, false), "plus", "month"))).0;
        assert!(changes.contains("Changes to Plus, monthly, on 30 November 2027.") && !changes.contains("Renews"), "{changes}");
    }

    #[test]
    fn each_plan_offers_what_can_be_done_with_it() {
        let [plus_plan, pro_plan] = [&known_plans()[0], &known_plans()[1]];
        // No plan: choose one.
        assert_eq!(offer(None, pro_plan, "month"), Offer::Choose);
        // On Plus, yearly: it's theirs on the yearly tab, the other way on
        // the monthly one, and Pro is a switch either way.
        let on = plus(None, false, false);
        assert_eq!(offer(Some(&on), plus_plan, "year"), Offer::Theirs);
        assert_eq!(offer(Some(&on), plus_plan, "month"), Offer::Switch("Switch to monthly".into(), None));
        assert_eq!(offer(Some(&on), pro_plan, "year"), Offer::Switch("Switch to Pro".into(), None));
        // Changing to Plus, monthly at the end of the period: theirs offers
        // to keep it, the change says when, the rest wait.
        let down = changing(on.clone(), "plus", "month");
        assert_eq!(offer(Some(&down), plus_plan, "year"), Offer::Keep("Keep yearly".into()));
        assert_eq!(offer(Some(&down), plus_plan, "month"), Offer::Coming("30 November 2027".into()));
        match offer(Some(&down), pro_plan, "month") {
            Offer::Switch(label, Some(why)) => assert!(label == "Switch to Pro" && why.contains("Keep it first"), "{why}"),
            other => panic!("{other:?}"),
        }
        // To another plan: keep that plan, by name.
        assert_eq!(offer(Some(&changing(on, "pro", "month")), plus_plan, "year"), Offer::Keep("Keep Plus".into()));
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
