//! A compaction the engine's runtime refused to save because the agent's
//! session had no runtime placement on record
//! (`CompactionHandoffRefusal::RuntimeBindingAbsent`, typed on the
//! engine's `CompactionFailed` event; no text is matched), repaired by the
//! daemon without the user doing anything.
//!
//! The engine sets a mob member's placement only in the mob's spawn,
//! respawn and revival transitions (their routed `RequestRuntimeBinding`);
//! a member left without one keeps working, but every compaction of it is
//! refused (`docs/evidence.md`, "A compaction the runtime refused to
//! save"). The repair seats the agent again on its own conversation
//! ([`super::agents::Agents::reseat`]: the engine retires the member and
//! spawns it again on the same session, a fresh spawn whose
//! `CommitSpawnMembershipFresh` requests the binding), as a model switch
//! to a model the agent had no profile for already does.
//!
//! - **When.** Once the agent is idle ([`super::activity::Activity::when_idle`]):
//!   no run open, no input on its way, none held by the runtime (an
//!   input it still holds runs first: the repair waits for the next
//!   idleness), and no helper seated for its conversation (a reseat stops
//!   them: it waits until none is). A refusal during a run waits for the
//!   run's end. The reseat decides again with the agent's input gate shut
//!   ([`super::seat_gate`]): a run open or input held then (a message the
//!   user sent as the repair began) refuses it, retiring nothing, and the
//!   next idleness repairs; a message sent after that waits for the seat
//!   and runs on the seated agent.
//! - **Once.** Once per agent for this cause in a daemon's life
//!   ([`Placement`]): a refusal after the repair, or after a failed one,
//!   is not repaired again.
//! - **What the user sees.** Nothing for the first refusal: a client
//!   never draws this refusal from the agent's stream, only what
//!   [`super::protocol::COMPACTION_REFUSED`] says. The repair is
//!   [`CompactionRefusal::Repairing`], then [`CompactionRefusal::Done`]:
//!   the reseat ends the agent's event stream, and a client opens it again
//!   once told it is over (not at the stream's end: the member is not
//!   seated in between), without a word. A refusal after the repair, or a failed
//!   repair, is [`CompactionRefusal::NotSaved`]: the plain line with
//!   what to do (`ui::transcript::notices::compaction_not_saved`), which
//!   a client shows once until a compaction completes or the
//!   conversation changes. So is a refusal that comes again while the
//!   repair waits for the agent's helpers.
//! - **What is kept.** The conversation (the same session), the agent's
//!   name, and its wiring to the workspace's other agents (restored after
//!   the seat, as after any switch). Helpers are never stopped for it.
//! - **Helpers.** A helper's refusal is logged only
//!   (`mobs::follow`): a single-use helper ends with its task, and a
//!   reseat of a helper is not something the daemon does.
//!
//! The daemon's log has what it saw and did (warn: the agent, the
//! session, the engine's words, the repair's outcome); the audit log a
//! `compaction_refused` and a `compaction_repair` line.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use meerkat_core::SessionId;
use meerkat_core::event::{CompactionFailureReason, CompactionPreservedHistoryFit};
use meerkat_core::memory::CompactionHandoffRefusal;

use super::agents::Agents;
use super::protocol::{COMPACTION_REFUSED, CompactionRefusal, CompactionRefusedNote};

/// How far the repair of one agent got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// A refusal was seen: the repair waits for the agent to be idle.
    Owed,
    /// The agent was idle with a helper seated: the repair waits for a
    /// later idleness with none.
    Postponed,
    /// The agent is being seated again.
    Repairing,
    /// It was seated again.
    Repaired,
    /// Seating it again failed.
    Failed,
}

/// What a refusal means now ([`Placement::refused`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// The first: repair the agent once it is idle.
    Repair,
    /// A repair is owed or under way: nothing more.
    Wait,
    /// Repaired already, failed, or held off by helpers: tell the user.
    Tell,
}

/// Each agent's repair, by name, for the daemon's life.
#[derive(Debug, Default)]
pub struct Placement {
    agents: parking_lot::Mutex<HashMap<String, Stage>>,
}

