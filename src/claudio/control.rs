//! Bidirectional control records. Encoders include the terminating LF.
//!
//! Decoding has no side effects. In particular a successful reply can be an
//! echo of a denial. Correlate replies before calling
//! [`HostRequest::decode_success`].
//! Tool input, account metadata and diagnostics can contain sensitive data.

use serde::{
    Deserialize, Serialize, Serializer,
    de::{DeserializeOwned, Error as _},
};
use serde_json::{Error, Map, Result, Value, from_value};

use super::{
    PermissionMode,
    unique::{self, Unique},
};

/// An object with protocol-specific or tool-defined fields.
type Object = Map<String, Value>;

/// A request initiated by the host. Serialization yields the inner payload.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum HostRequest {
    /// Queries session capabilities without registering callbacks or servers.
    Initialize,
    /// Asks the CLI to interrupt active work.
    Interrupt,
    /// Changes the selected model.
    SetModel {
        /// Model identifier or alias.
        model: String,
    },
    /// Changes the permission policy, not the prompt transport.
    SetPermissionMode {
        /// Requested policy.
        #[serde(serialize_with = "serialize_mode")]
        mode: PermissionMode,
    },
    /// Queries MCP connections without modifying them.
    McpStatus,
    /// Queries context window occupancy.
    GetContextUsage,
}

/// Uses control names rather than launch flags.
fn serialize_mode<S: Serializer>(
    mode: &PermissionMode,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(mode.control_name())
}

impl HostRequest {
    /// Encodes the complete request including the terminating LF.
    pub fn encode(&self, request_id: &str) -> Result<String> {
        encode(Outbound::Request {
            request_id: nonblank(request_id)?,
            request: self,
        })
    }

    /// Decodes the inner body of a correlated [`Response::Success`].
    pub fn decode_success(&self, response: Option<Object>) -> Result<Success> {
        let mut body = response.unwrap_or_default();
        if has_decision_fields(&body) {
            return Err(Error::custom("unexpected permission reply"));
        }
        Ok(match self {
            Self::Initialize => Success::Initialize(from_value(Value::Object(body))?),
            Self::Interrupt => Success::Interrupt {
                still_queued: body
                    .remove("still_queued")
                    .map(from_value)
                    .transpose()?
                    .unwrap_or_default(),
            },
            Self::SetModel { .. } => Success::SetModel,
            Self::SetPermissionMode { .. } => Success::SetPermissionMode {
                mode: label(&body, "mode")?.to_owned(),
            },
            Self::McpStatus => Success::McpStatus {
                mcp_servers: take(&mut body, "mcpServers")?,
            },
            Self::GetContextUsage => Success::GetContextUsage(from_value(Value::Object(body))?),
        })
    }
}

/// The result of a successful host request.
#[derive(Clone, Debug)]
pub enum Success {
    /// Session discovery.
    Initialize(Box<Initialize>),
    /// Acknowledgement, not evidence that the CLI is idle.
    Interrupt {
        /// Command UUIDs reported as remaining in the queue, if any.
        still_queued: Vec<String>,
    },
    /// Model change acknowledged.
    SetModel,
    /// Permission policy reported after the change.
    SetPermissionMode {
        /// Effective mode, which can differ from the launch spelling.
        mode: String,
    },
    /// MCP connection snapshot.
    McpStatus {
        /// Configured servers and their connection states.
        mcp_servers: Vec<McpServer>,
    },
    /// Context window snapshot.
    GetContextUsage(Box<ContextUsage>),
}

/// Session discovery data, distinct from a per-turn `system/init` record.
#[derive(Clone, Debug, Deserialize)]
pub struct Initialize {
    /// Available slash commands.
    pub commands: Vec<Command>,
    /// Model choices, including aliases.
    pub models: Vec<Model>,
    /// Advertised protocol capabilities.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Additional session metadata, potentially including account details.
    #[serde(flatten)]
    pub extra: Object,
}

/// A command advertised by the CLI.
#[derive(Clone, Debug, Deserialize)]
pub struct Command {
    /// Command name without the slash.
    pub name: String,
    /// Help text.
    pub description: Option<String>,
    /// Additional command metadata.
    #[serde(flatten)]
    pub extra: Object,
}

/// A model advertised by the CLI.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    /// Selectable model identifier or alias.
    pub value: String,
    /// Human-readable label.
    pub display_name: Option<String>,
    /// Additional model metadata, including feature flags.
    #[serde(flatten)]
    pub extra: Object,
}

