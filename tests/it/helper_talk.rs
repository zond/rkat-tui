//! The user writes to a helper directly, from its view
//! (`rkat/helper_send`): the message reaches the helper as the user's
//! words, at its open run's next boundary or as the start of a kept idle
//! helper's run; the helper's caller is told what the user wrote and what
//! the helper answered, in harness notes that never start a run of it and
//! never come ahead of the user's own words; an ended helper, and another
//! agent's, refuse; the helper's approvals in a run the user started reach
//! the client.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace, after, assign, is_helper, run_inputs, start};
use meerkat_core::Message;
use rig::{Client, Running};
use rkat_tui::approval::mode::PermissionMode;
use rkat_tui::daemon::composed::DIRECT_MARKER;
use rkat_tui::daemon::protocol::AgentChoice;
use rkat_tui::ui::{Effect, EscalationAnswer, Msg};
use serde_json::json;

/// The client's answer to its send `id` of a message to a helper.
async fn sent(client: &mut Client, id: u64) -> Result<(), String> {
    match client
        .saw(|m| matches!(m, Msg::HelperSent { id: sent, .. } if *sent == id))
        .await
    {
        Msg::HelperSent { result, .. } => result,
        _ => unreachable!(),
    }
}

/// Send `text` to the helper `label` as the view's Enter does.
fn send(client: &Client, id: u64, label: &str, text: &str) {
    client.send(Effect::HelperSend {
        id,
        path: vec![label.to_string()],
        text: text.to_string(),
    });
}

/// The requests of the agent (none of a helper whose task carries
/// `marker`).
fn agent_requests(llm: &ScriptedLlmClient, marker: &str) -> Vec<Vec<Message>> {
    llm.recorded()
        .into_iter()
        .filter(|r| !is_helper(&r.messages, marker))
        .map(|r| r.messages)
        .collect()
}

/// The requests of the helper whose task carries `marker`.
fn helper_requests(llm: &ScriptedLlmClient, marker: &str) -> Vec<Vec<Message>> {
    llm.recorded()
        .into_iter()
        .filter(|r| is_helper(&r.messages, marker))
        .map(|r| r.messages)
        .collect()
}

/// The user's direct message as the helper reads it.
fn direct(text: &str) -> String {
    format!("{DIRECT_MARKER}\n{text}")
}

/// A message into a running helper's open run reaches its next request
/// as a user message with the daemon's marker, the user's words after
/// it; its next text is its answer, and the caller is told both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_to_a_running_helper_reaches_its_next_request_as_the_user_s_words() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let step = {
        let gate = Arc::clone(&gate);
        Step::Dynamic(Arc::new(move |messages: &[Message]| {
            if is_helper(messages, "HELPER-TASK") {
                if run_inputs(messages).contains("USER-DIRECT") {
                    return Step::Text("ANSWER-TO-USER: the tests pass");
                }
                if after(messages, "h1") {
                    return Step::Text("helper done");
                }
                // Held in its first call until the user wrote to it.
                return Step::Gated(
                    Arc::clone(&gate),
                    Box::new(Step::Tool {
                        id: "h1",
                        name: "glob",
                        args: json!({"pattern": "*.nothing"}),
                    }),
                );
            }
            if after(messages, "a1") {
                return Step::Text("assigned");
            }
            if run_inputs(messages).contains("finished its task") {
                return Step::Text("noted the helper's answer");
            }
            assign("a1", "scout", "HELPER-TASK: look around")
        }))
    };
    let llm = ScriptedLlmClient::new(vec![step; 20]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = Client::attach(&ws.root).await;
    client.send(Effect::StartTurn("go".into()));
    common::until(|| !helper_requests(&llm, "HELPER-TASK").is_empty()).await;
    send(&client, 0, "scout", "USER-DIRECT check the tests too");
    assert_eq!(sent(&mut client, 0).await, Ok(()));
    gate.notify_one();
    common::until(|| {
        helper_requests(&llm, "HELPER-TASK")
            .iter()
            .any(|r| run_inputs(r).contains("USER-DIRECT"))
    })
    .await;
    let request = helper_requests(&llm, "HELPER-TASK")
        .into_iter()
        .find(|r| run_inputs(r).contains("USER-DIRECT"))
        .unwrap();
    assert!(
        common::user_texts(&request)
            .iter()
            .any(|text| text == &direct("USER-DIRECT check the tests too")),
        "{:?}",
        common::user_texts(&request)
    );
    // The caller heard both, in its words.
    common::until(|| {
        agent_requests(&llm, "HELPER-TASK").iter().any(|r| {
            let all = format!("{r:?}");
            all.contains("The user wrote to your helper scout directly")
                && all.contains("Your helper scout answered the user")
        })
    })
    .await;
    let heard = agent_requests(&llm, "HELPER-TASK")
        .iter()
        .map(|r| format!("{r:?}"))
        .find(|all| all.contains("answered the user"))
        .unwrap();
    assert!(heard.contains("ANSWER-TO-USER: the tests pass"), "{heard}");
    client.quit().await;
    daemon.stop().await;
}

