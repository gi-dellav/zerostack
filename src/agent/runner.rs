use std::collections::HashMap;

use compact_str::CompactString;
use futures::StreamExt;
use rig::agent::{Agent, MultiTurnStreamItem, StreamingResult};
use rig::completion::message::UserContent;
use rig::completion::{Message, Usage};
use rig::message::ToolResultContent;
use rig::streaming::{Item, StreamEvent};
use tokio::sync::mpsc;

use crate::event::{AgentEvent, BtwEvent};
#[cfg(feature = "hooks")]
use crate::extras::hooks::LoopInfo;
use crate::retry::{self, RetryConfig};
use crate::session::{MessageRole, Session};
use crate::ui::state::TurnUsage;

pub struct AgentRunner {
    pub event_rx: mpsc::Receiver<AgentEvent>,
    /// Cancels the underlying agent task. Without this a superseded or
    /// interrupted run keeps driving its stream — and therefore keeps executing
    /// tools (edit/write/bash) — invisibly. Aborting stops it for real.
    pub abort_handle: tokio::task::AbortHandle,
}

/// Handle to an in-flight `/btw` side-question task. The `abort_handle` lets the
/// UI cancel the side question (e.g. on Ctrl-C) without touching the main agent.
pub struct BtwRunner {
    pub abort_handle: tokio::task::AbortHandle,
}

/// A user prompt together with the media attached to it.
///
/// The text and the attachments travel as ONE user message: providers that
/// require alternating user/assistant roles (Anthropic rejects two user
/// turns in a row) reject a prompt that arrives as a separate message.
#[derive(Debug, Clone, Default)]
pub struct UserPrompt {
    pub text: String,
    // Without the `multimodal` feature nothing ever attaches media.
    #[cfg_attr(not(feature = "multimodal"), allow(dead_code))]
    pub media: Vec<crate::media::MediaRef>,
}

impl UserPrompt {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            media: Vec::new(),
        }
    }

    /// The rig message for this prompt: the text, then every attachment.
    pub fn to_message(&self) -> Message {
        #[cfg(feature = "multimodal")]
        {
            let mut content = vec![UserContent::text(self.text.clone())];
            content.extend(crate::extras::multimodal::user_contents(&self.media));
            Message::User { content }
        }
        #[cfg(not(feature = "multimodal"))]
        {
            Message::User {
                content: vec![UserContent::text(self.text.clone())],
            }
        }
    }
}

/// Start one streamed run of `agent` for `prompt` over `history`, retrying a
/// retryable first-item failure per `retry_config`.
async fn start_stream(
    agent: &Agent,
    prompt: UserPrompt,
    history: Vec<Message>,
    retry_config: &RetryConfig,
) -> Result<StreamingResult, anyhow::Error> {
    retry::retry_stream_chat(retry_config, || {
        let p = prompt.to_message();
        let h = history.clone();
        async move {
            agent
                .prompt(p)
                .history(h)
                .max_invalid_tool_call_retries(5)
                .stream()
        }
    })
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Spawn an isolated, single-turn, tool-less side-question run. The full result
/// is delivered as a single [`BtwEvent::Done`] (or [`BtwEvent::Error`]) tagged
/// with `id`. Unlike [`spawn_agent`], it never registers a subagent event sink
/// and never mutates the session.
pub fn spawn_btw(
    agent: Agent,
    prompt: String,
    history: Vec<Message>,
    event_tx: mpsc::Sender<BtwEvent>,
    id: u32,
    retry_config: RetryConfig,
) -> BtwRunner {
    let join = tokio::spawn(async move {
        let mut stream =
            match start_stream(&agent, UserPrompt::text(prompt), history, &retry_config).await {
                Ok(s) => s,
                Err(e) => {
                    let _ = event_tx
                        .send(BtwEvent::Error {
                            id,
                            message: CompactString::new(e.to_string()),
                        })
                        .await;
                    return;
                }
            };

        let mut acc = String::new();

        while let Some(item) = stream.next().await {
            match item {
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text,
                    ..
                }))) => acc.push_str(&text),
                Ok(MultiTurnStreamItem::FinalResponse(res)) => {
                    let usage = res.usage();
                    let response_text = res.output();
                    let response = if response_text.is_empty() {
                        CompactString::from(acc.as_str())
                    } else {
                        CompactString::from(response_text)
                    };
                    let _ = event_tx
                        .send(BtwEvent::Done {
                            id,
                            response,
                            input_tokens: usage.input_tokens.unwrap_or(0),
                            output_tokens: usage.output_tokens.unwrap_or(0),
                            cached_input_tokens: usage.cached_input_tokens.unwrap_or(0),
                            cache_creation_input_tokens: usage
                                .cache_creation_input_tokens
                                .unwrap_or(0),
                        })
                        .await;
                    return;
                }
                Err(e) => {
                    let _ = event_tx
                        .send(BtwEvent::Error {
                            id,
                            message: CompactString::new(e.to_string()),
                        })
                        .await;
                    return;
                }
                _ => {}
            }
        }

        let _ = event_tx
            .send(BtwEvent::Error {
                id,
                message: CompactString::new("side question ended without a response"),
            })
            .await;
    });

    BtwRunner {
        abort_handle: join.abort_handle(),
    }
}

