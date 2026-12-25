use compact_str::CompactString;

use crate::agent::builder::AgentBuild;
use crate::agent::runner::MidTurnStop;
use crate::agent::tools;
use crate::cli::Cli;
use crate::config::types::ReasoningLevel;
use crate::config::{self, Config};
use crate::context::{self, ContextFiles};
use crate::extras::status_signals::StatusSignals;
use crate::permission::SecurityMode;
use crate::permission::ask::{AskReceiver, AskSender};
use crate::permission::checker::{PermCheck, PermissionChecker};
use crate::provider::{self, AnyClient};
use crate::sandbox::Sandbox;
use crate::session::{self, MessageRole, PromptRef, Session};

/// Async y/N prompt that does not block the tokio runtime.
/// Uses `spawn_blocking` so `stdin.read_line` runs on the blocking pool.
async fn prompt_yn_async(question: &str) -> anyhow::Result<bool> {
    let q = question.to_string();
    let input = tokio::task::spawn_blocking(move || {
        eprint!("{q}");
        let _ = std::io::Write::flush(&mut std::io::stderr());
        let mut s = String::new();
        std::io::stdin().read_line(&mut s).map(|_| s)
    })
    .await??;
    Ok(matches!(input.trim().to_lowercase().as_str(), "y" | "yes"))
}

#[cfg(feature = "advisor")]
use crate::session::SessionMessage;

// ── Helper functions ─────────────────────────────────────────────────────

/// Regenerate embedded prompts/themes, printing the actual outcome instead
/// of claiming success on failure. Returns true when regeneration succeeded.
fn regen_resource(regen: fn() -> anyhow::Result<()>, what: &str, suffix: &str) -> bool {
    match regen() {
        Ok(()) => {
            eprintln!("{} updated{}.", what, suffix);
            true
        }
        Err(e) => {
            eprintln!("warning: failed to update {}: {}", what.to_lowercase(), e);
            false
        }
    }
}

fn resolve_mode(cli: &Cli, cfg: &Config) -> SecurityMode {
    if cli.yolo || cfg.yolo.unwrap_or(false) {
        SecurityMode::Yolo
    } else if cli.accept_all || cfg.accept_all.unwrap_or(false) {
        SecurityMode::Standard
    } else if cli.read_only {
        SecurityMode::ReadOnly
    } else if cli.guarded {
        SecurityMode::Guarded
    } else if cli.restrictive || cfg.restrictive.unwrap_or(false) {
        SecurityMode::Restrictive
    } else if let Some(m) = &cfg.default_permission_mode {
        match m.as_str() {
            "yolo" => SecurityMode::Yolo,
            "accept" => SecurityMode::Standard,
            "standard" => SecurityMode::Standard,
            "guarded" => SecurityMode::Guarded,
            "readonly" => SecurityMode::ReadOnly,
            "restrictive" => SecurityMode::Restrictive,
            _ => SecurityMode::Standard,
        }
    } else {
        SecurityMode::Standard
    }
}

fn build_permission_checker(
    cli: &Cli,
    cfg: &Config,
) -> (Option<PermCheck>, Option<AskSender>, Option<AskReceiver>) {
    let no_tools = cli.resolve_no_tools(cfg);
    if no_tools {
        return (None, None, None);
    }

    if cli.dangerously_skip_permissions {
        return (None, None, None);
    }

    let perm_config = cfg.build_permission_config();

    let mode = resolve_mode(cli, cfg);
    let permission_modes = cfg.permission_modes.clone();
    let checker = PermissionChecker::new(&perm_config, mode, None, permission_modes);
    let perm: PermCheck = std::sync::Arc::new(std::sync::Mutex::new(checker));

    let (ask_tx, ask_rx) = tokio::sync::mpsc::channel(64);
    (Some(perm), Some(ask_tx), Some(ask_rx))
}

/// Apply the `[prompt_to_model]` mapping at startup before the TUI is
/// available. Updates `provider`, `model`, and `session` fields so the
/// initial agent is built with the correct model.
fn apply_startup_prompt_model(
    prompt_name: &str,
    cfg: &Config,
    provider: &mut CompactString,
    model: &mut CompactString,
    session: &mut Session,
) {
    let qm_name = match cfg.resolve_prompt_model(prompt_name) {
        Some(name) => name,
        None => return,
    };
    let qm = config::quick_models_map_ref(cfg);
    let Some(qmc) = qm.get(qm_name) else {
        return;
    };
    *provider = qmc.provider.clone();
    *model = qmc.model.clone();
    session.model = qmc.model.clone();
    session.provider = qmc.provider.clone();
    session.input_token_cost = qmc.input_token_cost;
    session.output_token_cost = qmc.output_token_cost;
    session.update_context_window(cfg.resolve_context_window(
        &session.provider,
        &session.model,
        qm,
    ));
}

/// Connect configured MCP servers for a headless (`-p`/`--loop`) run. Unlike
/// the TUI (`ui::ensure_mcp_manager`), headless has no alt-screen to protect,
/// so connection failures are printed to stderr instead of staying silent
/// until surfaced by the renderer.
/// The whole connect is bounded by a 10s outer timeout so a wedged server
/// cannot stall `-p` time-to-first-token.
#[cfg(feature = "mcp")]
pub(crate) async fn connect_headless_mcp(
    cfg: &Config,
) -> Option<crate::extras::mcp::McpClientManager> {
    let servers = cfg.mcp_servers.as_ref()?;
    if servers.is_empty() {
        return None;
    }
    let manager = match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::extras::mcp::McpClientManager::connect_all(servers),
    )
    .await
    {
        Ok(m) => m,
        Err(_) => {
            eprintln!("MCP connect timed out after 10s (servers may be unreachable)");
            return None;
        }
    };
    for notice in &manager.notices {
        eprintln!("{}", notice);
    }
    Some(manager)
}

