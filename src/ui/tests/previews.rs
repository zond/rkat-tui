//! The side pane's file previews: `/open`, the file tabs (opening,
//! selecting, closing, the cap, the tab bar that does not fit), the
//! daemon's answers, highlighting off the UI thread and its cache, the
//! refresh on a diff and on F5, the Files tab, clicks on paths, the
//! agent's `show_file`, and what a switch of conversation does.

use super::*;
use crate::daemon::protocol::{FilePreview, PreviewedFile};
use crate::ui::sidebar::PaneTab;
use crate::ui::sidebar::files::{HighlightKey, MAX_FILE_TABS};
use ratatui::buffer::Buffer;

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, app, Instant::now()))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn cells(buffer: &Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to)
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn pane_rows(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| cells(buffer, y, PANE_X, buffer.area.width))
        .collect()
}

const PANE_X: u16 = 72;

fn pane_app() -> App {
    let mut app = App::new(StatusInfo::default()).with_sidebar(true);
    draw(&mut app, 120, 24);
    app
}

fn alt(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

/// The ids and paths of the [`Effect::Preview`]s in `fx`.
fn previews(fx: &[Effect]) -> Vec<(u64, String)> {
    fx.iter()
        .filter_map(|effect| match effect {
            Effect::Preview { id, path } => Some((*id, path.clone())),
            _ => None,
        })
        .collect()
}

fn file(display: &str, len: u64, modified: u64) -> PreviewedFile {
    PreviewedFile {
        path: std::path::PathBuf::from(format!("/w/{display}")),
        display: display.to_string(),
        len,
        modified_ms: Some(modified),
    }
}

fn text(display: &str, body: &str, modified: u64) -> FilePreview {
    FilePreview::Text {
        file: file(display, body.len() as u64, modified),
        text: body.to_string(),
        truncated: false,
    }
}

/// The highlights the app asked the UI loop for.
fn highlight_jobs(app: &mut App) -> Vec<crate::ui::sidebar::files::HighlightJob> {
    app.take_local()
        .into_iter()
        .filter_map(|l| match l {
            LocalEffect::Highlight(job) => Some(job),
            _ => None,
        })
        .collect()
}

/// `/open` reads the file through the daemon and selects its tab without
/// taking the focus; the tab shows the file with line numbers under a
/// title row; opening it again selects the tab and reads nothing.
#[test]
fn open_reads_the_file_and_shows_it_with_line_numbers() {
    let mut app = pane_app();
    let fx = submit(&mut app, "/open src/a.rs");
    assert_eq!(previews(&fx), [(1, "src/a.rs".to_string())]);
    assert_eq!(app.sidebar_tab(), PaneTab::File(1));
    assert!(!app.sidebar_focused(), "the focus stays in the input");
    let buffer = draw(&mut app, 120, 24);
    assert!(
        cells(&buffer, 0, PANE_X, 120).contains("a.rs ×"),
        "{:?}",
        pane_rows(&buffer)
    );
    assert!(cells(&buffer, 1, PANE_X, 120).contains("reading…"));
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "fn main() {}\nlet x = 1;\n", 1)),
    });
    let buffer = draw(&mut app, 120, 24);
    let rows = pane_rows(&buffer);
    assert!(rows[1].contains("src/a.rs · 2 lines"), "{rows:#?}");
    assert_eq!(rows[2], "1 fn main() {}");
    assert_eq!(rows[3], "2 let x = 1;");
    assert!(previews(&submit(&mut app, "/open src/a.rs")).is_empty());
    app.update(key(KeyCode::Left));
    assert_eq!(app.sidebar_tab(), PaneTab::File(1), "Left was the input's");
}

/// `/open path:line` scrolls the tab to the line (with a little before
/// it); with the pane off `/open` still opens the tab and says so.
#[test]
fn open_at_a_line_scrolls_there_and_off_it_says_the_pane_is_off() {
    let mut app = pane_app();
    submit(&mut app, "/open big.txt:50");
    let body = (1..=100)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("big.txt", &body, 1)),
    });
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(cells(&buffer, 2, PANE_X, 120), " 47 line 47");
    let mut app = App::new(StatusInfo::default());
    draw(&mut app, 120, 24);
    let fx = submit(&mut app, "/open src/a.rs");
    assert_eq!(previews(&fx).len(), 1);
    let (_, notice) = last_notice(&app).unwrap();
    assert!(
        notice.contains("the side pane is off") && notice.contains("/sidebar shows previews"),
        "{notice}"
    );
}

