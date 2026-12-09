//! Drawing: transcript blocks, input box, status bar and modal overlay.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as BorderBlock, Borders, Clear, Paragraph};

use super::theme::Theme;

use super::checklist::{Checklist, ItemState};
use super::markdown::{
    RowKind, display_width, render_markdown_rows, sanitize, truncate_to_width, wrap_text,
};
use super::modal::draw_modal;
use super::transcript::{
    Block, BlockId, DiffView, HelperFold, HelperState, NoticeLevel, Preview, ShellState, ToolState,
    tool_line,
};
use super::{App, HistorySearch, StatusInfo};
use crate::approval::mode::PermissionMode;

/// Maximum visible input rows (visual rows: long lines wrap; the field
/// scrolls to keep the cursor's row visible).
pub const MAX_INPUT_LINES: usize = 6;
/// Columns of the input prompt prefix (`› ` / two spaces).
const INPUT_PREFIX_W: usize = 2;
/// Most lines of the helper panel under the input.
pub const MAX_PANEL_LINES: usize = 6;
/// Columns of a tool line's object kept before its outcome's text is cut.
const MIN_TOOL_OBJECT: usize = 12;
/// Maximum diff lines shown under a tool block.
const MAX_DIFF_LINES: usize = 40;
/// Braille spinner frames.
pub(crate) const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// Milliseconds per spinner frame.
pub(crate) const SPINNER_FRAME_MS: u128 = 80;
/// Status-bar segment separator.
const SEP: &str = " │ ";
/// How long a model request runs before the status bar says that the
/// queued messages wait for its reply.
pub const MODEL_WAIT_SHOWN: std::time::Duration = std::time::Duration::from_secs(5);
/// How long the busy agent can be silent (no event of its run, its
/// helpers, the classifier or a compaction) before the prompt marker stops
/// spinning and the status bar says what is being waited for.
pub const QUIET_AFTER: std::time::Duration = std::time::Duration::from_secs(20);
/// How long a silence lasts before the status bar adds that Esc
/// interrupts.
pub const LONG_QUIET: std::time::Duration = std::time::Duration::from_mins(2);
/// The waiting form of the prompt marker: a slow pulse between two glyphs.
const PULSE: [char; 2] = ['•', '·'];
/// Milliseconds per glyph of the waiting pulse.
const PULSE_FRAME_MS: u128 = 800;
/// The accent of the prompt marker (idle and spinning).
fn prompt_style(t: &Theme) -> Style {
    t.accent.add_modifier(Modifier::BOLD)
}

/// What the agent is doing, as the prompt marker and the status bar's
/// activity segment show it (both from this one reading, so the two never
/// disagree).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    /// Nothing runs.
    Idle,
    /// Busy, and events arrive: the spinner turns.
    Busy {
        /// When the busy state began (the spinner's phase).
        since: Instant,
    },
    /// Busy, and nothing arrived for [`QUIET_AFTER`] or longer.
    Quiet {
        /// When the client last heard from the agent.
        heard: Instant,
        /// What is being waited for, and for how long.
        fact: String,
        /// Whether the silence is longer than [`LONG_QUIET`] while a turn
        /// runs (Esc interrupts it).
        long: bool,
    },
}

/// `34s`, `2m 10s`, `1h 5m`.
fn fmt_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3_600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3_600, secs % 3_600 / 60),
    }
}

/// The agent's [`Activity`] at `now`, from what the status holds.
#[must_use]
pub fn activity(status: &StatusInfo, now: Instant) -> Activity {
    if !status.busy() {
        return Activity::Idle;
    }
    let since = status
        .running_since
        .or(status.compacting_since)
        .or(status.classifying_since)
        .unwrap_or(now);
    let heard = status.heard_at.unwrap_or(since).max(since);
    let silence = now.saturating_duration_since(heard);
    if silence < QUIET_AFTER {
        return Activity::Busy { since };
    }
    let for_ = |from: Instant| fmt_elapsed(now.saturating_duration_since(from));
    let fact = if let Some(asked) = status.asking_since {
        format!("waiting for your answer {}", for_(asked))
    } else if let Some(started) = status.compacting_since {
        format!("compacting {}", for_(started))
    } else if status.classifying {
        format!(
            "review by the classifier {}",
            for_(status.classifying_since.unwrap_or(heard))
        )
    } else if let Some(tool) = status.open_tools.first() {
        format!("tool {} running {}", sanitize(&tool.name), for_(tool.since))
    } else if let Some(asked) = status.model_since {
        format!("waiting for the model's reply {}", for_(asked))
    } else {
        format!("no word from the agent for {}", for_(heard))
    };
    Activity::Quiet {
        heard,
        fact,
        long: silence >= LONG_QUIET && status.running_since.is_some(),
    }
}

/// The input's prompt marker: `›` while idle, the spinner while the agent
/// is busy and heard from, the slow waiting pulse after a silence. One
/// column, so the input text never moves.
fn prompt_marker(status: &StatusInfo, now: Instant, t: &Theme) -> Span<'static> {
    match activity(status, now) {
        Activity::Idle => Span::styled("› ", prompt_style(t)),
        Activity::Busy { since } => Span::styled(
            format!("{} ", spinner_frame(Some(since), now)),
            prompt_style(t),
        ),
        Activity::Quiet { heard, .. } => {
            let phase = now.saturating_duration_since(heard).as_millis() / PULSE_FRAME_MS;
            let glyph = PULSE
                .get(phase as usize % PULSE.len())
                .copied()
                .unwrap_or('•');
            Span::styled(format!("{glyph} "), t.warn)
        }
    }
}

/// Draw the whole application.
pub fn draw(frame: &mut Frame<'_>, app: &mut App) {
    draw_at(frame, app, Instant::now());
}

/// [`draw`] with an explicit clock (for deterministic tests).
pub fn draw_at(frame: &mut Frame<'_>, app: &mut App, now: Instant) {
    let area = frame.area();
    let [body, status_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    // The side pane, when it shows, takes the right of everything but the
    // status bar ([`super::sidebar`]); the screen's width decides whether
    // it does.
    app.set_sidebar_screen(area.width);
    let (main, pane_shown) = match app.sidebar_width() {
        Some(width) => {
            let (main, divider, pane) = super::sidebar::split(body, width);
            super::sidebar::draw_pane(frame, app, divider, pane);
            (main, true)
        }
        None => {
            app.set_sidebar_frame(None);
            (body, false)
        }
    };
    // A helper's full view in place of the transcript has its own input
    // (what the user writes to that helper), or, for a helper that takes
    // no messages, a dim line saying why; the main input is not drawn.
    let view = app.helper_view();
    let in_view = view.is_some();
    // The input block has only a top border, so its inner width is the
    // area's; the prompt prefix takes two columns of each visual row.
    let wrap = usize::from(main.width)
        .saturating_sub(INPUT_PREFIX_W)
        .max(1);
    app.input.set_wrap_width(wrap);
    let input_rows = if let Some(header) = view {
        app.set_helper_wrap(header, wrap);
        helper_input_rows(app, header)
    } else if app.search().is_some() {
        1
    } else {
        app.input.layout().len().clamp(1, MAX_INPUT_LINES) as u16
    };
    // While the side pane shows, its Helper tab lists the helpers and the
    // panel under the input is not drawn.
    let panel = if pane_shown {
        Vec::new()
    } else {
        app.helper_panel()
    };
    let panel_rows = panel.len().min(MAX_PANEL_LINES) as u16;
    // The checklist comes first under the input, then the helper panel
    // (neither while the side pane shows: its Status tab has the tasks).
    let checklist_rows = app.checklist_panel().map_or(0, |list| list.rows()) as u16;
    // Plan mode's question sits directly above the input, the transcript
    // above it still in view (none in a helper's view in place).
    let t = app.theme();
    let question = match app.plan_question() {
        Some(question) if !in_view => question.lines(usize::from(main.width).max(1), now, t),
        _ => Vec::new(),
    };
    let question_rows = u16::try_from(question.len()).unwrap_or(u16::MAX);
    // The comments on selected text that wait for the next message: one
    // dim line directly above the input (a helper's view's too: they go
    // with whichever input sends next).
    let comments = app.comments_line();
    let comments_rows = u16::from(comments.is_some());
    let [
        transcript_area,
        question_area,
        comments_area,
        input_area,
        checklist_area,
        panel_area,
    ] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(question_rows),
        Constraint::Length(comments_rows),
        Constraint::Length(input_rows + 1),
        Constraint::Length(checklist_rows),
        Constraint::Length(panel_rows),
    ])
    .areas(main);

    match app.helper_view() {
        Some(header) => draw_helper_view(frame, app, header, transcript_area),
        None => draw_transcript(frame, app, transcript_area),
    }
    if !question.is_empty() {
        frame.render_widget(Paragraph::new(question), question_area);
    }
    if let Some(text) = comments {
        let text = truncate_to_width(&text, usize::from(comments_area.width));
        frame.render_widget(
            Paragraph::new(Line::styled(
                text,
                Style::default().add_modifier(Modifier::DIM),
            )),
            comments_area,
        );
    }
    if let Some(header) = view {
        draw_view_input(frame, app, header, input_area);
    } else {
        draw_input(frame, app, input_area, now);
        if app.modal.is_none() {
            draw_menu(frame, app, transcript_area, input_area);
        }
    }
    if let Some(list) = app.checklist_panel() {
        draw_checklist(frame, list, checklist_area, t);
    }
    if !panel.is_empty() {
        draw_panel(frame, app, &panel, panel_area);
    }
    // The paragraph does not wrap, so an over-long status bar is clipped.
    frame.render_widget(
        Paragraph::new(status_bar_fit_in(
            &app.status,
            now,
            usize::from(status_area.width),
            t,
        ))
        .style(Style::default().add_modifier(Modifier::REVERSED)),
        status_area,
    );
    let ignoring = app.arming.is_some_and(|arming| arming.says_ignored(now));
    if let Some(modal) = &mut app.modal {
        draw_modal(frame, area, modal, ignoring, &app.status.prices, t);
    }
}

fn draw_transcript(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let height = usize::from(area.height);
    app.set_viewport_height(height);
    let total = app.transcript.ensure_layout(area.width);
    // Something was expanded or folded: the line that was at the bottom
    // of the screen stays there.
    if let Some(anchor) = app.take_fold_anchor() {
        let bottom = app
            .transcript
            .line_span(anchor.block)
            .map(|(first, len)| first + len.saturating_sub(anchor.from_end + 1))
            .or_else(|| {
                let (first, len) = app.transcript.line_span(anchor.folded?)?;
                Some(first + len.saturating_sub(1))
            });
        if let Some(bottom) = bottom {
            app.scroll.anchor_bottom(total, bottom);
        }
    } else if let Some((block, offset)) = app.scroll.anchor()
        && let Some(first) = app.transcript.start_line(block)
    {
        // Scrolled up: the view stays on the line it is held by, wherever
        // the transcript grew or folded since; a selection stays on its
        // text.
        let top = usize::try_from(signed(first).saturating_add(offset).max(0)).unwrap_or(0);
        if let Some(was) = app.scroll.held_top()
            && was != top
        {
            app.shift_selection(signed(top) - signed(was));
        }
        app.scroll.hold_top(top);
    }
    let mut start = app.scroll.window(total, height);
    // What holds the view from the next frame on: the block its first
    // line belongs to.
    let anchor = app
        .transcript
        .visible_blocks(start, 1)
        .first()
        .copied()
        .and_then(|block| {
            let first = app.transcript.start_line(block)?;
            Some((block, signed(start) - signed(first)))
        });
    app.scroll.set_anchor(anchor);
    // The user's last message above the view stays pinned on the top row
    // ([`pinned_prompt`]); the transcript scrolls in the rows under it.
    let mut area = area;
    let mut height = height;
    if height > 2
        && let Some(text) = pinned_prompt(app, start)
    {
        let bar = Rect { height: 1, ..area };
        frame.render_widget(
            Paragraph::new(pinned_line(&text, usize::from(area.width))),
            bar,
        );
        area = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
        height -= 1;
        app.set_viewport_height(height);
        // The bar covers the first row: the lines under it stay on their
        // rows.
        start += 1;
    }
    let mut lines = app.transcript.visible_lines(start, height);
    let rows = app.transcript.visible_blocks(start, height);
    if let Some(sel) = app.selection() {
        lines = lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| sel.highlight(start + i, line))
            .collect();
    }
    app.set_transcript_rows(area, start, rows);
    frame.render_widget(Paragraph::new(lines), area);
}

