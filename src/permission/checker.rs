use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use smallvec::SmallVec;

use crate::permission::pattern::Pattern;
use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};

pub type PermCheck = Arc<Mutex<PermissionChecker>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    Allowed,
    AllowedWithCoaching(String),
    Ask,
    Denied(String),
}

impl CheckResult {
    pub fn allowed_with_coaching(tool: &str, _input: &str, count: usize) -> Self {
        CheckResult::AllowedWithCoaching(format!(
            "Coaching: You've called {tool} on the same input {count} times in a row. \
             This looks like a loop — try a different approach.",
        ))
    }
}

pub struct PermissionChecker {
    rules: HashMap<String, Vec<(Pattern, Action)>>,
    default_action: Action,
    ext_dir_rules: Vec<(Pattern, Action)>,
    doom_loop_action: Action,
    working_dir: String,
    session_allowlist: Vec<(String, Pattern)>,
    last_call: Option<(String, String)>,
    consecutive_repeat_count: usize,
    mode: SecurityMode,
    user_mode: SecurityMode,
    permission_modes: Vec<SecurityMode>,
    allow_all_mcp_calls: bool,
    /// One-shot: the next `check`/`check_path` call for this tool is forced
    /// to `Ask`, consumed immediately after. Set by a hook `ask` verdict.
    #[cfg(feature = "hooks")]
    pending_forced_ask: Option<String>,
    /// One-shot: the next `check`/`check_path` call for this tool suppresses
    /// the prompt (`Allowed`), consumed immediately after. Set by a hook
    /// `allow` verdict. Never bypasses a deny rule (checked first).
    #[cfg(feature = "hooks")]
    pending_one_shot_allow: Option<String>,
}

impl PermissionChecker {
    fn compile_config(
        config: &PermissionConfig,
        is_regex: bool,
    ) -> HashMap<String, Vec<(Pattern, Action)>> {
        let mut rules: HashMap<String, Vec<(Pattern, Action)>> = HashMap::new();
        for (tool_name, tool_perm) in [
            ("bash", &config.bash),
            ("read", &config.read),
            ("write", &config.write),
            ("edit", &config.edit),
            ("grep", &config.grep),
            ("find_files", &config.find_files),
            ("list_dir", &config.list_dir),
            ("todo_write", &config.todo_write),
            ("mcp_tool", &config.mcp_tool),
        ] {
            let Some(tp) = tool_perm else { continue };
            let mut entries = Vec::new();
            match tp {
                // A simple `tool = "<action>"` rule covers every input,
                // including paths and commands containing `/`.
                ToolPerm::Simple(action) => entries.push((Pattern::any(), *action)),
                ToolPerm::Granular(map) => {
                    for (pat, action) in map {
                        entries.push((Pattern::for_rule(pat, is_regex, *action), *action));
                    }
                }
            }
            rules.insert(tool_name.to_string(), entries);
        }
        rules
    }

