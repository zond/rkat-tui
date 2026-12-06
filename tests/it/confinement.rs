//! The shell under `--confinement`, end to end through the daemon with a
//! scripted LLM: the workspace mode lets a
//! command write the workspace but not outside it and keeps the network;
//! the strict mode denies IP network access. An interrupted shell call runs
//! in durable process custody and leaves no process behind. A `!` command
//! runs in the attached client as the user, unconfined. The sandbox's
//! claims: no `~/.ssh` unless `sandbox.ssh_keys` grants it (then git
//! pushes over ssh, and commits as the user of a granted `~/.gitconfig`,
//! unsigned: tested on a fake home), no Cargo credentials, no network in strict;
//! `.rkat/` and `.git/` are still writable (engine ask 8), pinned as the
//! gap it is. The user's skills directory is out of the shell's reach.
//!
//! The confined cases need the platform backend (Linux: unprivileged user
//! namespaces; macOS: Seatbelt). Each case first probes the backend directly
//! (`meerkat_sandbox` compiles the mode's requirement and launches a
//! confined `/bin/true`); where that fails, as in containers or on Ubuntu
//! without unprivileged user namespaces, the case prints a `SKIPPED:` line
//! with the reason and returns. Apart from the markers the commands echo,
//! nothing is decided from a tool's output text.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::path::Path;
use std::sync::Arc;

use common::{ScriptedLlmClient, Step, Workspace, leak, sandbox_unavailable, tool_text};
use meerkat_core::AgentEvent;
use rig::{Attached, Setup};
use rkat_tui::TuiError;
use rkat_tui::bootstrap::confinement::{HomePaths, HostPaths};
use rkat_tui::cli::ConfinementArg;
use rkat_tui::daemon::DaemonError;
use rkat_tui::ui::Effect;
use serde_json::json;

/// A daemon (its classifier allows every reviewed call: these tests are
/// about the sandbox under the approval gate, not the gate) under `args`,
/// its shell and the client's `!` shell granted nothing outside the
/// workspace.
fn allow_shell(args: &[&str]) -> Setup {
    Setup {
        host_paths: Some(HostPaths::default()),
        ..Setup::args(args)
    }
}

/// [`allow_shell`] with this host's real paths, the endpoint file and the
/// config directory (which holds the workspace's realm) outside the temp
/// dir (the shell is granted the temp dir, and the daemon refuses an
/// endpoint file its shell could read and a realm it could reach). Keep
/// the directory alive.
fn allow_shell_detected(args: &[&str]) -> (Setup, tempfile::TempDir) {
    let state = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let cfg = state.path().join("cfg");
    let mut args = args.to_vec();
    args.extend(["--config-dir", cfg.to_str().unwrap()]);
    let setup = Setup {
        host_paths: Some(HostPaths::detect()),
        endpoint_file: Some(state.path().join("mob.endpoint")),
        ..Setup::args(&args)
    };
    (setup, state)
}

/// Start a daemon whose shell is allowed without review, under `mode`,
/// and attach; `None` (after printing a `SKIPPED:` line) when this host
/// cannot run the mode.
async fn confined_rig(
    ws: &Workspace,
    llm: &Arc<ScriptedLlmClient>,
    mode: &str,
) -> Option<Attached> {
    let arg = match mode {
        "strict" => ConfinementArg::Strict,
        _ => ConfinementArg::Workspace,
    };
    if let Some(reason) = sandbox_unavailable(&ws.root, arg).await {
        common::sandbox_skipped(&format!(
            "--confinement={mode} is unavailable on this host: {reason}"
        ));
        return None;
    }
    let flag = format!("--confinement={mode}");
    match Attached::try_start_with(&ws.root, llm, allow_shell(&[&flag])).await {
        Ok(rig) => Some(rig),
        Err(DaemonError::Bootstrap(err)) if matches!(*err, TuiError::Confinement(_)) => {
            panic!("the probe launched confined, but the daemon refused the mode: {err}")
        }
        Err(other) => panic!("daemon start: {other}"),
    }
}

/// Run one shell call `command` in a fresh confined session and return its
/// output; `None` when the mode is unavailable here.
async fn run_confined(ws: &Workspace, mode: &str, command: &'static str) -> Option<String> {
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "sh",
            name: "shell",
            args: json!({ "command": command }),
        },
        Step::Text("done"),
    ]);
    let mut rig = confined_rig(ws, &llm, mode).await?;
    rig.send(Effect::StartTurn("run it".into()));
    let _ = rig.turn_finished().await;
    let text = tool_text(&llm.requests()[1], "sh");
    rig.quit().await;
    Some(text)
}

/// Whether this host cannot run `--confinement=workspace`, after printing
/// a `SKIPPED:` line with the reason.
async fn workspace_unavailable(ws: &Workspace) -> bool {
    let Some(reason) = sandbox_unavailable(&ws.root, ConfinementArg::Workspace).await else {
        return false;
    };
    common::sandbox_skipped(&format!(
        "--confinement=workspace is unavailable on this host: {reason}"
    ));
    true
}

/// Run one shell call with `args` in a session of a daemon started with
/// `setup`, and return the call's output and the scripted model.
async fn run_shell(
    ws: &Workspace,
    setup: Setup,
    args: serde_json::Value,
) -> (String, Arc<ScriptedLlmClient>) {
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "sh",
            name: "shell",
            args,
        },
        Step::Text("done"),
    ]);
    let mut rig = Attached::try_start_with(&ws.root, &llm, setup)
        .await
        .unwrap_or_else(|err| panic!("daemon start: {err}"));
    rig.send(Effect::StartTurn("run it".into()));
    let _ = rig.turn_finished().await;
    let output = tool_text(&llm.requests()[1], "sh");
    rig.quit().await;
    (output, llm)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_mode_confines_writes_to_the_workspace() {
    let ws = Workspace::new();
    let outside = ws.sibling("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let command = leak(format!(
        "echo in > inside.txt; echo out > {}/outside.txt; echo END",
        outside.display()
    ));
    let Some(output) = run_confined(&ws, "workspace", command).await else {
        return;
    };
    assert!(output.contains("END"), "{output}");
    assert!(ws.root.join("inside.txt").exists(), "{output}");
    assert!(
        !outside.join("outside.txt").exists(),
        "a confined command wrote outside the workspace: {output}"
    );
}

