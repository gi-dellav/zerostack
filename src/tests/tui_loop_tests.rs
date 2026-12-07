//! Integration tests for the TUI main loop (`ui::app::App`), run headless:
//!
//! - **Fake `UserEvent` source**: no crossterm event thread; tests inject
//!   events straight into the loop's channel via `App::inject`.
//! - **Fake renderer backend**: `renderer::FakeBackend` pins a fixed 80x24
//!   geometry and captures every emitted frame, so nothing touches a real
//!   terminal (no raw mode, no alternate screen).
//! - **Scripted agent**: `AnyAgent::Mock` wraps rig's `MockCompletionModel`
//!   (see `fake_model.rs`), so a full user-prompt → agent-response round trip
//!   runs with no network.
//!
//! The loop is pumped one iteration at a time via `App::step`, which makes
//! assertions between event dispatch deterministic: on the current-thread
//! runtime used by `#[tokio::test]`, injected user events are always drained
//! before the freshly spawned agent task is first polled.

// Every test holds `acquire()`'s guard across its awaits on purpose: the lock
// serializes tests that mutate process-global state, so it has to cover the
// whole test body. The lint guards against deadlock from contending tasks,
// which cannot happen here (single-threaded `#[tokio::test]`, and the guard is
// the only thing keeping these tests from racing each other).
#![allow(clippy::await_holding_lock)]

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::cli::Cli;
use crate::config::Config;
use crate::context::ContextFiles;
use crate::event::UserEvent;
use crate::provider::AnyAgent;
use crate::sandbox::Sandbox;
use crate::session::{MessageRole, Session};
use crate::tests::fake_model::{self, FakeModel};
use crate::ui::app::App;
use crate::ui::renderer::FakeBackend;
use crate::ui::state::UiContext;

/// Serializes every test in this file: they share process-global state
/// (`ZS_DATA_DIR`/`ZS_CONFIG_DIR` env, the statusline `OnceLock`, the subagent
/// event-sender singleton set by `runner::spawn_agent`, the model cache).
static LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn acquire() -> MutexGuard<'static, ()> {
    let lock = LOCK.get_or_init(|| Mutex::new(()));
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

fn isolate_data_dirs() {
    let dir = std::env::temp_dir().join(format!("zerostack-tui-loop-tests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    unsafe { std::env::set_var("ZS_DATA_DIR", &dir) };
    unsafe { std::env::set_var("ZS_CONFIG_DIR", &dir) };
}

/// Build a headless `App` with a scripted mock agent. `turns` scripts one
/// model response per agent run (plain text chunks per turn). Returns the app
/// and the model (for inspecting the requests the loop sent).
async fn headless_app(turns: Vec<Vec<&str>>) -> (App<'static>, FakeModel) {
    let model = fake_model::text_turns(turns);
    let agent = AnyAgent::Mock(rig::agent::AgentBuilder::new(model.clone()).build());
    (headless_app_with_agent(agent).await, model)
}

/// Build a headless `App` around an arbitrary (mock) agent, e.g. one with
/// tools and scripted per-call usage.
async fn headless_app_with_agent(agent: AnyAgent) -> App<'static> {
    isolate_data_dirs();
    let cli: &'static Cli = Box::leak(Box::new(Cli {
        api_key: Some("test-key".to_string()),
        no_session: true,
        no_color: true,
        ..Default::default()
    }));
    let cfg: &'static Config = Box::leak(Box::new(Config::default()));
    let session: &'static mut Session = Box::leak(Box::new(Session::new(
        "anthropic",
        "claude-sonnet-4-5",
        200_000,
        "tui-loop-test",
    )));
    let context: &'static mut ContextFiles =
        Box::leak(Box::new(crate::context::load_with_prompts_dirs(true, &[])));
    let client =
        crate::provider::create_client("anthropic", Some("test-key"), &HashMap::new(), None)
            .expect("create test client");
    let ui = UiContext::new(
        cli,
        cfg,
        session,
        context,
        client,
        None,
        None,
        Sandbox::new(false, "bwrap"),
        None,
    );
    App::new_headless(
        ui,
        Some(agent),
        None,
        None,
        Box::new(FakeBackend::new(80, 24)),
    )
    .await
    .expect("build headless app")
}

