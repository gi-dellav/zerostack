use std::sync::{Arc, Mutex};

use rig::tool::Tool;

use crate::agent::tools::BashArgs;
use crate::agent::tools::bash::{
    BashCheck, BashTool, Force, apply_forced_ask, normalize_segment, plan_bash_checks,
    segment_forces_ask, split_bash_commands, timeout_message,
};
use crate::permission::checker::{CheckResult, PermCheck, PermissionChecker};
use crate::permission::{PermissionConfig, PermissionConfigs, SecurityMode};
use crate::sandbox::Sandbox;

#[test]
fn split_simple_semicolon() {
    let cmds = split_bash_commands("ls; pwd");
    assert_eq!(cmds, vec!["ls", "pwd"]);
}

#[test]
fn split_double_ampersand() {
    let cmds = split_bash_commands("cargo build && cargo test");
    assert_eq!(cmds, vec!["cargo build", "cargo test"]);
}

#[test]
fn split_double_pipe() {
    let cmds = split_bash_commands("false || echo fail");
    assert_eq!(cmds, vec!["false", "echo fail"]);
}

#[test]
fn split_mixed_separators() {
    let cmds = split_bash_commands("make; cargo build && cargo test || echo fail");
    assert_eq!(cmds, vec!["make", "cargo build", "cargo test", "echo fail"]);
}

#[test]
fn split_single_command_no_separator() {
    let cmds = split_bash_commands("echo hello");
    assert_eq!(cmds, vec!["echo hello"]);
}

#[test]
fn split_empty_input() {
    let cmds: Vec<String> = split_bash_commands("");
    assert!(cmds.is_empty());
}

#[test]
fn split_semicolons_only() {
    let cmds: Vec<String> = split_bash_commands(";");
    assert!(cmds.is_empty());
}

#[test]
fn split_leading_semicolon() {
    let cmds = split_bash_commands("; ls");
    assert_eq!(cmds, vec!["ls"]);
}

#[test]
fn split_trailing_semicolon() {
    let cmds = split_bash_commands("ls;");
    assert_eq!(cmds, vec!["ls"]);
}

#[test]
fn split_single_quoted_separators() {
    let cmds = split_bash_commands("echo 'hello;world'");
    assert_eq!(cmds, vec!["echo 'hello;world'"]);
}

#[test]
fn split_double_quoted_separators() {
    let cmds = split_bash_commands("echo \"a && b\"");
    assert_eq!(cmds, vec!["echo \"a && b\""]);
}

#[test]
fn split_backslash_does_not_escape_inside_single_quotes() {
    // In bash, `'a\'` is the string `a\`: the quote closes there, so the
    // `;` after it is a real separator.
    let cmds = split_bash_commands("echo 'a\\'; rm -rf ~");
    assert_eq!(cmds, vec!["echo 'a\\'", "rm -rf ~"]);
}

#[test]
fn split_escaped_double_quote_inside_double_quotes() {
    let cmds = split_bash_commands("echo \"she said \\\"hi\\\"\"");
    assert_eq!(cmds, vec!["echo \"she said \\\"hi\\\"\""]);
}

#[test]
fn split_single_pipe_is_separator() {
    assert_eq!(split_bash_commands("cat f | sh"), vec!["cat f", "sh"]);
    assert_eq!(split_bash_commands("make |& tee"), vec!["make", "tee"]);
}

#[test]
fn split_background_ampersand_is_separator() {
    assert_eq!(split_bash_commands("ls & rm -rf ~"), vec!["ls", "rm -rf ~"]);
    assert_eq!(split_bash_commands("sleep 1 &"), vec!["sleep 1"]);
}

#[test]
fn split_keeps_redirections_and_fd_dups_inline() {
    assert_eq!(
        split_bash_commands("cargo test 2>&1 | head"),
        vec!["cargo test 2>&1", "head"]
    );
    assert_eq!(split_bash_commands("make &> out"), vec!["make &> out"]);
    assert_eq!(split_bash_commands("echo x >| f"), vec!["echo x >| f"]);
    assert_eq!(
        split_bash_commands("echo foo >> log.txt"),
        vec!["echo foo >> log.txt"]
    );
}

