//! The side pane's file previews: one tab per open file (at most
//! [`MAX_FILE_TABS`], the oldest closed first), and the Files tab that
//! lists what this conversation's file tools read or wrote.
//!
//! A preview is the daemon's read of the file (`rkat/preview`,
//! [`Effect::Preview`]): it reads only where the agent's own file tools
//! read without a question. A tab opens from `/open`, a click on a path
//! in the transcript, the Files tab, or the agent's `show_file`
//! ([`crate::ui::Msg::ShowFile`]); it re-reads when the agent's file tools change
//! the file (a diff arrives) and on F5. Text is highlighted off the UI
//! thread ([`LocalEffect::Highlight`]), each highlight kept by the file's
//! path, length, modification time and a hash of its text, so a re-read
//! of an unchanged file or a theme change does not highlight again; the
//! text drawn is always the text read, the highlight giving only its
//! colours. Markdown files up to the highlight cap render with the
//! transcript's renderer instead.
//!
//! The agent's `show_file` never takes the user's view: while the pane
//! has the focus its file opens in the background (marked `•`); it never
//! closes a tab the user opened (its own tabs go first when the tabs are
//! full, and with all eight the user's it is told so); and it moves the
//! view of an open file only to a line it names.
//!
//! The tabs belong to the conversation: `/new`, `/resume` and a switch
//! to another agent close them; a reattach to the same conversation
//! keeps them and reads each again.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratatui::text::Line;

use super::PaneTab;
use crate::daemon::protocol::FilePreview;
use crate::ui::highlight::Highlighted;
use crate::ui::transcript::ToolState;
use crate::ui::{App, Block, Effect, LocalEffect, NoticeLevel};

/// The most file tabs open at once; opening another closes the oldest.
pub const MAX_FILE_TABS: usize = 8;

/// How many highlighted files are kept (the open tabs' and a few more).
const KEPT_HIGHLIGHTS: usize = 16;

/// The lines above a line the agent (or `/open path:line`) scrolls to.
const GOTO_CONTEXT: usize = 3;

/// What the notice of a path that cannot be shown here says how to see
/// it with.
pub const SIDEBAR_HINT: &str = "/sidebar shows previews";

/// Which version of a file a highlight is of: its path, length and
/// modification time, and a hash of the text read (a file rewritten
/// within the clock's resolution to the same length is another version).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HighlightKey {
    pub path: PathBuf,
    pub len: u64,
    pub modified_ms: Option<u64>,
    pub content: u64,
}

/// A hash of `text` (within this process: what tells two versions of a
/// file apart).
#[must_use]
pub fn content_hash(text: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A highlight for the UI loop to run off the UI thread
/// ([`LocalEffect::Highlight`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightJob {
    pub key: HighlightKey,
    /// The file's name (its grammar is chosen by it).
    pub name: String,
    pub text: Arc<str>,
}

/// What a file tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui) enum FileState {
    /// Its first read has not come back yet.
    Loading,
    /// The daemon's answer.
    Read(FilePreview),
    /// The read could not be asked (no daemon, a timeout): why.
    Failed(String),
}

/// One open file.
#[derive(Debug, Clone)]
pub(in crate::ui) struct FileTab {
    pub(in crate::ui) id: u64,
    /// What it was opened with (a path as typed, clicked or shown).
    pub(in crate::ui) asked: String,
    pub(in crate::ui) state: FileState,
    /// A re-read is under way (the old text stays shown meanwhile).
    pub(in crate::ui) reloading: bool,
    /// The file was there and is gone now (deleted or moved): the last
    /// text read stays shown, the title says so.
    pub(in crate::ui) gone: bool,
    /// Its view's first line (the renderer bounds it).
    pub(in crate::ui) top: usize,
    /// The 1-based line to scroll to once the text is in.
    pub(in crate::ui) goto: Option<usize>,
    /// The text shown, highlighted.
    pub(in crate::ui) painted: Painted,
    /// The version of the text shown (set with it: its hash is taken
    /// once per read).
    pub(in crate::ui) key: Option<HighlightKey>,
    /// A Markdown file rendered at a width in a theme (the renderer
    /// fills it; a resize or a theme change renders again).
    pub(in crate::ui) rendered: Option<Rendered>,
    /// The agent opened it (`show_file`): agent tabs are closed first
    /// when the tabs are full, and never one the user opened for one.
    pub(in crate::ui) by_agent: bool,
    /// Opened in the background while the user had the pane: its label
    /// is marked until the user looks at it.
    pub(in crate::ui) unseen: bool,
    /// An image file's decoded picture, as far as it got.
    pub(in crate::ui) image: ImageView,
}

