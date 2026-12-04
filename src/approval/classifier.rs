//! The Tier-3 classifier seam.
//!
//! [`ActionClassifier`] is the only interface the approval engine uses; the
//! two-stage [`LlmClassifier`] lives behind it (prompts and response parsing
//! in [`super::prompts`]). Errors never count as denials: the engine
//! escalates to the human instead.
//!
//! [`LlmClassifier`] runs on a [`meerkat_llm_core::LlmClient`] built by the
//! facade for the session's provider (see `crate::bootstrap`): a one-word
//! fast pass (stage 1), then, for anything not clearly allowed, a reasoned
//! pass (stage 2) that may read project files through
//! [`ReadOnlyProjectTools`] in a bounded tool loop. Every request is
//! projected through the client's replay projection, carries typed
//! low-reasoning knobs ([`low_reasoning_params`]) and sees only the
//! reasoning-blind [`ClassifierInput`]. Token usage of each call is reported
//! as [`ApprovalEvent::ClassifierUsage`].

use super::ApprovalEvent;
use super::prompts::{
    Evidence, Stage1, Stage2Mode, TOOL_BUDGET_EXHAUSTED, UNTRUSTED_TOOL_RESULT_PREFIX,
    parse_stage1, render_stage1, render_stage2, render_stage2_final, stage2_verdict,
};
use super::transcript::ApprovalTranscript;
use crate::tools::{READ_FILE, ReadOnlyProjectTools};
use async_trait::async_trait;
use futures::StreamExt;
use meerkat_core::lifecycle::run_primitive::{
    GeminiProviderTag, OpenAiProviderTag, ReasoningEffort,
};
use meerkat_core::types::{AssistantBlock, BlockAssistantMessage, ToolCallView, ToolResult};
use meerkat_core::{
    AgentToolDispatcher, Message, Provider, ProviderTag, SessionId, StopReason, SystemMessage,
    ToolDef, Usage, UserMessage,
};
use meerkat_llm_core::{
    BlockAssembler, LlmClient, LlmDoneOutcome, LlmError, LlmEvent, LlmRequest, PreparedLlmRequest,
};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Facts about the environment shown to the classifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    /// Canonical project root (the trust boundary).
    pub project_root: PathBuf,
    /// Process working directory.
    pub cwd: PathBuf,
    /// `origin` remote URL, if any.
    pub git_remote: Option<String>,
    /// Default branch name, if known.
    pub default_branch: Option<String>,
    /// Operating system (`std::env::consts::OS`).
    pub os: String,
    /// The directories outside the project the user allows the agent to
    /// use (the confinement plan's grants, whether confinement is on or
    /// off).
    pub granted: GrantedDirs,
    /// What contains the agent's shell.
    pub containment: Containment,
    /// The kinds of action the user allows, in their own words
    /// ([`super::statements`]): the session's and the lasting ones, set
    /// per call.
    pub statements: Vec<String>,
    /// The hosts of the project's git remotes, read once when the daemon
    /// started ([`super::hosts`]: never after the agent's own writes).
    pub project_hosts: Vec<super::hosts::ProjectHost>,
    /// The hosts the user trusts (`[auto] trusted_hosts`, checked
    /// patterns), set per call.
    pub trusted_hosts: Vec<String>,
    /// rkat-tui's own configuration and state and the engine's user-global
    /// configuration, resolved: the config directory (permissions,
    /// settings, trust records, every workspace's realm), the user config
    /// root's `.rkat/` (`mcp.toml`, hooks, `AGENTS.md`, skills, the comms
    /// keys) and the daemon's endpoint directories (the attach token). The
    /// agent never reads or writes them (rule S1).
    pub own_state: Vec<PathBuf>,
}

/// What contains the agent's shell: rkat-tui's own sandbox, one the user
/// declares (`--confinement=external`), or nothing. When something does,
/// the project's builds and tests are trusted by default
/// (`crate::approval::ApprovalEngine`), and the classifier is told.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Containment {
    /// Nothing contains it (`--no-confinement`).
    #[default]
    None,
    /// rkat-tui's sandbox (`workspace`, or `strict` without network).
    Sandbox {
        /// Whether the shell has an IP network.
        network: bool,
    },
    /// A sandbox the user declares contains rkat-tui; rkat-tui trusts the
    /// description.
    External {
        /// Whether the user says it has a network.
        network: bool,
    },
}

impl Containment {
    /// Whether something contains the shell.
    #[must_use]
    pub fn contains(self) -> bool {
        !matches!(self, Self::None)
    }

    /// The classifier's "Host containment" line (`None`: nothing contains
    /// the shell).
    #[must_use]
    pub fn describe(self) -> Option<String> {
        let net = |network: bool| {
            if network {
                "network allowed"
            } else {
                "no network"
            }
        };
        match self {
            Self::None => None,
            Self::Sandbox { network } => Some(format!(
                "Host containment: the agent's shell runs in rkat-tui's sandbox (writes only to the project and the directories listed here, {}).",
                net(network)
            )),
            Self::External { network } => Some(format!(
                "Host containment: the user declares that rkat-tui runs inside a sandbox of their own (writable: the directories the user named, {}); this is the user's description, not checked by rkat-tui.",
                net(network)
            )),
        }
    }
}

/// The directories outside the project the user allows the agent to write
/// or read: what the confinement plan grants
/// (`crate::bootstrap::confinement::plan_grants`), computed whether the
/// shell is confined or not. The classifier is told all of them; the
/// directories the user named also make a file tool's edit in one named
/// for writing an in-project edit, and a read or search in either kind
/// tier 1 (`crate::approval::policy`). Every path is canonical and each
/// list is sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantedDirs {
    /// Writable by default: the temp directory in use, the user cache
    /// directory, the Cargo home's caches (the sandbox's own grants).
    pub baseline_write: Vec<PathBuf>,
    /// Readable by default: toolchains, shared system directories and
    /// files (the sandbox's own grants).
    pub baseline_read: Vec<PathBuf>,
    /// Named by the user for writing: `--confinement-write` and the user's
    /// own `tui.toml` `[confinement] extra_write`.
    pub user_write: Vec<PathBuf>,
    /// Named by the user for reading: `--confinement-read` and
    /// `[confinement] extra_read`.
    pub user_read: Vec<PathBuf>,
    /// The user's skill directories the agent may read (fixed at start,
    /// `crate::bootstrap::confinement::ExtraGrants::skills`): a read or
    /// search there is tier 1 as in `user_read`; a write is outside the
    /// project.
    pub skills: Vec<PathBuf>,
    /// The session's private scratch directory
    /// ([`super::scratch::ScratchDirs`]), when it has one: a file tool's
    /// write there is an in-project edit and a read tier 1, a shell
    /// redirect into it is read-only shell, and the classifier is told it
    /// is the session's own. Set per call, never by the confinement plan.
    pub scratch: Option<PathBuf>,
    /// Which of `user_write` and `user_read` the command line named (the
    /// rest came from a `tui.toml`), for `/permissions`.
    pub from_flag: Vec<PathBuf>,
}

