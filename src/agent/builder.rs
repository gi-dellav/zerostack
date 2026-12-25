use std::collections::HashSet;
use std::sync::Arc;

use rig::DynModel;
use rig::agent::{Agent, AgentBuilder};
use rig::operation::Completion;
use rig::tool::{DynamicTool, IntoToolOutput, Tool, ToolContext, ToolExecutionError, tool_name};
use smallvec::SmallVec;

use crate::agent::prompt::{SYSTEM_PROMPT, TODO_TOOLS_PROMPT};
use crate::agent::tools;
use crate::cli::Cli;
use crate::config::Config;
use crate::config::types::{EditSystem, ReasoningLevel};
use crate::context::ContextFiles;
#[cfg(feature = "mcp")]
use crate::extras::mcp::McpClientManager;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::sandbox::Sandbox;

/// Erase a typed tool into rig's runtime-defined [`DynamicTool`] so a mixed
/// set of tools (built-ins, memory, MCP, subagents) lives in one `Vec` and
/// can be filtered and hook-wrapped uniformly.
pub(crate) fn dynamic_tool<T>(tool: T) -> DynamicTool
where
    T: Tool + 'static,
{
    let description = Tool::description(&tool);
    let parameters = Tool::parameters(&tool);
    let tool = Arc::new(tool);
    DynamicTool::new_with_context(
        tool_name::<T>(),
        description,
        parameters,
        move |context: &mut ToolContext, args: serde_json::Value| {
            let tool = Arc::clone(&tool);
            Box::pin(async move {
                let parsed: T::Args = serde_json::from_value(args).map_err(|error| {
                    ToolExecutionError::invalid_args(format!(
                        "failed to parse tool arguments: {error}"
                    ))
                    .with_source(error)
                })?;
                match Tool::call(&*tool, context, parsed).await {
                    Ok(output) => output.into_tool_output(),
                    Err(error) => {
                        // `ToolExecutionError::from_error` redacts the
                        // model-facing feedback; zerostack's tools rely on
                        // their error text being shown to the model (permission
                        // denials, edit mismatches, size limits), so surface it.
                        let message = error.to_string();
                        let mapped = Tool::map_error(&*tool, error);
                        Err(mapped.with_model_output(rig::tool::ToolOutput::text(message)))
                    }
                }
            })
        },
    )
}

