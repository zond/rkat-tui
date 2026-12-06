//! The kernel's memory kills, noticed by the daemon.
//!
//! When the kernel kills a command for memory, the agent reads a bare
//! `Killed` or exit 137 and the user nothing. The engine lets a host
//! neither wrap nor append to the shell tool's result
//! (lukacf/meerkat#3108), so the daemon watches the kill counter itself:
//!
//! - **Which counter.** A daemon in the systemd scope the client started
//!   ([`crate::client::scope::SCOPE_ENV`]) whose own cgroup holds a
//!   memory limit reads its cgroup's `memory.events` (`oom_kill`, and
//!   `oom_group_kill` where the kernel has it: the cgroup's and its
//!   descendants' kills, so every command the agents start). Without a
//!   limit of ours it reads the machine's `/proc/vmstat` (`oom_kill`):
//!   any process of the machine, so its words say "likely". Linux only;
//!   elsewhere nothing is watched ([`Counter::at_start`]).
//! - **How.** A bounded poll every [`EVERY`] (no new dependency, no
//!   `unsafe`), off the daemon's start ([`watch`]). A file that is missing,
//!   unreadable or without the counter ends the watch quietly with one
//!   line in the log.
//! - **What is told.** When the counter rose since the last look, every
//!   live agent's clients get one warning ([`Counter::notice`]), and every
//!   agent and helper with a run open then gets one note, steered into its
//!   run (it reads it at its next boundary, [`super::agents::steer_member`]),
//!   [`Counter::note`]. An agent with no open run gets no note. Kills
//!   within [`WINDOW`] of the last one told are one notice and one note
//!   ([`Kills::look`]).
//!
//! The rig's in-process daemons watch nothing unless a test hands them a
//! counter of its own ([`super::DaemonOptions::with_oom_watch`]).

use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::time::Duration;

use crate::config::limits::show_size;

/// How often the counter is read.
pub const EVERY: Duration = Duration::from_secs(2);

/// Kills within this long of the last one told are told with it.
pub const WINDOW: Duration = Duration::from_secs(30);

/// The opening of the note when the kill was at the scope's limit.
pub const LIMIT_NOTE_OPENING: &str = "[rkat-tui] A process was killed at the memory limit";

/// The opening of the note when the kill was the machine's.
pub const MACHINE_NOTE_OPENING: &str =
    "[rkat-tui] The kernel's out-of-memory killer ended a process";

/// The line a stored conversation shows in a note's place.
pub const NOTE_LABEL: &str = "a process was killed for want of memory: the agent was told";

/// The kill counter the daemon watches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Counter {
    /// The daemon's own cgroup, limited to `limit` bytes: its
    /// `memory.events`.
    Cgroup {
        /// The cgroup's `memory.events`.
        events: PathBuf,
        /// Its `memory.max`, in bytes.
        limit: u64,
    },
    /// No limit of ours: the machine's `/proc/vmstat`.
    Machine {
        /// The file (`/proc/vmstat`).
        vmstat: PathBuf,
    },
}

/// The sum of the `oom_kill` and `oom_group_kill` lines of a cgroup's
/// `memory.events` text (`None`: no `oom_kill` line).
#[must_use]
pub fn events_kills(text: &str) -> Option<u64> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (name, value) = line.split_once(char::is_whitespace)?;
            (name == key).then(|| value.trim().parse::<u64>().ok())?
        })
    };
    let kills = value("oom_kill")?;
    Some(kills.saturating_add(value("oom_group_kill").unwrap_or(0)))
}

/// The `oom_kill` line of a `/proc/vmstat` text (`None`: none).
#[must_use]
pub fn vmstat_kills(text: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == "oom_kill").then(|| value.trim().parse::<u64>().ok())?
    })
}

