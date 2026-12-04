//! Drawing a file tab (the file with line numbers, highlighted, or a
//! Markdown file rendered) and the Files tab (what this conversation's
//! file tools read or wrote).

use std::sync::Arc;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::daemon::protocol::FilePreview;
use crate::ui::App;
use crate::ui::highlight::{HIGHLIGHT_MAX_BYTES, SynRole};
use crate::ui::markdown::{display_width, sanitize, truncate_to_width, wrap_text};
use crate::ui::sidebar::files::{FileState, Painted, Rendered};
use crate::ui::theme::Theme;

/// Bytes in words (`12 KiB`, `3.4 MiB`).
#[must_use]
pub fn size_words(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes < KIB {
        format!("{bytes} bytes")
    } else if bytes < MIB {
        format!("{} KiB", bytes.div_ceil(KIB))
    } else {
        let tenths = (bytes * 10).div_ceil(MIB);
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    }
}

/// The style a highlighted piece of `role` takes in theme `t`.
fn role_style(role: SynRole, t: &Theme) -> Style {
    match role {
        SynRole::Plain => Style::default(),
        SynRole::Comment => t.syn_comment,
        SynRole::String => t.syn_string,
        SynRole::Keyword => t.syn_keyword,
        SynRole::Number => t.syn_number,
        SynRole::Function => t.syn_function,
        SynRole::Type => t.syn_type,
    }
}

/// The line `raw` cut into stretches styled by the highlighted line
/// `roles`: each highlighted piece gives the style of as many bytes of
/// `raw` as its own text has. The text is always `raw`'s: a highlight of
/// another version of the file can only colour it wrongly, never show
/// other words; what the pieces do not cover is plain.
fn colour<'a>(
    raw: &'a str,
    roles: Option<&[(SynRole, String)]>,
    t: &Theme,
) -> Vec<(Style, &'a str)> {
    let Some(roles) = roles else {
        return vec![(Style::default(), raw)];
    };
    let mut out = Vec::new();
    let mut at = 0;
    for (role, text) in roles {
        let end = (at + text.len()).min(raw.len());
        let Some(stretch) = raw.get(at..end) else {
            break;
        };
        if !stretch.is_empty() {
            out.push((role_style(*role, t), stretch));
        }
        at = end;
    }
    if let Some(rest) = raw.get(at..)
        && !rest.is_empty()
    {
        out.push((Style::default(), rest));
    }
    out
}

/// `pieces` in at most `width` columns: cut with a faint `…` when longer.
fn fit<'a>(
    pieces: impl Iterator<Item = (Style, &'a str)>,
    width: usize,
    t: &Theme,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut used = 0;
    for (style, text) in pieces {
        let text = sanitize(text);
        let w = display_width(&text);
        if used + w <= width {
            used += w;
            spans.push(Span::styled(text, style));
            continue;
        }
        let room = width.saturating_sub(used);
        let cut = truncate_to_width(&text, room);
        // `truncate_to_width` ends a cut with `…` of the piece's own
        // style: the mark is faint instead.
        let kept = cut.strip_suffix('…').unwrap_or(&cut).to_string();
        spans.push(Span::styled(kept, style));
        spans.push(Span::styled("…", t.faint));
        return spans;
    }
    spans
}