/// A line index as a signed distance.
fn signed(line: usize) -> isize {
    isize::try_from(line).unwrap_or(isize::MAX)
}

/// What the pinned row starts with: it is not a line of the transcript.
const PINNED_MARK: &str = " ↑ you: ";

/// The user's own message that the view's first line belongs to, when its
/// start is scrolled out above line `first` (the view's first line were
/// no row pinned): the last message the user
/// sent before that line, on one line. `None` while its first line is on
/// screen (or nothing was sent before it), so the row is only taken when
/// it says something the screen does not.
fn pinned_prompt(app: &App, first: usize) -> Option<String> {
    app.transcript
        .iter()
        .rev()
        .filter(|(id, block)| {
            matches!(block, Block::User { .. }) && app.transcript.owner_of(*id).is_none()
        })
        .find_map(|(id, block)| {
            let at = app.transcript.start_line(id)?;
            let Block::User { text } = block else {
                return None;
            };
            (at < first).then(|| sanitize(&text.split_whitespace().collect::<Vec<_>>().join(" ")))
        })
}

/// The pinned row: a full-width reversed bar (as the status bar is, and
/// nothing in the transcript), the mark, then the message cut to fit.
fn pinned_line(text: &str, width: usize) -> Line<'static> {
    let room = width.saturating_sub(display_width(PINNED_MARK) + 1);
    let shown = truncate_to_width(text, room);
    let used = display_width(PINNED_MARK) + display_width(&shown);
    let pad = " ".repeat(width.saturating_sub(used));
    Line::from(Span::styled(
        format!("{PINNED_MARK}{shown}{pad}"),
        Style::default().add_modifier(Modifier::REVERSED | Modifier::DIM),
    ))
}

/// A helper's full view in place of the transcript: its header text as the
/// title line, then its blocks, scrolled by the view's own scroll state.
fn draw_helper_view(frame: &mut Frame<'_>, app: &mut App, header: BlockId, area: Rect) {
    let height = usize::from(area.height);
    app.set_viewport_height(height.saturating_sub(1));
    let w = usize::from(area.width).max(4);
    let t = app.theme();
    let title = match app.transcript.block(header) {
        Some(Block::Helper(fold)) => {
            let esc = if fold.state.is_running() {
                "  Esc back · Ctrl-C stop"
            } else {
                "  Esc back"
            };
            helper_line(fold, &fold.view_status_text(), w, "◂ ", esc, t)
        }
        _ => Line::default(),
    };
    // Ctrl-C asked whether to stop the helper: the question under its view.
    let question = stop_question_lines(
        app.stop_confirmation_at(super::helpers::StopAt::InPlace),
        w,
        t,
    );
    let (body, blocks) = app.transcript.helper_view_rows(header, area.width);
    let body_height = height.saturating_sub(1 + question.len());
    let start = app
        .helper_view_scroll()
        .map_or(0, |scroll| scroll.window(body.len(), body_height));
    // The rows under the title are the view's lines: a click, a drag and
    // the selection reach them as they reach the transcript's.
    let rows: Vec<BlockId> = blocks.into_iter().skip(start).take(body_height).collect();
    let body_area = Rect {
        y: area.y.saturating_add(1),
        height: u16::try_from(rows.len()).unwrap_or(u16::MAX),
        ..area
    };
    app.set_view_rows(body_area, start, rows, Some(header));
    let mut lines = Vec::with_capacity(height);
    lines.push(title.patch_style(Modifier::REVERSED));
    let selection = app.selection().copied();
    lines.extend(
        body.into_iter()
            .skip(start)
            .take(body_height)
            .enumerate()
            .map(|(i, line)| match &selection {
                Some(sel) => sel.highlight(start + i, line),
                None => line,
            }),
    );
    let shown = lines.len();
    lines.extend(std::iter::repeat_n(
        Line::default(),
        (1 + body_height).saturating_sub(shown),
    ));
    lines.extend(question);
    frame.render_widget(Paragraph::new(lines), area);
}

/// A full view's stop question (Ctrl-C asked it) as the lines under the
/// view, `w` wide, with its keys; none when nothing is asked.
pub(super) fn stop_question_lines(
    question: Option<String>,
    w: usize,
    t: &Theme,
) -> Vec<Line<'static>> {
    let Some(question) = question else {
        return Vec::new();
    };
    let style = t.warn;
    let mut lines: Vec<Line<'static>> = wrap_text(&question, w)
        .into_iter()
        .map(|line| Line::styled(line, style))
        .collect();
    lines.push(Line::styled(
        truncate_to_width("y stop it · n, Esc or Ctrl-C keep it running", w),
        style.add_modifier(Modifier::BOLD),
    ));
    lines
}

/// The rows of the input of the helper `header`'s view: its draft's
/// visual rows (at most [`MAX_INPUT_LINES`], one when empty), or the one
/// dim line of a helper that takes no messages.
pub(super) fn helper_input_rows(app: &App, header: BlockId) -> u16 {
    match app.helper_input_state(header) {
        super::helpers::HelperInputState::Open => app.helper_draft(header).map_or(1, |draft| {
            draft.layout().len().clamp(1, MAX_INPUT_LINES) as u16
        }),
        super::helpers::HelperInputState::Closed(_) => 1,
    }
}

/// The input of the helper `header`'s view as lines at most `rows` high
/// (its draft after the `› ` prompt, the rows around the cursor; empty, a
/// dim line saying where Enter sends), and where its cursor is in them
/// (column, row); a helper that takes no messages: its dim line, no
/// cursor.
pub(super) fn helper_input_lines(
    app: &App,
    header: BlockId,
    rows: usize,
    t: &Theme,
) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let label = match app.transcript.block(header) {
        Some(Block::Helper(fold)) => fold.label.clone(),
        _ => String::new(),
    };
    if let super::helpers::HelperInputState::Closed(why) = app.helper_input_state(header) {
        return (vec![Line::styled(why, dim)], None);
    }
    let prompt = Span::styled("› ", prompt_style(t));
    let Some(draft) = app.helper_draft(header).filter(|draft| !draft.is_empty()) else {
        let hint = format!("write to {label} directly (Enter sends)");
        return (
            vec![Line::from(vec![prompt, Span::styled(sanitize(&hint), dim)])],
            Some((INPUT_PREFIX_W, 0)),
        );
    };
    let layout = draft.layout();
    let (cursor_row, cursor_col) = draft.cursor_visual(&layout);
    let rows = rows.max(1);
    let first = cursor_row.saturating_sub(rows - 1);
    let text = draft.lines();
    let lines = layout
        .rows()
        .iter()
        .skip(first)
        .take(rows)
        .map(|vr| {
            let raw: String = text
                .get(vr.line)
                .map(|l| l.chars().skip(vr.start).take(vr.end - vr.start).collect())
                .unwrap_or_default();
            let lead = if vr.line == 0 && vr.start == 0 {
                prompt.clone()
            } else {
                Span::raw("  ")
            };
            let mut spans = vec![lead];
            spans.extend(input_spans(&raw, draft.chips(), t));
            Line::from(spans)
        })
        .collect();
    (
        lines,
        Some((INPUT_PREFIX_W + cursor_col, cursor_row - first)),
    )
}

