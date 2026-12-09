//! Smart auto-compaction end to end through the daemon with a scripted
//! LLM (`src/daemon/prepare.rs`): a top-level agent whose context crosses
//! `[auto] compact_prepare_at` is steered the instruction; its
//! `compact_ready` makes the engine compact before the run's next model
//! request; an ignored request gets one reminder and still ends in the
//! normal automatic compaction; an idle agent gets it at its next turn, not by being woken;
//! it fires once per crossing; a helper's context never fires it. Nothing
//! of ours is added to the conversation after a compaction, however many:
//! the instructions carry what to do then.
//!
//! The scripted model's window is 1M tokens; the thresholds are tokens.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use common::{Recorded, ScriptedLlmClient, Step, Workspace, within};
use meerkat_core::AgentEvent;
use rig::{Attached, Setup};
use rkat_tui::bootstrap::persona::{COMPACTION_HEADING, compaction_persona};
use rkat_tui::daemon::prepare::{READY_SUFFIX, REQUESTED, REQUESTED_MEMORY};
use rkat_tui::ui::{Effect, Msg};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Notify;

const INSTRUCTION: &str = "update PLAN.md with where you are";

/// Five short turns: enough history for a compaction to fold.
fn history() -> Vec<Step> {
    vec![Step::Text("ok"); 5]
}

/// A daemon whose instruction runs at `at` tokens, in compaction `mode`
/// (the engine's own threshold at 5% of the window in auto mode).
async fn rig(llm: &Arc<ScriptedLlmClient>, ws: &Workspace, mode: &str, at: u64) -> Attached {
    let setup = Setup::args(&[
        "--set",
        &format!("auto.compact={mode}"),
        "--set",
        "auto.compact_auto_percent=5",
        "--set",
        "auto.compact_warn_percent=5",
        "--set",
        &format!("auto.compact_prepare={INSTRUCTION}"),
        "--set",
        &format!("auto.compact_prepare_at={at}"),
    ]);
    Attached::start_with(&ws.root, llm, setup).await
}

async fn turns(rig: &mut Attached, n: usize) {
    for i in 0..n {
        rig.send(Effect::StartTurn(format!("turn {i}")));
        rig.turn_finished().await.expect("turn succeeds");
    }
}

fn started(rig: &Attached) -> usize {
    rig.events()
        .iter()
        .filter(|e| matches!(e, AgentEvent::CompactionStarted { .. }))
        .count()
}

/// How many "asked the agent" notices the client showed.
fn asked(rig: &Attached) -> usize {
    rig.notices()
        .lines()
        .filter(|line| line.contains("asked the agent to prepare for compaction"))
        .count()
}

fn steered(request: &Recorded) -> bool {
    let text = request.user();
    text.contains(INSTRUCTION) && text.contains(READY_SUFFIX)
}

fn glob(id: &'static str, input: u64) -> Step {
    Step::ToolUsage {
        id,
        name: "glob",
        args: json!({"pattern": "*"}),
        input,
    }
}

/// `step`, streamed once `gate` is notified.
fn gated(gate: &Arc<Notify>, step: Step) -> Step {
    Step::Gated(Arc::clone(gate), Box::new(step))
}

/// Wait for the client's notice that the agent was asked, then let the
/// gated model call answer: the steer is admitted by then, so it is in the
/// run at the boundary after that call at the latest.
async fn once_asked(rig: &mut Attached, gate: &Arc<Notify>) {
    rig.saw(|msg| matches!(msg, Msg::Notice { text, .. } if text.contains("asked the agent to prepare")))
        .await;
    gate.notify_one();
}

/// The daemon's `/compact status` line for the rig's agent.
async fn status(rig: &Attached) -> String {
    let answer = rig
        .daemon
        .connect_bound()
        .await
        .call("rkat/compact_status", json!({}))
        .await
        .unwrap();
    answer["text"].as_str().unwrap().to_string()
}

