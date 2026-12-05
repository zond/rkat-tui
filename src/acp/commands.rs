//! Slash commands in an editor: the ones the command table marks for
//! editors ([`crate::ui::commands::CommandSpec::editor`], the one table
//! the TUI's `/help` and completion read too) and the skills a slash call
//! can name (`rkat/skills`, [`crate::bootstrap::skills::call`]). The
//! editor shows them (`available_commands_update`) and sends one as a
//! prompt's text; [`classify`] says what that text is, parsed by the
//! table's own parser. Anything else that starts with `/` (an unknown
//! name, or a command of the TUI's alone) goes to the model as text.

use crate::bootstrap::skills::CallableSkill;
use crate::ui::commands::{self, COMMANDS, Command};

use super::schema::{AvailableCommand, AvailableCommandInput};

/// Most commands the editor is offered.
pub const MAX_COMMANDS: usize = 200;

/// Most characters of a command's description.
const MAX_DESCRIPTION_CHARS: usize = 200;

/// A built-in command as an editor's prompt runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Editor {
    /// `/btw <question>`: the daemon's side question (`rkat/btw`), its
    /// answer the prompt's text.
    Btw(String),
}

/// What an editor's prompt runs of `command` (`None`: not offered to an
/// editor). The table's marker and this must agree
/// (`tests::the_marked_commands_are_exactly_the_handled_ones`).
#[must_use]
pub fn editor(command: Command) -> Option<Editor> {
    match command {
        Command::Btw(question) => Some(Editor::Btw(question)),
        _ => None,
    }
}

/// What a prompt's text is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompted {
    /// Text for the model (with its attachments).
    Text,
    /// A built-in command an editor runs.
    Command(Editor),
    /// A built-in command offered to editors with arguments it does not
    /// take: its usage.
    Usage(String),
    /// `/name args` that may call a skill (looked up when it is sent).
    Skill { name: String, args: String },
}

/// What a prompt is by its typed words `typed` (its text blocks with its
/// links as `@` mentions or paths, nothing attached yet:
/// [`super::prompt::Typed::words`]); a skill's arguments are those words,
/// and the attachments go after the skill call's message.
#[must_use]
pub fn classify(typed: &str) -> Prompted {
    let Some((name, args)) = commands::split_slash(typed) else {
        return Prompted::Text;
    };
    match commands::spec(name) {
        Some(spec) if spec.editor => match commands::parse(typed) {
            Some(Ok(command)) => editor(command).map_or(Prompted::Text, Prompted::Command),
            _ => Prompted::Usage(format!("usage: {}", spec.usage_line())),
        },
        // A command of the TUI's alone: text, as an unknown one.
        Some(_) => Prompted::Text,
        None if crate::bootstrap::skills::call::could_name(name) => Prompted::Skill {
            name: name.to_string(),
            args: args.to_string(),
        },
        None => Prompted::Text,
    }
}

/// The commands the editor offers: the built-ins marked for editors, then
/// each skill a user may call by a name no built-in has (the first of a
/// name), at most [`MAX_COMMANDS`].
#[must_use]
pub fn available(skills: &[CallableSkill]) -> Vec<AvailableCommand> {
    let hint = |text: &str| {
        (!text.trim().is_empty()).then(|| AvailableCommandInput {
            hint: super::translate::short(text, MAX_DESCRIPTION_CHARS),
        })
    };
    let mut out: Vec<AvailableCommand> = COMMANDS
        .iter()
        .filter(|spec| spec.editor)
        .map(|spec| AvailableCommand {
            name: spec.name.to_string(),
            description: spec.summary.to_string(),
            input: hint(spec.usage),
        })
        .collect();
    for skill in skills {
        if out.len() >= MAX_COMMANDS {
            break;
        }
        if !skill.invocation.user
            || commands::spec(&skill.name).is_some()
            || out.iter().any(|command| command.name == skill.name)
        {
            continue;
        }
        out.push(AvailableCommand {
            name: skill.name.clone(),
            description: super::translate::short(&skill.description, MAX_DESCRIPTION_CHARS),
            input: skill.invocation.argument_hint.as_deref().and_then(hint),
        });
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::bootstrap::skills::mirror::Invocation;

    /// What `/name` (with and without an argument) parses to, for each
    /// spelling the table can parse.
    fn parsed(name: &str) -> Vec<Command> {
        [format!("/{name} x"), format!("/{name}")]
            .iter()
            .filter_map(|line| commands::parse(line).and_then(Result::ok))
            .collect()
    }

    /// The table's editor marker and [`editor`] agree: every command
    /// marked for editors runs in one, and no command an editor runs is
    /// unmarked.
    #[test]
    fn the_marked_commands_are_exactly_the_handled_ones() {
        for spec in COMMANDS {
            let handled = parsed(spec.name).into_iter().any(|c| editor(c).is_some());
            assert_eq!(
                handled, spec.editor,
                "/{}: marked for editors {}, handled by rkat-tui --acp {handled}",
                spec.name, spec.editor
            );
        }
    }

    /// A marked command runs; its bad usage says so; a TUI-only command
    /// and an unknown one are text; a name a skill could have is looked
    /// up.
    #[test]
    fn a_prompt_is_a_command_a_skill_or_text() {
        assert_eq!(
            classify("/btw what is this?"),
            Prompted::Command(Editor::Btw("what is this?".into()))
        );
        assert!(matches!(classify("/btw"), Prompted::Usage(u) if u.contains("/btw")));
        assert_eq!(classify("/quit"), Prompted::Text);
        assert_eq!(classify("/Not_A_Skill"), Prompted::Text);
        assert_eq!(classify("plain words"), Prompted::Text);
        assert_eq!(
            classify("/review src/a.rs"),
            Prompted::Skill {
                name: "review".into(),
                args: "src/a.rs".into()
            }
        );
    }

    /// Offered: the marked built-ins, then the skills a user may call
    /// under a free name, each once.
    #[test]
    fn the_offered_commands_are_the_marked_ones_and_the_callable_skills() {
        let skill = |name: &str, user: bool| CallableSkill {
            name: name.into(),
            source: "user".into(),
            description: format!("{name}\u{202e} skill"),
            invocation: Invocation {
                model: true,
                user,
                argument_hint: Some("<path>".into()),
            },
        };
        let offered = available(&[
            skill("review", true),
            skill("review", true),
            skill("internal", false),
            skill("status", true),
        ]);
        let names: Vec<&str> = offered.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["btw", "review"]);
        assert!(!offered[1].description.contains('\u{202e}'));
        assert_eq!(offered[1].input.as_ref().unwrap().hint, "<path>");
    }
}
