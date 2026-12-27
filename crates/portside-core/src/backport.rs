use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use git2::build::CheckoutBuilder;
use git2::{
    Branch, BranchType, CherrypickOptions, Commit, Delta, FileMode, Index, IndexAddOption, IndexConflict, IndexEntry,
    IndexTime, ObjectType, Oid, Repository, ResetType, Signature, Status, StatusOptions,
};

use crate::checkout::Checkout;
use crate::commits::{decode, with_origin_note};
use crate::error::During;
use crate::worktree::Worktree;
use crate::{BranchRef, CommitInfo, Error, Repo, Result, Workspace};

/// Everything a backport needs to know before it starts.
#[derive(Debug, Clone)]
pub struct BackportPlan {
    pub repository: PathBuf,
    pub workspace: Workspace,
    pub worktree_root: PathBuf,
    pub source: BranchRef,
    pub target: BranchRef,
    /// The local branch to create, without `refs/heads/`.
    pub branch: String,
    /// Applied in this order.
    pub commits: Vec<CommitInfo>,
    pub note_origin: bool,
    /// Replace `branch` if it exists.
    pub overwrite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitStatus {
    Pending,
    Applied {
        id: Oid,
        /// The developer resolved a conflict for it.
        resolved: bool,
    },
    /// The target already has the change.
    SkippedEmpty,
    SkippedByUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub commit: CommitInfo,
    pub status: CommitStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    BothModified,
    BothAdded,
    DeletedOnTarget,
    DeletedInCommit,
    /// Renames that went different ways.
    Moved,
    /// Decided with [`BackportSession::choose_submodule`].
    Submodule,
}

/// One of the two versions in a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Target,
    Commit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Version {
    id: Oid,
    mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFile {
    pub path: String,
    pub kind: ConflictKind,
    /// None if the file does not exist there.
    target: Option<Version>,
    commit: Option<Version>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// Position of the commit in the list.
    pub index: usize,
    pub files: Vec<ConflictFile>,
    /// Where the developer resolves the conflict.
    pub folder: PathBuf,
}

/// What a conflicting file looks like right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    HasMarkers,
    /// A submodule for which no version was chosen.
    Undecided,
    Deleted,
    TargetVersion,
    CommitVersion,
    Edited,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolutionStatus {
    /// In the order of [`Conflict::files`].
    pub files: Vec<FileState>,
    /// Other files that would be committed too, such as editor backups.
    pub other_changes: Vec<String>,
    /// The developer has already committed the resolution.
    pub committed: bool,
}

#[derive(Default)]
struct Changes {
    /// Everything that belongs to the backport.
    ours: Vec<(String, Status)>,
    /// Paths to leave alone, without a trailing slash.
    foreign: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The commit at this position is done.
    Advanced(usize),
    Conflict(Conflict),
    Finished(Report),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    /// The developer stopped at the commit at this position.
    Aborted {
        index: usize,
    },
    /// Git reported an error at the commit at this position.
    Failed {
        index: usize,
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchFate {
    Kept,
    /// Nothing was applied, so the new branch was removed again.
    Removed,
    /// Nothing was applied, so the overwritten branch was put back.
    Restored,
}

/// What a backport left checked out in the user's repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutFate {
    /// The backport ran in a worktree.
    Untouched,
    OnBackportBranch,
    /// Back on this branch or commit.
    SwitchedBack(String),
    NotSwitchedBack {
        previous: String,
        error: String,
    },
}

/// The temporary worktree is still there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftoverWorktree {
    pub path: PathBuf,
    /// Why it was not removed.
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub outcome: Outcome,
    pub items: Vec<Item>,
    pub branch: String,
    pub branch_fate: BranchFate,
    /// The branch replaced an existing one that can still be restored.
    pub replaced_branch: bool,
    pub checkout: CheckoutFate,
    pub leftover_worktree: Option<LeftoverWorktree>,
    tip: Oid,
    previous_tip: Option<Oid>,
}

impl Report {
    pub fn applied(&self) -> usize {
        self.count(|status| matches!(status, CommitStatus::Applied { .. }))
    }

    pub fn skipped(&self) -> usize {
        self.count(|status| matches!(status, CommitStatus::SkippedEmpty | CommitStatus::SkippedByUser))
    }

    fn count(&self, matches: impl Fn(&CommitStatus) -> bool) -> usize {
        self.items.iter().filter(|item| matches(&item.status)).count()
    }

    /// Deletes the backport branch, or puts back the branch it replaced.
    pub fn discard_branch(&self, repository: &Repo) -> Result<BranchFate> {
        discard_branch(repository, &self.branch, self.tip, self.previous_tip)
    }
}

/// A running backport.
///
/// Works in its own worktree or in the user's checkout, see [`Workspace`].
/// Call [`next`](Self::next) until it reports a conflict or the end.
pub struct BackportSession {
    repo: Repo,
    plan: BackportPlan,
    place: Place,
    git: Repository,
    items: Vec<Item>,
    position: usize,
    conflict: Option<Conflict>,
    /// Files the current commit added, as opposed to the developer.
    added: BTreeSet<String>,
    /// The commit the backport branch points to.
    tip: Oid,
    start: Oid,
    previous_tip: Option<Oid>,
    finished: bool,
}

enum Place {
    Worktree(Worktree),
    Checkout(Checkout),
}

impl Place {
    fn path(&self) -> &Path {
        match self {
            Self::Worktree(worktree) => &worktree.path,
            Self::Checkout(checkout) => &checkout.path,
        }
    }
}

impl BackportSession {
    /// Creates the backport branch and checks it out.
    pub fn start(plan: BackportPlan) -> Result<Self> {
        let repo = Repo::open(&plan.repository)?;
        let name = &plan.branch;
        if plan.commits.is_empty() {
            return Err(Error::NothingSelected);
        }
        if !Branch::name_is_valid(name).unwrap_or(false) {
            return Err(Error::InvalidBranchName(name.clone()));
        }
        if [&plan.source, &plan.target].contains(&&BranchRef::local(name)) {
            return Err(Error::BranchInUse(name.clone()));
        }
        if repo.git.signature().is_err() {
            return Err(Error::NoIdentity);
        }

        // Comes before the existing branch, which may be from a crashed backport.
        let checkout = match plan.workspace {
            Workspace::Worktree => None,
            Workspace::Repository => {
                let root = &plan.worktree_root;
                Some(Checkout::prepare(&repo, root, &plan.target)?)
            }
        };
        let start = repo.tip_id(&plan.target)?;
        let previous_tip = match repo.git.find_branch(name, BranchType::Local) {
            Ok(_) if !plan.overwrite => return Err(Error::BranchExists(name.clone())),
            Ok(existing) => {
                if let Some(path) = repo.checked_out_at(name) {
                    let branch = name.clone();
                    return Err(Error::BranchCheckedOut { branch, path });
                }
                existing.get().target()
            }
            Err(_) => None,
        };
        set_branch(&repo, name, start, "portside: start backport")?;

        let opened = match checkout {
            None => open_worktree(&repo, &plan),
            Some(checkout) => open_checkout(checkout, &plan),
        };
        let (place, git) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                return Err(match discard_branch(&repo, name, start, previous_tip) {
                    Ok(_) => error,
                    Err(_) => Error::NotRestored {
                        source: Box::new(error),
                        branch: name.clone(),
                        previous: previous_tip,
                    },
                });
            }
        };

        let items = plan
            .commits
            .iter()
            .map(|commit| Item {
                commit: commit.clone(),
                status: CommitStatus::Pending,
            })
            .collect();
        Ok(Self {
            repo,
            plan,
            place,
            git,
            items,
            position: 0,
            conflict: None,
            added: BTreeSet::new(),
            tip: start,
            start,
            previous_tip,
            finished: false,
        })
    }

