//! Wire types for the [Messages API].
//!
//! [Messages API]: https://platform.claude.com/docs/en/api/messages/create

use std::fmt::{self, Display};

use imbl::Vector;
use schemars::{JsonSchema, schema_for};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, Error as _, MapAccess, Visitor},
};
use serde_json::{Map, Value};

/// Version sent in the `anthropic-version` header.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Default host for API requests.
pub const DEFAULT_ENDPOINT_HOST: &str = "api.anthropic.com";

/// Model used when a request does not specify one.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

/// Request body built by [`crate::MessagesRequestBuilder`].
#[derive(Debug, Serialize)]
pub struct MessagesBody<'a> {
    /// Model ID.
    pub model: &'a str,
    /// Maximum number of tokens to generate.
    pub max_tokens: u32,
    /// Instructions for the conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<&'a str>,
    /// Conversation history, oldest message first.
    pub messages: &'a Vector<Message>,
    /// Tools available to the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<&'a Vector<Tool>>,
    /// Whether to stream the response.
    #[serde(skip_serializing_if = "is_false")]
    pub stream: bool,
}

/// Omits the streaming flag for ordinary requests.
fn is_false(value: &bool) -> bool {
    !value
}

/// Identifies the author of a message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Input from the user or a tool.
    User,
    /// Output from the model.
    Assistant,
}

/// A conversation turn. Iteration yields its content blocks in order.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Message {
    /// Author of the message.
    pub role: Role,
    /// Ordered blocks, with string input normalized to a single text block.
    #[serde(deserialize_with = "deserialize_content")]
    pub content: Vec<Content>,
}

/// Accepts the Messages API's string shorthand as well as an array of blocks.
fn deserialize_content<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Content>, D::Error> {
    /// Both input forms normalize to an ordered sequence of blocks.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        /// Shorthand for a single text block.
        Text(String),
        /// A multipart message.
        Blocks(Vec<Content>),
    }

    Ok(match Input::deserialize(deserializer)? {
        Input::Text(text) => vec![Content::from_text(text)],
        Input::Blocks(blocks) => blocks,
    })
}

impl Message {
    /// Creates a message with a single text block.
    pub fn from_text<S: Into<String>>(role: Role, text: S) -> Self {
        Self {
            role,
            content: vec![Content::from_text(text)],
        }
    }
}

impl IntoIterator for Message {
    type Item = Content;
    type IntoIter = std::vec::IntoIter<Content>;

    fn into_iter(self) -> Self::IntoIter {
        self.content.into_iter()
    }
}

impl<'a> IntoIterator for &'a Message {
    type Item = &'a Content;
    type IntoIter = std::slice::Iter<'a, Content>;

    fn into_iter(self) -> Self::IntoIter {
        self.content.iter()
    }
}

/// A client-side tool available to the model.
///
/// ```
/// use claus::anthropic::Tool;
/// use schemars::JsonSchema;
///
/// #[derive(JsonSchema)]
/// struct StockPrice {
///     /// Stock ticker symbol, e.g. AAPL.
///     ticker: String,
/// }
///
/// let tool = Tool::new::<StockPrice, _, _>("price", "Look up a stock price.");
/// assert_eq!(tool.input_schema["properties"]["ticker"]["type"], "string");
/// ```
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Tool {
    /// Name used to invoke the tool.
    pub name: String,
    /// Instructions for when and how to use the tool.
    pub description: String,
    /// JSON Schema for the tool's input object.
    pub input_schema: Value,
}

impl Tool {
    /// Creates a tool with an input schema derived from `T`.
    pub fn new<T, N, D>(name: N, description: D) -> Self
    where
        T: JsonSchema,
        N: Into<String>,
        D: Into<String>,
    {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: schema_for!(T).to_value(),
        }
    }
}

/// A request to invoke a client-side tool.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ToolUse {
    /// Identifier to return with the result.
    pub id: String,
    /// Tool to invoke.
    pub name: String,
    /// Arguments supplied by the model.
    pub input: Value,
    /// Additional fields to replay, including the tool's caller.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Display for ToolUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({}) with {}", self.name, self.id, self.input)
    }
}

