//! Renders complete messages and protocol summaries from a CLI JSON stream.

use std::{
    collections::BTreeSet,
    env,
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
};

use claus::{
    anthropic::{Content, Delta, StopReason, StreamEvent},
    claudio::{
        control::{Request, Response},
        protocol::{CommandState, OutputMessage, Record, ResultMessage},
        system::SystemMessage,
    },
};
use crossterm::style::{Color, Stylize};
use serde_json::Value;

/// Stops quietly when the downstream end of a pipeline closes.
fn main() -> io::Result<ExitCode> {
    let stdout = io::stdout();
    let printer = Printer {
        color: stdout.is_terminal() && env::var_os("NO_COLOR").is_none(),
        output: stdout.lock(),
    };
    match printer.run(io::stdin().lock(), io::stderr().lock()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        result => result,
    }
}

/// Limits untrusted protocol labels to short, single-line identifiers.
fn tag(value: &str) -> &str {
    if (1..=96).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b))
    {
        value
    } else {
        "<invalid>"
    }
}

/// Extracts only a discriminator from an unfamiliar record.
fn field<'a>(raw: &'a Value, key: &str) -> &'a str {
    raw[key].as_str().map_or("unknown", tag)
}

/// Renders one record at a time without retaining private payloads.
struct Printer<W> {
    /// Whether to highlight labels.
    color: bool,
    /// Destination for formatted messages.
    output: W,
}

impl<W: Write> Printer<W> {
    /// Reports bad records and failed turns even if a later turn succeeds.
    fn run(mut self, input: impl BufRead, mut errors: impl Write) -> io::Result<ExitCode> {
        let mut status = ExitCode::SUCCESS;
        let mut active = BTreeSet::new();
        let mut complete = false;
        for (index, line) in input.split(b'\n').enumerate() {
            let line = line?;
            if line.trim_ascii().is_empty() {
                continue;
            }
            match Record::decode(&line) {
                Ok(Record { message, .. }) => {
                    match &message {
                        OutputMessage::CommandLifecycle(command) => match command.state {
                            CommandState::Queued | CommandState::Started => {
                                active.insert(command.command_uuid.clone());
                                complete = false;
                            }
                            CommandState::Completed | CommandState::Cancelled => {
                                active.remove(&command.command_uuid);
                            }
                            CommandState::Unknown(_) => {}
                        },
                        OutputMessage::System(SystemMessage::Init(_))
                        | OutputMessage::StreamEvent(_)
                        | OutputMessage::Assistant(_)
                        | OutputMessage::User(_) => complete = false,
                        OutputMessage::Result(result) => {
                            complete = true;
                            if result.is_error() {
                                status = ExitCode::FAILURE;
                            }
                        }
                        _ => {}
                    }
                    self.message(&message)?;
                    self.output.flush()?;
                }
                Err(error) => {
                    writeln!(
                        errors,
                        "line {}, column {}: invalid record ({:?})",
                        index + 1,
                        error.column(),
                        error.classify()
                    )?;
                    status = ExitCode::FAILURE;
                }
            }
        }
        if !complete || !active.is_empty() {
            writeln!(
                errors,
                "stream ended without a result or command completion"
            )?;
            return Ok(ExitCode::FAILURE);
        }
        Ok(status)
    }

    /// Highlights a summary without adding terminal escapes to piped output.
    fn label(&mut self, color: Color, text: impl Into<String>) -> io::Result<()> {
        let text = text.into();
        if self.color {
            writeln!(self.output, "{}", text.with(color).bold())
        } else {
            writeln!(self.output, "{text}")
        }
    }

