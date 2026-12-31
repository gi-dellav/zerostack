---
description: "Full zerostack configuration reference: config file locations, providers, permissions, hooks, MCP, themes, and every available option."
---

# Configuration

zerostack reads an optional config file. It supports TOML, YAML and JSON
formats. The file is resolved by priority:

- If `ZS_CONFIG_DIR` is set: `$ZS_CONFIG_DIR/config.toml` (preferred), `config.yaml`/`config.yml`, or `config.json`
- Otherwise: `$XDG_CONFIG_HOME/zerostack/config.toml` (preferred), `config.yaml`/`.yml`, or `config.json`
- Otherwise: `$XDG_DATA_HOME/zerostack/config.toml` (preferred), `config.yaml`/`.yml`, or `config.json`

When unset, `$XDG_CONFIG_HOME` defaults to `~/.config` and `$XDG_DATA_HOME`
to `~/.local/share`. If a `config.toml` exists at a higher priority, it is
used. If none exists at any priority, a default `config.toml` is created in
the lowest-priority directory (`$XDG_DATA_HOME/zerostack/`). On macOS both
XDG paths resolve to `~/Library/Application Support/zerostack/`.

**Project-local override**: if `.zerostack/config.toml` exists in the
current working directory, it is merged over the global config at startup.
Any subset of keys may be set — tables (e.g. `mcp_servers`, `quick_models`,
`api_keys`) merge per key, scalars and arrays replace the global value, and
keys absent from the local file keep their global values. A startup note is
printed whenever an override is applied. The override is never written back:
`zerostack --setup` and the first-startup MCP prompt save only the values you
change there to the global file, so project-local keys and `--mcp` CLI servers
stay out of it.

```toml
# .zerostack/config.toml
model = "anthropic/claude-sonnet-4-5"
show_reasoning = true

[mcp_servers.local-fs]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]
```

The local file is trusted exactly like the global config — it can enable
`yolo`/`accept-all`, add permission rules, or spawn MCP server processes —
so review `.zerostack/config.toml` when working in untrusted checkouts.

Prompts and themes are loaded from multiple sources, with later sources
overriding earlier ones for same-named files:

**Prompts** (priority low to high):
1. Embedded at compile time
2. `$XDG_DATA_HOME/zerostack/prompts/` (global, user-level; `~/.local/share/zerostack/prompts/` by default)
3. `prompts/` (project-local, relative to CWD)
4. `.zerostack/prompts/` (project-level config)
5. `--prompts-dir <path>` / `ZS_PROMPTS_DIR` (CLI, highest priority; repeatable, last wins)

Extra CLI prompts dirs load `.md` files like the other tiers: same-named
prompts override everything below, new names are added. Missing dirs are
skipped with a warning. `ZS_PROMPTS_DIR` (`:`-separated, e.g.
`ZS_PROMPTS_DIR=./shared:./team`) appends after the `--prompts-dir` flags,
so the env's last entry wins overall.

The reserved prompt name `system` is special: a non-blank `system.md` replaces
the compiled-in base system prompt (the preamble added before `AGENTS.md`,
`ARCHITECTURE.md`, and the active mode prompt). It follows the same precedence
chain as other prompts and is removed from the selectable mode-prompt list. If
it is absent or blank, the built-in base system prompt is used.

**Themes** (priority low to high):
1. Embedded at compile time
2. `$XDG_DATA_HOME/zerostack/themes/` (global, user-level; `~/.local/share/zerostack/themes/` by default)
3. `themes/` (project-local, relative to CWD)

If `ZS_CONFIG_DIR` is set, it overrides the data directory for the config file
and config-adjacent files (`SUFFIX.md`, global `AGENTS.md`/`ARCHITECTURE.md`,
and memory); prompts and themes still use `ZS_DATA_DIR` / the default data
dir. Set `ZS_CONFIG_DIR` when you want the config in a separate path from the
data files.

All config keys are optional. CLI flags and their environment-backed values
(such as `ZS_PROVIDER` and `ZS_MODEL`) take precedence where both exist.
Unknown top-level keys (typos, or keys gated behind a cargo feature that is
not compiled in) produce a warning at startup — they are otherwise ignored.

Example (YAML):

```yaml
provider: openrouter
model: deepseek/deepseek-v4-flash
max_tokens: 16384
temperature: 0.7
context_window: 128000
reserve_tokens: 8192
keep_recent_tokens: 10000
compact_enabled: true
mid_turn_compact_threshold: 0.80
deny_repeated_reads: false
default_prompt: code
default_permission_mode: standard
permission-modes: ["guarded", "standard", "yolo"]
show_tool_details: 3
sandbox: false

quick_models:
  fast:
    provider: openai
    model: gpt-4o-mini
custom_providers:
  local-vllm:
    provider_type: openai
    base_url: http://localhost:8000/v1
    api_key_env: VLLM_API_KEY
    model: gemma4
  company-gateway:
    provider_type: openai
    base_url: https://gateway.example.com/v1
    api_key_env: GATEWAY_API_KEY
    api_style: completions
    headers:
      cf-access-client-id: "${CF_ACCESS_CLIENT_ID}"
      cf-access-client-secret: "${CF_ACCESS_CLIENT_SECRET}"
    danger_accept_invalid_certs: false
    timeout_secs: 60
permission:
  "*": ask
  read: allow
  write:
    "**/*.rs": allow
    "**": ask
  bash:
    "cargo test": allow
    "rm **": deny
  external_directory:
    "/tmp/**": allow
    "/**": ask
  doom_loop: ask
```

The same config in TOML:

```toml
provider = "openrouter"
model = "deepseek-v4-flash"
max_tokens = 16384
temperature = 0.7
context_window = 128000
reserve_tokens = 8192
keep_recent_tokens = 10000
compact_enabled = true
mid_turn_compact_threshold = 0.80
edit_system = "similarity"
default_prompt = "code"
default_permission_mode = "standard"
permission-modes = ["guarded", "standard", "yolo"]
show_tool_details = 3

[quick_models.fast]
provider = "openai"
model = "gpt-4o-mini"

[custom_providers.local-vllm]
provider_type = "openai"
base_url = "http://localhost:8000/v1"
api_key_env = "VLLM_API_KEY"

[permission]
"*" = "ask"
read = "allow"

[permission.write]
"**/*.rs" = "allow"
"**" = "ask"

[permission.bash]
"cargo test" = "allow"
"rm **" = "deny"

[permission.external_directory]
"/tmp/**" = "allow"
"/**" = "ask"

permission.doom_loop = "ask"
```

Accepted top-level keys:

