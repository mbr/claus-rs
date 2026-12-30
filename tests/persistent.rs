//! Replay isolated CLI captures through the public API without a subprocess.

use std::{collections::BTreeMap, process::Output};

use claus::{
    anthropic::{Content, Delta, StreamEvent, ToolResultContent},
    claudio::{
        PermissionMode,
        control::{
            ControlRequest, Decision, HostRequest, Request, Response, Success, encode_decision,
            encode_error,
        },
        protocol::{
            CommandState, InputMessage, OutputMessage, Record, RunError, parse_line, parse_output,
        },
        session::{Event, Session, SessionError},
        system::SystemMessage,
    },
};
use serde_json::{Value, json};

/// Loads a versioned capture relative to this integration test.
macro_rules! capture {
    ($name:literal) => {
        include_str!(concat!("fixtures/2.1.299/", $name, ".jsonl"))
    };
}

/// Decodes an individual record, deliberately without any live state.
fn decode(line: &str) -> OutputMessage {
    parse_line(line)
        .expect("nonblank record")
        .expect("valid record")
}

/// Treats the end of a capture as a clean process exit.
fn finished(text: &str) -> Result<Vec<OutputMessage>, RunError> {
    parse_output(&Output {
        stdout: text.as_bytes().to_vec(),
        stderr: Vec::new(),
        status: Default::default(),
    })
}

/// Identical text does not imply a duplicate submission, even within a session.
#[test]
fn replay_links_commands_not_prompts() {
    let input: Vec<Value> = capture!("turns.stdin")
        .lines()
        .map(|line| serde_json::from_str(line).expect("prompt"))
        .collect();
    assert_eq!(input[0]["message"], input[1]["message"]);
    assert_ne!(input[0]["uuid"], input[1]["uuid"]);
    let mut turn = 0;
    let mut partial = String::new();
    let mut signature = String::new();
    let mut replays = 0;
    let mut results = 0;
    let mut starts = 0;
    for message in finished(capture!("turns")).expect("trailing lifecycle after both turns") {
        let uuid = input[turn]["uuid"].as_str().expect("command ID");
        match message {
            OutputMessage::CommandLifecycle(change) => {
                assert_eq!(change.command_uuid, uuid);
                assert_ne!(change.envelope.uuid.as_deref(), Some(uuid));
                if change.state == CommandState::Completed {
                    turn += 1;
                    assert_eq!(results, turn);
                    partial.clear();
                }
            }
            OutputMessage::System(SystemMessage::Init(_)) => starts += 1,
            OutputMessage::User(user) if user.is_replay => {
                assert_eq!(user.envelope.uuid.as_deref(), Some(uuid));
                replays += 1;
            }
            OutputMessage::StreamEvent(event) => match event.event {
                StreamEvent::ContentBlockDelta {
                    delta: Delta::TextDelta { text },
                    ..
                } => partial.push_str(&text),
                StreamEvent::ContentBlockDelta {
                    delta: Delta::SignatureDelta { signature: data },
                    ..
                } => signature.push_str(&data),
                _ => {}
            },
            OutputMessage::Assistant(assistant) => {
                for block in assistant.message.content {
                    match block {
                        Content::Thinking {
                            signature: Some(data),
                            ..
                        } => assert_eq!(data, signature),
                        Content::Text { text, .. } => assert_eq!(text, partial),
                        _ => panic!("expected signed thinking or text"),
                    }
                }
            }
            OutputMessage::Result(result) => {
                assert_eq!(result.envelope.user_message_uuid.as_deref(), Some(uuid));
                assert_eq!(result.result.as_deref(), Some(partial.as_str()));
                assert!(
                    result
                        .model_usage
                        .values()
                        .any(|usage| usage.cost_usd.is_some())
                );
                results += 1;
            }
            _ => {}
        }
    }
    assert_eq!((turn, replays, starts, results), (2, 2, 2, 2));
    assert!(!signature.is_empty());
}

