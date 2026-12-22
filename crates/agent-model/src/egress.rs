use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::SecretString;
use crate::error::{ProviderError, ProviderErrorCode};
use crate::http::PreparedRequest;

/// Storage path owned by the model plugin when it uses Clevis /common/storage.
pub const EGRESS_STORAGE_PATH: &str = "/agent/model";
/// Prefix for every persisted egress key under /common/storage path /agent/model.
pub const EGRESS_STORAGE_KEY_PREFIX: &str = "egress/v1/";
pub const EGRESS_ALGORITHM: &str = "hmac-sha256-v1";
pub const EGRESS_BUILTIN_RULES_VERSION: &str = "builtin-rules-v1";
pub const EGRESS_NORMALIZATION_VERSION: &str = "none-v1";
pub const EGRESS_MATCHING_VERSION: &str = "regex-unicode-simple-fold-v1";
pub const DEFAULT_EGRESS_REPLACEMENT_FORMAT: &str = "[REDACTED:{kind}:{digest}]";
pub const DEFAULT_EGRESS_SESSION_SCOPE: &str = "default";
pub const DEFAULT_EGRESS_SALT: &str = "clevis-banana-egress-default-salt-v1";

const PLACEHOLDER_DIGEST_HEX_CHARS: usize = 16;
const MAX_COLLISION_SLOTS: u32 = 64;
const MAX_FINGERPRINT_COLLISION_ATTEMPTS: u32 = 8;
const DEFAULT_PLACEHOLDER_PATTERN: &str = r"\[REDACTED:[A-Za-z0-9_.-]+:[0-9a-f]+\]";

fn default_true() -> bool {
    true
}

fn default_policy_version() -> String {
    "v1".to_string()
}

fn default_session_scope() -> String {
    DEFAULT_EGRESS_SESSION_SCOPE.to_string()
}

fn default_replacement_format() -> String {
    DEFAULT_EGRESS_REPLACEMENT_FORMAT.to_string()
}

/// Matching normalization. Only deterministic, locale-independent modes are accepted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressNormalization {
    /// No Unicode normalization; matching uses the original code points.
    #[default]
    None,
}

/// Matching options for literal terms and custom rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressMatchingConfig {
    /// Case sensitivity for literal terms and custom rules. Built-in patterns
    /// carry their own fixed case behavior. Defaults to case-sensitive matching.
    #[serde(default = "default_true")]
    pub case_sensitive: bool,
    /// Explicit normalization version; currently only `none` is supported.
    #[serde(default)]
    pub normalization: EgressNormalization,
}

impl Default for EgressMatchingConfig {
    fn default() -> Self {
        Self {
            case_sensitive: true,
            normalization: EgressNormalization::None,
        }
    }
}

/// External regex rule. The pattern is never included in Debug output or errors.
#[derive(Clone, Serialize, Deserialize)]
pub struct EgressCustomRule {
    /// Stable rule id, also used as the placeholder kind when `kind` is omitted.
    pub id: String,
    /// Regular expression in the Rust `regex` crate syntax.
    pub pattern: String,
    /// Placeholder kind; defaults to `id`. Must match `[A-Za-z0-9_.-]+`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Capture group whose span is replaced. Defaults to 0 (the whole match).
    #[serde(default)]
    pub capture_group: Option<usize>,
    /// Per-rule override of `matching.case_sensitive`.
    #[serde(default)]
    pub case_sensitive: Option<bool>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl fmt::Debug for EgressCustomRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressCustomRule")
            .field("id", &self.id)
            .field("pattern", &"<redacted>")
            .field("kind", &self.kind)
            .field("capture_group", &self.capture_group)
            .field("case_sensitive", &self.case_sensitive)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Outbound redaction policy attached to one provider route.
#[derive(Clone, Serialize, Deserialize)]
pub struct EgressConfig {
    /// Disabled by default so existing providers keep byte-for-byte behavior.
    #[serde(default)]
    pub enabled: bool,
    /// Operator-visible policy version label. Included in the policy fingerprint.
    #[serde(default = "default_policy_version")]
    pub policy_version: String,
    /// Session scope used for placeholder derivation and registry partitioning.
    #[serde(default = "default_session_scope")]
    pub session_scope: String,
    /// Optional configured salt. When absent, a stable documented default salt
    /// is used and persisted in policy metadata.
    #[serde(default)]
    pub salt: Option<SecretString>,
    /// Exact literal terms to redact.
    #[serde(default)]
    pub literal_terms: Vec<String>,
    /// Optional custom regex rules. Sorted by id for deterministic priority.
    #[serde(default)]
    pub custom_rules: Vec<EgressCustomRule>,
    /// Exact values that must never be redacted. Matching follows `matching.case_sensitive`.
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// Placeholder template with `{kind}`, `{digest}`, `{policy_version}` variables.
    /// `{digest}` is required.
    #[serde(default = "default_replacement_format")]
    pub replacement_format: String,
    #[serde(default)]
    pub matching: EgressMatchingConfig,
}

impl Default for EgressConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            policy_version: default_policy_version(),
            session_scope: default_session_scope(),
            salt: None,
            literal_terms: Vec::new(),
            custom_rules: Vec::new(),
            allowlist: Vec::new(),
            replacement_format: default_replacement_format(),
            matching: EgressMatchingConfig::default(),
        }
    }
}

impl fmt::Debug for EgressConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rule_ids = self
            .custom_rules
            .iter()
            .map(|rule| rule.id.as_str())
            .collect::<Vec<_>>();
        f.debug_struct("EgressConfig")
            .field("enabled", &self.enabled)
            .field("policy_version", &self.policy_version)
            .field(
                "session_scope",
                &format!("<scope:{}>", self.session_scope.len()),
            )
            .field("salt", &self.salt.as_ref().map(|_| "<redacted>"))
            .field(
                "literal_terms",
                &format!("<{} redacted>", self.literal_terms.len()),
            )
            .field("custom_rules", &rule_ids)
            .field("allowlist", &format!("<{} redacted>", self.allowlist.len()))
            .field("replacement_format", &self.replacement_format)
            .field("matching", &self.matching)
            .finish()
    }
}

/// Public, non-sensitive egress policy metadata exposed by `providers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressPolicyInfo {
    pub enabled: bool,
    pub policy_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scope_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
}

impl EgressPolicyInfo {
    fn disabled(policy_version: String) -> Self {
        Self {
            enabled: false,
            policy_version,
            policy_fingerprint: None,
            session_scope_hash: None,
            algorithm: None,
        }
    }
}

/// Diagnostics for one redacted outbound body. Never contains plaintext or salt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressDiagnostics {
    #[serde(flatten)]
    pub policy: EgressPolicyInfo,
    #[serde(default)]
    pub redacted_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_hash: Option<String>,
}