    /// Prints conversational text only from complete top-level messages.
    fn message(&mut self, message: &OutputMessage) -> io::Result<()> {
        match message {
            OutputMessage::System(system) => self.system(system)?,
            OutputMessage::CommandLifecycle(command) => {
                let state = match &command.state {
                    CommandState::Queued => "queued",
                    CommandState::Started => "started",
                    CommandState::Completed => "completed",
                    CommandState::Cancelled => "cancelled",
                    CommandState::Unknown(state) => tag(state),
                };
                self.label(
                    Color::Cyan,
                    format!("[command] {} {state}", tag(&command.command_uuid)),
                )?;
            }
            OutputMessage::RateLimit(limit) => self.label(
                Color::Yellow,
                format!("[rate_limit] {}", tag(&limit.rate_limit_info.status)),
            )?,
            OutputMessage::ControlRequest(control) => match &control.request {
                Request::CanUseTool(tool) => self.label(
                    Color::Yellow,
                    format!("[control_request] can_use_tool {}", tag(&tool.tool_name)),
                )?,
                Request::Unknown(raw) => self.label(
                    Color::DarkGrey,
                    format!("[control_request] {}", field(raw, "subtype")),
                )?,
            },
            OutputMessage::ControlResponse(control) => {
                let (color, subtype) = match &control.response {
                    Response::Success { .. } => (Color::Cyan, "success"),
                    Response::Error { .. } => (Color::Red, "error"),
                    Response::Unknown { raw, .. } => (Color::DarkGrey, field(raw, "subtype")),
                };
                self.label(color, format!("[control_response] {subtype}"))?;
            }
            OutputMessage::ControlCancelRequest(_) => {
                self.label(Color::Yellow, "[control_cancel_request]")?;
            }
            OutputMessage::StreamEvent(event) => return self.stream(&event.event),
            OutputMessage::Assistant(assistant) => {
                let nested = assistant.envelope.parent_tool_use_id.is_some()
                    || assistant.envelope.agent_id.is_some();
                if assistant.error.is_some() {
                    self.label(Color::Red, "[assistant] error")?;
                } else if assistant.aborted {
                    self.label(Color::Yellow, "[assistant] interrupted")?;
                } else if nested {
                    self.label(Color::Green, "[assistant] subagent")?;
                } else {
                    self.label(Color::Green, "[assistant]")?;
                }
                self.content(
                    &assistant.message.content,
                    !nested && !assistant.aborted && assistant.error.is_none(),
                )?;
                if let Some(reason) = &assistant.message.stop_reason {
                    self.stop_reason(reason)?;
                }
            }
            OutputMessage::User(user) => {
                let blocks = &user.message.content;
                let tool_result = user.tool_use_result.is_some()
                    || user.tool_result_meta.is_some()
                    || user.tool_results().next().is_some();
                let (label, show_text) = if tool_result {
                    ("tool result", false)
                } else if user.envelope.parent_tool_use_id.is_some()
                    || user.envelope.agent_id.is_some()
                {
                    ("subagent", false)
                } else if user.is_synthetic {
                    ("synthetic", false)
                } else if user.is_replay {
                    // Replays can include command arguments and local stdout.
                    ("replay", false)
                } else {
                    ("message", true)
                };
                let id = user.envelope.uuid.as_deref().map_or("", tag);
                self.label(Color::Yellow, format!("[user] {label} {id}"))?;
                self.content(blocks, show_text)?;
            }
            OutputMessage::Result(result) => self.result(result)?,
            OutputMessage::Unknown(raw) => {
                let kind = field(raw, "type");
                let subtype = raw["subtype"].as_str().map_or("", tag);
                self.label(Color::DarkGrey, format!("[{kind}] {subtype}"))?;
            }
            _ => self.label(Color::DarkGrey, "[unknown]")?,
        }
        writeln!(self.output)
    }

    /// Reports session and task state without printing paths or task prompts.
    fn system(&mut self, system: &SystemMessage) -> io::Result<()> {
        let color = match system {
            SystemMessage::Error(_) | SystemMessage::MirrorError(_) => Color::Red,
            _ => Color::Cyan,
        };
        self.label(color, format!("[system] {}", tag(system.subtype())))?;
        match system {
            SystemMessage::Init(init) => writeln!(
                self.output,
                "  model: {}, mode: {}, tools: {}, plugins: {}",
                tag(&init.model),
                tag(&init.permission_mode),
                init.tools.len(),
                init.plugins.len()
            ),
            SystemMessage::Status(status) => {
                if let Some(activity) = &status.status {
                    writeln!(self.output, "  activity: {}", tag(activity))?;
                }
                if let Some(mode) = &status.permission_mode {
                    writeln!(self.output, "  mode: {}", tag(mode))?;
                }
                Ok(())
            }
            SystemMessage::TaskStarted(task) => {
                writeln!(self.output, "  task: {}", tag(&task.task_id))
            }
            SystemMessage::TaskProgress(task) => writeln!(
                self.output,
                "  task: {}, tokens: {}",
                tag(&task.task_id),
                task.usage.total_tokens
            ),
            SystemMessage::TaskUpdated(task) => writeln!(
                self.output,
                "  task: {} {}",
                tag(&task.task_id),
                task.patch.status.as_deref().map_or("", tag)
            ),
            SystemMessage::TaskNotification(task) => writeln!(
                self.output,
                "  task: {} {}",
                tag(&task.task_id),
                tag(&task.status)
            ),
            _ => Ok(()),
        }
    }

    /// Bounds unknown stop reasons like other wire tags.
    fn stop_reason(&mut self, reason: &StopReason) -> io::Result<()> {
        match reason {
            StopReason::Unknown(raw) => writeln!(self.output, "  stop_reason: {}", tag(raw)),
            known => writeln!(self.output, "  stop_reason: {known:?}"),
        }
    }

