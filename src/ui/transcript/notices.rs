//! The transcript's notices for engine events that have no block of their
//! own: retries, compaction skips and the rest of the upstream events.

use meerkat_core::event::BackgroundJobTerminalStatus;
use meerkat_core::{AgentEvent, LlmRetrySchedule};

use super::NoticeLevel;

/// The retry notice: the attempt it schedules counted with the original
/// call (the engine's `plan.attempt` numbers the retries from 1 and
/// `plan.max_retries` counts only them, so the first retry is attempt 2 of
/// `max_retries + 1`), the diagnostic and the back-off delay.
pub(super) fn retry_notice(retry: &LlmRetrySchedule) -> String {
    format!(
        "⟳ attempt {}/{}: {} ({}ms)",
        retry.plan.attempt.saturating_add(1),
        retry.plan.max_retries.saturating_add(1),
        retry.failure.message,
        retry.plan.selected_delay_ms
    )
}

/// A change of the agent's tools in plain words, or `None` when it adds
/// nothing to what the transcript shows: the tool list taking in a
/// `tool_search`'s reveal (its call's line says what was revealed), and the
/// engine's bookkeeping of hidden tools, draw nothing; a server's tools
/// coming, going or failing, and tools closed by a failure, are said.
fn tool_change_notice(
    payload: &meerkat_core::event::ToolConfigChangedPayload,
) -> Option<(NoticeLevel, String)> {
    use meerkat_core::event::{
        ExternalToolDeltaPhase, ToolConfigChangeOperation, ToolConfigChangeStatus,
    };
    let target = &payload.target;
    match payload.status_info() {
        ToolConfigChangeStatus::BoundaryApplied { .. }
        | ToolConfigChangeStatus::DeferredCatalogDelta { .. } => None,
        ToolConfigChangeStatus::WarningFailedClosed { error } => Some((
            NoticeLevel::Warn,
            format!("some tools are unavailable: {error}"),
        )),
        ToolConfigChangeStatus::ExternalToolDelta { phase, detail, .. } => match phase {
            ExternalToolDeltaPhase::Pending | ExternalToolDeltaPhase::Draining => None,
            ExternalToolDeltaPhase::Failed => Some((
                NoticeLevel::Warn,
                match detail {
                    Some(detail) => format!("the tools of `{target}` failed: {detail}"),
                    None => format!("the tools of `{target}` failed"),
                },
            )),
            ExternalToolDeltaPhase::Applied | ExternalToolDeltaPhase::Forced => {
                let what = match payload.operation {
                    ToolConfigChangeOperation::Add => "are available",
                    ToolConfigChangeOperation::Remove => "were removed",
                    ToolConfigChangeOperation::Reload => "were reloaded",
                };
                Some((NoticeLevel::Info, format!("the tools of `{target}` {what}")))
            }
        },
    }
}

/// Notices for the upstream events the transcript has no dedicated block for.
///
/// Model fallback, background jobs, tool-config changes, peer content, run
/// resumption and request-bounded tool results become notices. A steered
/// message's `boundary_append_applied` yields `None`: the runner maps it to
/// [`crate::ui::Msg::SteerDelivered`] and its placeholder becomes the user block.
/// Events with no user-facing meaning (run/hook/interaction lifecycle,
/// accounting disputes, transcript rewrites, cache breakpoints, reasoning
/// lowering) yield `None`.
pub(super) fn upstream_notice(event: &AgentEvent) -> Option<(NoticeLevel, String)> {
    let notice = match event {
        AgentEvent::BoundaryAppendsDiscarded(discarded) => (
            NoticeLevel::Info,
            format!(
                "↺ {} message(s) taken back out of the stopped step; the runtime delivers them again",
                discarded.input_ids.len()
            ),
        ),
        AgentEvent::ModelFallbackCommitted {
            previous, target, ..
        } => (
            NoticeLevel::Warn,
            format!("⇄ model fallback: {} → {}", previous.model, target.model),
        ),
        AgentEvent::ModelFallbackTargetFailed { target, error, .. } => (
            NoticeLevel::Warn,
            format!(
                "✗ fallback model {} failed: {}",
                target.model, error.message
            ),
        ),
        AgentEvent::BackgroundJobCompleted {
            display_name,
            terminal_status,
            detail,
            ..
        } => {
            let level = if *terminal_status == BackgroundJobTerminalStatus::Completed {
                NoticeLevel::Info
            } else {
                NoticeLevel::Warn
            };
            let mut text = format!("⚙ {display_name}: {}", terminal_status.as_str());
            if !detail.is_empty() {
                text.push_str(" — ");
                text.push_str(detail);
            }
            (level, text)
        }
        AgentEvent::ToolConfigChanged { payload } => return tool_change_notice(payload),
        AgentEvent::PeerContentIngested { kind, .. } => (
            NoticeLevel::Info,
            format!("✉ peer content received ({kind:?})"),
        ),
        AgentEvent::RunResumed { round, .. } => {
            (NoticeLevel::Info, format!("⟳ run resumed (round {round})"))
        }
        AgentEvent::ToolResultsBoundedForRequest { results, .. } => {
            let names = results
                .iter()
                .map(|r| format!("{} {}/{} bytes", r.tool_name, r.kept_bytes, r.total_bytes))
                .collect::<Vec<_>>()
                .join(", ");
            (
                NoticeLevel::Info,
                format!("tool results trimmed for the request: {names}"),
            )
        }
        AgentEvent::TurnUsageAccountingUnmeasured { .. } => (
            NoticeLevel::Info,
            "the provider reported no usage for a turn; the cost readout misses it".to_string(),
        ),
        AgentEvent::ServerToolContent { kind, .. } => {
            (NoticeLevel::Info, format!("◆ server tool: {kind}"))
        }
        AgentEvent::AssistantImageAppended { .. } => (
            NoticeLevel::Info,
            "◆ image added to the transcript".to_string(),
        ),
        _ => return None,
    };
    Some(notice)
}