impl Placement {
    /// A refusal of `agent`'s compaction for want of a placement.
    pub fn refused(&self, agent: &str) -> Seen {
        let mut agents = self.agents.lock();
        match agents.get(agent) {
            None => {
                agents.insert(agent.to_string(), Stage::Owed);
                Seen::Repair
            }
            Some(Stage::Owed | Stage::Repairing) => Seen::Wait,
            Some(Stage::Postponed | Stage::Repaired | Stage::Failed) => Seen::Tell,
        }
    }

    fn set(&self, agent: &str, stage: Stage) {
        self.agents.lock().insert(agent.to_string(), stage);
    }

    /// The agent moved to another conversation before its repair: that
    /// conversation's seat placed it, so nothing is owed.
    fn forget(&self, agent: &str) {
        self.agents.lock().remove(agent);
    }

    /// How far `agent`'s repair got (`None`: none was owed).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn stage(&self, agent: &str) -> Option<Stage> {
        self.agents.lock().get(agent).copied()
    }
}

/// Whether `reason` is the refusal this module repairs.
#[must_use]
pub fn is_unplaced(reason: &CompactionFailureReason) -> bool {
    matches!(
        reason,
        CompactionFailureReason::ProjectionHandoffRefused {
            refusal: CompactionHandoffRefusal::RuntimeBindingAbsent,
            ..
        }
    )
}

/// `agent`'s compaction on `session` was refused with `reason`
/// ([`is_unplaced`]): logged and audited; repaired once the agent is idle
/// the first time, told to its clients after that.
pub fn refused(
    agents: &Arc<Agents>,
    agent: &str,
    session: &SessionId,
    reason: &CompactionFailureReason,
) {
    let over_window = matches!(
        reason,
        CompactionFailureReason::ProjectionHandoffRefused {
            preserved_history: CompactionPreservedHistoryFit::OverWindow,
            ..
        }
    );
    let seen = agents.placement().refused(agent);
    tracing::warn!(%agent, %session, refusal = %reason, now = ?seen, "the runtime refused to save a compaction: the agent's session has no runtime placement");
    audit(
        agents,
        agent,
        "compaction_refused",
        format!("{session}: {reason} ({seen:?})"),
    );
    match seen {
        Seen::Repair => when_idle(Arc::downgrade(agents), agent, session, over_window, true),
        Seen::Wait => {}
        Seen::Tell => tell(
            agents,
            agent,
            session,
            CompactionRefusal::NotSaved { over_window },
        ),
    }
}

/// Repair `agent` when it is next idle (`now`: also when it is idle now).
fn when_idle(agents: Weak<Agents>, agent: &str, session: &SessionId, over_window: bool, now: bool) {
    let Some(live) = agents.upgrade() else {
        return;
    };
    let name = agent.to_string();
    let session = session.clone();
    live.core().activity.when_idle(
        agent,
        now,
        Box::new(move |note| {
            let held = note.held;
            tokio::spawn(repair(agents, name, session, over_window, held));
        }),
    );
}

/// Seat `agent` again on `session` if it is still there and nothing would
/// be lost; else wait for the next idleness.
async fn repair(
    agents: Weak<Agents>,
    agent: String,
    session: SessionId,
    over_window: bool,
    held: usize,
) {
    let Some(live) = agents.upgrade() else {
        return;
    };
    let core = live.core();
    if core.conversations.current(&agent).as_ref() != Some(&session) {
        tracing::info!(%agent, %session, "the agent moved to another conversation before its compaction repair: its new seat placed it");
        live.placement().forget(&agent);
        return;
    }
    if held > 0 {
        tracing::info!(%agent, %session, held, "the compaction repair waits: the runtime still holds input of the agent's");
        when_idle(agents, &agent, &session, over_window, false);
        return;
    }
    let helpers = crate::mobs::seated_for(&core.state, &core.registry, &session).await;
    if !helpers.is_empty() {
        tracing::info!(%agent, %session, helpers = helpers.len(), "the compaction repair waits: helpers are seated for the agent's conversation");
        live.placement().set(&agent, Stage::Postponed);
        when_idle(agents, &agent, &session, over_window, false);
        return;
    }
    live.placement().set(&agent, Stage::Repairing);
    tell(&live, &agent, &session, CompactionRefusal::Repairing);
    let reseated = reseat(&live, &agent).await;
    match reseated {
        Ok(()) => {
            tracing::warn!(%agent, %session, "the agent was seated again on its conversation (re-placed) after its compaction was refused for want of a runtime placement");
            live.placement().set(&agent, Stage::Repaired);
            audit(
                &live,
                &agent,
                "compaction_repair",
                format!("{session}: seated again"),
            );
            tell(&live, &agent, &session, CompactionRefusal::Done);
        }
        Err(super::conversations::SwitchError::Running) => {
            // A run started since, or the runtime holds input (nothing was
            // retired): the next idleness. The clients told it was under way open the
            // agent's stream again.
            tracing::info!(%agent, %session, "the compaction repair waits: a run started or input is held");
            live.placement().set(&agent, Stage::Owed);
            tell(&live, &agent, &session, CompactionRefusal::Done);
            when_idle(agents, &agent, &session, over_window, false);
        }
        Err(err) => {
            tracing::warn!(%agent, %session, error = %err, "seating the agent again after its refused compaction failed");
            live.placement().set(&agent, Stage::Failed);
            audit(
                &live,
                &agent,
                "compaction_repair",
                format!("{session}: failed: {err}"),
            );
            tell(
                &live,
                &agent,
                &session,
                CompactionRefusal::NotSaved { over_window },
            );
        }
    }
}

