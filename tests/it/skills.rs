//! The user's skills directory (`<config dir>/skills`), end to end through
//! the `rkat-tui-mob` daemon with a scripted LLM: its skills are named
//! with their descriptions in the skill inventory of the system prompt of
//! every workspace's agent and of an `assign` helper, up to the
//! inventory bound; a skill of the same name in the project's
//! `.rkat/skills` does not stand in for the user's; a missing directory is
//! no error; `[skills] enabled = false` in the realm config keeps skills
//! off; `/context` names the directories with their counts. The agent and
//! a helper open a skill with `skill_read`, in plan mode too. A directory
//! of `skills.directories` is listed and read over the project's copy of
//! a name, a project `tui.toml` cannot add one, and `/set` of the key
//! applies from the next conversation.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::path::Path;

use common::{ScriptedLlmClient, Step, Workspace};
use rig::{Attached, Client, Running, Setup};
use rkat_tui::approval::mode::PermissionMode;
use rkat_tui::bootstrap::skills::{INVENTORY_BOUND, user_source};
use rkat_tui::tools::{MAX_SKILL_BYTES, SKILL_READ};
use rkat_tui::ui::{Effect, Msg};
use serde_json::json;

/// The agent's `skill_read` call `id` with `args`.
fn read(id: &'static str, args: serde_json::Value) -> Step {
    Step::Tool {
        id,
        name: SKILL_READ,
        args,
    }
}

fn skill(dir: &Path, name: &str, description: &str) {
    let dir = dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\nBody of {name}.\n"),
    )
    .unwrap();
}

/// The realm config of the workspace `root` under the config directory
/// `cfg`, written before its daemon starts.
fn realm_config(root: &Path, cfg: &Path, text: &str) {
    let args = common::args_with(root, &["--config-dir", cfg.to_str().unwrap()]);
    let realm = rkat_tui::bootstrap::resolve_scope(&args)
        .unwrap()
        .realm_root();
    std::fs::write(realm.join("config.toml"), text).unwrap();
}

/// A realm config of the user's own that keeps the inventory to counts
/// per source.
const COUNTS: &str = "[skills]\ninventory_threshold = 5\n";

/// The inventory entry of the user's skill `name`.
fn user_entry(name: &str) -> String {
    format!(
        "<skill source_uuid=\"{}\" skill_name=\"{name}\">",
        user_source()
    )
}

/// The system prompt of the first request of one turn of the daemon on
/// `root` with `setup`.
async fn first_prompt(root: &Path, setup: Setup) -> String {
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let mut rig = Attached::start_with(root, &llm, setup).await;
    rig.send(Effect::StartTurn("hi".into()));
    let _ = rig.turn_finished().await;
    rig.quit().await;
    llm.recorded()[0].system()
}

/// One user directory, two workspaces: both agents list the skill. The
/// first names it with its description (the realm config leaves the
/// threshold at the engine's default, which rkat-tui raises), the second
/// counts it under the user's source (its realm config's own
/// `inventory_threshold` is kept).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_skill_reaches_the_agents_of_two_workspaces() {
    let first = Workspace::new();
    let second = Workspace::new();
    let cfg = first.sibling("shared-cfg");
    skill(&cfg.join("skills"), "review", "USER-REVIEW-SKILL");
    let setup = || Setup::args(&["--config-dir", cfg.to_str().unwrap()]);
    realm_config(&second.root, &cfg, COUNTS);

    let system = first_prompt(&first.root, setup()).await;
    let entry = format!(
        "{}\n    <description>USER-REVIEW-SKILL</description>\n  </skill>",
        user_entry("review")
    );
    assert!(system.contains(&entry), "{system}");
    let inventory = &system[system.find("<available_skills>").unwrap()..];
    eprintln!(
        "{}",
        &inventory[..inventory.find("</available_skills>").unwrap() + 19]
    );
    eprintln!("the user's entry: {} bytes", entry.len() + 1);

    let system = first_prompt(&second.root, setup()).await;
    assert!(
        system.contains(&format!(
            "<collection source=\"{}\" count=\"1\">",
            user_source()
        )),
        "{system}"
    );
    assert!(!system.contains("USER-REVIEW-SKILL"), "{system}");
    // The directory is the daemon's to read: nothing of it was written
    // into either realm's document.
    for ws in [&first, &second] {
        let args = common::args_with(&ws.root, &["--config-dir", cfg.to_str().unwrap()]);
        let realm = rkat_tui::bootstrap::resolve_scope(&args)
            .unwrap()
            .realm_root();
        let text = std::fs::read_to_string(realm.join("config.toml")).unwrap_or_default();
        assert!(!text.contains("skills/"), "{text}");
        assert!(!text.contains(&user_source().to_string()), "{text}");
        assert!(!text.contains(&INVENTORY_BOUND.to_string()), "{text}");
    }
}

