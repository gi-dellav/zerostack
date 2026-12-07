use std::collections::HashMap;

use crate::auth::{AuthResolver, ProviderKind};

fn mock_env(vars: Vec<(&str, &str)>) -> impl Fn(&str) -> Result<String, std::env::VarError> {
    let map: HashMap<String, String> = vars
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name: &str| map.get(name).cloned().ok_or(std::env::VarError::NotPresent)
}

// --- AuthResolver Tests ---

#[test]
fn auth_resolver_returns_cli_key_when_provided() {
    let resolver = AuthResolver::new(ProviderKind::OpenAI).with_cli_key(Some("sk-test-key-123"));
    let result = resolver.resolve().unwrap();
    assert_eq!(result, "sk-test-key-123");
}

#[test]
fn auth_resolver_returns_env_var_when_no_cli_key() {
    let env = mock_env(vec![("OPENAI_API_KEY", "env-key-456")]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "env-key-456");
}

#[test]
fn auth_resolver_returns_config_key_when_no_env() {
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "config-key-789".to_string());

    let env = mock_env(vec![]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(None)
        .with_config_keys(Some(&keys));
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "config-key-789");
}

#[test]
fn auth_resolver_cli_key_takes_priority_over_env() {
    let env = mock_env(vec![("OPENAI_API_KEY", "env-key")]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(Some("cli-key"))
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "cli-key");
}

#[test]
fn auth_resolver_env_takes_priority_over_config() {
    let env = mock_env(vec![("OPENAI_API_KEY", "env-key")]);
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "config-key".to_string());

    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(None)
        .with_config_keys(Some(&keys));
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "env-key");
}

#[test]
fn auth_resolver_falls_back_for_empty_cli_key() {
    let env = mock_env(vec![("OPENAI_API_KEY", "env-key")]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(Some("")) // Empty CLI key should be ignored
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "env-key");
}

#[test]
fn auth_resolver_falls_back_to_custom_provider_name() {
    let env = mock_env(vec![]);
    let mut keys = HashMap::new();
    keys.insert("local-vllm".to_string(), "custom-provider-key".to_string());

    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(None)
        .with_config_keys(Some(&keys))
        .with_custom_provider_name(Some("local-vllm"));
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "custom-provider-key");
}