/// Why a requested compaction (`/compact now`) compacted nothing.
pub(super) fn compaction_skipped(reason: meerkat_core::RequestedCompactionSkipReason) -> String {
    use meerkat_core::RequestedCompactionSkipReason as Why;
    let why = match reason {
        Why::FirstModelRequest => "the conversation has no model call to compact yet",
        Why::NothingToFold => "nothing older than the turn in flight to fold",
        _ => "the engine found nothing to fold",
    };
    format!("/compact: nothing was compacted ({why})")
}

/// What to do when a compaction's result could not be saved: the
/// conversation is unchanged, so `/compact` may simply be tried again; a
/// restart of the daemon brings the agent back with a fresh runtime
/// (its next run revives it as a mob member, which re-places it), and
/// the conversation is kept.
const COMPACTION_NOT_SAVED_ADVICE: &str = "try /compact again; if it fails again, /daemon stop then /daemon start (the conversation is kept) and /compact";

/// A failed compaction in plain words. A refused projection handoff
/// (the engine's runtime would not take the compacted history to save)
/// is told without the engine's wording: nothing was lost, the
/// conversation goes on as it was, and what to do
/// ([`COMPACTION_NOT_SAVED_ADVICE`]); the engine's words are in the
/// daemon's log. When the history as it is no longer fits the model's
/// window, the line says that the agent cannot go on until a compaction
/// is saved. Other failures (the summary call, an empty summary) say the
/// engine's reason, which names the provider's error.
///
/// `None` for a refusal for want of a runtime placement
/// (`RuntimeBindingAbsent`): the daemon repairs that one and says
/// when the user must be told ([`crate::daemon::placement`],
/// [`compaction_not_saved`]).
pub(super) fn compaction_failed(
    reason: &meerkat_core::event::CompactionFailureReason,
) -> Option<String> {
    use meerkat_core::event::{CompactionFailureReason as Why, CompactionPreservedHistoryFit};
    if crate::daemon::placement::is_unplaced(reason) {
        return None;
    }
    Some(match reason {
        Why::ProjectionHandoffRefused {
            preserved_history, ..
        } => compaction_not_saved(*preserved_history == CompactionPreservedHistoryFit::OverWindow),
        other => format!("✗ compaction failed: {other}"),
    })
}

