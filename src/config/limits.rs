//! `[limits]`: what keeps the agents' commands from taking the whole
//! machine. Every value here is the user's own (a project file may not set
//! one, [`super::registry::ProjectRule::Never`]) and applies when the
//! daemon starts next.
//!
//! - `limits.oom_score_adj`: the daemon raises its own out-of-memory score
//!   at start, and everything it starts (the agents' commands among them)
//!   inherits it, so under memory pressure the kernel picks them before the
//!   user's other programs ([`crate::daemon::limits`]).
//! - `limits.memory`, `limits.cpu_weight`, `limits.cpu_quota`,
//!   `limits.tasks`: the limits of the transient systemd user scope the
//!   client starts the daemon in, where a user manager is reachable
//!   (`limits.scope`; [`crate::client::scope`]).
//!
//! Each takes `off`. A value's kind is [`LimitOf`]: the registry's
//! [`super::registry::Kind::Limit`] checks and describes values through it,
//! and the file schema ([`LimitsSection`]) reads them through it.

use serde::{Deserialize, Serialize};
use toml::Value;

use super::registry::Layers;

/// The kind of value one limit takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitOf {
    /// `oom_score_adj`: 0 to 1000 (0 leaves the score alone).
    OomScore,
    /// A share of the machine's memory (`"50%"`) or a size (`"8G"`,
    /// bytes as a number).
    Memory,
    /// A CPU weight, 1 to 10000 (normal is 100).
    CpuWeight,
    /// A CPU quota as a percentage of one CPU (`"200%"`, or `200`).
    CpuQuota,
    /// The most processes and threads, at least [`MIN_TASKS`].
    Tasks,
    /// On or off (`true`, `false`, `"on"`, `"off"`).
    Switch,
}

/// The word every limit takes for none.
pub const OFF: &str = "off";

/// The least `limits.memory` takes as a size: below it the daemon itself
/// cannot run.
pub const MIN_MEMORY: u64 = 256 * MIB;

/// The fewest tasks `limits.tasks` takes: the daemon's own threads need
/// some.
pub const MIN_TASKS: u64 = 64;

/// The highest CPU weight.
pub const MAX_CPU_WEIGHT: u64 = 10_000;

/// The highest `oom_score_adj`.
pub const MAX_OOM_SCORE: u64 = 1000;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

impl LimitOf {
    /// What it takes, in words (refusals, the manual).
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::OomScore => {
                "a whole number from 0 to 1000 (0 leaves the score alone), or `off`".to_string()
            }
            Self::Memory => format!(
                "a share of the machine's memory (`\"50%\"`), a size (`\"8G\"`, `\"512M\"`; K, M, G, T are powers of 1024; at least {}), or `off`",
                show_size(MIN_MEMORY)
            ),
            Self::CpuWeight => format!(
                "a whole number from 1 to {MAX_CPU_WEIGHT} (a share under contention; normal is 100), or `off`"
            ),
            Self::CpuQuota => {
                "a percentage of one CPU (`\"200%\"` is two CPUs' time), or `off`".to_string()
            }
            Self::Tasks => format!("a whole number from {MIN_TASKS}, or `off`"),
            Self::Switch => "`true` (`on`) or `false` (`off`)".to_string(),
        }
    }

    /// `value` checked: the value as a file holds it, or what is wrong
    /// with it (without the key: [`super::registry::Setting::check`] adds
    /// it).
    ///
    /// # Errors
    ///
    /// Why the value is not one this kind takes.
    pub fn check(self, value: &Value) -> Result<Value, String> {
        self.read(value).map(|_| value.clone())
    }

    /// `value` read as this kind: `None` for off.
    fn read(self, value: &Value) -> Result<Option<Limit>, String> {
        let bad = || format!("takes {}", self.describe());
        if self == Self::Switch {
            return match value {
                Value::Boolean(on) => Ok(Some(Limit::Switch(*on))),
                Value::String(word) if word == "on" => Ok(Some(Limit::Switch(true))),
                Value::String(word) if word == OFF => Ok(Some(Limit::Switch(false))),
                _ => Err(bad()),
            };
        }
        if value.as_str() == Some(OFF) {
            return Ok(None);
        }
        let int = |value: &Value| value.as_integer().and_then(|n| u64::try_from(n).ok());
        match self {
            Self::OomScore => match int(value) {
                Some(0) => Ok(None),
                Some(n) if n <= MAX_OOM_SCORE => Ok(Some(Limit::Number(n))),
                _ => Err(bad()),
            },
            Self::CpuWeight => match int(value) {
                Some(n) if (1..=MAX_CPU_WEIGHT).contains(&n) => Ok(Some(Limit::Number(n))),
                _ => Err(bad()),
            },
            Self::Tasks => match int(value) {
                Some(n) if n >= MIN_TASKS => Ok(Some(Limit::Number(n))),
                _ => Err(bad()),
            },
            Self::CpuQuota => {
                let percent = match value {
                    Value::String(text) => percent(text),
                    other => int(other),
                };
                match percent {
                    Some(n) if n >= 1 => Ok(Some(Limit::Number(n))),
                    _ => Err(bad()),
                }
            }
            Self::Memory => match value {
                Value::String(text) => match (percent(text), parse_size(text)) {
                    (Some(share), _) if (1..=100).contains(&share) => {
                        Ok(Some(Limit::Memory(Memory::Share(share))))
                    }
                    (None, Some(bytes)) if bytes >= MIN_MEMORY => {
                        Ok(Some(Limit::Memory(Memory::Bytes(bytes))))
                    }
                    _ => Err(bad()),
                },
                other => match int(other) {
                    Some(bytes) if bytes >= MIN_MEMORY => {
                        Ok(Some(Limit::Memory(Memory::Bytes(bytes))))
                    }
                    _ => Err(bad()),
                },
            },
            Self::Switch => Err(bad()),
        }
    }

    /// `text` as typed in a command (`/set`): a whole number, a word or a
    /// boolean; checked by [`Self::check`] after.
    #[must_use]
    pub fn typed(self, text: &str) -> Value {
        let text = text.trim();
        let text = text
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .unwrap_or(text);
        if self == Self::Switch {
            match text {
                "true" | "yes" => return Value::Boolean(true),
                "false" | "no" => return Value::Boolean(false),
                _ => {}
            }
        }
        text.replace('_', "")
            .parse::<i64>()
            .map_or_else(|_| Value::String(text.to_string()), Value::Integer)
    }
}

