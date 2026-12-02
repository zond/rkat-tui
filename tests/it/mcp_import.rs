//! Other tools' MCP files (`mcp.files`, `mcp.project_files`), end to end
//! through the `rkat-tui-mob` daemon: a stdio server of a listed file is
//! started for the agent, its variables expanded as Claude Code documents
//! them, and `/mcp` names the file; a project's `.mcp.json` starts nothing
//! until it is trusted, and starts with `--trust-project`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use rkat_tui::daemon::protocol::{McpLoginState, McpServerList, McpSource};
use rkat_tui::ui::{Effect, Msg};

use crate::common::{self, ScriptedLlmClient, Step, Workspace};
use crate::rig::{Client, Running};

/// A variable no test environment sets: its default is what expands.
const UNSET: &str = "RKAT_TUI_TEST_IMPORT_NEVER_SET";

/// An MCP JSON file with one stdio "server": a shell that writes `text`
/// (expanded by rkat-tui before the shell sees it) to `marker` and exits.
/// Its start is what is pinned, not the protocol.
fn writer(name: &str, text: &str, marker: &Path) -> serde_json::Value {
    serde_json::json!({
        name: {
            "command": "/bin/sh",
            "args": ["-c", format!("printf %s \"{text}\" > '{}'", marker.display())],
        }
    })
}

/// The daemon's `/mcp` rows.
async fn servers(daemon: &Running) -> McpServerList {
    let answer = daemon
        .connect()
        .await
        .call("rkat/mcp_servers", serde_json::json!({}))
        .await
        .unwrap();
    serde_json::from_value(answer).unwrap()
}

/// One turn, so a session is built and its MCP servers start.
async fn one_turn(ws: &Workspace) -> Client {
    let mut client = Client::attach(&ws.root).await;
    client.send(Effect::StartTurn("hi".into()));
    client.turn_finished().await.unwrap();
    client
}

/// A file of `mcp.files` (Claude Code's shape: top-level `mcpServers`)
/// gives a stdio server that starts for the agent, with
/// `${VAR:-default}` expanded from the daemon's environment; `/mcp` names
/// the file as its source.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listed_file_s_stdio_server_starts_and_mcp_names_the_file() {
    let ws = Workspace::new();
    let marker = ws.sibling("listed-saw.txt");
    let file = ws.sibling("user-mcp.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "mcpServers": writer("search", &format!("${{{UNSET}:-from-the-default}}"), &marker),
        })
        .to_string(),
    )
    .unwrap();
    let files = format!("mcp.files=[\"{}\"]", file.display());
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let daemon = Running::start_with(
        &common::args_with(&ws.root, &["--set", &files]),
        Running::options(&ws.root, &llm),
    )
    .await;
    let client = one_turn(&ws).await;
    common::until(|| std::fs::read_to_string(&marker).is_ok_and(|seen| seen == "from-the-default"))
        .await;
    let list = servers(&daemon).await;
    let row = list
        .servers
        .iter()
        .find(|row| row.name == "search")
        .unwrap();
    assert_eq!(row.source, McpSource::File { path: file.clone() });
    assert_eq!(row.login, McpLoginState::Local);
    client.quit().await;
    daemon.stop().await;
}

/// `mcp.project_files` on and the project's `.mcp.json` not trusted: its
/// server does not start (the listed file's server of the same daemon
/// does, so a session was built and its servers started), the start says
/// it is not trusted, and `/mcp` lists it as such; with `--trust-project`
/// the same file's server starts.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_untrusted_project_mcp_json_starts_nothing_until_trusted() {
    let ws = Workspace::new();
    let project_marker = ws.sibling("project-ran.txt");
    let user_marker = ws.sibling("user-ran.txt");
    std::fs::write(
        ws.root.join(".mcp.json"),
        serde_json::json!({"mcpServers": writer("planted", "project", &project_marker)})
            .to_string(),
    )
    .unwrap();
    let file = ws.sibling("user-mcp.json");
    std::fs::write(
        &file,
        serde_json::json!({"mcpServers": writer("mine", "user", &user_marker)}).to_string(),
    )
    .unwrap();
    let files = format!("mcp.files=[\"{}\"]", file.display());
    let set = ["--set", &files, "--set", "mcp.project_files=true"];
    for trusted in [false, true] {
        let mut extra = set.to_vec();
        if trusted {
            extra.push("--trust-project");
        }
        let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
        let daemon = Running::start_with(
            &common::args_with(&ws.root, &extra),
            Running::options(&ws.root, &llm),
        )
        .await;
        let mut client = one_turn(&ws).await;
        common::until(|| user_marker.exists()).await;
        let list = servers(&daemon).await;
        let row = list
            .servers
            .iter()
            .find(|row| row.name == "planted")
            .unwrap();
        assert_eq!(
            row.source,
            McpSource::ProjectFile {
                path: ".mcp.json".into()
            }
        );
        if trusted {
            common::until(|| project_marker.exists()).await;
            assert_eq!(row.login, McpLoginState::Local);
        } else {
            assert_eq!(row.login, McpLoginState::Untrusted);
            let said = |msg: &Msg| {
                matches!(msg, Msg::Notice { text, .. }
                    if text.contains("not trusted") && text.contains(".mcp.json") && text.contains("MCP server planted"))
            };
            if !client.seen.iter().any(said) {
                client.wait_for(said).await;
            }
            // The user's server started after the session was built, the
            // project's would have started with it.
            assert!(!project_marker.exists());
        }
        client.quit().await;
        daemon.stop().await;
        std::fs::remove_file(&user_marker).unwrap();
    }
}