/// The same connection details reported at session initialization.
pub type McpServer = super::system::McpServerStatus;

/// Token counts for the active context window.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    /// Tokens in use.
    pub total_tokens: u64,
    /// Effective context capacity.
    pub max_tokens: u64,
    /// Capacity before adjustments.
    pub raw_max_tokens: Option<u64>,
    /// Utilization reported by the CLI.
    pub percentage: Option<f64>,
    /// Model used to estimate token counts.
    pub model: Option<String>,
    /// Breakdown of context occupancy.
    #[serde(default)]
    pub categories: Vec<ContextCategory>,
    /// Additional accounting and display metadata.
    #[serde(flatten)]
    pub extra: Object,
}

/// One category in a context usage report.
#[derive(Clone, Debug, Deserialize)]
pub struct ContextCategory {
    /// Category label.
    pub name: String,
    /// Tokens attributed to this category.
    pub tokens: u64,
    /// Additional category metadata.
    #[serde(flatten)]
    pub extra: Object,
}

/// A request from the CLI, without a session envelope.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Unique")]
pub struct ControlRequest {
    /// Opaque identifier to echo in the reply.
    pub request_id: String,
    /// Requested action.
    pub request: Request,
}

impl TryFrom<Unique> for ControlRequest {
    type Error = Error;

    fn try_from(value: Unique) -> Result<Self> {
        let mut fields = value.object()?;
        check_type(&fields, "control_request")?;
        Ok(Self {
            request_id: label(&fields, "request_id")?.to_owned(),
            request: take(&mut fields, "request")?,
        })
    }
}

/// A CLI request payload. Use [`encode_error`] for unsupported requests.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Unique")]
pub enum Request {
    /// Requests an explicit decision about one tool invocation.
    CanUseTool(Box<CanUseTool>),
    /// An unsupported request, including its subtype.
    Unknown(Value),
}

impl TryFrom<Unique> for Request {
    type Error = Error;

    fn try_from(value: Unique) -> Result<Self> {
        let mut fields = value.object()?;
        if label(&fields, "subtype")? != "can_use_tool" {
            return Ok(Self::Unknown(Value::Object(fields)));
        }
        fields.remove("subtype");
        let tool: Box<CanUseTool> = from_value(Value::Object(fields))?;
        nonblank(&tool.tool_name)?;
        nonblank(&tool.tool_use_id)?;
        if let Some(id) = &tool.agent_id {
            nonblank(id)?;
        }
        Ok(Self::CanUseTool(tool))
    }
}

/// Permission prompt. Suggested policy changes are data, never grants.
#[derive(Clone, Debug, Deserialize)]
pub struct CanUseTool {
    /// Tool to invoke.
    pub tool_name: String,
    /// Invocation identifier, distinct from the control request ID.
    pub tool_use_id: String,
    /// Proposed arguments.
    #[serde(deserialize_with = "unique::arguments")]
    pub input: Object,
    /// Requesting subagent, if any.
    pub agent_id: Option<String>,
    /// Path that triggered the check.
    pub blocked_path: Option<String>,
    /// Proposed policy updates for inspection only.
    pub permission_suggestions: Option<Vec<Object>>,
    /// Primary prompt text.
    pub title: Option<String>,
    /// Short action label.
    pub display_name: Option<String>,
    /// Additional information about the invocation.
    pub description: Option<String>,
    /// Explanation of why approval was requested.
    pub decision_reason: Option<String>,
    /// Whether automatic checking was skipped.
    pub auto_mode_unchecked: Option<bool>,
    /// Additional prompt metadata.
    #[serde(flatten)]
    pub extra: Object,
}

/// A reply in either direction, including echoed replies.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Unique")]
pub struct ControlResponse {
    /// Nested reply carrying the correlation ID.
    pub response: Response,
}

impl ControlResponse {
    /// Returns the nested correlation ID.
    pub fn request_id(&self) -> &str {
        self.response.request_id()
    }
}

impl TryFrom<Unique> for ControlResponse {
    type Error = Error;

    fn try_from(value: Unique) -> Result<Self> {
        let mut fields = value.object()?;
        check_type(&fields, "control_response")?;
        Ok(Self {
            response: take(&mut fields, "response")?,
        })
    }
}

