//! The transcript of a stored conversation, as blocks.

use meerkat_core::{AssistantBlock, Message, TranscriptUserRole};

use super::{Block, ToolState};

/// Transcript blocks for a stored conversation's `messages` (read from the
/// daemon): user text, assistant text and tool calls. Each call is paired
/// with its stored result by tool-use id, as live: whether it failed, its
/// outcome and its preview; a call with no stored result is drawn done.
/// Runtime notices and injected context are not shown; a compaction's
/// summary is its folded line.
#[must_use]
pub fn blocks_from_messages(messages: &[Message]) -> Vec<Block> {
    let mut blocks = Vec::new();
    // Each call's block, by its tool-use id, until its result comes.
    let mut calls: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    // The reply to `/compact`'s own prompt is not shown either.
    let mut compact_reply = false;
    for message in messages {
        match message {
            Message::User(user) if user.transcript_role == TranscriptUserRole::Conversational => {
                let text = user.text_content();
                compact_reply = text == crate::ui::COMPACT_PROMPT;
                if !text.is_empty() && !compact_reply {
                    blocks.extend(restored_user(text));
                }
            }
            // The summary a compaction left in the earlier conversation's
            // place: its folded line, as live (the figures are not stored).
            Message::User(user) if user.transcript_role.is_compaction_summary() => {
                blocks.push(Block::Compaction {
                    line: "compacted: the earlier conversation, summarised".to_string(),
                    summary: Some(Ok(super::summary_row_text(user))),
                    collapsed: true,
                });
            }
            Message::BlockAssistant(_) if compact_reply => compact_reply = false,
            Message::BlockAssistant(assistant) => {
                blocks.extend(prose_blocks(&assistant.blocks));
                for call in assistant.tool_calls() {
                    let args = serde_json::from_str(call.args.get())
                        .unwrap_or_else(|_| serde_json::Value::String(call.args.get().to_string()));
                    calls.insert(call.id.to_string(), blocks.len());
                    blocks.push(restored_tool_block(call.name, args));
                }
            }
            Message::ToolResults { results, .. } => {
                for result in results {
                    if let Some(at) = calls.remove(&result.tool_use_id)
                        && let Some(block) = blocks.get_mut(at)
                    {
                        restore_result(block, &result.text_content(), result.is_error);
                    }
                }
            }
            Message::SystemNotice(notice) => {
                blocks.extend(peer_blocks(notice));
                blocks.extend(outcome_blocks(notice));
            }
            _ => {}
        }
    }
    // A skill call shows what was typed, as live.
    for block in &mut blocks {
        super::typed_form(block);
    }
    blocks
}

/// A stored user message that is a whole note of helpers' endings (the
/// daemon's words, [`crate::daemon::agents::endings::note_summary`]), as
/// its folded block.
fn restored_note(text: &str) -> Option<Block> {
    crate::daemon::agents::endings::note_summary(text)?;
    super::helper_note(crate::daemon::agents::HELPER_ENDED_LABEL, text, None, true)
}