// ── Startup state ────────────────────────────────────────────────────────

pub(crate) struct Startup {
    pub cli: Cli,
    pub cfg: Config,
    pub is_first_startup: bool,
    pub context: ContextFiles,
    pub provider: CompactString,
    pub model: CompactString,
    pub session: Session,
    pub client: AnyClient,
    pub is_interactive: bool,
    pub version_changed: bool,
    // Set by init_features:
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub ask_rx: Option<AskReceiver>,
    pub sandbox: Sandbox,
    pub status_signals: Option<StatusSignals>,
    #[cfg(feature = "advisor")]
    pub handoff_rx: Option<crate::extras::advisor::HandoffReceiver>,
    // Set by resolve_prompts:
    pub arch_msg: Option<String>,
    #[cfg(feature = "hooks")]
    pub session_resumed: bool,
}

impl Startup {
    /// Phase 1: context load, provider/model resolution, session
    /// creation/resolution, client creation.
    pub(crate) async fn init(
        cli: Cli,
        cfg: Config,
        is_first_startup: bool,
        version_changed: bool,
        is_interactive: bool,
    ) -> anyhow::Result<Self> {
        // Load context first so prompts/themes are available early.
        // Extra CLI prompts dirs layer over `.zerostack/prompts/` at the
        // highest precedence.
        let extra_prompts_dirs = cli.resolve_prompts_dirs();
        for dir in &extra_prompts_dirs {
            if !dir.exists() {
                eprintln!(
                    "warning: --prompts-dir '{}' does not exist (skipped)",
                    dir.display()
                );
            }
        }
        let context = context::load_with_prompts_dirs(
            cli.resolve_no_context_files(&cfg),
            &extra_prompts_dirs,
        );

        let mut provider = cli.resolve_provider(&cfg);
        let mut model = cli.resolve_model(&cfg);

        // --quick-model overrides provider + model
        if let Some(qm) = cli.resolve_quick_model(&cfg) {
            provider = qm.provider.clone();
            model = qm.model.clone();
        }

        let name = cli.name.as_deref().unwrap_or("");
        let qm_map = config::quick_models_map(&cfg);
        let mut session = Session::new(
            &provider,
            &model,
            cfg.resolve_context_window(&provider, &model, &qm_map),
            name,
        );

        // Resolve input/output token costs from quick models or defaults
        if let Some(qm) = cli.resolve_quick_model(&cfg) {
            session.input_token_cost = qm.input_token_cost;
            session.output_token_cost = qm.output_token_cost;
        } else if let Some(qm) = qm_map
            .iter()
            .find(|(_, v)| v.model.as_str() == model && v.provider.as_str() == provider)
            .map(|(_, v)| v)
        {
            session.input_token_cost = qm.input_token_cost;
            session.output_token_cost = qm.output_token_cost;
        } else if let Some((input_cost, output_cost)) =
            Config::catalog_input_output_cost(&provider, &model)
        {
            session.input_token_cost = input_cost;
            session.output_token_cost = output_cost;
        }

        #[cfg(feature = "hooks")]
        let mut session_resumed = false;
        // Set whenever `session` is replaced by a stored one (`-c`/`--session`).
        let mut resumed = false;
        let fresh_session = session.clone();

        if cli.continue_session && cli.session.is_none() {
            match session::storage::find_recent_sessions(1) {
                Ok(sessions) => match sessions.into_iter().next() {
                    Some(s) => {
                        session = s;
                        resumed = true;
                    }
                    None => {
                        eprintln!("warning: --continue: no saved session found, starting a new one")
                    }
                },
                Err(e) => eprintln!(
                    "warning: --continue: could not list saved sessions ({e}), starting a new one"
                ),
            }
            #[cfg(feature = "hooks")]
            {
                session_resumed = resumed;
            }
        }

        if let Some(session_id) = &cli.session {
            let sessions = session::storage::find_sessions_by_prefix(session_id)?;
            if sessions.is_empty() {
                // try exact name match as fallback
                if let Some(s) = session::storage::find_session_by_name(session_id)? {
                    session = s;
                    resumed = true;
                    #[cfg(feature = "hooks")]
                    {
                        session_resumed = true;
                    }
                } else {
                    anyhow::bail!("no session matching '{}'", session_id);
                }
            } else if sessions.len() == 1 {
                session = sessions.into_iter().next().unwrap();
                resumed = true;
                #[cfg(feature = "hooks")]
                {
                    session_resumed = true;
                }
            } else {
                eprintln!("multiple sessions match '{}':", session_id);
                for s in &sessions {
                    let preview = s
                        .messages
                        .last()
                        .map(|m| {
                            let truncated: String = m.content.chars().take(40).collect();
                            truncated
                        })
                        .unwrap_or_default();
                    let time = crate::ui::events::format_time(&s.updated_at);
                    let name_part = if s.name.is_empty() {
                        String::new()
                    } else {
                        format!("  [{}]", s.name)
                    };
                    eprintln!(
                        "  {}  {}  {}msgs  {}  {}{}",
                        session::short_id(&s.id),
                        time,
                        s.messages.len(),
                        s.model,
                        preview,
                        name_part
                    );
                }
                anyhow::bail!("be more specific with the session ID prefix");
            }
        }

        // A resumed session keeps its own provider/model unless the user
        // passed --provider/--model/--quick-model explicitly; either way the
        // client below is built for the provider the session will report.
        let cli_explicit_model =
            cli.provider.is_some() || cli.model.is_some() || cli.quick_model.is_some();
        if resumed {
            let (p, m) = session.reconcile_resume(&fresh_session, cli_explicit_model);
            provider = p;
            model = m;
        }

        // A resumed session persisted its context_window when first saved, which can
        // be stale if the model's catalog entry has changed since (e.g. a model that
        // grew from 128k to 1M). Re-derive it from the catalog for the session's own
        // model, unless the user pinned `context_window` in config (then that wins).
        if cfg.context_window.is_none()
            && let Some(cw) =
                Config::catalog_context_window(session.provider.as_str(), session.model.as_str())
        {
            session.update_context_window(cw);
        }

        // The OpenCode gateways route and cache by conversation: adopt the
        // session id so client (re)builds and free-tier requests share one
        // stable id for this conversation.
        provider::set_opencode_session_id(session.id.as_str());
        let client = provider::create_client(
            &provider,
            cli.api_key.as_deref(),
            &cfg.custom_providers_map(),
            cfg.api_keys.as_ref(),
        )
        .map_err(|e| {
            if resumed && !cli_explicit_model {
                anyhow::anyhow!(
                    "cannot resume session {}: it uses provider '{}' (model '{}'), which is not configured: {e}\n\
                     Configure that provider, or pass --provider/--model to resume with a different one.",
                    session::short_id(&session.id),
                    provider,
                    model,
                )
            } else {
                e
            }
        })?;

        Ok(Self {
            cli,
            cfg,
            is_first_startup,
            context,
            provider,
            model,
            session,
            client,
            is_interactive,
            version_changed,
            permission: None,
            ask_tx: None,
            ask_rx: None,
            sandbox: Sandbox::new(false, "bwrap"),
            status_signals: None,
            #[cfg(feature = "advisor")]
            handoff_rx: None,
            arch_msg: None,
            #[cfg(feature = "hooks")]
            session_resumed,
        })
    }

