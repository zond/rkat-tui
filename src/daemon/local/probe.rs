//! What tests observe and hold in the local methods: one [`Probe`] in
//! [`Local`], one call at each point it observes, and the methods the
//! tests call.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Local;
use crate::daemon::protocol::Interrupted;

/// The local methods' test observations and holds.
#[derive(Debug, Default)]
pub(super) struct Probe {
    /// How many times each engine method was forwarded.
    forwarded: parking_lot::Mutex<HashMap<String, usize>>,
    /// A mode change waits on it before its note.
    mode_hold: Arc<tokio::sync::RwLock<()>>,
    /// Every `rkat/interrupt`'s answer, in order.
    interrupts: parking_lot::Mutex<Vec<Interrupted>>,
    /// How many prompts waited for a mode change.
    mode_waits: AtomicU64,
    /// How many syncs of a settings file ended.
    settings_syncs: AtomicU64,
    /// A cancelled `/btw` waits on it before its answer.
    btw_cancel_hold: Arc<tokio::sync::RwLock<()>>,
    /// How many cancelled `/btw`s got past [`Self::btw_cancel_hold`].
    btw_cancels: AtomicU64,
}

impl Probe {
    /// The proxy forwards a request of the engine method `method`.
    pub(super) fn forwarding(&self, method: &str) {
        *self.forwarded.lock().entry(method.to_string()).or_insert(0) += 1;
    }

    /// A mode change is about to note itself: held while a test holds
    /// [`Local::hold_mode_notes`].
    pub(super) async fn mode_note(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.mode_hold.read().await
    }

    /// A prompt waits for a mode change to end.
    pub(super) fn mode_wait(&self) {
        self.mode_waits.fetch_add(1, Ordering::SeqCst);
    }

    /// A sync of a settings file ended (its notices sent).
    pub(super) fn settings_synced(&self) {
        self.settings_syncs.fetch_add(1, Ordering::SeqCst);
    }

    /// An `rkat/interrupt` answered `answer`.
    pub(super) fn interrupted(&self, answer: &Interrupted) {
        self.interrupts.lock().push(answer.clone());
    }

    /// A cancelled `/btw` is about to answer: held while a test holds
    /// [`Local::hold_cancelled_btws`], counted once past.
    pub(super) async fn btw_cancelled(&self) {
        drop(self.btw_cancel_hold.read().await);
        self.btw_cancels.fetch_add(1, Ordering::SeqCst);
    }
}

