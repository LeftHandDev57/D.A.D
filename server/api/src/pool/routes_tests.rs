//! Tests for `routes.rs`: the pool over real HTTP requests (a fake sign-in by header), through the gate, the body readers and the cores.
use super::*;
use crate::db;
use axum::http::Request as HttpRequest;
use http_body_util::BodyExt;
use std::path::Path;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ROOT: &str = "7f757fb737085dcaaad0727deb89a14c18141681dc56be0a215a592c715f8e3b";
const NOW: i64 = 5 * 86_400_000;

/// `x-test-user: <id>:<trust>`
struct HeaderAuth;
impl PoolAuth for HeaderAuth {
    fn caller(&self, h: &HeaderMap) -> Option<Caller> {
        let v = h.get("x-test-user")?.to_str().ok()?;
        let (u, t) = v.split_once(':')?;
        Some(Caller { user_id: u.into(), trust: t.into(), family: None })
    }
}

/// `x-test-admin: <id>`, and for writes `x-sudo: 1`.
struct HeaderAdmin;
impl PoolAdminGuard for HeaderAdmin {
    fn admin(&self, h: &HeaderMap, write: bool) -> Result<String, PoolError> {
        let Some(id) = h.get("x-test-admin").and_then(|v| v.to_str().ok()) else { return Err(PoolError::new(401, "unauthorized")) };
        if write && h.get("x-sudo").is_none() {
            return Err(PoolError::new(403, "sudo_required"));
        }
        Ok(id.to_string())
    }
}

struct W {
    app: Router,
    st: Arc<PoolState>,
    notices: Arc<Mutex<Vec<PoolNotice>>>,
    _d: tempfile::TempDir,
}
fn world() -> W {
    let dir = tempfile::tempdir().unwrap();
    let mut c = db::open(&dir.path().join("t.db")).unwrap();
    db::migrate(&mut c, &Path::new(env!("CARGO_MANIFEST_DIR")).join("../worker/migrations")).unwrap();
    c.execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES ('t', 't@x.org', 'T', 'teacher', 1)", []).unwrap();
    c.execute("INSERT INTO pool_invite_redemptions (user_id, invite_id, at) VALUES ('t', 'i', 1)", []).unwrap();
    let notices = Arc::new(Mutex::new(vec![]));
    let sink = notices.clone();
    let st = Arc::new(PoolState {
        conn: Mutex::new(c),
        store: BlobStore::new(dir.path().join("blobs")).unwrap(),
        core: Core::new(Some(KEY.into())),
        fp: Fingerprinter::from_root_hex(ROOT).unwrap(),
        keys: PoolKeys::from_secret("test-secret"),
        limit_key: [3u8; 32],
        ip_prefix: 64,
        allowed_origins: vec!["https://app.example".into()],
        auth: Box::new(HeaderAuth),
        admin: Box::new(HeaderAdmin),
        clock: Arc::new(|| NOW),
        heavy: HeavySlots::default(),
        opens: OpenReads::new(),
        heavy_wait: Duration::from_secs(1),
        body_deadline: Duration::from_secs(2),
        notify: Arc::new(move |n| sink.lock().unwrap().extend(n)),
    });
    W { app: router(st.clone()), st, notices, _d: dir }
}
fn req(method: &str, uri: &str, user: Option<&str>, ct: Option<&str>, body: Vec<u8>) -> HttpRequest<Body> {
    let mut b = HttpRequest::builder().method(method).uri(uri).header("x-forwarded-for", "203.0.113.5");
    if let Some(u) = user {
        b = b.header("x-test-user", u);
    }
    if let Some(c) = ct {
        b = b.header("content-type", c);
    }
    b.header("content-length", body.len().to_string()).body(Body::from(body)).unwrap()
}
async fn send(w: &W, r: HttpRequest<Body>) -> (u16, Value, HeaderMap) {
    let res = w.app.clone().oneshot(r).await.unwrap();
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null), headers)
}
fn publish_body(publish_id: &str) -> Vec<u8> {
    let words = ["apple", "river", "stone", "cloud", "ember", "maple", "orbit", "quartz"];
    let answers: Vec<Value> = words.iter().enumerate().map(|(i, t)| json!({ "text": t, "correct": i == 3, "locked": false })).collect();
    let q = json!({ "id": "q", "stem": "What is the capital of France?", "kind": { "Mc": { "answers": answers } }, "points": null, "difficulty": null, "topics": [], "image": null, "explanation": "because", "figure": null, "created": 1, "modified": 1 });
    let meta = json!({
        "publish_id": publish_id, "hide_key": false, "license": "CC-BY-4.0", "visibility": "unlisted",
        "attestation": { "accepted": true, "text_rev": "2026-10-19" },
        "attest": { "own_work": true, "terms_version": crate::pool::license::POOL_TERMS_VERSION },
        "meta": { "title": "Q", "subject": "S" }
    });
    let payload = json!({ "schema_version": 2, "bank": { "id": "local", "name": "B", "questions": [q], "created": 1, "modified": 1 } });
    let mut out = meta.to_string().into_bytes();
    out.push(b'\n');
    out.extend(payload.to_string().into_bytes());
    out
}
const T: Option<&str> = Some("t:teacher");
const OID: &str = "00000000-0000-4000-8000-000000000001";
const OIDT: &str = "00000000-0000-4000-8000-000000000001:teacher";

