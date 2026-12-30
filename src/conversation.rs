//! Manages conversation history across requests to the Messages API.
//!
//! [`Conversation::user_message`] builds a request without sending it. Send it
//! with your HTTP client, then pass the response body to
//! [`Conversation::handle_response`]. Process the returned [`Action`] before
//! sending another user message.
//!
//! Each [`Conversation`] keeps its own history, system prompt and tools. Share
//! one [`Api`] across conversations and save each conversation separately with
//! [`serde`] or the JSON helpers below.
//!
//! # Example
//!
//! ```
//! use claus::{Api, conversation::Conversation};
//!
//! let api = Api::new("example-key");
//! let mut conversation = Conversation::new();
//! conversation.set_system("Keep replies brief.");
//! let request = conversation.user_message(&api, "Hello!");
//!
//! // Send `request` with your HTTP client to obtain `response_json`.
//! # let response_json = r#"{
//! #     "type": "message", "id": "msg_123", "model": "example-model",
//! #     "role": "assistant", "stop_reason": "end_turn",
//! #     "usage": {"input_tokens": 10, "output_tokens": 5},
//! #     "content": [{"type": "text", "text": "Hello!"}]
//! # }"#;
//! let action = conversation.handle_response(response_json)?;
//! for item in action.contents {
//!     println!("Assistant: {item}");
//! }
//!
//! let mut saved = Vec::new();
//! conversation.to_json(&mut saved)?;
//! let restored = Conversation::from_json(saved.as_slice())?;
//! assert_eq!(restored.history().len(), 2);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::{io, sync::Arc};

use imbl::Vector;
use serde::{Deserialize, Serialize};

use crate::{
    Api, MessagesRequestBuilder, ResponseError,
    anthropic::{Content, Message, MessagesResponse, Role, Tool, ToolResult},
    deserialize_response,
    http_request::HttpRequest,
};

/// The assistant's reply for the caller to process.
///
/// For each [`Content::ToolUse`], collect a result and submit all results in
/// one call to [`Conversation::tool_results`]. If there are no such blocks,
/// continue with [`Conversation::user_message`].
#[derive(Debug)]
pub struct Action {
    /// Content blocks in the order the assistant returned them.
    pub contents: Vec<Content>,
}

/// Stores the history and configuration used to build each request.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Conversation {
    /// Instructions sent separately from the message history.
    system: Option<Arc<str>>,
    /// User and assistant messages in chronological order.
    messages: Vector<Message>,
    /// Tools available to the assistant.
    tools: Vector<Tool>,
}

impl Conversation {
    /// Creates an empty conversation.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the system prompt for subsequent requests.
    pub fn set_system<S: Into<Arc<str>>>(&mut self, system: S) -> &mut Self {
        self.system = Some(system.into());
        self
    }

    /// Appends a user message and builds a request with the full history.
    pub fn user_message<S: Into<String>>(&mut self, api: &Api, user_message: S) -> HttpRequest {
        self.build_message(api, Message::from_text(Role::User, user_message))
    }

    /// Appends all tool results as one user message and builds the next request.
    pub fn tool_results(&mut self, api: &Api, tool_results: Vec<ToolResult>) -> HttpRequest {
        let message = Message {
            role: Role::User,
            content: tool_results.into_iter().map(Content::ToolResult).collect(),
        };
        self.build_message(api, message)
    }

    /// Records the outgoing message and applies the conversation settings.
    fn build_message(&mut self, api: &Api, message: Message) -> HttpRequest {
        self.messages.push_back(message);

        let mut builder = MessagesRequestBuilder::new().set_messages(self.messages.clone());

        if let Some(system) = &self.system {
            builder = builder.system(system.clone());
        }

        if !self.tools.is_empty() {
            builder = builder.set_tools(self.tools.clone());
        }

        builder.build(api)
    }

    /// Records the assistant's message and returns its contents for processing.
    ///
    /// Process the [`Action`] before the next request. Errors leave the history
    /// unchanged. If schema enforcement fails, this returns
    /// [`ResponseError::SchemaEnforcementFailed`] instead of a tool call.
    pub fn handle_response(&mut self, response_json: &str) -> Result<Action, ResponseError> {
        let response: MessagesResponse = deserialize_response(response_json)?;

        self.messages.push_back(response.message.clone());

        Ok(Action {
            contents: response.message.content,
        })
    }

