use crate::config::Config;
use crate::config::types::CustomProviderConfig;
use compact_str::CompactString;
use std::collections::HashMap;

fn custom_provider(provider_type: &str) -> CustomProviderConfig {
    CustomProviderConfig {
        provider_type: CompactString::new(provider_type),
        base_url: "https://gateway.example.com".to_string(),
        api_key_env: None,
        danger_accept_invalid_certs: None,
        api_style: None,
        headers: HashMap::new(),
        timeout_secs: None,
        model: None,
    }
}

#[test]
fn is_anthropic_native_builtin_providers() {
    let cfg = Config::default();
    assert!(cfg.is_anthropic_native("anthropic", "claude-sonnet-4-6"));
    assert!(cfg.is_anthropic_native("Anthropic", "claude-sonnet-4-6")); // case-insensitive
    for p in [
        "openai",
        "gemini",
        "google",
        "openrouter",
        "ollama",
        "opencode-zen",
        "opencode-go",
    ] {
        assert!(
            !cfg.is_anthropic_native(p, "kimi-k2.6"),
            "{p} is not anthropic-native for chat models"
        );
    }
}

#[test]
fn is_anthropic_native_follows_opencode_transport() {
    // One provider id, three transports: only messages-route models count.
    let cfg = Config::default();
    assert!(cfg.is_anthropic_native("opencode-zen", "claude-opus-4-6"));
    assert!(cfg.is_anthropic_native("opencode-go", "minimax-m2.7"));
    assert!(!cfg.is_anthropic_native("opencode-zen", "gpt-5.5"));
    assert!(!cfg.is_anthropic_native("opencode-go", "kimi-k2.6"));
    assert!(!cfg.is_anthropic_native("opencode-zen", "no-such-model"));
}

#[test]
fn is_anthropic_native_resolves_custom_provider_type() {
    // A custom gateway named anything but routing through the Anthropic-native
    // protocol must be treated as anthropic-native (so cache fields are added),
    // while an OpenAI-style gateway must not.
    let mut providers = HashMap::new();
    providers.insert("my-claude-proxy".to_string(), custom_provider("anthropic"));
    providers.insert("my-oai-gateway".to_string(), custom_provider("openai"));
    let cfg = Config {
        custom_providers: Some(providers),
        ..Config::default()
    };
    assert!(cfg.is_anthropic_native("my-claude-proxy", "claude-sonnet-4-6"));
    assert!(!cfg.is_anthropic_native("my-oai-gateway", "gpt-4o"));
    // Unknown name with no custom entry falls back to the literal kind.
    assert!(!cfg.is_anthropic_native("totally-unknown", "whatever"));
}

#[test]
fn mid_turn_threshold_unset_by_default() {
    let cfg = Config::default();
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), None);
}

#[test]
fn mid_turn_threshold_valid_value_passes_through() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(0.80),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(0.80));
}

#[test]
fn mid_turn_threshold_upper_bound_inclusive() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(1.0),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(1.0));
}

#[test]
fn mid_turn_threshold_out_of_range_treated_as_unset() {
    // Zero would compact constantly; negatives and >1 are nonsense. All map to
    // "unset" so a misconfigured value silently disables the feature rather
    // than wedging the agent.
    for bad in [0.0, -0.1, 1.5, 2.0] {
        let cfg = Config {
            mid_turn_compact_threshold: Some(bad),
            ..Config::default()
        };
        assert_eq!(
            cfg.resolve_mid_turn_compact_threshold(),
            None,
            "threshold {bad} should be treated as unset"
        );
    }
}

#[test]
fn compact_enabled_default_false() {
    assert!(!Config::default().resolve_compact_enabled());
}

#[test]
fn deny_repeated_reads_defaults_off() {
    assert!(!Config::default().resolve_deny_repeated_reads());
}

#[test]
fn deny_repeated_reads_reads_config_value() {
    let cfg = Config {
        deny_repeated_reads: Some(true),
        ..Config::default()
    };
    assert!(cfg.resolve_deny_repeated_reads());

    let cfg = Config {
        deny_repeated_reads: Some(false),
        ..Config::default()
    };
    assert!(!cfg.resolve_deny_repeated_reads());
}