/// An image tab's picture.
#[derive(Debug, Clone, Default)]
pub(in crate::ui) struct ImageView {
    /// The last one decoded and fitted, for its version and size (drawn
    /// while it fits, also while another size is asked for).
    pub(in crate::ui) ready: Option<(crate::ui::images::ImageKey, crate::ui::images::Decoded)>,
    /// The one asked for off the UI thread and not back yet.
    pub(in crate::ui) asked: Option<crate::ui::images::ImageKey>,
    /// It could not be decoded: why (F5 tries again).
    pub(in crate::ui) failed: Option<String>,
}

/// A text's highlight.
#[derive(Debug, Clone, Default)]
pub(in crate::ui) enum Painted {
    /// None yet (asked for, or nothing to ask).
    #[default]
    NotYet,
    /// No grammar knows the file: it stays plain.
    Plain,
    /// The highlighting task failed: plain, until F5 asks again.
    Failed,
    Lines(Highlighted),
}

impl From<Option<Highlighted>> for Painted {
    fn from(lines: Option<Highlighted>) -> Self {
        lines.map_or(Self::Plain, Self::Lines)
    }
}

/// A Markdown preview as the last frame rendered it.
#[derive(Debug, Clone)]
pub(in crate::ui) struct Rendered {
    pub(in crate::ui) width: u16,
    pub(in crate::ui) theme: crate::ui::theme::Theme,
    pub(in crate::ui) lines: Arc<[Line<'static>]>,
}

impl FileTab {
    /// The canonical path the daemon read, once it did.
    pub(in crate::ui) fn path(&self) -> Option<&Path> {
        match &self.state {
            FileState::Read(preview) => preview.file().map(|file| file.path.as_path()),
            _ => None,
        }
    }

    /// The path as the workspace shows it (the daemon's words), else as
    /// it was asked for.
    pub(in crate::ui) fn display(&self) -> &str {
        match &self.state {
            FileState::Read(preview) => preview.display(),
            _ => &self.asked,
        }
        .trim()
    }

    /// The text shown, when the file is text.
    pub(in crate::ui) fn text(&self) -> Option<&str> {
        match &self.state {
            FileState::Read(FilePreview::Text { text, .. }) => Some(text),
            _ => None,
        }
    }

    /// Whether it renders as Markdown: a Markdown file's text no larger
    /// than the highlight cap (a larger one shows as plain text, so no
    /// half megabyte is rendered on the UI thread).
    pub(in crate::ui) fn is_markdown(&self) -> bool {
        self.text()
            .is_some_and(|text| text.len() <= crate::ui::highlight::HIGHLIGHT_MAX_BYTES)
            && self.markdown_name()
    }

    /// Whether its name is a Markdown file's.
    pub(in crate::ui) fn markdown_name(&self) -> bool {
        let name = self.display().to_ascii_lowercase();
        [".md", ".markdown", ".mdx"]
            .iter()
            .any(|ext| name.ends_with(ext))
    }

    /// Its tab's label: the file name, sanitised (a control or bidi
    /// character in it is `�`), marked `•` while unseen.
    pub(in crate::ui) fn label(&self) -> String {
        let display = self.display();
        let name = Path::new(display)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(display);
        let name = crate::ui::markdown::sanitize(name).replace('\n', "\u{fffd}");
        if self.unseen {
            format!("• {name}")
        } else {
            name
        }
    }

    /// The version of `state`'s text, or of its image's bytes.
    fn key_of(state: &FileState) -> Option<HighlightKey> {
        let (file, content) = match state {
            FileState::Read(FilePreview::Text { file, text, .. }) => (file, text.as_str()),
            FileState::Read(FilePreview::Image {
                file,
                base64: Some(base64),
                ..
            }) => (file, &**base64),
            _ => return None,
        };
        Some(HighlightKey {
            path: file.path.clone(),
            len: file.len,
            modified_ms: file.modified_ms,
            content: content_hash(content),
        })
    }

