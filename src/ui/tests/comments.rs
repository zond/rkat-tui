//! Comments on selected text (Alt+C): the dialog, the line above the
//! input, the review, and the message that carries them
//! ([`crate::ui::comments`]).

use super::*;

fn alt_c() -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT))
}

/// Draw the app, then drag over the row that shows `text` from its first
/// character to its last, as a user selects it; the copy is taken.
fn select(app: &mut App, text: &str) -> String {
    let rows = screen(app, 24);
    // Only the rows of the view a drag selects in (not a view's title,
    // the input or the panel).
    let area = app.mouse.transcript_area;
    let y = (usize::from(area.y)..usize::from(area.bottom()))
        .find(|y| rows[*y].contains(text))
        .unwrap_or_else(|| panic!("no row of the view shows {text:?}: {rows:#?}"));
    let x = rows[y].find(text).unwrap();
    let from = u16::try_from(rows[y][..x].chars().count()).unwrap();
    let to = from + u16::try_from(text.chars().count()).unwrap() - 1;
    let y = u16::try_from(y).unwrap();
    app.update(down(y, from));
    app.update(drag(y, to));
    app.update(up(y, to));
    app.take_clipboard_text()
        .unwrap_or_else(|| panic!("nothing copied over {text:?}"))
}

/// Select `text`, Alt+C, type `comment`, Enter.
fn comment_on(app: &mut App, text: &str, comment: &str) {
    select(app, text);
    app.update(alt_c());
    assert!(
        matches!(app.modal, Some(Modal::Comment(_))),
        "{:?}",
        app.modal
    );
    type_str(app, comment);
    app.update(key(KeyCode::Enter));
    assert!(app.modal.is_none(), "{:?}", app.modal);
}

fn the_app() -> App {
    let mut app = App::new(StatusInfo::default());
    app.transcript.push(Block::Assistant {
        md: "The parser keeps the old token.".into(),
    });
    app
}

/// A drag's copy is marked so its notice offers Alt+C (a `/copy` is
/// not); Alt+C while the selection shows opens the dialog with the very
/// text copied, dim, the field under it; the selection goes.
#[test]
fn a_drag_then_alt_c_opens_the_dialog_with_the_copied_text() {
    let mut app = the_app();
    let rows = screen(&mut app, 24);
    let y = rows.iter().position(|r| r.contains("The parser")).unwrap();
    let y = u16::try_from(y).unwrap();
    app.update(down(y, 2));
    app.update(drag(y, 11));
    app.update(up(y, 11));
    let copy = app.take_clipboard().unwrap();
    assert!(copy.commentable, "{copy:?}");
    // The answer's margin is not in it.
    assert_eq!(copy.text, "The parser");
    assert!(app.selection().is_some());
    app.update(alt_c());
    let Some(Modal::Comment(dialog)) = &app.modal else {
        panic!("{:?}", app.modal);
    };
    assert_eq!(dialog.quote, "The parser");
    assert!(dialog.field.is_empty());
    assert!(app.selection().is_none());
    let rows = screen(&mut app, 24);
    let (top, ..) = box_outline(&rows, " Comment ");
    assert!(rows[top + 1].contains("│The parser"), "{rows:#?}");
    assert!(rows[top + 3].contains("│Comment: ▏"), "{rows:#?}");
    assert!(
        rows.iter()
            .any(|r| r.contains("Enter attaches it to your next message")),
        "{rows:#?}"
    );
    // `/copy` copies without the offer.
    app.update(key(KeyCode::Esc));
    submit(&mut app, "/copy");
    assert!(!app.take_clipboard().unwrap().commentable);
}

/// A long selection shows its first lines and how many more there are.
#[test]
fn a_long_quote_shows_its_first_lines_and_the_count_of_the_rest() {
    let mut app = App::new(StatusInfo::default());
    let lines: Vec<String> = (1..=9).map(|n| format!("line {n}")).collect();
    app.transcript.push(Block::Assistant {
        md: lines.join("\n\n"),
    });
    let rows = screen(&mut app, 30);
    let first = rows.iter().position(|r| r.contains("line 1")).unwrap();
    let last = rows.iter().position(|r| r.contains("line 9")).unwrap();
    app.update(down(u16::try_from(first).unwrap(), 2));
    app.update(drag(u16::try_from(last).unwrap(), 20));
    app.update(up(u16::try_from(last).unwrap(), 20));
    app.update(alt_c());
    let rows = screen(&mut app, 30).join("\n");
    assert!(rows.contains("│line 1"), "{rows}");
    assert!(!rows.contains("│line 9"), "{rows}");
    // Nine lines and the blank ones between them: six shown.
    assert!(rows.contains("… 11 more lines"), "{rows}");
}

