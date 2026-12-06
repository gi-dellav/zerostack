use rig::tool::Tool;
use tokio::time::{Duration, timeout};

use crate::agent::tools::{AskSender, BashArgs, PermCheck, ToolError, check_perm_bash};
#[cfg(feature = "rtk")]
use crate::extras::rtk::Rtk;
use crate::extras::truncate::head_lines;
use crate::permission::SecurityMode;
use crate::permission::checker::CheckResult;
use crate::sandbox::{Sandbox, mask_hint, network_hint};

/// Timeout applied to a bash call when the model does not pass one, unless
/// the `bash_timeout_secs` config key says otherwise.
pub(crate) const DEFAULT_BASH_TIMEOUT_SECS: u64 = 600;

/// Lexical context of the shell-syntax scanner: what the character being
/// looked at belongs to. Separators and redirections only mean something in
/// the command contexts (`Top`, `Paren`, `Backtick`); quotes change how
/// escapes and substitutions behave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// Not inside any quote or substitution.
    Top,
    /// Inside `'...'`: everything is literal, `\` included.
    Single,
    /// Inside `"..."`: `\` escapes, `$(` and backticks still expand.
    Double,
    /// Inside `$(...)`, `<(...)`, `>(...)` or a nested `(...)` within one.
    Paren,
    /// Inside `` `...` ``.
    Backtick,
}

/// Splits a bash command line into the simple commands it runs, so each one
/// can be permission-checked on its own. Splits on unquoted `;`, newline,
/// `&&`, `||`, `|`, `|&` and a background `&`; never on `>&`/`&>`/`>|`
/// (redirections) and never inside quotes or inside a command or process
/// substitution, whose body stays part of the segment that contains it (and
/// makes that segment force a prompt, see [`segment_forces_ask`]).
pub(crate) fn split_bash_commands(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut result = Vec::new();
    let mut current = String::new();
    let mut stack: Vec<Ctx> = vec![Ctx::Top];
    let mut i = 0;

    fn flush(current: &mut String, result: &mut Vec<String>) {
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            result.push(trimmed.to_string());
        }
        current.clear();
    }

    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        let ctx = *stack.last().unwrap_or(&Ctx::Top);

        if ctx == Ctx::Single {
            if ch == '\'' {
                stack.pop();
            }
            current.push(ch);
            i += 1;
            continue;
        }

        if ch == '\\' {
            // Line continuation disappears entirely in bash.
            if next == Some('\n') {
                i += 2;
                continue;
            }
            current.push(ch);
            if let Some(n) = next {
                current.push(n);
            }
            i += 2;
            continue;
        }

        if ctx == Ctx::Double {
            match ch {
                '"' => {
                    stack.pop();
                }
                '$' if next == Some('(') => {
                    current.push(ch);
                    current.push('(');
                    stack.push(Ctx::Paren);
                    i += 2;
                    continue;
                }
                '`' => stack.push(Ctx::Backtick),
                _ => {}
            }
            current.push(ch);
            i += 1;
            continue;
        }

        // Command contexts.
        match ch {
            '\'' => stack.push(Ctx::Single),
            '"' => stack.push(Ctx::Double),
            '`' => {
                if ctx == Ctx::Backtick {
                    stack.pop();
                } else {
                    stack.push(Ctx::Backtick);
                }
            }
            '$' | '<' | '>' if next == Some('(') => {
                current.push(ch);
                current.push('(');
                stack.push(Ctx::Paren);
                i += 2;
                continue;
            }
            '(' if ctx == Ctx::Paren => stack.push(Ctx::Paren),
            ')' if ctx == Ctx::Paren => {
                stack.pop();
            }
            ';' | '\n' if ctx == Ctx::Top => {
                flush(&mut current, &mut result);
                i += 1;
                continue;
            }
            '&' if ctx == Ctx::Top => {
                let prev = current.chars().last();
                if next == Some('&') {
                    flush(&mut current, &mut result);
                    i += 2;
                    continue;
                }
                if matches!(prev, Some('>') | Some('<')) || next == Some('>') {
                    // `>&`, `<&` (fd duplication) or `&>` (redirection).
                    current.push(ch);
                    i += 1;
                    continue;
                }
                // Background `&`: the next command runs regardless.
                flush(&mut current, &mut result);
                i += 1;
                continue;
            }
            '|' if ctx == Ctx::Top => {
                let prev = current.chars().last();
                if next == Some('|') || next == Some('&') {
                    flush(&mut current, &mut result);
                    i += 2;
                    continue;
                }
                if prev == Some('>') {
                    // `>|`: clobbering redirection, not a pipe.
                    current.push(ch);
                    i += 1;
                    continue;
                }
                flush(&mut current, &mut result);
                i += 1;
                continue;
            }
            _ => {}
        }
        current.push(ch);
        i += 1;
    }
    flush(&mut current, &mut result);
    result
}

