//! The converted mirror of the user's skill directories: a skill written
//! for Claude (Anthropic's Agent Skills format, `<dir>/<name>/SKILL.md`)
//! as the engine's parser (`meerkat_skills::parser::parse_skill_md`)
//! takes it.
//!
//! The engine's parser refuses a frontmatter key it does not know that is
//! not namespaced (`allowed-tools`, `license`, `model`, ...), a `name` other
//! than the directory's, and a missing `name`; rkat-tui can hand the engine
//! only repository configs, not a skill source of its own. So each of the
//! user's directories is read through a copy: [`sync`] writes one
//! `SKILL.md` per skill directly under it into
//! `<realm>/skills-mirror/<source uuid>/<name>/` ([`MIRROR_DIR`]), and the
//! engine's filesystem repository of that directory reads the copy. The
//! source id and the repository's name stay the original directory's, so
//! a skill's key and everything the user sees name the original.
//!
//! One skill ([`convert`]):
//! - a frontmatter the engine accepts as written is kept as written;
//! - otherwise the frontmatter becomes `name` (the directory's) and
//!   `description` (the frontmatter's on one line, `when_to_use`
//!   appended; else the body's first line of text), with `version`,
//!   `metadata`, `requires_capabilities` and each namespaced key kept
//!   when the engine accepts it; every other key, an author's name other
//!   than the directory's, and an optional key the engine refuses are
//!   written ahead of the body as a short section of the author's
//!   settings ([`SETTINGS_HEADING`]), which the agent follows by reasoning;
//! - three keys act ([`Invocation`]): `disable-model-invocation: true`
//!   puts the copy under [`USER_ONLY_DIR`], which no repository reads, so
//!   the engine's inventory never lists it (`skill_read` opens it by name
//!   for a slash call); `user-invocable: false` keeps it from slash calls;
//!   `context: fork` puts the instruction to carry it out in a forked
//!   `assign` helper ahead of everything else ([`FORK_HEADING`]); none of
//!   them is repeated as a setting;
//! - the body follows unchanged, then a closing line naming the skill's own
//!   directory (whether the agent may read it: the confinement plan's
//!   skill grants), and a note on `$ARGUMENTS` placeholders and `` !`cmd` ``
//!   lines when the body has them. A body that would pass `skill_read`'s
//!   limit ([`crate::tools::MAX_SKILL_BYTES`]) gets the closing line ahead
//!   of the body instead, so a cut never loses it.
//!
//! Left out, with the reason ([`LeftOut`]): a directory name that is not a
//! skill name, a `SKILL.md` that cannot be read, has no frontmatter block
//! or whose YAML does not parse, and one with no description at all. A
//! skill nested deeper than one level is not a skill of the directory.
//! Every output is parsed with the engine's own parser before it is
//! written. The directory is followed through links as the engine's own
//! filesystem source follows them (`std::fs::read_dir`, `is_dir`); rkat-tui's
//! factory has no host confinement, so the engine's own link check
//! (`with_untrusted_targets`) never applied to these directories.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use meerkat_core::skills::{SkillExtensionKey, SkillKey, SkillName, SkillScope, SourceUuid};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// The mirror's directory inside the realm.
pub const MIRROR_DIR: &str = "skills-mirror";

/// A skill's file.
const SKILL_FILE: &str = "SKILL.md";

/// The most of a body line a description taken from it keeps.
const BODY_DESCRIPTION_CHARS: usize = 200;

/// The most of one setting's value the settings section shows.
const SETTING_VALUE_CHARS: usize = 300;

/// The most the settings section's entries take.
const SETTINGS_BYTES: usize = 4 * 1024;

/// The settings section's heading.
pub const SETTINGS_HEADING: &str = "## Settings of this skill for another harness";

/// What the settings section says first.
const SETTINGS_INTRO: &str = "The skill's author wrote these settings for another harness. rkat-tui does not enforce them; follow them as far as your own tools allow.";

/// The note on argument placeholders: a slash call (`/name args`) puts the
/// arguments in its message (`crate::ui::skill_call`).
const ARGUMENTS_NOTE: &str = "Where the skill says `$ARGUMENTS`, `$0`, `$1` and the like, the other harness put in the arguments the user gave when calling the skill: when the user called it as a slash command, they are the arguments its message gives (`$ARGUMENTS` all of them, `$1` the first word, and so on); when you chose the skill yourself, take them to be what the user asked for in this conversation.";

/// The fork section's heading (`context: fork`).
pub const FORK_HEADING: &str = "## This skill runs in a forked helper";

/// The directory, inside the mirror, of the copies of skills only the
/// user may start (`disable-model-invocation: true`): no repository reads
/// it, so the engine's inventory never lists them; `skill_read` opens them
/// by name ([`Mirror::mirrored`]).
pub const USER_ONLY_DIR: &str = "user-only";

/// Who may start a skill, as its author said for Claude
/// (`disable-model-invocation`, `user-invocable`), and the hint on its
/// arguments (`argument-hint`) a slash call's completion shows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Invocation {
    /// The agent may choose it (`disable-model-invocation` is not `true`):
    /// it is in the engine's inventory.
    pub model: bool,
    /// The user may call it as `/name` (`user-invocable` is not `false`).
    pub user: bool,
    /// `argument-hint`, on one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
}

impl Default for Invocation {
    fn default() -> Self {
        Self {
            model: true,
            user: true,
            argument_hint: None,
        }
    }
}

/// One skill as the mirror wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The copy's `SKILL.md`.
    pub text: String,
    pub invocation: Invocation,
}

/// A mirrored skill that won its name (the first of the user's
/// directories holding it, or the project's `.claude/skills` when nothing
/// ranked above it holds it), as the last read of the realm config made
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirrored {
    /// Its key: the original directory's source and the skill's name.
    pub key: SkillKey,
    /// Its source's name (the repository's).
    pub source_name: String,
    /// Its description, as the engine reads the copy.
    pub description: String,
    pub invocation: Invocation,
    /// The copy's `SKILL.md` (for one only the user may start, under
    /// [`USER_ONLY_DIR`]).
    pub copy: PathBuf,
    /// The project's (`<workspace>/.claude/skills`), not the user's.
    pub project: bool,
}