/// Enter saves the comment; a dim line above the input counts the
/// comments (one, then two) and names Alt+C. Esc drops a comment.
#[test]
fn enter_saves_the_comment_and_the_line_above_the_input_counts_them() {
    let mut app = the_app();
    comment_on(&mut app, "old token", "why keep it?");
    assert_eq!(
        app.comments(),
        [crate::ui::comments::Comment {
            quote: "old token".into(),
            text: "why keep it?".into(),
        }]
    );
    let rows = screen(&mut app, 24);
    let at = rows
        .iter()
        .position(|r| r == "1 comment attached · Alt+C to review")
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[at + 2].starts_with('›'), "{rows:#?}");
    // Esc drops what was written.
    select(&mut app, "parser");
    app.update(alt_c());
    type_str(&mut app, "never mind");
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(app.comments().len(), 1);
    // An empty comment is kept: the quote alone.
    comment_on(&mut app, "parser", "");
    assert_eq!(app.comments()[1].text, "");
    let rows = screen(&mut app, 24);
    assert!(
        rows.iter()
            .any(|r| r == "2 comments attached · Alt+C to review"),
        "{rows:#?}"
    );
}

/// The next message carries the comments ahead of what was typed, in the
/// one format, and they are gone after it; the transcript shows the
/// message as sent.
#[test]
fn the_next_message_carries_the_comments_and_clears_them() {
    let mut app = the_app();
    comment_on(&mut app, "old token", "why keep it?");
    comment_on(&mut app, "parser", "");
    assert_eq!(
        submit(&mut app, "fix it"),
        vec![Effect::StartTurn(
            "> old token\n\nwhy keep it?\n\n> parser\n\nfix it".into()
        )]
    );
    assert!(app.comments().is_empty());
    assert!(app.transcript.iter().any(|(_, block)| matches!(
        block,
        Block::User { text } if text.starts_with("> old token") && text.ends_with("fix it")
    )));
    let rows = screen(&mut app, 24);
    assert!(
        !rows.iter().any(|r| r.contains("attached · Alt+C")),
        "{rows:#?}"
    );
}

/// Enter on an empty input with comments attached sends them alone;
/// with none it still sends nothing.
#[test]
fn enter_on_an_empty_input_sends_the_comments_alone() {
    let mut app = the_app();
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    comment_on(&mut app, "old token", "why?");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::StartTurn("> old token\n\nwhy?".into())]
    );
    assert!(app.comments().is_empty());
}

/// A `!` command, a slash command and a skill call do not take the
/// comments: they wait for the next message.
#[test]
fn a_shell_line_a_command_and_a_skill_call_leave_the_comments_attached() {
    let mut app = the_app();
    comment_on(&mut app, "old token", "why?");
    assert_eq!(submit(&mut app, "!ls"), vec![run_shell(1, "ls")]);
    app.update(shell_done(1, "a\n"));
    assert_eq!(app.comments().len(), 1);
    submit(&mut app, "/context");
    assert_eq!(app.comments().len(), 1);
    let fx = submit(&mut app, "/frob now");
    no_skill(&mut app, &fx);
    assert_eq!(app.comments().len(), 1);
    assert_eq!(
        submit(&mut app, "go"),
        vec![Effect::StartTurn("> old token\n\nwhy?\n\ngo".into())]
    );
}

/// A message typed while a turn runs is queued behind it: the comments
/// go with it, composed into its text when it was sent.
#[test]
fn a_message_queued_behind_a_running_turn_carries_the_comments() {
    let mut app = running_app();
    app.transcript.push(Block::Assistant {
        md: "Looking at the parser now.".into(),
    });
    comment_on(&mut app, "parser", "the lexer too");
    let fx = submit(&mut app, "and tests");
    let [Effect::Steer { text, .. }] = &fx[..] else {
        panic!("{fx:?}");
    };
    assert_eq!(text, "> parser\n\nthe lexer too\n\nand tests");
    assert!(app.comments().is_empty());
}

