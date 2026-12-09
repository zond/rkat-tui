//! The mouse: clicks on blocks and helper headers, drag selection with
//! word and line multi-clicks, and copying to the clipboard (`/copy`).

use std::time::Instant;

use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::Line;

use super::{
    App, Block, BlockId, CellPos, Effect, InputMode, MULTI_CLICK_WINDOW, Modal, NoticeLevel,
    QueuedCopy, SelectMode, Selection, keymap, selection,
};

/// A left button press not yet released.
#[derive(Debug, Clone, Copy)]
pub(super) struct Press {
    /// Cell pressed.
    pub(super) pos: CellPos,
    /// Screen row pressed (for click-to-expand).
    pub(super) row: u16,
    /// 1 = single, 2 = double, 3 = triple click.
    pub(super) clicks: u8,
    /// Whether the pointer moved with the button held.
    pub(super) dragged: bool,
}

/// The last left press, for multi-click detection.
#[derive(Debug, Clone, Copy)]
pub(super) struct LastDown {
    pub(super) at: Instant,
    pub(super) row: u16,
    pub(super) column: u16,
    pub(super) clicks: u8,
}

impl App {
    /// Record where the transcript was drawn: its screen area, the logical
    /// line of its first row and the block shown on each row (set by the
    /// renderer; row `i` shows logical line `first_line + i`).
    pub fn set_transcript_rows(&mut self, area: Rect, first_line: usize, rows: Vec<BlockId>) {
        self.set_view_rows(area, first_line, rows, None);
    }

