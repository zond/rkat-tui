//! How a run's failure is said: once, and an empty answer in plain words.
//!
//! The engine fails a run whose model call returns no visible text, no
//! image and no tool call (and nothing visible came earlier in the run):
//! it retries the call (`⟳ attempt n/4`), then ends the run with its
//! `llm_empty_response` error (`MeerkatMachine`'s empty-response terminal;
//! not configurable per run or per host). A run nobody typed (another
//! agent's message, a schedule, a helper's ending) whose model has nothing
//! to add ends so too; that is no failure the user needs to act on. And a
//! failed run is reported twice: as the run's `error: …` and as the turn's
//! `turn failed: …`, with the same text.
//!
//! So, per run ([`RunFailures`]): the empty-answer retries draw nothing;
//! the empty answer's failure is one quiet line on a run the user did not
//! start (`the agent had nothing to add to main-ab12's message`, `… (scheduled: nightly)`), one
//! plain error on a run the user started (`the model returned an empty
//! answer 4 times: …`); any failure the run's end said already is not
//! said again by the turn's end.
//!
//! The empty answer is recognised by its typed cause where there is one:
//! a run failed at the first empty answer reports the provider error kind
//! `IncompleteResponse`, whose details carry the stable cause
//! `empty_provider_response` for a natural stop (Meerkat 0.9.21) and the
//! engine's `reason` words for every empty reply (an abnormal stop with
//! nothing in it has the words alone, so they are read too). Only prose
//! says it elsewhere, so there the engine's words are read ([`EMPTY_ANSWER`]):
//! a retry's schedule carries only `RetryableProviderError` and that
//! message, and a run failed after its retries reports only the terminal
//! cause `RetryExhausted`, the retried error in its message.
//!
//! What the last empty reply held is told on the error line of a run the
//! user started (`(last reply: only reasoning, no visible output; stop:
//! end_turn; …)`): the daemon pushes each empty reply's counts under its
//! provider turn's assistant message id ([`EmptyReplies`],
//! `crate::daemon::empty_reply`), and the run's `turn_started` and
//! `retrying` events name the turn it is on, so the reply is the run's by
//! that id, never by a guess. Without the id's reply (a client that
//! attached after it, a reply the daemon could not push) the line says
//! nothing of it. The quiet line stays as it is.

use std::collections::VecDeque;

use meerkat_core::AssistantMessageId;
use meerkat_core::error::LlmProviderErrorKind;
use meerkat_core::event::{AgentErrorReason, AgentErrorReport};
use meerkat_core::{LlmRetryFailureKind, LlmRetrySchedule, TurnTerminalCauseKind};

use crate::daemon::protocol::{EmptyReply, EmptyReplyNote};

/// The engine's words for an empty answer (`AgentError::llm_empty_response`).
pub const EMPTY_ANSWER: &str = "completed without user-visible text, images, or tool calls";

/// Whether a run's failure `report` is the engine's empty answer.
#[must_use]
pub fn is_empty_answer(report: &AgentErrorReport) -> bool {
    match &report.reason {
        Some(AgentErrorReason::LlmProviderError {
            provider_error_kind: LlmProviderErrorKind::IncompleteResponse,
            provider_error,
            ..
        }) => {
            empty_provider_response(provider_error)
                || provider_error
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|reason| reason.contains(EMPTY_ANSWER))
        }
        // After its retries the run's report keeps only the terminal
        // cause (`RetryExhausted`), not the provider's kind: the message
        // is all that says which error was retried.
        Some(AgentErrorReason::TurnTerminalCause {
            cause_kind: TurnTerminalCauseKind::RetryExhausted,
            ..
        }) => report.message.ends_with(EMPTY_ANSWER),
        _ => false,
    }
}

