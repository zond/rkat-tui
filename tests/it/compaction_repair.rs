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

/// Whether `session`'s committed history holds an assistant answer with
/// `text`.
async fn answered(daemon: &Running, session: &meerkat_core::SessionId, text: &str) -> bool {
    daemon
        .transcript(session)
        .await
        .iter()
        .any(|m| matches!(m, Message::BlockAssistant(_)) && format!("{m:?}").contains(text))
}

/// Whether `session`'s committed history holds an assistant answer after
/// the user's message `text`.
async fn answered_after(daemon: &Running, session: &meerkat_core::SessionId, text: &str) -> bool {
    let messages = daemon.transcript(session).await;
    messages
        .iter()
        .position(|m| matches!(m, Message::User(_)) && format!("{m:?}").contains(text))
        .is_some_and(|at| {
            messages[at..]
                .iter()
                .any(|m| matches!(m, Message::BlockAssistant(_)))
        })
}

/// A message the user sends while the daemon seats the agent again (held
/// after its decision that the agent is idle, before the engine retires
/// the member) is not lost: it waits for the seat and runs on the seated
/// agent, in the same conversation. Before the fix the engine's retire
/// cancelled it: no run, no error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_sent_during_the_repair_runs_after_the_seat() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let step = {
        let gate = Arc::clone(&gate);
        Step::Dynamic(Arc::new(move |messages: &[Message]| {
            if common::user_texts(messages).concat().contains("MID-SEAT") {
                return Step::Gated(Arc::clone(&gate), Box::new(Step::Text("AFTER-SEAT")));
            }
            Step::Text("ok")
        }))
    };
    let llm = ScriptedLlmClient::new(vec![step; 6]);
    let daemon = Running::start(&ws.root, &llm).await;
    let agent = daemon.agent.clone();
    let connection = Arc::new(daemon.connect_bound().await);
    daemon.prompt(&connection, "first").await;
    daemon.idle(&agent).await;
    let session = daemon.current_session().await;
    let local = daemon.local();
    let seated = local.core().conversations.seat_of(&agent);
    let hold = local.core().conversations.hold_next_reseat();
    assert!(local.refuse_compaction_for_test(
        &agent,
        Refusal::RuntimeBindingAbsent,
        Fit::Unclassified
    ));
    common::within(hold.reached()).await;
    let send = {
        let connection = Arc::clone(&connection);
        let member = serde_json::json!({
            "mob_id": "tui",
            "agent_identity": agent,
            "content": "MID-SEAT",
        });
        tokio::spawn(async move { connection.call("mob/member_send", member).await })
    };
    // It waits at the agent's gate, unanswered, while the reseat holds it
    // (before the fix it was answered: admitted, then cancelled).
    let gate_of = || local.core().conversations.gate().waiting(&agent);
    common::until(|| gate_of() == 1 || send.is_finished()).await;
    assert!(!send.is_finished(), "answered during the reseat");
    hold.release();
    common::until(|| local.placement_for_test(&agent) == Some(Stage::Repaired)).await;
    assert_eq!(local.core().conversations.seat_of(&agent), seated + 1);
    gate.notify_one();
    send.await.unwrap().expect("the send is admitted");
    common::until_async(async || answered(&daemon, &session, "AFTER-SEAT").await).await;
    assert_eq!(daemon.current_session().await, session);
    drop(connection);
    daemon.stop().await;
}

