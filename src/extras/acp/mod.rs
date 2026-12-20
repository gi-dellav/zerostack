pub mod config;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_client_protocol::on_receive_notification;
use agent_client_protocol::on_receive_request;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectTo, Role, Stdio};
use compact_str::CompactString;
use rig::completion::Message;
use tokio::sync::{Mutex, oneshot};

use crate::cli::Cli;
use crate::config::Config;
use crate::config::types::ReasoningLevel;
use crate::context::ContextFiles;
use crate::event::AgentEvent;
use crate::permission::SecurityMode;
use crate::permission::ask::{AskRequest, AskSender, UserDecision};
use crate::permission::checker::{PermCheck, PermissionChecker};
use crate::sandbox::{SandboxSettings, SandboxSetup};
use crate::session::{MessageRole, Session};

const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How many stored sessions `session/list` reports at most.
const LIST_LIMIT: usize = 100;

/// Longest session id a client may send. Our own ids are 36-char UUIDs; the
/// bound only stops absurd input from reaching the filesystem layer.
const MAX_SESSION_ID_LEN: usize = 128;

/// The three options every permission request offers. The ids are fixed
/// strings so the client's answer maps back onto a [`UserDecision`] without
/// guessing at labels.
const OPTION_ALLOW_ONCE: &str = "allow-once";
const OPTION_ALLOW_ALWAYS: &str = "allow-always";
const OPTION_REJECT: &str = "reject";

/// Source of turn ids. Process-wide rather than per session: a session that
/// is closed and reloaded gets a fresh [`SessionState`], and a per-session
/// counter would restart at 0 — letting the old session's still-running turn
/// (which also had id 0) finish, and roll back, the reloaded session's turn.
static NEXT_TURN_ID: AtomicU64 = AtomicU64::new(0);

/// One replayed transcript entry, kept alongside the rig history because rig
/// messages cannot be turned back into text without unwrapping every content
/// block — and `session/load` has to replay the conversation verbatim.
type TranscriptEntry = (MessageRole, String);

/// The turn currently running in a session: its id, so a late finish cannot
/// touch a newer turn, and the history lengths to roll back to if it ends
/// without an assistant answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingTurn {
    id: u64,
    messages_len: usize,
    transcript_len: usize,
}

/// Returned by [`SessionState::begin_turn`] when a prompt is already running.
#[derive(Debug, PartialEq, Eq)]
struct TurnInProgress;

/// What [`SessionState::begin_turn`] hands to the runner.
struct TurnStart {
    id: u64,
    history: Vec<Message>,
    cancel_rx: oneshot::Receiver<()>,
}

struct SessionState {
    messages: Vec<Message>,
    transcript: Vec<TranscriptEntry>,
    cwd: PathBuf,
    /// Fires the in-flight turn's cancellation. `None` once the turn has been
    /// cancelled or has finished.
    cancel_tx: Option<oneshot::Sender<()>>,
    /// The in-flight turn, if any. Set by `begin_turn`, cleared by
    /// `finish_turn` — not by `cancel`, so a cancelled turn still blocks a new
    /// prompt until it has rolled itself back and answered the client.
    pending: Option<PendingTurn>,
    /// The session's permission checker, built on its first prompt and reused
    /// so "allow always" answers outlive the turn they were given in.
    permission: Option<PermCheck>,
    #[cfg(feature = "mcp")]
    mcp_manager: Option<Arc<crate::extras::mcp::McpClientManager>>,
    #[cfg(feature = "mcp")]
    mcp_tool_titles: Arc<HashMap<String, String>>,
}

impl SessionState {
    fn new(messages: Vec<Message>, transcript: Vec<TranscriptEntry>, cwd: PathBuf) -> Self {
        Self {
            messages,
            transcript,
            cwd,
            cancel_tx: None,
            pending: None,
            permission: None,
            #[cfg(feature = "mcp")]
            mcp_manager: None,
            #[cfg(feature = "mcp")]
            mcp_tool_titles: Arc::new(HashMap::new()),
        }
    }

    /// Return the conversation so far and record `prompt` as this turn's user
    /// message. The snapshot excludes the new prompt because the runner sends
    /// it separately, as a prompt rather than history.
    ///
    /// Fails while another turn is running: the two would interleave their
    /// messages, and replacing `cancel_tx` would silently cancel the first.
    /// The returned receiver fires when the client sends `session/cancel`.
    fn begin_turn(&mut self, prompt: &str) -> Result<TurnStart, TurnInProgress> {
        if self.pending.is_some() {
            return Err(TurnInProgress);
        }
        let history = self.messages.clone();
        let id = NEXT_TURN_ID.fetch_add(1, Ordering::Relaxed);
        self.pending = Some(PendingTurn {
            id,
            messages_len: self.messages.len(),
            transcript_len: self.transcript.len(),
        });
        self.messages.push(Message::user(prompt.to_string()));
        self.transcript
            .push((MessageRole::User, prompt.to_string()));
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.cancel_tx = Some(cancel_tx);
        Ok(TurnStart {
            id,
            history,
            cancel_rx,
        })
    }

    /// End turn `turn_id`. With a non-empty `response` the turn is kept and
    /// the answer recorded; otherwise (cancel, error, empty answer) the user
    /// message is rolled back, so the next prompt does not follow an
    /// unanswered user message — providers reject two in a row. A stale id
    /// (the session was closed and reloaded meanwhile) is ignored.
    fn finish_turn(&mut self, turn_id: u64, response: Option<&str>) {
        let Some(pending) = self.pending else {
            return;
        };
        if pending.id != turn_id {
            return;
        }
        self.pending = None;
        self.cancel_tx = None;
        match response.filter(|r| !r.is_empty()) {
            Some(response) => {
                self.messages.push(Message::assistant(response.to_string()));
                self.transcript
                    .push((MessageRole::Assistant, response.to_string()));
            }
            None => {
                self.messages.truncate(pending.messages_len);
                self.transcript.truncate(pending.transcript_len);
            }
        }
    }

    /// Ask the in-flight turn to stop. Returns whether one was running: a
    /// finished turn's receiver is gone, so `send` fails and nothing happens.
    fn cancel(&mut self) -> bool {
        self.cancel_tx.take().is_some_and(|tx| tx.send(()).is_ok())
    }

    /// This session's permission checker, built by `build` on first use and
    /// reused afterwards. `build` returning `None` (no tools, or permissions
    /// skipped) is not cached, which costs nothing.
    fn permission_checker(
        &mut self,
        build: impl FnOnce() -> Option<PermCheck>,
    ) -> Option<PermCheck> {
        if self.permission.is_none() {
            self.permission = build();
        }
        self.permission.clone()
    }
}