/// Whether an `IncompleteResponse` provider error's details carry the
/// engine's typed cause of a normally stopped reply with no usable output
/// (`empty_provider_response`, Meerkat 0.9.21). The engine sets it only
/// for a natural stop (`end_turn`, a stop sequence); its other empty
/// replies (an abnormal stop with nothing in it) say so in words alone.
fn empty_provider_response(provider_error: &serde_json::Value) -> bool {
    use serde::Deserialize as _;
    provider_error
        .get("cause")
        .filter(|cause| cause.is_string())
        .and_then(|cause| meerkat_core::error::LlmProviderErrorCause::deserialize(cause).ok())
        == Some(meerkat_core::error::LlmProviderErrorCause::EmptyProviderResponse)
}

/// Whether a retry is of an empty answer (only its message says so).
#[must_use]
pub fn is_empty_answer_retry(retry: &LlmRetrySchedule) -> bool {
    retry.failure.kind == LlmRetryFailureKind::RetryableProviderError
        && retry.failure.message.contains(EMPTY_ANSWER)
}

/// What one run's failures have said so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct RunFailures {
    /// Who started the run when the user did not, as the quiet line ends
    /// (` to main-ab12's message`, ` (scheduled: nightly)`); `None`: the
    /// user (or not known).
    pub(super) origin: Option<String>,
    /// This client did not start the run (it joined it: another client's
    /// prompt, or one nobody typed).
    pub(super) remote: bool,
    /// The empty-answer retries not drawn.
    pub(super) empty_retries: u32,
    /// The run's failure was said already: the turn's end says nothing more.
    pub(super) said: bool,
    /// The provider turn the run is on (its last `turn_started` or
    /// `retrying`).
    pub(super) turn: Option<AssistantMessageId>,
}

/// The empty replies kept at most (the oldest goes first): every agent's
/// and helper's reach every client, and only the run's own is read.
const KEPT_REPLIES: usize = 32;

/// The empty replies the daemon pushed lately, by provider turn.
#[derive(Debug, Clone, Default)]
pub(super) struct EmptyReplies(VecDeque<EmptyReplyNote>);

impl EmptyReplies {
    pub(super) fn heard(&mut self, note: EmptyReplyNote) {
        if self.0.len() >= KEPT_REPLIES {
            self.0.pop_front();
        }
        self.0.push_back(note);
    }

    /// The last empty reply of the provider turn `turn`.
    pub(super) fn of(&self, turn: Option<AssistantMessageId>) -> Option<&EmptyReply> {
        let turn = turn?;
        self.0
            .iter()
            .rev()
            .find(|note| note.assistant_message_id == turn)
            .map(|note| &note.reply)
    }
}

