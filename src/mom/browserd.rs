//! The MyOpenMath helper as a server, for the web app: a headless Chrome per teacher, streamed to a
//! panel in the page, which the teacher can watch and take over at any time (modelled on T3 Code's
//! server browser).
//!
//! One WebSocket per viewer at `/browser?token=…`. Binary messages to the viewer are frames: 8 bytes
//! (the page's CSS width and height as f32, little-endian) and an image; the viewer sends `ack` for
//! the next one, so only one frame is ever in flight. Text messages are JSON:
//!
//! - viewer → server: `hello {width,height,dpr}`, `resize {width,height,dpr}`, `ack`, `mouse {kind,x,y,button,clicks}`,
//!   `wheel {x,y,dx,dy}`, `key {key,down,modifiers}`, `text {text}`, `take`, `release`,
//!   `courses`, `assessments {cid}`, `add {cid,aid,question,save}`, `end`.
//! - server → viewer: `capacity` when all slots are occupied, `sessionEnded` on shutdown.
//! - server → viewer: `control {controller}` ("you", "helper" or "nobody"), `status {line}`,
//!   `courses {list}`, `assessments {cid,list}`, `added {ok,message}`, `error {message}`.
//!
//! Control: the helper's steps only act while it holds control. "Take control" stops it at its next
//! step; "Release control" lets it go on. When MyOpenMath needs signing in, control goes to the
//! teacher, and the helper continues after explicit handback and verification. Each
//! session has its own temporary Chrome profile. Publication records are keyed separately so
//! retries can recover a save across browser sessions.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::Message;

use super::chrome::Chrome;
use super::livecdp::LiveTab;
use super::poster::{self, Added, Page};
use super::MomQuestion;

/// Who may act on the page.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Controller { Nobody, You, Helper }

impl Controller {
    fn name(self) -> &'static str {
        match self { Controller::Nobody => "nobody", Controller::You => "you", Controller::Helper => "helper" }
    }
}

/// One teacher's browser.
struct Session {
    chrome: Mutex<Option<Chrome>>,
    tab: Mutex<Option<LiveTab>>,
    login_popup: Mutex<Option<LiveTab>>,
    control: Mutex<Controller>,
    /// Where status lines and results go: the current viewer's outbox.
    viewer: Mutex<ViewerState>,
    ending: AtomicBool,
    last_status: Mutex<Option<Value>>,
    last_result: Mutex<Option<Value>>,
    awaiting_login: AtomicBool,
    continue_login: AtomicBool,
    stop: AtomicBool,
    /// A helper job is running.
    busy: Mutex<bool>,
    profile: Mutex<Option<tempfile::TempDir>>,
    publication_owner: String,
}

struct ViewerState {
    connection: Option<(u64, Sender<String>)>,
    last_input: Instant,
}

impl Session {
    fn say(&self, v: Value) {
        match v["type"].as_str() {
            Some("status") => *self.last_status.lock().unwrap() = Some(v.clone()),
            Some("courses" | "assessments" | "added" | "error") => {
                *self.last_result.lock().unwrap() = Some(v.clone());
            }
            _ => {}
        }
        if let Some((_, tx)) = self.viewer.lock().ok().and_then(|v| v.connection.clone()) { let _ = tx.send(v.to_string()); }
    }
    fn status(&self, line: &str) { self.say(json!({"type": "status", "line": line})); }
    fn set_control(&self, c: Controller) {
        if let Ok(mut g) = self.control.lock() { *g = c; }
        self.say(json!({"type": "control", "controller": c.name()}));
    }
    fn controller(&self) -> Controller { self.control.lock().map(|c| *c).unwrap_or(Controller::Nobody) }

