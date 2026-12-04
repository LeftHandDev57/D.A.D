//! The account sync of a teacher's own settings: the decision, the stamps, and the whole flow against a scripted session
//! and an in-memory store (nothing here reaches a real server or the teacher's real files).

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use web_time::Instant;

use super::*;
use crate::share::api::Status;
use crate::share::pool::PoolSession;
use crate::share::transport::{LocalFuture, Method, Request, Response};

const TT: usize = 0;
const LB: usize = 1;

// ---- the decision ---------------------------------------------------------------------------------

#[test]
fn the_newest_copy_wins_and_an_empty_account_gets_what_is_here() {
    assert_eq!(sync_decision(10, None), Step::Push);
    assert_eq!(sync_decision(0, None), Step::Nothing, "never saved here and nothing there");
    assert_eq!(sync_decision(10, Some(20)), Step::Pull);
    assert_eq!(sync_decision(20, Some(10)), Step::Push);
    assert_eq!(sync_decision(10, Some(10)), Step::Nothing);
    assert_eq!(sync_decision(0, Some(1)), Step::Pull, "a list that was never stamped gives way");
    assert_eq!(sync_decision(5, Some(0)), Step::Push);
}

#[test]
fn a_stamp_is_the_clock_but_never_goes_backwards() {
    let a = next_stamp(0);
    assert!(a > 1_700_000_000_000, "unix milliseconds");
    assert_eq!(next_stamp(a + 5_000_000_000), a + 5_000_000_001, "a clock behind the last stamp still moves on");
    assert_eq!(next_stamp(u64::MAX), u64::MAX);
    assert_eq!(stamp_of(&json!({"updated_at": 12})), 12);
    assert_eq!(stamp_of(&json!({"updated_at": "12"})), 0);
    assert_eq!(stamp_of(&json!({})), 0);
}

#[test]
fn the_words_are_plain() {
    assert_eq!(Line::Saved.text("test types"), "Your test types are saved to your D.A.D account.");
    assert!(Line::Kept.text("labels").starts_with("Your labels are kept on this computer."));
    assert_eq!(note("nothing"), None);
}

// ---- a scripted session and an in-memory store --------------------------------------------------------

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Result<Response, ApiError>>>,
    seen: Mutex<Vec<(Method, String, String)>>,
}

impl Script {
    fn new() -> Arc<Script> {
        Arc::new(Script::default())
    }
    fn say(&self, status: u16, body: Value) {
        self.replies.lock().unwrap().push_back(Ok(Response::new(status, &body.to_string())));
    }
    fn fail(&self, e: ApiError) {
        self.replies.lock().unwrap().push_back(Err(e));
    }
    fn seen(&self) -> Vec<(Method, String, String)> {
        self.seen.lock().unwrap().clone()
    }
}

impl PoolSession for Script {
    fn base(&self) -> String {
        "https://pool.test".into()
    }
    fn send<'a>(&'a self, build: &'a dyn Fn() -> Request) -> LocalFuture<'a, Result<Response, ApiError>> {
        Box::pin(async move {
            let r = build();
            let body = r.body.as_ref().map(|b| b.expose().to_string()).unwrap_or_default();
            self.seen.lock().unwrap().push((r.method, r.url.trim_start_matches("https://pool.test").to_string(), body));
            self.replies.lock().unwrap().pop_front().unwrap_or_else(|| panic!("no scripted reply for {:?}", r.url))
        })
    }
    fn account(&self) -> Option<String> {
        Some("me".into())
    }
}

#[derive(Clone, Default)]
struct Mem(Arc<Mutex<BTreeMap<String, Value>>>);

impl Mem {
    fn with(files: &[(&str, Value)]) -> Mem {
        let m = Mem::default();
        for (k, v) in files {
            m.0.lock().unwrap().insert((*k).into(), v.clone());
        }
        m
    }
    fn get(&self, file: &str) -> Option<Value> {
        self.0.lock().unwrap().get(file).cloned()
    }
    fn put(&self, file: &str, v: Value) {
        self.0.lock().unwrap().insert(file.into(), v);
    }
}

impl Docs for Mem {
    fn read(&self, file: &str) -> Option<Value> {
        self.get(file).filter(Value::is_object)
    }
    fn write(&self, file: &str, doc: &Value) -> Result<(), String> {
        self.put(file, doc.clone());
        Ok(())
    }
}

