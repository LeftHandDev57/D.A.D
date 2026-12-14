//! Exchange a D.A.D. PKCE authorization code at the configured Rauthy issuer.
//! The browser never supplies email, account IDs, or Rauthy access tokens to this endpoint.
//!
//! Three routes use the exchange: `complete` (sign in), `link` (a signed-in person with a password joins their
//! LeftHandDev identity to the account they already have) and `reauth` (a fresh LeftHandDev sign-in stands in for the
//! password where a sudo token is needed). The network part sits behind `RauthyExchange`, so tests drive the real
//! token checks (signature, issuer, audience, nonce, freshness) with a signed token and no network.
//!
//! Which client a request is redeemed for is configuration, not a build flag: `DAD_RAUTHY_CLIENT_ID` (web) and
//! `DAD_RAUTHY_DESKTOP_CLIENT_ID` (desktop), each with its one redirect URI, enable the routes on any deployment;
//! `DAD_RAUTHY_DEV=1` keeps today's localhost clients for development.
use super::{
    audit::{AuditFields, audit},
    config::{Action, AuthConfig},
    crypto::{random_token, sha256, uuid_v4},
    guard,
    http::{ClientInfo, ClientMode, HttpError},
    password::verify_password,
    device::issue_sudo,
    session::{Ctx, Principal, read_password, require_origin_for_cookie, require_principal, token_response, user_agent},
};
use axum::{http::HeaderMap, response::Response};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// The issuer used unless `DAD_RAUTHY_ISSUER` says otherwise.
pub const DEFAULT_ISSUER: &str = "https://login.lefthanddev.com/auth/v1";

/// Today's localhost clients, kept for `DAD_RAUTHY_DEV=1`: the id Rauthy knows and its one redirect URI.
const DEV_WEB: (&str, &str) = ("dad-web-dev", "http://127.0.0.1:8781/account/rauthy/index.html");
const DEV_DESKTOP: (&str, &str) = ("dad-desktop-dev", "http://127.0.0.1:8796/auth/callback");

/// An OAuth client id. `Debug` prints `<redacted>`, so no log line, error or panic can carry one.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientId(String);

impl ClientId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ClientId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A LeftHandDev client: the id Rauthy knows it by, and the one redirect URI registered for it. The token exchange
/// always sends one of these; a caller may name one, never choose one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    pub id: ClientId,
    pub redirect: String,
}

impl Client {
    pub fn new(id: &str, redirect: &str) -> Client {
        Client { id: ClientId(id.to_string()), redirect: redirect.to_string() }
    }
}

/// Every pair this request's mode may use: the configured one, then (with `DAD_RAUTHY_DEV=1`) the localhost one.
fn candidates(cfg: &AuthConfig, mode: ClientMode) -> Vec<Client> {
    let (configured, dev) = match mode {
        ClientMode::Web => (cfg.rauthy_web.clone(), DEV_WEB),
        ClientMode::Native => (cfg.rauthy_desktop.clone(), DEV_DESKTOP),
    };
    let mut all: Vec<Client> = configured.into_iter().collect();
    if cfg.lefthanddev {
        all.push(Client::new(dev.0, dev.1));
    }
    all
}

/// The pair this request is redeemed for. A web request is served only from the origin its own redirect URI lives on,
/// and a client that names its redirect must name one of these: anything else is refused, never guessed at.
fn select(all: Vec<Client>, client: &ClientInfo, named: Option<&str>) -> Result<Client, HttpError> {
    let usable: Vec<Client> = match client.mode {
        ClientMode::Native => all,
        ClientMode::Web => {
            let origin = client.origin.as_deref().unwrap_or_default();
            all.into_iter().filter(|c| origin_of(&c.redirect).as_deref() == Some(origin)).collect()
        }
    };
    let mut usable = usable.into_iter();
    let first = usable.next().ok_or_else(|| HttpError::new(403, "origin_required"))?;
    match named {
        None => Ok(first),
        Some(named) => std::iter::once(first).chain(usable).find(|c| c.redirect == named).ok_or_else(|| HttpError::new(400, "redirect_uri_mismatch")),
    }
}

/// `scheme://host[:port]` of a redirect URI, lower-cased: the origin a browser sends for the page the person lands on.
fn origin_of(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains(['@', ' ', '\\']) {
        return None;
    }
    Some(format!("{}://{}", scheme.to_ascii_lowercase(), authority.to_ascii_lowercase()))
}

/// The redirect a client says its sign-in used, if it says. It can only name a configured redirect (see `select`):
/// the string sent to Rauthy always comes from configuration.
fn named_redirect(body: &Map<String, Value>) -> Result<Option<&str>, HttpError> {
    match body.get("redirect_uri") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 2048 => Ok(Some(s)),
        Some(_) => Err(HttpError::new(400, "redirect_uri_mismatch")),
    }
}

/// A LeftHandDev sign-in this recent counts as "the person is here now" (link and re-authentication).
pub const MAX_AUTH_AGE_MS: i64 = 120_000;
/// How far ahead of our clock the issuer's `auth_time` may be (clock skew between the two servers).
pub const AUTH_TIME_SKEW_MS: i64 = 30_000;

#[derive(Deserialize)]
struct Tokens {
    id_token: String,
}

#[derive(Deserialize)]
pub struct Identity {
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub nonce: String,
    /// When the person last signed in at LeftHandDev (seconds). Rauthy 0.37.2 always emits it, but a missing claim is
    /// never taken as fresh (`require_fresh`).
    #[serde(default)]
    pub auth_time: Option<i64>,
}

/// Fails closed: a missing `auth_time` is not fresh. Fresh means signed in at most `MAX_AUTH_AGE_MS` ago and not more
/// than `AUTH_TIME_SKEW_MS` in our future.
pub fn require_fresh(auth_time: Option<i64>, now_ms: i64) -> Result<(), HttpError> {
    let stale = || HttpError::new(403, "fresh_sign_in_required");
    let at_ms = auth_time.ok_or_else(stale)?.checked_mul(1000).ok_or_else(stale)?;
    if at_ms < now_ms - MAX_AUTH_AGE_MS || at_ms > now_ms + AUTH_TIME_SKEW_MS {
        return Err(stale());
    }
    Ok(())
}

