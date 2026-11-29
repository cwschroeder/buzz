//! NIP-TL channel task and decision leases — wire codec, strict validators,
//! DAG cycle detection, and pure CAS state-machine checks.
//!
//! Phase 1 defines and validates the inert wire format and state transitions
//! only. Relays reject [`KIND_TASK_CREATE`](crate::kind::KIND_TASK_CREATE)
//! through [`KIND_TASK_UPDATE`](crate::kind::KIND_TASK_UPDATE) and client-signed
//! [`KIND_TASK_HEAD`](crate::kind::KIND_TASK_HEAD) until the transactional CAS
//! handler is enabled. See `docs/nips/NIP-TL.md`.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use nostr::{Event, EventId, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

use crate::kind::{
    event_kind_u32, is_task_command_kind, KIND_TASK_CLAIM, KIND_TASK_CREATE, KIND_TASK_HEAD,
    KIND_TASK_RELEASE, KIND_TASK_RENEW, KIND_TASK_TRANSITION, KIND_TASK_UPDATE,
};

/// Minimum allowed lease duration in seconds (5 minutes).
pub const MIN_LEASE_SECONDS: u64 = 300;
/// Maximum allowed lease duration in seconds (7 days).
pub const MAX_LEASE_SECONDS: u64 = 604_800;
/// Maximum UTF-8 byte length of the JSON `content` payload.
pub const MAX_CONTENT_BYTES: usize = 8_192;
/// Maximum UTF-8 byte length of a task or decision title.
pub const MAX_TITLE_BYTES: usize = 256;
/// Maximum UTF-8 byte length of summary, blocker, question, answer, or reason text.
pub const MAX_TEXT_FIELD_BYTES: usize = 1_000;
/// Maximum UTF-8 byte length of a merge-request or artifact URL.
pub const MAX_URL_BYTES: usize = 2_048;
/// Maximum number of `dep` tags on one task.
pub const MAX_DEPS: usize = 16;
/// Maximum number of `label` tags on one task or decision.
pub const MAX_LABELS: usize = 8;
/// Maximum number of decision options.
pub const MAX_OPTIONS: usize = 5;
/// Maximum length of a `<task-id>` slug.
pub const MAX_TASK_ID_LEN: usize = 64;
/// Maximum length of an external `ref` key.
pub const MAX_REF_LEN: usize = 128;
/// Maximum length of a `label` tag value.
pub const MAX_LABEL_LEN: usize = 32;
/// Maximum depth/nodes visited during DAG cycle checks (defensive bound).
pub const MAX_CYCLE_VISITS: usize = 1_024;
/// Largest generation representable exactly across JSON implementations.
pub const MAX_SAFE_GENERATION: u64 = (1_u64 << 53) - 1;

/// Errors produced while validating NIP-TL events or state transitions.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TaskLeaseError {
    /// Event kind is not a recognized NIP-TL kind for the requested operation.
    #[error("invalid NIP-TL kind: {0}")]
    InvalidKind(u32),
    /// One or more required or optional tags are missing, duplicated, or malformed.
    #[error("invalid NIP-TL tag: {0}")]
    InvalidTag(String),
    /// The JSON content payload is malformed, oversized, or semantically invalid.
    #[error("invalid NIP-TL payload: {0}")]
    InvalidPayload(String),
    /// CAS generation or predecessor head does not match the current head.
    #[error("CAS conflict: {0}")]
    CasConflict(String),
    /// The requested state transition violates NIP-TL lifecycle or ownership rules.
    #[error("invalid transition: {0}")]
    InvalidTransition(String),
    /// Adding or updating dependencies would create a cycle in the channel task DAG.
    #[error("dependency cycle detected involving task '{0}'")]
    CycleDetected(String),
}

/// Discriminator for NIP-TL items sharing the channel coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemType {
    /// A claimable work unit with optional lease and dependencies.
    Task,
    /// A channel decision awaiting resolution or supersession.
    Decision,
}

impl ItemType {
    /// Canonical lowercase wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Decision => "decision",
        }
    }

    /// Parse from wire string.
    pub fn parse(value: &str) -> Result<Self, TaskLeaseError> {
        match value {
            "task" => Ok(Self::Task),
            "decision" => Ok(Self::Decision),
            other => Err(TaskLeaseError::InvalidTag(format!(
                "unknown item type '{other}' (expected 'task' or 'decision')"
            ))),
        }
    }
}

/// Lifecycle state of a `type = "task"` head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    /// Ready to be claimed once dependencies are `done`.
    Open,
    /// Held by `holder` until `lease_until`.
    Claimed,
    /// Waiting on external input or dependency resolution.
    Blocked,
    /// Implementation ready for review (typically carrying `mr_url`).
    Review,
    /// Completed and verified (terminal).
    Done,
    /// Cancelled without completion (terminal).
    Cancelled,
}

impl TaskStatus {
    /// Canonical wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Claimed => "claimed",
            Self::Blocked => "blocked",
            Self::Review => "review",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse from wire string.
    pub fn parse(value: &str) -> Result<Self, TaskLeaseError> {
        match value {
            "open" => Ok(Self::Open),
            "claimed" => Ok(Self::Claimed),
            "blocked" => Ok(Self::Blocked),
            "review" => Ok(Self::Review),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(TaskLeaseError::InvalidTag(format!(
                "unknown task status '{other}'"
            ))),
        }
    }

    /// Returns `true` if no further state transitions are permitted.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

/// Lifecycle state of a `type = "decision"` head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionStatus {
    /// Awaiting a decision.
    Open,
    /// Decided with a recorded answer (terminal).
    Answered,
    /// Superseded by newer events such as an already-merged PR (terminal).
    Superseded,
    /// Withdrawn without action (terminal).
    Withdrawn,
}

impl DecisionStatus {
    /// Canonical wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Superseded => "superseded",
            Self::Withdrawn => "withdrawn",
        }
    }

    /// Parse from wire string.
    pub fn parse(value: &str) -> Result<Self, TaskLeaseError> {
        match value {
            "open" => Ok(Self::Open),
            "answered" => Ok(Self::Answered),
            "superseded" => Ok(Self::Superseded),
            "withdrawn" => Ok(Self::Withdrawn),
            other => Err(TaskLeaseError::InvalidTag(format!(
                "unknown decision status '{other}'"
            ))),
        }
    }

    /// Returns `true` if no further state transitions are permitted.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Answered | Self::Superseded | Self::Withdrawn)
    }
}

/// Unified typed status bound to an [`ItemType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    /// Status of a task item.
    Task(TaskStatus),
    /// Status of a decision item.
    Decision(DecisionStatus),
}

impl ItemStatus {
    /// Parse status string according to `item_type`.
    pub fn parse(item_type: ItemType, value: &str) -> Result<Self, TaskLeaseError> {
        match item_type {
            ItemType::Task => Ok(Self::Task(TaskStatus::parse(value)?)),
            ItemType::Decision => Ok(Self::Decision(DecisionStatus::parse(value)?)),
        }
    }

    /// Canonical wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task(s) => s.as_str(),
            Self::Decision(s) => s.as_str(),
        }
    }

    /// Returns `true` for terminal states.
    pub const fn is_terminal(self) -> bool {
        match self {
            Self::Task(s) => s.is_terminal(),
            Self::Decision(s) => s.is_terminal(),
        }
    }
}

/// Optional work-shape hint for a task payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskShape {
    /// Investigation or research task without repository mutation.
    Scout,
    /// Implementation task producing a patch or merge request.
    Ship,
    /// Code or design review task.
    Review,
    /// Operational or deployment check.
    Ops,
}

/// Structured JSON payload for `type = "task"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPayload {
    /// Concise human-readable title (1..=256 bytes).
    pub title: String,
    /// Optional work shape (`scout`, `ship`, `review`, `ops`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<TaskShape>,
    /// Optional concise scope description (<= 1000 bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Optional merge request or pull request URL (http/https only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mr_url: Option<String>,
    /// Concrete blocker explanation (required when transitioning to `blocked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    /// Forward-compatible namespaced extension map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<HashMap<String, Value>>,
}

/// Structured JSON payload for `type = "decision"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionPayload {
    /// Concise human-readable title (1..=256 bytes).
    pub title: String,
    /// The concrete question to decide (1..=1000 bytes).
    pub question: String,
    /// 1 to 5 bounded decision options.
    pub options: Vec<String>,
    /// Chosen answer (required when `status == answered`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Rationale (required when `status == superseded | withdrawn`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Forward-compatible namespaced extension map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<HashMap<String, Value>>,
}

/// Validated JSON payload bound to [`ItemType`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemPayload {
    /// Task payload.
    Task(TaskPayload),
    /// Decision payload.
    Decision(DecisionPayload),
}

/// Validated parsed view of a relay-signed `kind:39010` canonical head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskHead {
    /// Event ID of this canonical head event.
    pub event_id: EventId,
    /// Channel UUID from the `h` tag.
    pub channel_id: Uuid,
    /// Channel-local task or decision slug.
    pub task_id: String,
    /// Task or decision discriminator.
    pub item_type: ItemType,
    /// Monotonic CAS generation (`>= 1`).
    pub generation: u64,
    /// Previous `kind:39010` head event ID (`None` iff `generation == 1`).
    pub prev: Option<EventId>,
    /// Current lifecycle status.
    pub status: ItemStatus,
    /// Event ID of the member-signed command that produced this head.
    pub cmd_id: EventId,
    /// Pubkey of the acting member who signed `cmd_id`.
    pub actor: PublicKey,
    /// Current lease holder (`Some` iff `status == Task(Claimed)`).
    pub holder: Option<PublicKey>,
    /// Verified NIP-OA owner pubkey of `holder`, if attested.
    pub holder_owner: Option<PublicKey>,
    /// Lease expiry timestamp in Unix seconds (`Some` iff `status == Task(Claimed)`).
    pub lease_until: Option<u64>,
    /// Same-channel prerequisite task IDs (0..=16, unique, never self).
    pub deps: Vec<String>,
    /// Optional external reference key (e.g. `mr:repo!42`).
    pub external_ref: Option<String>,
    /// Optional linked `kind:9` lifecycle thread root event ID.
    pub thread_root: Option<EventId>,
    /// Optional filter labels (0..=8, unique).
    pub labels: Vec<String>,
    /// Original creator pubkey.
    pub creator: Option<PublicKey>,
    /// Validated structured content payload.
    pub payload: ItemPayload,
}

