//! Calling a skill as a slash command: `/name args`, where `name` is no
//! built-in command (`crate::ui::commands::COMMANDS` always wins) and is a
//! skill the agent lists (`rkat/skills`, looked up when the line is sent),
//! is sent as one user message ([`message`]) that says what it is, names
//! the skill (and its source when two share the name), tells the agent to
//! open it with `skill_read` and follow it, and gives the arguments
//! verbatim, which the mirror's note on `$ARGUMENTS` placeholders refers
//! to (`crate::bootstrap::skills::mirror`). The message goes as any typed
//! message does (a turn, or steered into the running one at its next
//! step); the transcript shows what the user typed ([`typed`]), live,
//! queued, from another client and restored alike. The TUI and
//! `rkat-tui --acp` both call skills through this one module.

use crate::bootstrap::skills::CallableSkill;

/// What every skill call's message starts with.
pub const TAG: &str = "[rkat-tui skill call]";

/// The opening of the name.
const NAMED: &str = " The user called the skill `";

/// What comes before the arguments.
const ARGUMENTS: &str = "The arguments the user gave when calling the skill are the text between the two lines of three dashes below, verbatim:\n---\n";

/// What follows the arguments.
const ARGUMENTS_END: &str = "\n---";

/// The message of a call of the skill `name` (of `source`, when another
/// skill shares the name) with the arguments `args` (as typed, trimmed).
#[must_use]
pub fn message(name: &str, source: Option<&str>, args: &str) -> String {
    let call = match source {
        Some(source) => serde_json::json!({"name": name, "source": source}),
        None => serde_json::json!({"name": name}),
    };
    let mut out = format!(
        "{TAG}{NAMED}{name}` as a slash command: open it with skill_read ({call}) and follow it for this request. "
    );
    if args.is_empty() {
        out.push_str("The user gave no arguments.");
    } else {
        out.push_str(ARGUMENTS);
        out.push_str(args);
        out.push_str(ARGUMENTS_END);
    }
    out
}

/// What the user typed (`/name args`) for a skill call's message, or
/// `None` when `text` is not one.
#[must_use]
pub fn typed(text: &str) -> Option<String> {
    let rest = text.strip_prefix(TAG)?.strip_prefix(NAMED)?;
    let (name, rest) = rest.split_once('`')?;
    let args = match rest.split_once(ARGUMENTS) {
        Some((_, args)) => args.strip_suffix(ARGUMENTS_END)?,
        None => "",
    };
    Some(if args.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {args}")
    })
}

/// Whether `name` can name a skill at all (lowercase letters, digits and
/// single dashes): any other `/name` is an unknown command without a
/// look-up.
#[must_use]
pub fn could_name(name: &str) -> bool {
    meerkat_core::skills::SkillName::parse(name).is_ok()
}

/// What a `/name args` that is no built-in command comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// A skill: send this message.
    Call(String),
    /// A skill only the agent may start (`user-invocable: false`).
    AgentOnly,
    /// No skill of that name: an unknown command, as before.
    Unknown,
}

/// `/name args` against the skills a slash call can name (`skills`, in
/// the order the first of a name wins): the first skill of the name, the
/// source named when another one shares it.
#[must_use]
pub fn resolve(skills: &[CallableSkill], name: &str, args: &str) -> Resolved {
    let mut named = skills.iter().filter(|skill| skill.name == name);
    let Some(first) = named.next() else {
        return Resolved::Unknown;
    };
    if !first.invocation.user {
        return Resolved::AgentOnly;
    }
    let shared = named.next().is_some();
    Resolved::Call(message(name, shared.then_some(first.source.as_str()), args))
}

/// The refusal of a call of `name`, a skill only the agent may start.
#[must_use]
pub fn agent_only(name: &str) -> String {
    format!(
        "/{name} is a skill only the agent may start (its author set user-invocable: false); ask for what you want in words and the agent may use it"
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn the_message_reads_back_as_typed() {
        let text = message("pdf-tools", None, "fill form.pdf\nand sign");
        assert!(text.starts_with(TAG), "{text}");
        assert!(
            text.contains(r#"skill_read ({"name":"pdf-tools"})"#),
            "{text}"
        );
        assert!(
            text.ends_with("verbatim:\n---\nfill form.pdf\nand sign\n---"),
            "{text}"
        );
        assert_eq!(
            typed(&text).as_deref(),
            Some("/pdf-tools fill form.pdf\nand sign")
        );
        let bare = message("review", Some("user"), "");
        assert!(
            bare.contains(r#"{"name":"review","source":"user"}"#),
            "{bare}"
        );
        assert!(bare.ends_with("The user gave no arguments."), "{bare}");
        assert_eq!(typed(&bare).as_deref(), Some("/review"));
        // Arguments with lines of dashes in them read back whole.
        let dashes = message("x", None, "a\n---\nb");
        assert_eq!(typed(&dashes).as_deref(), Some("/x a\n---\nb"));
        assert_eq!(typed("hello"), None);
    }
}
