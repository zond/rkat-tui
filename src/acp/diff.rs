//! A file tool's change as ACP `diff` content: pure functions over what
//! the call itself names, nothing read from disk here.
//!
//! - `edit_file`'s arguments are the change: `old_string` becomes
//!   `oldText`, `new_string` `newText` ([`of_edit`]), at the call's request
//!   and in its permission question.
//! - `write_file`'s question shows the file as the daemon's preview read
//!   it (`rkat/preview`, which reads only where the agent's file tools read
//!   without a question) against the new content ([`of_write`]).
//! - When either has run, the daemon's `rkat/file_diff` (the tool's own
//!   unified diff of the change it made) replaces that: one `diff` per hunk
//!   ([`of_unified`]), with the first hunk's line as the call's location.
//!
//! Paths are absolute (relative ones against the workspace); the texts
//! are cleaned of control and bidirectional characters with their
//! whitespace kept ([`crate::text::sanitize_file_text`]); a change over
//! [`MAX_DIFF_BYTES`] is not sent as a diff, and a text says so.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::schema::ToolCallContent;

/// Most bytes of a change's texts (both sides, every hunk) sent as diffs.
pub const MAX_DIFF_BYTES: usize = 128 * 1024;

/// The absolute path `path` names in `workspace` (`None` for an empty one
/// or one starting with `~`, which the agent's tools expand themselves).
#[must_use]
pub fn absolute(path: &str, workspace: &Path) -> Option<PathBuf> {
    if path.is_empty() || path.starts_with('~') {
        return None;
    }
    let path = PathBuf::from(path);
    Some(if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    })
}

fn too_large(bytes: usize) -> ToolCallContent {
    ToolCallContent::text(format!(
        "The change is {bytes} bytes, over the {MAX_DIFF_BYTES} bytes shown as a diff: open the file to see it."
    ))
}

fn diff(path: &Path, old: Option<&str>, new: &str) -> ToolCallContent {
    ToolCallContent::Diff {
        path: path.to_path_buf(),
        old_text: old.map(crate::text::sanitize_file_text),
        new_text: crate::text::sanitize_file_text(new),
    }
}

/// The diff `edit_file`'s `args` describe (`None`: not an edit with a
/// path and both strings).
#[must_use]
pub fn of_edit(args: &Value, workspace: &Path) -> Option<ToolCallContent> {
    let path = absolute(args.get("path")?.as_str()?, workspace)?;
    let old = args.get("old_string")?.as_str()?;
    let new = args.get("new_string")?.as_str()?;
    let bytes = old.len() + new.len();
    Some(if bytes > MAX_DIFF_BYTES {
        too_large(bytes)
    } else {
        diff(&path, Some(old), new)
    })
}

/// The path and new content `write_file`'s `args` name.
#[must_use]
pub fn write_target<'a>(args: &'a Value, workspace: &Path) -> Option<(PathBuf, &'a str)> {
    let path = absolute(args.get("path")?.as_str()?, workspace)?;
    Some((path, args.get("content")?.as_str()?))
}

/// What the file holds before a write, as the daemon's preview read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before {
    /// Its whole text.
    Text(String),
    /// There is no such file: the write creates it.
    Missing,
    /// It could not be shown (not text, too large, not readable without
    /// a question): why.
    Unknown(String),
}

/// The diff of writing `new` to `path` over what it held `before`.
#[must_use]
pub fn of_write(path: &Path, before: &Before, new: &str) -> ToolCallContent {
    match before {
        Before::Text(old) if old.len() + new.len() > MAX_DIFF_BYTES => {
            too_large(old.len() + new.len())
        }
        Before::Text(old) => diff(path, Some(old), new),
        Before::Missing if new.len() > MAX_DIFF_BYTES => too_large(new.len()),
        Before::Missing => diff(path, None, new),
        Before::Unknown(why) => ToolCallContent::text(format!(
            "The file's current content is not shown as a diff ({}).",
            crate::text::one_line(why)
        )),
    }
}

/// The daemon's preview of a file as what it held before a write.
#[must_use]
pub fn before(preview: crate::daemon::protocol::FilePreview) -> Before {
    use crate::daemon::protocol::FilePreview;
    match preview {
        FilePreview::Text {
            text,
            truncated: false,
            ..
        } => Before::Text(text),
        FilePreview::Text { .. } | FilePreview::TooLarge { .. } => {
            Before::Unknown("it is too large to preview".to_string())
        }
        FilePreview::NotFound { .. } => Before::Missing,
        FilePreview::Image { .. } | FilePreview::Binary { .. } => {
            Before::Unknown("it is not text".to_string())
        }
        FilePreview::Directory { .. } => Before::Unknown("it is a directory".to_string()),
        FilePreview::NotPermitted { why, .. } | FilePreview::Unreadable { why, .. } => {
            Before::Unknown(why)
        }
    }
}

