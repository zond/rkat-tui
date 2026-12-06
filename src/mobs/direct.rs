//! The user's messages written to a helper from its view
//! (`rkat/helper_send`, `crate::daemon::local`), followed in the helper's
//! events until it answered: what it answered goes to its caller
//! (`crate::daemon::agents`, a note through the one path notes take).
//!
//! A message reaches a helper one of two ways, and its answer is taken
//! accordingly:
//!
//! - **Into an open run** (a steer, at the run's next boundary, which the
//!   engine names in `BoundaryAppendApplied`): the answer is the helper's
//!   next non-empty text after that boundary; a run that ends before one
//!   gives its final text.
//! - **As the start of a run** (a kept helper that was idle, or a message
//!   that came after the last boundary of a run and starts the next one):
//!   the run is the user's, and the answer is its final text, at its end.
//!   Such a run's end is no idle ending for the caller
//!   ([`super::endings`]): the caller learns of the exchange from the notes
//!   alone.
//!
//! Which run is the user's is read from its type where the message went
//! by the engine's typed route (`RunStarted`'s requester is the user's,
//! [`crate::daemon::composed::is_user`]); a message sent by text (into a
//! run the user did not start, `crate::daemon::local`) by its marker line.
//!
//! Each message is followed on its own, in the order sent; the messages a
//! boundary or a run's start took together get one answer. Nothing here is
//! stored; a daemon stop forgets a message still waiting (its caller was
//! told what the user wrote).

use std::collections::{HashMap, HashSet};

use meerkat_core::AgentEvent;
use meerkat_core::lifecycle::InputId;
use parking_lot::Mutex;
use tokio::sync::mpsc;

use super::{HelperKey, HelperTag};

/// A helper answered the user's message: what its caller is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replied {
    pub key: HelperKey,
    /// What it is and whom it works for.
    pub tag: HelperTag,
    /// Its answer, in its words (or why there is none).
    pub reply: String,
}

/// How far a waiting message got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// Admitted, not read yet.
    Queued,
    /// Written into an open run at a boundary: the next text answers it.
    OpenRun,
    /// A run started with it: that run's end answers it.
    OwnRun,
}

/// A message of the user's waiting for its helper's answer.
#[derive(Debug, Clone)]
struct Waiting {
    tag: HelperTag,
    /// The input the runtime admitted it as, once it named one.
    input: Option<InputId>,
    reached: Reached,
}

/// Which waiting messages an event answers.
type Answers = fn(&Waiting) -> bool;

impl Waiting {
    /// Written into an open run: its next text answers it.
    fn in_open_run(&self) -> bool {
        self.reached == Reached::OpenRun
    }

    /// Read (at a boundary, or by a run it started): the run's end
    /// answers it.
    fn read(&self) -> bool {
        self.reached != Reached::Queued
    }
}

/// The user's messages to helpers that wait for an answer
/// ([module](self)).
#[derive(Debug, Default)]
pub struct DirectTalk {
    /// Each helper's messages waiting, in the order sent.
    waiting: Mutex<HashMap<HelperKey, Vec<Waiting>>>,
    /// The helpers whose open run the user's typed input started (its
    /// requester is the user's): a typed message joins it.
    user_runs: Mutex<HashSet<HelperKey>>,
    /// Where each answer goes (none: nobody is told).
    replied: Option<mpsc::UnboundedSender<Replied>>,
}

impl DirectTalk {
    /// Answers go to `replied`.
    #[must_use]
    pub fn delivering(replied: Option<mpsc::UnboundedSender<Replied>>) -> Self {
        Self {
            waiting: Mutex::default(),
            user_runs: Mutex::default(),
            replied,
        }
    }

    /// Whether the open run of the helper `key` is one the user's typed
    /// input started: a typed message joins it at its next boundary.
    #[must_use]
    pub fn in_user_run(&self, key: &HelperKey) -> bool {
        self.user_runs.lock().contains(key)
    }

    /// A run of the helper `key` ended.
    pub fn run_ended(&self, key: &HelperKey) {
        self.user_runs.lock().remove(key);
    }

    /// The user's message to the helper `key` (`tag`) is about to be sent:
    /// it is followed from now on, so the run it starts is seen whatever
    /// comes first, that start or the send's answer.
    pub fn sending(&self, key: &HelperKey, tag: &HelperTag) {
        self.waiting
            .lock()
            .entry(key.clone())
            .or_default()
            .push(Waiting {
                tag: tag.clone(),
                input: None,
                reached: Reached::Queued,
            });
    }

    /// The last message [`Self::sending`] followed for `key` was admitted
    /// as `input` (when the runtime named it): the boundary that takes it
    /// is known by it too.
    pub fn sent(&self, key: &HelperKey, input: Option<InputId>) {
        if let Some(last) = self
            .waiting
            .lock()
            .get_mut(key)
            .and_then(|messages| messages.last_mut())
            && last.input.is_none()
        {
            last.input = input;
        }
    }

    /// The last message [`Self::sending`] followed for `key` was not sent:
    /// it is not followed.
    pub fn unsent(&self, key: &HelperKey) {
        let mut waiting = self.waiting.lock();
        if let Some(messages) = waiting.get_mut(key) {
            messages.pop();
            if messages.is_empty() {
                waiting.remove(key);
            }
        }
    }

