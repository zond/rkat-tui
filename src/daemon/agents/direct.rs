//! Telling an agent of the user's direct exchange with a helper of its
//! (`rkat/helper_send`, [`crate::mobs::direct`]): what the user wrote to
//! the helper, and what the helper answered. Both are harness notes, and
//! neither ever starts a run of the agent:
//!
//! - **The agent has a run open**: the note is steered into it
//!   ([`super::steer_agent`]) and read at its next boundary, joining that
//!   request with every steer waiting then, the user's own typed words
//!   ahead of it when they were admitted first.
//! - **The agent is idle**: the note is held here, in memory, and travels
//!   with the user's next message to the agent, after its words
//!   (`crate::daemon::local::Local::observe`), so that request reads the
//!   user first; a run that starts otherwise (a helper's ending, a
//!   schedule) takes the held notes as a steer once it runs
//!   ([`Agents::direct_run_started`]).
//!
//! A run that ends between the look and the steer would be started by the
//! steer: the window is the steer's own round trip, and the note is no
//! user's words then (the clients show nothing for it, a stored one reads
//! as one dim line, [`crate::daemon::composed::composed_input`]). A daemon
//! stop forgets held notes: they are the daemon's courtesy, not the user's
//! words (the user's message reached the helper, whose conversation keeps
//! it).

use std::sync::Arc;

use meerkat_core::SessionId;

use super::Agents;

/// The notes of direct exchanges held for idle agents, in the order they
/// came.
#[derive(Debug, Default)]
pub struct DirectNotes(parking_lot::Mutex<Vec<(String, SessionId, String)>>);

impl DirectNotes {
    /// Hold `text` for `agent`, which runs `session`.
    fn hold(&self, agent: &str, session: &SessionId, text: String) {
        self.0
            .lock()
            .push((agent.to_string(), session.clone(), text));
    }

    /// Every note held for `agent`: the ones for `session` joined, a blank
    /// line apart (`None`: none); the ones for another conversation of it
    /// go (it was left).
    fn take(&self, agent: &str, session: &SessionId) -> Option<String> {
        let mut held = self.0.lock();
        let (mine, rest): (Vec<_>, Vec<_>) = held.drain(..).partition(|(name, ..)| name == agent);
        *held = rest;
        let texts: Vec<String> = mine
            .into_iter()
            .filter(|(_, held_for, _)| held_for == session)
            .map(|(.., text)| text)
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }

    /// Whether a note is held for `agent`.
    fn holds(&self, agent: &str) -> bool {
        self.0.lock().iter().any(|(name, ..)| name == agent)
    }

    /// The notes held for `agent`, joined, left where they are.
    #[cfg(any(test, feature = "test-support"))]
    fn peek(&self, agent: &str) -> String {
        let held = self.0.lock();
        let texts: Vec<&str> = held
            .iter()
            .filter(|(name, ..)| name == agent)
            .map(|(.., text)| text.as_str())
            .collect();
        texts.join("\n\n")
    }
}

impl Agents {
    /// Tell `name` (running `session`) `text`, a note of a direct exchange
    /// with one of its helpers ([module](self)): steered into its open
    /// run, else held for its next one.
    pub async fn tell_direct(self: &Arc<Self>, name: &str, session: &SessionId, text: String) {
        if self.core.activity.running(name) {
            let _sending = self.core.activity.sending(name);
            match super::steer_agent(&self.core, name, text.clone()).await {
                Ok(()) => {
                    self.audit_run(name, None, "direct_told", text);
                    return;
                }
                Err(err) => {
                    tracing::warn!(agent = %name, error = %err, "a note of the user's exchange with a helper was not steered: it waits for the agent's next run");
                }
            }
        }
        self.direct.hold(name, session, text);
    }

    /// The notes of direct exchanges held for `name` (running `session`),
    /// as one, taken: they go with the user's message on its way, after
    /// its words.
    #[must_use]
    pub fn take_direct(&self, name: &str, session: &SessionId) -> Option<String> {
        self.direct.take(name, session)
    }

    /// The notes of direct exchanges held for `name`, not taken: what a
    /// test waits on.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn held_direct(&self, name: &str) -> String {
        self.direct.peek(name)
    }

    /// A run of `name` started: notes of direct exchanges still held (no
    /// message of the user's took them) are steered into it, read at its
    /// next boundary.
    pub(crate) fn direct_run_started(self: &Arc<Self>, name: &str) {
        if !self.direct.holds(name) {
            return;
        }
        let Some(session) = self.core.conversations.current(name) else {
            return;
        };
        let Some(text) = self.direct.take(name, &session) else {
            return;
        };
        let agents = Arc::clone(self);
        let name = name.to_string();
        tokio::spawn(async move { agents.tell_direct(&name, &session, text).await });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Held notes go once, joined in order, only for the conversation they
    /// were held for; another agent's stay.
    #[test]
    fn held_notes_go_once_in_order_for_their_conversation() {
        let notes = DirectNotes::default();
        let (one, two) = (SessionId::new(), SessionId::new());
        notes.hold("main-a", &one, "first".into());
        notes.hold("main-b", &one, "other agent".into());
        notes.hold("main-a", &one, "second".into());
        notes.hold("main-a", &two, "left conversation".into());
        assert!(notes.holds("main-a"));
        assert_eq!(
            notes.take("main-a", &one).as_deref(),
            Some("first\n\nsecond")
        );
        assert!(!notes.holds("main-a"));
        assert_eq!(notes.take("main-a", &one), None);
        assert_eq!(notes.take("main-b", &one).as_deref(), Some("other agent"));
    }
}
