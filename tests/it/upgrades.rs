//! A conversation an earlier build began, seated by this one: the agent's
//! and a restored helper's instructions are brought up to this build's
//! once (the earlier build's sentences replaced, not kept beside the new
//! ones), a compaction keeps them, and a later start finds them current
//! and sends nothing. The earlier build is a daemon started
//! `with_stale_instructions` (each of this build's sections with a
//! sentence of its own under the same heading).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::path::Path;
use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace, args_for, args_with};
use meerkat_core::Message;
use rig::Running;
use rkat_tui::daemon::instructions::{UPGRADED_NOTICE, helper_sections};
use serde_json::json;

/// This build's own sections of agent `name` on the rig's daemon
/// (unconfined: the agents have background shell jobs).
fn agent_sections(name: &str, memory: bool) -> Vec<String> {
    rkat_tui::daemon::instructions::agent_sections(
        name,
        memory,
        rkat_tui::approval::policy::BackgroundJobs::Offered,
    )
}

/// The earlier build's sentence in each of its sections.
const OLD: &str = "OLD-BUILD-LINE";

/// The audit log's lines of a replacement.
fn updates(root: &Path) -> Vec<serde_json::Value> {
    let path = common::realm_of(root).join(rkat_tui::daemon::audit::AUDIT_FILE);
    std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["event"] == "instructions_updated")
        .collect()
}

/// `system` holds each of `sections` exactly once and none of the
/// earlier build's sentences.
fn current_once(system: &str, sections: &[String]) {
    for section in sections {
        assert_eq!(
            system.matches(section.trim_end()).count(),
            1,
            "{}\n---\n{system}",
            section.lines().next().unwrap_or_default()
        );
    }
    assert!(!system.contains(OLD), "{system}");
}

/// What `rkat/missed` gives the agent's next client.
async fn missed(connection: &rkat_tui::client::transport::Connection) -> Vec<serde_json::Value> {
    let answer = connection.call("rkat/missed", json!({})).await.unwrap();
    answer["notices"].as_array().cloned().unwrap_or_default()
}

fn told_upgrade(notices: &[serde_json::Value]) -> usize {
    notices
        .iter()
        .filter(|notice| notice["text"] == UPGRADED_NOTICE && notice["warn"] != true)
        .count()
}