#[test]
fn show_reasoning_defaults_off() {
    assert!(!Config::default().resolve_show_reasoning());
}

#[test]
fn show_reasoning_can_be_disabled() {
    let cfg = Config {
        show_reasoning: Some(false),
        ..Config::default()
    };
    assert!(!cfg.resolve_show_reasoning());
}

#[test]
fn context_exhausted_report_math() {
    // window 20000, threshold 0.80 -> ceiling 16000.
    // prompt 18000 -> 90% of window, overflow 18000 - 16000 = 2000.
    let lines = crate::ui::context_exhausted_report(18_000, 0.80, 20_000, 8_192, 6_000);
    let joined = lines.join("\n");
    assert!(
        joined.contains("context window .............. 20000 tokens"),
        "{joined}"
    );
    assert!(joined.contains("16000 tokens  (80% of window)"), "{joined}");
    assert!(joined.contains("18000 tokens  (90% of window)"), "{joined}");
    assert!(
        joined.contains("overflow above ceiling ...... 2000 tokens"),
        "{joined}"
    );
    assert!(
        joined.contains("reserved for response ....... 8192 tokens"),
        "{joined}"
    );
    assert!(
        joined.contains("kept-recent budget .......... 6000 tokens"),
        "{joined}"
    );
    // Guidance references the actual pressure and the floor the KV cache must hold.
    assert!(
        joined.contains("raise mid_turn_compact_threshold above 90%"),
        "{joined}"
    );
    assert!(joined.contains("hold 18000+ tokens"), "{joined}");
}

#[test]
fn catalog_context_window_reads_known_model() {
    // The default model must resolve to a context window from the baked
    // catalog. The exact value tracks models.dev and is not pinned here, so
    // scheduled catalog refreshes don't turn this test red.
    assert!(Config::catalog_context_window("openrouter", "deepseek/deepseek-v4-pro").is_some());
}

#[test]
fn catalog_context_window_none_for_unknown() {
    assert!(Config::catalog_context_window("openrouter", "no/such-model").is_none());
    // Providers without a baked catalog (custom gateways, ollama) return None.
    assert!(Config::catalog_context_window("ollama", "llama3.1").is_none());
}

#[test]
fn resolve_context_window_prefers_config_pin_over_catalog() {
    let cfg: Config = serde_json::from_str(r#"{ "context_window": 128000 }"#).unwrap();
    let qm = std::collections::HashMap::new();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro", &qm),
        128_000
    );
    // Without a pin, the catalog value wins.
    let cfg = Config::default();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro", &qm),
        Config::catalog_context_window("openrouter", "deepseek/deepseek-v4-pro").unwrap()
    );
}

#[test]
fn resolve_context_window_from_quick_model() {
    let mut qm = std::collections::HashMap::new();
    qm.insert(
        "test".to_string(),
        crate::config::types::QuickModelConfig {
            provider: compact_str::CompactString::new("openrouter"),
            model: compact_str::CompactString::new("deepseek/deepseek-chat"),
            input_token_cost: 0.0,
            output_token_cost: 0.0,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            context_window: Some(64_000),
        },
    );
    let cfg = Config::default();
    // Quick model's 64k wins over the catalog value for deepseek-chat.
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-chat", &qm),
        64_000
    );
    // Global config pin still wins over quick model.
    let cfg: Config = serde_json::from_str(r#"{ "context_window": 32000 }"#).unwrap();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-chat", &qm),
        32_000
    );
    // Quick model with context_window: None falls through to the catalog value.
    qm.get_mut("test").unwrap().context_window = None;
    let cfg = Config::default();
    let cw = cfg.resolve_context_window("openrouter", "deepseek/deepseek-chat", &qm);
    assert_eq!(
        cw,
        Config::catalog_context_window("openrouter", "deepseek/deepseek-chat").unwrap()
    );
}