/// Storage abstraction for the persistent placeholder registry.
///
/// The plugin implementation maps every key to Clevis `/common/storage` with
/// the fixed path `/agent/model`; core tests use an in-memory or file fixture.
pub trait EgressStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ProviderError>;
    fn put(&self, key: &str, value: &[u8]) -> Result<(), ProviderError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, ProviderError>;
}

impl<T: EgressStore + ?Sized> EgressStore for Arc<T> {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ProviderError> {
        (**self).get(key)
    }

    fn put(&self, key: &str, value: &[u8]) -> Result<(), ProviderError> {
        (**self).put(key, value)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, ProviderError> {
        (**self).list(prefix)
    }
}

/// In-memory deterministic registry fixture.
#[derive(Default)]
pub struct MemoryEgressStore {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryEgressStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        self.entries
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|guard| guard.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl EgressStore for MemoryEgressStore {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ProviderError> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| egress_error("egress store lock poisoned"))?;
        Ok(guard.get(key).cloned())
    }

    fn put(&self, key: &str, value: &[u8]) -> Result<(), ProviderError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| egress_error("egress store lock poisoned"))?;
        guard.insert(key.to_string(), value.to_vec());
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, ProviderError> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| egress_error("egress store lock poisoned"))?;
        Ok(guard
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PolicyMeta {
    schema: u32,
    algorithm: String,
    policy_version: String,
    policy_fingerprint: String,
    salt: String,
    normalization: String,
    matching_version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct MappingRecord {
    schema: u32,
    primary_fingerprint: String,
    collision_check: String,
    kind: String,
    placeholder: String,
    policy_version: String,
    policy_fingerprint: String,
    scope_fingerprint: String,
    slot: u32,
}

impl MappingRecord {
    fn matches(
        &self,
        policy_fingerprint: &str,
        scope_fingerprint: &str,
        primary_fingerprint: &str,
        collision_check: &str,
        kind: &str,
    ) -> bool {
        self.schema == 1
            && self.policy_fingerprint == policy_fingerprint
            && self.scope_fingerprint == scope_fingerprint
            && self.primary_fingerprint == primary_fingerprint
            && self.collision_check == collision_check
            && self.kind == kind
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ClaimRecord {
    schema: u32,
    policy_fingerprint: String,
    scope_fingerprint: String,
    primary_fingerprint: String,
    collision_check: String,
    kind: String,
    placeholder: String,
}

enum FormatPart {
    Literal(String),
    Kind,
    Digest,
    PolicyVersion,
}

#[derive(Serialize)]
struct FingerprintRule<'a> {
    id: &'a str,
    kind: String,
    pattern: &'a str,
    capture_group: usize,
    case_sensitive: bool,
    enabled: bool,
}

#[derive(Serialize)]
struct PolicyFingerprintInput<'a> {
    algorithm: &'static str,
    builtin_rules_version: &'static str,
    policy_version: &'a str,
    normalization: &'static str,
    matching_version: &'static str,
    case_sensitive: bool,
    replacement_format: &'a str,
    salt_hex: String,
    literal_terms: Vec<String>,
    allowlist: Vec<String>,
    custom_rules: Vec<FingerprintRule<'a>>,
}

struct CompiledRule {
    id: String,
    kind: String,
    regex: Regex,
    capture_groups: Vec<usize>,
    priority: usize,
}

struct CompiledPolicy {
    info: EgressPolicyInfo,
    policy_fingerprint: String,
    scope_fingerprint: String,
    salt: Vec<u8>,
    format_parts: Vec<FormatPart>,
    placeholder_regex: Regex,
    protected_regex: Regex,
    rules: Vec<CompiledRule>,
    allowlist_exact: BTreeSet<String>,
    allowlist_folded: BTreeSet<String>,
    case_sensitive: bool,
    store: Arc<dyn EgressStore>,
    meta_ready: AtomicBool,
    registry_lock: Mutex<()>,
}

/// Single pre-send egress gateway shared by every protocol adapter.
#[derive(Clone)]
pub struct EgressGateway {
    inner: Option<Arc<CompiledPolicy>>,
    disabled_info: EgressPolicyInfo,
}

impl fmt::Debug for EgressGateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressGateway")
            .field("enabled", &self.is_enabled())
            .field(
                "policy",
                &self
                    .policy_info()
                    .or_else(|| Some(self.disabled_info.clone())),
            )
            .finish()
    }
}

