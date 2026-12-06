//! `rkat/helper_send`: the user writes to a helper of the caller's agent
//! from the helper's view ([`crate::mobs::direct`] follows its answer,
//! [`crate::daemon::agents`] tells the agent).

use super::*;

/// What a message to a helper that ended is refused with.
fn ended(name: &str, caller: &str) -> Refusal {
    Refusal::new(
        protocol::HELPER_GONE,
        format!("{name} has ended; it takes no more messages. Ask {caller} or start a new helper"),
    )
}

impl Local {
    /// `rkat/helper_send` for `caller`: `text` into the helper at `path`
    /// of the caller's agent's conversation, as the user's message: by the
    /// engine's typed route (the user's requester and the engine's label
    /// row) to an idle helper, which starts its run, and into a run the
    /// user's typed input started; by text
    /// ([`crate::daemon::composed::direct_message`]) into any other open
    /// run, read at its next boundary ([`Self::deliver_direct`]). Sent while no ending of it is being decided
    /// ([`crate::mobs::endings::HelperEndings::while_unsettled`]), so it
    /// never lands in a helper being retired. Once admitted, the agent is
    /// told what the user wrote ([`super::super::agents::Agents::tell_direct`])
    /// and the helper's answer is followed.
    ///
    /// Only the agent's own helpers take it (a path of one label): a
    /// helper's own helper is its parent helper's to talk to.
    pub(super) async fn helper_send(
        &self,
        caller: &Caller,
        path: &[String],
        text: &str,
    ) -> Result<Empty, Refusal> {
        let agent = caller.agent.clone().ok_or_else(|| {
            Refusal::new(
                protocol::NO_AGENT,
                "this connection works with no agent, so it has no helper to write to",
            )
        })?;
        let named = path.join(" › ");
        let text = text.trim();
        if text.is_empty() {
            return Err(Refusal::new(
                protocol::INVALID_PARAMS,
                format!("the message to {named} is empty: nothing was sent"),
            ));
        }
        let [name] = path else {
            let parent = path
                .iter()
                .rev()
                .nth(1)
                .map_or("its parent", String::as_str);
            return Err(Refusal::new(
                protocol::HELPER_REFUSED,
                format!("{named} is a helper's own helper: write to {parent}, whose helper it is"),
            ));
        };
        let unknown = || {
            Refusal::new(
                protocol::HELPER_REFUSED,
                format!("no helper {name} works for agent {agent} (/helpers lists its helpers)"),
            )
        };
        let session = self
            .core
            .conversations
            .current(&agent)
            .ok_or_else(unknown)?;
        let registry = &self.core.registry;
        let Some((key, tag)) = registry.live_by_path(&session, path) else {
            return Err(if registry.was_retired(&session, path) {
                ended(name, &agent)
            } else {
                unknown()
            });
        };
        let endings = registry.endings();
        if endings.settled(&key) {
            return Err(ended(name, &agent));
        }
        // Typed, unless a run the user's input did not start is open: the
        // engine keeps typed input out of such a run until it ends, so the
        // message goes by text there and is read at its next boundary.
        let running = registry.activity(&key).is_some_and(|(running, _)| running);
        let typed = !running || registry.direct().in_user_run(&key);
        // Followed before the send: the run it starts may come first.
        registry.direct().sending(&key, &tag);
        let sent = endings
            .while_unsettled(&key, self.deliver_direct(&key, text, typed))
            .await;
        let input = match sent {
            Some(Ok(input)) => input,
            refused => {
                registry.direct().unsent(&key);
                return Err(match refused {
                    Some(Err(err)) => Refusal::new(
                        protocol::HELPER_REFUSED,
                        format!("{name} did not take the message: {err}"),
                    ),
                    _ => ended(name, &agent),
                });
            }
        };
        registry.direct().sent(&key, input);
        // The user's own words for the reviews of the helper's calls,
        // which read the transcript of the conversation it works for
        // (`crate::approval::admission`), named as words to the helper.
        let n = self.inputs.fetch_add(1, Ordering::Relaxed);
        let input_key = InputKey::new(format!("rkat-helper:{}:{n}", std::process::id()));
        self.core
            .engine
            .record_user_input(&tag.owner, input_key, &direct_review_words(name, text));
        tracing::info!(helper = %key, %agent, "the user wrote to a helper directly");
        self.audit(
            crate::daemon::audit::Line::event("helper_message", key.to_string()).of_agent(&agent),
        );
        let note = crate::daemon::composed::direct_wrote_note(name, text);
        let agents = Arc::clone(&self.agents);
        tokio::spawn(async move { agents.tell_direct(&agent, &session, note).await });
        Ok(Empty {})
    }

    /// Send the user's `text` to the helper `key`: by the engine's typed
    /// route when `typed` ([`super::super::agents::send_user_input`]),
    /// else, or when the engine refuses the typed route for the member's
    /// mode, as an operator steer with the marker line
    /// ([`crate::daemon::composed::direct_message`]). Answers the input a
    /// text steer was admitted as (`None` for the typed route: the engine
    /// names none).
    async fn deliver_direct(
        &self,
        key: &crate::mobs::HelperKey,
        text: &str,
        typed: bool,
    ) -> Result<Option<meerkat_core::lifecycle::InputId>, meerkat_mob::MobError> {
        if typed {
            match super::super::agents::send_user_input(
                &self.core,
                &key.mob,
                key.member.clone(),
                text,
            )
            .await
            {
                Ok(()) => return Ok(None),
                Err(meerkat_mob::MobError::UnsupportedForMode { reason, .. }) => {
                    tracing::info!(helper = %key, %reason, "the user's message goes by text: the typed route is refused for this member");
                }
                Err(err) => return Err(err),
            }
        }
        super::super::agents::steer_member_as(
            &self.core,
            &key.mob,
            key.member.clone(),
            crate::daemon::composed::direct_message(text),
        )
        .await
    }
}

/// The user's `text` to the helper `name`, as the reviews of its calls
/// (and its caller's) read it among the user's words.
fn direct_review_words(name: &str, text: &str) -> String {
    format!("(written to helper `{name}` directly) {text}")
}
