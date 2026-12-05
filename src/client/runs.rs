//! The runs one turn of a client saw, and when that turn is over: the one
//! rule the TUI's runner (`runner::turn`) and `rkat-tui --acp`
//! ([`crate::acp::turn`]) both end a turn by. Pure state, no I/O.
//!
//! A turn is over on positive evidence only: the daemon said the agent is
//! idle ([`crate::daemon::protocol::IDLE`]) after a run this turn saw end
//! ([`crate::daemon::protocol::IdleNote::last_run`]), and no run it saw
//! start is still open ([`Runs::settled`]). An idle notice of a run before
//! the turn ends nothing.
//!
//! What each client adds stays with it: the TUI waits for its unanswered
//! interrupt calls and its steers on their way, ends a turn though the
//! agent still holds a message (and says so), and has no deadline of its
//! own; ACP waits for its prompt's admission and for nothing held, answers
//! with a stop reason, and settles a moment after an idle notice whose run
//! end it did not see (the editor waits for an answer).

use std::collections::HashSet;

use meerkat_core::RunId;

/// The runs a turn saw.
///
/// A run's events name it (`identity.run_id`); the engine leaves the id out
/// only for an agent not run by its runtime (`live_run_identity` takes
/// `runtime_started_run_id`), which the daemon's agents never are. Such a
/// run is still counted (`anonymous`), so it can never strand the turn: it
/// holds the turn open while it runs, and its end settles the turn on an
/// idle notice naming no run (the daemon names only runs with an id).
#[derive(Debug, Default)]
pub struct Runs {
    /// Started and not ended.
    open: HashSet<RunId>,
    /// Ended in it: the daemon's idle notice names the run it follows.
    ended: HashSet<RunId>,
    /// Runs without an id that started and have not ended.
    anonymous: usize,
    /// Runs without an id that ended.
    anonymous_ended: usize,
    /// The run to stop: the one started (or noted) last.
    current: Option<RunId>,
    /// The run the daemon says is open ([`crate::daemon::protocol::RUNNING`])
    /// whose start and end this client has not seen: it started before the
    /// client's stream opened. A live start of it moves it to `open`; the
    /// daemon's idle notice naming it is its end ([`Runs::idle`]), which
    /// may have fallen before the stream too. Only the TUI notes runs; ACP
    /// follows no run it did not prompt.
    noted: Option<RunId>,
}

/// What the daemon's idle notice says of a turn's runs ([`Runs::idle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Idle {
    /// The turn is over ([`Runs::settled`]).
    pub over: bool,
    /// The notice named the noted run: it ended, unseen here.
    pub noted_ended: bool,
}

impl Runs {
    /// A run started (or resumed), as the stream shows it (`None`: one
    /// without an id, counted all the same). A named run is the run to
    /// stop; another run noted before it has ended unseen (an agent runs
    /// one run at a time).
    pub fn started(&mut self, run: Option<&RunId>) {
        let Some(run) = run else {
            self.anonymous += 1;
            return;
        };
        if let Some(noted) = self.noted.take()
            && noted != *run
        {
            self.ended.insert(noted);
        }
        self.open.insert(run.clone());
        self.current = Some(run.clone());
    }

    /// The daemon noted `run` as open: the run to stop. A run noted before
    /// it has ended.
    pub fn note(&mut self, run: RunId) {
        if let Some(earlier) = self.noted.replace(run.clone())
            && earlier != run
        {
            self.ended.insert(earlier);
        }
        self.current = Some(run);
    }

    /// A run ended (`None`: one without an id).
    pub fn ended(&mut self, run: Option<&RunId>) {
        let Some(run) = run else {
            self.anonymous = self.anonymous.saturating_sub(1);
            self.anonymous_ended += 1;
            return;
        };
        if self.noted.as_ref() == Some(run) {
            self.noted = None;
        }
        self.open.remove(run);
        self.ended.insert(run.clone());
    }

    /// The run to stop: the one started (or noted) last, while it is open.
    #[must_use]
    pub fn current_open(&self) -> Option<&RunId> {
        self.current
            .as_ref()
            .filter(|run| self.open.contains(*run) || self.noted.as_ref() == Some(*run))
    }

    /// Whether the turn saw `run` start or end.
    #[must_use]
    pub fn knows(&self, run: &RunId) -> bool {
        self.open.contains(run) || self.ended.contains(run)
    }

    /// Whether the turn saw `run` end (or the idle notice named it after
    /// it was noted).
    #[must_use]
    pub fn has_ended(&self, run: &RunId) -> bool {
        self.ended.contains(run)
    }

    /// Whether any run of the turn was seen start.
    #[must_use]
    pub fn any_seen(&self) -> bool {
        !self.open.is_empty()
            || !self.ended.is_empty()
            || self.anonymous > 0
            || self.anonymous_ended > 0
    }

    /// Whether a run of the turn was seen end.
    #[must_use]
    pub fn any_ended(&self) -> bool {
        !self.ended.is_empty() || self.anonymous_ended > 0
    }

    /// Whether no run of the turn is open, or noted.
    #[must_use]
    pub fn none_open(&self) -> bool {
        self.open.is_empty() && self.anonymous == 0 && self.noted.is_none()
    }

    /// The runs still open (left stale when the turn is answered anyway).
    #[must_use]
    pub fn still_open(&self) -> (Vec<RunId>, usize) {
        (self.open.iter().cloned().collect(), self.anonymous)
    }