    /// The part of phase 2 that headless servers (ACP) need too: subagent
    /// config (the `task` tool fails without it) and the edit-system and
    /// read-dedup tool settings. Nothing here touches the terminal.
    pub(crate) fn init_headless_features(&mut self) {
        #[cfg(feature = "subagents")]
        {
            let task_max_turns = self.cfg.task_max_turns.unwrap_or(20);
            let qm = config::quick_models_map_ref(&self.cfg);

            // Resolve subagent model: subagent_model config > subagent_provider + model > main model
            let (sub_provider, mut sub_model) = if let Some(sa_model) = &self.cfg.subagent_model {
                if let Some(q) = qm.get(sa_model.as_str()) {
                    (q.provider.clone(), q.model.clone())
                } else {
                    let prov = self
                        .cfg
                        .subagent_provider
                        .clone()
                        .unwrap_or_else(|| self.provider.clone());
                    (prov, sa_model.clone())
                }
            } else if let Some(sa_prov) = &self.cfg.subagent_provider {
                (sa_prov.clone(), self.model.clone())
            } else {
                (self.provider.clone(), self.model.clone())
            };

            let sub_client = if sub_provider.as_str() == self.provider.as_str() {
                self.client.clone()
            } else {
                match crate::provider::create_client(
                    &sub_provider,
                    self.cli.api_key.as_deref(),
                    &self.cfg.custom_providers_map(),
                    self.cfg.api_keys.as_ref(),
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(
                            "Could not initialize subagent provider '{}' ({}); \
                             falling back to main provider '{}'. \
                             Set `subagent_provider`/`subagent_model` in config, or the \
                             provider's API key, to silence this.",
                            sub_provider,
                            e,
                            self.provider
                        );
                        sub_model = self.model.clone();
                        self.client.clone()
                    }
                }
            };

            crate::extras::subagents::init(
                sub_client,
                sub_model.to_string(),
                task_max_turns,
                std::sync::Arc::new(self.cfg.clone()),
                self.cli.resolve_tools(&self.cfg),
                #[cfg(feature = "archmd")]
                self.context.architecture.clone(),
            );
        }

