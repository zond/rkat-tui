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

/// The note on argument placeholders.
const ARGUMENTS_NOTE: &str = "Where the skill says `$ARGUMENTS`, `$0`, `$1` and the like, the other harness put in the arguments the user gave when calling the skill: take them to be what the user asked for in this conversation.";

/// The note on dynamic command lines.
const COMMANDS_NOTE: &str = "Where the skill writes a command as !`command`, the other harness ran it and put its output in its place: run it yourself through your shell (under the usual approval) and read its output where the skill needs it.";

/// Where the user's skills are converted to, and which skill directories
/// the agent may read (the confinement plan's, set once at start).
#[derive(Debug, Clone)]
pub struct Mirror {
    root: PathBuf,
    readable: Arc<parking_lot::RwLock<Vec<PathBuf>>>,
}

impl Mirror {
    /// The mirror at `root` (`<realm>/skills-mirror`), no directory
    /// readable yet.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            readable: Arc::default(),
        }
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
) -> Result<String, String> {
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
            .map(|()| out)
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
    let section = if settings.is_empty() {
        String::new()
    } else {
        format!(
            "{SETTINGS_HEADING}\n\n{SETTINGS_INTRO}\n\n{}\n",
            settings.join("\n")
        )
    };
    let out = assemble(&frontmatter, &section, body, &tail);
    accepted(&skill_name, &out)
        .map(|()| out)
        .map_err(|err| format!("the engine refuses its copy: {err}"))
}

/// Whether the agent may read `skill_dir`: where it leads lies in one of
/// `readable`.
fn is_readable(skill_dir: &Path, readable: &[PathBuf]) -> bool {
    std::fs::canonicalize(skill_dir)
        .is_ok_and(|dir| readable.iter().any(|granted| dir.starts_with(granted)))
}

/// Where `skill_dir` leads (as it is when it cannot be resolved).
fn shown_dir(skill_dir: &Path) -> PathBuf {
    std::fs::canonicalize(skill_dir).unwrap_or_else(|_| skill_dir.to_path_buf())
}

/// Each skill directly under `dir`, converted (`readable`: the skill
/// directories the agent may read).
fn converted(dir: &Path, readable: &[PathBuf]) -> Vec<(String, Result<String, String>)> {
    skill_dirs(dir)
        .into_iter()
        .map(|(name, path)| {
            let result = std::fs::read_to_string(path.join(SKILL_FILE))
                .map_err(|err| format!("its SKILL.md cannot be read: {err}"))
                .and_then(|content| {
                    convert(
                        &name,
                        &shown_dir(&path),
                        &content,
                        is_readable(&path, readable),
                    )
                });
            (name, result)
        })
        .collect()
}

/// The skills of `dir` that are left out, each named in the log.
#[must_use]
pub fn left_out(dir: &Path) -> Vec<LeftOut> {
    converted(dir, &[])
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

/// Mirror the skills of `dir` into `target` (a directory of the mirror
/// `root`): each converted skill written where its copy differs, every
/// other entry of `target` removed. The skills left out are returned.
pub(super) fn sync(dir: &Path, root: &Path, target: &Path, readable: &[PathBuf]) -> Vec<LeftOut> {
    let mut kept: Vec<String> = Vec::new();
    let mut left: Vec<LeftOut> = Vec::new();
    for (name, result) in converted(dir, readable) {
        match result {
            Ok(text) => {
                write_if_changed(root, &target.join(&name).join(SKILL_FILE), &text);
                kept.push(name);
            }
            Err(why) => left.push(LeftOut { name, why }),
        }
    }
    for name in &kept {
        remove_others(&target.join(name), &[SKILL_FILE.to_string()]);
    }
    remove_others(target, &kept);
    left
}

/// Remove each source directory of the mirror `root` not in `keep`.
pub(super) fn prune(root: &Path, keep: &[PathBuf]) {
    let names: Vec<String> = keep
        .iter()
        .filter_map(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    remove_others(root, &names);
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
        let text = convert("pdf-tools", &dir(), content, true).unwrap();
        let doc = parsed("pdf-tools", &text);
        assert_eq!(doc.descriptor.name, "pdf-tools");
        assert_eq!(
            doc.descriptor.description,
            "Fill and merge PDFs. Use for forms. When the user hands over a PDF."
        );
        assert_eq!(doc.descriptor.metadata["author"], "someone");
        assert_eq!(doc.descriptor.metadata["version"], "1.2");
        let body = doc.body;
        assert!(body.starts_with(SETTINGS_HEADING), "{body}");
        for part in [
            SETTINGS_INTRO,
            "The author named this skill `PDF Tools`; it is `pdf-tools` here, after its directory.",
            "- `allowed-tools`: Read, Bash(python:*)",
            "- `license`: Apache-2.0",
            "- `argument-hint`: [file]",
            "- `disable-model-invocation`: true",
            "- `model`: some-model",
            "- `context`: fork",
            ARGUMENTS_NOTE,
            COMMANDS_NOTE,
            "# PDF tools\n\nRun `scripts/fill.py $ARGUMENTS`.\n\n!`ls forms`",
        ] {
            assert!(body.contains(part), "{part}\n{body}");
        }
        // Folded into the description, kept or named once: not a setting.
        for key in ["`when_to_use`", "`metadata`", "`version`", "`description`"] {
            assert!(!body.contains(&format!("- {key}")), "{key}\n{body}");
        }
        let closing = closing_line(&dir(), true);
        assert!(body.trim_end().ends_with(&closing), "{body}");
        assert!(closing.contains("which you can read"));
        assert!(body.find(SETTINGS_HEADING) < body.find("# PDF tools"));
        assert!(body.find("# PDF tools") < body.find(ARGUMENTS_NOTE));
        // The same skill out of the agent's reach says so.
        let text = convert("pdf-tools", &dir(), content, false).unwrap();
        assert!(text.contains("is not within your reach here"), "{text}");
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
            .unwrap(),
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
        let text = convert("review", Path::new("/s/review"), content, true).unwrap();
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
            &convert("lint", Path::new("/s/lint"), content, false).unwrap(),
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
            &convert("big", Path::new("/s/big"), &content, true).unwrap(),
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
        write("one", "---\ndescription: first\n---\nbody\n");
        write("two", "---\ndescription: second\n---\nbody\n");
        write("Bad_Name", "---\ndescription: d\n---\nbody\n");
        let left = sync(&source, &root, &target, &[]);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "Bad_Name");
        let copy = target.join("one").join(SKILL_FILE);
        assert!(std::fs::read_to_string(&copy).unwrap().contains("first"));
        let modified = std::fs::metadata(&copy).unwrap().modified().unwrap();
        std::fs::write(target.join("one").join("stray"), "x").unwrap();
        // Unchanged: not rewritten; a stray file goes.
        sync(&source, &root, &target, &[]);
        assert_eq!(
            std::fs::metadata(&copy).unwrap().modified().unwrap(),
            modified
        );
        assert!(!target.join("one").join("stray").exists());
        // Edited and removed.
        write("one", "---\ndescription: edited\n---\nbody\n");
        std::fs::remove_dir_all(source.join("two")).unwrap();
        sync(&source, &root, &target, &[]);
        assert!(std::fs::read_to_string(&copy).unwrap().contains("edited"));
        assert!(!target.join("two").exists());
        // A source no longer mirrored is pruned.
        prune(&root, &[]);
        assert!(!target.exists());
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
