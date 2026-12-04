//! A teacher's own settings that follow them to any computer: `GET` and `PUT /me/presets/{name}`.
//!
//! Each preset is one JSON object the app keeps locally (`mom/test-types.json`, `mom/labels.json`) and copies here so a second
//! computer can pick it up. It is kept privately, one blob per account and name (`me/<user id>/presets/<name>.json`), and is only
//! ever read back for the account that wrote it. The server never looks inside beyond the document's own `updated_at`: the
//! newest write wins, and a write older than the stored one is refused with the stored document (409 `stale_preset`).
use super::ctx::{PoolError, Res};
use crate::blobs::{BlobStore, valid_key};
use serde_json::{Map, Value, json};

/// The settings documents a teacher may keep here. Anything else is refused, so a name can never reach a path.
pub const NAMES: [&str; 2] = ["test-types", "labels"];
/// The most a document may weigh (its JSON text).
pub const MAX_BYTES: usize = 256 * 1024;

/// True for `/me/presets/<one of NAMES>`: these routes need an approved teacher but not a redeemed pool invite (they are the
/// teacher's own data, not the shared pool), and are not held back by the pool key check.
pub fn is_preset_path(path: &str) -> bool {
    path.strip_prefix("/me/presets/").is_some_and(|n| NAMES.contains(&n))
}

fn bad_name() -> PoolError {
    PoolError::new(400, "invalid_request").with("field", json!("name"))
}

/// The blob key of one account's preset, after the name has been checked against the allow-list.
pub fn key(user: &str, name: &str) -> Res<String> {
    if !NAMES.contains(&name) {
        return Err(bad_name().into());
    }
    let key = format!("me/{user}/presets/{name}.json");
    if !valid_key(&key) {
        return Err(PoolError::new(500, "server_error").into());
    }
    Ok(key)
}

/// A document's own stamp: unix milliseconds, a whole number.
pub fn stamp(doc: &Map<String, Value>) -> Option<u64> {
    doc.get("updated_at").and_then(Value::as_u64)
}

fn io(e: std::io::Error) -> PoolError {
    tracing::error!("presets: blob store: {e}");
    PoolError::new(500, "server_error")
}

/// `GET /me/presets/<name>`: the stored document, exactly as it was written. 404 `no_preset` when this account has none.
pub fn read(store: &BlobStore, user: &str, name: &str) -> Res<Vec<u8>> {
    match store.get(&key(user, name)?).map_err(io)? {
        Some(bytes) => Ok(bytes),
        None => Err(PoolError::new(404, "no_preset").with("message", json!("Nothing is saved for this yet.")).into()),
    }
}

/// `PUT /me/presets/<name>`: keeps `doc` unless the stored one carries a newer `updated_at`, which is a 409 `stale_preset` that
/// hands the stored document back as `preset`. An equal stamp is the same write again and is kept. The caller holds the pool's
/// database lock for the whole call, so two writes of one account cannot interleave. Returns the stamp kept.
pub fn write(store: &BlobStore, user: &str, name: &str, doc: &Map<String, Value>) -> Res<u64> {
    let key = key(user, name)?;
    let Some(new) = stamp(doc) else {
        return Err(PoolError::new(400, "invalid_request").with("field", json!("updated_at")).with("message", json!("The document needs an updated_at (whole milliseconds).")).into());
    };
    if let Some(old) = store.get(&key).map_err(io)?
        && let Ok(Value::Object(stored)) = serde_json::from_slice::<Value>(&old)
        && stamp(&stored).is_some_and(|s| s > new)
    {
        return Err(PoolError::new(409, "stale_preset").with("preset", Value::Object(stored)).into());
    }
    let bytes = serde_json::to_vec(doc).map_err(|_| PoolError::new(500, "server_error"))?;
    if bytes.len() > MAX_BYTES {
        return Err(PoolError::new(413, "body_too_large").with("limit", json!(MAX_BYTES)).into());
    }
    store.put(&key, &bytes).map_err(io)?;
    Ok(new)
}

#[cfg(test)]
#[path = "presets_tests.rs"]
mod tests;