/// The context crosses during a run that goes on: the instruction is
/// steered into it with the fixed suffix and the client shows the notice;
/// `compact_ready` requests the compaction and the engine compacts before
/// the next model request; afterwards the agent is told that what was
/// discarded is searchable. `compact_ready` is a direct tool of the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crossing_steers_the_instruction_and_compact_ready_compacts() {
    let ws = Workspace::new();
    let gate = Arc::new(Notify::new());
    let mut script = history();
    script.push(glob("g1", 60_000));
    script.push(gated(&gate, glob("g2", 61_000)));
    script.push(Step::ToolUsage {
        id: "c1",
        name: "compact_ready",
        args: json!({}),
        input: 61_000,
    });
    script.push(Step::Text("SUMMARY of the earlier turns"));
    script.push(Step::Text("continued"));
    script.push(Step::Text("later"));
    let llm = ScriptedLlmClient::new(script);
    let mut rig = rig(&llm, &ws, "warn", 50_000).await;
    turns(&mut rig, 5).await;
    let first = &llm.recorded()[0];
    assert!(
        first.tools.iter().any(|tool| tool == "compact_ready"),
        "a direct tool: {:?}",
        first.tools
    );
    assert!(status(&rig).await.contains("armed"));

    rig.send(Effect::StartTurn("work".into()));
    once_asked(&mut rig, &gate).await;
    assert_eq!(rig.turn_finished().await.unwrap().text, "continued");
    let recorded = llm.recorded();
    // A call after the crossing, before compact_ready's, carries the steer.
    assert!(
        recorded[6..=7].iter().any(steered),
        "{}",
        recorded[7].user()
    );
    assert_eq!(asked(&rig), 1, "{}", rig.notices());
    assert!(
        rig.notices().contains("context at 60k"),
        "{}",
        rig.notices()
    );
    // compact_ready's answer, then the summary call, then the run goes on
    // over the summary.
    assert_eq!(started(&rig), 1);
    let summary_call = recorded
        .iter()
        .position(|r| format!("{:?}", r.messages).contains(REQUESTED))
        .expect("compact_ready's answer reached the model");
    let after = recorded.last().unwrap();
    assert!(
        after.user().contains("SUMMARY of the earlier turns"),
        "{summary_call}: {}",
        after.user()
    );
    assert!(!after.user().contains("turn 0"), "{}", after.user());
    // Armed again below the threshold.
    rig.send(Effect::StartTurn("again".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "later");
    within(rig.saw(|msg| {
        matches!(msg, Msg::Agent(env) if matches!(env.payload, AgentEvent::CompactionCompleted { .. }))
    }))
    .await;
    common::until_async(async || status(&rig).await.contains(": armed")).await;
    // The compaction is its folded line, its summary read from the record
    // (the UI asks at the completion, `ui::tests::turns`).
    rig.send(Effect::ReadCompactionSummary);
    let read = within(rig.saw(|msg| matches!(msg, Msg::CompactionSummary(_)))).await;
    assert!(
        matches!(&read, Msg::CompactionSummary(Ok(text)) if text == "SUMMARY of the earlier turns"),
        "{read:?}"
    );
    rig.quit().await;
    // The conversation the next daemon reads holds no note of the
    // compaction: its instructions say what to do after one.
    let llm = ScriptedLlmClient::new(vec![Step::Text("noted")]);
    let mut setup = Setup::args(&[]);
    setup.client_args = vec!["-c".to_string()];
    let mut again = Attached::start_with(&ws.root, &llm, setup).await;
    // The conversation opened again shows the compaction as its folded
    // line, with the summary.
    within(again.saw(|msg| {
        matches!(msg, Msg::ResetTranscript(blocks) if blocks.iter().any(|b| matches!(b,
            rkat_tui::ui::Block::Compaction { summary: Some(Ok(text)), .. }
                if text == "SUMMARY of the earlier turns")))
    }))
    .await;
    again.send(Effect::StartTurn("next".into()));
    again.turn_finished().await.unwrap();
    let first = &llm.recorded()[0];
    assert!(
        first.user().contains("SUMMARY of the earlier turns"),
        "{}",
        first.user()
    );
    assert_eq!(ours(&first.messages), Vec::<String>::new());
    assert!(first.system().contains(&compaction_persona(true, false)));
    again.quit().await;
}

/// Short turns after the handover's run, before the compaction that folds
/// it.
const LATER_TURNS: usize = 5;

/// The arguments of the handover the tests record.
fn handover_args() -> serde_json::Value {
    json!({
        "obligations": ["OBLIG-1: tell the user the parser fix is in"],
        "decisions": ["DECIDED-1: keep the old wire format"],
        "next_actions": ["NEXT-1: run the parser tests"],
        "ids": [{"label": "helper", "id": "ID-reviewer-7"}],
    })
}

/// The handover the tests record, as the engine reads one.
fn assert_is_the_handover(handover: &meerkat_core::CompactionHandover) {
    assert_eq!(
        handover.obligations,
        ["OBLIG-1: tell the user the parser fix is in"]
    );
    assert_eq!(handover.decisions, ["DECIDED-1: keep the old wire format"]);
    assert_eq!(handover.next_actions, ["NEXT-1: run the parser tests"]);
    assert_eq!(
        serde_json::to_value(&handover.ids).unwrap(),
        json!([{"label": "helper", "id": "ID-reviewer-7"}])
    );
}

