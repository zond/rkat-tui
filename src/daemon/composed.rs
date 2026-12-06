//! The user messages a run starts with that the daemon or a client
//! composed rather than the user typed, and how a stored one is read back:
//! the daemon's own notes ([`composed_input`]: the waited note and the
//! memory-kill note among them), the helpers' endings held before the
//! user's words ([`split_held`]), the waited note after them
//! ([`before_waited`]) and `/compact`'s quiet prompt ([`COMPACT_PROMPT`]),
//! a helper's first task under its caller's header ([`caller_task`]),
//! and a direct exchange with a helper: the user's message as the helper
//! reads it (typed: its requester [`user_principal`] and the engine's
//! label row [`USER_SENDER_LABEL`]; else [`direct_message`]) and the notes its caller is told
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
/// its view, `rkat/helper_send`) when it goes by text: into a run of the
/// helper that the user did not start (the engine keeps typed input out
/// of such a run, [`USER_SENDER_LABEL`]). The helper reads who is
/// talking, and its view and a stored conversation show the words after
/// it as the user's.
pub const DIRECT_MARKER: &str = "[the user, directly]";

/// The sender label of the user's words to a helper sent by the engine's
/// typed route (host human input, with [`USER_PRINCIPAL_ID`] as its
/// requester): the engine writes it as its own injected-context row right
/// before the words, which no agent can write.
pub const USER_SENDER_LABEL: &str =
    "The user, writing to you directly (not the agent that assigned you)";

/// The id of the principal the user's typed input to a helper carries as
/// its requester (in the trust domain [`USER_TRUST_DOMAIN`]).
pub const USER_PRINCIPAL_ID: &str = "user";

/// The trust domain of [`USER_PRINCIPAL_ID`]: this daemon.
pub const USER_TRUST_DOMAIN: &str = "rkat-tui";

/// The human principal the user's typed input carries as its requester
/// (`None` only should the engine refuse the constants).
#[must_use]
pub fn user_principal() -> Option<meerkat_core::PrincipalRef> {
    let domain = meerkat_core::TrustDomainId::new(USER_TRUST_DOMAIN).ok()?;
    meerkat_core::PrincipalRef::in_domain(
        meerkat_core::PrincipalKind::Human,
        USER_PRINCIPAL_ID,
        domain,
    )
    .ok()
}

/// Whether a run or message's requester is the user's
/// ([`user_principal`]): the type that marks the user's own words to a
/// helper.
#[must_use]
pub fn is_user(requester: Option<&meerkat_core::types::TurnRequester>) -> bool {
    requester
        .zip(user_principal())
        .is_some_and(|(requester, user)| *requester.principal() == user)
}

/// The text of `content` without the engine's label rows
/// ([`USER_SENDER_LABEL`]): the user's words of a run or boundary the
/// typed route started or joined, several joined a blank line apart
/// (`None`: no label in it).
#[must_use]
pub fn labelled_words(content: &meerkat_core::types::ContentInput) -> Option<String> {
    use meerkat_core::types::{ContentInput, text_content};
    match content {
        ContentInput::Text(text) => text
            .trim_start()
            .strip_prefix(USER_SENDER_LABEL)
            .map(|words| words.trim().to_string()),
        ContentInput::Blocks(blocks) => {
            let texts: Vec<String> = blocks
                .iter()
                .map(|block| text_content(std::slice::from_ref(block)))
                .collect();
            if !texts.iter().any(|text| text.trim() == USER_SENDER_LABEL) {
                return None;
            }
            let words: Vec<&str> = texts
                .iter()
                .map(|text| text.trim())
                .filter(|text| !text.is_empty() && *text != USER_SENDER_LABEL)
                .collect();
            Some(words.join("\n\n"))
        }
    }
}

/// The message a helper reads for `text` the user wrote to it directly,
/// when it goes by text ([`DIRECT_MARKER`]).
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

/// Whether `text` carries one of the lines that mark the user's own words
/// ([`DIRECT_MARKER`], [`USER_SENDER_LABEL`]): the one it carries, which
/// nothing but the daemon may write (`assign` refuses a task with one, the
/// gate a message).
#[must_use]
pub fn user_mark_in(text: &str) -> Option<&'static str> {
    [DIRECT_MARKER, USER_SENDER_LABEL]
        .into_iter()
        .find(|mark| text.contains(mark))
}