/// The note on dynamic command lines.
const COMMANDS_NOTE: &str = "Where the skill writes a command as !`command`, the other harness ran it and put its output in its place: run it yourself through your shell (under the usual approval) and read its output where the skill needs it.";

/// Where the user's skills are converted to, and which skill directories
/// the agent may read (the confinement plan's, set once at start).
#[derive(Debug, Clone)]
pub struct Mirror {
    root: PathBuf,
    readable: Arc<parking_lot::RwLock<Vec<PathBuf>>>,
    /// The mirrored skills that won their names, in rank order, as the
    /// last pass made them.
    mirrored: Arc<parking_lot::RwLock<Vec<Mirrored>>>,
    /// The project's `.claude/skills`, when the last pass read it.
    project: Arc<parking_lot::RwLock<Option<PathBuf>>>,
}

impl Mirror {
    /// The mirror at `root` (`<realm>/skills-mirror`), no directory
    /// readable yet.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            readable: Arc::default(),
            mirrored: Arc::default(),
            project: Arc::default(),
        }
    }

    /// The mirrored skills that won their names, in rank order (the
    /// user's directories in order, then the project's `.claude/skills`),
    /// as the last read of the realm config made them.
    #[must_use]
    pub fn mirrored(&self) -> Vec<Mirrored> {
        self.mirrored.read().clone()
    }

    /// What the last pass made ([`Self::mirrored`]), and the project's
    /// `.claude/skills` when it read it.
    pub(super) fn set_mirrored(&self, mirrored: Vec<Mirrored>, project: Option<PathBuf>) {
        *self.mirrored.write() = mirrored;
        *self.project.write() = project;
    }

    /// The project's `.claude/skills` when the last pass read it
    /// (`skills.claude_project` on, the project trusted).
    #[must_use]
    pub fn project_read(&self) -> Option<PathBuf> {
        self.project.read().clone()
    }

    /// Where the skills of the source `source` only the user may start are
    /// converted to (read by no repository).
    #[must_use]
    pub fn user_only_dir_of(&self, source: &SourceUuid) -> PathBuf {
        self.root.join(USER_ONLY_DIR).join(source.to_string())
    }

    /// The mirror's directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The canonical skill directories the agent may read.
    pub fn set_readable(&self, readable: Vec<PathBuf>) {
        *self.readable.write() = readable;
    }

    /// The canonical skill directories the agent may read.
    #[must_use]
    pub fn readable(&self) -> Vec<PathBuf> {
        self.readable.read().clone()
    }

    /// Where the skills of the source `source` are converted to.
    #[must_use]
    pub fn dir_of(&self, source: &SourceUuid) -> PathBuf {
        self.root.join(source.to_string())
    }
}

/// A skill of a directory that is not listed, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    /// The skill's directory name.
    pub name: String,
    pub why: String,
}

/// The skill directories directly under `dir` (following links), by name.
fn skill_dirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join(SKILL_FILE).is_file())
        .map(|path| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            (name, path)
        })
        .collect();
    out.sort();
    out
}

/// The YAML options of the engine's parser (`meerkat_skills::parser`).
fn yaml_options() -> serde_saphyr::Options {
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    options.merge_keys = serde_saphyr::MergeKeyPolicy::AsOrdinary;
    options.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::Error;
    options.reject_unsupported_tags = true;
    options.non_finite_float_policy = serde_saphyr::NonFiniteFloatPolicy::PassThrough;
    options.with_snippet = false;
    options
}

/// `frontmatter` read as `T`, if it reads.
fn typed<T: DeserializeOwned>(frontmatter: &str) -> Option<T> {
    serde_saphyr::from_str_with_options(frontmatter, yaml_options()).ok()
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Description {
    description: String,
}

#[derive(Deserialize)]
struct WhenToUse {
    when_to_use: String,
}

#[derive(Deserialize)]
struct Version {
    version: String,
}

#[derive(Deserialize)]
struct Metadata {
    metadata: IndexMap<String, String>,
}

#[derive(Deserialize)]
struct DisableModel {
    #[serde(rename = "disable-model-invocation")]
    value: bool,
}

#[derive(Deserialize)]
struct UserInvocable {
    #[serde(rename = "user-invocable")]
    value: bool,
}

#[derive(Deserialize)]
struct ContextKey {
    context: String,
}

#[derive(Deserialize)]
struct Capabilities {
    requires_capabilities: Vec<String>,
}

/// The frontmatter and the body of `content`, split as the engine splits
/// them: an optional byte order mark and leading whitespace, a `---` line,
/// the frontmatter (with its final line break), a `---` line, the body
/// without its leading line breaks.
fn split(content: &str) -> Option<(&str, &str)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let trimmed = content.trim_start();
    let first_end = trimmed.find('\n')?;
    if trimmed.get(..first_end)?.trim_end_matches('\r').trim() != "---" {
        return None;
    }
    let after = trimmed.get(first_end + 1..)?;
    let mut offset = 0;
    for line in after.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']).trim_end() == "---" {
            let frontmatter = after.get(..offset)?;
            let body = after.get(offset + line.len()..)?;
            return Some((frontmatter, body.trim_start_matches(['\r', '\n'])));
        }
        offset += line.len();
    }
    None
}

/// Whether the engine's parser takes `content` as the skill `name`.
fn accepted(name: &SkillName, content: &str) -> Result<(), String> {
    meerkat_skills::parser::parse_skill_md(
        SkillKey::new(SourceUuid::builtin(), name.clone()),
        SkillScope::User,
        content,
        Some(name.as_str()),
    )
    .map(|_| ())
    .map_err(|err| crate::text::truncate_chars(&crate::text::one_line(&err.to_string()), 160))
}

