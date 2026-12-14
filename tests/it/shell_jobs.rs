//! Background shell jobs (`shell` with `background`) on the daemon's
//! agent: the call returns the job's id at once, the job outlives the turn,
//! its end comes back by itself as a notice that starts a run of the idle
//! agent (and shows as the job's outcome), the job controls list, read and
//! cancel it, and a cancel ends every process of it. A job ends with its
//! conversation (`/new`), with its agent leaving and with the daemon's
//! stop (`daemon::shell_jobs`). It is judged as the same command in the
//! foreground, and a helper starts none. The agents have background jobs
//! only unconfined (the rig's default): under the sandbox none is offered
//! and a call is refused (`approval::policy::BackgroundJobs`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::path::Path;
use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace, leak};
use meerkat_core::{AgentEvent, Message};
use rig::{Attached, Setup};
use rkat_tui::approval::engine::BACKGROUND_HELPER;
use rkat_tui::approval::policy::SHELL_JOB_TOOLS;
use rkat_tui::daemon::tool_texts::BACKGROUND_SENTENCE;
use rkat_tui::ui::transcript::outcome::JobOutcome;
use rkat_tui::ui::{Effect, Msg};
use serde_json::json;

/// Whether the request `messages` answers a background job's notice
/// (among the inputs after its last answer).
fn notice_in(messages: &[Message]) -> bool {
    let from = messages
        .iter()
        .rposition(|m| matches!(m, Message::BlockAssistant(_)))
        .map_or(0, |at| at + 1);
    messages[from..].iter().any(is_notice)
}

fn is_notice(message: &Message) -> bool {
    matches!(message, Message::SystemNotice(notice) if format!("{:?}", notice.kind) == "BackgroundJob")
}

/// The job id of the receipt of the call `id`.
fn job_of(messages: &[Message], id: &str) -> String {
    let text = common::tool_text(messages, id);
    let value: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|_| panic!("not a receipt: {text}"));
    value["job_id"].as_str().unwrap().to_string()
}

/// Whether process `pid` is alive (not reaped and not a zombie).
fn alive(pid: &str) -> bool {
    std::fs::read_to_string(Path::new("/proc").join(pid).join("stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_string))
        })
        .is_some_and(|state| state != "Z")
}

/// The pid a job wrote to `file`, once it is there.
async fn pid_in(file: &Path) -> String {
    common::poll(async || {
        let text = std::fs::read_to_string(file).ok()?;
        (!text.trim().is_empty()).then(|| text.trim().to_string())
    })
    .await
}

/// A command that writes its pid to `pid` and a child's to `kid`, and
/// runs until killed.
fn long_job(root: &Path) -> &'static str {
    leak(format!(
        "sleep 300 & echo $! > {r}/kid; echo $$ > {r}/pid; wait",
        r = root.display()
    ))
}

/// The client was told a background job's end: its run's input is the
/// engine's notice, which reads as the job's outcome.
fn outcome_of(msg: &Msg) -> Option<JobOutcome> {
    match msg {
        Msg::RemoteTurn {
            prompt: Some(prompt),
        } => JobOutcome::from_text(prompt),
        _ => None,
    }
}

/// A background job's outcome as the client shows it: from its own run's
/// input ([`outcome_of`]), or from the engine's event when the job ended
/// inside a run that was open.
fn told_of(msg: &Msg) -> Option<JobOutcome> {
    match msg {
        Msg::Agent(env) => match &env.payload {
            AgentEvent::BackgroundJobCompleted {
                job_id,
                display_name,
                terminal_status,
                detail,
            } => JobOutcome::of(display_name, job_id, terminal_status.as_str(), detail),
            _ => None,
        },
        other => outcome_of(other),
    }
}

