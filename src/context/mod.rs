use std::collections::HashMap;
use std::path::{Path, PathBuf};

use include_dir::Dir;
use smallvec::SmallVec;

use crate::session::storage;

pub mod prompts;
pub mod themes;

pub(crate) fn load_embedded_files(embedded: &Dir, ext: &str) -> Vec<(String, String)> {
    let mut results = Vec::new();
    for file in embedded.files() {
        if file.path().extension().is_some_and(|e| e == ext)
            && let Some(name) = file.path().file_stem().and_then(|s| s.to_str())
            && let Some(content) = file.contents_utf8()
        {
            results.push((name.to_string(), content.to_string()));
        }
    }
    results
}

pub(crate) fn load_dir_files(dir: &Path, ext: &str) -> Vec<(String, String)> {
    let mut results = Vec::new();
    if dir.exists()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == ext)
                && let Some(name) = path.file_stem().and_then(|s| s.to_str())
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                results.push((name.to_string(), content));
            }
        }
    }
    results
}

/// Names of embedded files whose counterpart in `dest` is missing or has
/// different content. Sorted for stable output.
pub(crate) fn embedded_changed_files(embedded: &Dir, dest: &Path) -> Vec<String> {
    let mut changed = Vec::new();
    for file in embedded.files() {
        if let Some(name) = file.path().file_name().and_then(|s| s.to_str()) {
            let differs = match (
                std::fs::read_to_string(dest.join(name)),
                file.contents_utf8(),
            ) {
                (Ok(existing), Some(content)) => existing != content,
                // Unreadable on-disk file or non-UTF8 embedded file: treat as
                // changed so a regen rewrites it.
                _ => true,
            };
            if differs {
                changed.push(name.to_string());
            }
        }
    }
    changed.sort();
    changed
}

/// Copy embedded files into `dest`, writing only files whose content
/// actually differs (missing or changed). Returns the number of files
/// written. Files in `dest` that are not part of the embedded set (user
/// customizations) are left untouched.
pub(crate) fn copy_embedded_to(embedded: &Dir, dest: &Path) -> anyhow::Result<usize> {
    std::fs::create_dir_all(dest)?;
    let mut written = 0;
    for file in embedded.files() {
        if let Some(name) = file.path().file_name().and_then(|s| s.to_str()) {
            let dest_path = dest.join(name);
            if let Some(content) = file.contents_utf8() {
                if std::fs::read_to_string(&dest_path)
                    .map(|existing| existing == content)
                    .unwrap_or(false)
                {
                    continue;
                }
                std::fs::write(&dest_path, content)?;
                written += 1;
            }
        }
    }
    Ok(written)
}

#[derive(Clone)]
pub struct ContextFiles {
    pub agents: Option<String>,
    pub prompts: HashMap<String, String>,
    /// Reserved `system.md` prompt override for the base system prompt.
    pub system_prompt: Option<String>,
    pub current_prompt: Option<String>,
    pub current_prompt_name: Option<String>,
    /// Extra prompts dirs (`--prompts-dir` / `ZS_PROMPTS_DIR`), preserved so
    /// reloads and `/regen-prompts` keep CLI precedence. Highest precedence
    /// last, mirroring [`prompts::load_with_extra`].
    pub extra_prompts_dirs: Vec<PathBuf>,
    pub themes: HashMap<String, String>,
    pub current_theme_name: Option<String>,
    pub extra_files: Vec<std::path::PathBuf>,
    pub one_shot_restore: Option<String>,
    pub chain_declined: Vec<String>,
    #[cfg(feature = "memory")]
    pub memory: Option<String>,
    #[cfg(feature = "archmd")]
    pub architecture: Option<String>,
}

impl ContextFiles {
    #[cfg(feature = "git-worktree")]
    pub fn reload(&mut self) {
        self.agents = walk_context_files().0;
        #[cfg(feature = "archmd")]
        {
            self.architecture = walk_context_files().1;
        }
        let mut prompt_map = prompts::load_with_extra(&self.extra_prompts_dirs);
        self.system_prompt = prompt_map.remove("system");
        self.prompts = prompt_map;
        if let Some(name) = &self.current_prompt_name {
            self.current_prompt = self.prompts.get(name).cloned();
        }
        self.themes = themes::load();
        self.current_theme_name = crate::session::storage::load_theme_name();
        #[cfg(feature = "memory")]
        {
            self.memory = crate::extras::memory::Mem::open().context_block();
        }
    }
}

/// Load context files (AGENTS.md, prompts, themes). Kept for call sites
/// without CLI prompts dirs (tests, headless test harness); production
/// entry is [`load_with_prompts_dirs`]. Both share the same body, so they
/// cannot drift apart.
#[allow(dead_code)]
pub fn load(no_context_files: bool) -> ContextFiles {
    load_with_prompts_dirs(no_context_files, &[])
}

