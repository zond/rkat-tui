//! The user's own skill directories: `<config dir>/skills/`
//! ([`super::GlobalDirs::skills_dir`]), then the `skills.directories` of
//! the user's `tui.toml` layers ([`crate::config::registry::SKILL_DIRECTORIES`]):
//! skill sources of every agent of every workspace, ahead of the realm
//! config's repositories and the project's `.rkat/skills`.
//!
//! The engine (`meerkat_skills::resolve`) reads skills
//! from its embedded ones, the realm config's `[skills] repositories` in
//! order, and last the project's `<workspace>/.rkat/skills`; it has no
//! user-level directory. [`apply_user_skills`] is a load-time default of
//! the realm config store ([`super::RealmConfigStore`]), never written to
//! the document: when `[skills] enabled` is on, it puts a filesystem
//! repository for each of the user's directories that exists first, in
//! order: `<config dir>/skills/` under the fixed source [`user_source`]
//! named [`USER_SOURCE_NAME`], each listed one under [`listed_source`] of
//! its path, named by its path. A repository the user already has for a
//! directory is used instead of a second one (the engine refuses two
//! sources of one fingerprint without lineage); a directory listed twice,
//! or the same as `<config dir>/skills/`, is read once.
//!
//! The engine keys a skill by its source and its name, so a skill of the
//! same name in two sources is two skills, both listed. The first of the
//! user's directories holding a name wins: each later holder of it, a
//! later directory of the user's and the project's `.rkat/skills`, has the
//! name remapped to the winner's (`[skills.identity] remaps`, one per key;
//! the engine follows a chain of them). A remap across sources needs a
//! lineage edge from the remapped source to the target
//! (`SourceIdentityRegistry::build`): one `rename_or_relocate` event per
//! pair of sources, which needs no required skill list; the edges are a
//! set, so one source may have events to several targets. The engine
//! then lists only the winner's copy, and a load of a remapped key serves
//! the winner's, so a cloned repository's `.rkat/skills` cannot stand in
//! for a skill of any of the user's directories. A remap the user
//! configured for a key stays and wins (and one of ours that would close
//! a cycle with theirs is not made). The realm config's own repositories
//! are not remapped: a name one of them shares with another source is
//! listed twice, as the engine does.
//!
//! The directory is read with the engine's own filesystem source, on a
//! blocking thread, so the names and the counts `/context` shows are the
//! ones a session build lists.
//!
//! The inventory (`<available_skills>`) lists names and descriptions only
//! while there are at most `[skills] inventory_threshold` skills, 12 by
//! default, which the engine's 12 embedded skills already reach.
//! [`default_inventory_threshold`] is another load-time default: a realm
//! config that leaves the threshold at the engine's default gets
//! [`INVENTORY_BOUND`] instead, so the user's and the project's skills
//! are named too, up to a bound. Past it the inventory is counts per
//! source and the agent lists them with `skill_read`
//! ([`SkillCatalog`], `crate::tools::SkillToolDispatcher`).

use std::path::{Path, PathBuf};

use meerkat_core::Config;
use meerkat_core::skills::{
    SkillFilter, SkillKey, SkillKeyRemap, SkillName, SkillScope, SkillSource,
    SourceIdentityLineage, SourceIdentityLineageEvent, SourceUuid,
};
use meerkat_core::skills_config::{SkillRepoTransport, SkillRepositoryConfig};
use serde::{Deserialize, Serialize};

use super::GlobalDirs;

/// The inventory threshold a realm config that leaves it at the engine's
/// default gets: the engine's 12 embedded skills and 20 of the user's and
/// the project's. A listed skill costs every request about 120 bytes plus
/// its name and description (`docs/evidence.md`, "The agent opens a
/// skill"); 20 skills of one-line descriptions stay under 5 KB.
pub const INVENTORY_BOUND: usize = 32;

/// Raise `[skills] inventory_threshold` to [`INVENTORY_BOUND`] when the
/// config has the engine's default (the engine merges config layers the
/// same way: a value equal to the default counts as unset). Never written.
pub fn default_inventory_threshold(config: &mut Config) {
    let default = meerkat_core::skills_config::SkillsConfig::default().inventory_threshold;
    if config.skills.inventory_threshold == default {
        config.skills.inventory_threshold = INVENTORY_BOUND.max(default);
    }
}

/// The skill runtime a session build of the daemon makes, for the
/// agents' `skill_read` and `/context`: the daemon's factory over the
/// realm config as its store serves it now (load-time defaults applied).
pub struct SkillCatalog {
    factory: meerkat::AgentFactory,
    config: std::sync::Arc<super::RealmConfigStore>,
}

impl SkillCatalog {
    /// The catalog of `factory` (a clone of the daemon's) over `config`.
    #[must_use]
    pub fn new(
        factory: meerkat::AgentFactory,
        config: std::sync::Arc<super::RealmConfigStore>,
    ) -> Self {
        Self { factory, config }
    }

