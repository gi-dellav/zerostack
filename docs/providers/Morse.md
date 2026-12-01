---
description: "Use Morse models with zerostack through an OpenAI-compatible custom provider."
---

# Morse

[Morse](https://trymorse.ai/inference?src=gh-zerostack) is a private,
OpenAI-compatible inference API. Its catalog includes uncensored open-weight
models (GLM 5.3, DeepSeek V4.1 Flash, Gemma 4 26B, Kimi K3.1 Pro uncensored
variants) alongside standard ones, with zero data retention on every model.
Use zerostack's custom provider configuration to connect to its Chat
Completions endpoint.

## Credentials

Create an API key at https://console.trymorse.ai, then set it in your shell
instead of storing it in the config:

```bash
export MORSE_API_KEY="your-api-key"
```

## Provider Configuration

Add this table to your zerostack config. See [Configuration](../CONFIG.md)
for config locations and project-local overrides.

```toml
[custom_providers.morse]
provider_type = "openai"
base_url = "https://inference.trymorse.ai/v1"
api_key_env = "MORSE_API_KEY"
api_style = "completions"
model = "z-ai/glm-5.3-flash-uncensored"
```

Keep `base_url` ending in `/v1`. The client appends `/chat/completions`, so
do not include that suffix in the configured URL. `api_style = "completions"`
explicitly selects Chat Completions rather than the Responses API.

Start a session with:

```bash
zerostack --provider morse --model z-ai/glm-5.3-flash-uncensored
```

For a short text-only connectivity check:

```bash
zerostack --provider morse --model z-ai/glm-5.3-flash-uncensored --no-tools --max-tokens 32 -p "Reply with exactly pong."
```

## Model IDs and Metadata

Model IDs use the `vendor/model` form. The model listing is public, so no key
is needed to browse it:

```bash
curl https://inference.trymorse.ai/v1/models
```

Use a returned ID unchanged with `--model`, for example
`z-ai/glm-5.3-flash-uncensored`, `deepseek-ai/deepseek-v4.1-flash-uncensored`,
`google/gemma-4-26b-a4b-uncensored` or the standard `z-ai/glm-5.3-flash`. The
uncensored models run on paid credits.

The listing reports each model's context in its own `context_tokens` field
rather than OpenRouter-style `context_length`, so zerostack falls back to a
`128000` context window; see
[Live context window and pricing](../PROVIDERS.md#live-context-window-and-pricing).
The optional quick-model entries below set the context window for each model:

```toml
[quick_models.morse-glm]
provider = "morse"
model = "z-ai/glm-5.3-flash-uncensored"
context_window = 1048576

[quick_models.morse-qwen]
provider = "morse"
model = "google/gemma-4-26b-a4b-uncensored"
context_window = 262144
```

Select either with `zerostack --quick-model morse-glm` or
`--quick-model morse-qwen`. A global `context_window` setting takes precedence
over the quick model's value.

Docs: https://trymorse.ai/inference/docs
