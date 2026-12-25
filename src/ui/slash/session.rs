use std::io::Read;

use compact_str::CompactString;

use crate::ui::events::render_session;
use crate::ui::slash::{SlashCtx, undo_last, write_error, write_ok, write_result};

fn format_session_line(s: &crate::session::Session) -> String {
    let last = s
        .messages
        .last()
        .map(|m| format!("...{}", m.content.chars().take(30).collect::<String>()))
        .unwrap_or_default();
    let time = crate::ui::events::format_time(&s.updated_at);
    let name_part = if s.name.is_empty() {
        String::new()
    } else {
        format!("  [{}]", s.name)
    };
    format!(
        "  {}  {}  {}msgs  {}  {}{}",
        crate::session::short_id(&s.id),
        time,
        s.messages.len(),
        s.model,
        last,
        name_part
    )
}

pub async fn handle(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match parts[0] {
        "/sessions" => handle_sessions(parts, ctx).await,
        "/rename" => handle_rename(parts, ctx).await,
        "/clear" | "/new" => handle_clear(ctx).await,
        "/undo" => handle_undo(ctx).await,
        "/redo" => handle_redo(ctx).await,
        "/rewind" => handle_rewind(ctx).await,
        "/retry" => handle_retry(ctx).await,
        "/quit" | "/exit" => handle_quit(ctx).await,
        "/history" => handle_history(ctx).await,
        #[cfg(feature = "export")]
        "/export" => handle_export(parts, ctx).await,
        #[cfg(feature = "export")]
        "/import" => handle_import(parts, ctx).await,
        #[cfg(feature = "export")]
        "/share" => handle_share(ctx).await,
        _ => Ok(()),
    }
}

#[cfg(feature = "export")]
async fn handle_export(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let default_name = format!(
        "zerostack-session-{}.html",
        crate::session::short_id(&ctx.session.id)
    );
    let path = parts
        .get(1)
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .unwrap_or(&default_name);
    let (content, kind) = if path.ends_with(".jsonl") {
        (
            crate::extras::export::session_to_jsonl(ctx.session),
            "JSONL",
        )
    } else {
        (crate::extras::export::session_to_html(ctx.session), "HTML")
    };
    match std::fs::write(path, content) {
        Ok(()) => write_ok(ctx.renderer, format!("exported {} to {}", kind, path)),
        Err(e) => write_error(ctx.renderer, format!("export failed: {}", e)),
    }
    Ok(())
}

#[cfg(feature = "export")]
async fn handle_import(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let Some(path) = parts.get(1).map(|p| p.trim()).filter(|p| !p.is_empty()) else {
        write_error(ctx.renderer, "usage: /import <file.jsonl|session.json>");
        return Ok(());
    };
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            write_error(ctx.renderer, format!("failed to read {}: {}", path, e));
            return Ok(());
        }
    };

    // Native session JSON imports directly; anything else is parsed as a
    // JSONL export (one message per line).
    let mut session = if content.trim_start().starts_with('{') {
        match serde_json::from_str::<crate::session::Session>(&content) {
            Ok(s) => s,
            Err(e) => {
                write_error(ctx.renderer, format!("invalid session file: {}", e));
                return Ok(());
            }
        }
    } else {
        let messages = match crate::extras::export::parse_jsonl_import(&content) {
            Ok(m) => m,
            Err(e) => {
                write_error(ctx.renderer, format!("invalid JSONL session: {}", e));
                return Ok(());
            }
        };
        let name = std::path::Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "imported".to_string());
        let mut session = crate::session::Session::new(
            ctx.session.provider.as_str(),
            ctx.session.model.as_str(),
            ctx.session.context_window,
            &name,
        );
        for msg in messages {
            session.add_message(msg.role, &msg.content);
        }
        session
    };

    // Never trust identity or approvals from an imported file: fresh id (no
    // overwrite of an existing session), empty permission allowlist.
    session.prepare_import();
    let msg_count = session.messages.len();
    if let Err(e) = crate::session::storage::save_session(&session) {
        write_error(ctx.renderer, format!("failed to save session: {}", e));
        return Ok(());
    }
    *ctx.session = session;
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    write_ok(
        ctx.renderer,
        format!("imported session from {} ({} msgs)", path, msg_count),
    );
    Ok(())
}