/// What is no text says what it is: an image (not shown yet), a binary,
/// a directory, a refusal with its reason; a truncated text says how
/// much of how much it shows.
#[test]
fn what_is_no_text_says_what_it_is() {
    let mut app = pane_app();
    let cases = [
        (
            FilePreview::Image {
                file: file("p.png", 2048, 1),
            },
            "An image (2 KiB)",
        ),
        (
            FilePreview::Binary {
                file: file("b.bin", 10, 1),
            },
            "A binary file",
        ),
        (
            FilePreview::Directory {
                file: file("src", 0, 1),
            },
            "A directory",
        ),
        (
            FilePreview::NotPermitted {
                path: "/etc/passwd".into(),
                why: "`/etc/passwd` is outside the workspace".into(),
            },
            "is outside the",
        ),
        (
            FilePreview::NotFound {
                path: "gone.rs".into(),
            },
            "No such file",
        ),
    ];
    for (i, (preview, says)) in cases.into_iter().enumerate() {
        submit(&mut app, &format!("/open f{i}"));
        let id = u64::try_from(i + 1).unwrap();
        app.update(Msg::Previewed {
            id,
            read: Ok(preview),
        });
        let buffer = draw(&mut app, 120, 24);
        let rows = pane_rows(&buffer).join("\n");
        assert!(rows.contains(says), "{says}: {rows}");
    }
    submit(&mut app, "/open long.log");
    app.update(Msg::Previewed {
        id: 6,
        read: Ok(FilePreview::Text {
            file: file("long.log", 3 * 1024 * 1024, 1),
            text: "head\n".into(),
            truncated: true,
        }),
    });
    let buffer = draw(&mut app, 160, 24);
    let title = cells(&buffer, 1, 96, 160);
    assert!(title.contains("the first 512 KiB of 3.0 MiB"), "{title}");
}

/// Text is highlighted off the UI thread: the app asks the loop once per
/// version of the file, draws the roles in the theme's styles when the
/// answer comes, and a re-read of the same version (or a second tab of
/// it) takes the kept highlight; a changed file is highlighted again.
#[test]
fn highlighting_runs_off_the_ui_thread_and_is_kept_per_version() {
    let mut app = pane_app();
    submit(&mut app, "/open src/a.rs");
    let body = "// note\nfn main() {}\n";
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", body, 7)),
    });
    let jobs = highlight_jobs(&mut app);
    assert_eq!(jobs.len(), 1);
    let job = jobs[0].clone();
    assert_eq!(&*job.text, body);
    // The loop's work, done here as it does it.
    let lines = crate::ui::highlight::highlight(&job.name, &job.text);
    assert!(lines.is_some());
    app.update(Msg::Highlighted {
        key: job.key,
        lines,
    });
    let buffer = draw(&mut app, 120, 24);
    let comment = &buffer[(PANE_X + 3, 2)];
    assert_eq!(comment.symbol(), "/");
    assert_eq!(
        comment.fg,
        crate::ui::theme::TERMINAL.syn_comment.fg.unwrap()
    );
    // F5 with the same version: no new job.
    let fx = app.update(Msg::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
    assert_eq!(previews(&fx), [(1, "/w/src/a.rs".to_string())]);
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", body, 7)),
    });
    assert!(highlight_jobs(&mut app).is_empty(), "kept");
    // Changed: highlighted again.
    app.update(Msg::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "fn other() {}\n", 8)),
    });
    let jobs = highlight_jobs(&mut app);
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].key,
        HighlightKey {
            path: "/w/src/a.rs".into(),
            len: 14,
            modified_ms: Some(8),
        }
    );
    // Too large to highlight: plain, and said in the title row; nothing
    // is asked.
    submit(&mut app, "/open huge.rs");
    let huge = "x\n".repeat(crate::ui::highlight::HIGHLIGHT_MAX_BYTES);
    app.update(Msg::Previewed {
        id: 2,
        read: Ok(text("huge.rs", &huge, 1)),
    });
    assert!(highlight_jobs(&mut app).is_empty());
    let buffer = draw(&mut app, 200, 24);
    assert!(cells(&buffer, 1, 100, 200).contains("plain: over 256 KiB is not highlighted"));
}

