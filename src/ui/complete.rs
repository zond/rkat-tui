//! The completion menu above the input: `/` commands while the first word of
//! a one-line input is a slash command, `@` workspace paths while the cursor
//! ends a word that starts with `@`.
//!
//! The menu is a pure function of the input text and cursor
//! ([`word_at`] finds the word it completes, [`candidates`] what it offers);
//! the app keeps the open menu, its highlighted row and the word Esc closed
//! it for.

use super::commands;
use crate::bootstrap::skills::CallableSkill;
use crate::mentions::{self, PathEntry};

/// Rows the menu shows at most (a longer list scrolls with the highlight).
pub const MAX_ROWS: usize = 8;

/// What a menu completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// A slash command (the first word of a one-line input).
    Command,
    /// A workspace path after `@`.
    Path,
    /// The argument of the command named (`/theme`'s theme, `/model`'s
    /// and `/auto model`'s endpoint).
    Argument(&'static str),
}

/// The word under the cursor a menu completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub kind: CompletionKind,
    /// Input line.
    pub row: usize,
    /// Char column of its first char (the `/` or `@`).
    pub start: usize,
    /// Char column just past it.
    pub end: usize,
    /// The word without its leading `/` or `@`.
    pub text: String,
}

/// One menu row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The text that replaces the word (its `/` or `@` included).
    pub insert: String,
    /// The row's left part (`/name usage`).
    pub label: String,
    /// The row's dim right part (the summary).
    pub detail: String,
    /// Completing it keeps the menu open, for what is below it (a
    /// directory: no space follows it).
    pub keep_open: bool,
}

/// An open menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    /// The word it completes.
    pub word: Word,
    /// Its rows (never empty).
    pub items: Vec<Candidate>,
    /// The highlighted row.
    pub selected: usize,
}

impl Menu {
    /// A menu over `items` for `word`, or `None` when nothing matches.
    #[must_use]
    pub fn open(word: Word, items: Vec<Candidate>) -> Option<Self> {
        (!items.is_empty()).then_some(Self {
            word,
            items,
            selected: 0,
        })
    }

    /// Move the highlight down (`forward`) or up, wrapping around.
    pub fn step(&mut self, forward: bool) {
        let len = self.items.len().max(1);
        self.selected = if forward {
            (self.selected + 1) % len
        } else {
            (self.selected + len - 1) % len
        };
    }

    /// The highlighted row.
    #[must_use]
    pub fn current(&self) -> Option<&Candidate> {
        self.items.get(self.selected)
    }

    /// Whether the typed word is complete already, so Enter sends instead
    /// of completing: it names a command exactly, or it is the highlighted
    /// file's path.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        match self.word.kind {
            CompletionKind::Command => {
                commands::spec(&self.word.text).is_some()
                    || self
                        .items
                        .iter()
                        .any(|item| item.insert.strip_prefix('/') == Some(self.word.text.as_str()))
            }
            CompletionKind::Path => self.current().is_some_and(|item| {
                !item.keep_open && item.insert.strip_prefix('@') == Some(self.word.text.as_str())
            }),
            CompletionKind::Argument(_) => {
                self.items.iter().any(|item| item.insert == self.word.text)
            }
        }
    }

    /// The first row drawn and how many rows are drawn: up to [`MAX_ROWS`],
    /// scrolled so the highlight stays visible.
    #[must_use]
    pub fn window(&self) -> (usize, usize) {
        let shown = self.items.len().min(MAX_ROWS);
        let first = self
            .selected
            .saturating_sub(shown.saturating_sub(1))
            .min(self.items.len() - shown);
        (first, shown)
    }
}

/// The word under the cursor that a menu would complete: the first word of
/// a one-line input that starts with `/` (not `//`), while the cursor is in
/// it; else a word that starts with `@` and ends at the cursor (anywhere in
/// the input; `a@b` is not one).
#[must_use]
pub fn word_at(lines: &[String], cursor: (usize, usize)) -> Option<Word> {
    command_word(lines, cursor)
        .or_else(|| mention_word(lines, cursor))
        .or_else(|| argument_word(lines, cursor))
}

/// The commands whose argument completes: their name, and the words
/// that may come between the name and the argument.
const ARGUMENT_COMMANDS: [(&str, &[&str]); 6] = [
    ("theme", &["--user", "--global"]),
    ("sidebar", &[]),
    ("copy", &[]),
    ("model", &[]),
    ("auto", &["model", "--user", "--global"]),
    ("open", &[]),
];