/// Redirection targets that cannot persist anything.
const HARMLESS_REDIRECT_TARGETS: [&str; 3] = ["/dev/null", "/dev/stdout", "/dev/stderr"];

/// Reads the redirection target word starting at `i` (after skipping blanks)
/// and returns it with quotes and escapes removed. Returns `None` when the
/// word contains an expansion, which makes the target unknowable statically.
fn redirect_target(chars: &[char], mut i: usize) -> Option<String> {
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    let mut word = String::new();
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let ch = chars[i];
        match quote {
            Some(q) if ch == q => quote = None,
            Some('"') if ch == '\\' => {
                i += 1;
                word.push(*chars.get(i)?);
            }
            Some(_) => {
                if ch == '$' || ch == '`' {
                    return None;
                }
                word.push(ch)
            }
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    i += 1;
                    word.push(*chars.get(i)?);
                }
                '$' | '`' => return None,
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' => break,
                _ => word.push(ch),
            },
        }
        i += 1;
    }
    Some(word)
}

/// Whether a single segment (as produced by [`split_bash_commands`]) must be
/// confirmed by the user even when a rule allows it: rules match by command
/// prefix, so anything that runs a command the rule never saw (command or
/// process substitution, also inside double quotes since bash expands it
/// there) or writes a file the rule never saw (output redirection other than
/// to `/dev/null` or an fd duplication like `2>&1`) is not covered by the
/// rule that allowed the command word.
#[cfg(test)]
pub(crate) fn segment_forces_ask(segment: &str) -> bool {
    let scan = scan_segment(segment);
    scan.substitution || !scan.write_targets.is_empty()
}

/// What [`scan_segment`] found in one segment.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SegmentScan {
    /// Command or process substitution: runs a command no rule saw.
    pub substitution: bool,
    /// Files the segment writes through output redirection. `None` is a
    /// target that cannot be known statically (it contains an expansion).
    pub write_targets: Vec<Option<String>>,
}