/// A Markdown file renders with the transcript's renderer (no line
/// numbers, no highlight asked).
#[test]
fn a_markdown_file_renders() {
    let mut app = pane_app();
    submit(&mut app, "/open README.md");
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("README.md", "# Title\n\n- one item\n", 1)),
    });
    assert!(highlight_jobs(&mut app).is_empty());
    let buffer = draw(&mut app, 120, 24);
    let rows = pane_rows(&buffer).join("\n");
    assert!(
        rows.contains("Title") && !rows.contains("# Title"),
        "{rows}"
    );
    assert!(rows.contains("• one item"), "{rows}");
}

/// The agent's write of an open file (its diff) reads it again; one
/// deleted since keeps its text and says so.
#[test]
fn a_diff_reads_the_file_again_and_a_deleted_one_says_so() {
    let mut app = pane_app();
    submit(&mut app, "/open src/a.rs");
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "old\n", 1)),
    });
    let fx = app.update(Msg::Diff {
        tool_use_id: "t1".into(),
        path: "src/a.rs".into(),
        unified: String::new(),
        added: 1,
        removed: 1,
    });
    assert_eq!(previews(&fx), [(1, "/w/src/a.rs".to_string())]);
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(FilePreview::NotFound {
            path: "/w/src/a.rs".into(),
        }),
    });
    let buffer = draw(&mut app, 160, 24);
    let rows = pane_rows(&buffer).join("\n");
    assert!(rows.contains("deleted or moved"), "{rows}");
    assert!(rows.contains("1 old"), "{rows}");
    // Another file's diff reads nothing.
    let fx = app.update(Msg::Diff {
        tool_use_id: "t2".into(),
        path: "src/b.rs".into(),
        unified: String::new(),
        added: 1,
        removed: 0,
    });
    assert!(previews(&fx).is_empty());
}

/// At most eight file tabs: the ninth closes the oldest. Ctrl-W (the pane
/// focused) closes the current one, a click on a tab's `×` closes that
/// one; Left/Right go through every tab.
#[test]
fn tabs_are_capped_and_close_by_ctrl_w_and_by_click() {
    let mut app = pane_app();
    for i in 0..=MAX_FILE_TABS {
        submit(&mut app, &format!("/open f{i}.rs"));
    }
    let tabs = app.pane_tabs();
    assert_eq!(tabs.len(), 3 + MAX_FILE_TABS);
    assert!(!tabs.contains(&PaneTab::File(1)), "the oldest closed");
    assert_eq!(app.sidebar_tab(), PaneTab::File(9));
    app.update(alt('o'));
    app.update(ctrl('w'));
    assert_eq!(app.sidebar_tab(), PaneTab::File(8));
    assert!(!app.pane_tabs().contains(&PaneTab::File(9)));
    assert!(app.sidebar_focused(), "Ctrl-W kept the focus");
    // Right wraps to Status, then Helper, Files, the first file.
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Files);
    // Ctrl-W off a file tab is the input's (it takes the focus back).
    app.update(ctrl('w'));
    assert!(!app.sidebar_focused());
    // A click on the `×` of a tab on the bar.
    let mut app = pane_app();
    submit(&mut app, "/open a.rs");
    submit(&mut app, "/open b.rs");
    let buffer = draw(&mut app, 120, 24);
    let bar = cells(&buffer, 0, PANE_X, 120);
    let cross = bar.find("a.rs ×").unwrap() + "a.rs ".len();
    let x = PANE_X + u16::try_from(bar[..cross].chars().count()).unwrap();
    assert_eq!(buffer[(x, 0)].symbol(), "×");
    app.update(down(0, x));
    app.update(up(0, x));
    assert_eq!(app.pane_tabs().len(), 4, "{bar}");
    assert_eq!(app.sidebar_tab(), PaneTab::File(2));
}

/// A tab bar too narrow for every tab shortens the file names, keeping
/// their extensions, then shows the tabs around the current one with `‹`
/// and `›`; every tab stays reachable.
#[test]
fn tabs_that_do_not_fit_shorten_and_scroll() {
    assert_eq!(
        crate::ui::sidebar::draw_shorten_for_test("a_very_long_file_name.rs", 10),
        "a_very….rs"
    );
    let mut app = pane_app();
    for i in 0..MAX_FILE_TABS {
        submit(
            &mut app,
            &format!("/open src/some_quite_long_module_{i}.rs"),
        );
    }
    let buffer = draw(&mut app, 120, 24);
    let bar = cells(&buffer, 0, PANE_X, 120);
    assert!(bar.starts_with("‹ "), "{bar}");
    assert!(bar.contains(".rs ×"), "{bar}");
    assert!(
        !bar.contains("some_quite_long_module_7.rs"),
        "shortened: {bar}"
    );
    // Each tab, selected, is on the bar.
    for tab in app.pane_tabs() {
        app.sidebar.tab = tab;
        draw(&mut app, 120, 24);
        let frame = app.sidebar.frame.clone().unwrap();
        assert!(
            frame.tabs.iter().any(|(shown, ..)| *shown == tab),
            "{tab:?}"
        );
    }
    app.sidebar.tab = PaneTab::Status;
    let buffer = draw(&mut app, 120, 24);
    let bar = cells(&buffer, 0, PANE_X, 120);
    assert!(bar.starts_with(" Status") && bar.ends_with('›'), "{bar}");
}