/// The agent restored on a conversation an earlier build began: its next
/// model request carries this build's sections once and none of the old
/// sentences, the replacement is audited once and its next client told
/// once; a second restart finds them current and sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_s_older_instructions_are_replaced_once() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("one")]);
    let daemon = Running::start_with(
        &args_for(&ws.root),
        Running::options(&ws.root, &llm).with_stale_instructions(),
    )
    .await;
    let agent = daemon.agent.clone();
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "first").await;
    assert!(
        llm.recorded()[0].system().contains(OLD),
        "the earlier build's"
    );
    drop(connection);
    daemon.stop().await;
    assert!(updates(&ws.root).is_empty());

    // This build, on the same conversation.
    let llm = ScriptedLlmClient::new(vec![Step::Text("two")]);
    let daemon = Running::start(&ws.root, &llm).await;
    assert!(!daemon.created);
    assert_eq!(daemon.agent, agent);
    let lines = updates(&ws.root);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["agent"], agent.as_str());
    // Brought up as stored: the agent was not woken for it.
    let mob = meerkat_mob::MobId::from(rkat_tui::daemon::MOB_ID);
    let handle = daemon.state().handle_for(&mob).await.unwrap();
    assert!(handle.member_unmaterialized(&meerkat_mob::AgentIdentity::from(agent.as_str())));
    let connection = daemon.connect_bound().await;
    assert_eq!(told_upgrade(&missed(&connection).await), 1);
    assert_eq!(told_upgrade(&missed(&connection).await), 0, "told once");
    daemon.prompt(&connection, "second").await;
    let request = &llm.recorded()[0];
    current_once(&request.system(), &agent_sections(&agent, true));
    // The rest of the prompt stayed: the base prompt and the earlier
    // turn are there.
    assert!(request.system().contains("# Core Behavior"));
    assert!(request.user().contains("first"), "{}", request.user());
    drop(connection);
    daemon.stop().await;

    // A second restart: current, nothing sent, nobody told.
    let llm = ScriptedLlmClient::new(vec![Step::Text("three")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let connection = daemon.connect_bound().await;
    assert_eq!(told_upgrade(&missed(&connection).await), 0);
    assert_eq!(updates(&ws.root).len(), 1);
    daemon.prompt(&connection, "third").await;
    current_once(&llm.recorded()[0].system(), &agent_sections(&agent, true));
    drop(connection);
    daemon.stop().await;
}

/// A start with an idle stored agent leaves it dormant (nothing of ours
/// wakes it) and reads none of its conversation: the classifier's
/// transcript is the one the daemon stored, the instructions' check reads
/// the realm's record (written at the agent's fresh seat), and its session
/// is the one the mob's binding names (the session its status names too).
/// A realm as 0.1.19 left it (a words file of version 1, no record) is
/// read once, for the classifier's seed, whose messages answer the
/// instructions' check too; the transcript and the record are stored
/// then, and the next start reads nothing. Counted through the daemon's
/// own reads, not timed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_stored_agent_is_read_at_start_only_without_its_stored_transcript() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("one")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let agent = daemon.agent.clone();
    let session = daemon.session.clone();
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "first").await;
    drop(connection);
    daemon.stop().await;
    let realm = common::realm_of(&ws.root);
    let record = realm.join(rkat_tui::daemon::instructions::RECORD_FILE);
    let recorded = std::fs::read_to_string(&record).unwrap();
    assert!(
        recorded.contains(&session.to_string()),
        "a fresh seat is recorded: {recorded}"
    );
    let words = realm
        .join(rkat_tui::daemon::conversations::WORDS_DIR)
        .join(format!("{session}.json"));
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&words).unwrap()).unwrap();
    assert_eq!(
        stored["version"],
        rkat_tui::daemon::conversations::TRANSCRIPT_VERSION
    );

    let mob = meerkat_mob::MobId::from(rkat_tui::daemon::MOB_ID);
    let identity = meerkat_mob::AgentIdentity::from(agent.as_str());
    // (start, whole-session reads of the seed): a start on what this
    // build stored, then on the realm as 0.1.19 left it, then on what
    // that start stored.
    for (start, reads) in [
        ("restart on this build's files", 0),
        ("restart on 0.1.19's files", 1),
        ("restart after the rebuild", 0),
    ] {
        if reads == 1 {
            std::fs::write(&words, r#"{"version":1,"words":["first"]}"#).unwrap();
            std::fs::remove_file(&record).unwrap();
        }
        let llm = ScriptedLlmClient::new(vec![]);
        let daemon = Running::start(&ws.root, &llm).await;
        assert!(!daemon.created, "{start}");
        assert_eq!(daemon.agent, agent, "{start}");
        assert_eq!(daemon.session, session, "{start}");
        let handle = daemon.state().handle_for(&mob).await.unwrap();
        assert!(handle.member_unmaterialized(&identity), "{start}: woken");
        let core = Arc::clone(daemon.local().core());
        assert_eq!(core.conversations.session_reads(), reads, "{start}");
        assert_eq!(core.revisions.reads(), 0, "{start}");
        let transcript = daemon.engine().transcript(&session).unwrap();
        assert_eq!(transcript, "[user] first\n", "{start}");
        let status = daemon
            .state()
            .mob_member_status(&mob, &identity)
            .await
            .unwrap();
        assert_eq!(status.current_session_id, Some(session.clone()), "{start}");
        let recorded = std::fs::read_to_string(&record).unwrap();
        assert!(
            recorded.contains(&session.to_string()),
            "{start}: {recorded}"
        );
        assert!(updates(&ws.root).is_empty(), "{start}");
        daemon.stop().await;
    }
    // What the record said is so: the conversation's prompt holds this
    // build's sections.
    let stored = rig::stored_session(&ws.root, &session).await;
    assert!(!rkat_tui::daemon::instructions::Instructions::needed(
        stored.messages(),
        &agent_sections(&agent, true)
    ));
}

