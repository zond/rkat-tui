//! `skill_read`: the agent opens a skill of its `<available_skills>`
//! inventory, or lists them all.
//!
//! The engine puts the inventory in the system prompt
//! but its own `browse_skills` and `load_skill` are `default_enabled:
//! false` builtins the factory offers no host switch for, so without this
//! tool an agent sees what skills exist and cannot read one
//! (`docs/evidence.md`, "The agent opens a skill").
//!
//! The tool reads through the engine's own skill runtime as a session
//! build makes it ([`SkillHost::runtime`]: the same sources, the same
//! remaps, so the user's copy of a name wins over the project's exactly as
//! in the inventory), never through a path: the user's directory lives in
//! the sealed config directory. Read-only and policy-free like the file
//! tools; the gate allows it in every mode (`crate::approval::policy`).
//!
//! Failure convention (as for the note tools): what the model can act on
//! (an unknown or ambiguous name, skills off) is
//! `Ok(ToolResult { is_error: true, .. })`; malformed arguments are
//! `Err(ToolError::InvalidArguments)`.

use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use meerkat_core::ops::ToolDispatchOutcome;
use meerkat_core::skills::{SkillDescriptor, SkillFilter, SkillRuntime};
use meerkat_core::{
    AgentToolDispatcher, ToolCallView, ToolDef, ToolError, ToolMutationClass, ToolResult,
};
use serde::Deserialize;
use serde_json::json;

/// Tool name: open or list skills.
pub const SKILL_READ: &str = "skill_read";

/// Provenance source id of [`SKILL_READ`] (judged with the file tools'
/// family, see `crate::approval::catalog`).
pub const SKILL_TOOLS_SOURCE: &str = "rkat-tui.skills";

/// The most of a skill's body one call returns (the engine's own
/// injection limit, `[skills] max_injection_bytes`, defaults to the same).
pub const MAX_SKILL_BYTES: usize = 32 * 1024;

/// The most of one description the listing shows.
const MAX_DESCRIPTION_CHARS: usize = 300;

/// The most names an error lists.
const MAX_NAMES: usize = 64;

/// What [`SkillToolDispatcher`] reads skills through.
#[async_trait]
pub trait SkillHost: Send + Sync {
    /// The skill runtime a session build would make now (`None`: skills
    /// are off). May block: the tool calls it on a blocking thread.
    ///
    /// # Errors
    ///
    /// A message for the model (the config could not be read, the runtime
    /// not built).
    async fn runtime(&self) -> Result<Option<Arc<SkillRuntime>>, String>;

    /// The skills only the user may start (`disable-model-invocation`)
    /// that won their names, as the last [`Self::runtime`] made them: not
    /// in the runtime, opened by name only (`crate::bootstrap::skills::mirror`).
    fn user_only(&self) -> Vec<crate::bootstrap::skills::mirror::Mirrored> {
        Vec::new()
    }
}

/// Run `work` over `host`'s runtime on a blocking thread: the engine's
/// skill sources read the file system synchronously inside their futures,
/// and the config store and the git and HTTP sources need tokio, so the
/// thread blocks on the runtime's handle (not a plain executor, as
/// `crate::bootstrap::skills` lists one directory).
pub async fn with_runtime<T, F, Fut>(host: &Arc<dyn SkillHost>, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(Option<Arc<SkillRuntime>>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let host = Arc::clone(host);
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            let runtime = host.runtime().await?;
            work(runtime).await
        })
    })
    .await
    .map_err(|err| format!("the skill worker failed: {err}"))?
}

/// The skills a session's inventory lists, in its order (active, as the
/// engine's `inventory_section` filters them), as requests carry it: the
/// engine's skills about comms tools the members do not have are left
/// out ([`crate::daemon::comms_text::SKILLS`]), so they are not opened
/// either.
///
/// # Errors
///
/// The engine's listing error, in words.
pub async fn listed(runtime: &SkillRuntime) -> Result<Vec<SkillDescriptor>, String> {
    let entries = runtime
        .list_all_with_provenance(&SkillFilter::default())
        .await
        .map_err(|err| err.to_string())?;
    let builtin = meerkat_core::skills::SourceUuid::builtin();
    Ok(entries
        .into_iter()
        .filter(|entry| entry.is_active)
        .map(|entry| entry.descriptor)
        .filter(|skill| {
            skill.key.source_uuid != builtin
                || !crate::daemon::comms_text::SKILLS.contains(&skill.key.skill_name.as_str())
        })
        .collect())
}

/// The name a skill's source goes by (`embedded`, `user`, `project`, a
/// repository's name), or its uuid.
fn source_of(skill: &SkillDescriptor) -> String {
    if skill.source_name.is_empty() {
        skill.key.source_uuid.to_string()
    } else {
        skill.source_name.clone()
    }
}

