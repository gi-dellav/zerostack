use rig::tool::Tool;

use crate::agent::tools::crc::crc32_hex;
use crate::agent::tools::{
    AskSender, EditArgs, EditBlock, EditOp, NormalizedText, PermCheck, ToolError, check_perm_path,
    edit_system, levenshtein_similarity, normalize_whitespace,
};
use crate::config::types::EditSystem;
#[cfg(feature = "lsp")]
use crate::extras::lsp::LspManager;

pub struct EditTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    /// When `Some`, edited files are synced to their language server and
    /// fresh diagnostics are appended to the tool result.
    #[cfg(feature = "lsp")]
    pub lsp: Option<LspManager>,
}

impl EditTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>) -> Self {
        EditTool {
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

// ── V1: Similarity (SEARCH/REPLACE) ──────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParsePhase {
    BetweenBlocks,
    Search,
    Replace,
}

fn is_delimiter_like(trimmed: &str) -> bool {
    trimmed.starts_with("<<<<<<<")
        || trimmed.starts_with("=======")
        || trimmed.starts_with(">>>>>>>")
}

/// Prefix an error from the prepare phase (read, parse, match, validate,
/// apply) so it is clear that nothing was written, mirroring `edit_patch`.
fn no_changes(path: &str, err: ToolError) -> ToolError {
    let ToolError::Msg(msg) = err;
    ToolError::Msg(format!("No changes were applied to '{path}': {msg}"))
}

fn malformed_delimiter_error(line_num: usize, trimmed: &str, expected: &str) -> ToolError {
    ToolError::Msg(format!(
        "Line {line_num}: malformed SEARCH/REPLACE delimiter '{trimmed}'. Expected {expected}."
    ))
}

pub(crate) fn parse_blocks(raw: &str) -> Result<Vec<EditBlock>, ToolError> {
    let has_delimiter = raw.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "<<<<<<< SEARCH" || is_delimiter_like(trimmed)
    });
    if !has_delimiter {
        return Err(ToolError::Msg(
            "No SEARCH/REPLACE blocks found. Use format:\n<<<<<<< SEARCH\nexisting code to find\n=======\nreplacement code\n>>>>>>> REPLACE\n\nMultiple blocks can be included for editing different parts of the same file."
                .to_string(),
        ));
    }

    let mut blocks = Vec::new();
    let mut search_lines: Vec<String> = Vec::new();
    let mut replace_lines: Vec<String> = Vec::new();
    let mut phase = ParsePhase::BetweenBlocks;

    for (idx, line) in raw.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = line.trim();
        match phase {
            ParsePhase::BetweenBlocks => {
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed == "<<<<<<< SEARCH" {
                    search_lines.clear();
                    replace_lines.clear();
                    phase = ParsePhase::Search;
                } else {
                    return Err(malformed_delimiter_error(
                        line_num,
                        trimmed,
                        "a blank line or '<<<<<<< SEARCH'",
                    ));
                }
            }
            ParsePhase::Search => {
                if trimmed == "<<<<<<< SEARCH" {
                    return Err(ToolError::Msg(format!(
                        "Line {line_num}: nested SEARCH/REPLACE block detected ('{trimmed}'). Close each block with >>>>>>> REPLACE before starting a new one."
                    )));
                }
                if trimmed == "=======" {
                    phase = ParsePhase::Replace;
                } else if is_delimiter_like(trimmed) {
                    return Err(malformed_delimiter_error(
                        line_num,
                        trimmed,
                        "'=======' to separate SEARCH from REPLACE",
                    ));
                } else {
                    search_lines.push(line.to_string());
                }
            }
            ParsePhase::Replace => {
                if trimmed == ">>>>>>> REPLACE" {
                    let search = search_lines.join("\n");
                    if search.is_empty() {
                        return Err(ToolError::Msg(format!(
                            "Block {} has empty search text. Each block must have a non-empty SEARCH section.",
                            blocks.len() + 1
                        )));
                    }
                    blocks.push(EditBlock {
                        search,
                        replace: replace_lines.join("\n"),
                    });
                    phase = ParsePhase::BetweenBlocks;
                } else if is_delimiter_like(trimmed) {
                    return Err(malformed_delimiter_error(
                        line_num,
                        trimmed,
                        "'>>>>>>> REPLACE' to close the block",
                    ));
                } else {
                    replace_lines.push(line.to_string());
                }
            }
        }
    }

    if phase != ParsePhase::BetweenBlocks {
        return Err(ToolError::Msg(
            "Unclosed SEARCH/REPLACE block. Each block must end with >>>>>>> REPLACE.".to_string(),
        ));
    }

    if blocks.is_empty() {
        return Err(ToolError::Msg(
            "No SEARCH/REPLACE blocks found. Use format:\n<<<<<<< SEARCH\nexisting code to find\n=======\nreplacement code\n>>>>>>> REPLACE\n\nMultiple blocks can be included for editing different parts of the same file."
                .to_string(),
        ));
    }

    Ok(blocks)
}

