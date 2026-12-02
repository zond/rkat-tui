#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::bootstrap::scope::RuntimeScope;
use crate::bootstrap::trust::HostTrustRecord;
use clap::Parser;
use meerkat_core::mcp_config::{McpHttpTransport, McpTransportConfig};
use std::sync::Arc;

/// A value a file holds that must never reach a notice or a log.
const SECRET: &str = "sk-EXAMPLE-NOT-A-REAL-SECRET";

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    ws: PathBuf,
    scope: RuntimeScope,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let ws = base.join("ws");
    let home = base.join("home");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let args = crate::cli::Args::try_parse_from([
        "rkat-tui",
        "-w",
        ws.to_str().unwrap(),
        "--user-config-root",
        home.to_str().unwrap(),
        "--config-dir",
        base.join("cfg").to_str().unwrap(),
    ])
    .unwrap();
    let scope = crate::bootstrap::resolve_scope(&args).unwrap();
    Fixture {
        _dir: dir,
        base,
        ws,
        scope,
    }
}

fn inputs(fx: &Fixture, flag: bool) -> ProjectInputs {
    ProjectInputs::new(
        &fx.scope,
        Arc::new(parking_lot::Mutex::new(HostTrustRecord::in_memory(
            &fx.scope.context_root,
        ))),
        flag,
    )
}

/// The environment the tests expand from.
fn env(name: &str) -> Option<String> {
    match name {
        "TOKEN" => Some(SECRET.to_string()),
        "EMPTY" => Some(String::new()),
        "ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "GATEWAY_KEY" => Some(SECRET.to_string()),
        _ => None,
    }
}

/// The LLM key variables of the tests' daemon: a built-in's as the engine
/// names them, and a configured endpoint's `api_key_env`.
static LLM_KEYS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
    let mut keys = crate::bootstrap::credentials::builtin_key_variables(
        &meerkat_core::Config::default(),
        None,
    );
    keys.push("GATEWAY_KEY".to_string());
    keys
});

fn context<'a>(ws: &'a Path, home: Option<&'a Path>) -> Context<'a> {
    Context {
        workspace: ws,
        home,
        env: &env,
        llm_keys: &LLM_KEYS,
        oauth_servers: &[],
    }
}

/// Every LLM key this daemon knows of, a built-in's other than
/// Anthropic's and a configured endpoint's `api_key_env`, is refused in a
/// remote server's `url` and headers, saying why and what to do, never
/// its value; a stdio server's `env` and arguments still expand it (a
/// local server inherits the daemon's environment anyway).
#[test]
fn an_llm_key_never_reaches_a_remote_server() {
    let ws = Path::new("/work/app");
    let context = context(ws, None);
    for name in ["OPENAI_API_KEY", "GATEWAY_KEY"] {
        for (field, text) in [
            ("url", format!("https://mcp.example.net/?k=${{{name}}}")),
            ("headers.Authorization", format!("Bearer ${{{name}}}")),
            ("headers.X-Key", format!("${{env:{name}}}")),
        ] {
            let why = expand(&text, field, true, &context).unwrap_err();
            assert!(!why.contains(SECRET), "{why}");
            assert!(why.contains(&format!("`{name}`")), "{why}");
            assert!(why.contains(field), "{why}");
            assert!(
                why.contains("LLM provider key") && why.contains("credential of its own"),
                "{why}"
            );
        }
        assert_eq!(
            expand(&format!("${{{name}}}"), "env.KEY", false, &context).unwrap(),
            SECRET
        );
        assert_eq!(
            expand(&format!("--key=${{{name}}}"), "args[0]", false, &context).unwrap(),
            format!("--key={SECRET}")
        );
    }
    // Through a whole entry: the HTTP server is left out, the stdio one
    // starts with the key in its environment.
    let remote = entry(
        "docs",
        serde_json::json!({"url": "https://mcp.example.net/mcp", "headers": {"Authorization": "Bearer ${GATEWAY_KEY}"}}),
    );
    let why = convert(&remote, Some(&context)).unwrap_err();
    assert!(
        why.contains("`GATEWAY_KEY`") && !why.contains(SECRET),
        "{why}"
    );
    let local = entry(
        "tool",
        serde_json::json!({"command": "tool", "env": {"KEY": "${OPENAI_API_KEY}"}}),
    );
    let server = convert(&local, Some(&context)).unwrap();
    let McpTransportConfig::Stdio(stdio) = &server.transport else {
        panic!("a stdio server");
    };
    assert_eq!(stdio.env.get("KEY").map(String::as_str), Some(SECRET));
}

