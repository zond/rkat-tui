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

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;

use super::agents::Agents;
use super::protocol::{
    self, FilePreview, ImageFormat, PreviewedFile, ShowFileAnswer, ShowFileNote,
};

/// The most text a preview carries; a longer file is cut there and its
/// preview says so.
pub const PREVIEW_TEXT_BYTES: u64 = 512 * 1024;

/// A file larger than this is not read at all (a dump or a disk image,
/// whose first half megabyte says little).
pub const PREVIEW_MAX_FILE: u64 = 256 * 1024 * 1024;

/// The largest image file a preview carries (as base64, about 11 MB on the
/// wire); a larger one is named with its size, not sent.
pub const PREVIEW_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// How long `show_file` waits for the agent's clients to say what they
/// did with it.
pub const SHOW_FILE_WAIT: Duration = Duration::from_secs(3);

/// The file at the canonical path `abs` (one the permission check
/// allowed), shown as `display`, as a preview (blocking: a read of up to
/// [`PREVIEW_TEXT_BYTES`]). It is opened once, by
/// [`crate::paths::open_checked`]: no link followed at its end, no wait
/// on a FIFO, and the handle must still be at `abs`, so a path the
/// agent's shell swaps for a link after the check (into the realm, out of
/// the workspace) is refused, never read. Everything after is judged by
/// the handle (its type, its size) and read from it. Text is decoded
/// lossily; a file with a NUL byte in its first 8 KiB, or mostly not
/// UTF-8, is binary, an image by its first bytes.
#[must_use]
pub fn read(abs: &Path, display: String) -> FilePreview {
    let words = abs.display().to_string();
    let (handle, meta) = match crate::paths::open_checked(abs) {
        Ok(opened) => opened,
        Err(crate::paths::OpenError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return FilePreview::NotFound { path: display };
        }
        Err(crate::paths::OpenError::Moved) => return changed(display),
        #[cfg(unix)]
        Err(crate::paths::OpenError::Io(err))
            if err.raw_os_error() == Some(nix::errno::Errno::ELOOP as i32) =>
        {
            return changed(display);
        }
        Err(crate::paths::OpenError::Io(err)) => {
            let why = if crate::paths::special_kind(abs).is_some() {
                NOT_REGULAR.to_string()
            } else {
                err.to_string()
            };
            return FilePreview::Unreadable { path: display, why };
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
            why: NOT_REGULAR.to_string(),
        };
    }
    if meta.len() > PREVIEW_MAX_FILE {
        return FilePreview::TooLarge { file };
    }
    let mut handle = handle;
    let mut bytes = Vec::new();
    let read = (&mut handle)
        .take(PREVIEW_TEXT_BYTES)
        .read_to_end(&mut bytes);
    if let Err(err) = read {
        tracing::debug!(path = %words, error = %err, "a preview could not be read");
        return FilePreview::Unreadable {
            path: file.display,
            why: err.to_string(),
        };
    }
    // A BMP, ICO or TIFF signature is two to four bytes a text may start
    // with: for those, text wins.
    let format = ImageFormat::sniff(&bytes).filter(|format| {
        !matches!(
            format,
            ImageFormat::Bmp | ImageFormat::Ico | ImageFormat::Tiff
        ) || !is_text(&bytes)
    });
    if let Some(format) = format {
        // A drawable image whole (from the same handle), up to its cap;
        // nothing is decoded here.
        let whole = if format.drawable() && file.len <= PREVIEW_IMAGE_BYTES {
            image_rest(&mut handle, bytes)
        } else {
            Ok(None)
        };
        return match whole {
            Ok(whole) => FilePreview::Image {
                file,
                format,
                too_large: format.drawable() && whole.is_none(),
                base64: whole.map(|bytes| Arc::from(crate::hex::base64_encode(&bytes))),
            },
            Err(err) => FilePreview::Unreadable {
                path: file.display,
                why: err.to_string(),
            },
        };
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

/// The rest of an image whose first `bytes` were read, from `reader`:
/// `None` when it is longer than [`PREVIEW_IMAGE_BYTES`] (one byte past
/// the cap is read to know, so a file that grew since its size was taken
/// is still refused).
fn image_rest(reader: &mut impl Read, mut bytes: Vec<u8>) -> std::io::Result<Option<Vec<u8>>> {
    let rest = (PREVIEW_IMAGE_BYTES + 1).saturating_sub(bytes.len() as u64);
    reader.take(rest).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= PREVIEW_IMAGE_BYTES).then_some(bytes))
}