fn sync_for(mem: &Mem) -> PresetSync {
    PresetSync::new(Runner::Inline, Box::new(mem.clone())).with_retry(RetryPolicy::none())
}

fn ready(s: &Arc<Script>, who: &str) -> AccountSnapshot {
    let session: SharedSession = s.clone();
    AccountSnapshot { gate: Gate::Ready, session: Some(session), account: Some(who.into()), account_open: true, name: None }
}

fn tt(at: u64, name: &str) -> Value {
    json!({"updated_at": at, "types": [{"name": name}]})
}
const TT_FILE: &str = "mom/test-types.json";
const LB_FILE: &str = "mom/labels.json";

// ---- signed out ------------------------------------------------------------------------------------

#[test]
fn signed_out_sends_nothing_and_says_nothing() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(5, "Friday quiz"))]);
    let mut sync = sync_for(&mem);
    let now = Instant::now();
    for gate in [Gate::SignedOut, Gate::NotSetUp, Gate::NoServer, Gate::Unreachable, Gate::Checking, Gate::NotApproved(Status::Pending)] {
        let mut snap = ready(&s, "me");
        snap.gate = gate;
        sync.frame(&snap, now);
    }
    let mut no_session = ready(&s, "me");
    no_session.session = None;
    sync.frame(&no_session, now);
    assert!(s.seen().is_empty());
    assert_eq!((sync.line("test-types"), sync.busy()), (None, false));
    assert_eq!(mem.get(TT_FILE), Some(tt(5, "Friday quiz")), "the local file is untouched");
}

// ---- signed in ------------------------------------------------------------------------------------

#[test]
fn a_newer_local_document_is_sent_whole_and_an_empty_account_gets_it() {
    let s = Script::new();
    let doc = json!({"updated_at": 50, "labels": ["Hard"], "assigned": {"q1": ["Hard"]}, "from_a_newer_app": 1});
    let mem = Mem::with(&[(TT_FILE, tt(40, "Friday quiz")), (LB_FILE, doc.clone())]);
    // test-types: the account has an older one. labels: nothing there yet.
    s.say(200, tt(30, "old"));
    s.say(200, json!({"ok": true, "updated_at": 40}));
    s.say(404, json!({"error": "no_preset"}));
    s.say(200, json!({"ok": true, "updated_at": 50}));
    let mut sync = sync_for(&mem);
    sync.frame(&ready(&s, "me"), Instant::now());
    let seen = s.seen();
    assert_eq!(seen.iter().map(|(m, p, _)| (*m, p.as_str())).collect::<Vec<_>>(), vec![
        (Method::Get, "/me/presets/test-types"),
        (Method::Put, "/me/presets/test-types"),
        (Method::Get, "/me/presets/labels"),
        (Method::Put, "/me/presets/labels"),
    ]);
    assert_eq!(serde_json::from_str::<Value>(&seen[3].2).unwrap(), doc, "the document goes whole, unknown fields included");
    assert_eq!((sync.line("test-types"), sync.line("labels")), (Some(Line::Saved), Some(Line::Saved)));
    assert_eq!(mem.get(TT_FILE), Some(tt(40, "Friday quiz")), "pushing changes nothing here");
}

#[test]
fn a_newer_document_on_the_account_replaces_the_local_one_and_the_screen_is_told() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(10, "mine"))]);
    s.say(200, tt(99, "from the other computer"));
    s.say(404, json!({"error": "no_preset"})); // labels: nothing anywhere
    let mut sync = sync_for(&mem);
    sync.frame(&ready(&s, "me"), Instant::now());
    assert_eq!(mem.get(TT_FILE), Some(tt(99, "from the other computer")));
    assert!(sync.take_pulled_here("test-types"));
    assert!(!sync.take_pulled_here("test-types"), "once");
    assert!(!sync.take_pulled_here("labels"));
    assert_eq!(s.seen().len(), 2, "no push after a pull, and nothing for a labels file that was never made");
    assert_eq!((sync.line("test-types"), sync.line("labels")), (Some(Line::Saved), None), "nothing is promised for a document nobody has");
    assert_eq!(mem.get(LB_FILE), None);
}

