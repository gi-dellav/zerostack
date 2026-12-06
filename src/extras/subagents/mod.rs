use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::event::AgentEvent;
use crate::provider::AnyClient;

pub(crate) mod builder;
pub(crate) mod prompt;
pub(crate) mod task_tool;

pub(crate) struct SubagentConfig {
    pub client: AnyClient,
    pub model_name: String,
    pub max_turns: usize,
    pub config: Arc<crate::config::Config>,
    pub tools_allowlist: Vec<String>,
    #[cfg(feature = "archmd")]
    pub architecture: Option<String>,
}

static CONFIG: Mutex<Option<SubagentConfig>> = Mutex::new(None);

/// Where subagents report their tool calls: the current main-agent run's
/// event channel. Held weakly so this global never keeps a finished (or
/// panicked) run's channel open — the consumer must see the channel close.
static SUBAGENT_EVENT_TX: Mutex<Option<mpsc::WeakSender<AgentEvent>>> = Mutex::new(None);

pub(crate) fn set_subagent_event_tx(tx: &mpsc::Sender<AgentEvent>) {
    let mut guard = SUBAGENT_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(tx.downgrade());
}

/// A strong sender for the current run's channel, or `None` when no run is
/// active (never set, cleared, or every strong sender already dropped).
pub(crate) fn clone_subagent_event_tx() -> Option<mpsc::Sender<AgentEvent>> {
    let guard = SUBAGENT_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().and_then(|w| w.upgrade())
}

/// Clear the global sink if it still points at `tx`'s channel. A newer run
/// that already replaced it is left untouched.
pub(crate) fn clear_subagent_event_tx(tx: &mpsc::Sender<AgentEvent>) {
    let mut guard = SUBAGENT_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner());
    let same = match guard.as_ref().and_then(|w| w.upgrade()) {
        Some(current) => current.same_channel(tx),
        // Dead weak handle: nothing useful to keep.
        None => true,
    };
    if same {
        *guard = None;
    }
}

/// Run `f` on the subagent config. Errors (rather than panicking) when
/// `init()` has not run, so a mode that skipped it fails the `task` call
/// instead of taking the whole process down.
pub(crate) fn with_config<F, R>(f: F) -> Result<R, crate::agent::tools::ToolError>
where
    F: FnOnce(&SubagentConfig) -> R,
{
    let guard = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = guard.as_ref().ok_or_else(|| {
        crate::agent::tools::ToolError::Msg(
            "subagents are not available: subagent config was not initialized".into(),
        )
    })?;
    Ok(f(cfg))
}

pub(crate) fn tools_allowlist_or_default() -> Vec<String> {
    let guard = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .map(|c| c.tools_allowlist.clone())
        .unwrap_or_default()
}

pub fn init(
    client: AnyClient,
    model_name: String,
    max_turns: usize,
    config: Arc<crate::config::Config>,
    tools_allowlist: Vec<String>,
    #[cfg(feature = "archmd")] architecture: Option<String>,
) {
    let mut guard = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(SubagentConfig {
        client,
        model_name,
        max_turns,
        config,
        tools_allowlist,
        #[cfg(feature = "archmd")]
        architecture,
    });
}

pub fn set_client_and_model(client: AnyClient, model_name: String) {
    let mut guard = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cfg) = guard.as_mut() {
        cfg.client = client;
        cfg.model_name = model_name;
    }
}

pub fn set_model_name(model_name: String) {
    let mut guard = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cfg) = guard.as_mut() {
        cfg.model_name = model_name;
    }
}
