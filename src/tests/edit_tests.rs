// These tests deliberately hold EDIT_SYSTEM_GUARD across .await points to keep
// the process-global edit system fixed for the whole async test (see the guard
// doc below), so the lint does not apply here.
#![allow(clippy::await_holding_lock)]

use crate::agent::tools::crc::crc32_hex;
use crate::agent::tools::set_edit_system;
use crate::agent::tools::{EditArgs, EditOp, ReadArgs, edit};
use crate::config::types::EditSystem;
use rig::tool::Tool;

/// The edit system is a process-global, and `cargo test` runs tests in parallel,
/// so a `Similarity` test could otherwise have the global flipped to `Hashedit`
/// by a concurrent test mid-run. Serialize every test that touches it: lock this
/// shared mutex (held for the test's lifetime via the returned guard) and set
/// the system atomically.
static EDIT_SYSTEM_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serialize_edit_system(es: EditSystem) -> std::sync::MutexGuard<'static, ()> {
    let guard = EDIT_SYSTEM_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    set_edit_system(es);
    guard
}

struct TempFile(String);

impl TempFile {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join(format!("zerostack_test_{}", name))
            .to_string_lossy()
            .to_string();
        TempFile(path)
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

// ── Similarity (V1) tests ──────────────────────────────────────────────

#[tokio::test]
async fn test_sim_rejects_no_blocks() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("noblocks.txt");
    std::fs::write(tmp.path(), "hello world\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: Some("no blocks here".into()),
                file_crc: None,
                edits: None,
            },
        )
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("No SEARCH/REPLACE blocks found"));
}

#[tokio::test]
async fn test_sim_rejects_empty_search() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("emptysearch.txt");
    std::fs::write(tmp.path(), "hello world\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: Some("<<<<<<< SEARCH\n=======\nreplacement\n>>>>>>> REPLACE".into()),
                file_crc: None,
                edits: None,
            },
        )
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("has empty search text"));
}

#[tokio::test]
async fn test_sim_search_not_found() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("notfound2.txt");
    std::fs::write(tmp.path(), "hello world\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(&mut rig::tool::ToolContext::new(), EditArgs {
            path: tmp.path().into(),
            block: Some(
                "<<<<<<< SEARCH\nthis does not exist in file\n=======\nreplacement\n>>>>>>> REPLACE"
                    .into(),
            ),
            file_crc: None,
            edits: None,
        })
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("not found"));
}

#[tokio::test]
async fn test_sim_single_block_replacement() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("single2.txt");
    std::fs::write(tmp.path(), "before after done\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: Some("<<<<<<< SEARCH\nafter\n=======\nmiddle\n>>>>>>> REPLACE".into()),
                file_crc: None,
                edits: None,
            },
        )
        .await
        .unwrap();
    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "before middle done\n");
    assert!(result.contains("Applied 1 edit(s)"));
}

#[tokio::test]
async fn test_sim_multi_block_atomic() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("multiblock.txt");
    std::fs::write(tmp.path(), "aaa\nbbb\nccc\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: Some(
                    "\
<<<<<<< SEARCH
aaa
=======
AAA
>>>>>>> REPLACE

<<<<<<< SEARCH
ccc
=======
CCC
>>>>>>> REPLACE"
                        .into(),
                ),
                file_crc: None,
                edits: None,
            },
        )
        .await
        .unwrap();
    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "AAA\nbbb\nCCC\n");
    assert!(result.contains("Applied 2 edit(s)"));
}

#[tokio::test]
async fn test_sim_multi_match_returns_error() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("multi2.txt");
    std::fs::write(tmp.path(), "hello world, hello there\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: Some("<<<<<<< SEARCH\nhello\n=======\nbye\n>>>>>>> REPLACE".into()),
                file_crc: None,
                edits: None,
            },
        )
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("matched 2 times"));
}

#[tokio::test]
async fn test_sim_preserves_crlf_line_endings() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("crlf2.txt");
    std::fs::write(tmp.path(), "line1\r\nline2\r\nline3\r\n").unwrap();
    let tool = edit::EditTool::new(None, None);
    tool.call(
        &mut rig::tool::ToolContext::new(),
        EditArgs {
            path: tmp.path().into(),
            block: Some("<<<<<<< SEARCH\nline2\n=======\nmodified\n>>>>>>> REPLACE".into()),
            file_crc: None,
            edits: None,
        },
    )
    .await
    .unwrap();
    let raw = std::fs::read(tmp.path()).unwrap();
    assert!(
        raw.windows(2).any(|w| w == b"\r\n"),
        "CRLF should be preserved"
    );
}

