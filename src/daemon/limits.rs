//! The daemon's side of the limits on the agents' commands
//! ([`crate::config::limits`]), at its start:
//!
//! - the out-of-memory order: the daemon raises its own
//!   `/proc/self/oom_score_adj` to `limits.oom_score_adj`, and everything it
//!   starts inherits it (the engine's sandbox sets no score of its own, and
//!   its launch's init is not dumpable, so a host cannot set one for a
//!   launched command alone: lukacf/meerkat#3108). Raising needs no
//!   privilege; a score already higher stays. A score that cannot be
//!   written is one warning in the log, never a failed start;
//! - the capped scope: a daemon the client started in a systemd scope
//!   ([`crate::client::scope::SCOPE_ENV`]) reads its own cgroup's
//!   `memory.max`, `cpu.weight`, `cpu.max` and `pids.max` and logs which
//!   limits took effect; one that was asked for and is not in effect is a
//!   start-up notice. A daemon started without the scope the settings ask
//!   for logs why ([`crate::client::scope::FALLBACK_ENV`]; the client told
//!   the user already).
//!
//! Nothing here runs in a daemon started in-process (the tests' rig): only
//! [`super::run`], the binary's entry, calls [`at_start`].

use std::path::{Path, PathBuf};

use crate::client::scope::{FALLBACK_ENV, SCOPE_ENV, without_limits};
use crate::config::limits::{Limits, Memory, show_size};

/// Where a process's own out-of-memory score is.
const OOM_SCORE_FILE: &str = "/proc/self/oom_score_adj";

/// What to do about the daemon's score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OomStep {
    /// Leave it (off, or it is as high already).
    Leave,
    /// Write this score.
    Write(u64),
}

/// The step for the score `target` (`None`: off) over the `current` one
/// (`None`: unknown): the score is only ever raised.
#[must_use]
pub fn oom_step(target: Option<u64>, current: Option<i64>) -> OomStep {
    match (target, current) {
        (None, _) => OomStep::Leave,
        (Some(target), Some(current))
            if i64::try_from(target).is_ok_and(|target| current >= target) =>
        {
            OomStep::Leave
        }
        (Some(target), _) => OomStep::Write(target),
    }
}

/// Raise this process's own out-of-memory score to `target` (`None`: off)
/// where it is lower: the score written and the one before, `None` when
/// it was left alone.
///
/// # Errors
///
/// Why the score could not be written (no `/proc`, a read-only one).
pub fn raise_oom_score(target: Option<u64>) -> Result<Option<(Option<i64>, u64)>, String> {
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    let current = std::fs::read_to_string(OOM_SCORE_FILE)
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok());
    match oom_step(target, current) {
        OomStep::Leave => Ok(None),
        OomStep::Write(score) => std::fs::write(OOM_SCORE_FILE, format!("{score}\n"))
            .map(|()| Some((current, score)))
            .map_err(|err| format!("{OOM_SCORE_FILE}: {err}")),
    }
}

/// The cgroup v2 path of a `/proc/<pid>/cgroup` text (its `0::` line).
#[must_use]
pub fn own_cgroup(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|path| path.trim().to_string())
}

/// One value of a cgroup's limit file (`memory.max`, `pids.max`,
/// `cpu.weight`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupValue {
    /// No such file: its controller is not enabled for the cgroup.
    Missing,
    /// `max`: no limit.
    Max,
    /// A number.
    Value(u64),
}

/// `text` of a single-value limit file (`None`: the file is missing).
#[must_use]
pub fn cgroup_value(text: Option<&str>) -> CgroupValue {
    match text.map(str::trim) {
        None => CgroupValue::Missing,
        Some("max") => CgroupValue::Max,
        Some(value) => value
            .parse()
            .map_or(CgroupValue::Missing, CgroupValue::Value),
    }
}

/// What a cgroup's `cpu.max` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuMax {
    /// No such file, or one that does not read.
    Missing,
    /// `max <period>`: no quota.
    NoQuota,
    /// A quota, in percent of one CPU.
    Percent(u64),
}

/// `cpu.max` (`<quota> <period>` or `max <period>`; `None`: the file is
/// missing) read.
#[must_use]
pub fn cpu_max(text: Option<&str>) -> CpuMax {
    let read = || {
        let mut fields = text?.split_whitespace();
        let quota = fields.next()?;
        let period: u64 = fields.next()?.parse().ok()?;
        if quota == "max" {
            return Some(CpuMax::NoQuota);
        }
        let quota: u64 = quota.parse().ok()?;
        (period > 0).then(|| CpuMax::Percent((quota * 100).div_ceil(period)))
    };
    read().unwrap_or(CpuMax::Missing)
}