    /// The realm config as a session build reads it.
    pub async fn config(&self) -> Result<Config, String> {
        meerkat_core::ConfigStore::get(&*self.config)
            .await
            .map_err(|err| format!("the realm config could not be read: {err}"))
    }
}

impl std::fmt::Debug for SkillCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillCatalog")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl crate::tools::SkillHost for SkillCatalog {
    async fn runtime(
        &self,
    ) -> Result<Option<std::sync::Arc<meerkat_core::skills::SkillRuntime>>, String> {
        let config = self.config().await?;
        self.factory
            .build_skill_runtime(&config)
            .await
            .map_err(|err| format!("the skills could not be read: {err}"))
    }
}

/// The directory's name inside the config directory.
pub const USER_SKILLS_DIR: &str = "skills";

/// The repository name of the user's directory (the engine's source
/// name, as the embedded skills are `embedded` and the project's
/// `project`).
pub const USER_SOURCE_NAME: &str = "user";

/// The prefix of the ids of the lineage events that relate a later source
/// to the one whose copy of a name wins (see the module docs).
const LINEAGE_EVENT: &str = "rkat-tui-skills";

/// The user's directory's source id, as a uuid.
const USER_SOURCE: uuid::Uuid = uuid::Uuid::from_u128(0x6f1c_2a9e_4b37_4d05_9c1e_7a2b_5d8f_3e01);

/// The source id of the user's directory: fixed, so a skill's key
/// (`<source>/<name>`) stays the same across starts and workspaces.
#[must_use]
pub fn user_source() -> SourceUuid {
    SourceUuid::from_uuid(USER_SOURCE)
}

/// The source id of the `skills.directories` entry `dir` (expanded, as
/// written): a name-based (version 5) uuid of the path in the user
/// directory's namespace, so it is the same at every start and in every
/// workspace, and two paths never share one.
#[must_use]
pub fn listed_source(dir: &Path) -> SourceUuid {
    SourceUuid::from_uuid(uuid::Uuid::new_v5(
        &USER_SOURCE,
        dir.as_os_str().as_encoded_bytes(),
    ))
}

/// The path `path` leads to, or `path` itself while it does not exist.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Why the `skills.directories` entry `dir` is not read as one of the
/// user's directories in the workspace whose skills directory is
/// `project_skills` (`<workspace>/.rkat/skills`), or `None`: it is that
/// directory, inside it or holds it, as written or where it leads. The
/// engine finds skills at any depth below a filesystem repository, so each
/// of these would list the project's skills a second time under the
/// user's source, where they would win over the user's later directories
/// and the project's own copy (`docs/evidence.md`, "More skill
/// directories, first wins").
#[must_use]
pub fn project_overlap(dir: &Path, project_skills: &Path) -> Option<&'static str> {
    let related = |dir: &Path, project: &Path| {
        if dir == project {
            Some("it is this workspace's own .rkat/skills, which is read anyway")
        } else if dir.starts_with(project) {
            Some("it is inside this workspace's own .rkat/skills, which is read anyway")
        } else if project.starts_with(dir) {
            Some(
                "it holds this workspace's own .rkat/skills, whose skills it would list a second time",
            )
        } else {
            None
        }
    };
    // The project's directory where its workspace leads, also while
    // `.rkat/skills` does not exist yet.
    let project = match (project_skills.parent(), project_skills.file_name()) {
        (Some(rkat), Some(name)) if !project_skills.exists() => resolved(rkat).join(name),
        _ => resolved(project_skills),
    };
    related(dir, project_skills).or_else(|| related(&resolved(dir), &project))
}

/// Why the `skills.directories` entry `dir` lists no skill in the
/// workspace whose skills directory is `project_skills` (`None`: it is
/// read): it is the project's ([`project_overlap`]) or not a directory
/// ([`unusable`]). What the start-up notice and a change's warning say.
#[must_use]
pub fn skipped(dir: &Path, project_skills: &Path) -> Option<String> {
    project_overlap(dir, project_skills)
        .map(str::to_string)
        .or_else(|| unusable(dir))
}

/// The `skills.directories` entries `listed` the workspace whose skills
/// directory is `project_skills` reads as the user's: without those
/// [`project_overlap`] names (a missing one stays: it counts once it
/// exists).
#[must_use]
pub fn for_workspace(listed: Vec<PathBuf>, project_skills: &Path) -> Vec<PathBuf> {
    listed
        .into_iter()
        .filter(|dir| project_overlap(dir, project_skills).is_none())
        .collect()
}

/// Why the `skills.directories` entry `dir` lists no skill (`None`: it is
/// a directory): what the start-up notice says.
#[must_use]
pub fn unusable(dir: &Path) -> Option<String> {
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => None,
        Ok(_) => Some("it is not a directory".to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Some("there is no such directory".to_string())
        }
        Err(err) => Some(format!("it cannot be read: {err}")),
    }
}

