# claus

`claus` builds requests for [Anthropic's Messages API](https://platform.claude.com/docs/en/api/messages/create) and parses responses, including streaming events. It does not open a connection. Use your own HTTP transport or enable a `reqwest` adapter.

```sh
cargo add claus
```

## Build a request

[`Api`] holds credentials and defaults. [`MessagesRequestBuilder`] builds one request. The API key goes in a header; the model and token budget go in the JSON body.

```rust
use claus::{Api, MessagesRequestBuilder, anthropic::Role};

let api = Api::new("example-key");
let request = MessagesRequestBuilder::new()
    .push_message(Role::User, "What is a persistent vector?")
    .build(&api);

assert_eq!(request.host, "api.anthropic.com");
assert_eq!(request.path, "/v1/messages");
assert_eq!(request.method, "POST");
```

The default model is [`anthropic::DEFAULT_MODEL`]. Use [`Api::default_model`] to pin a model for your application or [`MessagesRequestBuilder::model`] to override it for one request.

Send the request over HTTPS. Do not forward credentials on redirects. Formatting the request redacts credential headers, but the body can contain private conversation data. The raw headers and [`http_request::HttpRequest::render_headers`] include the API key.

## Keep a conversation

Each request includes the full conversation. [`conversation::Conversation`] tracks this history using a persistent vector, so building a request does not require copying every message. The following example uses `cargo add claus --features reqwest-blocking`.

```rust,no_run
# #[cfg(feature = "reqwest-blocking")]
# fn chat() -> Result<(), Box<dyn std::error::Error>> {
use claus::{Api, conversation::Conversation};
use reqwest::{blocking::Client, redirect::Policy};

let api = Api::new(std::env::var("ANTHROPIC_API_KEY")?);
let client = Client::builder().redirect(Policy::none()).build()?;
let mut chat = Conversation::new();
chat.set_system("Be concise.");
let request = chat.user_message(&api, "What is structural sharing?");
let response = client.execute(request.try_into()?)?;
let action = chat.handle_response(&response.text()?)?;
for block in action.contents {
    println!("{block}");
}
# Ok(())
# }
```

Add `reqwest` version `0.13` to your own dependencies to use its client directly. If a reply asks to use tools, collect one result for each call and submit them together with [`conversation::Conversation::tool_results`].

For streaming, set [`MessagesRequestBuilder::stream`] and pass each server-sent event's joined `data` fields to [`deserialize_event`]. The caller manages partial messages and history. Enable `reqwest`'s `stream` feature to use `Response::bytes_stream()`. See the [streaming example](https://github.com/mbr/claus-rs/blob/master/examples/streaming.rs).

## CLI protocol

[`claudio::CliBuilder`] builds a `std::process::Command` for the separately installed `claude` executable. Calling `output()` runs it. Use [`claudio::protocol::parse_output`] to check the completed run or [`claudio::protocol::parse_line`] for live output.

```rust,no_run
use claus::claudio::{CliBuilder, protocol::{OutputMessage, parse_output}};

let output = CliBuilder::headless().prompt("What is 2 + 2?").build().output()?;
for message in parse_output(&output)? {
    if let OutputMessage::Result(result) = message {
        println!("{}", result.result.as_deref().unwrap_or_default());
    }
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

To inspect a stream from the shell:

```sh
cargo install claus --features cli --bin claus-pretty-print
claude -p --verbose --output-format stream-json --include-partial-messages 'What is 2 + 2?' | claus-pretty-print
```

## Features

No features are enabled by default. The minimum supported Rust version is `1.95`.

| Feature            | Enables                                                                   |
| ------------------ | ------------------------------------------------------------------------- |
| `reqwest`          | Fallible conversion to async `reqwest` requests and builders, with Rustls |
| `reqwest-blocking` | `reqwest` plus blocking request conversion                                |
| `uuid`             | Set and resume CLI sessions by UUID                                       |
| `cli`              | The `claus-pretty-print` binary, not required for the CLI protocol types  |

## Examples

In a checkout, copy `config.example.toml` to `config.toml` and set `anthropic_api_key`. The assistant also requires `brave_api_key` and can send model-generated queries and URLs to third parties without confirmation.

```sh
cargo run --example simple_chat --features reqwest-blocking -- config.toml
cargo run --example streaming --features reqwest -- config.toml
cargo run --example assistant --features reqwest-blocking -- config.toml
```

## Migrating from 0.2

- Replace `request.into()` with `request.try_into()?`. The adapters use `reqwest` 0.13.
- Import `schemars` 1 and `imbl` 7 directly instead of using crate re-exports. Existing JSON conversation histories do not need a vector format conversion.
- Match API errors on `error.kind` and use `error.message` for the server explanation. Match content fields with `..` and handle unknown blocks and CLI events without dropping their payloads.
- Use `ResultMessage::is_error()` to check both the CLI's error flag and result subtype.