impl Local {
    /// Tests: hold every mode change before its note until the guard is
    /// dropped.
    pub async fn hold_mode_notes(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.probe.mode_hold).write_owned().await
    }

    /// Tests: hold the answer of every cancelled `/btw` (its `rkat/btw`'s
    /// "cancelled") until the guard is dropped.
    pub async fn hold_cancelled_btws(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.probe.btw_cancel_hold).write_owned().await
    }

    /// Tests: how many cancelled `/btw`s answered (past
    /// [`Self::hold_cancelled_btws`]).
    #[must_use]
    pub fn cancelled_btws(&self) -> u64 {
        self.probe.btw_cancels.load(Ordering::SeqCst)
    }

    /// Tests: how many prompts waited for a mode change to end.
    #[must_use]
    pub fn mode_waits(&self) -> u64 {
        self.probe.mode_waits.load(Ordering::SeqCst)
    }

    /// Tests: how many syncs of a settings file ended (the watcher's, after
    /// a file changed, its notices sent).
    #[must_use]
    pub fn settings_syncs_for_test(&self) -> u64 {
        self.probe.settings_syncs.load(Ordering::SeqCst)
    }

    /// Tests: every interrupt's answer, in order.
    #[must_use]
    pub fn interrupts(&self) -> Vec<Interrupted> {
        self.probe.interrupts.lock().clone()
    }

    /// How many requests of the engine method `method` the clients sent
    /// through the proxy (tests: what a client polls).
    #[must_use]
    pub fn forwarded(&self, method: &str) -> usize {
        self.probe
            .forwarded
            .lock()
            .get(method)
            .copied()
            .unwrap_or(0)
    }

    /// Tests: leave `agent`'s session as a failed durable commit does
    /// (the engine's own test hook: its registration needs a reload, so
    /// the next send is refused with `MemberReloadRequired`). Whether it
    /// did. Meant for an agent with no run behind it: applied while a
    /// run's terminal is still being written, it fails that write too
    /// (`tests/it/storage.rs`).
    pub async fn degrade_for_test(&self, agent: &str) -> bool {
        let Some(session) = self.core.conversations.current(agent) else {
            return false;
        };
        self.parts
            .machine
            .force_session_durability_reload_required_for_test(&session)
            .await
    }

    /// Tests: the next `count` member reloads fail
    /// ([`crate::daemon::storage::reload`]).
    pub fn fail_reloads_for_test(&self, count: u32) {
        self.core.probe.fail_reloads(count);
    }

    /// Tests: the engine's runtime refused to save a compaction of
    /// `agent`'s on its current conversation with `refusal` (the history
    /// as it is `fit`), as the agent's event watcher hears it: the daemon
    /// reacts as to the engine's `CompactionFailed` (the rig cannot make
    /// the runtime refuse, and the engine lets no host supply a member's
    /// compaction coordinator). Whether `agent` has a conversation.
    pub fn refuse_compaction_for_test(
        &self,
        agent: &str,
        refusal: meerkat_core::memory::CompactionHandoffRefusal,
        fit: meerkat_core::event::CompactionPreservedHistoryFit,
    ) -> bool {
        let Some(session) = self.core.conversations.current(agent) else {
            return false;
        };
        let reason = meerkat_core::event::CompactionFailureReason::projection_handoff_refused(
            &meerkat_core::memory::CompactionCommitCoordinationError::refused(
                refusal,
                "session has no authoritative runtime binding for compaction commit (test)",
            ),
            fit,
            42,
        );
        if crate::daemon::placement::is_unplaced(&reason) {
            crate::daemon::placement::refused(self.agents(), agent, &session, &reason);
        }
        true
    }

    /// Tests: how far `agent`'s compaction repair got
    /// ([`crate::daemon::placement`]).
    #[must_use]
    pub fn placement_for_test(&self, agent: &str) -> Option<crate::daemon::placement::Stage> {
        self.agents().placement().stage(agent)
    }

    /// Tests: the next `count` compaction repairs fail.
    pub fn fail_repairs_for_test(&self, count: u32) {
        self.core.probe.fail_repairs(count);
    }

    /// Tests: every handle the daemon's start-up binds (`bind_late`,
    /// `bind_agents`, the agents' own) that is unbound, by name
    /// ([`crate::late`]). A started daemon has none.
    pub fn unbound_for_test(&self) -> Vec<&'static str> {
        let core = &self.core;
        let mut unbound = core.engine.unbound(core.audit.is_some());
        unbound.extend(core.registry.endings().unbound());
        unbound.extend(core.contacts.unbound());
        if !core.profiles.is_bound() {
            unbound.push("the mob profiles' mob host");
        }
        if !core.revisions.is_bound() {
            unbound.push("the instructions' bring-up hook");
        }
        if !core.show_files.is_bound() {
            unbound.push("show_file's agents");
        }
        unbound
    }

    /// Tests: a message of the daemon's own to `agent`, as its notes go
    /// (a plain steer, [`crate::daemon::agents::steer_agent`]); answered
    /// once the engine took it.
    pub async fn steer_for_test(&self, agent: &str, text: &str) -> Result<(), String> {
        crate::daemon::agents::steer_agent(&self.core, agent, text.to_string()).await
    }

    /// Tests: the inputs of `agent`'s messages of the user's that wait in
    /// the engine for its open run's next request, once the engine answered
    /// their sends ([`crate::daemon::activity::typed`]), oldest first.
    #[must_use]
    pub fn waiting_for_test(&self, agent: &str) -> Vec<meerkat_core::lifecycle::InputId> {
        self.core.activity.waiting(agent)
    }

    /// Tests: how many waited notes of `agent` follow a message of the
    /// user's now ([`crate::daemon::waited`]).
    #[must_use]
    pub fn waited_notes_for_test(&self, agent: &str) -> usize {
        self.core.activity.waited_notes(agent)
    }

    /// Tests: how many of `agent`'s messages written into a request whose
    /// round is not committed yet a stop would give back.
    #[must_use]
    pub fn written_for_test(&self, agent: &str) -> usize {
        self.core.activity.written(agent)
    }
}
