use std::sync::{Mutex, MutexGuard};

use agent_contracts::{AgentPreset, BANANA_SINGLETON_SESSION_ID};
use serde::Deserialize;

use crate::error::WorkspaceError;
use crate::types::{
    decode_session_key, decode_workspace_key, session_key, workspace_key, Session, Workspace,
    WorkspaceStorage, RECORD_FORMAT_VERSION, SESSION_KEY_PREFIX, WORKSPACE_KEY_PREFIX,
};
use crate::validation::{
    validate_session_id, validate_session_name, validate_workspace_id, validate_workspace_name,
    validate_workspace_path,
};

#[derive(Deserialize)]
struct VersionHeader {
    format_version: u32,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceRecord {
    format_version: u32,
    workspace: Workspace,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct SessionRecord {
    format_version: u32,
    session: Session,
}

/// Persistent registry for project workspaces and their sessions.
///
/// Every registry operation that touches storage runs under a single mutex so
/// read-modify-write cycles within one plugin instance are serialized.
pub struct WorkspaceRegistry<S: WorkspaceStorage> {
    storage: S,
    lock: Mutex<()>,
}

impl<S: WorkspaceStorage> WorkspaceRegistry<S> {
    pub fn new(storage: S) -> Self {
        Self {
            storage,
            lock: Mutex::new(()),
        }
    }

    pub fn storage(&self) -> &S {
        &self.storage
    }

    fn lock(&self) -> Result<MutexGuard<'_, ()>, WorkspaceError> {
        self.lock
            .lock()
            .map_err(|_| WorkspaceError::Storage("workspace state lock poisoned".into()))
    }

    /// Register a project workspace. Registering identical metadata again is
    /// idempotent; conflicting metadata fails with `CONFLICT`.
    pub fn register_workspace(
        &self,
        id: &str,
        name: &str,
        dir_path: &str,
    ) -> Result<Workspace, WorkspaceError> {
        validate_workspace_id(id)?;
        validate_workspace_name(name)?;
        validate_workspace_path(dir_path)?;
        let workspace = Workspace {
            id: id.to_string(),
            name: name.trim().to_string(),
            dir_path: dir_path.trim().to_string(),
        };
        let key = workspace_key(id);
        let _guard = self.lock()?;
        if let Some(bytes) = self.storage.get(&key)? {
            let existing = decode_workspace_record(&key, &bytes)?;
            if existing == workspace {
                return Ok(existing);
            }
            return Err(WorkspaceError::Conflict(format!(
                "workspace '{id}' already exists with different metadata"
            )));
        }
        let bytes = encode_workspace_record(&workspace)?;
        self.storage.put(&key, &bytes)?;
        Ok(workspace)
    }

    /// List all registered workspaces sorted by id.
    pub fn list_workspaces(&self) -> Result<Vec<Workspace>, WorkspaceError> {
        let _guard = self.lock()?;
        let keys = self.storage.list(WORKSPACE_KEY_PREFIX)?;
        let mut workspaces = Vec::new();
        for key in keys {
            if decode_workspace_key(&key).is_none() {
                continue;
            }
            let Some(bytes) = self.storage.get(&key)? else {
                continue;
            };
            workspaces.push(decode_workspace_record(&key, &bytes)?);
        }
        workspaces.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(workspaces)
    }

    /// Look up one workspace by id.
    pub fn get_workspace(&self, id: &str) -> Result<Workspace, WorkspaceError> {
        validate_workspace_id(id)?;
        let key = workspace_key(id);
        let _guard = self.lock()?;
        let Some(bytes) = self.storage.get(&key)? else {
            return Err(WorkspaceError::NotFound(format!(
                "workspace '{id}' not found"
            )));
        };
        decode_workspace_record(&key, &bytes)
    }

    /// Create a normal session bound to an existing workspace.
    pub fn create_session(
        &self,
        workspace_id: &str,
        session_id: &str,
        name: Option<String>,
        preset: AgentPreset,
    ) -> Result<Session, WorkspaceError> {
        validate_session_id(session_id)?;
        if session_id == BANANA_SINGLETON_SESSION_ID {
            return Err(WorkspaceError::ReservedSessionId(format!(
                "session id '{BANANA_SINGLETON_SESSION_ID}' is reserved for the desktop banana singleton"
            )));
        }
        if preset != AgentPreset::Normal {
            return Err(WorkspaceError::PresetNotAllowed(format!(
                "preset '{}' is not allowed for workspace sessions",
                preset.as_str()
            )));
        }
        validate_workspace_id(workspace_id)?;
        let _guard = self.lock()?;
        let workspace_storage_key = workspace_key(workspace_id);
        let Some(workspace_bytes) = self.storage.get(&workspace_storage_key)? else {
            return Err(WorkspaceError::NotFound(format!(
                "workspace '{workspace_id}' not found"
            )));
        };
        let _workspace = decode_workspace_record(&workspace_storage_key, &workspace_bytes)?;
        if let Some(name) = &name {
            validate_session_name(name)?;
        }
        let key = session_key(session_id);
        if self.storage.get(&key)?.is_some() {
            return Err(WorkspaceError::Conflict(format!(
                "session '{session_id}' already exists"
            )));
        }
        let session = Session {
            id: session_id.to_string(),
            workspace_id: Some(workspace_id.to_string()),
            preset: AgentPreset::Normal,
            name,
        };
        let bytes = encode_session_record(&session)?;
        self.storage.put(&key, &bytes)?;
        Ok(session)
    }

    /// List sessions sorted by id.
    ///
    /// With a workspace id, the workspace must exist and only its normal
    /// sessions are returned (the singleton is never part of a workspace).
    /// With `None`, every registered session is returned.
    pub fn list_sessions(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<Vec<Session>, WorkspaceError> {
        if let Some(workspace_id) = workspace_id {
            validate_workspace_id(workspace_id)?;
        }
        let _guard = self.lock()?;
        if let Some(workspace_id) = workspace_id {
            let key = workspace_key(workspace_id);
            let Some(bytes) = self.storage.get(&key)? else {
                return Err(WorkspaceError::NotFound(format!(
                    "workspace '{workspace_id}' not found"
                )));
            };
            let _workspace = decode_workspace_record(&key, &bytes)?;
        }
        let keys = self.storage.list(SESSION_KEY_PREFIX)?;
        let mut sessions = Vec::new();
        for key in keys {
            if decode_session_key(&key).is_none() {
                continue;
            }
            let Some(bytes) = self.storage.get(&key)? else {
                continue;
            };
            let session = decode_session_record(&key, &bytes)?;
            if let Some(workspace_id) = workspace_id {
                if session.workspace_id.as_deref() != Some(workspace_id) {
                    continue;
                }
            }
            sessions.push(session);
        }
        sessions.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(sessions)
    }

    /// Look up one session by id.
    pub fn get_session(&self, session_id: &str) -> Result<Session, WorkspaceError> {
        validate_session_id(session_id)?;
        let key = session_key(session_id);
        let _guard = self.lock()?;
        let Some(bytes) = self.storage.get(&key)? else {
            return Err(WorkspaceError::NotFound(format!(
                "session '{session_id}' not found"
            )));
        };
        decode_session_record(&key, &bytes)
    }

    /// Register the fixed desktop banana singleton session. Idempotent.
    pub fn register_singleton(&self) -> Result<Session, WorkspaceError> {
        let canonical = canonical_singleton();
        let key = session_key(BANANA_SINGLETON_SESSION_ID);
        let _guard = self.lock()?;
        if let Some(bytes) = self.storage.get(&key)? {
            let existing = decode_session_record(&key, &bytes)?;
            if existing != canonical {
                return Err(WorkspaceError::Conflict(
                    "existing banana-singleton record differs from the fixed singleton session"
                        .into(),
                ));
            }
            return Ok(existing);
        }
        let bytes = encode_session_record(&canonical)?;
        self.storage.put(&key, &bytes)?;
        Ok(canonical)
    }

    /// Read the fixed desktop banana singleton session.
    pub fn get_singleton(&self) -> Result<Session, WorkspaceError> {
        let key = session_key(BANANA_SINGLETON_SESSION_ID);
        let _guard = self.lock()?;
        let Some(bytes) = self.storage.get(&key)? else {
            return Err(WorkspaceError::NotFound(
                "banana-singleton session is not registered".into(),
            ));
        };
        let session = decode_session_record(&key, &bytes)?;
        if session != canonical_singleton() {
            return Err(WorkspaceError::CorruptState(
                "stored banana-singleton session does not match the fixed singleton".into(),
            ));
        }
        Ok(session)
    }
}

fn canonical_singleton() -> Session {
    Session {
        id: BANANA_SINGLETON_SESSION_ID.to_string(),
        workspace_id: None,
        preset: AgentPreset::Banana,
        name: None,
    }
}

fn encode_workspace_record(workspace: &Workspace) -> Result<Vec<u8>, WorkspaceError> {
    serde_json::to_vec(&WorkspaceRecord {
        format_version: RECORD_FORMAT_VERSION,
        workspace: workspace.clone(),
    })
    .map_err(|error| WorkspaceError::Encode(error.to_string()))
}

fn encode_session_record(session: &Session) -> Result<Vec<u8>, WorkspaceError> {
    serde_json::to_vec(&SessionRecord {
        format_version: RECORD_FORMAT_VERSION,
        session: session.clone(),
    })
    .map_err(|error| WorkspaceError::Encode(error.to_string()))
}

fn ensure_supported_version(bytes: &[u8]) -> Result<(), WorkspaceError> {
    let header: VersionHeader = serde_json::from_slice(bytes)
        .map_err(|error| WorkspaceError::CorruptState(format!("invalid record JSON: {error}")))?;
    if header.format_version != RECORD_FORMAT_VERSION {
        return Err(WorkspaceError::UnsupportedVersion(header.format_version));
    }
    Ok(())
}

fn decode_workspace_record(key: &str, bytes: &[u8]) -> Result<Workspace, WorkspaceError> {
    let expected_id = decode_workspace_key(key).ok_or_else(|| {
        WorkspaceError::CorruptState(format!("invalid workspace storage key '{key}'"))
    })?;
    ensure_supported_version(bytes)?;
    let record: WorkspaceRecord = serde_json::from_slice(bytes).map_err(|error| {
        WorkspaceError::CorruptState(format!("invalid workspace record: {error}"))
    })?;
    let workspace = record.workspace;
    if workspace.id != expected_id {
        return Err(WorkspaceError::CorruptState(format!(
            "workspace record id '{}' does not match key id '{expected_id}'",
            workspace.id
        )));
    }
    validate_workspace_id(&workspace.id).map_err(|error| {
        WorkspaceError::CorruptState(format!("invalid workspace record id: {error}"))
    })?;
    validate_workspace_name(&workspace.name).map_err(|error| {
        WorkspaceError::CorruptState(format!("invalid workspace record name: {error}"))
    })?;
    validate_workspace_path(&workspace.dir_path).map_err(|error| {
        WorkspaceError::CorruptState(format!("invalid workspace record dir_path: {error}"))
    })?;
    Ok(workspace)
}

fn decode_session_record(key: &str, bytes: &[u8]) -> Result<Session, WorkspaceError> {
    let expected_id = decode_session_key(key).ok_or_else(|| {
        WorkspaceError::CorruptState(format!("invalid session storage key '{key}'"))
    })?;
    ensure_supported_version(bytes)?;
    let record: SessionRecord = serde_json::from_slice(bytes).map_err(|error| {
        WorkspaceError::CorruptState(format!("invalid session record: {error}"))
    })?;
    let session = record.session;
    validate_session_id(&session.id).map_err(|error| {
        WorkspaceError::CorruptState(format!("invalid session record id: {error}"))
    })?;
    if session.id != expected_id {
        return Err(WorkspaceError::CorruptState(format!(
            "session record id '{}' does not match key id '{expected_id}'",
            session.id
        )));
    }
    if let Some(name) = &session.name {
        validate_session_name(name).map_err(|error| {
            WorkspaceError::CorruptState(format!("invalid session record name: {error}"))
        })?;
    }
    if session.id == BANANA_SINGLETON_SESSION_ID {
        if session.workspace_id.is_some() || session.preset != AgentPreset::Banana {
            return Err(WorkspaceError::CorruptState(
                "banana-singleton session record must use banana preset and have no workspace"
                    .into(),
            ));
        }
    } else {
        match &session.workspace_id {
            Some(workspace_id) => validate_workspace_id(workspace_id).map_err(|error| {
                WorkspaceError::CorruptState(format!(
                    "invalid workspace id in session record: {error}"
                ))
            })?,
            None => {
                return Err(WorkspaceError::CorruptState(
                    "normal session record must reference a workspace".into(),
                ))
            }
        }
        if session.preset != AgentPreset::Normal {
            return Err(WorkspaceError::CorruptState(
                "normal session record must use the normal preset".into(),
            ));
        }
    }
    Ok(session)
}
