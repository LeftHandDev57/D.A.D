//! Exchange a D.A.D. PKCE authorization code at the configured Rauthy issuer.
//! The browser never supplies email, account IDs, or Rauthy access tokens to this endpoint.
use super::{
    crypto::{random_token, sha256, uuid_v4},
    http::{ClientInfo, HttpError},
    session::{Ctx, token_response, user_agent},
};
use axum::{http::HeaderMap, response::Response};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

const ISSUER: &str = "https://login.lefthanddev.com/auth/v1";

#[derive(Deserialize)]
struct Tokens {
    id_token: String,
}

#[derive(Deserialize)]
struct Identity {
    sub: String,
    email: String,
    email_verified: bool,
    nonce: String,
}

pub async fn complete(
    state: &super::router::AuthState,
    headers: &HeaderMap,
    client: &ClientInfo,
    body: &[u8],
) -> Result<Response, HttpError> {
    super::session::require_origin_for_cookie(client)?;
    if std::env::var("DAD_RAUTHY_DEV").as_deref() != Ok("1") {
        return Err(HttpError::new(404, "not_found"));
    }
    let (client_id, redirect) = match client.mode {
        super::http::ClientMode::Web
            if client.origin.as_deref() == Some("http://127.0.0.1:8781") =>
        {
            ("dad-web-dev", "http://127.0.0.1:8781/account/rauthy/index.html")
        }
        super::http::ClientMode::Native => {
            ("dad-desktop-dev", "http://127.0.0.1:8796/auth/callback")
        }
        _ => return Err(HttpError::new(403, "origin_required")),
    };
    let body = super::http::parse_json(headers, body, super::http::MAX_BODY_BYTES)?;
    let code = body
        .get("code")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 2048)
        .ok_or(HttpError::new(400, "invalid_rauthy_code"))?;
    let verifier = body
        .get("verifier")
        .and_then(|v| v.as_str())
        .filter(|s| {
            (43..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
        .ok_or(HttpError::new(400, "invalid_rauthy_code"))?;
    let nonce = body
        .get("nonce")
        .and_then(|v| v.as_str())
        .filter(|s| s.len() == 43)
        .ok_or(HttpError::new(400, "invalid_rauthy_code"))?;
    let unavailable = || HttpError::new(502, "rauthy_unavailable");
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|_| unavailable())?;
    let reply = http
        .post(format!("{ISSUER}/oidc/token"))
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
        .get(format!("{ISSUER}/oidc/certs"))
        .send()
        .await
        .map_err(|_| unavailable())?
        .error_for_status()
        .map_err(|_| unavailable())?
        .json()
        .await
        .map_err(|_| unavailable())?;
    let identity = verified_identity(&tokens.id_token, &keys, client_id, nonce)?;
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
    validation.set_issuer(&[format!("{ISSUER}/")]);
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
        tx.query_row(
            "SELECT id, trust FROM users WHERE id=?1 AND email_verified_at IS NOT NULL
             AND trust IN ('pending','teacher') AND deleted_at IS NULL AND suspended_at IS NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?
        .ok_or_else(refused)?
    } else {
        // This issuer is explicitly trusted to assert verified email ownership. Administrative
        // D.A.D. accounts still use their existing credentials.
        let account: (String, String) = tx
            .query_row(
                "SELECT id, trust FROM users WHERE email=?1 AND email_verified_at IS NOT NULL
             AND trust IN ('pending','teacher') AND deleted_at IS NULL AND suspended_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM rauthy_identities WHERE user_id=users.id)",
                [&email],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(refused)?;
        tx.execute(
            "INSERT INTO rauthy_identities (subject,user_id) VALUES (?1,?2)",
            params![identity.sub, account.0],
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
}