pub fn convert_history(session: &Session) -> Vec<Message> {
    let (summary, first_kept) = session.compacted_context();
    let remaining = session.messages.len().saturating_sub(first_kept);
    let extra = if summary.is_some() { 1 } else { 0 };
    let mut messages = Vec::with_capacity(remaining + extra);

    // The compaction summary is emitted as an Assistant message rather
    // than a System message: the agent already has a System preamble
    // (SYSTEM_PROMPT + mode prompt + context files), and some model chat
    // templates (notably Qwen 3.x) refuse any System message past
    // position 0. Assistant role also produces clean User↔Assistant
    // alternation when the next user prompt arrives, which reads as
    // "the agent recaps what it did, then the user continues" — a
    // natural resumed-conversation shape. The "[Recap of my prior work
    // in this conversation]" prefix labels the message as a self-recap
    // so the agent doesn't treat it as a fresh continuation of its own
    // voice.
    if let Some(summary) = summary {
        messages.push(Message::assistant(format!(
            "[Recap of my prior work in this conversation]\n{}",
            summary
        )));
    }

    let native_tool_history = native_tool_history_enabled();
    let mut tool_run = crate::agent::tool_history::ToolRun::default();

    for msg in &session.messages[first_kept..] {
        // Tool transcript records are a run of their own: replayed as native
        // tool messages when they can be, tagged text otherwise (see
        // `agent::tool_history`). The run is flushed before any other message.
        if matches!(
            msg.role,
            MessageRole::ToolCall | MessageRole::ToolResult | MessageRole::SubagentToolCall
        ) {
            if native_tool_history {
                tool_run.push(msg);
            } else {
                messages.push(crate::agent::tool_history::tagged_tool_message(
                    msg.role,
                    &msg.content,
                ));
            }
            continue;
        }
        messages.extend(tool_run.flush());

        match msg.role {
            MessageRole::User => {
                // A user message that carried attachments keeps them: the
                // media is read from disk and travels with the text, so the
                // model still sees the image in later turns.
                #[cfg(feature = "multimodal")]
                if !msg.media.is_empty() {
                    messages.push(
                        UserPrompt {
                            text: msg.content.to_string(),
                            media: msg.media.clone(),
                        }
                        .to_message(),
                    );
                    continue;
                }
                messages.push(Message::user(msg.content.to_string()));
            }
            MessageRole::Assistant => messages.push(Message::assistant(msg.content.to_string())),
            // Convert System transcript records to Assistant for the same
            // reason as the summary above: the templates that reject
            // mid-stream System roles tolerate Assistant, and code-symmetry
            // with the summary push keeps the resumed-conversation shape
            // consistent.
            MessageRole::System => messages.push(Message::assistant(msg.content.to_string())),
            // Handled above: a tool record never reaches this match.
            MessageRole::ToolCall | MessageRole::ToolResult | MessageRole::SubagentToolCall => {}
        }
    }
    messages.extend(tool_run.flush());

    messages
}