/// `value` as a JSON (and so YAML flow) value.
fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `value` as the settings section shows it: a string as it is, a list of
/// plain values joined, anything else as JSON; on one line, cut.
fn plain(value: &serde_json::Value) -> String {
    use serde_json::Value;
    let scalar = |value: &Value| match value {
        Value::String(s) => Some(s.clone()),
        Value::Null => Some("(empty)".to_string()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        Value::Array(_) | Value::Object(_) => None,
    };
    let text = match value {
        Value::Array(items) => items
            .iter()
            .map(scalar)
            .collect::<Option<Vec<String>>>()
            .map_or_else(|| value.to_string(), |items| items.join(", ")),
        other => scalar(other).unwrap_or_else(|| other.to_string()),
    };
    crate::text::truncate_chars(&crate::text::one_line(&text), SETTING_VALUE_CHARS)
}

/// Whether `body` has an argument placeholder: `$ARGUMENTS`, or `$` and a
/// digit.
fn has_placeholders(body: &str) -> bool {
    body.contains("$ARGUMENTS")
        || body
            .as_bytes()
            .windows(2)
            .any(|pair| pair[0] == b'$' && pair[1].is_ascii_digit())
}

/// Whether `body` has a dynamic command: `` !` `` and a closing backtick
/// on the same line.
fn has_commands(body: &str) -> bool {
    body.lines().any(|line| {
        line.match_indices("!`").any(|(at, _)| {
            line.get(at + 2..)
                .is_some_and(|rest| rest.find('`').is_some_and(|end| end > 0))
        })
    })
}

/// The notes `body` needs on what the other harness did with it.
fn harness_notes(body: &str) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if has_placeholders(body) {
        notes.push(ARGUMENTS_NOTE);
    }
    if has_commands(body) {
        notes.push(COMMANDS_NOTE);
    }
    notes
}

/// The closing line naming the skill's own directory `dir`.
fn closing_line(dir: &Path, readable: bool) -> String {
    let dir = dir.display();
    if readable {
        format!(
            "(This skill's own files are in `{dir}`, which you can read: a path the skill gives relative to its directory, such as `scripts/` or `references/`, is under it, and you may run its scripts through your shell, under the usual approval.)"
        )
    } else {
        format!(
            "(This skill's own files are in `{dir}`: a path the skill gives relative to its directory, such as `scripts/` or `references/`, is under it. That directory is not within your reach here, so ask the user for a file of it you need.)"
        )
    }
}

/// The mirrored document: `frontmatter` (with its final line break),
/// `section` (the settings section, possibly empty), `body`, and the
/// closing `tail` (after the body, or ahead of it when the whole body
/// would pass `skill_read`'s limit).
fn assemble(frontmatter: &str, section: &str, body: &str, tail: &str) -> String {
    let body = body.trim_end();
    let whole = section.len() + body.len() + tail.len() + 4;
    let mut out = format!("---\n{frontmatter}---\n");
    let mut push = |part: &str| {
        if !part.is_empty() {
            out.push('\n');
            out.push_str(part.trim_end());
            out.push('\n');
        }
    };
    push(section);
    if whole > crate::tools::MAX_SKILL_BYTES {
        push(tail);
        push(body);
    } else {
        push(body);
        push(tail);
    }
    out
}

/// The description of the copy `text` of the skill `name`, as the engine
/// reads it (empty when it does not parse: every copy is checked before
/// it is written).
pub(super) fn description(name: &str, text: &str) -> String {
    let Ok(skill_name) = SkillName::parse(name) else {
        return String::new();
    };
    meerkat_skills::parser::parse_skill_md(
        SkillKey::new(SourceUuid::builtin(), skill_name),
        SkillScope::User,
        text,
        Some(name),
    )
    .map(|doc| doc.descriptor.description)
    .unwrap_or_default()
}

/// One frontmatter entry, `key: value` (the key and the value quoted).
fn entry(key: &str, value: &str) -> String {
    format!("{}: {value}\n", json(&key))
}