    pub fn workspace(&self) -> Workspace {
        self.plan.workspace
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The commit being worked on. Equal to the number of commits at the end.
    pub fn position(&self) -> usize {
        self.position
    }

    /// Applies the next commit or finishes after the last one.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Step> {
        if self.finished || self.conflict.is_some() {
            return Err(Error::WrongState("Applying the next commit"));
        }
        let Some(item) = self.items.get(self.position) else {
            return Ok(Step::Finished(self.finish(Outcome::Completed)));
        };
        self.expect_head()?;
        let commit = self.git.find_commit(item.commit.id).during("Reading the commit")?;
        if let Place::Checkout(checkout) = &self.place {
            checkout.check_commit(&self.git, &commit, self.tip)?;
        }

        let mut checkout = CheckoutBuilder::new();
        checkout
            .safe()
            .overwrite_ignored(false)
            .allow_conflicts(true)
            .conflict_style_merge(true);
        checkout
            .our_label(self.plan.target.name())
            .and_then(|checkout| checkout.their_label(&item.commit.short_id))
            .during("Applying the commit")?;
        let mut options = CherrypickOptions::new();
        options.checkout_builder(checkout);
        self.git
            .cherrypick(&commit, Some(&mut options))
            .during("Applying the commit")?;
        drop(commit);

        self.added = self.added_to(&self.git.index().during("Reading the changed files")?)?;
        let files = self.conflicting_files()?;
        // Once the developer stages them, they look like their own.
        let brought = files.iter().filter(|file| file.target.is_none());
        self.added.extend(brought.map(|file| file.path.clone()));
        if !files.is_empty() {
            let conflict = Conflict {
                index: self.position,
                files,
                folder: self.place.path().to_owned(),
            };
            self.conflict = Some(conflict.clone());
            return Ok(Step::Conflict(conflict));
        }
        self.commit(false)
    }

