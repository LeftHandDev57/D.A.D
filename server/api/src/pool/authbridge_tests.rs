//! Tests for `authbridge.rs`: a signed-in caller as the pool sees it, and the admin guard's refusals mapped to pool errors.
use super::*;
use crate::auth::session::access_token;
use crate::db;
use axum::http::{HeaderName, HeaderValue};
use std::path::Path;

const NOW: i64 = 1_800_000_000_000;

fn world() -> (AuthBridge, Arc<AuthConfig>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = db::open(&dir.path().join("t.db")).unwrap();
    db::migrate(&mut c, &Path::new(env!("CARGO_MANIFEST_DIR")).join("../worker/migrations")).unwrap();
    for (id, trust) in [("u1", "teacher"), ("a1", "admin")] {
        c.execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES (?1, ?2, 'N', ?3, 1)", rusqlite::params![id, format!("{id}@x.org"), trust]).unwrap();
        c.execute("INSERT INTO sessions (id, family_id, user_id, refresh_hash, created_at, auth_at, expires_at) VALUES (?1, ?2, ?3, ?1, 1, 1, ?4)", rusqlite::params![format!("s{id}"), format!("f{id}"), id, NOW + 86_400_000]).unwrap();
    }
    let cfg = Arc::new(AuthConfig::new(&"s".repeat(32), vec!["https://app.example.org".to_string()]).unwrap());
    (AuthBridge::new(c, cfg.clone(), Box::new(|| NOW)), cfg, dir)
}

fn headers(b: &AuthBridge, user: &str, trust: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    let tok = access_token(&b.ctx(), user, &format!("f{user}"), trust);
    h.append(HeaderName::from_static("authorization"), HeaderValue::from_str(&format!("Bearer {tok}")).unwrap());
    h.append(HeaderName::from_static("x-forwarded-for"), HeaderValue::from_static("203.0.113.5"));
    h
}

#[test]
fn a_bearer_token_names_the_caller_with_the_trust_in_the_database() {
    let (b, _cfg, _d) = world();
    let c = b.caller(&headers(&b, "u1", "admin")).unwrap();
    // The token claims admin; the database says teacher.
    assert_eq!((c.user_id.as_str(), c.trust.as_str(), c.family.as_deref()), ("u1", "teacher", Some("fu1")));
    assert!(b.caller(&HeaderMap::new()).is_none());
}

#[test]
fn the_admin_guard_refuses_a_teacher_and_an_admin_on_an_unknown_device_with_pool_errors() {
    let (b, _cfg, _d) = world();
    let e = b.admin(&headers(&b, "u1", "teacher"), false).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (403, "forbidden"));
    let e = b.admin(&headers(&b, "a1", "admin"), false).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (403, "known_device_required"));
    let e = b.admin(&HeaderMap::new(), false).unwrap_err();
    assert_eq!(e.status, 401);
    assert!(e.headers.iter().any(|h| h.0 == "WWW-Authenticate"));
}

/// With passwords off the pool's admin routes need the sudo token even for reads (`write == false` in the route table):
/// there is no known device to stand in for it. With passwords on, the guard is as it always was.
#[test]
fn with_passwords_off_every_pool_admin_route_needs_the_sudo_token_and_no_device() {
    use crate::auth::device::issue_sudo;
    use crate::auth::session::Principal;
    const ADMIN: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
    const FAMILY: &str = "dddddddd-dddd-dddd-dddd-dddddddddddd";
    for off in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db::open(&dir.path().join("t.db")).unwrap();
        db::migrate(&mut c, &Path::new(env!("CARGO_MANIFEST_DIR")).join("../worker/migrations")).unwrap();
        c.execute("INSERT INTO users (id, email, display_name, trust, created_at) VALUES (?1, 'a@x.org', 'N', 'admin', 1)", [ADMIN]).unwrap();
        c.execute("INSERT INTO sessions (id, family_id, user_id, refresh_hash, created_at, auth_at, expires_at) VALUES ('s', ?1, ?2, 'h', 1, 1, ?3)", rusqlite::params![FAMILY, ADMIN, NOW + 86_400_000]).unwrap();
        let mut cfg = AuthConfig::new(&"s".repeat(32), vec![]).unwrap();
        cfg.password_login = !off;
        let b = AuthBridge::new(c, Arc::new(cfg), Box::new(|| NOW));
        let mut h = HeaderMap::new();
        h.append(HeaderName::from_static("authorization"), HeaderValue::from_str(&format!("Bearer {}", access_token(&b.ctx(), ADMIN, FAMILY, "admin"))).unwrap());
        h.append(HeaderName::from_static("x-forwarded-for"), HeaderValue::from_static("203.0.113.5"));
        let (sudo, _) = issue_sudo(&b.keys, &Principal { user_id: ADMIN.into(), session_family: FAMILY.into(), trust: "admin".into() }, 0, NOW);
        let mut with_sudo = h.clone();
        with_sudo.append(HeaderName::from_static("x-sudo-token"), HeaderValue::from_str(&sudo).unwrap());
        if off {
            for write in [false, true] {
                let e = b.admin(&h, write).unwrap_err();
                assert_eq!((e.status, e.code.as_str()), (403, "sudo_required"), "write={write}");
                assert_eq!(b.admin(&with_sudo, write).unwrap(), ADMIN, "write={write}: no device cookie needed");
            }
        } else {
            let e = b.admin(&h, false).unwrap_err();
            assert_eq!((e.status, e.code.as_str()), (403, "known_device_required"), "unchanged while passwords are on");
            // On a known device the reads need nothing more; only the writes need the sudo token.
            let dev = crate::auth::guard::issue_device_token(&b.keys, ADMIN, 0, NOW, 3600).token;
            let mut known = h.clone();
            known.append(HeaderName::from_static("x-client"), HeaderValue::from_static("native"));
            known.append(HeaderName::from_static("x-device-token"), HeaderValue::from_str(&dev).unwrap());
            assert_eq!(b.admin(&known, false).unwrap(), ADMIN, "a read on a known device, as before");
            let e = b.admin(&known, true).unwrap_err();
            assert_eq!((e.status, e.code.as_str()), (403, "sudo_required"));
        }
    }
}
