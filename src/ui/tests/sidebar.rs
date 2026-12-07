//! The side pane: when it shows, its setting, command and keys, its
//! focus and tabs, the divider, the wheel, the narrower transcript, and
//! where a helper's full view opens.

use super::*;
use crate::ui::checklist::{ChecklistItem, ItemState};
use crate::ui::sidebar::{PaneTab, pane_width};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

/// Draw the whole app `width` columns wide.
fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, app, Instant::now()))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Row `y`'s cells `from..to` as text (trailing blanks trimmed).
fn cells(buffer: &Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to)
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Every row's cells `from..to`.
fn column_rows(buffer: &Buffer, from: u16, to: u16) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| cells(buffer, y, from, to))
        .collect()
}

fn alt(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

fn setting(on: bool) -> Msg {
    Msg::Setting {
        key: "ui.sidebar".into(),
        value: Some(on.to_string()),
    }
}

/// An app with the pane on, drawn 120 columns wide: the pane is 48
/// columns (40%), the divider at column 71, the pane from column 72.
fn pane_app() -> App {
    let mut app = App::new(StatusInfo::default()).with_sidebar(true);
    draw(&mut app, 120, 24);
    app
}

const DIVIDER_X: u16 = 71;
const PANE_X: u16 = 72;

#[test]
fn the_pane_s_width_is_its_share_bounded_by_both_minimums() {
    assert_eq!(pane_width(99, None), None);
    assert_eq!(pane_width(100, None), Some(39), "the conversation keeps 60");
    assert_eq!(pane_width(120, None), Some(48));
    assert_eq!(pane_width(200, None), Some(80));
    assert_eq!(pane_width(120, Some(10)), Some(30));
    assert_eq!(pane_width(120, Some(100)), Some(59));
    assert_eq!(pane_width(120, Some(40)), Some(40));
}

/// Under 100 columns the pane hides and the setting stays on; at 100 it
/// shows again; the divider and the tab bar are where the width says.
#[test]
fn the_pane_hides_under_100_columns_and_comes_back_when_wider() {
    let mut app = pane_app();
    assert!(app.sidebar_shown());
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(buffer[(DIVIDER_X, 0)].symbol(), "│");
    assert_eq!(buffer[(DIVIDER_X, 22)].symbol(), "│");
    assert!(
        cells(&buffer, 0, PANE_X, 120).starts_with(" Status   Helper"),
        "{:?}",
        cells(&buffer, 0, PANE_X, 120)
    );
    // The status bar spans the whole screen under the pane.
    assert_ne!(buffer[(DIVIDER_X, 23)].symbol(), "│");
    let buffer = draw(&mut app, 99, 24);
    assert!(!app.sidebar_shown());
    assert!(app.sidebar_enabled(), "the setting is untouched");
    assert!(
        (0..23).all(|y| !cells(&buffer, y, 0, 99).contains("Status")),
        "{:#?}",
        column_rows(&buffer, 0, 99)
    );
    let buffer = draw(&mut app, 100, 24);
    assert!(app.sidebar_shown());
    assert_eq!(buffer[(60, 0)].symbol(), "│");
    assert!(cells(&buffer, 0, 61, 100).starts_with(" Status"));
}

/// The setting's push shows or hides it; `/sidebar` toggles it, `on` and
/// `off` set it, Alt+S toggles it; each records the choice. On a narrow
/// terminal turning it on says why it does not show, and Alt+S leaves it
/// on.
#[test]
fn the_setting_the_command_and_alt_s_show_and_hide_the_pane() {
    let mut app = App::new(StatusInfo::default());
    draw(&mut app, 120, 24);
    assert!(!app.sidebar_shown());
    app.update(setting(true));
    assert!(app.sidebar_shown());
    app.update(setting(false));
    assert!(!app.sidebar_shown());
    assert_eq!(submit(&mut app, "/sidebar"), vec![Effect::SetSidebar(true)]);
    assert!(app.sidebar_shown());
    assert_eq!(
        submit(&mut app, "/sidebar on"),
        vec![Effect::SetSidebar(true)]
    );
    assert!(app.sidebar_shown());
    assert_eq!(
        submit(&mut app, "/sidebar off"),
        vec![Effect::SetSidebar(false)]
    );
    assert!(!app.sidebar_shown());
    assert!(submit(&mut app, "/sidebar wide").is_empty());
    assert!(!app.sidebar_enabled());
    assert_eq!(app.update(alt('s')), vec![Effect::SetSidebar(true)]);
    assert!(app.sidebar_shown());
    assert_eq!(app.update(alt('s')), vec![Effect::SetSidebar(false)]);
    assert!(!app.sidebar_shown());
    // Narrow: on, but not shown, and said why.
    draw(&mut app, 90, 24);
    assert_eq!(app.update(alt('s')), vec![Effect::SetSidebar(true)]);
    assert!(app.sidebar_enabled() && !app.sidebar_shown());
    let (_, text) = last_notice(&app).unwrap();
    assert!(
        text.contains("at least 100 columns") && text.contains("this one has 90"),
        "{text}"
    );
    // Alt+S again turns it off, narrow as the terminal is, and says
    // nothing more.
    let notices = app.transcript.blocks().len();
    assert_eq!(app.update(alt('s')), vec![Effect::SetSidebar(false)]);
    assert!(!app.sidebar_enabled());
    assert_eq!(app.transcript.blocks().len(), notices);
}

/// Alt+O moves the focus into the pane and back, Esc gives it back too;
/// the focused pane has a heavy divider and its tab reversed, which the
/// `mono` theme draws without colour; the input's title names the keys.
#[test]
fn alt_o_focuses_the_pane_and_mono_marks_it_without_colour() {
    let mut app = App::new(StatusInfo::default())
        .with_sidebar(true)
        .with_theme(
            Some(crate::ui::theme::ThemeName::Mono),
            crate::ui::theme::ThemeEnv::default(),
        );
    draw(&mut app, 120, 24);
    assert!(!app.sidebar_focused());
    app.update(alt('o'));
    assert!(app.sidebar_focused());
    let buffer = draw(&mut app, 120, 24);
    let divider = &buffer[(DIVIDER_X, 3)];
    assert_eq!(divider.symbol(), "┃");
    assert!(divider.modifier.contains(Modifier::BOLD));
    let tab = &buffer[(PANE_X + 1, 0)];
    assert_eq!(tab.symbol(), "S");
    assert!(
        tab.modifier.contains(Modifier::REVERSED | Modifier::BOLD),
        "{tab:?}"
    );
    for cell in [divider, tab] {
        assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset), "{cell:?}");
    }
    let rows = column_rows(&buffer, 0, DIVIDER_X);
    assert!(
        rows.iter()
            .any(|r| r.contains("side pane: ↑/↓ PgUp/PgDn scroll")),
        "{rows:#?}"
    );
    // Back: a light divider, the tab underlined, not reversed.
    app.update(alt('o'));
    assert!(!app.sidebar_focused());
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(buffer[(DIVIDER_X, 3)].symbol(), "│");
    let tab = &buffer[(PANE_X + 1, 0)];
    assert!(!tab.modifier.contains(Modifier::REVERSED), "{tab:?}");
    assert!(tab.modifier.contains(Modifier::UNDERLINED | Modifier::BOLD));
    // Esc gives the focus back too, and nothing else.
    app.update(alt('o'));
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert!(!app.sidebar_focused());
    // Off, Alt+O says how to show it.
    app.update(setting(false));
    app.update(alt('o'));
    assert!(!app.sidebar_focused());
    assert!(last_notice(&app).unwrap().1.contains("Alt+S or /sidebar"));
}