/// The skill in the directory `skill_dir` named `name`, whose `SKILL.md`
/// holds `content`, as the mirror writes it (`readable`: whether the agent
/// may read `skill_dir`); `Err` with why it is left out.
///
/// # Errors
///
/// Why the skill is left out (see the module docs).
pub fn convert(
    name: &str,
    skill_dir: &Path,
    content: &str,
    readable: bool,
) -> Result<Converted, String> {
    let skill_name = SkillName::parse(name).map_err(|_| {
        "its directory's name is not a skill name (lowercase letters, digits and single dashes)"
            .to_string()
    })?;
    let (raw_frontmatter, body) =
        split(content).ok_or_else(|| "its SKILL.md has no frontmatter block".to_string())?;
    let notes = harness_notes(body);
    let mut tail = notes.join(" ");
    if !tail.is_empty() {
        tail.push_str("\n\n");
    }
    tail.push_str(&closing_line(skill_dir, readable));
    // As written, when the engine takes it.
    if accepted(&skill_name, content).is_ok() {
        let out = assemble(raw_frontmatter, "", body, &tail);
        return accepted(&skill_name, &out)
            .map(|()| Converted {
                text: out,
                invocation: Invocation::default(),
            })
            .map_err(|err| format!("the engine refuses its copy: {err}"));
    }
    if raw_frontmatter
        .lines()
        .any(|line| line.trim_end_matches('\r') == "...")
    {
        return Err("its frontmatter is not valid YAML: it has a `...` line".to_string());
    }
    let keys: IndexMap<String, serde::de::IgnoredAny> =
        serde_saphyr::from_str_with_options(raw_frontmatter, yaml_options()).map_err(|err| {
            format!(
                "its frontmatter is not valid YAML: {}",
                crate::text::truncate_chars(&crate::text::one_line(&err.to_string()), 160)
            )
        })?;
    let values: Option<IndexMap<String, serde_json::Value>> = typed(raw_frontmatter);
    let value_of = |key: &str| {
        values
            .as_ref()
            .and_then(|values| values.get(key))
            .map_or_else(|| "(a value that has no plain form)".to_string(), plain)
    };
    let mut used: Vec<&str> = vec!["name"];
    let author_name = typed::<Name>(raw_frontmatter).map(|n| n.name);
    if author_name.is_none() && keys.contains_key("name") {
        used.retain(|key| *key != "name");
    }
    let mut description = typed::<Description>(raw_frontmatter)
        .map(|d| crate::text::one_line(&d.description))
        .filter(|d| !d.is_empty());
    if description.is_some() {
        used.push("description");
    } else {
        description = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                crate::text::truncate_chars(&crate::text::one_line(line), BODY_DESCRIPTION_CHARS)
            });
    }
    if let Some(when) = typed::<WhenToUse>(raw_frontmatter)
        .map(|w| crate::text::one_line(&w.when_to_use))
        .filter(|w| !w.is_empty())
    {
        used.push("when_to_use");
        description = Some(match description {
            Some(description) => format!("{description} {when}"),
            None => when,
        });
    }
    let description = description.ok_or_else(|| {
        "it has no description (none in its frontmatter and no text in its body)".to_string()
    })?;
    let mut frontmatter = entry("name", &json(&name)) + &entry("description", &json(&description));
    let base = assemble(&frontmatter, "", body, "");
    accepted(&skill_name, &base).map_err(|err| format!("the engine refuses its copy: {err}"))?;
    // The optional keys, each kept when the engine takes it.
    let mut optional: Vec<(&str, String)> = Vec::new();
    if let Some(v) = typed::<Version>(raw_frontmatter) {
        optional.push(("version", json(&v.version)));
    }
    if let Some(m) = typed::<Metadata>(raw_frontmatter) {
        let mut block = String::new();
        for (key, value) in &m.metadata {
            block.push_str(&format!("\n  {}: {}", json(key), json(value)));
        }
        optional.push((
            "metadata",
            if block.is_empty() { "{}".into() } else { block },
        ));
    }
    if let Some(c) = typed::<Capabilities>(raw_frontmatter) {
        let mut block = String::new();
        for capability in &c.requires_capabilities {
            block.push_str(&format!("\n  - {}", json(capability)));
        }
        optional.push((
            "requires_capabilities",
            if block.is_empty() { "[]".into() } else { block },
        ));
    }
    let mut extensions: Vec<(&str, bool)> = keys
        .keys()
        .filter_map(|key| {
            SkillExtensionKey::parse(key)
                .ok()
                .map(|parsed| (key.as_str(), parsed.is_version()))
        })
        .collect();
    // A `<namespace>.version` first: a structured value needs it.
    extensions.sort_by_key(|(_, version)| !version);
    for (key, _) in extensions {
        if let Some(value) = values.as_ref().and_then(|values| values.get(key)) {
            optional.push((key, json(value)));
        }
    }
    for (key, value) in optional {
        let candidate = frontmatter.clone() + &entry(key, &value);
        if accepted(&skill_name, &assemble(&candidate, "", body, "")).is_ok() {
            frontmatter = candidate;
            used.push(key);
        }
    }
    // What rkat-tui acts on: who may start it, and a fork.
    let mut invocation = Invocation::default();
    if let Some(off) = typed::<DisableModel>(raw_frontmatter) {
        invocation.model = !off.value;
        used.push("disable-model-invocation");
    }
    if let Some(user) = typed::<UserInvocable>(raw_frontmatter) {
        invocation.user = user.value;
        used.push("user-invocable");
    }
    invocation.argument_hint = values
        .as_ref()
        .and_then(|values| values.get("argument-hint"))
        .map(plain)
        .filter(|hint| !hint.is_empty());
    let fork = typed::<ContextKey>(raw_frontmatter).is_some_and(|c| c.context.trim() == "fork");
    if fork {
        used.push("context");
    }
    // What is not kept: the author's settings, ahead of the body.
    let mut settings: Vec<String> = Vec::new();
    if let Some(author) = author_name.filter(|author| author != name) {
        settings.push(format!(
            "The author named this skill `{}`; it is `{name}` here, after its directory.",
            crate::text::truncate_chars(&crate::text::one_line(&author), SETTING_VALUE_CHARS)
        ));
    }
    let mut shown = 0;
    let rest: Vec<&String> = keys
        .keys()
        .filter(|key| !used.contains(&key.as_str()))
        .collect();
    for (at, key) in rest.iter().enumerate() {
        let line = format!(
            "- `{}`: {}",
            crate::text::truncate_chars(&crate::text::one_line(key), 80),
            value_of(key)
        );
        if shown + line.len() > SETTINGS_BYTES {
            settings.push(format!("- and {} more", rest.len() - at));
            break;
        }
        shown += line.len();
        settings.push(line);
    }
    let mut section = if fork {
        fork_section(name)
    } else {
        String::new()
    };
    if !settings.is_empty() {
        if !section.is_empty() {
            section.push('\n');
        }
        section.push_str(&format!(
            "{SETTINGS_HEADING}\n\n{SETTINGS_INTRO}\n\n{}\n",
            settings.join("\n")
        ));
    }
    let out = assemble(&frontmatter, &section, body, &tail);
    accepted(&skill_name, &out)
        .map(|()| Converted {
            text: out,
            invocation,
        })
        .map_err(|err| format!("the engine refuses its copy: {err}"))
}

/// What a skill of `context: fork` (named `name`) says ahead of its body:
/// carry it out in a forked helper through `assign` (its real parameters:
/// `name`, `task`, `context`), and report the helper's result; the helper
/// itself, and an agent that cannot `assign`, carry it out.
fn fork_section(name: &str) -> String {
    format!(
        "{FORK_HEADING}\n\nThe skill's author asked for it to run in a forked subagent, apart from this conversation. Unless you are the helper started to carry it out, do not carry it out here: call `assign` with `context` \"fork\" (the helper goes on from a copy of this conversation, so it has the request and its arguments), a `name` of your choice, and as `task` that it is the helper started to carry out the skill `{name}` (it opens it with skill_read) for that request and answers with the result. You are told the helper's answer when it finishes: give the user that result. If you are that helper, or you have no `assign` tool or its call is refused, carry the skill out yourself as the rest of this text says.\n"
    )
}

/// Whether a skill directory that leads to `dir` (canonical) lies in one
/// of `readable`.
pub fn within(readable: &[PathBuf]) -> impl Fn(&Path) -> bool + '_ {
    move |dir: &Path| readable.iter().any(|granted| dir.starts_with(granted))
}

