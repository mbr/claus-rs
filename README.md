# claus

claus is a client crate for [Anthropic's API](https://www.anthropic.com/api), which is often known only as "the Claude API". It allows having "conversations" with a hosted version of the latest Claude [large language models](https://en.wikipedia.org/wiki/Large_language_model).

claus is set apart by a few features from many other implementations:

- **Layered**: Direct access to API "primitives" is possible; all functionality is built on top of a set of data types covering a large portion of the API.
- **I/O-less**: claus itself does not perform any I/O, i.e., it does not make any HTTP requests or spawn any processes. This makes it HTTP client framework agnostic by default, although it contains convenience functions for some.
- **Efficient**: Uses data structures from the [`imbl`](https://docs.rs/imbl) crate for efficient sharing and cloning of conversation history without deep copying.

## Assistant example

For a full-featured example on how to use it, see [`examples/assistant/main.rs`](https://github.com/mbr/claus-rs/blob/master/examples/assistant/main.rs).

[![asciicast](https://github.com/user-attachments/assets/543b799d-56d1-4028-bfad-fbd5d50ed3c2)](https://asciinema.org/a/DZjrOAoode4sTxJDd5gsknbZu)

To try it out, copy `config.example.toml` to `config.toml`, fill in both API keys and run:

```sh
cargo run --example assistant --features reqwest-blocking -- config.toml
```

The assistant can search the web and retrieve URLs without asking you first.

## Basic Usage

On the lowest layer sits an [`Api`] struct, which represents the configuration for making requests. You will need [an API key](https://console.anthropic.com/settings/keys) to utilize it. Once it is set up, you can create calls to the API through the [`MessagesRequestBuilder`]:

```rust
use claus::{Api, MessagesRequestBuilder};
use claus::anthropic::Role;
use claus::http_request::HttpRequest;

let api = Api::new("sk-ant-api03-...");

let http_request: HttpRequest = MessagesRequestBuilder::new()
    .push_message(Role::User, "Hello, world!")
    .build(&api);

assert_eq!(http_request.host, "api.anthropic.com");
assert_eq!(http_request.path, "/v1/messages");
assert_eq!(http_request.method, "POST");

assert_eq!(
    http_request.render_headers(),
    "content-type: application/json\n\
     anthropic-version: 2023-06-01\n\
     x-api-key: sk-ant-api03-..."
);

assert_eq!(
    &http_request.body,
    r#"{"model":"claude-sonnet-5-5","max_tokens":1024,"messages":[{"role":"user","content":[{"type":"text","text":"Hello, world!"}]}]}"#
);
```

This produces [`http_request::HttpRequest`]s that need to be sent using a suitable HTTP client framework, see the module for details. If you happen to be using `reqwest`, enabling the `reqwest` or `reqwest-blocking` feature allows you to convert the request using `try_into()`.

Calling the Anthropic API means sending the entire conversation every time a request is made, i.e., you are responsible for attaching all responses to the set of messages (that includes the user's) every time a request is made. See [`examples/simple_chat.rs`](https://github.com/mbr/claus-rs/blob/master/examples/simple_chat.rs) for a complete example.

## Higher-level: Conversations

For conversation management, you can use the [`conversation::Conversation`] type:

```rust,no_run
use claus::{Api, conversation::Conversation};

let api = Api::new("sk-ant-api03-...");
let mut conversation = Conversation::new();

let http_request = conversation.user_message(&api, "Hello!");

let response_json: String = todo!("send `http_request` and retrieve text response content");
let action = conversation.handle_response(&response_json)
    .expect("failed to handle response");

for item in action.contents {
    println!("Assistant: {}", item);
}
```

The next time you call `user_message` on the same conversation, the request will also contain the previous message and the assistant's reply.

## Streaming

The streaming API is supported as well, although not in conversations. See [`examples/streaming.rs`](https://github.com/mbr/claus-rs/blob/master/examples/streaming.rs) for a demonstration on how to use it.

## CLI Wrapper

The [`claudio`] module provides a builder for spawning the [`claude` CLI](https://code.claude.com/docs/en/cli-reference) and parsing its output:

```rust,no_run
use claus::claudio::{CliBuilder, protocol::{parse_output, OutputMessage}};

let output = CliBuilder::headless()
    .prompt("What is 2 + 2?")
    .build()
    .output()
    .expect("failed to run");

for msg in parse_output(&output).expect("claude failed") {
    match msg {
        OutputMessage::Assistant(a) => {
            for content in a.message.content {
                println!("{content}");
            }
        }
        OutputMessage::Result(r) => {
            if let Some(cost) = r.total_cost_usd {
                println!("Cost: ${cost:.4}");
            }
        }
        _ => {}
    }
}
```

The `headless()` preset configures non-interactive mode with `--output-format stream-json` for structured output parsing. If you just want to have a look at the output, there is also a pretty-printer:

```sh
cargo install claus --features cli --bin claus-pretty-print
claude -p --verbose --output-format stream-json 'What is 2 + 2?' | claus-pretty-print
```

### Keeping a conversation open

What if you want to ask a follow-up question? With [`claudio::CliBuilder::streaming`] you can keep `claude` running and send further messages to its standard input. Unlike with the HTTP API, you only send the new message, as `claude` keeps track of the conversation for you.

Both input and output consist of one JSON object per line. For instance, the follow-up question to the example above might look like this:

```rust
use claus::claudio::protocol::InputMessage;

let question = InputMessage::text("And in binary?");
assert_eq!(
    question.encode().expect("failed to encode"),
    concat!(
        r#"{"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"text","text":"And in binary?"}]}}"#,
        "\n"
    )
);
```

You write the result of `encode()` to the process's standard input and deserialize each line of its standard output as an [`OutputMessage`](claudio::protocol::OutputMessage).

Apart from sending messages, you can also make [control requests](claudio::control::HostRequest), e.g., to interrupt `claude` while it is working on an answer. The CLI can make requests of its own as well, e.g., ask for permission to use a tool. See [`examples/persistent.rs`](https://github.com/mbr/claus-rs/blob/master/examples/persistent.rs) for a complete example of a conversation in which the assistant is denied permission to write a file. As the CLI can run project hooks before asking for permission, only try this in a directory you trust.