/// A unified diff's hunks as diffs of `path`, and the line (in the new
/// file) its first hunk starts at. Hunks past [`MAX_DIFF_BYTES`] are left
/// out, and a text says how many.
#[must_use]
pub fn of_unified(path: &Path, unified: &str) -> (Vec<ToolCallContent>, Option<u32>) {
    struct Hunk {
        start: u32,
        old: Vec<String>,
        new: Vec<String>,
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    for line in unified.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            // `-a,b +c,d @@`: the new side starts at `c`.
            let start = header
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|range| range.split(',').next())
                .and_then(|start| start.parse().ok())
                .unwrap_or(1);
            hunks.push(Hunk {
                start,
                old: Vec::new(),
                new: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = hunks.last_mut() else {
            // The `---`/`+++` headers.
            continue;
        };
        if let Some(rest) = line.strip_prefix(' ') {
            hunk.old.push(rest.to_string());
            hunk.new.push(rest.to_string());
        } else if line.is_empty() {
            // An empty context line some writers leave without its space
            // (ours writes ` `).
            hunk.old.push(String::new());
            hunk.new.push(String::new());
        } else if let Some(rest) = line.strip_prefix('-') {
            hunk.old.push(rest.to_string());
        } else if let Some(rest) = line.strip_prefix('+') {
            hunk.new.push(rest.to_string());
        }
    }
    let first = hunks.first().map(|hunk| hunk.start.max(1));
    let mut out = Vec::new();
    let mut bytes = 0;
    let total = hunks.len();
    for (n, hunk) in hunks.into_iter().enumerate() {
        let old = hunk.old.join("\n");
        let new = hunk.new.join("\n");
        bytes += old.len() + new.len();
        if bytes > MAX_DIFF_BYTES {
            out.push(ToolCallContent::text(format!(
                "{} more of the change's {total} hunks are not shown (over {MAX_DIFF_BYTES} bytes): open the file to see them.",
                total - n
            )));
            break;
        }
        out.push(diff(path, Some(&old), &new));
    }
    (out, first)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wire(content: &ToolCallContent) -> Value {
        serde_json::to_value(content).unwrap()
    }

    /// An edit's strings are its diff, its path absolute; a bidi control
    /// in them is replaced, a tab kept.
    #[test]
    fn an_edit_is_its_old_and_new_string() {
        let ws = Path::new("/ws");
        let edit = of_edit(
            &json!({"path": "src/a.rs", "old_string": "fn a()\t{}", "new_string": "fn b() {}\u{202e}"}),
            ws,
        )
        .unwrap();
        assert_eq!(
            wire(&edit),
            json!({"type": "diff", "path": "/ws/src/a.rs", "oldText": "fn a()\t{}", "newText": "fn b() {}\u{fffd}"})
        );
        assert!(
            of_edit(
                &json!({"path": "~/x", "old_string": "a", "new_string": "b"}),
                ws
            )
            .is_none()
        );
        assert!(of_edit(&json!({"path": "a"}), ws).is_none());
        let big = "x".repeat(MAX_DIFF_BYTES);
        let cut = of_edit(
            &json!({"path": "a", "old_string": big, "new_string": "y"}),
            ws,
        )
        .unwrap();
        assert!(
            wire(&cut)["content"]["text"]
                .as_str()
                .unwrap()
                .contains("over the")
        );
    }

    /// A write over a file is the file against the new content; over no
    /// file, a new file (no `oldText`); over what could not be shown, a
    /// text saying why.
    #[test]
    fn a_write_is_the_file_against_its_new_content() {
        let path = Path::new("/ws/a.txt");
        assert_eq!(
            wire(&of_write(path, &Before::Text("old\n".into()), "new\n")),
            json!({"type": "diff", "path": "/ws/a.txt", "oldText": "old\n", "newText": "new\n"})
        );
        assert_eq!(
            wire(&of_write(path, &Before::Missing, "new\n")),
            json!({"type": "diff", "path": "/ws/a.txt", "newText": "new\n"})
        );
        let unknown = wire(&of_write(
            path,
            &Before::Unknown("it is not text".into()),
            "x",
        ));
        assert_eq!(unknown["type"], "content");
        let preview = crate::daemon::protocol::FilePreview::NotFound {
            path: "a.txt".into(),
        };
        assert_eq!(before(preview), Before::Missing);
    }

    /// A unified diff becomes one diff per hunk, the first hunk's new line
    /// the location's.
    #[test]
    fn a_unified_diff_is_one_diff_per_hunk() {
        let tool = crate::tools::FileDiff::new(
            "t".into(),
            PathBuf::from("a.txt"),
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n",
            "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nK\nl\n",
        );
        let (diffs, line) = of_unified(Path::new("/ws/a.txt"), &tool.unified);
        assert_eq!(diffs.len(), 2, "{diffs:?}");
        assert_eq!(line, Some(1));
        let first = wire(&diffs[0]);
        assert_eq!(first["path"], "/ws/a.txt");
        assert!(
            first["oldText"].as_str().unwrap().contains("b\nc"),
            "{first}"
        );
        assert!(
            first["newText"].as_str().unwrap().contains("B\nc"),
            "{first}"
        );
        // An empty context line: ours writes it as ` `; a writer that
        // strips it to nothing reads the same.
        let blank =
            crate::tools::FileDiff::new("t".into(), PathBuf::from("b"), "a\n\nc\n", "a\n\nC\n");
        assert!(blank.unified.contains("\n \n"), "{}", blank.unified);
        let stripped = blank.unified.replace("\n \n", "\n\n");
        for unified in [&blank.unified, &stripped] {
            let (diffs, _) = of_unified(Path::new("/ws/b"), unified);
            assert_eq!(wire(&diffs[0])["oldText"], "a\n\nc", "{unified}");
            assert_eq!(wire(&diffs[0])["newText"], "a\n\nC", "{unified}");
        }
        let created = crate::tools::FileDiff::new("t".into(), PathBuf::from("n"), "", "x\ny\n");
        let (diffs, line) = of_unified(Path::new("/ws/n"), &created.unified);
        assert_eq!(wire(&diffs[0])["newText"], "x\ny");
        assert_eq!(line, Some(1));
    }
}
