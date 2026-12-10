//! OS process confinement of the shell the session launches.
//!
//! `--confinement` ([`ConfinementArg`]) is lowered into an
//! [`ExecutionConfinement`] ([`lower`]), checked against this host's
//! backend once at start-up (`meerkat_sandbox::CompiledConfinement`), and
//! handed to the factory as the shell's [`ShellConfinement::Required`]
//! requirement (`AgentFactory::with_shell_confinement`):
//!
//! | mode | read and write | read only | IP network |
//! |---|---|---|---|
//! | `workspace` (default) | the workspace, the temp dir, the Cargo home's `registry/` and `git/` ([`CargoHome`]: its other entries read only, its credentials not at all), the user cache dir, each `--confinement-write` | the rustup home, `/usr/local`, `/usr/share`, `/usr/include`, `/usr/libexec`, `/opt`, `/etc/ssl`, `/etc/pki`, `/etc/ca-certificates`, `/etc/alternatives`, each `--confinement-read`; the files `/etc/{resolv.conf,hosts,nsswitch.conf,host.conf,gai.conf,services,protocols,passwd,group,gitconfig}`; `~/.ssh` (`sandbox.ssh_keys`), `~/.gitconfig` and `$XDG_CONFIG_HOME/git` (`sandbox.git_config`), [`HomePaths`] | allowed (`cargo fetch`) |
//! | `strict` | as `workspace` | as `workspace` | denied |
//! | `off` (`--no-confinement`) | the trusted host: no OS confinement | | the host's |
//!
//! Every launch also gets the Linux backend's `command_runtime_v1` baseline:
//! the directories `/bin`, `/sbin`, `/usr/bin`, `/usr/sbin`, `/lib`,
//! `/lib64`, `/usr/lib`, `/usr/lib64` and the files `/etc/ld.so.cache`,
//! `/dev/null`, `/dev/random`, `/dev/urandom`, read only. Nothing else of
//! `/etc`, `/run`, `/proc`, `/sys` or the home directory is visible: the
//! launch runs in an empty private mount view holding exactly these grants.
//!
//! The requirement is built here rather than through upstream's `workspace`
//! preset (`HostConfinement::resolve`). The Linux backend binds each grant
//! at its own path and refuses a grant that overlaps another or the
//! baseline (so `/etc` and `/usr` cannot be granted whole), that does not
//! exist, that passes through a symbolic link, or that is a file with more
//! than one hard link. One exception: a read-only file grant may itself be
//! a symbolic link (its directories still real), and the backend binds the
//! link's regular-file target at the link's own path. [`grants`] keeps each
//! detected path only when it exists, is canonical (a file grant: up to a
//! final link to a regular file, on Linux), and is disjoint from the other
//! grants and the baseline; single files (`PathAccess::Literal`) give a
//! confined command name resolution and user lookup without the rest of
//! `/etc`.
//!
//! **Name resolution.** `getent hosts localhost` works from the granted
//! `/etc/hosts` and `/etc/nsswitch.conf`; DNS from the granted
//! `/etc/resolv.conf`. Where that is a symbolic link (systemd-resolved:
//! `/run/systemd/resolve/stub-resolv.conf`), the confined command sees the
//! target's content, read-only, at `/etc/resolv.conf` and nothing else of the
//! target's directory; the stub resolver's `127.0.0.53` is reachable
//! wherever the IP network is (`workspace`, not `strict`).
//!
//! **Extra grants.** `--confinement-read <dir>` and
//! `--confinement-write <dir>` ([`ExtraGrants`]) add directories. Each must be absolute,
//! canonical (no symbolic link on the way), an existing directory, off the
//! baseline and `/proc`, `/sys`, `/dev`, and disjoint from the workspace and
//! the other extra grants. One inside a detected grant that already gives
//! at least that access (`--confinement-write /tmp`) leaves the sandbox as
//! it is and only tells the approval gate that the user named it. A
//! detected grant that overlaps an extra grant otherwise yields to it (the
//! backend refuses overlaps). A violation is a typed start-up error, never
//! a silent drop.
//!
//! **The approval gate.** The same grants are computed whether the shell
//! is confined or not ([`plan_grants`], [`ConfinementPlan::granted`]): the
//! classifier is told every directory outside the workspace they allow to
//! be written or read, and a file tool's edit in a directory the user
//! named for writing is tiered like an edit in the project
//! (`crate::approval::policy`). With `--no-confinement` they reach only
//! the gate.
//! The user's own `tui.toml` layers add more with `[confinement] extra_read
//! = [...]` / `extra_write = [...]` ([`ConfinementSection`]), validated the
//! same way; a file grant that overlaps a command-line grant yields to it
//! (the flags win), and one repeating an earlier file grant with no more
//! access is dropped.
//!
//! **The user's home files.** In `workspace` and `strict` mode the
//! settings `sandbox.ssh_keys` and `sandbox.git_config` (both on, user
//! layers only) grant [`HomePaths`] read-only, each when it exists and the
//! backend accepts it (a directory canonical and disjoint from the other
//! grants; `~/.gitconfig` by [`file_grantable`]'s rules, so one link to a
//! file as dotfile managers make it is fine); one that cannot be granted
//! is left out with one start-up notice ([`grant_home`]). They join the
//! sandbox's default reads, so the gate is told them as defaults
//! (`GrantedDirs::baseline_read`), never as directories the user named: a
//! file tool's read of a key there stays reviewed. A confined command runs
//! as uid 0 of its user namespace (the backend maps the user's uid to 0),
//! so ssh takes `/root` from the passwd file for its home and ignores
//! `HOME`: the shell gets a `GIT_SSH_COMMAND` that runs the user's own
//! `core.sshCommand` (else `ssh`) with the user's ssh files named after it
//! ([`ssh_command`]), and, with git's files, `GIT_CONFIG_*` turning
//! signing off ([`home_environment`]): no gpg or ssh agent is reachable,
//! the backend's seccomp filter refuses every Unix socket. The agents and
//! helpers are told so ([`HomeGrants::instruction`]).
//!
//! Only the shell (foreground calls, background jobs, monitors) is confined.
//! Command hooks and local MCP stdio servers keep running as the trusted
//! host: confining every launch kind makes a host guard its own inputs
//! (`HostConfinement::admit_host_inputs`). The workspace's realm lives
//! outside the workspace, under the config directory
//! ([`super::realm_home`]), and the start refuses a plan that reaches it.
//! What stays in the workspace is the project's own `.rkat/` (its
//! `tui.toml`, `mcp.toml`, hooks), which the Linux backend cannot protect
//! (it has no deny lists, and it refuses a grant nested in another, so a
//! read-only `.rkat` inside the writable workspace cannot be expressed;
//! recorded as an engine ask in `docs/evidence.md`, now for `.git/`). On
//! macOS the requirement denies writes to `<workspace>/.rkat`, as the
//! upstream preset does; on Linux a confined shell can write it, so those
//! files are project inputs, trusted only by digest
//! ([`super::project_trust`], [`super::trust`]).
//!
//! The shell's confinement is the command line's (`--confinement`, the
//! extra grants of the flags and the user's `tui.toml`) alone: a realm
//! config's `[confinement]` table does not decide it (a start-up notice
//! says so when the table is there).
//!
//! **Environment.** A confined command inherits nothing of rkat-tui's
//! environment: the backend clears it and sets only what the shell tool
//! passes. rkat-tui therefore passes [`ConfinementPlan::shell_env`], a
//! curated copy of its own environment ([`confined_environment`]): exactly
//! the variables [`CONFINED_ENV_ALLOWLIST`] names plus the `LC_*` family
//! (program lookup, home-relative tool directories, locale, TLS roots,
//! proxies). Every other variable, provider API keys included, stays
//! outside the sandbox. An unconfined command (`off`) inherits the whole
//! environment.
//!
//! A mode this host's backend cannot enforce refuses the start (fail
//! closed, no fallback) with [`ConfinementError::Unenforceable`], whose
//! message explains what blocked it ([`HostUsernsStatus`]: on Linux the
//! user-namespace switches under `/proc/sys`), how to make it work, and how
//! to run without confinement.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use meerkat_core::Config;
use meerkat_core::confinement::{
    ConfinementRefusal, ConfinementSpec, ExecutionConfinement, FilesystemAccess, IpNetworkAccess,
    PathAccess, PlatformBaseline,
};
use meerkat_tools::builtin::shell::ShellConfinement;
use serde::{Deserialize, Serialize};

use crate::cli::{Args, ConfinementArg};

/// Why the shell's confinement cannot be installed.
#[derive(Debug, thiserror::Error)]
pub enum ConfinementError {
    #[error("the workspace root '{}' is not absolute", .0.display())]
    RelativeWorkspace(PathBuf),
    #[error("the confinement requirement is invalid: {0}")]
    Invalid(#[source] ConfinementRefusal),
    /// This host's backend cannot enforce the selected mode. The message
    /// explains what blocked it, how to make it work and how to run
    /// without confinement ([`unenforceable_help`]).
    #[error("--confinement={mode} cannot be enforced on this host: {source}\n\n{help}")]
    Unenforceable {
        /// The selected mode.
        mode: &'static str,
        /// What this host's user-namespace switches say.
        status: HostUsernsStatus,
        /// The explanation (see [`unenforceable_help`]).
        help: String,
        /// The backend's refusal.
        #[source]
        source: ConfinementRefusal,
    },
    /// An extra grant (`--confinement-read`/`--confinement-write`, or a
    /// `tui.toml` `[confinement] extra_read`/`extra_write` entry) is not
    /// grantable.
    #[error("{flag} {}: {problem}", .path.display())]
    ExtraGrant {
        /// Where it came from: the flag (`--confinement-read`,
        /// `--confinement-write`) or the `tui.toml` key
        /// (`[confinement] extra_read`, `[confinement] extra_write`).
        flag: &'static str,
        /// The path as given.
        path: PathBuf,
        problem: ExtraGrantProblem,
    },
}

/// Why an extra grant is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtraGrantProblem {
    #[error("not an absolute path")]
    NotAbsolute,
    /// Does not exist (or cannot be resolved).
    #[error("does not exist")]
    Missing,
    #[error("passes through a symbolic link, which the sandbox refuses; pass {} instead", .0.display())]
    NotCanonical(PathBuf),
    #[error("not a directory (only directories can be granted)")]
    NotADirectory,
    /// The root, the backend's baseline, or `/proc`, `/sys`, `/dev`.
    #[error(
        "overlaps the sandbox's own system directories (/, /bin, /lib, /usr/bin, /usr/lib, /proc, /sys, /dev, …)"
    )]
    Reserved,
    /// Overlaps the workspace (or the writable directory holding it).
    #[error("overlaps the workspace grant {}", .0.display())]
    OverlapsWorkspace(PathBuf),
    #[error("overlaps the extra grant {}", .0.display())]
    OverlapsGrant(PathBuf),
}

/// What blocks unprivileged user namespaces on this host, read from the
/// switches under `/proc/sys` (Linux; the first blocker found, in the order
/// below). Only consulted once the backend refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostUsernsStatus {
    /// `user.max_user_namespaces` is `0`: no user namespaces at all.
    MaxNamespacesZero,
    /// `kernel.unprivileged_userns_clone` is `0` (Debian and some other
    /// distribution kernels).
    UnprivilegedCloneDisabled,
    /// `kernel.apparmor_restrict_unprivileged_userns` is `1` (the default
    /// on Ubuntu 24.04 and later).
    AppArmorRestricted,
    /// None of the switches above blocks it (a container's seccomp
    /// profile, a missing capability, a kernel built without them, …).
    NoKnownBlocker,
    /// Not Linux: the backend is Seatbelt (macOS) or there is none.
    NotLinux,
}

impl HostUsernsStatus {
    /// The status of this host.
    #[must_use]
    pub fn detect() -> Self {
        if cfg!(target_os = "linux") {
            Self::detect_in(Path::new("/proc"))
        } else {
            Self::NotLinux
        }
    }

    /// The status read from the procfs mounted at `proc_root` (Linux).
    #[must_use]
    pub fn detect_in(proc_root: &Path) -> Self {
        let read = |path: &str| {
            std::fs::read_to_string(proc_root.join(path))
                .ok()
                .map(|value| value.trim().to_string())
        };
        if read("sys/user/max_user_namespaces").as_deref() == Some("0") {
            Self::MaxNamespacesZero
        } else if read("sys/kernel/unprivileged_userns_clone").as_deref() == Some("0") {
            Self::UnprivilegedCloneDisabled
        } else if read("sys/kernel/apparmor_restrict_unprivileged_userns").as_deref() == Some("1") {
            Self::AppArmorRestricted
        } else {
            Self::NoKnownBlocker
        }
    }
}

/// The sysctl drop-in file the explanations suggest.
const SYSCTL_DROP_IN: &str = "/etc/sysctl.d/60-rkat-tui-userns.conf";

