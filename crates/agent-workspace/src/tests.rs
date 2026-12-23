use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent_contracts::{AgentPreset, BANANA_SINGLETON_SESSION_ID};
use serde_json::{json, Value};

use crate::*;

#[derive(Default)]
struct FakeState {
    data: BTreeMap<String, Vec<u8>>,
    fail_get: Option<WorkspaceError>,
    fail_put: Option<WorkspaceError>,
    fail_list: Option<WorkspaceError>,
}

#[derive(Clone, Default)]
struct FakeStorage {
    inner: Arc<Mutex<FakeState>>,
}

impl FakeStorage {
    fn raw(&self, key: &str) -> Option<Vec<u8>> {
        self.inner.lock().unwrap().data.get(key).cloned()
    }

    fn set_raw(&self, key: &str, bytes: &[u8]) {
        self.inner
            .lock()
            .unwrap()
            .data
            .insert(key.to_string(), bytes.to_vec());
    }

    fn set_raw_json(&self, key: &str, value: &Value) {
        self.set_raw(key, &serde_json::to_vec(value).unwrap());
    }

    fn keys(&self) -> Vec<String> {
        self.inner.lock().unwrap().data.keys().cloned().collect()
    }

    fn fail_get(&self, error: Option<WorkspaceError>) {
        self.inner.lock().unwrap().fail_get = error;
    }

    fn fail_put(&self, error: Option<WorkspaceError>) {
        self.inner.lock().unwrap().fail_put = error;
    }

    fn fail_list(&self, error: Option<WorkspaceError>) {
        self.inner.lock().unwrap().fail_list = error;
    }
}

impl WorkspaceStorage for FakeStorage {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, WorkspaceError> {
        let inner = self.inner.lock().unwrap();
        if let Some(error) = inner.fail_get.clone() {
            return Err(error);
        }
        Ok(inner.data.get(key).cloned())
    }

    fn put(&self, key: &str, value: &[u8]) -> Result<(), WorkspaceError> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(error) = inner.fail_put.clone() {
            return Err(error);
        }
        inner.data.insert(key.to_string(), value.to_vec());
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, WorkspaceError> {
        let inner = self.inner.lock().unwrap();
        if let Some(error) = inner.fail_list.clone() {
            return Err(error);
        }
        let mut keys: Vec<String> = inner
            .data
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        keys.sort();
        Ok(keys)
    }
}

fn registry_with(storage: &FakeStorage) -> WorkspaceRegistry<FakeStorage> {
    WorkspaceRegistry::new(storage.clone())
}