/// Assemble the system-prompt preamble every request carries: the base
/// `SYSTEM_PROMPT`, tool-use guidance, context files (AGENTS.md, ARCHITECTURE.md,
/// active mode prompt), working directory, `/add`ed files, memory, and the user
/// `SUFFIX.md`. Extracted from [`build_agent_inner`] so its token cost can be
/// estimated (see [`estimate_overhead`]) without building an `Agent`.
pub fn build_preamble(context: &ContextFiles, reasoning_enabled: bool) -> String {
    let reasoning_prefix = if reasoning_enabled {
        "You reason carefully and think step-by-step.\n\n"
    } else {
        "You respond concisely without showing your reasoning.\n\n"
    };
    let suffix = crate::session::storage::load_suffix();
    let context_agents = context.agents.as_deref().unwrap_or("");
    #[cfg(feature = "archmd")]
    let context_architecture = context.architecture.as_deref().unwrap_or("");
    let context_prompt = context.current_prompt.as_deref().unwrap_or("");
    let base_prompt = context
        .system_prompt
        .as_deref()
        .filter(|prompt| !prompt.trim().is_empty())
        .unwrap_or(SYSTEM_PROMPT);
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let total_len = reasoning_prefix.len()
        + base_prompt.len()
        + 1
        + TODO_TOOLS_PROMPT.len()
        + if context.agents.is_some() {
            2 + context_agents.len()
        } else {
            0
        }
        + if context.current_prompt.is_some() {
            6 + context_prompt.len()
        } else {
            0
        }
        + if !cwd.is_empty() { 30 + cwd.len() } else { 0 };

    #[cfg(feature = "archmd")]
    let total_len = total_len
        + if context.architecture.is_some() {
            2 + context_architecture.len()
        } else {
            0
        };

    #[cfg(feature = "memory")]
    let total_len = total_len
        + context.memory.as_deref().map_or(0, |m| m.len() + 8) // "\n\n---\n\n" + content
        + crate::agent::prompt::MEMORY_TOOLS_PROMPT.len();

    let total_len = total_len + suffix.as_ref().map_or(0, |s| s.len() + 6); // "\n\n---\n\n"

    // Add extra files content to preamble budget. Cap each file to prevent a
    // huge file from blowing up the system prompt past the context window.
    const MAX_EXTRA_FILE_BYTES: usize = 524_288;
    let mut extra_files_direct: Vec<(String, String)> = Vec::new();
    let mut extra_files_len: usize = 0;
    for p in &context.extra_files {
        if let Ok(content) = std::fs::read_to_string(p) {
            let truncated = if content.len() > MAX_EXTRA_FILE_BYTES {
                tracing::warn!(
                    "extra file {} exceeds {} bytes, truncated for preamble",
                    p.display(),
                    MAX_EXTRA_FILE_BYTES
                );
                let mut end = MAX_EXTRA_FILE_BYTES;
                while !content.is_char_boundary(end) && end > 0 {
                    end -= 1;
                }
                let mut t = content[..end].to_string();
                t.push_str("\n\n[truncated — file exceeded preamble size limit]");
                t
            } else {
                content
            };
            let header = format!("Content of {}:\n", p.display());
            extra_files_len += header.len() + truncated.len() + 4; // "\n\n---\n\n"
            extra_files_direct.push((header, truncated));
        }
    }
    let total_len = total_len + extra_files_len;

    let mut preamble = String::with_capacity(total_len);
    preamble.push_str(reasoning_prefix);
    preamble.push_str(base_prompt);
    preamble.push('\n');
    preamble.push_str(TODO_TOOLS_PROMPT);
    if !context_agents.is_empty() {
        preamble.push_str("\n\n");
        preamble.push_str(context_agents);
    }
    #[cfg(feature = "archmd")]
    if !context_architecture.is_empty() {
        preamble.push_str("\n\n");
        preamble.push_str(context_architecture);
    }
    if !context_prompt.is_empty() {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(context_prompt);
    }
    if !cwd.is_empty() {
        preamble.push_str("\n\nCurrent working directory: ");
        preamble.push_str(&cwd);
    }
    for (header, truncated) in &extra_files_direct {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(header);
        preamble.push_str(truncated);
    }
    #[cfg(feature = "memory")]
    {
        crate::extras::memory::append_memory_block(&mut preamble, context.memory.as_deref());
        preamble.push_str(crate::agent::prompt::MEMORY_TOOLS_PROMPT);
    }
    if let Some(s) = &suffix {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(s);
    }
    preamble
}

/// Estimate the token cost of the fixed request overhead (the preamble from
/// [`build_preamble`]). Stored on the session and added to the context figure
/// before the first real calibration. Does not yet include tool-schema tokens;
/// the provider's first usage report folds those into the calibration anchor.
pub fn estimate_overhead(context: &ContextFiles, reasoning_enabled: bool) -> u64 {
    crate::session::Session::estimate_tokens(&build_preamble(context, reasoning_enabled))
}