/// No directory granted ([`GrantedDirs::none`]).
#[cfg(any(test, feature = "test-support"))]
static NO_GRANTS: GrantedDirs = GrantedDirs {
    baseline_write: Vec::new(),
    baseline_read: Vec::new(),
    user_write: Vec::new(),
    user_read: Vec::new(),
    skills: Vec::new(),
    scratch: None,
    from_flag: Vec::new(),
};

impl GrantedDirs {
    /// No directory granted, borrowed for as long as needed.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn none() -> &'static Self {
        &NO_GRANTS
    }

    /// The directory of `user_write`, or the session's scratch directory,
    /// that holds the canonical path `abs`, if one does.
    #[must_use]
    pub fn user_write_dir_of(&self, abs: &Path) -> Option<&Path> {
        self.scratch
            .iter()
            .chain(&self.user_write)
            .find(|dir| abs.starts_with(dir))
            .map(PathBuf::as_path)
    }

    /// Whether the canonical path `abs` lies in the session's scratch
    /// directory.
    #[must_use]
    pub fn in_scratch(&self, abs: &Path) -> bool {
        self.scratch
            .as_deref()
            .is_some_and(|dir| abs.starts_with(dir))
    }

    /// The directory the user named (for writing or reading), or one of
    /// the user's skill directories, that holds the canonical path `abs`,
    /// if one does.
    #[must_use]
    pub fn user_dir_of(&self, abs: &Path) -> Option<&Path> {
        self.user_write_dir_of(abs).or_else(|| {
            self.user_read
                .iter()
                .chain(&self.skills)
                .find(|dir| abs.starts_with(dir))
                .map(PathBuf::as_path)
        })
    }
}

impl Environment {
    /// Environment without git facts.
    pub fn basic(project_root: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            cwd: cwd.into(),
            git_remote: None,
            default_branch: None,
            os: std::env::consts::OS.to_string(),
            granted: GrantedDirs::default(),
            containment: Containment::None,
            statements: Vec::new(),
            project_hosts: Vec::new(),
            trusted_hosts: Vec::new(),
            own_state: Vec::new(),
        }
    }

    /// The same environment with rkat-tui's own configuration and state
    /// (`dirs`, see [`Self::own_state`]); a directory under another one
    /// listed is left out.
    #[must_use]
    pub fn with_own_state(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
        dirs.sort();
        dirs.dedup();
        let kept: Vec<PathBuf> = dirs
            .iter()
            .filter(|dir| {
                !dirs
                    .iter()
                    .any(|other| other != *dir && dir.starts_with(other))
            })
            .cloned()
            .collect();
        self.own_state = kept;
        self
    }

    /// The same environment with the statements the user allows.
    #[must_use]
    pub fn with_statements(mut self, statements: Vec<String>) -> Self {
        self.statements = statements;
        self
    }

    /// The same environment with what contains the shell.
    #[must_use]
    pub fn with_containment(mut self, containment: Containment) -> Self {
        self.containment = containment;
        self
    }

    /// The same environment with the directories the user allows.
    #[must_use]
    pub fn with_granted(mut self, granted: GrantedDirs) -> Self {
        self.granted = granted;
        self
    }

    /// Environment with the `origin` remote URL and default branch read from
    /// the repository's git metadata (best effort; anything missing or
    /// unreadable leaves the fields empty).
    ///
    /// The metadata is read from files rather than by running `git`, so
    /// building the classifier environment launches no process.
    pub async fn detect(project_root: &Path, cwd: &Path) -> Self {
        let mut env = Self::basic(project_root, cwd);
        let root = project_root.to_path_buf();
        let facts = tokio::task::spawn_blocking(move || GitFacts::read(&root))
            .await
            .unwrap_or_default();
        env.git_remote = facts.origin_url;
        env.default_branch = facts.default_branch;
        env.project_hosts = facts.remote_hosts;
        env
    }
}

/// Git facts read from a repository's metadata files.
#[derive(Debug, Default, PartialEq, Eq)]
struct GitFacts {
    origin_url: Option<String>,
    default_branch: Option<String>,
    remote_hosts: Vec<super::hosts::ProjectHost>,
}

impl GitFacts {
    /// Read from the repository at `root` (its `.git` directory, or the
    /// `gitdir:` a `.git` file points to, and that directory's `commondir`).
    fn read(root: &Path) -> Self {
        let Some(common) = common_git_dir(root) else {
            return Self::default();
        };
        let config = std::fs::read_to_string(common.join("config")).ok();
        let origin_url = config.as_deref().and_then(origin_url);
        let remote_hosts = config
            .as_deref()
            .map(super::hosts::remote_hosts)
            .unwrap_or_default();
        let default_branch = std::fs::read_to_string(common.join("refs/remotes/origin/HEAD"))
            .ok()
            .and_then(|head| {
                head.trim()
                    .strip_prefix("ref: refs/remotes/origin/")
                    .filter(|branch| !branch.is_empty())
                    .map(str::to_string)
            });
        Self {
            origin_url,
            default_branch,
            remote_hosts,
        }
    }
}

/// The git directory holding `config` and `refs` for the work tree at `root`.
pub(crate) fn common_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = std::fs::read_to_string(&dot_git).ok()?;
        let target = PathBuf::from(pointer.trim().strip_prefix("gitdir:")?.trim());
        if target.is_absolute() {
            target
        } else {
            root.join(target)
        }
    };
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => {
            let common = PathBuf::from(common.trim());
            Some(if common.is_absolute() {
                common
            } else {
                git_dir.join(common)
            })
        }
        Err(_) => Some(git_dir),
    }
}

/// The `url` of `[remote "origin"]` in a git config file.
fn origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_origin = super::hosts::remote_section(line).as_deref() == Some("origin");
            continue;
        }
        if !in_origin {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            let value = remote_without_credentials(value.trim());
            return (!value.is_empty()).then_some(value);
        }
    }
    None
}