impl EgressGateway {
    pub fn new(
        config: &EgressConfig,
        store: Option<Arc<dyn EgressStore>>,
    ) -> Result<Self, ProviderError> {
        if !config.enabled {
            return Ok(Self {
                inner: None,
                disabled_info: EgressPolicyInfo::disabled(config.policy_version.clone()),
            });
        }
        let store = store.ok_or_else(|| {
            egress_error("egress is enabled but persistent egress storage is unavailable")
        })?;
        let policy = CompiledPolicy::compile(config, store)?;
        let disabled_info = EgressPolicyInfo::disabled(config.policy_version.clone());
        Ok(Self {
            inner: Some(Arc::new(policy)),
            disabled_info,
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    pub fn policy_info(&self) -> Option<EgressPolicyInfo> {
        self.inner.as_ref().map(|policy| policy.info.clone())
    }

    pub fn policy_fingerprint(&self) -> Option<&str> {
        self.inner
            .as_ref()
            .map(|policy| policy.policy_fingerprint.as_str())
    }

    /// Validate/initialize persistent policy metadata without redacting a body.
    /// Storage access is lazy so plugins can load during host startup before
    /// caller mounts and grants are active.
    pub fn ensure_ready(&self) -> Result<(), ProviderError> {
        let Some(policy) = &self.inner else {
            return Ok(());
        };
        let _guard = policy
            .registry_lock
            .lock()
            .map_err(|_| egress_error("egress registry lock poisoned"))?;
        policy.ensure_ready_locked()
    }

    /// Apply redaction to a serialized JSON request body.
    pub fn apply_to_body(
        &self,
        body: &[u8],
    ) -> Result<(Vec<u8>, EgressDiagnostics), ProviderError> {
        let Some(policy) = &self.inner else {
            return Ok((
                body.to_vec(),
                EgressDiagnostics {
                    policy: self.disabled_info.clone(),
                    redacted_count: 0,
                    body_hash: None,
                },
            ));
        };
        let _guard = policy
            .registry_lock
            .lock()
            .map_err(|_| egress_error("egress registry lock poisoned"))?;
        policy.ensure_ready_locked()?;
        let mut value: Value = serde_json::from_slice(body)
            .map_err(|_| egress_error("outbound request body is not valid JSON"))?;
        let mut redacted_count = 0usize;
        policy.redact_value(&mut value, &mut redacted_count)?;
        let bytes = serde_json::to_vec(&value)
            .map_err(|_| egress_error("failed to serialize redacted request body"))?;
        let body_hash = sha256_hex(&bytes);
        Ok((
            bytes,
            EgressDiagnostics {
                policy: policy.info.clone(),
                redacted_count,
                body_hash: Some(body_hash),
            },
        ))
    }

    /// Apply redaction to one text value. Useful for tests and diagnostics.
    pub fn redact_text(&self, text: &str) -> Result<(String, usize), ProviderError> {
        let Some(policy) = &self.inner else {
            return Ok((text.to_string(), 0));
        };
        let _guard = policy
            .registry_lock
            .lock()
            .map_err(|_| egress_error("egress registry lock poisoned"))?;
        policy.ensure_ready_locked()?;
        policy.redact_text(text)
    }

    pub(crate) fn apply_to_prepared_request(
        &self,
        prepared: &mut PreparedRequest,
    ) -> Result<EgressDiagnostics, ProviderError> {
        let (body, diagnostics) = self.apply_to_body(&prepared.body)?;
        prepared.body = body;
        Ok(diagnostics)
    }
}

impl CompiledPolicy {
    fn compile(config: &EgressConfig, store: Arc<dyn EgressStore>) -> Result<Self, ProviderError> {
        validate_policy_version(&config.policy_version)?;
        if config.session_scope.trim().is_empty() {
            return Err(invalid_egress_config(
                "egress session_scope must not be empty",
            ));
        }
        if config.session_scope.len() > 512 {
            return Err(invalid_egress_config(
                "egress session_scope is too long (max 512 bytes)",
            ));
        }
        let salt = match &config.salt {
            Some(salt) if salt.expose().is_empty() => {
                return Err(invalid_egress_config("egress salt must not be empty"));
            }
            Some(salt) => salt.expose().as_bytes().to_vec(),
            None => DEFAULT_EGRESS_SALT.as_bytes().to_vec(),
        };
        let salt_hex = hex_encode(&salt);
        let format_parts = parse_replacement_format(&config.replacement_format)?;
        let placeholder_regex = build_placeholder_regex(&format_parts)?;
        let protected_pattern = format!(
            "(?:{})|(?:{})",
            placeholder_regex.as_str(),
            DEFAULT_PLACEHOLDER_PATTERN
        );
        let protected_regex = Regex::new(&protected_pattern)
            .map_err(|_| egress_error("failed to compile placeholder protection pattern"))?;

        let mut literal_terms = config
            .literal_terms
            .iter()
            .filter(|term| !term.is_empty())
            .cloned()
            .collect::<Vec<_>>();
        literal_terms.sort();
        literal_terms.dedup();

        let mut allowlist = config
            .allowlist
            .iter()
            .filter(|term| !term.is_empty())
            .cloned()
            .collect::<Vec<_>>();
        allowlist.sort();
        allowlist.dedup();
        let allowlist_exact = allowlist.iter().cloned().collect::<BTreeSet<_>>();
        let allowlist_folded = allowlist
            .iter()
            .map(|term| term.to_lowercase())
            .collect::<BTreeSet<_>>();

        let mut custom_rules = config.custom_rules.clone();
        custom_rules.sort_by(|left, right| left.id.cmp(&right.id));
        for (index, rule) in custom_rules.iter().enumerate() {
            if let Some(previous) = index.checked_sub(1).and_then(|i| custom_rules.get(i)) {
                if previous.id == rule.id {
                    return Err(invalid_egress_config(
                        "egress custom rule ids must be unique",
                    ));
                }
            }
            validate_identifier(&rule.id, "custom rule id")?;
            let kind = rule.kind.as_deref().unwrap_or(&rule.id);
            validate_identifier(kind, "custom rule kind")?;
        }

        let mut fingerprint_rules = custom_rules
            .iter()
            .map(|rule| FingerprintRule {
                id: rule.id.as_str(),
                kind: rule.kind.clone().unwrap_or_else(|| rule.id.clone()),
                pattern: rule.pattern.as_str(),
                capture_group: rule.capture_group.unwrap_or(0),
                case_sensitive: rule
                    .case_sensitive
                    .unwrap_or(config.matching.case_sensitive),
                enabled: rule.enabled,
            })
            .collect::<Vec<_>>();
        fingerprint_rules.sort_by(|left, right| left.id.cmp(right.id));

        let fingerprint_input = PolicyFingerprintInput {
            algorithm: EGRESS_ALGORITHM,
            builtin_rules_version: EGRESS_BUILTIN_RULES_VERSION,
            policy_version: &config.policy_version,
            normalization: EGRESS_NORMALIZATION_VERSION,
            matching_version: EGRESS_MATCHING_VERSION,
            case_sensitive: config.matching.case_sensitive,
            replacement_format: &config.replacement_format,
            salt_hex: salt_hex.clone(),
            literal_terms: literal_terms.clone(),
            allowlist: allowlist.clone(),
            custom_rules: fingerprint_rules,
        };
        let fingerprint_bytes = serde_json::to_vec(&fingerprint_input)
            .map_err(|_| egress_error("failed to encode egress policy fingerprint"))?;
        let policy_fingerprint = sha256_hex(&fingerprint_bytes);
        let scope_fingerprint =
            sha256_hex(format!("clevis-egress-scope-v1\0{}", config.session_scope).as_bytes());

        let mut rules = Vec::new();
        for (index, builtin) in builtin_rules().iter().enumerate() {
            let regex = Regex::new(builtin.pattern)
                .map_err(|_| egress_error("failed to compile built-in egress rule"))?;
            let max_group = regex.captures_len().saturating_sub(1);
            if builtin
                .capture_groups
                .iter()
                .any(|group| *group > max_group)
            {
                return Err(egress_error(
                    "built-in egress rule capture group out of range",
                ));
            }
            rules.push(CompiledRule {
                id: builtin.id.to_string(),
                kind: builtin.kind.to_string(),
                regex,
                capture_groups: builtin.capture_groups.to_vec(),
                priority: index,
            });
        }

        for (index, rule) in custom_rules.iter().enumerate() {
            if !rule.enabled {
                continue;
            }
            if rule.pattern.is_empty() {
                return Err(invalid_egress_config(format!(
                    "egress custom rule '{}' has an empty pattern",
                    rule.id
                )));
            }
            let case_sensitive = rule
                .case_sensitive
                .unwrap_or(config.matching.case_sensitive);
            let regex = RegexBuilder::new(&rule.pattern)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|_| {
                    invalid_egress_config(format!(
                        "egress custom rule '{}' pattern does not compile",
                        rule.id
                    ))
                })?;
            let capture_group = rule.capture_group.unwrap_or(0);
            if capture_group >= regex.captures_len() {
                return Err(invalid_egress_config(format!(
                    "egress custom rule '{}' capture_group is out of range",
                    rule.id
                )));
            }
            rules.push(CompiledRule {
                id: rule.id.clone(),
                kind: rule.kind.clone().unwrap_or_else(|| rule.id.clone()),
                regex,
                capture_groups: vec![capture_group],
                priority: 100 + index,
            });
        }

        let mut literal_terms_for_rules = literal_terms.clone();
        literal_terms_for_rules
            .sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        for (index, term) in literal_terms_for_rules.iter().enumerate() {
            let regex = RegexBuilder::new(&regex::escape(term))
                .case_insensitive(!config.matching.case_sensitive)
                .build()
                .map_err(|_| invalid_egress_config("egress literal term does not compile"))?;
            rules.push(CompiledRule {
                id: format!("literal:{index}"),
                kind: "literal".to_string(),
                regex,
                capture_groups: vec![0],
                priority: 200 + index,
            });
        }

        let info = EgressPolicyInfo {
            enabled: true,
            policy_version: config.policy_version.clone(),
            policy_fingerprint: Some(policy_fingerprint.clone()),
            session_scope_hash: Some(scope_fingerprint.clone()),
            algorithm: Some(EGRESS_ALGORITHM.to_string()),
        };
        Ok(Self {
            info,
            policy_fingerprint,
            scope_fingerprint,
            salt,
            format_parts,
            placeholder_regex,
            protected_regex,
            rules,
            allowlist_exact,
            allowlist_folded,
            case_sensitive: config.matching.case_sensitive,
            store,
            meta_ready: AtomicBool::new(false),
            registry_lock: Mutex::new(()),
        })
    }

    fn ensure_ready_locked(&self) -> Result<(), ProviderError> {
        if self.meta_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        self.ensure_policy_meta()?;
        self.meta_ready.store(true, Ordering::Release);
        Ok(())
    }

    fn ensure_policy_meta(&self) -> Result<(), ProviderError> {
        let meta = PolicyMeta {
            schema: 1,
            algorithm: EGRESS_ALGORITHM.to_string(),
            policy_version: self.info.policy_version.clone(),
            policy_fingerprint: self.policy_fingerprint.clone(),
            salt: hex_encode(&self.salt),
            normalization: EGRESS_NORMALIZATION_VERSION.to_string(),
            matching_version: EGRESS_MATCHING_VERSION.to_string(),
        };
        let key = policy_meta_key(&self.policy_fingerprint);
        let bytes = serde_json::to_vec(&meta)
            .map_err(|_| egress_error("failed to encode egress policy metadata"))?;
        if let Some(existing) = self.store.get(&key)? {
            let parsed: PolicyMeta = serde_json::from_slice(&existing)
                .map_err(|_| egress_error("egress policy metadata is corrupt"))?;
            if parsed != meta {
                return Err(egress_error(
                    "egress policy metadata does not match configured policy",
                ));
            }
            return Ok(());
        }
        self.store.put(&key, &bytes)?;
        let readback = self
            .store
            .get(&key)?
            .ok_or_else(|| egress_error("egress policy metadata was not persisted"))?;
        let parsed: PolicyMeta = serde_json::from_slice(&readback)
            .map_err(|_| egress_error("egress policy metadata is corrupt"))?;
        if parsed != meta {
            return Err(egress_error("egress policy metadata conflict"));
        }
        Ok(())
    }

    fn redact_value(
        &self,
        value: &mut Value,
        redacted_count: &mut usize,
    ) -> Result<(), ProviderError> {
        match value {
            Value::String(text) => {
                let (redacted, count) = self.redact_text(text)?;
                if count > 0 {
                    *text = redacted;
                    *redacted_count += count;
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.redact_value(item, redacted_count)?;
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    self.redact_value(item, redacted_count)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn redact_text(&self, text: &str) -> Result<(String, usize), ProviderError> {
        if text.is_empty() {
            return Ok((String::new(), 0));
        }
        let protected = self
            .protected_regex
            .find_iter(text)
            .map(|m| (m.start(), m.end()))
            .collect::<Vec<_>>();
        let mut candidates = Vec::new();
        for rule in &self.rules {
            for captures in rule.regex.captures_iter(text) {
                let mut span = None;
                for group in &rule.capture_groups {
                    if let Some(m) = captures.get(*group) {
                        if m.end() > m.start() {
                            span = Some((m.start(), m.end()));
                            break;
                        }
                    }
                }
                let Some((start, end)) = span else {
                    continue;
                };
                if overlaps(&protected, start, end) {
                    continue;
                }
                let value = &text[start..end];
                if self.protected_regex.is_match(value) {
                    continue;
                }
                let allowlisted = self.is_allowlisted(value);
                candidates.push(TextCandidate {
                    start,
                    end,
                    priority: rule.priority,
                    rule_id: rule.id.clone(),
                    kind: rule.kind.clone(),
                    allowlisted,
                });
            }
        }
        candidates.sort_by(|left, right| {
            left.start
                .cmp(&right.start)
                .then_with(|| right.end.cmp(&left.end))
                .then_with(|| left.priority.cmp(&right.priority))
                .then_with(|| left.rule_id.cmp(&right.rule_id))
        });

        let mut replacements = Vec::new();
        let mut last_end = 0usize;
        for candidate in candidates {
            if candidate.start < last_end {
                continue;
            }
            if candidate.allowlisted {
                last_end = candidate.end;
                continue;
            }
            let value = &text[candidate.start..candidate.end];
            let placeholder = self.placeholder_for(&candidate.kind, value)?;
            replacements.push((candidate.start, candidate.end, placeholder));
            last_end = candidate.end;
        }
        if replacements.is_empty() {
            return Ok((text.to_string(), 0));
        }
        let mut output = String::with_capacity(text.len());
        let mut cursor = 0usize;
        let count = replacements.len();
        for (start, end, placeholder) in replacements {
            output.push_str(&text[cursor..start]);
            output.push_str(&placeholder);
            cursor = end;
        }
        output.push_str(&text[cursor..]);
        Ok((output, count))
    }

    fn is_allowlisted(&self, value: &str) -> bool {
        if self.allowlist_exact.contains(value) {
            return true;
        }
        if !self.case_sensitive {
            return self.allowlist_folded.contains(&value.to_lowercase());
        }
        false
    }

    fn placeholder_for(&self, kind: &str, value: &str) -> Result<String, ProviderError> {
        let primary_fingerprint = self.hmac_hex(
            "fingerprint-v1",
            &[
                &self.policy_fingerprint,
                &self.scope_fingerprint,
                kind,
                value,
            ],
        );
        let collision_check = self.hmac_hex(
            "collision-check-v1",
            &[
                &self.policy_fingerprint,
                &self.scope_fingerprint,
                kind,
                value,
            ],
        );
        let mut lookup_fingerprint = primary_fingerprint.clone();
        let mut collision_attempt = 0u32;
        'lookup: loop {
            let key = map_key(
                &self.policy_fingerprint,
                &self.scope_fingerprint,
                &lookup_fingerprint,
            );
            if let Some(bytes) = self.store.get(&key)? {
                let record = decode_mapping(&bytes)?;
                if record.matches(
                    &self.policy_fingerprint,
                    &self.scope_fingerprint,
                    &primary_fingerprint,
                    &collision_check,
                    kind,
                ) {
                    self.validate_stored_placeholder(&record.placeholder)?;
                    return Ok(record.placeholder);
                }
                if collision_attempt >= MAX_FINGERPRINT_COLLISION_ATTEMPTS {
                    return Err(egress_error("egress fingerprint collision limit exceeded"));
                }
                lookup_fingerprint = self.hmac_hex(
                    "collision-key-v1",
                    &[
                        &primary_fingerprint,
                        &collision_check,
                        &collision_attempt.to_string(),
                    ],
                );
                collision_attempt += 1;
                continue 'lookup;
            }

            for slot in 0..MAX_COLLISION_SLOTS {
                let digest = self.hmac_hex(
                    "placeholder-v1",
                    &[
                        &self.policy_fingerprint,
                        &self.scope_fingerprint,
                        kind,
                        &primary_fingerprint,
                        &slot.to_string(),
                    ],
                );
                let digest = digest[..PLACEHOLDER_DIGEST_HEX_CHARS.min(digest.len())].to_string();
                let placeholder = render_placeholder(
                    &self.format_parts,
                    kind,
                    &digest,
                    &self.info.policy_version,
                );
                let claim = ClaimRecord {
                    schema: 1,
                    policy_fingerprint: self.policy_fingerprint.clone(),
                    scope_fingerprint: self.scope_fingerprint.clone(),
                    primary_fingerprint: primary_fingerprint.clone(),
                    collision_check: collision_check.clone(),
                    kind: kind.to_string(),
                    placeholder: placeholder.clone(),
                };
                let claim_key = claim_storage_key(&placeholder);
                let existing_claim = match self.store.get(&claim_key)? {
                    Some(bytes) => Some(decode_claim(&bytes)?),
                    None => None,
                };
                match existing_claim {
                    Some(existing) if existing != claim => continue,
                    Some(_) => {
                        if let Some(map_bytes) = self.store.get(&key)? {
                            let record = decode_mapping(&map_bytes)?;
                            if record.matches(
                                &self.policy_fingerprint,
                                &self.scope_fingerprint,
                                &primary_fingerprint,
                                &collision_check,
                                kind,
                            ) && record.placeholder == placeholder
                            {
                                return Ok(placeholder);
                            }
                            if collision_attempt >= MAX_FINGERPRINT_COLLISION_ATTEMPTS {
                                return Err(egress_error(
                                    "egress fingerprint collision limit exceeded",
                                ));
                            }
                            lookup_fingerprint = self.hmac_hex(
                                "collision-key-v1",
                                &[
                                    &primary_fingerprint,
                                    &collision_check,
                                    &collision_attempt.to_string(),
                                ],
                            );
                            collision_attempt += 1;
                            continue 'lookup;
                        }
                        let record = MappingRecord {
                            schema: 1,
                            primary_fingerprint: primary_fingerprint.clone(),
                            collision_check: collision_check.clone(),
                            kind: kind.to_string(),
                            placeholder: placeholder.clone(),
                            policy_version: self.info.policy_version.clone(),
                            policy_fingerprint: self.policy_fingerprint.clone(),
                            scope_fingerprint: self.scope_fingerprint.clone(),
                            slot,
                        };
                        let record_bytes = serde_json::to_vec(&record)
                            .map_err(|_| egress_error("failed to encode egress mapping record"))?;
                        self.store.put(&key, &record_bytes)?;
                        let readback = self.store.get(&key)?.ok_or_else(|| {
                            egress_error("egress mapping record was not persisted")
                        })?;
                        let stored = decode_mapping(&readback)?;
                        if stored == record {
                            return Ok(placeholder);
                        }
                        if collision_attempt >= MAX_FINGERPRINT_COLLISION_ATTEMPTS {
                            return Err(egress_error(
                                "egress fingerprint collision limit exceeded",
                            ));
                        }
                        lookup_fingerprint = self.hmac_hex(
                            "collision-key-v1",
                            &[
                                &primary_fingerprint,
                                &collision_check,
                                &collision_attempt.to_string(),
                            ],
                        );
                        collision_attempt += 1;
                        continue 'lookup;
                    }
                    None => {
                        let claim_bytes = serde_json::to_vec(&claim)
                            .map_err(|_| egress_error("failed to encode egress claim record"))?;
                        self.store.put(&claim_key, &claim_bytes)?;
                        let readback = self
                            .store
                            .get(&claim_key)?
                            .ok_or_else(|| egress_error("egress claim record was not persisted"))?;
                        let stored_claim = decode_claim(&readback)?;
                        if stored_claim != claim {
                            continue;
                        }
                        if let Some(map_bytes) = self.store.get(&key)? {
                            let record = decode_mapping(&map_bytes)?;
                            if record.matches(
                                &self.policy_fingerprint,
                                &self.scope_fingerprint,
                                &primary_fingerprint,
                                &collision_check,
                                kind,
                            ) && record.placeholder == placeholder
                            {
                                return Ok(placeholder);
                            }
                            if collision_attempt >= MAX_FINGERPRINT_COLLISION_ATTEMPTS {
                                return Err(egress_error(
                                    "egress fingerprint collision limit exceeded",
                                ));
                            }
                            lookup_fingerprint = self.hmac_hex(
                                "collision-key-v1",
                                &[
                                    &primary_fingerprint,
                                    &collision_check,
                                    &collision_attempt.to_string(),
                                ],
                            );
                            collision_attempt += 1;
                            continue 'lookup;
                        }
                        let record = MappingRecord {
                            schema: 1,
                            primary_fingerprint: primary_fingerprint.clone(),
                            collision_check: collision_check.clone(),
                            kind: kind.to_string(),
                            placeholder: placeholder.clone(),
                            policy_version: self.info.policy_version.clone(),
                            policy_fingerprint: self.policy_fingerprint.clone(),
                            scope_fingerprint: self.scope_fingerprint.clone(),
                            slot,
                        };
                        let record_bytes = serde_json::to_vec(&record)
                            .map_err(|_| egress_error("failed to encode egress mapping record"))?;
                        self.store.put(&key, &record_bytes)?;
                        let readback = self.store.get(&key)?.ok_or_else(|| {
                            egress_error("egress mapping record was not persisted")
                        })?;
                        let stored = decode_mapping(&readback)?;
                        if stored == record {
                            return Ok(placeholder);
                        }
                        if collision_attempt >= MAX_FINGERPRINT_COLLISION_ATTEMPTS {
                            return Err(egress_error(
                                "egress fingerprint collision limit exceeded",
                            ));
                        }
                        lookup_fingerprint = self.hmac_hex(
                            "collision-key-v1",
                            &[
                                &primary_fingerprint,
                                &collision_check,
                                &collision_attempt.to_string(),
                            ],
                        );
                        collision_attempt += 1;
                        continue 'lookup;
                    }
                }
            }
            return Err(egress_error("egress placeholder collision slots exhausted"));
        }
    }

    fn validate_stored_placeholder(&self, placeholder: &str) -> Result<(), ProviderError> {
        let Some(found) = self.placeholder_regex.find(placeholder) else {
            return Err(egress_error(
                "egress mapping record contains an invalid placeholder",
            ));
        };
        if found.start() != 0 || found.end() != placeholder.len() {
            return Err(egress_error(
                "egress mapping record contains an invalid placeholder",
            ));
        }
        Ok(())
    }

    fn hmac_hex(&self, domain: &str, parts: &[&str]) -> String {
        let mut input = Vec::new();
        input.extend_from_slice(domain.as_bytes());
        for part in parts {
            input.push(0);
            input.extend_from_slice(part.as_bytes());
        }
        hex_encode(&hmac_sha256(&self.salt, &input))
    }
}

struct TextCandidate {
    start: usize,
    end: usize,
    priority: usize,
    rule_id: String,
    kind: String,
    allowlisted: bool,
}

struct BuiltinRule {
    id: &'static str,
    kind: &'static str,
    pattern: &'static str,
    capture_groups: &'static [usize],
}

fn builtin_rules() -> &'static [BuiltinRule] {
    static RULES: &[BuiltinRule] = &[
        BuiltinRule {
            id: "private_key",
            kind: "private_key",
            pattern: r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            capture_groups: &[0],
        },
        BuiltinRule {
            id: "bearer_token",
            kind: "bearer_token",
            pattern: r"(?i)\bBearer[ \t]+([A-Za-z0-9._~+/=-]{8,})",
            capture_groups: &[1],
        },
        BuiltinRule {
            id: "jwt",
            kind: "jwt",
            pattern: r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b",
            capture_groups: &[0],
        },
        BuiltinRule {
            id: "api_key_token",
            kind: "api_key",
            pattern: r"\b(?:sk-[A-Za-z0-9_-]{16,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|ya29\.[A-Za-z0-9_-]{20,})\b",
            capture_groups: &[0],
        },
        BuiltinRule {
            id: "password_assignment_quoted",
            kind: "password",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:password|passwd|pwd)(?:"|')?[ \t]*[:=][ \t]*(?:"([^"\r\n]+)"|'([^'\r\n]+)')"#,
            capture_groups: &[1, 2],
        },
        BuiltinRule {
            id: "password_assignment_unquoted",
            kind: "password",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:password|passwd|pwd)(?:"|')?[ \t]*[:=][ \t]*([^\s,;"'}\]]+)"#,
            capture_groups: &[1],
        },
        BuiltinRule {
            id: "secret_assignment_quoted",
            kind: "secret",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:aws_secret_access_key|secret_access_key|client_secret|client-secret|api_secret|api-secret|private_key|private-key|secret_key|secret-key|secret)(?:"|')?[ \t]*[:=][ \t]*(?:"([^"\r\n]+)"|'([^'\r\n]+)')"#,
            capture_groups: &[1, 2],
        },
        BuiltinRule {
            id: "secret_assignment_unquoted",
            kind: "secret",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:aws_secret_access_key|secret_access_key|client_secret|client-secret|api_secret|api-secret|private_key|private-key|secret_key|secret-key|secret)(?:"|')?[ \t]*[:=][ \t]*([^\s,;"'}\]]+)"#,
            capture_groups: &[1],
        },
        BuiltinRule {
            id: "token_assignment_quoted",
            kind: "token",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:access_token|access-token|refresh_token|refresh-token|id_token|id-token|auth_token|auth-token|session_token|session-token|token)(?:"|')?[ \t]*[:=][ \t]*(?:"([^"\r\n]+)"|'([^'\r\n]+)')"#,
            capture_groups: &[1, 2],
        },
        BuiltinRule {
            id: "token_assignment_unquoted",
            kind: "token",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:access_token|access-token|refresh_token|refresh-token|id_token|id-token|auth_token|auth-token|session_token|session-token|token)(?:"|')?[ \t]*[:=][ \t]*([^\s,;"'}\]]+)"#,
            capture_groups: &[1],
        },
        BuiltinRule {
            id: "api_key_assignment_quoted",
            kind: "api_key",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:x-goog-api-key|x-api-key|api_key|api-key|apikey)(?:"|')?[ \t]*[:=][ \t]*(?:"([^"\r\n]+)"|'([^'\r\n]+)')"#,
            capture_groups: &[1, 2],
        },
        BuiltinRule {
            id: "api_key_assignment_unquoted",
            kind: "api_key",
            pattern: r#"(?i)(?:^|[^A-Za-z0-9_:])(?:"|')?(?:x-goog-api-key|x-api-key|api_key|api-key|apikey)(?:"|')?[ \t]*[:=][ \t]*([^\s,;"'}\]]+)"#,
            capture_groups: &[1],
        },
    ];
    RULES
}

fn overlaps(ranges: &[(usize, usize)], start: usize, end: usize) -> bool {
    ranges
        .iter()
        .any(|(range_start, range_end)| start < *range_end && end > *range_start)
}

fn validate_policy_version(value: &str) -> Result<(), ProviderError> {
    if value.is_empty() || value.len() > 64 {
        return Err(invalid_egress_config(
            "egress policy_version must be 1..=64 bytes",
        ));
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Err(invalid_egress_config(
            "egress policy_version may only contain ASCII letters, digits, '_', '-' and '.'",
        ));
    }
    Ok(())
}

fn validate_identifier(value: &str, label: &str) -> Result<(), ProviderError> {
    if value.is_empty() || value.len() > 64 {
        return Err(invalid_egress_config(format!(
            "egress {label} must be 1..=64 bytes"
        )));
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Err(invalid_egress_config(format!(
            "egress {label} may only contain ASCII letters, digits, '_', '-' and '.'"
        )));
    }
    Ok(())
}

fn parse_replacement_format(format: &str) -> Result<Vec<FormatPart>, ProviderError> {
    if format.is_empty() || format.len() > 256 {
        return Err(invalid_egress_config(
            "egress replacement_format must be 1..=256 bytes",
        ));
    }
    let bytes = format.as_bytes();
    let mut parts = Vec::new();
    let mut index = 0usize;
    let mut has_digest = false;
    while index < bytes.len() {
        if bytes[index] == b'{' {
            let Some(relative_end) = bytes[index + 1..].iter().position(|byte| *byte == b'}')
            else {
                return Err(invalid_egress_config(
                    "egress replacement_format has an unclosed variable",
                ));
            };
            let end = index + 1 + relative_end;
            let token = &format[index + 1..end];
            let part = match token {
                "kind" => FormatPart::Kind,
                "digest" => {
                    has_digest = true;
                    FormatPart::Digest
                }
                "policy_version" => FormatPart::PolicyVersion,
                _ => {
                    return Err(invalid_egress_config(
                        "egress replacement_format contains an unsupported variable",
                    ));
                }
            };
            parts.push(part);
            index = end + 1;
        } else if bytes[index] == b'}' {
            return Err(invalid_egress_config(
                "egress replacement_format has an unexpected '}'",
            ));
        } else {
            let start = index;
            while index < bytes.len() && bytes[index] != b'{' && bytes[index] != b'}' {
                index += 1;
            }
            parts.push(FormatPart::Literal(format[start..index].to_string()));
        }
    }
    if !has_digest {
        return Err(invalid_egress_config(
            "egress replacement_format must contain {digest}",
        ));
    }
    Ok(parts)
}

fn build_placeholder_regex(parts: &[FormatPart]) -> Result<Regex, ProviderError> {
    let mut pattern = String::new();
    for part in parts {
        match part {
            FormatPart::Literal(literal) => pattern.push_str(&regex::escape(literal)),
            FormatPart::Kind => pattern.push_str("[A-Za-z0-9_.-]+"),
            FormatPart::Digest => pattern.push_str("[0-9a-f]+"),
            FormatPart::PolicyVersion => pattern.push_str("[A-Za-z0-9_.-]+"),
        }
    }
    Regex::new(&pattern).map_err(|_| egress_error("failed to compile egress placeholder pattern"))
}

fn render_placeholder(
    parts: &[FormatPart],
    kind: &str,
    digest: &str,
    policy_version: &str,
) -> String {
    let mut output = String::new();
    for part in parts {
        match part {
            FormatPart::Literal(literal) => output.push_str(literal),
            FormatPart::Kind => output.push_str(kind),
            FormatPart::Digest => output.push_str(digest),
            FormatPart::PolicyVersion => output.push_str(policy_version),
        }
    }
    output
}

fn invalid_egress_config(message: impl Into<String>) -> ProviderError {
    ProviderError::new(ProviderErrorCode::InvalidConfig, message)
}

fn egress_error(message: impl Into<String>) -> ProviderError {
    ProviderError::new(ProviderErrorCode::EgressFailed, message)
}

fn policy_meta_key(policy_fingerprint: &str) -> String {
    format!("{EGRESS_STORAGE_KEY_PREFIX}policy/{policy_fingerprint}/meta")
}

fn map_key(policy_fingerprint: &str, scope_fingerprint: &str, lookup_fingerprint: &str) -> String {
    format!(
        "{EGRESS_STORAGE_KEY_PREFIX}map/{policy_fingerprint}/{scope_fingerprint}/{lookup_fingerprint}"
    )
}

fn claim_storage_key(placeholder: &str) -> String {
    format!(
        "{EGRESS_STORAGE_KEY_PREFIX}claim/{}",
        sha256_hex(placeholder.as_bytes())
    )
}

fn decode_mapping(bytes: &[u8]) -> Result<MappingRecord, ProviderError> {
    serde_json::from_slice(bytes).map_err(|_| egress_error("egress mapping record is corrupt"))
}

fn decode_claim(bytes: &[u8]) -> Result<ClaimRecord, ProviderError> {
    serde_json::from_slice(bytes).map_err(|_| egress_error("egress claim record is corrupt"))
}

/// SHA-256 hex digest used for policy fingerprints and diagnostics.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut normalized_key = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        normalized_key[..digest.len()].copy_from_slice(&digest);
    } else {
        normalized_key[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK_SIZE];
    let mut outer_pad = [0x5cu8; BLOCK_SIZE];
    for index in 0..BLOCK_SIZE {
        inner_pad[index] ^= normalized_key[index];
        outer_pad[index] ^= normalized_key[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    let digest = outer.finalize();
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SECRET: &str = concat!("sk-test-", "1234567890abcdef");

    fn config() -> EgressConfig {
        EgressConfig {
            enabled: true,
            policy_version: "test-v1".into(),
            session_scope: "session-a".into(),
            salt: Some(SecretString::new("test-salt")),
            ..EgressConfig::default()
        }
    }

    fn make_gateway(config: &EgressConfig, store: Arc<MemoryEgressStore>) -> EgressGateway {
        EgressGateway::new(config, Some(store)).unwrap()
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vector() {
        let digest = hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog");
        assert_eq!(
            hex_encode(&digest),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn literal_custom_allowlist_and_replacement_format_are_external() {
        let mut cfg = config();
        cfg.literal_terms = vec!["AcmeSecretTerm".into()];
        cfg.custom_rules = vec![EgressCustomRule {
            id: "ticket".into(),
            pattern: r"TICKET-[0-9]{4}".into(),
            kind: Some("ticket".into()),
            capture_group: None,
            case_sensitive: None,
            enabled: true,
        }];
        cfg.allowlist = vec!["TICKET-0000".into()];
        cfg.replacement_format = "<{kind}:{digest}>".into();
        let store = Arc::new(MemoryEgressStore::new());
        let gateway = make_gateway(&cfg, Arc::clone(&store));
        let (text, count) = gateway
            .redact_text("term AcmeSecretTerm ticket TICKET-1234 allowed TICKET-0000")
            .unwrap();
        assert_eq!(count, 2);
        assert!(!text.contains("AcmeSecretTerm"));
        assert!(!text.contains("TICKET-1234"));
        assert!(text.contains("TICKET-0000"));
        assert!(text.contains("<literal:"));
        assert!(text.contains("<ticket:"));
    }

    #[test]
    fn matching_case_sensitivity_is_explicit_and_stable() {
        let mut cfg = config();
        cfg.literal_terms = vec!["MixedCaseSecret".into()];
        cfg.matching.case_sensitive = false;
        let store = Arc::new(MemoryEgressStore::new());
        let gateway = make_gateway(&cfg, Arc::clone(&store));
        let (text, count) = gateway.redact_text("mixedcasesecret").unwrap();
        assert_eq!(count, 1);
        assert!(!text.contains("mixedcasesecret"));

        let mut sensitive = config();
        sensitive.literal_terms = vec!["MixedCaseSecret".into()];
        let gateway = make_gateway(&sensitive, store);
        let (text, count) = gateway.redact_text("mixedcasesecret").unwrap();
        assert_eq!(count, 0);
        assert_eq!(text, "mixedcasesecret");
    }

    #[test]
    fn policy_change_changes_fingerprint_and_placeholder_while_keeping_old_mapping() {
        let store = Arc::new(MemoryEgressStore::new());
        let first = config();
        let gateway_a = make_gateway(&first, Arc::clone(&store));
        let (placeholder_a, _) = gateway_a.redact_text(TEST_SECRET).unwrap();
        let fp_a = gateway_a.policy_fingerprint().unwrap().to_string();

        let mut second = first.clone();
        second.policy_version = "test-v2".into();
        let gateway_b = make_gateway(&second, Arc::clone(&store));
        let (placeholder_b, _) = gateway_b.redact_text(TEST_SECRET).unwrap();
        assert_ne!(placeholder_a, placeholder_b);
        assert_ne!(fp_a, gateway_b.policy_fingerprint().unwrap());
        assert!(store.snapshot().keys().any(|key| key.contains(&fp_a)));
        assert!(store
            .snapshot()
            .keys()
            .any(|key| key.contains(gateway_b.policy_fingerprint().unwrap())));
    }

    #[test]
    fn repeated_and_idempotent_redaction_is_byte_stable() {
        let store = Arc::new(MemoryEgressStore::new());
        let gateway = make_gateway(&config(), store);
        let body =
            br#"{"messages":[{"role":"user","content":"password=hunter2 Bearer abcdefghijk"}]}"#;
        let (first, diagnostics) = gateway.apply_to_body(body).unwrap();
        assert_eq!(diagnostics.redacted_count, 2);
        let (second, diagnostics) = gateway.apply_to_body(&first).unwrap();
        assert_eq!(first, second);
        assert_eq!(diagnostics.redacted_count, 0);
        assert!(!String::from_utf8_lossy(&first).contains("hunter2"));
        assert!(!String::from_utf8_lossy(&first).contains("abcdefghijk"));
    }

    #[test]
    fn storage_contains_no_plaintext_and_concurrent_first_hash_is_single_mapping() {
        let store = Arc::new(MemoryEgressStore::new());
        let cfg = config();
        let gateway = Arc::new(make_gateway(&cfg, Arc::clone(&store)));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let gateway = Arc::clone(&gateway);
            handles.push(std::thread::spawn(move || {
                gateway
                    .redact_text("password=hunter2-concurrent")
                    .unwrap()
                    .0
            }));
        }
        let results = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert!(results.iter().all(|value| value == &results[0]));
        let snapshot = store.snapshot();
        let map_keys = snapshot
            .keys()
            .filter(|key| key.contains("/map/"))
            .collect::<Vec<_>>();
        assert_eq!(map_keys.len(), 1);
        for payload in snapshot.values() {
            let text = String::from_utf8_lossy(payload);
            assert!(!text.contains("hunter2-concurrent"));
            assert!(!text.contains("hunter2"));
        }
    }

    #[test]
    fn placeholder_collision_is_detected_and_handled() {
        let store = Arc::new(MemoryEgressStore::new());
        let cfg = config();
        let gateway = make_gateway(&cfg, Arc::clone(&store));
        let policy = gateway.inner.as_ref().unwrap();
        let primary = policy.hmac_hex(
            "fingerprint-v1",
            &[
                &policy.policy_fingerprint,
                &policy.scope_fingerprint,
                "api_key",
                TEST_SECRET,
            ],
        );
        let digest = policy.hmac_hex(
            "placeholder-v1",
            &[
                &policy.policy_fingerprint,
                &policy.scope_fingerprint,
                "api_key",
                &primary,
                "0",
            ],
        );
        let digest = digest[..PLACEHOLDER_DIGEST_HEX_CHARS].to_string();
        let first_placeholder = render_placeholder(
            &policy.format_parts,
            "api_key",
            &digest,
            &policy.info.policy_version,
        );
        let other = ClaimRecord {
            schema: 1,
            policy_fingerprint: "other-policy".into(),
            scope_fingerprint: "other-scope".into(),
            primary_fingerprint: "other-fingerprint".into(),
            collision_check: "other-collision".into(),
            kind: "api_key".into(),
            placeholder: first_placeholder.clone(),
        };
        store
            .put(
                &claim_storage_key(&first_placeholder),
                &serde_json::to_vec(&other).unwrap(),
            )
            .unwrap();
        let (next, _) = gateway.redact_text(TEST_SECRET).unwrap();
        assert_ne!(first_placeholder, next);
        assert!(next.contains("api_key"));
    }

    #[test]
    fn fingerprint_collision_is_detected_and_preserves_existing_mapping() {
        let store = Arc::new(MemoryEgressStore::new());
        let cfg = config();
        let gateway = make_gateway(&cfg, Arc::clone(&store));
        let policy = gateway.inner.as_ref().unwrap();
        let primary = policy.hmac_hex(
            "fingerprint-v1",
            &[
                &policy.policy_fingerprint,
                &policy.scope_fingerprint,
                "api_key",
                TEST_SECRET,
            ],
        );
        let key = map_key(
            &policy.policy_fingerprint,
            &policy.scope_fingerprint,
            &primary,
        );
        let existing = MappingRecord {
            schema: 1,
            primary_fingerprint: primary.clone(),
            collision_check: "other-collision".into(),
            kind: "api_key".into(),
            placeholder: "[REDACTED:api_key:0000000000000000]".into(),
            policy_version: policy.info.policy_version.clone(),
            policy_fingerprint: policy.policy_fingerprint.clone(),
            scope_fingerprint: policy.scope_fingerprint.clone(),
            slot: 0,
        };
        store
            .put(&key, &serde_json::to_vec(&existing).unwrap())
            .unwrap();
        let (placeholder, _) = gateway.redact_text(TEST_SECRET).unwrap();
        assert_ne!(placeholder, existing.placeholder);
        let snapshot = store.snapshot();
        assert_eq!(
            serde_json::from_slice::<MappingRecord>(&snapshot[&key]).unwrap(),
            existing
        );
    }

    #[test]
    fn debug_and_errors_redact_external_terms_and_patterns() {
        let mut cfg = config();
        cfg.literal_terms = vec!["SUPER_SECRET_TERM".into()];
        cfg.allowlist = vec!["ALLOWED_TERM".into()];
        cfg.custom_rules = vec![EgressCustomRule {
            id: "bad".into(),
            pattern: "SUPER_SECRET_PATTERN[".into(),
            kind: None,
            capture_group: None,
            case_sensitive: None,
            enabled: true,
        }];
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("SUPER_SECRET_TERM"));
        assert!(!debug.contains("ALLOWED_TERM"));
        assert!(!debug.contains("SUPER_SECRET_PATTERN"));
        let error = EgressGateway::new(&cfg, Some(Arc::new(MemoryEgressStore::new()))).unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::InvalidConfig);
        assert!(!error.message.contains("SUPER_SECRET_TERM"));
        assert!(!error.message.contains("SUPER_SECRET_PATTERN"));
    }

    struct FailingStore;

    impl EgressStore for FailingStore {
        fn get(&self, _key: &str) -> Result<Option<Vec<u8>>, ProviderError> {
            Err(egress_error("storage down"))
        }

        fn put(&self, _key: &str, _value: &[u8]) -> Result<(), ProviderError> {
            Err(egress_error("storage down"))
        }

        fn list(&self, _prefix: &str) -> Result<Vec<String>, ProviderError> {
            Err(egress_error("storage down"))
        }
    }

    #[test]
    fn enabled_without_storage_fails_explicitly() {
        let error = EgressGateway::new(&config(), None).unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::EgressFailed);
        assert!(error.message.contains("storage"));

        let gateway = EgressGateway::new(&config(), Some(Arc::new(FailingStore))).unwrap();
        let error = gateway.ensure_ready().unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::EgressFailed);
        let error = gateway.redact_text("password=hunter2").unwrap_err();
        assert_eq!(error.code, ProviderErrorCode::EgressFailed);
        assert!(!error.message.contains("hunter2"));
    }
}