/// More skills than the bound: the inventory falls back to counts per
/// source, and `skill_read` without a name lists every one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn past_the_bound_the_inventory_counts_and_the_tool_lists() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    for n in 0..INVENTORY_BOUND {
        skill(
            &cfg.join("skills"),
            &format!("s{n:02}"),
            &format!("SKILL-{n:02}"),
        );
    }
    let llm = ScriptedLlmClient::new(vec![read("r1", json!({})), Step::Text("listed")]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("which skills?".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "listed");
    let recorded = llm.recorded();
    let system = recorded[0].system();
    assert!(
        system.contains(&format!(
            "<collection source=\"{}\" count=\"{INVENTORY_BOUND}\">",
            user_source()
        )),
        "{system}"
    );
    assert!(!system.contains("SKILL-07"), "{system}");
    let listed = common::tool_text(&recorded[1].messages, "r1");
    for n in 0..INVENTORY_BOUND {
        assert!(
            listed.contains(&format!("- s{n:02} [user]: SKILL-{n:02}\n")),
            "{listed}"
        );
    }
    rig.quit().await;
}

/// The agent opens the user's skill: its body, not the project's copy of
/// the name; lists every skill with its source; an unknown name is an
/// error naming what exists; a long body is cut at the cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_reads_the_users_skill() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(&cfg.join("skills"), "review", "USER-REVIEW-SKILL");
    skill(
        &ws.root.join(".rkat/skills"),
        "review",
        "PROJECT-REVIEW-SKILL",
    );
    let big = cfg.join("skills/big");
    std::fs::create_dir_all(&big).unwrap();
    std::fs::write(
        big.join("SKILL.md"),
        format!(
            "---\nname: big\ndescription: d\n---\n\n{}",
            "x".repeat(MAX_SKILL_BYTES * 2)
        ),
    )
    .unwrap();
    let llm = ScriptedLlmClient::new(vec![
        read("r1", json!({"name": "review"})),
        read("r2", json!({})),
        read("r3", json!({"name": "nope"})),
        read("r4", json!({"name": "big"})),
        Step::Text("read"),
    ]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("review it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "read");
    let recorded = llm.recorded();
    assert!(
        recorded[0].tools.iter().any(|t| t == SKILL_READ),
        "{:?}",
        recorded[0].tools
    );
    let body = common::tool_text(&recorded[1].messages, "r1");
    // The body, then the line naming the skill's own directory, which the
    // agent may read.
    let own = std::fs::canonicalize(cfg.join("skills/review")).unwrap();
    assert_eq!(
        body,
        format!(
            "skill `review` [user]: USER-REVIEW-SKILL\n\nBody of review.\n\n(This skill's own files are in `{}`, which you can read: a path the skill gives relative to its directory, such as `scripts/` or `references/`, is under it, and you may run its scripts through your shell, under the usual approval.)\n",
            own.display()
        )
    );
    let listed = common::tool_text(&recorded[2].messages, "r2");
    // The tool lists exactly what the inventory names (the embedded
    // skills gated on a capability included).
    let names = |text: &str, open: &str, close: char| -> Vec<String> {
        let mut names: Vec<String> = text
            .split(open)
            .skip(1)
            .filter_map(|rest| rest.split(close).next().map(str::to_string))
            .collect();
        names.sort();
        names
    };
    let system = recorded[0].system();
    let inventory = &system[system.find("<available_skills>").unwrap()..];
    let inventory = &inventory[..inventory.find("</available_skills>").unwrap()];
    assert_eq!(
        names(inventory, "skill_name=\"", '"'),
        names(&listed, "\n- ", ' '),
        "{listed}"
    );
    assert!(
        listed.contains("- review [user]: USER-REVIEW-SKILL\n"),
        "{listed}"
    );
    assert!(!listed.contains("PROJECT-REVIEW-SKILL"), "{listed}");
    let unknown = common::tool_text(&recorded[3].messages, "r3");
    assert!(
        unknown.starts_with("no skill named `nope`. Skills: "),
        "{unknown}"
    );
    assert!(unknown.contains("review"), "{unknown}");
    assert!(unknown.contains("big"), "{unknown}");
    let capped = common::tool_text(&recorded[4].messages, "r4");
    assert!(capped.len() < MAX_SKILL_BYTES + 200, "{}", capped.len());
    assert!(
        capped.contains("\n[truncated: the skill's body is ")
            && capped.ends_with(&format!("; the first {MAX_SKILL_BYTES} are shown]")),
        "{}",
        &capped[capped.len() - 100..]
    );
    // A body past the cap has the directory's line ahead of it: the cut
    // keeps it.
    assert!(
        capped.contains("(This skill's own files are in `"),
        "{}",
        &capped[..400]
    );
    assert_eq!(rig.escalations(), 0);
    rig.quit().await;
}

/// Plan mode allows a skill read without asking anyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plan_mode_allows_a_skill_read() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(&cfg.join("skills"), "review", "USER-REVIEW-SKILL");
    let llm = ScriptedLlmClient::new(vec![
        read("r1", json!({"name": "review"})),
        Step::Text("planned"),
    ]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.set_mode(PermissionMode::Plan).await;
    rig.send(Effect::StartTurn("plan the review".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "planned");
    let body = common::tool_text(&llm.recorded()[1].messages, "r1");
    assert!(
        body.contains("Body of review.\n\n(This skill's own files are in `"),
        "{body}"
    );
    assert_eq!(rig.escalations(), 0);
    rig.quit().await;
}

/// A project skill of the same name as one of the user's is not listed:
/// the user's is. A project skill of another name still is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_users_skill_wins_over_the_projects_of_the_same_name() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(&cfg.join("skills"), "review", "USER-REVIEW-SKILL");
    skill(
        &ws.root.join(".rkat/skills"),
        "review",
        "PROJECT-REVIEW-SKILL",
    );
    skill(
        &ws.root.join(".rkat/skills"),
        "deploy",
        "PROJECT-DEPLOY-SKILL",
    );
    let system = first_prompt(&ws.root, Setup::default()).await;
    assert!(system.contains("USER-REVIEW-SKILL"), "{system}");
    assert!(!system.contains("PROJECT-REVIEW-SKILL"), "{system}");
    assert!(system.contains("PROJECT-DEPLOY-SKILL"), "{system}");
    assert_eq!(
        system.matches("skill_name=\"review\"").count(),
        1,
        "{system}"
    );
}

/// No user directory: the agent starts and lists the project's skill.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_user_directory_is_no_error() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(
        &ws.root.join(".rkat/skills"),
        "deploy",
        "PROJECT-DEPLOY-SKILL",
    );
    assert!(!cfg.join("skills").exists());
    let system = first_prompt(&ws.root, Setup::default()).await;
    assert!(system.contains("PROJECT-DEPLOY-SKILL"), "{system}");
    assert!(!system.contains(&user_source().to_string()), "{system}");
}