pub type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// What the issuer returned for a code: the id_token and the keys to check it with. Unchecked.
pub struct RawTokens {
    pub id_token: String,
    pub keys: jsonwebtoken::jwk::JwkSet,
}

/// The network half of the exchange. The real one talks to Rauthy; tests supply a signed token.
pub trait RauthyExchange: Send + Sync {
    fn fetch<'a>(
        &'a self,
        client_id: &'a str,
        redirect: &'a str,
        code: &'a str,
        verifier: &'a str,
    ) -> BoxFut<'a, Result<RawTokens, HttpError>>;
}

pub struct HttpExchange {
    /// `DAD_RAUTHY_ISSUER`, read at start-up: the token and the keys are both fetched from it.
    pub issuer: String,
}

impl HttpExchange {
    pub fn new(issuer: String) -> HttpExchange {
        HttpExchange { issuer }
    }
}

impl RauthyExchange for HttpExchange {
    fn fetch<'a>(
        &'a self,
        client_id: &'a str,
        redirect: &'a str,
        code: &'a str,
        verifier: &'a str,
    ) -> BoxFut<'a, Result<RawTokens, HttpError>> {
        Box::pin(async move {
            let unavailable = || HttpError::new(502, "rauthy_unavailable");
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|_| unavailable())?;
            let reply = http
                .post(format!("{}/oidc/token", self.issuer))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(
                    serde_urlencoded::to_string([
                        ("grant_type", "authorization_code"),
                        ("client_id", client_id),
                        ("redirect_uri", redirect),
                        ("code", code),
                        ("code_verifier", verifier),
                    ])
                    .map_err(|_| unavailable())?,
                )
                .send()
                .await
                .map_err(|_| unavailable())?;
            if !reply.status().is_success() {
                return Err(HttpError::new(401, "invalid_rauthy_code"));
            }
            let tokens: Tokens = reply.json().await.map_err(|_| unavailable())?;
            let keys: jsonwebtoken::jwk::JwkSet = http
                .get(format!("{}/oidc/certs", self.issuer))
                .send()
                .await
                .map_err(|_| unavailable())?
                .error_for_status()
                .map_err(|_| unavailable())?
                .json()
                .await
                .map_err(|_| unavailable())?;
            Ok(RawTokens { id_token: tokens.id_token, keys })
        })
    }
}

struct Proof<'a> {
    code: &'a str,
    verifier: &'a str,
    nonce: &'a str,
}

fn read_proof(body: &Map<String, Value>) -> Result<Proof<'_>, HttpError> {
    let bad = || HttpError::new(400, "invalid_rauthy_code");
    let code = body.get("code").and_then(|v| v.as_str()).filter(|s| !s.is_empty() && s.len() <= 2048).ok_or_else(bad)?;
    let verifier = body
        .get("verifier")
        .and_then(|v| v.as_str())
        .filter(|s| (43..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)))
        .ok_or_else(bad)?;
    let nonce = body.get("nonce").and_then(|v| v.as_str()).filter(|s| s.len() == 43).ok_or_else(bad)?;
    Ok(Proof { code, verifier, nonce })
}

/// Redeems the code and checks the id_token (signature, issuer, audience, expiry, nonce).
async fn exchange_identity(state: &super::router::AuthState, pair: &Client, proof: &Proof<'_>) -> Result<Identity, HttpError> {
    let (client_id, redirect) = (pair.id.as_str(), pair.redirect.as_str());
    let raw = state.exchange.fetch(client_id, redirect, proof.code, proof.verifier).await?;
    verified_identity(&raw.id_token, &raw.keys, &state.cfg.rauthy_issuer, client_id, proof.nonce)
}

/// The pair this request's mode may use, or None when this server has no client for that build.
fn client_candidates(state: &super::router::AuthState, client: &ClientInfo) -> Result<Vec<Client>, HttpError> {
    let pairs = if state.cfg.rauthy_enabled() { candidates(&state.cfg, client.mode) } else { Vec::new() };
    if pairs.is_empty() {
        return Err(HttpError::new(404, "not_found"));
    }
    Ok(pairs)
}

/// What `GET /auth/methods` says about LeftHandDev sign-in: the issuer and every client of this build, most specific
/// first. A browser asks for this page on its own origin, where a `GET` carries no `Origin` header, so the mode is all
/// the server knows here; the app uses only the client whose redirect URI lives on the page's own origin (and a
/// completion is still refused from any other origin). The client id and redirect URI are public: they travel in the
/// browser's authorize request either way.
pub fn describe(cfg: &AuthConfig, mode: ClientMode) -> Option<Value> {
    let pairs = candidates(cfg, mode);
    if pairs.is_empty() {
        return None;
    }
    Some(json!({
        "issuer": cfg.rauthy_issuer,
        "clients": pairs.iter().map(|c| json!({ "client_id": c.id.as_str(), "redirect": c.redirect })).collect::<Vec<_>>(),
    }))
}

pub async fn complete(
    state: &super::router::AuthState,
    headers: &HeaderMap,
    client: &ClientInfo,
    body: &[u8],
) -> Result<Response, HttpError> {
    require_origin_for_cookie(client)?;
    // A configured client enables the route; `/auth/methods` and the password switch read the same answer.
    let pairs = client_candidates(state, client)?;
    let body = super::http::parse_json(headers, body, super::http::MAX_BODY_BYTES)?;
    let pair = select(pairs, client, named_redirect(&body)?)?;
    let proof = read_proof(&body)?;
    let identity = exchange_identity(state, &pair, &proof).await?;
    let ctx = Ctx {
        db: &state.db,
        cfg: &state.cfg,
        keys: &state.keys,
        now: (state.clock)(),
    };
    issue(&ctx, headers, client, identity)
}

fn verified_identity(
    token: &str,
    keys: &jsonwebtoken::jwk::JwkSet,
    issuer: &str,
    client_id: &str,
    nonce: &str,
) -> Result<Identity, HttpError> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};

    let invalid = || HttpError::new(401, "invalid_rauthy_code");
    let header = decode_header(token).map_err(|_| invalid())?;
    if !matches!(header.alg, Algorithm::EdDSA | Algorithm::RS256) {
        return Err(invalid());
    }
    let key = header
        .kid
        .as_deref()
        .and_then(|kid| keys.find(kid))
        .ok_or_else(invalid)?;
    let key = DecodingKey::from_jwk(key).map_err(|_| invalid())?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[format!("{issuer}/")]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "sub", "iss", "aud"]);
    let claims = decode::<Identity>(token, &key, &validation)
        .map_err(|_| invalid())?
        .claims;
    if claims.nonce != nonce {
        return Err(invalid());
    }
    Ok(claims)
}