fn char_key(c: char) -> UserEvent {
    UserEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

fn enter_key() -> UserEvent {
    UserEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

/// Type `text` into the input editor and submit it with Enter.
async fn type_and_submit(app: &App<'static>, text: &str) {
    for c in text.chars() {
        app.inject(char_key(c)).await;
    }
    app.inject(enter_key()).await;
}

/// Pump one iteration, treating an idle (event-less) loop as a no-op instead
/// of blocking forever: `App::step`'s `select!` parks when no branch is ready,
/// which is correct in production (the event thread always feeds it) but would
/// hang a test whose condition can't be reached.
async fn pump(app: &mut App<'static>) {
    if let Ok(result) =
        tokio::time::timeout(std::time::Duration::from_millis(250), app.step()).await
    {
        let _ = result.expect("step failed");
    }
    // Err(_) = idle timeout: no events pending, nothing running.
}

/// Pump the loop until `done` holds, bounded so a stuck loop fails instead of
/// hanging the suite.
async fn step_until(app: &mut App<'static>, mut done: impl FnMut(&App<'static>) -> bool) {
    const MAX_STEPS: usize = 300;
    for _ in 0..MAX_STEPS {
        if done(app) {
            return;
        }
        pump(app).await;
    }
    assert!(done(app), "condition not met within {MAX_STEPS} steps");
}

#[tokio::test]
async fn submit_prompt_streams_response_and_updates_session() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![vec!["hi there"]]).await;

    type_and_submit(&app, "hello").await;
    step_until(&mut app, |a| a.is_running()).await;
    step_until(&mut app, |a| !a.is_running()).await;

    let messages = &app.session().messages;
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, MessageRole::User);
    assert_eq!(messages[0].content.as_str(), "hello");
    assert_eq!(messages[1].role, MessageRole::Assistant);
    assert_eq!(messages[1].content.as_str(), "hi there");

    let feed = app.feed_text();
    assert!(
        feed.contains("> hello"),
        "feed should echo the prompt: {feed}"
    );
    assert!(
        feed.contains("hi there"),
        "feed should show the response: {feed}"
    );

    app.teardown().await;
}

#[tokio::test]
async fn spinner_cleared_when_run_finishes() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![vec!["done"]]).await;

    type_and_submit(&app, "hi").await;
    step_until(&mut app, |a| a.is_running()).await;

    // Positive control: confirm a spinner was actually painted mid-run, so the
    // idle check below is a real "spinner then cleared" regression rather than
    // a test that never saw a spinner at all.
    let mid = app.backend_output();
    assert!(
        mid.chars()
            .any(|c| ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'].contains(&c)),
        "a spinner frame should be painted while running"
    );

    // Regression: Done/Error set is_running false without repainting the bottom
    // row, and the 100ms refresh is gated on is_running, so the spinner froze on
    // screen until the next keypress. The last bottom draw must now be idle.
    step_until(&mut app, |a| !a.is_running()).await;
    let snap = app
        .last_bottom_snapshot()
        .expect("bottom should have been drawn at least once");
    assert!(
        !snap.is_running,
        "last bottom draw should be idle after the run finishes"
    );
    assert!(
        snap.prompt == crate::ui::renderer::PromptSnapshot::Input,
        "last bottom draw should show the input prompt after the run finishes"
    );

    app.teardown().await;
}