    pub fn new(
        configs: &PermissionConfigs,
        mode: SecurityMode,
        working_dir: Option<std::path::PathBuf>,
        permission_modes: Option<Vec<String>>,
    ) -> Self {
        let default_action = configs
            .glob
            .default
            .or(configs.regex.default)
            .unwrap_or(Action::Allow);
        let doom_loop_action = configs
            .glob
            .doom_loop
            .or(configs.regex.doom_loop)
            .unwrap_or(Action::Ask);

        let mut rules = Self::compile_config(&configs.glob, false);
        let regex_rules = Self::compile_config(&configs.regex, true);
        for (tool, entries) in regex_rules {
            let entry = rules.entry(tool).or_default();
            entry.extend(entries);
        }

        fn merge_entries(
            rules: &mut HashMap<String, Vec<(Pattern, Action)>>,
            entries: &Option<HashMap<String, Vec<String>>>,
            action: Action,
        ) {
            if let Some(map) = entries {
                for (tool, patterns) in map {
                    let entry = rules.entry(tool.clone()).or_default();
                    for pat in patterns {
                        entry.push((Pattern::for_rule(pat, false, action), action));
                    }
                }
            }
        }

        merge_entries(&mut rules, &configs.glob.allow_entries, Action::Allow);
        merge_entries(&mut rules, &configs.glob.ask_entries, Action::Ask);
        merge_entries(&mut rules, &configs.glob.deny_entries, Action::Deny);

        if !rules.contains_key("bash") {
            let mut defaults = Vec::new();
            for (pat, action) in crate::permission::default_bash_rules() {
                defaults.push((Pattern::for_rule(pat, false, action), action));
            }
            rules.insert("bash".to_string(), defaults);
        }

        for (tool, regex) in crate::permission::default_deny_regex_rules() {
            rules
                .entry(tool.to_string())
                .or_default()
                .push((Pattern::for_rule(regex, true, Action::Deny), Action::Deny));
        }

        let ext_dir_rules = configs
            .glob
            .external_directory
            .as_ref()
            .map(|map| {
                map.iter()
                    .map(|(pat, action)| (Pattern::for_rule(pat, false, *action), *action))
                    .collect()
            })
            .unwrap_or_default();

        let working_dir = working_dir
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
            .to_string_lossy()
            .to_string();

        let resolved_modes: Vec<SecurityMode> = {
            let raw = permission_modes.unwrap_or_else(|| {
                vec![
                    "guarded".to_string(),
                    "standard".to_string(),
                    "yolo".to_string(),
                ]
            });
            raw.into_iter()
                .filter_map(|s| match s.as_str() {
                    "restrictive" => Some(SecurityMode::Restrictive),
                    "readonly" => Some(SecurityMode::ReadOnly),
                    "planwrite" => Some(SecurityMode::PlanWrite),
                    "guarded" => Some(SecurityMode::Guarded),
                    "standard" => Some(SecurityMode::Standard),
                    "yolo" => Some(SecurityMode::Yolo),
                    _ => None,
                })
                .collect()
        };

        PermissionChecker {
            rules,
            default_action,
            ext_dir_rules,
            doom_loop_action,
            working_dir,
            session_allowlist: Vec::new(),
            last_call: None,
            consecutive_repeat_count: 0,
            mode,
            user_mode: mode,
            permission_modes: resolved_modes,
            allow_all_mcp_calls: false,
            #[cfg(feature = "hooks")]
            pending_forced_ask: None,
            #[cfg(feature = "hooks")]
            pending_one_shot_allow: None,
        }
    }

    /// Forces the next `check`/`check_path` call for `tool` to `Ask`,
    /// regardless of permission mode. Consumed after that one call. Set by a
    /// hook `ask` verdict; never overrides a deny rule (checked first).
    #[cfg(feature = "hooks")]
    pub fn force_ask_once(&mut self, tool: String) {
        self.pending_forced_ask = Some(tool);
    }

    /// Suppresses the interactive prompt for the next `check`/`check_path`
    /// call for `tool`. Consumed after that one call. Set by a hook `allow`
    /// verdict; never overrides a deny rule (checked first).
    #[cfg(feature = "hooks")]
    pub fn allow_once(&mut self, tool: String) {
        self.pending_one_shot_allow = Some(tool);
    }

    fn apply_rules(&self) -> bool {
        self.permission_modes.contains(&self.mode) || self.mode == SecurityMode::Yolo
    }

    fn is_read_tool(&self, tool: &str) -> bool {
        matches!(tool, "read" | "grep" | "find_files" | "list_dir" | "task")
    }

