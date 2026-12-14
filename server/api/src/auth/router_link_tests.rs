//! Tests for the LeftHandDev routes that need a signed-in person: `POST /auth/rauthy/link` (and, below it, the
//! re-authentication). They go through the real router with a fake of the NETWORK half only: the id_token is really
//! signed (a throwaway Ed25519 key made for these tests) and really checked (signature, issuer, audience, nonce).
use super::*;
use crate::auth::rauthy::{BoxFut, Client, RauthyExchange, RawTokens, require_fresh};
use crate::auth::crypto::uuid_v4;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Every (client id, redirect) the fake exchange was asked to redeem a code for.
type Sent = Arc<Mutex<Vec<(String, String)>>>;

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
    token_for("dad-desktop-dev", sub, email, edit)
}

/// A signed id_token for `aud`, the client the server redeemed the code for.
fn token_for(aud: &str, sub: &str, email: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut claims = json!({
        "iss": "https://login.lefthanddev.com/auth/v1/", "aud": aud, "sub": sub, "email": email, "email_verified": true,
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
    /// Every (client id, redirect) the server asked LeftHandDev to redeem a code for.
    sent: Sent,
}

impl Fake {
    /// The exchange and the two handles the test reads it with: how often it was called, and for which client.
    fn exchange(token: String) -> (Box<dyn RauthyExchange>, Arc<AtomicUsize>, Sent) {
        let calls = Arc::new(AtomicUsize::new(0));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let fake = Box::new(Fake { token, calls: calls.clone(), sent: sent.clone() });
        (fake, calls, sent)
    }
}

impl RauthyExchange for Fake {
    fn fetch<'a>(&'a self, client_id: &'a str, redirect: &'a str, _code: &'a str, _verifier: &'a str) -> BoxFut<'a, Result<RawTokens, HttpError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.sent.lock().unwrap().push((client_id.to_string(), redirect.to_string()));
        Box::pin(async move { Ok(RawTokens { id_token: self.token.clone(), keys: jwks() }) })
    }
}

/// An app whose LeftHandDev exchange hands back `token`; `calls` counts the exchanges and `sent` records the clients.
fn app_rauthy(token: String, tweak: impl FnOnce(&mut AuthConfig)) -> (App, Arc<AtomicUsize>, Sent) {
    let (fake, calls, sent) = Fake::exchange(token);
    (app_build(tweak, Some(fake)), calls, sent)
}

/// An app with `DAD_RAUTHY_DEV=1`'s development clients and a fake exchange.
fn app_lhd(token: String, tweak: impl FnOnce(&mut AuthConfig)) -> (App, Arc<AtomicUsize>) {
    let (a, calls, _) = app_rauthy(token, |c| {
        c.lefthanddev = true;
        tweak(c);
    });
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
    let a = app_build(|_| {}, Some(Fake::exchange(token("sub-1", LHD, |_| {})).0));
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

/// D.A.D only: its LeftHandDev sign-in used to be a development flow (`DAD_RAUTHY_DEV=1`). With nothing configured
/// every LeftHandDev route is a 404 that never reaches the exchange, and `/auth/methods` says so.
#[tokio::test]
async fn with_nothing_configured_every_leftanddev_route_is_a_404_that_never_asks_leftanddev() {
    let (fake, calls, sent) = Fake::exchange(token("sub-1", LHD, |_| {}));
    let a = app_build(|_| {}, Some(fake));
    let (_, access) = signed_in(&a, OLD, "pending").await;
    let auth = format!("Bearer {access}");
    for path in ["/auth/rauthy/complete", "/auth/rauthy/link", "/auth/rauthy/reauth"] {
        let (s, _, b) = call(&a, req("POST", path, &[NATIVE, ("authorization", auth.as_str())], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE, "password": PW })))).await;
        assert_eq!((s, b["error"].as_str()), (404, Some("not_found")), "{path}");
    }
    // A web request from an allowed origin is the same 404: the route is not there for a browser either.
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", ORIGIN)], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE })))).await;
    assert_eq!((s, b["error"].as_str()), (404, Some("not_found")));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(sent.lock().unwrap().is_empty(), "nothing was ever asked of LeftHandDev");
    let (s, _, b) = call(&a, req("GET", "/auth/methods", &[NATIVE], None)).await;
    assert_eq!((s, b["lefthanddev"].as_bool(), b["password"].as_bool()), (200, Some(false), Some(true)));
}