/// The command whose argument is a workspace path, completed from the
/// `@` menu's index ([`path_candidates`]).
pub const PATH_ARGUMENT: &str = "open";

/// Whether a menu for `kind` completes workspace paths (an `@` word, or
/// `/open`'s argument).
#[must_use]
pub fn wants_paths(kind: CompletionKind) -> bool {
    matches!(
        kind,
        CompletionKind::Path | CompletionKind::Argument(PATH_ARGUMENT)
    )
}

/// The rows `/open`'s argument `text` completes to: the `@` menu's
/// matches in `paths`, without the `@` (a directory keeps the menu open).
#[must_use]
pub fn path_candidates(paths: &[PathEntry], text: &str) -> Vec<Candidate> {
    mentions::match_paths(paths, text, MAX_ROWS)
        .into_iter()
        .map(|entry| Candidate {
            insert: entry.path.clone(),
            label: entry.path.clone(),
            detail: String::new(),
            keep_open: entry.is_dir(),
        })
        .collect()
}

/// The argument of a `/theme`, `/model` or `/auto model` line the cursor
/// ends: a one-line input, the command's name, its flags, then the word
/// up to the cursor (with nothing after the cursor on the line).
fn argument_word(lines: &[String], (row, col): (usize, usize)) -> Option<Word> {
    let [line] = lines else {
        return None;
    };
    let chars: Vec<char> = line.chars().collect();
    if row != 0 || col != chars.len() {
        return None;
    }
    let body = line.strip_prefix('/')?;
    let mut words = body.split_whitespace();
    let name = words.next()?;
    let spec = commands::spec(name)?;
    let (command, between) = ARGUMENT_COMMANDS
        .iter()
        .find(|(command, _)| *command == spec.name)?;
    // Nothing typed of the argument yet opens no menu: Enter on `/model `
    // still runs the command.
    if chars.last().is_none_or(|c| c.is_whitespace()) {
        return None;
    }
    let mut rest: Vec<&str> = words.collect();
    let text = rest.pop()?.to_string();
    // `/auto` completes only after `model`.
    if *command == "auto" && rest.first() != Some(&"model") {
        return None;
    }
    if !rest.iter().all(|word| between.contains(word)) {
        return None;
    }
    let start = col - text.chars().count();
    Some(Word {
        kind: CompletionKind::Argument(command),
        row,
        start,
        end: col,
        text,
    })
}

/// The rows the argument `text` of `command` completes to: a theme's
/// name, or an endpoint's `name:` of `endpoints` (the daemon's) and
/// `/model`'s `refresh`.
#[must_use]
pub fn argument_candidates(command: &str, text: &str, endpoints: &[String]) -> Vec<Candidate> {
    match command {
        "theme" => crate::ui::theme::ThemeName::ALL
            .into_iter()
            .filter(|name| name.as_str().starts_with(text))
            .map(|name| Candidate {
                insert: name.as_str().to_string(),
                label: name.as_str().to_string(),
                detail: crate::ui::theme::about(name).to_string(),
                keep_open: false,
            })
            .collect(),
        "sidebar" | "copy" => match command {
            "sidebar" => &[("on", "show the side pane"), ("off", "hide the side pane")][..],
            _ => &[(
                "code",
                "the last (or Nth last) code block, without its fences",
            )][..],
        }
        .iter()
        .filter(|(word, _)| word.starts_with(text))
        .map(|(word, detail)| Candidate {
            insert: word.to_string(),
            label: word.to_string(),
            detail: detail.to_string(),
            keep_open: false,
        })
        .collect(),
        "model" | "auto" if !text.contains(':') => {
            let mut rows: Vec<Candidate> = endpoints
                .iter()
                .filter(|name| name.starts_with(text))
                .map(|name| Candidate {
                    insert: format!("{name}:"),
                    label: format!("{name}:"),
                    detail: "an endpoint of the daemon's; type the model after it".to_string(),
                    keep_open: true,
                })
                .collect();
            if command == "model" && "refresh".starts_with(text) && !text.is_empty() {
                rows.push(Candidate {
                    insert: "refresh".to_string(),
                    label: "refresh".to_string(),
                    detail: "fetch the model lists again".to_string(),
                    keep_open: false,
                });
            }
            rows
        }
        _ => Vec::new(),
    }
}