/// Scans a segment for command/process substitution and for output
/// redirection to a real file (anything other than `/dev/null`,
/// `/dev/stdout`, `/dev/stderr` or an fd duplication like `2>&1`).
pub(crate) fn scan_segment(segment: &str) -> SegmentScan {
    let mut scan = SegmentScan::default();
    let chars: Vec<char> = segment.chars().collect();
    let mut stack: Vec<Ctx> = vec![Ctx::Top];
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        let ctx = *stack.last().unwrap_or(&Ctx::Top);

        if ctx == Ctx::Single {
            if ch == '\'' {
                stack.pop();
            }
            i += 1;
            continue;
        }
        if ch == '\\' {
            i += 2;
            continue;
        }
        if ch == '`' {
            scan.substitution = true;
            return scan;
        }
        if ch == '$' && next == Some('(') {
            if chars.get(i + 2) == Some(&'(') {
                // `$((...))` is arithmetic, not a command; a substitution
                // nested inside it is still caught when the scan reaches it.
                stack.push(Ctx::Paren);
                stack.push(Ctx::Paren);
                i += 3;
                continue;
            }
            scan.substitution = true;
            return scan;
        }
        if ctx == Ctx::Double {
            if ch == '"' {
                stack.pop();
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' => stack.push(Ctx::Single),
            '"' => stack.push(Ctx::Double),
            '(' if ctx == Ctx::Paren => stack.push(Ctx::Paren),
            ')' if ctx == Ctx::Paren => {
                stack.pop();
            }
            '<' | '>' if next == Some('(') => {
                scan.substitution = true;
                return scan;
            }
            '<' if next == Some('>') => {
                // `<>` opens read-write
                scan.write_targets.push(redirect_target(&chars, i + 2));
                i += 2;
                continue;
            }
            '&' if next == Some('>') => {
                // `&>file` / `&>>file`
                let mut j = i + 2;
                if chars.get(j) == Some(&'>') {
                    j += 1;
                }
                if !is_harmless_target(&chars, j) {
                    scan.write_targets.push(redirect_target(&chars, j));
                }
                i = j;
                continue;
            }
            '>' => {
                let mut j = i + 1;
                match chars.get(j) {
                    Some('>') | Some('|') => j += 1,
                    Some('&') => {
                        // `>&N` / `>&-` duplicate or close a descriptor;
                        // `>&word` is bash's alias for `&>word`.
                        j += 1;
                        match redirect_target(&chars, j) {
                            Some(t)
                                if t == "-"
                                    || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
                                    || HARMLESS_REDIRECT_TARGETS.contains(&t.as_str()) =>
                            {
                                i = j;
                                continue;
                            }
                            target => {
                                scan.write_targets.push(target);
                                i = j;
                                continue;
                            }
                        }
                    }
                    _ => {}
                }
                if !is_harmless_target(&chars, j) {
                    scan.write_targets.push(redirect_target(&chars, j));
                }
                i = j;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    scan
}

fn is_harmless_target(chars: &[char], i: usize) -> bool {
    redirect_target(chars, i).is_some_and(|t| HARMLESS_REDIRECT_TARGETS.contains(&t.as_str()))
}

/// Directories whose binaries are the "real" command: `/bin/rm` and
/// `/usr/bin/rm` are reduced to `rm` so rules written against the bare name
/// still apply. Any other path (`./rm`, `/tmp/x/ls`) is left alone, since
/// reducing it would let an arbitrary binary named `ls` match `ls **`.
const SYSTEM_BIN_DIRS: [&str; 6] = [
    "/bin/",
    "/usr/bin/",
    "/sbin/",
    "/usr/sbin/",
    "/usr/local/bin/",
    "/usr/local/sbin/",
];

/// Shell keywords and grouping tokens that can precede a command word in a
/// segment (`then rm -rf /`, `{ rm -rf /; }`, `! rm ...`): stripped before
/// matching so they cannot hide the command from a rule.
const LEADING_KEYWORDS: [&str; 9] = [
    "then", "do", "else", "elif", "if", "while", "until", "!", "{",
];

/// Collapses unquoted runs of whitespace into a single space and trims.
fn collapse_whitespace(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    let mut quote: Option<char> = None;
    let mut pending_space = false;
    let mut chars = segment.trim().chars();
    while let Some(ch) = chars.next() {
        if quote.is_none() && ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
        match quote {
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                _ => {}
            },
            Some('"') if ch == '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            Some(q) if ch == q => quote = None,
            Some(_) => {}
        }
    }
    out
}

/// Quote removal on the command word (`\rm`, `'rm'`, `r""m` all run `rm`).
/// Words containing an expansion are returned unchanged.
fn unquote_word(word: &str) -> String {
    if word.contains('$') || word.contains('`') {
        return word.to_string();
    }
    let mut out = String::with_capacity(word.len());
    let mut quote: Option<char> = None;
    let mut chars = word.chars();
    while let Some(ch) = chars.next() {
        match quote {
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                _ => out.push(ch),
            },
            Some(q) if ch == q => quote = None,
            Some('"') if ch == '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            Some(_) => out.push(ch),
        }
    }
    out
}

/// Byte index of the first unquoted space in an already-collapsed segment.
fn first_word_end(segment: &str) -> usize {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in segment.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            None => match ch {
                ' ' => return idx,
                '\\' => escaped = true,
                '\'' | '"' => quote = Some(ch),
                _ => {}
            },
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
        }
    }
    segment.len()
}

/// How strongly a segment overrides an allow verdict. Ordered, so the
/// strongest reason found wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Force {
    /// Rules decide.
    None,
    /// The command runs with a non-benign environment assignment
    /// (`PATH=...`, `LD_PRELOAD=...`): prompts only in Guarded mode.
    Env,
    /// The command writes a file through redirection (or `uniq IN OUT`):
    /// prompts in Guarded mode, is denied in the read-only modes, and in
    /// Standard mode the written paths are checked like a `write` call
    /// (in-project allowed, outside the project asks, write deny rules apply).
    Write,
    /// An allow becomes a prompt, except in Yolo mode.
    Ask,
    /// An allow becomes a prompt in every mode, Yolo included: the command
    /// runs with raised privileges (`sudo`, `doas`).
    Privileged,
}

/// Reduces a system-bin path (`/usr/bin/rm`) to its bare name.
fn strip_bin_dir(word: String) -> String {
    for dir in SYSTEM_BIN_DIRS {
        if let Some(base) = word.strip_prefix(dir)
            && !base.is_empty()
            && !base.contains('/')
        {
            return base.to_string();
        }
    }
    word
}