/// With the focus in the pane, Left/Right change the tab (wrapping);
/// a click on a tab selects it and focuses the pane.
#[test]
fn tabs_change_by_key_and_by_click() {
    let mut app = pane_app();
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    // Without the focus, Right moves the input's cursor.
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    app.update(alt('o'));
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Files);
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    app.update(key(KeyCode::Left));
    assert_eq!(app.sidebar_tab(), PaneTab::Files);
    app.update(key(KeyCode::Left));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    let buffer = draw(&mut app, 120, 24);
    assert!(cells(&buffer, 2, PANE_X, 120).contains("No helpers yet"));
    // Clicks: focus back on the conversation first.
    app.update(key(KeyCode::Esc));
    app.update(down(0, PANE_X + 2));
    app.update(up(0, PANE_X + 2));
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    assert!(app.sidebar_focused());
    // " Status " is columns 72..80, a space, then " Helper ".
    app.update(down(0, PANE_X + 10));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    // The space between the tabs selects nothing.
    app.update(down(0, PANE_X + 8));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    // A click in the conversation takes the focus back.
    app.update(down(5, 3));
    app.update(up(5, 3));
    assert!(!app.sidebar_focused());
}

/// The divider dragged resizes the pane, bounded by its minimum and the
/// conversation's; the width stays for the session, also when the
/// terminal changes, and a drag that did not start on it moves nothing.
#[test]
fn dragging_the_divider_resizes_the_pane_within_its_bounds() {
    let mut app = pane_app();
    app.update(down(5, DIVIDER_X));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(buffer[(DIVIDER_X, 5)].symbol(), "┃", "marked while dragged");
    app.update(drag(5, 80));
    assert_eq!(app.sidebar_width(), Some(39));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(buffer[(80, 0)].symbol(), "┃");
    // Too wide: the conversation keeps 60 columns.
    app.update(drag(5, 20));
    assert_eq!(app.sidebar_width(), Some(59));
    // Too narrow: the pane keeps 30.
    app.update(drag(5, 115));
    assert_eq!(app.sidebar_width(), Some(30));
    app.update(up(5, 115));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(buffer[(89, 0)].symbol(), "│");
    // Released: a drag elsewhere moves nothing.
    app.update(down(5, 10));
    app.update(drag(5, 50));
    app.update(up(5, 50));
    assert_eq!(app.sidebar_width(), Some(30));
    // A wider terminal keeps the width dragged to.
    let buffer = draw(&mut app, 150, 24);
    assert_eq!(buffer[(119, 0)].symbol(), "│");
}

/// The wheel scrolls what is under the pointer: over the pane its tab,
/// over the conversation the transcript.
#[test]
fn the_wheel_scrolls_the_pane_under_the_pointer_only() {
    let mut app = pane_app();
    let items = (0..40)
        .map(|i| ChecklistItem {
            text: format!("task {i}"),
            state: ItemState::Pending,
        })
        .collect();
    app.update(Msg::Checklist(Checklist::from_items(items)));
    for i in 0..40 {
        app.transcript.push(user(&format!("message {i}")));
    }
    let buffer = draw(&mut app, 120, 24);
    assert!(cells(&buffer, 1, PANE_X, 120).contains("model"));
    app.update(mouse(MouseEventKind::ScrollDown, 5, 100));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(app.sidebar.status_top, keymap::LINE_SCROLL);
    assert!(!cells(&buffer, 1, PANE_X, 120).contains("model"));
    assert!(app.scroll.follow, "the transcript did not move");
    // Over the conversation: the transcript scrolls, the pane does not.
    app.update(mouse(MouseEventKind::ScrollUp, 5, 10));
    assert_eq!(app.scroll.offset_from_bottom, keymap::LINE_SCROLL);
    assert_eq!(app.sidebar.status_top, keymap::LINE_SCROLL);
    // Down past the end stops at the last line.
    for _ in 0..40 {
        app.update(mouse(MouseEventKind::ScrollDown, 5, 100));
    }
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("task 39"), "{pane}");
    assert!(
        !pane.contains("Helpers"),
        "the helpers are the Helper tab's: {pane}"
    );
    // With the focus, the keys scroll it too.
    app.update(alt('o'));
    app.update(key(KeyCode::Home));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(app.sidebar.status_top, 0);
    assert!(cells(&buffer, 1, PANE_X, 120).contains("model"));
}

