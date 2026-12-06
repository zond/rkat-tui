//! Start-on-demand: find a daemon that answers for the workspace, or start
//! `rkat-tui-mob` in the background and wait for its endpoint file.
//!
//! This is the one place the TUI launches a process besides the user's
//! editor and the user's `!` shell. The daemon is detached from the TUI's
//! terminal: through `setsid(1)` when it is on `PATH` (a new session with
//! no controlling terminal, so closing the terminal sends it no SIGHUP),
//! else in its own process group (`process_group(0)`: the terminal's
//! Ctrl+C and job control never reach it; `setsid(2)` itself would need an
//! `unsafe` `pre_exec`). It has stdin closed and stdout and stderr
//! appended to `<realm>/logs/rkat-tui-mob.stderr.log`, and keeps running
//! when the TUI exits. Without `setsid(1)` it stays in the terminal's
//! session: a shell that hangs up every process group of the session
//! when the terminal closes would stop it too (bash and zsh hang up only
//! their own jobs).
//!
//! `rkat-tui --acp` without `--detach` starts it here too, as an ordinary
//! child instead ([`Launch::Child`]: no `setsid`, the same process group),
//! so an editor's process tree shows the agent under it; that client stops
//! it when the editor's connection ends.
//!
//! Every start goes through [`start`] and [`wait`]: where a systemd user
//! manager is reachable the daemon's command line runs behind
//! `systemd-run --user --scope` ([`scope`]), which makes the capped scope
//! and then runs the daemon in place (the same pid, so a stop of a child
//! daemon still reaches it and ends the scope). Where the scope cannot be
//! used, or `systemd-run` fails, the daemon starts without it and the user
//! is told once.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::runner::SpawnPlan;
use super::{ClientError, scope};
use crate::cli::{Args, AttachMode};
use crate::daemon::endpoint::Endpoint;
use crate::daemon::lifecycle::START_TOKEN_ENV;

pub const DAEMON_BINARY: &str = "rkat-tui-mob";

/// How long a started daemon may take to write its endpoint file.
pub const START_TIMEOUT: Duration = Duration::from_mins(1);

/// How long the liveness probe waits for the address to accept.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// How often the endpoint file is polled while the daemon starts: a read
/// of a small file that is usually absent, so often enough that the
/// client attaches within a few milliseconds of the daemon serving (a warm
/// start serves in about 0.1 s).
pub const POLL: Duration = Duration::from_millis(10);

/// What the endpoint file says about a daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    /// No endpoint file (or one that cannot be read or parsed).
    Absent,
    /// A file whose address does not accept: the daemon died.
    Stale(Endpoint),
    /// A file whose address accepts.
    Live(Endpoint),
}

/// Read the endpoint file at `file` and probe its address.
pub async fn probe(file: &Path) -> Liveness {
    let Ok(endpoint) = Endpoint::read(file) else {
        return Liveness::Absent;
    };
    // Anything but an accepting address counts as stale here: a start
    // over a file whose daemon may still live is refused by that start's
    // own check (`endpoint::check_stale`).
    if crate::daemon::endpoint::reach(endpoint.address, PROBE_TIMEOUT).await
        == crate::daemon::endpoint::Reach::Accepts
    {
        Liveness::Live(endpoint)
    } else {
        Liveness::Stale(endpoint)
    }
}

/// Probe the places of `files` in order: the first live endpoint, else the
/// first stale one, else absent.
pub async fn probe_any(files: &[PathBuf]) -> Liveness {
    let mut found = Liveness::Absent;
    for file in files {
        match probe(file).await {
            Liveness::Live(endpoint) => return Liveness::Live(endpoint),
            Liveness::Stale(endpoint) if found == Liveness::Absent => {
                found = Liveness::Stale(endpoint);
            }
            Liveness::Stale(_) | Liveness::Absent => {}
        }
    }
    found
}

/// The daemon's arguments for waiting at `files`: with one place, the
/// daemon is told to write there (`--endpoint-file`); with the default
/// places it picks one itself, in the order the client probes them.
#[must_use]
pub fn argv_for(argv: &[OsString], files: &[PathBuf]) -> Vec<OsString> {
    match files {
        [file] => with_endpoint_file(argv, file),
        _ => argv.to_vec(),
    }
}

/// The settings flags a daemon's command line `argv` gives.
const SETTINGS_FLAGS: [&str; 3] = ["--replace", "--set", "--endpoint-def"];

/// When this run attaches to a daemon that runs already: the warning that
/// the settings flags of its daemon command line `argv` (`--replace`,
/// `--set`, `--endpoint-def`) are not that daemon's, so a list such as
/// `endpoints.<name>.models` given here does not hold there. `None` when
/// it gives none.
#[must_use]
pub fn unapplied_warning(argv: &[OsString]) -> Option<String> {
    let given: Vec<&str> = SETTINGS_FLAGS
        .into_iter()
        .filter(|flag| argv.iter().any(|arg| arg == *flag))
        .collect();
    (!given.is_empty()).then(|| {
        format!(
            "this workspace's daemon was already running, so this run's {} do not apply to it: it keeps the settings it was started with (an endpoints.<name>.models list given here does not hold); stop it (/daemon stop) and start again to apply them",
            given.join(", ")
        )
    })
}

/// What to do about the endpoint file's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Attach to this endpoint.
    Attach(Endpoint),
    /// Start the daemon and wait for its endpoint.
    Start,
    /// No daemon answers and none may be started.
    Refuse,
}

/// The start-on-demand decision.
#[must_use]
pub fn decide(liveness: Liveness, mode: AttachMode) -> Decision {
    match (liveness, mode) {
        (Liveness::Live(endpoint), _) => Decision::Attach(endpoint),
        (Liveness::Absent | Liveness::Stale(_), AttachMode::Auto) => Decision::Start,
        (Liveness::Absent | Liveness::Stale(_), AttachMode::Existing) => Decision::Refuse,
    }
}

