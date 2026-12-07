//! The side pane right of the conversation (`[ui] sidebar`, `/sidebar`,
//! Alt+S): tabs beside the transcript and the input, which stay as they
//! are. Alt+O (or a click) moves the focus into it; there the scroll keys
//! scroll its tab, Left/Right change the tab, Esc (or a click in the
//! conversation) gives the focus back; whatever types text gives the focus
//! back too and lands in the input. The Helper tab is a list first (the
//! helpers the panel under the input lists, which the pane hides while it
//! shows): ↑/↓ choose, Enter opens the helper's full view in the tab, and
//! Esc there goes back to the list. A helper that takes messages has an
//! input in its view: what types goes there, Enter sends it to the
//! helper, Esc clears it first ([`App::helper_input_key`]).
//!
//! A tab is a [`PaneTab`] variant and a draw function in [`draw`]; the
//! pane, its tab bar, its divider (dragged to resize, the width kept for
//! the session) and its keys are the same for every tab. The fixed tabs
//! (Status, Helper, Files) come first, then one tab per open file
//! ([`files`]); Ctrl-W or a click on a file tab's `×` closes it, F5 reads
//! it again. A tab bar too narrow for every tab shortens the file names
//! (their extensions kept) and then scrolls to the current tab.
//!
//! The pane shows only on a terminal at least [`SIDEBAR_MIN_SCREEN`]
//! columns wide; narrower, it hides without changing the setting and
//! comes back when the terminal widens. While it shows, a helper opened
//! from its list, the main input or `/helpers` opens in its Helper tab;
//! while it does not, in place of the transcript ([`App::open_helper`]).

mod draw;
pub mod files;

pub(super) use draw::draw_pane;

/// Tests: a file tab's name in `width` columns as the tab bar shortens it.
#[cfg(test)]
pub(super) fn draw_shorten_for_test(name: &str, width: usize) -> String {
    draw::shorten_name(name, width)
}

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use super::helpers::StopAt;
use super::{
    Action, App, Block, BlockId, EditAction, Effect, NoticeLevel, OpenHelperView, ScrollState,
    keymap,
};

/// The narrowest terminal the pane shows on.
pub const SIDEBAR_MIN_SCREEN: u16 = 100;
/// The pane is never narrower than this.
pub const PANE_MIN_WIDTH: u16 = 30;
/// The conversation is never narrower than this while the pane shows.
pub const CONVERSATION_MIN_WIDTH: u16 = 60;
/// The pane's width until its divider is dragged, in percent of the
/// screen.
const PANE_SHARE_PERCENT: u32 = 40;

/// A tab of the pane. A new one is a variant here and its draw function
/// in [`draw`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneTab {
    /// The model, the context, the mode and the tasks.
    Status,
    /// The helpers' list, or the full view of the helper opened from it.
    Helper,
    /// The files this conversation's file tools read or wrote.
    Files,
    /// The plan of the last turn that ended in plan mode, while there is
    /// one ([`super::plan`]).
    Plan,
    /// The open file of this id ([`files::FileTab`]).
    File(u64),
}

impl PaneTab {
    /// The tabs always there, in the tab bar's order (the file tabs
    /// follow them).
    pub const FIXED: [Self; 3] = [Self::Status, Self::Helper, Self::Files];

    /// The tab bar's name of a fixed tab (a file tab's is its file name).
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Helper => "Helper",
            Self::Files => "Files",
            Self::Plan => "Plan",
            Self::File(_) => "File",
        }
    }
}

/// The tab after `current` (`forward`) or before it in `tabs`, wrapping
/// around (the first when `current` is not among them).
#[must_use]
pub fn step_tab(tabs: &[PaneTab], current: PaneTab, forward: bool) -> PaneTab {
    let len = tabs.len().max(1);
    let at = tabs.iter().position(|tab| *tab == current).unwrap_or(0);
    let next = if forward {
        (at + 1) % len
    } else {
        (at + len - 1) % len
    };
    tabs.get(next).copied().unwrap_or(current)
}

