use std::collections::HashMap;

use rig::tool::Tool;

use crate::agent::tools::edit::{Replacement, apply_replacements, validate_replacements};
use crate::agent::tools::{AskSender, EditPatchArgs, PermCheck, ToolError, check_perm_path};
#[cfg(feature = "lsp")]
use crate::extras::lsp::LspManager;

pub struct EditPatchTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    #[cfg(feature = "lsp")]
    pub lsp: Option<LspManager>,
}

impl EditPatchTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>) -> Self {
        EditPatchTool {
            permission,
            ask_tx,
            #[cfg(feature = "lsp")]
            lsp: None,
        }
    }

    #[cfg(feature = "lsp")]
    pub fn with_lsp(mut self, lsp: Option<LspManager>) -> Self {
        self.lsp = lsp;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

#[derive(Debug, Clone)]
struct PatchHunk {
    index: usize,
    patch_line: usize,
    lines: Vec<HunkLine>,
}

impl PatchHunk {
    fn old_lines(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                HunkLine::Context(text) | HunkLine::Remove(text) => Some(text.as_str()),
                HunkLine::Add(_) => None,
            })
            .collect()
    }

    fn new_lines(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                HunkLine::Context(text) | HunkLine::Add(text) => Some(text.as_str()),
                HunkLine::Remove(_) => None,
            })
            .collect()
    }

    fn has_change(&self) -> bool {
        self.lines
            .iter()
            .any(|line| matches!(line, HunkLine::Remove(_) | HunkLine::Add(_)))
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match line {
                HunkLine::Context(text) => {
                    out.push(' ');
                    out.push_str(text);
                }
                HunkLine::Remove(text) => {
                    out.push('-');
                    out.push_str(text);
                }
                HunkLine::Add(text) => {
                    out.push('+');
                    out.push_str(text);
                }
            }
            out.push('\n');
        }
        out
    }
}

struct HunkBuilder {
    index: usize,
    patch_line: usize,
    lines: Vec<HunkLine>,
}

impl HunkBuilder {
    fn finish(self) -> Result<PatchHunk, ToolError> {
        let hunk = PatchHunk {
            index: self.index,
            patch_line: self.patch_line,
            lines: self.lines,
        };
        if hunk.old_lines().is_empty() {
            return Err(ToolError::Msg(format!(
                "Hunk {} (line {}): hunk has no context or removed lines; an exact anchor is required.",
                hunk.index, hunk.patch_line
            )));
        }
        if !hunk.has_change() {
            return Err(ToolError::Msg(format!(
                "Hunk {} (line {}): hunk has no changes; add at least one '-' or '+' line.",
                hunk.index, hunk.patch_line
            )));
        }
        Ok(hunk)
    }
}

fn parse_patch(raw: &str) -> Result<Vec<PatchHunk>, ToolError> {
    let normalized = raw.replace("\r\n", "\n");
    let mut hunks = Vec::new();
    let mut current: Option<HunkBuilder> = None;
    let mut hunk_count = 0usize;

    for (idx, line) in normalized.lines().enumerate() {
        let line_num = idx + 1;
        if line.trim_end() == "@@" {
            if let Some(builder) = current.take() {
                hunks.push(builder.finish()?);
            }
            hunk_count += 1;
            current = Some(HunkBuilder {
                index: hunk_count,
                patch_line: line_num,
                lines: Vec::new(),
            });
            continue;
        }

        let Some(builder) = current.as_mut() else {
            if line.trim().is_empty() {
                continue;
            }
            return Err(ToolError::Msg(format!(
                "Line {line_num}: expected '@@' to start a patch hunk."
            )));
        };

        if line.is_empty() {
            continue;
        }
        let Some(prefix) = line.chars().next() else {
            continue;
        };
        let content = &line[prefix.len_utf8()..];
        let entry = match prefix {
            ' ' => HunkLine::Context(content.to_string()),
            '-' => HunkLine::Remove(content.to_string()),
            '+' => HunkLine::Add(content.to_string()),
            _ => {
                return Err(ToolError::Msg(format!(
                    "Hunk {} (line {}): invalid hunk line prefix '{}'; expected ' ' (context), '-' (remove), '+' (add), or '@@' to start a new hunk.",
                    builder.index, line_num, prefix
                )));
            }
        };
        builder.lines.push(entry);
    }

    if let Some(builder) = current {
        hunks.push(builder.finish()?);
    }

    if hunks.is_empty() {
        return Err(ToolError::Msg(
            "No patch hunks found. Start each hunk with '@@' and prefix its lines with ' ', '-' or '+'."
                .to_string(),
        ));
    }

    Ok(hunks)
}

struct LineSpan<'a> {
    start: usize,
    end: usize,
    next_start: usize,
    has_newline: bool,
    text: &'a str,
}

