#![doc = include_str!("../README.md")]

pub mod anthropic;
pub mod claudio;
pub mod conversation;
pub mod http_request;

use std::{any::type_name, sync::Arc};

use imbl::Vector;
use sec::Secret;

use crate::{
    anthropic::{ApiResponse, Message, MessagesBody, Role, StreamEvent, Tool},
    http_request::HttpRequest,
};

/// Configures requests to the Anthropic API without opening a connection.
#[derive(Clone, Debug)]
pub struct Api {
    /// Authenticates requests to the configured endpoint.
    api_key: Secret<Arc<str>>,
    /// Model used unless overridden for a request.
    default_model: Arc<str>,
    /// Output token budget used unless overridden for a request.
    default_max_tokens: u32,
    /// Host that will receive the API key and request body.
    endpoint_host: Arc<str>,
}

impl Api {
    /// Configures the client with an [API key](https://console.anthropic.com/settings/keys).
    pub fn new(api_key: impl Into<Arc<str>>) -> Self {
        Self {
            api_key: Secret::new(api_key.into()),
            default_model: Arc::from(anthropic::DEFAULT_MODEL),
            default_max_tokens: 1024,
            endpoint_host: Arc::from(anthropic::DEFAULT_ENDPOINT_HOST),
        }
    }

    /// Overrides [`anthropic::DEFAULT_MODEL`] for subsequent requests.
    pub fn default_model(mut self, model: impl Into<Arc<str>>) -> Self {
        self.default_model = model.into();
        self
    }

    /// Sets the maximum number of output tokens per request.
    pub fn default_max_tokens(mut self, max_tokens: u32) -> Self {
        self.default_max_tokens = max_tokens;
        self
    }

    /// Sets a trusted endpoint host without a scheme or path.
    ///
    /// Requests to this host include the API key.
    pub fn endpoint_host(mut self, endpoint_host: impl Into<Arc<str>>) -> Self {
        self.endpoint_host = endpoint_host.into();
        self
    }
}

/// Builds a request for the Messages API.
///
/// Parse the response with [`deserialize_response`] or, for streaming requests,
/// pass each server-sent event's data to [`deserialize_event`].
#[derive(Debug, Default)]
pub struct MessagesRequestBuilder {
    /// Per-request model override.
    model: Option<String>,
    /// Per-request output token budget.
    max_tokens: Option<u32>,
    /// Instructions for the conversation.
    system: Option<Arc<str>>,
    /// Conversation history including the current turn.
    messages: Vector<Message>,
    /// Tools available to the model.
    tools: Option<Vector<Tool>>,
    /// Whether to request server-sent events.
    stream: bool,
}

impl MessagesRequestBuilder {
    /// Starts a request with an empty message history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the model configured in [`Api`].
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Overrides the output token budget configured in [`Api`].
    pub fn max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Sets the system prompt for the conversation.
    pub fn system(mut self, system: impl Into<Arc<str>>) -> Self {
        self.system = Some(system.into());
        self
    }

    /// Appends a complete message.
    pub fn push(mut self, message: Message) -> Self {
        self.messages.push_back(message);
        self
    }

    /// Appends a [`Message`] containing a single text block.
    pub fn push_message(self, role: Role, text: impl Into<String>) -> Self {
        self.push(Message::from_text(role, text))
    }

    /// Replaces the conversation history.
    pub fn set_messages(mut self, messages: impl Into<Vector<Message>>) -> Self {
        self.messages = messages.into();
        self
    }

    /// Replaces the set of tools available to the model.
    pub fn set_tools(mut self, tools: impl Into<Vector<Tool>>) -> Self {
        self.tools = Some(tools.into());
        self
    }

    /// Requests server-sent events instead of a single JSON response.
    pub fn stream(mut self, stream: bool) -> Self {
        self.stream = stream;
        self
    }

    /// Builds an authenticated request for the caller's HTTP transport.
    ///
    /// # Panics
    ///
    /// Panics if the request body cannot be serialized as JSON.
    pub fn build(&self, api: &Api) -> HttpRequest {
        let body = MessagesBody {
            model: self.model.as_deref().unwrap_or(&api.default_model),
            max_tokens: self.max_tokens.unwrap_or(api.default_max_tokens),
            system: self.system.as_deref(),
            messages: &self.messages,
            tools: self.tools.as_ref(),
            stream: self.stream,
        };

        HttpRequest {
            host: api.endpoint_host.to_string(),
            path: "/v1/messages".to_owned(),
            method: "POST",
            headers: vec![
                ("content-type", Arc::from("application/json")),
                ("anthropic-version", Arc::from(anthropic::ANTHROPIC_VERSION)),
                ("x-api-key", Arc::clone(api.api_key.reveal())),
            ],
            body: serde_json::to_string(&body).expect("failed to serialize messages"),
        }
    }
}

