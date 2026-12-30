//! Renders newline-delimited CLI messages from standard input.

use std::{
    env,
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
};

use claus::{
    anthropic::{Content, Delta, StreamEvent, WebSearchToolResultContent},
    claudio::protocol::{OutputMessage, parse_line},
};
use crossterm::style::{Color, Stylize};

/// Stops quietly when the downstream end of a pipeline closes.
fn main() -> io::Result<ExitCode> {
    match run() {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        result => result,
    }
}

/// Reports malformed records without echoing potentially sensitive input.
fn run() -> io::Result<ExitCode> {
    let stdout = io::stdout();
    let mut printer = Printer {
        color: stdout.is_terminal() && env::var_os("NO_COLOR").is_none(),
        output: stdout.lock(),
    };
    let mut status = ExitCode::SUCCESS;
    let mut complete = false;
    for (index, line) in io::stdin().lock().lines().enumerate() {
        match parse_line(&line?) {
            Some(Ok(message)) => {
                match &message {
                    OutputMessage::Result(result) => {
                        complete = true;
                        if result.is_error() {
                            status = ExitCode::FAILURE;
                        }
                    }
                    OutputMessage::Unknown(_) => {}
                    _ => complete = false,
                }
                printer.message(&message)?;
                printer.output.flush()?;
            }
            Some(Err(error)) => {
                eprintln!(
                    "line {}, column {}: invalid record ({:?})",
                    index + 1,
                    error.column(),
                    error.classify()
                );
                status = ExitCode::FAILURE;
            }
            None => continue,
        }
    }
    if !complete {
        eprintln!("stream ended without a result");
        return Ok(ExitCode::FAILURE);
    }
    Ok(status)
}

/// Renders one event at a time so partial replies are immediately visible.
struct Printer<W> {
    /// Whether to highlight labels and streaming deltas.
    color: bool,
    /// Destination for formatted messages.
    output: W,
}

impl<W: Write> Printer<W> {
    /// Keeps control sequences from the input out of the terminal.
    fn write(&mut self, color: Option<Color>, text: impl Into<String>) -> io::Result<()> {
        let mut text = text.into();
        text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
        if self.color
            && let Some(color) = color
        {
            write!(self.output, "{}", text.with(color).bold())
        } else {
            self.output.write_all(text.as_bytes())
        }
    }

    /// Prints a complete message or a fragment of a streaming reply.
    fn message(&mut self, message: &OutputMessage) -> io::Result<()> {
        match message {
            OutputMessage::System(sys) => {
                self.write(Some(Color::Cyan), format!("[system] {}\n", sys.subtype))?;
                self.write(
                    None,
                    format!("  model: {}\n  cwd: {}\n", sys.model, sys.cwd),
                )?;
                if !sys.tools.is_empty() {
                    self.write(None, format!("  tools: {}\n", sys.tools.join(", ")))?;
                }
                for server in &sys.mcp_servers {
                    self.write(
                        None,
                        format!("  mcp: {} ({})\n", server.name, server.status),
                    )?;
                }
            }
            OutputMessage::StreamEvent(event) => return self.stream(&event.event),
            OutputMessage::Assistant(assistant) => {
                self.write(Some(Color::Green), "[assistant]\n")?;
                for block in &assistant.message.content {
                    self.content(block)?;
                }
                if let Some(reason) = &assistant.message.stop_reason {
                    self.write(None, format!("  stop_reason: {reason:?}\n"))?;
                }
            }
            OutputMessage::User(user) => {
                self.write(Some(Color::Yellow), "[user]\n")?;
                for block in &user.message.content {
                    self.content(block)?;
                }
            }
            OutputMessage::Result(result) => {
                let (color, label) = match result.subtype.as_str() {
                    "success" if result.is_error() => (Color::Red, "error"),
                    "success" => (Color::Magenta, "success"),
                    subtype => (Color::Red, subtype),
                };
                self.write(Some(color), format!("[result] {label}\n"))?;
                if let Some(text) = &result.result {
                    self.write(None, format!("  result: {}\n", truncate(text, 200)))?;
                }
                for error in &result.errors {
                    self.write(Some(Color::Red), format!("  error: {error}\n"))?;
                }
                self.write(
                    None,
                    format!(
                        "  duration: {}ms\n  turns: {}\n  cost: ${:.6}\n",
                        result.duration_ms, result.num_turns, result.total_cost_usd
                    ),
                )?;
                let usage = &result.usage;
                self.write(
                    None,
                    format!(
                        "  tokens: {} in, {} out, {} cache_create, {} cache_read\n",
                        usage.input_tokens,
                        usage.output_tokens,
                        usage.cache_creation_input_tokens,
                        usage.cache_read_input_tokens
                    ),
                )?;
            }
            OutputMessage::Unknown(raw) => {
                let kind = raw["type"].as_str().unwrap_or("unknown");
                let subtype = raw["subtype"].as_str().unwrap_or_default();
                self.write(Some(Color::DarkGrey), format!("[{kind}] {subtype}\n"))?;
            }
        }
        writeln!(self.output)
    }

