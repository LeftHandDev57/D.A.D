//! vershion-api: the pool, AI relay and billing server (docs/hosting-port.md).
//!
//! Configuration is environment variables only (see `config.rs`); secrets are never read from argv or logged.
mod ai;
mod auth;
mod billing;
mod blobs;
mod body;
mod config;
mod db;
mod pool;
mod ratelimit;

use ai::routes::{AiState, NoAuth, system_clock, tokio_spawn};
use ai::upstream::HttpTransport;
use billing::{BillingState, HttpStripe};
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// `share-core`'s own health value, so a running server proves the shared crate is linked and sane.
async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "share_core": share_core::health() }))
}

pub fn router() -> Router {
    Router::new().route("/health", get(health))
}

/// Everything the server serves so far: its own health check and the AI relay.
fn app(ai: Arc<AiState<HttpTransport>>, billing: Arc<BillingState<HttpStripe>>, auth: Option<Arc<auth::router::AuthState>>, pool: Option<Arc<pool::routes::PoolState>>) -> Router {
    let origins = Arc::new(ai.allowed_origins.clone());
    let mut r = router().merge(ai::routes::router(ai)).merge(billing::router(billing));
    match pool {
        Some(p) => r = r.merge(pool::routes::router(p)),
        // As the Worker without a hash key: the pool refuses, never hashing unkeyed (with the pool's CORS, so a browser reads the 503).
        None => {
            use axum::routing::any;
            let mut off = Router::new();
            for path in ["/items", "/items/{*rest}", "/blobs/{*rest}", "/me/export", "/me/invite", "/me/presets/{name}", "/circles", "/circles/{*rest}", "/admin/pool/{*rest}", "/admin/dmca/{*rest}"] {
                off = off.route(path, any(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "pool_not_configured" }))) }));
            }
            r = r.merge(off.layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
                let o = origins.clone();
                async move { pool::routes::cors_for(&o, req, next).await }
            })));
        }
    }
    match auth {
        Some(a) => r.merge(auth::router::router(a)),
        None => r,
    }
}

/// The pool, when `POOL_HASH_KEY` (32+ characters) and `AUTH_SECRET` are valid: its own connection to the file, the blob directory, the keys derived
/// from the hash key, and the auth package's sessions for sign-in and the admin guard. Notices a request queues are logged until pool mail is wired.
fn pool_state(cfg: &config::Config, conn: rusqlite::Connection, auth_conn: rusqlite::Connection) -> Option<Arc<pool::routes::PoolState>> {
    let secret = cfg.pool_hash_key.as_deref()?;
    let Some(root) = pool::fingerprint::derive_hash_key(secret, "full-hash") else {
        tracing::error!("POOL_HASH_KEY is shorter than 32 characters: the pool is not mounted");
        return None;
    };
    let Some(auth_secret) = &cfg.auth_secret else {
        tracing::warn!("AUTH_SECRET is not set: the pool is not mounted");
        return None;
    };
    let mut a = auth::config::AuthConfig::new(auth_secret, cfg.allowed_origins.clone()).map_err(|e| tracing::error!("{e}")).ok()?;
    // The pool's admin guard reads this copy, so it needs the same sign-in switches as the auth routes.
    a.apply_sign_in_env(|k| std::env::var(k).ok());
    let a = Arc::new(a);
    let fp = pool::fingerprint::Fingerprinter::from_root_hex(&root)?;
    let limit_hex = pool::fingerprint::derive_hash_key(secret, "rate-limit")?;
    let mut limit_key = [0u8; 32];
    for (i, b) in limit_key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&limit_hex[2 * i..2 * i + 2], 16).ok()?;
    }
    let mail = Arc::new(auth::smtp::MailEnv::from_lookup(|k| std::env::var(k).ok()).map_err(|e| tracing::error!("mail: {e}")).ok()?);
    let bridge = Arc::new(pool::authbridge::AuthBridge::new(auth_conn, a, Box::new(auth::router::system_now)));
    Some(Arc::new(pool::routes::PoolState {
        conn: Mutex::new(conn),
        store: blobs::BlobStore::new(&cfg.blobs).ok()?,
        core: pool::core::Core::new(Some(root)),
        fp,
        keys: pool::poolkeys::PoolKeys::from_secret(secret),
        limit_key,
        ip_prefix: 64,
        allowed_origins: cfg.allowed_origins.clone(),
        auth: Box::new(bridge.clone()),
        admin: Box::new(bridge),
        clock: Arc::new(auth::router::system_now),
        heavy: pool::publishrun::HeavySlots::default(),
        opens: pool::readslots::OpenReads::new(),
        heavy_wait: std::time::Duration::from_millis(pool::publishrun::HEAVY_QUEUE_WAIT_MS),
        body_deadline: std::time::Duration::from_millis(pool::publishrun::BODY_DEADLINE_MS as u64),
        notify: {
            let (mail, db) = (mail.clone(), Mutex::new(db::open(&cfg.db).ok()?));
            Arc::new(move |n| {
                for notice in n {
                    let conn = db.lock().unwrap_or_else(|p| p.into_inner());
                    if let Err(e) = pool::poolmail::deliver(&mail, &conn, &notice) {
                        tracing::warn!(kind = %notice.kind(), "pool notice not sent: {e}");
                    }
                }
            })
        },
    }))
}

