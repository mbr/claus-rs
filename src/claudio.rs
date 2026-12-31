//! Builds `claude` commands and parses their output.
//!
//! [`CliBuilder`] builds an unspawned [`Command`]. The [`protocol`] module
//! handles newline-delimited JSON. Serialize [`protocol::InputMessage`] for
//! stdin and deserialize [`protocol::OutputMessage`] from stdout. The caller
//! owns the pipes, request IDs, correlation and permission policy.
//!
//! # Workspace trust
//!
//! Print mode skips the workspace trust dialog. Project hooks and MCP servers
//! can run before the first tool approval. Start in a trusted directory, check
//! wrappers for injected plugins, and restrict discovery before spawning:
//!
//! - [`CliBuilder::setting_sources`] selects which settings files to load.
//! - [`CliBuilder::strict_mcp_config`] limits MCP to explicit servers.
//! - [`CliBuilder::safe_mode`] disables installed plugins and hooks.
//!
//! These options are not a sandbox. Managed policy can still apply. Neither
//! preset uses `--bare`, which changes both discovery and authentication.

pub mod control;
pub mod native;
pub mod protocol;
pub mod system;
mod unique;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
};

use sec::Secret;

/// Joins an iterator of string-like items with commas.
fn join_args<I, T>(args: I) -> String
where
    I: IntoIterator<Item = T>,
    T: AsRef<str>,
{
    args.into_iter()
        .map(|s| s.as_ref().to_owned())
        .collect::<Vec<_>>()
        .join(",")
}

/// Permission mode for tool execution.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PermissionMode {
    /// Leaves the choice of mode to the CLI and its settings.
    #[default]
    Default,
    /// Automatically approves file edits and common filesystem commands.
    AcceptEdits,
    /// Uses the CLI's classifier to review actions that would prompt.
    Auto,
    /// Bypasses permission checks. Use only in an isolated environment.
    BypassPermissions,
    /// Denies actions that would require a permission prompt.
    DontAsk,
    /// Requests standard prompts with `manual`, reported as `default` on the wire.
    Manual,
    /// Explores and plans changes before implementation.
    Plan,
}

impl PermissionMode {
    /// Returns the launch argument, omitting the mode to inherit CLI settings.
    fn cli_name(&self) -> Option<&str> {
        match self {
            Self::Default => None,
            Self::Manual => Some("manual"),
            _ => Some(self.control_name()),
        }
    }

    /// Returns the mode name used by the control protocol, not the CLI parser.
    pub(crate) fn control_name(&self) -> &str {
        match self {
            PermissionMode::Default | PermissionMode::Manual => "default",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Auto => "auto",
            PermissionMode::BypassPermissions => "bypassPermissions",
            PermissionMode::DontAsk => "dontAsk",
            PermissionMode::Plan => "plan",
        }
    }
}

/// Output format for the CLI.
///
/// Only applies when using [`CliBuilder::print`] mode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputFormat {
    /// Plain text response.
    #[default]
    Text,
    /// Single JSON result when verbose output is disabled.
    Json,
    /// Newline-delimited JSON stream.
    ///
    /// Enable [`CliBuilder::verbose`] and pass each line to
    /// [`protocol::parse_line`] or all output to [`protocol::parse_output`].
    StreamJson,
}

impl OutputFormat {
    /// Returns the CLI argument value.
    fn as_str(self) -> &'static str {
        match self {
            OutputFormat::Text => "text",
            OutputFormat::Json => "json",
            OutputFormat::StreamJson => "stream-json",
        }
    }
}

/// Input format for the CLI.
///
/// Only applies when using [`CliBuilder::print`] mode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InputFormat {
    /// Plain text input via a positional argument or stdin.
    #[default]
    Text,
    /// Newline-delimited JSON stream on stdin.
    ///
    /// Pair with [`OutputFormat::StreamJson`] and write one serialized
    /// [`protocol::InputMessage`] per line.
    StreamJson,
}

impl InputFormat {
    /// Returns the CLI argument value.
    fn as_str(self) -> &'static str {
        match self {
            InputFormat::Text => "text",
            InputFormat::StreamJson => "stream-json",
        }
    }
}