/// A stored user message as the live view shows it
/// ([`super::Transcript::remote_input`]): a note of helpers' endings the
/// daemon started a run with as its folded line; notes held after an
/// interrupt that travelled with the user's words as their folded line,
/// then the words; else the user's message.
fn restored_user(text: String) -> Vec<Block> {
    if let Some(note) = restored_note(&text) {
        return vec![note];
    }
    // A helper's first task (a fork's inside the engine's wrapping) is its
    // caller's, named by the daemon's header: never the user's band.
    let task = super::helpers::fork_task(&text).unwrap_or(&text);
    if let Some((caller, task)) = crate::daemon::composed::from_caller(task) {
        return vec![Block::Task {
            label: format!("task from {caller}"),
            text: task.to_string(),
        }];
    }
    // The user's words to a helper sent by text: the marker taken off (by
    // the typed route they are the message itself, the engine's label row
    // apart and not shown).
    if let Some(words) = crate::daemon::composed::direct_words(&text) {
        return vec![Block::User {
            text: words.to_string(),
        }];
    }
    // The daemon's own words, as one dim line: never the user's band.
    if let Some(line) = super::composed_input(&text) {
        return vec![Block::Notice {
            level: super::NoticeLevel::Info,
            text: line.to_string(),
        }];
    }
    // The user's words and the notes of a direct exchange with a helper
    // that waited for them: the words, then the notes' one dim line.
    if let Some((words, _)) = crate::daemon::composed::split_direct_notes(&text) {
        let mut blocks = restored_user(words.to_string());
        blocks.push(Block::Notice {
            level: super::NoticeLevel::Info,
            text: crate::daemon::composed::DIRECT_LABEL.to_string(),
        });
        return blocks;
    }
    // The user's words and the waited note behind them, one run's input.
    if let Some(words) = crate::daemon::composed::before_waited(&text) {
        let mut blocks = restored_user(words.to_string());
        blocks.push(Block::Notice {
            level: super::NoticeLevel::Info,
            text: crate::daemon::waited::WAITED_LABEL.to_string(),
        });
        return blocks;
    }
    if let Some((held, words)) = super::split_held(&text) {
        let note = (!held.is_empty())
            .then(|| {
                super::helper_note(crate::daemon::agents::HELPER_ENDED_LABEL, held, None, true)
            })
            .flatten();
        let words = (!words.is_empty()).then(|| Block::User {
            text: words.to_string(),
        });
        return note.into_iter().chain(words).collect();
    }
    vec![Block::User { text }]
}

/// The prose of one stored assistant message (one model step), by the
/// module's rule ([`super`]): its text blocks joined as they are, as the
/// engine joins them, whatever provider parts or items they were; a
/// restored conversation shows no reasoning, so nothing visible parts
/// them. Text that is only whitespace shows nothing and is no block. A
/// text block that opens with the line `thought` is a model's reasoning
/// sent as text ([`super::leaked_thought`]): it is drawn as the collapsed
/// reasoning it is, and parts the prose around it.
fn prose_blocks(blocks: &[AssistantBlock]) -> Vec<Block> {
    fn prose(md: &mut String, out: &mut Vec<Block>) {
        let md = std::mem::take(md);
        if !md.trim().is_empty() {
            out.push(Block::Assistant { md });
        }
    }
    let mut out = Vec::new();
    let mut md = String::new();
    for block in blocks {
        let AssistantBlock::Text { text, .. } = block else {
            continue;
        };
        match super::leaked_thought(text) {
            super::Thought::Is(reasoning) => {
                prose(&mut md, &mut out);
                if !reasoning.trim().is_empty() {
                    out.push(Block::Reasoning {
                        text: reasoning.to_string(),
                        collapsed: true,
                    });
                }
            }
            super::Thought::Undecided | super::Thought::Not => md.push_str(text),
        }
    }
    prose(&mut md, &mut out);
    out
}