/// Byte ranges of the words of an already-collapsed segment.
fn word_ranges(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < s.len() {
        let end = start + first_word_end(&s[start..]);
        if end > start {
            out.push((start, end));
        }
        start = end + 1;
    }
    out
}

/// Environment variables a `VAR=value` prefix may set without a prompt: they
/// only tune output or logging. Anything else (`PATH`, `LD_PRELOAD`,
/// `BASH_ENV`, `GIT_SSH_COMMAND`, `RUSTFLAGS`, ...) can change which code the
/// command runs, so the allow rule for the bare command does not cover it.
const BENIGN_ENV_VARS: [&str; 18] = [
    "RUST_LOG",
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "CARGO_TERM_COLOR",
    "TERM",
    "COLUMNS",
    "LINES",
    "LANG",
    "LANGUAGE",
    "TZ",
    "CI",
    "NODE_ENV",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
];

/// `Some(name)` when `word` (unquoted) is a `NAME=value` assignment.
fn assignment_name(word: &str) -> Option<&str> {
    let (name, _) = word.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(name)
}

fn assignment_force(name: &str) -> Force {
    if BENIGN_ENV_VARS.contains(&name) || name.starts_with("LC_") {
        Force::None
    } else {
        Force::Env
    }
}

/// Option grammar of a wrapper command. Any option not listed here stops
/// unwrapping and forces a prompt (`sudo -s`, `env -S`, unknown flags).
struct WrapperSpec {
    /// Flags followed by a separate value word.
    with_value: &'static [&'static str],
    /// Flags taking no value.
    no_value: &'static [&'static str],
    /// Short flags whose value may be glued on (`-uroot`, `-oL`).
    glued: &'static [&'static str],
    /// Long `--flag=value` prefixes.
    long_eq: &'static [&'static str],
}

const NO_OPTIONS: WrapperSpec = WrapperSpec {
    with_value: &[],
    no_value: &[],
    glued: &[],
    long_eq: &[],
};

fn wrapper_spec(name: &str) -> Option<WrapperSpec> {
    let spec = match name {
        "builtin" | "nohup" => NO_OPTIONS,
        "command" | "time" => WrapperSpec {
            no_value: &["-p"],
            ..NO_OPTIONS
        },
        "exec" => WrapperSpec {
            with_value: &["-a"],
            no_value: &["-c", "-l", "-cl", "-lc"],
            ..NO_OPTIONS
        },
        "env" => WrapperSpec {
            with_value: &["-u", "--unset", "-C", "--chdir"],
            no_value: &["-i", "--ignore-environment", "-", "-v", "--debug"],
            glued: &["-u", "-C"],
            long_eq: &["--unset=", "--chdir="],
        },
        "nice" => WrapperSpec {
            with_value: &["-n", "--adjustment"],
            glued: &["-n"],
            long_eq: &["--adjustment="],
            ..NO_OPTIONS
        },
        "timeout" => WrapperSpec {
            with_value: &["-s", "--signal", "-k", "--kill-after"],
            no_value: &["--preserve-status", "--foreground", "-v", "--verbose"],
            glued: &["-s", "-k"],
            long_eq: &["--signal=", "--kill-after="],
        },
        "stdbuf" => WrapperSpec {
            with_value: &["-i", "-o", "-e", "--input", "--output", "--error"],
            glued: &["-i", "-o", "-e"],
            long_eq: &["--input=", "--output=", "--error="],
            ..NO_OPTIONS
        },
        "sudo" => WrapperSpec {
            with_value: &[
                "-u",
                "-g",
                "-C",
                "-D",
                "-h",
                "-p",
                "-r",
                "-t",
                "-T",
                "-U",
                "--user",
                "--group",
                "--close-from",
                "--chdir",
                "--host",
                "--prompt",
                "--role",
                "--type",
                "--command-timeout",
                "--other-user",
            ],
            no_value: &[
                "-E",
                "-H",
                "-n",
                "-b",
                "-A",
                "-S",
                "-P",
                "-k",
                "--preserve-env",
                "--set-home",
                "--non-interactive",
                "--background",
                "--askpass",
                "--stdin",
                "--preserve-groups",
                "--reset-timestamp",
            ],
            glued: &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-T", "-U"],
            long_eq: &[
                "--user=",
                "--group=",
                "--close-from=",
                "--chdir=",
                "--host=",
                "--prompt=",
                "--role=",
                "--type=",
                "--command-timeout=",
                "--other-user=",
                "--preserve-env=",
            ],
        },
        "doas" => WrapperSpec {
            with_value: &["-u"],
            no_value: &["-n"],
            glued: &["-u"],
            ..NO_OPTIONS
        },
        _ => return None,
    };
    Some(spec)
}