/// The result of executing a client-side tool.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ToolResult {
    /// Identifier of the corresponding [`ToolUse`].
    pub tool_use_id: String,
    /// Output to return to the model.
    pub content: ToolResultContent,
    /// Whether the tool failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Additional fields to replay with the result.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Output of a tool invocation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ToolResultContent {
    /// An ordered sequence of blocks.
    Content(Vec<Content>),
    /// Plain text output.
    String(String),
}

impl Display for ToolResultContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Content(contents) => {
                for (idx, content) in contents.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(" ")?;
                    }
                    content.fmt(f)?;
                }
                Ok(())
            }
            Self::String(string) => f.write_str(string),
        }
    }
}

impl From<String> for ToolResultContent {
    fn from(s: String) -> Self {
        Self::String(s)
    }
}

impl From<&str> for ToolResultContent {
    fn from(s: &str) -> Self {
        Self::String(s.to_owned())
    }
}

impl From<Vec<Content>> for ToolResultContent {
    fn from(content: Vec<Content>) -> Self {
        Self::Content(content)
    }
}

impl ToolResult {
    /// Creates a successful tool result.
    pub fn success<T: Into<ToolResultContent>>(tool_use_id: String, content: T) -> Self {
        Self {
            tool_use_id,
            content: content.into(),
            is_error: None,
            extra: Map::new(),
        }
    }

    /// Creates a result describing why the tool failed.
    pub fn error<T: Into<ToolResultContent>>(tool_use_id: String, error_content: T) -> Self {
        Self {
            is_error: Some(true),
            ..Self::success(tool_use_id, error_content)
        }
    }

    /// Reports an invocation of an unknown tool.
    pub fn unknown_tool<S: AsRef<str>>(tool_use_id: String, tool_name: S) -> Self {
        Self::error(tool_use_id, format!("Unknown tool: {}", tool_name.as_ref()))
    }
}

impl Display for ToolResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_error == Some(true) {
            write!(
                f,
                "Tool result error for {}: {}",
                self.tool_use_id, self.content
            )
        } else {
            write!(f, "Tool result for {}: {}", self.tool_use_id, self.content)
        }
    }
}

/// A page returned by the server's web search tool.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename = "web_search_result")]
pub struct WebSearchResult {
    /// Page title.
    pub title: String,
    /// URL to display as a citation.
    pub url: String,
    /// Opaque page content to pass back to the API.
    pub encrypted_content: String,
    /// Time since the page was published or updated.
    pub page_age: Option<String>,
}

/// Web search can fail independently of the enclosing message.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type")]
pub enum WebSearchToolResultContent {
    /// The server could not complete the search.
    #[serde(rename = "web_search_tool_result_error")]
    Error {
        /// Machine-readable cause of the failure.
        error_code: String,
    },
    /// Pages ordered by relevance.
    #[serde(untagged)]
    Results(Vec<WebSearchResult>),
}

/// A tagged object whose payload is decoded only after identifying its type.
///
/// An untagged fallback would also accept malformed *known* variants. Dispatch
/// on the tag instead so errors in those payloads reach the caller.
pub(crate) struct Tagged {
    /// Wire discriminator.
    kind: String,
    /// Payload without the discriminator.
    fields: Map<String, Value>,
}

/// Rejects ambiguous fields (such as two tool names) before buffering a map.
struct TaggedVisitor;

impl<'de> Visitor<'de> for TaggedVisitor {
    type Value = Tagged;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object with a string `type` field")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tagged, A::Error> {
        let mut fields = Map::new();
        while let Some((name, value)) = map.next_entry()? {
            if fields.insert(name, value).is_some() {
                return Err(A::Error::custom("duplicate field in tagged object"));
            }
        }
        let Some(Value::String(kind)) = fields.remove("type") else {
            return Err(A::Error::custom("expected a string `type` field"));
        };
        Ok(Tagged { kind, fields })
    }
}

impl<'de> Deserialize<'de> for Tagged {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(TaggedVisitor)
    }
}

