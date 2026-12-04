//! The side pane's file previews through the real daemon: `rkat/preview`
//! reads for a client bound to an agent only where that agent's file
//! tools read without a question, and says what a file that is no text
//! is; the agents' `show_file` checks the path the same way, pushes
//! `rkat/show_file` to the agent's clients and tells the agent what they
//! did with it; `agent.show_file = false` builds the agent without it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use crate::common;
use crate::rig;

use common::{ScriptedLlmClient, Step, Workspace};
use rig::Running;
use rkat_tui::client::remote;
use rkat_tui::daemon::protocol::{self, FilePreview, PreviewParams, method};
use rkat_tui::tools::SHOW_FILE;
use serde_json::json;

async fn preview(connection: &rkat_tui::client::transport::Connection, path: &str) -> FilePreview {
    remote::call::<method::Preview>(connection, &PreviewParams { path: path.into() })
        .await
        .unwrap()
}

/// Every outcome of a preview: a text file (relative or absolute), a
/// missing one, a directory, a binary and an image by their bytes, a file
/// outside the workspace and the workspace's realm (refused, saying why);
/// a probe bound to no agent is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_reads_only_where_the_agent_s_file_tools_read() {
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.root.join("src")).unwrap();
    std::fs::write(ws.root.join("src/a.rs"), "fn main() {}\n").unwrap();
    std::fs::write(ws.root.join("blob.bin"), b"ab\0cd").unwrap();
    std::fs::write(ws.root.join("pic.png"), b"\x89PNG\r\n\x1a\nrest").unwrap();
    let outside = ws.sibling("outside.txt");
    std::fs::write(&outside, "secret-ish\n").unwrap();
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let bound = daemon.connect_bound().await;
    match preview(&bound, "src/a.rs").await {
        FilePreview::Text {
            file,
            text,
            truncated,
        } => {
            assert_eq!(text, "fn main() {}\n");
            assert!(!truncated);
            assert_eq!(file.display, "src/a.rs");
            assert_eq!(file.len, 13);
            assert!(file.modified_ms.is_some());
        }
        other => panic!("{other:?}"),
    }
    let absolute = ws.root.join("src/a.rs").display().to_string();
    assert!(matches!(
        preview(&bound, &absolute).await,
        FilePreview::Text { file, .. } if file.display == "src/a.rs"
    ));
    assert!(matches!(
        preview(&bound, "src/gone.rs").await,
        FilePreview::NotFound { .. }
    ));
    assert!(matches!(
        preview(&bound, "src").await,
        FilePreview::Directory { .. }
    ));
    assert!(matches!(
        preview(&bound, "blob.bin").await,
        FilePreview::Binary { .. }
    ));
    // An image the pane draws comes whole, as base64 of its bytes (the
    // daemon decodes nothing); one over the cap only says so; another
    // format only names itself.
    match preview(&bound, "pic.png").await {
        FilePreview::Image {
            format,
            base64,
            too_large,
            ..
        } => {
            assert_eq!(format, rkat_tui::daemon::protocol::ImageFormat::Png);
            assert!(!too_large);
            assert_eq!(
                rkat_tui::hex::base64_decode(&base64.unwrap()).unwrap(),
                b"\x89PNG\r\n\x1a\nrest"
            );
        }
        other => panic!("{other:?}"),
    }
    let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
    big.resize(9 * 1024 * 1024, 0);
    std::fs::write(ws.root.join("big.png"), &big).unwrap();
    assert!(matches!(
        preview(&bound, "big.png").await,
        FilePreview::Image {
            base64: None,
            too_large: true,
            ..
        }
    ));
    // (A BMP's header has NUL bytes: "BM" before a text is text.)
    std::fs::write(ws.root.join("old.bmp"), b"BM\0\0\0\0xx").unwrap();
    assert!(matches!(
        preview(&bound, "old.bmp").await,
        FilePreview::Image {
            base64: None,
            too_large: false,
            format: rkat_tui::daemon::protocol::ImageFormat::Bmp,
            ..
        }
    ));
    // A link in the workspace to an image outside: refused, no bytes.
    std::fs::write(ws.sibling("away.png"), b"\x89PNG\r\n\x1a\naway").unwrap();
    std::os::unix::fs::symlink(ws.sibling("away.png"), ws.root.join("away.png")).unwrap();
    assert!(matches!(
        preview(&bound, "away.png").await,
        FilePreview::NotPermitted { .. }
    ));
    match preview(&bound, &outside.display().to_string()).await {
        FilePreview::NotPermitted { why, .. } => {
            assert!(why.contains("outside the workspace"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    // The test's config directory holds the realm (beside the workspace).
    let config = common::config_dir_for(&ws.root);
    match preview(&bound, &config.display().to_string()).await {
        FilePreview::NotPermitted { .. } => {}
        other => panic!("the config directory was read: {other:?}"),
    }
    let probe = daemon.connect().await;
    let err = remote::call::<method::Preview>(
        &probe,
        &PreviewParams {
            path: "src/a.rs".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("works with none"), "{err}");
    drop(bound);
    drop(probe);
    daemon.stop().await;
}

/// The agent's `show_file` reaches its client as `rkat/show_file`; the
/// client's answer decides what the agent is told: shown, or the pane
/// closed (the user was told the path). A path outside is refused before
/// anything is pushed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_file_pushes_to_the_client_and_tells_the_agent_its_answer() {
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.root.join("src")).unwrap();
    std::fs::write(ws.root.join("src/a.rs"), "fn main() {}\n").unwrap();
    let call = |id: &'static str, path: &str| Step::Tool {
        id,
        name: SHOW_FILE,
        args: json!({ "path": path, "line": 3 }),
    };
    let outside = ws.sibling("elsewhere.txt").display().to_string();
    let realm_file = common::realm_of(&ws.root)
        .join("workspace.toml")
        .display()
        .to_string();
    let llm = ScriptedLlmClient::new(vec![
        call("s1", "src/a.rs"),
        Step::Text("one"),
        call("s2", "src/a.rs"),
        Step::Text("two"),
        call("s3", &outside),
        Step::Text("three"),
        call("s4", &realm_file),
        Step::Text("four"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    // Two clients of the agent, and a probe bound to none.
    let (first, first_notes) = daemon.connect_bound_with_notes().await;
    let (second, second_notes) = daemon.connect_bound_with_notes().await;
    let (_probe, mut probe_notes) = daemon.connect_with_notes().await;
    let first = Arc::new(first);
    let second = Arc::new(second);
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    // A client answering each push with `answer(n)` (n: the push's count).
    let client = |connection: &Arc<rkat_tui::client::transport::Connection>,
                  mut notes: tokio::sync::mpsc::UnboundedReceiver<
        rkat_tui::client::transport::Notification,
    >,
                  answer: fn(usize) -> protocol::ShowFileAnswer| {
        let answering = Arc::clone(connection);
        let pushes = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut n = 0;
            while let Some(note) = notes.recv().await {
                if note.method != protocol::SHOW_FILE {
                    continue;
                }
                let push: protocol::ShowFileNote = serde_json::from_value(note.params).unwrap();
                pushes.lock().push(push.clone());
                let params = protocol::ShowFileAckParams {
                    id: push.id,
                    answer: answer(n),
                };
                remote::call::<method::ShowFileAck>(&answering, &params)
                    .await
                    .unwrap();
                // The same answer again counts once.
                remote::call::<method::ShowFileAck>(&answering, &params)
                    .await
                    .unwrap();
                n += 1;
            }
        })
    };
    // The first client's pane is closed; the second shows the first push
    // only.
    let a = client(&first, first_notes, |_| protocol::ShowFileAnswer::Told);
    let b = client(&second, second_notes, |n| {
        if n == 0 {
            protocol::ShowFileAnswer::Shown
        } else {
            protocol::ShowFileAnswer::Told
        }
    });
    daemon.prompt(&first, "show it").await;
    daemon.prompt(&first, "again").await;
    daemon.prompt(&first, "outside").await;
    daemon.prompt(&first, "the realm").await;
    let requests = llm.requests();
    // Each call's result is in the request after it.
    let told = |id: &str| {
        let at = match id {
            "s1" => 1,
            "s2" => 3,
            "s3" => 5,
            _ => 7,
        };
        common::tool_text(&requests[at], id)
    };
    assert!(
        told("s1").contains("shown in the user's side pane: `src/a.rs` at line 3"),
        "one client showed it: {}",
        told("s1")
    );
    assert!(
        told("s2").contains("side pane is closed or too narrow"),
        "{}",
        told("s2")
    );
    // Outside and sealed alike: one sentence that says nothing of what
    // lies there.
    for (id, given) in [("s3", &outside), ("s4", &realm_file)] {
        assert_eq!(
            told(id),
            format!(
                "`{given}` is not in the workspace or a directory you may read: nothing was shown"
            )
        );
    }
    let pushes = seen.lock().clone();
    assert_eq!(pushes.len(), 4, "two pushes, to both clients; none refused");
    assert_eq!(pushes[0].display, "src/a.rs");
    assert_eq!(pushes[0].line, Some(3));
    assert_eq!(
        pushes[0].path,
        ws.root.join("src/a.rs").canonicalize().unwrap()
    );
    // The probe, bound to no agent, never heard of it.
    while let Ok(note) = probe_notes.try_recv() {
        assert_ne!(note.method, protocol::SHOW_FILE);
    }
    assert_eq!(
        daemon.local().core().show_files.waiting(),
        0,
        "none left waiting"
    );
    a.abort();
    b.abort();
    drop(first);
    drop(second);
    daemon.stop().await;
}

/// A preview reads what was checked: a link in the workspace to a file
/// outside, or into the realm, and a `..` path into the realm, are
/// refused; a link to a file in the workspace reads; a FIFO is answered
/// at once; a user's deny rule for `read_file` refuses; a directory the
/// user granted reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_follows_no_link_out_and_never_blocks() {
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.root.join("src")).unwrap();
    std::fs::write(ws.root.join("src/a.rs"), "fn main() {}\n").unwrap();
    std::fs::write(ws.root.join("denied.txt"), "no\n").unwrap();
    let outside = ws.sibling("outside.txt");
    std::fs::write(&outside, "secret-ish\n").unwrap();
    let granted = ws.sibling("granted");
    std::fs::create_dir_all(&granted).unwrap();
    std::fs::write(granted.join("g.txt"), "granted\n").unwrap();
    let realm = common::realm_of(&ws.root);
    std::os::unix::fs::symlink(&outside, ws.root.join("out.txt")).unwrap();
    std::os::unix::fs::symlink(realm.join("workspace.toml"), ws.root.join("realm.toml")).unwrap();
    std::os::unix::fs::symlink(ws.root.join("src/a.rs"), ws.root.join("inside.rs")).unwrap();
    nix::unistd::mkfifo(&ws.root.join("pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let granted_arg = granted.display().to_string();
    let daemon = Running::start_with(
        &common::args_with(
            &ws.root,
            &[
                "--deny",
                "read_file=denied.txt",
                "--confinement-read",
                &granted_arg,
            ],
        ),
        Running::options(&ws.root, &llm),
    )
    .await;
    let bound = daemon.connect_bound().await;
    for path in ["out.txt", "realm.toml", "denied.txt"] {
        assert!(
            matches!(
                preview(&bound, path).await,
                FilePreview::NotPermitted { .. }
            ),
            "{path}"
        );
    }
    let climb = format!(
        "../{}/workspace.toml",
        realm
            .strip_prefix(ws.root.parent().unwrap())
            .unwrap()
            .display()
    );
    assert!(
        matches!(
            preview(&bound, &climb).await,
            FilePreview::NotPermitted { .. }
        ),
        "{climb}"
    );
    assert!(
        matches!(preview(&bound, "inside.rs").await, FilePreview::Text { ref text, .. } if text == "fn main() {}\n")
    );
    assert!(
        matches!(preview(&bound, &granted.join("g.txt").display().to_string()).await, FilePreview::Text { ref text, .. } if text == "granted\n")
    );
    let fifo = tokio::time::timeout(std::time::Duration::from_secs(10), preview(&bound, "pipe"))
        .await
        .expect("a FIFO is answered at once");
    assert!(
        matches!(fifo, FilePreview::Unreadable { ref why, .. } if why.contains("not a regular file")),
        "{fifo:?}"
    );
    drop(bound);
    daemon.stop().await;
}

/// With no client attached the agent is told so (a run the daemon
/// started itself).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_file_without_a_client_says_nothing_was_shown() {
    let ws = Workspace::new();
    std::fs::write(ws.root.join("a.txt"), "a\n").unwrap();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "s1",
            name: SHOW_FILE,
            args: json!({ "path": "a.txt" }),
        },
        Step::Text("done"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    daemon
        .local()
        .steer_for_test(&daemon.agent, "look")
        .await
        .unwrap();
    common::until(|| llm.requests().len() >= 2).await;
    daemon.idle(&daemon.agent).await;
    let text = common::tool_text(&llm.requests()[1], "s1");
    assert!(text.contains("no client is attached"), "{text}");
    daemon.stop().await;
}

/// `show_file` is the agents' by default and absent with
/// `agent.show_file = false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_file_is_offered_unless_the_setting_turns_it_off() {
    for (extra, offered) in [
        (&[][..], true),
        (&["--set", "agent.show_file=false"][..], false),
    ] {
        let ws = Workspace::new();
        let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
        let daemon = Running::start_with(
            &common::args_with(&ws.root, extra),
            Running::options(&ws.root, &llm),
        )
        .await;
        let connection = daemon.connect_bound().await;
        daemon.prompt(&connection, "hi").await;
        let has = llm.recorded()[0].tools.iter().any(|tool| tool == SHOW_FILE);
        assert_eq!(has, offered, "{extra:?}");
        drop(connection);
        daemon.stop().await;
    }
}