/// A reply before correlation with its request.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Unique")]
pub enum Response {
    /// A completed exchange, not necessarily permission to run a tool.
    Success {
        /// Opaque request identifier.
        request_id: String,
        /// Request-specific body, absent for some acknowledgements.
        response: Option<Object>,
        /// Additional reply fields, including pending request snapshots.
        extra: Object,
    },
    /// The peer could not handle the request.
    Error {
        /// Opaque request identifier.
        request_id: String,
        /// Peer-supplied diagnostic.
        error: String,
        /// Additional error details.
        extra: Object,
    },
    /// An unrecognized reply subtype.
    Unknown {
        /// Opaque request identifier.
        request_id: String,
        /// Entire inner reply, including the subtype and identifier.
        raw: Value,
    },
}

impl Response {
    /// Returns the identifier supplied by the requester.
    pub fn request_id(&self) -> &str {
        match self {
            Self::Success { request_id, .. }
            | Self::Error { request_id, .. }
            | Self::Unknown { request_id, .. } => request_id,
        }
    }
}

impl TryFrom<Unique> for Response {
    type Error = Error;

    fn try_from(value: Unique) -> Result<Self> {
        let mut fields = value.object()?;
        let request_id = label(&fields, "request_id")?.to_owned();
        let success = match label(&fields, "subtype")? {
            "success" => true,
            "error" => false,
            _ => {
                return Ok(Self::Unknown {
                    request_id,
                    raw: Value::Object(fields),
                });
            }
        };
        fields.remove("request_id");
        fields.remove("subtype");
        if !success {
            return Ok(Self::Error {
                request_id,
                error: take(&mut fields, "error")?,
                extra: fields,
            });
        }
        if fields.contains_key("error") || has_decision_fields(&fields) {
            return Err(Error::custom("ambiguous control response"));
        }
        let response = match fields.remove("response") {
            None | Some(Value::Null) => None,
            Some(Value::Object(body)) => {
                check_decision(&body)?;
                Some(body)
            }
            _ => return Err(Error::custom("expected control response object")),
        };
        Ok(Self::Success {
            request_id,
            response,
            extra: fields,
        })
    }
}

/// Identifies even a partial decision so it cannot pass as an acknowledgement.
fn has_decision_fields(body: &Object) -> bool {
    body.contains_key("behavior")
        || body.contains_key("updatedInput")
        || body.contains_key("updatedPermissions")
}

/// Rejects malformed permission echoes without granting or applying anything.
fn check_decision(body: &Object) -> Result<()> {
    if !has_decision_fields(body) {
        return Ok(());
    }
    match label(body, "behavior")? {
        "allow"
            if body.get("updatedInput").is_some_and(Value::is_object)
                && body.get("updatedPermissions").is_none_or(Value::is_array) =>
        {
            Ok(())
        }
        "deny"
            if body.get("message").is_some_and(Value::is_string)
                && !body.contains_key("updatedInput")
                && !body.contains_key("updatedPermissions") =>
        {
            Ok(())
        }
        _ => Err(Error::custom("invalid permission decision")),
    }
}

/// Withdrawal of a pending request, not a decision.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Unique")]
pub struct ControlCancelRequest {
    /// Identifier of the withdrawn request.
    pub request_id: String,
}

impl TryFrom<Unique> for ControlCancelRequest {
    type Error = Error;

    fn try_from(value: Unique) -> Result<Self> {
        let fields = value.object()?;
        check_type(&fields, "control_cancel_request")?;
        Ok(Self {
            request_id: label(&fields, "request_id")?.to_owned(),
        })
    }
}

/// Checks a complete record's discriminator.
fn check_type(fields: &Object, kind: &str) -> Result<()> {
    if label(fields, "type")? != kind {
        return Err(Error::custom("unexpected control record type"));
    }
    Ok(())
}

/// Reads a required nonblank string without normalizing it.
fn label<'a>(fields: &'a Object, key: &'static str) -> Result<&'a str> {
    nonblank(
        fields
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| Error::missing_field(key))?,
    )
}

/// Rejects missing identity or discriminator information.
fn nonblank(text: &str) -> Result<&str> {
    if text.trim().is_empty() {
        return Err(Error::custom("expected nonblank control field"));
    }
    Ok(text)
}

/// Decodes one required field, leaving the rest intact.
fn take<T: DeserializeOwned>(fields: &mut Object, key: &'static str) -> Result<T> {
    from_value(
        fields
            .remove(key)
            .ok_or_else(|| Error::missing_field(key))?,
    )
}

/// A permission decision for one invocation. Never updates saved permissions.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "behavior")]
pub enum Decision {
    /// Allows only the supplied arguments for this invocation.
    #[serde(rename = "allow")]
    AllowOnce {
        /// Explicitly approved input, possibly edited by the host.
        #[serde(rename = "updatedInput")]
        input: Object,
    },
    /// Rejects the invocation without failing the control exchange.
    #[serde(rename = "deny")]
    Deny {
        /// Explanation to send to the CLI.
        message: String,
    },
}

