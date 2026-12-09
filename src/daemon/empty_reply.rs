//! A model reply the engine reads as empty, made diagnosable.
//!
//! Meerkat 0.9.21 (as 0.9.19) fails a model call whose result has no visible text, no
//! image and no tool call (`meerkat-core` `agent/state.rs`
//! `response_reads_as_empty_output`): it retries the call, then ends the
//! run with `AgentError::llm_empty_response`, whose words say nothing of
//! what did come back. The agents' client wrapper
//! ([`super::schema_compat::SchemaCompat`]) puts every request attempt
//! under [`Observed`] and passes every direct call's result here: a result
//! that reads as empty by the engine's rule ([`reads_as_empty`]) is one
//! warning in the daemon's log with its [`EmptyReply`] facts, and, for an
//! agent's turn, one [`super::protocol::EMPTY_REPLY`] to the clients keyed by the
//! turn's assistant message id. The engine's `turn_started` and
//! `retrying` events name the same id (the attempt is handed it and every
//! retry of the turn reuses it), so a client ties the facts to the run it
//! reports failed exactly (`ui::failures`).
//!
//! Nothing here changes a result or what the engine decides of it: an
//! empty reply is legitimate after earlier visible output and where the
//! engine allows an empty success. Only counts and the provider's names
//! are kept: never a message's content, reasoning text or the request.

use std::sync::Arc;

use async_trait::async_trait;
use meerkat_core::{
    AgentError, AgentLlmRequestAttempt, AssistantBlock, AssistantMessageId, LlmStreamResult,
    ProviderStopDetail, StopReason,
};

use super::protocol::{EmptyReply, EmptyReplyNote};
use crate::late::Late;

/// The longest provider stop reason kept (a filter's or a block's name).
const REASON_CHARS: usize = 64;

/// Whether a reply of `blocks` that stopped for `stop` is empty, by the
/// engine's rule: it mirrors `meerkat-core` 0.9.21 `agent/state.rs`
/// `response_reads_as_empty_output` (private there). A refusal, a content
/// filter or a full context window is not empty (the engine fails those
/// otherwise), nor is a paused server-tool turn with server tool content;
/// anything else is empty unless
/// [`meerkat_core::assistant_blocks_have_visible_or_actionable_output`]
/// finds visible text, an image, a tool call or a reasoning block with
/// text or provider metadata.
#[must_use]
pub fn reads_as_empty(blocks: &[AssistantBlock], stop: StopReason) -> bool {
    match stop {
        StopReason::Refusal | StopReason::ContentFilter | StopReason::ContextWindowExceeded => {
            false
        }
        StopReason::PauseTurn
            if blocks
                .iter()
                .any(|block| matches!(block, AssistantBlock::ServerToolContent { .. })) =>
        {
            false
        }
        _ => !meerkat_core::assistant_blocks_have_visible_or_actionable_output(blocks),
    }
}

/// What `result` from `provider`'s `model` held, when it reads as empty
/// ([`reads_as_empty`]); `None` otherwise. The model is the one its usage
/// was accounted to when it names one.
#[must_use]
pub fn facts(provider: &str, model: &str, result: &LlmStreamResult) -> Option<EmptyReply> {
    let blocks = result.blocks();
    if !reads_as_empty(blocks, result.stop_reason()) {
        return None;
    }
    let count = |is: fn(&AssistantBlock) -> bool| blocks.iter().filter(|block| is(block)).count();
    let usage = result.usage();
    let model = usage
        .provider_accounting
        .as_ref()
        .map(|accounting| accounting.model.trim())
        .filter(|accounted| !accounted.is_empty())
        .unwrap_or(model);
    Some(EmptyReply {
        provider: provider.to_string(),
        model: model.to_string(),
        stop: result.stop_reason(),
        blocks: blocks.len(),
        blank_text: count(|block| {
            matches!(
                block,
                AssistantBlock::Text { .. } | AssistantBlock::Transcript { .. }
            )
        }),
        empty_reasoning: count(|block| matches!(block, AssistantBlock::Reasoning { .. })),
        server_tool: count(|block| matches!(block, AssistantBlock::ServerToolContent { .. })),
        output_tokens: usage.output_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        provider_reason: result.stop_detail().and_then(provider_reason),
    })
}

