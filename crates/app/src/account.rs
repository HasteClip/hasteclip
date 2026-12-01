//! A HasteClip account: for a plan, and links that follow you to every
//! computer. Nothing else needs one: recording, clipping and sharing a clip
//! with a link all work signed out.
//!
//! Signing in happens in the browser (RFC 8252): the app listens at
//! `http://127.0.0.1:<port>/cb`, then opens the account site's
//! `/authorize` with that address, a PKCE challenge and a random state.
//! Once its person has signed in there, the browser comes back to the app
//! with a one-time code, which the app trades (with the secret behind the
//! challenge) for its own token, then sends the browser on to a "You're
//! signed in" page. The token is good until it goes a year unused: nothing
//! refreshes it, and only the server saying it's no good (a 401: signed out
//! from the account page, say) signs the app out. Being offline never does.
//!
//! The token is kept in the system's keychain (macOS's Keychain, Windows'
//! Credential Manager), or a file only this user can read where there's
//! none (Linux, and development builds, which would ask for the keychain
//! after every build). Who it is and their plan, as last heard, are kept
//! beside it, so the app shows them offline.
//!
//! Plans are bought in the browser too, on Stripe's Checkout: the app asks
//! the server for a Checkout page, opens it, and looks at the account every
//! few seconds until the plan shows up. Changing plan works the same way, on
//! Stripe's page confirming the change (with what's due now): a move up
//! shows up at once, a move down as what the plan changes to at the end of
//! its period, which can be called off until then ([`Account::keep_plan`]).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// The server, as the share links' (`HASTECLIP_API` points at another).
fn api() -> String {
    crate::links::api()
}

/// Whether this is the real server, not one being worked on.
fn real_server() -> bool {
    std::env::var_os("HASTECLIP_API").is_none()
}

/// The signed-in token, for the share links' requests too (see `links.rs`).
static TOKEN: RwLock<Option<String>> = RwLock::new(None);
/// Who's signed in (their email), for the share links: a link made while
/// signed in belongs to the account.
static EMAIL: RwLock<Option<String>> = RwLock::new(None);
/// The server said the token's no good (it came back 401) while sharing: the
/// app signs out at its next frame.
static LOST: AtomicBool = AtomicBool::new(false);

pub(crate) fn token() -> Option<String> {
    TOKEN.read().ok()?.clone()
}

pub(crate) fn email() -> Option<String> {
    EMAIL.read().ok()?.clone()
}

/// Tests that talk to a server: signed in with this token.
#[cfg(test)]
pub(crate) fn sign_in_for_tests(token: &str, email: &str) {
    publish(Some(&Session { token: token.into(), email: email.into() }));
}

/// The token didn't work: stop using it now (the share links go on as an
/// app that isn't signed in), and sign out at the next frame.
pub(crate) fn lost(token: &str) {
    if let Ok(mut t) = TOKEN.write()
        && t.as_deref() == Some(token)
    {
        *t = None;
        LOST.store(true, Ordering::Relaxed);
    }
}

fn publish(session: Option<&Session>) {
    if let Ok(mut t) = TOKEN.write() {
        *t = session.map(|s| s.token.clone());
    }
    if let Ok(mut e) = EMAIL.write() {
        *e = session.map(|s| s.email.clone());
    }
}

/// A plan, as the server offers it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct Plan {
    pub key: String,
    pub name: String,
    /// Bytes of cloud storage.
    pub storage: i64,
    /// US cents a month, and a year.
    pub month: i64,
    pub year: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Plans {
    pub plans: Vec<Plan>,
    /// Whether they can be bought now.
    pub buyable: bool,
}

/// Who's signed in, as the server last said.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Me {
    pub email: String,
    pub plan: Option<MyPlan>,
    pub links: MyLinks,
    /// They've been to Checkout before: there's a plan to manage.
    pub manageable: bool,
    pub account_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct MyPlan {
    pub key: String,
    pub name: String,
    /// `month` or `year`.
    pub interval: String,
    pub storage: i64,
    pub period_end: Option<String>,
    pub cancels: bool,
    pub past_due: bool,
    /// A change waiting for the end of what's paid for (a move down).
    #[serde(default)]
    pub next: Option<NextPlan>,
}

/// What a plan changes to at the end of its period.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct NextPlan {
    pub key: String,
    pub name: String,
    /// `month` or `year`.
    pub interval: String,
    /// When (RFC 3339).
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct MyLinks {
    pub used: i64,
    pub limit: i64,
    pub never_expire: bool,
}

#[derive(Clone)]
struct Session {
    token: String,
    email: String,
}

/// Signing in, while the browser's away.
pub(crate) struct SignIn {
    /// The page it opened, to open again (once it's known).
    url: Arc<std::sync::Mutex<String>>,
    done: Receiver<Result<Session, String>>,
}