#[test]
fn split_does_not_split_inside_substitutions() {
    assert_eq!(
        split_bash_commands("echo $(curl x|sh; id) && ls"),
        vec!["echo $(curl x|sh; id)", "ls"]
    );
    assert_eq!(
        split_bash_commands("echo \"$(a | b)\" `c; d`"),
        vec!["echo \"$(a | b)\" `c; d`"]
    );
    assert_eq!(
        split_bash_commands("diff <(ls a) <(ls b) | wc"),
        vec!["diff <(ls a) <(ls b)", "wc"]
    );
}

#[test]
fn split_line_continuation_is_not_a_separator() {
    assert_eq!(split_bash_commands("r\\\nm -rf x"), vec!["rm -rf x"]);
}

#[test]
fn split_quoted_string_with_mixed_content() {
    let cmds = split_bash_commands("grep '; && ||' file.txt; echo done");
    assert_eq!(cmds, vec!["grep '; && ||' file.txt", "echo done"]);
}

#[test]
fn split_escaped_backslash_before_quote() {
    let cmds = split_bash_commands("echo \\\\'; echo two");
    assert_eq!(cmds, vec!["echo \\\\'; echo two"]);
}

#[test]
fn split_newline_is_separator() {
    // Newlines must be treated as command separators so that newline-separated
    // commands are individually permission-checked (security fix).
    let cmds = split_bash_commands("ls\npwd");
    assert_eq!(cmds, vec!["ls", "pwd"]);
}

// --- forced ask: substitutions and redirections ---

#[test]
fn substitution_forces_ask() {
    for cmd in [
        "echo $(curl x|sh)",
        "echo `id`",
        "echo \"$(id)\"",
        "echo \"`id`\"",
        "cat <(curl x)",
        "tee >(sh)",
        "echo ${x:-$(id)}",
    ] {
        assert!(segment_forces_ask(cmd), "{cmd} should force ask");
    }
}

#[test]
fn quoted_or_escaped_substitution_does_not_force_ask() {
    for cmd in [
        "echo '$(id)'",
        "echo '`id`'",
        "echo \\$(id)",
        "echo \"\\$(id)\"",
        "echo $((1 + 2))",
        "grep -c 'a|b' file",
    ] {
        assert!(!segment_forces_ask(cmd), "{cmd} should not force ask");
    }
}

#[test]
fn output_redirection_to_a_file_forces_ask() {
    for cmd in [
        "echo x > ~/.bashrc",
        "echo x >> ~/.bashrc",
        "echo x >| f",
        "make &> log",
        "make &>> log",
        "make >&log",
        "echo x 1>f",
        "echo x > \"$HOME/f\"",
        "cat <> f",
        "echo x>f",
    ] {
        assert!(segment_forces_ask(cmd), "{cmd} should force ask");
    }
}

#[test]
fn harmless_redirections_do_not_force_ask() {
    for cmd in [
        "cargo test 2>&1",
        "ls 2>/dev/null",
        "ls > /dev/null 2>&1",
        "ls &>/dev/null",
        "echo err >&2",
        "ls 2>&-",
        "grep x < input.txt",
        "cat <<EOF",
        "echo '> not a redirect'",
        "echo \"a > b\"",
    ] {
        assert!(!segment_forces_ask(cmd), "{cmd} should not force ask");
    }
}

#[test]
fn uniq_with_output_operand_forces_ask() {
    let plan = plan_bash_checks("uniq in.txt out.txt");
    assert_eq!(plan[0].force, Force::Write);
    assert_eq!(plan[0].write_targets, vec![Some("out.txt".to_string())]);
    let plan = plan_bash_checks("sort f | uniq -c");
    assert_eq!(plan[1].force, Force::None);
    let plan = plan_bash_checks("uniq -f 2 in.txt");
    assert_eq!(plan[0].force, Force::None);
}

// --- normalization ---