// ---- link ------------------------------------------------------------------------------------

fn dberr(e: rusqlite::Error) -> HttpError {
    tracing::error!("auth: database error: {e}");
    HttpError::new(500, "server_error")
}

fn unavailable() -> HttpError {
    HttpError::new(403, "rauthy_account_unavailable")
}

/// What the password check leaves for the commit: the account and the exact hash the person proved.
struct LinkPre {
    user_id: String,
    pw_hash: String,
}

/// Before the exchange (blocking, never inside the async runtime: it hashes). The signed-in person must be an
/// ordinary active account that can still be linked, and must re-enter their password. The attempt is charged to the
/// same per-account limiter as re-authentication and never refunded: linking happens once.
fn link_precheck(c: &Ctx, h: &HeaderMap, password: &str) -> Result<LinkPre, HttpError> {
    let p = require_principal(c, h)?;
    let ip = guard::client_ip(h)?;
    let conn = || c.db.lock().unwrap_or_else(|e| e.into_inner());
    guard::limit(&conn(), c.keys, Action::Reauth, &ip, Some(&format!("user:{}", p.user_id)), c.now)?;
    let row: Option<(Option<String>, String, Option<i64>, bool)> = conn()
        .query_row(
            "SELECT pw_hash, trust, email_verified_at, EXISTS (SELECT 1 FROM rauthy_identities WHERE user_id = users.id)
             FROM users WHERE id = ?1 AND deleted_at IS NULL AND suspended_at IS NULL",
            [&p.user_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(dberr)?;
    let Some((Some(pw_hash), trust, Some(_), linked)) = row else { return Err(HttpError::new(403, "not_eligible")) };
    // Never an administrator (their link is made by hand), and only the levels an applicant or teacher can have.
    if !matches!(trust.as_str(), "pending" | "teacher") {
        return Err(HttpError::new(403, "not_eligible"));
    }
    if linked {
        return Err(HttpError::new(409, "already_linked"));
    }
    if !verify_password(&pw_hash, password) {
        return Err(HttpError::new(401, "invalid_credentials"));
    }
    Ok(LinkPre { user_id: p.user_id, pw_hash })
}

/// After the exchange: every condition is decided again inside one transaction, so nothing that changed since the
/// password check (a reset, a suspension, a promotion, a second link) can slip through.
fn link_commit(c: &Ctx, pre: &LinkPre, identity: &Identity) -> Result<(), HttpError> {
    if !identity.email_verified || identity.sub.is_empty() || identity.sub.len() > 256 {
        return Err(HttpError::new(403, "rauthy_email_unverified"));
    }
    require_fresh(identity.auth_time, c.now)?;
    let email = identity.email.trim().to_ascii_lowercase();
    let mut conn = c.db.lock().unwrap_or_else(|e| e.into_inner());
    let tx = conn.transaction().map_err(dberr)?;
    let eligible: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM users WHERE id = ?1 AND pw_hash = ?2 AND email_verified_at IS NOT NULL AND trust IN ('pending','teacher')
               AND deleted_at IS NULL AND suspended_at IS NULL",
            params![pre.user_id, pre.pw_hash],
            |r| r.get(0),
        )
        .optional()
        .map_err(dberr)?;
    if eligible.is_none() {
        return Err(HttpError::new(403, "not_eligible"));
    }
    let has_link: bool = tx
        .query_row("SELECT EXISTS (SELECT 1 FROM rauthy_identities WHERE user_id = ?1)", [&pre.user_id], |r| r.get(0))
        .map_err(dberr)?;
    if has_link {
        return Err(HttpError::new(409, "already_linked"));
    }
    // The subject is someone else's, or the LeftHandDev address belongs to a different D.A.D account: refused
    // the same way, so neither answer says whose it is.
    let subject_taken: bool = tx
        .query_row("SELECT EXISTS (SELECT 1 FROM rauthy_identities WHERE subject = ?1)", [&identity.sub], |r| r.get(0))
        .map_err(dberr)?;
    let email_taken: bool = tx
        .query_row("SELECT EXISTS (SELECT 1 FROM users WHERE email = ?1 AND id <> ?2)", params![email, pre.user_id], |r| r.get(0))
        .map_err(dberr)?;
    if subject_taken || email_taken {
        return Err(unavailable());
    }
    match tx.execute(
        "INSERT INTO rauthy_identities (subject, user_id, linked_at, how) VALUES (?1, ?2, ?3, 'password')",
        params![identity.sub, pre.user_id, c.now],
    ) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => return Err(unavailable()),
        Err(e) => return Err(dberr(e)),
    }
    let fields = AuditFields { action: "rauthy_link", target_id: Some(&pre.user_id), detail: Some(json!({ "how": "password" })), ..Default::default() };
    audit(&tx, Some(&pre.user_id), "user", &fields, c.now, None, false, &uuid_v4()).map_err(dberr)?;
    tx.commit().map_err(dberr)?;
    tracing::info!(user = pre.user_id.as_str(), "auth: LeftHandDev identity linked");
    Ok(())
}