/// The provider's own name for why it stopped, never its prose: an
/// Anthropic refusal's category, an OpenAI or Gemini raw reason.
fn provider_reason(detail: &ProviderStopDetail) -> Option<String> {
    let reason = match detail {
        ProviderStopDetail::Anthropic { category, .. } => category.as_deref()?,
        ProviderStopDetail::OpenAi { reason, .. } | ProviderStopDetail::Gemini { reason, .. } => {
            reason.as_str()
        }
        _ => return None,
    };
    let reason = crate::text::one_line(reason.trim());
    let (head, _) = crate::text::head_chars(&reason, REASON_CHARS);
    (!head.is_empty()).then(|| head.to_string())
}

/// Where each agent's empty reply goes to its clients.
pub type Outlet = Box<dyn Fn(&EmptyReplyNote) + Send + Sync>;

/// The empty replies the agents' client wrapper sees: logged, and pushed
/// through the outlet the daemon's start-up binds once its clients' hub
/// exists ([`Self::bind`]).
#[derive(Default)]
pub struct EmptyReplies {
    outlet: Late<Outlet>,
}

impl std::fmt::Debug for EmptyReplies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmptyReplies")
            .field("outlet", &self.outlet)
            .finish()
    }
}

impl EmptyReplies {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Push each agent turn's empty reply through `outlet`: whether this
    /// call bound it (`false`: it was bound already).
    pub fn bind(&self, outlet: Outlet) -> bool {
        self.outlet.set(outlet)
    }

    /// A model call of `provider`'s `model` returned `result`; `turn`: the
    /// agent turn's assistant message id (`None`: a direct call, logged
    /// only).
    pub fn observe(
        &self,
        provider: &str,
        model: &str,
        turn: Option<AssistantMessageId>,
        result: &Result<LlmStreamResult, AgentError>,
    ) {
        let Ok(result) = result else {
            return;
        };
        let Some(reply) = facts(provider, model, result) else {
            return;
        };
        tracing::warn!(
            provider = reply.provider,
            model = reply.model,
            stop = ?reply.stop,
            blocks = reply.blocks,
            blank_text = reply.blank_text,
            empty_reasoning = reply.empty_reasoning,
            server_tool = reply.server_tool,
            output_tokens = reply.output_tokens,
            reasoning_tokens = ?reply.reasoning_tokens,
            provider_reason = ?reply.provider_reason,
            assistant_message_id = ?turn,
            "the model's reply reads as empty (no visible text, image or tool call)"
        );
        if let Some(assistant_message_id) = turn
            && let Some(outlet) = self.outlet.get("the empty replies' outlet")
        {
            outlet(&EmptyReplyNote {
                assistant_message_id,
                reply,
            });
        }
    }
}

/// `inner` with its result observed by `replies` ([`observe_attempt`]).
pub struct Observed {
    inner: Arc<dyn AgentLlmRequestAttempt>,
    provider: &'static str,
    model: String,
    replies: Arc<EmptyReplies>,
}

/// `attempt`, a request of `provider`'s `model`, whose result `replies`
/// sees; the result and the assistant message id pass unchanged.
#[must_use]
pub fn observe_attempt(
    attempt: Arc<dyn AgentLlmRequestAttempt>,
    provider: meerkat_core::Provider,
    model: &str,
    replies: Arc<EmptyReplies>,
) -> Arc<dyn AgentLlmRequestAttempt> {
    Arc::new(Observed {
        inner: attempt,
        provider: provider.as_str(),
        model: model.to_string(),
        replies,
    })
}

#[async_trait]
impl AgentLlmRequestAttempt for Observed {
    fn request_pressure(
        &self,
    ) -> Result<Option<meerkat_core::ProviderRequestPressure>, AgentError> {
        self.inner.request_pressure()
    }

    async fn stream_response(
        &self,
        assistant_message_id: AssistantMessageId,
    ) -> Result<LlmStreamResult, AgentError> {
        let result = self.inner.stream_response(assistant_message_id).await;
        self.replies.observe(
            self.provider,
            &self.model,
            Some(assistant_message_id),
            &result,
        );
        result
    }

