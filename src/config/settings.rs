//! The `tui.toml` settings the UI renders and the daemon applies: the
//! context-compaction policy (`[auto] compact*`, see
//! `crate::ui::compaction` for how the gauge reads it), the checklist
//! panel's view (`[ui] checklist`) and how helper headers start
//! (`[ui] helpers`).

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use super::registry::{Layers, Level, PREPARE, PREPARE_AT, Resolved};

/// Default `compact_warn_percent`.
pub const DEFAULT_WARN_PERCENT: u8 = 75;

/// Default `compact_auto_percent`.
pub const DEFAULT_AUTO_PERCENT: u8 = 85;

/// Tokens at which to warn when the context window is unknown.
pub const FALLBACK_WARN_TOKENS: u64 = 120_000;

/// Tokens at which to compact (auto) or warn every turn (warn) when the
/// context window is unknown.
pub const FALLBACK_AUTO_TOKENS: u64 = 150_000;

/// What happens when the context fills up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactMode {
    /// The engine's own threshold policy; the gauge only warns.
    #[default]
    Native,
    /// Warn; compaction only on `/compact now`.
    Warn,
    /// Let the engine compact at `compact_auto_percent`.
    Auto,
}

/// Thresholds and mode for the context gauge (`crate::ui::CompactionGauge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// The engine's own threshold (native), warn only, or compact at
    /// `compact_auto_percent`.
    pub mode: CompactMode,
    /// Usage (percent of the window) at which to warn once.
    pub warn_percent: u8,
    /// Usage (percent of the window) at which the engine compacts (auto
    /// mode) or the gauge warns after every turn (warn mode). Never below
    /// `warn_percent`.
    pub auto_percent: u8,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            mode: CompactMode::Native,
            warn_percent: DEFAULT_WARN_PERCENT,
            auto_percent: DEFAULT_AUTO_PERCENT,
        }
    }
}

impl CompactionPolicy {
    /// Clamp `warn_percent` to `1..=100` and `auto_percent` to
    /// `warn_percent..=100`. Returns the clamped policy and whether anything
    /// changed.
    #[must_use]
    pub fn normalized(self) -> (Self, bool) {
        let warn_percent = self.warn_percent.clamp(1, 100);
        let auto_percent = self.auto_percent.clamp(warn_percent, 100);
        let fixed = Self {
            mode: self.mode,
            warn_percent,
            auto_percent,
        };
        (fixed, fixed != self)
    }
    /// Tokens at `auto_percent` of `window` (or [`FALLBACK_AUTO_TOKENS`]
    /// when the window is unknown or zero).
    #[must_use]
    pub fn auto_tokens(&self, window: Option<u64>) -> u64 {
        match window.filter(|w| *w > 0) {
            Some(window) => window.saturating_mul(u64::from(self.auto_percent)) / 100,
            None => FALLBACK_AUTO_TOKENS,
        }
    }
    /// The native auto-compaction trigger for a session whose model has
    /// `window` tokens of context: [`CompactionTrigger::Inherit`] in native
    /// mode, [`CompactionTrigger::Disable`] in warn mode, [`Self::auto_tokens`]
    /// in auto mode.
    #[must_use]
    pub fn trigger(&self, window: Option<u64>) -> CompactionTrigger {
        match self.mode {
            CompactMode::Native => CompactionTrigger::Inherit,
            CompactMode::Warn => CompactionTrigger::Disable,
            CompactMode::Auto => CompactionTrigger::At(
                NonZeroU64::new(self.auto_tokens(window)).unwrap_or(NonZeroU64::MIN),
            ),
        }
    }
}

/// The native auto-compaction trigger a session is built with
/// (`SessionBuildOptions::auto_compact_threshold_override`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompactionTrigger {
    /// Upstream's model-aware default threshold.
    #[default]
    Inherit,
    /// No compaction by size. Upstream has no typed "off", so this lowers to
    /// the largest threshold ([`NonZeroU64::MAX`], never reached); upstream
    /// still compacts to recover a request the provider refused as too
    /// large. Recorded as an upstream ask in `docs/evidence.md`.
    Disable,
    /// Compact before the first model call whose context reaches this many
    /// tokens.
    At(NonZeroU64),
}

impl CompactionTrigger {
    /// The build's `auto_compact_threshold_override`.
    #[must_use]
    pub fn threshold_override(self) -> Option<NonZeroU64> {
        match self {
            Self::Inherit => None,
            Self::Disable => Some(NonZeroU64::MAX),
            Self::At(tokens) => Some(tokens),
        }
    }