/// The daemon binary: next to the running `rkat-tui` when it is there,
/// else `rkat-tui-mob` from `PATH`.
#[must_use]
pub fn daemon_program() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(DAEMON_BINARY)))
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from(DAEMON_BINARY))
}

/// The daemon's arguments for the TUI's `args`: every engine flag the two
/// binaries share (model, endpoints, confinement, trust, `--set`),
/// with the workspace made explicit; the UI-only ones (prompt, resume,
/// mouse, attach) are left out.
#[must_use]
pub fn daemon_argv(args: &Args, workspace: &Path) -> Vec<OsString> {
    let mut argv: Vec<OsString> = vec!["-w".into(), workspace.into()];
    let mut value = |flag: &str, v: Option<&OsString>| {
        if let Some(v) = v {
            argv.push(flag.into());
            argv.push(v.clone());
        }
    };
    let os = |s: &String| OsString::from(s);
    value("--model", args.model.as_ref().map(os).as_ref());
    value("--endpoint", args.endpoint.as_ref().map(os).as_ref());
    value(
        "--user-config-root",
        args.user_config_root.as_ref().map(OsString::from).as_ref(),
    );
    value(
        "--config-dir",
        args.config_dir.as_ref().map(OsString::from).as_ref(),
    );
    value(
        "--classifier-model",
        args.classifier_model.as_ref().map(os).as_ref(),
    );
    value("--confinement", value_name(args.confinement).as_ref());
    let repeated: [(&str, Vec<OsString>); 8] = [
        ("--set", args.set.iter().map(OsString::from).collect()),
        (
            "--replace",
            args.replace.iter().map(OsString::from).collect(),
        ),
        (
            "--mcp-server",
            args.mcp_server.iter().map(OsString::from).collect(),
        ),
        ("--allow", args.allow.iter().map(OsString::from).collect()),
        ("--deny", args.deny.iter().map(OsString::from).collect()),
        (
            "--endpoint-def",
            args.endpoint_def.iter().map(OsString::from).collect(),
        ),
        (
            "--confinement-read",
            args.confinement_read.iter().map(OsString::from).collect(),
        ),
        (
            "--confinement-write",
            args.confinement_write.iter().map(OsString::from).collect(),
        ),
    ];
    for (flag, values) in repeated {
        for v in values {
            argv.push(flag.into());
            argv.push(v);
        }
    }
    let switches = [
        (args.trust_project_builds, "--trust-project-builds"),
        (args.no_trust_project_builds, "--no-trust-project-builds"),
        (args.no_confinement, "--no-confinement"),
        (args.external_no_network, "--external-no-network"),
        (args.no_auto, "--no-auto"),
        (args.trust_project, "--trust-project"),
        (args.wait_for_mcp, "--wait-for-mcp"),
        (args.auto_compact, "--auto-compact"),
        (args.no_auto_compact, "--no-auto-compact"),
        (args.no_pricing_fetch, "--no-pricing-fetch"),
    ];
    argv.extend(
        switches
            .into_iter()
            .filter(|(given, _)| *given)
            .map(|(_, flag)| OsString::from(flag)),
    );
    argv
}

/// The command-line name clap gives `value` (a `ValueEnum`), so the
/// forwarded spelling is the one the daemon's parser reads.
fn value_name<T: clap::ValueEnum>(value: T) -> Option<OsString> {
    value
        .to_possible_value()
        .map(|possible| OsString::from(possible.get_name()))
}

/// The ids of the `rkat-tui` arguments [`daemon_argv`] does not forward:
/// the UI's own (the prompt, resuming, the mouse, the daemon) and the
/// workspace, which it makes explicit. Every other argument is forwarded;
/// `tests::every_engine_flag_reaches_the_daemon` fails for one that is not.
#[cfg(any(test, feature = "test-support"))]
pub const NOT_FORWARDED: &[&str] = &[
    "prompt",
    "resume",
    "continue_last",
    "no_mouse",
    "attach",
    "attach_token_file",
    "attach_insecure",
    "context_root",
    "list",
    "wire_remote",
    "acp",
    "detach",
    "rehome",
    "remove_state",
    "yes",
    "audit",
    "classifier_check",
];

/// `argv` with `--endpoint-file <file>`: the daemon writes its endpoint
/// where this client waits for it.
#[must_use]
pub fn with_endpoint_file(argv: &[OsString], file: &Path) -> Vec<OsString> {
    let mut argv = argv.to_vec();
    argv.push("--endpoint-file".into());
    argv.push(file.into());
    argv
}

/// Where a started daemon's stdout and stderr go.
#[must_use]
pub fn daemon_log(realm_root: &Path) -> PathBuf {
    realm_root.join("logs").join("rkat-tui-mob.stderr.log")
}

/// How a started daemon stands to the process that starts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    /// Detached (the TUI's start on demand): a session of its own through
    /// `setsid(1)`, else its own process group; it outlives its starter.
    Detached,
    /// An ordinary child (`rkat-tui --acp` without `--detach`): the same
    /// session and process group, so the process tree shows it under the
    /// editor that started this process; the starter stops it at its end.
    Child,
}

/// Start `program` with `argv` in the background (its own process group,
/// stdin closed, stdout and stderr appended to `log`) and reap it on a
/// thread when it exits. `start_token` goes to the daemon in
/// [`START_TOKEN_ENV`] (the client presenting it at attach is the owner;
/// `None`: the daemon has no owner). Returns its pid and a receiver that
/// yields how it exited if it exits ([`DaemonExit`]).
///
/// # Errors
///
/// [`ClientError::Spawn`] when the log cannot be opened or the program
/// cannot be started.
#[cfg(any(test, feature = "test-support"))]
pub fn spawn_daemon(
    program: &Path,
    argv: &[OsString],
    log: &Path,
    start_token: Option<&str>,
) -> Result<(u32, tokio::sync::oneshot::Receiver<DaemonExit>), ClientError> {
    spawn_daemon_as(program, argv, log, start_token, Launch::Detached)
}

