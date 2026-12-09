//! Background shell jobs on the daemon's agent: the engine
//! cannot run them for a member with the mob tools (`docs/evidence.md`,
//! "Background shell jobs"), so the job tools are withheld and `shell`
//! with `background` is refused, typed, before the engine sees it. The
//! foreground shell still runs.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use common::{ScriptedLlmClient, Step, Workspace};
use meerkat_core::Message;
use rig::Attached;
use rkat_tui::approval::policy::{BACKGROUND_SHELL_UNAVAILABLE, SHELL_JOB_TOOLS};
use rkat_tui::ui::Effect;
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_shell_is_refused_and_the_job_tools_are_withheld() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": "touch background.ran", "background": true}),
        },
        Step::Tool {
            id: "fg",
            name: "shell",
            args: json!({"command": "touch foreground.ran"}),
        },
        Step::Text("done"),
    ]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("run it in the background".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "done");
    let seen = llm.recorded();

    // The job tools are not offered; the shell is, and its own schema still
    // offers `background` (its job manager has the durable job runtime).
    for tool in SHELL_JOB_TOOLS {
        assert!(!seen[0].tools.iter().any(|t| t == tool), "{tool} offered");
    }
    let shell = seen[0].tools.iter().position(|t| t == "shell").unwrap();
    assert!(
        seen[0].schemas[shell]["properties"]
            .get("background")
            .is_some(),
        "{}",
        seen[0].schemas[shell]
    );

    // The gate refuses it, typed, with what to do instead. Through Meerkat
    // 0.9.19 the engine refused it first (the agent's catalog lost the
    // shell's background mode beside the mob tools); 0.9.20 keeps the
    // mode, so the gate's own refusal applies to the agent too. Nothing
    // ran.
    let refused = common::tool_text(&seen[1].messages, "bg");
    assert!(
        refused.contains(rkat_tui::approval::policy::BACKGROUND_SHELL_UNAVAILABLE),
        "{refused}"
    );
    // The foreground command after it ran: the refusal is the background
    // job's alone.
    assert!(ws.root.join("foreground.ran").exists());
    assert!(!ws.root.join("background.ran").exists());
    rig.quit().await;
}

/// A helper without the mob tools has the shell's background mode; the gate
/// refuses it, typed, with what to do instead, and nothing runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helpers_background_shell_is_refused_by_the_gate() {
    let ws = Workspace::new();
    const TASK: &str = "build it in the background";
    let step = Step::Dynamic(std::sync::Arc::new(|messages: &[Message]| {
        if common::is_helper(messages, TASK) {
            return if common::after(messages, "bg") {
                Step::Text("could not")
            } else {
                Step::Tool {
                    id: "bg",
                    name: "shell",
                    args: json!({"command": "touch background.ran", "background": true}),
                }
            };
        }
        if common::told_finished(messages) {
            return Step::Text("done");
        }
        if common::after(messages, "a1") {
            return Step::Text("waiting");
        }
        common::assign("a1", "builder", TASK)
    }));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start a build".into()));
    rig.turn_finished().await.unwrap();
    common::until(|| common::parent_told(&llm, TASK, "builder")).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    let seen = llm.recorded();
    let helper: Vec<_> = seen
        .iter()
        .filter(|r| common::is_helper(&r.messages, TASK))
        .collect();
    for tool in SHELL_JOB_TOOLS {
        assert!(!helper[0].tools.iter().any(|t| t == tool), "{tool} offered");
    }
    let refused: serde_json::Value =
        serde_json::from_str(&common::tool_text(&helper[1].messages, "bg")).unwrap();
    assert_eq!(refused["error"], "policy_denied", "{refused}");
    assert_eq!(
        refused["data"]["message"],
        format!("Not available: {BACKGROUND_SHELL_UNAVAILABLE}."),
        "{refused}"
    );
    assert!(!ws.root.join("background.ran").exists());
    rig.quit().await;
}
