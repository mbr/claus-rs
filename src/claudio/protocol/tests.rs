//! Offline checks for individual records and completed CLI invocations.

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Output};

use serde_json::{Value, json};

use super::{InputMessage, InvalidRecord, OutputMessage, RunError, parse_line, parse_output};
use crate::{
    anthropic::{Content, StreamEvent},
    claudio::{
        control::{Decision, HostRequest},
        system::{Plugin, SystemMessage},
    },
};

/// Constructs captured CLI output from newline-delimited messages.
fn output(messages: &[Value]) -> Output {
    let mut stdout = Vec::new();
    for message in messages {
        serde_json::to_writer(&mut stdout, message).expect("serialize fixture");
        stdout.extend_from_slice(b"\r\n");
    }
    Output {
        status: ExitStatus::default(),
        stdout,
        stderr: Vec::new(),
    }
}

/// Builds a successful result for a single turn.
fn result() -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false,
        "session_id": "session", "uuid": "result", "duration_ms": 42,
        "usage": {}, "result": "hello"
    })
}

/// Checks initialization with both plugin names and plugin metadata.
#[test]
fn parse_system_init() {
    let json = r#"{
            "type": "system",
            "subtype": "init",
            "cwd": "/home/user/project",
            "session_id": "6484002d-24fe-4f95-ad4b-6bf7130f1fcb",
            "tools": ["Bash", "Read", "Write"],
            "mcp_servers": [],
            "model": "claude-opus-4-5-20251101",
            "permissionMode": "default",
            "slash_commands": ["commit"],
            "apiKeySource": "none",
            "claude_code_version": "2.1.17",
            "output_style": "default",
            "agents": [],
            "skills": [],
            "plugins": ["legacy", {"name": "review", "path": "/plugins/review"}],
            "uuid": "f34a0e91-06ae-426c-9e5c-317a7572ff29"
        }"#;

    let msg: OutputMessage = serde_json::from_str(json).expect("parse");
    match msg {
        OutputMessage::System(SystemMessage::Init(sys)) => {
            assert_eq!(sys.cwd, "/home/user/project");
            assert_eq!(sys.tools, vec!["Bash", "Read", "Write"]);
            assert_eq!(sys.model, "claude-opus-4-5-20251101");
            assert_eq!(sys.permission_mode, "default");
            assert!(
                sys.plugins
                    .iter()
                    .map(Plugin::name)
                    .eq(["legacy", "review"])
            );
        }
        _ => panic!("expected System variant"),
    }
}

/// Extracts usage statistics from the turn result.
#[test]
fn parse_result_success() {
    let json = r#"{
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "duration_ms": 2633,
            "duration_api_ms": 2600,
            "num_turns": 1,
            "result": "hello",
            "session_id": "6484002d-24fe-4f95-ad4b-6bf7130f1fcb",
            "total_cost_usd": 0.12779625,
            "usage": {
                "input_tokens": 3,
                "cache_creation_input_tokens": 20429,
                "cache_read_input_tokens": 0,
                "output_tokens": 4,
                "server_tool_use": {"web_search_requests": 0, "web_fetch_requests": 0},
                "service_tier": "standard",
                "cache_creation": {
                    "ephemeral_1h_input_tokens": 0,
                    "ephemeral_5m_input_tokens": 20429
                }
            },
            "modelUsage": {},
            "permission_denials": [],
            "uuid": "4e5d6b84-6129-47b3-bba6-fdb375aa7b3d"
        }"#;

    let msg: OutputMessage = serde_json::from_str(json).expect("parse");
    match msg {
        OutputMessage::Result(res) => {
            assert_eq!(res.subtype, "success");
            assert!(!res.is_error());
            assert_eq!(res.duration_ms, 2633);
            assert_eq!(res.result, Some("hello".to_string()));
            let usage = res.usage.expect("reported usage");
            assert_eq!(usage.input_tokens, 3);
            assert_eq!(usage.cache_creation_input_tokens, 20429);
        }
        _ => panic!("expected Result variant"),
    }
}

