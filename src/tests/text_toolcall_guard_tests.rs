//! Guards against the model emitting a tool call as plain text.
//!
//! `convert_history` renders past tool activity as `[ToolCall]: …` Assistant
//! text, which the model can imitate as a final answer: the turn then ends
//! without any tool running. These tests cover the detection predicate, the
//! bounded re-prompt in both loops (`spawn_agent` and `run_print`), the prompt
//! reinforcement, and the native tool-history replay that removes the imitable
//! pattern.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rig::agent::AgentBuilder;
use rig::completion::Message;

use crate::agent::runner::{
    MAX_FAKE_TOOLCALL_RETRIES, UserPrompt, convert_history, is_text_form_toolcall, run_print,
    set_native_tool_history,
};
use crate::event::AgentEvent;
use crate::provider::AnyAgent;
use crate::retry::RetryConfig;
use crate::session::{MessageRole, Session};
use crate::tests::fake_model::{
    FakeModel, MockCompletionModel, MockStreamEvent, history_at, text_turns,
};
use crate::tests::runner_usage_tests::CountTool;

// --- the predicate -------------------------------------------------------

#[test]
fn detects_the_issue_payload_and_its_variants() {
    // The exact stuck-turn text from the bug report.
    assert!(is_text_form_toolcall(
        "\n\n[ToolCall]: edit \"/home/chucknorris/repo/src/code.rs\""
    ));
    assert!(is_text_form_toolcall(
        "\n\n[ToolCall]: bash cd /repo && cargo clippy --all-features"
    ));
    assert!(is_text_form_toolcall("[ToolResult]: read:\ncontents"));
    assert!(is_text_form_toolcall("[SubagentToolCall]: grep foo"));
    // A prose sentence ahead of the fake call still counts.
    assert!(is_text_form_toolcall(
        "I'll run that now.\n[ToolCall]: bash ls"
    ));
}

#[test]
fn ignores_plain_answers_and_mid_line_mentions() {
    assert!(!is_text_form_toolcall("Done — the tests pass."));
    assert!(!is_text_form_toolcall(""));
    assert!(!is_text_form_toolcall("   \n  "));
    // The tag inside a sentence is not a tool call written as text.
    assert!(!is_text_form_toolcall(
        "the transcript shows [ToolCall]: bash ls on line 3"
    ));
    assert!(!is_text_form_toolcall(
        "history lines look like `[ToolCall]: …`"
    ));
}

// --- spawn_agent (interactive path) --------------------------------------

async fn run_agent(model: FakeModel, tool_calls: Arc<AtomicUsize>) -> Vec<AgentEvent> {
    let agent = AnyAgent::Mock(
        AgentBuilder::new(model)
            .tool(CountTool(tool_calls))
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
async fn fake_toolcall_text_is_reprompted_not_shipped_as_the_answer() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();

    let model = text_turns([["[ToolCall]: bash ls"], ["done"]]);
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let events = run_agent(model.clone(), tool_calls.clone()).await;

    assert_eq!(
        model.requests().len(),
        2,
        "the fake text must trigger a second request"
    );
    assert_eq!(
        tool_calls.load(Ordering::SeqCst),
        0,
        "no tool ran: the model wrote the call as text"
    );
    // The re-prompt is the last user message the second request carried.
    let second = model.requests().get(1).expect("second request").clone();
    let last = second
        .chat_history
        .last()
        .map(|m| (**m).clone())
        .expect("a prompt message");
    let Message::User { content } = last else {
        panic!("expected the corrective prompt as a user message, got {last:?}");
    };
    let text = content
        .iter()
        .filter_map(|c| c.as_text())
        .collect::<Vec<_>>()
        .join("");
    assert!(
        text.contains("[ToolCall]:"),
        "the nudge must name the offending format, got: {text}"
    );
    assert!(
        text.contains("tool-calling interface"),
        "the nudge must point at the native interface, got: {text}"
    );

    match events.last() {
        Some(AgentEvent::Done { response, .. }) => assert_eq!(response.as_str(), "done"),
        other => panic!("expected Done with the real answer, got {other:?}"),
    }
}

#[tokio::test]
async fn fake_toolcall_recovers_to_one_native_call_before_first_done() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();

    for starts_with_fake_call in [false, true] {
        let mut turns = Vec::new();
        if starts_with_fake_call {
            turns.push(vec![
                MockStreamEvent::text("\n\n[ToolCall]: count".to_string()),
                MockStreamEvent::final_response_with_default_usage(),
            ]);
        }
        turns.extend([
            vec![
                MockStreamEvent::tool_call("call-1", "count", serde_json::json!({})),
                MockStreamEvent::final_response_with_default_usage(),
            ],
            vec![
                MockStreamEvent::text("done".to_string()),
                MockStreamEvent::final_response_with_default_usage(),
            ],
        ]);

        let model = MockCompletionModel::from_stream_turns(turns);
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let events = run_agent(model.clone(), tool_calls.clone()).await;
        let tool_events: Vec<_> = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::ToolCall { .. } | AgentEvent::ToolResult { .. }
                )
            })
            .collect();
        let [
            AgentEvent::ToolCall { call_id, name, .. },
            AgentEvent::ToolResult {
                call_id: result_id,
                name: result_name,
                output,
            },
        ] = tool_events.as_slice()
        else {
            panic!("expected one native call and result before the terminal event: {events:?}");
        };
        assert_eq!(name.as_str(), "count");
        assert_eq!(result_name, name);
        assert_eq!(result_id, call_id);
        assert!(
            output.contains("counted"),
            "unexpected tool result: {output}"
        );
        assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            model.requests().len(),
            2 + usize::from(starts_with_fake_call)
        );
        assert!(
            matches!(events.last(), Some(AgentEvent::Done { response, .. }) if response.as_str() == "done")
        );
    }
}

