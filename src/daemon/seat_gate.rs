//! The inputs of ours to an agent kept apart from the daemon's reseats of
//! it, so a reseat never loses one.
//!
//! A reseat ([`super::conversations::Conversations::reseat`]: the
//! compaction repair, a model switch that needs a rebuilt agent) retires
//! the agent's member and spawns it again on the same session. The
//! engine's retire cancels whatever the member's runtime still holds: its
//! run, and every input queued for one (`docs/evidence.md`, "A message
//! typed while the daemon seated the agent again"). So the reseat decides
//! that nothing would be lost, and retires, with the gate shut:
//!
//! - **An input of ours** passes the gate for the time of its admission
//!   ([`SeatGate::admit`]: taken right before the engine call, held until
//!   the engine answered it). Every input the daemon sends an agent takes
//!   it where it meets the engine: the proxy's `mob/member_send` (a
//!   client's prompt or steer, [`super::serve`]), and the daemon's own
//!   steers, turns and the user's typed input to a member
//!   ([`super::agents::steer_member_as`],
//!   [`super::agents::send_user_input`], the checkpoint's status turn).
//! - **A reseat** shuts it ([`SeatGate::exclude`]): it waits for the
//!   inputs being admitted to be answered, then reads the member's run and
//!   the runtime's unfinished inputs ([`SeatGate::held`]: queued ones
//!   included), and refuses when either says anything is there; else it
//!   retires and spawns with the gate shut, and opens it once seated.
//!
//! An input is therefore either answered before the reseat's decision,
//! which then sees it in the runtime and retires nothing, or it waits at
//! the gate and goes to the seated member, on the same session (a reseat
//! keeps it). The lock is fair: once a reseat waits, inputs that come
//! after it wait behind it, so a stream of inputs never starves it.
//!
//! A switch to another conversation (`/new`, `/resume`) does not shut the
//! gate: the user decided to leave this one.
//!
//! What the engine admits without passing our code (another agent's or a
//! helper's message, a schedule's firing, a background job's end, a wired
//! agent's message) cannot take the gate: the reseat's reading of the
//! runtime under it sees what came before its decision, and what comes
//! between the decision and the retire meets the engine's retire
//! (`docs/evidence.md`, the same entry).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use meerkat_core::SessionId;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// How many inputs of a session the runtime has not finished (queued, or
/// in a run; one that cannot be read counts).
pub type Held = Box<dyn Fn(SessionId) -> BoxFuture<'static, usize> + Send + Sync>;

/// One agent's gate.
#[derive(Debug, Default)]
struct Door {
    lock: Arc<RwLock<()>>,
    /// Inputs waiting to pass.
    waiting: AtomicUsize,
}

/// The agents' gates, by name.
pub struct SeatGate {
    doors: parking_lot::Mutex<HashMap<String, Arc<Door>>>,
    held: Held,
}

impl std::fmt::Debug for SeatGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeatGate")
            .field("agents", &self.doors.lock().len())
            .finish_non_exhaustive()
    }
}

/// An input passing: held from right before the engine call until the
/// engine answered it.
pub struct Admitted {
    _pass: OwnedRwLockReadGuard<()>,
}

impl std::fmt::Debug for Admitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Admitted")
    }
}

/// The gate shut by a reseat, until dropped.
pub struct Excluded {
    _shut: OwnedRwLockWriteGuard<()>,
}

impl std::fmt::Debug for Excluded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Excluded")
    }
}

/// An admission on its way, for a caller that cannot wait where it learns
/// of the input (the proxy's observer): awaited before the input goes.
pub struct Admission(pub BoxFuture<'static, Admitted>);

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Admission")
    }
}

/// Counts an input as waiting while it waits.
struct Waiting(Arc<Door>);

