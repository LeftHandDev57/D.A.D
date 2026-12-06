//! Tests for the LeftHandDev routes that need a signed-in person: `POST /auth/rauthy/link` (and, below it, the
//! re-authentication). They go through the real router with a fake of the NETWORK half only: the id_token is really
//! signed (a throwaway Ed25519 key made for these tests) and really checked (signature, issuer, audience, nonce).
use super::*;
use crate::auth::rauthy::{BoxFut, RauthyExchange, RawTokens, require_fresh};
use crate::auth::crypto::uuid_v4;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A throwaway Ed25519 key (PKCS#8 DER) and its public half, made once for these tests. Protects nothing.
const TEST_KEY_DER: [u8; 48] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20, 0x1f, 0x82, 0x1b, 0xcc, 0xcb, 0x50, 0x7a, 0x07, 0x32, 0x75, 0x0c, 0xc8, 0x94, 0x46, 0xfd, 0x55, 0x6f, 0x12, 0x72, 0xef, 0xe6, 0x8a, 0x8f, 0xf4, 0x5d, 0x52, 0xd3, 0x5c, 0x9b, 0x8a, 0x61, 0x4f,
];
const TEST_PUBLIC_X: &str = "LsNrClpMMCkLKMTVBulS3MfPSPSyfmY5lsJ0eWKw8pY";
const NONCE: &str = "n0nce-n0nce-n0nce-n0nce-n0nce-n0nce-abcdefg"; // 43 characters
const VERIFIER: &str = "verifier-verifier-verifier-verifier-verifier-1234";

fn jwks() -> jsonwebtoken::jwk::JwkSet {
    serde_json::from_value(json!({ "keys": [{ "kty": "OKP", "crv": "Ed25519", "x": TEST_PUBLIC_X, "kid": "k1", "alg": "EdDSA", "use": "sig" }] })).unwrap()
}

fn now_s() -> i64 {
    system_now() / 1000
}

/// A signed id_token for the native client. `edit` changes the claims (or removes one with `Null`).
fn token(sub: &str, email: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut claims = json!({
        "iss": "https://login.lefthanddev.com/auth/v1/", "aud": "dad-desktop-dev", "sub": sub, "email": email, "email_verified": true,
        "nonce": NONCE, "auth_time": now_s() - 5, "iat": now_s(), "exp": now_s() + 300,
    });
    edit(&mut claims);
    claims.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA);
    header.kid = Some("k1".into());
    jsonwebtoken::encode(&header, &claims, &jsonwebtoken::EncodingKey::from_ed_der(&TEST_KEY_DER)).unwrap()
}

struct Fake {
    token: String,
    calls: Arc<AtomicUsize>,
}
impl RauthyExchange for Fake {
    fn fetch<'a>(&'a self, _client_id: &'a str, _redirect: &'a str, _code: &'a str, _verifier: &'a str) -> BoxFut<'a, Result<RawTokens, HttpError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(RawTokens { id_token: self.token.clone(), keys: jwks() }) })
    }
}

/// An app whose LeftHandDev exchange hands back `token`; `calls` counts the exchanges.
fn app_lhd(token: String, tweak: impl FnOnce(&mut AuthConfig)) -> (App, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let a = app_build(
        |c| {
            c.lefthanddev = true;
            tweak(c);
        },
        Some(Box::new(Fake { token, calls: calls.clone() })),
    );
    (a, calls)
}

/// A password account, signed in through the router; returns (user id, access token).
async fn signed_in(a: &App, email: &str, trust: &str) -> (String, String) {
    let id = uuid_v4();
    let phc = crate::auth::password::hash_password(PW, Argon2Params { m: 8, t: 1, p: 1 }).unwrap().phc;
    a.state
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO users (id, email, email_verified_at, pw_hash, pw_params, trust, created_at) VALUES (?1, ?2, 1, ?3, '{}', ?4, 1)",
            rusqlite::params![id, email, phc, trust],
        )
        .unwrap();
    let (s, _, b) = call(a, req("POST", "/auth/login", &[NATIVE], Some(json!({ "email": email, "password": PW })))).await;
    assert_eq!(s, 200, "{b}");
    (id, b["access_token"].as_str().unwrap().to_string())
}

fn link_body(password: &str) -> Value {
    json!({ "code": "the-code", "verifier": VERIFIER, "nonce": NONCE, "password": password })
}

async fn link_as(a: &App, access: &str, password: &str) -> (u16, Option<String>) {
    let auth = format!("Bearer {access}");
    let (s, _, b) = call(a, req("POST", "/auth/rauthy/link", &[NATIVE, ("authorization", &auth)], Some(link_body(password)))).await;
    (s, b["error"].as_str().map(str::to_string))
}

fn scalar(a: &App, sql: &str) -> i64 {
    a.state.db.lock().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
}

const OLD: &str = "old.address@school.org";
const LHD: &str = "new.address@lefthanddev.example";

