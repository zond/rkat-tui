//! One `session/prompt`'s answer as the daemon reports its turn. Pure
//! state, no I/O.
//!
//! The runs the turn saw and when it is over are the rule the TUI ends its
//! turns by ([`crate::client::runs`]): the daemon said the agent is idle
//! (`rkat/idle`) after a run this turn saw end, and no run it saw start is
//! still open. What is the protocol's stays here: the stop reason, from the
//! last run's end (the run's last model response, `max_tokens` or
//! `refusal`; the engine's turn limit, `max_turn_requests`; a
//! cancellation; or a failure, an error answer); the answer after a grace
//! when the agent is idle but the turn's end was not seen (an editor waits
//! for an answer, where the TUI waits for the daemon's next notice); and
//! the runs an answered turn left open ([`Stale`]: the TUI shows their late
//! events as a turn of their own, an editor must not take them for its
//! next prompt's).

use std::collections::HashSet;

use super::schema::StopReason;
use crate::client::runs::Runs;
use meerkat_core::{AgentErrorClass, RunId};

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// It completed; with its last model response's stop reason.
    Completed(Option<meerkat_core::StopReason>),
    /// It failed.
    Failed {
        class: AgentErrorClass,
        message: String,
    },
}

/// What one prompt's answer is made of: the runs its turn saw (the shared
/// [`Runs`]) and how the last of them ended.
#[derive(Debug, Default)]
pub struct Answer {
    /// The runs the turn saw.
    pub runs: Runs,
    /// How the last run that ended ended.
    last_end: Option<RunEnd>,
    /// The stop reason of the current run's last model response.
    llm_stop: Option<meerkat_core::StopReason>,
}

/// What the daemon's idle notice means for an open, admitted turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnIdle {
    /// The turn is over: its answer.
    Settle(Result<StopReason, String>),
    /// The agent is idle but the turn's end was not seen here: wait a
    /// moment for its end event (it may come after the notice), then
    /// [`Answer::after_grace`].
    Grace,
}

impl Answer {
    /// A run started (`None`: one without an id, counted all the same).
    pub fn started(&mut self, run: Option<&RunId>) {
        self.llm_stop = None;
        self.runs.started(run);
    }

    /// A model response of the current run stopped for `stop`.
    pub fn llm_stopped(&mut self, stop: meerkat_core::StopReason) {
        self.llm_stop = Some(stop);
    }

    /// A run ended. A completed run's end takes the stop reason of its last
    /// model response.
    pub fn ended(&mut self, run: Option<&RunId>, end: RunEnd) {
        self.runs.ended(run);
        self.last_end = Some(match end {
            RunEnd::Completed(None) => RunEnd::Completed(self.llm_stop.take()),
            other => other,
        });
    }

    /// The daemon said the agent is idle after `last_run`, with the turn's
    /// prompt admitted (so nothing of it is still pending there): settled
    /// when the shared rule says the turn is over ([`Runs::idle`]), else a
    /// grace for its end event.
    pub fn on_idle(&mut self, last_run: Option<&RunId>, cancelled: bool) -> OnIdle {
        if self.runs.idle(last_run).over {
            OnIdle::Settle(self.outcome(cancelled))
        } else {
            OnIdle::Grace
        }
    }

    /// The grace after an idle notice ran out and the turn is still open:
    /// answered as honestly as what was seen allows. `end_turn` (or the
    /// last end's reason) only when a run of the turn was seen end and none
    /// is open; `cancelled` when the client cancelled; otherwise an error
    /// saying the end was not seen.
    ///
    /// # Errors
    ///
    /// Why the turn is answered without its end.
    pub fn after_grace(&self, cancelled: bool) -> Result<StopReason, String> {
        if self.runs.any_ended() && self.runs.none_open() {
            return self.outcome(cancelled);
        }
        if cancelled {
            return Ok(StopReason::Cancelled);
        }
        Err("the agent is idle, but the end of this prompt's run was not seen here (its events were lost); the answer above may be incomplete".to_string())
    }

    /// The prompt's answer: its stop reason, or why it failed. `cancelled`:
    /// the client cancelled the turn (whatever its runs did then).
    ///
    /// # Errors
    ///
    /// The failed run's message.
    pub fn outcome(&self, cancelled: bool) -> Result<StopReason, String> {
        if cancelled {
            return Ok(StopReason::Cancelled);
        }
        match &self.last_end {
            None | Some(RunEnd::Completed(None)) => Ok(StopReason::EndTurn),
            Some(RunEnd::Completed(Some(stop))) => Ok(stop_reason(*stop)),
            Some(RunEnd::Failed { class, message }) => match class {
                AgentErrorClass::Cancelled => Ok(StopReason::Cancelled),
                AgentErrorClass::MaxTurns => Ok(StopReason::MaxTurnRequests),
                AgentErrorClass::MaxTokens => Ok(StopReason::MaxTokens),
                AgentErrorClass::ContentFiltered => Ok(StopReason::Refusal),
                _ => Err(message.clone()),
            },
        }
    }
}

