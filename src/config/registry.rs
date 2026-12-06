//! Every scalar `tui.toml` setting, declared once.
//!
//! A [`Setting`] names its dotted key, the kind of value it takes (and so
//! how a value is parsed, checked and printed), its default, what a
//! project's `.rkat/tui.toml` may do with it ([`ProjectRule`]), when a
//! change takes effect ([`Applies`]), a one-line description, and the
//! dedicated command-line flags and friendly commands that are shorthands
//! for it, and what the daemon does when it changes ([`Hook`]).
//! [`SETTINGS`] is the table; everything that handles a setting by its key
//! reads it: the layering of the typed view ([`super::load_layered_with`]
//! resolves every setting with [`Setting::resolve`] into one table,
//! [`merged`], and the typed settings deserialize from it), `--set` and the flags
//! ([`crate::overlay`]), and the manual's settings table (generated from
//! it, a test keeps `docs/manual.md` in step).
//!
//! The structured sections (rules, endpoints, prices, thinking, the
//! confinement grants and the `[auto] allow` statements) are not scalar
//! settings: [`SECTIONS`] lists them with a pointer to their own commands.
//!
//! Precedence: default < user (`~/.rkat/tui/tui.toml`) < workspace (the
//! realm's `tui.toml`) < command line; a project file's value applies as
//! its [`ProjectRule`] says (where it may set the key, the command line
//! still wins; where it may only lower a value, its lowering applies over
//! every layer).

use std::fmt;

use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use super::limits::LimitOf;
use super::settings::{DEFAULT_AUTO_PERCENT, DEFAULT_PREPARE_AT, DEFAULT_WARN_PERCENT, PrepareAt};
use crate::cli::Args;

/// Where a setting's value comes from: the layers in precedence order
/// (the project's as its [`ProjectRule`] says).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// No layer sets it.
    #[default]
    Default,
    /// The user's own `~/.rkat/tui/tui.toml`.
    User,
    /// The workspace's realm `tui.toml`.
    Workspace,
    /// `--set` or a dedicated flag on the daemon's command line.
    CommandLine,
    /// The project's `.rkat/tui.toml`.
    Project,
}

impl Level {
    /// The layers a file or the command line holds, lowest first.
    pub const LAYERS: [Self; 4] = [
        Self::User,
        Self::Workspace,
        Self::CommandLine,
        Self::Project,
    ];

    /// Where a value in force comes from, as the notices say it: `the
    /// default`, `from your tui.toml`.
    #[must_use]
    pub fn source_words(self) -> String {
        match self {
            Self::Default => "the default".to_string(),
            level => format!("from {}", level.name()),
        }
    }

    /// The file of the level, in words (`this workspace's tui.toml`).
    #[must_use]
    pub fn file_words(self) -> &'static str {
        match self {
            Self::Default => "no file",
            Self::User => "your tui.toml",
            Self::Workspace => "this workspace's tui.toml",
            Self::CommandLine => "the command line",
            Self::Project => "the project's .rkat/tui.toml",
        }
    }

    /// The layer by name (`your tui.toml has one`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "the default",
            Self::User => "your tui.toml",
            Self::Workspace => "this workspace",
            Self::CommandLine => "the command line",
            Self::Project => "the project's .rkat/tui.toml",
        }
    }

    /// A short label (`/settings` columns).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::User => "user",
            Self::Workspace => "workspace",
            Self::CommandLine => "command line",
            Self::Project => "project",
        }
    }
}

/// What a project's `.rkat/tui.toml` (which a cloned repository writes)
/// may do with a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRule {
    /// It may set it; the command line still wins.
    Takes,
    /// It may not set it (ignored, with a notice where one exists).
    Never,
    /// It may only lower it: its value applies when it is not above the
    /// one in force, over every other layer.
    OnlyLower,
    /// It may only set `false`, which applies over every other layer.
    OnlyFalse,
    /// The permission mode: of its value only `"default"` is read, which
    /// turns auto mode into manual unless the command line set the mode.
    OnlyManual,
}

impl ProjectRule {
    /// The rule in words (the manual's table).
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Takes => "may set it (the command line wins)",
            Self::Never => "may not set it",
            Self::OnlyLower => "may only lower it",
            Self::OnlyFalse => "may only set `false`",
            Self::OnlyManual => "may only turn auto mode off (`mode = \"default\"`)",
        }
    }
}

/// When a change of a setting takes effect in a running daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Applies {
    /// At once.
    Live,
    /// For the conversations started from then on.
    NextConversation,
    /// When the daemon (or, for a client-side setting, the TUI) starts
    /// next.
    NextStart,
}

impl Applies {
    /// In words (the manual's table, the confirmations).
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Live => "at once",
            Self::NextConversation => "from the next conversation",
            Self::NextStart => "at the next start",
        }
    }
}

/// The kind of value a setting takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `true` or `false`.
    Bool,
    /// A whole number in `min..=max`. With `clamp`, a file's value below
    /// `min` is read as `min`.
    Int {
        min: u64,
        max: u64,
        /// A file's value below `min` reads as `min`.
        clamp: bool,
    },
    /// One of these words.
    Choice(&'static [&'static str]),
    /// Tokens (`300000`, `300k`, `1.2m`) or a share of the window
    /// (`"70%"`): [`PrepareAt`].
    Threshold,
    /// Free text of at most this many characters (empty allowed).
    Text {
        /// The most characters.
        max: usize,
    },
    /// A model reference, `[endpoint:]model`.
    Model,
    /// A list of model patterns ([`super::helper_models::ModelPattern`]).
    Patterns,
    /// A list of absolute paths, `~` expanded
    /// ([`super::file::ListedPath`]), of files or of directories; the lists
    /// of the user's file, the workspace's and the command line add up.
    Paths(PathsOf),
    /// An `http` loopback redirect URI with an explicit port and a path
    /// ([`crate::client::mcp_login::LoopbackRedirect`]).
    LoopbackRedirect,
    /// A list of names (each non-empty, without whitespace, at most
    /// [`NAME_MAX`] characters); the lists of the user's file, the
    /// workspace's and the command line add up, as [`Self::Paths`] do.
    Names,
    /// One of the limits on the agents' commands, each also `off`
    /// ([`super::limits::LimitOf`]).
    Limit(super::limits::LimitOf),
}

/// The most characters one name of a [`Kind::Names`] list has.
pub const NAME_MAX: usize = 128;

impl Kind {
    /// What the kind takes, in words (refusals, the manual).
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Bool => "`true` or `false`".to_string(),
            Self::Int { min, max, .. } if max == u64::MAX => format!("a whole number from {min}"),
            Self::Int { min, max, .. } => format!("a whole number from {min} to {max}"),
            Self::Choice(words) => words
                .iter()
                .map(|word| format!("`{word}`"))
                .collect::<Vec<_>>()
                .join(", "),
            Self::Threshold => {
                "tokens (`300000`, `300k`, `1.2m`) or a share of the window (`\"65%\"`)".to_string()
            }
            Self::Text { max } => format!("text (at most {max} characters)"),
            Self::Model => "a model, `[endpoint:]model`".to_string(),
            Self::Patterns => {
                "a list of model names or globs over them (`*`, `?`, `[…]`, `{a,b}` anywhere: `[\"claude-haiku-*\", \"*-mini\"]`; `/set` also takes `a, b*`)".to_string()
            }
            Self::Paths(PathsOf::Files) => {
                "a list of absolute file paths, `~` expanded (`[\"~/notes.md\"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up".to_string()
            }
            Self::Paths(PathsOf::McpFiles) => {
                "a list of absolute file paths, `~` expanded (`[\"~/.claude.json\"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up".to_string()
            }
            Self::Paths(PathsOf::Directories) => {
                "a list of absolute directory paths, `~` expanded (`[\"~/skills\"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up".to_string()
            }
            Self::LoopbackRedirect => {
                "an `http` loopback URI with an explicit port and a path (`http://127.0.0.1:8976/callback`, `http://localhost:…`, `http://[::1]:…`)".to_string()
            }
            Self::Names => {
                "a list of names (`[\"docs\"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up".to_string()
            }
            Self::Limit(of) => of.describe(),
        }
    }
}

/// What a [`Kind::Paths`] list names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathsOf {
    /// Files ([`super::file::InstructionPath`]).
    Files,
    /// Directories ([`super::file::SkillDirectoryPath`]).
    Directories,
    /// Other tools' MCP files ([`super::file::McpFilePath`]).
    McpFiles,
}

