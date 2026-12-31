//! Replays native history without a filesystem or a CLI process.

use std::path::Path;

#[cfg(feature = "uuid")]
use claus::claudio::native::{Identity, Session};
use claus::{
    anthropic::Content,
    claudio::native::{Companion, DecodeError, Event, Record},
};

/// One persisted session across process restarts.
const LOG: &str = include_str!("fixtures/2.1.358/native.jsonl");

/// Preserves unfamiliar data and distinguishes pending input from corruption.
#[test]
fn framing() -> Result<(), DecodeError> {
    let bytes = b" {\"type\":\"future\",\"x\":42}\r\n";
    let record = Record::decode(bytes)?;
    assert_eq!(record.raw, bytes);
    assert!(matches!(record.event, Event::Other));
    for partial in ["{\"type\":", "{\"type\":\"future\"}"] {
        assert!(matches!(
            Record::decode(partial.as_bytes()),
            Err(DecodeError::Incomplete)
        ));
    }
    for bad in [
        "{\n",
        "{!",
        "{\"type\":\"user\"}\n",
        "{\"type\":\"x\",\"cwd\":\"a\",\"cwd\":\"b\"}\n",
    ] {
        assert!(matches!(
            Record::decode(bad.as_bytes()),
            Err(DecodeError::Invalid(_))
        ));
    }
    Ok(())
}

/// Parallel calls share a model ID but their results follow separate branches.
#[test]
fn resumed_history() -> Result<(), DecodeError> {
    let mut calls = Vec::new();
    let mut results = Vec::new();
    let mut prompts = Vec::new();
    let mut compacted = false;
    let mut title = None;
    for line in LOG.split_inclusive('\n') {
        let record = Record::decode(line.as_bytes())?;
        let f = record.fields;
        match record.event {
            Event::Message { id, message, .. } => match &message.content[..] {
                [Content::ToolUse(tool)] if tool.name == "Read" => {
                    calls.push((id, f.uuid, tool.id.clone()))
                }
                [Content::ToolResult(tool)] if results.len() < 2 => {
                    assert_eq!(f.parent_uuid, f.source_tool_assistant_uuid);
                    results.push((f.parent_uuid, tool.tool_use_id.clone()));
                }
                [Content::Text { text, .. }]
                    if f.turn_prompt_id.is_some() && f.prompt_id.is_some() =>
                {
                    prompts.push(text.clone())
                }
                _ => {}
            },
            Event::CompactBoundary(metadata) => {
                assert_eq!(metadata["trigger"], "manual");
                assert!(f.logical_parent_uuid.is_some());
                compacted = true;
            }
            Event::CustomTitle(t) => title = Some(t),
            _ => {}
        }
    }
    assert!(prompts.starts_with(&["first color".into(), "pair please".into()]));
    assert_eq!(calls.len(), 2);
    assert!(calls[0].0.is_some() && calls[0].0 == calls[1].0);
    assert_ne!(calls[0].1, calls[1].1);
    assert_eq!(
        results,
        calls
            .into_iter()
            .map(|(_, parent, tool)| (parent, tool))
            .collect::<Vec<_>>()
    );
    assert!(compacted);
    assert_eq!(title.as_deref(), Some("Colors"));
    Ok(())
}

