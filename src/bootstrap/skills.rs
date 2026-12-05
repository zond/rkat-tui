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
//! The engine reads each of the user's directories through a converted
//! copy ([`mirror`]): a skill written for Claude, whose frontmatter the
//! engine's parser refuses, is listed too. The repository's source id and
//! name stay the original directory's; its path is the copy's,
//! `<realm>/skills-mirror/<source uuid>/`, rebuilt at every read of the
//! realm config (each session build, `skill_read`, `/context`). A
//! directory the user has a realm config repository for is read by the
//! engine as it is, without a copy.
//!
//! The copies are listed with the engine's own filesystem source, on a
//! blocking thread, so the names and the counts `/context` shows are the
//! ones a session build lists.
//!
//! The agent may read the user's directories ([`reach`]): the confinement
//! plan grants each read-only (`super::confinement::ExtraGrants::skills`),
//! so a skill's own scripts and references are in its reach.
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

pub mod call;
pub mod mirror;

pub use mirror::{LeftOut, MIRROR_DIR, Mirror, left_out, left_out_text};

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

    fn user_only(&self) -> Vec<mirror::Mirrored> {
        self.config
            .skills_mirror()
            .mirrored()
            .into_iter()
            .filter(|skill| !skill.invocation.model)
            .collect()
    }
}

impl SkillCatalog {
    /// Every skill a slash call can name, in the order the first of a
    /// name wins: the user's directories' (in order), then the
    /// inventory's other skills (embedded, the realm config's
    /// repositories, the project's `.rkat/skills`), then the project's
    /// `.claude/skills`, each with who may start it; a skill only the user
    /// may start included. The skills are read anew.
    ///
    /// # Errors
    ///
    /// The engine's listing error, in words.
    pub async fn callable(self: &std::sync::Arc<Self>) -> Result<Vec<CallableSkill>, String> {
        let host = std::sync::Arc::clone(self) as std::sync::Arc<dyn crate::tools::SkillHost>;
        let listed = crate::tools::with_skill_runtime(&host, |runtime| async move {
            match runtime {
                Some(runtime) => crate::tools::listed_skills(&runtime).await,
                None => Ok(Vec::new()),
            }
        })
        .await?;
        let mirrored = self.config.skills_mirror().mirrored();
        Ok(callable(&listed, &mirrored))
    }
}

/// A skill a slash call can name (`rkat/skills`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallableSkill {
    pub name: String,
    /// Its source's name, as `skill_read`'s `source` takes it.
    pub source: String,
    pub description: String,
    /// Who may start it.
    pub invocation: mirror::Invocation,
}

/// The skills of `listed` (the inventory's, in the engine's order) and
/// `mirrored` (the mirror's winners, in rank order) as a slash call names
/// them: the user's mirrored skills first, then the inventory's others,
/// then the project's `.claude/skills` (see [`SkillCatalog::callable`]).
#[must_use]
pub fn callable(
    listed: &[meerkat_core::skills::SkillDescriptor],
    mirrored: &[mirror::Mirrored],
) -> Vec<CallableSkill> {
    let of_mirror = |skill: &mirror::Mirrored| CallableSkill {
        name: skill.key.skill_name.to_string(),
        source: skill.source_name.clone(),
        description: skill.description.clone(),
        invocation: skill.invocation.clone(),
    };
    let mut out: Vec<CallableSkill> = mirrored
        .iter()
        .filter(|skill| !skill.project)
        .map(of_mirror)
        .collect();
    out.extend(
        listed
            .iter()
            .filter(|skill| !mirrored.iter().any(|m| m.key == skill.key))
            .map(|skill| CallableSkill {
                name: skill.key.skill_name.to_string(),
                source: if skill.source_name.is_empty() {
                    skill.key.source_uuid.to_string()
                } else {
                    skill.source_name.clone()
                },
                description: skill.description.clone(),
                invocation: mirror::Invocation::default(),
            }),
    );
    out.extend(mirrored.iter().filter(|skill| skill.project).map(of_mirror));
    out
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
/// first two would list the project's skills a second time under the
/// user's source, where they would win over the user's later directories
/// and the project's own copy (`docs/evidence.md`, "More skill
/// directories, first wins"); a holder holds the workspace's files, which
/// the agent can write, so it is not read as the user's either.
#[must_use]
pub fn project_overlap(dir: &Path, project_skills: &Path) -> Option<&'static str> {
    relation(dir, project_skills).map(|relation| match relation {
        Relation::Same => "it is this workspace's own .rkat/skills, which is read anyway",
        Relation::Inside => "it is inside this workspace's own .rkat/skills, which is read anyway",
        Relation::Holds => {
            "it holds this workspace's own .rkat/skills, which is read anyway, as the project's"
        }
    })
}

/// Why the `skills.directories` entry `dir` is not read as one of the
/// user's while `skills.claude_project` reads the workspace's
/// `.claude/skills` (`claude`) as the project's: it is that directory,
/// inside it or holds it ([`project_overlap`]'s rule). The project
/// reading wins, so the project's text is never ranked as the user's.
#[must_use]
pub fn claude_overlap(dir: &Path, claude: &Path) -> Option<&'static str> {
    relation(dir, claude).map(|relation| match relation {
        Relation::Same => {
            "it is this workspace's .claude/skills, which skills.claude_project reads as the project's"
        }
        Relation::Inside => {
            "it is inside this workspace's .claude/skills, which skills.claude_project reads as the project's"
        }
        Relation::Holds => {
            "it holds this workspace's .claude/skills, which skills.claude_project reads as the project's"
        }
    })
}