/// The explanation of a [`ConfinementError::Unenforceable`]: what blocked
/// the mode (`status`, else the backend's `refusal`), how to make it work,
/// and how to run without confinement. `exe` is this binary (for the
/// AppArmor profile).
#[must_use]
pub fn unenforceable_help(
    status: HostUsernsStatus,
    refusal: &ConfinementRefusal,
    exe: Option<&Path>,
) -> String {
    let sysctl = |key: &str, value: &str, effect: &str| {
        format!(
            "To make it work, {effect}:\n    sudo sysctl -w {key}={value}\n  and keep it across reboots:\n    echo '{key}={value}' | sudo tee {SYSCTL_DROP_IN}\n"
        )
    };
    let (blocked, fix) = match status {
        HostUsernsStatus::MaxNamespacesZero => (
            "What blocked it: /proc/sys/user/max_user_namespaces is 0, so no process may create a user namespace, and the Linux sandbox needs one per confined command.".to_string(),
            sysctl(
                "user.max_user_namespaces",
                "15000",
                "allow user namespaces again (for every program on this host)",
            ),
        ),
        HostUsernsStatus::UnprivilegedCloneDisabled => (
            "What blocked it: /proc/sys/kernel/unprivileged_userns_clone is 0, so unprivileged processes may not create user namespaces, and the Linux sandbox needs one per confined command.".to_string(),
            sysctl(
                "kernel.unprivileged_userns_clone",
                "1",
                "allow unprivileged user namespaces (for every program on this host: a larger kernel attack surface)",
            ),
        ),
        HostUsernsStatus::AppArmorRestricted => {
            let exe = exe.map_or_else(|| "/path/to/rkat-tui".to_string(), |exe| exe.display().to_string());
            (
                "What blocked it: AppArmor restricts unprivileged user namespaces on this host (/proc/sys/kernel/apparmor_restrict_unprivileged_userns is 1, the default on Ubuntu 24.04 and later), and the Linux sandbox needs one per confined command.".to_string(),
                format!(
                    "To make it work, either:\n  - allow user namespaces for this binary only (narrower: the profile is attached by path, so it covers whatever binary sits at {exe}, and a binary installed elsewhere needs its own):\n      printf '%s\\n' 'abi <abi/4.0>,' 'include <tunables/global>' 'profile rkat-tui {exe} flags=(unconfined) {{' '  userns,' '}}' | sudo tee /etc/apparmor.d/rkat-tui\n      sudo apparmor_parser -r /etc/apparmor.d/rkat-tui\n  - or lift the restriction for every program (broader: any unprivileged program may then create user namespaces, a larger kernel attack surface):\n      sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0\n    and keep it across reboots:\n      echo 'kernel.apparmor_restrict_unprivileged_userns=0' | sudo tee {SYSCTL_DROP_IN}\n"
                ),
            )
        }
        HostUsernsStatus::NoKnownBlocker => (
            format!(
                "What blocked it: the sandbox backend refused ({refusal}). None of the usual user-namespace switches is off (user.max_user_namespaces, kernel.unprivileged_userns_clone, kernel.apparmor_restrict_unprivileged_userns); inside a container, its seccomp profile or missing privileges commonly deny unshare(CLONE_NEWUSER)."
            ),
            "To make it work, run rkat-tui where unprivileged user namespaces are allowed (on the host rather than in the container, or with a container profile that permits them).\n".to_string(),
        ),
        HostUsernsStatus::NotLinux if cfg!(target_os = "macos") => (
            format!("What blocked it: macOS confines commands with Seatbelt (sandbox-exec), and it refused this requirement ({refusal})."),
            "To make it work, check that /usr/bin/sandbox-exec is present and not blocked by a management profile.\n".to_string(),
        ),
        HostUsernsStatus::NotLinux => (
            format!("What blocked it: this platform has no sandbox backend ({refusal}); confinement is supported on Linux (user namespaces) and macOS (Seatbelt)."),
            String::new(),
        ),
    };
    let off = "To run without OS confinement instead: rk --no-confinement (or --confinement=off). Commands then run as you, guarded by the approval policy only.";
    format!("{blocked}\n\n{fix}\n{off}")
}

/// The paths of the backends' `command_runtime_v1` baseline (mirrors the
/// Linux backend's list), plus the paths the backend never grants: no grant
/// may overlap them.
const BASELINE: &[&str] = &[
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/lib",
    "/lib64",
    "/usr/lib",
    "/usr/lib64",
    "/etc/ld.so.cache",
    "/dev",
    "/proc",
    "/sys",
];

/// Read-only system directories a confined command commonly needs.
const SYSTEM_READ_DIRS: &[&str] = &[
    "/usr/local",
    "/usr/share",
    "/usr/include",
    "/opt",
    "/etc/ssl",
    "/etc/pki",
    "/etc/ca-certificates",
    // Debian's `cc`, `ld` and friends are links through `/etc/alternatives`;
    // without it a confined `rustc` cannot find its linker.
    "/etc/alternatives",
    // gcc's own programs (`cc1`, `collect2`, the LTO plugin) live here.
    "/usr/libexec",
];

/// Read-only system files: name resolution, user lookup, git defaults.
const SYSTEM_READ_FILES: &[&str] = &[
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/etc/passwd",
    "/etc/group",
    "/etc/gitconfig",
];

/// Paths outside the workspace a confined shell commonly needs, as found on
/// this host (not yet filtered; see [`grants`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostPaths {
    /// Writable directories: the temp dir, the Cargo home, the user cache dir.
    pub write: Vec<PathBuf>,
    /// Read-only directories: toolchains, shared data, TLS roots.
    pub read: Vec<PathBuf>,
    /// Read-only files: name resolution, user lookup.
    pub read_files: Vec<PathBuf>,
    /// The user's own files the settings may grant (`sandbox.ssh_keys`,
    /// `sandbox.git_config`); `None`: none (what [`Self::detect`] gives,
    /// so a test never reaches the real home; the daemon's start uses
    /// [`Self::detect_with_home`]).
    pub home: Option<HomePaths>,
}

/// The user's own files under the home a confined shell may read
/// ([`ExtraGrants::ssh_keys`], [`ExtraGrants::git_config`]): each granted
/// read-only at its own path when it exists and the backend accepts it,
/// else left out with one start-up notice ([`plan`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomePaths {
    /// `~/.ssh`: keys, `config`, `known_hosts` (a directory).
    pub ssh: PathBuf,
    /// `~/.gitconfig` (a file, or one symbolic link to a file).
    pub gitconfig: PathBuf,
    /// `$XDG_CONFIG_HOME/git`, else `~/.config/git` (a directory).
    pub git_dir: PathBuf,
}

impl HomePaths {
    /// The paths under `home`, git's directory under `xdg_config_home`
    /// when one is given (as git looks for them).
    #[must_use]
    pub fn under(home: &Path, xdg_config_home: Option<&Path>) -> Self {
        let config = xdg_config_home.map_or_else(|| home.join(".config"), Path::to_path_buf);
        Self {
            ssh: home.join(".ssh"),
            gitconfig: home.join(".gitconfig"),
            git_dir: config.join("git"),
        }
    }

    /// This user's (`None`: no home directory is known).
    #[must_use]
    pub fn detect() -> Option<Self> {
        let home = dirs::home_dir()?;
        // As git reads it: an empty or relative value is not one.
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        Some(Self::under(&home, xdg.as_deref()))
    }
}

impl HostPaths {
    /// [`Self::detect`] with this user's [`HomePaths`]: what the daemon's
    /// start plans over.
    #[must_use]
    pub fn detect_with_home() -> Self {
        Self {
            home: HomePaths::detect(),
            ..Self::detect()
        }
    }

    /// The usual paths of this host, from the environment (the user's
    /// own files left out: [`Self::detect_with_home`]).
    #[must_use]
    pub fn detect() -> Self {
        let home = dirs::home_dir();
        let env_or_home = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(fallback)))
        };
        let mut read: Vec<PathBuf> = env_or_home("RUSTUP_HOME", ".rustup").into_iter().collect();
        read.extend(SYSTEM_READ_DIRS.iter().map(PathBuf::from));
        let cargo = env_or_home("CARGO_HOME", ".cargo")
            .map(|home| CargoHome::of(&home))
            .unwrap_or_default();
        read.extend(cargo.read);
        Self {
            write: [Some(std::env::temp_dir()), dirs::cache_dir()]
                .into_iter()
                .flatten()
                .chain(cargo.write)
                .collect(),
            read,
            read_files: SYSTEM_READ_FILES
                .iter()
                .map(PathBuf::from)
                .chain(cargo.read_files)
                .collect(),
            home: None,
        }
    }
}

/// What a confined shell gets of the Cargo home: the registry and git
/// caches writable (cargo fetches into them), every other entry read-only
/// (`bin/`, `config.toml`, `env`: a confined command must not replace a
/// tool or point `build.rustc-wrapper` somewhere), and the credentials
/// (`credentials.toml`, the older `credentials`) not at all. The engine
/// takes no exclusion inside a grant, so each entry is its own sibling
/// grant, as found at start: an entry created later is not in the view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CargoHome {
    /// `registry/` and `git/`, as they exist.
    pub write: Vec<PathBuf>,
    /// The other directories.
    pub read: Vec<PathBuf>,
    /// The other files, the credentials left out.
    pub read_files: Vec<PathBuf>,
}

/// The Cargo home's entries a confined shell never sees.
pub const CARGO_CREDENTIALS: [&str; 2] = ["credentials.toml", "credentials"];

/// The Cargo home's directories a confined shell may write.
pub const CARGO_WRITABLE: [&str; 2] = ["registry", "git"];

impl CargoHome {
    /// The grants of the Cargo home at `home` (none when it is not a
    /// directory or cannot be listed).
    #[must_use]
    pub fn of(home: &Path) -> Self {
        let mut grants = Self::default();
        let Ok(entries) = std::fs::read_dir(home) else {
            return grants;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if CARGO_CREDENTIALS.contains(&name) {
                continue;
            }
            // Followed: a symbolic link is granted as what it names.
            let Ok(meta) = std::fs::metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() && CARGO_WRITABLE.contains(&name) {
                grants.write.push(entry.path());
            } else if meta.is_dir() {
                grants.read.push(entry.path());
            } else if meta.is_file() {
                grants.read_files.push(entry.path());
            }
        }
        grants
    }
}

/// Directories the user adds to a confined shell's view:
/// `--confinement-read` / `--confinement-write`, and the `[confinement]`
/// tables of the user's own `tui.toml` layers ([`ConfinementSection`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtraGrants {
    /// Read-only directories (`--confinement-read`).
    pub read: Vec<PathBuf>,
    /// Read-write directories (`--confinement-write`).
    pub write: Vec<PathBuf>,
    /// The `tui.toml` grants; a command-line grant wins over an
    /// overlapping one.
    pub file: ConfinementSection,
    /// The user's skill directories read as theirs in this workspace
    /// (`<config dir>/skills/` and the `skills.directories` in force,
    /// canonical): read-only, after every other grant, each one that is
    /// not grantable left out with a notice instead of refusing the start
    /// ([`PlannedGrants::skills_skipped`]).
    pub skills: Vec<PathBuf>,
    /// `sandbox.ssh_keys`: grant [`HomePaths::ssh`] in `workspace` and
    /// `strict` mode.
    pub ssh_keys: bool,
    /// `sandbox.git_config`: grant [`HomePaths::gitconfig`] and
    /// [`HomePaths::git_dir`] in `workspace` and `strict` mode.
    pub git_config: bool,
}

/// The origin [`ConfinementError::ExtraGrant`] names for a skill
/// directory ([`ExtraGrants::skills`]).
pub const SKILLS_GRANT: &str = "skills directory";

impl ExtraGrants {
    /// The extra grants of the command line.
    #[must_use]
    pub fn from_args(args: &Args) -> Self {
        Self {
            read: args.confinement_read.clone(),
            write: args.confinement_write.clone(),
            file: ConfinementSection::default(),
            skills: Vec::new(),
            ssh_keys: false,
            git_config: false,
        }
    }

    /// Add the grants of a `tui.toml` `[confinement]` table (they yield to
    /// the command line's, see [`grants_with`]).
    pub fn extend_from(&mut self, section: &ConfinementSection) {
        self.file.extend_from(section);
    }

    /// No directory named by the user (the flags and the `tui.toml`
    /// grants; the skill directories do not count).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty() && self.file.is_empty()
    }
}

/// A `[confinement]` table of a user's own `tui.toml` (the same grants as
/// `--confinement-read`/`--confinement-write`). Only user layers may widen
/// the sandbox; a project file must never carry one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfinementSection {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_read: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_write: Vec<PathBuf>,
}

impl ConfinementSection {
    /// Append `other`'s grants (a later layer adds to an earlier one).
    pub fn extend_from(&mut self, other: &Self) {
        self.extra_read.extend(other.extra_read.iter().cloned());
        self.extra_write.extend(other.extra_write.iter().cloned());
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.extra_read.len() + self.extra_write.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.extra_read.is_empty() && self.extra_write.is_empty()
    }
}

/// The filesystem grants of a confined shell: read-write directories,
/// read-only directories and read-only files, every path existing, canonical
/// (not through a symbolic link), each once, none overlapping another or the
/// baseline. The workspace comes first among the writable directories (or
/// the writable directory containing it).
#[must_use]
pub fn grants(workspace: &Path, host: &HostPaths) -> Grants {
    let on_baseline = |path: &Path| BASELINE.iter().any(|base| overlaps(path, Path::new(base)));
    let mut write: Vec<PathBuf> = Vec::new();
    for path in std::iter::once(workspace).chain(host.write.iter().map(PathBuf::as_path)) {
        let Some(path) = canonical(path, true) else {
            continue;
        };
        if on_baseline(&path) || write.iter().any(|kept| path.starts_with(kept)) {
            continue;
        }
        write.retain(|kept| !kept.starts_with(&path));
        write.push(path);
    }
    let mut read: Vec<PathBuf> = Vec::new();
    for path in &host.read {
        let Some(path) = canonical(path, true) else {
            continue;
        };
        if on_baseline(&path) || write.iter().chain(&read).any(|kept| overlaps(&path, kept)) {
            continue;
        }
        read.push(path);
    }
    let mut files: Vec<PathBuf> = Vec::new();
    for path in &host.read_files {
        let Some(path) = canonical(path, false) else {
            continue;
        };
        if on_baseline(&path)
            || write.iter().chain(&read).any(|dir| path.starts_with(dir))
            || files.contains(&path)
        {
            continue;
        }
        files.push(path);
    }
    Grants { write, read, files }
}

