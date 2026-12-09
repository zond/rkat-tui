//! Meerkat 0.9.20's hold on a member whose operation owner ended
//! (`MobError::MemberOperationOwnerEnded`): a member seated under another
//! member's session (an `assign` helper is seated with its caller's
//! session as its owner context) is refused every delivery and wake once
//! that member is retired or respawned, across restarts, until the host
//! releases it (`MobHandle::release_member_from_operation_owner`).
//!
//! rkat-tui never leaves a helper seated past its owner: a reseat, a
//! switch and a leave stop the conversation's helpers first, deepest first
//! (`crate::mobs::cancel_helpers`), and a helper retired by `retire_helper`
//! or at its finish takes its own helpers with it. These tests show it on
//! the rig, with the engine's own hold pinned beside them, so the order is
//! seen to matter.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use common::script::Script;
use common::{ScriptedLlmClient, Step, Workspace};
use meerkat_core::Message;
use rig::Running;

fn heard(llm: &ScriptedLlmClient, text: &str) -> bool {
    llm.recorded()
        .iter()
        .any(|r| format!("{:?}", r.messages).contains(text))
}

/// The roster of the workspace's mob.
async fn roster(daemon: &Running) -> Vec<String> {
    common::members(&daemon.connect().await, "tui").await
}

/// A kept helper seated before its agent is seated again (a model switch
/// that needs a rebuild, the placement repair) is stopped with the
/// conversation's helpers before the agent's retire, so nothing is left
/// held. After the reseat a kept helper, and a helper of that helper, are
/// seated under the new incarnation and take work: each answers, and each
/// answer reaches its parent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn helpers_after_a_reseat_take_work_and_none_is_left_held() {
    let ws = Workspace::new();
    let step = Script::new()
        // The nested helper answers its task.
        .helper("HOLD-NESTED", Step::Text("NESTED-ANSWER"))
        // The second kept helper starts its own helper, then answers with
        // what it was told.
        .helper(
            "HOLD-SECOND",
            Script::new()
                .told_finished(Step::Text("SECOND-ANSWER"))
                .after("n1", Step::Text("waiting for nested"))
                .otherwise(common::assign("n1", "nested", "HOLD-NESTED: answer")),
        )
        .helper("HOLD-FIRST", Step::Text("FIRST-ANSWER"))
        .after("k1", Step::Text("first seated"))
        .after("k2", Step::Text("second seated"))
        .input(
            "AFTER-RESEAT",
            common::keep("k2", "second", "HOLD-SECOND: work"),
        )
        .input(
            "BEFORE-RESEAT",
            common::keep("k1", "first", "HOLD-FIRST: work"),
        )
        .otherwise(Step::Text("noted"))
        .client(40);
    let llm = step;
    // Helpers may nest one level.
    let setup = rig::Setup::args(&["--set", "helpers.max_depth=2"]);
    let daemon =
        Running::start_with(&setup.command_line(&ws.root), setup.options(&ws.root, &llm)).await;
    let connection = daemon.connect_bound().await;
    let agent = connection.agent().to_string();
    daemon.prompt(&connection, "BEFORE-RESEAT").await;
    common::until(|| heard(&llm, "Your helper `first` went idle")).await;
    assert!(roster(&daemon).await.contains(&"first".to_string()));
    let before = daemon.session_of(&agent).await;

    daemon.idle(&agent).await;
    let reseated = daemon.local().agents().reseat(&agent).await.unwrap();
    assert_eq!(reseated, before, "a reseat keeps the conversation");
    // The kept helper went with the old incarnation: not seated, so not
    // held either.
    common::until_async(async || !roster(&daemon).await.contains(&"first".to_string())).await;

    let connection = daemon.connect_bound().await;
    daemon.prompt(&connection, "AFTER-RESEAT").await;
    // The nested helper's answer reached the kept helper, whose answer
    // reached the agent.
    common::until(|| heard(&llm, "SECOND-ANSWER")).await;
    common::until(|| {
        llm.recorded().iter().any(|r| {
            !common::is_helper(&r.messages, "HOLD-")
                && format!("{:?}", r.messages).contains("Your helper `second` went idle")
                && format!("{:?}", r.messages).contains("SECOND-ANSWER")
        })
    })
    .await;
    assert!(heard(&llm, "NESTED-ANSWER"));
    drop(connection);
    daemon.stop().await;
}

/// The engine's hold itself (Meerkat 0.9.20): a kept helper left seated
/// while its owner, the agent, is retired and seated again (what
/// rkat-tui's reseat never does) is refused a delivery with
/// `MemberOperationOwnerEnded`; the host's release from the operation
/// owner lifts it and the same delivery then runs the helper. It is why
/// every reseat stops the helpers first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_left_behind_its_retired_owner_is_held_until_released() {
    let ws = Workspace::new();
    let llm = Script::new()
        .when(
            |messages: &[Message]| {
                common::is_helper(messages, "HOLD-LEFT")
                    && format!("{messages:?}").contains("AFTER-RELEASE")
            },
            Step::Text("RELEASED-ANSWER"),
        )
        .helper("HOLD-LEFT", Step::Text("LEFT-ANSWER"))
        .after("k1", Step::Text("seated"))
        .input("SEAT-IT", common::keep("k1", "left", "HOLD-LEFT: work"))
        .otherwise(Step::Text("noted"))
        .client(30);
    let daemon = Running::start(&ws.root, &llm).await;
    let connection = daemon.connect_bound().await;
    let agent = connection.agent().to_string();
    daemon.prompt(&connection, "SEAT-IT").await;
    common::until(|| heard(&llm, "Your helper `left` went idle")).await;
    daemon.idle(&agent).await;
    let state = daemon.state();
    let mob = meerkat_mob::MobId::from("tui");
    let handle = state.handle_for(&mob).await.unwrap();
    // The agent retired and seated again by hand, its helper left seated.
    let session = daemon.session_of(&agent).await;
    state
        .mob_retire(&mob, meerkat_mob::AgentIdentity::from(agent.as_str()))
        .await
        .unwrap();
    state
        .session_service()
        .await_removed_actor_exit(&session)
        .await;
    let left = meerkat_mob::AgentIdentity::from("left");
    let member = handle.member(&left).await.unwrap();
    let refused = member
        .send(
            "AFTER-RELEASE: more work",
            meerkat_core::types::HandlingMode::Queue,
        )
        .await
        .expect_err("a member whose owner was retired is held");
    assert!(
        matches!(refused, meerkat_mob::MobError::MemberOperationOwnerEnded),
        "{refused:?}"
    );
    let released = handle
        .release_member_from_operation_owner(&left)
        .await
        .unwrap();
    assert_eq!(released, meerkat_mob::MemberReleaseDetail::Released);
    let member = handle.member(&left).await.unwrap();
    member
        .send(
            "AFTER-RELEASE: more work",
            meerkat_core::types::HandlingMode::Queue,
        )
        .await
        .unwrap();
    // The released helper runs on the delivered work.
    common::until(|| {
        llm.recorded().iter().any(|r| {
            common::is_helper(&r.messages, "HOLD-LEFT")
                && format!("{:?}", r.messages).contains("AFTER-RELEASE")
        })
    })
    .await;
    drop(connection);
    daemon.stop().await;
}
