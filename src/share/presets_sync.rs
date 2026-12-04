//! A teacher's own settings follow them to any computer: while someone is signed in, `mom/test-types.json` and
//! `mom/labels.json` are copied to their D.A.D account and back (`GET`/`PUT /me/presets/<name>`).
//!
//! Local first. The files on this computer are always the ones the app reads and writes; the account is only a copy.
//! Each document carries `updated_at` (unix milliseconds) and the newest one wins ([`sync_decision`]). Signed out,
//! nothing here sends anything or says anything. A failed call changes nothing local, and shows one quiet line.
//!
//! Nothing here touches the store from a background thread: the job only asks the server and returns what it found, and
//! [`PresetSync::frame`] (the app's own thread) reads and writes the files.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use serde_json::{Value, json};
use web_time::Instant;

use super::api::ApiError;
use super::model::Runner;
use super::pool::{Pool, PoolError, PresetPut, RetryPolicy};
use super::publish::{AccountSnapshot, Gate, SharedSession};

/// One settings document that is kept on the account.
#[derive(Clone, Copy, Debug)]
pub struct Preset {
    /// The name on the server (`/me/presets/<name>`).
    pub name: &'static str,
    /// The local file in the store.
    pub file: &'static str,
    /// What the teacher calls it, in "Your ___ are saved to your D.A.D account."
    pub noun: &'static str,
}

pub const PRESETS: [Preset; 2] = [
    Preset { name: "test-types", file: crate::mom::testtypes::FILE, noun: "test types" },
    Preset { name: "labels", file: "mom/labels.json", noun: "labels" },
];

/// A plain, non-secret note in the store that this computer has been signed in and synced before. Only then does the app look
/// for a saved sign-in at start-up (which reads the keychain); a computer that never signed in does nothing at all.
pub const MARKER: &str = "mom/account-sync.json";

/// How often the local files are looked at while someone is signed in (a read of two small files, never the network
/// unless one has changed).
pub const CHECK_EVERY: Duration = Duration::from_secs(3);
/// After a failed try, the same unchanged document is not tried again for this long.
pub const RETRY_AFTER: Duration = Duration::from_secs(300);

// ---- the decision --------------------------------------------------------------------------------------

/// What to do with one document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The account's copy is newer: write it here.
    Pull,
    /// This computer's copy is newer (or the account has none): send it.
    Push,
    Nothing,
}

/// `local_updated_at` is 0 for a document that was never saved here. `remote` is the account's `updated_at`, or `None` when
/// the account has no copy. The newest wins; equal means the same document.
pub fn sync_decision(local_updated_at: u64, remote: Option<u64>) -> Step {
    match remote {
        None if local_updated_at > 0 => Step::Push,
        None => Step::Nothing,
        Some(r) if r > local_updated_at => Step::Pull,
        Some(r) if r < local_updated_at => Step::Push,
        Some(_) => Step::Nothing,
    }
}

/// The stamp for an edit made now: the clock, but always later than the one before it, so an edit made on a computer whose
/// clock is behind the one that last saved still counts as the newer.
pub fn next_stamp(previous: u64) -> u64 {
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    now.max(previous.saturating_add(1))
}

/// A document's own `updated_at`; 0 when it has none.
pub fn stamp_of(doc: &Value) -> u64 {
    doc.get("updated_at").and_then(Value::as_u64).unwrap_or(0)
}

// ---- the files -------------------------------------------------------------------------------------------

/// Where the documents live on this computer (the app's store; a test brings its own).
pub trait Docs: Send + Sync {
    /// The file as JSON, if there is one and it is an object.
    fn read(&self, file: &str) -> Option<Value>;
    fn write(&self, file: &str, doc: &Value) -> Result<(), String>;
}

pub struct StoreDocs;

impl Docs for StoreDocs {
    fn read(&self, file: &str) -> Option<Value> {
        crate::store::load_json::<Value>(file).filter(Value::is_object)
    }
    fn write(&self, file: &str, doc: &Value) -> Result<(), String> {
        crate::store::save_json(file, doc)
    }
}