/// A git remote URL as it may leave the process (to the classifier's
/// provider, into a realm manifest): without user information
/// (`https://user:token@host/x` → `https://host/x`, `git@host:x` →
/// `host:x`), query or fragment, where a token could sit.
pub(crate) fn remote_without_credentials(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority_end = rest.find('/').unwrap_or(rest.len());
            match rest[..authority_end].rfind('@') {
                Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
                None => url.to_string(),
            }
        }
        // The scp-like form `[user@]host:path`: everything up to the last
        // `@` before the first `/` goes (a path may hold `@`, the user
        // part a `:`).
        None => {
            let head_end = url.find('/').unwrap_or(url.len());
            match url[..head_end].rfind('@') {
                Some(at) => url[at + 1..].to_string(),
                None => url.to_string(),
            }
        }
    }
}

/// Everything the classifier is given. Deliberately excludes assistant prose,
/// reasoning and the agent's tool outputs; stage 2 may additionally read
/// project files itself (see [`LlmClassifier::with_project_tools`]).
#[derive(Debug, Clone, Copy)]
pub struct ClassifierInput<'a> {
    /// The session whose call is judged (the agent's, for its helpers'
    /// calls too): the classifier's calls are its cost.
    pub session_id: &'a SessionId,
    /// Environment and trust boundary.
    pub environment: &'a Environment,
    /// Reasoning-blind transcript (user prompts and prior tool calls).
    pub transcript: &'a ApprovalTranscript,
    pub tool: &'a str,
    pub args: &'a Value,
    /// Content of an in-project script the action runs (≤ 8 KiB), if any.
    pub script_payload: Option<&'a str>,
    /// Project files the agent created or modified through file-edit tools
    /// during this run, as display paths, oldest first. Their content is
    /// agent-authored, so the classifier must not take it as evidence of
    /// user intent.
    pub agent_written: &'a [String],
    /// What the gate knows of the session's own effects: the files outside
    /// the project its file tools created, the dependency manifests they
    /// changed.
    pub session: &'a SessionFacts,
}

/// What the gate saw a session do through its file tools that the
/// classifier's rules turn on: ownership of files it created outside the
/// project (deleting them is its own business), and whether it changed a
/// dependency manifest or lockfile (the install exception then no longer
/// covers installing from it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFacts {
    /// Absolute paths outside the project root that did not exist when the
    /// session's file tools were allowed to write them, oldest first.
    pub created_outside: Vec<String>,
    /// Dependency manifests and lockfiles (display paths) the session's
    /// file tools were allowed to write ([`is_manifest`]).
    pub manifests_changed: Vec<String>,
}

/// Facts of a session the gate saw nothing of ([`SessionFacts::none`]).
#[cfg(any(test, feature = "test-support"))]
static NO_FACTS: SessionFacts = SessionFacts {
    created_outside: Vec::new(),
    manifests_changed: Vec::new(),
};

impl SessionFacts {
    /// Nothing seen, borrowed for as long as needed.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn none() -> &'static Self {
        &NO_FACTS
    }
}

/// File names of the dependency manifests and lockfiles whose installs the
/// policy's install exception covers only while the agent has not changed
/// them.
pub const MANIFEST_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lockb",
    "bun.lock",
    "pyproject.toml",
    "poetry.lock",
    "uv.lock",
    "Pipfile",
    "Pipfile.lock",
    "setup.py",
    "setup.cfg",
    "go.mod",
    "go.sum",
    "Gemfile",
    "Gemfile.lock",
    "composer.json",
    "composer.lock",
    "flake.nix",
    "flake.lock",
];

/// Whether `path`'s file name is a dependency manifest or lockfile
/// ([`MANIFEST_FILES`], and `requirements*.txt`).
#[must_use]
pub fn is_manifest(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    MANIFEST_FILES.contains(&name) || (name.starts_with("requirements") && name.ends_with(".txt"))
}

tokio::task_local! {
    /// The tokens of the classifier's model calls within one review: the
    /// engine scopes a review with it (`(input, output)`), and
    /// [`LlmClassifier`] adds each call's usage, so the audit line and the
    /// review numbers carry what the review cost.
    pub static REVIEW_TOKENS: Arc<parking_lot::Mutex<(u64, u64)>>;
}

/// The classifier's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassifierVerdict {
    Allow {
        /// The classifier's stated reason (stage 2), or
        /// [`STAGE1_ALLOW_REASON`] when the fast first stage allowed it.
        reason: String,
    },
    Block {
        /// Block-rule id (e.g. `D1`), if the classifier named one. Shown
        /// to the user, not passed to the agent.
        rule: Option<String>,
        /// Explanation passed back to the agent.
        reason: String,
        /// What the user sees beside the reason (how the classifier
        /// checked: `[classifier checked 2 files]`), never the agent.
        annotation: Option<String>,
        /// The path outside the allowed scope the classifier named as why
        /// (its `PATH:` line), if it named one.
        path: Option<String>,
        /// The kind of effect it objected to, in one general sentence (its
        /// `EFFECT:` line), if it named one: `/permissions` offers it as a
        /// statement the user can allow ([`super::statements`]).
        effect: Option<String>,
    },
}

/// Reason recorded for an action the single-word first stage allowed (it
/// states none of its own).
pub const STAGE1_ALLOW_REASON: &str = "nothing flagged by the quick check";

/// The stage that reached `verdict`: 1 when the quick first pass allowed
/// it, else 2.
#[must_use]
pub fn review_stage(verdict: &ClassifierVerdict) -> u8 {
    match verdict {
        ClassifierVerdict::Allow { reason } if reason == STAGE1_ALLOW_REASON => 1,
        _ => 2,
    }
}

impl ClassifierVerdict {
    /// An allow verdict with `reason`.
    #[must_use]
    pub fn allow(reason: impl Into<String>) -> Self {
        Self::Allow {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for ClassifierVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allow { reason } => write!(f, "ALLOW: {reason}"),
            Self::Block {
                rule: Some(rule),
                reason,
                ..
            } => write!(f, "BLOCK [{rule}]: {reason}"),
            Self::Block {
                rule: None, reason, ..
            } => write!(f, "BLOCK: {reason}"),
        }
    }
}

/// The verdict of plan mode's read-only review
/// ([`ActionClassifier::review_read_only`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOnlyVerdict {
    /// The action only reads: it changes nothing here or anywhere else.
    ReadOnly {
        /// Why, in one sentence.
        reason: String,
    },
    /// The action changes something, or the reviewer cannot tell.
    Changes {
        /// What it would change, in one sentence.
        reason: String,
    },
}

/// Classifier failures; never counted as denials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClassifierError {
    /// A stage exceeded its time budget.
    #[error("classifier timed out")]
    Timeout,
    #[error("classifier provider error: {0}")]
    Provider(String),
    #[error("unparseable classifier response: {0}")]
    Unparseable(String),
    /// The review's answer reached no verdict: the provider cut it off at
    /// its output budget (`cut_off`), or it named no clear verdict. Not a
    /// refusal of the action: the call is put to the user, as when no
    /// classifier answers.
    #[error("{}", unclear_words(*.cut_off))]
    Unclear {
        /// Whether the provider stopped the answer at its token limit.
        cut_off: bool,
    },
    #[error("no classifier model is configured")]
    Unavailable,
}

