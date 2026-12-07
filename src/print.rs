use crate::cli;
use crate::config;
use crate::sandbox::NetworkEffect;
use crate::session;

/// Renders the resolved `sandbox-expose` values for the `--print-config`
/// table: `(none)` when nothing is exposed, otherwise a comma-joined list.
pub(crate) fn format_sandbox_expose_display(sandbox_expose: &[String]) -> String {
    if sandbox_expose.is_empty() {
        "(none)".to_string()
    } else {
        sandbox_expose.join(", ")
    }
}

/// Renders the resolved `sandbox-network` value for the `--print-config`
/// table. Like the `sandbox-expose` row, this reports what is actually in
/// effect rather than the raw resolved value: turning the network off only
/// does something when the sandbox is on, the backend is bwrap, and bwrap is
/// installed, and a bare `false` in a table the user is reading to check
/// their configuration would otherwise look like a promise the session is not
/// keeping. The decision is not made here: the caller hands over a
/// `NetworkEffect` computed by the sandbox itself, so this function has no
/// copy of the conditions to drift from, and no pair of same-typed arguments
/// a call site could silently transpose.
pub(crate) fn format_sandbox_network_display(effect: NetworkEffect) -> String {
    match effect {
        NetworkEffect::Open => "true",
        NetworkEffect::Unshared => "false",
        NetworkEffect::SandboxOff => "false (no effect: sandbox is off)",
        NetworkEffect::OtherBackend => "false (no effect: bwrap backend only)",
        NetworkEffect::BackendMissing => "false (no effect: bwrap is not installed)",
    }
    .to_string()
}

pub(crate) fn print_section(title: &str, entries: &[(&str, String)]) {
    println!("{}:", title);
    let width = entries.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (k, v) in entries {
        println!("  {k:<width$}  {v}");
    }
    println!();
}

pub(crate) fn print_sessions() {
    let sessions = match session::storage::find_recent_sessions(20) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error listing sessions: {e}");
            return;
        }
    };
    if sessions.is_empty() {
        println!("no saved sessions");
    } else {
        println!("recent sessions ({}):", sessions.len());
        for s in &sessions {
            let last = s
                .messages
                .last()
                .map(|m| {
                    let truncated: String = m.content.chars().take(30).collect();
                    format!("...{truncated}")
                })
                .unwrap_or_default();
            let time = crate::ui::events::format_time(&s.updated_at);
            let name_col = if s.name.is_empty() {
                String::new()
            } else {
                format!("  [{}]", s.name)
            };
            println!(
                "  {}  {}  {}msgs  {}  {}{}",
                session::short_id(&s.id),
                time,
                s.messages.len(),
                s.model,
                last,
                name_col
            );
        }
        println!();
        println!("Use --session <id-or-name> to load a session by its ID prefix or name.");
    }
}

