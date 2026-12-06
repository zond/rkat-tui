//! The capped scope the client starts the daemon in: where a systemd user
//! manager is reachable, the daemon (and so everything it starts, the
//! agents' commands among them) runs in a transient user scope that holds
//! `limits.memory`, `limits.cpu_weight`, `limits.cpu_quota` and
//! `limits.tasks` ([`crate::config::limits`]).
//!
//! The scope is made by `systemd-run --user --scope`, put in front of the
//! daemon's own command line ([`super::launch`]): it registers the scope,
//! moves itself into it and then executes the daemon in place, so the pid
//! the client started is the daemon's, as without it (a stop of a child
//! daemon still reaches it, and the scope ends with it: `--collect`).
//! `OOMScoreAdjust=` is refused for a scope, so the out-of-memory order is
//! the daemon's own ([`crate::daemon::limits`]).
//!
//! Whether the scope can be used is decided from facts about this host
//! ([`Facts`], [`decide`]): cgroup v2, `systemd-run` on `PATH`, and the user
//! manager's private socket. Where it cannot, or `systemd-run` fails to
//! start the daemon, the daemon is started without it and the user is told
//! once ([`without_limits`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::limits::Limits;

/// The variable a daemon started in a scope finds its unit's name in: it
/// then checks that the limits it was started with took effect
/// ([`crate::daemon::limits`]).
pub const SCOPE_ENV: &str = "RKAT_TUI_SCOPE";

/// The variable a daemon started without the scope the settings ask for
/// finds why in (for its log).
pub const FALLBACK_ENV: &str = "RKAT_TUI_SCOPE_FALLBACK";

/// The scope units' names begin so (`systemctl --user list-units
/// 'rkat-tui-*'` lists them).
pub const UNIT_PREFIX: &str = "rkat-tui-";

/// What this host offers for a scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// A Linux host (elsewhere there is no scope and no warning).
    pub linux: bool,
    /// cgroup v2 is mounted at `/sys/fs/cgroup`.
    pub cgroup2: bool,
    /// `systemd-run`, when it is on `PATH`.
    pub systemd_run: Option<PathBuf>,
    /// The user manager's private socket, `$XDG_RUNTIME_DIR/systemd/private`,
    /// exists.
    pub user_manager: bool,
    /// The machine's memory, in bytes (`/proc/meminfo`).
    pub total_memory: Option<u64>,
}

impl Facts {
    /// The facts of this host.
    #[must_use]
    pub fn of_this_host() -> Self {
        Self::with(
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        )
    }

    /// The facts of this host with `path` as `PATH` and `runtime_dir` as
    /// `XDG_RUNTIME_DIR`.
    #[must_use]
    pub fn with(path: Option<&std::ffi::OsStr>, runtime_dir: Option<&std::ffi::OsStr>) -> Self {
        let runtime = runtime_dir.filter(|dir| !dir.is_empty()).map(PathBuf::from);
        Self {
            linux: cfg!(target_os = "linux"),
            cgroup2: Path::new("/sys/fs/cgroup/cgroup.controllers").is_file(),
            systemd_run: path.and_then(|path| {
                std::env::split_paths(path)
                    .map(|dir| dir.join("systemd-run"))
                    .find(|candidate| candidate.is_file())
            }),
            user_manager: runtime.is_some_and(|dir| dir.join("systemd").join("private").exists()),
            total_memory: crate::config::limits::total_memory(),
        }
    }
}

/// How the client starts the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopePlan {
    /// Without a scope, and nothing to say: `limits.scope` is off, every
    /// limit of the scope is off, or this is not Linux.
    None,
    /// Without a scope although the settings ask for one: why not.
    Unavailable(String),
    /// In a scope made by `systemd_run`.
    Scoped {
        /// `systemd-run`.
        systemd_run: PathBuf,
        /// Its `-p` properties (`MemoryMax=…`).
        properties: Vec<String>,
        /// The scope's name begins so (the workspace's).
        unit_prefix: String,
    },
}