/// One skill directory of a skills directory, its `SKILL.md` read once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSkill {
    /// The directory's name.
    pub name: String,
    /// Where the directory leads (as it is when it cannot be resolved).
    pub dir: PathBuf,
    /// Whether the agent may read it.
    pub readable: bool,
    /// Its `SKILL.md`, or why it could not be read.
    pub content: Result<String, String>,
}

/// Each skill directly under `dir` (following links), its `SKILL.md`
/// read; `readable` says of where a skill's directory leads whether the
/// agent may read it.
#[must_use]
pub fn read_skills(dir: &Path, readable: &dyn Fn(&Path) -> bool) -> Vec<ReadSkill> {
    skill_dirs(dir)
        .into_iter()
        .map(|(name, path)| {
            let canonical = std::fs::canonicalize(&path).ok();
            ReadSkill {
                readable: canonical.as_deref().is_some_and(readable),
                dir: canonical.unwrap_or(path.clone()),
                content: read_skill_file(&path.join(SKILL_FILE)),
                name,
            }
        })
        .collect()
}

/// The most of a `SKILL.md` read: eight times what `skill_read` returns
/// of one ([`crate::tools::MAX_SKILL_BYTES`]). The project's skills are
/// read before the user trusted them (their digest is what is trusted),
/// so a repository's file costs no more than this at every pass.
pub const MAX_SKILL_FILE_BYTES: usize = 8 * crate::tools::MAX_SKILL_BYTES;

