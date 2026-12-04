//! Code blocks in an answer: drawn from the conversation's left column,
//! and copied by a drag as the code, not as the rows drawn.

use super::*;
use ratatui::buffer::Buffer;

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, app, Instant::now()))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Row `y`'s cells `from..to` as text, trailing blanks trimmed.
fn cells(buffer: &Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to)
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// The first row whose cells `0..to` start with `start`.
fn row_starting(buffer: &Buffer, to: u16, start: &str) -> u16 {
    (0..buffer.area.height)
        .find(|y| cells(buffer, *y, 0, to).starts_with(start))
        .unwrap_or_else(|| panic!("no row starts with {start:?}"))
}

const ANSWER: &str = "Run this:\n\n```bash\ncargo test --all\n```\n\nThen look.";

/// The first character of a code line is in column 0 of the
/// conversation, its fences too; the prose keeps its margin. With the
/// side pane open the conversation is the left part: still column 0.
#[test]
fn a_code_line_starts_in_column_0_and_the_prose_keeps_its_margin() {
    for pane in [false, true] {
        let mut app = App::new(StatusInfo::default()).with_sidebar(pane);
        app.transcript.push(Block::Assistant { md: ANSWER.into() });
        let buffer = draw(&mut app, 120, 24);
        let to = if pane { 71 } else { 120 };
        let code = row_starting(&buffer, to, "cargo");
        assert_eq!(cells(&buffer, code, 0, to), "cargo test --all", "{pane}");
        assert_eq!(buffer[(0, code)].symbol(), "c");
        assert_eq!(cells(&buffer, code - 1, 0, to), "```bash");
        assert_eq!(cells(&buffer, code + 1, 0, to), "```");
        assert_eq!(cells(&buffer, code - 3, 0, to), "• Run this:");
        assert_eq!(cells(&buffer, code + 3, 0, to), "  Then look.");
        // Nothing after the code: no padding, no background.
        assert_eq!(buffer[(17, code)].symbol(), " ");
        assert_eq!(buffer[(17, code)].bg, ratatui::style::Color::Reset);
    }
}

/// An answer that opens with a code block has no bullet: its fence is in
/// column 0 as well.
#[test]
fn an_answer_that_opens_with_code_starts_with_its_fence() {
    let mut app = App::new(StatusInfo::default());
    app.transcript.push(Block::Assistant {
        md: "```\nls\n```\ndone".into(),
    });
    let buffer = draw(&mut app, 60, 12);
    let fence = row_starting(&buffer, 60, "```");
    assert_eq!(cells(&buffer, fence + 1, 0, 60), "ls");
    assert_eq!(cells(&buffer, fence + 2, 0, 60), "```");
    assert_eq!(cells(&buffer, fence + 4, 0, 60), "  done");
}

/// A drag over the two rows of one wrapped code line copies the one
/// line; a drag over a soft-wrapped paragraph copies it without the
/// margin, its rows joined by a space; a drag over prose, a code block
/// and prose copies each as written, the fences included.
#[test]
fn a_drag_copies_code_lines_whole_and_prose_without_the_margin() {
    let mut app = App::new(StatusInfo::default());
    app.transcript.push(Block::Assistant {
        md: "alpha beta gamma delta epsilon zeta\n\n```\necho 0123456789abcdefghij\n```\n\nThen look."
            .into(),
    });
    let buffer = draw(&mut app, 20, 16);
    let code = row_starting(&buffer, 20, "echo");
    assert_eq!(cells(&buffer, code, 0, 20), "echo 0123456789abcde");
    assert_eq!(cells(&buffer, code + 1, 0, 20), "fghij");
    app.update(down(code, 0));
    app.update(drag(code + 1, 4));
    app.update(up(code + 1, 4));
    assert_eq!(
        app.take_clipboard_text().as_deref(),
        Some("echo 0123456789abcdefghij")
    );

    let first = row_starting(&buffer, 20, "• alpha");
    assert_eq!(cells(&buffer, first + 1, 0, 20), "  delta epsilon zeta");
    app.update(down(first, 0));
    app.update(drag(first + 1, 19));
    app.update(up(first + 1, 19));
    assert_eq!(
        app.take_clipboard_text().as_deref(),
        Some("alpha beta gamma delta epsilon zeta")
    );

    // From the margin's second column (another cell: not a double click).
    let last = row_starting(&buffer, 20, "  Then");
    app.update(down(first, 1));
    app.update(drag(last, 19));
    app.update(up(last, 19));
    assert_eq!(
        app.take_clipboard_text().as_deref(),
        Some(
            "alpha beta gamma delta epsilon zeta\n\n```\necho 0123456789abcdefghij\n```\n\nThen look."
        )
    );
}