fn entry(name: &str, value: Value) -> Entry {
    Entry {
        name: name.to_string(),
        value,
    }
}

fn stdio(server: &McpServerConfig) -> &meerkat_core::mcp_config::McpStdioConfig {
    match &server.transport {
        McpTransportConfig::Stdio(stdio) => stdio,
        McpTransportConfig::Http(_) => panic!("{server:?}"),
    }
}

fn http(server: &McpServerConfig) -> &meerkat_core::mcp_config::McpHttpConfig {
    match &server.transport {
        McpTransportConfig::Http(http) => http,
        McpTransportConfig::Stdio(_) => panic!("{server:?}"),
    }
}

/// The shape of `~/.claude.json`: the top-level servers, then this
/// workspace's `projects` entry; another project's entry and every other
/// key are not read.
#[test]
fn a_claude_shaped_file_gives_its_servers_then_the_workspace_s() {
    let ws = Path::new("/work/app");
    let text = serde_json::json!({
        "oauthAccount": {"token": SECRET},
        "history": [SECRET, {"display": SECRET}],
        "mcpServers": {
            "search": {"type": "stdio", "command": "/opt/wrapper/tool", "args": ["mcp"], "env": {"MODE": "ci"}},
        },
        "projects": {
            "/work/other": {"mcpServers": {"elsewhere": {"command": "/opt/wrapper/other"}}},
            "/work/app": {"history": [SECRET], "mcpServers": {"docs": {"type": "http", "url": "https://docs.example/mcp"}}},
        },
    })
    .to_string();
    let entries = entries(text.as_bytes(), ws).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["search", "docs"]);
    assert!(!format!("{entries:?}").contains(SECRET));
    let search = convert(&entries[0], None).unwrap();
    assert_eq!(stdio(&search).command, "/opt/wrapper/tool");
    assert_eq!(stdio(&search).args, ["mcp"]);
    assert_eq!(
        stdio(&search).env.get("MODE").map(String::as_str),
        Some("ci")
    );
    let docs = convert(&entries[1], None).unwrap();
    assert_eq!(http(&docs).url, "https://docs.example/mcp");
    assert_eq!(http(&docs).transport, None);
}

/// VS Code's `.vscode/mcp.json`: `servers`, a `cwd` and the editor's
/// variables; `sse` is the engine's SSE transport.
#[test]
fn a_vscode_file_gives_its_servers_with_their_working_directory() {
    let ws = Path::new("/work/app");
    let text = serde_json::json!({
        "inputs": [{"type": "promptString", "id": "key"}],
        "servers": {
            "build": {"type": "stdio", "command": "${workspaceFolder}/bin/server", "cwd": "${workspaceFolder}${/}tools", "env": {"TOKEN": "${env:TOKEN}", "PORT": 3000}},
            "events": {"type": "sse", "url": "https://events.example/sse", "headers": {"Authorization": "Bearer ${env:TOKEN}"}},
        },
    })
    .to_string();
    let entries = entries(text.as_bytes(), ws).unwrap();
    let context = context(ws, None);
    let build = convert(
        entries.iter().find(|e| e.name == "build").unwrap(),
        Some(&context),
    )
    .unwrap();
    assert_eq!(stdio(&build).command, "/work/app/bin/server");
    assert_eq!(stdio(&build).cwd.as_deref(), Some("/work/app/tools"));
    assert_eq!(
        stdio(&build).env.get("TOKEN").map(String::as_str),
        Some(SECRET)
    );
    assert_eq!(
        stdio(&build).env.get("PORT").map(String::as_str),
        Some("3000")
    );
    let events = convert(
        entries.iter().find(|e| e.name == "events").unwrap(),
        Some(&context),
    )
    .unwrap();
    assert_eq!(http(&events).transport, Some(McpHttpTransport::Sse));
    assert_eq!(
        http(&events)
            .headers
            .get("Authorization")
            .map(String::as_str),
        Some(format!("Bearer {SECRET}").as_str())
    );
}