fn expect_code<T: std::fmt::Debug>(result: Result<T, WorkspaceError>, expected: &str) {
    let error = result.expect_err("expected an error");
    assert_eq!(error.code(), expected, "unexpected error: {error}");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn constants_match_the_plugin_contract() {
    assert_eq!(WORKSPACE_PLUGIN_ID, "agent-workspace");
    assert_eq!(WORKSPACE_MOUNT_PATH, "/agent/workspace");
    assert_eq!(WORKSPACE_KEY_PREFIX, "workspace/v1/");
    assert_eq!(SESSION_KEY_PREFIX, "session/v1/");
    assert_eq!(MAX_SESSION_ID_BYTES, 256);
    assert_eq!(MAX_WORKSPACE_ID_BYTES, 128);
    assert_eq!(MAX_NAME_BYTES, 256);
    assert_eq!(MAX_PATH_BYTES, 4096);
    assert_eq!(RECORD_FORMAT_VERSION, 1);
    assert_eq!(BANANA_SINGLETON_SESSION_ID, "banana-singleton");
}

#[test]
fn error_codes_are_stable() {
    let cases = [
        (WorkspaceError::InvalidRequest("x".into()), "BAD_REQUEST"),
        (WorkspaceError::NotFound("x".into()), "NOT_FOUND"),
        (WorkspaceError::Conflict("x".into()), "CONFLICT"),
        (
            WorkspaceError::PresetNotAllowed("x".into()),
            "PRESET_NOT_ALLOWED",
        ),
        (
            WorkspaceError::ReservedSessionId("x".into()),
            "RESERVED_SESSION_ID",
        ),
        (WorkspaceError::CorruptState("x".into()), "STATE_CORRUPT"),
        (WorkspaceError::UnsupportedVersion(2), "STATE_VERSION"),
        (
            WorkspaceError::StorageUnavailable("x".into()),
            "STATE_UNAVAILABLE",
        ),
        (
            WorkspaceError::PermissionDenied("x".into()),
            "PERMISSION_DENIED",
        ),
        (WorkspaceError::Storage("x".into()), "STATE_ERROR"),
        (WorkspaceError::Encode("x".into()), "ENCODE"),
    ];
    for (error, expected) in cases {
        assert_eq!(error.code(), expected);
    }
}

#[test]
fn workspace_register_list_get_idempotent_and_conflict() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);

    let zeta = registry
        .register_workspace("zeta", "  Zeta Project  ", "  /tmp/zeta  ")
        .unwrap();
    assert_eq!(
        zeta,
        Workspace {
            id: "zeta".into(),
            name: "Zeta Project".into(),
            dir_path: "/tmp/zeta".into(),
        }
    );
    let alpha = registry
        .register_workspace("alpha-1", "Alpha", "relative/alpha")
        .unwrap();
    assert_eq!(alpha.id, "alpha-1");
    assert_eq!(alpha.dir_path, "relative/alpha");

    let listed = registry.list_workspaces().unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha-1", "zeta"]
    );
    assert_eq!(registry.get_workspace("zeta").unwrap(), zeta);
    expect_code(registry.get_workspace("missing"), "NOT_FOUND");

    // Identical registration (including trimmed-equal metadata) is idempotent.
    assert_eq!(
        registry
            .register_workspace("zeta", "Zeta Project", "/tmp/zeta")
            .unwrap(),
        zeta
    );
    assert_eq!(
        registry
            .register_workspace("zeta", "  Zeta Project ", " /tmp/zeta ")
            .unwrap(),
        zeta
    );
    // Conflicting metadata fails closed.
    expect_code(
        registry.register_workspace("zeta", "Other", "/tmp/zeta"),
        "CONFLICT",
    );
    expect_code(
        registry.register_workspace("zeta", "Zeta Project", "/tmp/other"),
        "CONFLICT",
    );
    assert_eq!(registry.get_workspace("zeta").unwrap(), zeta);
    assert_eq!(registry.list_workspaces().unwrap(), vec![alpha, zeta]);
}

#[test]
fn workspace_validation_rules() {
    for valid in ["a", "0", "Z9._-", &"a".repeat(MAX_WORKSPACE_ID_BYTES)] {
        assert!(
            validate_workspace_id(valid).is_ok(),
            "expected workspace id '{valid}' to be valid"
        );
    }
    let too_long = "a".repeat(MAX_WORKSPACE_ID_BYTES + 1);
    for invalid in [
        "",
        " abc",
        "abc ",
        " abc ",
        "-abc",
        ".abc",
        "_abc",
        "a/b",
        "a b",
        "a\tb",
        "abc\n",
        "é",
        too_long.as_str(),
    ] {
        expect_code(validate_workspace_id(invalid), "BAD_REQUEST");
    }

    for valid in ["Project", "  padded  ", &"n".repeat(MAX_NAME_BYTES)] {
        assert!(
            validate_workspace_name(valid).is_ok(),
            "expected name '{valid}' to be valid"
        );
    }
    let long_name = "n".repeat(MAX_NAME_BYTES + 1);
    for invalid in ["", "   ", "bad\nname", "bad\tname", long_name.as_str()] {
        expect_code(validate_workspace_name(invalid), "BAD_REQUEST");
    }

    for valid in [
        "/abs/path",
        "relative/path",
        "  spaced  ",
        &"p".repeat(MAX_PATH_BYTES),
    ] {
        assert!(
            validate_workspace_path(valid).is_ok(),
            "expected path '{valid}' to be valid"
        );
    }
    let long_path = "p".repeat(MAX_PATH_BYTES + 1);
    for invalid in ["", "   ", "bad\npath", "bad\tpath", long_path.as_str()] {
        expect_code(validate_workspace_path(invalid), "BAD_REQUEST");
    }

    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    expect_code(
        registry.register_workspace("", "Name", "/path"),
        "BAD_REQUEST",
    );
    expect_code(
        registry.register_workspace("bad id", "Name", "/path"),
        "BAD_REQUEST",
    );
    expect_code(
        registry.register_workspace("valid-id", "  ", "/path"),
        "BAD_REQUEST",
    );
    expect_code(
        registry.register_workspace("valid-id", "bad\nname", "/path"),
        "BAD_REQUEST",
    );
    expect_code(
        registry.register_workspace("valid-id", "Name", "  "),
        "BAD_REQUEST",
    );
    expect_code(
        registry.register_workspace("valid-id", "Name", "bad\tpath"),
        "BAD_REQUEST",
    );
    assert!(storage.keys().is_empty());
}

