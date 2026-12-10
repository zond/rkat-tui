//! What an agent's model requests pay for tool definitions, by family
//! (`docs/evidence.md`, "Deferrable tools" and "Search and reveal"): every
//! declared definition rides on every request. The engine's deferred tool
//! catalog never engages for the daemon's members (lukacf/meerkat#2180:
//! the mob operator tools and `memory_search` report no exact catalog, so
//! the session's catalog is inexact and stays inline). So rkat-tui hides
//! the schedule tools and the agent mob tools (the tools not offered are
//! never declared) until a `tool_search` reveals them
//! (`src/daemon/deferral`). The measurements are asserted as bounds, so a
//! family that grows, and the engine change that would let tools be
//! deferred natively (lukacf/meerkat#2180), both show here.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace};
use rig::Attached;
use rkat_tui::ui::Effect;
use tokio::sync::Notify;

/// A fresh conversation's request carries the direct tools and the search
/// tool: 35,474 bytes on Meerkat 0.9.21, 27,921 with the engine's tools
/// in our words and the member-scoped mob tools nothing can use denied
/// (`daemon::tool_texts`; `skill_read` adds 373 bytes, `compact_ready`
/// 197): no schedule tool and none of the agent mob tools (neither
/// `delegate` nor `fork_off` is offered); what is hidden (the eight
/// schedule tools, 20 mob tools, 81,475 bytes) `/context` reports as
/// hidden. Its session's catalog is inexact, so the engine
/// defers nothing itself and its catalog control tools are absent. An
/// `assign` helper's request carries neither hidden family nor the search
/// tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_s_request_carries_every_tool_definition() {
    let ws = Workspace::new();
    let answer = Arc::new(Notify::new());
    let llm = ScriptedLlmClient::new(vec![assigning(&answer); 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("hello".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "ok");
    answer.notify_one();
    common::until(|| common::parent_told(&llm, "say hi", "h1")).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    let recorded = llm.recorded();
    let main = &recorded[0];
    let bytes = main.tool_bytes();
    let total = main.total_tool_bytes();
    let report = format!("{total} bytes: {bytes:?}");
    for family in [
        "builtin",
        "catalog",
        "comms",
        "compaction",
        "files",
        "memory",
        "mob",
        "notes",
        "skills",
        "view",
        "watch",
        "web",
    ] {
        assert!(bytes.contains_key(family), "{family} missing: {report}");
    }
    // The search tool, small; the engine's own control tools absent.
    assert_eq!(main.tools_of("catalog"), ["tool_search"], "{report}");
    assert!(bytes["catalog"] < 1_500, "{report}");
    // Hidden: no schedule tool and no agent mob tool (the mob operator
    // tools stay, the engine mounts them); `delegate` is withdrawn, and
    // `assign` is rkat-tui's own.
    assert!(!bytes.contains_key("schedule"), "{report}");
    let deferral = rig.daemon.deferral();
    let declared_hidden: Vec<_> = main
        .tools
        .iter()
        .filter(|name| deferral.deferrable.contains(name))
        .collect();
    assert!(declared_hidden.is_empty(), "{declared_hidden:?}: {report}");
    // The engine's helper tools rkat-tui does not offer are absent:
    // `assign` starts every helper.
    for name in rkat_tui::approval::policy::NOT_OFFERED {
        assert!(
            !main.tools.iter().any(|tool| tool == name),
            "{name}: {report}"
        );
    }
    assert!(main.tools.iter().any(|name| name == "assign"), "{report}");
    assert!(bytes["mob"] < 12_000, "{report}");
    // The engine's comms tools, but `send_request` and `send_response`
    // (withdrawn while a result-less response stopped the requester, up to
    // Meerkat 0.9.16, and messages suffice), `peers` (rkat-tui's `contacts`
    // lists whom the agent can message and what each is) and
    // `reply_to_peer` (`send_message` answers).
    let mut comms = main.tools_of("comms");
    comms.sort();
    assert_eq!(comms, ["contacts", "send_message"], "{report}");
    // 8,977 bytes on 0.9.16 with `contacts` in place of `peers` (9,364
    // with `peers`; above 12,000 with `send_response`), and about 3,700
    // without `reply_to_peer`. 8,358 on 0.9.21: `send_message`'s
    // description gained its attachments and its result's delivery marks.
    // 4,550 with `send_message` in our words (`daemon::tool_texts`).
    assert!(bytes["comms"] < 5_000, "{report}");
    assert_eq!(main.tools_of("comms").len(), 2, "{report}");
    // rkat-tui's own: small, and kept so. The skill tool is one short
    // definition.
    assert_eq!(main.tools_of("skills"), ["skill_read"], "{report}");
    assert!(bytes["skills"] < 500, "{report}");
    // `compact_ready` is direct (not behind `tool_search`) and argument
    // free: 197 bytes on every request, the bounds below raised by 200
    // for it.
    assert_eq!(main.tools_of("compaction"), ["compact_ready"], "{report}");
    assert!(bytes["compaction"] < 250, "{report}");
    // `web_fetch` is direct too (its schema is one string), under 1,000
    // bytes on every request; the bounds below still hold with it.
    assert_eq!(main.tools_of("web"), ["web_fetch"], "{report}");
    assert!(bytes["web"] < 1_000, "{report}");
    // `show_file` is the agents' own, direct, two small arguments.
    assert_eq!(main.tools_of("view"), ["show_file"], "{report}");
    assert!(bytes["view"] < 600, "{report}");
    assert!(
        bytes["files"] + bytes["notes"] + bytes["watch"] + bytes["skills"] + bytes["compaction"]
            < 10_700,
        "{report}"
    );
    // 29,304 bytes with the shell's job controls (`shell_jobs`,
    // `shell_job_status`, `shell_job_cancel`) and its background sentence,
    // 2026-12-10; 132 more with its `$TMPDIR` clause. The rig's daemon is
    // unconfined: under the sandbox the job controls and the sentence are
    // not sent.
    assert!(total < 29_600, "{report}");
    // What is hidden: the eight schedule tools and 20 mob tools.
    let session = rig.current_session().await;
    let hidden = deferral.hidden(&session);
    let hidden_report = format!("{hidden:?}");
    let of = |family| {
        hidden
            .iter()
            .find(|size| size.family == family)
            .copied()
            .expect(&hidden_report)
    };
    use rkat_tui::daemon::context::ToolFamily;
    assert_eq!(of(ToolFamily::Schedule).tools, 8, "{hidden_report}");
    assert!(of(ToolFamily::Schedule).bytes > 30_000, "{hidden_report}");
    // 20: `fork_off` is not offered; Meerkat 0.9.20 added
    // `mob_member_inbox`, `mob_member_input_cause` and `mob_member_load`.
    assert_eq!(of(ToolFamily::Mob).tools, 20, "{hidden_report}");
    assert!(of(ToolFamily::Mob).bytes > 25_000, "{hidden_report}");
    let hidden_bytes: usize = hidden.iter().map(|size| size.bytes).sum();
    // The persona's hint lines and the search tool cost a small fraction
    // of what they hide.
    let hints = rkat_tui::daemon::deferral::PERSONA.len() + bytes["catalog"];
    assert!(hints * 20 < hidden_bytes, "{hints} vs {hidden_bytes}");
    eprintln!(
        "fresh request {total} bytes, hidden {hidden_bytes} bytes, hints {hints} bytes: {report}"
    );
    // `/context` reports the same sizes, by family, from the daemon's own
    // read of the session's tool definitions.
    let sizes = common::poll(async || rig.daemon.origins.sizes(&session)).await;
    for size in &sizes {
        assert_eq!(
            bytes.get(size.family.name()),
            Some(&size.bytes),
            "{:?}: {report}",
            size.family
        );
        assert_eq!(
            size.tools,
            main.tools_of(size.family.name()).len(),
            "{report}"
        );
    }
    assert_eq!(sizes.len(), bytes.len(), "{sizes:?}: {report}");
    // Nothing deferred: the session's catalog is inexact.
    let view = rig.daemon.origins.view(&session).await.expect("a view");
    assert!(
        !view.exact_catalog && view.mode == meerkat_core::ToolCatalogMode::Inline,
        "the engine now reports an exact catalog for the daemon's members: \
         schedule and rare mob tools can be deferred (docs/evidence.md, \"Deferrable tools\")"
    );
    // The helper: its own request, without schedule or mob tools and
    // without the search tool.
    let helper = recorded
        .iter()
        .find(|r| common::is_helper(&r.messages, "say hi"))
        .unwrap();
    let helper_bytes = helper.tool_bytes();
    assert!(
        !helper_bytes.contains_key("schedule")
            && !helper_bytes.contains_key("mob")
            && !helper_bytes.contains_key("catalog"),
        "{helper_bytes:?}"
    );
    // A helper has the same comms tools as its parent.
    let mut helper_comms = helper.tools_of("comms");
    helper_comms.sort();
    assert_eq!(
        helper_comms,
        ["contacts", "send_message"],
        "{helper_bytes:?}"
    );
    // A helper reads skills too, and fetches from the web.
    assert_eq!(
        helper.tools_of("skills"),
        ["skill_read"],
        "{helper_bytes:?}"
    );
    assert_eq!(helper.tools_of("web"), ["web_fetch"], "{helper_bytes:?}");
    // A helper never points the user's side pane anywhere.
    assert!(helper.tools_of("view").is_empty(), "{helper_bytes:?}");
    // 17,846 bytes with the engine's tools in our words.
    assert!(helper.total_tool_bytes() < 19_000, "{helper_bytes:?}");
    // The shell for both; its job controls for the agent alone (a helper
    // starts no background job; the rig's daemon is unconfined, and under
    // the sandbox neither has them, `shell_jobs::a_confined_agent_has_no_background_jobs`);
    // `monitor_start`, which Meerkat 0.9.17 offers beside `shell` unless it
    // is denied, for neither (it is in `NOT_OFFERED`, below).
    assert!(rkat_tui::approval::policy::NOT_OFFERED.contains(&"monitor_start"));
    for (who, request) in [("agent", main), ("helper", helper)] {
        assert!(
            request.tools.iter().any(|t| t == "shell"),
            "{who}: {report}"
        );
    }
    for job_tool in rkat_tui::approval::policy::SHELL_JOB_TOOLS {
        assert!(
            main.tools.iter().any(|t| t == job_tool),
            "the agent lacks {job_tool}: {report}"
        );
        assert!(
            !helper.tools.iter().any(|t| t == job_tool),
            "the helper is offered {job_tool}: {helper_bytes:?}"
        );
    }
    // Meerkat 0.9.20's `no_action`: the agent has it (the gate refuses it
    // in a run the user's words reached), a helper does not; neither has
    // `memory_handover` (withheld until lukacf/meerkat#3507) nor the comms
    // tools not offered.
    for name in rkat_tui::approval::policy::HELPER_WITHHELD {
        assert!(main.tools.iter().any(|t| t == name), "{name}: {report}");
        assert!(
            !helper.tools.iter().any(|t| t == name),
            "{name}: {helper_bytes:?}"
        );
    }
    assert_eq!(main.tools_of("memory"), ["memory_search"], "{report}");
    for (who, request) in [("agent", main), ("helper", helper)] {
        for withheld in rkat_tui::approval::policy::NOT_OFFERED
            .into_iter()
            .chain(rkat_tui::approval::policy::NOT_OFFERED_UNTIL_3507)
        {
            assert!(
                !request.tools.iter().any(|t| t == withheld),
                "{who} is offered {withheld}: {report}"
            );
        }
    }
    eprintln!("helper request {} bytes", helper.total_tool_bytes());
    rig.quit().await;
}

/// Every schema node of `value` without a `type` (by path), the form
/// Vertex AI's function declarations refuse; a `$ref` or `$defs` counts too.
fn untyped(value: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    // A boolean where a schema stands (`true`: any value): valid JSON
    // Schema, but LiteLLM's converter for Gemini fails the request on it.
    if value.is_boolean() {
        out.push(format!("{path}: boolean schema"));
    }
    let serde_json::Value::Object(obj) = value else {
        return;
    };
    if obj.contains_key("$ref") || obj.contains_key("$defs") || obj.contains_key("definitions") {
        out.push(format!("{path}: $ref/$defs"));
    }
    if obj.contains_key("oneOf") {
        out.push(format!("{path}: oneOf"));
    }
    // A union's members carry the types; a node that admits any value
    // (annotations only) has none that fits.
    let exempt = obj.contains_key("anyOf") || rkat_tui::daemon::schema_compat::unconstrained(obj);
    if !obj.get("type").is_some_and(serde_json::Value::is_string) && !exempt {
        out.push(path.to_string());
    }
    if let Some(serde_json::Value::Object(properties)) = obj.get("properties") {
        for (name, schema) in properties {
            untyped(schema, &format!("{path}.{name}"), out);
        }
    }
    if let Some(items) = obj.get("items") {
        untyped(items, &format!("{path}[]"), out);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(serde_json::Value::Array(members)) = obj.get(key) {
            for (n, member) in members.iter().enumerate() {
                untyped(member, &format!("{path}|{n}"), out);
            }
        }
    }
}

/// The agent's step in these tests: "one" to a first message that does
/// not ask for a helper, an `assign` of `h1` (task "say hi") to one that
/// does or to "hello", "ok" after it, "noted" to the note that it
/// finished; the helper answers "helper done" once `answer` is notified.
/// The tests notify it after the agent's turn ended "ok": a helper that
/// answered at once could finish before the agent's call after the
/// `assign`, and its note then joined that turn, which ended "noted" (seen
/// on a host as slow as the hosted runner).
fn assigning(answer: &Arc<Notify>) -> Step {
    let answer = Arc::clone(answer);
    Step::Dynamic(Arc::new(move |messages: &[meerkat_core::Message]| {
        if common::is_helper(messages, "say hi") {
            return common::script::hold(&answer, Step::Text("helper done"));
        }
        if common::told_finished(messages) {
            return Step::Text("noted");
        }
        if common::after(messages, "a1") {
            return Step::Text("ok");
        }
        let users = common::user_texts(messages);
        match users.last().map(String::as_str) {
            Some("first") => Step::Text("one"),
            _ => common::assign("a1", "h1", "say hi"),
        }
    }))
}

/// Every tool definition an agent's request carries, with the hidden
/// families revealed, and an `assign` helper's, has a `type` on every
/// constrained schema node (a union's on its members; a node that admits
/// any value has none), no boolean standing for a schema, and no `$ref` or
/// `oneOf`: a Gemini model behind an OpenAI-compatible
/// proxy (LiteLLM to Vertex AI) refused `task_list`'s `status` (an optional
/// enum the engine's schema left without a type) and no request ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_requested_tool_schema_has_a_type_everywhere() {
    let ws = Workspace::new();
    let answer = Arc::new(Notify::new());
    let llm = ScriptedLlmClient::new(vec![assigning(&answer); 12]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("first".into()));
    rig.turn_finished().await.unwrap();
    let deferral = rig.daemon.deferral();
    let hidden: Vec<String> = deferral
        .deferrable
        .all()
        .iter()
        .map(|def| def.name.to_string())
        .collect();
    let hidden: Vec<&str> = hidden.iter().map(String::as_str).collect();
    rig.daemon.reveal(&rig.daemon.session, &hidden).await;
    rig.send(Effect::StartTurn("start a helper".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "ok");
    answer.notify_one();
    common::until(|| common::parent_told(&llm, "say hi", "h1")).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    let recorded = llm.recorded();
    assert!(
        recorded
            .iter()
            .any(|r| common::is_helper(&r.messages, "say hi")),
        "the helper's request is checked too"
    );
    let mut missing = Vec::new();
    for (n, request) in recorded.iter().enumerate() {
        for def in &request.defs {
            untyped(
                &def.input_schema,
                &format!("request {n} {}", def.name),
                &mut missing,
            );
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
    let revealed = &recorded[1];
    for name in &hidden {
        assert!(
            revealed.tools.iter().any(|t| t == name),
            "{name} not revealed"
        );
    }
    let task_list = recorded[0]
        .defs
        .iter()
        .find(|def| def.name.as_str() == "task_list")
        .expect("task_list is requested");
    assert_eq!(
        task_list.input_schema["properties"]["status"]["type"], "string",
        "{}",
        task_list.input_schema
    );
    rig.quit().await;
}

/// A helper that may start helpers of its own (`helpers.max_depth` above
/// 1) carries the engine's agent mob tools in every request: rkat-tui's
/// deferral (`tool_search`) is the agents' only. Measured on Meerkat
/// 0.9.21 (`docs/evidence.md`, "The engine's tool texts in our words"):
/// such a helper's request was 64,256 bytes of tool definitions, 40,162
/// of them the mob family (the 20 agent mob tools and the 9 member-scoped
/// ones), before the member-scoped tools nothing here can use were denied
/// and the engine's texts were sent in our words; after, 55,136 (37,290),
/// and an agent's 27,921. When the deferral reaches these helpers this
/// fails and the bound moves down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_that_may_nest_carries_the_mob_tools_inline() {
    let ws = Workspace::new();
    let answer = Arc::new(Notify::new());
    let llm = ScriptedLlmClient::new(vec![assigning(&answer); 12]);
    let setup = rig::Setup::args(&["--set", "helpers.max_depth=2"]);
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.send(Effect::StartTurn("hello".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "ok");
    answer.notify_one();
    common::until(|| common::parent_told(&llm, "say hi", "h1")).await;
    rig.daemon.idle(&rig.daemon.agent).await;
    let recorded = llm.recorded();
    let helper = recorded
        .iter()
        .find(|r| common::is_helper(&r.messages, "say hi"))
        .unwrap();
    let bytes = helper.tool_bytes();
    let report = format!("{} bytes: {bytes:?}", helper.total_tool_bytes());
    assert!(helper.tools.iter().any(|t| t == "mob_create"), "{report}");
    assert!(helper.tools.iter().any(|t| t == "assign"), "{report}");
    assert!(!helper.tools.iter().any(|t| t == "tool_search"), "{report}");
    for name in rkat_tui::approval::policy::NOT_OFFERED {
        assert!(!helper.tools.iter().any(|t| t == name), "{name}: {report}");
    }
    assert!(bytes["mob"] > 25_000, "{report}");
    eprintln!(
        "nesting helper {report}; agent {} bytes",
        recorded[0].total_tool_bytes()
    );
    rig.quit().await;
}