#[tokio::test]
async fn queued_input_replays_after_current_run() {
    let _guard = acquire();
    let (mut app, model) = headless_app(vec![vec!["answer one"], vec!["answer two"]]).await;

    // Inject everything up front: the injected events are drained before the
    // freshly spawned agent task is ever polled, so "second" is submitted
    // while the first run is still active and must be queued.
    type_and_submit(&app, "first").await;
    type_and_submit(&app, "second").await;

    step_until(&mut app, |a| a.feed_text().contains("queued: second")).await;
    step_until(&mut app, |a| {
        a.is_running() && a.session().messages.len() >= 3
    })
    .await;
    step_until(&mut app, |a| !a.is_running()).await;

    assert_eq!(
        model.requests().len(),
        2,
        "both turns should have reached the model"
    );
    let messages = &app.session().messages;
    let roles: Vec<(MessageRole, &str)> = messages
        .iter()
        .map(|m| (m.role, m.content.as_str()))
        .collect();
    assert_eq!(
        roles,
        vec![
            (MessageRole::User, "first"),
            (MessageRole::Assistant, "answer one"),
            (MessageRole::User, "second"),
            (MessageRole::Assistant, "answer two"),
        ]
    );

    app.teardown().await;
}

#[tokio::test]
async fn ctrl_c_exits_main_loop_when_idle() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![]).await;

    app.inject(UserEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )))
    .await;

    // The full `run()` returns cleanly once the loop breaks on Ctrl-C.
    app.run().await.expect("run should exit on Ctrl-C");
    app.teardown().await;
}

#[tokio::test]
async fn slash_clear_resets_session_and_feed() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![vec!["hi there"]]).await;

    type_and_submit(&app, "hello").await;
    step_until(&mut app, |a| {
        !a.is_running() && a.session().messages.len() == 2
    })
    .await;
    assert!(app.feed_text().contains("hi there"));

    type_slash_and_submit(&app, "/clear").await;
    step_until(&mut app, |a| {
        a.session().messages.is_empty() && !a.feed_text().contains("hi there")
    })
    .await;

    assert!(app.session().messages.is_empty());
    let feed = app.feed_text();
    assert!(
        feed.contains("zerostack"),
        "cleared feed should show the fresh welcome block: {feed}"
    );

    app.teardown().await;
}

#[tokio::test]
async fn fake_backend_captures_output_and_paste_fills_input() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![]).await;

    // The startup render already went through the fake backend.
    let captured = app.backend_output();
    assert!(
        captured.contains('\x1b'),
        "backend should capture ANSI frames, got {} bytes",
        captured.len()
    );

    app.inject(UserEvent::Paste("a\nb".to_string())).await;
    pump(&mut app).await;
    assert_eq!(app.input_buffer(), "a\nb");

    app.teardown().await;
}

/// Submit a slash command through the command picker: typing "/" opens it, so
/// the first Enter only completes the highlighted command into the buffer (or,
/// when the query has args and matches nothing, just closes the picker) and a
/// second Enter submits — same as the interactive flow.
async fn type_slash_and_submit(app: &App<'static>, text: &str) {
    for c in text.chars() {
        app.inject(char_key(c)).await;
    }
    app.inject(enter_key()).await;
    app.inject(enter_key()).await;
}

#[tokio::test]
async fn ctrl_c_aborts_running_agent() {
    let _guard = acquire();
    let (mut app, model) = headless_app(vec![vec!["second answer"]]).await;

    type_and_submit(&app, "hello").await;
    // Ctrl-C lands in the same FIFO channel right behind the Enter, so it is
    // processed while the run is active (the agent task is never polled until
    // the injected events are drained).
    app.inject(UserEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )))
    .await;

    step_until(&mut app, |a| {
        !a.is_running() && a.feed_text().contains("interrupted")
    })
    .await;

    // The aborted runner never reached the model; the aborted turn keeps the
    // user message but adds no assistant reply.
    assert!(model.requests().is_empty());
    let messages = &app.session().messages;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, MessageRole::User);

    // The loop is still usable: a fresh prompt starts a new run.
    type_and_submit(&app, "again").await;
    step_until(&mut app, |a| {
        !a.is_running() && a.session().messages.len() == 3
    })
    .await;
    let messages = &app.session().messages;
    assert_eq!(messages[1].content.as_str(), "again");
    assert_eq!(messages[2].content.as_str(), "second answer");

    app.teardown().await;
}