/// `POST /auth/rauthy/link`: a signed-in person (Bearer) joins the LeftHandDev identity they just signed in with to
/// their existing password account. For people whose LeftHandDev address is not their account address, so the
/// sign-in by matching address cannot find them. Needs the password again, a LeftHandDev sign-in from the last two
/// minutes, and passwords still being on (it is a password route).
pub async fn link(state: &Arc<super::router::AuthState>, headers: &HeaderMap, client: &ClientInfo, body: &[u8]) -> Result<Response, HttpError> {
    require_origin_for_cookie(client)?;
    let pairs = client_candidates(state, client)?;
    let body = super::http::parse_json(headers, body, super::http::MAX_BODY_BYTES)?;
    let pair = select(pairs, client, named_redirect(&body)?)?;
    let proof = read_proof(&body)?;
    let password = read_password(&body, "password")?;
    let (st, h) = (state.clone(), headers.clone());
    let pre = tokio::task::spawn_blocking(move || {
        let c = Ctx { db: &st.db, cfg: &st.cfg, keys: &st.keys, now: (st.clock)() };
        link_precheck(&c, &h, &password)
    })
    .await
    .map_err(|_| HttpError::new(500, "server_error"))??;
    let identity = exchange_identity(state, &pair, &proof).await?;
    let st = state.clone();
    tokio::task::spawn_blocking(move || {
        let c = Ctx { db: &st.db, cfg: &st.cfg, keys: &st.keys, now: (st.clock)() };
        link_commit(&c, &pre, &identity)
    })
    .await
    .map_err(|_| HttpError::new(500, "server_error"))??;
    Ok(super::http::json(200, &json!({ "ok": true, "linked": true }), &[]))
}

// ---- re-authentication -----------------------------------------------------------------------

struct ReauthPre {
    principal: Principal,
    subject: String,
    refund: guard::Refund,
}