/// The input under a helper's full view in place of the transcript: the
/// top border, its title naming the keys (and that the main draft waits),
/// the unread count on the right as the input's; under it the helper's
/// own input ([`helper_input_lines`]), the cursor in it.
fn draw_view_input(frame: &mut Frame<'_>, app: &App, header: BlockId, area: Rect) {
    let t = app.theme();
    let (running, label) = match app.transcript.block(header) {
        Some(Block::Helper(fold)) => (fold.state.is_running(), fold.label.clone()),
        _ => (false, String::new()),
    };
    let open = app.helper_input_state(header) == super::helpers::HelperInputState::Open;
    // The most needed first: a narrow terminal clips the end.
    let stop = if running { " · Ctrl-C stops it" } else { "" };
    let draft = if app.input.is_empty() {
        ""
    } else {
        " · your draft is kept"
    };
    let title = if open {
        format!(
            " Enter sends to {label} · Esc back{stop}{draft} · PgUp/PgDn scroll · Ctrl+↑/↓ next helper "
        )
    } else {
        format!(" Esc/Enter back{stop}{draft} · PgUp/PgDn scroll · Ctrl+↑/↓ next helper ")
    };
    let mut block = BorderBlock::default()
        .borders(Borders::TOP)
        .border_style(t.faint)
        .title(title);
    let unread = app.unread_below();
    if unread > 0 {
        block = block.title(
            Line::from(Span::styled(
                format!(
                    " ↓ {} · End to follow ",
                    crate::text::count(unread, "new line")
                ),
                t.warn,
            ))
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (lines, cursor) = helper_input_lines(app, header, usize::from(inner.height), t);
    frame.render_widget(Paragraph::new(lines), inner);
    if let Some((col, row)) = cursor
        && app.modal.is_none()
        && inner.height > 0
    {
        let x = u16::try_from(usize::from(inner.x) + col).unwrap_or(u16::MAX);
        let y = inner.y + u16::try_from(row).unwrap_or(0);
        frame.set_cursor_position(Position::new(
            x.min(inner.right().saturating_sub(1)),
            y.min(inner.bottom().saturating_sub(1)),
        ));
    }
}

/// The helper panel under the input: one line per helper, indented by
/// nesting depth, the selected one reversed, one that ended dim with its
/// ending; past [`MAX_PANEL_LINES`] helpers a window around the selection
/// and a line saying what it hides ([`panel_more`]).
fn draw_panel(frame: &mut Frame<'_>, app: &App, panel: &[BlockId], area: Rect) {
    let w = usize::from(area.width).max(4);
    let selected = app
        .panel_selection()
        .and_then(|id| panel.iter().position(|p| *p == id));
    let (first, shown, more) = panel_window(panel.len(), selected);
    let mut lines: Vec<Line<'static>> = panel
        .iter()
        .enumerate()
        .skip(first)
        .take(shown)
        .filter_map(|(i, id)| panel_row(app, *id, w, selected == Some(i)))
        .collect();
    if more > 0 {
        let running = |range: &[BlockId]| {
            range
                .iter()
                .filter(|id| {
                    matches!(app.transcript.block(**id), Some(Block::Helper(fold)) if fold.state.is_running())
                })
                .count()
        };
        let (above, rest) = panel.split_at(first.min(panel.len()));
        let below = rest.get(shown..).unwrap_or_default();
        let hidden_running = running(above) + running(below);
        lines.push(Line::styled(
            truncate_to_width(&panel_more(above.len(), below.len(), hidden_running), w),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// One helper's row of the panel and of the side pane's Helper tab list,
/// cut to `w`: indented by its depth, what it is doing; dim once it
/// ended, reversed when `selected`. `None`: `id` is no helper's header.
pub(super) fn panel_row(app: &App, id: BlockId, w: usize, selected: bool) -> Option<Line<'static>> {
    let Some(Block::Helper(fold)) = app.transcript.block(id) else {
        return None;
    };
    let indent = "  ".repeat(fold.depth);
    let mut line = helper_line(fold, &fold.panel_status_text(), w, &indent, "", app.theme());
    if !app.transcript.helper_live(fold) {
        line = line.patch_style(Modifier::DIM);
    }
    Some(if selected {
        line.patch_style(Modifier::REVERSED)
    } else {
        line
    })
}

/// The panel's line for the helpers its window hides: `above` before it,
/// `below` after it, `running` of them running (`  … and 4 more (1
/// running) · 1 above · 3 below`).
#[must_use]
pub fn panel_more(above: usize, below: usize, running: usize) -> String {
    let mut text = format!("  … and {} more", above + below);
    if running > 0 {
        text.push_str(&format!(" ({running} running)"));
    }
    if above > 0 {
        text.push_str(&format!(" · {above} above"));
    }
    if below > 0 && above > 0 {
        text.push_str(&format!(" · {below} below"));
    }
    text
}

/// The task checklist under the input: `… and N more` for the older
/// items it leaves out, then one line per item, newest-updated last, its
/// box saying pending (`☐`), in progress (`◐`) or done (`☑`).
fn draw_checklist(frame: &mut Frame<'_>, list: &Checklist, area: Rect, t: &Theme) {
    let w = usize::from(area.width).max(4);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let (items, more) = list.window();
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(items.len() + 1);
    if more > 0 {
        lines.push(Line::styled(format!("  … and {more} more"), dim));
    }
    lines.extend(items.iter().map(|item| checklist_line(item, w, t)));
    frame.render_widget(Paragraph::new(lines), area);
}

/// One checklist item as the panel and the side pane draw it: its box
/// and its text, cut to `w`; in progress bold in the warning role, done
/// dim.
pub(super) fn checklist_line(
    item: &super::checklist::ChecklistItem,
    w: usize,
    t: &Theme,
) -> Line<'static> {
    let text = truncate_to_width(
        &format!("  {} {}", item.state.glyph(), sanitize(&item.text)),
        w,
    );
    let style = match item.state {
        ItemState::Pending => Style::default(),
        ItemState::InProgress => t.warn.add_modifier(Modifier::BOLD),
        ItemState::Done => Style::default().add_modifier(Modifier::DIM),
    };
    Line::styled(text, style)
}

/// Which panel entries are drawn for `len` helpers with the entry
/// `selected`: `(first, count, more)`. Up to [`MAX_PANEL_LINES`] helpers
/// all show; beyond that one line fewer, around the selection, and a line
/// saying how many more there are.
pub fn panel_window(len: usize, selected: Option<usize>) -> (usize, usize, usize) {
    if len <= MAX_PANEL_LINES {
        return (0, len, 0);
    }
    let shown = MAX_PANEL_LINES - 1;
    let first = selected
        .unwrap_or(0)
        .saturating_sub(shown - 1)
        .min(len - shown);
    (first, shown, len - shown)
}

/// The completion menu: up to [`super::complete::MAX_ROWS`] rows over the
/// bottom of the transcript, right above the input, the highlighted row
/// reversed. Each row is `label — detail`, cut to the width.
fn draw_menu(frame: &mut Frame<'_>, app: &App, transcript: Rect, input: Rect) {
    let Some(menu) = app.menu() else {
        return;
    };
    let (first, shown) = menu.window();
    let height = u16::try_from(shown)
        .unwrap_or(u16::MAX)
        .min(transcript.height);
    if height == 0 {
        return;
    }
    let area = Rect {
        x: input.x,
        y: input.y.saturating_sub(height),
        width: input.width,
        height,
    };
    let w = usize::from(area.width);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let lines: Vec<Line<'static>> = menu
        .items
        .iter()
        .enumerate()
        .skip(first)
        .take(usize::from(height))
        .map(|(i, item)| {
            let label = truncate_to_width(&format!(" {}", sanitize(&item.label)), w);
            let room = w.saturating_sub(display_width(&label));
            let detail = if item.detail.is_empty() || room < 4 {
                String::new()
            } else {
                truncate_to_width(&format!(" — {}", sanitize(&item.detail)), room)
            };
            let pad = " ".repeat(w.saturating_sub(display_width(&label) + display_width(&detail)));
            if i == menu.selected {
                Line::from(format!("{label}{detail}{pad}"))
                    .style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                Line::from(vec![
                    Span::styled(label, app.theme().accent),
                    Span::styled(detail, dim),
                    Span::raw(pad),
                ])
            }
        })
        .collect();
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines), area);
}

/// What the input's title line names: the one hint that applies first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputHint {
    /// Ctrl-C again quits.
    QuitCtrlC,
    /// Ctrl-D again quits although work is in flight.
    QuitBusy,
    /// Ctrl-D again quits.
    QuitAgain,
    /// Esc again clears the input.
    ClearInput,
    /// A Ctrl-X chord waits for its second key.
    Chord,
    /// The side pane has the focus: its keys.
    Pane,
    /// The history search's keys.
    Search,
    /// The completion menu's keys.
    Menu,
    /// `!` shell mode.
    Shell,
    /// A helper is selected in the panel.
    PanelSelection,
    /// Queued messages can be taken back.
    TakeBack,
    /// A turn runs.
    Running,
    /// A stashed prompt can be restored.
    Stash,
    /// The idle keys (and the checklist's).
    Keys,
    /// The helper panel's keys.
    PickHelper,
    /// Nothing to say.
    Nothing,
}

/// What decides the input's hint.
#[derive(Debug, Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)]
struct HintFacts {
    quit_armed: bool,
    quit_confirm: bool,
    busy: bool,
    esc_clear: bool,
    chord: bool,
    pane: bool,
    search: bool,
    menu: bool,
    shell: bool,
    panel_selected: bool,
    input_empty: bool,
    take_back: bool,
    running: bool,
    stash: bool,
    helpers: bool,
}

impl InputHint {
    /// The hint `facts` call for: the first that applies, in this order
    /// (the priority).
    fn of(facts: &HintFacts) -> Self {
        let f = facts;
        [
            (f.quit_armed, Self::QuitCtrlC),
            (f.quit_confirm && f.busy, Self::QuitBusy),
            (f.quit_confirm, Self::QuitAgain),
            (f.esc_clear, Self::ClearInput),
            (f.chord, Self::Chord),
            (f.pane, Self::Pane),
            (f.search, Self::Search),
            (f.menu, Self::Menu),
            (f.shell, Self::Shell),
            (f.panel_selected, Self::PanelSelection),
            (f.input_empty && f.take_back, Self::TakeBack),
            (f.running, Self::Running),
            (f.input_empty && f.stash, Self::Stash),
            (!f.helpers && f.input_empty, Self::Keys),
            (f.helpers, Self::PickHelper),
        ]
        .into_iter()
        .find_map(|(applies, hint)| applies.then_some(hint))
        .unwrap_or(Self::Nothing)
    }
}

fn draw_input(frame: &mut Frame<'_>, app: &App, area: Rect, now: Instant) {
    // The helper panel's keys are named here, like every other key, while
    // the panel lists something and nothing in it is selected yet.
    let helpers = if app.helper_panel().is_empty() {
        ""
    } else {
        " · Ctrl+↑/↓ pick a helper"
    };
    // Attached, quitting may stop the daemon; /detach keeps it.
    let quit = if app.status.reached_daemon() {
        "quit (/detach keeps the agent)"
    } else {
        "quit"
    };
    let facts = HintFacts {
        quit_armed: app.quit_armed(now),
        quit_confirm: app.quit_confirm_armed(now),
        busy: app.quit_is_busy(),
        esc_clear: app.esc_clear_armed(now),
        chord: app.chord_pending(now),
        pane: app.sidebar_focused(),
        search: app.search().is_some(),
        menu: app.menu().is_some(),
        shell: app.shell_mode(),
        panel_selected: app.panel_selection().is_some(),
        input_empty: app.input.is_empty(),
        take_back: app.can_take_back(),
        running: app.is_running(),
        stash: app.input.has_stash(),
        helpers: !helpers.is_empty(),
    };
    let title: String = match InputHint::of(&facts) {
        InputHint::QuitCtrlC => format!(" press Ctrl-C again to {quit} "),
        InputHint::QuitBusy => format!(" press Ctrl-D (or /quit) again to {quit} anyway "),
        InputHint::QuitAgain => format!(" Ctrl-D again to {quit} "),
        InputHint::ClearInput => " Esc again to clear the input (saved to history) ".into(),
        InputHint::Chord => " C-x- · C-s send now · C-e edit in $EDITOR ".into(),
        InputHint::Pane if app.helper_list_shown() => {
            " helpers: ↑/↓ choose · Enter opens · ←/→ tab · Esc returns here ".into()
        }
        InputHint::Pane if app.sidebar.tab == super::sidebar::PaneTab::Helper => {
            " helper: ↑/↓ PgUp/PgDn scroll · ←/→ tab · Esc back to the list ".into()
        }
        InputHint::Pane => {
            " side pane: ↑/↓ PgUp/PgDn scroll · ←/→ tab · Esc or typing returns here ".into()
        }
        InputHint::Search => " Ctrl-R older · Enter accept · Esc cancel ".into(),
        InputHint::Menu => " Tab completes · ↑/↓ choose · Esc closes the menu ".into(),
        InputHint::Shell => app.shell_mode_hint().into(),
        InputHint::PanelSelection => {
            " Enter opens the helper (empty input; with text Enter sends) · Esc deselects ".into()
        }
        InputHint::TakeBack => format!(
            " ↑ takes back queued · Ctrl-X Ctrl-S sends now{helpers} · Esc interrupts (queued go next) "
        ),
        InputHint::Running => format!(
            " Enter queues · Ctrl-X Ctrl-S interrupts and sends{helpers} · Esc/Ctrl-C interrupts "
        ),
        InputHint::Stash => format!(" Ctrl-S restores the stashed prompt{helpers} "),
        // No tasks, or the side pane's Status tab has them: Ctrl+T shows
        // nothing here.
        InputHint::Keys if app.checklist().is_empty() || app.sidebar_shown() => {
            " ? keys · Shift+Tab mode ".into()
        }
        InputHint::Keys if app.checklist_panel().is_some() => {
            " ? keys · Shift+Tab mode · Ctrl+T hides the tasks ".into()
        }
        InputHint::Keys => " ? keys · Shift+Tab mode · Ctrl+T shows the tasks ".into(),
        InputHint::PickHelper => " Ctrl+↑/↓ pick a helper · Enter opens it ".into(),
        InputHint::Nothing => String::new(),
    };
    let t = app.theme();
    let mut block = BorderBlock::default()
        .borders(Borders::TOP)
        .border_style(t.faint)
        .title(title);
    // Scrolled up while output arrives: how much is below, and the way
    // back to following it.
    let unread = app.unread_below();
    if unread > 0 {
        block = block.title(
            Line::from(Span::styled(
                format!(
                    " ↓ {} · {} to follow ",
                    crate::text::count(unread, "new line"),
                    if app.input.is_empty() {
                        "End"
                    } else {
                        "Ctrl+End"
                    }
                ),
                t.warn,
            ))
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if let Some((search, corpus)) = app.search() {
        let (line, cursor_col) = search_line(search, corpus, usize::from(inner.width), t);
        frame.render_widget(Paragraph::new(line), inner);
        if app.modal.is_none() {
            let x = inner.x + cursor_col.min(usize::from(u16::MAX)) as u16;
            frame.set_cursor_position(Position::new(
                x.min(inner.right().saturating_sub(1)),
                inner.y,
            ));
        }
        return;
    }

    let layout = app.input.layout();
    let (cursor_vrow, cursor_vcol) = app.input.cursor_visual(&layout);
    let rows = usize::from(inner.height).max(1);
    let first = cursor_vrow.saturating_sub(rows - 1);

    let marker = prompt_marker(&app.status, now, t);
    let input_lines = app.input.lines();
    let lines: Vec<Line<'static>> = layout
        .rows()
        .iter()
        .skip(first)
        .take(rows)
        .map(|vr| {
            let raw: String = input_lines
                .get(vr.line)
                .map(|l| l.chars().skip(vr.start).take(vr.end - vr.start).collect())
                .unwrap_or_default();
            let prefix = if vr.line == 0 && vr.start == 0 {
                marker.clone()
            } else {
                Span::raw("  ")
            };
            let mut spans = vec![prefix];
            spans.extend(input_spans(&raw, app.input.chips(), t));
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);

    if app.modal.is_none() {
        let x = usize::from(inner.x) + INPUT_PREFIX_W + cursor_vcol;
        let x = u16::try_from(x).unwrap_or(u16::MAX);
        let y = inner.y + u16::try_from(cursor_vrow - first).unwrap_or(0);
        frame.set_cursor_position(Position::new(x.min(inner.right().saturating_sub(1)), y));
    }
}

/// One visual row of the input as spans: its text sanitized, each
/// pasted-text chip as its label ([`super::paste`]), set apart.
fn input_spans(raw: &str, chips: &super::paste::Chips, t: &Theme) -> Vec<Span<'static>> {
    let chip_style = t.agent.add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    let mut text = String::new();
    for ch in raw.chars() {
        match chips.label(ch) {
            Some(label) => {
                if !text.is_empty() {
                    spans.push(Span::raw(sanitize(&std::mem::take(&mut text))));
                }
                spans.push(Span::styled(label, chip_style));
            }
            None => text.push(ch),
        }
    }
    if !text.is_empty() {
        spans.push(Span::raw(sanitize(&text)));
    }
    spans
}

/// Flatten an entry for one-line display (newlines shown as `⏎`).
fn flatten(s: &str) -> String {
    sanitize(s).replace('\n', "⏎")
}

/// The reverse-search prompt line, `(reverse-i-search)`query': match`, with the
/// matched substring highlighted, and the cursor column (end of the query).
pub fn search_line(
    search: &HistorySearch,
    corpus: &[String],
    width: usize,
    t: &Theme,
) -> (Line<'static>, usize) {
    let label = if search.failing() {
        "(failing reverse-i-search)`"
    } else {
        "(reverse-i-search)`"
    };
    let query = flatten(&search.query);
    let cursor_col = display_width(label) + display_width(&query);
    let head = format!("{label}{query}': ");
    let label_style = t.accent;
    let mut spans = vec![Span::styled(head.clone(), label_style)];
    let avail = width.saturating_sub(display_width(&head));
    if let Some(entry) = search.current(corpus)
        && avail > 0
    {
        let range = super::search::find_smart_case(entry, &search.query).unwrap_or(0..0);
        let before = flatten(entry.get(..range.start).unwrap_or(""));
        let mid = flatten(entry.get(range.clone()).unwrap_or(""));
        let after = flatten(entry.get(range.end..).unwrap_or(""));
        // Keep the match visible: elide the start of `before` when it is too long.
        let mid_w = display_width(&mid).min(avail);
        let before_room = avail - mid_w;
        let before = if display_width(&before) > before_room {
            if before_room == 0 {
                String::new()
            } else {
                let keep = before_room - 1;
                let skip = display_width(&before) - keep;
                format!("…{}", skip_columns(&before, skip))
            }
        } else {
            before
        };
        let mid = truncate_to_width(&mid, avail.saturating_sub(display_width(&before)));
        let after = truncate_to_width(
            &after,
            avail.saturating_sub(display_width(&before) + display_width(&mid)),
        );
        spans.push(Span::raw(before));
        spans.push(Span::styled(mid, t.highlight.add_modifier(Modifier::BOLD)));
        spans.push(Span::raw(after));
    }
    (Line::from(spans), cursor_col)
}

fn skip_columns(s: &str, cols: usize) -> String {
    let mut skipped = 0;
    let mut out = String::new();
    for ch in s.chars() {
        if skipped < cols {
            skipped += display_width(ch.encode_utf8(&mut [0; 4]));
            continue;
        }
        out.push(ch);
    }
    out
}

/// Compact token count: `950`, `12.3k`, `1.2M`.
pub fn fmt_tokens(n: u64) -> String {
    crate::text::tokens_with(n, true)
}

pub(crate) use crate::text::tokens as fmt_ctx_tokens;

/// Context-gauge level at which the segment turns yellow (percent).
pub const CONTEXT_WARN_PERCENT: u64 = 70;
/// Context-gauge level at which the segment turns red (percent).
pub const CONTEXT_CRITICAL_PERCENT: u64 = 90;

/// The context-gauge segment: `ctx 42% (84k/200k)` (with `~` when estimated),
/// `ctx 84k` when the window is unknown, `None` when usage is unknown.
pub fn context_segment(status: &StatusInfo, t: &Theme) -> Option<Span<'static>> {
    let used = status.context_used?;
    let approx = if status.context_approx || status.window_approx {
        "~"
    } else {
        ""
    };
    let Some(window) = status.context_window.filter(|w| *w > 0) else {
        return Some(Span::raw(format!("ctx {approx}{}", fmt_ctx_tokens(used))));
    };
    let percent = used.saturating_mul(100) / window;
    let style = if percent >= CONTEXT_CRITICAL_PERCENT {
        t.error.add_modifier(Modifier::BOLD)
    } else if percent >= CONTEXT_WARN_PERCENT {
        t.warn
    } else {
        Style::default()
    };
    Some(Span::styled(
        format!(
            "ctx {approx}{percent}% ({}/{})",
            fmt_ctx_tokens(used),
            fmt_ctx_tokens(window)
        ),
        style,
    ))
}

/// Spinner glyph for the elapsed time since `since` (first frame when `None`).
fn spinner_frame(since: Option<Instant>, now: Instant) -> char {
    let elapsed = since.map_or(0, |s| now.saturating_duration_since(s).as_millis());
    SPINNER
        .get((elapsed / SPINNER_FRAME_MS) as usize % SPINNER.len())
        .copied()
        .unwrap_or('⠋')
}

/// The permission-mode segment: `manual`, `accept edits`, `plan`, or
/// `auto (deny c/cm, t/tm)` (`auto: PAUSED (…)` on yellow while paused).
fn mode_segment(status: &StatusInfo, theme: &Theme) -> Option<Span<'static>> {
    let mode = status.mode?;
    let crate::approval::desk::Denials {
        consecutive: c,
        consecutive_limit: cm,
        total: t,
        total_limit: tm,
    } = status.denials;
    Some(match mode {
        PermissionMode::Auto if status.auto_paused => Span::styled(
            format!("auto: PAUSED (deny {c}/{cm}, {t}/{tm})"),
            theme
                .highlight
                .add_modifier(Modifier::BOLD)
                .remove_modifier(Modifier::REVERSED),
        ),
        PermissionMode::Auto => Span::raw(format!("auto (deny {c}/{cm}, {t}/{tm})")),
        PermissionMode::Plan => {
            Span::styled(mode.label(), Style::default().add_modifier(Modifier::BOLD))
        }
        PermissionMode::Manual | PermissionMode::AcceptEdits => Span::raw(mode.label()),
    })
}

/// The status bar's activity segments: while events arrive, the spinner
/// with what runs (`⠋ compacting… 4s`, `⠋ classifying…`, `⠋ running 12s`);
/// after a silence one segment in the waiting colour saying what is waited
/// for (`• waiting for the model's reply 34s`), with `· Esc interrupts`
/// after a long one.
fn activity_segments(
    status: &StatusInfo,
    activity: &Activity,
    now: Instant,
    t: &Theme,
) -> Vec<Span<'static>> {
    let mut segs = Vec::new();
    match activity {
        Activity::Idle => {}
        Activity::Quiet { fact, long, .. } => {
            let marker = prompt_marker(status, now, t).content.trim_end().to_string();
            let hint = if *long { " · Esc interrupts" } else { "" };
            segs.push(Span::styled(
                format!("{marker} {fact}{hint}"),
                t.warn.add_modifier(Modifier::BOLD),
            ));
        }
        Activity::Busy { .. } => {
            if let Some(since) = status.compacting_since {
                let frame = spinner_frame(Some(since), now);
                segs.push(Span::styled(
                    format!(
                        "{frame} compacting… {}s",
                        now.saturating_duration_since(since).as_secs()
                    ),
                    t.agent,
                ));
            }
            if status.classifying {
                let frame = spinner_frame(status.running_since, now);
                segs.push(Span::styled(format!("{frame} classifying…"), t.agent));
            }
            if let Some(since) = status.running_since {
                let elapsed = now.saturating_duration_since(since);
                let frame = spinner_frame(Some(since), now);
                segs.push(Span::styled(
                    format!("{frame} running {}s", elapsed.as_secs()),
                    prompt_style(t),
                ));
            }
        }
    }
    segs
}