/// The engine's `memory_handover` folded into the prepare step: the agent
/// has it as a direct tool (a helper does not, `a_helpers_context_does_not_fire_it`),
/// the request names it before `compact_ready`, and a call of it is
/// admitted by the gate as a read-only builtin with no question (in the
/// default mode; the engine answers with its receipt). The compaction
/// `compact_ready` asks for folds only what came before the open run, so
/// the next request still holds the call and its receipt as they were;
/// a later compaction folds them (`/compact`, once the run is older than
/// the recent turns a compaction keeps), and the request after it
/// carries the handover on the summary row, exactly as recorded, where the
/// model reads it beside the summary's text (the provider is sent a
/// structured block as its JSON text). The user's folded line shows the
/// summary's text alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_handover_recorded_before_compact_ready_reaches_the_next_contexts() {
    use meerkat_core::Message;
    use rkat_tui::daemon::prepare::HANDOVER_LINE;
    let ws = Workspace::new();
    let gate = Arc::new(Notify::new());
    let mut script = history();
    script.push(glob("g1", 60_000));
    script.push(gated(&gate, glob("g2", 61_000)));
    script.push(Step::ToolUsage {
        id: "h1",
        name: "memory_handover",
        args: handover_args(),
        input: 61_000,
    });
    script.push(Step::ToolUsage {
        id: "c1",
        name: "compact_ready",
        args: json!({}),
        input: 61_000,
    });
    script.push(Step::Text("SUMMARY of the earlier turns"));
    script.push(Step::Text("continued"));
    // Turns enough that the run of the call is older than the recent turns
    // a compaction keeps (the engine's `recent_turn_budget`, 4).
    script.extend(vec![Step::Text("ok"); LATER_TURNS]);
    // `/compact`: the summary, then the quiet run's reply.
    script.push(Step::Text("SECOND SUMMARY"));
    script.push(Step::Text("compacted"));
    script.push(Step::Text("after"));
    let llm = ScriptedLlmClient::new(script);
    let mut rig = rig(&llm, &ws, "warn", 50_000).await;
    turns(&mut rig, 5).await;
    let first = &llm.recorded()[0];
    assert!(
        first.tools.iter().any(|tool| tool == "memory_handover"),
        "a direct tool: {:?}",
        first.tools
    );

    rig.send(Effect::StartTurn("work".into()));
    once_asked(&mut rig, &gate).await;
    assert_eq!(rig.turn_finished().await.unwrap().text, "continued");
    let recorded = llm.recorded();
    let steer = recorded[6..=7]
        .iter()
        .find(|r| steered(r))
        .expect("the request");
    assert!(
        steer
            .user()
            .contains(&format!("{INSTRUCTION}. {HANDOVER_LINE} {READY_SUFFIX}")),
        "{}",
        steer.user()
    );
    // Admitted with no question, and recorded: the engine's receipt.
    assert!(
        !rig.seen.iter().any(|msg| matches!(msg, Msg::Escalation(..))
            || matches!(msg, Msg::Approval(notice)
                if notice.tool == "memory_handover" && (!notice.allowed || notice.tier == "classifier"))),
        "nothing was asked or reviewed"
    );
    let receipt = common::tool_result(&recorded[8].messages, "h1");
    assert!(!receipt.is_error, "{receipt:?}");
    assert!(receipt.text_content().contains("OBLIG-1"), "{receipt:?}");
    assert_eq!(started(&rig), 1);
    // The run's own rows are kept: the call and its receipt are in the
    // request after the summary, the handover not yet on the summary row.
    let after = recorded.last().unwrap();
    assert!(after.user().contains("SUMMARY of the earlier turns"));
    assert!(
        common::tool_text(&after.messages, "h1").contains("OBLIG-1"),
        "{:?}",
        after.messages
    );

    // A compaction that folds the call (it keeps the recent turns as they
    // are, so a few come first): the handover goes on the summary row.
    turns(&mut rig, LATER_TURNS).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    rig.send(Effect::CompactNow);
    rig.wait_for(|msg| matches!(msg, Msg::CompactionRun(false)))
        .await;
    assert_eq!(started(&rig), 2);
    rig.send(Effect::StartTurn("next".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "after");
    let next = llm.recorded().last().unwrap().clone();
    let summary = next
        .messages
        .iter()
        .find_map(|m| match m {
            Message::User(user) if user.transcript_role.is_compaction_summary() => Some(user),
            _ => None,
        })
        .expect("the summary row");
    assert!(summary.text_content().contains("SECOND SUMMARY"));
    let carried = meerkat_core::CompactionHandover::of_summary_row(&Message::User(summary.clone()))
        .expect("the summary row carries the handover");
    assert_is_the_handover(&carried);
    // What the model reads of the row: the summary, then the handover.
    for part in [
        "SECOND SUMMARY",
        "OBLIG-1",
        "DECIDED-1",
        "NEXT-1",
        "ID-reviewer-7",
    ] {
        assert!(summary.text_content().contains(part), "{part}");
    }
    assert!(
        !format!("{:?}", next.messages).contains("\"h1\""),
        "the call itself was folded"
    );
    // The user's folded line: the summary's text alone.
    assert_eq!(
        rkat_tui::ui::transcript::latest_compaction_summary(&rig.messages().await).as_deref(),
        Some("SECOND SUMMARY")
    );
    rig.quit().await;
}

