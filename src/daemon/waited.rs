//! The note for a message the user typed that waited on the agent's own
//! tool calls.
//!
//! The user cannot reach an agent while its call runs: a message typed
//! then waits in the engine for the run's next boundary. The engine gives
//! a host no point at which to add words to an input at delivery
//! (`docs/evidence.md`, "The agent hands long work to helpers"), so the
//! daemon queues a note of its own right behind the message instead. The
//! engine applies the steers waiting at a boundary in the order it
//! admitted them, each its own message in the same model request
//! (`typed_steers::a_note_steered_after_the_user_s_message_during_a_tool_call_follows_it`),
//! so the note follows the user's words, never precedes them.
//!
//! - **When.** A message the user typed into a main agent's open run (a
//!   steer, followed by [`super::activity::typed`]; not a prompt that
//!   starts a run, not a helper's, not a peer's) still queued
//!   [`WAITED_AFTER`] after the daemon forwarded it. At most one note a
//!   run ([`super::activity::Activity::claim_waited`]).
//! - **Never alone.** The engine is asked whether the message is still
//!   queued before the note is steered and again once it is admitted:
//!   a boundary that took the message in between leaves the note to the
//!   next boundary on its own, so it is taken back
//!   (`recall_queued_input`). Taken back too when the user takes the
//!   message back or edits it (`rkat/recall`) or an interrupt returns it
//!   ([`super::activity::Activity::take_waited`]).
//! - **How it reads.** The note is the daemon's: the client shows nothing
//!   for it live (as for the daemon's other notes steered into a run), and
//!   a stored conversation shows it as one dim line
//!   ([`super::composed::composed_input`], [`WAITED_LABEL`]).

use std::sync::Arc;
use std::time::Duration;

use meerkat_core::SessionId;
use meerkat_core::lifecycle::InputId;
use meerkat_mob::{AgentIdentity, MobId};

use super::MOB_ID;
use super::core::Core;

/// How long a message of the user's waits for a request before the note
/// goes behind it.
pub const WAITED_AFTER: Duration = Duration::from_secs(15);

/// The note behind a message of the user's that waited.
pub const WAITED_NOTE: &str = "[rkat-tui] The user's message above has waited over 15 s for your tool calls. Answer the user now. If the work under way needs more long commands or many more steps, hand the rest to an `assign` helper and keep talking with the user.";

/// The line a stored conversation shows in the note's place.
pub const WAITED_LABEL: &str =
    "your message waited on the agent's tool calls: the agent was told to answer you first";

/// Whether the runtime still holds `input` of `session` queued (admitted,
/// not staged for or written into a request).
async fn queued(
    machine: &meerkat_runtime::MeerkatMachine,
    session: &SessionId,
    input: &InputId,
) -> bool {
    use meerkat_runtime::SessionServiceRuntimeExt as _;
    use meerkat_runtime::input_state::InputLifecycleState as Phase;
    match machine.input_state(session, input).await {
        Ok(Some(stored)) => matches!(stored.seed.phase, Phase::Accepted | Phase::Queued),
        Ok(None) => false,
        Err(err) => {
            tracing::debug!(%input, %err, "the waited note: the message's state was not read");
            false
        }
    }
}

/// Take the waited note `note` of `session` back when the runtime still
/// holds it queued (`why`: for the log).
pub(crate) async fn recall(
    machine: &meerkat_runtime::MeerkatMachine,
    session: &SessionId,
    note: &InputId,
    why: &str,
) {
    match machine.recall_queued_input(session, note).await {
        Ok(Some(recall)) if recall.abandoned() => {
            tracing::info!(%note, why, "the waited note was taken back");
        }
        Ok(_) => tracing::debug!(%note, why, "the waited note was not queued any more"),
        Err(err) => tracing::warn!(%note, %err, why, "the waited note was not taken back"),
    }
}

/// How long a message waits before the note goes behind it.
#[derive(Debug, Clone)]
pub struct Wait {
    /// [`WAITED_AFTER`]; tests set less.
    pub after: Duration,
    /// A test's hold: the wait is over only once this is notified too, so
    /// a test orders the decision after what it must follow (a request
    /// that took the message) without a margin on the clock.
    #[cfg(any(test, feature = "test-support"))]
    pub hold: Option<Arc<tokio::sync::Notify>>,
}

impl Wait {
    /// [`WAITED_AFTER`] and nothing else.
    #[must_use]
    pub fn standard() -> Self {
        Self {
            after: WAITED_AFTER,
            #[cfg(any(test, feature = "test-support"))]
            hold: None,
        }
    }

    /// Until the wait for a message forwarded at `sent_at` is over.
    async fn over(&self, sent_at: tokio::time::Instant) {
        tokio::time::sleep_until(sent_at + self.after).await;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hold) = &self.hold {
            hold.notified().await;
        }
    }
}

/// Follow `agent`'s message `input` of the user's, forwarded at
/// `sent_at`: still queued once `wait` is over, the note goes behind it
/// (the module docs).
pub(crate) fn follow(
    core: Arc<Core>,
    machine: Arc<meerkat_runtime::MeerkatMachine>,
    agent: String,
    input: InputId,
    sent_at: tokio::time::Instant,
    wait: Wait,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        wait.over(sent_at).await;
        if !core.activity.still_queued(&agent, &input) {
            return;
        }
        let Some(session) = core.conversations.current(&agent) else {
            return;
        };
        if !queued(&machine, &session, &input).await {
            return;
        }
        let Some((run_session, run)) = core.activity.claim_waited(&agent) else {
            return;
        };
        if run_session != session {
            return;
        }
        let note = {
            let _sending = core.activity.sending(&agent);
            super::agents::steer_member_as(
                &core,
                &MobId::from(MOB_ID),
                AgentIdentity::from(agent.as_str()),
                WAITED_NOTE.to_string(),
            )
            .await
        };
        let note = match note {
            Ok(Some(note)) => note,
            Ok(None) => {
                tracing::warn!(%agent, "the waited note was admitted under no input: it cannot be taken back");
                return;
            }
            Err(err) => {
                tracing::warn!(%agent, error = %err, "the waited note was not sent");
                return;
            }
        };
        tracing::info!(%agent, %run, %input, %note, "the user's message waited on the agent's tool calls: the note goes behind it");
        core.activity.waited_note(&agent, input.clone(), note.clone());
        // A boundary that took the message before the note was admitted
        // would leave the note to the next one, alone.
        if !queued(&machine, &session, &input).await {
            recall(&machine, &session, &note, "the message was taken before it").await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The note reads back as the daemon's line, never as the user's.
    #[test]
    fn the_note_reads_back_as_the_harness_line() {
        assert_eq!(
            crate::daemon::composed::composed_input(WAITED_NOTE),
            Some(WAITED_LABEL)
        );
        assert!(WAITED_NOTE.starts_with("[rkat-tui] The user's message above"));
        assert!(WAITED_NOTE.contains("`assign` helper"));
    }
}
