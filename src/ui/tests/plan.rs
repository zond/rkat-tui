//! Plan mode's "Plan ready" question above the input: where it is drawn,
//! its keys, typing an answer instead, a dialog over it, and what ends it.

use super::*;
use crate::ui::plan::{PLAN_QUESTION_KEYS, PLAN_QUESTION_TITLE};

fn mode(mode: PermissionMode) -> Msg {
    Msg::Status(StatusUpdate::Mode {
        mode,
        paused: false,
        denials: crate::approval::desk::Denials {
            consecutive: 0,
            consecutive_limit: 3,
            total: 0,
            total_limit: 20,
        },
    })
}

/// An app in plan mode whose turn just ended with `plan`.
fn planned(plan: &str) -> App {
    let mut app = App::new(StatusInfo::default());
    app.update(mode(PermissionMode::Plan));
    submit(&mut app, "plan the refactor");
    app.update(answered(plan));
    app
}

const PLAN: &str = "1. Split the module\n2. Move the tests";

fn proceed(mode: PermissionMode) -> Vec<Effect> {
    vec![
        Effect::SetMode(mode),
        Effect::StartTurn(PROCEED_PROMPT.into()),
    ]
}

/// The question is a block directly above the input, no dialog: the
/// rows above it are still the transcript, the plan's last line just
/// over it, and the input's border just under it.
#[test]
fn the_question_sits_above_the_input_and_leaves_the_plan_in_view() {
    let mut app = planned(PLAN);
    assert!(app.modal.is_none());
    assert!(app.plan_question().is_some());
    let rows = screen(&mut app, 24);
    let title = rows
        .iter()
        .position(|row| row.contains(PLAN_QUESTION_TITLE))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[title + 1].contains("❯ 1. Proceed (switch to accept edits"));
    assert!(rows[title + 2].contains("  2. Keep planning (Esc)"));
    assert!(rows[title + 3].contains("  3. Proceed in manual mode"));
    assert!(rows[title + 4].contains(PLAN_QUESTION_KEYS));
    assert!(
        rows[title + 5].contains("───"),
        "the input's border: {rows:#?}"
    );
    let plan = rows
        .iter()
        .position(|row| row.contains("2. Move the tests"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(plan < title, "{rows:#?}");
    assert!(
        rows[..title]
            .iter()
            .any(|row| row.contains("1. Split the module"))
    );
    assert!(
        !rows.iter().any(|row| row.contains('┌')),
        "no dialog box: {rows:#?}"
    );
}

/// 1 proceeds in accept-edits mode, Down Down Enter in manual mode, 2
/// and Esc keep planning; a held key does not choose; Enter before a
/// move says to choose a row first; nothing asks outside plan mode or
/// after an empty answer.
#[test]
fn its_rows_and_keys_choose_as_the_dialog_did() {
    let mut app = planned(PLAN);
    app.quiet_past_arming();
    let mut held = KeyEvent::from(KeyCode::Char('1'));
    held.kind = KeyEventKind::Repeat;
    assert!(
        app.update(Msg::Key(held)).is_empty(),
        "a held key does not choose"
    );
    assert!(!app.is_running());

    let mut app = planned(PLAN);
    app.quiet_past_arming();
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        proceed(PermissionMode::AcceptEdits)
    );
    assert!(app.plan_question().is_none());
    assert!(app.is_running());

    let mut app = planned(PLAN);
    app.quiet_past_arming();
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert!(app.plan_question().is_none());
    assert!(!app.is_running());

    let mut app = planned(PLAN);
    app.quiet_past_arming();
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.plan_question().is_some_and(|q| q.enter_unmoved));
    let rows = screen(&mut app, 24).join("\n");
    assert!(rows.contains("↑/↓"), "{rows}");
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    let question = app.plan_question().copied().unwrap();
    assert_eq!((question.cursor, question.moved), (2, true));
    assert!(
        app.input.text().is_empty(),
        "the arrows were the question's"
    );
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        proceed(PermissionMode::Manual)
    );

    let mut app = planned(PLAN);
    app.quiet_past_arming();
    assert!(app.update(key(KeyCode::Char('2'))).is_empty());
    assert!(app.plan_question().is_none());
    assert!(app.input.text().is_empty());

    let app = planned("  ");
    assert!(app.plan_question().is_none());
    let mut app = App::new(StatusInfo::default());
    app.update(mode(PermissionMode::AcceptEdits));
    submit(&mut app, "y");
    app.update(answered("done"));
    assert!(app.plan_question().is_none());
}