    /// How far the developer got with the current conflict.
    pub fn resolution_status(&self) -> Result<ResolutionStatus> {
        let Some(conflict) = &self.conflict else {
            return Ok(ResolutionStatus::default());
        };
        let files = conflict
            .files
            .iter()
            .map(|file| self.file_state(file))
            .collect::<Result<_>>()?;

        let unstaged = Status::WT_NEW | Status::WT_MODIFIED | Status::WT_DELETED | Status::WT_TYPECHANGE;
        let other_changes = self
            .changes()?
            .ours
            .into_iter()
            .filter(|(_, status)| status.intersects(unstaged))
            .map(|(path, _)| path)
            .filter(|path| conflict.files.iter().all(|file| file.path != *path))
            .collect();
        Ok(ResolutionStatus {
            files,
            other_changes,
            committed: self.manual_commit().is_some(),
        })
    }

    /// The tip of the backport branch if the developer moved it with
    /// `git commit` or `git cherry-pick --continue` during a conflict.
    fn manual_commit(&self) -> Option<Oid> {
        self.conflict.as_ref()?;
        let git = &self.repo.git;
        let branch = git.find_branch(&self.plan.branch, BranchType::Local).ok()?;
        let tip = branch.get().target()?;
        (tip != self.tip && git.graph_descendant_of(tip, self.tip).ok()?).then_some(tip)
    }

    /// Whether the developer has already committed the current resolution.
    pub fn is_committed(&self) -> bool {
        self.manual_commit().is_some()
    }

    /// Decides which commit of the submodule at `path` the backport uses.
    pub fn choose_submodule(&mut self, path: &str, side: Side) -> Result<()> {
        const ACTION: &str = "Choosing the submodule's version";
        let files = self.conflict.iter().flat_map(|conflict| &conflict.files);
        let file = files
            .filter(|file| file.kind == ConflictKind::Submodule)
            .find(|file| file.path == path)
            .ok_or(Error::WrongState(ACTION))?;
        let version = match side {
            Side::Target => file.target,
            Side::Commit => file.commit,
        };
        if self.is_committed() {
            return Err(Error::AlreadyCommitted);
        }
        self.expect_head()?;
        let mut index = self.git.index().during(ACTION)?;
        index.read(true).during(ACTION)?;
        // Fails if there is no conflict any more, such as after another choice.
        let _ = index.conflict_remove(path.as_ref());
        match version {
            Some(Version { id, mode }) => index
                .add(&IndexEntry {
                    ctime: IndexTime::new(0, 0),
                    mtime: IndexTime::new(0, 0),
                    dev: 0,
                    ino: 0,
                    mode,
                    uid: 0,
                    gid: 0,
                    file_size: 0,
                    id,
                    flags: 0,
                    flags_extended: 0,
                    path: path.into(),
                })
                .during(ACTION)?,
            None => {
                let _ = index.remove_path(path.as_ref());
            }
        }
        index.write().during(ACTION)
    }