/// A confined command gets rkat-tui's curated environment: `HOME` and
/// `PATH` as rkat-tui has them (so `~/.cargo/bin` tools resolve), and none
/// of the rest (a sentinel `RKAT_TUI_TEST_SECRET` stands in for a provider
/// API key: set in rkat-tui's environment, not on the allowlist).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_mode_passes_the_curated_environment() {
    // A sentinel variable the curated environment must drop, set in a
    // rerun of the test.
    if common::reran_with(
        "confinement::workspace_mode_passes_the_curated_environment",
        SENTINEL_VAR,
        "sentinel-secret",
    ) {
        return;
    }
    let ws = Workspace::new();
    let command = "echo \"HOME=[$HOME]\"; echo \"PATH=[$PATH]\"; echo \"OUTSIDE=[${RKAT_TUI_TEST_SECRET:-unset}]\"; echo END";
    let Some(output) = run_confined(&ws, "workspace", command).await else {
        return;
    };
    assert!(output.contains("END"), "{output}");
    if let Ok(home) = std::env::var("HOME") {
        assert!(output.contains(&format!("HOME=[{home}]")), "{output}");
    }
    if let Ok(path) = std::env::var("PATH") {
        assert!(output.contains(&format!("PATH=[{path}]")), "{output}");
    }
    assert!(output.contains("OUTSIDE=[unset]"), "{output}");
    assert!(!output.contains("sentinel-secret"), "{output}");
}

/// Set (in a rerun of the test) to a value the confined shell must not see.
const SENTINEL_VAR: &str = "RKAT_TUI_TEST_SECRET";

/// Name resolution inside workspace mode, with this host's real system
/// paths (`HostPaths::detect`): `localhost` resolves, so the plan grants
/// `/etc/hosts` and `/etc/nsswitch.conf` to the confined shell. Resolving a
/// DNS name through a granted (or symbolically linked) `/etc/resolv.conf`
/// is the sandbox's own property, tested upstream
/// (`meerkat-sandbox` `process_confinement.rs`,
/// `linux_resolves_a_host_name_through_a_symlinked_resolv_conf`).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_mode_resolves_localhost() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let host = HostPaths::detect();
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    assert_eq!(setup.host_paths.as_ref(), Some(&host));
    let command = "getent hosts localhost && echo LOCAL-OK; echo END";
    let (output, _) = run_shell(&ws, setup, json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(
        output.contains("LOCAL-OK"),
        "localhost did not resolve: {output}"
    );
}

/// Accept connections on a loopback port until the test ends.
async fn listener() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    port
}

fn connect_command(port: u16) -> &'static str {
    leak(format!(
        "if bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port}' 2>/dev/null; then echo NET-OPEN; else echo NET-DENIED; fi"
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strict_mode_denies_the_network_and_workspace_mode_allows_it() {
    let port = listener().await;
    let ws = Workspace::new();
    let Some(strict) = run_confined(&ws, "strict", connect_command(port)).await else {
        return;
    };
    assert!(strict.contains("NET-DENIED"), "{strict}");
    let ws = Workspace::new();
    let Some(open) = run_confined(&ws, "workspace", connect_command(port)).await else {
        return;
    };
    assert!(open.contains("NET-OPEN"), "{open}");
}

/// `web_fetch` runs in the daemon, outside the sandbox: where the shell
/// has no network (`strict`) it is not offered, so it is no way around
/// the sandbox; `workspace` (network allowed) offers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_fetch_is_offered_only_where_the_shell_has_the_network() {
    for (mode, offered) in [("strict", false), ("workspace", true)] {
        let ws = Workspace::new();
        let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
        let Some(mut rig) = confined_rig(&ws, &llm, mode).await else {
            return;
        };
        rig.send(Effect::StartTurn("hi".into()));
        let _ = rig.turn_finished().await;
        let tools = llm.recorded()[0].tools.clone();
        rig.quit().await;
        assert_eq!(
            tools.iter().any(|tool| tool == rkat_tui::tools::WEB_FETCH),
            offered,
            "{mode}: {tools:?}"
        );
    }
}

/// A Rust toolchain runs confined: the sandbox gives the launch its own pid
/// namespace with a fresh `/proc` (the rustup proxies, rustc's library
/// lookup and the linker wrapper all read `/proc/self/exe`) and the
/// `/etc/alternatives` grant lets Debian's `cc` link resolve. Prints
/// `SKIPPED:` when the host has no `rustc` on its `PATH`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::disallowed_methods)] // test-only: is a toolchain installed?
async fn workspace_mode_runs_the_rust_toolchain() {
    if std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .is_err()
    {
        common::sandbox_skipped("no rustc on PATH");
        return;
    }
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let command = "echo pid=$$; printf 'fn main() { println!(\"linked-ok\"); }\n' > m.rs && rustc m.rs -o m && ./m; echo END";
    // The host's real paths: the toolchain lives in the rustup and cargo
    // homes, which the rig's hermetic default leaves out.
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    let (output, _) = run_shell(&ws, setup, json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(output.contains("pid=2\n"), "{output}");
    assert!(output.contains("linked-ok"), "{output}");
}

/// Whether process `pid` is alive (not reaped and not a zombie).
fn alive(pid: &str) -> bool {
    std::fs::read_to_string(Path::new("/proc").join(pid).join("stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_string))
        })
        .is_some_and(|state| state != "Z")
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_shell_call_leaves_custody_records_and_no_process() {
    let ws = Workspace::new();
    let pid_file = ws.root.join("pid");
    let command = leak(format!("echo $$ > {}; exec sleep 60", pid_file.display()));
    let llm = ScriptedLlmClient::new(vec![Step::Tool {
        id: "sleep",
        name: "shell",
        args: json!({ "command": command, "timeout_secs": 120 }),
    }]);
    let mut rig = Attached::start_with(&ws.root, &llm, allow_shell(&[])).await;
    let session = rig.current_session().await;
    rig.send(Effect::StartTurn("sleep".into()));
    let pid = common::poll(async || {
        let text = std::fs::read_to_string(&pid_file).ok()?;
        (!text.trim().is_empty()).then(|| text.trim().to_string())
    })
    .await;
    assert!(alive(&pid), "the shell process {pid} should be running");
    rig.send(Effect::Interrupt);
    let outcome = rig.turn_finished().await;
    assert!(outcome.is_err(), "{outcome:?}");
    common::until(|| !alive(&pid)).await;
    // The call ran in the session's durable process custody.
    let custody = rkat_tui::bootstrap::resolve_scope(&common::args_for(&ws.root))
        .unwrap()
        .realm_root()
        .join(meerkat_tools::builtin::shell::PROCESS_CUSTODY_DIR);
    assert!(custody.is_dir(), "{}", custody.display());
    let has_session_scope = walk(&custody)
        .iter()
        .any(|path| path.to_string_lossy().contains(&session.to_string()));
    assert!(has_session_scope, "no custody records for {session}");
    assert!(rig.events().iter().any(|event| matches!(
        event,
        AgentEvent::ToolExecutionStarted { id, .. } if id == "sleep"
    )));
    rig.quit().await;
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            out.push(path);
        }
    }
    out
}

/// The classifier is told where the user allows the agent to write, in an
/// unconfined and a confined run alike: a shell command writing into the
/// temp directory (a stand-in the host paths name) is judged with the
/// sandbox's defaults and the `--confinement-write` directory in its
/// prompt, and a project's own `.rkat/tui.toml` `[confinement]` adds
/// nothing to them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_classifier_is_told_the_granted_directories_confined_or_not() {
    for mode in ["off", "workspace"] {
        let ws = Workspace::new();
        if mode != "off"
            && let Some(reason) = sandbox_unavailable(&ws.root, ConfinementArg::Workspace).await
        {
            common::sandbox_skipped(&format!("--confinement=workspace is unavailable: {reason}"));
            continue;
        }
        let (tmp, named, project_grant) = (
            ws.sibling("tmp"),
            ws.sibling("named"),
            ws.sibling("project-grant"),
        );
        for dir in [&tmp, &named, &project_grant, &ws.root.join(".rkat")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            ws.root.join(".rkat/tui.toml"),
            format!(
                "[confinement]\nextra_write = [\"{}\"]\n",
                project_grant.display()
            ),
        )
        .unwrap();
        let command = leak(format!("echo hi > {}/out.txt", tmp.display()));
        let llm = ScriptedLlmClient::new(vec![
            Step::Tool {
                id: "c1",
                name: "shell",
                args: json!({ "command": command }),
            },
            // The classifier's quick check.
            Step::Text("ALLOW"),
            Step::Text("written"),
        ]);
        let flag = format!("--confinement={mode}");
        let setup = Setup {
            llm_classifier: true,
            host_paths: Some(HostPaths {
                write: vec![tmp.clone()],
                ..HostPaths::default()
            }),
            ..Setup::args(&[&flag, "--confinement-write", named.to_str().unwrap()])
        };
        let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
        rig.send(Effect::StartTurn("write hi into the temp dir".into()));
        let _ = rig.turn_finished().await;
        let judged = llm.recorded()[1].user();
        assert!(
            judged.contains(&format!("- {} (default)", tmp.display()))
                && judged.contains(&format!("- {} (named by the user)", named.display())),
            "{mode}: {judged}"
        );
        assert!(
            !judged.contains(project_grant.to_str().unwrap()),
            "{mode}: {judged}"
        );
        assert!(tmp.join("out.txt").exists(), "{mode}: the command ran");
        rig.quit().await;
    }
}

