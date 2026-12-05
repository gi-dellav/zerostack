pub mod config;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
use crate::context::ContextFiles;
use crate::event::AgentEvent;
use crate::permission::SecurityMode;
use crate::permission::ask::{AskRequest, AskSender, UserDecision};
use crate::permission::checker::{PermCheck, PermissionChecker};
use crate::sandbox::{SandboxSettings, SandboxSetup};
use crate::session::{MessageRole, Session};

const AGENT_VERSION: &str = "1.0.5";

/// How many stored sessions `session/list` reports at most.
const LIST_LIMIT: usize = 100;

/// The three options every permission request offers. The ids are fixed
/// strings so the client's answer maps back onto a [`UserDecision`] without
/// guessing at labels.
const OPTION_ALLOW_ONCE: &str = "allow-once";
const OPTION_ALLOW_ALWAYS: &str = "allow-always";
const OPTION_REJECT: &str = "reject";

/// One replayed transcript entry, kept alongside the rig history because rig
/// messages cannot be turned back into text without unwrapping every content
/// block — and `session/load` has to replay the conversation verbatim.
type TranscriptEntry = (MessageRole, String);

struct SessionState {
    messages: Vec<Message>,
    transcript: Vec<TranscriptEntry>,
    cwd: PathBuf,
    /// Fires the in-flight turn's cancellation. `None` once the turn has been
    /// cancelled or has finished.
    cancel_tx: Option<oneshot::Sender<()>>,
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
    /// The returned receiver fires when the client sends `session/cancel`.
    fn begin_turn(&mut self, prompt: &str) -> (Vec<Message>, oneshot::Receiver<()>) {
        let history = self.messages.clone();
        self.messages.push(Message::user(prompt.to_string()));
        self.transcript
            .push((MessageRole::User, prompt.to_string()));
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.cancel_tx = Some(cancel_tx);
        (history, cancel_rx)
    }

    fn record_assistant_response(&mut self, response: &str) {
        if !response.is_empty() {
            self.messages.push(Message::assistant(response.to_string()));
            self.transcript
                .push((MessageRole::Assistant, response.to_string()));
        }
    }

