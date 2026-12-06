//! The limits on the agents' commands (`[limits]`), end to end: the real
//! `rkat-tui-mob` raises its own out-of-memory score at start (and leaves
//! it with `off`), a command an agent runs inherits the score, a client
//! that cannot use a systemd scope still starts the daemon and says why,
//! and, where a systemd user manager is reachable, a daemon started in its
//! scope runs under the scope's memory limit and the scope ends with it.
//!
//! No test here needs root or a systemd session: the one that makes a
//! real scope probes the host first and prints `SKIPPED:` without one.
//! The rig's in-process daemons never raise a score (only the binary's
//! entry does), so the test runner's own score is never touched; the test
//! that raises one does it in a rerun of itself, a process of its own.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{ScriptedLlmClient, Step, Workspace, tool_text};
use rig::{Attached, Client, Setup};
use rkat_tui::cli::AttachTarget;
use rkat_tui::client::launch::{self, Launch};
use rkat_tui::client::scope::{Facts, ScopePlan, decide};
use rkat_tui::config::limits::Limits;
use rkat_tui::ui::{Effect, Msg, NoticeLevel};
use serde_json::json;

/// The out-of-memory score of `pid` (`self`: this process).
fn score_of(pid: &str) -> i64 {
    std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// The user's `tui.toml` of the workspace `root` with an endpoint the
/// daemon never calls (a real daemon needs one with a key).
fn fake_endpoint(root: &Path) {
    let cfg = common::config_dir_for(root);
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("tui.toml"),
        "[endpoints.fake]\ndialect = \"anthropic\"\nbase_url = \"http://127.0.0.1:9\"\napi_key_env = \"HOME\"\n",
    )
    .unwrap();
}

/// The real daemon writes `limits.oom_score_adj` (500 by default) into
/// its own score at start, unless its score is higher already; with
/// `off` it keeps the score it inherited.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_raises_its_out_of_memory_score_and_off_leaves_it() {
    let own = score_of("self");
    for (extra, want) in [
        (Vec::new(), own.max(500)),
        (vec!["--set", "limits.oom_score_adj=800"], own.max(800)),
        (vec!["--set", "limits.oom_score_adj=off"], own),
    ] {
        let ws = Workspace::new();
        let args = common::args_with(&ws.root, &extra);
        let file = common::endpoint_file_for(&ws.root);
        let daemon =
            common::process_daemon(&common::config_dir_for(&ws.root), &args, &ws.root, &file).await;
        let pid = daemon.id().unwrap().to_string();
        assert_eq!(score_of(&pid), want, "{extra:?}");
        drop(daemon);
    }
    // The test process's own score is as it was.
    assert_eq!(score_of("self"), own);
}

/// Set in the rerun of [`a_command_the_agent_runs_inherits_the_daemons_score`].
const RAISED: &str = "RKAT_TUI_TEST_RAISED_SCORE";

/// A shell command the agent runs (here unconfined, the rig's default:
/// the confined shell's `/proc` is the sandbox's own) reads the score the
/// daemon's start wrote. The rerun of the test, a process of its own,
/// takes the daemon's start step on itself (the rig's daemon runs in the
/// test's process) and then runs the agent's command.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_the_agent_runs_inherits_the_daemons_score() {
    if common::reran_with(
        "limits::a_command_the_agent_runs_inherits_the_daemons_score",
        RAISED,
        "1",
    ) {
        return;
    }
    let target: u64 = 700;
    if score_of("self") >= 700 {
        println!(
            "SKIPPED: this process's score is {} already, at or above {target}",
            score_of("self")
        );
        return;
    }
    let raised = rkat_tui::daemon::limits::raise_oom_score(Some(target)).unwrap();
    assert_eq!(raised.map(|(_, to)| to), Some(target));
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "sh",
            name: "shell",
            args: json!({ "command": "echo SCORE=$(cat /proc/self/oom_score_adj)" }),
        },
        Step::Text("done"),
    ]);
    let mut rig = Attached::start_with(&ws.root, &llm, Setup::default()).await;
    rig.send(Effect::StartTurn("run it".into()));
    let _ = rig.turn_finished().await;
    let output = tool_text(&llm.requests()[1], "sh");
    assert!(output.contains(&format!("SCORE={target}")), "{output}");
    rig.quit().await;
}

