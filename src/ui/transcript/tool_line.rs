//! A tool call as one plain line: what the transcript, a restored
//! conversation, a helper's view, the approval dialog and `/export` show
//! for it, never its arguments as JSON (those are in its expansion).
//!
//! The line has five parts, always in this order: the state marker
//! (`○ ◐ ✓ ✗ ⊘`), a plain verb, the object, the outcome in numbers and the
//! time (`✓ read src/main.rs  lines 1–40 · 1.2s`). Each tool's verb, object
//! and outcome come from one row of [`RULES`]; a tool without a row shows
//! `<tool>: <its first string argument>`. A success says nothing of being
//! one; a failure adds its reason. An outcome is only what the call's own
//! data says for certain (the result of one of this application's tools,
//! the engine's shell status line, a structured result): a number that is
//! not there is left out, never guessed.

use crate::tools::answers;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::text::one_line;
use crate::ui::markdown::{display_width, truncate_to_width};

/// How a line's object is shortened when the line does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// In the middle (a path: its start and its file name stay).
    Middle,
    /// At its end (a command, a text).
    End,
}

/// A call's verb and object (`run`, `cargo build`), and what follows the
/// object uncut (`(+2 lines)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The plain verb (`read`, `run`, `search`).
    pub verb: String,
    /// What it acts on; shortened first when the line is too long.
    pub object: String,
    /// How the object is shortened.
    pub cut: Cut,
    /// Kept after the object (`(+2 lines)`).
    pub more: Option<String>,
}

impl Head {
    fn new(verb: impl Into<String>, object: impl Into<String>, cut: Cut) -> Self {
        Self {
            verb: verb.into(),
            object: object.into(),
            cut,
            more: None,
        }
    }

    /// The head as one unshortened text (`run cargo build (+2 lines)`).
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = self.verb.clone();
        if !self.object.is_empty() {
            out.push(' ');
            out.push_str(&self.object);
        }
        if let Some(more) = &self.more {
            out.push(' ');
            out.push_str(more);
        }
        out
    }

    /// The head in at most `width` columns: the object shortened (`…`),
    /// the verb and what follows the object kept.
    #[must_use]
    pub fn fit(&self, width: usize) -> String {
        let full = self.text();
        if display_width(&full) <= width {
            return full;
        }
        let more = self.more.as_ref().map_or(0, |m| display_width(m) + 1);
        let fixed = display_width(&self.verb) + 1 + more;
        let room = width.saturating_sub(fixed).max(1);
        let object = match self.cut {
            Cut::End => truncate_to_width(&self.object, room),
            Cut::Middle => cut_middle(&self.object, room),
        };
        let shortened = Self {
            object,
            ..self.clone()
        };
        shortened.text()
    }
}

/// `text` in at most `width` columns, cut in the middle with `…` (more
/// of its end kept than of its start: a path's file name says most).
fn cut_middle(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_string();
    }
    if width <= 1 {
        return "…".to_string();
    }
    let room = width - 1;
    let head_w = room / 3;
    let tail_w = room - head_w;
    let mut head = String::new();
    for c in text.chars() {
        if display_width(&head) + display_width(c.encode_utf8(&mut [0; 4])) > head_w {
            break;
        }
        head.push(c);
    }
    let mut tail: Vec<char> = Vec::new();
    for c in text.chars().rev() {
        let w: usize = tail
            .iter()
            .map(|c| display_width(c.encode_utf8(&mut [0; 4])))
            .sum();
        if w + display_width(c.encode_utf8(&mut [0; 4])) > tail_w {
            break;
        }
        tail.push(c);
    }
    tail.reverse();
    format!("{head}…{}", tail.into_iter().collect::<String>())
}

/// Where paths are shown from: relative to the project root, `~` for the
/// home directory, else absolute.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathView {
    pub root: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl PathView {
    /// `raw` as a line shows it.
    #[must_use]
    pub fn show(&self, raw: &str) -> String {
        let path = Path::new(raw);
        if !path.is_absolute() {
            return raw.to_string();
        }
        if let Some(rest) = self
            .root
            .as_deref()
            .and_then(|root| path.strip_prefix(root).ok())
        {
            let rest = rest.display().to_string();
            return if rest.is_empty() { ".".into() } else { rest };
        }
        if let Some(rest) = self
            .home
            .as_deref()
            .and_then(|home| path.strip_prefix(home).ok())
        {
            return format!("~/{}", rest.display());
        }
        raw.to_string()
    }
}

/// What a finished call came to: the outcome text, and whether it failed
/// (a tool's error, a command's nonzero exit or time-out).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The numbers (`lines 1–40`, `exit 2`); `None`: nothing known.
    pub text: Option<String>,
    /// Whether it failed although the tool did not report an error.
    pub failed: bool,
    /// The call made a new file (`text` says so, and a diff of it does
    /// not replace its numbers).
    pub new_file: bool,
}

impl Outcome {
    fn said(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            ..Self::default()
        }
    }

    /// A failure, in `text`.
    #[must_use]
    pub fn failure(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            failed: true,
            new_file: false,
        }
    }

    fn new_file(text: impl Into<String>) -> Self {
        Self {
            new_file: true,
            ..Self::said(text)
        }
    }
}

/// One tool's line: its verb and object from its arguments, its outcome
/// from its arguments and its whole result text.
struct Rule {
    tools: &'static [&'static str],
    head: fn(&str, &Value, &PathView) -> Head,
    outcome: fn(&str, &Value, &str) -> Outcome,
}