impl Tagged {
    /// Extracts a required field, leaving any extensions intact.
    fn take<T: DeserializeOwned>(&mut self, key: &'static str) -> Result<T, serde_json::Error> {
        let value = self
            .fields
            .remove(key)
            .ok_or_else(|| serde_json::Error::missing_field(key))?;
        serde_json::from_value(value)
    }

    /// Restores the original object for an unrecognized type.
    pub(crate) fn into_value(mut self) -> Value {
        self.fields
            .insert("type".to_owned(), Value::String(self.kind));
        Value::Object(self.fields)
    }
}

/// A message block. Preserve block order and opaque data when replaying turns.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(try_from = "Tagged", tag = "type", rename_all = "snake_case")]
pub enum Content {
    /// Text generated by the model or supplied by the user.
    Text {
        /// Text of the block.
        text: String,
        /// Additional fields, including citations.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// An image supplied to the model.
    Image {
        /// Image data or reference. Legacy histories stored only a placeholder.
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<Map<String, Value>>,
        /// Additional fields, including image transformations.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// Thinking to replay unchanged in subsequent turns.
    Thinking {
        /// Thinking text, possibly empty.
        thinking: String,
        /// Opaque signature, which may arrive separately during streaming.
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        /// Additional fields to replay with the signature.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// Encrypted thinking to replay unchanged.
    RedactedThinking {
        /// Opaque payload.
        data: String,
        /// Additional fields to replay with the payload.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// A request for the client to run a tool.
    ToolUse(ToolUse),
    /// The client's response to a tool request.
    ToolResult(ToolResult),
    /// A tool invocation handled by the server rather than the client.
    ServerToolUse {
        /// Identifier linking this invocation to its result.
        id: String,
        /// Tool invoked by the server.
        name: String,
        /// Arguments passed to the tool.
        input: Value,
        /// Additional fields, including the tool's caller.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// Outcome of a server-side web search.
    WebSearchToolResult {
        /// Identifier of the corresponding [`Content::ServerToolUse`].
        tool_use_id: String,
        /// Search results or a tool error.
        content: WebSearchToolResultContent,
        /// Additional fields to replay with the result.
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// Unrecognized block, including its original `type`.
    #[serde(untagged)]
    Unknown(Value),
}

impl TryFrom<Tagged> for Content {
    type Error = serde_json::Error;

    fn try_from(mut block: Tagged) -> Result<Self, Self::Error> {
        Ok(match block.kind.as_str() {
            "text" => Self::Text {
                text: block.take("text")?,
                extra: block.fields,
            },
            "image" => Self::Image {
                source: block
                    .fields
                    .remove("source")
                    .map(serde_json::from_value)
                    .transpose()?,
                extra: block.fields,
            },
            "thinking" => Self::Thinking {
                thinking: block.take("thinking")?,
                signature: block
                    .fields
                    .remove("signature")
                    .map(serde_json::from_value)
                    .transpose()?,
                extra: block.fields,
            },
            "redacted_thinking" => Self::RedactedThinking {
                data: block.take("data")?,
                extra: block.fields,
            },
            "tool_use" => Self::ToolUse(serde_json::from_value(Value::Object(block.fields))?),
            "tool_result" => Self::ToolResult(serde_json::from_value(Value::Object(block.fields))?),
            "server_tool_use" => Self::ServerToolUse {
                id: block.take("id")?,
                name: block.take("name")?,
                input: block.take("input")?,
                extra: block.fields,
            },
            "web_search_tool_result" => Self::WebSearchToolResult {
                tool_use_id: block.take("tool_use_id")?,
                content: block.take("content")?,
                extra: block.fields,
            },
            _ => Self::Unknown(block.into_value()),
        })
    }
}

impl Display for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text { text, .. } => f.write_str(text),
            Self::Image { .. } => f.write_str("<image>"),
            Self::Thinking { .. } => f.write_str("<thinking>"),
            Self::RedactedThinking { .. } => f.write_str("<redacted_thinking>"),
            Self::ToolUse(tool_use) => tool_use.fmt(f),
            Self::ToolResult(tool_result) => tool_result.fmt(f),
            Self::ServerToolUse { id, name, .. } => write!(f, "<server_tool_use:{name}({id})>"),
            Self::WebSearchToolResult { tool_use_id, .. } => {
                write!(f, "<web_search_result:{tool_use_id}>")
            }
            Self::Unknown(_) => f.write_str("<unknown>"),
        }
    }
}

impl Content {
    /// Creates a plain text block.
    pub fn from_text<S: Into<String>>(text: S) -> Self {
        Self::Text {
            text: text.into(),
            extra: Map::new(),
        }
    }

    /// Creates an image block from a media type and already encoded base64.
    pub fn from_base64_image(media_type: impl Into<String>, data: impl Into<String>) -> Self {
        let source = Map::from_iter([
            ("type".to_owned(), Value::String("base64".to_owned())),
            ("media_type".to_owned(), Value::String(media_type.into())),
            ("data".to_owned(), Value::String(data.into())),
        ]);
        Self::Image {
            source: Some(source),
            extra: Map::new(),
        }
    }

    /// Borrows the text of a [`Content::Text`] block.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// An [API error](https://platform.claude.com/docs/en/api/errors).
#[derive(Clone, Debug, Deserialize, Serialize, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct ApiError {
    /// Server-defined error category.
    #[serde(rename = "type")]
    pub kind: ApiErrorKind,
    /// Explanation supplied by the server.
    pub message: String,
    /// Additional information, such as a more specific `error_code`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Classifies an [`ApiError`] without relying on its human-readable message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorKind {
    /// The request was invalid.
    #[error("invalid request")]
    InvalidRequestError,
    /// Authentication failed.
    #[error("authentication error")]
    AuthenticationError,
    /// There was a billing or payment problem.
    #[error("billing error")]
    BillingError,
    /// The caller lacks permission for this resource.
    #[error("permission denied")]
    PermissionError,
    /// The requested resource does not exist.
    #[error("not found")]
    NotFoundError,
    /// The request conflicts with the resource's current state.
    #[error("conflict")]
    ConflictError,
    /// The request exceeded the size limit.
    #[error("request too large")]
    RequestTooLarge,
    /// The caller reached a rate or spending limit.
    #[error("rate limit exceeded")]
    RateLimitError,
    /// The server encountered an internal error.
    #[error("API error")]
    ApiError,
    /// The server timed out while processing the request.
    #[error("request timed out")]
    TimeoutError,
    /// The server is temporarily overloaded.
    #[error("API overloaded")]
    OverloadedError,
    /// Unrecognized error type, retained verbatim.
    #[error("{0}")]
    #[serde(untagged)]
    Unknown(String),
}

/// Top-level response to a non-streaming request.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApiResponse {
    /// A response to a messages request.
    Message(MessagesResponse),
    /// The API rejected or failed to process the request.
    Error {
        /// Details supplied by the server.
        error: ApiError,
    },
}

impl ApiResponse {
    /// Returns the response's wire discriminator.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Message(_) => "message",
            Self::Error { .. } => "error",
        }
    }
}