#[test]
fn a_fresh_computer_takes_the_account_s_documents() {
    let s = Script::new();
    let mem = Mem::default();
    s.say(200, tt(7, "Friday quiz"));
    s.say(200, json!({"updated_at": 8, "labels": ["Hard"], "assigned": {}}));
    let mut sync = sync_for(&mem);
    sync.frame(&ready(&s, "me"), Instant::now());
    assert_eq!(mem.get(TT_FILE), Some(tt(7, "Friday quiz")));
    assert_eq!(mem.get(LB_FILE).unwrap()["labels"], json!(["Hard"]));
}

#[test]
fn a_push_that_loses_to_a_newer_account_copy_pulls_it() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(40, "mine"))]);
    s.say(200, tt(30, "old"));
    s.say(409, json!({"error": "stale_preset", "preset": tt(45, "saved a moment ago elsewhere")}));
    s.say(404, json!({"error": "no_preset"}));
    let mut sync = sync_for(&mem);
    sync.frame(&ready(&s, "me"), Instant::now());
    assert_eq!(mem.get(TT_FILE), Some(tt(45, "saved a moment ago elsewhere")));
}

#[test]
fn nothing_is_asked_again_until_a_document_changes() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(10, "a"))]);
    s.say(200, tt(10, "a"));
    s.say(404, json!({"error": "no_preset"}));
    let mut sync = sync_for(&mem);
    let t0 = Instant::now();
    let snap = ready(&s, "me");
    sync.frame(&snap, t0);
    assert_eq!(s.seen().len(), 2);
    for k in 1..6 {
        sync.frame(&snap, t0 + CHECK_EVERY * k);
    }
    assert_eq!(s.seen().len(), 2, "unchanged files: no traffic");
    // a local save: the next check sends it
    mem.put(TT_FILE, tt(11, "a, then b"));
    s.say(200, tt(10, "a"));
    s.say(200, json!({"ok": true, "updated_at": 11}));
    sync.frame(&snap, t0 + CHECK_EVERY * 7);
    assert_eq!(s.seen().len(), 4);
    assert_eq!(s.seen()[3].0, Method::Put);
}

// ---- failures ---------------------------------------------------------------------------------------

#[test]
fn a_failed_call_keeps_the_local_file_shows_one_quiet_line_and_waits_before_trying_again() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(10, "mine"))]);
    s.fail(ApiError::Offline("no network".into()));
    s.say(503, json!({"error": "busy"}));
    let mut sync = sync_for(&mem);
    let t0 = Instant::now();
    let snap = ready(&s, "me");
    sync.frame(&snap, t0);
    assert_eq!(mem.get(TT_FILE), Some(tt(10, "mine")));
    assert_eq!(sync.line("test-types"), Some(Line::Kept));
    assert!(!sync.take_pulled_here("test-types"));
    let tried = s.seen().len();
    for k in 1..20 {
        sync.frame(&snap, t0 + CHECK_EVERY * k);
    }
    assert_eq!(s.seen().len(), tried, "no retry loop: the same unchanged document waits");
    // a local save is a new reason to try
    mem.put(TT_FILE, tt(11, "mine, edited"));
    s.say(200, tt(10, "mine"));
    s.say(200, json!({"ok": true, "updated_at": 11}));
    sync.frame(&snap, t0 + CHECK_EVERY * 21);
    assert_eq!(sync.line("test-types"), Some(Line::Saved));
}

#[test]
fn a_server_without_the_route_or_an_account_that_may_not_use_it_says_nothing() {
    for (status, body) in [(404, json!({"error": "not_found"})), (403, json!({"error": "account_not_approved"})), (503, json!({"error": "pool_not_configured"}))] {
        let s = Script::new();
        let mem = Mem::with(&[(TT_FILE, tt(10, "mine"))]);
        s.say(status, body.clone());
        s.say(status, body);
        let mut sync = sync_for(&mem);
        sync.frame(&ready(&s, "me"), Instant::now());
        assert_eq!((sync.line("test-types"), sync.line("labels")), (None, None), "{status}");
        assert_eq!(mem.get(TT_FILE), Some(tt(10, "mine")));
    }
}

