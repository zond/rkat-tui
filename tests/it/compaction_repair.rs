//! A compaction the engine's runtime refused for want of a runtime
//! placement (`RuntimeBindingAbsent`), repaired by the daemon
//! (`daemon::placement`): the agent is seated again on its conversation
//! once it is idle, without a word to the user; a refusal after that, or
//! a failed repair, is told once.
//!
//! The rig cannot make the runtime refuse (the state was never
//! reproduced, and the engine lets no host supply a member's compaction
//! coordinator): the refusal is handed to the daemon where its agent's
//! event watcher hears the engine's `CompactionFailed`
//! (`Local::refuse_compaction_for_test`). Everything after that, the
//! reseat, the client's stream, the next compaction, is the real engine's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace};
use meerkat_core::AgentEvent;
use meerkat_core::Message;
use meerkat_core::event::CompactionPreservedHistoryFit as Fit;
use meerkat_core::memory::CompactionHandoffRefusal as Refusal;
use rig::{Attached, Running, Setup};
use rkat_tui::daemon::placement::Stage;
use rkat_tui::ui::{App, Block, Effect, Msg, NoticeLevel, StatusInfo};

const TURNS: usize = 6;

/// A daemon whose compactions run only on `/compact`, a client, and
/// [`TURNS`] short turns of history; then `rest` of the script.
async fn with_history(
    ws: &Workspace,
    rest: Vec<Step>,
) -> (Attached, Arc<ScriptedLlmClient>, String) {
    let mut script = vec![Step::Text("ok"); TURNS];
    script.extend(rest);
    let llm = ScriptedLlmClient::new(script);
    let mut rig =
        Attached::start_with(&ws.root, &llm, Setup::args(&["--set", "auto.compact=warn"])).await;
    let agent = rig.agent().await;
    for i in 0..TURNS {
        rig.send(Effect::StartTurn(format!("turn {i}")));
        rig.turn_finished().await.expect("turn succeeds");
    }
    rig.daemon.idle(&agent).await;
    (rig, llm, agent)
}

fn refuse(rig: &Attached, agent: &str, refusal: Refusal) {
    assert!(
        rig.daemon
            .local()
            .refuse_compaction_for_test(agent, refusal, Fit::Unclassified)
    );
}

fn stage(rig: &Attached, agent: &str) -> Option<Stage> {
    rig.daemon.local().placement_for_test(agent)
}

fn seat(rig: &Attached, agent: &str) -> u64 {
    rig.daemon.local().core().conversations.seat_of(agent)
}

/// What a TUI shows of everything the client said: the notices its
/// transcript holds, the messages applied in order to a fresh app.
fn shown(seen: &[Msg]) -> Vec<(NoticeLevel, String)> {
    let mut app = App::new(StatusInfo::default());
    for msg in seen {
        app.update(msg.clone());
    }
    app.transcript
        .blocks()
        .iter()
        .filter_map(|b| match b {
            Block::Notice { level, text } => Some((*level, text.clone())),
            _ => None,
        })
        .collect()
}

fn not_saved(seen: &[Msg]) -> usize {
    shown(seen)
        .iter()
        .filter(|(_, text)| text.starts_with("✗ compaction not saved"))
        .count()
}

/// The first refusal: the daemon seats the agent again (once idle) and
/// the client opens its stream again, with no line about either; the
/// conversation, its history and the agent's name are kept. Wait for the
/// repair's end and its client's reopen.
async fn repaired(rig: &mut Attached, agent: &str) {
    let session = rig.current_session().await;
    let before = seat(rig, agent);
    let from = rig.seen.len();
    refuse(rig, agent, Refusal::RuntimeBindingAbsent);
    common::until(|| stage(rig, agent) == Some(Stage::Repaired)).await;
    // Seated again: a new incarnation, on the same conversation.
    assert_eq!(seat(rig, agent), before + 1);
    assert_eq!(rig.current_session().await, session);
    assert_eq!(rig.agent().await, agent);
    // The client opened the agent's stream again and showed the
    // conversation anew.
    rig.drain();
    if !rig.seen[from..]
        .iter()
        .any(|m| matches!(m, Msg::ResetTranscript(_)))
    {
        rig.wait_for(|m| matches!(m, Msg::ResetTranscript(_))).await;
    }
    let notices = shown(&rig.seen[from..]);
    assert!(notices.is_empty(), "{notices:#?}");
}