/// `file` as text, at most [`MAX_SKILL_FILE_BYTES`]; a larger one is an
/// error that says so.
fn read_skill_file(file: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let cap = MAX_SKILL_FILE_BYTES;
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(cap as u64 + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("its SKILL.md cannot be read: {err}"))?;
    if bytes.len() > cap {
        return Err(format!(
            "its SKILL.md is larger than {} KiB, the most read of one: make it smaller (move detail into files beside it that it names)",
            cap / 1024
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        "its SKILL.md cannot be read: it is not UTF-8 text (save it as UTF-8)".to_string()
    })
}

/// The SHA-256 of what `skills` read, in lower-case hex: each skill's
/// name and its `SKILL.md` (or that it could not be read), in name order.
/// What `/trust` records for the project's `.claude/skills`.
#[must_use]
pub fn digest(skills: &[ReadSkill]) -> String {
    let mut bytes: Vec<u8> = Vec::new();
    for skill in skills {
        let (mark, content) = match &skill.content {
            Ok(content) => ("ok", content.as_str()),
            Err(_) => ("unreadable", ""),
        };
        for part in [
            skill.name.as_str(),
            mark,
            &content.len().to_string(),
            content,
        ] {
            bytes.extend_from_slice(part.as_bytes());
            bytes.push(0);
        }
    }
    crate::hex::sha256(&bytes)
}

/// Each of `skills`, converted.
fn converted(skills: &[ReadSkill]) -> Vec<(String, Result<Converted, String>)> {
    skills
        .iter()
        .map(|skill| {
            let result = skill
                .content
                .clone()
                .and_then(|content| convert(&skill.name, &skill.dir, &content, skill.readable));
            (skill.name.clone(), result)
        })
        .collect()
}

/// The skills of `dir` that are left out, each named in the log.
#[must_use]
pub fn left_out(dir: &Path) -> Vec<LeftOut> {
    converted(&read_skills(dir, &|_| false))
        .into_iter()
        .filter_map(|(name, result)| result.err().map(|why| LeftOut { name, why }))
        .inspect(|skill| {
            tracing::warn!(
                directory = %dir.display(),
                skill = %skill.name,
                why = %skill.why,
                "a skill is left out"
            );
        })
        .collect()
}

/// The start notice's and a change's line for the skills of `dir` that are
/// left out (at most three named).
#[must_use]
pub fn left_out_text(dir: &Path, skills: &[LeftOut]) -> String {
    const NAMED: usize = 3;
    let named: Vec<String> = skills
        .iter()
        .take(NAMED)
        .map(|skill| {
            format!(
                "{} ({})",
                crate::text::truncate_chars(&skill.name, 64),
                crate::text::truncate_chars(&skill.why, 160)
            )
        })
        .collect();
    let more = skills.len().saturating_sub(NAMED);
    format!(
        "{} of {} {} left out: {}{}; the daemon's log names each",
        crate::text::count(skills.len(), "skill"),
        dir.display(),
        if skills.len() == 1 { "is" } else { "are" },
        named.join("; "),
        if more > 0 {
            format!("; and {more} more")
        } else {
            String::new()
        }
    )
}

/// Write `text` to `file` under the mirror `root` unless it holds it.
fn write_if_changed(root: &Path, file: &Path, text: &str) {
    if std::fs::read_to_string(file).is_ok_and(|held| held == text) {
        return;
    }
    if let Err(err) = crate::paths::write_atomic(
        file,
        text.as_bytes(),
        crate::paths::FileMode::Private,
        Some(root),
    ) {
        tracing::warn!(file = %file.display(), error = %err, "a skill's copy could not be written");
    }
}

/// Remove each entry of `dir` whose name is not in `keep`.
fn remove_others(dir: &Path, keep: &[String]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let entry_name = entry.file_name();
        if keep
            .iter()
            .any(|name| entry_name == std::ffi::OsStr::new(name))
        {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() && !path.is_symlink() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = removed {
            tracing::warn!(path = %path.display(), error = %err, "a stale skill copy could not be removed");
        }
    }
}

/// What one directory's pass of the mirror made.
#[derive(Debug, Clone, Default)]
pub(super) struct Synced {
    /// Each skill converted, by name, with where its copy is.
    pub kept: Vec<(String, Converted, PathBuf)>,
    /// The skills left out.
    pub left: Vec<LeftOut>,
}

/// Mirror `skills` (one directory's, [`read_skills`]) into `target`, those
/// only the user may start into `user_target` (both directories of the
/// mirror `root`): each converted skill written where its copy differs,
/// every other entry of either removed.
pub(super) fn sync(skills: &[ReadSkill], root: &Path, target: &Path, user_target: &Path) -> Synced {
    let mut synced = Synced::default();
    let (mut shown, mut user_only): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for (name, result) in converted(skills) {
        match result {
            Ok(converted) => {
                let (dir, names) = if converted.invocation.model {
                    (target, &mut shown)
                } else {
                    (user_target, &mut user_only)
                };
                let copy = dir.join(&name).join(SKILL_FILE);
                write_if_changed(root, &copy, &converted.text);
                names.push(name.clone());
                synced.kept.push((name, converted, copy));
            }
            Err(why) => synced.left.push(LeftOut { name, why }),
        }
    }
    for (dir, names) in [(target, &shown), (user_target, &user_only)] {
        for name in names {
            remove_others(&dir.join(name), &[SKILL_FILE.to_string()]);
        }
        remove_others(dir, names);
    }
    synced
}

/// Remove each source directory of the mirror `root` (and of its
/// [`USER_ONLY_DIR`]) not in `keep`.
pub(super) fn prune(root: &Path, keep: &[PathBuf]) {
    let names: Vec<String> = keep
        .iter()
        .filter_map(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    remove_others(&root.join(USER_ONLY_DIR), &names);
    let mut top = names;
    top.push(USER_ONLY_DIR.to_string());
    remove_others(root, &top);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// The engine's own reading of the copy `text` of the skill `name`.
    fn parsed(name: &str, text: &str) -> meerkat_core::skills::SkillDocument {
        let name = SkillName::parse(name).unwrap();
        meerkat_skills::parser::parse_skill_md(
            SkillKey::new(SourceUuid::builtin(), name.clone()),
            SkillScope::User,
            text,
            Some(name.as_str()),
        )
        .unwrap()
    }

    fn dir() -> PathBuf {
        PathBuf::from("/opt/wrapper/skills/pdf-tools")
    }

    /// A skill written for Claude: unknown keys, a name of the author's
    /// own, a folded multi-line description, `when_to_use`, placeholders
    /// and a dynamic command. The copy parses with the engine; the
    /// description is one line with `when_to_use` appended; `version` and
    /// `metadata` are kept; every other key, and the author's name, are in
    /// the settings section ahead of the unchanged body; the notes and the
    /// closing line follow it.
    #[test]
    fn a_claude_skill_converts_to_one_the_engine_takes() {
        let content = "---\nname: PDF Tools\ndescription: >-\n  Fill and merge PDFs.\n  Use for forms.\nallowed-tools: Read, Bash(python:*)\nlicense: Apache-2.0\nargument-hint: \"[file]\"\ndisable-model-invocation: true\nmodel: some-model\ncontext: fork\nwhen_to_use: When the user hands over a PDF.\nmetadata:\n  author: someone\nversion: \"1.2\"\n---\n# PDF tools\n\nRun `scripts/fill.py $ARGUMENTS`.\n\n!`ls forms`\n";
        let converted = convert("pdf-tools", &dir(), content, true).unwrap();
        assert_eq!(
            converted.invocation,
            Invocation {
                model: false,
                user: true,
                argument_hint: Some("[file]".into()),
            }
        );
        let doc = parsed("pdf-tools", &converted.text);
        assert_eq!(doc.descriptor.name, "pdf-tools");
        assert_eq!(
            doc.descriptor.description,
            "Fill and merge PDFs. Use for forms. When the user hands over a PDF."
        );
        assert_eq!(doc.descriptor.metadata["author"], "someone");
        assert_eq!(doc.descriptor.metadata["version"], "1.2");
        let body = doc.body;
        assert!(body.starts_with(FORK_HEADING), "{body}");
        for part in [
            SETTINGS_INTRO,
            "The author named this skill `PDF Tools`; it is `pdf-tools` here, after its directory.",
            "- `allowed-tools`: Read, Bash(python:*)",
            "- `license`: Apache-2.0",
            "- `argument-hint`: [file]",
            "- `model`: some-model",
            ARGUMENTS_NOTE,
            COMMANDS_NOTE,
            "# PDF tools\n\nRun `scripts/fill.py $ARGUMENTS`.\n\n!`ls forms`",
        ] {
            assert!(body.contains(part), "{part}\n{body}");
        }
        // Folded into the description, kept, named once or acted on: not a
        // setting.
        for key in [
            "`when_to_use`",
            "`metadata`",
            "`version`",
            "`description`",
            "`context`",
            "`disable-model-invocation`",
        ] {
            assert!(!body.contains(&format!("- {key}")), "{key}\n{body}");
        }
        assert!(body.find(FORK_HEADING) < body.find(SETTINGS_HEADING));
        let closing = closing_line(&dir(), true);
        assert!(body.trim_end().ends_with(&closing), "{body}");
        assert!(closing.contains("which you can read"));
        assert!(body.find(SETTINGS_HEADING) < body.find("# PDF tools"));
        assert!(body.find("# PDF tools") < body.find(ARGUMENTS_NOTE));
        // The same skill out of the agent's reach says so.
        let text = convert("pdf-tools", &dir(), content, false).unwrap().text;
        assert!(text.contains("is not within your reach here"), "{text}");
    }

    /// `context: fork` becomes the instruction to carry the skill out in a
    /// forked helper through `assign`, in the words of its real
    /// parameters, ahead of the body; the helper itself, and an agent
    /// that cannot `assign`, carry it out. Another `context` value stays a
    /// setting.
    #[test]
    fn a_fork_skill_tells_the_agent_to_assign_a_forked_helper() {
        let content = "---\ndescription: Review a branch.\ncontext: fork\nagent: Explore\n---\nReview $ARGUMENTS.\n";
        let doc = parsed(
            "review",
            &convert("review", Path::new("/s/review"), content, false)
                .unwrap()
                .text,
        );
        let body = &doc.body;
        assert!(body.starts_with(FORK_HEADING), "{body}");
        let fork = &body[..body.find(SETTINGS_HEADING).unwrap()];
        for part in [
            "call `assign` with `context` \"fork\"",
            "a `name` of your choice, and as `task`",
            "the helper started to carry out the skill `review` (it opens it with skill_read)",
            "give the user that result",
            "If you are that helper, or you have no `assign` tool or its call is refused, carry the skill out yourself",
        ] {
            assert!(fork.contains(part), "{part}\n{fork}");
        }
        // The real `assign` takes the call the text describes.
        let call: crate::tools::AssignArgs = serde_json::from_value(
            serde_json::json!({"name": "reviewer", "task": "t", "context": "fork"}),
        )
        .unwrap();
        assert_eq!(call.context, crate::tools::HelperStart::Fork);
        assert!(body.contains("- `agent`: Explore"), "{body}");
        assert!(!body.contains("- `context`"), "{body}");
        let other = "---\ndescription: d\ncontext: inline\n---\nBody.\n";
        let text = convert("other", Path::new("/s/other"), other, false)
            .unwrap()
            .text;
        assert!(!text.contains(FORK_HEADING), "{text}");
        assert!(text.contains("- `context`: inline"), "{text}");
    }

    /// `disable-model-invocation: true` keeps the skill to the user (and
    /// out of the engine's repository, [`sync`]); `user-invocable: false`
    /// keeps it to the agent; neither is repeated as a setting; a value
    /// that is not a boolean stays a setting and changes nothing.
    #[test]
    fn who_may_start_a_skill_is_read_from_its_frontmatter() {
        let of = |frontmatter: &str| {
            let content = format!("---\ndescription: d\n{frontmatter}---\nBody.\n");
            convert("s", Path::new("/s/s"), &content, false).unwrap()
        };
        let user_only = of("disable-model-invocation: true\n");
        assert!(!user_only.invocation.model && user_only.invocation.user);
        assert!(!user_only.text.contains("disable-model-invocation"));
        let agent_only = of("user-invocable: false\n");
        assert!(agent_only.invocation.model && !agent_only.invocation.user);
        assert!(!agent_only.text.contains("user-invocable"));
        let loose = of("user-invocable: \"no\"\n");
        assert_eq!(loose.invocation, Invocation::default());
        assert!(
            loose.text.contains("- `user-invocable`: no"),
            "{}",
            loose.text
        );
        let plain = of("");
        assert_eq!(plain.invocation, Invocation::default());
    }

    /// No name and no description: the directory names it and the body's
    /// first line of text describes it.
    #[test]
    fn the_body_describes_a_skill_without_a_description() {
        let content =
            "---\nallowed-tools: Read\n---\n\n# Title\n\n## Sub\n\n  First line of text.\nMore.\n";
        let doc = parsed(
            "notes",
            &convert(
                "notes",
                Path::new("/opt/wrapper/skills/notes"),
                content,
                false,
            )
            .unwrap()
            .text,
        );
        assert_eq!(doc.descriptor.name, "notes");
        assert_eq!(doc.descriptor.description, "First line of text.");
        assert!(doc.body.contains("- `allowed-tools`: Read"), "{}", doc.body);
        assert!(!doc.body.contains("The author named"), "{}", doc.body);
    }

    /// A frontmatter the engine takes as written is copied as written;
    /// only the closing line is added.
    #[test]
    fn an_engine_skill_is_copied_as_written() {
        let content =
            "---\nname: review\ndescription: |\n  two\n  lines\nmyteam.owner: me\n---\nBody.\n";
        let text = convert("review", Path::new("/s/review"), content, true)
            .unwrap()
            .text;
        assert!(
            text.starts_with("---\nname: review\ndescription: |\n  two\n  lines\nmyteam.owner: me\n---\n\nBody.\n\n(This skill's own files are in `/s/review`"),
            "{text}"
        );
        let doc = parsed("review", &text);
        assert_eq!(doc.descriptor.description, "two\nlines\n");
        assert!(!doc.body.contains(SETTINGS_HEADING));
    }

    /// An optional key the engine refuses never loses the skill: it is a
    /// setting in the section, and the keys the engine takes stay.
    #[test]
    fn a_refused_optional_key_becomes_a_setting() {
        let content = "---\nname: lint\ndescription: Lint it.\nlicense: MIT\nrequires_capabilities: [\"Not A Capability!\"]\nmetadata:\n  nested:\n    deep: value\nteam.owner: me\nteam.rules: [a, b]\n---\nBody.\n";
        let doc = parsed(
            "lint",
            &convert("lint", Path::new("/s/lint"), content, false)
                .unwrap()
                .text,
        );
        assert!(doc.descriptor.capability_requirements.is_empty());
        assert!(doc.descriptor.metadata.is_empty());
        assert_eq!(
            doc.extensions
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<Vec<_>>(),
            [("team.owner".to_string(), "me".to_string())]
        );
        for part in [
            "- `license`: MIT",
            "- `requires_capabilities`: Not A Capability!",
            "- `metadata`: {\"nested\":{\"deep\":\"value\"}}",
            // A structured value needs `team.version`.
            "- `team.rules`: a, b",
        ] {
            assert!(doc.body.contains(part), "{part}\n{}", doc.body);
        }
    }

    /// What is left out, and why.
    #[test]
    fn what_cannot_convert_is_left_out_with_the_reason() {
        let cases = [
            (
                "My_Skill",
                "---\ndescription: d\n---\nbody\n",
                "is not a skill name",
            ),
            (
                "plain",
                "just text, no frontmatter\n",
                "has no frontmatter block",
            ),
            (
                "broken",
                "---\nname: [unclosed\nlicense: x\n---\nbody\n",
                "not valid YAML",
            ),
            (
                "dup",
                "---\nlicense: a\nlicense: b\n---\nbody\n",
                "not valid YAML",
            ),
            (
                "ended",
                "---\nlicense: a\n...\n---\nbody\n",
                "not valid YAML",
            ),
            (
                "empty",
                "---\nlicense: MIT\n---\n# Only a heading\n",
                "has no description",
            ),
        ];
        for (name, content, why) in cases {
            let err = convert(name, Path::new("/s/x"), content, false).unwrap_err();
            assert!(err.contains(why), "{name}: {err}");
        }
    }

    /// A long setting is cut; many settings are bounded; a body that
    /// passes `skill_read`'s limit gets the closing line ahead of it, so a
    /// cut keeps it.
    #[test]
    fn long_settings_and_bodies_are_bounded() {
        let long = "x".repeat(5_000);
        let mut content = format!("---\ndescription: d\nlicense: {long}\n");
        for n in 0..100 {
            content.push_str(&format!("k{n}: {}\n", "v".repeat(100)));
        }
        content.push_str("---\n");
        content.push_str(&"line of the body\n".repeat(3_000));
        let doc = parsed(
            "big",
            &convert("big", Path::new("/s/big"), &content, true)
                .unwrap()
                .text,
        );
        let body = &doc.body;
        let section_end = body.find("line of the body").unwrap();
        let section = &body[..section_end];
        assert!(section.contains(&format!(
            "- `license`: {}...",
            "x".repeat(SETTING_VALUE_CHARS)
        )));
        assert!(section.contains("more"), "{section}");
        assert!(section.len() < SETTINGS_BYTES + 2_000, "{}", section.len());
        let closing = closing_line(Path::new("/s/big"), true);
        let at = body.find(&closing).unwrap();
        assert!(at < section_end, "the closing line comes ahead of the body");
        assert!(at + closing.len() < crate::tools::MAX_SKILL_BYTES);
    }

    /// Mirroring a directory writes each skill that converts, rewrites a
    /// copy only when it differs, and removes what is no longer there.
    #[test]
    fn sync_writes_changes_and_removes_what_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("skills");
        let root = tmp.path().join("mirror");
        let target = root.join("src");
        let write = |name: &str, text: &str| {
            std::fs::create_dir_all(source.join(name)).unwrap();
            std::fs::write(source.join(name).join(SKILL_FILE), text).unwrap();
        };
        let user_target = root.join(USER_ONLY_DIR).join("src");
        let pass = || {
            sync(
                &read_skills(&source, &|_| false),
                &root,
                &target,
                &user_target,
            )
        };
        write("one", "---\ndescription: first\n---\nbody\n");
        write("two", "---\ndescription: second\n---\nbody\n");
        write(
            "mine",
            "---\ndescription: mine\ndisable-model-invocation: true\n---\nbody\n",
        );
        write("Bad_Name", "---\ndescription: d\n---\nbody\n");
        let synced = pass();
        assert_eq!(synced.left.len(), 1);
        assert_eq!(synced.left[0].name, "Bad_Name");
        assert_eq!(synced.kept.len(), 3);
        let copy = target.join("one").join(SKILL_FILE);
        assert!(std::fs::read_to_string(&copy).unwrap().contains("first"));
        // Only the user may start `mine`: its copy is where no repository
        // reads.
        assert!(!target.join("mine").exists());
        assert!(user_target.join("mine").join(SKILL_FILE).is_file());
        let modified = std::fs::metadata(&copy).unwrap().modified().unwrap();
        std::fs::write(target.join("one").join("stray"), "x").unwrap();
        // Unchanged: not rewritten; a stray file goes.
        pass();
        assert_eq!(
            std::fs::metadata(&copy).unwrap().modified().unwrap(),
            modified
        );
        assert!(!target.join("one").join("stray").exists());
        // Edited and removed; `mine` may be started by the agent now.
        write("one", "---\ndescription: edited\n---\nbody\n");
        write("mine", "---\ndescription: mine\n---\nbody\n");
        std::fs::remove_dir_all(source.join("two")).unwrap();
        pass();
        assert!(std::fs::read_to_string(&copy).unwrap().contains("edited"));
        assert!(!target.join("two").exists());
        assert!(target.join("mine").exists());
        assert!(!user_target.join("mine").exists());
        // A source no longer mirrored is pruned.
        prune(&root, &[]);
        assert!(!target.exists());
        assert!(!user_target.exists());
    }

    /// The digest changes with a skill's text, a skill added or removed,
    /// and is the same for the same reads.
    #[test]
    fn the_digest_follows_every_skill_text() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills");
        let write = |name: &str, text: &str| {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join(SKILL_FILE), text).unwrap();
        };
        write("one", "---\ndescription: a\n---\nbody\n");
        let read = || digest(&read_skills(&dir, &|_| false));
        let first = read();
        assert_eq!(read(), first);
        write("one", "---\ndescription: b\n---\nbody\n");
        let edited = read();
        assert_ne!(edited, first);
        write("two", "---\ndescription: b\n---\nbody\n");
        assert_ne!(read(), edited);
        std::fs::remove_dir_all(dir.join("two")).unwrap();
        assert_eq!(read(), edited);
    }

    /// Review 9's L8: a `SKILL.md` larger than the bound is read no
    /// further than it and left out with the reason; one at the bound is
    /// read whole.
    #[test]
    fn a_skill_file_over_the_bound_is_left_out_unread() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills");
        let head = "---\ndescription: big\n---\n";
        for (name, size) in [
            ("fits", MAX_SKILL_FILE_BYTES),
            ("huge", MAX_SKILL_FILE_BYTES * 40),
        ] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            let body = "x".repeat(size - head.len());
            std::fs::write(dir.join(name).join(SKILL_FILE), format!("{head}{body}")).unwrap();
        }
        let read = read_skills(&dir, &|_| false);
        let by_name = |name: &str| read.iter().find(|s| s.name == name).unwrap();
        assert_eq!(
            by_name("fits").content.as_ref().map(String::len),
            Ok(MAX_SKILL_FILE_BYTES)
        );
        let why = by_name("huge").content.as_ref().unwrap_err();
        assert!(
            why.contains("larger than 256 KiB") && why.contains("make it smaller"),
            "{why}"
        );
        let left = left_out(&dir);
        assert!(
            left.iter()
                .any(|skill| skill.name == "huge" && skill.why.contains("larger than 256 KiB")),
            "{left:?}"
        );
    }

    /// The left-out line names at most three, bounded.
    #[test]
    fn the_left_out_line_is_bounded() {
        let skills: Vec<LeftOut> = (0..5)
            .map(|n| LeftOut {
                name: format!("s{n}"),
                why: "it has no description".into(),
            })
            .collect();
        assert_eq!(
            left_out_text(Path::new("/opt/wrapper/skills"), &skills),
            "5 skills of /opt/wrapper/skills are left out: s0 (it has no description); s1 (it has no description); s2 (it has no description); and 2 more; the daemon's log names each"
        );
    }
}
