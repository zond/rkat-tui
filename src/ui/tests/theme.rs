//! The colour themes on the screen: the same transcript draws with each
//! theme's colours and the same text; `/theme` previews, applies and
//! restores; the daemon's push of `ui.theme` re-draws what is drawn
//! already; without a choice the theme is `muted`, `mono` under
//! `NO_COLOR`, `terminal` on a few-colour `TERM`; an `App` no settings
//! reached draws `terminal`.

use super::*;
use crate::ui::theme::{self, ThemeEnv, ThemeName};
use ratatui::style::{Color, Modifier};

const W: u16 = 70;
const H: u16 = 24;

/// One drawn cell: its text and its colours and modifiers.
type Cell = (String, Option<Color>, Option<Color>, Modifier);

/// A transcript with the blocks that carry the themes' roles: the user's
/// band, Markdown (a heading, inline code, a code block, a link), a tool
/// call that succeeded and one that failed, a warning and an error, a
/// peer's message.
fn themed_app(name: Option<ThemeName>) -> App {
    with_blocks(App::new(StatusInfo::default()).with_theme(name, ThemeEnv::default()))
}

/// [`themed_app`]'s blocks pushed into `app`.
fn with_blocks(mut app: App) -> App {
    app.transcript.push(user("fix the parser"));
    app.transcript.push(Block::Assistant {
        md: "# Plan\n\nRun `cargo test`, see [docs](https://docs.example/x).\n\n```\nfn main() {}\n```"
            .into(),
    });
    app.transcript
        .push_notice(NoticeLevel::Warn, "the context is filling up");
    app.transcript
        .push_notice(NoticeLevel::Error, "the model call failed");
    app.transcript.push(Block::Approval {
        tool: "shell".into(),
        tier: "t1".into(),
        allowed: true,
        reason: None,
    });
    app.transcript.push(Block::Approval {
        tool: "write_file".into(),
        tier: "t2".into(),
        allowed: false,
        reason: Some("outside the project".into()),
    });
    app
}

/// The whole screen as cells.
fn screen(app: &mut App) -> Vec<Vec<Cell>> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(W, H)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, app, Instant::now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..H)
        .map(|y| {
            (0..W)
                .map(|x| {
                    let cell = &buffer[(x, y)];
                    (
                        cell.symbol().to_string(),
                        Some(cell.fg).filter(|c| *c != Color::Reset),
                        Some(cell.bg).filter(|c| *c != Color::Reset),
                        cell.modifier,
                    )
                })
                .collect()
        })
        .collect()
}

fn text(cells: &[Vec<Cell>]) -> Vec<String> {
    cells
        .iter()
        .map(|row| row.iter().map(|cell| cell.0.as_str()).collect())
        .collect()
}

fn styles(cells: &[Vec<Cell>]) -> Vec<Vec<(Option<Color>, Option<Color>, Modifier)>> {
    cells
        .iter()
        .map(|row| row.iter().map(|cell| (cell.1, cell.2, cell.3)).collect())
        .collect()
}

/// Every theme draws the same text; no two draw the same colours; an app
/// with no theme chosen draws `muted`, and one no settings reached
/// (`App::new` alone, only tests build it) draws `terminal` (the colours
/// from before themes); `mono` draws no colour at all, and still sets the
/// warning and the error apart (bold, bold underline).
#[test]
fn the_same_transcript_draws_in_each_theme_with_the_same_text() {
    let unchosen = screen(&mut themed_app(None));
    let untold = screen(&mut with_blocks(App::new(StatusInfo::default())));
    let drawn: Vec<(ThemeName, Vec<Vec<Cell>>)> = ThemeName::ALL
        .into_iter()
        .map(|name| (name, screen(&mut themed_app(Some(name)))))
        .collect();
    for (name, cells) in &drawn {
        assert_eq!(text(cells), text(&unchosen), "{}", name.as_str());
    }
    assert_eq!(drawn[0].0, ThemeName::Terminal);
    assert_eq!(drawn[1].0, ThemeName::Muted);
    assert_eq!(drawn[1].1, unchosen, "none chosen: muted");
    assert_eq!(drawn[0].1, untold, "never told: terminal, today's colours");
    for (i, (a, first)) in drawn.iter().enumerate() {
        for (b, second) in &drawn[i + 1..] {
            assert_ne!(
                styles(first),
                styles(second),
                "{} and {} draw alike",
                a.as_str(),
                b.as_str()
            );
        }
    }
    let (_, mono) = drawn
        .iter()
        .find(|(name, _)| *name == ThemeName::Mono)
        .unwrap();
    for (y, row) in mono.iter().enumerate() {
        for (x, cell) in row.iter().enumerate() {
            assert_eq!((cell.1, cell.2), (None, None), "mono colours ({x},{y})");
        }
    }
    let row_of = |cells: &[Vec<Cell>], needle: &str| {
        let y = text(cells).iter().position(|r| r.contains(needle)).unwrap();
        cells[y].clone()
    };
    let error = row_of(mono, "the model call failed");
    assert!(error[0].3.contains(Modifier::BOLD | Modifier::UNDERLINED));
    let warn = row_of(mono, "the context is filling up");
    assert!(warn[0].3.contains(Modifier::BOLD));
    assert!(!warn[0].3.contains(Modifier::UNDERLINED));
    // `terminal`'s colours, cell for cell where today's code put them.
    let terminal = &drawn[0].1;
    let band = row_of(terminal, "fix the parser");
    assert_eq!(band[0].1, Some(Color::White));
    assert_eq!(band[0].2, Some(Color::Indexed(238)));
    assert_eq!(
        row_of(terminal, "the model call failed")[0].1,
        Some(Color::Red)
    );
    let (_, light) = drawn
        .iter()
        .find(|(name, _)| *name == ThemeName::Light)
        .unwrap();
    for row in light {
        for cell in row {
            assert!(
                !matches!(
                    cell.1,
                    Some(Color::White | Color::LightYellow | Color::Yellow)
                ),
                "light text on a light background"
            );
        }
    }
}