/// Action encoded by a member-signed NIP-TL command (`9050–9055`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandAction {
    /// `kind:9050` create (`g == 1`).
    Create {
        /// Task or decision discriminator.
        item_type: ItemType,
        /// Initial prerequisite task IDs (task only).
        deps: Vec<String>,
        /// Optional external reference key.
        external_ref: Option<String>,
        /// Optional linked `kind:9` thread root.
        thread_root: Option<EventId>,
        /// Optional filter labels.
        labels: Vec<String>,
        /// Initial structured payload.
        payload: ItemPayload,
    },
    /// `kind:9051` claim task and acquire lease.
    Claim {
        /// Requested lease duration in seconds (`300..=604800`).
        lease_seconds: u64,
        /// Optional takeover flag allowing claim from `blocked`.
        takeover: bool,
    },
    /// `kind:9052` renew active lease held by actor.
    Renew {
        /// Requested new lease duration in seconds (`300..=604800`).
        lease_seconds: u64,
    },
    /// `kind:9053` release active lease back to `open`.
    Release,
    /// `kind:9054` transition lifecycle state.
    Transition {
        /// Target status string (validated against the current head's `ItemType`).
        target_status: String,
        /// Optional updated content JSON (e.g. `mr_url`, `blocker`, `answer`, `reason`).
        raw_content: String,
    },
    /// `kind:9055` update mutable metadata on a non-terminal item.
    Update {
        /// Replacement dependency list (empty when the command omits `dep`).
        deps: Vec<String>,
        /// Replacement external reference (`None` removes it).
        external_ref: Option<String>,
        /// Replacement linked `kind:9` thread root (`None` removes it).
        thread_root: Option<EventId>,
        /// Replacement labels (empty when the command omits `label`).
        labels: Vec<String>,
        /// Replacement content JSON.
        raw_content: String,
    },
}

/// Validated parsed view of a member-signed `9050–9055` command event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCommand {
    /// Command event ID.
    pub event_id: EventId,
    /// Command kind (`9050–9055`).
    pub kind: u32,
    /// Acting member pubkey (`event.pubkey`).
    pub actor: PublicKey,
    /// Target channel UUID from `h` tag.
    pub channel_id: Uuid,
    /// Target task or decision slug.
    pub task_id: String,
    /// Expected next generation (`1` for create, `>= 2` for mutations).
    pub generation: u64,
    /// Expected current `kind:39010` head event ID (`None` for create, `Some` for mutations).
    pub prev: Option<EventId>,
    /// Parsed command-specific payload.
    pub action: CommandAction,
}

/// Construct the canonical `d` tag for a `kind:39010` head: `<channel_uuid>:<task_id>`.
pub fn head_d_tag(channel_id: Uuid, task_id: &str) -> String {
    format!("{channel_id}:{task_id}")
}

/// Validate a channel-local `<task-id>` (`^[a-z0-9][a-z0-9._-]{0,63}$`).
pub fn validate_task_id(value: &str) -> Result<(), TaskLeaseError> {
    if value.is_empty() || value.len() > MAX_TASK_ID_LEN {
        return Err(TaskLeaseError::InvalidTag(format!(
            "task id length must be 1..={MAX_TASK_ID_LEN}"
        )));
    }
    let bytes = value.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(TaskLeaseError::InvalidTag(format!(
            "task id '{value}' must start with lowercase ASCII letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(TaskLeaseError::InvalidTag(format!(
            "task id '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Validate an external `ref` key (`^[A-Za-z0-9][A-Za-z0-9._:/!-]{0,127}$`).
pub fn validate_ref(value: &str) -> Result<(), TaskLeaseError> {
    if value.is_empty() || value.len() > MAX_REF_LEN {
        return Err(TaskLeaseError::InvalidTag(format!(
            "ref length must be 1..={MAX_REF_LEN}"
        )));
    }
    let bytes = value.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(TaskLeaseError::InvalidTag(format!(
            "ref '{value}' must start with an ASCII letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'!' | b'-'))
    {
        return Err(TaskLeaseError::InvalidTag(format!(
            "ref '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Validate a lowercase `label` (`^[a-z0-9][a-z0-9._-]{0,31}$`).
pub fn validate_label(value: &str) -> Result<(), TaskLeaseError> {
    if value.is_empty() || value.len() > MAX_LABEL_LEN {
        return Err(TaskLeaseError::InvalidTag(format!(
            "label length must be 1..={MAX_LABEL_LEN}"
        )));
    }
    let bytes = value.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(TaskLeaseError::InvalidTag(format!(
            "label '{value}' must start with lowercase ASCII letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(TaskLeaseError::InvalidTag(format!(
            "label '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Validate a requested lease duration against `[MIN_LEASE_SECONDS, MAX_LEASE_SECONDS]`.
pub fn validate_lease_seconds(seconds: u64) -> Result<u64, TaskLeaseError> {
    if !(MIN_LEASE_SECONDS..=MAX_LEASE_SECONDS).contains(&seconds) {
        return Err(TaskLeaseError::InvalidTag(format!(
            "lease_seconds {seconds} must be in {MIN_LEASE_SECONDS}..={MAX_LEASE_SECONDS}"
        )));
    }
    Ok(seconds)
}

/// Parse a canonical base-10 unsigned integer (no sign, whitespace, or leading zero except `"0"`).
pub fn parse_canonical_u64(
    value: &str,
    min: u64,
    max: u64,
    field: &str,
) -> Result<u64, TaskLeaseError> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(TaskLeaseError::InvalidTag(format!(
            "malformed {field}: '{value}'"
        )));
    }
    if value.len() > 1 && value.starts_with('0') {
        return Err(TaskLeaseError::InvalidTag(format!(
            "non-canonical leading zero in {field}: '{value}'"
        )));
    }
    let parsed = value
        .parse::<u64>()
        .map_err(|_| TaskLeaseError::InvalidTag(format!("overflow in {field}: '{value}'")))?;
    if parsed < min || parsed > max {
        return Err(TaskLeaseError::InvalidTag(format!(
            "{field} {parsed} out of range {min}..={max}"
        )));
    }
    Ok(parsed)
}

fn validate_http_url(url: &str, field: &str) -> Result<(), TaskLeaseError> {
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "{field} length must be 1..={MAX_URL_BYTES}"
        )));
    }
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url.chars().any(char::is_whitespace)
    {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "{field} must be an http(s) URL without whitespace"
        )));
    }
    Ok(())
}

/// Validate a task JSON payload according to its target status.
pub fn validate_task_payload(raw: &str, status: TaskStatus) -> Result<TaskPayload, TaskLeaseError> {
    if raw.len() > MAX_CONTENT_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "content exceeds {MAX_CONTENT_BYTES} bytes"
        )));
    }
    let payload: TaskPayload = serde_json::from_str(raw)
        .map_err(|e| TaskLeaseError::InvalidPayload(format!("invalid task JSON: {e}")))?;
    if payload.title.trim().is_empty() || payload.title.len() > MAX_TITLE_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "title must be 1..={MAX_TITLE_BYTES} bytes"
        )));
    }
    if let Some(ref summary) = payload.summary {
        if summary.len() > MAX_TEXT_FIELD_BYTES {
            return Err(TaskLeaseError::InvalidPayload(format!(
                "summary exceeds {MAX_TEXT_FIELD_BYTES} bytes"
            )));
        }
    }
    match status {
        TaskStatus::Blocked => {
            match payload.blocker.as_deref() {
                Some(blocker)
                    if !blocker.trim().is_empty() && blocker.len() <= MAX_TEXT_FIELD_BYTES => {}
                _ => {
                    return Err(TaskLeaseError::InvalidPayload(format!(
                        "blocker must be 1..={MAX_TEXT_FIELD_BYTES} bytes when status is 'blocked'"
                    )));
                }
            }
            if payload.mr_url.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "mr_url must be absent when status is 'blocked'".into(),
                ));
            }
        }
        TaskStatus::Review => {
            match payload.mr_url.as_deref() {
                Some(mr_url) => validate_http_url(mr_url, "mr_url")?,
                None => {
                    return Err(TaskLeaseError::InvalidPayload(
                        "mr_url is required when status is 'review'".into(),
                    ));
                }
            }
            if payload.blocker.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "blocker must be absent when status is 'review'".into(),
                ));
            }
        }
        TaskStatus::Done => {
            if let Some(ref mr_url) = payload.mr_url {
                validate_http_url(mr_url, "mr_url")?;
            }
            if payload.blocker.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "blocker must be absent when status is 'done'".into(),
                ));
            }
        }
        TaskStatus::Open | TaskStatus::Claimed | TaskStatus::Cancelled => {
            if payload.mr_url.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "mr_url is permitted only when status is 'review' or 'done'".into(),
                ));
            }
            if payload.blocker.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "blocker is permitted only when status is 'blocked'".into(),
                ));
            }
        }
    }
    Ok(payload)
}

