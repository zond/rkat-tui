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

/// `/open path` and the daemon's read of it (a one-line text): the tab's
/// id.
fn open_read(app: &mut App, path: &str) -> u64 {
    let fx = submit(app, &format!("/open {path}"));
    let Some(&(id, _)) = previews(&fx).first() else {
        return 0;
    };
    app.update(Msg::Previewed {
        id,
        read: Ok(text(path, "x\n", 1)),
    });
    id
}

/// The agent's `show_file` of `path`, read: its ack's answer and the
/// tab's id (0: none was opened).
fn agent_show(app: &mut App, push: u64, path: &str, line: Option<usize>) -> (Effect, u64) {
    let fx = app.update(Msg::ShowFile {
        id: push,
        display: path.into(),
        line,
    });
    let ack = fx
        .iter()
        .find(|effect| matches!(effect, Effect::ShowFileAck { .. }))
        .cloned()
        .unwrap();
    let id = previews(&fx).first().map_or(0, |(id, _)| *id);
    if id != 0 {
        app.update(Msg::Previewed {
            id,
            read: Ok(text(path, &"line\n".repeat(100), 1)),
        });
    }
    (ack, id)
}

fn acked(push: u64, answer: crate::daemon::protocol::ShowFileAnswer) -> Effect {
    Effect::ShowFileAck { id: push, answer }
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
                file: file("p.bmp", 2048, 1),
                format: crate::daemon::protocol::ImageFormat::Bmp,
                base64: None,
                too_large: false,
            },
            "An image (BMP, 2 KiB)",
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
            content: crate::ui::sidebar::files::content_hash("fn other() {}\n"),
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

/// A file rewritten to the same length within the same millisecond is
/// another version (its text's hash): it is highlighted again, and the
/// text drawn is always the text read, even while an old highlight is
/// the one in hand (it can only colour, never show its own words).
#[test]
fn a_same_length_same_time_rewrite_shows_the_new_text() {
    let mut app = pane_app();
    submit(&mut app, "/open src/a.rs");
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "let old = 1;\n", 5)),
    });
    let job = highlight_jobs(&mut app).remove(0);
    let old = crate::ui::highlight::highlight(&job.name, &job.text);
    app.update(Msg::Highlighted {
        key: job.key.clone(),
        lines: old.clone(),
    });
    app.update(Msg::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "let new = 2;\n", 5)),
    });
    let jobs = highlight_jobs(&mut app);
    assert_eq!(jobs.len(), 1, "another version: highlighted again");
    assert_ne!(jobs[0].key, job.key);
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(cells(&buffer, 2, PANE_X, 120), "1 let new = 2;");
    // The old highlight answered for the new version (a stale answer):
    // still the new text.
    app.update(Msg::Highlighted {
        key: jobs[0].key.clone(),
        lines: old,
    });
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(cells(&buffer, 2, PANE_X, 120), "1 let new = 2;");
}

/// A highlight whose task failed leaves the file plain and is not waited
/// for: F5 asks again.
#[test]
fn a_failed_highlight_stays_plain_and_f5_asks_again() {
    let mut app = pane_app();
    submit(&mut app, "/open src/a.rs");
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "fn a() {}\n", 5)),
    });
    let job = highlight_jobs(&mut app).remove(0);
    app.update(Msg::HighlightFailed(job.key));
    let buffer = draw(&mut app, 120, 24);
    assert_eq!(cells(&buffer, 2, PANE_X, 120), "1 fn a() {}");
    app.update(Msg::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("src/a.rs", "fn a() {}\n", 5)),
    });
    assert_eq!(highlight_jobs(&mut app).len(), 1, "asked again");
}