/// The plan for `limits` on a host of `facts`, for the workspace whose
/// realm is `realm_id`.
#[must_use]
pub fn decide(limits: &Limits, facts: &Facts, realm_id: &str) -> ScopePlan {
    if !facts.linux || !limits.scope || !limits.any_scoped() {
        return ScopePlan::None;
    }
    if !facts.cgroup2 {
        return ScopePlan::Unavailable("cgroup v2 is not mounted at /sys/fs/cgroup".to_string());
    }
    let Some(systemd_run) = &facts.systemd_run else {
        return ScopePlan::Unavailable("systemd-run is not on PATH".to_string());
    };
    if !facts.user_manager {
        return ScopePlan::Unavailable(
            "no systemd user manager is reachable ($XDG_RUNTIME_DIR/systemd/private is missing, as in many containers and outer sandboxes)".to_string(),
        );
    }
    let key: String = realm_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    ScopePlan::Scoped {
        systemd_run: systemd_run.clone(),
        properties: properties(limits, facts.total_memory),
        unit_prefix: format!("{UNIT_PREFIX}{key}"),
    }
}

/// The plan for the layers' limits on this host.
#[must_use]
pub fn plan_for(layers: &crate::config::registry::Layers, realm_id: &str) -> ScopePlan {
    decide(&Limits::in_force(layers), &Facts::of_this_host(), realm_id)
}

/// The scope's properties for `limits` on a machine of `total` bytes of
/// memory: `MemoryMax` with `MemoryHigh` at 90% of it (the kernel slows
/// the scope down and reclaims there, before it kills at the max) and
/// `MemorySwapMax=0` (a scope at its limit is stopped, not left to push
/// the machine into swap), `CPUWeight`, `CPUQuota`, `TasksMax`.
#[must_use]
pub fn properties(limits: &Limits, total: Option<u64>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(memory) = limits.memory {
        match (memory.bytes(total), memory) {
            (Some(max), _) => {
                out.push(format!("MemoryMax={max}"));
                out.push(format!("MemoryHigh={}", max / 10 * 9 / 4096 * 4096));
            }
            // A share where the machine's memory is unknown: systemd takes
            // the share itself.
            (None, crate::config::limits::Memory::Share(share)) => {
                out.push(format!("MemoryMax={share}%"));
                out.push(format!("MemoryHigh={}%", (share * 9 / 10).max(1)));
            }
            (None, crate::config::limits::Memory::Bytes(_)) => {}
        }
        out.push("MemorySwapMax=0".to_string());
    }
    if let Some(weight) = limits.cpu_weight {
        out.push(format!("CPUWeight={weight}"));
    }
    if let Some(quota) = limits.cpu_quota {
        out.push(format!("CPUQuota={quota}%"));
    }
    if let Some(tasks) = limits.tasks {
        out.push(format!("TasksMax={tasks}"));
    }
    out
}

/// A unit name for one start: the plan's prefix and `random`.
#[must_use]
pub fn unit_name(prefix: &str, random: &str) -> String {
    format!("{prefix}-{random}")
}

/// `systemd-run`'s arguments that run `program` with `args` in the scope
/// `unit` with `properties`.
#[must_use]
pub fn systemd_run_args(
    unit: &str,
    properties: &[String],
    program: &Path,
    args: &[OsString],
) -> Vec<OsString> {
    let mut out: Vec<OsString> = vec![
        "--user".into(),
        "--scope".into(),
        "--collect".into(),
        "--quiet".into(),
        format!("--unit={unit}").into(),
    ];
    for property in properties {
        out.push("-p".into());
        out.push(property.into());
    }
    out.push("--".into());
    out.push(program.into());
    out.extend(args.iter().cloned());
    out
}