// ── YAML config reader (replaces the former JSON reader) ───────────────
//
// The on-disk config may be TOML or YAML. YAML is a strict superset of JSON,
// so legacy `config.json` files parse transparently through the YAML reader.
// These tests pin that contract: YAML parsing, the JSON-superset guarantee,
// round-tripping of `serde_json::Value` fields (extra_body / permission), and
// the filename resolution priority.

#[test]
fn yaml_reader_parses_config() {
    let yaml = r#"provider: openrouter
model: deepseek/deepseek-v4-flash
max_tokens: 16384
temperature: 0.7
context_window: 128000
compact_enabled: true
default_prompt: code
show_tool_details: 3
permission-modes: ["guarded", "standard", "yolo"]
mid_turn_compact_threshold: 0.80
quick_models:
  fast:
    provider: openai
    model: gpt-4o-mini
custom_providers:
  local-vllm:
    provider_type: openai
    base_url: http://localhost:8000/v1
    api_key_env: VLLM_API_KEY
permission:
  '*': ask
  read: allow
  bash:
    'cargo test': allow
    'rm **': deny
"#;
    let cfg: Config = serde_yaml_ng::from_str(yaml).unwrap();
    assert_eq!(cfg.provider.as_deref(), Some("openrouter"));
    assert_eq!(cfg.model.as_deref(), Some("deepseek/deepseek-v4-flash"));
    assert_eq!(cfg.max_tokens, Some(16384));
    assert_eq!(cfg.temperature, Some(0.7));
    assert_eq!(cfg.context_window, Some(128000));
    assert_eq!(cfg.compact_enabled, Some(true));
    assert_eq!(cfg.default_prompt.as_deref(), Some("code"));
    assert_eq!(cfg.mid_turn_compact_threshold, Some(0.80));
    match cfg.show_tool_details {
        Some(crate::config::ShowToolDetails::Lines(3)) => {}
        other => panic!("unexpected show_tool_details: {other:?}"),
    }
    assert_eq!(
        cfg.permission_modes.as_deref(),
        Some(
            &[
                "guarded".to_string(),
                "standard".to_string(),
                "yolo".to_string()
            ][..]
        )
    );
    let qm = cfg.quick_models.expect("quick_models");
    let fast = qm.get("fast").expect("fast model");
    assert_eq!(fast.provider.as_str(), "openai");
    assert_eq!(fast.model.as_str(), "gpt-4o-mini");
    let cps = cfg.custom_providers.expect("custom_providers");
    let vllm = cps.get("local-vllm").expect("local-vllm provider");
    assert_eq!(vllm.base_url, "http://localhost:8000/v1");
    assert_eq!(vllm.api_key_env.as_deref(), Some("VLLM_API_KEY"));
    assert_eq!(
        cfg.permission,
        Some(serde_json::json!({
            "*": "ask",
            "read": "allow",
            "bash": { "cargo test": "allow", "rm **": "deny" }
        }))
    );
}

#[test]
fn yaml_reader_accepts_plain_json_superset() {
    // YAML is a superset of JSON: a plain JSON config must parse through the
    // YAML reader identically to the equivalent YAML.
    let json = r#"{
      "provider": "openrouter",
      "model": "deepseek/deepseek-v4-flash",
      "max_tokens": 16384,
      "compact_enabled": true,
      "quick_models": {
        "fast": { "provider": "openai", "model": "gpt-4o-mini" }
      },
      "permission": { "*": "ask", "read": "allow" }
    }"#;
    let from_json: Config = serde_yaml_ng::from_str(json).unwrap();

    let yaml = r#"provider: openrouter
model: deepseek/deepseek-v4-flash
max_tokens: 16384
compact_enabled: true
quick_models:
  fast:
    provider: openai
    model: gpt-4o-mini
permission:
  '*': ask
  read: allow