impl TryFrom<ApiResponse> for MessagesResponse {
    type Error = ();

    fn try_from(response: ApiResponse) -> Result<Self, Self::Error> {
        match response {
            ApiResponse::Message(response) => Ok(response),
            ApiResponse::Error { .. } => Err(()),
        }
    }
}

/// Why the model stopped generating a response.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model reached a natural stopping point.
    EndTurn,
    /// The response reached its output token limit.
    MaxTokens,
    /// The model generated a custom stop sequence.
    StopSequence,
    /// The model invoked one or more tools.
    ToolUse,
    /// The server paused a long-running turn.
    PauseTurn,
    /// The model declined to respond.
    Refusal,
    /// The response filled the model's context window.
    ModelContextWindowExceeded,
    /// The server ended a resumable request at its time limit.
    ServerTimeout,
    /// Output failed validation. Discard it and do not execute tool calls.
    SchemaEnforcementFailed,
    /// Unrecognized stop reason, retained verbatim.
    #[serde(untagged)]
    Unknown(String),
}

/// A completed response to a messages request.
#[derive(Debug, Deserialize, Serialize)]
pub struct MessagesResponse {
    /// Identifier of the response.
    pub id: String,
    /// Model that generated the response.
    pub model: String,
    /// Reason generation ended.
    pub stop_reason: StopReason,
    /// Custom stop sequence matched by the model, if any.
    pub stop_sequence: Option<String>,
    /// Additional information about the stop, such as a refusal category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_details: Option<Value>,
    /// Tokens consumed by the request.
    pub usage: Usage,
    /// Assistant turn to append to the conversation.
    #[serde(flatten)]
    pub message: Message,
}