/// `n` with its thousands grouped: `1,203`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What an empty reply held, in plain words: its blocks, the stop, the
/// tokens, the provider's own reason. Counts and names only.
pub(super) fn described(reply: &EmptyReply) -> String {
    use crate::text::count;
    let reasoning = reply.reasoning_tokens.unwrap_or(0);
    let shape = if reply.blank_text == 0
        && reply.server_tool == 0
        && (reply.empty_reasoning > 0 || reasoning > 0)
    {
        "only reasoning, no visible output".to_string()
    } else if reply.blocks == 0 {
        "no content".to_string()
    } else {
        let parts: Vec<String> = [
            (reply.blank_text, "blank text block"),
            (reply.empty_reasoning, "empty reasoning block"),
            (reply.server_tool, "server tool block"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| count(n, what))
        .collect();
        format!("{}, no visible output", parts.join(", "))
    };
    let stop = serde_json::to_value(reply.stop)
        .ok()
        .and_then(|stop| stop.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", reply.stop));
    let mut tokens = format!(
        "{} output token{}",
        grouped(reply.output_tokens),
        crate::text::plural(reply.output_tokens)
    );
    if reasoning > 0 {
        tokens.push_str(&format!(", {} of them reasoning", grouped(reasoning)));
    }
    let mut text = format!("last reply: {shape}; stop: {stop}; {tokens}");
    if let Some(reason) = &reply.provider_reason {
        text.push_str(&format!("; provider's reason: {reason}"));
    }
    text
}

impl RunFailures {
    /// A run starts: `origin` started it (`None`: the user); `remote`:
    /// not this client.
    pub(super) fn start(origin: Option<String>, remote: bool) -> Self {
        Self {
            origin,
            remote,
            ..Self::default()
        }
    }

    /// The line an empty answer's failure is said in, and whether it is
    /// an error (a run the user started) or a quiet line; `last`: what the
    /// run's last empty reply held, when it is known by its turn.
    pub(super) fn empty_answer_line(
        &self,
        last: Option<&EmptyReply>,
    ) -> (super::NoticeLevel, String) {
        match &self.origin {
            Some(origin) => (
                super::NoticeLevel::Info,
                format!("the agent had nothing to add{origin}"),
            ),
            None => {
                let calls = self.empty_retries + 1;
                let times = if calls == 1 {
                    "an empty answer".to_string()
                } else {
                    format!("an empty answer {calls} times")
                };
                let last = last.map(|reply| format!(" ({})", described(reply)));
                (
                    super::NoticeLevel::Error,
                    format!(
                        "the model returned {times}{}: send the message again, or switch the model (/model)",
                        last.unwrap_or_default()
                    ),
                )
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use meerkat_core::event::AgentErrorClass;

    fn report(reason: Option<AgentErrorReason>) -> AgentErrorReport {
        AgentErrorReport {
            class: AgentErrorClass::Llm,
            reason,
            message: "x".into(),
        }
    }

    /// The engine's own empty-answer error is recognised by its typed
    /// cause, from its report as the engine makes it; another incomplete
    /// response or another failure is not.
    #[test]
    fn an_empty_answer_is_recognised_by_its_typed_cause() {
        let engine = AgentErrorReport::from_agent_error(
            &meerkat_core::AgentError::llm_empty_response("self_hosted"),
        );
        assert!(is_empty_answer(&engine), "{engine:?}");
        // After the retries (as the rig's engine reports it).
        let exhausted = |message: &str| AgentErrorReport {
            class: AgentErrorClass::Llm,
            reason: Some(AgentErrorReason::TurnTerminalCause {
                outcome: meerkat_core::TurnTerminalOutcome::Failed,
                cause_kind: TurnTerminalCauseKind::RetryExhausted,
            }),
            message: message.into(),
        };
        assert!(is_empty_answer(&exhausted(
            "Terminal failure: Failed (RetryExhausted): retry exhausted: LLM error (anthropic): LLM completed without user-visible text, images, or tool calls"
        )));
        assert!(!is_empty_answer(&exhausted(
            "Terminal failure: Failed (RetryExhausted): retry exhausted: LLM error (anthropic): rate limited"
        )));
        let other = report(Some(AgentErrorReason::LlmProviderError {
            provider_error_kind: LlmProviderErrorKind::IncompleteResponse,
            provider_error_retryability:
                meerkat_core::error::LlmProviderErrorRetryability::Retryable,
            provider_error: serde_json::json!({"reason": "the stream ended early"}),
        }));
        assert!(!is_empty_answer(&other));
        // The stable cause alone is enough (Meerkat 0.9.21), whatever the
        // words; a cause this build does not know is not read as it.
        let caused = |cause: serde_json::Value| {
            report(Some(AgentErrorReason::LlmProviderError {
                provider_error_kind: LlmProviderErrorKind::IncompleteResponse,
                provider_error_retryability:
                    meerkat_core::error::LlmProviderErrorRetryability::Retryable,
                provider_error: serde_json::json!({"reason": "other words", "cause": cause}),
            }))
        };
        assert!(is_empty_answer(&caused(serde_json::json!(
            "empty_provider_response"
        ))));
        assert!(!is_empty_answer(&caused(serde_json::json!(
            "a_future_code"
        ))));
        assert!(!is_empty_answer(&report(None)));
        assert!(!is_empty_answer(&report(Some(
            AgentErrorReason::LlmAuthError
        ))));
    }

    /// A user's run says the empty answer as one plain error with the
    /// count; another's run as one quiet line naming who started it.
    #[test]
    fn the_empty_answer_is_said_by_who_started_the_run() {
        let mut user = RunFailures::start(None, false);
        user.empty_retries = 3;
        let (level, text) = user.empty_answer_line(None);
        assert_eq!(level, super::super::NoticeLevel::Error);
        assert_eq!(
            text,
            "the model returned an empty answer 4 times: send the message again, or switch the model (/model)"
        );
        let peer = RunFailures::start(Some(" to main-ab12's message".into()), true);
        assert_eq!(
            peer.empty_answer_line(Some(&thinking())),
            (
                super::super::NoticeLevel::Info,
                "the agent had nothing to add to main-ab12's message".into()
            )
        );
    }

    fn thinking() -> EmptyReply {
        EmptyReply {
            provider: "openai".into(),
            model: "a-model".into(),
            stop: meerkat_core::StopReason::EndTurn,
            blocks: 1,
            blank_text: 0,
            empty_reasoning: 1,
            server_tool: 0,
            output_tokens: 1_250,
            reasoning_tokens: Some(1_203),
            provider_reason: None,
        }
    }

    fn turn(n: u8) -> AssistantMessageId {
        serde_json::from_value(serde_json::json!(format!(
            "0190f000-0000-7000-8000-0000000000{n:02x}"
        )))
        .unwrap()
    }

    /// A user's run says what its last empty reply held, in counts and
    /// names; each shape in its own words.
    #[test]
    fn the_last_empty_reply_is_said_in_plain_words() {
        let mut user = RunFailures::start(None, false);
        user.empty_retries = 3;
        assert_eq!(
            user.empty_answer_line(Some(&thinking())).1,
            "the model returned an empty answer 4 times (last reply: only reasoning, no visible output; stop: end_turn; 1,250 output tokens, 1,203 of them reasoning): send the message again, or switch the model (/model)"
        );
        let nothing = EmptyReply {
            blocks: 0,
            empty_reasoning: 0,
            output_tokens: 0,
            reasoning_tokens: None,
            ..thinking()
        };
        assert_eq!(
            described(&nothing),
            "last reply: no content; stop: end_turn; 0 output tokens"
        );
        let blank = EmptyReply {
            blocks: 3,
            blank_text: 1,
            empty_reasoning: 0,
            server_tool: 2,
            output_tokens: 1,
            reasoning_tokens: Some(0),
            stop: meerkat_core::StopReason::MaxTokens,
            provider_reason: Some("SAFETY".into()),
            ..thinking()
        };
        assert_eq!(
            described(&blank),
            "last reply: 1 blank text block, 2 server tool blocks, no visible output; stop: max_tokens; 1 output token; provider's reason: SAFETY"
        );
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(grouped(999), "999");
    }

    /// The reply is the run's only by its turn's id: another turn's, or
    /// none, says nothing.
    #[test]
    fn an_empty_reply_is_the_run_s_only_by_its_turn() {
        let mut replies = EmptyReplies::default();
        replies.heard(EmptyReplyNote {
            assistant_message_id: turn(1),
            reply: thinking(),
        });
        assert_eq!(replies.of(Some(turn(1))), Some(&thinking()));
        assert_eq!(replies.of(Some(turn(2))), None);
        assert_eq!(replies.of(None), None);
        for n in 2..=(u8::try_from(KEPT_REPLIES).unwrap() + 1) {
            replies.heard(EmptyReplyNote {
                assistant_message_id: turn(n),
                reply: thinking(),
            });
        }
        assert_eq!(replies.of(Some(turn(1))), None, "the oldest went first");
    }
}