"#;
    let from_yaml: Config = serde_yaml_ng::from_str(yaml).unwrap();

    assert_eq!(from_json.provider, from_yaml.provider);
    assert_eq!(from_json.model, from_yaml.model);
    assert_eq!(from_json.max_tokens, from_yaml.max_tokens);
    assert_eq!(from_json.compact_enabled, from_yaml.compact_enabled);
    let jf = from_json
        .quick_models
        .as_ref()
        .and_then(|m| m.get("fast"))
        .expect("json fast model");
    let yf = from_yaml
        .quick_models
        .as_ref()
        .and_then(|m| m.get("fast"))
        .expect("yaml fast model");
    assert_eq!(jf.provider.as_str(), yf.provider.as_str());
    assert_eq!(jf.model.as_str(), yf.model.as_str());
    assert_eq!(from_json.permission, from_yaml.permission);
}

#[test]
fn yaml_round_trips_serde_json_value_fields() {
    // `extra_body` and `permission` are typed as `serde_json::Value`; ensure
    // they survive a YAML serialize/deserialize round trip intact.
    let cfg = Config {
        provider: Some(CompactString::new("openrouter")),
        extra_body: Some(serde_json::json!({ "plugins": { "preset": "quality" } })),
        permission: Some(serde_json::json!({ "*": "ask", "read": "allow" })),
        ..Config::default()
    };
    let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
    let back: Config = serde_yaml_ng::from_str(&yaml).unwrap();
    assert_eq!(back.provider, cfg.provider);
    assert_eq!(back.extra_body, cfg.extra_body);
    assert_eq!(back.permission, cfg.permission);
}

#[test]
fn yaml_round_trips_scalar_and_nested_fields() {
    let cfg = Config {
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek/deepseek-v4-flash")),
        max_tokens: Some(16384),
        context_window: Some(128000),
        compact_enabled: Some(true),
        default_prompt: Some(CompactString::new("code")),
        ..Config::default()
    };
    let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
    // The emitter produces block-style YAML, not JSON flow braces.
    assert!(!yaml.trim_start().starts_with('{'));
    let back: Config = serde_yaml_ng::from_str(&yaml).unwrap();
    assert_eq!(back.provider, cfg.provider);
    assert_eq!(back.model, cfg.model);
    assert_eq!(back.max_tokens, cfg.max_tokens);
    assert_eq!(back.context_window, cfg.context_window);
    assert_eq!(back.compact_enabled, cfg.compact_enabled);
    assert_eq!(back.default_prompt, cfg.default_prompt);
}

