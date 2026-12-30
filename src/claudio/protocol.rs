//! Newline-delimited JSON for `claude --print --output-format stream-json`.
//!
//! The CLI wraps [`crate::anthropic`] messages and events in session metadata.
//! Use [`parse_line`] for live output and [`parse_output`] to check a completed
//! run. Messages can include sensitive prompts, tool inputs and tool results.

use std::{
    fmt,
    process::{ExitStatus, Output},
};

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::Value;

use crate::anthropic::{
    Content, Message, Role, ServerToolUsage, StreamEvent, StreamingMessage, Tagged,
};

/// Error from running `claude`.
#[derive(thiserror::Error)]
pub enum RunError {
    /// Process exited with non-zero status.
    #[error("process exited with {status}")]
    ProcessFailed {
        /// Process exit status.
        status: ExitStatus,
        /// Captured stderr.
        stderr: String,
    },
    /// No output messages received.
    #[error("no output messages")]
    NoMessages,
    /// The CLI did not finish the turn with a result.
    #[error("missing result")]
    MissingResult,
    /// The CLI reported a failed turn.
    #[error("claude error: {}", result_error(.messages).unwrap_or("unknown"))]
    ResultError {
        /// All messages including the error result.
        messages: Vec<OutputMessage>,
    },
    /// Failed to parse a message.
    #[error("failed to parse message")]
    Parse(#[from] serde_json::Error),
}

impl fmt::Debug for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProcessFailed { status, .. } => f
                .debug_struct("ProcessFailed")
                .field("status", status)
                .finish_non_exhaustive(),
            Self::ResultError { .. } => f.debug_struct("ResultError").finish_non_exhaustive(),
            Self::NoMessages => f.write_str("NoMessages"),
            Self::MissingResult => f.write_str("MissingResult"),
            Self::Parse(error) => f
                .debug_struct("Parse")
                .field("line", &error.line())
                .field("column", &error.column())
                .finish_non_exhaustive(),
        }
    }
}

/// Returns the first failed turn's diagnostic, even if other events followed.
fn result_error(messages: &[OutputMessage]) -> Option<&str> {
    let failed = messages.iter().find_map(|message| match message {
        OutputMessage::Result(result) if result.is_error() => Some(result),
        _ => None,
    })?;
    let fallback = match failed.subtype.as_str() {
        "success" => "request failed",
        subtype => subtype,
    };
    Some(
        failed
            .errors
            .iter()
            .chain(&failed.result)
            .find(|text| !text.is_empty())
            .map_or(fallback, String::as_str),
    )
}

/// Parses one line of CLI output, skipping blank lines.
pub fn parse_line(line: &str) -> Option<Result<OutputMessage, serde_json::Error>> {
    parse_bytes(line.as_bytes())
}

/// Parses a line without replacing invalid UTF-8 in captured process output.
fn parse_bytes(line: &[u8]) -> Option<Result<OutputMessage, serde_json::Error>> {
    (!line.trim_ascii().is_empty()).then(|| serde_json::from_slice(line))
}

