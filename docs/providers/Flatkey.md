---
description: "Use Flatkey models with zerostack through an OpenAI-compatible custom provider."
---

# Flatkey

[Flatkey](https://flatkey.ai) is an AI infrastructure platform with one API key
for image (Nano Banana 3, GPT Image), video (Seedance, Kling) and text models.
zerostack uses the text models: its custom provider configuration connects to
Flatkey's OpenAI-compatible Chat Completions endpoint.

## Credentials

Create an API key in the [Flatkey console](https://console.flatkey.ai/keys),
then set it in your shell instead of storing it in the config:

```bash
export FLATKEY_API_KEY="your-api-key"
```

Calls are paid from a prepaid balance. A new account needs credit before its
first call.

## Provider Configuration

Add this table to your zerostack config. See [Configuration](../CONFIG.md)
for config locations and project-local overrides.

```toml
[custom_providers.flatkey]
provider_type = "openai"
base_url = "https://router.flatkey.ai/v1"
api_key_env = "FLATKEY_API_KEY"
api_style = "completions"
model = "deepseek-v4-1-flash-1214"
```

Keep `base_url` ending in `/v1`. The client appends `/chat/completions`, so
do not include that suffix in the configured URL. `api_style = "completions"`
explicitly selects Chat Completions rather than the Responses API.

Start a session with:

```bash
zerostack --provider flatkey --model deepseek-v4-1-flash-1214
```

For a short text-only connectivity check:

```bash
zerostack --provider flatkey --model deepseek-v4-1-flash-1214 --no-tools --max-tokens 1024 -p "Reply with exactly pong."
```

This model thinks before it answers, so leave `--max-tokens` room for the
thinking. To change how long it thinks, set `reasoning` in the config or use
`/reasoning <level>`. It takes `off`, `low`, `medium`, `high` and `max`.

## Model IDs and Metadata

Model IDs are bare names such as `deepseek-v4-1-flash-1214`, `kimi-k3.1-pro`
or `glm-5.4`. The model listing requires your key and returns the models that
key can call:

```bash
curl https://router.flatkey.ai/v1/models \
  -H "Authorization: Bearer $FLATKEY_API_KEY"
```

Each row carries a `type` field; the `text` rows are the chat models. Use a
returned ID unchanged with `--model`.

The listing reports an OpenRouter-style `context_length` field for most text
models, so zerostack reads the context window live; see
[Live context window and pricing](../PROVIDERS.md#live-context-window-and-pricing).
A `context_window` set in the config (or per quick model) overrides the live
value. The listing has no `pricing` field, so the session cost stays hidden
unless you set `input_token_cost` and `output_token_cost` in a quick model,
in US dollars per million tokens. The prices are at
https://flatkey.ai/models.

An optional quick model gives a model a short name:

```toml
[quick_models.fk-glm]
provider = "flatkey"
model = "glm-5.4"
```

Select it with `zerostack --quick-model fk-glm`.

Docs: https://docs.flatkey.ai