/// Same as [`load`], with extra prompts dirs layered over
/// `.zerostack/prompts/` (highest precedence last).
pub fn load_with_prompts_dirs(
    no_context_files: bool,
    extra_prompts_dirs: &[PathBuf],
) -> ContextFiles {
    if let Err(e) = prompts::ensure_global() {
        tracing::warn!("failed to install default prompts: {e}");
    }
    if let Err(e) = themes::ensure_global() {
        tracing::warn!("failed to install default themes: {e}");
    }
    let (agents, arch_candidate) = if no_context_files {
        (None, None)
    } else {
        walk_context_files()
    };
    #[cfg(feature = "archmd")]
    let architecture = arch_candidate;
    #[cfg(not(feature = "archmd"))]
    let _ = arch_candidate;
    let mut prompt_map = prompts::load_with_extra(extra_prompts_dirs);
    let system_prompt = prompt_map.remove("system");
    let theme_map = themes::load();
    let theme_name = crate::session::storage::load_theme_name();
    #[cfg(feature = "memory")]
    let memory = crate::extras::memory::Mem::open().context_block();
    ContextFiles {
        agents,
        prompts: prompt_map,
        system_prompt,
        current_prompt: None,
        current_prompt_name: None,
        extra_prompts_dirs: extra_prompts_dirs.to_vec(),
        themes: theme_map,
        current_theme_name: theme_name,
        extra_files: Vec::new(),
        one_shot_restore: None,
        chain_declined: Vec::new(),
        #[cfg(feature = "memory")]
        memory,
        #[cfg(feature = "archmd")]
        architecture,
    }
}

fn load_file(path: &PathBuf) -> Option<String> {
    if path.exists() {
        std::fs::read_to_string(path).ok()
    } else {
        None
    }
}

/// Maximum total bytes of ancestor context files (AGENTS.md, CLAUDE.md,
/// ARCHITECTURE.md) to load into the system prompt. Prevents a planted or
/// oversized file from blowing up the context window.
const MAX_ANCESTOR_CONTEXT_BYTES: usize = 524_288;

/// Walks from CWD up to root once, collecting AGENTS.md, CLAUDE.md, and
/// ARCHITECTURE.md files. This avoids the duplicate traversal that the
/// older separate load_agents / load_architecture performed.
fn walk_context_files() -> (Option<String>, Option<String>) {
    let mut agent_parts: SmallVec<[String; 4]> = SmallVec::new();
    #[cfg_attr(not(feature = "archmd"), allow(unused_mut))]
    let mut arch_parts: SmallVec<[String; 4]> = SmallVec::new();
    let mut total_bytes: usize = 0;

    let global_agents = storage::agents_path();
    if let Some(content) = load_file(&global_agents)
        && !content.trim().is_empty()
    {
        total_bytes += content.len();
        agent_parts.push(format!("# Global AGENTS.md\n{}", content));
    }

    #[cfg(feature = "archmd")]
    {
        let global_arch = storage::architecture_path();
        if let Some(content) = load_file(&global_arch)
            && !content.trim().is_empty()
        {
            total_bytes += content.len();
            arch_parts.push(format!("# Global ARCHITECTURE.md\n{}", content));
        }
    }

    let cwd = std::env::current_dir().ok();
    if let Some(cwd) = cwd {
        let mut current = Some(cwd.as_path());
        while let Some(dir) = current {
            if total_bytes >= MAX_ANCESTOR_CONTEXT_BYTES {
                tracing::warn!(
                    "ancestor context files exceed {} bytes, stopping traversal",
                    MAX_ANCESTOR_CONTEXT_BYTES
                );
                break;
            }
            for name in &["AGENTS.md", "CLAUDE.md"] {
                let path = dir.join(name);
                if let Some(content) = load_file(&path)
                    && !content.trim().is_empty()
                {
                    total_bytes += content.len();
                    agent_parts.push(format!("# {} ({})\n{}", name, dir.display(), content));
                }
            }
            #[cfg(feature = "archmd")]
            {
                let path = dir.join("ARCHITECTURE.md");
                if let Some(content) = load_file(&path)
                    && !content.trim().is_empty()
                {
                    total_bytes += content.len();
                    arch_parts.push(format!(
                        "# ARCHITECTURE.md ({})\n{}",
                        dir.display(),
                        content
                    ));
                }
            }
            current = dir.parent();
        }
    }

    let agents = if agent_parts.is_empty() {
        None
    } else {
        Some(agent_parts.join("\n\n"))
    };
    let architecture = if arch_parts.is_empty() {
        None
    } else {
        Some(arch_parts.join("\n\n"))
    };
    (agents, architecture)
}

#[cfg(feature = "archmd")]
pub(crate) fn load_architecture() -> Option<String> {
    walk_context_files().1
}
