//! Helpers (sub-agents) in the UI: the helper panel and its selection,
//! a helper's full view and `/helpers` (their usage is counted in the
//! daemon).

use super::sidebar::PaneTab;
use super::transcript::HelperFold;
use super::{
    App, Block, BlockId, Effect, HelperTarget, HelperView, HelpersCommand, ListPicker, Modal,
    NoticeLevel, PickAct, PickKey, PickRow, PickerKind, ScrollState,
};

/// What the user writes to helpers from their views (the full view in
/// place and the side pane's Helper tab alike): one draft per helper, so a
/// Ctrl+Up/Down to another helper never sends one helper's words to
/// another, and the sends the daemon has not answered yet. The main
/// input's draft is never touched.
#[derive(Debug, Default)]
pub(super) struct HelperInputs {
    /// Each helper's draft, by its header.
    drafts: std::collections::HashMap<BlockId, super::InputEditor>,
    /// Each send not answered yet, by its number: its block in the view.
    sends: std::collections::HashMap<u64, BlockId>,
    /// The next send's number.
    next: u64,
}

/// Whether a helper's view takes the user's messages, and if not, the dim
/// line it shows in place of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperInputState {
    /// It does: the input is drawn.
    Open,
    /// It does not: this line instead.
    Closed(String),
}

/// An open helper full view: the helper's header and the view's own
/// scroll position (it follows new output while at the bottom).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OpenHelperView {
    pub(super) header: BlockId,
    pub(super) scroll: ScrollState,
}

impl App {
    /// Set how helper headers start: folded (default) or expanded.
    #[must_use]
    pub fn with_helper_view(mut self, view: HelperView) -> Self {
        self.transcript.set_helper_view(view);
        self
    }

    /// The helpers the panel under the input lists (see
    /// [`Transcript::panel_helpers`](crate::ui::Transcript::panel_helpers)).
    pub fn helper_panel(&self) -> Vec<BlockId> {
        self.transcript.panel_helpers(self.panel_selected)
    }

    /// The helper selected in the panel, if the panel still lists it.
    pub fn panel_selection(&self) -> Option<BlockId> {
        self.panel_selected
            .filter(|id| self.helper_panel().contains(id))
    }

    /// After an update: the panel's rows now. A selected row whose helper
    /// left the panel (its header went) hands the selection to its
    /// neighbour (the next row, else the one before), never to the top.
    pub(super) fn settle_panel(&mut self) {
        let panel = self.helper_panel();
        if let Some(selected) = self.panel_selected
            && !panel.contains(&selected)
        {
            let at = self.panel_rows.iter().position(|id| *id == selected);
            self.panel_selected = at.and_then(|i| {
                let (before, after) = self.panel_rows.split_at(i);
                after
                    .iter()
                    .skip(1)
                    .chain(before.iter().rev())
                    .find(|id| panel.contains(id))
                    .copied()
            });
        }
        self.panel_rows = panel;
    }

    /// The helper whose full view is open, if its header is still one.
    pub fn helper_view(&self) -> Option<BlockId> {
        self.helper_view
            .as_ref()
            .map(|view| view.header)
            .filter(|id| matches!(self.transcript.block(*id), Some(Block::Helper(_))))
    }

    /// The scroll state of the open helper view (the renderer reconciles
    /// it with the view's line count).
    pub fn helper_view_scroll(&mut self) -> Option<&mut ScrollState> {
        self.helper_view.as_mut().map(|view| &mut view.scroll)
    }

    /// Ctrl+Up (`forward == false`) / Ctrl+Down: move the panel selection,
    /// starting at the first (newest) helper and wrapping around.
    pub(super) fn move_panel_selection(&mut self, forward: bool) {
        let panel = self.helper_panel();
        let (Some(first), Some(last)) = (panel.first().copied(), panel.last().copied()) else {
            self.panel_selected = None;
            return;
        };
        let next = match self
            .panel_selection()
            .and_then(|s| panel.iter().position(|p| *p == s))
        {
            None => first,
            Some(i) if forward => panel.get(i + 1).copied().unwrap_or(first),
            Some(i) => i
                .checked_sub(1)
                .and_then(|j| panel.get(j).copied())
                .unwrap_or(last),
        };
        self.panel_selected = Some(next);
    }