/// What the engine does with an input it admits itself, past the daemon's
/// gate: another agent's message to the agent arriving after the reseat's
/// decision and before its retire starts a run on the member being
/// retired; the retire cancels that run, and the engine runs the message
/// again on the seated member (Meerkat 0.9.21). Its sender was told it was
/// accepted, and it is answered once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_s_message_during_the_reseat_runs_on_the_seated_agent() {
    use rkat_tui::daemon::protocol::AgentChoice;
    let ws = Workspace::new();
    let a_gate = Arc::new(tokio::sync::Notify::new());
    let a_name = Arc::new(parking_lot::Mutex::new(String::new()));
    let step = {
        let (a_gate, a_name) = (Arc::clone(&a_gate), Arc::clone(&a_name));
        Step::Dynamic(Arc::new(move |messages: &[Message]| {
            let all = format!("{messages:?}");
            let user = common::user_texts(messages).concat();
            if user.contains("TELL-A") {
                if common::answers(messages, Some("pm")) {
                    return Step::Text("told a");
                }
                if common::answers(messages, Some("p1")) {
                    let peer = crate::assign::peer_id(messages, &a_name.lock())
                        .unwrap_or_else(|| "none".into());
                    return Step::Tool {
                        id: "pm",
                        name: "send_message",
                        args: serde_json::json!({"peer_id": peer, "body": "PEER-NOTE", "handling_mode": "queue"}),
                    };
                }
                return Step::Tool {
                    id: "p1",
                    name: "contacts",
                    args: serde_json::json!({}),
                };
            }
            if all.contains("PEER-NOTE") {
                return Step::Gated(Arc::clone(&a_gate), Box::new(Step::Text("A-GOT-PEER")));
            }
            Step::Text("ok")
        }))
    };
    let llm = ScriptedLlmClient::new(vec![step; 16]);
    let classifier = rig::ScriptedClassifier::allowing(Vec::new());
    let setup = Setup::default().classifier(Arc::clone(&classifier) as _);
    let daemon =
        Running::start_with(&setup.command_line(&ws.root), setup.options(&ws.root, &llm)).await;
    let a = daemon.agent.clone();
    *a_name.lock() = a.clone();
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "first").await;
    daemon.idle(&a).await;
    let session = daemon.current_session().await;
    let mut b = rig::Client::attach_agent(&ws.root, AgentChoice::New).await;
    let local = daemon.local();
    let hold = local.core().conversations.hold_next_reseat();
    assert!(local.refuse_compaction_for_test(&a, Refusal::RuntimeBindingAbsent, Fit::Unclassified));
    common::within(hold.reached()).await;
    b.send(Effect::StartTurn("TELL-A".into()));
    assert_eq!(b.turn_finished().await.unwrap().text, "told a");
    // The engine accepted the message for its sender.
    let (sent, error) = llm
        .recorded()
        .iter()
        .find_map(|r| {
            r.messages.iter().find_map(|m| match m {
                Message::ToolResults { results, .. } => results
                    .iter()
                    .find(|r| r.tool_use_id == "pm")
                    .map(|r| (r.text_content(), r.is_error)),
                _ => None,
            })
        })
        .unwrap();
    assert!(!error && sent.contains("\"accepted\""), "{sent}");
    // A's run of it is under way (held at the model) when the reseat
    // goes on: the retire cancels it.
    let a_requests = || {
        llm.recorded()
            .iter()
            .filter(|r| {
                !r.user().contains("TELL-A") && format!("{:?}", r.messages).contains("PEER-NOTE")
            })
            .count()
    };
    common::until(|| a_requests() == 1).await;
    hold.release();
    common::until(|| local.placement_for_test(&a) == Some(Stage::Repaired)).await;
    a_gate.notify_one();
    // The engine runs it again on the seated agent: answered once, the
    // note once in A's history.
    common::until_async(async || answered(&daemon, &session, "A-GOT-PEER").await).await;
    let history = format!("{:?}", daemon.transcript(&session).await);
    assert_eq!(history.matches("PEER-NOTE").count(), 1, "{history}");
    assert_eq!(history.matches("A-GOT-PEER").count(), 1, "{history}");
    assert!(
        a_requests() >= 2,
        "the cancelled request, then one after the seat"
    );
    b.quit().await;
    drop(connection);
    daemon.stop().await;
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
    // Repaired at the agent's first idleness with no helper seated: the
    // one after its helper's ending if the helper was gone by then, else
    // the one after this prompt's run. Either way the prompt runs (before
    // or after the seat, never lost to it) on the same conversation.
    let session = daemon.current_session().await;
    connection
        .call(
            "mob/member_send",
            serde_json::json!({"mob_id": "tui", "agent_identity": agent, "content": "again"}),
        )
        .await
        .unwrap();
    common::until(|| local.placement_for_test(&agent) == Some(Stage::Repaired)).await;
    assert_eq!(local.core().conversations.seat_of(&agent), seated + 1);
    common::until_async(async || answered_after(&daemon, &session, "again").await).await;
    drop(connection);
    daemon.stop().await;
}