/// A Markdown file over the highlight cap is shown as plain text with
/// line numbers (nothing rendered on the UI thread), and says so.
#[test]
fn a_large_markdown_file_is_shown_plain() {
    let mut app = pane_app();
    submit(&mut app, "/open BIG.md");
    let big = "# h\n".repeat(crate::ui::highlight::HIGHLIGHT_MAX_BYTES / 4 + 1);
    app.update(Msg::Previewed {
        id: 1,
        read: Ok(text("BIG.md", &big, 1)),
    });
    // 220 columns: the pane is 88 wide, from column 132.
    let buffer = draw(&mut app, 220, 24);
    let rows: Vec<String> = (0..24).map(|y| cells(&buffer, y, 132, 220)).collect();
    assert!(
        rows[1].contains("Markdown shown as plain text"),
        "{rows:#?}"
    );
    assert!(rows[2].trim_start().starts_with("1 # h"), "{rows:#?}");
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
        open_read(&mut app, &format!("f{i}.rs"));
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
    use crate::daemon::protocol::ShowFileAnswer;
    let mut app = pane_app();
    type_str(&mut app, "draft");
    let fx = app.update(Msg::ShowFile {
        id: 4,
        display: "src/a.rs".into(),
        line: Some(12),
    });
    assert!(fx.contains(&acked(4, ShowFileAnswer::Shown)), "{fx:?}");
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
    assert_eq!(fx, vec![acked(5, ShowFileAnswer::Told)]);
    assert!(!app.sidebar_enabled());
    let notice = last_notice(&app).unwrap().1;
    assert_eq!(
        notice,
        "the agent points at src/a.rs:12 (/open src/a.rs:12; /sidebar shows previews)"
    );
    // The notice keeps its file: a click on it, once the pane shows,
    // opens that file at that line.
    app.update(Msg::Setting {
        key: "ui.sidebar".into(),
        value: Some("true".into()),
    });
    let buffer = draw(&mut app, 120, 24);
    let row = (0..24)
        .find(|y| cells(&buffer, *y, 0, 71).contains("the agent points at"))
        .unwrap();
    app.update(down(row, 4));
    let fx = app.update(up(row, 4));
    assert_eq!(previews(&fx), [(1, "src/a.rs".to_string())]);
}

/// The notice `/open`'s click prints with the pane off opens the path it
/// names (kept with it, not read back out of its words), never a path
/// made of its text.
#[test]
fn a_clicked_path_s_notice_opens_that_path() {
    let mut app = App::new(StatusInfo::default());
    draw(&mut app, 120, 24);
    app.update(agent(AgentEvent::ToolCallRequested {
        id: "t1".into(),
        name: "read_file".into(),
        args: test_args(json!({ "path": "src/main.rs" })),
    }));
    let buffer = draw(&mut app, 120, 24);
    let row = (0..24)
        .find(|y| cells(&buffer, *y, 0, 120).contains("src/main.rs"))
        .unwrap();
    let col = u16::try_from(
        cells(&buffer, row, 0, 120)
            .chars()
            .take_while(|c| *c != 's')
            .count(),
    )
    .unwrap()
        + 2;
    app.update(down(row, col));
    app.update(up(row, col));
    assert_eq!(
        last_notice(&app).unwrap().1,
        "src/main.rs: /sidebar shows previews"
    );
    // `/open` with the pane off says so in a notice of its own words.
    submit(&mut app, "/open docs/x.md:3");
    app.update(Msg::Setting {
        key: "ui.sidebar".into(),
        value: Some("true".into()),
    });
    let buffer = draw(&mut app, 120, 24);
    let row = (0..24)
        .find(|y| cells(&buffer, *y, 0, 71).contains("src/main.rs: /sidebar"))
        .unwrap();
    app.update(down(row, 3));
    let fx = app.update(up(row, 3));
    assert_eq!(previews(&fx), [(2, "src/main.rs".to_string())]);
    // The `/open` notice is no target: its click is the notice's.
    let row = (0..24)
        .find(|y| cells(&buffer, *y, 0, 71).contains("is open in the side pane"))
        .unwrap();
    app.update(down(row, 3));
    let fx = app.update(up(row, 3));
    assert!(previews(&fx).is_empty(), "{fx:?}");
}