/// The filesystem grants of a confined shell ([`grants`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    /// The read-write directories, the workspace's first.
    pub write: Vec<PathBuf>,
    /// The read-only directories.
    pub read: Vec<PathBuf>,
    /// The read-only files.
    pub files: Vec<PathBuf>,
}

/// [`grants`] with the user's `extra` directories (see the module docs).
///
/// # Errors
///
/// [`ConfinementError::ExtraGrant`] naming the first extra grant that is
/// not grantable.
#[cfg(any(test, feature = "test-support"))]
pub fn grants_with(
    workspace: &Path,
    host: &HostPaths,
    extra: &ExtraGrants,
) -> Result<Grants, ConfinementError> {
    plan_grants(workspace, host, extra).map(|planned| Grants {
        write: planned.write,
        read: planned.read,
        files: planned.files,
    })
}

/// What [`plan_grants`] decides: the sandbox's grants and the directories
/// the user named, as the approval gate is told them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannedGrants {
    /// The sandbox's read-write directories (as [`grants_with`]).
    pub write: Vec<PathBuf>,
    /// The sandbox's read-only directories.
    pub read: Vec<PathBuf>,
    /// The sandbox's read-only files.
    pub files: Vec<PathBuf>,
    /// The canonical directories the user named for writing, in the order
    /// given; one a detected grant already covers is here without
    /// changing the sandbox (it tells the gate the user trusts it).
    pub user_write: Vec<PathBuf>,
    /// The canonical directories the user named for reading.
    pub user_read: Vec<PathBuf>,
    /// Which of the user's directories came from the command line
    /// (`--confinement-write`/`--confinement-read`), not a `tui.toml`.
    pub from_flag: Vec<PathBuf>,
    /// The skill directories the agent may read ([`ExtraGrants::skills`]):
    /// in the sandbox's read-only grants unless a detected grant already
    /// covers them, and told to the approval gate.
    pub skills: Vec<PathBuf>,
    /// Why each skill directory that is not readable is not (the
    /// [`ConfinementError::ExtraGrant`] text).
    pub skills_skipped: Vec<String>,
}

/// Whether `dir` may be written as a `[confinement] extra_write` entry of
/// the realm's `tui.toml` without refusing the next start: a grantable
/// directory ([`validate_extra`]) apart from the workspace and from every
/// directory the user already named (`named`).
///
/// # Errors
///
/// [`ExtraGrantProblem`]: why it may not.
pub fn grantable_extra_write(
    dir: &Path,
    workspace: &Path,
    named: &[PathBuf],
) -> Result<PathBuf, ExtraGrantProblem> {
    let path = validate_extra(dir)?;
    if let Some(ws) = canonical(workspace, true).filter(|ws| overlaps(&path, ws)) {
        return Err(ExtraGrantProblem::OverlapsWorkspace(ws));
    }
    if let Some(other) = named.iter().find(|other| overlaps(&path, other)) {
        return Err(ExtraGrantProblem::OverlapsGrant(other.clone()));
    }
    Ok(path)
}

impl PlannedGrants {
    /// The directories outside `workspace` the approval gate is told the
    /// user allows: the user's own, and the sandbox's other grants as the
    /// defaults (the workspace itself left out), each list sorted.
    #[must_use]
    pub fn granted(&self, workspace: &Path) -> crate::approval::classifier::GrantedDirs {
        let workspace = canonical(workspace, true).unwrap_or_else(|| workspace.to_path_buf());
        let named = |path: &PathBuf| {
            self.user_write.contains(path)
                || self.user_read.contains(path)
                || self.skills.contains(path)
        };
        let sorted = |mut paths: Vec<PathBuf>| {
            paths.sort();
            paths.dedup();
            paths
        };
        crate::approval::classifier::GrantedDirs {
            baseline_write: sorted(
                self.write
                    .iter()
                    .filter(|dir| **dir != workspace && !named(dir))
                    .cloned()
                    .collect(),
            ),
            baseline_read: sorted(
                self.read
                    .iter()
                    .chain(&self.files)
                    .filter(|dir| !named(dir))
                    .cloned()
                    .collect(),
            ),
            user_write: sorted(self.user_write.clone()),
            user_read: sorted(self.user_read.clone()),
            skills: sorted(self.skills.clone()),
            scratch: None,
            from_flag: sorted(self.from_flag.clone()),
        }
    }
}

/// [`grants_with`], with the directories the user named kept apart
/// ([`PlannedGrants::user_write`], [`PlannedGrants::user_read`]). An extra
/// grant a detected grant already covers with at least that access is
/// accepted for the gate and leaves the sandbox as it is.
///
/// # Errors
///
/// [`ConfinementError::ExtraGrant`] naming the first extra grant that is
/// not grantable.
pub fn plan_grants(
    workspace: &Path,
    host: &HostPaths,
    extra: &ExtraGrants,
) -> Result<PlannedGrants, ConfinementError> {
    let Grants {
        mut write,
        mut read,
        mut files,
    } = grants(workspace, host);
    let (accepted, refused) = accept_extra(workspace, &write, &read, extra);
    // A skill directory that is not grantable is left out; any other
    // refusal refuses the start.
    let (skills_skipped, refused): (Vec<_>, Vec<_>) = refused.into_iter().partition(|err| {
        matches!(
            err,
            ConfinementError::ExtraGrant {
                flag: SKILLS_GRANT,
                ..
            }
        )
    });
    if let Some(first) = refused.into_iter().next() {
        return Err(first);
    }
    let skills_skipped: Vec<String> = skills_skipped.iter().map(ToString::to_string).collect();
    let granted = || accepted.iter().filter(|grant| grant.sandbox);
    let clashes = |dir: &PathBuf| granted().any(|grant| overlaps(dir, &grant.path));
    write.retain(|dir| !clashes(dir));
    read.retain(|dir| !clashes(dir));
    files.retain(|file| !granted().any(|grant| file.starts_with(&grant.path)));
    let (mut user_write, mut user_read, mut skills) = (Vec::new(), Vec::new(), Vec::new());
    let from_flag = accepted
        .iter()
        .filter(|grant| grant.from_cli)
        .map(|grant| grant.path.clone())
        .collect();
    for grant in accepted {
        let (sandbox, user) = if grant.skills {
            (&mut read, &mut skills)
        } else if grant.writable {
            (&mut write, &mut user_write)
        } else {
            (&mut read, &mut user_read)
        };
        if grant.sandbox {
            sandbox.push(grant.path.clone());
        }
        user.push(grant.path);
    }
    Ok(PlannedGrants {
        write,
        read,
        files,
        user_write,
        user_read,
        from_flag,
        skills,
        skills_skipped,
    })
}

/// One accepted extra grant.
struct Accepted {
    path: PathBuf,
    writable: bool,
    from_cli: bool,
    /// One of [`ExtraGrants::skills`].
    skills: bool,
    /// Whether the sandbox gets it (`false`: a detected grant already
    /// covers it; only the gate is told).
    sandbox: bool,
}

/// A directory the user named, accepted as at start ([`named_dirs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedGrant {
    /// The canonical directory.
    pub path: PathBuf,
    /// Named for writing (else for reading).
    pub writable: bool,
    /// Named on the command line (else in a `tui.toml`).
    pub from_cli: bool,
}

/// The directories of `extra` the user named, validated as the start's
/// plan validates them ([`plan_grants`]: the same checks against the
/// workspace, the sandbox's detected grants `sandbox_write` and
/// `sandbox_read`, and each other), with each one refused beside them
/// instead of refusing them all: what a running daemon holds when a
/// settings file changes.
#[must_use]
pub fn named_dirs(
    workspace: &Path,
    sandbox_write: &[PathBuf],
    sandbox_read: &[PathBuf],
    extra: &ExtraGrants,
) -> (Vec<NamedGrant>, Vec<ConfinementError>) {
    let (accepted, refused) = accept_extra(workspace, sandbox_write, sandbox_read, extra);
    let named = accepted
        .into_iter()
        .filter(|grant| !grant.skills)
        .map(|grant| NamedGrant {
            path: grant.path,
            writable: grant.writable,
            from_cli: grant.from_cli,
        })
        .collect();
    (named, refused)
}

/// The extra grants of `extra` validated against the workspace, the
/// detected grants `write` and `read`, and each other: the accepted ones,
/// and why each other one is not (in the order given).
fn accept_extra(
    workspace: &Path,
    write: &[PathBuf],
    read: &[PathBuf],
    extra: &ExtraGrants,
) -> (Vec<Accepted>, Vec<ConfinementError>) {
    let mut accepted: Vec<Accepted> = Vec::new();
    let mut refused: Vec<ConfinementError> = Vec::new();
    if extra.is_empty() && extra.skills.is_empty() {
        return (accepted, refused);
    }
    let workspace_dir = canonical(workspace, true);
    let workspace_grant = workspace_dir
        .as_ref()
        .and_then(|ws| write.iter().find(|dir| ws.starts_with(dir)).cloned());
    // (origin label, paths, writable, from the command line)
    let requested = [
        ("--confinement-write", &extra.write, true, true),
        ("--confinement-read", &extra.read, false, true),
        (
            "[confinement] extra_write",
            &extra.file.extra_write,
            true,
            false,
        ),
        (
            "[confinement] extra_read",
            &extra.file.extra_read,
            false,
            false,
        ),
        (SKILLS_GRANT, &extra.skills, false, false),
    ];
    for (flag, paths, writable, from_cli) in requested {
        let skills = flag == SKILLS_GRANT;
        for given in paths {
            let refuse = |problem| ConfinementError::ExtraGrant {
                flag,
                path: given.clone(),
                problem,
            };
            let path = match validate_extra(given) {
                Ok(path) => path,
                Err(problem) => {
                    refused.push(refuse(problem));
                    continue;
                }
            };
            if let Some(ws) = workspace_dir.as_ref().filter(|ws| overlaps(&path, ws)) {
                refused.push(refuse(ExtraGrantProblem::OverlapsWorkspace(ws.clone())));
                continue;
            }
            if skills {
                // A skill directory another grant holds is readable already.
                if accepted.iter().any(|other| path.starts_with(&other.path)) {
                    continue;
                }
            } else if !from_cli {
                // The command line wins over the file; a file grant repeating
                // an earlier one with no more access adds nothing.
                let yields = accepted.iter().any(|other| {
                    (other.from_cli && overlaps(&path, &other.path))
                        || (other.path == path && (other.writable || !writable))
                });
                if yields {
                    continue;
                }
            }
            if let Some(other) = accepted.iter().find(|other| overlaps(&path, &other.path)) {
                refused.push(refuse(ExtraGrantProblem::OverlapsGrant(other.path.clone())));
                continue;
            }
            let covered = write
                .iter()
                .chain(if writable { &[][..] } else { read })
                .any(|dir| path.starts_with(dir));
            // One a detected grant already covers leaves the sandbox as it is
            // (`--confinement-write /tmp`): it tells the gate the user named it.
            if !covered && let Some(ws) = workspace_grant.as_ref().filter(|ws| overlaps(&path, ws))
            {
                refused.push(refuse(ExtraGrantProblem::OverlapsWorkspace(ws.clone())));
                continue;
            }
            accepted.push(Accepted {
                path,
                writable,
                from_cli,
                skills,
                sandbox: !covered,
            });
        }
    }
    (accepted, refused)
}

/// `given` as a grantable directory: absolute, existing, canonical, a
/// directory, off the baseline.
fn validate_extra(given: &Path) -> Result<PathBuf, ExtraGrantProblem> {
    if !given.is_absolute() {
        return Err(ExtraGrantProblem::NotAbsolute);
    }
    let resolved = std::fs::canonicalize(given).map_err(|_| ExtraGrantProblem::Missing)?;
    if resolved != given {
        return Err(ExtraGrantProblem::NotCanonical(resolved));
    }
    if !resolved.is_dir() {
        return Err(ExtraGrantProblem::NotADirectory);
    }
    if resolved == Path::new("/")
        || BASELINE
            .iter()
            .any(|base| overlaps(&resolved, Path::new(base)))
    {
        return Err(ExtraGrantProblem::Reserved);
    }
    Ok(resolved)
}

/// Whether one of `a` and `b` contains the other.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// `path` when it exists as a directory (`dir`), absolute and canonical (no
/// symbolic link on the way), or as a file the sandbox backend accepts as a
/// read-only file grant ([`file_grantable`]).
fn canonical(path: &Path, dir: bool) -> Option<PathBuf> {
    if dir {
        let resolved = std::fs::canonicalize(path).ok()?;
        return (path.is_absolute() && resolved == path && resolved.is_dir()).then_some(resolved);
    }
    file_grantable(path).then(|| path.to_path_buf())
}