/// Which of `limits` the cgroup whose files `read` gives (by name, `None`
/// for a missing file) does not hold, each in words; on a machine of
/// `total` bytes of memory. Empty: every limit asked for is in effect.
#[must_use]
pub fn not_in_effect(
    limits: &Limits,
    total: Option<u64>,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    let missing = |file: &str, controller: &str| {
        format!(
            "its cgroup has no {file}: the user manager does not give it the {controller} controller"
        )
    };
    if let Some(memory) = limits.memory {
        let asked = memory.bytes(total);
        let label = match (memory, asked) {
            (Memory::Share(_), Some(bytes)) => {
                format!(
                    "limits.memory = {} ({})",
                    memory.written(),
                    show_size(bytes)
                )
            }
            _ => format!("limits.memory = {}", memory.written()),
        };
        match cgroup_value(read("memory.max").as_deref()) {
            CgroupValue::Missing => {
                out.push(format!("{label} ({})", missing("memory.max", "memory")));
            }
            CgroupValue::Max => out.push(format!("{label} (its memory.max is `max`)")),
            CgroupValue::Value(held) if asked.is_some_and(|asked| held > asked) => {
                out.push(format!("{label} (its memory.max is {})", show_size(held)));
            }
            CgroupValue::Value(_) => {}
        }
    }
    if let Some(weight) = limits.cpu_weight {
        let label = format!("limits.cpu_weight = {weight}");
        match cgroup_value(read("cpu.weight").as_deref()) {
            CgroupValue::Missing => out.push(format!("{label} ({})", missing("cpu.weight", "cpu"))),
            CgroupValue::Value(held) if held == weight => {}
            CgroupValue::Max => out.push(format!("{label} (its cpu.weight is `max`)")),
            CgroupValue::Value(held) => out.push(format!("{label} (its cpu.weight is {held})")),
        }
    }
    if let Some(quota) = limits.cpu_quota {
        let label = format!("limits.cpu_quota = {quota}%");
        match cpu_max(read("cpu.max").as_deref()) {
            CpuMax::Missing => out.push(format!("{label} ({})", missing("cpu.max", "cpu"))),
            CpuMax::NoQuota => out.push(format!("{label} (its cpu.max has no quota)")),
            CpuMax::Percent(held) if held.abs_diff(quota) <= 1 => {}
            CpuMax::Percent(held) => out.push(format!("{label} (its cpu.max is {held}%)")),
        }
    }
    if let Some(tasks) = limits.tasks {
        let label = format!("limits.tasks = {tasks}");
        match cgroup_value(read("pids.max").as_deref()) {
            CgroupValue::Missing => out.push(format!("{label} ({})", missing("pids.max", "pids"))),
            CgroupValue::Max => out.push(format!("{label} (its pids.max is `max`)")),
            CgroupValue::Value(held) if held > tasks => {
                out.push(format!("{label} (its pids.max is {held})"));
            }
            CgroupValue::Value(_) => {}
        }
    }
    out
}

/// The start-up notice for the limits of the scope `unit` that are not in
/// effect (`missing`, [`not_in_effect`]'s words).
#[must_use]
pub fn not_in_effect_notice(unit: &str, missing: &[String]) -> String {
    format!(
        "the daemon's systemd scope {unit} does not hold {}: the agents' commands run without {}. Set {} to `off` in your tui.toml to start without {} and without this notice",
        missing.join("; "),
        if missing.len() == 1 { "it" } else { "them" },
        if missing.len() == 1 { "it" } else { "each" },
        if missing.len() == 1 { "it" } else { "them" },
    )
}