/// MCP server definition.
#[derive(Clone, Debug)]
pub enum McpServer {
    /// Stdio-based MCP server (spawns a subprocess).
    Stdio(StdioMcpServer),
    /// HTTP-based MCP server.
    Http(HttpMcpServer),
}

impl McpServer {
    /// Returns the server name.
    pub fn name(&self) -> &str {
        match self {
            McpServer::Stdio(s) => &s.name,
            McpServer::Http(h) => &h.name,
        }
    }

    /// Returns the server definition as a JSON value for `--mcp-config`.
    fn to_value(&self) -> serde_json::Value {
        match self {
            McpServer::Stdio(s) => s.to_value(),
            McpServer::Http(h) => h.to_value(),
        }
    }
}

impl From<StdioMcpServer> for McpServer {
    fn from(server: StdioMcpServer) -> Self {
        McpServer::Stdio(server)
    }
}

impl From<HttpMcpServer> for McpServer {
    fn from(server: HttpMcpServer) -> Self {
        McpServer::Http(server)
    }
}

/// Stdio-based MCP server configuration.
#[derive(Clone, Debug)]
pub struct StdioMcpServer {
    /// Server name (key in `mcpServers` object).
    name: String,
    /// Command to execute.
    command: Secret<String>,
    /// Command arguments.
    args: Secret<Vec<String>>,
    /// Environment variables.
    env: Secret<HashMap<String, String>>,
}

impl StdioMcpServer {
    /// Creates a new stdio MCP server with the given name and command.
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: Secret::new(command.into()),
            args: Secret::default(),
            env: Secret::default(),
        }
    }

    /// Sets all command arguments.
    pub fn args<I, T>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<String>,
    {
        self.args = Secret::new(args.into_iter().map(Into::into).collect());
        self
    }

    /// Adds a single command argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.as_mut().reveal_into().push(arg.into());
        self
    }

    /// Adds an environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env
            .as_mut()
            .reveal_into()
            .insert(key.into(), value.into());
        self
    }

    /// Returns the server definition as a JSON value.
    fn to_value(&self) -> serde_json::Value {
        let mut obj = serde_json::json!({
            "command": self.command.reveal()
        });
        if !self.args.reveal().is_empty() {
            obj["args"] = serde_json::json!(self.args.reveal());
        }
        if !self.env.reveal().is_empty() {
            obj["env"] = serde_json::json!(self.env.reveal());
        }
        obj
    }
}

/// HTTP-based MCP server configuration.
#[derive(Clone, Debug)]
pub struct HttpMcpServer {
    /// Server name (key in `mcpServers` object).
    name: String,
    /// Server URL.
    url: Secret<String>,
    /// HTTP headers.
    headers: Secret<HashMap<String, String>>,
}

impl HttpMcpServer {
    /// Creates a new HTTP MCP server with the given name and URL.
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            url: Secret::new(url.into()),
            headers: Secret::default(),
        }
    }

    /// Adds an HTTP header.
    pub fn header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .as_mut()
            .reveal_into()
            .insert(key.into(), value.into());
        self
    }

    /// Returns the server definition as a JSON value.
    fn to_value(&self) -> serde_json::Value {
        let mut obj = serde_json::json!({
            "type": "http",
            "url": self.url.reveal()
        });
        if !self.headers.reveal().is_empty() {
            obj["headers"] = serde_json::json!(self.headers.reveal());
        }
        obj
    }
}

/// Settings files selectable with [`CliBuilder::setting_sources`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingSource {
    /// User-wide settings.
    User,
    /// Shared project settings.
    Project,
    /// Local overrides in the project directory.
    Local,
}

