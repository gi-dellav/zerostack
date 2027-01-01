---
description: "Configure LLM providers in zerostack: OpenRouter, OpenAI-compatible endpoints, ChatGPT subscription sign-in, Anthropic, Gemini, Ollama, custom headers, and prompt caching."
---

# Providers

zerostack supports eight built-in providers and allows custom provider
definitions for OpenAI-compatible endpoints.

## Built-in Providers

| Provider             | Config name         | Default env var for API key |
| -------------------- | ------------------- | --------------------------- |
| OpenRouter           | `openrouter`        | `OPENROUTER_API_KEY`        |
| OpenAI               | `openai`            | `OPENAI_API_KEY`            |
| ChatGPT subscription | `chatgpt`           | (sign-in, see [below](#chatgpt-subscription)) |
| Anthropic            | `anthropic`         | `ANTHROPIC_API_KEY`         |
| Gemini               | `gemini` / `google` | `GEMINI_API_KEY`            |
| Ollama               | `ollama`            | (no key required)           |
| OpenCode Zen         | `opencode-zen`      | `OPENCODE_API_KEY` (optional — without a key only the free models work) |
| OpenCode Go          | `opencode-go`       | `OPENCODE_API_KEY`          |

Select a provider via the config file, the `--provider` CLI flag, or the
`ZS_PROVIDER` environment variable:

```
zerostack --provider anthropic
```

The model is set with `--model` or `ZS_MODEL`:

```
zerostack --provider openai --model gpt-4o
```

## ChatGPT subscription

The `chatgpt` provider signs in with a ChatGPT account and spends the plan's usage instead of API-key credit. It is for the ChatGPT Plus and Pro plans. It signs in the way the Codex CLI does (the same OAuth client on `auth.openai.com`) and talks to the Codex backend (`chatgpt.com/backend-api/codex`), not to the OpenAI API. Requests identify themselves as `zerostack`.

```
zerostack --login chatgpt                  # Sign in with ChatGPT
zerostack --login chatgpt --device-code    # same, with a code instead of a local browser
zerostack --provider chatgpt               # or set provider = "chatgpt" in the config
zerostack --logout chatgpt                 # revoke and delete the sign-in
```

- **Browser or device code**: on a desktop, `--login` opens the sign-in page in your browser and waits for it to return to `127.0.0.1` port 1455 (or 1457). Over SSH, on Linux without a display, or when both ports are taken, it prints a URL and a code instead: open the URL on any device and enter the code. `--device-code` forces that, for example in a container or when the browser runs on another machine. Either way you have 15 minutes.
- **Usage**: requests count against the ChatGPT plan, so prices show as zero. See what is left at <https://chatgpt.com/settings/usage>; an error for a reached usage limit points there too.
- **Where the token lives**: `<data_dir>/chatgpt/chatgpt.json` (`<data_dir>` follows `ZS_DATA_DIR`, see [CONFIG.md](CONFIG.md)). It is refreshed when it expires. `--login` is only needed again when OpenAI rejects the refresh; a completion whose refresh fails on the network or the server is retried like any other, while `/models refresh` reports the failure. A running session follows the stored sign-in, so signing out or switching accounts in another terminal takes effect on its next request.
- **Signing out**: `--logout chatgpt` asks OpenAI to revoke the tokens, then deletes the file whether or not the revocation went through, and says which.
- **Models**: `/provider chatgpt` switches to the provider's default model. With `--provider chatgpt`, a `model` set in the config still applies, so pass `--model` or change it too. At startup the picker and `/models` offer a built-in list without a network request. `/models refresh` replaces it, for the running session, with the models the signed-in account can use.
- **Ignored settings**: the backend accepts no output cap or temperature, so `--max-tokens` and `--temperature` have no effect here. The reasoning level works as on other providers.
- **API keys**: none is used. `--api-key` with this provider is an error, and `api_keys.chatgpt` is ignored.
- **Custom providers**: `chatgpt` cannot be a custom `provider_type`, because the endpoint and headers are fixed. A custom provider that is itself named `chatgpt`, with another `provider_type`, replaces this one and uses only its own key.

## Provider Recipes

- [API Route](providers/ApiRoute.md)
- [Atlas Cloud](providers/AtlasCloud.md)
- [Cheaper Inference](providers/CheaperInference.md)
- [HopBase](providers/HopBase.md)
- [MartLLM](providers/MartLLM.md)
- [MiniMax](providers/Minimax.md)
- [OpenCode Zen / Go](providers/OpencodeZenGo.md)
- [OpenLLM](providers/OpenLLM.md)
- [Opper](providers/Opper.md)
- [Standard Compute](providers/StandardCompute.md)
- [TrustedRouter](providers/TrustedRouter.md)

## Custom Providers

Custom providers let you point zerostack at any OpenAI-compatible API (vLLM,
LiteLLM, Ollama, local models, enterprise gateways, etc.). Define them under
the `custom_providers` key in the config file:

```json
{
  "custom_providers": {
    "local-vllm": {
      "provider_type": "openai",
      "base_url": "http://localhost:8000/v1",
      "api_key_env": "VLLM_API_KEY",
      "model": "gemma4"
    },
    "company-gateway": {
      "provider_type": "openai",
      "base_url": "https://gateway.example.com/v1",
      "model": "glm"
    }
  }
}
```

| Field                         | Type    | Description                                                                                                                                                                   |
| ----------------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provider_type`               | string  | Must be one of the built-in provider types (`openrouter`, `openai`, `anthropic`, `gemini`, `ollama`, `opencode-zen`, `opencode-go`). `chatgpt` cannot be used. |
| `base_url`                    | string  | The API base URL.                                                                                                                                                             |
| `api_key_env`                 | string  | Optional. Name of an environment variable holding the API key. If not set, the key comes only from `api_keys["<provider name>"]` (or `--api-key`), and is empty when that entry is missing too; the provider-kind default (e.g. `OPENAI_API_KEY`) is never used, so a gateway is never sent your built-in provider key. |
| `api_style`                   | string  | Optional. For OpenAI-based providers: `"responses"` (Responses API, default when no `base_url` is set) or `"completions"` (Chat Completions, default when `base_url` is set). |
| `headers`                     | object  | Optional. HTTP headers to include in every request. Values support `${ENV_VAR}` expansion.                                                                                    |
| `danger_accept_invalid_certs` | boolean | Optional. Disables TLS certificate verification (MITM risk — use with care).                                                                                                  |
| `timeout_secs`                | integer | Optional. Whole-request deadline in seconds; it covers the streamed reply, so leave it unset unless a gateway needs one. Unset: completions have no deadline (5s connect cap, request fails after 300s of silence) and `GET /models` requests are capped at 8s per attempt. Like `headers`, applies to `provider_type: openai` only. |
| `model`                       | string  | Optional. Default model name for this provider. Used when no model is specified via `--model` or `ZS_MODEL`.                                                                  |

### Live context window and pricing

For custom providers, zerostack reads the context window and token pricing
live from `GET {base_url}/models` when the endpoint reports OpenRouter-style
`context_length` / `pricing` fields (pricing may be strings, as on OpenRouter,
or plain numbers). This drives the statusline context meter, auto-compaction,
and cost tracking. Providers whose listing omits these fields fall back to
`128000`; set `context_window` in the config (or per quick model) to override —
config values always win over live discovery.

### Header variable expansion

Header values can reference environment variables with `${VAR}` syntax:

```json
{
  "custom_providers": {
    "company-gateway": {
      "provider_type": "openai",
      "base_url": "https://gateway.example.com/v1",
      "headers": {
        "cf-access-client-id": "${CF_ACCESS_CLIENT_ID}",
        "cf-access-client-secret": "${CF_ACCESS_CLIENT_SECRET}"
      }
    }
  }
}
```

## API Key Resolution

The API key is resolved in this priority order:

1. **CLI flag** `--api-key` (visible in process listings — use with care)
2. **Environment variable** — for a built-in provider, its default env var
   (table above); for a custom provider, only the one named by its
   `api_key_env` (if set)
3. **Config file** `api_keys` map — keyed by the provider slug for a built-in
   provider, by the custom provider name for a custom provider
4. **Ollama** — returns an empty string (no key required)
5. **ChatGPT**: takes no key from any step above, and `--api-key` is an error; the stored sign-in is used
6. **Custom provider without `api_key_env`** — if neither of the above found
   a key, the provider is treated as keyless and gets an empty key (handy for
   local servers such as vLLM or llama.cpp). A custom provider that sets
   `api_key_env` but whose variable is unset still fails with an error.

A custom provider never falls back to the key of its `provider_type`: a
`company-gateway` with `provider_type: openai` and no `api_key_env` does not
receive `OPENAI_API_KEY` or `api_keys.openai`. Give it its own key with
`api_key_env` or `api_keys["company-gateway"]` (the `--setup` screen stores it
there); with neither, it is sent an empty key. A custom entry whose name is itself a built-in name (e.g. `openai`)
keeps the built-in key lookup, except `chatgpt`, which has none.

### Config-level API keys

```json
{
  "api_keys": {
    "openai": "sk-...",
    "anthropic": "sk-ant-..."
  }
}
```

## OpenAI API Styles

The OpenAI provider supports two API transports:

- **Responses API** (`/responses`) — the default for OpenAI's own API. Required
  for GPT-5-series models that reject `max_tokens` on Chat Completions.
- **Chat Completions API** (`/chat/completions`) — the default when a custom
  `base_url` is set, since most OpenAI-compatible gateways implement only this
  endpoint.

Override with `api_style: "responses"` or `api_style: "completions"` on a
custom provider, or set `api_style` on the built-in OpenAI provider to force a
specific transport.

## Prompt caching

zerostack enables prompt caching automatically where the underlying rig provider supports it. The behavior depends on which provider backs the model you choose.

### Automatic — no zerostack action

These providers cache server-side without any markers in the request:

- **OpenAI** — automatic above ~1024 tokens, 50% discount on cached input.
- **ChatGPT subscription**: automatic; zerostack sends a `session-id`, which the backend routes its cache by. It is the id of the conversation zerostack started with and does not change when `/sessions` loads another.
- **Google Gemini 2.5+** — implicit caching, 75% discount.
- **DeepSeek** — automatic, persistent across days, ~90% discount.
- **xAI / Grok** — automatic, 75% discount; benefits from setting an `x-grok-conv-id` header which zerostack does not currently send.
- **Moonshot, Groq (Kimi K2)** — automatic.

For these providers, zerostack passes through to rig without additional configuration.

### Explicitly enabled by zerostack

These providers require `cache_control` markers; zerostack adds them via rig's `.with_prompt_caching()`:

- **Anthropic (direct API)** — marks system prompt, the final tool definition, and the last message. All three breakpoints contribute to cumulative savings as the conversation grows.
- **Claude via OpenRouter** — marks the system prompt only. Anthropic's caching is prefix-based, so the tools array in front of the system block is also captured. For `anthropic/*` model IDs, zerostack also pins `provider.order = ["Anthropic"]` with `allow_fallbacks: true`, because Bedrock and Vertex AI silently drop `cache_control` markers.

### Empirical impact

Measured on Sonnet 4.6, second turn of a tool-heavy session (grep + read across the zerostack repo, ~6k-token system prompt including AGENTS.md and ARCHITECTURE.md):

| Configuration               | turn 2 cost | reduction |
| --------------------------- | ----------: | --------: |
| Baseline (no caching)       |      $0.186 |         — |
| Anthropic + caching         |      $0.024 |      -87% |
| OpenRouter Claude + caching |      $0.026 |      -86% |

Projected monthly cost at 50 such turns per working day: $204 (baseline) → $26 (Anthropic direct) or $29 (OpenRouter Claude). The two cached paths are within ~$3/month of each other.

### Known limitation: OpenRouter does not mark the last message

As of rig 0.38, OpenRouter's `apply_prompt_caching` marks the system message only. The Anthropic provider also marks the last message, which means accumulated tool results from earlier turns continue to be cached as the conversation grows; OpenRouter does not mark this position.

On tool-heavy workloads this manifests as ~2,676 tokens running at full input rate on OpenRouter vs ~4 tokens on Anthropic direct, a gap of ~8% per turn. The bulk of savings comes from caching the system prompt and tools — both paths capture that.

This is an upstream rig limitation, not zerostack-specific.

**Recommendation:** if you happen to have both API keys, Anthropic direct is marginally cheaper. If you don't, OpenRouter Claude with caching captures most of the savings.

## CLI Flags

| Flag                | Env var       | Description                            |
| ------------------- | ------------- | -------------------------------------- |
| `--provider`        | `ZS_PROVIDER` | Provider name                          |
| `--model`           | `ZS_MODEL`    | Model name                             |
| `--quick-model`     | —             | Use a named quick model from config    |
| `--api-key`         | —             | API key (visible in `ps`)              |
| `--login`           | —             | Sign in with ChatGPT (`chatgpt`), then exit |
| `--device-code`     | —             | With `--login`: use a code, not a local browser |
| `--logout`          | —             | Revoke and delete the `chatgpt` sign-in, then exit |
| `--max-tokens`      | —             | Maximum response tokens                |
| `--temperature`     | —             | Model temperature (0.0–2.0)            |
| `--max-agent-turns` | —             | Maximum agent turns per response       |