/// With no prepare instruction there is no request of ours, and the
/// engine's own notice stands alone: at three quarters of its threshold
/// (auto at 5% of 1M: 50k, so 37.5k), once per compaction cycle, naming
/// `memory_handover` (the agents have it). It comes into the request after
/// the reading that crossed it, and not again in the same cycle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_an_instruction_the_engine_s_notice_stands_alone() {
    const NOTICE: &str = "Your context is close to being compacted";
    let ws = Workspace::new();
    let mut script = history();
    script.push(Step::TextUsage("near", 40_000));
    script.push(Step::TextUsage("told", 41_000));
    script.push(Step::TextUsage("still", 42_000));
    let llm = ScriptedLlmClient::new(script);
    let setup = Setup::args(&[
        "--set",
        "auto.compact=auto",
        "--set",
        "auto.compact_auto_percent=5",
        "--set",
        "auto.compact_warn_percent=5",
    ]);
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    turns(&mut rig, 8).await;
    let recorded = llm.recorded();
    let notices = |r: &Recorded| format!("{:?}", r.messages).matches(NOTICE).count();
    assert_eq!(notices(&recorded[5]), 0, "below the line");
    assert_eq!(notices(&recorded[6]), 1, "{:?}", recorded[6].messages);
    assert!(format!("{:?}", recorded[6].messages).contains("`memory_handover`"));
    assert_eq!(notices(&recorded[7]), 1, "once per cycle");
    assert_eq!(asked(&rig), 0, "nothing of ours");
    assert_eq!(started(&rig), 0);
    rig.quit().await;
}

/// An agent that ignores the request is reminded once, past the midpoint
/// to the engine's own threshold (30k and 50k: 40k), with the automatic
/// compaction named; until then `/compact status` shows the request
/// pending. It is then compacted at the engine's own threshold as before,
/// which clears the pending state; nothing came twice for the crossing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ignored_request_is_reminded_once_then_compacted_automatically() {
    let ws = Workspace::new();
    let asked_gate = Arc::new(Notify::new());
    let reminded_gate = Arc::new(Notify::new());
    let mut script = history();
    script.push(glob("g1", 32_000));
    script.push(gated(&asked_gate, glob("g2", 41_000)));
    script.push(gated(&reminded_gate, glob("g3", 42_000)));
    script.push(Step::TextUsage("ignored it", 60_000));
    script.push(Step::Text("SUMMARY of the earlier turns"));
    script.push(Step::Text("after"));
    let llm = ScriptedLlmClient::new(script);
    // The engine's threshold: 5% of 1M = 50k; the instruction's 30k.
    let mut rig = rig(&llm, &ws, "auto", 30_000).await;
    turns(&mut rig, 5).await;
    rig.send(Effect::StartTurn("work".into()));
    once_asked(&mut rig, &asked_gate).await;
    rig.saw(|msg| matches!(msg, Msg::Notice { text, .. } if text.contains("reminded the agent to prepare")))
        .await;
    reminded_gate.notify_one();
    assert_eq!(rig.turn_finished().await.unwrap().text, "ignored it");
    let recorded = llm.recorded();
    assert!(recorded[6..=7].iter().any(steered));
    let reminder = "Compaction happens automatically at 50k tokens whether or not you have prepared: do it now: update PLAN.md with where you are, record your handover with `memory_handover`, then `compact_ready`.";
    assert!(
        recorded[8].user().contains(reminder),
        "{}",
        recorded[8].user()
    );
    assert_eq!(asked(&rig), 1);
    assert_eq!(started(&rig), 0);
    let pending = status(&rig).await;
    assert!(
        pending.contains(
            "compaction requested of the agent at 32k tokens; it prepares when it reaches a stopping point"
        ),
        "{pending}"
    );
    rig.send(Effect::StartTurn("more".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "after");
    assert_eq!(started(&rig), 1, "the engine's own compaction");
    assert_eq!(asked(&rig), 1, "once per crossing: {}", rig.notices());
    assert_eq!(
        rig.notices().matches("reminded the agent").count(),
        1,
        "one reminder: {}",
        rig.notices()
    );
    assert!(
        !status(&rig)
            .await
            .contains("compaction requested of the agent")
    );
    rig.quit().await;
}