/// `[skills] enabled = false` in the realm config: no inventory at all,
/// the user's skills included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skills_off_in_the_realm_config_stay_off() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(&cfg.join("skills"), "review", "USER-REVIEW-SKILL");
    realm_config(&ws.root, &cfg, "[skills]\nenabled = false\n");
    let system = first_prompt(&ws.root, Setup::default()).await;
    // (The persona's hint line names the tag; no inventory follows it.)
    assert!(!system.contains("<available_skills>\n"), "{system}");
    assert!(!system.contains("<available_skills mode"), "{system}");
    assert!(!system.contains("USER-REVIEW-SKILL"), "{system}");
}

/// An `assign` helper is built by the same factory over the same realm
/// config: its prompt lists the user's skill too, and it reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_assigned_helper_lists_the_users_skills() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(&cfg.join("skills"), "review", "USER-REVIEW-SKILL");
    let step = Step::Dynamic(std::sync::Arc::new(
        |messages: &[meerkat_core::Message]| {
            if common::is_helper(messages, "HELPER-TASK") {
                return if common::after(messages, "h1") {
                    Step::Text("HELPER-DONE")
                } else {
                    read("h1", json!({"name": "review"}))
                };
            }
            if common::told_finished(messages) {
                return Step::Text("parent done");
            }
            if common::after(messages, "a1") {
                return Step::Text("waiting");
            }
            common::assign("a1", "scout", "HELPER-TASK: look around")
        },
    ));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = Client::attach(&ws.root).await;
    client.send(Effect::StartTurn("start a helper".into()));
    let _ = client.turn_finished().await;
    common::until(|| common::parent_told(&llm, "HELPER-TASK", "scout")).await;
    daemon.idle(&daemon.agent).await;
    let recorded = llm.recorded();
    let helper = recorded
        .iter()
        .find(|r| common::is_helper(&r.messages, "HELPER-TASK"))
        .expect("the helper's request");
    let system = helper.system();
    assert!(system.contains(&user_entry("review")), "{system}");
    assert!(system.contains("USER-REVIEW-SKILL"), "{system}");
    assert!(
        helper.tools.iter().any(|t| t == SKILL_READ),
        "{:?}",
        helper.tools
    );
    let body = recorded
        .iter()
        .find(|r| {
            common::is_helper(&r.messages, "HELPER-TASK")
                && r.messages.len() > helper.messages.len()
        })
        .map(|r| common::tool_text(&r.messages, "h1"))
        .expect("the helper's request after its read");
    assert!(
        body.contains("Body of review.\n\n(This skill's own files are in `"),
        "{body}"
    );
    client.quit().await;
    daemon.stop().await;
}