/// The valid skills of the directory `dir`, by name, as the engine's
/// filesystem source lists them (none when it is missing). Blocking: the
/// filesystem source does its I/O synchronously inside a future that
/// needs no tokio runtime, so a plain executor runs it (a whole skill
/// runtime, whose git and HTTP sources do need tokio, goes through
/// `crate::tools::with_skill_runtime` instead).
fn listed(dir: &Path) -> Vec<SkillName> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let fs = meerkat_skills::FilesystemSkillSource::new(dir, SkillScope::User);
    futures::executor::block_on(fs.list(&SkillFilter::default()))
        .map(|skills| skills.into_iter().map(|s| s.key.skill_name).collect())
        .unwrap_or_default()
}

/// Whether the filesystem repository `repo` reads `dir`.
fn reads(repo: &SkillRepositoryConfig, dir: &Path) -> bool {
    let SkillRepoTransport::Filesystem { path } = &repo.transport else {
        return false;
    };
    same_dir(Path::new(path), dir)
}

/// Whether `a` and `b` name the same directory (as written, or where
/// they lead).
fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// One of the user's skill directories, in the order they are read: the
/// user's own `<config dir>/skills/`, then each of `skills.directories`.
#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    /// `<config dir>/skills/` (named [`USER_SOURCE_NAME`] under
    /// [`user_source`]), not an entry of `skills.directories`.
    own: bool,
}

/// The candidates of `global`'s directory and `listed`, in order, each
/// directory once (the first time it comes).
fn candidates(global: Option<&GlobalDirs>, listed: &[PathBuf]) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let own = global.map(|global| Candidate {
        path: global.skills_dir(),
        own: true,
    });
    let listed = listed.iter().map(|path| Candidate {
        path: path.clone(),
        own: false,
    });
    for candidate in own.into_iter().chain(listed) {
        if !out.iter().any(|seen| same_dir(&seen.path, &candidate.path)) {
            out.push(candidate);
        }
    }
    out
}

/// A directory a session build lists skills from, and its skill names.
struct Place {
    source: SourceUuid,
    names: Vec<SkillName>,
}

/// What [`apply_user_skills`] adds, worked out on a blocking thread.
struct Plan {
    /// The repositories to put first, in order (a directory the user has
    /// a repository for in the realm config has none here).
    repositories: Vec<SkillRepositoryConfig>,
    /// Every directory that exists, in order.
    places: Vec<Place>,
}

fn plan(repositories: &[SkillRepositoryConfig], candidates: Vec<Candidate>) -> Plan {
    let mut plan = Plan {
        repositories: Vec::new(),
        places: Vec::new(),
    };
    for Candidate { path, own } in candidates {
        if !path.is_dir() {
            continue;
        }
        let source = if let Some(theirs) = repositories.iter().find(|repo| reads(repo, &path)) {
            // The user's own record for the directory: a second one would
            // be a second source of the same fingerprint.
            theirs.source_uuid.clone()
        } else {
            let source = if own {
                user_source()
            } else {
                listed_source(&path)
            };
            // A repository of the user's under that id is theirs: a second
            // record of that id would be a source collision.
            if repositories.iter().any(|repo| repo.source_uuid == source) {
                continue;
            }
            let name = if own {
                USER_SOURCE_NAME.to_string()
            } else {
                path.display().to_string()
            };
            plan.repositories.push(SkillRepositoryConfig {
                name,
                source_uuid: source.clone(),
                transport: SkillRepoTransport::Filesystem {
                    path: path.to_string_lossy().into_owned(),
                },
            });
            source
        };
        if plan.places.iter().any(|place| place.source == source) {
            continue;
        }
        plan.places.push(Place {
            source,
            names: listed(&path),
        });
    }
    plan
}

/// Whether following `remaps` from `key` reaches `target` (a remap from
/// `target` to `key` would close a cycle).
fn reaches(remaps: &[SkillKeyRemap], key: &SkillKey, target: &SkillKey) -> bool {
    let mut at = key;
    for _ in 0..=remaps.len() {
        if at == target {
            return true;
        }
        match remaps.iter().find(|remap| &remap.from == at) {
            Some(remap) => at = &remap.to,
            None => return false,
        }
    }
    false
}