    /// Whether the helper `header`'s view takes the user's messages: a
    /// live helper of the agent's own does (running, or kept and idle); one
    /// that ended does not, nor a helper's own helper (its parent helper
    /// talks to it).
    #[must_use]
    pub fn helper_input_state(&self, header: BlockId) -> HelperInputState {
        let Some(Block::Helper(fold)) = self.transcript.block(header) else {
            return HelperInputState::Closed(String::new());
        };
        if fold.depth > 1 {
            let path = self.transcript.helper_path(header);
            let parent = path
                .iter()
                .rev()
                .nth(1)
                .map_or("its parent", String::as_str);
            return HelperInputState::Closed(format!(
                "{} is a helper of {parent}: write to {parent} instead",
                fold.label
            ));
        }
        if self.transcript.helper_live(fold) {
            HelperInputState::Open
        } else {
            HelperInputState::Closed(format!(
                "{} has ended: it takes no more messages",
                fold.label
            ))
        }
    }

    /// The draft the user writes to the helper `header` (`None`: none
    /// begun).
    #[must_use]
    pub fn helper_draft(&self, header: BlockId) -> Option<&super::InputEditor> {
        self.helper_inputs.drafts.get(&header)
    }

    /// The draft for the helper `header`, begun when missing.
    pub(super) fn helper_draft_mut(&mut self, header: BlockId) -> &mut super::InputEditor {
        self.helper_inputs.drafts.entry(header).or_default()
    }

    /// The renderer's width for the helper `header`'s draft (its rows
    /// wrap at it), when one is begun.
    pub(super) fn set_helper_wrap(&mut self, header: BlockId, width: usize) {
        if let Some(draft) = self.helper_inputs.drafts.get_mut(&header) {
            draft.set_wrap_width(width);
        }
    }

    /// Whether the helper `header`'s draft holds no text.
    fn helper_draft_empty(&self, header: BlockId) -> bool {
        self.helper_draft(header)
            .is_none_or(super::InputEditor::is_empty)
    }

    /// Send the draft written to the helper `header`: it shows in the
    /// helper's view at once as the user's, pending until the daemon
    /// answers ([`Self::helper_sent`]), and the view follows it. The
    /// comments on selected text that wait go with it, ahead of the
    /// draft, or alone from an empty one ([`super::comments`]). Nothing
    /// for an empty draft with no comments.
    pub(super) fn send_to_helper(&mut self, header: BlockId, fx: &mut Vec<Effect>) {
        let text = self.helper_draft_mut(header).take();
        if text.trim().is_empty() && self.comments().is_empty() {
            return;
        }
        let path = self.transcript.helper_path(header);
        if path.is_empty() {
            return;
        }
        let text = self.with_comments(text);
        let block = self.transcript.helper_message_sent(header, &text);
        let inputs = &mut self.helper_inputs;
        let id = inputs.next;
        inputs.next += 1;
        inputs.sends.insert(id, block);
        if self.helper_view() == Some(header) {
            self.active_scroll().bottom();
        } else if self.sidebar_helper() == Some(header) {
            self.sidebar.helper_scroll.bottom();
        }
        fx.push(Effect::HelperSend { id, path, text });
    }

    /// [`super::Msg::HelperSent`]: the daemon delivered the send `id`, or
    /// refused it (a notice in the helper's view says why).
    pub(super) fn helper_sent(&mut self, id: u64, result: Result<(), String>) {
        if let Some(block) = self.helper_inputs.sends.remove(&id) {
            self.transcript.helper_message_settled(block, &result);
        }
    }

