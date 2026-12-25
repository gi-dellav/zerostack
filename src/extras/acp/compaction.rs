use std::sync::Arc;

use rig::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, HookContext, ModelTurnAction,
    ModelTurnFinished, RequestPatch,
};
use rig::completion::Message;
use rig::completion::message::{AssistantContent, ToolResultContent, UserContent};
use tokio::sync::{Mutex, mpsc};

use crate::config::Config;
use crate::provider::AnyClient;
use crate::session::{MessageRole, Session, SessionMessage};

use super::{ACP_COMPACT_INSTRUCTIONS, ACP_RECAP_HEADER, message_plain_text};

type UsageNotice = (u64, u64, &'static str);

#[derive(Default)]
struct Progress {
    input_tokens: u64,
    cut: usize,
    summary: Option<String>,
    attempted_cut: usize,
    compacted_this_turn: bool,
}

#[derive(Clone)]
pub(super) struct LiveCompaction {
    client: AnyClient,
    model: String,
    anthropic_native: bool,
    window: u64,
    trigger: u64,
    keep_recent: u64,
    initial_summary: Option<String>,
    notices: mpsc::UnboundedSender<UsageNotice>,
    progress: Arc<Mutex<Progress>>,
}

impl LiveCompaction {
    pub(super) fn new(
        cfg: &Config,
        client: AnyClient,
        model: String,
        anthropic_native: bool,
        initial_summary: Option<String>,
        notices: mpsc::UnboundedSender<UsageNotice>,
    ) -> Option<Self> {
        let window = cfg.context_window?;
        let threshold = cfg.resolve_mid_turn_compact_threshold()?;
        if !cfg.resolve_compact_enabled() {
            return None;
        }
        Some(Self {
            client,
            model,
            anthropic_native,
            window,
            trigger: (window as f64 * threshold).round() as u64,
            keep_recent: cfg.resolve_keep_recent_tokens().min(window / 3),
            initial_summary,
            notices,
            progress: Arc::default(),
        })
    }

    pub(super) async fn completed_summary(&self) -> Option<(usize, String)> {
        let progress = self.progress.lock().await;
        if !progress.compacted_this_turn {
            return None;
        }
        progress
            .summary
            .clone()
            .map(|summary| (progress.cut, summary))
    }

    fn notice(&self, used: u64, phase: &'static str) {
        let _ = self.notices.send((used, self.window, phase));
    }
}

impl AgentHook for LiveCompaction {
    async fn on_model_turn_finished(
        &self,
        _: &HookContext,
        event: ModelTurnFinished<'_>,
    ) -> ModelTurnAction {
        let mut progress = self.progress.lock().await;
        progress.input_tokens = Session::real_input_tokens(
            self.anthropic_native,
            event.usage.input_tokens.unwrap_or(0),
            event.usage.cached_input_tokens.unwrap_or(0),
            event.usage.cache_creation_input_tokens.unwrap_or(0),
        );
        ModelTurnAction::Continue
    }

    async fn on_completion_call(
        &self,
        _: &HookContext,
        event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        let mut progress = self.progress.lock().await;
        if event.turn == 1 {
            *progress = Progress::default();
            if let Some(ref prev) = self.initial_summary
                && event
                    .history
                    .first()
                    .is_some_and(|m| message_plain_text(m).starts_with(ACP_RECAP_HEADER))
            {
                progress.cut = 1;
                progress.attempted_cut = 1;
                progress.summary = Some(prev.clone());
            }
        }
        if progress.input_tokens >= self.trigger && event.history.len() > progress.cut {
            let mut kept = summarize_message(event.prompt).estimated_tokens;
            let mut cut = event.history.len();
            while cut > progress.cut && kept < self.keep_recent {
                cut -= 1;
                kept += summarize_message(&event.history[cut]).estimated_tokens;
            }
            // The next prompt can be a tool result. Keep its call and never
            // leave an orphan result at the beginning of the retained suffix.
            cut = cut.min(event.history.len() - 1);
            while cut > progress.cut && is_tool_result(&event.history[cut]) {
                cut -= 1;
            }
            if cut > progress.attempted_cut && cut > progress.cut {
                let messages: Vec<_> = event.history[progress.cut..cut]
                    .iter()
                    .map(|msg| summarize_message(msg))
                    .collect();
                let removed = messages.iter().map(|msg| msg.estimated_tokens).sum::<u64>();
                if removed >= self.keep_recent / 2 {
                    progress.attempted_cut = cut;
                    self.notice(progress.input_tokens, "compacting");
                    match self
                        .client
                        .compress_messages(
                            &self.model,
                            &messages,
                            progress.summary.as_deref(),
                            Some(ACP_COMPACT_INSTRUCTIONS),
                        )
                        .await
                    {
                        Ok(summary)
                            if !summary.trim().is_empty()
                                && Session::estimate_tokens(&summary) < removed =>
                        {
                            let previous = progress
                                .summary
                                .as_deref()
                                .map_or(0, Session::estimate_tokens);
                            let estimated = progress
                                .input_tokens
                                .saturating_sub(removed.saturating_add(previous))
                                .saturating_add(Session::estimate_tokens(&summary));
                            tracing::info!(
                                cut,
                                before_tokens = progress.input_tokens,
                                after_tokens = estimated,
                                "ACP compacted context before the next model call"
                            );
                            progress.cut = cut;
                            progress.summary = Some(summary);
                            progress.compacted_this_turn = true;
                            self.notice(estimated, "estimated");
                        }
                        _ => self.notice(progress.input_tokens, "measured"),
                    }
                }
            }
        }

        if !progress.compacted_this_turn {
            return CompletionCallAction::Continue;
        }
        let Some(summary) = &progress.summary else {
            return CompletionCallAction::Continue;
        };
        let Some(suffix) = event.history.get(progress.cut..) else {
            return CompletionCallAction::Continue;
        };
        let recap = Arc::new(Message::assistant(format!("{ACP_RECAP_HEADER}\n{summary}")));
        let history = std::iter::once(recap).chain(suffix.iter().cloned());
        CompletionCallAction::patch(RequestPatch::new().history(history))
    }
}

pub(super) fn is_tool_result(message: &Message) -> bool {
    matches!(message, Message::User { content } if content.iter().any(|c| matches!(c, UserContent::ToolResult(_))))
}

fn summarize_message(message: &Message) -> SessionMessage {
    let mut text = message_plain_text(message);
    let role = match message {
        Message::User { content } => {
            for item in content {
                if let UserContent::ToolResult(result) = item {
                    use std::fmt::Write;
                    let _ = writeln!(
                        text,
                        "Tool result for {} (failed: {}):",
                        result.name, result.is_error
                    );
                    for item in &result.content {
                        match item {
                            ToolResultContent::Text(value) => text.push_str(&value.text),
                            ToolResultContent::Json { value } => {
                                let _ = write!(text, "{value}");
                            }
                            ToolResultContent::Image(_) => text.push_str("[image]"),
                        }
                        text.push('\n');
                    }
                }
            }
            MessageRole::User
        }
        Message::Assistant(message) => {
            for item in &message.content {
                if let AssistantContent::ToolCall(call) = item {
                    use std::fmt::Write;
                    let _ = writeln!(
                        text,
                        "Tool call {}: {}",
                        call.function.name,
                        serde_json::Value::Object(call.function.arguments.clone())
                    );
                }
            }
            MessageRole::Assistant
        }
        Message::System { .. } => MessageRole::System,
    };
    SessionMessage {
        role,
        estimated_tokens: Session::estimate_tokens(&text),
        content: text.into(),
        tool: None,
        media: Vec::new(),
    }
}
