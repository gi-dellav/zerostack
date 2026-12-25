#[cfg(feature = "memory")]
use crate::extras::memory::{Mem, WriteMode, WriteTarget};
use crate::ui::slash::SlashCtx;
use crate::ui::slash::write_error;
#[cfg(feature = "memory")]
use crate::ui::slash::write_ok;
#[cfg(feature = "memory")]
use crate::ui::slash::write_result;

pub async fn handle(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    #[cfg(not(feature = "memory"))]
    {
        let _ = parts;
        write_error(
            ctx.renderer,
            "/memory is not available. Rebuild with:\n  cargo install --path . --debug --features memory",
        );
    }
    #[cfg(feature = "memory")]
    {
        match parts.get(1).copied() {
            None | Some("status") => handle_status(ctx),
            Some("search") => handle_search(parts, ctx),
            Some("read") => handle_read(parts, ctx),
            Some("write") => handle_write(parts, ctx),
            Some("editor") => return handle_editor(ctx),
            Some("clear") => handle_clear(parts, ctx),
            _ => {
                write_error(
                    ctx.renderer,
                    "usage: /memory [status|search|read|write|editor|clear]",
                );
            }
        }
    }
    Ok(())
}

#[cfg(feature = "memory")]
fn handle_status(ctx: &mut SlashCtx<'_>) {
    let mem = Mem::open();
    write_ok(ctx.renderer, "memory status:");

    let long_term = mem.memory_md();
    if long_term.exists() {
        match std::fs::metadata(&long_term) {
            Ok(m) => write_result(ctx.renderer, format!("  MEMORY.md: {}B", m.len())),
            Err(_) => write_result(ctx.renderer, "  MEMORY.md: exists (size unknown)"),
        }
    } else {
        write_result(ctx.renderer, "  MEMORY.md: (not created)");
    }

    let scratchpad = mem.scratchpad();
    if scratchpad.exists() {
        match std::fs::read_to_string(&scratchpad) {
            Ok(s) => {
                let open: Vec<&str> = s
                    .lines()
                    .filter(|l| {
                        let t = l.trim_start();
                        t.starts_with("- [ ]") || t.starts_with("* [ ]")
                    })
                    .collect();
                write_result(
                    ctx.renderer,
                    format!("  scratchpad: {} open item(s)", open.len()),
                );
            }
            Err(_) => write_result(ctx.renderer, "  scratchpad: exists (unreadable)"),
        }
    } else {
        write_result(ctx.renderer, "  scratchpad: (empty)");
    }

    let today = mem.daily_file(&mem.today);
    if today.exists() {
        match std::fs::read_to_string(&today) {
            Ok(s) => {
                let entries = s.lines().filter(|l| l.starts_with("### ")).count();
                write_result(ctx.renderer, format!("  today: {entries} entry(s)"));
            }
            Err(_) => write_result(ctx.renderer, "  today: exists (unreadable)"),
        }
    } else {
        write_result(ctx.renderer, "  today: (no entries)");
    }
}

#[cfg(feature = "memory")]
fn handle_search(parts: &[&str], ctx: &mut SlashCtx<'_>) {
    let query = memory_args(parts);
    if query.is_empty() {
        write_error(ctx.renderer, "usage: /memory search <query>");
        return;
    }
    let mem = Mem::open();
    let results = mem.search(query);
    let rendered = results.render(4000);
    write_ok(ctx.renderer, "search results:");
    for line in rendered.lines() {
        write_result(ctx.renderer, line);
    }
}

/// Valid `/memory read` sources, for usage/error hints.
#[cfg(feature = "memory")]
pub(crate) const READ_SOURCES_HINT: &str =
    "  sources: long_term, scratchpad, daily [YYYY-MM-DD], note <name>";
/// Valid `/memory write` targets, for usage/error hints.
#[cfg(feature = "memory")]
pub(crate) const WRITE_TARGETS_HINT: &str = "  targets: long_term, scratchpad, daily, note:<name>";

/// The argument text after `/memory <subcommand>`. `handle_slash` splits the
/// input with `splitn(3, ' ')`, so everything after the subcommand arrives as
/// ONE item (`parts[2]`); every handler re-splits it here.
#[cfg(feature = "memory")]
pub(crate) fn memory_args<'a>(parts: &[&'a str]) -> &'a str {
    parts[2..].first().copied().unwrap_or("").trim()
}

/// A `/memory read` request resolved to a file: `(path, label)`.
///
/// `args` is the text after `read`: `<source> [name]`. Errors carry the
/// message to show the user.
#[cfg(feature = "memory")]
pub(crate) fn resolve_read(mem: &Mem, args: &str) -> Result<(std::path::PathBuf, String), String> {
    let mut words = args.split_whitespace();
    let Some(source) = words.next() else {
        return Err("usage: /memory read <source> [name]".to_string());
    };
    let source = source.to_lowercase();
    let name = words.next();
    if words.next().is_some() {
        return Err(format!("too many arguments for /memory read {source}"));
    }
    let path = match source.as_str() {
        "long_term" | "long" | "scratchpad" if name.is_some() => {
            return Err(format!("/memory read {source} takes no name"));
        }
        "long_term" | "long" => mem.memory_md(),
        "scratchpad" => mem.scratchpad(),
        "daily" => {
            let date = name.unwrap_or(&mem.today);
            if !is_valid_date(date) {
                return Err(format!("invalid date: {date} (expected YYYY-MM-DD)"));
            }
            mem.daily_file(date)
        }
        "note" => {
            let Some(name) = name else {
                return Err("usage: /memory read note <name>".to_string());
            };
            mem.note_path(name)
                .ok_or_else(|| format!("invalid note name: {name}"))?
        }
        _ => return Err(format!("unknown source: {source}")),
    };
    Ok((path, source))
}