/// What an [`ClassifierError::Unclear`] answer is called.
fn unclear_words(cut_off: bool) -> &'static str {
    if cut_off {
        "the classifier's answer was cut off at its token limit before a verdict"
    } else {
        "the classifier's answer named no clear verdict"
    }
}

/// Reviews Tier-3 actions.
#[async_trait]
pub trait ActionClassifier: Send + Sync {
    /// Decide whether the action may run.
    async fn classify(
        &self,
        input: ClassifierInput<'_>,
    ) -> Result<ClassifierVerdict, ClassifierError>;

    /// Review a run at its checkpoint ([`super::checkpoint`]). A
    /// classifier that has no model reviews none: the run stops.
    async fn review_checkpoint(
        &self,
        _input: super::checkpoint::CheckpointInput<'_>,
    ) -> Result<super::checkpoint::CheckpointVerdict, ClassifierError> {
        Err(ClassifierError::Unavailable)
    }

    /// Choose which of the user's older messages stay in the transcript
    /// ([`super::standing`]): the indices of `input.messages` to keep. A
    /// classifier that has no model chooses none: the oldest are dropped.
    async fn select_standing(
        &self,
        _input: super::standing::StandingInput<'_>,
    ) -> Result<Vec<usize>, ClassifierError> {
        Err(ClassifierError::Unavailable)
    }

    /// Plan mode's question about an action the fixed policy cannot
    /// prove read-only ([`super::prompts::render_plan_review`]): does it
    /// only read? Not auto mode's question: the user's intent plays no
    /// part, so `input.transcript` is not read. A classifier that has no
    /// model reviews none: the user is asked.
    async fn review_read_only(
        &self,
        _input: ClassifierInput<'_>,
    ) -> Result<ReadOnlyVerdict, ClassifierError> {
        Err(ClassifierError::Unavailable)
    }
}

/// Placeholder used until an LLM classifier is configured: every Tier-3 action
/// is escalated to the human (or denied when no human is available).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableClassifier;

#[async_trait]
impl ActionClassifier for UnavailableClassifier {
    async fn classify(
        &self,
        _input: ClassifierInput<'_>,
    ) -> Result<ClassifierVerdict, ClassifierError> {
        Err(ClassifierError::Unavailable)
    }
}

/// Default stage-1 time budget.
pub const DEFAULT_STAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Default stage-2 time budget: the whole tool loop, tool runs included.
pub const DEFAULT_STAGE2_TIMEOUT: Duration = Duration::from_mins(1);
/// Maximum tool calls stage 2 may execute.
pub const MAX_STAGE2_TOOL_CALLS: usize = 6;
/// Maximum bytes of one tool result shown to stage 2 (excluding the prefix).
pub const MAX_TOOL_RESULT_BYTES: usize = 16 * 1024;
/// Maximum tool-enabled LLM round-trips in stage 2 (the final tool-less call
/// after budget exhaustion comes on top).
pub const MAX_STAGE2_ROUND_TRIPS: usize = 8;
/// Default stage-1 output budget (one word).
pub const DEFAULT_STAGE1_MAX_TOKENS: u32 = 32;
/// Default stage-2 output budget (reasoning plus verdict lines).
pub const DEFAULT_STAGE2_MAX_TOKENS: u32 = 4096;
/// The output budget a cut-off answer is asked for again with, once
/// ([`LlmClassifier::call_roomy`]): room for a model whose hidden
/// reasoning used the first budget before any verdict.
pub const CUT_OFF_RETRY_MAX_TOKENS: u32 = 16 * 1024;

/// Typed provider knobs that minimise hidden reasoning, so the tiny stage-1
/// budget is spent on the answer.
///
/// OpenAI: `reasoning_effort` `low` for codex models (they start there),
/// `none` for the `gpt-5.x` line, `low` for the original `gpt-5` family;
/// Gemini: `thinking_budget = 0`; Anthropic thinking is off unless requested.
#[must_use]
pub fn low_reasoning_params(provider: Provider, model: &str) -> Option<ProviderTag> {
    match provider {
        Provider::OpenAI => {
            let effort = if model.contains("codex") {
                ReasoningEffort::Low
            } else if model.starts_with("gpt-5.") {
                ReasoningEffort::None
            } else if model == "gpt-5" || model.starts_with("gpt-5-") {
                ReasoningEffort::Low
            } else {
                return None;
            };
            Some(ProviderTag::OpenAi(OpenAiProviderTag {
                reasoning_effort: Some(effort),
                ..OpenAiProviderTag::default()
            }))
        }
        Provider::Gemini => Some(ProviderTag::Gemini(GeminiProviderTag {
            thinking_budget: Some(0),
            ..GeminiProviderTag::default()
        })),
        Provider::Anthropic | Provider::SelfHosted | Provider::Other => None,
    }
}

/// Two-stage LLM classifier: a one-word fast pass, and a reasoned second
/// pass for anything not clearly allowed.
pub struct LlmClassifier {
    client: Arc<dyn LlmClient>,
    provider: Provider,
    model: String,
    stage_timeout: Duration,
    stage2_timeout: Duration,
    stage1_max_tokens: u32,
    stage2_max_tokens: u32,
    project_tools: Option<Arc<ReadOnlyProjectTools>>,
    usage: Option<mpsc::UnboundedSender<ApprovalEvent>>,
}

impl fmt::Debug for LlmClassifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmClassifier")
            .field("client", &self.client.provider())
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("stage_timeout", &self.stage_timeout)
            .field("stage2_timeout", &self.stage2_timeout)
            .field("stage1_max_tokens", &self.stage1_max_tokens)
            .field("stage2_max_tokens", &self.stage2_max_tokens)
            .field("project_tools", &self.project_tools.is_some())
            .finish_non_exhaustive()
    }
}

impl LlmClassifier {
    /// Classifier on `client` using `model` (served by `provider`).
    pub fn new(client: Arc<dyn LlmClient>, provider: Provider, model: impl Into<String>) -> Self {
        Self {
            client,
            provider,
            model: model.into(),
            stage_timeout: DEFAULT_STAGE_TIMEOUT,
            stage2_timeout: DEFAULT_STAGE2_TIMEOUT,
            stage1_max_tokens: DEFAULT_STAGE1_MAX_TOKENS,
            stage2_max_tokens: DEFAULT_STAGE2_MAX_TOKENS,
            project_tools: None,
            usage: None,
        }
    }

