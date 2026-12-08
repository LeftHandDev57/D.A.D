//! Interactive Chromium surfaces drawn inside the native D.A.D window.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use egui::{Color32, Context, Event, Key, Modifiers, PointerButton, Pos2, Rect, TextureHandle, vec2};
use egui::emath::GuiRounding;

use super::{chrome::Chrome, livecdp::{Frame, LiveTab}};

const WIDTH: u32 = 1000;
const HEIGHT: u32 = 680;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Surface { Student, Transfer, Ebook(EbookSpace) }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EbookSpace { #[default] Default, Work, Personal }

impl EbookSpace {
    pub const ALL: [Self; 3] = [Self::Default, Self::Work, Self::Personal];

    pub fn label(self) -> &'static str {
        match self { Self::Default => "Default", Self::Work => "Work", Self::Personal => "Personal" }
    }
}

impl Surface {
    pub fn title(self) -> &'static str {
        match self {
            Self::Student => "Student preview",
            Self::Transfer => "MyOpenMath browser",
            Self::Ebook(_) => "Ebook browser",
        }
    }

    fn profile(self) -> &'static str {
        match self {
            Self::Student => "student-browser-panel",
            Self::Transfer => "instructor-browser-panel",
            Self::Ebook(EbookSpace::Default) => "ebook-browser-panel",
            Self::Ebook(EbookSpace::Work) => "ebook-browser-work",
            Self::Ebook(EbookSpace::Personal) => "ebook-browser-personal",
        }
    }

    fn session(self) -> &'static Mutex<Option<Session>> {
        match self { Self::Student => &STUDENT, Self::Transfer => &TRANSFER, Self::Ebook(EbookSpace::Default) => &EBOOK, Self::Ebook(EbookSpace::Work) => &EBOOK_WORK, Self::Ebook(EbookSpace::Personal) => &EBOOK_PERSONAL }
    }
}

struct Session {
    chrome: Chrome,
    tab: Option<LiveTab>,
    login_popup: Option<LiveTab>,
    _temporary_profile: Option<tempfile::TempDir>,
}

static STUDENT: Mutex<Option<Session>> = Mutex::new(None);
static EBOOK_WORK: Mutex<Option<Session>> = Mutex::new(None);
static EBOOK_PERSONAL: Mutex<Option<Session>> = Mutex::new(None);
static EBOOK: Mutex<Option<Session>> = Mutex::new(None);
static TRANSFER: Mutex<Option<Session>> = Mutex::new(None);
static CONTINUE_TRANSFER: AtomicBool = AtomicBool::new(false);
static MANUAL_SIGN_IN: AtomicBool = AtomicBool::new(false);
static STOPPING: AtomicBool = AtomicBool::new(false);

pub fn manual_sign_in() -> bool { MANUAL_SIGN_IN.load(Ordering::Relaxed) }

pub fn continue_transfer() { CONTINUE_TRANSFER.store(true, Ordering::Relaxed); }

pub fn continue_requested() -> bool { CONTINUE_TRANSFER.load(Ordering::Relaxed) }

pub fn clear_continue_request() { CONTINUE_TRANSFER.store(false, Ordering::Relaxed); }

pub fn set_manual_sign_in(active: bool) {
    CONTINUE_TRANSFER.store(false, Ordering::Relaxed);
    MANUAL_SIGN_IN.store(active, Ordering::Relaxed);
}

pub fn set_login_popup(popup: Option<LiveTab>) {
    if let Ok(mut slot) = TRANSFER.lock() {
        if let Some(session) = slot.as_mut() { session.login_popup = popup; }
    }
}

pub fn disconnected(surface: Surface) -> bool {
    #[cfg(feature = "cef-preview")]
    if surface == Surface::Student && let Some(tab) = super::cef_preview::tab() {
        return !tab.alive();
    }
    surface.session().try_lock().ok().and_then(|slot| slot.as_ref()?.tab.clone())
        .is_some_and(|tab| !tab.alive())
}

