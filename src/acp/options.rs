//! What a session offers beside its prompts, as the protocol's slots take
//! it, enumerated from rkat-tui's own sources (never a list kept here):
//!
//! - the permission modes ([`PermissionMode::ALL`], each with its name,
//!   label and description) as the session's `modes` and as a `mode`
//!   config option. The mode is the daemon's: one for every agent of the
//!   workspace (`rkat/set_mode`, pushed as `rkat/mode`).
//! - the model as a `model` config option: the agent's own (each agent's
//!   conversation runs on its model, `rkat/set_model`), offered among the
//!   models the daemon's endpoints allow (`endpoints.<name>.models`,
//!   `rkat/endpoints`). An endpoint without such a list serves models
//!   only its listing (with a key) can name, which this process does not
//!   fetch: the TUI's `/model` picks those.
//! - the conversation's tasks (`rkat/tasks`) as the `plan`: the newest
//!   [`MAX_PLAN_ENTRIES`] of them, all of those in every update.
//! - the context of its last model call against the model's window as a
//!   `usage_update`.

use crate::approval::mode::PermissionMode;
use crate::daemon::protocol::EndpointInfo;
use meerkat_tools::builtin::types::{Task, TaskPriority, TaskStatus};

use super::schema::{
    Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, SessionConfigOption,
    SessionConfigSelectOption, SessionMode, SessionModeState, UsageUpdate,
};

/// The id of the mode config option.
pub const MODE_OPTION: &str = "mode";
/// The id of the model config option.
pub const MODEL_OPTION: &str = "model";

/// Most models the model option lists.
pub const MAX_MODELS: usize = 200;

/// Most entries of a plan (the newest are kept).
pub const MAX_PLAN_ENTRIES: usize = 200;

/// Most characters of a plan entry.
pub const MAX_ENTRY_CHARS: usize = 300;

/// The mode `id` names.
#[must_use]
pub fn mode_of(id: &str) -> Option<PermissionMode> {
    PermissionMode::ALL
        .into_iter()
        .find(|mode| mode.name() == id)
}

fn mode(mode: PermissionMode) -> SessionMode {
    SessionMode {
        id: mode.name().to_string(),
        name: mode.label().to_string(),
        description: Some(mode.description().to_string()),
    }
}

/// The session's modes with `current` in force.
#[must_use]
pub fn modes(current: PermissionMode) -> SessionModeState {
    SessionModeState {
        current_mode_id: current.name().to_string(),
        available_modes: PermissionMode::ALL.into_iter().map(mode).collect(),
    }
}

/// The model reference `endpoint:model` (what `/model` takes).
#[must_use]
pub fn model_reference(endpoint: &str, model: &str) -> String {
    format!("{endpoint}:{model}")
}

/// The config options: the mode (`current`), then the model (`model`, a
/// reference, among those `endpoints` allow).
#[must_use]
pub fn config_options(
    current: PermissionMode,
    model: Option<&str>,
    endpoints: &[EndpointInfo],
) -> Vec<SessionConfigOption> {
    let mut options = vec![SessionConfigOption {
        id: MODE_OPTION.to_string(),
        name: "Permission mode".to_string(),
        description: Some(
            "how the approval gate treats the agent's actions (every agent of this workspace)"
                .to_string(),
        ),
        category: Some("mode".to_string()),
        kind: "select".to_string(),
        current_value: current.name().to_string(),
        options: PermissionMode::ALL
            .into_iter()
            .map(|mode| SessionConfigSelectOption {
                value: mode.name().to_string(),
                name: mode.label().to_string(),
                description: Some(mode.description().to_string()),
            })
            .collect(),
    }];
    if let Some(model) = model {
        let mut values = vec![model.to_string()];
        for endpoint in endpoints {
            for allowed in endpoint.models.iter().flatten() {
                let reference = model_reference(&endpoint.name, allowed);
                if values.len() < MAX_MODELS && !values.contains(&reference) {
                    values.push(reference);
                }
            }
        }
        options.push(SessionConfigOption {
            id: MODEL_OPTION.to_string(),
            name: "Model".to_string(),
            description: Some("this agent's model (an endpoint's allowed models; /model in the TUI lists every model)".to_string()),
            category: Some("model".to_string()),
            kind: "select".to_string(),
            current_value: model.to_string(),
            options: values
                .into_iter()
                .map(|value| SessionConfigSelectOption {
                    name: crate::text::sanitize(&value, 1),
                    value,
                    description: None,
                })
                .collect(),
        });
    }
    options
}