/// Why a device, a pipe or a socket is not previewed.
const NOT_REGULAR: &str = "not a regular file (a device, a pipe or a socket)";

/// The refusal of a path that changed between its check and its open.
fn changed(display: String) -> FilePreview {
    FilePreview::NotPermitted {
        path: display,
        why: "it changed while it was opened (a link took its place), so it was not read"
            .to_string(),
    }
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
/// pushes [`protocol::SHOW_FILE`] to that agent's clients only and waits
/// (at most [`SHOW_FILE_WAIT`]) for them to say whether they showed it
/// ([`protocol::method::ShowFileAck`]).
#[derive(Debug)]
pub struct ShowFiles {
    agents: crate::late::Late<Weak<Agents>>,
    /// `agent.show_file` in force, read at every call: turned off, a
    /// running agent's call shows nothing from then on.
    switch: ShowFileSwitch,
    next: AtomicU64,
    /// The pushes waiting for their clients' answers, by id; each leaves
    /// when its wait ends (answered or timed out).
    waiting: parking_lot::Mutex<std::collections::HashMap<u64, Waiting>>,
}

/// One push waiting for its clients' answers.
#[derive(Debug)]
struct Waiting {
    /// The agent whose clients were sent it: only theirs count.
    agent: String,
    /// The connections that answered (each counts once).
    answered: std::collections::HashSet<u64>,
    answers: tokio::sync::mpsc::UnboundedSender<ShowFileAnswer>,
}

/// The one refusal the agent hears for a path it may not show: it says
/// nothing of what lies there (sealed, outside, or missing outside).
fn not_permitted(path: &str) -> String {
    format!("`{path}` is not in the workspace or a directory you may read: nothing was shown")
}

/// What [`ShowFiles`] reports unbound ([`crate::late`]).
const AGENTS: &str = "show_file's agents";

/// What the tool tells the agent, and whether that is an error.
type Told = (String, bool);

impl ShowFiles {
    /// Over `switch` (`agent.show_file`), its agents bound later.
    #[must_use]
    pub fn new(switch: ShowFileSwitch) -> Self {
        Self {
            agents: crate::late::Late::new(),
            switch,
            next: AtomicU64::new(0),
            waiting: parking_lot::Mutex::default(),
        }
    }

    /// How many pushes wait for answers (tests: none is left behind).
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn waiting(&self) -> usize {
        self.waiting.lock().len()
    }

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

    /// The connection `connection`, bound to `agent`, answered the push
    /// `id` with `answer`. It counts only from a client of the agent the
    /// push was for, once per connection; one nobody waits for (late,
    /// unknown) is dropped. Whether it counted.
    pub fn ack(&self, agent: &str, connection: u64, id: u64, answer: ShowFileAnswer) -> bool {
        let mut waiting = self.waiting.lock();
        let Some(push) = waiting.get_mut(&id) else {
            return false;
        };
        if push.agent != agent || !push.answered.insert(connection) {
            return false;
        }
        push.answers.send(answer).is_ok()
    }

    async fn show(&self, agent: &str, path: &str, line: Option<u32>) -> Told {
        if !self.switch.offered() {
            return (
                "the user turned show_file off (agent.show_file = false): nothing was shown"
                    .to_string(),
                true,
            );
        }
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
        // The detailed reason is the user's (`rkat/preview`); the agent
        // hears one refusal whatever lies there.
        let Ok(resolved) = core.engine.read_without_asking(&session, path) else {
            return (not_permitted(path), true);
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
        let no_client = || {
            (
                format!(
                    "no client is attached: nothing was shown (name `{display}` in your answer instead)"
                ),
                false,
            )
        };
        if agents.clients_of(agent) == 0 {
            return no_client();
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        self.waiting.lock().insert(
            id,
            Waiting {
                agent: agent.to_string(),
                answered: std::collections::HashSet::new(),
                answers: tx,
            },
        );
        // Only this agent's clients are sent it.
        let clients = core.decisions.send_to_agent(
            agent,
            protocol::SHOW_FILE,
            &ShowFileNote {
                agent: agent.to_string(),
                id,
                path: resolved,
                display: display.clone(),
                line,
            },
        );
        // The entry leaves however the wait ends (answered, timed out, or
        // the call dropped).
        let _leaves = Leaves(&self.waiting, id);
        if clients == 0 {
            return no_client();
        }
        let at = line.map_or_else(String::new, |line| format!(" at line {line}"));
        let answers = gather(&mut rx, clients, SHOW_FILE_WAIT).await;
        told_agent(&answers, &display, &at)
    }
}

/// The answers on `rx` until one is [`ShowFileAnswer::Shown`], all
/// `clients` answered, or `wait` passed.
async fn gather(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<ShowFileAnswer>,
    clients: usize,
    wait: Duration,
) -> Vec<ShowFileAnswer> {
    let mut answers = Vec::new();
    let _ = tokio::time::timeout(wait, async {
        while let Some(answer) = rx.recv().await {
            answers.push(answer);
            if answer == ShowFileAnswer::Shown || answers.len() >= clients {
                return;
            }
        }
    })
    .await;
    answers
}

/// What the agent is told of its `show_file` of `display` (`at`: the
/// line's words) from its clients' `answers`: one that showed it wins;
/// then one whose pane was off; then the tabs full; none, no answer.
fn told_agent(answers: &[ShowFileAnswer], display: &str, at: &str) -> Told {
    let text = if answers.contains(&ShowFileAnswer::Shown) {
        format!("shown in the user's side pane: `{display}`{at}")
    } else if answers.contains(&ShowFileAnswer::Told) {
        format!(
            "the user's side pane is closed or too narrow: they were told the path `{display}` and that /open shows it"
        )
    } else if answers.contains(&ShowFileAnswer::Full) {
        format!(
            "the user's side pane has no room for another tab (the open ones are the user's): they were told the path `{display}` and that /open shows it"
        )
    } else {
        format!(
            "the user's client did not answer within {} s: `{display}` may not have been shown",
            SHOW_FILE_WAIT.as_secs()
        )
    };
    (text, false)
}

/// Removes a push's waiting entry when dropped.
struct Leaves<'a>(
    &'a parking_lot::Mutex<std::collections::HashMap<u64, Waiting>>,
    u64,
);

impl Drop for Leaves<'_> {
    fn drop(&mut self) {
        self.0.lock().remove(&self.1);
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

    /// An image's rest is read up to one byte past the cap: at the cap it
    /// is whole, one byte more is too large (a file that grew after its
    /// size was taken included).
    #[test]
    fn an_image_one_byte_over_the_cap_is_too_large() {
        let cap = usize::try_from(PREVIEW_IMAGE_BYTES).unwrap();
        let head = vec![7u8; 10];
        let at_cap = image_rest(&mut std::io::Cursor::new(vec![7u8; cap - 10]), head.clone())
            .unwrap()
            .unwrap();
        assert_eq!(at_cap.len(), cap);
        assert!(
            image_rest(&mut std::io::Cursor::new(vec![7u8; cap - 9]), head)
                .unwrap()
                .is_none()
        );
    }

    /// A text that starts like a BMP, ICO or TIFF is text; one that starts
    /// like a PNG is an image.
    #[test]
    fn a_text_file_starting_bm_is_text() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            (
                "notes.txt",
                &b"BM is what we called it, and then some more words\n"[..],
            ),
            ("ii.txt", b"II*\0"),
            ("mm.txt", b"MM\0* a tiff-like start of a text"),
        ] {
            let preview = preview(dir.path(), name, bytes);
            if name == "notes.txt" {
                assert!(matches!(preview, FilePreview::Text { .. }), "{preview:?}");
            } else {
                // A NUL makes these no text: they stay images.
                assert!(matches!(preview, FilePreview::Image { .. }), "{preview:?}");
            }
        }
    }

    /// The read opens what was checked: a link put at the checked path is
    /// refused (never followed), a FIFO is answered at once as no regular
    /// file (the open does not wait for a writer), and a directory above
    /// the file swapped for a link is refused.
    #[cfg(unix)]
    #[test]
    fn a_swapped_path_is_refused_and_a_fifo_never_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let outside = root.join("outside.txt");
        std::fs::write(&outside, "secret-ish\n").unwrap();
        // The checked path, then a link put in its place.
        let checked = root.join("a.txt");
        std::os::unix::fs::symlink(&outside, &checked).unwrap();
        assert!(
            matches!(read(&checked, "a.txt".into()), FilePreview::NotPermitted { ref why, .. } if why.contains("changed while it was opened")),
            "{:?}",
            read(&checked, "a.txt".into())
        );
        // A FIFO: answered at once (a bounded wait proves it).
        let fifo = root.join("pipe");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read(&fifo, "pipe".into()));
        });
        let Ok(answer) = rx.recv_timeout(std::time::Duration::from_secs(5)) else {
            panic!("the FIFO's read blocked");
        };
        assert!(
            matches!(answer, FilePreview::Unreadable { ref why, .. } if why.contains("not a regular file")),
            "{answer:?}"
        );
        // A directory above the file swapped for a link: the canonical
        // path checked was `sub/f.txt`; `sub` is a link now.
        let real = root.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("f.txt"), "x\n").unwrap();
        let sub = root.join("sub");
        std::os::unix::fs::symlink(&real, &sub).unwrap();
        assert!(
            matches!(
                read(&sub.join("f.txt"), "sub/f.txt".into()),
                FilePreview::NotPermitted { .. }
            ),
            "a path through a link is not the path checked"
        );
        // The real path reads.
        assert!(matches!(
            read(&real.join("f.txt"), "real/f.txt".into()),
            FilePreview::Text { .. }
        ));
    }

    /// The agent hears one answer of its clients': shown wins over told,
    /// told over full; with none, that its client did not answer.
    #[test]
    fn the_agent_hears_the_best_answer() {
        use ShowFileAnswer::{Full, Shown, Told};
        let said = |answers: &[ShowFileAnswer]| told_agent(answers, "a.rs", " at line 3").0;
        assert_eq!(
            said(&[Told, Shown]),
            "shown in the user's side pane: `a.rs` at line 3"
        );
        assert!(said(&[Full, Told]).contains("closed or too narrow"));
        assert!(said(&[Full]).contains("no room for another tab"));
        assert!(said(&[]).contains("did not answer within 3 s"));
    }

    /// The wait ends at the first shown, once every client answered, or
    /// at its bound (on a paused clock, without waiting the seconds).
    #[tokio::test(start_paused = true)]
    async fn the_wait_ends_at_shown_all_answers_or_its_bound() {
        use ShowFileAnswer::{Shown, Told};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(Told).unwrap();
        tx.send(Shown).unwrap();
        tx.send(Told).unwrap();
        assert_eq!(gather(&mut rx, 3, SHOW_FILE_WAIT).await, [Told, Shown]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(Told).unwrap();
        tx.send(Told).unwrap();
        assert_eq!(gather(&mut rx, 2, SHOW_FILE_WAIT).await, [Told, Told]);
        // One of two answered: the bound ends it.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(Told).unwrap();
        let started = tokio::time::Instant::now();
        assert_eq!(gather(&mut rx, 2, SHOW_FILE_WAIT).await, [Told]);
        assert_eq!(started.elapsed(), SHOW_FILE_WAIT);
        drop(tx);
    }

    /// An answer counts only from a client of the agent the push was for,
    /// once per connection; the switch off refuses at the call.
    #[tokio::test]
    async fn answers_count_once_and_only_from_the_agent_s_clients() {
        let shows = ShowFiles::new(ShowFileSwitch::new(true));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        shows.waiting.lock().insert(
            7,
            Waiting {
                agent: "main-a".into(),
                answered: std::collections::HashSet::new(),
                answers: tx,
            },
        );
        assert!(
            !shows.ack("main-b", 1, 7, ShowFileAnswer::Shown),
            "another agent's client"
        );
        assert!(shows.ack("main-a", 2, 7, ShowFileAnswer::Told));
        assert!(
            !shows.ack("main-a", 2, 7, ShowFileAnswer::Shown),
            "once per connection"
        );
        assert!(
            !shows.ack("main-a", 3, 8, ShowFileAnswer::Shown),
            "no such push"
        );
        assert_eq!(rx.recv().await, Some(ShowFileAnswer::Told));
        assert!(rx.try_recv().is_err());
        let off = ShowFiles::new(ShowFileSwitch::new(false));
        let (text, error) = off.show("main-a", "a.rs", None).await;
        assert!(error && text.contains("turned show_file off"), "{text}");
    }
}
