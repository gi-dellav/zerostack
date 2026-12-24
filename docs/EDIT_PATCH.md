= Edit Patch Mode (`edit_patch`)
:toc: left
:toclevels: 2

== Overview

`edit_patch` is an opt-in editing mode selected with
`edit_system = "patch"`, `--edit-system patch`, or `/editsys patch`. The
default remains `similarity`, so existing zerostack behavior is unchanged
unless the patch mode is explicitly enabled.

In patch mode the edit tool is `edit_patch` instead of `edit`, and `read`
prefixes text lines with their 1-based line number (`N: content`) for
reference. That prefix is not part of the file content and must not be copied
into patch hunks.

== Patch format

A patch targets one existing file and contains one or more hunks. Every hunk
starts with a line containing exactly `@@`. Each following hunk line starts
with one prefix character:

- ` ` — exact context line that must exist unchanged.
- `-` — exact existing line that is removed.
- `+` — new line that is inserted.

Everything after the prefix is literal file text, including indentation and
trailing whitespace. Blank lines between hunks are ignored; to use a blank
line as context, write a line containing a single space (`" "`).

Example:

```
@@
- old line
+ new line
@@
 context
 removed line
+ replacement line
 context
```

A hunk must contain at least one context or removed line to anchor it, and at
least one removed or added line to be a change.

== Execution contract

1. The complete patch is parsed before the file is modified. Syntax errors
   report the patch line and hunk.
2. All hunks are resolved against the original file snapshot. Matching is
   exact after LF/CRLF normalization: no fuzzy matching, Unicode folding, or
   indentation normalization is applied.
3. Each hunk's old side (context and removed lines) must match exactly once and
   must not overlap another hunk. Multiple matches are rejected with their
   locations; a missing match includes the expected lines and the closest
   numbered lines from the file.
4. The full new content is built in memory and validated before writing. On
   any validation error the tool writes nothing and the error begins with
   `No changes were applied to '<path>'`.
5. Changes are written with a single atomic write. Untouched lines keep their
   original bytes and line endings.
6. On success the result contains the applied hunk count and a diff summary.
   With `dry_run: true`, the same validation and diff are returned with
   `Dry run: no changes were applied to '<path>'`, without writing.

== Parameters

[cols="1,3"]
|===
|`path` | File to edit (relative or absolute).
|`patch` | One or more hunks in the format above.
|`dry_run` | Optional boolean. When `true`, validate and return the diff without writing. Defaults to `false`.
|===

== Selection and precedence

Patch mode is opt-in and uses the same configuration precedence as the other
edit systems:

1. `--edit-system patch` (CLI flag) has highest precedence.
2. `edit_system = "patch"` in `.zerostack/config.toml` overrides the user config.
3. `edit_system = "patch"` in the global config file (`config.toml` or
   `config.yaml`).
4. Otherwise the built-in default `similarity` applies.

At runtime, `/editsys patch` switches the active session to patch mode and
rebuilds the agent so `edit_patch` replaces `edit`. `/editsys similarity` and
`/editsys hashedit` restore the legacy editors. In patch mode `edit_patch`
uses the same `edit` permission action and patterns as the `edit` tool;
`--tools edit` also accepts `edit_patch`.