/// The pane's width on a screen `screen` columns wide, `wanted` the width
/// its divider was dragged to (`None`: [`PANE_SHARE_PERCENT`] of the
/// screen): at least [`PANE_MIN_WIDTH`], leaving the conversation at
/// least [`CONVERSATION_MIN_WIDTH`] and the divider its column. `None`
/// under [`SIDEBAR_MIN_SCREEN`] columns.
#[must_use]
pub fn pane_width(screen: u16, wanted: Option<u16>) -> Option<u16> {
    if screen < SIDEBAR_MIN_SCREEN {
        return None;
    }
    let most = screen - CONVERSATION_MIN_WIDTH - 1;
    let share = u16::try_from(u32::from(screen) * PANE_SHARE_PERCENT / 100).unwrap_or(most);
    Some(wanted.unwrap_or(share).clamp(PANE_MIN_WIDTH, most))
}

/// `area` split for a pane `width` columns wide: the conversation, the
/// divider's column and the pane.
#[must_use]
pub fn split(area: Rect, width: u16) -> (Rect, Rect, Rect) {
    let width = width.min(area.width.saturating_sub(1));
    let main = Rect {
        width: area.width.saturating_sub(width).saturating_sub(1),
        ..area
    };
    let divider = Rect {
        x: main.right(),
        width: 1,
        ..area
    };
    let pane = Rect {
        x: divider.right(),
        width,
        ..area
    };
    (main, divider, pane)
}

/// Where the last frame drew the pane (the mouse's hit-testing).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PaneFrame {
    /// The divider's column.
    pub(super) divider: Rect,
    /// The tab bar and the tab's view.
    pub(super) pane: Rect,
    /// Each tab's columns on the tab bar (the pane's first row): first,
    /// and one past its last.
    pub(super) tabs: Vec<(PaneTab, u16, u16)>,
    /// Each file tab's `×` on the tab bar: its id and column.
    pub(super) closes: Vec<(u64, u16)>,
    /// The tab's view, under the tab bar.
    pub(super) body: Rect,
    /// The Files tab's rows: the screen row and the path it showed.
    pub(super) rows: Vec<(u16, String)>,
    /// The Helper tab's list rows: the screen row and the helper's header.
    pub(super) helpers: Vec<(u16, BlockId)>,
}

/// The side pane's state.
#[derive(Debug)]
pub(super) struct Sidebar {
    /// `[ui] sidebar`: whether the pane shows (on a wide enough terminal).
    pub(super) enabled: bool,
    /// Whether the keys go to the pane.
    pub(super) focused: bool,
    pub(super) tab: PaneTab,
    /// The width its divider was dragged to, for this session.
    pub(super) wanted: Option<u16>,
    /// The divider is being dragged.
    pub(super) dragging: bool,
    /// The helper whose full view the Helper tab shows (`None`: the tab
    /// lists the helpers).
    pub(super) helper: Option<BlockId>,
    /// The Status tab's first line (the renderer bounds it).
    pub(super) status_top: usize,
    /// The Helper tab's list's first row (the renderer keeps the
    /// selection in view).
    pub(super) helper_list_top: usize,
    /// The Helper tab's scroll (it follows new output at the bottom).
    pub(super) helper_scroll: ScrollState,
    /// The screen's width at the last frame (0: none drawn yet).
    pub(super) screen: u16,
    /// Where the last frame drew the pane (`None`: it did not).
    pub(super) frame: Option<PaneFrame>,
    /// The open file tabs and the Files tab ([`files`]).
    pub(super) files: files::Files,
    /// The Plan tab, while there is a plan ([`super::plan`]).
    pub(super) plan: Option<super::plan::PlanTab>,
    /// How images are drawn ([`super::images`]).
    pub(super) images: ImagesState,
}

/// `ui.images` now, and what the terminal answered at start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ImagesState {
    pub(super) mode: crate::config::ImagesMode,
    pub(super) support: super::images::ImageSupport,
    /// Bumped each time the terminal's screen is cleared (Kitty images
    /// are sent again then).
    pub(super) epoch: u64,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            enabled: false,
            focused: false,
            tab: PaneTab::Status,
            wanted: None,
            dragging: false,
            helper: None,
            status_top: 0,
            helper_list_top: 0,
            helper_scroll: ScrollState::default(),
            screen: 0,
            frame: None,
            files: files::Files::default(),
            plan: None,
            images: ImagesState::default(),
        }
    }
}

/// A move of the focused tab's view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneScroll {
    Up(usize),
    Down(usize),
    Top,
    Bottom,
}