/// Give `config` the user's skill directories as its first skill
/// repositories (`<config dir>/skills/`, then `listed`, the
/// `skills.directories` in force), and on a name several of them or the
/// project hold, the first directory's copy precedence (see the module
/// docs). Nothing when `[skills] enabled` is off; a directory that does
/// not exist is left out.
pub async fn apply_user_skills(
    config: &mut Config,
    global: Option<&GlobalDirs>,
    listed: &[PathBuf],
) {
    if !config.skills.enabled {
        return;
    }
    let candidates = candidates(global, listed);
    if candidates.is_empty() {
        return;
    }
    let repositories = config.skills.repositories.clone();
    let Ok(plan) = tokio::task::spawn_blocking(move || plan(&repositories, candidates)).await
    else {
        return;
    };
    let skills = &mut config.skills;
    for (at, repository) in plan.repositories.into_iter().enumerate() {
        skills.repositories.insert(at, repository);
    }
    // The first directory holding each name, in order; then every later
    // holder of it (a later directory, the project) is remapped to it.
    let mut winners: Vec<(SkillName, SourceUuid)> = Vec::new();
    let mut remaps: Vec<SkillKeyRemap> = Vec::new();
    for place in &plan.places {
        for name in &place.names {
            match winners.iter().find(|(won, _)| won == name) {
                None => winners.push((name.clone(), place.source.clone())),
                Some((_, winner)) => remaps.push(SkillKeyRemap {
                    from: SkillKey::new(place.source.clone(), name.clone()),
                    to: SkillKey::new(winner.clone(), name.clone()),
                    reason: Some(
                        "an earlier directory of the user's has a skill of this name".to_string(),
                    ),
                }),
            }
        }
    }
    let project = SourceUuid::project_local();
    remaps.extend(winners.into_iter().map(|(name, winner)| SkillKeyRemap {
        from: SkillKey::new(project.clone(), name.clone()),
        to: SkillKey::new(winner, name),
        reason: Some("the user's own skill of this name".to_string()),
    }));
    let mut edges: Vec<(SourceUuid, SourceUuid)> = Vec::new();
    for remap in remaps {
        // A remap the user configured for that key stays and wins; one
        // that would close a cycle with theirs is not made.
        if skills
            .identity
            .remaps
            .iter()
            .any(|theirs| theirs.from == remap.from)
            || reaches(&skills.identity.remaps, &remap.to, &remap.from)
        {
            continue;
        }
        let edge = (remap.from.source_uuid.clone(), remap.to.source_uuid.clone());
        if !edges.contains(&edge) {
            edges.push(edge);
        }
        skills.identity.remaps.push(remap);
    }
    for (from, to) in edges {
        skills.identity.lineage.push(SourceIdentityLineage {
            event_id: format!("{LINEAGE_EVENT}:{from}->{to}"),
            recorded_at_unix_secs: 0,
            required_from_skills: Vec::new(),
            event: SourceIdentityLineageEvent::RenameOrRelocate { from, to },
        });
    }
}

/// Where a skills directory `/context` names is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillPlace {
    /// The user's own, `<config dir>/skills`.
    User,
    /// One of `skills.directories`.
    Listed,
    /// The project's `.rkat/skills`.
    Project,
}

/// A skills directory and the skills a session build lists from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDirectory {
    /// Whose it is.
    pub place: SkillPlace,
    pub path: PathBuf,
    /// Its valid skills (`None`: the directory does not exist).
    pub skills: Option<usize>,
}

/// The skills directories of a session build, for `/context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SkillsReport {
    /// `[skills] enabled = false`: no session loads a skill.
    Off,
    /// The user's directory (always named), each of `skills.directories`
    /// in order (named also when absent, each directory once), then the
    /// project's when it exists.
    On {
        /// The directories.
        directories: Vec<SkillDirectory>,
        /// What the inventory of a session built now lists (`None`: the
        /// skills could not be read).
        inventory: Option<Inventory>,
    },
}

/// The size of a session's skill inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    /// The skills it covers, the embedded ones included.
    pub skills: usize,
    /// `[skills] inventory_threshold`: up to this many it names each
    /// skill, above it only counts per source.
    pub threshold: usize,
}