    /// [`Self::set_transcript_rows`] for the view the rows show: the
    /// transcript (`None`) or the full view of the helper `view`, whose
    /// line indices are its own ([`crate::ui::Transcript::helper_view_rows`]).
    /// A selection or press made in another view goes.
    pub fn set_view_rows(
        &mut self,
        area: Rect,
        first_line: usize,
        rows: Vec<BlockId>,
        view: Option<BlockId>,
    ) {
        if self.mouse.view != view {
            self.mouse.view = view;
            self.clear_selection();
        }
        self.mouse.transcript_area = area;
        self.mouse.transcript_rows = rows
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, first_line + i))
            .collect();
    }

    /// The laid-out lines `first..first + count` of the view the rows show
    /// (at the last drawn width).
    fn view_lines(&mut self, first: usize, count: usize) -> Vec<Line<'static>> {
        let width = self.mouse.transcript_area.width;
        match self.mouse.view {
            Some(header) => self
                .transcript
                .helper_view_rows(header, width)
                .0
                .into_iter()
                .skip(first)
                .take(count)
                .collect(),
            None => {
                if width > 0 {
                    self.transcript.ensure_layout(width);
                }
                self.transcript.visible_lines(first, count)
            }
        }
    }

    /// How many laid-out lines the view the rows show has.
    fn view_line_count(&mut self) -> usize {
        match self.mouse.view {
            Some(header) => {
                let width = self.mouse.transcript_area.width;
                self.transcript.helper_view_rows(header, width).0.len()
            }
            None => self.transcript.line_count(),
        }
    }

    /// The transcript block drawn at screen row `row` in the last frame.
    pub fn block_at_row(&self, row: u16) -> Option<BlockId> {
        let offset = row.checked_sub(self.mouse.transcript_area.y)?;
        self.mouse
            .transcript_rows
            .get(usize::from(offset))
            .map(|(id, _)| *id)
    }

    /// The transcript cell (logical line, display column) at a screen
    /// position in the last frame.
    pub fn cell_at(&self, row: u16, column: u16) -> Option<CellPos> {
        let offset = row.checked_sub(self.mouse.transcript_area.y)?;
        let col = column.checked_sub(self.mouse.transcript_area.x)?;
        if col >= self.mouse.transcript_area.width {
            return None;
        }
        let (_, line) = self.mouse.transcript_rows.get(usize::from(offset))?;
        Some(CellPos::new(*line, usize::from(col)))
    }

    /// The current mouse selection.
    pub fn selection(&self) -> Option<&Selection> {
        self.mouse.selection.as_ref()
    }

    /// The copy queued since the last call.
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_clipboard(&mut self) -> Option<QueuedCopy> {
        self.clipboard.take()
    }

    /// The text of [`Self::take_clipboard`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_clipboard_text(&mut self) -> Option<String> {
        self.take_clipboard().map(|copy| copy.text)
    }

    /// Bring the layout up to date at the last drawn width (so logical line
    /// indices match what is on screen) and return line `idx`.
    pub(super) fn layout_line(&mut self, idx: usize) -> Option<Line<'static>> {
        self.view_lines(idx, 1).pop()
    }

    pub(super) fn mouse(&mut self, m: MouseEvent, now: Instant, fx: &mut Vec<Effect>) -> bool {
        // The side pane's divider, tabs and wheel first.
        if let Some(redraw) = self.sidebar_mouse(&m, fx) {
            return redraw;
        }
        match m.kind {
            // Over the help the wheel scrolls the help.
            MouseEventKind::ScrollUp => match &mut self.modal {
                Some(Modal::Help(help)) => help.up(keymap::LINE_SCROLL),
                _ => self.active_scroll().up(keymap::LINE_SCROLL),
            },
            MouseEventKind::ScrollDown => match &mut self.modal {
                Some(Modal::Help(help)) => help.down(keymap::LINE_SCROLL),
                _ => self.active_scroll().down(keymap::LINE_SCROLL),
            },
            MouseEventKind::Down(MouseButton::Left) => {
                return self.mouse_down(m.row, m.column, now);
            }
            MouseEventKind::Drag(MouseButton::Left) => return self.mouse_drag(m.row, m.column),
            MouseEventKind::Up(MouseButton::Left) => return self.mouse_up(fx),
            // With Shift held the terminal's own paste is wanted (most
            // terminals never report it then).
            MouseEventKind::Down(MouseButton::Middle)
                if !m.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.middle_paste();
            }
            _ => return false,
        }
        true
    }

    /// Middle-click: paste what this client copied last into the field
    /// that takes a paste now ([`Self::paste_text`]), as a paste from the
    /// terminal is; nothing copied yet says so. It starts no selection and
    /// clicks nothing.
    pub(super) fn middle_paste(&mut self) {
        match self.last_copied.clone() {
            Some(text) => self.paste_text(&text),
            None if self.modal.is_none() => {
                self.transcript.push_notice(
                    NoticeLevel::Info,
                    "nothing copied here yet; Shift+middle-click pastes the terminal's own selection",
                );
            }
            None => {}
        }
    }

    /// Paste `text` (the terminal's bracketed paste, or a middle-click):
    /// into a dialog's or picker's text field when one is open, into a
    /// helper's input while its view has the keys (in place, or the focused
    /// pane's Helper tab), into the history search while it runs, else into
    /// the input at its cursor (lines kept, nothing sent).
    pub(super) fn paste_text(&mut self, text: &str) {
        if let Some(Modal::Escalation { dialog, .. }) = &mut self.modal {
            dialog.type_text(text);
        } else if let Some(Modal::McpLogin(dialog)) = &mut self.modal {
            // The login's code: into the dialog's field, never the input.
            dialog.type_text(text);
        } else if let Some(Modal::Comment(dialog)) = &mut self.modal {
            dialog.type_text(text);
        } else if let Some(Modal::List(picker)) = &mut self.modal
            && picker.editing()
        {
            picker.type_text(text);
        } else if let Some(header) = self.helper_view() {
            // A helper's full view in place of the transcript: into its
            // own input when it takes messages, else nowhere (the main
            // draft waits as it is).
            if self.modal.is_none()
                && self.helper_input_state(header) == super::helpers::HelperInputState::Open
            {
                self.helper_draft_mut(header).paste(text);
            }
        } else if self.modal.is_none()
            && self.sidebar_focused()
            && self.sidebar.tab == super::sidebar::PaneTab::Helper
            && let Some(header) = self.sidebar_helper()
            && self.helper_input_state(header) == super::helpers::HelperInputState::Open
        {
            // The focused pane's Helper tab: into that helper's input.
            self.helper_draft_mut(header).paste(text);
        } else if self.modal.is_none() {
            // Typed text takes the focus back from the side pane.
            self.sidebar.focused = false;
            self.mode.end_chord();
            if let InputMode::Search(searching) = &mut self.mode {
                for c in text.chars().filter(|c| !c.is_control()) {
                    searching.search.push(c, &searching.corpus);
                }
            } else {
                self.input.paste(text);
            }
        }
    }

    /// Left press: a single click clears the selection (and may become a
    /// click or a drag); a double click selects a word, a triple click a line.
    pub(super) fn mouse_down(&mut self, row: u16, column: u16, now: Instant) -> bool {
        if self.modal.is_some() {
            return false;
        }
        let had_selection = self.mouse.selection.take().is_some();
        self.drop_held_comment();
        let Some(pos) = self.cell_at(row, column) else {
            self.mouse.press = None;
            self.mouse.last_down = None;
            return had_selection;
        };
        let clicks = match self.mouse.last_down {
            Some(d)
                if d.row == row
                    && d.column == column
                    && now.saturating_duration_since(d.at) < MULTI_CLICK_WINDOW =>
            {
                d.clicks % 3 + 1
            }
            _ => 1,
        };
        self.mouse.last_down = Some(LastDown {
            at: now,
            row,
            column,
            clicks,
        });
        self.mouse.press = Some(Press {
            pos,
            row,
            clicks,
            dragged: false,
        });
        self.mouse.selection = match clicks {
            1 => None,
            2 => {
                let line = self.layout_line(pos.line);
                Some(Selection::new(pos, SelectMode::Word, line.as_ref()))
            }
            _ => Some(Selection::new(pos, SelectMode::Line, None)),
        };
        had_selection || clicks > 1
    }

    /// Drag with the left button: extend the selection, scrolling when the
    /// pointer is past the top or bottom edge of the transcript.
    pub(super) fn mouse_drag(&mut self, row: u16, column: u16) -> bool {
        if self.modal.is_some() {
            return false;
        }
        let Some(press) = self.mouse.press.as_mut() else {
            return false;
        };
        press.dragged = true;
        let start = press.pos;
        let Some(pos) = self.drag_target(row, column) else {
            return false;
        };
        let line = self.layout_line(pos.line);
        let sel = self
            .mouse
            .selection
            .get_or_insert_with(|| Selection::new(start, SelectMode::Char, None));
        sel.extend(pos, line.as_ref());
        true
    }

    /// The cell a drag at a screen position selects to. Past the top edge
    /// (or below the transcript while scrolled back) it scrolls one line and
    /// targets the line that scrolls in; below the last line it targets the
    /// end of the last line.
    pub(super) fn drag_target(&mut self, row: u16, column: u16) -> Option<CellPos> {
        let first = self.mouse.transcript_rows.first()?.1;
        let last = self.mouse.transcript_rows.last()?.1;
        let area = self.mouse.transcript_area;
        let col = usize::from(column.saturating_sub(area.x));
        if row < area.y {
            if first > 0 {
                self.active_scroll().up(1);
            }
            return Some(CellPos::new(first.saturating_sub(1), col));
        }
        if let Some((_, line)) = self.mouse.transcript_rows.get(usize::from(row - area.y)) {
            return Some(CellPos::new(*line, col));
        }
        if row >= area.bottom() && self.active_scroll().offset_from_bottom > 0 {
            self.active_scroll().down(1);
            let max = self.view_line_count().saturating_sub(1);
            return Some(CellPos::new((last + 1).min(max), col));
        }
        Some(CellPos::new(last, usize::MAX))
    }

    /// Left release: a press without drag is a click (expand/collapse a tool
    /// block); after a drag or a double/triple click the selection is copied.
    pub(super) fn mouse_up(&mut self, fx: &mut Vec<Effect>) -> bool {
        let Some(press) = self.mouse.press.take() else {
            return false;
        };
        if self.modal.is_some() {
            return false;
        }
        if !press.dragged && press.clicks == 1 {
            // A path (a file tool's, a link's, the agent's `show_file`
            // notice) opens its preview; any other click is the block's.
            if let Some((path, line)) = self.path_at(press.row, press.pos) {
                self.open_clicked(&path, line, fx);
                return true;
            }
            return self.click(press.row);
        }
        self.copy_selection();
        true
    }

    /// Queue the selected text for the clipboard.
    pub(super) fn copy_selection(&mut self) {
        let Some(sel) = self.mouse.selection else {
            return;
        };
        let (start, end) = sel.range();
        let lines = self.view_lines(start.line, end.line - start.line + 1);
        let rows = self.row_texts(start.line, &lines);
        let text = sel.extract_rows(start.line, &lines, &rows);
        // What was copied is what Alt+C comments on while the selection
        // shows.
        let held = self.copy_described(&text, None).map(|copy| {
            copy.commentable = true;
            copy.text.clone()
        });
        match held {
            Some(text) => self.hold_for_comment(text),
            None => self.drop_held_comment(),
        }
    }

    /// What each of `lines` (the view's laid-out lines from `first` on)
    /// is for a copy ([`selection::RowText`]): an answer's rows (found
    /// again by laying its Markdown out as the transcript does, and
    /// checked against what was drawn) leave their margin out and join
    /// their wrapped rows; any other line is copied as drawn.
    fn row_texts(&mut self, first: usize, lines: &[Line<'static>]) -> Vec<selection::RowText> {
        let width = self.mouse.transcript_area.width;
        let (ids, starts): (Vec<BlockId>, Vec<Option<usize>>) = match self.mouse.view {
            None => {
                let ids = self.transcript.visible_blocks(first, lines.len());
                let starts = ids
                    .iter()
                    .map(|id| self.transcript.start_line(*id))
                    .collect();
                (ids, starts)
            }
            Some(header) => {
                let all = self.transcript.helper_view_rows(header, width).1;
                let ids: Vec<BlockId> = all.iter().skip(first).take(lines.len()).copied().collect();
                let starts = ids
                    .iter()
                    .map(|id| all.iter().position(|b| b == id))
                    .collect();
                (ids, starts)
            }
        };
        let t = *self.theme();
        let w = usize::from(width).max(4);
        let text =
            |line: &Line<'_>| -> String { line.spans.iter().map(|s| s.content.as_ref()).collect() };
        let mut laid: Option<(BlockId, Vec<(Line<'static>, super::markdown::RowKind)>)> = None;
        let mut out = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().enumerate() {
            let (Some(id), Some(Some(start))) = (ids.get(i).copied(), starts.get(i).copied())
            else {
                out.push(selection::RowText::default());
                continue;
            };
            let Some(Block::Assistant { md }) = self.transcript.block(id) else {
                out.push(selection::RowText::default());
                continue;
            };
            if laid.as_ref().is_none_or(|(at, _)| *at != id) {
                laid = Some((id, super::render::margined_markdown(md, w, "• ", &t)));
            }
            let row = laid
                .as_ref()
                .and_then(|(_, rows)| rows.get((first + i).checked_sub(start)?))
                .filter(|(drawn, _)| text(drawn) == text(line))
                .map(|(_, kind)| selection::RowText::of(*kind, super::render::ANSWER_MARGIN));
            out.push(row.unwrap_or_default());
        }
        out
    }

    /// `/copy [N]`: copy the Nth latest assistant answer (1 = the latest).
    pub(super) fn copy_answer(&mut self, n: usize) {
        let answers: Vec<String> = self
            .transcript
            .iter()
            .rev()
            .filter_map(|(_, b)| match b {
                Block::Assistant { md } if !md.trim().is_empty() => Some(md.clone()),
                _ => None,
            })
            .take(n)
            .collect();
        match answers.get(n.saturating_sub(1)) {
            Some(text) => self.copy_text(text),
            None if answers.is_empty() => self.copy_text(""),
            None => {
                let n = answers.len();
                let (verb, plural) = if n == 1 { ("is", "") } else { ("are", "s") };
                self.transcript.push_notice(
                    NoticeLevel::Warn,
                    format!("there {verb} only {n} answer{plural} to copy"),
                );
            }
        }
    }

    /// Queue `text` (capped) for the clipboard; the runtime reports how the
    /// copy went.
    pub(super) fn copy_text(&mut self, text: &str) {
        self.copy_described(text, None);
    }

    /// [`Self::copy_text`] with what the text is, for the copy notice;
    /// the copy queued (`None`: nothing to copy).
    fn copy_described(&mut self, text: &str, what: Option<String>) -> Option<&mut QueuedCopy> {
        if text.trim().is_empty() {
            self.transcript
                .push_notice(NoticeLevel::Info, "nothing to copy");
            return None;
        }
        let (capped, truncated) = selection::cap_clipboard(text);
        self.last_copied = Some(capped.to_string());
        self.clipboard = Some(QueuedCopy {
            text: capped.to_string(),
            truncated,
            what,
            commentable: false,
        });
        self.clipboard.as_mut()
    }

    /// `/copy code [N]`: copy the Nth last code block of the answers (1 =
    /// the last), its text between the fences as the agent wrote it,
    /// parsed as the renderer parses it. A one-line block is copied
    /// without its line break (pasted into a shell it does not run); a
    /// longer one keeps its last.
    pub(super) fn copy_code(&mut self, n: usize) {
        let blocks: Vec<super::markdown::CodeText> = self
            .transcript
            .iter()
            .rev()
            .filter_map(|(_, b)| match b {
                Block::Assistant { md } => Some(super::markdown::code_blocks(md)),
                _ => None,
            })
            .flat_map(|blocks| blocks.into_iter().rev())
            .take(n)
            .collect();
        let Some(block) = blocks.get(n.saturating_sub(1)) else {
            let text = match blocks.len() {
                0 => "no code block in the answers to copy".to_string(),
                1 => "there is only 1 code block to copy".to_string(),
                k => format!("there are only {k} code blocks to copy"),
            };
            self.transcript.push_notice(NoticeLevel::Warn, text);
            return;
        };
        let body = block.text.strip_suffix('\n').unwrap_or(&block.text);
        let lines = body.split('\n').count();
        let text = if lines > 1 {
            format!("{body}\n")
        } else {
            body.to_string()
        };
        let lang = block
            .lang
            .as_ref()
            .map_or(String::new(), |lang| format!("{lang} "));
        let plural = if lines == 1 { "" } else { "s" };
        self.copy_described(
            &text,
            Some(format!("{lang}code block, {lines} line{plural}")),
        );
    }

    /// The text under the selection moved `lines` laid-out lines (the
    /// renderer keeps a scrolled-up view on its text): the selection goes
    /// with it.
    pub(crate) fn shift_selection(&mut self, lines: isize) {
        if let Some(selection) = self.mouse.selection.as_mut() {
            selection.shift(lines);
        }
    }

    /// Clear the selection and any press in progress.
    pub(super) fn clear_selection(&mut self) {
        self.mouse.selection = None;
        self.mouse.press = None;
        self.drop_held_comment();
    }

    /// Which of the lines of block `id` screen row `row` showed in the last
    /// frame (0: its first).
    fn line_in_block(&mut self, row: u16, id: BlockId) -> Option<usize> {
        let offset = row.checked_sub(self.mouse.transcript_area.y)?;
        let (_, line) = *self.mouse.transcript_rows.get(usize::from(offset))?;
        let first = match self.mouse.view {
            None => self.transcript.start_line(id)?,
            Some(header) => {
                let width = self.mouse.transcript_area.width;
                self.transcript
                    .helper_view_rows(header, width)
                    .1
                    .iter()
                    .position(|block| *block == id)?
            }
        };
        Some(line.saturating_sub(first))
    }

    /// The file a click at screen `row`, cell `pos` names, with its line:
    /// the path on the first line of a `read_file`, `write_file` or
    /// `edit_file` call, a Markdown link (or inline code) of the agent's
    /// that names a local file, or the notice of the agent's `show_file`.
    /// `None`: the click is the block's own (it folds or unfolds it).
    fn path_at(&mut self, row: u16, pos: CellPos) -> Option<(String, Option<usize>)> {
        use crate::tools::{EDIT_FILE, READ_FILE, WRITE_FILE};
        let id = self.block_at_row(row)?;
        let in_block = self.line_in_block(row, id);
        let line = self.layout_line(pos.line)?;
        match self.transcript.block(id)? {
            Block::Tool {
                tool, args, head, ..
            } if in_block == Some(0)
                && matches!(tool.as_str(), READ_FILE | WRITE_FILE | EDIT_FILE) =>
            {
                let word = selection::word_at(&line, pos.col)?;
                let path = args.get("path")?.as_str()?;
                (word.chars().count() >= 2
                    && word != head.verb
                    && head.object.contains(word.as_str()))
                .then(|| (path.to_string(), None))
            }
            block @ Block::Assistant { md } => self.link_at(block, md, in_block?, &line, pos.col),
            Block::Notice { .. } => self.sidebar.files.notice_targets.get(&id).cloned(),
            _ => None,
        }
    }

    /// The local file of the link (or inline code span) drawn at column
    /// `col` of line `in_block` of the answer `block` (Markdown `md`),
    /// whose laid-out line is `shown`: the renderer's own record of where
    /// each link went ([`super::markdown::markdown_hits`]), at the width the
    /// transcript was laid out at. A click anywhere else is the block's.
    fn link_at(
        &self,
        block: &Block,
        md: &str,
        in_block: usize,
        shown: &Line<'_>,
        col: usize,
    ) -> Option<(String, Option<usize>)> {
        let width = self.mouse.transcript_area.width;
        let t = self.theme();
        let lines = super::render::block_lines_in(block, width, t);
        // The answer's lines are the Markdown's rows, one for one from its
        // first line, its prose behind a two-column bullet or indent (code
        // rows, which hold no link, behind none); checked against what was
        // drawn (a view that lays the block out otherwise finds nothing).
        let text =
            |line: &Line<'_>| -> String { line.spans.iter().map(|s| s.content.as_ref()).collect() };
        if lines.get(in_block).map(text)? != text(shown) {
            return None;
        }
        let md_col = col.checked_sub(super::render::ANSWER_MARGIN)?;
        let w = width.max(4);
        let md_width = w - 2;
        super::markdown::markdown_hits(md, md_width, w, t)
            .into_iter()
            .find(|hit| hit.line == in_block && (hit.from..hit.to).contains(&md_col))
            .and_then(|hit| super::sidebar::files::local_target(&hit.target))
    }

    /// A left click: expand or collapse the tool block under it; the line
    /// at the bottom of the screen stays there ([`Self::keep_bottom`]).
    /// Returns whether anything changed.
    pub(super) fn click(&mut self, row: u16) -> bool {
        if self.modal.is_some() {
            return false;
        }
        let Some(id) = self.block_at_row(row) else {
            return false;
        };
        if matches!(self.transcript.block(id), Some(Block::Helper(_))) {
            return self.toggle_helper(id);
        }
        // The transcript keeps its bottom line; a helper's view keeps its
        // own scroll (its first line stays).
        if self.mouse.view.is_none() {
            self.keep_bottom(Some(id));
        }
        // A run's line opens or folds the run, not its first block.
        if let Some(line) = self.line_in_block(row, id)
            && self
                .transcript
                .toggle_run(id, line, self.mouse.view.is_some())
                .is_some()
        {
            return true;
        }
        if self.transcript.toggle_tool(id).is_some() {
            true
        } else {
            self.fold_anchor = None;
            false
        }
    }
}

/// The mouse: what the last draw put where, and the selection.
#[derive(Debug, Default)]
pub(super) struct MouseState {
    /// Screen area of the transcript as of the last draw.
    pub(super) transcript_area: Rect,
    /// The view the rows show: the transcript (`None`) or a helper's full
    /// view (its header), whose line indices are the view's own.
    pub(super) view: Option<BlockId>,
    /// Per drawn row, the block and the transcript logical line shown
    /// there, as of the last draw (hit-testing and selection).
    pub(super) transcript_rows: Vec<(BlockId, usize)>,
    /// The text selection (logical line coordinates).
    pub(super) selection: Option<Selection>,
    pub(super) press: Option<Press>,
    pub(super) last_down: Option<LastDown>,
}