/// Reject a client-supplied session id that is not a plain token. Session ids
/// become file names under the sessions directory, so anything but
/// `[A-Za-z0-9_-]{1,128}` (e.g. `../../project/package`) is refused before it
/// gets near the filesystem.
pub(crate) fn validate_session_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_SESSION_ID_LEN {
        return Err(format!(
            "invalid session id: must be 1-{MAX_SESSION_ID_LEN} characters"
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("invalid session id: only A-Z, a-z, 0-9, '_' and '-' are allowed".into());
    }
    Ok(())
}

fn check_session_id(id: &SessionId) -> Result<(), agent_client_protocol::Error> {
    validate_session_id(&id.to_string())
        .map_err(|msg| agent_client_protocol::Error::new(-32602, msg))
}

/// The text a prompt carries: its text blocks joined by newlines. `None` when
/// there is no non-whitespace text (e.g. an image-only prompt, which we do not
/// advertise support for): running it would send providers an empty user
/// message, which they reject, and leave nothing to record in the history.
fn prompt_text(blocks: &[ContentBlock]) -> Option<String> {
    let text = blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// Whether a stored session belongs in a `session/list` filtered by `cwd`.
/// A session saved without a working directory matches no filter: it is
/// listed under the fallback cwd, but that is a guess, not where it ran.
fn stored_session_matches_cwd(session: &Session, cwd: Option<&Path>) -> bool {
    match cwd {
        None => true,
        Some(cwd) => {
            !session.working_dir.is_empty() && Path::new(session.working_dir.as_str()) == cwd
        }
    }
}

/// Register a session read from disk, unless one with the same id is already
/// live. Two concurrent `session/load`s can both miss the in-memory check;
/// overwriting would orphan whatever turn the first one has started since
/// (its cancel sender dropped, its finish ignored). Returns whether inserted.
fn insert_loaded_session(
    sessions: &mut HashMap<SessionId, SessionState>,
    id: SessionId,
    state: SessionState,
) -> bool {
    match sessions.entry(id) {
        std::collections::hash_map::Entry::Occupied(_) => false,
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(state);
            true
        }
    }
}

/// The plain-text half of a stored session, for `session/load` replay. Tool
/// records are display-only and are not part of the conversation a client
/// re-renders.
fn transcript_from_session(session: &Session) -> Vec<TranscriptEntry> {
    session
        .messages
        .iter()
        .filter_map(|msg| match msg.role {
            MessageRole::User => Some((MessageRole::User, msg.content.to_string())),
            MessageRole::Assistant => Some((MessageRole::Assistant, msg.content.to_string())),
            _ => None,
        })
        .collect()
}

/// Describe a stored session for `session/list`. `fallback_cwd` is used for
/// sessions saved without a working directory (older files), since ACP
/// requires an absolute path.
fn session_info(session: &Session, fallback_cwd: &Path) -> SessionInfo {
    let cwd = if session.working_dir.is_empty() {
        fallback_cwd.to_path_buf()
    } else {
        PathBuf::from(session.working_dir.as_str())
    };
    let info = SessionInfo::new(SessionId::new(session.id.to_string()), cwd)
        .updated_at(session.updated_at.to_string());
    if session.name.is_empty() {
        info
    } else {
        info.title(session.name.to_string())
    }
}

/// The ACP tool kind shown next to a permission prompt, from the tool name.
fn tool_kind(tool: &str) -> ToolKind {
    match tool {
        "read" => ToolKind::Read,
        "write" | "edit" => ToolKind::Edit,
        "bash" => ToolKind::Execute,
        "grep" | "find_files" | "list_dir" => ToolKind::Search,
        "todo" => ToolKind::Think,
        _ => ToolKind::Other,
    }
}

/// Map a client's answer onto a [`UserDecision`]. Anything we did not offer —
/// including a cancelled turn — is a refusal: a permission request can only
/// ever narrow what the checker already allowed.
fn permission_decision(
    outcome: &RequestPermissionOutcome,
    tool: &str,
    input: &str,
) -> UserDecision {
    let RequestPermissionOutcome::Selected(selected) = outcome else {
        return UserDecision::Deny;
    };
    match selected.option_id.to_string().as_str() {
        OPTION_ALLOW_ONCE => UserDecision::AllowOnce,
        OPTION_ALLOW_ALWAYS => {
            UserDecision::AllowAlways(crate::ui::utils::suggest_pattern(tool, input))
        }
        _ => UserDecision::Deny,
    }
}

#[cfg(any(feature = "mcp", test))]
pub(crate) fn format_mcp_tool_title(server_name: &str, tool_name: &str) -> String {
    format!("mcp__{}__{}", server_name.replace('-', "_"), tool_name)
}

#[cfg(feature = "mcp")]
pub(crate) fn acp_server_to_mcp_config(
    server: &McpServer,
) -> Option<(String, crate::extras::mcp::config::McpServerConfig)> {
    use crate::extras::mcp::config::McpServerConfig;
    match server {
        McpServer::Stdio(stdio) => Some((
            stdio.name.clone(),
            McpServerConfig::Command {
                command: stdio.command.to_string_lossy().to_string(),
                args: stdio.args.clone(),
                env: stdio
                    .env
                    .iter()
                    .map(|e| (e.name.clone(), e.value.clone()))
                    .collect(),
                connect_timeout_secs: None,
                tool_timeout_secs: None,
                connect_retries: None,
            },
        )),
        McpServer::Http(http) => Some((
            http.name.clone(),
            McpServerConfig::Url {
                url: http.url.clone(),
                headers: http
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
                oauth: None,
                connect_timeout_secs: None,
                tool_timeout_secs: None,
                connect_retries: None,
            },
        )),
        McpServer::Sse(sse) => Some((
            sse.name.clone(),
            McpServerConfig::Url {
                url: sse.url.clone(),
                headers: sse
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
                oauth: None,
                connect_timeout_secs: None,
                tool_timeout_secs: None,
                connect_retries: None,
            },
        )),
        _ => None,
    }
}

#[cfg(feature = "mcp")]
pub(crate) fn build_acp_mcp_configs(
    cfg: &Config,
    req_servers: &[McpServer],
) -> HashMap<String, crate::extras::mcp::config::McpServerConfig> {
    let mut configs = cfg.mcp_servers.clone().unwrap_or_default();
    for server in req_servers {
        if let Some((name, server_cfg)) = acp_server_to_mcp_config(server) {
            configs.insert(name, server_cfg);
        }
    }
    configs
}

#[cfg(feature = "mcp")]
pub(crate) fn effective_acp_cli(
    cli: &Cli,
    cfg: &Config,
    mcp_tool_titles: &HashMap<String, String>,
) -> Cli {
    let mut out = cli.clone();
    let resolved = cli.resolve_tools(cfg);
    if resolved.is_empty() || mcp_tool_titles.is_empty() {
        return out;
    }
    out.tools = resolved;
    for tool_name in mcp_tool_titles.keys() {
        if !out.tools.iter().any(|t| t == tool_name) {
            out.tools.push(tool_name.clone());
        }
    }
    out
}

#[cfg(feature = "mcp")]
async fn connect_acp_mcp(
    cfg: &Config,
    req_servers: &[McpServer],
) -> (
    Option<Arc<crate::extras::mcp::McpClientManager>>,
    Arc<HashMap<String, String>>,
) {
    let configs = build_acp_mcp_configs(cfg, req_servers);
    if configs.is_empty() {
        return (None, Arc::new(HashMap::new()));
    }
    // No outer timeout: each server already has its own connect timeout (and
    // `list_tools` its own tool timeout), and
    // wrapping the whole batch in one would throw away every server that did
    // connect just because a single one was slow.
    let manager = crate::extras::mcp::McpClientManager::connect_all(&configs).await;
    for notice in &manager.notices {
        tracing::warn!("ACP {}", notice);
    }
    let mut titles = HashMap::new();
    let pairs = futures::future::join_all(manager.handles.iter().map(|shared| {
        let shared = shared.clone();
        async move {
            let handle = shared.read().await;
            let server_name = handle.server_name.to_string();
            let tools = handle.list_tools().await.unwrap_or_default();
            tools
                .into_iter()
                .map(|def| {
                    let tool_name = def.name.to_string();
                    let title = format_mcp_tool_title(&server_name, &tool_name);
                    (tool_name, title)
                })
                .collect::<Vec<_>>()
        }
    }))
    .await;
    for pair_list in pairs {
        for (tool_name, title) in pair_list {
            titles.insert(tool_name, title);
        }
    }
    (Some(Arc::new(manager)), Arc::new(titles))
}

struct AcpState {
    cli: Cli,
    cfg: Config,
    context: ContextFiles,
    sessions: Mutex<HashMap<SessionId, SessionState>>,
}

/// The session sandbox and the warnings building it produced, from this
/// server's resolved settings. Shared by `handle_new_session` (which logs the
/// warnings once) and `run_prompt` (which needs the sandbox on every prompt),
/// so the two can never disagree about what is masked or exposed.
fn sandbox_setup(state: &AcpState) -> SandboxSetup {
    crate::sandbox::build_sandbox(&SandboxSettings {
        enabled: state.cli.resolve_sandbox(&state.cfg),
        required: state.cli.resolve_sandbox_required(&state.cfg),
        backend: &state.cli.resolve_sandbox_backend(&state.cfg),
        shell: &state.cli.resolve_shell(&state.cfg),
        expose: &state.cli.resolve_sandbox_expose(&state.cfg),
        network: state.cli.resolve_sandbox_network(&state.cfg),
    })
}

// --- TCP Transport ---

/// Port used when neither `--acp-port` nor `acp_port` is set.
pub(crate) const DEFAULT_ACP_PORT: u16 = 7243;

/// Environment variable holding the TCP auth token; wins over `acp_token`.
pub(crate) const ACP_TOKEN_ENV: &str = "ZEROSTACK_ACP_TOKEN";

/// Longest auth line accepted before the peer is dropped.
const MAX_AUTH_LINE: usize = 4096;

/// How long a freshly connected peer has to send its auth line.
const AUTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Pause after a failed handshake, to slow down token guessing.
const AUTH_FAILURE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Where the TCP transport listens, and the token peers must present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TcpEndpoint {
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
}

/// Whether `host` only accepts connections from this machine. Hostnames other
/// than `localhost` count as non-loopback: they may resolve anywhere.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Resolve the TCP endpoint from CLI flags, then config, then defaults.
/// `Ok(None)` means stdio mode (no host anywhere). `env_token` is the value of
/// [`ACP_TOKEN_ENV`], passed in so tests do not touch the process environment.
///
/// Refuses a non-loopback bind without a token: anyone who can reach the port
/// would otherwise drive an agent that runs shell commands.
pub(crate) fn resolve_tcp_endpoint(
    cli: &Cli,
    cfg: &Config,
    env_token: Option<String>,
) -> Result<Option<TcpEndpoint>, String> {
    let Some(host) = cli.acp_host.clone().or_else(|| cfg.acp_host.clone()) else {
        return Ok(None);
    };
    let port = cli.acp_port.or(cfg.acp_port).unwrap_or(DEFAULT_ACP_PORT);
    let token = env_token
        .or_else(|| cfg.acp_token.clone())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    if token.is_none() && !is_loopback_host(&host) {
        return Err(format!(
            "refusing to serve ACP on non-loopback address '{host}' without authentication: \
             set {ACP_TOKEN_ENV} or `acp_token` in the config, or bind to 127.0.0.1"
        ));
    }
    Ok(Some(TcpEndpoint { host, port, token }))
}

/// `host:port`, bracketing a bare IPv6 address.
fn bind_addr(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Byte comparison whose running time does not depend on where the inputs
/// differ, so the token cannot be recovered one byte at a time.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len().max(b.len());
    let mut diff = (a.len() != b.len()) as u8;
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= std::hint::black_box(x ^ y);
    }
    diff == 0
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AuthFailure {
    /// The line did not match the token.
    BadToken,
    /// No newline within [`MAX_AUTH_LINE`] bytes.
    LineTooLong,
    /// The peer closed (or timed out) before sending a full line.
    Closed,
}

impl std::fmt::Display for AuthFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthFailure::BadToken => write!(f, "wrong token"),
            AuthFailure::LineTooLong => write!(f, "auth line too long"),
            AuthFailure::Closed => write!(f, "connection closed before the auth line"),
        }
    }
}