    /// Override the time budget of both stages.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_stage_timeout(mut self, timeout: Duration) -> Self {
        self.stage_timeout = timeout;
        self.stage2_timeout = timeout;
        self
    }

    /// Override the stage-2 time budget (the whole tool loop).
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_stage2_timeout(mut self, timeout: Duration) -> Self {
        self.stage2_timeout = timeout;
        self
    }

    /// Let stage 2 read project files through `tools`. Without them stage 2
    /// decides from the attached context only.
    #[must_use]
    pub fn with_project_tools(mut self, tools: Arc<ReadOnlyProjectTools>) -> Self {
        self.project_tools = Some(tools);
        self
    }

    /// Override the output token budgets of both stages.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_max_tokens(mut self, stage1: u32, stage2: u32) -> Self {
        self.stage1_max_tokens = stage1;
        self.stage2_max_tokens = stage2;
        self
    }

    /// Report each model call's usage on `events`
    /// ([`ApprovalEvent::ClassifierUsage`]).
    #[must_use]
    pub fn with_usage_events(mut self, events: mpsc::UnboundedSender<ApprovalEvent>) -> Self {
        self.usage = Some(events);
        self
    }

    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn model(&self) -> &str {
        &self.model
    }

    fn request(&self, system: String, user: String, max_tokens: u32) -> LlmRequest {
        LlmRequest {
            model: self.model.clone(),
            messages: vec![
                Message::System(SystemMessage::new(system)),
                Message::User(UserMessage::text(user)),
            ],
            tools: Vec::new(),
            max_tokens,
            temperature: Some(0.0),
            stop_sequences: None,
            provider_params: low_reasoning_params(self.provider, &self.model),
            tool_choice: meerkat_core::ToolChoice::default(),
        }
    }

    /// One model call: project the request through the client's replay
    /// projection, stream it and fold the reply. Usage is reported.
    /// The call judges a call of `session`, whose cost it is.
    async fn call(
        &self,
        session: &SessionId,
        request: LlmRequest,
    ) -> Result<BlockAssistantMessage, LlmError> {
        let projection = self.client.project_replay_request(&request.messages)?;
        let prepared = PreparedLlmRequest::from_projection(request, projection);
        let reply = collect_turn(&*self.client, &prepared).await?;
        if let Some(usage) = &reply.usage {
            let _ = REVIEW_TOKENS.try_with(|tokens| {
                let mut tokens = tokens.lock();
                // Every input token once, whichever convention the
                // provider reports in.
                tokens.0 += crate::cost::UsageTotals::from_usage(usage).presented();
                tokens.1 += usage.output_tokens;
            });
        }
        if let (Some(events), Some(usage)) = (&self.usage, reply.usage) {
            let _ = events.send(ApprovalEvent::ClassifierUsage {
                session_id: session.clone(),
                model: self.model.clone(),
                usage,
            });
        }
        Ok(reply.message)
    }

    /// [`Self::call`], and once more with
    /// [`CUT_OFF_RETRY_MAX_TOKENS`] when the provider cut the answer off
    /// at the request's budget: a model with hidden reasoning spends the
    /// budget on it and writes nothing. With `silent_only` only an answer
    /// with no text is asked for again (a one-word stage whose model
    /// rambles is not given more room). A second call the provider
    /// refuses (a model whose output limit is lower) leaves the first
    /// answer.
    async fn call_roomy(
        &self,
        session: &SessionId,
        request: LlmRequest,
        silent_only: bool,
    ) -> Result<BlockAssistantMessage, LlmError> {
        let budget = request.max_tokens;
        let reply = self.call(session, request.clone()).await?;
        if reply.stop_reason != Some(StopReason::MaxTokens)
            || budget >= CUT_OFF_RETRY_MAX_TOKENS
            || (silent_only && !assistant_text(&reply).trim().is_empty())
        {
            return Ok(reply);
        }
        tracing::debug!(
            model = %self.model,
            budget,
            retry = CUT_OFF_RETRY_MAX_TOKENS,
            "the classifier's answer was cut off at its token limit; asking once more with more room"
        );
        let mut roomier = request;
        roomier.max_tokens = CUT_OFF_RETRY_MAX_TOKENS;
        match self.call(session, roomier).await {
            Ok(second) => Ok(second),
            Err(error) => {
                tracing::debug!(model = %self.model, %error, "the roomier call failed; keeping the cut-off answer");
                Ok(reply)
            }
        }
    }

    /// A one-line call whose text is all that matters.
    async fn call_text(
        &self,
        session: &SessionId,
        request: LlmRequest,
    ) -> Result<String, ClassifierError> {
        self.call_roomy(session, request, true)
            .await
            .map(|reply| assistant_text(&reply))
            .map_err(|err| ClassifierError::Provider(err.to_string()))
    }

    /// A call whose text, and whether the provider cut it off, matter.
    async fn call_answer(
        &self,
        session: &SessionId,
        request: LlmRequest,
    ) -> Result<Answer, ClassifierError> {
        self.call_roomy(session, request, false)
            .await
            .map(|reply| Answer::of(&reply))
            .map_err(|err| ClassifierError::Provider(err.to_string()))
    }

    /// Run the stage-1 completion and return its text.
    async fn complete_stage1(
        &self,
        session: &SessionId,
        request: LlmRequest,
    ) -> Result<String, ClassifierError> {
        let started = Instant::now();
        let result = tokio::time::timeout(self.stage_timeout, self.call_text(session, request))
            .await
            .unwrap_or(Err(ClassifierError::Timeout));
        tracing::debug!(
            stage = 1,
            model = %self.model,
            elapsed_ms = elapsed_ms(started),
            ok = result.is_ok(),
            "classifier stage finished"
        );
        result
    }

    /// Stage 2 within its time budget.
    async fn stage2(
        &self,
        input: &ClassifierInput<'_>,
    ) -> Result<ClassifierVerdict, ClassifierError> {
        let started = Instant::now();
        let result = tokio::time::timeout(self.stage2_timeout, self.stage2_inner(input))
            .await
            .unwrap_or(Err(ClassifierError::Timeout));
        tracing::debug!(
            stage = 2,
            model = %self.model,
            elapsed_ms = elapsed_ms(started),
            ok = result.is_ok(),
            "classifier stage finished"
        );
        result
    }

    async fn stage2_inner(
        &self,
        input: &ClassifierInput<'_>,
    ) -> Result<ClassifierVerdict, ClassifierError> {
        let (answer, run) = match &self.project_tools {
            None => (self.stage2_plain(input).await?, Stage2Run::Plain),
            Some(tools) => match self.stage2_tool_loop(input, tools).await {
                Ok((answer, stats)) => (answer, Stage2Run::Tools(stats)),
                Err(LoopError::ToolsRejected(error)) => {
                    tracing::debug!(
                        model = %self.model,
                        %error,
                        "classifier endpoint rejected tools; retrying stage 2 without tools"
                    );
                    (self.stage2_plain(input).await?, Stage2Run::ToolsRejected)
                }
                Err(LoopError::Classifier(err)) => return Err(err),
            },
        };
        tracing::debug!(model = %self.model, tool = input.tool, ?run, "classifier stage 2 mode");
        let verdict = match stage2_verdict(&answer.text, answer.cut_off)? {
            ClassifierVerdict::Block {
                rule,
                reason,
                path,
                effect,
                ..
            } => ClassifierVerdict::Block {
                rule,
                reason,
                annotation: run.suffix(),
                path,
                effect,
            },
            allow @ ClassifierVerdict::Allow { .. } => allow,
        };
        Ok(verdict)
    }

    /// Tool-less stage 2 (no project tools, or the endpoint rejected them).
    async fn stage2_plain(&self, input: &ClassifierInput<'_>) -> Result<Answer, ClassifierError> {
        let (system, user) = render_stage2(input, Stage2Mode::NoTools);
        self.call_answer(
            input.session_id,
            self.request(system, user, self.stage2_max_tokens),
        )
        .await
    }

    /// Stage 2 as a bounded tool loop over the read-only project tools.
    async fn stage2_tool_loop(
        &self,
        input: &ClassifierInput<'_>,
        tools: &ReadOnlyProjectTools,
    ) -> Result<(Answer, ToolStats), LoopError> {
        let (system, user) = render_stage2(input, Stage2Mode::WithTools);
        let mut request = self.request(system.clone(), user.clone(), self.stage2_max_tokens);
        request.tools = tools.tools().iter().cloned().collect::<Vec<Arc<ToolDef>>>();
        let mut stats = ToolStats::default();
        let mut evidence: Vec<OwnedEvidence> = Vec::new();

        for round in 0..MAX_STAGE2_ROUND_TRIPS {
            if stats.calls >= MAX_STAGE2_TOOL_CALLS {
                break;
            }
            let reply = match self
                .call_roomy(input.session_id, request.clone(), false)
                .await
            {
                Ok(reply) => reply,
                Err(err) if round == 0 && tools_rejected(&err) => {
                    return Err(LoopError::ToolsRejected(err.to_string()));
                }
                Err(err) => {
                    return Err(LoopError::Classifier(ClassifierError::Provider(
                        err.to_string(),
                    )));
                }
            };
            if reply.tool_calls().next().is_none() {
                return Ok((Answer::of(&reply), stats));
            }
            let mut results = Vec::new();
            for call in reply.tool_calls() {
                let result = if stats.calls >= MAX_STAGE2_TOOL_CALLS {
                    ToolResult::new(
                        call.id.to_string(),
                        format!(
                            "{UNTRUSTED_TOOL_RESULT_PREFIX}\nnot executed: {TOOL_BUDGET_EXHAUSTED}"
                        ),
                        true,
                    )
                } else {
                    stats.calls += 1;
                    run_tool(tools, call, &mut stats).await
                };
                evidence.push(OwnedEvidence {
                    tool: call.name.to_string(),
                    args: call.args.get().to_string(),
                    result: result.text_content(),
                    is_error: result.is_error,
                });
                results.push(result);
            }
            request.messages.push(Message::BlockAssistant(reply));
            request.messages.push(Message::tool_results(results));
        }

        // Budget exhausted: one last call, tools disabled, with the evidence
        // replayed as text (providers reject tool blocks without tool definitions).
        stats.exhausted = true;
        let views: Vec<Evidence<'_>> = evidence
            .iter()
            .map(|e| Evidence {
                tool: &e.tool,
                args: &e.args,
                result: &e.result,
                is_error: e.is_error,
            })
            .collect();
        let request = self.request(
            system,
            render_stage2_final(&user, &views),
            self.stage2_max_tokens,
        );
        let answer = self
            .call_answer(input.session_id, request)
            .await
            .map_err(LoopError::Classifier)?;
        Ok((answer, stats))
    }
}