    /// Commits all changes as the resolution of the conflict.
    ///
    /// Files that still contain conflict markers are refused unless
    /// `accept_markers` is set, as the markers can be legitimate content.
    pub fn continue_after_resolve(&mut self, accept_markers: bool) -> Result<Step> {
        const ACTION: &str = "Committing the resolution";
        let Some(conflict) = self.conflict.clone() else {
            return Err(Error::WrongState("Continuing"));
        };
        let head = self.head()?;
        if head != self.tip {
            return self.accept_manual_commit(head);
        }

        let mut unresolved = Vec::new();
        for file in &conflict.files {
            match self.file_state(file)? {
                FileState::Undecided => {
                    return Err(Error::UndecidedSubmodule(file.path.clone()));
                }
                FileState::HasMarkers => unresolved.push(file.path.clone()),
                _ => {}
            }
        }
        if !accept_markers && !unresolved.is_empty() {
            return Err(Error::UnresolvedMarkers(unresolved));
        }

        let mut index = self.git.index().during(ACTION)?;
        // The developer may have staged files with another program.
        index.read(true).during(ACTION)?;
        // Staging can take a while, so the branch may have changed since.
        let staged = self
            .stage_resolution(&mut index, &conflict)
            .and_then(|()| self.check_staged(&index))
            .and_then(|()| self.expect_head());
        if let Err(error) = staged {
            // Every use of the index shares this copy, so it has to match the file again.
            index.read(true).during(ACTION)?;
            return Err(error);
        }
        index.write().during(ACTION)?;
        self.commit(true)
    }

    /// Adds all changes to `index`, but does not write it.
    fn stage_resolution(&self, index: &mut Index, conflict: &Conflict) -> Result<()> {
        const ACTION: &str = "Committing the resolution";
        let (submodules, files): (Vec<_>, Vec<_>) = conflict
            .files
            .iter()
            .partition(|file| file.kind == ConflictKind::Submodule);
        let mut foreign = self.changes()?.foreign;
        // The index already has the chosen version. The folder can have another one.
        foreign.extend(submodules.iter().map(|file| file.path.clone()));
        let mut skip = |path: &Path, _: &[u8]| {
            let path = path.to_string_lossy();
            i32::from(foreign.contains(path.trim_end_matches('/')))
        };
        index
            .add_all(["*"], IndexAddOption::DEFAULT, Some(&mut skip))
            .during(ACTION)?;
        index.update_all(["*"], Some(&mut skip)).during(ACTION)?;
        for file in files {
            let path = file.path.as_ref();
            if self.place.path().join(&file.path).symlink_metadata().is_ok() {
                index.add_path(path).during(ACTION)?;
            } else {
                // Fails if the entry is already gone, which is the goal.
                let _ = index.conflict_remove(path);
                let _ = index.remove_path(path);
            }
        }
        Ok(())
    }

    /// Drops the conflicting commit and everything changed for it.
    pub fn skip(&mut self) -> Result<Step> {
        if self.conflict.is_none() {
            return Err(Error::WrongState("Skipping"));
        }
        if self.is_committed() {
            return Err(Error::AlreadyCommitted);
        }
        self.reset()?;
        Ok(self.advance(CommitStatus::SkippedByUser))
    }

    /// Stops the backport. Commits applied so far stay on the backport branch.
    pub fn abort(&mut self) -> Report {
        let index = self.position;
        self.finish(Outcome::Aborted { index })
    }