#[tokio::test]
async fn test_sim_normalized_match_does_not_corrupt_preceding_lines() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("normalized_trimmed.txt");
    let original = "# Release notes  \nVersion: 1.4  \nAuthor: dana  \n\nStatus: draft  \nOwner: bob\nReviewed: no\n";
    std::fs::write(tmp.path(), original).unwrap();
    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: Some(
                    "<<<<<<< SEARCH\nStatus: draft\nOwner: bob\n=======\nStatus: final\nOwner: alice\n>>>>>>> REPLACE"
                        .into(),
                ),
                file_crc: None,
                edits: None,
            },
        )
        .await
        .unwrap();

    assert!(result.contains("Applied 1 edit(s)"));
    assert!(result.contains("matched after whitespace normalization"));
    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(
        content,
        "# Release notes  \nVersion: 1.4  \nAuthor: dana  \n\nStatus: final\nOwner: alice\nReviewed: no\n"
    );
}

#[tokio::test]
async fn test_sim_normalized_match_after_collapsed_blank_lines() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("normalized_blanks.txt");
    let original = "before\n\n\n\ntarget\nnext\n";
    std::fs::write(tmp.path(), original).unwrap();
    let tool = edit::EditTool::new(None, None);
    tool.call(
        &mut rig::tool::ToolContext::new(),
        EditArgs {
            path: tmp.path().into(),
            block: Some("<<<<<<< SEARCH\ntarget\n=======\nTARGET\n>>>>>>> REPLACE".into()),
            file_crc: None,
            edits: None,
        },
    )
    .await
    .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "before\n\n\n\nTARGET\nnext\n");
}

#[tokio::test]
async fn test_sim_normalized_match_preserves_newline() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("normalized_newline.txt");
    let original = "before\nStatus: draft  \nOwner: bob  \nnext\n";
    std::fs::write(tmp.path(), original).unwrap();
    let tool = edit::EditTool::new(None, None);
    tool.call(
        &mut rig::tool::ToolContext::new(),
        EditArgs {
            path: tmp.path().into(),
            block: Some(
                "<<<<<<< SEARCH\nStatus: draft\nOwner: bob\n=======\nStatus: final\nOwner: alice\n>>>>>>> REPLACE"
                    .into(),
            ),
            file_crc: None,
            edits: None,
        },
    )
    .await
    .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "before\nStatus: final\nOwner: alice\nnext\n");
}

#[tokio::test]
async fn test_sim_normalized_match_after_tabs() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("normalized_tabs.txt");
    let original = "\tHeader\nStatus: draft  \nOwner: bob\n";
    std::fs::write(tmp.path(), original).unwrap();
    let tool = edit::EditTool::new(None, None);
    tool.call(
        &mut rig::tool::ToolContext::new(),
        EditArgs {
            path: tmp.path().into(),
            block: Some(
                "<<<<<<< SEARCH\nStatus: draft\nOwner: bob\n=======\nStatus: final\nOwner: alice\n>>>>>>> REPLACE"
                    .into(),
            ),
            file_crc: None,
            edits: None,
        },
    )
    .await
    .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "\tHeader\nStatus: final\nOwner: alice\n");
}

// ── Hashedit (V2) tests ─────────────────────────────────────────────────

fn make_tagged_line(line_num: usize, content: &str) -> String {
    let tag = crc32_hex(content.as_bytes());
    format!("   {}|{} {}", line_num, tag, content)
}

#[tokio::test]
async fn test_hash_single_line_edit() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_single.txt");
    let original = "use std::io;\nuse std::fs;\n\nfn main() {\n    println!(\"hi\");\n}\n";
    std::fs::write(tmp.path(), original).unwrap();
    let file_crc = crc32_hex(original.as_bytes());

    let tool = edit::EditTool::new(None, None);
    let tagged = make_tagged_line(4, "fn main() {");
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: None,
                file_crc: Some(file_crc),
                edits: Some(vec![EditOp {
                    line: Some(tagged),
                    lines: None,
                    text: "fn run() {".into(),
                }]),
            },
        )
        .await
        .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert!(
        content.contains("fn run() {"),
        "expected 'fn run() {{', got: {content}"
    );
    assert!(!content.contains("fn main() {"));
    assert!(result.contains("Applied 1 edit(s)"));
}

#[tokio::test]
async fn test_hash_range_edit() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_range.txt");
    let original = "line1\nline2\nline3\nline4\nline5\n";
    std::fs::write(tmp.path(), original).unwrap();
    let file_crc = crc32_hex(original.as_bytes());

    let tool = edit::EditTool::new(None, None);
    let l2 = make_tagged_line(2, "line2");
    let l3 = make_tagged_line(3, "line3");
    let l4 = make_tagged_line(4, "line4");
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: None,
                file_crc: Some(file_crc),
                edits: Some(vec![EditOp {
                    line: None,
                    lines: Some(format!("{}\n{}\n{}", l2, l3, l4)),
                    text: "CHANGED_A\nCHANGED_B".into(),
                }]),
            },
        )
        .await
        .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "line1\nCHANGED_A\nCHANGED_B\nline5\n");
    assert!(result.contains("Applied 1 edit(s)"));
}

