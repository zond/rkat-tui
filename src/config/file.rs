//! The `tui.toml` schema: [`RulesFile`] and its sections, and the settings
//! they layer into (see [`super::layers`]).

use super::settings::{
    ChecklistView, CompactMode, CompactionPolicy, HelperView, ImagesMode, PrepareAt, ThemeName,
};
use crate::approval::mode::PermissionMode;
use crate::approval::rules::{Rule, RuleKind, RuleOrigin, RulesError};
use crate::bootstrap::confinement::ConfinementSection;
use crate::endpoints::ApiStyle;
use crate::thinking::ThinkingSetting;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

/// File name of every `tui.toml` layer.
pub const RULES_FILE_NAME: &str = "tui.toml";

/// Auto-mode settings after layering: deserialized from the settings in
/// force ([`super::registry::merged`], which holds every default), so no
/// field has a default of its own there, and the struct has no `Default`:
/// the registry states each default once, and
/// [`Typed::defaults`](super::Typed::defaults) reads them as the views.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AutoSettings {
    /// Classifier model override.
    pub classifier_model: Option<String>,
    /// Whether `cargo build|test|nextest|check|clippy` are Tier 1 (`None`:
    /// unset, they are while a sandbox contains the shell:
    /// `crate::approval::ApprovalEngine`). Builds execute project code
    /// (`build.rs`, tests, proc macros).
    pub trust_project_builds: Option<bool>,
    /// What to do when the context fills up: the engine's own threshold
    /// (`native`, the default), warn only (`warn`), or compact at
    /// `compact_auto_percent` (`auto`).
    pub compact: CompactMode,
    /// Context usage (percent of the window) at which to warn once.
    pub compact_warn_percent: u8,
    /// Context usage (percent of the window) at which to auto-compact, or to
    /// warn after every turn in warn mode. Never below `compact_warn_percent`
    /// after [`load_layered_with`](super::load_layered_with).
    pub compact_auto_percent: u8,
    /// Whether the stage-2 classifier may read project files (read-only,
    /// bounded). On by default; off makes stage 2 decide from the attached
    /// context only, so file contents never reach the classifier.
    pub classifier_tools: bool,
    /// Whether the daemon checks the classifier model at start with two
    /// fixed cases (`[auto] classifier_probe`, on by default).
    pub classifier_probe: bool,
    /// The kinds of action the user allows (`[auto] allow`), from the
    /// user-level file and the command line (`config`) and the realm's
    /// (`always`, what `/permissions` writes), each checked
    /// ([`crate::approval::statements::normalize`]); never a project
    /// file's. A section, not a scalar setting: the layering adds them.
    #[serde(skip)]
    pub allow: Vec<(crate::approval::statements::StatementOrigin, String)>,
    /// The hosts the user trusts with the project's data (`[auto]
    /// trusted_hosts`), from the user-level file, the realm's and the
    /// command line, each checked
    /// ([`crate::approval::hosts::HostPattern::parse`]); never a project
    /// file's. A section, not a scalar setting: the layering adds them.
    #[serde(skip)]
    pub trusted_hosts: Vec<crate::approval::hosts::TrustedHost>,
}

impl AutoSettings {
    /// The UI's context-compaction policy, with `mode` (from
    /// `--auto-compact`/`--no-auto-compact`) overriding [`Self::compact`].
    #[must_use]
    pub fn compaction_policy(&self, mode: Option<CompactMode>) -> CompactionPolicy {
        CompactionPolicy {
            mode: mode.unwrap_or(self.compact),
            warn_percent: self.compact_warn_percent,
            auto_percent: self.compact_auto_percent,
        }
        .normalized()
        .0
    }
}

/// `[auto]` section of a rules file. Unset fields inherit from lower layers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoSection {
    /// See [`Layered::mode`](super::Layered::mode): `"default"`, `"accept-edits"`, `"plan"` or
    /// `"auto"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    /// See [`AutoSettings::classifier_model`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_model: Option<String>,
    /// See [`AutoSettings::trust_project_builds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_project_builds: Option<bool>,
    /// See [`AutoSettings::compact`] (`"native"`, `"warn"` or `"auto"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact: Option<CompactMode>,
    /// See [`AutoSettings::compact_warn_percent`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_warn_percent: Option<u8>,
    /// See [`AutoSettings::compact_auto_percent`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_auto_percent: Option<u8>,
    /// See [`AutoSettings::classifier_tools`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_tools: Option<bool>,
    /// See [`AutoSettings::classifier_probe`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_probe: Option<bool>,
    /// See [`AutoSettings::allow`]: added to the lower layers' (a project
    /// file's are ignored with a notice).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// See [`AutoSettings::trusted_hosts`]: added to the lower layers' (a
    /// project file's are ignored with a notice).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_hosts: Vec<String>,
    /// What the agents are asked to do before an automatic compaction
    /// (an empty text is none; see
    /// [`PrepareSetting`](super::settings::PrepareSetting); `/compact prepare` writes the
    /// realm's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_prepare: Option<String>,
    /// Where they are asked
    /// ([`PrepareSetting`](super::settings::PrepareSetting)): tokens (`300000`) or a
    /// share of the window (`"70%"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_prepare_at: Option<PrepareAt>,
}