/// A replacement resolved against the LF-normalised file content: the byte
/// range `start..end` is replaced by `text`. `label` names the block or edit
/// operation it came from, for error messages.
pub(crate) struct Replacement {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub label: String,
}

/// Upper bound on the work the fuzzy matcher may do, in Levenshtein matrix
/// cells (search chars × window chars, summed over all windows). Above it the
/// fuzzy step is skipped and the usual not-found error is returned, so a huge
/// SEARCH block against a huge file cannot stall the edit for seconds.
pub(crate) const FUZZY_MATCH_BUDGET: u64 = 100_000_000;

/// A fuzzy window scoring within this margin of the best one (and not
/// overlapping it) makes the match ambiguous.
pub(crate) const FUZZY_AMBIGUITY_MARGIN: f64 = 0.03;

const FUZZY_APPLY_THRESHOLD: f64 = 0.85;
const FUZZY_SUGGEST_THRESHOLD: f64 = 0.60;

pub(crate) enum MatchResult {
    Exact(usize),
    Normalized(usize, usize),
    FuzzyApply(usize, usize, f64),
    FuzzySuggest(usize, f64, String),
    /// More than one candidate location (byte offsets into the content).
    /// `how` describes the matching step that found them ("" for exact).
    Ambiguous {
        how: String,
        starts: Vec<usize>,
    },
    NotFound,
}