    /// Renders a streaming event without inserting line breaks between deltas.
    fn stream(&mut self, event: &StreamEvent) -> io::Result<()> {
        let label = Some(Color::DarkGreen);
        match event {
            StreamEvent::MessageStart { .. } => self.write(label, "[stream] message_start\n"),
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                self.write(label, format!("[stream] block {index} start: "))?;
                match content_block {
                    Content::Text { text, .. } => self.write(None, text),
                    Content::Thinking { thinking, .. } => {
                        self.write(Some(Color::DarkBlue), thinking)
                    }
                    other => self.content(other),
                }
            }
            StreamEvent::ContentBlockDelta { delta, .. } => match delta {
                Delta::TextDelta { text } => self.write(None, text),
                Delta::InputJsonDelta { partial_json } => {
                    self.write(Some(Color::DarkGrey), partial_json)
                }
                Delta::ThinkingDelta { thinking } => self.write(Some(Color::DarkBlue), thinking),
                _ => Ok(()),
            },
            StreamEvent::ContentBlockStop { index } => {
                self.write(label, format!("\n[stream] block {index} stop\n"))
            }
            StreamEvent::MessageDelta { delta, .. } => {
                if let Some(reason) = &delta.stop_reason {
                    self.write(label, format!("[stream] stop: {reason:?}\n"))?;
                }
                Ok(())
            }
            StreamEvent::MessageStop => self.write(label, "[stream] message_stop\n"),
            StreamEvent::Ping => Ok(()),
            StreamEvent::Error { error } => {
                self.write(Some(Color::Red), format!("[stream] error: {error}\n"))
            }
            StreamEvent::Unknown { event_type, .. } => self.write(
                Some(Color::DarkGrey),
                format!("[stream] unknown: {event_type}\n"),
            ),
        }
    }

    /// Displays content without dumping binary or opaque protocol fields.
    fn content(&mut self, block: &Content) -> io::Result<()> {
        match block {
            Content::Text { text, .. } => {
                for line in text.lines() {
                    self.write(None, format!("  {line}\n"))?;
                }
            }
            Content::ToolUse(tool) => {
                self.write(
                    Some(Color::Blue),
                    format!("  tool_use: {} ({})\n", tool.name, tool.id),
                )?;
                for line in format!("{:#}", tool.input).lines() {
                    self.write(None, format!("    {line}\n"))?;
                }
            }
            Content::ToolResult(result) => {
                let status = if result.is_error == Some(true) {
                    "error"
                } else {
                    "ok"
                };
                self.write(
                    Some(Color::Blue),
                    format!("  tool_result: {} ({status})\n", result.tool_use_id),
                )?;
                for line in truncate(&result.content.to_string(), 500).lines() {
                    self.write(None, format!("    {line}\n"))?;
                }
            }
            Content::ServerToolUse {
                id, name, input, ..
            } => {
                self.write(Some(Color::Cyan), format!("  server_tool: {name} ({id})\n"))?;
                self.write(None, format!("    input: {input}\n"))?;
            }
            Content::WebSearchToolResult {
                tool_use_id,
                content,
                ..
            } => {
                self.write(
                    Some(Color::Cyan),
                    format!("  web_search_result: {tool_use_id}\n"),
                )?;
                match content {
                    WebSearchToolResultContent::Results(results) => {
                        for result in results {
                            self.write(None, format!("    - {} ({})\n", result.title, result.url))?;
                        }
                    }
                    WebSearchToolResultContent::Error { error_code, .. } => {
                        self.write(Some(Color::Red), format!("    error: {error_code}\n"))?;
                    }
                }
            }
            Content::Thinking { thinking, .. } => {
                self.write(Some(Color::DarkBlue), format!("  {thinking}\n"))?
            }
            Content::RedactedThinking { .. } => self.write(None, "  <redacted thinking>\n")?,
            Content::Image { .. } => self.write(None, "  <image>\n")?,
            Content::Unknown(_) => self.write(None, "  <unknown content>\n")?,
        }
        Ok(())
    }
}

/// Truncates after a given number of Unicode scalar values.
fn truncate(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Printer, truncate};

    #[test]
    fn truncation_respects_character_boundaries() {
        assert_eq!(truncate("a\u{e9}b", 2), "a\u{e9}...");
        assert_eq!(truncate("a\u{e9}", 2), "a\u{e9}");
    }

    #[test]
    fn input_cannot_inject_terminal_escapes() {
        let mut printer = Printer {
            color: false,
            output: Vec::new(),
        };
        printer
            .write(None, "\x1b[2Jtext\n")
            .expect("write to buffer");
        assert_eq!(printer.output, b"[2Jtext\n");
    }
}