fn mention_word(lines: &[String], (row, col): (usize, usize)) -> Option<Word> {
    let chars: Vec<char> = lines.get(row)?.chars().collect();
    if chars.get(col).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let before = chars.get(..col)?;
    let start = before
        .iter()
        .rposition(|c| c.is_whitespace())
        .map_or(0, |i| i + 1);
    (before.get(start) == Some(&'@')).then(|| Word {
        kind: CompletionKind::Path,
        row,
        start,
        end: col,
        text: before.get(start + 1..).unwrap_or_default().iter().collect(),
    })
}

fn command_word(lines: &[String], cursor: (usize, usize)) -> Option<Word> {
    let (row, col) = cursor;
    let [line] = lines else {
        return None;
    };
    let body = line.strip_prefix('/')?;
    if body.starts_with('/') {
        return None;
    }
    let len = 1 + body.chars().take_while(|c| !c.is_whitespace()).count();
    (row == 0 && col <= len).then(|| Word {
        kind: CompletionKind::Command,
        row,
        start: 0,
        end: len,
        text: line.chars().skip(1).take(len - 1).collect(),
    })
}

/// The prefix of a skill row's description.
pub const SKILL_MARK: &str = "skill: ";

/// The rows the skills `skills` (the order the first of a name wins) add
/// after the built-in commands for the prefix `prefix`: each name once,
/// the first skill of it, never one a built-in command has, nor one only
/// the agent may start (`user-invocable: false`); `argument-hint` after
/// the name.
fn skill_rows(prefix: &str, skills: &[CallableSkill]) -> Vec<Candidate> {
    let prefix = prefix.to_lowercase();
    let mut seen: Vec<&str> = Vec::new();
    let mut rows = Vec::new();
    for skill in skills {
        if seen.contains(&skill.name.as_str()) {
            continue;
        }
        seen.push(&skill.name);
        if !skill.invocation.user
            || !skill.name.starts_with(&prefix)
            || commands::spec(&skill.name).is_some()
        {
            continue;
        }
        rows.push(Candidate {
            insert: format!("/{}", skill.name),
            label: match &skill.invocation.argument_hint {
                Some(hint) => format!("/{} {hint}", skill.name),
                None => format!("/{}", skill.name),
            },
            detail: format!(
                "{SKILL_MARK}{}",
                crate::text::truncate_chars(&crate::text::one_line(&skill.description), 200)
            ),
            keep_open: false,
        });
    }
    rows
}