    /// Summarizes the outcome without repeating text or exposing diagnostics.
    fn result(&mut self, result: &ResultMessage) -> io::Result<()> {
        let (color, label) = match result.subtype.as_str() {
            "success" if result.is_error() => (Color::Red, "error"),
            "success" => (Color::Magenta, "success"),
            subtype => (Color::Red, tag(subtype)),
        };
        self.label(color, format!("[result] {label}"))?;
        if let Some(reason) = &result.stop_reason {
            self.stop_reason(reason)?;
        }
        if !result.permission_denials.is_empty() {
            writeln!(
                self.output,
                "  permission denials: {}",
                result.permission_denials.len()
            )?;
        }
        if let Some(status) = result.api_error_status {
            writeln!(self.output, "  API status: {status}")?;
        }
        writeln!(
            self.output,
            "  duration: {}ms, turns: {}",
            result.duration_ms, result.num_turns
        )?;
        if let Some(cost) = result.total_cost_usd {
            writeln!(self.output, "  cost: ${cost:.6}")?;
        }
        if let Some(usage) = &result.usage {
            writeln!(
                self.output,
                "  tokens: {} in, {} out, {} cache_create, {} cache_read",
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_creation_input_tokens,
                usage.cache_read_input_tokens
            )?;
        }
        Ok(())
    }

    /// Reports stream diagnostics, leaving text and tools to complete records.
    fn stream(&mut self, event: &StreamEvent) -> io::Result<()> {
        let kind = match event {
            StreamEvent::Error { .. } => return self.label(Color::Red, "[stream] error"),
            StreamEvent::Unknown { event_type, .. } => tag(event_type),
            StreamEvent::ContentBlockStart {
                content_block: Content::Unknown(raw),
                ..
            }
            | StreamEvent::ContentBlockDelta {
                delta: Delta::Unknown(raw),
                ..
            } => field(raw, "type"),
            _ => return Ok(()),
        };
        self.label(Color::DarkGrey, format!("[stream] unknown: {kind}"))
    }

    /// Shows tool identities and outcomes but never their arguments or results.
    fn content(&mut self, blocks: &[Content], show_text: bool) -> io::Result<()> {
        for block in blocks {
            match block {
                Content::Text { text, .. } if show_text => {
                    for line in text.lines() {
                        let mut line = line.to_owned();
                        line.retain(|c| !c.is_control() || c == '\t');
                        writeln!(self.output, "  {line}")?;
                    }
                }
                Content::Text { .. } => writeln!(self.output, "  <text withheld>")?,
                Content::ToolUse(tool) => self.label(
                    Color::Blue,
                    format!("  tool_use: {} ({})", tag(&tool.name), tag(&tool.id)),
                )?,
                Content::ToolResult(result) => {
                    let status = if result.is_error == Some(true) {
                        "error"
                    } else {
                        "ok"
                    };
                    self.label(
                        Color::Blue,
                        format!("  tool_result: {} ({status})", tag(&result.tool_use_id)),
                    )?;
                }
                Content::ServerToolUse { id, name, .. } => self.label(
                    Color::Cyan,
                    format!("  server_tool: {} ({})", tag(name), tag(id)),
                )?,
                Content::WebSearchToolResult { tool_use_id, .. } => self.label(
                    Color::Cyan,
                    format!("  web_search_result: {}", tag(tool_use_id)),
                )?,
                Content::Thinking { .. } | Content::RedactedThinking { .. } => {
                    writeln!(self.output, "  <thinking withheld>")?;
                }
                Content::Image { .. } => writeln!(self.output, "  <image>")?,
                Content::Unknown(raw) => {
                    writeln!(self.output, "  <unknown: {}>", field(raw, "type"))?
                }
            }
        }
        Ok(())
    }
}