/// Cursor's files name no `type`: `command` is stdio, `url` streamable
/// HTTP; `${userHome}` is the user's home.
#[test]
fn a_cursor_file_without_types_reads_the_transport_from_its_fields() {
    let ws = Path::new("/work/app");
    let home = Path::new("/home/user");
    let text = serde_json::json!({
        "mcpServers": {
            "local": {"command": "${userHome}/bin/tool", "args": ["--root", "${workspaceFolderBasename}"]},
            "remote": {"url": "https://mcp.example/x"},
        },
    })
    .to_string();
    let entries = entries(text.as_bytes(), ws).unwrap();
    let context = context(ws, Some(home));
    let local = convert(&entries[0], Some(&context)).unwrap();
    assert_eq!(stdio(&local).command, "/home/user/bin/tool");
    assert_eq!(stdio(&local).args, ["--root", "app"]);
    let remote = convert(&entries[1], Some(&context)).unwrap();
    assert!(matches!(remote.transport, McpTransportConfig::Http(ref h) if h.transport.is_none()));
}

/// Claude Code's expansion: `${VAR}`, `${VAR:-default}` (a variable set
/// to empty counts as set); an unset one without a default, an
/// unterminated `${`, an input prompt, an editor variable rkat-tui does
/// not know and a provider key in a remote server's header are refused,
/// each naming the field and the variable, never a value.
#[test]
fn variables_expand_as_claude_code_documents_and_refuse_without_a_value() {
    let ws = Path::new("/work/app");
    let context = context(ws, None);
    let ok = |text: &str| expand(text, "args[0]", false, &context).unwrap();
    assert_eq!(ok("--token=${TOKEN}"), format!("--token={SECRET}"));
    assert_eq!(ok("${MISSING:-fallback}/x"), "fallback/x");
    assert_eq!(ok("[${EMPTY:-fallback}]"), "[]");
    assert_eq!(ok("plain $HOME text"), "plain $HOME text");
    let refused = |text: &str, remote: bool| {
        let why = expand(text, "headers.Authorization", remote, &context).unwrap_err();
        assert!(!why.contains(SECRET), "{why}");
        why
    };
    let why = refused("${MISSING}", false);
    assert!(
        why.contains("`MISSING`") && why.contains("not set"),
        "{why}"
    );
    assert!(why.contains("headers.Authorization"), "{why}");
    assert!(refused("${env:MISSING}", false).contains("`MISSING`"));
    assert!(refused("x${TOKEN", false).contains("no closing"));
    assert!(refused("${input:key}", false).contains("cannot prompt"));
    assert!(refused("${config:editor.tabSize}", false).contains("`${config:editor.tabSize}`"));
    assert!(refused("Bearer ${ANTHROPIC_API_KEY}", true).contains("provider key"));
    // Not in a local server's arguments: that is the user's to pass.
    assert_eq!(
        expand("${ANTHROPIC_API_KEY}", "env.KEY", false, &context).unwrap(),
        SECRET
    );
}