impl Counter {
    /// The counter of this daemon at its start (`None`: not Linux).
    #[must_use]
    pub fn at_start() -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let scoped = std::env::var(crate::client::scope::SCOPE_ENV)
            .ok()
            .is_some_and(|unit| !unit.is_empty());
        let limited = scoped
            .then(super::limits::own_cgroup_dir)
            .flatten()
            .and_then(|dir| {
                let held = std::fs::read_to_string(dir.join("memory.max")).ok();
                match super::limits::cgroup_value(held.as_deref()) {
                    super::limits::CgroupValue::Value(limit) => Some(Self::Cgroup {
                        events: dir.join("memory.events"),
                        limit,
                    }),
                    _ => None,
                }
            });
        Some(limited.unwrap_or_else(|| Self::Machine {
            vmstat: PathBuf::from("/proc/vmstat"),
        }))
    }

    /// The file it reads.
    #[must_use]
    pub fn file(&self) -> &Path {
        match self {
            Self::Cgroup { events, .. } => events,
            Self::Machine { vmstat } => vmstat,
        }
    }

    /// The kills its file's `text` counts.
    #[must_use]
    pub fn kills(&self, text: &str) -> Option<u64> {
        match self {
            Self::Cgroup { .. } => events_kills(text),
            Self::Machine { .. } => vmstat_kills(text),
        }
    }

    /// What the agents' clients are told of a kill.
    #[must_use]
    pub fn notice(&self) -> String {
        match self {
            Self::Cgroup { limit, .. } => format!(
                "a process of the agents was killed at the memory limit (`limits.memory` = {}): a command that ended with `Killed` or exit 137 ran out of memory. Raise `limits.memory` in your tui.toml, or have the agent use less parallelism",
                show_size(*limit)
            ),
            Self::Machine { .. } => "the kernel's out-of-memory killer ended a process on this machine; if an agent's command just ended with `Killed` or exit 137, that was likely it".to_string(),
        }
    }

    /// The note an agent with a run open is steered.
    #[must_use]
    pub fn note(&self) -> String {
        match self {
            Self::Cgroup { limit, .. } => format!(
                "{LIMIT_NOTE_OPENING} (`limits.memory` = {}) while you worked. If a command of yours ended with `Killed` or exit 137, it ran out of memory: run it with less parallelism (`-j2`, `--test-threads=2`), build or test one part at a time, or tell the user that `limits.memory` needs raising. Do not just run it again unchanged.",
                show_size(*limit)
            ),
            Self::Machine { .. } => format!(
                "{MACHINE_NOTE_OPENING} on this machine while you worked. If a command of yours ended with `Killed` or exit 137, it likely ran out of memory: run it with less parallelism (`-j2`, `--test-threads=2`), build or test one part at a time, or tell the user the machine is short of memory. Do not just run it again unchanged."
            ),
        }
    }
}

/// The counter as last read, and when a kill was last told.
#[derive(Debug, Default)]
pub struct Kills {
    last: Option<u64>,
    told: Option<tokio::time::Instant>,
}

impl Kills {
    /// The counter reads `count` at `now`: whether a kill is to be told
    /// (it rose since the last look and no kill was told within
    /// [`WINDOW`]). The first look only sets where counting starts.
    pub fn look(&mut self, count: u64, now: tokio::time::Instant) -> bool {
        let rose = self.last.is_some_and(|last| count > last);
        self.last = Some(count);
        if !rose
            || self
                .told
                .is_some_and(|told| now.saturating_duration_since(told) < WINDOW)
        {
            return false;
        }
        self.told = Some(now);
        true
    }
}

/// How the daemon watches: the counter and how often it is read.
#[derive(Debug, Clone)]
pub struct Watch {
    /// The counter read.
    pub counter: Counter,
    /// How often ([`EVERY`]).
    pub every: Duration,
}

/// Read `watch`'s counter now and every `every` until the daemon (its
/// live agents, `agents`) is gone or the file stops reading; each kill
/// is told (the module docs).
pub fn watch(agents: Weak<super::agents::Agents>, watch: Watch) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Watch { counter, every } = watch;
        tracing::info!(file = %counter.file().display(), "watching the kernel's memory kills");
        let mut kills = Kills::default();
        loop {
            let read = tokio::fs::read_to_string(counter.file()).await;
            let count = match &read {
                Ok(text) => counter.kills(text),
                Err(_) => None,
            };
            let Some(count) = count else {
                tracing::info!(
                    file = %counter.file().display(),
                    error = read.err().map(|err| err.to_string()),
                    "the memory kills are not watched any more: the file does not read or holds no kill counter"
                );
                return;
            };
            if kills.look(count, tokio::time::Instant::now()) {
                let Some(live) = agents.upgrade() else {
                    return;
                };
                tell(&live, &counter).await;
            }
            if agents.strong_count() == 0 {
                return;
            }
            tokio::time::sleep(every).await;
        }
    })
}