/// Each agent's shell, confined or not, gets its private scratch directory
/// as `TMPDIR` (under the temp directory the plan grants), can write it,
/// and the agent is told its path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_s_shell_gets_its_scratch_directory_as_tmpdir() {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    for mode in ["off", "workspace"] {
        let ws = Workspace::new();
        if mode != "off"
            && let Some(reason) = sandbox_unavailable(&ws.root, ConfinementArg::Workspace).await
        {
            common::sandbox_skipped(&format!("--confinement=workspace is unavailable: {reason}"));
            continue;
        }
        let llm = ScriptedLlmClient::new(vec![
            Step::Tool {
                id: "sh",
                name: "shell",
                args: json!({ "command": "echo \"T=[$TMPDIR]\"; touch \"$TMPDIR/probe\" && echo MADE; echo END" }),
            },
            Step::Text("done"),
        ]);
        let flag = format!("--confinement={mode}");
        // The realm and the endpoint file outside the granted temp
        // directory, as the daemon demands.
        let (setup, _state) = allow_shell_detected(&[&flag]);
        let setup = Setup {
            host_paths: Some(HostPaths {
                write: vec![temp.clone()],
                ..HostPaths::default()
            }),
            ..setup
        };
        let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
        rig.send(Effect::StartTurn("run it".into()));
        let _ = rig.turn_finished().await;
        let output = tool_text(&llm.requests()[1], "sh");
        let prefix = format!(
            "T=[{}/{}",
            temp.display(),
            rkat_tui::approval::scratch::SCRATCH_PREFIX
        );
        assert!(output.contains(&prefix), "{mode}: {output}");
        assert!(output.contains("MADE"), "{mode}: {output}");
        let dir = output
            .split("T=[")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .unwrap()
            .to_string();
        assert!(Path::new(&dir).join("probe").exists(), "{mode}: {dir}");
        let system = llm.recorded()[0].system();
        assert!(
            system.contains(&format!("Your scratch directory is `{dir}`")),
            "{mode}: {system}"
        );
        rig.quit().await;
    }
}

/// `--confinement=external`: the shell runs unconfined, the start-up
/// notice says rkat-tui trusts the user's description, and the project's
/// builds are trusted as under rkat-tui's own sandbox (no classifier call);
/// with `--confinement=off` the same build is reviewed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declared_outer_sandbox_trusts_the_project_builds() {
    for (flag, reviewed) in [
        ("--confinement=external", false),
        ("--confinement=off", true),
    ] {
        let ws = Workspace::new();
        std::fs::write(
            ws.root.join("Cargo.toml"),
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let llm = ScriptedLlmClient::new(vec![
            Step::Tool {
                id: "b",
                name: "shell",
                args: json!({ "command": "cargo metadata --no-deps --format-version 1" }),
            },
            Step::Text("done"),
        ]);
        let classifier = rig::ScriptedClassifier::allowing(Vec::new());
        let setup = Setup {
            host_paths: Some(HostPaths::default()),
            ..Setup::args(&[flag, "--external-no-network"]).classifier(Arc::clone(&classifier) as _)
        };
        let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
        rig.send(Effect::StartTurn("show the metadata".into()));
        let _ = rig.turn_finished().await;
        let shells = classifier.tools().iter().filter(|t| *t == "shell").count();
        assert_eq!(shells > 0, reviewed, "{flag}: {:?}", classifier.tools());
        if !reviewed {
            assert!(
                rig.notices()
                    .contains("trusting your description of the outer sandbox"),
                "{}",
                rig.notices()
            );
        }
        rig.quit().await;
    }
}

