//! Drawing the side pane: the divider, the tab bar and the tab's view,
//! and the record of where they went for the mouse
//! ([`App::set_sidebar_frame`]). A tab's view is one function here.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{PaneFrame, PaneTab};
use crate::ui::helpers::StopAt;
use crate::ui::markdown::{display_width, truncate_to_width};
use crate::ui::render::{checklist_line, context_segment, helper_line, stop_question_lines};
use crate::ui::theme::Theme;
use crate::ui::{App, Block};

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

    let (bar, tabs) = tab_bar(app.sidebar.tab, focused, pane, t);
    frame.render_widget(
        Paragraph::new(bar),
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
    let lines = match app.sidebar.tab {
        PaneTab::Status => status_tab(app, body),
        PaneTab::Helper => helper_tab(app, body),
    };
    frame.render_widget(Paragraph::new(lines), body);
    app.set_sidebar_frame(Some(PaneFrame {
        divider,
        pane,
        tabs,
        body,
    }));
}

/// The tab bar: each tab's name, the current one reversed and bold while
/// the pane has the focus (underlined and bold while it has not), the
/// others faint; and each tab's columns.
fn tab_bar(
    current: PaneTab,
    focused: bool,
    pane: Rect,
    t: &Theme,
) -> (Line<'static>, Vec<(PaneTab, u16, u16)>) {
    let mut spans = Vec::new();
    let mut tabs = Vec::new();
    let mut x = pane.x;
    for tab in PaneTab::ALL {
        let label = format!(" {} ", tab.title());
        let width = u16::try_from(display_width(&label)).unwrap_or(u16::MAX);
        let style = match (tab == current, focused) {
            (true, true) => t.accent.add_modifier(Modifier::REVERSED | Modifier::BOLD),
            (true, false) => Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            (false, _) => t.faint,
        };
        tabs.push((tab, x, x.saturating_add(width)));
        x = x.saturating_add(width + 1);
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    (Line::from(spans), tabs)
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
/// or hidden under the input), then the helpers the panel lists. Its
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
    lines.push(Line::default());
    let panel = app.helper_panel();
    let live = panel
        .iter()
        .filter(|id| {
            matches!(app.transcript.block(**id), Some(Block::Helper(fold)) if app.transcript.helper_live(fold))
        })
        .count();
    lines.push(heading(
        if panel.is_empty() {
            "Helpers".to_string()
        } else {
            format!("Helpers · {live} live")
        },
        t,
    ));
    if panel.is_empty() {
        lines.push(Line::styled("  none", dim));
    }
    for id in &panel {
        if let Some(Block::Helper(fold)) = app.transcript.block(*id) {
            let indent = "  ".repeat(fold.depth);
            let mut line = helper_line(fold, &fold.panel_status_text(), w, &indent, "", t);
            if !app.transcript.helper_live(fold) {
                line = line.patch_style(Modifier::DIM);
            }
            lines.push(line);
        }
    }
    let height = usize::from(body.height);
    let top = app
        .sidebar
        .status_top
        .min(lines.len().saturating_sub(height));
    app.sidebar.status_top = top;
    lines.into_iter().skip(top).take(height).collect()
}

/// The Helper tab: the full view of the helper opened in the pane, its
/// header as the title line, its blocks under it scrolled by the tab's
/// own scroll (following new output while at the bottom); read-only.
/// With none open, how to open one.
fn helper_tab(app: &mut App, body: Rect) -> Vec<Line<'static>> {
    let t = app.theme();
    let w = usize::from(body.width).max(4);
    let header = app.sidebar_helper();
    let fold = header.and_then(|id| match app.transcript.block(id) {
        Some(Block::Helper(fold)) => Some(fold.clone()),
        _ => None,
    });
    let (Some(header), Some(fold)) = (header, fold) else {
        let dim = Style::default().add_modifier(Modifier::DIM);
        return crate::ui::markdown::wrap_text(
            "No helper open here. Ctrl+↓ selects one in the panel under the input and Enter opens it here; so does Enter in /helpers.",
            w.saturating_sub(1).max(1),
        )
        .into_iter()
        .map(|text| Line::styled(format!(" {text}"), dim))
        .collect();
    };
    let title = helper_line(&fold, &fold.view_status_text(), w, "", "", t);
    // Ctrl-C (the pane focused) asked whether to stop it: the question
    // at the bottom, as under the view in place.
    let question = stop_question_lines(app.stop_confirmation_at(StopAt::Pane), w, t);
    let height = usize::from(body.height);
    let body_height = height.saturating_sub(1 + question.len());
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
    lines
}