/// The auth routes, when `AUTH_SECRET` is valid. Mail settings come from the process environment (SMTP_*, MAIL_*).
fn auth_state(cfg: &config::Config, conn: rusqlite::Connection) -> Option<Arc<auth::router::AuthState>> {
    let secret = cfg.auth_secret.as_ref()?;
    let mut a = auth::config::AuthConfig::new(secret, cfg.allowed_origins.clone()).map_err(|e| tracing::error!("{e}")).ok()?;
    a.apply_sign_in_env(|k| std::env::var(k).ok());
    let mail = auth::smtp::MailEnv::from_lookup(|k| std::env::var(k).ok()).map_err(|e| tracing::error!("mail: {e}")).ok()?;
    if !mail.smtp && !mail.log_mode {
        tracing::warn!("SMTP is not configured: confirmation and reset mail cannot be sent");
    }
    let mut st = auth::router::AuthState::new(conn, a, mail);
    pool::hooks::install(&mut st);
    st.approval_digest = std::env::var("APPROVAL_DIGEST").as_deref() == Ok("1");
    // The hostname the visit counts are limited to: the site's own, from its first allowed origin.
    let host = cfg.allowed_origins.first().and_then(|o| o.split("://").nth(1)).map(|h| h.split('/').next().unwrap_or(h).to_string()).filter(|h| !h.is_empty());
    st.visits = auth::admin_growth::Visits::from_settings(cfg.cf_analytics_token.clone(), cfg.cf_account_id.clone(), cfg.cf_site_tag.clone(), host);
    if !st.visits.configured() {
        tracing::info!("growth report: Cloudflare Web Analytics is not configured, visit counts are off");
    }
    Some(Arc::new(st))
}

/// Who is signed in: the pool's sessions when `AUTH_SECRET` is valid, otherwise nobody (only the relay key and the
/// keyless native app can call, and the buying routes answer 401). Each gets its own connection to the file.
fn authenticator(cfg: &config::Config) -> Box<dyn ai::routes::Authenticator> {
    let Some(secret) = &cfg.auth_secret else {
        tracing::warn!("AUTH_SECRET is not set: nobody can sign in");
        return Box::new(NoAuth);
    };
    match (auth::config::AuthConfig::new(secret, cfg.allowed_origins.clone()), db::open(&cfg.db)) {
        (Ok(a), Ok(conn)) => Box::new(auth::session::SessionAuth::new(conn, Arc::new(a))),
        (Err(e), _) => {
            tracing::error!("{e}");
            Box::new(NoAuth)
        }
        (_, Err(e)) => {
            tracing::error!("auth: could not open the database: {e}");
            Box::new(NoAuth)
        }
    }
}

