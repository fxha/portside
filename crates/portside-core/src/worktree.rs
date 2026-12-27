use std::fs::{self, File, OpenOptions, TryLockError};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use git2::{BranchType, Repository, Status, StatusOptions, WorktreeAddOptions, WorktreePruneOptions};

use crate::error::During;
use crate::repo::unique_commits;
use crate::{Error, Repo, Result};

/// Tells the worktrees in `.git/worktrees` apart. It does not prove that one is
/// Portside's own, only the record in the lock file does.
const PREFIX: &str = "portside-";

/// A worktree an earlier run did not clean up, for example after a crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub name: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    /// None if that could not be found out.
    pub contents: Option<Contents>,
}

/// What would be lost with a worktree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Contents {
    /// Files with uncommitted changes, which may be conflict resolutions.
    pub changed_files: usize,
    /// There are files that Git ignores.
    pub ignored_files: bool,
    /// Commits made without a branch, which no other branch or tag contains.
    pub lost_commits: usize,
}

/// The temporary worktree of a running backport.
///
/// The lock file next to it tells other Portside windows that it is in use.
/// The operating system releases it when the process ends, however it ends.
/// The file also records that Portside created the worktree. It is never deleted:
/// another window could have opened it already and would lose its lock and record.
pub(crate) struct Worktree {
    pub name: String,
    pub path: PathBuf,
    lock: Option<Lock>,
}

impl Worktree {
    /// Checks out `branch` in a new worktree below `root`.
    pub fn create(repo: &Repo, root: &Path, branch: &str) -> Result<Self> {
        const ACTION: &str = "Creating the worktree";
        let slug: String = branch
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' })
            .collect();
        // Two branch names can share a slug, so the name also carries a hash.
        let name = format!("{PREFIX}{}-{:08x}", slug.trim_matches('.'), short_hash(branch));
        let path = repo_dir(repo, root).join(&name[PREFIX.len()..]);

        let parent = path.parent().expect("the path was just joined");
        fs::create_dir_all(parent).map_err(io("Creating the folder", parent))?;
        let lock = lock(&path)?;
        let reference = repo.git.find_branch(branch, BranchType::Local).during(ACTION)?;
        let mut options = WorktreeAddOptions::new();
        options.reference(Some(reference.get()));
        let registered = registration(repo, &name);
        // An interrupted backport may have left them, with work of the developer.
        let is_new = [&path, &registered]
            .iter()
            .all(|folder| folder.symlink_metadata().is_err());
        if is_new {
            // Beforehand, because the worktree also has to be recognized after a crash
            // while its files are written.
            lock.record(&registered)
                .map_err(io("Recording the worktree", &lock_path(&path)))?;
        }
        if let Err(error) = repo.git.worktree(&name, &path, Some(&options)) {
            // libgit2 leaves behind what it created before the error.
            if is_new {
                let _ = fs::remove_dir_all(&path);
                let _ = fs::remove_dir_all(&registered);
                lock.clear_record();
            }
            return Err(error).during(ACTION);
        }
        Ok(Self {
            name,
            path,
            lock: Some(lock),
        })
    }

    pub fn open(&self) -> Result<Repository> {
        Repository::open(&self.path).during("Opening the worktree")
    }

    pub fn remove(&mut self, repo: &Repo, root: &Path) -> Result<()> {
        if let Some(lock) = &self.lock {
            remove(repo, root, &self.name, &self.path, Some(lock))?;
        }
        self.lock = None;
        Ok(())
    }
}

/// Released when dropped.
pub(crate) struct Lock(File);

impl Lock {
    /// Waits until the file at `path` is not locked any more.
    pub fn wait(path: &Path) -> std::io::Result<Self> {
        let file = File::create(path)?;
        file.lock()?;
        Ok(Self(file))
    }

    /// Reserves the user's own checkout of `repo`.
    pub fn checkout(repo: &Repo, root: &Path) -> Result<Self> {
        let folder = repo_dir(repo, root);
        fs::create_dir_all(&folder).map_err(io("Creating the folder", &folder))?;
        // Not a possible name for a worktree, which would end with a hash.
        let path = folder.join(format!("{:08x}.checkout", short_hash(repo.path())));
        lock(&path).map_err(|error| match error {
            Error::WorktreeInUse(_) => Error::WorktreeInUse(repo.path().to_owned()),
            error => error,
        })
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file is not enough: a process started at the same moment can
        // briefly hold a copy of it, which would keep the lock alive.
        let _ = self.0.unlock();
    }
}