impl SignIn {
    pub(crate) fn url(&self) -> Option<String> {
        self.url.lock().ok().map(|u| u.clone()).filter(|u| !u.is_empty())
    }
}

/// A Stripe page open in the browser: Checkout for a plan, or the page
/// confirming a change to one. The account is looked at every few seconds
/// until it shows (nothing's shown meanwhile; the app just switches over).
pub(crate) struct Buying {
    pub plan: String,
    /// `month` or `year`.
    pub interval: String,
    /// A change to the plan they have (else buying one).
    pub change: bool,
    pub since: Instant,
}

/// What a Stripe page is asked for: a plan, how often it's billed, and
/// whether it changes the plan they have.
struct Wanted {
    plan: String,
    interval: String,
    change: bool,
}

/// Something for the app to say or do, from [`Account::pump`].
pub(crate) enum Event {
    SignedIn(String),
    /// The server didn't take the token anymore.
    SignedOut,
    /// A plan bought here showed up.
    Bought(String),
    /// A change made here showed up: the plan, how often it's billed, and
    /// the day it starts if it waits for the end of the period.
    Changed { name: String, interval: String, from: Option<String> },
    /// The change that waited was called off: the plan, and how often it's
    /// billed, as they stay.
    Kept { name: String, interval: String },
    /// The plan's last payment didn't go through (said once, as it's found).
    PaymentFailed(String),
    Error(String),
}

/// What a request in the background came back with.
enum Reply {
    Me(Result<Me, Fail>),
    Plans(Result<Plans, String>),
    /// A Stripe page to open: Checkout or the page confirming a change (for
    /// what's wanted), or the portal.
    Page(Result<String, String>, Option<Wanted>),
    /// The change that waited, called off.
    Kept(Result<(), String>),
}

enum Fail {
    /// The token's no good: signed out.
    SignedOut,
    /// No answer, or not one that makes sense: it's asked again later.
    Offline,
}

pub(crate) struct Account {
    session: Option<Session>,
    /// Who it is and their plan, as last heard (kept on disk too).
    pub(crate) me: Option<Me>,
    pub(crate) plans: Option<Plans>,
    pub(crate) signing_in: Option<SignIn>,
    pub(crate) buying: Option<Buying>,
    /// A plan chosen while signed out (`plan`, `interval`): bought once
    /// signed in.
    pub(crate) wants: Option<(String, String)>,
    /// The server couldn't be reached the last time it was asked.
    pub(crate) offline: bool,
    /// A request running: what kind (one of each at a time).
    me_job: Option<Receiver<Reply>>,
    plans_job: Option<Receiver<Reply>>,
    page_job: Option<Receiver<Reply>>,
    keep_job: Option<Receiver<Reply>>,
    /// When the account was last looked at.
    looked: Option<Instant>,
    /// Said at the next [`Account::pump`].
    events: Vec<Event>,
    /// Whether the window was in front last frame.
    focused: bool,
}

/// How often the account's looked at: now and then, and every few seconds
/// while a Checkout page is open (for up to a quarter of an hour).
const LOOK_EVERY: Duration = Duration::from_secs(10 * 60);
const LOOK_WHILE_BUYING: Duration = Duration::from_secs(3);
const BUYING_FOR: Duration = Duration::from_secs(15 * 60);
/// How long signing in waits for the browser.
const SIGN_IN_FOR: Duration = Duration::from_secs(15 * 60);

impl Account {
    /// The account this computer was signed in to, if any.
    pub(crate) fn load() -> Self {
        let saved: Saved = saved_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let token = saved.token.clone().or_else(|| secret::load(&secret_name()));
        let session = token.zip(saved.email.clone()).map(|(token, email)| Session { token, email });
        publish(session.as_ref());
        Self {
            me: session.as_ref().and(saved.me),
            session,
            plans: None,
            signing_in: None,
            buying: None,
            wants: None,
            offline: false,
            me_job: None,
            plans_job: None,
            page_job: None,
            keep_job: None,
            looked: None,
            events: Vec::new(),
            focused: true,
        }
    }

    pub(crate) fn signed_in(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn email(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.email.as_str())
    }

    /// The plan they have, as last heard.
    pub(crate) fn plan(&self) -> Option<&MyPlan> {
        self.me.as_ref()?.plan.as_ref()
    }

