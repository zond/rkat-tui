//! File previews for the user's side pane: `rkat/preview` reads one file
//! for an attached client ([`read`]), and the agents' `show_file` asks
//! their clients to open one ([`ShowFiles`]).
//!
//! Both read only where the agent's own file tools read without a
//! question: [`crate::approval::ApprovalEngine::read_without_asking`],
//! the gate's own read target (the workspace, the session's scratch
//! directory, the user's skill directories and the directories the user
//! granted; never a secret root such as the realm or an endpoint
//! directory, and never what a deny rule of the user's names). The client
//! may be attached over a forwarded port, so a user's preview is held to
//! the same roots: it reads nothing the agent could not.

use std::io::Read as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;

use super::agents::Agents;
use super::protocol::{self, FilePreview, PreviewedFile, ShowFileNote};

/// The most text a preview carries; a longer file is cut there and its
/// preview says so.
pub const PREVIEW_TEXT_BYTES: u64 = 512 * 1024;

/// A file larger than this is not read at all (a dump or a disk image,
/// whose first half megabyte says little).
pub const PREVIEW_MAX_FILE: u64 = 256 * 1024 * 1024;

/// How long `show_file` waits for the agent's clients to say what they
/// did with it.
pub const SHOW_FILE_WAIT: Duration = Duration::from_secs(3);

/// The file at the canonical path `abs`, shown as `display`, as a preview
/// (blocking: a read of up to [`PREVIEW_TEXT_BYTES`]). Text is decoded
/// lossily; a file with a NUL byte in its first 8 KiB, or mostly not
/// UTF-8, is binary, an image by its first bytes.
#[must_use]
pub fn read(abs: &Path, display: String) -> FilePreview {
    let words = abs.display().to_string();
    let meta = match std::fs::metadata(abs) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return FilePreview::NotFound { path: display };
        }
        Err(err) => {
            return FilePreview::Unreadable {
                path: display,
                why: err.to_string(),
            };
        }
    };
    let file = PreviewedFile {
        path: abs.to_path_buf(),
        display,
        len: meta.len(),
        modified_ms: meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|since| u64::try_from(since.as_millis()).ok()),
    };
    if meta.is_dir() {
        return FilePreview::Directory { file };
    }
    if !meta.is_file() {
        return FilePreview::Unreadable {
            path: file.display,
            why: "not a regular file (a device, a pipe or a socket)".to_string(),
        };
    }
    if meta.len() > PREVIEW_MAX_FILE {
        return FilePreview::TooLarge { file };
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(abs)
        .and_then(|handle| handle.take(PREVIEW_TEXT_BYTES).read_to_end(&mut bytes));
    if let Err(err) = read {
        tracing::debug!(path = %words, error = %err, "a preview could not be read");
        return FilePreview::Unreadable {
            path: file.display,
            why: err.to_string(),
        };
    }
    if is_image(&bytes) {
        return FilePreview::Image { file };
    }
    if !is_text(&bytes) {
        return FilePreview::Binary { file };
    }
    let truncated = file.len > PREVIEW_TEXT_BYTES;
    FilePreview::Text {
        text: String::from_utf8_lossy(&bytes).into_owned(),
        truncated,
        file,
    }
}

/// Whether `head` starts as an image file does (PNG, JPEG, GIF, WebP,
/// BMP, ICO, TIFF).
fn is_image(head: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"\x89PNG\r\n\x1a\n",
        b"\xFF\xD8\xFF",
        b"GIF87a",
        b"GIF89a",
        b"BM",
        b"\0\0\x01\0",
        b"II*\0",
        b"MM\0*",
    ];
    MAGIC.iter().any(|magic| head.starts_with(magic))
        || (head.len() >= 12 && head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
}