impl App {
    /// Whether the side pane starts shown (`[ui] sidebar`).
    #[must_use]
    pub fn with_sidebar(mut self, on: bool) -> Self {
        self.sidebar.enabled = on;
        self
    }

    /// Whether the side pane is on (`[ui] sidebar`), whatever the width.
    #[must_use]
    pub fn sidebar_enabled(&self) -> bool {
        self.sidebar.enabled
    }

    /// How images are drawn (`[ui] images`).
    #[must_use]
    pub fn with_images(mut self, mode: crate::config::ImagesMode) -> Self {
        self.sidebar.images.mode = mode;
        self
    }

    /// `[ui] images` now.
    #[must_use]
    pub fn images_mode(&self) -> crate::config::ImagesMode {
        self.sidebar.images.mode
    }

    /// What the terminal answered at start of its images (the UI loop
    /// asks once, before reading events; tests set it).
    pub fn set_image_support(&mut self, support: super::images::ImageSupport) {
        self.sidebar.images.support = support;
    }

    /// The pane's width in the next frame, if it shows: it is on and the
    /// screen (as of the last frame) is wide enough.
    #[must_use]
    pub fn sidebar_width(&self) -> Option<u16> {
        self.sidebar
            .enabled
            .then(|| pane_width(self.sidebar.screen, self.sidebar.wanted))
            .flatten()
    }

    /// Whether the side pane shows.
    #[must_use]
    pub fn sidebar_shown(&self) -> bool {
        self.sidebar_width().is_some()
    }

    /// Whether the keys go to the side pane.
    #[must_use]
    pub fn sidebar_focused(&self) -> bool {
        self.sidebar.focused && self.sidebar_shown()
    }

