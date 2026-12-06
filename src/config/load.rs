use std::collections::HashMap;
use std::path::{Path, PathBuf};

use compact_str::CompactString;

use std::io;

use crate::config::{
    Config, EditSystem, QuickModelConfig, StatusLineConfig, StatusLineLine, StatusLineSegment,
};
#[cfg(feature = "mcp")]
use crate::extras::mcp::config::McpServerConfig;
use crate::session::storage;

/// Permission bits for the config file: it can hold API keys, so it is
/// readable by its owner only.
pub const CONFIG_FILE_MODE: u32 = 0o600;

/// Write `content` to `path` atomically (unique temp file + fsync + rename),
/// with mode 0600 on Unix. Replacing the file also tightens an existing
/// config that was created world-readable by older versions.
fn atomic_config_write(path: &Path, content: &str) -> io::Result<()> {
    crate::fs::atomic_write_sync(path, content, Some(CONFIG_FILE_MODE))
}

/// Candidate config filenames, in priority order within each search dir.
///
/// * `config.toml` — preferred format, especially for permission rules.
/// * `config.yaml` / `config.yml` — the documented non-TOML format.
/// * `config.json` — legacy fallback. YAML is a strict superset of JSON, so
///   existing JSON configs parse transparently through the YAML reader. This
///   entry exists purely so upgrades do not silently drop a user's config.
const CONFIG_CANDIDATES: [&str; 4] = ["config.toml", "config.yaml", "config.yml", "config.json"];

/// Pick the first existing candidate in `dir`, falling back to the preferred
/// `config.toml` path when none exist (so a fresh install seeds a TOML file).
pub(crate) fn pick_existing(dir: &Path) -> PathBuf {
    for name in CONFIG_CANDIDATES {
        let p = dir.join(name);
        if p.exists() {
            return p;
        }
    }
    dir.join(CONFIG_CANDIDATES[0])
}

fn resolve_config_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("ZS_CONFIG_DIR") {
        return pick_existing(&PathBuf::from(dir));
    }

    if let Some(config_dir) = dirs::config_dir() {
        let dir = config_dir.join("zerostack");
        let picked = pick_existing(&dir);
        if picked.exists() {
            return picked;
        }
    }

    pick_existing(&storage::data_dir())
}

pub fn config_file_path() -> PathBuf {
    resolve_config_path()
}

fn default_quick_models() -> HashMap<String, QuickModelConfig> {
    let mut map = HashMap::new();
    map.insert(
        "deepseek-v4-flash".to_string(),
        QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-flash"),
            input_token_cost: 0.0983,
            output_token_cost: 0.1966,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );
    map.insert(
        "deepseek-v4-pro".to_string(),
        QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-pro"),
            input_token_cost: 0.435,
            output_token_cost: 0.87,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );
    map
}

pub fn quick_models_map(cfg: &Config) -> HashMap<String, QuickModelConfig> {
    cfg.quick_models.clone().unwrap_or_default()
}

/// Borrowed view of `quick_models` without cloning. Returns an empty map when
/// none is configured. Prefer this over `quick_models_map` in hot paths.
pub fn quick_models_map_ref(cfg: &Config) -> &HashMap<String, QuickModelConfig> {
    static EMPTY: std::sync::LazyLock<HashMap<String, QuickModelConfig>> =
        std::sync::LazyLock::new(HashMap::new);
    cfg.quick_models.as_ref().unwrap_or(&EMPTY)
}

pub fn save_quick_model(
    name: &str,
    provider: &str,
    model: &str,
    input_token_cost: f64,
    output_token_cost: f64,
) -> std::io::Result<()> {
    let path = resolve_config_path();
    let mut cfg = read_config_file(&path)?;

    let quick_models = cfg.quick_models.get_or_insert_with(HashMap::new);
    quick_models.insert(
        name.to_string(),
        QuickModelConfig {
            provider: CompactString::new(provider),
            model: CompactString::new(model),
            input_token_cost,
            output_token_cost,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: None,
        },
    );

    write_config_file(&path, &cfg)
}

/// Parse the config file at `path` as-is (no project-local override, no CLI
/// flags, no injected MCP defaults). A missing file reads as the default.
fn read_config_file(path: &Path) -> io::Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let content = std::fs::read_to_string(path)?;
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => toml::from_str(&content).map_err(io::Error::other),
        // YAML is a superset of JSON, so this also accepts legacy
        // `config.json` files transparently.
        _ => serde_yaml_ng::from_str::<Config>(&content).map_err(io::Error::other),
    }
}

