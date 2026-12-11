---
description: "Use Atlara models with zerostack through an OpenAI-compatible custom provider."
---

# Atlara

[Atlara](https://atlara.ai) is a local-first, OpenAI-compatible AI API. The
Atlara desktop app runs open models on your own computer, and the same API at
`https://api.atlara.ai/v1` serves them in the cloud when you need more. Use
zerostack's custom provider configuration to connect to its Chat Completions
endpoint.

## Credentials

Create an API key at https://cloud.atlara.ai, then set it in your shell
instead of storing it in the config:

```bash
export ATLARA_API_KEY="your-api-key"
```

## Provider Configuration

Add this table to your zerostack config. See [Configuration](../CONFIG.md)
for config locations and project-local overrides.

```toml
[custom_providers.atlara]
provider_type = "openai"
base_url = "https://api.atlara.ai/v1"
api_key_env = "ATLARA_API_KEY"
api_style = "completions"
model = "DeepSeek-V4.1-Flash"
```

Keep `base_url` ending in `/v1`. The client appends `/chat/completions`, so
do not include that suffix in the configured URL. `api_style = "completions"`
explicitly selects Chat Completions rather than the Responses API.

Start a session with:

```bash
zerostack --provider atlara --model DeepSeek-V4.1-Flash
```

For a short text-only connectivity check:

```bash
zerostack --provider atlara --model DeepSeek-V4.1-Flash --no-tools --max-tokens 32 -p "Reply with exactly pong."
```

## Model IDs and Metadata

Model IDs are case-sensitive names such as `DeepSeek-V4.1-Flash`, `GLM-5.3`
or `qwen/qwen3.8-27b`. The model listing requires your key:

```bash
curl https://api.atlara.ai/v1/models \
  -H "Authorization: Bearer $ATLARA_API_KEY"
```

Use a returned ID unchanged with `--model`. The listing also includes
embedding, image and audio models; use a chat model with zerostack.

The listing does not report `context_length` or `pricing`, so zerostack
falls back to a `128000` context window; see
[Live context window and pricing](../PROVIDERS.md#live-context-window-and-pricing).
Set `context_window` in the config (or per quick model) to match the model
you use. `DeepSeek-V4.1-Flash` and `GLM-5.3` have a 1M-token context window.

An optional quick model gives a second model a short name:

```toml
[quick_models.atlara-glm]
provider = "atlara"
model = "GLM-5.3"
context_window = 1000000
```

Select it with `zerostack --quick-model atlara-glm`.

Docs: https://cloud.atlara.ai/docs
