//! Exercises the public wire codec against offline CLI captures.

use std::process::Output;

use claus::{
    anthropic::{Content, Delta, StreamEvent, ToolResultContent},
    claudio::{
        PermissionMode,
        control::{Decision, HostRequest, Request, Response, Success},
        protocol::{
            InputMessage, OutputMessage,
            OutputMessage::{
                Assistant, ControlCancelRequest, ControlRequest, ControlResponse, Result as Turn,
                User,
            },
            Prompt, Record, RunError, parse_line, parse_output,
        },
    },
};
use serde_json::{Value, json};

/// Loads a versioned capture relative to this integration test.
macro_rules! capture {
    ($name:literal) => {
        include_str!(concat!("fixtures/2.1.299/", $name, ".jsonl"))
    };
}

/// Checks framing before comparing JSON independently of field order.
fn wire(input: InputMessage) -> Value {
    let line = input.encode().expect("encoded input");
    let body = line.strip_suffix('\n').expect("terminating LF");
    assert!(!body.contains(['\n', '\r']));
    serde_json::from_str(body).expect("JSON record")
}

/// Decodes a single captured record.
fn decode(line: &str) -> OutputMessage {
    parse_line(line).expect("record").expect("valid JSON")
}

/// Treats the end of a capture as a clean process exit.
fn finished(text: &str) -> Result<Vec<OutputMessage>, RunError> {
    parse_output(&Output {
        stdout: text.as_bytes().to_vec(),
        stderr: Vec::new(),
        status: Default::default(),
    })
}

/// Extracts a typed content delta from a single output record.
fn delta(message: &OutputMessage) -> Option<&Delta> {
    if let OutputMessage::StreamEvent(update) = message
        && let StreamEvent::ContentBlockDelta { delta, .. } = &update.event
    {
        return Some(delta);
    }
    None
}

/// Identical prompts replay with distinct UUIDs, and signed thinking survives.
#[test]
fn turns_preserve_replay_ids_and_signatures() {
    let messages = finished(capture!("turns")).expect("two turns");
    let mut inputs = capture!("turns.stdin").lines();
    let mut streamed = String::new();
    let mut signed = None;
    for message in &messages {
        if let User(user) = message {
            assert!(user.is_replay);
            let prompt = inputs.next().expect("submitted prompt");
            let input: Value = serde_json::from_str(prompt).expect("prompt");
            assert_eq!(user.envelope.uuid.as_deref(), input["uuid"].as_str());
        }
        if let Some(Delta::SignatureDelta { signature }) = delta(message) {
            streamed.push_str(signature);
        }
        if let Assistant(reply) = message
            && let [Content::Thinking { signature, .. }] = reply.message.content.as_slice()
        {
            signed = signature.as_ref();
        }
    }
    assert!(inputs.next().is_none());
    assert!(!streamed.is_empty());
    assert_eq!(signed, Some(&streamed));
}

/// Resuming reuses the session ID but not the prompt UUID.
#[test]
fn resume_replays_only_the_new_prompt() {
    let [first, next] = [capture!("create"), capture!("resume")].map(|text| {
        let messages = finished(text).expect("complete turn");
        let [_, _, User(user), Assistant(_), Turn(_), _] = messages.as_slice() else {
            panic!("replay")
        };
        assert!(user.is_replay);
        user.envelope.clone()
    });
    assert_eq!(first.session_id, next.session_id);
    assert_ne!(first.uuid, next.uuid);
}

/// Re-encoding a replay preserves its image but omits output-only metadata.
#[test]
fn prompt_preserves_content_and_uuid() {
    let User(user) = decode(capture!("image")) else {
        panic!("image replay")
    };
    let prompt = Prompt::with_content(user.message.content).with_uuid("prompt");
    let input = wire(InputMessage::User(prompt));
    let replay: Value = serde_json::from_str(capture!("image")).expect("image record");
    assert_eq!(input["type"], "user");
    assert_eq!(input["uuid"], "prompt");
    assert_eq!(input["message"], replay["message"]);
    assert!(input.get("isReplay").is_none());
}