impl SettingSource {
    /// Returns the source name accepted by `--setting-sources`.
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

/// Incompatible launch options detected by [`CliBuilder::try_build`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum CliBuildError {
    /// A non-interactive option was requested outside print mode.
    #[error("{0} requires --print")]
    RequiresPrint(&'static str),
    /// The requested feature needs a stream of input records.
    #[error("{0} requires --input-format stream-json")]
    RequiresStreamInput(&'static str),
    /// The requested feature needs a stream of output records.
    #[error("{0} requires --output-format stream-json")]
    RequiresStreamOutput(&'static str),
    /// Streaming output needs verbose records.
    #[error("--output-format stream-json requires --verbose")]
    RequiresVerbose,
    /// A positional prompt would mix text and streamed input.
    #[error("send prompts on stdin when using --input-format stream-json")]
    PositionalPrompt,
    /// A new session and an existing conversation were both requested.
    #[cfg(feature = "uuid")]
    #[error("--session-id and --resume are mutually exclusive")]
    ConflictingSessionOptions,
}

/// Builder for constructing a `claude` CLI command.
#[derive(Clone, Debug, Default)]
pub struct CliBuilder {
    /// Executable to use instead of resolving `claude` on `PATH`.
    executable: Option<PathBuf>,
    /// Explicit setting sources, comma-separated.
    setting_sources: Option<String>,
    /// Whether to disable customizations such as installed plugins.
    safe_mode: bool,
    /// Session ID of a previous session to resume.
    #[cfg(feature = "uuid")]
    resume: Option<uuid::Uuid>,
    /// Session ID for a new conversation.
    #[cfg(feature = "uuid")]
    session_id: Option<uuid::Uuid>,
    /// MCP servers to configure.
    mcp_servers: Vec<McpServer>,
    /// Whether to ignore MCP servers from other sources.
    strict_mcp_config: bool,
    /// Permission mode for tool execution.
    permission_mode: PermissionMode,
    /// Permission prompt destination (`stdio` or an MCP tool name).
    permission_prompt_tool: Option<String>,
    /// Output format.
    output_format: OutputFormat,
    /// Input format.
    input_format: InputFormat,
    /// Whether to enable verbose output.
    verbose: bool,
    /// Initial prompt (for non-interactive mode).
    prompt: Option<Secret<String>>,
    /// System prompt (replaces default).
    system_prompt: Option<Secret<String>>,
    /// System prompt to append to default.
    append_system_prompt: Option<Secret<String>>,
    /// Model to use.
    model: Option<String>,
    /// Fallback model when primary is overloaded.
    fallback_model: Option<String>,
    /// Maximum agentic turns.
    max_turns: Option<u32>,
    /// Maximum budget in USD.
    max_budget_usd: Option<f64>,
    /// Permission rules for automatic approval, comma-separated.
    allowed_tools: Option<String>,
    /// Available built-in tools, comma-separated.
    tools: Option<String>,
    /// Additional directories to allow tool access.
    add_dirs: Vec<PathBuf>,
    /// Print mode (non-interactive).
    print: bool,
    /// Include partial message chunks in streaming output.
    include_partial_messages: bool,
    /// Echo user input records on stdout.
    replay_user_messages: bool,
    /// Disable session persistence (ephemeral session).
    no_session_persistence: bool,
    /// Working directory for the process.
    current_dir: Option<PathBuf>,
}

impl CliBuilder {
    /// Creates a new builder with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the CLI executable. Use an absolute path to pin an installation.
    pub fn executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = Some(path.into());
        self
    }

    /// Resumes a saved conversation with `--resume` in its working directory.
    ///
    /// This loads native session history, not a replay of the last prompt.
    /// Do not also request a new ID with [`Self::session_id`].
    #[cfg(feature = "uuid")]
    pub fn resume(mut self, session_id: impl Into<uuid::Uuid>) -> Self {
        self.resume = Some(session_id.into());
        self
    }

    /// Creates a builder configured for non-interactive use.
    ///
    /// Requests a single turn with [`OutputFormat::StreamJson`] and no session
    /// persistence. Disables built-in tools, requests strict MCP configuration
    /// and denies permission prompts. Supply a [`prompt`](Self::prompt) or
    /// write to stdin.
    ///
    /// This is not a sandbox. Print mode skips the workspace trust dialog;
    /// run only in trusted directories.
    pub fn headless() -> Self {
        Self {
            permission_mode: PermissionMode::DontAsk,
            print: true,
            output_format: OutputFormat::StreamJson,
            verbose: true,
            strict_mcp_config: true,
            max_turns: Some(1),
            no_session_persistence: true,
            tools: Some(String::new()),
            ..Self::default()
        }
    }

    /// Configures bidirectional `stream-json` for a persistent agent process.
    ///
    /// Pipe stdin and stdout on the returned [`Command`]. Keep stdin open across
    /// turns, flush each newline-delimited record and service permission requests
    /// while reading stdout. The CLI can block waiting for the host's decision.
    /// Routing prompts does not override the CLI's permission mode or tool rules.
    ///
    /// This keeps the native system prompt, tools and session persistence. The
    /// CLI inherits its permission mode from settings unless overridden with
    /// [`Self::permission_mode`]. Print mode skips the workspace trust dialog;
    /// restrict discovery before spawning.
    pub fn streaming() -> Self {
        Self::new()
            .print(true)
            .input_format(InputFormat::StreamJson)
            .output_format(OutputFormat::StreamJson)
            .verbose(true)
            .include_partial_messages(true)
            .replay_user_messages(true)
            .permission_prompt_stdio(true)
    }

    /// Assigns `--session-id` to a new conversation.
    ///
    /// The CLI fails if this ID already exists. Use [`Self::resume`] instead
    /// to continue a saved conversation.
    #[cfg(feature = "uuid")]
    pub fn session_id(mut self, id: impl Into<uuid::Uuid>) -> Self {
        self.session_id = Some(id.into());
        self
    }

    /// Limits `--setting-sources` to the selected settings files.
    ///
    /// Pass `[]` for an explicit empty list or `[SettingSource::User]` to omit
    /// project and local settings. This does not disable managed policy or MCP.
    pub fn setting_sources(mut self, sources: impl IntoIterator<Item = SettingSource>) -> Self {
        self.setting_sources = Some(join_args(sources.into_iter().map(SettingSource::as_str)));
        self
    }

    /// Requests `--safe-mode` to disable customizations, including installed
    /// plugins, hooks and MCP servers. Built-in tools and plugins remain available.
    pub fn safe_mode(mut self, enabled: bool) -> Self {
        self.safe_mode = enabled;
        self
    }

    /// Adds an MCP server to the configuration.
    pub fn mcp_server(mut self, server: impl Into<McpServer>) -> Self {
        self.mcp_servers.push(server.into());
        self
    }

    /// Sets whether to ignore MCP servers from other sources.
    pub fn strict_mcp_config(mut self, strict: bool) -> Self {
        self.strict_mcp_config = strict;
        self
    }

    /// Sets the permission mode for tool execution.
    pub fn permission_mode(mut self, mode: PermissionMode) -> Self {
        self.permission_mode = mode;
        self
    }

    /// Routes print-mode permission prompts to `mcp__<server>__<tool>` or `stdio`.
    ///
    /// This replaces any previous route. [`PermissionMode::DontAsk`] denies
    /// requests that would prompt, regardless of the destination.
    pub fn permission_prompt_tool(mut self, tool_name: impl Into<String>) -> Self {
        self.permission_prompt_tool = Some(tool_name.into());
        self
    }

    /// Routes permission prompts to the host or clears the configured route.
    ///
    /// `--permission-prompt-tool stdio` requires bidirectional `stream-json`.
    /// The host must respond to `can_use_tool` requests on stdin. The CLI can
    /// still allow or deny actions without prompting.
    pub fn permission_prompt_stdio(mut self, enabled: bool) -> Self {
        self.permission_prompt_tool = enabled.then(|| "stdio".to_owned());
        self
    }

    /// Sets the output format.
    pub fn output_format(mut self, format: OutputFormat) -> Self {
        self.output_format = format;
        self
    }

    /// Sets the input format.
    pub fn input_format(mut self, format: InputFormat) -> Self {
        self.input_format = format;
        self
    }

    /// Enables or disables verbose output.
    pub fn verbose(mut self, enabled: bool) -> Self {
        self.verbose = enabled;
        self
    }

    /// Sets the initial prompt for non-interactive mode.
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(Secret::new(prompt.into()));
        self
    }

    /// Sets the system prompt (replaces default).
    pub fn system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(Secret::new(prompt.into()));
        self
    }