/// A `YYYY-MM-DD` calendar date. Strict, because the value is spliced into a
/// file path (`daily/<date>.md`).
#[cfg(feature = "memory")]
fn is_valid_date(date: &str) -> bool {
    date.len() == 10
        && date.chars().all(|c| c.is_ascii_digit() || c == '-')
        && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

/// A parsed `/memory write`: `(target, note name, content)`.
///
/// `args` is the text after `write`: `<target> <content>`, where the target
/// keyword is case-insensitive and a `note:<name>` keeps the name's case.
#[cfg(feature = "memory")]
pub(crate) fn parse_write(args: &str) -> Result<(WriteTarget, Option<&str>, &str), String> {
    let (target_str, content) = match args.split_once(char::is_whitespace) {
        Some((t, c)) => (t, c.trim()),
        None => (args, ""),
    };
    if target_str.is_empty() || content.is_empty() {
        return Err("usage: /memory write <target> <content>".to_string());
    }
    let lower = target_str.to_lowercase();
    let (target, name) = if lower.starts_with("note:") {
        let name = &target_str["note:".len()..];
        if name.is_empty() {
            return Err("usage: /memory write note:<name> <content>".to_string());
        }
        (WriteTarget::Note, Some(name))
    } else {
        match lower.as_str() {
            "long_term" | "long" => (WriteTarget::LongTerm, None),
            "scratchpad" => (WriteTarget::Scratchpad, None),
            "daily" => (WriteTarget::Daily, None),
            _ => return Err(format!("unknown target: {lower}")),
        }
    };
    Ok((target, name, content))
}

/// The target of `/memory clear <scratchpad|daily>`.
#[cfg(feature = "memory")]
pub(crate) fn parse_clear(args: &str) -> Result<WriteTarget, String> {
    let mut words = args.split_whitespace();
    let target = words.next().map(str::to_lowercase);
    if words.next().is_some() {
        return Err("usage: /memory clear scratchpad|daily".to_string());
    }
    match target.as_deref() {
        None => Err("usage: /memory clear scratchpad|daily".to_string()),
        Some("scratchpad") => Ok(WriteTarget::Scratchpad),
        Some("daily") => Ok(WriteTarget::Daily),
        Some(_) => Err("clear only supports: scratchpad, daily".to_string()),
    }
}

#[cfg(feature = "memory")]
fn handle_read(parts: &[&str], ctx: &mut SlashCtx<'_>) {
    let mem = Mem::open();
    let (p, source) = match resolve_read(&mem, memory_args(parts)) {
        Ok(found) => found,
        Err(msg) => {
            write_error(ctx.renderer, msg);
            write_result(ctx.renderer, READ_SOURCES_HINT);
            return;
        }
    };
    match std::fs::read_to_string(&p) {
        Ok(s) => {
            let capped: String = if s.len() > 4000 {
                s.chars().take(4000).collect::<String>() + "\n…[truncated]"
            } else {
                s
            };
            write_ok(ctx.renderer, format!("{} ({source}):", p.display()));
            for line in capped.lines() {
                write_result(ctx.renderer, line);
            }
        }
        Err(e) => write_error(ctx.renderer, format!("read error: {e}")),
    }
}

#[cfg(feature = "memory")]
fn handle_write(parts: &[&str], ctx: &mut SlashCtx<'_>) {
    let (target, name, content) = match parse_write(memory_args(parts)) {
        Ok(parsed) => parsed,
        Err(msg) => {
            write_error(ctx.renderer, msg);
            write_result(ctx.renderer, WRITE_TARGETS_HINT);
            return;
        }
    };
    match Mem::open().write(target, content, WriteMode::Append, name) {
        Ok(msg) => write_ok(ctx.renderer, msg),
        Err(e) => write_error(ctx.renderer, format!("write error: {e}")),
    }
}

#[cfg(feature = "memory")]
fn handle_editor(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let mem = Mem::open();
    let path = mem.memory_md();
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        write_error(ctx.renderer, format!("cannot create memory dir: {e}"));
        return Ok(());
    }
    // Create the file only when missing: writing "" unconditionally would
    // wipe the existing long-term memory before the editor even opens it.
    if let Err(e) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        write_error(
            ctx.renderer,
            format!("cannot prepare {}: {e}", path.display()),
        );
        return Ok(());
    }
    write_ok(
        ctx.renderer,
        format!("opening {} in editor...", path.display()),
    );
    Err(anyhow::Error::new(
        crate::ui::slash::SlashOutcome::DeferEditor { path },
    ))
}

#[cfg(feature = "memory")]
fn handle_clear(parts: &[&str], ctx: &mut SlashCtx<'_>) {
    let target = match parse_clear(memory_args(parts)) {
        Ok(target) => target,
        Err(msg) => {
            write_error(ctx.renderer, msg);
            return;
        }
    };
    match Mem::open().write(target, "", WriteMode::Overwrite, None) {
        Ok(msg) => write_ok(ctx.renderer, msg),
        Err(e) => write_error(ctx.renderer, format!("clear error: {e}")),
    }
}
