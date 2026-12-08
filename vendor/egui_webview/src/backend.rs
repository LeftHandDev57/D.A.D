use std::sync::Arc;

use egui::{Context, FocusDirection, Id, Response, Ui, Vec2};

use crate::{Error, WebViewEvent, WebViewSource};

/// The half of a page that runs in egui's pass.
///
/// A [`Backend`] hands it out with [`Backend::widget`]. It is `Send + Sync`, so widget code can
/// hold it even though the page itself isn't `Send`.
///
/// The webview calls [`Self::allocate`] first, then moves egui's keyboard focus, then calls
/// [`Self::show`].
#[expect(unused_variables)] // The default implementations ignore their arguments.
pub trait PageWidget: Send + Sync {
    /// Allocates the page's rect in `ui`.
    ///
    /// `id` is the webview's id. Use it for the widget, so that egui's keyboard focus works.
    fn allocate(&self, ui: &mut Ui, id: Id, size: Vec2) -> Response;

    /// Shows the page in `response.rect`.
    ///
    /// An embedded view needs nothing here. A page that egui paints itself paints the texture
    /// here and reads egui's input.
    fn show(&self, ui: &mut Ui, response: &Response) {}
}

/// Trait implemented by all web view implementations.
///
/// A backend has two halves. The page itself lives in the backend. What egui shows of it is
/// the [`PageWidget`] from [`Self::widget`].
///
/// A backend either shows the page in an embedded view (an `<iframe>` on the web) that egui
/// doesn't draw and that [`Self::place`] positions, or renders the page into a texture that
/// its [`PageWidget`] paints.
///
/// All methods are called on the thread that runs egui, so a backend doesn't need to be `Send`.
#[expect(unused_variables)] // The default implementations ignore their arguments.
pub trait Backend {
    /// Load a page.
    ///
    /// # Errors
    /// If the page can't start loading, such as for a URL the engine can't parse. Errors that
    /// occur while the page loads are not reported.
    fn load(&mut self, source: &WebViewSource) -> Result<(), Error>;

    /// Execute this `script` in the page.
    ///
    /// # Errors
    /// If the script can't be delivered to the page, such as on the web for a cross-origin
    /// page. Most engines run the script asynchronously, so exceptions it throws are not
    /// reported.
    fn evaluate_script(&mut self, script: &str) -> Result<(), Error>;

    /// OGRE: sends one message of the DevTools protocol, as JSON, to the browser's own
    /// debugging channel. Replies and events come back as [`WebViewEvent::DevTools`].
    ///
    /// # Errors
    /// If the backend has no such channel, which is every backend but CEF, or if the browser
    /// does not take the message.
    fn send_devtools_message(&mut self, message: &[u8]) -> Result<(), Error> {
        Err(Error::backend(
            "this backend has no debugging channel to the page",
        ))
    }

    /// OGRE: answers what the page is asking (see [`WebViewEvent::Asks`]). `text` is the answer
    /// to a `prompt`. Does nothing if the page is asking nothing.
    fn answer_dialog(&mut self, accept: bool, text: Option<&str>) {}

    /// OGRE: gives the page the files it asked for (see [`WebViewEvent::AsksForFiles`]), as
    /// whole paths. None is the same as closing a file chooser without choosing. Does nothing
    /// if the page is asking for no file.
    fn answer_files(&mut self, files: &[String]) {}

    /// Reloads the current page. See [`crate::WebViewInstance::reload`].
    fn reload(&mut self);

    /// Navigates back in the webview's history. See [`crate::WebViewInstance::back`].
    fn back(&mut self);

    /// Navigates forward in the webview's history. See [`crate::WebViewInstance::forward`].
    fn forward(&mut self);

    fn widget(&self) -> Arc<dyn PageWidget>;

    fn has_frame(&self) -> bool;

    /// Applies changes recorded during the egui pass.
    fn place(&mut self, ctx: &Context) {}

    /// Gives the page the keyboard focus, because egui's focus moved to the webview.
    ///
    /// `direction` says how egui's focus arrived:
    /// - [`FocusDirection::Next`] (Tab): focus the page's first focusable element.
    /// - [`FocusDirection::Previous`] (Shift-Tab): focus the page's last focusable element.
    /// - Any other direction, such as after [`egui::Response::request_focus`]: keep the element
    ///   the page last had focused.
    fn focus(&mut self, direction: FocusDirection) {}

    /// Returns the keyboard focus to egui, because egui's focus left the webview.
    ///
    /// Only move the focus if the page, or another view that belongs to this backend, has it.
    /// Another webview may already hold the focus.
    fn blur(&mut self) {}

    /// Whether the page has the keyboard focus.
    ///
    /// The webview polls this while it doesn't consider the page focused, to detect the page
    /// taking the focus by itself, such as when the user clicks it.
    ///
    /// A backend that forwards egui's key events to the page keeps the default `false`: its
    /// page is focused exactly when the webview has egui's focus.
    fn has_focus(&self) -> bool {
        false
    }

    /// Returns the direction in which the keyboard focus left the page by itself since the last
    /// call, if it did.
    ///
    /// [`FocusDirection::Next`] means Tab moved past the page's last element, and
    /// [`FocusDirection::Previous`] means Shift-Tab moved before its first. egui then moves its
    /// focus to the next or previous widget.
    fn poll_focus_left(&mut self) -> Option<FocusDirection> {
        None
    }

    /// Returns the events that occurred since the last call, oldest first.
    fn take_events(&mut self) -> Vec<WebViewEvent>;
}

/// Returns a script that focuses the first element in the page's sequential focus navigation
/// order for [`FocusDirection::Next`], or the last one for [`FocusDirection::Previous`].
///
/// Engines report when Tab leaves the page, but some can't move the focus to the page's first
/// or last element themselves; those run this script. Returns `None` for other directions.
///
/// The script approximates the browser's order: elements with a positive `tabindex` in
/// ascending order, then the other focusable elements in document order. It skips hidden and
/// disabled elements.
///
/// [`FocusDirection::Next`]: egui::FocusDirection::Next
/// [`FocusDirection::Previous`]: egui::FocusDirection::Previous
#[cfg(any(target_arch = "wasm32", feature = "cef"))]
pub fn focus_script(direction: egui::FocusDirection) -> Option<String> {
    let index = match direction {
        egui::FocusDirection::Next => 0,
        egui::FocusDirection::Previous => -1,
        _ => return None,
    };
    Some(format!(
        r#"(() => {{
    const candidates = document.querySelectorAll(
        "a[href], area[href], button, input, select, textarea, iframe, summary, " +
        "audio[controls], video[controls], [contenteditable]:not([contenteditable=false]), [tabindex]");
    const tabbable = [...candidates].filter((element) =>
        element.tabIndex >= 0 && !element.disabled &&
        !(element instanceof HTMLInputElement && element.type === "hidden") &&
        element.getClientRects().length > 0 &&
        getComputedStyle(element).visibility !== "hidden");
    const order = [
        ...tabbable.filter((element) => element.tabIndex > 0).sort((a, b) => a.tabIndex - b.tabIndex),
        ...tabbable.filter((element) => element.tabIndex === 0),
    ];
    order.at({index})?.focus();
}})();"#
    ))
}
