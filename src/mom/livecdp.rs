//! A DevTools connection to one Chrome tab that can do three things at once: answer commands, stream
//! the page as image frames (`Page.startScreencast`), and take a person's mouse and keyboard input.
//! [`super::chrome::Tab`] is the simple request/response client the desktop uses; this one has a
//! thread that owns the socket, so frames keep flowing while a command waits.
//!
//! Commands and their answers are matched by id; screencast frames are acknowledged to Chrome at
//! once and kept as "latest frame", which the server sends to the viewer when the viewer asks for
//! the next one, so a slow connection gets fewer frames instead of a growing backlog.

use std::collections::{HashMap, HashSet};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The newest frame: encoded image bytes and the page's size in CSS pixels.
#[derive(Clone)]
pub struct Frame {
    pub bytes: Vec<u8>,
    pub width: f64,
    pub height: f64,
}

#[derive(Default)]
struct InputState {
    pending: HashSet<u64>,
    failed: bool,
}

struct Shared {
    pending: Mutex<HashMap<u64, Sender<Value>>>,
    page_address: Mutex<Option<(String, String)>>,
    page_loading: AtomicBool,
    latest: Mutex<Option<Arc<Frame>>>,
    viewport_change: Mutex<()>,
    /// Bumped whenever a new frame arrives, so a waiting viewer can tell.
    frame_no: AtomicU64,
    alive: AtomicBool,
    input: Mutex<InputState>,
    input_changed: Condvar,
}

/// One tab, shared by the agent's steps and the viewer.
#[derive(Clone)]
pub struct LiveTab {
    out: Sender<String>,
    shared: Arc<Shared>,
    next: Arc<AtomicU64>,
    address: Arc<str>,
    #[cfg(feature = "cef-preview")]
    repaint: Option<egui::Context>,
}