    fn resolve_check_action(&self, tool: &str, matched: &SmallVec<[Action; 4]>) -> Action {
        let base = matched.last().copied();
        match self.mode {
            SecurityMode::Restrictive => base.unwrap_or(Action::Ask),
            SecurityMode::ReadOnly | SecurityMode::PlanWrite => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Deny
                }
            }),
            SecurityMode::Guarded => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Ask
                }
            }),
            SecurityMode::Standard => base.unwrap_or(self.default_action),
            SecurityMode::Yolo => match base {
                Some(Action::Deny) => Action::Deny,
                Some(other) => other,
                None => Action::Allow,
            },
        }
    }

    fn resolve_path_action(
        &self,
        tool: &str,
        matched: &SmallVec<[Action; 4]>,
        resolved_path: &str,
        external: bool,
        plan_file: bool,
    ) -> Action {
        let base = matched.last().copied();
        match self.mode {
            SecurityMode::Restrictive => base.unwrap_or(Action::Ask),
            SecurityMode::ReadOnly => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Deny
                }
            }),
            SecurityMode::PlanWrite => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) || (matches!(tool, "write" | "edit") && plan_file) {
                    Action::Allow
                } else {
                    Action::Deny
                }
            }),
            SecurityMode::Guarded => base.unwrap_or_else(|| {
                if self.is_read_tool(tool) {
                    Action::Allow
                } else {
                    Action::Ask
                }
            }),
            SecurityMode::Standard => {
                let a = base.unwrap_or(self.default_action);
                if matched.is_empty() && self.is_path_tool(tool) && !external {
                    Action::Allow
                } else if matched.is_empty() && a == Action::Allow && external {
                    match self.match_ext_dir(resolved_path) {
                        Some(action) => action,
                        // Scratch output under the system temp directory is
                        // not the user's data, so it is not an escape from
                        // the project. Deny rules were already applied.
                        None if tool == "write" && is_temp_path(resolved_path) => Action::Allow,
                        None => Action::Ask,
                    }
                } else {
                    a
                }
            }
            SecurityMode::Yolo => match base {
                Some(Action::Deny) => Action::Deny,
                Some(other) => other,
                None => Action::Allow,
            },
        }
    }

    fn doom_loop_check(&mut self, tool: &str, doom_key: &str, action: Action) -> CheckResult {
        if action != Action::Deny {
            self.track_doom_loop(tool, doom_key);
            if self.is_doom_loop() {
                if action == Action::Allow {
                    let count = self.count_doom_loop();
                    return CheckResult::allowed_with_coaching(tool, doom_key, count);
                }
                match self.doom_loop_action {
                    Action::Deny => {
                        tracing::info!("perm doom-loop blocked: tool={}", tool);
                        return CheckResult::Denied(
                            "Doom loop: repeated identical tool call".to_string(),
                        );
                    }
                    Action::Ask => {
                        tracing::info!("perm doom-loop ask: tool={}", tool);
                        return CheckResult::Ask;
                    }
                    Action::Allow => {}
                }
            }
        }
        match action {
            Action::Allow => CheckResult::Allowed,
            Action::Ask => CheckResult::Ask,
            Action::Deny => CheckResult::Denied("Blocked by permission rules".to_string()),
        }
    }

    /// Consumes a hook-set one-shot forced-ask/allow entry for `tool`, if
    /// pending. Called after the deny-rule check in `check`/`check_path` so
    /// neither can ever bypass a deny.
    #[cfg(feature = "hooks")]
    fn take_pending_one_shot(&mut self, tool: &str) -> Option<CheckResult> {
        if self.pending_forced_ask.as_deref() == Some(tool) {
            self.pending_forced_ask = None;
            return Some(CheckResult::Ask);
        }
        if self.pending_one_shot_allow.as_deref() == Some(tool) {
            self.pending_one_shot_allow = None;
            return Some(CheckResult::Allowed);
        }
        None
    }

    pub fn check(&mut self, tool: &str, input: &str) -> CheckResult {
        tracing::debug!("perm check: tool={}, input_len={}", tool, input.len());
        if tool == "todo_write" {
            return CheckResult::Allowed;
        }
        // Deny rules are the security baseline — evaluate before the session
        // allowlist and allow_all_mcp_calls so neither can bypass a deny.
        if self.matches_deny_rule(tool, &[input]) {
            return CheckResult::Denied("Blocked by deny rule".to_string());
        }
        #[cfg(feature = "hooks")]
        if let Some(result) = self.take_pending_one_shot(tool) {
            return result;
        }
        if self.allow_all_mcp_calls && tool == "mcp_tool" {
            return CheckResult::Allowed;
        }
        if self.is_session_allowed(tool, input) {
            return CheckResult::Allowed;
        }
        if tool == "mcp_tool"
            && matches!(self.mode, SecurityMode::ReadOnly | SecurityMode::PlanWrite)
            && is_read_equivalent_mcp(input)
        {
            return CheckResult::Allowed;
        }

        let mut matched: SmallVec<[Action; 4]> = SmallVec::new();
        if self.apply_rules()
            && let Some(rules) = self.rules.get(tool)
        {
            for (pattern, action) in rules {
                if pattern.matches(input) {
                    matched.push(*action);
                }
            }
        }

        let action = self.resolve_check_action(tool, &matched);
        self.doom_loop_check(tool, input, action)
    }

    pub fn check_path(&mut self, tool: &str, path: &str) -> CheckResult {
        self.check_path_inner(tool, path, true)
    }

    /// Checks the root directory of a search tool (`grep`, `find_files`) as
    /// a `read` of that path: read deny rules, the session allowlist and the
    /// outside-the-project Ask apply. Unlike [`Self::check_path`], it neither
    /// feeds doom-loop detection (the search tool's own `check` already did)
    /// nor consumes a hook one-shot verdict meant for a `read` call.
    pub fn check_search_root(&mut self, path: &str) -> CheckResult {
        self.check_path_inner("read", path, false)
    }

    /// Checks a file a bash command writes through output redirection
    /// (`> f`, `>> f`) as a `write` of that path: write deny rules, the
    /// session allowlist and the outside-the-project Ask apply. Like
    /// [`Self::check_search_root`], it neither feeds doom-loop detection nor
    /// consumes a hook one-shot verdict.
    pub fn check_redirect_target(&mut self, path: &str) -> CheckResult {
        self.check_path_inner("write", path, false)
    }

    fn check_path_inner(&mut self, tool: &str, path: &str, primary: bool) -> CheckResult {
        tracing::debug!("perm check path: tool={}, path={}", tool, path);
        if tool == "todo_write" {
            return CheckResult::Allowed;
        }

        let forms = PathForms::new(path, &self.working_dir);
        let PathForms {
            expanded,
            policy,
            cwd_resolved,
            grant_inputs,
            ..
        } = &forms;
        let resolved = policy.resolved.to_string_lossy().to_string();

        // Deny rules first — security baseline, cannot be bypassed.
        let mut deny_inputs = forms.deny_inputs();
        if !primary {
            // A search root is read recursively: `dir/**` must deny `dir`.
            deny_inputs.extend(forms.deny_inputs().into_iter().map(|s| format!("{s}/")));
        }
        let deny_refs: SmallVec<[&str; 16]> = deny_inputs.iter().map(String::as_str).collect();
        if self.matches_deny_rule(tool, &deny_refs) {
            return CheckResult::Denied("Blocked by deny rule".to_string());
        }
        #[cfg(feature = "hooks")]
        if primary && let Some(result) = self.take_pending_one_shot(tool) {
            return result;
        }
        if grant_inputs
            .iter()
            .any(|inp| self.is_session_allowed(tool, inp))
        {
            return CheckResult::Allowed;
        }

        let mut matched: SmallVec<[Action; 4]> = SmallVec::new();
        if self.apply_rules()
            && let Some(rules) = self.rules.get(tool)
        {
            for (pattern, action) in rules {
                if grant_inputs.iter().any(|inp| pattern.matches(inp)) {
                    matched.push(*action);
                }
            }
        }

        let external = !policy.resolved.starts_with(cwd_resolved);
        let plan_file =
            !external && is_plan_file(&policy.lexical) && is_plan_file(&policy.resolved);
        let action = self.resolve_path_action(tool, &matched, &resolved, external, plan_file);
        if !primary {
            return match action {
                Action::Allow => CheckResult::Allowed,
                Action::Ask => CheckResult::Ask,
                Action::Deny => CheckResult::Denied("Blocked by permission rules".to_string()),
            };
        }
        self.doom_loop_check(tool, expanded, action)
    }

    /// A snapshot of the `tool` deny rules for filtering many paths without
    /// holding the checker lock (e.g. every file a `grep` walk visits).
    /// `None` when no deny rule applies, so callers can skip filtering.
    pub fn path_deny_filter(&self, tool: &str) -> Option<PathDenyFilter> {
        if !self.apply_rules() {
            return None;
        }
        let patterns: Vec<Pattern> = self
            .rules
            .get(tool)?
            .iter()
            .filter(|(_, a)| *a == Action::Deny)
            .map(|(p, _)| p.clone())
            .collect();
        (!patterns.is_empty()).then(|| PathDenyFilter {
            patterns,
            working_dir: self.working_dir.clone(),
        })
    }

    /// Check whether any deny rule matches the given inputs. Deny rules are
    /// the security baseline and must be evaluated before the session
    /// allowlist to prevent `AllowAlways` from bypassing them.
    fn matches_deny_rule(&self, tool: &str, inputs: &[&str]) -> bool {
        if !self.apply_rules() {
            return false;
        }
        if let Some(rules) = self.rules.get(tool) {
            for (pattern, action) in rules {
                if *action == Action::Deny && inputs.iter().any(|inp| pattern.matches(inp)) {
                    return true;
                }
            }
        }
        false
    }

    fn is_session_allowed(&self, tool: &str, input: &str) -> bool {
        for (allowed_tool, pattern) in &self.session_allowlist {
            if allowed_tool == tool && pattern.matches(input) {
                return true;
            }
        }
        false
    }

    pub fn add_session_allowlist(&mut self, tool: String, pattern_str: &str) {
        let pattern = Pattern::new(pattern_str);
        self.session_allowlist.push((tool.clone(), pattern));
        if self.is_path_tool(&tool) {
            let expanded = crate::fs::expand_tilde(pattern_str);
            let abs = resolve_absolute(&expanded, &self.working_dir);
            if abs != expanded {
                self.session_allowlist.push((tool, Pattern::new(&abs)));
            }
        }
    }

    pub fn load_session_allowlist(&mut self, entries: &[(String, String)]) {
        for (tool, pat) in entries {
            let pattern = Pattern::new(pat);
            self.session_allowlist.push((tool.clone(), pattern));
            if self.is_path_tool(tool) {
                let expanded = crate::fs::expand_tilde(pat);
                let abs = resolve_absolute(&expanded, &self.working_dir);
                if abs != expanded {
                    self.session_allowlist
                        .push((tool.clone(), Pattern::new(&abs)));
                }
            }
        }
    }

    pub fn set_mode(&mut self, mode: SecurityMode) {
        tracing::debug!("perm mode changed: {:?} -> {:?}", self.mode, mode);
        self.mode = mode;
        self.user_mode = mode;
    }

    pub fn set_prompt_mode(&mut self, mode: SecurityMode) {
        self.mode = mode;
    }

    pub fn restore_user_mode(&mut self) {
        self.mode = self.user_mode;
    }

    pub fn mode(&self) -> SecurityMode {
        self.mode
    }

    #[cfg(feature = "mcp")]
    pub fn set_allow_all_mcp_calls(&mut self, allow: bool) {
        self.allow_all_mcp_calls = allow;
    }

    fn is_path_tool(&self, tool: &str) -> bool {
        matches!(tool, "read" | "write" | "edit" | "list_dir")
    }

    fn match_ext_dir(&self, path_str: &str) -> Option<Action> {
        for (pattern, action) in &self.ext_dir_rules {
            if pattern.matches(path_str) {
                return Some(*action);
            }
        }
        None
    }

    /// Feeds a hook-denied call into doom-loop detection. A hook deny never
    /// reaches `check`/`check_path`, so without this a denied call could
    /// retry forever invisibly to doom detection.
    #[cfg(feature = "hooks")]
    pub fn record_blocked(&mut self, tool: &str, input: &str) {
        self.track_doom_loop(tool, input);
    }

    fn track_doom_loop(&mut self, tool: &str, input: &str) {
        let current = (tool.to_string(), input.to_string());
        match &self.last_call {
            Some(prev) if *prev == current => {
                self.consecutive_repeat_count += 1;
            }
            _ => {
                self.last_call = Some(current);
                self.consecutive_repeat_count = 1;
            }
        }
    }

    fn is_doom_loop(&self) -> bool {
        self.consecutive_repeat_count >= 5
    }

    fn count_doom_loop(&self) -> usize {
        self.consecutive_repeat_count
    }
}