        let edit_system = self.cli.resolve_edit_system(&self.cfg);
        tools::set_edit_system(edit_system);
        tools::set_deny_repeated_reads(self.cfg.resolve_deny_repeated_reads());
    }

    /// Phase 2: headless features (above), OpenRouter pricing, sandbox,
    /// status signals, permission checker, advisor.
    pub(crate) async fn init_features(&mut self) -> anyhow::Result<()> {
        self.init_headless_features();

        // Fetch pricing and context window live at startup so cost tracking
        // and the context meter work from the first turn. Applies to the
        // built-in openrouter and to any custom provider exposing an
        // OpenRouter-style `GET {base_url}/models` (e.g. laroute).
        // Bounded by a 5s timeout so a slow DNS/TLS does not stall startup;
        // the baked catalog (models_catalog) is the fallback and the TUI
        // remains interactive. The metadata client itself carries an 8s
        // per-attempt deadline (provider::HttpPurpose::Metadata), but the
        // outer timeout caps the whole fetch tightly.
        let live_info_provider = self.provider == "openrouter"
            || self
                .cfg
                .custom_providers_map()
                .contains_key(self.provider.as_str());
        if live_info_provider {
            let need_pricing =
                self.session.input_token_cost == 0.0 && self.session.output_token_cost == 0.0;
            let need_ctx = self.cfg.context_window.is_none()
                && Config::catalog_context_window(&self.provider, self.model.as_str()).is_none();
            if need_pricing || need_ctx {
                let custom_map = self.cfg.custom_providers_map();
                let api_keys = self.cfg.api_keys.as_ref();
                let fut = provider::fetch_live_model_info(
                    &self.provider,
                    self.cli.api_key.as_deref(),
                    &custom_map,
                    api_keys,
                );
                if let Ok(Ok(infos)) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), fut).await
                    && let Some(info) = infos.get(self.model.as_str())
                {
                    if need_pricing {
                        self.session.input_token_cost = info.input_cost;
                        self.session.output_token_cost = info.output_cost;
                    }
                    if need_ctx && let Some(cw) = info.context_length {
                        self.session.update_context_window(cw);
                    }
                }
            }
        }

        // Sandbox, tools config, status signals, permission checker
        let sandbox_enabled = self.cli.resolve_sandbox(&self.cfg);
        let sandbox_required = self.cli.resolve_sandbox_required(&self.cfg);
        let sandbox_backend = self.cli.resolve_sandbox_backend(&self.cfg);
        let sandbox_expose_raw = self.cli.resolve_sandbox_expose(&self.cfg);
        let sandbox_setup = crate::sandbox::build_sandbox(&crate::sandbox::SandboxSettings {
            enabled: sandbox_enabled,
            required: sandbox_required,
            backend: &sandbox_backend,
            shell: &self.cli.resolve_shell(&self.cfg),
            expose: &sandbox_expose_raw,
            network: self.cli.resolve_sandbox_network(&self.cfg),
        });
        self.sandbox = sandbox_setup.sandbox;
        for warning in &sandbox_setup.warnings {
            tracing::warn!("{warning}");
        }
        if self.cli.sandbox_setting_conflict(&self.cfg) {
            tracing::warn!(
                "sandbox is set to false but sandbox-required is set, enabling the sandbox anyway"
            );
        }
        if sandbox_enabled && !self.sandbox.is_effectively_sandboxed() {
            if sandbox_required {
                tracing::warn!(
                    "sandbox backend '{sandbox_backend}' was not found and sandbox-required is set, bash commands will be refused"
                );
            } else {
                tracing::warn!(
                    "sandbox is enabled but backend '{sandbox_backend}' was not found, commands will run unsandboxed"
                );
            }
        }
        #[cfg(feature = "status-signals")]
        {
            self.status_signals = self.cli.status_socket.clone().map(StatusSignals::new);
        }

        let (permission, ask_tx, ask_rx) = build_permission_checker(&self.cli, &self.cfg);
        self.permission = permission;
        self.ask_tx = ask_tx;
        self.ask_rx = ask_rx;

        // Advisor setup
        #[cfg(feature = "advisor")]
        {
            let enabled = self.cli.resolve_advisor_enabled(&self.cfg);
            let human_handoff = self.cli.resolve_advisor_human_handoff(&self.cfg);
            let advisor_model_name = self.cli.resolve_advisor_model(&self.cfg);
            let max_uses = self.cli.resolve_advisor_max_uses(&self.cfg);
            let kilobytes_limit = self.cli.resolve_advisor_kilobytes_limit(&self.cfg);

            let qm = config::quick_models_map_ref(&self.cfg);
            let (advisor_provider, advisor_model) =
                if let Some(q) = qm.get(advisor_model_name.as_str()) {
                    (q.provider.to_string(), q.model.to_string())
                } else {
                    (self.provider.to_string(), advisor_model_name)
                };

            let advisor_client = if advisor_provider == self.provider.as_str() {
                Some(self.client.clone())
            } else {
                match crate::provider::create_client(
                    &advisor_provider,
                    self.cli.api_key.as_deref(),
                    &self.cfg.custom_providers_map(),
                    self.cfg.api_keys.as_ref(),
                ) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        tracing::warn!(
                            "Could not create advisor client for provider '{}' ({}); \
                             advisor disabled. Set `advisor.model` and API key in config.",
                            advisor_provider,
                            e
                        );
                        None
                    }
                }
            };

            let (handoff_tx, handoff_rx) = if human_handoff && self.is_interactive {
                let (tx, rx) = tokio::sync::mpsc::channel(8);
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

            let config = crate::extras::advisor::AdvisorToolConfig {
                client: advisor_client,
                advisor_model,
                human_handoff,
                max_uses,
                handoff_tx,
                enabled,
                kilobytes_limit,
            };
            crate::extras::advisor::init_config(config);

            self.handoff_rx = handoff_rx;
        }

        Ok(())
    }

    /// Phase 3: version-change prompts, MCP recommendations, ARCHITECTURE.md,
    /// default prompt resolution, --load-prompt override, permission mode from
    /// prompt directive.
    pub(crate) async fn resolve_prompts(&mut self) -> anyhow::Result<()> {
        // Version-change prompts
        if self.version_changed && self.is_interactive && !self.is_first_startup {
            let prompts_dir = context::prompts::global_dir();
            let themes_dir = context::themes::global_dir();
            let mut regenerated = false;

            // Only offer regeneration when the embedded defaults actually
            // differ from the installed copies — version bumps that don't
            // touch prompts/themes stay silent.
            let prompts_changed = context::prompts::changed_files(&prompts_dir);
            if !prompts_changed.is_empty() {
                let suffix = format!(" ({} files changed)", prompts_changed.len());
                match self.cfg.resolve_auto_update_prompts() {
                    Some(true) => {
                        regenerated |= regen_resource(context::prompts::regen, "Prompts", &suffix);
                    }
                    Some(false) => { /* skip: user explicitly denied */ }
                    None => {
                        if !prompts_dir.exists() {
                            regenerated |= regen_resource(
                                context::prompts::regen,
                                "Prompts",
                                " (first launch)",
                            );
                        } else if prompt_yn_async(&format!("Update prompts{}? [y/N] ", suffix))
                            .await?
                        {
                            regenerated |=
                                regen_resource(context::prompts::regen, "Prompts", &suffix);
                        }
                    }
                }
            }

            let themes_changed = context::themes::changed_files(&themes_dir);
            if !themes_changed.is_empty() {
                let suffix = format!(" ({} files changed)", themes_changed.len());
                match self.cfg.resolve_auto_update_themes() {
                    Some(true) => {
                        regenerated |= regen_resource(context::themes::regen, "Themes", &suffix);
                    }
                    Some(false) => { /* skip: user explicitly denied */ }
                    None => {
                        if !themes_dir.exists() {
                            regenerated |=
                                regen_resource(context::themes::regen, "Themes", " (first launch)");
                        } else if prompt_yn_async(&format!("Update themes{}? [y/N] ", suffix))
                            .await?
                        {
                            regenerated |=
                                regen_resource(context::themes::regen, "Themes", &suffix);
                        }
                    }
                }
            }

            if regenerated {
                self.context = context::load_with_prompts_dirs(
                    self.cli.resolve_no_context_files(&self.cfg),
                    &self.cli.resolve_prompts_dirs(),
                );
            }
        }

        // Recommended MCP prompts on first startup
        #[cfg(feature = "mcp")]
        if self.is_first_startup && self.is_interactive {
            let prompted =
                self.cfg.enable_context7_mcp.is_none() || self.cfg.enable_grepapp_mcp.is_none();
            if prompted {
                // `self.cfg` already carries `.zerostack/config.toml` and
                // `--mcp` servers; snapshot it so only the answers below are
                // written to the global config file.
                let before = self.cfg.clone();
                if self.cfg.enable_context7_mcp.is_none() {
                    let enable = prompt_yn_async(
                        "Enable Context7 MCP (documentation and code context lookup)? [y/N] ",
                    )
                    .await?;
                    self.cfg.enable_context7_mcp = Some(enable);
                    if enable {
                        eprintln!("Context7 MCP enabled.");
                    }
                }
                if self.cfg.enable_grepapp_mcp.is_none() {
                    let enable = prompt_yn_async(
                        "Enable Grep.app MCP (semantic code search across repositories)? [y/N] ",
                    )
                    .await?;
                    self.cfg.enable_grepapp_mcp = Some(enable);
                    if enable {
                        eprintln!("Grep.app MCP enabled.");
                    }
                }
                config::inject_mcp_defaults(&mut self.cfg);
                if let Err(e) = config::save_config_changes(&before, &self.cfg) {
                    tracing::warn!("Failed to save config with MCP choices: {e}");
                }
            }
        }

        // `SessionStart` fires here once `session_resumed` is known.
        #[cfg(feature = "hooks")]
        {
            let source = if self.session_resumed {
                "resume"
            } else {
                "startup"
            };
            let hooks_start = std::time::Instant::now();
            crate::extras::hooks::dispatch_session_start(source).await;
            tracing::debug!(
                "startup: SessionStart hooks ({}) took {:?}",
                source,
                hooks_start.elapsed()
            );
        }

        // ARCHITECTURE.md prompt (spawn_blocking via async helper)
        #[cfg(feature = "archmd")]
        let arch_created = if !self.cli.resolve_no_context_files(&self.cfg) {
            let cwd = std::env::current_dir().ok();
            if let Some(cwd) = cwd {
                crate::extras::archmd::ask_and_create_async(cwd)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!("Architecture.md prompt failed: {e}");
                        false
                    })
            } else {
                false
            }
        } else {
            false
        };

        // Reload context after potential ARCHITECTURE.md creation
        #[cfg(feature = "archmd")]
        if arch_created {
            self.context.architecture = crate::context::load_architecture();
        }

        // Default prompt resolution (after prompts may have been regenerated).
        // `--no-system-prompt` leaves the context without an active prompt.
        if self.cli.no_system_prompt {
            self.context.current_prompt = None;
            self.context.current_prompt_name = None;
            self.session.prompt = None;
        } else {
            let default_prompt = self.cfg.default_prompt.as_deref().unwrap_or("code");
            if let Some(content) = self.context.prompts.get(default_prompt) {
                let (mode_directive, clean_content) = crate::permission::parse_prompt_mode(content);
                let mut prompt_text = if mode_directive.is_some() {
                    clean_content.to_string()
                } else {
                    content.clone()
                };

                let caps: &[&str] = &[
                    #[cfg(feature = "memory")]
                    "- **Memory**: persistent memory across sessions (memory_read, memory_write, memory_search)",
                    #[cfg(feature = "subagents")]
                    "- **Subagents**: delegate specific multi-step investigations to parallel subagents via the `task` tool",
                ];

                if !caps.is_empty() {
                    prompt_text.push_str("\n\n## Available Capabilities\n\n");
                    prompt_text.push_str(&caps.join("\n"));
                    prompt_text.push('\n');
                }

                self.context.current_prompt = Some(prompt_text);
                self.context.current_prompt_name = Some(default_prompt.to_string());
                self.session.prompt = Some(PromptRef {
                    name: CompactString::new(default_prompt),
                    source: context::prompts::source_of_with_extra(
                        default_prompt,
                        &self.cli.resolve_prompts_dirs(),
                    ),
                });

                apply_startup_prompt_model(
                    default_prompt,
                    &self.cfg,
                    &mut self.provider,
                    &mut self.model,
                    &mut self.session,
                );
            }
        }

        // --load-prompt overrides the default prompt
        if !self.cli.no_system_prompt
            && let Some(ref name) = self.cli.load_prompt
        {
            if let Some(content) = self.context.prompts.get(name) {
                let (mode_directive, clean_content) = crate::permission::parse_prompt_mode(content);
                let mut prompt_text = if mode_directive.is_some() {
                    clean_content.to_string()
                } else {
                    content.clone()
                };

                let caps: &[&str] = &[
                    #[cfg(feature = "memory")]
                    "- **Memory**: persistent memory across sessions (memory_read, memory_write, memory_search)",
                    #[cfg(feature = "subagents")]
                    "- **Subagents**: delegate specific multi-step investigations to parallel subagents via the `task` tool",
                ];

                if !caps.is_empty() {
                    prompt_text.push_str("\n\n## Available Capabilities\n\n");
                    prompt_text.push_str(&caps.join("\n"));
                    prompt_text.push('\n');
                }

                self.context.current_prompt = Some(prompt_text);
                self.context.current_prompt_name = Some(name.clone());
                self.session.prompt = Some(PromptRef {
                    name: CompactString::new(name.as_str()),
                    source: context::prompts::source_of_with_extra(
                        name,
                        &self.cli.resolve_prompts_dirs(),
                    ),
                });

                apply_startup_prompt_model(
                    name,
                    &self.cfg,
                    &mut self.provider,
                    &mut self.model,
                    &mut self.session,
                );
            } else {
                let mut sorted: Vec<&String> = self.context.prompts.keys().collect();
                sorted.sort();
                eprintln!("error: unknown prompt '{}'", name);
                eprintln!("available prompts:");
                for p in &sorted {
                    eprintln!("  {}", p);
                }
                anyhow::bail!("unknown prompt '{}'", name);
            }
        }

        // Rebuild client if the provider changed due to prompt-to-model mapping
        if self.client.provider_name() != self.provider.as_str() {
            match provider::create_client(
                &self.provider,
                self.cli.api_key.as_deref(),
                &self.cfg.custom_providers_map(),
                self.cfg.api_keys.as_ref(),
            ) {
                Ok(new_client) => {
                    self.client = new_client;
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to rebuild client for prompt-mapped provider '{}': {}",
                        self.provider,
                        e
                    );
                }
            }
        }

        // Apply mode from prompt %%mode= directive (if any).
        if let Some(perm) = &self.permission {
            let allowlist: Vec<(String, String)> = self
                .session
                .permission_allowlist
                .iter()
                .map(|e| (e.tool.to_string(), e.pattern.to_string()))
                .collect();
            let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
            guard.load_session_allowlist(&allowlist);
            if let Some(name) = &self.context.current_prompt_name
                && let Some(mode) =
                    crate::permission::resolve_startup_prompt_mode(&self.context.prompts, name)
            {
                guard.set_prompt_mode(mode);
            }
        }

        // Build the auto-trigger message for ARCHITECTURE.md creation
        #[cfg(feature = "archmd")]
        {
            self.arch_msg = if arch_created {
                Some(
                    "I've just created an empty ARCHITECTURE.md template at the project root. \
                    Explore the codebase thoroughly using the `task` tool (delegating parallel exploration to subagents) \
                    and fill ARCHITECTURE.md with a high-level architecture document covering:\n\
                    - Directory layout and module responsibilities\n\
                    - Key types, traits, and their relationships\n\
                    - Control flow (how requests/events flow through the system)\n\
                    - Data flow (how data is transformed from input to output)\n\
                    - Design decisions and rationale\n\
                    - External dependencies and how they are used\n\
                    - Entry points for different execution modes\n\n\
                    Keep the document under ~300 lines of code total. Keep entries concise and reference specific source files."
                        .to_string(),
                )
            } else {
                None
            };
        }

        Ok(())
    }

    /// Phase 4: mode dispatch — print, loop, or interactive.
    pub(crate) async fn dispatch(self) -> anyhow::Result<()> {
        if self.cli.print {
            self.dispatch_print().await
        } else {
            #[cfg(feature = "loop")]
            if self.cli.loop_mode {
                return self.dispatch_loop().await;
            }

            self.dispatch_interactive().await
        }
    }

    async fn dispatch_print(self) -> anyhow::Result<()> {
        let msg = self.cli.message.join(" ");
        if msg.starts_with('!') {
            let cmd = msg.strip_prefix('!').map(|s| s.trim()).unwrap_or("");
            if !cmd.is_empty() {
                let output = std::process::Command::new("bash")
                    .arg("-c")
                    .arg(cmd)
                    .output()?;
                let mut result = String::new();
                if !output.stdout.is_empty() {
                    result.push_str(&String::from_utf8_lossy(&output.stdout));
                }
                if !output.stderr.is_empty() {
                    if !result.is_empty() {
                        result.push('\n');
                    }
                    result.push_str(&String::from_utf8_lossy(&output.stderr));
                }
                let result = result.trim().to_string();
                println!("{}", result);
                if !self.cli.no_session {
                    let mut session = self.session;
                    session.add_message(MessageRole::User, &msg);
                    session.add_message(MessageRole::Assistant, &result);
                    session::storage::save_session(&session)?;
                    if let Err(e) = session::chat_history::append_entry(
                        &session::chat_history::ChatHistoryEntry {
                            content: msg,
                            timestamp: session.updated_at.clone(),
                        },
                    ) {
                        eprintln!("warning: failed to append chat history entry: {}", e);
                    }
                }
            } else {
                eprintln!("error: empty command after '!'");
            }
        } else {
            let temperature = config::resolve_temperature(&self.cli, &self.cfg, &self.model);
            let extra_body = config::resolve_extra_body(&self.cfg, &self.model);
            let completion_model = self.client.completion_model(self.model.to_string());
            #[cfg(feature = "mcp")]
            let mcp_manager = connect_headless_mcp(&self.cfg).await;
            let agent = provider::build_agent(
                completion_model,
                AgentBuild {
                    cli: &self.cli,
                    cfg: &self.cfg,
                    context: &self.context,
                    permission: self.permission,
                    // Non-interactive dispatch never keeps the ask channel: with
                    // no one draining it, an `Ask` verdict must fail closed as a
                    // denial rather than block forever. See `handle_ask_inner`.
                    ask_tx: None,
                    sandbox: self.sandbox.clone(),
                    reasoning_enabled: ReasoningLevel::is_active(self.cfg.resolve_reasoning()),
                    reasoning: self.cfg.resolve_reasoning(),
                    temperature,
                    extra_body,
                    #[cfg(feature = "mcp")]
                    mcp_manager: mcp_manager.as_ref(),
                },
            )
            .await;
            #[cfg(feature = "advisor")]
            {
                let mut msgs = self.session.messages.clone();
                msgs.push(SessionMessage {
                    role: MessageRole::User,
                    content: CompactString::new(&msg),
                    estimated_tokens: Session::estimate_tokens(&msg),
                    tool: None,
                    media: Vec::new(),
                });
                crate::extras::advisor::set_session_messages(msgs);
            }
            // Mid-turn compaction (docs/CONFIG.md "Mid-turn compaction"): the
            // same per-call pressure check the TUI runs (`App`, `CompletionCall`).
            // `run_print_with_ceiling` stops at the crossing call's boundary;
            // this loop records the partial turn, compacts, and resumes on the
            // compacted history. A headless run never gives up on pressure:
            // when compaction cannot bring the prompt under the ceiling, one
            // call is let through over it (so every respawn makes progress)
            // and compaction is tried again once history has grown.
            let mut ceiling = headless_mid_turn_ceiling(&self.cfg, &self.session);
            let keep_recent = self.cfg.resolve_keep_recent_tokens();
            // Respawn budget: past it the run finishes without the ceiling
            // rather than stopping.
            let max_respawns = self.cli.resolve_max_agent_turns(&self.cfg);
            let mut respawns = 0usize;
            let mut session = self.session;
            let mut prompt = msg.clone();
            loop {
                if let Some(ss) = self.status_signals.as_ref() {
                    ss.send_start();
                }
                let history = crate::agent::runner::convert_history(&session);
                let response_result = agent
                    .run_print(
                        &prompt,
                        self.cli.pure_stdout,
                        &self.cfg.retry,
                        history,
                        #[cfg(feature = "hooks")]
                        None,
                        ceiling,
                    )
                    .await;
                if let Some(ss) = self.status_signals.as_ref() {
                    ss.send_stop();
                }
                let outcome = response_result?;
                record_print_outcome(&mut session, &self.cfg, &prompt, &outcome);
                let Some(stop) = outcome.mid_turn_stop else {
                    break;
                };
                respawns += 1;
                let Some(c) = ceiling.as_mut() else { break };
                match stop {
                    MidTurnStop::Compact { prompt_tokens } => {
                        let pct = prompt_tokens as f64 / session.context_window as f64 * 100.0;
                        eprintln!("mid-turn context relief, compacting (at {pct:.0}%)...");
                        match compact_for_mid_turn(&self.client, &mut session, keep_recent).await {
                            Ok(true) => {
                                c.awaiting_relief = true;
                                c.grace_calls = 0;
                            }
                            // Nothing to summarize: let the next call through.
                            Ok(false) => {
                                c.awaiting_relief = false;
                                c.grace_calls = 1;
                            }
                            Err(e) => {
                                eprintln!("mid-turn compact error: {e}");
                                c.awaiting_relief = false;
                                c.grace_calls = 1;
                            }
                        }
                    }
                    MidTurnStop::Exhausted { prompt_tokens } => {
                        let pct = prompt_tokens as f64 / session.context_window as f64 * 100.0;
                        eprintln!(
                            "mid-turn: still at {pct:.0}% right after compaction; continuing \
                             one call over the ceiling, then compacting again"
                        );
                        c.awaiting_relief = false;
                        c.grace_calls = 1;
                    }
                }
                if respawns >= max_respawns {
                    eprintln!(
                        "mid-turn: {respawns} compaction restarts; finishing without the ceiling"
                    );
                    ceiling = None;
                }
                // Re-attach the original task only when compaction summarized
                // away every copy of it; a kept copy is enough (two would eat
                // the headroom the compaction just made).
                let task_kept = session
                    .messages
                    .iter()
                    .any(|m| m.role == MessageRole::User && m.content.contains(msg.as_str()));
                prompt = if task_kept {
                    crate::ui::MID_TURN_CONTINUE_PROMPT.to_string()
                } else {
                    format!(
                        "{}\n\n[Original task]\n{msg}",
                        crate::ui::MID_TURN_CONTINUE_PROMPT
                    )
                };
            }
            if !self.cli.no_session {
                session::storage::save_session(&session)?;
                let _ =
                    session::chat_history::append_entry(&session::chat_history::ChatHistoryEntry {
                        content: msg,
                        timestamp: session.updated_at.clone(),
                    });
            }
        }

        #[cfg(feature = "hooks")]
        crate::extras::hooks::dispatch_session_end("exit").await;

        Ok(())
    }

    #[cfg(feature = "loop")]
    async fn dispatch_loop(self) -> anyhow::Result<()> {
        let model_completion = self.client.completion_model(self.model.to_string());
        let temperature = config::resolve_temperature(&self.cli, &self.cfg, &self.model);
        let extra_body = config::resolve_extra_body(&self.cfg, &self.model);
        #[cfg(feature = "mcp")]
        let mcp_manager = connect_headless_mcp(&self.cfg).await;
        let agent = provider::build_agent(
            model_completion,
            AgentBuild {
                cli: &self.cli,
                cfg: &self.cfg,
                context: &self.context,
                permission: self.permission,
                // Non-interactive dispatch never keeps the ask channel; see the
                // matching note in `dispatch_print`.
                ask_tx: None,
                sandbox: self.sandbox.clone(),
                reasoning_enabled: ReasoningLevel::is_active(self.cfg.resolve_reasoning()),
                reasoning: self.cfg.resolve_reasoning(),
                temperature,
                extra_body,
                #[cfg(feature = "mcp")]
                mcp_manager: mcp_manager.as_ref(),
            },
        )
        .await;
        let result = crate::extras::r#loop::headless::run_headless_loop(
            agent,
            &self.cli,
            &self.cfg,
            &self.context,
            self.status_signals,
        )
        .await;
        #[cfg(feature = "hooks")]
        crate::extras::hooks::dispatch_session_end("exit").await;
        result
    }

    async fn dispatch_interactive(self) -> anyhow::Result<()> {
        let Startup {
            cli,
            cfg,
            mut session,
            mut context,
            client,
            permission,
            ask_tx,
            ask_rx,
            sandbox,
            status_signals,
            arch_msg,
            #[cfg(feature = "advisor")]
            handoff_rx,
            ..
        } = self;

        let initial_msg = cli.message.join(" ");
        if !initial_msg.is_empty() {
            session.add_message(MessageRole::User, &initial_msg);
        }

        crate::ui::run_interactive(
            crate::ui::state::UiContext::new(
                &cli,
                &cfg,
                &mut session,
                &mut context,
                client,
                permission,
                ask_tx,
                sandbox,
                status_signals,
            ),
            None,
            ask_rx,
            arch_msg,
            #[cfg(feature = "advisor")]
            handoff_rx,
        )
        .await?;

        #[cfg(feature = "hooks")]
        crate::extras::hooks::dispatch_session_end("exit").await;

        Ok(())
    }
}