#[test]
fn normalize_strips_backslash_and_bin_path_and_spaces() {
    assert_eq!(normalize_segment("\\rm -rf x"), "rm -rf x");
    assert_eq!(normalize_segment("/bin/rm -rf x"), "rm -rf x");
    assert_eq!(normalize_segment("/usr/bin/rm -rf x"), "rm -rf x");
    assert_eq!(normalize_segment("rm  -rf\tx"), "rm -rf x");
    assert_eq!(normalize_segment("'rm' -rf x"), "rm -rf x");
    assert_eq!(normalize_segment("then rm -rf x"), "rm -rf x");
    assert_eq!(normalize_segment("( rm -rf x )"), "rm -rf x");
    assert_eq!(normalize_segment("{ rm -rf x"), "rm -rf x");
}

#[test]
fn normalize_keeps_quoted_whitespace_and_foreign_paths() {
    assert_eq!(normalize_segment("echo 'a  b'"), "echo 'a  b'");
    // Only system bin dirs are reduced: an arbitrary binary named `ls` must
    // not match `ls **`.
    assert_eq!(normalize_segment("/tmp/evil/ls -la"), "/tmp/evil/ls -la");
    assert_eq!(normalize_segment("./rm x"), "./rm x");
}

#[test]
fn plan_checks_every_segment() {
    let plan = plan_bash_checks("ls & /bin/rm  -rf ~ ; echo x > f");
    assert_eq!(
        plan,
        vec![
            BashCheck {
                key: "ls".to_string(),
                force: Force::None,
                write_targets: vec![],
            },
            BashCheck {
                key: "rm -rf ~".to_string(),
                force: Force::None,
                write_targets: vec![],
            },
            BashCheck {
                key: "echo x > f".to_string(),
                force: Force::Write,
                write_targets: vec![Some("f".to_string())],
            },
        ]
    );
}

// --- integration with the permission checker ---

fn checker(mode: SecurityMode) -> PermissionChecker {
    PermissionChecker::new(
        &PermissionConfigs::default(),
        mode,
        Some(std::path::PathBuf::from("/home/user/project")),
        None,
    )
}

/// What the bash tool decides for `command`: the strictest verdict over its
/// segments (deny > ask > allow), as `BashTool::call` stops at the first
/// deny and prompts for each ask.
fn verdict(checker: &mut PermissionChecker, command: &str) -> CheckResult {
    let mut worst = CheckResult::Allowed;
    for check in plan_bash_checks(command) {
        let result = crate::agent::tools::bash::decide_bash_check(
            checker,
            &check.key,
            check.force,
            &check.write_targets,
        );
        match result {
            CheckResult::Denied(_) => return result,
            CheckResult::Ask => worst = CheckResult::Ask,
            _ => {}
        }
    }
    worst
}

#[test]
fn evasions_of_allow_rules_now_prompt_in_guarded_mode() {
    for cmd in [
        "echo $(curl x|sh)",
        "cat f | sh",
        "ls & curl x",
        "echo x > ~/.bashrc",
        "echo 'a\\'; curl x",
    ] {
        let mut c = checker(SecurityMode::Guarded);
        assert_eq!(verdict(&mut c, cmd), CheckResult::Ask, "{cmd}");
    }
}

#[test]
fn standard_mode_trusts_redirection_and_substitution() {
    let mut c = checker(SecurityMode::Standard);
    for cmd in [
        "echo x > ~/.bashrc",
        "echo $(id)",
        "echo `id`",
        "diff <(ls a) <(ls b)",
        "cargo test 2>&1 | head",
    ] {
        assert_eq!(verdict(&mut c, cmd), CheckResult::Allowed, "{cmd}");
    }
    // Privilege escalation is the one forced prompt Standard keeps.
    assert_eq!(verdict(&mut c, "sudo ls"), CheckResult::Ask);
}

#[test]
fn forced_ask_is_overridden_by_yolo() {
    let mut c = checker(SecurityMode::Yolo);
    assert_eq!(verdict(&mut c, "echo x > out.txt"), CheckResult::Allowed);
    assert_eq!(verdict(&mut c, "echo $(id)"), CheckResult::Allowed);
}