    /// The tab, starting Chrome if needed.
    fn tab(&self) -> Result<LiveTab, String> {
        let mut t = self.tab.lock().map_err(|_| "lock")?;
        if self.ending.load(Ordering::Acquire) { return Err("The browser session ended.".into()); }
        if let Some(tab) = t.as_ref().filter(|t| t.alive()) { return Ok(tab.clone()); }
        let mut c = self.chrome.lock().map_err(|_| "lock")?;
        if !c.as_mut().is_some_and(|c| c.alive()) {
            if let Some(previous) = c.take() { previous.close(); }
            let profile = self.profile.lock().map_err(|_| "lock")?;
            let profile = profile.as_ref().ok_or("The browser profile closed.")?;
            *c = Some(Chrome::launch_server(profile.path())?);
        }
        let tab = LiveTab::connect(&c.as_ref().unwrap().tab_url()?)?;
        // Present as the ordinary Chrome it is, not "HeadlessChrome": some sign-in pages refuse that.
        if let Ok(Value::String(ua)) = tab.eval("navigator.userAgent") {
            let _ = tab.call("Emulation.setUserAgentOverride", json!({"userAgent": ua.replace("HeadlessChrome", "Chrome")}));
        }
        *t = Some(tab.clone());
        Ok(tab)
    }

    fn end(&self) {
        self.ending.store(true, Ordering::Release);
        self.stop.store(true, Ordering::Release);
    }

    fn shutdown(&self) {
        let mut tab = self.tab.lock().unwrap();
        let chrome = self.chrome.lock().unwrap().take();
        *tab = None;
        drop(tab);
        *self.login_popup.lock().unwrap() = None;
        if let Some(chrome) = chrome { chrome.close(); }
        if let Some(profile) = self.profile.lock().unwrap().take() {
            if let Err(error) = profile.close() { eprintln!("Could not remove the temporary MyOpenMath profile: {error}"); }
        }
    }
}

/// The helper's steps on the page; acting waits while the teacher has control.
struct Gated { tab: LiveTab, session: Arc<Session>, before_save: bool }

impl Gated {
    fn wait_turn(&self) -> Result<(), String> {
        if self.wait_turn_or_stop(self.before_save.then_some(&self.session.stop))? {
            Ok(())
        } else {
            Err("Stopped before saving. Nothing was added to MyOpenMath.".into())
        }
    }

    fn wait_turn_or_stop(&self, stop: Option<&AtomicBool>) -> Result<bool, String> {
        let mut told = false;
        loop {
            if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) { return Ok(false); }
            if self.session.ending.load(Ordering::Acquire) { return Err("The browser session ended.".into()); }
            match self.session.controller() {
                Controller::Helper => return Ok(true),
                Controller::Nobody => { self.session.set_control(Controller::Helper); return Ok(true); }
                Controller::You => {
                    if !told { self.session.status("Paused while you have control. Press Release control and the helper goes on."); told = true; }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            if !self.tab.alive() { return Err("The browser closed".into()); }
        }
    }
}

impl Page for Gated {
    fn navigate(&mut self, url: &str) -> Result<(), String> { self.wait_turn()?; self.tab.navigate(url) }
    fn eval(&mut self, js: &str) -> Result<Value, String> { self.wait_turn()?; self.tab.eval(js) }
    // Watching (waiting for a save, a sign-in) never needs control.
    fn wait_for(&mut self, cond: &str, limit: Duration) -> Result<bool, String> { self.tab.wait_for(cond, limit) }
    fn url(&mut self) -> String { self.tab.url() }
    fn click_save(&mut self, js: &str, stop: &AtomicBool) -> Result<Option<Value>, String> {
        loop {
            if !self.wait_turn_or_stop(Some(stop))? { return Ok(None); }
            let controller = self.session.control.lock().map_err(|_| "lock")?;
            if *controller == Controller::Helper {
                let result = self.tab.click_save(js, stop);
                self.before_save = false;
                return result;
            }
        }
    }
}

struct Sessions {
    active: Mutex<HashMap<String, Arc<Session>>>,
    limit: usize,
    reconnect_grace: Duration,
    idle_timeout: Duration,
}

impl Sessions {
    fn attach(&self, token: &str, viewer_id: u64, tx: Sender<String>) -> Result<Option<Viewer>, String> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ("dad-browser", token).hash(&mut h);
        let key = format!("{:016x}", h.finish());
        let mut active = self.active.lock().unwrap();
        let session = if let Some(session) = active.get(&key) {
            session.clone()
        } else {
            if active.len() >= self.limit { return Ok(None); }
            let profile = tempfile::Builder::new().prefix("dad-mom-").tempdir()
                .map_err(|e| format!("Could not create a temporary browser profile: {e}"))?;
            let session = Arc::new(Session {
                chrome: Mutex::new(None), tab: Mutex::new(None), login_popup: Mutex::new(None),
                control: Mutex::new(Controller::Nobody), busy: Mutex::new(false),
                viewer: Mutex::new(ViewerState { connection: None, last_input: Instant::now() }),
                last_status: Mutex::new(None), last_result: Mutex::new(None),
                awaiting_login: AtomicBool::new(false), continue_login: AtomicBool::new(false),
                stop: AtomicBool::new(false), ending: AtomicBool::new(false),
                profile: Mutex::new(Some(profile)), publication_owner: key.clone(),
            });
            active.insert(key, session.clone());
            session
        };
        let mut viewer = session.viewer.lock().unwrap();
        if session.ending.load(Ordering::Acquire) {
            return Err("The previous browser is closing. Try again in a moment.".into());
        }
        viewer.connection = Some((viewer_id, tx));
        viewer.last_input = Instant::now();
        drop(viewer);
        Ok(Some(Viewer { session, id: viewer_id }))
    }

