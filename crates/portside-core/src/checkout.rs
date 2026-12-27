//! Backporting in the user's own checkout instead of a temporary worktree.
//!
//! Everything in the folder belongs to the user, so nothing is overwritten or
//! deleted that Git could not bring back.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use git2::build::CheckoutBuilder;
use git2::{
    Commit, Config, Delta, FileMode, IndexEntry, IndexEntryExtendedFlag, IndexEntryFlag, Oid, Repository,
    RepositoryState, Status, StatusOptions, Tree, TreeWalkMode, TreeWalkResult,
};

use crate::error::{During, shortened};
use crate::worktree::Lock;
use crate::{BranchRef, Error, Repo, Result};

/// What was checked out before the backport.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Head {
    /// The full name of a branch.
    Branch(String),
    Detached(Oid),
}

pub(crate) struct Checkout {
    pub path: PathBuf,
    previous: Head,
    /// Paths that are never committed or deleted. Folders end with a slash.
    protected: BTreeSet<String>,
    _lock: Lock,
}

impl Repo {
    /// Whether a backport to `target` can run in the checkout itself.
    pub fn check_checkout(&self, target: &BranchRef) -> Result<()> {
        check(self, target).map(drop)
    }
}

impl Checkout {
    /// Reserves the checkout, provided it is ready for a backport to `target`.
    pub fn prepare(repo: &Repo, root: &Path, target: &BranchRef) -> Result<Self> {
        let lock = Lock::checkout(repo, root)?;
        let protected = check(repo, target)?;
        Ok(Self {
            path: repo.path().to_owned(),
            previous: current(&repo.git)?,
            protected,
            _lock: lock,
        })
    }

    pub fn enter(&self, git: &Repository, branch: &str) -> Result<()> {
        let head = Head::Branch(format!("refs/heads/{branch}"));
        self.switch(git, &head, "Switching to the backport branch")
    }

    /// Checks out what was checked out before. Expects no uncommitted changes.
    pub fn leave(&self, git: &Repository) -> Result<()> {
        self.switch(git, &self.previous, "Switching back")
    }

    pub fn has_left(&self, git: &Repository) -> bool {
        current(git).is_ok_and(|head| head == self.previous)
    }

    /// The previous branch or commit, for the user.
    pub fn previous(&self) -> String {
        match &self.previous {
            Head::Branch(name) => name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
            Head::Detached(id) => id.to_string()[..7].to_owned(),
        }
    }

    pub fn protects(&self, path: &str) -> bool {
        self.protected.contains(path)
            || path
                .match_indices('/')
                .any(|(end, _)| self.protected.contains(&path[..=end]))
    }

    pub fn protect(&mut self, paths: impl IntoIterator<Item = String>) {
        self.protected.extend(paths);
    }

    /// Fails if applying `commit` on top of `tip` would replace a file Git does not track.
    pub fn check_commit(&self, git: &Repository, commit: &Commit<'_>, tip: Oid) -> Result<()> {
        const ACTION: &str = "Reading the commit";
        let parent = commit.parent(0).ok();
        let parent = parent.map(|parent| parent.tree()).transpose();
        let tip = git.find_commit(tip).and_then(|tip| tip.tree());
        self.check_paths(
            git,
            parent.during(ACTION)?.as_ref(),
            &commit.tree().during(ACTION)?,
            &tip.during(ACTION)?,
        )
    }

    fn switch(&self, git: &Repository, head: &Head, action: &'static str) -> Result<()> {
        let commit = match head {
            Head::Branch(name) => git.find_reference(name).and_then(|branch| branch.peel_to_commit()),
            Head::Detached(id) => git.find_commit(*id),
        }
        .during(action)?;
        let before = git.head().and_then(|head| head.peel_to_tree()).during(action)?;
        self.check_paths(git, Some(&before), &commit.tree().during(action)?, &before)?;

        let mut options = CheckoutBuilder::new();
        options.safe().overwrite_ignored(false);
        git.checkout_tree(commit.as_object(), Some(&mut options))
            .during(action)?;
        match head {
            Head::Branch(name) => git.set_head(name),
            Head::Detached(id) => git.set_head_detached(*id),
        }
        .during(action)
    }

    /// Files that change between `old` and `new` must not exist in the folder
    /// without being part of `tracked`, the commit that is checked out.
    fn check_paths(&self, git: &Repository, old: Option<&Tree<'_>>, new: &Tree<'_>, tracked: &Tree<'_>) -> Result<()> {
        let diff = git
            .diff_tree_to_tree(old, Some(new), None)
            .during("Comparing the files")?;
        for delta in diff.deltas() {
            // Git leaves the folders of submodules in place when it switches branches.
            if delta.status() == Delta::Deleted || delta.new_file().mode() == FileMode::Commit {
                continue;
            }
            let Some(path) = delta.new_file().path() else {
                continue;
            };
            if tracked.get_path(path).is_err() && self.path.join(path).symlink_metadata().is_ok() {
                return Err(Error::WouldOverwrite(path.to_owned()));
            }
        }
        Ok(())
    }
}