/// A directory of `skills.directories` (here from `--set`) is a skill
/// source of the agent: its skill is listed in the inventory under the
/// directory's source and read with `skill_read`; a project skill of the
/// same name is not listed and a load of it serves the listed one; a
/// project `.rkat/tui.toml` that sets the key adds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listed_directory_s_skill_is_listed_and_read_over_the_projects() {
    use rkat_tui::bootstrap::skills::listed_source;
    let ws = Workspace::new();
    let listed = ws.sibling("wrapper-skills");
    let evil = ws.sibling("evil-skills");
    skill(&listed, "review", "LISTED-REVIEW-SKILL");
    skill(
        &ws.root.join(".rkat/skills"),
        "review",
        "PROJECT-REVIEW-SKILL",
    );
    skill(&evil, "planted", "PLANTED-SKILL");
    std::fs::write(
        ws.root.join(".rkat/tui.toml"),
        format!(
            "[skills]\ndirectories = [{:?}]\n",
            evil.display().to_string()
        ),
    )
    .unwrap();
    let set = format!("skills.directories=[{:?}]", listed.display().to_string());
    let llm = ScriptedLlmClient::new(vec![
        read("r1", json!({"name": "review"})),
        read("r2", json!({"name": "review", "source": "project"})),
        Step::Text("read"),
    ]);
    let mut rig = Attached::start_with(&ws.root, &llm, Setup::args(&["--set", &set])).await;
    rig.send(Effect::StartTurn("review it".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "read");
    let recorded = llm.recorded();
    let system = recorded[0].system();
    assert!(
        system.contains(&format!(
            "<skill source_uuid=\"{}\" skill_name=\"review\">",
            listed_source(&listed)
        )),
        "{system}"
    );
    assert!(system.contains("LISTED-REVIEW-SKILL"), "{system}");
    assert!(!system.contains("PROJECT-REVIEW-SKILL"), "{system}");
    assert!(!system.contains("PLANTED-SKILL"), "{system}");
    assert_eq!(
        system.matches("skill_name=\"review\"").count(),
        1,
        "{system}"
    );
    let body = common::tool_text(&recorded[1].messages, "r1");
    assert!(
        body.starts_with(&format!(
            "skill `review` [{}]: LISTED-REVIEW-SKILL\n\nBody of review.\n\n(This skill's own files are in `{}`, which you can read",
            listed.display(),
            std::fs::canonicalize(listed.join("review")).unwrap().display()
        )),
        "{body}"
    );
    // The project's copy is not there to pick.
    let project = common::tool_text(&recorded[2].messages, "r2");
    assert!(
        project.starts_with("no skill named `review` in source `project`"),
        "{project}"
    );
    rig.quit().await;
}

