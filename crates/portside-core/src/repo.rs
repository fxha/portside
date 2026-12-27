use std::collections::HashSet;
use std::path::{Path, PathBuf};

use git2::{Branch, BranchType, Commit, Oid, Repository};

use crate::error::During;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchKind {
    Local,
    Remote,
}

/// The full name of a branch, such as `refs/heads/main` or `refs/remotes/origin/main`.
///
/// The short name is not enough to find a branch: a local one can be called
/// `origin/main` as well.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct BranchRef(String);

impl BranchRef {
    const LOCAL: &str = "refs/heads/";
    const REMOTE: &str = "refs/remotes/";

    pub fn local(name: &str) -> Self {
        Self(format!("{}{name}", Self::LOCAL))
    }

    /// `name` starts with the remote, as in `origin/main`.
    pub fn remote(name: &str) -> Self {
        Self(format!("{}{name}", Self::REMOTE))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn kind(&self) -> BranchKind {
        if self.0.starts_with(Self::REMOTE) {
            BranchKind::Remote
        } else {
            BranchKind::Local
        }
    }

    /// `main` or `origin/main`, for the user.
    pub fn name(&self) -> &str {
        let prefixes = [Self::LOCAL, Self::REMOTE];
        let name = prefixes.iter().find_map(|prefix| self.0.strip_prefix(prefix));
        name.unwrap_or(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    pub reference: BranchRef,
    /// For the user: `feature/a` or `origin/feature/a`. If a local and a remote
    /// branch have the same name, `heads/origin/a` and `remotes/origin/a`.
    pub name: String,
    /// Without the remote: `feature/a` in both cases.
    pub short_name: String,
    /// Commit time of the tip in seconds since the epoch.
    pub updated: i64,
}

/// A local branch that misses commits its upstream already has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamLag {
    pub upstream: BranchRef,
    pub commits: usize,
}

/// What stands in the way when the backport branch already exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingBranch {
    pub name: String,
    /// Commits no other branch or tag contains. Overwriting would lose them.
    pub unique_commits: usize,
    pub checked_out_at: Option<PathBuf>,
    pub suggested_name: String,
}

/// An opened local repository.
pub struct Repo {
    pub(crate) git: Repository,
    path: PathBuf,
}

impl Repo {
    /// Opens the repository that contains `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_dir() {
            return Err(Error::NotAFolder(path.to_owned()));
        }
        let git = Repository::discover(path).map_err(|source| match source.code() {
            git2::ErrorCode::NotFound => Error::NotARepository(path.to_owned()),
            _ => Error::Git {
                action: "Opening the repository",
                source,
            },
        })?;
        let Some(workdir) = git.workdir() else {
            return Err(Error::BareRepository(path.to_owned()));
        };
        // Collecting the components drops the trailing slash libgit2 adds.
        let path = workdir.components().collect();
        Ok(Self { git, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    /// Local and remote branches, most recently updated first.
    pub fn branches(&self) -> Result<Vec<BranchInfo>> {
        let mut branches = Vec::new();
        for entry in self.git.branches(None).during("Reading the branches")? {
            let (branch, kind) = entry.during("Reading the branches")?;
            // `origin/HEAD` only points at another branch in the list.
            if branch.get().symbolic_target_bytes().is_some() {
                continue;
            }
            // A branch whose name is not UTF-8 or whose commit is missing cannot be used.
            let (Ok(name), Ok(commit)) = (branch.name(), branch.get().peel_to_commit()) else {
                continue;
            };
            let reference = match kind {
                BranchType::Local => BranchRef::local(name),
                BranchType::Remote => BranchRef::remote(name),
            };
            branches.push(BranchInfo {
                name: name.to_owned(),
                short_name: self.short_name(&branch, name),
                reference,
                updated: commit.time().seconds(),
            });
        }
        let is_remote = |branch: &BranchInfo| branch.reference.kind() == BranchKind::Remote;
        branches.sort_by(|a, b| (b.updated, is_remote(a), &a.name).cmp(&(a.updated, is_remote(b), &b.name)));
        let (remote, local): (HashSet<_>, HashSet<_>) = branches
            .iter()
            .map(|branch| branch.reference.clone())
            .partition(|reference| reference.kind() == BranchKind::Remote);
        for branch in &mut branches {
            let name = branch.reference.name();
            if local.contains(&BranchRef::local(name)) && remote.contains(&BranchRef::remote(name)) {
                branch.name = branch.reference.as_str().replacen("refs/", "", 1);
            }
        }
        Ok(branches)
    }

    fn short_name(&self, branch: &Branch<'_>, name: &str) -> String {
        branch
            .get()
            .name()
            .ok()
            .filter(|_| branch.get().is_remote())
            .and_then(|full| self.git.branch_remote_name(full).ok())
            .and_then(|remote| {
                let remote = remote.as_str().ok()?;
                name.strip_prefix(remote)?.strip_prefix('/')
            })
            .unwrap_or(name)
            .to_owned()
    }

    /// The branch new work usually starts from: the remote's default branch if
    /// it is known, otherwise a branch with one of the customary names.
    pub fn default_reference(&self, branches: &[BranchInfo]) -> Option<BranchRef> {
        let remote_default = self
            .git
            .find_reference("refs/remotes/origin/HEAD")
            .ok()
            .and_then(|head| {
                let target = head.symbolic_target().ok()??.to_owned();
                target.strip_prefix("refs/remotes/origin/").map(str::to_owned)
            });
        let configured = self
            .git
            .config()
            .and_then(|config| config.get_string("init.defaultBranch"))
            .ok();
        let names = remote_default
            .into_iter()
            .chain(["main", "master", "develop", "trunk"].map(str::to_owned))
            .chain(configured);
        for name in names {
            let of_kind = |kind| {
                branches
                    .iter()
                    .find(|branch| branch.reference.kind() == kind && branch.short_name == name)
            };
            // The remote's copy is preferred: a stale local one would list
            // commits that were merged long ago.
            if let Some(branch) = of_kind(BranchKind::Remote).or_else(|| of_kind(BranchKind::Local)) {
                return Some(branch.reference.clone());
            }
        }
        None
    }

    /// The branch checked out in the user's working tree.
    pub fn current_branch(&self) -> Option<BranchRef> {
        let head = self.git.head().ok()?;
        head.is_branch().then(|| head.shorthand().ok().map(BranchRef::local))?
    }

    /// None for remote branches, and for local ones that are up to date.
    pub fn upstream_lag(&self, branch: &BranchRef) -> Option<UpstreamLag> {
        let local = Branch::wrap(self.git.find_reference(branch.as_str()).ok()?);
        if !local.get().is_branch() {
            return None;
        }
        let upstream = local.upstream().ok()?;
        let (_, behind) = self
            .git
            .graph_ahead_behind(local.get().target()?, upstream.get().target()?)
            .ok()?;
        (behind > 0).then_some(UpstreamLag {
            upstream: BranchRef::remote(upstream.name().ok()?),
            commits: behind,
        })
    }

    /// Whether Git is configured to sign commits, which libgit2 does not do.
    pub fn signs_commits(&self) -> bool {
        self.git
            .config()
            .and_then(|config| config.get_bool("commit.gpgSign"))
            .unwrap_or(false)
    }

    /// Describes a local branch called `name`, if there is one.
    pub fn existing_branch(&self, name: &str) -> Result<Option<ExistingBranch>> {
        let Ok(branch) = self.git.find_branch(name, BranchType::Local) else {
            return Ok(None);
        };
        Ok(Some(ExistingBranch {
            name: name.to_owned(),
            unique_commits: {
                let tip = branch.get().peel_to_commit().during("Comparing the branches")?;
                unique_commits(&self.git, tip.id(), branch.get().name_bytes())?
            },
            checked_out_at: self.checked_out_at(name),
            suggested_name: self.free_branch_name(name),
        }))
    }

    /// The working tree that has `branch` checked out, if any.
    pub(crate) fn checked_out_at(&self, branch: &str) -> Option<PathBuf> {
        let wanted = format!("refs/heads/{branch}");
        let checked_out = |repo: &Repository| {
            repo.find_reference("HEAD")
                .ok()
                .and_then(|head| head.symbolic_target().ok().flatten().map(str::to_owned))
                .is_some_and(|target| target == wanted)
        };
        let main = Repository::open(self.git.commondir()).ok();
        let linked = self.git.worktrees().ok();
        let linked = linked.iter().flat_map(|names| {
            names
                .iter()
                .flatten()
                .filter_map(|name| self.git.find_worktree(name).ok())
                .filter_map(|worktree| Repository::open_from_worktree(&worktree).ok())
        });
        main.into_iter()
            .chain(linked)
            .find(|repo| !repo.is_bare() && checked_out(repo))
            .and_then(|repo| repo.workdir().map(|path| path.components().collect()))
    }

    /// `name`, or `name-2`, `name-3` and so on if it is taken.
    pub fn free_branch_name(&self, name: &str) -> String {
        let is_free = |name: &str| self.git.find_branch(name, BranchType::Local).is_err();
        std::iter::once(name.to_owned())
            .chain((2..).map(|n| format!("{name}-{n}")))
            .find(|name| is_free(name))
            .expect("the sequence of names is endless")
    }

    pub(crate) fn tip(&self, branch: &BranchRef) -> Result<Commit<'_>> {
        self.git
            .find_reference(branch.as_str())
            .map_err(|_| Error::BranchNotFound(branch.name().to_owned()))?
            .peel_to_commit()
            .during("Reading the branch")
    }

    pub(crate) fn tip_id(&self, branch: &BranchRef) -> Result<Oid> {
        Ok(self.tip(branch)?.id())
    }
}

/// Commits that would be lost without the reference `name`, which points to `tip`.
pub(crate) fn unique_commits(git: &Repository, tip: Oid, name: &[u8]) -> Result<usize> {
    const ACTION: &str = "Comparing the branches";
    let mut walk = git.revwalk().during(ACTION)?;
    walk.push(tip).during(ACTION)?;
    for reference in git.references().during(ACTION)? {
        let reference = reference.during(ACTION)?;
        let is_branch_or_tag = reference.is_branch() || reference.is_remote() || reference.is_tag();
        if !is_branch_or_tag || reference.name_bytes() == name {
            continue;
        }
        if let Ok(commit) = reference.peel_to_commit() {
            walk.hide(commit.id()).during(ACTION)?;
        }
    }
    Ok(walk.flatten().count())
}