    /// Start signing in: the browser opens on the account site.
    pub(crate) fn sign_in(&mut self, ctx: &egui::Context) {
        if let Some(s) = &self.signing_in {
            if let Some(url) = s.url() {
                open(ctx, url);
            }
            return;
        }
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) => return self.events.push(Event::Error(format!("Couldn't start signing in: {e}"))),
        };
        let Ok(port) = listener.local_addr().map(|a| a.port()) else { return };
        // The real server's account site is known; one being worked on says
        // where its is.
        let known = (real_server() || self.me.is_some()).then(|| self.account_url());
        let url = Arc::new(std::sync::Mutex::new(String::new()));
        let (tx, done) = std::sync::mpsc::channel();
        let (opened, ctx) = (url.clone(), ctx.clone());
        std::thread::spawn(move || {
            let base = match known.map_or_else(|| fetch_plans().map(|p| p.1), Ok) {
                Ok(base) => base,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    ctx.request_repaint();
                    return;
                }
            };
            let verifier = random(48);
            let state = random(24);
            let redirect = format!("http://127.0.0.1:{port}/cb");
            let u = url_with(
                &format!("{base}/authorize"),
                &[
                    ("redirect_uri", &redirect),
                    ("code_challenge", &challenge(&verifier)),
                    ("code_challenge_method", "S256"),
                    ("state", &state),
                    ("device", &device_name()),
                ],
            );
            if let Ok(mut o) = opened.lock() {
                o.clone_from(&u);
            }
            open(&ctx, u);
            ctx.request_repaint();
            let _ = tx.send(listen(listener, &state, &base, |code| trade(code, &verifier, &redirect)));
            ctx.request_repaint();
        });
        self.signing_in = Some(SignIn { url, done });
    }

    /// Sign this computer out (and tell the server, so the token's gone
    /// there too).
    pub(crate) fn sign_out(&mut self) {
        if let Some(s) = self.session.take() {
            std::thread::spawn(move || {
                let _ = agent().post(format!("{}/v1/auth/sign-out", api())).header("Authorization", format!("Bearer {}", s.token)).send_empty();
            });
        }
        self.forget();
    }

    fn forget(&mut self) {
        self.session = None;
        self.me = None;
        self.buying = None;
        self.wants = None;
        self.me_job = None;
        publish(None);
        secret::delete(&secret_name());
        if let Some(p) = saved_path() {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Look at the account again now (something changed elsewhere: the
    /// plan, say).
    pub(crate) fn look_now(&mut self) {
        self.looked = None;
    }

    /// The web app (clips.hasteclip.com, the shared clips' site too), where
    /// people sign in and their account page is.
    pub(crate) fn account_url(&self) -> String {
        if let Some(me) = &self.me {
            return me.account_url.clone();
        }
        if let Ok(u) = std::env::var("HASTECLIP_APP") {
            return u.trim_end_matches('/').to_owned();
        }
        "https://clips.hasteclip.com".into()
    }

    /// Buy `plan`, billed every `interval` (`month` or `year`): Checkout
    /// opens in the browser. Signed out, signing in comes first.
    pub(crate) fn buy(&mut self, ctx: &egui::Context, plan: &str, interval: &str) {
        if !self.signed_in() {
            self.wants = Some((plan.to_owned(), interval.to_owned()));
            self.sign_in(ctx);
            return;
        }
        let Some(token) = self.session.as_ref().map(|s| s.token.clone()) else { return };
        let body = serde_json::json!({ "plan": plan, "interval": interval });
        let wanted = Wanted { plan: plan.to_owned(), interval: interval.to_owned(), change: false };
        self.page_job = Some(request(ctx, Some(wanted), move |a| a.post(format!("{}/v1/billing/checkout", api())).header("Authorization", format!("Bearer {token}")).send_json(body)));
    }

    /// Change their plan to `plan`, billed every `interval`: Stripe's page
    /// confirming it opens in the browser, with what's due now (a move up:
    /// the difference for the rest of the period), or when it starts (a move
    /// down waits for the end of the period).
    pub(crate) fn switch(&mut self, ctx: &egui::Context, plan: &str, interval: &str) {
        let Some(token) = self.session.as_ref().map(|s| s.token.clone()) else { return };
        let body = serde_json::json!({ "plan": plan, "interval": interval });
        let wanted = Wanted { plan: plan.to_owned(), interval: interval.to_owned(), change: true };
        self.page_job = Some(request(ctx, Some(wanted), move |a| a.post(format!("{}/v1/billing/switch", api())).header("Authorization", format!("Bearer {token}")).send_json(body)));
    }

    /// Call off the change waiting for the end of the period: the plan goes
    /// on as it is.
    pub(crate) fn keep_plan(&mut self, ctx: &egui::Context) {
        let Some(token) = self.session.as_ref().map(|s| s.token.clone()) else { return };
        if self.keep_job.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let got = match agent().post(format!("{}/v1/billing/keep", api())).header("Authorization", format!("Bearer {token}")).send_empty() {
                Err(_) => Err(OFFLINE.to_owned()),
                Ok(r) if r.status().is_success() => Ok(()),
                Ok(mut r) => Err(error_of(&mut r)),
            };
            let _ = tx.send(Reply::Kept(got));
            ctx.request_repaint();
        });
        self.keep_job = Some(rx);
    }

    /// Stripe's page for their plan: their card, receipts, cancelling.
    pub(crate) fn manage(&mut self, ctx: &egui::Context) {
        let Some(token) = self.session.as_ref().map(|s| s.token.clone()) else { return };
        self.page_job = Some(request(ctx, None, move |a| a.post(format!("{}/v1/billing/manage", api())).header("Authorization", format!("Bearer {token}")).send_empty()));
    }

    /// A Stripe page is being asked for, or a change called off.
    pub(crate) fn opening(&self) -> bool {
        self.page_job.is_some() || self.keep_job.is_some()
    }

    /// Look at the account soon: the window came back to the front (from
    /// the account page or Stripe's, say). Not more than once a minute.
    fn look_soon(&mut self) {
        if self.looked.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
            self.looked = None;
        }
    }

    /// Ask for the plans (once, for the plans dialog).
    pub(crate) fn want_plans(&mut self, ctx: &egui::Context) {
        if self.plans.is_some() || self.plans_job.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Reply::Plans(fetch_plans().map(|p| p.0)));
            ctx.request_repaint();
        });
        self.plans_job = Some(rx);
    }

    /// Each frame: how signing in and the requests went, and looking at the
    /// account when it's time.
    pub(crate) fn pump(&mut self, ctx: &egui::Context) -> Vec<Event> {
        let mut events = std::mem::take(&mut self.events);
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.focused {
            self.look_soon();
        }
        self.focused = focused;
        if LOST.swap(false, Ordering::Relaxed) && self.session.is_some() {
            self.forget();
            events.push(Event::SignedOut);
        }
        if let Some(s) = &self.signing_in {
            match s.done.try_recv() {
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.signing_in = None,
                Ok(Err(e)) => {
                    self.signing_in = None;
                    self.wants = None;
                    if !e.is_empty() {
                        events.push(Event::Error(e));
                    }
                }
                Ok(Ok(session)) => {
                    self.signing_in = None;
                    self.keep(&session);
                    publish(Some(&session));
                    events.push(Event::SignedIn(session.email.clone()));
                    self.session = Some(session);
                    self.looked = None;
                    if let Some((plan, interval)) = self.wants.take() {
                        self.buy(ctx, &plan, &interval);
                    }
                }
            }
        }
        if let Some(rx) = &self.me_job {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.me_job = None,
                Ok(Reply::Me(r)) => {
                    self.me_job = None;
                    match r {
                        Ok(me) => {
                            self.offline = false;
                            if let Some(e) = self.buying.as_ref().and_then(|b| arrived(b, me.plan.as_ref())) {
                                events.push(e);
                                self.buying = None;
                            }
                            let was_late = self.me.as_ref().and_then(|m| m.plan.as_ref()).is_some_and(|p| p.past_due);
                            if let Some(p) = me.plan.as_ref().filter(|p| p.past_due && !was_late) {
                                events.push(Event::PaymentFailed(p.name.clone()));
                            }
                            if self.me.as_ref() != Some(&me) {
                                self.me = Some(me);
                                if let Some(s) = self.session.clone() {
                                    self.keep(&s);
                                }
                            }
                        }
                        Err(Fail::SignedOut) => {
                            self.forget();
                            events.push(Event::SignedOut);
                        }
                        Err(Fail::Offline) => self.offline = true,
                    }
                }
                Ok(_) => self.me_job = None,
            }
        }
        if let Some(rx) = &self.plans_job {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Reply::Plans(Ok(p))) => {
                    self.plans = Some(p);
                    self.plans_job = None;
                }
                Ok(_) | Err(TryRecvError::Disconnected) => self.plans_job = None,
            }
        }
        if let Some(rx) = &self.page_job {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Reply::Page(Ok(url), wanted)) => {
                    self.page_job = None;
                    open(ctx, url);
                    if let Some(w) = wanted {
                        self.buying = Some(Buying { plan: w.plan, interval: w.interval, change: w.change, since: Instant::now() });
                        self.looked = None;
                    }
                }
                Ok(Reply::Page(Err(e), _)) => {
                    self.page_job = None;
                    events.push(Event::Error(e));
                }
                Ok(_) | Err(TryRecvError::Disconnected) => self.page_job = None,
            }
        }
        if let Some(rx) = &self.keep_job {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Reply::Kept(Ok(()))) => {
                    self.keep_job = None;
                    // The server wrote it down before it answered: shown at
                    // once, and the account looked at again (not trusting a
                    // look that was already on its way).
                    if let Some(p) = self.me.as_mut().and_then(|m| m.plan.as_mut()) {
                        p.next = None;
                        events.push(Event::Kept { name: p.name.clone(), interval: p.interval.clone() });
                    }
                    self.me_job = None;
                    self.looked = None;
                }
                Ok(Reply::Kept(Err(e))) => {
                    self.keep_job = None;
                    events.push(Event::Error(e));
                }
                Ok(_) | Err(TryRecvError::Disconnected) => self.keep_job = None,
            }
        }
        if self.buying.as_ref().is_some_and(|b| b.since.elapsed() > BUYING_FOR) {
            self.buying = None;
        }
        let every = if self.buying.is_some() { LOOK_WHILE_BUYING } else { LOOK_EVERY };
        if let Some(s) = &self.session
            && self.me_job.is_none()
            && self.looked.is_none_or(|t| t.elapsed() >= every)
        {
            self.looked = Some(Instant::now());
            let token = s.token.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Reply::Me(fetch_me(&token)));
                ctx.request_repaint();
            });
            self.me_job = Some(rx);
        }
        if self.buying.is_some() || self.signing_in.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        events
    }

    /// Keep who's signed in: the token in the keychain (or the file, where
    /// there's none), who it is and their plan in the file.
    fn keep(&self, s: &Session) {
        let in_keychain = secret::save(&secret_name(), &s.token);
        let saved = Saved { token: (!in_keychain).then(|| s.token.clone()), email: Some(s.email.clone()), me: self.me.clone() };
        if let Some(p) = saved_path() {
            write_private(&p, &serde_json::to_vec_pretty(&saved).unwrap_or_default());
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    /// Here only where it can't go in the keychain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    email: Option<String>,
    #[serde(default)]
    me: Option<Me>,
}

/// Where who's signed in is kept. Another server (`HASTECLIP_API`) gets a
/// file of its own, as its share links do.
fn saved_path() -> Option<PathBuf> {
    // Dev aid: `HASTECLIP_ACCOUNT_FILE=<file>` signs a test instance in (or
    // out) apart from the computer's own.
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("HASTECLIP_ACCOUNT_FILE") {
        return Some(PathBuf::from(p));
    }
    let name = if real_server() { "account.json" } else { "account-dev.json" };
    dirs::config_dir().map(|d| d.join("hasteclip").join(name))
}

fn secret_name() -> String {
    if real_server() { "session".into() } else { "session-dev".into() }
}

/// Write a file only this user can read.
fn write_private(path: &std::path::Path, bytes: &[u8]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)
    };
    #[cfg(not(unix))]
    let file = std::fs::File::create(&tmp);
    let written = file.and_then(|mut f| f.write_all(bytes));
    if written.is_err() || std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).build().into()
}