/// Whether `word` is a valid `timeout` duration (`10`, `1.5m`, `2h`).
fn is_duration(word: &str) -> bool {
    let digits = word.trim_end_matches(['s', 'm', 'h', 'd']);
    word.len() - digits.len() <= 1
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Peels `VAR=value` prefixes and wrapper commands (`command`, `builtin`,
/// `exec`, `env`, `nohup`, `nice`, `time`, `timeout`, `stdbuf`, `sudo`,
/// `doas`) off a word list. Returns the index of the word to check from and
/// the force the peeled prefix carries. A wrapper argument that cannot be
/// parsed safely leaves the wrapper in place and forces a prompt.
fn unwrap_wrappers(s: &str, words: &[(usize, usize)]) -> (usize, Force) {
    let word_at = |i: usize| unquote_word(&s[words[i].0..words[i].1]);
    let mut force = Force::None;
    let mut i = 0;
    while i < words.len() {
        let word = strip_bin_dir(word_at(i));
        if let Some(name) = assignment_name(&word) {
            force = force.max(assignment_force(name));
            i += 1;
            continue;
        }
        let Some(spec) = wrapper_spec(&word) else {
            return (i, force);
        };
        if matches!(word.as_str(), "sudo" | "doas") {
            force = Force::Privileged;
        }
        let wrapper_at = i;
        let unparsable = (wrapper_at, force.max(Force::Ask));
        i += 1;
        while i < words.len() {
            let opt = word_at(i);
            if opt == "--" {
                i += 1;
                break;
            }
            if !opt.starts_with('-') || (opt == "-" && word != "env") {
                break;
            }
            if spec.no_value.contains(&opt.as_str()) {
                i += 1;
            } else if spec.with_value.contains(&opt.as_str()) {
                if i + 1 >= words.len() {
                    return unparsable;
                }
                i += 2;
            } else if spec.long_eq.iter().any(|p| opt.starts_with(p))
                || spec
                    .glued
                    .iter()
                    .any(|p| opt.len() > p.len() && opt.starts_with(p))
            {
                i += 1;
            } else if word == "nice" && opt[1..].chars().all(|c| c.is_ascii_digit()) {
                // Old-style `nice -10 cmd`.
                i += 1;
            } else if word == "command" && matches!(opt.as_str(), "-v" | "-V" | "-pv" | "-pV") {
                // `command -v x` looks a command up and runs nothing.
                return (wrapper_at, force);
            } else {
                return unparsable;
            }
        }
        if word == "timeout" {
            if i >= words.len() || !is_duration(&word_at(i)) {
                return unparsable;
            }
            i += 1;
        }
    }
    // Only assignments and wrappers, no command (`FOO=1`, `env`, `nohup`):
    // check the segment as written.
    (0, force)
}

/// The form of a segment that permission rules are matched against, plus
/// how strongly the segment's shape overrides an allow verdict.
///
/// Unquoted whitespace is collapsed, leading keywords and grouping tokens are
/// stripped, leading `VAR=value` assignments and wrapper commands (`sudo`,
/// `env`, `nice -n 5`, `timeout 10`, ...) are peeled off, and the command
/// word is unquoted and reduced from a system bin path to its bare name. So
/// `/bin/rm  -rf x`, `\rm -rf x`, `then rm -rf x` and `sudo rm -rf x` are all
/// checked as `rm -rf x`. Peeling a privilege wrapper forces a prompt even in
/// Yolo mode; an assignment to a variable outside a small benign list, or a
/// wrapper argument that cannot be parsed, forces an ordinary one.
pub(crate) fn normalize_segment_with_force(segment: &str) -> (String, Force) {
    let mut s = collapse_whitespace(segment);
    loop {
        let before = s.len();
        while let Some(rest) = s.strip_prefix('(') {
            s = rest.trim_start().to_string();
        }
        for kw in LEADING_KEYWORDS {
            if let Some(rest) = s.strip_prefix(kw)
                && rest.starts_with(' ')
            {
                s = rest.trim_start().to_string();
                break;
            }
        }
        if s.len() == before {
            break;
        }
    }
    // A segment that came out of `( ... )` or `{ ...; }` keeps the closer.
    for (open, close) in [('(', ')'), ('{', '}')] {
        while s.ends_with(close) && s.matches(close).count() > s.matches(open).count() {
            s.pop();
            s.truncate(s.trim_end().len());
        }
    }
    let words = word_ranges(&s);
    let (first, force) = unwrap_wrappers(&s, &words);
    let s = &s[words.get(first).map_or(0, |w| w.0)..];
    let end = first_word_end(s);
    let (word, rest) = s.split_at(end);
    let word = strip_bin_dir(unquote_word(word));
    (format!("{word}{rest}"), force)
}

/// The rule-matching form of a segment; see [`normalize_segment_with_force`].
#[cfg(test)]
pub(crate) fn normalize_segment(segment: &str) -> String {
    normalize_segment_with_force(segment).0
}

/// One permission check the bash tool performs: the normalized segment and
/// how strongly the segment overrides an allow verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BashCheck {
    pub key: String,
    pub force: Force,
    /// Files the segment writes (see [`SegmentScan::write_targets`]).
    pub write_targets: Vec<Option<String>>,
}

/// The permission checks a bash command needs, one per segment.
pub(crate) fn plan_bash_checks(command: &str) -> Vec<BashCheck> {
    split_bash_commands(command)
        .iter()
        .map(|segment| {
            let (key, mut force) = normalize_segment_with_force(segment);
            let scan = scan_segment(segment);
            let mut write_targets = scan.write_targets;
            if let Some(out) = writes_output_operand(&key) {
                write_targets.push(Some(out));
            }
            if scan.substitution {
                force = force.max(Force::Ask);
            } else if !write_targets.is_empty() {
                force = force.max(Force::Write);
            }
            BashCheck {
                key,
                force,
                write_targets,
            }
        })
        .collect()
}

/// Commands whose allow rule covers a form that writes a file named by a
/// plain operand rather than an option a glob could spot: `uniq IN OUT`
/// writes OUT. Returns the written operand.
fn writes_output_operand(key: &str) -> Option<String> {
    let mut words = key.split(' ');
    if words.next() != Some("uniq") {
        return None;
    }
    let mut operands = 0;
    let mut last = "";
    let mut takes_value = false;
    for word in words {
        if takes_value {
            takes_value = false;
        } else if word == "--" {
            continue;
        } else if word.len() > 1 && word.starts_with('-') {
            // -f N, -s N, -w N take a separate value when not glued on.
            takes_value = matches!(word, "-f" | "-s" | "-w");
        } else {
            operands += 1;
            last = word;
        }
    }
    (operands >= 2).then(|| unquote_word(last))
}

/// Applies a segment's forced prompt to the checker's verdict. Deny always
/// stands; an explicit Ask stays Ask. For an allow:
/// - `Force::Env` prompts only in Guarded mode;
/// - `Force::Write` prompts in Guarded mode and is denied in the read-only
///   modes; Standard and Yolo keep the allow (Standard then checks the
///   written paths, see `check_perm_bash`);
/// - `Force::Ask` prompts, except in Yolo mode, and is denied in the
///   read-only modes;
/// - `Force::Privileged` prompts in every mode, Yolo included.
pub(crate) fn apply_forced_ask(
    result: CheckResult,
    mode: SecurityMode,
    force: Force,
) -> CheckResult {
    if force == Force::None {
        return result;
    }
    match result {
        CheckResult::Allowed | CheckResult::AllowedWithCoaching(_) => match mode {
            // Standard and Yolo trust environment assignments and leave
            // redirection targets to the path check in `check_perm_bash`.
            SecurityMode::Standard | SecurityMode::Yolo
                if matches!(force, Force::Env | Force::Write) =>
            {
                result
            }
            SecurityMode::ReadOnly | SecurityMode::PlanWrite if force == Force::Env => result,
            SecurityMode::Yolo if force == Force::Ask => result,
            SecurityMode::ReadOnly | SecurityMode::PlanWrite => CheckResult::Denied(
                "command substitution, output redirection or a wrapped command is not allowed in this mode"
                    .to_string(),
            ),
            _ => CheckResult::Ask,
        },
        other => other,
    }
}

/// The verdict for one bash segment: the bash rules, then the segment's
/// forced prompt (see [`apply_forced_ask`]), then, in Standard mode, the
/// files it writes through redirection get the same policy as a `write`
/// call: write deny rules apply, and a target outside the project (or one
/// that cannot be known statically) asks.
pub(crate) fn decide_bash_check(
    checker: &mut crate::permission::checker::PermissionChecker,
    key: &str,
    force: Force,
    write_targets: &[Option<String>],
) -> CheckResult {
    let mode = checker.mode();
    let result = apply_forced_ask(checker.check("bash", key), mode, force);
    if mode != SecurityMode::Standard
        || force != Force::Write
        || !matches!(
            result,
            CheckResult::Allowed | CheckResult::AllowedWithCoaching(_)
        )
    {
        return result;
    }
    let mut combined = result;
    for target in write_targets {
        let verdict = match target {
            Some(path) => checker.check_redirect_target(path),
            None => CheckResult::Ask,
        };
        match verdict {
            CheckResult::Denied(_) => return verdict,
            CheckResult::Ask => combined = CheckResult::Ask,
            _ => {}
        }
    }
    combined
}

/// The error returned when a bash call exceeds its timeout.
pub(crate) fn timeout_message(ms: u64) -> String {
    format!(
        "Command timed out after {ms} ms and was killed (with its whole process group). \
         If it legitimately needs longer, re-run it with a larger `timeout` (milliseconds)."
    )
}

/// The masked-path hint for a finished command, or `None`. A hint belongs in a
/// tool result only when the command actually failed, and this is the only
/// place that gate exists: the caller invokes this unconditionally, so there
/// is no second copy of the predicate to disagree with, and the branch under
/// test here is the branch production takes.
///
/// The mask list is taken as a `&Sandbox` rather than resolved by the caller
/// so the work behind it stays on the failing side of the gate: a successful
/// command pays for neither `dirs::home_dir()` nor the up-to-nine `exists()`
/// stat calls in `Sandbox::masked_roots`.
pub(crate) fn mask_hint_for_exit(
    exit_code: i32,
    command: &str,
    stderr: &str,
    sandbox: &Sandbox,
) -> Option<String> {
    if exit_code == 0 {
        return None;
    }
    let home = dirs::home_dir()?;
    mask_hint(command, stderr, &sandbox.masked_roots(), &home)
}

/// The no-network hint for a finished command, or `None`. Same shape as
/// `mask_hint_for_exit`: the caller invokes it unconditionally and every gate
/// lives here, so the branch under test is the branch production takes. The
/// sandbox check comes before the string matching because it is the cheap one
/// and because it is the one that keeps the hint honest: a session that runs
/// with the network on, or unsandboxed, must never be told the sandbox cut it.
pub(crate) fn network_hint_for_exit(
    exit_code: i32,
    stderr: &str,
    sandbox: &Sandbox,
) -> Option<String> {
    if exit_code == 0 || !sandbox.network_unshared() {
        return None;
    }
    network_hint(stderr)
}

/// The description every bash tool carries, whatever the session's sandbox
/// settings are.
const BASH_DESCRIPTION: &str =
    "Execute a bash command in the current working directory. Returns stdout and stderr.";

/// Appended to the description when this session's sandbox really will unshare
/// the network, so the model reads it in the tool definition instead of
/// discovering it by burning a turn on a command that cannot succeed and then
/// guessing at the cause. Fixed text and one sentence: a tool description is
/// prompt-cached context, not a place to render session state. The gate is
/// `network_unshared`, the same one the failure hint uses, so the two can
/// never tell the model different stories about the same session.
const NO_NETWORK_NOTICE: &str = " This session's sandbox runs commands without network access, so the internet, the local network, and services listening on the host are unreachable; a server started and used within a single command still works on 127.0.0.1.";

pub struct BashTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub sandbox: Sandbox,
    /// `None` = no truncation (matches the historical behaviour). `Some(n)`
    /// = head-only truncation after `n` lines with a recovery hint.
    pub max_output_lines: Option<u64>,
    /// When `Some`, commands are rewritten through `rtk rewrite` before
    /// execution so supported commands return compact output.
    #[cfg(feature = "rtk")]
    pub rtk: Option<Rtk>,
    /// Timeout applied when the model passes none, in milliseconds. `None`
    /// disables it (`bash_timeout_secs = 0`).
    pub default_timeout_ms: Option<u64>,
}