/// Whether `convert_history` replays recorded tool activity as native
/// tool-call/result messages (default) instead of `[ToolCall]: …` Assistant
/// text. Process-global: set once from config at startup
/// (`native_tool_history`), read by the pure conversion.
static NATIVE_TOOL_HISTORY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Set the `native_tool_history` mode. Called once at startup from config.
pub fn set_native_tool_history(enabled: bool) {
    NATIVE_TOOL_HISTORY.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn native_tool_history_enabled() -> bool {
    NATIVE_TOOL_HISTORY.load(std::sync::atomic::Ordering::Relaxed)
}

/// A final response that mimics the tagged transcript rendering
/// (`[ToolCall]: …`) is a tool call the model wrote as text: the turn must be
/// re-prompted, not shipped as the answer.
const TEXT_TOOLCALL_TAGS: &[&str] = &["[ToolCall]:", "[ToolResult]:", "[SubagentToolCall]:"];

/// How many consecutive text-format tool calls to re-prompt through before
/// releasing the text to the user.
pub(crate) const MAX_FAKE_TOOLCALL_RETRIES: u32 = 2;

/// The corrective prompt sent after a text-format tool call.
const TEXT_TOOLCALL_NUDGE: &str = "\
Your previous response wrote a tool call as plain text in the `[ToolCall]:` \
transcript format. Those bracketed lines in the history are a rendering of your \
own past tool calls, not something you say. Do not write tool calls as text: \
execute the intended action now through the actual tool-calling interface.";

/// Whether `output` is a tool call the model wrote as plain text: any line
/// that, with leading whitespace stripped, starts with one of the tags
/// `convert_history` renders past tool activity with.
pub(crate) fn is_text_form_toolcall(output: &str) -> bool {
    output.lines().any(|line| {
        TEXT_TOOLCALL_TAGS
            .iter()
            .any(|tag| line.trim_start().starts_with(tag))
    })
}

/// Builds the forked context for a `/btw` side question: the committed
/// conversation history, plus — when the main agent is mid-task — a synthesized
/// note describing the in-flight turn so the side question can see what the
/// agent is doing right now. The returned messages are a by-value snapshot; the
/// session is never mutated, so there is nothing to roll back afterwards.
pub fn build_btw_snapshot(
    session: &Session,
    turn_trace: &[CompactString],
    main_running: bool,
) -> Vec<Message> {
    let mut snapshot = convert_history(session);
    if main_running && !turn_trace.is_empty() {
        snapshot.push(Message::user(format!(
            "(Context only — the main assistant is working in parallel right now. \
Its progress so far this turn:\n{}\nThe last step may still be running. Use this \
only if the user's question is about what the main assistant is doing.)",
            turn_trace.join("\n")
        )));
    }
    snapshot
}

pub fn spawn_agent(
    agent: Agent,
    prompt: UserPrompt,
    history: Vec<Message>,
    retry_config: RetryConfig,
    // `--loop` iteration/active state, for the `Stop` hook envelope's
    // `loop_iteration`/`loop_active` fields (per-iteration reset of
    // `stop_hook_active`/the block cap falls out for free: each iteration is
    // a fresh call to this function). `None` outside loop mode.
    #[cfg(feature = "hooks")] loop_info: Option<LoopInfo>,
) -> AgentRunner {
    let (event_tx, event_rx) = mpsc::channel::<AgentEvent>(32);

    // The global subagent sink holds only a weak handle (see
    // `set_subagent_event_tx`), so it never keeps this channel open on its own.
    #[cfg(feature = "subagents")]
    crate::extras::subagents::set_subagent_event_tx(&event_tx);

    let watcher_tx = event_tx.clone();
    let join = tokio::spawn(async move {
        tracing::debug!(
            "spawn_agent: prompt_len={}, media={}, history_len={}, max_attempts={}",
            prompt.text.len(),
            prompt.media.len(),
            history.len(),
            retry_config.max_attempts,
        );
        // The conversation handed to rig's own multi-turn loop. Each completed
        // run appends its transcript (`PromptResponse::messages`), so a
        // Stop-hook continuation resumes from the exact committed state.
        let mut conversation: Vec<Message> = history;
        let mut current_prompt = prompt.clone();
        let mut empty_response_count: u32 = 0;
        const MAX_EMPTY_RESPONSES: u32 = 5;
        // Consecutive final responses that mimicked the tagged transcript
        // rendering of a tool call, bounded like the Stop-hook cap.
        let mut fake_toolcall_retries: u32 = 0;
        #[cfg(feature = "hooks")]
        let mut stop_hook_active = false;
        #[cfg(feature = "hooks")]
        let mut consecutive_stop_blocks: u32 = 0;
        #[cfg(feature = "hooks")]
        const MAX_STOP_BLOCKS: u32 = 8;
        // Usage of the most recent provider call, across Stop-hook
        // continuations: its prompt size is the real context size, which is
        // what `Done` carries for calibration.
        let mut last_call = TurnUsage::default();

        loop {
            let mut stream = match start_stream(
                &agent,
                current_prompt.clone(),
                conversation.clone(),
                &retry_config,
            )
            .await
            {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!("agent stream failed to start: {e}");
                    let _ = event_tx
                        .send(AgentEvent::Error(CompactString::new(e.to_string())))
                        .await;
                    return;
                }
            };

            // In-flight calls by rig `CallId`. A map, not a single slot:
            // providers may stream a whole batch of parallel `ToolCall`s before
            // any of their results, so pairing by "most recent call" records
            // the wrong name against a result.
            let mut pending_tool_names: HashMap<String, String> = HashMap::new();
            let mut made_tool_progress = false;
            let mut response: Option<rig::agent::PromptResponse> = None;

            while let Some(item) = stream.next().await {
                match item {
                    Ok(MultiTurnStreamItem::StreamAssistantItem(item)) => match item {
                        Item::Event(StreamEvent::Text { text, .. }) => {
                            let _ = event_tx
                                .send(AgentEvent::Token(CompactString::from(text)))
                                .await;
                        }
                        Item::Event(StreamEvent::Reasoning { text, .. }) if !text.is_empty() => {
                            let _ = event_tx
                                .send(AgentEvent::Reasoning(CompactString::from(text)))
                                .await;
                        }
                        _ => {}
                    },
                    Ok(MultiTurnStreamItem::ToolCall { tool_call }) => {
                        made_tool_progress = true;
                        let call_id = tool_call.id.to_string();
                        let tool_name = tool_call.function.name.to_string();
                        let args = serde_json::Value::Object(tool_call.function.arguments);
                        tracing::debug!(
                            "agent tool start: name={}, args_len={}",
                            tool_name,
                            args.to_string().len(),
                        );
                        pending_tool_names.insert(call_id.clone(), tool_name.clone());
                        let _ = event_tx
                            .send(AgentEvent::ToolCall {
                                call_id: CompactString::from(call_id),
                                name: CompactString::from(tool_name),
                                args,
                            })
                            .await;
                    }
                    Ok(MultiTurnStreamItem::ToolResult { tool_result }) => {
                        let call_id = tool_result.call.to_string();
                        let tool_name = CompactString::new(
                            pending_tool_names
                                .remove(&call_id)
                                .unwrap_or_else(|| tool_result.name.to_string()),
                        );
                        let mut output = String::new();
                        for c in tool_result.content.iter() {
                            if let ToolResultContent::Text(t) = c {
                                if !output.is_empty() {
                                    output.push('\n');
                                }
                                output.push_str(&t.text);
                            }
                        }
                        tracing::debug!(
                            "agent tool result: name={}, output_len={}",
                            tool_name,
                            output.len(),
                        );
                        let _ = event_tx
                            .send(AgentEvent::ToolResult {
                                call_id: CompactString::from(call_id),
                                name: tool_name,
                                output: CompactString::from(output),
                            })
                            .await;
                    }
                    Ok(MultiTurnStreamItem::CompletionCall(call)) => {
                        let usage = call.usage;
                        tracing::debug!(
                            "agent completion: input_tokens={:?}, output_tokens={:?}",
                            usage.input_tokens,
                            usage.output_tokens,
                        );
                        last_call = TurnUsage {
                            input_tokens: usage.input_tokens.unwrap_or(0),
                            output_tokens: usage.output_tokens.unwrap_or(0),
                            cached_input_tokens: usage.cached_input_tokens.unwrap_or(0),
                            cache_creation_input_tokens: usage
                                .cache_creation_input_tokens
                                .unwrap_or(0),
                        };
                        let _ = event_tx
                            .send(AgentEvent::CompletionCall {
                                input_tokens: last_call.input_tokens,
                                output_tokens: last_call.output_tokens,
                                cached_input_tokens: last_call.cached_input_tokens,
                                cache_creation_input_tokens: last_call.cache_creation_input_tokens,
                            })
                            .await;
                    }
                    Ok(MultiTurnStreamItem::FinalResponse(res)) => {
                        response = Some(res);
                    }
                    Err(e) => {
                        tracing::error!("agent stream error: {e}");
                        let _ = event_tx
                            .send(AgentEvent::Error(CompactString::new(e.to_string())))
                            .await;
                        return;
                    }
                    _ => {}
                }
            }

            let Some(res) = response else {
                let _ = event_tx
                    .send(AgentEvent::Error(CompactString::from(
                        "agent stream ended without a final response",
                    )))
                    .await;
                return;
            };

            if !res.messages.is_empty() {
                conversation.extend(res.messages.iter().cloned());
            }

            // A tool call written as plain text in the `[ToolCall]: …`
            // transcript format: the turn is stuck, not finished. Re-prompt
            // over the committed conversation, then release the text to the
            // user rather than looping.
            if is_text_form_toolcall(&res.output()) {
                fake_toolcall_retries += 1;
                if fake_toolcall_retries > MAX_FAKE_TOOLCALL_RETRIES {
                    tracing::warn!(
                        "agent: {MAX_FAKE_TOOLCALL_RETRIES} consecutive text-format tool calls; releasing to user"
                    );
                } else {
                    tracing::info!(
                        "agent: final response mimics a tagged transcript tool call; re-prompting ({fake_toolcall_retries}/{MAX_FAKE_TOOLCALL_RETRIES})"
                    );
                    current_prompt = UserPrompt::text(TEXT_TOOLCALL_NUDGE);
                    continue;
                }
            }

            if !res.output().is_empty() {
                #[cfg(feature = "hooks")]
                if let crate::extras::hooks::StopGate::Continue { reason } =
                    crate::extras::hooks::dispatch_stop(
                        stop_hook_active,
                        loop_info.map(|info| u64::from(info.iteration)),
                        loop_info.map(|info| info.active),
                    )
                    .await
                {
                    consecutive_stop_blocks += 1;
                    if consecutive_stop_blocks <= MAX_STOP_BLOCKS {
                        stop_hook_active = true;
                        tracing::info!(
                            "hooks: Stop hook forced continuation ({consecutive_stop_blocks}/{MAX_STOP_BLOCKS}): {reason}"
                        );
                        // The hook's continuation is a plain instruction. The
                        // attachments of the original turn are already part
                        // of the committed conversation.
                        current_prompt = UserPrompt::text(reason);
                        continue;
                    }
                    tracing::warn!(
                        "hooks: Stop block cap ({MAX_STOP_BLOCKS}) reached without progress; forcing release"
                    );
                }
                let _ = event_tx
                    .send(AgentEvent::Done {
                        response: CompactString::from(res.output()),
                        last_call,
                    })
                    .await;
                return;
            }

            if made_tool_progress {
                empty_response_count = 0;
            }
            empty_response_count += 1;
            if empty_response_count >= MAX_EMPTY_RESPONSES {
                tracing::warn!(
                    "agent: {MAX_EMPTY_RESPONSES} consecutive empty responses, aborting"
                );
                let _ = event_tx
                    .send(AgentEvent::Error(CompactString::from(
                        "Agent returned empty response too many times, aborting.",
                    )))
                    .await;
                return;
            }
            // Do not echo the original user prompt verbatim: repeating it after
            // a thought-only reply makes local models loop on empty output.
            current_prompt = UserPrompt::text(
                "Your previous reply had no visible answer or tool call. Either call a tool to continue or write your answer directly.",
            );
        }
    });

    let abort_handle = join.abort_handle();
    tokio::spawn(watch_agent_task(join, watcher_tx));

    AgentRunner {
        event_rx,
        abort_handle,
    }
}