/// The crossing on the call that ended the run waits: the idle agent is
/// not woken (no model call, the trigger says it waits for the next
/// turn); its next turn gets the instruction.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_agent_gets_the_instruction_at_its_next_turn() {
    let ws = Workspace::new();
    let mut script = history();
    script.push(Step::TextUsage("big", 60_000));
    script.push(Step::TextUsage("next", 60_000));
    script.push(Step::TextUsage("prepared", 60_000));
    script.push(Step::TextUsage("spare", 60_000));
    let llm = ScriptedLlmClient::new(script);
    let mut rig = rig(&llm, &ws, "warn", 50_000).await;
    turns(&mut rig, 6).await;
    let agent = rig.agent().await;
    rig.daemon.idle(&agent).await;
    assert!(
        status(&rig).await.contains("next turn"),
        "{}",
        status(&rig).await
    );
    assert_eq!(llm.recorded().len(), 6, "the idle agent was not woken");
    assert_eq!(asked(&rig), 0);
    rig.send(Effect::StartTurn("go on".into()));
    rig.turn_finished().await.unwrap();
    rig.saw(|msg| matches!(msg, Msg::Notice { text, .. } if text.contains("asked the agent to prepare")))
        .await;
    common::until(|| llm.recorded().iter().skip(6).any(steered)).await;
    rig.quit().await;
}

/// A helper's context never fires it, and a helper has no `compact_ready`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helpers_context_does_not_fire_it() {
    let ws = Workspace::new();
    let step = Step::Dynamic(std::sync::Arc::new(
        |messages: &[meerkat_core::Message]| {
            if common::is_helper(messages, "read a lot") {
                return Step::TextUsage("helper done", 90_000);
            }
            if common::told_finished(messages) {
                return Step::Text("ok");
            }
            if common::after(messages, "a1") {
                return Step::Text("waiting");
            }
            common::assign("a1", "h1", "read a lot")
        },
    ));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let mut rig = rig(&llm, &ws, "warn", 50_000).await;
    rig.send(Effect::StartTurn("start a helper".into()));
    rig.turn_finished().await.unwrap();
    common::until(|| common::parent_told(&llm, "read a lot", "h1")).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    let recorded = llm.recorded();
    assert!(recorded[0].tools.iter().any(|t| t == "compact_ready"));
    let helper = recorded
        .iter()
        .find(|r| common::is_helper(&r.messages, "read a lot"))
        .unwrap();
    assert!(
        !helper.tools.iter().any(|t| t == "compact_ready"),
        "{:?}",
        helper.tools
    );
    assert_eq!(asked(&rig), 0, "{}", rig.notices());
    assert!(
        status(&rig).await.contains(": armed"),
        "{}",
        status(&rig).await
    );
    rig.quit().await;
}

/// `rkat/compact_prepare` through the daemon: the instruction comes from
/// the user's own `tui.toml`; a new threshold applies at once (the next
/// crossing of it asks the agent) and is written to the realm's
/// `tui.toml`; `off` is none in this workspace although the user's file
/// has one, says so, and holds across a daemon restart; `default` goes
/// back, live, to the user's instruction and threshold, each named by
/// where it comes from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_workspace_sets_off_and_defaults_over_the_users_file_live() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("tui.toml"),
        format!("[auto]\ncompact_prepare = \"{INSTRUCTION}\"\n"),
    )
    .unwrap();
    let realm_toml = common::realm_of(&ws.root).join("tui.toml");
    let stored = || -> toml::Table {
        toml::from_str(&std::fs::read_to_string(&realm_toml).unwrap_or_default()).unwrap()
    };
    let mut script = history();
    script.push(Step::TextUsage("big", 60_000));
    let llm = ScriptedLlmClient::new(script);
    let setup = Setup::args(&["--set", "auto.compact=warn"]);
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    let start = status(&rig).await;
    assert!(
        start.starts_with(&format!(
            "compact prepare: \"{INSTRUCTION}\", from your tui.toml; asked at 70% of the window (about 700k tokens for "
        )),
        "{start}"
    );
    assert!(start.contains("), the default: armed"), "{start}");
    // The threshold, live: the next reading over it asks the agent.
    let answer = set(&rig, "auto.compact_prepare_at", Some("50000")).await;
    let realm_toml_shown = realm_toml.display().to_string();
    assert_eq!(
        answer["text"],
        format!(
            "auto.compact_prepare_at = 50000: written to this workspace's tui.toml ({realm_toml_shown}); in force: 50000 (from this workspace); applied at once; the agents are asked at 50k tokens to: \"{INSTRUCTION}\""
        )
    );
    assert!(answer.get("warning").is_none(), "{answer}");
    assert_eq!(
        stored()["auto"]["compact_prepare_at"].as_integer(),
        Some(50_000)
    );
    turns(&mut rig, 6).await;
    let agent = rig.agent().await;
    rig.daemon.idle(&agent).await;
    assert!(
        status(&rig).await.contains("next turn"),
        "{}",
        status(&rig).await
    );
    // Off for the workspace, over the user's file.
    let answer = set(&rig, "auto.compact_prepare", Some("")).await;
    assert!(
        answer["text"].as_str().unwrap().contains(
            "in force: \"\" (off) (from this workspace); applied at once; no instruction is in force; the threshold is 50k tokens"
        ),
        "{answer}"
    );
    assert_eq!(stored()["auto"]["compact_prepare"].as_str(), Some(""));
    rig.quit().await;
    // A restart keeps it off.
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let mut setup = Setup::args(&["--set", "auto.compact=warn"]);
    setup.client_args = vec!["-c".to_string()];
    let rig = Attached::start_with(&ws.root, &llm, setup).await;
    let off = status(&rig).await;
    assert!(
        off.starts_with(
            "compact prepare: off for this workspace (your tui.toml has one: /compact prepare default uses it); its threshold is 50k tokens, from this workspace"
        ),
        "{off}"
    );
    // Both back to the user's file, live, and gone from the realm's.
    set(&rig, "auto.compact_prepare_at", None).await;
    let answer = set(&rig, "auto.compact_prepare", None).await;
    let text = answer["text"].as_str().unwrap();
    assert!(
        text.starts_with("auto.compact_prepare: removed from this workspace's tui.toml")
            && text.contains(&format!(
                "in force: {INSTRUCTION} (from your tui.toml); applied at once; the agents are asked at 70% of the window"
            )),
        "{text}"
    );
    let auto = stored()
        .get("auto")
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    assert!(auto.get("compact_prepare").is_none(), "{auto}");
    assert!(auto.get("compact_prepare_at").is_none(), "{auto}");
    assert!(status(&rig).await.contains("from your tui.toml"));
    rig.quit().await;
}