    /// The image to draw: its format, its bytes (base64) and their hash,
    /// when the file is an image the pane draws.
    pub(in crate::ui) fn drawable_image(
        &self,
    ) -> Option<(crate::daemon::protocol::ImageFormat, &Arc<str>, u64)> {
        match (&self.state, &self.key) {
            (
                FileState::Read(FilePreview::Image {
                    format,
                    base64: Some(base64),
                    ..
                }),
                Some(key),
            ) if format.drawable() => Some((*format, base64, key.content)),
            _ => None,
        }
    }
}

/// One row of the Files tab: a path the conversation's file tools read or
/// wrote, the latest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    /// As the tool's call named it.
    pub path: String,
    /// A write or an edit changed it.
    pub edited: bool,
}

/// The side pane's files: the open tabs and what goes with them.
#[derive(Debug, Default)]
pub(in crate::ui) struct Files {
    /// The open tabs, oldest first.
    pub(in crate::ui) tabs: Vec<FileTab>,
    next: u64,
    /// The highlights kept, the latest last.
    highlights: Vec<(HighlightKey, Painted)>,
    /// The highlights asked for and not back yet.
    asked: Vec<HighlightKey>,
    /// The Files tab's highlighted row and its first line.
    pub(in crate::ui) selected: usize,
    pub(in crate::ui) list_top: usize,
    /// The conversation the tabs belong to (its session id), and the
    /// agent's name.
    session: Option<String>,
    agent: Option<String>,
    /// The file each notice of a path (a click with the pane off, the
    /// agent's `show_file`) opens when clicked, by its block: kept with the
    /// notice, never read back out of its words.
    pub(in crate::ui) notice_targets: std::collections::HashMap<crate::ui::BlockId, Target>,
}

impl Files {
    pub(in crate::ui) fn tab(&self, id: u64) -> Option<&FileTab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub(in crate::ui) fn tab_mut(&mut self, id: u64) -> Option<&mut FileTab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn cached(&self, key: &HighlightKey) -> Option<Painted> {
        self.highlights
            .iter()
            .find(|(kept, _)| kept == key)
            .map(|(_, lines)| lines.clone())
    }
}

/// The files of this conversation's file tools, from the transcript's
/// tool blocks (the agent's own calls that succeeded), the latest first,
/// each once, an edited one marked.
#[must_use]
pub fn conversation_files<'a>(blocks: impl Iterator<Item = &'a Block>) -> Vec<FileRow> {
    use crate::tools::{EDIT_FILE, READ_FILE, WRITE_FILE};
    let mut rows: Vec<FileRow> = Vec::new();
    for block in blocks {
        let Block::Tool {
            tool,
            tag: None,
            args,
            state: ToolState::Done {
                is_error: false, ..
            },
            ..
        } = block
        else {
            continue;
        };
        let edited = match tool.as_str() {
            READ_FILE => false,
            WRITE_FILE | EDIT_FILE => true,
            _ => continue,
        };
        let Some(path) = args.get("path").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let path = path.trim().trim_start_matches("./").to_string();
        if path.is_empty() {
            continue;
        }
        let was_edited = rows
            .iter()
            .position(|row| row.path == path)
            .map(|at| rows.remove(at).edited);
        rows.push(FileRow {
            path,
            edited: edited || was_edited.unwrap_or(false),
        });
    }
    rows.reverse();
    rows
}

/// How the notice of the agent's `show_file` starts, with the pane off.
pub const AGENT_POINTS: &str = "the agent points at ";

/// The local file a Markdown link's destination (or an inline code span)
/// names, and the line it names: `src/a.rs`, `./a.rs:12`, `a.rs#L12`,
/// `file:///w/a.rs`. `None` for a URL of another scheme, an anchor in the
/// page, or text that is no path.
#[must_use]
pub fn local_target(dest: &str) -> Option<(String, Option<usize>)> {
    let dest = dest.trim();
    let dest = dest.strip_prefix("file://").unwrap_or(dest);
    if dest.is_empty()
        || dest.starts_with('#')
        || dest.contains("://")
        || dest.starts_with("mailto:")
        || dest.chars().any(char::is_whitespace)
    {
        return None;
    }
    let (dest, anchor_line) = match dest.split_once('#') {
        Some((path, anchor)) => (
            path,
            anchor
                .strip_prefix('L')
                .and_then(|line| line.split(['-', 'L']).next())
                .and_then(|line| line.parse::<usize>().ok()),
        ),
        None => (dest, None),
    };
    let (path, line) = split_line(dest);
    // A path: a directory part or a file name with an extension that has
    // a letter (`a.rs`, not `1.5` or `e.g`).
    let extension = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.len() <= 10 && ext.chars().any(|c| c.is_ascii_alphabetic()));
    let named = path.chars().any(char::is_alphanumeric)
        && !path.ends_with('.')
        && (path.contains('/') || extension);
    named.then(|| (path.to_string(), line.or(anchor_line)))
}