/// Validate a decision JSON payload according to its target status.
pub fn validate_decision_payload(
    raw: &str,
    status: DecisionStatus,
) -> Result<DecisionPayload, TaskLeaseError> {
    if raw.len() > MAX_CONTENT_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "content exceeds {MAX_CONTENT_BYTES} bytes"
        )));
    }
    let payload: DecisionPayload = serde_json::from_str(raw)
        .map_err(|e| TaskLeaseError::InvalidPayload(format!("invalid decision JSON: {e}")))?;
    if payload.title.trim().is_empty() || payload.title.len() > MAX_TITLE_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "title must be 1..={MAX_TITLE_BYTES} bytes"
        )));
    }
    if payload.question.trim().is_empty() || payload.question.len() > MAX_TEXT_FIELD_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "question must be 1..={MAX_TEXT_FIELD_BYTES} bytes"
        )));
    }
    if payload.options.is_empty() || payload.options.len() > MAX_OPTIONS {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "decision must define 1..={MAX_OPTIONS} options"
        )));
    }
    for option in &payload.options {
        if option.trim().is_empty() || option.len() > MAX_TITLE_BYTES {
            return Err(TaskLeaseError::InvalidPayload(format!(
                "decision option must be 1..={MAX_TITLE_BYTES} bytes"
            )));
        }
    }
    match status {
        DecisionStatus::Answered => {
            match payload.answer.as_deref() {
                Some(answer)
                    if !answer.trim().is_empty() && answer.len() <= MAX_TEXT_FIELD_BYTES => {}
                _ => {
                    return Err(TaskLeaseError::InvalidPayload(
                        "answer (1..=1000 bytes) is required when decision status is 'answered'"
                            .into(),
                    ));
                }
            }
            if payload.reason.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "reason is permitted only when decision status is 'superseded' or 'withdrawn'"
                        .into(),
                ));
            }
        }
        DecisionStatus::Superseded | DecisionStatus::Withdrawn => {
            match payload.reason.as_deref() {
                Some(reason)
                    if !reason.trim().is_empty() && reason.len() <= MAX_TEXT_FIELD_BYTES => {}
                _ => {
                    return Err(TaskLeaseError::InvalidPayload(
                        "reason (1..=1000 bytes) is required when decision is superseded or withdrawn"
                            .into(),
                    ));
                }
            }
            if payload.answer.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "answer is permitted only when decision status is 'answered'".into(),
                ));
            }
        }
        DecisionStatus::Open => {
            if payload.answer.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "answer must be absent when decision status is 'open'".into(),
                ));
            }
            if payload.reason.is_some() {
                return Err(TaskLeaseError::InvalidPayload(
                    "reason must be absent when decision status is 'open'".into(),
                ));
            }
        }
    }
    Ok(payload)
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskTransitionPayload {
    #[serde(default)]
    blocker: Option<String>,
    #[serde(default)]
    mr_url: Option<String>,
    #[serde(default)]
    extensions: Option<HashMap<String, Value>>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionTransitionPayload {
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    extensions: Option<HashMap<String, Value>>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskUpdatePayload {
    title: String,
    #[serde(default)]
    extensions: Option<HashMap<String, Value>>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionUpdatePayload {
    title: String,
    question: String,
    options: Vec<String>,
    #[serde(default)]
    extensions: Option<HashMap<String, Value>>,
}

fn validate_empty_object_content(raw: &str) -> Result<(), TaskLeaseError> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|e| TaskLeaseError::InvalidPayload(format!("invalid JSON content: {e}")))?;
    if value
        .as_object()
        .map(|object| object.is_empty())
        .unwrap_or(false)
    {
        Ok(())
    } else {
        Err(TaskLeaseError::InvalidPayload(
            "content must be an empty JSON object '{}'".into(),
        ))
    }
}

fn validate_transition_payload(
    raw: &str,
    item_type: ItemType,
    target_status: &str,
) -> Result<(), TaskLeaseError> {
    if raw.len() > MAX_CONTENT_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "content exceeds {MAX_CONTENT_BYTES} bytes"
        )));
    }
    match item_type {
        ItemType::Task => {
            let status = TaskStatus::parse(target_status)?;
            let payload: TaskTransitionPayload = serde_json::from_str(raw).map_err(|e| {
                TaskLeaseError::InvalidPayload(format!("invalid transition JSON: {e}"))
            })?;
            match status {
                TaskStatus::Blocked => {
                    match payload.blocker.as_deref() {
                        Some(blocker)
                            if !blocker.trim().is_empty()
                                && blocker.len() <= MAX_TEXT_FIELD_BYTES => {}
                        _ => {
                            return Err(TaskLeaseError::InvalidPayload(format!(
                                "blocker must be 1..={MAX_TEXT_FIELD_BYTES} bytes when transitioning to 'blocked'"
                            )));
                        }
                    }
                    if payload.mr_url.is_some() {
                        return Err(TaskLeaseError::InvalidPayload(
                            "mr_url must be absent when transitioning to 'blocked'".into(),
                        ));
                    }
                }
                TaskStatus::Review => {
                    match payload.mr_url.as_deref() {
                        Some(mr_url) => validate_http_url(mr_url, "mr_url")?,
                        None => {
                            return Err(TaskLeaseError::InvalidPayload(
                                "mr_url is required when transitioning to 'review'".into(),
                            ));
                        }
                    }
                    if payload.blocker.is_some() {
                        return Err(TaskLeaseError::InvalidPayload(
                            "blocker must be absent when transitioning to 'review'".into(),
                        ));
                    }
                }
                TaskStatus::Done => {
                    if let Some(ref mr_url) = payload.mr_url {
                        validate_http_url(mr_url, "mr_url")?;
                    }
                    if payload.blocker.is_some() {
                        return Err(TaskLeaseError::InvalidPayload(
                            "blocker must be absent when transitioning to 'done'".into(),
                        ));
                    }
                }
                TaskStatus::Open | TaskStatus::Cancelled => {
                    if payload.mr_url.is_some() || payload.blocker.is_some() {
                        return Err(TaskLeaseError::InvalidPayload(
                            "transition to 'open' or 'cancelled' must not carry mr_url or blocker"
                                .into(),
                        ));
                    }
                }
                TaskStatus::Claimed => {
                    return Err(TaskLeaseError::InvalidTransition(
                        "use claim (9051) or release (9053) for open/claimed".into(),
                    ));
                }
            }
            Ok(())
        }
        ItemType::Decision => {
            let status = DecisionStatus::parse(target_status)?;
            let payload: DecisionTransitionPayload = serde_json::from_str(raw).map_err(|e| {
                TaskLeaseError::InvalidPayload(format!("invalid transition JSON: {e}"))
            })?;
            match status {
                DecisionStatus::Answered => {
                    match payload.answer.as_deref() {
                        Some(answer)
                            if !answer.trim().is_empty()
                                && answer.len() <= MAX_TEXT_FIELD_BYTES => {}
                        _ => {
                            return Err(TaskLeaseError::InvalidPayload(
                                "answer (1..=1000 bytes) is required when transitioning to 'answered'"
                                    .into(),
                            ));
                        }
                    }
                    if payload.reason.is_some() {
                        return Err(TaskLeaseError::InvalidPayload(
                            "reason must be absent when transitioning to 'answered'".into(),
                        ));
                    }
                }
                DecisionStatus::Superseded | DecisionStatus::Withdrawn => {
                    match payload.reason.as_deref() {
                        Some(reason)
                            if !reason.trim().is_empty()
                                && reason.len() <= MAX_TEXT_FIELD_BYTES => {}
                        _ => {
                            return Err(TaskLeaseError::InvalidPayload(
                                "reason (1..=1000 bytes) is required when superseding or withdrawing"
                                    .into(),
                            ));
                        }
                    }
                    if payload.answer.is_some() {
                        return Err(TaskLeaseError::InvalidPayload(
                            "answer must be absent when superseding or withdrawing".into(),
                        ));
                    }
                }
                DecisionStatus::Open => {
                    return Err(TaskLeaseError::InvalidTransition(
                        "decision is already open".into(),
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Validate the full-replacement content for a `9055` task update.
pub fn validate_task_update_payload(raw: &str) -> Result<(), TaskLeaseError> {
    if raw.len() > MAX_CONTENT_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "content exceeds {MAX_CONTENT_BYTES} bytes"
        )));
    }
    let payload: TaskUpdatePayload = serde_json::from_str(raw)
        .map_err(|e| TaskLeaseError::InvalidPayload(format!("invalid task update JSON: {e}")))?;
    if payload.title.trim().is_empty() || payload.title.len() > MAX_TITLE_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "title must be 1..={MAX_TITLE_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Validate the full-replacement content for a `9055` decision update.
pub fn validate_decision_update_payload(raw: &str) -> Result<(), TaskLeaseError> {
    if raw.len() > MAX_CONTENT_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "content exceeds {MAX_CONTENT_BYTES} bytes"
        )));
    }
    let payload: DecisionUpdatePayload = serde_json::from_str(raw).map_err(|e| {
        TaskLeaseError::InvalidPayload(format!("invalid decision update JSON: {e}"))
    })?;
    if payload.title.trim().is_empty() || payload.title.len() > MAX_TITLE_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "title must be 1..={MAX_TITLE_BYTES} bytes"
        )));
    }
    if payload.question.trim().is_empty() || payload.question.len() > MAX_TEXT_FIELD_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "question must be 1..={MAX_TEXT_FIELD_BYTES} bytes"
        )));
    }
    if payload.options.is_empty() || payload.options.len() > MAX_OPTIONS {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "decision must define 1..={MAX_OPTIONS} options"
        )));
    }
    for option in &payload.options {
        if option.trim().is_empty() || option.len() > MAX_TITLE_BYTES {
            return Err(TaskLeaseError::InvalidPayload(format!(
                "decision option must be 1..={MAX_TITLE_BYTES} bytes"
            )));
        }
    }
    Ok(())
}

fn single_tag<'a>(event: &'a Event, name: &str) -> Result<Option<&'a str>, TaskLeaseError> {
    let mut found: Option<&'a str> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some(name) {
            if slice.len() != 2 {
                return Err(TaskLeaseError::InvalidTag(format!(
                    "tag '{name}' must have exactly 2 elements"
                )));
            }
            if found.is_some() {
                return Err(TaskLeaseError::InvalidTag(format!(
                    "duplicate tag '{name}'"
                )));
            }
            found = Some(slice[1].as_str());
        }
    }
    Ok(found)
}

fn require_tag<'a>(event: &'a Event, name: &str) -> Result<&'a str, TaskLeaseError> {
    single_tag(event, name)?
        .ok_or_else(|| TaskLeaseError::InvalidTag(format!("missing required tag '{name}'")))
}

fn reject_unknown_tags(event: &Event, allowed: &[&str]) -> Result<(), TaskLeaseError> {
    for tag in event.tags.iter() {
        let name = tag
            .as_slice()
            .first()
            .map(|value| value.as_str())
            .unwrap_or("");
        if !allowed.contains(&name) {
            return Err(TaskLeaseError::InvalidTag(format!("unknown tag '{name}'")));
        }
    }
    Ok(())
}

/// Validate the optional NIP-OA `auth` tag carried by a command event.
///
/// The relay verifies the attestation during ingest; this codec only rejects
/// malformed tags so a command cannot be accepted with an unusable credential.
fn validate_auth_tag(event: &Event) -> Result<(), TaskLeaseError> {
    let mut seen = false;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("auth") {
            continue;
        }
        if seen {
            return Err(TaskLeaseError::InvalidTag("duplicate tag 'auth'".into()));
        }
        seen = true;
        if slice.len() != 4 {
            return Err(TaskLeaseError::InvalidTag(
                "tag 'auth' must have exactly 4 elements".into(),
            ));
        }
        parse_pubkey_tag(slice[1].as_str(), "auth owner")?;
        let signature = slice[3].as_str();
        if signature.len() != 128
            || !signature
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(TaskLeaseError::InvalidTag(
                "auth signature must be 128 lowercase hex chars".into(),
            ));
        }
    }
    Ok(())
}

fn collect_deps(event: &Event, self_task_id: &str) -> Result<Vec<String>, TaskLeaseError> {
    let mut deps = Vec::new();
    let mut seen = HashSet::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("dep") {
            continue;
        }
        if slice.len() != 2 {
            return Err(TaskLeaseError::InvalidTag(
                "tag 'dep' must have exactly 2 elements".into(),
            ));
        }
        let dep = slice[1].as_str();
        validate_task_id(dep)?;
        if dep == self_task_id {
            return Err(TaskLeaseError::CycleDetected(self_task_id.to_string()));
        }
        if !seen.insert(dep.to_string()) {
            return Err(TaskLeaseError::InvalidTag(format!("duplicate dep '{dep}'")));
        }
        if deps.len() >= MAX_DEPS {
            return Err(TaskLeaseError::InvalidTag(format!(
                "too many dep tags (max {MAX_DEPS})"
            )));
        }
        deps.push(dep.to_string());
    }
    Ok(deps)
}

fn collect_labels(event: &Event) -> Result<Vec<String>, TaskLeaseError> {
    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("label") {
            continue;
        }
        if slice.len() != 2 {
            return Err(TaskLeaseError::InvalidTag(
                "tag 'label' must have exactly 2 elements".into(),
            ));
        }
        let label = slice[1].as_str();
        validate_label(label)?;
        if !seen.insert(label.to_string()) {
            return Err(TaskLeaseError::InvalidTag(format!(
                "duplicate label '{label}'"
            )));
        }
        if labels.len() >= MAX_LABELS {
            return Err(TaskLeaseError::InvalidTag(format!(
                "too many label tags (max {MAX_LABELS})"
            )));
        }
        labels.push(label.to_string());
    }
    Ok(labels)
}