/// `rkat/set_setting` of `key` for the workspace, as `/compact prepare`
/// sends it.
async fn set(rig: &Attached, key: &str, value: Option<&str>) -> serde_json::Value {
    rig.daemon
        .connect_bound()
        .await
        .call("rkat/set_setting", json!({"key": key, "value": value}))
        .await
        .unwrap()
}

/// A threshold at or above the automatic compaction applies and warns
/// with the start-up notice's text; one the command line overrides is
/// written, not applied, and the answer names the command line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_threshold_is_set_with_the_start_up_warning() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let rig = rig(&llm, &ws, "auto", 30_000).await;
    let over = set(&rig, "auto.compact_prepare_at", Some("90%")).await;
    let text = over["text"].as_str().unwrap();
    assert!(
        text.contains("in force: 30000 (from the command line); the value in force did not change; the daemon's command line sets it (30000), which wins until the daemon restarts"),
        "{text}"
    );
    assert!(over.get("warning").is_none(), "{over}");
    rig.quit().await;
    // Without the command line's threshold: applied, with the warning.
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let setup = Setup::args(&[
        "--set",
        "auto.compact=auto",
        "--set",
        "auto.compact_auto_percent=5",
        "--set",
        "auto.compact_warn_percent=5",
        "--set",
        &format!("auto.compact_prepare={INSTRUCTION}"),
    ]);
    let rig = Attached::start_with(&ws.root, &llm, setup).await;
    let answer = set(&rig, "auto.compact_prepare_at", Some("90%")).await;
    let warning = answer["warning"].as_str().unwrap();
    assert!(
        warning.starts_with("[auto] compact_prepare_at = 90% (900k tokens) is at or above the automatic compaction at 50k tokens, so the prepare instruction would never run first"),
        "{warning}"
    );
    assert!(
        answer["text"]
            .as_str()
            .unwrap()
            .contains("the agents are asked at 90% of the window (about 900k tokens for "),
        "{answer}"
    );
    rig.quit().await;
}

/// The System rows of `messages` other than the instructions and the
/// notes about the other agents (`rkat-tui-agents`; none in these
/// single-agent tests): what a compaction would have left of ours.
fn ours(messages: &[meerkat_core::Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            meerkat_core::Message::System(s) => Some(s),
            _ => None,
        })
        .filter(|s| {
            let roster = s
                .identity
                .as_ref()
                .and_then(|i| i.source.as_deref())
                .is_some_and(|source| source == "rkat-tui-agents");
            !roster && !s.content.contains(COMPACTION_HEADING)
        })
        .map(|s| s.content.clone())
        .collect()
}

/// Whether `messages` are the engine's summary call.
fn is_summary_call(messages: &[meerkat_core::Message]) -> bool {
    common::user_texts(messages)
        .last()
        .is_some_and(|text| text.contains("CONTEXT COMPACTION"))
}

