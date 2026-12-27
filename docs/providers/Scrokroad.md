---
description: "Use Scrokroad models with zerostack through an OpenAI-compatible custom provider."
---

# Scrokroad

[Scrokroad](https://scrokroad.com) is a paid OpenAI-compatible API for
open-weight models, including uncensored variants, on prepaid credits. Use
zerostack's custom provider configuration to connect to its Chat Completions
endpoint. Use of every model is governed by the
[Acceptable Use Policy](https://scrokroad.com/acceptable-use).

## Credentials

Create an API key at https://scrokroad.com/dashboard/keys and add credit, then
set the key in your shell instead of storing it in the config:

```bash
export SCROKROAD_API_KEY="your-api-key"
```

## Provider Configuration

Add this table to your zerostack config. See [Configuration](../CONFIG.md)
for config locations and project-local overrides.

```toml
[custom_providers.scrokroad]
provider_type = "openai"
base_url = "https://api.scrokroad.com/v1"
api_key_env = "SCROKROAD_API_KEY"
api_style = "completions"
model = "deepseek-v4.1-flash"
```

Keep `base_url` ending in `/v1`. The client appends `/chat/completions`, so
do not include that suffix in the configured URL.

Start a session with:

```bash
zerostack --provider scrokroad --model deepseek-v4.1-flash
```

## Model IDs

Each id is one exact variant, for example `deepseek-v4.1-flash` or
`deepseek-v4.1-flash-uncensored`. `GET /v1/models` lists them and needs the key:

```bash
curl https://api.scrokroad.com/v1/models -H "Authorization: Bearer $SCROKROAD_API_KEY"
```

Current per-model prices are listed at https://scrokroad.com/pricing.