/// Where the hosted app lives, and the one page its sign-in comes back to (the app's own route).
const HOSTED: &str = "https://dad.lefthanddev.com";
const HOSTED_REDIRECT: &str = "https://dad.lefthanddev.com/account/rauthy/index.html";

fn proof() -> Value {
    json!({ "code": "the-code", "verifier": VERIFIER, "nonce": NONCE })
}

/// The development flow is unchanged: `DAD_RAUTHY_DEV=1` still redeems for the two localhost clients and the same
/// redirect URIs, and each is served only from its own origin.
#[tokio::test]
async fn the_dev_flag_still_redeems_for_the_two_localhost_clients() {
    // The web build, with the development origin allowed and the development client as the token's audience.
    let (a, _, sent) = app_rauthy(token_for("dad-web-dev", "sub-1", LHD, |_| {}), |c| {
        c.lefthanddev = true;
        c.allowed_origins = vec!["http://127.0.0.1:8781".to_string()];
    });
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", "http://127.0.0.1:8781")], Some(proof()))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        sent.lock().unwrap().clone(),
        vec![("dad-web-dev".to_string(), "http://127.0.0.1:8781/account/rauthy/index.html".to_string())]
    );
    // Desktop.
    let (a, _, sent) = app_rauthy(token("sub-1", LHD, |_| {}), |c| c.lefthanddev = true);
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[NATIVE], Some(proof()))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        sent.lock().unwrap().clone(),
        vec![("dad-desktop-dev".to_string(), "http://127.0.0.1:8796/auth/callback".to_string())]
    );
}

/// A configured pair is all a hosted deployment needs: no build flag, and the client the server redeems for is the one
/// in the configuration.
#[tokio::test]
async fn a_configured_pair_signs_in_the_hosted_web_build_and_the_desktop_build() {
    let (a, _, sent) = app_rauthy(token_for("dad-web", "sub-1", LHD, |_| {}), |c| {
        c.allowed_origins = vec![HOSTED.to_string()];
        c.rauthy_web = Some(Client::new("dad-web", HOSTED_REDIRECT));
    });
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", HOSTED)], Some(proof()))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(sent.lock().unwrap().clone(), vec![("dad-web".to_string(), HOSTED_REDIRECT.to_string())]);
    assert_eq!(call(&a, req("GET", "/auth/methods", &[("origin", HOSTED)], None)).await.2["lefthanddev"], json!(true), "the button's answer");

    let (a, _, sent) = app_rauthy(token_for("dad-desktop", "sub-1", LHD, |_| {}), |c| {
        c.rauthy_desktop = Some(Client::new("dad-desktop", "http://127.0.0.1:8796/auth/callback"));
    });
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[NATIVE], Some(proof()))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        sent.lock().unwrap().clone(),
        vec![("dad-desktop".to_string(), "http://127.0.0.1:8796/auth/callback".to_string())]
    );
}

/// A configured client does not open the route to another site, and a redirect that is not the configured one is
/// refused before LeftHandDev is asked.
#[tokio::test]
async fn a_wrong_origin_or_a_redirect_that_is_not_the_configured_one_is_refused_before_the_exchange() {
    let (a, calls, sent) = app_rauthy(token_for("dad-web", "sub-1", LHD, |_| {}), |c| {
        c.allowed_origins = vec![HOSTED.to_string(), "https://other.example".to_string()];
        c.rauthy_web = Some(Client::new("dad-web", HOSTED_REDIRECT));
    });
    // An allowed origin that is not the sign-in page's origin: no client, no exchange.
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", "https://other.example")], Some(proof()))).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("origin_required")));
    // ... and an origin the server does not allow at all is refused earlier still.
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", "https://evil.example")], Some(proof()))).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("origin_not_allowed")));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // A body that names another redirect, or a value that is not a redirect at all.
    for body in [
        json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE, "redirect_uri": "https://evil.example/cb" }),
        json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE, "redirect_uri": "https://dad.lefthanddev.com/auth/callback" }),
        json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE, "redirect_uri": 1 }),
    ] {
        let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", HOSTED)], Some(body.clone()))).await;
        assert_eq!((s, b["error"].as_str()), (400, Some("redirect_uri_mismatch")), "{body}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(sent.lock().unwrap().is_empty(), "nothing was ever asked of LeftHandDev");
    // Naming the configured redirect is allowed (a newer client may send it), and the exchange still uses the
    // configured one.
    let mut body = proof();
    body["redirect_uri"] = json!(HOSTED_REDIRECT);
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[("origin", HOSTED)], Some(body))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(sent.lock().unwrap().clone(), vec![("dad-web".to_string(), HOSTED_REDIRECT.to_string())]);
}