/// With the pane shown the transcript is laid out at the conversation's
/// width (a long message wraps into more rows, none crosses the
/// divider), and a click on a helper's header still unfolds it.
#[test]
fn the_transcript_wraps_to_the_narrower_width_and_clicks_still_hit() {
    let (mut app, scout, _) = helper_app();
    app.update(setting(true));
    app.transcript.push(user(&"word ".repeat(40)));
    let wide = draw(&mut app, 120, 30);
    let long = |b: &Buffer, to: u16| {
        column_rows(b, 0, to)
            .iter()
            .filter(|r| r.contains("word"))
            .count()
    };
    let narrow = long(&wide, DIVIDER_X);
    assert!((0..29).all(|y| wide[(DIVIDER_X, y)].symbol() == "│"));
    app.update(setting(false));
    let full = draw(&mut app, 120, 30);
    assert!(narrow > long(&full, 120), "{narrow} rows at 71 columns");
    app.update(setting(true));
    let buffer = draw(&mut app, 120, 30);
    let row = column_rows(&buffer, 0, DIVIDER_X)
        .iter()
        .position(|r| r.contains("[scout"))
        .unwrap();
    assert!(!expanded(&app, scout));
    click_at(&mut app, u16::try_from(row).unwrap());
    assert!(expanded(&app, scout));
}

/// While the pane shows, a helper selected with Ctrl+Up/Down (in the
/// Helper tab's list) or opened from `/helpers` opens in its Helper tab
/// on Enter and the transcript and the input stay; Enter on the one shown
/// goes back to the tab's list, Ctrl+Up/Down follow the selection.
/// Narrow, it opens in place of the transcript.
#[test]
fn a_helper_opens_in_the_pane_when_it_shows_and_in_place_when_not() {
    let (mut app, scout, fork) = helper_app();
    app.update(setting(true));
    draw(&mut app, 120, 24);
    app.update(ctrl_key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.helper_view(), None);
    assert_eq!(app.sidebar_helper(), Some(fork));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    let buffer = draw(&mut app, 120, 24);
    assert!(cells(&buffer, 1, PANE_X, 120).starts_with("[fork-1"));
    let left = column_rows(&buffer, 0, DIVIDER_X);
    assert!(left.iter().any(|r| r.starts_with("› ")), "{left:#?}");
    assert!(left.iter().any(|r| r.contains("go")), "{left:#?}");
    // The input keeps working.
    type_str(&mut app, "hi");
    assert_eq!(app.input.text(), "hi");
    app.update(ctrl('u'));
    // Ctrl+Down shows the next helper there.
    app.update(ctrl_key(KeyCode::Down));
    assert_eq!(app.sidebar_helper(), Some(scout));
    // Enter on the one shown goes back to the list, scout selected.
    app.update(key(KeyCode::Enter));
    assert_eq!(app.sidebar_helper(), None);
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    assert!(app.helper_list_shown());
    assert_eq!(app.panel_selection(), Some(scout));
    // `/helpers` opens it there too.
    submit(&mut app, "/helpers");
    app.quiet_past_arming();
    app.update(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.sidebar_helper(), Some(scout));
    assert_eq!(app.helper_view(), None);
    // New output in it follows at the bottom.
    for i in 0..30 {
        app.update(helper_msg(
            "scout",
            AgentEvent::TextComplete {
                content: format!("line {i}"),
                assistant_message_id: None,
            },
        ));
    }
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("line 29"), "{pane}");
    // Narrow: in place, as without the pane.
    draw(&mut app, 90, 24);
    app.update(key(KeyCode::Enter));
    assert_eq!(app.helper_view(), Some(scout));
}

/// With the focus in the pane, the scroll and tab keys are the pane's;
/// typed text, Enter and a paste go to the input and take the focus
/// back with them (nothing typed is lost).
#[test]
fn typing_while_the_pane_has_the_focus_goes_to_the_input() {
    let mut app = pane_app();
    app.update(alt('o'));
    type_str(&mut app, "h");
    assert!(!app.sidebar_focused());
    assert_eq!(app.input.text(), "h");
    app.update(alt('o'));
    app.update(key(KeyCode::Up));
    assert!(app.sidebar_focused());
    assert_eq!(app.input.text(), "h");
    app.update(Msg::Paste("i".into()));
    assert!(!app.sidebar_focused());
    assert_eq!(app.input.text(), "hi");
    app.update(alt('o'));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::StartTurn("hi".into())]
    );
    assert!(!app.sidebar_focused());
}

/// A dialog takes the keys before the focused pane and is centred on the
/// whole screen, not on the conversation.
#[test]
fn a_dialog_takes_the_keys_first_and_centres_on_the_whole_screen() {
    let mut app = pane_app();
    app.update(Msg::Checklist(Checklist::from_items(
        (0..40)
            .map(|i| ChecklistItem {
                text: format!("task {i}"),
                state: ItemState::Pending,
            })
            .collect(),
    )));
    app.update(alt('o'));
    app.update(Msg::Escalation(shell_prompt(), EscalationId(2)));
    app.quiet_past_arming();
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::End));
    assert_eq!(app.sidebar.status_top, 0, "the pane did not scroll");
    let buffer = draw(&mut app, 120, 30);
    let top = (0..30)
        .find(|y| cells(&buffer, *y, 0, 120).contains('┌'))
        .unwrap();
    let row = cells(&buffer, top, 0, 120);
    let left = row.chars().position(|c| c == '┌').unwrap();
    let right = row.chars().position(|c| c == '┐').unwrap();
    assert!(
        (59..=61).contains(&usize::midpoint(left, right)),
        "{left}..{right}: {row}"
    );
    // The wheel over the pane is the dialog's too.
    app.update(mouse(MouseEventKind::ScrollDown, 5, 100));
    assert_eq!(app.sidebar.status_top, 0);
    assert_eq!(
        app.update(key(KeyCode::Char('y'))),
        vec![Effect::RespondEscalation(
            EscalationId(2),
            EscalationAnswer::AllowOnce
        )]
    );
    assert!(app.sidebar_focused(), "the pane keeps the focus");
}