/// Unavailable accounting details must not invalidate a completed turn.
#[test]
fn accepts_nullable_usage_details() {
    let mut turn = result();
    turn["usage"] = json!({
        "input_tokens": 9, "output_tokens": 3,
        "cache_creation_input_tokens": null, "cache_read_input_tokens": null,
        "server_tool_use": null, "service_tier": null, "cache_creation": null,
    });
    parse_output(&output(&[turn])).expect("completed turn");
}

/// Retains the assistant error category separately from message content.
#[test]
fn parse_assistant_error() {
    let json = r#"{
            "type": "assistant",
            "error": "authentication_failed",
            "message": {
                "model": "claude-opus-4-5-20251101",
                "id": "msg_016erzjGS5oTB6Q8uohJEpAs",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Authentication failed"}],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {
                    "input_tokens": 3,
                    "output_tokens": 1
                }
            },
            "parent_tool_use_id": null,
            "session_id": "6484002d-24fe-4f95-ad4b-6bf7130f1fcb",
            "uuid": "9e40ea6e-9f3e-43e1-a6c0-59e9de6c347f"
        }"#;

    let msg: OutputMessage = serde_json::from_str(json).expect("parse");
    match msg {
        OutputMessage::Assistant(asst) => {
            assert_eq!(asst.error.as_deref(), Some("authentication_failed"));
            assert_eq!(asst.message.content.len(), 1);
            assert!(asst.envelope.parent_tool_use_id.is_none());
        }
        _ => panic!("expected Assistant variant"),
    }
}

/// Writes a top-level user message without logging its text.
#[test]
fn serialize_input_text() {
    let input = InputMessage::text("hello world");
    let json = serde_json::to_value(&input).expect("serialize");

    assert!(!format!("{input:?}").contains("hello world"));
    assert_eq!(json.get("parent_tool_use_id"), Some(&Value::Null));
    assert_eq!(json["type"], "user");
    assert_eq!(json["message"]["role"], "user");
    assert_eq!(json["message"]["content"][0]["type"], "text");
    assert_eq!(json["message"]["content"][0]["text"], "hello world");
}

/// Both serialization paths validate IDs while preserving opaque values.
#[test]
fn control_ids_are_supplied_by_the_host() {
    for input in [
        InputMessage::request("", HostRequest::Interrupt),
        InputMessage::decision(
            " ",
            Decision::Deny {
                message: "no".into(),
            },
        ),
        InputMessage::error("\n", "unsupported"),
        InputMessage::cancel(""),
    ] {
        assert!(serde_json::to_string(&input).is_err());
        assert!(input.encode().is_err());
    }
    let id = "claus:42";
    let input = InputMessage::error(id, "first line\nsecond line");
    let line = input.encode().expect("valid ID");
    assert_eq!(line.lines().count(), 1);
    let OutputMessage::ControlResponse(reply) = serde_json::from_str(&line).expect("echo") else {
        panic!("expected a protocol error reply");
    };
    assert_eq!(reply.request_id(), id);
}