/// A file a click opens, and the line it names.
pub type Target = (String, Option<usize>);

/// `text` split off a trailing `:<line>` (`src/a.rs:12`); the line when
/// there is one.
#[must_use]
pub fn split_line(text: &str) -> (&str, Option<usize>) {
    if let Some((path, line)) = text.rsplit_once(':')
        && !path.is_empty()
        && let Ok(line) = line.parse::<usize>()
        && line > 0
    {
        return (path, Some(line));
    }
    (text, None)
}

impl App {
    /// The Files tab's rows.
    pub(in crate::ui) fn file_rows(&self) -> Vec<FileRow> {
        conversation_files(self.transcript.iter().map(|(_, block)| block))
    }

    /// The open tab of `path` (as asked, as shown, or the same file).
    fn open_tab_of(&self, path: &str) -> Option<usize> {
        self.sidebar.files.tabs.iter().position(|tab| {
            tab.asked == path
                || tab.display() == path
                || tab.path().is_some_and(|abs| abs == Path::new(path))
        })
    }

    /// Open `path` (at `line`) in a tab of the pane, reading it from the
    /// daemon; one open already (as asked, or the same file) is selected
    /// instead, its view moved only when a line is named. The pane's focus
    /// is left as it is. An agent's file (`by_agent`) opens in the
    /// background while the user has the pane (its label marked until
    /// seen). No tab is closed here: the oldest goes once the new one's
    /// first read is known to be no other open file
    /// ([`Self::evict_over_cap`]).
    pub(in crate::ui) fn open_file(
        &mut self,
        path: &str,
        line: Option<usize>,
        by_agent: bool,
        fx: &mut Vec<Effect>,
    ) {
        let path = path.trim();
        let background = by_agent && self.sidebar_focused();
        if let Some(at) = self.open_tab_of(path) {
            let tab = &mut self.sidebar.files.tabs[at];
            if let Some(line) = line {
                tab.goto = Some(line);
                if tab.text().is_some() {
                    tab.top = line.saturating_sub(1 + GOTO_CONTEXT);
                    tab.goto = None;
                }
            }
            let id = tab.id;
            if background {
                tab.unseen = self.sidebar.tab != PaneTab::File(id);
            } else {
                self.sidebar.tab = PaneTab::File(id);
            }
            return;
        }
        let files = &mut self.sidebar.files;
        files.next += 1;
        let id = files.next;
        files.tabs.push(FileTab {
            id,
            asked: path.to_string(),
            state: FileState::Loading,
            reloading: false,
            gone: false,
            top: 0,
            goto: line,
            painted: Painted::NotYet,
            key: None,
            rendered: None,
            by_agent,
            unseen: background,
            image: ImageView::default(),
        });
        if !background {
            self.sidebar.tab = PaneTab::File(id);
        }
        fx.push(Effect::Preview {
            id,
            path: path.to_string(),
        });
    }

    /// Past [`MAX_FILE_TABS`] (tab `new` just read): close the oldest tab
    /// the agent opened, else, for a tab the user opened, the user's
    /// oldest; a tab the agent opened never closes one of the user's (it
    /// closes itself instead).
    fn evict_over_cap(&mut self, new: u64) {
        let files = &mut self.sidebar.files;
        while files.tabs.len() > MAX_FILE_TABS {
            let new_by_agent = files.tab(new).is_some_and(|tab| tab.by_agent);
            let at = files
                .tabs
                .iter()
                .position(|tab| tab.by_agent && tab.id != new)
                .or_else(|| {
                    if new_by_agent {
                        files.tabs.iter().position(|tab| tab.id == new)
                    } else {
                        files.tabs.iter().position(|tab| tab.id != new)
                    }
                });
            let Some(at) = at else {
                return;
            };
            let gone = files.tabs.remove(at).id;
            if self.sidebar.tab == PaneTab::File(gone) {
                self.sidebar.tab = if files.tab(new).is_some() {
                    PaneTab::File(new)
                } else {
                    PaneTab::Files
                };
            }
        }
    }