/// The one warning line when the daemon starts without the scope the
/// settings ask for, because `why`.
#[must_use]
pub fn without_limits(why: &str) -> String {
    format!(
        "the daemon and the agents' commands run without limits.memory, limits.cpu_weight, limits.cpu_quota and limits.tasks: {why}; limits.oom_score_adj still applies. `limits.scope = false` in your tui.toml starts without the scope and without this warning"
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::limits::{Limits, Memory};
    use crate::config::registry::{Layers, put};

    const GIB: u64 = 1 << 30;

    fn able() -> Facts {
        Facts {
            linux: true,
            cgroup2: true,
            systemd_run: Some(PathBuf::from("/usr/bin/systemd-run")),
            user_manager: true,
            total_memory: Some(32 * GIB),
        }
    }

    fn defaults() -> Limits {
        Limits::in_force(&Layers::default())
    }

    /// The scope is used only where every fact holds; each missing one is
    /// said; `limits.scope = off`, every scope limit off, or not Linux:
    /// no scope and nothing to say.
    #[test]
    fn the_scope_is_decided_from_the_hosts_facts() {
        let limits = defaults();
        let ScopePlan::Scoped {
            systemd_run,
            unit_prefix,
            ..
        } = decide(&limits, &able(), "ws-0f3a9c21b7d4e8aa")
        else {
            panic!("no scope");
        };
        assert_eq!(systemd_run, PathBuf::from("/usr/bin/systemd-run"));
        assert_eq!(unit_prefix, "rkat-tui-ws0f3a9c21b7");
        let without = |change: fn(&mut Facts)| {
            let mut facts = able();
            change(&mut facts);
            decide(&limits, &facts, "w")
        };
        let unavailable = |plan: ScopePlan, needle: &str| match plan {
            ScopePlan::Unavailable(why) => assert!(why.contains(needle), "{why}"),
            other => panic!("{other:?}"),
        };
        unavailable(without(|facts| facts.cgroup2 = false), "cgroup v2");
        unavailable(without(|facts| facts.systemd_run = None), "systemd-run");
        unavailable(
            without(|facts| facts.user_manager = false),
            "no systemd user manager",
        );
        assert_eq!(without(|facts| facts.linux = false), ScopePlan::None);
        let mut layers = Layers::default();
        put(
            &mut layers.user,
            "limits.scope",
            Some(toml::Value::Boolean(false)),
        );
        let off = Limits::in_force(&layers);
        assert_eq!(decide(&off, &able(), "w"), ScopePlan::None);
        // Off even where nothing else would work: no warning.
        assert_eq!(decide(&off, &Facts::default(), "w"), ScopePlan::None);
        let mut layers = Layers::default();
        for key in ["limits.memory", "limits.cpu_weight", "limits.tasks"] {
            put(
                &mut layers.user,
                key,
                Some(toml::Value::String("off".into())),
            );
        }
        assert_eq!(
            decide(&Limits::in_force(&layers), &able(), "w"),
            ScopePlan::None
        );
    }

    /// The defaults: half the memory (high at 90% of it, no swap), weight
    /// 20, 4096 tasks, no quota; a size, a quota, and each turned off.
    #[test]
    fn the_properties_follow_the_settings() {
        assert_eq!(
            properties(&defaults(), Some(32 * GIB)),
            [
                format!("MemoryMax={}", 16 * GIB),
                format!("MemoryHigh={}", 16 * GIB / 10 * 9 / 4096 * 4096),
                "MemorySwapMax=0".to_string(),
                "CPUWeight=20".to_string(),
                "TasksMax=4096".to_string(),
            ]
        );
        // The machine's memory unknown: systemd takes the share.
        assert_eq!(
            properties(&defaults(), None)[..2],
            ["MemoryMax=50%".to_string(), "MemoryHigh=45%".to_string()]
        );
        let limits = Limits {
            oom_score_adj: None,
            memory: Some(Memory::Bytes(8 * GIB)),
            cpu_weight: None,
            cpu_quota: Some(250),
            tasks: None,
            scope: true,
        };
        let props = properties(&limits, Some(64 * GIB));
        assert_eq!(props[0], format!("MemoryMax={}", 8 * GIB));
        assert!(props.contains(&"CPUQuota=250%".to_string()), "{props:?}");
        assert!(
            !props
                .iter()
                .any(|p| p.starts_with("CPUWeight") || p.starts_with("TasksMax"))
        );
        let none = Limits {
            memory: None,
            cpu_quota: None,
            ..limits
        };
        assert!(properties(&none, Some(GIB)).is_empty());
    }

    /// The command line: the scope's options, each property, `--`, then the
    /// daemon's own command line unchanged.
    #[test]
    fn systemd_run_runs_the_daemon_in_the_named_scope() {
        let args = systemd_run_args(
            "rkat-tui-ws1-0a0b",
            &[
                "MemoryMax=1073741824".to_string(),
                "CPUWeight=20".to_string(),
            ],
            Path::new("/opt/rkat-tui-mob"),
            &["-w".into(), "/ws".into()],
        );
        let words: Vec<&str> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            words,
            [
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--unit=rkat-tui-ws1-0a0b",
                "-p",
                "MemoryMax=1073741824",
                "-p",
                "CPUWeight=20",
                "--",
                "/opt/rkat-tui-mob",
                "-w",
                "/ws",
            ]
        );
        assert_eq!(unit_name("rkat-tui-ws1", "0a0b"), "rkat-tui-ws1-0a0b");
        let warning = without_limits("systemd-run is not on PATH");
        assert!(
            warning.contains("systemd-run is not on PATH")
                && warning.contains("limits.scope = false"),
            "{warning}"
        );
    }
}