#[test]
fn session_validation_rules() {
    for valid in [
        "s",
        "session-1",
        "with space",
        &"s".repeat(MAX_SESSION_ID_BYTES),
    ] {
        assert!(
            validate_session_id(valid).is_ok(),
            "expected session id '{valid}' to be valid"
        );
    }
    let long_id = "s".repeat(MAX_SESSION_ID_BYTES + 1);
    for invalid in [
        "",
        "   ",
        " padded",
        "padded ",
        "bad\tid",
        "bad\nid",
        "bad\rid",
        long_id.as_str(),
    ] {
        expect_code(validate_session_id(invalid), "BAD_REQUEST");
    }
}

#[test]
fn normal_sessions_create_list_get_sort_conflict_and_validation() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    registry.register_workspace("ws1", "One", "/one").unwrap();
    registry.register_workspace("ws2", "Two", "/two").unwrap();

    let session_b = registry
        .create_session("ws1", "session-b", Some("B".into()), AgentPreset::Normal)
        .unwrap();
    assert_eq!(
        session_b,
        Session {
            id: "session-b".into(),
            workspace_id: Some("ws1".into()),
            preset: AgentPreset::Normal,
            name: Some("B".into()),
        }
    );
    let session_a = registry
        .create_session("ws1", "session-a", None, AgentPreset::Normal)
        .unwrap();
    assert_eq!(session_a.name, None);
    let session_c = registry
        .create_session("ws2", "session-c", Some("C".into()), AgentPreset::Normal)
        .unwrap();

    assert_eq!(registry.get_session("session-a").unwrap(), session_a);
    expect_code(registry.get_session("nope"), "NOT_FOUND");
    expect_code(registry.get_session(""), "BAD_REQUEST");

    let all = registry.list_sessions(None).unwrap();
    assert_eq!(
        all.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
        vec!["session-a", "session-b", "session-c"]
    );
    let ws1_sessions = registry.list_sessions(Some("ws1")).unwrap();
    assert_eq!(ws1_sessions, vec![session_a.clone(), session_b.clone()]);
    assert_eq!(
        registry.list_sessions(Some("ws2")).unwrap(),
        vec![session_c.clone()]
    );
    expect_code(registry.list_sessions(Some("missing")), "NOT_FOUND");
    expect_code(registry.list_sessions(Some("bad ws")), "BAD_REQUEST");

    // Session ids are globally unique across workspaces.
    expect_code(
        registry.create_session("ws2", "session-a", None, AgentPreset::Normal),
        "CONFLICT",
    );
    expect_code(
        registry.create_session(
            "ws1",
            "session-b",
            Some("Renamed".into()),
            AgentPreset::Normal,
        ),
        "CONFLICT",
    );
    expect_code(
        registry.create_session("ws-missing", "session-x", None, AgentPreset::Normal),
        "NOT_FOUND",
    );

    // Invalid session ids, names and workspace ids.
    expect_code(
        registry.create_session("ws1", "", None, AgentPreset::Normal),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session("ws1", " padded", None, AgentPreset::Normal),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session("ws1", "bad\tid", None, AgentPreset::Normal),
        "BAD_REQUEST",
    );
    let long_id = "s".repeat(MAX_SESSION_ID_BYTES + 1);
    expect_code(
        registry.create_session("ws1", &long_id, None, AgentPreset::Normal),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session("bad ws", "session-ok", None, AgentPreset::Normal),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session("ws1", "session-d", Some("".into()), AgentPreset::Normal),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session(
            "ws1",
            "session-d",
            Some(" padded".into()),
            AgentPreset::Normal,
        ),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session(
            "ws1",
            "session-d",
            Some("padded ".into()),
            AgentPreset::Normal,
        ),
        "BAD_REQUEST",
    );
    expect_code(
        registry.create_session(
            "ws1",
            "session-d",
            Some("bad\nname".into()),
            AgentPreset::Normal,
        ),
        "BAD_REQUEST",
    );
    let long_name = "n".repeat(MAX_NAME_BYTES + 1);
    expect_code(
        registry.create_session("ws1", "session-d", Some(long_name), AgentPreset::Normal),
        "BAD_REQUEST",
    );
    // Workspace existence is checked before the optional name.
    expect_code(
        registry.create_session(
            "ws-missing",
            "session-y",
            Some("".into()),
            AgentPreset::Normal,
        ),
        "NOT_FOUND",
    );
    assert!(registry.get_session("session-d").is_err());

    let boundary_name = "n".repeat(MAX_NAME_BYTES);
    assert_eq!(
        registry
            .create_session(
                "ws1",
                "session-d",
                Some(boundary_name.clone()),
                AgentPreset::Normal,
            )
            .unwrap()
            .name,
        Some(boundary_name)
    );

    // Stored records are versioned JSON with optional fields omitted.
    let named_record: Value =
        serde_json::from_slice(&storage.raw(&session_key("session-b")).unwrap()).unwrap();
    assert_eq!(named_record["format_version"], 1);
    assert_eq!(named_record["session"]["id"], "session-b");
    assert_eq!(named_record["session"]["workspace_id"], "ws1");
    assert_eq!(named_record["session"]["preset"], "normal");
    assert_eq!(named_record["session"]["name"], "B");
    let unnamed_record: Value =
        serde_json::from_slice(&storage.raw(&session_key("session-a")).unwrap()).unwrap();
    assert_eq!(unnamed_record["format_version"], 1);
    assert!(unnamed_record["session"].get("name").is_none());
    assert_eq!(unnamed_record["session"]["workspace_id"], "ws1");
}