#[tokio::test]
async fn fake_toolcall_retries_are_capped_then_released() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();

    // One more fake turn than the cap: the last one is released to the user.
    let fake = "[ToolCall]: bash ls";
    let turns: Vec<Vec<&str>> = (0..=MAX_FAKE_TOOLCALL_RETRIES)
        .map(|_| vec![fake])
        .collect();
    let model = text_turns(turns);
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let events = run_agent(model.clone(), tool_calls.clone()).await;

    assert_eq!(
        model.requests().len(),
        MAX_FAKE_TOOLCALL_RETRIES as usize + 1,
        "the guard must stop re-prompting at the cap"
    );
    assert_eq!(tool_calls.load(Ordering::SeqCst), 0);
    match events.last() {
        // Released, not swallowed as an error: the text carries the model's
        // intent and the user can act on it.
        Some(AgentEvent::Done { response, .. }) => assert_eq!(response.as_str(), fake),
        other => panic!("expected the fake text released as Done, got {other:?}"),
    }
}

// --- run_print (headless path) -------------------------------------------

#[tokio::test]
async fn headless_run_reprompts_a_fake_toolcall() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();

    let model = text_turns([["[ToolCall]: bash ls"], ["the real answer"]]);
    let agent = AgentBuilder::new(model.clone()).build();

    let outcome = run_print(
        &agent,
        "go",
        false,
        &RetryConfig::default(),
        Vec::new(),
        #[cfg(feature = "hooks")]
        None,
    )
    .await
    .expect("run_print should succeed against the fake model");

    assert_eq!(model.requests().len(), 2);
    assert!(
        outcome.response.contains("the real answer"),
        "the re-prompted answer must reach PrintOutcome, got: {}",
        outcome.response
    );
}

// --- prompt reinforcement ------------------------------------------------

#[test]
fn system_prompt_names_the_transcript_tags() {
    let prompt = crate::agent::prompt::SYSTEM_PROMPT;
    assert!(prompt.contains("[ToolCall]:"));
    assert!(prompt.contains("[ToolResult]:"));
    assert!(prompt.contains("native tool-calling interface"));
}

// --- native tool-history replay ------------------------------------------

fn session_with_tool_run() -> Session {
    let mut session = Session::new("anthropic", "claude-test", 200_000, "");
    session.add_message(MessageRole::User, "read the file");
    let call_id = session.add_tool_call("read", &serde_json::json!({ "path": "src/main.rs" }));
    session.add_tool_result(call_id, "read", "fn main() {}");
    session.add_message(MessageRole::Assistant, "here it is");
    session
}

#[test]
fn recorded_tool_calls_replay_as_native_messages() {
    let history = convert_history(&session_with_tool_run());

    // user, assistant(tool_call), user(tool_result), assistant
    assert_eq!(history.len(), 4, "got: {history:?}");
    let Message::Assistant(turn) = &history[1] else {
        panic!("expected an assistant tool-call turn, got {:?}", history[1]);
    };
    let call = turn
        .tool_calls()
        .next()
        .expect("an assistant turn with a tool call block");
    assert_eq!(call.function.name.as_str(), "read");
    assert_eq!(call.function.arguments["path"], "src/main.rs");
    assert_eq!(
        call.id.to_string(),
        "zs-call-0",
        "the replayed call id is synthesized from the recorded id"
    );

    let Message::User { content } = &history[2] else {
        panic!("expected a user tool-result message, got {:?}", history[2]);
    };
    let result = content
        .iter()
        .filter_map(|c| c.as_tool_result())
        .next()
        .expect("a tool result block");
    assert_eq!(result.call, call.id, "result answers the same call id");
    assert_eq!(result.name.as_str(), "read");
    assert!(
        format!("{:?}", result.content).contains("fn main"),
        "the recorded result text travels with the result"
    );

    // The imitable tagged rendering is gone from the request.
    let rendered = format!("{history:?}");
    assert!(
        !rendered.contains("[ToolCall]:"),
        "native replay must not leave tagged text behind: {rendered}"
    );
}

