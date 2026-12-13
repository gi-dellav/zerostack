pub mod ask;
pub mod checker;
pub mod pattern;

use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ToolPerm {
    Simple(Action),
    Granular(HashMap<String, Action>),
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PermissionConfig {
    #[serde(rename = "*")]
    pub default: Option<Action>,
    pub bash: Option<ToolPerm>,
    pub read: Option<ToolPerm>,
    pub write: Option<ToolPerm>,
    pub edit: Option<ToolPerm>,
    pub grep: Option<ToolPerm>,
    pub find_files: Option<ToolPerm>,
    pub list_dir: Option<ToolPerm>,
    #[serde(alias = "write_todo_list")]
    pub todo_write: Option<ToolPerm>,
    pub mcp_tool: Option<ToolPerm>,
    pub external_directory: Option<HashMap<String, Action>>,
    pub doom_loop: Option<Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_entries: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_entries: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_entries: Option<HashMap<String, Vec<String>>>,
}

#[derive(Debug, Clone, Default)]
pub struct PermissionConfigs {
    pub glob: PermissionConfig,
    pub regex: PermissionConfig,
}

impl From<PermissionConfig> for PermissionConfigs {
    fn from(glob: PermissionConfig) -> Self {
        PermissionConfigs {
            glob,
            regex: PermissionConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SecurityMode {
    Standard,
    Restrictive,
    ReadOnly,
    PlanWrite,
    Guarded,
    Yolo,
}

impl SecurityMode {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "standard" => Some(SecurityMode::Standard),
            "restrictive" => Some(SecurityMode::Restrictive),
            "readonly" => Some(SecurityMode::ReadOnly),
            "planwrite" => Some(SecurityMode::PlanWrite),
            "guarded" => Some(SecurityMode::Guarded),
            "yolo" => Some(SecurityMode::Yolo),
            _ => None,
        }
    }
}

impl std::fmt::Display for SecurityMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecurityMode::Standard => write!(f, "standard"),
            SecurityMode::Restrictive => write!(f, "restrictive"),
            SecurityMode::ReadOnly => write!(f, "readonly"),
            SecurityMode::PlanWrite => write!(f, "planwrite"),
            SecurityMode::Guarded => write!(f, "guarded"),
            SecurityMode::Yolo => write!(f, "yolo"),
        }
    }
}

/// Parse a `%%mode=X` directive from the first line of a prompt file.
/// Returns the mode string (e.g. "restrictive", "last_user_mode") if found.
/// Also returns the content with the directive line stripped.
pub fn parse_prompt_mode(content: &str) -> (Option<&str>, &str) {
    let Some(first) = content.lines().next() else {
        return (None, content);
    };
    let trimmed = first.trim();
    if let Some(mode_str) = trimmed.strip_prefix("%%mode=") {
        let mode_str = mode_str.trim();
        if mode_str.is_empty() {
            return (None, content);
        }
        // Strip the first line from the content
        let rest = if let Some(pos) = content.find('\n') {
            &content[pos + 1..]
        } else {
            ""
        };
        (Some(mode_str), rest)
    } else {
        (None, content)
    }
}

/// Resolve the security mode requested by prompt `name`'s `%%mode=`
/// directive, reading the raw (unstripped) prompt content from `prompts`.
/// Returns `None` when the prompt is unknown, has no directive, names an
/// unknown mode, or uses `last_user_mode` (meaningless at startup: the
/// current mode already is the user's mode).
pub fn resolve_startup_prompt_mode(
    prompts: &HashMap<String, String>,
    name: &str,
) -> Option<SecurityMode> {
    let content = prompts.get(name)?;
    let (mode_directive, _) = parse_prompt_mode(content);
    let mode_str = mode_directive?;
    if mode_str == "last_user_mode" {
        return None;
    }
    SecurityMode::from_str(mode_str)
}

/// Auto-deny regex patterns that are always active regardless of config.
/// These are appended to the end of each relevant tool's rules, so they
/// take precedence over user-configured allow/ask entries.
pub fn default_deny_regex_rules() -> Vec<(/* tool */ &'static str, /* regex */ &'static str)> {
    vec![("bash", r"^rm\s+.*\*")]
}