/// While the user has the pane, the agent's file opens in the
/// background: the user's tab stays, the new one is marked `•` until it
/// is looked at. Without the focus it is shown at once.
#[test]
fn the_agent_s_file_opens_in_the_background_while_the_user_has_the_pane() {
    use crate::daemon::protocol::ShowFileAnswer;
    let mut app = pane_app();
    let mine = open_read(&mut app, "mine.rs");
    app.update(alt('o'));
    let (ack, theirs) = agent_show(&mut app, 1, "theirs.rs", None);
    assert_eq!(ack, acked(1, ShowFileAnswer::Shown));
    assert_eq!(
        app.sidebar_tab(),
        PaneTab::File(mine),
        "the user's tab stays"
    );
    // 160 columns: room for every name (the pane from column 96).
    let buffer = draw(&mut app, 160, 24);
    assert!(
        cells(&buffer, 0, 96, 160).contains("• theirs.rs"),
        "{}",
        cells(&buffer, 0, 96, 160)
    );
    app.update(key(KeyCode::Right));
    assert_eq!(app.sidebar_tab(), PaneTab::File(theirs));
    draw(&mut app, 160, 24);
    let buffer = draw(&mut app, 160, 24);
    assert!(!cells(&buffer, 0, 96, 160).contains('•'), "seen");
    // Without the focus: shown at once.
    app.update(key(KeyCode::Esc));
    let (_, other) = agent_show(&mut app, 2, "other.rs", None);
    assert_eq!(app.sidebar_tab(), PaneTab::File(other));
}

/// The agent's show of a file already open moves its view only when it
/// names a line.
#[test]
fn the_agent_moves_an_open_file_s_view_only_to_a_named_line() {
    let mut app = pane_app();
    let id = open_read(&mut app, "a.rs");
    app.update(Msg::Previewed {
        id,
        read: Ok(text("a.rs", &"line\n".repeat(200), 1)),
    });
    app.update(alt('o'));
    app.update(key(KeyCode::PageDown));
    app.update(key(KeyCode::Esc));
    let top = |app: &App| app.sidebar.files.tab(id).unwrap().top;
    let before = top(&app);
    assert!(before > 0);
    agent_show(&mut app, 1, "a.rs", None);
    assert_eq!(top(&app), before, "no line: the view stays");
    agent_show(&mut app, 2, "a.rs", Some(100));
    assert_eq!(top(&app), 96);
}

/// The agent never closes a tab the user opened: at the cap its own tabs
/// go first, and with all eight the user's it is told the tabs are full
/// (the user gets the notice line).
#[test]
fn the_agent_never_evicts_the_user_s_tabs() {
    use crate::daemon::protocol::ShowFileAnswer;
    let mut app = pane_app();
    for i in 0..MAX_FILE_TABS - 1 {
        open_read(&mut app, &format!("u{i}.rs"));
    }
    let (_, agents) = agent_show(&mut app, 1, "agent1.rs", None);
    assert_eq!(app.pane_tabs().len(), 3 + MAX_FILE_TABS);
    // Full, one of them the agent's: the agent's next replaces it.
    let (ack, next) = agent_show(&mut app, 2, "agent2.rs", None);
    assert_eq!(ack, acked(2, ShowFileAnswer::Shown));
    let tabs = app.pane_tabs();
    assert!(
        !tabs.contains(&PaneTab::File(agents)),
        "the agent's own went"
    );
    assert!(tabs.contains(&PaneTab::File(next)));
    assert!(tabs.contains(&PaneTab::File(1)), "the user's oldest stays");
    // The user opens one more: the agent's tab goes, not the user's.
    open_read(&mut app, "u7.rs");
    let tabs = app.pane_tabs();
    assert!(!tabs.contains(&PaneTab::File(next)));
    assert!(tabs.contains(&PaneTab::File(1)));
    // All the user's: the agent is told, the user gets the line.
    let (ack, opened) = agent_show(&mut app, 3, "agent3.rs", Some(4));
    assert_eq!(ack, acked(3, ShowFileAnswer::Full));
    assert_eq!(opened, 0);
    assert_eq!(app.pane_tabs().len(), 3 + MAX_FILE_TABS);
    assert_eq!(
        last_notice(&app).unwrap().1,
        "the agent points at agent3.rs:4 (/open agent3.rs:4; the side pane's tabs are full)"
    );
}