/// Without a theme chosen, `NO_COLOR` makes it `mono`; a theme chosen
/// wins over it, and so does one the daemon pushes later.
#[test]
fn no_color_draws_mono_unless_a_theme_is_chosen() {
    let no_color = ThemeEnv {
        no_color: true,
        few_colours: false,
    };
    let mut app = App::new(StatusInfo::default()).with_theme(None, no_color);
    assert_eq!(app.theme(), &theme::MONO);
    app.update(Msg::Setting {
        key: "ui.theme".into(),
        value: Some("light".into()),
    });
    assert_eq!(app.theme(), &theme::LIGHT);
    app.update(Msg::Setting {
        key: "ui.theme".into(),
        value: None,
    });
    assert_eq!(app.theme(), &theme::MONO, "unset again: NO_COLOR's");
    let app = App::new(StatusInfo::default()).with_theme(Some(ThemeName::Muted), no_color);
    assert_eq!(app.theme(), &theme::MUTED);
    let app = App::new(StatusInfo::default()).with_theme(None, ThemeEnv::default());
    assert_eq!(app.theme(), &theme::MUTED);
}

/// Without a theme chosen, a terminal without 256 colours (`TERM=linux`
/// and the like) draws `terminal`; `NO_COLOR` still wins over that with
/// `mono`; a theme chosen wins over both, and unset again the terminal's
/// limit holds once more.
#[test]
fn a_few_colour_terminal_draws_terminal_unless_a_theme_is_chosen() {
    let few = ThemeEnv {
        no_color: false,
        few_colours: true,
    };
    let mut app = App::new(StatusInfo::default()).with_theme(None, few);
    assert_eq!(app.theme(), &theme::TERMINAL);
    assert_eq!(app.theme_in_force(), ThemeName::Terminal);
    app.update(Msg::Setting {
        key: "ui.theme".into(),
        value: Some("muted".into()),
    });
    assert_eq!(app.theme(), &theme::MUTED, "a choice wins");
    app.update(Msg::Setting {
        key: "ui.theme".into(),
        value: None,
    });
    assert_eq!(app.theme(), &theme::TERMINAL, "unset again: the terminal's");
    let both = ThemeEnv {
        no_color: true,
        few_colours: true,
    };
    let app = App::new(StatusInfo::default()).with_theme(None, both);
    assert_eq!(app.theme(), &theme::MONO, "NO_COLOR first");
    let app = App::new(StatusInfo::default()).with_theme(Some(ThemeName::Light), both);
    assert_eq!(app.theme(), &theme::LIGHT);
}

/// An `App` no settings reached (only tests build one) draws `terminal`
/// and calls it the theme in force, as the test-only drawing wrappers
/// draw; told no theme was chosen, it draws `muted`.
#[test]
fn an_app_never_told_a_theme_draws_terminal() {
    let app = App::new(StatusInfo::default());
    assert_eq!(app.theme(), &theme::TERMINAL);
    assert_eq!(app.theme_in_force(), ThemeName::Terminal);
    let app = app.with_theme(None, ThemeEnv::default());
    assert_eq!(app.theme(), &theme::MUTED);
    assert_eq!(app.theme_in_force(), ThemeName::Muted);
}

/// A change the daemon pushes applies at once, to what is drawn already:
/// the user's band is laid out again in the new theme's colours.
#[test]
fn a_pushed_theme_redraws_the_transcript_drawn_already() {
    let mut app = themed_app(None);
    let before = screen(&mut app);
    app.update(Msg::Setting {
        key: "ui.theme".into(),
        value: Some("terminal".into()),
    });
    let after = screen(&mut app);
    assert_eq!(text(&before), text(&after));
    let y = text(&after)
        .iter()
        .position(|r| r.contains("fix the parser"))
        .unwrap();
    assert_eq!(before[y][0].2, theme::MUTED.user_band.bg);
    assert_eq!(after[y][0].2, theme::TERMINAL.user_band.bg);
    assert_ne!(before[y][0].2, after[y][0].2);
}

