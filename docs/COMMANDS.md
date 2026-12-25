---
description: "Complete reference of zerostack slash commands, keyboard shortcuts, and input prefixes for the terminal UI."
---

# Slash Commands

All slash commands are available from the TUI input prompt.

## Session

| Command | Description |
| ------- | ----------- |
| `/clear` | Clear the current session (all messages, tokens, compactions). |
| `/new` | Alias for `/clear`. |
| `/undo` | Remove the last exchange (user message + assistant response). |
| `/redo` | Restore whatever the most recent `/undo` or `/rewind` removed. |
| `/rewind` | Open a picker to jump the session back to an earlier point. |
| `/retry` | Load the last user message into the input editor for editing. |
| `/quit` | Exit zerostack. |
| `/exit` | Alias for `/quit`. |
| `/sessions` | List recent saved sessions (up to 20). |
| `/sessions <id-or-name>` | Load a session by its ID prefix or name. |
| `/sessions delete <id-or-name>` | Delete a session by its ID prefix or name. |
| `/rename <name>` | Rename the current session. |
| `/history` | Show global chat history (last 10 entries across sessions). |
| `/export [file]` | Export the current session to a standalone HTML page (default `zerostack-session-<id>.html`), or to JSONL when the file ends in `.jsonl`. Requires the `export` feature (enable with `--features export`). |
| `/import <file>` | Import a session from a JSONL export (or a native session JSON file), save it, and load it. The import always gets a fresh session id (it never overwrites an existing session) and starts with an empty permission allowlist, so an imported file cannot pre-approve tools. Requires the `export` feature (enable with `--features export`). |
| `/share` | Upload the HTML export as a secret GitHub gist and print the URL. Requires `GITHUB_TOKEN` or `GH_TOKEN` and the `export` feature (enable with `--features export`). |
| `/queue` | List input queued while the agent is busy (same as `/queue ls`). |
| `/queue clear` | Empty the queue. |
| `/queue pop` | Remove the last queued input. |
| `/welcome` | Show the welcome/onboarding screen. |
| `/tutorial` | Alias for `/welcome`. |

## Provider & Model

| Command | Description |
| ------- | ----------- |
| `/provider` | Show the current provider. |
| `/provider <name>` | Switch to a different provider. |
| `/model` | Show the current model. |
| `/model <name>` | Switch to a different model. |
| `/models` | List the quick models defined in config and the models available from the current provider. |
| `/models <name>` | Switch to a named quick model, or to a model id of the current provider. |
| `/models refresh` | Fetch the current provider's model list again (for `chatgpt`, the models the signed-in account can use). |
| `/models-add <name> <provider> <model>` | Save a new quick model to the config file. |

## Context Files

| Command | Description |
| ------- | ----------- |
| `/add` | List files currently added to context (with sizes). |
| `/add <path>` | Add a file to the agent's context (absolute or relative path). |
| `/drop <path>` | Remove a file from the agent's context. |
| `/drop-all` | Remove all added files from the agent's context. |

Files added with `/add` are included alongside the conversation in each request,
useful for giving the agent reference documentation or code without cluttering
the chat directly.

## Initialization

| Command | Description |
| ------- | ----------- |
| `/init` | Create an AGENTS.md file for the current project by delegating to the agent. |
| `/init force` | Overwrite the existing AGENTS.md if one already exists. |

Requires a `code` prompt to be configured (run `/regen-prompts` to restore
built-in prompts, or create a custom `code.md` prompt).

## Security

| Command | Description |
| ------- | ----------- |
| `/mode` | Show the current security mode. |
| `/mode standard` | Allow path tools within CWD, ask for external paths. Config rules apply. |
| `/mode restrictive` | Ask for every operation. Config rules skipped. |
| `/mode readonly` | Allow reads only; deny writes, edits, bash, and everything else. |
| `/mode guarded` | Allow reads; ask for writes, edits, bash, and everything else. Config rules apply. |
| `/mode yolo` | Allow everything; ask for destructive bash commands. Config rules apply. |

Prompts can set the security mode automatically via `%%mode=<mode>` on
the first line. When a prompt with `%%mode=last_user_mode` is activated,
the mode reverts to whatever was last set explicitly by `/mode` or
startup config. See Prompts & Themes below.

## Hooks