/// `helper_app` with the pane on, drawn 120 wide, and `fork-1` open in
/// its Helper tab.
fn pane_helper_app() -> (App, BlockId, BlockId) {
    let (mut app, scout, fork) = helper_app();
    app.update(setting(true));
    draw(&mut app, 120, 24);
    app.update(ctrl_key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.sidebar_helper(), Some(fork));
    (app, scout, fork)
}

/// With the focus in the pane on its Helper tab, Ctrl-C asks whether to
/// stop the helper shown (the question drawn in the pane; `n` keeps it,
/// `y` stops it) and reaches neither the agent nor the input; on the
/// Status tab, or with the focus on the conversation, Ctrl-C is the
/// conversation's.
#[test]
fn ctrl_c_on_the_focused_pane_s_helper_tab_asks_to_stop_its_helper() {
    let (mut app, _, _) = pane_helper_app();
    app.turn = crate::ui::turn_state::Turn::running();
    type_str(&mut app, "draft");
    app.update(alt('o'));
    assert!(app.update(ctrl('c')).is_empty(), "no interrupt");
    assert_eq!(app.input.text(), "draft");
    let question = app.stop_confirmation().unwrap();
    assert!(question.starts_with("Stop helper fork-1?"), "{question}");
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(
        pane.contains("Stop helper fork-1?") && pane.contains("y stop it · n, Esc or Ctrl-C keep"),
        "{pane}"
    );
    let left = column_rows(&buffer, 0, DIVIDER_X).join("\n");
    assert!(!left.contains("Stop helper"), "{left}");
    // Other keys leave it up; `n` keeps the helper.
    assert!(app.update(key(KeyCode::Char('x'))).is_empty());
    assert_eq!(app.input.text(), "draft");
    assert!(app.stop_confirmation().is_some());
    assert!(app.update(key(KeyCode::Char('n'))).is_empty());
    assert_eq!(app.stop_confirmation(), None);
    // `y` stops it.
    app.update(ctrl('c'));
    assert_eq!(
        app.update(key(KeyCode::Char('y'))),
        vec![Effect::StopHelper(vec!["fork-1".into()])]
    );
    assert!(app.sidebar_focused());
    // On the Status tab Ctrl-C is the conversation's: it interrupts.
    app.update(key(KeyCode::Left));
    assert_eq!(app.update(ctrl('c')), vec![Effect::Interrupt]);
    // With the focus on the conversation too, over the Helper tab.
    let (mut app, _, _) = pane_helper_app();
    app.turn = crate::ui::turn_state::Turn::running();
    assert!(!app.sidebar_focused());
    assert_eq!(app.update(ctrl('c')), vec![Effect::Interrupt]);
    assert_eq!(app.stop_confirmation(), None);
}

/// The pane's Helper tab has the helper's input at its bottom. It takes
/// the keys only while the pane has the focus and shows that tab: typing
/// writes to the helper (never to the main draft), Enter sends it, Esc
/// clears it first and then gives the focus back, Left/Right change the
/// tab only while it is empty. Esc on an empty input goes back to the
/// tab's list (the pane keeps the focus), Esc there gives the focus back.
/// With the focus on the conversation the keys are the conversation's.
#[test]
fn the_helper_tab_has_an_input_that_takes_keys_while_focused() {
    let (mut app, _, fork) = pane_helper_app();
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120);
    let prompt = pane
        .iter()
        .position(|r| r.starts_with("› write to fork-1 directly"))
        .unwrap_or_else(|| panic!("no input row: {pane:#?}"));
    assert!(pane[prompt - 1].starts_with("───"), "{pane:#?}");
    // Not focused: typing is the conversation's.
    type_str(&mut app, "main");
    assert_eq!(app.input.text(), "main");
    assert!(app.helper_draft(fork).is_none_or(|draft| draft.is_empty()));
    // Focused on the Helper tab: typing is the helper's.
    app.update(alt('o'));
    type_str(&mut app, "ab");
    assert!(app.sidebar_focused());
    assert_eq!(app.input.text(), "main");
    assert_eq!(app.helper_draft(fork).unwrap().text(), "ab");
    // Left moves in the text; the tab stays.
    app.update(key(KeyCode::Left));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    type_str(&mut app, "x");
    assert_eq!(app.helper_draft(fork).unwrap().text(), "axb");
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120);
    assert!(pane.iter().any(|r| r == "› axb"), "{pane:#?}");
    // Enter sends it.
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::HelperSend {
            id: 0,
            path: vec!["fork-1".into()],
            text: "axb".into(),
        }]
    );
    assert!(app.sidebar_focused());
    assert_eq!(app.input.text(), "main");
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("you, directly · sending…"), "{pane}");
    // Esc clears a draft, then goes back to the list, then gives the
    // focus back.
    type_str(&mut app, "zz");
    app.update(key(KeyCode::Esc));
    assert!(app.sidebar_focused());
    assert!(app.helper_draft(fork).unwrap().is_empty());
    assert_eq!(app.sidebar_helper(), Some(fork));
    app.update(key(KeyCode::Esc));
    assert!(app.sidebar_focused());
    assert!(app.helper_list_shown());
    assert_eq!(app.panel_selection(), Some(fork));
    app.update(key(KeyCode::Esc));
    assert!(!app.sidebar_focused());
    // Empty, Left/Right change the tab.
    app.update(alt('o'));
    app.update(key(KeyCode::Left));
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    // On another tab, typing is the conversation's again.
    type_str(&mut app, "!");
    assert_eq!(app.input.text(), "main!");
}