#[test]
fn banana_preset_and_reserved_singleton_are_rejected_for_workspace_sessions() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    registry.register_workspace("ws1", "One", "/one").unwrap();

    expect_code(
        registry.create_session("ws1", "s-banana", None, AgentPreset::Banana),
        "PRESET_NOT_ALLOWED",
    );
    // Preset check runs before workspace/name validation.
    expect_code(
        registry.create_session(
            "missing",
            "s-banana-2",
            Some("".into()),
            AgentPreset::Banana,
        ),
        "PRESET_NOT_ALLOWED",
    );
    // Reserved singleton id is rejected before the preset check.
    expect_code(
        registry.create_session(
            "ws1",
            BANANA_SINGLETON_SESSION_ID,
            None,
            AgentPreset::Normal,
        ),
        "RESERVED_SESSION_ID",
    );
    expect_code(
        registry.create_session(
            "ws1",
            BANANA_SINGLETON_SESSION_ID,
            None,
            AgentPreset::Banana,
        ),
        "RESERVED_SESSION_ID",
    );
    // Session id validation runs first.
    expect_code(
        registry.create_session("ws1", "", None, AgentPreset::Banana),
        "BAD_REQUEST",
    );
    assert!(storage
        .keys()
        .iter()
        .all(|key| !key.starts_with(SESSION_KEY_PREFIX)));
    assert!(registry.list_sessions(None).unwrap().is_empty());
}