/// Message delivered when the agent task dies without sending `Done`/`Error`.
pub(crate) const AGENT_TASK_PANICKED: &str = "agent task panicked; the turn was aborted";
pub(crate) const AGENT_TASK_CANCELLED: &str = "agent task was cancelled";

/// Waits for the agent task and turns an abnormal end (panic or abort) into an
/// [`AgentEvent::Error`], so the consumer never waits forever for a terminal
/// event. A normal return has already sent `Done`/`Error` itself. Once the
/// task is gone the global subagent sink is cleared too, so nothing can keep
/// the finished run's channel alive.
pub(crate) async fn watch_agent_task(
    join: tokio::task::JoinHandle<()>,
    event_tx: mpsc::Sender<AgentEvent>,
) {
    let result = join.await;
    #[cfg(feature = "subagents")]
    crate::extras::subagents::clear_subagent_event_tx(&event_tx);
    if let Err(e) = result {
        let msg = if e.is_panic() {
            tracing::error!("agent task panicked: {e}");
            AGENT_TASK_PANICKED
        } else {
            AGENT_TASK_CANCELLED
        };
        // An aborted run's receiver is usually gone already; that's fine.
        let _ = event_tx
            .send(AgentEvent::Error(CompactString::from(msg)))
            .await;
    }
}