/// One limit's value read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limit {
    Number(u64),
    Memory(Memory),
    Switch(bool),
}

/// `limits.memory` when it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    /// This percentage of the machine's memory.
    Share(u64),
    /// This many bytes.
    Bytes(u64),
}

impl Memory {
    /// The limit in bytes on a machine of `total` bytes of memory (`None`:
    /// a share where the total is unknown), whole pages (the kernel keeps
    /// `memory.max` in pages).
    #[must_use]
    pub fn bytes(self, total: Option<u64>) -> Option<u64> {
        let bytes = match self {
            Self::Bytes(bytes) => bytes,
            Self::Share(share) => {
                u64::try_from(u128::from(total?) * u128::from(share) / 100).ok()?
            }
        };
        Some(bytes / PAGE * PAGE)
    }

    /// As the setting is written (`50%`, `8G`).
    #[must_use]
    pub fn written(self) -> String {
        match self {
            Self::Share(share) => format!("{share}%"),
            Self::Bytes(bytes) => {
                for (unit, size) in [("T", TIB), ("G", GIB), ("M", MIB), ("K", KIB)] {
                    if bytes % size == 0 {
                        return format!("{}{unit}", bytes / size);
                    }
                }
                bytes.to_string()
            }
        }
    }
}

/// The page size the limits are rounded to.
const PAGE: u64 = 4096;

/// The `N` of `"N%"`.
fn percent(text: &str) -> Option<u64> {
    text.trim().strip_suffix('%')?.trim().parse().ok()
}

/// A size: digits with an optional `K`, `M`, `G` or `T` (powers of 1024;
/// `KiB`, `GB` and the like read the same).
#[must_use]
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse().ok()?;
    let unit = unit.trim().to_ascii_uppercase();
    let unit = unit
        .strip_suffix("IB")
        .or_else(|| unit.strip_suffix('B'))
        .unwrap_or(&unit);
    let scale = match unit {
        "" => 1,
        "K" => KIB,
        "M" => MIB,
        "G" => GIB,
        "T" => TIB,
        _ => return None,
    };
    number.checked_mul(scale)
}

/// `bytes` in words: `15.6 GiB`, `512 MiB` (one decimal, whole numbers
/// without it).
#[must_use]
pub fn show_size(bytes: u64) -> String {
    for (unit, size) in [("TiB", TIB), ("GiB", GIB), ("MiB", MIB), ("KiB", KIB)] {
        if bytes >= size {
            let tenths = (u128::from(bytes) * 10 + u128::from(size) / 2) / u128::from(size);
            return if tenths % 10 == 0 {
                format!("{} {unit}", tenths / 10)
            } else {
                format!("{}.{} {unit}", tenths / 10, tenths % 10)
            };
        }
    }
    format!("{bytes} B")
}