#[test]
fn parallel_calls_share_one_assistant_turn_and_one_result_turn() {
    let mut session = Session::new("anthropic", "claude-test", 200_000, "");
    session.add_message(MessageRole::User, "look at both");
    let a = session.add_tool_call("read", &serde_json::json!({ "path": "a.rs" }));
    let b = session.add_tool_call("read", &serde_json::json!({ "path": "b.rs" }));
    session.add_tool_result(a, "read", "a contents");
    session.add_tool_result(b, "read", "b contents");

    let history = convert_history(&session);

    // user, one assistant turn with both calls, one user turn with both results.
    assert_eq!(history.len(), 3, "got: {history:?}");
    let Message::Assistant(turn) = &history[1] else {
        panic!("expected an assistant turn, got {:?}", history[1]);
    };
    assert_eq!(turn.tool_calls().count(), 2);
    let Message::User { content } = &history[2] else {
        panic!("expected a user turn, got {:?}", history[2]);
    };
    assert_eq!(
        content.iter().filter_map(|c| c.as_tool_result()).count(),
        2,
        "both results ride one user message"
    );
}

#[test]
fn unpaired_or_unrecorded_tool_messages_fall_back_to_tagged_text() {
    // A call whose result was never recorded (interrupted turn) would be an
    // unmatched `tool_use` the provider rejects: keep the tagged rendering.
    let mut orphan_call = Session::new("anthropic", "claude-test", 200_000, "");
    orphan_call.add_message(MessageRole::User, "go");
    orphan_call.add_tool_call("bash", &serde_json::json!({ "command": "ls" }));

    let history = convert_history(&orphan_call);
    assert_eq!(history.len(), 2, "got: {history:?}");
    assert_eq!(
        history[1],
        Message::assistant("[ToolCall]: bash ls"),
        "an unanswered call must stay tagged text"
    );

    // A subagent call has no recorded result at all: always tagged.
    let mut subagent = Session::new("anthropic", "claude-test", 200_000, "");
    subagent.add_message(MessageRole::User, "go");
    subagent.add_message(MessageRole::SubagentToolCall, "grep foo");
    let history = convert_history(&subagent);
    assert_eq!(
        history[1],
        Message::assistant("[SubagentToolCall]: grep foo")
    );

    // A legacy session written before `ToolRecord` existed: no structured half.
    let mut legacy = Session::new("anthropic", "claude-test", 200_000, "");
    legacy.add_message(MessageRole::User, "go");
    legacy.add_message(MessageRole::ToolCall, "edit \"src/code.rs\"");
    legacy.add_message(MessageRole::ToolResult, "edit:\nok");
    let history = convert_history(&legacy);
    assert_eq!(history.len(), 3, "got: {history:?}");
    assert_eq!(
        history[1],
        Message::assistant("[ToolCall]: edit \"src/code.rs\"")
    );
    assert_eq!(history[2], Message::assistant("[ToolResult]: edit:\nok"));
}

#[test]
fn native_replay_can_be_switched_off() {
    // Process-global mode: serialize against the other `convert_history`
    // callers via the shared guard, and restore the default before returning.
    let _guard = crate::tests::fake_model::run_print_guard::acquire();
    set_native_tool_history(false);
    let history = convert_history(&session_with_tool_run());
    set_native_tool_history(true);

    // user, tagged call, tagged result, assistant
    assert_eq!(history.len(), 4, "got: {history:?}");
    assert_eq!(
        history[1],
        Message::assistant("[ToolCall]: read \"src/main.rs\"")
    );
    assert_eq!(
        history[2],
        Message::assistant("[ToolResult]: read:\nfn main() {}")
    );
}

/// The native replay must reach the model through `run_print`, with no tagged
/// tool text in the request.
#[tokio::test]
async fn native_tool_history_reaches_the_model() {
    let _guard = crate::tests::fake_model::run_print_guard::acquire();

    let session = session_with_tool_run();
    let expected = convert_history(&session);
    let model = text_turns([["got it"]]);
    let agent = AgentBuilder::new(model.clone()).build();

    run_print(
        &agent,
        "continue",
        false,
        &RetryConfig::default(),
        expected.clone(),
        #[cfg(feature = "hooks")]
        None,
    )
    .await
    .expect("run_print should succeed against the fake model");

    // The fake model's transport projects history to text on capture, so the
    // captured request is not byte-comparable with `convert_history`'s output.
    let observed = history_at(&model, 0);
    let rendered = format!("{observed:?}");
    assert!(
        !rendered.contains("[ToolCall]:"),
        "the request must carry no tagged tool text, rendered: {rendered}"
    );
    assert!(
        rendered.contains("read"),
        "the replayed tool call must still reach the model, rendered: {rendered}"
    );
}