    /// Whether the agent's file `path` would find no room: it is not open,
    /// the tabs are full and every one is the user's.
    fn full_of_users_tabs(&self, path: &str) -> bool {
        let tabs = &self.sidebar.files.tabs;
        self.open_tab_of(path).is_none()
            && tabs.len() >= MAX_FILE_TABS
            && tabs.iter().all(|tab| !tab.by_agent)
    }

    /// A notice that names `path` (at `line`) and opens it when clicked.
    fn notice_with_target(&mut self, text: String, path: &str, line: Option<usize>) {
        let id = self.transcript.push_notice(NoticeLevel::Info, text);
        self.sidebar
            .files
            .notice_targets
            .insert(id, (path.to_string(), line));
    }

    /// `/open <path>[:line]`: a tab for it; with the pane off or too
    /// narrow it opens there all the same, and the notice says so.
    pub(in crate::ui) fn open_command(&mut self, path: &str, fx: &mut Vec<Effect>) {
        let (path, line) = split_line(path.trim());
        self.open_file(path, line, false, fx);
        if !self.sidebar_shown() {
            let why = if self.sidebar.enabled {
                format!(
                    "the side pane needs a terminal at least {} columns wide",
                    super::SIDEBAR_MIN_SCREEN
                )
            } else {
                "the side pane is off".to_string()
            };
            self.transcript.push_notice(
                NoticeLevel::Info,
                format!("{path} is open in the side pane; {why}: {SIDEBAR_HINT}"),
            );
        }
    }

    /// A click on a path in the transcript: its preview when the pane
    /// shows, else one line that names it (the pane is never opened).
    pub(in crate::ui) fn open_clicked(
        &mut self,
        path: &str,
        line: Option<usize>,
        fx: &mut Vec<Effect>,
    ) {
        if self.sidebar_shown() {
            self.open_file(path, line, false, fx);
        } else {
            let text = format!("{path}: {SIDEBAR_HINT}");
            self.notice_with_target(text, path, line);
        }
    }

    /// The agent's `show_file` reached this client ([`Msg::ShowFile`]):
    /// a pane that shows opens it without taking the focus (in the
    /// background while the user has the pane), unless its tabs are full
    /// of the user's; else the user is told the path, in a notice that
    /// opens it when clicked. The daemon hears which
    /// ([`Effect::ShowFileAck`]).
    ///
    /// [`Msg::ShowFile`]: crate::ui::Msg::ShowFile
    pub(in crate::ui) fn agent_shows(
        &mut self,
        id: u64,
        display: &str,
        line: Option<usize>,
        fx: &mut Vec<Effect>,
    ) {
        use crate::daemon::protocol::ShowFileAnswer;
        let answer = if !self.sidebar_shown() {
            ShowFileAnswer::Told
        } else if self.full_of_users_tabs(display) {
            ShowFileAnswer::Full
        } else {
            ShowFileAnswer::Shown
        };
        if answer == ShowFileAnswer::Shown {
            self.open_file(display, line, true, fx);
        } else {
            let at = line.map_or_else(String::new, |line| format!(":{line}"));
            let why = if answer == ShowFileAnswer::Full {
                "the side pane's tabs are full".to_string()
            } else {
                SIDEBAR_HINT.to_string()
            };
            let text = format!("{AGENT_POINTS}{display}{at} (/open {display}{at}; {why})");
            self.notice_with_target(text, display, line);
        }
        fx.push(Effect::ShowFileAck { id, answer });
    }

    /// Close the file tab `id`; the pane shows the tab before it.
    pub(in crate::ui) fn close_file(&mut self, id: u64) {
        let files = &mut self.sidebar.files;
        let Some(at) = files.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        files.tabs.remove(at);
        if self.sidebar.tab == PaneTab::File(id) {
            self.sidebar.tab = at
                .checked_sub(1)
                .and_then(|before| files.tabs.get(before))
                .or_else(|| files.tabs.get(at))
                .map_or(PaneTab::Files, |tab| PaneTab::File(tab.id));
        }
    }

    /// Read the file tab `id` again (F5, a change by the agent, a
    /// reattach); its text stays shown meanwhile.
    pub(in crate::ui) fn reload_file(&mut self, id: u64, fx: &mut Vec<Effect>) {
        let Some(tab) = self.sidebar.files.tab_mut(id) else {
            return;
        };
        if tab.reloading {
            return;
        }
        tab.reloading = true;
        // A highlight that failed is asked for again with the new read.
        if matches!(tab.painted, Painted::Failed) {
            tab.painted = Painted::NotYet;
        }
        // An image that failed is decoded again.
        tab.image.failed = None;
        let path = tab
            .path()
            .map_or_else(|| tab.asked.clone(), |abs| abs.display().to_string());
        fx.push(Effect::Preview { id, path });
    }