/// The daemon watches the kernel's kill counter (here a file the test
/// writes in place of its cgroup's `memory.events`): when it rises, every
/// agent's client is told once, at warning level, with the limit; two
/// kills a moment apart are one notice. The agent with a run open reads
/// the note at its next request, after the slow call; the idle agent gets
/// none (no run of it starts, its conversation holds no note).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_memory_kill_is_told_to_the_clients_and_to_a_working_agent() {
    use rkat_tui::daemon::oom::{Counter, LIMIT_NOTE_OPENING};
    use rkat_tui::daemon::protocol::AgentChoice;
    let ws = Workspace::new();
    let counter_dir = tempfile::tempdir().unwrap();
    let events = counter_dir.path().join("memory.events");
    let write_kills = |kills: u32| {
        std::fs::write(
            &events,
            format!("low 0\nhigh 0\nmax 4\noom {kills}\noom_kill {kills}\n"),
        )
        .unwrap();
    };
    write_kills(0);
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "sh",
            name: "shell",
            args: json!({ "command": "sleep 3; echo SLEPT" }),
        },
        Step::Text("done"),
    ]);
    let setup = Setup {
        oom_watch: Some((
            Counter::Cgroup {
                events: events.clone(),
                limit: 2 << 30,
            },
            Duration::from_millis(100),
        )),
        ..Setup::default()
    };
    let args = setup.command_line(&ws.root);
    let daemon = rig::Running::start_with(&args, setup.options(&ws.root, &llm)).await;
    let mut working = Client::attach(&ws.root).await;
    let mut idle = Client::attach_agent(&ws.root, AgentChoice::New).await;
    let idle_agent = idle.agent().await;
    working.send(Effect::StartTurn("go".into()));
    working
        .saw(|msg| {
            matches!(msg, Msg::Agent(envelope)
                if matches!(envelope.payload, meerkat_core::AgentEvent::ToolExecutionStarted { .. }))
        })
        .await;
    write_kills(1);
    tokio::time::sleep(Duration::from_millis(400)).await;
    write_kills(2);
    let notice = |msg: &Msg| {
        matches!(msg, Msg::Notice { level: NoticeLevel::Warn, text }
            if text.contains("killed at the memory limit (`limits.memory` = 2 GiB)"))
    };
    working.saw(notice).await;
    idle.saw(notice).await;
    let outcome = working.turn_finished().await;
    assert_eq!(outcome.expect("turn succeeds").text, "done");
    let requests = llm.requests();
    assert_eq!(requests.len(), 2, "no run of the idle agent: {requests:?}");
    let added = common::user_texts(&requests[1]);
    assert!(
        added
            .last()
            .is_some_and(|text| text.starts_with(LIMIT_NOTE_OPENING) && text.contains("2 GiB")),
        "{added:?}"
    );
    daemon.idle(&idle_agent).await;
    let idle_session = daemon.session_of(&idle_agent).await;
    assert!(
        !format!("{:?}", daemon.transcript(&idle_session).await).contains(LIMIT_NOTE_OPENING),
        "the idle agent got the note"
    );
    assert_eq!(working.seen.iter().filter(|msg| notice(msg)).count(), 1);
    assert_eq!(idle.seen.iter().filter(|msg| notice(msg)).count(), 1);
    assert_eq!(llm.requests().len(), 2);
    working.quit().await;
    idle.quit().await;
    daemon.stop().await;
}

