//! Session configuration, task lifecycle and diagnostics from `system` records.

use serde::{
    Deserialize,
    de::{DeserializeOwned, Error as _},
};
use serde_json::{Map, Value};

use super::protocol::Envelope;
use crate::anthropic::Tagged;

/// A complete `system` record, dispatched by its `subtype`.
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
#[serde(try_from = "Tagged")]
pub enum SystemMessage {
    /// Configuration at the start of a turn.
    Init(Box<Init>),
    /// Change in session activity or permission mode.
    Status(Status),
    /// Transcript boundary after context compaction.
    CompactBoundary(CompactBoundary),
    /// A task or subagent began running.
    TaskStarted(TaskStarted),
    /// A running task reported progress.
    TaskProgress(TaskProgress),
    /// A task changed state, possibly reaching a terminal state.
    TaskUpdated(TaskUpdated),
    /// A task reported its outcome.
    TaskNotification(TaskNotification),
    /// Estimated thinking token usage during generation.
    ThinkingTokens(ThinkingTokens),
    /// An API request failed and will be retried.
    ApiRetry(ApiRetry),
    /// A system diagnostic, distinct from a failed turn result.
    Error(SystemError),
    /// A transcript mirror failed to persist a batch.
    MirrorError(MirrorError),
    /// Unrecognized subtype, including both wire tags.
    Unknown(Value),
}

impl SystemMessage {
    /// Returns the wire subtype, including for unrecognized records.
    pub fn subtype(&self) -> &str {
        match self {
            Self::Init(_) => "init",
            Self::Status(_) => "status",
            Self::CompactBoundary(_) => "compact_boundary",
            Self::TaskStarted(_) => "task_started",
            Self::TaskProgress(_) => "task_progress",
            Self::TaskUpdated(_) => "task_updated",
            Self::TaskNotification(_) => "task_notification",
            Self::ThinkingTokens(_) => "thinking_tokens",
            Self::ApiRetry(_) => "api_retry",
            Self::Error(_) => "error",
            Self::MirrorError(_) => "mirror_error",
            Self::Unknown(value) => value["subtype"].as_str().unwrap_or_default(),
        }
    }
}

impl TryFrom<Tagged> for SystemMessage {
    type Error = serde_json::Error;

    fn try_from(tagged: Tagged) -> Result<Self, serde_json::Error> {
        let value = tagged.into_value();
        if value["type"] != "system" {
            return Err(serde_json::Error::custom("expected a `system` record"));
        }
        match value["subtype"].as_str() {
            Some("init") => payload(value).map(Self::Init),
            Some("status") => payload(value).map(Self::Status),
            Some("compact_boundary") => payload(value).map(Self::CompactBoundary),
            Some("task_started") => payload(value).map(Self::TaskStarted),
            Some("task_progress") => payload(value).map(Self::TaskProgress),
            Some("task_updated") => payload(value).map(Self::TaskUpdated),
            Some("task_notification") => payload(value).map(Self::TaskNotification),
            Some("thinking_tokens") => payload(value).map(Self::ThinkingTokens),
            Some("api_retry") => payload(value).map(Self::ApiRetry),
            Some("error") if value["error"].is_null() && value["message"].is_null() => Err(
                serde_json::Error::custom("expected a system `error` or `message`"),
            ),
            Some("error") => payload(value).map(Self::Error),
            Some("mirror_error") => payload(value).map(Self::MirrorError),
            Some(subtype) if !subtype.is_empty() => Ok(Self::Unknown(value)),
            _ => Err(serde_json::Error::custom(
                "expected a nonempty string system `subtype`",
            )),
        }
    }
}

/// Decodes a recognized payload without copying the tags into its extra fields.
fn payload<T: DeserializeOwned>(mut value: Value) -> Result<T, serde_json::Error> {
    if let Value::Object(fields) = &mut value {
        fields.remove("type");
        fields.remove("subtype");
    }
    serde_json::from_value(value)
}