/// Before the exchange: a signed-in person whose account is linked. The attempt is charged to the same limiter as the
/// password re-entry and given back only on success (an active administrator re-authenticates every few minutes).
fn reauth_precheck(c: &Ctx, h: &HeaderMap) -> Result<ReauthPre, HttpError> {
    let principal = require_principal(c, h)?;
    let ip = guard::client_ip(h)?;
    let conn = || c.db.lock().unwrap_or_else(|e| e.into_inner());
    let refund = guard::limit(&conn(), c.keys, Action::Reauth, &ip, Some(&format!("user:{}", principal.user_id)), c.now)?;
    let subject: Option<String> = conn()
        .query_row(
            "SELECT i.subject FROM rauthy_identities i JOIN users u ON u.id = i.user_id
             WHERE u.id = ?1 AND u.deleted_at IS NULL AND u.suspended_at IS NULL",
            [&principal.user_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(dberr)?;
    let subject = subject.ok_or_else(|| HttpError::new(403, "not_linked"))?;
    Ok(ReauthPre { principal, subject, refund })
}

/// After the exchange: the token must be for THIS account's linked subject and from a sign-in made just now; the
/// session and the link are read again, so a logout or a re-link during the exchange cannot be used.
fn reauth_finish(c: &Ctx, h: &HeaderMap, pre: &ReauthPre, identity: &Identity) -> Result<Response, HttpError> {
    if identity.sub != pre.subject {
        return Err(HttpError::new(403, "wrong_identity"));
    }
    require_fresh(identity.auth_time, c.now)?;
    let still = require_principal(c, h)?;
    if still != pre.principal {
        return Err(HttpError::new(401, "unauthorized"));
    }
    let conn = c.db.lock().unwrap_or_else(|e| e.into_inner());
    let epoch: Option<i64> = conn
        .query_row(
            "SELECT u.device_epoch FROM users u JOIN rauthy_identities i ON i.user_id = u.id
             WHERE u.id = ?1 AND i.subject = ?2 AND u.deleted_at IS NULL AND u.suspended_at IS NULL",
            params![pre.principal.user_id, pre.subject],
            |r| r.get(0),
        )
        .optional()
        .map_err(dberr)?;
    let epoch = epoch.ok_or_else(|| HttpError::new(403, "not_linked"))?;
    pre.refund.refund(&conn);
    let (token, expires_in) = issue_sudo(c.keys, &pre.principal, epoch, c.now);
    tracing::info!(user = pre.principal.user_id.as_str(), "auth: reauthenticated with LeftHandDev");
    Ok(super::http::json(200, &json!({ "sudo_token": token, "expires_in": expires_in }), &[]))
}

/// `POST /auth/rauthy/reauth`: the sudo step for people who sign in with LeftHandDev. The app sends them through
/// LeftHandDev with `prompt=login&max_age=0` and posts the code here. The id_token must be for the subject linked to
/// this account and its `auth_time` at most 120 s old; then the usual 5-minute sudo token is issued (X-Sudo-Token),
/// bound to this session and device epoch. Not a password route: it works with passwords off, and needs no known device.
pub async fn reauth(state: &Arc<super::router::AuthState>, headers: &HeaderMap, client: &ClientInfo, body: &[u8]) -> Result<Response, HttpError> {
    require_origin_for_cookie(client)?;
    let pairs = client_candidates(state, client)?;
    let body = super::http::parse_json(headers, body, super::http::MAX_BODY_BYTES)?;
    let pair = select(pairs, client, named_redirect(&body)?)?;
    let proof = read_proof(&body)?;
    let (st, h) = (state.clone(), headers.clone());
    let pre = tokio::task::spawn_blocking(move || {
        let c = Ctx { db: &st.db, cfg: &st.cfg, keys: &st.keys, now: (st.clock)() };
        reauth_precheck(&c, &h)
    })
    .await
    .map_err(|_| HttpError::new(500, "server_error"))??;
    let identity = exchange_identity(state, &pair, &proof).await?;
    let (st, h) = (state.clone(), headers.clone());
    tokio::task::spawn_blocking(move || {
        let c = Ctx { db: &st.db, cfg: &st.cfg, keys: &st.keys, now: (st.clock)() };
        reauth_finish(&c, &h, &pre, &identity)
    })
    .await
    .map_err(|_| HttpError::new(500, "server_error"))?
}

fn issue(
    c: &Ctx,
    headers: &HeaderMap,
    client: &ClientInfo,
    identity: Identity,
) -> Result<Response, HttpError> {
    if !identity.email_verified || identity.sub.is_empty() || identity.sub.len() > 256 {
        return Err(HttpError::new(403, "rauthy_email_unverified"));
    }
    let email = identity.email.trim().to_ascii_lowercase();
    let refused = || HttpError::new(403, "rauthy_account_unavailable");
    let db_error = |_| HttpError::new(500, "server_error");
    let family = uuid_v4();
    let refresh = random_token();
    let expires = c.now + c.cfg.refresh_ttl.min(c.cfg.session_max) * 1000;
    let mut conn = c.db.lock().unwrap_or_else(|p| p.into_inner());
    let tx = conn.transaction().map_err(db_error)?;
    let linked: Option<String> = tx
        .query_row(
            "SELECT user_id FROM rauthy_identities WHERE subject=?1",
            [&identity.sub],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let (user_id, trust): (String, String) = if let Some(id) = &linked {
        // An account that is already linked by its Rauthy subject signs in whatever its level, admin
        // included (and keeps doing so if it is promoted later). Admin is never LINKED by email below.
        tx.query_row(
            "SELECT id, trust FROM users WHERE id=?1 AND email_verified_at IS NOT NULL
             AND trust IN ('pending','teacher','admin') AND deleted_at IS NULL AND suspended_at IS NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?
        .ok_or_else(refused)?
    } else {
        // This issuer is explicitly trusted to assert verified email ownership. Administrative
        // D.A.D. accounts still use their existing credentials. an admin is linked by hand, never
        // by an email match.
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id, trust FROM users WHERE email=?1 AND email_verified_at IS NOT NULL
             AND trust IN ('pending','teacher') AND deleted_at IS NULL AND suspended_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM rauthy_identities WHERE user_id=users.id)",
                [&email],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_error)?;
        // How the link came about, kept with it: 'email' (the verified address matched an account) or 'signup'.
        let how = if existing.is_some() { "email" } else { "signup" };
        let account = match existing {
            Some(account) => account,
            None => {
                // Create the account only when NO row holds this address (users.email is unique; a
                // deleted account has a NULL email). A row that is unverified, suspended, admin or
                // linked to another Rauthy identity is refused, never taken over or duplicated.
                let taken: bool = tx
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM users WHERE email=?1)",
                        [&email],
                        |r| r.get(0),
                    )
                    .map_err(db_error)?;
                if taken {
                    return Err(refused());
                }
                // The issuer has proved the mailbox, so the address starts verified and the account
                // starts where a normal signup lands after its email link: `pending`, with an approval
                // request (the same insert as tokens.rs) so an admin decides who becomes a teacher.
                // No password: the person signs in through LeftHandDev.
                let id = uuid_v4();
                tx.execute(
                    "INSERT INTO users (id,email,email_verified_at,trust,created_at) VALUES (?1,?2,?3,?4,?3)",
                    params![id, email, c.now, super::config::AFTER_VERIFY],
                )
                .map_err(db_error)?;
                tx.execute(
                    "INSERT INTO approval_requests (id, user_id, requested_at, email_domain, display_name_snapshot, profile_snapshot)
                     SELECT ?1, id, ?2, substr(email, instr(email, '@') + 1), display_name, profile
                     FROM users WHERE id=?3",
                    params![uuid_v4(), c.now, id],
                )
                .map_err(db_error)?;
                tracing::info!(user = id.as_str(), "auth: account created from LeftHandDev sign-in");
                (id, super::config::AFTER_VERIFY.to_string())
            }
        };
        tx.execute(
            "INSERT INTO rauthy_identities (subject,user_id,linked_at,how) VALUES (?1,?2,?3,?4)",
            params![identity.sub, account.0, c.now, how],
        )
        .map_err(db_error)?;
        account
    };
    tx.execute(
        "INSERT INTO sessions (id,family_id,user_id,refresh_hash,created_at,auth_at,expires_at,user_agent)
         VALUES (?1,?2,?3,?4,?5,?5,?6,?7)",
        params![uuid_v4(),family,user_id,sha256(&refresh),c.now,expires,user_agent(headers)]
    ).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(token_response(
        c, client, &user_id, &trust, &family, &refresh, expires, None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(pairs: &[(&str, &str)]) -> AuthConfig {
        let mut c = AuthConfig::new(&"s".repeat(32), vec![]).unwrap();
        c.apply_sign_in_env(|k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()));
        c
    }

    fn web(origin: &str) -> ClientInfo {
        ClientInfo { mode: ClientMode::Web, origin: Some(origin.to_string()) }
    }

    fn native() -> ClientInfo {
        ClientInfo { mode: ClientMode::Native, origin: None }
    }

    fn pair(cfg: &AuthConfig, client: &ClientInfo, named: Option<&str>) -> Result<(String, String), (u16, String)> {
        select(candidates(cfg, client.mode), client, named)
            .map(|c| (c.id.as_str().to_string(), c.redirect))
            .map_err(|e| (e.status, e.code))
    }

    #[test]
    fn nothing_configured_is_no_client_for_either_build() {
        let c = configured(&[]);
        assert!(!c.rauthy_enabled());
        assert!(candidates(&c, ClientMode::Web).is_empty() && candidates(&c, ClientMode::Native).is_empty());
    }

    /// `DAD_RAUTHY_DEV=1` alone: the same two localhost clients and the same redirect URIs as before configuration existed.
    #[test]
    fn the_dev_flag_keeps_the_localhost_clients_and_their_redirects() {
        let c = configured(&[("DAD_RAUTHY_DEV", "1")]);
        assert!(c.rauthy_enabled());
        assert_eq!(
            pair(&c, &web("http://127.0.0.1:8781"), None).unwrap(),
            ("dad-web-dev".to_string(), "http://127.0.0.1:8781/account/rauthy/index.html".to_string())
        );
        assert_eq!(
            pair(&c, &native(), None).unwrap(),
            ("dad-desktop-dev".to_string(), "http://127.0.0.1:8796/auth/callback".to_string())
        );
        // Served only from its own origin: any other site is refused, never handed the development client.
        for other in ["https://dad.lefthanddev.com", "http://127.0.0.1:8782", "http://localhost:8781"] {
            assert_eq!(pair(&c, &web(other), None), Err((403, "origin_required".into())), "{other}");
        }
    }

    /// A configured pair needs no development flag, and a web request is served only from the redirect's own origin.
    #[test]
    fn a_configured_client_is_used_for_its_own_mode_and_only_from_its_own_origin() {
        let c = configured(&[
            ("DAD_RAUTHY_CLIENT_ID", "dad-web"),
            ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html"),
            ("DAD_RAUTHY_DESKTOP_CLIENT_ID", "dad-desktop"),
            ("DAD_RAUTHY_DESKTOP_REDIRECT", "http://127.0.0.1:8796/auth/callback"),
        ]);
        assert!(c.rauthy_enabled() && !c.lefthanddev, "configuration alone enables the routes");
        assert_eq!(
            pair(&c, &web("https://dad.lefthanddev.com"), None).unwrap(),
            ("dad-web".to_string(), "https://dad.lefthanddev.com/account/rauthy/index.html".to_string())
        );
        assert_eq!(
            pair(&c, &native(), None).unwrap(),
            ("dad-desktop".to_string(), "http://127.0.0.1:8796/auth/callback".to_string())
        );
        // The development origin is not served when only a hosted client is configured.
        assert_eq!(pair(&c, &web("http://127.0.0.1:8781"), None), Err((403, "origin_required".into())));
        // The host is compared as a whole: a lookalike site and another port are other origins.
        for other in ["https://dad.lefthanddev.com.evil.example", "https://dad.lefthanddev.com:8443", "http://dad.lefthanddev.com"] {
            assert_eq!(pair(&c, &web(other), None), Err((403, "origin_required".into())), "{other}");
        }
    }

    /// Both exist (a development box that also has the hosted clients): each origin keeps its own pair.
    #[test]
    fn a_configured_pair_and_the_development_pair_live_side_by_side() {
        let c = configured(&[
            ("DAD_RAUTHY_DEV", "1"),
            ("DAD_RAUTHY_CLIENT_ID", "dad-web"),
            ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html"),
        ]);
        assert_eq!(pair(&c, &web("http://127.0.0.1:8781"), None).unwrap().0, "dad-web-dev");
        assert_eq!(pair(&c, &web("https://dad.lefthanddev.com"), None).unwrap().0, "dad-web");
        // A desktop pair configured on that box wins over the development one: a production sign-in must never be
        // redeemed for a development client. Both desktop clients land on the app's one loopback listener, so the
        // development desktop build cannot be told apart from the hosted one by the server (see the README).
        let c = configured(&[
            ("DAD_RAUTHY_DEV", "1"),
            ("DAD_RAUTHY_DESKTOP_CLIENT_ID", "dad-desktop"),
            ("DAD_RAUTHY_DESKTOP_REDIRECT", "http://127.0.0.1:8796/auth/callback"),
        ]);
        assert_eq!(pair(&c, &native(), None).unwrap().0, "dad-desktop");
        assert_eq!(
            pair(&c, &native(), Some("http://127.0.0.1:8796/auth/callback")).unwrap().0,
            "dad-desktop",
            "naming the shared redirect cannot reach the development client"
        );
    }

    /// A client may say which redirect its sign-in used; it can only name a configured one. The string sent to Rauthy
    /// always comes from configuration.
    #[test]
    fn a_named_redirect_must_be_the_configured_one() {
        let c = configured(&[("DAD_RAUTHY_DEV", "1")]);
        let ok = Some("http://127.0.0.1:8796/auth/callback");
        assert_eq!(pair(&c, &native(), ok).unwrap().0, "dad-desktop-dev");
        for named in ["https://evil.example/cb", "http://127.0.0.1:8796/auth/callback/", "http://127.0.0.1:8796/auth/callback?x=1", ""] {
            assert_eq!(pair(&c, &native(), Some(named)), Err((400, "redirect_uri_mismatch".into())), "{named:?}");
        }
        // The web side is held to the same list, and its origin rule still comes first.
        assert_eq!(pair(&c, &web("http://127.0.0.1:8781"), ok), Err((400, "redirect_uri_mismatch".into())));
        assert_eq!(
            pair(&c, &web("http://127.0.0.1:8781"), Some("http://127.0.0.1:8781/account/rauthy/index.html")).unwrap().0,
            "dad-web-dev"
        );
        // A body value that is not a redirect string at all is refused, not coerced.
        for body in [json!({ "redirect_uri": 5 }), json!({ "redirect_uri": [] }), json!({ "redirect_uri": "x".repeat(2049) })] {
            assert_eq!(named_redirect(body.as_object().unwrap()).unwrap_err().code, "redirect_uri_mismatch", "{body}");
        }
        assert_eq!(named_redirect(json!({ "redirect_uri": null }).as_object().unwrap()).unwrap(), None);
        assert_eq!(named_redirect(&Map::new()).unwrap(), None);
    }

    #[test]
    fn a_redirects_origin_is_its_scheme_and_authority_lowercased() {
        assert_eq!(origin_of("https://dad.lefthanddev.com/account/rauthy/index.html").as_deref(), Some("https://dad.lefthanddev.com"));
        assert_eq!(origin_of("HTTP://127.0.0.1:8796/auth/callback").as_deref(), Some("http://127.0.0.1:8796"));
        assert_eq!(origin_of("https://Dad.LeftHandDev.com/x").as_deref(), Some("https://dad.lefthanddev.com"));
        assert_eq!(origin_of("https://dad.lefthanddev.com?x=1").as_deref(), Some("https://dad.lefthanddev.com"));
        for bad in ["dad.lefthanddev.com/cb", "https:///cb", "https://u:p@dad.lefthanddev.com/cb", "https://a b/cb", ""] {
            assert_eq!(origin_of(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_client_id_is_never_in_debug_output() {
        let c = configured(&[("DAD_RAUTHY_CLIENT_ID", "dad-web-prod"), ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html")]);
        let shown = format!("{:?}", c.rauthy_web);
        assert!(!shown.contains("dad-web-prod"), "{shown}");
        assert!(shown.contains("<redacted>") && shown.contains("https://dad.lefthanddev.com/account/rauthy/index.html"), "{shown}");
        assert!(!format!("{:?}", ClientId("dad-desktop-prod".into())).contains("dad-desktop-prod"));
    }

    #[test]
    fn verified_subject_links_once_and_preserves_the_dad_account() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::db::open(&dir.path().join("test.db")).unwrap();
        crate::db::migrate(
            &mut db,
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../worker/migrations"),
        )
        .unwrap();
        db.execute(
            "INSERT INTO users (id,email,trust,created_at,email_verified_at)
             VALUES ('teacher-id','teacher@example.test','teacher',1,1),
                    ('admin-id','admin@example.test','admin',1,1)",
            [],
        )
        .unwrap();
        let db = std::sync::Mutex::new(db);
        let cfg = super::super::config::AuthConfig::new(&"s".repeat(32), vec![]).unwrap();
        let keys = super::super::crypto::derive_keys(&cfg.secret);
        let ctx = Ctx {
            db: &db,
            cfg: &cfg,
            keys: &keys,
            now: 1000,
        };
        let client = ClientInfo {
            mode: super::super::http::ClientMode::Native,
            origin: None,
        };
        let headers = HeaderMap::new();
        let identity = |subject: &str, email: &str, verified| Identity {
            sub: subject.into(),
            email: email.into(),
            email_verified: verified,
            nonce: "fixture".into(),
            auth_time: None,
        };

        assert!(
            issue(
                &ctx,
                &headers,
                &client,
                identity("a", "teacher@example.test", false)
            )
            .is_err()
        );
        assert!(
            issue(
                &ctx,
                &headers,
                &client,
                identity("a", "admin@example.test", true)
            )
            .is_err()
        );
        assert!(
            issue(
                &ctx,
                &headers,
                &client,
                identity("a", "teacher@example.test", true)
            )
            .is_ok()
        );
        assert!(
            issue(
                &ctx,
                &headers,
                &client,
                identity("b", "teacher@example.test", true)
            )
            .is_err()
        );
        assert!(
            issue(
                &ctx,
                &headers,
                &client,
                identity("a", "new@example.test", true)
            )
            .is_ok()
        );
        let db = db.lock().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT user_id FROM rauthy_identities WHERE subject='a'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "teacher-id"
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM sessions WHERE user_id='teacher-id'",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
            2
        );
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        db: std::sync::Mutex<rusqlite::Connection>,
        cfg: super::super::config::AuthConfig,
        keys: super::super::crypto::Keys,
    }

    impl Fixture {
        fn new(users_sql: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut db = crate::db::open(&dir.path().join("test.db")).unwrap();
            crate::db::migrate(
                &mut db,
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../worker/migrations"),
            )
            .unwrap();
            db.execute_batch(users_sql).unwrap();
            let cfg = super::super::config::AuthConfig::new(&"s".repeat(32), vec![]).unwrap();
            let keys = super::super::crypto::derive_keys(&cfg.secret);
            Fixture { _dir: dir, db: std::sync::Mutex::new(db), cfg, keys }
        }

        fn attempt(&self, subject: &str, email: &str, verified: bool) -> Result<(), (u16, String)> {
            let ctx = Ctx { db: &self.db, cfg: &self.cfg, keys: &self.keys, now: 5000 };
            let client = ClientInfo { mode: super::super::http::ClientMode::Native, origin: None };
            let identity = Identity {
                sub: subject.into(),
                email: email.into(),
                email_verified: verified,
                nonce: "fixture".into(),
            auth_time: None,
            };
            issue(&ctx, &HeaderMap::new(), &client, identity)
                .map(|_| ())
                .map_err(|e| (e.status, e.code))
        }

        fn sign_in(&self, subject: &str, email: &str, verified: bool) -> bool {
            self.attempt(subject, email, verified).is_ok()
        }

        /// Refused with the person-facing 403, not by a database error further down.
        fn refused(&self, subject: &str, email: &str) -> bool {
            self.attempt(subject, email, true) == Err((403, "rauthy_account_unavailable".into()))
        }

        fn count(&self, sql: &str) -> i64 {
            self.db.lock().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
        }
    }

    #[test]
    fn an_unknown_verified_email_gets_one_pending_account_and_one_approval_request() {
        let f = Fixture::new("");
        assert_eq!(f.attempt("new-sub", "New.Teacher@Example.test", false), Err((403, "rauthy_email_unverified".into())), "unverified email never creates");
        assert_eq!(f.count("SELECT COUNT(*) FROM users"), 0);

        assert!(f.sign_in("new-sub", "New.Teacher@Example.test", true));
        let row: (String, String, i64, Option<String>) = f
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT email, trust, email_verified_at, pw_hash FROM users",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, ("new.teacher@example.test".into(), "pending".into(), 5000, None));
        assert_eq!(f.count("SELECT COUNT(*) FROM approval_requests WHERE decided_at IS NULL AND email_domain='example.test'"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE subject='new-sub'"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM sessions"), 1);

        // The next sign-in finds the linked account: no second account, request or link.
        assert!(f.sign_in("new-sub", "New.Teacher@Example.test", true));
        assert_eq!(f.count("SELECT COUNT(*) FROM users"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM approval_requests"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM sessions"), 2);
    }

    /// Deleting an account frees its LeftHandDev subject: the same person can sign in again later and get a NEW account.
    /// Before this, the `rauthy_identities` row outlived the account, and the subject was refused for ever (the link
    /// points at a deleted row, which `issue` treats as unavailable).
    #[test]
    fn deleting_a_linked_account_frees_its_leftanddev_subject_for_a_fresh_account() {
        use super::super::password::{Argon2Params, hash_password};
        const FAST: Argon2Params = Argon2Params { m: 8, t: 1, p: 1 };
        const PW: &str = "violet-harbor-tractor";
        let phc = hash_password(PW, FAST).unwrap().phc;
        let mut f = Fixture::new(&format!(
            "INSERT INTO users (id,email,pw_hash,pw_params,trust,created_at,email_verified_at)
             VALUES ('teacher-id','teacher@example.test','{phc}','{{}}','teacher',1,1);"
        ));
        f.cfg.argon2 = FAST;
        // The password account is linked by its verified address.
        assert!(f.sign_in("sub-1", "teacher@example.test", true));
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE subject='sub-1' AND user_id='teacher-id'"), 1);
        let ctx = Ctx { db: &f.db, cfg: &f.cfg, keys: &f.keys, now: 5000 };
        let client = ClientInfo { mode: super::super::http::ClientMode::Native, origin: None };
        let access = {
            let response = issue(&ctx, &HeaderMap::new(), &client, Identity { sub: "sub-1".into(), email: "teacher@example.test".into(), email_verified: true, nonce: "fixture".into(), auth_time: None }).unwrap();
            let body = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async { axum::body::to_bytes(response.into_body(), 1_000_000).await.unwrap() });
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["access_token"].as_str().unwrap().to_string()
        };
        let mut headers = HeaderMap::new();
        headers.append(axum::http::HeaderName::from_static("x-forwarded-for"), axum::http::HeaderValue::from_static("10.0.0.1"));
        headers.append(axum::http::HeaderName::from_static("authorization"), axum::http::HeaderValue::from_str(&format!("Bearer {access}")).unwrap());
        let body = serde_json::json!({ "password": PW });
        let gone = super::super::account::delete_account(&ctx, &headers, &client, body.as_object().unwrap(), &|_, _, _| Ok(()), &mut super::super::mail::Outbox::new()).unwrap();
        assert_eq!(gone.status(), 204);

        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities"), 0, "the link goes with the account");
        // The same LeftHandDev identity starts over: a new pending account, not 'rauthy_account_unavailable'.
        assert!(f.sign_in("sub-1", "teacher@example.test", true), "the subject is free again");
        assert_eq!(f.count("SELECT COUNT(*) FROM users WHERE email='teacher@example.test' AND trust='pending' AND deleted_at IS NULL"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE subject='sub-1' AND user_id <> 'teacher-id'"), 1);
    }

    #[test]
    fn a_sign_in_link_records_how_and_when_it_was_made() {
        let f = Fixture::new("INSERT INTO users (id,email,trust,created_at,email_verified_at) VALUES ('t-id','t@example.test','teacher',1,1);");
        assert!(f.sign_in("by-email", "t@example.test", true));
        assert!(f.sign_in("by-signup", "fresh@example.test", true));
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE subject='by-email' AND how='email' AND linked_at=5000"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE subject='by-signup' AND how='signup' AND linked_at=5000"), 1);
    }

    /// The commit decides everything again inside its own transaction: a password that changed after it was
    /// checked (a reset), or a promotion to admin, stops the link.
    #[test]
    fn the_link_commit_refuses_an_account_that_changed_since_the_password_was_checked() {
        let f = Fixture::new("INSERT INTO users (id,email,pw_hash,trust,created_at,email_verified_at) VALUES ('t-id','t@example.test','hash-1','pending',1,1);");
        let ctx = Ctx { db: &f.db, cfg: &f.cfg, keys: &f.keys, now: 5000 };
        let identity = || Identity { sub: "s".into(), email: "n@example.test".into(), email_verified: true, nonce: "x".into(), auth_time: Some(5) };
        let pre = |hash: &str| LinkPre { user_id: "t-id".into(), pw_hash: hash.into() };
        assert_eq!(link_commit(&ctx, &pre("hash-0"), &identity()).unwrap_err().code, "not_eligible", "the password was reset meanwhile");
        f.db.lock().unwrap().execute("UPDATE users SET trust='admin'", []).unwrap();
        assert_eq!(link_commit(&ctx, &pre("hash-1"), &identity()).unwrap_err().code, "not_eligible", "promoted meanwhile");
        f.db.lock().unwrap().execute("UPDATE users SET trust='pending', suspended_at=1", []).unwrap();
        assert_eq!(link_commit(&ctx, &pre("hash-1"), &identity()).unwrap_err().code, "not_eligible", "suspended meanwhile");
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities"), 0);
        f.db.lock().unwrap().execute("UPDATE users SET suspended_at=NULL", []).unwrap();
        assert!(link_commit(&ctx, &pre("hash-1"), &identity()).is_ok());
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE how='password' AND linked_at=5000"), 1);
    }

    #[test]
    fn a_linked_admin_signs_in_but_an_email_match_never_links_an_admin() {
        let f = Fixture::new(
            "INSERT INTO users (id,email,trust,created_at,email_verified_at)
             VALUES ('admin-id','admin@example.test','admin',1,1);",
        );
        assert!(f.refused("admin-sub", "admin@example.test"), "admin is not linked by email");
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities"), 0);
        assert_eq!(f.count("SELECT COUNT(*) FROM users"), 1, "and no duplicate is created");

        // The one-time link is made by hand.
        f.db.lock()
            .unwrap()
            .execute("INSERT INTO rauthy_identities (subject,user_id) VALUES ('admin-sub','admin-id')", [])
            .unwrap();
        assert!(f.sign_in("admin-sub", "admin@example.test", true));
        assert!(f.sign_in("admin-sub", "renamed@example.test", true), "found by subject, not email");
        assert!(f.refused("someone-else", "admin@example.test"), "another identity cannot take the admin");

        // A suspended linked admin is refused.
        f.db.lock().unwrap().execute("UPDATE users SET suspended_at=2 WHERE id='admin-id'", []).unwrap();
        assert!(f.refused("admin-sub", "admin@example.test"));
    }

    #[test]
    fn rows_that_cannot_sign_in_are_refused_never_duplicated_or_taken_over() {
        let f = Fixture::new(
            "INSERT INTO users (id,email,trust,created_at,email_verified_at,suspended_at) VALUES
               ('suspended-id','suspended@example.test','teacher',1,1,2);
             INSERT INTO users (id,email,trust,created_at) VALUES ('unverified-id','unverified@example.test','unverified',1);
             INSERT INTO users (id,email,trust,created_at,email_verified_at) VALUES
               ('pending-unverified-email-id','half@example.test','pending',1,NULL);
             INSERT INTO users (id,email,trust,created_at,email_verified_at) VALUES
               ('linked-id','linked@example.test','teacher',1,1);
             INSERT INTO rauthy_identities (subject,user_id) VALUES ('first-sub','linked-id');",
        );
        let before = f.count("SELECT COUNT(*) FROM users");
        for email in [
            "suspended@example.test",
            "unverified@example.test",
            "half@example.test",
            "linked@example.test",
        ] {
            assert!(f.refused("other-sub", email), "{email}");
        }
        assert_eq!(f.count("SELECT COUNT(*) FROM users"), before);
        assert_eq!(f.count("SELECT COUNT(*) FROM approval_requests"), 0);
        assert_eq!(f.count("SELECT COUNT(*) FROM rauthy_identities WHERE subject='other-sub'"), 0);
        assert_eq!(f.count("SELECT COUNT(*) FROM sessions"), 0);

        // A deleted account has no email left, so that address can start fresh.
        f.db.lock()
            .unwrap()
            .execute("INSERT INTO users (id,email,trust,created_at,deleted_at) VALUES ('gone-id',NULL,'teacher',1,2)", [])
            .unwrap();
        assert!(f.sign_in("fresh-sub", "gone@example.test", true));
        assert_eq!(f.count("SELECT COUNT(*) FROM users WHERE email='gone@example.test' AND trust='pending'"), 1);
    }
}