/// Headless (`-p`, `--loop`) counterpart to [`spawn_agent`]. Drives rig's own
/// multi-turn loop and prints tokens as they stream. A `Stop` hook forces one
/// more turn by starting a fresh run over the committed transcript.
// The binary goes through `run_print_with_ceiling`; tests drive this wrapper.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn run_print(
    agent: &Agent,
    prompt: &str,
    pure_stdout: bool,
    retry_config: &RetryConfig,
    // Prior turns from a resumed session (e.g. `--continue`), converted via
    // `convert_history`.
    history: Vec<Message>,
    #[cfg(feature = "hooks")] loop_info: Option<LoopInfo>,
) -> anyhow::Result<PrintOutcome> {
    run_print_with_ceiling(
        agent,
        prompt,
        pure_stdout,
        retry_config,
        history,
        #[cfg(feature = "hooks")]
        loop_info,
        None,
    )
    .await
}

/// Mid-turn compaction settings for a headless run: the `-p` counterpart of
/// the TUI's `CompletionCall` pressure check (`App`, `mid_turn_compact_threshold`).
#[derive(Clone, Copy, Debug)]
pub struct MidTurnCeiling {
    pub context_window: u64,
    pub threshold: f64,
    pub anthropic_native: bool,
    /// Set right after a compaction. If the next provider call is still over
    /// the threshold, compacting again cannot help (mirrors the TUI's
    /// `awaiting_compaction_relief`); any call under it clears the flag.
    pub awaiting_relief: bool,
    /// Calls allowed over the threshold before the run stops again. Set to 1
    /// when compaction cannot help, so the respawned run always makes progress.
    pub grace_calls: u32,
}

