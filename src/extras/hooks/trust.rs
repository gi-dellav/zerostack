use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::dispatcher::HookDispatcher;
use super::settings::{HookGroup, HookHandler, HooksConfig, parse_hooks_config};

/// Version tag mixed into every trust hash. Bump it whenever the hashed
/// fields change so stale entries can never collide with new ones.
const TRUST_HASH_VERSION: &str = "zerostack-hook-trust-v2";

/// Feeds one length-prefixed field into the hasher, so field boundaries are
/// unambiguous (`("ab", "c")` and `("a", "bc")` hash differently).
fn hash_field(hasher: &mut Sha256, tag: &str, bytes: &[u8]) {
    hasher.update(tag.as_bytes());
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Every argv word of the handler that could name a script: the command
/// (split with shell rules when it runs through `sh -c`) and each arg.
fn handler_words(handler: &HookHandler) -> Vec<String> {
    let mut words = Vec::new();
    if let Some(cmd) = handler.command.as_deref() {
        if handler.args.is_some() {
            words.push(cmd.to_string());
        } else {
            match shell_words::split(cmd) {
                Ok(split) => words.extend(split),
                Err(_) => words.extend(cmd.split_whitespace().map(str::to_string)),
            }
        }
    }
    if let Some(args) = &handler.args {
        words.extend(args.iter().cloned());
    }
    words
}

/// Files inside `project_root` referenced by the handler's argv (for example
/// `./hooks/guard.sh`, `hooks/guard.py` or
/// `$ZEROSTACK_PROJECT_DIR/hooks/guard.sh`), canonicalized, sorted and
/// deduplicated. Their content is part of the trust hash, so editing a
/// trusted script requires re-confirmation.
pub(crate) fn referenced_project_files(project_root: &Path, handler: &HookHandler) -> Vec<PathBuf> {
    let Ok(root) = project_root.canonicalize() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = handler_words(handler)
        .iter()
        .filter_map(|word| {
            let word = word
                .strip_prefix("$ZEROSTACK_PROJECT_DIR/")
                .or_else(|| word.strip_prefix("${ZEROSTACK_PROJECT_DIR}/"))
                .unwrap_or(word);
            // `--flag=path` style arguments.
            let word = word.rsplit_once('=').map_or(word, |(_, v)| v);
            if word.is_empty() {
                return None;
            }
            let expanded = crate::fs::expand_tilde(word);
            let candidate = root.join(expanded);
            let canonical = candidate.canonicalize().ok()?;
            (canonical.starts_with(&root) && canonical.is_file()).then_some(canonical)
        })
        .collect();
    files.sort();
    files.dedup();
    files
}

/// Human-readable description of a project hook binding for the trust
/// prompt: event, matcher, the exact argv that will be executed and any
/// condition, so the user sees everything the trust decision covers.
pub(crate) fn describe_hook_binding(
    event: &str,
    matcher: Option<&str>,
    handler: &HookHandler,
) -> String {
    let command = handler.command.as_deref().unwrap_or("<no command>");
    let argv = match &handler.args {
        Some(args) => {
            let mut argv = vec![command.to_string()];
            argv.extend(args.iter().cloned());
            shell_words::join(argv)
        }
        None => {
            let (shell, flag) = if cfg!(windows) {
                ("powershell", "-Command")
            } else {
                ("sh", "-c")
            };
            shell_words::join([shell, flag, command])
        }
    };
    let mut desc = format!(
        "event {event}, matcher {:?}, runs: {argv}",
        matcher.unwrap_or("*")
    );
    if let Some(cond) = &handler.condition {
        desc.push_str(&format!(", if: {cond}"));
    }
    if handler.is_async {
        desc.push_str(", async");
    }
    desc
}

/// Deterministic SHA-256 hash of a project hook binding: project root +
/// event + matcher + every handler field (command, args, timeout, async,
/// condition, once) + the content of every project file the argv references.
/// Any change to the binding or to a referenced script, or trusting the same
/// binding from a different project root, changes the hash, so trust never
/// crosses project boundaries and an edited script is re-confirmed. Hook
/// subprocesses inherit zerostack's CWD, so without the root a binding
/// trusted in one project would silently execute a same-named script in any
/// other project. SHA-256 (unlike `DefaultHasher`) is stable across Rust
/// releases, so trust survives toolchain upgrades.
pub(crate) fn hash_hook_binding(
    project_root: &Path,
    event: &str,
    matcher: Option<&str>,
    handler: &HookHandler,
) -> String {
    let mut h = Sha256::new();
    hash_field(&mut h, "version", TRUST_HASH_VERSION.as_bytes());
    hash_field(&mut h, "root", project_root.to_string_lossy().as_bytes());
    hash_field(&mut h, "event", event.as_bytes());
    match matcher {
        Some(m) => hash_field(&mut h, "matcher", m.as_bytes()),
        None => hash_field(&mut h, "no-matcher", b""),
    }
    hash_field(&mut h, "kind", handler.kind.as_bytes());
    match handler.command.as_deref() {
        Some(c) => hash_field(&mut h, "command", c.as_bytes()),
        None => hash_field(&mut h, "no-command", b""),
    }
    match &handler.args {
        Some(args) => {
            hash_field(&mut h, "args", &(args.len() as u64).to_le_bytes());
            for arg in args {
                hash_field(&mut h, "arg", arg.as_bytes());
            }
        }
        None => hash_field(&mut h, "no-args", b""),
    }
    match handler.timeout {
        Some(t) => hash_field(&mut h, "timeout", &t.to_le_bytes()),
        None => hash_field(&mut h, "no-timeout", b""),
    }
    hash_field(&mut h, "async", &[handler.is_async as u8]);
    match handler.condition.as_deref() {
        Some(c) => hash_field(&mut h, "if", c.as_bytes()),
        None => hash_field(&mut h, "no-if", b""),
    }
    hash_field(&mut h, "once", &[handler.once as u8]);
    for file in referenced_project_files(project_root, handler) {
        hash_field(&mut h, "file", file.to_string_lossy().as_bytes());
        match std::fs::read(&file) {
            Ok(content) => hash_field(&mut h, "content", &content),
            Err(_) => hash_field(&mut h, "unreadable", b""),
        }
    }
    h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

fn default_trust_store_path() -> PathBuf {
    crate::session::storage::data_dir().join("trusted-hooks.json")
}

pub(crate) fn load_trust_store(path: &Path) -> HashSet<String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return HashSet::new();
    };
    serde_json::from_str::<HashSet<String>>(&content).unwrap_or_default()
}