/// The limits in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The daemon's own `oom_score_adj` (`None`: left alone).
    pub oom_score_adj: Option<u64>,
    /// The scope's memory limit.
    pub memory: Option<Memory>,
    /// The scope's CPU weight.
    pub cpu_weight: Option<u64>,
    /// The scope's CPU quota, in percent of one CPU.
    pub cpu_quota: Option<u64>,
    /// The scope's most tasks.
    pub tasks: Option<u64>,
    /// Whether the client starts the daemon in a scope at all.
    pub scope: bool,
}

/// The keys of the limits, as the registry declares them.
pub const KEYS: [(&str, LimitOf); 6] = [
    ("limits.oom_score_adj", LimitOf::OomScore),
    ("limits.memory", LimitOf::Memory),
    ("limits.cpu_weight", LimitOf::CpuWeight),
    ("limits.cpu_quota", LimitOf::CpuQuota),
    ("limits.tasks", LimitOf::Tasks),
    ("limits.scope", LimitOf::Switch),
];

impl Limits {
    /// The limits in force over `layers` (a value that does not read, which
    /// the layering refuses before, as its default).
    #[must_use]
    pub fn in_force(layers: &Layers) -> Self {
        let read = |key: &str| {
            let setting = super::registry::Setting::find(key)?;
            let super::registry::Kind::Limit(of) = setting.kind else {
                return None;
            };
            let value = setting
                .resolve(layers)
                .value
                .filter(|value| of.read(value).is_ok())
                .or_else(|| setting.default.value())?;
            of.read(&value).ok().flatten()
        };
        let number = |key| match read(key) {
            Some(Limit::Number(n)) => Some(n),
            _ => None,
        };
        Self {
            oom_score_adj: number("limits.oom_score_adj"),
            memory: match read("limits.memory") {
                Some(Limit::Memory(memory)) => Some(memory),
                _ => None,
            },
            cpu_weight: number("limits.cpu_weight"),
            cpu_quota: number("limits.cpu_quota"),
            tasks: number("limits.tasks"),
            scope: !matches!(read("limits.scope"), Some(Limit::Switch(false))),
        }
    }

    /// Whether any limit of the scope is on (none: the scope is not
    /// needed).
    #[must_use]
    pub fn any_scoped(&self) -> bool {
        self.memory.is_some()
            || self.cpu_weight.is_some()
            || self.cpu_quota.is_some()
            || self.tasks.is_some()
    }

    /// The value of the limit `key` as the settings show it (`off` for
    /// none): what [`Self::in_force`] read.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn value(&self, key: &str) -> Option<Value> {
        let number = |n: Option<u64>| {
            n.map_or_else(
                || Value::String(OFF.into()),
                |n| Value::Integer(i64::try_from(n).unwrap_or(i64::MAX)),
            )
        };
        Some(match key {
            "limits.oom_score_adj" => number(self.oom_score_adj),
            "limits.memory" => {
                Value::String(self.memory.map_or_else(|| OFF.to_string(), Memory::written))
            }
            "limits.cpu_weight" => number(self.cpu_weight),
            "limits.cpu_quota" => Value::String(
                self.cpu_quota
                    .map_or_else(|| OFF.to_string(), |n| format!("{n}%")),
            ),
            "limits.tasks" => number(self.tasks),
            "limits.scope" => Value::Boolean(self.scope),
            _ => return None,
        })
    }
}

/// The machine's memory: `MemTotal` of `/proc/meminfo`, in bytes.
#[must_use]
pub fn total_memory() -> Option<u64> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// `MemTotal` of a `/proc/meminfo` text, in bytes.
#[must_use]
pub fn parse_meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
    let mut fields = line["MemTotal:".len()..].split_whitespace();
    let number: u64 = fields.next()?.parse().ok()?;
    match fields.next() {
        Some("kB") => number.checked_mul(KIB),
        None => Some(number),
        Some(_) => None,
    }
}

/// `[limits]` of a rules file: each value as written, checked as its
/// [`LimitOf`] reads it when the file is read (so a file with a bad value
/// does not load, as a bad value of any other setting does not).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawLimits")]
pub struct LimitsSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oom_score_adj: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_weight: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_quota: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Value>,
}

/// [`LimitsSection`] as read, before its check.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    #[serde(default)]
    oom_score_adj: Option<Value>,
    #[serde(default)]
    memory: Option<Value>,
    #[serde(default)]
    cpu_weight: Option<Value>,
    #[serde(default)]
    cpu_quota: Option<Value>,
    #[serde(default)]
    tasks: Option<Value>,
    #[serde(default)]
    scope: Option<Value>,
}

