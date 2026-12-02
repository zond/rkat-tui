//! A storage failure on the rig: the agent left as a failed durable commit
//! leaves it (the engine's own test hook; the rig cannot fill a disk), so
//! the engine refuses its next send with `MemberReloadRequired`. The
//! daemon reloads it; no daemon restart.
//!
//! Each case starts from a fresh agent with no run behind it: the hook
//! applied while a run's terminal is still being written fails that write
//! too, and the engine's reload then refuses the ambiguous terminal (a
//! state the hook makes, `docs/evidence.md`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace, user_texts};
use rig::Attached;
use rkat_tui::daemon::storage::RELOADED_LINE;
use rkat_tui::ui::{Effect, Msg, TurnFailure};

/// The engine's own words, never shown.
const RAW: &[&str] = &[
    "requires a runtime reload",
    "-32029",
    "durability",
    "mob/member_send failed",
];

fn texts(seen: &[Msg]) -> Vec<String> {
    seen.iter()
        .filter_map(|msg| match msg {
            Msg::Notice { text, .. } => Some(text.clone()),
            Msg::TurnFinished(Err(TurnFailure::Failed(text))) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn no_engine_words(seen: &[Msg]) {
    for text in texts(seen) {
        for raw in RAW {
            assert!(!text.contains(raw), "{raw}: {text}");
        }
    }
}

/// A fresh agent the engine needs reloaded, and its rig.
async fn degraded(ws: &Workspace, llm: &Arc<ScriptedLlmClient>) -> (Attached, String) {
    let mut rig = Attached::start(&ws.root, llm).await;
    let agent = rig.agent().await;
    assert!(rig.daemon.local().degrade_for_test(&agent).await);
    (rig, agent)
}

/// The user's message to an agent the engine needs reloaded: the daemon
/// reloads it, the client opens the agent's stream again and sends the
/// message once more, so the model is called for it (positive proof: its
/// request carries the message) and the turn answers; the user sees one
/// plain line saying the agent was reloaded and that the step in flight
/// was not saved. The next message needs nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_next_message_reloads_the_agent_and_is_answered() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Text("answer after the reload"),
        Step::Text("the next answer"),
    ]);
    let (mut rig, agent) = degraded(&ws, &llm).await;
    rig.send(Effect::StartTurn("one after the failure".into()));
    assert_eq!(
        rig.turn_finished().await.unwrap().text,
        "answer after the reload"
    );
    assert_eq!(llm.requests().len(), 1);
    assert!(
        user_texts(&llm.requests()[0]).contains(&"one after the failure".to_string()),
        "{:?}",
        user_texts(&llm.requests()[0])
    );
    let shown = texts(&rig.seen);
    assert_eq!(
        shown.iter().filter(|t| *t == RELOADED_LINE).count(),
        1,
        "{shown:#?}"
    );
    rig.daemon.idle(&agent).await;
    rig.send(Effect::StartTurn("two".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "the next answer");
    no_engine_words(&rig.seen);
    rig.quit().await;
}

/// A reload that fails (the disk still full) is said plainly: free space
/// on the realm's filesystem, then send again; the model is not called.
/// The next message, with the reload working, goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_reload_is_said_plainly_and_the_next_message_retries() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("answer once the disk has room")]);
    let (mut rig, _agent) = degraded(&ws, &llm).await;
    rig.daemon.local().fail_reloads_for_test(1);
    rig.send(Effect::StartTurn("one while full".into()));
    let Err(TurnFailure::Failed(why)) = rig.turn_finished().await else {
        panic!("the turn fails");
    };
    let realm = rig.daemon.local().core().realm.display().to_string();
    assert!(
        why.contains("could not be reloaded") && why.contains("free space") && why.contains(&realm),
        "{why}"
    );
    assert!(llm.requests().is_empty(), "the model is not called");
    rig.send(Effect::StartTurn("two with room".into()));
    assert_eq!(
        rig.turn_finished().await.unwrap().text,
        "answer once the disk has room"
    );
    assert_eq!(llm.requests().len(), 1);
    no_engine_words(&rig.seen);
    rig.quit().await;
}

