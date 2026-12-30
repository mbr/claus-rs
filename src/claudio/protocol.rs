//! Record codec for bidirectional `stream-json` sessions.
//!
//! [`InputMessage::encode`] returns one JSON record including LF. Use ordinary
//! Serde serialization for the same object without framing.
//! [`Record::decode`] takes one complete UTF-8 record, with or without LF.
//! [`parse_line`] skips blank lines. Neither interprets history as live input.
//! Callers own byte framing, bounds, backpressure and the original bytes. Both
//! the records and detailed deserialization errors can contain private data.
//! [`parse_output`] is for completed one-shot runs only.

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    process::{ExitStatus, Output},
};

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::{Map, Value};

use super::{
    control::{
        ControlCancelRequest, ControlRequest, ControlResponse, Decision, HostRequest, Reply,
        serialize_id,
    },
    system::SystemMessage,
    unique::Unique,
};
use crate::anthropic::{
    Content, Message, Role, ServerToolUsage, StopReason, StreamEvent, StreamingMessage, ToolResult,
};

/// A decoded output record with an exact view of the caller's bytes.
///
/// Archive `raw` rather than serializing the typed projection: extensions,
/// whitespace and even the representation of message content may differ.
pub struct Record<'a> {
    /// Original bytes including any supplied line ending.
    pub raw: &'a [u8],
    /// Typed projection, independent of the lifetime of the input.
    pub message: OutputMessage,
}

impl<'a> Record<'a> {
    /// Decodes one nonblank record without consuming any subsequent bytes.
    pub fn decode(raw: &'a [u8]) -> serde_json::Result<Self> {
        Ok(Self {
            raw,
            message: serde_json::from_slice(raw)?,
        })
    }
}

/// Parses one line of CLI output, skipping blank lines.
pub fn parse_line(line: &str) -> Option<serde_json::Result<OutputMessage>> {
    (!line.trim_ascii().is_empty()).then(|| serde_json::from_str(line))
}

/// The first malformed record in a process capture.
pub struct InvalidRecord {
    /// One-based physical line number, including blank lines.
    pub line: usize,
    /// May quote private content; deliberately not part of the error chain.
    pub detail: serde_json::Error,
}

/// Error checking a completed CLI invocation. Inspect details privately.
#[derive(thiserror::Error)]
pub enum RunError {
    /// Non-zero exit without a decoded failure result.
    #[error("process exited with {status}")]
    ProcessFailed {
        /// Process exit status.
        status: ExitStatus,
        /// Captured diagnostics, possibly sensitive.
        stderr: String,
        /// Successfully decoded records, if any.
        messages: Vec<OutputMessage>,
        /// First malformed record, if present.
        invalid: Option<InvalidRecord>,
    },
    /// No records received.
    #[error("no output messages")]
    NoMessages,
    /// No result or the last turn did not finish.
    #[error("missing result")]
    MissingResult {
        /// Partial transcript, including any terminal diagnostic.
        messages: Vec<OutputMessage>,
        /// Captured diagnostics, possibly sensitive.
        stderr: String,
    },
    /// The CLI reported a failed turn, even if a subsequent turn succeeded.
    #[error("CLI reported a failed turn")]
    ResultError {
        /// All decoded messages, including failures and subsequent events.
        messages: Vec<OutputMessage>,
        /// First malformed record, if present.
        invalid: Option<InvalidRecord>,
        /// Process exit status, independent of the result flag.
        status: ExitStatus,
        /// Captured diagnostics, possibly sensitive.
        stderr: String,
    },
    /// A malformed record in the process output.
    #[error("invalid CLI record on line {}", .0.line)]
    Parse(InvalidRecord),
}