    /// A key for the input of the helper `header`'s view (in place, or in
    /// the focused pane's Helper tab), `action` as the key map read it:
    /// Enter sends the draft (an empty one: nothing), the editing keys,
    /// Ctrl-J and Shift+Enter edit it, Ctrl-D deletes forward, ↑/↓ move
    /// in a draft of several lines. Returns whether the key was the
    /// input's; Esc and the keys of the view are the caller's.
    pub(super) fn helper_input_key(
        &mut self,
        header: BlockId,
        action: super::Action,
        fx: &mut Vec<Effect>,
    ) -> bool {
        use super::{Action, EditAction};
        if self.helper_input_state(header) != HelperInputState::Open {
            return false;
        }
        let empty = self.helper_draft_empty(header);
        let several = self
            .helper_draft(header)
            .is_some_and(|draft| draft.lines().len() > 1);
        match action {
            Action::Submit => self.send_to_helper(header, fx),
            Action::Newline => self.helper_draft_mut(header).newline(),
            Action::CtrlD if !empty => self.helper_draft_mut(header).delete(),
            // `?` on an empty draft is the keys' help, as on the main input.
            Action::Edit(EditAction::Insert('?')) if empty => return false,
            Action::Edit(EditAction::Up | EditAction::Down) if !several => return false,
            Action::Edit(edit) => super::keys::apply_edit(self.helper_draft_mut(header), edit),
            _ => return false,
        }
        true
    }

    /// A key while a helper's full view is in place of the transcript.
    /// Its input takes what types ([`Self::helper_input_key`]): Enter
    /// sends, Esc clears a draft, and on an empty one goes back (so does
    /// Enter on a view with no input, an ended helper's); a pending
    /// `/btw` stays pending. Ctrl-C asks whether to stop a running helper,
    /// the scroll keys (and ↑/↓ outside a draft of several lines) move the
    /// view, Ctrl+Up/Down show the next helper, `?` on an empty draft opens
    /// the keys' help; the keys that show or arrange things (Ctrl-O,
    /// Ctrl-T, Shift+Tab, Alt+P, Alt+S, Alt+O, Ctrl-L, Ctrl-Z) work as
    /// everywhere. The main input's draft is never touched: it waits,
    /// cursor and all, for the way back.
    pub(super) fn helper_view_key(
        &mut self,
        key: &ratatui::crossterm::event::KeyEvent,
        now: std::time::Instant,
        fx: &mut Vec<Effect>,
    ) {
        use super::{Action, EditAction, HelpDialog, HelpView, keymap};
        let page = self.viewport_height.saturating_sub(2).max(1);
        let Some(header) = self.helper_view() else {
            return;
        };
        let empty = self.helper_draft_empty(header);
        let action = keymap::map_key(key, empty);
        if self.helper_input_key(header, action, fx) {
            return;
        }
        let open = self.helper_input_state(header) == HelperInputState::Open;
        match action {
            Action::Escape if !empty => self.helper_draft_mut(header).clear(),
            // An open input's Enter on an empty draft sends nothing and
            // stays (a second Enter after a send does not leave the view).
            Action::Submit if open => {}
            Action::Submit | Action::Escape => {
                self.helper_view = None;
                self.clear_selection();
            }
            Action::CtrlC => self.ask_stop(StopAt::InPlace),
            Action::HelperPrev => {
                self.move_panel_selection(false);
                self.follow_selection();
            }
            Action::HelperNext => {
                self.move_panel_selection(true);
                self.follow_selection();
            }
            Action::Edit(EditAction::Up) => self.active_scroll().up(1),
            Action::Edit(EditAction::Down) => self.active_scroll().down(1),
            Action::ScrollUp(n) => self.active_scroll().up(n),
            Action::ScrollDown(n) => self.active_scroll().down(n),
            Action::PageUp => self.active_scroll().up(page),
            Action::PageDown => self.active_scroll().down(page),
            Action::ScrollTop => self.active_scroll().top(),
            Action::ScrollBottom => self.active_scroll().bottom(),
            Action::Edit(EditAction::Insert('?')) => {
                self.show_modal(super::Modal::Help(HelpDialog::new(HelpView::Keys)));
            }
            Action::ToggleDetail => self.toggle_detail(self.helper_view()),
            Action::ToggleChecklist => self.toggle_checklist(fx),
            Action::CycleMode => {
                let next = self.status.mode.unwrap_or_default().next();
                fx.push(Effect::SetMode(next));
            }
            Action::Redraw => self.local.push(super::LocalEffect::Redraw),
            Action::Suspend => self.local.push(super::LocalEffect::Suspend),
            Action::ModelPicker => {
                let pick = super::Command::Model(super::ModelCommand::Pick);
                self.run_command(pick, now, fx);
            }
            Action::ToggleSidebar => self.toggle_sidebar(fx),
            Action::SidebarFocus => self.focus_sidebar(),
            Action::Comment => self.comment_key(),
            Action::Newline
            | Action::CtrlD
            | Action::Stash
            | Action::ExternalEditor
            | Action::HistorySearch
            | Action::ChordPrefix
            | Action::Edit(_)
            | Action::None => {}
        }
    }