/// The issuer is configuration too: a token from another issuer is refused, and the configured one is what is asked.
#[tokio::test]
async fn a_token_from_another_issuer_is_refused() {
    let (a, _, sent) = app_rauthy(token("sub-1", LHD, |c| c["iss"] = json!("https://elsewhere.example/auth/v1/")), |c| {
        c.lefthanddev = true;
        c.rauthy_issuer = "https://elsewhere.example/auth/v1".to_string();
    });
    // The configured issuer is ours now, so this token IS accepted: the check follows the configuration.
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[NATIVE], Some(proof()))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(sent.lock().unwrap().len(), 1);
    // The same token against the default issuer is refused.
    let (a, _) = app_lhd(token("sub-1", LHD, |c| c["iss"] = json!("https://elsewhere.example/auth/v1/")), |_| {});
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/complete", &[NATIVE], Some(proof()))).await;
    assert_eq!((s, b["error"].as_str()), (401, Some("invalid_rauthy_code")));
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

// ---- re-authentication with LeftHandDev, and what it replaces --------------------------------------------------------

/// Signs in through `/auth/rauthy/complete` with the fake's token; returns (user id, access token).
async fn lhd_sign_in(a: &App) -> (String, String) {
    let (s, _, b) = call(a, req("POST", "/auth/rauthy/complete", &[NATIVE], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE })))).await;
    assert_eq!(s, 200, "{b}");
    (b["user"]["id"].as_str().unwrap().to_string(), b["access_token"].as_str().unwrap().to_string())
}

async fn reauth_as(a: &App, access: &str) -> (u16, Value) {
    let auth = format!("Bearer {access}");
    let (s, _, b) = call(a, req("POST", "/auth/rauthy/reauth", &[NATIVE, ("authorization", &auth)], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE })))).await;
    (s, b)
}

async fn delete_as(a: &App, access: &str, sudo: Option<&str>, body: Value) -> (u16, Value) {
    let auth = format!("Bearer {access}");
    let mut headers = vec![NATIVE, ("authorization", auth.as_str())];
    if let Some(s) = sudo {
        headers.push(("x-sudo-token", s));
    }
    let (s, _, b) = call(a, req("DELETE", "/account", &headers, Some(body))).await;
    (s, b)
}

#[tokio::test]
async fn a_leftanddev_only_person_proves_who_they_are_again_and_deletes_the_account_without_a_password() {
    // Passwords are OFF here: everything below must work without them.
    let (a, _) = app_lhd(token("sub-1", LHD, |_| {}), |c| c.password_login = false);
    let (id, access) = lhd_sign_in(&a).await;
    // Nothing but the LeftHandDev proof deletes: no sudo token, no deletion.
    let (s, b) = delete_as(&a, &access, None, json!({})).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("sudo_required")));
    let (s, b) = delete_as(&a, &access, None, json!({ "password": PW })).await;
    assert_eq!((s, b["error"].as_str()), (403, Some("sudo_required")), "a password is not the way in when passwords are off");
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM users WHERE deleted_at IS NULL"), 1);

    let (s, b) = reauth_as(&a, &access).await;
    assert_eq!((s, b["expires_in"].clone()), (200, json!(300)), "{b}");
    let sudo = b["sudo_token"].as_str().unwrap().to_string();
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rauthy_identities"), 1);
    let (s, _) = delete_as(&a, &access, Some(&sudo), json!({})).await;
    assert_eq!(s, 204);
    assert_eq!(scalar(&a, &format!("SELECT COUNT(*) FROM users WHERE id = '{id}' AND deleted_at IS NOT NULL AND email IS NULL")), 1);
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM rauthy_identities"), 0, "the subject is free");
    // The token died with the account, and the same LeftHandDev identity can start over as a NEW account.
    assert_eq!(delete_as(&a, &access, Some(&sudo), json!({})).await.0, 401);
    let (new_id, _) = lhd_sign_in(&a).await;
    assert_ne!(new_id, id);
    assert_eq!(scalar(&a, "SELECT COUNT(*) FROM users WHERE deleted_at IS NULL AND trust = 'pending'"), 1);
}

