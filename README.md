# claus

`claus` is a sans-I/O Rust library for [Anthropic's Messages API](https://platform.claude.com/docs/en/api/messages/create) and the `claude` CLI. Build HTTP requests and decode responses, or run a [persistent CLI session](#persistent-cli-sessions) over bidirectional `stream-json`. You own the HTTP transport or child process.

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

[`claudio::CliBuilder`] builds a `std::process::Command` for the separately installed `claude` executable. Calling `output()` runs it. The `headless()` preset restricts the run to one turn, disables built-in tools and session persistence, and denies actions requiring a prompt. [`claudio::protocol::parse_output`] checks the exit status and all turn results, including when notifications follow the last result.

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

The printer displays top-level assistant text once and summarizes other records. It omits thinking, signatures, permission arguments, replayed prompts and tool payloads. Treat the displayed text as private. It exits unsuccessfully on invalid input, a failed turn or an incomplete capture.

## Persistent CLI sessions

Use [`claudio::CliBuilder::streaming`] for a long-lived agent. The preset enables partial messages, user replay and the stdio permission bridge. It leaves the native system prompt, persistence, tools and turn budget alone. The CLI handles authentication, model calls, tools, compaction and session storage. You do not need a separate HTTP client or SDK.

**Before spawning:** print mode can run project hooks and MCP servers without a trust dialog. Use a trusted working directory. Check wrappers for injected plugins or pin an executable with `executable(path)`. `setting_sources([])` excludes user, project and local settings; `strict_mcp_config(true)` restricts MCP to explicitly supplied servers. `safe_mode(true)` disables customizations including installed plugins and hooks, but built-ins and managed policy still apply. None of these options is a sandbox. The permission bridge only routes prompts: existing rules can still allow or deny an action without asking the host.

```rust
use claus::claudio::{
    CliBuilder, PermissionMode,
    control::{Decision, HostRequest},
    protocol::{InputMessage, Record},
    session::{Event, Session},
};

let command = CliBuilder::streaming()
    .permission_mode(PermissionMode::Manual)
    .safe_mode(true)
    .setting_sources([])
    .strict_mcp_config(true)
    .try_build()?;

let mut session = Session::default();
let init = session.request(HostRequest::Initialize)?;
// Write init.line to the child's stdin. Keep the pipe open across turns.
assert!(init.line.ends_with('\n'));

// Call for each complete stdout line. Write and flush each returned record.
let mut on_line = |line: &[u8]| -> Result<Option<String>, Box<dyn std::error::Error>> {
    let record = Record::decode(line)?;
    let outbound = match session.receive(&record.message)? {
        Event::Replied { request_id, .. } if request_id == init.request_id => {
            let prompt = InputMessage::text("Name a color.")
                .with_uuid("da0573ad-d74d-4066-af5e-14adea53be5b");
            Some(prompt.encode()?)
        }
        Event::Requested(pending) if pending.is_permission() => {
            Some(session.answer(&pending, Decision::Deny { message: "Not approved.".into() })?)
        }
        Event::Requested(pending) => Some(session.reject(&pending, "Unsupported request")?),
        _ => None,
    };
    Ok(outbound)
};
# Ok::<(), Box<dyn std::error::Error>>(())
```

Run `cargo run --example persistent` in a trusted, disposable checkout for a complete two-turn example. It uses the authenticated CLI, can incur charges, and asks the model to try a write. The host denies all permission prompts. For a real approval UI, inspect the [`claudio::control::CanUseTool`] request, then supply the exact approved arguments to `Decision::AllowOnce`. Never treat permission suggestions as grants. A successful control exchange can be a denial; a successful turn can include failed tools.

Keep one [`claudio::session::Session`] per process. Bound and frame stdout in the host, drain stderr separately, and keep servicing incoming requests while waiting for replies. Control IDs are independent of command, session, event, API message and tool-use IDs. The helper reserves the `claus:` prefix for its own requests. Out-of-order replies are normal. Withdraw cancelled prompts from the UI; `disconnect()` invalidates handles and reports unresolved requests. On uncertain writes, do not automatically resend prompts.

Use a fresh command UUID per prompt, even for identical text. A local write, admission, user replay, model stop, turn result, lifecycle completion and process exit are distinct. A complete assistant block may precede the last delta events. Render either the streamed text or the complete blocks, not both. `HostRequest::Interrupt` acknowledges an interruption, not an empty queue. Check individual command UUIDs rather than inferring readiness from a count. Reported costs are CLI accounting, not necessarily subscription charges.

With the `uuid` feature, `session_id(id)` assigns a new native session and `resume(id)` opens an existing one in the same working directory. Use a new process and a fresh control helper on resume; send only new input. For offline playback, decode [`claudio::protocol::Record`] without calling `Session::receive`. `record.raw` borrows the exact input bytes, including any line ending. Keep transcripts, detailed parse errors and control payloads out of logs.

The control protocol is version-sensitive. Checked against `claude` `2.1.299` using isolated, scripted model responses. `./test.sh` replays sanitized fixtures offline. The library does not implement hook callbacks, embedded MCP servers, runtime server changes, session-file parsing, process supervision or reconnect policy.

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

## Migrating from 0.3

- Use `CliBuilder::try_build()` for checked options. `build()` still returns an unchecked, unspawned command. `PermissionMode::Manual` selects `manual` on the command line; the CLI can report `default`.
- `OutputMessage` is non-exhaustive. Match `OutputMessage::System(claudio::system::SystemMessage::Init(init))` for initialization fields. Use `Plugin::name()` for both historical and structured entries. Keep a fallback for new and unknown records.
- Envelope UUIDs, usage and cost can be absent. Model accounting and permission denials now have typed fields. `RunError` retains diagnostic data for explicit inspection instead of printing server or process output.
- The printer summarizes rather than dumping intermediate tool data. It requires completed turns at EOF.

## Migrating from 0.2

- Replace `request.into()` with `request.try_into()?`. The adapters use `reqwest` 0.13.
- Import `schemars` 1 and `imbl` 7 directly instead of using crate re-exports. Existing JSON conversation histories do not need a vector format conversion.
- Match API errors on `error.kind` and use `error.message` for the server explanation. Match content fields with `..` and handle unknown blocks and CLI events without dropping their payloads.
- Use `ResultMessage::is_error()` to check both the CLI's error flag and result subtype.