/// With no theme chosen, `/theme` opens on `muted`, the theme in force,
/// marked and highlighted; `/theme default` is no theme (the command's
/// usage) and changes nothing.
#[test]
fn the_theme_picker_marks_muted_when_none_is_chosen() {
    let mut app = themed_app(None);
    submit(&mut app, "/theme");
    let Some(Modal::List(picker)) = &app.modal else {
        panic!("no picker");
    };
    assert_eq!(picker.selected().unwrap().text, "* muted · now");
    assert_eq!(app.theme(), &theme::MUTED);
    app.update(key(KeyCode::Esc));
    let fx = submit(&mut app, "/theme default");
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(app.theme(), &theme::MUTED);
    assert!(
        last_notice(&app).is_some_and(|(_, text)| text.contains("/theme")),
        "{:?}",
        last_notice(&app)
    );
}

/// `/theme` opens the picker on the theme in force; moving previews the
/// highlighted theme on the whole screen; Esc restores the theme before
/// and writes nothing; Enter applies the highlighted one and writes it
/// to the workspace's file; `/theme --user <name>` sets it and writes the
/// user's own file; an unknown name is the command's usage.
#[test]
fn the_theme_picker_previews_applies_and_restores() {
    let mut app = themed_app(Some(ThemeName::Terminal));
    assert!(submit(&mut app, "/theme").is_empty());
    assert!(matches!(&app.modal, Some(Modal::List(p)) if p.kind == PickerKind::Theme));
    assert_eq!(app.theme(), &theme::TERMINAL);
    app.update(key(KeyCode::Down));
    assert_eq!(app.theme(), &theme::MUTED, "previewed");
    app.update(key(KeyCode::Down));
    assert_eq!(app.theme(), &theme::LIGHT, "previewed");
    let preview = screen(&mut app);
    let fx = app.update(key(KeyCode::Esc));
    assert!(fx.is_empty(), "{fx:?}");
    assert!(app.modal.is_none());
    assert_eq!(app.theme(), &theme::TERMINAL, "restored");
    assert_ne!(styles(&preview), styles(&screen(&mut app)));

    assert!(submit(&mut app, "/theme").is_empty());
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    let fx = app.update(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.theme(), &theme::LIGHT, "applied");
    assert_eq!(
        fx,
        vec![Effect::SetSettings {
            changes: vec![("ui.theme".into(), Some("light".into()))],
            user: false,
        }]
    );
    // Opened again: the theme in force is the marked, highlighted row.
    submit(&mut app, "/theme");
    let Some(Modal::List(picker)) = &app.modal else {
        panic!("no picker");
    };
    assert_eq!(picker.selected().unwrap().text, "* light · now");
    app.update(key(KeyCode::Esc));

    let fx = submit(&mut app, "/theme --user mono");
    assert_eq!(app.theme(), &theme::MONO);
    assert_eq!(
        fx,
        vec![Effect::SetSettings {
            changes: vec![("ui.theme".into(), Some("mono".into()))],
            user: true,
        }]
    );
    submit(&mut app, "/theme neon");
    assert_eq!(app.theme(), &theme::MONO);
    assert!(
        last_notice(&app).is_some_and(|(_, text)| text.contains("/theme")),
        "{:?}",
        last_notice(&app)
    );
}

/// The `/theme` picker shows a sample of every role under its rows, in
/// the highlighted theme's own colours: the error sample is red in the
/// `terminal` theme and the muted theme's dusty red one row down.
#[test]
fn the_theme_picker_shows_samples_in_the_highlighted_theme() {
    let error_cell = |cells: &[Vec<Cell>]| -> Cell {
        let rows = text(cells);
        let (y, x) = rows
            .iter()
            .enumerate()
            .find_map(|(y, row)| {
                let at = row.find("✗ error")?;
                Some((y, row[..at].chars().count()))
            })
            .unwrap_or_else(|| panic!("no error sample on screen: {rows:#?}"));
        cells[y][x].clone()
    };
    let mut app = themed_app(Some(ThemeName::Terminal));
    submit(&mut app, "/theme");
    let shown = screen(&mut app);
    let rows = text(&shown).join("\n");
    for sample in [
        "⚠ warning",
        "✓ done",
        "agent or helper",
        "your message",
        "link",
    ] {
        assert!(rows.contains(sample), "{sample}: {rows}");
    }
    assert_eq!(error_cell(&shown).1, theme::TERMINAL.error.fg);
    app.update(key(KeyCode::Down));
    let muted = screen(&mut app);
    assert_eq!(error_cell(&muted).1, theme::MUTED.error.fg);
    assert_ne!(error_cell(&muted).1, error_cell(&shown).1);
}

/// `/theme`'s argument completes to the themes' names, each with what it
/// is for.
#[test]
fn the_theme_names_complete() {
    let mut app = App::new(StatusInfo::default());
    type_str(&mut app, "/theme m");
    assert_eq!(menu_rows(&app), ["muted", "mono"]);
    app.update(key(KeyCode::Tab));
    assert_eq!(app.input.text(), "/theme muted ");
}