/// Retain only the tools whose names appear in `allowlist`. An empty
/// allowlist passes everything through unchanged. Unrecognized names are
/// reported via `eprintln` and `tracing::warn`, with a case-insensitive
/// suggestion when applicable.
pub(crate) fn filter_tools_by_allowlist(
    tools: Vec<DynamicTool>,
    allowlist: &[String],
) -> Vec<DynamicTool> {
    let cleaned: Vec<String> = allowlist
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return tools;
    }
    let allowed: HashSet<String> = cleaned.iter().cloned().collect();
    let available: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    for name in &allowed {
        let matches_tool = available
            .iter()
            .any(|t| t == name || (name == "edit" && t == "edit_patch"));
        if !matches_tool {
            let suggestion = available
                .iter()
                .find(|t| t.eq_ignore_ascii_case(name))
                .map(|s| format!(" (did you mean '{s}'?)"))
                .unwrap_or_default();
            eprintln!("warning: --tools: unknown tool '{name}'{suggestion} (ignored)");
            tracing::warn!("--tools: unknown tool '{name}' (ignored)");
        }
    }
    let is_allowed =
        |name: &str| allowed.contains(name) || (name == "edit_patch" && allowed.contains("edit"));
    if tracing::enabled!(tracing::Level::WARN) {
        // Also list available tools when filtering leaves empty, to help typo discovery.
        let filtered: Vec<_> = tools
            .iter()
            .filter(|t| is_allowed(t.name().as_str()))
            .collect();
        if filtered.is_empty() {
            tracing::warn!(
                "--tools: filter left no tools (allowlist: {:?}); available: {:?}",
                allowed,
                available
            );
        }
    }
    let filtered: Vec<DynamicTool> = tools
        .into_iter()
        .filter(|t| is_allowed(t.name().as_str()))
        .collect();
    if filtered.is_empty() && !allowed.is_empty() {
        eprintln!(
            "warning: --tools filter left no tools; available: {}",
            available.join(", ")
        );
    }
    filtered
}

/// Attach the reasoning level as rig's provider-neutral generation option.
/// `None` leaves the request untouched. A set level always uses
/// `OnUnsupported::Ignore`, so a model or gateway that cannot take it drops
/// the field instead of failing the request. A `reasoning_effort` in the
/// user's `extra_body` (sent as `additional_params`) still wins on the wire.
pub fn with_reasoning(builder: AgentBuilder, reasoning: Option<ReasoningLevel>) -> AgentBuilder {
    match reasoning {
        Some(level) => builder
            .reasoning(level.to_rig())
            .on_unsupported(rig::completion::OnUnsupported::Ignore),
        None => builder,
    }
}

/// Bundled arguments for [`build_agent_inner`] and [`build_btw_agent_inner`].
/// Grouping them lets the provider dispatch in `provider::build_agent` wrap
/// each model variant without repeating an eleven-argument call per match arm.
pub struct AgentBuild<'a> {
    pub cli: &'a Cli,
    pub cfg: &'a Config,
    pub context: &'a ContextFiles,
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub sandbox: Sandbox,
    /// Picks the preamble's reasoning sentence only; nothing on the wire.
    pub reasoning_enabled: bool,
    /// Reasoning level sent to the provider; `None` sends nothing (provider
    /// default). See [`with_reasoning`].
    pub reasoning: Option<ReasoningLevel>,
    pub temperature: Option<f64>,
    /// Provider-specific extra body params (e.g. OpenRouter `provider.order` to
    /// pin Claude to the Anthropic direct route so `cache_control` is honored).
    /// `None` for providers that need no extra routing.
    pub extra_body: Option<serde_json::Value>,
    #[cfg(feature = "mcp")]
    pub mcp_manager: Option<&'a McpClientManager>,
}