/// The agent's requests right after each summary call (a helper's in
/// between left out): the first request after each compaction.
fn after_summaries(llm: &ScriptedLlmClient) -> Vec<Recorded> {
    let recorded = llm.recorded();
    recorded
        .iter()
        .enumerate()
        .filter(|(_, r)| is_summary_call(&r.messages))
        .filter_map(|(at, _)| {
            recorded[at + 1..]
                .iter()
                .find(|r| !common::is_helper(&r.messages, "-TASK"))
                .cloned()
        })
        .collect()
}

/// The agent's request whose run's inputs hold `marker`.
fn request_for(llm: &ScriptedLlmClient, marker: &str) -> Recorded {
    llm.recorded()
        .into_iter()
        .rfind(|r| common::run_inputs(&r.messages).contains(marker))
        .unwrap_or_else(|| panic!("no request for {marker}"))
}

/// After one compaction the agent asked for with `compact_ready`, and after
/// three, nothing of ours is in the conversation: no note of the
/// compaction, no list of the helpers it holds (it holds two kept ones),
/// only the instructions as a System row. The first
/// request after each compaction holds the engine's summary and
/// `compact_ready`'s answer (the run's own rows, kept verbatim), which says
/// to carry on; the instructions carry
/// the compaction section with `memory_search` (semantic memory is on).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_of_ours_piles_up_after_one_or_three_compactions_it_asked_for() {
    use meerkat_core::Message;
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if common::is_helper(messages, "K1-TASK") || common::is_helper(messages, "K2-TASK") {
            return Step::Text("K-DONE");
        }
        // Every input of the request: a kept helper's "went idle" note can
        // come in it after the user's (`docs/testing.md`).
        let user = common::run_inputs(messages);
        if user.contains("CONTEXT COMPACTION") {
            return Step::Text("SUMMARY of the work");
        }
        // A context of 300k read, then compact_ready (a helper's note can
        // follow the glob's result in the request).
        if common::answers(messages, Some("g1")) {
            return Step::ToolUsage {
                id: "c1",
                name: "compact_ready",
                args: json!({}),
                input: 300_000,
            };
        }
        if common::answers(messages, None) {
            return Step::Text("ok");
        }
        if user.contains("START-HELPERS") {
            return Step::Tools(vec![
                (
                    "k1",
                    "assign",
                    json!({"name": "k1", "task": "K1-TASK", "keep": true}),
                ),
                (
                    "k2",
                    "assign",
                    json!({"name": "k2", "task": "K2-TASK", "keep": true}),
                ),
            ]);
        }
        if user.contains("COMPACT-NOW") {
            return glob("g1", 300_000);
        }
        Step::Text("ok")
    }));
    let llm = ScriptedLlmClient::new(vec![step; 80]);
    // The prepare request comes at 250k: the glob's 300k crosses it.
    let mut rig = rig(&llm, &ws, "warn", 250_000).await;
    turns(&mut rig, 3).await;
    rig.send(Effect::StartTurn("START-HELPERS".into()));
    rig.turn_finished().await.expect("turn succeeds");
    let registry = rig.daemon.registry();
    let idle = |name: &str| {
        registry
            .activity(&rkat_tui::mobs::HelperKey::new(
                meerkat_mob::MobId::from("tui"),
                meerkat_mob::AgentIdentity::from(name),
            ))
            .is_some_and(|(running, _)| !running)
    };
    common::until(|| idle("k1") && idle("k2")).await;
    rig.daemon.idle(&rig.daemon.agent).await;

    let answer = format!("{REQUESTED}{REQUESTED_MEMORY}");
    for (round, name) in ["one", "two", "three"].iter().enumerate() {
        rig.send(Effect::StartTurn(format!("COMPACT-NOW {name}")));
        rig.turn_finished().await.expect("turn succeeds");
        while completed(&rig) < round + 1 {
            rig.wait_for(|msg| {
                matches!(msg, Msg::Agent(env) if matches!(env.payload, AgentEvent::CompactionCompleted { .. }))
            })
            .await;
        }
        rig.daemon.idle(&rig.daemon.agent).await;
        rig.send(Effect::StartTurn(format!("after {name}")));
        rig.turn_finished().await.expect("turn succeeds");
        // The first request after this compaction.
        let first = after_summaries(&llm)
            .into_iter()
            .nth(round)
            .expect("a request after the compaction");
        // The engine's summary (the prepare request, a steer of the same
        // run, is there too unless it landed after this request).
        assert!(
            first.user().contains("[Context compacted]"),
            "{}",
            first.user()
        );
        // The run's own rows after the summary: `compact_ready`'s answer is
        // there (a steer that came meanwhile may follow it).
        let summary = first
            .messages
            .iter()
            .position(|m| matches!(m, Message::User(u) if u.text_content().starts_with("[Context compacted]")))
            .expect("the summary");
        assert!(
            first.messages[summary..]
                .iter()
                .any(|m| matches!(m, Message::ToolResults { results, .. }
                if results.iter().any(|r| r.tool_use_id == "c1" && r.text_content() == answer))),
            "{:?}",
            first.messages
        );
        assert_eq!(ours(&first.messages), Vec::<String>::new());
        // And the next turn's: nothing landed after the compaction either.
        let next = request_for(&llm, &format!("after {name}"));
        assert_eq!(ours(&next.messages), Vec::<String>::new(), "after {name}");
        let all = format!("{:?}", next.messages);
        assert!(
            !all.contains("Your context was compacted") && !all.contains("You still hold"),
            "{all}"
        );
        assert!(next.system().contains(&compaction_persona(true, false)));
    }
    assert_eq!(completed(&rig), 3);
    rig.quit().await;
}