/// The Files tab lists the files the agent's file tools read or wrote,
/// the latest first, an edited one marked; Enter and a click open one.
#[test]
fn the_files_tab_lists_the_conversation_s_files_and_opens_them() {
    let mut app = pane_app();
    for (id, tool, path) in [
        ("t1", "read_file", "src/a.rs"),
        ("t2", "edit_file", "src/b.rs"),
        ("t3", "read_file", "src/a.rs"),
        ("t4", "glob", "src"),
    ] {
        app.update(agent(AgentEvent::ToolCallRequested {
            id: id.into(),
            name: tool.into(),
            args: test_args(json!({ "path": path, "pattern": "*" })),
        }));
        app.update(agent(AgentEvent::ToolExecutionCompleted {
            id: id.into(),
            name: tool.into(),
            is_error: false,
            duration_ms: 1,
        }));
    }
    app.update(alt('o'));
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::Files);
    let buffer = draw(&mut app, 120, 24);
    let rows = pane_rows(&buffer);
    assert!(
        rows[2].contains("src/a.rs") && !rows[2].contains('✎'),
        "{rows:#?}"
    );
    assert!(rows[3].contains("✎ src/b.rs"), "{rows:#?}");
    assert!(!rows.join("\n").contains(" src\n"), "a glob is no file");
    app.update(key(KeyCode::Down));
    let fx = app.update(key(KeyCode::Enter));
    assert_eq!(previews(&fx), [(1, "src/b.rs".to_string())]);
    assert!(app.sidebar_focused(), "Enter was the pane's");
    app.sidebar.tab = PaneTab::Files;
    draw(&mut app, 120, 24);
    app.update(down(2, PANE_X + 4));
    let fx = app.update(up(2, PANE_X + 4));
    assert!(fx.is_empty());
    assert_eq!(app.pane_tabs().len(), 5, "src/a.rs opened");
}

/// A click on a file tool's path, or on a Markdown link to a local file,
/// opens its preview when the pane shows; with the pane off it only says
/// the path; elsewhere on the line the click folds as before.
#[test]
fn a_click_on_a_path_opens_it_and_with_the_pane_off_names_it() {
    let mut app = pane_app();
    app.update(agent(AgentEvent::ToolCallRequested {
        id: "t1".into(),
        name: "read_file".into(),
        args: test_args(json!({ "path": "src/main.rs" })),
    }));
    app.update(agent(AgentEvent::ToolExecutionCompleted {
        id: "t1".into(),
        name: "read_file".into(),
        is_error: false,
        duration_ms: 1,
    }));
    app.transcript.push(Block::Assistant {
        md: "See [the notes](docs/notes.md) and `src/lib.rs`.".into(),
    });
    let buffer = draw(&mut app, 120, 24);
    let left: Vec<String> = (0..24).map(|y| cells(&buffer, y, 0, 71)).collect();
    // The screen column of `needle` in `row` (every cell one column).
    let column = |row: &str, needle: &str| {
        u16::try_from(row[..row.find(needle).unwrap()].chars().count()).unwrap()
    };
    let row = left.iter().position(|r| r.contains("src/main.rs")).unwrap();
    let col = column(&left[row], "src/main.rs") + 2;
    let row = u16::try_from(row).unwrap();
    app.update(down(row, col));
    let fx = app.update(up(row, col));
    assert_eq!(previews(&fx), [(1, "src/main.rs".to_string())]);
    let at = left.iter().position(|r| r.contains("the notes")).unwrap();
    let x = column(&left[at], "the notes") + 1;
    let y = u16::try_from(at).unwrap();
    app.update(down(y, x));
    let fx = app.update(up(y, x));
    assert_eq!(
        previews(&fx),
        [(2, "docs/notes.md".to_string())],
        "{:?} at {x}",
        left[at]
    );
    let x = column(&left[at], "src/lib.rs") + 1;
    app.update(down(y, x));
    let fx = app.update(up(y, x));
    assert_eq!(previews(&fx), [(3, "src/lib.rs".to_string())]);
    // The pane off: one line, the pane stays off.
    app.update(Msg::Setting {
        key: "ui.sidebar".into(),
        value: Some("false".into()),
    });
    let buffer = draw(&mut app, 120, 24);
    let left: Vec<String> = (0..24).map(|y| cells(&buffer, y, 0, 120)).collect();
    let row = left.iter().position(|r| r.contains("src/main.rs")).unwrap();
    let col = column(&left[row], "src/main.rs") + 2;
    let row = u16::try_from(row).unwrap();
    app.update(down(row, col));
    let fx = app.update(up(row, col));
    assert!(previews(&fx).is_empty());
    assert!(!app.sidebar_shown());
    assert_eq!(
        last_notice(&app).unwrap().1,
        "src/main.rs: /sidebar shows previews"
    );
}