/// Serialize `cfg` in the format implied by `path`'s extension and write it
/// atomically with owner-only permissions.
fn write_config_file(path: &Path, cfg: &Config) -> io::Result<()> {
    let content = match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => toml::to_string(cfg).map_err(io::Error::other)?,
        _ => serde_yaml_ng::to_string(cfg).map_err(io::Error::other)?,
    };
    atomic_config_write(path, &content)
}

fn rich_default_config() -> Config {
    Config {
        quick_models: Some(default_quick_models()),
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek-v4-pro")),
        max_tokens: Some(16384),
        compact_enabled: Some(false),
        max_text_file_size: Some(1_048_576),
        edit_system: Some(EditSystem::Similarity),
        default_permission_mode: Some("standard".to_string()),
        default_prompt: Some(CompactString::new("code")),
        show_tool_details: None,
        chain: Some(crate::config::types::ChainConfig::default()),
        #[cfg(feature = "subagents")]
        subagent_max_read_lines: Some(2000),
        #[cfg(feature = "subagents")]
        subagent_max_grep_results: Some(200),
        #[cfg(feature = "subagents")]
        subagent_max_find_results: Some(200),
        #[cfg(feature = "advisor")]
        advisor: Some(crate::config::types::AdvisorConfig::default()),
        statusline: Some(StatusLineConfig {
            lines: vec![StatusLineLine {
                segments: vec![
                    StatusLineSegment {
                        item: "cwd".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("  ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "git_branch".into(),
                        color: Some("grey".into()),
                        left: Some("(".into()),
                        right: Some(")".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" | ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "model".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("  |  ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "context_used".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("/".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "context_max".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "context_percentage".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some("  \u{21d1}".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "tokens_input".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" \u{21d3}".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "tokens_output".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "flex_separator".into(),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "loop".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "mode".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "cost".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "btw".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "separator".into(),
                        text: Some(" ".into()),
                        ..Default::default()
                    },
                    StatusLineSegment {
                        item: "prompt".into(),
                        color: Some("grey".into()),
                        ..Default::default()
                    },
                ],
            }],
        }),
        ..Default::default()
    }
}

pub fn load() -> (Config, bool) {
    let path = resolve_config_path();
    let is_first_startup = !path.exists();
    #[allow(unused_mut)]
    let mut cfg: Config = if is_first_startup {
        tracing::info!(
            "first startup, writing default config to {}",
            path.display()
        );
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let default = rich_default_config();
        if path.extension().and_then(|e| e.to_str()) == Some("toml")
            && let Ok(content) = toml::to_string(&default)
        {
            atomic_config_write(&path, &content).ok();
        }
        default
    } else {
        let content = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            eprintln!(
                "error: failed to read config file ({}): {}\n\
                 Fix the file or remove it to use defaults.",
                path.display(),
                e,
            );
            std::process::exit(1);
        });
        let is_toml = path.extension().and_then(|e| e.to_str()) == Some("toml");
        let cfg: Config = if is_toml {
            toml::from_str(&content).unwrap_or_else(|e| {
                eprintln!(
                    "error: {} is not a valid config: {}\n\
                      Fix the file or remove it to use defaults.",
                    path.display(),
                    e,
                );
                std::process::exit(1);
            })
        } else {
            serde_yaml_ng::from_str(&content).unwrap_or_else(|e| {
                eprintln!(
                    "error: {} is not a valid config: {}\n\
                      Fix the file or remove it to use defaults.",
                    path.display(),
                    e,
                );
                std::process::exit(1);
            })
        };
        // Best-effort second pass to flag unknown top-level keys (the main
        // parse silently drops them).
        let file_value = if is_toml {
            toml::from_str::<toml::Value>(&content)
                .ok()
                .and_then(|v| serde_json::to_value(&v).ok())
        } else {
            serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&content)
                .ok()
                .and_then(|v| serde_json::to_value(&v).ok())
        };
        if let Some(value) = &file_value {
            warn_unknown_keys(&path.display().to_string(), value, &cfg);
        }
        cfg
    };

    tracing::debug!(
        "config loaded from {}: {} quick_models, {} custom_providers",
        path.display(),
        cfg.quick_models.as_ref().map(|m| m.len()).unwrap_or(0),
        cfg.custom_providers.as_ref().map(|m| m.len()).unwrap_or(0),
    );

    apply_local_override(&mut cfg);

    #[cfg(feature = "mcp")]
    inject_mcp_defaults(&mut cfg);

    (cfg, is_first_startup)
}

/// Project-local config override, resolved relative to the CWD at startup.
pub const LOCAL_CONFIG_PATH: &str = ".zerostack/config.toml";

/// Merge `.zerostack/config.toml` over the global config when it exists.
/// The local file is trusted exactly like the global one — it can set any
/// key, including `yolo` or permission rules — so a startup note is printed
/// whenever an override is applied.
fn apply_local_override(cfg: &mut Config) {
    let path = std::path::Path::new(LOCAL_CONFIG_PATH);
    if !path.exists() {
        return;
    }
    let content = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!(
            "error: failed to read project config ({}): {}",
            path.display(),
            e,
        );
        std::process::exit(1);
    });
    let file_value = toml::from_str::<toml::Value>(&content)
        .ok()
        .and_then(|v| serde_json::to_value(&v).ok());
    match merge_config_override(cfg, &content) {
        Ok(merged) => {
            tracing::info!(
                "applied project-local config override from {}",
                path.display()
            );
            eprintln!(
                "note: applied project-local config override from {}",
                path.display()
            );
            if let Some(value) = &file_value {
                warn_unknown_keys(LOCAL_CONFIG_PATH, value, &merged);
            }
            *cfg = merged;
        }
        Err(e) => {
            eprintln!(
                "error: {} is not a valid config: {}\n\
                 Fix the file or remove it to use defaults.",
                path.display(),
                e,
            );
            std::process::exit(1);
        }
    }
}