#[test]
fn auth_resolver_ollama_returns_empty_key() {
    let env = mock_env(vec![]);
    let resolver = AuthResolver::new(ProviderKind::Ollama)
        .with_cli_key(None)
        .with_env_override(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert!(result.is_empty());
}

#[test]
fn auth_resolver_errors_when_no_key_available() {
    let env = mock_env(vec![]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_cli_key(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env);
    assert!(result.is_err());
}

#[test]
fn provider_kind_from_name_recognizes_all() {
    assert_eq!(
        ProviderKind::from_name("openrouter"),
        Some(ProviderKind::OpenRouter)
    );
    assert_eq!(
        ProviderKind::from_name("openai"),
        Some(ProviderKind::OpenAI)
    );
    assert_eq!(
        ProviderKind::from_name("anthropic"),
        Some(ProviderKind::Anthropic)
    );
    assert_eq!(
        ProviderKind::from_name("gemini"),
        Some(ProviderKind::Gemini)
    );
    assert_eq!(
        ProviderKind::from_name("google"),
        Some(ProviderKind::Gemini)
    );
    assert_eq!(
        ProviderKind::from_name("ollama"),
        Some(ProviderKind::Ollama)
    );
    // "custom" is an alias for OpenAI
    assert_eq!(
        ProviderKind::from_name("custom"),
        Some(ProviderKind::OpenAI)
    );
    assert_eq!(
        ProviderKind::from_name("opencode-zen"),
        Some(ProviderKind::OpencodeZen)
    );
    assert_eq!(
        ProviderKind::from_name("opencode-go"),
        Some(ProviderKind::OpencodeGo)
    );
}

#[test]
fn provider_kind_has_no_opencode_aliases() {
    // Only the canonical names resolve: no `zen`, `opencode`, `go` or `free`.
    for name in ["zen", "opencode", "go", "free", "opencode-free"] {
        assert_eq!(
            ProviderKind::from_name(name),
            None,
            "{name} must not resolve"
        );
    }
}

#[test]
fn auth_resolver_opencode_zen_reads_shared_env_var() {
    let env = mock_env(vec![("OPENCODE_API_KEY", "sk-opencode-123")]);
    let resolver = AuthResolver::new(ProviderKind::OpencodeZen)
        .with_cli_key(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "sk-opencode-123");
}

#[test]
fn auth_resolver_opencode_zen_falls_back_to_public_key() {
    // Zen serves its free models keyless via the public credential.
    let env = mock_env(vec![]);
    let resolver = AuthResolver::new(ProviderKind::OpencodeZen)
        .with_cli_key(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "public");
}

#[test]
fn auth_resolver_opencode_zen_prefers_configured_key() {
    let env = mock_env(vec![("OPENCODE_API_KEY", "env-key")]);
    let resolver = AuthResolver::new(ProviderKind::OpencodeZen)
        .with_cli_key(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "env-key");
}

#[test]
fn auth_resolver_opencode_go_shares_env_var_but_requires_key() {
    let env = mock_env(vec![("OPENCODE_API_KEY", "sk-opencode-123")]);
    let resolver = AuthResolver::new(ProviderKind::OpencodeGo)
        .with_cli_key(None)
        .with_config_keys(None);
    let result = resolver.resolve_with_env(env).unwrap();
    assert_eq!(result, "sk-opencode-123");

    // No public fallback: Go is a subscription, so a missing key is an error.
    let env = mock_env(vec![]);
    let resolver = AuthResolver::new(ProviderKind::OpencodeGo)
        .with_cli_key(None)
        .with_config_keys(None);
    assert!(resolver.resolve_with_env(env).is_err());
}

#[test]
fn provider_kind_from_name_case_insensitive() {
    assert_eq!(
        ProviderKind::from_name("OPENAI"),
        Some(ProviderKind::OpenAI)
    );
    assert_eq!(
        ProviderKind::from_name("OpenAi"),
        Some(ProviderKind::OpenAI)
    );
}

#[test]
fn provider_kind_from_name_returns_none_for_unknown() {
    assert_eq!(ProviderKind::from_name("unknown"), None);
}

// --- Custom providers never receive the built-in provider's key (S7) ---

#[test]
fn custom_provider_without_key_env_ignores_builtin_env_var() {
    let env = mock_env(vec![("OPENAI_API_KEY", "sk-real-openai")]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_config_keys(None)
        .with_custom_provider_name(Some("company-gateway"));
    // Keyless: an empty key, never the built-in OpenAI key.
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "");
}

#[test]
fn custom_provider_ignores_builtin_slug_in_api_keys() {
    let env = mock_env(vec![]);
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "sk-real-openai".to_string());
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_config_keys(Some(&keys))
        .with_custom_provider_name(Some("company-gateway"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "");
}

#[test]
fn custom_provider_prefers_own_api_keys_entry_over_builtin() {
    let env = mock_env(vec![("OPENAI_API_KEY", "sk-real-openai")]);
    let mut keys = HashMap::new();
    keys.insert("openai".to_string(), "sk-real-openai".to_string());
    keys.insert("company-gateway".to_string(), "gw-key".to_string());
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_config_keys(Some(&keys))
        .with_custom_provider_name(Some("company-gateway"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "gw-key");
}

#[test]
fn custom_provider_uses_explicit_key_env() {
    let env = mock_env(vec![
        ("OPENAI_API_KEY", "sk-real-openai"),
        ("GATEWAY_API_KEY", "gw-env-key"),
    ]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_env_override(Some("GATEWAY_API_KEY"))
        .with_custom_provider_name(Some("company-gateway"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "gw-env-key");
}

#[test]
fn custom_provider_with_unset_key_env_does_not_fall_back_to_builtin() {
    let env = mock_env(vec![("OPENAI_API_KEY", "sk-real-openai")]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_env_override(Some("GATEWAY_API_KEY"))
        .with_custom_provider_name(Some("company-gateway"));
    let err = resolver.resolve_with_env(env).unwrap_err().to_string();
    assert!(err.contains("GATEWAY_API_KEY"), "{err}");
}

#[test]
fn builtin_provider_name_keeps_builtin_lookup() {
    // `create_client` passes the provider name for built-ins too.
    let env = mock_env(vec![("OPENAI_API_KEY", "sk-env")]);
    let resolver = AuthResolver::new(ProviderKind::OpenAI)
        .with_config_keys(None)
        .with_custom_provider_name(Some("openai"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "sk-env");

    let env = mock_env(vec![]);
    let mut keys = HashMap::new();
    keys.insert("gemini".to_string(), "g-key".to_string());
    let resolver = AuthResolver::new(ProviderKind::Gemini)
        .with_config_keys(Some(&keys))
        .with_custom_provider_name(Some("google"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "g-key");
}

#[test]
fn custom_ollama_provider_still_keyless() {
    let env = mock_env(vec![("OLLAMA_API_KEY", "should-not-be-used")]);
    let resolver =
        AuthResolver::new(ProviderKind::Ollama).with_custom_provider_name(Some("my-ollama"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "");
}