/// How the queued segment names Ctrl-X Ctrl-S while one of the user's
/// messages waits for the running turn: in full, short, or not at all
/// (the bar is `width` cells wide and clipped at its end).
const SEND_NOW_HINTS: [&str; 3] = [
    " · Ctrl-X Ctrl-S interrupts and sends",
    " · C-x C-s sends",
    "",
];

/// [`status_bar`] for a bar `width` cells wide in theme `t`: the
/// send-now hint as long as it fits, shortened, or left out.
pub fn status_bar_fit_in(
    status: &StatusInfo,
    now: Instant,
    width: usize,
    t: &Theme,
) -> Line<'static> {
    let mut line = Line::default();
    for hint in SEND_NOW_HINTS {
        line = status_bar_with(status, now, hint, t);
        if line.width() <= width {
            break;
        }
    }
    line
}

/// [`status_bar_fit_in`] in the `terminal` theme.
#[cfg(any(test, feature = "test-support"))]
pub fn status_bar_fit(status: &StatusInfo, now: Instant, width: usize) -> Line<'static> {
    status_bar_fit_in(status, now, width, &super::theme::TERMINAL)
}

/// The styled status bar (drawn on a reversed background), with the
/// send-now hint in full, in the `terminal` theme.
#[cfg(any(test, feature = "test-support"))]
pub fn status_bar(status: &StatusInfo, now: Instant) -> Line<'static> {
    status_bar_with(status, now, SEND_NOW_HINTS[0], &super::theme::TERMINAL)
}