/// A drag of the divider whose release a dialog took ends with it: once
/// the dialog is answered, a drag in the transcript selects text and the
/// pane keeps its width.
#[test]
fn a_divider_drag_ends_when_a_dialog_takes_its_release() {
    let mut app = pane_app();
    for i in 0..30 {
        app.transcript.push(user(&format!("message number {i}")));
    }
    draw(&mut app, 120, 24);
    app.update(down(5, DIVIDER_X));
    app.update(Msg::Escalation(shell_prompt(), EscalationId(3)));
    app.update(up(5, 80));
    app.quiet_past_arming();
    app.update(key(KeyCode::Char('y')));
    assert!(app.modal.is_none());
    draw(&mut app, 120, 24);
    app.update(down(3, 2));
    app.update(drag(4, 20));
    assert_eq!(app.sidebar_width(), Some(48), "the width is unchanged");
    assert!(app.selection().is_some(), "the drag selects");
    app.update(up(4, 20));
    assert!(app.take_clipboard_text().is_some());
    // A dialog that opens mid-drag ends it at once too.
    app.update(down(5, DIVIDER_X));
    app.update(Msg::Escalation(shell_prompt(), EscalationId(4)));
    assert!(!app.sidebar.dragging);
}

/// A full view open in place when the pane starts showing (the terminal
/// widens) moves into the pane's Helper tab with its scroll and its stop
/// question; one helper never shows twice. Back under 100 columns the
/// pane's helper stays remembered and nothing opens in place; opening it
/// in place then makes the pane forget it.
#[test]
fn a_view_in_place_moves_into_the_pane_when_it_shows_and_not_back() {
    let (mut app, _, fork) = helper_app();
    for i in 0..30 {
        app.update(fork_call(&format!("f{i}")));
    }
    app.update(setting(true));
    draw(&mut app, 90, 24);
    app.update(ctrl_key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.helper_view(), Some(fork));
    draw(&mut app, 90, 24);
    app.update(key(KeyCode::PageUp));
    app.update(ctrl('c'));
    assert!(app.stop_confirmation().is_some());
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(app.helper_view(), None);
    assert_eq!(app.sidebar_helper(), Some(fork));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    assert!(!app.sidebar.helper_scroll.follow, "the scroll came along");
    assert!(app.stop_confirmation().is_some(), "the question came along");
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("Stop helper fork-1?"), "{pane}");
    let left = column_rows(&buffer, 0, DIVIDER_X);
    assert!(left.iter().any(|r| r.starts_with("› ")), "{left:#?}");
    assert!(
        !left.iter().any(|r| r.starts_with("◂ [fork-1")),
        "{left:#?}"
    );
    app.update(key(KeyCode::Char('n')));
    // Narrow again: nothing opens in place, the pane remembers it.
    draw(&mut app, 90, 24);
    assert_eq!(app.helper_view(), None);
    assert_eq!(app.sidebar.helper, Some(fork));
    // Opened in place now, the pane forgets it.
    app.update(key(KeyCode::Enter));
    assert_eq!(app.helper_view(), Some(fork));
    assert_eq!(app.sidebar.helper, None);
    // Turning the pane on (wide) moves it in as well.
    let (mut app, _, fork) = helper_app();
    draw(&mut app, 120, 24);
    app.update(ctrl_key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.helper_view(), Some(fork));
    app.update(alt('s'));
    assert_eq!(app.helper_view(), None);
    assert_eq!(app.sidebar_helper(), Some(fork));
}

/// The pane loses the focus when it stops showing (a narrow terminal):
/// widened again, the keys are the conversation's.
#[test]
fn the_pane_loses_the_focus_when_a_narrow_terminal_hides_it() {
    let mut app = pane_app();
    app.update(alt('o'));
    assert!(app.sidebar_focused());
    draw(&mut app, 90, 24);
    assert!(!app.sidebar_focused());
    draw(&mut app, 120, 24);
    assert!(!app.sidebar_focused());
    type_str(&mut app, "ab");
    app.update(key(KeyCode::Home));
    assert_eq!(app.input.cursor(), (0, 0), "Home moved the cursor");
    assert_eq!(app.sidebar.status_top, 0);
}

/// Two quick Alt+S presses: this client's own pushes of the writes,
/// arriving late, do not flip the pane back; once every write is
/// answered, another client's push applies again. Ctrl+T's view alike.
#[test]
fn late_pushes_of_this_client_s_own_toggles_do_not_undo_them() {
    let mut app = pane_app();
    assert_eq!(app.update(alt('s')), vec![Effect::SetSidebar(false)]);
    assert_eq!(app.update(alt('s')), vec![Effect::SetSidebar(true)]);
    app.update(setting(false));
    assert!(app.sidebar_shown(), "the stale push is not applied");
    app.update(setting(true));
    app.update(Msg::ViewRecorded {
        key: "ui.sidebar".into(),
    });
    assert!(app.sidebar_shown());
    // Recorded: another client's change applies.
    app.update(setting(false));
    assert!(!app.sidebar_shown());
    // Ctrl+T.
    app.update(ctrl('t'));
    app.update(ctrl('t'));
    let shown = |value: &str| Msg::Setting {
        key: "ui.checklist".into(),
        value: Some(value.into()),
    };
    let view = app.checklist.view;
    app.update(shown("shown"));
    assert_eq!(app.checklist.view, view, "the stale push is not applied");
    app.update(Msg::ViewRecorded {
        key: "ui.checklist".into(),
    });
    app.update(shown("shown"));
    assert!(app.checklist.view.is_shown());
}

/// The pane forgets its helper when the transcript is replaced (`/new`,
/// `/resume`, an agent switch) or the helper's block is dropped.
#[test]
fn the_pane_s_helper_goes_with_a_reset_and_with_its_block() {
    let (mut app, _, _) = pane_helper_app();
    app.update(Msg::ResetTranscript(Vec::new()));
    assert_eq!(app.sidebar.helper, None);
    let buffer = draw(&mut app, 120, 24);
    assert!(cells(&buffer, 2, PANE_X, 120).contains("No helpers yet"));
    let (mut app, _, fork) = pane_helper_app();
    app.drop_blocks([fork]);
    assert_eq!(app.sidebar.helper, None);
    assert_eq!(app.sidebar_helper(), None);
}