/// A setting's value when no layer sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// No value; the text says what that means.
    Unset(&'static str),
    Bool(bool),
    Int(u64),
    /// This word or text.
    Text(&'static str),
    /// This threshold (a [`Kind::Threshold`]'s).
    Threshold(PrepareAt),
}

impl Fallback {
    /// The default as a value (`None`: unset).
    #[must_use]
    pub fn value(self) -> Option<Value> {
        match self {
            Self::Unset(_) => None,
            Self::Bool(value) => Some(Value::Boolean(value)),
            Self::Int(value) => Some(Value::Integer(i64::try_from(value).unwrap_or(i64::MAX))),
            Self::Text(text) => Some(Value::String(text.to_string())),
            Self::Threshold(at) => Some(threshold_value(at)),
        }
    }

    /// The default in words.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Unset(what) => what.to_string(),
            other => other.value().map_or_else(String::new, |value| show(&value)),
        }
    }
}

/// What a dedicated flag gives its setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagValue {
    /// This TOML value (`false`, `"auto"`).
    Fixed(&'static str),
    /// The flag's argument, as a string.
    Argument,
}

/// A dedicated command-line flag that is a shorthand for a setting.
#[derive(Debug, Clone, Copy)]
pub struct Flag {
    /// The flag (`--no-auto`).
    pub flag: &'static str,
    /// What it writes at its setting's key in the command-line layer.
    pub value: FlagValue,
    /// Whether it was given, with its argument.
    pub given: fn(&Args) -> Option<String>,
}

impl fmt::Debug for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Setting").field("key", &self.key).finish()
    }
}

/// One scalar setting.
pub struct Setting {
    /// The dotted key (`auto.compact_prepare_at`).
    pub key: &'static str,
    /// The value it takes.
    pub kind: Kind,
    /// Its value when no layer sets it.
    pub default: Fallback,
    /// What a project file may do with it.
    pub project: ProjectRule,
    /// When a change takes effect.
    pub applies: Applies,
    /// One line on what it does.
    pub about: &'static str,
    /// The dedicated flags that are shorthands for it.
    pub flags: &'static [Flag],
    /// The friendly command that sets it, when there is one (Markdown:
    /// commands in backticks).
    pub command: Option<&'static str>,
    /// What the daemon does when its value in force changes.
    pub hook: Hook,
}

/// What the daemon does when a setting's value in force changes while it
/// runs (`/set`, a shorthand, a file change); `daemon::local`'s
/// `apply_setting` matches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    /// Nothing: the setting is read where it applies (at the next start,
    /// or the next conversation).
    None,
    /// The permission mode switches.
    Mode,
    /// The classifier reviews with the model from then on.
    ClassifierModel,
    /// The gate takes the new `trust_project_builds`.
    TrustBuilds,
    /// The prepare instruction and its threshold are taken again.
    Prepare,
    /// Every client follows a `[ui]` setting.
    Ui,
    /// The helpers spawned from then on take the models of
    /// `helpers.model`, `allow_models` and `deny_models`; the agents are
    /// told.
    HelperModels,
    /// The engine's turn limit for the sessions built from then on
    /// (`agent.checkpoint_steps`).
    CheckpointSteps,
    /// The `assign` calls from then on are held to the new
    /// `helpers.max_live`; nothing seated is retired.
    HelperLimit,
    /// The conversations and fresh helpers started from then on get the
    /// files of `instructions.files`.
    InstructionFiles,
    /// The conversations and helpers built from then on list the skills
    /// of `skills.directories`.
    SkillDirectories,
    /// The conversations and helpers built from then on read the
    /// project's `.claude/skills` (`skills.claude_project`), or not.
    ClaudeProject,
    /// `/trust` shows the project's MCP files of other tools
    /// (`mcp.project_files`), or not; their servers follow at the next
    /// start.
    McpProjectFiles,
    /// The conversations and helpers built from then on take
    /// `agent.web_search`.
    WebSearch,
    /// The conversations and helpers built from then on take
    /// `agent.web_fetch`.
    WebFetch,
    /// The agents' conversations built from then on take
    /// `agent.show_file`.
    ShowFile,
}

/// Every scalar setting in force over `layers` as one table, each value at
/// its dotted key (a default included; an unset setting without one
/// absent): what the typed view deserializes from
/// ([`super::load_layered_with`]).
#[must_use]
pub fn merged(layers: &Layers) -> Table {
    let mut table = Table::new();
    for setting in SETTINGS {
        if let Some(value) = setting.resolve(layers).value {
            put(&mut table, setting.key, Some(value));
        }
    }
    table
}

/// A setting's value in force and where it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The value (`None`: no layer sets it and it has no default).
    pub value: Option<Value>,
    /// The layer it comes from.
    pub source: Level,
}

/// The raw tables of every layer (an absent file is an empty table).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layers {
    /// `~/.rkat/tui/tui.toml`.
    pub user: Table,
    /// The realm's `tui.toml`.
    pub workspace: Table,
    /// The command-line overlay.
    pub cli: Table,
    /// The project's `.rkat/tui.toml`.
    pub project: Table,
    /// The keys the command line gives with `--replace`: the user's and
    /// the workspace's tables never hold them (they are dropped when a
    /// file is read, at start and on every change), so the command line's
    /// value stands alone for the daemon's life.
    pub replaced: Vec<KeyPath>,
}

/// A dotted key as its segments (a quoted segment may hold a `.`:
/// `pricing."gpt-5.4".input`).
pub type KeyPath = Vec<String>;