impl BashTool {
    pub fn new(
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        sandbox: Sandbox,
        max_output_lines: Option<u64>,
        #[cfg(feature = "rtk")] rtk: Option<Rtk>,
    ) -> Self {
        BashTool {
            permission,
            ask_tx,
            sandbox,
            max_output_lines,
            #[cfg(feature = "rtk")]
            rtk,
            default_timeout_ms: Some(DEFAULT_BASH_TIMEOUT_SECS * 1000),
        }
    }

    /// Sets the timeout used when the model passes none; `0` disables it.
    pub fn with_default_timeout_secs(mut self, secs: u64) -> Self {
        self.default_timeout_ms = (secs > 0).then(|| secs.saturating_mul(1000));
        self
    }
}

impl Tool for BashTool {
    const NAME: &'static str = "bash";

    type Error = ToolError;
    type Args = BashArgs;
    type Output = String;

    fn description(&self) -> String {
        let mut description = BASH_DESCRIPTION.to_string();
        if self.sandbox.network_unshared() {
            description.push_str(NO_NETWORK_NOTICE);
        }
        description
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Bash command to execute" },
                "timeout": { "type": "integer", "description": "Timeout in milliseconds (optional; a default of several minutes applies when omitted)" }
            },
            "required": ["command"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: BashArgs,
    ) -> Result<String, ToolError> {
        let checks = plan_bash_checks(&args.command);
        tracing::debug!(
            "tool bash start: cmd_len={}, timeout={:?}, num_commands={}",
            args.command.len(),
            args.timeout,
            checks.len(),
        );
        // Refuse before asking: a required sandbox with no backend fails every
        // command, so prompting the user for approval first is wasted.
        if let Some(reason) = self.sandbox.refusal_reason() {
            tracing::warn!("tool bash refused: {reason}");
            return Err(ToolError::Msg(reason));
        }

        let mut coaching: Option<String> = None;
        for check in &checks {
            if let Some(msg) = check_perm_bash(
                &self.permission,
                &self.ask_tx,
                &check.key,
                check.force,
                &check.write_targets,
            )
            .await?
            {
                coaching = Some(msg);
            }
        }

        // Permissions were checked against the original command; rtk only
        // wraps it in `rtk ...` calls, so the rewritten form needs no
        // re-check. Fail-open: any rewrite problem runs the original.
        #[cfg(feature = "rtk")]
        let command = match &self.rtk {
            Some(rtk) => match rtk.rewrite(&args.command).await {
                Some(rewritten) if rewritten != args.command => {
                    tracing::debug!("rtk rewrite: {:?} -> {:?}", args.command, rewritten);
                    rewritten
                }
                _ => args.command.clone(),
            },
            None => args.command.clone(),
        };
        #[cfg(not(feature = "rtk"))]
        let command = args.command.clone();

        let output = if let Some(ms) = args.timeout.or(self.default_timeout_ms) {
            match timeout(
                Duration::from_millis(ms),
                self.sandbox.output_command(&command),
            )
            .await
            {
                Ok(output) => output,
                Err(_) => {
                    // Dropping the timed-out future drops its process-group
                    // guard, which kills that command's group (and only that
                    // one: concurrently running bash calls are untouched).
                    tracing::error!("tool bash timeout: timeout_ms={}", ms);
                    return Err(ToolError::Msg(timeout_message(ms)));
                }
            }
        } else {
            self.sandbox.output_command(&command).await
        }?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let exit_code = output.status.code().unwrap_or(-1);

        if exit_code != 0 {
            tracing::warn!("tool bash: non-zero exit code={}", exit_code);
        }

        let mut result = String::new();
        if !stdout.is_empty() {
            result.push_str(&stdout);
        }
        if !stderr.is_empty() {
            if !result.is_empty() {
                result.push('\n');
            }
            result.push_str(&stderr);
        }
        if exit_code != 0 {
            result.push_str(&format!("\nExit code: {}", exit_code));
        }

        let result = if let Some(cap) = self.max_output_lines {
            let cap = cap as usize;
            let (head, total) = head_lines(&result, cap);
            if total > cap {
                format!(
                    "{}\n\n[truncated after {} lines — {} more lines elided; re-run with a narrower invocation or pipe through `tail`/`grep` to see trailing output]",
                    head,
                    cap,
                    total - cap,
                )
            } else {
                result
            }
        } else {
            result
        };

        let mut result = match coaching {
            Some(msg) => format!("{}\n\n{}", msg, result),
            None => result,
        };
        // Sandbox hints are appended last, after truncation and coaching, so
        // they always survive at the end of the tool result the model sees, and
        // in one pass so the result is not copied once per hint. The exit-code
        // gates live inside the two `*_for_exit` functions, which is also what
        // keeps a successful command from paying for the mask list or the
        // stderr scan.
        for hint in [
            mask_hint_for_exit(exit_code, &command, &stderr, &self.sandbox),
            network_hint_for_exit(exit_code, &stderr, &self.sandbox),
        ]
        .into_iter()
        .flatten()
        {
            result.push('\n');
            result.push_str(&hint);
        }
        tracing::debug!(
            "tool bash done: exit_code={}, output_len={}",
            exit_code,
            stdout.len() + stderr.len(),
        );
        Ok(result)
    }
}
