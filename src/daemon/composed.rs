//! The user messages a run starts with that the daemon or a client
//! composed rather than the user typed, and how a stored one is read back:
//! the daemon's own notes ([`composed_input`]: the waited note and the
//! memory-kill note among them), the helpers' endings held before the
//! user's words ([`split_held`]), the waited note after them
//! ([`before_waited`]) and `/compact`'s quiet prompt ([`COMPACT_PROMPT`]). Pure; the TUI's transcript and `rkat-tui --acp`'s
//! history replay both read stored conversations through these.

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
    } else {
        None
    }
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