/// The call returns the job's id at once and the job outlives the turn;
/// its end starts a run of the idle agent with the engine's notice (its
/// status and output), which the client shows as the job's outcome and
/// the audit log records as a run nobody typed; `shell_jobs` and
/// `shell_job_status` read it afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_job_returns_at_once_and_its_end_starts_a_run() {
    let ws = Workspace::new();
    let root = ws.root.clone();
    let command = leak(format!(
        "echo $$ > {r}/pid; while [ ! -e {r}/go ]; do sleep 0.05; done; echo JOB-OUT",
        r = root.display()
    ));
    let step = Step::Dynamic(Arc::new(move |messages: &[Message]| {
        if common::after(messages, "bg") {
            return Step::Text("started");
        }
        if common::after(messages, "jobs") {
            let job = job_of(messages, "bg");
            return Step::Tool {
                id: "st",
                name: "shell_job_status",
                args: json!({"job_id": job}),
            };
        }
        if common::after(messages, "st") {
            return Step::Text("listed");
        }
        if notice_in(messages) {
            return Step::Text("heard");
        }
        let inputs = common::run_inputs(messages);
        if inputs.contains("LIST") {
            return Step::Tool {
                id: "jobs",
                name: "shell_jobs",
                args: json!({}),
            };
        }
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": command, "background": true}),
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    // The turn is over and the job runs on.
    let pid = pid_in(&root.join("pid")).await;
    assert!(alive(&pid), "the job's shell {pid} should still run");
    let receipt = common::tool_text(&llm.recorded()[1].messages, "bg");
    assert!(receipt.contains("\"status\":\"queued\""), "{receipt}");
    let job = job_of(&llm.recorded()[1].messages, "bg");

    std::fs::write(root.join("go"), "").unwrap();
    let told = rig.wait_for(|msg| outcome_of(msg).is_some()).await;
    let outcome = outcome_of(&told).unwrap();
    assert_eq!(outcome.job.as_deref(), Some(job.as_str()));
    assert_eq!(outcome.status, "completed");
    assert!(
        outcome.text.as_deref().unwrap().contains("JOB-OUT"),
        "{outcome:?}"
    );
    assert_eq!(rig.turn_finished().await.unwrap().text, "heard");
    // The model read the engine's notice with the job's output.
    let heard = llm
        .recorded()
        .into_iter()
        .find(|r| notice_in(&r.messages))
        .unwrap();
    let notice = format!(
        "{:?}",
        heard.messages.iter().find(|m| is_notice(m)).unwrap()
    );
    assert!(
        notice.contains(&job) && notice.contains("JOB-OUT"),
        "{notice}"
    );
    // A run nobody typed, in the audit log.
    let audit = std::fs::read_to_string(common::realm_of(&ws.root).join("audit.jsonl")).unwrap();
    assert!(
        audit.lines().any(|line| line.contains("run_triggered")
            && line.contains("a detached job's end: Background job job_")),
        "{audit}"
    );

    rig.send(Effect::StartTurn("LIST".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "listed");
    let last = llm.recorded().last().unwrap().messages.clone();
    let jobs = common::tool_text(&last, "jobs");
    assert!(jobs.contains(&job) && jobs.contains("completed"), "{jobs}");
    let status = common::tool_text(&last, "st");
    assert!(status.contains("completed"), "{status}");
    rig.quit().await;
}

/// A job that ends while its agent works is told inside that run: the
/// notice is in the run's next model request, and no run of its own
/// follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_that_ends_during_a_run_is_told_in_that_run() {
    let ws = Workspace::new();
    let root = ws.root.clone();
    let job = leak(format!(
        "while [ ! -e {r}/go ]; do sleep 0.05; done; echo JOB-OUT",
        r = root.display()
    ));
    let go = leak(format!("touch {r}/go; sleep 3", r = root.display()));
    let step = Step::Dynamic(Arc::new(move |messages: &[Message]| {
        if common::after(messages, "bg") {
            return Step::Text("started");
        }
        if common::after(messages, "fg") {
            return Step::Text(if notice_in(messages) {
                "told inside"
            } else {
                "not told"
            });
        }
        if notice_in(messages) {
            return Step::Text("heard alone");
        }
        if common::run_inputs(messages).contains("GO") {
            return Step::Tool {
                id: "fg",
                name: "shell",
                args: json!({"command": go, "timeout_secs": 60}),
            };
        }
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": job, "background": true}),
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    // The foreground call outlasts the job (it ends once `go` exists);
    // the run's request after it reads the job's end.
    rig.send(Effect::StartTurn("GO".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "told inside");
    rig.daemon.idle(&rig.daemon.agent).await;
    let recorded = llm.recorded();
    let told: Vec<_> = recorded
        .iter()
        .filter(|r| r.messages.iter().any(is_notice))
        .collect();
    assert_eq!(told.len(), 1, "a run of its own followed");
    assert!(common::after(&told[0].messages, "fg"));
    assert_eq!(recorded.len(), 4);
    rig.quit().await;
}

/// `shell_job_cancel` ends the job and every process of it (the shell
/// and the child it started), and its end is told as cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_ends_the_job_and_its_processes() {
    let ws = Workspace::new();
    let root = ws.root.clone();
    let command = long_job(&root);
    let step = Step::Dynamic(Arc::new(move |messages: &[Message]| {
        if common::after(messages, "bg") {
            return Step::Text("started");
        }
        if common::after(messages, "cx") {
            return Step::Text("asked");
        }
        if notice_in(messages) {
            return Step::Text("heard");
        }
        if common::run_inputs(messages).contains("CANCEL") {
            let job = messages
                .iter()
                .find_map(|m| match m {
                    Message::ToolResults { results, .. } => results
                        .iter()
                        .find(|r| r.tool_use_id == "bg")
                        .map(|r| r.text_content()),
                    _ => None,
                })
                .unwrap();
            let job: serde_json::Value = serde_json::from_str(&job).unwrap();
            return Step::Tool {
                id: "cx",
                name: "shell_job_cancel",
                args: json!({"job_id": job["job_id"]}),
            };
        }
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": command, "background": true, "timeout_secs": 600}),
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    let pid = pid_in(&root.join("pid")).await;
    let kid = pid_in(&root.join("kid")).await;
    assert!(alive(&pid) && alive(&kid));
    rig.send(Effect::StartTurn("CANCEL".into()));
    // The job's end starts a run of its own once the cancel's run ends.
    // On a slow host that run starts before this client has closed the
    // cancel's turn: it joins the turn (the outcome is shown inside it,
    // before the turn's end, and the turn ends on "heard"), so the outcome
    // is looked for among the messages seen already too. Slower still,
    // the job ends before the cancel's run asks the model again: the
    // engine puts its notice into that run, no run of its own starts, and
    // the client shows the outcome from the engine's event.
    let text = rig.turn_finished().await.unwrap().text;
    assert!(text == "asked" || text == "heard", "{text}");
    let asked = llm
        .recorded()
        .into_iter()
        .find(|request| common::after(&request.messages, "cx"))
        .expect("the model was asked after the cancel");
    let answer = common::tool_text(&asked.messages, "cx");
    assert!(answer.contains("cancel"), "{answer}");
    let told = rig.saw(|msg| told_of(msg).is_some()).await;
    assert_eq!(told_of(&told).unwrap().status, "cancelled");
    // Cancelled is recorded once the processes are contained.
    assert!(!alive(&pid), "the job's shell {pid} outlived its cancel");
    assert!(!alive(&kid), "the job's child {kid} outlived its cancel");
    rig.quit().await;
}

/// `/new` ends the jobs of the conversation it leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_conversation_ends_the_jobs_of_the_old_one() {
    let ws = Workspace::new();
    let command = long_job(&ws.root);
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": command, "background": true, "timeout_secs": 600}),
        },
        Step::Text("started"),
    ]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    let pid = pid_in(&ws.root.join("pid")).await;
    let kid = pid_in(&ws.root.join("kid")).await;
    assert!(alive(&pid) && alive(&kid));
    rig.send(Effect::NewSession);
    rig.wait_for(|m| matches!(m, Msg::ResetTranscript(blocks) if blocks.is_empty()))
        .await;
    common::until(|| !alive(&pid) && !alive(&kid)).await;
    rig.quit().await;
}

/// An agent that leaves (its user quits) ends its jobs; the daemon and
/// the other agent go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_that_leaves_ends_its_jobs() {
    use rkat_tui::daemon::protocol::AgentChoice;
    let ws = Workspace::new();
    let command = long_job(&ws.root);
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": command, "background": true, "timeout_secs": 600}),
        },
        Step::Text("started"),
    ]);
    let daemon = rig::Running::start(&ws.root, &llm).await;
    let mut a = rig::Client::attach(&ws.root).await;
    a.agent().await;
    let mut b = rig::Client::attach_agent(&ws.root, AgentChoice::New).await;
    b.agent().await;
    b.send(Effect::StartTurn("start it".into()));
    assert_eq!(b.turn_finished().await.unwrap().text, "started");
    let pid = pid_in(&ws.root.join("pid")).await;
    let kid = pid_in(&ws.root.join("kid")).await;
    assert!(alive(&pid) && alive(&kid));
    b.send(Effect::DecideQuit);
    b.wait_for(|m| matches!(m, Msg::Notice { text, .. } if text.contains("retired")))
        .await;
    b.quit().await;
    common::until(|| !alive(&pid) && !alive(&kid)).await;
    assert!(daemon.serving());
    a.quit().await;
    daemon.stop().await;
}

/// No job outlives the daemon: once its stop returns, the job's shell and
/// child are gone (the stop waits for their end to be recorded). After a
/// restart the job reads cancelled; its end is not told to the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_job_outlives_the_daemon() {
    let ws = Workspace::new();
    let command = long_job(&ws.root);
    let step = Step::Dynamic(Arc::new(move |messages: &[Message]| {
        if notice_in(messages) {
            return Step::Text("heard");
        }
        if common::after(messages, "bg") {
            return Step::Text("started");
        }
        if common::after(messages, "jobs") {
            return Step::Text("listed");
        }
        if common::run_inputs(messages).contains("LIST") {
            return Step::Tool {
                id: "jobs",
                name: "shell_jobs",
                args: json!({}),
            };
        }
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": command, "background": true, "timeout_secs": 600}),
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    let pid = pid_in(&ws.root.join("pid")).await;
    let kid = pid_in(&ws.root.join("kid")).await;
    assert!(alive(&pid) && alive(&kid));
    rig.quit().await;
    assert!(!alive(&pid), "the job's shell {pid} outlived the daemon");
    assert!(!alive(&kid), "the job's child {kid} outlived the daemon");

    // The next daemon (as the engine has it, 0.9.21): the end of a job
    // the stop cancelled starts no run of its own and is not in the
    // stored conversation; it is read with the agent's next input.
    let calls = llm.recorded().len();
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    common::until(|| std::time::Instant::now() > deadline).await;
    assert_eq!(llm.recorded().len(), calls);
    assert!(!rig.messages().await.iter().any(is_notice));
    rig.send(Effect::StartTurn("LIST".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "heard");
    let request = &llm.recorded()[calls];
    assert!(common::run_inputs(&request.messages).contains("LIST"));
    let notice = format!(
        "{:?}",
        request.messages.iter().find(|m| is_notice(m)).unwrap()
    );
    assert!(notice.contains("cancelled"), "{notice}");
    rig.quit().await;
}

/// Unconfined (`--no-confinement`, the rig's default) a background job
/// runs as the same command in the foreground does: as the host, so it
/// writes outside the workspace too. The agent's request offers the job
/// controls, and `shell`'s description tells of background jobs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unconfined_background_job_runs_as_the_host() {
    let ws = Workspace::new();
    let outside = ws.sibling("outside");
    std::fs::create_dir_all(&outside).unwrap();
    assert_eq!(outside.parent(), ws.root.parent());
    // The job waits for `go`, which the test writes once the turn that
    // started it is over: a job that ended at once could be told inside
    // that turn on a slow host.
    let command = "while [ ! -e go ]; do sleep 0.05; done; \
                   echo in > inside.txt; echo out > ../outside/outside.txt; echo END";
    let step = Step::Dynamic(Arc::new(move |messages: &[Message]| {
        if notice_in(messages) {
            return Step::Text("heard");
        }
        if common::after(messages, "bg") {
            return Step::Text("started");
        }
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": command, "background": true}),
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 6]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    std::fs::write(ws.root.join("go"), "").unwrap();
    let told = rig.wait_for(|msg| outcome_of(msg).is_some()).await;
    let outcome = outcome_of(&told).unwrap();
    assert!(
        outcome.text.as_deref().unwrap_or_default().contains("END"),
        "{outcome:?}"
    );
    assert!(ws.root.join("inside.txt").exists());
    assert!(outside.join("outside.txt").exists(), "{outcome:?}");
    let first = &llm.recorded()[0];
    for tool in SHELL_JOB_TOOLS {
        assert!(first.tools.iter().any(|t| t == tool), "agent lacks {tool}");
    }
    let shell = first
        .defs
        .iter()
        .find(|def| def.name.as_str() == "shell")
        .unwrap();
    assert!(
        shell.description.contains(BACKGROUND_SENTENCE),
        "{}",
        shell.description
    );
    rig.quit().await;
}

/// Under the sandbox the agent has no background jobs: its request offers
/// no job control, `shell`'s description says nothing of them and its
/// `background` field says to leave it out, and a background call is
/// refused, typed, with what to do instead; nothing runs. The same command
/// runs in the foreground. (Meerkat 0.9.21 would refuse nearly every
/// confined background command, as holding a value of the curated
/// environment, `an_unconfined_background_command_naming_the_scratch_path_is_refused`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confined_agent_has_no_background_jobs() {
    use rkat_tui::approval::engine::BACKGROUND_SANDBOXED;
    use rkat_tui::bootstrap::confinement::HostPaths;
    let ws = Workspace::new();
    if let Some(reason) =
        common::sandbox_unavailable(&ws.root, rkat_tui::cli::ConfinementArg::Workspace).await
    {
        common::sandbox_skipped(&format!("--confinement=workspace is unavailable: {reason}"));
        return;
    }
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": "touch background.ran", "background": true}),
        },
        Step::Tool {
            id: "jobs",
            name: "shell_jobs",
            args: json!({}),
        },
        Step::Tool {
            id: "fg",
            name: "shell",
            args: json!({"command": "touch foreground.ran"}),
        },
        Step::Text("done"),
    ]);
    let setup = Setup {
        host_paths: Some(HostPaths::default()),
        ..Setup::args(&["--confinement=workspace"])
    };
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.send(Effect::StartTurn("run it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "done");
    let recorded = llm.recorded();
    let first = &recorded[0];
    for tool in SHELL_JOB_TOOLS {
        assert!(!first.tools.iter().any(|t| t == tool), "{tool} offered");
    }
    let shell = first
        .defs
        .iter()
        .find(|def| def.name.as_str() == "shell")
        .unwrap();
    assert!(
        !shell.description.contains("background"),
        "{}",
        shell.description
    );
    let field = shell.input_schema["properties"]["background"]["description"]
        .as_str()
        .unwrap();
    assert!(field.starts_with("Leave it out"), "{field}");
    assert!(
        first
            .system()
            .contains("background jobs are not available under the sandbox"),
        "{}",
        first.system()
    );
    let last = &recorded.last().unwrap().messages;
    let refused: serde_json::Value = serde_json::from_str(&common::tool_text(last, "bg")).unwrap();
    assert_eq!(refused["error"], "policy_denied", "{refused}");
    assert_eq!(
        refused["data"]["message"],
        format!("Not available: {BACKGROUND_SANDBOXED}."),
        "{refused}"
    );
    // A job control the request does not offer is not found by the engine
    // (it never reaches the gate, which would refuse it the same way).
    let jobs = common::tool_text(last, "jobs");
    assert!(!jobs.contains("job_id"), "{jobs}");
    assert!(
        common::tool_text(last, "fg").starts_with("exit code 0"),
        "{}",
        common::tool_text(last, "fg")
    );
    assert!(!ws.root.join("background.ran").exists());
    assert!(ws.root.join("foreground.ran").exists());
    rig.quit().await;
}

/// ENGINE GAP (Meerkat 0.9.21, pinned): the engine takes every value of
/// the shell's configured environment (`ShellConfig::env_vars`) for
/// credential material in a background job (`configured_redactions`): a
/// background command holding one is refused, and the values are replaced
/// in the job's output. Unconfined the configured values are only the
/// scratch directory's path (`TMPDIR`, `TMP`, `TEMP`): a background command
/// naming the path is refused, one naming `$TMPDIR` runs, and the path its
/// output prints reads `[REDACTED]`. The same command with the path runs
/// in the foreground. (Under the sandbox the configured values are the
/// curated environment, `false` and `HOME` among them, which is why the
/// sandbox has no background jobs: `a_confined_agent_has_no_background_jobs`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unconfined_background_command_naming_the_scratch_path_is_refused() {
    /// The scratch directory, from the foreground call `dir`'s output.
    fn scratch(messages: &[Message]) -> String {
        let text = common::tool_text(messages, "dir");
        let (_, rest) = text.split_once("DIR<").unwrap_or_else(|| panic!("{text}"));
        rest.split_once('>').unwrap().0.to_string()
    }
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if notice_in(messages) {
            return Step::Text("heard");
        }
        if common::after(messages, "var") {
            return Step::Text("started");
        }
        if common::after(messages, "fg") {
            return Step::Tool {
                id: "var",
                name: "shell",
                args: json!({
                    "command": "echo b > \"$TMPDIR/b.txt\"; \
                                while [ ! -e \"$TMPDIR/go\" ]; do sleep 0.05; done; \
                                echo \"AT<$TMPDIR>\"",
                    "background": true,
                }),
            };
        }
        if common::after(messages, "lit") {
            let dir = scratch(messages);
            return Step::Tool {
                id: "fg",
                name: "shell",
                args: json!({"command": format!("echo f > '{dir}/f.txt'")}),
            };
        }
        if common::after(messages, "dir") {
            let dir = scratch(messages);
            return Step::Tool {
                id: "lit",
                name: "shell",
                args: json!({
                    "command": format!("echo a > '{dir}/a.txt'"),
                    "background": true,
                }),
            };
        }
        Step::Tool {
            id: "dir",
            name: "shell",
            args: json!({"command": "printf 'DIR<%s>' \"$TMPDIR\""}),
        }
    }));
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    // The agent has a scratch directory where the temp directory is one
    // the user lets it write (as on a real host).
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let setup = Setup {
        host_paths: Some(rkat_tui::bootstrap::confinement::HostPaths {
            write: vec![temp],
            ..rkat_tui::bootstrap::confinement::HostPaths::default()
        }),
        ..Setup::default()
    };
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.send(Effect::StartTurn("run it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "started");
    let last = llm.recorded().last().unwrap().messages.clone();
    let dir = std::path::PathBuf::from(scratch(&last));
    // The job ends once the turn is over.
    std::fs::write(dir.join("go"), "").unwrap();
    let told = rig.wait_for(|msg| outcome_of(msg).is_some()).await;
    let outcome = outcome_of(&told).unwrap();
    assert!(
        dir.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(rkat_tui::approval::scratch::SCRATCH_PREFIX),
        "{}",
        dir.display()
    );
    // The literal path: refused, nothing ran.
    let literal = common::tool_text(&last, "lit");
    assert!(
        literal.contains("contains a resolved environment value"),
        "{literal}"
    );
    assert!(!dir.join("a.txt").exists());
    // The same path in the foreground runs.
    let foreground = common::tool_text(&last, "fg");
    assert!(foreground.starts_with("exit code 0"), "{foreground}");
    assert!(dir.join("f.txt").exists());
    // `$TMPDIR`: the job runs; the path it prints is redacted.
    assert_eq!(outcome.status, "completed", "{outcome:?}");
    let output = outcome.text.as_deref().unwrap_or_default();
    assert!(dir.join("b.txt").exists(), "{outcome:?}");
    assert!(output.contains("AT<[REDACTED]>"), "{output}");
    assert!(!output.contains(&dir.display().to_string()), "{output}");
    rig.quit().await;
}

/// Starting a job is judged as the same command in the foreground: in
/// manual mode a command the classifier would review is put to the user
/// (and a denial runs nothing); in plan mode the review judges it with
/// plan mode's rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_job_is_reviewed_as_the_same_command() {
    use rkat_tui::approval::classifier::ClassifierVerdict;
    use rkat_tui::approval::mode::PermissionMode;
    use rkat_tui::ui::EscalationAnswer;
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if common::after(messages, "bg") {
            return Step::Text("refused");
        }
        Step::Tool {
            id: "bg",
            name: "shell",
            args: json!({"command": "touch bg.ran", "background": true}),
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 6]);
    let classifier = rig::ScriptedClassifier::new(vec![Ok(ClassifierVerdict::Block {
        rule: Some("P1".into()),
        reason: "plan mode".into(),
        annotation: None,
        path: None,
        effect: None,
    })]);
    let setup = Setup::default().classifier(classifier.clone());
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.set_mode(PermissionMode::Manual).await;
    rig.send(Effect::StartTurn("start it".into()));
    let (prompt, id) = rig.escalation().await;
    assert_eq!(prompt.tool, "shell");
    assert!(prompt.args_preview.contains("touch bg.ran"), "{prompt:?}");
    rig.send(Effect::RespondEscalation(
        id,
        EscalationAnswer::Deny { comment: None },
    ));
    assert_eq!(rig.turn_finished().await.unwrap().text, "refused");
    assert!(classifier.seen().is_empty());

    rig.set_mode(PermissionMode::Plan).await;
    rig.send(Effect::StartTurn("start it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "refused");
    assert_eq!(classifier.plans(), [true]);
    let (tool, args, _) = &classifier.seen()[0];
    assert_eq!(tool, "shell");
    assert_eq!(args["background"], true, "{args}");
    assert!(!ws.root.join("bg.ran").exists());
    rig.quit().await;
}

/// A helper is not offered the job controls, and its `shell` with
/// `background` is refused, typed, with what to do instead; nothing runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helpers_background_job_is_refused() {
    let ws = Workspace::new();
    const TASK: &str = "build it in the background";
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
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
    let agent = seen
        .iter()
        .find(|r| !common::is_helper(&r.messages, TASK))
        .unwrap();
    let helper: Vec<_> = seen
        .iter()
        .filter(|r| common::is_helper(&r.messages, TASK))
        .collect();
    for tool in SHELL_JOB_TOOLS {
        assert!(agent.tools.iter().any(|t| t == tool), "agent lacks {tool}");
        assert!(!helper[0].tools.iter().any(|t| t == tool), "{tool} offered");
    }
    let refused: serde_json::Value =
        serde_json::from_str(&common::tool_text(&helper[1].messages, "bg")).unwrap();
    assert_eq!(refused["error"], "policy_denied", "{refused}");
    assert_eq!(
        refused["data"]["message"],
        format!("Not available: {BACKGROUND_HELPER}."),
        "{refused}"
    );
    assert!(!ws.root.join("background.ran").exists());
    rig.quit().await;
}
