//! Drawing the side pane: the divider, the tab bar and the tab's view,
//! and the record of where they went for the mouse
//! ([`App::set_sidebar_frame`]). A tab's view is one function here (the
//! file tabs' and the Files tab's in [`files`]).

mod files;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{PaneFrame, PaneTab};
use crate::ui::helpers::StopAt;
use crate::ui::markdown::{display_width, truncate_to_width};
use crate::ui::render::{
    checklist_line, context_segment, helper_line, panel_row, stop_question_lines,
};
use crate::ui::theme::Theme;
use crate::ui::{App, Block, BlockId};

/// The divider, focused or being dragged: heavy, so the mark reads
/// without colour.
const DIVIDER_FOCUSED: &str = "┃";
/// The divider otherwise.
const DIVIDER: &str = "│";

/// Draw the pane: the divider's column `divider`, the tab bar on the
/// first row of `pane` and the tab's view under it; record where.
pub(in crate::ui) fn draw_pane(frame: &mut Frame<'_>, app: &mut App, divider: Rect, pane: Rect) {
    let t = app.theme();
    let focused = app.sidebar_focused();
    let marked = focused || app.sidebar.dragging;
    let (glyph, style) = if marked {
        (DIVIDER_FOCUSED, t.accent.add_modifier(Modifier::BOLD))
    } else {
        (DIVIDER, t.faint)
    };
    let column: Vec<Line<'static>> = (0..divider.height)
        .map(|_| Line::styled(glyph, style))
        .collect();
    frame.render_widget(Paragraph::new(column), divider);

    // A file tab closed meanwhile: the Files tab.
    if let PaneTab::File(id) = app.sidebar.tab
        && app.sidebar.files.tab(id).is_none()
    {
        app.sidebar.tab = PaneTab::Files;
    }
    if app.sidebar.tab == PaneTab::Plan && app.sidebar.plan.is_none() {
        app.sidebar.tab = PaneTab::Status;
    }
    let labels: Vec<(PaneTab, String)> = app
        .pane_tabs()
        .into_iter()
        .map(|tab| match tab {
            PaneTab::File(id) => (
                tab,
                app.sidebar
                    .files
                    .tab(id)
                    .map(super::files::FileTab::label)
                    .unwrap_or_default(),
            ),
            _ => (tab, tab.title().to_string()),
        })
        .collect();
    let bar = tab_bar(&labels, app.sidebar.tab, focused, pane, t);
    frame.render_widget(
        Paragraph::new(bar.line),
        Rect {
            height: pane.height.min(1),
            ..pane
        },
    );
    let body = Rect {
        y: pane.y.saturating_add(1),
        height: pane.height.saturating_sub(1),
        ..pane
    };
    let mut rows = Vec::new();
    let mut helpers = Vec::new();
    let mut picture = None;
    let mut cursor = None;
    let lines = match app.sidebar.tab {
        PaneTab::Status => status_tab(app, body),
        PaneTab::Helper => {
            let tab = helper_tab(app, body);
            cursor = tab.cursor;
            helpers = tab.rows;
            tab.lines
        }
        PaneTab::Files => {
            let (lines, hits) = files::files_tab(app, body, focused);
            rows = hits;
            lines
        }
        PaneTab::Plan => plan_tab(app, body),
        PaneTab::File(id) => {
            let (lines, drawn) = files::file_tab(app, id, body);
            picture = drawn;
            lines
        }
    };
    frame.render_widget(Paragraph::new(lines), body);
    // The Helper tab's input has the cursor while the pane has the focus.
    if let Some((col, row)) = cursor
        && app.modal.is_none()
        && let (Ok(col), Ok(row)) = (u16::try_from(col), u16::try_from(row))
        && row < body.height
    {
        frame.set_cursor_position(ratatui::layout::Position::new(
            body.x
                .saturating_add(col)
                .min(body.right().saturating_sub(1)),
            body.y + row,
        ));
    }
    // The image in its cells (Kitty: placeholder cells, cleared by
    // ratatui's diff as soon as anything else is drawn there; half-blocks:
    // coloured cells). It is not drawn when it does not fit.
    if let Some(picture) = picture {
        frame.render_widget(
            ratatui_image::Image::new(&picture.decoded.protocol),
            picture.area,
        );
    }
    app.set_sidebar_frame(Some(PaneFrame {
        divider,
        pane,
        tabs: bar.tabs,
        closes: bar.closes,
        body,
        rows,
        helpers,
    }));
}