/// The rows a menu offers for `word`; `paths` is the workspace index (see
/// [`mentions::workspace_paths`]) a path word is matched against, `skills`
/// the skills a slash call can name (offered after the commands).
#[must_use]
pub fn candidates(word: &Word, paths: &[PathEntry], skills: &[CallableSkill]) -> Vec<Candidate> {
    match word.kind {
        CompletionKind::Path => mentions::match_paths(paths, &word.text, MAX_ROWS)
            .into_iter()
            .map(|entry| Candidate {
                insert: format!("@{}", entry.path),
                label: entry.path.clone(),
                detail: String::new(),
                keep_open: entry.is_dir(),
            })
            .collect(),
        CompletionKind::Command => commands::completions(&word.text)
            .map(|(spec, name)| Candidate {
                insert: format!("/{name}"),
                label: if spec.usage.is_empty() {
                    format!("/{name}")
                } else {
                    format!("/{name} {}", spec.usage)
                },
                detail: spec.summary.to_string(),
                keep_open: false,
            })
            .chain(skill_rows(&word.text, skills))
            .collect(),
        // The caller completes an argument ([`argument_candidates`]).
        CompletionKind::Argument(_) => Vec::new(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn line(s: &str) -> Vec<String> {
        vec![s.to_string()]
    }

    /// The argument of `/theme`, `/model` and `/auto model` completes
    /// once a character of it is typed, at the end of the line: a theme's
    /// name, an endpoint of the daemon's (`name:`, the menu kept open for
    /// the model), `/model`'s `refresh`. Nothing else completes there.
    #[test]
    fn an_argument_completes_with_the_themes_or_the_daemons_endpoints() {
        let endpoints = ["gateway".to_string(), "gemini".to_string()];
        let rows = |input: &str| -> Vec<String> {
            let chars = input.chars().count();
            match word_at(&line(input), (0, chars)) {
                Some(Word {
                    kind: CompletionKind::Argument(command),
                    text,
                    ..
                }) => argument_candidates(command, &text, &endpoints)
                    .into_iter()
                    .map(|c| c.insert)
                    .collect(),
                _ => Vec::new(),
            }
        };
        assert_eq!(rows("/theme li"), ["light"]);
        assert_eq!(rows("/theme t"), ["terminal"]);
        assert!(rows("/theme d").is_empty(), "no theme is called default");
        assert_eq!(rows("/theme --user c"), ["colorblind"]);
        assert_eq!(rows("/model g"), ["gateway:", "gemini:"]);
        assert_eq!(rows("/model ga"), ["gateway:"]);
        assert_eq!(rows("/model re"), ["refresh"]);
        assert!(rows("/model a").is_empty(), "no built-in the daemon lacks");
        assert!(rows("/model gateway:m").is_empty());
        assert_eq!(rows("/auto model --user g"), ["gateway:", "gemini:"]);
        assert!(rows("/auto o").is_empty());
        // `/sidebar` completes `on` and `off`.
        assert_eq!(rows("/sidebar o"), ["on", "off"]);
        assert_eq!(rows("/sidebar of"), ["off"]);
        assert!(rows("/sidebar x").is_empty());
        assert!(rows("/sidebar on o").is_empty(), "one argument only");
        // `/copy` completes `code`; the number after it is not completed.
        assert_eq!(rows("/copy c"), ["code"]);
        assert!(rows("/copy 2").is_empty());
        assert!(rows("/copy code 2").is_empty());
        // Nothing typed of it: Enter runs the command.
        assert!(rows("/model ").is_empty());
        assert!(rows("/theme ").is_empty());
        assert!(rows("/mode p").is_empty());
        let word = word_at(&line("/model ga"), (0, 9)).unwrap();
        let menu = Menu::open(word, argument_candidates("model", "ga", &endpoints)).unwrap();
        assert!(menu.items[0].keep_open && !menu.is_complete());
    }

    #[test]
    fn the_command_word_is_the_first_word_of_a_one_line_slash_input() {
        let word = word_at(&line("/he"), (0, 3)).unwrap();
        assert_eq!((word.start, word.end, word.text.as_str()), (0, 3, "he"));
        // The cursor anywhere in the first word, args after it.
        let word = word_at(&line("/mod gpt"), (0, 2)).unwrap();
        assert_eq!((word.end, word.text.as_str()), (4, "mod"));
        assert!(word_at(&line("/model gpt"), (0, 7)).is_none());
        assert_eq!(word_at(&line("/"), (0, 1)).unwrap().text, "");
        for (text, cursor) in [("//lit", (0, 3)), ("hi /x", (0, 5)), (" /x", (0, 3))] {
            assert!(word_at(&line(text), cursor).is_none(), "{text}");
        }
        let two = vec!["/he".to_string(), "x".to_string()];
        assert!(word_at(&two, (0, 3)).is_none());
    }

    #[test]
    fn a_path_word_starts_with_at_and_ends_at_the_cursor() {
        let word = word_at(&line("read @src/ma please"), (0, 12)).unwrap();
        assert_eq!(word.kind, CompletionKind::Path);
        assert_eq!(
            (word.start, word.end, word.text.as_str()),
            (5, 12, "src/ma")
        );
        assert_eq!(word_at(&line("@"), (0, 1)).unwrap().text, "");
        // In a later line, and after a command's first word.
        let lines = vec!["one".to_string(), "two @x".to_string()];
        assert_eq!(word_at(&lines, (1, 6)).unwrap().text, "x");
        assert_eq!(
            word_at(&line("/model @x"), (0, 9)).unwrap().kind,
            CompletionKind::Path
        );
        // Not inside a word, not after a non-blank, not for a@b.
        assert!(word_at(&line("@src/ma"), (0, 4)).is_none());
        assert!(word_at(&line("mail a@b"), (0, 8)).is_none());
        assert!(word_at(&line("@x y"), (0, 4)).is_none());
    }

    #[test]
    fn path_candidates_keep_the_menu_open_for_directories() {
        let index: Vec<PathEntry> = ["src/", "src/main.rs", "src/ui/"]
            .into_iter()
            .map(|path| PathEntry::new(path.into()))
            .collect();
        let word = word_at(&line("@src/"), (0, 5)).unwrap();
        let mut menu = Menu::open(word.clone(), candidates(&word, &index, &[])).unwrap();
        let rows: Vec<(&str, bool)> = menu
            .items
            .iter()
            .map(|item| (item.insert.as_str(), item.keep_open))
            .collect();
        assert_eq!(rows, [("@src/main.rs", false), ("@src/ui/", true)]);
        assert!(!menu.is_complete());
        let typed = word_at(&line("@src/main.rs"), (0, 12)).unwrap();
        assert!(
            Menu::open(typed.clone(), candidates(&typed, &index, &[]))
                .unwrap()
                .is_complete()
        );
        menu.step(true);
        assert!(!menu.is_complete());
    }

    #[test]
    fn candidates_show_usage_and_summary() {
        let word = word_at(&line("/mode"), (0, 5)).unwrap();
        let items = candidates(&word, &[], &[]);
        assert_eq!(items.len(), 2, "/mode and /model");
        assert_eq!(items[0].insert, "/mode");
        assert_eq!(
            items[0].label,
            "/mode [[--user] default | accept-edits | plan | auto]"
        );
        assert_eq!(items[0].detail, "pick or set the permission mode");
        assert_eq!(items[1].insert, "/model");
        assert_eq!(items[1].label, "/model [[endpoint:]id | refresh]");
        assert_eq!(items[1].detail, "pick or switch the model");
        let none = word_at(&line("/zz"), (0, 3)).unwrap();
        assert!(Menu::open(none.clone(), candidates(&none, &[], &[])).is_none());
    }

    fn skill(name: &str, source: &str, user: bool, hint: Option<&str>) -> CallableSkill {
        CallableSkill {
            name: name.into(),
            source: source.into(),
            description: format!("{name} from {source}"),
            invocation: crate::bootstrap::skills::mirror::Invocation {
                model: true,
                user,
                argument_hint: hint.map(Into::into),
            },
        }
    }

    /// The skills follow the commands, marked, with their hint; a name
    /// once (the first source's), never a built-in's name, never one only
    /// the agent may start; a full skill name sends on Enter.
    #[test]
    fn skills_follow_the_commands_in_the_menu() {
        let skills = [
            skill("pdf-tools", "user", true, Some("[file]")),
            skill("pdf-tools", "project-claude", true, None),
            skill("pdf-secret", "user", false, None),
            skill("help", "project", true, None),
            skill("review", "user", true, None),
        ];
        let word = word_at(&line("/"), (0, 1)).unwrap();
        let items = candidates(&word, &[], &skills);
        let skill_rows: Vec<(&str, &str, &str)> = items
            .iter()
            .filter(|item| item.detail.starts_with(SKILL_MARK))
            .map(|item| {
                (
                    item.insert.as_str(),
                    item.label.as_str(),
                    item.detail.as_str(),
                )
            })
            .collect();
        assert_eq!(
            skill_rows,
            [
                (
                    "/pdf-tools",
                    "/pdf-tools [file]",
                    "skill: pdf-tools from user"
                ),
                ("/review", "/review", "skill: review from user"),
            ]
        );
        // After every command.
        let first_skill = items.iter().position(|i| i.insert == "/pdf-tools").unwrap();
        assert!(
            items[..first_skill]
                .iter()
                .all(|i| !i.detail.starts_with(SKILL_MARK))
        );
        assert_eq!(first_skill, commands::completions("").count());
        let pdf = word_at(&line("/pdf"), (0, 4)).unwrap();
        let menu = Menu::open(pdf.clone(), candidates(&pdf, &[], &skills)).unwrap();
        assert_eq!(menu.items.len(), 1);
        assert!(!menu.is_complete());
        let full = word_at(&line("/pdf-tools"), (0, 10)).unwrap();
        let menu = Menu::open(full.clone(), candidates(&full, &[], &skills)).unwrap();
        assert!(menu.is_complete());
    }

    #[test]
    fn the_highlight_wraps_and_the_window_follows_it() {
        let word = word_at(&line("/"), (0, 1)).unwrap();
        let mut menu = Menu::open(word.clone(), candidates(&word, &[], &[])).unwrap();
        let len = menu.items.len();
        assert!(len > MAX_ROWS);
        assert_eq!(menu.window(), (0, MAX_ROWS));
        menu.step(false);
        assert_eq!(menu.selected, len - 1);
        assert_eq!(menu.window(), (len - MAX_ROWS, MAX_ROWS));
        menu.step(true);
        assert_eq!(menu.selected, 0);
        for _ in 0..MAX_ROWS {
            menu.step(true);
        }
        assert_eq!(menu.window(), (1, MAX_ROWS));
        assert!(!menu.is_complete());
        let exact = word_at(&line("/help"), (0, 5)).unwrap();
        assert!(
            Menu::open(exact.clone(), candidates(&exact, &[], &[]))
                .unwrap()
                .is_complete()
        );
    }
}