impl Lock {
    /// Notes that Portside creates the worktree this lock belongs to.
    fn record(&self, registration: &Path) -> std::io::Result<()> {
        let mut file = &self.0;
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(registration.to_string_lossy().as_bytes())
    }

    /// Without it, nothing at this path counts as Portside's own.
    fn clear_record(&self) {
        // An outdated record does no harm: Git's registration has to match as well.
        let _ = self.0.set_len(0);
    }

    fn has_record(&self, registration: &Path) -> bool {
        let mut recorded = Vec::new();
        let mut file = &self.0;
        let read = file.rewind().and_then(|()| file.read_to_end(&mut recorded));
        read.is_ok() && recorded == registration.to_string_lossy().as_bytes()
    }
}

impl Repo {
    /// Worktrees below `root` that Portside created and no running backport uses.
    pub fn leftover_worktrees(&self, root: &Path) -> Result<Vec<Leftover>> {
        let names = self.git.worktrees().during("Reading the worktrees")?;
        Ok(names
            .iter()
            .flatten()
            .filter_map(|name| self.git.find_worktree(name).ok())
            .filter_map(|worktree| self.leftover(root, &worktree).ok())
            .map(|(leftover, _)| leftover)
            .collect())
    }

    /// Deletes a leftover worktree with everything in it. Its branch stays.
    /// Fails if it is not the way `leftover` describes it any more.
    pub fn remove_leftover(&self, root: &Path, leftover: &Leftover) -> Result<()> {
        let changed = || Error::WorktreeChanged(leftover.path.clone());
        let worktree = self.git.find_worktree(&leftover.name).map_err(|_| changed())?;
        // Held until it is gone, so that no other window uses it or takes it
        // for a leftover as well.
        let (current, lock) = self.leftover(root, &worktree)?;
        if current != *leftover {
            return Err(changed());
        }
        remove(self, root, &leftover.name, &leftover.path, lock.as_ref())
    }

    /// Describes `worktree`, provided it is a leftover. Without a lock file,
    /// that is only the case if its folder is gone as well.
    fn leftover(&self, root: &Path, worktree: &git2::Worktree) -> Result<(Leftover, Option<Lock>)> {
        let path = worktree.path();
        let not_ours = || Error::NotOurWorktree(path.to_owned());
        let name = worktree.name().ok().flatten().ok_or_else(not_ours)?;
        // Before the lock, as the file next to someone else's worktree is not ours to lock.
        if !is_in_place(root, name, path) {
            return Err(not_ours());
        }
        let lock = existing_lock(path)?;
        if !is_ours(self, root, worktree, path, lock.as_ref()) {
            return Err(not_ours());
        }
        // Works even if the folder is gone.
        let opened = Repository::open(registration(self, name)).ok();
        let leftover = Leftover {
            name: name.to_owned(),
            path: path.to_owned(),
            branch: opened.as_ref().and_then(|repo| {
                let head = repo.find_reference("HEAD").ok()?;
                let target = head.symbolic_target().ok()??;
                target.strip_prefix("refs/heads/").map(str::to_owned)
            }),
            contents: opened.as_ref().and_then(|repo| contents(repo, path)),
        };
        Ok((leftover, lock))
    }
}

/// Deletes the worktree `name` at `path`. Deleting is final, so everything that
/// says it is Portside's own is checked again. `lock` has to be held for that.
fn remove(repo: &Repo, root: &Path, name: &str, path: &Path, lock: Option<&Lock>) -> Result<()> {
    let Ok(worktree) = repo.git.find_worktree(name) else {
        return if is_gone(path) {
            Ok(())
        } else {
            Err(Error::NotOurWorktree(path.to_owned()))
        };
    };
    if !is_ours(repo, root, &worktree, path, lock) {
        return Err(Error::NotOurWorktree(path.to_owned()));
    }
    if !is_gone(path) {
        delete_folder(path).map_err(io("Removing the worktree", path))?;
    }
    let mut options = WorktreePruneOptions::new();
    options.valid(true).locked(true);
    worktree.prune(Some(&mut options)).during("Removing the worktree")?;
    if let Some(lock) = lock {
        lock.clear_record();
    }
    Ok(())
}

