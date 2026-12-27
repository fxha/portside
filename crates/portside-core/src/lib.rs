//! Git backporting without any user interface.
//!
//! Everything here is synchronous and works on a local repository. Callers
//! that must not block, such as the GUI, run it on a background thread.

#![forbid(unsafe_code)]

mod backport;
mod checkout;
mod commits;
mod error;
mod push;
mod repo;
mod settings;
mod worktree;

pub use backport::{
    BackportPlan, BackportSession, BranchFate, CheckoutFate, CommitStatus, Conflict, ConflictFile, ConflictKind,
    FileState, Item, LeftoverWorktree, Outcome, Report, ResolutionStatus, Side, Step,
};
pub use commits::{CommitInfo, CommitList, EmptyReason};
pub use error::{Error, Result};
pub use git2::Oid;
pub use push::{RequestKind, RequestLink};
pub use repo::{BranchInfo, BranchKind, BranchRef, ExistingBranch, Repo, UpstreamLag};
pub use settings::{DEFAULT_BRANCH_TEMPLATE, Settings, ThemePreference, Workspace, branch_name};
pub use worktree::{Contents, Leftover};