/// Why a headless run stopped early: the completion that crossed the ceiling
/// returned tool calls, they all ran, and the run stopped before the next
/// request, so no finished work is thrown away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidTurnStop {
    /// Prompt pressure crossed the threshold: compact and resume.
    Compact { prompt_tokens: u64 },
    /// Still over the threshold right after a compaction: compacting again
    /// now would not help, so the caller lets a call through instead.
    Exhausted { prompt_tokens: u64 },
}

/// [`run_print`] with an optional mid-turn ceiling. When the real
/// provider-reported prompt of a call crosses `ceiling.threshold *
/// ceiling.context_window` and that completion asked for tools, the run stops
/// once those tools have returned and [`PrintOutcome::mid_turn_stop`] says
/// why; the caller compacts and resumes.
pub async fn run_print_with_ceiling(
    agent: &Agent,
    prompt: &str,
    pure_stdout: bool,
    retry_config: &RetryConfig,
    history: Vec<Message>,
    #[cfg(feature = "hooks")] loop_info: Option<LoopInfo>,
    mut ceiling: Option<MidTurnCeiling>,
) -> anyhow::Result<PrintOutcome> {
    let mut mid_turn_stop: Option<MidTurnStop> = None;
    // Set at an over-threshold completion; becomes `mid_turn_stop` once that
    // completion's tool calls have all returned.
    let mut stop_after_tools: Option<MidTurnStop> = None;
    // Per-call usage, summed: the run's usage when it stops before rig's
    // `FinalResponse` (which is what normally carries the totals).
    let mut calls_usage = Usage::default();
    let mut conversation = history;
    let mut current_prompt = prompt.to_string();
    let mut full_response = String::new();
    let mut recorded_interactions: Vec<ToolInteraction> = Vec::new();
    // Subagent tool calls reach this loop on a side channel rather than as
    // stream items: `run_subagent` sends them from the tokio task the `task`
    // tool spawned, concurrently with this turn's own stream.
    #[cfg(feature = "subagents")]
    let (subagent_tx, mut subagent_rx) = mpsc::channel::<AgentEvent>(32);
    #[cfg(feature = "subagents")]
    crate::extras::subagents::set_subagent_event_tx(&subagent_tx);
    #[cfg(feature = "subagents")]
    let _subagent_tx = subagent_tx;
    #[cfg(feature = "subagents")]
    let mut pending_subagent_calls: Vec<SubagentCall> = Vec::new();
    let mut usage = Usage::default();
    let mut continue_turn = true;
    // The instruction that starts the next run: a Stop hook's reason or the
    // text-format-tool-call nudge.
    let mut next_instruction: Option<String> = None;
    let mut fake_toolcall_retries: u32 = 0;
    #[cfg(feature = "hooks")]
    let mut stop_hook_active = false;
    #[cfg(feature = "hooks")]
    let mut consecutive_stop_blocks: u32 = 0;
    #[cfg(feature = "hooks")]
    const MAX_STOP_BLOCKS: u32 = 8;

    while continue_turn {
        continue_turn = false;
        let mut stream = start_stream(
            agent,
            UserPrompt::text(current_prompt.clone()),
            conversation.clone(),
            retry_config,
        )
        .await?;

        // In-flight calls by rig `CallId`: (name, args).
        let mut pending_calls: HashMap<String, (String, serde_json::Value)> = HashMap::new();

        loop {
            // Wait for the next stream item while staying available to the
            // subagent channel.
            #[cfg(feature = "subagents")]
            let next_item = loop {
                tokio::select! {
                    biased;
                    Some(event) = subagent_rx.recv() => {
                        push_subagent_call(&mut pending_subagent_calls, event);
                    }
                    item = stream.next() => break item,
                }
            };
            #[cfg(not(feature = "subagents"))]
            let next_item = stream.next().await;

            let Some(item) = next_item else { break };
            match item {
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text,
                    ..
                }))) => {
                    full_response.push_str(&text);
                    print!("{text}");
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(
                    StreamEvent::Reasoning { text, .. },
                ))) => {
                    eprint!("{text}");
                    let _ = std::io::Write::flush(&mut std::io::stderr());
                }
                Ok(MultiTurnStreamItem::ToolCall { tool_call }) => {
                    let call_id = tool_call.id.to_string();
                    let name = tool_call.function.name.to_string();
                    let args = serde_json::Value::Object(tool_call.function.arguments.clone());
                    if pure_stdout {
                        let summary = format_tool_args_summary(&args);
                        println!("\n◈ {} {}", name, summary);
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                    }
                    pending_calls.insert(call_id, (name, args));
                }
                Ok(MultiTurnStreamItem::ToolResult { tool_result }) => {
                    let call_id = tool_result.call.to_string();
                    let (name, args) = pending_calls.remove(&call_id).unwrap_or_else(|| {
                        tracing::warn!(
                            "tool result with no matching pending call (call_id={id})",
                            id = call_id,
                        );
                        (tool_result.name.to_string(), serde_json::Value::Null)
                    });
                    let mut output = String::new();
                    for c in tool_result.content.iter() {
                        if let ToolResultContent::Text(t) = c {
                            if !output.is_empty() {
                                output.push('\n');
                            }
                            output.push_str(&t.text);
                        }
                    }
                    if pure_stdout && !output.is_empty() {
                        println!("◈ {} result:", name);
                        let lines: Vec<&str> = output.lines().collect();
                        if lines.len() > 40 {
                            let truncated: Vec<&str> = lines.iter().take(40).copied().collect();
                            println!("{}", truncated.join("\n"));
                            println!("(truncated {} more lines)", lines.len().saturating_sub(40));
                        } else {
                            println!("{output}");
                        }
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                    }
                    #[cfg(feature = "subagents")]
                    while let Ok(event) = subagent_rx.try_recv() {
                        push_subagent_call(&mut pending_subagent_calls, event);
                    }
                    recorded_interactions.push(ToolInteraction {
                        name,
                        args,
                        output,
                        #[cfg(feature = "subagents")]
                        subagent_calls: std::mem::take(&mut pending_subagent_calls),
                    });
                    if stop_after_tools.is_some() && pending_calls.is_empty() {
                        // Every call of the over-threshold completion has its
                        // result: stop before rig sends the next request.
                        mid_turn_stop = stop_after_tools.take();
                        break;
                    }
                }
                Ok(MultiTurnStreamItem::FinalResponse(res)) => {
                    usage = res.usage();
                    if !res.messages.is_empty() {
                        conversation.extend(res.messages.iter().cloned());
                    }
                    // Same guard as `spawn_agent`: a tool call written as
                    // plain text in the `[ToolCall]: …` transcript format is a
                    // stuck turn. Re-prompt, then release.
                    if is_text_form_toolcall(&res.output()) {
                        fake_toolcall_retries += 1;
                        if fake_toolcall_retries > MAX_FAKE_TOOLCALL_RETRIES {
                            tracing::warn!(
                                "agent: {MAX_FAKE_TOOLCALL_RETRIES} consecutive text-format tool calls; releasing to user"
                            );
                        } else {
                            tracing::info!(
                                "agent: final response mimics a tagged transcript tool call; re-prompting ({fake_toolcall_retries}/{MAX_FAKE_TOOLCALL_RETRIES})"
                            );
                            next_instruction = Some(TEXT_TOOLCALL_NUDGE.to_string());
                            continue_turn = true;
                            break;
                        }
                    }
                    #[cfg(feature = "hooks")]
                    if let crate::extras::hooks::StopGate::Continue { reason } =
                        crate::extras::hooks::dispatch_stop(
                            stop_hook_active,
                            loop_info.map(|info| u64::from(info.iteration)),
                            loop_info.map(|info| info.active),
                        )
                        .await
                    {
                        consecutive_stop_blocks += 1;
                        if consecutive_stop_blocks <= MAX_STOP_BLOCKS {
                            stop_hook_active = true;
                            tracing::info!(
                                "hooks: Stop hook forced continuation ({consecutive_stop_blocks}/{MAX_STOP_BLOCKS}): {reason}"
                            );
                            next_instruction = Some(reason);
                            continue_turn = true;
                        } else {
                            tracing::warn!(
                                "hooks: Stop block cap ({MAX_STOP_BLOCKS}) reached without progress; forcing release"
                            );
                        }
                    }
                    break;
                }
                Ok(MultiTurnStreamItem::CompletionCall(call)) => {
                    calls_usage += call.usage;
                    if let Some(c) = ceiling.as_mut()
                        && c.context_window > 0
                    {
                        let prompt_tokens = Session::real_input_tokens(
                            c.anthropic_native,
                            call.usage.input_tokens.unwrap_or(0),
                            call.usage.cached_input_tokens.unwrap_or(0),
                            call.usage.cache_creation_input_tokens.unwrap_or(0),
                        );
                        let over = prompt_tokens as f64 / c.context_window as f64 > c.threshold;
                        if over && c.grace_calls > 0 {
                            // Let this call through (compaction could not help
                            // yet); the next crossing compacts again.
                            c.grace_calls -= 1;
                        } else if over {
                            // rig reports a completion's usage when its reply
                            // ends, before that turn's tool calls surface. Keep
                            // the work: let those tools run, then stop after the
                            // last result, before the next request goes out. If
                            // the reply had no tool calls it was the final
                            // answer and the run simply finishes.
                            stop_after_tools = Some(if c.awaiting_relief {
                                MidTurnStop::Exhausted { prompt_tokens }
                            } else {
                                MidTurnStop::Compact { prompt_tokens }
                            });
                        }
                        c.awaiting_relief = false;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    return Err(anyhow::anyhow!("{e}"));
                }
            }
        }

        if mid_turn_stop.is_some() {
            usage = calls_usage;
            break;
        }

        if continue_turn {
            current_prompt = next_instruction
                .take()
                .unwrap_or_else(|| prompt.to_string());
        }
    }

    println!();
    Ok(PrintOutcome {
        response: full_response,
        usage,
        tool_interactions: recorded_interactions,
        mid_turn_stop,
    })
}