fn resolve_absolute(path: &str, working_dir: &str) -> String {
    let expanded = crate::fs::expand_tilde(path);
    let p = Path::new(&expanded);
    if p.is_absolute() {
        p.to_string_lossy().to_string()
    } else {
        Path::new(working_dir).join(p).to_string_lossy().to_string()
    }
}

/// Every spelling of a tool's path argument that permission rules are
/// matched against.
struct PathForms {
    /// As given, with `~` expanded.
    expanded: String,
    /// Joined with the working directory, otherwise untouched.
    raw_abs: String,
    policy: PolicyPath,
    cwd_resolved: PathBuf,
    /// Forms of the *resolved* location used to match rules that grant
    /// access (allow rules, session allowlist): the physical absolute path
    /// and, when it lies inside the project, the project-relative path and
    /// its spelling under the configured working directory. The lexical
    /// spelling is deliberately NOT used here: `src/link/x` with
    /// `link -> /etc` must not be covered by an allow on `src/**`.
    grant_inputs: SmallVec<[String; 4]>,
}

impl PathForms {
    fn new(path: &str, working_dir: &str) -> Self {
        let expanded = crate::fs::expand_tilde(path);
        let raw_abs = resolve_absolute(&expanded, working_dir);
        let policy = resolve_for_policy(&expanded, working_dir);
        let cwd_resolved = resolve_for_policy(working_dir, working_dir).resolved;
        let resolved = policy.resolved.to_string_lossy().to_string();
        let mut grant_inputs: SmallVec<[String; 4]> = SmallVec::new();
        if let Ok(rel) = policy.resolved.strip_prefix(&cwd_resolved) {
            let mapped = Path::new(working_dir)
                .join(rel)
                .to_string_lossy()
                .to_string();
            if mapped != resolved {
                grant_inputs.push(mapped);
            }
            let rel = rel.to_string_lossy().to_string();
            if !rel.is_empty() {
                grant_inputs.push(rel);
            }
        }
        grant_inputs.insert(0, resolved);
        PathForms {
            expanded,
            raw_abs,
            policy,
            cwd_resolved,
            grant_inputs,
        }
    }