impl fmt::Debug for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Checks all results in captured stdout, not just the final record.
///
/// Any failed result takes precedence over process exit status. Otherwise
/// require a clean exit and a result for the final turn. Notifications and
/// terminal command lifecycle events can follow that result. This check is not
/// a live completion rule and cannot account for commands the CLI never saw.
///
/// ```no_run
/// use claus::claudio::{CliBuilder, protocol::{parse_output, OutputMessage}};
///
/// let output = CliBuilder::headless().prompt("Hello").build().output()?;
/// for message in parse_output(&output)? {
///     if let OutputMessage::Result(result) = message {
///         println!("{}", result.result.as_deref().unwrap_or_default());
///     }
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn parse_output(output: &Output) -> Result<Vec<OutputMessage>, RunError> {
    let mut messages = Vec::new();
    let mut invalid = None;
    let mut failed = false;
    for (index, line) in output.stdout.split(|&byte| byte == b'\n').enumerate() {
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice::<OutputMessage>(line) {
            Ok(message) => {
                failed |= matches!(&message, OutputMessage::Result(result) if result.is_error());
                messages.push(message);
            }
            Err(detail) => {
                invalid.get_or_insert(InvalidRecord {
                    line: index + 1,
                    detail,
                });
            }
        }
    }
    if failed || !output.status.success() {
        let status = output.status;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(if failed {
            RunError::ResultError {
                messages,
                invalid,
                status,
                stderr,
            }
        } else {
            RunError::ProcessFailed {
                invalid,
                status,
                stderr,
                messages,
            }
        });
    }
    if let Some(error) = invalid {
        return Err(RunError::Parse(error));
    }
    if messages.is_empty() {
        return Err(RunError::NoMessages);
    }
    if !complete(&messages) {
        return Err(RunError::MissingResult {
            messages,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(messages)
}

/// Session and causal metadata. Control records have a separate envelope.
#[derive(Clone, Debug, Deserialize)]
pub struct Envelope {
    /// Native session identifier, stable across resumption.
    pub session_id: String,
    /// Parent tool use for nested agent activity.
    pub parent_tool_use_id: Option<String>,
    /// Event UUID, or the original input UUID on a replay.
    pub uuid: Option<String>,
    /// Originating subagent, when supplied.
    pub agent_id: Option<String>,
    /// Originating prompt, not the UUID of this event.
    pub user_message_uuid: Option<String>,
    /// Input UUIDs associated with a batched request.
    #[serde(default)]
    pub user_message_uuids: Vec<String>,
    /// Native timestamp, retained without conversion.
    pub timestamp: Option<String>,
}

/// A CLI output record. Unfamiliar types retain their complete JSON object.
#[derive(Debug, Deserialize)]
#[non_exhaustive]
#[serde(try_from = "Unique")]
pub enum OutputMessage {
    /// Initialization, status, compaction, tasks and other notifications.
    System(SystemMessage),
    /// Wrapped API event, which may overlap a complete assistant record.
    StreamEvent(StreamEventMessage),
    /// Complete assistant output.
    Assistant(AssistantMessage),
    /// Replayed prompt, synthetic input or tool result.
    User(UserMessage),
    /// Turn result, not necessarily the final record for a command.
    Result(ResultMessage),
    /// Admission or completion of a caller-identified command.
    CommandLifecycle(CommandLifecycle),
    /// Rate-limit status or warning.
    RateLimit(RateLimitEvent),
    /// Request from the CLI that needs a host response.
    ControlRequest(ControlRequest),
    /// CLI response or echo of a host response.
    ControlResponse(ControlResponse),
    /// Withdrawal of an outstanding CLI request.
    ControlCancelRequest(ControlCancelRequest),
    /// Unrecognized type with its original tag and payload.
    Unknown(Value),
}

/// Checks a completed capture for unfinished commands or a truncated last turn.
fn complete(messages: &[OutputMessage]) -> bool {
    let mut active = BTreeSet::new();
    let mut result = false;
    for message in messages {
        match message {
            OutputMessage::CommandLifecycle(command) => match command.state {
                CommandState::Queued | CommandState::Started => {
                    active.insert(&command.command_uuid);
                    result = false;
                }
                CommandState::Completed | CommandState::Cancelled => {
                    active.remove(&command.command_uuid);
                }
                CommandState::Unknown(_) => {}
            },
            OutputMessage::System(SystemMessage::Init(_))
            | OutputMessage::StreamEvent(_)
            | OutputMessage::Assistant(_)
            | OutputMessage::User(_) => result = false,
            OutputMessage::Result(_) => result = true,
            _ => {}
        }
    }
    result && active.is_empty()
}

impl TryFrom<Unique> for OutputMessage {
    type Error = serde_json::Error;

    fn try_from(Unique(mut value): Unique) -> Result<Self, Self::Error> {
        match value["type"].as_str() {
            Some("system") => serde_json::from_value(value).map(Self::System),
            Some("stream_event") => serde_json::from_value(value).map(Self::StreamEvent),
            Some("assistant") => {
                if let Some(text) = value["message"]["content"].as_str() {
                    value["message"]["content"] = serde_json::to_value([Content::from_text(text)])?;
                }
                let assistant: AssistantMessage = serde_json::from_value(value)?;
                if assistant.message.role != Role::Assistant {
                    return Err(Self::Error::custom("unexpected assistant role"));
                }
                Ok(Self::Assistant(assistant))
            }
            Some("user") => {
                let user: UserMessage = serde_json::from_value(value)?;
                if user.message.role != Role::User {
                    return Err(Self::Error::custom("unexpected user role"));
                }
                Ok(Self::User(user))
            }
            Some("result") => serde_json::from_value(value).map(Self::Result),
            Some("command_lifecycle") => serde_json::from_value(value).map(Self::CommandLifecycle),
            Some("rate_limit_event") => serde_json::from_value(value).map(Self::RateLimit),
            Some("control_request") => {
                ControlRequest::try_from(Unique(value)).map(Self::ControlRequest)
            }
            Some("control_response") => {
                ControlResponse::try_from(Unique(value)).map(Self::ControlResponse)
            }
            Some("control_cancel_request") => {
                ControlCancelRequest::try_from(Unique(value)).map(Self::ControlCancelRequest)
            }
            Some(kind) if !kind.is_empty() => Ok(Self::Unknown(value)),
            _ => Err(Self::Error::custom("expected a string message `type`")),
        }
    }
}

/// An observed transition for a particular input command.
#[derive(Debug, Deserialize)]
pub struct CommandLifecycle {
    /// UUID supplied with the input, distinct from the event's UUID.
    pub command_uuid: String,
    /// State reported by the process.
    pub state: CommandState,
    /// Session and event identifiers.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Additional state information, including future state payloads.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Native command lifecycle, independent of model and turn completion.
#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CommandState {
    /// Accepted into the queue.
    Queued,
    /// Started processing.
    Started,
    /// Finished processing.
    Completed,
    /// Cancelled by the CLI.
    Cancelled,
    /// State not recognized by this decoder.
    #[serde(untagged)]
    Unknown(String),
}

/// Rate-limit update independent of turn completion.
#[derive(Debug, Deserialize)]
pub struct RateLimitEvent {
    /// Current limits and warning details.
    pub rate_limit_info: RateLimitInfo,
    /// Associated session when provided.
    pub session_id: Option<String>,
    /// Event identifier when provided.
    pub uuid: Option<String>,
}

/// Quota metadata reported by the CLI.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitInfo {
    /// Native status, including unfamiliar values.
    pub status: String,
    /// Reset time in Unix seconds.
    #[serde(alias = "resets_at")]
    pub resets_at: Option<i64>,
    /// Applicable limit window.
    #[serde(alias = "rate_limit_type")]
    pub rate_limit_type: Option<String>,
    /// Fraction used, when reported.
    pub utilization: Option<f64>,
    /// Other limits and overage details.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A wrapped incremental API event.
#[derive(Debug, Deserialize)]
pub struct StreamEventMessage {
    /// Event with any associated content block index.
    pub event: StreamEvent,
    /// API message being updated, if supplied on the wrapper.
    pub api_message_id: Option<String>,
    /// Session and causal identifiers.
    #[serde(flatten)]
    pub envelope: Envelope,
}

/// Complete assistant output, possibly before the last streaming event.
#[derive(Debug, Deserialize)]
pub struct AssistantMessage {
    /// The CLI may not know the final stop reason yet.
    pub message: StreamingMessage,
    /// CLI error category, if the request failed.
    pub error: Option<String>,
    /// Partial output retained after interruption.
    #[serde(default)]
    pub aborted: bool,
    /// Session and causal identifiers.
    #[serde(flatten)]
    pub envelope: Envelope,
}

/// A user-role message is not necessarily human input.
#[derive(Clone, Debug, Deserialize)]
pub struct UserMessage {
    /// User-role message content.
    pub message: Message,
    /// Whether the CLI replayed a submitted prompt.
    #[serde(default, rename = "isReplay")]
    pub is_replay: bool,
    /// Whether the CLI synthesized this message.
    #[serde(default, rename = "isSynthetic")]
    pub is_synthetic: bool,
    /// Tool-specific structured result accompanying the message.
    pub tool_use_result: Option<Value>,
    /// Execution and permission details for individual results.
    pub tool_result_meta: Option<Value>,
    /// Session and causal identifiers.
    #[serde(flatten)]
    pub envelope: Envelope,
}

impl UserMessage {
    /// Iterates over tool results without treating their text as user input.
    pub fn tool_results(&self) -> impl Iterator<Item = &ToolResult> {
        self.message.content.iter().filter_map(|block| match block {
            Content::ToolResult(result) => Some(result),
            _ => None,
        })
    }
}

/// Final result of one turn, which can include unsuccessful tool calls.
#[derive(Clone, Debug, Deserialize)]
pub struct ResultMessage {
    /// Result subtype (`"success"`, `"error_max_turns"`, etc.).
    pub subtype: String,
    /// Raw CLI flag. Use [`Self::is_error()`] to also check the subtype.
    pub is_error: bool,
    /// Diagnostic messages for error subtypes.
    #[serde(default)]
    pub errors: Vec<String>,
    /// HTTP status of the API error that ended the turn, if available.
    pub api_error_status: Option<u16>,
    /// Reason model generation stopped, if known.
    pub stop_reason: Option<StopReason>,
    /// CLI termination category, independent of the model stop reason.
    pub terminal_reason: Option<String>,
    /// Turn index within this invocation.
    pub result_index: Option<u64>,
    /// Reported queue count, not a guarantee of quiescence.
    pub queued_turn_count: Option<u64>,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// API call duration in milliseconds.
    #[serde(default)]
    pub duration_api_ms: u64,
    /// Number of model turns.
    #[serde(default)]
    pub num_turns: u32,
    /// Final text result.
    pub result: Option<String>,
    /// Structured result if requested by the caller.
    pub structured_output: Option<Value>,
    /// CLI-reported USD cost, not a statement of subscription charges.
    pub total_cost_usd: Option<f64>,
    /// Token usage when measured.
    pub usage: Option<ResultUsage>,
    /// Per-model accounting keyed by the native model identifier.
    #[serde(default, rename = "modelUsage")]
    pub model_usage: BTreeMap<String, ModelUsage>,
    /// Tools denied during the turn.
    #[serde(default)]
    pub permission_denials: Vec<PermissionDenial>,
    /// Session and causal identifiers.
    #[serde(flatten)]
    pub envelope: Envelope,
}

impl ResultMessage {
    /// Checks both the result flag and the result subtype.
    pub fn is_error(&self) -> bool {
        self.is_error || self.subtype != "success"
    }
}

/// Native accounting for a single model.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    /// Input tokens consumed.
    pub input_tokens: Option<u64>,
    /// Output tokens generated.
    pub output_tokens: Option<u64>,
    /// Input tokens retrieved from cache.
    pub cache_read_input_tokens: Option<u64>,
    /// Tokens written to the cache.
    pub cache_creation_input_tokens: Option<u64>,
    /// CLI-reported USD cost for this model.
    #[serde(rename = "costUSD")]
    pub cost_usd: Option<f64>,
    /// Other native counters and model metadata.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A denied tool invocation reported in a turn result.
#[derive(Clone, Debug, Deserialize)]
pub struct PermissionDenial {
    /// Denied tool.
    pub tool_name: String,
    /// Call associated with this denial.
    pub tool_use_id: String,
    /// Original arguments, when available.
    pub tool_input: Option<Value>,
    /// Additional denial metadata.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The CLI emits both absent and null values for unavailable usage data.
fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Token usage statistics in a result message.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ResultUsage {
    /// Input tokens.
    #[serde(default)]
    pub input_tokens: u32,
    /// Cache creation input tokens.
    #[serde(default, deserialize_with = "nullable")]
    pub cache_creation_input_tokens: u32,
    /// Cache read input tokens.
    #[serde(default, deserialize_with = "nullable")]
    pub cache_read_input_tokens: u32,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: u32,
    /// Server tool use statistics.
    #[serde(default, deserialize_with = "nullable")]
    pub server_tool_use: ServerToolUsage,
    /// Service tier.
    #[serde(default, deserialize_with = "nullable")]
    pub service_tier: String,
    /// Cache creation breakdown.
    #[serde(default, deserialize_with = "nullable")]
    pub cache_creation: CacheCreation,
}

/// Cache creation breakdown.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CacheCreation {
    /// Tokens in one-hour ephemeral cache.
    #[serde(default)]
    pub ephemeral_1h_input_tokens: u32,
    /// Tokens in five-minute ephemeral cache.
    #[serde(default)]
    pub ephemeral_5m_input_tokens: u32,
}

/// A user prompt. Set a UUID when the host needs lifecycle notifications.
#[derive(Clone, Serialize)]
pub struct Prompt {
    /// Caller-supplied command UUID for replay and lifecycle correlation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    /// Parent tool use ID, or `null` for a top-level user message.
    pub parent_tool_use_id: Option<String>,
    /// Ordered content blocks.
    pub message: Message,
}

impl Prompt {
    /// Creates a text input message.
    pub fn text(text: impl Into<String>) -> Self {
        Self::with_content(vec![Content::from_text(text)])
    }

    /// Creates an input message with custom content blocks.
    pub fn with_content(content: Vec<Content>) -> Self {
        Self {
            uuid: None,
            parent_tool_use_id: None,
            message: Message {
                role: Role::User,
                content,
            },
        }
    }

    /// Attaches a fresh UUID supplied by the host. Never reuse a command ID.
    pub fn with_uuid(mut self, uuid: impl ToString) -> Self {
        self.uuid = Some(uuid.to_string());
        self
    }
}

/// One stdin record. Supply your own IDs and match replies in the host.
///
/// ```
/// use claus::claudio::{control::HostRequest, protocol::{InputMessage, Prompt}};
///
/// let init = InputMessage::request("init-1", HostRequest::Initialize);
/// let prompt = InputMessage::User(Prompt::text("Hello").with_uuid("da0573ad-d74d-4066-af5e-14adea53be5b"));
/// assert_eq!(init.encode()?, format!("{}\n", serde_json::to_string(&init)?));
/// assert!(prompt.encode()?.ends_with('\n'));
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputMessage {
    /// A user prompt, not a replay of the conversation history.
    User(Prompt),
    /// A host-initiated control request.
    ControlRequest {
        /// Host-assigned correlation ID.
        #[serde(serialize_with = "serialize_id")]
        request_id: String,
        /// Operation and arguments.
        request: HostRequest,
    },
    /// Answer to a CLI request. Its ID is nested inside the response.
    ControlResponse {
        /// Decision or protocol error.
        response: Reply,
    },
    /// Withdrawal of an outstanding host request.
    ControlCancelRequest {
        /// Original control request ID, not a command UUID.
        #[serde(serialize_with = "serialize_id")]
        request_id: String,
    },
}

impl fmt::Debug for InputMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputMessage").finish_non_exhaustive()
    }
}

impl InputMessage {
    /// Creates a single text prompt without an explicit UUID.
    pub fn text(text: impl Into<String>) -> Self {
        Self::User(Prompt::text(text))
    }

    /// Creates a multipart prompt without an explicit UUID.
    pub fn with_content(content: Vec<Content>) -> Self {
        Self::User(Prompt::with_content(content))
    }

    /// Requests an operation with a fresh host-assigned ID.
    pub fn request(id: impl Into<String>, request: HostRequest) -> Self {
        Self::ControlRequest {
            request_id: id.into(),
            request,
        }
    }

    /// Answers a live `can_use_tool` request. The host checks for cancellation.
    pub fn decision(id: impl Into<String>, decision: Decision) -> Self {
        Self::ControlResponse {
            response: Reply::Success {
                request_id: id.into(),
                response: decision,
            },
        }
    }

    /// Reports an unsupported request or other protocol error to the CLI.
    pub fn error(id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ControlResponse {
            response: Reply::Error {
                request_id: id.into(),
                error: message.into(),
            },
        }
    }

    /// Withdraws a control request. Use [`HostRequest::Interrupt`] to stop work.
    pub fn cancel(id: impl Into<String>) -> Self {
        Self::ControlCancelRequest {
            request_id: id.into(),
        }
    }

    /// Encodes a single compact JSON record including its terminating LF.
    pub fn encode(&self) -> serde_json::Result<String> {
        let mut line = serde_json::to_string(self)?;
        line.push('\n');
        Ok(line)
    }
}