/// How deep helpers may nest when none of the layers says.
pub const DEFAULT_HELPER_MAX_DEPTH: u8 = 1;

/// Helper settings after layering (deserialized as [`AutoSettings`] is).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct HelperSettings {
    /// How many levels of helpers a session may have: at 1 (the default)
    /// the session may spawn helpers and its helpers may not; at 2 those
    /// helpers may spawn helpers of their own, and so on. At 0 every helper
    /// is refused.
    pub max_depth: u8,
}

/// `[helpers]` section of a rules file. Unset fields inherit from lower
/// layers; the project file may only lower them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelpersSection {
    /// See [`HelperSettings::max_depth`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u8>,
    /// `helpers.max_live`: how many live helpers each agent and each
    /// helper may hold from `assign` (the registry says what it takes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_live: Option<u64>,
    /// The model a helper runs on when its spawn names none
    /// ([`super::helper_models`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The only models helpers may run on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_models: Option<Vec<super::helper_models::ModelPattern>>,
    /// Models helpers may not run on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_models: Option<Vec<super::helper_models::ModelPattern>>,
}

/// `[instructions]` section of a rules file: files whose text every new
/// agent conversation and every fresh helper gets in its system prompt
/// (`instructions.files`; the registry says what it takes). User layers
/// only: a project file's is ignored with a notice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstructionsSection {
    /// `instructions.files`: each layer's list adds to the lower ones'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<InstructionPath>>,
}

/// `[skills]` section of a rules file: extra skill directories every new
/// agent conversation and every helper lists skills from
/// (`skills.directories`; the registry says what it takes,
/// [`crate::bootstrap::skills`] how they are read). User layers only: a
/// project file's is ignored with a notice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsSection {
    /// `skills.directories`: each layer's list adds to the lower ones'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directories: Option<Vec<SkillDirectoryPath>>,
    /// `skills.claude_project`: read a trusted project's `.claude/skills`
    /// as project skills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_project: Option<bool>,
    /// `skills.shared`: read the shared config directory's
    /// `agents/skills/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
}

/// The list setting a [`ListedPath`] is an entry of.
pub trait PathList: Clone + fmt::Debug + Eq {
    /// The setting's key (named in a refusal).
    const KEY: &'static str;
    /// What an entry names, in a refusal (`file`, `directory`).
    const WHAT: &'static str;
}

/// [`ListedPath`]s of `instructions.files`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstructionFiles;

impl PathList for InstructionFiles {
    const KEY: &'static str = super::registry::INSTRUCTION_FILES.key;
    const WHAT: &'static str = "file";
}

/// [`ListedPath`]s of `skills.directories`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillDirectories;

impl PathList for SkillDirectories {
    const KEY: &'static str = super::registry::SKILL_DIRECTORIES.key;
    const WHAT: &'static str = "directory";
}

/// [`ListedPath`]s of `mcp.files`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpFiles;

impl PathList for McpFiles {
    const KEY: &'static str = super::registry::MCP_FILES.key;
    const WHAT: &'static str = "file";
}

/// One `mcp.files` entry.
pub type McpFilePath = ListedPath<McpFiles>;

/// One `instructions.files` entry.
pub type InstructionPath = ListedPath<InstructionFiles>;

/// One `skills.directories` entry.
pub type SkillDirectoryPath = ListedPath<SkillDirectories>;

/// One entry of a list of paths (`L` says which list): a path as
/// written, absolute once a leading `~` is expanded
/// ([`crate::paths::expand_tilde_in`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ListedPath<L: PathList> {
    /// As written (what the file keeps).
    written: String,
    path: std::path::PathBuf,
    #[serde(skip)]
    list: std::marker::PhantomData<L>,
}