/// Finds reasons not to use the checkout. Returns the paths to protect.
fn check(repo: &Repo, target: &BranchRef) -> Result<BTreeSet<String>> {
    const ACTION: &str = "Reading the changed files";
    if let Some(operation) = operation(repo.git.state()) {
        return Err(Error::OperationInProgress(operation));
    }
    if let Some(feature) = unsupported_feature(repo, target)? {
        return Err(Error::NeedsWorktree(feature));
    }

    let index = repo.git.index().during(ACTION)?;
    let path = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    // The status does not show changes in these files, but a reset overwrites them.
    let hidden: Vec<_> = index.iter().filter(is_hidden).map(|entry| path(&entry.path)).collect();
    if !hidden.is_empty() {
        return Err(Error::NeedsWorktree(format!(
            "git update-index --assume-unchanged or --skip-worktree for {}",
            shortened(&hidden)
        )));
    }

    let mut options = StatusOptions::new();
    options.include_untracked(true).include_ignored(true);
    let statuses = repo.git.statuses(Some(&mut options)).during(ACTION)?;
    let (ignored, changed): (Vec<_>, Vec<_>) = statuses.iter().partition(|entry| entry.status() == Status::IGNORED);
    if !changed.is_empty() {
        let changed = changed.iter().map(|entry| path(entry.path_bytes()));
        return Err(Error::UncommittedChanges(changed.collect()));
    }

    let submodules = index
        .iter()
        .filter(|entry| entry.mode == u32::from(FileMode::Commit))
        .map(|entry| path(&entry.path) + "/");
    Ok(ignored
        .iter()
        .map(|entry| path(entry.path_bytes()))
        .chain(submodules)
        .collect())
}

fn is_hidden(entry: &IndexEntry) -> bool {
    IndexEntryFlag::from_bits_truncate(entry.flags).is_valid()
        || IndexEntryExtendedFlag::from_bits_truncate(entry.flags_extended).is_skip_worktree()
}

fn operation(state: RepositoryState) -> Option<&'static str> {
    Some(match state {
        RepositoryState::Clean => return None,
        RepositoryState::Merge => "merge",
        RepositoryState::Revert | RepositoryState::RevertSequence => "revert",
        RepositoryState::CherryPick | RepositoryState::CherryPickSequence => "cherry-pick",
        RepositoryState::Bisect => "bisect",
        RepositoryState::Rebase
        | RepositoryState::RebaseInteractive
        | RepositoryState::RebaseMerge
        | RepositoryState::ApplyMailbox
        | RepositoryState::ApplyMailboxOrRebase => "rebase",
    })
}

/// Features libgit2 ignores, so that switching branches would leave wrong files behind.
fn unsupported_feature(repo: &Repo, target: &BranchRef) -> Result<Option<String>> {
    const ACTION: &str = "Reading the Git configuration";
    let config = repo.git.config().during(ACTION)?;
    if config.get_bool("core.sparseCheckout").unwrap_or(false) {
        return Ok(Some("a sparse checkout".into()));
    }
    let shared = [
        Some(repo.git.commondir().join("info/attributes")),
        global_attributes(&config),
        Some("/etc/gitattributes".into()),
    ];
    for file in shared.into_iter().flatten() {
        let attributes = std::fs::read(file).unwrap_or_default();
        if let Some(name) = unsupported_attribute(&attributes, &config) {
            return Ok(Some(name));
        }
    }
    let head = repo.git.head().and_then(|head| head.peel_to_tree());
    let target = repo.tip(target)?.tree();
    for tree in [head, target] {
        let mut found = None;
        let walked = tree.during(ACTION)?.walk(TreeWalkMode::PreOrder, |_, entry| {
            if entry.name_bytes() == b".gitattributes"
                && let Ok(blob) = repo.git.find_blob(entry.id())
            {
                found = unsupported_attribute(blob.content(), &config);
            }
            if found.is_some() {
                TreeWalkResult::Abort
            } else {
                TreeWalkResult::Ok
            }
        });
        // Stopping early counts as an error.
        if found.is_some() {
            return Ok(found);
        }
        walked.during(ACTION)?;
    }
    Ok(None)
}

/// The user's own attributes for all repositories.
fn global_attributes(config: &Config) -> Option<PathBuf> {
    let folder = || {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(directories::BaseDirs::new()?.home_dir().join(".config")))
    };
    let configured = config.get_path("core.attributesFile").ok();
    configured.or_else(|| Some(folder()?.join("git/attributes")))
}

/// The first attribute in a `.gitattributes` file that changes files on
/// checkout: an encoding, or a filter that is set up on this computer.
fn unsupported_attribute(attributes: &[u8], config: &Config) -> Option<String> {
    let has_filter = |name: &str| {
        ["clean", "smudge", "process"]
            .iter()
            .any(|step| config.get_entry(&format!("filter.{name}.{step}")).is_ok())
    };
    String::from_utf8_lossy(attributes)
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(|line| line.split_whitespace().skip(1))
        .filter_map(|attribute| attribute.split_once('='))
        .find_map(|(attribute, value)| match attribute {
            "filter" if !has_filter(value) => None,
            "filter" if value == "lfs" => Some("Git LFS".to_owned()),
            "filter" => Some(format!("the Git filter “{value}”")),
            "working-tree-encoding" if !["utf-8", "utf8"].contains(&value.to_lowercase().as_str()) => {
                Some(format!("files with the encoding {value}"))
            }
            _ => None,
        })
}

fn current(git: &Repository) -> Result<Head> {
    let head = git.head().during("Reading the current branch")?;
    if head.is_branch()
        && let Ok(name) = head.name()
    {
        return Ok(Head::Branch(name.to_owned()));
    }
    let commit = head.peel_to_commit().during("Reading the current branch")?;
    Ok(Head::Detached(commit.id()))
}