// ---- what the Questions strip shows ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// The account holds the same document as this computer.
    Saved,
    /// It could not be reached; the document stays here and is tried again later.
    Kept,
}

impl Line {
    pub fn text(self, noun: &str) -> String {
        match self {
            Line::Saved => format!("Your {noun} are saved to your D.A.D account."),
            Line::Kept => format!("Your {noun} are kept on this computer. They will go to your D.A.D account when it can be reached."),
        }
    }
}

#[derive(Default)]
struct Shown {
    pulled: [bool; PRESETS.len()],
    line: [Option<Line>; PRESETS.len()],
}

/// What the screens read (they cannot reach the app's [`PresetSync`]); [`PresetSync::frame`] keeps it current.
static SHOWN: Mutex<Shown> = Mutex::new(Shown { pulled: [false; PRESETS.len()], line: [None; PRESETS.len()] });

fn index(name: &str) -> Option<usize> {
    PRESETS.iter().position(|p| p.name == name)
}

/// True once after the account's copy replaced the file: a screen holding the document in memory loads it again.
pub fn take_pulled(name: &str) -> bool {
    let Some(i) = index(name) else { return false };
    let mut s = SHOWN.lock().unwrap_or_else(|p| p.into_inner());
    std::mem::take(&mut s.pulled[i])
}

/// The one quiet line for a document, or `None` (signed out, or nothing to say).
pub fn note(name: &str) -> Option<String> {
    let i = index(name)?;
    let line = SHOWN.lock().unwrap_or_else(|p| p.into_inner()).line[i];
    line.map(|l| l.text(PRESETS[i].noun))
}

// ---- one try ----------------------------------------------------------------------------------------------

/// What one try found out.
#[derive(Clone, Debug, PartialEq)]
pub enum Done {
    /// The account holds the same document as this computer.
    Current,
    /// Neither side has anything to keep.
    Empty,
    /// A document saved here before documents were stamped, and the account has none: it is stamped here, then sent.
    Unstamped,
    /// Sent.
    Pushed,
    /// The account's document, newer than this computer's.
    Pulled(Value),
}

/// Asks the account, decides, and sends or hands back the account's copy. Touches no local file.
pub async fn sync_one(pool: &Pool<'_>, name: &str, local: Option<&Value>) -> Result<Done, PoolError> {
    let mine = local.map(stamp_of).unwrap_or(0);
    let remote = pool.get_preset(name).await?;
    match (sync_decision(mine, remote.as_ref().map(stamp_of)), remote, local) {
        (Step::Pull, Some(theirs), _) => Ok(Done::Pulled(theirs)),
        (Step::Push, _, Some(doc)) => Ok(match pool.put_preset(name, doc).await? {
            PresetPut::Saved => Done::Pushed,
            // Someone saved a newer one between the look and the send.
            PresetPut::Newer(theirs) => Done::Pulled(theirs),
        }),
        (Step::Nothing, Some(_), _) => Ok(Done::Current),
        (Step::Nothing, None, Some(_)) if mine == 0 => Ok(Done::Unstamped),
        _ => Ok(Done::Empty),
    }
}

struct Job {
    /// This computer's `updated_at` when the try began.
    stamp: u64,
    rx: Receiver<Result<Done, PoolError>>,
}

/// The app's sync state: call [`frame`](Self::frame) once a frame with the account as the Account window shows it.
pub struct PresetSync {
    runner: Runner,
    retry: RetryPolicy,
    docs: Box<dyn Docs>,
    account: Option<String>,
    jobs: [Option<Job>; PRESETS.len()],
    /// The local `updated_at` last known to be the same on the account.
    synced: [Option<u64>; PRESETS.len()],
    /// A failed try for this local `updated_at`: no new one before the time.
    hold: [Option<(u64, Instant)>; PRESETS.len()],
    lines: [Option<Line>; PRESETS.len()],
    pulled: [bool; PRESETS.len()],
    /// Pulled, and not yet handed to the screens (see [`take_pulled`]).
    unannounced: [bool; PRESETS.len()],
    next_check: Option<Instant>,
    started: bool,
}