/// The first refusal shows nothing and the idle agent is seated again;
/// the next turn streams to the client and its request carries the whole
/// history; and a `/compact` after the repair compacts and completes.
/// Another refusal cause is not the daemon's: nothing is repaired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_refusal_is_repaired_silently_and_compaction_works_after_it() {
    let ws = Workspace::new();
    let (mut rig, llm, agent) = with_history(
        &ws,
        vec![
            Step::Text("after the repair"),
            Step::Text("SUMMARY of the earlier turns"),
            Step::Text("compacted"),
            Step::Text("later"),
        ],
    )
    .await;
    refuse(&rig, &agent, Refusal::RuntimeEpochRetired);
    assert_eq!(stage(&rig, &agent), None, "another cause is not repaired");
    repaired(&mut rig, &agent).await;
    rig.send(Effect::StartTurn("go on".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "after the repair");
    let last = llm.recorded().last().unwrap().user();
    assert!(last.contains("turn 0") && last.contains("go on"), "{last}");
    // A compaction after the repair: the summary call, then completed at
    // the next run, never refused.
    rig.send(Effect::CompactNow);
    let msg = rig
        .wait_for(|msg| matches!(msg, Msg::CompactRequested(_)))
        .await;
    assert!(matches!(msg, Msg::CompactRequested(Ok(()))), "{msg:?}");
    rig.wait_for(|msg| matches!(msg, Msg::CompactionRun(false)))
        .await;
    rig.send(Effect::StartTurn("one more".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "later");
    common::within(rig.saw(|msg| {
        matches!(msg, Msg::Agent(env) if matches!(env.payload, AgentEvent::CompactionCompleted { .. }))
    }))
    .await;
    assert!(
        !rig.events()
            .iter()
            .any(|e| matches!(e, AgentEvent::CompactionFailed { .. })),
        "{:#?}",
        rig.events()
    );
    let last = llm.recorded().last().unwrap().user();
    assert!(
        last.contains("SUMMARY of the earlier turns") && !last.contains("turn 0"),
        "{last}"
    );
    assert_eq!(not_saved(&rig.seen), 0);
    rig.quit().await;
}

/// A refusal after the repair is not repaired again: the daemon tells the
/// clients each time, and the client shows the plain line once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_after_the_repair_is_told_once() {
    let ws = Workspace::new();
    let (mut rig, _llm, agent) = with_history(&ws, Vec::new()).await;
    repaired(&mut rig, &agent).await;
    let seated = seat(&rig, &agent);
    for _ in 0..2 {
        let from = rig.seen.len();
        refuse(&rig, &agent, Refusal::RuntimeBindingAbsent);
        rig.drain();
        if !rig.seen[from..]
            .iter()
            .any(|m| matches!(m, Msg::CompactionNotSaved { .. }))
        {
            rig.wait_for(|m| matches!(m, Msg::CompactionNotSaved { over_window: false }))
                .await;
        }
    }
    assert_eq!(not_saved(&rig.seen), 1, "{:#?}", shown(&rig.seen));
    assert_eq!(seat(&rig, &agent), seated, "not seated again");
    assert_eq!(stage(&rig, &agent), Some(Stage::Repaired));
    rig.quit().await;
}

/// A repair that fails is told at once (the plain line, with what to do),
/// and a refusal after it is not repaired: told, still once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_repair_is_told_once() {
    let ws = Workspace::new();
    let (mut rig, _llm, agent) = with_history(&ws, Vec::new()).await;
    let seated = seat(&rig, &agent);
    rig.daemon.local().fail_repairs_for_test(1);
    refuse(&rig, &agent, Refusal::RuntimeBindingAbsent);
    rig.wait_for(|m| matches!(m, Msg::CompactionNotSaved { over_window: false }))
        .await;
    assert_eq!(stage(&rig, &agent), Some(Stage::Failed));
    refuse(&rig, &agent, Refusal::RuntimeBindingAbsent);
    rig.wait_for(|m| matches!(m, Msg::CompactionNotSaved { .. }))
        .await;
    let notices = shown(&rig.seen);
    assert_eq!(not_saved(&rig.seen), 1, "{notices:#?}");
    assert!(
        notices
            .iter()
            .any(|(_, text)| text.contains("/daemon stop then /daemon start")),
        "{notices:#?}"
    );
    assert_eq!(seat(&rig, &agent), seated);
    rig.quit().await;
}