/// The ACP stop reason of a model response's `stop`.
#[must_use]
pub fn stop_reason(stop: meerkat_core::StopReason) -> StopReason {
    match stop {
        meerkat_core::StopReason::MaxTokens => StopReason::MaxTokens,
        meerkat_core::StopReason::Refusal | meerkat_core::StopReason::ContentFilter => {
            StopReason::Refusal
        }
        meerkat_core::StopReason::Cancelled => StopReason::Cancelled,
        _ => StopReason::EndTurn,
    }
}

/// Runs of an earlier prompt still open when it was answered anyway (a
/// cancel the run did not confirm in time). Their late events belong to no
/// later prompt: a session runs one run at a time, so while one of them is
/// open every event is its, and its end is its own; a new run's start
/// means they are over.
///
/// ACP's own: the TUI keeps no such set. It follows every run of its
/// agent, so an unconfirmed run's late events show as a turn of their own
/// there; here no turn opens without a prompt, and the next prompt must not
/// take them for its own.
#[derive(Debug, Default)]
pub struct Stale {
    open: HashSet<RunId>,
    anonymous: usize,
}

impl Stale {
    /// Add the runs `runs` left open.
    pub fn left_by(&mut self, runs: &Runs) {
        let (open, anonymous) = runs.still_open();
        self.open.extend(open);
        self.anonymous += anonymous;
    }

    /// Whether `event` is a stale run's (and is dropped).
    pub fn takes(&mut self, event: &meerkat_core::AgentEvent) -> bool {
        use meerkat_core::AgentEvent;
        let any = !self.open.is_empty() || self.anonymous > 0;
        match event {
            AgentEvent::RunStarted { .. } => {
                // A new run: the stale ones are over (their ends were lost).
                self.open.clear();
                self.anonymous = 0;
                false
            }
            AgentEvent::RunCompleted { identity, .. } | AgentEvent::RunFailed { identity, .. } => {
                match &identity.run_id {
                    Some(run) => self.open.remove(run),
                    None if self.anonymous > 0 => {
                        self.anonymous -= 1;
                        true
                    }
                    None => false,
                }
            }
            _ => any,
        }
    }