    /// Stops the backport because a step returned `error`.
    pub fn fail(&mut self, error: &Error) -> Report {
        let index = self.position;
        self.finish(Outcome::Failed {
            index,
            error: error.to_string(),
        })
    }

    /// Commits the index, or skips the commit if it changes nothing.
    fn commit(&mut self, resolved: bool) -> Result<Step> {
        const ACTION: &str = "Creating the commit";
        self.expect_head()?;
        let original = self
            .git
            .find_commit(self.items[self.position].commit.id)
            .during(ACTION)?;
        let parent = self.git.find_commit(self.tip).during(ACTION)?;
        let mut index = self.git.index().during(ACTION)?;
        let tree = index.write_tree().during(ACTION)?;
        if tree == parent.tree_id() {
            drop((original, parent));
            self.reset()?;
            return Ok(self.advance(CommitStatus::SkippedEmpty));
        }

        let tree = self.git.find_tree(tree).during(ACTION)?;
        let committer = self.git.signature().map_err(|_| Error::NoIdentity)?;
        let id = self
            .git
            .commit(
                // Not HEAD, which can change at any moment. Fails if the branch moved.
                Some(self.reference().as_str()),
                &author(&original),
                &committer,
                &self.message(&original),
                &tree,
                &[&parent],
            )
            .during(ACTION)?;
        drop((original, parent, tree));
        self.tip = id;
        self.git.cleanup_state().during(ACTION)?;
        Ok(self.advance(CommitStatus::Applied { id, resolved }))
    }

    fn message(&self, original: &Commit<'_>) -> String {
        let message = decode(original, original.message_raw_bytes());
        if self.plan.note_origin {
            with_origin_note(&message, original.id())
        } else {
            message
        }
    }

    /// The developer ran `git commit` or `git cherry-pick --continue`.
    fn accept_manual_commit(&mut self, head: Oid) -> Result<Step> {
        const ACTION: &str = "Reading the new commit";
        if !self.git.graph_descendant_of(head, self.tip).during(ACTION)? {
            return Err(self.branch_moved());
        }
        if !self.changes()?.ours.is_empty() {
            return Err(Error::UncommittedAfterCommit);
        }
        self.git.cleanup_state().during(ACTION)?;
        self.tip = head;
        Ok(self.advance(CommitStatus::Applied {
            id: head,
            resolved: true,
        }))
    }

    fn advance(&mut self, status: CommitStatus) -> Step {
        let index = self.position;
        self.items[index].status = status;
        self.position += 1;
        self.conflict = None;
        self.added.clear();
        Step::Advanced(index)
    }

    fn reference(&self) -> BranchRef {
        BranchRef::local(&self.plan.branch)
    }

    /// The commit that is checked out, provided it is on our branch.
    fn head(&self) -> Result<Oid> {
        let head = self.git.head().during("Reading the current branch")?;
        if head.name_bytes() != self.reference().as_str().as_bytes() {
            return Err(Error::UnexpectedHead(self.plan.branch.clone()));
        }
        head.target()
            .ok_or_else(|| Error::UnexpectedHead(self.plan.branch.clone()))
    }

    /// Has to hold before every change: our branch is checked out, at the commit where the last step left it.
    fn expect_head(&self) -> Result<()> {
        if self.head()? == self.tip {
            Ok(())
        } else {
            Err(self.branch_moved())
        }
    }

    fn branch_moved(&self) -> Error {
        Error::BranchMoved {
            branch: self.plan.branch.clone(),
            expected: self.tip,
        }
    }