/// The rows: a new tool gets its line by adding one.
const RULES: &[Rule] = &[
    Rule {
        tools: &["edit_file"],
        head: |_, args, paths| path_head("edit", args, paths),
        outcome: no_outcome,
    },
    Rule {
        tools: &["write_file"],
        head: |_, args, paths| path_head("write", args, paths),
        outcome: |_, _, result| write_outcome(result),
    },
    Rule {
        tools: &["read_file"],
        head: |_, args, paths| path_head("read", args, paths),
        outcome: |_, _, result| read_outcome(result),
    },
    Rule {
        tools: &["shell"],
        head: |_, args, _| shell_head(args),
        outcome: |_, args, result| {
            if background(args) {
                job_started(result)
            } else {
                shell_outcome(result)
            }
        },
    },
    Rule {
        tools: &["shell_jobs"],
        head: |_, _, _| Head::new("background jobs", "", Cut::End),
        outcome: |_, _, result| {
            json_count(result).map_or_else(Outcome::default, |n| Outcome::said(n.to_string()))
        },
    },
    Rule {
        tools: &["shell_job_status", "shell_job_cancel"],
        head: |tool, args, _| {
            let verb = if tool == "shell_job_cancel" {
                "cancel job"
            } else {
                "job"
            };
            Head::new(verb, short_job(str_arg(args, "job_id")), Cut::End)
        },
        outcome: |_, _, result| job_status(result),
    },
    Rule {
        tools: &["grep"],
        head: |_, args, paths| {
            let mut object = format!("\"{}\"", str_arg(args, "pattern"));
            let scope = args
                .get("glob")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    args.get("path")
                        .and_then(Value::as_str)
                        .map(|p| paths.show(p))
                });
            if let Some(scope) = scope {
                object.push_str(" in ");
                object.push_str(&scope);
            }
            Head::new("search", object, Cut::End)
        },
        outcome: |_, args, result| grep_outcome(args, result),
    },
    Rule {
        tools: &["glob"],
        head: |_, args, paths| {
            let mut object = str_arg(args, "pattern").to_string();
            if let Some(path) = args.get("path").and_then(Value::as_str) {
                object.push_str(" in ");
                object.push_str(&paths.show(path));
            }
            Head::new("find", object, Cut::End)
        },
        outcome: |_, _, result| glob_outcome(result),
    },
    Rule {
        tools: &[crate::tools::ASSIGN],
        head: |_, args, _| {
            let fork = args.get("context").and_then(Value::as_str) == Some("fork");
            let kept = args.get("keep").and_then(Value::as_bool) == Some(true);
            let verb = match (fork, kept) {
                (false, false) => "assign",
                (false, true) => "assign (kept)",
                (true, false) => "fork",
                (true, true) => "fork (kept)",
            };
            member_task_head(verb, args)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["spawn_member", "mob_spawn_member"],
        head: |_, args, _| member_task_head("spawn", args),
        outcome: no_outcome,
    },
    Rule {
        tools: &["spawn_many_members"],
        head: |_, args, _| {
            let names: Vec<&str> = args
                .as_object()
                .into_iter()
                .flat_map(|map| map.values())
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(|spec| spec.get("member_id").and_then(Value::as_str))
                .collect();
            Head::new("spawn", names.join(", "), Cut::End)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["fork_off"],
        head: |_, args, _| member_task_head("fork", args),
        outcome: no_outcome,
    },
    Rule {
        tools: &["send_message"],
        head: |_, args, _| {
            let body = one_line(str_arg(args, "body"));
            Head::new(
                "message →",
                format!("{}: {body}", recipient(args)),
                Cut::End,
            )
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["task_create"],
        head: |_, args, _| Head::new("task +", str_arg(args, "subject"), Cut::End),
        outcome: no_outcome,
    },
    Rule {
        tools: &["task_update"],
        head: |_, args, _| {
            let done = args.get("status").and_then(Value::as_str) == Some("completed");
            let what = args
                .get("subject")
                .and_then(Value::as_str)
                .or_else(|| args.get("id").and_then(Value::as_str))
                .unwrap_or_default();
            Head::new(if done { "task ✓" } else { "task" }, what, Cut::End)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["task_get"],
        head: |_, args, _| Head::new("task", str_arg(args, "id"), Cut::End),
        outcome: no_outcome,
    },
    Rule {
        tools: &["task_list"],
        head: |_, _, _| Head::new("tasks", "", Cut::End),
        outcome: |_, _, result| {
            json_count(result).map_or_else(Outcome::default, |n| Outcome::said(n.to_string()))
        },
    },
    Rule {
        tools: &["note_save", "note_read", "note_forget"],
        head: |_, args, _| Head::new("note", str_arg(args, "name"), Cut::End),
        outcome: |tool, _, _| {
            Outcome::said(match tool {
                "note_save" => "saved",
                "note_read" => "read",
                _ => "removed",
            })
        },
    },
    Rule {
        tools: &["note_list"],
        head: |_, _, _| Head::new("notes", "", Cut::End),
        outcome: no_outcome,
    },
    Rule {
        tools: &["skill_read"],
        head: |_, args, _| match args.get("name").and_then(Value::as_str) {
            Some(name) => Head::new("skill", name, Cut::End),
            None => Head::new("skills", "", Cut::End),
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &[crate::tools::WEB_FETCH],
        head: |_, args, _| Head::new("fetch", str_arg(args, "url"), Cut::Middle),
        outcome: |_, _, result| web_outcome(result),
    },
    Rule {
        tools: &["tool_search"],
        head: |_, args, _| {
            let query = args
                .get("query")
                .or_else(|| args.get("family"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            Head::new("tools", format!("\"{query}\""), Cut::End)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["watch_paths"],
        head: |_, args, _| {
            let patterns: Vec<&str> = args
                .get("patterns")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            Head::new("watch", patterns.join(" "), Cut::End)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["unwatch"],
        head: |_, args, _| Head::new("unwatch", first_string(args).unwrap_or_default(), Cut::End),
        outcome: no_outcome,
    },
    Rule {
        tools: &[
            "meerkat_schedule_create",
            "meerkat_schedule_update",
            "meerkat_schedule_get",
            "meerkat_schedule_delete",
            "meerkat_schedule_pause",
            "meerkat_schedule_resume",
            "meerkat_schedule_occurrences",
        ],
        head: |tool, args, _| {
            let what = args
                .get("name")
                .or_else(|| args.get("schedule_id"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let verb = match tool.trim_start_matches("meerkat_schedule_") {
                "create" => "schedule",
                "delete" => "unschedule",
                other => return Head::new(format!("schedule {other}"), what, Cut::End),
            };
            Head::new(verb, what, Cut::End)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["meerkat_schedule_list"],
        head: |_, _, _| Head::new("schedules", "", Cut::End),
        outcome: no_outcome,
    },
    Rule {
        tools: &["member_status", "mob_check_member"],
        head: |_, args, _| Head::new("status", member(args), Cut::End),
        outcome: no_outcome,
    },
    Rule {
        tools: &["mob_list_members", "mob_list", "peers", "contacts"],
        head: |tool, args, _| {
            let verb = match tool {
                "peers" => "peers",
                "contacts" => "contacts",
                "mob_list" => "mobs",
                _ => "members",
            };
            Head::new(verb, str_arg(args, "mob_id"), Cut::End)
        },
        outcome: no_outcome,
    },
    Rule {
        tools: &["retire_member", "mob_retire_member"],
        head: |_, args, _| Head::new("retire", member(args), Cut::End),
        outcome: no_outcome,
    },
];

/// A `web_fetch`'s status and content type from its first line
/// (`<url> — 200 OK, text/html`): a status outside 2xx is a failure, a
/// redirect to another host says it was not followed.
fn web_outcome(result: &str) -> Outcome {
    let Some((_, rest)) = result
        .lines()
        .next()
        .and_then(|first| first.split_once(answers::STATUS_SEPARATOR))
    else {
        return Outcome::default();
    };
    if let Some((status, _)) = rest.split_once(&format!(", {}", answers::NOT_FOLLOWED)) {
        return Outcome::said(format!("{status}, not followed: another host"));
    }
    let rest = rest.split(": ").next().unwrap_or(rest);
    let rest = rest.trim_end_matches(" (converted to Markdown)");
    if rest.starts_with('2') {
        Outcome::said(rest)
    } else {
        Outcome::failure(rest)
    }
}

fn no_outcome(_: &str, _: &Value, _: &str) -> Outcome {
    Outcome::default()
}

fn str_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn member(args: &Value) -> String {
    args.get("member_id")
        .or_else(|| args.get("member"))
        .or_else(|| args.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The first string argument's value (a JSON object's own order).
fn first_string(args: &Value) -> Option<String> {
    args.as_object()?
        .values()
        .find_map(Value::as_str)
        .map(one_line)
}

fn path_head(verb: &str, args: &Value, paths: &PathView) -> Head {
    let raw = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    Head::new(verb, paths.show(raw), Cut::Middle)
}

fn member_task_head(verb: &str, args: &Value) -> Head {
    let name = member(args);
    let task = args
        .get("task")
        .or_else(|| args.get("initial_message"))
        .and_then(Value::as_str)
        .map(one_line)
        .unwrap_or_default();
    let object = if task.is_empty() {
        name
    } else {
        format!("{name}: {task}")
    };
    Head::new(verb, object, Cut::End)
}

/// Whether a `shell` call's `args` start a background job.
fn background(args: &Value) -> bool {
    args.get("background").and_then(Value::as_bool) == Some(true)
}

/// The end of a background job's id, as its outcome names it
/// ([`super::outcome::short_job`]).
fn short_job(id: &str) -> String {
    super::outcome::short_job(id).to_string()
}

/// A background `shell` call's receipt (`{"job_id": …, "status":
/// "queued", …}`): `job <id's tail>`, and `waiting` when a limit holds it
/// back (its message says it has not started).
fn job_started(result: &str) -> Outcome {
    let Ok(receipt) = serde_json::from_str::<Value>(result) else {
        return Outcome::default();
    };
    let Some(job) = receipt.get("job_id").and_then(Value::as_str) else {
        return Outcome::default();
    };
    let waiting = receipt.get("queue").is_some();
    Outcome::said(if waiting {
        format!("job {}, waiting", short_job(job))
    } else {
        format!("job {}", short_job(job))
    })
}

/// `shell_job_status`'s answer (`job <id> running (…)`, `job <id>
/// completed …`) or `shell_job_cancel`'s (`{"status":
/// "cancellation_requested"}`): the status word.
fn job_status(result: &str) -> Outcome {
    if let Ok(answer) = serde_json::from_str::<Value>(result)
        && let Some(status) = answer.get("status").and_then(Value::as_str)
    {
        return Outcome::said(status.replace('_', " "));
    }
    let mut words = result.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("job"), Some(_), Some(status)) => Outcome::said(status),
        _ => Outcome::default(),
    }
}

fn shell_head(args: &Value) -> Head {
    let command = str_arg(args, "command").trim();
    let mut lines = command.lines();
    let first = lines.next().unwrap_or_default().trim().to_string();
    let rest = lines.count();
    let verb = if background(args) { "start" } else { "run" };
    let mut head = Head::new(verb, first, Cut::End);
    if rest > 0 {
        head.more = Some(format!(
            "(+{} {})",
            rest,
            if rest == 1 { "line" } else { "lines" }
        ));
    }
    head
}

/// `write_file`'s answer for a new file, `created <path> (N lines)`
/// (`src/tools/write.rs`): `new, N lines`. A replaced file's numbers are
/// its diff's.
fn write_outcome(result: &str) -> Outcome {
    let first = result.lines().next().unwrap_or_default();
    if !first.starts_with(answers::CREATED) {
        return Outcome::default();
    }
    let lines = first
        .rsplit_once(" (")
        .and_then(|(_, rest)| rest.strip_suffix(" lines)"))
        .and_then(|n| n.parse::<usize>().ok());
    match lines {
        Some(n) => Outcome::new_file(format!("new, {}", crate::text::count(n, "line"))),
        None => Outcome::new_file("new"),
    }
}

/// `read_file`'s numbered lines (`{number:>6}\t{line}`, `src/tools/read.rs`):
/// `N lines` from the start, else `lines A–B`, `(truncated)` when the file
/// was cut.
fn read_outcome(result: &str) -> Outcome {
    if result.starts_with(answers::EMPTY_FILE) {
        return Outcome::said("empty");
    }
    let numbers: Vec<usize> = result
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(n, _)| n.trim_start().parse().ok())
        .collect();
    let (Some(first), Some(last)) = (numbers.first(), numbers.last()) else {
        return Outcome::default();
    };
    let more = result.contains(answers::SHOWING_LINES);
    let mut text = if *first == 1 && !more {
        crate::text::count(numbers.len(), "line")
    } else {
        format!("lines {first}–{last}")
    };
    if result.contains(answers::FILE_TRUNCATED) {
        text.push_str(" (truncated)");
    }
    Outcome::said(text)
}

/// The engine's shell status line (meerkat-tools `ShellOutput::render_for_model`,
/// its first line): `exit code N (Xs)`, `timed out after Xs; …`, or
/// `terminated by a signal, …`. Exit 0 says nothing.
fn shell_outcome(result: &str) -> Outcome {
    let first = result.lines().next().unwrap_or_default();
    if let Some(rest) = first.strip_prefix("exit code ") {
        let code = rest.split_whitespace().next().unwrap_or_default();
        return match code.parse::<i32>() {
            Ok(0) | Err(_) => Outcome::default(),
            Ok(code) => Outcome::failure(format!("exit {code}")),
        };
    }
    if let Some(rest) = first.strip_prefix("timed out after ") {
        let secs = rest
            .split(['s', ';'])
            .next()
            .and_then(|s| s.parse::<f64>().ok());
        return Outcome::failure(match secs {
            Some(secs) => format!("timed out after {}", human_secs(secs)),
            None => "timed out".to_string(),
        });
    }
    if first.starts_with("terminated by a signal") {
        return Outcome::failure("killed by a signal");
    }
    Outcome::default()
}

/// The lines of a search's answer before its notes (`… [`, `[partial:`).
fn answer_lines(result: &str) -> impl Iterator<Item = &str> {
    result
        .lines()
        .take_while(|line| !line.starts_with(answers::NOTE) && !line.starts_with(answers::PARTIAL))
        .filter(|line| !line.is_empty())
}

/// Whether a search stopped early (`src/tools/scan.rs` `partial_note`).
fn stopped(result: &str) -> bool {
    result.contains(answers::PARTIAL) || result.contains(answers::STOPPED_BEFORE)
}

fn with_stop(text: String, result: &str) -> Outcome {
    if stopped(result) {
        Outcome::said(format!("{text} (stopped early)"))
    } else {
        Outcome::said(text)
    }
}

/// `grep`'s answer (`src/tools/grep.rs`): file paths (the default), per
/// file counts (`count`), or matching lines (`content`; counted only
/// without context lines, which look alike).
fn grep_outcome(args: &Value, result: &str) -> Outcome {
    if result.starts_with(answers::NO_MATCHES) {
        return with_stop("no matches".to_string(), result);
    }
    let lines: Vec<&str> = answer_lines(result).collect();
    let mode = args
        .get("output_mode")
        .and_then(Value::as_str)
        .unwrap_or("files_with_matches");
    let text = match mode {
        "files_with_matches" => crate::text::count(lines.len(), "file"),
        "count" => {
            let counts: Option<Vec<usize>> = lines
                .iter()
                .map(|line| line.rsplit_once(':').and_then(|(_, n)| n.parse().ok()))
                .collect();
            let Some(counts) = counts else {
                return Outcome::default();
            };
            format!(
                "{} in {}",
                matches(counts.iter().sum::<usize>()),
                crate::text::count(counts.len(), "file")
            )
        }
        "content" if args.get("context").and_then(Value::as_u64).unwrap_or(0) == 0 => {
            let files: std::collections::HashSet<&str> = lines
                .iter()
                .filter_map(|line| line.split_once(':').map(|(path, _)| path))
                .collect();
            format!(
                "{} in {}",
                matches(lines.len()),
                crate::text::count(files.len(), "file")
            )
        }
        _ => return Outcome::default(),
    };
    with_stop(text, result)
}

/// `1 match`, `3 matches`.
fn matches(n: usize) -> String {
    if n == 1 {
        "1 match".to_string()
    } else {
        format!("{n} matches")
    }
}

/// `glob`'s answer (`src/tools/glob.rs`): one path a line, and the total
/// when it was cut (`showing N of T matches`).
fn glob_outcome(result: &str) -> Outcome {
    if result.starts_with(answers::NO_FILES) {
        return with_stop("no files".to_string(), result);
    }
    let shown = answer_lines(result).count();
    // The total from the truncation note's own line (`… showing N of T
    // matches; …`), never from a path that holds `of `.
    let total = result
        .lines()
        .find_map(|line| line.split_once(answers::RESULTS_TRUNCATED))
        .and_then(|(_, note)| note.split_once(" of "))
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(shown);
    with_stop(crate::text::count(total, "file"), result)
}

/// The number of entries of a structured result: a JSON array, or an
/// object's one array field.
fn json_count(result: &str) -> Option<usize> {
    let value: Value = serde_json::from_str(result.trim()).ok()?;
    match value {
        Value::Array(items) => Some(items.len()),
        Value::Object(map) => {
            let mut arrays = map.values().filter_map(Value::as_array);
            let first = arrays.next()?;
            arrays.next().is_none().then_some(first.len())
        }
        _ => None,
    }
}

/// A `send_message`'s recipient as its line, header and note name it: the
/// peer's name when known, else its id.
pub(super) fn recipient(args: &Value) -> &str {
    args.get("display_name")
        .and_then(Value::as_str)
        .or_else(|| args.get("peer_id").and_then(Value::as_str))
        .unwrap_or("?")
}

/// A call's head, from its row, else `<tool>: <first string argument>`.
/// A helper's call keeps its `tag` in front (`[scout] read a.rs`).
#[must_use]
pub fn head(tool: &str, tag: Option<&str>, args: &Value, paths: &PathView) -> Head {
    let mut head = RULES
        .iter()
        .find(|rule| rule.tools.contains(&tool))
        .map_or_else(
            || {
                Head::new(
                    format!("{tool}:"),
                    first_string(args).unwrap_or_default(),
                    Cut::End,
                )
            },
            |rule| (rule.head)(tool, args, paths),
        );
    if head.verb.ends_with(':') && head.object.is_empty() {
        head.verb.pop();
    }
    if let Some(tag) = tag.filter(|tag| !tag.is_empty()) {
        head.verb = format!("{tag} {}", head.verb);
    }
    head
}

/// A finished call's outcome from its whole result text.
#[must_use]
pub fn outcome(tool: &str, args: &Value, result: &str) -> Outcome {
    RULES
        .iter()
        .find(|rule| rule.tools.contains(&tool))
        .map_or_else(Outcome::default, |rule| (rule.outcome)(tool, args, result))
}

/// A denial in a few words, from the gate's message
/// (`crate::approval::DenyReason`): `blocked by the classifier (R1)`,
/// `denied by you`, `denied by rule <id>`, `plan mode`; else the
/// message's first words.
#[must_use]
pub fn denial(reason: &str) -> String {
    use crate::approval::{
        CLASSIFIER_SOURCE, FIXED_POLICY_DENIAL, HUMAN_COMMENT_DENIAL, HUMAN_DENIAL,
        REVIEW_INCOMPLETE, STOPPED_DENIAL, TIMED_OUT_DENIAL, UNAVAILABLE_DENIAL, USER_RULE_DENIAL,
    };
    if reason.contains(CLASSIFIER_SOURCE) {
        // The rule as the gate's notice names it (`[R1]`) or as the
        // tool's own result does (`(rule R1)`).
        let named = |open: &str, close: char| {
            reason
                .split(open)
                .nth(1)
                .and_then(|rest| rest.split(close).next())
                .filter(|rule| !rule.is_empty() && rule.len() <= 16 && !rule.contains(' '))
        };
        let rule = named("[", ']').or_else(|| named("(rule ", ')'));
        return match rule {
            Some(rule) => format!("blocked by the classifier ({rule})"),
            None => "blocked by the classifier".to_string(),
        };
    }
    if let Some(rest) = reason.split(USER_RULE_DENIAL).nth(1) {
        let id = rest.split_whitespace().next().unwrap_or_default();
        return format!("denied by rule {id}");
    }
    // The gate's own openings (`crate::approval::DenyReason`'s words);
    // the shorter needles after them are kept for a stored conversation's
    // results, which earlier builds worded.
    let table: [(&str, &str); 13] = [
        (HUMAN_COMMENT_DENIAL, "denied by you"),
        (HUMAN_DENIAL, "denied by you"),
        (STOPPED_DENIAL, "stopped by you"),
        ("plan mode", "plan mode"),
        (REVIEW_INCOMPLETE, "review not completed"),
        (UNAVAILABLE_DENIAL, "classifier unavailable"),
        (TIMED_OUT_DENIAL, "no answer in time"),
        (FIXED_POLICY_DENIAL, "fixed policy"),
        ("denied by the user", "denied by you"),
        ("the user denied this action", "denied by you"),
        ("safety classifier is unavailable", "classifier unavailable"),
        ("fixed policy", "fixed policy"),
        ("no client", "no one to ask"),
    ];
    if let Some((_, short)) = table.iter().find(|(needle, _)| reason.contains(needle)) {
        return (*short).to_string();
    }
    let reason = reason
        .trim_start_matches("Tool call denied")
        .trim_start_matches([':', ' ']);
    one_line(reason.lines().next().unwrap_or_default())
}

/// The most columns a failed call's reason takes on its line: the rest
/// is in its expansion, and the line keeps room for what was called.
const REASON_COLUMNS: usize = 72;

/// A failed call's reason in a few words: the message of a structured
/// error (`{"data": {"code", "message"}, "error", "message"}`, the form
/// the engine gives a refused call), a gate's block as [`denial`] words
/// it, else the first line of the result; cut to [`REASON_COLUMNS`].
#[must_use]
pub fn failure_reason(result: &str) -> Option<String> {
    let structured = serde_json::from_str::<Value>(result.trim())
        .ok()
        .and_then(|value| {
            let data = value.get("data");
            let code = data
                .and_then(|data| data.get("code"))
                .and_then(Value::as_str);
            let message = data
                .and_then(|data| data.get("message"))
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)?;
            Some(if code == Some("auto_mode") {
                denial(message)
            } else {
                one_line(message)
            })
        });
    let reason = structured.or_else(|| {
        result
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(one_line)
    })?;
    Some(truncate_to_width(&reason, REASON_COLUMNS))
}

/// `secs` in human units: `1.2s`, `48s`, `3m 2s`, `1h 5m`.
#[must_use]
pub fn human_secs(secs: f64) -> String {
    if secs < 10.0 {
        let shown = format!("{secs:.1}");
        return format!("{}s", shown.strip_suffix(".0").unwrap_or(&shown));
    }
    let whole = secs.round() as u64;
    match whole {
        0..60 => format!("{whole}s"),
        60..3_600 => {
            let (m, s) = (whole / 60, whole % 60);
            if s == 0 {
                format!("{m}m")
            } else {
                format!("{m}m {s}s")
            }
        }
        _ => format!("{}h {}m", whole / 3_600, whole % 3_600 / 60),
    }
}

/// A call's time as its line shows it: nothing under a second.
#[must_use]
pub fn time(ms: u64) -> Option<String> {
    (ms >= 1_000).then(|| human_secs(ms as f64 / 1_000.0))
}

/// How a line's state reads (its marker and colour).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// `○`: asked for, not started.
    Requested,
    /// `◐`: running.
    Running,
    /// `✓`: done.
    Done,
    /// `✗`: failed.
    Failed,
    /// `⊘`: denied.
    Denied,
}

impl Mark {
    /// The marker glyph.
    #[must_use]
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Requested => "○",
            Self::Running => "◐",
            Self::Done => "✓",
            Self::Failed => "✗",
            Self::Denied => "⊘",
        }
    }
}

/// A tool block's line, before it is fitted to a width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parts {
    pub mark: Mark,
    /// Verb and object.
    pub head: Head,
    /// The outcome (or the failure's or denial's reason).
    pub outcome: Option<String>,
    /// The time (`1.2s`), or the running clock.
    pub time: Option<String>,
}

impl Parts {
    /// The parts of a tool block's line: its state, `head`, `outcome`, the
    /// clock of a running call (`ticked` seconds) and the numbers of its
    /// `diff` (an edit's or a replaced file's `+A −R`).
    #[must_use]
    pub fn of(
        head: &Head,
        state: &super::ToolState,
        outcome: &Outcome,
        ticked: u64,
        diff: Option<&super::DiffView>,
    ) -> Self {
        use super::ToolState;
        // A replaced file's or an edit's numbers are its diff's; a new
        // file's are its own answer's.
        let numbers = match (&outcome.text, diff) {
            (Some(text), _) if outcome.new_file => Some(text.clone()),
            (_, Some(d)) => Some(format!("+{} −{}", d.added, d.removed)),
            (text, None) => text.clone(),
        };
        let (mark, outcome, time) = match state {
            ToolState::Requested => (Mark::Requested, None, None),
            ToolState::Running { .. } => (
                Mark::Running,
                None,
                (ticked >= 1).then(|| human_secs(ticked as f64)),
            ),
            ToolState::Done {
                is_error,
                duration_ms,
            } => (
                if *is_error || outcome.failed {
                    Mark::Failed
                } else {
                    Mark::Done
                },
                numbers,
                time(*duration_ms),
            ),
            ToolState::Denied { reason } => (Mark::Denied, Some(denial(reason)), None),
        };
        Self {
            mark,
            head: head.clone(),
            outcome,
            time,
        }
    }

    /// What follows the head: `  outcome · time`.
    #[must_use]
    pub fn tail(&self) -> String {
        match (&self.outcome, &self.time) {
            (Some(outcome), Some(time)) => format!("  {outcome} · {time}"),
            (Some(outcome), None) => format!("  {outcome}"),
            (None, Some(time)) => format!("  {time}"),
            (None, None) => String::new(),
        }
    }

    /// The whole line, unshortened (`/export`, the dialog).
    #[must_use]
    pub fn text(&self) -> String {
        format!("{} {}{}", self.mark.glyph(), self.head.text(), self.tail())
    }
}

/// A call's arguments as its expansion shows them: a shell command's
/// whole text as written, else the arguments pretty-printed; `None` for
/// none.
#[must_use]
pub fn expanded_args(tool: &str, args: &Value) -> Option<String> {
    if tool == "shell"
        && let Some(command) = args.get("command").and_then(Value::as_str)
    {
        return Some(command.trim_end().to_string());
    }
    let empty = args.as_object().is_some_and(serde_json::Map::is_empty) || args.is_null();
    (!empty).then(|| serde_json::to_string_pretty(args).unwrap_or_default())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// A refused call's structured error reads as a few words, not as its
    /// JSON: a gate's block names the rule, another error gives its
    /// message, plain text its first line, each cut to leave the line room.
    #[test]
    fn a_failed_call_s_reason_is_a_few_words() {
        let blocked = r#"{"data":{"code":"auto_mode","message":"Blocked by auto-mode safety policy: the safety classifier blocked it: Not covered by what the user asked for in this session; ask the user to confirm before doing it. (rule R3). Do not work around this block: do not try to reach the same effect another way."},"error":"execution_failed","message":"Tool execution failed"}"#;
        assert_eq!(
            failure_reason(blocked).as_deref(),
            Some("blocked by the classifier (R3)")
        );
        let other = r#"{"data":{"agent_build_failure_cause":"LlmIdentityUnresolvable"},"error":"execution_failed","message":"Tool execution failed: tool 'delegate' failed: session error: connection target resolution failed for the binding that was named in this call"}"#;
        let reason = failure_reason(other).unwrap();
        assert!(
            reason.starts_with("Tool execution failed: tool 'delegate' failed"),
            "{reason}"
        );
        assert!(
            reason.ends_with('…') && display_width(&reason) <= REASON_COLUMNS,
            "{reason}"
        );
        assert_eq!(
            failure_reason("\n  no such file: x.rs\nmore").as_deref(),
            Some("no such file: x.rs")
        );
        assert_eq!(failure_reason("  \n"), None);
    }
    use serde_json::json;

    fn line(name: &str, args: Value) -> String {
        head(name, None, &args, &PathView::default()).text()
    }

    /// A background job's start, its controls and their answers: the job
    /// named by its id's end, as its outcome names it.
    #[test]
    fn a_background_job_s_lines_name_the_job() {
        let args = json!({"command": "npm run dev", "background": true});
        assert_eq!(line("shell", args.clone()), "start npm run dev");
        let receipt = r#"{"awaitable":true,"job_id":"job_01a2-ec0d4d690cd3","message":"Durable shell job submitted with ID: job_01a2-ec0d4d690cd3","restart_class":"non_resumable","status":"queued"}"#;
        assert_eq!(
            outcome("shell", &args, receipt).text.as_deref(),
            Some("job 690cd3")
        );
        let held = r#"{"job_id":"job_01a2-ec0d4d690cd3","queue":{},"status":"queued"}"#;
        assert_eq!(
            outcome("shell", &args, held).text.as_deref(),
            Some("job 690cd3, waiting")
        );
        let id = json!({"job_id": "job_01a2-ec0d4d690cd3"});
        assert_eq!(line("shell_job_cancel", id.clone()), "cancel job 690cd3");
        assert_eq!(line("shell_job_status", id.clone()), "job 690cd3");
        assert_eq!(
            outcome(
                "shell_job_cancel",
                &id,
                r#"{"job_id":"j","status":"cancellation_requested"}"#
            )
            .text
            .as_deref(),
            Some("cancellation requested")
        );
        assert_eq!(
            outcome(
                "shell_job_status",
                &id,
                "job j running (started at unix time 1)"
            )
            .text
            .as_deref(),
            Some("running")
        );
        assert_eq!(line("shell_jobs", json!({})), "background jobs");
    }

    #[test]
    fn each_tool_has_its_verb_and_object() {
        assert_eq!(
            line("read_file", json!({"path": "src/a.rs"})),
            "read src/a.rs"
        );
        assert_eq!(
            line("edit_file", json!({"path": "a.rs", "old_string": "x"})),
            "edit a.rs"
        );
        assert_eq!(line("write_file", json!({"path": "b.rs"})), "write b.rs");
        assert_eq!(
            line("shell", json!({"command": "cargo build"})),
            "run cargo build"
        );
        assert_eq!(
            line(
                "shell",
                json!({"command": "set -e\ncargo build\ncargo test"})
            ),
            "run set -e (+2 lines)"
        );
        assert_eq!(
            line("grep", json!({"pattern": "fn main", "glob": "*.rs"})),
            "search \"fn main\" in *.rs"
        );
        assert_eq!(
            line("glob", json!({"pattern": "**/*.toml"})),
            "find **/*.toml"
        );
        assert_eq!(
            line("assign", json!({"name": "scout", "task": "find\n the bug"})),
            "assign scout: find the bug"
        );
        assert_eq!(
            line(
                "assign",
                json!({"name": "kid", "task": "try it", "context": "fork"})
            ),
            "fork kid: try it"
        );
        assert_eq!(
            line(
                "assign",
                json!({"name": "w", "task": "run", "keep": true, "context": "fresh"})
            ),
            "assign (kept) w: run"
        );
        assert_eq!(
            line("fork_off", json!({"member_id": "kid", "task": "try it"})),
            "fork kid: try it"
        );
        assert_eq!(
            line(
                "spawn_many_members",
                json!({"specs": [{"member_id": "a"}, {"member_id": "b"}]})
            ),
            "spawn a, b"
        );
        assert_eq!(
            line(
                "send_message",
                json!({"peer_id": "p1", "display_name": "main-ab12", "body": "hi\nthere"})
            ),
            "message → main-ab12: hi there"
        );
        assert_eq!(
            line("task_create", json!({"subject": "Fix it"})),
            "task + Fix it"
        );
        assert_eq!(
            line("task_update", json!({"id": "t1", "status": "completed"})),
            "task ✓ t1"
        );
        assert_eq!(line("note_save", json!({"name": "style"})), "note style");
        assert_eq!(line("skill_read", json!({})), "skills");
        assert_eq!(
            line("web_fetch", json!({"url": "https://docs.rs/serde"})),
            "fetch https://docs.rs/serde"
        );
        assert_eq!(
            line("tool_search", json!({"query": "mob"})),
            "tools \"mob\""
        );
        assert_eq!(
            line("watch_paths", json!({"patterns": ["src/**", "*.md"]})),
            "watch src/** *.md"
        );
        assert_eq!(
            line("meerkat_schedule_create", json!({"name": "nightly"})),
            "schedule nightly"
        );
        assert_eq!(
            line("member_status", json!({"member_id": "scout"})),
            "status scout"
        );
        // No row: the tool's name and its first string argument.
        assert_eq!(
            line("mcp_fetch", json!({"url": "https://example.com", "n": 3})),
            "mcp_fetch: https://example.com"
        );
        assert_eq!(line("mcp_ping", json!({})), "mcp_ping");
        // A helper's call keeps its tag.
        assert_eq!(
            head(
                "read_file",
                Some("[scout · m]"),
                &json!({"path": "a"}),
                &PathView::default()
            )
            .text(),
            "[scout · m] read a"
        );
    }

    #[test]
    fn paths_are_relative_to_the_project_or_home() {
        let paths = PathView {
            root: Some("/w/proj".into()),
            home: Some("/home/u".into()),
        };
        assert_eq!(paths.show("/w/proj/src/a.rs"), "src/a.rs");
        assert_eq!(paths.show("/w/proj"), ".");
        assert_eq!(paths.show("/home/u/notes.md"), "~/notes.md");
        assert_eq!(paths.show("/etc/hosts"), "/etc/hosts");
        assert_eq!(paths.show("src/b.rs"), "src/b.rs");
    }

    #[test]
    fn the_object_is_shortened_and_the_rest_kept() {
        let path = Head::new(
            "read",
            "src/very/deep/directory/tree/file_name.rs",
            Cut::Middle,
        );
        let fit = path.fit(24);
        assert!(display_width(&fit) <= 24, "{fit}");
        assert!(fit.starts_with("read src/"), "{fit}");
        assert!(fit.ends_with("file_name.rs"), "{fit}");
        assert!(fit.contains('…'), "{fit}");
        let mut command = Head::new("run", "cargo test --all-features --workspace", Cut::End);
        command.more = Some("(+2 lines)".into());
        let fit = command.fit(24);
        assert!(display_width(&fit) <= 24, "{fit}");
        assert!(fit.starts_with("run cargo"), "{fit}");
        assert!(fit.ends_with("… (+2 lines)"), "{fit}");
    }

    #[test]
    fn outcomes_come_from_the_tools_own_answers() {
        let o = |name: &str, args: Value, result: &str| outcome(name, &args, result).text;
        assert_eq!(
            o("read_file", json!({}), "     1\ta\n     2\tb\n"),
            Some("2 lines".into())
        );
        assert_eq!(
            o(
                "read_file",
                json!({}),
                "    10\ta\n    11\tb\n… [showing lines 10-11 of 40; use offset=12 to continue]\n"
            ),
            Some("lines 10–11".into())
        );
        assert_eq!(
            o("write_file", json!({}), "created src/x.rs (12 lines)"),
            Some("new, 12 lines".into())
        );
        assert_eq!(o("write_file", json!({}), "updated src/x.rs (+1 -1)"), None);
        assert_eq!(o("shell", json!({}), "exit code 0 (0.1s)\nok"), None);
        let failed = outcome("shell", &json!({}), "exit code 101 (3.0s)\nerror");
        assert_eq!(failed.text.as_deref(), Some("exit 101"));
        assert!(failed.failed);
        // `web_fetch`: the status and the type from its first line.
        assert_eq!(
            o(
                "web_fetch",
                json!({}),
                "https://docs.rs/ — 200 OK, text/html (converted to Markdown)\n[untrusted]"
            ),
            Some("200 OK, text/html".into())
        );
        let missing = outcome(
            "web_fetch",
            &json!({}),
            "https://docs.rs/x — 404 Not Found, text/plain\n",
        );
        assert_eq!(missing.text.as_deref(), Some("404 Not Found, text/plain"));
        assert!(missing.failed);
        assert_eq!(
            o(
                "web_fetch",
                json!({}),
                "https://a.example/ — 302 Found, redirect to another host, not followed: https://b.example/\n"
            ),
            Some("302 Found, not followed: another host".into())
        );
        assert_eq!(
            outcome(
                "web_fetch",
                &json!({}),
                "https://a.example/i.png — 200 OK, image/png, 8 bytes: web_fetch returns text only"
            )
            .text
            .as_deref(),
            Some("200 OK, image/png, 8 bytes")
        );
        assert_eq!(
            o(
                "shell",
                json!({}),
                "timed out after 600.0s; the process was terminated"
            ),
            Some("timed out after 10m".into())
        );
        assert_eq!(
            o("grep", json!({"pattern": "x"}), "a.rs\nb.rs\n"),
            Some("2 files".into())
        );
        assert_eq!(
            o(
                "grep",
                json!({"pattern": "x", "output_mode": "count"}),
                "a.rs:3\nb.rs:1\n"
            ),
            Some("4 matches in 2 files".into())
        );
        assert_eq!(
            o(
                "grep",
                json!({"pattern": "x", "output_mode": "content"}),
                "a.rs:3:x\na.rs:9:x\n"
            ),
            Some("2 matches in 1 file".into())
        );
        assert_eq!(
            o(
                "grep",
                json!({"pattern": "x", "output_mode": "content", "context": 2}),
                "a.rs:3:x\n"
            ),
            None,
            "context lines look like matches: no number"
        );
        assert_eq!(
            o("grep", json!({"pattern": "x"}), "No matches for `x`\n"),
            Some("no matches".into())
        );
        assert_eq!(
            o(
                "glob",
                json!({}),
                "a\nb\n[partial: the search stopped after 10.0 s and 5 entries examined, because x.]\n"
            ),
            Some("2 files (stopped early)".into())
        );
        assert_eq!(
            o(
                "glob",
                json!({}),
                "a\nb\n… [results truncated: showing 2 of 340 matches; use a narrower pattern or path]\n"
            ),
            Some("340 files".into())
        );
        assert_eq!(
            o("task_list", json!({}), "[{\"id\":1},{\"id\":2}]"),
            Some("2".into())
        );
        assert_eq!(o("note_forget", json!({}), "ok"), Some("removed".into()));
    }

    /// Each of the gate's denials, as the agent's tool result words it,
    /// reads back as its few words: the openings are the gate's own
    /// constants.
    #[test]
    fn every_denial_of_the_gate_reads_as_its_few_words() {
        use crate::approval::rules::{RuleId, RuleKind};
        use crate::approval::{DenyReason, deny_message};
        let cases = [
            (
                DenyReason::UserRule {
                    id: RuleId {
                        kind: RuleKind::Deny,
                        serial: 3,
                    },
                    rule: "shell rm*".into(),
                },
                "denied by rule deny#3",
            ),
            (
                DenyReason::Sealed {
                    detail: "`.git/` is sealed".into(),
                },
                "fixed policy",
            ),
            (
                DenyReason::Classifier {
                    rule: Some("R1".into()),
                    explanation: "force push".into(),
                    annotation: None,
                    hint: None,
                },
                "blocked by the classifier (R1)",
            ),
            (DenyReason::Human { comment: None }, "denied by you"),
            (
                DenyReason::Human {
                    comment: Some("use the branch".into()),
                },
                "denied by you",
            ),
            (DenyReason::Stopped, "stopped by you"),
            (DenyReason::PlanMode, "plan mode"),
            (
                DenyReason::PlanReview {
                    reason: "it writes out.txt".into(),
                },
                "plan mode",
            ),
            (
                DenyReason::PlanOther(Box::new(DenyReason::Classifier {
                    rule: Some("D5".into()),
                    explanation: "it sends data out".into(),
                    annotation: None,
                    hint: None,
                })),
                "blocked by the classifier (D5)",
            ),
            (
                DenyReason::ClassifierUnavailable("no client for m".into()),
                "classifier unavailable",
            ),
            (
                DenyReason::ReviewIncomplete("timed out".into()),
                "review not completed",
            ),
            (DenyReason::EscalationTimedOut, "no answer in time"),
        ];
        for (reason, short) in cases {
            assert_eq!(denial(&deny_message(&reason)), short, "{reason:?}");
        }
    }

    #[test]
    fn denials_and_times_in_few_words() {
        assert_eq!(
            denial(
                "Tool call denied (auto_mode): Blocked by auto-mode safety policy: the safety classifier blocked it: force push [R1]. Do not"
            ),
            "blocked by the classifier (R1)"
        );
        assert_eq!(
            denial(
                "Blocked by auto-mode safety policy: denied by the user's deny rule u3 (`shell rm`); only"
            ),
            "denied by rule u3"
        );
        assert_eq!(
            denial("Blocked: the user denied this action in the approval dialog"),
            "denied by you"
        );
        assert_eq!(denial(crate::approval::PLAN_MODE_DENIAL), "plan mode");
        assert_eq!(time(999), None);
        assert_eq!(time(1_200).as_deref(), Some("1.2s"));
        assert_eq!(time(48_000).as_deref(), Some("48s"));
        assert_eq!(time(182_000).as_deref(), Some("3m 2s"));
    }
}