pub(crate) fn save_trust_store(path: &Path, trusted: &HashSet<String>) {
    let Ok(json) = serde_json::to_string_pretty(trusted) else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("hooks: failed to create trust store directory: {e}");
        return;
    }
    if let Err(e) = std::fs::write(path, json) {
        tracing::warn!("hooks: failed to save trust store (trust decisions won't persist): {e}");
    }
}

fn global_settings_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("zerostack")
        .join("settings.json")
}

fn project_settings_path() -> PathBuf {
    PathBuf::from(".zerostack").join("settings.json")
}

#[cfg(target_os = "linux")]
fn managed_settings_path() -> PathBuf {
    PathBuf::from("/etc/zerostack/managed-settings.json")
}

#[cfg(target_os = "macos")]
fn managed_settings_path() -> PathBuf {
    PathBuf::from("/Library/Application Support/zerostack/managed-settings.json")
}

#[cfg(target_os = "windows")]
fn managed_settings_path() -> PathBuf {
    PathBuf::from(r"C:\ProgramData\zerostack\managed-settings.json")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn managed_settings_path() -> PathBuf {
    PathBuf::from("/etc/zerostack/managed-settings.json")
}

/// Prompts the user to confirm an untrusted project hook via stdin, matching
/// the plain y/N startup-prompt style used elsewhere (see `main.rs`).
pub(crate) fn confirm_untrusted_hook(description: &str) -> bool {
    let mut input = String::new();
    eprint!("Trust project hook: {description}? [y/N] ");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    if std::io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_lowercase().as_str(), "y" | "yes")
}

// Async variant that runs `stdin.read_line` on the blocking pool so it does
// not stall the tokio async worker.
/*pub(crate) async fn confirm_untrusted_hook_async(description: String) -> bool {
    tokio::task::spawn_blocking(move || confirm_untrusted_hook(&description))
        .await
        .unwrap_or(false)
}*/

struct SourceConfig {
    hooks: HooksConfig,
    disable_all_hooks: bool,
}

fn load_settings_file(path: &Path) -> SourceConfig {
    let empty = SourceConfig {
        hooks: HashMap::new(),
        disable_all_hooks: false,
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return empty;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
        tracing::warn!("hooks: {}: invalid JSON, ignoring", path.display());
        return empty;
    };
    let hooks = value
        .get("hooks")
        .map(|h| {
            parse_hooks_config(h).unwrap_or_else(|e| {
                tracing::warn!("hooks: {}: {e}", path.display());
                HashMap::new()
            })
        })
        .unwrap_or_default();
    let disable_all_hooks = value
        .get("disableAllHooks")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    SourceConfig {
        hooks,
        disable_all_hooks,
    }
}

fn merge_into(target: &mut HooksConfig, source: HooksConfig) {
    for (event, groups) in source {
        target.entry(event).or_default().extend(groups);
    }
}