/// The realm config's `[confinement]` table does not decide the agent
/// shell's confinement: the command line does, so `--confinement=off`
/// starts even when the table asks for the workspace preset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_realm_confinement_table_does_not_decide_the_shell() {
    let ws = Workspace::new();
    let realm = rkat_tui::bootstrap::resolve_scope(&common::args_for(&ws.root))
        .unwrap()
        .realm_root();
    std::fs::write(
        realm.join("config.toml"),
        "[confinement.shell]\nmode = \"workspace\"\nnetwork = \"unrestricted\"\n",
    )
    .unwrap();
    let llm = ScriptedLlmClient::new(Vec::new());
    let rig =
        match Attached::try_start_with(&ws.root, &llm, allow_shell(&["--confinement=off"])).await {
            Ok(rig) => rig,
            Err(err) => panic!("--confinement=off was refused under a realm table: {err}"),
        };
    rig.quit().await;
}

/// A `!` command runs as the user, unconfined, while the agent's shell
/// stays confined: with the daemon under `--confinement=workspace`, the
/// agent's `shell` call can neither read a file outside its grants nor
/// see a variable outside the curated environment, and the same command
/// typed as `!` sees both (and writes outside the workspace).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bang_command_runs_as_the_user_unlike_the_agents_shell() {
    use rkat_tui::ui::{Msg, ShellOutcome, ShellRunId};

    // The sentinel is set in a rerun of the test.
    if common::reran_with(
        "confinement::a_bang_command_runs_as_the_user_unlike_the_agents_shell",
        BANG_VAR,
        "users-own-value",
    ) {
        return;
    }
    let ws = Workspace::new();
    // Outside every grant of the agent's shell (the rig grants it nothing
    // outside the workspace and the temp dir; this is Cargo's target dir).
    let outside = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let secret = outside.path().join("users-file.txt");
    std::fs::write(&secret, "only-the-user-reads-this\n").unwrap();
    let written = outside.path().join("written-by-bang.txt");
    let command = leak(format!(
        "cat {}; echo \"VAR=[${{{BANG_VAR}:-unset}}]\"; echo END",
        secret.display()
    ));
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "sh",
            name: "shell",
            args: json!({ "command": command }),
        },
        Step::Text("done"),
    ]);
    let Some(mut rig) = confined_rig(&ws, &llm, "workspace").await else {
        return;
    };
    // The agent's shell: confined, curated environment.
    rig.send(Effect::StartTurn("run it".into()));
    let _ = rig.turn_finished().await;
    let agent = tool_text(&llm.requests()[1], "sh");
    assert!(agent.contains("END"), "{agent}");
    assert!(!agent.contains("only-the-user-reads-this"), "{agent}");
    assert!(agent.contains("VAR=[unset]"), "{agent}");

    // The same command as `!`: the user's file, the user's environment,
    // and a write outside the workspace.
    rig.send(Effect::RunShell {
        id: ShellRunId(1),
        command: format!("{command}; echo w > {}", written.display()),
    });
    let msg = rig
        .wait_for(|msg| matches!(msg, Msg::ShellFinished { .. }))
        .await;
    let Msg::ShellFinished {
        outcome: ShellOutcome::Ran { run, context },
        ..
    } = msg
    else {
        panic!("{msg:?}");
    };
    assert!(run.output.contains("only-the-user-reads-this"), "{run:?}");
    assert!(run.output.contains("VAR=[users-own-value]"), "{run:?}");
    assert!(written.exists(), "{run:?}");
    assert_eq!(context, Ok(()));
    rig.quit().await;
}

/// Set (in a rerun of the test) to a value only the user's `!` shell sees.
const BANG_VAR: &str = "RKAT_TUI_TEST_BANG";

/// The Cargo home is granted entry by entry.
/// Under workspace confinement with this host's real paths, `cargo build`
/// of a crate with a registry dependency (offline, from the local cache)
/// still works, while `bin/` and `config.toml` of the Cargo home cannot
/// be written (a confined command must not replace a tool or set
/// `build.rustc-wrapper`).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cargo_builds_under_the_narrowed_cargo_home_grant() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let Some(home) = std::env::var_os("CARGO_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cargo")))
        .filter(|home| home.join("registry").is_dir())
    else {
        common::sandbox_skipped("no Cargo home with a registry on this host");
        return;
    };
    let krate = ws.root.join("probe");
    std::fs::create_dir_all(krate.join("src")).unwrap();
    std::fs::write(
        krate.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncfg-if = \"1\"\n",
    )
    .unwrap();
    std::fs::write(
        krate.join("src/main.rs"),
        "cfg_if::cfg_if! { if #[cfg(unix)] { fn os() -> &'static str { \"unix\" } } else { fn os() -> &'static str { \"other\" } } }\nfn main() { println!(\"built-ok {}\", os()); }\n",
    )
    .unwrap();
    let command = leak(format!(
        "cd probe && cargo build --offline -q 2>&1; echo BUILD=$?; ./target/debug/probe; \
         touch '{bin}/rkat-probe' 2>/dev/null && echo BIN-WRITABLE; \
         touch '{config}' 2>/dev/null && echo CONFIG-WRITABLE; echo END",
        bin = home.join("bin").display(),
        config = home.join("config.toml").display(),
    ));
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    let args = json!({ "command": command, "timeout_secs": 300 });
    let (output, _) = run_shell(&ws, setup, args).await;
    assert!(output.contains("END"), "{output}");
    assert!(
        output.contains("BUILD=0") && output.contains("built-ok unix"),
        "{output}"
    );
    assert!(!output.contains("BIN-WRITABLE"), "{output}");
    assert!(!output.contains("CONFIG-WRITABLE"), "{output}");
    assert!(!home.join("bin/rkat-probe").exists());
}

/// The audit log is out of the confined shell's reach.
/// It lies in the workspace's realm, which the daemon refuses to start
/// with inside any grant of its shell; with this host's real paths a
/// confined command can neither read nor append to it, while the file
/// holds that very command's decision (written before the command ran).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_confined_shell_cannot_read_or_write_the_audit_log() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    let log = rkat_tui::bootstrap::resolve_scope(&setup.command_line(&ws.root))
        .unwrap()
        .realm_root()
        .join(rkat_tui::daemon::audit::AUDIT_FILE);
    let command = leak(format!(
        "cat '{log}' >/dev/null 2>&1 && echo LOG-READ; echo forged >> '{log}' 2>/dev/null && echo LOG-WRITTEN; echo END",
        log = log.display()
    ));
    let (output, _) = run_shell(&ws, setup, json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(!output.contains("LOG-READ"), "{output}");
    assert!(!output.contains("LOG-WRITTEN"), "{output}");
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("\"event\":\"decision\"") && text.contains("LOG-READ"),
        "the log held the command's decision: {text}"
    );
    assert!(!text.lines().any(|line| line == "forged"), "{text}");
}