/// One complete tool call/result round trip from a `run_print` turn: the
/// call's name and complete, untruncated argument JSON, plus the result text
/// it produced.
#[derive(Debug, Clone)]
pub struct ToolInteraction {
    pub name: String,
    pub args: serde_json::Value,
    pub output: String,
    /// The tool calls subagents made while this call was running, in arrival
    /// order.
    #[cfg(feature = "subagents")]
    pub subagent_calls: Vec<SubagentCall>,
}

/// One tool call made by a subagent, as reported by
/// [`AgentEvent::SubagentToolCall`]: name plus complete, untruncated argument
/// JSON.
#[cfg(feature = "subagents")]
#[derive(Debug, Clone)]
pub struct SubagentCall {
    pub name: String,
    pub args: serde_json::Value,
}

/// Collects a `SubagentToolCall` event; any other event on that channel is
/// not something a subagent emits and is ignored.
#[cfg(feature = "subagents")]
fn push_subagent_call(collected: &mut Vec<SubagentCall>, event: AgentEvent) {
    if let AgentEvent::SubagentToolCall { name, args } = event {
        collected.push(SubagentCall {
            name: name.to_string(),
            args,
        });
    }
}

/// [`run_print`]'s return value: the assistant's final response text, token
/// usage, and this turn's ordered tool interactions for the caller to
/// persist into the session.
pub struct PrintOutcome {
    pub response: String,
    pub usage: Usage,
    pub tool_interactions: Vec<ToolInteraction>,
    /// `Some` when the run stopped early at the mid-turn ceiling.
    pub mid_turn_stop: Option<MidTurnStop>,
}