/// How a listed directory stands to one of the project's.
enum Relation {
    Same,
    Inside,
    Holds,
}

/// How `dir` stands to the project's directory `project`, as written or
/// where they lead (`project` also while it does not exist yet).
fn relation(dir: &Path, project: &Path) -> Option<Relation> {
    let related = |dir: &Path, project: &Path| {
        if dir == project {
            Some(Relation::Same)
        } else if dir.starts_with(project) {
            Some(Relation::Inside)
        } else if project.starts_with(dir) {
            Some(Relation::Holds)
        } else {
            None
        }
    };
    let led = match (project.parent(), project.file_name()) {
        (Some(parent), Some(name)) if !project.exists() => resolved(parent).join(name),
        _ => resolved(project),
    };
    related(dir, project).or_else(|| related(&resolved(dir), &led))
}

/// Why the `skills.directories` entry `dir` lists no skill in the
/// workspace whose skills directory is `project_skills` (`None`: it is
/// read), `claude` the workspace's `.claude/skills` when
/// `skills.claude_project` reads it: it is the project's
/// ([`project_overlap`], [`claude_overlap`]) or not a directory
/// ([`unusable`]). What the start-up notice and a change's warning say.
#[must_use]
pub fn skipped(dir: &Path, project_skills: &Path, claude: Option<&Path>) -> Option<String> {
    project_overlap(dir, project_skills)
        .or_else(|| claude.and_then(|claude| claude_overlap(dir, claude)))
        .map(str::to_string)
        .or_else(|| unusable(dir))
}

/// The `skills.directories` entries `listed` the workspace whose skills
/// directory is `project_skills` reads as the user's: without those
/// [`project_overlap`] names, nor those [`claude_overlap`] names when
/// `claude` (the workspace's `.claude/skills`) is read as the project's
/// (a missing one stays: it counts once it exists).
#[must_use]
pub fn for_workspace(
    listed: Vec<PathBuf>,
    project_skills: &Path,
    claude: Option<&Path>,
) -> Vec<PathBuf> {
    listed
        .into_iter()
        .filter(|dir| {
            project_overlap(dir, project_skills).is_none()
                && claude.is_none_or(|claude| claude_overlap(dir, claude).is_none())
        })
        .collect()
}

/// `listed` (the `skills.directories` in force) with the shared skills
/// directory `shared` (`<shared config dir>/agents/skills`, while
/// `skills.shared` is on) after them, when it is a directory: a default
/// location, so a missing one is not mentioned (one made later counts
/// from the next build of this list: the daemon's start or a change of a
/// skills setting). A symlinked one is followed, as `<config dir>/skills/`
/// is. Once, when `listed` names it already.
#[must_use]
pub fn with_shared(mut listed: Vec<PathBuf>, shared: Option<PathBuf>) -> Vec<PathBuf> {
    if let Some(dir) = shared.filter(|dir| dir.is_dir())
        && !listed.iter().any(|seen| same_dir(seen, &dir))
    {
        listed.push(dir);
    }
    listed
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

/// The user's skill directories the agent may be granted to read: the
/// user's own (`global`'s) and `listed` (the `skills.directories` read as
/// the user's in this workspace), each that exists, canonical, once; and a
/// start-up notice for each one left out because it holds or lies inside
/// one of `kept` (what rkat-tui keeps from the agent: the realm, the
/// settings, the credentials, the endpoint directories).
#[must_use]
pub fn reach(
    global: Option<&GlobalDirs>,
    listed: &[PathBuf],
    kept: &[PathBuf],
) -> (Vec<PathBuf>, Vec<String>) {
    let kept: Vec<PathBuf> = kept
        .iter()
        .map(|p| super::scope::canonical_prefix(p))
        .collect();
    let mut readable: Vec<PathBuf> = Vec::new();
    let mut notices = Vec::new();
    for Candidate { path, .. } in candidates(global, listed) {
        let Ok(dir) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !dir.is_dir() || readable.contains(&dir) {
            continue;
        }
        if let Some(held) = kept
            .iter()
            .find(|held| held.starts_with(&dir) || dir.starts_with(held))
        {
            notices.push(format!(
                "the agent cannot read the skills directory {}: it reaches {}, which rkat-tui keeps from the agent; a skill's own files there are out of its reach",
                path.display(),
                held.display()
            ));
            continue;
        }
        readable.push(dir);
    }
    (readable, notices)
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
    /// Its skills as the mirror made them (none for a directory the
    /// engine reads as it is).
    mirrored: Vec<mirror::Mirrored>,
}

/// What [`apply_user_skills`] adds, worked out on a blocking thread.
struct Plan {
    /// The repositories to put first, in order (a directory the user has
    /// a repository for in the realm config has none here).
    repositories: Vec<SkillRepositoryConfig>,
    /// Every directory of the user's that exists, in order.
    places: Vec<Place>,
    /// The project's `.claude/skills` when it is read: its repository
    /// (put last) and its skills.
    claude: Option<(SkillRepositoryConfig, Place, PathBuf)>,
    /// The names of the project's `.rkat/skills`, which win over its
    /// `.claude/skills`.
    project_names: Vec<SkillName>,
}

/// One mirror pass at a time in this process: two session builds at once
/// would otherwise remove each other's fresh copies.
static MIRRORING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The project's own Claude skills directory, under the workspace.
pub const CLAUDE_PROJECT_DIR: [&str; 2] = [".claude", "skills"];

/// The repository name of the project's `.claude/skills` (the engine's
/// own project source, `.rkat/skills`, is `project`).
pub const CLAUDE_PROJECT_SOURCE_NAME: &str = "project-claude";

/// The namespace of the project `.claude/skills` source ids: not the
/// user's ([`USER_SOURCE`]), so the project reading of a directory and the
/// user's listing of the same path never share a source id.
const CLAUDE_PROJECT_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0x2b8e_51c4_7d09_4a6f_b3e2_9c14_6a0f_d757);