pub async fn build_agent_inner(
    model: DynModel<Completion>,
    build: AgentBuild<'_>,
    configure: impl FnOnce(AgentBuilder) -> AgentBuilder,
) -> Agent {
    let AgentBuild {
        cli,
        cfg,
        context,
        permission,
        ask_tx,
        sandbox,
        reasoning_enabled,
        reasoning,
        temperature,
        extra_body: additional_params,
        #[cfg(feature = "mcp")]
        mcp_manager,
    } = build;

    #[cfg(feature = "lsp")]
    let lsp_manager = if cli.resolve_no_tools(cfg) {
        None
    } else {
        cfg.resolve_lsp().map(|c| {
            crate::extras::lsp::LspManager::new(c, std::env::current_dir().unwrap_or_default())
        })
    };

    #[cfg(feature = "rtk")]
    let rtk = if cli.resolve_no_tools(cfg) {
        None
    } else {
        crate::extras::rtk::Rtk::detect(cfg.resolve_rtk()).await
    };

    #[cfg_attr(not(any(feature = "lsp", feature = "rtk")), allow(unused_mut))]
    let mut preamble = build_preamble(context, reasoning_enabled);
    #[cfg(feature = "lsp")]
    if lsp_manager.is_some() {
        preamble.push_str(crate::agent::prompt::LSP_PROMPT);
    }
    #[cfg(feature = "rtk")]
    if rtk.is_some() {
        preamble.push_str(crate::agent::prompt::RTK_PROMPT);
    }

    let mut builder = configure(AgentBuilder::new(model).preamble(&preamble));

    if let Some(params) = additional_params {
        builder = builder.additional_params(params);
    }

    let max_tokens = cli.resolve_max_tokens(cfg);
    builder = builder.max_tokens(max_tokens);

    let max_turns = cli.resolve_max_agent_turns(cfg);
    builder = builder.default_max_turns(max_turns);

    if let Some(temp) = temperature {
        builder = builder.temperature(temp);
    }

    builder = with_reasoning(builder, reasoning);

    if cli.resolve_no_tools(cfg) {
        return builder.build();
    }

    let max_text_file_size = cfg.max_text_file_size;
    let max_read_lines = cfg.resolve_max_read_lines();
    let max_bash_output_lines = cfg.resolve_max_bash_output_lines();
    let max_grep_results = cfg.resolve_max_grep_results();
    let max_find_results = cfg.resolve_max_find_results();
    let max_list_dir_entries = cfg.resolve_max_list_dir_entries();
    let write_tool = tools::WriteTool::new(permission.clone(), ask_tx.clone(), max_text_file_size);
    #[cfg(feature = "lsp")]
    let write_tool = write_tool.with_lsp(lsp_manager.clone());
    let edit_tool: DynamicTool = if tools::edit_system() == EditSystem::Patch {
        let patch_tool = tools::EditPatchTool::new(permission.clone(), ask_tx.clone());
        #[cfg(feature = "lsp")]
        let patch_tool = patch_tool.with_lsp(lsp_manager.clone());
        dynamic_tool(patch_tool)
    } else {
        let edit_tool = tools::EditTool::new(permission.clone(), ask_tx.clone());
        #[cfg(feature = "lsp")]
        let edit_tool = edit_tool.with_lsp(lsp_manager.clone());
        dynamic_tool(edit_tool)
    };
    let base_tools: SmallVec<[DynamicTool; 8]> = SmallVec::from_buf([
        dynamic_tool(tools::ReadTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_text_file_size,
            max_read_lines,
        )),
        dynamic_tool(write_tool),
        edit_tool,
        dynamic_tool(
            tools::BashTool::new(
                permission.clone(),
                ask_tx.clone(),
                sandbox.clone(),
                max_bash_output_lines,
                #[cfg(feature = "rtk")]
                rtk,
            )
            .with_default_timeout_secs(cfg.resolve_bash_timeout_secs()),
        ),
        dynamic_tool(tools::GrepTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_grep_results,
        )),
        dynamic_tool(tools::FindFilesTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_find_results,
        )),
        dynamic_tool(tools::ListDirTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_list_dir_entries,
        )),
        dynamic_tool(tools::WriteTodoList::new(
            permission.clone(),
            ask_tx.clone(),
        )),
    ]);

    #[cfg_attr(
        not(any(
            feature = "subagents",
            feature = "memory",
            feature = "mcp",
            feature = "advisor",
            feature = "lsp"
        )),
        allow(unused_mut)
    )]
    let mut all_tools: Vec<DynamicTool> = base_tools.into_vec();

    #[cfg(feature = "subagents")]
    if cfg.task_enabled.unwrap_or(true) {
        use crate::extras::subagents::task_tool::TaskTool;
        all_tools.push(dynamic_tool(TaskTool::new(
            permission.clone(),
            ask_tx.clone(),
        )));
    }

    #[cfg(feature = "memory")]
    {
        use crate::extras::memory::{MemoryEdit, MemoryRead, MemorySearch, MemoryWrite};
        all_tools.push(dynamic_tool(MemoryWrite::new(
            permission.clone(),
            ask_tx.clone(),
        )));
        all_tools.push(dynamic_tool(MemoryEdit::new(
            permission.clone(),
            ask_tx.clone(),
        )));
        all_tools.push(dynamic_tool(MemoryRead::new(
            permission.clone(),
            ask_tx.clone(),
        )));
        all_tools.push(dynamic_tool(MemorySearch::new(
            permission.clone(),
            ask_tx.clone(),
        )));
    }

    #[cfg(feature = "mcp")]
    if let Some(manager) = &mcp_manager {
        let allow_all = cfg.allow_all_mcp_calls.unwrap_or(false);
        if allow_all && let Some(ref perm) = permission {
            perm.lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_allow_all_mcp_calls(true);
        }
        let mcp_tools = manager
            .collect_tools(permission.clone(), ask_tx.clone())
            .await;
        all_tools.extend(mcp_tools);
    }

    #[cfg(feature = "advisor")]
    if crate::extras::advisor::is_enabled() {
        use crate::extras::advisor::AdvisorTool;
        all_tools.push(dynamic_tool(AdvisorTool::new()));
    }

    #[cfg(feature = "lsp")]
    if let Some(lsp) = &lsp_manager {
        all_tools.push(dynamic_tool(tools::lsp::LspTool::new(lsp.clone())));
    }

    let all_tools = filter_tools_by_allowlist(all_tools, &cli.resolve_tools(cfg));

    #[cfg(feature = "hooks")]
    let all_tools = crate::extras::hooks::wrap_from_global(all_tools, permission.clone());

    let mut server = rig::tool::server::ToolServer::new();
    for tool in all_tools {
        server = server.dynamic_tool(tool);
    }
    builder.tool_server_handle(server.run()).build()
}