    /// Appends to the default system prompt.
    pub fn append_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.append_system_prompt = Some(Secret::new(prompt.into()));
        self
    }

    /// Sets the model to use.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Sets a fallback model if the primary is overloaded or unavailable.
    pub fn fallback_model(mut self, model: impl Into<String>) -> Self {
        self.fallback_model = Some(model.into());
        self
    }

    /// Limits agentic turns in [`print`](Self::print) mode.
    pub fn max_turns(mut self, turns: u32) -> Self {
        self.max_turns = Some(turns);
        self
    }

    /// Sets the maximum budget in USD.
    ///
    /// Only works with [`print`](Self::print) mode.
    pub fn max_budget_usd(mut self, amount: f64) -> Self {
        self.max_budget_usd = Some(amount);
        self
    }

    /// Sets tools to approve without prompting, e.g. `Some(["Bash(git *)"])`.
    ///
    /// This does not restrict available tools. Use [`tools`](Self::tools) to
    /// limit built-in tools.
    pub fn allowed_tools<I, T>(mut self, tools: Option<I>) -> Self
    where
        I: IntoIterator<Item = T>,
        T: AsRef<str>,
    {
        self.allowed_tools = tools.map(join_args);
        self
    }

    /// Sets the available built-in tools.
    ///
    /// An empty list disables built-in tools. `None` restores the CLI defaults.
    /// This does not restrict MCP tools.
    pub fn tools<I, T>(mut self, tools: Option<I>) -> Self
    where
        I: IntoIterator<Item = T>,
        T: AsRef<str>,
    {
        self.tools = tools.map(join_args);
        self
    }

    /// Adds a directory for tool access.
    pub fn add_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.add_dirs.push(dir.into());
        self
    }

    /// Sets the working directory for the process.
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Enables non-interactive print mode, skipping the workspace trust dialog.
    pub fn print(mut self, enabled: bool) -> Self {
        self.print = enabled;
        self
    }

    /// Includes partial message chunks in streaming output.
    ///
    /// Only works with [`print`](Self::print) and [`OutputFormat::StreamJson`].
    pub fn include_partial_messages(mut self, enabled: bool) -> Self {
        self.include_partial_messages = enabled;
        self
    }

    /// Echoes streamed user input on stdout for acknowledgment, not completion.
    ///
    /// Requires `stream-json` in both directions.
    pub fn replay_user_messages(mut self, enabled: bool) -> Self {
        self.replay_user_messages = enabled;
        self
    }

    /// Disables session persistence (ephemeral session).
    ///
    /// Sessions will not be saved to disk and cannot be resumed.
    /// Only works with [`print`](Self::print) mode.
    pub fn no_session_persistence(mut self, enabled: bool) -> Self {
        self.no_session_persistence = enabled;
        self
    }

    /// Checks option combinations and builds an unspawned command.
    ///
    /// Streaming output requires verbose print mode. Streaming input also
    /// requires streaming output and takes prompts only on stdin. User replay
    /// and the stdio permission bridge require both streams. With `uuid`,
    /// `--session-id` and `--resume` are mutually exclusive.
    ///
    /// This does not probe the executable, settings or session files. See
    /// [`Self::build`] for the visibility of command arguments.
    pub fn try_build(&self) -> Result<Command, CliBuildError> {
        #[cfg(feature = "uuid")]
        if self.session_id.is_some() && self.resume.is_some() {
            return Err(CliBuildError::ConflictingSessionOptions);
        }

        let stream_input = self.input_format == InputFormat::StreamJson;
        let stream_output = self.output_format == OutputFormat::StreamJson;
        if !self.print {
            for (enabled, flag) in [
                (stream_input, "--input-format"),
                (self.output_format != OutputFormat::Text, "--output-format"),
                (self.include_partial_messages, "--include-partial-messages"),
                (self.replay_user_messages, "--replay-user-messages"),
                (
                    self.permission_prompt_tool.is_some(),
                    "--permission-prompt-tool",
                ),
                (self.max_turns.is_some(), "--max-turns"),
                (self.max_budget_usd.is_some(), "--max-budget-usd"),
                (self.no_session_persistence, "--no-session-persistence"),
            ] {
                if enabled {
                    return Err(CliBuildError::RequiresPrint(flag));
                }
            }
        }
        if stream_input && self.prompt.is_some() {
            return Err(CliBuildError::PositionalPrompt);
        }
        if !stream_input && self.replay_user_messages {
            return Err(CliBuildError::RequiresStreamInput("--replay-user-messages"));
        }
        if !stream_input && self.permission_prompt_tool.as_deref() == Some("stdio") {
            return Err(CliBuildError::RequiresStreamInput(
                "--permission-prompt-tool stdio",
            ));
        }
        if !stream_output && stream_input {
            return Err(CliBuildError::RequiresStreamOutput(
                "--input-format stream-json",
            ));
        }
        if !stream_output && self.include_partial_messages {
            return Err(CliBuildError::RequiresStreamOutput(
                "--include-partial-messages",
            ));
        }
        if stream_output && !self.verbose {
            return Err(CliBuildError::RequiresVerbose);
        }
        Ok(self.build())
    }

    /// Builds an unspawned command without checking option combinations.
    ///
    /// Prefer [`Self::try_build`] to catch conflicts before starting the CLI.
    /// Prompts and MCP configuration, including credentials, appear in the
    /// returned [`Command`]'s arguments. They may be visible in process listings
    /// and debug output. Prefer stdin for sensitive prompts.
    pub fn build(&self) -> Command {
        let executable = self.executable.as_deref().unwrap_or(Path::new("claude"));
        let mut cmd = Command::new(executable);

        if let Some(sources) = &self.setting_sources {
            cmd.arg("--setting-sources").arg(sources);
        }

        if self.safe_mode {
            cmd.arg("--safe-mode");
        }

        if self.verbose {
            cmd.arg("--verbose");
        }

        if self.input_format != InputFormat::Text {
            cmd.arg("--input-format").arg(self.input_format.as_str());
        }

        if self.output_format != OutputFormat::Text {
            cmd.arg("--output-format").arg(self.output_format.as_str());
        }

        #[cfg(feature = "uuid")]
        if let Some(session_id) = &self.resume {
            cmd.arg("--resume").arg(session_id.to_string());
        }

        #[cfg(feature = "uuid")]
        if let Some(session_id) = &self.session_id {
            cmd.arg("--session-id").arg(session_id.to_string());
        }

        for server in &self.mcp_servers {
            let config = serde_json::json!({
                "mcpServers": {
                    server.name(): server.to_value()
                }
            });
            cmd.arg("--mcp-config").arg(config.to_string());
        }

        if self.strict_mcp_config {
            cmd.arg("--strict-mcp-config");
        }

        if let Some(mode) = self.permission_mode.cli_name() {
            cmd.arg("--permission-mode").arg(mode);
        }

        if let Some(tool_name) = &self.permission_prompt_tool {
            cmd.arg("--permission-prompt-tool").arg(tool_name);
        }

        if let Some(system_prompt) = &self.system_prompt {
            cmd.arg("--system-prompt").arg(system_prompt.reveal());
        }

        if let Some(append_system_prompt) = &self.append_system_prompt {
            cmd.arg("--append-system-prompt")
                .arg(append_system_prompt.reveal());
        }

        if let Some(model) = &self.model {
            cmd.arg("--model").arg(model);
        }

        if let Some(fallback_model) = &self.fallback_model {
            cmd.arg("--fallback-model").arg(fallback_model);
        }

        if let Some(max_turns) = self.max_turns {
            cmd.arg("--max-turns").arg(max_turns.to_string());
        }

        if let Some(max_budget_usd) = self.max_budget_usd {
            cmd.arg("--max-budget-usd").arg(max_budget_usd.to_string());
        }

        if let Some(allowed_tools) = &self.allowed_tools {
            cmd.arg("--allowedTools").arg(allowed_tools);
        }

        if let Some(tools) = &self.tools {
            cmd.arg("--tools").arg(tools);
        }

        for dir in &self.add_dirs {
            cmd.arg("--add-dir").arg(dir);
        }

        if self.print {
            cmd.arg("-p");
        }

        if self.include_partial_messages {
            cmd.arg("--include-partial-messages");
        }

        if self.replay_user_messages {
            cmd.arg("--replay-user-messages");
        }

        if self.no_session_persistence {
            cmd.arg("--no-session-persistence");
        }

        // Separate the prompt from options and variadic tool arguments.
        if let Some(prompt) = &self.prompt {
            cmd.arg("--").arg(prompt.reveal());
        }

        if let Some(dir) = &self.current_dir {
            cmd.current_dir(dir);
        }

        cmd
    }
}

