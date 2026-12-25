use clap::Parser;
use rig::tool::Tool;

use crate::agent::tools::{EditPatchArgs, EditPatchTool};
use crate::cli::Cli;
use crate::config::Config;
use crate::config::types::EditSystem;

struct TempFile(String);

impl TempFile {
    fn new(name: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "zerostack_edit_patch_test_{}_{}_{}.txt",
            name,
            std::process::id(),
            counter
        ));
        TempFile(path.to_string_lossy().into_owned())
    }

    fn path(&self) -> &str {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn patch_edit(path: &str, patch: &str) -> Result<String, String> {
    patch_edit_with_dry_run(path, patch, false).await
}

async fn patch_edit_with_dry_run(path: &str, patch: &str, dry_run: bool) -> Result<String, String> {
    EditPatchTool::new(None, None)
        .call(
            &mut rig::tool::ToolContext::new(),
            EditPatchArgs {
                path: path.into(),
                patch: patch.into(),
                dry_run: Some(dry_run),
            },
        )
        .await
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn test_patch_applies_single_hunk() {
    let tmp = TempFile::new("single");
    std::fs::write(tmp.path(), "alpha\nbeta\ngamma\n").unwrap();
    let result = patch_edit(tmp.path(), "@@\n alpha\n-beta\n+BETA\n gamma\n")
        .await
        .unwrap();
    assert!(result.contains("Applied 1 hunk(s)"), "{result}");
    assert!(result.contains("-beta"), "{result}");
    assert!(result.contains("+BETA"), "{result}");
    assert_eq!(
        std::fs::read_to_string(tmp.path()).unwrap(),
        "alpha\nBETA\ngamma\n"
    );
}

#[tokio::test]
async fn test_patch_applies_multiple_hunks_in_file_order() {
    let tmp = TempFile::new("multi");
    std::fs::write(tmp.path(), "alpha\nbeta\ngamma\ndelta\n").unwrap();
    let patch = "\
@@
-alpha
+ALPHA
@@
-gamma
+GAMMA
";
    let result = patch_edit(tmp.path(), patch).await.unwrap();
    assert!(result.contains("Applied 2 hunk(s)"), "{result}");
    assert_eq!(
        std::fs::read_to_string(tmp.path()).unwrap(),
        "ALPHA\nbeta\nGAMMA\ndelta\n"
    );
}

#[tokio::test]
async fn test_patch_rejects_changed_leading_indentation_without_changes() {
    let tmp = TempFile::new("indent");
    let original = "- texto inicial\n    continuación A\n    continuación B\n";
    std::fs::write(tmp.path(), original).unwrap();
    let patch = "\
@@
 - texto inicial
-  continuación A
-  continuación B
+  continuación A cambiada
+  continuación B
";
    let err = patch_edit(tmp.path(), patch).await.unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert!(err.contains("Hunk 1"), "{err}");
    assert!(
        err.contains("must match exactly, including whitespace and indentation"),
        "{err}"
    );
    assert!(err.contains("Closest lines in the file:"), "{err}");
    assert!(err.contains("continuación A"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_patch_rejects_ambiguous_context() {
    let tmp = TempFile::new("ambiguous");
    let original = "x\na\nx\na\n";
    std::fs::write(tmp.path(), original).unwrap();
    let err = patch_edit(tmp.path(), "@@\n-a\n+b\n").await.unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert!(err.contains("matched 2 times"), "{err}");
    assert!(err.contains("Line") || err.contains("-"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_patch_second_hunk_failure_leaves_first_unapplied() {
    let tmp = TempFile::new("second_fails");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let patch = "\
@@
-alpha
+ALPHA
@@
-missing
+MISSING
";
    let err = patch_edit(tmp.path(), patch).await.unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert!(err.contains("Hunk 2"), "{err}");
    assert!(err.contains("not found"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_patch_rejects_malformed_and_empty_patches() {
    let tmp = TempFile::new("malformed");
    let original = "alpha\nbeta\n";
    std::fs::write(tmp.path(), original).unwrap();

    let err = patch_edit(tmp.path(), "@@\nnot prefixed\n")
        .await
        .unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert!(err.contains("invalid hunk line prefix"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);

    let err = patch_edit(tmp.path(), "@@\n+orphan add\n")
        .await
        .unwrap_err();
    assert!(err.contains("no context or removed lines"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);

    let err = patch_edit(tmp.path(), "@@\n alpha\n").await.unwrap_err();
    assert!(err.contains("no changes"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);

    let err = patch_edit(tmp.path(), "").await.unwrap_err();
    assert!(err.contains("No patch hunks found"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_patch_rejects_overlapping_hunks() {
    let tmp = TempFile::new("overlap");
    let original = "a\nb\nc\n";
    std::fs::write(tmp.path(), original).unwrap();
    let patch = "\
@@
-a
-b
+X
@@
-b
-c
+Y
";
    let err = patch_edit(tmp.path(), patch).await.unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert!(err.contains("Hunk 1") && err.contains("Hunk 2"), "{err}");
    assert!(err.contains("overlap"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_patch_dry_run_validates_without_writing() {
    let tmp = TempFile::new("dry_run");
    let original = "alpha\nbeta\n";
    std::fs::write(tmp.path(), original).unwrap();
    let patch = "@@\n-beta\n+BETA\n";
    let result = patch_edit_with_dry_run(tmp.path(), patch, true)
        .await
        .unwrap();
    assert!(
        result.contains("Dry run: no changes were applied"),
        "{result}"
    );
    assert!(result.contains("1 hunk(s) validated"), "{result}");
    assert!(
        result.contains("-beta") && result.contains("+BETA"),
        "{result}"
    );
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);

    patch_edit(tmp.path(), patch).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path()).unwrap(),
        "alpha\nBETA\n"
    );
}

#[tokio::test]
async fn test_patch_preserves_line_endings_and_deletes_whole_lines() {
    let tmp = TempFile::new("crlf");
    std::fs::write(tmp.path(), "a\r\nb\r\nc\r\n").unwrap();
    patch_edit(tmp.path(), "@@\n-b\n+B\n").await.unwrap();
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"a\r\nB\r\nc\r\n");

    let tmp2 = TempFile::new("delete");
    std::fs::write(tmp2.path(), "a\nb\nc\n").unwrap();
    patch_edit(tmp2.path(), "@@\n a\n-b\n c\n").await.unwrap();
    assert_eq!(std::fs::read_to_string(tmp2.path()).unwrap(), "a\nc\n");
}

#[tokio::test]
async fn test_patch_rejects_noop() {
    let tmp = TempFile::new("noop");
    let original = "a\nb\n";
    std::fs::write(tmp.path(), original).unwrap();
    let err = patch_edit(tmp.path(), "@@\n-a\n+a\n").await.unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert!(err.contains("leaves the file unchanged"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_patch_matches_trailing_whitespace_exactly() {
    let tmp = TempFile::new("trailing");
    let original = "alpha  \nbeta\n";
    std::fs::write(tmp.path(), original).unwrap();
    let err = patch_edit(tmp.path(), "@@\n-alpha\n+ALPHA\n")
        .await
        .unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);

    patch_edit(tmp.path(), "@@\n-alpha  \n+ALPHA\n")
        .await
        .unwrap();
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"ALPHA\nbeta\n");

    let err = patch_edit(tmp.path(), "@@\n-beta \n+BETA\n")
        .await
        .unwrap_err();
    assert!(err.contains("No changes were applied"), "{err}");
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"ALPHA\nbeta\n");
}

#[test]
fn test_patch_mode_is_opt_in_via_config_and_cli() {
    assert_eq!(EditSystem::default(), EditSystem::Similarity);
    assert_eq!("patch".parse::<EditSystem>().unwrap(), EditSystem::Patch);
    assert_eq!(EditSystem::Patch.to_string(), "patch");

    let base = Config {
        edit_system: Some(EditSystem::Similarity),
        ..Config::default()
    };
    let merged = crate::config::merge_config_override(&base, "edit_system = \"patch\"").unwrap();
    assert_eq!(merged.edit_system, Some(EditSystem::Patch));

    let cli = Cli::try_parse_from(["zerostack", "--edit-system", "patch"]).unwrap();
    assert_eq!(cli.resolve_edit_system(&base), EditSystem::Patch);

    let cli = Cli::try_parse_from(["zerostack"]).unwrap();
    assert_eq!(cli.resolve_edit_system(&base), EditSystem::Similarity);
    assert_eq!(cli.resolve_edit_system(&merged), EditSystem::Patch);
}