    /// The named runs that ended in the turn, once it is over.
    #[must_use]
    pub fn into_ended(self) -> HashSet<RunId> {
        self.ended
    }

    /// Whether the turn is over given the daemon's idle notice naming
    /// `last_run`: no run of it open or noted, and `last_run` one it saw
    /// end (or, without a name, an unnamed run of it ended).
    #[must_use]
    pub fn settled(&self, last_run: Option<&RunId>) -> bool {
        self.none_open()
            && match last_run {
                Some(run) => self.ended.contains(run),
                None => self.anonymous_ended > 0,
            }
    }

    /// The daemon said the agent is idle after `last_run`: a notice naming
    /// the noted run is that run's end (it may have fallen before this
    /// client's stream opened, so it never shows here); then whether the
    /// turn is over ([`Self::settled`]).
    pub fn idle(&mut self, last_run: Option<&RunId>) -> Idle {
        let noted_ended = last_run.is_some() && self.noted.as_ref() == last_run;
        if noted_ended && let Some(run) = self.noted.take() {
            self.ended.insert(run);
        }
        Idle {
            over: self.settled(last_run),
            noted_ended,
        }
    }

    /// The run started (or noted) last, open or not.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn current(&self) -> Option<&RunId> {
        self.current.as_ref()
    }

    /// The noted run.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn noted(&self) -> Option<&RunId> {
        self.noted.as_ref()
    }

    /// Whether `run` started and has not ended.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn is_open(&self, run: &RunId) -> bool {
        self.open.contains(run)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// The turn is over when the idle notice names a run it saw end and
    /// none is open; a stale notice, or one while a run is open, is not.
    #[test]
    fn a_turn_settles_on_the_idle_after_its_own_run() {
        let mut runs = Runs::default();
        let before = RunId::new();
        let first = RunId::new();
        let second = RunId::new();
        assert!(!runs.settled(Some(&before)), "a run before the turn");
        assert!(!runs.settled(None));
        runs.started(Some(&first));
        assert_eq!(runs.current_open(), Some(&first));
        runs.ended(Some(&first));
        assert_eq!(runs.current_open(), None);
        runs.started(Some(&second));
        assert!(!runs.settled(Some(&first)), "a follow-up run is open");
        runs.ended(Some(&second));
        assert!(runs.settled(Some(&second)));
        assert!(runs.any_seen() && runs.none_open());
        assert!(runs.idle(Some(&second)).over);
        assert!(!runs.idle(Some(&before)).over, "a stale notice");
    }

    /// A run without an id is counted: it holds the turn open while it
    /// runs and settles it when it ends, on a notice naming no run; a
    /// notice naming no run settles nothing when no unnamed run ended.
    #[test]
    fn a_run_without_an_id_does_not_strand_the_turn() {
        let mut runs = Runs::default();
        assert!(!runs.idle(None).over, "no run of the turn ended");
        runs.started(None);
        assert!(!runs.none_open());
        assert!(runs.any_seen() && !runs.any_ended());
        assert!(!runs.settled(None));
        runs.ended(None);
        assert!(runs.none_open() && runs.settled(None));
        assert_eq!(
            runs.idle(None),
            Idle {
                over: true,
                noted_ended: false
            }
        );
        // An unnamed run open holds a named one's notice off too.
        let named = RunId::new();
        runs.started(Some(&named));
        runs.ended(Some(&named));
        runs.started(None);
        assert!(!runs.settled(Some(&named)));
        assert_eq!(runs.still_open(), (Vec::new(), 1));
    }

    /// The noted run is open until the idle notice naming it (its end
    /// unseen here), its own end, or another run's start; it is the run to
    /// stop meanwhile, and a later note ends an earlier one.
    #[test]
    fn a_noted_run_ends_on_the_notice_naming_it() {
        let (earlier, noted) = (RunId::new(), RunId::new());
        let mut runs = Runs::default();
        runs.note(noted.clone());
        assert_eq!(runs.current_open(), Some(&noted));
        assert!(!runs.none_open());
        assert_eq!(
            runs.idle(Some(&earlier)),
            Idle {
                over: false,
                noted_ended: false
            },
            "a notice of an earlier run"
        );
        assert_eq!(
            runs.idle(Some(&noted)),
            Idle {
                over: true,
                noted_ended: true
            }
        );
        assert!(runs.has_ended(&noted) && runs.noted().is_none());
        assert_eq!(runs.current_open(), None);

        // A start of another run ends the noted one; a start of the noted
        // run itself moves it to open.
        let (first, second) = (RunId::new(), RunId::new());
        let mut runs = Runs::default();
        runs.note(first.clone());
        runs.started(Some(&second));
        assert!(runs.has_ended(&first) && runs.is_open(&second));
        assert_eq!(runs.current(), Some(&second));
        let mut runs = Runs::default();
        runs.note(first.clone());
        runs.started(Some(&first));
        assert!(runs.is_open(&first) && runs.noted().is_none());
        runs.ended(Some(&first));
        assert!(runs.settled(Some(&first)));

        // A later note ends the earlier; the noted run's own end ends it.
        let mut runs = Runs::default();
        runs.note(first.clone());
        runs.note(second.clone());
        assert!(runs.has_ended(&first));
        assert_eq!(runs.noted(), Some(&second));
        runs.ended(Some(&second));
        assert!(runs.noted().is_none() && runs.settled(Some(&second)));
        assert!(runs.knows(&first) && runs.knows(&second));
        assert_eq!(runs.into_ended(), HashSet::from([first, second]));
    }
}