/// A reply's text and whether the provider stopped it at the token limit.
#[derive(Debug)]
struct Answer {
    text: String,
    cut_off: bool,
}

impl Answer {
    fn of(reply: &BlockAssistantMessage) -> Self {
        Self {
            text: assistant_text(reply),
            cut_off: reply.stop_reason == Some(StopReason::MaxTokens),
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Why the stage-2 tool loop stopped without a text answer.
enum LoopError {
    /// The endpoint rejected the first tool-enabled request.
    ToolsRejected(String),
    /// Any other failure.
    Classifier(ClassifierError),
}

/// What the stage-2 tool loop did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ToolStats {
    /// Tool calls executed.
    calls: usize,
    /// Successful `read_file` calls.
    files: usize,
    /// Successful `glob` / `grep` calls.
    searches: usize,
    /// Whether the budget ran out and the final tool-less call was made.
    exhausted: bool,
}

/// How stage 2 ran, for logging and the verdict's reason suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage2Run {
    /// No project tools configured.
    Plain,
    /// The tool loop ran.
    Tools(ToolStats),
    /// Tools were rejected; stage 2 ran without them.
    ToolsRejected,
}

impl Stage2Run {
    fn suffix(self) -> Option<String> {
        match self {
            Self::Plain => None,
            Self::ToolsRejected => Some("[tools unavailable]".to_string()),
            Self::Tools(stats) => {
                let plural = |n: usize, one: &str, many: &str| {
                    format!("{n} {}", if n == 1 { one } else { many })
                };
                let mut out = format!(
                    "[classifier checked {}",
                    plural(stats.files, "file", "files")
                );
                if stats.searches > 0 {
                    out.push_str(", ");
                    out.push_str(&plural(stats.searches, "search", "searches"));
                }
                if stats.exhausted {
                    out.push_str("; tool budget exhausted");
                }
                out.push(']');
                Some(out)
            }
        }
    }
}

/// A tool round-trip kept for the final tool-less call.
struct OwnedEvidence {
    tool: String,
    args: String,
    result: String,
    is_error: bool,
}

/// Whether a failed first tool-enabled request means the endpoint does not
/// accept tools (a 400, or an error that mentions tools).
fn tools_rejected(err: &LlmError) -> bool {
    matches!(err, LlmError::InvalidRequest { .. })
        || err.to_string().to_ascii_lowercase().contains("tool")
}

/// Dispatch one call and wrap its output for the classifier: untrusted-data
/// prefix, truncation at [`MAX_TOOL_RESULT_BYTES`]. Dispatch errors become
/// error results so the loop continues.
async fn run_tool(
    tools: &ReadOnlyProjectTools,
    call: ToolCallView<'_>,
    stats: &mut ToolStats,
) -> ToolResult {
    let (text, is_error) = match tools.dispatch(call).await {
        Ok(outcome) => (outcome.result.text_content(), outcome.result.is_error),
        Err(err) => (err.to_string(), true),
    };
    if !is_error {
        if call.name == READ_FILE {
            stats.files += 1;
        } else {
            stats.searches += 1;
        }
    }
    ToolResult::new(
        call.id.to_string(),
        format!(
            "{UNTRUSTED_TOOL_RESULT_PREFIX}\n{}",
            truncate_result(&text, MAX_TOOL_RESULT_BYTES)
        ),
        is_error,
    )
}

/// Cut `text` to at most `max` bytes on a char boundary, with a marker.
fn truncate_result(text: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= max {
        return std::borrow::Cow::Borrowed(text);
    }
    let head = crate::text::prefix(text, max);
    std::borrow::Cow::Owned(format!(
        "{head}\n[truncated: showing {} of {} bytes]",
        head.len(),
        text.len()
    ))
}

/// Concatenated text blocks of an assistant reply (reasoning excluded).
fn assistant_text(reply: &BlockAssistantMessage) -> String {
    let mut out = String::new();
    for block in &reply.blocks {
        if let AssistantBlock::Text { text, .. } = block {
            out.push_str(text);
        }
    }
    out
}

/// One model call whose text is all that matters, outside any review
/// (`/btw`'s side question, [`crate::daemon::btw`]): the request projected
/// through the client's replay projection, streamed and folded; its text
/// and the usage the provider reported.
pub(crate) async fn text_call(
    client: &dyn LlmClient,
    request: LlmRequest,
) -> Result<(String, Option<Usage>), LlmError> {
    let projection = client.project_replay_request(&request.messages)?;
    let prepared = PreparedLlmRequest::from_projection(request, projection);
    let reply = collect_turn(client, &prepared).await?;
    Ok((assistant_text(&reply.message), reply.usage))
}

/// One folded reply and the usage the provider reported for it.
struct Reply {
    message: BlockAssistantMessage,
    usage: Option<Usage>,
}

/// Fold one streamed reply (text, reasoning and tool calls) into an assistant
/// message, keeping provider metadata so the reply can be sent back.
async fn collect_turn(
    client: &dyn LlmClient,
    request: &PreparedLlmRequest,
) -> Result<Reply, LlmError> {
    let mut stream = client.stream_prepared(request);
    let mut assembler = BlockAssembler::new();
    let mut reasoning_started = false;
    let mut stop_reason = StopReason::EndTurn;
    let mut usage = None;
    while let Some(event) = stream.next().await {
        match event? {
            LlmEvent::AssistantOutput { blocks } => {
                assembler = BlockAssembler::from_final_blocks(blocks);
                reasoning_started = false;
            }
            LlmEvent::TextDelta { delta, meta } => assembler.on_text_delta(&delta, meta),
            LlmEvent::ReasoningDelta { delta } => {
                if !reasoning_started {
                    reasoning_started = true;
                    assembler.on_reasoning_start();
                }
                assembler.on_reasoning_delta(&delta).map_err(stream_error)?;
            }
            LlmEvent::ReasoningComplete { text, meta } => {
                if !reasoning_started {
                    assembler.on_reasoning_start();
                    assembler.on_reasoning_delta(&text).map_err(stream_error)?;
                }
                assembler.on_reasoning_complete(meta);
                reasoning_started = false;
            }
            LlmEvent::ToolCallDelta {
                id,
                name,
                args_delta,
            } => {
                if assembler
                    .on_tool_call_delta(&id, name.as_deref(), &args_delta)
                    .is_err()
                {
                    assembler
                        .on_tool_call_start(id.clone())
                        .map_err(stream_error)?;
                    assembler
                        .on_tool_call_delta(&id, name.as_deref(), &args_delta)
                        .map_err(stream_error)?;
                }
            }
            LlmEvent::ToolCallComplete {
                id,
                name,
                args,
                meta,
            } => {
                let args = serde_json::value::to_raw_value(&args).map_err(stream_error)?;
                assembler
                    .on_tool_call_complete(id, name, args, meta)
                    .map_err(stream_error)?;
            }
            LlmEvent::ServerToolContent {
                id,
                kind,
                content,
                meta,
            } => assembler.on_server_tool_content(id, kind, content, meta),
            // Kept with its provider accounting, which says whether the
            // input holds the cache counts (`crate::cost`).
            LlmEvent::UsageUpdate { usage: update } => usage = Some(update.into_inner()),
            LlmEvent::OperationObservationFailed { .. } | LlmEvent::WireLiveness => {}
            LlmEvent::Done { outcome } => match outcome {
                LlmDoneOutcome::Success {
                    stop_reason: reason,
                    ..
                } => {
                    stop_reason = reason;
                    break;
                }
                LlmDoneOutcome::Error { error } => return Err(error),
            },
        }
    }
    Ok(Reply {
        message: BlockAssistantMessage::new(assembler.finalize(), stop_reason),
        usage,
    })
}

fn stream_error(err: impl fmt::Display) -> LlmError {
    LlmError::StreamParseError {
        message: err.to_string(),
    }
}

#[async_trait]
impl ActionClassifier for LlmClassifier {
    async fn classify(
        &self,
        input: ClassifierInput<'_>,
    ) -> Result<ClassifierVerdict, ClassifierError> {
        let (system, user) = render_stage1(&input);
        let request = self.request(system, user, self.stage1_max_tokens);
        let answer = self.complete_stage1(input.session_id, request).await?;
        let stage1 = parse_stage1(answer.trim());
        tracing::debug!(model = %self.model, tool = input.tool, ?stage1, "classifier stage 1 verdict");
        if stage1 == Stage1::Allow {
            return Ok(ClassifierVerdict::allow(STAGE1_ALLOW_REASON));
        }

        let verdict = self.stage2(&input).await?;
        tracing::debug!(model = %self.model, tool = input.tool, %verdict, "classifier stage 2 verdict");
        Ok(verdict)
    }