/// Typing answers in words: the question goes as "keep planning" and
/// the text is the input's; so does a paste. Until the user has been
/// quiet a moment its picking keys do not pick: a digit types, Enter and
/// the arrows are dropped (and say so). With a draft in the input its
/// keys are the input's: a digit types, Enter sends the draft.
#[test]
fn typing_answers_in_words_and_it_arms_as_a_dialog_does() {
    let t0 = Instant::now();
    let mut app = App::new(StatusInfo::default());
    app.update(mode(PermissionMode::Plan));
    submit(&mut app, "plan it");
    app.update_at(answered(PLAN), t0);
    let soon = t0 + Duration::from_millis(50);
    assert!(app.update_at(key(KeyCode::Enter), soon).is_empty());
    assert!(app.update_at(key(KeyCode::Down), soon).is_empty());
    let question = app.plan_question().copied().unwrap();
    assert!(!question.moved && !question.enter_unmoved);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, &mut app, soon))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(text.contains(KEYS_IGNORED), "{text}");
    assert!(app.update_at(key(KeyCode::Char('1')), soon).is_empty());
    assert!(app.plan_question().is_none());
    assert_eq!(app.input.text(), "1");

    let mut app = planned(PLAN);
    app.quiet_past_arming();
    type_str(&mut app, "use a trait");
    assert!(app.plan_question().is_none());
    assert_eq!(app.input.text(), "use a trait");

    let mut app = planned(PLAN);
    app.update(Msg::Paste("why two modules?".into()));
    assert!(app.plan_question().is_none());
    assert_eq!(app.input.text(), "why two modules?");

    // A paste into the history search is no answer: the input is as it was.
    let mut app = planned(PLAN);
    app.update(ctrl('r'));
    assert!(app.search().is_some());
    app.update(Msg::Paste("plan".into()));
    assert!(app.plan_question().is_some());
    assert!(app.input.text().is_empty());

    // A draft typed while the turn ran.
    let mut app = App::new(StatusInfo::default());
    app.update(mode(PermissionMode::Plan));
    submit(&mut app, "plan it");
    type_str(&mut app, "draft");
    app.update(answered(PLAN));
    app.quiet_past_arming();
    assert!(app.plan_question().is_some());
    app.update(key(KeyCode::Char('1')));
    assert!(app.plan_question().is_none());
    assert_eq!(app.input.text(), "draft1");
}

/// The transcript scrolls while the question shows (PgUp/PgDn,
/// Shift+↑/↓, the wheel), and the question stays.
#[test]
fn the_transcript_scrolls_while_it_shows() {
    let mut app = App::new(StatusInfo::default());
    app.update(mode(PermissionMode::Plan));
    for i in 0..60 {
        app.transcript.push(user(&format!("message {i}")));
    }
    submit(&mut app, "plan it");
    app.update(answered(PLAN));
    app.quiet_past_arming();
    screen(&mut app, 24);
    app.update(key(KeyCode::PageUp));
    let paged = app.scroll.offset_from_bottom;
    assert!(paged > 0);
    app.update(Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)));
    assert!(app.scroll.offset_from_bottom > paged);
    app.update(mouse(MouseEventKind::ScrollUp, 3, 10));
    assert!(app.scroll.offset_from_bottom > paged + 1);
    app.update(key(KeyCode::PageDown));
    assert!(
        app.plan_question()
            .is_some_and(|q| q.cursor == 0 && !q.moved)
    );
    assert!(app.input.text().is_empty());
    let rows = screen(&mut app, 24);
    assert!(rows.iter().any(|row| row.contains(PLAN_QUESTION_TITLE)));
}

/// An approval dialog over the question takes the keys first and leaves
/// the question as it was once answered; a plan that ends while a dialog
/// is open asks once it closes.
#[test]
fn a_dialog_over_it_takes_the_keys_and_leaves_it() {
    let mut app = planned(PLAN);
    app.quiet_past_arming();
    app.update(Msg::Escalation(shell_prompt(), EscalationId(7)));
    app.quiet_past_arming();
    assert_eq!(
        app.update(key(KeyCode::Char('y'))),
        vec![Effect::RespondEscalation(
            EscalationId(7),
            EscalationAnswer::AllowOnce
        )]
    );
    assert!(app.modal.is_none());
    assert!(app.plan_question().is_some());
    assert_eq!(
        app.update(key(KeyCode::Char('3'))),
        proceed(PermissionMode::Manual)
    );

    let mut app = App::new(StatusInfo::default());
    app.update(mode(PermissionMode::Plan));
    submit(&mut app, "plan it");
    app.update(Msg::Escalation(shell_prompt(), EscalationId(8)));
    app.update(answered(PLAN));
    assert!(matches!(app.modal, Some(Modal::Escalation { .. })));
    assert!(app.plan_question().is_some());
    app.update(Msg::EscalationResolved(EscalationId(8)));
    assert!(app.modal.is_none());
    assert!(app.plan_question().is_some());
    let rows = screen(&mut app, 24);
    assert!(rows.iter().any(|row| row.contains(PLAN_QUESTION_TITLE)));
}

/// The question goes, unanswered, when a turn starts (another client's
/// too), when another mode is in force (another client's switch), on a
/// switch of conversation or agent, and on a reset transcript (a
/// reattach).
#[test]
fn it_goes_with_a_new_turn_a_mode_change_a_switch_and_a_reattach() {
    let mut app = planned(PLAN);
    app.update(Msg::RemoteTurn {
        prompt: Some("from another client".into()),
    });
    assert!(app.is_running());
    assert!(app.plan_question().is_none());

    let mut app = planned(PLAN);
    app.update(mode(PermissionMode::Auto));
    assert!(app.plan_question().is_none());

    let mut app = App::new(StatusInfo::default());
    app.update(Msg::Status(StatusUpdate::Session("s1".into())));
    app.update(mode(PermissionMode::Plan));
    submit(&mut app, "plan it");
    app.update(answered(PLAN));
    // The same conversation again (a reseat) keeps it.
    app.update(Msg::Status(StatusUpdate::Session("s1".into())));
    assert!(app.plan_question().is_some());
    app.update(Msg::Status(StatusUpdate::Session("s2".into())));
    assert!(app.plan_question().is_none());

    let mut app = App::new(StatusInfo::default());
    app.update(Msg::Status(StatusUpdate::Agent(Some("main-a".into()))));
    app.update(mode(PermissionMode::Plan));
    submit(&mut app, "plan it");
    app.update(answered(PLAN));
    app.update(Msg::Status(StatusUpdate::Agent(Some("main-b".into()))));
    assert!(app.plan_question().is_none());

    let mut app = planned(PLAN);
    app.update(Msg::ResetTranscript(Vec::new()));
    assert!(app.plan_question().is_none());
}