/// Parses captured CLI output and checks that all turns succeeded.
///
/// A failed result takes precedence over a non-zero exit status, since the CLI
/// can report failures on stdout alone. Notifications may follow a result.
/// Malformed messages, empty output and unfinished turns are errors.
///
/// # Example
///
/// ```no_run
/// use claus::claudio::{CliBuilder, protocol::{parse_output, OutputMessage}};
///
/// let output = CliBuilder::headless()
///     .prompt("Hello")
///     .build()
///     .output()
///     .expect("failed to run");
///
/// for msg in parse_output(&output).expect("claude failed") {
///     match msg {
///         OutputMessage::Assistant(a) => {
///             println!("Assistant: {:?}", a.message.content);
///         }
///         OutputMessage::Result(r) => {
///             println!("Done: ${:.4}", r.total_cost_usd);
///         }
///         _ => {}
///     }
/// }
/// ```
pub fn parse_output(output: &Output) -> Result<Vec<OutputMessage>, RunError> {
    let parsed = output
        .stdout
        .split(|&byte| byte == b'\n')
        .filter_map(parse_bytes)
        .collect::<Result<Vec<_>, _>>();

    let messages = match parsed {
        Ok(messages) if result_error(&messages).is_some() => {
            return Err(RunError::ResultError { messages });
        }
        _ if !output.status.success() => {
            return Err(RunError::ProcessFailed {
                status: output.status,
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        other => other?,
    };

    let last = messages
        .iter()
        .rev()
        .find(|msg| !matches!(msg, OutputMessage::Unknown(_)));
    match last {
        Some(OutputMessage::Result(_)) => Ok(messages),
        None if messages.is_empty() => Err(RunError::NoMessages),
        _ => Err(RunError::MissingResult),
    }
}

/// Session metadata shared by CLI messages.
#[derive(Clone, Debug, Deserialize)]
pub struct Envelope {
    /// Session identifier.
    pub session_id: String,
    /// Parent tool use ID if this message is part of a tool execution.
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
    /// Message UUID.
    pub uuid: String,
}

/// One JSON object from the CLI's output stream.
///
/// Unrecognized types and system subtypes retain their full JSON payload.
/// Malformed messages of a recognized type fail deserialization.
#[derive(Debug, Deserialize)]
#[serde(try_from = "Tagged")]
pub enum OutputMessage {
    /// Session initialization.
    System(SystemMessage),
    /// Wrapped Anthropic API streaming event.
    StreamEvent(StreamEventMessage),
    /// Complete assistant message.
    Assistant(AssistantMessage),
    /// Echoed user message or tool result.
    User(UserMessage),
    /// Final result of a conversation turn.
    Result(ResultMessage),
    /// Unmodeled message, including non-initialization system events.
    Unknown(Value),
}

impl TryFrom<Tagged> for OutputMessage {
    type Error = serde_json::Error;

    fn try_from(tagged: Tagged) -> Result<Self, Self::Error> {
        let value = tagged.into_value();
        match value["type"].as_str() {
            Some("system") => match value["subtype"].as_str() {
                Some("init") => serde_json::from_value(value).map(Self::System),
                Some(_) => Ok(Self::Unknown(value)),
                None => Err(Self::Error::custom("expected a string system `subtype`")),
            },
            Some("stream_event") => serde_json::from_value(value).map(Self::StreamEvent),
            Some("assistant") => serde_json::from_value(value).map(Self::Assistant),
            Some("user") => serde_json::from_value(value).map(Self::User),
            Some("result") => serde_json::from_value(value).map(Self::Result),
            Some(_) => Ok(Self::Unknown(value)),
            None => Err(Self::Error::custom("expected a string message `type`")),
        }
    }
}

/// System initialization message.
///
/// Sent at the start of a session with configuration details.
#[derive(Clone, Debug, Deserialize)]
pub struct SystemMessage {
    /// Message subtype (e.g., `"init"`).
    pub subtype: String,
    /// Current working directory.
    pub cwd: String,
    /// Available tools.
    pub tools: Vec<String>,
    /// Configured MCP servers.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerStatus>,
    /// Model identifier.
    pub model: String,
    /// Permission mode.
    #[serde(rename = "permissionMode")]
    pub permission_mode: String,
    /// Available slash commands.
    #[serde(default)]
    pub slash_commands: Vec<String>,
    /// API key source.
    #[serde(rename = "apiKeySource")]
    pub api_key_source: String,
    /// CLI version.
    pub claude_code_version: String,
    /// Output style.
    pub output_style: String,
    /// Available agents.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Available skills.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Names of loaded plugins.
    #[serde(default, deserialize_with = "plugin_names")]
    pub plugins: Vec<String>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
}

/// Plugin entry in an initialization message.
#[derive(Deserialize)]
#[serde(untagged)]
enum Plugin {
    /// Bare plugin name.
    Name(String),
    /// Plugin metadata.
    Details {
        /// Name of the loaded plugin.
        name: String,
    },
}

/// Extracts plugin names from either supported wire representation.
fn plugin_names<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let plugins = Vec::<Plugin>::deserialize(deserializer)?;
    Ok(plugins
        .into_iter()
        .map(|plugin| match plugin {
            Plugin::Name(name) | Plugin::Details { name } => name,
        })
        .collect())
}

/// MCP server status in system init.
#[derive(Clone, Debug, Deserialize)]
pub struct McpServerStatus {
    /// Server name.
    pub name: String,
    /// Connection status.
    pub status: String,
}

/// Wrapped Anthropic streaming event.
///
/// Emitted with `--include-partial-messages`.
#[derive(Debug, Deserialize)]
pub struct StreamEventMessage {
    /// The Anthropic streaming event.
    pub event: StreamEvent,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
}

/// Assistant response with session metadata.
#[derive(Debug, Deserialize)]
pub struct AssistantMessage {
    /// The complete Anthropic message.
    pub message: StreamingMessage,
    /// CLI error category, if the request failed.
    pub error: Option<String>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
}

/// Echoed user message or tool result.
#[derive(Clone, Debug, Deserialize)]
pub struct UserMessage {
    /// The user message content.
    pub message: Message,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
    /// Tool-specific metadata accompanying a tool result.
    pub tool_use_result: Option<Value>,
}

/// Final result of a conversation turn.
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
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// API call duration in milliseconds.
    #[serde(default)]
    pub duration_api_ms: u64,
    /// Number of conversation turns.
    #[serde(default)]
    pub num_turns: u32,
    /// Final text result.
    pub result: Option<String>,
    /// Total cost in USD.
    #[serde(default)]
    pub total_cost_usd: f64,
    /// Token usage statistics.
    pub usage: ResultUsage,
    /// Per-model usage breakdown.
    #[serde(default, rename = "modelUsage")]
    pub model_usage: serde_json::Map<String, Value>,
    /// Permission denials during this turn.
    #[serde(default)]
    pub permission_denials: Vec<Value>,
    /// Session metadata.
    #[serde(flatten)]
    pub envelope: Envelope,
}

impl ResultMessage {
    /// Checks for a failed API request or a turn that ended in an error subtype.
    pub fn is_error(&self) -> bool {
        self.is_error || self.subtype != "success"
    }
}

/// The CLI emits both absent and null values for unavailable usage data.
fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Token usage statistics in result message.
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
    /// Tokens in 1-hour ephemeral cache.
    #[serde(default)]
    pub ephemeral_1h_input_tokens: u32,
    /// Tokens in 5-minute ephemeral cache.
    #[serde(default)]
    pub ephemeral_5m_input_tokens: u32,
}