#[tokio::test]
async fn slash_rejected_while_running() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![vec!["answer"]]).await;

    type_and_submit(&app, "hello").await;
    type_slash_and_submit(&app, "/help").await;

    step_until(&mut app, |a| {
        a.feed_text()
            .contains("agent is running — wait for it to finish")
    })
    .await;

    // The running turn is unaffected and completes normally.
    step_until(&mut app, |a| {
        !a.is_running() && a.session().messages.len() == 2
    })
    .await;
    assert_eq!(app.session().messages[1].content.as_str(), "answer");

    app.teardown().await;
}

#[tokio::test]
async fn queue_commands_list_and_pop() {
    let _guard = acquire();
    let (mut app, model) = headless_app(vec![vec!["answer a"]]).await;

    type_and_submit(&app, "a").await;
    type_and_submit(&app, "b").await;
    type_slash_and_submit(&app, "/queue ls").await;
    type_slash_and_submit(&app, "/queue pop").await;

    step_until(&mut app, |a| a.feed_text().contains("  1. b")).await;
    step_until(&mut app, |a| a.feed_text().contains("unqueued: b")).await;
    step_until(&mut app, |a| !a.is_running()).await;

    let feed = app.feed_text();
    assert!(feed.contains("queued: b"), "feed: {feed}");
    assert!(feed.contains("queued (1):"), "feed: {feed}");

    // The popped input never ran: one model call, one exchange.
    assert_eq!(model.requests().len(), 1);
    let messages = &app.session().messages;
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content.as_str(), "a");

    app.teardown().await;
}

#[tokio::test]
async fn paste_multiline_submits_as_one_message() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![vec!["got it"]]).await;

    app.inject(UserEvent::Paste("line1\nline2".to_string()))
        .await;
    app.inject(enter_key()).await;

    step_until(&mut app, |a| {
        !a.is_running() && a.session().messages.len() == 2
    })
    .await;

    let messages = &app.session().messages;
    assert_eq!(messages[0].role, MessageRole::User);
    assert_eq!(messages[0].content.as_str(), "line1\nline2");

    app.teardown().await;
}

#[tokio::test]
async fn ctrl_r_toggles_reasoning_visibility() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![]).await;

    let ctrl_r = || UserEvent::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    app.inject(ctrl_r()).await;
    step_until(&mut app, |a| {
        a.feed_text().contains("reasoning visibility: on")
    })
    .await;

    app.inject(ctrl_r()).await;
    step_until(&mut app, |a| {
        a.feed_text().contains("reasoning visibility: off")
    })
    .await;

    app.teardown().await;
}

/// Build a headless app with two quick models on the same provider, so
/// `Alt+M` switching stays local (no client rebuild, no network).
async fn headless_app_with_quick_models() -> App<'static> {
    isolate_data_dirs();
    let mut quick = HashMap::new();
    quick.insert(
        "fast".to_string(),
        crate::config::QuickModelConfig {
            provider: compact_str::CompactString::new("anthropic"),
            model: compact_str::CompactString::new("claude-fast-test"),
            input_token_cost: 1.0,
            output_token_cost: 2.0,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );
    quick.insert(
        "pro".to_string(),
        crate::config::QuickModelConfig {
            provider: compact_str::CompactString::new("anthropic"),
            model: compact_str::CompactString::new("claude-pro-test"),
            input_token_cost: 3.0,
            output_token_cost: 4.0,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );
    let cfg: &'static Config = Box::leak(Box::new(Config {
        quick_models: Some(quick),
        ..Default::default()
    }));
    let cli: &'static Cli = Box::leak(Box::new(Cli {
        api_key: Some("test-key".to_string()),
        no_session: true,
        no_color: true,
        ..Default::default()
    }));
    let session: &'static mut Session = Box::leak(Box::new(Session::new(
        "anthropic",
        "claude-sonnet-4-5",
        200_000,
        "tui-switcher-test",
    )));
    let context: &'static mut ContextFiles =
        Box::leak(Box::new(crate::context::load_with_prompts_dirs(true, &[])));
    let client =
        crate::provider::create_client("anthropic", Some("test-key"), &HashMap::new(), None)
            .expect("create test client");
    let ui = UiContext::new(
        cli,
        cfg,
        session,
        context,
        client,
        None,
        None,
        Sandbox::new(false, "bwrap"),
        None,
    );
    let model = fake_model::text_turns(Vec::<Vec<&str>>::new());
    let agent = AnyAgent::Mock(rig::agent::AgentBuilder::new(model).build());
    App::new_headless(
        ui,
        Some(agent),
        None,
        None,
        Box::new(FakeBackend::new(80, 24)),
    )
    .await
    .expect("build headless app")
}

