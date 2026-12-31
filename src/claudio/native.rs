//! Native JSONL history, not `stream-json` output or input for `--resume`.
//!
//! Decode physical lines with [`Record::decode`]. Keep every branch: parallel
//! tool results can have different parents and multiple assistant records can
//! share an API message ID. Treat stored content as untrusted, private data.
//!
//! The `uuid` feature adds session paths and identity checks. Callers bound
//! and frame input, verify opened files and exclude writers. Matching stored
//! data does not establish filesystem ownership or authorize removal. The CLI
//! may clean up old sessions at startup according to `cleanupPeriodDays`.

use std::path::Path;
#[cfg(feature = "uuid")]
use std::path::PathBuf;

use serde::{Deserialize, de::Error as _};
use serde_json::Value;

use super::unique::Unique;
use crate::anthropic::{Content, Message, Role};

/// One native entry, including the exact bytes supplied by the caller.
pub struct Record<'a> {
    /// Original JSON with its line ending and any extensions.
    pub raw: &'a [u8],
    /// Shared identity and conversation links.
    pub fields: Fields,
    /// Payload selected by the native discriminator, not by nested keys.
    pub event: Event,
}

/// Top-level fields. Metadata need not have a message, ID or parent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fields {
    /// Native record type, including unknown types.
    #[serde(rename = "type")]
    pub kind: String,
    /// Session that owns the entry.
    pub session_id: Option<String>,
    /// Physical working directory reported by the writer.
    pub cwd: Option<String>,
    /// Native entry ID, distinct from the model's message ID.
    pub uuid: Option<String>,
    /// Predecessor on this branch.
    pub parent_uuid: Option<String>,
    /// Link across a compaction boundary.
    pub logical_parent_uuid: Option<String>,
    /// Originating prompt.
    pub prompt_id: Option<String>,
    /// Turn correlation when supplied separately.
    pub turn_prompt_id: Option<String>,
    /// Assistant entry responsible for this tool result.
    #[serde(rename = "sourceToolAssistantUUID")]
    pub source_tool_assistant_uuid: Option<String>,
    /// Native timestamp without conversion.
    pub timestamp: Option<String>,
    /// Whether this belongs to a sidechain.
    pub is_sidechain: Option<bool>,
    /// Sidechain writer.
    pub agent_id: Option<String>,
    /// Internal message rather than ordinary user input.
    pub is_meta: Option<bool>,
    /// Continuation summary following compaction.
    pub is_compact_summary: Option<bool>,
}

/// History-bearing payloads. Other entries still participate in parent chains.
#[non_exhaustive]
pub enum Event {
    /// A user or assistant entry, including tool calls and results.
    Message {
        /// API message ID shared by related blocks.
        id: Option<String>,
        /// Ordered content, with string shorthand normalized to a text block.
        message: Message,
        /// Native tool-specific details outside the message.
        tool_use_result: Option<Value>,
    },
    /// Compaction metadata, including preserved segments when present.
    CompactBoundary(Value),
    /// Explicit title, preferred over an automatic title.
    CustomTitle(String),
    /// Automatically generated title.
    AiTitle(String),
    /// Other records, available verbatim in [`Record::raw`].
    Other,
}

/// Failure to decode a single native record.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// An unfinished final append. Retain the bytes and retry after more input.
    #[error("missing record terminator")]
    Incomplete,
    /// Invalid JSON or native payload. Details may contain private data.
    #[error("invalid native record")]
    Invalid(#[source] serde_json::Error),
}

impl<'a> Record<'a> {
    /// Decodes one LF-terminated line. Even a complete object is provisional
    /// until LF. A syntax error before the end is not a pending append.
    pub fn decode(raw: &'a [u8]) -> Result<Self, DecodeError> {
        let terminated = raw.ends_with(b"\n");
        let value = match serde_json::from_slice::<Unique>(raw) {
            Err(e) if !terminated && e.is_eof() => return Err(DecodeError::Incomplete),
            Err(e) => return Err(DecodeError::Invalid(e)),
            Ok(_) if !terminated => return Err(DecodeError::Incomplete),
            Ok(Unique(value)) => value,
        };
        let fields = Fields::deserialize(&value).map_err(DecodeError::Invalid)?;
        let event = classify(&fields.kind, value).map_err(DecodeError::Invalid)?;
        Ok(Self { raw, fields, event })
    }
}

