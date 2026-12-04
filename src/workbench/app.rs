//! The UI the client starts: [`AppSetup`] is everything about it that
//! comes from the configuration, [`build_app`] the one place it becomes an
//! [`App`]; [`open`] and [`drive`] are the terminal session around it
//! (input histories, the prompt argument, waiting for the runner on quit).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::SavedUnsent;
use crate::bootstrap::RuntimeScope;
use crate::config::UiSettings;
use crate::error::TuiError;
use crate::paths::ProjectRoot;
use crate::ui::{App, CompactionPolicy, Effect, History, Msg, StatusInfo, UiChannels, run_ui};

/// What the UI takes from the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSetup {
    /// The context-compaction policy of the `tui.toml` layers.
    pub compaction: CompactionPolicy,
    /// The `[ui]` settings of the `tui.toml` layers.
    pub ui: UiSettings,
    /// The workspace (`@` completion).
    pub workspace: ProjectRoot,
    /// What the environment's `NO_COLOR` and `TERM` say of colour: with
    /// no theme chosen they pick it ([`ThemeName::effective`]).
    ///
    /// [`ThemeName::effective`]: crate::config::settings::ThemeName::effective
    pub theme_env: crate::config::settings::ThemeEnv,
}

/// The UI on `setup`, with this status and these input histories.
#[must_use]
pub fn build_app(
    setup: &AppSetup,
    status: StatusInfo,
    history: &[String],
    global_history: &[String],
) -> App {
    App::new(status)
        .with_compaction_policy(setup.compaction)
        .with_helper_view(setup.ui.helpers)
        .with_checklist_view(setup.ui.checklist)
        .with_bell(setup.ui.bell)
        .with_theme(setup.ui.theme, setup.theme_env)
        .with_sidebar(setup.ui.sidebar)
        .with_images(setup.ui.images)
        .with_workspace(setup.workspace.clone())
        .with_history(history.to_vec())
        .with_global_history(global_history.to_vec())
}

/// The input histories of `scope`, the same files: the
/// realm's (`<realm>/tui_history`) and the user's global one, when there is
/// a user config root. The UI recalls (↑/↓, Ctrl+R) from them and appends
/// every submitted line to each.
#[must_use]
pub fn load_histories(scope: &RuntimeScope) -> (History, Option<History>) {
    let history = History::load(scope.realm_root().join(crate::ui::runtime::HISTORY));
    let global_history = Some(History::load(scope.global.history_file()));
    (history, global_history)
}

/// The UI ready for the terminal, with the histories it saves to.
pub(crate) struct Opened {
    app: App,
    histories: Vec<History>,
    drafts: PathBuf,
}

/// Build the UI on `setup` with the realm's and the user's input
/// histories, and submit `prompt` (the command line's) as if typed, so the
/// UI shows it and knows a turn runs.
pub(crate) fn open(
    setup: &AppSetup,
    status: StatusInfo,
    scope: &RuntimeScope,
    prompt: Option<String>,
    effect_tx: &mpsc::UnboundedSender<Effect>,
) -> Opened {
    let realm_root = scope.realm_root();
    let (history, global_history) = load_histories(scope);
    let mut app = build_app(
        setup,
        status,
        history.entries(),
        global_history
            .as_ref()
            .map(History::entries)
            .unwrap_or_default(),
    );
    if let Some(prompt) = prompt {
        let mut first = app.update(Msg::Paste(prompt));
        first.extend(app.update(Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))));
        for effect in first {
            let _ = effect_tx.send(effect);
        }
    }
    Opened {
        app,
        histories: std::iter::once(history).chain(global_history).collect(),
        drafts: realm_root.join(crate::ui::runtime::DRAFTS),
    }
}

/// Run the UI until the user quits, then wait (up to `limit`) for the
/// runner to wind down and say where it saved the unsent messages.
pub(crate) async fn drive(
    opened: Opened,
    channels: UiChannels,
    effect_tx: mpsc::UnboundedSender<Effect>,
    mouse: bool,
    runner: JoinHandle<Option<SavedUnsent>>,
    limit: Duration,
) -> Result<(), TuiError> {
    let Opened {
        app,
        histories,
        drafts,
    } = opened;
    let ui_result = run_ui(app, channels, effect_tx, mouse, histories, drafts).await;
    match tokio::time::timeout(limit, runner).await {
        Ok(Ok(Some(saved))) => eprintln!(
            "rkat-tui: {} unsent message(s) saved in {}",
            saved.count,
            saved.path.display()
        ),
        Ok(Ok(None)) => {}
        Ok(Err(err)) => tracing::warn!(error = %err, "runner task failed"),
        Err(_) => tracing::warn!("runner did not shut down in time"),
    }
    ui_result.map_err(TuiError::from)
}

/// The log file tracing writes to ([`init_logging`]), `None` until it is
/// open.
static LOG_FILE: parking_lot::Mutex<Option<std::fs::File>> = parking_lot::Mutex::new(None);

/// Writes to [`LOG_FILE`] (nowhere while it is not open).
struct LogFile;

impl std::io::Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match LOG_FILE.lock().as_mut() {
            Some(file) => file.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match LOG_FILE.lock().as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

/// The client's log file in the realm at `realm_root`, rotated when it
/// is over the limit ([`crate::paths::open_log`]).
fn open_log(realm_root: &Path) -> Result<crate::paths::OpenedLog, TuiError> {
    let log_dir = realm_root.join("logs");
    std::fs::create_dir_all(&log_dir).map_err(|e| TuiError::io("create log directory", e))?;
    crate::paths::open_log(&log_dir.join("rkat-tui.log"))
        .map_err(|e| TuiError::io("open log file", e))
}

/// Log that a log over the limit was not rotated, when it was not.
fn warn_not_rotated(not_rotated: Option<&std::io::Error>) {
    if let Some(err) = not_rotated {
        tracing::warn!(error = %err, "the log was not rotated: appending to it");
    }
}

/// Route tracing to a log file inside the realm so nothing writes to the
/// terminal while the UI owns it.
pub(crate) fn init_logging(realm_root: &Path) -> Result<(), TuiError> {
    let crate::paths::OpenedLog { file, not_rotated } = open_log(realm_root)?;
    *LOG_FILE.lock() = Some(file);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    // A second init (tests) is not an error worth failing the run for.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(|| LogFile)
        .try_init();
    warn_not_rotated(not_rotated.as_ref());
    Ok(())
}

/// Move the log to the realm at `realm_root` (a re-home adopted another
/// realm), when [`init_logging`] opened one; the old file is kept open
/// when the new one cannot be.
pub(crate) fn reroute_logging(realm_root: &Path) {
    let mut log = LOG_FILE.lock();
    if log.is_none() {
        return;
    }
    match open_log(realm_root) {
        Ok(crate::paths::OpenedLog { file, not_rotated }) => {
            *log = Some(file);
            drop(log);
            warn_not_rotated(not_rotated.as_ref());
        }
        Err(err) => {
            drop(log);
            tracing::warn!(error = %err, "the log stays where it was");
        }
    }
}