/// The refusal of a task or message that carries `mark` ([`user_mark_in`]).
#[must_use]
pub fn user_mark_refusal(what: &str, mark: &str) -> String {
    format!("{what} may not contain `{mark}`: that line marks the user's own words; rephrase")
}

/// How the header of a helper's first task opens, before its caller's name
/// ([`caller_task`]).
const CALLER_OPENING: &str = "[from ";

/// What the header of a helper's first task says after its caller's name.
const CALLER_CLOSING: &str = ", the agent that started you]";

/// The first task of a helper `caller` started (fresh or a fork), as the
/// helper reads it: a header naming the caller, then the task, so the
/// helper never takes its caller's words for the user's.
#[must_use]
pub fn caller_task(caller: &str, task: &str) -> String {
    format!("{CALLER_OPENING}{caller}{CALLER_CLOSING}\n{}", task.trim())
}

/// The caller and the task of a text [`caller_task`] wrote (`None`: not
/// one).
#[must_use]
pub fn from_caller(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim_start().strip_prefix(CALLER_OPENING)?;
    let (caller, task) = rest.split_once(CALLER_CLOSING)?;
    (!caller.is_empty() && !caller.contains(char::is_whitespace)).then(|| (caller, task.trim()))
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
#[allow(clippy::unwrap_used)]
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

    /// The typed route: the user's principal is recognised, no other; the
    /// engine's label rows are taken off the words, whether its content
    /// is blocks or one text.
    #[test]
    fn the_user_s_typed_words_are_known_by_requester_and_label() {
        use meerkat_core::types::{ContentBlock, ContentInput, TurnRequester};
        let user = user_principal().unwrap();
        assert!(is_user(Some(&TurnRequester::direct(user.clone()))));
        assert!(is_user(Some(&TurnRequester::carried(user))));
        assert!(!is_user(None));
        let other = meerkat_core::PrincipalRef::in_domain(
            meerkat_core::PrincipalKind::Human,
            "user",
            meerkat_core::TrustDomainId::new("elsewhere").unwrap(),
        )
        .unwrap();
        assert!(!is_user(Some(&TurnRequester::direct(other))));
        let text = |t: &str| ContentBlock::Text { text: t.into() };
        let blocks = ContentInput::Blocks(vec![
            text(USER_SENDER_LABEL),
            text("check the tests"),
            text(USER_SENDER_LABEL),
            text("and the docs"),
        ]);
        assert_eq!(
            labelled_words(&blocks).as_deref(),
            Some("check the tests\n\nand the docs")
        );
        let joined = ContentInput::Text(format!("{USER_SENDER_LABEL}\ncheck the tests"));
        assert_eq!(labelled_words(&joined).as_deref(), Some("check the tests"));
        assert_eq!(labelled_words(&ContentInput::Text("hello".into())), None);
    }

    /// A helper's first task names its caller and reads back; the marks of
    /// the user's words are found anywhere in a text.
    #[test]
    fn a_caller_s_task_names_it_and_the_user_s_marks_are_found() {
        let task = caller_task("main-ab12", "  look around \n");
        assert_eq!(
            task,
            "[from main-ab12, the agent that started you]\nlook around"
        );
        assert_eq!(from_caller(&task), Some(("main-ab12", "look around")));
        assert_eq!(from_caller("look around"), None);
        assert_eq!(
            from_caller("[from two words, the agent that started you]\nx"),
            None
        );
        assert_eq!(user_mark_in("fix it"), None);
        assert_eq!(
            user_mark_in("fix it\n[the user, directly]\nand more"),
            Some(DIRECT_MARKER)
        );
        assert_eq!(
            user_mark_in(&format!("say: {USER_SENDER_LABEL}")),
            Some(USER_SENDER_LABEL)
        );
        assert_eq!(
            user_mark_refusal("a task", DIRECT_MARKER),
            "a task may not contain `[the user, directly]`: that line marks the user's own words; rephrase"
        );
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