/// A file opened under another spelling at the cap closes nothing: it is
/// the open tab, and no unrelated tab went before that was known.
#[test]
fn a_duplicate_at_the_cap_evicts_nothing() {
    let mut app = pane_app();
    for i in 0..MAX_FILE_TABS {
        open_read(&mut app, &format!("f{i}.rs"));
    }
    let fx = submit(&mut app, "/open ./f3.rs");
    let (id, _) = previews(&fx)[0];
    assert_eq!(
        app.pane_tabs().len(),
        3 + MAX_FILE_TABS + 1,
        "nothing closed yet"
    );
    app.update(Msg::Previewed {
        id,
        read: Ok(text("f3.rs", "x\n", 1)),
    });
    let tabs = app.pane_tabs();
    assert_eq!(tabs.len(), 3 + MAX_FILE_TABS);
    assert!(tabs.contains(&PaneTab::File(1)), "the oldest stays");
    assert_eq!(app.sidebar_tab(), PaneTab::File(4), "the open one");
}

/// A click on prose beside a link, or on a word the link's text shares,
/// folds or does nothing as before; only the link's own cells open it.
#[test]
fn only_a_click_on_the_link_itself_opens_it() {
    let mut app = pane_app();
    app.transcript.push(Block::Assistant {
        md: "the src tree: see [the notes](docs/notes.md) in src".into(),
    });
    let buffer = draw(&mut app, 120, 24);
    let left: Vec<String> = (0..24).map(|y| cells(&buffer, y, 0, 71)).collect();
    let at = left.iter().position(|r| r.contains("the notes")).unwrap();
    let y = u16::try_from(at).unwrap();
    let column = |needle: &str| {
        let row = &left[at];
        u16::try_from(row[..row.find(needle).unwrap()].chars().count()).unwrap()
    };
    // "the" and "src" of the prose: the link's text has "the", the
    // destination has neither.
    for x in [
        column("the src") + 1,
        column("src tree") + 1,
        column("in src") + 4,
    ] {
        app.update(down(y, x));
        let fx = app.update(up(y, x));
        assert!(previews(&fx).is_empty(), "{x}: {fx:?}");
    }
    let x = column("the notes") + 5;
    app.update(down(y, x));
    let fx = app.update(up(y, x));
    assert_eq!(previews(&fx), [(1, "docs/notes.md".to_string())]);
    // The URL suffix is the link's too (the file is open: its tab is
    // selected, nothing is read again).
    app.sidebar.tab = PaneTab::Status;
    let x = column("(docs/notes.md)") + 3;
    app.update(down(y, x));
    let fx = app.update(up(y, x));
    assert!(previews(&fx).is_empty());
    assert_eq!(app.sidebar_tab(), PaneTab::File(1));
    // A click on a tool call's line still folds it.
    app.update(agent(AgentEvent::ToolCallRequested {
        id: "t1".into(),
        name: "glob".into(),
        args: test_args(json!({ "pattern": "*" })),
    }));
    let buffer = draw(&mut app, 120, 24);
    let row = (0..24)
        .find(|y| cells(&buffer, *y, 0, 71).contains('*'))
        .unwrap();
    let id = app.block_at_row(row).unwrap();
    let before = tool_collapsed(&app, id);
    click_at(&mut app, row);
    assert_ne!(tool_collapsed(&app, id), before);
}

/// A code block's fences and rows (in column 0, behind no margin) do not
/// move the links after it: a click on a link below a block, in an
/// answer that opens with one, still opens it; a click on the code opens
/// nothing; a tool call's line below still folds.
#[test]
fn a_link_after_a_code_block_is_still_found_where_it_is_drawn() {
    let mut app = pane_app();
    app.transcript.push(Block::Assistant {
        md: "```sh\nls docs\nwc -l docs/notes.md\n```\n\nsee [the notes](docs/notes.md)".into(),
    });
    let buffer = draw(&mut app, 120, 24);
    let left: Vec<String> = (0..24).map(|y| cells(&buffer, y, 0, 71)).collect();
    let code = left
        .iter()
        .position(|r| r == "wc -l docs/notes.md")
        .unwrap();
    let y = u16::try_from(code).unwrap();
    app.update(down(y, 8));
    let fx = app.update(up(y, 8));
    assert!(previews(&fx).is_empty(), "{fx:?}");
    let at = left.iter().position(|r| r.contains("the notes")).unwrap();
    assert_eq!(left[at], "  see the notes (docs/notes.md)");
    let y = u16::try_from(at).unwrap();
    app.update(down(y, 8));
    let fx = app.update(up(y, 8));
    assert_eq!(previews(&fx), [(1, "docs/notes.md".to_string())]);
    app.update(agent(AgentEvent::ToolCallRequested {
        id: "t1".into(),
        name: "glob".into(),
        args: test_args(json!({ "pattern": "*" })),
    }));
    let buffer = draw(&mut app, 120, 24);
    let row = (0..24)
        .find(|y| cells(&buffer, *y, 0, 71).contains('*'))
        .unwrap();
    let id = app.block_at_row(row).unwrap();
    let before = tool_collapsed(&app, id);
    click_at(&mut app, row);
    assert_ne!(tool_collapsed(&app, id), before);
}