    /// Goes back to the last applied commit and drops all changes. New files
    /// only disappear if they are in a worktree or come from the commit.
    fn reset(&mut self) -> Result<()> {
        const ACTION: &str = "Resetting the files";
        self.expect_head()?;
        let in_checkout = matches!(self.place, Place::Checkout(_));
        if in_checkout {
            // Files the developer staged would otherwise count as Git's own.
            let mut index = self.git.index().during(ACTION)?;
            index.read(true).during(ACTION)?;
            for path in self.added_to(&index)?.difference(&self.added) {
                index.remove_path(path.as_ref()).during(ACTION)?;
            }
            index.write().during(ACTION)?;
        }

        let commit = self.git.find_object(self.tip, None).during(ACTION)?;
        let mut options = CheckoutBuilder::new();
        options.force().remove_untracked(!in_checkout);
        self.git
            .reset(&commit, ResetType::Hard, Some(&mut options))
            .during(ACTION)?;
        drop(commit);
        self.git.cleanup_state().during(ACTION)?;

        if in_checkout {
            // What is still there must not end up in the next commit.
            let remaining = self.changes()?.ours;
            if let Place::Checkout(checkout) = &mut self.place {
                checkout.protect(remaining.into_iter().map(|(path, _)| path));
            }
        }
        Ok(())
    }

    /// Files the developer staged although they never belong into a commit.
    fn check_staged(&self, index: &Index) -> Result<()> {
        let Place::Checkout(checkout) = &self.place else {
            return Ok(());
        };
        let added = self.added_to(index)?;
        let staged = added.difference(&self.added);
        let protected: Vec<_> = staged.filter(|path| checkout.protects(path)).cloned().collect();
        if protected.is_empty() {
            Ok(())
        } else {
            Err(Error::ProtectedFiles(protected))
        }
    }

    /// Files in `index` that the last applied commit does not have.
    fn added_to(&self, index: &Index) -> Result<BTreeSet<String>> {
        const ACTION: &str = "Reading the changed files";
        let tree = self
            .git
            .find_commit(self.tip)
            .and_then(|tip| tip.tree())
            .during(ACTION)?;
        let diff = self
            .git
            .diff_tree_to_index(Some(&tree), Some(index), None)
            .during(ACTION)?;
        Ok(diff
            .deltas()
            .filter(|delta| delta.status() == Delta::Added)
            .filter_map(|delta| delta.new_file().path_bytes())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect())
    }

    /// Uncommitted changes, apart from ignored files.
    fn changes(&self) -> Result<Changes> {
        const ACTION: &str = "Reading the changed files";
        let mut options = StatusOptions::new();
        options.include_untracked(true).recurse_untracked_dirs(true);
        let statuses = self.git.statuses(Some(&mut options)).during(ACTION)?;
        let index = self.git.index().during(ACTION)?;
        let mut changes = Changes::default();
        for entry in &statuses {
            let path = String::from_utf8_lossy(entry.path_bytes()).into_owned();
            let status = entry.status();
            let foreign = match &self.place {
                Place::Worktree(_) => false,
                Place::Checkout(checkout) if status.is_wt_new() => checkout.protects(&path),
                // Switching branches does not update submodules, so they look changed.
                Place::Checkout(_) => {
                    status == Status::WT_MODIFIED
                        && index
                            .get_path(path.as_ref(), 0)
                            .is_some_and(|entry| entry.mode == u32::from(FileMode::Commit))
                }
            };
            if foreign {
                let path = path.trim_end_matches('/').to_owned();
                changes.foreign.insert(path);
            } else {
                changes.ours.push((path, status));
            }
        }
        Ok(changes)
    }

    fn conflicting_files(&self) -> Result<Vec<ConflictFile>> {
        const ACTION: &str = "Reading the conflicts";
        let index = self.git.index().during(ACTION)?;
        if !index.has_conflicts() {
            return Ok(Vec::new());
        }
        index
            .conflicts()
            .during(ACTION)?
            .map(|conflict| conflict.map(conflict_file).during(ACTION))
            .collect()
    }