/// Exercises the production decoder and both output channels together.
/// Stream rendering, privacy and pipeline exit status.
#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use serde_json::{Value, json};

    use super::Printer;

    /// Captures a stream of synthetic records, adding shared session metadata.
    fn render(records: &[Value]) -> (ExitCode, String) {
        let mut input = Vec::new();
        for mut record in records.iter().cloned() {
            record["session_id"] = json!("session");
            record["uuid"] = json!("event");
            serde_json::to_writer(&mut input, &record).expect("encode fixture");
            input.push(b'\n');
        }
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let status = Printer {
            color: false,
            output: &mut output,
        }
        .run(input.as_slice(), &mut errors)
        .expect("print to buffers");
        output.extend(errors);
        (status, String::from_utf8(output).expect("UTF-8 output"))
    }

    /// Wraps a block fragment as a streaming event.
    fn delta(fragment: Value) -> Value {
        json!({"type": "stream_event", "event": {
            "type": "content_block_delta", "index": 0, "delta": fragment
        }})
    }

    /// Constructs a complete response with the given content blocks.
    fn assistant(content: Value) -> Value {
        json!({"type": "assistant", "message": {
            "id": "m", "model": "model", "role": "assistant", "content": content,
            "usage": {"input_tokens": 1, "output_tokens": 2}
        }})
    }

    /// Constructs a successful result without optional accounting.
    fn success() -> Value {
        json!({
            "type": "result", "subtype": "success", "is_error": false,
            "duration_ms": 1, "result": "answer"
        })
    }

    /// Late notifications do not reopen a turn or repeat the answer.
    #[test]
    fn prints_only_complete_text_and_keeps_completion() {
        let (status, output) = render(&[
            delta(json!({"type": "text_delta", "text": "answer"})),
            assistant(json!([{"type": "text", "text": "\u{1b}[2Janswer\nsecond line"}])),
            json!({"type": "stream_event", "event": {"type": "message_stop"}}),
            success(),
            json!({"type": "command_lifecycle", "command_uuid": "cmd", "state": "completed"}),
            json!({"type": "system", "subtype": "status", "status": "idle"}),
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}}),
            json!({"type": "future", "subtype": "updated", "data": "private"}),
        ]);
        assert_eq!(status, ExitCode::SUCCESS);
        assert_eq!(output.matches("answer").count(), 1);
        assert!(output.contains("second line") && output.contains("cmd"));
        assert!(output.contains("idle") && output.contains("allowed"));
        assert!(output.contains("[future] updated"));
        assert!(!output.contains('\x1b') && !output.contains("private"));
        assert!(!output.contains("cost:") && !output.contains("tokens:"));
    }

    /// Sensitive blocks and control records expose only protocol metadata.
    #[test]
    fn withholds_private_payloads() {
        let mut partial = assistant(json!("private"));
        partial["aborted"] = json!(true);
        let (status, output) = render(&[
            partial,
            json!({"type":"user", "isReplay":true, "message":{"role":"user", "content":"private"}}),
            delta(json!({"type": "thinking_delta", "thinking": "private"})),
            delta(json!({"type": "signature_delta", "signature": "private"})),
            delta(json!({"type": "input_json_delta", "partial_json": "private"})),
            delta(json!({"type": "future_delta", "data": "private"})),
            assistant(json!([
                {"type": "thinking", "thinking": "private", "signature": "private"},
                {"type": "redacted_thinking", "data": "private"},
                {"type": "image", "source": {"data": "private"}},
                {"type": "tool_use", "id": "t", "name": "Write", "input": {"path": "private"}},
                {"type": "server_tool_use", "id": "s", "name": "Search", "input": "private"},
                {"type": "future_block", "text": "private"}
            ])),
            json!({"type": "control_request", "request_id": "r", "request": {
                "subtype": "can_use_tool", "tool_name": "Write", "tool_use_id": "t",
                "input": {"data": "private"}
            }}),
            json!({"type": "control_response", "response": {
                "subtype": "success", "request_id": "r",
                "response": {"behavior": "deny", "message": "private"}
            }}),
            json!({"type": "user", "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "t", "content": "private", "is_error": true
            }]}}),
            json!({"type": "user", "parent_tool_use_id": "t",
                "message": {"role": "user", "content": "private"}}),
            json!({"type": "unsafe\nprivate", "subtype": "bad\u{1b}[2J"}),
            success(),
        ]);
        assert_eq!(status, ExitCode::SUCCESS);
        assert!(output.contains("interrupted") && output.contains("replay"));
        assert!(output.contains("can_use_tool Write") && output.contains("tool_result: t (error)"));
        assert!(output.contains("future_block") && output.contains("future_delta"));
        assert!(!output.contains("private") && !output.contains('\x1b'));
    }

    /// Neither a later success nor a previous result masks a stream failure.
    #[test]
    fn fails_on_bad_records_failed_turns_and_premature_eof() {
        let malformed = json!({"type": "control_request", "request": "private"});
        let (status, output) = render(&[malformed, success()]);
        assert_eq!(status, ExitCode::FAILURE);
        assert!(output.contains("line 1") && output.contains("[result] success"));
        assert!(!output.contains("private"));

        let failed = json!({
            "type": "result", "subtype": "success", "is_error": true, "duration_ms": 1,
            "api_error_status": 400, "errors": ["private"], "result": "private"
        });
        let (status, output) = render(&[failed, success()]);
        assert_eq!(status, ExitCode::FAILURE);
        assert!(output.contains("400") && !output.contains("private"));

        let (status, output) = render(&[success(), assistant(json!([]))]);
        assert_eq!(status, ExitCode::FAILURE);
        assert!(output.contains("without a result"));
    }
}