#[tokio::test]
async fn unknown_paths_are_404_and_unsigned_requests_are_401() {
    let w = world();
    assert_eq!(send(&w, req("GET", "/items/a/b/c", T, None, vec![])).await.0, 404);
    let (s, b, h) = send(&w, req("GET", "/items", None, None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (401, json!("unauthorized")));
    assert!(h.get("www-authenticate").is_some());
}

#[tokio::test]
async fn a_wrong_method_is_a_405_with_allow() {
    let w = world();
    let (s, b, h) = send(&w, req("DELETE", "/items", T, None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (405, json!("method_not_allowed")));
    assert_eq!(h.get("allow").unwrap(), "GET, POST");
}

#[tokio::test]
async fn a_request_without_a_forwarded_address_is_a_403() {
    let w = world();
    let r = HttpRequest::builder().method("GET").uri("/items").header("x-test-user", "t:teacher").body(Body::empty()).unwrap();
    let (s, b, _) = send(&w, r).await;
    assert_eq!((s, b["error"].clone()), (403, json!("client_ip_required")));
}

#[tokio::test]
async fn prefs_round_trip_and_a_bad_body_is_refused() {
    let w = world();
    let (s, b, _) = send(&w, req("GET", "/items/prefs", T, None, vec![])).await;
    assert_eq!((s, b["keep_on_delete"].clone()), (200, Value::Null));
    let (s, b, _) = send(&w, req("PUT", "/items/prefs", T, Some("application/json"), br#"{"keep_on_delete":true}"#.to_vec())).await;
    assert_eq!((s, b["keep_on_delete"].clone()), (200, json!(true)));
    let (_, b, _) = send(&w, req("GET", "/items/prefs", T, None, vec![])).await;
    assert_eq!(b["keep_on_delete"], json!(true));
    let (s, b, _) = send(&w, req("PUT", "/items/prefs", T, Some("application/json"), br#"{"keep_on_delete":"yes"}"#.to_vec())).await;
    assert_eq!((s, b["error"].clone()), (400, json!("invalid_request")));
    let (s, b, _) = send(&w, req("PUT", "/items/prefs", T, Some("text/plain"), b"{}".to_vec())).await;
    assert_eq!((s, b["error"].clone()), (415, json!("unsupported_media_type")));
}

#[tokio::test]
async fn a_body_needs_a_length_and_a_small_enough_one() {
    let w = world();
    let r = HttpRequest::builder().method("PUT").uri("/items/prefs").header("x-forwarded-for", "1.1.1.1").header("x-test-user", "t:teacher").header("content-type", "application/json").body(Body::empty()).unwrap();
    let (s, b, _) = send(&w, r).await;
    assert_eq!((s, b["error"].clone()), (411, json!("length_required")));
    let big = vec![b' '; 70 * 1024];
    let (s, b, _) = send(&w, req("PUT", "/items/prefs", T, Some("application/json"), big)).await;
    assert_eq!((s, b["error"].clone()), (413, json!("body_too_large")));
}

#[tokio::test]
async fn publish_list_mine_and_delete_work_over_http() {
    let w = world();
    let ct = Some("application/vnd.vershion.publish");
    let (s, b, _) = send(&w, req("POST", "/items", T, ct, publish_body("AAAAAAAAAAAAAAAAAAAAAA"))).await;
    assert_eq!(s, 201, "{b}");
    let item = b["item_id"].as_str().unwrap().to_string();
    let (s, b, _) = send(&w, req("GET", "/items?scope=mine", T, None, vec![])).await;
    assert_eq!(s, 200);
    assert_eq!(b["items"].as_array().map(Vec::len), Some(1), "{b}");
    let (s, b, _) = send(&w, req("GET", "/items/mine", T, None, vec![])).await;
    assert_eq!((s, b["items"].as_array().map(Vec::len)), (200, Some(1)));
    // A preview stores nothing; a replay answers the first result.
    let (s, b, _) = send(&w, req("POST", "/items/preview", T, ct, publish_body("BBBBBBBBBBBBBBBBBBBBBB"))).await;
    assert_eq!((s, b["dry_run"].clone()), (200, json!(true)));
    let (s, b, _) = send(&w, req("POST", "/items", T, ct, publish_body("AAAAAAAAAAAAAAAAAAAAAA"))).await;
    assert_eq!((s, b["replayed"].clone()), (200, json!(true)));
    let (s, _, _) = send(&w, req("DELETE", &format!("/items/{item}"), T, None, vec![])).await;
    assert_eq!(s, 200);
    let n: i64 = w.st.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM items WHERE removed_at IS NOT NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    let _ = &w.notices;
}

fn add_user(w: &W, id: &str) {
    let c = w.st.conn.lock().unwrap();
    c.execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES (?1, ?2, 'O', 'teacher', 1)", rusqlite::params![id, format!("{id}@x.org")]).unwrap();
    c.execute("INSERT INTO pool_invite_redemptions (user_id, invite_id, at) VALUES (?1, 'i', 1)", [id]).unwrap();
}
async fn published(w: &W, user: &str, publish_id: &str, visibility: &str) -> String {
    let mut body = publish_body(publish_id);
    if visibility == "public" {
        let nl = body.iter().position(|b| *b == b'\n').unwrap();
        let mut meta: Value = serde_json::from_slice(&body[..nl]).unwrap();
        meta["visibility"] = json!("public");
        let mut out = meta.to_string().into_bytes();
        out.extend_from_slice(&body[nl..]);
        body = out;
    }
    let (s, b, _) = send(w, req("POST", "/items", Some(user), Some("application/vnd.vershion.publish"), body)).await;
    assert_eq!(s, 201, "{b}");
    b["item_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_item_is_read_with_an_etag_head_and_not_modified() {
    let w = world();
    let item = published(&w, "t:teacher", "AAAAAAAAAAAAAAAAAAAAAA", "unlisted").await;
    let uri = format!("/items/{item}");
    let res = w.app.clone().oneshot(req("GET", &uri, T, None, vec![])).await.unwrap();
    assert_eq!(res.status(), 200);
    let etag = res.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["item"]["id"], json!(item));
    assert!(v["payload"]["bank"].is_object());
    // HEAD sends the headers a GET would, including the exact length.
    let head = w.app.clone().oneshot(req("HEAD", &uri, T, None, vec![])).await.unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers().get("etag").unwrap().to_str().unwrap(), etag);
    assert_eq!(head.headers().get("content-length").unwrap().to_str().unwrap(), bytes.len().to_string());
    // A matching If-None-Match (weak form too) is a 304 with no body.
    let mut r = req("GET", &uri, T, None, vec![]);
    r.headers_mut().insert("if-none-match", format!("W/{etag}").parse().unwrap());
    assert_eq!(w.app.clone().oneshot(r).await.unwrap().status(), 304);
    // Someone else's unlisted item is a 404.
    add_user(&w, "o");
    let (s, b, _) = send(&w, req("GET", &uri, Some("o:teacher"), None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (404, json!("not_found")));
    let (s, _, _) = send(&w, req("GET", "/items/nothex", Some("o:teacher"), None, vec![])).await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn another_teacher_imports_a_public_item_and_the_import_is_recorded() {
    let w = world();
    let item = published(&w, "t:teacher", "AAAAAAAAAAAAAAAAAAAAAA", "public").await;
    add_user(&w, "o");
    let (s, b, _) = send(&w, req("POST", &format!("/items/{item}/import"), Some("o:teacher"), None, vec![])).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!((b["recorded"].clone(), b["previously_imported_versions"].clone()), (json!(true), json!([])));
    assert!(b["payload"].is_object());
    let n: i64 = w.st.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM imports WHERE user_id = 'o' AND kind = 'import'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn blob_uploads_check_the_sha_and_the_hash_before_anything_is_stored() {
    let w = world();
    let (s, b, _) = send(&w, req("PUT", "/blobs/xyz", T, Some("image/png"), vec![1, 2, 3])).await;
    assert_eq!((s, b["error"].clone(), b["field"].clone()), (400, json!("invalid_request"), json!("sha256")));
    let sha = "a".repeat(64);
    let (s, b, _) = send(&w, req("PUT", &format!("/blobs/{sha}"), T, Some("image/png"), vec![1, 2, 3])).await;
    assert_eq!((s, b["error"].clone()), (422, json!("hash_mismatch")));
    let n: i64 = w.st.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM pending_blobs", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn invite_redemption_and_the_export_freshness_rule_answer_over_http() {
    let w = world();
    w.st.conn.lock().unwrap().execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES ('n', 'n@x.org', 'N', 'teacher', 1)", []).unwrap();
    // (An account that already holds a redemption is told so.)
    let (s, b, _) = send(&w, req("POST", "/me/invite", T, Some("application/json"), br#"{"code":"ABCDEFGH23456789ABCDEFGH"}"#.to_vec())).await;
    assert_eq!((s, b["already"].clone()), (200, json!(true)));
    let (s, b, _) = send(&w, req("POST", "/me/invite", Some("n:teacher"), Some("application/json"), br#"{"code":"ABCDEFGH23456789ABCDEFGH"}"#.to_vec())).await;
    assert_eq!((s, b["error"].clone()), (422, json!("invite_invalid")), "{b}");
    // The export needs a login in the last 24 hours.
    let (s, b, _) = send(&w, req("GET", "/me/export", T, None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (403, json!("reauth_required")));
}

fn jreq(method: &str, uri: &str, user: &str, body: Value) -> HttpRequest<Body> {
    req(method, uri, Some(user), Some("application/json"), body.to_string().into_bytes())
}

#[tokio::test]
async fn a_circle_is_created_joined_with_a_code_and_managed_over_http() {
    let w = world();
    add_user(&w, OID);
    let (s, b, _) = send(&w, jreq("POST", "/circles", "t:teacher", json!({ "name": "Algebra team" }))).await;
    assert_eq!(s, 201, "{b}");
    let cid = b["circle"]["id"].as_str().unwrap().to_string();
    let (s, b, _) = send(&w, req("GET", "/circles", T, None, vec![])).await;
    assert_eq!((s, b["circles"].as_array().map(Vec::len)), (200, Some(1)), "{b}");
    let (s, b, _) = send(&w, req("GET", &format!("/circles/{cid}"), T, None, vec![])).await;
    assert_eq!((s, b["circle"]["role"].clone()), (200, json!("owner")), "{b}");
    // An invite code, then the other teacher previews and joins with it.
    let (s, b, _) = send(&w, jreq("POST", &format!("/circles/{cid}/invites"), "t:teacher", json!({ "role": "editor" }))).await;
    assert_eq!(s, 201, "{b}");
    let code = b["code"].as_str().unwrap().to_string();
    let (s, b, _) = send(&w, jreq("POST", "/circles/join/preview", OIDT, json!({ "code": code }))).await;
    assert_eq!((s, b["role"].clone()), (200, json!("editor")), "{b}");
    let (s, b, _) = send(&w, jreq("POST", "/circles/join", OIDT, json!({ "code": code }))).await;
    assert_eq!((s, b["ok"].clone()), (200, json!(true)), "{b}");
    let (s, b, _) = send(&w, req("GET", &format!("/circles/{cid}/activity"), T, None, vec![])).await;
    assert_eq!(s, 200, "{b}");
    // The owner changes the member's role, the member leaves, and the owner closes and reopens the circle.
    let (s, b, _) = send(&w, jreq("POST", &format!("/circles/{cid}/members/role"), "t:teacher", json!({ "user_id": OID, "role": "viewer" }))).await;
    assert_eq!(s, 200, "{b}");
    let (s, _, _) = send(&w, req("POST", &format!("/circles/{cid}/leave"), Some(OIDT), None, vec![])).await;
    assert_eq!(s, 200);
    let (s, _, _) = send(&w, req("DELETE", &format!("/circles/{cid}"), T, None, vec![])).await;
    assert_eq!(s, 200);
    let (s, _, _) = send(&w, req("POST", &format!("/circles/{cid}/reopen"), T, None, vec![])).await;
    assert_eq!(s, 200);
    // A stranger sees nothing of it.
    let (s, b, _) = send(&w, req("GET", &format!("/circles/{cid}"), Some(OIDT), None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (404, json!("not_found")));
}

#[tokio::test]
async fn circle_bodies_are_checked_and_a_pending_account_may_join_but_not_create() {
    let w = world();
    let (s, b, _) = send(&w, jreq("POST", "/circles", "t:teacher", json!({ "name": "" }))).await;
    assert_eq!((s, b["error"].clone(), b["field"].clone()), (400, json!("invalid_request"), json!("name")));
    w.st.conn.lock().unwrap().execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES ('p', 'p@x.org', 'P', 'pending', 1)", []).unwrap();
    let (s, b, _) = send(&w, jreq("POST", "/circles", "p:pending", json!({ "name": "Mine" }))).await;
    assert_eq!((s, b["error"].clone()), (403, json!("account_not_approved")));
    let (s, b, _) = send(&w, jreq("POST", "/circles/join", "p:pending", json!({ "code": "C-ABCD-EFGH-2345-6789-ABCD-EFGH" }))).await;
    assert_eq!((s, b["error"].clone()), (422, json!("circle_invite_invalid")), "{b}");
    // An empty heads list is fine without a body.
    let (s, _, _) = send(&w, req("POST", "/circles/heads", Some("p:pending"), None, vec![])).await;
    assert_ne!(s, 501);
}

/// A circle owned by `t` with one bank of theirs (rows written directly: a bank is normally created by a send).
async fn circle_with_bank(w: &W) -> (String, String) {
    let (s, b, _) = send(w, jreq("POST", "/circles", "t:teacher", json!({ "name": "Team" }))).await;
    assert_eq!(s, 201, "{b}");
    let cid = b["circle"]["id"].as_str().unwrap().to_string();
    let bid = "fedcba9876543210fedcba9876543210".to_string();
    let c = w.st.conn.lock().unwrap();
    let required: Vec<String> = {
        let mut st = c.prepare("SELECT name FROM pragma_table_info('circle_banks') WHERE \"notnull\" = 1 AND dflt_value IS NULL").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
    };
    let vals: Vec<String> = required.iter().map(|n| if n == "license" { "'CC-BY-4.0'".to_string() } else if n.ends_with("_at") || n.contains("count") || n.contains("version") { "0".to_string() } else { "''".to_string() }).collect();
    c.execute(&format!("INSERT INTO circle_banks ({}) VALUES ({})", required.join(", "), vals.join(", ")), []).unwrap();
    c.execute("UPDATE circle_banks SET id = ?1, circle_id = ?2, author_id = 't', head_version = 1, created_at = ?3, updated_at = ?3 WHERE rowid = last_insert_rowid()", rusqlite::params![bid, cid, NOW]).unwrap();
    (cid, bid)
}

#[tokio::test]
async fn bank_routes_answer_for_members_and_hide_the_bank_from_strangers() {
    let w = world();
    let (cid, bid) = circle_with_bank(&w).await;
    let base = format!("/circles/{cid}/banks/{bid}");
    let (s, b, _) = send(&w, req("GET", &format!("{base}/versions"), T, None, vec![])).await;
    assert_eq!(s, 200, "{b}");
    let (s, b, _) = send(&w, req("GET", &format!("{base}/changes"), T, None, vec![])).await;
    assert_eq!(s, 200, "{b}");
    let (s, b, _) = send(&w, req("DELETE", &base, T, None, vec![])).await;
    assert_eq!(s, 200, "{b}");
    let (s, b, _) = send(&w, req("POST", &format!("{base}/undelete"), T, None, vec![])).await;
    assert_eq!(s, 200, "{b}");
    let (s, b, _) = send(&w, jreq("PATCH", &base, "t:teacher", json!({ "nonsense": 1 }))).await;
    assert_eq!((s, b["error"].clone(), b["field"].clone()), (400, json!("invalid_request"), json!("nonsense")));
    // A teacher outside the circle gets the same 404 whether or not the bank exists.
    add_user(&w, OID);
    let (s, b, _) = send(&w, req("GET", &format!("{base}/versions"), Some(OIDT), None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (404, json!("not_found")));
    let (s, _, _) = send(&w, jreq("PATCH", &base, OIDT, json!({ "license": "CC-BY-4.0" }))).await;
    assert_eq!(s, 404);
}

/// A readable head version for the bank: a row and a stored body.
fn add_head_version(w: &W, bid: &str) {
    let key = format!("circles/test/{bid}/v1.json");
    w.st.store.put(&key, br#"{"schema_version":2,"bank":{"name":"B","questions":[]}}"#).unwrap();
    let c = w.st.conn.lock().unwrap();
    let required: Vec<String> = {
        let mut st = c.prepare("SELECT name FROM pragma_table_info('circle_versions') WHERE \"notnull\" = 1 AND dflt_value IS NULL").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
    };
    let vals: Vec<String> = required.iter().map(|n| if n == "license" { "'CC-BY-4.0'".to_string() } else if n == "status" { "'current'".to_string() } else if n.ends_with("_at") || n.contains("count") || n == "version" || n.ends_with("_size") || n.ends_with("_bytes") { "0".to_string() } else { "''".to_string() }).collect();
    c.execute(&format!("INSERT INTO circle_versions ({}) VALUES ({})", required.join(", "), vals.join(", ")), []).unwrap();
    c.execute("UPDATE circle_versions SET id = 'v1', bank_id = ?1, version = 1, status = 'current', full_key = ?2, committed_at = ?3 WHERE rowid = last_insert_rowid()", rusqlite::params![bid, key, NOW]).unwrap();
    c.execute("UPDATE circle_banks SET head_version_id = 'v1' WHERE id = ?1", [bid]).unwrap();
}

#[tokio::test]
async fn a_bank_is_read_with_an_etag_head_and_not_modified_and_viewers_of_hidden_keys_are_held_back() {
    let w = world();
    let (cid, bid) = circle_with_bank(&w).await;
    add_head_version(&w, &bid);
    let base = format!("/circles/{cid}/banks/{bid}");
    let res = w.app.clone().oneshot(req("GET", &base, T, None, vec![])).await.unwrap();
    assert_eq!(res.status(), 200);
    let etag = res.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!((v["bank"]["version"].clone(), v["bank"]["is_author"].clone()), (json!(1), json!(true)));
    assert!(v["payload"]["bank"].is_object());
    let head = w.app.clone().oneshot(req("HEAD", &base, T, None, vec![])).await.unwrap();
    assert_eq!(head.headers().get("content-length").unwrap().to_str().unwrap(), bytes.len().to_string());
    let mut r = req("GET", &base, T, None, vec![]);
    r.headers_mut().insert("if-none-match", etag.parse().unwrap());
    assert_eq!(w.app.clone().oneshot(r).await.unwrap().status(), 304);
    // The same through the numbered form; a version past the head is a 404.
    let (s, b, _) = send(&w, req("GET", &format!("{base}/versions/1"), T, None, vec![])).await;
    assert_eq!((s, b["bank"]["version"].clone()), (200, json!(1)));
    let (s, _, _) = send(&w, req("GET", &format!("{base}/versions/2"), T, None, vec![])).await;
    assert_eq!(s, 404);
    // A viewer of a bank that hides its keys is refused a version whose served form was never checked.
    add_user(&w, OID);
    {
        let c = w.st.conn.lock().unwrap();
        c.execute("INSERT INTO circle_members (circle_id, user_id, role, joined_at, join_seq) VALUES (?1, ?2, 'viewer', 1, 99)", rusqlite::params![cid, OID]).unwrap();
        c.execute("UPDATE circle_banks SET hide_key = 1 WHERE id = ?1", [&bid]).unwrap();
    }
    let (s, b, _) = send(&w, req("GET", &base, Some(OIDT), None, vec![])).await;
    assert_eq!(s, 409, "{b}");
}

fn send_body(commit: &str, extra: Value) -> Vec<u8> {
    let words = ["apple", "river", "stone", "cloud", "ember", "maple", "orbit", "quartz"];
    let answers: Vec<Value> = words.iter().enumerate().map(|(i, t)| json!({ "text": t, "correct": i == 3, "locked": false })).collect();
    let q = json!({ "id": "q", "stem": "What is the capital of France?", "kind": { "Mc": { "answers": answers } }, "points": null, "difficulty": null, "topics": [], "image": null, "explanation": "because", "figure": null, "created": 1, "modified": 1 });
    let mut meta = json!({ "commit_id": commit, "license": "circle-only", "meta": { "title": "Quiz", "subject": "Science" }, "attest": { "own_work": true, "terms_version": crate::pool::license::POOL_TERMS_VERSION } });
    for (k, v) in extra.as_object().unwrap() {
        meta[k] = v.clone();
    }
    let payload = json!({ "schema_version": 2, "bank": { "id": "local", "name": "B", "questions": [q], "created": 1, "modified": 1 } });
    let mut out = meta.to_string().into_bytes();
    out.push(b'\n');
    out.extend(payload.to_string().into_bytes());
    out
}
const PUB: Option<&str> = Some("application/vnd.vershion.publish");

#[tokio::test]
async fn a_bank_is_sent_to_a_circle_replayed_and_a_second_version_follows_the_first() {
    let w = world();
    let (s, b, _) = send(&w, jreq("POST", "/circles", "t:teacher", json!({ "name": "Team" }))).await;
    assert_eq!(s, 201, "{b}");
    let cid = b["circle"]["id"].as_str().unwrap().to_string();
    let c1 = "aaaaaaaaaaaaaaaaaaaaaaaa";
    let (s, b, _) = send(&w, req("POST", &format!("/circles/{cid}/banks"), T, PUB, send_body(c1, json!({})))).await;
    assert_eq!(s, 201, "{b}");
    let bid = b["bank_id"].as_str().or_else(|| b["bank"]["id"].as_str()).unwrap().to_string();
    // The same request again is the first answer, replayed.
    let (s, b2, _) = send(&w, req("POST", &format!("/circles/{cid}/banks"), T, PUB, send_body(c1, json!({})))).await;
    assert_eq!((s, b2["replayed"].clone()), (200, json!(true)), "{b2}");
    // A second version, based on the first; and one based on a stale head is a 409.
    let c2 = "bbbbbbbbbbbbbbbbbbbbbbbb";
    let (s, b, _) = send(&w, req("PUT", &format!("/circles/{cid}/banks/{bid}"), T, PUB, send_body(c2, json!({ "base_version": 1, "confirm_large_change": true })))).await;
    assert_eq!(s, 200, "{b}");
    let c3 = "cccccccccccccccccccccccc";
    let (s, _, _) = send(&w, req("PUT", &format!("/circles/{cid}/banks/{bid}"), T, PUB, send_body(c3, json!({ "base_version": 1 })))).await;
    assert_eq!(s, 409);
    let (s, b, _) = send(&w, req("GET", &format!("/circles/{cid}/banks/{bid}"), T, None, vec![])).await;
    assert_eq!((s, b["bank"]["version"].clone()), (200, json!(2)), "{b}");
    // Wrong media type and a stranger.
    let (s, _, _) = send(&w, req("POST", &format!("/circles/{cid}/banks"), T, Some("application/json"), vec![])).await;
    assert_eq!(s, 415);
    add_user(&w, OID);
    let (s, _, _) = send(&w, req("POST", &format!("/circles/{cid}/banks"), Some(OIDT), PUB, send_body("dddddddddddddddddddddddd", json!({})))).await;
    assert_eq!(s, 404);
}

fn areq(method: &str, uri: &str, sudo: bool, body: Option<Value>) -> HttpRequest<Body> {
    let bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
    let mut b = HttpRequest::builder().method(method).uri(uri).header("x-forwarded-for", "203.0.113.5").header("x-test-admin", "a");
    if sudo {
        b = b.header("x-sudo", "1");
    }
    if !bytes.is_empty() {
        b = b.header("content-type", "application/json");
    }
    b.header("content-length", bytes.len().to_string()).body(Body::from(bytes)).unwrap()
}

#[tokio::test]
async fn admin_routes_need_the_guard_a_sudo_token_for_writes_and_work_on_an_item() {
    let w = world();
    // No admin, wrong method, unknown path.
    let r = HttpRequest::builder().method("GET").uri("/admin/pool/reports").body(Body::empty()).unwrap();
    assert_eq!(send(&w, r).await.0, 401);
    assert_eq!(send(&w, areq("DELETE", "/admin/pool/reports", false, None)).await.0, 405);
    assert_eq!(send(&w, areq("GET", "/admin/pool/nothing", false, None)).await.0, 404);
    let (s, b, _) = send(&w, areq("GET", "/admin/pool/reports", false, None)).await;
    assert_eq!((s, b["items"].clone()), (200, json!([])), "{b}");
    let (s, b, _) = send(&w, areq("GET", "/admin/pool/flags", false, None)).await;
    assert_eq!((s, b["total_open"].clone()), (200, json!(0)), "{b}");
    let (s, b, _) = send(&w, areq("GET", "/admin/pool/key", false, None)).await;
    assert_eq!((s, b["match"].clone()), (200, json!(true)), "{b}");
    // A write without sudo is refused before its body is read.
    let (s, b, _) = send(&w, areq("POST", "/admin/pool/hold", false, Some(json!({ "item_id": "0".repeat(32) })))).await;
    assert_eq!((s, b["error"].clone()), (403, json!("sudo_required")));
    // A published item: read in full, held, released.
    let item = published(&w, "t:teacher", &"1".repeat(32), "public").await;
    let (s, b, _) = send(&w, areq("GET", &format!("/admin/pool/item?id={item}"), false, None)).await;
    assert_eq!(s, 200, "{b}");
    assert!(b["payload_full"]["bank"].is_object(), "{b}");
    let (s, b, _) = send(&w, areq("POST", "/admin/pool/hold", true, Some(json!({ "item_id": item, "note": "check" })))).await;
    assert_eq!((s, b["changed"].clone()), (200, json!(true)), "{b}");
    let (s, b, _) = send(&w, areq("GET", &format!("/admin/pool/item?id={item}"), false, None)).await;
    assert_eq!((s, b["holds"].as_array().map(Vec::len)), (200, Some(1)), "{b}");
    let (s, b, _) = send(&w, areq("POST", "/admin/pool/hold", true, Some(json!({ "item_id": "nope" })))).await;
    assert_eq!((s, b["field"].clone()), (400, json!("item_id")));
}

#[tokio::test]
async fn the_dmca_and_limit_admin_routes_record_list_and_refuse_bad_input() {
    let w = world();
    let notice = json!({ "complainant_name": "A Owner", "complainant_contact": "a@owner.example", "work_desc": "my quiz", "material_desc": "item 1", "has_signature": true, "has_good_faith": true, "has_perjury_stmt": false });
    let (s, b, _) = send(&w, areq("POST", "/admin/dmca/notices", true, Some(notice))).await;
    assert_eq!((s, b["status"].clone()), (201, json!("deficient")), "{b}");
    let (s, b, _) = send(&w, areq("GET", "/admin/dmca/notices", false, None)).await;
    assert_eq!((s, b["items"].as_array().map(Vec::len)), (200, Some(1)), "{b}");
    let (s, b, _) = send(&w, areq("GET", "/admin/dmca/actions", false, None)).await;
    assert_eq!((s, b["items"].clone()), (200, json!([])));
    let (s, b, _) = send(&w, areq("PUT", "/admin/pool/limits", true, Some(json!({ "user_id": "*", "metric": "nonsense", "value": 1 })))).await;
    assert_eq!((s, b["field"].clone()), (400, json!("metric")), "{b}");
    let (s, b, _) = send(&w, areq("GET", "/admin/dmca/copies", false, None)).await;
    assert_eq!((s, b["field"].clone()), (400, json!("action_id")), "{b}");
    assert_eq!(send(&w, areq("POST", "/admin/dmca/notices", false, Some(json!({})))).await.0, 403);
}

#[tokio::test]
async fn invites_are_issued_listed_and_revoked_and_circles_are_listed_by_an_admin() {
    let w = world();
    let (s, b, _) = send(&w, areq("POST", "/admin/pool/invites", true, Some(json!({ "max_uses": 2, "note": "pilot" })))).await;
    assert_eq!((s, b["shown_once"].clone()), (201, json!(true)), "{b}");
    let id = b["invite_id"].as_str().unwrap().to_string();
    let (s, b, _) = send(&w, areq("GET", "/admin/pool/invites", false, None)).await;
    assert_eq!((s, b["invites"].as_array().map(Vec::len)), (200, Some(1)), "{b}");
    let (s, b, _) = send(&w, areq("GET", &format!("/admin/pool/invites?id={id}"), false, None)).await;
    assert_eq!((s, b["invite"]["redeemed_by"].clone()), (200, json!([])), "{b}");
    let (s, _, _) = send(&w, areq("POST", "/admin/pool/invites/revoke", true, Some(json!({ "invite_id": id })))).await;
    assert_eq!(s, 200);
    let (s, b, _) = send(&w, areq("POST", "/admin/pool/invites/revoke", true, Some(json!({ "invite_id": id })))).await;
    assert_eq!((s, b["error"].clone()), (409, json!("already_revoked")));
    let (s, b, _) = send(&w, areq("GET", "/admin/pool/circles", false, None)).await;
    assert_eq!(s, 200, "{b}");
    let (s, b, _) = send(&w, areq("GET", "/admin/pool/circle-reports", false, None)).await;
    assert_eq!(s, 200, "{b}");
    let (s, _, _) = send(&w, areq("GET", &format!("/admin/pool/circle?id={}", "0".repeat(32)), false, None)).await;
    assert_eq!(s, 404);
}

// Sweep: every route the Worker serves, with every method, against the Rust router.

const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// One concrete path for each variant of `Route` (a new variant without a sample here fails the count below).
fn sample_paths() -> Vec<String> {
    let (c, b, h) = ("a".repeat(32), "b".repeat(32), "e".repeat(64));
    let p = |s: &str| s.replace("{c}", &c).replace("{b}", &b).replace("{h}", &h);
    [
        "/items", "/items/preview", "/items/abc/preview", "/items/mine", "/items/prefs", "/items/versions", "/items/abc", "/items/abc/undelete", "/items/abc/import",
        "/items/abc/report", "/items/abc/appeal", "/items/abc/counter-notice", "/items/abc/blobs/{h}", "/blobs/{h}", "/me/export", "/me/invite", "/circles",
        "/circles/join/preview", "/circles/join", "/circles/heads", "/circles/{c}", "/circles/{c}/reopen", "/circles/{c}/activity", "/circles/{c}/invites",
        "/circles/{c}/invites/revoke", "/circles/{c}/invites/email", "/circles/{c}/leave", "/circles/{c}/members/remove", "/circles/{c}/members/role",
        "/circles/{c}/transfer", "/circles/{c}/transfer/accept", "/circles/{c}/transfer/cancel", "/circles/{c}/banks", "/circles/{c}/banks/{b}",
        "/circles/{c}/banks/{b}/undelete", "/circles/{c}/banks/{b}/report", "/circles/{c}/banks/{b}/purge", "/circles/{c}/banks/{b}/blobs/{h}",
        "/circles/{c}/banks/{b}/versions", "/circles/{c}/banks/{b}/versions/1", "/circles/{c}/banks/{b}/changes", "/circles/{c}/banks/{b}/merge",
        "/circles/{c}/banks/{b}/rollback", "/circles/{c}/banks/{b}/trim",
    ]
    .iter()
    .map(|s| p(s))
    .collect()
}

#[test]
fn the_sweep_covers_every_route_variant() {
    use crate::pool::routetable::route_of;
    let kinds: std::collections::HashSet<_> = sample_paths().iter().map(|p| std::mem::discriminant(&route_of(p).unwrap_or_else(|| panic!("no route for {p}")))).collect();
    // 44 handlers in the Worker's ROUTES table (worker/src/pool/index.ts).
    assert_eq!(kinds.len(), 44);
}

#[tokio::test]
async fn no_pool_route_and_method_falls_through_to_not_ported() {
    use crate::pool::routetable::route_of;
    let w = world();
    for path in sample_paths() {
        let allowed = route_of(&path).unwrap().methods();
        for m in METHODS {
            let (s, b, h) = send(&w, req(m, &path, T, None, vec![])).await;
            assert_ne!(s, 501, "{m} {path} is not ported: {b}");
            assert_ne!(b["error"], json!("not_ported"), "{m} {path}");
            if !allowed.contains(&m) {
                assert_eq!(s, 405, "{m} {path} should be refused");
                assert!(h.get("allow").is_some(), "{m} {path} lacks Allow");
            }
        }
    }
}

#[tokio::test]
async fn no_admin_route_and_method_falls_through_to_not_ported() {
    let w = world();
    let mut paths: Vec<&str> = crate::pool::adminroutes::TABLE.iter().map(|(_, p, _)| *p).collect();
    paths.sort();
    paths.dedup();
    // 33 in worker/src/pool/admin.ts, 9 in circleadmin.ts, 2 in invites.ts (a GET and a POST on one path count once).
    assert_eq!(paths.len(), 44, "the Worker serves 44 admin paths");
    for path in paths {
        for m in METHODS {
            let listed = crate::pool::adminroutes::TABLE.iter().any(|(tm, tp, _)| *tm == m && *tp == path);
            let (s, b, _) = send(&w, areq(m, path, true, None)).await;
            assert_ne!(s, 501, "{m} {path} is not ported: {b}");
            assert_ne!(b["error"], json!("not_ported"), "{m} {path}");
            if !listed {
                assert_eq!(s, 405, "{m} {path} should be refused");
            }
        }
    }
}

#[tokio::test]
async fn pool_routes_answer_preflight_and_carry_cors_headers() {
    let w = world();
    let pre = |path: &str, origin: &str| HttpRequest::builder().method("OPTIONS").uri(path.to_string()).header("origin", origin.to_string()).body(Body::empty()).unwrap();
    for path in ["/items", "/items/abc", "/circles", "/blobs/abc", "/me/export", "/admin/pool/flags", "/admin/dmca/notices"] {
        let (s, _, h) = send(&w, pre(path, "https://app.example")).await;
        assert_eq!(s, 204, "{path}");
        assert_eq!(h["access-control-allow-origin"], "https://app.example");
        assert_eq!(h["access-control-allow-methods"], "GET, HEAD, POST, PUT, PATCH, DELETE");
        assert_eq!(send(&w, pre(path, "https://evil.example")).await.0, 403, "{path}");
    }
    // A real reply (here a 401) carries the headers for an allowed origin, and none for another.
    let get = |origin: &str| HttpRequest::builder().method("GET").uri("/items").header("origin", origin.to_string()).header("x-forwarded-for", "203.0.113.5").body(Body::empty()).unwrap();
    let (_, _, h) = send(&w, get("https://app.example")).await;
    assert_eq!(h["access-control-allow-origin"], "https://app.example");
    let (_, _, h) = send(&w, get("https://evil.example")).await;
    assert!(h.get("access-control-allow-origin").is_none());
}

// ---- /me/presets/<name>: a teacher's own settings ----------------------------------------------------

fn preset(at: u64, extra: Value) -> Vec<u8> {
    let mut m = extra.as_object().cloned().unwrap_or_default();
    m.insert("updated_at".into(), json!(at));
    Value::Object(m).to_string().into_bytes()
}
const JSON: Option<&str> = Some("application/json");

#[tokio::test]
async fn a_preset_round_trips_and_nothing_saved_yet_is_a_plain_404() {
    let w = world();
    let (s, b, _) = send(&w, req("GET", "/me/presets/test-types", T, None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (404, json!("no_preset")));
    let (s, b, _) = send(&w, req("PUT", "/me/presets/test-types", T, JSON, preset(10, json!({ "types": [{ "name": "Friday quiz" }] })))).await;
    assert_eq!((s, b["updated_at"].clone()), (200, json!(10)));
    let (s, b, h) = send(&w, req("GET", "/me/presets/test-types", T, None, vec![])).await;
    assert_eq!((s, b["types"][0]["name"].clone()), (200, json!("Friday quiz")));
    assert_eq!(h.get("cache-control").unwrap(), "no-store");
    // the other name is its own document
    assert_eq!(send(&w, req("GET", "/me/presets/labels", T, None, vec![])).await.0, 404);
}

#[tokio::test]
async fn another_account_cannot_read_or_overwrite_a_preset() {
    let w = world();
    add_user(&w, "other");
    send(&w, req("PUT", "/me/presets/labels", T, JSON, preset(10, json!({ "labels": ["mine"] })))).await;
    let o = Some("other:teacher");
    let (s, b, _) = send(&w, req("GET", "/me/presets/labels", o, None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (404, json!("no_preset")), "the other teacher sees their own (empty) document");
    send(&w, req("PUT", "/me/presets/labels", o, JSON, preset(99, json!({ "labels": ["theirs"] })))).await;
    let (_, b, _) = send(&w, req("GET", "/me/presets/labels", T, None, vec![])).await;
    assert_eq!(b["labels"], json!(["mine"]));
    // a stranger is a 401
    assert_eq!(send(&w, req("GET", "/me/presets/labels", None, None, vec![])).await.0, 401);
}

#[tokio::test]
async fn a_bad_preset_name_is_refused_and_cannot_reach_a_path() {
    let w = world();
    for name in ["other", "..", "test-types.json", "%2e%2e", "TEST-TYPES"] {
        let (s, b, _) = send(&w, req("GET", &format!("/me/presets/{name}"), T, None, vec![])).await;
        assert_eq!((s, b["error"].clone()), (400, json!("invalid_request")), "{name}");
        let (s, _, _) = send(&w, req("PUT", &format!("/me/presets/{name}"), T, JSON, preset(1, json!({})))).await;
        assert_eq!(s, 400, "{name}");
    }
    assert_eq!(send(&w, req("GET", "/me/presets/labels/extra", T, None, vec![])).await.0, 404);
}

#[tokio::test]
async fn an_oversize_or_malformed_preset_is_refused() {
    let w = world();
    let big = preset(1, json!({ "pad": "x".repeat(256 * 1024) }));
    let (s, b, _) = send(&w, req("PUT", "/me/presets/labels", T, JSON, big)).await;
    assert_eq!((s, b["error"].clone()), (413, json!("body_too_large")));
    assert_eq!(send(&w, req("PUT", "/me/presets/labels", T, JSON, b"[1,2]".to_vec())).await.0, 400, "an array is not a document");
    assert_eq!(send(&w, req("PUT", "/me/presets/labels", T, JSON, b"{\"labels\":[]}".to_vec())).await.0, 400, "no updated_at");
    assert_eq!(send(&w, req("PUT", "/me/presets/labels", T, JSON, b"{\"updated_at\":\"1\"}".to_vec())).await.0, 400);
    assert_eq!(send(&w, req("PUT", "/me/presets/labels", T, Some("text/plain"), preset(1, json!({})))).await.0, 415);
    assert_eq!(send(&w, req("GET", "/me/presets/labels", T, None, vec![])).await.0, 404, "nothing was kept");
}

#[tokio::test]
async fn a_stale_write_is_a_409_that_carries_the_stored_document() {
    let w = world();
    send(&w, req("PUT", "/me/presets/test-types", T, JSON, preset(200, json!({ "types": ["new"] })))).await;
    let (s, b, _) = send(&w, req("PUT", "/me/presets/test-types", T, JSON, preset(100, json!({ "types": ["old"] })))).await;
    assert_eq!((s, b["error"].clone()), (409, json!("stale_preset")));
    assert_eq!(b["preset"]["types"], json!(["new"]));
    let (_, b, _) = send(&w, req("GET", "/me/presets/test-types", T, None, vec![])).await;
    assert_eq!(b["updated_at"], json!(200));
    // a newer one wins
    assert_eq!(send(&w, req("PUT", "/me/presets/test-types", T, JSON, preset(300, json!({ "types": ["newer"] })))).await.0, 200);
}

#[tokio::test]
async fn presets_need_an_approved_teacher_but_not_an_invite_code() {
    let w = world();
    {
        let c = w.st.conn.lock().unwrap();
        c.execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES ('noinvite', 'n@x.org', 'N', 'teacher', 1)", []).unwrap();
        c.execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES ('wait', 'w@x.org', 'W', 'pending', 1)", []).unwrap();
    }
    let (s, _, _) = send(&w, req("PUT", "/me/presets/labels", Some("noinvite:teacher"), JSON, preset(1, json!({})))).await;
    assert_eq!(s, 200, "no invite needed for a teacher's own settings");
    assert_eq!(send(&w, req("GET", "/items", Some("noinvite:teacher"), None, vec![])).await.0, 403, "the shared pool still needs one");
    let (s, b, _) = send(&w, req("GET", "/me/presets/labels", Some("wait:pending"), None, vec![])).await;
    assert_eq!((s, b["error"].clone()), (403, json!("account_not_approved")));
    assert_eq!(send(&w, req("DELETE", "/me/presets/labels", T, None, vec![])).await.0, 405);
}