/// How many compactions the client saw complete.
fn completed(rig: &Attached) -> usize {
    rig.events()
        .iter()
        .filter(|e| matches!(e, AgentEvent::CompactionCompleted { .. }))
        .count()
}

/// The engine's own compactions (here at its threshold in `auto` mode;
/// `/compact` asks the same engine call) add nothing of ours either: after
/// one and after three, the System rows of the agent's request are the
/// instructions only; the engine's summary is what
/// says that a compaction happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_s_own_compactions_add_nothing_of_ours_either() {
    use meerkat_core::Message;
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if is_summary_call(messages) {
            return Step::Text("SUMMARY of the work");
        }
        Step::TextUsage("ok", 60_000)
    }));
    let llm = ScriptedLlmClient::new(vec![step; 80]);
    let setup = Setup::args(&[
        "--set",
        "auto.compact=auto",
        "--set",
        "auto.compact_auto_percent=5",
        "--set",
        "auto.compact_warn_percent=5",
    ]);
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    let mut seen = Vec::new();
    for i in 0..10 {
        rig.send(Effect::StartTurn(format!("turn {i}")));
        rig.turn_finished().await.expect("turn succeeds");
        if completed(&rig) > seen.len() {
            seen.push(i);
        }
    }
    assert!(completed(&rig) >= 3, "{seen:?}");
    let firsts = after_summaries(&llm);
    assert!(firsts.len() >= 3);
    for first in &firsts {
        assert!(first.user().contains("[Context compacted]"));
        assert_eq!(ours(&first.messages), Vec::<String>::new());
    }
    let last = llm.recorded().last().unwrap().clone();
    assert_eq!(ours(&last.messages), Vec::<String>::new());
    assert!(
        !format!("{:?}", last.messages).contains("Your context was compacted"),
        "{:?}",
        last.messages
    );
    rig.quit().await;
}

/// With semantic memory off (its index cannot be opened), `memory_search`
/// is named nowhere: not in the instructions (a conversation an earlier
/// daemon seated with memory on is brought to the memory-off text) and
/// not in `compact_ready`'s answer, which still says to carry on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_semantic_memory_off_memory_search_is_not_mentioned() {
    use meerkat_core::Message;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let mut rig = rig(&llm, &ws, "warn", 900_000).await;
    turns(&mut rig, 1).await;
    rig.quit().await;
    let index = common::realm_of(&ws.root).join("memory");
    assert!(index.is_dir(), "{}", index.display());
    std::fs::remove_dir_all(&index).unwrap();
    std::fs::write(&index, "not an index").unwrap();

    let step = Step::Dynamic(Arc::new(|messages: &[Message]| {
        if common::answers(messages, Some("c1")) {
            return Step::Text("continued");
        }
        if common::run_inputs(messages).contains("COMPACT-NOW") {
            return Step::ToolUsage {
                id: "c1",
                name: "compact_ready",
                args: json!({}),
                input: 300_000,
            };
        }
        Step::Text("ok")
    }));
    let llm = ScriptedLlmClient::new(vec![step; 20]);
    let mut setup = Setup::args(&["--set", "auto.compact=warn"]);
    setup.client_args = vec!["-c".to_string()];
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.send(Effect::StartTurn("COMPACT-NOW".into()));
    rig.turn_finished().await.expect("turn succeeds");
    let request = request_for(&llm, "COMPACT-NOW");
    assert!(
        !request.tools.iter().any(|tool| tool == "memory_search"),
        "{:?}",
        request.tools
    );
    let system = request.system();
    assert!(
        system.contains(&compaction_persona(false, false)),
        "{system}"
    );
    assert!(!system.contains("memory_search"), "{system}");
    let answer = common::tool_text(&llm.recorded().last().unwrap().messages, "c1");
    assert_eq!(answer, REQUESTED);
    rig.quit().await;
}