/// The project's `.claude/skills` in the workspace `workspace`.
#[must_use]
pub fn claude_project_dir(workspace: &Path) -> PathBuf {
    CLAUDE_PROJECT_DIR
        .iter()
        .fold(workspace.to_path_buf(), |dir, part| dir.join(part))
}

/// The source id of the project `.claude/skills` of the workspace
/// `workspace`: a name-based (version 5) uuid of its path, in a namespace
/// of its own.
#[must_use]
pub fn claude_project_source(workspace: &Path) -> SourceUuid {
    SourceUuid::from_uuid(uuid::Uuid::new_v5(
        &CLAUDE_PROJECT_NAMESPACE,
        claude_project_dir(workspace).as_os_str().as_encoded_bytes(),
    ))
}

/// The project's `.claude/skills`, read as project skills through the
/// mirror (`skills.claude_project`): the workspace, and the project's
/// trust in the skills as read ([`mirror::digest`]).
#[derive(Clone)]
pub struct ProjectClaude {
    pub workspace: PathBuf,
    /// Whether skills whose digest is this may be read.
    pub trusted: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl std::fmt::Debug for ProjectClaude {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectClaude")
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

/// One directory's mirror pass: its copy in `mirror` under `source`
/// (named `source_name`), and the place it lists.
fn mirror_place(
    reads: &[mirror::ReadSkill],
    mirror: &Mirror,
    source: &SourceUuid,
    source_name: &str,
    project: bool,
) -> (PathBuf, Place, Vec<LeftOut>) {
    let copy = mirror.dir_of(source);
    let synced = mirror::sync(
        reads,
        mirror.root(),
        &copy,
        &mirror.user_only_dir_of(source),
    );
    let mut place = Place {
        source: source.clone(),
        names: Vec::new(),
        mirrored: Vec::new(),
    };
    for (name, converted, at) in synced.kept {
        let Ok(skill_name) = SkillName::parse(&name) else {
            continue;
        };
        place.names.push(skill_name.clone());
        place.mirrored.push(mirror::Mirrored {
            key: SkillKey::new(source.clone(), skill_name),
            source_name: source_name.to_string(),
            description: mirror::description(&name, &converted.text),
            invocation: converted.invocation,
            copy: at,
            project,
        });
    }
    (copy, place, synced.left)
}

fn plan(
    repositories: &[SkillRepositoryConfig],
    candidates: Vec<Candidate>,
    mirror: &Mirror,
    project: Option<&ProjectClaude>,
) -> Plan {
    let _one = MIRRORING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let readable = mirror.readable();
    let mut plan = Plan {
        repositories: Vec::new(),
        places: Vec::new(),
        claude: None,
        project_names: Vec::new(),
    };
    let mut mirrored: Vec<PathBuf> = Vec::new();
    for Candidate { path, own } in candidates {
        if !path.is_dir() {
            continue;
        }
        let (source, names, skills) = if let Some(theirs) =
            repositories.iter().find(|repo| reads(repo, &path))
        {
            // The user's own record for the directory: a second one would
            // be a second source of the same fingerprint. The engine reads
            // it as it is.
            (theirs.source_uuid.clone(), listed(&path), Vec::new())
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
            let reads = mirror::read_skills(&path, &mirror::within(&readable));
            let (copy, place, left) = mirror_place(&reads, mirror, &source, &name, false);
            if !left.is_empty() {
                tracing::debug!(directory = %path.display(), left = left.len(), "skills left out of the copy");
            }
            mirrored.push(copy.clone());
            plan.repositories.push(SkillRepositoryConfig {
                name,
                source_uuid: source.clone(),
                transport: SkillRepoTransport::Filesystem {
                    path: copy.to_string_lossy().into_owned(),
                },
            });
            (source, place.names, place.mirrored)
        };
        if plan.places.iter().any(|place| place.source == source) {
            continue;
        }
        plan.places.push(Place {
            source,
            names,
            mirrored: skills,
        });
    }
    if let Some(project) = project {
        plan.project_names = listed(&project.workspace.join(".rkat").join("skills"));
        let dir = claude_project_dir(&project.workspace);
        let source = claude_project_source(&project.workspace);
        let theirs = repositories
            .iter()
            .any(|repo| reads(repo, &dir) || repo.source_uuid == source);
        if dir.is_dir() && !theirs {
            // In the workspace: the agent can read every skill of it.
            let workspace = resolved(&project.workspace);
            let reads = mirror::read_skills(&dir, &|led: &Path| led.starts_with(&workspace));
            if (project.trusted)(&mirror::digest(&reads)) {
                let (copy, place, _) =
                    mirror_place(&reads, mirror, &source, CLAUDE_PROJECT_SOURCE_NAME, true);
                mirrored.push(copy.clone());
                let repository = SkillRepositoryConfig {
                    name: CLAUDE_PROJECT_SOURCE_NAME.to_string(),
                    source_uuid: source,
                    transport: SkillRepoTransport::Filesystem {
                        path: copy.to_string_lossy().into_owned(),
                    },
                };
                plan.claude = Some((repository, place, dir));
            }
        }
    }
    mirror::prune(mirror.root(), &mirrored);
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
/// docs), each read through its converted copy in `mirror` ([`mirror`]).
/// Nothing when `[skills] enabled` is off; a directory that does not exist
/// is left out.
pub async fn apply_user_skills(
    config: &mut Config,
    global: Option<&GlobalDirs>,
    listed: &[PathBuf],
    mirror: &Mirror,
    project: Option<&ProjectClaude>,
) {
    let candidates = candidates(global, listed);
    if !config.skills.enabled || (candidates.is_empty() && project.is_none()) {
        mirror.set_mirrored(Vec::new(), None);
        return;
    }
    let repositories = config.skills.repositories.clone();
    let worker = mirror.clone();
    let project = project.cloned();
    let Ok(plan) = tokio::task::spawn_blocking(move || {
        plan(&repositories, candidates, &worker, project.as_ref())
    })
    .await
    else {
        return;
    };
    let skills = &mut config.skills;
    for (at, repository) in plan.repositories.into_iter().enumerate() {
        skills.repositories.insert(at, repository);
    }
    // The project's `.claude/skills` after every repository of the user's
    // and the realm's: it is project text, ranked beside `.rkat/skills`
    // (which the engine reads after every repository).
    let claude = plan.claude.map(|(repository, place, dir)| {
        skills.repositories.push(repository);
        (place, dir)
    });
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
    remaps.extend(winners.iter().map(|(name, winner)| SkillKeyRemap {
        from: SkillKey::new(project.clone(), name.clone()),
        to: SkillKey::new(winner.clone(), name.clone()),
        reason: Some("the user's own skill of this name".to_string()),
    }));
    // What won each name, in rank order: the user's directories, then the
    // project's `.claude/skills` on a name neither they nor its
    // `.rkat/skills` hold.
    let mut won: Vec<mirror::Mirrored> = winners
        .iter()
        .filter_map(|(name, source)| {
            plan.places
                .iter()
                .find(|place| &place.source == source)?
                .mirrored
                .iter()
                .find(|skill| &skill.key.skill_name == name)
                .cloned()
        })
        .collect();
    let read = claude.map(|(place, dir)| {
        for skill in place.mirrored {
            let name = &skill.key.skill_name;
            let to = match winners.iter().find(|(won, _)| won == name) {
                Some((_, winner)) => Some((winner.clone(), "the user's own skill of this name")),
                None if plan.project_names.contains(name) => Some((
                    project.clone(),
                    "the project's .rkat/skills has a skill of this name",
                )),
                None => None,
            };
            match to {
                Some((target, reason)) => remaps.push(SkillKeyRemap {
                    from: skill.key.clone(),
                    to: SkillKey::new(target, name.clone()),
                    reason: Some(reason.to_string()),
                }),
                None => won.push(skill),
            }
        }
        dir
    });
    mirror.set_mirrored(won, read);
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

/// The skills of the source `source` the mirror holds: those in its
/// copy and those only the user may start.
fn copies(mirror: &Mirror, source: &SourceUuid) -> usize {
    [mirror.dir_of(source), mirror.user_only_dir_of(source)]
        .iter()
        .map(|dir| listed(dir).len())
        .sum()
}

/// The skills directories `config` (as the realm config store serves it)
/// builds with, `listed` the `skills.directories` in force, for the
/// workspace `context_root`; each of the user's directories is counted in
/// its copy in `mirror` (the config's read made it), or as it is when the
/// user has a repository for it. Blocking.
#[must_use]
pub fn report(
    config: &Config,
    global: Option<&GlobalDirs>,
    listed_dirs: &[PathBuf],
    context_root: &Path,
    mirror: &Mirror,
) -> SkillsReport {
    if !config.skills.enabled {
        return SkillsReport::Off;
    }
    let count = |dir: &Path| dir.is_dir().then(|| listed(dir).len());
    let mut directories: Vec<SkillDirectory> = candidates(global, listed_dirs)
        .into_iter()
        .map(|Candidate { path, own }| {
            let theirs = config
                .skills
                .repositories
                .iter()
                .any(|repo| reads(repo, &path));
            let skills = if theirs || !path.is_dir() {
                count(&path)
            } else {
                let source = if own {
                    user_source()
                } else {
                    listed_source(&path)
                };
                Some(copies(mirror, &source))
            };
            SkillDirectory {
                place: if own {
                    SkillPlace::User
                } else {
                    SkillPlace::Listed
                },
                skills,
                path,
            }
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
    if let Some(claude) = mirror.project_read() {
        directories.push(SkillDirectory {
            place: SkillPlace::Project,
            skills: Some(copies(mirror, &claude_project_source(context_root))),
            path: claude,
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

    /// The tests' mirror: beside the config directory, else beside the
    /// first listed directory.
    fn mirror_of(global: Option<&GlobalDirs>, listed: &[PathBuf]) -> Mirror {
        let base = global
            .map(|global| global.config.clone())
            .or_else(|| {
                listed
                    .first()
                    .and_then(|dir| dir.parent())
                    .map(Path::to_path_buf)
            })
            .unwrap();
        Mirror::new(base.join("mirror-for-tests"))
    }

    /// [`super::apply_user_skills`] with the tests' mirror.
    async fn apply_user_skills(
        config: &mut Config,
        global: Option<&GlobalDirs>,
        listed: &[PathBuf],
    ) {
        super::apply_user_skills(config, global, listed, &mirror_of(global, listed), None).await;
    }

    /// [`super::report`] after a read of the realm config (which makes the
    /// copies), with the tests' mirror.
    fn report(
        config: &Config,
        global: Option<&GlobalDirs>,
        listed: &[PathBuf],
        context_root: &Path,
    ) -> SkillsReport {
        let mirror = mirror_of(global, listed);
        if config.skills.enabled {
            plan(
                &config.skills.repositories,
                candidates(global, listed),
                &mirror,
                None,
            );
        }
        super::report(config, global, listed, context_root, &mirror)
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
        // A SKILL.md with no frontmatter is not a skill.
        let bad = global.skills_dir().join("other");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("SKILL.md"), "just text\n").unwrap();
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
    /// later directory of the user's (`b`'s `deploy`). Through a holder
    /// nothing of the project's is listed (the copy reads one level), so
    /// `b`'s copy wins.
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
            let expected = if listed == project.join(".rkat") {
                (b.display().to_string(), "deploy".into(), "B-DEPLOY".into())
            } else {
                (
                    listed.display().to_string(),
                    "deploy".into(),
                    "P-DEPLOY".into(),
                )
            };
            assert_eq!(listing(&config, &project).await, [expected]);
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
            assert!(source.load(&key).await.is_ok(), "{listed:?}");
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
                "it holds this workspace's own .rkat/skills, which is read anyway, as the project's",
            ),
            (
                tmp.path().to_path_buf(),
                "it holds this workspace's own .rkat/skills, which is read anyway, as the project's",
            ),
        ];
        for (dir, why) in &cases {
            assert_eq!(project_overlap(dir, &own), Some(*why), "{dir:?}");
            assert_eq!(skipped(dir, &own, None).as_deref(), Some(*why), "{dir:?}");
        }
        // Not yet there: the same holds.
        let fresh = tmp.path().join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        assert!(
            project_overlap(&fresh.join(".rkat/skills"), &fresh.join(".rkat/skills")).is_some()
        );
        // A sibling of the workspace is the user's.
        assert_eq!(project_overlap(&b, &own), None);
        assert_eq!(skipped(&b, &own, None), None);
        let mut listed: Vec<PathBuf> = cases.iter().map(|(dir, _)| dir.clone()).collect();
        listed.push(b.clone());
        let listed = for_workspace(listed, &own, None);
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

    /// The engine's composite source over `config` for the project
    /// `context`.
    async fn engine_source(
        config: &Config,
        context: &Path,
    ) -> meerkat_skills::CompositeSkillSource {
        meerkat_skills::resolve_repositories_with_roots_trusting(
            &config.skills,
            Some(context),
            None,
            None,
            &meerkat_skills::SkillHostBoundary::trusted_host(),
        )
        .await
        .unwrap()
        .unwrap()
    }

    fn write_skill(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        std::fs::write(dir.join(name).join("SKILL.md"), text).unwrap();
    }

    const CLAUDE_SKILL: &str = "---\nname: PDF Tools\ndescription: >-\n  Fill\n  PDFs.\nallowed-tools: Read, Grep\nlicense: Apache-2.0\n---\nRun `scripts/fill.py`.\n";

    /// A skill written for Claude in a listed directory and in the user's
    /// own is listed and loaded by the engine through its copy, under the
    /// original directory's source and name; an engine skill keeps its key
    /// (`<listed_source(original)>/<name>`) and its body; one that cannot
    /// convert is not listed and is named by [`left_out`].
    #[tokio::test]
    async fn claude_skills_of_the_users_directories_load_through_the_engine() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let a = tmp.path().join("a");
        let project = tmp.path().join("w");
        described(&a, "review", "A-REVIEW");
        write_skill(&a, "pdf-tools", CLAUDE_SKILL);
        write_skill(&a, "Bad_Name", "---\ndescription: d\n---\nbody\n");
        write_skill(
            &global.skills_dir(),
            "notes",
            "---\nlicense: MIT\ndescription: Notes.\n---\nN\n",
        );
        let mut config = Config::default();
        apply_user_skills(&mut config, Some(&global), std::slice::from_ref(&a)).await;
        let a_name = a.display().to_string();
        assert_eq!(
            listing(&config, &project).await,
            [
                (a_name.clone(), "pdf-tools".into(), "Fill PDFs.".into()),
                (a_name.clone(), "review".into(), "A-REVIEW".into()),
                (USER_SOURCE_NAME.into(), "notes".into(), "Notes.".into()),
            ]
        );
        let mirror = mirror_of(Some(&global), std::slice::from_ref(&a));
        let SkillRepoTransport::Filesystem { path } = &config.skills.repositories[1].transport
        else {
            panic!("a filesystem repository");
        };
        assert_eq!(Path::new(path), mirror.dir_of(&listed_source(&a)));
        let source = engine_source(&config, &project).await;
        let load = |source_uuid: SourceUuid, name: &str| {
            SkillKey::new(source_uuid, SkillName::parse(name).unwrap())
        };
        let review = source
            .load(&load(listed_source(&a), "review"))
            .await
            .unwrap();
        assert!(
            review.body.starts_with("body of A-REVIEW\n"),
            "{}",
            review.body
        );
        let pdf = source
            .load(&load(listed_source(&a), "pdf-tools"))
            .await
            .unwrap();
        assert!(pdf.body.contains(mirror::SETTINGS_HEADING), "{}", pdf.body);
        assert!(
            pdf.body.contains("- `allowed-tools`: Read, Grep"),
            "{}",
            pdf.body
        );
        let notes = source.load(&load(user_source(), "notes")).await.unwrap();
        assert!(notes.body.contains("- `license`: MIT"), "{}", notes.body);
        let left = left_out(&a);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "Bad_Name");
    }

    /// An edit of an original counts from the next read of the config, a
    /// removed skill or directory goes, and the counts `/context` shows
    /// are the copies'.
    #[tokio::test]
    async fn an_edited_or_removed_original_counts_at_the_next_build() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let a = tmp.path().join("a");
        let project = tmp.path().join("w");
        described(&a, "review", "FIRST");
        write_skill(&a, "pdf-tools", CLAUDE_SKILL);
        let build = || {
            let (global, a, project) = (&global, &a, &project);
            async move {
                let mut config = Config::default();
                apply_user_skills(&mut config, Some(global), std::slice::from_ref(a)).await;
                listing(&config, project).await
            }
        };
        assert_eq!(build().await.len(), 2);
        let SkillsReport::On { directories, .. } = report(
            &Config::default(),
            Some(&global),
            std::slice::from_ref(&a),
            &project,
        ) else {
            panic!("skills are on");
        };
        assert_eq!(directories[1].skills, Some(2));
        described(&a, "review", "EDITED");
        std::fs::remove_dir_all(a.join("pdf-tools")).unwrap();
        assert_eq!(
            build().await,
            [(a.display().to_string(), "review".into(), "EDITED".into())]
        );
        let mirror = mirror_of(Some(&global), std::slice::from_ref(&a));
        assert!(!mirror.dir_of(&listed_source(&a)).join("pdf-tools").exists());
        std::fs::remove_dir_all(&a).unwrap();
        assert!(build().await.is_empty());
        assert!(!mirror.dir_of(&listed_source(&a)).exists());
    }

    /// A skill directory that is a link is followed, as the engine's own
    /// filesystem source follows it; its closing line names where it
    /// leads, readable only when that lies in a readable skill directory.
    #[tokio::test]
    async fn a_linked_skill_is_followed_and_judged_where_it_leads() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let a = tmp.path().join("a");
        let elsewhere = tmp.path().join("elsewhere");
        let project = tmp.path().join("w");
        described(&a, "review", "A-REVIEW");
        described(&elsewhere, "target", "LINKED");
        std::os::unix::fs::symlink(elsewhere.join("target"), a.join("linked")).unwrap();
        let listed = std::slice::from_ref(&a);
        let mirror = mirror_of(Some(&global), listed);
        mirror.set_readable(vec![std::fs::canonicalize(&a).unwrap()]);
        let mut config = Config::default();
        super::apply_user_skills(&mut config, Some(&global), listed, &mirror, None).await;
        let names: Vec<String> = listing(&config, &project)
            .await
            .into_iter()
            .map(|(_, name, _)| name)
            .collect();
        assert_eq!(names, ["linked", "review"]);
        let source = engine_source(&config, &project).await;
        let body = |name: &str| {
            let key = SkillKey::new(listed_source(&a), SkillName::parse(name).unwrap());
            let source = &source;
            async move { source.load(&key).await.unwrap().body }
        };
        let linked = body("linked").await;
        let target = std::fs::canonicalize(elsewhere.join("target")).unwrap();
        assert!(
            linked.contains(&format!("`{}`: a path", target.display()))
                && linked.contains("not within your reach"),
            "{linked}"
        );
        assert!(body("review").await.contains("which you can read"));
    }

    /// The directories the agent may read: each existing one of the
    /// user's, canonical, once; one that holds or lies in what rkat-tui
    /// keeps from the agent is left out with a notice.
    #[test]
    fn the_reach_leaves_out_a_directory_that_reaches_kept_state() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let global = global(&base.join("cfg"));
        std::fs::create_dir_all(global.skills_dir()).unwrap();
        let (a, holder) = (base.join("a"), base.join("cfg"));
        std::fs::create_dir_all(&a).unwrap();
        let realm = base.join("cfg/workspaces/r1");
        std::fs::create_dir_all(&realm).unwrap();
        let (readable, notices) = reach(
            Some(&global),
            &[a.clone(), base.join("missing"), a.join("."), holder.clone()],
            &[realm, base.join("cfg/tui.toml")],
        );
        assert_eq!(readable, [global.skills_dir(), a]);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].contains(&format!(
                "the agent cannot read the skills directory {}: it reaches",
                holder.display()
            )),
            "{notices:?}"
        );
    }