    /// The trigger a build's override stands for.
    #[must_use]
    #[cfg(test)]
    pub fn from_override(threshold: Option<NonZeroU64>) -> Self {
        match threshold {
            None => Self::Inherit,
            Some(NonZeroU64::MAX) => Self::Disable,
            Some(tokens) => Self::At(tokens),
        }
    }
}

/// Default `compact_prepare_at`: 70% of the context window, below the
/// engine's own threshold (80%) and `compact_auto_percent` (85%).
pub const DEFAULT_PREPARE_AT: PrepareAt = PrepareAt::Percent(70);

/// The window a percentage `compact_prepare_at` is taken of when the
/// model's is unknown.
pub const FALLBACK_PREPARE_WINDOW: u64 = 200_000;

/// The engine's own auto-compaction threshold (native mode) as a share of
/// the window: four fifths (`meerkat-core` `compact.rs`, "the model-aware
/// token default").
pub const NATIVE_THRESHOLD_PERCENT: u8 = 80;

/// The engine's own threshold when the window is unknown.
pub const NATIVE_FALLBACK_TOKENS: u64 = 100_000;

/// Where `[auto] compact_prepare` runs: a number of tokens, or a share of
/// the model's context window (`"70%"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareAt {
    /// This many tokens of context.
    Tokens(u64),
    /// This percentage (1..=100) of the window.
    Percent(u8),
}

impl PrepareAt {
    /// The threshold in tokens for a model of `window` tokens
    /// ([`FALLBACK_PREPARE_WINDOW`] when unknown).
    #[must_use]
    pub fn tokens(self, window: Option<u64>) -> u64 {
        match self {
            Self::Tokens(tokens) => tokens,
            Self::Percent(percent) => {
                window
                    .filter(|w| *w > 0)
                    .unwrap_or(FALLBACK_PREPARE_WINDOW)
                    .saturating_mul(u64::from(percent))
                    / 100
            }
        }
    }

    /// `300000`, `300k`, `1.2m` or `"70%"` (a string of digits reads as
    /// tokens; `_` separates digits).
    ///
    /// # Errors
    ///
    /// What is wrong with `text`, for a notice.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let bad = || {
            format!(
                "`{text}` is no threshold: give tokens (300000, 300k or 1.2m) or a share of the window (65%)"
            )
        };
        if let Some(percent) = text.strip_suffix('%') {
            return match percent.trim().parse::<u8>() {
                Ok(percent @ 1..=100) => Ok(Self::Percent(percent)),
                _ => Err(bad()),
            };
        }
        let number = text.replace('_', "").to_ascii_lowercase();
        let (number, scale) = if let Some(number) = number.strip_suffix('k') {
            (number, 1_000)
        } else if let Some(number) = number.strip_suffix('m') {
            (number, 1_000_000)
        } else {
            (number.as_str(), 1)
        };
        scaled(number, scale)
            .filter(|tokens| *tokens > 0)
            .map(Self::Tokens)
            .ok_or_else(bad)
    }
}

/// `number` (digits, a decimal fraction allowed) times `scale`, when it is
/// a whole number of tokens (`1.2` of a million is, `1.5` tokens is not).
fn scaled(number: &str, scale: u64) -> Option<u64> {
    let (whole, fraction) = match number.split_once('.') {
        Some((_, "")) => return None,
        Some((whole, fraction)) => (whole, fraction),
        None => (number, ""),
    };
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty()) || !digits(whole) || !digits(fraction) {
        return None;
    }
    let mut value = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?.checked_mul(scale)?
    };
    let mut unit = scale;
    for digit in fraction.bytes() {
        if !unit.is_multiple_of(10) {
            return None;
        }
        unit /= 10;
        value = value.checked_add(u64::from(digit - b'0') * unit)?;
    }
    Some(value)
}

impl std::fmt::Display for PrepareAt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tokens(tokens) => write!(f, "{tokens}"),
            Self::Percent(percent) => write!(f, "{percent}%"),
        }
    }
}

impl Serialize for PrepareAt {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Tokens(tokens) => serializer.serialize_u64(*tokens),
            Self::Percent(_) => serializer.serialize_str(&self.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for PrepareAt {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Tokens(u64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Tokens(0) => Err(serde::de::Error::custom(
                "compact_prepare_at must be above 0",
            )),
            Raw::Tokens(tokens) => Ok(Self::Tokens(tokens)),
            Raw::Text(text) => Self::parse(&text).map_err(serde::de::Error::custom),
        }
    }
}

/// A setting's value, typed, and the layer it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sourced<T> {
    pub value: T,
    pub source: Level,
}