/// Command-line and credential handling tests.
#[cfg(test)]
mod tests {
    use std::process::Command;

    use serde_json::json;

    use super::{
        CliBuildError, CliBuilder, HttpMcpServer, InputFormat, OutputFormat, PermissionMode,
        SettingSource, StdioMcpServer,
        protocol::{OutputMessage, parse_output},
    };

    /// Collects the UTF-8 arguments of a test command.
    fn args(cmd: &Command) -> Vec<&str> {
        cmd.get_args()
            .map(|s| s.to_str().expect("UTF-8 argument"))
            .collect()
    }

    /// Leaves the CLI defaults unchanged unless configured.
    #[test]
    fn minimal_command_has_no_args() {
        assert_eq!(CliBuilder::new().build().get_args().len(), 0);
    }

    /// Checks the arguments that constrain a headless run.
    #[test]
    fn headless_preset() {
        let cmd = CliBuilder::headless().try_build().expect("headless preset");
        let args = args(&cmd);
        for flag in [
            "-p",
            "--verbose",
            "--strict-mcp-config",
            "--no-session-persistence",
        ] {
            assert!(args.contains(&flag), "missing {flag}");
        }
        for pair in [
            ["--permission-mode", "dontAsk"],
            ["--output-format", "stream-json"],
            ["--max-turns", "1"],
            ["--tools", ""],
        ] {
            assert!(args.windows(2).any(|args| args == pair), "missing {pair:?}");
        }
    }