pub fn default_bash_rules() -> Vec<(&'static str, Action)> {
    vec![
        ("ls **", Action::Allow),
        ("cd **", Action::Allow),
        ("pwd", Action::Allow),
        ("echo **", Action::Allow),
        ("which **", Action::Allow),
        ("type **", Action::Allow),
        ("cat **", Action::Allow),
        ("head **", Action::Allow),
        ("tail **", Action::Allow),
        ("wc **", Action::Allow),
        ("sort **", Action::Allow),
        ("uniq **", Action::Allow),
        ("cut **", Action::Allow),
        ("diff **", Action::Allow),
        ("grep **", Action::Allow),
        ("rg **", Action::Allow),
        ("find **", Action::Allow),
        ("fd **", Action::Allow),
        ("fdfind **", Action::Allow),
        ("git status", Action::Allow),
        ("git status **", Action::Allow),
        ("git log", Action::Allow),
        ("git log **", Action::Allow),
        ("git diff", Action::Allow),
        ("git diff **", Action::Allow),
        ("git show", Action::Allow),
        ("git show **", Action::Allow),
        ("git branch", Action::Allow),
        ("git branch **", Action::Allow),
        ("git ls-files", Action::Allow),
        ("git ls-files **", Action::Allow),
        ("git remote", Action::Allow),
        ("git remote **", Action::Allow),
        ("git rev-parse", Action::Allow),
        ("git rev-parse **", Action::Allow),
        ("git ls-tree", Action::Allow),
        ("git ls-tree **", Action::Allow),
        ("git ls-remote", Action::Allow),
        ("git ls-remote **", Action::Allow),
        ("git cat-file", Action::Allow),
        ("git cat-file **", Action::Allow),
        ("git blame", Action::Allow),
        ("git blame **", Action::Allow),
        ("git reflog", Action::Allow),
        ("git reflog **", Action::Allow),
        ("git tag", Action::Allow),
        ("git tag **", Action::Allow),
        ("git stash list", Action::Allow),
        ("git stash list **", Action::Allow),
        ("git config --get", Action::Allow),
        ("git config --get **", Action::Allow),
        ("git grep", Action::Allow),
        ("git grep **", Action::Allow),
        ("git describe", Action::Allow),
        ("git describe **", Action::Allow),
        ("git shortlog", Action::Allow),
        ("git shortlog **", Action::Allow),
        ("git show-ref", Action::Allow),
        ("git show-ref **", Action::Allow),
        ("git rev-list", Action::Allow),
        ("git rev-list **", Action::Allow),
        ("git diff-tree", Action::Allow),
        ("git diff-tree **", Action::Allow),
        ("git whatchanged", Action::Allow),
        ("git whatchanged **", Action::Allow),
        ("cargo check", Action::Allow),
        ("cargo build", Action::Allow),
        ("cargo test", Action::Allow),
        ("cargo fmt", Action::Allow),
        ("cargo clippy", Action::Allow),
        ("cargo install **", Action::Allow),
        ("mkdir **", Action::Allow),
        ("touch **", Action::Allow),
        ("cp **", Action::Allow),
        ("npm run **", Action::Allow),
        ("pixi run **", Action::Allow),
        ("pip list", Action::Allow),
        ("pip show **", Action::Allow),
        // Dev-tool chains that run arbitrary code by design: any argument is
        // allowed, since restricting them would only hide that fact. Placed
        // before the deny entries below so a deny still wins.
        ("make", Action::Allow),
        ("make **", Action::Allow),
        ("cargo **", Action::Allow),
        ("cmake", Action::Allow),
        ("cmake **", Action::Allow),
        ("gcc", Action::Allow),
        ("gcc **", Action::Allow),
        ("clang", Action::Allow),
        ("clang **", Action::Allow),
        ("python", Action::Allow),
        ("python **", Action::Allow),
        ("python3", Action::Allow),
        ("python3 **", Action::Allow),
        ("darcs **--diff-command**", Action::Deny),
        ("darcs **--prehook**", Action::Deny),
        ("darcs **--posthook**", Action::Deny),
        ("darcs annotate **", Action::Allow),
        ("darcs diff", Action::Allow),
        ("darcs diff **", Action::Allow),
        ("darcs log", Action::Allow),
        ("darcs log **", Action::Allow),
        ("darcs test", Action::Allow),
        ("darcs test **", Action::Allow),
        ("darcs show **", Action::Allow),
        ("darcs whatsnew", Action::Allow),
        ("darcs whatsnew **", Action::Allow),
        ("pijul diff**", Action::Allow),
        ("pijul log**", Action::Allow),
        ("pijul change**", Action::Allow),
        ("pijul credit**", Action::Allow),
        ("pijul list**", Action::Allow),
        ("pijul ls**", Action::Allow),
        ("pijul channel", Action::Allow),
        ("pijul remote", Action::Allow),
        ("pijul channel -**", Action::Allow),
        ("pijul remote -**", Action::Allow),
        ("pijul record**", Action::Deny),
        ("pijul hooks**", Action::Deny),
        ("pijul channel switch**", Action::Deny),
        ("pijul channel new**", Action::Deny),
        ("pijul channel rename**", Action::Deny),
        ("pijul channel delete**", Action::Deny),
        ("pijul remote delete**", Action::Deny),
        ("sudo", Action::Ask),
        ("sudo **", Action::Ask),
        ("rm -rf /**", Action::Deny),
        ("sudo rm -rf /**", Action::Deny),
        ("dd **", Action::Deny),
        ("mkfs **", Action::Deny),
        ("fdisk **", Action::Deny),
        ("mkswap **", Action::Deny),
        ("editor **", Action::Deny),
        ("vim **", Action::Deny),
        ("vi **", Action::Deny),
        ("nano **", Action::Deny),
    ]
}