/// Token counts for a request, with unavailable cache counts treated as zero.
#[derive(Debug, Deserialize, Serialize)]
pub struct Usage {
    /// Input tokens not served from cache or written to it.
    pub input_tokens: u32,
    /// Tokens generated by the model.
    pub output_tokens: u32,
    /// Tokens written to the prompt cache.
    #[serde(default, deserialize_with = "cache_tokens")]
    pub cache_creation_input_tokens: u32,
    /// Tokens read from the prompt cache.
    #[serde(default, deserialize_with = "cache_tokens")]
    pub cache_read_input_tokens: u32,
}

/// Treats an explicit `null` like an omitted cache counter.
fn cache_tokens<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    Ok(Option::<u32>::deserialize(deserializer)?.unwrap_or_default())
}

/// Usage of tools executed by the server.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ServerToolUsage {
    /// Number of web searches performed.
    #[serde(default)]
    pub web_search_requests: u32,
    /// Number of web pages fetched.
    #[serde(default)]
    pub web_fetch_requests: u32,
}

/// Cumulative counts in a stream update. Individual counts may be absent.
#[derive(Debug, Deserialize)]
pub struct StreamingUsage {
    /// Input tokens not served from cache or written to it.
    pub input_tokens: Option<u32>,
    /// Tokens generated by the model so far.
    pub output_tokens: Option<u32>,
    /// Tokens written to the prompt cache.
    pub cache_creation_input_tokens: Option<u32>,
    /// Tokens read from the prompt cache.
    pub cache_read_input_tokens: Option<u32>,
    /// Usage of server-side tools.
    pub server_tool_use: Option<ServerToolUsage>,
}

/// An assistant message whose stop reason may not yet be known.
#[derive(Debug, Deserialize)]
pub struct StreamingMessage {
    /// Identifier of the response.
    pub id: String,
    /// Model generating the response.
    pub model: String,
    /// Reason generation ended, once known.
    pub stop_reason: Option<StopReason>,
    /// Custom stop sequence matched by the model, if any.
    pub stop_sequence: Option<String>,
    /// Additional information about the stop, such as a refusal category.
    pub stop_details: Option<Value>,
    /// Token counts at the start of the message.
    pub usage: Usage,
    /// Author of the message.
    pub role: Role,
    /// Ordered blocks, initially empty.
    pub content: Vec<Content>,
    /// Context edits applied by the server.
    pub context_management: Option<Value>,
}

impl StreamingMessage {
    /// Applies the stop information provided by a [`StreamEvent::MessageDelta`].
    pub fn update(&mut self, delta: MessageDelta) {
        if let Some(stop_reason) = delta.stop_reason {
            self.stop_reason = Some(stop_reason);
        }
        if let Some(stop_sequence) = delta.stop_sequence {
            self.stop_sequence = Some(stop_sequence);
        }
        if let Some(stop_details) = delta.stop_details {
            self.stop_details = Some(stop_details);
        }
    }
}

/// A decoded server-sent event from the Messages API.
#[derive(Debug, Deserialize)]
#[serde(try_from = "Tagged")]
pub enum StreamEvent {
    /// Start of a message.
    MessageStart {
        /// Initial message before content blocks arrive.
        message: StreamingMessage,
    },
    /// Start of a content block.
    ContentBlockStart {
        /// Position in the final message.
        index: u32,
        /// Initial block, possibly already complete.
        content_block: Content,
    },
    /// Incremental update to a block.
    ContentBlockDelta {
        /// Position of the block to update.
        index: u32,
        /// Data to append.
        delta: Delta,
    },
    /// End of a content block.
    ContentBlockStop {
        /// Position of the completed block.
        index: u32,
    },
    /// Update to the message as a whole.
    MessageDelta {
        /// Changes to message metadata.
        delta: MessageDelta,
        /// Cumulative usage, not an increment.
        usage: Option<StreamingUsage>,
    },
    /// End of the message.
    MessageStop,
    /// Keepalive without message data.
    Ping,
    /// The server encountered an error during streaming.
    Error {
        /// Details supplied by the server.
        error: ApiError,
    },
    /// Event with an unrecognized string discriminator.
    Unknown {
        /// Value of the `type` field.
        event_type: String,
        /// Complete event, including its discriminator.
        contents: Value,
    },
}