    fn file_state(&self, file: &ConflictFile) -> Result<FileState> {
        if file.kind == ConflictKind::Submodule {
            return self.submodule_state(file);
        }
        let path = self.place.path().join(&file.path);
        let Ok(metadata) = path.symlink_metadata() else {
            return Ok(FileState::Deleted);
        };
        // Links and submodules have no text to search for markers.
        if !metadata.is_file() {
            return Ok(FileState::Edited);
        }
        let content = fs::read(&path).map_err(|source| Error::Io {
            action: "Reading a file",
            path: path.clone(),
            source,
        })?;
        if has_conflict_markers(&content) {
            return Ok(FileState::HasMarkers);
        }
        let blob = Oid::hash_object(ObjectType::Blob, &content).ok();
        Ok(if blob.is_some() && blob == file.target.map(|version| version.id) {
            FileState::TargetVersion
        } else if blob.is_some() && blob == file.commit.map(|version| version.id) {
            FileState::CommitVersion
        } else {
            FileState::Edited
        })
    }

    /// Only the index counts, as the folder can be empty or on any commit.
    fn submodule_state(&self, file: &ConflictFile) -> Result<FileState> {
        const ACTION: &str = "Reading the submodule's version";
        let path: &Path = file.path.as_ref();
        let mut index = self.git.index().during(ACTION)?;
        index.read(false).during(ACTION)?;
        if (1..=3).any(|stage| index.get_path(path, stage).is_some()) {
            return Ok(FileState::Undecided);
        }
        let chosen = index.get_path(path, 0).map(|entry| Version {
            id: entry.id,
            mode: entry.mode,
        });
        Ok(if chosen == file.target {
            FileState::TargetVersion
        } else if chosen == file.commit {
            FileState::CommitVersion
        } else if chosen.is_none() {
            FileState::Deleted
        } else {
            FileState::Edited
        })
    }

    /// Drops the changes of an unfinished commit and leaves the backport branch.
    fn switch_back(&mut self) -> Result<()> {
        let Place::Checkout(checkout) = &self.place else {
            return Ok(());
        };
        if checkout.has_left(&self.git) {
            return Ok(());
        }
        self.reset()?;
        match &self.place {
            Place::Checkout(checkout) => checkout.leave(&self.git),
            Place::Worktree(_) => Ok(()),
        }
    }

    fn remove_worktree(&mut self) -> Result<()> {
        // Someone who changed the branch may have work in the folder.
        if self.place.path().exists() {
            self.expect_head()?;
        }
        match &mut self.place {
            Place::Worktree(worktree) => worktree.remove(&self.repo, &self.plan.worktree_root),
            Place::Checkout(_) => Ok(()),
        }
    }

    fn finish(&mut self, outcome: Outcome) -> Report {
        self.finished = true;
        if let Some(id) = self.manual_commit() {
            // It stays on the branch, so it has to be in the report.
            self.items[self.position].status = CommitStatus::Applied { id, resolved: true };
            self.tip = id;
        }
        let applied = self
            .items
            .iter()
            .any(|item| matches!(item.status, CommitStatus::Applied { .. }));

        let mut leftover_worktree = None;
        let checkout = match &self.place {
            Place::Worktree(_) => {
                if let Err(error) = self.remove_worktree() {
                    leftover_worktree = Some(LeftoverWorktree {
                        path: self.place.path().to_owned(),
                        error: error.to_string(),
                    });
                }
                CheckoutFate::Untouched
            }
            Place::Checkout(_) if outcome == Outcome::Completed && applied => CheckoutFate::OnBackportBranch,
            Place::Checkout(checkout) => {
                let previous = checkout.previous();
                match self.switch_back() {
                    Ok(()) => CheckoutFate::SwitchedBack(previous),
                    Err(error) => CheckoutFate::NotSwitchedBack {
                        previous,
                        error: error.to_string(),
                    },
                }
            }
        };
        self.conflict = None;
        // A branch identical to the target is of no use to anyone. It stays if
        // it is still checked out.
        let branch_fate = if applied {
            BranchFate::Kept
        } else {
            discard_branch(&self.repo, &self.plan.branch, self.start, self.previous_tip).unwrap_or(BranchFate::Kept)
        };
        Report {
            outcome,
            items: self.items.clone(),
            branch: self.plan.branch.clone(),
            branch_fate,
            replaced_branch: self.previous_tip.is_some(),
            checkout,
            leftover_worktree,
            tip: self.tip,
            previous_tip: self.previous_tip,
        }
    }
}