    /// A skill written for Claude in `dir`, named `name`, described
    /// `description`, with `extra` frontmatter lines.
    fn claude_skill(dir: &Path, name: &str, description: &str, extra: &str) {
        write_skill(
            dir,
            name,
            &format!(
                "---\ndescription: {description}\nallowed-tools: Read\n{extra}---\nbody of {description}\n"
            ),
        );
    }

    /// A skill only the user may start (`disable-model-invocation: true`)
    /// is not in the engine's listing, wins its name over a later
    /// directory's and the project's copy (the engine then lists and loads
    /// neither), and is what the mirror names for a slash call, from its
    /// copy out of every repository's reach.
    #[tokio::test]
    async fn a_user_only_skill_stays_out_of_the_inventory_and_wins_its_name() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let a = tmp.path().join("a");
        let project = tmp.path().join("w");
        claude_skill(
            &global.skills_dir(),
            "deploy",
            "USER-DEPLOY",
            "disable-model-invocation: true\nargument-hint: <env>\n",
        );
        described(&a, "deploy", "A-DEPLOY");
        described(&a, "lint", "A-LINT");
        described(&project.join(".rkat/skills"), "deploy", "P-DEPLOY");
        let mirror = mirror_of(Some(&global), std::slice::from_ref(&a));
        let mut config = Config::default();
        super::apply_user_skills(
            &mut config,
            Some(&global),
            std::slice::from_ref(&a),
            &mirror,
            None,
        )
        .await;
        assert_eq!(
            listing(&config, &project).await,
            [(a.display().to_string(), "lint".into(), "A-LINT".into())]
        );
        let source = engine_source(&config, &project).await;
        let deploy = SkillName::parse("deploy").unwrap();
        for from in [listed_source(&a), SourceUuid::project_local()] {
            assert!(
                source
                    .load(&SkillKey::new(from, deploy.clone()))
                    .await
                    .is_err(),
                "a later copy of a user-only name is not served"
            );
        }
        let mirrored = mirror.mirrored();
        let user_only: Vec<&mirror::Mirrored> =
            mirrored.iter().filter(|s| !s.invocation.model).collect();
        assert_eq!(user_only.len(), 1);
        let skill = user_only[0];
        assert_eq!(skill.key, SkillKey::new(user_source(), deploy));
        assert_eq!(skill.source_name, USER_SOURCE_NAME);
        assert_eq!(skill.description, "USER-DEPLOY");
        assert_eq!(skill.invocation.argument_hint.as_deref(), Some("<env>"));
        assert!(
            skill
                .copy
                .starts_with(mirror.user_only_dir_of(&user_source()))
        );
        assert!(
            std::fs::read_to_string(&skill.copy)
                .unwrap()
                .contains("body of USER-DEPLOY")
        );
        // The slash call's list: the user's first, the user-only one with
        // who may start it.
        let callable = callable(&[], &mirrored);
        assert_eq!(callable[0].name, "deploy");
        assert!(!callable[0].invocation.model && callable[0].invocation.user);
        // Skills off: nothing is named.
        config.skills.enabled = false;
        super::apply_user_skills(&mut config, Some(&global), &[], &mirror, None).await;
        assert!(mirror.mirrored().is_empty());
    }

    /// The project's `.claude/skills` as [`ProjectClaude`] reads it,
    /// trusted or not; the digest the trust was asked about is recorded.
    fn claude_project(
        workspace: &Path,
        trusted: bool,
    ) -> (
        ProjectClaude,
        std::sync::Arc<parking_lot::Mutex<Vec<String>>>,
    ) {
        let asked = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&asked);
        (
            ProjectClaude {
                workspace: workspace.to_path_buf(),
                trusted: std::sync::Arc::new(move |digest: &str| {
                    seen.lock().push(digest.to_string());
                    trusted
                }),
            },
            asked,
        )
    }

    /// A trusted project's `.claude/skills` is listed and loaded through
    /// its copy, after every other repository; on a name one of the
    /// user's directories holds the user's wins, on one its `.rkat/skills`
    /// holds the native project skill wins (the engine lists and loads
    /// those for the `.claude/skills` key too). Untrusted, nothing of it is
    /// listed and its copy goes.
    #[tokio::test]
    async fn a_trusted_projects_claude_skills_rank_below_the_users_and_rkat_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let global = global(&tmp.path().join("cfg"));
        let project = tmp.path().join("w");
        described(&global.skills_dir(), "review", "USER-REVIEW");
        described(&project.join(".rkat/skills"), "lint", "P-LINT");
        let claude_dir = claude_project_dir(&project);
        claude_skill(&claude_dir, "review", "C-REVIEW", "");
        claude_skill(&claude_dir, "lint", "C-LINT", "");
        claude_skill(&claude_dir, "build", "C-BUILD", "context: fork\n");
        let mirror = mirror_of(Some(&global), &[]);
        let (trusted, asked) = claude_project(&project, true);
        let mut config = Config::default();
        super::apply_user_skills(&mut config, Some(&global), &[], &mirror, Some(&trusted)).await;
        assert_eq!(
            asked.lock().as_slice(),
            [mirror::digest(&mirror::read_skills(&claude_dir, &|_| {
                false
            }))]
        );
        assert_eq!(
            config.skills.repositories.last().map(|r| r.name.as_str()),
            Some(CLAUDE_PROJECT_SOURCE_NAME)
        );
        assert_eq!(
            listing(&config, &project).await,
            [
                ("project".into(), "lint".into(), "P-LINT".into()),
                (
                    CLAUDE_PROJECT_SOURCE_NAME.into(),
                    "build".into(),
                    "C-BUILD".into()
                ),
                (
                    USER_SOURCE_NAME.into(),
                    "review".into(),
                    "USER-REVIEW".into()
                ),
            ]
        );
        let source = engine_source(&config, &project).await;
        let claude = claude_project_source(&project);
        let body = |name: &str| {
            let key = SkillKey::new(claude.clone(), SkillName::parse(name).unwrap());
            let source = &source;
            async move { source.load(&key).await.unwrap().body }
        };
        assert!(body("review").await.starts_with("body of USER-REVIEW"));
        assert!(body("lint").await.starts_with("body of P-LINT"));
        let build = body("build").await;
        assert!(build.starts_with(mirror::FORK_HEADING), "{build}");
        assert!(build.contains("body of C-BUILD"), "{build}");
        assert_eq!(mirror.project_read(), Some(claude_dir.clone()));
        // `/context` names it as a project directory with its count.
        let SkillsReport::On { directories, .. } =
            super::report(&config, Some(&global), &[], &project, &mirror)
        else {
            panic!("skills are on");
        };
        let last = directories.last().unwrap();
        assert_eq!(
            (last.place, last.path.clone(), last.skills),
            (SkillPlace::Project, claude_dir.clone(), Some(3))
        );
        // The slash call's list: the user's, then the inventory's, then
        // the project's `.claude/skills` (only what won its name).
        let listed = {
            let runtime = meerkat_skills::DefaultSkillEngine::new(source, Vec::new());
            let runtime = meerkat_core::skills::SkillRuntime::new(std::sync::Arc::new(runtime));
            crate::tools::listed_skills(&runtime).await.unwrap()
        };
        let names: Vec<(String, String)> = callable(&listed, &mirror.mirrored())
            .into_iter()
            .filter(|s| s.source != "embedded")
            .map(|s| (s.name, s.source))
            .collect();
        assert_eq!(
            names,
            [
                ("review".to_string(), USER_SOURCE_NAME.to_string()),
                ("lint".to_string(), "project".to_string()),
                ("build".to_string(), CLAUDE_PROJECT_SOURCE_NAME.to_string()),
            ]
        );
        // Untrusted: not read, and its copy goes.
        let (untrusted, _) = claude_project(&project, false);
        let mut config = Config::default();
        super::apply_user_skills(&mut config, Some(&global), &[], &mirror, Some(&untrusted)).await;
        let names: Vec<String> = listing(&config, &project)
            .await
            .into_iter()
            .map(|(_, name, _)| name)
            .collect();
        assert_eq!(names, ["lint", "review"]);
        assert_eq!(mirror.project_read(), None);
        assert!(!mirror.dir_of(&claude).exists());
        assert!(
            config
                .skills
                .repositories
                .iter()
                .all(|r| r.name != CLAUDE_PROJECT_SOURCE_NAME)
        );
    }

    /// The user's listing of the workspace's own `.claude/skills` (as
    /// written, inside it or holding it) is not read as the user's while
    /// `skills.claude_project` reads it as the project's: the project's
    /// text never ranks as the user's. With the setting off, the listing
    /// is the user's, as any directory they list. The two readings never
    /// share a source id.
    #[test]
    fn a_listed_claude_project_directory_is_the_projects_while_the_setting_reads_it() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("w");
        let own = project.join(".rkat/skills");
        let claude = claude_project_dir(&project);
        std::fs::create_dir_all(&claude).unwrap();
        let other = tmp.path().join("other");
        for (dir, why) in [
            (claude.clone(), "it is this workspace's .claude/skills"),
            (
                claude.join("x"),
                "it is inside this workspace's .claude/skills",
            ),
            (
                project.join(".claude"),
                "it holds this workspace's .claude/skills",
            ),
        ] {
            let skipped = skipped(&dir, &own, Some(&claude)).unwrap();
            assert!(skipped.starts_with(why), "{skipped}");
            assert!(skipped.ends_with("which skills.claude_project reads as the project's"));
        }
        let listed = vec![claude.clone(), other.clone()];
        assert_eq!(
            for_workspace(listed.clone(), &own, Some(&claude)),
            std::slice::from_ref(&other)
        );
        assert_eq!(skipped(&claude, &own, None), None);
        assert_eq!(for_workspace(listed.clone(), &own, None), listed);
        assert_ne!(claude_project_source(&project), listed_source(&claude));
        assert_eq!(
            claude_project_source(&project),
            claude_project_source(&tmp.path().join("w"))
        );
    }
}