/// Dedicated system prompt for the `/btw` side-assistant. Deliberately NOT the
/// main coding `SYSTEM_PROMPT`: that one is all about using read/write/bash
/// tools, so pairing it with "you have no tools" made the model refuse and tell
/// the user to wait for the main agent. This prompt frames `/btw` as a quick,
/// read-only Q&A helper whose only job is to answer the user's question.
const BTW_SYSTEM_PROMPT: &str = "\
You are a fast side-assistant for quick \"by the way\" questions during a coding \
session. The user pressed /btw to ask you something in parallel with the main \
assistant, WITHOUT interrupting it.

Your only job: answer the user's question directly, briefly, and helpfully, using \
the conversation so far and the project context below. Reply in the user's \
language.

Match your length to the question: greetings, thanks, or yes/no questions get a \
ONE-LINE reply. Do NOT volunteer project setup, build, run, or test instructions \
unless the user explicitly asks how to build or run. The project context below is \
background for answering; it is NOT a script to recite.

This is a read-only side channel: you have read-only tools (read, grep, \
find_files, list_dir) to look things up, but you CANNOT write files, run \
commands, or change anything, and your reply is NOT saved to the conversation. \
Use the read tools when answering needs a file you do not already have in \
context, and keep it to what the question asks. Do NOT attempt or plan the main \
task, and do NOT tell the user to wait for the main assistant; just answer what \
they asked.";

/// Max model turns for a `/btw` side question. Higher than 1 so it can read a
/// file (or grep) and then answer, but small to keep side questions quick.
const BTW_MAX_TURNS: usize = 8;

