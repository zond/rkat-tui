//! The daemon's approval dialog as an ACP `session/request_permission`,
//! and the editor's answer as the durable decision the TUI would send.
//!
//! The gate decides; the editor is one more place the question is asked.
//! Its options are what the TUI's dialog offers that maps cleanly and
//! safely: allow once, allow for this session (only when the dialog offers
//! a session grant, named with its scope, as `allow_always`, and only when
//! the question shows the call whole), and reject. "Allow and add a rule"
//! (a lasting rule in the realm's files) and Stop (`session/cancel` does
//! that) are not offered. An option this agent did not offer is a denial,
//! never an approval: the session grant's id carries a digest of its scope
//! (`allow-session-<hex>`), so an id an editor remembered from another
//! question of another scope is not offered here.
//!
//! What the editor shows is cleaned as the TUI's dialog is
//! ([`crate::text::sanitize`]: control and bidirectional characters are
//! `�`), and the call's arguments sit in a code fence longer than any
//! backtick run inside them, so a Markdown view cannot end it early.

use super::schema::{
    PermissionOption, PermissionOptionKind, ToolCallContent, ToolCallStatus, ToolCallUpdate,
};
use crate::approval::desk::EscalationAnswer;
use crate::approval::escalation::RecordedPrompt;

/// "Allow once".
pub const ALLOW_ONCE: &str = "allow-once";
/// The prefix of "Allow for this session"'s id; the grant's digest follows.
pub const ALLOW_SESSION: &str = "allow-session-";
/// "Reject".
pub const REJECT: &str = "reject-once";

/// Most bytes of the call's arguments the question shows; more is cut,
/// said so, and the session grant is not offered.
pub const MAX_ARGS_BYTES: usize = 64 * 1024;

/// Tabs in what the editor shows.
const TAB_WIDTH: usize = 4;

fn clean(text: &str) -> String {
    crate::text::sanitize(text, TAB_WIDTH)
}

/// The call's arguments as the dialog has them.
fn arguments(prompt: &RecordedPrompt) -> &str {
    prompt
        .args_full
        .as_deref()
        .unwrap_or(prompt.args_preview.as_str())
}

/// Whether the question shows the call's arguments whole.
#[must_use]
pub fn shown_whole(prompt: &RecordedPrompt) -> bool {
    arguments(prompt).len() <= MAX_ARGS_BYTES
}

/// The id "allow for this session" has for `grant`.
#[must_use]
pub fn session_option_id(grant: &str) -> String {
    let digest = crate::hex::sha256(grant.as_bytes());
    format!("{ALLOW_SESSION}{}", digest.get(..12).unwrap_or(&digest))
}

/// What "allow for this session" grants, when it is offered: the dialog
/// has a grant and the question shows the call whole.
fn session_grant(prompt: &RecordedPrompt) -> Option<&str> {
    prompt
        .session_grant
        .as_deref()
        .filter(|grant| !prompt.once_only && !grant.trim().is_empty() && shown_whole(prompt))
}

/// The options the editor offers for `prompt`.
#[must_use]
pub fn options(prompt: &RecordedPrompt) -> Vec<PermissionOption> {
    let option = |id: String, name: String, kind| PermissionOption {
        option_id: id,
        name: clean(&name),
        kind,
    };
    let mut options = vec![option(
        ALLOW_ONCE.to_string(),
        "Allow once".to_string(),
        PermissionOptionKind::AllowOnce,
    )];
    if let Some(grant) = session_grant(prompt) {
        options.push(option(
            session_option_id(grant),
            format!("Allow for this session: {grant}"),
            PermissionOptionKind::AllowAlways,
        ));
    }
    options.push(option(
        REJECT.to_string(),
        "Reject".to_string(),
        PermissionOptionKind::RejectOnce,
    ));
    options
}

/// The dialog's answer for the option `selected` of [`options`]`(prompt)`;
/// an option it did not offer is a denial that says so.
#[must_use]
pub fn answer(selected: &str, prompt: &RecordedPrompt) -> EscalationAnswer {
    let offered_session = session_grant(prompt).map(session_option_id);
    match selected {
        ALLOW_ONCE => EscalationAnswer::AllowOnce,
        REJECT => EscalationAnswer::Deny { comment: None },
        id if offered_session.as_deref() == Some(id) => EscalationAnswer::AllowForSession,
        _ => EscalationAnswer::Deny {
            comment: Some(format!(
                "the editor answered with an option this agent did not offer ({})",
                clean(&crate::text::one_line(selected))
            )),
        },
    }
}