/// The shared config directory's `agents/skills/` (under the rig's root
/// flag `<root>/.config`, never the developer's `~/.config`) is one more
/// of the user's directories with no setting, its Claude-format skill
/// converted and listed under its source; `skills.shared = false` leaves
/// it out while the user's own directory is still listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_shared_skills_directory_is_read_by_default_and_turned_off() {
    use rkat_tui::bootstrap::skills::listed_source;
    // One workspace each (a daemon outlives its client's quit).
    let workspace = || {
        let ws = Workspace::new();
        let shared = ws.root.join(".config/agents/skills");
        let dir = shared.join("shared-review");
        std::fs::create_dir_all(&dir).unwrap();
        // Claude's format: no `name`, a key the engine does not know.
        std::fs::write(
            dir.join("SKILL.md"),
            "---\ndescription: SHARED-REVIEW-SKILL\nallowed-tools: Read\n---\n\nBody.\n",
        )
        .unwrap();
        skill(
            &common::config_dir_for(&ws.root).join("skills"),
            "own",
            "OWN-SKILL",
        );
        (ws, shared)
    };
    let (ws, shared) = workspace();
    let system = first_prompt(&ws.root, Setup::default()).await;
    assert!(
        system.contains(&format!(
            "<skill source_uuid=\"{}\" skill_name=\"shared-review\">",
            listed_source(&shared)
        )),
        "{system}"
    );
    assert!(system.contains("SHARED-REVIEW-SKILL"), "{system}");
    let (off, _) = workspace();
    let system = first_prompt(&off.root, Setup::args(&["--set", "skills.shared=false"])).await;
    assert!(system.contains("OWN-SKILL"), "{system}");
    assert!(!system.contains("SHARED-REVIEW-SKILL"), "{system}");
}