/// Builds the isolated `/btw` agent: a lightweight read-only Q&A helper with the
/// project context for reference, NO tools, and a single turn. Never mutates the
/// session.
pub fn build_btw_agent_inner(model: DynModel<Completion>, build: AgentBuild<'_>) -> Agent {
    let AgentBuild {
        cli,
        cfg,
        context,
        permission,
        ask_tx,
        temperature,
        extra_body: additional_params,
        ..
    } = build;

    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let mut preamble = String::new();
    preamble.push_str(BTW_SYSTEM_PROMPT);

    // Project context, for reference only — NOT instructions to act on.
    let has_ctx = context.agents.as_deref().is_some_and(|s| !s.is_empty()) || !cwd.is_empty();
    if has_ctx {
        preamble.push_str("\n\n## Project context (for reference)\n");
    }
    if let Some(agents) = context.agents.as_deref()
        && !agents.is_empty()
    {
        preamble.push('\n');
        preamble.push_str(agents);
    }
    #[cfg(feature = "archmd")]
    if let Some(arch) = context.architecture.as_deref()
        && !arch.is_empty()
    {
        preamble.push_str("\n\n");
        preamble.push_str(arch);
    }
    if let Some(p) = context.current_prompt.as_deref()
        && !p.is_empty()
    {
        preamble.push_str("\n\n");
        preamble.push_str(p);
    }
    if !cwd.is_empty() {
        preamble.push_str("\n\nCurrent working directory: ");
        preamble.push_str(&cwd);
    }
    #[cfg(feature = "memory")]
    crate::extras::memory::append_memory_block(&mut preamble, context.memory.as_deref());

    if let Some(s) = crate::session::storage::load_suffix() {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(&s);
    }

    let max_tokens = cli.resolve_max_tokens(cfg);

    // Honor --no-tools: fall back to a pure-context, single-turn answer.
    if cli.resolve_no_tools(cfg) {
        let mut builder = AgentBuilder::new(model)
            .preamble(&preamble)
            .default_max_turns(1)
            .max_tokens(max_tokens);
        if let Some(params) = additional_params.clone() {
            builder = builder.additional_params(params);
        }
        if let Some(temp) = temperature {
            builder = builder.temperature(temp);
        }
        return builder.build();
    }

    // Read-only tools only (read/grep/find_files/list_dir): a side question can
    // look things up, but has no write/edit/bash, so it still has no side
    // effects to roll back and never mutates the session. Allow multiple turns
    // so it can read then answer. Respects --tools allowlist as an intersection
    // (so --tools read,write still only gives read for btw).
    let max_text_file_size = cfg.max_text_file_size;
    let max_read_lines = cfg.resolve_max_read_lines();
    let max_grep_results = cfg.resolve_max_grep_results();
    let max_find_results = cfg.resolve_max_find_results();
    let max_list_dir_entries = cfg.resolve_max_list_dir_entries();
    let mut read_tools: Vec<DynamicTool> = vec![
        dynamic_tool(tools::ReadTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_text_file_size,
            max_read_lines,
        )),
        dynamic_tool(tools::GrepTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_grep_results,
        )),
        dynamic_tool(tools::FindFilesTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_find_results,
        )),
        dynamic_tool(tools::ListDirTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_list_dir_entries,
        )),
    ];
    // Respect --tools: intersection with read-only set, silently (no warnings for
    // valid-but-not-applicable tools like `write`).
    {
        let allowlist = cli.resolve_tools(cfg);
        let cleaned: Vec<String> = allowlist
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !cleaned.is_empty() {
            let allowed: std::collections::HashSet<String> = cleaned.into_iter().collect();
            read_tools.retain(|t| allowed.contains(t.name().as_str()));
        }
    }

    let mut builder = AgentBuilder::new(model)
        .preamble(&preamble)
        .default_max_turns(BTW_MAX_TURNS)
        .max_tokens(max_tokens);

    if let Some(params) = additional_params {
        builder = builder.additional_params(params);
    }

    if let Some(temp) = temperature {
        builder = builder.temperature(temp);
    }

    let mut server = rig::tool::server::ToolServer::new();
    for tool in read_tools {
        server = server.dynamic_tool(tool);
    }
    builder.tool_server_handle(server.run()).build()
}