/// [`spawn_daemon`], detached or as an ordinary child ([`Launch`]). Either
/// way its standard input is closed and its output goes to `log`, never to
/// this process's standard output (which `--acp` keeps for its protocol).
///
/// # Errors
///
/// As [`spawn_daemon`].
#[cfg(any(test, feature = "test-support"))]
pub fn spawn_daemon_as(
    program: &Path,
    argv: &[OsString],
    log: &Path,
    start_token: Option<&str>,
    launch: Launch,
) -> Result<(u32, tokio::sync::oneshot::Receiver<DaemonExit>), ClientError> {
    spawn_wrapped(program, argv, log, start_token, launch, &Wrap::default())
}

/// What a start puts in front of the daemon's command line and in its
/// environment.
#[derive(Debug, Default)]
struct Wrap {
    /// `systemd-run` and its arguments up to and including `--`
    /// ([`scope::systemd_run_args`]), for a start in a scope.
    systemd_run: Option<(PathBuf, String, Vec<String>)>,
    /// Why the daemon starts without the scope the settings ask for
    /// ([`scope::FALLBACK_ENV`]).
    fallback: Option<String>,
}

/// [`spawn_daemon_as`], in a scope or with a fallback's reason as `wrap`
/// says. The pid is the daemon's either way: `setsid` and `systemd-run
/// --scope` each run what follows in place.
fn spawn_wrapped(
    program: &Path,
    argv: &[OsString],
    log: &Path,
    start_token: Option<&str>,
    launch: Launch,
    wrap: &Wrap,
) -> Result<(u32, tokio::sync::oneshot::Receiver<DaemonExit>), ClientError> {
    let spawn_error = |source| ClientError::Spawn {
        program: program.to_path_buf(),
        source,
    };
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).map_err(spawn_error)?;
    }
    // Rotated when it is over the limit. A daemon of an earlier start may
    // still hold the old file open: the rename is safe all the same, that
    // daemon goes on writing to the renamed file (`.1`) and this start's
    // lines go to the fresh one.
    let crate::paths::OpenedLog {
        file: out,
        not_rotated,
    } = crate::paths::open_log(log).map_err(spawn_error)?;
    if let Some(err) = not_rotated {
        tracing::warn!(error = %err, log = %log.display(), "the daemon's log was not rotated: appending to it");
    }
    let err = out.try_clone().map_err(spawn_error)?;
    // What this start writes to the log begins here.
    let start = out.metadata().map_or(0, |meta| meta.len());
    // Through `setsid` a missing program would only show as `setsid`
    // exiting; refuse it here, as a direct spawn would.
    if !program_exists(program) {
        return Err(spawn_error(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such program",
        )));
    }
    let setsid = match launch {
        Launch::Detached => setsid_program(),
        Launch::Child => None,
    };
    // In a scope, `systemd-run` runs first and then the daemon in place.
    let (first, args): (&Path, Vec<OsString>) = match &wrap.systemd_run {
        Some((systemd_run, unit, properties)) => (
            systemd_run,
            scope::systemd_run_args(unit, properties, program, argv),
        ),
        None => (program, argv.to_vec()),
    };
    let mut command = match setsid {
        // `setsid` runs the daemon in place (same pid) when it is not a
        // process group leader, which a child of the TUI is not.
        Some(setsid) => {
            let mut command = std::process::Command::new(setsid);
            command.arg(first);
            command
        }
        None => {
            let mut command = std::process::Command::new(first);
            #[cfg(unix)]
            if launch == Launch::Detached {
                use std::os::unix::process::CommandExt as _;
                command.process_group(0);
            }
            command
        }
    };
    match start_token {
        Some(token) => command.env(START_TOKEN_ENV, token),
        None => command.env_remove(START_TOKEN_ENV),
    };
    match &wrap.systemd_run {
        Some((_, unit, _)) => command.env(scope::SCOPE_ENV, unit),
        None => command.env_remove(scope::SCOPE_ENV),
    };
    match &wrap.fallback {
        Some(why) => command.env(scope::FALLBACK_ENV, why),
        None => command.env_remove(scope::FALLBACK_ENV),
    };
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    let mut child = command.spawn().map_err(spawn_error)?;
    let pid = child.id();
    let (exited_tx, exited_rx) = tokio::sync::oneshot::channel();
    let log = log.to_path_buf();
    std::thread::spawn(move || {
        let status = child
            .wait()
            .map_or_else(|err| err.to_string(), |status| status.to_string());
        let said = last_words(&log, start);
        let _ = exited_tx.send(DaemonExit { status, said });
    });
    Ok((pid, exited_rx))
}

/// A daemon this client started from a [`SpawnPlan`].
#[derive(Debug)]
pub struct Started {
    /// Its pid (the daemon's, also in a scope).
    pub pid: u32,
    /// How it exited, once it does.
    pub exited: tokio::sync::oneshot::Receiver<DaemonExit>,
    /// The systemd scope it was started in (`None`: none).
    pub unit: Option<String>,
}

impl Started {
    /// `, in the systemd scope <unit>` when it has one, else nothing (for
    /// the line that says it started).
    #[must_use]
    pub fn scope_words(&self) -> String {
        self.unit
            .as_ref()
            .map_or_else(String::new, |unit| format!(", in the systemd scope {unit}"))
    }
}