impl TryFrom<RawLimits> for LimitsSection {
    type Error = String;

    fn try_from(raw: RawLimits) -> Result<Self, String> {
        let section = Self {
            oom_score_adj: raw.oom_score_adj,
            memory: raw.memory,
            cpu_weight: raw.cpu_weight,
            cpu_quota: raw.cpu_quota,
            tasks: raw.tasks,
            scope: raw.scope,
        };
        let values = [
            &section.oom_score_adj,
            &section.memory,
            &section.cpu_weight,
            &section.cpu_quota,
            &section.tasks,
            &section.scope,
        ];
        for ((key, of), value) in KEYS.iter().zip(values) {
            if let Some(value) = value {
                of.check(value).map_err(|why| format!("{key} {why}"))?;
            }
        }
        Ok(section)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::registry::{Layers, Setting, put};

    fn text(s: &str) -> Value {
        Value::String(s.to_string())
    }

    /// Each kind takes its values and `off`, and refuses the rest with what
    /// it takes.
    #[test]
    fn each_limit_takes_its_values_and_off() {
        let ok = |of: LimitOf, value: Value| of.check(&value).is_ok();
        for of in [
            LimitOf::OomScore,
            LimitOf::Memory,
            LimitOf::CpuWeight,
            LimitOf::CpuQuota,
            LimitOf::Tasks,
            LimitOf::Switch,
        ] {
            assert!(ok(of, text("off")), "{of:?}");
            assert!(!ok(of, text("lots")), "{of:?}");
        }
        assert!(ok(LimitOf::OomScore, Value::Integer(1000)));
        assert!(ok(LimitOf::OomScore, Value::Integer(0)));
        assert!(!ok(LimitOf::OomScore, Value::Integer(1001)));
        assert!(!ok(LimitOf::OomScore, Value::Integer(-100)));
        for good in ["50%", "100%", "8G", "512M", "8GiB", "16 GB", "1T"] {
            assert!(ok(LimitOf::Memory, text(good)), "{good}");
        }
        for bad in ["0%", "101%", "100M", "8X", "%", "G"] {
            assert!(!ok(LimitOf::Memory, text(bad)), "{bad}");
        }
        assert!(ok(LimitOf::Memory, Value::Integer(1 << 30)));
        assert!(!ok(LimitOf::Memory, Value::Integer(1000)));
        assert!(ok(LimitOf::CpuWeight, Value::Integer(20)));
        assert!(!ok(LimitOf::CpuWeight, Value::Integer(0)));
        assert!(!ok(LimitOf::CpuWeight, Value::Integer(10_001)));
        assert!(ok(LimitOf::CpuQuota, text("250%")));
        assert!(ok(LimitOf::CpuQuota, Value::Integer(50)));
        assert!(!ok(LimitOf::CpuQuota, text("0%")));
        assert!(ok(LimitOf::Tasks, Value::Integer(4096)));
        assert!(!ok(LimitOf::Tasks, Value::Integer(10)));
        assert!(ok(LimitOf::Switch, Value::Boolean(false)));
        assert!(ok(LimitOf::Switch, text("on")));
        let refused = LimitOf::Memory.check(&text("101%")).unwrap_err();
        assert!(
            refused.contains("a share of the machine's memory"),
            "{refused}"
        );
    }

    #[test]
    fn sizes_and_shares_read_as_bytes_in_whole_pages() {
        assert_eq!(parse_size("8G"), Some(8 * GIB));
        assert_eq!(parse_size("8GiB"), Some(8 * GIB));
        assert_eq!(parse_size("512m"), Some(512 * MIB));
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size("1.5G"), None);
        assert_eq!(Memory::Bytes(8 * GIB).bytes(None), Some(8 * GIB));
        assert_eq!(Memory::Share(50).bytes(None), None);
        let total = 32 * GIB + 123;
        let half = Memory::Share(50).bytes(Some(total)).unwrap();
        assert_eq!(half % PAGE, 0);
        assert!(half <= total / 2 && half > total / 2 - PAGE * 100, "{half}");
        assert_eq!(Memory::Bytes(8 * GIB).written(), "8G");
        assert_eq!(Memory::Bytes(1536 * MIB).written(), "1536M");
        assert_eq!(Memory::Share(25).written(), "25%");
        assert_eq!(show_size(16_750_372_454), "15.6 GiB");
        assert_eq!(show_size(8 * GIB), "8 GiB");
        assert_eq!(show_size(512 * MIB), "512 MiB");
    }