/// The tab bar as drawn, and where each tab and each `×` went.
struct TabBar {
    line: Line<'static>,
    tabs: Vec<(PaneTab, u16, u16)>,
    closes: Vec<(u64, u16)>,
}

/// The fewest columns a file name is shortened to.
const NAME_MIN: usize = 6;

/// `name` in at most `width` columns, its extension kept whole when it
/// can be: `very_long_name.rs` in 10 is `very_l….rs`.
#[must_use]
pub fn shorten_name(name: &str, width: usize) -> String {
    if display_width(name) <= width {
        return name.to_string();
    }
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| display_width(ext) + 3 <= width)
        .map(|ext| format!(".{ext}"));
    match ext {
        Some(ext) => {
            let stem = name.strip_suffix(ext.as_str()).unwrap_or(name);
            let room = width.saturating_sub(display_width(&ext));
            // `truncate_to_width` ends its cut with `…`.
            format!("{}{ext}", truncate_to_width(stem, room))
        }
        None => truncate_to_width(name, width),
    }
}

/// The tab bar: each tab's name (a file tab's with a `×` that closes
/// it), the current one reversed and bold while the pane has the focus
/// (underlined and bold while it has not), the others faint. When the
/// names do not fit, the file names are shortened (their extensions
/// kept), and then the bar shows the tabs around the current one, `‹`
/// and `›` marking the ones left out.
fn tab_bar(
    labels: &[(PaneTab, String)],
    current: PaneTab,
    focused: bool,
    pane: Rect,
    t: &Theme,
) -> TabBar {
    let width = usize::from(pane.width);
    let render = |name: &str, tab: PaneTab| match tab {
        PaneTab::File(_) => format!(" {name} × "),
        _ => format!(" {name} "),
    };
    let widths = |cap: usize| -> Vec<String> {
        labels
            .iter()
            .map(|(tab, name)| match tab {
                PaneTab::File(_) => render(&shorten_name(name, cap), *tab),
                _ => render(name, *tab),
            })
            .collect()
    };
    let total =
        |shown: &[String]| -> usize { shown.iter().map(|label| display_width(label) + 1).sum() };
    // The longest file name the bar has room for, down to `NAME_MIN`.
    let longest = labels
        .iter()
        .filter(|(tab, _)| matches!(tab, PaneTab::File(_)))
        .map(|(_, name)| display_width(name))
        .max()
        .unwrap_or(0);
    let mut cap = longest.max(NAME_MIN);
    let mut shown = widths(cap);
    while total(&shown) > width && cap > NAME_MIN {
        cap -= 1;
        shown = widths(cap);
    }
    // Still too wide: a window of tabs around the current one.
    let at = labels
        .iter()
        .position(|(tab, _)| *tab == current)
        .unwrap_or(0);
    let (mut first, mut last) = (0, shown.len().saturating_sub(1));
    if total(&shown) > width {
        let marks = 4;
        let room = width.saturating_sub(marks);
        let cost = |i: usize| display_width(&shown[i]) + 1;
        first = at;
        last = at;
        let mut used = cost(at);
        loop {
            let mut grew = false;
            if last + 1 < shown.len() && used + cost(last + 1) <= room {
                last += 1;
                used += cost(last);
                grew = true;
            }
            if first > 0 && used + cost(first - 1) <= room {
                first -= 1;
                used += cost(first);
                grew = true;
            }
            if !grew {
                break;
            }
        }
    }
    let mut spans = Vec::new();
    let mut tabs = Vec::new();
    let mut closes = Vec::new();
    let mut x = pane.x;
    let faint = t.faint;
    if first > 0 {
        spans.push(Span::styled("‹ ", faint));
        x = x.saturating_add(2);
    }
    for (i, (tab, _)) in labels.iter().enumerate().take(last + 1).skip(first) {
        let label = &shown[i];
        let w = u16::try_from(display_width(label)).unwrap_or(u16::MAX);
        let style = match (*tab == current, focused) {
            (true, true) => t.accent.add_modifier(Modifier::REVERSED | Modifier::BOLD),
            (true, false) => Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            (false, _) => t.faint,
        };
        tabs.push((*tab, x, x.saturating_add(w)));
        match tab {
            PaneTab::File(id) => {
                // ` name × `: the `×` is its own target.
                let name = label.strip_suffix(" × ").unwrap_or(label);
                spans.push(Span::styled(name.to_string(), style));
                spans.push(Span::styled(" ", style));
                let cross = x.saturating_add(u16::try_from(display_width(name)).unwrap_or(0) + 1);
                closes.push((*id, cross));
                spans.push(Span::styled(
                    "×",
                    style.patch(faint).remove_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(" ", style));
            }
            _ => spans.push(Span::styled(label.clone(), style)),
        }
        spans.push(Span::raw(" "));
        x = x.saturating_add(w + 1);
    }
    if last + 1 < labels.len() {
        spans.push(Span::styled("›", faint));
    }
    TabBar {
        line: Line::from(spans),
        tabs,
        closes,
    }
}

/// A heading of the Status tab.
fn heading(text: String, t: &Theme) -> Line<'static> {
    Line::styled(text, t.accent.add_modifier(Modifier::BOLD))
}

