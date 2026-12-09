#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Drift pins: local copies of upstream (`meerkat-tools`) argument types,
//! checked against the live upstream tools so an upstream change fails here
//! instead of silently desynchronizing the approval policy.

use meerkat_tools::builtin::BuiltinTool;
use meerkat_tools::builtin::shell::{ShellConfig, ShellTool};
use rkat_tui::approval::policy::ShellArgs;
use serde_json::json;
use std::collections::BTreeSet;

// ---------------------------------------------------------------- shell ----

/// The field names `ShellArgs` accepts, read from its own
/// `deny_unknown_fields` error (it derives no schema).
fn shell_args_fields() -> BTreeSet<String> {
    let err = serde_json::from_value::<ShellArgs>(json!({"command": "x", "zz_unknown": 1}))
        .expect_err("ShellArgs must deny unknown fields");
    let message = err.to_string();
    let (_, expected) = message
        .split_once("expected one of ")
        .unwrap_or_else(|| panic!("unexpected serde message: {message}"));
    expected
        .split(',')
        .map(|field| field.trim().trim_matches('`').to_string())
        .filter(|field| !field.is_empty())
        .collect()
}

#[test]
fn shell_args_match_the_live_shell_tool_schema() {
    let def = ShellTool::new(ShellConfig::default()).def();
    assert_eq!(def.name.as_str(), "shell");
    let schema = &def.input_schema;
    let properties: BTreeSet<String> = schema["properties"]
        .as_object()
        .expect("shell schema has properties")
        .keys()
        .cloned()
        .collect();
    let required: BTreeSet<String> = schema["required"]
        .as_array()
        .expect("shell schema has a required list")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();

    let local = shell_args_fields();
    assert_eq!(
        local,
        [
            "command",
            "working_dir",
            "timeout_secs",
            "background",
            "stdin"
        ]
        .map(String::from)
        .into_iter()
        .collect::<BTreeSet<_>>(),
        "ShellArgs' own field set changed"
    );
    // Upstream lists `background` only when its job manager exports
    // canonical async ops (a durable job runtime bound to a session); every
    // other field is always listed.
    let mut upstream = properties;
    upstream.insert("background".to_string());
    assert_eq!(
        upstream, local,
        "upstream shell input fields drifted from crate::approval::policy::ShellArgs"
    );
    assert_eq!(
        required,
        BTreeSet::from(["command".to_string()]),
        "upstream shell required fields drifted"
    );
    // ShellArgs requires exactly `command` too.
    assert!(serde_json::from_value::<ShellArgs>(json!({})).is_err());
    assert!(serde_json::from_value::<ShellArgs>(json!({"command": "ls"})).is_ok());
}

// ------------------------------------------------------- tool texts ----

/// Every engine tool `rkat_tui::daemon::tool_texts` sends in other words
/// is pinned to the engine's definition it was written for: an agent's
/// session on the rig holds each one (its deferred mob and schedule tools
/// among the deferral's), with the pinned digest, every phrase an edit
/// replaces and every field it describes or drops (a dropped one never
/// required). A pin move that changes one fails here: read the engine's
/// new text, adjust ours, and pin the new digest this prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_tool_texts_we_rewrite_are_the_ones_pinned() {
    use rkat_tui::daemon::tool_texts::{REWRITES, Text, digest, pin};
    let ws = crate::common::Workspace::new();
    let llm = crate::common::ScriptedLlmClient::new(vec![]);
    let rig = crate::rig::Attached::start(&ws.root, &llm).await;
    let session = rig.current_session().await;
    let mut defs =
        crate::common::poll(async || rig.daemon.origins.engine_defs(&session).await).await;
    defs.extend(
        rig.daemon
            .deferral()
            .deferrable
            .all()
            .iter()
            .map(|def| (**def).clone()),
    );
    let mut drifted = Vec::new();
    for rewrite in REWRITES {
        let def = defs
            .iter()
            .find(|def| {
                def.name.as_str() == rewrite.tool
                    && def.provenance.as_ref().map(|p| &p.kind) == Some(&rewrite.kind)
            })
            .unwrap_or_else(|| panic!("the engine no longer offers `{}`", rewrite.tool));
        let now = digest(def);
        if Some(now.as_str()) != pin(rewrite.tool) {
            drifted.push(format!("{}: {now}", rewrite.tool));
        }
        if let Text::Edited(edits) = rewrite.text {
            for (from, _) in edits {
                assert!(
                    def.description.contains(from),
                    "`{}` no longer says {from:?}: {}",
                    rewrite.tool,
                    def.description
                );
            }
        }
        let properties = &def.input_schema["properties"];
        let required = def.input_schema["required"].to_string();
        for (field, _) in rewrite.fields {
            assert!(properties.get(*field).is_some(), "{}.{field}", rewrite.tool);
        }
        for field in rewrite.dropped {
            assert!(properties.get(*field).is_some(), "{}.{field}", rewrite.tool);
            assert!(
                !required.contains(&format!("\"{field}\"")),
                "{}.{field} is required",
                rewrite.tool
            );
        }
    }
    assert!(
        drifted.is_empty(),
        "the engine's definitions changed; read them again and pin:\n{}",
        drifted.join("\n")
    );
    rig.quit().await;
}