/// Sidecar names alone do not establish which session they belong to.
#[test]
fn sidecar_evidence() -> Result<(), Box<dyn std::error::Error>> {
    for (name, data) in [
        (
            "custom-title.json",
            &include_bytes!("fixtures/2.1.358/custom-title.json")[..],
        ),
        (
            "subagents/agent-a85da82d4cf6c773a.meta.json",
            &include_bytes!("fixtures/2.1.358/agent-a85da82d4cf6c773a.meta.json")[..],
        ),
    ] {
        let sidecar = Companion::from_path(Path::new(name)).expect("native sidecar");
        let mut matches = 0;
        for line in LOG.split_inclusive('\n') {
            let event = Record::decode(line.as_bytes())?.event;
            if sidecar.matches_sidecar(data, &event)? {
                matches += 1;
                assert!(!sidecar.matches_sidecar(br#"{"customTitle":"Other"}"#, &event)?);
            }
        }
        assert_eq!(matches, 1);
    }
    for unknown in [
        "notes.txt",
        "../custom-title.json",
        "subagents/agent-../x.jsonl",
    ] {
        assert_eq!(Companion::from_path(Path::new(unknown)), None);
    }
    Ok(())
}

/// Original session UUID shared by the main log and both sidechains.
#[cfg(feature = "uuid")]
const ID: &str = "c49168be-5fba-494a-9e5e-9d03a0dd9eb6";

/// Matches the exact components observed in both CLI versions.
#[cfg(feature = "uuid")]
#[test]
fn project_keys() {
    let root = Path::new("/store");
    let id = ID.parse().expect("UUID");
    for (cwd, key) in [
        (
            format!("/tmp/{}", "a".repeat(203)),
            format!("-tmp-{}-jtr8li", "a".repeat(195)),
        ),
        ("/tmp/A_-.\u{1f345}e\u{301}".into(), "-tmp-A-----e-".into()),
    ] {
        let session = Session::new(root, Path::new(&cwd), id).expect("physical path");
        assert_eq!(session.companions(), root.join(key).join(ID));
    }
    for cwd in ["relative", "/tmp/../foo", "/store/work"] {
        assert!(Session::new(root, Path::new(cwd), id).is_none());
    }
}

/// Requires message evidence and rejects conflicting stamps even after a match.
#[cfg(feature = "uuid")]
#[test]
fn identity() -> Result<(), DecodeError> {
    let session = |cwd: &str| {
        Session::new(
            Path::new("/store"),
            Path::new(cwd),
            ID.parse().expect("UUID"),
        )
        .expect("session")
    };
    let target = session("/tmp/project");
    let collision = session("/tmp-project");
    assert_eq!(target.transcript(), collision.transcript());
    let verify = |session: &Session, log: &str, agent| -> Result<Identity, DecodeError> {
        let mut verifier = session.verifier(agent);
        for line in log.split_inclusive('\n') {
            verifier.push(line.as_bytes())?;
        }
        Ok(verifier.finish())
    };
    assert_eq!(verify(&target, LOG, None)?, Identity::Match);
    assert_eq!(verify(&target, "", None)?, Identity::Inconclusive);
    assert_eq!(
        verify(&target, "{\"type\":\"mode\"}\n", None)?,
        Identity::Inconclusive
    );
    assert_eq!(verify(&collision, LOG, None)?, Identity::Mismatch);
    let mixed = format!("{LOG}{{\"type\":\"other\",\"sessionId\":\"different\"}}\n{LOG}");
    assert_eq!(verify(&target, &mixed, None)?, Identity::Mismatch);
    for bad in ["{\n", "{"] {
        let mut verifier = target.verifier(None);
        for line in LOG.split_inclusive('\n') {
            verifier.push(line.as_bytes())?;
        }
        assert!(verifier.push(bad.as_bytes()).is_err());
        assert_eq!(verifier.finish(), Identity::Mismatch);
    }
    for (name, log) in [
        (
            "subagents/agent-a85da82d4cf6c773a.jsonl",
            include_str!("fixtures/2.1.358/agent-a85da82d4cf6c773a.jsonl"),
        ),
        (
            "subagents/model-calls/calls.jsonl.record",
            include_str!("fixtures/2.1.358/calls.jsonl.record"),
        ),
    ] {
        let Some(Companion::Transcript(agent)) = Companion::from_path(Path::new(name)) else {
            panic!("expected a transcript");
        };
        assert_eq!(verify(&target, log, Some(agent))?, Identity::Match);
        assert_eq!(verify(&target, log, None)?, Identity::Mismatch);
        assert_eq!(verify(&target, log, Some("wrong"))?, Identity::Mismatch);
    }
    Ok(())
}