/// A note of the daemon's own to an agent the engine needs reloaded: the
/// daemon reloads it and sends the note again, and the agent's run reads
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_note_reloads_the_agent_and_reaches_it() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("read the note")]);
    let (rig, agent) = degraded(&ws, &llm).await;
    rig.daemon
        .local()
        .steer_for_test(&agent, "a note from the daemon")
        .await
        .unwrap();
    common::until(|| llm.requests().len() == 1).await;
    assert!(user_texts(&llm.requests()[0]).contains(&"a note from the daemon".to_string()));
    no_engine_words(&rig.seen);
    rig.quit().await;
}

/// The client whose send the engine refused hears of the reload in that
/// send's answer and gets no `rkat/reloaded` note beside it (the two
/// travel apart, so a client given both could open the agent's stream
/// twice and say the reloaded line twice); the agent's other client gets
/// the note. The sender's silence is read after a later call of its own
/// was answered: a note to it would have been written before the note the
/// other client already holds, so ahead of that answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sender_hears_of_the_reload_in_its_answer_and_others_in_a_note() {
    use rkat_tui::daemon::protocol;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = rig::Running::start(&ws.root, &llm).await;
    let (sender, mut sender_notes) = daemon.connect_bound_with_notes().await;
    let (_other, mut other_notes) = daemon.connect_bound_with_notes().await;
    assert!(daemon.local().degrade_for_test(sender.agent()).await);
    let refused = sender
        .call(
            "mob/member_send",
            serde_json::json!({
                "mob_id": "tui",
                "agent_identity": sender.agent(),
                "content": "one after the failure",
            }),
        )
        .await;
    let Err(rkat_tui::client::ClientError::Rpc { code, message, .. }) = refused else {
        panic!("the send is turned back: {refused:?}");
    };
    assert_eq!(code, protocol::AGENT_RELOADED);
    assert_eq!(message, RELOADED_LINE);
    common::within(async {
        loop {
            let note = other_notes
                .recv()
                .await
                .expect("the other client's connection open");
            if note.method == protocol::RELOADED {
                return;
            }
        }
    })
    .await;
    sender
        .call("rkat/status", serde_json::json!({}))
        .await
        .unwrap();
    while let Ok(note) = sender_notes.try_recv() {
        assert_ne!(note.method, protocol::RELOADED, "{:?}", note.params);
    }
    daemon.stop().await;
}

/// A write of the helpers' bindings that fails (a full
/// disk, injected) is told to the agent's client once, in plain words
/// naming the file and what a restart would get wrong, and the audit log
/// records it; the retry that saves it is told too. The change itself is
/// kept and written (`mobs::bindings` unit tests).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bindings_write_on_a_full_disk_is_told_and_its_recovery_too() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.agent().await;
    let registry = rig.daemon.registry();
    let bindings = registry.bindings();
    bindings.fail_writes(1);
    assert!(
        bindings
            .remove_mob(&meerkat_mob::MobId::from("gone"))
            .is_err()
    );
    let told = |text: &'static str| move |msg: &Msg| matches!(msg, Msg::Notice { text: t, .. } if t.contains(text));
    let failed = rig.wait_for(told("could not be saved")).await;
    let Msg::Notice { text, .. } = failed else {
        unreachable!()
    };
    assert!(
        text.contains("the helpers' bookkeeping could not be saved to")
            && text.contains(rkat_tui::mobs::bindings::BINDINGS_FILE)
            && text.contains("No space left on device")
            && text.contains("a finished helper may be seated again")
            && text.contains("free space on that filesystem"),
        "{text}"
    );
    bindings.flush().unwrap();
    rig.wait_for(told("the helpers' bookkeeping is saved again"))
        .await;
    let audit = std::fs::read_to_string(common::realm_of(&ws.root).join("audit.jsonl")).unwrap();
    assert!(
        audit.contains("storage_write_failed") && audit.contains("storage_write_saved"),
        "{audit}"
    );
    rig.quit().await;
}