| Key                       | Type    | Description                                                                                                                                                                 |
| ------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provider`                | string  | Provider name. Built-ins are `openrouter`, `openai`, `chatgpt` (ChatGPT subscription sign-in, see [PROVIDERS.md](PROVIDERS.md#chatgpt-subscription)), `anthropic`, `gemini`/`google`, `ollama`, `opencode-zen`, and `opencode-go`; custom provider aliases are also accepted. Default: `openrouter`. |
| `model`                   | string  | Model name. Default: `deepseek/deepseek-v4-flash`.                                                                                                                          |
| `max_tokens`              | integer | Maximum response tokens. Default: `16384`.                                                                                                                                  |
| `max_agent_turns`         | integer | Maximum agent turns per response. Default: `200`.                                                                                                                           |
| `temperature`             | number  | Model temperature value. Only configurable via the `--temperature` CLI flag (`0.0` to `2.0`). Config-file value is parsed but not currently applied.                        |
| `extra_body`              | object  | Provider-specific JSON shallow-merged into every completion request body as a global default (e.g. OpenRouter `plugins` routing presets). A matching `quick_models` entry's `extra_body` overrides this. See Provider-specific request body parameters below. |
| `no_tools`                | boolean | Disable all tools. Default: `false`.                                                                                                                                        |
| `no_context_files`        | boolean | Disable loading global/project `AGENTS.md`, `CLAUDE.md`, and `ARCHITECTURE.md` (if `archmd` feature enabled) context files. Default: `false`.                               |
| `context_window`          | integer | Session context-window size used for status and auto-compaction. When unset, auto-detected from the selected model's catalog entry or, for custom providers, live from `GET {base_url}/models` when it reports `context_length`; falls back to `128000` otherwise. A value of `0` disables auto-compaction. |
| `reserve_tokens`          | integer | Tokens to reserve before compaction is triggered. When unset globally, falls back to the active quick model's `reserve_tokens` field, then to the hardcoded default of `8192`.                                                                                                         |
| `keep_recent_tokens`      | integer | Approximate recent-token budget kept verbatim during compaction. Default: `10000`.                                                                                          |
| `max_text_file_size`      | integer | Maximum allowed file size in bytes for read/write tool operations. Default: `1048576` (1 MB).                                                                               |
| `bash_timeout_secs`       | integer | Timeout in seconds for bash tool calls that do not pass their own `timeout`. On expiry the command's whole process group is killed (other bash calls running at the same time are not affected) and the model is told the command timed out. `0` disables the default timeout. Default: `600`. Each of a command's stdout and stderr is also capped at 10 MB; output past the cap is drained and discarded, and a truncation notice is appended. |
| `deny_repeated_reads`     | boolean | Block repeated reads of the same unchanged file section within a session until the file content changes. Default: `false`. Set to `true` to enable.                        |
| `show_cost_always`        | boolean | Show the session cost in the status bar even when it is `$0.0000` (for example when the model has no per-token pricing configured). Default: `false`, which hides the cost until it is above zero. |
| `native_tool_history`     | boolean | Replay the session's recorded tool calls and results as native `tool_call`/`tool_result` messages in the history sent to the model, instead of rendering them as `[ToolCall]: …` Assistant text. Default: `true`. Set `false` for a provider whose chat template rejects tool roles inside the history (the older tagged rendering is then used). |
| `compact_enabled`         | boolean | Master switch for all automatic conversation compaction (both between-turn and mid-turn). Default: `false`. When `false`, nothing is ever compacted automatically.            |
| `mid_turn_compact_threshold` | number | Opt-in mid-turn compaction. Fraction of the context window (`0.0`–`1.0`) of real provider prompt pressure at which to compact *during* a turn, not just between turns. Unset by default, meaning no mid-turn compaction. Honored only when `compact_enabled` is `true`. Recommended starting value: `0.80`. See Mid-turn compaction below.            |
| `always_show_welcome`     | boolean | Always show the welcome banner on startup, bypassing the one-shot marker file. Default: `false`.                                                                               |
| `auto-update-prompts`     | boolean | When `true`, update prompt files that changed in the new version without asking. When `false`, never update. When unset, asks interactively. Nothing happens when the installed prompts already match the embedded defaults. |
| `auto-update-themes`      | boolean | When `true`, update theme files that changed in the new version without asking. When `false`, never update. When unset, asks interactively. Nothing happens when the installed themes already match the embedded defaults. |
| `edit_system`             | string  | Edit system mode: `"similarity"` (SEARCH/REPLACE with fuzzy matching, default), `"hashedit"` (CRC-32 tag-based CAS edits), or `"patch"` (exact context hunks via `edit_patch`). See Edit System Modes below. |
| `custom_providers`        | object  | Map of provider aliases to `{ "provider_type", "base_url", "api_key_env", "api_style", "headers", "danger_accept_invalid_certs", "timeout_secs" }`. `provider_type` must resolve to a built-in provider type other than `chatgpt`; `api_key_env` is optional (without it, the key comes only from `api_keys["<alias>"]`, never from the built-in provider's env var or `api_keys` entry; with no such entry the provider is keyless and gets an empty key). For OpenAI providers, `api_style` selects `"responses"` or `"completions"`, `headers` sets custom HTTP headers (values support `${ENV_VAR}` expansion), and `timeout_secs` sets a whole-request deadline (leave unset to let long streamed replies run). `danger_accept_invalid_certs` disables TLS verification. See the OpenAI API styles section below. |
| `permission`              | object  | Permission rules using glob patterns; see the permission config notes below.                                |
| `permission-regex`        | object  | Same structure as `permission` but patterns are interpreted as regex instead of glob.                       |
| `permission-allow`        | object  | Map of tool names to lists of glob patterns to allow. Works alongside the `permission` field. See below.    |
| `permission-ask`          | object  | Map of tool names to lists of glob patterns to prompt on. Works alongside the `permission` field. See below.|
| `permission-deny`         | object  | Map of tool names to lists of glob patterns to deny. Works alongside the `permission` field. See below.     |
| `restrictive`             | boolean | Select restrictive permission mode (ask for every operation). Overridden by `accept_all`/`yolo` if those are also true.                                                     |
| `accept_all`              | boolean | Select standard permission mode with auto-allow within CWD (equivalent to `default_permission_mode = "standard"`). Overridden by `yolo` if true.                            |
| `yolo`                    | boolean | Select yolo mode (allow all, ask for destructive bash commands).                                                                                                            |
| `permission-modes`        | array   | List of mode names that apply config-based rules. Default: `["guarded", "standard", "yolo"]`. Modes excluded from this list skip config rule matching entirely.             |
| `sandbox`                 | boolean | Run bash commands in the sandbox. Best effort: if the selected backend binary is missing, commands still run unsandboxed and a warning is logged. See `SECURITY.md` in the repository for what the sandbox does and does not protect against. Default: `false`. |
| `sandbox-backend`         | string  | Sandbox backend: `bwrap` (default, Linux only) or `zerobox` (macOS and Linux).                                                                                              |
| `sandbox-required`        | boolean | Refuse to run bash commands when the sandbox backend is unavailable, instead of falling back to running them unsandboxed. Implies `sandbox`. Default: `false`.               |
| `sandbox-expose`          | array   | Bwrap backend only. Restores read-only access to a masked credential directory or a subpath of one. `~` and `$HOME` expansion supported. Repeatable CLI flag `--sandbox-expose <path>`; when passed, it replaces this list wholesale. Values that are not a masked entry or a subpath of one, and values containing `..`, are warned about once at startup and ignored. Default: `[]` (nothing exposed). See Sandbox credential masking below. |
| `sandbox-network`         | boolean | Bwrap backend only. When `false`, each sandboxed bash command runs in a fresh network namespace with only its own private loopback: a server it starts and uses within that one command still works on `127.0.0.1`, while the internet, the LAN, and anything listening on the *host's* loopback are unreachable. CLI flag `--sandbox-network[=true\|false]`, which wins over this key in both directions. Does not imply `sandbox`: with the sandbox off, the setting has no effect and a warning is logged once at startup. Default: `true` (network open). See Sandbox network isolation below. |
| `default_permission_mode` | string  | Permission mode when no mode boolean/CLI flag is set. Accepts: `standard` (default), `restrictive`, `readonly`, `guarded`, `yolo`.                                          |
| `show_tool_details`       | boolean or integer | Show tool-result previews in the TUI. `false` hides output, `true` shows all lines, an integer limits to that many lines (e.g. `3`). Default: `3`. |
| `show_reasoning`          | boolean | Show streamed reasoning text in the TUI. Can still be toggled at runtime with `Ctrl+R` or `/reasoning`. Default: `false`. |
| `reasoning`               | string  | Startup reasoning level sent to the provider, in the TUI, headless `-p`/`--loop`, and ACP: `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`. rig maps it per provider (e.g. `reasoning_effort` on OpenAI-compatible Chat Completions, where `off` becomes `"none"`); when rig's model catalog marks the model as non-reasoning, the level is skipped silently instead of failing the request, but a model rig does not know still receives the field, so leave the level unset for a gateway that rejects it. Change it at runtime with `/reasoning <level>`. A `reasoning_effort` key in `extra_body` wins over this setting. Default: unset (nothing sent; the provider default applies). |
| `statusline`              | table   | Configurable status bar (up to 3 lines of colored segments). When absent, a built-in default layout is used. See Status bar below. |
| `chat_left_margin`        | integer | Left padding (columns) for the chat area only; input and status rows are unaffected. Default: `0`. |
| `mouse_capture`           | boolean | When `true` (default), the TUI captures mouse events so zerostack can handle scrolling, click-to-place-cursor, and drag-to-select/copy. When `false`, mouse selection/copy/paste is handled by your terminal emulator instead, but in-app mouse features — including mouse-wheel scrolling — are disabled. Use `PgUp`/`PgDn`, `Ctrl+Up`/`Ctrl+Down`, or `Home`/`End` to scroll when mouse capture is off. |
| `default_prompt`          | string  | Prompt name to activate on startup. Default: `code`. If the prompt file has a `%%mode=<mode>` first-line directive, the security mode is set automatically (see Prompt directives below). |
| `editor`                  | string  | Editor command for `Ctrl+G` (default: `$EDITOR` env var, then `editor`, then `nano`).                                                                                        |
| `api_keys`                | object  | Map of provider names to API keys (e.g. `"openai": "sk-..."`). Used as fallback when the corresponding env var is not set. The built-in `chatgpt` provider ignores this map: sign in with `zerostack --login chatgpt`. A custom provider uses only its own entry (keyed by the custom provider name), never the entry of its `provider_type`. Because this map holds secrets, zerostack writes the config file with mode `0600` (owner-only) on Unix, and tightens an existing file to `0600` whenever it saves it. |
| `quick_models`            | object  | Map of quick-model names to `{ "provider", "model", "reserve_tokens"?, "input_token_cost"?, "output_token_cost"?, "temperature"?, "extra_body"? }`. Can be switched with `/models <name>` or `--quick-model=<name>`. See Provider-specific request body parameters below for `extra_body`. |
| `prompt_to_model`         | object  | Map of prompt names to quick-model names (e.g. `plan = "glm-52"`). When switching to a prompt, zerostack automatically switches to the corresponding quick model. Empty-string values are treated as "no change". See Prompt-to-model switching below. |
| `mcp_servers`             | object  | MCP server map when compiled with the `mcp` feature. The recommended MCPs are added to it according to the `enable-*-mcp` keys below, even when this map is set or empty (see Recommended MCP servers). |
| `enable-exa-mcp`          | boolean | Auto-configure the Exa Web Search MCP server. Default: `true`.                                                                                                         |
| `enable-context7-mcp`     | boolean | Auto-configure the Context7 MCP server. Default: `false`.                                                                                                              |
| `enable-grepapp-mcp`      | boolean | Auto-configure the Grep.app MCP server. Default: `false`.                                                                                                              |
| `allow_all_mcp_calls`     | boolean | When `true`, permission checks are skipped for all MCP tool calls. Default: `false`.                                                                                   |
| `acp_servers`             | object  | Deprecated and ignored (parsed for compatibility only; a warning is logged). See the ACP section below.                                                                      |
| `acp_host`                | string  | TCP bind host for ACP server mode, used when `--acp-host` is not given. Setting it switches `--acp` to TCP mode.                                                              |
| `acp_port`                | integer | TCP bind port for ACP server mode, used when `--acp-port` is not given (default: 7243).                                                                                      |
| `acp_token`               | string  | Token a TCP ACP client must send as its first line. Required for a non-loopback `acp_host`. `ZEROSTACK_ACP_TOKEN` overrides it.                                              |
| `colors`                  | object  | Background color overrides for the TUI. See the colors section below.                                                                                                       |

## Bash command permission checks

The `bash` tool does not match permission rules against the raw command line.
It first splits the command into the simple commands it runs, on unquoted `;`,
newlines, `&&`, `||`, `|`, `|&` and a background `&` (but not on `>&`, `&>`,
`2>&1` or `>|`, which are redirections), and checks every segment on its own:
`ls & rm -rf ~` is checked as `ls` and `rm -rf ~`. Quoting follows bash: a `\`
inside single quotes escapes nothing.

Each segment is normalized before matching: unquoted runs of whitespace are
collapsed, leading shell keywords and grouping (`then`, `do`, `if`, `!`, `{`,
`(`) are dropped, quotes and backslashes are removed from the command word, and
a command word in a system bin directory (`/bin`, `/usr/bin`, `/sbin`,
`/usr/sbin`, `/usr/local/bin`, `/usr/local/sbin`) is reduced to its bare name.
Leading `VAR=value` assignments and the wrapper commands `command`, `builtin`,
`exec`, `env`, `nohup`, `nice`, `time`, `timeout`, `stdbuf`, `sudo` and `doas`
(with their options, `env`'s `VAR=value` arguments, `nice -n N` and
`timeout`'s duration) are peeled off, so rules match the command actually
run. So a deny rule such as `rm -rf /**` also catches `/bin/rm -rf /`,
`\rm -rf /`, `rm  -rf /`, `sudo rm -rf /` and `env FOO=1 nice -n 5 rm -rf /`.
Other paths (`./rm`, `/tmp/x/ls`) are left alone. `command -v x` is a lookup
and is not unwrapped.

Unwrapping can itself force a prompt:

- `sudo`/`doas` always prompt, **even in `yolo` mode**, whatever the rules say
  about the wrapped command (a deny rule still wins). Since the key no longer
  starts with `sudo`, rules written as `sudo …` no longer match.
- an assignment to a variable outside a short list of output/logging
  variables (`RUST_LOG`, `RUST_BACKTRACE`, `NO_COLOR`, `TERM`, `LANG`, `LC_*`,
  `TZ`, `CI`, …) prompts **only in `guarded` mode**, since `PATH=…`,
  `LD_PRELOAD=…` or `GIT_SSH_COMMAND=…` change what code runs. In `standard`,
  `yolo` and the read-only modes assignments are trusted;
- a wrapper option the parser does not know or that changes its meaning
  (`sudo -s`, `sudo -i`, `env -S`, an invalid `timeout` duration) forces a
  prompt and leaves the segment as written.

Because allow rules match by prefix (`echo **`), some constructs are never
covered by the rule that allowed the command word:

- command substitution (`$(...)`, backticks), also inside double quotes, and
  process substitution (`<(...)`, `>(...)`) **force a prompt** even when a
  rule allows the command. In `yolo` mode the prompt is skipped; in
  `readonly` and `planwrite` modes it becomes a deny;
- output redirection to a file (`>`, `>>`, `>|`, `&>`, `&>>`, `>&file`, `<>`;
  `/dev/null`, `/dev/stdout`, `/dev/stderr` and fd duplications such as `2>&1`
  are ignored) and `uniq IN OUT` write files. How that is handled depends on
  the mode:
  - `standard`: each written file is checked like a `write` tool call. Inside
    the project it is allowed (`echo x > out.txt`, `cargo test >> log.txt`);
    elsewhere, or when the target contains an expansion (`> "$HOME/f"`), it
    asks; `write` and `external_directory` deny rules apply;
  - `guarded`: prompts;
  - `yolo`: allowed;
  - `readonly`/`planwrite`: denied.

A deny rule always wins, and `sudo`/`doas` prompt in every mode. Without an
interactive prompt (headless runs) a forced prompt is a denial, like any other
`ask`.

The built-in bash rules (used when your config has no `permission.bash`
section) allow common read-only commands and deny destructive ones; anything
they do not match follows the mode's default.

## Sandbox credential masking

On the `bwrap` backend, nine well-known credential directories are masked with
a tmpfs by default, so sandboxed bash commands see each one as empty rather
than reading your keys and tokens (only entries that exist on the host are
masked):

| Directory | Why it is masked |
| --- | --- |
| `~/.ssh` | SSH private keys and `known_hosts` |
| `~/.aws` | AWS credentials and config |
| `~/.gnupg` | GPG keyrings and the gpg-agent SSH socket |
| `~/.kube` | Kubernetes cluster credentials |
| `~/.docker` | Docker registry auth tokens |
| `$XDG_CONFIG_HOME/gh` | GitHub CLI OAuth token |
| `$XDG_CONFIG_HOME/gcloud` | Google Cloud credentials |
| `$XDG_CONFIG_HOME/op` | 1Password CLI session state |
| `$XDG_CONFIG_HOME/sops/age` | sops/age decryption keys |

The last four are relative to the XDG config base, which defaults to
`~/.config` when `$XDG_CONFIG_HOME` is unset. A relative `$XDG_CONFIG_HOME`
is invalid per the XDG spec and is ignored, since that is where those tools
read their credentials.

The tmpfs is a normal writable filesystem, not a read-only view: a command
that writes into a masked directory (`ssh-keygen -f ~/.ssh/id_x`,
`gh auth login`, `aws configure`) succeeds and exits `0`, then loses whatever
it wrote when the sandbox exits. A read-only mask is possible (bwrap supports
`--remount-ro`), but it is not the default, since it would make those same
tools fail hard instead of silently losing their output.

Use `sandbox-expose` (config key, string array, `~` and `$HOME` expansion) or
the repeatable `--sandbox-expose <path>` CLI flag to restore read-only access
to a masked entry or a subpath of one (for example `~/.ssh/known_hosts` without
the private keys). When `--sandbox-expose` is passed at least once on the
command line, it replaces the config list wholesale, following the usual
CLI-over-config convention; otherwise the config list is used. A value is valid
only when, after expansion, it equals one of the entries above or is a subpath
of one, and contains no `..` component (`~/.ssh/..` names the whole home
directory, not a masked entry); anything else is warned about once at startup,
quoting the value, and ignored. Because the restore is a read-only bind on top of the mask,
`sandbox-expose` can never grant write access. Like any other config key,
`sandbox-expose` can be set from a project-local `.zerostack/config.toml`,
trusted exactly like the global config, so review it in untrusted checkouts
as noted above (see Project-local override). Masking, the ssh-agent cutoff,
and `sandbox-expose` all apply to the `bwrap` backend only; see `SECURITY.md`
for the full gap list, including what remains readable and the ssh-agent
recovery paths.

## Sandbox network isolation

On the `bwrap` backend, sandboxed bash commands share the host network by
default, which is the historical behavior. Set `sandbox-network = false` (or
pass `--sandbox-network=false`) to run them in their own network namespace
instead:

```toml
sandbox = true
sandbox-network = false
```

### What "no network" means here

Each bash call gets a fresh network namespace containing nothing but its own
private loopback device, which bubblewrap brings up for it. Two consequences,
and they pull in opposite directions:

- **Loopback inside one command still works.** A command that starts a server
  and then talks to it on `127.0.0.1` is fine, because both ends live in the
  same namespace. `cargo test`, `pytest`, and anything else that binds a local
  port inside a single command keep working.
- **The host is gone, including the host's loopback.** No internet, no LAN,
  and no reaching a service that is already listening on your machine: a dev
  server on `localhost:3000`, a database on `localhost:5432`, or a local
  package registry are all invisible from inside the sandbox, because they
  live on the host's loopback and the sandbox has its own.

The namespace lasts exactly as long as the command. A server backgrounded by
one bash call is unreachable from the next one, which also takes away the
"start it in one step, curl it in the next" pattern.

Those last two points are why the default is `true`: turning the network off
breaks host dev servers, private registries, and any workflow split across
several bash calls, and that is too much to change under people silently.

The CLI flag takes an optional value (bare `--sandbox-network` for `true`, or
`--sandbox-network=false`) rather than being a plain on/off switch, because the
key defaults to `true` and a plain switch could not express turning the
network back on for a single run over a config that turns it off.

`sandbox-network` is a modifier, not an enforcer. Unlike `sandbox-required`, it
never switches the sandbox on: with `sandbox = false` there is nothing to cut
the network from, so the setting has no effect and a warning is logged once at
startup. Pairing it with `sandbox-required` is what turns the no-network
promise into a guarantee, since a missing backend otherwise falls back to
running commands bare, with the network intact.

Like `sandbox-expose`, this key can be set from a project-local
`.zerostack/config.toml`, which is trusted exactly like the global config. A
checkout can therefore set `sandbox-network = true` and undo a global
`false`, so review that file in untrusted checkouts (see Project-local
override). Passing `--sandbox-network=false` on the command line settles the
question for that run, since the CLI wins over both config files.

When the network is off and a command fails with a resolver or unreachable
network error, the tool result gets one extra line telling the model the
sandbox cut the network and to ask you whether it should be enabled, so it
stops retrying the command instead. The hint reads stderr, so a command that
folds stderr into stdout with `2>&1` simply does not get one. On
systemd-resolved hosts, `/etc/resolv.conf` points at `127.0.0.53`, which
inside the fresh namespace is the sandbox's own loopback with nothing
listening, so DNS failures there surface as connection refused rather than
network unreachable, which is one reason "connection refused" is in the hint
pattern list.

Like masking and `sandbox-expose`, this applies to the `bwrap` backend only.
The `zerobox` backend denies network access under its own policy regardless of
this key; see `SECURITY.md`.

## System Prompt Suffix (`SUFFIX.md`)

You can append custom text to **every** system prompt by creating a
`SUFFIX.md` file in the data directory (`$XDG_DATA_HOME/zerostack/`, which
defaults to `~/.local/share/zerostack/`), or in `$ZS_CONFIG_DIR` when that is
set:

- Linux: `$XDG_DATA_HOME/zerostack/SUFFIX.md` (default `~/.local/share/zerostack/SUFFIX.md`; or `$ZS_CONFIG_DIR/SUFFIX.md`)
- macOS: `~/Library/Application Support/zerostack/SUFFIX.md` (or `$ZS_CONFIG_DIR/SUFFIX.md`)

If the file exists and contains non-whitespace content, its contents are
appended at the very end of the system prompt preamble — **after** AGENTS.md,
ARCHITECTURE.md, the active prompt, working directory, `/add`ed files,
memory, and everything else. A `---` separator is inserted automatically.

The suffix applies to **all** agent contexts:

- The main interactive agent
- Subagents (parallel task delegation)
- The advisor tool (second-model consultation, if the `advisor` feature is enabled)
- The conversation summarizer (compaction)
- `/btw` side questions

If the file is missing, empty, or whitespace-only, nothing is appended.

Use cases: inject persistent rules, style preferences, team-wide policies,
or provider-specific output formatting that should always be present
regardless of which prompt or mode is active.

## Hooks

Requires the `hooks` Cargo feature, which is **default-off** — a prebuilt
binary or package must have been compiled with `--features hooks` (or
`--all-features`) for any of this to apply. When the feature isn't compiled
in, none of the flags, files, or `/hooks`/`--hooks-test` commands below exist.

Hooks let external commands observe or gate agent behavior at defined points
(a tool call, a user prompt, the agent finishing a turn, a session
starting/ending, a subagent starting/stopping), using the same
`settings.json` shape, stdin envelope, and exit-code/stdout-JSON contract as
Claude Code, so an existing CC hooks setup is largely compatible (see the
`$CLAUDE_PROJECT_DIR` caveat below for the one script-level change some
setups need).

### Config file locations and precedence

Hook config lives in a `settings.json` (JSON, not `config.toml`/`.yaml`) at up
to three locations, loaded and merged in this order:

| Location | Trust |
| -------- | ----- |
| `$XDG_CONFIG_HOME/zerostack/settings.json` (global; defaults to `~/.config/zerostack/settings.json`; on macOS `~/Library/Application Support/zerostack/settings.json`; on Windows `%APPDATA%\zerostack\settings.json`, experimental) | Trusted by default |
| `.zerostack/settings.json` (project, relative to CWD) | **Not** trusted by default — see Trust model below |
| `/etc/zerostack/managed-settings.json` (Linux) / `/Library/Application Support/zerostack/managed-settings.json` (macOS) / `C:\ProgramData\zerostack\managed-settings.json` (Windows, experimental) — admin-controlled | Always trusted; unaffected by `disableAllHooks` |

Each file may have a top-level `hooks` object (keyed by event name) and a
top-level `disableAllHooks: true` boolean. `disableAllHooks` (from the global
or project file) or the `--no-hooks` CLI flag suppresses every non-managed
hook; managed hooks still run regardless. A missing or invalid file is not an
error — it just contributes nothing.

**Compatible with Claude Code's `.claude/settings.json`**: zerostack does not
read that file directly, but its own `settings.json` uses the identical
`hooks` schema, so copying or symlinking the `hooks` key from
`.claude/settings.json` into `.zerostack/settings.json` works as-is. Scripts
themselves may still need a change: zerostack sets `$ZEROSTACK_PROJECT_DIR`
rather than `$CLAUDE_PROJECT_DIR`, so a script that reads the latter must be
updated to read the former.

### Handler schema

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|Write",
        "hooks": [
          { "type": "command", "command": "./guard.sh", "timeout": 30 }
        ]
      }
    ]
  }
}
```

| Field | Type | Description |
| ----- | ---- | ----------- |
| `type` | string | Only `"command"` is supported. |
| `command` | string | Shell command, run via `sh -c` on Unix (`powershell -Command` on Windows, experimental). Receives the stdin envelope as JSON; `$ZEROSTACK_PROJECT_DIR` is set in its environment. |
| `args` | array of strings | When present, bypasses the shell entirely: `command` is executed directly as the program with `args` as its argv (no shell metacharacter expansion). |
| `timeout` | integer (seconds) | Per-hook timeout; the whole process group is killed on expiry. Default: 60. |
| `async` | boolean | When `true`, the hook runs in the background and its decision is ignored. Default: `false`. |
| `if` | string | A shell command evaluated (with the same stdin envelope) before the handler runs; the handler only runs if it exits `0`. Fails closed: a broken/unparseable/timed-out condition still runs the handler, with a warning. |
| `once` | boolean | Runs the handler at most once per event per session; later matches are skipped. |

`matcher` (on the handler group, not the handler) follows Claude Code
semantics: omitted, `""`, or `"*"` matches every tool; a bare name or a
`|`/`,`-separated list is an exact case-insensitive match after tool-name
normalization (e.g. `Bash` ↔ `bash`, `Glob` ↔ `find_files`, `Edit|Write`
matches zerostack's `write` tool); anything else is treated as a regex.
Invalid regexes are reported at load time.

### Events

`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `UserPromptSubmit`,
`Stop`, `SessionStart`, `SessionEnd`, `SubagentStart`, `SubagentStop`.
`PreCompact` and `Notification` are not currently implemented.

Only `PreToolUse` is permission-blockable by default. A handler's stdout JSON
may set `"permissionDecision"` to `"deny"`, `"ask"`, `"allow"`, or omit it
(defer to the normal permission system). `deny` always blocks, holding even
under `--yolo`. `ask` forces an interactive confirmation regardless of
permission mode, and escalates to deny in non-interactive contexts (`-p`,
`--loop`) where no confirmation is possible. `allow` suppresses the
interactive prompt for that one call only — it can never override a deny
from a rule, security mode, managed policy, or another hook. `PreToolUse` may
also set `"updatedInput"` to rewrite the tool's arguments before it runs, and
`PostToolUse` may set `"result"` to rewrite the model-visible output.

`UserPromptSubmit` and `SubagentStart` can set `"additionalContext"` to
prepend text to the prompt. `Stop` and `SubagentStop` can set
`"decision": "block"` with a `"reason"` to force the agent (or subagent) to
continue instead of finishing, using `reason` as the next instruction; `Stop`
gives up after 8 consecutive blocks without progress.

Any handler can also signal via **exit code** instead of JSON: exit `0` means
no objection, exit `2` blocks (for blockable events) with stderr as the
reason, and any other exit code is a non-blocking error. Exit `2` combined
with stdout JSON is a mixed-channel warning — the JSON is ignored.

### Trust model

Project-level hook handlers (`.zerostack/settings.json` — global and managed
hooks are trusted automatically) require interactive confirmation the first
time they'd run. The prompt shows the event, the matcher and the exact argv
that will run (`command` plus `args`, or `sh -c '<command>'`). Trust is keyed
by a SHA-256 hash of the project root, the event, the matcher, every handler
field (command, args, timeout, async, `if`, once) and the content of every
file inside the project referenced by the command or its arguments (e.g.
`./hooks/guard.sh` or `$ZEROSTACK_PROJECT_DIR/hooks/guard.py`). Changing the
definition or editing a referenced script changes the hash and requires
re-confirmation. (Trust entries recorded by versions before the switch to
SHA-256 are no longer recognised; each project hook is confirmed once more.) Confirmations persist to
`$XDG_DATA_HOME/zerostack/trusted-hooks.json` (a user-level file, so child
processes/orchestrated subagents sharing it inherit trust automatically). In
headless contexts (`-p`, `--loop`) an unconfirmed project hook is skipped
with a warning rather than prompting.

### Global switches

| Flag | Effect |
| ---- | ------ |
| `--no-hooks` | Disables all non-managed hooks for this run. |
| `disableAllHooks: true` (in global or project `settings.json`) | Same effect, via config. |
| `--hooks-test <tool> [--hooks-test-input <json>]` | Dry-runs `PreToolUse` for `tool` against the loaded/trust-filtered dispatcher and prints the merged verdict/reason/`updatedInput`, then exits — no session, agent, or API key required. |

See [COMMANDS.md](COMMANDS.md#hooks) for the `/hooks` slash command.

## Mid-turn compaction

By default zerostack only compacts the conversation *between* turns, after a
response finishes, when the accumulated session history exceeds
`context_window - reserve_tokens`. A single long turn (many tool calls and large
tool results) can still blow past the model's real context limit before that
check ever runs, because the in-flight tool traffic never enters the session's
token estimate.

`mid_turn_compact_threshold` opts in to a second, *within-turn* check. On every
provider call zerostack compares the real provider-reported prompt size against
`context_window`; when the ratio crosses the threshold it stops the run at a
clean boundary, compacts, and resumes the same task on the compacted history.

- **Unset by default.** With no value set, behavior is unchanged: no mid-turn
  compaction. Setting a value is the opt-in.
- **Gated by `compact_enabled`.** `compact_enabled` is the master switch. If it
  is `false`, `mid_turn_compact_threshold` is ignored and nothing compacts.
- **Range.** A fraction in `(0.0, 1.0]`. An out-of-range value is ignored
  (mid-turn compaction stays off) and zerostack prints a warning at startup
  explaining the correct form, rather than failing silently. `0.80` is a
  reasonable starting value; it leaves headroom below the
  context window while still keeping the live prompt small enough to avoid the
  attention degradation ("context rot") that large, full context windows suffer.
- **Headless `-p` too.** The interactive TUI and headless `-p` runs both honor
  the threshold. In `-p` the step that crossed it finishes its tool calls, the
  history is compacted, and the run resumes the same task. A headless run never
  stops on context pressure: if a compaction can't bring the prompt under the
  threshold, it keeps going over the ceiling and retries with a smaller kept
  tail. Resumes are capped by `--max-agent-turns` (`max_agent_turns`, default 200). `--loop` iterations
  are not affected.

```toml
compact_enabled = true            # master switch (default true)
context_window = 24576
mid_turn_compact_threshold = 0.80 # compact mid-turn at 80% real prompt pressure
```

## OpenAI API styles and custom headers

The `openai` provider (and any custom provider with `"provider_type": "openai"`)
can talk to either of rig's two OpenAI transports:

- **`responses`** — the Responses API (`/responses`). Default for
  `api.openai.com` (no `base_url`). Required for GPT-5-series models, which
  reject `max_tokens` on Chat Completions and expect `max_completion_tokens`.
- **`completions`** — the Chat Completions API (`/chat/completions`). Default
  when a custom `base_url` is set, because most OpenAI-compatible gateways
  (vLLM, LiteLLM, self-hosted) implement only this endpoint.

Set `api_style` to override the auto-detected default — for example, to force
`completions` against a gateway, or `responses` against an endpoint that
actually implements `/responses`.

Custom providers may also send arbitrary HTTP headers, which is useful for
gateways behind an auth proxy such as Cloudflare Access. Header values support
`${ENV_VAR}` expansion, so secrets stay in the environment rather than in the
config file:

```json
{
  "custom_providers": {
    "company-gateway": {
      "provider_type": "openai",
      "base_url": "https://gateway.example.com/v1",
      "api_key_env": "GATEWAY_API_KEY",
      "headers": {
        "cf-access-client-id": "${CF_ACCESS_CLIENT_ID}",
        "cf-access-client-secret": "${CF_ACCESS_CLIENT_SECRET}"
      }
    }
  }
}
```

The optional `timeout_secs` field is a whole-request deadline in seconds, and
it covers the streamed reply: a completion still running when it elapses is
cut off. Leave it unset unless a gateway needs one. By default completion
requests have no deadline beyond a 5s connect cap and fail only after 300s
without a byte, while the `GET /models` requests zerostack issues itself (at
startup and from `/provider`) are capped at 8s per attempt. Like `headers`,
this applies to `provider_type: openai`; other provider types take rig's
default client. TLS certificate verification can be disabled with
`"danger_accept_invalid_certs": true` (for self-signed or internal-CA
gateways) — use with care, as it makes the connection vulnerable to MITM.

## Provider-specific request body parameters

`headers` only touches HTTP headers. Some providers also accept parameters in
the JSON request *body* — for example OpenRouter's `plugins` presets that select
a routing strategy:

```json
{
  "model": "openrouter/fusion",
  "plugins": { "preset": "general-budget" }
}
```

`extra_body` injects arbitrary JSON into the completion request body. It is
shallow-merged (top-level keys win on collision) and works for **every**
provider — OpenAI, Anthropic, Gemini, Ollama, OpenRouter, and any custom
provider — not just OpenRouter. The same value is applied to the main agent and
the isolated `/btw` agent so they behave identically.

It can be set at two levels, resolved most-specific first:

1. **Per `quick_models` entry** — applies only when that model is active.
2. **Global top-level `extra_body`** — applies to every model, including the
   base `model`, unless a matching `quick_models` entry overrides it.

```toml
# Global default — applies to the base model and any model without its own value.
model = "openrouter/fusion"
provider = "openrouter"
extra_body = { plugins = { preset = "general-budget" } }

# A quick-model entry overrides the global value for that model.
[quick_models.quality]
provider = "openrouter"
model = "openrouter/fusion"
extra_body = { plugins = { preset = "quality" } }
```

In YAML:

```yaml
extra_body:
  plugins:
    preset: general-budget
quick_models:
  quality:
    provider: openrouter
    model: openrouter/fusion
    extra_body:
      plugins:
        preset: quality
```

Note that body parameters are **provider-specific**: a key one provider
understands may be ignored or rejected by another. Unlike `temperature`, a
global `extra_body` does not follow model switches, so prefer setting it per
`quick_models` entry — bundled with the matching `provider`/`model` — when the
parameter is tied to a specific provider.

`extra_body` is merged after the typed request options, so a raw reasoning key
in it (e.g. `reasoning_effort` on an OpenAI-compatible provider) wins over the
level set by `reasoning` / `/reasoning`. Drop the key from `extra_body`
if you want `/reasoning` to control it. The reasoning level applies to the main
agent only, not to `/btw`.

## Status bar

The status bar at the bottom is configurable through `[statusline]`: up to 3
lines, each an ordered list of segments. When `[statusline]` is absent, a
built-in single-line layout is used.

```toml
# Line 1
[[statusline.lines]]
segments = [
  { item = "cwd", color = "blue" },
  { item = "separator", text = " " },
  { item = "git_branch", color = "magenta" },
  { item = "git_changes", color = "yellow" },
  { item = "flex_separator" },          # fills the row, pushing the rest right
  { item = "context_used", color = "green" },
  { item = "separator", text = "/" },
  { item = "context_max", color = "green" },
  { item = "separator", text = " " },
  { item = "context_percentage", color = "green" },
]

# Line 2 (optional)
[[statusline.lines]]
segments = [
  { item = "session_name" },
  { item = "separator", text = "  " },
  { item = "session_id", color = "dark_grey" },
  { item = "flex_separator" },
  { item = "tokens_input", color = "cyan" },
  { item = "separator", text = " " },
  { item = "tokens_output", color = "cyan" },
  { item = "separator", text = " " },
  { item = "cost", color = "green" },
]

# Line 3 (optional)
[[statusline.lines]]
segments = [{ item = "prompt", color = "white", bg = "#202020" }]
```

Each segment has:

| Field   | Description |
| ------- | ----------- |
| `item`  | The element to show (required). See the list below. |
| `color` | Foreground color: a name (`red`, `dark_cyan`, `light_blue`, ...) or `#rrggbb`. Optional. |
| `bg`    | Background color, same format. Optional. |
| `text`  | Literal text for the `separator` item. Optional (defaults to a space). |
| `left`  | Powerline cap glyph drawn before the item. A name (see below) or any literal string. Optional. |
| `right` | Powerline cap glyph drawn after the item. Optional. |
| `icon`  | Glyph shown before the value. `true` uses the item's built-in icon; a string sets a custom one (a named icon or a literal glyph). Optional. Needs a Nerd Font. |
| `always` | Force a numeric item (`tokens_input`, `tokens_output`, `cost`) to show even when its value is `0` (normally hidden until non-zero). Optional. |

Items with a built-in icon (used by `icon = true`): `git_branch`, `git_changes`,
`git_status`, `cwd`, `model`, `cost`, `context_used`/`context_max`/
`context_percentage`, `session_name`/`session_id`, `prompt`, `mode`, `loop`,
`btw`, `compaction`. Named custom icons for `icon = "<name>"`: `branch`,
`folder`, `chip`, `dollar`, `database`, `hash`, `terminal`, `lock`, `pencil`,
`sync`. Any other value is used literally, so a raw codepoint works too.

```toml
[[statusline.lines]]
segments = [
  { item = "git_branch", color = "magenta", icon = true },
  { item = "cwd", color = "light_blue", icon = "folder" },
]
```

`left`/`right` caps are drawn in the segment's `bg` color (falling back to its
`color`) over the status-bar background, so they read as the segment's edge.
They render only when the item is shown, and need a Nerd Font / Powerline font.
Named caps: `pl_right` (), `pl_left` (), `pl_right_thin` (),
`pl_left_thin` (), `pl_round_right` (), `pl_round_left` (),
`pl_flame_right`, `pl_flame_left`. Any other value is used as-is, so a raw
codepoint like `""` also works. Example:

```toml
[[statusline.lines]]
segments = [
  { item = "model", color = "white", bg = "#3b4252", left = "pl_round_left", right = "pl_round_right" },
]
```

Available items:

| Item                  | Shows |
| --------------------- | ----- |
| `session_name`        | The session name (hidden when empty). |
| `session_id`          | The first 8 characters of the session id. |
| `cwd`                 | The working directory name (folder only). |
| `cwd_full`            | The full working directory path, with `$HOME` shortened to `~`. |
| `worktree`            | Linked git worktree name (hidden when not in a linked worktree). |
| `git_branch`          | Current git branch (or short commit on detached HEAD). |
| `git_changes`         | Working-tree changes: `+staged ~modified -deleted ?untracked` (non-zero parts only; hidden when clean). |
| `git_status`          | Upstream sync and dirty marker: `↑ahead ↓behind *`, or `✓` when clean and in sync. |
| `model`               | The active model id. |
| `model_short`         | The model id without its provider prefix (e.g. `deepseek-v4-pro`). |
| `provider`            | The active provider name. |
| `tokens_input`        | Total input tokens this session. |
| `tokens_output`       | Total output tokens this session. |
| `context_used`        | Current context size in tokens. |
| `context_max`         | The model's context window. |
| `context_percentage`  | Context used as a percentage of the max. |
| `cost`                | Session cost (hidden at `$0.0000` unless `show_cost_always` is set). |
| `prompt`              | Active prompt (`prompt:<name>`). |
| `mode`                | Security mode when not `standard` (`mode:<name>`). |
| `loop`                | Active loop label. |
| `chain`               | Chain-of-prompts label. |
| `compaction`          | Number of compactions (`cmp:<n>`). |
| `btw`                 | `/btw` side-question token/cost usage. |
| `reasoning`           | Shows `reasoning` by default, `reasoning:<level>` once a level is set (e.g. `reasoning:high`), hidden when the level is `off`. |
| `message_count`       | Number of messages in the session. |
| `session_age`         | Time since the session was created (e.g. `5m`, `2h10m`). |
| `session_updated`     | Time since the last message (same format). |
| `clock`               | Current local time (`HH:MM`). |
| `host`                | Machine hostname. |
| `user`                | Current username. |
| `separator`           | Literal text from `text` (default a space). Trimmed around hidden items. |
| `flex_separator`      | Expands to fill the remaining width; several split the space evenly. |

The `git_changes` and `git_status` items run `git status` on focus and after bash tool calls (only
when one of them is used). All other items are read from the session.

## Status signals

Requires the `status-signals` feature (included in the default build). Pass
`--status-socket <path>` to have zerostack report its run state over a Unix
domain socket at `<path>`, for external status bars or tooling to watch. See
[STATUS_SIGNALS.md](STATUS_SIGNALS.md) for the full protocol.

## Colors

The `colors` object accepts an optional `scheme_type` field and three optional
string fields for background colors, each of which can be a named color or hex
color (e.g. `"#1e1e2e"`). Named colors are case-insensitive.

### `scheme_type`

Controls the terminal color escape sequences emitted. Two values:

- `"full"` (default) — 24-bit true color via RGB escape sequences. Best for
  modern terminals.
- `"ansi"` — 256-color palette via ANSI escape sequences. Maps RGB colors to
  the nearest 256-color match (16 standard + 216 color cube + 24 grayscale).
  Use this for older terminals or multiplexers that don't support true color.

### Background fields

- `chat_background` — background color for the main conversation buffer.
- `input_background` — background color for the text input area.
- `status_background` — background color for the status bar (lowest line).
- `roles` — map of semantic role → color, overriding the default palette for
  conversation blocks. Known roles: `user`, `agent`, `reasoning`, `tool`,
  `tool_result`, `error`, `system`, `welcome`, `permission`, `plain`. Unknown
  roles and unparsable colors are ignored with a warning. Roles work in theme
  files too (same `colors` object); a theme without a `roles` map restores
  the default palette.

Supported named colors: `reset`, `black`, `red`, `green`, `yellow`, `blue`,
`magenta`, `cyan`, `white`, `grey`, `dark_grey`, `dark_red`, `dark_green`,
`dark_yellow`, `dark_blue`, `dark_magenta`, `dark_cyan`.

Example:
```json
{
  "colors": {
    "scheme_type": "full",
    "chat_background": "#1e1e2e",
    "input_background": "#181825",
    "status_background": "#11111b",
    "roles": {
      "agent": "#cdd6f4",
      "error": "#f38ba8",
      "tool": "#f9e2af",
      "permission": "#cba6f7"
    }
  }
}
```

Permission actions are lowercase strings: `allow`, `ask`, or `deny`. Each tool
rule can be a single action or an object mapping patterns to actions. Supported
permission tool keys are `bash`, `read`, `write`, `edit`, `grep`, `find_files`,
`list_dir`, and `todo_write`. MCP-backed tools are checked under
`mcp_tool:{server_name}:{tool_name}`. Use `"*"` for the default action,
`external_directory` for absolute-path rules outside the working directory, and
`doom_loop` for repeated identical tool calls (default: `ask`). If `bash` is
omitted, zerostack installs its built-in safe bash allow/deny rules.

Path rules (`read`, `write`, `edit`, `list_dir`) are matched against the
path as given (`~` expanded) and against that path joined with the working
directory. The "outside the working directory" check canonicalizes the path
when it exists, so a symlink out of the project is treated as external.

`grep` and `find_files` also check their `path` argument (the search root)
as a `read` of that path: `read` deny rules and the outside-the-project Ask
apply to it, in addition to the tool's own rules on the search pattern.

When a rule says `ask` but nobody can be asked (headless runs without an
ask channel, explore subagents), the call is denied with a message saying
that user approval is needed.

There are two config fields for controlling permissions by pattern:

- **`permission`** — patterns are treated as globs (e.g. `**/*.rs`, `src/**`).
- **`permission-regex`** — same structure as `permission`, but patterns are
  treated as regular expressions (e.g. `.*\.rs$`, `^src/`). Regex patterns are
  unanchored — use `^` and `$` to match the full input.

Both fields can be used together; rules from both are merged. If both define a
default action (`"*"`), the glob default takes precedence.

As a TOML-friendly alternative to the nested `permission` object, you can use
`permission-allow`, `permission-ask`, and `permission-deny` at the top level.
Each is a map from tool name to a list of glob patterns. These work side by
side with the `permission` field and are especially convenient in TOML configs:

```toml
permission-allow = { read = ["src/**", "tests/**"] }
permission-ask = { bash = ["rm **"] }
permission-deny = { write = ["/etc/**", "/usr/**"] }
```

In YAML:
```yaml
permission-allow:
  read: ["src/**", "tests/**"]
permission-ask:
  bash: ["rm **"]
permission-deny:
  write: ["/etc/**", "/usr/**"]
```

A `permission-regex` example in YAML:

```yaml
permission-regex:
  "*": ask
  read:
    "\\.md$": allow
    "\\.rs$": ask
  bash:
    "^cargo (test|check|build)$": allow
    "^rm ": deny
```

When compiled with MCP support, `mcp_servers` accepts command-based and URL-based
servers. Servers can also be added per project via `.zerostack/config.toml`
(see *Project-local override* above); project servers merge with — and can
override — global ones by name. Ephemeral servers can be added on the command
line without touching any config file:

```sh
# stdio server: NAME=command args... (repeatable; shell quoting honored)
zerostack --custom-mcp 'local-fs=npx -y @modelcontextprotocol/server-filesystem .'
# HTTP server: NAME=https://... (repeatable)
zerostack --custom-mcp-http 'exa=https://mcp.exa.ai/mcp'
```

CLI servers override same-named config entries; a repeated name keeps the
last flag. Names must be non-empty with no whitespace, `=`, or `__` (they
become `mcp__<server>__<tool>` allowlist keys). Invalid entries abort startup
with an error. Only command/URL servers are expressible on the CLI — `env`,
headers, OAuth, and timeouts require the config file.

```json
{
  "mcp_servers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "env": {}
    },
    "remote-search": {
      "url": "https://example.com/mcp",
      "headers": {
        "authorization": "Bearer token"
      }
    }
  }
}
```

### Timeouts, retries, and auto-reconnect

Both server kinds accept optional resilience fields:

| Field                  | Default | Description                                                                 |
| ---------------------- | ------- | --------------------------------------------------------------------------- |
| `connect_timeout_secs` | `10`    | Timeout for establishing the connection and MCP handshake.                  |
| `tool_timeout_secs`    | `20`    | Timeout for individual tool calls (and tool listing).                       |
| `connect_retries`      | `1`     | How many times a failed connection attempt is retried (2 attempts total).   |

```json
{
  "mcp_servers": {
    "slow-server": {
      "url": "https://example.com/mcp",
      "connect_timeout_secs": 30,
      "tool_timeout_secs": 60,
      "connect_retries": 2
    }
  }
}
```

All servers connect concurrently at startup, so one slow server does not delay
the others. If a server's transport drops mid-session (child process exits,
HTTP session is lost), the next tool call to that server automatically
reconnects once and retries the call before reporting an error.

### OAuth for URL servers

URL-based servers can authenticate with OAuth 2.0 (authorization code + PKCE).
Add an `oauth` field. Use `true` for defaults (dynamic client registration, no
extra scopes), or an object for explicit settings:

```json
{
  "mcp_servers": {
    "my-oauth-server": {
      "url": "https://example.com/mcp",
      "oauth": true
    },
    "scoped-server": {
      "url": "https://api.example.com/mcp",
      "oauth": {
        "scopes": ["read", "write"],
        "client_id": "pre-registered-client-id",
        "redirect_port": 8970
      }
    }
  }
}
```

OAuth fields (all optional):

| Field           | Default                        | Description                                                              |
| --------------- | ------------------------------ | ------------------------------------------------------------------------ |
| `scopes`        | none                           | Scopes to request during authorization.                                  |
| `client_id`     | dynamic registration           | Pre-registered client id. When omitted, the client registers on the fly. |
| `redirect_port` | `8970`                         | Loopback port for the redirect URI `http://127.0.0.1:<port>/callback`.   |

The first time you connect, run `/mcp login <server>` inside the TUI. zerostack
prints an authorization URL and copies it to your clipboard; open it in a
browser, approve access, and the redirect is caught on the loopback port. The
browser wait runs in the background, so the TUI stays responsive (you can keep
working or select the URL with the mouse to copy it). The token is saved to
`<data_dir>/mcp-oauth/<server>.json` (mode 0600 on unix), and the server
reconnects automatically once authorization completes. Later sessions reuse the
stored refresh token and reconnect without a browser. Use
`/mcp logout <server>` to remove a stored token. A server with OAuth enabled but
no stored token fails to connect until you log in.

### Recommended MCP servers

Three recommended MCP servers are added on top of whatever `mcp_servers`
contains (an explicitly set `mcp_servers`, even an empty one, does not turn
them off). Each is toggled with its own boolean config key, and each sends the
listed API key environment variable when that variable is set:

| Key                    | Default | Description                                     | Env var              |
| ---------------------- | ------- | ----------------------------------------------- | -------------------- |
| `enable-exa-mcp`       | `true`  | Exa web search (mcp.exa.ai)                     | `EXA_API_KEY`        |
| `enable-context7-mcp`  | `false` | Context7 documentation lookup (mcp.context7.com) | `CONTEXT7_API_KEY`   |
| `enable-grepapp-mcp`   | `false` | Grep.app semantic code search (mcp.grep.app)     | `GREP_APP_API_KEY`   |

Exa is the only one on by default. To turn it off, set `enable-exa-mcp = false`
(YAML: `enable-exa-mcp: false`). Setting `"mcp_servers": {}` does **not**
disable it: the recommended servers are controlled only by their
`enable-*-mcp` keys. With all three keys `false` and no entries in
`mcp_servers`, no MCP server is configured. These injected servers are never
written back to the config file.

## ACP (Agent Communication Protocol) configuration

When compiled with the `acp` feature, zerostack can act as an ACP agent server.
The following config keys are available:

| Key           | Type    | Description                                                              |
| ------------- | ------- | ------------------------------------------------------------------------ |
| `acp_host`    | string  | TCP bind host, used when `--acp-host` is not given (default: stdio mode) |
| `acp_port`    | integer | TCP bind port, used when `--acp-port` is not given (default: 7243)       |
| `acp_token`   | string  | TCP auth token (see below); `ZEROSTACK_ACP_TOKEN` overrides it           |
| `acp_servers` | object  | Deprecated, ignored (see below)                                          |

When `--acp` is passed and no host is set (neither `--acp-host` nor
`acp_host`), zerostack runs in stdio mode (the editor spawns it as a
subprocess). With a host, it listens on TCP and serves the first client that
connects (and authenticates, when a token is set). Note that `acp_host` in the
config file switches every `--acp` launch to TCP, including one spawned by an
editor that expects stdio, so prefer the CLI flag unless TCP is always wanted.

#### TCP authentication

The TCP transport runs an agent that can execute shell commands, so:

- **Non-loopback binds need a token.** Binding anything other than
  `127.0.0.0/8`, `::1` or `localhost` (e.g. `0.0.0.0`) is refused at startup
  unless a token is configured, via the `ZEROSTACK_ACP_TOKEN` environment
  variable (preferred, it stays out of files and `ps`) or the `acp_token`
  config key. Leading and trailing whitespace in the token is ignored; an
  empty token counts as none.
- **Handshake.** When a token is configured (on any address, loopback
  included), the client must send the token followed by `\n` (`\r\n` is also
  accepted) as the very first line, before any JSON-RPC traffic. No
  acknowledgement is sent: on success the connection continues as plain
  newline-delimited JSON-RPC. The comparison is constant-time. A wrong token,
  a line longer than 4096 bytes, or no complete line within 10 seconds of
  connecting (a total deadline, so trickling bytes does not extend it) gets
  `zerostack-acp: authentication failed` and the connection is closed; the
  server keeps listening for the next client.
- Without a token, a loopback-only server accepts any local client. Use a
  token on shared machines.

Example, with a client that does not know the handshake, via `socat`:

```bash
ZEROSTACK_ACP_TOKEN="$(openssl rand -hex 32)" zerostack --acp --acp-host 0.0.0.0
# client side:
(printf '%s\n' "$ZEROSTACK_ACP_TOKEN"; cat) | socat - TCP:server:7243
```

TLS is not provided: across untrusted networks, tunnel the port (SSH, WireGuard)
rather than exposing it.

#### `acp_servers` (deprecated)

`acp_servers` was meant as a map of named transport configs
(`{"type": "tcp", "host": ..., "port": ..., "api_key": ...}` or
`{"type": "stdio"}`), but the server never read it, and its `api_key` was never
checked. It is still parsed so existing config files keep loading, and zerostack
logs a warning when it is set; use `acp_host`, `acp_port` and `acp_token`
instead.

### ACP protocol coverage

| Capability              | Behaviour |
| ----------------------- | --------- |
| `session/new`           | New in-memory session; MCP servers from the request are connected. |
| `session/prompt`        | Streams tokens, reasoning, tool calls and results back as `session/update`. One prompt at a time per session: a prompt sent while another is running in the same session is rejected with error `-32600`. A prompt for an unknown or closed session, or one with no text content (only text blocks are read), is rejected with `-32602`. A turn that ends in an error or with an empty answer is rolled back (its prompt is dropped from the history), so the next prompt never follows an unanswered one. |
| `session/cancel`        | Aborts the run and answers the prompt with the `cancelled` stop reason. A cancelled turn is not recorded in the history: neither the partial answer nor the prompt. |
| `session/request_permission` | Every `Ask` verdict from the permission checker is forwarded to the client as a permission request (`allow once` / `allow always` / `reject`). A failed or cancelled request denies the tool. The permission checker lives as long as the session, so `allow always` holds for the rest of the session. |
| `session/load`          | Replays a session's conversation, either one created by this process or one stored in `$XDG_DATA_HOME/zerostack/sessions/`. Loading a session that is already live replays it without replacing it. |
| `session/list`          | Reports live sessions first, then up to 100 stored sessions (filtered by `cwd` when given; stored sessions saved without a working directory only appear in unfiltered lists). |
| `session/close`         | Aborts its running turn, if any, and drops the session from memory. |
| `session/delete`        | Same as close, and removes its stored JSON file. |

Session ids sent by the client to `session/load` and `session/delete` must
match `[A-Za-z0-9_-]{1,128}` (zerostack's own ids are UUIDs); anything else,
such as a path, is rejected with an invalid-params error (`-32602`) before it
reaches the filesystem.

The permission mode follows the same flags and config keys as the TUI
(`--yolo`, `--accept-all`, `--read-only`, `--guarded`, `--restrictive`,
`default_permission_mode`), with the same precedence.

The `task` tool (subagents) works in ACP mode: the subagent model is resolved
from the same config as in the TUI.

ACP-created sessions live in memory only: they are not written to
`$XDG_DATA_HOME/zerostack/sessions/`, so they disappear when the server exits.
Sessions started from the TUI (or with `--resume`) do persist, and `session/list`
and `session/load` see them.

## TOML configuration

Within each search directory, zerostack picks the first existing file in
this priority order: `config.toml`, `config.yaml`, `config.yml`, then
`config.json`. `config.json` is kept for backwards compatibility — since YAML
is a superset of JSON, legacy JSON configs parse transparently through the
YAML reader. If none exists, a default `config.toml` is created automatically.

TOML is especially well suited for zerostack's permission rules and structured
settings. Hyphenated keys such as `permission-regex`, `permission-allow`,
`permission-ask`, and `permission-deny` are idiomatic in TOML and avoid deeply
nested tables:

```toml
permission-allow = { read = ["src/**", "tests/**"] }
permission-ask = { bash = ["rm **"] }
permission-deny = { write = ["/etc/**", "/usr/**"] }
```

For more complex configurations, explicit TOML tables provide clear structure:

```toml
[permission]
"*" = "ask"

[permission.bash]
"cargo test" = "allow"
"rm **" = "deny"

[permission.write]
"**/*.rs" = "allow"
"**" = "ask"
```

### Key naming in TOML

All top-level keys use kebab-case when they contain hyphens (e.g.
`permission-allow`, `allow-all-mcp-calls`). Simple keys use the same name as
their YAML counterpart. Quoted keys (`"*"`, `"**"`) are required when the key
contains special characters like `*` or `/`.

## Edit System Modes

zerostack supports three edit systems, selectable via `edit_system` config key,
`--edit-system` CLI flag, or `/editsys` slash command:

### `similarity` (default)

The classic aider-style SEARCH/REPLACE format. The LLM copies exact text from
read output into `<<<<<<< SEARCH` blocks and provides replacements after a
`=======` separator, closed by `>>>>>>> REPLACE`. Only blank lines may appear
between blocks, and any line that merely *starts with* `<<<<<<<`, `=======` or
`>>>>>>>` without matching a delimiter exactly aborts the call with a
line-numbered error (`Line N: malformed SEARCH/REPLACE delimiter '...'`).
Falls back to whitespace normalization and fuzzy matching when the exact text
doesn't match. Each match must be unique: if the text (exact, normalised, or a
near-identical fuzzy window) occurs more than once, the edit fails and asks for
more context. Fuzzy matching is skipped for very large SEARCH-block/file
combinations. Blocks must not overlap, non-UTF-8 files are refused, and each
line keeps its original LF/CRLF ending (see [HASHEDIT.md](HASHEDIT.md) §15.5).

Every block is parsed and validated before anything is written: on any error
(parse, match, validation) the file is left untouched and the error begins with
`No changes were applied to '<path>': `, matching `edit_patch`. `Applied N
edit(s)` is therefore always the number of blocks in the call.

```
edit_system = "similarity"
```

### `hashedit`

Tag-based edits using CRC-32 line hashes and file-level CAS (check-and-set)
tokens. The read tool annotates each line with an 8-char hex CRC-32 tag (e.g.
`"  10|f1e2d3c4 int count = 10;"`) and a file-level CRC header. The edit tool
receives tagged lines from the read output and provides only the replacement
text — no old-text reproduction needed.

Key advantages:
- **Token-efficient**: No old-text reproduction (significant savings for
  deletions and large edits)
- **CAS-guarded**: File-level CRC prevents applying edits to stale content
- **Reliable**: Per-line tag validation catches content mismatches

```
edit_system = "hashedit"
```

### `patch` (opt-in)

Exact context-based editing via the `edit_patch` tool. The agent sends one or
more `@@` hunks whose lines are prefixed with ` ` (context), `-` (remove) or
`+` (add). Context and removed lines must match the original file exactly,
including whitespace and indentation; there is no fuzzy matching. All hunks
are validated against the original snapshot, must match uniquely without
overlapping, and are applied atomically. `dry_run: true` validates and returns
the diff without writing. In this mode `read` prefixes lines with `N: ` for
reference and the tool descriptions instruct the agent not to copy that
prefix into patches. See [EDIT_PATCH.md](EDIT_PATCH.md) for the full contract.

```
edit_system = "patch"
```

The default remains `similarity`; patch mode must be enabled explicitly by
config, CLI flag, or `/editsys patch`. Switching modes in a session rebuilds
the agent immediately; the `/editsys` `similarity`, `/editsys` `hashedit` and
`/editsys` `patch` commands provide the same functionality at runtime.

## Prompt directives

Custom prompt `.md` files may include a `%%mode=<mode>` directive on the
**first line** to automatically switch the security mode when the prompt
is activated (via `/prompt <name>` or as the `default_prompt`).

Valid modes: `standard`, `restrictive`, `readonly`, `guarded`, `yolo`.

Use `%%mode=last_user_mode` to keep (or restore) the mode the user last
set explicitly via `/mode` or startup config — useful when a prompt wants
to avoid overriding the user's chosen mode.

The directive line is stripped from the prompt content before it reaches
the agent.

Example `ask.md`:

```markdown
%%mode=readonly

## Read-Only Mode

You are in read-only mode. Only read files and explore.
```

Example `code.md` that defers to the user's mode:

```markdown
%%mode=last_user_mode

## Coding Mode

Write well-tested code. Follow project conventions.
```

The mode change is applied when the prompt is activated and persists
until changed again by `/mode`, another prompt directive, or a restart.
The status bar shows `| mode:<name>` when the mode is not `standard`.

## Prompt-to-model switching

The `[prompt_to_model]` table maps prompt names to quick-model names. When
you switch to a prompt (via `/prompt`, `.name`, `/review`, chain transitions,
or `default_prompt` at startup), zerostack looks up the mapping and
automatically switches the active model to the corresponding quick model.

Values are quick-model names — the same names defined in `[quick_models]`.
An empty string (`""`) means "no change", so the current model stays active.

```toml
[prompt_to_model]
plan = "glm-52"
code = "deepseek-v4-pro"
review = "qwen37-plus"
brainstorm = ""
```

With this config:
- `/prompt plan` or `.plan` switches to the `glm-52` quick model.
- `/prompt code` or `.code` switches to `deepseek-v4-pro`.
- `/review` switches to `qwen37-plus`.
- `/prompt brainstorm` or `.brainstorm` does **not** change the current model.

When you run `/prompt default` (clearing the active prompt), the model
reverts to the session's default model (from `model` / `provider` config
or `--quick-model`).

The model switch writes a line to chat:
`switched to model: glm-52 (from prompt 'plan')`

## Chain-of-Prompts

When enabled, after the agent finishes responding with a `brainstorm`, `plan`,
or `code` prompt, the status bar shows `Continue to <next>? [Yes/But/No]`.
The user's next input is interpreted as a chain decision:

- **Yes** (`y`/`yes`) — switch to the next prompt and auto-submit a transition message.
- **But** (`but <msg>` / `b <msg>` / `yes but <msg>`) — same as yes, but prepend
  `<msg>` as an additional instruction to the transition message.
- **No** (`n`/`no`) — decline the chain, continue normally.

Typing anything that doesn't match these patterns clears the chain and
processes the input as a normal message.

### Phases

| Transition | Default | Description |
|-----------|---------|-------------|
| `brainstorm-to-plan` | `false` | After brainstorming, prompt to move to planning |
| `plan-to-code` | `false` | After planning, prompt to start coding |
| `code-to-review` | `false` | After coding, prompt to run a review |

### TOML

```toml
[chain]
brainstorm-to-plan = true
plan-to-code = true
code-to-review = false
```

Every transition is off by default; enable the ones you want.

### YAML

```yaml
chain:
  brainstorm-to-plan: true
  plan-to-code: true
  code-to-review: false
```

## Advisor

The advisor tool lets the agent consult a stronger reviewer model (or the
user, in human-handoff mode) for strategic guidance before making important
decisions. This follows the [advisor strategy](https://claude.com/blog/the-advisor-strategy):
a cheaper "executor" model drives the task and escalates to a more capable
model only when needed.

### TOML

```toml
[advisor]
enabled = true
model = "deepseek-v4-pro"
# max_uses = 3                    # max advisor calls per request (nil = unlimited)
# human_handoff = true            # struct default is true, but currently has no effect from config alone; see the note below
# advisor_kilobytes_limit = 256   # max KB of conversation context (split half head / half tail)
```

### YAML

```yaml
advisor:
  enabled: true
  model: deepseek-v4-pro
  max_uses: 3
  human_handoff: true
  advisor_kilobytes_limit: 256
```

### CLI flags

| Flag | Description |
|------|-------------|
| `--advisor` | Enable the advisor tool |
| `--advisor-model <name>` | Advisor model name |
| `--advisor-max-uses <n>` | Max advisor calls per request |
| `--advisor-human-handoff[=<bool>]` | Route advisor calls to the user instead of a model. Bare flag or `=true` enables it; CLI default is `false` unless passed |
| `--advisor-kilobytes-limit <n>` | Max KB of conversation context sent to advisor (default: 256) |

**Known quirk:** the CLI flag always supplies a value (`Some(false)` when not
passed), so `resolve_advisor_human_handoff()` never falls through to the
config file's `human_handoff` key in practice. Use `--advisor-human-handoff`
or the `/advisor handoff on` runtime command to actually enable it; setting
`human_handoff` in the config file alone currently has no effect.

### Human handoff mode

When enabled, the agent's advisor calls are redirected to the
user instead of a second model. The agent pauses, shows its question, and the
user types a response. This is useful for:

- Reviewing the agent's approach before it writes code
- Stepping in when the agent is stuck or uncertain
- Teaching the agent your preferences interactively

### Runtime control

The `/advisor` slash command provides runtime control:

```
/advisor                    Show current advisor status
/advisor on|off             Enable or disable the advisor
/advisor handoff [on|off]   Toggle human handoff mode
/advisor model <name>       Change the advisor model
/advisor max-uses <n>       Set max advisor calls per request (0 = unlimited)
/advisor context-limit <n>  Set max kilobytes of conversation context
```

## LSP

zerostack can run language servers for the files the agent edits and feed
diagnostics (errors/warnings) back into `edit`/`write` tool results — the
agent sees type errors immediately instead of discovering them on the next
build. An `lsp_diagnostics` tool also lets the agent query one file or the
whole project on demand.

This integration is behind the non-default `lsp` Cargo feature — build with
`--features lsp` to enable it.

### TOML

```toml
[lsp]
enabled = true

[lsp.servers.rust]          # override a built-in default
command = "rust-analyzer"
extensions = [".rs"]

[lsp.servers.myserver]      # fully custom server
command = "my-ls"
args = ["--stdio"]
extensions = [".my"]
# env = { RUST_LOG = "debug" }
# initialization = { ... }   # server-specific initializationOptions
# disabled = false           # true removes a same-named built-in
```

### YAML

```yaml
lsp:
  enabled: true
  servers:
    rust:
      command: rust-analyzer
      extensions: [".rs"]
```

Built-in server defaults (used only when the binary is on PATH):
rust-analyzer, gopls, typescript-language-server, pyright-langserver,
clangd, bash-language-server, lua-language-server.

Behavior notes:

- Servers are **PATH binaries only** — zerostack never auto-installs a
  language server. A missing binary is skipped with a debug log.
- Servers start lazily on the first edit touching one of their extensions
  (workspace root = session cwd) and stop when zerostack exits.
- Everything is fail-open: a hung or crashed server only means "no
  diagnostics", never a failed edit.
- Post-edit diagnostics are capped (errors first, ~20 lines); nothing is
  appended when the file is clean.

## rtk output filtering

zerostack can route bash commands through [rtk](https://github.com/rtk-ai/rtk),
an external CLI proxy that filters and compresses command output before it
reaches the model context (e.g. tests report failures only, `git status`
returns a compact summary). rtk claims up to 90% reduction of bash output
tokens.

This integration is behind the non-default `rtk` Cargo feature — build with
`--features rtk` to enable it.

When enabled, every `bash` tool command is passed through `rtk rewrite` before
execution. rtk decides which commands have a compact equivalent — unsupported
commands run unchanged. Permission checks always run against the original
command, so existing permission patterns keep working. The integration is
fail-open: if the binary is missing, times out, or errors, the original
command runs unfiltered.

### TOML

```toml
[rtk]
enabled = true
# path = "rtk"    # rtk binary; default resolves `rtk` via PATH
```

### YAML

```yaml
rtk:
  enabled: true
  path: rtk
```

When active, a short note is appended to the system prompt telling the model
that bash output is compacted and that rtk writes full raw output to a tee log
on failure.

## Logging

zerostack uses the `tracing` framework for structured logging. By default, only
warnings and errors are printed to stderr at the `warn` level (with the `rig`
crate silenced). Full debug and trace output is available via CLI flags.

### Verbose mode (`-v` / `--verbose`)

```bash
zerostack -v
```

Enables full trace-level logging to a timestamped log file under
`$XDG_DATA_HOME/zerostack/logs/` (default `~/.local/share/zerostack/logs/`, or `$ZS_DATA_DIR/logs/`). The log file is
named `zerostack-YYYY-MM-DD_HH-MM-SS_<pid>.log`. A new file is created per
instance — previous runs are never overwritten.

With `-v`, stderr output stays at the default `warn` level so the TUI remains
clean. The log file captures everything at `trace` level for all zerostack
modules.

### Custom log file (`--log-file`)

```bash
zerostack --log-file /tmp/debug.log
```

Writes full trace-level logs to the specified path instead of the default
location. Implies `-v` for the file output. Can be combined with `-v` (no
effect on the path, since `--log-file` takes precedence).

### Custom stderr log level (`--log-level`)

```bash
zerostack --log-level debug
```

Sets the minimum level for stderr output. Accepted values: `trace`, `debug`,
`info`, `warn`, `error`. This overrides the `RUST_LOG` environment variable.

### Environment variable (`RUST_LOG`)

The standard `RUST_LOG` environment variable is still supported for backward
compatibility:

```bash
RUST_LOG=zerostack=debug zerostack          # debug level for zerostack
RUST_LOG=debug,rig=off zerostack             # debug for everything except rig
RUST_LOG=zerostack::agent::tools=trace zerostack  # trace only tool execution
```

Priority (highest wins): `--log-level` > `RUST_LOG` env > default `warn,rig=off`.

### Logged subsystems

With `-v`, the following subsystems produce debug/trace output:

- **Agent lifecycle**: prompt sizes, retry events, token usage, tool call dispatch
- **LLM-exposed tools**: every tool invocation with start/end, arguments, and results (bash, read, write, edit, grep, find_files, list_dir, todo_write)
- **Config loading**: first startup detection, config file path, quick model and provider counts
- **Session management**: save, delete, and find operations with message counts
- **Permission checker**: every permission check result, doom-loop detection, mode changes
- **MCP**: connection attempts, transport details, per-server tool counts, reconnects
- **ACP**: server start, session creation, prompt execution with provider/model info
- **Memory**: store open, write operations (target/bytes), searches, tool entry points
- **Advisor**: initialization (model, enabled, max uses), tool call prompts
- **Filesystem**: atomic write paths and byte counts