/// The skills directories `config` (as the realm config store serves it)
/// builds with, `listed` the `skills.directories` in force, for the
/// workspace `context_root`. Blocking.
#[must_use]
pub fn report(
    config: &Config,
    global: Option<&GlobalDirs>,
    listed_dirs: &[PathBuf],
    context_root: &Path,
) -> SkillsReport {
    if !config.skills.enabled {
        return SkillsReport::Off;
    }
    let count = |dir: &Path| dir.is_dir().then(|| listed(dir).len());
    let mut directories: Vec<SkillDirectory> = candidates(global, listed_dirs)
        .into_iter()
        .map(|Candidate { path, own }| SkillDirectory {
            place: if own {
                SkillPlace::User
            } else {
                SkillPlace::Listed
            },
            skills: count(&path),
            path,
        })
        .collect();
    let project = context_root.join(".rkat").join("skills");
    if project.is_dir() {
        directories.push(SkillDirectory {
            place: SkillPlace::Project,
            skills: count(&project),
            path: project,
        });
    }
    SkillsReport::On {
        directories,
        inventory: None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn skill(dir: &Path, name: &str) {
        let dir = dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\nbody\n"),
        )
        .unwrap();
    }

    fn global(root: &Path) -> GlobalDirs {
        GlobalDirs::resolve_with(Some(root), None, None).unwrap()
    }

    #[tokio::test]
    async fn the_directory_comes_first_and_its_names_win_over_the_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(tmp.path());
        skill(&global.skills_dir(), "review");
        // Not a skill: no SKILL.md.
        std::fs::create_dir_all(global.skills_dir().join("notes")).unwrap();
        let mut config = Config::default();
        apply_user_skills(&mut config, Some(&global), &[]).await;
        let skills = &config.skills;
        assert_eq!(skills.repositories.len(), 1);
        assert_eq!(skills.repositories[0].name, USER_SOURCE_NAME);
        assert_eq!(skills.repositories[0].source_uuid, user_source());
        assert_eq!(skills.identity.remaps.len(), 1);
        let remap = &skills.identity.remaps[0];
        assert_eq!(remap.from.source_uuid, SourceUuid::project_local());
        assert_eq!(remap.to.source_uuid, user_source());
        assert_eq!(remap.to.skill_name.as_str(), "review");
        // The engine accepts the remap.
        let registry = skills.build_source_identity_registry().unwrap();
        let resolved = registry.resolve(&remap.from).unwrap();
        assert_eq!(resolved.key, remap.to);
    }

    #[tokio::test]
    async fn nothing_without_the_directory_or_with_skills_off() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(tmp.path());
        let listed = tmp.path().join("listed");
        let mut config = Config::default();
        apply_user_skills(&mut config, Some(&global), std::slice::from_ref(&listed)).await;
        assert!(config.skills.repositories.is_empty());
        skill(&global.skills_dir(), "review");
        skill(&listed, "deploy");
        config.skills.enabled = false;
        apply_user_skills(&mut config, Some(&global), std::slice::from_ref(&listed)).await;
        assert!(config.skills.repositories.is_empty());
        assert!(config.skills.identity.remaps.is_empty());
        assert!(config.skills.identity.lineage.is_empty());
        assert_eq!(
            report(&config, Some(&global), &[listed], tmp.path()),
            SkillsReport::Off
        );
    }

    /// A repository the user has for the directory is used, not doubled;
    /// a remap the user wrote for a name stays.
    #[tokio::test]
    async fn the_users_own_repository_and_remap_are_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(tmp.path());
        skill(&global.skills_dir(), "review");
        skill(&global.skills_dir(), "deploy");
        let own = SourceUuid::parse("11111111-2222-4333-8444-555555555555").unwrap();
        let mut config = Config::default();
        config.skills.repositories.push(SkillRepositoryConfig {
            name: "mine".into(),
            source_uuid: own.clone(),
            transport: SkillRepoTransport::Filesystem {
                path: global.skills_dir().to_string_lossy().into_owned(),
            },
        });
        let project_deploy = SkillKey::new(
            SourceUuid::project_local(),
            SkillName::parse("deploy").unwrap(),
        );
        config.skills.identity.remaps.push(SkillKeyRemap {
            from: project_deploy.clone(),
            to: SkillKey::new(SourceUuid::project_local(), SkillName::parse("x").unwrap()),
            reason: None,
        });
        apply_user_skills(&mut config, Some(&global), &[]).await;
        let skills = &config.skills;
        assert_eq!(skills.repositories.len(), 1);
        assert_eq!(skills.repositories[0].name, "mine");
        assert_eq!(skills.identity.remaps.len(), 2);
        let review = skills
            .identity
            .remaps
            .iter()
            .find(|remap| remap.from.skill_name.as_str() == "review")
            .unwrap();
        assert_eq!(review.to.source_uuid, own);
        assert!(
            skills
                .identity
                .remaps
                .iter()
                .any(|remap| remap.from == project_deploy && remap.to.skill_name.as_str() == "x")
        );
        skills.build_source_identity_registry().unwrap();
    }

    /// The engine's default threshold becomes the bound; a threshold the
    /// realm config sets stays.
    #[test]
    fn the_inventory_threshold_default_is_raised_to_the_bound() {
        let mut config = Config::default();
        default_inventory_threshold(&mut config);
        assert_eq!(config.skills.inventory_threshold, INVENTORY_BOUND);
        config.skills.inventory_threshold = 5;
        default_inventory_threshold(&mut config);
        assert_eq!(config.skills.inventory_threshold, 5);
    }

    #[test]
    fn the_report_counts_the_valid_skills_of_each_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let workspace = tmp.path().join("w");
        let config = Config::default();
        assert_eq!(
            report(&config, Some(&global), &[], &workspace),
            SkillsReport::On {
                directories: vec![SkillDirectory {
                    place: SkillPlace::User,
                    path: global.skills_dir(),
                    skills: None,
                }],
                inventory: None,
            }
        );
        skill(&global.skills_dir(), "review");
        skill(&global.skills_dir(), "deploy");
        // A SKILL.md whose name is not its directory's is not a skill.
        let bad = global.skills_dir().join("other");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(
            bad.join("SKILL.md"),
            "---\nname: else\ndescription: d\n---\n",
        )
        .unwrap();
        skill(&workspace.join(".rkat/skills"), "review");
        let SkillsReport::On { directories, .. } = report(&config, Some(&global), &[], &workspace)
        else {
            panic!("skills are on");
        };
        assert_eq!(directories[0].skills, Some(2));
        assert_eq!(directories[1].place, SkillPlace::Project);
        assert_eq!(directories[1].skills, Some(1));
    }

    /// The listed directories are named in order after the user's own,
    /// each once (an absent one too), before the project's.
    #[test]
    fn the_report_names_the_listed_directories_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let workspace = tmp.path().join("w");
        let (a, b, gone) = (
            tmp.path().join("a"),
            tmp.path().join("b"),
            tmp.path().join("gone"),
        );
        skill(&a, "one");
        skill(&b, "one");
        skill(&b, "two");
        skill(&workspace.join(".rkat/skills"), "three");
        let listed = [
            b.clone(),
            gone.clone(),
            a.clone(),
            b.join("."),
            global.skills_dir(),
        ];
        let SkillsReport::On { directories, .. } =
            report(&Config::default(), Some(&global), &listed, &workspace)
        else {
            panic!("skills are on");
        };
        let got: Vec<(SkillPlace, PathBuf, Option<usize>)> = directories
            .into_iter()
            .map(|d| (d.place, d.path, d.skills))
            .collect();
        assert_eq!(
            got,
            [
                (SkillPlace::User, global.skills_dir(), None),
                (SkillPlace::Listed, b, Some(2)),
                (SkillPlace::Listed, gone, None),
                (SkillPlace::Listed, a, Some(1)),
                (SkillPlace::Project, workspace.join(".rkat/skills"), Some(1)),
            ]
        );
    }

    /// The engine's own listing over `config` with the project
    /// `context`: each listed skill's (source name, name, description).
    async fn listing(config: &Config, context: &Path) -> Vec<(String, String, String)> {
        let source = meerkat_skills::resolve_repositories_with_roots_trusting(
            &config.skills,
            Some(context),
            None,
            None,
            &meerkat_skills::SkillHostBoundary::trusted_host(),
        )
        .await
        .unwrap()
        .unwrap();
        let mut out: Vec<(String, String, String)> = source
            .list(&SkillFilter::default())
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.key.source_uuid != SourceUuid::builtin())
            .map(|s| (s.source_name, s.key.skill_name.to_string(), s.description))
            .collect();
        out.sort();
        out
    }

    fn described(dir: &Path, name: &str, description: &str) {
        let dir = dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nbody of {description}\n"),
        )
        .unwrap();
    }

    /// The user's directory, then the listed ones in order, then the
    /// realm config's repositories: on a name several of the user's
    /// directories or the project hold, the first directory's copy is the
    /// only one the engine lists and the one it loads for every key of
    /// that name; a name of one directory only stays; the project's own
    /// names stay.
    #[tokio::test]
    async fn the_first_of_the_users_directories_wins_a_name() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let project = tmp.path().join("w");
        let realm_dir = tmp.path().join("realm-skills");
        described(&global.skills_dir(), "review", "USER-REVIEW");
        described(&a, "review", "A-REVIEW");
        described(&a, "deploy", "A-DEPLOY");
        described(&b, "deploy", "B-DEPLOY");
        described(&b, "lint", "B-LINT");
        described(&project.join(".rkat/skills"), "review", "P-REVIEW");
        described(&project.join(".rkat/skills"), "lint", "P-LINT");
        described(&project.join(".rkat/skills"), "build", "P-BUILD");
        described(&realm_dir, "notes", "REALM-NOTES");
        let realm = SourceUuid::parse("11111111-2222-4333-8444-555555555555").unwrap();
        let mut config = Config::default();
        config.skills.repositories.push(SkillRepositoryConfig {
            name: "realm".into(),
            source_uuid: realm.clone(),
            transport: SkillRepoTransport::Filesystem {
                path: realm_dir.to_string_lossy().into_owned(),
            },
        });
        apply_user_skills(&mut config, Some(&global), &[a.clone(), b.clone()]).await;
        let skills = &config.skills;
        let order: Vec<&str> = skills
            .repositories
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        let (a_name, b_name) = (a.display().to_string(), b.display().to_string());
        assert_eq!(order, [USER_SOURCE_NAME, &a_name, &b_name, "realm"]);
        assert_eq!(skills.repositories[1].source_uuid, listed_source(&a));
        assert_eq!(skills.repositories[2].source_uuid, listed_source(&b));
        // Stable and distinct.
        assert_eq!(listed_source(&a), listed_source(&tmp.path().join("a")));
        assert_ne!(listed_source(&a), listed_source(&b));
        assert_ne!(listed_source(&a), user_source());
        assert_eq!(
            listing(&config, &project).await,
            [
                (a_name.clone(), "deploy".into(), "A-DEPLOY".into()),
                (b_name.clone(), "lint".into(), "B-LINT".into()),
                ("project".into(), "build".into(), "P-BUILD".into()),
                ("realm".into(), "notes".into(), "REALM-NOTES".into()),
                (
                    USER_SOURCE_NAME.into(),
                    "review".into(),
                    "USER-REVIEW".into()
                ),
            ]
        );
        // Every key of a name resolves to the winner's.
        let registry = skills.build_source_identity_registry().unwrap();
        let name = |n: &str| SkillName::parse(n).unwrap();
        for (from, to) in [
            ((listed_source(&a), "review"), user_source()),
            ((SourceUuid::project_local(), "review"), user_source()),
            ((listed_source(&b), "deploy"), listed_source(&a)),
            ((SourceUuid::project_local(), "lint"), listed_source(&b)),
            ((SourceUuid::project_local(), "deploy"), listed_source(&a)),
        ] {
            let key = SkillKey::new(from.0, name(from.1));
            assert_eq!(
                registry.resolve(&key).unwrap().key,
                SkillKey::new(to, name(from.1))
            );
        }
        // The project source has events to three targets: one per pair.
        let mut events: Vec<&str> = skills
            .identity
            .lineage
            .iter()
            .map(|e| e.event_id.as_str())
            .collect();
        let count = events.len();
        events.dedup();
        assert_eq!(events.len(), count);
        assert_eq!(count, 5);
    }

    /// A directory the user has a realm repository for is read through
    /// that record; a directory listed twice or equal to the user's own is
    /// read once; a missing one is left out.
    #[tokio::test]
    async fn each_directory_is_read_once_through_the_users_own_record() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let project = tmp.path().join("w");
        described(&global.skills_dir(), "review", "USER-REVIEW");
        described(&a, "review", "A-REVIEW");
        described(&b, "lint", "B-LINT");
        described(&project.join(".rkat/skills"), "lint", "P-LINT");
        let own = SourceUuid::parse("11111111-2222-4333-8444-555555555555").unwrap();
        let mut config = Config::default();
        config.skills.repositories.push(SkillRepositoryConfig {
            name: "mine".into(),
            source_uuid: own.clone(),
            transport: SkillRepoTransport::Filesystem {
                path: b.to_string_lossy().into_owned(),
            },
        });
        let listed = [
            tmp.path().join("missing"),
            a.clone(),
            b.clone(),
            a.join("."),
            global.skills_dir(),
        ];
        apply_user_skills(&mut config, Some(&global), &listed).await;
        let skills = &config.skills;
        let names: Vec<&str> = skills
            .repositories
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, [USER_SOURCE_NAME, &a.display().to_string(), "mine"]);
        assert_eq!(
            listing(&config, &project).await,
            [
                ("mine".into(), "lint".into(), "B-LINT".into()),
                (
                    USER_SOURCE_NAME.into(),
                    "review".into(),
                    "USER-REVIEW".into()
                ),
            ]
        );
        let registry = skills.build_source_identity_registry().unwrap();
        let lint = SkillKey::new(
            SourceUuid::project_local(),
            SkillName::parse("lint").unwrap(),
        );
        assert_eq!(registry.resolve(&lint).unwrap().key.source_uuid, own);
    }

    /// Without the user's own directory, the first listed directory wins
    /// over the project; no config directory at all still reads the
    /// listed ones.
    #[tokio::test]
    async fn a_listed_directory_wins_over_the_project_without_the_users_own() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let project = tmp.path().join("w");
        described(&a, "review", "A-REVIEW");
        described(&project.join(".rkat/skills"), "review", "P-REVIEW");
        for global in [Some(global(&tmp.path().join("cfg"))), None] {
            let mut config = Config::default();
            apply_user_skills(&mut config, global.as_ref(), std::slice::from_ref(&a)).await;
            assert_eq!(config.skills.repositories.len(), 1);
            assert_eq!(
                listing(&config, &project).await,
                [(a.display().to_string(), "review".into(), "A-REVIEW".into())]
            );
        }
    }

    /// A remap the user wrote that ends at a key we would remap stays,
    /// and ours that would close a cycle with it is not made.
    #[tokio::test]
    async fn no_remap_closes_a_cycle_with_the_users() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let a = tmp.path().join("a");
        described(&global.skills_dir(), "review", "USER-REVIEW");
        described(&a, "review", "A-REVIEW");
        let mut config = Config::default();
        let name = SkillName::parse("review").unwrap();
        config.skills.identity.remaps.push(SkillKeyRemap {
            from: SkillKey::new(user_source(), name.clone()),
            to: SkillKey::new(listed_source(&a), name.clone()),
            reason: None,
        });
        config.skills.identity.lineage.push(SourceIdentityLineage {
            event_id: "theirs".into(),
            recorded_at_unix_secs: 0,
            required_from_skills: Vec::new(),
            event: SourceIdentityLineageEvent::RenameOrRelocate {
                from: user_source(),
                to: listed_source(&a),
            },
        });
        apply_user_skills(&mut config, Some(&global), std::slice::from_ref(&a)).await;
        let registry = config.skills.build_source_identity_registry().unwrap();
        let project = SkillKey::new(SourceUuid::project_local(), name.clone());
        assert_eq!(
            registry.resolve(&project).unwrap().key,
            SkillKey::new(listed_source(&a), name)
        );
    }

    /// What the engine does with a listed directory that is the project's
    /// own `.rkat/skills` (as written or through a link) or holds it, were
    /// it read as one of the user's: the registry builds, but the
    /// project's skills are listed under the user's source, outranking a
    /// later directory of the user's (`b`'s `deploy`); through a holder
    /// they are found below it and cannot be loaded from it.
    #[tokio::test]
    async fn the_project_s_own_directory_would_rank_as_the_user_s() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let project = tmp.path().join("w");
        let own = project.join(".rkat/skills");
        let b = tmp.path().join("b");
        described(&own, "deploy", "P-DEPLOY");
        described(&b, "deploy", "B-DEPLOY");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&own, &link).unwrap();
        for listed in [own.clone(), link, project.join(".rkat")] {
            let mut config = Config::default();
            apply_user_skills(&mut config, Some(&global), &[listed.clone(), b.clone()]).await;
            config.skills.build_source_identity_registry().unwrap();
            assert_eq!(
                listing(&config, &project).await,
                [(
                    listed.display().to_string(),
                    "deploy".into(),
                    "P-DEPLOY".into()
                )]
            );
            let source = meerkat_skills::resolve_repositories_with_roots_trusting(
                &config.skills,
                Some(&project),
                None,
                None,
                &meerkat_skills::SkillHostBoundary::trusted_host(),
            )
            .await
            .unwrap()
            .unwrap();
            let key = SkillKey::new(
                SourceUuid::project_local(),
                SkillName::parse("deploy").unwrap(),
            );
            let loaded = source.load(&key).await;
            assert_eq!(
                loaded.is_ok(),
                listed != project.join(".rkat"),
                "{listed:?}"
            );
        }
    }

    /// So a listed directory that is the project's own, inside it, or
    /// holds it, as written or through a link, is left out where the list
    /// meets the workspace, with the reason; then the project's skills
    /// are the project's and the user's later directory wins its name.
    #[tokio::test]
    async fn the_project_s_own_directory_is_not_one_of_the_user_s() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let project = tmp.path().join("w");
        let own = project.join(".rkat/skills");
        let b = tmp.path().join("b");
        described(&own, "deploy", "P-DEPLOY");
        described(&own, "build", "P-BUILD");
        described(&b, "deploy", "B-DEPLOY");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&own, &link).unwrap();
        let cases = [
            (
                own.clone(),
                "it is this workspace's own .rkat/skills, which is read anyway",
            ),
            (
                link.clone(),
                "it is this workspace's own .rkat/skills, which is read anyway",
            ),
            (
                own.join("deploy"),
                "it is inside this workspace's own .rkat/skills, which is read anyway",
            ),
            (
                project.join(".rkat"),
                "it holds this workspace's own .rkat/skills, whose skills it would list a second time",
            ),
            (
                tmp.path().to_path_buf(),
                "it holds this workspace's own .rkat/skills, whose skills it would list a second time",
            ),
        ];
        for (dir, why) in &cases {
            assert_eq!(project_overlap(dir, &own), Some(*why), "{dir:?}");
            assert_eq!(skipped(dir, &own).as_deref(), Some(*why), "{dir:?}");
        }
        // Not yet there: the same holds.
        let fresh = tmp.path().join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        assert!(
            project_overlap(&fresh.join(".rkat/skills"), &fresh.join(".rkat/skills")).is_some()
        );
        // A sibling of the workspace is the user's.
        assert_eq!(project_overlap(&b, &own), None);
        assert_eq!(skipped(&b, &own), None);
        let mut listed: Vec<PathBuf> = cases.iter().map(|(dir, _)| dir.clone()).collect();
        listed.push(b.clone());
        let listed = for_workspace(listed, &own);
        assert_eq!(listed, std::slice::from_ref(&b));
        let mut config = Config::default();
        apply_user_skills(&mut config, Some(&global), &listed).await;
        assert_eq!(
            listing(&config, &project).await,
            [
                (b.display().to_string(), "deploy".into(), "B-DEPLOY".into()),
                ("project".into(), "build".into(), "P-BUILD".into()),
            ]
        );
        // `/context` names the directory once, as the project's.
        let SkillsReport::On { directories, .. } =
            report(&config, Some(&global), &listed, &project)
        else {
            panic!("skills are on");
        };
        assert_eq!(
            directories
                .iter()
                .filter(|d| same_dir(&d.path, &own))
                .map(|d| d.place)
                .collect::<Vec<_>>(),
            [SkillPlace::Project]
        );
    }
}
