use agent_contracts::{ContextEntry, ContextRole, ContextSummary};
use serde::{Deserialize, Serialize};

use crate::error::ContextError;

pub const DEFAULT_MAX_ENTRIES: usize = 24;
pub const DEFAULT_MAX_CHARS: usize = 8_192;
pub const DEFAULT_RETAIN_RECENT: usize = 8;
pub const SUMMARY_STRATEGY: &str = "extractive-v1";

const MAX_SUMMARY_EXCERPTS: usize = 16;
const EXCERPT_MAX_CHARS: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionPolicy {
    pub max_entries: usize,
    pub max_chars: usize,
    pub retain_recent: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_chars: DEFAULT_MAX_CHARS,
            retain_recent: DEFAULT_RETAIN_RECENT,
        }
    }
}

impl CompactionPolicy {
    pub fn validate(&self) -> Result<(), ContextError> {
        if self.retain_recent == 0 {
            return Err(ContextError::InvalidRequest(
                "compaction retain_recent must be at least 1".into(),
            ));
        }
        if self.max_entries <= self.retain_recent {
            return Err(ContextError::InvalidRequest(format!(
                "compaction max_entries ({}) must be greater than retain_recent ({})",
                self.max_entries, self.retain_recent
            )));
        }
        if self.max_chars == 0 {
            return Err(ContextError::InvalidRequest(
                "compaction max_chars must be at least 1".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn should_compact(&self, entries: &[ContextEntry]) -> bool {
        if entries.len() > self.max_entries {
            return true;
        }
        entries
            .iter()
            .map(|entry| entry.content.chars().count())
            .sum::<usize>()
            > self.max_chars
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoleCounts {
    pub system: usize,
    pub user: usize,
    pub assistant: usize,
    pub tool: usize,
}

impl RoleCounts {
    fn increment(&mut self, role: ContextRole) {
        match role {
            ContextRole::System => self.system += 1,
            ContextRole::User => self.user += 1,
            ContextRole::Assistant => self.assistant += 1,
            ContextRole::Tool => self.tool += 1,
        }
    }

    fn total(&self) -> usize {
        self.system + self.user + self.assistant + self.tool
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SummaryExcerpt {
    pub sequence: u64,
    pub role: ContextRole,
    pub excerpt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredSummary {
    pub strategy: String,
    pub covered_from_sequence: u64,
    pub covered_through_sequence: u64,
    pub compacted_entries: usize,
    pub role_counts: RoleCounts,
    pub excerpts: Vec<SummaryExcerpt>,
    pub omitted_excerpts: usize,
}

impl StoredSummary {
    pub(crate) fn extend(
        previous: Option<&StoredSummary>,
        entries: &[ContextEntry],
    ) -> Result<Self, ContextError> {
        if entries.is_empty() {
            return Err(ContextError::InvalidRequest(
                "cannot compact an empty entry range".into(),
            ));
        }

        if let Some(previous) = previous {
            if entries[0].sequence <= previous.covered_through_sequence {
                return Err(ContextError::CorruptState(format!(
                    "compacted entries overlap previous summary covered_through {}",
                    previous.covered_through_sequence
                )));
            }
        }

        let mut summary = match previous {
            Some(previous) => {
                previous.validate()?;
                previous.clone()
            }
            None => Self {
                strategy: SUMMARY_STRATEGY.to_string(),
                covered_from_sequence: entries[0].sequence,
                covered_through_sequence: entries[0].sequence,
                compacted_entries: 0,
                role_counts: RoleCounts::default(),
                excerpts: Vec::new(),
                omitted_excerpts: 0,
            },
        };

        if summary.strategy != SUMMARY_STRATEGY {
            return Err(ContextError::UnsupportedVersion(0));
        }

        summary.covered_through_sequence = entries
            .last()
            .map(|entry| entry.sequence)
            .ok_or_else(|| ContextError::InvalidRequest("cannot compact empty entries".into()))?;
        summary.compacted_entries += entries.len();
        for entry in entries {
            summary.role_counts.increment(entry.role);
            summary.excerpts.push(SummaryExcerpt {
                sequence: entry.sequence,
                role: entry.role,
                excerpt: excerpt(&entry.content),
            });
        }
        if summary.excerpts.len() > MAX_SUMMARY_EXCERPTS {
            let excess = summary.excerpts.len() - MAX_SUMMARY_EXCERPTS;
            summary.excerpts.drain(..excess);
        }
        summary.omitted_excerpts = summary
            .compacted_entries
            .saturating_sub(summary.excerpts.len());
        summary.validate()?;
        Ok(summary)
    }

    pub(crate) fn validate(&self) -> Result<(), ContextError> {
        if self.strategy != SUMMARY_STRATEGY {
            return Err(ContextError::CorruptState(format!(
                "unsupported summary strategy '{}'",
                self.strategy
            )));
        }
        if self.compacted_entries == 0 {
            return Err(ContextError::CorruptState(
                "summary must cover at least one entry".into(),
            ));
        }
        if self.covered_from_sequence == 0
            || self.covered_through_sequence < self.covered_from_sequence
        {
            return Err(ContextError::CorruptState(format!(
                "invalid summary sequence range {}..={}",
                self.covered_from_sequence, self.covered_through_sequence
            )));
        }
        let span = self
            .covered_through_sequence
            .checked_sub(self.covered_from_sequence)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| ContextError::CorruptState("summary sequence span overflow".into()))?;
        if self.compacted_entries as u64 > span {
            return Err(ContextError::CorruptState(format!(
                "summary compacted_entries {} exceeds sequence span {}",
                self.compacted_entries, span
            )));
        }
        if self.role_counts.total() != self.compacted_entries {
            return Err(ContextError::CorruptState(format!(
                "summary role counts {} do not match compacted_entries {}",
                self.role_counts.total(),
                self.compacted_entries
            )));
        }
        if self.excerpts.len() > MAX_SUMMARY_EXCERPTS {
            return Err(ContextError::CorruptState(format!(
                "summary has too many excerpts: {}",
                self.excerpts.len()
            )));
        }
        if self.omitted_excerpts != self.compacted_entries.saturating_sub(self.excerpts.len()) {
            return Err(ContextError::CorruptState(
                "summary omitted_excerpts does not match excerpt count".into(),
            ));
        }
        let mut previous_sequence = 0;
        for excerpt in &self.excerpts {
            if excerpt.sequence < self.covered_from_sequence
                || excerpt.sequence > self.covered_through_sequence
                || excerpt.sequence <= previous_sequence
            {
                return Err(ContextError::CorruptState(format!(
                    "summary excerpt sequence {} is out of range or order",
                    excerpt.sequence
                )));
            }
            if excerpt.excerpt.is_empty() {
                return Err(ContextError::CorruptState(
                    "summary excerpt must not be empty".into(),
                ));
            }
            previous_sequence = excerpt.sequence;
        }
        Ok(())
    }

    pub(crate) fn render(&self, session_id: &str) -> String {
        let mut content = String::new();
        content.push_str(&format!("[compacted context {}]\n", self.strategy));
        content.push_str(&format!(
            "session={} covered_sequences={}..={} compacted_entries={} roles=system:{},user:{},assistant:{},tool:{}\n",
            session_id,
            self.covered_from_sequence,
            self.covered_through_sequence,
            self.compacted_entries,
            self.role_counts.system,
            self.role_counts.user,
            self.role_counts.assistant,
            self.role_counts.tool,
        ));
        for excerpt in &self.excerpts {
            content.push_str(&format!(
                "#{} {}: {}\n",
                excerpt.sequence,
                role_name(excerpt.role),
                excerpt.excerpt
            ));
        }
        if self.omitted_excerpts > 0 {
            content.push_str(&format!(
                "(+{} earlier entries omitted from excerpts; see covered_sequences range)\n",
                self.omitted_excerpts
            ));
        }
        content.trim_end().to_string()
    }

    pub(crate) fn to_public(&self, session_id: &str) -> ContextSummary {
        ContextSummary {
            session_id: session_id.to_string(),
            strategy: self.strategy.clone(),
            covered_from_sequence: self.covered_from_sequence,
            covered_through_sequence: self.covered_through_sequence,
            compacted_entries: self.compacted_entries,
            content: self.render(session_id),
        }
    }
}

pub(crate) fn role_name(role: ContextRole) -> &'static str {
    match role {
        ContextRole::System => "system",
        ContextRole::User => "user",
        ContextRole::Assistant => "assistant",
        ContextRole::Tool => "tool",
    }
}

fn excerpt(content: &str) -> String {
    let normalized = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return "<empty>".to_string();
    }
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() > EXCERPT_MAX_CHARS {
        let mut truncated: String = chars[..EXCERPT_MAX_CHARS].iter().collect();
        truncated.push_str("...");
        truncated
    } else {
        normalized
    }
}