/// Session configuration reported at the start of a turn.
#[derive(Clone, Debug, Deserialize)]
pub struct Init {
    /// Working directory.
    pub cwd: String,
    /// Available tools.
    pub tools: Vec<String>,
    /// Configured MCP servers and their connection states.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerStatus>,
    /// Selected model identifier.
    pub model: String,
    /// Reported mode, which can differ from the launch flag.
    #[serde(rename = "permissionMode")]
    pub permission_mode: String,
    /// Available slash commands.
    #[serde(default)]
    pub slash_commands: Vec<String>,
    /// Commands whose interface requires a local terminal.
    #[serde(default)]
    pub terminal_slash_commands: Vec<String>,
    /// Credential source, not the credential itself.
    #[serde(rename = "apiKeySource")]
    pub api_key_source: String,
    /// CLI version.
    pub claude_code_version: String,
    /// Selected output style.
    pub output_style: String,
    /// Available agent types.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Available skills.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Loaded plugins.
    #[serde(default)]
    pub plugins: Vec<Plugin>,
    /// Load failures, if the CLI reports them.
    pub plugin_errors: Option<Vec<PluginError>>,
    /// Advertised protocol features.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Enabled beta features.
    #[serde(default)]
    pub betas: Vec<String>,
    /// Current fast mode state.
    pub fast_mode_state: Option<String>,
    /// Reason fast mode is unavailable.
    pub fast_mode_disabled_reason: Option<String>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional configuration fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A plugin loaded for the session.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Plugin {
    /// Historical name-only entry.
    Name(String),
    /// Plugin descriptor.
    Details {
        /// Plugin name.
        name: String,
        /// Installation path or built-in location.
        path: Option<String>,
        /// Plugin origin, including the marketplace when available.
        source: Option<String>,
        /// Version declared by the manifest.
        version: Option<String>,
        /// Additional descriptor fields.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
}

impl Plugin {
    /// Returns the plugin name in either wire representation.
    pub fn name(&self) -> &str {
        match self {
            Self::Name(name) | Self::Details { name, .. } => name,
        }
    }
}

/// Failure to load a configured plugin.
#[derive(Clone, Debug, Deserialize)]
pub struct PluginError {
    /// Plugin identifier or position in the configuration.
    pub plugin: String,
    /// Failure category.
    #[serde(rename = "type")]
    pub kind: String,
    /// Diagnostic text.
    pub message: String,
    /// Resolved plugin directory, when applicable.
    pub path: Option<String>,
    /// Additional diagnostic fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// MCP connection state reported at initialization.
#[derive(Clone, Debug, Deserialize)]
pub struct McpServerStatus {
    /// Configured server name.
    pub name: String,
    /// Connection status.
    pub status: String,
    /// Origin of the server definition.
    pub source: Option<String>,
    /// Connection diagnostic, when available.
    pub error: Option<String>,
    /// Additional server metadata.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Session activity update, which may arrive without session metadata.
#[derive(Clone, Debug, Deserialize)]
pub struct Status {
    /// Current activity. A `null` value clears the preceding status.
    pub status: Option<String>,
    /// Updated permission mode, if reported.
    #[serde(rename = "permissionMode")]
    pub permission_mode: Option<String>,
    /// Outcome of the compaction that just finished.
    pub compact_result: Option<String>,
    /// Input messages associated with the activity.
    #[serde(default)]
    pub user_message_uuids: Vec<String>,
    /// Session identifier.
    pub session_id: Option<String>,
    /// Event identifier.
    pub uuid: Option<String>,
    /// Additional status fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A boundary between the original context and its compacted replacement.
#[derive(Clone, Debug, Deserialize)]
pub struct CompactBoundary {
    /// Compaction trigger and accounting.
    pub compact_metadata: CompactMetadata,
    /// Predecessor in the logical transcript.
    pub logical_parent_uuid: Option<String>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional boundary fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Context compaction statistics.
#[derive(Clone, Debug, Deserialize)]
pub struct CompactMetadata {
    /// Cause of compaction.
    pub trigger: String,
    /// Context size before compaction.
    pub pre_tokens: u64,
    /// Context size after compaction.
    pub post_tokens: Option<u64>,
    /// Running total of discarded tokens.
    pub cumulative_dropped_tokens: Option<u64>,
    /// Elapsed compaction time in milliseconds.
    pub duration_ms: Option<u64>,
    /// Additional compaction fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Launch of a task, including a subagent invocation.
#[derive(Clone, Debug, Deserialize)]
pub struct TaskStarted {
    /// Task identifier across lifecycle events.
    pub task_id: String,
    /// Identifier of this run of the task.
    pub run_id: Option<String>,
    /// Tool invocation that launched the task.
    pub tool_use_id: Option<String>,
    /// Description of the requested work.
    pub description: String,
    /// Kind of task.
    pub task_type: Option<String>,
    /// Selected agent type for a subagent task.
    pub subagent_type: Option<String>,
    /// Whether the task started in the background.
    pub is_backgrounded: Option<bool>,
    /// Nesting depth of a spawned agent.
    pub spawn_depth: Option<u32>,
    /// Instructions passed to the agent.
    pub prompt: Option<String>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional launch fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Progress and cumulative usage of a running task.
#[derive(Clone, Debug, Deserialize)]
pub struct TaskProgress {
    /// Task identifier.
    pub task_id: String,
    /// Identifier of this run of the task.
    pub run_id: Option<String>,
    /// Tool invocation that launched the task.
    pub tool_use_id: Option<String>,
    /// Current activity.
    pub description: String,
    /// Selected agent type for a subagent task.
    pub subagent_type: Option<String>,
    /// Most recent tool used by the task.
    pub last_tool_name: Option<String>,
    /// Resource usage so far.
    pub usage: TaskUsage,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional progress fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Incremental task update. A terminal patch can be the last event for a task.
#[derive(Clone, Debug, Deserialize)]
pub struct TaskUpdated {
    /// Task identifier.
    pub task_id: String,
    /// Identifier of this run of the task.
    pub run_id: Option<String>,
    /// Tool invocation that launched the task.
    pub tool_use_id: Option<String>,
    /// Changed task fields.
    pub patch: TaskPatch,
    /// Session identifier.
    pub session_id: Option<String>,
    /// Event identifier.
    pub uuid: Option<String>,
    /// Additional update fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Changes to a task's state, not a complete snapshot.
#[derive(Clone, Debug, Deserialize)]
pub struct TaskPatch {
    /// Raw task state, including `killed` rather than `stopped`.
    pub status: Option<String>,
    /// Completion timestamp in milliseconds since the Unix epoch.
    pub end_time: Option<u64>,
    /// Additional changed fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Outcome of a completed, failed or stopped task.
#[derive(Clone, Debug, Deserialize)]
pub struct TaskNotification {
    /// Task identifier.
    pub task_id: String,
    /// Identifier of this run of the task.
    pub run_id: Option<String>,
    /// Tool invocation that launched the task.
    pub tool_use_id: Option<String>,
    /// Terminal state reported by the CLI.
    pub status: String,
    /// Path to the task's output.
    pub output_file: String,
    /// Summary of the outcome.
    pub summary: String,
    /// Final resource usage, when available.
    pub usage: Option<TaskUsage>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional outcome fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Cumulative resource usage of a task.
#[derive(Clone, Debug, Deserialize)]
pub struct TaskUsage {
    /// Total tokens consumed.
    pub total_tokens: u64,
    /// Number of tool invocations.
    pub tool_uses: u64,
    /// Elapsed task time in milliseconds.
    pub duration_ms: u64,
    /// Additional usage fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Running thinking token estimate, separate from final turn accounting.
#[derive(Clone, Debug, Deserialize)]
pub struct ThinkingTokens {
    /// Current estimate.
    pub estimated_tokens: u64,
    /// Change since the previous estimate.
    pub estimated_tokens_delta: i64,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional estimate fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A retryable API failure, not a terminal turn result.
#[derive(Clone, Debug, Deserialize)]
pub struct ApiRetry {
    /// Retry attempt number.
    pub attempt: u32,
    /// Retry limit.
    pub max_retries: u32,
    /// Delay before retrying in milliseconds.
    pub retry_delay_ms: u64,
    /// HTTP status, if a response was received.
    pub error_status: Option<u16>,
    /// API error category.
    pub error: String,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional retry fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A diagnostic emitted outside a turn result.
#[derive(Clone, Debug, Deserialize)]
pub struct SystemError {
    /// Text or structured error details, absent for message-only diagnostics.
    pub error: Option<Value>,
    /// Accompanying diagnostic text.
    pub message: Option<String>,
    /// Session identifier.
    pub session_id: Option<String>,
    /// Event identifier.
    pub uuid: Option<String>,
    /// Additional diagnostic fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Nonfatal failure to mirror a transcript to external storage.
#[derive(Clone, Debug, Deserialize)]
pub struct MirrorError {
    /// Storage diagnostic.
    pub error: String,
    /// Key identifying the affected session or subagent transcript.
    pub key: Option<Map<String, Value>>,
    /// Session identifier.
    pub session_id: Option<String>,
    /// Event identifier.
    pub uuid: Option<String>,
    /// Additional diagnostic fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Offline checks for subtype dispatch and compatibility.
#[cfg(test)]
mod tests {
    use serde_json::{Value, from_value, json};

    use super::SystemMessage;

    /// Checks nullable status and compaction accounting from CLI `2.1.299`.
    #[test]
    fn compaction_records() {
        let status = from_value(json!({
            "type": "system", "subtype": "status", "status": null, "compact_result": "success"
        }))
        .expect("parse status");
        let SystemMessage::Status(status) = status else {
            panic!("expected status");
        };
        assert_eq!(status.status, None);
        assert_eq!(status.compact_result.as_deref(), Some("success"));

        let boundary = from_value(json!({
            "type": "system", "subtype": "compact_boundary", "session_id": "s", "uuid": "b",
            "compact_metadata": {"trigger": "manual", "pre_tokens": 16, "post_tokens": 824},
            "logical_parent_uuid": "p", "future": true
        }))
        .expect("parse boundary");
        let SystemMessage::CompactBoundary(boundary) = boundary else {
            panic!("expected compaction boundary");
        };
        assert_eq!(boundary.envelope.session_id, "s");
        assert_eq!(boundary.compact_metadata.post_tokens, Some(824));
        assert_eq!(Value::Object(boundary.extra), json!({"future": true}));
    }

    /// A task can terminate via a patch without a notification or envelope.
    #[test]
    fn terminal_task_patch() {
        let update = from_value(json!({
            "type": "system", "subtype": "task_updated", "task_id": "t", "run_id": "r",
            "patch": {"status": "killed", "end_time": 1_798_612_256_117_u64, "future": [1]}
        }))
        .expect("parse update");
        let SystemMessage::TaskUpdated(update) = update else {
            panic!("expected task update");
        };
        assert_eq!(update.patch.status.as_deref(), Some("killed"));
        assert_eq!(update.patch.extra["future"], json!([1]));
    }

    /// Only unrecognized subtypes fall back to the original JSON object.
    #[test]
    fn unknown_is_not_malformed() {
        let record = json!({"type": "system", "subtype": "future", "details": [null, 1]});
        let message: SystemMessage = from_value(record.clone()).expect("unknown subtype");
        assert_eq!(message.subtype(), "future");
        assert!(matches!(message, SystemMessage::Unknown(raw) if raw == record));
        for invalid in [
            json!({"type": "result", "subtype": "future"}),
            json!({"type": "system", "subtype": false}),
            json!({"type": "system", "subtype": ""}),
            json!({"type": "system", "subtype": "error"}),
            json!({"type": "system", "subtype": "task_started", "task_id": "t"}),
            json!({"type": "system", "subtype": "status", "status": 1}),
        ] {
            assert!(from_value::<SystemMessage>(invalid).is_err());
        }
    }
}