/// Tell every live agent's clients of a kill, and every agent and helper
/// with a run open its note.
async fn tell(live: &super::agents::Agents, counter: &Counter) {
    let core = live.core();
    let notice = counter.notice();
    tracing::warn!("{notice}");
    if let Some(audit) = &core.audit {
        audit.write(&super::audit::Line::event("memory_kill", notice.clone()));
    }
    let names = live.names();
    core.decisions
        .notice_every_agent(names.clone(), true, &notice);
    let note = counter.note();
    for name in names.into_iter().filter(|name| core.activity.running(name)) {
        if let Err(err) = super::agents::steer_agent(core, &name, note.clone()).await {
            tracing::warn!(agent = %name, error = %err, "the agent was not told of the memory kill");
        }
    }
    for helper in core.registry.running() {
        if let Err(err) =
            super::agents::steer_member(core, &helper.mob, helper.member.clone(), note.clone())
                .await
        {
            tracing::warn!(%helper, error = %err, "the helper was not told of the memory kill");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    /// The counters read from the kernel's own text; a file without one
    /// reads as none.
    #[test]
    fn the_kill_counters_read() {
        let events = "low 0\nhigh 12\nmax 3\noom 2\noom_kill 2\noom_group_kill 1\n";
        assert_eq!(events_kills(events), Some(3));
        assert_eq!(events_kills("low 0\noom 0\noom_kill 0\n"), Some(0));
        // `oom_kill` is not `oom` and not `oom_group_kill` alone.
        assert_eq!(events_kills("oom 4\noom_group_kill 1\n"), None);
        assert_eq!(events_kills(""), None);
        let vmstat = "nr_free_pages 1234\noom_kill 7\nnuma_hit 9\n";
        assert_eq!(vmstat_kills(vmstat), Some(7));
        assert_eq!(vmstat_kills("nr_free_pages 1\n"), None);
        assert_eq!(vmstat_kills("oom_kill x\n"), None);
        let cgroup = Counter::Cgroup {
            events: PathBuf::from("/c/memory.events"),
            limit: 2 * GIB,
        };
        assert_eq!(cgroup.kills(events), Some(3));
        assert_eq!(cgroup.file(), Path::new("/c/memory.events"));
        let machine = Counter::Machine {
            vmstat: PathBuf::from("/proc/vmstat"),
        };
        assert_eq!(machine.kills(vmstat), Some(7));
    }

    /// The first look only sets the start; a rise is told, more rises
    /// within the window are not, one after it is; a counter that went
    /// down (a new cgroup) tells nothing and counts from there.
    #[tokio::test(start_paused = true)]
    async fn a_rise_is_told_once_per_window() {
        let mut kills = Kills::default();
        let start = tokio::time::Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        assert!(!kills.look(5, at(0)), "the first look");
        assert!(!kills.look(5, at(2)));
        assert!(kills.look(6, at(4)));
        assert!(!kills.look(8, at(10)), "within the window");
        assert!(!kills.look(9, at(33)), "within the window still");
        assert!(!kills.look(9, at(40)), "no rise");
        assert!(kills.look(10, at(40)), "a rise after the window");
        assert!(!kills.look(1, at(80)), "down: a new count");
        assert!(kills.look(2, at(82)));
    }

    /// The words name the limit in the scope, and only "likely" for the
    /// machine; the notes read back as the harness's.
    #[test]
    fn the_words_name_the_limit_or_say_likely() {
        let cgroup = Counter::Cgroup {
            events: PathBuf::from("/c/memory.events"),
            limit: 15_600 * (GIB / 1000),
        };
        let notice = cgroup.notice();
        assert!(
            notice.starts_with(
                "a process of the agents was killed at the memory limit (`limits.memory` = 15."
            ) && notice.contains("Raise `limits.memory`"),
            "{notice}"
        );
        let note = cgroup.note();
        assert!(note.starts_with(LIMIT_NOTE_OPENING), "{note}");
        assert!(
            note.contains("Do not just run it again unchanged."),
            "{note}"
        );
        let machine = Counter::Machine {
            vmstat: PathBuf::from("/proc/vmstat"),
        };
        assert!(machine.notice().contains("likely"));
        assert!(machine.note().contains("likely ran out of memory"));
        for note in [cgroup.note(), machine.note()] {
            assert_eq!(
                crate::daemon::composed::composed_input(&note),
                Some(NOTE_LABEL)
            );
        }
    }
}
