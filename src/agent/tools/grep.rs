use ignore::WalkBuilder;
use regex::Regex;
use rig::tool::Tool;

use crate::agent::tools::{
    AskSender, GrepArgs, PermCheck, ToolError, check_perm, check_search_root, is_skip_dir,
    read_deny_filter,
};

pub struct GrepTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub max_results: u64,
}

impl GrepTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>, max_results: u64) -> Self {
        GrepTool {
            permission,
            ask_tx,
            max_results,
        }
    }

    pub(crate) fn glob_to_regex(glob: &str) -> String {
        let mut re = String::with_capacity(glob.len() * 2);
        for c in glob.chars() {
            match c {
                '.' => re.push_str("\\."),
                '*' => re.push_str(".*"),
                '?' => re.push('.'),
                '{' => re.push_str("(?:"),
                '}' => re.push(')'),
                ',' => re.push('|'),
                _ => re.push(c),
            }
        }
        re
    }

    pub(crate) fn is_binary(data: &[u8]) -> bool {
        data.iter().take(8192).any(|&b| b == 0)
    }
}

impl Tool for GrepTool {
    const NAME: &'static str = "grep";

    type Error = ToolError;
    type Args = GrepArgs;
    type Output = String;

    fn description(&self) -> String {
        "Search file contents using a regex pattern (Rust regex syntax). Respects .gitignore. Skips binary files, node_modules, and target.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regex pattern to search for (supports Rust regex syntax)"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search in (defaults to current working directory)"
                },
                "include": {
                    "type": "string",
                    "description": "Optional file glob pattern to filter (e.g. '*.rs', '*.{ts,tsx}')"
                },
                "context_lines": {
                    "type": "integer",
                    "description": "Number of context lines to show before and after each match (like grep -C)"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: GrepArgs,
    ) -> Result<String, ToolError> {
        tracing::debug!(
            "tool grep start: pattern={}, path={}, include={:?}",
            args.pattern,
            args.path.as_deref().unwrap_or("."),
            args.include,
        );
        let coaching = check_perm(&self.permission, &self.ask_tx, "grep", &args.pattern).await?;

        let search_path = crate::fs::expand_tilde(args.path.as_deref().unwrap_or("."));
        // The search root is a read of that directory tree: apply the read
        // tool's path rules (deny rules, outside-the-project Ask).
        let path_coaching = check_search_root(&self.permission, &self.ask_tx, &search_path).await?;
        let coaching = coaching.or(path_coaching);
        let deny_filter = read_deny_filter(&self.permission);

        let re = Regex::new(&args.pattern)
            .map_err(|e| ToolError::Msg(format!("Invalid regex pattern: {}", e)))?;
        let context = args.context_lines.unwrap_or(0);

        let include_re = args.include.as_ref().map(|g| {
            let pattern = format!("^(?:{})$", Self::glob_to_regex(g));
            Regex::new(&pattern).unwrap_or_else(|_| Regex::new(".*").unwrap())
        });

        let walker = WalkBuilder::new(&search_path)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .require_git(false)
            .hidden(false)
            .filter_entry(|entry| {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    !is_skip_dir(entry.file_name().to_str().unwrap_or(""))
                } else {
                    true
                }
            })
            .build();

        let max_results = self.max_results as usize;
        let mut file_count = 0;
        let mut files_with_matches: usize = 0;
        let mut all_results: Vec<String> = Vec::with_capacity(max_results.min(64));

        for entry in walker
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter(|e| deny_filter.as_ref().is_none_or(|f| !f.is_denied(e.path())))
        {
            if all_results.len() >= max_results {
                break;
            }

            if let Some(ref re_include) = include_re {
                let fname = entry.file_name().to_string_lossy();
                if !re_include.is_match(&fname) {
                    continue;
                }
            }

            if let Ok(meta) = entry.metadata()
                && meta.len() > 10 * 1024 * 1024
            {
                continue;
            }

            let path_str = entry.path().to_string_lossy().to_string();

            match tokio::fs::read(entry.path()).await {
                Ok(data) => {
                    if Self::is_binary(&data) {
                        continue;
                    }
                    file_count += 1;
                    let content = String::from_utf8_lossy(&data);
                    let lines: Vec<&str> = content.lines().collect();
                    let total = lines.len();

                    let match_lines: Vec<usize> = lines
                        .iter()
                        .enumerate()
                        .filter(|(_, l)| re.is_match(l))
                        .map(|(i, _)| i)
                        .collect();

                    if match_lines.is_empty() {
                        continue;
                    }
                    files_with_matches += 1;

                    if context == 0 {
                        for &ml in &match_lines {
                            all_results.push(format!("{}:{}:{}", path_str, ml + 1, lines[ml]));
                            if all_results.len() >= max_results {
                                break;
                            }
                        }
                    } else {
                        let mut shown = vec![false; total];
                        for &ml in &match_lines {
                            let start = ml.saturating_sub(context);
                            let end = (ml + 1 + context).min(total);
                            for s in &mut shown[start..end] {
                                *s = true;
                            }
                        }

                        let mut i = 0;
                        while i < total && all_results.len() < max_results {
                            if !shown[i] {
                                i += 1;
                                continue;
                            }

                            if !all_results.is_empty() {
                                all_results.push("--".to_string());
                            }

                            while i < total && shown[i] && all_results.len() < max_results {
                                let is_match = match_lines.binary_search(&i).is_ok();
                                let sep = if is_match { ':' } else { '-' };
                                all_results.push(format!(
                                    "{}-{}{} {}",
                                    path_str,
                                    i + 1,
                                    sep,
                                    lines[i]
                                ));
                                i += 1;
                            }
                        }
                    }
                }
                Err(_) => continue,
            }
        }

        if all_results.is_empty() {
            let msg = "No matches found.".to_string();
            return Ok(match coaching {
                Some(c) => format!("{}\n\n{}", c, msg),
                None => msg,
            });
        }

        let total = all_results.len();
        let truncated = total >= max_results;
        let result = if truncated {
            format!(
                "{} results (showing first {}, searched {} files):\n{}\n\n[truncated after {} matches — {} more matches; narrow the pattern or restrict to a path]",
                total,
                max_results,
                file_count,
                all_results.join("\n"),
                max_results,
                total - max_results
            )
        } else {
            format!(
                "{} results (searched {} files):\n{}",
                total,
                file_count,
                all_results.join("\n")
            )
        };

        // Add a "consider task" hint when results span multiple files and the
        // count is non-trivial. The agent sees this at the moment it decides
        // its next action, which is the highest-leverage point in the loop.
        // Suppressed when truncated, since the truncation hint already steers
        // the agent toward narrowing or task.
        let result = if !truncated && total >= 10 && files_with_matches >= 2 {
            format!(
                "{}\n\n[{} matches across {} files; for cross-file enumeration or synthesis, `task` returns a verified summary in one call]",
                result, total, files_with_matches,
            )
        } else {
            result
        };

        tracing::debug!(
            "tool grep done: files_searched={}, files_with_matches={}, total_matches={}, truncated={}",
            file_count,
            files_with_matches,
            total,
            truncated,
        );

        Ok(match coaching {
            Some(c) => format!("{}\n\n{}", c, result),
            None => result,
        })
    }
}