/// With the focus in the pane, Tab is nobody's (the focus stays), Ctrl-X
/// starts its chord in the input and takes the focus back.
#[test]
fn tab_and_ctrl_x_with_the_focus_in_the_pane() {
    let mut app = pane_app();
    app.update(alt('o'));
    assert!(app.update(key(KeyCode::Tab)).is_empty());
    assert!(app.sidebar_focused());
    assert!(app.input.is_empty());
    let now = Instant::now();
    app.update_at(ctrl('x'), now);
    assert!(!app.sidebar_focused());
    assert!(app.chord_pending(now));
}

fn plan_mode() -> Msg {
    Msg::Status(StatusUpdate::Mode {
        mode: PermissionMode::Plan,
        paused: false,
        denials: crate::approval::desk::Denials {
            consecutive: 0,
            consecutive_limit: 3,
            total: 0,
            total_limit: 20,
        },
    })
}

/// A turn of `app`'s in plan mode that ends with `plan`.
fn plan_turn(app: &mut App, plan: &str) {
    submit(app, "plan it");
    app.update(answered(plan));
}

/// With the pane showing, a plan opens in its Plan tab, after the fixed
/// tabs, rendered as Markdown and without the focus; it stays once the
/// question is answered, a newer plan replaces it, it scrolls with the
/// pane's keys, and a switch of conversation or agent closes it.
#[test]
fn a_plan_opens_in_the_pane_s_plan_tab_without_the_focus() {
    let mut app = pane_app();
    app.update(Msg::Status(StatusUpdate::Session("s1".into())));
    app.update(Msg::Status(StatusUpdate::Agent(Some("main-a".into()))));
    app.update(plan_mode());
    let long = (1..=40)
        .map(|n| format!("{n}. **Step** number {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    plan_turn(&mut app, &format!("# The plan\n\n{long}"));
    assert_eq!(app.sidebar_tab(), PaneTab::Plan);
    assert!(
        !app.sidebar_focused(),
        "the focus stays in the conversation"
    );
    assert_eq!(
        app.pane_tabs()[..4],
        [
            PaneTab::Status,
            PaneTab::Helper,
            PaneTab::Files,
            PaneTab::Plan
        ]
    );
    let buffer = draw(&mut app, 120, 24);
    let bar = cells(&buffer, 0, PANE_X, 120);
    assert!(bar.ends_with("Files   Plan"), "{bar}");
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("The plan"), "{pane}");
    assert!(!pane.contains("# The plan"), "rendered, not raw: {pane}");
    assert!(!pane.contains("**Step**"), "rendered, not raw: {pane}");
    assert!(pane.contains("Step number 1"), "{pane}");
    // Answered (keep planning): the tab stays.
    app.quiet_past_arming();
    app.update(key(KeyCode::Esc));
    assert!(app.plan_question().is_none());
    assert_eq!(app.sidebar_tab(), PaneTab::Plan);
    // It scrolls with the pane's keys.
    app.update(alt('o'));
    app.update(key(KeyCode::End));
    let buffer = draw(&mut app, 120, 24);
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("Step number 40"), "{pane}");
    assert!(!pane.contains("The plan"), "{pane}");
    app.update(key(KeyCode::Esc));
    // A newer plan replaces it, from its top.
    plan_turn(&mut app, "1. A shorter plan");
    assert_eq!(app.plan_tab_text(), Some("1. A shorter plan"));
    assert_eq!(
        app.pane_tabs()
            .iter()
            .filter(|t| **t == PaneTab::Plan)
            .count(),
        1
    );
    let buffer = draw(&mut app, 120, 24);
    assert!(
        column_rows(&buffer, PANE_X, 120)
            .join("\n")
            .contains("A shorter plan")
    );
    // The same conversation again keeps it; another closes it.
    app.update(Msg::Status(StatusUpdate::Session("s1".into())));
    assert_eq!(app.sidebar_tab(), PaneTab::Plan);
    app.update(Msg::Status(StatusUpdate::Session("s2".into())));
    assert_eq!(app.plan_tab_text(), None);
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    assert!(!app.pane_tabs().contains(&PaneTab::Plan));
    // So does another agent.
    app.update(plan_mode());
    plan_turn(&mut app, "1. Again");
    assert_eq!(app.sidebar_tab(), PaneTab::Plan);
    app.update(Msg::Status(StatusUpdate::Agent(Some("main-b".into()))));
    assert_eq!(app.plan_tab_text(), None);
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
}

/// `helper_app` with the pane on, drawn 120 wide, the focus in the pane
/// on its Helper tab (the list: nothing open).
fn helper_list_app() -> (App, BlockId, BlockId) {
    let (mut app, scout, fork) = helper_app();
    app.update(setting(true));
    draw(&mut app, 120, 24);
    app.update(alt('o'));
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    assert!(app.helper_list_shown());
    (app, scout, fork)
}

/// The pane row (`PANE_X..120`) of `buffer` that holds `text`.
fn pane_row(buffer: &Buffer, text: &str) -> u16 {
    (0..buffer.area.height)
        .find(|y| cells(buffer, *y, PANE_X, 120).contains(text))
        .unwrap_or_else(|| panic!("no {text:?}: {:#?}", column_rows(buffer, PANE_X, 120)))
}