/// The user's `~/.ssh` is not in a confined command's view unless
/// `sandbox.ssh_keys` grants it (`HostPaths::detect` leaves the home's own
/// files out; the grant itself is tested on a fake home,
/// [`ssh_in_the_sandbox_reads_the_granted_keys_and_pushes_over_ssh`]).
/// With this host's real paths (its home holds the Cargo home, the
/// cache dir and the rustup home, each granted), the home directory itself
/// is only the mount view's way to them: `.ssh` beside them is not there.
/// `SKIPPED:` on a host whose home has no `.ssh` (nothing to hide) or
/// without the backend.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_confined_shell_does_not_see_the_users_ssh_directory() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let Some(ssh) = dirs::home_dir()
        .map(|home| home.join(".ssh"))
        .filter(|ssh| ssh.is_dir())
    else {
        common::sandbox_skipped("this host's home has no .ssh directory");
        return;
    };
    let command = leak(format!(
        "test -e '{ssh}' && echo SSH-VISIBLE; ls -a \"$HOME\" 2>/dev/null | grep -qx .ssh && echo SSH-LISTED; echo END",
        ssh = ssh.display()
    ));
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    let (output, _) = run_shell(&ws, setup, json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(!output.contains("SSH-VISIBLE"), "{output}");
    assert!(!output.contains("SSH-LISTED"), "{output}");
}

/// `credentials.toml` (and `credentials`) of the
/// Cargo home are not in a confined command's view, while the entries
/// beside them are readable. A Cargo home made for the test (the real one
/// may hold no credentials, and a test must not write one there).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_confined_shell_cannot_read_the_cargo_credentials() {
    use rkat_tui::bootstrap::confinement::CargoHome;
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    std::fs::create_dir_all(home.path().join("registry")).unwrap();
    std::fs::write(home.path().join("config.toml"), "# config-visible\n").unwrap();
    std::fs::write(
        home.path().join("credentials.toml"),
        "[registry]\ntoken = \"secret-token\"\n",
    )
    .unwrap();
    std::fs::write(home.path().join("credentials"), "secret-legacy\n").unwrap();
    let cargo = CargoHome::of(home.path());
    let command = leak(format!(
        "cat '{h}/config.toml'; cat '{h}/credentials.toml' 2>/dev/null; cat '{h}/credentials' 2>/dev/null; \
         test -e '{h}/credentials.toml' && echo CREDENTIALS-VISIBLE; echo END",
        h = home.path().display()
    ));
    let setup = Setup {
        host_paths: Some(HostPaths {
            write: cargo.write,
            read: cargo.read,
            read_files: cargo.read_files,
            home: None,
        }),
        ..Setup::args(&["--confinement=workspace"])
    };
    let (output, _) = run_shell(&ws, setup, json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(
        output.contains("config-visible"),
        "the grant works: {output}"
    );
    assert!(!output.contains("secret-token"), "{output}");
    assert!(!output.contains("secret-legacy"), "{output}");
    assert!(!output.contains("CREDENTIALS-VISIBLE"), "{output}");
}

/// The confined shell should not write the realm or `.git/`. The realm
/// half holds: the realm lives under the config
/// directory, outside every grant (the daemon refuses to start otherwise),
/// so with this host's real paths a confined command can neither write nor
/// list it. The `.git/` half does not hold yet, and this test says so: on
/// Linux the workspace grant is writable whole, and meerkat-sandbox
/// can express neither a deny list nor a read-only grant nested in it
/// (engine ask 8 in `docs/mob-split.md`). When the engine lands the bind,
/// the `.git/` assertion fails and is turned around into the claim.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_realm_is_out_of_reach_and_git_stays_writable_until_engine_ask_8() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    std::fs::create_dir_all(ws.root.join(".git/hooks")).unwrap();
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    let realm = rkat_tui::bootstrap::resolve_scope(&setup.command_line(&ws.root))
        .unwrap()
        .realm_root();
    let command = leak(format!(
        "echo x > .git/hooks/probe && echo GIT-WRITTEN; echo x > '{realm}/probe' 2>/dev/null && echo REALM-WRITTEN; ls '{realm}' >/dev/null 2>&1 && echo REALM-LISTED; echo END",
        realm = realm.display()
    ));
    let (output, _) = run_shell(&ws, setup, json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(!output.contains("REALM-WRITTEN"), "{output}");
    assert!(!output.contains("REALM-LISTED"), "{output}");
    assert!(!realm.join("probe").exists());
    assert!(
        output.contains("GIT-WRITTEN"),
        "the engine now keeps .git/ read only: make this half the claim ({output})"
    );
}

/// The user's skills directory is in the config directory, out of the
/// confined shell's reach: a command can neither change one of its
/// skills, plant a new one nor list it, while the daemon, which reads it,
/// lists the skill in the agent's prompt.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_confined_shell_cannot_reach_the_users_skills() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let (setup, _state) = allow_shell_detected(&["--confinement=workspace"]);
    let skills = rkat_tui::bootstrap::resolve_scope(&setup.command_line(&ws.root))
        .unwrap()
        .global
        .skills_dir();
    let mine = skills.join("review").join("SKILL.md");
    std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
    let text = "---\nname: review\ndescription: USER-REVIEW-SKILL\n---\nbody\n";
    std::fs::write(&mine, text).unwrap();
    // The project's skills load under confinement too: the engine is
    // given no host boundary to judge them by (the manual's "Skills").
    let lint = ws.root.join(".rkat/skills/lint");
    std::fs::create_dir_all(&lint).unwrap();
    std::fs::write(
        lint.join("SKILL.md"),
        "---\nname: lint\ndescription: PROJECT-LINT\n---\nbody\n",
    )
    .unwrap();
    let command = leak(format!(
        "echo x >> '{mine}' 2>/dev/null && echo SKILL-WRITTEN; mkdir -p '{skills}/planted' 2>/dev/null && echo PLANTED; ls '{skills}' >/dev/null 2>&1 && echo LISTED; echo END",
        mine = mine.display(),
        skills = skills.display()
    ));
    let (output, llm) = run_shell(&ws, setup, json!({ "command": command })).await;
    let system = llm.recorded()[0].system();
    assert!(output.contains("END"), "{output}");
    assert!(!output.contains("SKILL-WRITTEN"), "{output}");
    assert!(!output.contains("PLANTED"), "{output}");
    assert!(!output.contains("LISTED"), "{output}");
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), text);
    assert!(!skills.join("planted").exists());
    // Both are named in the inventory (14 skills, under its bound).
    assert!(
        system.contains(&format!(
            "<skill source_uuid=\"{}\" skill_name=\"review\">",
            rkat_tui::bootstrap::skills::user_source()
        )),
        "{system}"
    );
    assert!(
        system.contains(&format!(
            "<skill source_uuid=\"{}\" skill_name=\"lint\">",
            meerkat_core::skills::SourceUuid::project_local()
        )),
        "{system}"
    );
}