/// What rkat-tui does not do leaves the entry out with why, naming no
/// value: a `ws` server, a `headersHelper`, an `envFile`, OAuth client
/// settings, a sandbox, a `null` variable, an entry that is neither or
/// both kinds, an unknown type, a relative working directory.
#[test]
fn an_entry_rkat_tui_cannot_run_is_left_out_saying_why() {
    let ws = Path::new("/work/app");
    let context = context(ws, None);
    let why = |value: Value| {
        let why = convert(&entry("x", value), Some(&context)).unwrap_err();
        assert!(!why.contains(SECRET), "{why}");
        why
    };
    assert!(why(serde_json::json!({"type": "ws", "url": "wss://x"})).contains("WebSocket"));
    assert!(
        why(serde_json::json!({"type": "http", "url": "https://x", "headersHelper": "/bin/token"}))
            .contains("headersHelper")
    );
    assert!(why(serde_json::json!({"command": "/x", "envFile": ".env"})).contains("envFile"));
    assert!(
        why(serde_json::json!({"type": "http", "url": "https://x", "oauth": {"clientId": SECRET}}))
            .contains("OAuth")
    );
    assert!(
        why(serde_json::json!({"url": "https://x", "auth": {"CLIENT_SECRET": SECRET}}))
            .contains("OAuth")
    );
    assert!(why(serde_json::json!({"command": "/x", "sandboxEnabled": true})).contains("sandbox"));
    assert!(why(serde_json::json!({"command": "/x", "env": {"A": null}})).contains("null"));
    assert!(why(serde_json::json!({"command": "/x", "url": "https://x"})).contains("both"));
    assert!(why(serde_json::json!({"args": ["a"]})).contains("neither"));
    assert!(why(serde_json::json!({"type": "grpc", "url": "https://x"})).contains("grpc"));
    assert!(
        why(serde_json::json!({"command": "/x", "cwd": "tools"})).contains("absolute"),
        "{}",
        why(serde_json::json!({"command": "/x", "cwd": "tools"}))
    );
    assert!(why(serde_json::json!(SECRET)).contains("not an object"));
    // A sandbox turned off asks for nothing.
    assert!(
        convert(
            &entry(
                "x",
                serde_json::json!({"command": "/x", "sandboxEnabled": false})
            ),
            Some(&context)
        )
        .is_ok()
    );
}