fn parse_event_id_tag(value: &str, name: &str) -> Result<EventId, TaskLeaseError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(TaskLeaseError::InvalidTag(format!(
            "tag '{name}' must be 64 lowercase hex chars"
        )));
    }
    EventId::from_hex(value)
        .map_err(|_| TaskLeaseError::InvalidTag(format!("invalid event id in tag '{name}'")))
}

fn parse_pubkey_tag(value: &str, name: &str) -> Result<PublicKey, TaskLeaseError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(TaskLeaseError::InvalidTag(format!(
            "tag '{name}' must be 64 lowercase hex chars"
        )));
    }
    PublicKey::from_hex(value)
        .map_err(|_| TaskLeaseError::InvalidTag(format!("invalid pubkey in tag '{name}'")))
}

/// Validate and parse a relay-signed `kind:39010` canonical task/decision head.
pub fn validate_head_event(event: &Event) -> Result<TaskHead, TaskLeaseError> {
    let kind = event_kind_u32(event);
    if kind != KIND_TASK_HEAD {
        return Err(TaskLeaseError::InvalidKind(kind));
    }
    reject_unknown_tags(
        event,
        &[
            "h",
            "d",
            "task",
            "type",
            "g",
            "prev",
            "status",
            "cmd",
            "actor",
            "holder",
            "holder_owner",
            "lease_until",
            "dep",
            "ref",
            "thread",
            "label",
            "creator",
        ],
    )?;

    let channel_id = Uuid::from_str(require_tag(event, "h")?)
        .map_err(|_| TaskLeaseError::InvalidTag("invalid UUID in 'h' tag".into()))?;
    let task_id = require_tag(event, "task")?;
    validate_task_id(task_id)?;

    let d_tag = require_tag(event, "d")?;
    let expected_d = head_d_tag(channel_id, task_id);
    if d_tag != expected_d {
        return Err(TaskLeaseError::InvalidTag(format!(
            "tag 'd' ('{d_tag}') must equal '{expected_d}'"
        )));
    }

    let item_type = ItemType::parse(require_tag(event, "type")?)?;
    let generation = parse_canonical_u64(require_tag(event, "g")?, 1, MAX_SAFE_GENERATION, "g")?;
    let prev = match single_tag(event, "prev")? {
        None if generation == 1 => None,
        Some(_) if generation == 1 => {
            return Err(TaskLeaseError::InvalidTag(
                "tag 'prev' must be omitted when g=1".into(),
            ));
        }
        None => {
            return Err(TaskLeaseError::InvalidTag(
                "tag 'prev' is required when g>=2".into(),
            ));
        }
        Some(hex) => Some(parse_event_id_tag(hex, "prev")?),
    };

    let status = ItemStatus::parse(item_type, require_tag(event, "status")?)?;
    let cmd_id = parse_event_id_tag(require_tag(event, "cmd")?, "cmd")?;
    let actor = parse_pubkey_tag(require_tag(event, "actor")?, "actor")?;

    let holder = single_tag(event, "holder")?
        .map(|v| parse_pubkey_tag(v, "holder"))
        .transpose()?;
    let holder_owner = single_tag(event, "holder_owner")?
        .map(|v| parse_pubkey_tag(v, "holder_owner"))
        .transpose()?;
    let lease_until = single_tag(event, "lease_until")?
        .map(|v| parse_canonical_u64(v, 1, MAX_SAFE_GENERATION, "lease_until"))
        .transpose()?;

    if matches!(status, ItemStatus::Task(TaskStatus::Claimed)) {
        if holder.is_none() || lease_until.is_none() {
            return Err(TaskLeaseError::InvalidTag(
                "claimed task head requires both 'holder' and 'lease_until'".into(),
            ));
        }
    } else if holder.is_some() || holder_owner.is_some() || lease_until.is_some() {
        return Err(TaskLeaseError::InvalidTag(
            "'holder', 'holder_owner', and 'lease_until' are permitted only when status=claimed"
                .into(),
        ));
    }

    let deps = collect_deps(event, task_id)?;
    if item_type == ItemType::Decision && !deps.is_empty() {
        return Err(TaskLeaseError::InvalidTag(
            "decisions cannot carry 'dep' tags".into(),
        ));
    }
    let external_ref = single_tag(event, "ref")?.map(str::to_string);
    if let Some(ref r) = external_ref {
        validate_ref(r)?;
    }
    let thread_root = single_tag(event, "thread")?
        .map(|v| parse_event_id_tag(v, "thread"))
        .transpose()?;
    let labels = collect_labels(event)?;
    let creator = single_tag(event, "creator")?
        .map(|v| parse_pubkey_tag(v, "creator"))
        .transpose()?;

    let payload = match status {
        ItemStatus::Task(ts) => ItemPayload::Task(validate_task_payload(&event.content, ts)?),
        ItemStatus::Decision(ds) => {
            ItemPayload::Decision(validate_decision_payload(&event.content, ds)?)
        }
    };

    Ok(TaskHead {
        event_id: event.id,
        channel_id,
        task_id: task_id.to_string(),
        item_type,
        generation,
        prev,
        status,
        cmd_id,
        actor,
        holder,
        holder_owner,
        lease_until,
        deps,
        external_ref,
        thread_root,
        labels,
        creator,
        payload,
    })
}

/// Validate and parse a member-signed NIP-TL command event (`9050–9055`).
pub fn validate_command_event(event: &Event) -> Result<TaskCommand, TaskLeaseError> {
    let kind = event_kind_u32(event);
    if !is_task_command_kind(kind) {
        return Err(TaskLeaseError::InvalidKind(kind));
    }
    let allowed: &[&str] = match kind {
        KIND_TASK_CREATE => &[
            "h", "task", "type", "g", "dep", "ref", "thread", "label", "auth",
        ],
        KIND_TASK_CLAIM => &["h", "task", "g", "prev", "lease", "takeover", "auth"],
        KIND_TASK_RENEW => &["h", "task", "g", "prev", "lease", "auth"],
        KIND_TASK_RELEASE => &["h", "task", "g", "prev", "auth"],
        KIND_TASK_TRANSITION => &["h", "task", "g", "prev", "status", "auth"],
        KIND_TASK_UPDATE => &[
            "h", "task", "g", "prev", "dep", "ref", "thread", "label", "auth",
        ],
        other => return Err(TaskLeaseError::InvalidKind(other)),
    };
    reject_unknown_tags(event, allowed)?;
    validate_auth_tag(event)?;
    if event.content.len() > MAX_CONTENT_BYTES {
        return Err(TaskLeaseError::InvalidPayload(format!(
            "content exceeds {MAX_CONTENT_BYTES} bytes"
        )));
    }

    let channel_id = Uuid::from_str(require_tag(event, "h")?)
        .map_err(|_| TaskLeaseError::InvalidTag("invalid UUID in 'h' tag".into()))?;
    let task_id = require_tag(event, "task")?;
    validate_task_id(task_id)?;

    let generation = parse_canonical_u64(require_tag(event, "g")?, 1, MAX_SAFE_GENERATION, "g")?;
    let prev = match (kind == KIND_TASK_CREATE, single_tag(event, "prev")?) {
        (true, None) if generation == 1 => None,
        (true, _) => {
            return Err(TaskLeaseError::InvalidTag(
                "create command requires g=1 and no 'prev' tag".into(),
            ));
        }
        (false, Some(hex)) if generation >= 2 => Some(parse_event_id_tag(hex, "prev")?),
        (false, _) => {
            return Err(TaskLeaseError::InvalidTag(
                "mutation command requires g>=2 and a 'prev' tag".into(),
            ));
        }
    };

    let action = match kind {
        KIND_TASK_CREATE => {
            let item_type = ItemType::parse(require_tag(event, "type")?)?;
            let has_dep_tag = event
                .tags
                .iter()
                .any(|tag| tag.as_slice().first().map(|s| s.as_str()) == Some("dep"));
            let deps = collect_deps(event, task_id)?;
            if item_type == ItemType::Decision && has_dep_tag {
                return Err(TaskLeaseError::InvalidTag(
                    "decisions cannot carry 'dep' tags".into(),
                ));
            }
            let external_ref = single_tag(event, "ref")?.map(str::to_string);
            if let Some(ref r) = external_ref {
                validate_ref(r)?;
            }
            let thread_root = single_tag(event, "thread")?
                .map(|v| parse_event_id_tag(v, "thread"))
                .transpose()?;
            let labels = collect_labels(event)?;
            let payload = match item_type {
                ItemType::Task => {
                    ItemPayload::Task(validate_task_payload(&event.content, TaskStatus::Open)?)
                }
                ItemType::Decision => ItemPayload::Decision(validate_decision_payload(
                    &event.content,
                    DecisionStatus::Open,
                )?),
            };
            CommandAction::Create {
                item_type,
                deps,
                external_ref,
                thread_root,
                labels,
                payload,
            }
        }
        KIND_TASK_CLAIM => {
            let lease_seconds = validate_lease_seconds(parse_canonical_u64(
                require_tag(event, "lease")?,
                MIN_LEASE_SECONDS,
                MAX_LEASE_SECONDS,
                "lease",
            )?)?;
            let takeover = match single_tag(event, "takeover")? {
                None => false,
                Some("1") => true,
                Some(other) => {
                    return Err(TaskLeaseError::InvalidTag(format!(
                        "invalid takeover value '{other}' (expected '1')"
                    )));
                }
            };
            validate_empty_object_content(&event.content)?;
            CommandAction::Claim {
                lease_seconds,
                takeover,
            }
        }
        KIND_TASK_RENEW => {
            let lease_seconds = validate_lease_seconds(parse_canonical_u64(
                require_tag(event, "lease")?,
                MIN_LEASE_SECONDS,
                MAX_LEASE_SECONDS,
                "lease",
            )?)?;
            validate_empty_object_content(&event.content)?;
            CommandAction::Renew { lease_seconds }
        }
        KIND_TASK_RELEASE => {
            validate_empty_object_content(&event.content)?;
            CommandAction::Release
        }
        KIND_TASK_TRANSITION => {
            let target_status = require_tag(event, "status")?.to_string();
            CommandAction::Transition {
                target_status,
                raw_content: event.content.clone(),
            }
        }
        KIND_TASK_UPDATE => {
            let deps = collect_deps(event, task_id)?;
            let external_ref = single_tag(event, "ref")?.map(str::to_string);
            if let Some(ref r) = external_ref {
                validate_ref(r)?;
            }
            let thread_root = single_tag(event, "thread")?
                .map(|v| parse_event_id_tag(v, "thread"))
                .transpose()?;
            let labels = collect_labels(event)?;
            CommandAction::Update {
                deps,
                external_ref,
                thread_root,
                labels,
                raw_content: event.content.clone(),
            }
        }
        other => return Err(TaskLeaseError::InvalidKind(other)),
    };

    Ok(TaskCommand {
        event_id: event.id,
        kind,
        actor: event.pubkey,
        channel_id,
        task_id: task_id.to_string(),
        generation,
        prev,
        action,
    })
}