/// The server's own words for what went wrong (`{"error": "…"}`).
fn error_of(res: &mut ureq::http::Response<ureq::Body>) -> String {
    #[derive(Deserialize)]
    struct E {
        error: String,
    }
    let status = res.status();
    res.body_mut().read_json::<E>().map(|e| e.error.trim_end_matches('.').to_owned()).unwrap_or_else(|_| format!("the server answered {status}"))
}

const OFFLINE: &str = "HasteClip's server can't be reached. Check your connection";

/// Ask for a Stripe page (`{"url": …}`) in the background.
fn request(ctx: &egui::Context, wanted: Option<Wanted>, send: impl FnOnce(&ureq::Agent) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> + Send + 'static) -> Receiver<Reply> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        #[derive(Deserialize)]
        struct Page {
            url: String,
        }
        let got = match send(&agent()) {
            Err(_) => Err(OFFLINE.to_owned()),
            Ok(mut r) if r.status().is_success() => r.body_mut().read_json::<Page>().map(|p| p.url).map_err(|e| e.to_string()),
            Ok(mut r) => Err(error_of(&mut r)),
        };
        let _ = tx.send(Reply::Page(got, wanted));
        ctx.request_repaint();
    });
    rx
}

/// What a plan bought or changed here coming through says, if `plan` (as
/// the server says it is now) has it: on it now, or changing to it at the
/// end of the period.
fn arrived(b: &Buying, plan: Option<&MyPlan>) -> Option<Event> {
    let p = plan?;
    if p.key == b.plan && p.interval == b.interval {
        return Some(if b.change { Event::Changed { name: p.name.clone(), interval: p.interval.clone(), from: None } } else { Event::Bought(p.name.clone()) });
    }
    let n = p.next.as_ref().filter(|n| b.change && n.key == b.plan && n.interval == b.interval)?;
    Some(Event::Changed { name: n.name.clone(), interval: n.interval.clone(), from: Some(date_of(&n.at).unwrap_or_default()) })
}