/// Rebinds only the opaque IDs when comparing generated records with a capture.
#[test]
fn pipelined_controls_complete_in_reply_order() {
    let mut session = Session::default();
    let mut ids = BTreeMap::new();
    let requests = [
        HostRequest::Initialize,
        HostRequest::GetContextUsage,
        HostRequest::McpStatus,
        HostRequest::SetModel {
            model: "sonnet".into(),
        },
        HostRequest::SetPermissionMode {
            mode: PermissionMode::Manual,
        },
        HostRequest::Interrupt,
    ];
    for (request, line) in requests.into_iter().zip(capture!("controls.stdin").lines()) {
        let sent = session.request(request).expect("outbound control");
        let mut expected: Value = serde_json::from_str(line).expect("recorded host request");
        let key = expected["request_id"].as_str().expect("wire ID").to_owned();
        expected["request_id"] = json!(sent.request_id);
        assert_eq!(
            serde_json::from_str::<Value>(&sent.line).expect("encoded"),
            expected
        );
        ids.insert(key, sent.request_id);
    }
    let mut operations = Vec::new();
    for line in capture!("controls").lines() {
        let mut message = decode(line);
        let OutputMessage::ControlResponse(reply) = &mut message else {
            panic!("reply")
        };
        if let Response::Success { request_id, .. } = &mut reply.response {
            *request_id = ids[request_id].clone();
            let Event::Replied { reply, .. } = session.receive(&message).expect("correlated")
            else {
                panic!("missing correlation")
            };
            operations.push(reply);
        }
        assert!(matches!(
            session.receive(&message),
            Ok(Event::Unmatched { .. })
        ));
    }
    assert!(matches!(
        operations.as_slice(),
        [
            Success::Initialize(_),
            Success::GetContextUsage(_),
            Success::McpStatus { .. },
            Success::SetPermissionMode { .. },
            Success::Interrupt { .. },
            Success::SetModel
        ]
    ));
    assert!(session.disconnect().is_empty());
}

/// Compares a response with its wire echo, not with the success of the turn.
#[test]
fn permission_decisions_and_tool_execution_are_distinct() {
    for (capture, allow) in [(capture!("allow"), true), (capture!("deny"), false)] {
        let mut session = Session::default();
        let mut fragments = String::new();
        let mut decision = None;
        let mut observed = false;
        for message in finished(capture).expect("completed turn") {
            let event = session.receive(&message).expect("valid exchange");
            match (message, event) {
                (OutputMessage::StreamEvent(update), _) => {
                    if let StreamEvent::ContentBlockDelta {
                        delta: Delta::InputJsonDelta { partial_json },
                        ..
                    } = update.event
                    {
                        fragments.push_str(&partial_json);
                    }
                }
                (OutputMessage::ControlRequest(request), Event::Requested(pending)) => {
                    let Request::CanUseTool(tool) = request.request else {
                        panic!("approval")
                    };
                    assert_eq!(
                        serde_json::from_str::<Value>(&fragments).expect("split input"),
                        json!(tool.input)
                    );
                    let answer = if allow {
                        Decision::AllowOnce { input: tool.input }
                    } else {
                        Decision::Deny {
                            message: "Not approved.".into(),
                        }
                    };
                    decision = Some(session.answer(&pending, answer).expect("first answer"));
                    assert!(matches!(
                        session.reject(&pending, "late"),
                        Err(SessionError::Stale)
                    ));
                }
                (OutputMessage::ControlResponse(reply), Event::Unmatched { .. }) => {
                    let line = decision.take().expect("sent before echo");
                    let encoded: Value = serde_json::from_str(&line).expect("decision");
                    let Response::Success {
                        request_id,
                        response,
                        ..
                    } = reply.response
                    else {
                        panic!("successful exchange")
                    };
                    assert_eq!(encoded["response"]["request_id"], request_id);
                    assert_eq!(encoded["response"]["response"], json!(response));
                }
                (OutputMessage::User(user), _) => {
                    for result in user.tool_results() {
                        assert_eq!(result.is_error.unwrap_or_default(), !allow);
                        observed = true;
                    }
                }
                (OutputMessage::Result(result), _) => {
                    assert_eq!(result.permission_denials.is_empty(), allow);
                    assert!(!result.is_error());
                }
                _ => {}
            }
        }
        assert!(observed && decision.is_none() && session.disconnect().is_empty());
    }
}