/// Encodes a permission reply including the terminating LF.
pub fn encode_decision(request_id: &str, decision: &Decision) -> Result<String> {
    encode(Outbound::Response {
        response: Reply::Success {
            request_id: nonblank(request_id)?,
            response: decision,
        },
    })
}

/// Encodes a protocol error including the terminating LF.
pub fn encode_error(request_id: &str, message: &str) -> Result<String> {
    encode(Outbound::Response {
        response: Reply::Error {
            request_id: nonblank(request_id)?,
            error: message,
        },
    })
}

/// Encodes a request withdrawal including the terminating LF.
pub fn encode_cancel(request_id: &str) -> Result<String> {
    encode(Outbound::Cancel {
        request_id: nonblank(request_id)?,
    })
}

/// Borrowed envelope for host output.
#[derive(Serialize)]
#[serde(tag = "type")]
enum Outbound<'a> {
    /// Host-initiated control.
    #[serde(rename = "control_request")]
    Request {
        /// Host-assigned ID.
        request_id: &'a str,
        /// Inner payload.
        request: &'a HostRequest,
    },
    /// Answer to a CLI request.
    #[serde(rename = "control_response")]
    Response {
        /// Correlated answer.
        response: Reply<'a>,
    },
    /// Withdrawal of an outstanding request.
    #[serde(rename = "control_cancel_request")]
    Cancel {
        /// Previously assigned ID.
        request_id: &'a str,
    },
}

/// Answers the host can send to the CLI.
#[derive(Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
enum Reply<'a> {
    /// Explicit answer to a permission request.
    Success {
        /// CLI-assigned ID.
        request_id: &'a str,
        /// One-off decision.
        response: &'a Decision,
    },
    /// Request handling failed.
    Error {
        /// CLI-assigned ID.
        request_id: &'a str,
        /// Host-supplied diagnostic.
        error: &'a str,
    },
}

/// Frames one compact JSON object.
fn encode(record: Outbound<'_>) -> Result<String> {
    let mut line = serde_json::to_string(&record)?;
    line.push('\n');
    Ok(line)
}

/// Compatibility checks for host, CLI and echoed control records.
#[cfg(test)]
mod tests {
    use serde_json::{Value, from_value, json};

    use super::{
        ControlCancelRequest, ControlRequest, ControlResponse, Decision, HostRequest,
        PermissionMode, Request, Response, Success, encode_cancel, encode_decision, encode_error,
    };

    /// Checks the framing as well as the JSON payload.
    fn record(line: String) -> Value {
        let payload = line.strip_suffix('\n').expect("missing LF");
        assert!(!payload.contains(['\n', '\r']));
        serde_json::from_str(payload).expect("valid JSON record")
    }

    /// Host requests select the reply schema even for empty acknowledgements.
    #[test]
    fn host_exchange_matches_cli_2_1_299() -> serde_json::Result<()> {
        let request = HostRequest::SetPermissionMode {
            mode: PermissionMode::Manual,
        };
        assert_eq!(
            record(request.encode("mode")?),
            json!({
                "type":"control_request", "request_id":"mode",
                "request":{"subtype":"set_permission_mode", "mode":"default"}
            })
        );
        let Success::SetPermissionMode { mode } =
            request.decode_success(from_value(json!({"mode":"default"}))?)?
        else {
            panic!("expected mode")
        };
        assert_eq!(mode, "default");
        let reply: ControlResponse = from_value(json!({
            "type":"control_response", "response":{
                "subtype":"success", "request_id":"init", "pending_permission_requests":[],
                "response":{
                    "commands":[{"name":"help"}],
                    "models":[{"value":"default", "supportsEffort":true}],
                    "capabilities":["test"]
                }
            }
        }))?;
        let Response::Success {
            response, extra, ..
        } = reply.response
        else {
            panic!("expected success")
        };
        assert_eq!(extra["pending_permission_requests"], json!([]));
        let Success::Initialize(init) = HostRequest::Initialize.decode_success(response)? else {
            panic!("expected discovery")
        };
        assert_eq!(init.commands[0].name, "help");
        assert_eq!(init.models[0].extra["supportsEffort"], true);
        assert_eq!(init.capabilities, ["test"]);
        assert!(matches!(
            HostRequest::SetModel {
                model: "sonnet".into()
            }
            .decode_success(None)?,
            Success::SetModel
        ));
        let body = from_value(json!({"still_queued":["next"]}))?;
        assert!(matches!(HostRequest::Interrupt.decode_success(body)?,
            Success::Interrupt { still_queued } if still_queued == ["next"]));
        let body = from_value(json!({"mcpServers":[]}))?;
        assert!(matches!(HostRequest::McpStatus.decode_success(body)?,
            Success::McpStatus { mcp_servers } if mcp_servers.is_empty()));
        let body = from_value(json!({"totalTokens":42,"maxTokens":1000}))?;
        assert!(matches!(HostRequest::GetContextUsage.decode_success(body)?,
            Success::GetContextUsage(usage) if usage.total_tokens == 42));
        assert!(HostRequest::Initialize.decode_success(None).is_err());
        Ok(())
    }