impl TryFrom<Tagged> for StreamEvent {
    type Error = serde_json::Error;

    fn try_from(mut event: Tagged) -> Result<Self, serde_json::Error> {
        Ok(match event.kind.as_str() {
            "message_start" => Self::MessageStart {
                message: event.take("message")?,
            },
            "content_block_start" => Self::ContentBlockStart {
                index: event.take("index")?,
                content_block: event.take("content_block")?,
            },
            "content_block_delta" => Self::ContentBlockDelta {
                index: event.take("index")?,
                delta: event.take("delta")?,
            },
            "content_block_stop" => Self::ContentBlockStop {
                index: event.take("index")?,
            },
            "message_delta" => Self::MessageDelta {
                delta: event.take("delta")?,
                usage: serde_json::from_value(event.fields.remove("usage").unwrap_or_default())?,
            },
            "message_stop" => Self::MessageStop,
            "ping" => Self::Ping,
            "error" => Self::Error {
                error: event.take("error")?,
            },
            _ => Self::Unknown {
                event_type: event.kind.clone(),
                contents: event.into_value(),
            },
        })
    }
}

/// Incremental data for a streaming content block.
#[derive(Debug, Deserialize)]
#[serde(try_from = "Tagged")]
pub enum Delta {
    /// Text to append to a text block.
    TextDelta {
        /// Next text fragment.
        text: String,
    },
    /// Fragment of a tool's input object.
    InputJsonDelta {
        /// Concatenate fragments before parsing as JSON.
        partial_json: String,
    },
    /// Citation to append to a text block.
    CitationsDelta {
        /// Source and location supporting the text.
        citation: Value,
    },
    /// Text to append to a thinking block.
    ThinkingDelta {
        /// Next thinking fragment.
        thinking: String,
    },
    /// Signature for the current thinking block.
    SignatureDelta {
        /// Opaque data to preserve with the block.
        signature: String,
    },
    /// Unrecognized delta, including its original `type`.
    Unknown(Value),
}

impl TryFrom<Tagged> for Delta {
    type Error = serde_json::Error;

    fn try_from(mut delta: Tagged) -> Result<Self, Self::Error> {
        Ok(match delta.kind.as_str() {
            "text_delta" => Self::TextDelta {
                text: delta.take("text")?,
            },
            "input_json_delta" => Self::InputJsonDelta {
                partial_json: delta.take("partial_json")?,
            },
            "citations_delta" => Self::CitationsDelta {
                citation: Value::Object(delta.take("citation")?),
            },
            "thinking_delta" => Self::ThinkingDelta {
                thinking: delta.take("thinking")?,
            },
            "signature_delta" => Self::SignatureDelta {
                signature: delta.take("signature")?,
            },
            _ => Self::Unknown(delta.into_value()),
        })
    }
}

/// Changes to the stop information of a [`StreamingMessage`].
#[derive(Clone, Debug, Deserialize)]
pub struct MessageDelta {
    /// Reason generation ended, once known.
    pub stop_reason: Option<StopReason>,
    /// Custom stop sequence matched by the model, if any.
    pub stop_sequence: Option<String>,
    /// Additional information about the stop, such as a refusal category.
    pub stop_details: Option<Value>,
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::{Value, json};

    use super::{
        ApiErrorKind, Content, Delta, Message, StopReason, StreamEvent, WebSearchToolResultContent,
    };

    /// Embeds an event in another protocol, as in CLI output.
    #[derive(Deserialize)]
    struct Envelope {
        /// Event carried by the protocol.
        event: StreamEvent,
    }