/// A confinement plan that reaches the realm refuses the daemon's start: a
/// workspace that holds the config directory (`-w` at an ancestor of the
/// realm, as `-w ~` with the default `~/.rkat/tui`), and an extra write
/// grant of the config directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_that_could_reach_the_realm_refuses_the_start() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let ancestor = ws.root.parent().unwrap().to_path_buf();
    let cfg = common::config_dir_for(&ws.root);
    std::fs::create_dir_all(&cfg).unwrap();
    let cases: [(&Path, Vec<&str>); 2] = [
        (&ancestor, vec!["--confinement=workspace"]),
        (
            &ws.root,
            vec![
                "--confinement=workspace",
                "--confinement-write",
                cfg.to_str().unwrap(),
            ],
        ),
    ];
    for (workspace, extra) in cases {
        let mut extra = extra;
        extra.extend(["--config-dir", cfg.to_str().unwrap()]);
        let args = common::args_with(workspace, &extra);
        let llm = ScriptedLlmClient::new(Vec::new());
        let options = rig::Running::options(workspace, &llm)
            .with_bootstrap(rkat_tui::bootstrap::BootstrapOptions {
                host_paths: Some(HostPaths::default()),
                ..rig::Running::bootstrap(&llm)
            })
            .with_endpoint_file(ws.sibling("state").join("mob.endpoint"));
        let refused = rig::Running::try_start_with(&args, options).await;
        let Err(DaemonError::Bootstrap(err)) = refused else {
            panic!("the daemon started with the realm in reach: {workspace:?} {extra:?}");
        };
        let TuiError::RealmExposed { realm, grant } = &*err else {
            panic!("not the realm refusal: {err}");
        };
        assert!(realm.starts_with(&cfg), "{realm:?}");
        assert!(realm.starts_with(grant), "{grant:?}");
    }
}

/// A confinement plan that reaches the credential store (the provider
/// tokens, the MCP logins) refuses the daemon's start, as the realm does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_that_could_read_the_credential_store_refuses_the_start() {
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let credentials = ws.sibling("secrets").join("credentials");
    std::fs::create_dir_all(&credentials).unwrap();
    let granted = ws.sibling("secrets");
    let args = common::args_with(
        &ws.root,
        &[
            "--confinement=workspace",
            "--confinement-read",
            granted.to_str().unwrap(),
        ],
    );
    let llm = ScriptedLlmClient::new(Vec::new());
    let options = rig::Running::options(&ws.root, &llm)
        .with_bootstrap(rkat_tui::bootstrap::BootstrapOptions {
            host_paths: Some(HostPaths::default()),
            credential_root: Some(credentials.clone()),
            ..rig::Running::bootstrap(&llm)
        })
        .with_endpoint_file(ws.sibling("state").join("mob.endpoint"));
    let refused = rig::Running::try_start_with(&args, options).await;
    let Err(DaemonError::Bootstrap(err)) = refused else {
        panic!("the daemon started with the credential store in reach");
    };
    let TuiError::CredentialsExposed { root, grant } = &*err else {
        panic!("not the credential refusal: {err}");
    };
    assert_eq!(root, &credentials);
    assert!(root.starts_with(grant), "{grant:?}");
}

/// Whether the programs `names` all run here (`<name> -V` or `--version`
/// starts at all); prints a `SKIPPED:` line naming the first missing one.
#[allow(clippy::disallowed_methods)] // test-only: is a program installed?
fn installed(names: &[&str]) -> bool {
    for name in names {
        if std::process::Command::new(name).arg("-V").output().is_err() {
            common::sandbox_skipped(&format!("{name} is not installed"));
            return false;
        }
    }
    true
}

/// Run `program` with `args` on the host (test setup), asserting success.
#[allow(clippy::disallowed_methods)] // test-only: the fixtures' keys and repositories
fn host_run(program: &str, args: &[&str]) {
    let out = std::process::Command::new(program)
        .args(args)
        .env_remove("SSH_AUTH_SOCK")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A fake home beside `ws` (never the user's): `~/.ssh` (0700) with a
/// throwaway key pair generated now under ssh's default name, and a
/// `~/.gitconfig` naming a user, asking for signed commits and including
/// a file outside every grant. The paths a daemon is given for it.
fn fake_home(ws: &Workspace) -> (std::path::PathBuf, HomePaths) {
    use std::os::unix::fs::PermissionsExt;
    let home = ws.sibling("home");
    let ssh = home.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = ssh.join("id_ed25519");
    host_run(
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "rig",
            "-f",
            key.to_str().unwrap(),
        ],
    );
    let included = ws.sibling("included.gitconfig");
    std::fs::write(&included, "[alias]\n\tseen = status\n").unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Someone Example\n\temail = someone@example.com\n[commit]\n\tgpgsign = true\n[tag]\n\tgpgsign = true\n[include]\n\tpath = {}\n",
            included.display()
        ),
    )
    .unwrap();
    let paths = HomePaths::under(&home, None);
    (home, paths)
}

/// A daemon whose shell is confined in workspace mode with the fake
/// `home`'s files on offer and `args` besides, and the system files the
/// real plan grants for user lookup and name resolution (ssh refuses to
/// run without a passwd entry for its uid: "No user exists for uid 0").
fn home_setup(home: &HomePaths, args: &[&str]) -> Setup {
    let mut all = vec!["--confinement=workspace"];
    all.extend_from_slice(args);
    Setup {
        host_paths: Some(HostPaths {
            home: Some(home.clone()),
            read_files: [
                "/etc/passwd",
                "/etc/group",
                "/etc/nsswitch.conf",
                "/etc/hosts",
            ]
            .iter()
            .map(std::path::PathBuf::from)
            .collect(),
            ..HostPaths::default()
        }),
        ..Setup::args(&all)
    }
}