/// Returns `true` if `head` is a claimable task at `now_secs` with all dependencies `done`.
pub fn is_ready(
    head: &TaskHead,
    now_secs: u64,
    dep_status: impl Fn(&str) -> Option<ItemStatus>,
) -> bool {
    if head.item_type != ItemType::Task {
        return false;
    }
    let claimable = match head.status {
        ItemStatus::Task(TaskStatus::Open) => true,
        ItemStatus::Task(TaskStatus::Claimed) => head
            .lease_until
            .map(|until| until < now_secs)
            .unwrap_or(false),
        _ => false,
    };
    if !claimable {
        return false;
    }
    head.deps
        .iter()
        .all(|dep| matches!(dep_status(dep), Some(ItemStatus::Task(TaskStatus::Done))))
}

/// Bounded DFS check: returns `true` if setting `task_id`'s dependencies to
/// `new_deps` introduces a cycle (or exceeds [`MAX_CYCLE_VISITS`], fail-closed).
pub fn would_introduce_cycle(
    task_id: &str,
    new_deps: &[String],
    deps_of: impl Fn(&str) -> Vec<String>,
) -> bool {
    let mut stack: Vec<String> = new_deps.to_vec();
    let mut visited: HashSet<String> = HashSet::new();
    while let Some(current) = stack.pop() {
        if current == task_id {
            return true;
        }
        if !visited.insert(current.clone()) {
            continue;
        }
        if visited.len() > MAX_CYCLE_VISITS {
            // Fail closed on unexpectedly large graphs.
            return true;
        }
        for next in deps_of(&current) {
            stack.push(next);
        }
    }
    false
}

fn require_task_dep(
    dep: &str,
    dep_status: &impl Fn(&str) -> Option<ItemStatus>,
) -> Result<(), TaskLeaseError> {
    match dep_status(dep) {
        Some(ItemStatus::Task(_)) => Ok(()),
        Some(ItemStatus::Decision(_)) => Err(TaskLeaseError::InvalidTag(format!(
            "referenced dep '{dep}' is a decision, not a task"
        ))),
        None => Err(TaskLeaseError::InvalidTag(format!(
            "referenced dep '{dep}' does not exist in channel"
        ))),
    }
}