fn status_bar_with(status: &StatusInfo, now: Instant, send_now: &str, t: &Theme) -> Line<'static> {
    // What the agent is doing leads, so that a narrow terminal, which
    // clips the bar's end, cuts it last.
    let activity = activity(status, now);
    let mut segs: Vec<Span<'static>> = activity_segments(status, &activity, now, t);
    // The connection only when it is not the normal attachment; the
    // daemon's address, the agent and the conversation are `/status`'s.
    if let Some(segment) = status.connection.as_ref().and_then(|c| c.segment(now)) {
        segs.push(Span::styled(
            segment,
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    if !status.endpoint.is_empty() || !status.model.is_empty() {
        segs.push(Span::raw(format!("{}/{}", status.endpoint, status.model)));
    }
    segs.push(Span::raw(format!(
        "↑{} ↓{}",
        fmt_tokens(status.input_tokens),
        fmt_tokens(status.output_tokens)
    )));
    segs.extend(crate::cost::cost_segment_text(&status.cost, &status.prices).map(Span::raw));
    segs.extend(context_segment(status, t));
    segs.extend(mode_segment(status, t));
    if let Some((done, total)) = status.check {
        segs.push(Span::styled(
            format!("classifier check {done}/{total}"),
            t.agent,
        ));
    }
    if let Some(since) = status.btw_since {
        segs.push(Span::styled(
            format!(
                "btw: asking… {}s (Esc cancels)",
                now.saturating_duration_since(since).as_secs()
            ),
            t.agent,
        ));
    }
    if status.queued > 0 {
        // A queued message joins once the model's reply is in: a long wait
        // says so, and for how long (unless the activity segment says what
        // is waited for already).
        let waiting = status
            .model_since
            .map(|since| now.saturating_duration_since(since))
            .filter(|waited| *waited >= MODEL_WAIT_SHOWN)
            .filter(|_| !matches!(activity, Activity::Quiet { .. }));
        // While one of the user's messages waits, how to push it.
        let hint = if status.send_now { send_now } else { "" };
        segs.push(Span::raw(match waiting {
            Some(waited) => format!(
                "queued {}, waiting for the model's reply ({}s){hint}",
                status.queued,
                waited.as_secs()
            ),
            None => format!("queued {}{hint}", status.queued),
        }));
    }
    if status.helpers > 0 {
        segs.push(Span::styled(
            crate::text::count(status.helpers, "helper"),
            t.agent,
        ));
    }
    if status.helpers > 0 || status.helper_panel {
        segs.push(Span::raw("ctrl+↓ helpers"));
    }
    let mut spans = Vec::with_capacity(segs.len() * 2 + 1);
    spans.push(Span::raw(" "));
    for (i, seg) in segs.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(SEP));
        }
        spans.push(seg);
    }
    // The bar's one boundary to the screen: an endpoint's or a model's
    // name (an endpoint's listing) holds no bidirectional control there.
    let mut line = Line::from(spans);
    super::markdown::line_without_bidi(&mut line);
    line
}

/// The status-bar text (unstyled [`status_bar`]).
#[cfg(any(test, feature = "test-support"))]
pub fn status_line(status: &StatusInfo, now: Instant) -> String {
    status_bar(status, now)
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect()
}

/// Style for one line of a unified diff.
pub fn diff_line_style(line: &str, t: &Theme) -> Style {
    let dim = Style::default().add_modifier(Modifier::DIM);
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
        dim.add_modifier(Modifier::BOLD)
    } else if line.starts_with("@@") {
        dim.patch(t.accent)
    } else if line.starts_with('+') {
        t.ok
    } else if line.starts_with('-') {
        t.error
    } else if line.starts_with('\\') || line.starts_with("index ") {
        dim
    } else {
        Style::default()
    }
}

fn prefixed(
    text: &str,
    width: usize,
    first: &str,
    rest: &str,
    style: Style,
    out: &mut Vec<Line<'static>>,
) {
    let prefix_w = display_width(first).max(display_width(rest));
    for (i, l) in wrap_text(text, width.saturating_sub(prefix_w))
        .into_iter()
        .enumerate()
    {
        let p = if i == 0 { first } else { rest };
        out.push(Line::from(vec![
            Span::styled(p.to_string(), style),
            Span::styled(l, style),
        ]));
    }
}

/// How the `terminal` theme draws the user's own message: a grey band
/// (256-colour palette) with bright bold text, both colours set so the
/// band reads on dark and light terminal themes alike (the theme's
/// `user_band`).
#[cfg(any(test, feature = "test-support"))]
pub const USER_BAND: Style = super::theme::TERMINAL.user_band;

/// Lay out one block at `width` (including a trailing spacer line) in
/// theme `t`. The transcript's one boundary to the screen: the
/// bidirectional controls of every span are replaced here
/// ([`super::markdown::without_bidi`]), so a diff's path, a peer's name or
/// a triggered run's label the agent chose cannot reorder what the
/// terminal shows.
pub fn block_lines_in(block: &Block, width: u16, t: &Theme) -> Vec<Line<'static>> {
    super::markdown::without_bidi(block_lines_raw(block, width, t))
}

/// [`block_lines_in`] in the `terminal` theme.
#[cfg(any(test, feature = "test-support"))]
pub fn block_lines(block: &Block, width: u16) -> Vec<Line<'static>> {
    block_lines_in(block, width, &super::theme::TERMINAL)
}

fn block_lines_raw(block: &Block, width: u16, t: &Theme) -> Vec<Line<'static>> {
    let w = usize::from(width).max(4);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mut out = Vec::new();
    // A model's text that is only whitespace (some models send a line
    // break before each tool call) takes no line: neither a bare bullet
    // nor its spacer. Text that follows in the same block shows as usual.
    if matches!(block, Block::Assistant { md } if md.trim().is_empty()) {
        return out;
    }
    match block {
        Block::User { text } => {
            // A band across the width, both colours set (it reads on dark
            // and light themes alike), so the user's own words stand out
            // when scrolling fast. The padding is trailing whitespace,
            // which a copy of the selection trims.
            prefixed(text, w, "› ", "  ", t.user_band, &mut out);
            for line in &mut out {
                let pad = w.saturating_sub(line.width());
                if pad > 0 {
                    line.spans.push(Span::styled(" ".repeat(pad), t.user_band));
                }
            }
        }
        Block::Queued { text, label, .. } => {
            let style = t.accent.add_modifier(Modifier::DIM);
            let shown = format!("{text}  · {}", label.text());
            prefixed(&shown, w, "› ", "  ", style, &mut out);
        }
        Block::Assistant { md } => {
            out.extend(
                margined_markdown(md, w, "• ", t)
                    .into_iter()
                    .map(|(line, _)| line),
            );
        }
        Block::Reasoning { text, collapsed } => {
            let style = dim.add_modifier(Modifier::ITALIC);
            if *collapsed {
                let n = text.chars().count();
                out.push(Line::styled(
                    truncate_to_width(&format!("✻ thinking ({n} chars, Ctrl-O to expand)"), w),
                    style.patch(t.agent),
                ));
            } else {
                out.push(Line::styled("✻ thinking", style.patch(t.agent)));
                prefixed(text, w, "  ", "  ", style, &mut out);
            }
        }
        Block::Tool {
            tool,
            args,
            head,
            outcome,
            ticked,
            state,
            result_preview,
            diff,
            note,
            depth,
            collapsed,
            ..
        } => {
            let indent = "  ".repeat(*depth);
            let parts = tool_line::Parts::of(head, state, outcome, *ticked, diff.as_ref());
            let color = match parts.mark {
                tool_line::Mark::Requested => t.faint,
                tool_line::Mark::Running => t.warn,
                tool_line::Mark::Done => t.ok,
                tool_line::Mark::Failed | tool_line::Mark::Denied => t.error,
            };
            let foldable = super::transcript::foldable(block);
            let fold = match (foldable, *collapsed) {
                (false, _) => "",
                (true, true) => " ▸",
                (true, false) => " ▾",
            };
            let lead = format!("{indent}{} ", parts.mark.glyph());
            // The line never wraps: the object gives way first, then the
            // outcome's text (a failure's reason), never the marker, the
            // verb or the fold marker.
            let fixed = display_width(&lead) + display_width(fold);
            let time = parts.time.as_ref().map(|t| {
                if parts.outcome.is_some() {
                    format!(" · {t}")
                } else {
                    format!("  {t}")
                }
            });
            let time_w = time.as_ref().map_or(0, |t| display_width(t));
            let head_min = display_width(&parts.head.verb) + 1 + MIN_TOOL_OBJECT;
            let head_full = display_width(&sanitize(&parts.head.text()));
            let room = w.saturating_sub(fixed + time_w);
            let outcome_text = parts.outcome.as_ref().map(|o| {
                let o = sanitize(o);
                let keep = room.saturating_sub(head_full.min(head_min) + 2).max(1);
                format!("  {}", truncate_to_width(&o, keep))
            });
            let outcome_w = outcome_text.as_ref().map_or(0, |o| display_width(o));
            let head_text = sanitize_head(&parts.head).fit(room.saturating_sub(outcome_w).max(1));
            let outcome_style = if matches!(
                parts.mark,
                tool_line::Mark::Failed | tool_line::Mark::Denied
            ) {
                t.error
            } else {
                Style::default()
            };
            let mut spans = vec![Span::styled(
                format!("{lead}{head_text}"),
                color.add_modifier(Modifier::BOLD),
            )];
            if let Some(o) = outcome_text {
                spans.push(Span::styled(o, outcome_style));
            }
            if let Some(t) = time {
                spans.push(Span::styled(t, dim));
            }
            if !fold.is_empty() {
                spans.push(Span::styled(fold, dim));
            }
            out.push(Line::from(spans));
            if let Some(note) = note {
                out.push(Line::styled(
                    truncate_to_width(&sanitize(&format!("{indent}  {note}")), w),
                    dim,
                ));
            }
            if !*collapsed {
                let body_prefix = format!("{indent}  │ ");
                if let ToolState::Denied { reason } = state {
                    prefixed(reason, w, &body_prefix, &body_prefix, t.error, &mut out);
                }
                if let Some(args) = tool_line::expanded_args(tool, args) {
                    let args_prefix = format!("{indent}  ┊ ");
                    prefixed(&args, w, &args_prefix, &args_prefix, dim, &mut out);
                }
                tool_body(
                    &indent,
                    result_preview.as_deref(),
                    diff.as_ref(),
                    w,
                    &mut out,
                    t,
                );
            }
        }
        Block::Approval {
            tool,
            tier,
            allowed,
            reason,
        } => {
            let (marker, verb, color) = if *allowed {
                ("✓", "allowed", t.ok)
            } else {
                ("⊘", "blocked", t.error)
            };
            let mut text = format!("{marker} {verb} {tool} [{tier}]");
            if let Some(r) = reason {
                text.push_str(": ");
                text.push_str(r);
            }
            prefixed(&text, w, "", "  ", color, &mut out);
        }
        Block::Notice { level, text } => {
            let style = match level {
                NoticeLevel::Info => dim,
                NoticeLevel::Warn => t.warn,
                NoticeLevel::Error => t.error.add_modifier(Modifier::BOLD),
            };
            prefixed(text, w, "", "", style, &mut out);
        }
        Block::Helper(fold) => out.push(helper_header(fold, w, t)),
        Block::Task { label, text } => {
            out.push(Line::styled(truncate_to_width(&sanitize(label), w), dim));
            let style = t.accent.add_modifier(Modifier::BOLD);
            prefixed(text, w, "› ", "  ", style, &mut out);
        }
        Block::Peer {
            from,
            text,
            collapsed,
            to,
        } => {
            let style = t.agent;
            // A helper's: its indent and tag, as its tool lines have.
            let (head, body_lead) = match to {
                Some(to) => {
                    let indent = "  ".repeat(to.depth);
                    (
                        format!("{indent}✉ {} from {from}", sanitize(&to.tag)),
                        format!("{indent}  "),
                    )
                }
                None => (format!("✉ from agent {from}"), "  ".to_string()),
            };
            let bold = style.add_modifier(Modifier::BOLD);
            if text.is_empty() {
                out.push(Line::from(Span::styled(head, bold)));
            } else if *collapsed {
                // Folded: the sender and the message's first line, as a
                // tool call's line is; a click or Ctrl-O shows it whole.
                let first = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let room = w.saturating_sub(display_width(&head) + 4);
                out.push(Line::from(vec![
                    Span::styled(head, bold),
                    Span::styled(
                        format!(": {}", truncate_to_width(&sanitize(&first), room)),
                        style,
                    ),
                    Span::styled(" ▸", dim),
                ]));
            } else {
                out.push(Line::from(vec![
                    Span::styled(head, bold),
                    Span::styled(" ▾", dim),
                ]));
                prefixed(text, w, &body_lead, &body_lead, style, &mut out);
            }
        }
        Block::Btw { question, answer } => {
            // Dim and labelled: a side note, not the agent's turn.
            let style = dim.add_modifier(Modifier::ITALIC);
            prefixed(
                &format!("btw: {question}"),
                w,
                "↳ ",
                "  ",
                style.add_modifier(Modifier::BOLD),
                &mut out,
            );
            let body = match answer {
                Some(Ok(text)) => text.clone(),
                Some(Err(why)) => format!("(no answer: {why})"),
                None => "(asking… Esc cancels)".to_string(),
            };
            prefixed(&body, w, "  ", "  ", style, &mut out);
        }
        Block::HelperNote {
            title,
            first,
            text,
            failed,
            kind,
            collapsed,
            ..
        } => {
            // How the helper ended, then (folded) its answer's first line,
            // as a tool call's line is; a click or Ctrl-O shows the note.
            use crate::daemon::agents::endings::NoteKind;
            let style = t.agent;
            let icon = if *failed {
                "✗"
            } else if matches!(
                kind,
                NoteKind::Stopped | NoteKind::DaemonStopped | NoteKind::Checkpoint
            ) {
                "■"
            } else {
                "✓"
            };
            let head = format!("{icon} {}", sanitize(title));
            let bold = style.add_modifier(Modifier::BOLD);
            if *collapsed {
                let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
                let head = truncate_to_width(&head, w.saturating_sub(2));
                let room = w.saturating_sub(display_width(&head) + 4);
                let mut spans = vec![Span::styled(head, bold)];
                if !first.is_empty() && room > 1 {
                    spans.push(Span::styled(
                        format!(": {}", truncate_to_width(&sanitize(&first), room)),
                        style,
                    ));
                }
                spans.push(Span::styled(" ▸", dim));
                out.push(Line::from(spans));
            } else {
                out.push(Line::from(vec![
                    Span::styled(truncate_to_width(&head, w.saturating_sub(2)), bold),
                    Span::styled(" ▾", dim),
                ]));
                prefixed(text, w, "  ", "  ", style, &mut out);
            }
        }
        Block::Compaction {
            line,
            summary,
            collapsed,
        } => {
            // One dim line with the figures; a click or Ctrl-O shows the
            // summary the agent goes on from.
            let head = truncate_to_width(&format!("✓ {}", sanitize(line)), w.saturating_sub(2));
            if *collapsed {
                out.push(Line::from(vec![
                    Span::styled(head, dim),
                    Span::styled(" ▸", dim),
                ]));
            } else {
                out.push(Line::from(vec![
                    Span::styled(head, dim),
                    Span::styled(" ▾", dim),
                ]));
                let text = crate::ui::transcript::compaction_body(summary.as_ref());
                prefixed(&text, w, "  ", "  ", dim, &mut out);
            }
        }
        Block::Triggered { cause, label, text } => {
            use crate::daemon::protocol::TriggerCause;
            let style = t.accent;
            let icon = match cause {
                TriggerCause::Watch => "◉",
                TriggerCause::Approval => "✓",
                TriggerCause::Schedule | TriggerCause::Checkpoint | TriggerCause::HelperEnding => {
                    "⏰"
                }
            };
            out.push(Line::from(Span::styled(
                format!("{icon} {label}"),
                style.add_modifier(Modifier::BOLD),
            )));
            if !text.is_empty() {
                prefixed(text, w, "  ", "  ", style, &mut out);
            }
        }
        Block::Shell {
            command,
            state,
            output,
            collapsed,
        } => shell_lines(command, state, output.as_ref(), *collapsed, w, &mut out, t),
        Block::Outcome {
            header,
            md,
            failed,
            collapsed,
            ..
        } => outcome_lines(header, md, *failed, *collapsed, w, &mut out, t),
    }
    out.push(Line::default());
    out
}

