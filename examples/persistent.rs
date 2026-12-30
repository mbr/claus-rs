//! Runs two turns in one `claude` process and denies tool requests.
//!
//! `cargo run --example persistent` uses the CLI on `PATH` and may incur
//! charges. Run in a trusted, disposable directory. The launch restrictions
//! are not a sandbox. This requires `command_lifecycle` as in CLI `2.1.299`.

use std::{
    error::Error,
    io::{self, BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use claus::claudio::{
    CliBuilder, PermissionMode,
    control::{Decision, HostRequest},
    protocol::{self, CommandState, InputMessage, OutputMessage},
    session::{Event, Session},
};

/// Returns failures from the pipe worker to the supervising thread.
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Ensures an early return also terminates and reaps the CLI.
struct Cli(Child);

impl Drop for Cli {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Bounds the entire exchange, including waits for missing lifecycle records.
fn main() -> Result<()> {
    let mut command = CliBuilder::streaming()
        .permission_mode(PermissionMode::Manual)
        .safe_mode(true)
        .strict_mcp_config(true)
        .setting_sources([])
        .tools(Some(["Write"]))
        .try_build()?;
    let mut cli = Cli(command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?);
    let input = cli.0.stdin.take().ok_or("missing CLI stdin")?;
    let output = cli.0.stdout.take().ok_or("missing CLI stdout")?;
    let (done, completion) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let _ = done.send(converse(input, output));
    })?;
    let timeout = Duration::from_secs(45);
    let deadline = Instant::now() + timeout;
    completion
        .recv_timeout(timeout)
        .map_err(|_| "CLI exchange did not finish; check command_lifecycle support")??;
    loop {
        if let Some(status) = cli.0.try_wait()? {
            if !status.success() {
                return Err(format!("CLI exited with {status}").into());
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("CLI did not exit after EOF".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Keeps stdin open until the last command completes, then drains stdout.
fn converse(mut input: ChildStdin, output: ChildStdout) -> Result<()> {
    let mut output = BufReader::new(output);
    let mut session = Session::default();
    let init = session.request(HostRequest::Initialize)?;
    input.write_all(init.line.as_bytes())?;
    wait_for(
        Target::Reply(&init.request_id),
        &mut session,
        &mut input,
        &mut output,
    )?;

    let mut denied = false;
    for (uuid, prompt) in [
        ("a876058b-b829-4e8d-a505-7b6f0947b577", "Name a color."),
        (
            "ca08346c-763b-44ed-a246-bae52e728d53",
            "Try to write that color to marker.txt once. Report what happened.",
        ),
    ] {
        let line = InputMessage::text(prompt).with_uuid(uuid).encode()?;
        input.write_all(line.as_bytes())?;
        denied |= wait_for(Target::Turn(uuid), &mut session, &mut input, &mut output)?;
    }
    if !denied {
        eprintln!("No permission prompt was received; no denial was demonstrated.");
    }

    drop(input);
    io::copy(&mut output, &mut io::sink())?;
    if !session.disconnect().is_empty() {
        return Err("unresolved control requests at disconnect".into());
    }
    Ok(())
}

/// Identifies the outstanding operation in its own ID space.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// A response to a host request ID.
    Reply(&'a str),
    /// Both a result and completion for a command UUID.
    Turn(&'a str),
}

/// Handles control requests and reports whether a permission prompt was denied.
fn wait_for(
    target: Target<'_>,
    session: &mut Session,
    input: &mut ChildStdin,
    output: &mut impl BufRead,
) -> Result<bool> {
    let mut denied = false;
    let mut result = None;
    let mut completed = false;
    for line in output.lines() {
        let Some(record) = protocol::parse_line(&line?) else {
            continue;
        };
        let msg = record.map_err(|_| "invalid CLI record")?;
        let event = session.receive(&msg)?;
        match (target, event) {
            (_, Event::Requested(pending)) => {
                let line = if pending.is_permission() {
                    denied = true;
                    session.answer(
                        &pending,
                        Decision::Deny {
                            message: "This example does not permit tools.".into(),
                        },
                    )?
                } else {
                    session.reject(&pending, "Unsupported control request")?
                };
                input.write_all(line.as_bytes())?;
            }
            (Target::Reply(id), Event::Replied { request_id, .. }) if request_id == id => {
                return Ok(denied);
            }
            (Target::Turn(uuid), Event::Other) => {
                match msg {
                    OutputMessage::Result(turn) => {
                        let envelope = &turn.envelope;
                        if !envelope
                            .user_message_uuid
                            .iter()
                            .chain(&envelope.user_message_uuids)
                            .any(|id| id == uuid)
                        {
                            continue;
                        }
                        if turn.is_error() {
                            return Err("CLI turn failed".into());
                        }
                        result = Some(turn);
                    }
                    OutputMessage::CommandLifecycle(l) if l.command_uuid == uuid => match l.state {
                        CommandState::Completed => completed = true,
                        CommandState::Cancelled => return Err("command cancelled".into()),
                        _ => {}
                    },
                    _ => {}
                }
                if completed && let Some(turn) = result {
                    if let Some(mut text) = turn.result {
                        text.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
                        writeln!(io::stdout(), "{text}")?;
                    }
                    return Ok(denied);
                }
            }
            _ => {}
        }
    }
    Err("CLI closed stdout before completing the operation".into())
}