#[cfg(feature = "export")]
async fn handle_share(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let filename = format!(
        "zerostack-session-{}.html",
        crate::session::short_id(&ctx.session.id)
    );
    let html = crate::extras::export::session_to_html(ctx.session);
    let description = if ctx.session.name.is_empty() {
        "zerostack session".to_string()
    } else {
        format!("zerostack session: {}", ctx.session.name)
    };
    match crate::extras::export::share_gist(&filename, &html, &description).await {
        Ok(url) => write_ok(ctx.renderer, format!("shared as secret gist: {}", url)),
        Err(e) => write_error(ctx.renderer, format!("share failed: {}", e)),
    }
    Ok(())
}

async fn handle_rename(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if parts.len() < 2 || parts[1].is_empty() {
        if ctx.session.name.is_empty() {
            write_ok(
                ctx.renderer,
                "current session has no name. Usage: /rename <name>",
            );
        } else {
            write_ok(
                ctx.renderer,
                format!(
                    "current session name: \"{}\". Usage: /rename <new-name>",
                    ctx.session.name
                ),
            );
        }
        return Ok(());
    }
    let new_name = parts[1..].join(" ").trim().to_string();
    ctx.session.name = CompactString::new(&new_name);
    crate::session::storage::save_session(ctx.session)?;
    write_ok(ctx.renderer, format!("session renamed to \"{}\"", new_name));
    Ok(())
}

async fn handle_sessions(parts: &[&str], ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if parts.len() < 2 {
        let sessions = crate::session::storage::find_recent_sessions(20)?;
        if sessions.is_empty() {
            write_ok(ctx.renderer, "no saved sessions");
        } else {
            write_ok(
                ctx.renderer,
                format!("recent sessions ({}):", sessions.len()),
            );
            for s in &sessions {
                write_result(ctx.renderer, format_session_line(s));
            }
        }
    } else if parts[1] == "delete" && parts.len() >= 3 {
        let prefix = parts[2].trim();
        let sessions = crate::session::storage::find_sessions_by_prefix(prefix)?;
        if sessions.is_empty() {
            write_ok(ctx.renderer, format!("no session matching '{}'", prefix));
        } else if sessions.len() == 1 {
            if let Some(s) = sessions.into_iter().next() {
                let id = s.id.clone();
                let preview = s
                    .messages
                    .last()
                    .map(|m| format!("...{}", m.content.chars().take(40).collect::<String>()))
                    .unwrap_or_default();
                if let Err(e) = crate::session::storage::delete_session(&id) {
                    write_error(ctx.renderer, format!("failed to delete: {}", e));
                } else {
                    write_ok(
                        ctx.renderer,
                        format!(
                            "deleted session {} {}",
                            crate::session::short_id(&id),
                            preview
                        ),
                    );
                }
            }
        } else {
            write_ok(
                ctx.renderer,
                format!("multiple sessions match '{}', be more specific", prefix),
            );
            for s in &sessions {
                write_result(ctx.renderer, format_session_line(s));
            }
        }
    } else {
        let prefix = parts[1].trim();
        let sessions = crate::session::storage::find_sessions_by_prefix(prefix)?;
        if sessions.is_empty() {
            write_ok(ctx.renderer, format!("no session matching '{}'", prefix));
        } else if sessions.len() == 1 {
            if let Some(s) = sessions.into_iter().next() {
                let msg_count = s.messages.len();
                *ctx.session = s;
                render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
                write_ok(ctx.renderer, format!("loaded session ({} msgs)", msg_count));
            }
        } else {
            write_ok(
                ctx.renderer,
                format!("multiple sessions match '{}':", prefix),
            );
            for s in &sessions {
                write_result(ctx.renderer, format_session_line(s));
            }
        }
    }
    Ok(())
}

