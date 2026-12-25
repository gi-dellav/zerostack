use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::AsyncWriteExt;

/// Atomically write `contents` to `path`.
///
/// Writes to a temporary file in the *same directory* as `path`, then renames
/// it over the target. POSIX `rename(2)` is atomic, so neither a concurrent
/// reader nor a process that is killed mid-write (e.g. the terminal being
/// closed → SIGHUP) can ever observe a truncated or partially-written file: the
/// target is always either the complete old contents or the complete new
/// contents.
///
/// This replaces the previous `tokio::fs::write` calls, which used
/// open-truncate-then-stream and could leave an existing file destroyed if the
/// process died after truncation but before the write completed.
///
/// Note: this intentionally does *not* fsync. Atomicity against a killed
/// process comes from `rename` alone; fsync would only buy durability across a
/// power loss / kernel panic, at ~20-50x the per-write cost, which is not the
/// failure mode being defended against here.
///
/// If `path` is a symlink (or chain of symlinks), the write goes *through* it to
/// the file it points at, leaving the link intact; a plain rename would replace
/// the link with a regular file.
///
/// If `path` already exists, its permission bits are copied onto the new file —
/// a plain create-and-rename would otherwise reset them to the umask default
/// and silently drop e.g. the executable bit on scripts.
///
/// The temp file lives in the same directory (not the system temp dir) because
/// `rename` is only atomic within a single filesystem.
pub async fn atomic_write(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    // Write *through* symlinks: if the target is a symlink (or a chain of them),
    // resolve to the final file so the rename replaces that file and leaves the
    // link itself intact. A plain rename over a symlink would instead clobber the
    // link with a regular file. A non-symlink path is returned unchanged.
    let resolved = resolve_symlink_target(path.as_ref()).await;
    let path = resolved.as_path();
    tracing::debug!(
        "atomic_write: {} ({} bytes)",
        path.display(),
        contents.as_ref().len(),
    );
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };

    let tmp_path = unique_tmp_path(path, &dir);

    // Write into the temp file, cleaning it up on any failure so we never leave
    // stray `.*.zswrite.*.tmp` files behind on error.
    //
    // Deliberately no fsync: the crash-safety we need here comes entirely from
    // `rename(2)`, which is atomic, so a process killed mid-write (terminal
    // closed → SIGHUP, or a crash) can never leave a truncated target. fsync
    // would only add power-loss durability — at ~20-50x the per-write cost — and
    // that is out of scope for this threat model. The file is closed at the end
    // of this block (scope exit), before the rename.
    let write_result = async {
        let mut f = tokio::fs::File::create(&tmp_path).await?;
        f.write_all(contents.as_ref()).await?;
        f.flush().await?;
        Ok::<(), std::io::Error>(())
    }
    .await;
    if let Err(e) = write_result {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(e);
    }

    // Preserve the original file's permissions when replacing an existing file.
    // (For brand-new files `metadata` errors out and we keep the default perms.)
    if let Ok(meta) = tokio::fs::metadata(path).await {
        let _ = tokio::fs::set_permissions(&tmp_path, meta.permissions()).await;
    }

    // Atomic replace.
    if let Err(e) = tokio::fs::rename(&tmp_path, path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(e);
    }
    Ok(())
}

/// Build a collision-free temp path next to `target`, within `dir`.
///
/// Uniqueness across parallel agents comes from the process id; uniqueness
/// within a single process comes from the monotonic counter. Both matter
/// because multistack runs many zerostack processes concurrently.
fn unique_tmp_path(target: &Path, dir: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = target.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    dir.join(format!(".{stem}.zswrite.{}.{n}.tmp", std::process::id()))
}

/// Follow a symlink (or chain of symlinks) to the file it ultimately points at,
/// so an atomic write replaces that file rather than the link.
///
/// Relative link targets are resolved against the directory of the link that
/// produced them, matching POSIX semantics. The number of hops is bounded (as
/// the kernel bounds `MAXSYMLINKS`) to avoid looping on a cyclic link. If `path`
/// is not a symlink, or a link is broken/unreadable, the best path resolved so
/// far is returned — so a plain file, a new file, or a broken link all behave
/// sensibly (we just write to that path).
async fn resolve_symlink_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match tokio::fs::symlink_metadata(&current).await {
            Ok(meta) if meta.file_type().is_symlink() => match tokio::fs::read_link(&current).await
            {
                Ok(target) => {
                    current = if target.is_absolute() {
                        target
                    } else if let Some(parent) = current.parent() {
                        parent.join(target)
                    } else {
                        target
                    };
                }
                Err(_) => break,
            },
            _ => break,
        }
    }
    current
}