/// A `name  value` row of the Status tab, cut to `w`.
fn row(name: &str, value: Span<'static>, w: usize) -> Line<'static> {
    let name = format!(" {name:<8}");
    let room = w.saturating_sub(display_width(&name));
    let value = Span::styled(truncate_to_width(&value.content, room), value.style);
    Line::from(vec![
        Span::styled(name, Style::default().add_modifier(Modifier::DIM)),
        value,
    ])
}

/// The Status tab: the model, the context gauge and the permission mode
/// as the status bar has them; then every task of the checklist (shown
/// or hidden under the input). The helpers are the Helper tab's. Its
/// window starts at the tab's first line, bounded here.
fn status_tab(app: &mut App, body: Rect) -> Vec<Line<'static>> {
    let t = app.theme();
    let w = usize::from(body.width).max(4);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let status = &app.status;
    let model = if status.endpoint.is_empty() && status.model.is_empty() {
        Span::styled("not known yet", dim)
    } else {
        Span::raw(format!("{}/{}", status.endpoint, status.model))
    };
    let context = context_segment(status, t)
        .unwrap_or_else(|| Span::styled("unknown until the first model call", dim));
    let mut lines = vec![
        row("model", model, w),
        row("context", context, w),
        row("mode", Span::raw(status.mode_text()), w),
        Line::default(),
    ];
    let tasks = app.checklist().items();
    let done = tasks
        .iter()
        .filter(|item| item.state == crate::ui::checklist::ItemState::Done)
        .count();
    lines.push(heading(
        if tasks.is_empty() {
            "Tasks".to_string()
        } else {
            format!("Tasks · {done} of {} done", tasks.len())
        },
        t,
    ));
    if tasks.is_empty() {
        lines.push(Line::styled("  none", dim));
    }
    lines.extend(tasks.iter().map(|item| checklist_line(item, w, t)));
    let height = usize::from(body.height);
    let top = app
        .sidebar
        .status_top
        .min(lines.len().saturating_sub(height));
    app.sidebar.status_top = top;
    lines.into_iter().skip(top).take(height).collect()
}

/// The Plan tab: the plan under review (the agent's last answer in plan
/// mode), rendered as the transcript renders Markdown, its window from the
/// tab's first line, bounded here.
fn plan_tab(app: &mut App, body: Rect) -> Vec<Line<'static>> {
    let t = app.theme();
    let width = body.width.saturating_sub(1).max(1);
    let Some(plan) = app.sidebar.plan.as_mut() else {
        return Vec::new();
    };
    let lines: Vec<Line<'static>> = crate::ui::markdown::render_markdown_in(&plan.text, width, t)
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(line.spans);
            Line::from(spans).style(line.style)
        })
        .collect();
    let height = usize::from(body.height);
    plan.top = plan.top.min(lines.len().saturating_sub(height));
    lines.into_iter().skip(plan.top).take(height).collect()
}