    fn reap(&self) {
        let ending: Vec<_> = self.active.lock().unwrap().iter().filter_map(|(key, session)| {
            let viewer = session.viewer.lock().unwrap();
            let timeout = if viewer.connection.is_some() { self.idle_timeout } else { self.reconnect_grace };
            if viewer.last_input.elapsed() >= timeout { session.end(); }
            session.ending.load(Ordering::Acquire).then(|| (key.clone(), session.clone()))
        }).collect();
        for (key, session) in ending {
            session.shutdown();
            self.active.lock().unwrap().remove(&key);
        }
    }
}

/// Detaches even when a frame write or a WebSocket read fails.
struct Viewer {
    session: Arc<Session>,
    id: u64,
}

impl Viewer {
    fn owns(&self, state: &ViewerState) -> bool {
        state.connection.as_ref().is_some_and(|(id, _)| *id == self.id)
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let mut viewer = self.session.viewer.lock().unwrap();
        if self.owns(&viewer) {
            viewer.connection = None;
            viewer.last_input = Instant::now();
        }
    }
}

fn positive_setting(key: &str, default: usize) -> Result<usize, String> {
    match std::env::var(key) {
        Ok(value) => value.parse::<usize>().ok().filter(|n| *n > 0)
            .ok_or_else(|| format!("{key} must be a positive integer.")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(format!("Could not read {key}: {error}")),
    }
}

/// Serves viewers on `addr` (e.g. 127.0.0.1:8793). `tokens`: the access tokens allowed in.
pub fn serve(addr: &str, tokens: Vec<String>) -> Result<(), String> {
    let sessions = Arc::new(Sessions {
        active: Mutex::new(HashMap::new()),
        limit: positive_setting("DAD_BROWSER_MAX_SESSIONS", 1)?,
        reconnect_grace: Duration::from_secs(positive_setting("DAD_BROWSER_RECONNECT_SECS", 20)? as u64),
        idle_timeout: Duration::from_secs(positive_setting("DAD_BROWSER_IDLE_SECS", 300)? as u64),
    });
    let listener = TcpListener::bind(addr).map_err(|e| format!("Could not listen on {addr}: {e}"))?;
    eprintln!("MyOpenMath helper listening on ws://{addr}/browser ({} active sessions max)", sessions.limit);
    let reaper = sessions.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(250));
        reaper.reap();
    });
    let tokens = Arc::new(tokens);
    for stream in listener.incoming().flatten() {
        let tokens = tokens.clone();
        let sessions = sessions.clone();
        std::thread::spawn(move || {
            if let Err(e) = viewer(stream, &tokens, &sessions) { eprintln!("viewer: {e}"); }
        });
    }
    Ok(())
}

fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn viewer(stream: TcpStream, tokens: &[String], sessions: &Sessions) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut token = String::new();
    let mut ws = tungstenite::accept_hdr(stream, |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let uri = req.uri();
        let t = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .find_map(|(key, value)| (key == "token").then(|| value.into_owned())).unwrap_or_default();
        if uri.path() != "/browser" || !tokens.iter().any(|k| equal(k, &t)) {
            let mut r = ErrorResponse::new(Some("not allowed".into()));
            *r.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
            return Err(r);
        }
        token = t;
        Ok(resp)
    }).map_err(|e| e.to_string())?;
    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(15)));
    let (tx, rx): (Sender<String>, Receiver<String>) = channel();
    static NEXT_VIEWER: AtomicU64 = AtomicU64::new(1);
    let viewer_id = NEXT_VIEWER.fetch_add(1, Ordering::Relaxed);
    let viewer = match sessions.attach(&token, viewer_id, tx) {
        Ok(Some(viewer)) => viewer,
        result => {
            let message = match result {
                Ok(None) => json!({"type": "capacity", "message": "All MyOpenMath browser sessions are in use. Try again shortly."}),
                Err(error) => json!({"type": "unavailable", "message": error}),
                Ok(Some(_)) => unreachable!(),
            };
            ws.send(Message::text(message.to_string())).map_err(|e| e.to_string())?;
            let _ = ws.close(None);
            return Ok(());
        }
    };
    let session = &viewer.session;
    let mut ready = true;
    let mut sent_frame = u64::MAX;
    let mut tab: Option<LiveTab> = None;
    let mut view_size = None;
    // When the last moving frame went out, and whether the sharp still has followed it.
    let mut last_motion = std::time::Instant::now();
    let mut still_sent = true;
    loop {
        if !viewer.owns(&session.viewer.lock().unwrap()) { break; }
        // Read this before draining the outbox so a completed publication is sent before closing.
        let ending = session.ending.load(Ordering::Acquire);
        while let Ok(m) = rx.try_recv() {
            ws.send(Message::text(m)).map_err(|e| e.to_string())?;
        }
        if ending {
            let _ = ws.send(Message::text(json!({"type": "sessionEnded"}).to_string()));
            let _ = ws.close(None);
            break;
        }
        if let Some((w, h, dpr)) = view_size {
            let login_popup = session.login_popup.lock().unwrap().clone();
            let page = login_popup.or_else(|| session.tab.lock().unwrap().clone());
            if let Some(page) = page.filter(|page| {
                tab.as_ref().is_none_or(|previous| !previous.same_connection(page))
            }) {
                let _ = page.start_screencast(w, h, dpr);
                tab = Some(page);
                sent_frame = u64::MAX;
            }
        }
        // The newest frame, when the viewer is ready for one.
        if let (true, Some(t)) = (ready, tab.as_ref()) {
            let (no, frame) = t.latest_frame();
            if no != sent_frame {
                if let Some(f) = frame {
                    ws.send(Message::binary(frame_bytes(&f))).map_err(|e| e.to_string())?;
                    ready = false;
                    sent_frame = no;
                    last_motion = std::time::Instant::now();
                    still_sent = false;
                }
            } else if !still_sent && last_motion.elapsed() > Duration::from_millis(250) {
                // The page has settled: send it at full quality (as T3 Code does).
                if let Some((w, h, dpr)) = view_size
                    && let Some(f) = t.capture_still(w, h, dpr, false)
                {
                    ws.send(Message::binary(frame_bytes(&f))).map_err(|e| e.to_string())?;
                    ready = false;
                }
                still_sent = true;
            }
        }
        let msg = match ws.read() {
            Ok(Message::Text(t)) => t.to_string(),
            Ok(Message::Close(_)) => break,
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e.to_string()),
        };
        let v: Value = serde_json::from_str(&msg).unwrap_or(Value::Null);
        let kind = v["type"].as_str().unwrap_or("");
        {
            let mut state = session.viewer.lock().unwrap();
            if !viewer.owns(&state) || session.ending.load(Ordering::Acquire) { continue; }
            if kind == "end" {
                session.end();
                continue;
            }
            if !matches!(kind, "" | "ack" | "resize") { state.last_input = Instant::now(); }
        }
        let you = session.controller() == Controller::You;
        let t = tab.as_ref();
        match kind {
            "hello" if view_size.is_none() => {
                let existing = session.tab.lock().unwrap().is_some();
                let (w, h, dpr) = viewer_size(&v);
                let popup = session.login_popup.lock().unwrap().clone();
                match popup.map_or_else(|| session.tab(), Ok) {
                    Ok(lt) => {
                        view_size = Some((w, h, dpr));
                        let _ = lt.start_screencast(w, h, dpr);
                        if lt.url().starts_with("about:") { let _ = lt.navigate(&format!("{}/index.php", poster::MOM)); }
                        if let Some(f) = lt.capture_still(w, h, dpr, false) {
                            ws.send(Message::binary(frame_bytes(&f))).map_err(|e| e.to_string())?;
                            ready = false;
                        }
                        sent_frame = lt.latest_frame().0;
                        tab = Some(lt.clone());
                        session.say(json!({"type": "control", "controller": session.controller().name()}));
                        let busy = *session.busy.lock().unwrap();
                        let waiting = session.awaiting_login.load(Ordering::Acquire);
                        session.say(json!({"type": "state", "busy": busy, "awaitingLogin": waiting,
                            "origin": lt.origin()}));
                        let reconnecting = existing && v["reconnecting"] == true;
                        if busy || reconnecting {
                            if let Some(status) = session.last_status.lock().unwrap().as_ref() {
                                ws.send(Message::text(status.to_string())).map_err(|e| e.to_string())?;
                            }
                        }
                        if reconnecting {
                            if let Some(result) = session.last_result.lock().unwrap().as_ref() {
                                ws.send(Message::text(result.to_string())).map_err(|e| e.to_string())?;
                            }
                        }
                        if !busy && !reconnecting { job(session.clone(), json!({"type": "courses"})); }
                    }
                    Err(error) => {
                        session.say(json!({"type": "error", "message": error}));
                        session.end();
                    }
                }
            }
            "resize" if view_size.is_some() => {
                let size @ (w, h, dpr) = viewer_size(&v);
                if view_size != Some(size) {
                    view_size = Some(size);
                    if let Some(tab) = t {
                        sent_frame = tab.latest_frame().0;
                        let _ = tab.start_screencast(w, h, dpr);
                        last_motion = std::time::Instant::now();
                        still_sent = false;
                    }
                }
            }
            "ack" => ready = true,
            "take" if !session.continue_login.load(Ordering::Acquire) => session.set_control(Controller::You),
            "release" if !session.awaiting_login.load(Ordering::Acquire) && you => {
                if let Some(t) = t {
                    match t.flush_input() {
                        Ok(()) => session.set_control(if *session.busy.lock().unwrap() { Controller::Helper } else { Controller::Nobody }),
                        Err(error) => session.status(&error),
                    }
                }
            }
            "continue" if you && session.awaiting_login.load(Ordering::Acquire) => {
                if let Some(t) = t {
                    match t.flush_input() {
                        Ok(()) => session.continue_login.store(true, Ordering::Release),
                        Err(error) => session.status(&error),
                    }
                }
            }
            "stop" => session.stop.store(true, Ordering::Release),
            "mouse" | "wheel" | "key" | "text" if t.is_some() => {
                if session.continue_login.load(Ordering::Acquire) { continue; }
                if !you && session.controller() == Controller::Helper {
                    session.status("The helper is working. Press Take control to use the page yourself.");
                    continue;
                }
                if !you { session.set_control(Controller::You); }
                let t = t.unwrap();
                let f = |k: &str| v[k].as_f64().unwrap_or(0.0);
                match v["type"].as_str().unwrap() {
                    "mouse" => t.mouse(v["kind"].as_str().unwrap_or("move"), f("x"), f("y"), v["button"].as_str().unwrap_or("none"), v["clicks"].as_u64().unwrap_or(1) as u32),
                    "wheel" => t.wheel(f("x"), f("y"), f("dx"), f("dy")),
                    "key" => t.key(v["key"].as_str().unwrap_or(""), v["down"].as_bool().unwrap_or(true), v["modifiers"].as_u64().unwrap_or(0) as u32),
                    _ => t.text(v["text"].as_str().unwrap_or("")),
                }
            }
            "courses" | "assessments" | "add" => job(session.clone(), v),
            _ => {}
        }
    }
    Ok(())
}

