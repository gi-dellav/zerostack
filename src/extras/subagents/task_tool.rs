use std::time::Duration;

use futures::future::join_all;
use rig::tool::Tool;
use serde::Deserialize;

use crate::agent::tools::{ToolError, check_perm};
use crate::extras::subagents::builder;
use crate::extras::subagents::{clone_subagent_event_tx, with_config};
use crate::extras::truncate::truncate_cjk;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;

/// Per-subagent wall-clock timeout. If a subagent doesn't finish within this
/// window its output is replaced with a timeout marker and the remaining tasks
/// continue independently.
const SUBAGENT_TIMEOUT: Duration = Duration::from_secs(300);

/// Hard cap on a single subagent's response, protecting the main agent's
/// context window from a runaway multi-megabyte exploration result.
const MAX_SUBAGENT_RESPONSE_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
pub struct TaskArgs {
    /// One or more exploration prompts. When multiple are provided,
    /// they are explored in parallel subagents and results are combined.
    pub prompts: Vec<String>,
}

pub struct TaskTool {
    permission: Option<PermCheck>,
    ask_tx: Option<AskSender>,
}

impl TaskTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>) -> Self {
        Self { permission, ask_tx }
    }
}

impl Tool for TaskTool {
    const NAME: &'static str = "task";
    type Error = ToolError;
    type Args = TaskArgs;
    type Output = String;