/// The TCP handshake: the first line the peer sends (terminated by `\n`, an
/// optional `\r` before it is ignored) must be exactly the token. Reads one
/// byte at a time so nothing after the newline — the start of the JSON-RPC
/// stream — is consumed.
pub(crate) fn authenticate_peer<R: std::io::Read>(
    reader: &mut R,
    token: &str,
) -> Result<(), AuthFailure> {
    let mut line = Vec::with_capacity(token.len() + 2);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Err(AuthFailure::Closed),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                if line.len() >= MAX_AUTH_LINE {
                    return Err(AuthFailure::LineTooLong);
                }
                line.push(byte[0]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(AuthFailure::Closed),
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if constant_time_eq(&line, token.as_bytes()) {
        Ok(())
    } else {
        Err(AuthFailure::BadToken)
    }
}

/// A reader that enforces one deadline across all reads, not per read. A
/// per-read timeout lets a peer trickle one byte just before each timeout and
/// hold the (single, serial) accept loop for `MAX_AUTH_LINE` × timeout.
pub(crate) struct DeadlineReader<'a> {
    stream: &'a std::net::TcpStream,
    deadline: std::time::Instant,
}

impl<'a> DeadlineReader<'a> {
    pub(crate) fn new(stream: &'a std::net::TcpStream, timeout: std::time::Duration) -> Self {
        Self {
            stream,
            deadline: std::time::Instant::now() + timeout,
        }
    }
}

impl std::io::Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(remaining))?;
        (&mut &*self.stream).read(buf)
    }
}

struct TcpTransport {
    endpoint: TcpEndpoint,
}

impl<Counterpart: Role> ConnectTo<Counterpart> for TcpTransport {
    async fn connect_to(
        self,
        client: impl ConnectTo<Counterpart::Counterpart>,
    ) -> Result<(), agent_client_protocol::Error> {
        use std::io::Write;
        use std::net::TcpListener;

        let addr = bind_addr(&self.endpoint.host, self.endpoint.port);
        let listener = TcpListener::bind(&addr).map_err(|e| {
            agent_client_protocol::Error::internal_error().data(format!("TCP bind {}: {}", addr, e))
        })?;

        tracing::info!(
            "ACP TCP listening on {} (auth: {})",
            addr,
            if self.endpoint.token.is_some() {
                "token"
            } else {
                "none, loopback only"
            }
        );

        // Serve the first peer that authenticates; a failed handshake drops
        // that peer and keeps listening, so a port scan cannot end the server.
        let stream = loop {
            let (mut stream, peer_addr) = listener.accept().map_err(|e| {
                agent_client_protocol::Error::internal_error().data(format!("TCP accept: {}", e))
            })?;
            let Some(token) = &self.endpoint.token else {
                tracing::info!("ACP client connected from {}", peer_addr);
                break stream;
            };
            let auth = authenticate_peer(&mut DeadlineReader::new(&stream, AUTH_TIMEOUT), token);
            match auth {
                Ok(()) => {
                    let _ = stream.set_read_timeout(None);
                    tracing::info!("ACP client authenticated from {}", peer_addr);
                    break stream;
                }
                Err(e) => {
                    tracing::warn!("ACP rejected connection from {}: {}", peer_addr, e);
                    let _ = stream.write_all(b"zerostack-acp: authentication failed\n");
                    drop(stream);
                    std::thread::sleep(AUTH_FAILURE_DELAY);
                }
            }
        };

        let read_half = stream.try_clone().map_err(|e| {
            agent_client_protocol::Error::internal_error().data(format!("TCP clone: {}", e))
        })?;
        let write_half = stream;

        let read_unblock = blocking::Unblock::new(read_half);
        let write_unblock = blocking::Unblock::new(write_half);

        ConnectTo::<Counterpart>::connect_to(ByteStreams::new(write_unblock, read_unblock), client)
            .await
    }
}

// --- Server Entry Point ---

