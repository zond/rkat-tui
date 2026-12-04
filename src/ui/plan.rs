//! Plan mode's "Plan ready" question: when a turn ends in plan mode with
//! an answer, a small block directly above the input asks whether to
//! proceed with the plan. It is not a dialog: the transcript above it stays
//! in view and scrolls as always (PgUp/PgDn, Shift+↑/↓, the wheel), and a
//! dialog that opens (an approval) takes the keys over it and leaves it as
//! it was once closed.
//!
//! Its keys act while the input is empty: ↑/↓ then Enter, or 1-3, pick a
//! row; Esc keeps planning. Typing (or pasting) answers in words instead:
//! the question goes as "keep planning" and the text stays in the input.
//! It arms as the dialogs that open by themselves do ([`super::Arming`]):
//! until the user has been quiet a moment its picking keys are dropped,
//! and what types still types. It goes when a turn starts, when another
//! mode than plan mode is in force, and on a switch of conversation or
//! agent and a reattach (a reset transcript).
//!
//! With the side pane showing, the plan also opens in the pane's Plan tab
//! (rendered as the transcript renders Markdown), without the focus; it
//! stays after the answer, so the plan can be read while it is carried
//! out, until a newer plan replaces it or a switch closes it.

use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use super::markdown::{truncate_to_width, wrap_text};
use super::modal::ENTER_NEEDS_A_ROW;
use super::sidebar::PaneTab;
use super::theme::Theme;
use super::{App, Arming, Effect, KEYS_IGNORED, PROCEED_PROMPT};
use crate::approval::mode::PermissionMode;

/// What the user chose in the "Plan ready" question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanChoice {
    /// Switch to accept-edits mode and tell the agent to proceed.
    Proceed,
    /// Stay in plan mode (the question goes).
    KeepPlanning,
    /// Switch to manual mode and tell the agent to proceed.
    ProceedManual,
}

/// The rows of the "Plan ready" question, in order.
pub const PLAN_CHOICES: [(PlanChoice, &str); 3] = [
    (
        PlanChoice::Proceed,
        "Proceed (switch to accept edits and send \"Proceed with the plan\")",
    ),
    (PlanChoice::KeepPlanning, "Keep planning (Esc)"),
    (PlanChoice::ProceedManual, "Proceed in manual mode"),
];

/// The question's first line.
pub const PLAN_QUESTION_TITLE: &str = "Plan ready: proceed with the agent's plan?";

/// The question's last line: its keys.
pub const PLAN_QUESTION_KEYS: &str =
    "↑/↓ then Enter · 1-3 pick · Esc keep planning · or type to answer in words";

/// The "Plan ready" question: the highlighted row, and whether it takes
/// its picking keys yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanQuestion {
    /// Index into [`PLAN_CHOICES`].
    pub cursor: usize,
    /// The cursor was moved with ↑/↓: Enter answers the row it is on
    /// (until then Enter answers nothing, as in the approval dialog).
    pub moved: bool,
    /// Enter was pressed before the cursor was moved.
    pub enter_unmoved: bool,
    /// Not armed yet (`None`: armed).
    arming: Option<Arming>,
}

impl PlanQuestion {
    /// The question as it opens by itself at `now`.
    fn opened(now: Instant) -> Self {
        Self {
            cursor: 0,
            moved: false,
            enter_unmoved: false,
            arming: Some(Arming::opened(now)),
        }
    }

    /// Whether it takes its picking keys at `now`.
    fn armed(&mut self, now: Instant) -> bool {
        match self.arming {
            Some(arming) if !arming.armed(now) => false,
            _ => {
                self.arming = None;
                true
            }
        }
    }

    /// A picking key came too soon: dropped, and the wait starts again.
    fn dropped(&mut self, now: Instant) {
        self.arming = Some(Arming {
            quiet_since: now,
            dropped: true,
        });
    }

    /// Its rows in `width` columns: the title, the choices, what Enter
    /// needs (after an Enter before a move), the keys; "keys are ignored"
    /// while it drops them.
    #[must_use]
    pub fn lines(&self, width: usize, now: Instant, t: &Theme) -> Vec<Line<'static>> {
        let dim = Style::default().add_modifier(Modifier::DIM);
        let highlight = t.accent.add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(
            truncate_to_width(PLAN_QUESTION_TITLE, width),
            highlight,
        )];
        for (i, (_, choice)) in PLAN_CHOICES.iter().enumerate() {
            let (mark, style) = if i == self.cursor {
                ("❯ ", highlight)
            } else {
                ("  ", Style::default())
            };
            lines.push(Line::styled(
                truncate_to_width(&format!("{mark}{}. {choice}", i + 1), width),
                style,
            ));
        }
        if self.enter_unmoved {
            lines.extend(
                wrap_text(ENTER_NEEDS_A_ROW, width)
                    .into_iter()
                    .map(|l| Line::styled(l, t.warn)),
            );
        }
        let keys = if self.arming.is_some_and(|arming| arming.says_ignored(now)) {
            KEYS_IGNORED
        } else {
            PLAN_QUESTION_KEYS
        };
        lines.push(Line::styled(truncate_to_width(keys, width), dim));
        lines
    }
}

/// The pane's Plan tab: the plan under review and the tab's first line
/// (the renderer bounds it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PlanTab {
    /// The agent's final answer of the turn, as Markdown.
    pub(super) text: String,
    pub(super) top: usize,
}