    /// Requests only the flags needed for a host-driven persistent session.
    #[test]
    fn streaming_preset() {
        let cmd = CliBuilder::streaming()
            .executable("/opt/bin/claude")
            .try_build()
            .expect("streaming preset");
        assert_eq!(cmd.get_program(), "/opt/bin/claude");
        assert_eq!(
            args(&cmd),
            [
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--permission-prompt-tool",
                "stdio",
                "-p",
                "--include-partial-messages",
                "--replay-user-messages",
            ]
        );
    }

    /// Overrides the prompt route independently of the permission mode.
    #[test]
    fn streaming_session_with_permission_prompts() {
        let cmd = CliBuilder::streaming()
            .permission_mode(PermissionMode::Manual)
            .permission_prompt_tool("mcp__policy__approve")
            .try_build()
            .expect("MCP approval route");
        let args = args(&cmd);
        assert!(!args.contains(&"stdio"));
        for pair in [
            ["--permission-mode", "manual"],
            ["--permission-prompt-tool", "mcp__policy__approve"],
        ] {
            assert!(args.windows(2).any(|args| args == pair), "missing {pair:?}");
        }
        assert_eq!(PermissionMode::Manual.control_name(), "default");
        assert_eq!(PermissionMode::Default.control_name(), "default");
        assert_eq!(PermissionMode::Auto.control_name(), "auto");
    }