/// A message to a kept helper that is idle starts its run; its reply is
/// stored in its conversation (its next request carries it). The exchange
/// starts no run of the caller: its notes wait, and the user's next
/// message to the agent carries them after its own words, in its first
/// request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_to_an_idle_kept_helper_starts_its_run_and_the_caller_hears_after_the_user() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if is_helper(messages, "KEPT-TASK") {
            let inputs = run_inputs(messages);
            if inputs.contains("USER-SECOND") {
                return Step::Text("SECOND-REPLY");
            }
            if inputs.contains("USER-HELLO") {
                return Step::Text("KEPT-REPLY to the user");
            }
            return Step::Text("kept helper ready");
        }
        let inputs = run_inputs(messages);
        if inputs.contains("MAIN-WORDS") {
            return Step::Text("main answered");
        }
        if inputs.contains("went idle") {
            return Step::Text("noted idle");
        }
        if after(messages, "k1") {
            return Step::Text("assigned");
        }
        start("k1", "keeper", "KEPT-TASK: wait", "fresh", true)
    }));
    let llm = ScriptedLlmClient::new(vec![step; 30]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = Client::attach(&ws.root).await;
    let agent = client.agent().await;
    client.send(Effect::StartTurn("go".into()));
    common::until(|| {
        agent_requests(&llm, "KEPT-TASK")
            .iter()
            .any(|r| run_inputs(r).contains("went idle"))
    })
    .await;
    daemon.idle(&agent).await;
    let before = agent_requests(&llm, "KEPT-TASK").len();
    send(&client, 0, "keeper", "USER-HELLO what is left?");
    assert_eq!(sent(&mut client, 0).await, Ok(()));
    common::until(|| {
        helper_requests(&llm, "KEPT-TASK")
            .iter()
            .any(|r| run_inputs(r).contains("USER-HELLO"))
    })
    .await;
    // Its run ends, and is decided idle (the follower's settle) with no
    // run of the caller: a second message shows the first reply stored.
    send(&client, 1, "keeper", "USER-SECOND and now?");
    assert_eq!(sent(&mut client, 1).await, Ok(()));
    common::until(|| {
        helper_requests(&llm, "KEPT-TASK")
            .iter()
            .any(|r| run_inputs(r).contains("USER-SECOND"))
    })
    .await;
    let second = helper_requests(&llm, "KEPT-TASK")
        .into_iter()
        .find(|r| run_inputs(r).contains("USER-SECOND"))
        .unwrap();
    assert!(
        format!("{second:?}").contains("KEPT-REPLY to the user"),
        "{second:?}"
    );
    // Both replies' runs are over; the caller was woken by neither.
    common::until(|| helper_requests(&llm, "KEPT-TASK").len() >= 3).await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    daemon.idle(&agent).await;
    let after_exchange = agent_requests(&llm, "KEPT-TASK");
    assert_eq!(
        after_exchange.len(),
        before,
        "the exchange started no run of the caller: {:?}",
        after_exchange
            .iter()
            .skip(before)
            .map(|r| run_inputs(r))
            .collect::<Vec<_>>()
    );
    // The user's next message to the agent carries the notes, after its
    // words, in its first request.
    client.send(Effect::StartTurn("MAIN-WORDS please go on".into()));
    common::until(|| agent_requests(&llm, "KEPT-TASK").len() > before).await;
    let first = agent_requests(&llm, "KEPT-TASK").swap_remove(before);
    let inputs = run_inputs(&first);
    let words = inputs.find("MAIN-WORDS please go on").unwrap();
    let wrote = inputs
        .find("[rkat-tui] The user wrote to your helper keeper directly: \"USER-HELLO what is left?\"")
        .unwrap_or_else(|| panic!("{inputs}"));
    let answered = inputs
        .find("[rkat-tui] Your helper keeper answered the user: \"KEPT-REPLY to the user\"")
        .unwrap_or_else(|| panic!("{inputs}"));
    assert!(words < wrote && wrote < answered, "{inputs}");
    assert!(
        inputs.contains("answered the user: \"SECOND-REPLY\""),
        "{inputs}"
    );
    client.quit().await;
    daemon.stop().await;
}

