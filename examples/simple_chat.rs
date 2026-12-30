//! Manages chat history directly with [`MessagesRequestBuilder`].
//!
//! ```shell
//! cargo run --example simple_chat --features reqwest-blocking -- config.toml
//! ```
//!
//! Set `anthropic_api_key` in `config.toml`. Press Ctrl+D to exit.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    time::Duration,
};

use claus::{
    Api, MessagesRequestBuilder,
    anthropic::{Message, MessagesResponse, Role},
    deserialize_response,
};
use imbl::Vector;
use reqwest::{blocking::Client, redirect::Policy};
use sec::Secret;
use serde::Deserialize;

/// Reads just the chat credentials from the shared example configuration.
#[derive(Deserialize)]
struct Config {
    /// Authenticates requests to the Messages API.
    anthropic_api_key: Secret<String>,
}

/// Sends each line with the full conversation and displays the reply.
fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args_os()
        .nth(1)
        .ok_or("usage: simple_chat CONFIG.toml")?;
    // TOML diagnostics may include the source line containing a key.
    let config: Config = toml::from_str(&fs::read_to_string(path)?)
        .map_err(|_| "invalid configuration: expected TOML with an anthropic_api_key string")?;
    let api = Api::new(config.anthropic_api_key.reveal_into());
    let client = Client::builder()
        .retry(reqwest::retry::never())
        .redirect(Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?;

    let mut messages = Vector::new();
    loop {
        print!("You: ");
        io::stdout().flush()?;
        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 {
            return Ok(());
        }
        if input.trim().is_empty() {
            continue;
        }
        messages.push_back(Message::from_text(Role::User, input));

        let request = MessagesRequestBuilder::new()
            .set_messages(messages.clone())
            .build(&api);
        let response = client.execute(request.try_into_reqwest_blocking()?)?;
        if !response.status().is_success() {
            return Err(format!("Messages API returned HTTP {}", response.status()).into());
        }
        let body = response.bytes()?;
        let response: MessagesResponse = deserialize_response(str::from_utf8(&body)?)?;
        for content in &response.message {
            let mut text = content.to_string();
            text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
            println!("Claude: {text}");
        }
        messages.push_back(response.message);
    }
}