    /// The scroll state the scroll keys move: the open helper view's, else
    /// the transcript's.
    pub(super) fn active_scroll(&mut self) -> &mut ScrollState {
        if self.helper_view().is_some()
            && let Some(view) = self.helper_view.as_mut()
        {
            return &mut view.scroll;
        }
        &mut self.scroll
    }

    /// How many lines arrived below the view the scroll keys move (the
    /// open helper view's, else the transcript's) since it stopped
    /// following (0 while it follows).
    #[must_use]
    pub fn unread_below(&self) -> usize {
        match (self.helper_view(), self.helper_view.as_ref()) {
            (Some(_), Some(view)) => view.scroll.unread(),
            _ => self.scroll.unread(),
        }
    }

    /// Expand or fold the helper header `id`; the line at the bottom of
    /// the screen stays there ([`Self::keep_bottom`]).
    pub(super) fn toggle_helper(&mut self, id: BlockId) -> bool {
        self.keep_bottom(Some(id));
        if self.transcript.toggle_helper(id).is_some() {
            true
        } else {
            self.fold_anchor = None;
            false
        }
    }

    /// `/helpers`: list, expand or fold.
    pub(super) fn helpers_command(&mut self, cmd: HelpersCommand) {
        let (target, expand) = match cmd {
            HelpersCommand::Pick => {
                self.helpers_all = false;
                let picker = self.helper_picker();
                self.show_modal(Modal::List(picker));
                return;
            }
            HelpersCommand::List { all } => {
                let text = self.helpers_listing(all);
                self.transcript.push_notice(NoticeLevel::Info, text);
                return;
            }
            HelpersCommand::Expand(target) => (target, true),
            HelpersCommand::Fold(target) => (target, false),
        };
        let ids: Vec<BlockId> = match &target {
            HelperTarget::All => self.transcript.helper_headers().map(|(id, _)| id).collect(),
            HelperTarget::Label(label) => {
                self.transcript.helper_header(label).into_iter().collect()
            }
        };
        if ids.is_empty() {
            let text = match target {
                HelperTarget::All => "no helpers yet".to_string(),
                HelperTarget::Label(label) => format!("no helper `{label}` (try /helpers)"),
            };
            self.transcript.push_notice(NoticeLevel::Warn, text);
            return;
        }
        self.keep_bottom(ids.last().copied());
        for id in ids {
            self.transcript.set_helper_expanded(id, expand);
        }
    }

    /// The helper headers of this conversation, the live ones first (in
    /// transcript order), then the ended ones; and how many are ended.
    fn helpers_live_first(&self) -> (Vec<(BlockId, &HelperFold, bool)>, usize) {
        let (mut live, ended): (Vec<_>, Vec<_>) = self
            .transcript
            .helper_headers()
            .map(|(id, fold)| (id, fold, self.transcript.helper_live(fold)))
            .partition(|(_, _, live)| *live);
        let count = ended.len();
        live.extend(ended);
        (live, count)
    }