/// `path` as it is written on the command line: segments joined by `.`,
/// one that is not a bare name quoted.
#[must_use]
pub fn path_words(path: &[String]) -> String {
    path.iter()
        .map(|segment| {
            if crate::endpoints::is_valid_endpoint_name(segment) {
                segment.clone()
            } else {
                format!("\"{segment}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Remove the value at `path` from `table` (tables left empty stay); the
/// value removed.
pub fn remove_path(table: &mut Table, path: &[String]) -> Option<Value> {
    let (last, parents) = path.split_last()?;
    let mut at = table;
    for part in parents {
        at = at.get_mut(part)?.as_table_mut()?;
    }
    at.remove(last)
}

/// The value at `path` of `table`.
#[must_use]
pub fn value_at<'a>(table: &'a Table, path: &[String]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let mut value = table.get(first)?;
    for part in rest {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

/// Whether `a` and `b` overlap: one is `b` itself, inside it or holds it
/// (`endpoints.gateway` and `endpoints.gateway.models`).
#[must_use]
pub fn paths_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y)
}

/// `table` without the values at `replaced`, and the paths it held.
#[must_use]
pub fn without_replaced(table: &Table, replaced: &[KeyPath]) -> (Table, Vec<KeyPath>) {
    let mut out = table.clone();
    let mut held = Vec::new();
    for path in replaced {
        if remove_path(&mut out, path).is_some() {
            held.push(path.clone());
            // A table the removal left empty goes too (an empty
            // `[endpoints.<name>]` would define the endpoint in that layer).
            for depth in (1..path.len()).rev() {
                let parent = &path[..depth];
                if value_at(&out, parent)
                    .and_then(Value::as_table)
                    .is_some_and(Table::is_empty)
                {
                    remove_path(&mut out, parent);
                }
            }
        }
    }
    (out, held)
}

impl Layers {
    /// The table of `level` (the default's is empty).
    #[must_use]
    pub fn of(&self, level: Level) -> Option<&Table> {
        match level {
            Level::Default => None,
            Level::User => Some(&self.user),
            Level::Workspace => Some(&self.workspace),
            Level::CommandLine => Some(&self.cli),
            Level::Project => Some(&self.project),
        }
    }

    /// The table of `level`, to replace (none for the default).
    pub fn of_mut(&mut self, level: Level) -> Option<&mut Table> {
        match level {
            Level::Default => None,
            Level::User => Some(&mut self.user),
            Level::Workspace => Some(&mut self.workspace),
            Level::CommandLine => Some(&mut self.cli),
            Level::Project => Some(&mut self.project),
        }
    }
}

/// The value at the dotted `key` of `table`.
#[must_use]
pub fn lookup<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    let mut parts = key.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

/// Set the dotted `key` of `table` to `value` (`None`: remove it), the
/// tables on the way created as needed.
pub fn put(table: &mut Table, key: &str, value: Option<Value>) {
    let (parents, last) = match key.rsplit_once('.') {
        Some((parents, last)) => (Some(parents), last),
        None => (None, key),
    };
    let mut at = table;
    for part in parents.into_iter().flat_map(|parents| parents.split('.')) {
        let entry = at
            .entry(part.to_string())
            .or_insert_with(|| Value::Table(Table::new()));
        if !entry.is_table() {
            if value.is_none() {
                return;
            }
            *entry = Value::Table(Table::new());
        }
        let Some(next) = entry.as_table_mut() else {
            return;
        };
        at = next;
    }
    match value {
        Some(value) => {
            at.insert(last.to_string(), value);
        }
        None => {
            at.remove(last);
        }
    }
}

/// The dotted keys of every scalar setting: what is not a structured
/// section.
fn scalar_keys() -> impl Iterator<Item = &'static str> {
    SETTINGS.iter().map(|setting| setting.key)
}

/// `table`'s structured sections (rules, statements, grants, endpoints,
/// prices, thinking): everything but the scalar settings, empty tables
/// left out.
#[must_use]
pub fn sections_of(table: &Table) -> Table {
    let mut rest = table.clone();
    for key in scalar_keys() {
        put(&mut rest, key, None);
    }
    prune(&mut rest);
    rest
}

/// The dotted keys of the permission sections: the rules, the statements
/// and the named directories (what a change of the user's or the
/// workspace's file applies at once).
pub const PERMISSION_KEYS: &[&str] = &[
    "allow",
    "deny",
    "auto.allow",
    "auto.trusted_hosts",
    "confinement",
];

/// `table`'s permission sections ([`PERMISSION_KEYS`]).
#[must_use]
pub fn permissions_of(table: &Table) -> Table {
    let mut picked = Table::new();
    for key in PERMISSION_KEYS {
        if let Some(value) = lookup(table, key) {
            put(&mut picked, key, Some(value.clone()));
        }
    }
    picked
}

/// `table`'s structured sections but the permission sections (endpoints,
/// prices, thinking: what applies at the next start).
#[must_use]
pub fn other_sections_of(table: &Table) -> Table {
    let mut rest = sections_of(table);
    for key in PERMISSION_KEYS {
        put(&mut rest, key, None);
    }
    prune(&mut rest);
    rest
}

/// `sections` (a file's structured sections) with `scalars`' scalar
/// settings (as held) in place of the file's.
#[must_use]
pub fn with_scalars(sections: &Table, scalars: &Table) -> Table {
    let mut table = sections_of(sections);
    for key in scalar_keys() {
        if let Some(value) = lookup(scalars, key) {
            put(&mut table, key, Some(value.clone()));
        }
    }
    table
}

/// Remove the empty tables of `table`, deepest first.
fn prune(table: &mut Table) {
    table.retain(|_, value| {
        if let Value::Table(inner) = value {
            prune(inner);
            !inner.is_empty()
        } else {
            true
        }
    });
}

/// `value` as the setting files and commands show it (`true`, `65%`,
/// `auto`, `"update PLAN.md"` for text with spaces).
#[must_use]
pub fn show(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

impl Setting {
    /// The setting `key` names.
    #[must_use]
    pub fn find(key: &str) -> Option<&'static Self> {
        SETTINGS.iter().find(|setting| setting.key == key)
    }

    /// The value `level`'s table holds, read as the layering reads a file
    /// (a clamped number brought to its least; of a project's mode only
    /// `"default"`).
    #[must_use]
    pub fn at(&self, layers: &Layers, level: Level) -> Option<Value> {
        let table = layers.of(level)?;
        let value = lookup(table, self.key)?.clone();
        if self.project == ProjectRule::OnlyManual
            && level == Level::Project
            && value.as_str() != Some("default")
        {
            // A project's mode is read only as manual.
            return None;
        }
        Some(match (self.kind, value) {
            (
                Kind::Int {
                    min, clamp: true, ..
                },
                Value::Integer(n),
            ) if u64::try_from(n).map_or(true, |n| n < min) => {
                Value::Integer(i64::try_from(min).unwrap_or(i64::MAX))
            }
            (_, value) => value,
        })
    }

    /// The value in force over `layers`, and its layer.
    #[must_use]
    pub fn resolve(&self, layers: &Layers) -> Resolved {
        self.resolve_without(layers, None)
    }

    /// The value in force over `layers` with `skip`'s value left out
    /// (what removing it would leave).
    #[must_use]
    pub fn resolve_without(&self, layers: &Layers, skip: Option<Level>) -> Resolved {
        let read = |level: Level| {
            if Some(level) == skip {
                None
            } else {
                self.at(layers, level)
            }
        };
        let mut resolved = Resolved {
            value: self.default.value(),
            source: Level::Default,
        };
        for level in [Level::User, Level::Workspace, Level::CommandLine] {
            if let Some(value) = read(level) {
                let value = match (self.kind, resolved.value.take(), value) {
                    // A list of paths or names adds to the lower layers'.
                    (
                        Kind::Paths(_) | Kind::Names,
                        Some(Value::Array(mut lower)),
                        Value::Array(more),
                    ) => {
                        lower.extend(more);
                        Value::Array(lower)
                    }
                    (_, _, value) => value,
                };
                resolved = Resolved {
                    value: Some(value),
                    source: level,
                };
            }
        }
        let Some(project) = read(Level::Project) else {
            return resolved;
        };
        let cli_set = read(Level::CommandLine).is_some();
        let applies = match self.project {
            ProjectRule::Takes => !cli_set,
            ProjectRule::Never => false,
            ProjectRule::OnlyLower => match (&resolved.value, &project) {
                (Some(Value::Integer(now)), Value::Integer(lower)) => lower <= now,
                (None, _) => true,
                _ => false,
            },
            ProjectRule::OnlyFalse => project == Value::Boolean(false),
            ProjectRule::OnlyManual => {
                !cli_set
                    && project.as_str() == Some("default")
                    && resolved.value.as_ref().and_then(Value::as_str) == Some("auto")
            }
        };
        if applies {
            resolved = Resolved {
                value: Some(project),
                source: Level::Project,
            };
        }
        resolved
    }

    /// A value given on the command line or in a command, checked: the
    /// value as the file holds it, or what is wrong with it.
    ///
    /// # Errors
    ///
    /// Why the value is not one this setting takes, naming the key.
    pub fn check(&self, value: &Value) -> Result<Value, String> {
        let bad = || format!("{} takes {}", self.key, self.kind.describe());
        match (self.kind, value) {
            (Kind::Bool, Value::Boolean(_)) => Ok(value.clone()),
            (Kind::Int { min, max, .. }, Value::Integer(n)) => match u64::try_from(*n) {
                Ok(n) if (min..=max).contains(&n) => Ok(value.clone()),
                _ => Err(bad()),
            },
            (Kind::Choice(words), Value::String(word)) if words.contains(&word.as_str()) => {
                Ok(value.clone())
            }
            (Kind::Threshold, Value::Integer(n)) if *n > 0 => Ok(value.clone()),
            (Kind::Threshold, Value::String(text)) => match PrepareAt::parse(text) {
                Ok(at) => Ok(threshold_value(at)),
                Err(why) => Err(format!("{}: {why}", self.key)),
            },
            (Kind::Text { max }, Value::String(text)) if text.chars().count() <= max => {
                Ok(value.clone())
            }
            (Kind::Model, Value::String(model))
                if !model.trim().is_empty() && !model.contains(char::is_whitespace) =>
            {
                Ok(value.clone())
            }
            (Kind::Patterns, value) => {
                super::helper_models::check_patterns(self.key, value).map(|_| value.clone())
            }
            (Kind::Paths(of), Value::Array(items)) => {
                for item in items {
                    let Value::String(text) = item else {
                        return Err(format!(
                            "{}: the entry {item} is not a path (a string)",
                            self.key
                        ));
                    };
                    match of {
                        PathsOf::Files => super::file::InstructionPath::parse(text).map(drop)?,
                        PathsOf::Directories => {
                            super::file::SkillDirectoryPath::parse(text).map(drop)?;
                        }
                        PathsOf::McpFiles => super::file::McpFilePath::parse(text).map(drop)?,
                    }
                }
                Ok(value.clone())
            }
            (Kind::LoopbackRedirect, Value::String(text)) => {
                crate::client::mcp_login::LoopbackRedirect::parse(text)
                    .map(|_| value.clone())
                    .map_err(|why| format!("{}: {why}", self.key))
            }
            (Kind::Names, Value::Array(items)) => {
                for item in items {
                    match item {
                        Value::String(name)
                            if !name.is_empty()
                                && !name.contains(char::is_whitespace)
                                && name.chars().count() <= NAME_MAX => {}
                        _ => {
                            return Err(format!(
                                "{}: the entry {item} is not a name (a string without whitespace, at most {NAME_MAX} characters)",
                                self.key
                            ));
                        }
                    }
                }
                Ok(value.clone())
            }
            (Kind::Limit(of), value) => {
                of.check(value).map_err(|why| format!("{} {why}", self.key))
            }
            _ => Err(bad()),
        }
    }

    /// `text` as typed in a command (`/set`): read as this setting's kind
    /// and checked.
    ///
    /// # Errors
    ///
    /// As [`Self::check`].
    pub fn parse(&self, text: &str) -> Result<Value, String> {
        let text = text.trim();
        let value = match self.kind {
            Kind::Bool => match text.to_ascii_lowercase().as_str() {
                "true" | "on" | "yes" => Value::Boolean(true),
                "false" | "off" | "no" => Value::Boolean(false),
                _ => return Err(format!("{} takes {}", self.key, self.kind.describe())),
            },
            Kind::Int { .. } => match text.replace('_', "").parse::<i64>() {
                Ok(n) => Value::Integer(n),
                Err(_) => return Err(format!("{} takes {}", self.key, self.kind.describe())),
            },
            Kind::Threshold => {
                return PrepareAt::parse(text)
                    .map(threshold_value)
                    .map_err(|why| format!("{}: {why}", self.key));
            }
            Kind::Text { .. } => Value::String(unquote(text).to_string()),
            Kind::Choice(_) | Kind::Model | Kind::LoopbackRedirect => {
                Value::String(unquote(text).to_string())
            }
            Kind::Patterns | Kind::Paths(_) | Kind::Names => super::helper_models::list_value(text),
            Kind::Limit(of) => of.typed(text),
        };
        self.check(&value)
    }
}

/// `"text"` without its quotes (a typed value may be quoted).
fn unquote(text: &str) -> &str {
    text.strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(text)
}

/// A threshold as the file holds it: tokens as a number, a share as
/// `"N%"`.
fn threshold_value(at: PrepareAt) -> Value {
    match at {
        PrepareAt::Tokens(tokens) => Value::Integer(i64::try_from(tokens).unwrap_or(i64::MAX)),
        PrepareAt::Percent(_) => Value::String(at.to_string()),
    }
}

const MODES: &[&str] = &["default", "accept-edits", "plan", "auto"];
const COMPACT_MODES: &[&str] = &["native", "warn", "auto"];
/// The most characters `/set` takes for an instruction or a name.
const TEXT_MAX: usize = 2_000;

/// The permission mode at start (`rkat/set_mode` writes it).
pub const MODE: Setting = Setting {
    key: "auto.mode",
    kind: Kind::Choice(MODES),
    default: Fallback::Text("auto"),
    project: ProjectRule::OnlyManual,
    applies: Applies::Live,
    about: "The permission mode at start (`default` is manual: every call that needs review asks you).",
    flags: &[Flag {
        flag: "--no-auto",
        value: FlagValue::Fixed("\"default\""),
        given: |args| args.no_auto.then(String::new),
    }],
    command: Some("`/mode`, Shift+Tab"),
    hook: Hook::Mode,
};

/// The instruction the agents are asked to prepare with
/// ([`super::settings::PrepareSetting`] reads it).
pub const PREPARE: Setting = Setting {
    key: "auto.compact_prepare",
    kind: Kind::Text { max: TEXT_MAX },
    default: Fallback::Unset("none"),
    project: ProjectRule::Takes,
    applies: Applies::Live,
    about: "What every agent is asked to do before an automatic compaction (empty: none here).",
    flags: &[],
    command: Some("`/compact prepare <text>|off|default`"),
    hook: Hook::Prepare,
};

/// Where the agents are asked to prepare
/// ([`super::settings::PrepareSetting`] reads it).
pub const PREPARE_AT: Setting = Setting {
    key: "auto.compact_prepare_at",
    kind: Kind::Threshold,
    default: Fallback::Threshold(DEFAULT_PREPARE_AT),
    project: ProjectRule::Takes,
    applies: Applies::Live,
    about: "Where the agents are asked to prepare: tokens, or a share of the window.",
    flags: &[],
    command: Some("`/compact prepare at <threshold>|default`"),
    hook: Hook::Prepare,
};

/// The model calls one run of an agent or a helper may make before its
/// checkpoint ([`crate::daemon::checkpoint`]): the turn limit rkat-tui
/// gives the engine (`[agent] max_turns` of the realm config,
/// [`crate::bootstrap::RealmConfigStore::set_turn_limit`]).
pub const CHECKPOINT_STEPS: Setting = Setting {
    key: "agent.checkpoint_steps",
    kind: Kind::Int {
        min: MIN_CHECKPOINT_STEPS,
        max: 100_000,
        clamp: true,
    },
    default: Fallback::Int(DEFAULT_CHECKPOINT_STEPS),
    project: ProjectRule::Never,
    applies: Applies::NextConversation,
    about: "The model calls one run of an agent or a helper makes before a checkpoint: it is asked for a short status, the classifier's model judges whether going on is sensible, and it continues or stops (the conversations and helpers started from then on).",
    flags: &[],
    command: None,
    hook: Hook::CheckpointSteps,
};

/// How many checkpoints in a row may continue without the user
/// ([`crate::daemon::checkpoint`]).
pub const CHECKPOINT_CONTINUES: Setting = Setting {
    key: "agent.checkpoint_continues",
    kind: Kind::Int {
        min: 0,
        max: 1_000,
        clamp: false,
    },
    default: Fallback::Int(DEFAULT_CHECKPOINT_CONTINUES),
    project: ProjectRule::Never,
    applies: Applies::Live,
    about: "How many checkpoints in a row may continue automatically before the run stops and waits for you (0: every checkpoint stops); a message of yours starts the count again.",
    flags: &[],
    command: None,
    hook: Hook::None,
};

/// Whether the agents and helpers may search the web through the model
/// provider: `false` builds every conversation and helper with the
/// engine's web search category off ([`crate::mobs::customizer`]), which
/// leaves out both the provider-native search tool and the engine's
/// fallback `web_search` tool. A project file may only turn it off.
pub const WEB_SEARCH: Setting = Setting {
    key: "agent.web_search",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::OnlyFalse,
    applies: Applies::NextConversation,
    about: "Web search through the model provider: `false` builds every conversation and helper started from then on with the engine's web search off (no provider-native search tool, no fallback `web_search` tool; a conversation built so keeps it off when resumed); `true` leaves it to the engine, which sends none under rkat-tui's approval gate today.",
    flags: &[],
    command: None,
    hook: Hook::WebSearch,
};

/// [`WEB_SEARCH`] in force over `layers`.
#[must_use]
pub fn web_search_in_force(layers: &Layers) -> bool {
    WEB_SEARCH
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Whether the agents and helpers are offered `web_fetch`
/// ([`crate::tools::WEB_FETCH`]): `false` builds every conversation and
/// helper without it; `true` offers it where the shell's sandbox has the
/// network. Web search is [`WEB_SEARCH`]'s, and neither touches the other.
/// A project file may only turn it off.
pub const WEB_FETCH: Setting = Setting {
    key: "agent.web_fetch",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::OnlyFalse,
    applies: Applies::NextConversation,
    about: "The `web_fetch` tool (one reviewed HTTP GET of a web page or text document, run by the daemon): `false` builds every conversation and helper started from then on, and a resumed one at its next build, without it; `true` offers it, except where `--confinement strict` denies the shell the network. No effect on web search (`agent.web_search`).",
    flags: &[],
    command: None,
    hook: Hook::WebFetch,
};

/// [`WEB_FETCH`] in force over `layers`.
#[must_use]
pub fn web_fetch_in_force(layers: &Layers) -> bool {
    WEB_FETCH
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Whether the agents are offered `show_file` ([`crate::tools::SHOW_FILE`]):
/// `false` builds every agent's conversation without it. Helpers never
/// have it. A project file may only turn it off.
pub const SHOW_FILE: Setting = Setting {
    key: "agent.show_file",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::OnlyFalse,
    applies: Applies::Live,
    about: "The agents' `show_file` tool (an agent opens a file in your side pane, which it never opens itself; with the pane off you are told the path): `false` refuses every call at once, also a running agent's, and builds the conversations started from then on, and a resumed one at its next build, without it. Helpers never have it.",
    flags: &[],
    command: None,
    hook: Hook::ShowFile,
};

/// [`SHOW_FILE`] in force over `layers`.
#[must_use]
pub fn show_file_in_force(layers: &Layers) -> bool {
    SHOW_FILE
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// `sandbox.ssh_keys`: the confined shell reads the user's `~/.ssh`
/// ([`crate::bootstrap::confinement::HomePaths`]). User layers only: a
/// cloned repository must not decide what of the home its commands see.
pub const SANDBOX_SSH_KEYS: Setting = Setting {
    key: "sandbox.ssh_keys",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "Let the agents' confined shell read your `~/.ssh` (read-only: keys, `config`, `known_hosts`), so `git push` and `ssh` there connect as you with key files (no ssh agent: a key with a passphrase or held only by an agent fails). This exposes your private key files to the agents' commands; the classifier still reviews every read of them and every connection. `false` leaves `~/.ssh` out. No effect with `--no-confinement`.",
    flags: &[],
    command: None,
    hook: Hook::None,
};

/// `sandbox.git_config`: the confined shell reads the user's git
/// configuration ([`crate::bootstrap::confinement::HomePaths`]). User
/// layers only.
pub const SANDBOX_GIT_CONFIG: Setting = Setting {
    key: "sandbox.git_config",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "Let the agents' confined shell read your git configuration (read-only: `~/.gitconfig` and `$XDG_CONFIG_HOME/git/`, else `~/.config/git/`), so their commits carry your name and email and git there has your aliases and settings; commit and tag signing is turned off in the sandbox (no signing agent is reachable there). `false` leaves them out. No effect with `--no-confinement`.",
    flags: &[],
    command: None,
    hook: Hook::None,
};

/// [`SANDBOX_SSH_KEYS`] in force over `layers`.
#[must_use]
pub fn sandbox_ssh_keys_in_force(layers: &Layers) -> bool {
    bool_in_force(&SANDBOX_SSH_KEYS, layers)
}

/// [`SANDBOX_GIT_CONFIG`] in force over `layers`.
#[must_use]
pub fn sandbox_git_config_in_force(layers: &Layers) -> bool {
    bool_in_force(&SANDBOX_GIT_CONFIG, layers)
}

/// [`CHECKPOINT_STEPS`]'s default: the engine's own turn limit.
pub const DEFAULT_CHECKPOINT_STEPS: u64 = 100;
/// The fewest model calls a run may make before its checkpoint.
pub const MIN_CHECKPOINT_STEPS: u64 = 10;
/// [`CHECKPOINT_CONTINUES`]'s default.
pub const DEFAULT_CHECKPOINT_CONTINUES: u64 = 5;

/// How many live helpers each agent and each helper may hold from
/// `assign` at once ([`crate::daemon::assign`]).
pub const MAX_LIVE: Setting = Setting {
    key: "helpers.max_live",
    kind: Kind::Int {
        min: 1,
        max: MAX_HELPERS_LIVE,
        clamp: true,
    },
    default: Fallback::Int(DEFAULT_HELPERS_LIVE),
    project: ProjectRule::OnlyLower,
    applies: Applies::Live,
    about: "How many helpers each agent, and each helper, may hold at once from `assign` (running, kept and idle, or starting; at most 64): a call past it is refused, and a lowered limit retires nobody. Members of mobs made with `mob_create` do not count.",
    flags: &[],
    command: None,
    hook: Hook::HelperLimit,
};

/// [`MAX_LIVE`]'s default.
pub const DEFAULT_HELPERS_LIVE: u64 = 16;
/// The most [`MAX_LIVE`] takes.
pub const MAX_HELPERS_LIVE: u64 = 64;

/// [`MAX_LIVE`] in force over `layers`, within its bounds (a file's value
/// above the most reads as the most).
#[must_use]
pub fn helpers_live_in_force(layers: &Layers) -> usize {
    let limit = int_in_force(&MAX_LIVE, layers).clamp(1, MAX_HELPERS_LIVE);
    usize::try_from(limit).unwrap_or(usize::MAX)
}

/// The files whose text new agent conversations and fresh helpers get in
/// their system prompt ([`crate::bootstrap::instructions`]): the user's,
/// the workspace's and the command line's lists, in that order. User
/// layers only: a cloned repository's file must not put text in the
/// prompt.
pub const INSTRUCTION_FILES: Setting = Setting {
    key: "instructions.files",
    kind: Kind::Paths(PathsOf::Files),
    default: Fallback::Unset("none"),
    project: ProjectRule::Never,
    applies: Applies::NextConversation,
    about: "Files whose text every new conversation and every fresh helper gets in its system prompt, each as an `# Instructions (from <path>)` section after your own AGENTS.md (each capped at 32 KiB, as AGENTS.md is); a file missing or empty is skipped with a warning at start. For a wrapper that tells the agents about the environment it starts rkat-tui in.",
    flags: &[],
    command: None,
    hook: Hook::InstructionFiles,
};

/// [`INSTRUCTION_FILES`] in force over `layers`, expanded (an entry that
/// does not read as a path is left out: the layering refused it before).
#[must_use]
pub fn instruction_files_in_force(layers: &Layers) -> Vec<std::path::PathBuf> {
    paths_in_force::<super::file::InstructionFiles>(&INSTRUCTION_FILES, layers)
}

/// The extra skill directories new agent conversations and helpers list
/// skills from ([`crate::bootstrap::skills`]), after the user's own
/// `<config dir>/skills/` and before the realm config's repositories and
/// the project's `.rkat/skills/`: the user's, the workspace's and the
/// command line's lists, in that order. User layers only: a cloned
/// repository must not point the agents at a skills folder.
pub const SKILL_DIRECTORIES: Setting = Setting {
    key: "skills.directories",
    kind: Kind::Paths(PathsOf::Directories),
    default: Fallback::Unset("none"),
    project: ProjectRule::Never,
    applies: Applies::NextConversation,
    about: "More skill directories, read after your own `<config-dir>/skills/` and before the realm config's repositories and the project's `.rkat/skills/`; on a name two of your directories share, the first one's skill is the one listed, and a project skill never stands in for one of yours. A directory that does not exist is skipped with a warning at start. For a wrapper that keeps its skills outside the config directory.",
    flags: &[],
    command: None,
    hook: Hook::SkillDirectories,
};

/// `skills.claude_project`: read a trusted project's `.claude/skills` as
/// project skills. User layers only: a project may not opt itself in.
pub const CLAUDE_PROJECT: Setting = Setting {
    key: "skills.claude_project",
    kind: Kind::Bool,
    default: Fallback::Bool(false),
    project: ProjectRule::Never,
    applies: Applies::NextConversation,
    about: "Read a project's `.claude/skills` (skills written for Claude Code) as project skills, converted as your Claude skills are, beside its `.rkat/skills`: each of your skill directories, and `.rkat/skills`, win a name it shares. Only while you trust the directory as it is (`/trust` shows its skills; `--trust-project` for one run); a skill changed since is not read until you trust it again.",
    flags: &[],
    command: None,
    hook: Hook::ClaudeProject,
};

/// [`CLAUDE_PROJECT`] in force over `layers`.
#[must_use]
pub fn claude_project_in_force(layers: &Layers) -> bool {
    CLAUDE_PROJECT
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// [`SKILL_DIRECTORIES`] in force over `layers`, expanded (an entry that
/// does not read as a path is left out: the layering refused it before).
#[must_use]
pub fn skill_directories_in_force(layers: &Layers) -> Vec<std::path::PathBuf> {
    paths_in_force::<super::file::SkillDirectories>(&SKILL_DIRECTORIES, layers)
}

/// The list of paths `setting` (a [`Kind::Paths`] of `L`) holds in force
/// over `layers`, expanded.
fn paths_in_force<L: super::file::PathList>(
    setting: &Setting,
    layers: &Layers,
) -> Vec<std::path::PathBuf> {
    let Some(Value::Array(items)) = setting.resolve(layers).value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|text| super::file::ListedPath::<L>::parse(text).ok())
        .map(|entry| entry.path().to_path_buf())
        .collect()
}

/// A whole-number setting's value in force over `layers` (its default
/// when a layer holds something else, which the layering refuses before).
#[must_use]
pub fn int_in_force(setting: &Setting, layers: &Layers) -> u64 {
    let default = match setting.default {
        Fallback::Int(value) => value,
        _ => 0,
    };
    setting
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_integer)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(default)
}

/// Every scalar setting, in the order the manual and `/settings` list
/// them.
pub static SETTINGS: &[Setting] = &[
    MODE,
    Setting {
        key: "auto.classifier_model",
        kind: Kind::Model,
        default: Fallback::Unset("the agent's start-up model"),
        project: ProjectRule::Never,
        applies: Applies::Live,
        about: "The model that reviews the agent's actions in auto mode (a cheaper one than the agent's is usually enough).",
        flags: &[Flag {
            flag: "--classifier-model",
            value: FlagValue::Argument,
            given: |args| args.classifier_model.clone(),
        }],
        command: Some("`/auto model`"),
        hook: Hook::ClassifierModel,
    },
    Setting {
        key: "auto.trust_project_builds",
        kind: Kind::Bool,
        default: Fallback::Unset(
            "unset: trusted while a sandbox contains the shell; uncontained, a build after a dependency change asks",
        ),
        project: ProjectRule::OnlyFalse,
        applies: Applies::Live,
        about: "Whether `cargo build|test|nextest|check|clippy` are tier 1.",
        flags: &[
            Flag {
                flag: "--trust-project-builds",
                value: FlagValue::Fixed("true"),
                given: |args| args.trust_project_builds.then(String::new),
            },
            Flag {
                flag: "--no-trust-project-builds",
                value: FlagValue::Fixed("false"),
                given: |args| args.no_trust_project_builds.then(String::new),
            },
        ],
        command: None,
        hook: Hook::TrustBuilds,
    },
    Setting {
        key: "auto.classifier_tools",
        kind: Kind::Bool,
        default: Fallback::Bool(true),
        project: ProjectRule::OnlyFalse,
        applies: Applies::NextStart,
        about: "Whether the classifier's second stage may read project files.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "auto.classifier_probe",
        kind: Kind::Bool,
        default: Fallback::Bool(true),
        project: ProjectRule::Takes,
        applies: Applies::NextStart,
        about: "Whether the daemon checks the classifier model at start with two fixed cases.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "auto.compact",
        kind: Kind::Choice(COMPACT_MODES),
        default: Fallback::Text("native"),
        project: ProjectRule::Takes,
        applies: Applies::NextStart,
        about: "When the context fills up: the engine's own threshold, only warn, or compact at `compact_auto_percent`.",
        flags: &[
            Flag {
                flag: "--auto-compact",
                value: FlagValue::Fixed("\"auto\""),
                given: |args| args.auto_compact.then(String::new),
            },
            Flag {
                flag: "--no-auto-compact",
                value: FlagValue::Fixed("\"warn\""),
                given: |args| args.no_auto_compact.then(String::new),
            },
        ],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "auto.compact_warn_percent",
        kind: Kind::Int {
            min: 1,
            max: 100,
            clamp: false,
        },
        default: Fallback::Int(DEFAULT_WARN_PERCENT as u64),
        project: ProjectRule::Takes,
        applies: Applies::NextStart,
        about: "Context usage (percent of the window) at which to warn once.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "auto.compact_auto_percent",
        kind: Kind::Int {
            min: 1,
            max: 100,
            clamp: false,
        },
        default: Fallback::Int(DEFAULT_AUTO_PERCENT as u64),
        project: ProjectRule::Takes,
        applies: Applies::NextStart,
        about: "Context usage (percent of the window) at which to compact (`compact = \"auto\"`) or warn every turn.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    PREPARE,
    PREPARE_AT,
    Setting {
        key: "helpers.max_depth",
        kind: Kind::Int {
            min: 0,
            max: 255,
            clamp: false,
        },
        default: Fallback::Int(super::DEFAULT_HELPER_MAX_DEPTH as u64),
        project: ProjectRule::OnlyLower,
        applies: Applies::NextStart,
        about: "How many levels of helpers a session may have (0: none).",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    MAX_LIVE,
    Setting {
        key: super::helper_models::MODEL_KEY,
        kind: Kind::Model,
        default: Fallback::Unset("the owner's model"),
        project: ProjectRule::Never,
        applies: Applies::Live,
        about: "The model a fresh helper started with `assign` or `mob_spawn_member` runs on when the call names none (through its owner's endpoint); a fork stays on its parent's.",
        flags: &[],
        command: None,
        hook: Hook::HelperModels,
    },
    Setting {
        key: super::helper_models::ALLOW_KEY,
        kind: Kind::Patterns,
        default: Fallback::Unset("unset: any model"),
        project: ProjectRule::Never,
        applies: Applies::Live,
        about: "The only models a fresh helper started with `assign` or `mob_spawn_member` may run on (any, when unset); `deny_models` then takes some away.",
        flags: &[],
        command: None,
        hook: Hook::HelperModels,
    },
    Setting {
        key: super::helper_models::DENY_KEY,
        kind: Kind::Patterns,
        default: Fallback::Unset("unset: none"),
        project: ProjectRule::Never,
        applies: Applies::Live,
        about: "Models a fresh helper started with `assign` or `mob_spawn_member` may not run on, also when `allow_models` lists them.",
        flags: &[],
        command: None,
        hook: Hook::HelperModels,
    },
    CHECKPOINT_STEPS,
    CHECKPOINT_CONTINUES,
    WEB_SEARCH,
    WEB_FETCH,
    SHOW_FILE,
    INSTRUCTION_FILES,
    SKILL_DIRECTORIES,
    SKILLS_SHARED,
    CLAUDE_PROJECT,
    Setting {
        key: "shell.user_timeout_secs",
        kind: Kind::Int {
            min: 1,
            max: u64::MAX,
            clamp: true,
        },
        default: Fallback::Int(crate::user_shell::DEFAULT_USER_TIMEOUT_SECS),
        project: ProjectRule::OnlyLower,
        applies: Applies::NextStart,
        about: "How long a `!` command may run, in seconds.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "search.budget_secs",
        kind: Kind::Int {
            min: 1,
            max: u64::MAX,
            clamp: true,
        },
        default: Fallback::Int(crate::tools::DEFAULT_SEARCH_BUDGET_SECS),
        project: ProjectRule::OnlyLower,
        applies: Applies::NextStart,
        about: "How long one `glob` or `grep` may run before it answers with what it found, in seconds.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "search.max_entries",
        kind: Kind::Int {
            min: 1,
            max: u64::MAX,
            clamp: true,
        },
        default: Fallback::Int(crate::tools::DEFAULT_SEARCH_MAX_ENTRIES),
        project: ProjectRule::OnlyLower,
        applies: Applies::NextStart,
        about: "How many files and directories one `glob` or `grep` may examine.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "ui.helpers",
        kind: Kind::Choice(&["folded", "expanded"]),
        default: Fallback::Text("folded"),
        project: ProjectRule::Takes,
        applies: Applies::Live,
        about: "How helper headers start in the transcript.",
        flags: &[],
        command: None,
        hook: Hook::Ui,
    },
    Setting {
        key: "ui.bell",
        kind: Kind::Bool,
        default: Fallback::Bool(true),
        project: ProjectRule::Takes,
        applies: Applies::Live,
        about: "Ring the bell when a turn ends or a prompt opens while the terminal is not focused.",
        flags: &[],
        command: None,
        hook: Hook::Ui,
    },
    Setting {
        key: "ui.mouse",
        kind: Kind::Bool,
        default: Fallback::Bool(true),
        project: ProjectRule::Takes,
        applies: Applies::NextStart,
        about: "Capture the mouse (wheel scrolling, click to expand, drag to copy); `false` leaves selection to the terminal.",
        flags: &[Flag {
            flag: "--no-mouse",
            value: FlagValue::Fixed("false"),
            given: |args| args.no_mouse.then(String::new),
        }],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "ui.checklist",
        kind: Kind::Choice(&["hidden", "shown"]),
        default: Fallback::Text("hidden"),
        project: ProjectRule::Takes,
        applies: Applies::Live,
        about: "Whether the task checklist shows under the input.",
        flags: &[],
        command: Some("Ctrl+T"),
        hook: Hook::Ui,
    },
    Setting {
        key: "ui.theme",
        kind: Kind::Choice(&["terminal", "muted", "light", "colorblind", "mono"]),
        default: Fallback::Unset(
            "`muted` (`mono` under `NO_COLOR`, `terminal` on a terminal without 256 colours)",
        ),
        project: ProjectRule::Takes,
        applies: Applies::Live,
        about: "The colour theme: `terminal` (the terminal's own colours), `muted` (softer), `light` (light terminals), `colorblind` (blue/orange for green/red), `mono` (no colour).",
        flags: &[],
        command: Some("`/theme`"),
        hook: Hook::Ui,
    },
    Setting {
        key: "ui.sidebar",
        kind: Kind::Bool,
        default: Fallback::Bool(false),
        project: ProjectRule::Takes,
        applies: Applies::Live,
        about: "Whether the side pane (tasks, helpers, a helper's full view) shows right of the conversation; hidden on a terminal under 100 columns.",
        flags: &[],
        command: Some("`/sidebar`, Alt+S"),
        hook: Hook::Ui,
    },
    Setting {
        key: "ui.images",
        kind: Kind::Choice(&["auto", "halfblocks", "off"]),
        default: Fallback::Text("auto"),
        project: ProjectRule::Never,
        applies: Applies::Live,
        about: "How the side pane draws images: `auto` asks the terminal which graphics it draws when rkat-tui starts with the side pane on (Kitty graphics where it can, else half-block characters); `halfblocks` never asks; `off` draws none (an image's tab says its kind and size). The terminal is asked only at start: turned on later, the pane draws half-blocks until a restart.",
        flags: &[],
        command: None,
        hook: Hook::Ui,
    },
    Setting {
        key: "pricing.fetch",
        kind: Kind::Bool,
        default: Fallback::Bool(true),
        project: ProjectRule::OnlyFalse,
        applies: Applies::NextStart,
        about: "Whether the community price list is fetched for the cost readout.",
        flags: &[Flag {
            flag: "--no-pricing-fetch",
            value: FlagValue::Fixed("false"),
            given: |args| args.no_pricing_fetch.then(String::new),
        }],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "daemon.principal",
        kind: Kind::Text { max: 200 },
        default: Fallback::Unset("the login name ($USER, else $LOGNAME, else owner)"),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "The person every attached client decides approval requests as.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    SANDBOX_SSH_KEYS,
    SANDBOX_GIT_CONFIG,
    MCP_OAUTH_REDIRECT,
    MCP_FILES,
    MCP_SHARED,
    MCP_PROJECT_FILES,
    MCP_OAUTH_SERVERS,
    Setting {
        key: "limits.oom_score_adj",
        kind: Kind::Limit(LimitOf::OomScore),
        default: Fallback::Int(500),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "The daemon's out-of-memory score (`/proc/self/oom_score_adj`), set at its start and inherited by everything it starts, the agents' commands among them: under memory pressure the kernel kills those before your other programs. Only ever raised (a higher score already there stays); `off` or 0 leaves it alone. Linux only.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "limits.memory",
        kind: Kind::Limit(LimitOf::Memory),
        default: Fallback::Text("50%"),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "The memory the daemon and everything it starts may use together: the scope's `MemoryMax` (`MemoryHigh` at 90% of it, no swap). Past it the kernel kills the largest process in the scope, which may be the daemon itself (its state is stored; the next client starts it again).",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "limits.cpu_weight",
        kind: Kind::Limit(LimitOf::CpuWeight),
        default: Fallback::Int(20),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "The scope's `CPUWeight`: its share of the CPUs while your other programs want them too (normal is 100). A share, not a cap: on an idle machine the agents' commands use every CPU.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "limits.cpu_quota",
        kind: Kind::Limit(LimitOf::CpuQuota),
        default: Fallback::Text("off"),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "The scope's `CPUQuota`: a cap on the CPU time of the daemon and its commands, in percent of one CPU (`\"400%\"` is four CPUs' worth), also on an idle machine.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "limits.tasks",
        kind: Kind::Limit(LimitOf::Tasks),
        default: Fallback::Int(4096),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "The scope's `TasksMax`: the most processes and threads the daemon and its commands may have together.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
    Setting {
        key: "limits.scope",
        kind: Kind::Limit(LimitOf::Switch),
        default: Fallback::Bool(true),
        project: ProjectRule::Never,
        applies: Applies::NextStart,
        about: "Start the daemon in a transient systemd user scope (`systemd-run --user --scope`) that holds `limits.memory`, `cpu_weight`, `cpu_quota` and `tasks`, where a systemd user manager is reachable; `off` never uses `systemd-run`. Where none is (many containers) the daemon starts without them, with a warning. Linux only.",
        flags: &[],
        command: None,
        hook: Hook::None,
    },
];

/// `mcp.shared`: read the shared config directory's `mcp/*.json`
/// ([`crate::bootstrap::dirs::GlobalDirs::shared_mcp_dir`]) by default.
/// User layers only.
pub const MCP_SHARED: Setting = Setting {
    key: "mcp.shared",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "Read every `*.json` file in the config directory other tools share, `$XDG_CONFIG_HOME/mcp/` (else `~/.config/mcp/`), in file-name order, each as an entry of `mcp.files` is read, after `mcp.files`; a missing directory is not mentioned. `false` turns this default off.",
    flags: &[],
    command: None,
    hook: Hook::None,
};

/// `skills.shared`: read the shared config directory's `agents/skills/`
/// ([`crate::bootstrap::dirs::GlobalDirs::shared_skills_dir`]) by
/// default. User layers only.
pub const SKILLS_SHARED: Setting = Setting {
    key: "skills.shared",
    kind: Kind::Bool,
    default: Fallback::Bool(true),
    project: ProjectRule::Never,
    applies: Applies::NextConversation,
    about: "Read the skills of the directory other tools share, `$XDG_CONFIG_HOME/agents/skills/` (else `~/.config/agents/skills/`), as one more of your skill directories, after `skills.directories`; a missing directory is not mentioned. `false` turns this default off.",
    flags: &[],
    command: None,
    hook: Hook::SkillDirectories,
};

/// [`MCP_SHARED`] in force over `layers`.
#[must_use]
pub fn mcp_shared_in_force(layers: &Layers) -> bool {
    bool_in_force(&MCP_SHARED, layers)
}

/// [`SKILLS_SHARED`] in force over `layers`.
#[must_use]
pub fn skills_shared_in_force(layers: &Layers) -> bool {
    bool_in_force(&SKILLS_SHARED, layers)
}

/// A `true`/`false` setting's value in force over `layers` (its default
/// when no layer holds a bool, which the layering refuses before).
fn bool_in_force(setting: &Setting, layers: &Layers) -> bool {
    let default = matches!(setting.default, Fallback::Bool(true));
    setting
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

/// Other tools' MCP files of the user's own ([`crate::bootstrap::mcp_import`]),
/// read at the daemon's start after the `mcp.toml` files, the realm config
/// and `--mcp-server`. User layers only: a cloned repository must not
/// name a file whose commands run as the user's.
pub const MCP_FILES: Setting = Setting {
    key: "mcp.files",
    kind: Kind::Paths(PathsOf::McpFiles),
    default: Fallback::Unset("none"),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "Other tools' MCP files whose servers the agents get (`[\"~/.claude.json\"]`, `[\"/opt/wrapper/mcp.json\"]`): JSON with a top-level `mcpServers` (Claude Code, Cursor) or `servers` (VS Code) object, plus a `projects` entry for this workspace's path (as `~/.claude.json` keeps them). Your own files, no trust question; a file inside the workspace is skipped (`mcp.project_files` reads the project's). On a shared name the `mcp.toml` files, the realm config and `--mcp-server` win, then the files in list order.",
    flags: &[],
    command: None,
    hook: Hook::None,
};

/// `mcp.project_files`: read the project's `.mcp.json`, `.cursor/mcp.json`
/// and `.vscode/mcp.json` while trusted. User layers only: a project may
/// not opt itself in.
pub const MCP_PROJECT_FILES: Setting = Setting {
    key: "mcp.project_files",
    kind: Kind::Bool,
    default: Fallback::Bool(false),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "Read the project's `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json` (in that order, after `mcp.files`) for MCP servers, only while you trust each as it is (`/trust` shows what they would run; `--trust-project` for one run); a file changed since does not start until you trust it again.",
    flags: &[],
    command: None,
    hook: Hook::McpProjectFiles,
};

/// `mcp.oauth_servers`: the imported HTTP/SSE servers to treat as marked
/// for OAuth (`oauth_account_selection = "unverified"`), which the other
/// tools' formats have no place for. User layers and the command line
/// only: a cloned repository must not opt a server into a login. `/mcp
/// login` on an imported unmarked server adds its name.
pub const MCP_OAUTH_SERVERS: Setting = Setting {
    key: "mcp.oauth_servers",
    kind: Kind::Names,
    default: Fallback::Unset("none"),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "The servers of `mcp.files`, `mcp.shared` and `mcp.project_files` (HTTP or SSE) to log into with `/mcp login`, as an `mcp.toml` entry marked `oauth_account_selection = \"unverified\"` is (`[\"docs\"]`); `/mcp login` on such a server adds it for you (your tui.toml for a file of yours, the workspace's for a project's). A server not listed connects without a login.",
    flags: &[],
    command: Some("`/mcp login <server>`"),
    hook: Hook::None,
};

/// [`MCP_OAUTH_SERVERS`] in force over `layers`, the layers' lists added
/// up in order.
#[must_use]
pub fn mcp_oauth_servers_in_force(layers: &Layers) -> Vec<String> {
    let Some(Value::Array(items)) = MCP_OAUTH_SERVERS.resolve(layers).value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// [`MCP_FILES`] in force over `layers`, expanded.
#[must_use]
pub fn mcp_files_in_force(layers: &Layers) -> Vec<std::path::PathBuf> {
    paths_in_force::<super::file::McpFiles>(&MCP_FILES, layers)
}

/// [`MCP_PROJECT_FILES`] in force over `layers`.
#[must_use]
pub fn mcp_project_files_in_force(layers: &Layers) -> bool {
    MCP_PROJECT_FILES
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The redirect an MCP server's OAuth login sends the browser back to
/// (`/mcp login`): the whole loopback URI, host spelling, port and path, so
/// a wrapper can predefine one an authorization server already has
/// registered. The client binds its one-shot listener there. User layers
/// and the command line only: a cloned repository must not point a login
/// somewhere of its choosing.
pub const MCP_OAUTH_REDIRECT: Setting = Setting {
    key: "mcp.oauth_redirect_uri",
    kind: Kind::LoopbackRedirect,
    default: Fallback::Unset("`http://127.0.0.1:<a free port>/callback`"),
    project: ProjectRule::Never,
    applies: Applies::NextStart,
    about: "The loopback redirect of `/mcp login` (`http://localhost:8976/callback`): host `127.0.0.1`, `localhost` or `[::1]`, an explicit port, a path.",
    flags: &[],
    command: None,
    hook: Hook::None,
};

/// The redirect [`MCP_OAUTH_REDIRECT`] sets over `layers`, if any (a
/// value in force was checked as it was read).
#[must_use]
pub fn mcp_redirect_in_force(layers: &Layers) -> Option<String> {
    MCP_OAUTH_REDIRECT
        .resolve(layers)
        .value
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A structured section of `tui.toml`: not a scalar setting, with its own
/// commands.
#[derive(Debug, Clone, Copy)]
pub struct Section {
    /// How it is written (`[[allow]]` / `[[deny]]`).
    pub key: &'static str,
    /// What it holds.
    pub about: &'static str,
    /// What a project file may do with it.
    pub project: &'static str,
    /// When a change of the file takes effect in a running daemon.
    pub applies: &'static str,
    /// Its flags, when it has some.
    pub flags: &'static str,
    /// The commands that change it.
    pub commands: &'static str,
}

/// When a change of a permission section applies.
const PERMISSIONS_APPLY: &str =
    "at once from your own and the workspace's file (a project file's at the next start)";

/// The structured sections, in the order the manual lists them.
pub static SECTIONS: &[Section] = &[
    Section {
        key: "[[allow]] / [[deny]]",
        about: "Rules: `tool`, then `arg` (a glob) or `literal`.",
        project: "may only add deny rules",
        applies: PERMISSIONS_APPLY,
        flags: "`--allow` / `--deny <tool>[=<glob>]`",
        commands: "/permissions (In force: r adds, e edits, d removes; Blocked: a, A)",
    },
    Section {
        key: "auto.allow",
        about: "Statements: kinds of action you allow, which the classifier reads.",
        project: "may not set it",
        applies: "at once",
        flags: "—",
        commands: "/permissions (In force: n adds, d removes; Blocked: e)",
    },
    Section {
        key: "auto.trusted_hosts",
        about: "Hosts you trust with the project's data (`host` or `*.domain`), which the classifier reads beside the hosts of the project's git remotes; other rules still apply there.",
        project: "may not set it",
        applies: "at once",
        flags: "`--set 'auto.trusted_hosts=[\"<host>\"]'`",
        commands: "/permissions (Hosts: n adds, d removes; Blocked: t, T)",
    },
    Section {
        key: "confinement.extra_read / extra_write",
        about: "Extra directories for the confined shell, which the approval gate is told too.",
        project: "may not set it",
        applies: "the gate and the file tools at once; a confined shell at the next start",
        flags: "`--confinement-read` / `--confinement-write <dir>`",
        commands: "/permissions (Blocked: a, A)",
    },
    Section {
        key: "endpoints.<name>",
        about: "`dialect`, `base_url`, `api_key_env`, `priority`, `api_style` (an inline `api_key` is refused), `models` (the only model ids the endpoint may run, in place of its live list; the layers' lists add up, `[]` is refused; a built-in endpoint's table may set only `models`).",
        project: "may not set it",
        applies: "at the next start",
        flags: "`--endpoint-def <name>=<dialect>=<url>[,key_env=VAR][,api_style=STYLE]`, `--replace 'endpoints.<name>.models=[\"<id>\"]'`",
        commands: "—",
    },
    Section {
        key: "pricing.\"<model id>\"",
        about: "`input`, `output`, `cached_input`, `cache_write` in USD per million tokens.",
        project: "may not set it",
        applies: "at the next start",
        flags: "`--set 'pricing.\"<id>\".input=15'`",
        commands: "—",
    },
    Section {
        key: "thinking.\"<endpoint:id or id>\"",
        about: "Anthropic thinking: `\"adaptive\"`, `{ enabled = <budget tokens> }` or `\"default\"`.",
        project: "may not set it",
        applies: "at the next start",
        flags: "`--set 'thinking.\"proxy:my-alias\"=adaptive'`",
        commands: "—",
    },
];

/// The manual's settings table, generated from [`SETTINGS`] and
/// [`SECTIONS`] (`docs/manual.md` holds it between the
/// `settings-table` markers; a test keeps it in step).
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn manual_table() -> String {
    let mut out = String::from(
        "| Key | Takes | Default | A project file | Takes effect | Flag, command |\n|---|---|---|---|---|---|\n",
    );
    for setting in SETTINGS {
        let flags: Vec<String> = setting
            .flags
            .iter()
            .map(|flag| format!("`{}`", flag.flag))
            .chain(setting.command.map(str::to_string))
            .collect();
        let cells = [
            format!("`{}`: {}", setting.key, setting.about),
            setting.kind.describe(),
            setting.default.describe(),
            setting.project.describe().to_string(),
            setting.applies.describe().to_string(),
            if flags.is_empty() {
                "—".to_string()
            } else {
                flags.join(", ")
            },
        ];
        row(&mut out, &cells);
    }
    for section in SECTIONS {
        row(
            &mut out,
            &[
                format!("`{}`: {}", section.key, section.about),
                "a section".to_string(),
                "none".to_string(),
                section.project.to_string(),
                section.applies.to_string(),
                format!("{}; {}", section.flags, section.commands),
            ],
        );
    }
    out
}

/// One row of [`manual_table`], a `|` inside a cell escaped.
#[cfg(any(test, feature = "test-support"))]
fn row(out: &mut String, cells: &[String]) {
    out.push('|');
    for cell in cells {
        out.push(' ');
        out.push_str(&cell.replace('|', "\\|"));
        out.push_str(" |");
    }
    out.push('\n');
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