/// Describes a failure to decode or act on an API response.
#[derive(Debug, thiserror::Error)]
pub enum ResponseError {
    /// The response was not a valid API payload.
    #[error("invalid API response")]
    Serde(#[source] serde_json::Error),
    /// The server rejected the request.
    #[error("{0}")]
    Api(#[source] anthropic::ApiError),
    /// The model's output failed schema enforcement and must not be executed.
    #[error("output failed schema enforcement")]
    SchemaEnforcementFailed,
    /// The server returned a different kind of response than requested.
    #[error("expected {expected}, received {actual}")]
    UnexpectedResponseType {
        /// Rust type requested by the caller.
        expected: &'static str,
        /// Response type on the wire.
        actual: &'static str,
    },
}

/// Deserializes an API response, distinguishing API errors from invalid JSON.
///
/// For the Messages API, request an [`anthropic::MessagesResponse`].
/// Responses that fail schema enforcement are rejected before the caller can
/// execute any tool calls. Deserialize [`ApiResponse`] directly to inspect them.
pub fn deserialize_response<T>(json: &str) -> Result<T, ResponseError>
where
    T: TryFrom<ApiResponse, Error = ()>,
{
    match serde_json::from_str(json).map_err(ResponseError::Serde)? {
        ApiResponse::Error { error } => Err(ResponseError::Api(error)),
        ApiResponse::Message(message)
            if message.stop_reason == anthropic::StopReason::SchemaEnforcementFailed =>
        {
            Err(ResponseError::SchemaEnforcementFailed)
        }
        response => {
            let actual = response.kind();
            response
                .try_into()
                .map_err(|()| ResponseError::UnexpectedResponseType {
                    expected: type_name::<T>(),
                    actual,
                })
        }
    }
}

/// Deserializes the joined `data` fields of one server-sent event.
///
/// The event type comes from the JSON payload, not the SSE `event` field.
///
/// ```
/// use claus::{anthropic::StreamEvent, deserialize_event};
///
/// let event = deserialize_event(br#"{"type":"ping"}"#)?;
/// assert!(matches!(event, StreamEvent::Ping));
/// # Ok::<(), serde_json::Error>(())
/// ```
pub fn deserialize_event(data: &[u8]) -> Result<StreamEvent, serde_json::Error> {
    serde_json::from_slice(data)
}

#[cfg(test)]
mod tests {
    use schemars::JsonSchema;
    use serde_json::{Value, json};

    use super::{Api, MessagesRequestBuilder, ResponseError, deserialize_response};
    use crate::anthropic::{ApiErrorKind, MessagesResponse, Role, Tool};

    /// Input schema for a location-based tool.
    #[derive(JsonSchema)]
    #[allow(dead_code)]
    struct WeatherInput {
        /// City to look up.
        location: String,
        /// Optional temperature scale.
        unit: Option<String>,
    }

    #[test]
    fn request_overrides_and_tools_are_in_the_json_body() {
        let api = Api::new("test-key").endpoint_host("example.org");
        let tool = Tool::new::<WeatherInput, _, _>("weather", "Check the weather");
        let request = MessagesRequestBuilder::new()
            .model("test-model")
            .max_tokens(512)
            .system("Use the tools.")
            .set_tools(vec![tool])
            .push_message(Role::User, "Weather in Berlin?")
            .stream(true)
            .build(&api);

        assert_eq!(request.host, "example.org");
        let body: Value = serde_json::from_str(&request.body).expect("valid request");
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["system"], "Use the tools.");
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["messages"],
            json!([{
                "role": "user", "content": [{"type": "text", "text": "Weather in Berlin?"}]
            }])
        );
        let tool = &body["tools"][0];
        assert_eq!(tool["name"], "weather");
        assert_eq!(tool["input_schema"]["required"], json!(["location"]));
        assert_eq!(
            tool["input_schema"]["properties"]["location"]["type"],
            "string"
        );
    }

    #[test]
    fn server_errors_preserve_the_kind_and_explanation() {
        let response =
            r#"{"type":"error","error":{"type":"not_found_error","message":"No such model"}}"#;
        let Err(ResponseError::Api(error)) = deserialize_response::<MessagesResponse>(response)
        else {
            panic!("expected a structured API error");
        };
        assert!(matches!(error.kind, ApiErrorKind::NotFoundError));
        assert_eq!(error.message, "No such model");
    }

    #[test]
    fn formatting_the_client_does_not_expose_credentials() {
        let api = Api::new("private-credential");
        assert!(!format!("{api:?}").contains("private-credential"));
    }
}