/// Cancellation, EOF and new processes all invalidate old approval handles.
#[test]
fn stale_approvals_never_authorize_another_call() {
    let mut session = Session::default();
    let mut frames = capture!("cancel").lines().map(decode);
    let request = frames
        .find(|frame| matches!(frame, OutputMessage::ControlRequest(_)))
        .expect("request");
    let Event::Requested(previous) = session.receive(&request).expect("live request") else {
        panic!("pending")
    };
    let cancel = frames.next().expect("cancellation");
    assert!(matches!(
        session.receive(&cancel),
        Ok(Event::Cancelled { .. })
    ));
    let Event::Requested(current) = session.receive(&request).expect("new occurrence") else {
        panic!("pending")
    };
    assert!(matches!(
        session.answer(
            &previous,
            Decision::AllowOnce {
                input: Default::default()
            }
        ),
        Err(SessionError::Stale)
    ));
    let outstanding = session.request(HostRequest::Interrupt).expect("request");
    let unresolved = session.disconnect();
    assert_eq!(unresolved.received, [current.request_id()]);
    assert!(unresolved.sent.contains_key(&outstanding.request_id));
    let mut next = Session::default();
    let Event::Requested(fresh) = next.receive(&request).expect("independent process") else {
        panic!("expected a fresh request");
    };
    assert!(matches!(
        next.reject(&current, "late"),
        Err(SessionError::Stale)
    ));
    assert!(matches!(
        next.receive(&request),
        Err(SessionError::AmbiguousId)
    ));
    assert!(matches!(
        next.reject(&fresh, "ambiguous"),
        Err(SessionError::Stale)
    ));
}

/// Echoes, cancellations and delayed replies cannot settle an unrelated request.
#[test]
fn host_requests_are_retired_once_in_their_own_direction() {
    let mut session = Session::default();
    let first = session.request(HostRequest::Interrupt).expect("first");
    let second = session.request(HostRequest::Interrupt).expect("second");
    let cancel = decode(&session.cancel(&first.request_id).expect("withdraw"));
    let echo = encode_decision(
        &second.request_id,
        &Decision::Deny {
            message: "no".into(),
        },
    )
    .expect("decision");
    let late = encode_error(&first.request_id, "late").expect("late reply");
    for frame in [cancel, decode(&echo), decode(&late)] {
        assert!(matches!(
            session.receive(&frame),
            Ok(Event::Unmatched { .. })
        ));
    }
    let error = decode(&encode_error(&second.request_id, "unsupported").expect("reply"));
    assert!(
        matches!(session.receive(&error), Err(SessionError::Rejected { request_id }) if request_id == second.request_id)
    );
    assert!(matches!(
        session.receive(&error),
        Ok(Event::Unmatched { .. })
    ));
    assert!(session.disconnect().is_empty());
}

/// An earlier result cannot settle an already queued follow-up.
#[test]
fn queued_commands_are_checked_individually_at_eof() {
    let capture = capture!("queued")
        .lines()
        .take(7)
        .map(|line| {
            let mut frame: Value = serde_json::from_str(line).expect("valid capture");
            if frame["type"] == "result" {
                frame["is_error"] = json!(false);
                frame["subtype"] = json!("success");
            }
            frame.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(matches!(
        finished(&capture),
        Err(RunError::MissingResult { .. })
    ));
}

/// An acknowledgement does not clear a command the CLI still has queued.
#[test]
fn interrupt_is_not_a_completion_barrier() {
    for capture in [
        capture!("interrupt"),
        capture!("queued"),
        capture!("cancel"),
    ] {
        let Err(RunError::ResultError { messages, .. }) = finished(capture) else {
            panic!("interrupted turn")
        };
        let mut queued = Vec::new();
        let mut outcomes = Vec::new();
        for message in messages {
            match message {
                OutputMessage::ControlResponse(reply) => {
                    let Response::Success { response, .. } = reply.response else {
                        panic!("ack")
                    };
                    let Success::Interrupt { still_queued } = HostRequest::Interrupt
                        .decode_success(response)
                        .expect("receipt")
                    else {
                        panic!("receipt")
                    };
                    queued = still_queued;
                    assert!(outcomes.is_empty());
                }
                OutputMessage::Result(turn) => {
                    if let Some(id) = queued.first() {
                        assert_eq!(turn.queued_turn_count, Some(0));
                        assert_eq!(
                            turn.envelope.user_message_uuid.as_ref() == Some(id),
                            !turn.is_error()
                        );
                    }
                    outcomes.push(turn.is_error());
                }
                _ => {}
            }
        }
        assert_eq!(outcomes, [true, false]);
    }
}

/// Parent IDs distinguish nested tool failures from a successful parent result.
#[test]
fn nested_tool_results_preserve_both_levels() {
    let messages = finished(capture!("nested")).expect("subagent run");
    let results: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            OutputMessage::User(user) => user.tool_results().next().map(|result| (user, result)),
            _ => None,
        })
        .collect();
    let [(child, failure), (parent, success)] = results.as_slice() else {
        panic!("nested results")
    };
    assert_eq!(
        child.envelope.parent_tool_use_id.as_ref(),
        Some(&success.tool_use_id)
    );
    assert!(child.envelope.agent_id.is_some());
    assert_eq!(failure.is_error, Some(true));
    assert!(matches!(success.content, ToolResultContent::Content(_)));
    assert!(
        parent
            .tool_use_result
            .as_ref()
            .is_some_and(Value::is_object)
    );
}

