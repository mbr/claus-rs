//! Streams a text chat, flushing each response fragment to stdout as it arrives.
//!
//! ```shell
//! $ cargo run --example streaming --features reqwest -- config.toml
//! ```
//!
//! Set `anthropic_api_key` in the TOML file. Enter messages line by line and
//! press Ctrl+D (EOF) to exit. Displayed fragments are provisional: a later
//! error can invalidate the reply, in which case it never enters history.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    time::Duration,
};

use claus::{
    Api, MessagesRequestBuilder, ResponseError,
    anthropic::{Content, Delta, Message, Role, StopReason, StreamEvent},
    deserialize_event,
};
use eventsource_stream2::Eventsource;
use futures::TryStreamExt;
use imbl::Vector;
use reqwest::{
    Client, Response, StatusCode,
    header::{ACCEPT, CONTENT_TYPE},
    redirect::Policy,
};
use sec::Secret;
use serde::Deserialize;

/// Credentials for the chat session.
#[derive(Deserialize)]
struct Config {
    /// Anthropic API key.
    anthropic_api_key: Secret<String>,
}

/// Sends each turn once, adding only completed replies to the conversation.
#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args_os()
        .nth(1)
        .ok_or("usage: streaming CONFIG.toml")?;
    // TOML diagnostics can include the source line containing the API key.
    let config: Config = toml::from_str(&fs::read_to_string(path)?)
        .map_err(|_| "invalid configuration: expected TOML with an anthropic_api_key string")?;
    let api = Api::new(config.anthropic_api_key.reveal_into());

    // Never replay a billable POST or forward the API key to a redirect target.
    let client = Client::builder()
        .retry(reqwest::retry::never())
        .redirect(Policy::none())
        .read_timeout(Duration::from_secs(120))
        .build()?;

    let mut messages = Vector::new();
    while let Some(input) = read_next_line()? {
        if input.trim().is_empty() {
            continue;
        }
        messages.push_back(Message::from_text(Role::User, input));
        let response = MessagesRequestBuilder::new()
            .set_messages(messages.clone())
            .stream(true)
            .build(&api)
            .try_into_reqwest_builder(&client)?
            .header(ACCEPT, "text/event-stream")
            .send()
            .await?;
        messages.push_back(stream_reply(response).await?);
    }
    Ok(())
}

/// Prints text as it arrives and returns the reply only after `message_stop`.
async fn stream_reply(response: Response) -> Result<Message, Box<dyn Error>> {
    if response.status() != StatusCode::OK {
        return Err(format!("unexpected HTTP status: {}", response.status()).into());
    }
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next());
    if !media_type.is_some_and(|ty| ty.trim().eq_ignore_ascii_case("text/event-stream")) {
        return Err("expected a text/event-stream response".into());
    }

    let mut events = response.bytes_stream().eventsource();
    let mut stdout = io::stdout();
    let mut reply = None;
    let mut current_text = None;
    while let Some(event) = events.try_next().await? {
        let (index, mut text) = match deserialize_event(event.data.as_bytes())? {
            StreamEvent::MessageStart { message, .. } => {
                if message.stop_reason == Some(StopReason::SchemaEnforcementFailed) {
                    return Err(ResponseError::SchemaEnforcementFailed.into());
                }
                if reply.replace(message).is_some() {
                    return Err("unexpected second message_start".into());
                }
                stdout.write_all(b"Assistant: ")?;
                stdout.flush()?;
                continue;
            }
            StreamEvent::ContentBlockStart {
                index,
                content_block: Content::Text { text, .. },
                ..
            } => {
                if reply.is_none() || current_text.is_some() {
                    return Err("unexpected text block start".into());
                }
                current_text = Some((index, String::new()));
                (index, text)
            }
            StreamEvent::ContentBlockDelta {
                index,
                delta: Delta::TextDelta { text, .. },
                ..
            } => (index, text),
            StreamEvent::ContentBlockStop { index, .. } => {
                if let Some((i, text)) = current_text.take() {
                    if i != index {
                        return Err("unexpected content block index".into());
                    }
                    if !text.is_empty() {
                        let message = reply.as_mut().ok_or("missing message_start")?;
                        message.content.push(Content::from_text(text));
                    }
                }
                continue;
            }
            StreamEvent::MessageDelta { delta, .. } => {
                if delta.stop_reason == Some(StopReason::SchemaEnforcementFailed) {
                    writeln!(stdout)?;
                    return Err(ResponseError::SchemaEnforcementFailed.into());
                }
                reply.as_mut().ok_or("missing message_start")?.update(delta);
                continue;
            }
            StreamEvent::MessageStop => {
                let message = reply.ok_or("missing message_start")?;
                if current_text.is_some() || message.content.is_empty() {
                    return Err("expected a complete text reply".into());
                }
                writeln!(stdout)?;
                return Ok(Message {
                    role: message.role,
                    content: message.content,
                });
            }
            StreamEvent::Error { error, .. } => {
                return Err(format!("streaming API error: {:?}", error.kind).into());
            }
            _ => continue,
        };
        let (_, block) = current_text
            .as_mut()
            .filter(|(i, _)| *i == index)
            .ok_or("text delta without a matching block")?;
        block.push_str(&text);
        // Strip terminal control characters from the display, not the history.
        text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
        stdout.write_all(text.as_bytes())?;
        stdout.flush()?;
    }
    Err("stream ended before message_stop".into())
}

/// Prompts for the next message, returning `None` at EOF.
fn read_next_line() -> io::Result<Option<String>> {
    let mut stdout = io::stdout();
    stdout.write_all(b"You: ")?;
    stdout.flush()?;
    let mut input = String::new();
    let bytes = io::stdin().read_line(&mut input)?;
    Ok((bytes != 0).then_some(input))
}