/// Called only on a worker. The UI uses try_lock so Chrome startup cannot block drawing.
pub fn tab(surface: Surface, dpr: f64) -> Result<LiveTab, String> {
    #[cfg(feature = "cef-preview")]
    if surface == Surface::Student && let Some(tab) = super::cef_preview::tab() {
        return Ok(tab);
    }
    let mut slot = surface.session().lock().map_err(|_| "Could not lock the browser panel.")?;
    if STOPPING.load(Ordering::Relaxed) { return Err("D.A.D is closing.".into()); }
    if !slot.as_mut().is_some_and(|s| s.chrome.alive()) {
        let (chrome, temporary_profile) = match surface {
            Surface::Student => {
                let profile = tempfile::Builder::new().prefix("dad-student-").tempdir()
                    .map_err(|error| format!("Could not create the student browser profile: {error}"))?;
                (Chrome::launch_student_preview(profile.path())?, Some(profile))
            }
            Surface::Transfer | Surface::Ebook(_) => {
                let profile = crate::store::store_dir().join("mom").join(surface.profile());
                (Chrome::launch(&profile, true)?, None)
            }
        };
        *slot = Some(Session { chrome, tab: None, login_popup: None, _temporary_profile: temporary_profile });
    }
    let session = slot.as_mut().unwrap();
    if let Some(tab) = session.tab.as_ref().filter(|t| t.alive()) {
        return Ok(tab.clone());
    }
    let tab = LiveTab::connect(&session.chrome.tab_url()?)?;
    start_screencast(&tab, dpr);
    session.tab = Some(tab.clone());
    Ok(tab)
}

pub fn start_screencast(tab: &LiveTab, dpr: f64) {
    tab.resize_local_screencast(WIDTH, HEIGHT, dpr);
}

pub fn stop() {
    #[cfg(feature = "cef-preview")]
    super::cef_preview::close();
    STOPPING.store(true, Ordering::Relaxed);
    for slot in [&STUDENT, &TRANSFER, &EBOOK, &EBOOK_WORK, &EBOOK_PERSONAL] {
        if let Some(session) = slot.lock().ok().and_then(|mut slot| slot.take()) {
            session.chrome.close();
        }
    }
}

#[derive(Default)]
pub struct Panel {
    surface: Option<Surface>,
    texture: Option<TextureHandle>,
    frame: u64,
    connection: Option<LiveTab>,
    button_down: bool,
    viewport: Option<Viewport>,
    pending_viewport: Option<(Viewport, Instant)>,
    frame_size: Option<[u32; 2]>,
    has_sharp_frame: bool,
    last_motion: Option<Instant>,
    still: Option<(u64, Receiver<Option<Frame>>)>,
    focus_browser: bool,
    input_id: Option<egui::Id>,
    layout: Layout,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    #[default]
    Floating,
    Split,
    Full,
}

#[derive(Clone, Copy, PartialEq)]
struct Viewport {
    size: [u32; 2],
    dpr: f32,
}

impl Viewport {
    fn matches_density(self, pixels: [u32; 2]) -> bool {
        self.size.into_iter().zip(pixels).all(|(css, pixels)| {
            pixels >= (css as f32 * self.dpr).floor() as u32
        })
    }
}

impl Panel {
    pub fn open(&mut self, surface: Surface) {
        if self.surface == Some(surface) { return; }
        self.close();
        *self = Self { surface: Some(surface), focus_browser: surface != Surface::Student, ..Self::default() };
    }

    pub fn surface(&self) -> Option<Surface> { self.surface }

    pub fn layout(&self) -> Layout { self.layout }

    pub fn set_layout(&mut self, layout: Layout) {
        if self.layout != layout {
            self.release_pointer();
            self.layout = layout;
            self.focus_browser = true;
            self.input_id = None;
        }
    }

    pub fn keyboard_active(&self, ctx: &Context) -> bool {
        self.layout == Layout::Full || self.input_id.is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
    }

    pub fn has_page(&self) -> bool {
        #[cfg(feature = "cef-preview")]
        if self.surface == Some(Surface::Student) && super::cef_preview::tab().is_some() {
            return self.input_id.is_some() && super::cef_preview::has_frame();
        }
        self.texture.is_some()
    }

    pub(crate) fn prepare_student(&self, _ctx: &Context) -> Result<(), String> {
        #[cfg(feature = "cef-preview")]
        super::cef_preview::prepare(_ctx)?;
        Ok(())
    }

    pub fn connection(&self) -> Option<&LiveTab> {
        self.connection.as_ref().filter(|tab| tab.alive())
    }

    pub fn close(&mut self) {
        if self.surface == Some(Surface::Transfer) {
            set_manual_sign_in(false);
        }
        self.release_pointer();
        *self = Self::default();
    }

