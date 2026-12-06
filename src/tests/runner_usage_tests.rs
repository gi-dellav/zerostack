//! `spawn_agent` event contract: every provider call is reported once by its
//! own `CompletionCall` (rig's `PromptResponse::usage()` is the run-wide
//! aggregate, so `Done` must not be counted on top of them), `Done` carries the
//! LAST call's usage for calibration, and a dead agent task always ends the
//! turn with an `Error`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rig::agent::AgentBuilder;
use rig::completion::Usage;
use rig::tool::Tool;
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::agent::runner::{AGENT_TASK_CANCELLED, AGENT_TASK_PANICKED, UserPrompt};
use crate::agent::tools::ToolError;
use crate::event::AgentEvent;
use crate::provider::AnyAgent;
use crate::retry::RetryConfig;
use crate::tests::fake_model::{FakeModel, MockCompletionModel, MockStreamEvent};
use crate::ui::state::TurnUsage;

#[derive(Debug, Deserialize)]
pub(crate) struct CountArgs {}

pub(crate) struct CountTool(pub(crate) Arc<AtomicUsize>);

impl Tool for CountTool {
    const NAME: &'static str = "count";

    type Error = ToolError;
    type Args = CountArgs;
    type Output = String;

    fn description(&self) -> String {
        "Counts calls.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        _args: CountArgs,
    ) -> Result<String, ToolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("counted".to_string())
    }
}

fn usage(input: u64, output: u64, cached: u64, creation: u64) -> Usage {
    Usage::new()
        .input_tokens(input)
        .output_tokens(output)
        .cached_input_tokens(cached)
        .cache_creation_input_tokens(creation)
}

/// A tool-call completion, then a final text completion.
pub(crate) fn two_call_model() -> FakeModel {
    MockCompletionModel::from_stream_turns(vec![
        vec![
            MockStreamEvent::tool_call("call-1", "count", serde_json::json!({})),
            MockStreamEvent::final_response(usage(1_000, 10, 200, 50)),
        ],
        vec![
            MockStreamEvent::text("done".to_string()),
            MockStreamEvent::final_response(usage(1_500, 20, 300, 0)),
        ],
    ])
}

async fn collect_events(model: FakeModel) -> Vec<AgentEvent> {
    let agent = AnyAgent::Mock(
        AgentBuilder::new(model)
            .tool(CountTool(Arc::new(AtomicUsize::new(0))))
            .default_max_turns(4)
            .build(),
    );
    let mut runner = agent
        .spawn_runner(
            UserPrompt::text("go"),
            Vec::new(),
            RetryConfig::default(),
            #[cfg(feature = "hooks")]
            None,
        )
        .await;
    let mut events = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), runner.event_rx.recv())
            .await
            .expect("runner must not hang")
            .expect("runner must send a terminal event before closing");
        let terminal = matches!(ev, AgentEvent::Done { .. } | AgentEvent::Error(_));
        events.push(ev);
        if terminal {
            return events;
        }
    }
}

#[tokio::test]
async fn every_call_reported_once_and_done_carries_last_call() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();
    let events = collect_events(two_call_model()).await;

    let calls: Vec<(u64, u64, u64, u64)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::CompletionCall {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                cache_creation_input_tokens,
            } => Some((
                *input_tokens,
                *output_tokens,
                *cached_input_tokens,
                *cache_creation_input_tokens,
            )),
            _ => None,
        })
        .collect();
    // Both calls, the final one included, are reported individually.
    assert_eq!(calls, vec![(1_000, 10, 200, 50), (1_500, 20, 300, 0)]);

    match events.last() {
        Some(AgentEvent::Done {
            response,
            last_call,
        }) => {
            assert_eq!(response.as_str(), "done");
            // The last call, not rig's run-wide aggregate (2_500 input).
            let TurnUsage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                cache_creation_input_tokens,
            } = *last_call;
            assert_eq!(
                (
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                    cache_creation_input_tokens
                ),
                (1_500, 20, 300, 0)
            );
        }
        other => panic!("expected Done last, got {other:?}"),
    }
}

#[tokio::test]
async fn watcher_reports_panicked_task() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(4);
    let join = tokio::spawn(async {
        panic!("boom");
    });
    crate::agent::runner::watch_agent_task(join, tx).await;
    match rx.recv().await {
        Some(AgentEvent::Error(msg)) => assert_eq!(msg.as_str(), AGENT_TASK_PANICKED),
        other => panic!("expected Error, got {other:?}"),
    }
    // The watcher held the last sender: the channel is now closed.
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn watcher_reports_aborted_task() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(4);
    let join = tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    join.abort();
    crate::agent::runner::watch_agent_task(join, tx).await;
    match rx.recv().await {
        Some(AgentEvent::Error(msg)) => assert_eq!(msg.as_str(), AGENT_TASK_CANCELLED),
        other => panic!("expected Error, got {other:?}"),
    }
}

#[tokio::test]
async fn watcher_is_silent_after_normal_completion() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(4);
    let task_tx = tx.clone();
    let join = tokio::spawn(async move {
        let _ = task_tx.send(AgentEvent::Error("own error".into())).await;
    });
    crate::agent::runner::watch_agent_task(join, tx).await;
    match rx.recv().await {
        Some(AgentEvent::Error(msg)) => assert_eq!(msg.as_str(), "own error"),
        other => panic!("expected the task's own Error, got {other:?}"),
    }
    assert!(
        rx.recv().await.is_none(),
        "no extra event after a clean end"
    );
}

/// The global subagent sink must not keep a finished run's channel open:
/// otherwise a consumer waiting on the receiver never sees it close.
#[cfg(feature = "subagents")]
#[tokio::test]
async fn subagent_sink_does_not_outlive_the_run() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(4);
    crate::extras::subagents::set_subagent_event_tx(&tx);
    assert!(crate::extras::subagents::clone_subagent_event_tx().is_some());

    crate::extras::subagents::clear_subagent_event_tx(&tx);
    assert!(crate::extras::subagents::clone_subagent_event_tx().is_none());

    // Even without an explicit clear, the weak handle never keeps it alive.
    crate::extras::subagents::set_subagent_event_tx(&tx);
    drop(tx);
    assert!(crate::extras::subagents::clone_subagent_event_tx().is_none());
    assert!(rx.recv().await.is_none());
}

/// Clearing on behalf of an older run leaves a newer run's sink in place.
#[cfg(feature = "subagents")]
#[tokio::test]
async fn clearing_old_run_keeps_newer_sink() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();
    let (old_tx, _old_rx) = mpsc::channel::<AgentEvent>(4);
    let (new_tx, _new_rx) = mpsc::channel::<AgentEvent>(4);
    crate::extras::subagents::set_subagent_event_tx(&new_tx);
    crate::extras::subagents::clear_subagent_event_tx(&old_tx);
    let current = crate::extras::subagents::clone_subagent_event_tx().expect("still set");
    assert!(current.same_channel(&new_tx));
    crate::extras::subagents::clear_subagent_event_tx(&new_tx);
}