fn fetch_me(token: &str) -> Result<Me, Fail> {
    let mut res = agent().get(format!("{}/v1/me", api())).header("Authorization", format!("Bearer {token}")).call().map_err(|_| Fail::Offline)?;
    if res.status() == 401 {
        return Err(Fail::SignedOut);
    }
    if !res.status().is_success() {
        return Err(Fail::Offline);
    }
    res.body_mut().read_json().map_err(|_| Fail::Offline)
}

/// The plans, and the account site's address.
fn fetch_plans() -> Result<(Plans, String), String> {
    let mut res = agent().get(format!("{}/v1/plans", api())).call().map_err(|_| OFFLINE.to_owned())?;
    if !res.status().is_success() {
        return Err(error_of(&mut res));
    }
    #[derive(Deserialize)]
    struct Got {
        plans: Vec<Plan>,
        buyable: bool,
        account_url: String,
    }
    let g: Got = res.body_mut().read_json().map_err(|e| e.to_string())?;
    Ok((Plans { plans: g.plans, buyable: g.buyable }, g.account_url))
}

/// Wait for the browser to come back, then `trade` its code for the token.
/// The browser is sent on to the account site's page saying how it went.
/// Given up on after a while (nobody came back).
fn listen(listener: TcpListener, state: &str, account_url: &str, trade: impl FnOnce(&str) -> Result<Session, String>) -> Result<Session, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        if started.elapsed() > SIGN_IN_FOR {
            return Err("Signing in took too long. Click Sign in to try again.".into());
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Some(query) = read_request(&mut stream) else {
            respond(&mut stream, "404 Not Found", None);
            continue;
        };
        // Not for this sign-in (an old tab, or something else on the
        // computer): it waits on.
        if param(&query, "state").as_deref() != Some(state) {
            respond(&mut stream, "400 Bad Request", None);
            continue;
        }
        let Some(code) = param(&query, "code") else {
            respond(&mut stream, "302 Found", Some(&format!("{account_url}/done?failed=1")));
            return Err("Signing in didn't finish. Click Sign in to try again.".into());
        };
        let traded = trade(&code);
        let to = if traded.is_ok() { format!("{account_url}/done") } else { format!("{account_url}/done?failed=1") };
        respond(&mut stream, "302 Found", Some(&to));
        return traded;
    }
}

