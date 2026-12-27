use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong, worded for the person reading it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} is not a folder", .0.display())]
    NotAFolder(PathBuf),

    #[error("{} is not a Git repository", .0.display())]
    NotARepository(PathBuf),

    #[error("{} is a bare repository", .0.display())]
    BareRepository(PathBuf),

    #[error("The branch {0} does not exist")]
    BranchNotFound(String),

    #[error("{0:?} is not a valid branch name")]
    InvalidBranchName(String),

    #[error("The branch {0} already exists")]
    BranchExists(String),

    #[error("The branch {0} is the source or target of this backport")]
    BranchInUse(String),

    #[error("The branch {branch} is checked out in {}", .path.display())]
    BranchCheckedOut { branch: String, path: PathBuf },

    #[error("Git does not know who you are")]
    NoIdentity,

    #[error("No commits are selected")]
    NothingSelected,

    #[error("Some files still contain conflict markers: {}", .0.join(", "))]
    UnresolvedMarkers(Vec<String>),

    #[error("The submodule {0} has two versions to choose from")]
    UndecidedSubmodule(String),

    #[error("This commit was already applied in a terminal")]
    AlreadyCommitted,

    #[error("There is a new commit, but also changes that are not committed")]
    UncommittedAfterCommit,

    #[error("The branch {0} is no longer checked out")]
    UnexpectedHead(String),

    #[error("The branch {branch} is no longer at commit {}", &.expected.to_string()[..7])]
    BranchMoved { branch: String, expected: git2::Oid },

    #[error("Files that do not belong to the backport are staged: {}", shortened(.0))]
    ProtectedFiles(Vec<String>),

    #[error("{} is used by another Portside window", .0.display())]
    WorktreeInUse(PathBuf),

    #[error("{} is not a worktree that Portside created", .0.display())]
    NotOurWorktree(PathBuf),

    #[error("The worktree {} has changed in the meantime", .0.display())]
    WorktreeChanged(PathBuf),

    #[error("The repository has uncommitted changes: {}", shortened(.0))]
    UncommittedChanges(Vec<String>),

    #[error("A {0} is in progress in the repository")]
    OperationInProgress(&'static str),

    #[error("The repository uses {0}, which Portside only supports with a separate worktree")]
    NeedsWorktree(String),

    #[error("{} is not tracked by Git and would be overwritten", .0.display())]
    WouldOverwrite(PathBuf),

    #[error("{0} is not possible right now")]
    WrongState(&'static str),

    #[error("{source}\n{}", not_restored(.branch, .previous))]
    NotRestored {
        /// Why the backport could not start.
        source: Box<Error>,
        branch: String,
        /// The last commit of the branch that was to be overwritten.
        previous: Option<git2::Oid>,
    },

    #[error("{action} failed: {}", .source.message())]
    Git { action: &'static str, source: git2::Error },

    #[error("{action} failed for {}: {source}", .path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("The program git was not found")]
    GitMissing,

    #[error("{remote} already has a different version of {branch}")]
    PushRejected { remote: String, branch: String },

    #[error("Pushing to {remote} failed:\n{message}")]
    Push { remote: String, message: String },

    #[error("The settings in {} could not be read: {message}", .path.display())]
    Settings { path: PathBuf, message: String },
}

impl Error {
    /// What the developer can do about it.
    pub fn hint(&self) -> Option<&'static str> {
        Some(match self {
            Self::NotAFolder(_) => "Choose an existing folder, or start Portside with one: portside <repository>",
            Self::NotARepository(_) => "Choose a folder that contains a Git repository.",
            Self::BareRepository(_) => "Choose a clone that has a working tree.",
            Self::BranchNotFound(_) => "It may have been deleted or renamed. Reload the branches.",
            Self::InvalidBranchName(_) => "Branch names cannot contain spaces, \"..\", or any of ~ ^ : ? * [ \\.",
            Self::BranchExists(_) => "Choose another name or overwrite the branch.",
            Self::BranchInUse(_) => "Choose another name for the backport branch.",
            Self::BranchCheckedOut { .. } => {
                "Check out another branch there, or choose another name for the backport branch."
            }
            Self::NoIdentity => "Set your name and email with git config --global user.name and user.email.",
            Self::UnresolvedMarkers(_) => "Remove the <<<<<<< and >>>>>>> lines, then continue.",
            Self::UndecidedSubmodule(_) => "Choose the version to keep, then continue.",
            Self::AlreadyCommitted => {
                "To keep it, choose to resolve manually and continue. To skip it, first remove it with git reset --hard HEAD~1."
            }
            Self::UncommittedAfterCommit => "Commit or discard the remaining changes, then continue.",
            Self::UnexpectedHead(_) => "Check out the backport branch again, or abort.",
            Self::BranchMoved { .. } => {
                "Portside stopped so that nothing is lost. Put the branch back to this commit, or abort."
            }
            Self::ProtectedFiles(_) => {
                "Git ignored them, or they were left over from a skipped commit. Unstage them with git restore --staged, then continue."
            }
            Self::NotOurWorktree(_) => {
                "Portside does not delete it. If you do not need it any more, use git worktree remove."
            }
            Self::WorktreeChanged(_) => "Reload the branches to see what it contains now.",
            Self::WorktreeInUse(_) => "Finish or abort the backport in the other window first.",
            Self::UncommittedChanges(_) => "Commit or stash them, or choose a separate worktree in the settings.",
            Self::OperationInProgress("cherry-pick") => {
                "Finish it, or run git cherry-pick --abort. If it is from an interrupted backport, git switch - then returns to your branch."
            }
            Self::OperationInProgress(_) => "Finish or abort it first.",
            Self::NeedsWorktree(_) => "Choose a separate worktree in the settings.",
            Self::NotRestored { previous, .. } => match previous {
                Some(_) => "Put it back in a terminal with git branch --force.",
                None => "Check which branch your repository is on, then delete it.",
            },
            Self::WouldOverwrite(_) => "Move or delete the file, or choose a separate worktree in the settings.",
            Self::GitMissing => "Portside pushes with it. Install Git, or push from another program.",
            Self::PushRejected { .. } => {
                "Backport again with another branch name or replace the branch in a terminal with git push --force-with-lease."
            }
            Self::Push { .. } => {
                "Portside runs git push. If it asks for a password or a new host there, run it in a terminal once."
            }
            _ => return None,
        })
    }
}

fn not_restored(branch: &str, previous: &Option<git2::Oid>) -> String {
    match previous {
        Some(commit) => {
            format!("The branch {branch} was overwritten and could not be put back. It was at {commit}.")
        }
        None => format!("The new branch {branch} could not be removed."),
    }
}

pub(crate) fn shortened(files: &[String]) -> String {
    const SHOWN: usize = 3;
    let mut text = files[..files.len().min(SHOWN)].join(", ");
    if files.len() > SHOWN {
        text += &format!(" and {} more", files.len() - SHOWN);
    }
    text
}

/// Names the failed step, which libgit2's own message leaves out.
pub(crate) trait During<T> {
    fn during(self, action: &'static str) -> Result<T>;
}

impl<T> During<T> for std::result::Result<T, git2::Error> {
    fn during(self, action: &'static str) -> Result<T> {
        self.map_err(|source| Error::Git { action, source })
    }
}