/// Resumption preserves the session ID, not the prompt or event ID.
#[test]
fn resume_is_not_resubmission() {
    let mut ids = Vec::new();
    for capture in [capture!("create"), capture!("resume")] {
        for message in finished(capture).expect("complete turn") {
            if let OutputMessage::User(user) = message {
                assert!(user.is_replay);
                ids.push((user.envelope.session_id, user.envelope.uuid));
            }
        }
    }
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].0, ids[1].0);
    assert_ne!(ids[0].1, ids[1].1);
}

/// A single bad frame does not lose later records or alter the original bytes.
#[test]
fn malformed_or_unfamiliar_input_never_becomes_an_approval() {
    for line in [
        "{",
        r#"{"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"t","input":{"path":"ok","path":"other"}}}"#,
        r#"{"type":"control_request","request_id":"a","request":{"subtype":"future","subtype":"can_use_tool"}}"#,
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"a","request_id":"b"}}"#,
    ] {
        assert!(Record::decode(line.as_bytes()).is_err());
        assert!(serde_json::from_str::<ControlRequest>(line).is_err());
    }
    let raw = r#"{"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"t","input":{"$serde_json::private::RawValue":"{}"}}}"#;
    assert!(Record::decode(raw.as_bytes()).is_err());
    let bytes = b" {\"type\":\"control_request\",\"request_id\":\"x\",\"request\":{\"subtype\":\"future\",\"more\":true}}\r\n";
    let record = Record::decode(bytes).expect("future request");
    assert_eq!(record.raw, bytes);
    let mut session = Session::default();
    let Event::Requested(prompt) = session.receive(&record.message).expect("received") else {
        panic!("request")
    };
    assert!(!prompt.is_permission());
    assert!(matches!(
        session.answer(
            &prompt,
            Decision::AllowOnce {
                input: Default::default()
            }
        ),
        Err(SessionError::NotPermission)
    ));
    let error = session
        .reject(&prompt, "unsupported")
        .expect("correlated error");
    assert!(
        matches!(decode(&error), OutputMessage::ControlResponse(reply) if reply.request_id() == "x" && matches!(reply.response,Response::Error{..}))
    );
    assert!(session.disconnect().is_empty());
}

/// Other captured record shapes and baseline one-shot compatibility.
#[test]
fn individual_records_are_independently_decodable() {
    for capture in [
        capture!("compact"),
        capture!("oneshot"),
        capture!("pending"),
    ] {
        finished(capture).expect("valid capture");
    }
    assert!(matches!(
        finished(capture!("failure")),
        Err(RunError::ResultError { .. })
    ));
    let OutputMessage::User(user) = decode(capture!("image")) else {
        panic!("image replay")
    };
    let Content::Image {
        source: Some(source),
        ..
    } = &user.message.content[1]
    else {
        panic!("image data")
    };
    let image = Content::from_base64_image("image/png", source["data"].as_str().expect("base64"));
    let input = InputMessage::with_content(vec![Content::from_text("line 1\nline 2"), image])
        .with_uuid("prompt");
    let encoded = input.encode().expect("encoded input");
    assert!(encoded.ends_with('\n') && encoded.lines().count() == 1);
    let body: Value = serde_json::from_str(&encoded).expect("record");
    assert_eq!(body["uuid"], "prompt");
    assert_eq!(body["message"]["content"][1]["source"], json!(source));
}