    /// Ask the in-flight turn to stop. Returns whether one was running: a
    /// finished turn's receiver is gone, so `send` fails and nothing happens.
    fn cancel(&mut self) -> bool {
        self.cancel_tx.take().is_some_and(|tx| tx.send(()).is_ok())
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
    let manager = match tokio::time::timeout(
        std::time::Duration::from_secs(15),
        crate::extras::mcp::McpClientManager::connect_all(&configs),
    )
    .await
    {
        Ok(m) => m,
        Err(_) => {
            tracing::warn!("ACP MCP connect timed out after 15s");
            return (None, Arc::new(HashMap::new()));
        }
    };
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

struct TcpTransport {
    host: String,
    port: u16,
}

impl<Counterpart: Role> ConnectTo<Counterpart> for TcpTransport {
    async fn connect_to(
        self,
        client: impl ConnectTo<Counterpart::Counterpart>,
    ) -> Result<(), agent_client_protocol::Error> {
        use std::net::TcpListener;

        let addr = format!("{}:{}", self.host, self.port);
        let listener = TcpListener::bind(&addr).map_err(|e| {
            agent_client_protocol::Error::internal_error().data(format!("TCP bind {}: {}", addr, e))
        })?;

        tracing::info!("ACP TCP listening on {}", addr);

        let (stream, peer_addr) = listener.accept().map_err(|e| {
            agent_client_protocol::Error::internal_error().data(format!("TCP accept: {}", e))
        })?;

        tracing::info!("ACP client connected from {}", peer_addr);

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
    let transport_mode = if cli.acp_host.is_some() {
        "tcp"
    } else {
        "stdio"
    };
    tracing::info!("ACP server starting: transport={}", transport_mode);

    // Extract transport config before moving cli into Arc
    let acp_host = cli.acp_host.clone();
    let acp_port = cli.acp_port;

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

    // Choose transport: TCP if host is set, otherwise stdio
    if let Some(host) = acp_host {
        let port = acp_port.unwrap_or(7243);
        builder
            .connect_to(TcpTransport { host, port })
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

    let prompt_text = req
        .prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    // Snapshot the prior turns for the runner, then record this prompt. The
    // prompt itself travels separately, so it must not also be in `history`
    // (providers reject two consecutive user messages).
    let mut sessions = state.sessions.lock().await;
    let sess = sessions
        .entry(session_id.clone())
        .or_insert_with(|| SessionState::new(Vec::new(), Vec::new(), PathBuf::new()));
    let (history, cancel_rx) = sess.begin_turn(&prompt_text);
    #[cfg(feature = "mcp")]
    let mcp_manager = sess.mcp_manager.clone();
    #[cfg(feature = "mcp")]
    let mcp_tool_titles = sess.mcp_tool_titles.clone();
    drop(sessions);

    cx.spawn({
        let cx = cx.clone();
        async move {
            run_prompt(
                &state,
                &prompt_text,
                history,
                session_id,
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
    })
}

// --- Prompt Execution ---

#[allow(clippy::too_many_arguments)]
async fn run_prompt(
    state: &AcpState,
    prompt_text: &str,
    history: Vec<Message>,
    session_id: SessionId,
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

    let client = crate::provider::create_client(
        &provider_str,
        None,
        &state.cfg.custom_providers_map(),
        state.cfg.api_keys.as_ref(),
    )
    .map_err(|e| agent_client_protocol::Error::new(-32603, e.to_string()))?;

    let model = client.completion_model(model_str.to_string());

    let (permission, ask_tx) = build_acp_permission(state, &cx, &session_id);
    // Warnings are dropped here on purpose: handle_new_session already logged
    // them once for this session.
    let sandbox = sandbox_setup(state).sandbox;

    let temperature = crate::config::resolve_temperature(&state.cli, &state.cfg, &model_str);
    let extra_body = crate::config::resolve_extra_body(&state.cfg, &model_str);
    #[cfg(feature = "mcp")]
    let turn_cli = effective_acp_cli(&state.cli, &state.cfg, &mcp_tool_titles);
    #[cfg(not(feature = "mcp"))]
    let turn_cli = state.cli.clone();
    let agent = crate::provider::build_agent(
        model,
        crate::agent::builder::AgentBuild {
            cli: &turn_cli,
            cfg: &state.cfg,
            context: &state.context,
            permission,
            ask_tx,
            sandbox,
            reasoning_enabled: false,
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

    loop {
        let event = tokio::select! {
            // `session/cancel` from the client. Per the protocol the turn ends
            // with the `cancelled` stop reason, and the partial response is
            // not recorded in the history.
            _ = &mut cancel_rx => {
                abort.abort();
                cancelled = true;
                break;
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
                let _ = responder.respond(PromptResponse::new(StopReason::Refusal));
                return Ok(());
            }
        }
    }

    if cancelled {
        // The partial answer was already streamed to the client, but recording
        // it would leave a truncated assistant turn in the history.
        let _ = responder.respond(PromptResponse::new(StopReason::Cancelled));
        return Ok(());
    }

    // Store assistant response in session history
    if !final_response.is_empty() {
        let mut sessions = state.sessions.lock().await;
        if let Some(sess) = sessions.get_mut(&session_id) {
            sess.record_assistant_response(&final_response);
        }
    }

    let _ = responder.respond(PromptResponse::new(StopReason::EndTurn));
    Ok(())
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

fn build_acp_permission(
    state: &AcpState,
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
) -> (Option<PermCheck>, Option<AskSender>) {
    use std::sync::Mutex as StdMutex;

    let no_tools = state.cli.resolve_no_tools(&state.cfg);
    if no_tools || state.cli.dangerously_skip_permissions {
        return (None, None);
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
    let perm: PermCheck = Arc::new(StdMutex::new(checker));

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

    (Some(perm), Some(ask_tx))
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
    let stored = crate::session::storage::find_sessions_by_prefix(&id)
        .map_err(|e| agent_client_protocol::Error::new(-32603, format!("session lookup: {e}")))?
        .into_iter()
        .find(|s| s.id.as_str() == id)
        .ok_or_else(|| session_not_found(&session_id))?;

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

    state
        .sessions
        .lock()
        .await
        .insert(session_id.clone(), session_state);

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
    // Live sessions first: they are not on disk (ACP sessions are in-memory).
    {
        let sessions = state.sessions.lock().await;
        for (id, sess) in sessions.iter() {
            if req.cwd.as_ref().is_some_and(|cwd| cwd != &sess.cwd) {
                continue;
            }
            infos.push(SessionInfo::new(id.clone(), sess.cwd.clone()));
        }
    }

    let stored = crate::session::storage::find_recent_sessions(LIST_LIMIT)
        .map_err(|e| agent_client_protocol::Error::new(-32603, format!("session list: {e}")))?;
    for session in &stored {
        let info = session_info(session, &fallback_cwd);
        if req.cwd.as_ref().is_some_and(|cwd| cwd != &info.cwd) {
            continue;
        }
        if infos.iter().any(|i| i.session_id == info.session_id) {
            continue;
        }
        infos.push(info);
    }

    responder.respond(ListSessionsResponse::new(infos))
}

async fn handle_close_session(
    req: CloseSessionRequest,
    responder: Responder<CloseSessionResponse>,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    tracing::info!("ACP close session: {}", req.session_id);
    state.sessions.lock().await.remove(&req.session_id);
    responder.respond(CloseSessionResponse::new())
}

async fn handle_delete_session(
    req: DeleteSessionRequest,
    responder: Responder<DeleteSessionResponse>,
    state: &AcpState,
) -> Result<(), agent_client_protocol::Error> {
    let id = req.session_id.to_string();
    tracing::info!("ACP delete session: {}", id);
    state.sessions.lock().await.remove(&req.session_id);
    crate::session::storage::delete_session(&id)
        .map_err(|e| agent_client_protocol::Error::new(-32603, format!("session delete: {e}")))?;
    responder.respond(DeleteSessionResponse::new())
}

pub(crate) fn resolve_acp_mode(cli: &Cli, cfg: &Config) -> SecurityMode {
    if cli.dangerously_skip_permissions {
        SecurityMode::Standard
    } else if cli.yolo || cfg.yolo.unwrap_or(false) {
        SecurityMode::Yolo
    } else if cli.accept_all || cfg.accept_all.unwrap_or(false) {
        SecurityMode::Standard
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

    #[test]
    fn later_turns_receive_the_earlier_conversation() {
        let mut session = empty_session();

        assert!(session.begin_turn("Step 1").0.is_empty());
        session.record_assistant_response("acknowledged");

        let history = session.begin_turn("Step 2").0;
        assert_eq!(
            history,
            vec![Message::user("Step 1"), Message::assistant("acknowledged"),]
        );
        session.record_assistant_response("created utils.py");

        let history = session.begin_turn("Step 3").0;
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
    fn empty_assistant_response_is_not_recorded() {
        let mut session = empty_session();

        session.begin_turn("hello");
        session.record_assistant_response("");

        assert_eq!(session.begin_turn("second").0, vec![Message::user("hello")]);
    }

    #[test]
    fn cancel_stops_the_turn_in_flight() {
        let mut session = empty_session();
        let (_, mut cancel_rx) = session.begin_turn("long task");

        assert!(session.cancel());
        assert_eq!(cancel_rx.try_recv(), Ok(()));
    }

    #[test]
    fn cancel_with_no_turn_in_flight_is_a_no_op() {
        let mut session = empty_session();

        assert!(!session.cancel());
    }

    #[test]
    fn cancel_after_the_turn_ended_is_a_no_op() {
        let mut session = empty_session();
        let (_, cancel_rx) = session.begin_turn("quick task");
        // The turn finishing drops the receiver.
        drop(cancel_rx);

        assert!(!session.cancel());
    }

    #[test]
    fn transcript_keeps_user_and_assistant_turns_in_order() {
        let mut session = empty_session();
        session.begin_turn("first");
        session.record_assistant_response("reply");

        assert_eq!(
            session.transcript,
            vec![
                (MessageRole::User, "first".to_string()),
                (MessageRole::Assistant, "reply".to_string()),
            ]
        );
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
}
