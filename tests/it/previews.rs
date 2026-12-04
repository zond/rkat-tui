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
    assert!(matches!(
        preview(&bound, "pic.png").await,
        FilePreview::Image { .. }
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
    let llm = ScriptedLlmClient::new(vec![
        call("s1", "src/a.rs"),
        Step::Text("one"),
        call("s2", "src/a.rs"),
        Step::Text("two"),
        call("s3", &outside),
        Step::Text("three"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    let (connection, mut notes) = daemon.connect_bound_with_notes().await;
    let connection = Arc::new(connection);
    // The client: the first push is shown, the second is not.
    let answering = Arc::clone(&connection);
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let pushes = Arc::clone(&seen);
    let client = tokio::spawn(async move {
        let mut shown = true;
        while let Some(note) = notes.recv().await {
            if note.method != protocol::SHOW_FILE {
                continue;
            }
            let push: protocol::ShowFileNote = serde_json::from_value(note.params).unwrap();
            pushes.lock().push(push.clone());
            remote::call::<method::ShowFileAck>(
                &answering,
                &protocol::ShowFileAckParams { id: push.id, shown },
            )
            .await
            .unwrap();
            shown = false;
        }
    });
    daemon.prompt(&connection, "show it").await;
    daemon.prompt(&connection, "again").await;
    daemon.prompt(&connection, "outside").await;
    let requests = llm.requests();
    // Each call's result is in the request after it.
    let told = |id: &str| {
        let at = match id {
            "s1" => 1,
            "s2" => 3,
            _ => 5,
        };
        common::tool_text(&requests[at], id)
    };
    assert!(
        told("s1").contains("shown in the user's side pane: `src/a.rs` at line 3"),
        "{}",
        told("s1")
    );
    assert!(
        told("s2").contains("side pane is closed or too narrow"),
        "{}",
        told("s2")
    );
    assert!(
        told("s3").contains("outside the workspace"),
        "{}",
        told("s3")
    );
    let pushes = seen.lock().clone();
    assert_eq!(pushes.len(), 2, "the refused path was not pushed");
    assert_eq!(pushes[0].display, "src/a.rs");
    assert_eq!(pushes[0].line, Some(3));
    assert_eq!(
        pushes[0].path,
        ws.root.join("src/a.rs").canonicalize().unwrap()
    );
    client.abort();
    drop(connection);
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