Requires the `hooks` feature (default-off; see [CONFIG.md](CONFIG.md#hooks)).

| Command | Description |
| ------- | ----------- |
| `/hooks` | Show whether a hook dispatcher is installed and, if so, each configured event with its handler count. |

Run `zerostack --hooks-test <tool> [--hooks-test-input <json>]` from the
shell (not a slash command) to dry-run `PreToolUse` hooks for a tool without
starting a session or making a model call. See
[CONFIG.md](CONFIG.md#hooks) for the full hooks configuration reference.

## Prompts & Themes

| Command | Description |
| ------- | ----------- |
| `/prompt` | List available prompts. |
| `/prompt <name>` | Activate a named prompt. Also applies `%%mode=` from the prompt file if present (see below). |
| `/prompt default` | Clear the active prompt. |

Prompts may include a `%%mode=<mode>` directive on the **first line** to
automatically switch the security mode when activated. Valid modes:
`standard`, `restrictive`, `readonly`, `guarded`, `yolo`. Use
`%%mode=last_user_mode` to restore the mode the user last set via `/mode`
or startup config. The directive line is stripped from the prompt content
before it reaches the agent.

Example `ask.md`:
```markdown
%%mode=readonly

## Read-Only Mode

You are in read-only mode. Only read files and explore.
```
| `/theme` | List available themes. |
| `/theme <name>` | Activate a named theme. |
| `/theme default` | Clear the active theme (use config colors). |
| `/regen-prompts` | Restore built-in prompts to the prompts directory. |
| `/regen-themes` | Restore built-in themes to the themes directory. |

## Conversation

| Command | Description |
| ------- | ----------- |
| `/compress [instructions]` | Compress conversation history to free context window space. |
| `/compact` | Alias for `/compress`. |
| `/editsys` | Show the current edit system mode (similarity, hashedit, or patch). |
| `/editsys similarity` | Use SEARCH/REPLACE with fuzzy matching for edits (default). |
| `/editsys hashedit` | Use CRC-32 tag-based edits (token-efficient, CAS-guarded). |
| `/editsys patch` | Use exact `@@` hunks via `edit_patch` (no fuzzy matching, atomic). |
| `/btw <message>` | Ask a quick side question in parallel, without touching the main conversation. It forks the current context (including the main agent's in-flight turn, if any), answers using read-only tools (read/grep/find_files/list_dir, no writes or bash), and prints the answer inline. Works even while the main agent is running. Nothing is written to history; its token cost is shown separately as `btw:$…`. Ctrl-C cancels an in-flight `/btw` without disturbing the main agent. |
| `/reasoning <level>` | Set the reasoning level sent to the provider: `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`. rig maps it per provider (e.g. `reasoning_effort` on OpenAI-compatible Chat Completions, `off` becomes `"none"`); when rig's model catalog marks the model as non-reasoning, the level is skipped silently instead of failing the request, but a model rig does not know still receives the field, so leave the level unset for a gateway that rejects it. A `reasoning_effort` set in `extra_body` wins over this level on the wire. Startup default: the `reasoning` config key; when neither is set, nothing is sent and the provider default applies. Like the bare toggle, it also shows streamed reasoning text for any level other than `off` and hides it for `off`, overriding `show_reasoning`. |
| `/reasoning` | Toggle: from unset or `off` to `medium`, from any other level to `off`. Also shows/hides streamed reasoning text like `Ctrl+R`. |
| `/thinking` | Alias for `/reasoning` (same arguments). |
| `/review [msg]` | Run a one-shot code review. Activates the `review` prompt in readonly mode, submits a review message, and restores the previous prompt afterward. Without a message, auto-generates one based on session and worktree context. |
| `/toggle` | Show available toggleable features. |
| `/toggle todo [on\|off]` | Enable or disable todo-list tools. |

## Memory (feature-gated)

Requires building with `--features memory`.

| Command | Description |
| ------- | ----------- |
| `/memory` | Show memory status (MEMORY.md, scratchpad, daily log). |
| `/memory status` | Same as `/memory` (explicit status check). |
| `/memory search <query>` | Search all memory files with case-insensitive keyword matching. |
| `/memory read long_term` | Read the global MEMORY.md file. |
| `/memory read scratchpad` | Read the project scratchpad (open checklist items). |
| `/memory read daily [date]` | Read a daily log (defaults to today; use YYYY-MM-DD for past). |
| `/memory read note <name>` | Read a named note. |
| `/memory write long_term <content>` | Append to the global MEMORY.md. |
| `/memory write scratchpad <content>` | Append to the project scratchpad. |
| `/memory write daily <content>` | Append to today's daily log. |
| `/memory write note:<name> <content>` | Append to a named note. |
| `/memory editor` | Open MEMORY.md in your system `$EDITOR`. |
| `/memory clear scratchpad` | Clear all scratchpad items. |
| `/memory clear daily` | Clear all of today's entries. |

Long-term memory (MEMORY.md) and open scratchpad items are automatically injected
into every request. Daily logs (today + yesterday) are also included. Notes and
older daily logs are accessible via `/memory read` and `memory_search`.

## MCP (feature-gated)

| Command | Description |
| ------- | ----------- |
| `/mcp` | List connected MCP servers and their tool counts. |
| `/mcp <server>` | List tools of a specific MCP server. |
| `/mcp login <server>` | Run the OAuth 2.0 login flow for a URL server, then reconnect it. |
| `/mcp logout <server>` | Remove a server's stored OAuth token. |

## Advisor (feature-gated)

| Command | Description |
| ------- | ----------- |
| `/advisor` | Show current advisor status (enabled, mode, model, max uses). |
| `/advisor on` | Enable the advisor tool. |
| `/advisor off` | Disable the advisor tool. |
| `/advisor handoff` | Toggle human handoff mode on. |
| `/advisor handoff on` | Enable human handoff mode (route calls to the user). |
| `/advisor handoff off` | Disable human handoff mode (use advisor model). |
| `/advisor model <name>` | Change the advisor model. |
| `/advisor max-uses <n>` | Set max advisor calls per request (0 = unlimited). |
| `/advisor context-limit <n>` | Set max kilobytes of conversation context sent to advisor. |

## Subagents (feature-gated)

Requires the `subagents` feature (default-on; see [SUBAGENTS.md](SUBAGENTS.md)).

| Command | Description |
| ------- | ----------- |
| `/model-subagent` | Show the model currently used for subagents. |
| `/model-subagent <name>` | Switch the subagent model. |
| `/models-subagent` | List quick models available for subagents. |
| `/models-subagent <name>` | Switch subagents to a named quick model. |

## Worktree (feature-gated)

| Command | Description |
| ------- | ----------- |
| `/worktree <name>` | Create a git worktree on a new branch and `cd` into it. Rejects existing branches and occupied paths; names are single words (no spaces, slashes, leading dashes). |
| `/wt-merge [branch]` | Merge the worktree branch back into the target branch (local `--squash` merge, no push). The worktree/branch are removed only after the merge is verified; aborts keep everything. |
| `/wt-exit` | Exit the worktree and return to the main repo. |

## Loop (feature-gated)

| Command | Description |
| ------- | ----------- |
| `/loop [prompt]` | Start the iterative coding loop. |
| `/loop stop` | Stop the active loop. |
| `/loop status` | Show current loop status. |

## Shell Commands

Prefix a message with `!` to run it as a shell command instead of sending it to
the agent. The command's output is captured and stored in the session history as
an Assistant message. Works in both TUI and `--print` mode.

| Example | Description |
| ------- | ----------- |
| `!ls -la` | List files in the current directory. |
| `!git status` | Check git status without involving the agent. |
| `!cargo test` | Run tests and capture the output. |
| `!` | Empty command shows an error. |

If you want to run a command and then discuss the output with the agent, just
type `!<command>` first (it stores the output as an Assistant message), then
follow up with a normal message asking the agent about it.

## Prompt Shortcut

Prefix a message with `.` to quickly switch prompts or run a one-shot query with
a different prompt.

| Example | Description |
| ------- | ----------- |
| `.` | Open the prompt picker (same as `/prompt` picker). |
| `.ask` | Switch to the `ask` prompt (same as `/prompt ask`). |
| `.plan what files changed?` | Temporarily use the `plan` prompt for this query, then restore the previous prompt and security mode. |

The `.[prompt] [msg]` syntax is a one-shot: it sets the prompt, submits the
message, and after the response restores the previous prompt and
`last_user_mode`.

## General

| Command | Description |
| ------- | ----------- |
| `/help` | Show the full help message listing all commands and keybindings. |

## Keybindings

| Shortcut | Action |
| -------- | ------ |
| `Enter` | Send message. |
| `Alt+Enter` / `Shift+Enter` | Insert newline. |
| `Ctrl+C` | Cancel the running agent (or an in-flight `/btw`). When idle, clears the input if it holds text; quits only when the input is empty. |
| `Ctrl+D` | Delete the character under the cursor when the input holds text. On an empty input: cancel the running agent, or quit when idle. |
| `Ctrl+W` | Delete word backwards. |
| `Ctrl+U` / `Ctrl+K` | Delete to start / end of line. |
| `Ctrl+Y` | Yank (paste) the most recently deleted text. |
| `Ctrl+A` / `Ctrl+E` | Jump to start / end of line. |
| `Ctrl+B` / `Ctrl+F` | Move one character left / right. |
| `Ctrl+Left` / `Ctrl+Right` | Move one word left / right. |
| `Ctrl+P` / `Ctrl+N` | Previous / next line (history on the first / last line). |
| `Alt+B` / `Alt+F` | Move one word left / right. |
| `Alt+D` / `Alt+Y` | Delete next word / cycle the kill ring. |
| `Ctrl+G` | Open the current input in the system editor (`$EDITOR`). |
| `Ctrl+H` | Launch `lazygit` (git TUI) in the project directory. Disable with `--disable-lazygit`. |
| `Alt+M` | Open the quick-model switcher (fuzzy filter, `Tab` toggles Quick/Provider, `Enter` applies immediately via `/models <name>`). |
| `Alt+P` | Open the prompt switcher (fuzzy filter, `Enter` applies immediately via `/prompt <name>`, including `%%mode=` and `[prompt_to_model]`). |
| `Tab` | Insert two spaces. |
| `@` at word start | Open the file picker. |
| `@..` | Open the file picker in the parent directory (files and directories). |
| `@~` | Open the file picker in the home directory. |
| `Up / Down` | Navigate command history. |
| `PageUp / PageDown` | Scroll viewport. |
| `Home / End` | Scroll to top / bottom. |
| `Escape` | Close active picker / cancel. |