    /// The `/helpers list` listing: one line per live helper, then the
    /// count of the ended ones (`all`: a line for each of them too).
    pub(super) fn helpers_listing(&self, all: bool) -> String {
        use std::fmt::Write as _;
        let (helpers, ended) = self.helpers_live_first();
        if helpers.is_empty() {
            return "helpers: none yet".to_string();
        }
        let mut text = String::from("helpers:");
        let shown = helpers.iter().filter(|(_, _, live)| all || *live);
        let mut any = false;
        for (_, fold, _) in shown {
            any = true;
            let _ = write!(text, "\n{}", helper_line(fold));
        }
        if !any {
            text.push_str(" no live helpers");
        }
        if ended > 0 && !all {
            let _ = write!(
                text,
                "\n{} (/helpers list all lists them)",
                crate::text::count(ended, "ended helper")
            );
        }
        text.push_str(
            "\n(/helpers picks one; /helpers expand|fold <label>|all; Ctrl+Up/Down then Enter opens one in full)",
        );
        text
    }

    /// The `/helpers` picker: the live helpers of this conversation
    /// (running, or seated and idle) in transcript order, nested ones
    /// indented under their parent, each as the transcript's header shows
    /// it (label, model, kind, state, calls, tokens); `a` shows the ended
    /// ones too, dim, after them. Enter opens a helper's full view, `f`
    /// folds or expands its block, `s` stops a running one after a
    /// confirmation.
    pub(super) fn helper_picker(&self) -> ListPicker {
        use ratatui::crossterm::event::KeyCode;
        let all = self.helpers_all;
        let (helpers, ended) = self.helpers_live_first();
        let rows = helpers
            .into_iter()
            .filter(|(_, _, live)| all || *live)
            .map(|(id, fold, live)| {
                let stop = if fold.state.is_running() {
                    PickKey::confirmed(
                        KeyCode::Char('s'),
                        PickAct::StopHelper(id),
                        stop_question(&fold.label),
                    )
                } else {
                    PickKey::refused(
                        KeyCode::Char('s'),
                        format!("helper {} is not running: nothing to stop", fold.label),
                    )
                };
                let row = PickRow::new(
                    helper_line(fold),
                    vec![
                        PickKey::now(KeyCode::Enter, PickAct::ViewHelper(id)),
                        PickKey::now(KeyCode::Char('f'), PickAct::FoldHelper(id)),
                        stop,
                    ],
                )
                .keyed(format!("{id:?}"));
                if live { row } else { row.dimmed() }
            })
            .collect();
        let toggle = match (all, ended) {
            (_, 0) => String::new(),
            (false, n) => format!(" · a: show {n} ended"),
            (true, _) => " · a: hide the ended".to_string(),
        };
        let empty = if ended == 0 {
            "no helpers in this conversation yet (the agent starts them with assign)".to_string()
        } else {
            format!("no live helpers; a shows {ended} ended")
        };
        let picker = ListPicker::new(
            PickerKind::Helpers,
            rows,
            empty,
            format!(
                "↑/↓ move · Enter full view · f fold/expand in the transcript · s stop{toggle} · Esc close"
            ),
        );
        if ended == 0 {
            picker
        } else {
            picker.with_keys(vec![PickKey::now(
                KeyCode::Char('a'),
                PickAct::ShowEndedHelpers(!all),
            )])
        }
    }

    /// Stop the helper `header` (its labels from the transcript): the
    /// daemon cancels its run and retires it, and tells its parent. Where
    /// it was asked (the `/helpers` picker, the helper's full view) stays
    /// open and shows the helper's ending when the daemon's word of it
    /// arrives.
    pub(super) fn stop_helper(&mut self, header: BlockId, fx: &mut Vec<Effect>) {
        let path = self.transcript.helper_path(header);
        if path.is_empty() {
            return;
        }
        self.keep_helper();
        fx.push(Effect::StopHelper(path));
    }