    /// The pane's tab.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn sidebar_tab(&self) -> PaneTab {
        self.sidebar.tab
    }

    /// The pane's tabs in the tab bar's order: the fixed ones, the plan
    /// while there is one, then one per open file, the oldest first.
    #[must_use]
    pub fn pane_tabs(&self) -> Vec<PaneTab> {
        PaneTab::FIXED
            .into_iter()
            .chain(self.sidebar.plan.as_ref().map(|_| PaneTab::Plan))
            .chain(
                self.sidebar
                    .files
                    .tabs
                    .iter()
                    .map(|tab| PaneTab::File(tab.id)),
            )
            .collect()
    }

    /// The helper the pane's Helper tab shows, if its header is still one.
    #[must_use]
    pub fn sidebar_helper(&self) -> Option<BlockId> {
        self.sidebar
            .helper
            .filter(|id| matches!(self.transcript.block(*id), Some(Block::Helper(_))))
    }

    /// Whether the pane shows the Helper tab's list (no helper open in
    /// it).
    #[must_use]
    pub fn helper_list_shown(&self) -> bool {
        self.sidebar_shown()
            && self.sidebar.tab == PaneTab::Helper
            && self.sidebar_helper().is_none()
    }

    /// From the helper open in the Helper tab back to the tab's list,
    /// that helper selected there while the list has it.
    fn helper_tab_to_list(&mut self) {
        if let Some(header) = self.sidebar_helper()
            && self.helper_panel().contains(&header)
        {
            self.panel_selected = Some(header);
        }
        self.sidebar.helper = None;
    }

    /// Move the Helper tab's list's selection (the panel's): by rows,
    /// to the first or the last, never wrapping; with none yet, a move by
    /// rows selects the first.
    fn move_list_selection(&mut self, scroll: PaneScroll) {
        let panel = self.helper_panel();
        let last = panel.len().saturating_sub(1);
        let at = self
            .panel_selection()
            .and_then(|s| panel.iter().position(|p| *p == s));
        let next = match (scroll, at) {
            (PaneScroll::Bottom, _) => last,
            (PaneScroll::Top, _) | (_, None) => 0,
            (PaneScroll::Up(n), Some(i)) => i.saturating_sub(n),
            (PaneScroll::Down(n), Some(i)) => i.saturating_add(n).min(last),
        };
        self.panel_selected = panel.get(next).copied();
    }

    /// The renderer's record of the screen's width, which decides whether
    /// the pane shows.
    pub(super) fn set_sidebar_screen(&mut self, screen: u16) {
        self.sidebar.screen = screen;
        self.adopt_view_into_pane();
    }

    /// The renderer's record of where the pane went (`None`: it did not
    /// show: a drag of its divider ends and it loses the focus, so the
    /// keys are the conversation's when it shows again).
    pub(super) fn set_sidebar_frame(&mut self, frame: Option<PaneFrame>) {
        if frame.is_none() {
            self.sidebar.dragging = false;
            self.sidebar.focused = false;
        }
        self.sidebar.frame = frame;
    }

    /// The pane shows while a helper's full view is open in place (the
    /// terminal widened, or the pane was turned on): the view moves into
    /// the pane's Helper tab, its scroll and a stop question with it, so
    /// one helper is never shown twice.
    fn adopt_view_into_pane(&mut self) {
        if !self.sidebar_shown() {
            return;
        }
        let Some(view) = self.helper_view.take() else {
            return;
        };
        if self.helper_view_is(view.header) {
            self.sidebar.helper = Some(view.header);
            self.sidebar.helper_scroll = view.scroll;
            self.sidebar.tab = PaneTab::Helper;
            if let Some(ask) = self.stop_asked.as_mut()
                && ask.header == view.header
            {
                ask.at = StopAt::Pane;
            }
        }
        self.clear_selection();
    }

    /// Whether `header` is still a helper's header.
    fn helper_view_is(&self, header: BlockId) -> bool {
        matches!(self.transcript.block(header), Some(Block::Helper(_)))
    }

    /// The setting's value now (a push of `[ui] sidebar`, or the user's
    /// toggle): the layout changes, so a selection in the transcript
    /// goes; hidden, the pane loses the focus; shown, it takes over a
    /// full view open in place.
    pub(super) fn show_sidebar(&mut self, on: bool) {
        if self.sidebar.enabled != on {
            self.clear_selection();
        }
        self.sidebar.enabled = on;
        if on {
            self.adopt_view_into_pane();
        } else {
            self.sidebar.focused = false;
            self.sidebar.dragging = false;
        }
    }

    /// `/sidebar [on|off]`: show, hide or (no argument) toggle the pane,
    /// and record it.
    pub(super) fn sidebar_command(&mut self, on: Option<bool>, fx: &mut Vec<Effect>) {
        let on = on.unwrap_or(!self.sidebar.enabled);
        self.set_sidebar(on, fx);
    }

    /// Alt+S: toggle the pane (the setting, also while a narrow terminal
    /// hides it) and record it.
    pub(super) fn toggle_sidebar(&mut self, fx: &mut Vec<Effect>) {
        let on = !self.sidebar.enabled;
        self.set_sidebar(on, fx);
    }

    /// Show or hide the pane at once and record the choice
    /// ([`Effect::SetSidebar`]; its pushes wait for the writes'
    /// answers, [`super::Msg::ViewRecorded`]); turned on on a narrow
    /// terminal, it says why it is not there yet.
    fn set_sidebar(&mut self, on: bool, fx: &mut Vec<Effect>) {
        self.show_sidebar(on);
        self.recording_view("ui.sidebar");
        fx.push(Effect::SetSidebar(on));
        if on && !self.sidebar_shown() {
            self.say_too_narrow();
        }
    }

    fn say_too_narrow(&mut self) {
        let text = format!(
            "the side pane shows on a terminal at least {SIDEBAR_MIN_SCREEN} columns wide (this one has {}); it comes back when the terminal is wider",
            self.sidebar.screen
        );
        self.transcript.push_notice(NoticeLevel::Info, text);
    }

    /// Alt+O: the focus into the pane, or back to the conversation.
    pub(super) fn focus_sidebar(&mut self) {
        if self.sidebar_shown() {
            self.sidebar.focused = !self.sidebar.focused;
        } else if self.sidebar.enabled {
            self.say_too_narrow();
        } else {
            self.transcript.push_notice(
                NoticeLevel::Info,
                "the side pane is off: Alt+S or /sidebar shows it",
            );
        }
    }

    /// F5, whatever has the focus: read the file tab shown again. Returns
    /// whether the key was that.
    pub(super) fn refresh_key(&mut self, key: &KeyEvent, fx: &mut Vec<Effect>) -> bool {
        key.code == KeyCode::F(5) && key.modifiers.is_empty() && self.reload_current_file(fx)
    }

    /// A key while the pane has the focus: the scroll keys scroll its
    /// tab (on the Helper tab's list they move its selection), Left/Right
    /// change the tab, Ctrl-W closes a file tab, Enter on the Files tab
    /// opens its highlighted file and on the Helper tab's list the
    /// selected helper, Esc in a helper's view goes back to the list and
    /// elsewhere gives the focus back.
    /// Returns whether the key was the pane's; one that is not goes on as
    /// usual, and one that types (text, Enter, the history search, the
    /// stash, the editor, a chord) takes the focus back with it.
    pub(super) fn sidebar_key(&mut self, key: &KeyEvent, fx: &mut Vec<Effect>) -> bool {
        let page = self.sidebar.frame.as_ref().map_or(1, |frame| {
            usize::from(frame.body.height).saturating_sub(1).max(1)
        });
        let plain = key.modifiers.is_empty();
        if let PaneTab::File(id) = self.sidebar.tab
            && key.code == KeyCode::Char('w')
            && key.modifiers == KeyModifiers::CONTROL
        {
            self.close_file(id);
            return true;
        }
        if let Some(taken) = self.pane_helper_input_key(key, fx) {
            return taken;
        }
        match keymap::map_key(key, true) {
            Action::Submit if self.sidebar.tab == PaneTab::Files && plain => {
                let selected = self.sidebar.files.selected;
                self.open_listed(selected, fx);
            }
            Action::Submit if self.sidebar.tab == PaneTab::Helper && plain => {
                match self.sidebar_helper() {
                    // A view with no input (an ended helper's) goes back.
                    Some(_) => self.helper_tab_to_list(),
                    None => {
                        if let Some(id) = self.panel_selection() {
                            self.open_helper(id, false);
                        }
                    }
                }
            }
            Action::Escape
                if self.sidebar.tab == PaneTab::Helper && self.sidebar_helper().is_some() =>
            {
                self.helper_tab_to_list();
            }
            Action::Edit(EditAction::Up) => self.scroll_pane(PaneScroll::Up(1)),
            Action::Edit(EditAction::Down) => self.scroll_pane(PaneScroll::Down(1)),
            Action::ScrollUp(n) => self.scroll_pane(PaneScroll::Up(n)),
            Action::ScrollDown(n) => self.scroll_pane(PaneScroll::Down(n)),
            Action::PageUp => self.scroll_pane(PaneScroll::Up(page)),
            Action::PageDown => self.scroll_pane(PaneScroll::Down(page)),
            Action::ScrollTop => self.scroll_pane(PaneScroll::Top),
            Action::ScrollBottom => self.scroll_pane(PaneScroll::Bottom),
            Action::Edit(EditAction::Left) if plain => {
                self.sidebar.tab = step_tab(&self.pane_tabs(), self.sidebar.tab, false);
            }
            Action::Edit(EditAction::Right) if plain => {
                self.sidebar.tab = step_tab(&self.pane_tabs(), self.sidebar.tab, true);
            }
            Action::Escape => self.sidebar.focused = false,
            // Ctrl-C over a helper's view asks whether to stop it, as in
            // place; elsewhere in the pane it is the conversation's.
            Action::CtrlC
                if self.sidebar.tab == PaneTab::Helper && self.sidebar_helper().is_some() =>
            {
                self.ask_stop(StopAt::Pane);
            }
            Action::Edit(_)
            | Action::Newline
            | Action::Submit
            | Action::HistorySearch
            | Action::Stash
            | Action::ExternalEditor
            | Action::ChordPrefix => {
                self.sidebar.focused = false;
                return false;
            }
            _ => return false,
        }
        true
    }

    /// A key for the input of the Helper tab's helper, while the pane has
    /// the focus and shows that tab with a helper that takes messages: what
    /// types goes to the helper's draft and Enter sends it
    /// ([`App::helper_input_key`]); Esc clears a draft (on an empty one it
    /// gives the focus back, below); ←/→ change the tab only while the
    /// draft is empty. `None`: not the input's to decide (the pane's keys
    /// below take it).
    fn pane_helper_input_key(&mut self, key: &KeyEvent, fx: &mut Vec<Effect>) -> Option<bool> {
        use super::helpers::HelperInputState;
        if self.sidebar.tab != PaneTab::Helper {
            return None;
        }
        let header = self.sidebar_helper()?;
        if self.helper_input_state(header) != HelperInputState::Open {
            return None;
        }
        let empty = self
            .helper_draft(header)
            .is_none_or(super::InputEditor::is_empty);
        let action = keymap::map_key(key, empty);
        let tab_key = matches!(action, Action::Edit(EditAction::Left | EditAction::Right))
            && empty
            && key.modifiers.is_empty();
        if !tab_key && self.helper_input_key(header, action, fx) {
            return Some(true);
        }
        match action {
            Action::Escape if !empty => {
                self.helper_draft_mut(header).clear();
                Some(true)
            }
            // Enter on an empty draft sends nothing and keeps the focus.
            Action::Submit => Some(true),
            Action::Edit(EditAction::Insert('?')) => {
                self.show_modal(super::Modal::Help(super::HelpDialog::new(
                    super::HelpView::Keys,
                )));
                Some(true)
            }
            _ => None,
        }
    }

    /// Move the view of the pane's tab (the Helper tab's list: its
    /// selection).
    fn scroll_pane(&mut self, scroll: PaneScroll) {
        if self.sidebar.tab == PaneTab::Helper && self.sidebar_helper().is_none() {
            self.move_list_selection(scroll);
            return;
        }
        let sidebar = &mut self.sidebar;
        match sidebar.tab {
            PaneTab::Status => {
                let top = &mut sidebar.status_top;
                *top = match scroll {
                    PaneScroll::Up(n) => top.saturating_sub(n),
                    PaneScroll::Down(n) => top.saturating_add(n),
                    PaneScroll::Top => 0,
                    PaneScroll::Bottom => usize::MAX,
                };
            }
            PaneTab::Helper => {
                let view = &mut sidebar.helper_scroll;
                match scroll {
                    PaneScroll::Up(n) => view.up(n),
                    PaneScroll::Down(n) => view.down(n),
                    PaneScroll::Top => view.top(),
                    PaneScroll::Bottom => view.bottom(),
                }
            }
            // The Files tab moves its highlighted row (the renderer bounds
            // it and keeps it in view).
            PaneTab::Files => {
                let selected = &mut sidebar.files.selected;
                *selected = match scroll {
                    PaneScroll::Up(n) => selected.saturating_sub(n),
                    PaneScroll::Down(n) => selected.saturating_add(n),
                    PaneScroll::Top => 0,
                    PaneScroll::Bottom => usize::MAX,
                };
            }
            PaneTab::Plan => {
                if let Some(plan) = sidebar.plan.as_mut() {
                    let top = &mut plan.top;
                    *top = match scroll {
                        PaneScroll::Up(n) => top.saturating_sub(n),
                        PaneScroll::Down(n) => top.saturating_add(n),
                        PaneScroll::Top => 0,
                        PaneScroll::Bottom => usize::MAX,
                    };
                }
            }
            PaneTab::File(id) => {
                if let Some(tab) = sidebar.files.tab_mut(id) {
                    let top = &mut tab.top;
                    *top = match scroll {
                        PaneScroll::Up(n) => top.saturating_sub(n),
                        PaneScroll::Down(n) => top.saturating_add(n),
                        PaneScroll::Top => 0,
                        PaneScroll::Bottom => usize::MAX,
                    };
                }
            }
        }
    }

    /// Open the full view of the helper `header`: in the pane's Helper tab
    /// while the pane shows (the transcript and the input stay), else in
    /// place of the transcript. With `toggle` (Enter on the main input
    /// with a helper selected) the view it already shows closes instead
    /// (in the pane: back to the Helper tab's list).
    pub(super) fn open_helper(&mut self, header: BlockId, toggle: bool) {
        if self.sidebar_shown() {
            let showing =
                self.sidebar.tab == PaneTab::Helper && self.sidebar_helper() == Some(header);
            if toggle && showing {
                self.helper_tab_to_list();
            } else {
                if self.sidebar.helper != Some(header) {
                    self.sidebar.helper_scroll = ScrollState::default();
                }
                self.sidebar.helper = Some(header);
                self.sidebar.tab = PaneTab::Helper;
            }
            return;
        }
        if toggle && self.helper_view() == Some(header) {
            self.helper_view = None;
            self.clear_selection();
        } else {
            self.view_in_place(header);
        }
    }

    /// Open `header`'s full view in place of the transcript. The pane
    /// (hidden now) forgets it if it showed it (its Helper tab lists the
    /// helpers again), so the two never show one helper.
    fn view_in_place(&mut self, header: BlockId) {
        self.helper_view = Some(OpenHelperView {
            header,
            scroll: ScrollState::default(),
        });
        if self.sidebar.helper == Some(header) {
            self.sidebar.helper = None;
        }
        self.clear_selection();
    }

    /// Ctrl+Up/Down moved the panel's selection: while the pane shows,
    /// its Helper tab comes forward (the focus stays where it is), its
    /// list showing the selection; a full view that is open (in place,
    /// or in that tab) shows the helper selected.
    pub(super) fn follow_selection(&mut self) {
        if self.sidebar_shown() {
            self.sidebar.tab = PaneTab::Helper;
        }
        let Some(selected) = self.panel_selection() else {
            return;
        };
        if self.helper_view().is_some_and(|open| open != selected) {
            self.view_in_place(selected);
        }
        if self.sidebar_shown() && self.sidebar_helper().is_some_and(|open| open != selected) {
            self.sidebar.helper = Some(selected);
            self.sidebar.helper_scroll = ScrollState::default();
        }
    }

    /// The mouse over the pane, before the conversation sees it: a press
    /// on the divider starts a drag that resizes the pane, a press in the
    /// pane focuses it (on a tab, selects that tab; on a file tab's `×`,
    /// closes it; on a row of the Files tab, opens that file; on a row of
    /// the Helper tab's list, opens that helper there), the wheel
    /// over it scrolls its tab. A press in the conversation takes the
    /// focus back and goes on there. `Some(redraw)` when the event was the
    /// pane's.
    pub(super) fn sidebar_mouse(&mut self, m: &MouseEvent, fx: &mut Vec<Effect>) -> Option<bool> {
        // Any press or release ends a drag of the divider, also one whose
        // release a dialog took.
        if self.sidebar.dragging
            && matches!(m.kind, MouseEventKind::Up(_) | MouseEventKind::Down(_))
        {
            self.sidebar.dragging = false;
            if matches!(m.kind, MouseEventKind::Up(_)) && self.modal.is_none() {
                return Some(true);
            }
        }
        if self.modal.is_some() {
            return None;
        }
        let frame = self.sidebar.frame.clone()?;
        let at = ratatui::layout::Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) if self.sidebar.dragging => {
                let screen = self.sidebar.screen;
                let wanted = screen.saturating_sub(m.column).saturating_sub(1);
                let width = pane_width(screen, Some(wanted));
                if width != self.sidebar_width() {
                    self.clear_selection();
                }
                self.sidebar.wanted = width;
                Some(true)
            }
            MouseEventKind::Down(MouseButton::Left) if frame.divider.contains(at) => {
                self.sidebar.dragging = true;
                self.clear_selection();
                Some(true)
            }
            MouseEventKind::Down(MouseButton::Left) if frame.pane.contains(at) => {
                self.sidebar.focused = true;
                self.clear_selection();
                if m.row == frame.pane.y {
                    if let Some((id, _)) = frame.closes.iter().find(|(_, x)| *x == m.column) {
                        self.close_file(*id);
                    } else if let Some((tab, ..)) = frame
                        .tabs
                        .iter()
                        .find(|(_, first, end)| (*first..*end).contains(&m.column))
                    {
                        self.sidebar.tab = *tab;
                    }
                } else if self.sidebar.tab == PaneTab::Files
                    && let Some((_, path)) = frame.rows.iter().find(|(y, _)| *y == m.row)
                {
                    self.open_listed_path(path, fx);
                } else if self.helper_list_shown()
                    && let Some((_, id)) = frame.helpers.iter().find(|(y, _)| *y == m.row)
                {
                    self.panel_selected = Some(*id);
                    self.open_helper(*id, false);
                }
                Some(true)
            }
            MouseEventKind::Down(_) => {
                self.sidebar.focused = false;
                None
            }
            MouseEventKind::ScrollUp if frame.pane.contains(at) => {
                self.scroll_pane(PaneScroll::Up(keymap::LINE_SCROLL));
                Some(true)
            }
            MouseEventKind::ScrollDown if frame.pane.contains(at) => {
                self.scroll_pane(PaneScroll::Down(keymap::LINE_SCROLL));
                Some(true)
            }
            _ => None,
        }
    }
}