#[tokio::test]
async fn test_hash_delete_via_empty_text() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_delete.txt");
    let original = "keep me\nremove me\nkeep me too\n";
    std::fs::write(tmp.path(), original).unwrap();
    let file_crc = crc32_hex(original.as_bytes());

    let tool = edit::EditTool::new(None, None);
    let tagged = make_tagged_line(2, "remove me");
    tool.call(
        &mut rig::tool::ToolContext::new(),
        EditArgs {
            path: tmp.path().into(),
            block: None,
            file_crc: Some(file_crc),
            edits: Some(vec![EditOp {
                line: Some(tagged),
                lines: None,
                text: String::new(),
            }]),
        },
    )
    .await
    .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "keep me\n\nkeep me too\n");
}

#[tokio::test]
async fn test_hash_file_crc_mismatch() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_badcrc.txt");
    std::fs::write(tmp.path(), "hello world\n").unwrap();

    let tool = edit::EditTool::new(None, None);
    let tagged = make_tagged_line(1, "hello world");
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: None,
                file_crc: Some("deadbeef".into()),
                edits: Some(vec![EditOp {
                    line: Some(tagged),
                    lines: None,
                    text: "bye".into(),
                }]),
            },
        )
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("CRC mismatch"));
}

#[tokio::test]
async fn test_hash_tag_mismatch() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_badtag.txt");
    let original = "hello world\n";
    std::fs::write(tmp.path(), original).unwrap();
    let file_crc = crc32_hex(original.as_bytes());

    let tool = edit::EditTool::new(None, None);
    // Tag is for "different content" not for "hello world"
    let bad_tag = crc32_hex(b"different content");
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: None,
                file_crc: Some(file_crc),
                edits: Some(vec![EditOp {
                    line: Some(format!("   1|{} hello world", bad_tag)),
                    lines: None,
                    text: "bye".into(),
                }]),
            },
        )
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("Tag mismatch"));
}

#[tokio::test]
async fn test_hash_invalid_tag_format() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_badfmt.txt");
    let original = "hello world\n";
    std::fs::write(tmp.path(), original).unwrap();
    let file_crc = crc32_hex(original.as_bytes());

    let tool = edit::EditTool::new(None, None);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: None,
                file_crc: Some(file_crc),
                edits: Some(vec![EditOp {
                    line: Some("not a valid tagged line".into()),
                    lines: None,
                    text: "bye".into(),
                }]),
            },
        )
        .await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("invalid tagged line"));
}

#[tokio::test]
async fn test_hash_crlf_preserved() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_crlf.txt");
    let original = "line1\r\nline2\r\nline3\r\n";
    std::fs::write(tmp.path(), original).unwrap();
    // CRC must be computed on LF-normalized content, same as edit tool normalizes
    let normalized = original.replace("\r\n", "\n");
    let file_crc = crc32_hex(normalized.as_bytes());

    let tool = edit::EditTool::new(None, None);
    let tagged = make_tagged_line(2, "line2");
    tool.call(
        &mut rig::tool::ToolContext::new(),
        EditArgs {
            path: tmp.path().into(),
            block: None,
            file_crc: Some(file_crc),
            edits: Some(vec![EditOp {
                line: Some(tagged),
                lines: None,
                text: "modified".into(),
            }]),
        },
    )
    .await
    .unwrap();

    let raw = std::fs::read(tmp.path()).unwrap();
    assert!(
        raw.windows(2).any(|w| w == b"\r\n"),
        "CRLF should be preserved"
    );
}

#[tokio::test]
async fn test_hash_multi_edit_atomic() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_multi.txt");
    let original = "aaa\nbbb\nccc\nddd\n";
    std::fs::write(tmp.path(), original).unwrap();
    let file_crc = crc32_hex(original.as_bytes());

    let tool = edit::EditTool::new(None, None);
    let l1 = make_tagged_line(1, "aaa");
    let l4 = make_tagged_line(4, "ddd");
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: tmp.path().into(),
                block: None,
                file_crc: Some(file_crc),
                edits: Some(vec![
                    EditOp {
                        line: Some(l1),
                        lines: None,
                        text: "AAA".into(),
                    },
                    EditOp {
                        line: Some(l4),
                        lines: None,
                        text: "DDD".into(),
                    },
                ]),
            },
        )
        .await
        .unwrap();

    let content = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(content, "AAA\nbbb\nccc\nDDD\n");
    assert!(result.contains("Applied 2 edit(s)"));
}