/// A daemon of a build without the instructions' record (0.1.19 and
/// earlier) that serves the realm in between records another last use in
/// the realm's manifest: this build's record is not trusted then, and the
/// conversation's instructions are read once more (the older build may
/// have written its own; it cannot have cleared the record's note).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_daemon_s_use_of_the_realm_makes_the_record_read_again() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("one")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "first").await;
    drop(connection);
    daemon.stop().await;
    // As an older build's serve records it.
    let realm = common::realm_of(&ws.root);
    let manifest = realm.join("workspace.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let used = rkat_tui::bootstrap::realm_home::last_use_of(&realm).unwrap();
    std::fs::write(&manifest, text.replace(&used, "2020-01-01T00:00:00Z")).unwrap();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    let core = Arc::clone(daemon.local().core());
    assert_eq!(core.conversations.session_reads(), 0);
    assert_eq!(core.revisions.reads(), 1, "the record was not trusted");
    daemon.stop().await;
    // Recorded again with this daemon's use: the next start reads nothing.
    let daemon = Running::start(&ws.root, &llm).await;
    assert_eq!(daemon.local().core().revisions.reads(), 0);
    daemon.stop().await;
}

/// A compaction after the replacement keeps this build's instructions:
/// the summary's source and the request after it carry them, never the
/// earlier build's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compaction_keeps_the_replaced_instructions() {
    let ws = Workspace::new();
    let compacting = [
        "--set",
        "auto.compact=auto",
        "--set",
        "auto.compact_warn_percent=5",
        "--set",
        "auto.compact_auto_percent=5",
    ];
    let args = args_with(&ws.root, &compacting);
    let llm = ScriptedLlmClient::new(vec![Step::Text("one")]);
    let daemon = Running::start_with(
        &args,
        Running::options(&ws.root, &llm).with_stale_instructions(),
    )
    .await;
    let agent = daemon.agent.clone();
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "first").await;
    drop(connection);
    daemon.stop().await;

    let mut script = vec![Step::Text("ok"); 5];
    script.push(Step::TextUsage("big", 60_000));
    script.push(Step::Text("SUMMARY of the earlier turns"));
    script.push(Step::Text("after"));
    let llm = ScriptedLlmClient::new(script);
    let daemon = Running::start_with(&args, Running::options(&ws.root, &llm)).await;
    let connection = daemon.connect_bound().await;
    for i in 0..6 {
        daemon.prompt(&connection, &format!("turn {i}")).await;
    }
    daemon.prompt(&connection, "next").await;
    let requests = llm.recorded();
    let after = requests.last().unwrap();
    assert!(
        after.user().contains("SUMMARY of the earlier turns"),
        "compacted: {}",
        after.user()
    );
    assert!(!after.user().contains("turn 0"), "{}", after.user());
    current_once(&after.system(), &agent_sections(&agent, true));
    // The summary's source: no earlier build's sentence either.
    let source = &requests[requests.len() - 2];
    assert!(!format!("{:?}", source.messages).contains(OLD));
    drop(connection);
    daemon.stop().await;
}

fn spawn_member(member: &str, kickoff: &str) -> Step {
    common::keep("s1", member, kickoff)
}

/// Whether a recorded request of the helper (its task names `HELPER-TASK`)
/// holds `text`.
fn helper_heard(llm: &ScriptedLlmClient, text: &str) -> bool {
    llm.recorded()
        .iter()
        .filter(|r| r.user().contains("HELPER-TASK"))
        .any(|r| format!("{:?}", r.messages).contains(text))
}