/// Lines of a folded outcome's Markdown that show.
pub const OUTCOME_PREVIEW_LINES: usize = 4;

/// The columns before an answer's prose: its first row's bullet, then
/// indentation.
pub const ANSWER_MARGIN: usize = 2;

/// Markdown `md` as the transcript draws it `w` wide (`w` at least
/// [`ANSWER_MARGIN`]), each row with its kind: prose behind the
/// two-column margin (`first` on the first row, spaces on the rest), a
/// code block's fences and lines from column 0 at the full width, with
/// nothing before them, so that a terminal's own selection copies the
/// code exactly as written.
pub fn margined_markdown(
    md: &str,
    w: usize,
    first: &str,
    t: &Theme,
) -> Vec<(Line<'static>, RowKind)> {
    let text_w = u16::try_from(w.saturating_sub(ANSWER_MARGIN)).unwrap_or(u16::MAX);
    let code_w = u16::try_from(w).unwrap_or(u16::MAX);
    render_markdown_rows(md, text_w, code_w, t)
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            if row.kind.is_code() {
                return (row.line, row.kind);
            }
            let lead = if i == 0 { first } else { "  " };
            let mut spans = vec![Span::raw(lead.to_string())];
            spans.extend(row.line.spans);
            (Line::from(spans), row.kind)
        })
        .collect()
}