#[test]
fn singleton_registration_and_isolation() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    expect_code(registry.get_singleton(), "NOT_FOUND");

    let singleton = registry.register_singleton().unwrap();
    assert_eq!(
        singleton,
        Session {
            id: BANANA_SINGLETON_SESSION_ID.into(),
            workspace_id: None,
            preset: AgentPreset::Banana,
            name: None,
        }
    );
    // Idempotent.
    assert_eq!(registry.register_singleton().unwrap(), singleton);
    assert_eq!(registry.get_singleton().unwrap(), singleton);
    assert_eq!(registry.register_singleton().unwrap(), singleton);

    let expected_key = format!("session/v1/{}", hex(BANANA_SINGLETON_SESSION_ID.as_bytes()));
    assert_eq!(session_key(BANANA_SINGLETON_SESSION_ID), expected_key);
    let raw: Value = serde_json::from_slice(&storage.raw(&expected_key).unwrap()).unwrap();
    assert_eq!(raw["format_version"], 1);
    assert_eq!(raw["session"]["id"], "banana-singleton");
    assert_eq!(raw["session"]["preset"], "banana");
    assert!(raw["session"].get("workspace_id").is_none());
    assert!(raw["session"].get("name").is_none());

    registry.register_workspace("ws1", "One", "/one").unwrap();
    let normal = registry
        .create_session("ws1", "normal-1", None, AgentPreset::Normal)
        .unwrap();
    let workspace_sessions = registry.list_sessions(Some("ws1")).unwrap();
    assert_eq!(workspace_sessions, vec![normal.clone()]);
    assert!(workspace_sessions
        .iter()
        .all(|session| session.id != BANANA_SINGLETON_SESSION_ID));
    assert_eq!(
        registry.list_sessions(None).unwrap(),
        vec![singleton.clone(), normal.clone()]
    );
    assert_eq!(
        registry.get_session(BANANA_SINGLETON_SESSION_ID).unwrap(),
        singleton
    );
    assert_eq!(
        registry.get_singleton().unwrap(),
        singleton,
        "normal sessions must not affect the singleton"
    );
}

#[test]
fn singleton_existing_conflicting_records_are_rejected() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    let key = session_key(BANANA_SINGLETON_SESSION_ID);

    // Wrong workspace binding with banana preset: record validation fails.
    storage.set_raw_json(
        &key,
        &json!({
            "format_version": 1,
            "session": {
                "id": BANANA_SINGLETON_SESSION_ID,
                "workspace_id": "ws1",
                "preset": "banana"
            }
        }),
    );
    expect_code(registry.register_singleton(), "STATE_CORRUPT");
    expect_code(registry.get_singleton(), "STATE_CORRUPT");

    // Wrong preset (normal) for the singleton id.
    storage.set_raw_json(
        &key,
        &json!({
            "format_version": 1,
            "session": {
                "id": BANANA_SINGLETON_SESSION_ID,
                "preset": "normal"
            }
        }),
    );
    expect_code(registry.register_singleton(), "STATE_CORRUPT");
    expect_code(registry.get_singleton(), "STATE_CORRUPT");

    // Wrong record id stored under the singleton key.
    storage.set_raw_json(
        &key,
        &json!({
            "format_version": 1,
            "session": {
                "id": "other-session",
                "workspace_id": "ws1",
                "preset": "normal"
            }
        }),
    );
    expect_code(registry.register_singleton(), "STATE_CORRUPT");
    expect_code(registry.get_singleton(), "STATE_CORRUPT");

    // Otherwise structurally valid singleton with a name is not the fixed session.
    storage.set_raw_json(
        &key,
        &json!({
            "format_version": 1,
            "session": {
                "id": BANANA_SINGLETON_SESSION_ID,
                "preset": "banana",
                "name": "Named"
            }
        }),
    );
    expect_code(registry.register_singleton(), "CONFLICT");
    expect_code(registry.get_singleton(), "STATE_CORRUPT");
}

#[test]
fn registry_reload_restores_workspaces_sessions_and_singleton() {
    let storage = FakeStorage::default();
    {
        let registry = registry_with(&storage);
        registry.register_workspace("ws1", "One", "/one").unwrap();
        registry.register_workspace("ws2", "Two", "/two").unwrap();
        registry
            .create_session("ws1", "s1", Some("First".into()), AgentPreset::Normal)
            .unwrap();
        registry
            .create_session("ws2", "s2", None, AgentPreset::Normal)
            .unwrap();
        registry.register_singleton().unwrap();
    }

    // A fresh registry over the same persisted storage simulates a reload.
    let reloaded = registry_with(&storage);
    assert_eq!(
        reloaded
            .list_workspaces()
            .unwrap()
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ws1", "ws2"]
    );
    assert_eq!(reloaded.get_workspace("ws1").unwrap().name, "One");
    assert_eq!(
        reloaded.get_session("s1").unwrap().name.as_deref(),
        Some("First")
    );
    assert_eq!(reloaded.get_session("s2").unwrap().name, None);
    assert_eq!(
        reloaded
            .list_sessions(Some("ws1"))
            .unwrap()
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s1"]
    );
    assert_eq!(reloaded.list_sessions(None).unwrap().len(), 3);
    assert_eq!(
        reloaded.get_singleton().unwrap(),
        Session {
            id: BANANA_SINGLETON_SESSION_ID.into(),
            workspace_id: None,
            preset: AgentPreset::Banana,
            name: None,
        }
    );
    // Idempotent registrations still succeed after reload.
    assert_eq!(
        reloaded
            .register_workspace("ws1", "One", "/one")
            .unwrap()
            .id,
        "ws1"
    );
    assert_eq!(
        reloaded.register_singleton().unwrap().id,
        BANANA_SINGLETON_SESSION_ID
    );
    reloaded
        .create_session("ws2", "s3", None, AgentPreset::Normal)
        .unwrap();
    assert_eq!(reloaded.list_sessions(Some("ws2")).unwrap().len(), 2);
}