#[tokio::test]
async fn a_pending_or_teacher_account_links_once_with_its_password_and_a_fresh_sign_in() {
    for trust in ["pending", "teacher"] {
        let (a, calls) = app_lhd(token("sub-1", LHD, |_| {}), |_| {});
        let (id, access) = signed_in(&a, OLD, trust).await;
        assert_eq!(link_as(&a, &access, PW).await, (200, None), "{trust}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let (user, how, at): (String, String, Option<i64>) = a.state.db.lock().unwrap().query_row("SELECT user_id, how, linked_at FROM rauthy_identities WHERE subject = 'sub-1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((user, how.as_str(), at.is_some()), (id.clone(), "password", true));
        assert_eq!(scalar(&a, &format!("SELECT COUNT(*) FROM auth_audit WHERE action = 'rauthy_link' AND actor_kind = 'user' AND actor_id = '{id}' AND target_id = '{id}'")), 1);
        // The account's own email is unchanged, and signing in with LeftHandDev now finds THIS account (no duplicate).
        assert_eq!(scalar(&a, &format!("SELECT COUNT(*) FROM users WHERE id = '{id}' AND email = '{OLD}' AND trust = '{trust}'")), 1);
        let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[NATIVE], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE })))).await;
        assert_eq!((s, b["user"]["id"].as_str()), (200, Some(id.as_str())), "{trust}");
        assert_eq!(scalar(&a, "SELECT COUNT(*) FROM users"), 1, "no duplicate account");
        // A second link is refused: one subject per account.
        let again = call(&a, req("POST", "/auth/rauthy/link", &[NATIVE, ("authorization", &format!("Bearer {access}"))], Some(link_body(PW)))).await;
        assert_eq!((again.0, again.2["error"].as_str()), (409, Some("already_linked")));
    }
}

#[tokio::test]
async fn every_refusal_leaves_no_link_behind() {
    type Edit = Box<dyn Fn(&mut Value)>;
    // (name, account trust, claims edit, setup SQL run after sign-in, expected answer)
    let cases: Vec<(&str, &str, Edit, String, (u16, &str))> = vec![
        ("admin is never linked", "admin", Box::new(|_| {}), String::new(), (403, "not_eligible")),
        ("an unconfirmed address", "pending", Box::new(|_| {}), "UPDATE users SET email_verified_at = NULL".into(), (403, "not_eligible")),
        ("an unverified account", "pending", Box::new(|_| {}), "UPDATE users SET trust = 'unverified'".into(), (403, "not_eligible")),
        ("an account with no password", "pending", Box::new(|_| {}), "UPDATE users SET pw_hash = NULL".into(), (403, "not_eligible")),
        ("the account already has a link", "pending", Box::new(|_| {}), "INSERT INTO rauthy_identities (subject, user_id) SELECT 'other-sub', id FROM users".into(), (409, "already_linked")),
        ("the subject is another account's", "pending", Box::new(|_| {}), "INSERT INTO users (id, email, email_verified_at, trust, created_at) VALUES ('u2', 'u2@x.org', 1, 'teacher', 1); INSERT INTO rauthy_identities (subject, user_id) VALUES ('sub-1', 'u2')".into(), (403, "rauthy_account_unavailable")),
        ("the LeftHandDev address is another account's", "pending", Box::new(|_| {}), format!("INSERT INTO users (id, email, email_verified_at, trust, created_at) VALUES ('u2', '{LHD}', 1, 'teacher', 1)"), (403, "rauthy_account_unavailable")),
        ("the LeftHandDev address is another account's, in other letters", "pending", Box::new(|_| {}), format!("INSERT INTO users (id, email, email_verified_at, trust, created_at) VALUES ('u2', '{LHD}', NULL, 'unverified', 1)"), (403, "rauthy_account_unavailable")),
        ("the LeftHandDev address is not verified", "pending", Box::new(|c| c["email_verified"] = json!(false)), String::new(), (403, "rauthy_email_unverified")),
        ("the sign-in is too old", "pending", Box::new(|c| c["auth_time"] = json!(now_s() - 300)), String::new(), (403, "fresh_sign_in_required")),
        ("the sign-in has no auth_time", "pending", Box::new(|c| c["auth_time"] = Value::Null), String::new(), (403, "fresh_sign_in_required")),
        ("the sign-in is from the future", "pending", Box::new(|c| c["auth_time"] = json!(now_s() + 3600)), String::new(), (403, "fresh_sign_in_required")),
        ("a different nonce", "pending", Box::new(|c| c["nonce"] = json!("x".repeat(43))), String::new(), (401, "invalid_rauthy_code")),
        ("a token for another client", "pending", Box::new(|c| c["aud"] = json!("dad-web-dev")), String::new(), (401, "invalid_rauthy_code")),
        ("a token from another issuer", "pending", Box::new(|c| c["iss"] = json!("https://evil.example/auth/v1/")), String::new(), (401, "invalid_rauthy_code")),
        ("an expired token", "pending", Box::new(|c| c["exp"] = json!(now_s() - 3600)), String::new(), (401, "invalid_rauthy_code")),
    ];
    for (name, trust, edit, setup, expect) in cases {
        let (a, _) = app_lhd(token("sub-1", LHD, |c| edit(c)), |_| {});
        let (id, access) = signed_in(&a, OLD, trust).await;
        if !setup.is_empty() {
            a.state.db.lock().unwrap().execute_batch(&setup).unwrap();
        }
        let before = scalar(&a, "SELECT COUNT(*) FROM rauthy_identities");
        let (s, e) = link_as(&a, &access, PW).await;
        assert_eq!((s, e.as_deref()), (expect.0, Some(expect.1)), "{name}");
        assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rauthy_identities"), before, "{name}: no link was made");
        assert_eq!(scalar(&a, &format!("SELECT COUNT(*) FROM rauthy_identities WHERE subject = 'sub-1' AND user_id = '{id}'")), 0, "{name}");
        assert_eq!(scalar(&a, "SELECT COUNT(*) FROM auth_audit WHERE action = 'rauthy_link'"), 0, "{name}: nothing audited");
    }
}