/// A valid `skill_read` call that opens one skill.
const READ_EXAMPLE: &str = r#"{"name": "release-checklist"}"#;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    source: Option<String>,
}

/// Every skill as `- name [source]: description`.
fn list(skills: &[SkillDescriptor]) -> String {
    if skills.is_empty() {
        return "no skills are available".to_string();
    }
    let mut out = format!(
        "{} skills (open one with {SKILL_READ} and its name):\n",
        skills.len()
    );
    for (n, skill) in skills.iter().enumerate() {
        let mut line = format!("- {} [{}]: ", skill.key.skill_name, source_of(skill));
        let description = skill.description.split_whitespace().collect::<Vec<_>>();
        let description = description.join(" ");
        if description.chars().count() > MAX_DESCRIPTION_CHARS {
            line.extend(description.chars().take(MAX_DESCRIPTION_CHARS));
            line.push('…');
        } else {
            line.push_str(&description);
        }
        line.push('\n');
        if out.len() + line.len() > MAX_SKILL_BYTES {
            let _ = write!(out, "… and {} more", skills.len() - n);
            break;
        }
        out.push_str(&line);
    }
    out
}

/// The names of `skills`, for an error.
fn names(skills: &[SkillDescriptor]) -> String {
    let mut names: Vec<&str> = skills.iter().map(|s| s.key.skill_name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let more = names.len().saturating_sub(MAX_NAMES);
    let mut out = names
        .into_iter()
        .take(MAX_NAMES)
        .collect::<Vec<_>>()
        .join(", ");
    if more > 0 {
        let _ = write!(out, " and {more} more");
    }
    out
}

/// `body` cut to [`MAX_SKILL_BYTES`] at a character boundary, with a note
/// of how much was left out.
fn capped(body: &str) -> String {
    if body.len() <= MAX_SKILL_BYTES {
        return body.to_string();
    }
    let head = crate::text::prefix(body, MAX_SKILL_BYTES);
    format!(
        "{head}\n[truncated: the skill's body is {} bytes; the first {} are shown]",
        body.len(),
        head.len()
    )
}

/// The skill only the user may start named `name` (of `source`), from
/// its copy: what a slash call opens.
fn user_only_skill(
    user_only: &[crate::bootstrap::skills::mirror::Mirrored],
    name: &str,
    source: Option<&str>,
) -> Option<Result<String, String>> {
    let skill = user_only.iter().find(|skill| {
        skill.key.skill_name.as_str() == name
            && source.is_none_or(|source| {
                skill.source_name == source || skill.key.source_uuid.to_string() == source
            })
    })?;
    let text = std::fs::read_to_string(&skill.copy)
        .map_err(|err| format!("skill `{name}` could not be read: {err}"));
    Some(text.and_then(|text| {
        let document = meerkat_skills::parser::parse_skill_md(
            skill.key.clone(),
            meerkat_core::skills::SkillScope::User,
            &text,
            Some(name),
        )
        .map_err(|err| format!("skill `{name}` could not be read: {err}"))?;
        Ok(format!(
            "skill `{name}` [{}]: {}\n\n{}",
            skill.source_name,
            skill.description.trim(),
            capped(document.body.trim_start())
        ))
    }))
}

/// One call: the listing, or the skill `name` (of `source`); a skill only
/// the user may start (`user_only`) is opened by its name when no skill
/// of the inventory answers it, and never listed.
async fn read(
    runtime: Option<Arc<SkillRuntime>>,
    user_only: &[crate::bootstrap::skills::mirror::Mirrored],
    args: ReadArgs,
) -> Result<String, String> {
    let Some(runtime) = runtime else {
        return Err("skills are off ([skills] enabled = false in the realm config)".to_string());
    };
    let skills = listed(&runtime).await?;
    let Some(name) = args.name else {
        return Ok(list(&skills));
    };
    let mut found: Vec<&SkillDescriptor> = skills
        .iter()
        .filter(|s| s.key.skill_name.as_str() == name)
        .collect();
    if let Some(source) = &args.source {
        found.retain(|s| source_of(s) == *source || s.key.source_uuid.to_string() == *source);
    }
    if found.is_empty()
        && let Some(read) = user_only_skill(user_only, &name, args.source.as_deref())
    {
        return read;
    }
    let skill = match found.as_slice() {
        [one] => *one,
        [] => {
            let place = args
                .source
                .as_ref()
                .map(|source| format!(" in source `{source}`"))
                .unwrap_or_default();
            return Err(format!(
                "no skill named `{name}`{place}. Skills: {} ({SKILL_READ} without a name lists them with their sources and descriptions)",
                names(&skills)
            ));
        }
        several => {
            let sources: Vec<String> = several.iter().map(|s| source_of(s)).collect();
            return Err(format!(
                "`{name}` is a skill of several sources ({}): call {SKILL_READ} again with `source` set to one of them",
                sources.join(", ")
            ));
        }
    };
    let document = runtime
        .load_from_source(&skill.key, None)
        .await
        .map_err(|err| format!("skill `{name}` could not be read: {err}"))?;
    Ok(format!(
        "skill `{name}` [{}]: {}\n\n{}",
        source_of(skill),
        skill.description.trim(),
        capped(document.body.trim_start())
    ))
}

/// The skill tool over a [`SkillHost`].
pub struct SkillToolDispatcher {
    host: Arc<dyn SkillHost>,
    tools: Arc<[Arc<ToolDef>]>,
}

impl std::fmt::Debug for SkillToolDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillToolDispatcher")
            .finish_non_exhaustive()
    }
}