// `pick_existing` is pure (no env/global state), so this priority test is
// hermetic and safe to run in parallel with everything else.
#[test]
fn config_candidate_priority_toml_yaml_yml_legacy_json() {
    use crate::config::load::pick_existing;

    let dir = std::env::temp_dir().join(format!("zs_cfgtest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let name = |p: std::path::PathBuf| p.file_name().unwrap().to_str().unwrap().to_string();

    // Nothing exists yet -> defaults to the preferred config.toml path.
    assert_eq!(name(pick_existing(&dir)), "config.toml");

    // Legacy config.json is still discovered (parsed via the YAML reader, since
    // YAML is a superset of JSON).
    std::fs::write(dir.join("config.json"), "{}").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.json");

    // .yml outranks legacy .json.
    std::fs::write(dir.join("config.yml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.yml");
    let _ = std::fs::remove_file(dir.join("config.yml"));

    // .yaml outranks legacy .json.
    std::fs::write(dir.join("config.yaml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.yaml");

    // .yaml also outranks .yml when both exist.
    std::fs::write(dir.join("config.yml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.yaml");

    // .toml outranks every other candidate.
    std::fs::write(dir.join("config.toml"), "").unwrap();
    assert_eq!(name(pick_existing(&dir)), "config.toml");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_config_round_trips_and_leaves_no_tmp() {
    // `save_config` must persist atomically (tmp+rename) so a crash
    // mid-write can't truncate the user's config. This pins the regression
    // where the setup wizard only updated in-memory state.
    let dir = std::env::temp_dir().join(format!("zs_savecfg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: tests run multi-threaded; guard env mutation with a mutex-ish
    // approach by using a unique dir per process. `ZS_CONFIG_DIR` is only
    // read by `save_config`/`resolve_config_path`.
    let guard = ZS_CONFIG_DIR_GUARD.lock().unwrap();
    unsafe { std::env::set_var("ZS_CONFIG_DIR", &dir) };

    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "sk-test".to_string());
    let cfg = Config {
        provider: Some(CompactString::new("openai")),
        api_keys: Some(keys),
        ..Config::default()
    };
    crate::config::save_config(&cfg).unwrap();

    let path = dir.join("config.toml");
    assert!(path.exists(), "save_config should write config.toml");
    assert!(
        !dir.join("config.tmp").exists(),
        "atomic write must not leave .tmp behind"
    );
    let content = std::fs::read_to_string(&path).unwrap();
    let back: Config = toml::from_str(&content).unwrap();
    assert_eq!(back.provider, cfg.provider);
    assert_eq!(back.api_keys, cfg.api_keys);

    unsafe { std::env::remove_var("ZS_CONFIG_DIR") };
    drop(guard);
    let _ = std::fs::remove_dir_all(&dir);
}

static ZS_CONFIG_DIR_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

use crate::config::merge_config_override;
use crate::config::unknown_keys;

#[test]
fn unknown_keys_flags_typo() {
    let file = serde_json::json!({"model": "m", "modle": "typo"});
    let cfg: Config = serde_json::from_value(file.clone()).unwrap();
    assert_eq!(unknown_keys(&file, &cfg), vec!["modle"]);
}

#[test]
fn unknown_keys_accepts_valid_keys() {
    let file = serde_json::json!({
        "model": "m",
        "temperature": 0.5,
        "reserve_tokens": 1024,
        "retry": {"max_attempts": 5}
    });
    let cfg: Config = serde_json::from_value(file.clone()).unwrap();
    assert!(unknown_keys(&file, &cfg).is_empty());
}

#[cfg(feature = "mcp")]
#[test]
fn unknown_keys_accepts_renamed_keys() {
    let file = serde_json::json!({
        "enable-exa-mcp": false,
        "permission-allow": {"bash": ["ls"]}
    });
    let cfg: Config = serde_json::from_value(file.clone()).unwrap();
    assert!(unknown_keys(&file, &cfg).is_empty());
}

#[test]
fn unknown_keys_non_object_file_is_empty() {
    let file = serde_json::json!(["not", "a", "table"]);
    assert!(unknown_keys(&file, &Config::default()).is_empty());
}

#[test]
fn local_override_replaces_scalar() {
    let base = Config {
        model: Some(CompactString::new("global-model")),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "model = \"local-model\"").unwrap();
    assert_eq!(merged.model.as_deref(), Some("local-model"));
}

#[test]
fn local_override_keeps_unset_keys() {
    let base = Config {
        model: Some(CompactString::new("global-model")),
        temperature: Some(0.7),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "temperature = 0.2").unwrap();
    assert_eq!(merged.model.as_deref(), Some("global-model"));
    assert_eq!(merged.temperature, Some(0.2));
}

#[test]
fn local_override_merges_maps_per_key() {
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "sk-global".to_string());
    keys.insert("gemini".to_string(), "gm-global".to_string());
    let base = Config {
        api_keys: Some(keys),
        ..Config::default()
    };
    let local = r#"
[api_keys]
gemini = "gm-local"
anthropic = "sk-ant-local"
"#;
    let merged = merge_config_override(&base, local).unwrap();
    let keys = merged.api_keys.unwrap();
    // Untouched key kept, existing key replaced, new key added.
    assert_eq!(keys.get("openai").map(String::as_str), Some("sk-global"));
    assert_eq!(keys.get("gemini").map(String::as_str), Some("gm-local"));
    assert_eq!(
        keys.get("anthropic").map(String::as_str),
        Some("sk-ant-local")
    );
}

#[test]
fn local_override_arrays_replace() {
    let base = Config {
        permission_modes: Some(vec!["a".to_string(), "b".to_string()]),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "permission-modes = [\"c\"]").unwrap();
    assert_eq!(merged.permission_modes, Some(vec!["c".to_string()]));
}

#[test]
fn local_override_partial_retry() {
    // `retry` is a non-Option struct: a local `[retry]` table must merge per
    // key over the (default-filled) base rather than replace it wholesale.
    let base = Config::default();
    let merged = merge_config_override(&base, "[retry]\nmax_attempts = 9").unwrap();
    assert_eq!(merged.retry.max_attempts, 9);
    assert_eq!(merged.retry.initial_backoff_ms, 500);
    assert_eq!(merged.retry.max_backoff_ms, 10_000);
}

#[test]
fn local_override_empty_keeps_base() {
    let base = Config {
        model: Some(CompactString::new("global-model")),
        ..Config::default()
    };
    let merged = merge_config_override(&base, "").unwrap();
    assert_eq!(merged.model.as_deref(), Some("global-model"));
}

#[test]
fn local_override_invalid_toml_errors() {
    assert!(merge_config_override(&Config::default(), "not [valid").is_err());
}

#[test]
fn local_override_wrong_type_errors() {
    let err = merge_config_override(&Config::default(), "max_tokens = \"lots\"").unwrap_err();
    assert!(!err.is_empty());
}

#[cfg(feature = "mcp")]
#[test]
fn local_override_merges_mcp_servers() {
    use crate::extras::mcp::config::McpServerConfig;
    let mut servers = HashMap::new();
    servers.insert(
        "global-srv".to_string(),
        McpServerConfig::Url {
            url: "https://global.example.com/mcp".to_string(),
            headers: HashMap::new(),
            oauth: None,
            connect_timeout_secs: None,
            tool_timeout_secs: None,
            connect_retries: None,
        },
    );
    let base = Config {
        mcp_servers: Some(servers),
        ..Config::default()
    };
    let local = r#"
[mcp_servers.local-fs]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]
"#;
    let merged = merge_config_override(&base, local).unwrap();
    let servers = merged.mcp_servers.unwrap();
    assert_eq!(servers.len(), 2);
    assert!(matches!(
        servers.get("global-srv"),
        Some(McpServerConfig::Url { .. })
    ));
    assert!(matches!(
        servers.get("local-fs"),
        Some(McpServerConfig::Command { .. })
    ));
}

// --- setup / first-startup MCP save: keep local + CLI values out of the
// global config file ---

#[test]
fn apply_config_changes_keeps_local_override_out_of_global() {
    use crate::config::apply_config_changes;
    let mut global = Config {
        provider: Some(CompactString::new("openrouter")),
        ..Config::default()
    };
    let mut gkeys = HashMap::new();
    gkeys.insert("openrouter".to_string(), "or-key".to_string());
    global.api_keys = Some(gkeys);

    // Effective config = global + `.zerostack/config.toml`.
    let before = merge_config_override(
        &global,
        "yolo = true\nprovider = \"anthropic\"\n[custom_providers.local-gw]\nprovider_type = \"openai\"\nbase_url = \"http://local\"\n",
    )
    .unwrap();

    // The user adds one custom provider and its key in setup.
    let mut after = before.clone();
    after
        .custom_providers
        .get_or_insert_with(HashMap::new)
        .insert("new-gw".to_string(), custom_provider("openai"));
    after
        .api_keys
        .get_or_insert_with(HashMap::new)
        .insert("new-gw".to_string(), "gw-key".to_string());

    let saved = apply_config_changes(&global, &before, &after).unwrap();
    let cps = saved.custom_providers.as_ref().unwrap();
    assert!(cps.contains_key("new-gw"));
    assert!(!cps.contains_key("local-gw"), "local provider leaked");
    assert_eq!(saved.yolo, None, "local yolo leaked");
    assert_eq!(saved.provider.as_deref(), Some("openrouter"));
    let keys = saved.api_keys.as_ref().unwrap();
    assert_eq!(keys.get("openrouter").map(String::as_str), Some("or-key"));
    assert_eq!(keys.get("new-gw").map(String::as_str), Some("gw-key"));
}

#[test]
fn apply_config_changes_applies_edits_and_removals() {
    use crate::config::apply_config_changes;
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "old".to_string());
    keys.insert("anthropic".to_string(), "a".to_string());
    let global = Config {
        provider: Some(CompactString::new("openai")),
        api_keys: Some(keys),
        ..Config::default()
    };
    let before = global.clone();
    let mut after = before.clone();
    after.provider = Some(CompactString::new("anthropic"));
    let k = after.api_keys.as_mut().unwrap();
    k.insert("openai".to_string(), "new".to_string());
    k.remove("anthropic");

    let saved = apply_config_changes(&global, &before, &after).unwrap();
    assert_eq!(saved.provider.as_deref(), Some("anthropic"));
    let k = saved.api_keys.unwrap();
    assert_eq!(k.get("openai").map(String::as_str), Some("new"));
    assert!(!k.contains_key("anthropic"));
}

#[test]
fn apply_config_changes_no_change_leaves_global_untouched() {
    use crate::config::apply_config_changes;
    let global = Config {
        model: Some(CompactString::new("m")),
        ..Config::default()
    };
    let before = merge_config_override(&global, "show_reasoning = true\n").unwrap();
    let saved = apply_config_changes(&global, &before, &before.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&saved).unwrap(),
        serde_json::to_value(&global).unwrap()
    );
}

#[cfg(feature = "mcp")]
#[test]
fn apply_config_changes_drops_cli_and_injected_mcp_servers() {
    use crate::config::apply_config_changes;
    use crate::extras::mcp::config::McpServerConfig;
    let global = Config::default();
    let mut before = global.clone();
    // `--mcp` CLI server + injected Exa default.
    let mut servers = HashMap::new();
    servers.insert(
        "cli-server".to_string(),
        McpServerConfig::Command {
            command: "x".to_string(),
            args: vec![],
            env: HashMap::new(),
            connect_timeout_secs: None,
            tool_timeout_secs: None,
            connect_retries: None,
        },
    );
    before.mcp_servers = Some(servers);
    crate::config::inject_mcp_defaults(&mut before);

    // First-startup MCP prompt answers.
    let mut after = before.clone();
    after.enable_context7_mcp = Some(true);
    after.enable_grepapp_mcp = Some(false);
    crate::config::inject_mcp_defaults(&mut after);

    let saved = apply_config_changes(&global, &before, &after).unwrap();
    assert_eq!(saved.enable_context7_mcp, Some(true));
    assert_eq!(saved.enable_grepapp_mcp, Some(false));
    let servers = saved.mcp_servers.unwrap_or_default();
    assert!(!servers.contains_key("cli-server"), "CLI MCP server leaked");
    assert!(!servers.contains_key("Context7"));
    assert!(!servers.contains_key("Exa Web Search"));
}

#[cfg(unix)]
#[test]
fn save_config_writes_owner_only_and_tightens_existing_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("zs_savecfg_mode_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let guard = ZS_CONFIG_DIR_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unsafe { std::env::set_var("ZS_CONFIG_DIR", &dir) };

    let path = dir.join("config.toml");
    std::fs::write(&path, "model = \"m\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "sk-secret".to_string());
    let cfg = Config {
        api_keys: Some(keys),
        ..Config::default()
    };
    crate::config::save_config(&cfg).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // save_config_changes re-reads the file and keeps unrelated keys.
    let before = Config::default();
    let after = Config {
        provider: Some(CompactString::new("openai")),
        ..Config::default()
    };
    crate::config::save_config_changes(&before, &after).unwrap();
    let back: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back.provider.as_deref(), Some("openai"));
    assert_eq!(
        back.api_keys.unwrap().get("openai").map(String::as_str),
        Some("sk-secret")
    );
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    unsafe { std::env::remove_var("ZS_CONFIG_DIR") };
    drop(guard);
    let _ = std::fs::remove_dir_all(&dir);
}