    #[test]
    fn meminfo_gives_the_machines_memory() {
        let text = "MemTotal:       32617948 kB\nMemFree:  1 kB\n";
        assert_eq!(parse_meminfo(text), Some(32_617_948 * 1024));
        assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
    }

    /// With no layer: the score 500, half the memory, weight 20, no quota,
    /// 4096 tasks, in a scope. Each turned off reads as none.
    #[test]
    fn the_defaults_and_off() {
        let limits = Limits::in_force(&Layers::default());
        assert_eq!(
            limits,
            Limits {
                oom_score_adj: Some(500),
                memory: Some(Memory::Share(50)),
                cpu_weight: Some(20),
                cpu_quota: None,
                tasks: Some(4096),
                scope: true,
            }
        );
        assert!(limits.any_scoped());
        let mut layers = Layers::default();
        for (key, _) in KEYS {
            put(&mut layers.user, key, Some(text("off")));
        }
        let off = Limits::in_force(&layers);
        assert_eq!(
            off,
            Limits {
                oom_score_adj: None,
                memory: None,
                cpu_weight: None,
                cpu_quota: None,
                tasks: None,
                scope: false,
            }
        );
        assert!(!off.any_scoped());
        // 0 leaves the score alone too.
        put(
            &mut layers.user,
            "limits.oom_score_adj",
            Some(Value::Integer(0)),
        );
        assert_eq!(Limits::in_force(&layers).oom_score_adj, None);
    }

    /// A project's `.rkat/tui.toml` (which a cloned repository writes)
    /// sets none of them: each stays the user's (here the default), and
    /// the layering says it ignored the section.
    #[test]
    fn a_project_file_cannot_set_the_limits() {
        let mut project = toml::Table::new();
        put(
            &mut project,
            "limits.oom_score_adj",
            Some(Value::Integer(1)),
        );
        put(&mut project, "limits.memory", Some(text("off")));
        put(
            &mut project,
            "limits.cpu_weight",
            Some(Value::Integer(10_000)),
        );
        put(&mut project, "limits.cpu_quota", Some(text("off")));
        put(&mut project, "limits.tasks", Some(text("off")));
        put(&mut project, "limits.scope", Some(Value::Boolean(false)));
        let layers = Layers {
            project: project.clone(),
            ..Layers::default()
        };
        assert_eq!(
            Limits::in_force(&layers),
            Limits::in_force(&Layers::default())
        );
        for (key, _) in KEYS {
            assert_eq!(
                Setting::find(key).unwrap().project,
                crate::config::registry::ProjectRule::Never,
                "{key}"
            );
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(crate::config::RULES_FILE_NAME),
            toml::to_string(&project).unwrap(),
        )
        .unwrap();
        let layered =
            crate::config::load_layered_with(&tmp.path().join("r"), None, &dir, None).unwrap();
        assert_eq!(
            Limits::in_force(&layered.layers),
            Limits::in_force(&Layers::default())
        );
        assert!(
            layered
                .notices
                .iter()
                .any(|notice| notice.to_string().starts_with("ignored [limits]")),
            "{:?}",
            layered.notices
        );
    }

    /// A file with a value a limit does not take does not load; `--set`
    /// and `/set` take the words and numbers.
    #[test]
    fn a_bad_value_is_refused_where_it_is_read() {
        let file: Result<crate::config::RulesFile, _> =
            toml::from_str("[limits]\nmemory = \"lots\"\n");
        let err = file.unwrap_err().to_string();
        assert!(err.contains("limits.memory takes"), "{err}");
        let file: Result<crate::config::RulesFile, _> = toml::from_str("[limits]\nnice = 3\n");
        assert!(file.is_err());
        let set = |key: &str, text: &str| Setting::find(key).unwrap().parse(text);
        assert_eq!(set("limits.memory", "8G"), Ok(text("8G")));
        assert_eq!(set("limits.memory", "off"), Ok(text("off")));
        assert_eq!(set("limits.tasks", "2_048"), Ok(Value::Integer(2048)));
        assert_eq!(set("limits.scope", "off"), Ok(text("off")));
        assert_eq!(set("limits.scope", "false"), Ok(Value::Boolean(false)));
        assert!(
            set("limits.cpu_weight", "0")
                .unwrap_err()
                .contains("limits.cpu_weight")
        );
        let overlay = crate::overlay::parse_set("limits.memory=25%").unwrap();
        assert_eq!(
            crate::config::registry::lookup(&overlay, "limits.memory"),
            Some(&text("25%"))
        );
    }
}
