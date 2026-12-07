//! What the daemon pushes to a client, decoded once: each notification
//! method the runner acts on is one [`Push`] variant with its typed
//! parameters, as each request is one [`crate::daemon::protocol::Method`].

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::remote::{STREAM_END, STREAM_EVENT};
use super::transport::Notification;
use crate::daemon::protocol;

/// One notification from the daemon.
#[derive(Debug, Clone)]
pub enum Push {
    /// The engine's notice of a durable decision (an approval dialog).
    Decision(Box<meerkat_contracts::WireDecisionNotice>),
    /// A decision ended ([`protocol::DECISION_ENDED`]).
    DecisionEnded(protocol::DecisionEnded),
    /// What the approval engine reported ([`protocol::APPROVAL_NOTE`]).
    Approval(protocol::ApprovalNote),
    /// A file tool's change ([`protocol::FILE_DIFF`]).
    FileDiff(protocol::FileDiffNote),
    /// A schedule or a watch started a turn ([`protocol::TRIGGERED`]).
    Triggered(protocol::TriggeredNote),
    /// A conversation's totals ([`protocol::COST`]).
    Cost(protocol::CostNote),
    /// An agent moved to another conversation ([`protocol::SWITCHED`]).
    Switched(protocol::SwitchedNote),
    /// An agent was reloaded after a storage failure
    /// ([`protocol::RELOADED`]).
    Reloaded(protocol::SwitchedNote),
    /// A mob hosts helpers now, or was destroyed ([`protocol::MOB`]).
    Mob(protocol::MobNote),
    /// The permission mode and the denial counters ([`protocol::MODE`]).
    Mode(crate::approval::desk::ModeStatus),
    /// An agent is idle ([`protocol::IDLE`]).
    Idle(protocol::IdleNote),
    /// A run of an agent is open ([`protocol::RUNNING`]).
    Running(protocol::RunningNote),
    /// The daemon's stop gave back messages of the user's
    /// ([`protocol::GIVEN_BACK`]).
    GivenBack(protocol::GivenBack),
    /// A notice for one agent's clients ([`protocol::AGENT_NOTICE`]).
    AgentNotice(protocol::AgentNotice),
    /// An MCP server needs a login ([`protocol::MCP_AUTH`]).
    McpAuth(protocol::McpAuthNote),
    /// A helper ended ([`protocol::HELPER_ENDED`]).
    HelperEnded(protocol::HelperEnded),
    /// The helpers seated for a conversation now ([`protocol::SEATED`]).
    Seated(protocol::SeatedHelpers),
    /// A setting in force changed ([`protocol::SETTING`]).
    Setting(protocol::SettingNote),
    /// An agent's `show_file` ([`protocol::SHOW_FILE`]).
    ShowFile(protocol::ShowFileNote),
    /// A model call's empty reply ([`protocol::EMPTY_REPLY`]).
    EmptyReply(protocol::EmptyReplyNote),
    /// What the daemon does about an agent's compaction refused for want
    /// of a runtime placement ([`protocol::COMPACTION_REFUSED`]).
    CompactionRefused(protocol::CompactionRefusedNote),
    /// An event of the stream `stream` (the conversation's own, or a mob's;
    /// which one decides how `event` reads).
    Stream {
        stream: String,
        /// The event, as sent.
        event: Value,
        /// The stream's sequence space, when it names one.
        epoch: Option<String>,
    },
    /// The stream `0` ended.
    StreamEnd(String),
}

/// The parameters of a stream's event (`mob/stream_event`).
#[derive(Deserialize)]
struct StreamEvent {
    stream_id: String,
    event: Value,
    #[serde(default)]
    epoch: Option<String>,
}

/// The parameters of a stream's end (`mob/stream_end`).
#[derive(Deserialize)]
struct StreamEnded {
    stream_id: String,
}

impl Push {
    /// The push `note` carries; `None` for a method the client does not act
    /// on, or parameters it cannot read (logged).
    #[must_use]
    pub fn decode(note: Notification) -> Option<Self> {
        let push = match note.method.as_str() {
            protocol::DECISION_NOTICE => Self::Decision(Box::new(read(note)?)),
            protocol::DECISION_ENDED => Self::DecisionEnded(read(note)?),
            protocol::APPROVAL_NOTE => Self::Approval(read(note)?),
            protocol::FILE_DIFF => Self::FileDiff(read(note)?),
            protocol::TRIGGERED => Self::Triggered(read(note)?),
            protocol::COST => Self::Cost(read(note)?),
            protocol::SWITCHED => Self::Switched(read(note)?),
            protocol::RELOADED => Self::Reloaded(read(note)?),
            protocol::MOB => Self::Mob(read(note)?),
            protocol::IDLE => Self::Idle(read(note)?),
            protocol::RUNNING => Self::Running(read(note)?),
            protocol::GIVEN_BACK => Self::GivenBack(read(note)?),
            protocol::AGENT_NOTICE => Self::AgentNotice(read(note)?),
            protocol::MCP_AUTH => Self::McpAuth(read(note)?),
            protocol::HELPER_ENDED => Self::HelperEnded(read(note)?),
            protocol::SEATED => Self::Seated(read(note)?),
            protocol::MODE => Self::Mode(read(note)?),
            protocol::SETTING => Self::Setting(read(note)?),
            protocol::SHOW_FILE => Self::ShowFile(read(note)?),
            protocol::EMPTY_REPLY => Self::EmptyReply(read(note)?),
            protocol::COMPACTION_REFUSED => Self::CompactionRefused(read(note)?),
            STREAM_EVENT => {
                let StreamEvent {
                    stream_id,
                    event,
                    epoch,
                } = read(note)?;
                Self::Stream {
                    stream: stream_id,
                    event,
                    epoch,
                }
            }
            STREAM_END => Self::StreamEnd(read::<StreamEnded>(note)?.stream_id),
            _ => return None,
        };
        Some(push)
    }
}