/// The Helper tab: the full view of the helper opened in the pane, its
/// header as the title line, its blocks under it scrolled by the tab's
/// own scroll (following new output while at the bottom), and its input
/// at the bottom; where the cursor is (column, line), while the pane has
/// the focus. With none open, the helpers' list ([`helper_list`]).
fn helper_tab(app: &mut App, body: Rect) -> HelperTab {
    let t = app.theme();
    let w = usize::from(body.width).max(4);
    let header = app.sidebar_helper();
    let fold = header.and_then(|id| match app.transcript.block(id) {
        Some(Block::Helper(fold)) => Some(fold.clone()),
        _ => None,
    });
    let (Some(header), Some(fold)) = (header, fold) else {
        let (lines, rows) = helper_list(app, body);
        return HelperTab {
            lines,
            cursor: None,
            rows,
        };
    };
    let title = helper_line(&fold, &fold.view_status_text(), w, "", "", t);
    // Ctrl-C (the pane focused) asked whether to stop it: the question
    // at the bottom, as under the view in place.
    let question = stop_question_lines(app.stop_confirmation_at(StopAt::Pane), w, t);
    let height = usize::from(body.height);
    // The helper's input at the bottom, under a rule: what the user
    // writes to it (the keys reach it while the pane has the focus), or
    // the dim line of a helper that takes no messages.
    app.set_helper_wrap(header, w.saturating_sub(2).max(1));
    let input_rows = usize::from(crate::ui::render::helper_input_rows(app, header))
        .min(height.saturating_sub(3).max(1));
    let (input, cursor) = crate::ui::render::helper_input_lines(app, header, input_rows, t);
    let rule = Line::styled("─".repeat(w), t.faint);
    let body_height = height.saturating_sub(1 + question.len() + 1 + input.len());
    let (rows, _) = app.transcript.helper_view_rows(header, body.width);
    let start = app.sidebar.helper_scroll.window(rows.len(), body_height);
    let mut lines = Vec::with_capacity(height);
    lines.push(title.patch_style(Modifier::REVERSED));
    lines.extend(rows.into_iter().skip(start).take(body_height));
    let shown = lines.len();
    lines.extend(std::iter::repeat_n(
        Line::default(),
        (1 + body_height).saturating_sub(shown),
    ));
    lines.extend(question);
    lines.push(rule);
    let input_top = lines.len();
    lines.extend(input);
    let cursor = cursor
        .filter(|_| app.sidebar_focused())
        .map(|(col, row)| (col, input_top + row));
    HelperTab {
        lines,
        cursor,
        rows: Vec::new(),
    }
}

/// The Helper tab as drawn.
struct HelperTab {
    lines: Vec<Line<'static>>,
    /// Where the cursor is (column, line), while the pane has the focus.
    cursor: Option<(usize, usize)>,
    /// The list's rows: the screen row and the helper's header.
    rows: Vec<(u16, BlockId)>,
}

/// The Helper tab's list: a heading with how many of the helpers are
/// live (and which rows show, when they do not all fit), then the helpers
/// the panel under the input lists, one row each as the panel draws it,
/// the selection reversed and kept in view; with none, a dim line saying
/// so. Each row's screen row and header, for the mouse.
fn helper_list(app: &mut App, body: Rect) -> (Vec<Line<'static>>, Vec<(u16, BlockId)>) {
    let t = app.theme();
    let w = usize::from(body.width).max(4);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let panel = app.helper_panel();
    if panel.is_empty() {
        let mut lines = vec![heading("Helpers".to_string(), t)];
        lines.extend(
            crate::ui::markdown::wrap_text(
                "No helpers yet: the agent starts them with assign.",
                w.saturating_sub(2).max(1),
            )
            .into_iter()
            .map(|text| Line::styled(format!("  {text}"), dim)),
        );
        return (lines, Vec::new());
    }
    let live = panel
        .iter()
        .filter(|id| {
            matches!(app.transcript.block(**id), Some(Block::Helper(fold)) if app.transcript.helper_live(fold))
        })
        .count();
    let selected = app
        .panel_selection()
        .and_then(|id| panel.iter().position(|p| *p == id));
    // The rows under the heading, the selection in view.
    let room = usize::from(body.height).saturating_sub(1).max(1);
    let mut first = app
        .sidebar
        .helper_list_top
        .min(panel.len().saturating_sub(room));
    if let Some(at) = selected {
        if at < first {
            first = at;
        } else if at >= first + room {
            first = at + 1 - room;
        }
    }
    app.sidebar.helper_list_top = first;
    let last = (first + room).min(panel.len());
    let mut title = format!("Helpers · {live} live");
    if first > 0 || last < panel.len() {
        title.push_str(&format!(" · {}–{last} of {}", first + 1, panel.len()));
    }
    let mut lines = vec![heading(title, t)];
    let mut rows = Vec::new();
    for (i, id) in panel.iter().enumerate().take(last).skip(first) {
        if let Some(line) = panel_row(app, *id, w, selected == Some(i)) {
            let y = body
                .y
                .saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
            rows.push((y, *id));
            lines.push(line);
        }
    }
    (lines, rows)
}