impl<L: PathList> ListedPath<L> {
    /// `text` as an entry of `L`.
    ///
    /// # Errors
    ///
    /// What is wrong with it, naming the key and the value: not absolute
    /// after `~` expands, or `~` with no home directory.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (key, what) = (L::KEY, L::WHAT);
        let path = crate::paths::expand_tilde_in(text, dirs::home_dir().as_deref())
            .map_err(|_| format!("{key}: `{text}` starts with `~`, but there is no home directory to expand it to"))?;
        if !path.is_absolute() {
            return Err(format!(
                "{key}: `{text}` is not an absolute path; name the {what} from the root (`/…`) or from your home directory (`~/…`)"
            ));
        }
        Ok(Self {
            written: text.to_string(),
            path,
            list: std::marker::PhantomData,
        })
    }

    /// The expanded path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl<L: PathList> TryFrom<String> for ListedPath<L> {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl<L: PathList> From<ListedPath<L>> for String {
    fn from(entry: ListedPath<L>) -> Self {
        entry.written
    }
}

/// `[agent]` section of a rules file: the checkpoints of long runs
/// ([`crate::daemon::checkpoint`]), web search through the provider,
/// `web_fetch` and `show_file` (the registry's `agent.*` settings say what
/// each takes and what a project file may do: the checkpoints are the
/// user's layers' only, web search, `web_fetch` and `show_file` it may
/// only turn off).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_steps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_continues: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_fetch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_file: Option<bool>,
}

/// `[sandbox]` section of a rules file: what of the user's home the
/// confined shell may read (`sandbox.ssh_keys`, `sandbox.git_config`).
/// User layers only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_keys: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_config: Option<bool>,
}

/// `[shell]` section of a rules file: `!` shell mode. Unset fields inherit
/// from lower layers; the project file may only lower them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellSection {
    /// See [`ShellSettings::user_timeout_secs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_timeout_secs: Option<u64>,
}

/// `[search]` section of a rules file: how far one `glob` or `grep` may go
/// ([`crate::tools::SearchLimits`]). Unset fields inherit from lower
/// layers; the project file may only lower them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchSection {
    /// How long one search may take, in seconds (at least 1; default
    /// [`crate::tools::DEFAULT_SEARCH_BUDGET_SECS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_secs: Option<u64>,
    /// How many files and directories one search may examine (at least 1;
    /// default [`crate::tools::DEFAULT_SEARCH_MAX_ENTRIES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u64>,
}

/// `!` shell-mode settings after layering (deserialized as
/// [`AutoSettings`] is).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ShellSettings {
    /// How long a command the user runs with `!` may take before it is
    /// killed, in seconds (at least 1).
    pub user_timeout_secs: u64,
}

/// `[ui]` section of a rules file: how the transcript looks. Unset fields
/// inherit from lower layers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiSection {
    /// See [`UiSettings::helpers`] (`"folded"` or `"expanded"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helpers: Option<HelperView>,
    /// See [`UiSettings::bell`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bell: Option<bool>,
    /// See [`UiSettings::mouse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse: Option<bool>,
    /// See [`UiSettings::checklist`] (`"hidden"` or `"shown"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist: Option<ChecklistView>,
    /// See [`UiSettings::theme`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemeName>,
    /// See [`UiSettings::sidebar`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar: Option<bool>,
    /// See [`UiSettings::images`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<ImagesMode>,
}

/// `[ui]` settings after layering (deserialized as [`AutoSettings`] is).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct UiSettings {
    /// How helper (sub-agent) headers start: one folded line (default) or
    /// showing the helper's work.
    pub helpers: HelperView,
    /// Ring the terminal bell when a turn ends or an approval prompt opens
    /// while the terminal is not focused (default on).
    pub bell: bool,
    /// Whether the UI captures the mouse (default on; `--no-mouse` turns
    /// it off for one start). Read when the TUI starts.
    pub mouse: bool,
    /// Whether the task checklist shows under the input (Ctrl+T toggles
    /// it and records the choice; default hidden).
    pub checklist: ChecklistView,
    /// The colour theme (`None`: no layer chose one, so `muted`, or
    /// `mono` when `NO_COLOR` is set, or `terminal` on a terminal without
    /// 256 colours; [`ThemeName::effective`]).
    #[serde(default)]
    pub theme: Option<ThemeName>,
    /// Whether the side pane shows right of the conversation (Alt+S and
    /// `/sidebar` toggle it and record the choice; default off; hidden on
    /// a terminal under 100 columns whatever it says).
    pub sidebar: bool,
    /// How the side pane draws images (default `auto`).
    pub images: ImagesMode,
}

