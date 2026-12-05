//! A `session/prompt`'s content as the text the agent gets: what a TUI
//! message with `@` mentions would carry.
//!
//! - `text` blocks are the typed words, joined as they come.
//! - A `resource_link` to a file or directory of the workspace becomes an
//!   `@path` mention in the typed words, so its content is attached after
//!   them from disk ([`crate::mentions::expand_mentions`]); one outside the
//!   workspace, on another host, or not a `file:` URI stays a plain path or
//!   URI in the text, unread. A `?query` or `#fragment` (an editor's `#L10`)
//!   is dropped: a mention names a whole file.
//! - An embedded text `resource` (the editor's buffer, unsaved changes
//!   included) is named in the typed words and its text attached as the
//!   editor holds it ([`crate::mentions::editor_block`]), from what the
//!   mentions left of the one attachment budget
//!   ([`crate::mentions::MAX_TOTAL_BYTES`]).
//! - Images, audio and binary resources are refused: the agent's send
//!   path takes text, so `initialize` does not offer them. So is a `file:`
//!   URI that decodes to a NUL byte.
//!
//! [`typed_of`] keeps the typed words and the editor's texts apart (a
//! slash command is read from the words alone); [`with_attachments`]
//! attaches them after the text sent, and reads files: the session runs
//! both off the async workers (`spawn_blocking`).

use std::path::{Path, PathBuf};

use super::schema::{ContentBlock, EmbeddedResource};
use crate::paths::ProjectRoot;

/// The largest prompt sent, attachments included.
pub const MAX_PROMPT_BYTES: usize = 1024 * 1024;

/// Why a prompt is not sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error(
        "this agent takes text, resource links and embedded text resources; {0} content is not supported (promptCapabilities says so)"
    )]
    Unsupported(&'static str),
    #[error("the prompt is empty")]
    Empty,
    #[error(
        "the prompt is {bytes} bytes with its attachments, over the limit of {MAX_PROMPT_BYTES}; send less, or link the files instead"
    )]
    TooLarge { bytes: usize },
    #[error("the file URI {0} decodes to a NUL byte, which no path holds")]
    NulInPath(String),
}

/// What a URI names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uri {
    /// A path on this machine (`file:///…` or `file://localhost/…`).
    Local(PathBuf),
    /// Anything else (another scheme, another host): plain text.
    Other,
    /// A `file:` URI whose path decodes to a NUL byte.
    Nul,
}

/// What `uri` names: a `file:` URI's path, its `?query` and `#fragment`
/// dropped and percent-decoded.
#[must_use]
pub fn file_uri(uri: &str) -> Uri {
    let Some(rest) = uri.strip_prefix("file://") else {
        return Uri::Other;
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    // `file:///abs` (no host) or `file://localhost/abs`; any other host is
    // not this machine.
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return Uri::Other;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes.get(i).copied().unwrap_or_default();
        if byte == b'%'
            && let Some(hex) = rest.get(i + 1..i + 3)
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            out.push(value);
            i += 3;
            continue;
        }
        out.push(byte);
        i += 1;
    }
    if out.contains(&0) {
        return Uri::Nul;
    }
    match String::from_utf8(out) {
        Ok(path) => Uri::Local(PathBuf::from(path)),
        Err(_) => Uri::Other,
    }
}

/// `abs` relative to the workspace `root`, when it lies inside it.
fn relative(root: &ProjectRoot, abs: &Path) -> Option<String> {
    let resolved = root.resolve(abs.to_str()?).ok()?;
    let relative = resolved.relative?.to_str()?.to_string();
    (!relative.is_empty()).then_some(relative)
}

/// Append `word` to `typed` as a word of its own.
fn push_word(typed: &mut String, word: &str) {
    if typed.chars().last().is_some_and(|c| !c.is_whitespace()) {
        typed.push(' ');
    }
    typed.push_str(word);
    typed.push(' ');
}

/// A prompt's typed words (links as `@` mentions or paths) and the
/// editor's embedded texts, before anything is attached: a slash command
/// is read from the words alone ([`super::commands::classify`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Typed {
    pub words: String,
    /// The editor's texts by their label, attached after the mentions.
    embedded: Vec<(String, String)>,
}

/// The text the agent gets for `blocks`, with the workspace `root`.
///
/// # Errors
///
/// [`Refused`] for content the send path does not take, an empty prompt,
/// or one over [`MAX_PROMPT_BYTES`].
#[cfg(any(test, feature = "test-support"))]
pub fn text_of(blocks: &[ContentBlock], root: &ProjectRoot) -> Result<String, Refused> {
    let typed = typed_of(blocks, root)?;
    with_attachments(&typed.words, &typed, root)
}