fn alt_key(c: char) -> UserEvent {
    UserEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

fn esc_key() -> UserEvent {
    UserEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
}

#[tokio::test]
async fn alt_m_switcher_esc_cancels_without_switching() {
    let _guard = acquire();
    let mut app = headless_app_with_quick_models().await;
    let before = app.session().model.to_string();

    app.inject(alt_key('m')).await;
    step_until(&mut app, |a| a.switcher_kind() == Some("model")).await;
    app.inject(esc_key()).await;
    step_until(&mut app, |a| a.switcher_kind().is_none()).await;

    assert_eq!(app.session().model.as_str(), before);

    app.teardown().await;
}

#[tokio::test]
async fn scroll_and_resize_events() {
    let _guard = acquire();
    // A long response so the feed overflows the 80x24 fake terminal.
    let long_response: String = (0..45)
        .map(|i| format!("response line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut app, _model) = headless_app(vec![vec![long_response.as_str()]]).await;

    type_and_submit(&app, "hello").await;
    step_until(&mut app, |a| {
        !a.is_running() && a.session().messages.len() == 2
    })
    .await;
    assert!(!app.is_scrolling());

    for _ in 0..3 {
        app.inject(UserEvent::ScrollUp).await;
    }
    step_until(&mut app, |a| a.is_scrolling()).await;
    assert!(
        app.backend_output().contains("SCROLL"),
        "scrolled viewport should paint a scroll indicator"
    );

    for _ in 0..3 {
        app.inject(UserEvent::ScrollDown).await;
    }
    app.inject(UserEvent::Resize).await;
    step_until(&mut app, |a| !a.is_scrolling()).await;

    app.teardown().await;
}

fn ctrl_key(c: char) -> UserEvent {
    UserEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

/// Like `step_until`, but every pumped step must keep the loop running.
async fn step_until_continuing(
    app: &mut App<'static>,
    mut done: impl FnMut(&App<'static>) -> bool,
) {
    for _ in 0..100 {
        if done(app) {
            return;
        }
        if let Ok(result) =
            tokio::time::timeout(std::time::Duration::from_millis(250), app.step()).await
        {
            let flow = result.expect("step failed");
            assert!(
                matches!(flow, std::ops::ControlFlow::Continue(())),
                "the loop must not quit here"
            );
        }
    }
    assert!(done(app), "condition not met");
}

/// A turn of two provider calls (tool call, then the answer): each call is
/// counted exactly once (rig's `Done` usage is the run's aggregate of the very
/// same calls), cache totals accumulate per call, and the context meter is
/// calibrated on the LAST call's prompt, not on the sum of both prompts.
#[tokio::test]
async fn multi_call_turn_counts_each_call_once_and_calibrates_on_last_call() {
    let _guard = acquire();
    let agent = AnyAgent::Mock(
        rig::agent::AgentBuilder::new(crate::tests::runner_usage_tests::two_call_model())
            .tool(crate::tests::runner_usage_tests::CountTool(
                std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            ))
            .default_max_turns(4)
            .build(),
    );
    let mut app = headless_app_with_agent(agent).await;

    type_and_submit(&app, "go").await;
    step_until(&mut app, |a| a.is_running()).await;
    step_until(&mut app, |a| !a.is_running()).await;

    let s = app.session();
    assert_eq!(s.messages.last().unwrap().content.as_str(), "done");
    // Calls: (in 1000, out 10, cached 200, creation 50), (1500, 20, 300, 0).
    assert_eq!(s.total_input_tokens, 2_500);
    assert_eq!(s.total_output_tokens, 30);
    assert_eq!(s.total_cached_input_tokens, 500);
    assert_eq!(s.total_cache_creation_input_tokens, 50);

    let cfg = Config::default();
    let native = cfg.is_anthropic_native(&s.provider, &s.model);
    let cost = |i, o, c, w| {
        crate::pricing::estimate_cost(
            crate::pricing::billable_input_tokens(native, i, c, w),
            o,
            s.input_token_cost,
            s.output_token_cost,
        )
    };
    let expected_cost = cost(1_000, 10, 200, 50) + cost(1_500, 20, 300, 0);
    assert!(
        (s.total_cost - expected_cost).abs() < 1e-12,
        "cost {} != per-call sum {expected_cost}",
        s.total_cost
    );

    // Calibrated on the last call only: its prompt + its output.
    let last_prompt = Session::real_input_tokens(native, 1_500, 300, 0);
    assert_eq!(s.calibrated_tokens, last_prompt + 20);
    let summed_prompts = Session::real_input_tokens(native, 2_500, 500, 50);
    assert!(s.calibrated_tokens < summed_prompts);

    app.teardown().await;
}

/// A block pushed mid-stream (here the `queued:` notice) must neither swallow
/// the reply's remaining tokens nor be deleted when the reply finishes.
#[tokio::test]
async fn streamed_reply_survives_block_pushed_mid_stream() {
    let _guard = acquire();
    let chunks: Vec<String> = (0..15).map(|i| format!("w{i:02} ")).collect();
    let first_turn: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let (mut app, _model) = headless_app(vec![first_turn, vec!["answer two"]]).await;

    type_and_submit(&app, "first").await;
    step_until(&mut app, |a| a.feed_text().contains("w00")).await;
    // Mid-stream: a queued prompt pushes its own feed block.
    type_and_submit(&app, "second").await;
    step_until(&mut app, |a| {
        !a.is_running() && a.session().messages.len() == 4
    })
    .await;

    let full_reply = chunks.concat();
    let full_reply = full_reply.trim_end();
    assert_eq!(app.session().messages[1].content.trim_end(), full_reply);
    let feed = app.feed_text();
    assert!(
        feed.contains(full_reply),
        "the whole streamed reply must stay visible: {feed}"
    );
    assert!(
        feed.contains("queued: second"),
        "the interleaved block must survive: {feed}"
    );
    assert!(feed.contains("answer two"), "feed: {feed}");

    app.teardown().await;
}

/// Ctrl-C with a draft clears it instead of quitting; Ctrl-D with text is the
/// editor's delete-forward; on an empty input Ctrl-D still quits.
#[tokio::test]
async fn ctrl_c_and_ctrl_d_edit_nonempty_input_instead_of_quitting() {
    let _guard = acquire();
    let (mut app, _model) = headless_app(vec![]).await;

    for c in "draft".chars() {
        app.inject(char_key(c)).await;
    }
    app.inject(ctrl_key('c')).await;
    step_until_continuing(&mut app, |a| a.input_buffer().is_empty()).await;

    for c in "abc".chars() {
        app.inject(char_key(c)).await;
    }
    // Cursor back to the start (Ctrl-B: one char left; `Home` scrolls the chat).
    for _ in 0..3 {
        app.inject(ctrl_key('b')).await;
    }
    app.inject(ctrl_key('d')).await;
    step_until_continuing(&mut app, |a| a.input_buffer() == "bc").await;

    // Clear the remaining draft, then Ctrl-D on the empty input quits.
    app.inject(ctrl_key('c')).await;
    step_until_continuing(&mut app, |a| a.input_buffer().is_empty()).await;
    app.inject(ctrl_key('d')).await;
    app.run()
        .await
        .expect("run should exit on Ctrl-D with empty input");
    app.teardown().await;
}