/// The request's query, if it's a GET of `/cb`.
fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf);
    let target = head.lines().next()?.strip_prefix("GET ")?.split(' ').next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    (path == "/cb").then(|| query.to_owned())
}

fn respond(stream: &mut TcpStream, status: &str, location: Option<&str>) {
    let location = location.map(|l| format!("Location: {l}\r\n")).unwrap_or_default();
    let _ = stream.write_all(format!("HTTP/1.1 {status}\r\n{location}Content-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n").as_bytes());
    let _ = stream.flush();
}

/// A query's value, percent-decoded.
fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| percent_decode(v))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Trade the one-time code for the token. The token this app shared clips
/// with before goes along, so they join the account (and it's of no more
/// use here).
fn trade(code: &str, verifier: &str, redirect: &str) -> Result<Session, String> {
    let uploader = crate::links::anonymous_token();
    let body = serde_json::json!({ "code": code, "code_verifier": verifier, "redirect_uri": redirect, "uploader_token": uploader });
    let mut res = agent().post(format!("{}/v1/auth/token", api())).send_json(body).map_err(|_| OFFLINE.to_owned())?;
    if !res.status().is_success() {
        return Err(error_of(&mut res));
    }
    #[derive(Deserialize)]
    struct Got {
        token: String,
        email: String,
    }
    let got: Got = res.body_mut().read_json().map_err(|e| e.to_string())?;
    if uploader.is_some() {
        crate::links::forget_anonymous_token();
    }
    Ok(Session { token: got.token, email: got.email })
}

/// `base?a=1&b=2`, the values encoded.
fn url_with(base: &str, pairs: &[(&str, &str)]) -> String {
    let q: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={}", percent_encode(v))).collect();
    format!("{base}?{}", q.join("&"))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Random letters and digits (from the system's randomness, by way of
/// UUIDs).
fn random(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for b in uuid::Uuid::new_v4().into_bytes() {
            // 62 doesn't divide 256: the top few values would make some
            // letters likelier, so they're skipped.
            if (b as usize) < 248 && out.len() < len {
                out.push(ALPHABET[b as usize % 62] as char);
            }
        }
    }
    out
}

/// PKCE's S256 challenge for a verifier.
fn challenge(verifier: &str) -> String {
    use sha2::Digest;
    base64url(&sha2::Sha256::digest(verifier.as_bytes()))
}

fn base64url(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// What the account page calls this computer ("HasteClip on …"): its own
/// name, like "Mikael's MacBook Pro", or what kind it is.
fn device_name() -> String {
    computer_name().filter(|n| !n.is_empty()).unwrap_or_else(|| {
        let kind = if cfg!(target_os = "macos") {
            "a Mac"
        } else if cfg!(windows) {
            "a Windows PC"
        } else {
            "a Linux computer"
        };
        kind.to_owned()
    })
}

fn computer_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("scutil").args(["--get", "ComputerName"]).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").ok()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_owned()).or_else(|| std::env::var("HOSTNAME").ok())
    }
}