fn open_worktree(repo: &Repo, plan: &BackportPlan) -> Result<(Place, Repository)> {
    let mut worktree = Worktree::create(repo, &plan.worktree_root, &plan.branch)?;
    match worktree.open() {
        Ok(git) => Ok((Place::Worktree(worktree), git)),
        Err(error) => {
            let _ = worktree.remove(repo, &plan.worktree_root);
            Err(error)
        }
    }
}

fn open_checkout(checkout: Checkout, plan: &BackportPlan) -> Result<(Place, Repository)> {
    let git = Repository::open(&checkout.path).during("Opening the repository")?;
    if let Err(error) = checkout.enter(&git, &plan.branch) {
        let _ = checkout.leave(&git);
        return Err(error);
    }
    Ok((Place::Checkout(checkout), git))
}

fn set_branch(repo: &Repo, name: &str, target: Oid, log: &str) -> Result<()> {
    repo.git
        .reference(&format!("refs/heads/{name}"), target, true, log)
        .during("Creating the backport branch")?;
    Ok(())
}

/// Undoes the creation of `name`, unless someone else moved it since.
fn discard_branch(repo: &Repo, name: &str, expected: Oid, previous: Option<Oid>) -> Result<BranchFate> {
    let mut branch = repo
        .git
        .find_branch(name, BranchType::Local)
        .map_err(|_| Error::BranchNotFound(name.to_owned()))?;
    if branch.get().target() != Some(expected) {
        return Ok(BranchFate::Kept);
    }
    if let Some(path) = repo.checked_out_at(name) {
        let branch = name.to_owned();
        return Err(Error::BranchCheckedOut { branch, path });
    }
    match previous {
        Some(previous) => {
            set_branch(repo, name, previous, "portside: restore branch")?;
            Ok(BranchFate::Restored)
        }
        None => {
            branch.delete().during("Deleting the backport branch")?;
            Ok(BranchFate::Removed)
        }
    }
}

/// The author as UTF-8, like the message.
fn author(original: &Commit<'_>) -> Signature<'static> {
    let author = original.author();
    let name = decode(original, author.name_bytes());
    let email = decode(original, author.email_bytes());
    if name.as_bytes() == author.name_bytes() && email.as_bytes() == author.email_bytes() {
        return author.to_owned();
    }
    Signature::new(&name, &email, &author.when()).unwrap_or_else(|_| author.to_owned())
}

fn conflict_file(conflict: IndexConflict) -> ConflictFile {
    let IndexConflict { ancestor, our, their } = conflict;
    let is_submodule = [&ancestor, &our, &their]
        .into_iter()
        .flatten()
        .any(|entry| entry.mode == u32::from(FileMode::Commit));
    let kind = match (&ancestor, &our, &their) {
        _ if is_submodule => ConflictKind::Submodule,
        (Some(_), Some(_), Some(_)) => ConflictKind::BothModified,
        (None, Some(_), Some(_)) => ConflictKind::BothAdded,
        (Some(_), None, Some(_)) => ConflictKind::DeletedOnTarget,
        (Some(_), Some(_), None) => ConflictKind::DeletedInCommit,
        _ => ConflictKind::Moved,
    };
    let version = |entry: &IndexEntry| Version {
        id: entry.id,
        mode: entry.mode,
    };
    let (target, commit) = (our.as_ref().map(version), their.as_ref().map(version));
    let path = our
        .or(their)
        .or(ancestor)
        .map(|entry| String::from_utf8_lossy(&entry.path).into_owned())
        .unwrap_or_default();
    ConflictFile {
        path,
        kind,
        target,
        commit,
    }
}

fn has_conflict_markers(content: &[u8]) -> bool {
    let has_line = |marker: &[u8]| {
        content
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(marker))
    };
    has_line(b"<<<<<<< ") || has_line(b">>>>>>> ")
}