/// The file tab `id`: a title row (the path, its size, what is cut or
/// plain), then the file from the tab's first line. The first line is
/// bounded here, and a Markdown rendering kept for the next frame.
pub(super) fn file_tab(
    app: &mut App,
    id: u64,
    body: Rect,
) -> (Vec<Line<'static>>, Option<Picture>) {
    let t = app.theme();
    let w = usize::from(body.width).max(4);
    let height = usize::from(body.height);
    let dim = Style::default().add_modifier(Modifier::DIM);
    // An image: its picture fitted under the title row (asked for off the
    // UI thread when it is not there yet), unless `ui.images = off`.
    let picture_area = Rect {
        y: body.y.saturating_add(1),
        height: body.height.saturating_sub(1),
        ..body
    };
    let images = app.sidebar.images;
    let halfblocks = app.image_halfblocks();
    let colourless = app.images_colourless();
    let picture = (images.mode != crate::config::ImagesMode::Off && colourless.is_none())
        .then(|| app.image_for(id, picture_area.width, picture_area.height))
        .flatten();
    // A dialog over the pane: a graphics image is not drawn under it
    // (half-blocks are cells the dialog covers).
    let covered = app.modal.is_some() && !halfblocks;
    let Some(tab) = app.sidebar.files.tab_mut(id) else {
        return (Vec::new(), None);
    };
    let mut drawn: Option<Picture> = None;
    // Drawn: seen.
    tab.unseen = false;
    // A path is the agent's or the file system's words: sanitised (a
    // control or bidi character is `�`) before it is measured or drawn.
    let mut title = format!(" {}", sanitize(tab.display()).replace('\n', "\u{fffd}"));
    let markdown = tab.is_markdown();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let body_height = height.saturating_sub(1);
    let message = |text: String| -> Vec<Line<'static>> {
        wrap_text(&text, w.saturating_sub(1).max(1))
            .into_iter()
            .map(|line| Line::styled(format!(" {line}"), dim))
            .collect()
    };
    match &tab.state {
        FileState::Loading => title.push_str(" · reading…"),
        FileState::Failed(why) => lines = message(format!("not read: {why}. F5 tries again.")),
        FileState::Read(preview) => match preview {
            FilePreview::Text {
                text,
                truncated,
                file,
            } => {
                let count = text.lines().count();
                title.push_str(&format!(" · {count} lines"));
                if *truncated {
                    title.push_str(&format!(
                        " · the first {} of {}",
                        size_words(crate::daemon::preview::PREVIEW_TEXT_BYTES),
                        size_words(file.len)
                    ));
                }
                if text.len() > HIGHLIGHT_MAX_BYTES {
                    let what = if tab.markdown_name() {
                        "Markdown shown as plain text"
                    } else {
                        "plain"
                    };
                    title.push_str(&format!(
                        " · {what}: over {} is not highlighted",
                        size_words(HIGHLIGHT_MAX_BYTES as u64)
                    ));
                }
                if markdown {
                    let fresh = tab
                        .rendered
                        .as_ref()
                        .is_some_and(|r| r.width == body.width && r.theme == *t);
                    if !fresh {
                        let rendered = crate::ui::markdown::render_markdown_in(text, body.width, t);
                        tab.rendered = Some(Rendered {
                            width: body.width,
                            theme: *t,
                            lines: rendered.into(),
                        });
                    }
                    let rendered = tab.rendered.as_ref().map(|r| Arc::clone(&r.lines));
                    let rendered = rendered.unwrap_or_else(|| Arc::from(Vec::new()));
                    tab.top = tab.top.min(rendered.len().saturating_sub(body_height));
                    lines.extend(rendered.iter().skip(tab.top).take(body_height).cloned());
                } else {
                    tab.top = tab.top.min(count.saturating_sub(body_height));
                    let gutter = count.max(1).to_string().len();
                    let room = w.saturating_sub(gutter + 1);
                    let highlighted = match &tab.painted {
                        Painted::Lines(lines) => Some(Arc::clone(lines)),
                        Painted::NotYet | Painted::Plain | Painted::Failed => None,
                    };
                    for (n, raw) in text.lines().enumerate().skip(tab.top).take(body_height) {
                        let mut spans = vec![Span::styled(format!("{:>gutter$} ", n + 1), t.faint)];
                        // The text drawn is the text read; the highlight
                        // gives only the colours of its stretches.
                        let roles = highlighted.as_ref().and_then(|lines| lines.get(n));
                        let pieces = colour(raw, roles.map(Vec::as_slice), t);
                        spans.extend(fit(pieces.into_iter(), room, t));
                        lines.push(Line::from(spans));
                    }
                }
            }
            FilePreview::Image {
                file,
                format,
                base64,
                too_large,
            } => {
                title.push_str(&format!(" · {}", format.name()));
                if let Some((_, decoded)) = &tab.image.ready {
                    title.push_str(&format!(" · {}×{} px", decoded.width, decoded.height));
                }
                title.push_str(&format!(" · {}", size_words(file.len)));
                let what = format!("An image ({}, {})", format.name(), size_words(file.len));
                if images.mode == crate::config::ImagesMode::Off {
                    lines = message(format!("{what}: ui.images = off draws none."));
                } else if !format.drawable() {
                    lines = message(format!(
                        "{what}: the side pane draws PNG, JPEG, GIF and WebP images."
                    ));
                } else if *too_large || base64.is_none() {
                    lines = message(format!(
                        "{what}: over the {} the side pane reads of an image.",
                        size_words(crate::daemon::preview::PREVIEW_IMAGE_BYTES)
                    ));
                } else if let Some(why) = colourless {
                    lines = message(format!("{what}: not drawn: {why}."));
                } else if let Some(why) = &tab.image.failed {
                    lines = message(format!("Not drawn: {why}. F5 tries again."));
                } else if covered {
                    lines = message("(behind the dialog)".to_string());
                } else if let Some(decoded) = picture {
                    drawn = Some(Picture {
                        decoded,
                        area: picture_area,
                    });
                } else {
                    lines = message("drawing…".to_string());
                }
                // Not asked this run (the pane was off at start, or the
                // setting was not `auto` then): a restart may do better.
                if images.support.askable
                    && !images.support.queried
                    && halfblocks
                    && images.mode == crate::config::ImagesMode::Auto
                {
                    title.push_str(" · restart with the side pane on for full image quality");
                }
            }
            FilePreview::Binary { file } => {
                lines = message(format!(
                    "A binary file ({}): not shown.",
                    size_words(file.len)
                ));
            }
            FilePreview::TooLarge { file } => {
                lines = message(format!(
                    "Too large to preview ({}; at most {} is read).",
                    size_words(file.len),
                    size_words(crate::daemon::preview::PREVIEW_MAX_FILE)
                ));
            }
            FilePreview::Directory { .. } => {
                lines = message("A directory: /open names a file in it.".to_string());
            }
            FilePreview::NotFound { .. } => lines = message("No such file.".to_string()),
            FilePreview::NotPermitted { why, .. } => lines = message(format!("Not shown: {why}.")),
            FilePreview::Unreadable { why, .. } => lines = message(format!("Not read: {why}.")),
        },
    }
    if tab.reloading {
        title.push_str(" · reading again…");
    }
    if tab.gone {
        title.push_str(" · deleted or moved since it was read (F5 reads it again)");
    }
    let mut out = Vec::with_capacity(height);
    out.push(Line::styled(
        truncate_to_width(&title, w),
        Style::default().add_modifier(Modifier::REVERSED),
    ));
    out.extend(lines);
    (out, drawn)
}