#[test]
fn a_document_edited_here_while_the_call_was_out_is_not_overwritten() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(10, "mine"))]);
    let mut sync = sync_for(&mem);
    // the try began at stamp 10; meanwhile the teacher saved stamp 12
    mem.put(TT_FILE, tt(12, "edited meanwhile"));
    sync.finish(TT, 10, Ok(Done::Pulled(tt(99, "theirs"))), Instant::now());
    assert_eq!(mem.get(TT_FILE), Some(tt(12, "edited meanwhile")));
    assert!(!sync.take_pulled_here("test-types"));
    // and the stamp it is looked at again with is the new one
    assert_eq!(sync.synced[TT], None);
    let _ = (s, LB);
}

// ---- who is signed in --------------------------------------------------------------------------------

#[test]
fn signing_out_forgets_the_line_and_another_account_is_checked_afresh() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(10, "mine"))]);
    s.say(200, tt(10, "mine"));
    s.say(404, json!({"error": "no_preset"}));
    let mut sync = sync_for(&mem);
    let t0 = Instant::now();
    sync.frame(&ready(&s, "alice"), t0);
    assert_eq!(sync.line("test-types"), Some(Line::Saved));
    let mut out = ready(&s, "alice");
    out.gate = Gate::SignedOut;
    sync.frame(&out, t0 + CHECK_EVERY);
    assert_eq!(sync.line("test-types"), None);
    // another teacher signs in on this computer: everything is asked again, immediately
    s.say(200, tt(10, "mine"));
    s.say(404, json!({"error": "no_preset"}));
    sync.frame(&ready(&s, "bob"), t0 + CHECK_EVERY);
    assert_eq!(s.seen().len(), 4);
}


#[test]
fn a_list_saved_before_stamps_existed_is_stamped_and_then_sent_not_claimed_saved() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, json!({"types": [{"name": "Friday quiz"}]}))]);
    s.say(404, json!({"error": "no_preset"})); // test-types: the account has none
    s.say(404, json!({"error": "no_preset"})); // labels
    let mut sync = sync_for(&mem);
    let t0 = Instant::now();
    let snap = ready(&s, "me");
    sync.frame(&snap, t0);
    let stamped = mem.get(TT_FILE).unwrap();
    assert!(stamp_of(&stamped) > 0, "stamped here");
    assert_eq!(stamped["types"], json!([{"name": "Friday quiz"}]), "nothing else changed");
    assert_eq!(sync.line("test-types"), None, "no promise yet: nothing has been sent");
    assert!(s.seen().iter().all(|(m, _, _)| *m == Method::Get));
    // the next look sends it
    s.say(404, json!({"error": "no_preset"}));
    s.say(200, json!({"ok": true, "updated_at": 1}));
    sync.frame(&snap, t0 + Duration::from_millis(1));
    let put = s.seen().into_iter().find(|(m, _, _)| *m == Method::Put).expect("sent");
    assert_eq!(serde_json::from_str::<Value>(&put.2).unwrap(), stamped);
    assert_eq!(sync.line("test-types"), Some(Line::Saved));
}

#[test]
fn an_unstamped_list_gives_way_to_a_list_the_account_already_has() {
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, json!({"types": [{"name": "old"}]}))]);
    s.say(200, tt(9, "on the account"));
    s.say(404, json!({"error": "no_preset"}));
    let mut sync = sync_for(&mem);
    sync.frame(&ready(&s, "me"), Instant::now());
    assert_eq!(mem.get(TT_FILE), Some(tt(9, "on the account")));
}

#[test]
fn a_computer_that_never_signed_in_does_not_look_for_a_saved_sign_in_at_start() {
    let mut fresh = sync_for(&Mem::default());
    assert!(!fresh.first_frame(), "no marker: no keychain read at start-up");
    // after a first good sync the marker is there, and the next start looks once
    let s = Script::new();
    let mem = Mem::with(&[(TT_FILE, tt(10, "a"))]);
    s.say(200, tt(10, "a"));
    s.say(404, json!({"error": "no_preset"}));
    let mut sync = sync_for(&mem);
    sync.frame(&ready(&s, "me"), Instant::now());
    let mut next_start = sync_for(&mem);
    assert!(next_start.first_frame());
    assert!(!next_start.first_frame());
    // signing out takes the marker away again
    let mut out = ready(&s, "me");
    out.gate = Gate::SignedOut;
    sync.frame(&out, Instant::now());
    assert!(!sync_for(&mem).first_frame());
}