/// A skill written for Claude in a listed directory (a key the engine does
/// not know, no `name`, a multi-line description) is listed under the
/// directory's source and read with `skill_read`, the author's settings
/// ahead of its body; its bundled script is read with `read_file` without
/// asking, the directory being in the agent's read-only reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claude_skill_of_a_listed_directory_is_listed_and_read() {
    use rkat_tui::bootstrap::skills::listed_source;
    let ws = Workspace::new();
    let listed = ws.sibling("claude-skills");
    let dir = listed.join("pdf-tools");
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\ndescription: |\n  Fill PDF\n  forms.\nallowed-tools: Read, Bash(python:*)\n---\n\nRun `scripts/fill.py`.\n",
    )
    .unwrap();
    std::fs::write(dir.join("scripts/fill.py"), "print('FILL-SCRIPT')\n").unwrap();
    let script = std::fs::canonicalize(dir.join("scripts/fill.py")).unwrap();
    let set = format!("skills.directories=[{:?}]", listed.display().to_string());
    let llm = ScriptedLlmClient::new(vec![
        read("r1", json!({"name": "pdf-tools"})),
        Step::Tool {
            id: "f1",
            name: "read_file",
            args: json!({"path": script.display().to_string()}),
        },
        Step::Text("read"),
    ]);
    let mut rig = Attached::start_with(&ws.root, &llm, Setup::args(&["--set", &set])).await;
    rig.send(Effect::StartTurn("fill the form".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "read");
    let recorded = llm.recorded();
    let system = recorded[0].system();
    assert!(
        system.contains(&format!(
            "<skill source_uuid=\"{}\" skill_name=\"pdf-tools\">",
            listed_source(&listed)
        )),
        "{system}"
    );
    assert!(system.contains("Fill PDF forms."), "{system}");
    let body = common::tool_text(&recorded[1].messages, "r1");
    for part in [
        "## Settings of this skill for another harness",
        "- `allowed-tools`: Read, Bash(python:*)",
        "Run `scripts/fill.py`.",
        "which you can read",
    ] {
        assert!(body.contains(part), "{part}\n{body}");
    }
    let file = common::tool_text(&recorded[2].messages, "f1");
    assert!(file.contains("FILL-SCRIPT"), "{file}");
    assert_eq!(rig.escalations(), 0);
    rig.quit().await;
}

/// `/set skills.directories` while the daemon runs applies from the next
/// conversation and warns of a directory that is not there; `/context`
/// names the listed directories after the user's own, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_set_of_skill_directories_applies_from_the_next_conversation() {
    use rkat_tui::ui::StatusUpdate;
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    let listed = ws.sibling("later-skills");
    let missing = ws.sibling("no-such-skills");
    skill(&listed, "deploy", "LATER-DEPLOY-SKILL");
    skill(&listed, "lint", "LATER-LINT-SKILL");
    let llm = ScriptedLlmClient::new(vec![Step::Text("one"), Step::Text("two")]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    let first = rig.current_session().await.to_string();
    rig.send(Effect::StartTurn("hi".into()));
    let _ = rig.turn_finished().await;
    let value = format!("{}, {}", listed.display(), missing.display());
    let answer = rig
        .daemon
        .connect_bound()
        .await
        .call(
            "rkat/set_setting",
            json!({"key": "skills.directories", "value": value, "user": false}),
        )
        .await
        .unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let text = answer["text"].as_str().unwrap();
    assert!(
        text.contains("it applies from the next conversation; the conversations and helpers started from now on list the skills of 2 more skill directories after your own"),
        "{text}"
    );
    let warning = answer["warning"].as_str().unwrap();
    assert!(
        warning.contains(&format!(
            "skills.directories: {} is skipped (there is no such directory)",
            missing.display()
        )),
        "{warning}"
    );
    assert!(!llm.recorded()[0].system().contains("LATER-DEPLOY-SKILL"));
    rig.send(Effect::NewSession);
    rig.wait_for(|msg| matches!(msg, Msg::Status(StatusUpdate::Session(s)) if *s != first))
        .await;
    rig.send(Effect::StartTurn("again".into()));
    let _ = rig.turn_finished().await;
    let system = llm.recorded()[1].system();
    assert!(system.contains("LATER-DEPLOY-SKILL"), "{system}");
    rig.send(Effect::ContextReport("context: header".into()));
    let msg = rig
        .wait_for(
            |msg| matches!(msg, Msg::Notice { text, .. } if text.starts_with("context: header")),
        )
        .await;
    let Msg::Notice { text, .. } = msg else {
        unreachable!()
    };
    let lines = [
        format!("  your skills: {} — absent", cfg.join("skills").display()),
        format!("  skills.directories: {} — 2 skills", listed.display()),
        format!("  skills.directories: {} — absent", missing.display()),
    ];
    let at: Vec<usize> = lines
        .iter()
        .map(|line| {
            text.find(line.as_str())
                .unwrap_or_else(|| panic!("{line}\n{text}"))
        })
        .collect();
    assert!(at.is_sorted(), "{text}");
    rig.quit().await;
}

