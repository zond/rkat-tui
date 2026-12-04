//! `show_file`: an agent asks the user's client to open a file in its
//! side pane (`path`, optionally scrolled to `line`).
//!
//! The tool only hands the call to a [`ShowFileHost`]; the daemon checks
//! the path as `rkat/preview` does and pushes it to the agent's clients
//! (`crate::daemon::preview`). A client whose pane shows opens a tab
//! without taking the focus; one whose pane is off or too narrow tells the
//! user the path; the pane is never opened for the agent. Read-only: it
//! reads nothing the agent's own `read_file` could not, and changes
//! nothing. Only the workspace's agents have it, never a helper.

use std::sync::Arc;

use async_trait::async_trait;
use meerkat_core::ops::ToolDispatchOutcome;
use meerkat_core::{
    AgentToolDispatcher, ToolCallView, ToolDef, ToolError, ToolMutationClass, ToolResult,
};
use serde::Deserialize;
use serde_json::json;

pub const SHOW_FILE: &str = "show_file";
/// Provenance source id of the tool (judged with the file tools' family,
/// see `crate::approval::catalog`).
pub const VIEW_TOOLS_SOURCE: &str = "rkat-tui.view";

/// Where an agent's `show_file` goes.
#[async_trait]
pub trait ShowFileHost: Send + Sync {
    /// `agent` asks its clients to show `path` (at `line`): what the model
    /// is told, and whether that is an error.
    async fn show_file(&self, agent: &str, path: &str, line: Option<u32>) -> (String, bool);
}

/// The tool's arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    path: String,
    #[serde(default)]
    line: Option<u32>,
}

/// One agent's `show_file`.
pub struct ShowFileDispatcher {
    agent: String,
    host: Arc<dyn ShowFileHost>,
    tools: Arc<[Arc<ToolDef>]>,
}

impl std::fmt::Debug for ShowFileDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShowFileDispatcher")
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

impl ShowFileDispatcher {
    /// `agent`'s `show_file` over `host`.
    #[must_use]
    pub fn new(agent: impl Into<String>, host: Arc<dyn ShowFileHost>) -> Self {
        let def = ToolDef::new(
            SHOW_FILE,
            "Show the user a file in their side pane (when it is open), scrolled to `line`. Use it to point at what you mean; it does not read the file for you.",
            json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The file, relative to the workspace or absolute."},
                    "line": {"type": "integer", "minimum": 1, "description": "The line to scroll to."}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        )
        .with_provenance(super::provenance(VIEW_TOOLS_SOURCE));
        Self {
            agent: agent.into(),
            host,
            tools: vec![Arc::new(def)].into(),
        }
    }
}

#[async_trait]
impl AgentToolDispatcher for ShowFileDispatcher {
    fn tools(&self) -> Arc<[Arc<ToolDef>]> {
        Arc::clone(&self.tools)
    }

    fn tool_catalog_capabilities(&self) -> meerkat_core::ToolCatalogCapabilities {
        crate::tools::fixed_catalog()
    }

    fn tool_mutation_class(&self, tool_name: &str) -> ToolMutationClass {
        match tool_name {
            SHOW_FILE => ToolMutationClass::ReadOnly,
            _ => ToolMutationClass::Unknown,
        }
    }

    async fn dispatch(&self, call: ToolCallView<'_>) -> Result<ToolDispatchOutcome, ToolError> {
        if call.name != SHOW_FILE {
            return Err(ToolError::NotFound {
                name: call.name.to_string(),
            });
        }
        let (text, is_error) = match serde_json::from_str::<Args>(call.args.get()) {
            Ok(args) if args.path.trim().is_empty() => {
                ("`path` is empty: name the file to show".to_string(), true)
            }
            Ok(args) => {
                self.host
                    .show_file(
                        &self.agent,
                        args.path.trim(),
                        args.line.filter(|line| *line > 0),
                    )
                    .await
            }
            Err(err) => (
                format!("show_file takes {{\"path\": \"<file>\", \"line\": <n>}}: {err}"),
                true,
            ),
        };
        Ok(ToolDispatchOutcome::from(ToolResult::new(
            call.id.to_string(),
            text,
            is_error,
        )))
    }
}

/// The host of the tool catalog read at start: it shows nothing.
pub struct NoShows;

#[async_trait]
impl ShowFileHost for NoShows {
    async fn show_file(&self, _agent: &str, _path: &str, _line: Option<u32>) -> (String, bool) {
        ("nothing was shown here".to_string(), true)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Echo;

    #[async_trait]
    impl ShowFileHost for Echo {
        async fn show_file(&self, agent: &str, path: &str, line: Option<u32>) -> (String, bool) {
            (format!("{agent} shows {path} at {line:?}"), false)
        }
    }

    async fn call(args: &str) -> String {
        let tools = ShowFileDispatcher::new("main-ab12", Arc::new(Echo));
        let args = serde_json::value::RawValue::from_string(args.into()).unwrap();
        let outcome = tools
            .dispatch(ToolCallView {
                id: "c1",
                name: SHOW_FILE,
                args: &args,
            })
            .await
            .unwrap();
        format!("{outcome:?}")
    }

    /// One read-only definition; a call goes to the host for the agent the
    /// dispatcher was built for, and bad arguments say what it takes.
    #[tokio::test]
    async fn a_call_asks_the_host_and_bad_arguments_say_what_it_takes() {
        let tools = ShowFileDispatcher::new("main-ab12", Arc::new(Echo));
        let defs = tools.tools();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name.as_str(), SHOW_FILE);
        assert_eq!(
            tools.tool_mutation_class(SHOW_FILE),
            ToolMutationClass::ReadOnly
        );
        let text = call(r#"{"path": "src/a.rs", "line": 7}"#).await;
        assert!(
            text.contains("main-ab12 shows src/a.rs at Some(7)"),
            "{text}"
        );
        let text = call(r#"{"path": "src/a.rs", "line": 0}"#).await;
        assert!(text.contains("at None"), "{text}");
        let text = call(r#"{"file": "x"}"#).await;
        assert!(text.contains("show_file takes"), "{text}");
        let text = call(r#"{"path": "  "}"#).await;
        assert!(text.contains("`path` is empty"), "{text}");
    }
}