pub fn expand_tilde(s: &str) -> String {
    expand_tilde_with_home(s, dirs::home_dir().as_deref())
}

/// Core of [`expand_tilde`] with the home directory supplied by the caller, so
/// code that already knows which home it is expanding against (the sandbox
/// mask/expose validation, which is pure by design) does not have to re-derive
/// it from process state. `None` models a host with no home directory: every
/// `~`/`$HOME` form is then returned unchanged, which is what the callers of
/// [`expand_tilde`] have always seen in that situation.
pub fn expand_tilde_with_home(s: &str, home: Option<&Path>) -> String {
    let home = || home.map(|p| p.to_string_lossy().to_string());

    if s == "~" || s == "$HOME" {
        if let Some(h) = home() {
            return h;
        }
        return s.to_string();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(h) = home() {
            return std::path::Path::new(&h)
                .join(rest)
                .to_string_lossy()
                .to_string();
        }
        return s.to_string();
    }
    if let Some(rest) = s.strip_prefix("$HOME/")
        && let Some(h) = home()
    {
        return std::path::Path::new(&h)
            .join(rest)
            .to_string_lossy()
            .to_string();
    }
    s.to_string()
}

/// Synchronous atomic write with a collision-free temp file.
///
/// Writes `contents` to a uniquely named temp file in the same directory as
/// `path` (`.<name>.zswrite.<pid>.<uuid>.tmp`), fsyncs it, then renames it over
/// `path`. Unlike a fixed `<path>.tmp` name, two processes (or threads) saving
/// the same file at once can never write into, or rename away, each other's
/// temp file: the last rename wins with a complete file.
///
/// The parent directory is created if missing. Symlinks are written through,
/// like [`atomic_write`].
///
/// `mode` (Unix only) sets the permission bits of the new file. The temp file
/// is *created* with that mode, so the content is never visible with looser
/// permissions, even for a moment; replacing the file also tightens an existing
/// file that had looser bits. With `None`, an existing file's permissions are
/// preserved and a new file gets the umask default. On non-Unix platforms
/// `mode` is ignored.
pub fn atomic_write_sync(
    path: &Path,
    contents: impl AsRef<[u8]>,
    mode: Option<u32>,
) -> std::io::Result<()> {
    use std::io::Write;

    let resolved = resolve_symlink_target_sync(path);
    let path = resolved.as_path();
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&dir)?;

    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    let tmp_path = dir.join(format!(
        ".{name}.zswrite.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(m);
    }

    let write_result = (|| {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(contents.as_ref())?;
        // The create mode is filtered by the umask; set the exact bits.
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(m))?;
        }
        if mode.is_none()
            && let Ok(meta) = std::fs::metadata(path)
        {
            let _ = f.set_permissions(meta.permissions());
        }
        f.sync_all()?;
        Ok::<(), std::io::Error>(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    // Persist the rename itself (best effort; not supported everywhere).
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(&dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Sidecar lock path for `path`: `<path>.lock` (e.g. `MEMORY.md.lock`).
pub fn lock_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// An advisory exclusive lock on `<path>.lock`, held until dropped.
///
/// Used around read-modify-write cycles on shared files (the global chat
/// history, memory files) so concurrent zerostack processes serialize instead
/// of losing each other's updates. The lock is advisory: it only coordinates
/// writers that also take it. Dropping the guard (including on early return
/// or panic) closes the handle, which releases the lock. The sidecar file is
/// left in place: removing it would race with another process opening it.
#[derive(Debug)]
pub struct FileLock {
    _file: std::fs::File,
}

/// Block until the exclusive lock for `path` is acquired. See [`FileLock`].
pub fn lock_exclusive(path: &Path) -> std::io::Result<FileLock> {
    let lock_path = lock_path_for(path);
    if let Some(parent) = lock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    file.lock()?;
    Ok(FileLock { _file: file })
}

/// Run `f` while holding [`lock_exclusive`] on `path`.
pub fn with_file_lock<T, E>(path: &Path, f: impl FnOnce() -> Result<T, E>) -> Result<T, E>
where
    E: From<std::io::Error>,
{
    let _lock = lock_exclusive(path)?;
    f()
}

/// Synchronous counterpart of [`resolve_symlink_target`].
fn resolve_symlink_target_sync(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(&current) {
                Ok(target) => {
                    current = if target.is_absolute() {
                        target
                    } else if let Some(parent) = current.parent() {
                        parent.join(target)
                    } else {
                        target
                    };
                }
                Err(_) => break,
            },
            _ => break,
        }
    }
    current
}
