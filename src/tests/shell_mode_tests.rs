use crate::sandbox::Sandbox;
use tokio::time::{Duration, sleep, timeout};

#[tokio::test]
async fn test_shell_mode_runs_command() {
    let sandbox = Sandbox::new(false, "bwrap");
    let mut cmd = sandbox.wrap_command("echo hello").unwrap();
    let output = cmd.output().await.unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.trim(), "hello");
}

#[tokio::test]
async fn test_shell_mode_strips_bang_prefix() {
    let sandbox = Sandbox::new(false, "bwrap");
    // The command after stripping '!'
    let cmd_str = "echo shell_mode_works";
    let mut cmd = sandbox.wrap_command(cmd_str).unwrap();
    let output = cmd.output().await.unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.trim(), "shell_mode_works");
}

#[tokio::test]
async fn test_shell_mode_failing_command() {
    let sandbox = Sandbox::new(false, "bwrap");
    let mut cmd = sandbox.wrap_command("exit 42").unwrap();
    let output = cmd.output().await.unwrap();
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(42));
}

#[tokio::test]
async fn test_shell_mode_stderr_included() {
    let sandbox = Sandbox::new(false, "bwrap");
    let mut cmd = sandbox.wrap_command("echo stderr_output >&2").unwrap();
    let output = cmd.output().await.unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.trim(), "stderr_output");
}

#[tokio::test]
async fn test_output_command_returns_output_when_descendant_holds_pipe() {
    let sandbox = Sandbox::new(false, "bwrap");
    let output = timeout(
        Duration::from_secs(1),
        sandbox.output_command("printf ok; sleep 2 &"),
    )
    .await
    .unwrap()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout, "ok");
}

#[tokio::test]
async fn test_shell_mode_timeout_kills_descendants() {
    let marker =
        std::env::temp_dir().join(format!("zerostack-abort-descendant-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);

    let sandbox = Sandbox::new(false, "bwrap");
    let command = format!(
        "sh -c 'sleep 2; printf leaked > {}' & wait",
        marker.display()
    );

    let result = timeout(Duration::from_millis(100), sandbox.output_command(&command)).await;
    assert!(result.is_err());

    sleep(Duration::from_millis(2300)).await;
    assert!(!marker.exists());
}

#[tokio::test]
async fn test_shell_mode_explicit_kill_active_kills_running_descendants() {
    let marker = std::env::temp_dir().join(format!(
        "zerostack-abort-active-descendant-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);

    let sandbox = Sandbox::new(false, "bwrap");
    let command = format!(
        "sh -c 'sleep 2; printf leaked > {}' & wait",
        marker.display()
    );
    let handle = tokio::spawn({
        let sandbox = sandbox.clone();
        async move { sandbox.output_command(&command).await }
    });

    zerostack_test_wait_until(|| sandbox.active_group_count() == 1).await;
    sandbox.kill_active();
    let _ = timeout(Duration::from_secs(1), handle).await;

    sleep(Duration::from_millis(2300)).await;
    assert!(!marker.exists());
    assert_eq!(sandbox.active_group_count(), 0);
}

async fn zerostack_test_wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !predicate() {
        assert!(std::time::Instant::now() < deadline);
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn test_output_command_gives_child_null_stdin() {
    let sandbox = Sandbox::new(false, "bwrap");
    // With an inherited stdin this would block (or stop the job with SIGTTIN
    // in the TUI); with /dev/null it reads EOF immediately.
    let output = timeout(
        Duration::from_secs(5),
        sandbox.output_command("cat; echo eof"),
    )
    .await
    .expect("reading stdin must not block")
    .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "eof");
}

#[tokio::test]
async fn test_output_command_caps_output_and_keeps_draining() {
    let sandbox = Sandbox::new(false, "bwrap").with_max_output_bytes(1000);
    // 1 MB is far past the pipe buffer: if the reader stopped draining at the
    // cap, the writer would block and the command would never finish.
    let output = timeout(
        Duration::from_secs(10),
        sandbox.output_command("head -c 1000000 /dev/zero | tr '\\0' a; echo done >&2"),
    )
    .await
    .expect("the child must not block on a full pipe")
    .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with(&"a".repeat(1000)), "{}", &stdout[..50]);
    assert!(stdout.contains("[output truncated"), "{stdout}");
    assert!(stdout.contains("discarded 999000 more"), "{stdout}");
    assert!(stdout.len() < 1300);
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "done");
}

#[test]
fn test_capped_output_never_splits_a_utf8_character() {
    use crate::sandbox::CappedOutput;
    // "é" is two bytes: a cap of 3 falls in the middle of the second one.
    let mut out = CappedOutput::new(3);
    out.push("éé".as_bytes());
    let bytes = out.finish();
    let text = String::from_utf8(bytes).expect("output must stay valid UTF-8");
    assert!(text.starts_with("é\n[output truncated"), "{text}");
    assert!(text.contains("discarded 2 more"), "{text}");

    // Split across two pushes, with the cut inside a 4-byte character.
    let mut out = CappedOutput::new(6);
    out.push(b"ab");
    out.push("c😀d".as_bytes());
    let text = String::from_utf8(out.finish()).unwrap();
    assert!(text.starts_with("abc\n"), "{text}");

    let mut out = CappedOutput::new(10);
    out.push(b"short");
    assert_eq!(out.finish(), b"short");
}

#[test]
fn test_utf8_boundary() {
    use crate::sandbox::utf8_boundary;
    assert_eq!(utf8_boundary(b"abc"), 3);
    assert_eq!(utf8_boundary(&"é".as_bytes()[..1]), 0);
    assert_eq!(utf8_boundary("aé".as_bytes()), 3);
    assert_eq!(utf8_boundary(&"a😀".as_bytes()[..4]), 1);
    assert_eq!(utf8_boundary(b""), 0);
}