/// The mid-turn ceiling for a headless run, or `None` when mid-turn compaction
/// is off (needs `compact_enabled`, a valid `mid_turn_compact_threshold`, and a
/// known context window, same gates as the TUI).
fn headless_mid_turn_ceiling(
    cfg: &Config,
    session: &Session,
) -> Option<crate::agent::runner::MidTurnCeiling> {
    if !cfg.resolve_compact_enabled() || session.context_window == 0 {
        return None;
    }
    let threshold = cfg.resolve_mid_turn_compact_threshold()?;
    Some(crate::agent::runner::MidTurnCeiling {
        context_window: session.context_window,
        threshold,
        anthropic_native: cfg.is_anthropic_native(&session.provider, &session.model),
        awaiting_relief: false,
        grace_calls: 0,
    })
}

/// Folds one `run_print` outcome into the session: the prompt, every
/// completed tool call/result pair, the assistant text, token totals and cost.
/// A run stopped at the mid-turn ceiling records its partial text plus a
/// marker, so the summary sees where the turn paused.
pub(crate) fn record_print_outcome(
    session: &mut Session,
    cfg: &Config,
    prompt: &str,
    outcome: &crate::agent::runner::PrintOutcome,
) {
    session.add_message(MessageRole::User, prompt);
    for interaction in &outcome.tool_interactions {
        let call_id = session.add_tool_call(&interaction.name, &interaction.args);
        // Between the call and its result, where they happened.
        #[cfg(feature = "subagents")]
        for subagent_call in &interaction.subagent_calls {
            session.add_subagent_tool_call(Some(call_id), &subagent_call.name, &subagent_call.args);
        }
        session.add_tool_result(call_id, &interaction.name, &interaction.output);
    }
    if outcome.mid_turn_stop.is_some() {
        let partial = outcome.response.trim();
        let marker = "[Turn paused here for mid-turn context compaction]";
        let text = if partial.is_empty() {
            marker.to_string()
        } else {
            format!("{partial}\n\n{marker}")
        };
        session.add_message(MessageRole::Assistant, &text);
    } else {
        session.add_message(MessageRole::Assistant, &outcome.response);
    }
    let usage = &outcome.usage;
    let input_tokens = usage.input_tokens.unwrap_or(0);
    let output_tokens = usage.output_tokens.unwrap_or(0);
    let cached_input_tokens = usage.cached_input_tokens.unwrap_or(0);
    let cache_creation_input_tokens = usage.cache_creation_input_tokens.unwrap_or(0);
    session.total_input_tokens = session.total_input_tokens.saturating_add(input_tokens);
    session.total_output_tokens = session.total_output_tokens.saturating_add(output_tokens);
    session.total_cached_input_tokens = session
        .total_cached_input_tokens
        .saturating_add(cached_input_tokens);
    session.total_cache_creation_input_tokens = session
        .total_cache_creation_input_tokens
        .saturating_add(cache_creation_input_tokens);
    session.total_cost += crate::pricing::estimate_cost(
        crate::pricing::billable_input_tokens(
            cfg.is_anthropic_native(&session.provider, &session.model),
            input_tokens,
            cached_input_tokens,
            cache_creation_input_tokens,
        ),
        output_tokens,
        session.input_token_cost,
        session.output_token_cost,
    );
}