/// [`Agents::reseat`] (a test may make it fail).
async fn reseat(
    agents: &Arc<Agents>,
    agent: &str,
) -> Result<(), super::conversations::SwitchError> {
    #[cfg(any(test, feature = "test-support"))]
    if agents.core().probe.repair_fails() {
        return Err(super::conversations::SwitchError::NoSession);
    }
    agents.reseat(agent).await.map(drop)
}

fn tell(agents: &Agents, agent: &str, session: &SessionId, now: CompactionRefusal) {
    agents.core().decisions.broadcast(
        COMPACTION_REFUSED,
        &CompactionRefusedNote {
            agent: agent.to_string(),
            session_id: session.clone(),
            now,
        },
    );
}

fn audit(agents: &Agents, agent: &str, event: &str, detail: String) {
    if let Some(log) = &agents.core().audit {
        log.write(&super::audit::Line::event(event, detail).of_agent(agent));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first refusal is repaired; one while the repair is owed or
    /// under way adds nothing; one after it (repaired, failed, or held
    /// off by helpers) is told, and never repaired again.
    #[test]
    fn a_refusal_is_repaired_once_and_told_after_that() {
        let placement = Placement::default();
        assert_eq!(placement.refused("a"), Seen::Repair);
        assert_eq!(placement.refused("a"), Seen::Wait);
        placement.set("a", Stage::Repairing);
        assert_eq!(placement.refused("a"), Seen::Wait);
        placement.set("a", Stage::Repaired);
        assert_eq!(placement.refused("a"), Seen::Tell);
        assert_eq!(placement.refused("a"), Seen::Tell);
        assert_eq!(placement.stage("a"), Some(Stage::Repaired));
        assert_eq!(placement.refused("b"), Seen::Repair);
        placement.set("b", Stage::Failed);
        assert_eq!(placement.refused("b"), Seen::Tell);
        assert_eq!(placement.refused("c"), Seen::Repair);
        placement.set("c", Stage::Postponed);
        assert_eq!(placement.refused("c"), Seen::Tell);
        placement.forget("c");
        assert_eq!(placement.refused("c"), Seen::Repair);
    }

    /// Only the typed missing placement is this module's: another
    /// refusal, or another failure, is not.
    #[test]
    fn only_a_missing_placement_is_repaired() {
        use meerkat_core::memory::CompactionCommitCoordinationError as Error;
        let refused = |refusal| {
            CompactionFailureReason::projection_handoff_refused(
                &Error::refused(refusal, "test"),
                CompactionPreservedHistoryFit::Unclassified,
                1,
            )
        };
        assert!(is_unplaced(&refused(
            CompactionHandoffRefusal::RuntimeBindingAbsent
        )));
        assert!(!is_unplaced(&refused(
            CompactionHandoffRefusal::RuntimeEpochRetired
        )));
        assert!(!is_unplaced(&CompactionFailureReason::EmptySummary));
    }
}