    /// Permission decisions cannot be confused with host acknowledgements.
    #[test]
    fn permission_replies_are_not_host_acknowledgements() -> serde_json::Result<()> {
        let request: ControlRequest = from_value(json!({
            "type":"control_request", "request_id":"p", "request":{
                "subtype":"can_use_tool", "tool_name":"Write", "tool_use_id":"t", "agent_id":"a",
                "input":{"content":"hello\n"}, "permission_suggestions":[{"type":"setMode"}]
            }
        }))?;
        let Request::CanUseTool(tool) = request.request else {
            panic!("expected permission request")
        };
        assert_eq!(tool.agent_id.as_deref(), Some("a"));
        for (decision, expected) in [
            (
                Decision::AllowOnce { input: tool.input },
                json!({"behavior":"allow","updatedInput":{"content":"hello\n"}}),
            ),
            (
                Decision::Deny {
                    message: "No".into(),
                },
                json!({"behavior":"deny","message":"No"}),
            ),
        ] {
            let reply = record(encode_decision(&request.request_id, &decision)?);
            assert_eq!(
                reply,
                json!({
                    "type":"control_response",
                    "response":{"request_id":"p","subtype":"success","response":expected}
                })
            );
            let reply: ControlResponse = from_value(reply)?;
            let Response::Success { response, .. } = reply.response else {
                panic!("expected success")
            };
            assert!(HostRequest::Interrupt.decode_success(response).is_err());
        }
        let cancel: ControlCancelRequest = from_value(record(encode_cancel("p")?))?;
        assert_eq!(cancel.request_id, "p");
        Ok(())
    }

    /// Unknown operations remain available for inspection and rejection.
    #[test]
    fn unsupported_payloads_preserve_details_and_correlation() -> serde_json::Result<()> {
        let payload = json!({"subtype":"future","opaque":{"data":1}});
        let request: ControlRequest =
            from_value(json!({"type":"control_request","request_id":"x","request":payload}))?;
        assert!(matches!(request.request, Request::Unknown(raw) if raw == payload));
        let error: ControlResponse =
            from_value(record(encode_error(&request.request_id, "Unsupported")?))?;
        assert_eq!(error.request_id(), "x");
        assert!(matches!(error.response, Response::Error { error, .. } if error == "Unsupported"));
        let payload = json!({"subtype":"future","request_id":"y","data":[1]});
        let response: Response = from_value(payload.clone())?;
        assert_eq!(response.request_id(), "y");
        assert!(matches!(response, Response::Unknown { raw, .. } if raw == payload));
        Ok(())
    }

    /// Incomplete requests or decisions fail closed.
    #[test]
    fn malformed_approvals_do_not_fall_back_to_unknown() {
        for (key, bad) in [
            ("tool_name", json!("")),
            ("tool_use_id", Value::Null),
            ("input", Value::Null),
            ("input", json!([])),
            ("permission_suggestions", json!([false])),
        ] {
            let mut request =
                json!({"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"t","input":{}});
            request[key] = bad;
            assert!(from_value::<Request>(request).is_err());
        }
        for body in [
            json!({"behavior":"allow"}),
            json!({"behavior":"allow","updatedInput":null}),
            json!({"behavior":"deny"}),
            json!({"updatedInput":{}}),
            json!([]),
        ] {
            assert!(
                from_value::<Response>(
                    json!({"subtype":"success","request_id":"p","response":body})
                )
                .is_err()
            );
        }
        let misplaced = json!({
            "type":"control_response", "request_id":"wrong-level",
            "response":{"subtype":"success"}
        });
        assert!(from_value::<ControlResponse>(misplaced).is_err());
    }
}
