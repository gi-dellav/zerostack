use std::collections::HashMap;
use std::env::VarError;

/// Kind of AI provider
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    OpenRouter,
    OpenAI,
    Anthropic,
    Gemini,
    Ollama,
    OpencodeZen,
    OpencodeGo,
    /// ChatGPT subscription sign-in (see `crate::chatgpt`).
    ChatGpt,
}

impl ProviderKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "openrouter" => Some(Self::OpenRouter),
            "openai" | "custom" => Some(Self::OpenAI), // "custom" is an alias for OpenAI client
            "anthropic" => Some(Self::Anthropic),
            "gemini" | "google" => Some(Self::Gemini),
            "ollama" => Some(Self::Ollama),
            "opencode-zen" => Some(Self::OpencodeZen),
            "opencode-go" => Some(Self::OpencodeGo),
            "chatgpt" => Some(Self::ChatGpt),
            _ => None,
        }
    }

    /// The kind `name` gives a custom provider. ChatGPT is not one: its
    /// endpoint and credential are fixed.
    pub fn custom_type(name: &str) -> Option<Self> {
        Self::from_name(name).filter(|kind| *kind != Self::ChatGpt)
    }

    /// Canonical slug — matches [`Self::from_name`] keys and config `api_keys`.
    pub fn slug(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::OpenAI => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
            Self::OpencodeZen => "opencode-zen",
            Self::OpencodeGo => "opencode-go",
            Self::ChatGpt => "chatgpt",
        }
    }

    /// Environment variable consulted for this provider's API key.
    pub fn env_var(self) -> &'static str {
        match self {
            Self::OpenAI => "OPENAI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::Ollama => "OLLAMA_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
            // One key covers both the Zen and Go catalogs.
            Self::OpencodeZen | Self::OpencodeGo => "OPENCODE_API_KEY",
            Self::ChatGpt => "", // signs in, takes no key
        }
    }
}

/// Resolver for API keys with priority: CLI arg > env var > config file.
///
/// For a built-in provider the env var is the provider's default (or
/// `api_key_env`) and the config key is `api_keys[<slug>]`. For a custom
/// provider only its own `api_key_env` and `api_keys[<custom name>]` are used.
#[derive(Debug, Clone)]
pub struct AuthResolver {
    pub provider_kind: ProviderKind,
    pub api_key_env_override: Option<String>,
    pub cli_key: Option<String>,
    pub config_api_keys: Option<HashMap<String, String>>,
    /// Custom provider name (e.g., "local-vllm") for fallback key lookup
    pub custom_provider_name: Option<String>,
}

impl AuthResolver {
    pub fn new(kind: ProviderKind) -> Self {
        Self {
            provider_kind: kind,
            api_key_env_override: None,
            cli_key: None,
            config_api_keys: None,
            custom_provider_name: None,
        }
    }

    pub fn with_cli_key(mut self, key: Option<&str>) -> Self {
        self.cli_key = key.filter(|k| !k.is_empty()).map(String::from);
        self
    }

    pub fn with_env_override(mut self, env_var: Option<&str>) -> Self {
        self.api_key_env_override = env_var.filter(|s| !s.is_empty()).map(String::from);
        self
    }

    pub fn with_config_keys(mut self, keys: Option<&HashMap<String, String>>) -> Self {
        self.config_api_keys = keys.cloned();
        self
    }

    pub fn with_custom_provider_name(mut self, name: Option<&str>) -> Self {
        self.custom_provider_name = name.filter(|s| !s.is_empty()).map(String::from);
        self
    }

    pub fn resolve(&self) -> anyhow::Result<String> {
        self.resolve_with_env(|name| std::env::var(name))
    }

    pub fn resolve_with_env<F: Fn(&str) -> Result<String, VarError>>(
        &self,
        get_env: F,
    ) -> anyhow::Result<String> {
        // ChatGPT uses its stored sign-in; no key is ever sent for it.
        if self.provider_kind == ProviderKind::ChatGpt {
            if self.cli_key.is_some() {
                anyhow::bail!(
                    "--api-key does not work with the chatgpt provider; run `zerostack --login chatgpt` instead."
                );
            }
            return Ok(String::new());
        }

        // Priority 1: CLI argument
        if let Some(ref key) = self.cli_key {
            tracing::warn!(
                "API key provided via --api-key is visible in process listings. \
                 Use the {} environment variable instead.",
                self.provider_kind.env_var()
            );
            return Ok(key.clone());
        }

        // A custom provider is a separate endpoint: it must never be handed
        // the built-in provider's key (e.g. a gateway with
        // `provider_type = "openai"` receiving OPENAI_API_KEY). Its key comes
        // only from its own `api_key_env` or `api_keys["<custom name>"]`.
        let custom_name = self.custom_name();

        // Priority 2: Environment variable
        let env_var = match (self.api_key_env_override.as_deref(), custom_name) {
            (Some(var), _) => Some(var),
            (None, Some(_)) => None,
            (None, None) => Some(self.provider_kind.env_var()),
        };

        if let Some(env_var) = env_var
            && let Ok(key) = get_env(env_var)
            && !key.is_empty()
        {
            return Ok(key);
        }

        // Priority 3: Config file, keyed by the custom provider name for a
        // custom provider, by the provider slug otherwise.
        if let Some(ref keys) = self.config_api_keys {
            let lookup = custom_name.unwrap_or_else(|| self.provider_kind.slug());
            if let Some(key) = keys.get(lookup).filter(|k| !k.is_empty()) {
                return Ok(key.clone());
            }
        }

        // Ollama doesn't require an API key
        if self.provider_kind == ProviderKind::Ollama {
            return Ok(String::new());
        }

        // OpenCode Zen serves its free models keyless: with no configured key,
        // fall back to the public credential. Paid models reject it
        // server-side, so a real key is still required for those.
        if self.provider_kind == ProviderKind::OpencodeZen {
            return Ok("public".to_string());
        }

        // A custom provider with neither `api_key_env` nor
        // `api_keys["<custom name>"]` is keyless (a local server or an open
        // gateway): it gets an empty key rather than an error.
        if custom_name.is_some() && self.api_key_env_override.is_none() {
            return Ok(String::new());
        }

        match (custom_name, env_var) {
            (Some(name), Some(var)) => anyhow::bail!(
                "No API key found for custom provider '{name}'. Set the {var} environment variable (its api_key_env), add it to config.api_keys under '{name}', pass --api-key, or run `zerostack --setup` to configure interactively."
            ),
            (_, var) => anyhow::bail!(
                "No API key found. Set the {} environment variable, add it to config.api_keys under '{}', pass --api-key, or run `zerostack --setup` to configure interactively.",
                var.unwrap_or_else(|| self.provider_kind.env_var()),
                self.provider_kind.slug(),
            ),
        }
    }

    /// The custom provider name when this resolver serves a custom provider.
    /// Callers pass the provider name they resolved for every provider; a name
    /// that is itself a built-in provider name (`openai`, `google`, ...) is the
    /// built-in provider (or a custom entry overriding it under the same
    /// name), so it keeps the built-in env var and slug. `chatgpt` has no key
    /// of its own, so an entry under that name is a custom provider.
    fn custom_name(&self) -> Option<&str> {
        self.custom_provider_name
            .as_deref()
            .filter(|n| ProviderKind::custom_type(n).is_none())
    }
}