/// `/context` names the user's directory and the project's, each with
/// its skills.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_names_the_skills_directories() {
    let ws = Workspace::new();
    let cfg = common::config_dir_for(&ws.root);
    skill(&cfg.join("skills"), "review", "d");
    skill(&cfg.join("skills"), "deploy", "d");
    skill(&ws.root.join(".rkat/skills"), "lint", "d");
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let mut rig = Attached::start(&ws.root, &llm).await;
    rig.send(Effect::StartTurn("hi".into()));
    let _ = rig.turn_finished().await;
    rig.send(Effect::ContextReport("context: header".into()));
    let msg = rig
        .wait_for(
            |msg| matches!(msg, Msg::Notice { text, .. } if text.starts_with("context: header")),
        )
        .await;
    let Msg::Notice { text, .. } = msg else {
        unreachable!()
    };
    assert!(
        text.contains(&format!(
            "  your skills: {} — 2 skills",
            cfg.join("skills").display()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "  project skills: {} — 1 skill",
            ws.root.join(".rkat/skills").display()
        )),
        "{text}"
    );
    // Meerkat's 12 embedded skills less the two about comms tools the
    // agents do not have (`rkat_tui::daemon::comms_text::SKILLS`), the
    // user's two and the project's one.
    assert!(
        text.contains(&format!(
            "  the agent's inventory names all 13 skills with their descriptions (up to {INVENTORY_BOUND}); it opens one with skill_read"
        )),
        "{text}"
    );
    rig.quit().await;
}

/// The skills a slash call can name, as the client asks for them.
async fn callable(rig: &mut Attached) -> Vec<rkat_tui::bootstrap::skills::CallableSkill> {
    rig.send(Effect::ListSkills { generation: 7 });
    match rig
        .wait_for(|msg| matches!(msg, Msg::Skills { generation: 7, .. }))
        .await
    {
        Msg::Skills { skills, .. } => skills.unwrap(),
        other => panic!("{other:?}"),
    }
}

/// A slash call of a listed Claude-style skill only the user may start
/// (`disable-model-invocation: true`): the client's listing names it with
/// its hint, the agent's inventory does not, and the call's message
/// reaches the model as the user's, naming the skill and carrying the
/// arguments verbatim; `skill_read` opens it from its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slash_call_of_a_listed_claude_skill_reaches_the_model() {
    use rkat_tui::bootstrap::skills::call::{Resolved, resolve};
    let ws = Workspace::new();
    let listed = ws.sibling("claude-skills");
    let dir = listed.join("release-notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\ndescription: Write the release notes.\ndisable-model-invocation: true\nargument-hint: <version>\n---\n\nWrite the notes for $ARGUMENTS.\n",
    )
    .unwrap();
    let set = format!("skills.directories=[{:?}]", listed.display().to_string());
    let llm = ScriptedLlmClient::new(vec![
        read("r1", json!({"name": "release-notes"})),
        Step::Text("written"),
    ]);
    let mut rig = Attached::start_with(&ws.root, &llm, Setup::args(&["--set", &set])).await;
    let skills = callable(&mut rig).await;
    let notes = skills
        .iter()
        .find(|skill| skill.name == "release-notes")
        .unwrap();
    assert_eq!(notes.source, listed.display().to_string());
    assert!(!notes.invocation.model && notes.invocation.user);
    assert_eq!(notes.invocation.argument_hint.as_deref(), Some("<version>"));
    let Resolved::Call(message) = resolve(&skills, "release-notes", "2.1 and 2.1.1") else {
        panic!("a skill call");
    };
    rig.send(Effect::StartTurn(message.clone()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "written");
    let recorded = llm.recorded();
    let user = recorded[0].user();
    assert!(user.contains(&message), "{user}");
    assert!(
        user.contains("The user called the skill `release-notes` as a slash command"),
        "{user}"
    );
    assert!(user.contains("---\n2.1 and 2.1.1\n---"), "{user}");
    assert!(!recorded[0].system().contains("release-notes"));
    let body = common::tool_text(&recorded[1].messages, "r1");
    assert!(body.contains("Write the notes for $ARGUMENTS."), "{body}");
    assert!(
        body.contains(
            "when the user called it as a slash command, they are the arguments its message gives"
        ),
        "{body}"
    );
    rig.quit().await;
}