fn format_tool_args_summary(args_json: &serde_json::Value) -> String {
    match args_json {
        serde_json::Value::Object(obj) => {
            let first_key = [
                "path",
                "file_path",
                "pattern",
                "command",
                "description",
                "content",
                "name",
                "question",
                "prompt",
            ];
            for key in &first_key {
                if let Some(val) = obj.get(*key) {
                    let s = match val {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let truncated: String = if s.len() > 120 {
                        let mut end = 117;
                        while !s.is_char_boundary(end) {
                            end -= 1;
                        }
                        format!("{}...", &s[..end])
                    } else {
                        s
                    };
                    return truncated.to_string();
                }
            }
            String::new()
        }
        _ => format!("{}", args_json),
    }
}

/// Run an agent silently (no stdout/stderr printing), collecting the full
/// response text. Used by subagent tasks.
#[cfg(feature = "subagents")]
pub async fn run_subagent(
    agent: &Agent,
    prompt: &str,
    max_turns: usize,
    event_tx: Option<&mpsc::Sender<AgentEvent>>,
    retry_config: &RetryConfig,
) -> anyhow::Result<String> {
    let mut stream = retry::retry_stream_chat(retry_config, || {
        let p = prompt.to_string();
        async move {
            agent
                .prompt(p)
                .history(Vec::<Message>::new())
                .max_turns(max_turns)
                .stream()
        }
    })
    .await
    .map_err(|e| anyhow::anyhow!("subagent error: {e}"))?;

    let mut full_response = String::new();

    while let Some(item) = stream.next().await {
        match item {
            Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                text,
                ..
            }))) => {
                full_response.push_str(&text);
            }
            Ok(MultiTurnStreamItem::ToolCall { tool_call }) => {
                if let Some(tx) = event_tx {
                    let _ = tx
                        .send(AgentEvent::SubagentToolCall {
                            name: CompactString::from(tool_call.function.name.to_string()),
                            args: serde_json::Value::Object(tool_call.function.arguments),
                        })
                        .await;
                }
            }
            Ok(MultiTurnStreamItem::FinalResponse(res)) => {
                full_response = res.output().to_string();
                break;
            }
            Ok(_) => {}
            Err(e) => {
                return Err(anyhow::anyhow!("subagent error: {}", e));
            }
        }
    }

    if full_response.is_empty() {
        anyhow::bail!("subagent returned empty response");
    }

    Ok(full_response)
}