fn viewer_size(v: &Value) -> (u32, u32, f64) {
    (
        v["width"].as_u64().unwrap_or(1100).clamp(240, 2560) as u32,
        v["height"].as_u64().unwrap_or(760).clamp(140, 1800) as u32,
        v["dpr"].as_f64().unwrap_or(1.0).clamp(1.0, 3.0),
    )
}

/// A frame as the viewer reads it: CSS width and height (f32 LE), then JPEG or PNG bytes.
fn frame_bytes(f: &super::livecdp::Frame) -> Vec<u8> {
    let mut buf = Vec::with_capacity(f.bytes.len() + 8);
    buf.extend_from_slice(&(f.width as f32).to_le_bytes());
    buf.extend_from_slice(&(f.height as f32).to_le_bytes());
    buf.extend_from_slice(&f.bytes);
    buf
}

/// Runs one helper job in its own thread (one at a time per teacher).
fn job(session: Arc<Session>, v: Value) {
    {
        let mut b = session.busy.lock().unwrap();
        if session.ending.load(Ordering::Acquire) { return; }
        if *b { session.status("The helper is still busy with the last step."); return; }
        *b = true;
        session.stop.store(false, Ordering::Release);
        session.say(json!({"type": "state", "busy": true, "awaitingLogin": false}));
        *session.last_result.lock().unwrap() = None;
    }
    std::thread::spawn(move || {
        let done = match run_job(&session, &v) {
            Ok(done) => done,
            Err(error) => {
                session.say(json!({"type": "error", "message": error}));
                false
            }
        };
        let mut busy = session.busy.lock().unwrap();
        if session.controller() == Controller::Helper { session.set_control(Controller::Nobody); }
        if done { session.end(); }
        *busy = false;
        session.say(json!({"type": "state", "busy": false, "awaitingLogin": false}));
    });
}