impl SkillToolDispatcher {
    /// The tool over `host`.
    #[must_use]
    pub fn new(host: Arc<dyn SkillHost>) -> Self {
        let def = ToolDef::new(
            SKILL_READ,
            "Open a skill of <available_skills>: returns its instructions (SKILL.md). Without `name`, lists every skill with its source and description. `source` picks one when several sources have a skill of that name."
                .to_string(),
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "source": {"type": "string"}
                },
                "additionalProperties": false
            }),
        )
        .with_provenance(super::provenance(SKILL_TOOLS_SOURCE));
        Self {
            host,
            tools: vec![Arc::new(def)].into(),
        }
    }
}

#[async_trait]
impl AgentToolDispatcher for SkillToolDispatcher {
    fn tools(&self) -> Arc<[Arc<ToolDef>]> {
        Arc::clone(&self.tools)
    }

    fn tool_catalog_capabilities(&self) -> meerkat_core::ToolCatalogCapabilities {
        super::fixed_catalog()
    }

    fn tool_mutation_class(&self, tool_name: &str) -> ToolMutationClass {
        if tool_name == SKILL_READ {
            ToolMutationClass::ReadOnly
        } else {
            ToolMutationClass::Unknown
        }
    }

    async fn dispatch(&self, call: ToolCallView<'_>) -> Result<ToolDispatchOutcome, ToolError> {
        if call.name != SKILL_READ {
            return Err(ToolError::NotFound {
                name: call.name.to_string(),
            });
        }
        let args: ReadArgs = call
            .parse_args()
            .map_err(|err| ToolError::InvalidArguments {
                name: call.name.to_string(),
                reason: format!(
                    "{err}; a valid call looks like {READ_EXAMPLE} (or {{}} to list the skills)"
                ),
            })?;
        let host = Arc::clone(&self.host);
        let outcome = with_runtime(&self.host, move |runtime| async move {
            // After the runtime's read, which made them.
            let user_only = host.user_only();
            read(runtime, &user_only, args).await
        })
        .await;
        let id = call.id.to_string();
        let result = match outcome {
            Ok(text) => ToolResult::new(id, text, false),
            Err(message) => ToolResult::new(id, message, true),
        };
        Ok(ToolDispatchOutcome::from(result))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use meerkat_core::Config;
    use std::path::Path;

    fn skill(dir: &Path, name: &str, description: &str, body: &str) {
        let dir = dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}"),
        )
        .unwrap();
    }

    /// The engine's runtime over the embedded skills and the project's
    /// `.rkat/skills` of `context` (or none when `config` turns skills off).
    struct Host {
        config: Config,
        context: std::path::PathBuf,
    }

    #[async_trait]
    impl SkillHost for Host {
        async fn runtime(&self) -> Result<Option<Arc<SkillRuntime>>, String> {
            let Some(source) = meerkat_skills::resolve_repositories_with_roots_trusting(
                &self.config.skills,
                Some(&self.context),
                None,
                None,
                &meerkat_skills::SkillHostBoundary::trusted_host(),
            )
            .await
            .map_err(|err| err.to_string())?
            else {
                return Ok(None);
            };
            let engine = meerkat_skills::DefaultSkillEngine::new(source, Vec::new());
            Ok(Some(Arc::new(SkillRuntime::new(Arc::new(engine)))))
        }
    }

    fn dispatcher(config: Config, context: &Path) -> SkillToolDispatcher {
        SkillToolDispatcher::new(Arc::new(Host {
            config,
            context: context.to_path_buf(),
        }))
    }

    async fn call(d: &SkillToolDispatcher, args: serde_json::Value) -> (String, bool) {
        let raw = serde_json::value::to_raw_value(&args).unwrap();
        let result = d
            .dispatch(ToolCallView {
                id: "c1",
                name: SKILL_READ,
                args: &raw,
            })
            .await
            .unwrap()
            .result;
        (result.text_content(), result.is_error)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn it_reads_lists_and_names_what_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join(".rkat/skills");
        skill(&skills, "deploy", "How we deploy.", "Run make deploy.\n");
        let d = dispatcher(Config::default(), tmp.path());
        let (text, error) = call(&d, json!({"name": "deploy"})).await;
        assert!(!error, "{text}");
        assert!(
            text.starts_with("skill `deploy` [project]: How we deploy.\n\nRun make deploy."),
            "{text}"
        );
        let (text, error) = call(&d, json!({})).await;
        assert!(!error, "{text}");
        assert!(
            text.contains("- deploy [project]: How we deploy.\n"),
            "{text}"
        );
        let (text, error) = call(&d, json!({"name": "nope"})).await;
        assert!(error);
        assert!(
            text.starts_with("no skill named `nope`. Skills: "),
            "{text}"
        );
        assert!(text.contains("deploy"), "{text}");
        let (text, error) = call(&d, json!({"name": "deploy", "source": "user"})).await;
        assert!(error);
        assert!(text.contains("in source `user`"), "{text}");
    }

    /// [`Host`] with skills only the user may start.
    struct WithUserOnly {
        host: Host,
        user_only: Vec<crate::bootstrap::skills::mirror::Mirrored>,
    }

    #[async_trait]
    impl SkillHost for WithUserOnly {
        async fn runtime(&self) -> Result<Option<Arc<SkillRuntime>>, String> {
            self.host.runtime().await
        }

        fn user_only(&self) -> Vec<crate::bootstrap::skills::mirror::Mirrored> {
            self.user_only.clone()
        }
    }

    /// A skill only the user may start is opened by its name (a slash
    /// call names it), never listed; a skill of the inventory of the same
    /// name answers the name alone, `source` picks the user-only one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_user_only_skill_opens_by_name_and_is_never_listed() {
        use crate::bootstrap::skills::mirror::{Invocation, Mirrored};
        use meerkat_core::skills::{SkillKey, SkillName, SourceUuid};
        let tmp = tempfile::tempdir().unwrap();
        let copies = tmp.path().join("user-only");
        skill(&copies, "deploy", "Ship it.", "Run the release.\n");
        skill(&copies, "lint", "Mine.", "My lint.\n");
        skill(
            &tmp.path().join(".rkat/skills"),
            "lint",
            "Project lint.",
            "Project body.\n",
        );
        let mirrored = |name: &str, description: &str| Mirrored {
            key: SkillKey::new(SourceUuid::builtin(), SkillName::parse(name).unwrap()),
            source_name: "user".into(),
            description: description.into(),
            invocation: Invocation {
                model: false,
                user: true,
                argument_hint: None,
            },
            copy: copies.join(name).join("SKILL.md"),
            project: false,
        };
        let d = SkillToolDispatcher::new(Arc::new(WithUserOnly {
            host: Host {
                config: Config::default(),
                context: tmp.path().to_path_buf(),
            },
            user_only: vec![mirrored("deploy", "Ship it."), mirrored("lint", "Mine.")],
        }));
        let (text, error) = call(&d, json!({"name": "deploy"})).await;
        assert!(!error, "{text}");
        assert!(
            text.starts_with("skill `deploy` [user]: Ship it.\n\nRun the release."),
            "{text}"
        );
        let (text, _) = call(&d, json!({})).await;
        assert!(!text.contains("deploy"), "{text}");
        let (text, _) = call(&d, json!({"name": "lint"})).await;
        assert!(text.contains("Project body."), "{text}");
        let (text, _) = call(&d, json!({"name": "lint", "source": "user"})).await;
        assert!(text.contains("My lint."), "{text}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_body_is_capped() {
        let tmp = tempfile::tempdir().unwrap();
        let body = "é".repeat(MAX_SKILL_BYTES);
        skill(&tmp.path().join(".rkat/skills"), "big", "Big.", &body);
        let d = dispatcher(Config::default(), tmp.path());
        let (text, error) = call(&d, json!({"name": "big"})).await;
        assert!(!error);
        assert!(text.len() < MAX_SKILL_BYTES + 200, "{}", text.len());
        assert!(
            text.ends_with(&format!(
                "[truncated: the skill's body is {} bytes; the first {} are shown]",
                body.len(),
                MAX_SKILL_BYTES
            )),
            "{}",
            &text[text.len() - 120..]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skills_off_and_bad_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.skills.enabled = false;
        let d = dispatcher(config, tmp.path());
        let (text, error) = call(&d, json!({"name": "x"})).await;
        assert!(error);
        assert!(text.starts_with("skills are off"), "{text}");
        let raw = serde_json::value::to_raw_value(&json!({"nam": "x"})).unwrap();
        let err = d
            .dispatch(ToolCallView {
                id: "c1",
                name: SKILL_READ,
                args: &raw,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments { .. }), "{err:?}");
        assert_eq!(
            d.tool_mutation_class(SKILL_READ),
            ToolMutationClass::ReadOnly
        );
    }
}