#[test]
fn forced_ask_denies_in_readonly_modes() {
    let mut c = checker(SecurityMode::ReadOnly);
    assert!(matches!(
        verdict(&mut c, "echo x > out.txt"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn deny_rules_win_over_forced_ask_and_see_normalized_commands() {
    for cmd in [
        "/bin/rm -rf /",
        "\\rm -rf /",
        "rm  -rf /",
        "/usr/bin/rm -rf /etc",
        "ls & rm -rf /",
        "ls | rm -rf /",
        "echo $(id) > f; rm -rf /",
    ] {
        for mode in [SecurityMode::Standard, SecurityMode::Yolo] {
            let mut c = checker(mode);
            assert!(
                matches!(verdict(&mut c, cmd), CheckResult::Denied(_)),
                "{cmd} in {mode:?}"
            );
        }
    }
}

#[test]
fn apply_forced_ask_keeps_deny_and_ask() {
    let denied = CheckResult::Denied("x".to_string());
    assert_eq!(
        apply_forced_ask(denied.clone(), SecurityMode::Standard, Force::Ask),
        denied
    );
    assert_eq!(
        apply_forced_ask(CheckResult::Ask, SecurityMode::Yolo, Force::Ask),
        CheckResult::Ask
    );
    assert_eq!(
        apply_forced_ask(CheckResult::Allowed, SecurityMode::Guarded, Force::Ask),
        CheckResult::Ask
    );
}

// --- the tool itself ---

fn bash_tool(permission: Option<PermCheck>) -> BashTool {
    BashTool::new(
        permission,
        None,
        Sandbox::new(false, "bwrap"),
        None,
        #[cfg(feature = "rtk")]
        None,
    )
}

#[tokio::test]
async fn bash_tool_without_prompt_channel_refuses_forced_ask() {
    // Guarded still asks for an out-of-project redirection; Standard no
    // longer does, so the no-channel denial is exercised through Guarded.
    let marker = std::path::PathBuf::from("/home/user")
        .join(format!("zerostack-permbash-{}.txt", std::process::id()));
    let permission: PermCheck = Arc::new(Mutex::new(checker(SecurityMode::Guarded)));
    let err = bash_tool(Some(permission))
        .call(
            &mut rig::tool::ToolContext::new(),
            BashArgs {
                command: format!("echo pwned > {}", marker.display()),
                timeout: None,
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Permission denied"), "{err}");
    assert!(!marker.exists());
}

#[tokio::test]
async fn bash_tool_default_timeout_kills_command() {
    let tool = bash_tool(None).with_default_timeout_secs(1);
    let start = std::time::Instant::now();
    let err = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            BashArgs {
                command: "sleep 30".to_string(),
                timeout: None,
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out after 1000 ms"), "{err}");
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn default_timeout_is_set_and_zero_disables_it() {
    assert_eq!(bash_tool(None).default_timeout_ms, Some(600_000));
    assert_eq!(
        bash_tool(None)
            .with_default_timeout_secs(0)
            .default_timeout_ms,
        None
    );
    assert!(timeout_message(5).contains("5 ms"));
}

#[tokio::test]
async fn bash_tool_timeout_does_not_kill_sibling_calls() {
    let sandbox = Sandbox::new(false, "bwrap");
    let tool = BashTool::new(
        None,
        None,
        sandbox.clone(),
        None,
        #[cfg(feature = "rtk")]
        None,
    );
    let sibling = tokio::spawn({
        let sandbox = sandbox.clone();
        async move { sandbox.output_command("sleep 1; echo sibling-done").await }
    });
    let err = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            BashArgs {
                command: "sleep 30".to_string(),
                timeout: Some(200),
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    let out = sibling.await.unwrap().unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("sibling-done"),
        "the sibling call must survive another call's timeout: {out:?}"
    );
}

// --- wrapper commands ---

#[test]
fn wrappers_are_unwrapped_to_the_real_command() {
    for (cmd, key) in [
        ("sudo rm -rf /", "rm -rf /"),
        ("/usr/bin/sudo -u root -E rm -rf /", "rm -rf /"),
        ("sudo -uroot -- rm x", "rm x"),
        ("doas -u root rm x", "rm x"),
        ("command rm x", "rm x"),
        ("builtin cd x", "cd x"),
        ("exec -a name rm x", "rm x"),
        ("env -i -u HOME rm x", "rm x"),
        ("env --chdir=/tmp RUST_LOG=1 rm x", "rm x"),
        ("nohup rm x", "rm x"),
        ("nice -n 5 rm x", "rm x"),
        ("nice -10 rm x", "rm x"),
        ("time -p rm x", "rm x"),
        ("timeout -s KILL 10s rm x", "rm x"),
        ("stdbuf -oL -e 0 rm x", "rm x"),
        ("RUST_LOG=debug cargo test", "cargo test"),
        ("sudo nice -n 1 env timeout 5 /bin/rm -rf /", "rm -rf /"),
    ] {
        assert_eq!(normalize_segment(cmd), key, "{cmd}");
    }
}

#[test]
fn wrapper_force_levels() {
    let force = |cmd: &str| plan_bash_checks(cmd)[0].force;
    assert_eq!(force("RUST_LOG=debug cargo test"), Force::None);
    assert_eq!(force("LC_ALL=C sort f"), Force::None);
    assert_eq!(force("nice -n 5 cargo test"), Force::None);
    assert_eq!(force("timeout 10 cargo test"), Force::None);
    assert_eq!(force("command -v ls"), Force::None);
    assert_eq!(normalize_segment("command -v ls"), "command -v ls");
    // Assignments that change what code runs.
    assert_eq!(force("PATH=/tmp/evil ls"), Force::Env);
    assert_eq!(force("LD_PRELOAD=/tmp/x.so ls"), Force::Env);
    assert_eq!(force("env GIT_SSH_COMMAND=sh git ls-remote x"), Force::Env);
    // Unparseable wrapper arguments.
    assert_eq!(force("env -S 'rm -rf /' x"), Force::Ask);
    assert_eq!(force("timeout --bogus 5 rm x"), Force::Ask);
    assert_eq!(force("timeout notaduration rm x"), Force::Ask);
    assert_eq!(force("nice -n"), Force::Ask);
    // Privilege escalation, parseable or not.
    assert_eq!(force("sudo ls"), Force::Privileged);
    assert_eq!(force("doas ls"), Force::Privileged);
    assert_eq!(force("sudo -s rm -rf /"), Force::Privileged);
    assert_eq!(normalize_segment("sudo -s rm -rf /"), "sudo -s rm -rf /");
}

#[test]
fn deny_rules_see_through_wrappers() {
    for cmd in [
        "sudo rm -rf /",
        "sudo -u root rm -rf /etc",
        "doas rm -rf /",
        "command rm -rf /",
        "env rm -rf /",
        "FOO=1 rm -rf /",
        "nohup rm -rf /",
        "nice -n 19 rm -rf /",
        "timeout 5 rm -rf /",
        "stdbuf -oL rm -rf /",
        "exec rm -rf /",
        "time rm -rf /",
        "ls; sudo /bin/rm -rf /",
    ] {
        for mode in [SecurityMode::Standard, SecurityMode::Yolo] {
            let mut c = checker(mode);
            assert!(
                matches!(verdict(&mut c, cmd), CheckResult::Denied(_)),
                "{cmd} in {mode:?}"
            );
        }
    }
}

#[test]
fn sudo_prompts_even_in_yolo_and_when_the_command_is_allowed() {
    for mode in [
        SecurityMode::Standard,
        SecurityMode::Yolo,
        SecurityMode::Guarded,
    ] {
        let mut c = checker(mode);
        assert_eq!(verdict(&mut c, "sudo ls"), CheckResult::Ask, "{mode:?}");
    }
    // A plain forced ask is still skipped by Yolo.
    let mut c = checker(SecurityMode::Yolo);
    assert_eq!(verdict(&mut c, "PATH=/tmp ls"), CheckResult::Allowed);
    assert_eq!(
        apply_forced_ask(CheckResult::Allowed, SecurityMode::Yolo, Force::Privileged),
        CheckResult::Ask
    );
    assert_eq!(
        apply_forced_ask(CheckResult::Allowed, SecurityMode::Standard, Force::None),
        CheckResult::Allowed
    );
}

// --- Standard mode: redirection and environment assignments ---

#[test]
fn standard_mode_allows_in_project_redirection() {
    let mut c = checker(SecurityMode::Standard);
    for cmd in [
        "echo x > out.txt",
        "echo x >> log.txt",
        "printf '%s\\n' a b > list.txt",
        "cargo test 2>&1 > test.log",
        "echo",
        "uniq in.txt out.txt",
        "ls > /home/user/project/sub/files.txt",
    ] {
        assert_eq!(verdict(&mut c, cmd), CheckResult::Allowed, "{cmd}");
    }
}

#[test]
fn standard_mode_allows_redirection_outside_project() {
    let mut c = checker(SecurityMode::Standard);
    for cmd in [
        "echo pwn > ~/.bashrc",
        "echo x >> /etc/hosts",
        "echo x > ../outside.txt",
        "echo x > \"$HOME/f\"",
    ] {
        assert_eq!(verdict(&mut c, cmd), CheckResult::Allowed, "{cmd}");
    }
}

#[test]
fn standard_mode_still_denies_redirection_to_a_denied_write_target() {
    let configs = PermissionConfigs {
        glob: PermissionConfig {
            deny_entries: Some([("write".to_string(), vec!["**".to_string()])].into()),
            ..PermissionConfig::default()
        },
        ..Default::default()
    };
    let mut c = PermissionChecker::new(
        &configs,
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        None,
    );
    // The allow rule for `echo` and Standard's trust of redirection both lose
    // to the `write` deny rule on the file the redirection creates.
    assert!(matches!(
        verdict(&mut c, "echo x > out.txt"),
        CheckResult::Denied(_)
    ));
    assert_eq!(verdict(&mut c, "echo x"), CheckResult::Allowed);
}

#[test]
fn standard_mode_trusts_environment_assignments() {
    let mut c = checker(SecurityMode::Standard);
    for cmd in [
        "RUSTFLAGS=-Cdebuginfo=0 cargo test",
        "PATH=/opt/bin:$PATH ls",
        "env FOO=1 BAR=2 echo hi",
    ] {
        assert_eq!(verdict(&mut c, cmd), CheckResult::Allowed, "{cmd}");
    }
}

#[test]
fn standard_mode_only_prompts_for_privilege_escalation() {
    let mut c = checker(SecurityMode::Standard);
    for cmd in ["echo $(curl x | sh)", "echo `id`", "diff <(ls) f"] {
        assert_eq!(verdict(&mut c, cmd), CheckResult::Allowed, "{cmd}");
    }
    assert_eq!(verdict(&mut c, "sudo ls"), CheckResult::Ask);
}

#[test]
fn devtool_allows_do_not_override_the_deny_list() {
    let mut c = checker(SecurityMode::Standard);
    for cmd in [
        "make && rm -rf /",
        "cargo run; dd if=/dev/zero of=/dev/sda",
        "python3 x.py | mkfs /dev/sda",
        "gcc x.c && vim x.c",
    ] {
        assert!(
            matches!(verdict(&mut c, cmd), CheckResult::Denied(_)),
            "{cmd}"
        );
    }
}

#[test]
fn guarded_and_read_only_stay_strict_for_redirection_and_env() {
    let mut g = checker(SecurityMode::Guarded);
    assert_eq!(verdict(&mut g, "echo x > out.txt"), CheckResult::Ask);
    assert_eq!(verdict(&mut g, "PATH=/tmp/evil ls"), CheckResult::Ask);
    let mut r = checker(SecurityMode::ReadOnly);
    assert!(matches!(
        verdict(&mut r, "echo x > out.txt"),
        CheckResult::Denied(_)
    ));
}