fn run_job(session: &Arc<Session>, v: &Value) -> Result<bool, String> {
    session.set_control(Controller::Helper);
    let mut page = Gated {
        tab: session.tab()?,
        session: session.clone(),
        before_save: v["save"] == true,
    };
    if let Err(error) = signed_in(session, &mut page) {
        if v["type"] == "add" {
            session.say(json!({"type": "added", "ok": false, "stopped": true, "message": error}));
            return Ok(false);
        }
        return Err(error);
    }
    match v["type"].as_str().unwrap_or("") {
        "courses" => {
            session.status("Reading your courses…");
            let list = poster::courses(&mut page)?;
            session.say(json!({"type": "courses", "list": list}));
        }
        "assessments" => {
            let cid = v["cid"].as_u64().ok_or("Which course?")?;
            session.status("Reading the assessments…");
            let list = poster::assessments(&mut page, cid)?;
            session.say(json!({"type": "assessments", "cid": cid, "list": list}));
        }
        _ => {
            let (cid, aid) = (v["cid"].as_u64().ok_or("Which course?")?, v["aid"].as_u64().ok_or("Which assessment?")?);
            let src = v["question"].as_str().ok_or("No question was sent")?;
            let q = MomQuestion::parse(src);
            let save = v["save"].as_bool().unwrap_or(false);
            let s = session.clone();
            let mut log = |line: &str| s.status(line);
            let r = if save {
                use sha2::{Digest, Sha256};
                let digest = Sha256::digest(src.as_bytes());
                let owner = &session.publication_owner;
                let key = format!("mom/server-publications/{owner}/{cid}-{aid}-{digest:x}.json");
                poster::publish_question(&mut page, cid, aid, &q, &key, &mut log, &session.stop)
            } else {
                poster::preview_question(&mut page, cid, aid, &q, &mut log)
            };
            let published = matches!(r, Ok(Added::Saved(_)));
            session.say(match r {
                Ok(Added::Saved(p)) => json!({"type": "added", "ok": true, "message": format!("Verified question {} in MyOpenMath assessment {}.", p.question, p.assessment)}),
                Ok(Added::SavedToSet(p, error)) => json!({"type": "added", "ok": false, "retryAttachment": true, "message": format!("Question {} was saved to your question set. Attachment is unconfirmed. {error}", p.question)}),
                Ok(Added::Filled) => json!({"type": "added", "ok": true, "message": "The editor is filled. Nothing was saved or added."}),
                Err(e) => json!({"type": "added", "ok": false, "stopped": e.starts_with("Stopped before saving"), "message": e}),
            });
            return Ok(published);
        }
    }
    Ok(false)
}