/// A control or bidi character in a file name is drawn as `�` in the tab
/// label, the title row and the Files tab, and the bar's columns are the
/// sanitised text's.
#[test]
fn control_and_bidi_characters_in_names_are_drawn_safely() {
    let mut app = pane_app();
    let name = "evil\u{202e}sr.\u{7}rs";
    // The agent's words (a typed name would lose its control character).
    agent_show(&mut app, 1, name, None);
    app.update(agent(AgentEvent::ToolCallRequested {
        id: "t1".into(),
        name: "read_file".into(),
        args: test_args(json!({ "path": name })),
    }));
    app.update(agent(AgentEvent::ToolExecutionCompleted {
        id: "t1".into(),
        name: "read_file".into(),
        is_error: false,
        duration_ms: 1,
    }));
    let buffer = draw(&mut app, 120, 24);
    let all: String = (0..buffer.area.height)
        .flat_map(|y| (PANE_X..120).map(move |x| (x, y)))
        .map(|at| buffer[at].symbol().to_string())
        .collect();
    assert!(!all.contains('\u{202e}') && !all.contains('\u{7}'), "{all}");
    let bar = cells(&buffer, 0, PANE_X, 120);
    assert!(bar.contains("evil\u{fffd}sr.\u{fffd}rs ×"), "{bar}");
    let title = cells(&buffer, 1, PANE_X, 120);
    assert!(title.contains("evil\u{fffd}sr.\u{fffd}rs"), "{title}");
    // The `×` is where the frame says.
    let frame = app.sidebar.frame.clone().unwrap();
    let (_, x) = frame.closes[0];
    assert_eq!(buffer[(x, 0)].symbol(), "×");
    app.sidebar.tab = PaneTab::Files;
    let buffer = draw(&mut app, 120, 24);
    let rows = pane_rows(&buffer).join("\n");
    assert!(rows.contains("evil\u{fffd}sr.\u{fffd}rs"), "{rows}");
}

/// A click on the Files tab opens the path its row showed in the last
/// frame, even when a tool call landed since and moved the rows.
#[test]
fn a_files_row_click_opens_the_path_it_showed() {
    let mut app = pane_app();
    let done = |app: &mut App, id: &str, path: &str| {
        app.update(agent(AgentEvent::ToolCallRequested {
            id: id.into(),
            name: "read_file".into(),
            args: test_args(json!({ "path": path })),
        }));
        app.update(agent(AgentEvent::ToolExecutionCompleted {
            id: id.into(),
            name: "read_file".into(),
            is_error: false,
            duration_ms: 1,
        }));
    };
    done(&mut app, "t1", "a.rs");
    done(&mut app, "t2", "b.rs");
    app.sidebar.tab = PaneTab::Files;
    let buffer = draw(&mut app, 120, 24);
    assert!(cells(&buffer, 2, PANE_X, 120).contains("b.rs"));
    // Lands before the click: the list is c, b, a now.
    done(&mut app, "t3", "c.rs");
    app.update(down(2, PANE_X + 4));
    let fx = app.update(up(2, PANE_X + 4));
    assert!(fx.is_empty());
    let fx = previews_of_open(&app);
    assert_eq!(fx, ["b.rs"]);
}

/// The paths of the open file tabs, as asked.
fn previews_of_open(app: &App) -> Vec<String> {
    app.sidebar
        .files
        .tabs
        .iter()
        .map(|tab| tab.asked.clone())
        .collect()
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