    /// F5: read the shown file tab again.
    pub(in crate::ui) fn reload_current_file(&mut self, fx: &mut Vec<Effect>) -> bool {
        match self.sidebar.tab {
            PaneTab::File(id) if self.sidebar_shown() => {
                // An image is decoded and sent to the terminal again, its
                // content changed or not (F5 is also the way to repaint a
                // picture the terminal lost).
                if let Some(tab) = self.sidebar.files.tab_mut(id) {
                    tab.image = ImageView::default();
                }
                self.reload_file(id, fx);
                true
            }
            _ => false,
        }
    }

    /// A file tool of the agent changed `path` (its diff, as the
    /// workspace shows it): a tab showing it reads it again.
    pub(in crate::ui) fn file_changed(&mut self, path: &str, fx: &mut Vec<Effect>) {
        let path = path.trim_start_matches("./");
        let ids: Vec<u64> = self
            .sidebar
            .files
            .tabs
            .iter()
            .filter(|tab| {
                tab.display() == path
                    || tab.asked.trim_start_matches("./") == path
                    || tab.path().is_some_and(|abs| abs.ends_with(path))
            })
            .map(|tab| tab.id)
            .collect();
        for id in ids {
            self.reload_file(id, fx);
        }
    }

    /// The daemon's answer to [`Effect::Preview`] for tab `id`.
    pub(in crate::ui) fn previewed(&mut self, id: u64, read: Result<FilePreview, String>) {
        let files = &mut self.sidebar.files;
        let Some(at) = files.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        // The same file under another name: the tab open already stays.
        if let Ok(preview) = &read
            && let Some(file) = preview.file()
            && let Some(other) = files
                .tabs
                .iter()
                .find(|tab| tab.id != id && tab.path() == Some(file.path.as_path()))
                .map(|tab| tab.id)
        {
            let goto = files.tabs[at].goto;
            files.tabs.remove(at);
            if let Some(tab) = files.tab_mut(other)
                && let Some(line) = goto
            {
                tab.top = line.saturating_sub(1 + GOTO_CONTEXT);
            }
            if self.sidebar.tab == PaneTab::File(id) {
                self.sidebar.tab = PaneTab::File(other);
            }
            return;
        }
        let tab = &mut files.tabs[at];
        let was_text = tab.text().is_some();
        tab.reloading = false;
        match read {
            // Deleted or moved since it was read: the text read stays.
            Ok(FilePreview::NotFound { .. }) if was_text => tab.gone = true,
            Ok(preview) => {
                tab.gone = false;
                let state = FileState::Read(preview);
                let key = FileTab::key_of(&state);
                tab.state = state;
                if key != tab.key || key.is_none() {
                    tab.painted = Painted::NotYet;
                    tab.rendered = None;
                    tab.image = ImageView::default();
                }
                tab.key = key;
            }
            Err(_) if was_text => {}
            Err(why) => tab.state = FileState::Failed(why),
        }
        if tab.text().is_some()
            && let Some(line) = tab.goto.take()
        {
            tab.top = line.saturating_sub(1 + GOTO_CONTEXT);
        }
        // Known to be no other open file: past the cap, the oldest goes.
        self.evict_over_cap(id);
        self.ask_highlight(id);
    }

    /// Highlight tab `id`'s text: from the kept highlights, else off the
    /// UI thread (none for Markdown, which renders itself, nor over
    /// [`crate::ui::highlight::HIGHLIGHT_MAX_BYTES`]).
    fn ask_highlight(&mut self, id: u64) {
        let files = &mut self.sidebar.files;
        let Some(tab) = files.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        if !matches!(tab.painted, Painted::NotYet) || tab.is_markdown() {
            return;
        }
        let (Some(key), Some(text)) = (tab.key.clone(), tab.text()) else {
            return;
        };
        if text.len() > crate::ui::highlight::HIGHLIGHT_MAX_BYTES {
            return;
        }
        if let Some(painted) = files.cached(&key) {
            if let Some(tab) = files.tab_mut(id) {
                tab.painted = painted;
            }
            return;
        }
        if files.asked.contains(&key) {
            return;
        }
        files.asked.push(key.clone());
        let job = HighlightJob {
            key,
            name: tab.display().to_string(),
            text: Arc::from(text),
        };
        self.local.push(LocalEffect::Highlight(job));
    }