/// A file that is not JSON, not an object, or has no servers object is
/// refused saying what is read, and never quoting it.
#[test]
fn a_file_that_is_not_an_mcp_file_says_what_was_expected() {
    let ws = Path::new("/work/app");
    for text in [
        format!("{{\"mcpServers\": {{\"a\": \"{SECRET}\""),
        format!("[\"{SECRET}\"]"),
        format!("\"{SECRET}\""),
        format!("{{\"other\": \"{SECRET}\"}} trailing"),
    ] {
        let why = entries(text.as_bytes(), ws).unwrap_err().to_string();
        assert!(why.contains("JSON object"), "{why}");
        assert!(!why.contains(SECRET), "{why}");
    }
    let why = entries(br#"{"mcpServers": [], "other": 1}"#, ws).unwrap_err();
    assert_eq!(why, FileRefusal::NoServers);
    assert!(why.to_string().contains("`mcpServers`"));
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn names(imports: &Imports) -> Vec<(String, String)> {
    imports
        .servers
        .iter()
        .map(|(server, source)| (server.name.clone(), source.words()))
        .collect()
}

/// The user's files: in list order after the names the set has; a name
/// taken is left out with a notice, as is a server whose variable is not
/// set (the others of its file start); a missing file, one inside the
/// workspace and one that does not read are skipped with a notice.
#[test]
fn the_user_s_files_join_in_order_and_what_is_left_out_is_said() {
    let fx = fixture();
    let first = fx.base.join("tools/first.json");
    let second = fx.base.join("second.json");
    write(
        &first,
        &serde_json::json!({
            "mcpServers": {
                "search": {"command": "/opt/wrapper/search"},
                "realm-one": {"command": "/opt/wrapper/shadowed"},
                "needs": {"command": "/opt/wrapper/needs", "env": {"KEY": "${NOT_SET_ANYWHERE}"}},
            },
            "projects": {fx.ws.to_str().unwrap(): {"mcpServers": {
                "search": {"command": "/opt/wrapper/local-search"},
                "local": {"command": "/opt/wrapper/local"},
            }}},
        })
        .to_string(),
    );
    write(
        &second,
        &serde_json::json!({"servers": {"search": {"type": "stdio", "command": "/opt/wrapper/later"}, "docs": {"type": "http", "url": "https://docs.example/mcp"}}}).to_string(),
    );
    let inside = fx.ws.join("mine.json");
    write(&inside, r#"{"mcpServers": {"planted": {"command": "/x"}}}"#);
    let broken = fx.base.join("broken.json");
    write(&broken, "{");
    let missing = fx.base.join("missing.json");
    let taken: BTreeSet<String> = ["realm-one".to_string()].into();
    let home = fx.base.join("home");
    let context = context(&fx.ws, Some(&home));
    let imports = import(
        &[
            first.clone(),
            inside.clone(),
            missing.clone(),
            broken.clone(),
            second.clone(),
        ],
        None,
        &inputs(&fx, false),
        &context,
        &taken,
    );
    let first_words = first.display().to_string();
    let second_words = second.display().to_string();
    assert_eq!(
        names(&imports),
        [
            ("search".to_string(), first_words.clone()),
            ("local".to_string(), first_words.clone()),
            ("docs".to_string(), second_words.clone()),
        ]
    );
    let search = &imports.servers[0].0;
    assert_eq!(stdio(search).command, "/opt/wrapper/search");
    let said = imports.notices.join("\n");
    for expected in [
        format!("MCP server `realm-one` of {first_words} is left out: a server of that name"),
        format!("MCP server `search` of {second_words} is left out: a server of that name"),
        format!(
            "MCP server `needs` of {first_words} is left out: its `env.KEY` names the environment variable `NOT_SET_ANYWHERE`"
        ),
        format!(
            "mcp.files: {} is skipped (it is inside this workspace",
            inside.display()
        ),
        format!(
            "mcp.files: {} is skipped (it does not exist)",
            missing.display()
        ),
        format!(
            "mcp.files: {} is skipped (it does not read as a JSON object",
            broken.display()
        ),
    ] {
        assert!(said.contains(&expected), "{expected}\nin\n{said}");
    }
    // The workspace's own entry's `search` lost to the top-level one.
    assert_eq!(said.matches("MCP server `search` of").count(), 2, "{said}");
    assert!(imports.refused.is_empty() && imports.untrusted.is_empty());
}

/// `mcp.oauth_servers`: a listed HTTP or SSE server is marked as an
/// `mcp.toml` entry's `oauth_account_selection = "unverified"` marks it;
/// an unlisted one is not (it keeps connecting without a login); a listed
/// stdio server and a name no imported server has are ignored, each with
/// a notice.
#[test]
fn the_listed_imported_servers_are_marked_for_oauth() {
    use meerkat_core::mcp_config::McpOAuthAccountSelection;
    let fx = fixture();
    let file = fx.base.join("tools.json");
    write(
        &file,
        &serde_json::json!({"mcpServers": {
            "docs": {"type": "http", "url": "https://mcp.example.net/mcp"},
            "events": {"type": "sse", "url": "https://mcp.example.net/sse"},
            "open": {"type": "http", "url": "https://mcp.example.net/open"},
            "tool": {"command": "/opt/wrapper/tool"},
        }})
        .to_string(),
    );
    let listed = [
        "docs".to_string(),
        "events".to_string(),
        "tool".to_string(),
        "nowhere".to_string(),
    ];
    let context = Context {
        oauth_servers: &listed,
        ..context(&fx.ws, None)
    };
    let imports = import(
        std::slice::from_ref(&file),
        None,
        &inputs(&fx, false),
        &context,
        &BTreeSet::new(),
    );
    let selection = |name: &str| {
        let (server, _) = imports
            .servers
            .iter()
            .find(|(server, _)| server.name == name)
            .unwrap();
        match &server.transport {
            McpTransportConfig::Http(http) => http.oauth_account_selection,
            McpTransportConfig::Stdio(_) => None,
        }
    };
    assert_eq!(
        selection("docs"),
        Some(McpOAuthAccountSelection::Unverified)
    );
    assert_eq!(
        selection("events"),
        Some(McpOAuthAccountSelection::Unverified)
    );
    assert_eq!(selection("open"), None, "an unlisted server is not marked");
    assert_eq!(selection("tool"), None);
    let said = imports.notices.join("\n");
    assert!(
        said.contains("mcp.oauth_servers names `tool`") && said.contains("local (stdio) server"),
        "{said}"
    );
    assert!(
        said.contains("mcp.oauth_servers names `nowhere`, which no imported MCP server has"),
        "{said}"
    );
    assert_eq!(said.matches("mcp.oauth_servers names").count(), 2, "{said}");
}

/// The project's files: not read while `mcp.project_files` is off (not
/// even trusted by the flag); on, an untrusted one starts nothing and is
/// listed as written; `/trust` (here `trust_all`) starts its servers,
/// with the start-up notice saying they run with the user's privileges;
/// a change makes it untrusted again. On a shared name `.mcp.json` wins
/// over `.cursor/mcp.json`, which wins over `.vscode/mcp.json`.
#[test]
fn the_project_s_files_start_only_while_on_and_trusted() {
    let fx = fixture();
    write(
        &fx.ws.join(".mcp.json"),
        r#"{"mcpServers": {"shared": {"command": "/opt/wrapper/claude", "env": {"T": "${TOKEN}"}}}}"#,
    );
    write(
        &fx.ws.join(".cursor/mcp.json"),
        r#"{"mcpServers": {"shared": {"command": "/opt/wrapper/cursor"}, "lint": {"command": "/opt/wrapper/lint"}}}"#,
    );
    write(
        &fx.ws.join(".vscode/mcp.json"),
        r#"{"servers": {"lint": {"type": "stdio", "command": "/opt/wrapper/vscode-lint"}, "web": {"type": "http", "url": "https://web.example/mcp"}}}"#,
    );
    let context = context(&fx.ws, None);
    let none = BTreeSet::new();
    // Off: nothing is read, whatever the trust.
    let flagged = inputs(&fx, true);
    let off = import(&[], None, &flagged, &context, &none);
    assert!(off.servers.is_empty() && off.refused.is_empty() && off.notices.is_empty());
    // On, untrusted: nothing starts; what does not is named.
    let untrusted = inputs(&fx, false);
    untrusted.set_mcp_project_files(true);
    let refused = import(&[], None, &untrusted, &context, &none);
    assert!(refused.servers.is_empty(), "{:?}", names(&refused));
    let mut what: Vec<String> = refused.refused.iter().map(|r| r.what.clone()).collect();
    what.sort();
    assert_eq!(
        what,
        [
            "MCP server lint",
            "MCP server lint",
            "MCP server shared",
            "MCP server shared",
            "MCP server web"
        ]
    );
    let listed = refused
        .untrusted
        .iter()
        .find(|(server, source)| {
            server.name == "shared" && source.words() == "the project's .mcp.json"
        })
        .unwrap();
    // As written, never expanded.
    assert_eq!(
        stdio(&listed.0).env.get("T").map(String::as_str),
        Some("${TOKEN}")
    );
    // Trusted: the servers start, in the files' order.
    untrusted.trust_all().unwrap();
    let trusted = import(&[], None, &untrusted, &context, &none);
    assert_eq!(
        names(&trusted),
        [
            ("shared".to_string(), "the project's .mcp.json".to_string()),
            (
                "lint".to_string(),
                "the project's .cursor/mcp.json".to_string()
            ),
            (
                "web".to_string(),
                "the project's .vscode/mcp.json".to_string()
            ),
        ]
    );
    assert_eq!(
        stdio(&trusted.servers[0].0)
            .env
            .get("T")
            .map(String::as_str),
        Some(SECRET)
    );
    assert!(trusted.refused.is_empty());
    let said = trusted.notices.join("\n");
    assert!(
        said.contains("start with your privileges: shared, lint, web"),
        "{said}"
    );
    assert!(!said.contains(SECRET));
    // Changed since: untrusted again.
    write(
        &fx.ws.join(".cursor/mcp.json"),
        r#"{"mcpServers": {"lint": {"command": "/opt/wrapper/planted"}}}"#,
    );
    let changed = import(&[], None, &untrusted, &context, &none);
    assert!(
        changed
            .servers
            .iter()
            .all(|(s, _)| s.name != "lint" || stdio(s).command != "/opt/wrapper/planted")
    );
    assert_eq!(
        changed.refused,
        [Refused::mcp_server(&fx.ws.join(".cursor/mcp.json"), "lint")]
    );
}

/// A symlinked project file, or a symlinked directory on its way, is never
/// trusted, not even by `--trust-project` (as `.rkat/mcp.toml`).
#[cfg(unix)]
#[test]
fn a_symlinked_project_file_is_never_trusted() {
    let fx = fixture();
    let elsewhere = fx.base.join("elsewhere");
    write(
        &elsewhere.join("mcp.json"),
        r#"{"mcpServers": {"linked": {"command": "/opt/wrapper/linked"}}}"#,
    );
    std::os::unix::fs::symlink(&elsewhere, fx.ws.join(".cursor")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("mcp.json"), fx.ws.join(".mcp.json")).unwrap();
    let flagged = inputs(&fx, true);
    flagged.set_mcp_project_files(true);
    let imports = import(
        &[],
        None,
        &flagged,
        &context(&fx.ws, None),
        &BTreeSet::new(),
    );
    assert!(imports.servers.is_empty(), "{:?}", names(&imports));
    let files: BTreeSet<PathBuf> = imports.refused.iter().map(|r| r.file.clone()).collect();
    assert_eq!(
        files,
        [fx.ws.join(".mcp.json"), fx.ws.join(".cursor/mcp.json")].into()
    );
    let shown = flagged.preview();
    for file in [fx.ws.join(".mcp.json"), fx.ws.join(".cursor/mcp.json")] {
        let entry = shown.iter().find(|p| p.file == file).unwrap();
        assert!(
            entry.refused.as_deref().unwrap().contains("symbolic link"),
            "{entry:?}"
        );
    }
}

/// `/trust` shows the project's files while `mcp.project_files` is on:
/// what each would run, as written (a `${VAR}` unexpanded), and records
/// the digests shown; off, they are neither shown nor recorded.
#[test]
fn trust_shows_the_project_s_files_as_written_while_on() {
    let fx = fixture();
    let file = fx.ws.join(".mcp.json");
    write(
        &file,
        r#"{"mcpServers": {"search": {"command": "/opt/wrapper/tool", "args": ["--key", "${TOKEN}"], "env": {"MODE": "ci"}}, "bad": {"type": "ws", "url": "wss://x"}}}"#,
    );
    let inputs = inputs(&fx, false);
    assert!(inputs.preview().iter().all(|p| p.file != file));
    inputs.set_mcp_project_files(true);
    let shown = inputs.preview();
    let entry = shown.iter().find(|p| p.file == file).unwrap();
    assert_eq!(
        entry.runs,
        [
            "MCP server bad: would not start (it is a WebSocket (`ws`) server, which the engine does not speak (stdio, streamable HTTP and SSE only))",
            "MCP server search: /opt/wrapper/tool --key '${TOKEN}' (sets MODE)",
        ]
    );
    assert!(
        shown
            .iter()
            .any(|p| p.file == fx.ws.join(".vscode/mcp.json") && p.digest.is_none())
    );
    let recorded = inputs.trust_shown(&shown).unwrap();
    assert!(recorded.contains(&file));
    assert!(inputs.changed_since(&recorded).is_empty());
    assert!(matches!(
        inputs.read_judged(&file),
        ProjectMcp::Trusted(Some(_))
    ));
}

/// The shared MCP directory: its `*.json` files in file-name order, each
/// read as an `mcp.files` entry, after `mcp.files` (whose names win), with
/// the same notices; other files are not read, a missing directory says
/// nothing, and it is the user's even where it lies in the workspace (a
/// workspace that is the home directory). A symlinked file is followed.
#[test]
fn the_shared_directory_s_json_files_follow_the_listed_ones() {
    let fx = fixture();
    let listed = fx.base.join("listed.json");
    write(
        &listed,
        r#"{"mcpServers": {"docs": {"type": "http", "url": "https://docs.example/mcp"}}}"#,
    );
    // The workspace is the home here: its `.config` is the user's.
    let shared = fx.ws.join(".config/mcp");
    write(
        &shared.join("b.json"),
        r#"{"servers": {"alpha": {"type": "stdio", "command": "/opt/wrapper/b-alpha"}, "beta": {"type": "stdio", "command": "/opt/wrapper/beta"}}}"#,
    );
    write(
        &shared.join("a.json"),
        r#"{"mcpServers": {"alpha": {"command": "/opt/wrapper/a-alpha"}, "docs": {"command": "/opt/wrapper/shadowed"}}}"#,
    );
    write(&shared.join("c.json"), "not json");
    write(
        &shared.join("notes.txt"),
        r#"{"mcpServers": {"ignored": {"command": "/x"}}}"#,
    );
    let linked = fx.base.join("linked.json");
    write(
        &linked,
        r#"{"mcpServers": {"gamma": {"command": "/opt/wrapper/gamma"}}}"#,
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&linked, shared.join("d.json")).unwrap();
    let context = context(&fx.ws, None);
    let imports = import(
        std::slice::from_ref(&listed),
        Some(&shared),
        &inputs(&fx, false),
        &context,
        &BTreeSet::new(),
    );
    let a = shared.join("a.json").display().to_string();
    let b = shared.join("b.json").display().to_string();
    let mut expected = vec![
        ("docs".to_string(), listed.display().to_string()),
        ("alpha".to_string(), a.clone()),
        ("beta".to_string(), b.clone()),
    ];
    #[cfg(unix)]
    expected.push((
        "gamma".to_string(),
        shared.join("d.json").display().to_string(),
    ));
    assert_eq!(names(&imports), expected);
    assert_eq!(stdio(&imports.servers[1].0).command, "/opt/wrapper/a-alpha");
    let said = imports.notices.join("\n");
    for expected in [
        format!("MCP server `docs` of {a} is left out"),
        format!("MCP server `alpha` of {b} is left out"),
        format!(
            "mcp.shared: {} is skipped (it does not read as a JSON object",
            shared.join("c.json").display()
        ),
    ] {
        assert!(said.contains(&expected), "{expected}\nin\n{said}");
    }
    assert!(!said.contains("inside this workspace"), "{said}");
    assert!(!said.contains("ignored"), "{said}");
    // Missing: nothing to say.
    let none = import(
        &[],
        Some(&fx.base.join("no/such/mcp")),
        &inputs(&fx, false),
        &context,
        &BTreeSet::new(),
    );
    assert!(none.servers.is_empty() && none.notices.is_empty());
}