/// A host without `systemd-run` (here: a `PATH` without it) cannot give
/// the scope the settings ask for: the client still starts the daemon,
/// plainly, says so once in the transcript, and the daemon's log says
/// why. The same holds for a host without cgroup v2 or a user manager
/// ([`rkat_tui::client::scope`]'s unit tests decide each).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_systemd_run_the_daemon_still_starts_and_says_why() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let args = common::args_for(&ws.root);
    let mut config = rkat_tui::client::configure(&args, AttachTarget::Auto)
        .await
        .unwrap();
    config.lister = common::no_lists();
    let endpoint_file = common::endpoint_file_for(&ws.root);
    config.endpoint_files = vec![endpoint_file.clone()];
    let no_systemd = tempfile::tempdir().unwrap();
    let facts = Facts::with(
        Some(no_systemd.path().as_os_str()),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
    );
    let plan = decide(&Limits::in_force(&Default::default()), &facts, "ws");
    let ScopePlan::Unavailable(why) = plan.clone() else {
        panic!("{plan:?}");
    };
    let log = {
        let spawn = config.spawn.as_mut().unwrap();
        spawn.program = PathBuf::from(env!("CARGO_BIN_EXE_rkat-tui-mob"));
        spawn.scope = plan;
        spawn.log.clone()
    };
    let mut client = Client {
        harness: rkat_tui::client::testing::spawn_attach_runner(config),
        seen: Vec::new(),
    };
    client.attached().await;
    let warning = |msg: &Msg| {
        matches!(msg, Msg::Notice { level: NoticeLevel::Warn, text }
            if text.contains("run without limits.memory") && text.contains(&why))
    };
    client.saw(warning).await;
    assert_eq!(client.seen.iter().filter(|msg| warning(msg)).count(), 1);
    common::until(|| {
        std::fs::read_to_string(&log)
            .is_ok_and(|text| text.contains("run without limits.memory") && text.contains(&why))
    })
    .await;
    client.send(Effect::DaemonStop);
    client
        .wait_for(|m| matches!(m, Msg::Notice { text, .. } if text.contains("asked the daemon")))
        .await;
    common::until(|| !endpoint_file.exists()).await;
    client.quit().await;
}

/// Where a systemd user manager is reachable (never on hosted CI: the
/// test prints `SKIPPED:` there), the client starts the real daemon in a
/// transient scope: the daemon's pid is the one the client started, its
/// cgroup is the scope's, `memory.max` there is `limits.memory`, and
/// stopping it, as `--acp` stops its child, ends the scope.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_started_in_a_scope_runs_under_its_memory_limit() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let args = common::args_with(&ws.root, &["--set", "limits.memory=2G"]);
    let config = rkat_tui::client::configure(&args, AttachTarget::Auto)
        .await
        .unwrap();
    let mut plan = config.spawn.clone().unwrap();
    if !matches!(plan.scope, ScopePlan::Scoped { .. }) {
        println!("SKIPPED: no systemd scope on this host: {:?}", plan.scope);
        return;
    }
    plan.program = PathBuf::from(env!("CARGO_BIN_EXE_rkat-tui-mob"));
    let files = vec![common::endpoint_file_for(&ws.root)];
    let mut warned = Vec::new();
    let mut warn = |text: String| warned.push(text);
    let mut started = launch::start(&plan, &files, None, Launch::Child, &mut warn).unwrap();
    let waited = launch::wait(
        &mut started,
        &plan,
        &files,
        None,
        Launch::Child,
        launch::START_TIMEOUT,
        &mut warn,
    )
    .await;
    let Some(unit) = started.unit.clone() else {
        // `systemd-run` refused the scope here: the daemon started without
        // it (the fallback's own test pins that).
        rkat_tui::acp::daemon::signal(started.pid, false);
        let _ = tokio::time::timeout(Duration::from_mins(1), started.exited).await;
        println!("SKIPPED: systemd-run did not make the scope here: {warned:?}");
        return;
    };
    let endpoint = waited.unwrap();
    assert!(warned.is_empty(), "{warned:?}");
    assert_eq!(endpoint.pid, started.pid, "the daemon runs in place");
    let cgroup = rkat_tui::daemon::limits::own_cgroup(
        &std::fs::read_to_string(format!("/proc/{}/cgroup", started.pid)).unwrap(),
    )
    .unwrap();
    assert!(cgroup.ends_with(&format!("/{unit}.scope")), "{cgroup}");
    let dir = Path::new("/sys/fs/cgroup").join(cgroup.trim_start_matches('/'));
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    assert_eq!(read("memory.max").trim(), (2_u64 << 30).to_string());
    assert_eq!(read("pids.max").trim(), "4096");
    rkat_tui::acp::daemon::signal(started.pid, false);
    let exit = tokio::time::timeout(Duration::from_mins(1), started.exited)
        .await
        .unwrap()
        .unwrap();
    assert!(
        exit.status.contains("signal") || exit.status.contains("exit"),
        "{exit:?}"
    );
    // `--collect`: the scope is gone with its last process.
    common::until(|| !dir.exists()).await;
}