/// The agent's `show_file`: with the pane shown it opens the tab at the
/// line without taking the focus and answers shown; with the pane off it
/// tells the path (with `/open`) and answers not shown, and the notice,
/// clicked once the pane shows, opens it.
#[test]
fn the_agent_s_show_file_opens_a_tab_or_names_the_path() {
    let mut app = pane_app();
    type_str(&mut app, "draft");
    let fx = app.update(Msg::ShowFile {
        id: 4,
        display: "src/a.rs".into(),
        line: Some(12),
    });
    assert!(
        fx.contains(&Effect::ShowFileAck { id: 4, shown: true }),
        "{fx:?}"
    );
    assert_eq!(previews(&fx), [(1, "src/a.rs".to_string())]);
    assert_eq!(app.sidebar_tab(), PaneTab::File(1));
    assert!(!app.sidebar_focused());
    assert_eq!(app.input.text(), "draft");
    let mut app = App::new(StatusInfo::default());
    draw(&mut app, 90, 24);
    let fx = app.update(Msg::ShowFile {
        id: 5,
        display: "src/a.rs".into(),
        line: Some(12),
    });
    assert_eq!(
        fx,
        vec![Effect::ShowFileAck {
            id: 5,
            shown: false
        }]
    );
    assert!(!app.sidebar_enabled());
    let notice = last_notice(&app).unwrap().1;
    assert_eq!(
        notice,
        "the agent points at src/a.rs:12 (/open src/a.rs:12; /sidebar shows previews)"
    );
    assert_eq!(
        crate::ui::sidebar::files::notice_target(&notice),
        Some(("src/a.rs".to_string(), Some(12)))
    );
}

/// The tabs are the conversation's: another conversation (`/new`,
/// `/resume`) or another agent closes them; the same conversation again
/// (a reattach) reads each again.
#[test]
fn a_switch_closes_the_tabs_and_a_reattach_reads_them_again() {
    let mut app = pane_app();
    app.update(Msg::Status(StatusUpdate::Agent(Some("main-a".into()))));
    app.update(Msg::Status(StatusUpdate::Session("s1".into())));
    submit(&mut app, "/open a.rs");
    let fx = app.update(Msg::Status(StatusUpdate::Session("s1".into())));
    assert_eq!(previews(&fx), [(1, "a.rs".to_string())]);
    assert_eq!(app.pane_tabs().len(), 4);
    app.update(Msg::Status(StatusUpdate::Session("s2".into())));
    assert_eq!(app.pane_tabs().len(), 3);
    assert_eq!(app.sidebar_tab(), PaneTab::Status);
    submit(&mut app, "/open a.rs");
    app.update(Msg::Status(StatusUpdate::Agent(Some("main-b".into()))));
    assert_eq!(app.pane_tabs().len(), 3);
}

/// `/open`'s argument completes from the `@` menu's paths, without `@`.
#[test]
fn open_completes_workspace_paths() {
    let (_dir, mut app) = mention_app();
    type_str(&mut app, "/open src/ma");
    answer_index(&mut app);
    type_str(&mut app, "i");
    let rows = menu_rows(&app);
    assert!(rows.iter().any(|r| r.contains("src/main.rs")), "{rows:?}");
    app.update(key(KeyCode::Tab));
    assert_eq!(app.input.text(), "/open src/main.rs ");
}