/// Mid-turn relief for a headless run: summarizes everything older than
/// `keep_recent` tokens, halving that budget until there is something to
/// summarize. Unlike the between-turn gate there is no budget check, since the
/// provider just reported the prompt is over the ceiling. Returns `false` only
/// when the session has no messages to summarize.
pub(crate) async fn compact_for_mid_turn(
    client: &AnyClient,
    session: &mut Session,
    keep_recent: u64,
) -> anyhow::Result<bool> {
    // The provider just said the prompt is over the ceiling, so relief beats
    // keeping `keep_recent` verbatim: halve the kept budget until something
    // is old enough to summarize (0 keeps nothing).
    let mut keep = keep_recent;
    let cut_idx = loop {
        let cut = Session::select_compaction_cut(&session.messages, keep);
        if cut > 0 || keep == 0 {
            break cut;
        }
        keep /= 2;
    };
    if cut_idx == 0 {
        return Ok(false);
    }
    let previous_summary = session.compactions.last().map(|c| c.summary.to_string());
    let summary = client
        .compress_messages(
            &session.model,
            &session.messages[..cut_idx],
            previous_summary.as_deref(),
            None,
        )
        .await?;
    let tokens_before: u64 = session.messages[..cut_idx]
        .iter()
        .map(|m| m.estimated_tokens)
        .sum();
    #[cfg(feature = "memory")]
    crate::extras::memory::flush_compaction_summary(
        &crate::extras::memory::Mem::open(),
        &summary,
        Some(cut_idx),
    );
    session.compress(summary, cut_idx, tokens_before);
    Ok(true)
}