/// An image to draw over a tab's body after its lines.
pub(in crate::ui) struct Picture {
    pub(in crate::ui) decoded: crate::ui::images::Decoded,
    pub(in crate::ui) area: Rect,
}

/// The Files tab: the files this conversation's file tools read or
/// wrote, the latest first, an edited one marked `✎`; the highlighted
/// row reversed while the pane has the focus. With the rows' screen
/// lines and the path each showed, for the mouse (a click opens the path
/// the row showed, however the list changed since).
pub(super) fn files_tab(
    app: &mut App,
    body: Rect,
    focused: bool,
) -> (Vec<Line<'static>>, Vec<(u16, String)>) {
    let t = app.theme();
    let w = usize::from(body.width).max(4);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let rows = app.file_rows();
    let mut lines = vec![Line::styled(
        truncate_to_width(" Files read or edited in this conversation", w),
        t.accent.add_modifier(Modifier::BOLD),
    )];
    if rows.is_empty() {
        lines.extend(
            wrap_text(
                "None yet: the files the agent's file tools read or edit show here; Enter (or a click) opens one, /open opens any.",
                w.saturating_sub(1).max(1),
            )
            .into_iter()
            .map(|line| Line::styled(format!(" {line}"), dim)),
        );
        return (lines, Vec::new());
    }
    let files = &mut app.sidebar.files;
    files.selected = files.selected.min(rows.len() - 1);
    let height = usize::from(body.height).saturating_sub(1).max(1);
    // The highlighted row stays in view.
    if files.selected < files.list_top {
        files.list_top = files.selected;
    } else if files.selected >= files.list_top + height {
        files.list_top = files.selected + 1 - height;
    }
    files.list_top = files.list_top.min(rows.len().saturating_sub(height));
    let mut hits = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(files.list_top).take(height) {
        let mark = if row.edited { "✎ " } else { "  " };
        // The agent's words: sanitised before they are measured or drawn.
        let path = sanitize(&row.path).replace('\n', "\u{fffd}");
        let text = truncate_to_width(&format!(" {mark}{path}"), w);
        let mut line = Line::raw(text);
        if index == files.selected {
            line = line.patch_style(if focused {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            });
        }
        let y = body
            .y
            .saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
        hits.push((y, row.path.clone()));
        lines.push(line);
    }
    (lines, hits)
}