/// Whether `bytes` read as text: no NUL byte in the first 8 KiB, and at
/// most one byte in a hundred (and never more than 8 in a short file)
/// outside valid UTF-8 (a cut character at the end is valid).
fn is_text(bytes: &[u8]) -> bool {
    let sniff = bytes
        .get(..crate::tools::BINARY_SNIFF_BYTES)
        .unwrap_or(bytes);
    if sniff.contains(&0) {
        return false;
    }
    let invalid: usize = bytes.utf8_chunks().map(|chunk| chunk.invalid().len()).sum();
    invalid <= (bytes.len() / 100).max(8)
}

/// Whether `show_file` is offered (`agent.show_file`): read at every
/// agent's tool composition, set by the setting's hook.
#[derive(Debug, Clone)]
pub struct ShowFileSwitch(Arc<AtomicBool>);

impl ShowFileSwitch {
    /// `agent.show_file` at `on`.
    #[must_use]
    pub fn new(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }

    /// Turn it on or off for the builds from now on.
    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::Relaxed);
    }

    /// Whether a build from now on is offered the tool.
    #[must_use]
    pub fn offered(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// The agents' `show_file`: checks the path as `rkat/preview` does,
/// pushes [`protocol::SHOW_FILE`] to the clients and waits (at most
/// [`SHOW_FILE_WAIT`]) for the agent's clients to say whether they showed
/// it ([`protocol::method::ShowFileAck`]).
#[derive(Debug, Default)]
pub struct ShowFiles {
    agents: crate::late::Late<Weak<Agents>>,
    next: AtomicU64,
    /// The pushes waiting for their clients' answers, by id.
    waiting: parking_lot::Mutex<std::collections::HashMap<u64, Answers>>,
}

/// Where the clients' answers to one push go.
type Answers = tokio::sync::mpsc::UnboundedSender<bool>;

/// What [`ShowFiles`] reports unbound ([`crate::late`]).
const AGENTS: &str = "show_file's agents";

/// What the tool tells the agent, and whether that is an error.
type Told = (String, bool);

impl ShowFiles {
    /// Bind the live agents (the daemon's start, once they exist).
    pub fn bind(&self, agents: &Arc<Agents>) {
        if !self.agents.set(Arc::downgrade(agents)) {
            tracing::warn!("show_file already knows the agents");
        }
    }

    /// Whether the agents are bound (the start-up check).
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_bound(&self) -> bool {
        self.agents.is_bound()
    }

    /// A client answered the push `id`: it showed the file (`shown`) or
    /// told the user its path. An answer nobody waits for (late, or for
    /// another daemon's push) is dropped.
    pub fn ack(&self, id: u64, shown: bool) {
        if let Some(waiting) = self.waiting.lock().get(&id) {
            let _ = waiting.send(shown);
        }
    }

    async fn show(&self, agent: &str, path: &str, line: Option<u32>) -> Told {
        let Some(agents) = self.agents.get(AGENTS).and_then(Weak::upgrade) else {
            return (
                "the daemon is stopping: nothing was shown".to_string(),
                true,
            );
        };
        let core = agents.core();
        let Some(session) = core.conversations.current(agent) else {
            return (
                "you have no conversation now: nothing was shown".to_string(),
                true,
            );
        };
        let resolved = match core.engine.read_without_asking(&session, path) {
            Ok(resolved) => resolved,
            Err(why) => return (format!("{why}: nothing was shown"), true),
        };
        let display = core.engine.display_path(&resolved);
        let abs = resolved.clone();
        let kind =
            tokio::task::spawn_blocking(move || std::fs::metadata(&abs).map(|meta| meta.is_dir()))
                .await
                .unwrap_or_else(|err| Err(std::io::Error::other(err.to_string())));
        match kind {
            Ok(false) => {}
            Ok(true) => {
                return (
                    format!("`{display}` is a directory: show_file shows one file"),
                    true,
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return (
                    format!("`{display}` does not exist: nothing was shown"),
                    true,
                );
            }
            Err(err) => {
                return (
                    format!("`{display}` cannot be read ({err}): nothing was shown"),
                    true,
                );
            }
        }
        let clients = agents.clients_of(agent);
        if clients == 0 {
            return (
                format!(
                    "no client is attached: nothing was shown (name `{display}` in your answer instead)"
                ),
                false,
            );
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        self.waiting.lock().insert(id, tx);
        core.decisions.broadcast(
            protocol::SHOW_FILE,
            &ShowFileNote {
                agent: agent.to_string(),
                id,
                path: resolved,
                display: display.clone(),
                line,
            },
        );
        let at = line.map_or_else(String::new, |line| format!(" at line {line}"));
        let mut told = 0;
        let answered = tokio::time::timeout(SHOW_FILE_WAIT, async {
            while let Some(shown) = rx.recv().await {
                if shown {
                    return true;
                }
                told += 1;
                if told >= clients {
                    return false;
                }
            }
            false
        })
        .await;
        self.waiting.lock().remove(&id);
        match answered {
            Ok(true) => (
                format!("shown in the user's side pane: `{display}`{at}"),
                false,
            ),
            Ok(false) => (
                format!(
                    "the user's side pane is closed or too narrow: they were told the path `{display}` and that /open shows it"
                ),
                false,
            ),
            Err(_) if told > 0 => (
                format!(
                    "the user's side pane is closed or too narrow: they were told the path `{display}` and that /open shows it"
                ),
                false,
            ),
            Err(_) => (
                format!(
                    "the user's client did not answer within {} s: `{display}` may not have been shown",
                    SHOW_FILE_WAIT.as_secs()
                ),
                false,
            ),
        }
    }
}

#[async_trait]
impl crate::tools::ShowFileHost for ShowFiles {
    async fn show_file(&self, agent: &str, path: &str, line: Option<u32>) -> (String, bool) {
        self.show(agent, path, line).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn preview(dir: &Path, name: &str, bytes: &[u8]) -> FilePreview {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        read(&path, name.to_string())
    }

    /// Text, a truncated text, an image, a binary, a directory, a missing
    /// file and a file mostly not UTF-8, each as its kind says.
    #[test]
    fn each_kind_of_file_previews_as_its_kind() {
        let dir = tempfile::tempdir().unwrap();
        match preview(dir.path(), "a.rs", b"fn main() {}\n") {
            FilePreview::Text {
                text,
                truncated,
                file,
            } => {
                assert_eq!(text, "fn main() {}\n");
                assert!(!truncated);
                assert_eq!(file.len, 13);
                assert_eq!(file.display, "a.rs");
                assert!(file.modified_ms.is_some());
            }
            other => panic!("{other:?}"),
        }
        let big = "x".repeat(usize::try_from(PREVIEW_TEXT_BYTES).unwrap() + 10);
        match preview(dir.path(), "big.txt", big.as_bytes()) {
            FilePreview::Text {
                text,
                truncated,
                file,
            } => {
                assert!(truncated);
                assert_eq!(text.len() as u64, PREVIEW_TEXT_BYTES);
                assert_eq!(file.len, PREVIEW_TEXT_BYTES + 10);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            preview(dir.path(), "p.png", b"\x89PNG\r\n\x1a\n rest"),
            FilePreview::Image { .. }
        ));
        assert!(matches!(
            preview(dir.path(), "b.bin", b"ab\0cd"),
            FilePreview::Binary { .. }
        ));
        let noise: Vec<u8> = (0..200u8).map(|b| b | 0x80).collect();
        assert!(matches!(
            preview(dir.path(), "n.dat", &noise),
            FilePreview::Binary { .. }
        ));
        // One stray byte in a text is still text.
        assert!(matches!(
            preview(
                dir.path(),
                "latin.txt",
                b"caf\xe9 au lait, a long enough line of text"
            ),
            FilePreview::Text { .. }
        ));
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert!(matches!(
            read(&dir.path().join("sub"), "sub".into()),
            FilePreview::Directory { .. }
        ));
        assert_eq!(
            read(&dir.path().join("gone"), "gone".into()),
            FilePreview::NotFound {
                path: "gone".into()
            }
        );
    }
}