/// Host requests carry caller-supplied IDs and the CLI's control spellings.
#[test]
fn requests_match_captured_stdin() {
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
        let expected: Value = serde_json::from_str(line).expect("captured request");
        let id = expected["request_id"].as_str().expect("wire ID");
        assert_eq!(wire(InputMessage::request(id, request)), expected);
    }
}

/// The interrupt reply precedes the earlier model change's empty acknowledgement.
#[test]
fn out_of_order_replies_and_errors_keep_their_ids() {
    let mut replies = capture!("controls").lines().map(|line| match decode(line) {
        ControlResponse(reply) => reply.response,
        _ => panic!("control reply"),
    });
    let interrupt = replies.nth(4).expect("interrupt reply");
    assert_eq!(interrupt.request_id(), "interrupt-5");
    let model = replies.next().expect("model reply");
    assert_eq!(model.request_id(), "set_model-3");
    let Response::Success { response, .. } = model else {
        panic!("model acknowledgement")
    };
    let request = HostRequest::SetModel {
        model: "sonnet".into(),
    };
    assert!(matches!(
        request.decode_success(response),
        Ok(Success::SetModel { model: None })
    ));
    let failed = replies.next().expect("unsupported request reply");
    assert_eq!(failed.request_id(), "probe_unknown-6");
    assert!(matches!(failed, Response::Error { error, .. } if error.contains("probe_unknown")));
}

/// The CLI cancels a stale approval instead of echoing the late decision.
#[test]
fn permission_echoes_and_cancellations_match_the_request() {
    for (text, allow) in [
        (capture!("allow"), true),
        (capture!("deny"), false),
        (capture!("cancel"), true),
    ] {
        let mut lines = text.lines();
        let mut fragments = String::new();
        let request = loop {
            let message = decode(lines.next().expect("permission request"));
            if let ControlRequest(request) = message {
                break request;
            }
            if let Some(Delta::InputJsonDelta { partial_json }) = delta(&message) {
                fragments.push_str(partial_json);
            }
        };
        let Request::CanUseTool(tool) = request.request else {
            panic!("tool approval")
        };
        let line = lines.next().expect("echo or cancel");
        let expected: Value = serde_json::from_str(line).expect("control record");
        if let ControlCancelRequest(cancel) = decode(line) {
            assert_eq!(cancel.request_id, request.request_id);
            assert_eq!(wire(InputMessage::cancel(cancel.request_id)), expected);
            let late = capture!("cancel.stdin").lines().nth(2).expect("late allow");
            let ControlResponse(reply) = decode(late) else {
                panic!("late decision")
            };
            assert_eq!(reply.request_id(), request.request_id);
            continue;
        }
        let input: Value = serde_json::from_str(&fragments).expect("split tool input");
        assert_eq!(input, json!(tool.input));
        let decision = if allow {
            Decision::AllowOnce { input: tool.input }
        } else {
            Decision::Deny {
                message: "Not approved.".into(),
            }
        };
        assert_eq!(
            wire(InputMessage::decision(request.request_id, decision)),
            expected
        );
        let User(user) = decode(lines.next().expect("tool output")) else {
            panic!("tool result")
        };
        let result = user.tool_results().next().expect("tool result");
        assert_eq!(result.tool_use_id, tool.tool_use_id);
        assert_eq!(result.is_error.unwrap_or_default(), !allow);
    }
}

