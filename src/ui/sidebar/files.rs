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
//! path, length and modification time so a re-read of an unchanged file
//! or a theme change does not highlight again; Markdown files render
//! with the transcript's renderer instead.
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

/// Which version of a file a highlight is of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HighlightKey {
    pub path: PathBuf,
    pub len: u64,
    pub modified_ms: Option<u64>,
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
    /// A Markdown file rendered at a width in a theme (the renderer
    /// fills it; a resize or a theme change renders again).
    pub(in crate::ui) rendered: Option<Rendered>,
}

/// A text's highlight.
#[derive(Debug, Clone, Default)]
pub(in crate::ui) enum Painted {
    /// None yet (asked for, or nothing to ask).
    #[default]
    NotYet,
    /// No grammar knows the file: it stays plain.
    Plain,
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

    /// Whether it renders as Markdown.
    pub(in crate::ui) fn is_markdown(&self) -> bool {
        let name = self.display().to_ascii_lowercase();
        self.text().is_some()
            && [".md", ".markdown", ".mdx"]
                .iter()
                .any(|ext| name.ends_with(ext))
    }

    /// Its tab's label: the file name.
    pub(in crate::ui) fn label(&self) -> String {
        let display = self.display();
        Path::new(display)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(display)
            .to_string()
    }

    fn key(&self) -> Option<HighlightKey> {
        match &self.state {
            FileState::Read(FilePreview::Text { file, .. }) => Some(HighlightKey {
                path: file.path.clone(),
                len: file.len,
                modified_ms: file.modified_ms,
            }),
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

/// The local file the clicked `word` of the Markdown `md` names: a link
/// whose text or destination holds the word, or an inline code span that
/// is the word, when it names a local file ([`local_target`]).
#[must_use]
pub fn link_target(md: &str, word: &str) -> Option<(String, Option<usize>)> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let word = word.trim_matches(|c: char| matches!(c, '.' | ',' | ':' | ';' | '(' | ')' | '`'));
    if word.is_empty() {
        return None;
    }
    let mut link: Option<(String, String)> = None;
    for event in Parser::new(md) {
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => {
                link = Some((dest_url.to_string(), String::new()));
            }
            Event::Text(text) | Event::Code(text) if link.is_some() => {
                if let Some((_, shown)) = link.as_mut() {
                    shown.push_str(&text);
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some((dest, shown)) = link.take()
                    && (shown.contains(word) || dest.contains(word))
                    && let Some(target) = local_target(&dest)
                {
                    return Some(target);
                }
            }
            Event::Code(code)
                if code.trim() == word || code.trim().starts_with(word) && code.contains(word) =>
            {
                if let Some(target) = local_target(&code) {
                    return Some(target);
                }
            }
            _ => {}
        }
    }
    None
}

/// The file a notice names for its click: the agent's `show_file` with
/// the pane off, or a clicked path the pane could not show then.
#[must_use]
pub fn notice_target(text: &str) -> Option<(String, Option<usize>)> {
    let named = text
        .strip_prefix(AGENT_POINTS)
        .and_then(|rest| rest.split(" (/open ").next())
        .or_else(|| text.strip_suffix(&format!(": {SIDEBAR_HINT}")))?;
    let (path, line) = split_line(named.trim());
    (!path.is_empty()).then(|| (path.to_string(), line))
}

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

    /// Open `path` (at `line`) in a tab of the pane, reading it from the
    /// daemon; one open already (as asked, or the same file) is selected
    /// instead. The pane's focus is left as it is: an agent's `show_file`
    /// never takes it.
    pub(in crate::ui) fn open_file(
        &mut self,
        path: &str,
        line: Option<usize>,
        fx: &mut Vec<Effect>,
    ) {
        let path = path.trim();
        let files = &mut self.sidebar.files;
        let same = files.tabs.iter().position(|tab| {
            tab.asked == path
                || tab.display() == path
                || tab.path().is_some_and(|abs| abs == Path::new(path))
        });
        if let Some(at) = same {
            let tab = &mut files.tabs[at];
            if let Some(line) = line {
                tab.goto = Some(line);
                if tab.text().is_some() {
                    tab.top = line.saturating_sub(1 + GOTO_CONTEXT);
                    tab.goto = None;
                }
            }
            self.sidebar.tab = PaneTab::File(tab.id);
            return;
        }
        if files.tabs.len() >= MAX_FILE_TABS {
            files.tabs.remove(0);
        }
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
            rendered: None,
        });
        self.sidebar.tab = PaneTab::File(id);
        fx.push(Effect::Preview {
            id,
            path: path.to_string(),
        });
    }

    /// `/open <path>[:line]`: a tab for it; with the pane off or too
    /// narrow it opens there all the same, and the notice says so.
    pub(in crate::ui) fn open_command(&mut self, path: &str, fx: &mut Vec<Effect>) {
        let (path, line) = split_line(path.trim());
        self.open_file(path, line, fx);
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
            self.open_file(path, line, fx);
        } else {
            self.transcript
                .push_notice(NoticeLevel::Info, format!("{path}: {SIDEBAR_HINT}"));
        }
    }

    /// The agent's `show_file` reached this client ([`Msg::ShowFile`]):
    /// a pane that shows opens it without taking the focus; else the user
    /// is told the path. The daemon hears which ([`Effect::ShowFileAck`]).
    ///
    /// [`Msg::ShowFile`]: crate::ui::Msg::ShowFile
    pub(in crate::ui) fn agent_shows(
        &mut self,
        id: u64,
        display: &str,
        line: Option<usize>,
        fx: &mut Vec<Effect>,
    ) {
        let shown = self.sidebar_shown();
        if shown {
            self.open_file(display, line, fx);
        } else {
            let at = line.map_or_else(String::new, |line| format!(":{line}"));
            self.transcript.push_notice(
                NoticeLevel::Info,
                format!("{AGENT_POINTS}{display}{at} (/open {display}{at}; {SIDEBAR_HINT})"),
            );
        }
        fx.push(Effect::ShowFileAck { id, shown });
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
        let path = tab
            .path()
            .map_or_else(|| tab.asked.clone(), |abs| abs.display().to_string());
        fx.push(Effect::Preview { id, path });
    }

    /// F5: read the shown file tab again.
    pub(in crate::ui) fn reload_current_file(&mut self, fx: &mut Vec<Effect>) -> bool {
        match self.sidebar.tab {
            PaneTab::File(id) if self.sidebar_shown() => {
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
                let before = tab.key();
                tab.state = FileState::Read(preview);
                if tab.key() != before || before.is_none() {
                    tab.painted = Painted::NotYet;
                    tab.rendered = None;
                }
            }
            Err(_) if was_text => {}
            Err(why) => tab.state = FileState::Failed(why),
        }
        if tab.text().is_some()
            && let Some(line) = tab.goto.take()
        {
            tab.top = line.saturating_sub(1 + GOTO_CONTEXT);
        }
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
        let (Some(key), Some(text)) = (tab.key(), tab.text()) else {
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
            if tab.key().as_ref() == Some(&key) {
                tab.painted = painted.clone();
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
        if matches!(self.sidebar.tab, PaneTab::File(_)) {
            self.sidebar.tab = PaneTab::Status;
        }
    }

    /// The Files tab's Enter, or a click on its row `index`: open that
    /// file.
    pub(in crate::ui) fn open_listed(&mut self, index: usize, fx: &mut Vec<Effect>) {
        if let Some(row) = self.file_rows().get(index) {
            self.sidebar.files.selected = index;
            let path = row.path.clone();
            self.open_file(&path, None, fx);
        }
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