    fn release_pointer(&mut self) {
        if std::mem::take(&mut self.button_down) && let Some(tab) = &self.connection {
            tab.mouse("up", 0.0, 0.0, "left", 1);
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, busy: bool, status: Option<&str>) {
        let Some(surface) = self.surface else { return };
        #[cfg(feature = "cef-preview")]
        if surface == Surface::Student && super::cef_preview::tab().is_some() {
            if let Some(status) = status { ui.add(egui::Label::new(status).wrap()); }
            self.input_id = super::cef_preview::show(ui, busy);
            return;
        }
        let ctx = ui.ctx().clone();
        let browser = surface.session().try_lock().ok().and_then(|slot| {
            let session = slot.as_ref()?;
            session.login_popup.as_ref().or(session.tab.as_ref()).cloned()
        });
        if let Some(tab) = &browser {
            if !self.connection.as_ref().is_some_and(|old| old.same_connection(tab)) {
                self.release_pointer();
                self.texture = None;
                self.frame_size = None;
                self.has_sharp_frame = false;
                self.viewport = None;
                self.pending_viewport = None;
                self.still = None;
                self.last_motion = None;
                self.frame = tab.latest_frame().0;
                self.connection = Some(tab.clone());
            }
        }

        if let Some(status) = status { ui.add(egui::Label::new(status).wrap()); }
        let available = ui.available_size().max(vec2(1.0, 1.0));
        let (rect, response) = ui.allocate_exact_size(available, egui::Sense::click_and_drag());
        self.input_id = Some(response.id);
        let target = Viewport {
            size: [rect.width().round().max(1.0) as u32, rect.height().round().max(1.0) as u32],
            dpr: ctx.pixels_per_point().clamp(1.0, 3.0),
        };
        if !ui.is_sizing_pass() && let Some(tab) = browser.as_ref().filter(|tab| tab.alive()) {
            self.update_frame(tab, target, &ctx, surface);
        }
        ui.painter().rect_filled(rect, 0.0, Color32::WHITE);
        let interactive = !busy || (surface == Surface::Transfer && manual_sign_in() && !CONTINUE_TRANSFER.load(Ordering::Relaxed));
        if let Some(texture) = &self.texture {
            let size = self.frame_size.unwrap_or(target.size);
            let css = vec2(size[0] as f32, size[1] as f32);
            let scale = (rect.width() / css.x).min(rect.height() / css.y).min(1.0);
            let image_rect = Rect::from_center_size(rect.center(), css * scale).round_to_pixels(ctx.pixels_per_point());
            ui.painter().image(texture.id(), image_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            if interactive && self.viewport == Some(target) && size == target.size
                && let Some(tab) = browser.as_ref().filter(|t| t.alive())
            {
                if std::mem::take(&mut self.focus_browser) { response.request_focus(); }
                self.forward_input(&ctx, image_rect, &response, tab, size);
            }
        } else {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER,
                if browser.as_ref().is_some_and(|tab| !tab.alive()) { "Browser disconnected" } else { "Opening browser…" },
                egui::FontId::proportional(15.0), Color32::DARK_GRAY);
        }
        ctx.request_repaint_after(Duration::from_millis(33));
    }

    fn update_frame(&mut self, tab: &LiveTab, target: Viewport, ctx: &Context, surface: Surface) {
        let mut captured = None;
        if let Some((generation, capture)) = self.still.take() {
            match capture.try_recv() {
                Ok(Some(frame)) => captured = Some((generation, frame)),
                Err(mpsc::TryRecvError::Empty) => self.still = Some((generation, capture)),
                _ => {}
            }
        }
        let (number, frame) = tab.latest_frame();
        if self.viewport != Some(target) {
            if self.pending_viewport.is_none_or(|(waiting, _)| waiting != target) {
                self.release_pointer();
                self.pending_viewport = Some((target, Instant::now()));
            }
            if self.still.is_none() && (self.viewport.is_none()
                || self.pending_viewport.is_some_and(|(_, since)| since.elapsed() >= Duration::from_millis(75)))
                && tab.resize_local_screencast(target.size[0], target.size[1], f64::from(target.dpr))
            {
                self.pending_viewport = None;
                self.viewport = Some(target);
                self.frame = number;
                // Keep the current image on screen until a frame for the new viewport arrives.
                self.has_sharp_frame = false;
                self.last_motion = Some(Instant::now());
            }
            return;
        }
        self.pending_viewport = None;
        if number != self.frame {
            self.frame = number;
            if let Some(frame) = frame.filter(|frame| frame_size(frame) == target.size) {
                if self.paint_frame(&frame, target, ctx, surface) {
                    self.last_motion = None;
                } else {
                    self.last_motion.get_or_insert_with(Instant::now);
                }
            }
        }
        if let Some((generation, frame)) = captured
            && (generation == self.frame || self.last_motion.is_some())
            && frame_size(&frame) == target.size
        {
            self.paint_frame(&frame, target, ctx, surface);
        }
        // Coalesce page changes, including a blinking caret, without starving a capture
        // when a page is continuously updating. Keep displaying the sharp image in between.
        if self.still.is_none() && self.last_motion.is_some_and(|since| since.elapsed() >= Duration::from_millis(100)) {
            self.last_motion = None;
            let (sender, receiver) = mpsc::channel();
            self.still = Some((self.frame, receiver));
            let tab = tab.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = sender.send(tab.capture_still(target.size[0], target.size[1], f64::from(target.dpr), true));
                ctx.request_repaint();
            });
        }
    }

    fn paint_frame(&mut self, frame: &Frame, target: Viewport, ctx: &Context, surface: Surface) -> bool {
        let Ok(image) = image::load_from_memory(&frame.bytes) else { return false };
        let sharp = target.matches_density([image.width(), image.height()]);
        if self.has_sharp_frame && !sharp { return false; }
        let rgba = image.into_rgba8();
        let pixels = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize], rgba.as_raw(),
        );
        if let Some(texture) = &mut self.texture {
            texture.set(pixels, egui::TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture(surface.title(), pixels, egui::TextureOptions::LINEAR));
        }
        self.frame_size = Some(frame_size(frame));
        self.has_sharp_frame = sharp;
        sharp
    }

    fn forward_input(&mut self, ctx: &Context, rect: Rect, response: &egui::Response, tab: &LiveTab, size: [u32; 2]) {
        let (pointer, events) = ctx.input(|i| (i.pointer.hover_pos(), i.events.clone()));
        for event in events {
            match event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. }
                    if (response.contains_pointer() && rect.contains(pos)) || (!pressed && self.button_down) =>
                {
                    if pressed { response.request_focus(); }
                    let (x, y) = page_point(rect, pos, size);
                    tab.mouse(if pressed { "down" } else { "up" }, x, y, "left", 1);
                    self.button_down = pressed;
                }
                Event::PointerMoved(pos) if response.contains_pointer() || self.button_down => {
                    let (x, y) = page_point(rect, pos, size);
                    tab.mouse("move", x, y, if self.button_down { "left" } else { "none" }, 0);
                }
                Event::MouseWheel { delta, unit, .. } if response.contains_pointer() => {
                    if let Some(pos) = pointer {
                        let (x, y) = page_point(rect, pos, size);
                        let scale = match unit {
                            egui::MouseWheelUnit::Point => 1.0,
                            egui::MouseWheelUnit::Line => 40.0,
                            egui::MouseWheelUnit::Page => rect.height(),
                        };
                        tab.wheel(x, y, (-delta.x * scale) as f64, (-delta.y * scale) as f64);
                    }
                }
                Event::Text(text) | Event::Paste(text) if response.has_focus() => tab.text(&text),
                Event::Key { key, pressed, modifiers, .. } if response.has_focus() => {
                    if let Some(key) = page_key(key, modifiers) {
                        let mask = u32::from(modifiers.alt)
                            | (u32::from(modifiers.ctrl) << 1)
                            | (u32::from(modifiers.mac_cmd) << 2)
                            | (u32::from(modifiers.shift) << 3);
                        tab.key(key, pressed, mask);
                        if key == "Tab" && pressed { response.request_focus(); }
                    }
                }
                _ => {}
            }
        }
        if response.has_focus() {
            ctx.memory_mut(|memory| memory.set_focus_lock_filter(response.id, egui::EventFilter {
                tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true,
            }));
        }
    }
}