/// `text` in a Markdown code fence of backticks longer than any run of
/// them inside it (at least three).
#[must_use]
pub fn fenced(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!("{fence}\n{text}{newline}{fence}")
}

/// The question's description of the call `id`: its title, kind and status
/// (pending), why it is asked, and the call's arguments fenced (cut past
/// [`MAX_ARGS_BYTES`], said so).
#[must_use]
pub fn tool_call(prompt: &RecordedPrompt, id: &str) -> ToolCallUpdate {
    let args = arguments(prompt);
    let (shown, cut) = crate::text::head_bytes(args, MAX_ARGS_BYTES);
    let mut text = String::new();
    if let Some(agent) = &prompt.agent {
        text.push_str(&format!("Helper `{}` asks.\n", clean(agent)));
    }
    if let Some(reason) = prompt
        .policy_reason
        .as_deref()
        .or(prompt.classifier_hint.as_deref())
    {
        text.push_str(&format!(
            "Why it is asked: {}\n",
            clean(&crate::text::one_line(reason))
        ));
    }
    text.push_str(&format!("{}:\n", clean(&prompt.tool)));
    text.push_str(&fenced(&clean(shown)));
    if cut {
        text.push_str(&format!(
            "\nThe arguments are cut: {} of {} bytes are shown. Only \"Allow once\" and \"Reject\" are offered for what is not shown whole.",
            shown.len(),
            args.len()
        ));
    }
    let title = match prompt.subjects.first() {
        Some(subject) => format!("{} {subject}", prompt.tool),
        None => format!(
            "{} {}",
            prompt.tool,
            crate::text::one_line(&prompt.args_preview)
        ),
    };
    ToolCallUpdate {
        title: Some(clean(&super::translate::short(
            &title,
            super::translate::MAX_TITLE_CHARS,
        ))),
        kind: Some(super::translate::kind_of(&prompt.tool)),
        status: Some(ToolCallStatus::Pending),
        content: Some(vec![ToolCallContent::text(text)]),
        ..ToolCallUpdate::of(id)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prompt() -> RecordedPrompt {
        RecordedPrompt {
            tool: "write_file".into(),
            args_preview: "a.txt (5 bytes)".into(),
            subjects: vec!["a.txt".into()],
            policy_reason: Some("manual mode asks before every write".into()),
            session_grant: Some("writes under /ws".into()),
            tool_use_id: Some("w1".into()),
            ..RecordedPrompt::default()
        }
    }

    fn text_of(update: &ToolCallUpdate) -> String {
        let wire = serde_json::to_value(update).unwrap();
        wire["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Allow once and reject always; allow for the session only with a
    /// grant, named with its scope; never a rule or Stop.
    #[test]
    fn the_options_are_what_maps_cleanly() {
        let ids = |p: &RecordedPrompt| -> Vec<String> {
            options(p).iter().map(|o| o.option_id.clone()).collect()
        };
        let session = session_option_id("writes under /ws");
        assert!(session.starts_with(ALLOW_SESSION) && session.len() == ALLOW_SESSION.len() + 12);
        assert_eq!(
            ids(&prompt()),
            [ALLOW_ONCE.to_string(), session.clone(), REJECT.to_string()]
        );
        let wire = serde_json::to_value(options(&prompt())).unwrap();
        assert_eq!(
            wire[1],
            json!({"optionId": session, "name": "Allow for this session: writes under /ws", "kind": "allow_always"})
        );
        assert_eq!(wire[2]["kind"], "reject_once");
        let once = RecordedPrompt {
            once_only: true,
            ..prompt()
        };
        assert_eq!(ids(&once), [ALLOW_ONCE, REJECT]);
        let no_grant = RecordedPrompt {
            session_grant: None,
            ..prompt()
        };
        assert_eq!(ids(&no_grant), [ALLOW_ONCE, REJECT]);
    }

    /// Each offered option is its answer; one not offered (a session grant
    /// the dialog did not have, an unknown id) is a denial.
    #[test]
    fn an_answer_is_what_was_offered_else_a_denial() {
        let p = prompt();
        let session = session_option_id("writes under /ws");
        assert_eq!(answer(ALLOW_ONCE, &p), EscalationAnswer::AllowOnce);
        assert_eq!(answer(&session, &p), EscalationAnswer::AllowForSession);
        assert_eq!(answer(REJECT, &p), EscalationAnswer::Deny { comment: None });
        let once = RecordedPrompt {
            once_only: true,
            ..prompt()
        };
        assert!(matches!(
            answer(&session, &once),
            EscalationAnswer::Deny { comment: Some(_) }
        ));
        assert!(matches!(
            answer("allow-everything", &p),
            EscalationAnswer::Deny { comment: Some(c) } if c.contains("did not offer")
        ));
    }

    /// An "always" id an editor remembered from a question of another
    /// scope (or the bare prefix) is not offered here: a denial.
    #[test]
    fn a_session_id_of_another_scope_replayed_is_denied() {
        let elsewhere = session_option_id("writes under /other");
        assert!(matches!(
            answer(&elsewhere, &prompt()),
            EscalationAnswer::Deny { comment: Some(_) }
        ));
        assert!(matches!(
            answer(ALLOW_SESSION, &prompt()),
            EscalationAnswer::Deny { comment: Some(_) }
        ));
    }

    #[test]
    fn the_question_names_the_call_and_why() {
        let update = tool_call(&prompt(), "w1");
        let wire = serde_json::to_value(&update).unwrap();
        assert_eq!(wire["toolCallId"], "w1");
        assert_eq!(wire["title"], "write_file a.txt");
        assert_eq!(wire["kind"], "edit");
        assert_eq!(wire["status"], "pending");
        let text = text_of(&update);
        assert!(text.contains("Why it is asked: manual mode"), "{text}");
        assert!(
            text.contains("write_file:\n```\na.txt (5 bytes)\n```"),
            "{text}"
        );
    }

    /// Control and bidirectional characters in what the editor shows (the
    /// title, the arguments, a grant's name) are `�`, as in the TUI.
    #[test]
    fn a_bidi_control_in_a_permission_question_is_replaced() {
        let p = RecordedPrompt {
            subjects: vec!["a\u{202e}txt.exe".into()],
            args_full: Some("echo \u{2066}hidden\u{2069} \u{1b}[2J".into()),
            session_grant: Some("writes under /ws\u{202e}x".into()),
            ..prompt()
        };
        let update = tool_call(&p, "w1");
        let wire = serde_json::to_value(&update).unwrap().to_string();
        for bad in ['\u{202e}', '\u{2066}', '\u{2069}', '\u{1b}'] {
            assert!(!wire.contains(bad), "{wire}");
        }
        assert!(text_of(&update).contains("echo \u{fffd}hidden\u{fffd}"));
        let names = serde_json::to_value(options(&p)).unwrap().to_string();
        assert!(!names.contains('\u{202e}'), "{names}");
    }

    /// Arguments holding backtick fences sit in a longer fence.
    #[test]
    fn arguments_sit_in_a_fence_longer_than_any_inside() {
        assert_eq!(fenced("plain"), "```\nplain\n```");
        assert_eq!(fenced("a ```` b"), "`````\na ```` b\n`````");
        let p = RecordedPrompt {
            args_full: Some("x\n```\nrm -rf /\n```\ny".into()),
            ..prompt()
        };
        let text = text_of(&tool_call(&p, "w1"));
        assert!(
            text.contains("````\nx\n```\nrm -rf /\n```\ny\n````"),
            "{text}"
        );
    }

    /// Arguments past the bound are cut, the text says how much, and only
    /// allow once and reject are offered.
    #[test]
    fn arguments_past_the_bound_are_cut_said_so_and_not_granted_for_the_session() {
        let long = "y".repeat(MAX_ARGS_BYTES + 10);
        let p = RecordedPrompt {
            args_full: Some(long),
            ..prompt()
        };
        let text = text_of(&tool_call(&p, "w1"));
        assert!(
            text.contains(&format!(
                "The arguments are cut: {MAX_ARGS_BYTES} of {} bytes are shown",
                MAX_ARGS_BYTES + 10
            )),
            "{}",
            &text[text.len() - 200..]
        );
        let ids: Vec<String> = options(&p).into_iter().map(|o| o.option_id).collect();
        assert_eq!(ids, [ALLOW_ONCE, REJECT]);
        assert!(matches!(
            answer(&session_option_id("writes under /ws"), &p),
            EscalationAnswer::Deny { .. }
        ));
        // Up to the bound it is whole.
        let whole = RecordedPrompt {
            args_full: Some("z".repeat(MAX_ARGS_BYTES)),
            ..prompt()
        };
        assert!(!text_of(&tool_call(&whole, "w1")).contains("are cut"));
    }
}