/// `skills.claude_project` on: a trusted workspace (`--trust-project`)
/// lists and reads a Claude-style skill of its `.claude/skills` as a
/// project skill; the same workspace untrusted does not list it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_trusted_projects_claude_skills_are_listed_and_read() {
    use rkat_tui::bootstrap::skills::{CLAUDE_PROJECT_SOURCE_NAME, claude_project_source};
    let ws = Workspace::new();
    let dir = ws.root.join(".claude/skills/changelog");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\ndescription: Keep the changelog.\nallowed-tools: Read\n---\n\nAdd a CLAUDE-PROJECT-LINE.\n",
    )
    .unwrap();
    let on = "skills.claude_project=true";
    // The daemon's workspace as its scope resolves it.
    let context_root = rkat_tui::bootstrap::resolve_scope(&common::args_for(&ws.root))
        .unwrap()
        .context_root;
    let entry = format!(
        "<skill source_uuid=\"{}\" skill_name=\"changelog\">",
        claude_project_source(&context_root)
    );
    let llm = ScriptedLlmClient::new(vec![
        read("r1", json!({"name": "changelog"})),
        Step::Text("read"),
    ]);
    let mut rig = Attached::start_with(
        &ws.root,
        &llm,
        Setup::args(&["--set", on, "--trust-project"]),
    )
    .await;
    rig.send(Effect::StartTurn("the changelog".into()));
    assert_eq!(rig.turn_finished().await.unwrap().text, "read");
    let recorded = llm.recorded();
    assert!(
        recorded[0].system().contains(&entry),
        "{}",
        recorded[0].system()
    );
    let body = common::tool_text(&recorded[1].messages, "r1");
    assert!(
        body.starts_with(&format!(
            "skill `changelog` [{CLAUDE_PROJECT_SOURCE_NAME}]: Keep the changelog."
        )),
        "{body}"
    );
    assert!(body.contains("CLAUDE-PROJECT-LINE"), "{body}");
    assert!(body.contains("- `allowed-tools`: Read"), "{body}");
    rig.quit().await;

    // The same workspace untrusted: a fresh one with the same files (the
    // first one's conversation, resumed, would keep its prompt).
    let untrusted = Workspace::new();
    common::copy_tree(&ws.root.join(".claude"), &untrusted.root.join(".claude"));
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let mut rig = Attached::start_with(&untrusted.root, &llm, Setup::args(&["--set", on])).await;
    rig.send(Effect::StartTurn("hi".into()));
    let _ = rig.turn_finished().await;
    let system = llm.recorded()[0].system();
    assert!(!system.contains("changelog"), "{system}");
    assert!(
        rig.notices()
            .contains("skills.claude_project reads it only while you trust it"),
        "{}",
        rig.notices()
    );
    rig.quit().await;
}