fn frame_size(frame: &Frame) -> [u32; 2] {
    [frame.width.round() as u32, frame.height.round() as u32]
}

#[cfg(test)]
#[test]
fn browser_keeps_its_sharp_frame_during_live_updates() {
    fn frame(pixels: u32) -> Frame {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(pixels, pixels).write_to(&mut png, image::ImageFormat::Png).unwrap();
        Frame { bytes: png.into_inner(), width: 20.0, height: 20.0 }
    }
    let mut panel = Panel::default();
    let ctx = Context::default();
    let viewport = Viewport { size: [20, 20], dpr: 1.7 };
    let mut output = ctx.run_ui(Default::default(), |_| {
        for (frame, expected) in [(frame(20), 20), (frame(34), 34), (frame(20), 34)] {
            panel.paint_frame(&frame, viewport, &ctx, Surface::Transfer);
            assert_eq!(panel.texture.as_ref().unwrap().size(), [expected, expected]);
        }
    });
    output.textures_delta.clear();
}

fn page_point(rect: Rect, pos: Pos2, size: [u32; 2]) -> (f64, f64) {
    let x = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
    let y = ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
    ((x * size[0] as f32) as f64, (y * size[1] as f32) as f64)
}

fn page_key(key: Key, modifiers: Modifiers) -> Option<&'static str> {
    Some(match key {
        Key::Enter => "Enter",
        Key::Backspace => "Backspace",
        Key::Tab => "Tab",
        Key::Space => "Space",
        Key::Delete => "Delete",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::A if modifiers.command => "a",
        Key::C if modifiers.command => "c",
        Key::X if modifiers.command => "x",
        Key::Z if modifiers.command => "z",
        _ => return None,
    })
}