/// Start the daemon `plan` describes, waiting at `files` (`launch`: detached
/// or a child): in a capped systemd scope when the plan has one
/// ([`scope::ScopePlan`]), else plainly. A scope the settings ask for that
/// cannot be used is said once through `warn`, and the daemon starts
/// without it.
///
/// # Errors
///
/// [`ClientError::Spawn`] when the daemon cannot be started at all.
pub fn start(
    plan: &SpawnPlan,
    files: &[PathBuf],
    start_token: Option<&str>,
    launch: Launch,
    warn: &mut (dyn FnMut(String) + Send),
) -> Result<Started, ClientError> {
    let argv = argv_for(&plan.argv, files);
    let plain = |fallback: Option<String>| {
        let (pid, exited) = spawn_wrapped(
            &plan.program,
            &argv,
            &plan.log,
            start_token,
            launch,
            &Wrap {
                systemd_run: None,
                fallback,
            },
        )?;
        Ok(Started {
            pid,
            exited,
            unit: None,
        })
    };
    match &plan.scope {
        scope::ScopePlan::None => plain(None),
        scope::ScopePlan::Unavailable(why) => {
            let text = scope::without_limits(why);
            tracing::warn!("{text}");
            warn(text);
            plain(Some(why.clone()))
        }
        scope::ScopePlan::Scoped {
            systemd_run,
            properties,
            unit_prefix,
        } => {
            let random =
                crate::hex::random::<4>().unwrap_or_else(|_| format!("{:08x}", std::process::id()));
            let unit = scope::unit_name(unit_prefix, &random);
            let wrap = Wrap {
                systemd_run: Some((systemd_run.clone(), unit.clone(), properties.clone())),
                fallback: None,
            };
            match spawn_wrapped(&plan.program, &argv, &plan.log, start_token, launch, &wrap) {
                Ok((pid, exited)) => Ok(Started {
                    pid,
                    exited,
                    unit: Some(unit),
                }),
                Err(err) => {
                    let why = format!("systemd-run could not be run ({err})");
                    let text = scope::without_limits(&why);
                    tracing::warn!("{text}");
                    warn(text);
                    plain(Some(why))
                }
            }
        }
    }
}

/// Wait (up to `timeout`) for the endpoint of the daemon `started` at
/// `files`. A start in a scope that ended before the daemon said anything
/// of its own is `systemd-run` failing to make the scope: the daemon is
/// started again without it (`started` then is that start), said once
/// through `warn`.
///
/// # Errors
///
/// As [`wait_for_endpoint`], and [`ClientError::Spawn`] when the start
/// without the scope fails.
pub async fn wait(
    started: &mut Started,
    plan: &SpawnPlan,
    files: &[PathBuf],
    start_token: Option<&str>,
    launch: Launch,
    timeout: Duration,
    warn: &mut (dyn FnMut(String) + Send),
) -> Result<Endpoint, ClientError> {
    let waited = wait_for_endpoint(files, timeout, &mut started.exited, &plan.log).await;
    let Err(ClientError::DaemonExited { status, said, .. }) = &waited else {
        return waited;
    };
    if started.unit.is_none() || said_by_daemon(said.as_deref()) {
        return waited;
    }
    let what = said.as_deref().map_or_else(
        || status.clone(),
        |said| said.lines().collect::<Vec<_>>().join("; "),
    );
    let why = format!("systemd-run did not start it in a scope ({what})");
    let text = scope::without_limits(&why);
    tracing::warn!("{text}");
    warn(text);
    let (pid, exited) = spawn_wrapped(
        &plan.program,
        &argv_for(&plan.argv, files),
        &plan.log,
        start_token,
        launch,
        &Wrap {
            systemd_run: None,
            fallback: Some(why),
        },
    )?;
    *started = Started {
        pid,
        exited,
        unit: None,
    };
    wait_for_endpoint(files, timeout, &mut started.exited, &plan.log).await
}

/// Whether a start's last words (`said`, [`last_words`]) are the daemon's
/// own (`rkat-tui-mob: …`): it ran, and failed by itself.
#[must_use]
pub fn said_by_daemon(said: Option<&str>) -> bool {
    let prefix = format!("{DAEMON_BINARY}: ");
    said.is_some_and(|said| said.lines().any(|line| line.starts_with(&prefix)))
}

/// How a started daemon exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonExit {
    pub status: String,
    /// The error it wrote last ([`last_words`]), if any.
    pub said: Option<String>,
}

/// Most lines of a daemon's last words.
const LAST_WORDS_LINES: usize = 3;
/// Most characters of one line of them.
const LAST_WORDS_LINE_CHARS: usize = 300;
/// How much of the log's end is read for them.
const LAST_WORDS_BYTES: u64 = 16 * 1024;

/// What the daemon wrote to `log` from byte `start` on (this start's
/// output) that says why it stopped: its own error lines
/// (`rkat-tui-mob: …`), else its last non-empty lines; at most
/// [`LAST_WORDS_LINES`] lines of at most [`LAST_WORDS_LINE_CHARS`]
/// characters, from the last [`LAST_WORDS_BYTES`] of it. `None` when it
/// wrote nothing.
#[must_use]
pub fn last_words(log: &Path, start: u64) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(log).ok()?;
    let len = file.metadata().ok()?.len();
    let from = start.max(len.saturating_sub(LAST_WORDS_BYTES));
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(LAST_WORDS_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let prefix = format!("{DAEMON_BINARY}: ");
    let own: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.starts_with(&prefix))
        .collect();
    let chosen = if own.is_empty() { lines } else { own };
    let chosen = &chosen[chosen.len().saturating_sub(LAST_WORDS_LINES)..];
    if chosen.is_empty() {
        return None;
    }
    let cut: Vec<String> = chosen
        .iter()
        .map(
            |line| match line.char_indices().nth(LAST_WORDS_LINE_CHARS) {
                Some((at, _)) => format!("{}…", &line[..at]),
                None => (*line).to_string(),
            },
        )
        .collect();
    Some(cut.join("\n"))
}