/// The peer messages another agent sent, of a committed system notice
/// (a comms notice's incoming messages).
fn peer_blocks(notice: &meerkat_core::SystemNoticeMessage) -> Vec<Block> {
    use meerkat_core::{
        CommsNoticeKind, SystemNoticeBlock, SystemNoticeDirection, SystemNoticeKind,
    };
    if notice.kind != SystemNoticeKind::Comms {
        return Vec::new();
    }
    notice
        .blocks
        .iter()
        .filter_map(|block| match block {
            SystemNoticeBlock::Comms {
                kind: CommsNoticeKind::Message,
                direction: SystemNoticeDirection::Incoming,
                peer,
                content,
                ..
            } => {
                let from = peer
                    .as_ref()
                    .and_then(|peer| peer.display_name.clone())
                    .unwrap_or_default();
                let text: String = content
                    .iter()
                    .filter_map(|block| match block {
                        meerkat_core::ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let body = crate::ui::peer::body(&from, &text);
                // A blank message draws nothing, as live.
                if body.trim().is_empty() {
                    return None;
                }
                // The conversation's own agent received it.
                Some(Block::Peer {
                    from: crate::ui::peer::short_name(&from).to_string(),
                    text: body,
                    collapsed: true,
                    to: None,
                })
            }
            _ => None,
        })
        .collect()
}

/// A detached job's durable outcome record (a fork's report) as the live
/// transcript shows it ([`super::outcome::JobOutcome`]); a detail of
/// another shape is left out.
fn outcome_blocks(notice: &meerkat_core::SystemNoticeMessage) -> Vec<Block> {
    use meerkat_core::SystemNoticeBlock;
    notice
        .blocks
        .iter()
        .filter_map(|block| match block {
            SystemNoticeBlock::BackgroundJob {
                job_id,
                display_name,
                status,
                detail: Some(detail),
                ..
            } => super::outcome::JobOutcome::of(
                display_name.as_deref().unwrap_or("job"),
                job_id,
                status.as_str(),
                detail,
            )
            .map(|outcome| outcome.block()),
            _ => None,
        })
        .collect()
}

/// A restored call's `block` with its stored result `text`: failed or not,
/// its outcome and its preview, as a live result sets them.
fn restore_result(block: &mut Block, text: &str, is_error: bool) {
    let Block::Tool {
        tool,
        args,
        state,
        outcome,
        result_preview,
        ..
    } = block
    else {
        return;
    };
    *state = ToolState::Done {
        is_error,
        duration_ms: 0,
    };
    *result_preview = Some(text)
        .filter(|text| !text.is_empty())
        .map(super::Preview::of);
    *outcome = super::Transcript::outcome_of(tool, args, state, text);
}

/// A stored call as a done tool block (its line's paths are made again
/// with the transcript's path view, [`super::Transcript::reset`]).
fn restored_tool_block(tool: &str, args: serde_json::Value) -> Block {
    let head = super::tool_line::head(tool, None, &args, &super::tool_line::PathView::default());
    Block::Tool {
        tool: tool.to_string(),
        tag: None,
        args,
        head,
        outcome: super::tool_line::Outcome::default(),
        ticked: 0,
        state: ToolState::Done {
            is_error: false,
            duration_ms: 0,
        },
        result_preview: None,
        diff: None,
        note: None,
        depth: 0,
        collapsed: true,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use meerkat_core::UserMessage;

    /// A committed peer message (a comms notice, as the engine stores an
    /// incoming one) is restored as a block labelled with its sender; an
    /// outgoing one is not shown, nor one with a blank body.
    #[test]
    fn a_committed_peer_message_is_restored_labelled() {
        use meerkat_core::{
            CommsNoticeKind, ContentBlock, SystemNoticeBlock, SystemNoticeDirection,
            SystemNoticeKind, SystemNoticeMessage, SystemNoticePeer,
        };
        let comms_with = |direction, words: &str| SystemNoticeBlock::Comms {
            kind: CommsNoticeKind::Message,
            direction,
            peer: Some(SystemNoticePeer {
                id: serde_json::from_value(serde_json::json!(
                    "46d5fbeb-acb0-5a56-a10f-31dd0fb07f9e"
                ))
                .unwrap(),
                display_name: Some("tui/main/main-gak7".into()),
            }),
            sender_taint: None,
            request_id: None,
            intent: None,
            status: None,
            summary: Some("Peer message".into()),
            payload: None,
            content: vec![ContentBlock::Text {
                text: format!("Peer message from tui/main/main-gak7:\n{words}"),
            }],
            delivery_id: None,
            in_reply_to: None,
        };
        let notice_with = |direction, words: &str| {
            Message::SystemNotice(SystemNoticeMessage {
                kind: SystemNoticeKind::Comms,
                runtime_origin: None,
                body: Some("Peer message".into()),
                blocks: vec![comms_with(direction, words)],
                created_at: meerkat_core::types::message_timestamp_now(),
            })
        };
        let notice = |direction| notice_with(direction, "I am changing src/lib.rs");
        assert_eq!(
            blocks_from_messages(&[
                notice(SystemNoticeDirection::Incoming),
                notice(SystemNoticeDirection::Outgoing),
                notice_with(SystemNoticeDirection::Incoming, ""),
                notice_with(SystemNoticeDirection::Incoming, "  \n "),
            ]),
            vec![Block::Peer {
                from: "main-gak7".into(),
                text: "I am changing src/lib.rs".into(),
                collapsed: true,
                to: None,
            }]
        );
    }

    /// Each stored call is paired with its stored result by tool-use id: a
    /// failed one restores failed with its reason and its preview, a
    /// successful one done with its preview; one with no result is done.
    #[test]
    fn stored_calls_restore_with_their_results() {
        use meerkat_core::{BlockAssistantMessage, StopReason, ToolResult};
        let call = |id: &str, command: &str| AssistantBlock::ToolUse {
            id: id.into(),
            name: "shell".into(),
            args: serde_json::value::to_raw_value(&serde_json::json!({ "command": command }))
                .unwrap(),
            meta: None,
        };
        let messages = [
            Message::BlockAssistant(BlockAssistantMessage::new(
                vec![call("a", "make"), call("b", "ls"), call("c", "pwd")],
                StopReason::ToolUse,
            )),
            Message::tool_results(vec![
                ToolResult::new("b".into(), "src\n".into(), false),
                ToolResult::new(
                    "a".into(),
                    "make: *** No rule to make target 'all'. Stop.".into(),
                    true,
                ),
            ]),
        ];
        let blocks = blocks_from_messages(&messages);
        let state = |n: usize| match &blocks[n] {
            Block::Tool {
                state,
                result_preview,
                ..
            } => (state.clone(), result_preview.is_some()),
            other => panic!("{other:?}"),
        };
        assert!(matches!(
            state(0),
            (ToolState::Done { is_error: true, .. }, true)
        ));
        assert!(matches!(
            state(1),
            (
                ToolState::Done {
                    is_error: false,
                    ..
                },
                true
            )
        ));
        assert!(matches!(
            state(2),
            (
                ToolState::Done {
                    is_error: false,
                    ..
                },
                false
            )
        ));
        let Block::Tool { outcome, .. } = &blocks[0] else {
            unreachable!()
        };
        assert!(
            outcome
                .text
                .as_deref()
                .is_some_and(|t| t.contains("No rule")),
            "{outcome:?}"
        );
    }

    /// The summary a compaction left restores as its folded line holding
    /// the summary without the engine's lead-in, and without the handover
    /// the row may carry; it is never the user's band.
    #[test]
    fn a_compaction_summary_restores_as_its_folded_line() {
        let summary = format!(
            "{}The user is refactoring the parser.",
            meerkat_core::COMPACTION_SUMMARY_PREFIX
        );
        // A row that carries the agent's handover holds it as a structured
        // block beside the text (the model reads it; the line does not).
        let mut row = UserMessage::compaction_summary(summary);
        let mut handover = meerkat_core::CompactionHandover::default();
        handover.obligations = vec!["OBLIG-1".into()];
        row.content.push(handover.summary_block().unwrap());
        assert!(row.text_content().contains("OBLIG-1"));
        let blocks = blocks_from_messages(&[
            Message::User(row.clone()),
            Message::User(UserMessage::text("next")),
        ]);
        assert_eq!(
            crate::ui::transcript::latest_compaction_summary(&[Message::User(row)]).as_deref(),
            Some("The user is refactoring the parser.")
        );
        assert_eq!(
            blocks,
            vec![
                Block::Compaction {
                    line: "compacted: the earlier conversation, summarised".into(),
                    summary: Some(Ok("The user is refactoring the parser.".into())),
                    collapsed: true,
                },
                Block::User {
                    text: "next".into()
                },
            ]
        );
    }

    /// A fork's durable outcome record restores as the compact block the
    /// live transcript shows.
    #[test]
    fn a_fork_outcome_restores_as_its_compact_block() {
        let detail = serde_json::json!({
            "agent_identity": "kid",
            "bounded_result": {"label": "fork_off_result", "status": "completed", "text": "done well"},
            "member_ref": "x",
            "status": "completed",
            "turns": 1,
            "tool_calls": 0
        })
        .to_string();
        let notice = meerkat_core::SystemNoticeMessage::persisted_background_job(
            "fork_off",
            "job-9",
            meerkat_core::event::BackgroundJobTerminalStatus::Completed,
            detail.clone(),
        );
        let restored = blocks_from_messages(&[Message::SystemNotice(notice)]);
        let live =
            super::super::outcome::JobOutcome::from_detail("fork_off", Some("job-9"), &detail)
                .unwrap()
                .block();
        assert_eq!(restored, vec![live]);
    }

    /// A background shell job's stored end restores as the block the live
    /// transcript shows for it.
    #[test]
    fn a_background_shell_job_s_end_restores_as_its_outcome() {
        let notice = meerkat_core::SystemNoticeMessage::persisted_background_job(
            "shell background job job_00000000abcdef",
            "job_00000000abcdef",
            meerkat_core::event::BackgroundJobTerminalStatus::Completed,
            "JOB-OUT\n".to_string(),
        );
        let restored = blocks_from_messages(&[Message::SystemNotice(notice)]);
        let live = super::super::outcome::JobOutcome::shell(
            "job_00000000abcdef",
            "completed",
            "JOB-OUT\n",
        )
        .block();
        assert_eq!(restored, vec![live]);
    }

    /// The stored shape of an answer a provider cut into two message items
    /// (each text block with its own item's meta) with a blank reasoning
    /// and a blank text between, before a tool call: one prose block, the
    /// parts joined as they are, then the call; a message of blank text
    /// only is no block.
    #[test]
    fn a_stored_answer_cut_into_parts_restores_as_one_block() {
        use meerkat_core::{BlockAssistantMessage, ProviderMeta, StopReason};
        let item = |id: &str| {
            Some(Box::new(ProviderMeta::OpenAi {
                id: id.into(),
                encrypted_content: None,
                phase: None,
                response_id: Some("resp_1".into()),
            }))
        };
        let text = |text: &str, id: &str| AssistantBlock::Text {
            text: text.into(),
            meta: item(id),
        };
        let answer = BlockAssistantMessage::new(
            vec![
                text("> The old reader was remov", "msg_1"),
                AssistantBlock::Reasoning {
                    text: " \n".into(),
                    meta: None,
                },
                text("", "msg_2"),
                text("ed; the new one stays.", "msg_3"),
                AssistantBlock::ToolUse {
                    id: "call_1".into(),
                    name: "read_file".into(),
                    args: serde_json::value::RawValue::from_string(r#"{"path":"a"}"#.into())
                        .unwrap(),
                    meta: None,
                },
            ],
            StopReason::ToolUse,
        );
        let blank = BlockAssistantMessage::new(vec![text(" \n", "msg_4")], StopReason::EndTurn);
        let restored = blocks_from_messages(&[
            Message::BlockAssistant(answer),
            Message::BlockAssistant(blank),
        ]);
        assert_eq!(restored.len(), 2, "{restored:#?}");
        assert_eq!(
            restored[0],
            Block::Assistant {
                md: "> The old reader was removed; the new one stays.".into()
            }
        );
        assert!(matches!(&restored[1], Block::Tool { tool, .. } if tool == "read_file"));
    }

    /// A stored text block that opens with the line `thought` (a model's
    /// reasoning sent as text) restores as collapsed reasoning without the
    /// line, the answer's own text block after it as prose; a block that
    /// merely begins with the word is prose.
    #[test]
    fn a_stored_leaked_thought_restores_as_reasoning() {
        use meerkat_core::{BlockAssistantMessage, StopReason};
        let text = |text: &str| AssistantBlock::Text {
            text: text.into(),
            meta: None,
        };
        let answer = BlockAssistantMessage::new(
            vec![
                text("thought\n- check the build\n- draft: it passes"),
                text("The build passes."),
            ],
            StopReason::EndTurn,
        );
        let plain =
            BlockAssistantMessage::new(vec![text("thought about it: yes")], StopReason::EndTurn);
        let restored = blocks_from_messages(&[
            Message::BlockAssistant(answer),
            Message::BlockAssistant(plain),
        ]);
        assert_eq!(
            restored,
            vec![
                Block::Reasoning {
                    text: "- check the build\n- draft: it passes".into(),
                    collapsed: true
                },
                Block::Assistant {
                    md: "The build passes.".into()
                },
                Block::Assistant {
                    md: "thought about it: yes".into()
                },
            ]
        );
    }

    /// A stored call of a tool not offered (`reply_to_peer`, which an
    /// earlier build offered) restores as a tool block like any call.
    #[test]
    fn a_stored_call_of_a_withdrawn_tool_restores_as_its_block() {
        use meerkat_core::{BlockAssistantMessage, StopReason};
        let call = BlockAssistantMessage::new(
            vec![AssistantBlock::ToolUse {
                id: "call_1".into(),
                name: "reply_to_peer".into(),
                args: serde_json::value::RawValue::from_string(
                    r#"{"body":"done","handling_mode":"queue"}"#.into(),
                )
                .unwrap(),
                meta: None,
            }],
            StopReason::ToolUse,
        );
        let restored = blocks_from_messages(&[Message::BlockAssistant(call)]);
        assert!(
            matches!(restored.as_slice(), [Block::Tool { tool, .. }] if tool == "reply_to_peer"),
            "{restored:#?}"
        );
        let lines = crate::ui::render::block_lines(&restored[0], 80);
        assert!(!lines.is_empty(), "{restored:#?}");
    }

    /// A conversation re-opened shows a note of a helper's ending the daemon
    /// started a run with as the live view does, folded, not as a prompt
    /// of the user's; a note held after an interrupt that travelled with
    /// the user's words is its folded line too, and the user's message is
    /// their words alone.
    #[test]
    fn a_stored_helper_ending_note_restores_folded() {
        use crate::daemon::agents::endings::{NoteItem, note_text};
        let note = note_text(&[NoteItem {
            label: "review-x".into(),
            how: crate::mobs::endings::How::Done {
                answer: "All good.\nDetails follow.".into(),
            },
            rest: None,
            with: Vec::new(),
        }]);
        let held = format!(
            "{note}\n\n{}\n\nnow fix it",
            crate::daemon::local::HELD_NOTE_SEPARATOR
        );
        let restored = blocks_from_messages(&[
            Message::User(UserMessage::text(note.clone())),
            Message::User(UserMessage::text(held)),
        ]);
        assert_eq!(
            restored,
            vec![
                Block::HelperNote {
                    title: "helper review-x finished".into(),
                    first: "All good.".into(),
                    text: note.clone(),
                    helpers: vec!["review-x".into()],
                    failed: false,
                    kind: crate::daemon::agents::endings::NoteKind::Finished,
                    collapsed: true,
                    paired: false,
                },
                Block::HelperNote {
                    title: "helper review-x finished".into(),
                    first: "All good.".into(),
                    text: note,
                    helpers: vec!["review-x".into()],
                    failed: false,
                    kind: crate::daemon::agents::endings::NoteKind::Finished,
                    collapsed: true,
                    paired: false,
                },
                Block::User {
                    text: "now fix it".into()
                },
            ]
        );
    }

    /// Messages the daemon of 0.0.19 held and sent as one (a blank line
    /// between, the held notes in front), as a stored conversation still
    /// holds them, restore as one message of the user's with each text
    /// once.
    #[test]
    fn held_messages_sent_as_one_restore_once() {
        let held = format!(
            "a note of the daemon's\n\n{}\n\nfirst held\n\nsecond held",
            crate::daemon::local::HELD_NOTE_SEPARATOR
        );
        let restored = blocks_from_messages(&[
            Message::User(UserMessage::text("in flight".to_string())),
            Message::User(UserMessage::text(held)),
        ]);
        let users: Vec<&str> = restored
            .iter()
            .filter_map(|block| match block {
                Block::User { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            users,
            ["in flight", "first held\n\nsecond held"],
            "{restored:?}"
        );
    }

    /// A helper's stored conversation: its task (fresh, and a fork's inside
    /// the engine's wrapping) restores under its caller, never as the
    /// user's; the user's typed words as his, the engine's label row not
    /// shown; his words sent by text without their marker. A task stored
    /// before the header (an older build) restores as it did.
    #[test]
    fn a_helper_s_conversation_restores_the_caller_s_task_and_the_user_s_words() {
        use crate::daemon::composed::{USER_SENDER_LABEL, caller_task, direct_message};
        let label = {
            let mut row = UserMessage::text(USER_SENDER_LABEL.to_string());
            row.transcript_role = TranscriptUserRole::InjectedContext;
            row
        };
        let fork = format!(
            "DELEGATED DURABLE FORK\n\nTask:\n{}\n\nExpected output guidance:\nx",
            caller_task("main-ab12", "fork task")
        );
        let restored = blocks_from_messages(&[
            Message::User(UserMessage::text(caller_task("main-ab12", "look around"))),
            Message::User(label),
            Message::User(UserMessage::text("typed words".to_string())),
            Message::User(UserMessage::text(direct_message("text words"))),
            Message::User(UserMessage::text(fork)),
            Message::User(UserMessage::text("an older task".to_string())),
        ]);
        let task = |label: &str, text: &str| Block::Task {
            label: label.into(),
            text: text.into(),
        };
        let user = |text: &str| Block::User { text: text.into() };
        assert_eq!(
            restored,
            [
                task("task from main-ab12", "look around"),
                user("typed words"),
                user("text words"),
                task("task from main-ab12", "fork task"),
                user("an older task"),
            ]
        );
    }

    /// Each input the daemon composed restores as its one dim line, never
    /// as the user's message; the user's own words around them stay his.
    #[test]
    fn a_daemon_composed_input_restores_as_a_dim_line() {
        use crate::daemon::{checkpoint, prepare};
        let prepare_request = format!(
            "Your context is at 150k of 200k tokens and needs compacting soon. At the next good point in your work: write down your plan. {}",
            prepare::READY_SUFFIX
        );
        let composed = [
            prepare_request,
            "Your context is at 180k tokens and still growing: do it now: write down your plan, then `compact_ready`.".to_string(),
            checkpoint::status_request(40),
            checkpoint::CONTINUE_INSTRUCTION.to_string(),
            crate::approval::mode::PLAN_ON_NOTE.to_string(),
            crate::approval::mode::PLAN_OFF_NOTE.to_string(),
            "The user approved your blocked call `shell git push` by allowing it once.".to_string(),
            "files changed: src/a.rs, src/b.rs".to_string(),
            crate::daemon::agents::READ_ONLY_COMMS_NOTE.to_string(),
            crate::daemon::waited::WAITED_NOTE.to_string(),
            crate::daemon::oom::Counter::Machine {
                vmstat: "/proc/vmstat".into(),
            }
            .note(),
            crate::daemon::oom::Counter::Cgroup {
                events: "/c/memory.events".into(),
                limit: 2 << 30,
            }
            .note(),
        ];
        let mut messages = vec![Message::User(UserMessage::text("MY-ASK"))];
        messages.extend(
            composed
                .iter()
                .map(|text| Message::User(UserMessage::text(text.clone()))),
        );
        let blocks = blocks_from_messages(&messages);
        assert_eq!(blocks.len(), 1 + composed.len(), "{blocks:#?}");
        assert_eq!(
            blocks[0],
            Block::User {
                text: "MY-ASK".into()
            }
        );
        for block in &blocks[1..] {
            assert!(
                matches!(
                    block,
                    Block::Notice {
                        level: super::super::NoticeLevel::Info,
                        ..
                    }
                ),
                "{block:?}"
            );
        }
    }

    /// The user's words and the waited note behind them, stored as one
    /// run's input: the words as the user's, the note as its dim line.
    #[test]
    fn the_user_s_words_and_the_waited_note_restore_apart() {
        use crate::daemon::waited::{WAITED_LABEL, WAITED_NOTE};
        let joined = format!("MY-WORDS\n\n{WAITED_NOTE}");
        let blocks = blocks_from_messages(&[Message::User(UserMessage::text(joined.clone()))]);
        assert_eq!(
            blocks,
            vec![
                Block::User {
                    text: "MY-WORDS".into()
                },
                Block::Notice {
                    level: super::super::NoticeLevel::Info,
                    text: WAITED_LABEL.into()
                }
            ]
        );
        assert_eq!(
            crate::acp::replay::typed_words(&joined).as_deref(),
            Some("MY-WORDS")
        );
        assert_eq!(crate::acp::replay::typed_words(WAITED_NOTE), None);
    }

    #[test]
    fn restored_blocks_skip_injected_context() {
        let messages = vec![
            Message::User(UserMessage::text("hello")),
            Message::User(UserMessage::injected_context("ambient")),
        ];
        assert_eq!(
            blocks_from_messages(&messages),
            vec![Block::User {
                text: "hello".into()
            }]
        );
    }
}