/// Rejects malformed known records without interpreting arbitrary metadata.
fn classify(kind: &str, mut value: Value) -> serde_json::Result<Event> {
    let invalid = || serde_json::Error::custom("invalid native entry");
    if !value.is_object()
        || kind.trim().is_empty()
        || ["cwd", "sessionId", "agentId", "isSidechain"]
            .iter()
            .any(|key| value.get(key).is_some_and(Value::is_null))
    {
        return Err(invalid());
    }
    Ok(match kind {
        "user" | "assistant" => {
            let message = Message::deserialize(&value["message"])?;
            if (kind == "user") != (message.role == Role::User) {
                return Err(invalid());
            }
            Event::Message {
                id: Option::deserialize(&value["message"]["id"])?,
                message,
                tool_use_result: value
                    .as_object_mut()
                    .and_then(|v| v.remove("toolUseResult")),
            }
        }
        "system" if value["subtype"] == "compact_boundary" => {
            if !value["compactMetadata"].is_object() {
                return Err(invalid());
            }
            Event::CompactBoundary(value["compactMetadata"].take())
        }
        "custom-title" => Event::CustomTitle(String::deserialize(&value["customTitle"])?),
        "ai-title" => Event::AiTitle(String::deserialize(&value["aiTitle"])?),
        _ => Event::Other,
    })
}

/// Recognized entries relative to the session's private sibling directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Companion<'a> {
    /// A container, not evidence that its contents belong to the session.
    Directory,
    /// JSONL sidechain with its expected `agentId`.
    Transcript(&'a str),
    /// Cached title without a session stamp.
    CustomTitle,
    /// Metadata for the corresponding agent transcript.
    AgentMetadata(&'a str),
}

impl<'a> Companion<'a> {
    /// Recognizes only observed relative names. Never resolves or follows paths.
    pub fn from_path(relative: &'a Path) -> Option<Self> {
        match relative.to_str()? {
            "subagents" | "subagents/model-calls" => Some(Self::Directory),
            "subagents/model-calls/calls.jsonl.record" => Some(Self::Transcript("model-calls")),
            "custom-title.json" => Some(Self::CustomTitle),
            path => {
                let (id, suffix) = path.strip_prefix("subagents/agent-")?.split_once('.')?;
                if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                    return None;
                }
                match suffix {
                    "jsonl" => Some(Self::Transcript(id)),
                    "meta.json" => Some(Self::AgentMetadata(id)),
                    _ => None,
                }
            }
        }
    }

    /// Correlates a sidecar with the latest explicit title or the agent's
    /// launch result in the main transcript. For agent metadata also require
    /// the matching, independently verified sidechain. Reject ambiguous links.
    pub fn matches_sidecar(self, data: &[u8], event: &Event) -> serde_json::Result<bool> {
        let (key, expected) = match (self, event) {
            (Self::CustomTitle, Event::CustomTitle(title)) => ("customTitle", title),
            (
                Self::AgentMetadata(id),
                Event::Message {
                    message,
                    tool_use_result: Some(result),
                    ..
                },
            ) if result["agentId"] == id && message.role == Role::User => {
                let [Content::ToolResult(tool)] = &message.content[..] else {
                    return Ok(false);
                };
                ("toolUseId", &tool.tool_use_id)
            }
            _ => return Ok(false),
        };
        let fields = serde_json::from_slice::<Unique>(data)?.object()?;
        if expected.is_empty() || fields.get(key).and_then(Value::as_str) != Some(expected) {
            return Ok(false);
        }
        Ok(fields.iter().all(|(name, value)| {
            !value.is_array() && !value.is_object() && self.accepts_field(name)
        }))
    }

    /// Only known sidecar layouts can be correlated with an unstamped file.
    fn accepts_field(self, name: &str) -> bool {
        match self {
            Self::CustomTitle => matches!(name, "customTitle" | "by" | "at"),
            Self::AgentMetadata(_) => matches!(
                name,
                "agentType"
                    | "description"
                    | "toolUseId"
                    | "spawnDepth"
                    | "requestShape"
                    | "requestNonInteractive"
                    | "isBuiltIn"
                    | "launchedWithDefaults"
                    | "model"
                    | "modelNotNamed"
                    | "pickedEffortModel"
                    | "finished"
            ),
            _ => false,
        }
    }
}

/// Identity evidence from the transcript, never from its filename.
#[cfg(feature = "uuid")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum Identity {
    /// A message explicitly identifies the expected session and writer.
    Match,
    /// No identifying message was present.
    Inconclusive,
    /// Conflicting, unsupported or malformed data prevents verification.
    Mismatch,
}

/// Incremental identity check for one transcript. See [`Session::verifier`].
#[cfg(feature = "uuid")]
#[must_use]
pub struct Verifier<'a> {
    /// Expected session and physical directory.
    session: &'a Session,
    /// Expected sidechain writer, if any.
    agent: Option<&'a str>,
    /// Accumulated evidence. A mismatch is permanent.
    identity: Identity,
}