/// Whether `program` is a file, or a bare name found on `PATH`.
fn program_exists(program: &Path) -> bool {
    if program.components().count() > 1 {
        return program.is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// `setsid(1)`, when it is on `PATH` (Unix only).
#[must_use]
pub fn setsid_program() -> Option<PathBuf> {
    if !cfg!(unix) {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("setsid"))
        .find(|candidate| candidate.is_file())
}

/// Wait (up to `timeout`) for a live endpoint at one of `files`; fail early
/// when the started daemon exits (`exited`).
///
/// # Errors
///
/// [`ClientError::DaemonExited`] or [`ClientError::NeverCameUp`].
pub async fn wait_for_endpoint(
    files: &[PathBuf],
    timeout: Duration,
    exited: &mut tokio::sync::oneshot::Receiver<DaemonExit>,
    log: &Path,
) -> Result<Endpoint, ClientError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Liveness::Live(endpoint) = probe_any(files).await {
            return Ok(endpoint);
        }
        if let Ok(exit) = exited.try_recv() {
            return Err(ClientError::DaemonExited {
                status: exit.status,
                said: exit.said,
                log: log.to_path_buf(),
            });
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ClientError::NeverCameUp {
                waited: timeout,
                log: log.to_path_buf(),
            });
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use clap::Parser as _;

    fn endpoint(address: std::net::SocketAddr) -> Endpoint {
        Endpoint {
            address,
            token: "t".into(),
            pid: 1,
            workspace: None,
            started_at: None,
        }
    }

    #[tokio::test]
    async fn the_decision_follows_the_endpoint_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mob.endpoint");
        // Absent.
        assert_eq!(probe(&file).await, Liveness::Absent);
        assert_eq!(decide(Liveness::Absent, AttachMode::Auto), Decision::Start);
        assert_eq!(
            decide(Liveness::Absent, AttachMode::Existing),
            Decision::Refuse
        );
        // Unparseable: as absent (the daemon replaces it).
        std::fs::write(&file, "garbage").unwrap();
        assert_eq!(probe(&file).await, Liveness::Absent);
        // Live.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = endpoint(listener.local_addr().unwrap());
        live.write(&file).unwrap();
        assert_eq!(probe(&file).await, Liveness::Live(live.clone()));
        assert_eq!(
            decide(Liveness::Live(live.clone()), AttachMode::Existing),
            Decision::Attach(live.clone())
        );
        // Stale: nothing accepts there any more.
        drop(listener);
        assert_eq!(probe(&file).await, Liveness::Stale(live.clone()));
        assert_eq!(
            decide(Liveness::Stale(live.clone()), AttachMode::Auto),
            Decision::Start
        );
        assert_eq!(
            decide(Liveness::Stale(live.clone()), AttachMode::Existing),
            Decision::Refuse
        );
        // The places in order: a live one anywhere wins, else the first
        // stale one.
        let other = dir.path().join("fallback.endpoint");
        let both = [file.clone(), other.clone()];
        assert_eq!(probe_any(&both).await, Liveness::Stale(live.clone()));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(probe_any(&both).await, Liveness::Absent);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fallback_live = endpoint(listener.local_addr().unwrap());
        fallback_live.write(&other).unwrap();
        live.write(&file).unwrap();
        assert_eq!(probe_any(&both).await, Liveness::Live(fallback_live));
        // One place: the daemon is told; the default places: it picks.
        assert!(
            argv_for(&[], std::slice::from_ref(&file)).contains(&OsString::from("--endpoint-file"))
        );
        assert!(argv_for(&[], &both).is_empty());
    }

    #[test]
    fn the_daemon_gets_every_shared_engine_flag_and_no_ui_flag() {
        let tui = Args::try_parse_from([
            "rkat-tui",
            "--model",
            "anthropic:claude-sonnet-4-6",
            "--set",
            "auto.compact=auto",
            "--set",
            "a=1",
            "--replace",
            r#"endpoints.gateway.models=["model-a", "model-b"]"#,
            "--mcp-server",
            r#"name="search", command="/opt/wrapper/tool", args=["mcp", "search"]"#,
            "--mcp-server",
            r#"name="docs", url="http://127.0.0.1:9/mcp""#,
            "--allow",
            "shell=ls*",
            "--deny",
            "write_file",
            "--endpoint-def",
            "x=openai=http://h",
            "--confinement",
            "strict",
            "--confinement-read",
            "/r",
            "--config-dir",
            "/cfg",
            "--user-config-root",
            "/u",
            "--trust-project",
            "--no-pricing-fetch",
            "--no-auto",
            "--classifier-model",
            "claude-haiku-4-5",
            "--no-mouse",
            "-c",
            "a prompt",
        ])
        .unwrap();
        let mut argv = vec![OsString::from("rkat-tui-mob")];
        argv.extend(with_endpoint_file(
            &daemon_argv(&tui, Path::new("/ws")),
            Path::new("/state/mob.endpoint"),
        ));
        let daemon = crate::daemon::DaemonCli::try_parse_from(argv).unwrap();
        daemon.check().unwrap();
        // The daemon writes its endpoint where the client waits for it.
        assert_eq!(
            daemon.endpoint_file.as_deref(),
            Some(Path::new("/state/mob.endpoint"))
        );
        let shared = daemon.tui;
        assert_eq!(shared.context_root.as_deref(), Some(Path::new("/ws")));
        // Every engine flag survives the round trip; the UI ones do not.
        let mut expected = tui;
        expected.context_root = Some(PathBuf::from("/ws"));
        expected.prompt = None;
        expected.continue_last = false;
        expected.resume = None;
        expected.no_mouse = false;
        expected.attach = None;
        assert_eq!(format!("{shared:?}"), format!("{expected:?}"));
    }

    /// No flag silently stays behind: each argument clap knows is given
    /// alone and must come out of the daemon's parser as it went in, unless
    /// it is listed in [`NOT_FORWARDED`].
    #[test]
    fn every_engine_flag_reaches_the_daemon() {
        use clap::CommandFactory as _;
        let command = Args::command();
        let mut checked = 0;
        for arg in command.get_arguments() {
            let id = arg.get_id().as_str();
            if NOT_FORWARDED.contains(&id) || matches!(id, "help" | "version") {
                continue;
            }
            let flag = arg
                .get_long()
                .map(|long| format!("--{long}"))
                .expect("every forwarded argument has a long name");
            let mut argv = vec!["rkat-tui".to_string(), flag.clone()];
            if arg.get_action().takes_values() {
                // A value other than the default where clap lists them.
                let possible = arg.get_possible_values();
                let defaults: Vec<_> = arg.get_default_values().to_vec();
                let value = possible
                    .iter()
                    .map(|p| p.get_name().to_string())
                    .find(|name| !defaults.iter().any(|d| d == name.as_str()))
                    .unwrap_or_else(|| "/rkat-sample".to_string());
                argv.push(value);
            }
            let tui = Args::try_parse_from(&argv).unwrap_or_else(|err| panic!("{argv:?}: {err}"));
            let mut daemon = vec![OsString::from("rkat-tui-mob")];
            daemon.extend(daemon_argv(&tui, Path::new("/ws")));
            let shared = crate::daemon::DaemonCli::try_parse_from(&daemon)
                .unwrap_or_else(|err| panic!("{daemon:?}: {err}"))
                .tui;
            let mut expected = tui;
            expected.context_root = Some(PathBuf::from("/ws"));
            assert_eq!(
                format!("{shared:?}"),
                format!("{expected:?}"),
                "{flag} is not forwarded (or add it to NOT_FORWARDED)"
            );
            checked += 1;
        }
        assert!(checked > 20, "{checked}");
    }

    /// Attaching to a daemon that runs already: the settings flags this
    /// run gives are named as not applied (an allowed-models list does
    /// not hold there); a run with none is told nothing.
    #[test]
    fn a_running_daemon_is_said_to_keep_its_own_settings() {
        let tui = Args::try_parse_from([
            "rkat-tui",
            "--replace",
            r#"endpoints.gateway.models=["model-a"]"#,
            "--endpoint-def",
            "gateway=openai=https://llm.example.net,key_env=GATEWAY_KEY",
        ])
        .unwrap();
        let text = unapplied_warning(&daemon_argv(&tui, Path::new("/ws"))).unwrap();
        assert!(
            text.contains("--replace, --endpoint-def do not apply")
                && text.contains("endpoints.<name>.models"),
            "{text}"
        );
        let plain = Args::try_parse_from(["rkat-tui", "--model", "x"]).unwrap();
        assert_eq!(
            unapplied_warning(&daemon_argv(&plain, Path::new("/ws"))),
            None
        );
    }

    #[test]
    fn the_daemon_binary_is_found_next_to_the_tui_or_on_the_path() {
        let program = daemon_program();
        assert!(program.ends_with(DAEMON_BINARY), "{}", program.display());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_started_daemon_leaves_the_terminals_session_when_setsid_exists() {
        let dir = tempfile::tempdir().unwrap();
        let log = daemon_log(dir.path());
        let (pid, mut exited) = spawn_daemon(
            Path::new("/bin/sh"),
            &["-c".into(), "exec sleep 5".into()],
            &log,
            None,
        )
        .unwrap();
        // Once `setsid` has run (it execs the program in place).
        for _ in 0..200 {
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            if comm.trim() == "sleep" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // /proc/<pid>/stat: pid (comm) state ppid pgrp session …
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let fields: Vec<&str> = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .collect();
        let (pgrp, session) = (fields[2], fields[3]);
        let ours = std::fs::read_to_string("/proc/self/stat").unwrap();
        let ours: Vec<&str> = ours
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .collect();
        assert_ne!(pgrp, ours[2], "the daemon is in its own process group");
        if setsid_program().is_some() {
            assert_eq!(
                session,
                pid.to_string(),
                "setsid made it a session leader in place"
            );
            assert_ne!(session, ours[3]);
        } else {
            eprintln!("SKIPPED: no setsid on PATH; the daemon only has its own process group");
        }
        assert!(exited.try_recv().is_err(), "still running");
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
            nix::sys::signal::Signal::SIGTERM,
        );
    }

    /// A daemon started as a child stays in this process's session and
    /// process group (an editor's tree shows it under `rkat-tui --acp`).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_child_daemon_stays_in_the_starters_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let log = daemon_log(dir.path());
        let (pid, mut exited) = spawn_daemon_as(
            Path::new("/bin/sh"),
            &["-c".into(), "exec sleep 5".into()],
            &log,
            None,
            Launch::Child,
        )
        .unwrap();
        let fields = |stat: &str| -> Vec<String> {
            stat.rsplit_once(')')
                .unwrap()
                .1
                .split_whitespace()
                .map(str::to_string)
                .collect()
        };
        let theirs = fields(&std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap());
        let ours = fields(&std::fs::read_to_string("/proc/self/stat").unwrap());
        // ppid, process group and session: this process's.
        assert_eq!(theirs[1], std::process::id().to_string());
        assert_eq!(theirs[2], ours[2], "the same process group");
        assert_eq!(theirs[3], ours[3], "the same session");
        assert!(exited.try_recv().is_err(), "still running");
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
            nix::sys::signal::Signal::SIGTERM,
        );
        let exit = tokio::time::timeout(Duration::from_secs(10), exited)
            .await
            .unwrap()
            .unwrap();
        assert!(exit.status.contains("signal"), "{exit:?}");
    }

    /// The start token reaches the daemon in its environment, and a
    /// restart (no token) does not inherit one from this process.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_start_token_is_handed_over_in_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let log = daemon_log(dir.path());
        let script = format!("echo \"token=${{{START_TOKEN_ENV}:-none}}\"");
        for (token, expected) in [(Some("abc"), "token=abc"), (None, "token=none")] {
            let _ = std::fs::remove_file(&log);
            let (_, exited) = spawn_daemon(
                Path::new("/bin/sh"),
                &["-c".into(), script.clone().into()],
                &log,
                token,
            )
            .unwrap();
            exited.await.unwrap();
            let out = std::fs::read_to_string(&log).unwrap();
            assert_eq!(out.trim(), expected);
        }
    }

    /// The wait for a starting daemon finds its endpoint within one short
    /// poll of the file appearing (here 110 ms in: found at 120 ms, where a
    /// 100 ms poll found it at 200 ms).
    #[tokio::test(start_paused = true)]
    async fn the_wait_finds_the_endpoint_soon_after_it_appears() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mob.endpoint");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live = endpoint(listener.local_addr().unwrap());
        let (_exit_tx, mut exited) = tokio::sync::oneshot::channel::<DaemonExit>();
        let started = tokio::time::Instant::now();
        let writer = {
            let (file, live) = (file.clone(), live.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(110)).await;
                live.write(&file).unwrap();
            })
        };
        let found = wait_for_endpoint(
            std::slice::from_ref(&file),
            Duration::from_secs(10),
            &mut exited,
            &dir.path().join("log"),
        )
        .await
        .unwrap();
        let waited = started.elapsed();
        writer.await.unwrap();
        assert_eq!(found, live);
        assert!(
            waited >= Duration::from_millis(110) && waited <= Duration::from_millis(130),
            "{waited:?}"
        );
        drop(listener);
    }

    #[tokio::test]
    async fn a_daemon_that_exits_is_reported_with_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = daemon_log(dir.path());
        let (_, mut exited) = spawn_daemon(
            Path::new("/bin/sh"),
            &["-c".into(), "exit 1".into()],
            &log,
            None,
        )
        .unwrap();
        let waited = wait_for_endpoint(
            &[dir.path().join("mob.endpoint")],
            Duration::from_secs(10),
            &mut exited,
            &log,
        )
        .await;
        assert!(
            matches!(&waited, Err(ClientError::DaemonExited { log: at, .. }) if at == &log),
            "{waited:?}"
        );
        assert!(log.exists());
        assert!(matches!(
            spawn_daemon(Path::new("/nonexistent/rkat-tui-mob"), &[], &log, None),
            Err(ClientError::Spawn { .. })
        ));
    }

    /// A daemon that exits before serving is reported with what it said
    /// last, bounded, from this start's output only: an older run's lines
    /// in the same log are not shown.
    #[tokio::test]
    async fn a_daemon_that_exits_is_reported_with_its_last_words() {
        let dir = tempfile::tempdir().unwrap();
        let log = daemon_log(dir.path());
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "rkat-tui-mob: an older run's error\n").unwrap();
        let script = format!(
            "echo 'INFO starting'; echo 'rkat-tui-mob: create endpoint directory /x: Read-only file system' >&2; echo '{}' >&2; exit 3",
            "y".repeat(1000)
        );
        let (_, mut exited) = spawn_daemon(
            Path::new("/bin/sh"),
            &["-c".into(), script.into()],
            &log,
            None,
        )
        .unwrap();
        let waited = wait_for_endpoint(
            &[dir.path().join("mob.endpoint")],
            Duration::from_secs(10),
            &mut exited,
            &log,
        )
        .await;
        let Err(err @ ClientError::DaemonExited { .. }) = waited else {
            panic!("{waited:?}");
        };
        let text = err.to_string();
        assert!(
            text.contains("rkat-tui-mob: create endpoint directory /x: Read-only file system"),
            "{text}"
        );
        assert!(
            !text.contains("older run") && !text.contains("INFO starting"),
            "{text}"
        );
        // Nothing of its own: the last lines it wrote, each cut.
        let quiet = dir.path().join("quiet.log");
        std::fs::write(&quiet, format!("a\n\nb\nc\nd {}\n", "z".repeat(1000))).unwrap();
        let said = last_words(&quiet, 2).unwrap();
        assert_eq!(said.lines().count(), 3, "{said}");
        assert!(
            said.starts_with("b\nc\nd ") && said.ends_with('…'),
            "{said}"
        );
        assert_eq!(last_words(&quiet, 10_000), None);
    }

    /// A `systemd-run` stand-in that writes its arguments to `args` and
    /// runs what follows `--` in place, as `systemd-run --scope` does
    /// once it made the scope (`fail`: says what a refused scope says and
    /// exits 1 instead).
    #[cfg(unix)]
    fn fake_systemd_run(dir: &Path, fail: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let program = dir.join("systemd-run");
        let body = if fail {
            "echo 'Failed to start transient scope unit: Access denied' >&2\nexit 1\n".to_string()
        } else {
            format!(
                "echo \"$@\" > '{}'\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
                dir.join("args").display()
            )
        };
        std::fs::write(&program, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    /// A plan whose "daemon" is `script` under `/bin/sh`, started with
    /// `scope`.
    fn sh_plan(dir: &Path, script: &str, scope: scope::ScopePlan) -> SpawnPlan {
        SpawnPlan {
            program: PathBuf::from("/bin/sh"),
            argv: vec!["-c".into(), script.into()],
            log: daemon_log(dir),
            scope,
        }
    }

    fn scoped(systemd_run: PathBuf) -> scope::ScopePlan {
        scope::ScopePlan::Scoped {
            systemd_run,
            properties: vec!["MemoryMax=1073741824".into(), "CPUWeight=20".into()],
            unit_prefix: "rkat-tui-test".into(),
        }
    }

    /// In a scope the daemon's command line runs behind `systemd-run`,
    /// which runs it in place: the pid this client holds is the daemon's,
    /// it is told its unit, and stopping a child daemon (`--acp`) stops it
    /// and is seen as its exit, so the scope ends with it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_scoped_start_runs_the_daemon_in_place_and_a_stop_reaches_it() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("daemon");
        let script = format!(
            "echo \"$$ $RKAT_TUI_SCOPE\" > '{}'; exec sleep 30",
            marker.display()
        );
        let plan = sh_plan(
            dir.path(),
            &script,
            scoped(fake_systemd_run(dir.path(), false)),
        );
        let mut warned = Vec::new();
        let started = start(&plan, &[], None, Launch::Child, &mut |text| {
            warned.push(text);
        })
        .unwrap();
        assert!(warned.is_empty(), "{warned:?}");
        let unit = started.unit.clone().unwrap();
        assert!(unit.starts_with("rkat-tui-test-"), "{unit}");
        assert!(started.scope_words().contains(&unit));
        for _ in 0..500 {
            if std::fs::read_to_string(&marker).is_ok_and(|text| text.ends_with('\n')) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let said = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(said.trim(), format!("{} {unit}", started.pid));
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(
            args.starts_with(&format!(
                "--user --scope --collect --quiet --unit={unit} -p MemoryMax=1073741824 -p CPUWeight=20 -- /bin/sh -c"
            )),
            "{args}"
        );
        crate::acp::daemon::signal(started.pid, false);
        let exit = tokio::time::timeout(Duration::from_secs(10), started.exited)
            .await
            .unwrap()
            .unwrap();
        assert!(exit.status.contains("signal"), "{exit:?}");
    }

    /// `systemd-run` refusing the scope: the daemon starts again without
    /// it, told why, and the user is warned once. A scope the host cannot
    /// give: warned once, started plainly. A daemon that fails by itself in
    /// its scope is not started again.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn without_a_scope_the_daemon_still_starts_and_the_user_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mob.endpoint");
        let marker = dir.path().join("daemon");
        // The "daemon" says it runs; this test then writes its endpoint.
        let script = format!(
            "echo \"fallback=$RKAT_TUI_SCOPE_FALLBACK scope=${{RKAT_TUI_SCOPE:-none}}\" > '{}'; exec sleep 30",
            marker.display()
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live = endpoint(listener.local_addr().unwrap());
        for plan in [
            sh_plan(
                dir.path(),
                &script,
                scoped(fake_systemd_run(dir.path(), true)),
            ),
            sh_plan(
                dir.path(),
                &script,
                scope::ScopePlan::Unavailable("systemd-run is not on PATH".into()),
            ),
        ] {
            let _ = std::fs::remove_file(&marker);
            let _ = std::fs::remove_file(&file);
            let writer = {
                let (marker, file, live) = (marker.clone(), file.clone(), live.clone());
                tokio::spawn(async move {
                    while !std::fs::read_to_string(&marker).is_ok_and(|text| text.ends_with('\n')) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    live.write(&file).unwrap();
                })
            };
            let mut warned = Vec::new();
            let mut warn = |text: String| warned.push(text);
            let files = [file.clone()];
            let mut started = start(&plan, &files, None, Launch::Child, &mut warn).unwrap();
            let found = wait(
                &mut started,
                &plan,
                &files,
                None,
                Launch::Child,
                Duration::from_secs(20),
                &mut warn,
            )
            .await
            .unwrap();
            writer.await.unwrap();
            assert_eq!(found, live);
            assert_eq!(started.unit, None);
            assert_eq!(warned.len(), 1, "{warned:?}");
            let said = std::fs::read_to_string(&marker).unwrap();
            if matches!(plan.scope, scope::ScopePlan::Scoped { .. }) {
                assert!(
                    warned[0].contains("systemd-run did not start it in a scope (Failed to start transient scope unit: Access denied)"),
                    "{warned:?}"
                );
                assert!(
                    said.starts_with("fallback=systemd-run did not start it"),
                    "{said}"
                );
            } else {
                assert!(
                    warned[0].contains("systemd-run is not on PATH"),
                    "{warned:?}"
                );
                assert!(
                    said.starts_with("fallback=systemd-run is not on PATH"),
                    "{said}"
                );
            }
            assert!(said.trim_end().ends_with("scope=none"), "{said}");
            crate::acp::daemon::signal(started.pid, false);
            let _ = tokio::time::timeout(Duration::from_secs(10), started.exited).await;
        }
        // The daemon's own failure in its scope is reported, not retried.
        let failing = sh_plan(
            dir.path(),
            "echo 'rkat-tui-mob: the realm is locked' >&2; exit 1",
            scoped(fake_systemd_run(dir.path(), false)),
        );
        let mut warned = Vec::new();
        let mut warn = |text: String| warned.push(text);
        let files = [dir.path().join("never.endpoint")];
        let mut started = start(&failing, &files, None, Launch::Child, &mut warn).unwrap();
        let waited = wait(
            &mut started,
            &failing,
            &files,
            None,
            Launch::Child,
            Duration::from_secs(20),
            &mut warn,
        )
        .await;
        assert!(
            matches!(&waited, Err(ClientError::DaemonExited { said: Some(said), .. }) if said.contains("the realm is locked")),
            "{waited:?}"
        );
        assert!(warned.is_empty(), "{warned:?}");
        assert!(started.unit.is_some());
        assert!(said_by_daemon(Some("rkat-tui-mob: x")));
        assert!(!said_by_daemon(Some(
            "Failed to start transient scope unit"
        )));
        assert!(!said_by_daemon(None));
    }
}