/// The billing state for one database file: its own connection (WAL lets both write), Stripe settings from the config.
fn billing_state(cfg: &config::Config, conn: rusqlite::Connection) -> BillingState<HttpStripe> {
    let mut b = BillingState::new(conn, HttpStripe::new(), authenticator(cfg), system_clock());
    b.enabled = cfg.billing_enabled;
    b.stripe_key = cfg.stripe_key.clone();
    b.webhook_secret = cfg.stripe_webhook_secret.clone();
    b.publishable_key = cfg.stripe_publishable_key.clone();
    b
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let cfg = config::Config::from_env();
    if let Some(dir) = cfg.db.parent() {
        std::fs::create_dir_all(dir).expect("create the database directory");
    }
    let mut conn = db::open(&cfg.db).expect("open the database");
    let applied = db::migrate(&mut conn, &cfg.migrations).expect("migrate");
    tracing::info!(applied = applied.len(), "migrations");
    if cfg.openrouter.is_none() {
        tracing::warn!("the AI upstream key (CHEAPERINFERENCE_API_KEY, or OPENROUTER_API_KEY with AI_UPSTREAM=openrouter) is not set: the AI relay answers 503 ai_not_configured");
    }
    // Only worth a line when buying is on: with BILLING_ENABLED unset the webhook route is off anyway, and the
    // warning on every start read like a fault on a server where purchases are deliberately closed.
    if cfg.billing_enabled && cfg.stripe_webhook_secret.is_none() {
        tracing::warn!("BILLING_ENABLED is set but STRIPE_WEBHOOK_SECRET is not: /billing/webhook answers 503, so a payment would never be credited");
    }
    let billing = Arc::new(billing_state(&cfg, db::open(&cfg.db).expect("open the billing connection")));
    let auth = auth_state(&cfg, db::open(&cfg.db).expect("open the auth connection"));
    let pool = pool_state(&cfg, db::open(&cfg.db).expect("open the pool connection"), db::open(&cfg.db).expect("open the pool auth connection"));
    if pool.is_none() {
        tracing::warn!("POOL_HASH_KEY is not set (or AUTH_SECRET): the pool routes are not served");
    }
    // The pool's cron: the hourly stages every hour, the daily stages in the 04:xx UTC run (as the Worker's `scheduled` did).
    if let (Some(p), Ok(mail)) = (pool.clone(), auth::smtp::MailEnv::from_lookup(|k| std::env::var(k).ok())) {
        let mail_db = Mutex::new(db::open(&cfg.db).expect("open the pool mail connection"));
        tokio::spawn(async move {
            let (mail, mail_db) = (Arc::new(mail), Arc::new(mail_db));
            let hour = std::time::Duration::from_secs(3600);
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + hour, hour);
            loop {
                tick.tick().await;
                let (p, mail, mail_db) = (p.clone(), mail.clone(), mail_db.clone());
                let ran = tokio::task::spawn_blocking(move || {
                    let now = (p.clock)();
                    let h = pool::cronrun::run_hourly(&p, &mut |n| pool::poolmail::deliver(&mail, &mail_db.lock().unwrap_or_else(|e| e.into_inner()), n));
                    let d = (now / 3_600_000) % 24 == 4;
                    let daily = d.then(|| pool::cronrun::run_daily(&p));
                    (h, daily)
                })
                .await;
                match ran {
                    Ok((h, d)) => tracing::info!(?h, daily = d.is_some(), "pool cron"),
                    Err(e) => tracing::error!("pool cron panicked: {e}"),
                }
            }
        });
    }
    let job_ttl_ms = cfg.job_ttl_ms;
    let ai_auth = authenticator(&cfg);
    let state = Arc::new(AiState {
        conn: Mutex::new(conn),
        limits: cfg.limits,
        openrouter: cfg.openrouter,
        transport: HttpTransport::new(),
        auth: ai_auth,
        relay_key: cfg.relay_key,
        allowed_origins: cfg.allowed_origins,
        credits: true,
        clock: system_clock(),
        blobs: Some(blobs::BlobStore::new(&cfg.blobs).expect("open the blob directory")),
        spawn: tokio_spawn(),
    });

    // The Worker's hourly cron, AI stage: expired jobs and old usage rows.
    let hourly = state.clone();
    let hourly_billing = billing.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let dropped = ai::cron::prune(&hourly, job_ttl_ms);
            let limits = hourly_billing.with_conn(|c| ratelimit::prune(c, (hourly_billing.clock)()).unwrap_or(0));
            tracing::info!(dropped, limits, "hourly prune");
        }
    });

    let listener = tokio::net::TcpListener::bind(&cfg.listen).await.expect("bind");
    tracing::info!(addr = %cfg.listen, "listening");
    if let Some(a) = &auth {
        tokio::spawn(auth::cron::run(a.clone()));
    }
    axum::serve(listener, app(state, billing, auth, pool))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("serve");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_reports_ok_and_the_linked_share_core() {
        let res = router().oneshot(Request::get("/health").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["ok"], true);
        assert!(body["share_core"].is_number());
    }

    #[tokio::test]
    async fn unknown_paths_are_404() {
        let res = router().oneshot(Request::get("/nope").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), 404);
    }

    /// The whole server as main builds it, over a real migrated file: health and the AI health answer, and
    /// a keyless relay without an OpenRouter key says so.
    #[tokio::test]
    async fn the_assembled_app_serves_health_and_the_ai_routes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config::Config::from_lookup(|k| match k {
            "VERSHION_DB" => Some(dir.path().join("pool.db").to_string_lossy().into()),
            "VERSHION_BLOBS" => Some(dir.path().join("blobs").to_string_lossy().into()),
            "VERSHION_MIGRATIONS" => Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../worker/migrations").into()),
            _ => None,
        });
        let mut conn = db::open(&cfg.db).unwrap();
        assert!(db::migrate(&mut conn, &cfg.migrations).unwrap().len() >= 26);
        let billing = Arc::new(billing_state(&cfg, db::open(&cfg.db).unwrap()));
        let state = Arc::new(AiState {
            conn: Mutex::new(conn),
            limits: cfg.limits,
            openrouter: cfg.openrouter,
            transport: HttpTransport::new(),
            auth: Box::new(NoAuth),
            relay_key: cfg.relay_key,
            allowed_origins: vec!["https://app.example".into()],
            credits: true,
            clock: system_clock(),
            blobs: Some(blobs::BlobStore::new(&cfg.blobs).unwrap()),
            spawn: tokio_spawn(),
        });
        let get = |p: &str| Request::get(p).body(Body::empty()).unwrap();
        let ai_health = app(state.clone(), billing.clone(), None, None).oneshot(get("/ai/health")).await.unwrap();
        let body: Value = serde_json::from_slice(&ai_health.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body, json!({ "ok": true, "model": null, "ai": false, "upstream": "openrouter" }));
        assert_eq!(app(state.clone(), billing.clone(), None, None).oneshot(get("/health")).await.unwrap().status(), 200);
        let credits = app(state.clone(), billing.clone(), None, None).oneshot(get("/ai/credits")).await.unwrap();
        let body: Value = serde_json::from_slice(&credits.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["unlimited"], true, "the keyless native app is not on credits");
        // Billing is off by default: buying is a 404, and the webhook says it is not configured.
        assert_eq!(app(state.clone(), billing.clone(), None, None).oneshot(get("/billing/packs")).await.unwrap().status(), 404);
        let hook = Request::post("/billing/webhook").body(Body::empty()).unwrap();
        assert_eq!(app(state.clone(), billing.clone(), None, None).oneshot(hook).await.unwrap().status(), 503);
        // No hash key: the pool answers 503 pool_not_configured on its paths, as the Worker did.
        // ... and a browser can read that 503, and the preflight before it.
        let cross = Request::get("/items").header("origin", "https://app.example").body(Body::empty()).unwrap();
        let off = app(state.clone(), billing.clone(), None, None).oneshot(cross).await.unwrap();
        assert_eq!(off.headers()["access-control-allow-origin"], "https://app.example");
        let pre = Request::options("/circles").header("origin", "https://app.example").body(Body::empty()).unwrap();
        assert_eq!(app(state.clone(), billing.clone(), None, None).oneshot(pre).await.unwrap().status(), 204);
        let off = app(state, billing, None, None).oneshot(get("/items")).await.unwrap();
        assert_eq!(off.status(), 503);
        let body: Value = serde_json::from_slice(&off.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body, json!({ "error": "pool_not_configured" }));
    }

    /// The pool is mounted only with a valid hash key and auth secret; mounted, it answers 401 to a stranger on a pool route and on an admin route.
    #[tokio::test]
    async fn the_pool_is_mounted_with_its_keys_and_refuses_strangers() {
        let dir = tempfile::tempdir().unwrap();
        let get_cfg = |hash: &'static str| {
            let (db, blobs) = (dir.path().join("pool.db").to_string_lossy().to_string(), dir.path().join("blobs").to_string_lossy().to_string());
            config::Config::from_lookup(move |k| match k {
                "VERSHION_DB" => Some(db.clone()),
                "VERSHION_BLOBS" => Some(blobs.clone()),
                "VERSHION_MIGRATIONS" => Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../worker/migrations").into()),
                "AUTH_SECRET" => Some("a".repeat(40)),
                "POOL_HASH_KEY" if !hash.is_empty() => Some(hash.into()),
                _ => None,
            })
        };
        let cfg = get_cfg("0123456789abcdef0123456789abcdef0123456789");
        let mut conn = db::open(&cfg.db).unwrap();
        db::migrate(&mut conn, &cfg.migrations).unwrap();
        assert!(pool_state(&get_cfg(""), db::open(&cfg.db).unwrap(), db::open(&cfg.db).unwrap()).is_none());
        assert!(pool_state(&get_cfg("short"), db::open(&cfg.db).unwrap(), db::open(&cfg.db).unwrap()).is_none());
        let pool = pool_state(&cfg, db::open(&cfg.db).unwrap(), db::open(&cfg.db).unwrap()).expect("mounted");
        let billing = Arc::new(billing_state(&cfg, db::open(&cfg.db).unwrap()));
        let state = Arc::new(AiState {
            conn: Mutex::new(conn),
            limits: cfg.limits,
            openrouter: None,
            transport: HttpTransport::new(),
            auth: Box::new(NoAuth),
            relay_key: None,
            allowed_origins: vec![],
            credits: true,
            clock: system_clock(),
            blobs: None,
            spawn: tokio_spawn(),
        });
        let get = |p: &str| Request::get(p).header("x-forwarded-for", "203.0.113.9").body(Body::empty()).unwrap();
        let a = app(state, billing, None, Some(pool));
        assert_eq!(a.clone().oneshot(get("/items")).await.unwrap().status(), 401);
        assert_eq!(a.clone().oneshot(get("/admin/pool/reports")).await.unwrap().status(), 401);
        assert_eq!(a.oneshot(get("/circles")).await.unwrap().status(), 401);
    }
}