#[tokio::test]
async fn every_reauthentication_refusal_gives_no_sudo_token() {
    type Edit = Box<dyn Fn(&mut Value)>;
    // (name, claims edit, setup SQL run after the sign-in, expected answer)
    let cases: Vec<(&str, Edit, &str, (u16, &str))> = vec![
        ("the sign-in is too old", Box::new(|c| c["auth_time"] = json!(now_s() - 300)), "", (403, "fresh_sign_in_required")),
        ("a sign-in just over two minutes old", Box::new(|c| c["auth_time"] = json!(now_s() - 125)), "", (403, "fresh_sign_in_required")),
        ("the sign-in has no auth_time", Box::new(|c| c["auth_time"] = Value::Null), "", (403, "fresh_sign_in_required")),
        ("the sign-in is from the future", Box::new(|c| c["auth_time"] = json!(now_s() + 3600)), "", (403, "fresh_sign_in_required")),
        ("the account is linked to a different LeftHandDev identity", Box::new(|_| {}), "UPDATE rauthy_identities SET subject = 'someone-else'", (403, "wrong_identity")),
        ("the account has no LeftHandDev link", Box::new(|_| {}), "DELETE FROM rauthy_identities", (403, "not_linked")),
    ];
    for (name, edit, setup, expect) in cases {
        let (a, _) = app_lhd(token("sub-1", LHD, |c| edit(c)), |_| {});
        let (_, access) = lhd_sign_in(&a).await;
        if !setup.is_empty() {
            a.state.db.lock().unwrap().execute_batch(setup).unwrap();
        }
        let (s, b) = reauth_as(&a, &access).await;
        assert_eq!((s, b["error"].as_str()), (expect.0, Some(expect.1)), "{name}");
        assert!(b.get("sudo_token").is_none(), "{name}");
    }
}

#[tokio::test]
async fn a_reauthentication_code_for_a_different_nonce_is_refused() {
    let (a, _) = app_lhd(token("sub-1", LHD, |_| {}), |_| {});
    let (_, access) = lhd_sign_in(&a).await;
    let auth = format!("Bearer {access}");
    let other_nonce = "z".repeat(43);
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/reauth", &[NATIVE, ("authorization", &auth)], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": other_nonce })))).await;
    assert_eq!((s, b["error"].as_str()), (401, Some("invalid_rauthy_code")));
    assert!(b.get("sudo_token").is_none());
}

#[tokio::test]
async fn reauthentication_needs_a_session_and_leftanddev_enabled_and_wrong_tries_are_limited() {
    let (a, calls) = app_lhd(token("sub-1", LHD, |_| {}), |_| {});
    let (s, _, b) = call(&a, req("POST", "/auth/rauthy/reauth", &[NATIVE], Some(json!({ "code": "c", "verifier": VERIFIER, "nonce": NONCE })))).await;
    assert_eq!((s, b["error"].as_str(), calls.load(Ordering::SeqCst)), (401, Some("unauthorized"), 0));
    let (a, _) = app_lhd(token("sub-1", LHD, |c| c["auth_time"] = json!(1)), |_| {});
    let (_, access) = lhd_sign_in(&a).await;
    let mut stopped = false;
    for _ in 0..30 {
        stopped |= reauth_as(&a, &access).await.0 == 429;
    }
    assert!(stopped, "failed attempts are limited per account like the password re-entry");
    let a = app_build(|_| {}, Some(Fake::exchange(token("sub-1", LHD, |_| {})).0));
    let (_, access) = signed_in(&a, OLD, "pending").await;
    assert_eq!(reauth_as(&a, &access).await.0, 404, "not enabled: not there");
}