/// The typed words and embedded texts of `blocks`.
///
/// # Errors
///
/// [`Refused`] for content the send path does not take, or an empty
/// prompt.
pub fn typed_of(blocks: &[ContentBlock], root: &ProjectRoot) -> Result<Typed, Refused> {
    let mut typed = String::new();
    // The editor's texts, attached after the mentions.
    let mut embedded: Vec<(String, String)> = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } => typed.push_str(text),
            ContentBlock::ResourceLink { uri, .. } => match file_uri(uri) {
                Uri::Nul => return Err(Refused::NulInPath(uri.clone())),
                Uri::Local(abs) => match relative(root, &abs) {
                    // A mention is one word: a path with a space in it
                    // stays a plain path (the agent can read it itself).
                    Some(rel) if rel.contains(char::is_whitespace) => push_word(&mut typed, &rel),
                    Some(rel) => push_word(&mut typed, &format!("@{rel}")),
                    None => push_word(&mut typed, &abs.display().to_string()),
                },
                Uri::Other => push_word(&mut typed, uri),
            },
            ContentBlock::Resource { resource } => match resource {
                EmbeddedResource::Text { uri, text, .. } => {
                    let label = match file_uri(uri) {
                        Uri::Nul => return Err(Refused::NulInPath(uri.clone())),
                        Uri::Local(abs) => {
                            relative(root, &abs).unwrap_or_else(|| abs.display().to_string())
                        }
                        Uri::Other => uri.clone(),
                    };
                    push_word(&mut typed, &label);
                    embedded.push((label, text.clone()));
                }
                EmbeddedResource::Blob { .. } => {
                    return Err(Refused::Unsupported("binary resource"));
                }
            },
            ContentBlock::Image { .. } => return Err(Refused::Unsupported("image")),
            ContentBlock::Audio { .. } => return Err(Refused::Unsupported("audio")),
            ContentBlock::Unknown => return Err(Refused::Unsupported("this kind of")),
        }
    }
    let typed = typed.trim_end().to_string();
    if typed.trim().is_empty() && embedded.is_empty() {
        return Err(Refused::Empty);
    }
    Ok(Typed {
        words: typed,
        embedded,
    })
}