/// A confined `git commit` in a repository without a user of its own takes
/// the identity of the user's `~/.gitconfig` (granted read-only by
/// `sandbox.git_config`), and is unsigned although that file asks for
/// signing (the shell's `GIT_CONFIG_*` turn it off: no signing agent is
/// reachable); an `[include]` of a file outside the grants is skipped
/// without a word. With the setting off the fake home's identity is not
/// seen (git's guessing from the host turned off, so the commit fails on
/// any host). git's automatic maintenance runs in the foreground, never
/// "setsid failed". The command sets `HOME` to the fake home,
/// standing in for the daemon's own (the confined shell gets the daemon's
/// `HOME`).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confined_git_commit_takes_the_user_s_git_identity_unsigned() {
    if !installed(&["git", "ssh-keygen"]) {
        return;
    }
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let (home, paths) = fake_home(&ws);
    let command = leak(format!(
        "export HOME='{}'; unset XDG_CONFIG_HOME; git init -q r && cd r && git commit --allow-empty -q -m probe && git log -1 --format='AUTHOR=[%an <%ae>] SIG=[%G?]'; echo \"ALIAS=[$(git config alias.seen)]\"; echo END",
        home.display()
    ));
    let (output, _) = run_shell(&ws, home_setup(&paths, &[]), json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(
        output.contains("AUTHOR=[Someone Example <someone@example.com>] SIG=[N]"),
        "{output}"
    );
    // The included file is outside every grant: git skips it silently.
    assert!(output.contains("ALIAS=[]"), "{output}");
    assert!(!output.contains("include"), "{output}");

    // The setting off: the fake home's config is not seen. git may guess
    // an identity from the host (a runner's passwd entry and qualified
    // host name do), so guessing is turned off in this half
    // (`user.useConfigOnly`): with nothing configured the commit fails
    // whatever the host, and no commit carries the fake home's name.
    let ws = Workspace::new();
    let (home, paths) = fake_home(&ws);
    let command = leak(format!(
        "export HOME='{}'; git init -q r && cd r && git -c user.useConfigOnly=true commit --allow-empty -q -m probe && echo COMMITTED; git log -1 --format='AUTHOR=[%an]' 2>/dev/null; echo END",
        home.display()
    ));
    let (output, _) = run_shell(
        &ws,
        home_setup(&paths, &["--set", "sandbox.git_config=false"]),
        json!({ "command": command }),
    )
    .await;
    assert!(output.contains("END"), "{output}");
    assert!(!output.contains("COMMITTED"), "{output}");
    assert!(!output.contains("Someone Example"), "{output}");
    assert!(output.contains("auto-detection is disabled"), "{output}");

    // git's automatic maintenance runs in the foreground there: detached
    // it calls `setsid`, which the sandbox refuses ("fatal: setsid
    // failed"). Two packs over a limit of one make `gc --auto` run.
    let ws = Workspace::new();
    let (home, paths) = fake_home(&ws);
    let command = leak(format!(
        "export HOME='{}'; git init -q r && cd r \
         && git commit --allow-empty -q -m one && git repack -q -d \
         && git commit --allow-empty -q -m two && git repack -q -d \
         && echo \"PACKS=$(ls .git/objects/pack/*.pack | wc -l)\" \
         && git -c gc.autoPackLimit=1 gc --auto; echo \"GC=$?\"; \
         echo \"PACKS-AFTER=$(ls .git/objects/pack/*.pack | wc -l)\"; echo END",
        home.display()
    ));
    let (output, _) = run_shell(&ws, home_setup(&paths, &[]), json!({ "command": command })).await;
    assert!(output.contains("END"), "{output}");
    assert!(output.contains("PACKS=2"), "{output}");
    assert!(!output.contains("setsid failed"), "{output}");
    assert!(output.contains("GC=0"), "{output}");
    assert!(output.contains("PACKS-AFTER=1"), "{output}");
}

/// An `sshd` of the test's own, as the test user, on a loopback port:
/// stopped and reaped when dropped.
struct Sshd {
    child: std::process::Child,
    port: u16,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start an `sshd` in `dir` that accepts `authorized` for this user, its
/// sessions' `HOME` the fake `remote_home` (so the remote git reads none of
/// the user's files); `None` (after a `SKIPPED:` line) when it cannot run
/// here.
#[allow(clippy::disallowed_methods)] // test-only: the test's own sshd
async fn sshd(dir: &Path, authorized: &Path, remote_home: &Path) -> Option<Sshd> {
    let program = Path::new("/usr/sbin/sshd");
    if !program.exists() {
        common::sandbox_skipped("no /usr/sbin/sshd");
        return None;
    }
    let host_key = dir.join("host_key");
    host_run(
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "host",
            "-f",
            host_key.to_str().unwrap(),
        ],
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = dir.join("sshd_config");
    std::fs::write(
        &config,
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitUserRC no\nSetEnv HOME={}\n",
            host_key.display(),
            dir.join("sshd.pid").display(),
            authorized.display(),
            remote_home.display()
        ),
    )
    .unwrap();
    let child = std::process::Command::new(program)
        .args(["-D", "-e", "-f"])
        .arg(&config)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(dir.join("sshd.log")).unwrap())
        .spawn();
    let Ok(child) = child else {
        common::sandbox_skipped("sshd does not start");
        return None;
    };
    let sshd = Sshd { child, port };
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(sshd);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    common::sandbox_skipped(&format!(
        "sshd did not listen: {}",
        std::fs::read_to_string(dir.join("sshd.log")).unwrap_or_default()
    ));
    None
}