/// The plan of the conversation's `tasks` (as the store lists them, oldest
/// created first), the newest [`MAX_PLAN_ENTRIES`] of them.
#[must_use]
pub fn plan(tasks: &[Task]) -> Plan {
    let skip = tasks.len().saturating_sub(MAX_PLAN_ENTRIES);
    Plan {
        entries: tasks
            .iter()
            .skip(skip)
            .map(|task| PlanEntry {
                content: super::translate::short(&task.subject, MAX_ENTRY_CHARS),
                priority: match task.priority {
                    TaskPriority::High => PlanEntryPriority::High,
                    TaskPriority::Medium => PlanEntryPriority::Medium,
                    TaskPriority::Low => PlanEntryPriority::Low,
                },
                status: match task.status {
                    TaskStatus::Pending => PlanEntryStatus::Pending,
                    TaskStatus::InProgress => PlanEntryStatus::InProgress,
                    TaskStatus::Completed => PlanEntryStatus::Completed,
                },
            })
            .collect(),
    }
}

/// The usage update of a context of `used` tokens in a window of `size`
/// (none while either is unknown: both are required).
#[must_use]
pub fn usage(used: Option<u64>, size: Option<u64>) -> Option<UsageUpdate> {
    Some(UsageUpdate {
        used: used?,
        size: size.filter(|size| *size > 0)?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Every mode is offered, by its `/mode` name: a mode added to the
    /// enum fails to compile here until it is in [`PermissionMode::ALL`].
    #[test]
    fn every_permission_mode_is_offered_by_its_name() {
        for mode in PermissionMode::ALL {
            match mode {
                PermissionMode::Manual
                | PermissionMode::AcceptEdits
                | PermissionMode::Plan
                | PermissionMode::Auto => {}
            }
            assert_eq!(mode_of(mode.name()), Some(mode));
        }
        let state = modes(PermissionMode::Plan);
        assert_eq!(state.current_mode_id, "plan");
        assert_eq!(state.available_modes.len(), 4);
        assert_eq!(mode_of("nonsense"), None);
    }

    /// The model option lists the current model first, then every model
    /// an endpoint allows, once; without a current model there is none.
    #[test]
    fn the_model_option_lists_the_allowed_models() {
        let endpoint = |name: &str, models: Option<Vec<&str>>| EndpointInfo {
            name: name.into(),
            dialect: "openai".into(),
            builtin: false,
            priority: 0,
            models: models.map(|m| m.into_iter().map(str::to_string).collect()),
        };
        let options = config_options(
            PermissionMode::Auto,
            Some("gw:a"),
            &[endpoint("gw", Some(vec!["a", "b"])), endpoint("open", None)],
        );
        let wire = serde_json::to_value(&options).unwrap();
        assert_eq!(wire[0]["id"], "mode");
        assert_eq!(wire[0]["currentValue"], "auto");
        assert_eq!(wire[1]["id"], "model");
        assert_eq!(wire[1]["type"], "select");
        let values: Vec<&str> = wire[1]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        assert_eq!(values, ["gw:a", "gw:b"]);
        assert_eq!(config_options(PermissionMode::Auto, None, &[]).len(), 1);
    }

    /// The tasks are the plan whole, in the store's order, each mapped by
    /// its status and priority; a long subject is cut.
    #[test]
    fn the_tasks_are_the_plan() {
        let task = |subject: &str, status: &str, priority: &str| -> Task {
            serde_json::from_value(json!({
                "id": subject, "subject": subject, "description": "",
                "status": status, "priority": priority, "labels": [], "blocks": [],
                "created_at": "2026-12-05T00:00:00Z", "updated_at": "2026-12-05T00:00:00Z",
                "created_by_session": null, "updated_by_session": null
            }))
            .unwrap()
        };
        let long = "x".repeat(MAX_ENTRY_CHARS * 2);
        let wire = serde_json::to_value(plan(&[
            task("read", "completed", "high"),
            task("write", "in_progress", "low"),
            task(&long, "pending", "medium"),
        ]))
        .unwrap();
        assert_eq!(
            wire["entries"][0],
            json!({"content": "read", "priority": "high", "status": "completed"})
        );
        assert_eq!(wire["entries"][1]["status"], "in_progress");
        assert_eq!(
            wire["entries"][2]["content"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            MAX_ENTRY_CHARS
        );
        assert_eq!(
            usage(Some(5), Some(100)),
            Some(UsageUpdate { used: 5, size: 100 })
        );
        assert_eq!(usage(Some(5), None), None);
        assert_eq!(usage(None, Some(100)), None);
    }
}