impl App {
    /// The "Plan ready" question, while it shows.
    #[must_use]
    pub fn plan_question(&self) -> Option<&PlanQuestion> {
        self.plan_question.as_ref()
    }

    /// Tests: the user has been quiet past [`super::ARM_AFTER`] since the
    /// question opened: it takes its picking keys.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn arm_plan_question(&mut self) {
        if let Some(question) = &mut self.plan_question {
            question.arming = None;
        }
    }

    /// The pane's Plan tab's text, while there is one.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn plan_tab_text(&self) -> Option<&str> {
        self.sidebar.plan.as_ref().map(|plan| plan.text.as_str())
    }

    /// After a turn: in plan mode an answer (`plan`, the turn's final
    /// text) asks whether to proceed (unless the next turn already
    /// started), whatever dialog is open: it shows once that closes. It
    /// opens by itself, at `now`: armed only once the user has been quiet
    /// ([`Arming`]). With the side pane showing the plan opens in its Plan
    /// tab too, replacing an older plan, without the focus.
    pub(super) fn offer_plan(&mut self, plan: Option<&str>, now: Instant) {
        let Some(plan) = plan.filter(|text| !text.trim().is_empty()) else {
            return;
        };
        if self.turn.is_running() || self.status.mode != Some(PermissionMode::Plan) {
            return;
        }
        self.plan_question = Some(PlanQuestion::opened(now));
        if self.sidebar_shown() {
            self.sidebar.plan = Some(PlanTab {
                text: plan.to_string(),
                top: 0,
            });
            self.sidebar.tab = PaneTab::Plan;
        }
    }

    /// The answer to the "Plan ready" question: proceed in accept-edits or
    /// manual mode with a fixed prompt, or keep planning.
    pub(super) fn plan_chosen(&mut self, choice: PlanChoice, now: Instant, fx: &mut Vec<Effect>) {
        self.plan_question = None;
        let mode = match choice {
            PlanChoice::KeepPlanning => return,
            PlanChoice::Proceed => PermissionMode::AcceptEdits,
            PlanChoice::ProceedManual => PermissionMode::Manual,
        };
        fx.push(Effect::SetMode(mode));
        let prompt = PROCEED_PROMPT.to_string();
        if self.turn.is_running() {
            self.enqueue(prompt, fx);
        } else if self.shell_busy() {
            self.hold(prompt);
        } else {
            self.start_turn(prompt, now, fx);
        }
    }

    /// A key with no dialog open, while the question shows: its own keys
    /// (with the input empty: ↑/↓, Enter, 1-3; Esc whatever the input
    /// holds) act on it. Returns whether the key was the question's; any
    /// other goes on as usual (scrolling, typing: what types answers in
    /// words, [`Self::plan_typed`]).
    pub(super) fn plan_key(&mut self, key: &KeyEvent, now: Instant, fx: &mut Vec<Effect>) -> bool {
        // What takes the keys before the input does takes them first: a
        // helper's view in place (which hides the question), the focused
        // side pane, the history search, a stop question.
        if self.helper_view().is_some()
            || self.sidebar_focused()
            || self.search().is_some()
            || self.stop_confirmation().is_some()
        {
            return false;
        }
        let empty = self.input.is_empty();
        let Some(question) = &mut self.plan_question else {
            return false;
        };
        let plain = key.modifiers == KeyModifiers::NONE;
        let held = key.kind == KeyEventKind::Repeat;
        match key.code {
            KeyCode::Esc if plain && !held => {
                self.plan_question = None;
                true
            }
            KeyCode::Up | KeyCode::Down if plain && empty => {
                if question.armed(now) {
                    question.enter_unmoved = false;
                    question.moved = true;
                    question.cursor = if key.code == KeyCode::Up {
                        question.cursor.saturating_sub(1)
                    } else {
                        (question.cursor + 1).min(PLAN_CHOICES.len() - 1)
                    };
                } else {
                    question.dropped(now);
                }
                true
            }
            KeyCode::Enter if plain && empty => {
                if held || !question.armed(now) {
                    if !held {
                        question.dropped(now);
                    }
                    return true;
                }
                if !question.moved {
                    question.enter_unmoved = true;
                    return true;
                }
                if let Some((choice, _)) = PLAN_CHOICES.get(question.cursor) {
                    self.plan_chosen(*choice, now, fx);
                }
                true
            }
            KeyCode::Char(c @ '1'..='3') if plain && empty && !held && question.armed(now) => {
                if let Some((choice, _)) = PLAN_CHOICES.get(usize::from(c as u8 - b'1')) {
                    self.plan_chosen(*choice, now, fx);
                }
                true
            }
            _ => false,
        }
    }

    /// The input's text changed while the question showed (a key typed,
    /// a paste): the user answers in words, so the question goes as "keep
    /// planning".
    pub(super) fn plan_typed(&mut self) {
        self.plan_question = None;
    }

    /// What ends the question without an answer: a turn started, another
    /// mode is in force, the conversation or the agent changed, the
    /// transcript was reset (a reattach).
    pub(super) fn drop_plan_question(&mut self) {
        self.plan_question = None;
    }

    /// The conversation or the agent changed: the Plan tab, the last
    /// conversation's, closes.
    pub(super) fn close_plan_tab(&mut self) {
        self.sidebar.plan = None;
        if self.sidebar.tab == PaneTab::Plan {
            self.sidebar.tab = PaneTab::Status;
        }
    }
}