/// A detached job's outcome: `⚙ <header>`, then its Markdown indented,
/// only the first [`OUTCOME_PREVIEW_LINES`] while `collapsed` with a line
/// saying how to see the rest.
fn outcome_lines(
    header: &str,
    md: &str,
    failed: bool,
    collapsed: bool,
    w: usize,
    out: &mut Vec<Line<'static>>,
    t: &Theme,
) {
    let color = if failed { t.warn } else { t.agent };
    out.push(Line::styled(
        truncate_to_width(&format!("⚙ {}", sanitize(header)), w),
        color.add_modifier(Modifier::BOLD),
    ));
    if md.is_empty() {
        return;
    }
    let lines = margined_markdown(md, w, "  ", t);
    let total = lines.len();
    let shown = if collapsed {
        OUTCOME_PREVIEW_LINES.min(total)
    } else {
        total
    };
    out.extend(lines.into_iter().take(shown).map(|(line, _)| line));
    if shown < total {
        out.push(Line::styled(
            truncate_to_width(
                &format!(
                    "  … {} more lines (click or Ctrl-O to expand)",
                    total - shown
                ),
                w,
            ),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
}

/// A `!` command's block: `$ <cmd>` (later lines of a multi-line command
/// indented) with its state (`✓ exit 0 (12ms)`), then the output.
fn shell_lines(
    command: &str,
    state: &ShellState,
    output: Option<&Preview>,
    collapsed: bool,
    w: usize,
    out: &mut Vec<Line<'static>>,
    t: &Theme,
) {
    let (mut status, color) = match state {
        ShellState::Running { .. } => (" · running…".to_string(), t.warn),
        ShellState::Done { exit, duration_ms } => (
            format!(
                " · {} {exit} ({duration_ms}ms)",
                if exit.success() { "✓" } else { "✗" }
            ),
            if exit.success() { t.ok } else { t.error },
        ),
        ShellState::Cancelled => (" · cancelled".to_string(), t.warn),
        ShellState::Failed(reason) => (format!(" · could not run: {reason}"), t.error),
    };
    if output.is_some() {
        status.push_str(&tool_toggle_hint(collapsed, output, None));
    }
    let mut lines = command.lines();
    let first = lines.next().unwrap_or_default();
    let header = format!("$ {first}");
    let header_w = w.saturating_sub(display_width(&status));
    out.push(Line::from(vec![
        Span::styled(
            truncate_to_width(&sanitize(&header), header_w),
            t.agent.add_modifier(Modifier::BOLD),
        ),
        Span::styled(truncate_to_width(&sanitize(&status), w), color),
    ]));
    for line in lines {
        out.push(Line::styled(
            truncate_to_width(&sanitize(&format!("  {line}")), w),
            t.agent,
        ));
    }
    if !collapsed {
        tool_body("", output.map(|preview| &**preview), None, w, out, t);
    }
}

/// A helper's one-line header in the transcript: `▸ [scout · model] ⠋
/// running · 4 tool calls · grep "fn resolve"` (`▾` when expanded), cut to
/// the width.
fn helper_header(fold: &HelperFold, w: usize, t: &Theme) -> Line<'static> {
    let indent = "  ".repeat(fold.depth.saturating_sub(1));
    let marker = if fold.expanded { "▾ " } else { "▸ " };
    helper_line(
        fold,
        &fold.panel_status_text(),
        w,
        &format!("{indent}{marker}"),
        "",
        t,
    )
}

/// A helper's header text after `lead`: its tag, then its status, then
/// `tail` (dim), cut to the width.
pub(super) fn helper_line(
    fold: &HelperFold,
    status: &str,
    w: usize,
    lead: &str,
    tail: &str,
    t: &Theme,
) -> Line<'static> {
    let head = format!("{lead}{} ", sanitize(&fold.tag()));
    let status = sanitize(status);
    let status_style = match fold.state {
        HelperState::Running | HelperState::Cancelled => t.warn,
        HelperState::Done => t.ok,
        HelperState::Failed => t.error,
    };
    let head = truncate_to_width(&head, w);
    let rest = w.saturating_sub(display_width(&head));
    // The tail (the keys) keeps its room; the status is cut first.
    let status = truncate_to_width(&status, rest.saturating_sub(display_width(tail)).max(1));
    let rest = rest.saturating_sub(display_width(&status));
    Line::from(vec![
        Span::styled(head, t.agent.add_modifier(Modifier::BOLD)),
        Span::styled(status, status_style),
        Span::styled(
            truncate_to_width(tail, rest),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ])
}

/// The hint after a tool header with output: `▸ 12 lines` / `▸ +3 -1` when
/// collapsed (click or Ctrl-O to expand), `▾` when expanded.
fn tool_toggle_hint(collapsed: bool, preview: Option<&Preview>, diff: Option<&DiffView>) -> String {
    if !collapsed {
        return " ▾".to_string();
    }
    let mut parts = Vec::new();
    if let Some(preview) = preview {
        let n = preview.line_count();
        parts.push(crate::text::count(n, "line"));
    }
    if let Some(d) = diff {
        parts.push(format!("+{} -{}", d.added, d.removed));
    }
    format!(" ▸ {}", parts.join(", "))
}

/// A head with its verb and object made safe to draw.
fn sanitize_head(head: &tool_line::Head) -> tool_line::Head {
    tool_line::Head {
        verb: sanitize(&head.verb),
        object: sanitize(&head.object),
        more: head.more.as_deref().map(sanitize),
        ..head.clone()
    }
}

/// The expanded body of a tool block: the result preview, then the diff.
fn tool_body(
    indent: &str,
    preview: Option<&str>,
    diff: Option<&DiffView>,
    w: usize,
    out: &mut Vec<Line<'static>>,
    t: &Theme,
) {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let body_prefix = format!("{indent}  │ ");
    if let Some(preview) = preview {
        prefixed(preview, w, &body_prefix, &body_prefix, dim, out);
    }
    if let Some(d) = diff {
        out.push(Line::styled(
            truncate_to_width(
                &format!("{indent}  {} (+{} -{})", d.path, d.added, d.removed),
                w,
            ),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        let total = d.unified.lines().count();
        for l in d.unified.lines().take(MAX_DIFF_LINES) {
            out.push(Line::styled(
                truncate_to_width(&sanitize(&format!("{indent}  {l}")), w),
                diff_line_style(l, t),
            ));
        }
        if total > MAX_DIFF_LINES {
            out.push(Line::styled(
                format!("{indent}  … {} more lines", total - MAX_DIFF_LINES),
                dim,
            ));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    /// The input hint's priority: with every fact true the first hint
    /// shows, and each hint shows once the facts before it no longer hold.
    #[test]
    fn the_input_hint_follows_its_priority() {
        let mut f = HintFacts {
            quit_armed: true,
            quit_confirm: true,
            busy: true,
            esc_clear: true,
            chord: true,
            pane: true,
            search: true,
            menu: true,
            shell: true,
            panel_selected: true,
            input_empty: true,
            take_back: true,
            running: true,
            stash: true,
            helpers: true,
        };
        let mut seen = Vec::new();
        let steps: [fn(&mut HintFacts); 13] = [
            |f| f.quit_armed = false,
            |f| f.busy = false,
            |f| f.quit_confirm = false,
            |f| f.esc_clear = false,
            |f| f.chord = false,
            |f| f.pane = false,
            |f| f.search = false,
            |f| f.menu = false,
            |f| f.shell = false,
            |f| f.panel_selected = false,
            |f| f.take_back = false,
            |f| f.running = false,
            |f| f.stash = false,
        ];
        seen.push(InputHint::of(&f));
        for step in steps {
            step(&mut f);
            seen.push(InputHint::of(&f));
        }
        assert_eq!(
            seen,
            [
                InputHint::QuitCtrlC,
                InputHint::QuitBusy,
                InputHint::QuitAgain,
                InputHint::ClearInput,
                InputHint::Chord,
                InputHint::Pane,
                InputHint::Search,
                InputHint::Menu,
                InputHint::Shell,
                InputHint::PanelSelection,
                InputHint::TakeBack,
                InputHint::Running,
                InputHint::Stash,
                InputHint::PickHelper,
            ]
        );
        f.helpers = false;
        assert_eq!(InputHint::of(&f), InputHint::Keys);
        f.input_empty = false;
        assert_eq!(InputHint::of(&f), InputHint::Nothing);
        // A queued message is taken back only from an empty input.
        f.take_back = true;
        f.running = true;
        assert_eq!(InputHint::of(&f), InputHint::Running);
    }
    use crate::ui::StatusUpdate;

    #[test]
    fn token_formatting() {
        assert_eq!(fmt_tokens(950), "950");
        assert_eq!(fmt_tokens(12_345), "12.3k");
        assert_eq!(fmt_tokens(1_200_000), "1.2M");
    }

    #[test]
    fn status_line_segments() {
        let now = Instant::now();
        let mut s = StatusInfo::default();
        s.apply(StatusUpdate::Model {
            endpoint: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
        });
        s.apply(StatusUpdate::Session("abc12345-ffff".into()));
        s.apply(StatusUpdate::Tokens {
            input: 1500,
            output: 20,
        });
        s.apply(StatusUpdate::Mode {
            mode: PermissionMode::Auto,
            paused: false,
            denials: crate::approval::desk::Denials {
                consecutive: 1,
                consecutive_limit: 3,
                total: 4,
                total_limit: 20,
            },
        });
        s.running_since = Some(now);
        s.queued = 2;
        let line = status_line(&s, now);
        assert_eq!(
            line,
            " ⠋ running 0s │ anthropic/claude-sonnet-4-6 │ ↑1.5k ↓20 │ auto (deny 1/3, 4/20) │ queued 2"
        );
    }

    #[test]
    fn only_a_connection_state_leads_the_status_line() {
        let now = Instant::now();
        let mut s = StatusInfo::default();
        s.apply(StatusUpdate::Model {
            endpoint: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
        });
        s.apply(crate::ui::StatusUpdate::Connection(
            crate::ui::Connection::Attached {
                address: "127.0.0.1:4000".into(),
                daemon_build: None,
            },
        ));
        // Attached normally: no address, no agent, no conversation (they
        // are /status's).
        s.apply(crate::ui::StatusUpdate::Agent(Some("main-ab12".into())));
        let line = status_line(&s, now);
        assert!(line.starts_with(" anthropic/claude-sonnet-4-6 │"), "{line}");
        assert!(
            !line.contains("127.0.0.1") && !line.contains("main-ab12") && !line.contains("session"),
            "{line}"
        );
        // A state that is not the normal attachment leads.
        s.apply(crate::ui::StatusUpdate::Connection(
            crate::ui::Connection::Reconnecting,
        ));
        let line = status_line(&s, now);
        assert!(line.starts_with(" reconnecting │ anthropic/"), "{line}");
        s.connection = None;
        assert!(status_line(&s, now).starts_with(" anthropic/"));
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// A model's whitespace-only text takes no line (no bare bullet, no
    /// spacer); once it has text it shows as any answer.
    #[test]
    fn whitespace_only_text_is_not_drawn() {
        for md in ["", "\n", "  \n\t "] {
            let block = Block::Assistant { md: md.into() };
            assert!(block_lines(&block, 60).is_empty(), "{md:?}");
        }
        let block = Block::Assistant {
            md: "\nfound it".into(),
        };
        let lines: Vec<String> = block_lines(&block, 60).iter().map(line_text).collect();
        assert_eq!(lines, ["• found it", ""]);
    }

    /// Another agent's message is one line, its sender and the message's
    /// start; shown in full it is headed by its sender.
    #[test]
    fn a_peer_message_is_labelled_with_its_sender() {
        let folded = Block::Peer {
            from: "main-ab12".into(),
            text: "I am changing src/lib.rs\nand then src/main.rs, which will take a while longer"
                .into(),
            collapsed: true,
            to: None,
        };
        let lines: Vec<String> = block_lines(&folded, 60).iter().map(line_text).collect();
        assert_eq!(
            lines,
            [
                "✉ from agent main-ab12: I am changing src/lib.rs and then… ▸",
                ""
            ]
        );
        assert!(lines.iter().all(|l| display_width(l) <= 60), "{lines:#?}");
        let block = Block::Peer {
            from: "main-ab12".into(),
            text: "I am changing src/lib.rs".into(),
            collapsed: false,
            to: None,
        };
        let lines: Vec<String> = block_lines(&block, 60).iter().map(line_text).collect();
        assert_eq!(lines[0], "✉ from agent main-ab12 ▾");
        assert_eq!(lines[1], "  I am changing src/lib.rs");
        // Delivered into a running turn: the header alone.
        let bare = Block::Peer {
            from: "main-ab12".into(),
            text: String::new(),
            collapsed: true,
            to: None,
        };
        let lines: Vec<String> = block_lines(&bare, 60).iter().map(line_text).collect();
        assert_eq!(lines, ["✉ from agent main-ab12", ""]);
        // A message a helper received is drawn as that helper's lines are:
        // indented and tagged, never as this agent's own.
        let to_helper = Block::Peer {
            from: "main-kgem".into(),
            text: "fix the six comments".into(),
            collapsed: true,
            to: Some(super::super::transcript::PeerTo {
                tag: "[six · m]".into(),
                depth: 1,
            }),
        };
        let lines: Vec<String> = block_lines(&to_helper, 60).iter().map(line_text).collect();
        assert_eq!(
            lines[0],
            "  ✉ [six · m] from main-kgem: fix the six comments ▸"
        );
    }

    /// A `/btw` is a dim, labelled side note: its question, then its
    /// answer (or that it is pending, or why there is none).
    #[test]
    fn a_btw_block_is_a_labelled_dim_side_note() {
        let block = |answer| Block::Btw {
            question: "why?".into(),
            answer,
        };
        let text =
            |b: &Block| -> Vec<String> { block_lines(b, 40).iter().map(line_text).collect() };
        assert_eq!(
            text(&block(Some(Ok("because".into())))),
            ["↳ btw: why?", "  because", ""]
        );
        assert_eq!(
            text(&block(None)),
            ["↳ btw: why?", "  (asking… Esc cancels)", ""]
        );
        assert_eq!(
            text(&block(Some(Err("cancelled".into())))),
            ["↳ btw: why?", "  (no answer: cancelled)", ""]
        );
        let lines = block_lines(&block(Some(Ok("because".into()))), 40);
        assert!(
            lines.iter().take(2).all(|line| line
                .spans
                .iter()
                .all(|span| span.style.add_modifier.contains(Modifier::DIM))),
            "{lines:?}"
        );
    }

    /// A run a schedule fired is a block headed by what fired it.
    #[test]
    fn a_triggered_run_is_labelled_with_its_trigger() {
        let block = Block::Triggered {
            cause: crate::daemon::protocol::TriggerCause::Schedule,
            label: "scheduled: nightly".into(),
            text: "run the checks".into(),
        };
        let lines: Vec<String> = block_lines(&block, 60).iter().map(line_text).collect();
        assert_eq!(lines, ["⏰ scheduled: nightly", "  run the checks", ""]);
    }

    #[test]
    fn tool_block_layout() {
        let mut block = Block::Tool {
            tool: "read_file".into(),
            tag: None,
            head: super::super::transcript::tool_line::head(
                "read_file",
                None,
                &serde_json::json!({"path": "a.rs"}),
                &super::super::transcript::tool_line::PathView::default(),
            ),
            outcome: super::super::transcript::tool_line::Outcome::default(),
            ticked: 0,
            args: serde_json::json!({"path": "a.rs"}),
            state: ToolState::Done {
                is_error: false,
                duration_ms: 3,
            },
            result_preview: Some("fn main() {}".into()),
            diff: None,
            note: None,
            depth: 0,
            collapsed: true,
        };
        let lines: Vec<String> = block_lines(&block, 60).iter().map(line_text).collect();
        assert_eq!(lines, vec!["✓ read a.rs ▸".to_string(), String::new(),]);
        if let Block::Tool { collapsed, .. } = &mut block {
            *collapsed = false;
        }
        let lines: Vec<String> = block_lines(&block, 40).iter().map(line_text).collect();
        assert_eq!(
            lines,
            vec![
                "✓ read a.rs ▾".to_string(),
                "  ┊ {".to_string(),
                "  ┊   \"path\": \"a.rs\"".to_string(),
                "  ┊ }".to_string(),
                "  │ fn main() {}".to_string(),
                String::new(),
            ]
        );
    }

    #[test]
    fn collapsed_tool_hint_counts_lines_and_diff() {
        let preview = (0..30)
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut t = super::super::transcript::Transcript::new();
        t.apply_agent_event(&meerkat_core::AgentEvent::ToolCallRequested {
            id: "g".into(),
            name: "grep".into(),
            args: super::super::transcript::test_support::test_args(serde_json::json!({})),
        });
        t.apply_agent_event(&meerkat_core::AgentEvent::ToolExecutionCompleted {
            id: "g".into(),
            name: "grep".into(),
            is_error: false,
            duration_ms: 2,
        });
        t.apply_agent_event(&super::super::transcript::test_support::test_tool_result(
            "g", &preview,
        ));
        let lines = t.ensure_layout(80);
        assert_eq!(lines, 2, "collapsed: header + spacer");
        let header = line_text(&t.visible_lines(0, 1)[0]);
        assert!(header.ends_with("  30 files ▸"), "{header}");

        let diff = DiffView {
            path: "x".into(),
            unified: "+a".into(),
            added: 3,
            removed: 1,
        };
        assert_eq!(
            tool_toggle_hint(true, Some(&Preview::from("ok")), Some(&diff)),
            " ▸ 1 line, +3 -1"
        );
        assert_eq!(tool_toggle_hint(true, None, Some(&diff)), " ▸ +3 -1");
        assert_eq!(tool_toggle_hint(false, None, Some(&diff)), " ▾");
    }

    /// A file name the agent chose with a bidirectional override (the
    /// classic `evil\u{202E}txt.exe`) shows as `�` in a diff's line: the
    /// block's lines pass one replacement at their boundary.
    #[test]
    fn a_bidi_control_in_a_diffs_path_is_replaced() {
        let block = Block::Tool {
            tool: "write_file".into(),
            tag: None,
            head: super::super::transcript::tool_line::head(
                "write_file",
                None,
                &serde_json::json!({"path": "a"}),
                &super::super::transcript::tool_line::PathView::default(),
            ),
            outcome: super::super::transcript::tool_line::Outcome::default(),
            ticked: 0,
            args: serde_json::json!({"path": "a"}),
            state: ToolState::Done {
                is_error: false,
                duration_ms: 5,
            },
            result_preview: None,
            diff: Some(DiffView {
                path: "evil\u{202E}txt.exe".into(),
                unified: "+a".into(),
                added: 1,
                removed: 0,
            }),
            note: None,
            depth: 0,
            collapsed: false,
        };
        let text: Vec<String> = block_lines(&block, 80).iter().map(line_text).collect();
        assert!(
            text.iter().any(|line| line.contains("evil\u{fffd}txt.exe")),
            "{text:?}"
        );
        assert!(
            !text.iter().any(|line| line.contains('\u{202E}')),
            "{text:?}"
        );
    }

    /// The status bar's endpoint and model come from an endpoint's
    /// listing: a bidirectional control there shows as `�`.
    #[test]
    fn a_bidi_control_in_the_status_bars_model_is_replaced() {
        let mut s = StatusInfo::default();
        s.apply(StatusUpdate::Model {
            endpoint: "work\u{2066}".into(),
            model: "gpt\u{202E}-5".into(),
        });
        let bar = line_text(&status_bar(&s, Instant::now()));
        assert!(bar.contains("gpt\u{fffd}-5"), "{bar}");
        assert!(
            !bar.contains('\u{202E}') && !bar.contains('\u{2066}'),
            "{bar}"
        );
    }

    #[test]
    fn tool_without_output_has_no_hint() {
        let block = Block::Tool {
            tool: "shell".into(),
            tag: None,
            head: super::super::transcript::tool_line::head(
                "shell",
                None,
                &serde_json::json!({}),
                &super::super::transcript::tool_line::PathView::default(),
            ),
            outcome: super::super::transcript::tool_line::Outcome::default(),
            ticked: 0,
            args: serde_json::json!({}),
            state: ToolState::Running {
                since: Instant::now(),
            },
            result_preview: None,
            diff: None,
            note: None,
            depth: 0,
            collapsed: true,
        };
        let header = line_text(&block_lines(&block, 60)[0]);
        assert_eq!(header, "◐ run");
        // Its clock, from one second on.
        let mut block = block;
        if let Block::Tool { ticked, .. } = &mut block {
            *ticked = 12;
        }
        assert_eq!(line_text(&block_lines(&block, 60)[0]), "◐ run  12s");
    }

    #[test]
    fn a_shell_block_shows_the_command_its_exit_and_its_output() {
        let mut block = Block::Shell {
            command: "ls\n-a".into(),
            state: ShellState::Done {
                exit: crate::user_shell::ShellExit::Code(2),
                duration_ms: 7,
            },
            output: Some("x\ny".into()),
            collapsed: false,
        };
        let lines: Vec<String> = block_lines(&block, 60).iter().map(line_text).collect();
        assert_eq!(
            lines,
            ["$ ls · ✗ exit 2 (7ms) ▾", "  -a", "  │ x", "  │ y", ""]
        );
        if let Block::Shell { collapsed, .. } = &mut block {
            *collapsed = true;
        }
        let header = line_text(&block_lines(&block, 60)[0]);
        assert_eq!(header, "$ ls · ✗ exit 2 (7ms) ▸ 2 lines");
    }

    #[test]
    fn collapsed_reasoning_is_one_line() {
        let block = Block::Reasoning {
            text: "a\nb\nc".into(),
            collapsed: true,
        };
        assert_eq!(block_lines(&block, 60).len(), 2);
    }

    fn seg_style(line: &Line<'_>, needle: &str) -> Style {
        line.spans
            .iter()
            .find(|s| s.content.contains(needle))
            .map(|s| s.style)
            .unwrap_or_else(|| panic!("no segment {needle:?}"))
    }

    #[test]
    fn status_bar_modes_and_classifying() {
        let now = Instant::now();
        let mut s = StatusInfo::default();
        assert!(
            !status_line(&s, now).contains("auto"),
            "no mode before the runner reports one"
        );
        s.apply(StatusUpdate::Mode {
            mode: PermissionMode::Auto,
            paused: true,
            denials: crate::approval::desk::Denials {
                consecutive: 3,
                consecutive_limit: 3,
                total: 5,
                total_limit: 20,
            },
        });
        s.apply(StatusUpdate::Classifying(true));
        let bar = status_bar(&s, now);
        assert_eq!(seg_style(&bar, "auto: PAUSED").bg, Some(Color::Yellow));
        assert!(status_line(&s, now).starts_with(" ⠋ classifying… │ "));
        assert!(status_line(&s, now).ends_with("│ auto: PAUSED (deny 3/3, 5/20)"));
        s.apply(StatusUpdate::Classifying(false));
        for (mode, shown) in [
            (PermissionMode::Manual, "│ manual"),
            (PermissionMode::AcceptEdits, "│ accept edits"),
            (PermissionMode::Plan, "│ plan"),
            (PermissionMode::Auto, "│ auto (deny 0/3, 0/20)"),
        ] {
            s.apply(StatusUpdate::Mode {
                mode,
                paused: false,
                denials: crate::approval::desk::Denials {
                    consecutive: 0,
                    consecutive_limit: 3,
                    total: 0,
                    total_limit: 20,
                },
            });
            let line = status_line(&s, now);
            assert!(line.ends_with(shown), "{mode:?}: {line}");
        }
        s.apply(StatusUpdate::Mode {
            mode: PermissionMode::Plan,
            paused: false,
            denials: crate::approval::desk::Denials {
                consecutive: 0,
                consecutive_limit: 3,
                total: 0,
                total_limit: 20,
            },
        });
        assert!(
            seg_style(&status_bar(&s, now), "plan")
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn context_token_formatting() {
        assert_eq!(fmt_ctx_tokens(950), "950");
        assert_eq!(fmt_ctx_tokens(8_500), "8.5k");
        assert_eq!(fmt_ctx_tokens(84_000), "84k");
        assert_eq!(fmt_ctx_tokens(84_400), "84k");
        assert_eq!(fmt_ctx_tokens(200_000), "200k");
        assert_eq!(fmt_ctx_tokens(1_000_000), "1M");
        assert_eq!(fmt_ctx_tokens(1_250_000), "1.2M");
    }

    #[test]
    fn context_gauge_text_and_thresholds() {
        let now = Instant::now();
        let mut s = StatusInfo::default();
        s.apply(StatusUpdate::Tokens {
            input: 1500,
            output: 20,
        });
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20");
        s.context_used = Some(84_000);
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ ctx 84k");
        s.context_window = Some(200_000);
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ ctx 42% (84k/200k)");
        let bar = status_bar(&s, now);
        assert_eq!(seg_style(&bar, "ctx"), Style::default());
        s.window_approx = true;
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ ctx ~42% (84k/200k)");
        s.window_approx = false;
        s.context_approx = true;
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ ctx ~42% (84k/200k)");
        s.context_used = Some(139_000);
        assert_eq!(seg_style(&status_bar(&s, now), "ctx").fg, None);
        s.context_used = Some(140_000);
        assert_eq!(
            seg_style(&status_bar(&s, now), "ctx").fg,
            Some(Color::Yellow)
        );
        s.context_used = Some(180_000);
        assert_eq!(seg_style(&status_bar(&s, now), "ctx").fg, Some(Color::Red));
        // A zero window is treated as unknown.
        s.context_window = Some(0);
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ ctx ~180k");
    }

    #[test]
    fn cost_segment_follows_the_tokens() {
        use crate::config::PricingSection;
        use crate::pricing::PriceTable;
        use std::collections::BTreeMap;
        use std::sync::Arc;
        let now = Instant::now();
        let mut s = StatusInfo::default();
        s.apply(StatusUpdate::Tokens {
            input: 1500,
            output: 20,
        });
        s.context_used = Some(84_000);
        let usage = |input| meerkat_core::Usage {
            input_tokens: input,
            ..meerkat_core::Usage::default()
        };
        s.cost.record("m", &usage(1_000));
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ $? │ ctx 84k");
        s.prices = Arc::new(PriceTable::new(BTreeMap::from([(
            "m".to_string(),
            PricingSection {
                input: Some(420.0),
                output: Some(1.0),
                ..PricingSection::default()
            },
        )])));
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ $0.42 │ ctx 84k");
        s.cost.record("unpriced", &usage(1));
        assert_eq!(status_line(&s, now), " ↑1.5k ↓20 │ ~$0.42 │ ctx 84k");
    }

    #[test]
    fn diff_lines_are_colored_and_capped() {
        use super::super::transcript::DiffView;
        let mut unified =
            String::from("--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,2 @@\n ctx\n-old\n+new\n");
        for i in 0..50 {
            unified.push_str(&format!("+l{i}\n"));
        }
        let block = Block::Tool {
            tool: "edit_file".into(),
            tag: None,
            head: super::super::transcript::tool_line::head(
                "edit_file",
                None,
                &serde_json::json!({}),
                &super::super::transcript::tool_line::PathView::default(),
            ),
            outcome: super::super::transcript::tool_line::Outcome::default(),
            ticked: 0,
            args: serde_json::json!({}),
            state: ToolState::Done {
                is_error: false,
                duration_ms: 1,
            },
            result_preview: None,
            diff: Some(DiffView {
                path: "x.rs".into(),
                unified,
                added: 51,
                removed: 1,
            }),
            note: None,
            depth: 0,
            collapsed: false,
        };
        let lines = block_lines(&block, 60);
        let find = |t: &str| {
            lines
                .iter()
                .find(|l| line_text(l) == t)
                .unwrap_or_else(|| panic!("missing {t:?}"))
        };
        assert_eq!(find("  +new").style.fg, Some(Color::Green));
        assert_eq!(find("  -old").style.fg, Some(Color::Red));
        assert_eq!(find("  @@ -1,2 +1,2 @@").style.fg, Some(Color::Cyan));
        assert!(
            find("  --- a/x.rs")
                .style
                .add_modifier
                .contains(Modifier::DIM)
        );
        assert!(find("  +++ b/x.rs").style.fg.is_none());
        assert!(
            find("  … 16 more lines")
                .style
                .add_modifier
                .contains(Modifier::DIM)
        );
        // header + path line + 40 diff lines + trailer + spacer
        assert_eq!(lines.len(), 44);
    }
}