#[test]
fn corrupt_and_unsupported_records_are_rejected() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    registry.register_workspace("ws1", "One", "/one").unwrap();
    registry
        .create_session("ws1", "s1", None, AgentPreset::Normal)
        .unwrap();
    let ws_key = workspace_key("ws1");
    let session_storage_key = session_key("s1");

    // Invalid JSON.
    storage.set_raw(&ws_key, b"{not json");
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");
    expect_code(registry.list_workspaces(), "STATE_CORRUPT");

    // Unsupported format version (including unknown future fields).
    storage.set_raw_json(
        &ws_key,
        &json!({
            "format_version": 2,
            "workspace": {"id": "ws1", "name": "One", "dir_path": "/one"}
        }),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_VERSION");
    expect_code(registry.list_workspaces(), "STATE_VERSION");
    storage.set_raw_json(&ws_key, &json!({"format_version": 2, "future": true}));
    expect_code(registry.get_workspace("ws1"), "STATE_VERSION");

    // Missing version field.
    storage.set_raw_json(
        &ws_key,
        &json!({"workspace": {"id": "ws1", "name": "One", "dir_path": "/one"}}),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");

    // Unknown outer and inner fields.
    storage.set_raw_json(
        &ws_key,
        &json!({
            "format_version": 1,
            "workspace": {"id": "ws1", "name": "One", "dir_path": "/one"},
            "extra": 1
        }),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");
    storage.set_raw_json(
        &ws_key,
        &json!({
            "format_version": 1,
            "workspace": {"id": "ws1", "name": "One", "dir_path": "/one", "extra": 1}
        }),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");

    // Record id mismatch.
    storage.set_raw_json(
        &ws_key,
        &json!({
            "format_version": 1,
            "workspace": {"id": "ws2", "name": "One", "dir_path": "/one"}
        }),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");

    // Invalid workspace fields.
    storage.set_raw_json(
        &ws_key,
        &json!({
            "format_version": 1,
            "workspace": {"id": "ws1", "name": "  ", "dir_path": "/one"}
        }),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");
    storage.set_raw_json(
        &ws_key,
        &json!({
            "format_version": 1,
            "workspace": {"id": "ws1", "name": "One", "dir_path": "bad\npath"}
        }),
    );
    expect_code(registry.get_workspace("ws1"), "STATE_CORRUPT");

    // Corrupt workspace record also fails session creation.
    expect_code(
        registry.create_session("ws1", "s-new", None, AgentPreset::Normal),
        "STATE_CORRUPT",
    );

    // Invalid JSON session record.
    storage.set_raw(&session_storage_key, b"[]");
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");
    expect_code(registry.list_sessions(None), "STATE_CORRUPT");
    expect_code(registry.list_sessions(Some("ws1")), "STATE_CORRUPT");

    // Unsupported session version.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 2,
            "session": {"id": "s1", "workspace_id": "ws1", "preset": "normal"}
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_VERSION");

    // Missing fields and unknown fields.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {"id": "s1", "workspace_id": "ws1"}
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {"id": "s1", "workspace_id": "ws1", "preset": "normal"},
            "extra": 1
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");

    // Session record id mismatch.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {"id": "s2", "workspace_id": "ws1", "preset": "normal"}
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");

    // Normal session with banana preset.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {"id": "s1", "workspace_id": "ws1", "preset": "banana"}
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");

    // Normal session without workspace binding.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {"id": "s1", "preset": "normal"}
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");
    // Normal session with invalid workspace id.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {"id": "s1", "workspace_id": "bad ws", "preset": "normal"}
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");

    // Invalid session name stored in a session record.
    storage.set_raw_json(
        &session_storage_key,
        &json!({
            "format_version": 1,
            "session": {
                "id": "s1",
                "workspace_id": "ws1",
                "preset": "normal",
                "name": " padded"
            }
        }),
    );
    expect_code(registry.get_session("s1"), "STATE_CORRUPT");
}

#[test]
fn unknown_and_undecodable_keys_are_skipped_consistently() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    registry.register_workspace("ws1", "One", "/one").unwrap();
    registry
        .create_session("ws1", "s1", None, AgentPreset::Normal)
        .unwrap();
    registry.register_singleton().unwrap();

    // Malformed workspace keys under the prefix.
    storage.set_raw("workspace/v1/", b"x");
    storage.set_raw("workspace/v1/zz", b"x");
    storage.set_raw("workspace/v1/abc", b"x");
    storage.set_raw("workspace/v1/2d", b"x"); // decodes to "-", invalid workspace id
    storage.set_raw("workspace/v1/40", b"x"); // decodes to " ", invalid workspace id
    storage.set_raw("workspace/v1/ff", b"x"); // invalid UTF-8
                                              // Valid-looking key with no record is skipped.
    storage.set_raw_json(
        "other/namespace/workspace/v1/00",
        &json!({"format_version": 1}),
    );
    // Malformed session keys under the prefix.
    storage.set_raw("session/v1/", b"x");
    storage.set_raw("session/v1/zz", b"x");
    storage.set_raw("session/v1/abc", b"x");
    storage.set_raw("session/v1/ff", b"x"); // invalid UTF-8
    storage.set_raw("session/v1/00", b"x"); // NUL control char is invalid

    let workspaces = registry.list_workspaces().unwrap();
    assert_eq!(
        workspaces
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ws1"]
    );
    let sessions = registry.list_sessions(None).unwrap();
    assert_eq!(
        sessions
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["banana-singleton", "s1"]
    );
    assert_eq!(registry.list_sessions(Some("ws1")).unwrap().len(), 1);

    for key in storage.keys() {
        if key.starts_with(WORKSPACE_KEY_PREFIX) {
            if let Some(id) = decode_workspace_key(&key) {
                assert!(validate_workspace_id(&id).is_ok());
            }
        }
        if key.starts_with(SESSION_KEY_PREFIX) {
            if let Some(id) = decode_session_key(&key) {
                assert!(validate_session_id(&id).is_ok());
            }
        }
    }
    assert_eq!(decode_workspace_key("workspace/v1/zz"), None);
    assert_eq!(decode_session_key("session/v1/zz"), None);
    assert_eq!(
        decode_workspace_key(&workspace_key("ws1")).as_deref(),
        Some("ws1")
    );
    assert_eq!(
        decode_session_key(&session_key("s1")).as_deref(),
        Some("s1")
    );
}

#[test]
fn storage_error_and_permission_mappings_propagate() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    registry.register_workspace("ws1", "One", "/one").unwrap();
    registry
        .create_session("ws1", "s1", None, AgentPreset::Normal)
        .unwrap();

    storage.fail_get(Some(WorkspaceError::StorageUnavailable("down".into())));
    expect_code(registry.get_workspace("ws1"), "STATE_UNAVAILABLE");
    expect_code(registry.get_session("s1"), "STATE_UNAVAILABLE");
    expect_code(registry.register_singleton(), "STATE_UNAVAILABLE");
    expect_code(registry.list_workspaces(), "STATE_UNAVAILABLE");
    expect_code(registry.list_sessions(None), "STATE_UNAVAILABLE");
    storage.fail_get(Some(WorkspaceError::PermissionDenied("denied".into())));
    expect_code(registry.get_workspace("ws1"), "PERMISSION_DENIED");
    storage.fail_get(Some(WorkspaceError::Storage("io".into())));
    expect_code(registry.get_workspace("ws1"), "STATE_ERROR");
    storage.fail_get(None);

    storage.fail_list(Some(WorkspaceError::StorageUnavailable("list down".into())));
    expect_code(registry.list_workspaces(), "STATE_UNAVAILABLE");
    expect_code(registry.list_sessions(None), "STATE_UNAVAILABLE");
    storage.fail_list(Some(WorkspaceError::PermissionDenied("list denied".into())));
    expect_code(registry.list_workspaces(), "PERMISSION_DENIED");
    storage.fail_list(None);

    storage.fail_put(Some(WorkspaceError::PermissionDenied("denied".into())));
    expect_code(
        registry.register_workspace("ws2", "Two", "/two"),
        "PERMISSION_DENIED",
    );
    expect_code(registry.register_singleton(), "PERMISSION_DENIED");
    storage.fail_put(Some(WorkspaceError::StorageUnavailable("down".into())));
    expect_code(
        registry.register_workspace("ws2", "Two", "/two"),
        "STATE_UNAVAILABLE",
    );
    storage.fail_put(Some(WorkspaceError::Storage("io".into())));
    expect_code(
        registry.register_workspace("ws2", "Two", "/two"),
        "STATE_ERROR",
    );
    storage.fail_put(None);

    storage.fail_put(Some(WorkspaceError::Storage("write failed".into())));
    expect_code(
        registry.create_session("ws1", "s2", None, AgentPreset::Normal),
        "STATE_ERROR",
    );
    assert!(storage.raw(&session_key("s2")).is_none());
}

#[test]
fn writes_only_use_versioned_prefixed_hex_keys() {
    let storage = FakeStorage::default();
    let registry = registry_with(&storage);
    registry.register_workspace("ws-1", "One", "/one").unwrap();
    registry
        .create_session(
            "ws-1",
            "session-1",
            Some("Named".into()),
            AgentPreset::Normal,
        )
        .unwrap();
    registry.register_singleton().unwrap();

    let workspace_storage_key = workspace_key("ws-1");
    assert_eq!(
        workspace_storage_key,
        format!("workspace/v1/{}", hex(b"ws-1"))
    );
    assert_eq!(workspace_storage_key, "workspace/v1/77732d31");
    let session_storage_key = session_key("session-1");
    assert_eq!(
        session_storage_key,
        format!("session/v1/{}", hex(b"session-1"))
    );
    assert_eq!(
        session_key(BANANA_SINGLETON_SESSION_ID),
        format!("session/v1/{}", hex(BANANA_SINGLETON_SESSION_ID.as_bytes()))
    );

    let keys = storage.keys();
    assert_eq!(keys.len(), 3);
    for key in &keys {
        assert!(
            key.starts_with(WORKSPACE_KEY_PREFIX) || key.starts_with(SESSION_KEY_PREFIX),
            "unexpected storage key '{key}'"
        );
        let suffix = key
            .strip_prefix(WORKSPACE_KEY_PREFIX)
            .or_else(|| key.strip_prefix(SESSION_KEY_PREFIX))
            .unwrap();
        assert!(suffix.len() % 2 == 0);
        assert!(suffix
            .chars()
            .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch)));
        let decoded = decode_workspace_key(key).or_else(|| decode_session_key(key));
        assert!(decoded.is_some(), "key '{key}' must decode to an id");
        let record: Value = serde_json::from_slice(&storage.raw(key).unwrap()).unwrap();
        assert_eq!(record["format_version"], 1);
        assert!(record.get("workspace").is_some() || record.get("session").is_some());
    }
}

#[test]
fn concurrent_duplicate_session_creation_is_serialized() {
    let storage = FakeStorage::default();
    let registry = Arc::new(registry_with(&storage));
    registry.register_workspace("ws1", "One", "/one").unwrap();

    let first = Arc::clone(&registry);
    let second = Arc::clone(&registry);
    let handle_a = std::thread::spawn(move || {
        first.create_session("ws1", "shared-session", None, AgentPreset::Normal)
    });
    let handle_b = std::thread::spawn(move || {
        second.create_session("ws1", "shared-session", None, AgentPreset::Normal)
    });
    let result_a = handle_a.join().unwrap();
    let result_b = handle_b.join().unwrap();

    let successes = [&result_a, &result_b]
        .iter()
        .filter(|result| result.is_ok())
        .count();
    let conflicts = [&result_a, &result_b]
        .iter()
        .filter(|result| matches!(result, Err(WorkspaceError::Conflict(_))))
        .count();
    assert_eq!(successes, 1);
    assert_eq!(conflicts, 1);
    assert_eq!(registry.list_sessions(Some("ws1")).unwrap().len(), 1);
}