/// With nothing open in it, the Helper tab lists the helpers the panel
/// lists (newest first, with what each is doing); plain Up/Down move the
/// selection (no wrap), Home/End go to the ends, the selected row is
/// reversed; Enter opens the selected helper there, keeping the focus;
/// Esc goes back to the list and the next Esc gives the focus back.
#[test]
fn the_helper_tab_lists_the_helpers_and_plain_arrows_choose_one() {
    let (mut app, scout, fork) = helper_list_app();
    let buffer = draw(&mut app, 120, 24);
    assert!(
        cells(&buffer, 1, PANE_X, 120).starts_with("Helpers · 2 live"),
        "{:#?}",
        column_rows(&buffer, PANE_X, 120)
    );
    let fork_row = pane_row(&buffer, "[fork-1");
    let scout_row = pane_row(&buffer, "[scout");
    assert_eq!((fork_row, scout_row), (2, 3));
    assert!(cells(&buffer, fork_row, PANE_X, 120).contains("glob"));
    assert_eq!(app.panel_selection(), None);
    // Down selects the first, then moves; it stops at the last.
    app.update(key(KeyCode::Down));
    assert_eq!(app.panel_selection(), Some(fork));
    app.update(key(KeyCode::Down));
    assert_eq!(app.panel_selection(), Some(scout));
    app.update(key(KeyCode::Down));
    assert_eq!(app.panel_selection(), Some(scout));
    app.update(key(KeyCode::Up));
    assert_eq!(app.panel_selection(), Some(fork));
    app.update(key(KeyCode::Up));
    assert_eq!(app.panel_selection(), Some(fork));
    app.update(key(KeyCode::End));
    assert_eq!(app.panel_selection(), Some(scout));
    app.update(key(KeyCode::Home));
    assert_eq!(app.panel_selection(), Some(fork));
    assert!(app.sidebar_focused());
    assert!(app.input.is_empty(), "the arrows were the list's");
    let buffer = draw(&mut app, 120, 24);
    let reversed = |y: u16| {
        buffer[(PANE_X + 4, y)]
            .modifier
            .contains(Modifier::REVERSED)
    };
    assert!(reversed(fork_row) && !reversed(scout_row));
    let left = column_rows(&buffer, 0, DIVIDER_X).join("\n");
    assert!(left.contains("helpers: ↑/↓ choose · Enter opens"), "{left}");
    // Enter opens it in the tab; the pane keeps the focus.
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert_eq!(app.sidebar_helper(), Some(fork));
    assert!(app.sidebar_focused());
    let buffer = draw(&mut app, 120, 24);
    assert!(cells(&buffer, 1, PANE_X, 120).starts_with("[fork-1"));
    let left = column_rows(&buffer, 0, DIVIDER_X).join("\n");
    assert!(left.contains("Esc back to the list"), "{left}");
    // Up/Down scroll the view, they do not move the selection.
    app.update(key(KeyCode::Down));
    assert_eq!(app.sidebar_helper(), Some(fork));
    // Esc: the list, the helper still selected; Esc: the conversation.
    app.update(key(KeyCode::Esc));
    assert!(app.helper_list_shown());
    assert!(app.sidebar_focused());
    assert_eq!(app.panel_selection(), Some(fork));
    app.update(key(KeyCode::Esc));
    assert!(!app.sidebar_focused());
    assert!(app.helper_list_shown());
}

/// An ended single-use helper's view in the Helper tab has no input:
/// Enter and Esc go back to the list.
#[test]
fn an_ended_helper_s_view_in_the_pane_goes_back_to_the_list() {
    for back in [KeyCode::Enter, KeyCode::Esc] {
        let (mut app, _, fork) = helper_list_app();
        app.update(key(KeyCode::Down));
        app.update(key(KeyCode::Enter));
        assert_eq!(app.sidebar_helper(), Some(fork));
        app.update(Msg::HelperEnded {
            path: vec!["fork-1".into()],
            ending: crate::daemon::protocol::HelperEnding::Finished,
            how: "finished".into(),
            told: None,
        });
        let buffer = draw(&mut app, 120, 24);
        let pane = column_rows(&buffer, PANE_X, 120).join("\n");
        assert!(pane.contains("fork-1 has ended"), "{pane}");
        assert!(app.update(key(back)).is_empty(), "{back:?}");
        assert!(app.helper_list_shown(), "{back:?}");
        assert!(app.sidebar_focused(), "{back:?}");
        assert!(app.input.is_empty(), "{back:?}");
    }
}

/// An empty list says so in a dim line, and Enter there opens nothing
/// and keeps the focus.
#[test]
fn an_empty_helper_list_says_so() {
    let mut app = pane_app();
    app.update(alt('o'));
    app.update(key(KeyCode::Right));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(cells(&buffer, 1, PANE_X, 120), "Helpers");
    assert!(cells(&buffer, 2, PANE_X, 120).starts_with("  No helpers yet: the agent"));
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("assign."), "{pane}");
    assert!(buffer[(PANE_X + 3, 2)].modifier.contains(Modifier::DIM));
    app.update(key(KeyCode::Down));
    assert_eq!(app.panel_selection(), None);
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.sidebar_focused());
    assert!(app.helper_list_shown());
}

/// A click on a row of the list opens that helper in the tab.
#[test]
fn a_click_on_a_listed_helper_opens_it() {
    let (mut app, scout, _) = helper_list_app();
    app.update(key(KeyCode::Esc));
    let buffer = draw(&mut app, 120, 24);
    let row = pane_row(&buffer, "[scout");
    app.update(down(row, PANE_X + 4));
    app.update(up(row, PANE_X + 4));
    assert_eq!(app.sidebar_helper(), Some(scout));
    assert_eq!(app.panel_selection(), Some(scout));
    assert!(app.sidebar_focused());
}