/// A single-use helper that finished takes no message: the refusal says
/// so in plain words and what to do instead; an unknown helper and an
/// empty message are refused too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ended_single_use_helper_refuses_in_plain_words() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if is_helper(messages, "HELPER-TASK") {
            return Step::Text("helper done");
        }
        if after(messages, "a1") {
            return Step::Text("assigned");
        }
        if run_inputs(messages).contains("finished its task") {
            return Step::Text("noted");
        }
        assign("a1", "scout", "HELPER-TASK: quick")
    }));
    let llm = ScriptedLlmClient::new(vec![step; 20]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = Client::attach(&ws.root).await;
    let agent = client.agent().await;
    client.send(Effect::StartTurn("go".into()));
    client
        .saw(|m| matches!(m, Msg::HelperEnded { path, .. } if path == &["scout".to_string()]))
        .await;
    let connection = daemon.connect().await;
    common::until_async(async || {
        !common::members(&connection, "tui")
            .await
            .iter()
            .any(|m| m == "scout")
    })
    .await;
    send(&client, 0, "scout", "are you there?");
    assert_eq!(
        sent(&mut client, 0).await,
        Err(format!(
            "scout has ended; it takes no more messages. Ask {agent} or start a new helper"
        ))
    );
    send(&client, 1, "ghost", "hello");
    let unknown = sent(&mut client, 1).await.unwrap_err();
    assert!(
        unknown.contains("no helper ghost works for agent"),
        "{unknown}"
    );
    send(&client, 2, "scout", "   ");
    let empty = sent(&mut client, 2).await.unwrap_err();
    assert!(empty.contains("is empty: nothing was sent"), "{empty}");
    client.quit().await;
    daemon.stop().await;
}

/// A client of another agent cannot write to this agent's helper: its
/// path names no helper of its own agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_of_another_agent_is_refused() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if is_helper(messages, "KEPT-TASK") {
            return Step::Text("kept helper ready");
        }
        if after(messages, "k1") {
            return Step::Text("assigned");
        }
        if run_inputs(messages).contains("went idle") {
            return Step::Text("noted idle");
        }
        if run_inputs(messages).contains("go") {
            return start("k1", "keeper", "KEPT-TASK: wait", "fresh", true);
        }
        Step::Text("ok")
    }));
    let llm = ScriptedLlmClient::new(vec![step; 20]);
    let daemon = Running::start(&ws.root, &llm).await;
    let a = Client::attach(&ws.root).await;
    a.send(Effect::StartTurn("go".into()));
    common::until(|| !helper_requests(&llm, "KEPT-TASK").is_empty()).await;
    let mut b = Client::attach_agent(&ws.root, AgentChoice::New).await;
    let other = b.agent().await;
    send(&b, 0, "keeper", "USER-INTRUDER");
    let refused = sent(&mut b, 0).await.unwrap_err();
    assert!(
        refused.contains(&format!("no helper keeper works for agent {other}")),
        "{refused}"
    );
    assert!(
        !helper_requests(&llm, "KEPT-TASK")
            .iter()
            .any(|r| format!("{r:?}").contains("USER-INTRUDER"))
    );
    b.quit().await;
    a.quit().await;
    daemon.stop().await;
}

/// The approvals a helper asks for in a run the user started by writing
/// to it reach the client as any of its approvals do, and its answer
/// lets the call run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_started_helper_run_s_approvals_reach_the_client() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if is_helper(messages, "KEPT-TASK") {
            if after(messages, "w1") {
                return Step::Text("wrote it for the user");
            }
            if run_inputs(messages).contains("USER-WRITE") {
                return Step::Tool {
                    id: "w1",
                    name: "write_file",
                    args: json!({"path": "for-user.txt", "content": "FROM-HELPER"}),
                };
            }
            return Step::Text("kept helper ready");
        }
        let inputs = run_inputs(messages);
        if inputs.contains("went idle") {
            return Step::Text("noted idle");
        }
        if after(messages, "k1") {
            return Step::Text("assigned");
        }
        start("k1", "keeper", "KEPT-TASK: wait", "fresh", true)
    }));
    let llm = ScriptedLlmClient::new(vec![step; 20]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = Client::attach(&ws.root).await;
    let agent = client.agent().await;
    client.send(Effect::StartTurn("go".into()));
    common::until(|| {
        agent_requests(&llm, "KEPT-TASK")
            .iter()
            .any(|r| run_inputs(r).contains("went idle"))
    })
    .await;
    daemon.idle(&agent).await;
    client.set_mode(PermissionMode::Manual).await;
    send(&client, 0, "keeper", "USER-WRITE please write for-user.txt");
    assert_eq!(sent(&mut client, 0).await, Ok(()));
    let (prompt, id) = client.escalation().await;
    assert_eq!(
        (prompt.tool.as_str(), prompt.agent.as_deref()),
        ("write_file", Some("keeper"))
    );
    client.send(Effect::RespondEscalation(id, EscalationAnswer::AllowOnce));
    common::until(|| ws.root.join("for-user.txt").exists()).await;
    client.quit().await;
    daemon.stop().await;
}
