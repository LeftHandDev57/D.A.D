//! Tests for `presets.rs`: the allow-list, the private keys, last-writer-wins and the size cap, without HTTP.
use super::*;
use super::super::ctx::Fail;
use serde_json::json;

trait Pooled {
    fn pool(&self) -> Option<&PoolError>;
}
impl Pooled for Fail {
    fn pool(&self) -> Option<&PoolError> {
        match self {
            Fail::Pool(e) => Some(e),
            Fail::Db(_) => None,
        }
    }
}

fn store() -> (tempfile::TempDir, BlobStore) {
    let d = tempfile::tempdir().unwrap();
    let s = BlobStore::new(d.path()).unwrap();
    (d, s)
}
fn doc(at: u64, extra: Value) -> Map<String, Value> {
    let mut m = match extra {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    m.insert("updated_at".into(), json!(at));
    m
}

#[test]
fn only_the_listed_names_make_a_key_and_it_belongs_to_one_account() {
    assert_eq!(key("u1", "test-types").unwrap(), "me/u1/presets/test-types.json");
    assert_ne!(key("u1", "labels").unwrap(), key("u2", "labels").unwrap());
    for bad in ["", "../x", "test-types/../labels", "a/b", "TEST-TYPES", "test-types.json", "..", "/etc/passwd"] {
        assert_eq!(key("u1", bad).unwrap_err().pool().map(|e| (e.status, e.code.clone())), Some((400, "invalid_request".into())), "{bad:?}");
    }
    assert!(is_preset_path("/me/presets/labels") && is_preset_path("/me/presets/test-types"));
    assert!(!is_preset_path("/me/presets/other") && !is_preset_path("/me/presets/") && !is_preset_path("/me/presets/labels/x") && !is_preset_path("/me/export"));
}

#[test]
fn a_newer_write_replaces_an_older_one_and_an_older_write_is_refused_with_the_stored_document() {
    let (_d, s) = store();
    assert_eq!(read(&s, "u", "labels").unwrap_err().pool().map(|e| (e.status, e.code.clone())), Some((404, "no_preset".into())));
    assert_eq!(write(&s, "u", "labels", &doc(100, json!({ "labels": ["a"] }))).unwrap(), 100);
    assert_eq!(write(&s, "u", "labels", &doc(100, json!({ "labels": ["a", "b"] }))).unwrap(), 100, "the same stamp is the same write again");
    assert_eq!(write(&s, "u", "labels", &doc(200, json!({ "labels": ["c"] }))).unwrap(), 200);
    let stale = write(&s, "u", "labels", &doc(150, json!({ "labels": ["old"] }))).unwrap_err();
    let e = stale.pool().unwrap();
    assert_eq!((e.status, e.code.as_str()), (409, "stale_preset"));
    assert_eq!(e.extra["preset"]["labels"], json!(["c"]));
    let stored: Value = serde_json::from_slice(&read(&s, "u", "labels").unwrap()).unwrap();
    assert_eq!(stored["updated_at"], json!(200));
}

#[test]
fn a_document_without_a_whole_number_stamp_is_refused() {
    let (_d, s) = store();
    for bad in [json!({}), json!({ "updated_at": "5" }), json!({ "updated_at": -1 }), json!({ "updated_at": 1.5 })] {
        let Value::Object(m) = bad else { unreachable!() };
        let e = write(&s, "u", "labels", &m).unwrap_err();
        assert_eq!(e.pool().map(|e| e.status), Some(400));
    }
}

#[test]
fn one_account_never_reads_another_accounts_document() {
    let (_d, s) = store();
    write(&s, "alice", "test-types", &doc(5, json!({ "types": [] }))).unwrap();
    assert!(read(&s, "bob", "test-types").is_err());
    assert!(read(&s, "alice", "test-types").is_ok());
}

#[test]
fn a_document_over_the_cap_is_refused_and_nothing_is_kept() {
    let (_d, s) = store();
    let big = doc(1, json!({ "pad": "x".repeat(MAX_BYTES) }));
    assert_eq!(write(&s, "u", "labels", &big).unwrap_err().pool().map(|e| e.status), Some(413));
    assert!(read(&s, "u", "labels").is_err());
}