/// Byte offset of the start of every line (always includes 0).
fn line_starts(content: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(content.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

/// Byte range of the 1-based inclusive line range `start_line..=end_line`,
/// excluding the newline that terminates `end_line`. `None` when the range is
/// empty, reversed, or out of bounds.
fn line_range_to_byte_range(
    content: &str,
    starts: &[usize],
    start_line: usize,
    end_line: usize,
) -> Option<(usize, usize)> {
    if start_line == 0 || start_line > end_line || end_line > content.lines().count() {
        return None;
    }
    let byte_start = starts[start_line - 1];
    let byte_end = match starts.get(end_line) {
        Some(&next) => next - 1,
        None => content.len(),
    };
    Some((byte_start, byte_end))
}

/// Estimated Levenshtein cost of sliding a `search_chars`-long pattern over
/// every `window`-line window of lines with the given char counts.
pub(crate) fn fuzzy_cost(search_chars: usize, line_chars: &[usize], window: usize) -> u64 {
    if window == 0 || line_chars.len() < window {
        return 0;
    }
    let mut window_chars: u64 =
        line_chars[..window].iter().map(|&c| c as u64).sum::<u64>() + (window as u64 - 1);
    let mut total = window_chars;
    for i in window..line_chars.len() {
        window_chars = window_chars + line_chars[i] as u64 - line_chars[i - window] as u64;
        total = total.saturating_add(window_chars);
    }
    total.saturating_mul(search_chars as u64)
}

pub(crate) fn find_best_match(content: &str, search: &str) -> MatchResult {
    // Step 1: exact match in original content
    let exact: Vec<usize> = content.match_indices(search).map(|(i, _)| i).collect();
    match exact.len() {
        0 => {}
        1 => return MatchResult::Exact(exact[0]),
        _ => {
            return MatchResult::Ambiguous {
                how: String::new(),
                starts: exact,
            };
        }
    }

    // Step 2: normalized match in full text
    let content_norm = NormalizedText::new(content);
    let search_norm = normalize_whitespace(search);
    if !search_norm.is_empty() {
        let found: Vec<(usize, usize)> = content_norm
            .text
            .match_indices(&search_norm)
            .filter_map(|(pos, _)| content_norm.original_range(pos, search_norm.len()))
            .collect();
        match found.len() {
            0 => {}
            1 => return MatchResult::Normalized(found[0].0, found[0].1),
            _ => {
                return MatchResult::Ambiguous {
                    how: " after whitespace normalization".to_string(),
                    starts: found.into_iter().map(|(s, _)| s).collect(),
                };
            }
        }
    }

    // Step 3: fuzzy line-level matching
    let search_lines: Vec<&str> = search.lines().collect();
    let content_lines: Vec<&str> = content.lines().collect();
    let n = search_lines.len();

    if n == 0 || content_lines.len() < n {
        return MatchResult::NotFound;
    }

    let search_norm_joined = search_lines
        .iter()
        .map(|l| normalize_whitespace(l))
        .collect::<Vec<_>>()
        .join("\n");
    let norm_lines: Vec<String> = content_lines
        .iter()
        .map(|l| normalize_whitespace(l))
        .collect();
    let norm_line_chars: Vec<usize> = norm_lines.iter().map(|l| l.chars().count()).collect();
    let search_chars = search_norm_joined.chars().count();

    if fuzzy_cost(search_chars, &norm_line_chars, n) > FUZZY_MATCH_BUDGET {
        tracing::debug!(
            search_chars,
            lines = content_lines.len(),
            "edit: fuzzy matching skipped, input exceeds budget"
        );
        return MatchResult::NotFound;
    }

    let mut sims = Vec::with_capacity(content_lines.len() - n + 1);
    for start in 0..=content_lines.len() - n {
        let window_chars: usize = norm_line_chars[start..start + n].iter().sum::<usize>() + (n - 1);
        // Levenshtein distance is at least the length difference, so this
        // is an upper bound on the similarity: windows that cannot reach the
        // suggestion threshold are skipped without changing the outcome.
        let max_len = search_chars.max(window_chars);
        if max_len > 0 {
            let bound = 1.0 - search_chars.abs_diff(window_chars) as f64 / max_len as f64;
            if bound < FUZZY_SUGGEST_THRESHOLD {
                sims.push(0.0);
                continue;
            }
        }
        let window_norm = norm_lines[start..start + n].join("\n");
        sims.push(levenshtein_similarity(&search_norm_joined, &window_norm));
    }

    // First window with the highest similarity.
    let (best_start, best_sim) =
        sims.iter()
            .copied()
            .enumerate()
            .fold(
                (0usize, 0.0f64),
                |acc, (i, s)| if s > acc.1 { (i, s) } else { acc },
            );

    if best_sim >= FUZZY_APPLY_THRESHOLD {
        // Other non-overlapping windows scoring nearly as well mean the
        // block exists more than once (near-duplicates): refuse to guess.
        let mut order: Vec<usize> = (0..sims.len())
            .filter(|&i| sims[i] >= best_sim - FUZZY_AMBIGUITY_MARGIN)
            .collect();
        order.sort_by(|&a, &b| sims[b].total_cmp(&sims[a]).then(a.cmp(&b)));
        let mut picked: Vec<usize> = Vec::new();
        for i in order {
            if picked.iter().all(|&p| p.abs_diff(i) >= n) {
                picked.push(i);
            }
        }
        let starts = line_starts(content);
        if picked.len() > 1 {
            picked.sort_unstable();
            return MatchResult::Ambiguous {
                how: format!(" by fuzzy matching (best {:.0}% similar)", best_sim * 100.0),
                starts: picked.into_iter().map(|i| starts[i]).collect(),
            };
        }
        match line_range_to_byte_range(content, &starts, best_start + 1, best_start + n) {
            Some((s, e)) => MatchResult::FuzzyApply(s, e, best_sim),
            None => MatchResult::NotFound,
        }
    } else if best_sim >= FUZZY_SUGGEST_THRESHOLD {
        let preview: String = search_lines
            .iter()
            .take(3)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        MatchResult::FuzzySuggest(best_start + 1, best_sim, preview)
    } else {
        MatchResult::NotFound
    }
}

/// "  Line N: text" for each byte offset, used in ambiguity errors.
fn describe_matches(content: &str, byte_starts: &[usize]) -> String {
    let starts = line_starts(content);
    byte_starts
        .iter()
        .map(|&byte_idx| {
            let line_num = match starts.binary_search(&byte_idx) {
                Ok(i) => i + 1,
                Err(i) => i,
            };
            let ls = starts.get(line_num - 1).copied().unwrap_or(0);
            let le = content[ls..]
                .find('\n')
                .map(|e| ls + e)
                .unwrap_or(content.len());
            let text: String = content[ls..le].chars().take(100).collect();
            format!("  Line {}: {}", line_num, text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn handle_similarity(
    path: &str,
    block: &str,
    content: &str,
) -> Result<(Vec<String>, Vec<Replacement>), ToolError> {
    let blocks = parse_blocks(block)?;

    let mut notes = Vec::new();
    let mut resolved: Vec<Replacement> = Vec::new();

    for (i, blk) in blocks.iter().enumerate() {
        let label = if blocks.len() > 1 {
            format!("Block {}: ", i + 1)
        } else {
            String::new()
        };
        let mut push = |start: usize, end: usize, text: String| {
            resolved.push(Replacement {
                start,
                end,
                text,
                label: format!("Block {}", i + 1),
            });
        };

        match find_best_match(content, &blk.search) {
            MatchResult::Exact(pos) => {
                push(pos, pos + blk.search.len(), blk.replace.clone());
            }
            MatchResult::Normalized(start, end) => {
                let mut replace = blk.replace.clone();
                if end > start
                    && content.as_bytes().get(end - 1) == Some(&b'\n')
                    && !replace.ends_with('\n')
                {
                    replace.push('\n');
                }
                push(start, end, replace);
                notes.push("matched after whitespace normalization".to_string());
            }
            MatchResult::FuzzyApply(start, end, sim) => {
                push(start, end, blk.replace.clone());
                notes.push(format!("fuzzy match, {:.0}% similarity", sim * 100.0));
            }
            MatchResult::Ambiguous { how, starts } => {
                return Err(ToolError::Msg(format!(
                    "{label}search text matched {} times in {}{}:\n{}\n\nAdd more surrounding context to the SEARCH block to make it unique.",
                    starts.len(),
                    path,
                    how,
                    describe_matches(content, &starts),
                )));
            }
            MatchResult::FuzzySuggest(line, sim, preview) => {
                return Err(ToolError::Msg(format!(
                    "{label}search text not found in '{}'. Closest match at line {}, {:.0}% similar:\n  {}\n\nRead the file around that area, copy the exact text, and retry the edit.",
                    path,
                    line,
                    sim * 100.0,
                    preview,
                )));
            }
            MatchResult::NotFound => {
                return Err(ToolError::Msg(format!(
                    "{label}search text not found in '{}'.\nRead the file and copy the exact text for the SEARCH block, ensuring whitespace and indentation match.",
                    path,
                )));
            }
        }
    }

    Ok((notes, resolved))
}

// ── V2: Hashedit (tag-based) ────────────────────────────────────────────

fn parse_tagged_line(raw: &str) -> Option<(usize, String)> {
    let stripped = raw.trim_start_matches([' ', '\t']);
    let (num_tag, _content) = stripped.split_once(' ')?;
    let (num_str, tag) = num_tag.split_once('|')?;
    let line_num: usize = num_str.parse().ok()?;
    if tag.len() != 8 || !tag.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((line_num, tag.to_string()))
}

fn extract_line_info(lines_raw: &str) -> Result<Vec<(usize, String)>, ToolError> {
    let mut result = Vec::new();
    for line in lines_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (line_num, tag) = parse_tagged_line(line).ok_or_else(|| {
            ToolError::Msg(format!(
                "Invalid tagged line format. Expected 'N|TAG content', got: '{}'",
                trimmed
            ))
        })?;
        result.push((line_num, tag));
    }
    if result.is_empty() {
        return Err(ToolError::Msg(
            "No valid tagged lines found. Copy lines from the read output exactly.".to_string(),
        ));
    }
    Ok(result)
}

fn validate_tag(content_lines: &[&str], line_num: usize, tag: &str) -> Result<(), ToolError> {
    let actual = line_num
        .checked_sub(1)
        .and_then(|idx| content_lines.get(idx))
        .ok_or_else(|| {
            ToolError::Msg(format!(
                "Line {} is out of range (file has {} lines; lines are numbered from 1)",
                line_num,
                content_lines.len()
            ))
        })?;
    let expected = crc32_hex(actual.as_bytes());
    if expected != tag {
        return Err(ToolError::Msg(format!(
            "Tag mismatch at line {}: expected {} but line content has tag {}. The file may have changed. Re-read and retry.",
            line_num, tag, expected
        )));
    }
    Ok(())
}

fn handle_hashedit(
    path: &str,
    file_crc: &str,
    edits: &[EditOp],
    content: &str,
) -> Result<(Vec<String>, Vec<Replacement>), ToolError> {
    // Validate file-level CRC
    let actual_crc = crc32_hex(content.as_bytes());
    if actual_crc != file_crc {
        return Err(ToolError::Msg(format!(
            "File CRC mismatch for '{}': expected {} but file now has {}. The file has changed since the read. Re-read and retry.",
            path, file_crc, actual_crc
        )));
    }

    let content_lines: Vec<&str> = content.lines().collect();
    let starts = line_starts(content);
    let notes = Vec::new();
    let mut ranges = Vec::new();

    for (i, op) in edits.iter().enumerate() {
        let label = if edits.len() > 1 {
            format!("Edit {}: ", i + 1)
        } else {
            String::new()
        };

        let (start_line, end_line) = match (&op.line, &op.lines) {
            (Some(single_line), None) => {
                let (line_num, tag) = parse_tagged_line(single_line).ok_or_else(|| {
                    ToolError::Msg(format!(
                        "{}invalid tagged line format. Expected 'N|TAG content', got: '{}'",
                        label, single_line
                    ))
                })?;
                validate_tag(&content_lines, line_num, &tag)
                    .map_err(|e| ToolError::Msg(format!("{}{}", label, e)))?;
                (line_num, line_num)
            }
            (None, Some(multi_lines)) => {
                let entries = extract_line_info(multi_lines)?;
                for &(line_num, ref tag) in &entries {
                    validate_tag(&content_lines, line_num, tag)
                        .map_err(|e| ToolError::Msg(format!("{}{}", label, e)))?;
                }
                if let Some(w) = entries.windows(2).find(|w| w[1].0 < w[0].0) {
                    return Err(ToolError::Msg(format!(
                        "{}'lines' must be in file order: line {} is followed by line {}. Copy the tagged lines from the read output top to bottom.",
                        label, w[0].0, w[1].0
                    )));
                }
                (entries[0].0, entries[entries.len() - 1].0)
            }
            (Some(_), Some(_)) => {
                return Err(ToolError::Msg(format!(
                    "{}both 'line' and 'lines' specified — use only one",
                    label
                )));
            }
            (None, None) => {
                return Err(ToolError::Msg(format!(
                    "{}neither 'line' nor 'lines' specified — provide one",
                    label
                )));
            }
        };

        let (byte_start, byte_end) =
            line_range_to_byte_range(content, &starts, start_line, end_line).ok_or_else(|| {
                ToolError::Msg(format!(
                    "{}invalid line range {}..{} (file has {} lines)",
                    label,
                    start_line,
                    end_line,
                    content_lines.len()
                ))
            })?;
        ranges.push(Replacement {
            start: byte_start,
            end: byte_end,
            text: op.text.clone(),
            label: format!("Edit {}", i + 1),
        });
    }

    Ok((notes, ranges))
}

// ── Applying replacements ───────────────────────────────────────────────

/// 1-based line number of byte offset `pos`.
fn line_of(content: &str, pos: usize) -> usize {
    content.as_bytes()[..pos.min(content.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// Sort replacements by position and check that each one is a valid,
/// char-boundary-aligned range inside `content` and that no two overlap.
pub(crate) fn validate_replacements(
    content: &str,
    reps: &mut [Replacement],
) -> Result<(), ToolError> {
    for r in reps.iter() {
        if r.start > r.end
            || r.end > content.len()
            || !content.is_char_boundary(r.start)
            || !content.is_char_boundary(r.end)
        {
            return Err(ToolError::Msg(format!(
                "Internal error: {} resolved to an invalid range {}..{} (file is {} bytes). Re-read the file and retry.",
                r.label,
                r.start,
                r.end,
                content.len()
            )));
        }
    }
    reps.sort_by_key(|r| (r.start, r.end));
    for w in reps.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if b.start < a.end || b.start == a.start {
            return Err(ToolError::Msg(format!(
                "{} (lines {}-{}) and {} (lines {}-{}) overlap. Each edit must change a separate region of the file; merge overlapping changes into a single edit.",
                a.label,
                line_of(content, a.start),
                line_of(content, a.end),
                b.label,
                line_of(content, b.start),
                line_of(content, b.end),
            )));
        }
    }
    Ok(())
}

/// Line-ending layout of the raw file, used to map offsets in the
/// LF-normalised content back to the raw bytes and to pick the ending for
/// newly inserted lines.
pub(crate) struct LineEndings {
    /// Normalised offsets of every `\n` that was `\r\n` on disk (sorted).
    crlf_at: Vec<usize>,
    /// Ending used for inserted lines when no local ending applies.
    dominant: &'static str,
}

impl LineEndings {
    pub(crate) fn scan(raw: &str) -> Self {
        let bytes = raw.as_bytes();
        let mut crlf_at = Vec::new();
        let mut lf = 0usize;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                if i > 0 && bytes[i - 1] == b'\r' {
                    // Each earlier CRLF (and this one) loses its `\r`.
                    crlf_at.push(i - crlf_at.len() - 1);
                } else {
                    lf += 1;
                }
            }
        }
        let dominant = if !crlf_at.is_empty() && crlf_at.len() >= lf {
            "\r\n"
        } else {
            "\n"
        };
        LineEndings { crlf_at, dominant }
    }

    fn is_crlf(&self, norm_pos: usize) -> bool {
        self.crlf_at.binary_search(&norm_pos).is_ok()
    }

    /// Raw offset of normalised offset `pos`.
    fn to_raw(&self, pos: usize) -> usize {
        pos + self.crlf_at.partition_point(|&x| x < pos)
    }

    /// Ending for newlines inside a replacement of `start..end`: the
    /// majority ending of the replaced lines, else the ending of the line
    /// the range sits on, else the file's dominant ending.
    fn ending_for(&self, content: &str, start: usize, end: usize) -> &'static str {
        let (mut crlf, mut lf) = (0usize, 0usize);
        for (i, _) in content[start..end].match_indices('\n') {
            if self.is_crlf(start + i) {
                crlf += 1;
            } else {
                lf += 1;
            }
        }
        if crlf > lf {
            return "\r\n";
        }
        if lf > crlf {
            return "\n";
        }
        if crlf == 0
            && let Some(i) = content[end..].find('\n')
        {
            return if self.is_crlf(end + i) { "\r\n" } else { "\n" };
        }
        self.dominant
    }
}

/// Apply sorted, validated replacements (offsets into the LF-normalised
/// `content`) to the `raw` file text. Untouched bytes, including each
/// line's original ending, are copied verbatim.
pub(crate) fn apply_replacements(
    raw: &str,
    content: &str,
    reps: &[Replacement],
) -> Result<String, ToolError> {
    let endings = LineEndings::scan(raw);
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    for r in reps {
        let (rs, re) = (endings.to_raw(r.start), endings.to_raw(r.end));
        let before = raw.get(cursor..rs).filter(|_| raw.is_char_boundary(re));
        let Some(before) = before else {
            return Err(ToolError::Msg(
                "Internal error: edit range exceeds file bounds. The file may have changed. Re-read and retry."
                    .to_string(),
            ));
        };
        out.push_str(before);
        let text = r.text.replace("\r\n", "\n");
        match endings.ending_for(content, r.start, r.end) {
            "\n" => out.push_str(&text),
            ending => out.push_str(&text.replace('\n', ending)),
        }
        cursor = re;
    }
    out.push_str(raw.get(cursor..).unwrap_or(""));
    Ok(out)
}

// ── Tool implementation ──────────────────────────────────────────────────

impl Tool for EditTool {
    const NAME: &'static str = "edit";

    type Error = ToolError;
    type Args = EditArgs;
    type Output = String;

    fn description(&self) -> String {
        match edit_system() {
            EditSystem::Similarity | EditSystem::Patch => "Edit a file using aider-style SEARCH/REPLACE blocks. Each block finds exact text and replaces it. Multiple blocks in one call are applied atomically. If the search text is not an exact match, whitespace normalization and fuzzy matching are attempted as fallbacks.".to_string(),
            EditSystem::Hashedit => "Edit a file using tag-based line references. Copy tagged lines from read output. Edit is CAS-guarded via file-level CRC-32 hash. All edits in one call are applied atomically.".to_string(),
        }
    }

    fn parameters(&self) -> serde_json::Value {
        match edit_system() {
            EditSystem::Similarity | EditSystem::Patch => serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file (relative or absolute)" },
                    "block": { "type": "string", "description": "One or more SEARCH/REPLACE blocks:\n<<<<<<< SEARCH\nexisting code to find\n=======\nreplacement code\n>>>>>>> REPLACE\n\nInclude multiple blocks for separate edits to the same file." }
                },
                "required": ["path", "block"]
            }),
            EditSystem::Hashedit => serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file (relative or absolute)" },
                    "file_crc": { "type": "string", "description": "8-char hex CRC-32 from the read output header [CRC: ...]" },
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "line": { "type": "string", "description": "For single-line edits: copy-paste the tagged line from read output. Format: 'N|TAG content'" },
                                "lines": { "type": "string", "description": "For range edits: copy-paste multiple tagged lines from read output. Newline-separated." },
                                "text": { "type": "string", "description": "Replacement text. Use empty string to delete." }
                            },
                            "required": ["text"]
                        },
                        "description": "Array of edit operations"
                    }
                },
                "required": ["path", "file_crc", "edits"]
            }),
        }
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: EditArgs,
    ) -> Result<String, ToolError> {
        let path = crate::fs::expand_tilde(&args.path);
        let es = edit_system();
        tracing::debug!(
            "tool edit start: path={}, mode={:?}, has_block={}, has_edits={}",
            path,
            es,
            args.block.is_some(),
            args.edits.as_ref().map(|e| e.len()).unwrap_or(0),
        );
        let coaching = check_perm_path(&self.permission, &self.ask_tx, "edit", &path).await?;

        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| no_changes(&path, e.into()))?;
        // Refuse non-UTF-8 files (like the read tool does): a lossy decode
        // followed by a whole-file rewrite would turn every invalid byte
        // into U+FFFD.
        let raw = String::from_utf8(bytes).map_err(|e| {
            no_changes(
                &path,
                ToolError::Msg(format!(
                    "'{}' is not valid UTF-8 (invalid byte at offset {}); the edit tool only edits UTF-8 text files and will not modify it.",
                    path,
                    e.utf8_error().valid_up_to()
                )),
            )
        })?;
        // Matching and hashedit CRCs work on LF-normalised text; offsets are
        // mapped back to `raw` when applying, so each line keeps its ending.
        let content = raw.replace("\r\n", "\n");

        // Determine mode: V1 (block) or V2 (edits)
        let (notes, mut reps) = if let Some(ref block) = args.block {
            // Fuzzy matching is CPU-bound; keep it off the async runtime.
            let (p, b, c) = (path.clone(), block.clone(), content.clone());
            tokio::task::spawn_blocking(move || handle_similarity(&p, &b, &c))
                .await
                .map_err(|e| {
                    no_changes(
                        &path,
                        ToolError::Msg(format!("edit matching failed: {}", e)),
                    )
                })?
                .map_err(|e| no_changes(&path, e))?
        } else if let (Some(file_crc), Some(edits)) = (&args.file_crc, &args.edits) {
            handle_hashedit(&path, file_crc, edits, &content).map_err(|e| no_changes(&path, e))?
        } else if args.block.is_some() {
            // block was Some but empty or parse failed — handle_similarity already errored
            unreachable!()
        } else {
            return Err(ToolError::Msg(
                "Provide either 'block' (SEARCH/REPLACE) or 'file_crc'+'edits' (hashedit). Use /editsys to check the current mode."
                    .to_string(),
            ));
        };

        let edit_count = reps.len();
        validate_replacements(&content, &mut reps).map_err(|e| no_changes(&path, e))?;
        let output = apply_replacements(&raw, &content, &reps).map_err(|e| no_changes(&path, e))?;

        crate::fs::atomic_write(&path, &output).await?;
        crate::agent::tools::untrack_read_path(&path);

        tracing::debug!(
            "tool edit done: path={}, edit_count={}, notes={}",
            path,
            edit_count,
            notes.len(),
        );
        let mut result = format!("Applied {} edit(s) to {}", edit_count, path);
        for note in &notes {
            result.push_str(&format!("\n  Note: {}", note));
        }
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