/// Whether `name` and `path` are ones that Portside uses.
fn is_in_place(root: &Path, name: &str, path: &Path) -> bool {
    let (path, root) = (canonical(path), canonical(root));
    name.starts_with(PREFIX) && path != root && path.starts_with(&root)
}

/// Whether Portside created `worktree`, and it is still what is at `path`.
/// If the folder is gone, no proof is needed: there are no files to lose, and the
/// record may have been deleted with it.
fn is_ours(repo: &Repo, root: &Path, worktree: &git2::Worktree, path: &Path, lock: Option<&Lock>) -> bool {
    let Ok(Some(name)) = worktree.name() else {
        return false;
    };
    let registration = registration(repo, name);
    let is_recorded = || lock.is_some_and(|lock| lock.has_record(&registration));
    // Something else can be there by now, such as a clone.
    let is_registered = || Repository::open(path).is_ok_and(|repo| canonical(repo.path()) == registration);
    is_in_place(root, name, path)
        && canonical(worktree.path()) == canonical(path)
        && (is_gone(path) || (is_recorded() && is_registered()))
}

/// Deletes `.git` last and puts it back if the folder cannot be deleted, such as
/// when a program just created a file in it. Otherwise, the removal could not be
/// repeated.
fn delete_folder(path: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            // Windows only deletes links to folders as folders.
            fs::remove_file(entry.path()).or_else(|error| fs::remove_dir(entry.path()).map_err(|_| error))?;
        }
    }
    let link = path.join(".git");
    let content = fs::read(&link)?;
    fs::remove_file(&link)?;
    fs::remove_dir(path).inspect_err(|_| {
        let _ = fs::write(&link, content);
    })
}

/// False if that cannot be found out.
fn is_gone(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

/// `repo` is the worktree at `path`.
fn contents(repo: &Repository, path: &Path) -> Option<Contents> {
    let head = repo.find_reference("HEAD").ok()?;
    let lost_commits = match head.target() {
        Some(commit) => unique_commits(repo, commit, head.name_bytes()).ok()?,
        // On a branch, which stays.
        None => 0,
    };
    if is_gone(path) {
        return Some(Contents {
            lost_commits,
            ..Contents::default()
        });
    }
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(true);
    let statuses = repo.statuses(Some(&mut options)).ok()?;
    let ignored = statuses
        .iter()
        .filter(|entry| entry.status() == Status::IGNORED)
        .count();
    Some(Contents {
        changed_files: statuses.len() - ignored,
        ignored_files: ignored > 0,
        lost_commits,
    })
}

/// Where Git keeps what it knows about the worktree `name`.
fn registration(repo: &Repo, name: &str) -> PathBuf {
    canonical(repo.git.commondir()).join("worktrees").join(name)
}

/// Unlike `canonicalize`, also works for a folder that is gone.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => canonical(parent).join(name),
            _ => path.to_owned(),
        })
}

/// Clones with the same folder name must not share worktrees.
fn repo_dir(repo: &Repo, root: &Path) -> PathBuf {
    let common = canonical(repo.git.commondir());
    root.join(format!("{}-{:08x}", repo.name(), short_hash(&common)))
}

fn short_hash(value: impl Hash) -> u32 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish() as u32
}

fn lock_path(worktree: &Path) -> PathBuf {
    let mut name = worktree.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

fn lock(worktree: &Path) -> Result<Lock> {
    // Not emptied, as it can hold the record of a leftover worktree.
    try_lock(worktree, File::options().create(true).truncate(false))
}

/// None if there is no lock file.
fn existing_lock(worktree: &Path) -> Result<Option<Lock>> {
    match try_lock(worktree, &mut File::options()) {
        Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(None),
        lock => lock.map(Some),
    }
}

fn try_lock(worktree: &Path, options: &mut OpenOptions) -> Result<Lock> {
    let path = lock_path(worktree);
    let file = options.read(true).write(true).open(&path);
    let file = file.map_err(io("Locking the worktree", &path))?;
    match file.try_lock() {
        Ok(()) => Ok(Lock(file)),
        Err(TryLockError::WouldBlock) => Err(Error::WorktreeInUse(worktree.to_owned())),
        Err(TryLockError::Error(source)) => Err(io("Locking the worktree", &path)(source)),
    }
}

fn io<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> Error + 'a {
    move |source| Error::Io {
        action,
        path: path.to_owned(),
        source,
    }
}