#[tokio::test]
async fn a_sudo_token_is_for_its_own_session_and_account() {
    let (a, _) = app_lhd(token("sub-1", LHD, |_| {}), |_| {});
    let (id, access) = lhd_sign_in(&a).await;
    let sudo = reauth_as(&a, &access).await.1["sudo_token"].as_str().unwrap().to_string();
    // Another account, signed in with its own session, cannot spend it, with or without its own password.
    let (other, other_access) = signed_in(&a, OLD, "pending").await;
    for body in [json!({}), json!({ "password": "wrong-password-here" })] {
        let (s, b) = delete_as(&a, &other_access, Some(&sudo), body).await;
        assert_ne!(s, 204, "{b}");
    }
    assert_eq!(scalar(&a, &format!("SELECT COUNT(*) FROM users WHERE id = '{other}' AND deleted_at IS NULL")), 1);
    // A token with a changed character is no token.
    let mut tampered = sudo.clone();
    tampered.pop();
    tampered.push(if sudo.ends_with('A') { 'B' } else { 'A' });
    let (s, b) = delete_as(&a, &access, Some(&tampered), json!({})).await;
    assert_eq!((s, b["error"].as_str()), (400, Some("invalid_request")), "passwords on: it falls back to asking for the password");
    assert_eq!(scalar(&a, &format!("SELECT COUNT(*) FROM users WHERE id = '{id}' AND deleted_at IS NULL")), 1);
    // The real one works, once: deleting bumps the device epoch and ends the session.
    assert_eq!(delete_as(&a, &access, Some(&sudo), json!({})).await.0, 204);
}

#[tokio::test]
async fn an_admin_without_a_known_device_works_with_passwords_off_but_writes_still_need_sudo() {
    let note = json!({ "domain": "school.example.org", "note": "a school" });
    for off in [true, false] {
        let (a, _) = app_lhd(token("sub-1", LHD, |_| {}), |c| c.password_login = !off);
        // The administrator's one-time link is made by hand; a LeftHandDev sign-in then gets NO device token.
        a.state.db.lock().unwrap().execute_batch("INSERT INTO users (id,email,email_verified_at,trust,created_at) VALUES ('aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa','adm@x.org',1,'admin',1); INSERT INTO users (id,email,email_verified_at,trust,created_at) VALUES ('bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb','adm2@x.org',1,'admin',1); INSERT INTO rauthy_identities (subject,user_id) VALUES ('sub-1','aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa')").unwrap();
        let (id, access) = lhd_sign_in(&a).await;
        assert_eq!(id, "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
        let auth = format!("Bearer {access}");
        let read = call(&a, req("GET", "/admin/queue", &[NATIVE, ("authorization", &auth)], None)).await;
        if off {
            assert_eq!(read.0, 200, "no device needed when passwords are off: {}", read.2);
            let (s, _, b) = call(&a, req("PUT", "/admin/staff-domains", &[NATIVE, ("authorization", &auth)], Some(note.clone()))).await;
            assert_eq!((s, b["error"].as_str()), (403, Some("sudo_required")), "a write still needs the sudo step");
            let (_, b) = reauth_as(&a, &access).await;
            let sudo = b["sudo_token"].as_str().unwrap().to_string();
            let (s, _, b) = call(&a, req("PUT", "/admin/staff-domains", &[NATIVE, ("authorization", &auth), ("x-sudo-token", &sudo)], Some(note.clone()))).await;
            assert_eq!(s, 200, "{b}");
            assert_eq!(scalar(&a, "SELECT COUNT(*) FROM staff_domain_hint"), 1);
        } else {
            assert_eq!((read.0, read.2["error"].as_str()), (403, Some("known_device_required")), "unchanged while passwords are on");
        }
    }
}

#[tokio::test]
async fn successful_reauthentications_are_not_counted_so_an_active_administrator_is_never_locked_out() {
    let (a, _) = app_lhd(token("sub-1", LHD, |_| {}), |c| c.password_login = false);
    let (_, access) = lhd_sign_in(&a).await;
    // The limiter allows five wrong tries an hour; a person who keeps succeeding (an admin's sudo token lasts five
    // minutes) must get through far more often than that.
    for n in 0..12 {
        assert_eq!(reauth_as(&a, &access).await.0, 200, "attempt {n}");
    }
}