    /// Whether the daemon's idle notice naming `last_run` is about a stale
    /// run (it ends them all: the agent is idle).
    pub fn idle_after(&mut self, last_run: Option<&RunId>) -> bool {
        let stale = last_run.is_some_and(|run| self.open.contains(run));
        self.open.clear();
        self.anonymous = 0;
        stale
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// When the turn is over is the shared rule's
    /// (`crate::client::runs::tests::a_turn_settles_on_the_idle_after_its_own_run`):
    /// the answer settles on it, its events recorded through [`Answer`].
    #[test]
    fn an_answer_settles_on_the_idle_after_its_own_run() {
        let mut runs = Answer::default();
        let before = RunId::new();
        let (first, second) = (RunId::new(), RunId::new());
        assert_eq!(runs.on_idle(Some(&before), false), OnIdle::Grace);
        runs.started(Some(&first));
        assert_eq!(runs.runs.current_open(), Some(&first));
        runs.ended(Some(&first), RunEnd::Completed(None));
        assert_eq!(runs.runs.current_open(), None);
        runs.started(Some(&second));
        assert_eq!(runs.on_idle(Some(&first), false), OnIdle::Grace);
        runs.ended(Some(&second), RunEnd::Completed(None));
        assert_eq!(
            runs.on_idle(Some(&second), false),
            OnIdle::Settle(Ok(StopReason::EndTurn))
        );
    }

    #[test]
    fn the_stop_reason_is_the_last_run_s_end() {
        let run = RunId::new();
        let end = |end: RunEnd, llm: Option<meerkat_core::StopReason>| {
            let mut runs = Answer::default();
            runs.started(Some(&run));
            if let Some(stop) = llm {
                runs.llm_stopped(stop);
            }
            runs.ended(Some(&run), end);
            runs
        };
        let done = end(
            RunEnd::Completed(None),
            Some(meerkat_core::StopReason::EndTurn),
        );
        assert_eq!(done.outcome(false), Ok(StopReason::EndTurn));
        assert_eq!(done.outcome(true), Ok(StopReason::Cancelled));
        let cut = end(
            RunEnd::Completed(None),
            Some(meerkat_core::StopReason::MaxTokens),
        );
        assert_eq!(cut.outcome(false), Ok(StopReason::MaxTokens));
        let refused = end(
            RunEnd::Completed(None),
            Some(meerkat_core::StopReason::Refusal),
        );
        assert_eq!(refused.outcome(false), Ok(StopReason::Refusal));
        let failed = |class| RunEnd::Failed {
            class,
            message: "boom".into(),
        };
        assert_eq!(
            end(failed(AgentErrorClass::Cancelled), None).outcome(false),
            Ok(StopReason::Cancelled)
        );
        assert_eq!(
            end(failed(AgentErrorClass::MaxTurns), None).outcome(false),
            Ok(StopReason::MaxTurnRequests)
        );
        assert_eq!(
            end(failed(AgentErrorClass::Llm), None).outcome(false),
            Err("boom".to_string())
        );
        assert_eq!(Answer::default().outcome(false), Ok(StopReason::EndTurn));
    }

    /// A run without an id is counted: it holds the turn open while it
    /// runs and settles it when it ends.
    #[test]
    fn a_run_without_an_id_does_not_strand_the_turn() {
        let mut runs = Answer::default();
        runs.started(None);
        assert!(!runs.runs.none_open());
        assert!(!runs.runs.settled(None));
        assert_eq!(runs.on_idle(None, false), OnIdle::Grace);
        runs.ended(None, RunEnd::Completed(None));
        assert!(runs.runs.none_open() && runs.runs.settled(None));
        assert_eq!(
            runs.on_idle(None, false),
            OnIdle::Settle(Ok(StopReason::EndTurn))
        );
    }

    /// The idle notice with the turn's end unseen waits a grace; after it
    /// the answer is honest: the last end seen when there was one,
    /// `cancelled` when cancelled, else an error naming the lost end.
    #[test]
    fn an_idle_agent_without_the_turns_end_seen_settles_honestly() {
        let run = RunId::new();
        let mut runs = Answer::default();
        assert_eq!(runs.on_idle(Some(&run), false), OnIdle::Grace);
        let unseen = runs.after_grace(false).unwrap_err();
        assert!(unseen.contains("was not seen"), "{unseen}");
        assert_eq!(runs.after_grace(true), Ok(StopReason::Cancelled));
        // Its start seen, its end lost: still not an end_turn.
        runs.started(Some(&run));
        assert_eq!(runs.on_idle(Some(&run), false), OnIdle::Grace);
        assert!(runs.after_grace(false).is_err());
        runs.ended(Some(&run), RunEnd::Completed(None));
        assert_eq!(
            runs.on_idle(Some(&run), false),
            OnIdle::Settle(Ok(StopReason::EndTurn))
        );
        // A follow-up's end seen, the notice naming an earlier run.
        let other = RunId::new();
        assert_eq!(runs.on_idle(Some(&other), false), OnIdle::Grace);
        assert_eq!(runs.after_grace(false), Ok(StopReason::EndTurn));
    }

    fn identity(run: &RunId) -> meerkat_core::types::TranscriptMessageIdentity {
        meerkat_core::types::TranscriptMessageIdentity {
            run_id: Some(run.clone()),
            ..Default::default()
        }
    }

    fn started(run: &RunId) -> meerkat_core::AgentEvent {
        meerkat_core::AgentEvent::RunStarted {
            session_id: meerkat_core::SessionId::new(),
            identity: identity(run),
            input: meerkat_core::types::RunInput::PendingToolResults,
            request_reasoning: None,
            reasoning_effort: None,
        }
    }

    fn completed(run: &RunId) -> meerkat_core::AgentEvent {
        meerkat_core::AgentEvent::RunCompleted {
            session_id: meerkat_core::SessionId::new(),
            identity: identity(run),
            result: String::new(),
            structured_output: None,
            extraction_required: false,
            usage: Default::default(),
            terminal_cause_kind: None,
            assistant_message_id: None,
        }
    }

    /// The late events of a run left open by a forced `cancelled` are
    /// dropped (its end too), never taken for the next prompt's; a new
    /// run's start, or the agent's idle, ends them.
    #[test]
    fn a_stale_runs_late_events_after_a_forced_cancel_are_dropped() {
        let old = RunId::new();
        let mut first = Runs::default();
        first.started(Some(&old));
        let mut stale = Stale::default();
        stale.left_by(&first);
        let delta = meerkat_core::AgentEvent::TextDelta {
            delta: "late".into(),
            assistant_message_id: None,
        };
        assert!(stale.takes(&delta));
        assert!(stale.takes(&completed(&old)), "its end is its own");
        assert!(!stale.takes(&delta), "over: later events are the turn's");
        // Left open again; a new run's start ends it.
        stale.left_by(&first);
        let new = RunId::new();
        assert!(!stale.takes(&started(&new)));
        assert!(!stale.takes(&delta));
        // An idle notice naming the stale run is not the new turn's.
        stale.left_by(&first);
        assert!(stale.idle_after(Some(&old)));
        assert!(!stale.idle_after(Some(&new)));
    }
}