    /// Distinguishes an empty settings allowlist from CLI defaults.
    #[test]
    fn discovery_restrictions() {
        let cmd = CliBuilder::new()
            .setting_sources([])
            .safe_mode(true)
            .strict_mcp_config(true)
            .try_build()
            .expect("restricted discovery");
        assert_eq!(
            args(&cmd),
            [
                "--setting-sources",
                "",
                "--safe-mode",
                "--strict-mcp-config"
            ]
        );
        let cmd = CliBuilder::new()
            .setting_sources([SettingSource::User, SettingSource::Project])
            .build();
        assert_eq!(args(&cmd), ["--setting-sources", "user,project"]);
    }

    /// Rejects inconsistent streaming options before spawning a process.
    #[test]
    fn invalid_streaming_combinations() {
        let stream = CliBuilder::streaming();
        for (builder, error) in [
            (
                stream.clone().print(false),
                CliBuildError::RequiresPrint("--input-format"),
            ),
            (
                stream.clone().verbose(false),
                CliBuildError::RequiresVerbose,
            ),
            (
                stream.clone().prompt("hello"),
                CliBuildError::PositionalPrompt,
            ),
            (
                stream.clone().input_format(InputFormat::Text),
                CliBuildError::RequiresStreamInput("--replay-user-messages"),
            ),
            (
                stream.output_format(OutputFormat::Json),
                CliBuildError::RequiresStreamOutput("--input-format stream-json"),
            ),
            (
                CliBuilder::headless().permission_prompt_stdio(true),
                CliBuildError::RequiresStreamInput("--permission-prompt-tool stdio"),
            ),
            (
                CliBuilder::new().print(true).include_partial_messages(true),
                CliBuildError::RequiresStreamOutput("--include-partial-messages"),
            ),
        ] {
            assert_eq!(builder.try_build().expect_err("invalid options"), error);
        }
    }