/// A refusal during a run (the engine compacts inside one) waits for the
/// run's end: the run answers as it would have, and only then is the
/// agent seated again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_during_a_run_waits_for_its_end() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let (mut rig, llm, agent) = with_history(
        &ws,
        vec![Step::Gated(
            Arc::clone(&gate),
            Box::new(Step::Text("held answer")),
        )],
    )
    .await;
    let seated = seat(&rig, &agent);
    rig.send(Effect::StartTurn("a long one".into()));
    common::until(|| llm.requests().len() == TURNS + 1).await;
    refuse(&rig, &agent, Refusal::RuntimeBindingAbsent);
    assert_eq!(stage(&rig, &agent), Some(Stage::Owed));
    assert_eq!(seat(&rig, &agent), seated, "not during the run");
    gate.notify_one();
    assert_eq!(rig.turn_finished().await.unwrap().text, "held answer");
    common::until(|| stage(&rig, &agent) == Some(Stage::Repaired)).await;
    assert_eq!(seat(&rig, &agent), seated + 1);
    assert_eq!(not_saved(&rig.seen), 0);
    rig.quit().await;
}

/// The agent's helper is never stopped for the repair: while one is
/// seated for its conversation the repair waits, the helper finishes and
/// its caller is told its answer, and the repair is made at the agent's
/// first idleness with none seated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_repair_waits_for_the_agent_s_helpers() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let step = {
        let gate = Arc::clone(&gate);
        Step::Dynamic(Arc::new(move |messages: &[Message]| {
            let user = common::user_texts(messages).concat();
            if user.contains("HELPER-TASK") {
                return Step::Gated(Arc::clone(&gate), Box::new(Step::Text("HELPER-ANSWER")));
            }
            if matches!(messages.last(), Some(Message::ToolResults { .. })) {
                return Step::Text("PARENT-DONE");
            }
            if user.contains("go") && !user.contains("again") && !user.contains("finished") {
                return Step::Tool {
                    id: "a1",
                    name: "assign",
                    args: serde_json::json!({"name": "scout", "task": "HELPER-TASK: report back"}),
                };
            }
            Step::Text("NOTED")
        }))
    };
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let daemon = Running::start(&ws.root, &llm).await;
    let agent = daemon.agent.clone();
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "go").await;
    common::until_async(async || {
        common::members(&connection, "tui")
            .await
            .contains(&"scout".to_string())
    })
    .await;
    daemon.idle(&agent).await;
    let local = daemon.local();
    let seated = local.core().conversations.seat_of(&agent);
    assert!(local.refuse_compaction_for_test(
        &agent,
        Refusal::RuntimeBindingAbsent,
        Fit::Unclassified
    ));
    common::until(|| local.placement_for_test(&agent) == Some(Stage::Postponed)).await;
    assert_eq!(local.core().conversations.seat_of(&agent), seated);
    gate.notify_one();
    // The helper answered and its caller was told: it was not stopped.
    common::until(|| {
        llm.recorded().iter().any(|r| {
            !r.user().contains("HELPER-TASK")
                && format!("{:?}", r.messages).contains("HELPER-ANSWER")
        })
    })
    .await;
    common::until_async(async || {
        !common::members(&connection, "tui")
            .await
            .contains(&"scout".to_string())
    })
    .await;
    daemon.idle(&agent).await;
    // The agent's next run ends with no helper seated: repaired then.
    daemon.prompt(&connection, "again").await;
    common::until(|| local.placement_for_test(&agent) == Some(Stage::Repaired)).await;
    assert_eq!(local.core().conversations.seat_of(&agent), seated + 1);
    drop(connection);
    daemon.stop().await;
}