/// An interrupt acknowledgement and a later success do not hide a failed turn.
#[test]
fn interrupted_runs_preserve_both_results() {
    for (text, queued) in [
        (capture!("interrupt"), false),
        (capture!("queued"), true),
        (capture!("cancel"), false),
    ] {
        let Err(RunError::ResultError {
            messages, invalid, ..
        }) = finished(text)
        else {
            panic!("interrupted turn")
        };
        assert!(invalid.is_none());
        let events: Vec<_> = messages
            .iter()
            .filter(|m| matches!(m, ControlResponse(_) | Turn(_)))
            .collect();
        let [ControlResponse(ack), Turn(first), Turn(next)] = events.as_slice() else {
            panic!("interrupt reply followed by two results")
        };
        assert!(first.is_error() && !next.is_error());
        let Response::Success { response, .. } = &ack.response else {
            panic!("interrupt acknowledgement")
        };
        let Ok(Success::Interrupt { still_queued }) =
            HostRequest::Interrupt.decode_success(response.clone())
        else {
            panic!("interrupt payload")
        };
        assert_eq!(still_queued.len(), usize::from(queued));
        if queued {
            assert_eq!(still_queued, next.envelope.user_message_uuids);
        }
    }
}

/// An earlier success cannot complete a second command already in the queue.
#[test]
fn truncated_queued_turn_is_incomplete() {
    let lines: Vec<_> = capture!("turns").lines().take(22).collect();
    let [first, .., result, completed, queued] = lines.as_slice() else {
        panic!("first turn followed by a queued prompt")
    };
    let truncated = [*first, *queued, *result, *completed].join("\n");
    assert!(matches!(
        finished(&truncated),
        Err(RunError::MissingResult { .. })
    ));
}

/// A failed subagent call can have a successful parent tool result.
#[test]
fn nested_tool_results_preserve_both_levels() {
    let messages = finished(capture!("nested")).expect("subagent run");
    let results: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            User(user) => user.tool_results().next().map(|result| (user, result)),
            _ => None,
        })
        .collect();
    let [(child, failure), (_, success)] = results.as_slice() else {
        panic!("nested results")
    };
    assert_eq!(
        child.envelope.parent_tool_use_id.as_ref(),
        Some(&success.tool_use_id)
    );
    assert!(child.envelope.agent_id.is_some());
    assert_eq!(failure.is_error, Some(true));
    assert!(matches!(success.content, ToolResultContent::Content(_)));
    assert!(!success.is_error.unwrap_or_default());
}

/// Malformed records fail rather than falling back to unknown requests.
#[test]
fn malformed_controls_are_rejected() {
    for line in [
        "{",
        r#"{"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool"}}"#,
        r#"{"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"t","input":{"path":"ok","path":"other"}}}"#,
        r#"{"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"t","input":{"$serde_json::private::RawValue":"{}"}}}"#,
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"a","request_id":"b"}}"#,
    ] {
        assert!(Record::decode(line.as_bytes()).is_err());
    }
}

/// Future requests retain their original bytes and can receive an error reply.
#[test]
fn unknown_requests_preserve_payload_and_id() {
    let bytes = b" {\"type\":\"control_request\",\"request_id\":\"x\",\"request\":{\"subtype\":\"future\",\"more\":true}}\r\n";
    let record = Record::decode(bytes).expect("future request");
    assert_eq!(record.raw, bytes);
    let ControlRequest(request) = record.message else {
        panic!("control request")
    };
    assert!(matches!(request.request, Request::Unknown(raw) if raw["more"] == true));
    assert_eq!(
        wire(InputMessage::error(request.request_id, "unsupported")),
        json!({
            "type":"control_response", "response":{"subtype":"error", "request_id":"x", "error":"unsupported"}
        })
    );
}

/// Completed captures tolerate trailing notifications but not API failures.
#[test]
fn completed_captures_report_errored_calls() {
    for text in [
        capture!("compact"),
        capture!("oneshot"),
        capture!("pending"),
    ] {
        finished(text).expect("complete capture");
    }
    let Err(RunError::ResultError { messages, .. }) = finished(capture!("failure")) else {
        panic!("API error")
    };
    assert!(matches!(messages.as_slice(), [.., Turn(turn), _]
        if turn.subtype == "success" && turn.is_error() && turn.api_error_status == Some(400)));
}