    fn description(&self) -> String {
        "Search and investigate the codebase via a fresh-context subagent. \
Use for any cross-file question: where is X used, how does Y work, \
find/list/count all X across the codebase, what calls Z, audit Q. \
The subagent reads, greps, finds files, lists directories, accesses memory, \
and returns a verified summary. \
More reliable than running multiple grep/read calls yourself; the subagent \
enumerates completely without truncation gaps or synthesis errors across partial views. \
Multiple prompts run in parallel. \
Skip only for known-location work: reading one identified file, \
editing in a known location, grepping for a literal you will act on immediately."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "prompts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Investigation prompt for the subagent. Use one for a focused question, or multiple to run independent investigations in parallel. Examples: 'List all tests in this project', 'Where is config loaded?', 'How does the agent loop work?'"
                }
            },
            "required": ["prompts"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: TaskArgs,
    ) -> Result<String, ToolError> {
        if args.prompts.is_empty() {
            return Err(ToolError::Msg("task: prompts must not be empty".into()));
        }

        check_perm(
            &self.permission,
            &self.ask_tx,
            Self::NAME,
            &args.prompts.join(" | "),
        )
        .await?;

        let (client, model_name, max_turns, config) = with_config(|cfg| {
            (
                cfg.client.clone(),
                cfg.model_name.clone(),
                cfg.max_turns,
                cfg.config.clone(),
            )
        })?;

        let subagent_event_tx = clone_subagent_event_tx();

        #[cfg(feature = "archmd")]
        let architecture = with_config(|cfg| cfg.architecture.clone())?;
        #[cfg(not(feature = "archmd"))]
        let architecture: Option<String> = None;

        // Spawn one task per prompt, each guarded by a wall-clock timeout.
        // AbortHandles are stored in a guard so that if the parent future is
        // dropped (user cancels, session exits) all in-flight subagents are
        // aborted rather than leaking.
        let mut abort_handles: Vec<tokio::task::AbortHandle> = Vec::new();
        let mut handles = Vec::with_capacity(args.prompts.len());
        for (i, prompt_text) in args.prompts.iter().enumerate() {
            let prompt_text = prompt_text.clone();
            let model = client.completion_model(model_name.clone());
            let event_tx = subagent_event_tx.clone();
            let architecture = architecture.clone();
            let config = config.clone();
            let permission = self.permission.clone();
            let join_handle = tokio::spawn(async move {
                #[cfg(feature = "hooks")]
                let prompt_text =
                    match crate::extras::hooks::dispatch_subagent_start("explore").await {
                        Some(extra) => format!("{extra}\n\n{prompt_text}"),
                        None => prompt_text,
                    };
                let agent = builder::build_explore_agent(
                    model,
                    permission,
                    max_turns,
                    &config,
                    architecture,
                )
                .await;
                let result = tokio::time::timeout(
                    SUBAGENT_TIMEOUT,
                    crate::agent::runner::run_subagent(
                        &agent,
                        &prompt_text,
                        max_turns,
                        event_tx.as_ref(),
                        &config.retry,
                    ),
                )
                .await;
                #[cfg(feature = "hooks")]
                if let Ok(Ok(response)) = &result
                    && let crate::extras::hooks::SubagentStopGate::Continue { reason } =
                        crate::extras::hooks::dispatch_subagent_stop("explore", false).await
                {
                    tracing::info!("hooks: SubagentStop forced continuation: {reason}");
                    let continuation = format!("{response}\n\n{reason}");
                    let retried = tokio::time::timeout(
                        SUBAGENT_TIMEOUT,
                        crate::agent::runner::run_subagent(
                            &agent,
                            &continuation,
                            max_turns,
                            event_tx.as_ref(),
                            &config.retry,
                        ),
                    )
                    .await;
                    if let Ok(Ok(retried)) = retried {
                        return (i, prompt_text, Ok(retried));
                    }
                }
                match result {
                    Ok(Ok(response)) => (i, prompt_text, Ok(response)),
                    Ok(Err(e)) => (i, prompt_text, Err(format!("[error: {}]", e))),
                    Err(_elapsed) => (
                        i,
                        prompt_text,
                        Err("[timeout: subagent exceeded 300s]".to_string()),
                    ),
                }
            });
            abort_handles.push(join_handle.abort_handle());
            handles.push(join_handle);
        }

        // Abort guard — if this future is dropped, all subagents are cancelled.
        // Created after all spawns complete: the window between first spawn and
        // guard creation is negligible in practice (no .await in between).
        let _guard = SubagentGuard {
            handles: abort_handles,
        };

        let results = join_all(handles).await;

        let mut outputs: Vec<(usize, String, String)> = Vec::new();
        for r in results {
            match r {
                Ok((i, prompt_text, Ok(response))) => {
                    outputs.push((
                        i,
                        prompt_text,
                        truncate_cjk(
                            &response,
                            MAX_SUBAGENT_RESPONSE_BYTES,
                            &format!(
                                "\n…[subagent response truncated at {}B]",
                                MAX_SUBAGENT_RESPONSE_BYTES
                            ),
                        ),
                    ));
                }
                Ok((i, prompt_text, Err(e))) => {
                    outputs.push((i, prompt_text, e));
                }
                Err(e) => {
                    outputs.push((
                        outputs.len(),
                        "(unknown)".to_string(),
                        format!("[task panicked: {}]", e),
                    ));
                }
            }
        }

        outputs.sort_by_key(|(i, _, _)| *i);

        Ok(combine_results(&outputs))
    }
}

/// Combine per-task outputs into a single Markdown string, ordered by the
/// original prompt index. Multiple tasks get `## Task N:` headings; a single
/// task is emitted as-is.
pub(crate) fn combine_results(outputs: &[(usize, String, String)]) -> String {
    let mut combined = String::new();
    for (idx, (_, prompt_text, response)) in outputs.iter().enumerate() {
        if outputs.len() > 1 {
            if idx > 0 {
                combined.push('\n');
            }
            let label = prompt_text.chars().take(60).collect::<String>();
            combined.push_str(&format!("## Task {}: {}\n\n", idx + 1, label));
        }
        combined.push_str(response);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    combined
}

/// Aborts all registered subagent tasks on drop. If the parent agent cancels
/// the `task` tool call (e.g. the session ends or the loop exits), in-flight
/// subagents are stopped immediately rather than leaking.
struct SubagentGuard {
    handles: Vec<tokio::task::AbortHandle>,
}

impl Drop for SubagentGuard {
    fn drop(&mut self) {
        for h in &self.handles {
            h.abort();
        }
    }
}