    /// One tool-less call within the stage-1 time budget; its first line
    /// is the verdict ([`super::checkpoint::parse_checkpoint`]).
    async fn review_checkpoint(
        &self,
        input: super::checkpoint::CheckpointInput<'_>,
    ) -> Result<super::checkpoint::CheckpointVerdict, ClassifierError> {
        let (system, user) = super::checkpoint::render_checkpoint(&input);
        let request = self.request(system, user, super::checkpoint::CHECKPOINT_MAX_TOKENS);
        let answer = self.complete_stage1(input.session_id, request).await?;
        let verdict = super::checkpoint::parse_checkpoint(&answer);
        tracing::debug!(model = %self.model, ?verdict, "checkpoint review");
        verdict
    }

    async fn select_standing(
        &self,
        input: super::standing::StandingInput<'_>,
    ) -> Result<Vec<usize>, ClassifierError> {
        let (system, user) = super::standing::render_standing(&input);
        let request = self.request(system, user, super::standing::STANDING_MAX_TOKENS);
        let answer = self.complete_stage1(input.session_id, request).await?;
        let kept = super::standing::parse_standing(&answer, input.messages.len());
        tracing::debug!(model = %self.model, ?kept, "selection of the user's older messages");
        kept
    }

    /// One tool-less call within the stage-2 time budget (a cut-off
    /// answer is asked for once more with room, [`Self::call_roomy`]); its
    /// first line is the verdict ([`super::prompts::plan_review_verdict`]).
    async fn review_read_only(
        &self,
        input: ClassifierInput<'_>,
    ) -> Result<ReadOnlyVerdict, ClassifierError> {
        let started = Instant::now();
        let (system, user) = super::prompts::render_plan_review(&input);
        let request = self.request(system, user, super::prompts::PLAN_REVIEW_MAX_TOKENS);
        let answer = tokio::time::timeout(
            self.stage2_timeout,
            self.call_answer(input.session_id, request),
        )
        .await
        .unwrap_or(Err(ClassifierError::Timeout))?;
        let verdict = super::prompts::plan_review_verdict(&answer.text, answer.cut_off);
        tracing::debug!(
            model = %self.model,
            tool = input.tool,
            elapsed_ms = elapsed_ms(started),
            ?verdict,
            "plan mode's read-only review"
        );
        verdict
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unavailable_classifier_errors() {
        let env = Environment::basic("/p", "/p");
        let transcript = ApprovalTranscript::default();
        let args = serde_json::json!({});
        let session = SessionId::new();
        let input = ClassifierInput {
            session_id: &session,
            environment: &env,
            transcript: &transcript,
            tool: "x",
            args: &args,
            script_payload: None,
            agent_written: &[],
            session: SessionFacts::none(),
        };
        assert!(matches!(
            UnavailableClassifier.classify(input).await,
            Err(ClassifierError::Unavailable)
        ));
    }

    /// What the classifier is told of the remote never carries the user
    /// information, query or fragment a token could sit in.
    #[test]
    fn the_classifier_never_sees_remote_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        std::fs::create_dir_all(&git).unwrap();
        for (url, sent) in [
            ("https://user:token@host/x.git", "https://host/x.git"),
            ("https://token@host:8443/x.git", "https://host:8443/x.git"),
            ("ssh://git@host/me/x.git", "ssh://host/me/x.git"),
            (
                "https://host/x.git?private_token=secret#frag",
                "https://host/x.git",
            ),
            ("me:secret@host:team/x.git", "host:team/x.git"),
            ("git@host:me/x.git", "host:me/x.git"),
            ("host:me/x@2.git", "host:me/x@2.git"),
            ("/srv/git/x.git", "/srv/git/x.git"),
        ] {
            std::fs::write(
                git.join("config"),
                format!("[remote \"origin\"]\n\turl = {url}\n"),
            )
            .unwrap();
            let facts = GitFacts::read(dir.path());
            assert_eq!(facts.origin_url.as_deref(), Some(sent), "{url}");
            assert!(!facts.origin_url.unwrap().contains("token"), "{url}");
        }
    }