    /// Deny rules are checked against every spelling: as typed, joined,
    /// lexically normalised and fully resolved (so `/tmp/../etc/shadow` and
    /// a symlink into `/etc` both hit an `/etc/**` deny).
    fn deny_inputs(&self) -> Vec<String> {
        let mut v = vec![
            self.expanded.clone(),
            self.raw_abs.clone(),
            self.policy.lexical.to_string_lossy().to_string(),
        ];
        v.extend(self.grant_inputs.iter().cloned());
        v
    }
}

/// Snapshot of one tool's deny rules (see
/// [`PermissionChecker::path_deny_filter`]).
#[derive(Debug, Clone)]
pub struct PathDenyFilter {
    patterns: Vec<Pattern>,
    working_dir: String,
}

impl PathDenyFilter {
    /// `true` when any deny rule matches any spelling of `path`.
    pub fn is_denied(&self, path: &Path) -> bool {
        let forms = PathForms::new(&path.to_string_lossy(), &self.working_dir);
        let inputs = forms.deny_inputs();
        self.patterns
            .iter()
            .any(|p| inputs.iter().any(|i| p.matches(i)))
    }
}

/// The locations a tool's path argument refers to, for policy decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyPath {
    /// `~`-expanded, joined with the working directory, `.`/`..` removed
    /// lexically. No filesystem access.
    pub lexical: PathBuf,
    /// The physical location: every existing symlink on the way (including a
    /// dangling final symlink, which a write would follow) is resolved and
    /// `..` is applied after resolution, as the OS does. Components that do
    /// not exist yet are re-appended as written.
    pub resolved: PathBuf,
}