/// User message for `--input-format stream-json`, one per line on stdin.
#[derive(Clone, Serialize)]
pub struct InputMessage {
    /// Message type (always `"user"`).
    #[serde(rename = "type")]
    message_type: &'static str,
    /// Parent tool use ID, or `null` for a top-level user message.
    pub parent_tool_use_id: Option<String>,
    /// The message content.
    pub message: Message,
}

impl fmt::Debug for InputMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputMessage").finish_non_exhaustive()
    }
}

impl InputMessage {
    /// Creates a text input message.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            message_type: "user",
            parent_tool_use_id: None,
            message: Message::from_text(Role::User, text),
        }
    }

    /// Creates an input message with custom content blocks.
    pub fn with_content(content: Vec<Content>) -> Self {
        Self {
            message_type: "user",
            parent_tool_use_id: None,
            message: Message {
                role: Role::User,
                content,
            },
        }
    }
}

/// Offline fixtures for CLI envelopes, turns and process failures.
#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    use serde_json::{Value, json};

    use super::{InputMessage, OutputMessage, RunError, parse_line, parse_output};
    use crate::anthropic::{Content, StreamEvent};

    /// Constructs captured CLI output from newline-delimited messages.
    fn output(messages: &[Value]) -> Output {
        let mut stdout = Vec::new();
        for message in messages {
            serde_json::to_writer(&mut stdout, message).expect("serialize fixture");
            stdout.extend_from_slice(b"\r\n");
        }
        Output {
            status: ExitStatus::default(),
            stdout,
            stderr: Vec::new(),
        }
    }

    /// Builds a successful result for a single turn.
    fn result() -> Value {
        json!({
            "type": "result", "subtype": "success", "is_error": false,
            "session_id": "session", "uuid": "result", "duration_ms": 42,
            "usage": {}, "result": "hello"
        })
    }

    /// Checks initialization with both plugin names and plugin metadata.
    #[test]
    fn parse_system_init() {
        let json = r#"{
            "type": "system",
            "subtype": "init",
            "cwd": "/home/user/project",
            "session_id": "6484002d-24fe-4f95-ad4b-6bf7130f1fcb",
            "tools": ["Bash", "Read", "Write"],
            "mcp_servers": [],
            "model": "claude-opus-4-5-20251101",
            "permissionMode": "default",
            "slash_commands": ["commit"],
            "apiKeySource": "none",
            "claude_code_version": "2.1.17",
            "output_style": "default",
            "agents": [],
            "skills": [],
            "plugins": ["legacy", {"name": "review", "path": "/plugins/review"}],
            "uuid": "f34a0e91-06ae-426c-9e5c-317a7572ff29"
        }"#;

        let msg: OutputMessage = serde_json::from_str(json).expect("parse");
        match msg {
            OutputMessage::System(sys) => {
                assert_eq!(sys.subtype, "init");
                assert_eq!(sys.cwd, "/home/user/project");
                assert_eq!(sys.tools, vec!["Bash", "Read", "Write"]);
                assert_eq!(sys.model, "claude-opus-4-5-20251101");
                assert_eq!(sys.permission_mode, "default");
                assert_eq!(sys.plugins, ["legacy", "review"]);
            }
            _ => panic!("expected System variant"),
        }
    }

    /// Extracts usage statistics from the turn result.
    #[test]
    fn parse_result_success() {
        let json = r#"{
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "duration_ms": 2633,
            "duration_api_ms": 2600,
            "num_turns": 1,
            "result": "hello",
            "session_id": "6484002d-24fe-4f95-ad4b-6bf7130f1fcb",
            "total_cost_usd": 0.12779625,
            "usage": {
                "input_tokens": 3,
                "cache_creation_input_tokens": 20429,
                "cache_read_input_tokens": 0,
                "output_tokens": 4,
                "server_tool_use": {"web_search_requests": 0, "web_fetch_requests": 0},
                "service_tier": "standard",
                "cache_creation": {
                    "ephemeral_1h_input_tokens": 0,
                    "ephemeral_5m_input_tokens": 20429
                }
            },
            "modelUsage": {},
            "permission_denials": [],
            "uuid": "4e5d6b84-6129-47b3-bba6-fdb375aa7b3d"
        }"#;

        let msg: OutputMessage = serde_json::from_str(json).expect("parse");
        match msg {
            OutputMessage::Result(res) => {
                assert_eq!(res.subtype, "success");
                assert!(!res.is_error());
                assert_eq!(res.duration_ms, 2633);
                assert_eq!(res.result, Some("hello".to_string()));
                assert_eq!(res.usage.input_tokens, 3);
                assert_eq!(res.usage.cache_creation_input_tokens, 20429);
            }
            _ => panic!("expected Result variant"),
        }
    }

    /// Unavailable accounting details must not invalidate a completed turn.
    #[test]
    fn accepts_nullable_usage_details() {
        let mut turn = result();
        turn["usage"] = json!({
            "input_tokens": 9, "output_tokens": 3,
            "cache_creation_input_tokens": null, "cache_read_input_tokens": null,
            "server_tool_use": null, "service_tier": null, "cache_creation": null,
        });
        parse_output(&output(&[turn])).expect("completed turn");
    }

    /// Retains the assistant error category separately from message content.
    #[test]
    fn parse_assistant_error() {
        let json = r#"{
            "type": "assistant",
            "error": "authentication_failed",
            "message": {
                "model": "claude-opus-4-5-20251101",
                "id": "msg_016erzjGS5oTB6Q8uohJEpAs",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Authentication failed"}],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {
                    "input_tokens": 3,
                    "output_tokens": 1
                }
            },
            "parent_tool_use_id": null,
            "session_id": "6484002d-24fe-4f95-ad4b-6bf7130f1fcb",
            "uuid": "9e40ea6e-9f3e-43e1-a6c0-59e9de6c347f"
        }"#;

        let msg: OutputMessage = serde_json::from_str(json).expect("parse");
        match msg {
            OutputMessage::Assistant(asst) => {
                assert_eq!(asst.error.as_deref(), Some("authentication_failed"));
                assert_eq!(asst.message.content.len(), 1);
                assert!(asst.envelope.parent_tool_use_id.is_none());
            }
            _ => panic!("expected Assistant variant"),
        }
    }

    /// Writes a top-level user message without logging its text.
    #[test]
    fn serialize_input_text() {
        let input = InputMessage::text("hello world");
        let json = serde_json::to_value(&input).expect("serialize");

        assert!(!format!("{input:?}").contains("hello world"));
        assert_eq!(json.get("parent_tool_use_id"), Some(&Value::Null));
        assert_eq!(json["type"], "user");
        assert_eq!(json["message"]["role"], "user");
        assert_eq!(json["message"]["content"][0]["type"], "text");
        assert_eq!(json["message"]["content"][0]["text"], "hello world");
    }

    /// Preserves auxiliary messages before, between and after typed messages.
    #[test]
    fn parse_turn_with_notifications() {
        let status = json!({"type":"system", "subtype":"status", "status":"compacting"});
        let limit = json!({"type":"rate_limit_event", "rate_limit_info":{"status":"allowed"}});
        let suggestion = json!({"type":"prompt_suggestion", "suggestion":"Continue"});
        let captured = output(&[
            status.clone(),
            json!({
                "type": "stream_event", "session_id": "session", "uuid": "start",
                "event": {"type": "message_stop"}
            }),
            json!({
                "type": "assistant", "session_id": "session", "uuid": "assistant",
                "message": {
                    "type": "message", "role": "assistant", "id": "msg_1", "model": "opus",
                    "content": [{
                        "type": "tool_use", "id": "toolu_1", "name": "Read",
                        "input": {"file_path": "/tmp/hello.txt"}, "caller": {"type": "direct"}
                    }],
                    "stop_reason": null, "stop_sequence": null, "stop_details": null,
                    "usage": {"input_tokens": 3, "output_tokens": 1}
                }
            }),
            limit.clone(),
            json!({
                "type": "user", "session_id": "session", "uuid": "user",
                "message": {"role": "user", "content": [{
                    "type": "tool_result", "tool_use_id": "toolu_1", "content": "hello"
                }]},
                "tool_use_result": {"type": "text", "file": {"filePath": "/tmp/hello.txt"}}
            }),
            result(),
            suggestion.clone(),
        ]);
        let messages = parse_output(&captured).expect("complete turn");
        let [
            OutputMessage::Unknown(first),
            OutputMessage::StreamEvent(event),
            OutputMessage::Assistant(assistant),
            OutputMessage::Unknown(middle),
            OutputMessage::User(user),
            OutputMessage::Result(_),
            OutputMessage::Unknown(last),
        ] = messages.as_slice()
        else {
            panic!("unexpected message sequence");
        };
        assert_eq!((first, middle, last), (&status, &limit, &suggestion));
        assert!(matches!(event.event, StreamEvent::MessageStop));
        assert!(matches!(
            assistant.message.content.as_slice(),
            [Content::ToolUse(_)]
        ));
        assert!(matches!(
            user.message.content.as_slice(),
            [Content::ToolResult(_)]
        ));
        assert!(user.tool_use_result.is_some());
    }

    /// Neither a later notification nor a successful turn erases a failure.
    #[test]
    fn detects_both_kinds_of_result_error() {
        let mut limit = result();
        limit
            .as_object_mut()
            .expect("result object")
            .remove("result");
        limit["subtype"] = json!("error_max_turns");
        limit["errors"] = json!(["turn limit exceeded"]);
        let error = parse_output(&output(&[limit, result()])).expect_err("failed first turn");
        assert_eq!(error.to_string(), "claude error: turn limit exceeded");
        assert!(matches!(error, RunError::ResultError { .. }));

        let mut api = result();
        api["is_error"] = json!(true);
        api["result"] = json!("authentication failed");
        let captured = output(&[api, json!({"type":"system", "subtype":"hook_response"})]);
        let error = parse_output(&captured).expect_err("API failure");
        assert_eq!(error.to_string(), "claude error: authentication failed");
        assert!(!format!("{error:?}").contains("authentication failed"));
        let RunError::ResultError { messages } = error else {
            panic!("expected failed result")
        };
        assert_eq!(messages.len(), 2);
    }

    /// Distinguishes process failures from errors reported on stdout.
    #[cfg(unix)]
    #[test]
    fn nonzero_exit_with_and_without_result_error() {
        let mut failed = output(&[]);
        failed.status = ExitStatus::from_raw(1 << 8);
        failed.stderr = b"bad option".to_vec();
        let Err(RunError::ProcessFailed { stderr, .. }) = parse_output(&failed) else {
            panic!("expected a process failure");
        };
        assert_eq!(stderr, "bad option");
        let mut api = result();
        api["is_error"] = json!(true);
        failed.stdout = output(&[api]).stdout;
        assert!(matches!(
            parse_output(&failed),
            Err(RunError::ResultError { .. })
        ));
    }

    /// Does not mistake corrupt known messages or incomplete turns for success.
    #[test]
    fn rejects_invalid_and_incomplete_output() {
        let ambiguous = r#"{"type":"result","subtype":"success","is_error":true,"is_error":false,
            "duration_ms":1,"usage":{},"session_id":"session","uuid":"event"}"#;
        assert!(parse_line(ambiguous).expect("nonempty line").is_err());
        assert!(parse_line(" \r").is_none());
        assert!(matches!(
            parse_output(&output(&[])),
            Err(RunError::NoMessages)
        ));
        let notification = json!({"type":"system", "subtype":"future"});
        assert!(matches!(
            parse_output(&output(&[notification])),
            Err(RunError::MissingResult)
        ));
        for invalid in [
            json!({}),
            json!({"type":42}),
            json!({"type":"system"}),
            json!({"type":"system", "subtype":"init"}),
            json!({"type":"assistant"}),
            json!({"type":"result", "is_error":true}),
        ] {
            assert!(matches!(
                parse_output(&output(&[invalid, result()])),
                Err(RunError::Parse(_))
            ));
        }
    }
}