fn split_lines(content: &str) -> Vec<LineSpan<'_>> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    for segment in content.split_inclusive('\n') {
        let has_newline = segment.ends_with('\n');
        let body = if has_newline {
            &segment[..segment.len() - 1]
        } else {
            segment
        };
        let end = start + body.len();
        let next_start = start + segment.len();
        lines.push(LineSpan {
            start,
            end,
            next_start,
            has_newline,
            text: body,
        });
        start = next_start;
    }
    lines
}

fn line_key(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn has_distinct_content(key: &str) -> bool {
    key.chars().any(|ch| ch.is_alphanumeric())
}

fn closest_hint(
    content_lines: &[LineSpan<'_>],
    old_lines: &[&str],
    max_lines: usize,
) -> Option<String> {
    let mut positions: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, line) in content_lines.iter().enumerate() {
        let key = line_key(line.text);
        if key.is_empty() || !has_distinct_content(&key) {
            continue;
        }
        positions.entry(key).or_default().push(idx);
    }

    let mut votes: HashMap<usize, usize> = HashMap::new();
    let mut wanted = 0usize;
    for (offset, old) in old_lines.iter().enumerate() {
        let key = line_key(old);
        if key.is_empty() || !has_distinct_content(&key) {
            continue;
        }
        wanted += 1;
        for &pos in positions.get(&key).into_iter().flatten() {
            if pos >= offset {
                *votes.entry(pos - offset).or_default() += 1;
            }
        }
    }

    let (start, count) = votes
        .into_iter()
        .max_by(|(a_pos, a_votes), (b_pos, b_votes)| {
            a_votes.cmp(b_votes).then_with(|| b_pos.cmp(a_pos))
        })?;
    if wanted == 0 || count * 2 < wanted {
        return None;
    }

    let mut matched = Vec::new();
    for (offset, old) in old_lines.iter().enumerate() {
        let key = line_key(old);
        if key.is_empty() {
            continue;
        }
        let idx = start + offset;
        if idx < content_lines.len() && line_key(content_lines[idx].text) == key {
            matched.push(idx);
        }
    }
    let from = *matched.first()?;
    let to = (matched.last().copied().unwrap_or(from) + 1).min(from + max_lines);
    let width = content_lines.len().max(1).to_string().len().max(3);
    let mut out = String::new();
    for (offset, line) in content_lines[from..to].iter().enumerate() {
        let text: String = line.text.chars().take(200).collect();
        if offset > 0 {
            out.push('\n');
        }
        out.push_str(&format!(
            "{:>width$}: {}",
            from + offset + 1,
            text,
            width = width
        ));
    }
    Some(out)
}

fn describe_occurrences(
    content_lines: &[LineSpan<'_>],
    starts: &[usize],
    old_len: usize,
) -> String {
    let width = content_lines.len().max(1).to_string().len().max(3);
    starts
        .iter()
        .map(|&start| {
            let end = start + old_len;
            let text: String = content_lines[start].text.chars().take(100).collect();
            format!(
                "{:>width$}-{:<width$}: {}",
                start + 1,
                end,
                text,
                width = width
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct ResolvedHunk {
    start_byte: usize,
    start_line: usize,
    diff: String,
}

fn resolve_hunks(
    path: &str,
    content: &str,
    hunks: &[PatchHunk],
) -> Result<(Vec<Replacement>, String), ToolError> {
    let content_lines = split_lines(content);
    let mut replacements = Vec::new();
    let mut resolved = Vec::new();

    for hunk in hunks {
        let old_lines = hunk.old_lines();
        let old_len = old_lines.len();
        let mut starts = Vec::new();
        if content_lines.len() >= old_len {
            for start in 0..=content_lines.len() - old_len {
                if content_lines[start..start + old_len]
                    .iter()
                    .zip(old_lines.iter())
                    .all(|(line, expected)| line.text == *expected)
                {
                    starts.push(start);
                }
            }
        }

        if starts.is_empty() {
            let expected = old_lines
                .iter()
                .take(8)
                .map(|line| format!("  {line}"))
                .collect::<Vec<_>>()
                .join("\n");
            let hint = closest_hint(&content_lines, &old_lines, 12)
                .map(|hint| format!("\n\nClosest lines in the file:\n{hint}"))
                .unwrap_or_default();
            return Err(ToolError::Msg(format!(
                "Hunk {} (line {}): old lines were not found in '{}'. They must match exactly, including whitespace and indentation.\nExpected:\n{}{}",
                hunk.index, hunk.patch_line, path, expected, hint
            )));
        }
        if starts.len() > 1 {
            let locations = describe_occurrences(&content_lines, &starts, old_len);
            return Err(ToolError::Msg(format!(
                "Hunk {} (line {}): old lines matched {} times in '{}':\n{}\n\nAdd more surrounding context to make the hunk unique.",
                hunk.index,
                hunk.patch_line,
                starts.len(),
                path,
                locations
            )));
        }

        let start = starts[0];
        let last = start + old_len - 1;
        let start_byte = content_lines[start].start;
        let end_byte = if content_lines[last].has_newline {
            content_lines[last].next_start
        } else {
            content_lines[last].end
        };
        let new_lines = hunk.new_lines();
        let mut text = new_lines.join("\n");
        if content_lines[last].has_newline && !new_lines.is_empty() {
            text.push('\n');
        }

        let diff = format!(
            "@@ line{} {} @@\n{}",
            if old_len == 1 { "" } else { "s" },
            if old_len == 1 {
                format!("{}", start + 1)
            } else {
                format!("{}-{}", start + 1, last + 1)
            },
            hunk.render()
        );

        replacements.push(Replacement {
            start: start_byte,
            end: end_byte,
            text,
            label: format!("Hunk {}", hunk.index),
        });
        resolved.push(ResolvedHunk {
            start_byte,
            start_line: start + 1,
            diff,
        });
    }

    resolved.sort_by_key(|hunk| (hunk.start_byte, hunk.start_line));
    let diff = resolved
        .iter()
        .map(|hunk| hunk.diff.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((replacements, diff))
}

impl Tool for EditPatchTool {
    const NAME: &'static str = "edit_patch";

    type Error = ToolError;
    type Args = EditPatchArgs;
    type Output = String;

    fn description(&self) -> String {
        "Edit a file with exact context-based patch hunks. Start each hunk with a line containing only '@@'; prefix each hunk line with ' ' (exact context), '-' (remove) or '+' (add). Context and removed lines must match the original file exactly, including whitespace and indentation; there is no fuzzy matching. Do not include read line-number prefixes such as '1: ' in patch lines. All hunks are validated against the original file, must match uniquely without overlapping, and are applied atomically. Set dry_run=true to validate and preview the diff without writing. On any validation error no changes are applied.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file (relative or absolute)" },
                "patch": { "type": "string", "description": "One or more exact hunks, each starting with '@@'. Prefix hunk lines with ' ' (context), '-' (remove) or '+' (add). Copy file text exactly; omit read line-number prefixes." },
                "dry_run": { "type": "boolean", "description": "Validate and return the diff without writing changes. Defaults to false." }
            },
            "required": ["path", "patch"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: EditPatchArgs,
    ) -> Result<String, ToolError> {
        let path = crate::fs::expand_tilde(&args.path);
        let dry_run = args.dry_run.unwrap_or(false);
        tracing::debug!(
            "tool edit_patch start: path={}, dry_run={}, patch_len={}",
            path,
            dry_run,
            args.patch.len(),
        );
        let coaching = check_perm_path(&self.permission, &self.ask_tx, "edit", &path).await?;

        let bytes = tokio::fs::read(&path).await.map_err(|error| {
            ToolError::Msg(format!(
                "No changes were applied to '{}': failed to read file: {error}",
                path
            ))
        })?;
        let raw = String::from_utf8(bytes).map_err(|error| {
            ToolError::Msg(format!(
                "No changes were applied to '{}': file is not valid UTF-8 (invalid byte at offset {}); edit_patch only edits UTF-8 text files.",
                path,
                error.utf8_error().valid_up_to()
            ))
        })?;
        let content = raw.replace("\r\n", "\n");

        let prepared = (|| -> Result<(usize, String, String), ToolError> {
            let hunks = parse_patch(&args.patch)?;
            let (mut replacements, diff) = resolve_hunks(&path, &content, &hunks)?;
            validate_replacements(&content, &mut replacements)?;
            let output = apply_replacements(&raw, &content, &replacements)?;
            if output == raw {
                return Err(ToolError::Msg(
                    "patch leaves the file unchanged".to_string(),
                ));
            }
            Ok((hunks.len(), output, diff))
        })();
        let (hunk_count, output, diff) = prepared.map_err(|error| {
            ToolError::Msg(format!("No changes were applied to '{}': {}", path, error))
        })?;

        if dry_run {
            tracing::debug!(
                "tool edit_patch dry_run done: path={}, hunks={}",
                path,
                hunk_count
            );
            let mut result = format!(
                "Dry run: no changes were applied to {}\n{} hunk(s) validated.\n\n{}",
                path, hunk_count, diff
            );
            if let Some(msg) = coaching {
                result = format!("{}\n\n{}", msg, result);
            }
            return Ok(result);
        }

        crate::fs::atomic_write(&path, &output).await?;
        crate::agent::tools::untrack_read_path(&path);

        tracing::debug!("tool edit_patch done: path={}, hunks={}", path, hunk_count);
        let mut result = format!("Applied {} hunk(s) to {}\n\n{}", hunk_count, path, diff);
        if let Some(msg) = coaching {
            result = format!("{}\n\n{}", msg, result);
        }

        #[cfg(feature = "lsp")]
        if let Some(lsp) = &self.lsp {
            let file = std::path::Path::new(&path);
            lsp.notify_changed(file).await;
            if let Some(block) = lsp.diagnostics_block_for_edit(file).await {
                result.push_str(&block);
            }
        }

        Ok(result)
    }
}