/// The plain line of a compaction whose result the runtime would not
/// store (`over_window`: the history as it is no longer fits the model's
/// window).
#[must_use]
pub(super) fn compaction_not_saved(over_window: bool) -> String {
    let goes_on = if over_window {
        "the conversation is unchanged, but it no longer fits the model's window: the agent cannot go on until a compaction is saved"
    } else {
        "nothing was lost: the conversation is unchanged and goes on uncompacted"
    };
    format!(
        "✗ compaction not saved: the agent's runtime refused to store the compacted history; {goes_on}. {COMPACTION_NOT_SAVED_ADVICE} (the daemon's log has the engine's words)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use meerkat_core::event::{
        ExternalToolDeltaPhase, ToolConfigChangeOperation as Op, ToolConfigChangeStatus as Status,
        ToolConfigChangedPayload as Payload,
    };

    fn notice(payload: Payload) -> Option<(NoticeLevel, String)> {
        upstream_notice(&AgentEvent::ToolConfigChanged { payload })
    }

    /// The retry notice counts attempts with the original call: the
    /// engine's first retry (`attempt` 1 of `max_retries` 3) is attempt 2
    /// of 4, its last attempt 4 of 4.
    #[test]
    fn the_retry_notice_counts_attempts_with_the_original_call() {
        let schedule = |attempt| LlmRetrySchedule {
            failure: meerkat_core::LlmRetryFailure {
                provider: "anthropic".into(),
                kind: meerkat_core::LlmRetryFailureKind::RetryableProviderError,
                retry_after_ms: None,
                duration_ms: None,
                message: "overloaded".into(),
            },
            plan: meerkat_core::LlmRetryPlan {
                attempt,
                max_retries: 3,
                computed_delay_ms: 500,
                selected_delay_ms: 500,
                retry_after_hint_ms: None,
                rate_limit_floor_applied: false,
                budget_capped: false,
            },
        };
        assert_eq!(
            retry_notice(&schedule(1)),
            "⟳ attempt 2/4: overloaded (500ms)"
        );
        assert_eq!(
            retry_notice(&schedule(3)),
            "⟳ attempt 4/4: overloaded (500ms)"
        );
    }

    /// The tool list taking in a search's reveal draws nothing (the
    /// search's own line says what it revealed), and no notice speaks the
    /// engine's words (`Reload tool_scope`).
    #[test]
    fn a_tool_change_is_said_plainly_or_not_at_all() {
        assert_eq!(
            notice(Payload::new(
                Op::Reload,
                "tool_scope",
                Status::boundary_applied(true, true, 3)
            )),
            None
        );
        assert_eq!(
            notice(Payload::new(
                Op::Reload,
                "tool_scope",
                Status::deferred_catalog_delta(1, 0, 0)
            )),
            None
        );
        assert_eq!(
            notice(Payload::new(
                Op::Add,
                "docs",
                Status::external_tool_delta(ExternalToolDeltaPhase::Pending, None)
            )),
            None
        );
        assert_eq!(
            notice(Payload::new(
                Op::Add,
                "docs",
                Status::external_tool_delta(ExternalToolDeltaPhase::Applied, None)
            )),
            Some((
                NoticeLevel::Info,
                "the tools of `docs` are available".to_string()
            ))
        );
        assert_eq!(
            notice(Payload::new(
                Op::Add,
                "docs",
                Status::external_tool_delta(
                    ExternalToolDeltaPhase::Failed,
                    Some("refused".to_string())
                )
            )),
            Some((
                NoticeLevel::Warn,
                "the tools of `docs` failed: refused".to_string()
            ))
        );
        assert_eq!(
            notice(Payload::new(
                Op::Reload,
                "tool_scope",
                Status::warning_failed_closed("no grants")
            )),
            Some((
                NoticeLevel::Warn,
                "some tools are unavailable: no grants".to_string()
            ))
        );
    }

    /// A refused projection handoff, as the engine reports it: told
    /// without the engine's words, saying nothing was lost and what to
    /// do; with a history past the window, that the agent cannot go on.
    /// The refusal a user met (0.1.15, Meerkat 0.9.19: no runtime
    /// placement) is not drawn from the stream at all: the daemon repairs
    /// it and says when to tell (`daemon::placement`). Another failure
    /// keeps the engine's reason.
    #[test]
    fn a_refused_compaction_is_said_plainly_with_what_to_do() {
        use meerkat_core::event::{CompactionFailureReason, CompactionPreservedHistoryFit as Fit};
        use meerkat_core::memory::{CompactionCommitCoordinationError, CompactionHandoffRefusal};
        let refused_with = |refusal, fit| {
            CompactionFailureReason::projection_handoff_refused(
                &CompactionCommitCoordinationError::refused(
                    refusal,
                    "session has no authoritative runtime binding for compaction commit",
                ),
                fit,
                965,
            )
        };
        assert_eq!(
            compaction_failed(&refused_with(
                CompactionHandoffRefusal::RuntimeBindingAbsent,
                Fit::Unclassified
            )),
            None,
            "the daemon's to tell"
        );
        let refused = |fit| {
            compaction_failed(&refused_with(
                CompactionHandoffRefusal::RuntimeEpochRetired,
                fit,
            ))
            .unwrap_or_default()
        };
        let text = refused(Fit::Unclassified);
        assert_eq!(text, compaction_not_saved(false));
        for raw in [
            "RuntimeBindingAbsent",
            "handoff",
            "projection",
            "authoritative",
            "Unclassified",
            "965",
        ] {
            assert!(!text.contains(raw), "{raw}: {text}");
        }
        assert!(text.contains("nothing was lost"), "{text}");
        assert!(text.contains(COMPACTION_NOT_SAVED_ADVICE), "{text}");
        let over = refused(Fit::OverWindow);
        assert_eq!(over, compaction_not_saved(true));
        assert!(
            over.contains("cannot go on until a compaction is saved")
                && !over.contains("nothing was lost"),
            "{over}"
        );
        assert!(over.contains(COMPACTION_NOT_SAVED_ADVICE), "{over}");
        assert_eq!(
            compaction_failed(&CompactionFailureReason::EmptySummary).as_deref(),
            Some("✗ compaction failed: LLM returned empty summary")
        );
    }
}
