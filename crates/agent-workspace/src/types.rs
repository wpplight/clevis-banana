use agent_contracts::AgentPreset;
use serde::{Deserialize, Serialize};

use crate::error::WorkspaceError;
use crate::validation::{validate_session_id, validate_workspace_id};

/// Clevis plugin id that owns the `/agent/workspace` mount.
pub const WORKSPACE_PLUGIN_ID: &str = "agent-workspace";
/// Plugin mount path and `/common/storage` path used for every record.
pub const WORKSPACE_MOUNT_PATH: &str = "/agent/workspace";
pub const WORKSPACE_KEY_PREFIX: &str = "workspace/v1/";
pub const SESSION_KEY_PREFIX: &str = "session/v1/";
pub const MAX_SESSION_ID_BYTES: usize = 256;
pub const MAX_WORKSPACE_ID_BYTES: usize = 128;
pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_PATH_BYTES: usize = 4096;
pub const RECORD_FORMAT_VERSION: u32 = 1;

/// Persistent project workspace registration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub dir_path: String,
}

/// Persistent session registration bound either to a workspace (normal) or
/// to the fixed desktop banana singleton.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub preset: AgentPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Storage abstraction used by [`crate::WorkspaceRegistry`].
pub trait WorkspaceStorage {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, WorkspaceError>;
    fn put(&self, key: &str, value: &[u8]) -> Result<(), WorkspaceError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, WorkspaceError>;
}

/// Canonical storage key for a workspace record.
pub fn workspace_key(id: &str) -> String {
    format!("{WORKSPACE_KEY_PREFIX}{}", hex_encode(id.as_bytes()))
}

/// Canonical storage key for a session record.
pub fn session_key(id: &str) -> String {
    format!("{SESSION_KEY_PREFIX}{}", hex_encode(id.as_bytes()))
}

/// Decode a workspace key back to its id.
///
/// Only keys under [`WORKSPACE_KEY_PREFIX`] whose suffix is valid hex for a
/// valid workspace id are accepted; anything else returns `None`.
pub fn decode_workspace_key(key: &str) -> Option<String> {
    let encoded = key.strip_prefix(WORKSPACE_KEY_PREFIX)?;
    let bytes = hex_decode(encoded)?;
    let id = String::from_utf8(bytes).ok()?;
    validate_workspace_id(&id).ok()?;
    Some(id)
}

/// Decode a session key back to its id.
///
/// Only keys under [`SESSION_KEY_PREFIX`] whose suffix is valid hex for a
/// valid session id are accepted; anything else returns `None`.
pub fn decode_session_key(key: &str) -> Option<String> {
    let encoded = key.strip_prefix(SESSION_KEY_PREFIX)?;
    let bytes = hex_decode(encoded)?;
    let id = String::from_utf8(bytes).ok()?;
    validate_session_id(&id).ok()?;
    Some(id)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if value.is_empty() || value.len() % 2 != 0 {
        return None;
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        decoded.push((high << 4) | low);
    }
    Some(decoded)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
