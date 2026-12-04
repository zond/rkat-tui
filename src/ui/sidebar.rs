//! The side pane right of the conversation (`[ui] sidebar`, `/sidebar`,
//! Alt+S): read-only tabs beside the transcript and the input, which stay
//! as they are. Alt+O (or a click) moves the focus into it; there the
//! scroll keys scroll its tab, Left/Right change the tab, Esc (or a click
//! in the conversation) gives the focus back; whatever types text gives
//! the focus back too and lands in the input.
//!
//! A tab is a [`PaneTab`] variant and a draw function in [`draw`]; the
//! pane, its tab bar, its divider (dragged to resize, the width kept for
//! the session) and its keys are the same for every tab.
//!
//! The pane shows only on a terminal at least [`SIDEBAR_MIN_SCREEN`]
//! columns wide; narrower, it hides without changing the setting and
//! comes back when the terminal widens. While it shows, a helper opened
//! from the panel or `/helpers` opens in its Helper tab; while it does
//! not, in place of the transcript ([`App::open_helper`]).

mod draw;

pub(super) use draw::draw_pane;

use ratatui::crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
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
    /// The tasks, the live helpers, the model, the context and the mode.
    Status,
    /// The full view of the helper opened in the pane.
    Helper,
}

impl PaneTab {
    /// Every tab, in the tab bar's order.
    pub const ALL: [Self; 2] = [Self::Status, Self::Helper];

    /// The tab bar's name of it.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Helper => "Helper",
        }
    }

    /// The tab after it (`forward`) or before it, wrapping around.
    #[must_use]
    pub fn step(self, forward: bool) -> Self {
        let len = Self::ALL.len();
        let at = Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0);
        let next = if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        };
        Self::ALL.get(next).copied().unwrap_or(self)
    }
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
    /// The tab's view, under the tab bar.
    pub(super) body: Rect,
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
    /// The helper whose full view the Helper tab shows.
    pub(super) helper: Option<BlockId>,
    /// The Status tab's first line (the renderer bounds it).
    pub(super) status_top: usize,
    /// The Helper tab's scroll (it follows new output at the bottom).
    pub(super) helper_scroll: ScrollState,
    /// The screen's width at the last frame (0: none drawn yet).
    pub(super) screen: u16,
    /// Where the last frame drew the pane (`None`: it did not).
    pub(super) frame: Option<PaneFrame>,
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
            helper_scroll: ScrollState::default(),
            screen: 0,
            frame: None,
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
    #[cfg(any(test, feature = "test-support"))]
    pub fn sidebar_enabled(&self) -> bool {
        self.sidebar.enabled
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

    /// The helper the pane's Helper tab shows, if its header is still one.
    #[must_use]
    pub fn sidebar_helper(&self) -> Option<BlockId> {
        self.sidebar
            .helper
            .filter(|id| matches!(self.transcript.block(*id), Some(Block::Helper(_))))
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

    /// A key while the pane has the focus: the scroll keys scroll its
    /// tab, Left/Right change the tab, Esc gives the focus back. Returns
    /// whether the key was the pane's; one that is not goes on as usual,
    /// and one that types (text, Enter, the history search, the stash,
    /// the editor, a chord) takes the focus back with it.
    pub(super) fn sidebar_key(&mut self, key: &KeyEvent) -> bool {
        let page = self.sidebar.frame.as_ref().map_or(1, |frame| {
            usize::from(frame.body.height).saturating_sub(1).max(1)
        });
        let plain = key.modifiers.is_empty();
        match keymap::map_key(key, true) {
            Action::Edit(EditAction::Up) => self.scroll_pane(PaneScroll::Up(1)),
            Action::Edit(EditAction::Down) => self.scroll_pane(PaneScroll::Down(1)),
            Action::ScrollUp(n) => self.scroll_pane(PaneScroll::Up(n)),
            Action::ScrollDown(n) => self.scroll_pane(PaneScroll::Down(n)),
            Action::PageUp => self.scroll_pane(PaneScroll::Up(page)),
            Action::PageDown => self.scroll_pane(PaneScroll::Down(page)),
            Action::ScrollTop => self.scroll_pane(PaneScroll::Top),
            Action::ScrollBottom => self.scroll_pane(PaneScroll::Bottom),
            Action::Edit(EditAction::Left) if plain => {
                self.sidebar.tab = self.sidebar.tab.step(false);
            }
            Action::Edit(EditAction::Right) if plain => {
                self.sidebar.tab = self.sidebar.tab.step(true);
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

    /// Move the view of the pane's tab.
    fn scroll_pane(&mut self, scroll: PaneScroll) {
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
        }
    }

    /// Open the full view of the helper `header`: in the pane's Helper tab
    /// while the pane shows (the transcript and the input stay), else in
    /// place of the transcript. With `toggle` (Enter on the panel's
    /// selection) the view it already shows closes instead.
    pub(super) fn open_helper(&mut self, header: BlockId, toggle: bool) {
        if self.sidebar_shown() {
            let showing =
                self.sidebar.tab == PaneTab::Helper && self.sidebar_helper() == Some(header);
            if toggle && showing {
                self.sidebar.helper = None;
                self.sidebar.tab = PaneTab::Status;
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
    /// (hidden now) forgets it if it showed it, so the two never show one
    /// helper.
    fn view_in_place(&mut self, header: BlockId) {
        self.helper_view = Some(OpenHelperView {
            header,
            scroll: ScrollState::default(),
        });
        if self.sidebar.helper == Some(header) {
            self.sidebar.helper = None;
            self.sidebar.tab = PaneTab::Status;
        }
        self.clear_selection();
    }

    /// Ctrl+Up/Down moved the panel's selection: a full view that is open
    /// (in place, or in the pane's Helper tab) shows the helper selected.
    pub(super) fn follow_selection(&mut self) {
        let Some(selected) = self.panel_selection() else {
            return;
        };
        if self.helper_view().is_some_and(|open| open != selected) {
            self.view_in_place(selected);
        }
        if self.sidebar_shown()
            && self.sidebar.tab == PaneTab::Helper
            && self.sidebar_helper().is_some_and(|open| open != selected)
        {
            self.sidebar.helper = Some(selected);
            self.sidebar.helper_scroll = ScrollState::default();
        }
    }

    /// The mouse over the pane, before the conversation sees it: a press
    /// on the divider starts a drag that resizes the pane, a press in the
    /// pane focuses it (on a tab, selects that tab), the wheel over it
    /// scrolls its tab. A press in the conversation takes the focus back
    /// and goes on there. `Some(redraw)` when the event was the pane's.
    pub(super) fn sidebar_mouse(&mut self, m: &MouseEvent) -> Option<bool> {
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
                if m.row == frame.pane.y
                    && let Some((tab, ..)) = frame
                        .tabs
                        .iter()
                        .find(|(_, first, end)| (*first..*end).contains(&m.column))
                {
                    self.sidebar.tab = *tab;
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