impl LiveTab {
    /// Connects to a tab's DevTools WebSocket address and starts the socket thread.
    pub fn connect(ws_url: &str) -> Result<LiveTab, String> {
        let (ws, _) = tungstenite::connect(ws_url).map_err(|e| format!("Could not reach the Chrome tab: {e}"))?;
        if let MaybeTlsStream::Plain(s) = ws.get_ref() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(20)));
        }
        let (tab, rx) = Self::with_channel(ws_url);
        let out = tab.out.clone();
        let shared = tab.shared.clone();
        std::thread::spawn(move || pump(ws, rx, out, shared));
        tab.call("Page.enable", json!({}))?;
        if let Ok(tree) = tab.call("Page.getFrameTree", json!({})) {
            let frame = &tree["frameTree"]["frame"];
            if let (Some(id), Some(url)) = (frame["id"].as_str(), frame["url"].as_str())
                && let Ok(mut address) = tab.shared.page_address.lock()
                && address.is_none()
            {
                *address = Some((id.into(), format!("{}{}", url, frame["urlFragment"].as_str().unwrap_or_default())));
            }
        }
        tab.call("Runtime.enable", json!({}))?;
        Ok(tab)
    }

    fn with_channel(ws_url: &str) -> (Self, Receiver<String>) {
        let (out, rx) = channel::<String>();
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            page_address: Mutex::new(None),
            page_loading: AtomicBool::new(false),
            latest: Mutex::new(None),
            viewport_change: Mutex::new(()),
            frame_no: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            input: Mutex::new(InputState::default()),
            input_changed: Condvar::new(),
        });
        let tab = LiveTab {
            out, shared, next: Arc::new(AtomicU64::new(1_000_000)), address: ws_url.into(),
            #[cfg(feature = "cef-preview")]
            repaint: None,
        };
        (tab, rx)
    }

    /// Commands for an in-process CEF tab are drained by the UI thread.
    #[cfg(feature = "cef-preview")]
    pub(super) fn embedded(ctx: egui::Context) -> (Self, Receiver<String>) {
        let (mut tab, receiver) = Self::with_channel("cef:student-preview");
        tab.repaint = Some(ctx);
        (tab, receiver)
    }

    #[cfg(feature = "cef-preview")]
    pub(super) fn embedded_message(&self, bytes: &[u8]) {
        if let Ok(message) = serde_json::from_slice(bytes) {
            handle_message(&self.shared, message);
        }
    }

    #[cfg(feature = "cef-preview")]
    pub(super) fn embedded_closed(&self) {
        self.shared.alive.store(false, Ordering::Relaxed);
        if let Ok(mut pending) = self.shared.pending.lock() { pending.clear(); }
        self.shared.input_changed.notify_all();
    }

    pub fn alive(&self) -> bool { self.shared.alive.load(Ordering::Relaxed) }

    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// One command and its result.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.shared.pending.lock().map_err(|_| "lock")?.insert(id, tx);
        self.out.send(json!({"id": id, "method": method, "params": params}).to_string()).map_err(|_| "The Chrome tab is gone")?;
        #[cfg(feature = "cef-preview")]
        if let Some(ctx) = &self.repaint { ctx.request_repaint(); }
        let v = rx.recv_timeout(CALL_TIMEOUT).map_err(|_| {
            if let Ok(mut pending) = self.shared.pending.lock() { pending.remove(&id); }
            format!("Chrome didn't answer {method} in time")
        })?;
        if let Some(e) = v.get("error") {
            return Err(format!("{method}: {}", e["message"].as_str().unwrap_or("failed")));
        }
        Ok(v["result"].clone())
    }

    /// Sends a command without waiting (input events: their answers carry nothing).
    pub fn fire(&self, method: &str, params: Value) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let _ = self.out.send(json!({"id": id, "method": method, "params": params}).to_string());
    }

    pub fn eval(&self, js: &str) -> Result<Value, String> {
        let r = self.call("Runtime.evaluate", json!({"expression": js, "returnByValue": true, "awaitPromise": true}))?;
        if let Some(ex) = r.get("exceptionDetails") {
            let msg = ex["exception"]["description"].as_str().or(ex["text"].as_str()).unwrap_or("script error");
            return Err(format!("The page script failed: {}", msg.lines().next().unwrap_or(msg)));
        }
        Ok(r["result"]["value"].clone())
    }

    pub fn navigate(&self, url: &str) -> Result<(), String> {
        self.call("Page.navigate", json!({"url": url}))?;
        std::thread::sleep(Duration::from_millis(300));
        if self.wait_for("document.readyState === 'complete'", Duration::from_secs(30))? { Ok(()) } else { Err("The page took too long to load".into()) }
    }

    pub fn wait_for(&self, cond: &str, limit: Duration) -> Result<bool, String> {
        let start = Instant::now();
        loop {
            if !self.alive() { return Err("The browser closed".into()); }
            if let Ok(Value::Bool(true)) = self.eval(&format!("!!({cond})")) { return Ok(true); }
            if start.elapsed() > limit { return Ok(false); }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    pub fn url(&self) -> String {
        self.eval("location.href").ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }

    pub fn page_address(&self) -> Option<String> {
        self.shared.page_address.lock().ok()?.as_ref().map(|(_, url)| url.clone())
    }

    pub fn page_loading(&self) -> bool {
        self.shared.page_loading.load(Ordering::Relaxed)
    }

    /// Follow only a popup opened by this tab or one of its popups.
    pub fn login_popup(&self, current: Option<&Self>) -> Option<Self> {
        let (base, target) = self.address.rsplit_once('/')?;
        let result = self.call("Target.getTargets", json!({})).ok()?;
        let targets = result["targetInfos"].as_array()?;
        let mut opener = target;
        while let Some(next) = targets.iter().find(|info| {
            info["type"] == "page" && info["openerId"].as_str() == Some(opener)
        }).and_then(|info| info["targetId"].as_str()) {
            opener = next;
        }
        if opener == target { return None; }
        let address = format!("{base}/{opener}");
        if let Some(tab) = current.filter(|tab| tab.address.as_ref() == address && tab.alive()) {
            return Some(tab.clone());
        }
        Self::connect(&address).ok()
    }

    pub fn origin(&self) -> Option<String> {
        let url = url::Url::parse(&self.url()).ok()?;
        matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
    }

    pub fn flush_input(&self) -> Result<(), String> {
        let error = "The browser could not confirm input. Check the page before continuing.";
        let input = self.shared.input.lock().map_err(|_| error)?;
        let (mut input, _) = self.shared.input_changed
            .wait_timeout_while(input, Duration::from_secs(3), |input| {
                !input.pending.is_empty() && self.alive()
            }).map_err(|_| error)?;
        let failed = std::mem::take(&mut input.failed) || !input.pending.is_empty() || !self.alive();
        if failed { Err(error.into()) } else { Ok(()) }
    }

    /// Starts streaming the page at `width`×`height` CSS pixels, rendered at the viewer's pixel
    /// density (`dpr`, 2 on most laptops), so text is drawn at the screen's own resolution instead
    /// of being stretched. Moving frames are lighter JPEGs; [`LiveTab::capture`] sends the sharp
    /// still once the page settles.
    pub fn start_screencast(&self, width: u32, height: u32, dpr: f64) -> Result<(), String> {
        let _change = self.shared.viewport_change.lock().map_err(|_| "Could not resize the browser")?;
        let (metrics, stream) = screencast_params(width, height, dpr, false);
        self.fire("Page.stopScreencast", json!({}));
        self.call("Emulation.setDeviceMetricsOverride", metrics)?;
        self.call("Page.startScreencast", stream)?;
        Ok(())
    }

    /// The local viewer streams lossless frames. Resize both the page and the stream's pixel
    /// bounds together when the panel moves between layouts or screens.
    pub fn resize_local_screencast(&self, width: u32, height: u32, dpr: f64) -> bool {
        let Ok(_change) = self.shared.viewport_change.try_lock() else { return false };
        let (metrics, stream) = screencast_params(width, height, dpr, true);
        self.fire("Page.stopScreencast", json!({}));
        self.fire("Emulation.setDeviceMetricsOverride", metrics);
        self.fire("Page.startScreencast", stream);
        true
    }

    /// The newest frame and its number (frames come only when the page changes).
    pub fn latest_frame(&self) -> (u64, Option<Arc<Frame>>) {
        let Ok(frame) = self.shared.latest.lock() else { return (0, None) };
        (self.shared.frame_no.load(Ordering::Relaxed), frame.clone())
    }

    /// A full-density still of the visible viewport. An explicit clip avoids changing the
    /// live capture surface while Chromium takes the screenshot.
    fn capture(&self) -> Option<Frame> {
        let m = self.eval("[innerWidth, innerHeight, visualViewport?.pageLeft ?? scrollX, visualViewport?.pageTop ?? scrollY]").ok()?;
        let (width, height) = (m[0].as_f64()?, m[1].as_f64()?);
        let (x, y) = (m[2].as_f64()?, m[3].as_f64()?);
        let r = self.call("Page.captureScreenshot", json!({
            "format": "png", "captureBeyondViewport": true,
            "clip": {"x": x, "y": y, "width": width, "height": height, "scale": 1}
        })).ok()?;
        let bytes = base64_decode(r["data"].as_str()?)?;
        Some(Frame { bytes, width, height })
    }

    pub(crate) fn screenshot(&self) -> Result<Vec<u8>, String> {
        let _change = self.shared.viewport_change.lock().map_err(|_| "Could not lock the browser viewport.")?;
        self.capture().map(|frame| frame.bytes).ok_or_else(|| "Could not capture the student preview.".into())
    }

    /// Chromium can deliver temporary low-resolution frames during screenshot capture.
    /// Pause the stream until the full-density frame is ready, then resume the same viewport.
    pub fn capture_still(&self, width: u32, height: u32, dpr: f64, lossless: bool) -> Option<Frame> {
        let _change = self.shared.viewport_change.lock().ok()?;
        self.call("Page.stopScreencast", json!({})).ok()?;
        let frame = self.capture();
        let (_, stream) = screencast_params(width, height, dpr, lossless);
        self.fire("Page.startScreencast", stream);
        frame
    }

    // ---- a person's input (page CSS pixels) ----

    fn input(&self, method: &str, params: Value) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let Ok(mut input) = self.shared.input.lock() else { return };
        input.pending.insert(id);
        if self.out.send(json!({"id": id, "method": method, "params": params}).to_string()).is_err() {
            input.pending.remove(&id);
            input.failed = true;
        }
    }

    pub fn mouse(&self, kind: &str, x: f64, y: f64, button: &str, clicks: u32) {
        let kind = match kind { "down" => "mousePressed", "up" => "mouseReleased", _ => "mouseMoved" };
        let buttons = if kind == "mouseReleased" { 0 } else {
            match button { "left" => 1, "right" => 2, "middle" => 4, _ => 0 }
        };
        self.input("Input.dispatchMouseEvent", json!({"type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" { "none" } else { button }, "buttons": buttons, "clickCount": clicks}));
    }

    pub fn wheel(&self, x: f64, y: f64, dx: f64, dy: f64) {
        self.input("Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy}));
    }

    /// Text as typed (letters, pasted text).
    pub fn text(&self, text: &str) {
        self.input("Input.insertText", json!({"text": text}));
    }

    /// A key that is not text: Enter, Backspace, Tab, arrows, Escape, Delete, Home, End.
    pub fn key(&self, key: &str, down: bool, modifiers: u32) {
        let (code, vk) = match key {
            "Space" => ("Space", 32), "Enter" => ("Enter", 13), "Backspace" => ("Backspace", 8), "Tab" => ("Tab", 9), "Escape" => ("Escape", 27),
            "Delete" => ("Delete", 46), "ArrowLeft" => ("ArrowLeft", 37), "ArrowUp" => ("ArrowUp", 38),
            "ArrowRight" => ("ArrowRight", 39), "ArrowDown" => ("ArrowDown", 40), "Home" => ("Home", 36), "End" => ("End", 35),
            "PageUp" => ("PageUp", 33), "PageDown" => ("PageDown", 34),
            k if k.len() == 1 => ("", k.to_ascii_uppercase().bytes().next().unwrap_or(0) as i64),
            _ => return,
        };
        let mut p = json!({"type": if down { "rawKeyDown" } else { "keyUp" }, "key": key, "windowsVirtualKeyCode": vk, "modifiers": modifiers});
        if !code.is_empty() { p["code"] = json!(code); }
        if down && key == "Enter" { p["text"] = json!("\r"); p["type"] = json!("keyDown"); }
        if key == "Space" { p["key"] = json!(" "); }
        self.input("Input.dispatchKeyEvent", p);
    }
}

/// The socket thread: sends queued commands, reads answers and events.
fn screencast_params(width: u32, height: u32, dpr: f64, lossless: bool) -> (Value, Value) {
    let dpr = dpr.clamp(1.0, 3.0);
    let metrics = json!({"width": width, "height": height, "deviceScaleFactor": dpr, "mobile": false});
    let mut stream = json!({
        "format": if lossless { "png" } else { "jpeg" },
        "maxWidth": (f64::from(width) * dpr).ceil() as u32,
        "maxHeight": (f64::from(height) * dpr).ceil() as u32,
        "everyNthFrame": 1,
    });
    if !lossless { stream["quality"] = json!(85); }
    (metrics, stream)
}

fn pump(mut ws: WebSocket<MaybeTlsStream<TcpStream>>, rx: Receiver<String>, out: Sender<String>, shared: Arc<Shared>) {
    let mut ack_id = 2_000_000_000u64;
    loop {
        while let Ok(msg) = rx.try_recv() {
            if ws.send(Message::text(msg)).is_err() { shared.alive.store(false, Ordering::Relaxed); return; }
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                if v["method"] == "Page.screencastFrame" {
                    let p = &v["params"];
                    if let Some(bytes) = p["data"].as_str().and_then(base64_decode) {
                        let m = &p["metadata"];
                        let width = m["deviceWidth"].as_f64().unwrap_or(0.0);
                        let height = m["deviceHeight"].as_f64().unwrap_or(0.0);
                        // Chrome can emit an identical live frame while capturing a sharp still.
                        // Keep the still current until the page actually changes.
                        if let Ok(mut latest) = shared.latest.lock()
                            && latest.as_ref().is_none_or(|frame| frame.width != width || frame.height != height || frame.bytes != bytes)
                        {
                            *latest = Some(Arc::new(Frame { bytes, width, height }));
                            shared.frame_no.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    ack_id += 1;
                    let _ = out.send(json!({"id": ack_id, "method": "Page.screencastFrameAck", "params": {"sessionId": p["sessionId"]}}).to_string());
                } else {
                    handle_message(&shared, v);
                }
            }
            Ok(Message::Close(_)) => { shared.alive.store(false, Ordering::Relaxed); return; }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => { shared.alive.store(false, Ordering::Relaxed); return; }
        }
    }
}

fn handle_message(shared: &Shared, v: Value) {
    if let Some(id) = v["id"].as_u64() {
        if let Ok(mut input) = shared.input.lock() {
            if input.pending.remove(&id) {
                input.failed |= v.get("error").is_some();
                shared.input_changed.notify_all();
            }
        }
        if let Some(tx) = shared.pending.lock().ok().and_then(|mut p| p.remove(&id)) { let _ = tx.send(v); }
    } else if matches!(v["method"].as_str(), Some("Page.frameStartedLoading" | "Page.frameStoppedLoading")) {
        let id = v["params"]["frameId"].as_str();
        if shared.page_address.lock().is_ok_and(|address| {
            address.as_ref().is_some_and(|(frame, _)| Some(frame.as_str()) == id)
        }) {
            shared.page_loading.store(v["method"] == "Page.frameStartedLoading", Ordering::Relaxed);
        }
    } else if v["method"] == "Page.frameNavigated" {
        let f = &v["params"]["frame"];
        if f["parentId"].is_null()
            && let (Some(id), Some(url)) = (f["id"].as_str(), f["url"].as_str())
            && let Ok(mut address) = shared.page_address.lock()
        {
            *address = Some((id.into(), format!("{}{}", url, f["urlFragment"].as_str().unwrap_or_default())));
        }
    } else if v["method"] == "Page.navigatedWithinDocument" {
        let p = &v["params"];
        if let Ok(mut address) = shared.page_address.lock()
            && let Some((id, url)) = address.as_mut()
            && Some(id.as_str()) == p["frameId"].as_str()
            && let Some(new_url) = p["url"].as_str()
        {
            *url = new_url.into();
        }
    }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mom::chrome::Chrome;

    #[test]
    #[ignore = "requires a local Chromium installation"]
    fn live_login_view_tracks_its_popup_and_acknowledges_input() {
        let profile = tempfile::tempdir().unwrap();
        let chrome = Chrome::launch(profile.path(), true).unwrap();
        let result = (|| -> Result<(), String> {
            let main = LiveTab::connect(&chrome.tab_url()?)?;
            main.navigate("data:text/html,<input id='username'>")?;
            main.eval("document.getElementById('username').focus()")?;
            main.text("fixture account");
            main.flush_input()?;
            assert_eq!(main.eval("document.getElementById('username').value")?, "fixture account");

            main.eval("window.open('about:blank'); true")?;
            let until = Instant::now() + Duration::from_secs(3);
            let popup = loop {
                if let Some(popup) = main.login_popup(None) { break popup; }
                if Instant::now() >= until { return Err("The login popup never appeared.".into()); }
                std::thread::sleep(Duration::from_millis(50));
            };
            assert!(!main.same_connection(&popup));
            assert!(popup.same_connection(&main.login_popup(Some(&popup)).unwrap()));
            Ok(())
        })();
        chrome.close();
        result.unwrap();
    }
}
