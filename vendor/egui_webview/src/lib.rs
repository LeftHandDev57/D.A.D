//! OGRE’s off-screen CEF widget, adapted to D.A.D.’s egui version.

mod backend;
#[cfg(all(feature = "cef", not(target_arch = "wasm32")))]
mod chromium;
mod instance;
mod mailbox;

pub use backend::{Backend, PageWidget};
#[cfg(all(feature = "cef", not(target_arch = "wasm32")))]
pub use chromium::run_subprocess as run_cef_subprocess;
#[cfg(all(feature = "cef", not(target_arch = "wasm32")))]
pub use chromium::set_cache_dir as set_cef_cache_dir;
pub use instance::{WebViewInstance, WebViewResponse};

/// What should the webview load?
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewSource {
    /// An HTML document, given as its source text.
    Html(String),

    /// The URL of a page.
    Url(String),
}

impl WebViewSource {
    /// Returns the HTML source if this is [`Self::Html`].
    pub fn html(&self) -> Option<&str> {
        match self {
            Self::Html(html) => Some(html),
            Self::Url(_) => None,
        }
    }
}

/// Events returned by the webview.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebViewEvent {
    /// A page started loading.
    Loading {
        /// The URL of the page. For a page given as [`WebViewSource::Html`], this is
        /// `about:srcdoc`, `about:blank` or a `data:` URL, depending on the backend.
        url: String,
    },

    /// A page finished loading.
    Loaded {
        /// The URL of the page, as in [`Self::Loading`].
        url: String,
    },

    /// A string that the page sent with `window.ipc.postMessage(text)`.
    ///
    /// On the web, a page loaded from a URL has no `window.ipc`. It sends messages with
    /// `window.parent.postMessage(text, "*")` instead, and only string messages are reported.
    Message(String),

    /// OGRE: one message from the browser's own debugging channel (the DevTools protocol), as
    /// the JSON the browser wrote: the reply to a message sent with
    /// [`WebViewInstance::send_devtools_message`], or an event. Only the CEF backend sends it,
    /// and only once a first message has been sent.
    DevTools(Vec<u8>),

    /// OGRE: the page asks something with `alert`, `confirm` or `prompt`, or the browser asks
    /// whether to leave a page with unsaved changes. The page stands still until it is answered
    /// with [`WebViewInstance::answer_dialog`]. Only the CEF backend sends it.
    Asks {
        /// Which kind of question it is.
        kind: DialogKind,
        /// The question's text.
        message: String,
        /// The text a `prompt` suggests as the answer.
        default_text: String,
    },

    /// OGRE: what the page asked was answered, or the page went away while it was asking.
    AsksNoMore,

    /// OGRE: the page opened a link in a new window (`target="_blank"`, `window.open`). The host
    /// decides what to do with it, such as opening `url` in a tab of its own, in front when
    /// `foreground` (a person's click did it) and behind otherwise. The new window itself is
    /// cancelled, so a page opened this way has no `window.opener`. Only the CEF backend sends it.
    NewTab {
        url: String,
        foreground: bool,
    },

    /// OGRE: the page asks for a file, as when a file box is clicked. A windowless browser
    /// has no window to show a file chooser in, so the host chooses and answers with
    /// [`WebViewInstance::answer_files`]. Only the CEF backend sends it.
    AsksForFiles {
        /// True if the page takes more than one file.
        many: bool,
        /// What the page calls the choice, if it says.
        title: String,
    },
}

/// OGRE: the kind of question in a [`WebViewEvent::Asks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    /// Something to read. There is only one answer.
    Alert,
    /// Yes or no.
    Confirm,
    /// Asks for text.
    Prompt,
    /// The browser's "Leave site?" for a page with unsaved changes.
    Leave,
}

/// An error from creating or using a [`WebViewInstance`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// No backend supports this platform.
    Unsupported,

    /// The backend reported an error.
    Backend(Box<dyn std::error::Error + Send + Sync>),
}

impl Error {
    /// Wraps `err` in [`Self::Backend`].
    pub fn backend(err: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Backend(err.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => write!(f, "No webview backend is available on this platform"),
            Self::Backend(err) => write!(f, "Webview failed: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unsupported => None,
            Self::Backend(err) => Some(err.as_ref()),
        }
    }
}