impl<T> Sourced<T> {
    /// `value` from `source`.
    pub fn new(value: T, source: Level) -> Self {
        Self { value, source }
    }
}

impl Sourced<Option<String>> {
    /// The prepare instruction `resolved` holds ([`prepare_instruction`]).
    #[must_use]
    pub fn instruction(resolved: &Resolved) -> Self {
        Self::new(
            prepare_instruction(resolved.value.as_ref().and_then(toml::Value::as_str)),
            resolved.source,
        )
    }
}

/// The prepare instruction and its threshold in force, with where each
/// comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareSetting {
    /// The instruction in force (`None` from a layer: off there; from
    /// [`Level::Default`]: none is set).
    pub instruction: Sourced<Option<String>>,
    /// Its threshold in force.
    pub at: Sourced<PrepareAt>,
}

impl PrepareSetting {
    /// The instruction and its threshold the layers `layers` give.
    #[must_use]
    pub fn of(layers: &Layers) -> Self {
        let at = PREPARE_AT.resolve(layers);
        Self {
            instruction: Sourced::instruction(&PREPARE.resolve(layers)),
            // The threshold has a default and every layer's value was read
            // as one: the fallback is never taken.
            at: Sourced::new(
                at.value
                    .and_then(|value| value.try_into().ok())
                    .unwrap_or(DEFAULT_PREPARE_AT),
                at.source,
            ),
        }
    }
}

/// An instruction as a layer wrote it: trimmed, an empty one is off.
#[must_use]
pub fn prepare_instruction(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// What `/compact prepare at …` does to the threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThresholdChange {
    /// Set it for the workspace (written to the realm's `tui.toml`).
    To(PrepareAt),
    /// Remove the workspace's (`/compact prepare at default`): the lower
    /// layers' applies.
    Default,
}

/// What `/compact prepare <text>|off|default` does to the instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionChange {
    /// Set (or replace) it for the workspace.
    To(String),
    /// None in this workspace, whatever the lower layers say (written as
    /// an empty `compact_prepare`).
    Off,
    /// Remove the workspace's: the lower layers' applies.
    Default,
}

/// One `/compact prepare` change: the threshold first, then the
/// instruction; `None` leaves that part as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareChange {
    /// The threshold's change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<ThresholdChange>,
    /// The instruction's change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<InstructionChange>,
    /// Written to the user's own `tui.toml` (`--user`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user: bool,
}

impl PrepareChange {
    /// The settings it changes, in order (the threshold first): each key
    /// and its value as typed (`None`: remove the level's value; an empty
    /// instruction is off).
    #[must_use]
    pub fn settings(&self) -> Vec<(String, Option<String>)> {
        let mut changes = Vec::new();
        if let Some(at) = self.at {
            changes.push((
                "auto.compact_prepare_at".to_string(),
                match at {
                    ThresholdChange::To(at) => Some(at.to_string()),
                    ThresholdChange::Default => None,
                },
            ));
        }
        if let Some(instruction) = &self.instruction {
            changes.push((
                "auto.compact_prepare".to_string(),
                match instruction {
                    InstructionChange::To(text) => Some(text.trim().to_string()),
                    InstructionChange::Off => Some(String::new()),
                    InstructionChange::Default => None,
                },
            ));
        }
        changes
    }
}

impl CompactionPolicy {
    /// The context at which the engine compacts on its own: its own
    /// threshold in native mode, `compact_auto_percent` in auto mode,
    /// none in warn mode.
    #[must_use]
    pub fn backstop_tokens(&self, window: Option<u64>) -> Option<u64> {
        match self.mode {
            CompactMode::Native => Some(
                window
                    .filter(|w| *w > 0)
                    .map_or(NATIVE_FALLBACK_TOKENS, |window| {
                        window.saturating_mul(u64::from(NATIVE_THRESHOLD_PERCENT)) / 100
                    }),
            ),
            CompactMode::Auto => Some(self.auto_tokens(window)),
            CompactMode::Warn => None,
        }
    }
}

/// How the side pane draws images (`tui.toml` `[ui] images`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImagesMode {
    /// Ask the terminal at start which graphics it draws (only when the
    /// side pane is on then, on a terminal that can answer), else
    /// half-blocks.
    #[default]
    Auto,
    /// Half-block characters only: the terminal is never asked.
    Halfblocks,
    /// No image drawn: an image's tab says its kind and size.
    Off,
}