/// With no selection Alt+C reviews the comments: Enter edits one in the
/// dialog, filled in (the review comes back on it); `d` asks, `y`
/// removes; the last one removed closes the review. With no selection
/// and no comment Alt+C says how to comment.
#[test]
fn the_review_edits_and_removes_comments() {
    let mut app = the_app();
    app.update(alt_c());
    assert!(app.modal.is_none());
    assert!(
        last_notice(&app).is_some_and(|(_, text)| text.contains("select text with the mouse")),
        "{:?}",
        last_notice(&app)
    );
    comment_on(&mut app, "old token", "first");
    comment_on(&mut app, "parser", "second");
    app.update(alt_c());
    let Some(Modal::List(picker)) = &app.modal else {
        panic!("{:?}", app.modal);
    };
    assert_eq!(picker.kind, PickerKind::Comments);
    let rows = screen(&mut app, 24).join("\n");
    assert!(rows.contains("“old token” first"), "{rows}");
    assert!(rows.contains("“parser” second"), "{rows}");
    // Enter on the second: its dialog, filled in.
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    let Some(Modal::Comment(dialog)) = &app.modal else {
        panic!("{:?}", app.modal);
    };
    assert_eq!(dialog.field, "second");
    assert_eq!(dialog.quote, "parser");
    assert!(screen(&mut app, 24).join("\n").contains(" Edit comment "));
    app.update(ctrl('u'));
    type_str(&mut app, "changed");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.comments()[1].text, "changed");
    // The review again, on the comment edited.
    let Some(Modal::List(picker)) = &app.modal else {
        panic!("{:?}", app.modal);
    };
    assert_eq!(picker.cursor.index(), 1);
    // Esc in an edit keeps the comment as it was.
    app.update(key(KeyCode::Enter));
    type_str(&mut app, " more");
    app.update(key(KeyCode::Esc));
    assert_eq!(app.comments()[1].text, "changed");
    assert!(matches!(app.modal, Some(Modal::List(_))));
    // `d` asks; `n` keeps, `y` removes.
    app.update(key(KeyCode::Char('d')));
    app.update(key(KeyCode::Char('n')));
    assert_eq!(app.comments().len(), 2);
    app.update(key(KeyCode::Char('d')));
    app.update(key(KeyCode::Char('y')));
    assert_eq!(app.comments().len(), 1);
    assert_eq!(app.comments()[0].text, "first");
    let Some(Modal::List(picker)) = &app.modal else {
        panic!("{:?}", app.modal);
    };
    assert_eq!(picker.rows.len(), 1);
    // Delete does the same; the last one gone closes the review.
    app.update(key(KeyCode::Delete));
    app.update(key(KeyCode::Char('y')));
    assert!(app.comments().is_empty());
    assert!(app.modal.is_none());
}

/// With a selection held and comments waiting, Alt+C comments on the
/// selection (the review is reachable once the selection is gone, or
/// with `/comments`).
#[test]
fn alt_c_with_a_selection_comments_even_when_comments_wait() {
    let mut app = the_app();
    comment_on(&mut app, "old token", "first");
    select(&mut app, "parser");
    app.update(alt_c());
    assert!(matches!(app.modal, Some(Modal::Comment(_))));
    app.update(key(KeyCode::Esc));
    // The selection went with the dialog: `/comments` reviews them.
    submit(&mut app, "/comments");
    assert!(matches!(&app.modal, Some(Modal::List(p)) if p.kind == PickerKind::Comments));
}

/// `/comments` with none attached says so.
#[test]
fn slash_comments_with_none_says_so() {
    let mut app = the_app();
    submit(&mut app, "/comments");
    assert!(app.modal.is_none());
    assert_eq!(
        last_notice(&app),
        Some((NoticeLevel::Info, "no comments attached".into()))
    );
}

/// In a helper's full view the comments made there join the one list,
/// show above its input, and go with what is sent to that helper (an
/// empty draft sends them alone); the main draft is not touched.
#[test]
fn the_helper_input_sends_the_comments_to_the_helper() {
    let (mut app, _, fork) = helper_app();
    app.transcript.push(Block::Assistant {
        md: "The parser keeps the old token.".into(),
    });
    comment_on(&mut app, "old token", "first");
    type_str(&mut app, "main draft");
    app.helpers_command(HelpersCommand::Pick);
    app.quiet_past_arming();
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.helper_view(), Some(fork));
    let rows = screen(&mut app, 24);
    assert!(
        rows.iter()
            .any(|r| r == "1 comment attached · Alt+C to review"),
        "{rows:#?}"
    );
    // A selection in the view: the same list.
    let quote = select(&mut app, "find *");
    app.update(alt_c());
    assert!(
        matches!(&app.modal, Some(Modal::Comment(d)) if d.quote == quote),
        "{:?}",
        app.modal
    );
    type_str(&mut app, "this call");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.comments().len(), 2);
    type_str(&mut app, "check");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::HelperSend {
            id: 0,
            path: vec!["fork-1".into()],
            text: format!("> old token\n\nfirst\n\n> {quote}\n\nthis call\n\ncheck"),
        }]
    );
    assert!(app.comments().is_empty());
    assert_eq!(app.input.text(), "main draft");
    // With none, an empty draft sends nothing; with one, it alone.
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    comment_on(&mut app, "find *", "");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::HelperSend {
            id: 1,
            path: vec!["fork-1".into()],
            text: format!("> {quote}"),
        }]
    );
    assert!(app.comments().is_empty());
    assert_eq!(app.input.text(), "main draft");
}
