//! A windowless CEF page owned by the native UI thread. The question checker
//! uses the same DevTools commands through CEF's in-process message observer.

use std::cell::RefCell;
use std::sync::mpsc::Receiver;
use std::sync::Mutex;

use egui_webview::{WebViewEvent, WebViewInstance, WebViewSource};

use super::livecdp::LiveTab;

struct Preview {
    page: WebViewInstance,
    tab: LiveTab,
    commands: Receiver<String>,
}

thread_local! {
    static PAGE: RefCell<Option<Preview>> = const { RefCell::new(None) };
}
static TAB: Mutex<Option<LiveTab>> = Mutex::new(None);

/// Start CEF only when the teacher opens a student preview. A Chrome override
/// keeps the streaming backend available for comparison.
pub(super) fn prepare(ctx: &egui::Context) -> Result<(), String> {
    if std::env::var("DAD_STUDENT_BROWSER").as_deref() == Ok("chrome") {
        return Ok(());
    }
    PAGE.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|preview| preview.tab.alive()) { return Ok(()); }
        let page = WebViewInstance::new_cef(ctx, egui::Id::new("dad_cef_preview"), &WebViewSource::Url("about:blank".into()))
            .map_err(|error| error.to_string())?;
        let (tab, commands) = LiveTab::embedded(ctx.clone());
        *TAB.lock().map_err(|_| "Could not lock the CEF preview")? = Some(tab.clone());
        *slot = Some(Preview { page, tab, commands });
        Ok(())
    })
}

pub(super) fn tab() -> Option<LiveTab> {
    TAB.lock().ok()?.clone()
}

pub(super) fn has_frame() -> bool {
    PAGE.with_borrow(|slot| slot.as_ref().is_some_and(|preview| preview.page.has_frame()))
}

impl Preview {
    fn handle(&mut self, events: Vec<WebViewEvent>) {
        for event in events {
            match event {
                WebViewEvent::DevTools(message) => self.tab.embedded_message(&message),
                WebViewEvent::Asks { .. } => self.page.answer_dialog(false, None),
                WebViewEvent::AsksForFiles { .. } => self.page.answer_files(&[]),
                _ => {}
            }
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, busy: bool) -> Option<egui::Id> {
    PAGE.with_borrow_mut(|slot| {
        let preview = slot.as_mut()?;
        let size = ui.available_size().max(egui::Vec2::splat(1.0));
        let shown = ui.add_enabled_ui(!busy, |ui| preview.page.ui(ui, size)).inner;
        preview.handle(shown.events);
        Some(shown.response.id)
    })
}

/// Drain worker commands on the thread CEF was initialized on, even when the
/// visible view is switched to native text controls.
pub fn end_frame(ctx: &egui::Context) {
    PAGE.with_borrow_mut(|slot| {
        let Some(preview) = slot.as_mut() else { return };
        preview.page.place(ctx);
        while let Ok(command) = preview.commands.try_recv() {
            if let Err(error) = preview.page.send_devtools_message(command.as_bytes()) {
                log::warn!("CEF preview command failed: {error}");
                preview.tab.embedded_closed();
                break;
            }
        }
        let events = preview.page.take_events();
        preview.handle(events);
    });
}

pub(super) fn close() {
    if let Ok(mut tab) = TAB.lock() && let Some(tab) = tab.take() {
        tab.embedded_closed();
    }
    PAGE.with_borrow_mut(|slot| { slot.take(); });
}