// ── Regression tests: encoding, line endings, ranges, uniqueness ─────────

async fn sim_edit(path: &str, block: &str) -> Result<String, String> {
    edit::EditTool::new(None, None)
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: path.into(),
                block: Some(block.into()),
                file_crc: None,
                edits: None,
            },
        )
        .await
        .map_err(|e| e.to_string())
}

async fn hash_edit(path: &str, file_crc: String, ops: Vec<EditOp>) -> Result<String, String> {
    edit::EditTool::new(None, None)
        .call(
            &mut rig::tool::ToolContext::new(),
            EditArgs {
                path: path.into(),
                block: None,
                file_crc: Some(file_crc),
                edits: Some(ops),
            },
        )
        .await
        .map_err(|e| e.to_string())
}

fn sr(search: &str, replace: &str) -> String {
    format!("<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE\n")
}

fn op_line(line: String, text: &str) -> EditOp {
    EditOp {
        line: Some(line),
        lines: None,
        text: text.into(),
    }
}

fn op_lines(lines: String, text: &str) -> EditOp {
    EditOp {
        line: None,
        lines: Some(lines),
        text: text.into(),
    }
}

fn crc_of(raw: &str) -> String {
    crc32_hex(raw.replace("\r\n", "\n").as_bytes())
}

#[tokio::test]
async fn test_edit_refuses_non_utf8_file() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("non_utf8.txt");
    let original: &[u8] = b"hello\n\xff\xfe latin1 \xe9\nworld\n";
    std::fs::write(tmp.path(), original).unwrap();
    let err = sim_edit(tmp.path(), &sr("hello", "bye")).await.unwrap_err();
    assert!(err.contains("not valid UTF-8"), "{err}");
    assert_eq!(std::fs::read(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_preserves_mixed_line_endings() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("mixed_endings.txt");
    std::fs::write(tmp.path(), "a\r\nb\nc\r\nd\n").unwrap();
    sim_edit(tmp.path(), &sr("b", "B")).await.unwrap();
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"a\r\nB\nc\r\nd\n");
    // Lines inserted into a CRLF line take its ending; others are untouched.
    sim_edit(tmp.path(), &sr("c", "x\ny")).await.unwrap();
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"a\r\nB\nx\r\ny\r\nd\n");
    // Lines inserted into an LF line keep LF.
    sim_edit(tmp.path(), &sr("B", "p\nq")).await.unwrap();
    assert_eq!(
        std::fs::read(tmp.path()).unwrap(),
        b"a\r\np\nq\nx\r\ny\r\nd\n"
    );
}

#[tokio::test]
async fn test_sim_crlf_file_stays_crlf_and_lf_file_stays_lf() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("crlf_only.txt");
    std::fs::write(tmp.path(), "l1\r\nl2\r\nl3\r\n").unwrap();
    sim_edit(tmp.path(), &sr("l1\nl2", "n1\nn2\nn3"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(tmp.path()).unwrap(),
        b"n1\r\nn2\r\nn3\r\nl3\r\n"
    );
    let tmp2 = TempFile::new("lf_only.txt");
    std::fs::write(tmp2.path(), "l1\nl2\n").unwrap();
    sim_edit(tmp2.path(), &sr("l1", "x\r\ny")).await.unwrap();
    assert_eq!(std::fs::read(tmp2.path()).unwrap(), b"x\ny\nl2\n");
}

#[tokio::test]
async fn test_hash_preserves_mixed_line_endings() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_mixed.txt");
    let original = "a\r\nb\nc\r\nd\n";
    std::fs::write(tmp.path(), original).unwrap();
    hash_edit(
        tmp.path(),
        crc_of(original),
        vec![
            op_line(make_tagged_line(2, "b"), "B"),
            op_line(make_tagged_line(3, "c"), "x\ny"),
        ],
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"a\r\nB\nx\r\ny\r\nd\n");
}