#[tokio::test]
async fn a_forged_token_is_refused() {
    let good = token("sub-1", LHD, |_| {});
    let mut chars: Vec<char> = good.chars().collect();
    let last = chars.len() - 3;
    chars[last] = if chars[last] == 'A' { 'B' } else { 'A' };
    let (a, _) = app_lhd(chars.into_iter().collect(), |_| {});
    let (_, access) = signed_in(&a, OLD, "pending").await;
    assert_eq!(link_as(&a, &access, PW).await, (401, Some("invalid_rauthy_code".into())));
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rauthy_identities"), 0);
    // And a token for an unknown key id.
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA);
    header.kid = Some("k2".into());
    let claims = json!({ "iss": "https://login.lefthanddev.com/auth/v1/", "aud": "dad-desktop-dev", "sub": "sub-1", "email": LHD, "email_verified": true, "nonce": NONCE, "auth_time": now_s(), "exp": now_s() + 300 });
    let unknown_kid = jsonwebtoken::encode(&header, &claims, &jsonwebtoken::EncodingKey::from_ed_der(&TEST_KEY_DER)).unwrap();
    let (a, _) = app_lhd(unknown_kid, |_| {});
    let (_, access) = signed_in(&a, OLD, "pending").await;
    assert_eq!(link_as(&a, &access, PW).await.0, 401);
}

#[tokio::test]
async fn the_password_is_checked_before_leftanddev_is_asked_and_wrong_ones_are_limited() {
    let (a, calls) = app_lhd(token("sub-1", LHD, |_| {}), |_| {});
    let (_, access) = signed_in(&a, OLD, "pending").await;
    assert_eq!(link_as(&a, &access, "wrong-password-here").await, (401, Some("invalid_credentials".into())));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no exchange for a wrong password");
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rauthy_identities"), 0);
    let mut stopped = false;
    for _ in 0..8 {
        stopped |= link_as(&a, &access, "wrong-password-here").await.0 == 429;
    }
    assert!(stopped, "the same per-account limiter as re-authentication: five an hour");
    assert_eq!(link_as(&a, &access, PW).await.0, 429, "and the right password is held too once it is spent");
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rauthy_identities"), 0);
}

#[tokio::test]
async fn linking_needs_a_session_leftanddev_enabled_and_passwords_on() {
    let (a, calls) = app_lhd(token("sub-1", LHD, |_| {}), |_| {});
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/link", &[NATIVE], Some(link_body(PW)))).await;
    assert_eq!((s, b["error"].as_str()), (401, Some("unauthorized")));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // LeftHandDev sign-in not enabled: the route is not there.
    let a = app_build(|_| {}, Some(Box::new(Fake { token: token("sub-1", LHD, |_| {}), calls: Arc::new(AtomicUsize::new(0)) })));
    let (_, access) = signed_in(&a, OLD, "pending").await;
    assert_eq!(link_as(&a, &access, PW).await, (404, Some("not_found".into())));
    // Passwords off: the link is a password route and answers the gate first, before any count or exchange (so
    // even a session is not needed to be told).
    let (a, calls) = app_lhd(token("sub-1", LHD, |_| {}), |c| c.password_login = false);
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/link", &[NATIVE, ("authorization", "Bearer anything")], Some(link_body(PW)))).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("password_login_disabled")));
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rate_limits"), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_sign_in_is_fresh_for_two_minutes_and_thirty_seconds_of_clock_skew_and_a_missing_claim_is_never_fresh() {
    let now = 1_800_000_000_000;
    let at = |s: i64| Some(now / 1000 + s);
    assert!(require_fresh(at(-120), now).is_ok(), "exactly 120 s old");
    assert!(require_fresh(at(-121), now).is_err(), "121 s old");
    assert!(require_fresh(at(0), now).is_ok());
    assert!(require_fresh(at(30), now).is_ok(), "30 s ahead of our clock");
    assert!(require_fresh(at(31), now).is_err(), "31 s ahead");
    assert!(require_fresh(None, now).is_err(), "no claim: closed");
    assert!(require_fresh(Some(i64::MAX), now).is_err() && require_fresh(Some(i64::MIN), now).is_err(), "no overflow tricks");
    assert_eq!(require_fresh(None, now).unwrap_err().code, "fresh_sign_in_required");
}