/// Whether the sandbox backend accepts `path` as a read-only file grant, by
/// its own rules (`meerkat-sandbox` keeps them private): `path` is absolute,
/// off `/proc`, `/sys` and `/dev`, every directory on the way is canonical,
/// and it names a regular file with one hard link, either directly or (on
/// Linux only) through a final symbolic link that the backend binds at the
/// link's path: one hop (the link's text, resolved lexically from its
/// directory, is the target's canonical path) that only root or this user
/// can retarget (the link and every directory from `/` down to its own are
/// owned by one of them, none writable by group or others unless sticky).
/// A detected file the backend would refuse is left out instead of making
/// the whole confinement fail.
fn file_grantable(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let reserved = |path: &Path| {
        ["/proc", "/sys", "/dev"]
            .iter()
            .any(|root| path.starts_with(root))
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    if !path.is_absolute()
        || reserved(path)
        || !path.components().all(|c| {
            matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
        || std::fs::canonicalize(parent).ok().as_deref() != Some(parent)
    {
        return false;
    }
    // `metadata` follows a final link: the object the grant would bind.
    let Ok(target) = std::fs::metadata(path) else {
        return false;
    };
    if !target.is_file() || target.nlink() != 1 {
        return false;
    }
    let Ok(named) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !named.file_type().is_symlink() {
        return true;
    }
    cfg!(target_os = "linux") && trusted_final_link(path, parent, &named, reserved)
}

/// [`file_grantable`]'s rule for a final symbolic link at `path` in the
/// canonical directory `parent`.
fn trusted_final_link(
    path: &Path,
    parent: &Path,
    link: &std::fs::Metadata,
    reserved: impl Fn(&Path) -> bool,
) -> bool {
    let (Ok(canonical), Ok(text)) = (std::fs::canonicalize(path), std::fs::read_link(path)) else {
        return false;
    };
    if reserved(&canonical) {
        return false;
    }
    let mut named = parent.to_path_buf();
    for component in text.components() {
        match component {
            std::path::Component::RootDir => named = PathBuf::from("/"),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                named.pop();
            }
            std::path::Component::Normal(name) => named.push(name),
            std::path::Component::Prefix(_) => return false,
        }
    }
    if named != canonical {
        return false;
    }
    owned_by_root_or_user(link) && only_root_or_user_can_rename_in(parent)
}

/// Whether root or this user owns what `metadata` describes.
fn owned_by_root_or_user(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == 0 || metadata.uid() == nix::unistd::geteuid().as_raw()
}

/// Whether only root or this user can replace a name in `dir` or in any
/// directory from `/` down to it: each is a directory one of them owns,
/// none writable by group or others unless sticky.
fn only_root_or_user_can_rename_in(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    const STICKY: u32 = 0o1000;
    const GROUP_OR_OTHER_WRITE: u32 = 0o022;
    dir.ancestors().all(|ancestor| {
        std::fs::symlink_metadata(ancestor).is_ok_and(|metadata| {
            metadata.is_dir()
                && owned_by_root_or_user(&metadata)
                && (metadata.mode() & GROUP_OR_OTHER_WRITE == 0 || metadata.mode() & STICKY != 0)
        })
    })
}

/// What the TUI installs for the shell, and what to tell the user.
#[derive(Debug, Clone)]
pub struct ConfinementPlan {
    /// The shell's requirement (`TrustedHost` for `off`).
    pub shell: ShellConfinement,
    /// One-line start-up notices.
    pub notices: Vec<String>,
    /// The environment of a shell command: `Some` curated set of
    /// rkat-tui's own environment ([`confined_environment`]) when the shell
    /// is [`ShellConfinement::Required`] (a confined command inherits
    /// nothing, so rkat-tui passes this set), `None` when it is
    /// [`ShellConfinement::TrustedHost`] (the command inherits the whole
    /// environment).
    pub shell_env: Option<HashMap<String, String>>,
    /// The directories outside the workspace the user allows, for the
    /// approval gate ([`PlannedGrants::granted`]), whatever the mode.
    pub granted: crate::approval::classifier::GrantedDirs,
    /// What the confined shell reads of the user's home
    /// ([`HomeGrants`]); all off when the shell is not confined.
    pub home: HomeGrants,
}

/// What a confined shell reads of the user's home ([`HomePaths`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeGrants {
    /// The `~/.ssh` the shell reads (granted, or inside another grant).
    pub ssh: Option<PathBuf>,
    /// `sandbox.git_config` is on: the user's git files that exist and
    /// can be granted are, and signing is off ([`home_environment`]).
    pub git_config: bool,
}

impl HomeGrants {
    /// The line the agents' and helpers' instructions get about ssh and
    /// git in their sandbox (`None`: nothing to say).
    #[must_use]
    pub fn instruction(&self) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        if self.ssh.is_some() {
            parts.push(SSH_INSTRUCTION);
        }
        if self.git_config {
            parts.push(UNSIGNED_INSTRUCTION);
        }
        (!parts.is_empty()).then(|| format!("{SANDBOX_INSTRUCTION}{}", parts.join(" ")))
    }
}

/// The start of [`HomeGrants::instruction`] (a line of its own in the
/// instructions, `crate::daemon::instructions` keeps it apart).
pub const SANDBOX_INSTRUCTION: &str = "Your shell runs in a sandbox. ";

/// What [`HomeGrants::instruction`] says of ssh.
pub const SSH_INSTRUCTION: &str = "ssh there uses the key files of `~/.ssh` without an ssh agent: git through `GIT_SSH_COMMAND`, while plain ssh, scp and rsync take `/root` for the home there, so give them `-F ~/.ssh/config` and `user@host`. A key that needs a passphrase or is held only by an agent fails with a permission error, as does a host never connected to: then tell the user rather than retry.";

/// What [`HomeGrants::instruction`] says of git's signing.
pub const UNSIGNED_INSTRUCTION: &str =
    "Your commits and tags there are unsigned: no signing agent is reachable.";

/// The identity files ssh tries by default, by name in `~/.ssh`.
const DEFAULT_IDENTITIES: &[&str] = &[
    "id_rsa",
    "id_ecdsa",
    "id_ecdsa_sk",
    "id_ed25519",
    "id_ed25519_sk",
    "id_xmss",
    "id_dsa",
];

/// The variables a confined shell gets for the user's home files
/// ([`HomeGrants`]), over the daemon's own environment `vars`:
///
/// - always: `GIT_CONFIG_*` setting `gc.autoDetach` and
///   `maintenance.autoDetach` to `false`, so git's automatic maintenance
///   runs in the foreground instead of detaching with `setsid`, which the
///   backend's seccomp filter refuses ("fatal: setsid failed");
/// - with git's files: `GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n` turning
///   `commit.gpgsign` and `tag.gpgsign` off (they beat every file; signing
///   needs a gpg or ssh agent, which no confined command reaches);
/// - with `~/.ssh`: `GIT_SSH_COMMAND`, the daemon's own when it has one,
///   else [`ssh_command`]: inside the sandbox the command runs as uid 0,
///   so ssh takes `/root` from the passwd file for its home and ignores
///   `HOME`, and is told the user's files by path, after the user's own
///   `core.sshCommand` and its options.
#[must_use]
pub fn home_environment(
    home: &HomeGrants,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    // Always: git's automatic maintenance (after a commit, a fetch, …)
    // runs in the foreground; detached it calls `setsid`, which the
    // sandbox's seccomp filter refuses ("fatal: setsid failed").
    let mut config = vec![
        ("gc.autoDetach", "false"),
        ("maintenance.autoDetach", "false"),
    ];
    if home.git_config {
        config.extend([("commit.gpgsign", "false"), ("tag.gpgsign", "false")]);
    }
    env.insert("GIT_CONFIG_COUNT".to_string(), config.len().to_string());
    for (n, (key, value)) in config.into_iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{n}"), key.to_string());
        env.insert(format!("GIT_CONFIG_VALUE_{n}"), value.to_string());
    }
    if let Some(ssh) = &home.ssh {
        let own = vars
            .into_iter()
            .find(|(name, _)| name == "GIT_SSH_COMMAND")
            .and_then(|(_, value)| value.into_string().ok());
        env.insert(
            "GIT_SSH_COMMAND".to_string(),
            own.unwrap_or_else(|| ssh_command(ssh)),
        );
    }
    env
}

/// The ssh command line git runs in the sandbox for the user's `~/.ssh` at
/// `dir`: the user's own `core.sshCommand` (looked up with `git config`
/// at each use, as git itself would read it), else `ssh`, followed by
/// ours: the `config` (when there is one), the `known_hosts` (read-only:
/// a known host verifies, a new one is refused), each default identity
/// file that exists now, and `BatchMode` (no prompt that cannot be
/// answered; host keys are still checked). ssh takes the first value of
/// an option, so the user's `-F`, `-i` and `-o` win and ours fill in.
///
/// git runs it through `sh -c` with `"$@"` (its host and command) after
/// it: the function [`SSH_FUNCTION`] takes ours and git's as its
/// arguments and hands them, one word each, to the user's command, which
/// that shell parses as git would (its quotes kept, a `~` expanded from
/// `HOME`).
#[must_use]
pub fn ssh_command(dir: &Path) -> String {
    let mut parts = vec![SSH_FUNCTION.to_string()];
    parts.extend(ssh_options(dir));
    parts.join(" ")
}

/// The start of [`ssh_command`]: a shell function that runs the user's
/// `core.sshCommand` (or `ssh` when there is none) with its arguments
/// after it, then its call. The user's command is `eval`ed as git would
/// run it, with `"$@"` appended (so the arguments are never parsed again).
const SSH_FUNCTION: &str = "_rkat_ssh() { _rkat_c=$(git config --get core.sshCommand); [ -n \"$_rkat_c\" ] || _rkat_c=ssh; eval \"$_rkat_c\"' \"$@\"'; }; _rkat_ssh";

/// [`ssh_command`]'s options for the user's `~/.ssh` at `dir`, each one
/// shell-quoted.
fn ssh_options(dir: &Path) -> Vec<String> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    // An option's value in ssh's own quoting, so a path with spaces is one.
    let option = |name: &str, path: &Path| {
        let path = path.display().to_string();
        (!path.contains('"')).then(|| format!("-o {}", quote(&format!("{name}=\"{path}\""))))
    };
    let mut parts = Vec::new();
    let config = dir.join("config");
    if config.is_file() {
        parts.push(format!("-F {}", quote(&config.display().to_string())));
    }
    parts.extend(option("UserKnownHostsFile", &dir.join("known_hosts")));
    for name in DEFAULT_IDENTITIES {
        let file = dir.join(name);
        if file.is_file() {
            parts.extend(option("IdentityFile", &file));
        }
    }
    parts.push("-o BatchMode=yes".to_string());
    parts
}

/// How one of the user's home files fared ([`grant_home`]).
enum Granting {
    /// Granted now.
    Granted,
    /// Inside another grant already.
    Covered,
    /// Not there.
    Absent,
    /// Not grantable: why.
    Refused(String),
}

impl Granting {
    fn visible(&self) -> bool {
        matches!(self, Self::Granted | Self::Covered)
    }
}

/// Grant the directory `dir` read-only in `planned`, as the backend takes
/// it (existing, canonical, disjoint from every other grant).
fn grant_home_dir(dir: &Path, planned: &mut PlannedGrants) -> Granting {
    if std::fs::symlink_metadata(dir).is_err() {
        return Granting::Absent;
    }
    if planned
        .write
        .iter()
        .chain(&planned.read)
        .any(|grant| dir.starts_with(grant))
    {
        return Granting::Covered;
    }
    let resolved = match validate_extra(dir) {
        Ok(resolved) => resolved,
        Err(problem) => return Granting::Refused(problem.to_string()),
    };
    if let Some(other) = planned
        .write
        .iter()
        .chain(&planned.read)
        .chain(&planned.files)
        .find(|other| overlaps(&resolved, other))
    {
        return Granting::Refused(format!("overlaps the grant {}", other.display()));
    }
    planned.read.push(resolved);
    Granting::Granted
}

/// Grant the file `file` read-only in `planned`, as the backend takes it
/// ([`file_grantable`]).
fn grant_home_file(file: &Path, planned: &mut PlannedGrants) -> Granting {
    if std::fs::symlink_metadata(file).is_err() {
        return Granting::Absent;
    }
    if planned.files.iter().any(|other| other == file)
        || planned
            .write
            .iter()
            .chain(&planned.read)
            .any(|grant| file.starts_with(grant))
    {
        return Granting::Covered;
    }
    if !file_grantable(file) {
        return Granting::Refused(
            "the sandbox grants only a regular file with one hard link, or one symbolic link to such a file, in directories without links, owned by you or root"
                .to_string(),
        );
    }
    planned.files.push(file.to_path_buf());
    Granting::Granted
}

/// Grant the user's home files `extra` turns on ([`ExtraGrants::ssh_keys`],
/// [`ExtraGrants::git_config`]) in `planned`: what the shell reads, and one
/// notice for each that exists but cannot be granted.
fn grant_home(
    home: &HomePaths,
    extra: &ExtraGrants,
    planned: &mut PlannedGrants,
) -> (HomeGrants, Vec<String>) {
    let mut grants = HomeGrants::default();
    let mut notices = Vec::new();
    if extra.ssh_keys {
        let granting = grant_home_dir(&home.ssh, planned);
        if let Granting::Refused(why) = &granting {
            notices.push(format!(
                "{} is not readable in the agents' shell ({why}): ssh and git over ssh there find none of your keys (sandbox.ssh_keys = false turns this notice off)",
                home.ssh.display()
            ));
        }
        if granting.visible() {
            grants.ssh = Some(home.ssh.clone());
        }
    }
    if extra.git_config {
        grants.git_config = true;
        for (path, granting) in [
            (&home.gitconfig, grant_home_file(&home.gitconfig, planned)),
            (&home.git_dir, grant_home_dir(&home.git_dir, planned)),
        ] {
            if let Granting::Refused(why) = granting {
                notices.push(format!(
                    "{} is not readable in the agents' shell ({why}): git there does not see it (sandbox.git_config = false turns this notice off)",
                    path.display()
                ));
            }
        }
    }
    (grants, notices)
}