impl Waiting {
    fn new(door: Arc<Door>) -> Self {
        door.waiting.fetch_add(1, Ordering::SeqCst);
        Self(door)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SeatGate {
    /// The gates, the runtime read with `held`.
    #[must_use]
    pub fn new(held: Held) -> Arc<Self> {
        Arc::new(Self {
            doors: parking_lot::Mutex::default(),
            held,
        })
    }

    fn door(&self, agent: &str) -> Arc<Door> {
        Arc::clone(self.doors.lock().entry(agent.to_string()).or_default())
    }

    /// Pass `agent`'s gate: at once unless a reseat of it holds the gate
    /// shut or waits to, else once that reseat is over.
    pub fn admit(&self, agent: &str) -> impl Future<Output = Admitted> + Send + 'static {
        let door = self.door(agent);
        async move {
            let waiting = Waiting::new(Arc::clone(&door));
            let pass = Arc::clone(&door.lock).read_owned().await;
            drop(waiting);
            Admitted { _pass: pass }
        }
    }

    /// [`Self::admit`], to await later.
    #[must_use]
    pub fn admission(&self, agent: &str) -> Admission {
        Admission(Box::pin(self.admit(agent)))
    }

    /// Shut `agent`'s gate: once the inputs passing now are answered, none
    /// passes until the guard is dropped.
    pub async fn exclude(&self, agent: &str) -> Excluded {
        let door = self.door(agent);
        Excluded {
            _shut: Arc::clone(&door.lock).write_owned().await,
        }
    }

    /// How many inputs of `session` the runtime has not finished.
    pub async fn held(&self, session: &SessionId) -> usize {
        (self.held)(session.clone()).await
    }

    /// Tests: how many inputs wait at `agent`'s gate now.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn waiting(&self, agent: &str) -> usize {
        self.doors
            .lock()
            .get(agent)
            .map_or(0, |door| door.waiting.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn gate() -> Arc<SeatGate> {
        SeatGate::new(Box::new(|_| Box::pin(async { 0 })))
    }

    /// Let spawned tasks run as far as they can.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    /// Inputs pass together while no reseat shuts the gate; a reseat
    /// waits for the inputs passing to be answered, and an input that
    /// comes while the gate is shut waits until it opens. Another agent's
    /// gate is its own.
    #[tokio::test(start_paused = true)]
    async fn a_reseat_waits_for_inputs_passing_and_holds_later_ones() {
        let gate = gate();
        let first = gate.admit("a").await;
        let second = gate.admit("a").await;
        let shut = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.exclude("a").await }
        });
        settle().await;
        assert!(!shut.is_finished(), "inputs are being admitted");
        // An input after the reseat began waiting waits behind it (fair).
        let later = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.admit("a").await }
        });
        settle().await;
        assert!(!later.is_finished());
        assert_eq!(gate.waiting("a"), 1);
        // Another agent's input passes.
        drop(
            tokio::time::timeout(Duration::from_secs(1), gate.admit("b"))
                .await
                .unwrap(),
        );
        drop((first, second));
        let shut = tokio::time::timeout(Duration::from_secs(1), shut)
            .await
            .unwrap()
            .unwrap();
        settle().await;
        assert!(!later.is_finished(), "the gate is shut");
        drop(shut);
        tokio::time::timeout(Duration::from_secs(1), later)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gate.waiting("a"), 0);
    }

    /// An admission taken where the caller cannot wait passes when awaited;
    /// one dropped while it waits counts as waiting no more.
    #[tokio::test(start_paused = true)]
    async fn an_admission_waits_when_awaited_and_a_dropped_one_is_gone() {
        let gate = gate();
        let shut = gate.exclude("a").await;
        let admission = gate.admission("a");
        let waiting = tokio::spawn(admission.0);
        settle().await;
        assert_eq!(gate.waiting("a"), 1);
        waiting.abort();
        settle().await;
        assert_eq!(gate.waiting("a"), 0);
        drop(shut);
        drop(gate.admission("a").0.await);
    }

    /// The runtime's unfinished inputs are read for the session asked.
    #[tokio::test]
    async fn held_reads_the_runtime_for_the_session() {
        let asked = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let gate = SeatGate::new(Box::new({
            let asked = Arc::clone(&asked);
            move |session| {
                asked.lock().push(session);
                Box::pin(async { 2 })
            }
        }));
        let session = SessionId::new();
        assert_eq!(gate.held(&session).await, 2);
        assert_eq!(*asked.lock(), vec![session]);
    }
}