#[cfg(feature = "uuid")]
impl Verifier<'_> {
    /// Decodes one physical line and updates the verdict without retaining it.
    /// Returned records are provisional until [`Self::finish`]. Any decoding
    /// error, including an unfinished append, invalidates this pass.
    pub fn push<'a>(&mut self, line: &'a [u8]) -> Result<Record<'a>, DecodeError> {
        let record = Record::decode(line).inspect_err(|_| self.identity = Identity::Mismatch)?;
        let evidence = self.session.identity(&record, self.agent);
        if self.identity != Identity::Mismatch && evidence != Identity::Inconclusive {
            self.identity = evidence;
        }
        Ok(record)
    }

    /// Returns the verdict after the caller has reached clean EOF. Discard the
    /// verifier on read or framing errors rather than accepting a prefix.
    pub fn finish(self) -> Identity {
        self.identity
    }
}

/// Exact location of one native session, not evidence that the file belongs to it.
#[cfg(feature = "uuid")]
#[derive(Clone, Debug)]
pub struct Session {
    /// Effective projects directory, including any configuration override.
    root: PathBuf,
    /// Original physical working directory as reported by the CLI.
    cwd: String,
    /// Canonical native UUID spelling.
    id: String,
}

#[cfg(feature = "uuid")]
impl Session {
    /// Takes the effective `projects` directory (e.g. under `CLAUDE_CONFIG_DIR`),
    /// not its parent. Supply absolute physical paths with no dot components.
    /// Resolve aliases at launch; the observed Linux CLI preserves the working
    /// directory's Unicode spelling. Only the exact `2.1.299` and `2.1.358`
    /// mapping is supported, not relocated sessions or older hash suffixes.
    /// Returns `None` for unsupported paths or a workspace inside the store.
    pub fn new(root: &Path, cwd: &Path, id: uuid::Uuid) -> Option<Self> {
        for path in [root, cwd] {
            if !path.is_absolute()
                || path.as_os_str().as_encoded_bytes().contains(&0)
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
            {
                return None;
            }
        }
        if root.parent().is_none() || cwd.starts_with(root) || id.is_nil() {
            return None;
        }
        let cwd = cwd.to_str()?;
        Some(Self {
            root: root.into(),
            cwd: cwd.into(),
            id: id.to_string(),
        })
    }

    /// Starts a full transcript check. Pass `None` for the main file or the
    /// ID from [`Companion::Transcript`] for a sidechain. Feed every line to
    /// [`Verifier::push`], then require [`Identity::Match`] at EOF.
    pub fn verifier<'a>(&'a self, agent: Option<&'a str>) -> Verifier<'a> {
        Verifier {
            session: self,
            agent,
            identity: Identity::Inconclusive,
        }
    }

    /// Checks one entry against the original directory, UUID and writer.
    /// A matching entry alone cannot verify a file. Use [`Self::verifier`]
    /// to check the entire transcript.
    pub fn identity(&self, record: &Record<'_>, agent: Option<&str>) -> Identity {
        let f = &record.fields;
        if f.kind == "relocated"
            || f.session_id.as_ref().is_some_and(|id| id != &self.id)
            || f.cwd.as_ref().is_some_and(|cwd| cwd != &self.cwd)
            || f.agent_id.as_deref().is_some_and(|id| agent != Some(id))
            || f.is_sidechain.is_some_and(|side| side != agent.is_some())
        {
            Identity::Mismatch
        } else if !matches!(record.event, Event::Message { .. }) {
            Identity::Inconclusive
        } else if f.session_id.is_some()
            && f.cwd.is_some()
            && f.is_sidechain.is_some()
            && f.agent_id.as_deref() == agent
            && f.uuid.as_deref().is_some_and(|id| !id.is_empty())
        {
            Identity::Match
        } else {
            Identity::Mismatch
        }
    }

    /// Expected JSONL path. Never use the lossy path alone for deletion.
    pub fn transcript(&self) -> PathBuf {
        self.companions().with_extension("jsonl")
    }

    /// Expected private sibling directory, which need not exist.
    pub fn companions(&self) -> PathBuf {
        self.root.join(project_key(&self.cwd)).join(&self.id)
    }
}

/// Matches JS replacement by UTF-16 code unit and signed `simpleHash` in
/// `2.1.299` and `2.1.358`. Never search for older alternate hash suffixes.
#[cfg(feature = "uuid")]
fn project_key(cwd: &str) -> String {
    let mut units = cwd.encode_utf16();
    let mut key: String = units
        .by_ref()
        .take(200)
        .map(|u| match char::from_u32(u.into()) {
            Some(c) if c.is_ascii_alphanumeric() => c,
            _ => '-',
        })
        .collect();
    if units.next().is_some() {
        let mut hash = cwd
            .encode_utf16()
            .fold(0_i32, |h, u| h.wrapping_mul(31).wrapping_add(u.into()))
            .unsigned_abs();
        key.push('-');
        let start = key.len();
        loop {
            key.insert(
                start,
                char::from_digit(hash % 36, 36).expect("base 36 digit"),
            );
            hash /= 36;
            if hash == 0 {
                break;
            }
        }
    }
    key
}