pub async fn serve(cli: Cli, cfg: Config, context: ContextFiles) -> anyhow::Result<()> {
    // Resolve (and vet) the transport before anything else, so a refused bind
    // fails fast with a clear error.
    let env_token = std::env::var(ACP_TOKEN_ENV).ok();
    let endpoint = resolve_tcp_endpoint(&cli, &cfg, env_token).map_err(|e| anyhow::anyhow!(e))?;
    let transport_mode = if endpoint.is_some() { "tcp" } else { "stdio" };
    tracing::info!("ACP server starting: transport={}", transport_mode);
    if cfg.acp_servers.as_ref().is_some_and(|m| !m.is_empty()) {
        tracing::warn!(
            "`acp_servers` is not used by the ACP server and is ignored; \
             use `acp_host`, `acp_port` and `acp_token` instead"
        );
    }

    let state = Arc::new(AcpState {
        cli,
        cfg,
        context,
        sessions: Mutex::new(HashMap::new()),
    });

    let builder = Agent.v1().name("zerostack");

    let builder = builder
        .on_receive_request(
            {
                let state = state.clone();
                move |req: InitializeRequest, responder, _cx| {
                    let state = state.clone();
                    async move { handle_initialize(req, responder, &state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                move |req: NewSessionRequest, responder, cx| {
                    let state = state.clone();
                    async move { handle_new_session(req, responder, cx, &state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                move |req: PromptRequest, responder, cx| {
                    let state = state.clone();
                    async move { handle_prompt(req, responder, cx, state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                move |req: LoadSessionRequest, responder, cx| {
                    let state = state.clone();
                    async move { handle_load_session(req, responder, cx, state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                move |req: ListSessionsRequest, responder, _cx| {
                    let state = state.clone();
                    async move { handle_list_sessions(req, responder, &state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                move |req: CloseSessionRequest, responder, _cx| {
                    let state = state.clone();
                    async move { handle_close_session(req, responder, &state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = state.clone();
                move |req: DeleteSessionRequest, responder, _cx| {
                    let state = state.clone();
                    async move { handle_delete_session(req, responder, &state).await }
                }
            },
            on_receive_request!(),
        )
        .on_receive_notification(
            {
                let state = state.clone();
                move |notif: CancelNotification, _cx| {
                    let state = state.clone();
                    async move { handle_cancel(notif, &state).await }
                }
            },
            on_receive_notification!(),
        );

    // Choose transport: TCP if a host is set (CLI or config), otherwise stdio
    if let Some(endpoint) = endpoint {
        builder
            .connect_to(TcpTransport { endpoint })
            .await
            .map_err(|e| anyhow::anyhow!("ACP TCP server error: {}", e))?;
    } else {
        builder
            .connect_to(Stdio::new())
            .await
            .map_err(|e| anyhow::anyhow!("ACP stdio server error: {}", e))?;
    }

    Ok(())
}

// --- Request Handlers ---

async fn handle_initialize(
    req: InitializeRequest,
    responder: Responder<InitializeResponse>,
    _state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    // Advertised capabilities must match the handlers registered in `serve`:
    // a client will not send a lifecycle request for a capability we omit, and
    // will send one we cannot answer if we advertise it wrongly.
    let caps = AgentCapabilities::new()
        .load_session(true)
        .session_capabilities(
            SessionCapabilities::new()
                .list(SessionListCapabilities::new())
                .delete(SessionDeleteCapabilities::new())
                .close(SessionCloseCapabilities::new()),
        );

    let resp = InitializeResponse::new(req.protocol_version)
        .agent_capabilities(caps)
        .agent_info(Implementation::new("zerostack", AGENT_VERSION));

    responder.respond(resp)
}

async fn handle_new_session(
    req: NewSessionRequest,
    responder: Responder<NewSessionResponse>,
    _cx: ConnectionTo<Client>,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    let session_id = SessionId::new(uuid::Uuid::new_v4().to_string());

    tracing::info!(
        "ACP new session: {} (cwd: {}, mcp_servers: {})",
        session_id,
        req.cwd.display(),
        req.mcp_servers.len(),
    );

    if state.cli.sandbox_setting_conflict(&state.cfg) {
        tracing::warn!(
            "sandbox is set to false but sandbox-required is set, enabling the sandbox anyway"
        );
    }
    // Sandbox warnings are emitted once per session, so they live here and not
    // in run_prompt (which runs on every prompt). The sandbox itself is rebuilt
    // per prompt from the same settings; building it here is what makes the
    // warnings describe the sandbox that will actually run, including the
    // directory it binds, which is this process's working directory and not
    // `req.cwd` (the ACP server never chdirs to it).
    for warning in &sandbox_setup(state).warnings {
        tracing::warn!("{warning}");
    }

    #[cfg(feature = "mcp")]
    let (mcp_manager, mcp_tool_titles) = connect_acp_mcp(&state.cfg, &req.mcp_servers).await;

    #[cfg(feature = "mcp")]
    let mut session_state = SessionState::new(Vec::new(), Vec::new(), req.cwd.clone());
    #[cfg(feature = "mcp")]
    {
        session_state.mcp_manager = mcp_manager;
        session_state.mcp_tool_titles = mcp_tool_titles;
    }
    #[cfg(not(feature = "mcp"))]
    let session_state = SessionState::new(Vec::new(), Vec::new(), req.cwd.clone());
    state
        .sessions
        .lock()
        .await
        .insert(session_id.clone(), session_state);

    let resp = NewSessionResponse::new(session_id);
    responder.respond(resp)
}

async fn handle_prompt(
    req: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<Client>,
    state: Arc<AcpState>,
) -> Result<(), agent_client_protocol::Error> {
    let session_id = req.session_id.clone();

    tracing::info!("ACP prompt for session {}", session_id);

    let Some(prompt_text) = prompt_text(&req.prompt) else {
        return responder.respond_with_error(agent_client_protocol::Error::new(
            -32602,
            "prompt contains no text; only text content blocks are supported",
        ));
    };

    // Snapshot the prior turns for the runner, then record this prompt. The
    // prompt itself travels separately, so it must not also be in `history`
    // (providers reject two consecutive user messages).
    let mut sessions = state.sessions.lock().await;
    // A prompt for a session we do not hold (never created, closed, or
    // deleted) is an error: silently inventing one would run it with no cwd
    // and none of the session's MCP servers.
    let Some(sess) = sessions.get_mut(&session_id) else {
        drop(sessions);
        return responder.respond_with_error(session_not_found(&session_id));
    };
    let TurnStart {
        id: turn_id,
        history,
        cancel_rx,
    } = match sess.begin_turn(&prompt_text) {
        Ok(turn) => turn,
        Err(TurnInProgress) => {
            drop(sessions);
            return responder.respond_with_error(agent_client_protocol::Error::new(
                -32600,
                format!(
                    "session {session_id} already has a prompt in progress; \
                     wait for it to finish or send session/cancel"
                ),
            ));
        }
    };
    let permission = sess.permission_checker(|| build_acp_checker(&state));
    #[cfg(feature = "mcp")]
    let mcp_manager = sess.mcp_manager.clone();
    #[cfg(feature = "mcp")]
    let mcp_tool_titles = sess.mcp_tool_titles.clone();
    drop(sessions);

    let (cleanup_state, cleanup_id) = (state.clone(), session_id.clone());
    let spawned = cx.spawn({
        let cx = cx.clone();
        async move {
            run_prompt(
                &state,
                &prompt_text,
                history,
                session_id,
                turn_id,
                permission,
                responder,
                cx,
                cancel_rx,
                #[cfg(feature = "mcp")]
                mcp_manager,
                #[cfg(feature = "mcp")]
                mcp_tool_titles,
            )
            .await
        }
    });
    if spawned.is_err() {
        // The turn never started: release it, or the session would refuse
        // every later prompt as "already in progress".
        finish_turn(&cleanup_state, &cleanup_id, turn_id, None).await;
    }
    spawned
}

// --- Prompt Execution ---

#[allow(clippy::too_many_arguments)]
async fn run_prompt(
    state: &AcpState,
    prompt_text: &str,
    history: Vec<Message>,
    session_id: SessionId,
    turn_id: u64,
    permission: Option<PermCheck>,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<Client>,
    cancel_rx: oneshot::Receiver<()>,
    #[cfg(feature = "mcp")] mcp_manager: Option<Arc<crate::extras::mcp::McpClientManager>>,
    #[cfg(feature = "mcp")] mcp_tool_titles: Arc<HashMap<String, String>>,
) -> Result<(), agent_client_protocol::Error> {
    let provider_str = state.cli.resolve_provider(&state.cfg);
    let mut model_str = state.cli.resolve_model(&state.cfg);

    tracing::debug!(
        "ACP run_prompt: provider={}, model={}, prompt_len={}",
        provider_str,
        model_str,
        prompt_text.len(),
    );

    // Custom provider model override (if no explicit model set)
    if (model_str.as_str() == "deepseek/deepseek-v4-pro" || state.cli.model.is_none())
        && let Some(custom) = state.cfg.custom_providers_map().get(provider_str.as_str())
        && let Some(ref custom_model) = custom.model
    {
        model_str = custom_model.clone();
    }

    let client = match crate::provider::create_client(
        &provider_str,
        None,
        &state.cfg.custom_providers_map(),
        state.cfg.api_keys.as_ref(),
    ) {
        Ok(client) => client,
        Err(e) => {
            finish_turn(state, &session_id, turn_id, None).await;
            return responder
                .respond_with_error(agent_client_protocol::Error::new(-32603, e.to_string()));
        }
    };

    let model = client.completion_model(model_str.to_string());

    let ask_tx = permission
        .as_ref()
        .map(|_| spawn_acp_asker(&cx, &session_id));
    // Warnings are dropped here on purpose: handle_new_session already logged
    // them once for this session.
    let sandbox = sandbox_setup(state).sandbox;

    let temperature = crate::config::resolve_temperature(&state.cli, &state.cfg, &model_str);
    let extra_body = crate::config::resolve_extra_body(&state.cfg, &model_str);
    #[cfg(feature = "mcp")]
    let turn_cli = effective_acp_cli(&state.cli, &state.cfg, &mcp_tool_titles);
    #[cfg(not(feature = "mcp"))]
    let turn_cli = state.cli.clone();
    // ACP's default preamble is the concise one, so only an explicit non-off level switches it.
    let reasoning = state.cfg.resolve_reasoning();
    let agent = crate::provider::build_agent(
        model,
        crate::agent::builder::AgentBuild {
            cli: &turn_cli,
            cfg: &state.cfg,
            context: &state.context,
            permission,
            ask_tx,
            sandbox,
            reasoning_enabled: matches!(reasoning, Some(level) if level != ReasoningLevel::Off),
            reasoning,
            temperature,
            extra_body,
            #[cfg(feature = "mcp")]
            mcp_manager: mcp_manager.as_deref(),
        },
    )
    .await;

    let runner = agent
        .spawn_runner(
            crate::agent::runner::UserPrompt::text(prompt_text.to_string()),
            history,
            crate::retry::RetryConfig::default(),
            #[cfg(feature = "hooks")]
            None,
        )
        .await;
    // Aborting on cancel is what actually stops the work: dropping the
    // receiver alone leaves the runner task driving the stream, and therefore
    // keeps executing tools, invisibly.
    let abort = runner.abort_handle.clone();
    let mut rx = runner.event_rx;

    // In-flight main-agent calls by `AgentEvent` id (rig's
    // `internal_call_id`) to the ACP ToolCallId announced for them. A map,
    // not a single slot: a parallel batch streams every `ToolCall` before
    // the first `ToolResult`.
    let mut tool_call_ids: HashMap<CompactString, ToolCallId> = HashMap::new();
    let mut final_response = String::new();
    let mut cancelled = false;
    let mut cancel_rx = cancel_rx;
    // Set once the cancel sender is gone without firing; a completed oneshot
    // must not be polled again.
    let mut cancel_closed = false;

    loop {
        let event = tokio::select! {
            // `session/cancel` from the client (or the session being closed).
            // Per the protocol the turn ends with the `cancelled` stop reason,
            // and the partial response is not recorded in the history. Only an
            // explicit `Ok(())` cancels: a dropped sender is not a request.
            res = &mut cancel_rx, if !cancel_closed => {
                match res {
                    Ok(()) => {
                        abort.abort();
                        cancelled = true;
                        break;
                    }
                    Err(_) => {
                        cancel_closed = true;
                        continue;
                    }
                }
            }
            event = rx.recv() => event,
        };
        let Some(event) = event else {
            break;
        };
        match event {
            AgentEvent::Token(text) => {
                final_response.push_str(&text);
                let chunk =
                    ContentChunk::new(ContentBlock::Text(TextContent::new(text.to_string())));
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::AgentMessageChunk(chunk),
                );
                if let Err(e) = cx.send_notification(notif) {
                    tracing::warn!("ACP failed to send token notification: {}", e);
                }
            }
            AgentEvent::Reasoning(text) => {
                let chunk =
                    ContentChunk::new(ContentBlock::Text(TextContent::new(text.to_string())));
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::AgentThoughtChunk(chunk),
                );
                if let Err(e) = cx.send_notification(notif) {
                    tracing::warn!("ACP failed to send reasoning notification: {}", e);
                }
            }
            AgentEvent::ToolCall {
                call_id: event_id,
                name,
                args,
            } => {
                let id = ToolCallId::new(uuid::Uuid::new_v4().to_string());
                tool_call_ids.insert(event_id, id.clone());
                let args_str = args.to_string();
                #[cfg(feature = "mcp")]
                let title = mcp_tool_titles
                    .get(name.as_str())
                    .cloned()
                    .unwrap_or_else(|| name.to_string());
                #[cfg(not(feature = "mcp"))]
                let title = name.to_string();
                let tool_call = ToolCall::new(id.clone(), title)
                    .raw_input(serde_json::from_str(&args_str).ok());
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::ToolCall(tool_call),
                );
                if let Err(e) = cx.send_notification(notif) {
                    tracing::warn!("ACP failed to send tool call notification: {}", e);
                }
            }
            AgentEvent::SubagentToolCall { name, args } => {
                // Announce-only: subagent calls carry no correlating id, so
                // they never receive a ToolCallUpdate. (Previously they
                // hijacked the single pending slot, so the enclosing `task`
                // call's result got attached to the subagent's entry.)
                // Announced as already Completed, since nothing will ever
                // update it out of the default Pending status.
                let id = ToolCallId::new(uuid::Uuid::new_v4().to_string());
                let args_str = args.to_string();
                let tool_call = ToolCall::new(id.clone(), format!("[subagent] {}", name))
                    .status(ToolCallStatus::Completed)
                    .raw_input(serde_json::from_str(&args_str).ok());
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::ToolCall(tool_call),
                );
                if let Err(e) = cx.send_notification(notif) {
                    tracing::warn!("ACP failed to send subagent tool call notification: {}", e);
                }
            }
            AgentEvent::ToolResult {
                call_id: event_id,
                output,
                ..
            } => {
                // No announced ToolCall to update: an update carrying a
                // ToolCallId the client was never told about is worse than
                // silence, so drop it.
                let Some(id) = tool_call_ids.remove(&event_id) else {
                    tracing::warn!(
                        "ACP tool result with no announced tool call (id={}); \
                         skipping update",
                        event_id.escape_debug(),
                    );
                    continue;
                };
                let fields = ToolCallUpdateFields::new()
                    .status(ToolCallStatus::Completed)
                    .content(vec![ToolCallContent::from(ContentBlock::Text(
                        TextContent::new(output.to_string()),
                    ))]);
                let update = ToolCallUpdate::new(id, fields);
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::ToolCallUpdate(update),
                );
                if let Err(e) = cx.send_notification(notif) {
                    tracing::warn!("ACP failed to send tool result notification: {}", e);
                }
            }
            AgentEvent::Retrying { attempt, max } => {
                // ACP has no status bar, so surface the retry as an agent
                // thought. This keeps the client from going silent during the
                // backoff delay and mirrors how `Reasoning` is forwarded.
                let text = format!("retrying... ({}/{})", attempt, max);
                let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::AgentThoughtChunk(chunk),
                );
                if let Err(e) = cx.send_notification(notif) {
                    tracing::warn!("ACP failed to send retry notification: {}", e);
                }
            }
            AgentEvent::CompletionCall { .. } => {
                // Mid-stream provider usage; ACP has no status bar to update, so
                // there is nothing to surface for this event.
            }
            AgentEvent::Done { response, .. } => {
                final_response = response.to_string();
                break;
            }
            AgentEvent::Error(err) => {
                // Surface the error to the client instead of silently
                // reporting EndTurn.
                let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(format!(
                    "[error: {}]",
                    err
                ))));
                let notif = SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::AgentMessageChunk(chunk),
                );
                let _ = cx.send_notification(notif);
                // The turn produced no answer: roll its prompt back before
                // answering, so the client's next prompt sees clean history.
                abort.abort();
                finish_turn(state, &session_id, turn_id, None).await;
                let _ = responder.respond(PromptResponse::new(StopReason::Refusal));
                return Ok(());
            }
        }
    }

    if cancelled {
        // The partial answer was already streamed to the client, but recording
        // it would leave a truncated assistant turn in the history; the prompt
        // is rolled back too, so the turn leaves no trace.
        finish_turn(state, &session_id, turn_id, None).await;
        let _ = responder.respond(PromptResponse::new(StopReason::Cancelled));
        return Ok(());
    }

    // Record the answer (or roll the prompt back if there was none) before
    // responding, so a follow-up prompt never races the bookkeeping.
    finish_turn(state, &session_id, turn_id, Some(&final_response)).await;

    let _ = responder.respond(PromptResponse::new(StopReason::EndTurn));
    Ok(())
}

/// End turn `turn_id` of `session_id`, if the session still exists.
async fn finish_turn(
    state: &AcpState,
    session_id: &SessionId,
    turn_id: u64,
    response: Option<&str>,
) {
    let mut sessions = state.sessions.lock().await;
    if let Some(sess) = sessions.get_mut(session_id) {
        sess.finish_turn(turn_id, response);
        if response.is_some_and(|r| !r.is_empty()) {
            persist_session(state, session_id, sess);
        }
    }
}

/// Store the plain-text transcript so `session/load` and `session/list` find
/// it after a restart. Tool calls are deliberately not stored: a resumed
/// session never replays side-effecting tools. Failures are logged only.
fn persist_session(state: &AcpState, session_id: &SessionId, sess: &SessionState) {
    let id = session_id.to_string();
    if validate_session_id(&id).is_err() {
        return;
    }
    let mut stored = Session::new(
        state.cfg.provider.as_deref().unwrap_or(""),
        state.cfg.model.as_deref().unwrap_or(""),
        state.cfg.context_window.unwrap_or(0),
        "",
    );
    stored.id = id.as_str().into();
    stored.working_dir = sess.cwd.to_string_lossy().as_ref().into();
    if let Some(prev) = crate::session::storage::find_sessions_by_prefix(&id)
        .ok()
        .and_then(|v| v.into_iter().find(|s| s.id == id.as_str()))
    {
        stored.created_at = prev.created_at;
        stored.name = prev.name;
    }
    if stored.name.is_empty()
        && let Some((_, first)) = sess
            .transcript
            .iter()
            .find(|(r, _)| *r == MessageRole::User)
    {
        // The first user message titles the conversation in session/list.
        let title: String = first
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(60)
            .collect();
        stored.name = title.as_str().into();
    }
    for (role, text) in &sess.transcript {
        stored.add_message(*role, text);
    }
    if let Err(e) = crate::session::storage::save_session(&stored) {
        tracing::warn!("ACP session {id} not saved: {e}");
    }
}

// --- Permission ---

/// Ask the client to approve `req.tool`. Denies on any failure: the ACP
/// round-trip can only narrow what the checker already allowed, never widen it.
async fn request_client_permission(
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    req: &AskRequest,
) -> UserDecision {
    let options = vec![
        PermissionOption::new(
            OPTION_ALLOW_ONCE,
            "Allow once",
            PermissionOptionKind::AllowOnce,
        ),
        PermissionOption::new(
            OPTION_ALLOW_ALWAYS,
            "Allow always",
            PermissionOptionKind::AllowAlways,
        ),
        PermissionOption::new(OPTION_REJECT, "Reject", PermissionOptionKind::RejectOnce),
    ];
    // The tool call is described in full rather than referenced by id: the
    // announced ToolCall lives in the run's event loop, while this runs in its
    // own task, and a client that does not know the id needs the title anyway.
    let fields = ToolCallUpdateFields::new()
        .title(format!("{}: {}", req.tool, req.input))
        .kind(Some(tool_kind(&req.tool)))
        .raw_input(serde_json::from_str(&req.input).ok());
    let tool_call = ToolCallUpdate::new(ToolCallId::new(uuid::Uuid::new_v4().to_string()), fields);
    let request = RequestPermissionRequest::new(session_id.clone(), tool_call, options);

    match cx.send_request(request).block_task().await {
        Ok(response) => permission_decision(&response.outcome, &req.tool, &req.input),
        Err(e) => {
            tracing::warn!(
                "ACP permission request for {} failed ({}); denying",
                req.tool,
                e
            );
            UserDecision::Deny
        }
    }
}

/// The session's permission checker, or `None` when nothing needs checking
/// (no tools, or `--dangerously-skip-permissions`). Built once per session and
/// kept in its [`SessionState`], so "allow always" rules persist across turns.
fn build_acp_checker(state: &AcpState) -> Option<PermCheck> {
    use std::sync::Mutex as StdMutex;

    let no_tools = state.cli.resolve_no_tools(&state.cfg);
    if no_tools || state.cli.dangerously_skip_permissions {
        return None;
    }

    let perm_config = state.cfg.build_permission_config();

    let mode = resolve_acp_mode(&state.cli, &state.cfg);
    let permission_modes = state.cfg.permission_modes.clone();
    #[allow(unused_mut)]
    let mut checker = PermissionChecker::new(&perm_config, mode, None, permission_modes);
    #[cfg(feature = "mcp")]
    if matches!(mode, SecurityMode::Standard | SecurityMode::Yolo) {
        checker.set_allow_all_mcp_calls(true);
    }
    Some(Arc::new(StdMutex::new(checker)))
}

/// Forward this turn's `Ask` verdicts to the client. Per turn, because the
/// forwarding task holds the turn's connection handle.
fn spawn_acp_asker(cx: &ConnectionTo<Client>, session_id: &SessionId) -> AskSender {
    let (ask_tx, mut ask_rx) = tokio::sync::mpsc::channel::<AskRequest>(64);
    // There is no terminal to prompt in: the client is the one that asks the
    // user, over `session/request_permission`.
    let cx = cx.clone();
    let session_id = session_id.clone();
    tokio::spawn(async move {
        while let Some(req) = ask_rx.recv().await {
            let decision = request_client_permission(&cx, &session_id, &req).await;
            tracing::debug!("ACP permission for {} resolved to {:?}", req.tool, decision);
            if req.reply.send(decision).is_err() {
                // The tool stopped waiting: its turn was cancelled or aborted.
                tracing::debug!("ACP permission answer dropped: tool no longer waiting");
            }
        }
    });
    ask_tx
}

// --- Cancellation ---

async fn handle_cancel(
    notif: CancelNotification,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    let mut sessions = state.sessions.lock().await;
    if let Some(sess) = sessions.get_mut(&notif.session_id)
        && sess.cancel()
    {
        tracing::info!("ACP cancel: session {}", notif.session_id);
        return Ok(());
    }
    // Cancelling a turn that already finished is a no-op, not an error.
    tracing::debug!(
        "ACP cancel for session {} with no turn in flight",
        notif.session_id
    );
    Ok(())
}

// --- Session lifecycle ---

/// Replay a stored conversation to the client as `session/update`
/// notifications, which is what `session/load` is required to do.
fn replay_transcript(
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    transcript: &[TranscriptEntry],
) {
    for (role, text) in transcript {
        let block = ContentBlock::Text(TextContent::new(text.clone()));
        let update = match role {
            MessageRole::User => SessionUpdate::UserMessageChunk(ContentChunk::new(block)),
            _ => SessionUpdate::AgentMessageChunk(ContentChunk::new(block)),
        };
        let notif = SessionNotification::new(session_id.clone(), update);
        if let Err(e) = cx.send_notification(notif) {
            tracing::warn!("ACP failed to replay session history: {}", e);
            return;
        }
    }
}

fn session_not_found(session_id: &SessionId) -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(-32602, format!("unknown session: {}", session_id))
}

async fn handle_load_session(
    req: LoadSessionRequest,
    responder: Responder<LoadSessionResponse>,
    cx: ConnectionTo<Client>,
    state: Arc<AcpState>,
) -> Result<(), agent_client_protocol::Error> {
    let session_id = req.session_id.clone();
    if let Err(e) = check_session_id(&session_id) {
        return responder.respond_with_error(e);
    }
    tracing::info!(
        "ACP load session: {} (cwd: {}, mcp_servers: {})",
        session_id,
        req.cwd.display(),
        req.mcp_servers.len(),
    );

    // A session created by this process is newer than anything on disk; replay
    // it from memory rather than re-reading a file that may not exist.
    {
        let sessions = state.sessions.lock().await;
        if let Some(sess) = sessions.get(&session_id) {
            replay_transcript(&cx, &session_id, &sess.transcript);
            return responder.respond(LoadSessionResponse::new());
        }
    }

    let id = session_id.to_string();
    let stored = match crate::session::storage::find_sessions_by_prefix(&id) {
        Ok(found) => found.into_iter().find(|s| s.id.as_str() == id),
        Err(e) => {
            return responder.respond_with_error(agent_client_protocol::Error::new(
                -32603,
                format!("session lookup: {e}"),
            ));
        }
    };
    let Some(stored) = stored else {
        return responder.respond_with_error(session_not_found(&session_id));
    };

    let transcript = transcript_from_session(&stored);
    replay_transcript(&cx, &session_id, &transcript);

    #[cfg(feature = "mcp")]
    let (mcp_manager, mcp_tool_titles) = connect_acp_mcp(&state.cfg, &req.mcp_servers).await;

    #[cfg(feature = "mcp")]
    let mut session_state = SessionState::new(
        crate::agent::runner::convert_history(&stored),
        transcript,
        req.cwd.clone(),
    );
    #[cfg(feature = "mcp")]
    {
        session_state.mcp_manager = mcp_manager;
        session_state.mcp_tool_titles = mcp_tool_titles;
    }
    #[cfg(not(feature = "mcp"))]
    let session_state = SessionState::new(
        crate::agent::runner::convert_history(&stored),
        transcript,
        req.cwd.clone(),
    );

    if !insert_loaded_session(
        &mut *state.sessions.lock().await,
        session_id.clone(),
        session_state,
    ) {
        tracing::debug!("ACP load session {}: already live, keeping it", session_id);
    }

    responder.respond(LoadSessionResponse::new())
}

async fn handle_list_sessions(
    req: ListSessionsRequest,
    responder: Responder<ListSessionsResponse>,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    let fallback_cwd = req
        .cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));

    let mut infos: Vec<SessionInfo> = Vec::new();
    // Stored sessions carry title and update time; live ones add what is not on disk yet.
    let stored = crate::session::storage::find_recent_sessions(LIST_LIMIT)
        .map_err(|e| agent_client_protocol::Error::new(-32603, format!("session list: {e}")))?;
    for session in &stored {
        if stored_session_matches_cwd(session, req.cwd.as_deref()) {
            infos.push(session_info(session, &fallback_cwd));
        }
    }
    {
        let sessions = state.sessions.lock().await;
        for (id, sess) in sessions.iter() {
            if req.cwd.as_ref().is_some_and(|cwd| cwd != &sess.cwd) {
                continue;
            }
            if !infos.iter().any(|i| &i.session_id == id) {
                infos.push(SessionInfo::new(id.clone(), sess.cwd.clone()));
            }
        }
    }

    responder.respond(ListSessionsResponse::new(infos))
}

async fn handle_close_session(
    req: CloseSessionRequest,
    responder: Responder<CloseSessionResponse>,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    tracing::info!("ACP close session: {}", req.session_id);
    remove_session(state, &req.session_id).await;
    responder.respond(CloseSessionResponse::new())
}

/// Drop a session from memory, aborting its running turn first. The cancel is
/// explicit: the turn only stops on a sent cancel, not on a dropped sender.
async fn remove_session(state: &AcpState, session_id: &SessionId) {
    if let Some(mut sess) = state.sessions.lock().await.remove(session_id) {
        sess.cancel();
    }
}

async fn handle_delete_session(
    req: DeleteSessionRequest,
    responder: Responder<DeleteSessionResponse>,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    // The id becomes a file name: refuse anything that could leave the
    // sessions directory (`../../project/package` would delete package.json).
    if let Err(e) = check_session_id(&req.session_id) {
        return responder.respond_with_error(e);
    }
    let id = req.session_id.to_string();
    tracing::info!("ACP delete session: {}", id);
    remove_session(state, &req.session_id).await;
    if let Err(e) = crate::session::storage::delete_session(&id) {
        return responder.respond_with_error(agent_client_protocol::Error::new(
            -32603,
            format!("session delete: {e}"),
        ));
    }
    responder.respond(DeleteSessionResponse::new())
}

pub(crate) fn resolve_acp_mode(cli: &Cli, cfg: &Config) -> SecurityMode {
    if cli.dangerously_skip_permissions {
        SecurityMode::Standard
    } else if cli.yolo || cfg.yolo.unwrap_or(false) {
        SecurityMode::Yolo
    } else if cli.accept_all || cfg.accept_all.unwrap_or(false) {
        SecurityMode::Standard
    } else if cli.read_only {
        // Same precedence as the TUI's `resolve_mode`: without these two
        // arms `--read-only`/`--guarded` were silently ignored over ACP and
        // the agent ran in Standard mode.
        SecurityMode::ReadOnly
    } else if cli.guarded {
        SecurityMode::Guarded
    } else if cli.restrictive || cfg.restrictive.unwrap_or(false) {
        SecurityMode::Restrictive
    } else if let Some(m) = &cfg.default_permission_mode {
        match m.as_str() {
            "yolo" => SecurityMode::Yolo,
            "accept" | "standard" => SecurityMode::Standard,
            "guarded" => SecurityMode::Guarded,
            "readonly" => SecurityMode::ReadOnly,
            "restrictive" => SecurityMode::Restrictive,
            _ => SecurityMode::Standard,
        }
    } else {
        SecurityMode::Standard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_session() -> SessionState {
        SessionState::new(Vec::new(), Vec::new(), PathBuf::new())
    }

    /// Run one complete turn that the model answers with `response`.
    fn answered_turn(session: &mut SessionState, prompt: &str, response: &str) -> Vec<Message> {
        let turn = session.begin_turn(prompt).expect("no turn in flight");
        session.finish_turn(turn.id, Some(response));
        turn.history
    }

    #[test]
    fn later_turns_receive_the_earlier_conversation() {
        let mut session = empty_session();

        assert!(answered_turn(&mut session, "Step 1", "acknowledged").is_empty());

        let history = answered_turn(&mut session, "Step 2", "created utils.py");
        assert_eq!(
            history,
            vec![Message::user("Step 1"), Message::assistant("acknowledged"),]
        );

        let history = session.begin_turn("Step 3").unwrap().history;
        assert_eq!(
            history,
            vec![
                Message::user("Step 1"),
                Message::assistant("acknowledged"),
                Message::user("Step 2"),
                Message::assistant("created utils.py"),
            ]
        );
    }

    #[test]
    fn empty_assistant_response_rolls_the_prompt_back() {
        let mut session = empty_session();

        answered_turn(&mut session, "hello", "");

        assert!(session.begin_turn("second").unwrap().history.is_empty());
        assert_eq!(
            session.transcript,
            vec![(MessageRole::User, "second".to_string())]
        );
    }

    #[test]
    fn cancelled_turn_leaves_no_trace_in_the_history() {
        let mut session = empty_session();
        answered_turn(&mut session, "first", "reply");

        let turn = session.begin_turn("long task").unwrap();
        assert!(session.cancel());
        // run_prompt sees the cancel and ends the turn without an answer.
        session.finish_turn(turn.id, None);

        let history = session.begin_turn("next").unwrap().history;
        assert_eq!(
            history,
            vec![Message::user("first"), Message::assistant("reply")]
        );
        assert_eq!(
            session.transcript,
            vec![
                (MessageRole::User, "first".to_string()),
                (MessageRole::Assistant, "reply".to_string()),
                (MessageRole::User, "next".to_string()),
            ]
        );
    }

    #[test]
    fn errored_turn_does_not_leave_two_user_messages_in_a_row() {
        let mut session = empty_session();
        let turn = session.begin_turn("fails").unwrap();
        session.finish_turn(turn.id, None);

        let turn = session.begin_turn("retry").unwrap();
        assert!(turn.history.is_empty());
        session.finish_turn(turn.id, Some("ok"));
        assert_eq!(
            session.messages,
            vec![Message::user("retry"), Message::assistant("ok")]
        );
    }

    #[test]
    fn a_second_prompt_is_refused_while_one_is_running() {
        let mut session = empty_session();
        let mut first = session.begin_turn("first").unwrap();

        assert!(matches!(session.begin_turn("second"), Err(TurnInProgress)));
        // The refused prompt must not cancel the running one, nor be recorded.
        assert_eq!(
            first.cancel_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        assert_eq!(session.messages, vec![Message::user("first")]);

        session.finish_turn(first.id, Some("done"));
        assert!(session.begin_turn("second").is_ok());
    }

    #[test]
    fn a_cancelled_turn_blocks_new_prompts_until_it_has_finished() {
        let mut session = empty_session();
        let turn = session.begin_turn("first").unwrap();
        assert!(session.cancel());

        assert!(session.begin_turn("second").is_err());
        session.finish_turn(turn.id, None);
        assert!(session.begin_turn("second").is_ok());
    }

    #[test]
    fn a_stale_turn_cannot_finish_a_newer_one() {
        let mut session = empty_session();
        let old = session.begin_turn("old").unwrap();
        session.finish_turn(old.id, Some("a"));
        let new = session.begin_turn("new").unwrap();

        session.finish_turn(old.id, None);
        assert_eq!(session.pending.map(|p| p.id), Some(new.id));
        assert_eq!(session.messages.len(), 3);
    }

    #[test]
    fn cancel_stops_the_turn_in_flight() {
        let mut session = empty_session();
        let mut turn = session.begin_turn("long task").unwrap();

        assert!(session.cancel());
        assert_eq!(turn.cancel_rx.try_recv(), Ok(()));
    }

    #[test]
    fn cancel_with_no_turn_in_flight_is_a_no_op() {
        let mut session = empty_session();

        assert!(!session.cancel());
    }

    #[test]
    fn cancel_after_the_turn_ended_is_a_no_op() {
        let mut session = empty_session();
        let turn = session.begin_turn("quick task").unwrap();
        // The turn finishing drops the receiver.
        drop(turn.cancel_rx);

        assert!(!session.cancel());
    }

    #[test]
    fn transcript_keeps_user_and_assistant_turns_in_order() {
        let mut session = empty_session();
        answered_turn(&mut session, "first", "reply");

        assert_eq!(
            session.transcript,
            vec![
                (MessageRole::User, "first".to_string()),
                (MessageRole::Assistant, "reply".to_string()),
            ]
        );
    }

    #[test]
    fn the_permission_checker_is_reused_across_turns() {
        use crate::permission::PermissionConfigs;

        let mut session = empty_session();
        let build = || {
            Some(Arc::new(std::sync::Mutex::new(PermissionChecker::new(
                &PermissionConfigs::default(),
                SecurityMode::Standard,
                None,
                None,
            ))) as PermCheck)
        };
        let first = session.permission_checker(build).unwrap();
        let second = session
            .permission_checker(|| panic!("must not rebuild"))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn stored_transcript_skips_tool_records() {
        let mut stored = Session::new("openai", "gpt", 1000, "work");
        stored.add_message(MessageRole::User, "do it");
        stored.add_message(MessageRole::ToolCall, "[bash]: ls");
        stored.add_message(MessageRole::Assistant, "done");

        assert_eq!(
            transcript_from_session(&stored),
            vec![
                (MessageRole::User, "do it".to_string()),
                (MessageRole::Assistant, "done".to_string()),
            ]
        );
    }

    #[test]
    fn session_info_reports_the_stored_cwd_and_name() {
        let mut stored = Session::new("openai", "gpt", 1000, "refactor");
        stored.working_dir = CompactString::new("/tmp/project");

        let info = session_info(&stored, Path::new("/fallback"));
        assert_eq!(info.session_id.to_string(), stored.id.to_string());
        assert_eq!(info.cwd, PathBuf::from("/tmp/project"));
        assert_eq!(info.title.as_deref(), Some("refactor"));
    }

    #[test]
    fn session_info_falls_back_for_sessions_without_a_working_dir() {
        let mut stored = Session::new("openai", "gpt", 1000, "refactor");
        stored.working_dir = CompactString::default();

        let info = session_info(&stored, Path::new("/fallback"));
        assert_eq!(info.cwd, PathBuf::from("/fallback"));
    }

    #[test]
    fn permission_decision_maps_the_offered_options() {
        let selected = |id: &str| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_string()))
        };

        assert!(matches!(
            permission_decision(&selected(OPTION_ALLOW_ONCE), "bash", "ls"),
            UserDecision::AllowOnce
        ));
        assert!(matches!(
            permission_decision(&selected(OPTION_ALLOW_ALWAYS), "bash", "ls"),
            UserDecision::AllowAlways(_)
        ));
        assert!(matches!(
            permission_decision(&selected(OPTION_REJECT), "bash", "ls"),
            UserDecision::Deny
        ));
    }

    #[test]
    fn permission_decision_denies_cancelled_and_unknown_answers() {
        assert!(matches!(
            permission_decision(&RequestPermissionOutcome::Cancelled, "bash", "ls"),
            UserDecision::Deny
        ));
        assert!(matches!(
            permission_decision(
                &RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                    "invented-option".to_string()
                )),
                "bash",
                "ls"
            ),
            UserDecision::Deny
        ));
    }

    #[test]
    fn tool_kinds_match_the_tool_names() {
        assert_eq!(tool_kind("read"), ToolKind::Read);
        assert_eq!(tool_kind("edit"), ToolKind::Edit);
        assert_eq!(tool_kind("bash"), ToolKind::Execute);
        assert_eq!(tool_kind("grep"), ToolKind::Search);
        assert_eq!(tool_kind("todo"), ToolKind::Think);
        assert_eq!(tool_kind("task"), ToolKind::Other);
    }

    #[test]
    fn turn_ids_are_unique_across_sessions() {
        // A closed-and-reloaded session is a fresh SessionState; its first
        // turn must not share an id with the old state's still-running turn.
        let mut old = empty_session();
        let mut reloaded = empty_session();
        let a = old.begin_turn("a").unwrap();
        let b = reloaded.begin_turn("b").unwrap();
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn a_turn_from_a_closed_session_cannot_finish_the_reloaded_one() {
        let mut old = empty_session();
        let stale = old.begin_turn("old prompt").unwrap();
        // session/close + session/load: a brand-new state for the same id.
        drop(old);
        let mut reloaded = empty_session();
        let fresh = reloaded.begin_turn("new prompt").unwrap();

        // The old run_prompt now reports its (cancelled) end.
        reloaded.finish_turn(stale.id, None);

        assert_eq!(reloaded.pending.map(|p| p.id), Some(fresh.id));
        assert_eq!(reloaded.messages, vec![Message::user("new prompt")]);
        assert!(reloaded.begin_turn("third").is_err());
    }

    #[test]
    fn finish_without_a_pending_turn_is_ignored() {
        let mut session = empty_session();
        answered_turn(&mut session, "q", "a");
        session.finish_turn(9999, Some("ghost"));
        assert_eq!(session.messages.len(), 2);
    }

    #[test]
    fn finishing_a_turn_releases_its_cancel_sender() {
        let mut session = empty_session();
        let turn = session.begin_turn("q").unwrap();
        session.finish_turn(turn.id, Some("a"));
        assert!(session.cancel_tx.is_none());
        assert!(!session.cancel());
    }

    #[test]
    fn a_second_cancel_is_a_no_op() {
        let mut session = empty_session();
        let _turn = session.begin_turn("q").unwrap();
        assert!(session.cancel());
        assert!(!session.cancel());
    }

    #[test]
    fn a_failed_permission_build_is_retried_next_turn() {
        use crate::permission::PermissionConfigs;

        let mut session = empty_session();
        assert!(session.permission_checker(|| None).is_none());
        let built = session.permission_checker(|| {
            Some(Arc::new(std::sync::Mutex::new(PermissionChecker::new(
                &PermissionConfigs::default(),
                SecurityMode::Standard,
                None,
                None,
            ))) as PermCheck)
        });
        assert!(built.is_some());
    }

    fn text(s: &str) -> ContentBlock {
        ContentBlock::Text(TextContent::new(s.to_string()))
    }

    #[test]
    fn prompt_text_joins_text_blocks() {
        assert_eq!(
            prompt_text(&[text("one"), text("two")]).as_deref(),
            Some("one\ntwo")
        );
    }

    #[test]
    fn prompt_text_rejects_prompts_without_text() {
        assert_eq!(prompt_text(&[]), None);
        assert_eq!(prompt_text(&[text(""), text("  \n\t")]), None);
    }

    #[test]
    fn prompt_text_skips_non_text_blocks() {
        let image = ContentBlock::Image(ImageContent::new("AAAA", "image/png"));
        assert_eq!(prompt_text(std::slice::from_ref(&image)), None);
        assert_eq!(
            prompt_text(&[image, text("describe")]).as_deref(),
            Some("describe")
        );
    }

    #[test]
    fn stored_sessions_match_the_cwd_filter_exactly() {
        let mut stored = Session::new("openai", "gpt", 1000, "s");
        stored.working_dir = CompactString::new("/work/a");

        assert!(stored_session_matches_cwd(&stored, None));
        assert!(stored_session_matches_cwd(
            &stored,
            Some(Path::new("/work/a"))
        ));
        assert!(!stored_session_matches_cwd(
            &stored,
            Some(Path::new("/work/b"))
        ));
    }

    #[test]
    fn sessions_without_a_cwd_do_not_match_a_cwd_filter() {
        // They used to be given the filter's own cwd as fallback, and so
        // showed up under every directory a client asked about.
        let mut stored = Session::new("openai", "gpt", 1000, "s");
        stored.working_dir = CompactString::default();

        assert!(stored_session_matches_cwd(&stored, None));
        assert!(!stored_session_matches_cwd(
            &stored,
            Some(Path::new("/work/a"))
        ));
    }

    #[test]
    fn loading_a_session_never_replaces_a_live_one() {
        let id = SessionId::new("abc");
        let mut sessions = HashMap::new();
        assert!(insert_loaded_session(
            &mut sessions,
            id.clone(),
            empty_session()
        ));

        // A turn starts on the live session...
        let mut turn = sessions.get_mut(&id).unwrap().begin_turn("q").unwrap();
        // ...while a concurrent load of the same id finishes.
        assert!(!insert_loaded_session(
            &mut sessions,
            id.clone(),
            empty_session()
        ));

        let live = sessions.get_mut(&id).unwrap();
        assert_eq!(live.pending.map(|p| p.id), Some(turn.id));
        assert!(live.cancel());
        assert_eq!(turn.cancel_rx.try_recv(), Ok(()));
    }

    #[test]
    fn tool_kinds_cover_every_builtin_tool() {
        assert_eq!(tool_kind("write"), ToolKind::Edit);
        assert_eq!(tool_kind("find_files"), ToolKind::Search);
        assert_eq!(tool_kind("list_dir"), ToolKind::Search);
        assert_eq!(tool_kind("mcp__x__y"), ToolKind::Other);
    }
}