pub(crate) fn print_config(cli: &cli::Cli, cfg: &config::Config) {
    let config_dir = session::storage::config_path();
    let data_dir = session::storage::data_dir();
    let sessions_dir = data_dir.join("sessions");
    let config_file = config::config_file_path();

    let model = cli.resolve_model(cfg);
    let provider = cli.resolve_provider(cfg);
    let qm_map = config::quick_models_map(cfg);
    let max_tokens = cli.resolve_max_tokens(cfg);
    let max_agent_turns = cli.resolve_max_agent_turns(cfg);
    let context_window = cfg.resolve_context_window(&provider, &model, &qm_map);
    let temperature = config::resolve_temperature(cli, cfg, &model);
    let no_tools = cli.resolve_no_tools(cfg);
    let resolved_tools = cli.resolve_tools(cfg);
    let tools_allowlist = if resolved_tools.is_empty() {
        "all".to_string()
    } else {
        resolved_tools.join(",")
    };
    let no_context_files = cli.resolve_no_context_files(cfg);
    let sandbox = cli.resolve_sandbox(cfg);
    let sandbox_required = cli.resolve_sandbox_required(cfg);
    let sandbox_backend = cli.resolve_sandbox_backend(cfg);
    let sandbox_expose_raw = cli.resolve_sandbox_expose(cfg);
    // The network row has to answer "is the backend actually there", which is
    // a probe rather than a resolved setting, so the row is rendered from a
    // sandbox instead of from booleans. Only the fields the network question
    // reads are set: this is a throwaway used for the readout, never the
    // session sandbox, which both entry points still build via
    // `build_sandbox`.
    let sandbox_network_display = format_sandbox_network_display(
        crate::sandbox::Sandbox::new(sandbox, &sandbox_backend)
            .with_required(sandbox_required)
            .with_network(cli.resolve_sandbox_network(cfg))
            .network_effect(),
    );
    let home = dirs::home_dir().unwrap_or_default();
    let (sandbox_expose, _rejected) = crate::sandbox::partition_expose(
        &sandbox_expose_raw,
        &crate::sandbox::builtin_mask_roots(),
        Some(&home),
    );
    let sandbox_expose_display = format_sandbox_expose_display(
        &sandbox_expose
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>(),
    );
    let shell = cli.resolve_shell(cfg);
    let edit_system = cli.resolve_edit_system(cfg);
    let compact = cfg.resolve_compact_enabled();

    let mode = if cli.dangerously_skip_permissions {
        "dangerously-skip-permissions"
    } else if cli.yolo || cfg.yolo.unwrap_or(false) {
        "yolo"
    } else if cli.accept_all || cfg.accept_all.unwrap_or(false) {
        "standard"
    } else if cli.read_only {
        "readonly"
    } else if cli.guarded {
        "guarded"
    } else if cli.restrictive || cfg.restrictive.unwrap_or(false) {
        "restrictive"
    } else {
        cfg.default_permission_mode.as_deref().unwrap_or("standard")
    };

    print_section(
        "Directories",
        &[
            ("config", config_dir.display().to_string()),
            ("data", data_dir.display().to_string()),
            ("sessions", sessions_dir.display().to_string()),
            ("config file", config_file.display().to_string()),
        ],
    );

    let mut model_entries = vec![
        ("provider", provider.to_string()),
        ("model", model.to_string()),
    ];
    if let Some(temp) = temperature {
        model_entries.push(("temperature", temp.to_string()));
    }
    print_section("Model", &model_entries);

    let fmt_opt = |v: Option<u64>| -> String {
        match v {
            Some(n) => n.to_string(),
            None => "— (no cap)".to_string(),
        }
    };

    #[cfg_attr(not(feature = "subagents"), allow(unused_mut))]
    let mut limit_entries: Vec<(&str, String)> = vec![
        ("max-tokens", max_tokens.to_string()),
        ("max-agent-turns", max_agent_turns.to_string()),
        ("context-window", context_window.to_string()),
        (
            "reserve-tokens",
            cfg.resolve_reserve_tokens(&model, &qm_map).to_string(),
        ),
        ("max-read-lines", cfg.resolve_max_read_lines().to_string()),
        (
            "max-bash-output-lines",
            fmt_opt(cfg.resolve_max_bash_output_lines()),
        ),
        (
            "bash-timeout-secs",
            cfg.resolve_bash_timeout_secs().to_string(),
        ),
        (
            "max-grep-results",
            cfg.resolve_max_grep_results().to_string(),
        ),
        (
            "max-find-results",
            cfg.resolve_max_find_results().to_string(),
        ),
        (
            "max-list-dir-entries",
            fmt_opt(cfg.resolve_max_list_dir_entries()),
        ),
    ];
    #[cfg(feature = "subagents")]
    {
        limit_entries.push((
            "subagent-max-read-lines",
            cfg.resolve_subagent_max_read_lines().to_string(),
        ));
        limit_entries.push((
            "subagent-max-grep-results",
            cfg.resolve_subagent_max_grep_results().to_string(),
        ));
        limit_entries.push((
            "subagent-max-find-results",
            cfg.resolve_subagent_max_find_results().to_string(),
        ));
        limit_entries.push((
            "subagent-max-list-dir-entries",
            fmt_opt(cfg.resolve_subagent_max_list_dir_entries()),
        ));
    }
    print_section("Limits", &limit_entries);

    print_section(
        "Behavior",
        &[
            ("permission-mode", mode.to_string()),
            ("shell", shell.to_string()),
            ("edit-system", edit_system.to_string()),
            ("sandbox", sandbox.to_string()),
            ("sandbox-backend", sandbox_backend),
            ("sandbox-required", sandbox_required.to_string()),
            ("sandbox-expose", sandbox_expose_display),
            ("sandbox-network", sandbox_network_display),
            ("no-tools", no_tools.to_string()),
            ("tools", tools_allowlist),
            ("no-context-files", no_context_files.to_string()),
            ("no-system-prompt", cli.no_system_prompt.to_string()),
            ("compact", compact.to_string()),
        ],
    );

    #[cfg(feature = "advisor")]
    {
        let advisor_enabled = cli.resolve_advisor_enabled(cfg);
        let human_handoff = cli.resolve_advisor_human_handoff(cfg);
        let advisor_model = cli.resolve_advisor_model(cfg);
        let max_uses = cli
            .resolve_advisor_max_uses(cfg)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "unlimited".to_string());
        print_section(
            "Advisor",
            &[
                ("enabled", advisor_enabled.to_string()),
                ("model", advisor_model),
                ("human-handoff", human_handoff.to_string()),
                ("max-uses", max_uses),
                (
                    "context-limit",
                    format!(
                        "{} KB ({} head / {} tail)",
                        cli.resolve_advisor_kilobytes_limit(cfg),
                        cli.resolve_advisor_kilobytes_limit(cfg) * 1024 / 2,
                        cli.resolve_advisor_kilobytes_limit(cfg) * 1024 / 2,
                    ),
                ),
            ],
        );
    }
}