/// The host variables a confined command gets, by exact name (the `LC_*`
/// family comes in through [`CONFINED_ENV_PREFIXES`]):
///
/// - program lookup and identity: `PATH` (so `~/.cargo/bin` and the like
///   resolve), `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`;
/// - terminal: `TERM`, `COLORTERM`, `NO_COLOR`;
/// - home-relative tool directories: `CARGO_HOME`, `RUSTUP_HOME`,
///   `RUSTUP_TOOLCHAIN`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`,
///   `XDG_DATA_HOME`;
/// - locale and time: `LANG`, `LANGUAGE`, `TZ`;
/// - TLS roots: `SSL_CERT_FILE`, `SSL_CERT_DIR`, `CURL_CA_BUNDLE`;
/// - proxies, in both spellings.
///
/// Provider API keys, cloud credentials, tokens and every other variable
/// stay outside the sandbox on purpose: a confined command sees only what
/// a build or a lookup needs.
pub const CONFINED_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "LANG",
    "LANGUAGE",
    "TZ",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
];

/// Name prefixes a confined command gets: the locale categories (`LC_ALL`,
/// `LC_CTYPE`, ...).
pub const CONFINED_ENV_PREFIXES: &[&str] = &["LC_"];

/// The curated environment of a confined command: the variables of `vars`
/// that [`CONFINED_ENV_ALLOWLIST`] names or [`CONFINED_ENV_PREFIXES`]
/// covers. A name or value that is not UTF-8 is dropped.
#[must_use]
pub fn confined_environment(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> HashMap<String, String> {
    vars.into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| {
            CONFINED_ENV_ALLOWLIST.contains(&name.as_str())
                || CONFINED_ENV_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        })
        .collect()
}

impl ConfinementPlan {
    /// Whether the agents' shell may reach the IP network: the trusted host
    /// (`off`, `external`) and a requirement with the network unrestricted
    /// (`workspace`) may; `strict` (denied) and any narrower network grant
    /// may not. `web_fetch` runs in the daemon, outside the sandbox, so it
    /// is offered only where this holds ([`shell_network`]).
    #[must_use]
    pub fn shell_network(&self) -> bool {
        shell_network(&self.shell)
    }

    /// Whether the agents may start background shell jobs: only with the
    /// shell unconfined (`off`, `external`). Meerkat 0.9.21 refuses a
    /// background command that holds any value of the shell's configured
    /// environment, which for a confined shell is the curated set
    /// [`Self::shell_env`] ([`crate::approval::policy::BackgroundJobs`]).
    #[must_use]
    pub fn background_jobs(&self) -> crate::approval::policy::BackgroundJobs {
        match self.shell {
            ShellConfinement::TrustedHost => crate::approval::policy::BackgroundJobs::Offered,
            ShellConfinement::Required { .. } => crate::approval::policy::BackgroundJobs::Sandboxed,
        }
    }

    /// The lowered requirement, `None` for `off`.
    #[must_use]
    #[cfg(test)]
    pub fn requirement(&self) -> Option<&ExecutionConfinement> {
        match &self.shell {
            ShellConfinement::Required { requirement } => Some(requirement),
            ShellConfinement::TrustedHost => None,
        }
    }
}

/// Whether a shell confined by `shell` may reach the IP network
/// ([`ConfinementPlan::shell_network`]).
#[must_use]
pub fn shell_network(shell: &ShellConfinement) -> bool {
    match shell {
        ShellConfinement::TrustedHost => true,
        ShellConfinement::Required { requirement } => matches!(
            requirement.specification().network,
            IpNetworkAccess::Unrestricted
        ),
    }
}

/// The start-up label of a mode.
#[must_use]
pub fn describe(mode: ConfinementArg) -> &'static str {
    match mode {
        ConfinementArg::Workspace => "confinement: workspace (network allowed)",
        ConfinementArg::Strict => "confinement: strict (workspace, network denied)",
        ConfinementArg::Off => "confinement: off (commands run unconfined)",
        ConfinementArg::External => {
            "confinement: external (commands run without rkat-tui's sandbox: you declared that a sandbox of your own contains rkat-tui, and rkat-tui trusts that description for the project's builds and tests and tells the classifier so)"
        }
    }
}

/// Lower `mode` over `workspace` into the shell's requirement, `None` for
/// `off`.
///
/// # Errors
///
/// [`ConfinementError`] when the requirement is invalid (a relative
/// workspace root).
#[cfg(any(test, feature = "test-support"))]
pub fn lower(
    mode: ConfinementArg,
    workspace: &Path,
    host: &HostPaths,
) -> Result<Option<ExecutionConfinement>, ConfinementError> {
    lower_with(mode, workspace, host, &ExtraGrants::default())
}

/// [`lower`] with the user's `extra` directories.
///
/// # Errors
///
/// [`ConfinementError`] when the requirement is invalid (a relative
/// workspace root) or an extra grant is not grantable.
#[cfg(any(test, feature = "test-support"))]
pub fn lower_with(
    mode: ConfinementArg,
    workspace: &Path,
    host: &HostPaths,
    extra: &ExtraGrants,
) -> Result<Option<ExecutionConfinement>, ConfinementError> {
    if matches!(mode, ConfinementArg::Off | ConfinementArg::External) {
        return Ok(None);
    }
    lower_planned(mode, workspace, plan_grants(workspace, host, extra)?)
}

/// [`lower_with`] over grants already planned.
fn lower_planned(
    mode: ConfinementArg,
    workspace: &Path,
    planned: PlannedGrants,
) -> Result<Option<ExecutionConfinement>, ConfinementError> {
    let network = match mode {
        ConfinementArg::Workspace => IpNetworkAccess::Unrestricted,
        ConfinementArg::Strict => IpNetworkAccess::Denied,
        ConfinementArg::Off | ConfinementArg::External => return Ok(None),
    };
    if !workspace.is_absolute() {
        return Err(ConfinementError::RelativeWorkspace(workspace.to_path_buf()));
    }
    let PlannedGrants {
        write, read, files, ..
    } = planned;
    let spec = ConfinementSpec {
        baseline: PlatformBaseline::CommandRuntimeV1,
        read: FilesystemAccess::Paths(
            subtrees(&write)
                .chain(subtrees(&read))
                .chain(files.into_iter().map(PathAccess::Literal))
                .collect(),
        ),
        write: FilesystemAccess::Paths(subtrees(&write).collect()),
        deny_read: Vec::new(),
        deny_write: protected(workspace),
        network,
        unix_connect: Vec::new(),
        require_descendant_termination: false,
    };
    ExecutionConfinement::try_from(spec)
        .map(Some)
        .map_err(ConfinementError::Invalid)
}

/// Each of `paths` as a subtree grant.
fn subtrees(paths: &[PathBuf]) -> impl Iterator<Item = PathAccess> + '_ {
    paths.iter().cloned().map(PathAccess::Subtree)
}

/// The workspace's own Meerkat state, kept from writes where the backend
/// supports deny lists (macOS).
#[cfg(target_os = "macos")]
fn protected(workspace: &Path) -> Vec<PathAccess> {
    vec![PathAccess::Subtree(workspace.join(".rkat"))]
}

/// The Linux backend has no deny lists.
#[cfg(not(target_os = "macos"))]
fn protected(_workspace: &Path) -> Vec<PathAccess> {
    Vec::new()
}

/// Whether this host's backend can enforce `requirement`.
pub fn check(requirement: &ExecutionConfinement) -> Result<(), ConfinementRefusal> {
    meerkat_sandbox::CompiledConfinement::compile(requirement).map(|_| ())
}

