//! The user messages a run starts with that the daemon or a client
//! composed rather than the user typed, and how a stored one is read back:
//! the daemon's own notes ([`composed_input`]: the waited note and the
//! memory-kill note among them), the helpers' endings held before the
//! user's words ([`split_held`]), the waited note after them
//! ([`before_waited`]) and `/compact`'s quiet prompt ([`COMPACT_PROMPT`]),
//! and a direct exchange with a helper: the user's message as the helper
//! reads it ([`direct_message`]) and the notes its caller is told
//! ([`direct_wrote_note`], [`direct_answered_note`], after the user's words
//! when they waited for them, [`split_direct_notes`]). Pure; the TUI's
//! transcript and `rk --acp`'s history replay both read stored
//! conversations through these.

/// The prompt of the run `/compact` starts on an idle agent so that its
/// compaction check runs (a client sends it, the transcript never shows
/// it or its reply).
pub const COMPACT_PROMPT: &str = "[rkat-tui /compact] The user asked to compact this conversation; it was compacted before this message. Reply with the single word: compacted";

/// The one dim line a run's input is drawn as when the daemon or a client
/// composed it, never as the user's band or the pinned line (`None`: not
/// one of theirs). Live, each of these has its own notice or triggered
/// line already and the input shows nothing more; a restored conversation
/// shows this line in its place. A helper's ending note, held notes and
/// `/compact`'s prompt are handled where they are read; a schedule's
/// prompt was written by the user or the agent and stays its triggered
/// line live.
#[must_use]
pub fn composed_input(text: &str) -> Option<&'static str> {
    use crate::daemon::{checkpoint, prepare};
    let text = text.trim();
    let prepare_request = text.ends_with(prepare::READY_SUFFIX)
        || ((text.starts_with(prepare::BACKSTOP_OPENING)
            || text.starts_with(prepare::CONTEXT_OPENING))
            && text.ends_with(prepare::REMINDER_CLOSING));
    if prepare_request {
        Some(prepare::PREPARE_LABEL)
    } else if text == checkpoint::CONTINUE_INSTRUCTION {
        Some(checkpoint::CONTINUE_LABEL)
    } else if text.starts_with(checkpoint::STATUS_OPENING) {
        Some(checkpoint::STATUS_LABEL)
    } else if text == crate::approval::mode::PLAN_ON_NOTE {
        Some("plan mode on: the agent was told")
    } else if text == crate::approval::mode::PLAN_OFF_NOTE {
        Some("plan mode off: the agent was told")
    } else if text.starts_with(crate::approval::engine::APPROVED_OPENING) {
        Some(crate::daemon::agents::APPROVED_LABEL)
    } else if text.starts_with(crate::daemon::watches::FILES_CHANGED) {
        Some("files changed: the agent was told")
    } else if text == crate::daemon::agents::READ_ONLY_COMMS_NOTE {
        Some("the agent was told that a read-only profile cannot send messages")
    } else if text == COMPACT_PROMPT {
        Some("compacted")
    } else if text == crate::daemon::waited::WAITED_NOTE {
        Some(crate::daemon::waited::WAITED_LABEL)
    } else if text.starts_with(crate::daemon::oom::LIMIT_NOTE_OPENING)
        || text.starts_with(crate::daemon::oom::MACHINE_NOTE_OPENING)
    {
        Some(crate::daemon::oom::NOTE_LABEL)
    } else if is_direct_note(text) {
        Some(DIRECT_LABEL)
    } else {
        None
    }
}

/// The first line of a message the user wrote to a helper directly (from
/// its view, `rkat/helper_send`): the helper reads who is talking, and its
/// view and a stored conversation show the words after it as the user's.
pub const DIRECT_MARKER: &str = "[the user, directly]";

/// The message a helper reads for `text` the user wrote to it directly.
#[must_use]
pub fn direct_message(text: &str) -> String {
    format!("{DIRECT_MARKER}\n{}", text.trim())
}

/// The user's words of a message [`direct_message`] wrote (`None`: not
/// one).
#[must_use]
pub fn direct_words(text: &str) -> Option<&str> {
    text.trim_start().strip_prefix(DIRECT_MARKER).map(str::trim)
}

/// How the note telling a caller what the user wrote to its helper opens.
pub const DIRECT_WROTE_OPENING: &str = "[rkat-tui] The user wrote to your helper ";

/// How the note telling a caller what its helper answered the user opens.
pub const DIRECT_ANSWERED_OPENING: &str = "[rkat-tui] Your helper ";

/// What [`DIRECT_ANSWERED_OPENING`]'s note says after the helper's name.
const DIRECT_ANSWERED_MIDDLE: &str = " answered the user: \"";

/// The longest a direct exchange's note quotes of a text; the rest is cut.
pub const DIRECT_QUOTE: usize = 1000;