    /// Ctrl-C in the full view of a running helper, in place (`at`
    /// [`StopAt::InPlace`]) or in the focused side pane, asks whether to
    /// stop it; of a helper that is not running it says so (a notice in
    /// the transcript) and stops nothing.
    pub(super) fn ask_stop(&mut self, at: StopAt) {
        let Some(header) = self.shown_at(at) else {
            return;
        };
        match self.transcript.block(header) {
            Some(Block::Helper(fold)) if fold.state.is_running() => {
                self.stop_asked = Some(StopAsk { header, at });
            }
            Some(Block::Helper(fold)) => {
                let text = format!("helper {} is not running: nothing to stop", fold.label);
                self.transcript.push_notice(NoticeLevel::Info, text);
            }
            _ => {}
        }
    }

    /// The helper shown at `at`: the full view in place, or the side
    /// pane's Helper tab while it shows.
    fn shown_at(&self, at: StopAt) -> Option<BlockId> {
        match at {
            StopAt::InPlace => self.helper_view(),
            StopAt::Pane => self
                .sidebar_helper()
                .filter(|_| self.sidebar_shown() && self.sidebar.tab == PaneTab::Helper),
        }
    }

    /// The stop question asked, while the helper it is about is still
    /// shown where it was asked.
    fn asked_stop(&self) -> Option<StopAsk> {
        self.stop_asked
            .filter(|ask| self.shown_at(ask.at) == Some(ask.header))
    }

    /// The question a full view of a running helper asks on Ctrl-C, when
    /// it does (in place or in the side pane).
    #[must_use]
    pub fn stop_confirmation(&self) -> Option<String> {
        let ask = self.asked_stop()?;
        match self.transcript.block(ask.header) {
            Some(Block::Helper(fold)) => Some(stop_question(&fold.label)),
            _ => None,
        }
    }

    /// [`Self::stop_confirmation`] when it was asked at `at` (where the
    /// renderer draws it).
    #[must_use]
    pub(super) fn stop_confirmation_at(&self, at: StopAt) -> Option<String> {
        self.asked_stop()
            .filter(|ask| ask.at == at)
            .and_then(|_| self.stop_confirmation())
    }

    /// A key while a full view asks whether to stop its helper: `y`
    /// stops it, `n`, Esc or Ctrl-C (a second press) keeps it running and
    /// stays in the view, anything else leaves the question up.
    pub(super) fn stop_confirm_key(
        &mut self,
        key: &ratatui::crossterm::event::KeyEvent,
        fx: &mut Vec<Effect>,
    ) {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let Some(StopAsk { header, .. }) = self.asked_stop() else {
            return;
        };
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('y' | 'Y') if !ctrl_c => self.stop_helper(header, fx),
            KeyCode::Char('n' | 'N') | KeyCode::Esc => self.keep_helper(),
            _ if ctrl_c => self.keep_helper(),
            _ => {}
        }
    }

    /// The stop question is answered (or no longer asked): the view
    /// stays open.
    fn keep_helper(&mut self) {
        self.stop_asked = None;
    }
}

/// Where a helper's full view asked whether to stop its helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopAt {
    /// The full view in place of the transcript.
    InPlace,
    /// The side pane's Helper tab (with the focus in the pane).
    Pane,
}

/// A stop question asked: of which helper, where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StopAsk {
    pub(super) header: BlockId,
    pub(super) at: StopAt,
}

/// What stopping the helper `label` asks.
fn stop_question(label: &str) -> String {
    format!(
        "Stop helper {label}? It cannot be undone: its run ends and it is retired (the helpers it started keep running); its parent is told."
    )
}

/// A helper header as a static line: indented by its depth, `▾` expanded
/// or `▸` folded, its tag and its status without the spinner glyph.
fn helper_line(fold: &HelperFold) -> String {
    let indent = "  ".repeat(fold.depth);
    let marker = if fold.expanded { "▾" } else { "▸" };
    let parts = fold.status_parts();
    let status = format!("{}{}", parts.state, parts.rest);
    match fold.kind {
        Some(kind) => format!("{indent}{marker} {} {} · {status}", fold.tag(), kind.text()),
        None => format!("{indent}{marker} {} {status}", fold.tag()),
    }
}