/// A list longer than the tab keeps the selection in view, PgDn and
/// PgUp move it by a page, and the heading says which rows show.
#[test]
fn a_long_helper_list_keeps_the_selection_in_view() {
    let mut app = App::new(StatusInfo::default()).with_sidebar(true);
    app.transcript.push(user("go"));
    let labels: Vec<String> = (0..30).map(|i| format!("h{i:02}")).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    app.update(live(&refs));
    for label in &labels {
        app.update(helper_msg(
            label,
            AgentEvent::ToolCallRequested {
                id: "a".into(),
                name: "glob".into(),
                args: test_args(json!({"pattern": "*"})),
            },
        ));
    }
    draw(&mut app, 120, 24);
    app.update(alt('o'));
    app.update(key(KeyCode::Right));
    let buffer = draw(&mut app, 120, 24);
    // 22 rows under the tab bar (the status bar spans the last row): the
    // heading and 21 helpers.
    assert_eq!(
        cells(&buffer, 1, PANE_X, 120),
        "Helpers · 30 live · 1–21 of 30"
    );
    app.update(key(KeyCode::End));
    let last = app.panel_selection().unwrap();
    assert_eq!(app.helper_panel().last(), Some(&last));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(
        cells(&buffer, 1, PANE_X, 120),
        "Helpers · 30 live · 10–30 of 30"
    );
    assert!(
        buffer[(PANE_X + 4, 22)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    // PgUp: a page (21 rows) up.
    app.update(key(KeyCode::PageUp));
    assert_eq!(app.panel_selection(), app.helper_panel().get(8).copied());
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(
        cells(&buffer, 1, PANE_X, 120),
        "Helpers · 30 live · 9–29 of 30"
    );
    app.update(key(KeyCode::PageDown));
    assert_eq!(app.panel_selection(), Some(last));
}

/// While the pane shows, the panel under the input is not drawn (the
/// Helper tab lists the helpers); with the pane off, or hidden by a
/// narrow terminal, it is.
#[test]
fn the_panel_under_the_input_hides_while_the_pane_shows() {
    // The helpers' rows under the input's prompt row.
    let under_input = |buffer: &Buffer, to: u16| -> Vec<String> {
        let rows = column_rows(buffer, 0, to);
        let prompt = rows
            .iter()
            .rposition(|r| r.starts_with("› ") || r == "›")
            .unwrap_or_else(|| panic!("no prompt: {rows:#?}"));
        rows[prompt + 1..rows.len() - 1]
            .iter()
            .filter(|r| r.contains("[scout") || r.contains("[fork-1"))
            .cloned()
            .collect()
    };
    let (mut app, _, _) = helper_app();
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(under_input(&buffer, 120).len(), 2, "off: the panel");
    app.update(setting(true));
    let buffer = draw(&mut app, 120, 24);
    assert!(
        under_input(&buffer, DIVIDER_X).is_empty(),
        "shown: no panel"
    );
    let buffer = draw(&mut app, 90, 24);
    assert_eq!(under_input(&buffer, 90).len(), 2, "narrow: the panel");
    // Enter on an empty main input opens the selection in both cases.
    app.update(ctrl_key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert!(app.helper_view().is_some());
    app.update(key(KeyCode::Esc));
    draw(&mut app, 120, 24);
    app.update(key(KeyCode::Enter));
    assert!(app.sidebar_helper().is_some());
}

/// The task checklist under the input is not drawn while the pane shows
/// (its Status tab lists the tasks); with the pane off, or hidden by a
/// narrow terminal, it is.
#[test]
fn the_checklist_under_the_input_hides_while_the_pane_shows() {
    let mut app = pane_app();
    app.update(Msg::Checklist(Checklist::from_items(vec![ChecklistItem {
        text: "write the parser".into(),
        state: ItemState::Pending,
    }])));
    if !app.checklist.view.is_shown() {
        app.checklist.view = app.checklist.view.toggled();
    }
    let tasks = |buffer: &Buffer, from: u16, to: u16| -> usize {
        column_rows(buffer, from, to)
            .iter()
            .filter(|r| r.contains("write the parser"))
            .count()
    };
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(
        tasks(&buffer, 0, DIVIDER_X),
        0,
        "shown: none under the input"
    );
    assert_eq!(tasks(&buffer, PANE_X, 120), 1, "shown: on the Status tab");
    assert!(app.checklist_panel().is_none());
    let buffer = draw(&mut app, 90, 24);
    assert_eq!(tasks(&buffer, 0, 90), 1, "narrow: under the input");
    app.update(setting(false));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(tasks(&buffer, 0, 120), 1, "off: under the input");
}

/// The Status tab lists no helpers (they are the Helper tab's).
#[test]
fn the_status_tab_has_no_helpers() {
    let (mut app, _, _) = helper_app();
    app.update(setting(true));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    let pane = column_rows(&buffer, PANE_X, 120).join("\n");
    assert!(pane.contains("model") && pane.contains("Tasks"), "{pane}");
    assert!(!pane.contains("Helpers"), "{pane}");
    assert!(
        !pane.contains("[scout") && !pane.contains("[fork-1"),
        "{pane}"
    );
}

/// Ctrl+Up/Down with the pane showing bring the Helper tab forward
/// without taking the focus: the list shows the selection; a helper open
/// in the tab follows it.
#[test]
fn ctrl_up_down_bring_the_helper_tab_forward_without_the_focus() {
    let (mut app, scout, fork) = helper_app();
    app.update(setting(true));
    draw(&mut app, 120, 24);
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    app.update(ctrl_key(KeyCode::Down));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    assert!(!app.sidebar_focused());
    assert!(app.helper_list_shown());
    assert_eq!(app.panel_selection(), Some(fork));
    let buffer = draw(&mut app, 120, 24);
    let row = pane_row(&buffer, "[fork-1");
    assert!(
        buffer[(PANE_X + 4, row)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    // Open, then another tab: Ctrl+Down shows the next helper there.
    app.update(key(KeyCode::Enter));
    assert_eq!(app.sidebar_helper(), Some(fork));
    app.sidebar.tab = PaneTab::Files;
    app.update(ctrl_key(KeyCode::Down));
    assert_eq!(app.sidebar_tab(), PaneTab::Helper);
    assert_eq!(app.sidebar_helper(), Some(scout));
    // From the focused pane too (Ctrl+Up past the first wraps).
    app.update(alt('o'));
    app.update(ctrl_key(KeyCode::Up));
    assert_eq!(app.sidebar_helper(), Some(fork));
    assert!(app.sidebar_focused());
}

/// With the pane off, or on a terminal too narrow for it, no Plan tab
/// opens: the plan is in the transcript.
#[test]
fn no_plan_tab_opens_while_the_pane_does_not_show() {
    let mut app = App::new(StatusInfo::default());
    draw(&mut app, 120, 24);
    app.update(plan_mode());
    plan_turn(&mut app, "1. Do it");
    assert!(app.plan_question().is_some());
    assert_eq!(app.plan_tab_text(), None);
    let mut app = App::new(StatusInfo::default()).with_sidebar(true);
    draw(&mut app, 90, 24);
    app.update(plan_mode());
    plan_turn(&mut app, "1. Do it");
    assert_eq!(app.plan_tab_text(), None);
    assert!(!app.pane_tabs().contains(&PaneTab::Plan));
}