    /// The UI loop's highlight of `key` came back: every tab showing that
    /// version of the file takes it.
    pub(in crate::ui) fn highlighted(&mut self, key: HighlightKey, lines: Option<Highlighted>) {
        let painted = Painted::from(lines);
        let files = &mut self.sidebar.files;
        files.asked.retain(|asked| *asked != key);
        files.highlights.retain(|(kept, _)| *kept != key);
        files.highlights.push((key.clone(), painted.clone()));
        if files.highlights.len() > KEPT_HIGHLIGHTS {
            files.highlights.remove(0);
        }
        for tab in &mut files.tabs {
            if tab.key.as_ref() == Some(&key) {
                tab.painted = painted.clone();
            }
        }
    }

    /// The UI loop's highlight of `key` failed (its task ended without an
    /// answer): the tabs showing that version stay plain, nothing is kept,
    /// and F5 asks again.
    pub(in crate::ui) fn highlight_failed(&mut self, key: &HighlightKey) {
        let files = &mut self.sidebar.files;
        files.asked.retain(|asked| asked != key);
        for tab in &mut files.tabs {
            if tab.key.as_ref() == Some(key) {
                tab.painted = Painted::Failed;
            }
        }
    }

    /// The conversation this client shows is `session` now: another one
    /// than the tabs were opened in closes them; the same one again (a
    /// reattach, a reseat) reads each again. Answers whether it was
    /// another one.
    pub(in crate::ui) fn files_follow_session(
        &mut self,
        session: &str,
        fx: &mut Vec<Effect>,
    ) -> bool {
        let files = &mut self.sidebar.files;
        let changed = files.session.as_deref().is_some_and(|old| old != session);
        files.session = Some(session.to_string());
        if changed {
            self.close_files();
        } else {
            let ids: Vec<u64> = files.tabs.iter().map(|tab| tab.id).collect();
            for id in ids {
                self.reload_file(id, fx);
            }
        }
        changed
    }

    /// The agent this client works with is `agent` now: another one than
    /// the tabs were opened with closes them. Answers whether it was
    /// another one.
    pub(in crate::ui) fn files_follow_agent(&mut self, agent: Option<&str>) -> bool {
        let files = &mut self.sidebar.files;
        let changed = files.agent.as_deref().is_some_and(|old| Some(old) != agent);
        files.agent = agent.map(str::to_string);
        if changed {
            self.close_files();
        }
        changed
    }

    /// Close every file tab.
    fn close_files(&mut self) {
        let files = &mut self.sidebar.files;
        files.tabs.clear();
        files.selected = 0;
        files.list_top = 0;
        files.notice_targets.clear();
        if matches!(self.sidebar.tab, PaneTab::File(_)) {
            self.sidebar.tab = PaneTab::Status;
        }
    }

    /// The Files tab's Enter: open its highlighted row's file.
    pub(in crate::ui) fn open_listed(&mut self, index: usize, fx: &mut Vec<Effect>) {
        if let Some(row) = self.file_rows().get(index) {
            self.sidebar.files.selected = index;
            let path = row.path.clone();
            self.open_file(&path, None, false, fx);
        }
    }

    /// The picture of image tab `id` fitted into `cols`×`rows` cells: the
    /// decoded one when it is of that version, size and screen epoch; else
    /// it is asked for off the UI thread (one decode in flight a tab at a
    /// time: the frame after it comes back asks for the size then wanted;
    /// none while the divider is dragged, the picture is fitted again when
    /// the drag ends; none for an area with no cells). Answers the picture
    /// to draw now (an earlier one while it still fits).
    pub(in crate::ui) fn image_for(
        &mut self,
        id: u64,
        cols: u16,
        rows: u16,
    ) -> Option<crate::ui::images::Decoded> {
        let halfblocks = self.image_halfblocks();
        let epoch = self.image_epoch(halfblocks);
        let dragging = self.sidebar.dragging;
        let tab = self.sidebar.files.tab_mut(id)?;
        let (format, base64, content) = tab.drawable_image()?;
        let want = crate::ui::images::ImageKey {
            content,
            cols,
            rows,
            halfblocks,
            epoch,
        };
        let current = tab
            .image
            .ready
            .as_ref()
            .filter(|(key, _)| *key == want)
            .map(|(_, decoded)| decoded.clone());
        if current.is_some() {
            return current;
        }
        if cols > 0
            && rows > 0
            && !dragging
            && tab.image.failed.is_none()
            && tab.image.asked.is_none()
        {
            let job = crate::ui::images::ImageJob {
                tab: id,
                key: want,
                format,
                base64: Arc::clone(base64),
            };
            tab.image.asked = Some(want);
            self.local.push(LocalEffect::DecodeImage(job));
        }
        // An earlier one of this content, protocol and epoch, while it
        // fits.
        tab.image
            .ready
            .as_ref()
            .filter(|(key, decoded)| {
                key.content == content
                    && key.halfblocks == halfblocks
                    && key.epoch == epoch
                    && decoded.protocol.size().width <= cols
                    && decoded.protocol.size().height <= rows
            })
            .map(|(_, decoded)| decoded.clone())
    }