/// Whether the checklist panel shows (`tui.toml` `[ui] checklist`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChecklistView {
    /// Hidden until Ctrl+T (the default).
    #[default]
    Hidden,
    /// Shown under the input whenever the session has tasks.
    Shown,
}

impl ChecklistView {
    /// The other view.
    #[must_use]
    pub fn toggled(self) -> Self {
        match self {
            Self::Hidden => Self::Shown,
            Self::Shown => Self::Hidden,
        }
    }

    /// Whether the panel shows.
    #[must_use]
    pub fn is_shown(self) -> bool {
        self == Self::Shown
    }
}

/// The colour theme the client draws with (`tui.toml` `[ui] theme`;
/// [`crate::ui::theme`] holds each one's table).
///
/// Its `Default` is `terminal`: the table drawn before anything said
/// which theme is in force (a transcript before
/// [`crate::ui::transcript::Transcript::set_theme`], an `App` no
/// settings reached, which only tests build). With no theme chosen the
/// theme in force is [`Self::effective`]'s, `muted` on most terminals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeName {
    /// The terminal's own named ANSI colours.
    #[default]
    Terminal,
    /// The same hues, softer (256-colour palette, no bold colour bands):
    /// the theme in force when none is chosen.
    Muted,
    /// For a terminal with a light background.
    Light,
    /// Blue and orange where `terminal` has green and red.
    Colorblind,
    /// No colour: bold, dim, reverse and underline only.
    Mono,
}

/// What the environment says of colour, read once when the client
/// starts: it decides the theme in force while none is chosen
/// ([`ThemeName::effective`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThemeEnv {
    /// `NO_COLOR` is set and non-empty ([`ThemeName::no_color`]).
    pub no_color: bool,
    /// `TERM` names a terminal that cannot show the 256-colour palette
    /// `muted` uses ([`ThemeName::few_colours`]).
    pub few_colours: bool,
}

impl ThemeEnv {
    /// From the values of `NO_COLOR` and `TERM` (`None`: unset).
    #[must_use]
    pub fn from_vars(no_color: Option<&std::ffi::OsStr>, term: Option<&std::ffi::OsStr>) -> Self {
        Self {
            no_color: ThemeName::no_color(no_color),
            few_colours: ThemeName::few_colours(term),
        }
    }
}

impl ThemeName {
    /// Every theme, in the order `/theme` lists them.
    pub const ALL: [Self; 5] = [
        Self::Terminal,
        Self::Muted,
        Self::Light,
        Self::Colorblind,
        Self::Mono,
    ];

    /// Its name as the setting and `/theme` take it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Muted => "muted",
            Self::Light => "light",
            Self::Colorblind => "colorblind",
            Self::Mono => "mono",
        }
    }

    /// The theme called `name` (exactly, as [`Self::as_str`] spells it).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.as_str() == name)
    }

    /// The theme in force: the one chosen; else `mono` when `NO_COLOR`
    /// asks for no colour; else `terminal` on a terminal with too few
    /// colours for `muted`; else `muted`. An explicit choice always wins.
    #[must_use]
    pub fn effective(chosen: Option<Self>, env: ThemeEnv) -> Self {
        match chosen {
            Some(theme) => theme,
            None if env.no_color => Self::Mono,
            None if env.few_colours => Self::Terminal,
            None => Self::Muted,
        }
    }

    /// Whether `value` (the environment's `NO_COLOR`) asks for no colour:
    /// set and non-empty.
    #[must_use]
    pub fn no_color(value: Option<&std::ffi::OsStr>) -> bool {
        value.is_some_and(|value| !value.is_empty())
    }

    /// Whether `term` (the environment's `TERM`) names a terminal that
    /// cannot show the 256-colour palette, decided conservatively: `linux`
    /// (the console), `dumb`, `ansi`, or a name starting with `vt`. Unset,
    /// empty and every other name count as able.
    #[must_use]
    pub fn few_colours(term: Option<&std::ffi::OsStr>) -> bool {
        let Some(term) = term.and_then(std::ffi::OsStr::to_str) else {
            return false;
        };
        matches!(term, "linux" | "dumb" | "ansi") || term.starts_with("vt")
    }
}

/// How helper headers start: folded to one line (the default) or showing the
/// helper's nested blocks (`tui.toml` `[ui] helpers`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HelperView {
    /// One header line per helper; open one to watch it.
    #[default]
    Folded,
    /// Every helper shows its nested blocks.
    Expanded,
}