/// Pure CAS and state-machine verifier for applying `cmd` onto `current`.
///
/// The Phase 2 relay handler calls this inside an advisory-locked `AdmittedTx`
/// before signing and storing the next `kind:39010` head. `deps_of` supplies
/// the current dependency list for an existing task and is used for bounded
/// cycle checks on create and update.
pub fn validate_cas_next(
    current: Option<&TaskHead>,
    cmd: &TaskCommand,
    now_secs: u64,
    is_admin: bool,
    dep_status: impl Fn(&str) -> Option<ItemStatus>,
    deps_of: impl Fn(&str) -> Vec<String>,
) -> Result<(), TaskLeaseError> {
    let dep_status = &dep_status;
    let deps_of = &deps_of;
    match &cmd.action {
        CommandAction::Create { deps, .. } => {
            if let Some(existing) = current {
                return Err(TaskLeaseError::CasConflict(format!(
                    "task '{}' already exists at g={} (head={})",
                    existing.task_id, existing.generation, existing.event_id
                )));
            }
            for dep in deps {
                require_task_dep(dep, dep_status)?;
            }
            if would_introduce_cycle(&cmd.task_id, deps, deps_of) {
                return Err(TaskLeaseError::CycleDetected(cmd.task_id.clone()));
            }
            Ok(())
        }
        action => {
            let head = current.ok_or_else(|| {
                TaskLeaseError::CasConflict(format!("task '{}' does not exist", cmd.task_id))
            })?;
            if head.channel_id != cmd.channel_id || head.task_id != cmd.task_id {
                return Err(TaskLeaseError::CasConflict(
                    "command coordinate does not match current head".into(),
                ));
            }
            let expected_g = head
                .generation
                .checked_add(1)
                .ok_or_else(|| TaskLeaseError::CasConflict("generation counter overflow".into()))?;
            if cmd.generation != expected_g || cmd.prev != Some(head.event_id) {
                return Err(TaskLeaseError::CasConflict(format!(
                    "cas conflict (current_g={}, current_head={})",
                    head.generation, head.event_id
                )));
            }

            match action {
                CommandAction::Claim { takeover, .. } => {
                    if head.item_type != ItemType::Task {
                        return Err(TaskLeaseError::InvalidTransition(
                            "decisions cannot be claimed".into(),
                        ));
                    }
                    if *takeover && head.status != ItemStatus::Task(TaskStatus::Blocked) {
                        return Err(TaskLeaseError::InvalidTransition(
                            "takeover is valid only when the task is blocked".into(),
                        ));
                    }
                    let allowed_state = match head.status {
                        ItemStatus::Task(TaskStatus::Open) => true,
                        ItemStatus::Task(TaskStatus::Claimed) => head
                            .lease_until
                            .map(|until| until < now_secs)
                            .unwrap_or(false),
                        ItemStatus::Task(TaskStatus::Blocked) => *takeover,
                        _ => false,
                    };
                    if !allowed_state {
                        return Err(TaskLeaseError::InvalidTransition(format!(
                            "cannot claim task in status '{}'",
                            head.status.as_str()
                        )));
                    }
                    let all_deps_done = head.deps.iter().all(|dep| {
                        matches!(dep_status(dep), Some(ItemStatus::Task(TaskStatus::Done)))
                    });
                    if !all_deps_done {
                        return Err(TaskLeaseError::InvalidTransition(
                            "cannot claim task while prerequisite dependencies are not done".into(),
                        ));
                    }
                    Ok(())
                }
                CommandAction::Renew { .. } => {
                    if head.status != ItemStatus::Task(TaskStatus::Claimed) {
                        return Err(TaskLeaseError::InvalidTransition(
                            "only a claimed task can be renewed".into(),
                        ));
                    }
                    if head.holder != Some(cmd.actor) {
                        return Err(TaskLeaseError::InvalidTransition(
                            "only the current lease holder may renew".into(),
                        ));
                    }
                    if head.lease_until.map(|u| u < now_secs).unwrap_or(true) {
                        return Err(TaskLeaseError::InvalidTransition(
                            "cannot renew an expired lease; re-claim instead".into(),
                        ));
                    }
                    Ok(())
                }
                CommandAction::Release => {
                    if head.status != ItemStatus::Task(TaskStatus::Claimed) {
                        return Err(TaskLeaseError::InvalidTransition(
                            "only a claimed task can be released".into(),
                        ));
                    }
                    if head.holder != Some(cmd.actor) && !is_admin {
                        return Err(TaskLeaseError::InvalidTransition(
                            "only the current holder or a channel admin may release".into(),
                        ));
                    }
                    Ok(())
                }
                CommandAction::Transition {
                    target_status,
                    raw_content,
                } => {
                    if head.status.is_terminal() {
                        return Err(TaskLeaseError::InvalidTransition(format!(
                            "item is already terminal ('{}')",
                            head.status.as_str()
                        )));
                    }
                    let next = ItemStatus::parse(head.item_type, target_status)?;
                    if next == head.status {
                        return Err(TaskLeaseError::InvalidTransition(format!(
                            "status is already '{}'",
                            head.status.as_str()
                        )));
                    }
                    match next {
                        ItemStatus::Task(ts) => {
                            match ts {
                                TaskStatus::Claimed => {
                                    return Err(TaskLeaseError::InvalidTransition(
                                        "use claim (9051) for claimed".into(),
                                    ));
                                }
                                TaskStatus::Open => {
                                    if !matches!(
                                        head.status,
                                        ItemStatus::Task(TaskStatus::Blocked | TaskStatus::Review)
                                    ) {
                                        return Err(TaskLeaseError::InvalidTransition(
                                            "open transition is allowed only from blocked or review"
                                                .into(),
                                        ));
                                    }
                                }
                                TaskStatus::Blocked
                                | TaskStatus::Review
                                | TaskStatus::Done
                                | TaskStatus::Cancelled => {
                                    if head.status == ItemStatus::Task(TaskStatus::Claimed) {
                                        let expired =
                                            head.lease_until.map(|u| u < now_secs).unwrap_or(false);
                                        if !expired && head.holder != Some(cmd.actor) && !is_admin {
                                            return Err(TaskLeaseError::InvalidTransition(
                                                "only the active holder or an admin may transition a claimed task"
                                                    .into(),
                                            ));
                                        }
                                    }
                                    if matches!(ts, TaskStatus::Review | TaskStatus::Done) {
                                        let all_deps_done = head.deps.iter().all(|dep| {
                                            matches!(
                                                dep_status(dep),
                                                Some(ItemStatus::Task(TaskStatus::Done))
                                            )
                                        });
                                        if !all_deps_done {
                                            return Err(TaskLeaseError::InvalidTransition(
                                                "cannot transition to review/done while prerequisite dependencies are not done"
                                                    .into(),
                                            ));
                                        }
                                    }
                                }
                            }
                            validate_transition_payload(raw_content, ItemType::Task, ts.as_str())?;
                            Ok(())
                        }
                        ItemStatus::Decision(ds) => {
                            if ds == DecisionStatus::Open {
                                return Err(TaskLeaseError::InvalidTransition(
                                    "decision is already open".into(),
                                ));
                            }
                            validate_transition_payload(
                                raw_content,
                                ItemType::Decision,
                                ds.as_str(),
                            )?;
                            Ok(())
                        }
                    }
                }
                CommandAction::Update {
                    deps, raw_content, ..
                } => {
                    if head.status.is_terminal() {
                        return Err(TaskLeaseError::InvalidTransition(
                            "cannot update a terminal item".into(),
                        ));
                    }
                    let authorized = head.creator == Some(cmd.actor)
                        || head.holder == Some(cmd.actor)
                        || is_admin;
                    if !authorized {
                        return Err(TaskLeaseError::InvalidTransition(
                            "only creator, active holder, or channel admin may update metadata"
                                .into(),
                        ));
                    }
                    if head.item_type == ItemType::Decision && !deps.is_empty() {
                        return Err(TaskLeaseError::InvalidTag(
                            "decisions cannot carry 'dep' tags".into(),
                        ));
                    }
                    for dep in deps {
                        require_task_dep(dep, dep_status)?;
                    }
                    if would_introduce_cycle(&cmd.task_id, deps, deps_of) {
                        return Err(TaskLeaseError::CycleDetected(cmd.task_id.clone()));
                    }
                    if matches!(
                        head.status,
                        ItemStatus::Task(TaskStatus::Claimed | TaskStatus::Review)
                    ) {
                        let all_deps_done = deps.iter().all(|dep| {
                            matches!(dep_status(dep), Some(ItemStatus::Task(TaskStatus::Done)))
                        });
                        if !all_deps_done {
                            return Err(TaskLeaseError::InvalidTransition(
                                "cannot update claimed/review task while dependencies are not done"
                                    .into(),
                            ));
                        }
                    }
                    match head.item_type {
                        ItemType::Task => validate_task_update_payload(raw_content)?,
                        ItemType::Decision => validate_decision_update_payload(raw_content)?,
                    }
                    Ok(())
                }
                CommandAction::Create { .. } => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::{EventBuilder, Keys, Kind, Tag};

    fn signed(keys: &Keys, kind: u32, tags: Vec<Vec<&str>>, content: &str) -> Event {
        let parsed_tags: Vec<Tag> = tags
            .into_iter()
            .map(|t| Tag::parse(t).expect("tag"))
            .collect();
        EventBuilder::new(Kind::Custom(kind as u16), content)
            .tags(parsed_tags)
            .sign_with_keys(keys)
            .expect("sign")
    }

    struct HeadSpec<'a> {
        task_id: &'a str,
        g: u64,
        prev: Option<EventId>,
        status: &'a str,
        holder: Option<PublicKey>,
        lease_until: Option<u64>,
        deps: &'a [&'a str],
    }

    fn sample_head(relay: &Keys, actor: &Keys, channel: Uuid, spec: HeadSpec<'_>) -> TaskHead {
        let d = head_d_tag(channel, spec.task_id);
        let ch = channel.to_string();
        let g_str = spec.g.to_string();
        let cmd_id = EventId::all_zeros().to_hex();
        let actor_hex = actor.public_key().to_hex();
        let prev_hex = spec.prev.map(|p| p.to_hex());
        let holder_hex = spec.holder.map(|h| h.to_hex());
        let lease_str = spec.lease_until.map(|l| l.to_string());

        let mut tags: Vec<Vec<&str>> = vec![
            vec!["h", &ch],
            vec!["d", &d],
            vec!["task", spec.task_id],
            vec!["type", "task"],
            vec!["g", &g_str],
            vec!["status", spec.status],
            vec!["cmd", &cmd_id],
            vec!["actor", &actor_hex],
            vec!["creator", &actor_hex],
        ];
        if let Some(ref p) = prev_hex {
            tags.push(vec!["prev", p]);
        }
        if let Some(ref h) = holder_hex {
            tags.push(vec!["holder", h]);
        }
        if let Some(ref l) = lease_str {
            tags.push(vec!["lease_until", l]);
        }
        for dep in spec.deps {
            tags.push(vec!["dep", dep]);
        }
        let body = match spec.status {
            "blocked" => r#"{"title":"Fix auth","blocker":"Waiting for token"}"#,
            "review" | "done" => {
                r#"{"title":"Fix auth","shape":"ship","mr_url":"https://forge.example/mr/1"}"#
            }
            _ => r#"{"title":"Fix auth","shape":"ship"}"#,
        };
        let ev = signed(relay, KIND_TASK_HEAD, tags, body);
        validate_head_event(&ev).expect("valid head")
    }

    #[test]
    fn task_id_ref_label_and_duration_bounds() {
        assert!(validate_task_id("auth-pkce_1.2").is_ok());
        assert!(validate_task_id("").is_err());
        assert!(validate_task_id("Upper").is_err());
        assert!(validate_task_id("-leading").is_err());
        assert!(validate_task_id(&"a".repeat(MAX_TASK_ID_LEN + 1)).is_err());

        assert!(validate_ref("mr:ivu/buzz-pilot!30").is_ok());
        assert!(validate_ref("has space").is_err());

        assert!(validate_label("security").is_ok());
        assert!(validate_label("BadLabel").is_err());

        assert!(validate_lease_seconds(MIN_LEASE_SECONDS).is_ok());
        assert!(validate_lease_seconds(MAX_LEASE_SECONDS).is_ok());
        assert!(validate_lease_seconds(MIN_LEASE_SECONDS - 1).is_err());
        assert!(validate_lease_seconds(MAX_LEASE_SECONDS + 1).is_err());

        assert_eq!(parse_canonical_u64("1", 1, 100, "g").unwrap(), 1);
        assert!(parse_canonical_u64("01", 1, 100, "g").is_err());
        assert!(parse_canonical_u64("+1", 1, 100, "g").is_err());
    }

    #[test]
    fn payload_rejects_unknown_fields_and_missing_required_state_fields() {
        assert!(validate_task_payload(r#"{"title":"Ok","extra":1}"#, TaskStatus::Open).is_err());
        assert!(validate_task_payload(r#"{"title":"Ok"}"#, TaskStatus::Blocked).is_err());
        assert!(validate_task_payload(
            r#"{"title":"Ok","mr_url":"javascript:alert(1)"}"#,
            TaskStatus::Review
        )
        .is_err());
        assert!(validate_task_payload(
            r#"{"title":"Ok","mr_url":"https://forge.example/mr/1"}"#,
            TaskStatus::Review
        )
        .is_ok());

        let decision = r#"{"title":"Merge?","question":"Merge MR 30?","options":["Ja","Nein"]}"#;
        assert!(validate_decision_payload(decision, DecisionStatus::Open).is_ok());
        assert!(validate_decision_payload(decision, DecisionStatus::Answered).is_err());
        assert!(validate_decision_payload(decision, DecisionStatus::Superseded).is_err());
        let superseded = r#"{"title":"Merge?","question":"Merge MR 30?","options":["Ja"],"reason":"Already merged"}"#;
        assert!(validate_decision_payload(superseded, DecisionStatus::Superseded).is_ok());
    }

    #[test]
    fn head_and_command_validation_enforce_cas_and_claim_invariants() {
        let relay = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let channel = Uuid::new_v4();
        let ch = channel.to_string();

        // Create g=1 succeeds when no head exists, fails on duplicate create.
        let create_ev = signed(
            &alice,
            KIND_TASK_CREATE,
            vec![
                vec!["h", &ch],
                vec!["task", "fix-1"],
                vec!["type", "task"],
                vec!["g", "1"],
                vec!["ref", "mr:repo!1"],
            ],
            r#"{"title":"Fix 1","shape":"ship"}"#,
        );
        let create_cmd = validate_command_event(&create_ev).expect("valid create");
        assert!(
            validate_cas_next(None, &create_cmd, 1_000, false, |_| None, |_| Vec::new()).is_ok()
        );

        let head_g1 = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "fix-1",
                g: 1,
                prev: None,
                status: "open",
                holder: None,
                lease_until: None,
                deps: &[],
            },
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_g1),
                &create_cmd,
                1_000,
                false,
                |_| None,
                |_| Vec::new()
            ),
            Err(TaskLeaseError::CasConflict(_))
        ));

        // Claim g=2 by Alice succeeds; concurrent claim with stale prev fails with CasConflict.
        let prev1 = head_g1.event_id.to_hex();
        let claim_ev = signed(
            &alice,
            KIND_TASK_CLAIM,
            vec![
                vec!["h", &ch],
                vec!["task", "fix-1"],
                vec!["g", "2"],
                vec!["prev", &prev1],
                vec!["lease", "1800"],
            ],
            "{}",
        );
        let claim_cmd = validate_command_event(&claim_ev).expect("valid claim");
        assert!(validate_cas_next(
            Some(&head_g1),
            &claim_cmd,
            1_000,
            false,
            |_| None,
            |_| Vec::new()
        )
        .is_ok());

        let head_g2 = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "fix-1",
                g: 2,
                prev: Some(head_g1.event_id),
                status: "claimed",
                holder: Some(alice.public_key()),
                lease_until: Some(2_800),
                deps: &[],
            },
        );
        // Stale claim against g=1 now collides with g=2.
        assert!(matches!(
            validate_cas_next(
                Some(&head_g2),
                &claim_cmd,
                1_500,
                false,
                |_| None,
                |_| Vec::new()
            ),
            Err(TaskLeaseError::CasConflict(_))
        ));

        // Bob cannot claim while Alice's lease is active (t=2000), but CAN after expiry (t=2801).
        let prev2 = head_g2.event_id.to_hex();
        let bob_claim_ev = signed(
            &bob,
            KIND_TASK_CLAIM,
            vec![
                vec!["h", &ch],
                vec!["task", "fix-1"],
                vec!["g", "3"],
                vec!["prev", &prev2],
                vec!["lease", "900"],
            ],
            "{}",
        );
        let bob_claim = validate_command_event(&bob_claim_ev).expect("bob claim");
        assert!(matches!(
            validate_cas_next(
                Some(&head_g2),
                &bob_claim,
                2_000,
                false,
                |_| None,
                |_| Vec::new()
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        assert!(validate_cas_next(
            Some(&head_g2),
            &bob_claim,
            2_801,
            false,
            |_| None,
            |_| Vec::new()
        )
        .is_ok());

        // Non-holder cannot renew or release (unless admin for release).
        let bob_renew = validate_command_event(&signed(
            &bob,
            KIND_TASK_RENEW,
            vec![
                vec!["h", &ch],
                vec!["task", "fix-1"],
                vec!["g", "3"],
                vec!["prev", &prev2],
                vec!["lease", "900"],
            ],
            "{}",
        ))
        .expect("renew");
        assert!(matches!(
            validate_cas_next(
                Some(&head_g2),
                &bob_renew,
                2_000,
                true,
                |_| None,
                |_| Vec::new()
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        let bob_release = validate_command_event(&signed(
            &bob,
            KIND_TASK_RELEASE,
            vec![
                vec!["h", &ch],
                vec!["task", "fix-1"],
                vec!["g", "3"],
                vec!["prev", &prev2],
            ],
            "{}",
        ))
        .expect("release");
        assert!(validate_cas_next(
            Some(&head_g2),
            &bob_release,
            2_000,
            false,
            |_| None,
            |_| Vec::new()
        )
        .is_err());
        assert!(validate_cas_next(
            Some(&head_g2),
            &bob_release,
            2_000,
            true,
            |_| None,
            |_| Vec::new()
        )
        .is_ok());
    }

    #[test]
    fn dag_cycle_detection_and_ready_evaluation() {
        let graph = |id: &str| match id {
            "b" => vec!["c".to_string()],
            "c" => vec!["d".to_string()],
            "d" => vec![],
            _ => vec![],
        };
        assert!(!would_introduce_cycle(
            "a",
            &["b".into(), "d".into()],
            graph
        ));
        assert!(would_introduce_cycle("d", &["b".into()], graph));
        assert!(would_introduce_cycle("a", &["a".into()], graph));

        let relay = Keys::generate();
        let actor = Keys::generate();
        let channel = Uuid::new_v4();
        let head = sample_head(
            &relay,
            &actor,
            channel,
            HeadSpec {
                task_id: "deploy",
                g: 1,
                prev: None,
                status: "open",
                holder: None,
                lease_until: None,
                deps: &["build", "test"],
            },
        );
        assert!(!is_ready(&head, 1_000, |d| match d {
            "build" => Some(ItemStatus::Task(TaskStatus::Done)),
            "test" => Some(ItemStatus::Task(TaskStatus::Claimed)),
            _ => None,
        }));
        assert!(is_ready(&head, 1_000, |_| Some(ItemStatus::Task(
            TaskStatus::Done
        ))));
    }
    #[test]
    fn payload_status_fields_are_strict() {
        assert!(validate_task_payload(
            r#"{"title":"Ok","mr_url":"https://forge.example/mr/1"}"#,
            TaskStatus::Open
        )
        .is_err());
        assert!(validate_task_payload(r#"{"title":"Ok"}"#, TaskStatus::Review).is_err());
        assert!(validate_task_payload(
            r#"{"title":"Ok","mr_url":"https://forge.example/mr/1"}"#,
            TaskStatus::Review
        )
        .is_ok());
        assert!(validate_task_payload(
            r#"{"title":"Ok","blocker":"Waiting"}"#,
            TaskStatus::Blocked
        )
        .is_ok());
        assert!(
            validate_task_payload(r#"{"title":"Ok","blocker":"Waiting"}"#, TaskStatus::Done)
                .is_err()
        );
        assert!(validate_task_payload(r#"{"title":"Ok"}"#, TaskStatus::Done).is_ok());
        assert!(validate_task_payload(r#"{"title":"Ok"}"#, TaskStatus::Cancelled).is_ok());

        let open = r#"{"title":"Q","question":"Q?","options":["A","B"]}"#;
        assert!(validate_decision_payload(open, DecisionStatus::Open).is_ok());
        assert!(validate_decision_payload(
            r#"{"title":"Q","question":"Q?","options":["A"],"answer":"A"}"#,
            DecisionStatus::Open
        )
        .is_err());
        assert!(validate_decision_payload(
            r#"{"title":"Q","question":"Q?","options":["A"],"reason":"x"}"#,
            DecisionStatus::Open
        )
        .is_err());
        assert!(validate_decision_payload(
            r#"{"title":"Q","question":"Q?","options":["A"]}"#,
            DecisionStatus::Answered
        )
        .is_err());
        assert!(validate_decision_payload(
            r#"{"title":"Q","question":"Q?","options":["A"],"answer":"A"}"#,
            DecisionStatus::Answered
        )
        .is_ok());
        assert!(validate_decision_payload(
            r#"{"title":"Q","question":"Q?","options":["A"]}"#,
            DecisionStatus::Superseded
        )
        .is_err());
        assert!(validate_decision_payload(
            r#"{"title":"Q","question":"Q?","options":["A"],"reason":"x"}"#,
            DecisionStatus::Superseded
        )
        .is_ok());
    }

    #[test]
    fn command_tags_and_content_are_strict() {
        let alice = Keys::generate();
        let channel = Uuid::new_v4();
        let ch = channel.to_string();
        let prev = EventId::all_zeros().to_hex();
        let command = |kind: u32, extra: Vec<(&str, &str)>, content: &str| {
            let mut tags = vec![
                vec!["h", ch.as_str()],
                vec!["task", "t"],
                vec!["g", "2"],
                vec!["prev", prev.as_str()],
            ];
            for (name, value) in extra {
                tags.push(vec![name, value]);
            }
            signed(&alice, kind, tags, content)
        };

        assert!(
            validate_command_event(&command(KIND_TASK_CLAIM, vec![("lease", "1800")], "{}"))
                .is_ok()
        );

        let auth_owner = Keys::generate().public_key().to_hex();
        let auth_sig = "00".repeat(64);
        let auth_command = |auth_tag: Vec<&str>| {
            let mut tags = vec![
                vec!["h", ch.as_str()],
                vec!["task", "t"],
                vec!["g", "2"],
                vec!["prev", prev.as_str()],
                vec!["lease", "1800"],
            ];
            tags.push(auth_tag);
            signed(&alice, KIND_TASK_CLAIM, tags, "{}")
        };
        assert!(validate_command_event(&auth_command(vec![
            "auth",
            auth_owner.as_str(),
            "",
            auth_sig.as_str(),
        ]))
        .is_ok());
        assert!(matches!(
            validate_command_event(&auth_command(vec!["auth", auth_owner.as_str(), ""])),
            Err(TaskLeaseError::InvalidTag(_))
        ));
        assert!(matches!(
            validate_command_event(&auth_command(vec!["auth", auth_owner.as_str(), "", "zz",])),
            Err(TaskLeaseError::InvalidTag(_))
        ));
        let duplicate_auth = signed(
            &alice,
            KIND_TASK_CLAIM,
            vec![
                vec!["h", ch.as_str()],
                vec!["task", "t"],
                vec!["g", "2"],
                vec!["prev", prev.as_str()],
                vec!["lease", "1800"],
                vec!["auth", auth_owner.as_str(), "", auth_sig.as_str()],
                vec!["auth", auth_owner.as_str(), "", auth_sig.as_str()],
            ],
            "{}",
        );
        assert!(matches!(
            validate_command_event(&duplicate_auth),
            Err(TaskLeaseError::InvalidTag(_))
        ));

        assert!(matches!(
            validate_command_event(&command(
                KIND_TASK_CLAIM,
                vec![("lease_seconds", "1800")],
                "{}"
            )),
            Err(TaskLeaseError::InvalidTag(_))
        ));
        assert!(validate_command_event(&command(
            KIND_TASK_CLAIM,
            vec![("lease", "1800"), ("takeover", "1")],
            "{}"
        ))
        .is_ok());
        assert!(matches!(
            validate_command_event(&command(
                KIND_TASK_CLAIM,
                vec![("lease", "1800"), ("takeover", "true")],
                "{}"
            )),
            Err(TaskLeaseError::InvalidTag(_))
        ));
        assert!(matches!(
            validate_command_event(&command(
                KIND_TASK_CLAIM,
                vec![("lease", "1800")],
                r#"{"x":1}"#
            )),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
        assert!(matches!(
            validate_command_event(&command(
                KIND_TASK_CLAIM,
                vec![("lease", "1800"), ("status", "claimed")],
                "{}"
            )),
            Err(TaskLeaseError::InvalidTag(_))
        ));
        assert!(
            validate_command_event(&command(KIND_TASK_RENEW, vec![("lease", "1800")], "{}"))
                .is_ok()
        );
        assert!(matches!(
            validate_command_event(&command(
                KIND_TASK_RENEW,
                vec![("lease", "1800")],
                r#"{"x":1}"#
            )),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
        assert!(validate_command_event(&command(KIND_TASK_RELEASE, vec![], "{}")).is_ok());
        assert!(matches!(
            validate_command_event(&command(KIND_TASK_RELEASE, vec![], r#"{"x":1}"#)),
            Err(TaskLeaseError::InvalidPayload(_))
        ));

        let create = |content: &str| {
            signed(
                &alice,
                KIND_TASK_CREATE,
                vec![
                    vec!["h", ch.as_str()],
                    vec!["task", "t"],
                    vec!["type", "task"],
                    vec!["g", "1"],
                ],
                content,
            )
        };
        assert!(matches!(
            validate_command_event(&create(
                r#"{"title":"x","mr_url":"https://forge.example/mr/1"}"#
            )),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
        assert!(validate_command_event(&create(r#"{"title":"x","shape":"ship"}"#)).is_ok());

        let create_with_prev = signed(
            &alice,
            KIND_TASK_CREATE,
            vec![
                vec!["h", ch.as_str()],
                vec!["task", "t"],
                vec!["type", "task"],
                vec!["g", "1"],
                vec!["prev", prev.as_str()],
            ],
            r#"{"title":"x","shape":"ship"}"#,
        );
        assert!(matches!(
            validate_command_event(&create_with_prev),
            Err(TaskLeaseError::InvalidTag(_))
        ));

        let decision_create = signed(
            &alice,
            KIND_TASK_CREATE,
            vec![
                vec!["h", ch.as_str()],
                vec!["task", "t"],
                vec!["type", "decision"],
                vec!["g", "1"],
            ],
            r#"{"title":"Q","question":"Q?","options":["A"],"answer":"A"}"#,
        );
        assert!(matches!(
            validate_command_event(&decision_create),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
    }

    #[test]
    fn head_tags_and_payload_status_fields_are_strict() {
        let relay = Keys::generate();
        let actor = Keys::generate();
        let channel = Uuid::new_v4();
        let ch = channel.to_string();
        let d = head_d_tag(channel, "t");
        let cmd = EventId::all_zeros().to_hex();
        let actor_hex = actor.public_key().to_hex();
        let head_event = |status: &str, extra: Vec<(&str, &str)>, content: &str| {
            let mut tags = vec![
                vec!["h", ch.as_str()],
                vec!["d", d.as_str()],
                vec!["task", "t"],
                vec!["type", "task"],
                vec!["g", "1"],
                vec!["status", status],
                vec!["cmd", cmd.as_str()],
                vec!["actor", actor_hex.as_str()],
                vec!["creator", actor_hex.as_str()],
            ];
            for (name, value) in extra {
                tags.push(vec![name, value]);
            }
            signed(&relay, KIND_TASK_HEAD, tags, content)
        };

        assert!(matches!(
            validate_head_event(&head_event(
                "open",
                vec![("unexpected", "x")],
                r#"{"title":"x","shape":"ship"}"#
            )),
            Err(TaskLeaseError::InvalidTag(_))
        ));
        assert!(matches!(
            validate_head_event(&head_event(
                "open",
                vec![],
                r#"{"title":"x","mr_url":"https://forge.example/mr/1"}"#
            )),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
        assert!(matches!(
            validate_head_event(&head_event(
                "review",
                vec![],
                r#"{"title":"x","shape":"ship"}"#
            )),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
        assert!(validate_head_event(&head_event(
            "review",
            vec![],
            r#"{"title":"x","shape":"ship","mr_url":"https://forge.example/mr/1"}"#
        ))
        .is_ok());
        assert!(matches!(
            validate_head_event(&head_event("blocked", vec![], r#"{"title":"x"}"#)),
            Err(TaskLeaseError::InvalidPayload(_))
        ));
        assert!(validate_head_event(&head_event(
            "blocked",
            vec![],
            r#"{"title":"x","blocker":"waiting"}"#
        ))
        .is_ok());
    }

    #[test]
    fn transition_and_update_payloads_are_strict() {
        assert!(
            validate_transition_payload(r#"{"blocker":"waiting"}"#, ItemType::Task, "blocked")
                .is_ok()
        );
        assert!(
            validate_transition_payload(r#"{"title":"x"}"#, ItemType::Task, "blocked").is_err()
        );
        assert!(validate_transition_payload(
            r#"{"mr_url":"https://forge.example/mr/1"}"#,
            ItemType::Task,
            "review"
        )
        .is_ok());
        assert!(validate_transition_payload("{}", ItemType::Task, "review").is_err());
        assert!(validate_transition_payload("{}", ItemType::Task, "done").is_ok());
        assert!(validate_transition_payload("{}", ItemType::Task, "open").is_ok());
        assert!(validate_transition_payload("{}", ItemType::Task, "cancelled").is_ok());
        assert!(
            validate_transition_payload(r#"{"answer":"A"}"#, ItemType::Decision, "answered")
                .is_ok()
        );
        assert!(
            validate_transition_payload(r#"{"title":"x"}"#, ItemType::Decision, "answered")
                .is_err()
        );
        assert!(
            validate_transition_payload(r#"{"reason":"x"}"#, ItemType::Decision, "superseded")
                .is_ok()
        );
        assert!(validate_task_update_payload(r#"{"title":"x"}"#).is_ok());
        assert!(validate_task_update_payload(r#"{"title":"x","shape":"ship"}"#).is_err());
        assert!(validate_decision_update_payload(
            r#"{"title":"x","question":"q","options":["a"]}"#
        )
        .is_ok());
        assert!(validate_decision_update_payload(
            r#"{"title":"x","question":"q","options":["a"],"answer":"a"}"#
        )
        .is_err());
    }
    #[test]
    fn cas_transitions_and_updates_enforce_dependency_and_ownership_rules() {
        let relay = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let channel = Uuid::new_v4();
        let ch = channel.to_string();
        let command = |actor: &Keys,
                       kind: u32,
                       g: u64,
                       prev: &str,
                       extra: Vec<(&str, &str)>,
                       content: &str|
         -> TaskCommand {
            let g_str = g.to_string();
            let mut tags = vec![
                vec!["h", ch.as_str()],
                vec!["task", "t"],
                vec!["g", &g_str],
                vec!["prev", prev],
            ];
            for (name, value) in extra {
                tags.push(vec![name, value]);
            }
            let event = signed(actor, kind, tags, content);
            validate_command_event(&event).expect("valid command")
        };
        fn no_deps(_: &str) -> Vec<String> {
            Vec::new()
        }
        fn cycle_graph(id: &str) -> Vec<String> {
            if id == "b" {
                vec!["t".to_string()]
            } else {
                Vec::new()
            }
        }

        let head_open = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "t",
                g: 1,
                prev: None,
                status: "open",
                holder: None,
                lease_until: None,
                deps: &[],
            },
        );
        let prev_open = head_open.event_id.to_hex();

        let noop = command(
            &alice,
            KIND_TASK_TRANSITION,
            2,
            &prev_open,
            vec![("status", "open")],
            "{}",
        );
        assert!(matches!(
            validate_cas_next(Some(&head_open), &noop, 1_000, false, |_| None, no_deps),
            Err(TaskLeaseError::InvalidTransition(_))
        ));

        let block = command(
            &alice,
            KIND_TASK_TRANSITION,
            2,
            &prev_open,
            vec![("status", "blocked")],
            r#"{"blocker":"waiting"}"#,
        );
        assert!(
            validate_cas_next(Some(&head_open), &block, 1_000, false, |_| None, no_deps).is_ok()
        );

        let review = command(
            &alice,
            KIND_TASK_TRANSITION,
            2,
            &prev_open,
            vec![("status", "review")],
            r#"{"mr_url":"https://forge.example/mr/1"}"#,
        );
        assert!(
            validate_cas_next(Some(&head_open), &review, 1_000, false, |_| None, no_deps).is_ok()
        );

        let head_dep = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "t",
                g: 1,
                prev: None,
                status: "open",
                holder: None,
                lease_until: None,
                deps: &["dep"],
            },
        );
        let prev_dep = head_dep.event_id.to_hex();
        let done = command(
            &alice,
            KIND_TASK_TRANSITION,
            2,
            &prev_dep,
            vec![("status", "done")],
            "{}",
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_dep),
                &done,
                1_000,
                false,
                |d| match d {
                    "dep" => Some(ItemStatus::Task(TaskStatus::Claimed)),
                    _ => None,
                },
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        assert!(validate_cas_next(
            Some(&head_dep),
            &done,
            1_000,
            false,
            |_| Some(ItemStatus::Task(TaskStatus::Done)),
            no_deps
        )
        .is_ok());

        let review_dep = command(
            &alice,
            KIND_TASK_TRANSITION,
            2,
            &prev_dep,
            vec![("status", "review")],
            r#"{"mr_url":"https://forge.example/mr/1"}"#,
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_dep),
                &review_dep,
                1_000,
                false,
                |d| match d {
                    "dep" => Some(ItemStatus::Task(TaskStatus::Claimed)),
                    _ => None,
                },
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        assert!(validate_cas_next(
            Some(&head_dep),
            &review_dep,
            1_000,
            false,
            |_| Some(ItemStatus::Task(TaskStatus::Done)),
            no_deps
        )
        .is_ok());

        let head_blocked = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "t",
                g: 2,
                prev: Some(head_open.event_id),
                status: "blocked",
                holder: None,
                lease_until: None,
                deps: &[],
            },
        );
        let prev_blocked = head_blocked.event_id.to_hex();
        let reopen = command(
            &alice,
            KIND_TASK_TRANSITION,
            3,
            &prev_blocked,
            vec![("status", "open")],
            "{}",
        );
        assert!(validate_cas_next(
            Some(&head_blocked),
            &reopen,
            1_000,
            false,
            |_| None,
            no_deps
        )
        .is_ok());

        let head_review = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "t",
                g: 2,
                prev: Some(head_open.event_id),
                status: "review",
                holder: None,
                lease_until: None,
                deps: &[],
            },
        );
        let prev_review = head_review.event_id.to_hex();
        let reopen_review = command(
            &alice,
            KIND_TASK_TRANSITION,
            3,
            &prev_review,
            vec![("status", "open")],
            "{}",
        );
        assert!(validate_cas_next(
            Some(&head_review),
            &reopen_review,
            1_000,
            false,
            |_| None,
            no_deps
        )
        .is_ok());

        let head_claimed = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "t",
                g: 2,
                prev: Some(head_open.event_id),
                status: "claimed",
                holder: Some(alice.public_key()),
                lease_until: Some(2_800),
                deps: &[],
            },
        );
        let prev_claimed = head_claimed.event_id.to_hex();
        let open_from_claimed = command(
            &alice,
            KIND_TASK_TRANSITION,
            3,
            &prev_claimed,
            vec![("status", "open")],
            "{}",
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_claimed),
                &open_from_claimed,
                2_000,
                false,
                |_| None,
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));

        let blocked_by_bob = command(
            &bob,
            KIND_TASK_TRANSITION,
            3,
            &prev_claimed,
            vec![("status", "blocked")],
            r#"{"blocker":"waiting"}"#,
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_claimed),
                &blocked_by_bob,
                2_000,
                false,
                |_| None,
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        assert!(validate_cas_next(
            Some(&head_claimed),
            &blocked_by_bob,
            2_801,
            false,
            |_| None,
            no_deps
        )
        .is_ok());
        let blocked_by_alice = command(
            &alice,
            KIND_TASK_TRANSITION,
            3,
            &prev_claimed,
            vec![("status", "blocked")],
            r#"{"blocker":"waiting"}"#,
        );
        assert!(validate_cas_next(
            Some(&head_claimed),
            &blocked_by_alice,
            2_000,
            false,
            |_| None,
            no_deps
        )
        .is_ok());

        let claim_takeover = command(
            &alice,
            KIND_TASK_CLAIM,
            2,
            &prev_open,
            vec![("lease", "1800"), ("takeover", "1")],
            "{}",
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_open),
                &claim_takeover,
                1_000,
                false,
                |_| None,
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        let claim = command(
            &alice,
            KIND_TASK_CLAIM,
            2,
            &prev_open,
            vec![("lease", "1800")],
            "{}",
        );
        assert!(
            validate_cas_next(Some(&head_open), &claim, 1_000, false, |_| None, no_deps).is_ok()
        );
        let claim_blocked_takeover = command(
            &alice,
            KIND_TASK_CLAIM,
            3,
            &prev_blocked,
            vec![("lease", "1800"), ("takeover", "1")],
            "{}",
        );
        assert!(validate_cas_next(
            Some(&head_blocked),
            &claim_blocked_takeover,
            1_000,
            false,
            |_| None,
            no_deps
        )
        .is_ok());
        let claim_blocked = command(
            &alice,
            KIND_TASK_CLAIM,
            3,
            &prev_blocked,
            vec![("lease", "1800")],
            "{}",
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_blocked),
                &claim_blocked,
                1_000,
                false,
                |_| None,
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));

        let update = command(
            &alice,
            KIND_TASK_UPDATE,
            2,
            &prev_open,
            vec![],
            r#"{"title":"new"}"#,
        );
        assert!(
            validate_cas_next(Some(&head_open), &update, 1_000, false, |_| None, no_deps).is_ok()
        );
        let update_bad = command(
            &alice,
            KIND_TASK_UPDATE,
            2,
            &prev_open,
            vec![],
            r#"{"title":"new","shape":"ship"}"#,
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_open),
                &update_bad,
                1_000,
                false,
                |_| None,
                no_deps
            ),
            Err(TaskLeaseError::InvalidPayload(_))
        ));

        let update_cycle = command(
            &alice,
            KIND_TASK_UPDATE,
            2,
            &prev_open,
            vec![("dep", "b")],
            r#"{"title":"new"}"#,
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_open),
                &update_cycle,
                1_000,
                false,
                |d| match d {
                    "b" => Some(ItemStatus::Task(TaskStatus::Open)),
                    _ => None,
                },
                cycle_graph
            ),
            Err(TaskLeaseError::CycleDetected(_))
        ));
        assert!(validate_cas_next(
            Some(&head_open),
            &update_cycle,
            1_000,
            false,
            |d| match d {
                "b" => Some(ItemStatus::Task(TaskStatus::Open)),
                _ => None,
            },
            |_| Vec::new()
        )
        .is_ok());

        let head_claimed_dep = sample_head(
            &relay,
            &alice,
            channel,
            HeadSpec {
                task_id: "t",
                g: 2,
                prev: Some(head_open.event_id),
                status: "claimed",
                holder: Some(alice.public_key()),
                lease_until: Some(2_800),
                deps: &["dep"],
            },
        );
        let prev_claimed_dep = head_claimed_dep.event_id.to_hex();
        let update_keep_dep = command(
            &alice,
            KIND_TASK_UPDATE,
            3,
            &prev_claimed_dep,
            vec![("dep", "dep")],
            r#"{"title":"new"}"#,
        );
        assert!(matches!(
            validate_cas_next(
                Some(&head_claimed_dep),
                &update_keep_dep,
                2_000,
                false,
                |d| match d {
                    "dep" => Some(ItemStatus::Task(TaskStatus::Claimed)),
                    _ => None,
                },
                no_deps
            ),
            Err(TaskLeaseError::InvalidTransition(_))
        ));
        assert!(validate_cas_next(
            Some(&head_claimed_dep),
            &update_keep_dep,
            2_000,
            false,
            |_| Some(ItemStatus::Task(TaskStatus::Done)),
            no_deps
        )
        .is_ok());
        let update_clear_dep = command(
            &alice,
            KIND_TASK_UPDATE,
            3,
            &prev_claimed_dep,
            vec![],
            r#"{"title":"new"}"#,
        );
        assert!(validate_cas_next(
            Some(&head_claimed_dep),
            &update_clear_dep,
            2_000,
            false,
            |d| match d {
                "dep" => Some(ItemStatus::Task(TaskStatus::Claimed)),
                _ => None,
            },
            no_deps
        )
        .is_ok());
    }
}
