//! The connection to the running HasteClip (its `docs/control.md`): a TCP
//! socket on this computer, one JSON object a line. It's opened again by
//! itself whenever HasteClip comes and goes.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

const PORT: u16 = 52131;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Named {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub in_scene: bool,
    pub on: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Sound {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub on: bool,
    pub muted: bool,
    pub db: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct State {
    pub clipping: bool,
    pub recording: bool,
    pub streaming: bool,
    pub recording_secs: f64,
    pub stream_secs: f64,
    pub clip_secs: f64,
    pub can_screenshot: bool,
    pub can_stream: bool,
    pub scene: u64,
    pub scenes: Vec<Named>,
    pub preset: u64,
    pub presets: Vec<Named>,
    pub sources: Vec<Source>,
    pub sounds: Vec<Sound>,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// HasteClip said no to something, and why (its words).
    Refused(String),
    Lost,
}

#[derive(Default)]
struct Shared {
    /// `None` while HasteClip isn't there.
    state: Option<State>,
    out: Option<TcpStream>,
    /// Which connection `out` is, counted.
    connection: u64,
    next_id: u64,
    /// Who waits for the answer to what they asked, by its number.
    waiting: HashMap<u64, Sender<Value>>,
}

pub struct Client {
    shared: Arc<Mutex<Shared>>,
    events: Receiver<Event>,
}

impl Client {
    /// `wake` is called whenever something changed.
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        Self::start_on(PORT, wake)
    }

    fn start_on(port: u16, wake: impl Fn() + Send + 'static) -> Self {
        let shared: Arc<Mutex<Shared>> = Default::default();
        let (tx, events) = channel();
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                loop {
                    let _ = serve(port, &theirs, &tx, &wake);
                    let was = {
                        let mut s = theirs.lock().unwrap();
                        s.out = None;
                        s.waiting.clear();
                        s.state.take().is_some()
                    };
                    if was {
                        let _ = tx.send(Event::Lost);
                        wake();
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            })
            .expect("spawn control");
        Self { shared, events }
    }

    pub fn state(&self) -> Option<State> {
        self.shared.lock().unwrap().state.clone()
    }

    pub fn event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// Ask for something; `false` if HasteClip isn't there to be asked.
    pub fn ask(&self, request: Value) -> bool {
        self.asker().ask(request)
    }

    /// Ask for something, and hear what the answer is (nothing, if HasteClip
    /// goes).
    pub fn ask_back(&self, mut request: Value) -> Option<Receiver<Value>> {
        let mut s = self.shared.lock().unwrap();
        let (tx, answer) = channel();
        let sent = s.send(&mut request);
        let id = s.next_id;
        sent.then(|| {
            s.waiting.insert(id, tx);
            answer
        })
    }

    pub fn asker(&self) -> Asker {
        Asker(self.shared.clone())
    }
}

/// A way to ask from another thread.
pub struct Asker(Arc<Mutex<Shared>>);

impl Shared {
    fn send(&mut self, request: &mut Value) -> bool {
        self.next_id += 1;
        request["id"] = json!(self.next_id);
        let line = format!("{request}\n");
        self.out.as_mut().is_some_and(|o| o.write_all(line.as_bytes()).is_ok())
    }
}

impl Asker {
    /// Ask for something; `false` if HasteClip isn't there to be asked.
    pub fn ask(&self, mut request: Value) -> bool {
        let mut s = self.0.lock().unwrap();
        s.send(&mut request)
    }
}

/// HasteClip 0.10.0 on Windows hangs up on whoever's quiet for 5 seconds (it
/// means to only until the hello), so an empty line, which it skips, goes
/// out more often than that.
const QUIET: Duration = Duration::from_secs(2);

/// Make `s` the connection asked on, and keep it from going quiet for as
/// long as it's that.
fn keep_awake(shared: &Arc<Mutex<Shared>>, s: TcpStream) -> &Mutex<Shared> {
    let theirs = shared.clone();
    let connection = {
        let mut now = theirs.lock().unwrap();
        now.out = Some(s);
        now.connection += 1;
        now.connection
    };
    let _ = std::thread::Builder::new().name("control awake".into()).spawn(move || {
        loop {
            std::thread::sleep(QUIET);
            let mut s = theirs.lock().unwrap();
            if s.connection != connection || !s.out.as_mut().is_some_and(|o| o.write_all(b"\n").is_ok()) {
                return;
            }
        }
    });
    shared
}

fn serve(port: u16, shared: &Arc<Mutex<Shared>>, tx: &Sender<Event>, wake: &impl Fn()) -> std::io::Result<()> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(1))?;
    s.set_nodelay(true)?;
    // Asking never holds the interface up for long, whatever HasteClip does.
    s.set_write_timeout(Some(Duration::from_millis(300)))?;
    s.write_all(b"ctrl{\"hello\":2,\"client\":\"HasteClip overlay\"}\n")?;
    let lines = BufReader::new(s.try_clone()?);
    let shared = keep_awake(shared, s);
    for line in lines.lines() {
        let Ok(mut msg) = serde_json::from_str::<Value>(&line?) else { continue };
        if let Some(state) = msg.get_mut("state") {
            if let Ok(state) = serde_json::from_value(state.take()) {
                shared.lock().unwrap().state = Some(state);
                wake();
            }
        } else if let Some(to) = msg["reply"].as_u64().and_then(|id| shared.lock().unwrap().waiting.remove(&id)) {
            let _ = to.send(msg);
        } else if msg.get("reply").is_some() && msg["ok"] == false {
            let _ = tx.send(Event::Refused(msg["why"].as_str().unwrap_or("?").to_owned()));
            wake();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let t = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(t.elapsed() < Duration::from_secs(8), "nothing came");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn talks_and_comes_back() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = Client::start_on(l.local_addr().unwrap().port(), || {});
        let accept = || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut hello = String::new();
            r.read_line(&mut hello).unwrap();
            assert!(hello.starts_with("ctrl{\"hello\":2"), "{hello}");
            (s, r)
        };
        let (mut s, mut r) = accept();
        // Fields it doesn't know, and ones left out, are fine.
        s.write_all(b"{\"hello\":2}\n{\"state\":{\"clipping\":true,\"new\":1,\"sounds\":[{\"id\":\"a\",\"db\":-6}]}}\n").unwrap();
        let st = until(|| c.state());
        assert!(st.clipping && !st.recording && st.sounds[0].db == -6.0);
        assert!(c.ask(json!({"do": "save_clip", "secs": 30})));
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        let asked: Value = serde_json::from_str(&line).unwrap();
        assert_eq!((asked["do"].as_str(), asked["secs"].as_u64(), asked["id"].as_u64()), (Some("save_clip"), Some(30), Some(1)));
        s.write_all(b"{\"reply\":1,\"ok\":false,\"why\":\"Clipping isn't on\"}\n").unwrap();
        assert_eq!(until(|| c.event()), Event::Refused("Clipping isn't on".into()));
        // An answer that's waited for goes to whoever asked, and only there.
        let answer = c.ask_back(json!({"do": "look_back", "secs": 15})).unwrap();
        s.write_all(b"{\"reply\":2,\"ok\":false,\"why\":\"Not understood\"}\n").unwrap();
        let answer = until(|| answer.try_recv().ok());
        assert!(answer["why"] == "Not understood" && c.event().is_none());
        line.clear();
        r.read_line(&mut line).unwrap();
        // Nothing asked: an empty line all the same, before HasteClip hangs up.
        r.get_ref().set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        line.clear();
        r.read_line(&mut line).unwrap();
        assert_eq!(line, "\n");
        // HasteClip closes, then starts again.
        s.shutdown(std::net::Shutdown::Both).unwrap();
        drop((s, r));
        assert_eq!(until(|| c.event()), Event::Lost);
        assert!(c.state().is_none() && !c.ask(json!({"do": "mark"})));
        let (mut s, _r) = accept();
        s.write_all(b"{\"state\":{\"recording\":true}}\n").unwrap();
        assert!(until(|| c.state()).recording);
    }
}