impl Default for PresetSync {
    fn default() -> Self {
        PresetSync::new(Runner::Background, Box::new(StoreDocs))
    }
}

impl PresetSync {
    pub fn new(runner: Runner, docs: Box<dyn Docs>) -> PresetSync {
        PresetSync {
            runner,
            retry: RetryPolicy::default(),
            docs,
            account: None,
            jobs: [None, None],
            synced: [None; PRESETS.len()],
            hold: [None; PRESETS.len()],
            lines: [None; PRESETS.len()],
            pulled: [false; PRESETS.len()],
            unannounced: [false; PRESETS.len()],
            next_check: None,
            started: false,
        }
    }

    /// True on the first call only, and only on a computer that has synced before: the app then looks up the saved sign-in
    /// quietly (a keychain read, and one request when there is a session). A computer that never signed in does nothing.
    pub fn first_frame(&mut self) -> bool {
        !std::mem::replace(&mut self.started, true) && self.docs.read(MARKER).and_then(|d| d.get("synced").and_then(Value::as_bool)) == Some(true)
    }

    fn remember(&self, synced: bool) {
        let now = self.docs.read(MARKER).and_then(|d| d.get("synced").and_then(Value::as_bool)) == Some(true);
        if now != synced {
            let _ = self.docs.write(MARKER, &serde_json::json!({ "synced": synced }));
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> PresetSync {
        self.retry = retry;
        self
    }

    /// A try is on its way: the app should look again soon.
    pub fn busy(&self) -> bool {
        self.jobs.iter().any(Option::is_some)
    }

    /// The quiet line for a document (see [`note`]).
    pub fn line(&self, name: &str) -> Option<Line> {
        index(name).and_then(|i| self.lines[i])
    }

    /// True once after the account's copy replaced the file (see [`take_pulled`]).
    pub fn take_pulled_here(&mut self, name: &str) -> bool {
        index(name).is_some_and(|i| std::mem::take(&mut self.pulled[i]))
    }

    fn forget(&mut self) {
        self.account = None;
        self.jobs = [None, None];
        self.synced = [None; PRESETS.len()];
        self.hold = [None; PRESETS.len()];
        self.lines = [None; PRESETS.len()];
        self.next_check = None;
    }

    /// Once a frame. Signed out (or not approved, or still looking): nothing is sent, nothing is shown.
    pub fn frame(&mut self, snap: &AccountSnapshot, now: Instant) {
        match (&snap.gate, &snap.account, &snap.session) {
            (Gate::Ready, Some(who), Some(session)) => {
                if self.account.as_ref() != Some(who) {
                    self.forget();
                    self.account = Some(who.clone());
                }
                self.collect(now);
                if self.next_check.is_none_or(|t| now >= t) {
                    self.next_check = Some(now + CHECK_EVERY);
                    for i in 0..PRESETS.len() {
                        self.start(i, session, now);
                    }
                    // (an inline try is already answered)
                    self.collect(now);
                }
            }
            // Still looking up who is signed in: leave things as they are.
            (Gate::Checking, ..) => {}
            _ => {
                if self.account.is_some() {
                    self.forget();
                    // A sign-out: the next start-up need not look for a saved sign-in.
                    if matches!(snap.gate, Gate::SignedOut) {
                        self.remember(false);
                    }
                }
            }
        }
        self.mirror();
    }

    fn mirror(&mut self) {
        let mut s = SHOWN.lock().unwrap_or_else(|p| p.into_inner());
        s.line = self.lines;
        for (shown, mine) in s.pulled.iter_mut().zip(self.unannounced.iter_mut()) {
            *shown |= std::mem::take(mine);
        }
    }

    fn start(&mut self, i: usize, session: &SharedSession, now: Instant) {
        if self.jobs[i].is_some() {
            return;
        }
        let local = self.docs.read(PRESETS[i].file);
        let stamp = local.as_ref().map(stamp_of).unwrap_or(0);
        if self.synced[i] == Some(stamp) || self.hold[i].is_some_and(|(s, until)| s == stamp && now < until) {
            return;
        }
        let (tx, rx) = channel();
        let (session, retry, name) = (super::pool::pinned(session.clone()), self.retry, PRESETS[i].name);
        async fn run(session: SharedSession, retry: RetryPolicy, name: &'static str, local: Option<Value>, tx: std::sync::mpsc::Sender<Result<Done, PoolError>>) {
            let pool = Pool::new(&*session).with_retry(retry);
            let _ = tx.send(sync_one(&pool, name, local.as_ref()).await);
        }
        match self.runner {
            #[cfg(not(target_arch = "wasm32"))]
            Runner::Inline => super::transport::block_on(run(session, retry, name, local, tx)),
            #[cfg(target_arch = "wasm32")]
            Runner::Inline => wasm_bindgen_futures::spawn_local(run(session, retry, name, local, tx)),
            #[cfg(not(target_arch = "wasm32"))]
            Runner::Background => {
                std::thread::spawn(move || super::transport::block_on(run(session, retry, name, local, tx)));
            }
            #[cfg(target_arch = "wasm32")]
            Runner::Background => wasm_bindgen_futures::spawn_local(run(session, retry, name, local, tx)),
        }
        self.jobs[i] = Some(Job { stamp, rx });
    }

    fn collect(&mut self, now: Instant) {
        for i in 0..PRESETS.len() {
            let Some(job) = &self.jobs[i] else { continue };
            let r = match job.rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => Err(PoolError::Api(ApiError::Offline("the request stopped".into()))),
            };
            let started = job.stamp;
            self.jobs[i] = None;
            self.finish(i, started, r, now);
        }
    }

    /// Applies one finished try. A document that came back is written only while the local one is still the one the try began with.
    pub(super) fn finish(&mut self, i: usize, started: u64, r: Result<Done, PoolError>, now: Instant) {
        let preset = PRESETS[i];
        match r {
            Ok(Done::Current | Done::Pushed) => {
                self.synced[i] = Some(started);
                self.hold[i] = None;
                self.lines[i] = Some(Line::Saved);
                self.remember(true);
            }
            Ok(Done::Empty) => {
                // Nothing is kept on the account, so nothing is promised.
                self.synced[i] = Some(started);
                self.hold[i] = None;
                self.lines[i] = None;
                self.remember(true);
            }
            Ok(Done::Unstamped) => {
                // Stamp it here (the clock decides nothing else) and let the next look send it.
                let stamped = self.docs.read(preset.file).filter(|d| stamp_of(d) == 0).map(|mut d| {
                    d["updated_at"] = json!(next_stamp(0));
                    d
                });
                if let Some(d) = stamped
                    && self.docs.write(preset.file, &d).is_err()
                {
                    self.hold[i] = Some((started, now + RETRY_AFTER));
                    self.lines[i] = Some(Line::Kept);
                }
                self.next_check = None;
            }
            Ok(Done::Pulled(doc)) => {
                let here = self.docs.read(preset.file).as_ref().map(stamp_of).unwrap_or(0);
                if here != started {
                    // Edited here while the try was out: look again with the new one, and let the newest win then.
                    return;
                }
                match self.docs.write(preset.file, &doc) {
                    Ok(()) => {
                        self.synced[i] = Some(stamp_of(&doc));
                        self.hold[i] = None;
                        self.pulled[i] = true;
                        self.unannounced[i] = true;
                        self.lines[i] = Some(Line::Saved);
                        self.remember(true);
                    }
                    Err(_) => {
                        self.hold[i] = Some((started, now + RETRY_AFTER));
                        self.lines[i] = Some(Line::Kept);
                    }
                }
            }
            Err(e) => {
                self.hold[i] = Some((started, now + RETRY_AFTER));
                self.lines[i] = match &e {
                    // Nothing to promise: signed out meanwhile, a server without this, or an account that may not use it.
                    PoolError::Api(ApiError::SignedOut) => None,
                    e if e.is_pool_not_configured() || matches!(e.status(), 403 | 404 | 405 | 501) => None,
                    _ => Some(Line::Kept),
                };
            }
        }
    }
}

#[cfg(test)]
#[path = "presets_sync_tests.rs"]
mod tests;