/// The text the agent gets: `words` (the typed words, or the message a
/// skill call makes of them) with the files its `@` mentions name and the
/// editor's texts of `typed` attached after it, as the TUI attaches them
/// after a message it sends.
///
/// # Errors
///
/// [`Refused::TooLarge`] past [`MAX_PROMPT_BYTES`].
pub fn with_attachments(words: &str, typed: &Typed, root: &ProjectRoot) -> Result<String, Refused> {
    let mut text = if words.contains('@') {
        crate::mentions::expand_mentions(words, root).text
    } else {
        words.to_string()
    };
    // One budget for every attachment: what the mentions took is gone.
    let mut budget =
        crate::mentions::MAX_TOTAL_BYTES.saturating_sub(text.len().saturating_sub(words.len()));
    for (label, content) in &typed.embedded {
        text.push_str("\n\n");
        text.push_str(&crate::mentions::editor_block(label, content, &mut budget));
    }
    if text.len() > MAX_PROMPT_BYTES {
        return Err(Refused::TooLarge { bytes: text.len() });
    }
    Ok(text)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    fn text(t: &str) -> ContentBlock {
        ContentBlock::text(t)
    }

    fn link(uri: &str) -> ContentBlock {
        ContentBlock::ResourceLink {
            uri: uri.to_string(),
            name: "name".to_string(),
            mime_type: None,
        }
    }

    fn embedded(uri: &str, text: &str) -> ContentBlock {
        ContentBlock::Resource {
            resource: EmbeddedResource::Text {
                uri: uri.to_string(),
                text: text.to_string(),
                mime_type: None,
            },
        }
    }

    fn workspace() -> (tempfile::TempDir, ProjectRoot) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.path().join("my file.txt"), "spaced\n").unwrap();
        let root = ProjectRoot::new(dir.path()).unwrap();
        (dir, root)
    }

    #[test]
    fn file_uris_are_paths() {
        assert_eq!(
            file_uri("file:///a/b%20c.rs"),
            Uri::Local(PathBuf::from("/a/b c.rs"))
        );
        assert_eq!(
            file_uri("file://localhost/x"),
            Uri::Local(PathBuf::from("/x"))
        );
        assert_eq!(file_uri("https://example.org/x"), Uri::Other);
    }

    /// `?query` and `#fragment` (an editor's line, `#L10`) are dropped
    /// before decoding: the mention names the file.
    #[test]
    fn file_uri_fragment_is_stripped() {
        assert_eq!(
            file_uri("file:///a/b.rs#L10"),
            Uri::Local(PathBuf::from("/a/b.rs"))
        );
        assert_eq!(
            file_uri("file:///a/b.rs?x=1#L2-L4"),
            Uri::Local(PathBuf::from("/a/b.rs"))
        );
        // An encoded `#` is part of the name.
        assert_eq!(
            file_uri("file:///a/b%23c.rs"),
            Uri::Local(PathBuf::from("/a/b#c.rs"))
        );
        let (_dir, root) = workspace();
        let uri = format!("file://{}/src/main.rs#L1", root.as_path().display());
        let sent = text_of(&[link(&uri)], &root).unwrap();
        assert!(sent.starts_with("@src/main.rs"), "{sent}");
    }

    /// A NUL byte decoded from a `file:` URI is refused, never handed on.
    #[test]
    fn a_file_uri_decoding_to_nul_is_refused() {
        assert_eq!(file_uri("file:///a/b%00.rs"), Uri::Nul);
        let (_dir, root) = workspace();
        assert!(matches!(
            text_of(&[link("file:///a/b%00.rs")], &root),
            Err(Refused::NulInPath(_))
        ));
        assert!(matches!(
            text_of(&[embedded("file:///x%00", "t")], &root),
            Err(Refused::NulInPath(_))
        ));
    }

    /// A `file:` URI of another host is not this machine's: plain text.
    #[test]
    fn a_file_uri_of_another_host_stays_plain_text() {
        assert_eq!(file_uri("file://host/x"), Uri::Other);
        let (_dir, root) = workspace();
        let sent = text_of(&[link("file://build-box/src/main.rs")], &root).unwrap();
        assert_eq!(sent, "file://build-box/src/main.rs");
    }

    /// A link into the workspace is an `@` mention whose file is attached
    /// from disk after the typed words; one outside it stays a path.
    #[test]
    fn links_become_mentions_inside_the_workspace() {
        let (dir, root) = workspace();
        let uri = format!("file://{}/src/main.rs", root.as_path().display());
        let sent = text_of(&[text("look at"), link(&uri), text("please")], &root).unwrap();
        let (typed, blocks) = crate::mentions::split_attachments(&sent);
        assert_eq!(typed, "look at @src/main.rs please");
        assert!(
            blocks
                .unwrap()
                .starts_with("<file path=\"src/main.rs\">\nfn main() {}"),
            "{sent}"
        );
        let spaced = format!("file://{}/my%20file.txt", root.as_path().display());
        let sent = text_of(&[link(&spaced)], &root).unwrap();
        assert_eq!(sent, "my file.txt", "one word or none");
        let outside = text_of(&[text("see"), link("file:///etc/hostname")], &root).unwrap();
        assert_eq!(outside, "see /etc/hostname");
        let web = text_of(&[link("https://example.org/a")], &root).unwrap();
        assert_eq!(web, "https://example.org/a");
        drop(dir);
    }

    /// An embedded text resource is attached as the editor's text, not
    /// read from disk.
    #[test]
    fn an_embedded_resource_is_the_editors_text() {
        let (_dir, root) = workspace();
        let uri = format!("file://{}/src/main.rs", root.as_path().display());
        let sent = text_of(
            &[text("fix"), embedded(&uri, "fn main() { unsaved(); }")],
            &root,
        )
        .unwrap();
        let (typed, blocks) = crate::mentions::split_attachments(&sent);
        assert_eq!(typed, "fix src/main.rs");
        let blocks = blocks.unwrap();
        assert!(blocks.contains("unsaved();"), "{blocks}");
        assert!(blocks.contains("unsaved changes included"), "{blocks}");
        assert_eq!(
            crate::mentions::attached_paths(blocks, 5),
            vec!["src/main.rs".to_string()]
        );
    }

    /// Mentions and embedded texts share the one attachment budget: what
    /// the mentions attached is not given to the editor's texts again.
    #[test]
    fn mentions_and_embedded_texts_share_one_budget() {
        let (dir, root) = workspace();
        let file = "a".repeat(crate::mentions::MAX_FILE_BYTES);
        for n in 0..4 {
            std::fs::write(dir.path().join(format!("f{n}.txt")), &file).unwrap();
        }
        let mut blocks = Vec::new();
        for n in 0..4 {
            blocks.push(link(&format!(
                "file://{}/f{n}.txt",
                root.as_path().display()
            )));
        }
        blocks.push(embedded("untitled:1", &"b".repeat(1000)));
        let sent = text_of(&blocks, &root).unwrap();
        assert!(
            sent.len() <= crate::mentions::MAX_TOTAL_BYTES + 4096,
            "{}",
            sent.len()
        );
        assert!(
            sent.contains("attachment budget is used up"),
            "the editor's text is not attached past the budget"
        );
    }

    #[test]
    fn what_cannot_be_sent_is_refused() {
        let (_dir, root) = workspace();
        let image = ContentBlock::Image {
            data: "AAAA".to_string(),
            mime_type: "image/png".to_string(),
        };
        assert_eq!(
            text_of(&[text("x"), image], &root),
            Err(Refused::Unsupported("image"))
        );
        assert_eq!(text_of(&[text("  ")], &root), Err(Refused::Empty));
        assert_eq!(text_of(&[], &root), Err(Refused::Empty));
        let huge = "x".repeat(MAX_PROMPT_BYTES + 1);
        assert_eq!(
            text_of(&[text(&huge)], &root),
            Err(Refused::TooLarge {
                bytes: MAX_PROMPT_BYTES + 1
            })
        );
    }
}