/// Preserves auxiliary messages before, between and after typed messages.
#[test]
fn parse_turn_with_notifications() {
    let status = json!({"type":"system", "subtype":"status", "status":"compacting"});
    let limit = json!({"type":"rate_limit_event", "rate_limit_info":{"status":"allowed"}});
    let suggestion = json!({"type":"prompt_suggestion", "suggestion":"Continue"});
    let captured = output(&[
        status.clone(),
        json!({
            "type": "stream_event", "session_id": "session", "uuid": "start",
            "event": {"type": "message_stop"}
        }),
        json!({
            "type": "assistant", "session_id": "session", "uuid": "assistant",
            "message": {
                "type": "message", "role": "assistant", "id": "msg_1", "model": "opus",
                "content": [{
                    "type": "tool_use", "id": "toolu_1", "name": "Read",
                    "input": {"file_path": "/tmp/hello.txt"}, "caller": {"type": "direct"}
                }],
                "stop_reason": null, "stop_sequence": null, "stop_details": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}
            }
        }),
        limit.clone(),
        json!({
            "type": "user", "session_id": "session", "uuid": "user",
            "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu_1", "content": "hello"
            }]},
            "tool_use_result": {"type": "text", "file": {"filePath": "/tmp/hello.txt"}}
        }),
        result(),
        suggestion.clone(),
    ]);
    let messages = parse_output(&captured).expect("complete turn");
    let [
        OutputMessage::System(SystemMessage::Status(first)),
        OutputMessage::StreamEvent(event),
        OutputMessage::Assistant(assistant),
        OutputMessage::RateLimit(middle),
        OutputMessage::User(user),
        OutputMessage::Result(_),
        OutputMessage::Unknown(last),
    ] = messages.as_slice()
    else {
        panic!("unexpected message sequence");
    };
    assert_eq!(first.status.as_deref(), Some("compacting"));
    assert_eq!(middle.rate_limit_info.status, "allowed");
    assert_eq!(last, &suggestion);
    assert!(matches!(event.event, StreamEvent::MessageStop));
    assert!(matches!(
        assistant.message.content.as_slice(),
        [Content::ToolUse(_)]
    ));
    assert!(matches!(
        user.message.content.as_slice(),
        [Content::ToolResult(_)]
    ));
    assert!(user.tool_use_result.is_some());
}

/// Neither a later notification nor a successful turn erases a failure.
#[test]
fn detects_both_kinds_of_result_error() {
    let mut limit = result();
    limit
        .as_object_mut()
        .expect("result object")
        .remove("result");
    limit["subtype"] = json!("error_max_turns");
    limit["errors"] = json!(["turn limit exceeded"]);
    let error = parse_output(&output(&[limit, result()])).expect_err("failed first turn");
    assert!(!error.to_string().contains("turn limit exceeded"));
    assert!(matches!(error, RunError::ResultError { .. }));

    let mut api = result();
    api["is_error"] = json!(true);
    api["result"] = json!("authentication failed");
    let captured = output(&[api, json!({"type":"system", "subtype":"hook_response"})]);
    let error = parse_output(&captured).expect_err("API failure");
    assert!(!error.to_string().contains("authentication failed"));
    assert!(!format!("{error:?}").contains("authentication failed"));
    let RunError::ResultError { messages, .. } = error else {
        panic!("expected failed result")
    };
    assert_eq!(messages.len(), 2);
}

/// Distinguishes process failures from errors reported on stdout.
#[cfg(unix)]
#[test]
fn nonzero_exit_with_and_without_result_error() {
    let mut failed = output(&[]);
    failed.status = ExitStatus::from_raw(1 << 8);
    failed.stderr = b"bad option".to_vec();
    let Err(RunError::ProcessFailed { stderr, .. }) = parse_output(&failed) else {
        panic!("expected a process failure");
    };
    assert_eq!(stderr, "bad option");
    let mut api = result();
    api["is_error"] = json!(true);
    failed.stdout = output(&[api]).stdout;
    assert!(matches!(
        parse_output(&failed),
        Err(RunError::ResultError { .. })
    ));
}

/// Does not mistake corrupt known messages or incomplete turns for success.
#[test]
fn rejects_invalid_and_incomplete_output() {
    let ambiguous = r#"{"type":"result","subtype":"success","is_error":true,"is_error":false,
            "duration_ms":1,"usage":{},"session_id":"session","uuid":"event"}"#;
    assert!(parse_line(ambiguous).expect("nonempty line").is_err());
    assert!(parse_line(" \r").is_none());
    assert!(matches!(
        parse_output(&output(&[])),
        Err(RunError::NoMessages)
    ));
    let notification = json!({"type":"system", "subtype":"future"});
    assert!(matches!(
        parse_output(&output(&[notification])),
        Err(RunError::MissingResult { .. })
    ));
    for invalid in [
        json!({}),
        json!({"type":42}),
        json!({"type":"system"}),
        json!({"type":"system", "subtype":"init"}),
        json!({"type":"assistant"}),
        json!({"type":"result", "is_error":true}),
    ] {
        assert!(matches!(
            parse_output(&output(&[invalid, result()])),
            Err(RunError::Parse(InvalidRecord { line: 1, .. }))
        ));
    }
}