/// Merge a project-local TOML config fragment over `base`: keys present in
/// `local_toml` win, tables (`quick_models`, `mcp_servers`, ...) merge per
/// key, scalars and arrays replace, and absent keys keep the base value.
pub fn merge_config_override(base: &Config, local_toml: &str) -> Result<Config, String> {
    let local: toml::Value = toml::from_str(local_toml).map_err(|e| e.to_string())?;
    let local_json = serde_json::to_value(&local).map_err(|e| e.to_string())?;
    // `Config` skips `None` fields when serializing, so the base JSON holds
    // exactly the keys that are set and the local JSON exactly the keys the
    // project file sets.
    let mut base_json = serde_json::to_value(base).map_err(|e| e.to_string())?;
    deep_merge_json(&mut base_json, local_json);
    serde_json::from_value(base_json).map_err(|e| e.to_string())
}

/// Deep-merge `over` into `base`: objects merge recursively per key, any
/// other value replaces.
fn deep_merge_json(base: &mut serde_json::Value, over: serde_json::Value) {
    match (base, over) {
        (serde_json::Value::Object(b), serde_json::Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(existing) => deep_merge_json(existing, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

/// Top-level keys in a parsed config file that do not map to a known
/// `Config` field — typos, or keys gated behind a cargo feature that is not
/// compiled in. The known set comes from serializing `cfg` back to JSON, so
/// it tracks field renames and needs no manual list.
pub fn unknown_keys(file: &serde_json::Value, cfg: &Config) -> Vec<String> {
    let Ok(known) = serde_json::to_value(cfg) else {
        return Vec::new();
    };
    let (Some(file_obj), Some(known_obj)) = (file.as_object(), known.as_object()) else {
        return Vec::new();
    };
    file_obj
        .keys()
        .filter(|k| !known_obj.contains_key(*k))
        .cloned()
        .collect()
}

fn warn_unknown_keys(source: &str, file: &serde_json::Value, cfg: &Config) {
    for key in unknown_keys(file, cfg) {
        eprintln!(
            "warning: {}: unknown config key '{}' (typo, or requires a cargo feature not compiled in)",
            source, key
        );
    }
}

#[cfg(feature = "mcp")]
pub fn inject_mcp_defaults(cfg: &mut Config) {
    let mut servers = cfg.mcp_servers.take().unwrap_or_default();

    if cfg.resolve_enable_exa_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("EXA_API_KEY") {
            headers.insert("x-api-key".to_string(), key);
        }
        servers
            .entry("Exa Web Search".to_string())
            .or_insert(McpServerConfig::Url {
                url: "https://mcp.exa.ai/mcp".to_string(),
                headers,
                oauth: None,
                connect_timeout_secs: None,
                tool_timeout_secs: None,
                connect_retries: None,
            });
    } else {
        servers.remove("Exa Web Search");
    }

    if cfg.resolve_enable_context7_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("CONTEXT7_API_KEY") {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        servers
            .entry("Context7".to_string())
            .or_insert(McpServerConfig::Url {
                url: "https://mcp.context7.com/mcp".to_string(),
                headers,
                oauth: None,
                connect_timeout_secs: None,
                tool_timeout_secs: None,
                connect_retries: None,
            });
    } else {
        servers.remove("Context7");
    }

    if cfg.resolve_enable_grepapp_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("GREP_APP_API_KEY") {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        servers
            .entry("Grep.app".to_string())
            .or_insert(McpServerConfig::Url {
                url: "https://mcp.grep.app".to_string(),
                headers,
                oauth: None,
                connect_timeout_secs: None,
                tool_timeout_secs: None,
                connect_retries: None,
            });
    } else {
        servers.remove("Grep.app");
    }

    cfg.mcp_servers = Some(servers);
}

/// Drop the built-in MCP servers that `inject_mcp_defaults` adds at load
/// time: they are derived from the `enable-*-mcp` flags and never stored.
#[cfg_attr(not(feature = "mcp"), allow(unused_variables))]
fn strip_injected_mcp_defaults(cfg: &mut Config) {
    #[cfg(feature = "mcp")]
    if let Some(ref mut servers) = cfg.mcp_servers {
        servers.remove("Exa Web Search");
        servers.remove("Context7");
        servers.remove("Grep.app");
    }
}

/// Write `cfg` to the global config file, replacing it entirely.
///
/// Callers holding a config produced by [`load`] (which merges the
/// project-local override) or modified by CLI flags should use
/// [`save_config_changes`] instead, so those values do not leak into the
/// global file.
#[cfg(test)]
pub fn save_config(cfg: &Config) -> io::Result<()> {
    let mut cfg = cfg.clone();
    strip_injected_mcp_defaults(&mut cfg);
    let path = resolve_config_path();
    write_config_file(&path, &cfg)?;
    tracing::debug!("config saved to {}", path.display());
    Ok(())
}

/// Persist only what changed between `before` and `after` to the global
/// config file.
///
/// `before`/`after` are the effective config (global file + project-local
/// `.zerostack/config.toml` + `--mcp` CLI servers + injected MCP defaults)
/// before and after an interactive edit such as `--setup` or the first-startup
/// MCP prompt. The global file is re-read from disk and only the keys whose
/// value differs between the two are applied to it, recursing into tables
/// (`custom_providers`, `quick_models`, `mcp_servers`, ...) so an edit to one
/// entry does not copy the other, locally-sourced entries. Keys removed in
/// `after` are removed from the file. Everything else in the global file is
/// left exactly as it was.
pub fn save_config_changes(before: &Config, after: &Config) -> io::Result<()> {
    let path = resolve_config_path();
    let global = read_config_file(&path)?;
    let merged = apply_config_changes(&global, before, after)?;
    write_config_file(&path, &merged)?;
    tracing::debug!("config changes saved to {}", path.display());
    Ok(())
}

/// Pure core of [`save_config_changes`]: apply the `before` -> `after` delta
/// to `global` and return the result (with injected MCP defaults stripped).
pub fn apply_config_changes(
    global: &Config,
    before: &Config,
    after: &Config,
) -> io::Result<Config> {
    let to_json = |c: &Config| serde_json::to_value(c).map_err(io::Error::other);
    let mut global_json = to_json(global)?;
    apply_json_delta(&mut global_json, &to_json(before)?, &to_json(after)?);
    let mut merged: Config = serde_json::from_value(global_json).map_err(io::Error::other)?;
    strip_injected_mcp_defaults(&mut merged);
    Ok(merged)
}

/// Apply the difference between `before` and `after` onto `target`.
///
/// Objects are compared key by key; any other value that differs replaces the
/// target's value wholesale, and keys removed in `after` are removed. The
/// recursion goes into a nested object when `target` already holds an object
/// there, and also (creating it) for the top-level tables, so a new entry in
/// e.g. `custom_providers` is written without the entries that only exist in
/// the project-local file. Deeper than that, an entry missing from `target` is
/// copied whole, so it is always complete.
fn apply_json_delta(
    target: &mut serde_json::Value,
    before: &serde_json::Value,
    after: &serde_json::Value,
) {
    apply_json_delta_at(target, before, after, 0);
}

fn apply_json_delta_at(
    target: &mut serde_json::Value,
    before: &serde_json::Value,
    after: &serde_json::Value,
    depth: usize,
) {
    use serde_json::Value;
    if before == after {
        return;
    }
    let (Value::Object(b), Value::Object(a)) = (before, after) else {
        *target = after.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Default::default());
    }
    let Value::Object(t) = target else {
        return;
    };
    for (k, av) in a {
        let bv = b.get(k);
        if bv == Some(av) {
            continue;
        }
        let recurse = match (bv, t.get(k)) {
            (Some(Value::Object(_)), Some(Value::Object(_))) => av.is_object(),
            (Some(Value::Object(_)), None) => av.is_object() && depth == 0,
            _ => false,
        };
        if recurse {
            let slot = t
                .entry(k.clone())
                .or_insert_with(|| Value::Object(Default::default()));
            apply_json_delta_at(slot, bv.unwrap_or(&Value::Null), av, depth + 1);
        } else {
            t.insert(k.clone(), av.clone());
        }
    }
    for k in b.keys() {
        if !a.contains_key(k) {
            t.remove(k);
        }
    }
}