    async fn stream_response_counted(
        &self,
        assistant_message_id: AssistantMessageId,
        counter: &meerkat_core::ModelRequestCounter,
    ) -> Result<LlmStreamResult, AgentError> {
        let result = self
            .inner
            .stream_response_counted(assistant_message_id, counter)
            .await;
        self.replies.observe(
            self.provider,
            &self.model,
            Some(assistant_message_id),
            &result,
        );
        result
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use meerkat_core::Usage;
    use parking_lot::Mutex;

    fn text(text: &str) -> AssistantBlock {
        AssistantBlock::Text {
            text: text.into(),
            meta: None,
        }
    }

    fn reasoning(text: &str) -> AssistantBlock {
        AssistantBlock::Reasoning {
            text: text.into(),
            meta: None,
        }
    }

    fn tool_call() -> AssistantBlock {
        AssistantBlock::ToolUse {
            id: "t1".into(),
            name: "read_file".into(),
            args: serde_json::value::RawValue::from_string("{}".into()).unwrap(),
            meta: None,
        }
    }

    fn result(blocks: Vec<AssistantBlock>, stop: StopReason, usage: Usage) -> LlmStreamResult {
        LlmStreamResult::new(blocks, stop, usage)
    }

    fn usage(output: u64, reasoning: Option<u64>) -> Usage {
        Usage {
            output_tokens: output,
            reasoning_tokens: reasoning,
            ..Usage::default()
        }
    }

    /// The engine's rule, case by case: nothing, blank text, a reasoning
    /// block with no text and only accounted reasoning are empty; text, a
    /// tool call, a reasoning block with text, a refusal, a content filter
    /// and a paused server-tool turn are not.
    #[test]
    fn the_emptiness_rule_is_the_engine_s() {
        assert!(reads_as_empty(&[], StopReason::EndTurn));
        assert!(reads_as_empty(&[text(" \n")], StopReason::EndTurn));
        assert!(reads_as_empty(&[reasoning("")], StopReason::EndTurn));
        assert!(reads_as_empty(&[], StopReason::MaxTokens));
        assert!(!reads_as_empty(&[text("hi")], StopReason::EndTurn));
        assert!(!reads_as_empty(&[tool_call()], StopReason::ToolUse));
        assert!(!reads_as_empty(
            &[reasoning("thinking")],
            StopReason::EndTurn
        ));
        assert!(!reads_as_empty(&[], StopReason::Refusal));
        assert!(!reads_as_empty(&[], StopReason::ContentFilter));
        assert!(!reads_as_empty(&[], StopReason::ContextWindowExceeded));
        let server = AssistantBlock::ServerToolContent {
            id: None,
            kind: meerkat_core::ServerToolKind::WebSearch,
            content: serde_json::json!({}),
            meta: None,
        };
        assert!(!reads_as_empty(
            std::slice::from_ref(&server),
            StopReason::PauseTurn
        ));
        assert!(reads_as_empty(&[server], StopReason::EndTurn));
    }

    /// The facts are counts and names: thinking that only the usage
    /// accounts, no block at all, blank text; a refusal and a tool call
    /// give none.
    #[test]
    fn the_facts_of_an_empty_reply_are_counts() {
        let thinking = facts(
            "openai",
            "a-model",
            &result(
                vec![reasoning("")],
                StopReason::EndTurn,
                usage(1_250, Some(1_203)),
            ),
        )
        .unwrap();
        assert_eq!(
            thinking,
            EmptyReply {
                provider: "openai".into(),
                model: "a-model".into(),
                stop: StopReason::EndTurn,
                blocks: 1,
                blank_text: 0,
                empty_reasoning: 1,
                server_tool: 0,
                output_tokens: 1_250,
                reasoning_tokens: Some(1_203),
                provider_reason: None,
            }
        );
        let nothing = facts(
            "openai",
            "a-model",
            &result(Vec::new(), StopReason::EndTurn, usage(0, None)),
        )
        .unwrap();
        assert_eq!((nothing.blocks, nothing.output_tokens), (0, 0));
        let blank = facts(
            "gemini",
            "a-model",
            &result(
                vec![text(""), text("  ")],
                StopReason::StopSequence,
                usage(2, None),
            )
            .with_stop_detail(Some(Box::new(ProviderStopDetail::openai(
                "length",
                Some("the model's words".into()),
            )))),
        )
        .unwrap();
        assert_eq!(
            (
                blank.blank_text,
                blank.stop,
                blank.provider_reason.as_deref()
            ),
            (2, StopReason::StopSequence, Some("length"))
        );
        // The refusal's own text is never kept.
        assert!(!format!("{blank:?}").contains("words"));
        assert!(
            facts(
                "anthropic",
                "a-model",
                &result(Vec::new(), StopReason::Refusal, usage(0, None))
            )
            .is_none()
        );
        assert!(
            facts(
                "anthropic",
                "a-model",
                &result(vec![tool_call()], StopReason::ToolUse, usage(9, None))
            )
            .is_none()
        );
    }

    /// An attempt that returns `blocks` and notes the id it was given.
    struct Scripted {
        blocks: Vec<AssistantBlock>,
        given: Mutex<Option<AssistantMessageId>>,
    }

    #[async_trait]
    impl AgentLlmRequestAttempt for Scripted {
        fn request_pressure(
            &self,
        ) -> Result<Option<meerkat_core::ProviderRequestPressure>, AgentError> {
            Ok(None)
        }

        async fn stream_response(
            &self,
            assistant_message_id: AssistantMessageId,
        ) -> Result<LlmStreamResult, AgentError> {
            *self.given.lock() = Some(assistant_message_id);
            Ok(result(
                self.blocks.clone(),
                StopReason::EndTurn,
                usage(3, Some(3)),
            ))
        }
    }

    fn id(n: u8) -> AssistantMessageId {
        serde_json::from_value(serde_json::json!(format!(
            "0190f000-0000-7000-8000-0000000000{n:02x}"
        )))
        .unwrap()
    }

    /// The wrapper hands the attempt the id it got and returns its result
    /// as it came; an empty one is pushed under that id, a visible one is
    /// not.
    #[tokio::test]
    async fn the_wrapper_passes_the_result_and_the_id_through() {
        let pushed = Arc::new(Mutex::new(Vec::new()));
        let replies = EmptyReplies::new();
        let sink = Arc::clone(&pushed);
        assert!(replies.bind(Box::new(move |note: &EmptyReplyNote| {
            sink.lock().push(note.clone());
        })));
        for (n, blocks, empty) in [(1, vec![reasoning("")], true), (2, vec![text("hi")], false)] {
            let inner = Arc::new(Scripted {
                blocks: blocks.clone(),
                given: Mutex::new(None),
            });
            let attempt = observe_attempt(
                Arc::clone(&inner) as Arc<dyn AgentLlmRequestAttempt>,
                meerkat_core::Provider::OpenAI,
                "a-model",
                Arc::clone(&replies),
            );
            let turn = id(n);
            let got = attempt.stream_response(turn).await.unwrap();
            assert_eq!(*inner.given.lock(), Some(turn));
            assert_eq!(got.blocks(), blocks.as_slice());
            assert_eq!(got.stop_reason(), StopReason::EndTurn);
            assert_eq!(got.usage().reasoning_tokens, Some(3));
            let last = pushed.lock().last().cloned();
            if empty {
                let note = last.unwrap();
                assert_eq!(note.assistant_message_id, turn);
                assert_eq!(note.reply.empty_reasoning, 1);
                assert_eq!(note.reply.provider, "openai");
            } else {
                assert_ne!(last.map(|note| note.assistant_message_id), Some(turn));
            }
        }
        assert_eq!(pushed.lock().len(), 1);
        assert!(attempt_pressure_passes(&replies));
    }

    /// `request_pressure` is the inner attempt's.
    fn attempt_pressure_passes(replies: &Arc<EmptyReplies>) -> bool {
        let attempt = observe_attempt(
            Arc::new(Scripted {
                blocks: Vec::new(),
                given: Mutex::new(None),
            }),
            meerkat_core::Provider::OpenAI,
            "a-model",
            Arc::clone(replies),
        );
        matches!(attempt.request_pressure(), Ok(None))
    }

    /// A direct call (no turn id) is only logged: nothing is pushed.
    #[test]
    fn a_direct_call_s_empty_reply_is_not_pushed() {
        let pushed = Arc::new(Mutex::new(0));
        let replies = EmptyReplies::new();
        let sink = Arc::clone(&pushed);
        replies.bind(Box::new(move |_: &EmptyReplyNote| *sink.lock() += 1));
        replies.observe(
            "openai",
            "a-model",
            None,
            &Ok(result(Vec::new(), StopReason::EndTurn, usage(0, None))),
        );
        assert_eq!(*pushed.lock(), 0);
    }
}