/// One `[[allow]]` / `[[deny]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleEntry {
    /// Tool name or glob.
    pub tool: String,
    /// Optional subject glob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arg: Option<String>,
    /// Optional exact subject (mutually exclusive with `arg`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

/// One `[endpoints.<name>]` table: an extra LLM endpoint (see
/// [`crate::endpoints`]). Unset fields inherit from lower layers.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointSection {
    /// `anthropic`, `openai` or `gemini` (validated when endpoints are built).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect: Option<String>,
    /// Base URL (e.g. `http://localhost:4000` for LiteLLM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Environment variable holding the API key: the only way to supply
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// An inline API key. Parsed only so that start-up can refuse it with a
    /// typed error naming `api_key_env`
    /// ([`crate::endpoints::EndpointError::InlineApiKey`]); never used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Tie-break when several endpoints list the same bare model id
    /// (higher wins; default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// The OpenAI-dialect API the endpoint is spoken to with
    /// (`responses`, the default, or `chat_completions`); only for the
    /// `openai` dialect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_style: Option<ApiStyle>,
    /// `endpoints.<name>.models`: the only models of the endpoint any
    /// agent, helper or classifier may run on (the endpoint's own ids). It
    /// replaces the endpoint's live listing. The user's, the workspace's and
    /// the command line's lists add up, as `instructions.files` do; `--replace`
    /// drops the lower layers' ([`crate::overlay`]). An empty list is refused
    /// at start ([`crate::endpoints::EndpointError::EmptyModels`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
}

impl fmt::Debug for EndpointSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointSection")
            .field("dialect", &self.dialect)
            .field("base_url", &self.base_url)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("priority", &self.priority)
            .field("api_style", &self.api_style)
            .field("models", &self.models)
            .finish()
    }
}

impl EndpointSection {
    /// Overwrite every field `other` sets; its `models` add to these (an
    /// id listed twice once).
    pub fn merge_from(&mut self, other: &Self) {
        let Self {
            dialect,
            base_url,
            api_key_env,
            api_key,
            priority,
            api_style,
            models,
        } = other;
        if let Some(more) = models {
            let list = self.models.get_or_insert_with(Vec::new);
            for id in more {
                if !list.contains(id) {
                    list.push(id.clone());
                }
            }
        }
        if dialect.is_some() {
            self.dialect.clone_from(dialect);
        }
        if base_url.is_some() {
            self.base_url.clone_from(base_url);
        }
        if api_key_env.is_some() {
            self.api_key_env.clone_from(api_key_env);
        }
        if api_key.is_some() {
            self.api_key.clone_from(api_key);
        }
        if priority.is_some() {
            self.priority = *priority;
        }
        if api_style.is_some() {
            self.api_style = *api_style;
        }
    }
}

/// The `[pricing]` table: `fetch = false` (the community price list is
/// not fetched, as `--no-pricing-fetch`) beside the `"<model id>"` override
/// tables. It reads as the map of overrides ([`std::ops::Deref`]); a model
/// named `fetch` cannot be overridden.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PricingTable {
    /// Whether the community price list may be fetched (`None`: unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch: Option<bool>,
    /// The overrides by model id.
    #[serde(flatten)]
    pub models: BTreeMap<String, PricingSection>,
}

impl PricingTable {
    /// Whether nothing is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fetch.is_none() && self.models.is_empty()
    }
}

impl std::ops::Deref for PricingTable {
    type Target = BTreeMap<String, PricingSection>;

    fn deref(&self) -> &Self::Target {
        &self.models
    }
}

impl std::ops::DerefMut for PricingTable {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.models
    }
}

impl<'a> IntoIterator for &'a PricingTable {
    type Item = (&'a String, &'a PricingSection);
    type IntoIter = std::collections::btree_map::Iter<'a, String, PricingSection>;

    fn into_iter(self) -> Self::IntoIter {
        self.models.iter()
    }
}

/// One `[pricing."<model id>"]` table: USD per million tokens for the cost
/// readout (see [`crate::pricing`]). Unset fields inherit from lower layers,
/// then from the fetched price lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PricingSection {
    /// Uncached input tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    /// Input tokens read from the prompt cache (default: `input`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<f64>,
    /// Input tokens written to the prompt cache (default: `input`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