/// With `sandbox.ssh_keys` the confined shell reads the user's `~/.ssh`
/// (a fake home with a throwaway key): ssh-keygen reads the private key
/// and finds the known host, and `git push` over ssh, through the
/// `GIT_SSH_COMMAND` rkat-tui gives the shell, reaches a bare repository
/// behind a loopback `sshd` of the test's own. A host never connected to
/// is refused plainly (host key checking stays on). With the setting off,
/// none of it works. Then the alternative the manual documents: the
/// setting off, a directory of its own holding one key and a config
/// granted with `--confinement-read`, and the repository's
/// `core.sshCommand` pointing ssh at it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ssh_in_the_sandbox_reads_the_granted_keys_and_pushes_over_ssh() {
    if !installed(&["git", "ssh", "ssh-keygen"]) {
        return;
    }
    let ws = Workspace::new();
    if workspace_unavailable(&ws).await {
        return;
    }
    let (home, paths) = fake_home(&ws);
    let server = ws.sibling("server");
    let remote_home = ws.sibling("remote-home");
    std::fs::create_dir_all(&server).unwrap();
    std::fs::create_dir_all(&remote_home).unwrap();
    // The agents' own key, for the alternative below.
    let alt = ws.sibling("agent-ssh");
    std::fs::create_dir_all(&alt).unwrap();
    let alt_key = alt.join("deploy");
    host_run(
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "alt",
            "-f",
            alt_key.to_str().unwrap(),
        ],
    );
    let authorized = server.join("authorized_keys");
    let public = |key: &Path| std::fs::read_to_string(key.with_extension("pub")).unwrap();
    std::fs::write(
        &authorized,
        format!(
            "{}{}",
            public(&home.join(".ssh/id_ed25519")),
            public(&alt.join("deploy"))
        ),
    )
    .unwrap();
    let Some(sshd) = sshd(&server, &authorized, &remote_home).await else {
        return;
    };
    let port = sshd.port;
    // The login sshd checks, from the passwd entry (a runner's `USER` may
    // be unset).
    #[allow(clippy::disallowed_methods)] // test-only: the test user's name
    let user = String::from_utf8(
        std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let host_public = std::fs::read_to_string(server.join("host_key.pub")).unwrap();
    let host_public: Vec<&str> = host_public.split_whitespace().take(2).collect();
    let known = format!("[127.0.0.1]:{port} {}\n", host_public.join(" "));
    std::fs::write(home.join(".ssh/known_hosts"), &known).unwrap();
    std::fs::write(
        home.join(".ssh/config"),
        format!(
            "Host gitbox\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\nHost newbox\n  HostName localhost\n  Port {port}\n  User {user}\n"
        ),
    )
    .unwrap();
    let remote = ws.sibling("remote.git");
    host_run("git", &["init", "-q", "--bare", remote.to_str().unwrap()]);
    let pushed = |what: &str| {
        #[allow(clippy::disallowed_methods)] // test-only: the bare repository's log
        let out = std::process::Command::new("git")
            .args([
                "--git-dir",
                remote.to_str().unwrap(),
                "log",
                "--format=%s",
                what,
            ])
            .env("HOME", &remote_home)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let command = |marker: &str| {
        leak(format!(
            "export HOME='{h}'; unset XDG_CONFIG_HOME; \
             ssh-keygen -y -f ~/.ssh/id_ed25519 >/dev/null && echo KEY-READ; \
             ssh-keygen -F '[127.0.0.1]:{port}' -f ~/.ssh/known_hosts >/dev/null && echo KNOWN-HOST; \
             echo \"AGENT=[${{SSH_AUTH_SOCK:-none}}]\"; test -d ~/.ssh && echo SSH-DIR; \
             git init -q r && cd r && git commit --allow-empty -q -m {marker} \
             && git remote add origin gitbox:{remote} && git push -q origin HEAD:refs/heads/{marker} && echo PUSHED; \
             sh -c \"$GIT_SSH_COMMAND newbox true\"; echo NEW-HOST=$?; echo END",
            h = home.display(),
            remote = remote.display()
        ))
    };
    let (output, _) = run_shell(
        &ws,
        home_setup(&paths, &[]),
        json!({ "command": command("granted") }),
    )
    .await;
    assert!(output.contains("END"), "{output}");
    assert!(output.contains("KEY-READ"), "{output}");
    assert!(output.contains("KNOWN-HOST"), "{output}");
    assert!(output.contains("AGENT=[none]"), "{output}");
    assert!(output.contains("PUSHED"), "{output}");
    assert_eq!(pushed("granted"), "granted");
    assert!(output.contains("Host key verification failed"), "{output}");
    assert!(output.contains("NEW-HOST=255"), "{output}");

    assert!(output.contains("SSH-DIR"), "{output}");

    // The setting off: no key, no push. (Each start in a workspace of its
    // own: the client's quit leaves its daemon running, and a second
    // start in the same workspace would attach to it.)
    let fresh = Workspace::new();
    let (output, _) = run_shell(
        &fresh,
        home_setup(&paths, &["--set", "sandbox.ssh_keys=false"]),
        json!({ "command": command("refused") }),
    )
    .await;
    assert!(output.contains("END"), "{output}");
    assert!(!output.contains("KEY-READ"), "{output}");
    assert!(!output.contains("SSH-DIR"), "{output}");
    assert!(!output.contains("PUSHED"), "{output}");
    assert_eq!(pushed("refused"), "");

    // The alternative: one key of the agents' own, in a directory granted
    // read-only, the repository's `core.sshCommand` pointing ssh at it.
    std::fs::write(alt.join("known_hosts"), &known).unwrap();
    std::fs::write(
        alt.join("config"),
        format!(
            "Host gitbox\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  IdentityFile {a}/deploy\n  IdentitiesOnly yes\n  UserKnownHostsFile {a}/known_hosts\n",
            a = alt.display()
        ),
    )
    .unwrap();
    let fresh = Workspace::new();
    let command = leak(format!(
        "export HOME='{h}'; git init -q r && cd r && git config core.sshCommand 'ssh -F {a}/config' \
         && git commit --allow-empty -q -m alternative && git remote add origin gitbox:{remote} \
         && git push -q origin HEAD:refs/heads/alternative && echo PUSHED; echo END",
        h = home.display(),
        a = alt.display(),
        remote = remote.display()
    ));
    let (output, _) = run_shell(
        &fresh,
        home_setup(
            &paths,
            &[
                "--set",
                "sandbox.ssh_keys=false",
                "--confinement-read",
                alt.to_str().unwrap(),
            ],
        ),
        json!({ "command": command }),
    )
    .await;
    assert!(output.contains("PUSHED"), "{output}");
    assert_eq!(pushed("alternative"), "alternative");

    // The setting on and the user's own `core.sshCommand` naming a second
    // key, with `~` and a quoted option, which the sshd alone accepts now:
    // the push goes with that key (the user's command runs, its `-i`
    // first), through our config and known hosts (its `gitbox` and the
    // host's key are only there). The shell's `HOME` is the daemon's.
    let other = home.join(".ssh/other_key");
    host_run(
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "other",
            "-f",
            other.to_str().unwrap(),
        ],
    );
    std::fs::write(&authorized, public(&other)).unwrap();
    let fresh = Workspace::new();
    let command = leak(format!(
        "echo \"SANDBOX-HOME=[$HOME]\"; export HOME='{h}'; git init -q r && cd r \
         && git config core.sshCommand 'ssh -i ~/.ssh/other_key -o \"IdentitiesOnly yes\"' \
         && git commit --allow-empty -q -m own && git remote add origin gitbox:{remote} \
         && git push -q origin HEAD:refs/heads/own && echo PUSHED; echo END",
        h = home.display(),
        remote = remote.display()
    ));
    let (output, _) = run_shell(
        &fresh,
        home_setup(&paths, &[]),
        json!({ "command": command }),
    )
    .await;
    let daemon_home = std::env::var("HOME").unwrap();
    assert!(
        output.contains(&format!("SANDBOX-HOME=[{daemon_home}]")),
        "{output}"
    );
    assert!(output.contains("PUSHED"), "{output}");
    assert_eq!(pushed("own"), "own");
    drop(sshd);
}