    /// Replayed user messages can use the API's string shorthand.
    #[test]
    fn string_content_becomes_a_text_block() {
        let message: Message =
            serde_json::from_str(r#"{"role":"user","content":"hello"}"#).expect("string shorthand");
        assert_eq!(message.content[0].as_text(), Some("hello"));
    }

    /// Opaque blocks can appear directly in a turn or inside tool results.
    #[test]
    fn message_replay_preserves_opaque_blocks_and_extensions() {
        let wire = json!({
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "", "signature": "opaque", "extra": true},
                {"type": "redacted_thinking", "data": "encrypted"},
                {"type": "text", "text": "hello", "citations": [{"type": "new_location"}]},
                {"type": "future", "payload": [1, null, {"type": "nested"}]},
                {
                    "type": "tool_use", "id": "a", "name": "read", "input": {},
                    "caller": {"type": "direct"}
                }
            ]
        });
        let message: Message = serde_json::from_value(wire.clone()).expect("assistant blocks");
        assert!(matches!(message.content[0], Content::Thinking { .. }));
        assert!(matches!(message.content[3], Content::Unknown(_)));
        assert_eq!(
            serde_json::to_value(message).expect("serialize message"),
            wire
        );

        let result = json!({
            "type": "tool_result", "tool_use_id": "a", "content": [
                {
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}
                },
                {"type": "image"},
                {"type": "future", "opaque": "data"}
            ]
        });
        let block: Content = serde_json::from_value(result.clone()).expect("tool result");
        assert_eq!(
            serde_json::to_value(block).expect("serialize result"),
            result
        );
    }

    /// A tool call must have a single unambiguous name.
    #[test]
    fn rejects_duplicate_tool_names() {
        let input = r#"{"role":"assistant","content":[{
            "type":"tool_use","id":"a","name":"first","name":"second","input":{}
        }]}"#;
        assert!(serde_json::from_str::<Message>(input).is_err());
    }

    /// Thinking can begin before the signature delta arrives.
    #[test]
    fn thinking_can_start_unsigned() {
        let start = json!({"type":"content_block_start", "index":0,
            "content_block":{"type":"thinking", "thinking":""}});
        assert!(matches!(
            serde_json::from_value::<StreamEvent>(start),
            Ok(StreamEvent::ContentBlockStart {
                content_block: Content::Thinking {
                    signature: None,
                    ..
                },
                ..
            })
        ));
    }

    /// Server tools return a result block even if the operation failed.
    #[test]
    fn web_search_replays_results_and_failures() {
        for content in [
            json!([{
                "type": "web_search_result", "title": "Rust", "url": "https://rust-lang.org",
                "encrypted_content": "opaque", "page_age": null
            }]),
            json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}),
        ] {
            let wire = json!({
                "type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": content
            });
            let block: Content = serde_json::from_value(wire.clone()).expect("web search");
            let Content::WebSearchToolResult { content, .. } = &block else {
                panic!("expected a web search result");
            };
            match content {
                WebSearchToolResultContent::Results(pages) => assert_eq!(pages[0].title, "Rust"),
                WebSearchToolResultContent::Error { error_code } => {
                    assert_eq!(error_code, "unavailable")
                }
            }
            assert_eq!(serde_json::to_value(block).expect("serialize search"), wire);
        }
    }

    /// The start and final update provide different parts of a response.
    #[test]
    fn streaming_updates_preserve_stop_details_and_nullable_counts() {
        let start = json!({"type": "message_start", "message": {
            "id": "msg_1", "role": "assistant", "model": "test", "content": [],
            "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 25, "output_tokens": 1, "cache_read_input_tokens": null}
        }});
        let StreamEvent::MessageStart { mut message } =
            serde_json::from_value(start).expect("start")
        else {
            panic!("expected message_start");
        };
        assert_eq!(message.usage.cache_read_input_tokens, 0);
        assert_eq!(message.usage.cache_creation_input_tokens, 0);
        assert_eq!(message.stop_reason, None);

        let update = json!({"type": "message_delta", "delta": {
            "stop_reason": "refusal", "stop_details": {"type": "refusal", "category": "other"}
        }, "usage": {"output_tokens": 38}});
        let StreamEvent::MessageDelta { delta, usage } =
            serde_json::from_value(update).expect("update")
        else {
            panic!("expected message_delta");
        };
        assert_eq!(usage.expect("usage").output_tokens, Some(38));
        message.update(delta);
        assert_eq!(message.stop_reason, Some(StopReason::Refusal));
        assert_eq!(message.stop_details.expect("details")["category"], "other");
    }

    /// A new stop reason should not make a whole conversation unreadable.
    #[test]
    fn stop_reasons_round_trip_including_future_values() {
        for (wire, expected) in [
            (
                "model_context_window_exceeded",
                StopReason::ModelContextWindowExceeded,
            ),
            (
                "schema_enforcement_failed",
                StopReason::SchemaEnforcementFailed,
            ),
            ("server_timeout", StopReason::ServerTimeout),
            ("future", StopReason::Unknown("future".to_owned())),
        ] {
            let reason: StopReason = serde_json::from_value(json!(wire)).expect("stop reason");
            assert_eq!(reason, expected);
            assert_eq!(
                serde_json::to_value(reason).expect("serialize reason"),
                wire
            );
        }
    }

    /// Streamed errors should remain actionable even for new categories.
    #[test]
    fn unknown_errors_retain_the_server_explanation() {
        let wire = json!({"type": "error", "error": {
            "type": "new_error", "message": "try again", "details": {"error_code": "example"}
        }});
        let StreamEvent::Error { error } =
            serde_json::from_value(wire.clone()).expect("error event")
        else {
            panic!("expected an API error");
        };
        assert_eq!(error.kind, ApiErrorKind::Unknown("new_error".to_owned()));
        assert!(error.to_string().contains("try again"));
        assert_eq!(
            serde_json::to_value(error).expect("serialize error"),
            wire["error"]
        );
    }

    /// The fallback must not depend on the caller that decodes the event.
    #[test]
    fn unknown_events_work_at_the_root_and_inside_envelopes() {
        let data = br#"{"type":"future_event","data":[1,2]}"#;
        let wire: Value = serde_json::from_slice(data).expect("event JSON");
        let root = serde_json::from_slice(data).expect("root event");
        let nested: Envelope = serde_json::from_value(json!({"event": wire})).expect("envelope");
        for event in [root, nested.event] {
            let StreamEvent::Unknown {
                event_type,
                contents,
            } = event
            else {
                panic!("expected unknown event");
            };
            assert_eq!(event_type, "future_event");
            assert_eq!(contents, wire);
        }
    }

    /// Only the unrecognized part of a block update needs a fallback.
    #[test]
    fn block_deltas_preserve_the_enclosing_event() {
        for payload in [
            json!({"type": "text_delta", "text": "hello"}),
            json!({"type": "citations_delta", "citation": {"type": "new_location"}}),
            json!({"type": "future_delta", "more": true}),
        ] {
            let wire = json!({"type": "content_block_delta", "index": 2, "delta": payload});
            let StreamEvent::ContentBlockDelta { index, delta } =
                serde_json::from_value(wire).expect("block delta")
            else {
                panic!("expected content block delta");
            };
            assert_eq!(index, 2);
            match delta {
                Delta::TextDelta { text } => assert_eq!(text, payload["text"]),
                Delta::CitationsDelta { citation } => assert_eq!(citation, payload["citation"]),
                Delta::Unknown(value) if payload["type"] == "future_delta" => {
                    assert_eq!(value, payload);
                }
                other => panic!("unexpected delta: {other:?}"),
            }
        }
    }

    /// A bad payload is not evidence that the protocol added a new event.
    #[test]
    fn malformed_known_events_remain_errors() {
        for wire in [
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text"}}),
            json!({
                "type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": 42}
            }),
            json!({"type": "error", "error": {"type": "overloaded_error"}}),
            json!({"type": "message_start"}),
            json!({"type": 123}),
            json!({}),
        ] {
            assert!(
                serde_json::from_value::<StreamEvent>(wire.clone()).is_err(),
                "{wire}"
            );
            assert!(
                serde_json::from_value::<Envelope>(json!({"event": wire})).is_err(),
                "{wire}"
            );
        }
    }
}