async fn handle_clear(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    #[cfg(feature = "hooks")]
    crate::extras::hooks::dispatch_session_end("clear").await;
    ctx.session.messages.clear();
    ctx.session.total_estimated_tokens = 0;
    ctx.session.reset_calibration();
    ctx.session.compactions.clear();
    ctx.context.chain_declined.clear();
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    #[cfg(feature = "hooks")]
    crate::extras::hooks::dispatch_session_start("clear").await;
    Ok(())
}

async fn handle_undo(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let removed = undo_last(ctx.session);
    if removed == 0 {
        write_ok(ctx.renderer, "nothing to undo");
        return Ok(());
    }

    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    write_ok(ctx.renderer, format!("removed {} message(s)", removed));

    write_ok(ctx.renderer, "  git stash working changes? [y/N] ");

    let do_stash = tokio::task::spawn_blocking(|| {
        let mut buf = [0u8; 1];
        std::io::stdin().read_exact(&mut buf).is_ok() && (buf[0] == b'y' || buf[0] == b'Y')
    })
    .await
    .unwrap_or(false);

    if do_stash {
        let out_res = tokio::task::spawn_blocking(|| {
            std::process::Command::new("git").args(["stash"]).output()
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
        match out_res {
            Ok(out) if out.status.success() => {
                write_ok(ctx.renderer, "git stash done");
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                write_error(ctx.renderer, format!("git stash failed: {}", stderr.trim()));
            }
            Err(e) => {
                write_error(ctx.renderer, format!("git stash failed: {}", e));
            }
        }
    }

    Ok(())
}

async fn handle_redo(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    if !ctx.session.redo() {
        write_ok(ctx.renderer, "nothing to redo");
        return Ok(());
    }
    render_session(ctx.renderer, ctx.session, ctx.cli, ctx.cfg, ctx.context)?;
    write_ok(ctx.renderer, "restored the last rewind");
    Ok(())
}

async fn handle_rewind(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let targets = crate::ui::rewind_targets(ctx.session);
    if targets.is_empty() {
        write_ok(ctx.renderer, "nothing to rewind to");
        return Ok(());
    }
    ctx.input.start_rewind_picker(targets);
    Ok(())
}

async fn handle_retry(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    let last_user = ctx
        .session
        .messages
        .iter()
        .rev()
        .find(|m| m.role == crate::session::MessageRole::User)
        .cloned();
    match last_user {
        Some(msg) => {
            ctx.input.buffer = msg.content.clone();
            ctx.input.cursor = msg.content.len();
            write_ok(ctx.renderer, "edit last message and press Enter to retry");
        }
        None => {
            write_ok(ctx.renderer, "no previous message to retry");
        }
    }
    Ok(())
}

async fn handle_quit(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    *ctx.is_running = false;
    Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "quit").into())
}

async fn handle_history(ctx: &mut SlashCtx<'_>) -> anyhow::Result<()> {
    match crate::session::chat_history::load_history() {
        Ok(entries) => {
            if entries.is_empty() {
                write_ok(ctx.renderer, "no chat history");
            } else {
                write_ok(
                    ctx.renderer,
                    format!("global chat history ({} entries):", entries.len()),
                );
                for entry in entries.iter().rev().take(10).rev() {
                    let preview: String = entry.content.chars().take(80).collect();
                    write_result(ctx.renderer, format!("  {}", preview));
                }
                if entries.len() > 10 {
                    write_ok(ctx.renderer, "  ... (showing last 10)");
                }
            }
        }
        Err(e) => {
            write_error(ctx.renderer, format!("failed to load chat history: {}", e));
        }
    }
    Ok(())
}