/// The directory of this process's own cgroup (`None`: not cgroup v2).
pub(crate) fn own_cgroup_dir() -> Option<PathBuf> {
    let path = own_cgroup(&std::fs::read_to_string("/proc/self/cgroup").ok()?)?;
    Some(Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')))
}

/// At the daemon's start, under the limits of `layers`: raise its
/// out-of-memory score, log why it has no scope or which limits of its
/// scope took effect. The start-up notices (warnings) it has: limits of
/// its scope that are not in effect.
#[must_use]
pub fn at_start(layers: &crate::config::registry::Layers) -> Vec<String> {
    let limits = Limits::in_force(layers);
    match raise_oom_score(limits.oom_score_adj) {
        Ok(Some((from, to))) => tracing::info!(
            from = from.map_or_else(|| "unknown".to_string(), |from| from.to_string()),
            to,
            "raised the daemon's out-of-memory score (limits.oom_score_adj): the kernel picks it and every command it starts before the user's other programs"
        ),
        Ok(None) => {}
        Err(err) => tracing::warn!(
            "the daemon's out-of-memory score was not raised to limits.oom_score_adj = {}: {err}; the agents' commands keep the score they inherit",
            limits.oom_score_adj.unwrap_or_default()
        ),
    }
    if let Some(why) = std::env::var(FALLBACK_ENV)
        .ok()
        .filter(|why| !why.is_empty())
    {
        tracing::warn!("{}", without_limits(&why));
    }
    let Some(unit) = std::env::var(SCOPE_ENV)
        .ok()
        .filter(|unit| !unit.is_empty())
    else {
        return Vec::new();
    };
    let Some(dir) = own_cgroup_dir() else {
        let text = not_in_effect_notice(
            &unit,
            &["any limit (this process has no cgroup v2 path)".to_string()],
        );
        tracing::warn!("{text}");
        return vec![text];
    };
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    tracing::info!(
        unit,
        cgroup = %dir.display(),
        memory_max = read("memory.max").unwrap_or_default().trim(),
        memory_high = read("memory.high").unwrap_or_default().trim(),
        cpu_weight = read("cpu.weight").unwrap_or_default().trim(),
        cpu_max = read("cpu.max").unwrap_or_default().trim(),
        pids_max = read("pids.max").unwrap_or_default().trim(),
        "the daemon's systemd scope"
    );
    let missing = not_in_effect(&limits, crate::config::limits::total_memory(), &read);
    if missing.is_empty() {
        return Vec::new();
    }
    let text = not_in_effect_notice(&unit, &missing);
    tracing::warn!("{text}");
    vec![text]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::registry::Layers;

    const GIB: u64 = 1 << 30;

    /// The score is only ever raised: off leaves it, a higher one stays,
    /// an unknown one is written.
    #[test]
    fn the_score_is_only_raised() {
        assert_eq!(oom_step(None, Some(0)), OomStep::Leave);
        assert_eq!(oom_step(Some(500), Some(0)), OomStep::Write(500));
        assert_eq!(oom_step(Some(500), Some(-200)), OomStep::Write(500));
        assert_eq!(oom_step(Some(500), Some(500)), OomStep::Leave);
        assert_eq!(oom_step(Some(500), Some(800)), OomStep::Leave);
        assert_eq!(oom_step(Some(500), None), OomStep::Write(500));
    }

    #[test]
    fn the_cgroup_files_read() {
        let text =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/rkat-tui-ws1-0a0b.scope\n";
        assert_eq!(
            own_cgroup(text).as_deref(),
            Some("/user.slice/user-1000.slice/user@1000.service/app.slice/rkat-tui-ws1-0a0b.scope")
        );
        // A hybrid host lists v1 controllers first.
        assert_eq!(own_cgroup("12:memory:/x\n0::/y\n").as_deref(), Some("/y"));
        assert_eq!(own_cgroup("12:memory:/x\n"), None);
        assert_eq!(cgroup_value(Some("max\n")), CgroupValue::Max);
        assert_eq!(
            cgroup_value(Some("8589934592\n")),
            CgroupValue::Value(8 * GIB)
        );
        assert_eq!(cgroup_value(None), CgroupValue::Missing);
        assert_eq!(cpu_max(Some("200000 100000\n")), CpuMax::Percent(200));
        assert_eq!(cpu_max(Some("max 100000\n")), CpuMax::NoQuota);
        assert_eq!(cpu_max(Some("garbage")), CpuMax::Missing);
        assert_eq!(cpu_max(None), CpuMax::Missing);
    }

    /// Every limit held: nothing to say. Each one missing, unlimited or
    /// looser is named, with what the cgroup holds instead.
    #[test]
    fn a_limit_not_in_effect_is_named() {
        let limits = Limits {
            cpu_quota: Some(200),
            ..Limits::in_force(&Layers::default())
        };
        let total = Some(32 * GIB);
        let held = |file: &str| {
            Some(
                match file {
                    "memory.max" => (16 * GIB).to_string(),
                    "cpu.weight" => "20".to_string(),
                    "cpu.max" => "200000 100000".to_string(),
                    "pids.max" => "4096".to_string(),
                    _ => return None,
                } + "\n",
            )
        };
        assert!(not_in_effect(&limits, total, &held).is_empty());
        // No cpu controller (`CPUWeight` silently does nothing), no memory
        // limit, a looser task limit.
        let partial = |file: &str| match file {
            "memory.max" => Some("max\n".to_string()),
            "pids.max" => Some("10000\n".to_string()),
            _ => None,
        };
        let missing = not_in_effect(&limits, total, &partial);
        assert_eq!(
            missing,
            [
                "limits.memory = 50% (16 GiB) (its memory.max is `max`)",
                "limits.cpu_weight = 20 (its cgroup has no cpu.weight: the user manager does not give it the cpu controller)",
                "limits.cpu_quota = 200% (its cgroup has no cpu.max: the user manager does not give it the cpu controller)",
                "limits.tasks = 4096 (its pids.max is 10000)",
            ]
        );
        let notice = not_in_effect_notice("rkat-tui-ws1-0a0b", &missing[1..2]);
        assert!(
            notice.starts_with(
                "the daemon's systemd scope rkat-tui-ws1-0a0b does not hold limits.cpu_weight = 20"
            ) && notice.contains("Set it to `off` in your tui.toml"),
            "{notice}"
        );
        // A limit turned off is not looked for.
        let off = Limits {
            memory: None,
            cpu_weight: None,
            cpu_quota: None,
            tasks: None,
            ..limits
        };
        assert!(not_in_effect(&off, total, &partial).is_empty());
    }
}
