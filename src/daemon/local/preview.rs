//! `rkat/preview` and `rkat/show_file_ack`: the side pane's file
//! previews ([`crate::daemon::preview`]).

use super::Local;
use crate::daemon::lifecycle::Caller;
use crate::daemon::protocol::{self, Empty, FilePreview, Refusal};

impl Local {
    /// `rkat/preview`: the file `path` for `caller`'s side pane. Only a
    /// client bound to an agent may ask, and only for a path that agent's
    /// file tools read without a question
    /// ([`crate::approval::ApprovalEngine::read_without_asking`]);
    /// anything else is a [`FilePreview::NotPermitted`] that says why.
    ///
    /// # Errors
    ///
    /// [`protocol::NOT_YOURS`] for a connection bound to no agent;
    /// [`protocol::NO_AGENT`] when its agent has no conversation.
    pub(super) async fn preview(
        &self,
        caller: &Caller,
        path: &str,
    ) -> Result<FilePreview, Refusal> {
        let Some(agent) = caller.agent.as_deref() else {
            return Err(Refusal::new(
                protocol::NOT_YOURS,
                "a preview is read for a client that works with an agent; this connection works with none",
            ));
        };
        let Some(session) = self.core.conversations.current(agent) else {
            return Err(Refusal::new(
                protocol::NO_AGENT,
                format!("agent {agent} has no conversation now"),
            ));
        };
        let path = path.trim();
        // A missing file resolves (its existing ancestors are canonical):
        // the read says it is not found.
        let abs = match self.core.engine.read_without_asking(&session, path) {
            Ok(abs) => abs,
            Err(why) => {
                return Ok(FilePreview::NotPermitted {
                    path: path.to_string(),
                    why,
                });
            }
        };
        let display = self.core.engine.display_path(&abs);
        tokio::task::spawn_blocking(move || crate::daemon::preview::read(&abs, display))
            .await
            .map_err(Refusal::internal)
    }

    /// `rkat/show_file_ack`: `caller`'s answer to the push `id`.
    ///
    /// # Errors
    ///
    /// [`protocol::NOT_YOURS`] for a connection bound to no agent.
    pub(super) fn show_file_ack(
        &self,
        caller: &Caller,
        id: u64,
        answer: protocol::ShowFileAnswer,
    ) -> Result<Empty, Refusal> {
        let Some(agent) = caller.agent.as_deref() else {
            return Err(Refusal::new(
                protocol::NOT_YOURS,
                "only a client that works with an agent answers its show_file",
            ));
        };
        // Counted only for a push to this connection's agent, once.
        self.core
            .show_files
            .ack(agent, caller.connection, id, answer);
        Ok(Empty {})
    }
}