#[tokio::test]
async fn test_hash_reversed_lines_range_is_rejected() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_reversed.txt");
    let original = "l1\nl2\nl3\nl4\nl5\n";
    std::fs::write(tmp.path(), original).unwrap();
    let lines = format!(
        "{}\n{}",
        make_tagged_line(5, "l5"),
        make_tagged_line(3, "l3")
    );
    let err = hash_edit(tmp.path(), crc_of(original), vec![op_lines(lines, "x")])
        .await
        .unwrap_err();
    assert!(err.contains("file order"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_hash_line_zero_is_rejected() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_line0.txt");
    let original = "l1\nl2\n";
    std::fs::write(tmp.path(), original).unwrap();
    let err = hash_edit(
        tmp.path(),
        crc_of(original),
        vec![op_line(make_tagged_line(0, "l1"), "x")],
    )
    .await
    .unwrap_err();
    assert!(err.contains("out of range"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_hash_overlapping_edits_are_rejected() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_overlap.txt");
    let original = "l1\nl2\nl3\nl4\n";
    std::fs::write(tmp.path(), original).unwrap();
    let range = format!(
        "{}\n{}",
        make_tagged_line(2, "l2"),
        make_tagged_line(3, "l3")
    );
    let err = hash_edit(
        tmp.path(),
        crc_of(original),
        vec![
            op_lines(range, "X"),
            op_line(make_tagged_line(3, "l3"), "Y"),
        ],
    )
    .await
    .unwrap_err();
    assert!(err.contains("overlap"), "{err}");
    // The same line edited twice is an overlap too.
    let err = hash_edit(
        tmp.path(),
        crc_of(original),
        vec![
            op_line(make_tagged_line(1, "l1"), "A"),
            op_line(make_tagged_line(1, "l1"), "B"),
        ],
    )
    .await
    .unwrap_err();
    assert!(err.contains("overlap"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_hash_edits_out_of_order_apply_correctly() {
    let _edit_guard = serialize_edit_system(EditSystem::Hashedit);
    let tmp = TempFile::new("hash_order.txt");
    let original = "l1\nl2\nl3\nl4\n";
    std::fs::write(tmp.path(), original).unwrap();
    hash_edit(
        tmp.path(),
        crc_of(original),
        vec![
            op_line(make_tagged_line(4, "l4"), "D\nD2"),
            op_line(make_tagged_line(1, "l1"), "A"),
            op_line(make_tagged_line(3, "l3"), ""),
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path()).unwrap(),
        "A\nl2\n\nD\nD2\n"
    );
}

#[tokio::test]
async fn test_sim_overlapping_blocks_are_rejected() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("sim_overlap.txt");
    let original = "aaa\nbbb\nccc\nddd\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = format!("{}{}", sr("bbb\nccc", "X"), sr("ccc\nddd", "Y"));
    let err = sim_edit(tmp.path(), &block).await.unwrap_err();
    assert!(err.contains("Block 1") && err.contains("Block 2"), "{err}");
    assert!(err.contains("overlap"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_ambiguous_normalized_match_is_rejected() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("sim_norm_dup.txt");
    let original = "start\n    x = 1  \nmiddle\n    x = 1\t\nend\n";
    std::fs::write(tmp.path(), original).unwrap();
    // No exact match (tab-indented), but two whitespace-normalised matches.
    let err = sim_edit(tmp.path(), &sr("\tx = 1", "x = 2"))
        .await
        .unwrap_err();
    assert!(err.contains("matched 2 times"), "{err}");
    assert!(err.contains("whitespace normalization"), "{err}");
    assert!(err.contains("Line 2") && err.contains("Line 4"), "{err}");
    assert!(err.contains("Add more surrounding context"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

const FUZZY_BLOCK_1: &str =
    "fn alpha() {\n    let value = compute(1);\n    println!(\"{}\", value);\n}\n";
const FUZZY_BLOCK_2: &str =
    "fn alpha() {\n    let value = compute(2);\n    println!(\"{}\", value);\n}\n";
const FUZZY_SEARCH: &str =
    "fn alpha() {\n    let value = compute(3);\n    println!(\"{}\", value);\n}";

#[tokio::test]
async fn test_sim_ambiguous_fuzzy_match_is_rejected() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("sim_fuzzy_dup.txt");
    let original = format!("{FUZZY_BLOCK_1}// separator line\n{FUZZY_BLOCK_2}");
    std::fs::write(tmp.path(), &original).unwrap();
    let err = sim_edit(tmp.path(), &sr(FUZZY_SEARCH, "fn alpha() {}"))
        .await
        .unwrap_err();
    assert!(err.contains("matched 2 times"), "{err}");
    assert!(err.contains("fuzzy"), "{err}");
    assert!(err.contains("Line 1") && err.contains("Line 6"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_unique_fuzzy_match_still_applies() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("sim_fuzzy_unique.txt");
    let original = format!("// header\n{FUZZY_BLOCK_1}// trailer\n");
    std::fs::write(tmp.path(), &original).unwrap();
    let result = sim_edit(tmp.path(), &sr(FUZZY_SEARCH, "fn alpha() {}"))
        .await
        .unwrap();
    assert!(result.contains("fuzzy match"), "{result}");
    assert_eq!(
        std::fs::read_to_string(tmp.path()).unwrap(),
        "// header\nfn alpha() {}\n// trailer\n"
    );
}

#[test]
fn test_fuzzy_cost_estimate() {
    // 3 lines of 10 chars, windows of 2 lines: each window is 21 chars
    // (two lines + joining newline), two windows, search of 5 chars.
    assert_eq!(edit::fuzzy_cost(5, &[10, 10, 10], 2), 5 * 21 * 2);
    assert_eq!(edit::fuzzy_cost(5, &[10], 2), 0);
    assert_eq!(edit::fuzzy_cost(5, &[1, 2, 3], 1), 5 * 6);
}

#[tokio::test]
async fn test_sim_fuzzy_skipped_above_budget() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("sim_fuzzy_budget.txt");
    // A long SEARCH block that would fuzzy-match (one char differs), in a
    // file big enough that the fuzzy search exceeds the work budget.
    let line = "let some_value = compute_something(argument_one, argument_two);";
    let search_lines: Vec<String> = (0..40).map(|i| format!("{line} // {i}")).collect();
    let mut file_lines: Vec<String> = (0..3000).map(|i| format!("{line} /* {i} */")).collect();
    file_lines.extend(search_lines.iter().cloned());
    let original = file_lines.join("\n") + "\n";
    std::fs::write(tmp.path(), &original).unwrap();
    let mut search = search_lines.join("\n");
    search.replace_range(0..3, "LET");
    let chars = search.chars().count();
    let cost = edit::fuzzy_cost(
        chars,
        &original.lines().map(|l| l.len()).collect::<Vec<_>>(),
        search_lines.len(),
    );
    assert!(cost > edit::FUZZY_MATCH_BUDGET, "test input too small");
    let err = sim_edit(tmp.path(), &sr(&search, "x")).await.unwrap_err();
    assert!(err.contains("search text not found"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

// ── Malformed SEARCH/REPLACE delimiters ────────────────────────────────

#[tokio::test]
async fn test_sim_malformed_opening_delimiter_middle_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("malformed_opener_middle.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "\
<<<<<<< SEARCH
alpha
=======
ALPHA
>>>>>>> REPLACE

<<<<<<< SEARCH>
beta
=======
BETA
>>>>>>> REPLACE

<<<<<<< SEARCH
gamma
=======
GAMMA
>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(err.contains("<<<<<<< SEARCH>"), "unexpected error: {err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_malformed_opening_delimiter_first_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("malformed_opener_first.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "\
<<<<<<< SEARCH>
alpha
=======
ALPHA
>>>>>>> REPLACE

<<<<<<< SEARCH
beta
=======
BETA
>>>>>>> REPLACE

<<<<<<< SEARCH
gamma
=======
GAMMA
>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(err.contains("<<<<<<< SEARCH>"), "unexpected error: {err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_malformed_opening_delimiter_last_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("malformed_opener_last.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "\
<<<<<<< SEARCH
alpha
=======
ALPHA
>>>>>>> REPLACE

<<<<<<< SEARCH
beta
=======
BETA
>>>>>>> REPLACE

<<<<<<< SEARCH>
gamma
=======
GAMMA
>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(err.contains("<<<<<<< SEARCH>"), "unexpected error: {err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_malformed_separator_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("malformed_separator.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "\
<<<<<<< SEARCH
alpha
=======
ALPHA
>>>>>>> REPLACE

<<<<<<< SEARCH
beta
======= EXTRA
BETA
>>>>>>> REPLACE

<<<<<<< SEARCH
gamma
=======
GAMMA
>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(err.contains("======= EXTRA"), "unexpected error: {err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_malformed_end_delimiter_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("malformed_end.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "\
<<<<<<< SEARCH
alpha
=======
ALPHA
>>>>>>> REPLACE

<<<<<<< SEARCH
beta
=======
BETA
>>>>>>> REPLACE EXTRA

<<<<<<< SEARCH
gamma
=======
GAMMA
>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(
        err.contains(">>>>>>> REPLACE EXTRA"),
        "unexpected error: {err}"
    );
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_nested_opening_delimiter_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("nested_opener.txt");
    let original = "alpha\nbeta\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "<<<<<<< SEARCH\nalpha\n<<<<<<< SEARCH\nbeta\n=======\nBETA\n>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(
        err.contains("nested SEARCH/REPLACE block detected"),
        "{err}"
    );
    assert!(err.contains("Line 3"), "{err}");
    assert!(err.starts_with("No changes were applied to"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_unclosed_block_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("unclosed_block.txt");
    let original = "alpha\nbeta\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = format!(
        "{}<<<<<<< SEARCH\nbeta\n=======\nBETA",
        sr("alpha", "ALPHA")
    );
    let err = sim_edit(tmp.path(), &block).await.unwrap_err();
    assert!(err.contains("Unclosed SEARCH/REPLACE block"), "{err}");
    assert!(err.starts_with("No changes were applied to"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_stray_delimiter_between_blocks_rejects_whole_call() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    for stray in ["=======", ">>>>>>> REPLACE"] {
        let tmp = TempFile::new(&format!(
            "stray_{}.txt",
            stray.trim_matches(|c: char| !c.is_ascii_alphabetic())
        ));
        let original = "alpha\nbeta\n";
        std::fs::write(tmp.path(), original).unwrap();
        let block = format!(
            "{}\n{stray}\n\n{}",
            sr("alpha", "ALPHA"),
            sr("beta", "BETA")
        );
        let err = sim_edit(tmp.path(), &block).await.unwrap_err();
        assert!(err.contains(stray), "unexpected error: {err}");
        assert!(err.contains("Line 7"), "unexpected error: {err}");
        assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
    }
}

#[tokio::test]
async fn test_sim_only_malformed_delimiter_errors_as_malformed_not_missing() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("only_malformed.txt");
    let original = "alpha\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = "<<<<<<< SEARCH>\nalpha\n=======\nALPHA\n>>>>>>> REPLACE";
    let err = sim_edit(tmp.path(), block).await.unwrap_err();
    assert!(err.contains("malformed SEARCH/REPLACE delimiter"), "{err}");
    assert!(!err.contains("No SEARCH/REPLACE blocks found"), "{err}");
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_sim_prepare_errors_say_no_changes_were_applied() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("no_changes_prefix.txt");
    let original = "alpha\nbeta\n";
    std::fs::write(tmp.path(), original).unwrap();
    let cases = [
        // malformed delimiter
        "<<<<<<< SEARCH>\nalpha\n=======\nALPHA\n>>>>>>> REPLACE",
        // search text not found
        "<<<<<<< SEARCH\nmissing\n=======\nALPHA\n>>>>>>> REPLACE",
        // nothing that looks like a block
        "just some text",
    ];
    for block in cases {
        let err = sim_edit(tmp.path(), block).await.unwrap_err();
        assert!(
            err.starts_with(&format!("No changes were applied to '{}': ", tmp.path())),
            "unexpected error: {err}"
        );
        assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
    }
}

#[tokio::test]
async fn test_sim_overlapping_blocks_say_no_changes_were_applied() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("overlap_no_changes_prefix.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = format!(
        "{}{}",
        sr("alpha\nbeta", "ALPHA\nBETA"),
        sr("beta\ngamma", "BETA\nGAMMA")
    );
    let err = sim_edit(tmp.path(), &block).await.unwrap_err();
    assert!(err.contains("overlap"), "{err}");
    assert!(
        err.starts_with(&format!("No changes were applied to '{}': ", tmp.path())),
        "unexpected error: {err}"
    );
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[test]
fn test_parse_blocks_returns_every_block() {
    let raw = format!(
        "{}{}{}",
        sr("alpha", "ALPHA"),
        sr("beta", "BETA"),
        sr("gamma", "GAMMA")
    );
    let blocks = edit::parse_blocks(&raw).unwrap();
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[1].search, "beta");
    assert_eq!(blocks[1].replace, "BETA");
}

#[test]
fn test_parse_blocks_rejects_malformed_block_among_valid() {
    let raw = format!(
        "{}<<<<<<< SEARCH>\nbeta\n=======\nBETA\n>>>>>>> REPLACE\n{}",
        sr("alpha", "ALPHA"),
        sr("gamma", "GAMMA")
    );
    let err = edit::parse_blocks(&raw).unwrap_err().to_string();
    assert!(err.contains("malformed SEARCH/REPLACE delimiter"), "{err}");
    assert!(err.contains("<<<<<<< SEARCH>"), "{err}");
}

#[tokio::test]
async fn test_sim_valid_three_block_call_is_atomic() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("valid_three_blocks.txt");
    std::fs::write(tmp.path(), "alpha\nbeta\ngamma\n").unwrap();
    let block = "\
<<<<<<< SEARCH
alpha
=======
ALPHA
>>>>>>> REPLACE

<<<<<<< SEARCH
beta
=======
BETA
>>>>>>> REPLACE

<<<<<<< SEARCH
gamma
=======
GAMMA
>>>>>>> REPLACE";
    let result = sim_edit(tmp.path(), block).await.unwrap();
    assert!(result.contains("Applied 3 edit(s)"), "{result}");
    assert_eq!(
        std::fs::read_to_string(tmp.path()).unwrap(),
        "ALPHA\nBETA\nGAMMA\n"
    );
}

// Documentation of the legacy similarity behavior that motivated edit_patch.
// The strict contract is covered in edit_patch_tests.rs; similarity stays
// intentionally unchanged as the default mode for backwards compatibility.
#[ignore = "legacy similarity fuzzy behavior; see edit_patch_tests"]
#[tokio::test]
async fn test_sim_fuzzy_rejects_changed_leading_indentation() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("fuzzy_changed_indent.txt");
    let original = "- texto inicial\n    continuación A\n    continuación B\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = sr(
        "- texto inicial\n  continuación A\n  continuación B",
        "- texto inicial\n  continuación A cambiada\n  continuación B",
    );
    let result = sim_edit(tmp.path(), &block).await;
    let after = std::fs::read_to_string(tmp.path()).unwrap();
    match result {
        Ok(msg) => panic!(
            "fuzzy edit with changed leading indentation should be rejected, got Ok({msg:?}); file after: {after:?}"
        ),
        Err(err) => {
            assert!(err.contains("indentation"), "unexpected error: {err}");
            assert!(err.contains("Block 1"), "unexpected error: {err}");
            assert_eq!(after, original);
        }
    }
}

#[ignore = "legacy similarity normalized behavior; see edit_patch_tests"]
#[tokio::test]
async fn test_sim_normalized_rejects_changed_leading_indentation() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("normalized_changed_indent.txt");
    let original = "line\n\tindented\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = sr("line\n    indented", "line\n    indented changed");
    let result = sim_edit(tmp.path(), &block).await;
    let after = std::fs::read_to_string(tmp.path()).unwrap();
    match result {
        Ok(msg) => panic!(
            "normalized edit with changed leading indentation should be rejected, got Ok({msg:?}); file after: {after:?}"
        ),
        Err(err) => {
            assert!(err.contains("indentation"), "unexpected error: {err}");
            assert!(err.contains("Block 1"), "unexpected error: {err}");
            assert_eq!(after, original);
        }
    }
}

// Legacy similarity error messages omit the atomic postcondition; edit_patch
// includes it explicitly. Kept as documentation, not an active assertion.
#[ignore = "legacy similarity error text; see edit_patch_tests"]
#[tokio::test]
async fn test_sim_malformed_second_block_reports_no_changes_applied() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("malformed_second_atomicity.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = [
        "<<<<<<< SEARCH",
        "alpha",
        "=======",
        "ALPHA",
        ">>>>>>> REPLACE",
        "",
        "<<<<<<< SEARCH>",
        "beta",
        "=======",
        "BETA",
        ">>>>>>> REPLACE",
    ]
    .join("\n");
    let err = sim_edit(tmp.path(), &block).await.unwrap_err();
    assert!(err.contains("Block 2"), "unexpected error: {err}");
    assert!(
        err.to_lowercase().contains("no changes were applied"),
        "unexpected error: {err}"
    );
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[ignore = "legacy similarity error text; see edit_patch_tests"]
#[tokio::test]
async fn test_sim_second_block_not_found_reports_no_changes_applied() {
    let _edit_guard = serialize_edit_system(EditSystem::Similarity);
    let tmp = TempFile::new("second_not_found_atomicity.txt");
    let original = "alpha\nbeta\ngamma\n";
    std::fs::write(tmp.path(), original).unwrap();
    let block = [
        "<<<<<<< SEARCH",
        "alpha",
        "=======",
        "ALPHA",
        ">>>>>>> REPLACE",
        "",
        "<<<<<<< SEARCH",
        "missing text",
        "=======",
        "MISSING",
        ">>>>>>> REPLACE",
    ]
    .join("\n");
    let err = sim_edit(tmp.path(), &block).await.unwrap_err();
    assert!(err.contains("Block 2"), "unexpected error: {err}");
    assert!(
        err.to_lowercase().contains("no changes were applied"),
        "unexpected error: {err}"
    );
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), original);
}

#[tokio::test]
async fn test_read_patch_outputs_line_numbers() {
    let _edit_guard = serialize_edit_system(EditSystem::Patch);
    let tmp = TempFile::new("read_numbered.txt");
    std::fs::write(tmp.path(), "alpha\nbeta\ngamma\ndelta\n").unwrap();
    let tool = crate::agent::tools::ReadTool::new(None, None, None, 2000);
    let result = tool
        .call(
            &mut rig::tool::ToolContext::new(),
            ReadArgs {
                path: tmp.path().into(),
                offset: Some(2),
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert!(result.contains("2: beta"), "{result}");
    assert!(result.contains("3: gamma"), "{result}");
    assert!(!result.contains("alpha"), "{result}");
    assert!(!result.contains("delta"), "{result}");
}