impl PricingSection {
    /// Overwrite every field `other` sets.
    pub fn merge_from(&mut self, other: &Self) {
        let Self {
            input,
            output,
            cached_input,
            cache_write,
        } = *other;
        self.input = input.or(self.input);
        self.output = output.or(self.output);
        self.cached_input = cached_input.or(self.cached_input);
        self.cache_write = cache_write.or(self.cache_write);
    }

    /// The first field that is not a finite, non-negative number, if any.
    #[must_use]
    pub fn invalid_field(&self) -> Option<&'static str> {
        [
            ("input", self.input),
            ("output", self.output),
            ("cached_input", self.cached_input),
            ("cache_write", self.cache_write),
        ]
        .into_iter()
        .find(|(_, value)| value.is_some_and(|v| !v.is_finite() || v < 0.0))
        .map(|(name, _)| name)
    }
}

/// An endpoint after layering, with the layer that first defined it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredEndpoint {
    /// Merged settings.
    pub section: EndpointSection,
    /// Layer that defined the endpoint (later layers may only refine it).
    pub origin: RuleOrigin,
}

/// On-disk rules file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<AutoSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<RuleEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<RuleEntry>,
    /// Extra LLM endpoints by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub endpoints: BTreeMap<String, EndpointSection>,
    /// `[pricing]`: `fetch` and the price overrides by model id (USD per
    /// million tokens).
    #[serde(default, skip_serializing_if = "PricingTable::is_empty")]
    pub pricing: PricingTable,
    /// Anthropic thinking by model reference or id (user layers only).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub thinking: BTreeMap<String, ThinkingSetting>,
    /// Extra directories for the confined shell (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confinement: Option<ConfinementSection>,
    /// What of the user's home the confined shell reads (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxSection>,
    /// The checkpoints of long runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSection>,
    /// Instruction files of the user's own (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<InstructionsSection>,
    /// Skill directories of the user's own (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillsSection>,
    /// Helper (sub-agent) limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helpers: Option<HelpersSection>,
    /// `!` shell-mode settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellSection>,
    /// How far `glob` and `grep` may go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchSection>,
    /// Transcript display settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiSection>,
    /// The `rkat-tui-mob` daemon's settings (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonSection>,
    /// MCP server logins (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpSection>,
    /// The limits on the agents' commands (user layers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<super::limits::LimitsSection>,
}

/// `[mcp]` section of a rules file: how `/mcp login` receives the
/// authorization server's redirect, and which other tools' MCP files are
/// read. User layers only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpSection {
    /// The loopback redirect URI (`mcp.oauth_redirect_uri`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_redirect_uri: Option<String>,
    /// `mcp.files`: each layer's list adds to the lower ones'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<McpFilePath>>,
    /// `mcp.project_files`: read the project's MCP files of other tools
    /// while trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_files: Option<bool>,
    /// `mcp.shared`: read the shared config directory's `mcp/*.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
    /// `mcp.oauth_servers`: imported servers to treat as marked for
    /// OAuth; each layer's list adds to the lower ones'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_servers: Option<Vec<String>>,
}

/// `[daemon]` section of a rules file: how the `rkat-tui-mob` daemon of
/// the workspace presents itself. User layers only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonSection {
    /// The person every attached client decides approval requests as: the
    /// daemon binds the attach token to this principal (one per daemon).
    /// Default: the login name (`$USER`, else `$LOGNAME`, else `owner`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
}

impl RulesFile {
    /// Load a rules file; a missing file yields an empty one.
    pub fn load(path: &Path) -> Result<Self, RulesError> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|source| RulesError::Parse {
                path: path.to_path_buf(),
                source,
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(RulesError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// The file as a TOML table: the keys it sets, each as the file holds
    /// it after reading (a threshold as `300000` or `"70%"`).
    #[must_use]
    pub fn table(&self) -> toml::Table {
        toml::Table::try_from(self).unwrap_or_default()
    }

    /// The file's rules, tagged with `origin`.
    ///
    /// # Errors
    ///
    /// [`RulesError`] when a pattern is invalid.
    pub fn rules(&self, origin: RuleOrigin) -> Result<Vec<Rule>, RulesError> {
        let allow = self
            .allow
            .iter()
            .map(|e| Rule::from_entry(RuleKind::Allow, e, origin));
        let deny = self
            .deny
            .iter()
            .map(|e| Rule::from_entry(RuleKind::Deny, e, origin));
        allow.chain(deny).collect()
    }
}