/// `text` quoted in a note: one paragraph's worth at most
/// ([`DIRECT_QUOTE`] characters), cut with `…`.
fn quoted(text: &str) -> String {
    let (head, cut) = crate::text::head_chars(text.trim(), DIRECT_QUOTE);
    if cut {
        format!("{}…", head.trim_end())
    } else {
        head.to_string()
    }
}

/// The note telling the caller that the user wrote `text` to its helper
/// `helper` directly.
#[must_use]
pub fn direct_wrote_note(helper: &str, text: &str) -> String {
    format!(
        "{DIRECT_WROTE_OPENING}{helper} directly: \"{}\"",
        quoted(text)
    )
}

/// The note telling the caller what its helper `helper` answered the user
/// (`reply`: the helper's text).
#[must_use]
pub fn direct_answered_note(helper: &str, reply: &str) -> String {
    format!(
        "{DIRECT_ANSWERED_OPENING}{helper}{DIRECT_ANSWERED_MIDDLE}{}\"",
        quoted(reply)
    )
}

/// Whether `text` opens with one of the notes of a direct exchange.
fn is_direct_note(text: &str) -> bool {
    text.starts_with(DIRECT_WROTE_OPENING)
        || text
            .strip_prefix(DIRECT_ANSWERED_OPENING)
            .and_then(|rest| rest.split_once(DIRECT_ANSWERED_MIDDLE))
            .is_some_and(|(name, _)| !name.contains(char::is_whitespace))
}

/// The one dim line a stored note of a direct exchange is drawn as.
pub const DIRECT_LABEL: &str =
    "you wrote to a helper directly: the agent was told what you wrote and what it answered";

/// `text` split into the user's words and the notes of a direct exchange
/// the daemon put after them (they waited for the user's next message to
/// the agent, which took them to its run): `(words, notes)`; `None` when
/// no such note follows words.
#[must_use]
pub fn split_direct_notes(text: &str) -> Option<(&str, &str)> {
    let at = [DIRECT_WROTE_OPENING, DIRECT_ANSWERED_OPENING]
        .iter()
        .filter_map(|opening| text.find(&format!("\n\n{opening}")))
        .filter(|at| is_direct_note(text.get(at + 2..).unwrap_or_default()))
        .min()?;
    let (words, notes) = text.split_at(at);
    let words = words.trim();
    (!words.is_empty()).then(|| (words, notes.trim()))
}

/// `text` without the waited note at its end, when a run's input joined
/// the user's words and the note behind them (both waiting as a run
/// ended start the next run together, a line apart): the user's words
/// (`None`: no such note, or nothing before it).
#[must_use]
pub fn before_waited(text: &str) -> Option<&str> {
    let words = text
        .trim_end()
        .strip_suffix(crate::daemon::waited::WAITED_NOTE)?
        .trim();
    (!words.is_empty()).then_some(words)
}

/// `text` split into the held notes and the user's words that follow
/// them, when it is a message the daemon put held notes before
/// (`crate::daemon::local::HELD_NOTE_SEPARATOR`).
#[must_use]
pub fn split_held(text: &str) -> Option<(&str, &str)> {
    let (held, words) = text.split_once(crate::daemon::local::HELD_NOTE_SEPARATOR)?;
    Some((held.trim(), words.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user's message as a helper reads it, and back.
    #[test]
    fn a_direct_message_opens_with_the_marker_and_reads_back() {
        let message = direct_message("  look at the tests too \n");
        assert_eq!(message, "[the user, directly]\nlook at the tests too");
        assert_eq!(direct_words(&message), Some("look at the tests too"));
        assert_eq!(direct_words("look at the tests too"), None);
    }

    /// The caller's notes: their words, a long text cut, and each read
    /// back as the one dim line, never as the user's.
    #[test]
    fn the_caller_s_notes_quote_cut_and_read_back_as_the_harness_line() {
        let wrote = direct_wrote_note("scout", "check the tests too");
        assert_eq!(
            wrote,
            "[rkat-tui] The user wrote to your helper scout directly: \"check the tests too\""
        );
        let answered = direct_answered_note("scout", "Will do.");
        assert_eq!(
            answered,
            "[rkat-tui] Your helper scout answered the user: \"Will do.\""
        );
        let long = direct_answered_note("scout", &"x".repeat(DIRECT_QUOTE + 50));
        assert!(long.ends_with("…\""), "{long}");
        assert!(long.chars().count() < DIRECT_QUOTE + 80);
        for note in [&wrote, &answered, &format!("{wrote}\n\n{answered}")] {
            assert_eq!(composed_input(note), Some(DIRECT_LABEL));
        }
        // A helper's ending note opens alike but is no direct note.
        assert_eq!(
            composed_input("[rkat-tui] Your helper scout went idle: \"x\""),
            None
        );
        let joined = format!("fix the bug\n\n{wrote}\n\n{answered}");
        assert_eq!(
            split_direct_notes(&joined),
            Some(("fix the bug", format!("{wrote}\n\n{answered}").as_str()))
        );
        assert_eq!(split_direct_notes("fix the bug"), None);
        assert_eq!(split_direct_notes(&wrote), None);
    }
}