/// A kept helper (`assign` with `keep: true`) across the upgrade: restored, its
/// instructions are brought up at the start (audited as its agent's), and
/// its next model request carries this build's section once and not the
/// earlier build's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restored_helper_s_older_instructions_are_replaced() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        let all = format!("{messages:?}");
        if common::user_texts(messages)
            .concat()
            .contains("HELPER-TASK")
        {
            if all.contains("SAY-IT-ONCE-MORE") {
                return Step::Text("HELPER-AGAIN");
            }
            return Step::Text("IDLE-ANSWER");
        }
        // Each step from what the request answers: the helper's idle note
        // can share a request with the user's words or a tool result.
        let inputs = common::run_inputs(messages);
        if common::answers(messages, Some("m1")) {
            return Step::Text("sent");
        }
        if common::answers(messages, Some("p1"))
            && let Some(peer) = crate::assign::peer_id(messages, "w1")
        {
            return Step::Tool {
                id: "m1",
                name: "send_message",
                args: json!({"peer_id": peer, "body": "SAY-IT-ONCE-MORE", "handling_mode": "queue"}),
            };
        }
        if inputs.contains("TELL-IT-AGAIN") {
            return Step::Tool {
                id: "p1",
                name: "contacts",
                args: json!({}),
            };
        }
        if inputs.contains("went idle") || all.contains("\"m1\"") {
            return Step::Text("NOTED");
        }
        if common::answers(messages, None) {
            return Step::Text("spawned");
        }
        spawn_member("w1", "HELPER-TASK: say something")
    }));
    let llm = ScriptedLlmClient::new(vec![step.clone(); 12]);
    let daemon = Running::start_with(
        &args_for(&ws.root),
        Running::options(&ws.root, &llm).with_stale_instructions(),
    )
    .await;
    let agent = daemon.agent.clone();
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "go").await;
    common::until(|| {
        llm.recorded()
            .iter()
            .any(|r| format!("{:?}", r.messages).contains("Your helper `w1` went idle"))
    })
    .await;
    daemon.idle(&agent).await;
    assert!(helper_heard(&llm, OLD), "the earlier build's");
    drop(connection);
    daemon.stop().await;

    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let daemon = Running::start(&ws.root, &llm).await;
    // Brought up at the start, before anything reached it: audited as its
    // agent's.
    let lines = updates(&ws.root);
    assert!(
        lines.iter().any(|line| {
            line["detail"].as_str().is_some_and(|d| d.contains("`w1`")) && line["agent"] == agent
        }),
        "{lines:?}"
    );
    // Brought up as stored: the helper was not woken for it.
    let (key, _) = daemon
        .registry()
        .bound_members()
        .into_iter()
        .find(|(key, _)| key.member.as_str() == "w1")
        .unwrap();
    let handle = daemon.state().handle_for(&key.mob).await.unwrap();
    assert!(handle.member_unmaterialized(&key.member));
    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "TELL-IT-AGAIN").await;
    common::until(|| helper_heard(&llm, "SAY-IT-ONCE-MORE")).await;
    let request = llm
        .recorded()
        .into_iter()
        .find(|r| {
            r.user().contains("HELPER-TASK")
                && format!("{:?}", r.messages).contains("SAY-IT-ONCE-MORE")
        })
        .unwrap();
    current_once(&request.system(), &helper_sections(true));
    assert!(format!("{:?}", request.messages).contains("IDLE-ANSWER"));
    common::until(|| {
        llm.recorded()
            .iter()
            .any(|r| format!("{:?}", r.messages).contains("HELPER-AGAIN"))
    })
    .await;
    daemon.idle(&agent).await;
    drop(connection);
    daemon.stop().await;

    // A later start: the helper is recorded current, and nothing is read
    // for anyone's instructions.
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    assert_eq!(daemon.local().core().revisions.reads(), 0);
    daemon.stop().await;
}
