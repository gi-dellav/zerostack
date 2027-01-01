---
description: "Use Atlas Cloud models with zerostack through an OpenAI-compatible custom provider."
---

# Atlas Cloud

[Atlas Cloud](https://www.atlascloud.ai/docs?utm_source=github&utm_medium=link&utm_campaign=zerostack)
is an OpenAI-compatible LLM gateway. One API key gives access to models from
several labs. Use zerostack's custom provider configuration to connect to its
Chat Completions endpoint.

## Credentials

Create an API key in the [Atlas Cloud console](https://console.atlascloud.ai/api-keys?utm_source=github&utm_medium=link&utm_campaign=zerostack),
then set it in your shell instead of storing it in the config:

```bash
export ATLASCLOUD_API_KEY="your-api-key"
```

## Provider Configuration

Add this table to your zerostack config. See [Configuration](../CONFIG.md)
for config locations and project-local overrides.

```toml
[custom_providers.atlascloud]
provider_type = "openai"
base_url = "https://api.atlascloud.ai/v1"
api_key_env = "ATLASCLOUD_API_KEY"
api_style = "completions"
model = "deepseek-ai/deepseek-v4.1-flash"
```

Keep `base_url` ending in `/v1`. The client appends `/chat/completions`, so
do not include that suffix in the configured URL. `api_style = "completions"`
explicitly selects Chat Completions rather than the Responses API.

Start a session with:

```bash
zerostack --provider atlascloud --model deepseek-ai/deepseek-v4.1-flash
```

## Model IDs

Atlas Cloud model IDs have the form `vendor/model`, for example
`deepseek-ai/deepseek-v4.1-flash`. Use the ID unchanged with `--model`. Listing
models requires your API key:

```bash
curl https://api.atlascloud.ai/v1/models \
  -H "Authorization: Bearer $ATLASCLOUD_API_KEY"
```

The listing does not report OpenRouter-style `context_length` fields, so
zerostack falls back to a 128000-token context window unless you set
`context_window` in the config (or per quick model); see
[Live context window and pricing](../PROVIDERS.md#live-context-window-and-pricing).

An optional quick model gives the route a short name:

```toml
[quick_models.atlascloud-flash]
provider = "atlascloud"
model = "deepseek-ai/deepseek-v4.1-flash"
```

Select it with `zerostack --quick-model atlascloud-flash`.