/// Filters project-sourced hooks by trust: already-trusted bindings pass
/// through, headless contexts skip unconfirmed bindings with a warning, and
/// interactive contexts consult `confirm`, persisting an acceptance.
fn filter_trusted_project_hooks(
    hooks: HooksConfig,
    project_root: &Path,
    trust_store_path: &Path,
    headless: bool,
    confirm: &dyn Fn(&str) -> bool,
) -> HooksConfig {
    let mut trusted_hashes = load_trust_store(trust_store_path);
    let mut result: HooksConfig = HashMap::new();
    for (event, groups) in hooks {
        let mut kept_groups = Vec::with_capacity(groups.len());
        for group in groups {
            let mut kept_handlers = Vec::with_capacity(group.hooks.len());
            for handler in group.hooks {
                let hash =
                    hash_hook_binding(project_root, &event, group.matcher.as_deref(), &handler);
                if trusted_hashes.contains(&hash) {
                    kept_handlers.push(handler);
                } else if headless {
                    tracing::warn!(
                        "hooks: skipping unconfirmed project hook for event {event:?} \
                         (headless; run interactively once to confirm)"
                    );
                } else if confirm(&describe_hook_binding(
                    &event,
                    group.matcher.as_deref(),
                    &handler,
                )) {
                    trusted_hashes.insert(hash);
                    kept_handlers.push(handler);
                } else {
                    tracing::warn!("hooks: user declined project hook for event {event:?}");
                }
            }
            if !kept_handlers.is_empty() {
                kept_groups.push(HookGroup {
                    matcher: group.matcher,
                    hooks: kept_handlers,
                });
            }
        }
        if !kept_groups.is_empty() {
            result.insert(event, kept_groups);
        }
    }
    save_trust_store(trust_store_path, &trusted_hashes);
    result
}

/// Loads global/project/managed settings, applies `disableAllHooks`/
/// `--no-hooks` (never affecting managed hooks) and project-hook trust
/// filtering, and builds the resulting dispatcher. Explicit paths and a
/// confirmation callback make this fully unit-testable without a TUI.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_dispatcher_from_paths(
    global_path: &Path,
    project_path: &Path,
    managed_path: &Path,
    project_root: &Path,
    no_hooks_flag: bool,
    headless: bool,
    trust_store_path: &Path,
    confirm: &dyn Fn(&str) -> bool,
) -> HookDispatcher {
    let global = load_settings_file(global_path);
    let project = load_settings_file(project_path);
    let managed = load_settings_file(managed_path);

    let disable_non_managed =
        no_hooks_flag || global.disable_all_hooks || project.disable_all_hooks;

    let mut merged: HooksConfig = HashMap::new();

    if !disable_non_managed {
        merge_into(&mut merged, global.hooks);
        let filtered_project = filter_trusted_project_hooks(
            project.hooks,
            project_root,
            trust_store_path,
            headless,
            confirm,
        );
        merge_into(&mut merged, filtered_project);
    }

    merge_into(&mut merged, managed.hooks);

    HookDispatcher::from_config(&merged).unwrap_or_else(|e| {
        tracing::warn!("hooks: invalid merged config, disabling hooks: {e}");
        HookDispatcher::from_config(&HashMap::new()).expect("empty config is always valid")
    })
}

/// Best-effort current project root for trust hashing: the canonicalized
/// current directory, falling back to the non-canonical current directory,
/// then to `.` if even that is unavailable. Never panics.
fn current_project_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    cwd.canonicalize().unwrap_or(cwd)
}

/// Top-level entry point: builds the process dispatcher from the real
/// global/project/managed settings locations, the real trust store, and the
/// current directory as the project root for trust hashing.
pub(crate) fn load_dispatcher(no_hooks_flag: bool, headless: bool) -> HookDispatcher {
    build_dispatcher_from_paths(
        &global_settings_path(),
        &project_settings_path(),
        &managed_settings_path(),
        &current_project_root(),
        no_hooks_flag,
        headless,
        &default_trust_store_path(),
        &confirm_untrusted_hook,
    )
}

/// Async entry point that runs the blocking file I/O and stdin prompts on the
/// blocking pool, so callers inside `#[tokio::main]` do not stall the async worker.
pub(crate) async fn load_dispatcher_async(no_hooks_flag: bool, headless: bool) -> HookDispatcher {
    // Run the entire sync load on the blocking pool. The stdin prompts inside
    // `filter_trusted_project_hooks` will block the blocking thread, not the async worker.
    let no_hooks = no_hooks_flag;
    tokio::task::spawn_blocking(move || load_dispatcher(no_hooks, headless))
        .await
        .unwrap_or_else(|_| HookDispatcher::from_config(&HashMap::new()).expect("empty"))
}