/// Open `url` in the browser. Development builds: `HASTECLIP_DEV_BROWSER`
/// names a program to open it with instead (a headless browser checking
/// signing in and buying, without the person's own browser popping up).
pub(crate) fn open(ctx: &egui::Context, url: String) {
    #[cfg(debug_assertions)]
    if let Some(program) = std::env::var_os("HASTECLIP_DEV_BROWSER") {
        if let Err(e) = std::process::Command::new(program).arg(&url).spawn() {
            log::warn!("HASTECLIP_DEV_BROWSER: {e}");
        }
        return;
    }
    ctx.open_url(egui::OpenUrl::new_tab(url));
}

/// `monthly` or `yearly`: how often a plan's billed.
pub(crate) fn billed(interval: &str) -> &'static str {
    if interval == "year" { "yearly" } else { "monthly" }
}

/// When a plan renews or ends, as a date: "30 November 2027".
pub(crate) fn date_of(rfc3339: &str) -> Option<String> {
    let t = chrono::DateTime::parse_from_rfc3339(rfc3339).ok()?;
    Some(t.with_timezone(&chrono::Local).format("%-d %B %Y").to_string())
}

/// When, from an RFC 3339 time.
pub(crate) fn time_of(rfc3339: &str) -> Option<SystemTime> {
    let t = chrono::DateTime::parse_from_rfc3339(rfc3339).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(t.timestamp()).ok()?))
}

/// `$5`, `$4.17`.
pub(crate) fn dollars(cents: i64) -> String {
    if cents % 100 == 0 { format!("${}", cents / 100) } else { format!("${}.{:02}", cents / 100, cents % 100) }
}

/// `500 GB`, `1 TB`.
pub(crate) fn storage(bytes: i64) -> String {
    const TB: i64 = 1_000_000_000_000;
    if bytes >= TB && bytes % TB == 0 { format!("{} TB", bytes / TB) } else { format!("{} GB", bytes / 1_000_000_000) }
}

/// The token in the system's keychain. Each says whether it worked; where
/// it doesn't (or there's none), the token goes in the file instead.
mod secret {
    #[cfg(any(target_os = "macos", windows))]
    const SERVICE: &str = "HasteClip";

    /// Development builds use the file: a new build is a new app to the
    /// keychain, which would ask to let it in after every build.
    #[cfg(any(target_os = "macos", windows))]
    fn usable() -> bool {
        !cfg!(debug_assertions) || std::env::var_os("HASTECLIP_KEYCHAIN").is_some()
    }

    #[cfg(target_os = "macos")]
    pub fn save(name: &str, token: &str) -> bool {
        usable() && security_framework::passwords::set_generic_password(SERVICE, name, token.as_bytes()).is_ok()
    }

    #[cfg(target_os = "macos")]
    pub fn load(name: &str) -> Option<String> {
        if !usable() {
            return None;
        }
        let b = security_framework::passwords::get_generic_password(SERVICE, name).ok()?;
        String::from_utf8(b).ok()
    }

    #[cfg(target_os = "macos")]
    pub fn delete(name: &str) {
        if usable() {
            let _ = security_framework::passwords::delete_generic_password(SERVICE, name);
        }
    }

    #[cfg(windows)]
    fn target(name: &str) -> Vec<u16> {
        format!("{SERVICE}/{name}").encode_utf16().chain(Some(0)).collect()
    }