    /// Writes the history, system prompt and tool definitions as JSON.
    pub fn to_json<W: io::Write>(&self, writer: W) -> Result<(), serde_json::Error> {
        serde_json::to_writer(writer, self)
    }

    /// Restores a conversation from JSON written by [`Self::to_json`].
    pub fn from_json<R: io::Read>(reader: R) -> Result<Self, serde_json::Error> {
        serde_json::from_reader(reader)
    }

    /// Clears the message history but keeps the system prompt and tools.
    pub fn clear(&mut self) {
        self.messages.clear();
    }

    /// Returns the messages in chronological order.
    pub fn history(&self) -> &Vector<Message> {
        &self.messages
    }

    /// Makes an additional tool available for subsequent requests.
    pub fn add_tool(&mut self, tool: Tool) -> &mut Self {
        self.tools.push_back(tool);
        self
    }

    /// Replaces all tools available for subsequent requests.
    pub fn set_tools<T: Into<Vector<Tool>>>(&mut self, tools: T) -> &mut Self {
        self.tools = tools.into();
        self
    }
}

/// Tests conversation state across requests and persistence boundaries.
#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::Conversation;
    use crate::{
        Api, ResponseError,
        anthropic::{Content, Tool, ToolResult},
    };

    /// Builds a response containing a tool call, regardless of the stop reason.
    fn tool_response(stop_reason: &str) -> Value {
        json!({
            "type": "message", "id": "msg_1", "model": "test-model",
            "role": "assistant", "stop_reason": stop_reason,
            "usage": {"input_tokens": 10, "output_tokens": 5},
            "content": [{
                "type": "tool_use", "id": "call_1", "name": "weather",
                "input": {"city": "Paris"}
            }]
        })
    }

    /// Restores a tool exchange and reuses the saved settings for a new chat.
    #[test]
    fn tool_exchange_survives_json_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let api = Api::new("test-key");
        let mut conversation = Conversation::new();
        let tool = Tool {
            name: "weather".into(),
            description: "Look up the weather in a city.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"]
            }),
        };
        conversation.set_system("Be brief.").add_tool(tool.clone());
        let question = "How is the weather in Paris?";
        let request = conversation.user_message(&api, question);
        let initial: Value = serde_json::from_str(&request.body)?;
        assert_eq!(initial["system"], "Be brief.");
        assert_eq!(initial["tools"], json!([tool]));

        let response = tool_response("tool_use");
        let action = conversation.handle_response(&response.to_string())?;
        let [Content::ToolUse(call)] = action.contents.as_slice() else {
            panic!("expected a single tool use");
        };
        assert_eq!(call.name, "weather");
        assert_eq!(call.input, json!({"city": "Paris"}));
        let result = ToolResult::success(call.id.clone(), "Sunny");
        let request = conversation.tool_results(&api, vec![result]);
        let follow_up: Value = serde_json::from_str(&request.body)?;
        assert_eq!(
            follow_up["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": question}]},
                {"role": "assistant", "content": response["content"]},
                {"role": "user", "content": [{
                    "type": "tool_result", "tool_use_id": "call_1", "content": "Sunny"
                }]}
            ])
        );

        let mut saved = Vec::new();
        conversation.to_json(&mut saved)?;
        let mut restored = Conversation::from_json(saved.as_slice())?;
        assert_eq!(
            serde_json::to_value(restored.history())?,
            follow_up["messages"]
        );

        restored.clear();
        let request = restored.user_message(&api, question);
        assert_eq!(serde_json::from_str::<Value>(&request.body)?, initial);
        Ok(())
    }

    /// Rejects unvalidated tool calls without recording the assistant's reply.
    #[test]
    fn schema_failure_returns_no_action_and_preserves_history() {
        let mut conversation = Conversation::new();
        conversation.user_message(&Api::new("test-key"), "Hello!");
        let response = tool_response("schema_enforcement_failed");
        assert!(matches!(
            conversation.handle_response(&response.to_string()),
            Err(ResponseError::SchemaEnforcementFailed)
        ));
        assert_eq!(conversation.history().len(), 1);
        assert_eq!(
            conversation.history()[0].content[0].as_text(),
            Some("Hello!")
        );
    }
}