/// Lower `mode` over `workspace` and check it against this host's
/// backend. `config` is the realm config, whose `[confinement]` table only
/// earns a notice (see the module docs).
///
/// # Errors
///
/// [`ConfinementError::Unenforceable`] when this host's backend cannot
/// enforce the requirement, otherwise when the requirement or an extra
/// grant is invalid.
pub fn plan(
    mode: ConfinementArg,
    workspace: &Path,
    config: &Config,
    host: &HostPaths,
    extra: &ExtraGrants,
) -> Result<ConfinementPlan, ConfinementError> {
    // The grants are planned (and the user's validated) in every mode: the
    // approval gate is told them whether the shell is confined or not.
    let mut planned = plan_grants(workspace, host, extra)?;
    // The user's home files only where the shell is confined: unconfined,
    // it reads them anyway, and the gate is told no more than before.
    let confined = matches!(mode, ConfinementArg::Workspace | ConfinementArg::Strict);
    let (home, home_notices) = match &host.home {
        Some(paths) if confined => grant_home(paths, extra, &mut planned),
        _ => (HomeGrants::default(), Vec::new()),
    };
    let granted = planned.granted(workspace);
    let skipped = std::mem::take(&mut planned.skills_skipped);
    let requirement = lower_planned(mode, workspace, planned)?;
    let mut notices = vec![describe(mode).to_string()];
    notices.extend(home_notices);
    notices.extend(skipped.iter().map(|err| {
        format!(
            "the agent cannot read the {err}; it is not granted to the shell and the file tools, so a skill's own files there are out of the agent's reach"
        )
    }));
    if !config.confinement.is_empty() {
        notices.push(
            "the realm config's [confinement] does not decide the shell's confinement; rkat-tui confines it as --confinement selects"
                .to_string(),
        );
    }
    let Some(requirement) = requirement else {
        if mode == ConfinementArg::External {
            notices.push(
                "rkat-tui is trusting your description of the outer sandbox: it cannot check what that sandbox lets commands write or reach; the --confinement-write and tui.toml [confinement] directories are taken as its writable ones"
                    .to_string(),
            );
        } else if !extra.is_empty() {
            notices.push(
                "commands run unconfined: the --confinement-read/--confinement-write and tui.toml [confinement] directories tell only the approval gate where you allow the agent to work"
                    .to_string(),
            );
        }
        return Ok(ConfinementPlan {
            shell: ShellConfinement::TrustedHost,
            notices,
            shell_env: None,
            granted,
            home: HomeGrants::default(),
        });
    };
    check(&requirement).map_err(|source| {
        let status = HostUsernsStatus::detect();
        let exe = std::env::current_exe()
            .ok()
            .map(|exe| std::fs::canonicalize(&exe).unwrap_or(exe));
        ConfinementError::Unenforceable {
            mode: mode.name(),
            status,
            help: unenforceable_help(status, &source, exe.as_deref()),
            source,
        }
    })?;
    let mut shell_env = confined_environment(std::env::vars_os());
    shell_env.extend(home_environment(&home, std::env::vars_os()));
    Ok(ConfinementPlan {
        shell: ShellConfinement::Required { requirement },
        notices,
        shell_env: Some(shell_env),
        granted,
        home,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use meerkat_core::{ConfinementConfig, LaunchConfinement, WorkspaceNetwork};

    fn none() -> ExtraGrants {
        ExtraGrants::default()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        cache: PathBuf,
        tools: PathBuf,
        file: PathBuf,
        host: HostPaths,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let ws = root.join("ws");
        let cache = root.join("cache");
        let tools = root.join("tools");
        let file = root.join("resolv.conf");
        for d in [&ws, &cache, &tools] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&file, "nameserver 127.0.0.53\n").unwrap();
        let host = HostPaths {
            write: vec![cache.clone()],
            read: vec![tools.clone()],
            read_files: vec![file.clone()],
            home: None,
        };
        Fixture {
            _dir: dir,
            ws,
            cache,
            tools,
            file,
            host,
        }
    }

    /// Of the Cargo home only `registry/` and `git/` are writable, the rest
    /// is read only entry by entry, and the credentials are not granted at
    /// all.
    #[test]
    fn the_cargo_home_is_granted_entry_by_entry_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        for sub in ["registry", "git", "bin"] {
            std::fs::create_dir_all(home.join(sub)).unwrap();
        }
        for file in [
            "config.toml",
            "credentials.toml",
            "credentials",
            "env",
            ".package-cache",
        ] {
            std::fs::write(home.join(file), "x").unwrap();
        }
        let grants = CargoHome::of(home);
        assert_eq!(grants.write, vec![home.join("git"), home.join("registry")]);
        assert_eq!(grants.read, vec![home.join("bin")]);
        assert_eq!(
            grants.read_files,
            vec![
                home.join(".package-cache"),
                home.join("config.toml"),
                home.join("env")
            ]
        );
        // Lowered: the credentials are in no grant, the Cargo home itself
        // is not writable.
        let f = fixture();
        let host = HostPaths {
            write: grants.write.clone(),
            read: grants.read.clone(),
            read_files: grants.read_files,
            home: None,
        };
        let requirement = lower(ConfinementArg::Workspace, &f.ws, &host)
            .unwrap()
            .unwrap();
        let spec = requirement.specification();
        let canonical_home = std::fs::canonicalize(home).unwrap();
        let FilesystemAccess::Paths(read) = &spec.read else {
            panic!("{:?}", spec.read)
        };
        let FilesystemAccess::Paths(write) = &spec.write else {
            panic!("{:?}", spec.write)
        };
        for access in read.iter().chain(write) {
            let path = access.path();
            assert!(
                !path.ends_with("credentials.toml") && !path.ends_with("credentials"),
                "{path:?}"
            );
            assert_ne!(path, canonical_home.as_path());
        }
        assert!(
            write
                .iter()
                .all(|access| !access.path().starts_with(canonical_home.join("bin")))
        );
        // No Cargo home: nothing granted.
        assert_eq!(CargoHome::of(&home.join("missing")), CargoHome::default());
    }

    /// The network fact `web_fetch` is offered by: the trusted host and
    /// `workspace` have the network, `strict` and a narrower grant do not.
    #[test]
    fn the_shell_has_the_network_unless_its_sandbox_denies_it() {
        let f = fixture();
        assert!(shell_network(&ShellConfinement::TrustedHost));
        for (mode, network) in [
            (ConfinementArg::Workspace, true),
            (ConfinementArg::Strict, false),
        ] {
            let requirement = lower(mode, &f.ws, &f.host).unwrap().unwrap();
            assert_eq!(
                shell_network(&ShellConfinement::Required {
                    requirement: requirement.clone()
                }),
                network,
                "{mode:?}"
            );
            let mut narrowed = requirement.specification().clone();
            narrowed.network = IpNetworkAccess::Connect(vec!["127.0.0.1:1".parse().unwrap()]);
            let narrowed = ExecutionConfinement::try_from(narrowed).unwrap();
            assert!(!shell_network(&ShellConfinement::Required {
                requirement: narrowed
            }));
        }
    }

    #[test]
    fn each_mode_lowers_to_its_requirement() {
        let f = fixture();
        assert!(
            lower(ConfinementArg::Off, &f.ws, &f.host)
                .unwrap()
                .is_none()
        );
        for (mode, network) in [
            (ConfinementArg::Workspace, IpNetworkAccess::Unrestricted),
            (ConfinementArg::Strict, IpNetworkAccess::Denied),
        ] {
            let requirement = lower(mode, &f.ws, &f.host).unwrap().unwrap();
            let spec = requirement.specification();
            assert_eq!(spec.network, network, "{mode:?}");
            assert_eq!(
                spec.write,
                FilesystemAccess::Paths(vec![
                    PathAccess::Subtree(f.ws.clone()),
                    PathAccess::Subtree(f.cache.clone()),
                ]),
                "{mode:?}"
            );
            assert_eq!(
                spec.read,
                FilesystemAccess::Paths(vec![
                    PathAccess::Subtree(f.ws.clone()),
                    PathAccess::Subtree(f.cache.clone()),
                    PathAccess::Subtree(f.tools.clone()),
                    PathAccess::Literal(f.file.clone()),
                ]),
                "{mode:?}"
            );
            assert_eq!(spec.baseline, PlatformBaseline::CommandRuntimeV1);
            assert!(!spec.require_descendant_termination);
            // A host that cannot enforce it refuses the plan, naming the
            // refusal and the way out.
            match plan(mode, &f.ws, &Config::default(), &f.host, &none()) {
                Ok(plan) => {
                    assert_eq!(plan.requirement(), Some(&requirement));
                    assert!(plan.shell_env.is_some(), "{mode:?}");
                    assert_eq!(
                        plan.background_jobs(),
                        crate::approval::policy::BackgroundJobs::Sandboxed,
                        "{mode:?}"
                    );
                }
                Err(err @ ConfinementError::Unenforceable { .. }) => {
                    let refusal = check(&requirement).unwrap_err();
                    let reason = err.to_string();
                    assert!(reason.contains(&refusal.to_string()), "{reason}");
                    assert!(reason.contains("What blocked it"), "{reason}");
                    assert!(reason.contains("rk --no-confinement"), "{reason}");
                }
                Err(other) => panic!("unexpected error: {other}"),
            }
        }
        let off = plan(
            ConfinementArg::Off,
            &f.ws,
            &Config::default(),
            &f.host,
            &none(),
        )
        .unwrap();
        assert_eq!(off.shell, ShellConfinement::TrustedHost);
        assert_eq!(off.notices, vec![describe(ConfinementArg::Off).to_string()]);
        assert_eq!(off.shell_env, None);
        assert_eq!(
            off.background_jobs(),
            crate::approval::policy::BackgroundJobs::Offered
        );
        let external = plan(
            ConfinementArg::External,
            &f.ws,
            &Config::default(),
            &f.host,
            &none(),
        )
        .unwrap();
        assert_eq!(
            external.background_jobs(),
            crate::approval::policy::BackgroundJobs::Offered
        );
    }

    fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
            .collect()
    }

    #[test]
    fn a_confined_command_gets_the_allowlist_and_nothing_else() {
        let mut host = vars(&[
            ("PATH", "/home/u/.cargo/bin:/usr/bin"),
            ("HOME", "/home/u"),
            ("LANG", "en_US.UTF-8"),
            ("LC_ALL", "C.UTF-8"),
            ("LC_CTYPE", "en_US.UTF-8"),
            ("https_proxy", "http://proxy:3128"),
            ("SSL_CERT_FILE", "/etc/ssl/cert.pem"),
            ("ANTHROPIC_API_KEY", "sk-ant"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
            ("GITHUB_TOKEN", "ghp"),
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("BASH_ENV", "/tmp/rc"),
            ("RUSTFLAGS", "-Dwarnings"),
        ]);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            host.push((OsString::from("TERM"), OsString::from_vec(vec![0xff, 0xfe])));
        }
        let env = confined_environment(host);
        for name in [
            "PATH",
            "HOME",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "https_proxy",
            "SSL_CERT_FILE",
        ] {
            assert!(env.contains_key(name), "{name} kept");
        }
        assert_eq!(env["PATH"], "/home/u/.cargo/bin:/usr/bin");
        for name in [
            "ANTHROPIC_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "LD_PRELOAD",
            "BASH_ENV",
            "RUSTFLAGS",
            "TERM",
        ] {
            assert!(!env.contains_key(name), "{name} dropped");
        }
        assert_eq!(env.len(), 7, "{env:?}");
    }

    #[test]
    fn no_allowlisted_name_is_one_the_sandbox_refuses() {
        const REFUSED_PREFIXES: [&str; 5] = ["DYLD_", "LD_", "_RLD_", "__XPC_", "BASH_FUNC_"];
        const REFUSED_KEYS: [&str; 6] = [
            "ENV",
            "BASH_ENV",
            "SHELLOPTS",
            "BASHOPTS",
            "ZDOTDIR",
            "GLIBC_TUNABLES",
        ];
        for name in CONFINED_ENV_ALLOWLIST.iter().chain(CONFINED_ENV_PREFIXES) {
            assert!(!REFUSED_KEYS.contains(name), "{name}");
            for prefix in REFUSED_PREFIXES {
                assert!(!name.starts_with(prefix), "{name}");
                // A prefix family must not overlap a refused family either.
                assert!(!prefix.starts_with(name), "{name}");
            }
        }
    }

    #[test]
    fn grants_are_disjoint_canonical_and_off_the_baseline() {
        let f = fixture();
        let parent = f.ws.parent().unwrap().to_path_buf();
        let link = parent.join("link");
        std::os::unix::fs::symlink(&f.tools, &link).unwrap();
        let host = HostPaths {
            write: vec![f.cache.clone(), f.cache.join("inner"), parent.clone()],
            read: vec![
                f.tools.clone(),
                link,
                PathBuf::from("/usr"),
                PathBuf::from("/does/not/exist"),
            ],
            read_files: vec![f.file.clone(), PathBuf::from("/etc/ld.so.cache")],
            home: None,
        };
        let Grants { write, read, files } = grants(&f.ws, &host);
        // The workspace's parent contains every fixture path: it is the only
        // writable grant, and nothing inside it is granted again. `/usr`
        // overlaps the baseline; the link and the missing path are not
        // canonical.
        assert_eq!(write, vec![parent]);
        assert!(read.is_empty(), "{read:?}");
        assert!(files.is_empty(), "{files:?}");
        // Detected paths always satisfy the same rules.
        let Grants { write, read, files } = grants(&f.ws, &HostPaths::detect());
        let all: Vec<&PathBuf> = write.iter().chain(&read).chain(&files).collect();
        for (i, path) in all.iter().enumerate() {
            // A file grant may be a final link; its directory is canonical.
            let named = if files.contains(path) {
                let parent = std::fs::canonicalize(path.parent().unwrap()).unwrap();
                parent.join(path.file_name().unwrap())
            } else {
                std::fs::canonicalize(path).unwrap()
            };
            assert_eq!(&&named, path);
            for other in &all[i + 1..] {
                assert!(
                    !path.starts_with(other) && !other.starts_with(path),
                    "{} overlaps {}",
                    path.display(),
                    other.display()
                );
            }
        }
    }

    #[test]
    fn a_file_grant_may_be_a_final_link_to_a_regular_file_on_linux() {
        let f = fixture();
        let root = f.ws.parent().unwrap().to_path_buf();
        let etc = root.join("etc");
        let run = root.join("run");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        // The backend grants a link only where no other user can retarget
        // it, so the link's directories must not be group-writable whatever
        // the umask made them.
        let set_mode = |path: &Path, mode: u32| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(&root, 0o700);
        set_mode(&etc, 0o755);
        let target = run.join("stub-resolv.conf");
        std::fs::write(&target, "nameserver 127.0.0.53\n").unwrap();
        let link = etc.join("resolv.conf");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dir_link = etc.join("dir");
        std::os::unix::fs::symlink(&run, &dir_link).unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&etc, &alias).unwrap();
        // The rule reads every directory from `/` down, so the link is
        // granted only where the host's own are root's or this user's (a
        // build sandbox whose `/` belongs to another user refuses it; the
        // refusals below hold there all the same).
        let host_trusted = root.parent().is_some_and(only_root_or_user_can_rename_in);
        if !host_trusted {
            eprintln!(
                "SKIPPED the accepted link: a directory above the temp dir is another user's"
            );
        }
        let linux = cfg!(target_os = "linux") && host_trusted;

        assert_eq!(canonical(&link, false), linux.then(|| link.clone()));
        // A link another user could retarget (a group-writable directory) is
        // dropped, as the backend would refuse it.
        set_mode(&etc, 0o775);
        assert_eq!(canonical(&link, false), None);
        set_mode(&etc, 0o755);
        // A regular file stays grantable; a link to a directory, a file
        // reached through a symlinked directory, and a dangling link are
        // refused.
        assert_eq!(canonical(&target, false), Some(target.clone()));
        assert_eq!(canonical(&dir_link, false), None);
        assert_eq!(canonical(&alias.join("resolv.conf"), false), None);
        std::os::unix::fs::symlink(run.join("missing"), etc.join("dangling")).unwrap();
        assert_eq!(canonical(&etc.join("dangling"), false), None);

        // The link alone is granted, as a read-only file at its own path;
        // nothing of the target's directory is.
        let host = HostPaths {
            write: vec![],
            read: vec![],
            read_files: vec![link.clone()],
            home: None,
        };
        let Grants { write, read, files } = grants(&f.ws, &host);
        assert_eq!(write, vec![f.ws.clone()]);
        assert!(read.is_empty(), "{read:?}");
        assert_eq!(files, if linux { vec![link] } else { vec![] });
        let host = HostPaths {
            write: vec![root.clone()],
            ..host
        };
        let Grants { write, read, files } = grants(&f.ws, &host);
        assert_eq!(write, vec![root]);
        assert!(read.is_empty() && files.is_empty(), "{read:?} {files:?}");
    }

    fn realm_with(shell: LaunchConfinement) -> Config {
        Config {
            confinement: ConfinementConfig {
                shell: Some(shell),
                ..ConfinementConfig::default()
            },
            ..Config::default()
        }
    }

    fn workspace_preset(network: WorkspaceNetwork) -> LaunchConfinement {
        LaunchConfinement::Workspace(meerkat_core::WorkspaceConfinement {
            network,
            read: Vec::new(),
            write: Vec::new(),
        })
    }

    /// A realm config's `[confinement]` does not decide the shell's
    /// confinement: the command line does, and a notice says so.
    #[test]
    fn a_realm_confinement_table_does_not_decide_the_shell() {
        let f = fixture();
        let config = realm_with(workspace_preset(WorkspaceNetwork::Unrestricted));
        let off = plan(ConfinementArg::Off, &f.ws, &config, &f.host, &none()).unwrap();
        assert_eq!(off.shell, ShellConfinement::TrustedHost);
        assert_eq!(off.shell_env, None);
        assert!(
            off.notices
                .iter()
                .any(|n| n.contains("does not decide the shell's confinement")),
            "{:?}",
            off.notices
        );
        let plain = plan(
            ConfinementArg::Off,
            &f.ws,
            &Config::default(),
            &f.host,
            &none(),
        )
        .unwrap();
        assert_eq!(plain.notices.len(), 1, "{:?}", plain.notices);
    }

    #[test]
    fn a_relative_workspace_is_refused() {
        let err = lower(
            ConfinementArg::Workspace,
            Path::new("relative"),
            &HostPaths::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, ConfinementError::RelativeWorkspace(_)),
            "{err}"
        );
    }

    /// A fake procfs holding the three user-namespace switches.
    fn fake_proc(
        max: Option<&str>,
        clone: Option<&str>,
        apparmor: Option<&str>,
    ) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, value) in [
            ("sys/user/max_user_namespaces", max),
            ("sys/kernel/unprivileged_userns_clone", clone),
            ("sys/kernel/apparmor_restrict_unprivileged_userns", apparmor),
        ] {
            if let Some(value) = value {
                let path = dir.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("{value}\n")).unwrap();
            }
        }
        dir
    }

    #[test]
    fn userns_status_is_read_from_the_proc_switches() {
        for (max, clone, apparmor, expected) in [
            (
                Some("348787"),
                Some("1"),
                Some("1"),
                HostUsernsStatus::AppArmorRestricted,
            ),
            (
                Some("348787"),
                None,
                Some("1"),
                HostUsernsStatus::AppArmorRestricted,
            ),
            (
                Some("348787"),
                Some("0"),
                Some("1"),
                HostUsernsStatus::UnprivilegedCloneDisabled,
            ),
            (
                Some("0"),
                Some("0"),
                Some("1"),
                HostUsernsStatus::MaxNamespacesZero,
            ),
            (
                Some("348787"),
                Some("1"),
                Some("0"),
                HostUsernsStatus::NoKnownBlocker,
            ),
            (None, None, None, HostUsernsStatus::NoKnownBlocker),
        ] {
            let proc_root = fake_proc(max, clone, apparmor);
            assert_eq!(
                HostUsernsStatus::detect_in(proc_root.path()),
                expected,
                "{max:?} {clone:?} {apparmor:?}"
            );
        }
    }

    #[test]
    fn the_refusal_explains_the_blocker_the_fix_and_the_way_out() {
        let refusal = ConfinementRefusal::BackendUnavailable;
        let exe = Path::new("/opt/bin/rkat-tui");
        let apparmor =
            unenforceable_help(HostUsernsStatus::AppArmorRestricted, &refusal, Some(exe));
        for needle in [
            "apparmor_restrict_unprivileged_userns is 1",
            "sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0",
            "/etc/sysctl.d/",
            "profile rkat-tui /opt/bin/rkat-tui flags=(unconfined) {",
            "userns,",
            "sudo apparmor_parser -r /etc/apparmor.d/rkat-tui",
            "larger kernel attack surface",
            "rk --no-confinement (or --confinement=off)",
        ] {
            assert!(
                apparmor.contains(needle),
                "missing {needle:?} in:\n{apparmor}"
            );
        }
        let clone = unenforceable_help(HostUsernsStatus::UnprivilegedCloneDisabled, &refusal, None);
        assert!(
            clone.contains("sudo sysctl -w kernel.unprivileged_userns_clone=1"),
            "{clone}"
        );
        let max = unenforceable_help(HostUsernsStatus::MaxNamespacesZero, &refusal, None);
        assert!(
            max.contains("sudo sysctl -w user.max_user_namespaces="),
            "{max}"
        );
        let unknown = unenforceable_help(HostUsernsStatus::NoKnownBlocker, &refusal, None);
        assert!(unknown.contains(&refusal.to_string()), "{unknown}");
    }

    /// The user's skill directories are read-only grants of the sandbox
    /// and the gate's `skills`, never writable; one that is not grantable
    /// (here inside the workspace, or overlapping a named grant) is left
    /// out with a notice instead of refusing the start; one a named grant
    /// already holds adds nothing.
    #[test]
    fn skill_directories_are_read_only_and_never_refuse_the_start() {
        let f = fixture();
        let root = f.ws.parent().unwrap().to_path_buf();
        let (skills, named, held) = (
            root.join("skills"),
            root.join("named"),
            root.join("named/s"),
        );
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::create_dir_all(&held).unwrap();
        let inside = f.ws.join("my-skills");
        std::fs::create_dir_all(&inside).unwrap();
        let outer = root.join("outer");
        std::fs::create_dir_all(outer.join("ro")).unwrap();
        let extra = ExtraGrants {
            read: vec![outer.join("ro")],
            file: ConfinementSection {
                extra_write: vec![named],
                ..ConfinementSection::default()
            },
            skills: vec![skills.clone(), inside.clone(), held, outer],
            ..ExtraGrants::default()
        };
        let planned = plan_grants(&f.ws, &f.host, &extra).unwrap();
        assert!(planned.read.contains(&skills), "{:?}", planned.read);
        assert!(!planned.write.contains(&skills));
        assert_eq!(planned.skills, std::slice::from_ref(&skills));
        assert!(planned.user_read.iter().all(|dir| *dir != skills));
        assert_eq!(
            planned.skills_skipped.len(),
            2,
            "{:?}",
            planned.skills_skipped
        );
        assert!(
            planned.skills_skipped[0].starts_with(&format!(
                "{SKILLS_GRANT} {}: overlaps the workspace grant",
                inside.display()
            )),
            "{:?}",
            planned.skills_skipped
        );
        assert!(
            planned.skills_skipped[1].contains("overlaps the extra grant"),
            "{:?}",
            planned.skills_skipped
        );
        let granted = planned.granted(&f.ws);
        assert_eq!(granted.skills, std::slice::from_ref(&skills));
        assert!(!granted.baseline_read.contains(&skills));
        assert_eq!(
            granted.user_dir_of(&skills.join("scripts/a.sh")),
            Some(skills.as_path())
        );
        assert_eq!(
            granted.user_write_dir_of(&skills.join("scripts/a.sh")),
            None
        );
        // The plan's notice names each one left out.
        let plan = plan(
            ConfinementArg::Off,
            &f.ws,
            &Config::default(),
            &f.host,
            &extra,
        )
        .unwrap();
        assert!(
            plan.notices.iter().any(|n| n.starts_with(&format!(
                "the agent cannot read the {SKILLS_GRANT} {}",
                inside.display()
            ))),
            "{:?}",
            plan.notices
        );
        assert_eq!(plan.granted.skills, [skills]);
    }

    #[test]
    fn extra_grants_are_validated_and_take_precedence() {
        let f = fixture();
        let root = f.ws.parent().unwrap().to_path_buf();
        let extra_dir = root.join("extra");
        let data = root.join("data");
        std::fs::create_dir_all(&extra_dir).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let extra = ExtraGrants {
            read: vec![data.clone()],
            write: vec![extra_dir.clone()],
            ..ExtraGrants::default()
        };
        let Grants { write, read, files } = grants_with(&f.ws, &f.host, &extra).unwrap();
        assert_eq!(write, vec![f.ws.clone(), f.cache.clone(), extra_dir]);
        assert_eq!(read, vec![f.tools.clone(), data.clone()]);
        assert_eq!(files, vec![f.file.clone()]);
        // A detected read grant overlapping a write grant yields to it.
        let inner = f.tools.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let Grants { read, .. } = grants_with(
            &f.ws,
            &f.host,
            &ExtraGrants {
                read: Vec::new(),
                write: vec![inner.clone()],
                ..ExtraGrants::default()
            },
        )
        .unwrap();
        assert!(!read.contains(&f.tools), "{read:?}");
        // Every violation is a typed error naming the flag and the path.
        let link = root.join("link");
        std::os::unix::fs::symlink(&data, &link).unwrap();
        let file = f.file.clone();
        for (extra, expected) in [
            (
                vec![PathBuf::from("relative")],
                ExtraGrantProblem::NotAbsolute,
            ),
            (vec![root.join("missing")], ExtraGrantProblem::Missing),
            (vec![link], ExtraGrantProblem::NotCanonical(data.clone())),
            (vec![file], ExtraGrantProblem::NotADirectory),
            (vec![PathBuf::from("/proc")], ExtraGrantProblem::Reserved),
            (vec![PathBuf::from("/")], ExtraGrantProblem::Reserved),
            (
                vec![f.ws.join("..").join("ws")],
                ExtraGrantProblem::NotCanonical(f.ws.clone()),
            ),
            (
                vec![root.clone()],
                ExtraGrantProblem::OverlapsWorkspace(f.ws.clone()),
            ),
            (
                vec![data.clone(), data.clone()],
                ExtraGrantProblem::OverlapsGrant(data),
            ),
        ] {
            let err = grants_with(
                &f.ws,
                &f.host,
                &ExtraGrants {
                    read: extra.clone(),
                    write: Vec::new(),
                    ..ExtraGrants::default()
                },
            )
            .unwrap_err();
            match &err {
                ConfinementError::ExtraGrant { flag, problem, .. } => {
                    assert_eq!(*flag, "--confinement-read");
                    assert_eq!(problem, &expected, "{extra:?}");
                }
                other => panic!("unexpected error: {other}"),
            }
        }
        // A grant a detected grant already covers with that access leaves
        // the sandbox as it is and is kept as the user's, for the gate; a
        // write grant inside a read grant upgrades that part (above).
        let plain = grants(&f.ws, &f.host);
        let plain = (plain.write, plain.read, plain.files);
        for (read, write) in [
            (vec![inner], Vec::new()),
            (vec![f.tools.clone()], Vec::new()),
            (vec![f.cache.clone()], Vec::new()),
            (Vec::new(), vec![f.cache.clone()]),
        ] {
            let planned = plan_grants(
                &f.ws,
                &f.host,
                &ExtraGrants {
                    read: read.clone(),
                    write: write.clone(),
                    ..ExtraGrants::default()
                },
            )
            .unwrap();
            assert_eq!(
                (planned.write, planned.read, planned.files),
                plain.clone(),
                "{read:?} {write:?}"
            );
            assert_eq!(planned.user_read, read);
            assert_eq!(planned.user_write, write);
        }
    }

    /// `--confinement-write` naming the temp directory (the fixture's
    /// writable cache stands for it) is accepted, confined or not: the
    /// sandbox is unchanged and the gate is told the user named it.
    #[test]
    fn naming_the_temp_directory_is_accepted_confined_or_not() {
        let f = fixture();
        let extra = ExtraGrants {
            write: vec![f.cache.clone()],
            ..ExtraGrants::default()
        };
        let off = plan(
            ConfinementArg::Off,
            &f.ws,
            &Config::default(),
            &f.host,
            &extra,
        )
        .unwrap();
        assert_eq!(off.granted.user_write, vec![f.cache.clone()]);
        assert!(off.granted.baseline_write.is_empty(), "{:?}", off.granted);
        let confined = lower_with(ConfinementArg::Workspace, &f.ws, &f.host, &extra).unwrap();
        assert_eq!(
            confined,
            lower(ConfinementArg::Workspace, &f.ws, &f.host).unwrap(),
            "the sandbox is unchanged"
        );
    }

    /// Every grant is planned in every mode, for the approval gate: the
    /// defaults (the workspace left out) and the user's own apart.
    #[test]
    fn the_gate_is_told_the_grants_in_every_mode() {
        let f = fixture();
        let root = f.ws.parent().unwrap().to_path_buf();
        let data = root.join("data");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let extra = ExtraGrants {
            read: vec![data.clone()],
            write: vec![scratch.clone()],
            ..ExtraGrants::default()
        };
        let granted = plan_grants(&f.ws, &f.host, &extra).unwrap().granted(&f.ws);
        assert_eq!(granted.user_write, vec![scratch]);
        assert_eq!(granted.user_read, vec![data]);
        assert_eq!(granted.baseline_write, vec![f.cache.clone()]);
        assert_eq!(granted.baseline_read, {
            let mut read = vec![f.tools.clone(), f.file.clone()];
            read.sort();
            read
        });
        // Unconfined, the plan carries the same directories.
        let off = plan(
            ConfinementArg::Off,
            &f.ws,
            &Config::default(),
            &f.host,
            &extra,
        )
        .unwrap();
        assert_eq!(off.granted, granted);
        // Without extra grants the defaults are all there is.
        let none = plan_grants(&f.ws, &f.host, &ExtraGrants::default())
            .unwrap()
            .granted(&f.ws);
        assert_eq!(none.baseline_write, vec![f.cache]);
        assert!(none.user_write.is_empty() && none.user_read.is_empty());
    }

    #[test]
    fn extra_grants_under_off_reach_only_the_gate() {
        let f = fixture();
        let data = f.ws.parent().unwrap().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let extra = ExtraGrants {
            read: vec![data],
            write: Vec::new(),
            ..ExtraGrants::default()
        };
        // Under `off` they reach only the gate, and a notice says so.
        let off = plan(
            ConfinementArg::Off,
            &f.ws,
            &Config::default(),
            &f.host,
            &extra,
        )
        .unwrap();
        assert!(
            off.notices
                .iter()
                .any(|n| n.contains("only the approval gate")),
            "{:?}",
            off.notices
        );
    }

    #[test]
    fn a_confinement_table_parses_into_extra_grants() {
        let section: ConfinementSection =
            toml::from_str("extra_read = [\"/a\"]\nextra_write = [\"/b\"]\n").unwrap();
        let mut extra = ExtraGrants::default();
        assert!(extra.is_empty());
        extra.extend_from(&section);
        assert!(!extra.is_empty());
        assert!(extra.read.is_empty() && extra.write.is_empty());
        assert_eq!(extra.file.extra_read, vec![PathBuf::from("/a")]);
        assert_eq!(extra.file.extra_write, vec![PathBuf::from("/b")]);
        assert_eq!(extra.file.len(), 2);
        assert!(toml::from_str::<ConfinementSection>("extra = []\n").is_err());
    }

    #[test]
    fn file_grants_are_validated_and_yield_to_the_command_line() {
        let f = fixture();
        let root = f.ws.parent().unwrap().to_path_buf();
        let data = root.join("data");
        let inner = data.join("inner");
        let other = root.join("other");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let file = |read: Vec<PathBuf>, write: Vec<PathBuf>| ConfinementSection {
            extra_read: read,
            extra_write: write,
        };
        // File grants alone are granted like flags.
        let extra = ExtraGrants {
            file: file(vec![data.clone()], vec![other.clone()]),
            ..ExtraGrants::default()
        };
        let Grants { write, read, .. } = grants_with(&f.ws, &f.host, &extra).unwrap();
        assert!(write.contains(&other), "{write:?}");
        assert!(read.contains(&data), "{read:?}");
        // A flag wins over an overlapping file grant, in either direction
        // and whatever the access.
        let extra = ExtraGrants {
            write: vec![data.clone()],
            file: file(vec![data.clone(), inner.clone()], Vec::new()),
            ..ExtraGrants::default()
        };
        let Grants { write, read, .. } = grants_with(&f.ws, &f.host, &extra).unwrap();
        assert!(write.contains(&data), "{write:?}");
        assert!(!read.contains(&data) && !read.contains(&inner), "{read:?}");
        let extra = ExtraGrants {
            read: vec![inner.clone()],
            file: file(Vec::new(), vec![data.clone()]),
            ..ExtraGrants::default()
        };
        let Grants { write, read, .. } = grants_with(&f.ws, &f.host, &extra).unwrap();
        assert!(
            read.contains(&inner) && !write.contains(&data),
            "{write:?} {read:?}"
        );
        // A grant repeated across layers is granted once, with the most
        // access any layer gives.
        let extra = ExtraGrants {
            file: file(vec![data.clone(), data.clone()], vec![data.clone()]),
            ..ExtraGrants::default()
        };
        let Grants { write, read, .. } = grants_with(&f.ws, &f.host, &extra).unwrap();
        assert_eq!(write.iter().filter(|d| **d == data).count(), 1);
        assert!(!read.contains(&data));
        // Overlapping file grants and invalid ones are typed errors naming
        // the tui.toml key.
        for (extra, key, expected) in [
            (
                file(vec![data.clone(), inner], Vec::new()),
                "[confinement] extra_read",
                ExtraGrantProblem::OverlapsGrant(data),
            ),
            (
                file(Vec::new(), vec![root.join("missing")]),
                "[confinement] extra_write",
                ExtraGrantProblem::Missing,
            ),
            (
                file(vec![root.clone()], Vec::new()),
                "[confinement] extra_read",
                ExtraGrantProblem::OverlapsWorkspace(f.ws.clone()),
            ),
        ] {
            let err = grants_with(
                &f.ws,
                &f.host,
                &ExtraGrants {
                    file: extra,
                    ..ExtraGrants::default()
                },
            )
            .unwrap_err();
            match &err {
                ConfinementError::ExtraGrant { flag, problem, .. } => {
                    assert_eq!(*flag, key);
                    assert_eq!(problem, &expected);
                }
                other => panic!("unexpected error: {other}"),
            }
        }
    }

    /// A fake home beside the fixture's workspace: `~/.ssh` (a key, a
    /// config), `~/.gitconfig` and `~/.config/git/`.
    fn fake_home(f: &Fixture) -> HomePaths {
        let home = f.ws.parent().unwrap().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".config/git")).unwrap();
        std::fs::write(home.join(".ssh/id_ed25519"), "not a key").unwrap();
        std::fs::write(home.join(".ssh/config"), "Host x\n").unwrap();
        std::fs::write(home.join(".gitconfig"), "[user]\n").unwrap();
        HomePaths::under(&home, None)
    }

    fn both() -> ExtraGrants {
        ExtraGrants {
            ssh_keys: true,
            git_config: true,
            ..ExtraGrants::default()
        }
    }

    /// With the settings on, `~/.ssh`, `~/.gitconfig` and git's config
    /// directory are granted read-only, and the gate is told them as
    /// default reads, not as directories the user named (so a file tool's
    /// read there stays reviewed); off, nothing of the home is.
    #[test]
    fn the_home_files_are_read_only_grants_when_on_and_absent_when_off() {
        let f = fixture();
        let home = fake_home(&f);
        let mut planned = plan_grants(&f.ws, &f.host, &both()).unwrap();
        let (grants, notices) = grant_home(&home, &both(), &mut planned);
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(grants.ssh.as_ref(), Some(&home.ssh));
        assert!(grants.git_config);
        assert!(planned.read.contains(&home.ssh), "{planned:?}");
        assert!(planned.read.contains(&home.git_dir), "{planned:?}");
        assert!(planned.files.contains(&home.gitconfig), "{planned:?}");
        assert!(!planned.write.iter().any(|dir| home.ssh.starts_with(dir)));
        let granted = planned.granted(&f.ws);
        assert!(granted.baseline_read.contains(&home.ssh), "{granted:?}");
        assert!(granted.user_dir_of(&home.ssh.join("id_ed25519")).is_none());
        let lowered = lower_planned(ConfinementArg::Workspace, &f.ws, planned)
            .unwrap()
            .unwrap();
        let FilesystemAccess::Paths(read) = &lowered.specification().read else {
            panic!("named paths")
        };
        assert!(read.contains(&PathAccess::Subtree(home.ssh.clone())));
        assert!(read.contains(&PathAccess::Literal(home.gitconfig.clone())));

        let mut planned = plan_grants(&f.ws, &f.host, &none()).unwrap();
        let before = planned.clone();
        let (grants, notices) = grant_home(&home, &none(), &mut planned);
        assert_eq!((grants, notices.len()), (HomeGrants::default(), 0));
        assert_eq!(planned, before);
        assert_eq!(HomeGrants::default().instruction(), None);
    }

    /// What cannot be granted is left out with one notice saying why (a
    /// symbolic link on the way, a file with two hard links); a missing
    /// file is not mentioned; a file that is one symbolic link to a
    /// regular file (as dotfile managers make) is granted; one already
    /// inside another grant is readable without a grant of its own.
    #[test]
    fn a_home_file_that_cannot_be_granted_is_left_out_with_a_notice() {
        let f = fixture();
        let root = f.ws.parent().unwrap().to_path_buf();
        let home = root.join("home");
        std::fs::create_dir_all(root.join("dotfiles/ssh")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        // A link is granted only where no other user can retarget it: the
        // home and its parent must not be group-writable whatever the
        // umask made them.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(root.join("dotfiles/ssh"), home.join(".ssh")).unwrap();
        std::fs::write(root.join("dotfiles/gitconfig"), "[user]\n").unwrap();
        std::fs::hard_link(root.join("dotfiles/gitconfig"), home.join(".gitconfig")).unwrap();
        let paths = HomePaths::under(&home, None);
        let mut planned = plan_grants(&f.ws, &f.host, &none()).unwrap();
        let (grants, notices) = grant_home(&paths, &both(), &mut planned);
        assert_eq!(grants.ssh, None);
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(
            notices[0].contains("symbolic link") && notices[0].contains("sandbox.ssh_keys"),
            "{notices:?}"
        );
        assert!(
            notices[1].contains(".gitconfig") && notices[1].contains("hard link"),
            "{notices:?}"
        );
        // One link to a file with one name: granted at the link's path.
        std::fs::remove_file(home.join(".gitconfig")).unwrap();
        std::fs::remove_file(root.join("dotfiles/gitconfig")).unwrap();
        std::fs::write(root.join("dotfiles/gitconfig"), "[user]\n").unwrap();
        std::os::unix::fs::symlink(root.join("dotfiles/gitconfig"), home.join(".gitconfig"))
            .unwrap();
        let mut planned = plan_grants(&f.ws, &f.host, &none()).unwrap();
        let (_, notices) = grant_home(&paths, &both(), &mut planned);
        // As in `a_file_grant_may_be_a_final_link_to_a_regular_file_on_linux`:
        // only where the host's own directories are root's or this user's.
        if root.parent().is_some_and(only_root_or_user_can_rename_in) {
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(planned.files.contains(&paths.gitconfig), "{planned:?}");
        }
        // Inside a directory the user named: readable already.
        let real = HomePaths::under(&root.join("dotfiles"), None);
        std::fs::create_dir_all(root.join("dotfiles/.ssh")).unwrap();
        let extra = ExtraGrants {
            read: vec![root.join("dotfiles")],
            ..both()
        };
        let mut planned = plan_grants(&f.ws, &f.host, &extra).unwrap();
        let reads = planned.read.len();
        let (grants, notices) = grant_home(&real, &extra, &mut planned);
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(grants.ssh, Some(real.ssh.clone()));
        assert_eq!(planned.read.len(), reads);
    }

    /// The confined shell's variables for the home files: signing off with
    /// git's files; with `~/.ssh` a `GIT_SSH_COMMAND` naming the config,
    /// `known_hosts` and the default keys that exist, in batch mode (the
    /// daemon's own wins); never an ssh agent's socket.
    #[test]
    fn the_shell_gets_git_s_signing_off_and_an_ssh_command_for_the_home_files() {
        let f = fixture();
        let home = fake_home(&f);
        let none_vars = Vec::<(OsString, OsString)>::new;
        let git = home_environment(
            &HomeGrants {
                ssh: None,
                git_config: true,
            },
            none_vars(),
        );
        let pairs = |env: &HashMap<String, String>| {
            let count: usize = env["GIT_CONFIG_COUNT"].parse().unwrap();
            (0..count)
                .map(|n| {
                    format!(
                        "{}={}",
                        env[&format!("GIT_CONFIG_KEY_{n}")],
                        env[&format!("GIT_CONFIG_VALUE_{n}")]
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pairs(&git),
            [
                "gc.autoDetach=false",
                "maintenance.autoDetach=false",
                "commit.gpgsign=false",
                "tag.gpgsign=false"
            ]
        );
        assert!(!git.contains_key("GIT_SSH_COMMAND"));
        let ssh = HomeGrants {
            ssh: Some(home.ssh.clone()),
            git_config: false,
        };
        let env = home_environment(&ssh, none_vars());
        let command = &env["GIT_SSH_COMMAND"];
        let dir = home.ssh.display();
        assert_eq!(
            command,
            &format!(
                "{SSH_FUNCTION} -F '{dir}/config' -o 'UserKnownHostsFile=\"{dir}/known_hosts\"' -o 'IdentityFile=\"{dir}/id_ed25519\"' -o BatchMode=yes"
            )
        );
        // Without git's files: maintenance in the foreground only.
        assert_eq!(
            pairs(&env),
            ["gc.autoDetach=false", "maintenance.autoDetach=false"]
        );
        let own = home_environment(
            &ssh,
            vec![(
                OsString::from("GIT_SSH_COMMAND"),
                OsString::from("ssh -i /k"),
            )],
        );
        assert_eq!(own["GIT_SSH_COMMAND"], "ssh -i /k");
        let curated = confined_environment(vec![
            (
                OsString::from("SSH_AUTH_SOCK"),
                OsString::from("/run/agent"),
            ),
            (OsString::from("GIT_AUTHOR_NAME"), OsString::from("x")),
        ]);
        assert!(curated.is_empty(), "{curated:?}");
        // A quote in a path stays one argument.
        let odd = f.ws.parent().unwrap().join("it's");
        std::fs::create_dir_all(&odd).unwrap();
        std::fs::write(odd.join("config"), "").unwrap();
        assert!(
            ssh_command(&odd).starts_with(&format!(
                "{SSH_FUNCTION} -F '{}/it'\\''s/config'",
                f.ws.parent().unwrap().display()
            )),
            "{}",
            ssh_command(&odd)
        );
    }

    /// The `GIT_SSH_COMMAND` run as git runs it (`sh -c '<command> "$@"'`
    /// with the host arguments), a `git` and an `ssh` of the test's own on
    /// `PATH` (the first prints a `core.sshCommand`, the second its
    /// arguments one a line): without a `core.sshCommand` it is `ssh` with
    /// ours; with one, the user's command first, its quotes kept and its
    /// `~` expanded from `HOME`, then ours, then git's, each one word even
    /// with spaces and quotes in it.
    #[test]
    fn the_ssh_command_runs_the_user_s_own_with_ours_after_it() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let root = f.ws.parent().unwrap().join("ssh command");
        let bin = root.join("bin");
        let ssh_dir = root.join("my .ssh");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(ssh_dir.join("config"), "").unwrap();
        std::fs::write(ssh_dir.join("id_ed25519"), "").unwrap();
        let script = |name: &str, body: &str| {
            let path = bin.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(
            "ssh",
            "echo \"ssh:$0\"; for a in \"$@\"; do echo \"[$a]\"; done",
        );
        let command = ssh_command(&ssh_dir);
        let run = |user: Option<&str>| {
            match user {
                Some(user) => script("git", &format!("printf '%s\\n' '{user}'")),
                None => script("git", "exit 1"),
            }
            #[allow(clippy::disallowed_methods)] // test-only: the shell git runs
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{command} \"$@\""))
                .arg(&command)
                .args(["git@host", "git-receive-pack 'it''s repo'"])
                .env(
                    "PATH",
                    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
                )
                .env("HOME", "/home/someone")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let dir = ssh_dir.display();
        let ours = format!(
            "[-F]\n[{dir}/config]\n[-o]\n[UserKnownHostsFile=\"{dir}/known_hosts\"]\n[-o]\n[IdentityFile=\"{dir}/id_ed25519\"]\n[-o]\n[BatchMode=yes]\n[git@host]\n[git-receive-pack 'it''s repo']\n"
        );
        let plain = run(None);
        assert!(plain.starts_with("ssh:"), "{plain}");
        assert!(plain.ends_with(&ours), "{plain}");
        assert_eq!(plain.lines().count(), 11, "{plain}");
        // The user's command: `~` expanded, a quoted value with a space one
        // word, and a double-quoted one.
        let user = run(Some(
            "ssh -i ~/.ssh/other_key -o \"IdentitiesOnly yes\" -o \"ProxyCommand=none\"",
        ));
        assert!(
            user.ends_with(&format!(
                "[-i]\n[/home/someone/.ssh/other_key]\n[-o]\n[IdentitiesOnly yes]\n[-o]\n[ProxyCommand=none]\n{ours}"
            )),
            "{user}"
        );
    }

    /// The agents' line on the sandbox says what holds: ssh's key files
    /// without an agent (only with `~/.ssh`), unsigned commits (only with
    /// git's files).
    #[test]
    fn the_sandbox_line_says_only_what_is_granted() {
        let line = |ssh: bool, git_config| {
            HomeGrants {
                ssh: ssh.then(|| PathBuf::from("/h/.ssh")),
                git_config,
            }
            .instruction()
        };
        assert_eq!(line(false, false), None);
        let both = line(true, true).unwrap();
        assert!(both.starts_with(SANDBOX_INSTRUCTION), "{both}");
        assert!(both.contains(SSH_INSTRUCTION) && both.contains(UNSIGNED_INSTRUCTION));
        let ssh = line(true, false).unwrap();
        assert!(!ssh.contains("unsigned"), "{ssh}");
        let git = line(false, true).unwrap();
        assert!(!git.contains("ssh"), "{git}");
        assert!(both.len() < 700, "{}", both.len());
    }
}