/// Resolves `path` (relative to `cwd`) for permission checks. See
/// [`PolicyPath`].
pub fn resolve_for_policy(path: &str, cwd: &str) -> PolicyPath {
    let expanded = crate::fs::expand_tilde(path);
    let p = Path::new(&expanded);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(&crate::fs::expand_tilde(cwd)).join(p)
    };
    PolicyPath {
        lexical: normalize_path(&joined),
        resolved: resolve_physical(&joined),
    }
}

/// Maximum number of symlinks followed while resolving one path (Linux's
/// `MAXSYMLINKS`).
const MAX_SYMLINK_HOPS: usize = 40;

/// Like `realpath(3)`, but tolerates missing components: walks `path`
/// component by component, following each symlink found (even when its target
/// does not exist) and applying `..` to the already-resolved prefix.
fn resolve_physical(path: &Path) -> PathBuf {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::path::Component;

    enum Part {
        Root(OsString),
        Parent,
        Normal(OsString),
    }
    fn parts(p: &Path) -> impl Iterator<Item = Part> + '_ {
        p.components().filter_map(|c| match c {
            Component::Prefix(_) | Component::RootDir => Some(Part::Root(c.as_os_str().into())),
            Component::CurDir => None,
            Component::ParentDir => Some(Part::Parent),
            Component::Normal(n) => Some(Part::Normal(n.into())),
        })
    }

    let mut queue: VecDeque<Part> = parts(path).collect();
    let mut result = PathBuf::new();
    let mut hops = 0usize;
    while let Some(part) = queue.pop_front() {
        match part {
            Part::Root(r) => result.push(r),
            Part::Parent => {
                result.pop();
            }
            Part::Normal(name) => {
                let candidate = result.join(&name);
                let is_link = std::fs::symlink_metadata(&candidate)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false);
                let target = if is_link && hops < MAX_SYMLINK_HOPS {
                    std::fs::read_link(&candidate).ok()
                } else {
                    None
                };
                match target {
                    Some(target) => {
                        hops += 1;
                        if target.is_absolute() {
                            result = PathBuf::new();
                        }
                        for p in parts(&target).collect::<Vec<_>>().into_iter().rev() {
                            queue.push_front(p);
                        }
                    }
                    None => result = candidate,
                }
            }
        }
    }
    result
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => {}
            other => {
                result.push(other);
            }
        }
    }
    result
}

fn is_plan_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with("PLAN") && name.ends_with(".md"))
}

/// True when `resolved` lies inside the system temp directory. Both the
/// literal and the canonical form are checked because `resolved` is
/// symlink-resolved while `temp_dir()` may not be (`/tmp` → `/private/tmp`
/// on macOS).
fn is_temp_path(resolved: &str) -> bool {
    fn under(root: &Path, path: &str) -> bool {
        let root = root.to_string_lossy();
        let root = root.trim_end_matches('/');
        !root.is_empty() && (path == root || path.starts_with(&format!("{root}/")))
    }
    let tmp = std::env::temp_dir();
    under(&tmp, resolved) || tmp.canonicalize().is_ok_and(|c| under(&c, resolved))
}

fn is_read_equivalent_mcp(input: &str) -> bool {
    let lower = input.to_lowercase();
    lower.starts_with("mcp_tool:exa web search:")
        || lower.starts_with("mcp_tool:context7:")
        || lower.starts_with("mcp_tool:grep.app:")
}