    /// The UI loop's decode of `key` for tab `id` came back: the one in
    /// flight, kept (whatever size is wanted now: drawing decides whether
    /// it fits) unless the tab's content or the screen epoch changed
    /// meanwhile; a tab closed or read again meanwhile drops it.
    pub(in crate::ui) fn image_decoded(
        &mut self,
        id: u64,
        key: crate::ui::images::ImageKey,
        result: Result<crate::ui::images::Decoded, String>,
    ) {
        let epoch = self.image_epoch(key.halfblocks);
        let Some(tab) = self.sidebar.files.tab_mut(id) else {
            return;
        };
        if tab.image.asked != Some(key) {
            return;
        }
        tab.image.asked = None;
        let content = tab.drawable_image().map(|(_, _, content)| content);
        if content != Some(key.content) || key.epoch != epoch {
            return;
        }
        match result {
            Ok(decoded) => tab.image.ready = Some((key, decoded)),
            Err(why) => tab.image.failed = Some(why),
        }
    }

    /// The terminal's screen was cleared (back from outside the alternate
    /// screen, or a full repaint): Kitty images it held are gone, so every
    /// image is fitted and sent again.
    pub(in crate::ui) fn screen_cleared(&mut self) {
        self.sidebar.images.epoch = self.sidebar.images.epoch.wrapping_add(1);
    }

    /// Why half-block images cannot be drawn here, when they cannot: they
    /// are RGB colours, which `NO_COLOR`, the `mono` theme and a `TERM`
    /// of few colours rule out.
    pub(in crate::ui) fn images_colourless(&self) -> Option<&'static str> {
        if !self.image_halfblocks() {
            return None;
        }
        if self.theme.env.no_color {
            Some("NO_COLOR is set, and half-block images are colours")
        } else if self.theme_in_force() == crate::ui::theme::ThemeName::Mono {
            Some("the mono theme draws no colour, and half-block images are colours")
        } else if self.theme.env.few_colours {
            Some("TERM names a terminal without RGB colours, which half-block images need")
        } else {
            None
        }
    }

    /// The screen epoch an image's key carries: half-blocks are ordinary
    /// cells a repaint draws again, so theirs never changes.
    fn image_epoch(&self, halfblocks: bool) -> u64 {
        if halfblocks {
            0
        } else {
            self.sidebar.images.epoch
        }
    }

    /// Whether images are drawn in half-blocks now (the terminal's answer
    /// at start, or `ui.images = halfblocks`).
    pub(in crate::ui) fn image_halfblocks(&self) -> bool {
        let images = &self.sidebar.images;
        images.mode == crate::config::ImagesMode::Halfblocks
            || images.support.protocol == crate::ui::images::ImageProtocol::Halfblocks
    }

    /// A click on the Files tab's row that showed `path` in the last frame
    /// (the list may have grown since): open that file and highlight its
    /// row.
    pub(in crate::ui) fn open_listed_path(&mut self, path: &str, fx: &mut Vec<Effect>) {
        if let Some(index) = self.file_rows().iter().position(|row| row.path == path) {
            self.sidebar.files.selected = index;
        }
        self.open_file(path, None, false, fx);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_trailing_line_number_splits_off() {
        assert_eq!(split_line("src/a.rs:12"), ("src/a.rs", Some(12)));
        assert_eq!(split_line("src/a.rs"), ("src/a.rs", None));
        assert_eq!(split_line("src/a.rs:0"), ("src/a.rs:0", None));
        assert_eq!(split_line("c:x"), ("c:x", None));
        assert_eq!(split_line(":3"), (":3", None));
    }
}