/// Signed in to MyOpenMath, handing the page to the teacher to sign in when needed.
fn signed_in(session: &Arc<Session>, page: &mut Gated) -> Result<(), String> {
    session.status("Opening MyOpenMath…");
    if poster::signed_in(page)? { return Ok(()); }
    session.awaiting_login.store(true, Ordering::Release);
    session.set_control(Controller::You);
    session.say(json!({"type": "state", "busy": true, "awaitingLogin": true, "origin": page.tab.origin()}));
    session.status("Sign in to MyOpenMath, then choose Continue transfer.");
    let result = wait_for_handback(session, page);
    *session.login_popup.lock().unwrap() = None;
    session.continue_login.store(false, Ordering::Release);
    session.awaiting_login.store(false, Ordering::Release);
    session.set_control(if result.is_ok() { Controller::Helper } else { Controller::Nobody });
    session.say(json!({"type": "state", "busy": result.is_ok(), "awaitingLogin": false}));
    result
}

fn wait_for_handback(session: &Session, page: &mut Gated) -> Result<(), String> {
    let started = std::time::Instant::now();
    let mut previous_origin = None;
    let mut reported_origin = false;
    let mut popup = None;
    while started.elapsed() < Duration::from_secs(900) {
        if session.stop.load(Ordering::Acquire) { return Err("Transfer canceled during sign-in.".into()); }
        if !page.tab.alive() { return Err("The browser closed during sign-in.".into()); }
        popup = page.tab.login_popup(popup.as_ref());
        *session.login_popup.lock().unwrap() = popup.clone();
        let origin = popup.as_ref().unwrap_or(&page.tab).origin();
        if !reported_origin || previous_origin != origin {
            session.say(json!({"type": "state", "busy": true, "awaitingLogin": true, "origin": origin}));
            previous_origin = origin;
            reported_origin = true;
        }
        if session.continue_login.load(Ordering::Acquire) {
            let mut tab = page.tab.clone();
            if poster::session_ready(&mut tab).unwrap_or(false) {
                session.status("Signed in.");
                return Ok(());
            }
            session.continue_login.store(false, Ordering::Release);
            session.status("MyOpenMath sign-in is incomplete. Finish signing in, then choose Continue transfer.");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("Sign-in timed out. Reopen the MyOpenMath helper to try again.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sessions() -> Sessions {
        Sessions {
            active: Mutex::new(HashMap::new()),
            limit: 1,
            reconnect_grace: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(300),
        }
    }

    #[test]
    fn reconnect_owns_the_slot_and_ending_reclaims_it() {
        let sessions = sessions();
        let first = sessions.attach("teacher-one", 1, channel().0).unwrap().unwrap();
        let path = first.session.profile.lock().unwrap().as_ref().unwrap().path().to_owned();
        assert!(sessions.attach("teacher-two", 2, channel().0).unwrap().is_none());
        let next = sessions.attach("teacher-one", 3, channel().0).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first.session, &next.session));
        drop(first);
        assert!(next.owns(&next.session.viewer.lock().unwrap()));

        next.session.end();
        assert!(sessions.attach("teacher-one", 4, channel().0).is_err());
        assert!(sessions.attach("teacher-two", 5, channel().0).unwrap().is_none());
        sessions.reap();
        assert!(!path.exists());
        assert!(sessions.attach("teacher-two", 6, channel().0).unwrap().is_some());
    }

    #[test]
    fn disconnect_has_a_grace_period_and_connected_sessions_expire_when_idle() {
        let sessions = sessions();
        let viewer = sessions.attach("teacher", 1, channel().0).unwrap().unwrap();
        let session = viewer.session.clone();
        drop(viewer);
        sessions.reap();
        assert!(!session.ending.load(Ordering::Acquire));
        session.viewer.lock().unwrap().last_input = Instant::now() - sessions.reconnect_grace;
        sessions.reap();
        assert!(session.ending.load(Ordering::Acquire));

        let viewer = sessions.attach("teacher", 2, channel().0).unwrap().unwrap();
        viewer.session.viewer.lock().unwrap().last_input = Instant::now() - sessions.reconnect_grace;
        sessions.reap();
        assert!(!viewer.session.ending.load(Ordering::Acquire));
        viewer.session.viewer.lock().unwrap().last_input = Instant::now() - sessions.idle_timeout;
        sessions.reap();
        assert!(viewer.session.ending.load(Ordering::Acquire));
    }
}