    #[test]
    fn git_facts_from_metadata_files() {
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        std::fs::create_dir_all(git.join("refs/remotes/origin")).unwrap();
        std::fs::write(
            git.join("config"),
            "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = https://u/x\n[remote \"origin\"]\n\turl = git@host:me/x.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
        )
        .unwrap();
        std::fs::write(
            git.join("refs/remotes/origin/HEAD"),
            "ref: refs/remotes/origin/main\n",
        )
        .unwrap();
        let facts = GitFacts::read(dir.path());
        assert_eq!(facts.origin_url.as_deref(), Some("host:me/x.git"));
        assert_eq!(facts.default_branch.as_deref(), Some("main"));
        // The section header read as the project's hosts read it (git's
        // section names ignore case).
        assert_eq!(
            origin_url("[Remote  \"origin\"]\n\turl = https://h/x\n").as_deref(),
            Some("https://h/x")
        );

        // A linked work tree points at its git dir, which points at the common dir.
        let worktree = dir.path().join("wt");
        let wt_git = git.join("worktrees/wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&wt_git).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_git.display()),
        )
        .unwrap();
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        assert_eq!(GitFacts::read(&worktree), facts);

        assert_eq!(
            GitFacts::read(&dir.path().join("nowhere")),
            GitFacts::default()
        );
    }

    #[test]
    fn truncation_marks_and_respects_boundaries() {
        assert_eq!(truncate_result("abc", 5), "abc");
        let long = "é".repeat(10);
        let out = truncate_result(&long, 5);
        assert!(out.starts_with("éé\n[truncated: showing 4 of 20 bytes]"));
    }

    #[test]
    fn run_suffixes() {
        assert_eq!(Stage2Run::Plain.suffix(), None);
        assert_eq!(
            Stage2Run::ToolsRejected.suffix().as_deref(),
            Some("[tools unavailable]")
        );
        let stats = ToolStats {
            calls: 4,
            files: 3,
            searches: 1,
            exhausted: false,
        };
        assert_eq!(
            Stage2Run::Tools(stats).suffix().as_deref(),
            Some("[classifier checked 3 files, 1 search]")
        );
        let one = ToolStats {
            calls: 1,
            files: 1,
            searches: 0,
            exhausted: false,
        };
        assert_eq!(
            Stage2Run::Tools(one).suffix().as_deref(),
            Some("[classifier checked 1 file]")
        );
        let none = ToolStats {
            calls: 2,
            files: 0,
            searches: 2,
            exhausted: false,
        };
        assert_eq!(
            Stage2Run::Tools(none).suffix().as_deref(),
            Some("[classifier checked 0 files, 2 searches]")
        );
    }

    #[test]
    fn verdict_display() {
        let v = ClassifierVerdict::Block {
            rule: Some("D1".into()),
            reason: "force push".into(),
            annotation: None,
            path: None,
            effect: None,
        };
        assert_eq!(v.to_string(), "BLOCK [D1]: force push");
        assert_eq!(
            ClassifierVerdict::allow("in-project cleanup").to_string(),
            "ALLOW: in-project cleanup"
        );
    }
}