/// `note`'s parameters as `T`; `None` (logged) when they do not read.
fn read<T: DeserializeOwned>(note: Notification) -> Option<T> {
    let Notification { method, params } = note;
    serde_json::from_value(params)
        .map_err(|err| tracing::debug!(error = %err, %method, "unreadable notification"))
        .ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn note(method: &str, params: Value) -> Notification {
        Notification {
            method: method.to_string(),
            params,
        }
    }

    #[test]
    fn each_method_decodes_to_its_push_and_nothing_else_does() {
        let ended = Push::decode(note(
            protocol::DECISION_ENDED,
            json!({"decision_id": "d1", "phase": "rejected"}),
        ));
        assert!(matches!(ended, Some(Push::DecisionEnded(e)) if e.decision_id == "d1"));
        let event = Push::decode(note(
            STREAM_EVENT,
            json!({"stream_id": "s1", "event": {"x": 1}, "epoch": "e1"}),
        ));
        assert!(
            matches!(event, Some(Push::Stream { stream, epoch: Some(epoch), .. }) if stream == "s1" && epoch == "e1")
        );
        let end = Push::decode(note(STREAM_END, json!({"stream_id": "s1"})));
        assert!(matches!(end, Some(Push::StreamEnd(stream)) if stream == "s1"));
        let refused = Push::decode(note(
            protocol::COMPACTION_REFUSED,
            json!({"agent": "main-a", "session_id": meerkat_core::SessionId::new(), "now": {"kind": "not_saved", "over_window": true}}),
        ));
        assert!(
            matches!(refused, Some(Push::CompactionRefused(n)) if n.agent == "main-a"
                && n.now == protocol::CompactionRefusal::NotSaved { over_window: true })
        );
        let notice = Push::decode(note(
            protocol::AGENT_NOTICE,
            json!({"agent": "main-a", "text": "context at 300k"}),
        ));
        assert!(
            matches!(notice, Some(Push::AgentNotice(n)) if n.agent == "main-a" && !n.warn && n.text == "context at 300k")
        );
        let session = meerkat_core::SessionId::new();
        let ended = Push::decode(note(
            protocol::HELPER_ENDED,
            json!({"agent": "main-a", "session_id": session, "path": ["scout"], "ending": "stopped", "how": "stopped by you"}),
        ));
        assert!(
            matches!(ended, Some(Push::HelperEnded(e)) if e.path == ["scout"]
                && e.ending == protocol::HelperEnding::Stopped
                && e.how == "stopped by you" && e.told.is_none())
        );
        let run = meerkat_core::RunId::new();
        let running = Push::decode(note(
            protocol::RUNNING,
            json!({"agent": "main-a", "session_id": session, "run_id": run}),
        ));
        assert!(
            matches!(running, Some(Push::Running(r)) if r.agent == "main-a" && r.run_id == run)
        );
        let input = meerkat_core::lifecycle::InputId::new();
        let given_back = Push::decode(note(
            protocol::GIVEN_BACK,
            json!({"agent": "main-a", "ids": [input], "now": {"kind": "not_read", "why": "stopped"}}),
        ));
        assert!(matches!(
            given_back,
            Some(Push::GivenBack(c)) if c.ids == [input] && c.now == protocol::GivenBackNow::NotRead { why: "stopped".into() }
        ));
        let shown = Push::decode(note(
            protocol::SHOW_FILE,
            json!({"agent": "main-a", "id": 3, "path": "/w/src/a.rs", "display": "src/a.rs", "line": 9}),
        ));
        assert!(
            matches!(shown, Some(Push::ShowFile(s)) if s.id == 3 && s.display == "src/a.rs" && s.line == Some(9))
        );
        let empty = Push::decode(note(
            protocol::EMPTY_REPLY,
            json!({"assistant_message_id": "0190f000-0000-7000-8000-000000000001", "reply": {
                "provider": "openai", "model": "m", "stop": "end_turn", "blocks": 1,
                "blank_text": 0, "empty_reasoning": 1, "server_tool": 0,
                "output_tokens": 5, "reasoning_tokens": 5}}),
        ));
        assert!(
            matches!(empty, Some(Push::EmptyReply(e)) if e.reply.empty_reasoning == 1
                && e.reply.stop == meerkat_core::StopReason::EndTurn
                && e.reply.provider_reason.is_none())
        );
        // Unreadable parameters and unknown methods are not acted on.
        assert!(Push::decode(note(protocol::COST, json!({"nope": true}))).is_none());
        assert!(Push::decode(note("rkat/unknown", json!({}))).is_none());
    }
}