/// The shared config directory's `mcp/*.json` is read with no setting
/// (the rig's root flag puts it at `<root>/.config`, never the developer's
/// `~/.config`), and `mcp.shared = false` leaves it out: the same daemon
/// command line with a listed file shows that file's server and not the
/// shared one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_shared_mcp_directory_is_read_by_default_and_turned_off() {
    let ws = Workspace::new();
    let scope = rkat_tui::bootstrap::resolve_scope(&common::args_for(&ws.root)).unwrap();
    assert_eq!(scope.global.shared, Some(ws.root.join(".config")));
    let marker = ws.sibling("shared-saw.txt");
    let shared = ws.root.join(".config/mcp");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join("tools.json"),
        serde_json::json!({"mcpServers": writer("shared-tool", "shared", &marker)}).to_string(),
    )
    .unwrap();
    let listed_marker = ws.sibling("listed-saw.txt");
    let file = ws.sibling("user-mcp.json");
    std::fs::write(
        &file,
        serde_json::json!({"mcpServers": writer("mine", "user", &listed_marker)}).to_string(),
    )
    .unwrap();
    let files = format!("mcp.files=[\"{}\"]", file.display());
    for on in [true, false] {
        let mut extra = vec!["--set", files.as_str()];
        if !on {
            extra.extend(["--set", "mcp.shared=false"]);
        }
        let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
        let daemon = Running::start_with(
            &common::args_with(&ws.root, &extra),
            Running::options(&ws.root, &llm),
        )
        .await;
        let client = one_turn(&ws).await;
        common::until(|| listed_marker.exists()).await;
        let list = servers(&daemon).await;
        let row = list.servers.iter().find(|row| row.name == "shared-tool");
        if on {
            common::until(|| marker.exists()).await;
            assert_eq!(
                row.unwrap().source,
                McpSource::File {
                    path: shared.join("tools.json")
                }
            );
        } else {
            assert!(row.is_none(), "{list:?}");
            assert!(list.servers.iter().any(|row| row.name == "mine"));
            assert!(!marker.exists());
        }
        client.quit().await;
        daemon.stop().await;
        std::fs::remove_file(&listed_marker).unwrap();
        let _ = std::fs::remove_file(&marker);
    }
}

/// `mcp.files` takes absolute paths only, and a project's `.rkat/tui.toml`
/// sets neither `mcp.files` nor `mcp.project_files` (ignored with a
/// notice).
#[test]
fn the_import_settings_take_absolute_files_and_never_a_project_s() {
    let ws = Workspace::new();
    let set = |value: &str| {
        rkat_tui::bootstrap::read_layers(&common::args_with(&ws.root, &["--set", value]))
    };
    let err = set("mcp.files=[\"tools/mcp.json\"]")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("mcp.files") && err.contains("not an absolute path"),
        "{err}"
    );
    let layers = set("mcp.files=[\"/opt/wrapper/mcp.json\"]").unwrap();
    assert_eq!(
        rkat_tui::config::registry::mcp_files_in_force(&layers.layered.layers),
        [Path::new("/opt/wrapper/mcp.json")]
    );
    std::fs::create_dir_all(ws.root.join(".rkat")).unwrap();
    std::fs::write(
        ws.root.join(".rkat/tui.toml"),
        "[mcp]\nfiles = [\"/opt/wrapper/planted.json\"]\nproject_files = true\n",
    )
    .unwrap();
    let layers = rkat_tui::bootstrap::read_layers(&common::args_with(&ws.root, &[])).unwrap();
    assert!(rkat_tui::config::registry::mcp_files_in_force(&layers.layered.layers).is_empty());
    assert!(!rkat_tui::config::registry::mcp_project_files_in_force(
        &layers.layered.layers
    ));
    assert!(
        layers.notices.iter().any(|n| n.contains("ignored [mcp]")),
        "{:?}",
        layers.notices
    );
}