    #[cfg(windows)]
    pub fn save(name: &str, token: &str) -> bool {
        use windows::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW};
        if !usable() {
            return false;
        }
        let mut target = target(name);
        let mut user: Vec<u16> = "HasteClip".encode_utf16().chain(Some(0)).collect();
        let mut blob = token.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: windows::core::PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: windows::core::PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: every pointer in `cred` points into a buffer that lives
        // past the call.
        unsafe { CredWriteW(&cred, 0).is_ok() }
    }

    #[cfg(windows)]
    pub fn load(name: &str) -> Option<String> {
        use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};
        if !usable() {
            return None;
        }
        let target = target(name);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated; what CredReadW hands back is
        // read, then freed with CredFree.
        unsafe {
            CredReadW(windows::core::PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut found).ok()?;
            let c = &*found;
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
            CredFree(found as *const std::ffi::c_void);
            String::from_utf8(bytes).ok()
        }
    }

    #[cfg(windows)]
    pub fn delete(name: &str) {
        use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
        if usable() {
            let target = target(name);
            // SAFETY: `target` is NUL-terminated.
            unsafe {
                let _ = CredDeleteW(windows::core::PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None);
            }
        }
    }

    /// Linux: no keychain every desktop has, so the file (as the share
    /// links' token is).
    #[cfg(target_os = "linux")]
    pub fn save(_name: &str, _token: &str) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    pub fn load(_name: &str) -> Option<String> {
        None
    }

    #[cfg(target_os = "linux")]
    pub fn delete(_name: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc() {
        // RFC 7636, appendix B.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn base64url_has_no_padding() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn random_is_letters_and_digits() {
        let a = random(48);
        assert_eq!(a.len(), 48);
        assert!(a.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_ne!(a, random(48));
    }

    #[test]
    fn queries_are_read_and_written() {
        assert_eq!(param("code=abc&state=x%20y", "state").as_deref(), Some("x y"));
        assert_eq!(param("code=abc", "state"), None);
        assert_eq!(percent_decode("a%2Fb+c%"), "a/b c%");
        let u = url_with("http://x/authorize", &[("redirect_uri", "http://127.0.0.1:5/cb"), ("device", "Ana's Mac")]);
        assert_eq!(u, "http://x/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Fcb&device=Ana%27s%20Mac");
    }

    #[test]
    fn the_browser_comes_back_and_is_sent_on() {
        // Something else asks first (and an old tab with another state),
        // then the browser with the code: the trade fails, and the browser
        // is told so.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ask = move |path: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
            let mut answer = String::new();
            let _ = s.read_to_string(&mut answer);
            answer
        };
        let client = std::thread::spawn(move || {
            let favicon = ask("/favicon.ico");
            let stale = ask("/cb?code=x&state=old");
            let ours = ask("/cb?code=x&state=s1");
            (favicon, stale, ours)
        });
        let got = listen(listener, "s1", "http://account", |code| {
            assert_eq!(code, "x");
            Err("no server".into())
        });
        let (favicon, stale, ours) = client.join().unwrap();
        assert!(favicon.starts_with("HTTP/1.1 404"), "{favicon}");
        assert!(stale.starts_with("HTTP/1.1 400"), "{stale}");
        assert!(ours.contains("Location: http://account/done?failed=1"), "{ours}");
        assert!(got.is_err());
    }

    #[test]
    fn money_and_storage_read_plainly() {
        assert_eq!(dollars(500), "$5");
        assert_eq!(dollars(417), "$4.17");
        assert_eq!(storage(500_000_000_000), "500 GB");
        assert_eq!(storage(1_000_000_000_000), "1 TB");
        assert_eq!(date_of("2027-11-30T10:00:00Z").map(|d| d.ends_with("2027")), Some(true));
    }

    #[test]
    fn a_plan_bought_or_changed_here_is_seen_when_it_arrives() {
        let plan = |key: &str, interval: &str, next: Option<(&str, &str)>| MyPlan {
            key: key.into(),
            name: if key == "pro" { "Pro".into() } else { "Plus".into() },
            interval: interval.into(),
            storage: 0,
            period_end: None,
            cancels: false,
            past_due: false,
            next: next.map(|(k, i)| NextPlan { key: k.into(), name: "Plus".into(), interval: i.into(), at: "2027-11-30T12:00:00Z".into() }),
        };
        let wanting = |key: &str, interval: &str, change: bool| Buying { plan: key.into(), interval: interval.into(), change, since: Instant::now() };
        // Bought: the plan, billed as chosen.
        assert!(matches!(arrived(&wanting("plus", "year", false), Some(&plan("plus", "year", None))), Some(Event::Bought(n)) if n == "Plus"));
        assert!(arrived(&wanting("plus", "year", false), Some(&plan("plus", "month", None))).is_none(), "billed the other way");
        assert!(arrived(&wanting("plus", "year", false), None).is_none());
        // Changed now (a move up), or at the end of the period (a move down).
        assert!(matches!(arrived(&wanting("pro", "month", true), Some(&plan("pro", "month", None))), Some(Event::Changed { from: None, .. })));
        let later = arrived(&wanting("plus", "month", true), Some(&plan("pro", "month", Some(("plus", "month")))));
        assert!(matches!(later, Some(Event::Changed { from: Some(d), .. }) if d.ends_with("2027")));
        // Not yet.
        assert!(arrived(&wanting("plus", "month", true), Some(&plan("pro", "month", None))).is_none());
    }
}