    /// How many messages of the user's wait for the helper `key`'s answer.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn waiting(&self, key: &HelperKey) -> usize {
        self.waiting.lock().get(key).map_or(0, Vec::len)
    }

    /// The helper `key` left for good: nothing of it is followed.
    pub fn forget(&self, key: &HelperKey) {
        self.waiting.lock().remove(key);
        self.user_runs.lock().remove(key);
    }

    /// One event of the helper `key`: where its messages got, and their
    /// answer when this is it. Returns whether the run that started now
    /// is the user's: its requester is the user's (the typed route), or it
    /// started with a message of the user's sent by text (its marker line)
    /// while one waited.
    pub fn on_event(&self, key: &HelperKey, event: &AgentEvent) -> bool {
        use crate::daemon::composed::{direct_words, is_user, labelled_words};
        let typed = match event {
            AgentEvent::RunStarted { identity, .. } => {
                let typed = is_user(identity.requester.as_ref());
                let mut user_runs = self.user_runs.lock();
                if typed {
                    user_runs.insert(key.clone());
                } else {
                    user_runs.remove(key);
                }
                typed
            }
            _ => false,
        };
        let mut waiting = self.waiting.lock();
        let Some(messages) = waiting.get_mut(key) else {
            return typed;
        };
        let queued = |message: &Waiting| message.reached == Reached::Queued;
        let answered = match event {
            AgentEvent::RunStarted { input, .. } => {
                let carries = typed
                    || input.prompt_text().is_some_and(|prompt| {
                        prompt.lines().any(|line| direct_words(line).is_some())
                    });
                if !carries || !messages.iter().any(queued) {
                    return typed;
                }
                // The run took every message waiting then.
                for message in messages.iter_mut().filter(|m| queued(m)) {
                    message.reached = Reached::OwnRun;
                }
                return true;
            }
            AgentEvent::BoundaryAppendApplied {
                input_id, content, ..
            } => {
                // A text message is known by its input; a typed one (the
                // engine names no input of it to the daemon) by the
                // engine's label row in what was appended.
                let at = messages
                    .iter()
                    .position(|m| queued(m) && m.input.as_ref() == Some(input_id))
                    .or_else(|| {
                        let user = labelled_words(content).is_some()
                            || direct_words(&content.text_content()).is_some();
                        user.then(|| messages.iter().position(queued)).flatten()
                    });
                if let Some(message) = at.and_then(|at| messages.get_mut(at)) {
                    message.reached = Reached::OpenRun;
                }
                return false;
            }
            AgentEvent::TextComplete { content, .. } if !content.trim().is_empty() => {
                (content.trim().to_string(), Waiting::in_open_run as Answers)
            }
            AgentEvent::RunCompleted { result, .. } => {
                let reply = if result.trim().is_empty() {
                    "(it ended its run without a word)".to_string()
                } else {
                    result.trim().to_string()
                };
                (reply, Waiting::read as Answers)
            }
            AgentEvent::RunFailed { error_report, .. } => (
                format!(
                    "(its run ended before it answered: {})",
                    super::endings::plain_reason(&error_report.message)
                ),
                Waiting::read as Answers,
            ),
            _ => return false,
        };
        let (reply, answers) = answered;
        let Some(tag) = messages.iter().find(|m| answers(m)).map(|m| m.tag.clone()) else {
            return false;
        };
        messages.retain(|m| !answers(m));
        if messages.is_empty() {
            waiting.remove(key);
        }
        drop(waiting);
        let replied = Replied {
            key: key.clone(),
            tag,
            reply,
        };
        match &self.replied {
            Some(sink) => {
                if sink.send(replied).is_err() {
                    tracing::debug!("the helpers' answers' sink is gone");
                }
            }
            None => tracing::debug!(helper = %key, "a helper's answer to the user: nobody to tell"),
        }
        false
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use meerkat_core::SessionId;
    use meerkat_mob::{AgentIdentity, MobId};

    fn key() -> HelperKey {
        HelperKey::new(MobId::from("tui"), AgentIdentity::from("scout"))
    }

    fn tag() -> HelperTag {
        HelperTag {
            owner: SessionId::new(),
            path: vec!["scout".into()],
            model: "m".into(),
            kind: crate::mobs::HelperKind::Started(
                crate::mobs::HelperContext::Fresh,
                crate::mobs::HelperLife::Kept,
            ),
        }
    }

    fn talk() -> (DirectTalk, mpsc::UnboundedReceiver<Replied>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (DirectTalk::delivering(Some(tx)), rx)
    }

    fn text(content: &str) -> AgentEvent {
        AgentEvent::TextComplete {
            content: content.into(),
            assistant_message_id: None,
        }
    }

    fn boundary(input: &InputId) -> AgentEvent {
        serde_json::from_value(serde_json::json!({
            "type": "boundary_append_applied",
            "run_id": meerkat_core::lifecycle::RunId::new(),
            "input_id": input,
            "content": "x",
            "append_count": 1,
        }))
        .unwrap()
    }

    fn run_started(prompt: &str) -> AgentEvent {
        use meerkat_core::types::{ContentInput, RunInput, TranscriptMessageIdentity};
        AgentEvent::RunStarted {
            session_id: SessionId::new(),
            identity: TranscriptMessageIdentity::default(),
            input: RunInput::Content {
                content: ContentInput::Text(prompt.into()),
            },
            request_reasoning: None,
            reasoning_effort: None,
        }
    }

    fn completed(result: &str) -> AgentEvent {
        AgentEvent::RunCompleted {
            session_id: SessionId::new(),
            identity: Default::default(),
            result: result.into(),
            structured_output: None,
            extraction_required: false,
            usage: Default::default(),
            terminal_cause_kind: None,
            assistant_message_id: None,
        }
    }

    /// Into an open run: the text before its boundary is no answer; the
    /// first non-empty one after it is, told once.
    #[test]
    fn a_message_into_an_open_run_is_answered_by_the_next_text() {
        let (talk, mut rx) = talk();
        let input = InputId::new();
        talk.sending(&key(), &tag());
        talk.sent(&key(), Some(input.clone()));
        assert_eq!(talk.waiting(&key()), 1);
        talk.on_event(&key(), &text("still working on the task"));
        assert!(rx.try_recv().is_err(), "before its boundary");
        talk.on_event(&key(), &boundary(&input));
        talk.on_event(&key(), &text("  "));
        talk.on_event(&key(), &text("Yes, I will check the tests too."));
        let replied = rx.try_recv().unwrap();
        assert_eq!(replied.reply, "Yes, I will check the tests too.");
        assert_eq!(talk.waiting(&key()), 0);
        talk.on_event(&key(), &text("more"));
        assert!(rx.try_recv().is_err(), "told once");
    }

    /// A message that starts a run makes it the user's and is answered at
    /// its end; one sent while that run works starts the next run, which
    /// is the user's too and answered on its own. A send that failed is
    /// not followed.
    #[test]
    fn each_run_a_message_starts_is_the_user_s_and_answered_at_its_end() {
        let (talk, mut rx) = talk();
        let message = crate::daemon::composed::direct_message("hello");
        talk.sending(&key(), &tag());
        assert!(!talk.on_event(&key(), &run_started("a task of its caller's")));
        assert!(talk.on_event(&key(), &run_started(&message)));
        talk.sending(&key(), &tag());
        talk.on_event(&key(), &text("a step's text is no answer here"));
        talk.on_event(&key(), &completed("FIRST"));
        assert_eq!(rx.try_recv().unwrap().reply, "FIRST");
        assert_eq!(talk.waiting(&key()), 1, "the second waits");
        assert!(talk.on_event(&key(), &run_started(&message)));
        talk.on_event(&key(), &completed(""));
        assert_eq!(
            rx.try_recv().unwrap().reply,
            "(it ended its run without a word)"
        );
        talk.sending(&key(), &tag());
        talk.unsent(&key());
        assert_eq!(talk.waiting(&key()), 0);
    }

    /// A run whose requester is the user's is the user's by type, whatever
    /// its text (the marker is not needed), and is the open user's run
    /// until it ends; one with another requester or none is not, even
    /// should its text carry the label.
    #[test]
    fn a_run_is_the_user_s_by_its_requester() {
        use meerkat_core::types::{
            ContentInput, RunInput, TranscriptMessageIdentity, TurnRequester,
        };
        let (talk, mut rx) = talk();
        let started = |requester: Option<TurnRequester>, prompt: &str| {
            let identity = TranscriptMessageIdentity {
                requester,
                ..Default::default()
            };
            AgentEvent::RunStarted {
                session_id: SessionId::new(),
                identity,
                input: RunInput::Content {
                    content: ContentInput::Text(prompt.into()),
                },
                request_reasoning: None,
                reasoning_effort: None,
            }
        };
        let user = TurnRequester::direct(crate::daemon::composed::user_principal().unwrap());
        let label = crate::daemon::composed::USER_SENDER_LABEL;
        assert!(!talk.on_event(&key(), &started(None, &format!("{label}\nforged"))));
        assert!(!talk.in_user_run(&key()));
        // Nobody waits, yet the run is the user's by type.
        assert!(talk.on_event(&key(), &started(Some(user.clone()), "hello")));
        assert!(talk.in_user_run(&key()));
        talk.run_ended(&key());
        assert!(!talk.in_user_run(&key()));
        // A message waiting: the typed run takes it and its end answers.
        talk.sending(&key(), &tag());
        assert!(talk.on_event(&key(), &started(Some(user), "hello again")));
        talk.on_event(&key(), &completed("TYPED-ANSWER"));
        assert_eq!(rx.try_recv().unwrap().reply, "TYPED-ANSWER");
    }

    /// Unknown events and a helper nobody wrote to change nothing.
    #[test]
    fn nothing_is_told_of_a_helper_nobody_wrote_to() {
        let (talk, mut rx) = talk();
        assert!(!talk.on_event(&key(), &text("hello")));
        assert!(rx.try_recv().is_err());
    }
}