    /// Distinguishes assigning a new session ID from resuming one.
    #[cfg(feature = "uuid")]
    #[test]
    fn session_id_argument() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let uuid = uuid::Uuid::parse_str(id).expect("valid UUID");
        let new = CliBuilder::new().session_id(uuid);
        let resume = CliBuilder::new().resume(uuid);
        assert_eq!(
            args(&new.try_build().expect("new session")),
            ["--session-id", id]
        );
        assert_eq!(
            args(&resume.try_build().expect("existing session")),
            ["--resume", id]
        );
        assert_eq!(
            new.resume(uuid).try_build().expect_err("conflicting flags"),
            CliBuildError::ConflictingSessionOptions
        );
    }

    /// Keeps option-like prompts separate from variadic arguments.
    #[test]
    fn prompt_is_never_an_option() {
        let cmd = CliBuilder::new()
            .prompt("--dangerously-skip-permissions")
            .allowed_tools(Some(["Read", "Bash(git *)"]))
            .build();
        assert_eq!(
            args(&cmd),
            [
                "--allowedTools",
                "Read,Bash(git *)",
                "--",
                "--dangerously-skip-permissions"
            ]
        );
    }

    /// Sends MCP credentials to the CLI without exposing them in builder dumps.
    #[test]
    fn credentials_and_prompts_are_redacted() {
        let builder = CliBuilder::new()
            .mcp_server(
                StdioMcpServer::new("local", "server")
                    .arg("secret-arg")
                    .env("KEY", "secret-key"),
            )
            .mcp_server(
                HttpMcpServer::new("remote", "https://example.org/secret-path")
                    .header("Authorization", "Bearer secret-token"),
            )
            .prompt("secret-prompt")
            .system_prompt("secret-system")
            .append_system_prompt("secret-append");
        assert!(!format!("{builder:?}").contains("secret"));

        let cmd = builder.build();
        let configs: Vec<serde_json::Value> = args(&cmd)
            .windows(2)
            .filter(|pair| pair[0] == "--mcp-config")
            .map(|pair| serde_json::from_str(pair[1]).expect("valid MCP config"))
            .collect();
        assert_eq!(
            configs,
            [
                json!({"mcpServers": {"local": {
                    "command": "server", "args": ["secret-arg"], "env": {"KEY": "secret-key"}
                }}}),
                json!({"mcpServers": {"remote": {
                    "type": "http", "url": "https://example.org/secret-path",
                    "headers": {"Authorization": "Bearer secret-token"}
                }}}),
            ]
        );
    }

    /// Checks a complete headless run against the installed CLI.
    #[test]
    #[ignore = "requires an authenticated CLI and makes a billable request"]
    fn integration_headless_run() {
        let output = CliBuilder::headless()
            .prompt("Reply with exactly: PONG")
            .build()
            .output()
            .expect("failed to execute claude");

        let messages = parse_output(&output).expect("successful run");
        assert!(messages.iter().any(|message| matches!(
            message, OutputMessage::Result(result)
                if result.result.as_deref().is_some_and(|text| text.contains("PONG"))
        )));
    }
}
