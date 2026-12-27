//! Backports in the user's own checkout, checked with the `git` command line.

mod common;

use std::fs;

use common::*;
use portside_core::*;

fn plan(f: &Fixture) -> BackportPlan {
    BackportPlan {
        workspace: Workspace::Repository,
        ..f.plan()
    }
}

fn start(f: &Fixture) -> BackportSession {
    BackportSession::start(plan(f)).unwrap()
}

/// Everything a refused or undone backport must leave alone.
fn state(f: &Fixture) -> [String; 4] {
    [
        "for-each-ref",
        "status --porcelain --branch --ignored",
        "stash list",
        "worktree list",
    ]
    .map(|args| f.git(args))
}

fn head(f: &Fixture) -> String {
    f.git("rev-parse --abbrev-ref HEAD")
}

fn read(f: &Fixture, name: &str) -> String {
    fs::read_to_string(f.repo().join(name)).unwrap()
}

fn switched_back(report: &Report) -> &str {
    match &report.checkout {
        CheckoutFate::SwitchedBack(to) => to,
        other => panic!("{other:?}"),
    }
}

fn refusal(f: &Fixture) -> Error {
    let before = state(f);
    let error = f.open().check_checkout(&local("release")).unwrap_err();
    let started = BackportSession::start(plan(f)).err().unwrap();
    assert_eq!(error.to_string(), started.to_string());
    assert!(error.hint().is_some());
    assert_eq!(state(f), before);
    error
}

#[test]
fn a_completed_backport_stays_on_its_branch() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.write("a.txt", &lines(&[(2, "two")]));
    f.commit("Change two");
    let release = f.git("rev-parse release");

    let report = finish(&mut start(&f));

    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!(report.checkout, CheckoutFate::OnBackportBranch);
    assert_eq!(head(&f), BACKPORT);
    assert_eq!(f.git("status --porcelain"), "");
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Add b", "Change two"]);
    assert_eq!(f.git("rev-parse release"), release);
    assert_eq!(read(&f, "a.txt"), lines(&[(2, "two")]));
    assert_eq!(f.git("worktree list").lines().count(), 1);
    f.git("switch -q -");
    assert_eq!(head(&f), "feature");
}

#[test]
fn a_backport_without_any_change_switches_back() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q release");
    f.write("b.txt", "b\n");
    f.commit("Same b");
    f.git("switch -q feature");
    let before = state(&f);

    let report = finish(&mut start(&f));

    assert_eq!(report.applied(), 0);
    assert_eq!(report.branch_fate, BranchFate::Removed);
    assert_eq!(switched_back(&report), "feature");
    assert_eq!(state(&f), before);
}

#[test]
fn aborting_returns_to_the_branch_or_commit_from_before() {
    for detached in [false, true] {
        let f = Fixture::with_conflict();
        if detached {
            f.git("switch -q --detach feature");
        }
        let commit = f.git("rev-parse HEAD");
        let before = state(&f);
        let mut session = start(&f);
        conflict(&mut session);
        assert_eq!(head(&f), BACKPORT);
        f.write("a.txt", "half done\n");

        let report = session.abort();

        let expected = if detached { &commit[..7] } else { "feature" };
        assert_eq!(switched_back(&report), expected);
        assert_eq!(report.branch_fate, BranchFate::Removed);
        assert_eq!(f.git("rev-parse HEAD"), commit);
        assert_eq!(state(&f), before);
    }
}

#[test]
fn aborting_keeps_applied_commits_until_the_branch_is_discarded() {
    let f = Fixture::with_conflict();
    let mut list = f.commits().commits;
    list.reverse();
    let mut session = BackportSession::start(BackportPlan {
        commits: list,
        ..plan(&f)
    })
    .unwrap();
    conflict(&mut session);
    let report = session.abort();
    assert_eq!(report.applied(), 1);
    assert_eq!(report.branch_fate, BranchFate::Kept);
    assert_eq!(head(&f), "feature");
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Add b"]);
    assert_eq!(report.discard_branch(&f.open()).unwrap(), BranchFate::Removed);
}

#[test]
fn uncommitted_files_prevent_a_backport() {
    let changes: [fn(&Fixture); 4] = [
        |f| f.write("a.txt", "modified\n"),
        |f| {
            f.write("a.txt", "staged\n");
            f.git("add a.txt");
        },
        |f| f.write("new.txt", "untracked\n"),
        |f| fs::remove_file(f.repo().join("gone.txt")).unwrap(),
    ];
    for change in changes {
        let f = Fixture::with_conflict();
        change(&f);
        assert!(matches!(refusal(&f), Error::UncommittedChanges(files) if files.len() == 1));
    }

    let f = Fixture::with_conflict();
    for n in 0..5 {
        f.write(&format!("new{n}"), "");
    }
    let message = refusal(&f).to_string();
    assert!(message.ends_with("new0, new1, new2 and 2 more"), "{message}");
    f.git("stash -q -u");
    assert!(f.open().check_checkout(&local("release")).is_ok());
}

#[test]
fn operations_filters_and_sparse_checkouts_prevent_a_backport() {
    let f = Fixture::with_conflict();
    let release = f.git("rev-parse release");
    f.write(".git/MERGE_HEAD", &format!("{release}\n"));
    assert!(matches!(refusal(&f), Error::OperationInProgress("merge")));

    // On either branch, but only if the filter is set up.
    for branch in ["feature", "release"] {
        let f = Fixture::with_conflict();
        f.git(&format!("switch -q {branch}"));
        fs::create_dir(f.repo().join("sub")).unwrap();
        f.write("sub/.gitattributes", "# x\n*.bin filter=lfs -text\n");
        f.commit("Attributes");
        f.git("switch -q feature");
        assert!(f.open().check_checkout(&local("release")).is_ok());
        f.git("config filter.lfs.clean cat");
        let error = refusal(&f);
        assert!(error.to_string().contains("Git LFS"), "{error}");
    }

    let f = Fixture::with_conflict();
    f.git("sparse-checkout set sub");
    assert!(matches!(refusal(&f), Error::NeedsWorktree(_)));
}

#[test]
fn a_second_backport_in_the_same_checkout_is_refused() {
    let f = Fixture::with_conflict();
    let session = start(&f);
    let second = BackportPlan {
        branch: "other".into(),
        ..plan(&f)
    };
    let error = BackportSession::start(second.clone()).err().unwrap();
    assert!(matches!(error, Error::WorktreeInUse(path) if path == f.open().path()));
    drop(session);
    assert!(BackportSession::start(second).is_ok());
}

/// `.env` and `out/` are ignored on `feature` only, and `a.txt` conflicts.
fn with_ignored_files() -> Fixture {
    let f = Fixture::new();
    f.write(".gitignore", ".env\nout/\n");
    f.commit("Ignore");
    f.git("branch -f main feature");
    f.write("a.txt", &lines(&[(5, "feature")]));
    f.commit("Change five");
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q release");
    f.write("a.txt", &lines(&[(5, "release")]));
    f.commit("Release five");
    f.git("switch -q feature");
    f.write(".env", "secret\n");
    fs::create_dir_all(f.repo().join("out/deep")).unwrap();
    f.write("out/deep/file", "built\n");
    f
}

fn assert_ignored_files_are_untouched(f: &Fixture) {
    assert_eq!(read(f, ".env"), "secret\n");
    assert_eq!(read(f, "out/deep/file"), "built\n");
    let files = f.git(&format!("log --name-only --format= release..{BACKPORT}"));
    assert!(!files.contains(".env") && !files.contains("out/"), "{files}");
}

#[test]
fn ignored_files_survive_and_are_never_committed() {
    // Continuing
    let f = with_ignored_files();
    let mut session = start(&f);
    conflict(&mut session);
    assert!(session.resolution_status().unwrap().other_changes.is_empty());
    f.write("a.txt", "both\n");
    f.write("new.txt", "mine\n");
    assert_eq!(session.resolution_status().unwrap().other_changes, ["new.txt"]);
    session.continue_after_resolve(false).unwrap();
    let report = finish(&mut session);
    assert_eq!(report.applied(), 2);
    assert_ignored_files_are_untouched(&f);
    assert_eq!(f.git(&format!("show {BACKPORT}~1:new.txt")), "mine");

    // Skipping
    let f = with_ignored_files();
    let mut session = start(&f);
    conflict(&mut session);
    session.skip().unwrap();
    finish(&mut session);
    assert_ignored_files_are_untouched(&f);

    // Aborting, even if everything was staged
    let f = with_ignored_files();
    let before = state(&f);
    let mut session = start(&f);
    conflict(&mut session);
    f.git("add -A");
    assert_eq!(switched_back(&session.abort()), "feature");
    assert_eq!(state(&f), before);
    assert_eq!(read(&f, ".env"), "secret\n");
    assert_eq!(read(&f, "out/deep/file"), "built\n");
}

#[test]
fn an_ignored_file_is_not_replaced_by_a_tracked_one() {
    // By the target branch
    let f = with_ignored_files();
    f.git("switch -q release");
    fs::remove_file(f.repo().join(".env")).unwrap();
    f.write(".env", "from release\n");
    f.commit("Track .env");
    f.git("switch -q feature");
    f.write(".env", "secret\n");
    let before = state(&f);
    let error = BackportSession::start(plan(&f)).err().unwrap();
    assert!(matches!(error, Error::WouldOverwrite(path) if path == *".env"));
    assert_eq!(state(&f), before);
    assert_eq!(read(&f, ".env"), "secret\n");

    // By a commit
    let f = with_ignored_files();
    f.write("forced.log", "from the commit\n");
    f.commit("Add log");
    f.write(".gitignore", "*.log\n.env\nout/\n");
    f.git("rm -q --cached forced.log");
    f.commit("Untrack log");
    f.write("forced.log", "mine\n");
    let mut session = start(&f);
    conflict(&mut session);
    session.skip().unwrap();
    session.next().unwrap();
    let error = session.next().unwrap_err();
    assert!(matches!(&error, Error::WouldOverwrite(path) if *path == *"forced.log"));
    let report = session.fail(&error);
    assert_eq!(switched_back(&report), "feature");
    assert_eq!(read(&f, "forced.log"), "mine\n");
    assert_eq!(f.git("status --porcelain"), "");
}

#[test]
fn new_files_stay_after_skipping_but_are_not_committed_later() {
    let f = Fixture::with_conflict();
    f.write("a.txt", &lines(&[(5, "again")]));
    f.commit("Change five again");
    let mut session = start(&f);
    conflict(&mut session);
    f.write("notes.txt", "mine\n");
    f.write("staged.txt", "mine\n");
    f.git("add staged.txt");
    session.skip().unwrap();
    assert_eq!(read(&f, "notes.txt"), "mine\n");
    assert_eq!(read(&f, "staged.txt"), "mine\n");
    assert_eq!(read(&f, "a.txt"), lines(&[(5, "release")]));

    conflict(&mut session);
    assert!(session.resolution_status().unwrap().other_changes.is_empty());
    f.write("a.txt", "both\n");
    session.continue_after_resolve(false).unwrap();
    let report = finish(&mut session);
    assert_eq!(report.checkout, CheckoutFate::OnBackportBranch);
    assert_eq!(f.git("status --porcelain"), "?? notes.txt\n?? staged.txt");
}

#[test]
fn skipping_removes_files_the_commit_brought() {
    let f = Fixture::new();
    fs::create_dir(f.repo().join("dir")).unwrap();
    f.write("dir/gone.txt", "not on release\n");
    f.commit("Prepare");
    f.git("branch -f main feature");
    f.write("dir/gone.txt", "two\n");
    f.write("dir/added.txt", "x\n");
    f.commit("Change and add");
    let before = state(&f);
    let mut session = start(&f);
    // `dir/gone.txt` does not exist on the target.
    let conflict = conflict(&mut session);
    assert_eq!(conflict.files[0].path, "dir/gone.txt");
    assert!(f.repo().join("dir/added.txt").exists());
    session.skip().unwrap();
    assert_eq!(f.git("status --porcelain"), "");
    assert!(!f.repo().join("dir").exists());
    finish(&mut session);
    assert_eq!(state(&f), before);
}

#[test]
fn a_resolution_committed_in_a_terminal_is_accepted() {
    let f = with_ignored_files();
    let mut session = start(&f);
    conflict(&mut session);
    f.write("a.txt", "both\n");
    f.git("add a.txt");
    f.git("cherry-pick --continue");
    session.continue_after_resolve(false).unwrap();
    assert_eq!(finish(&mut session).applied(), 2);
    assert_ignored_files_are_untouched(&f);
}

#[test]
fn a_checkout_the_user_switched_away_is_left_alone() {
    // To another branch
    let f = Fixture::with_conflict();
    let mut session = start(&f);
    conflict(&mut session);
    f.git("cherry-pick --abort");
    f.git("switch -q main");
    assert!(matches!(
        session.continue_after_resolve(false),
        Err(Error::UnexpectedHead(_))
    ));
    f.write("a.txt", "new work\n");
    let report = session.abort();
    assert!(matches!(
        &report.checkout,
        CheckoutFate::NotSwitchedBack { previous, .. } if previous == "feature"
    ));
    assert_eq!(head(&f), "main");
    assert_eq!(read(&f, "a.txt"), "new work\n");

    // Back to the previous one
    let f = Fixture::with_conflict();
    let mut session = start(&f);
    conflict(&mut session);
    f.git("cherry-pick --abort");
    f.git("switch -q feature");
    f.write("a.txt", "new work\n");
    assert_eq!(switched_back(&session.abort()), "feature");
    assert_eq!(read(&f, "a.txt"), "new work\n");
}

#[test]
fn after_a_crash_git_leads_back() {
    let f = Fixture::with_conflict();
    let mut session = start(&f);
    conflict(&mut session);
    drop(session);
    assert!(matches!(refusal(&f), Error::OperationInProgress("cherry-pick")));
    f.git("cherry-pick --abort");
    f.git("switch -q -");
    assert_eq!(head(&f), "feature");
    assert_eq!(f.git("status --porcelain"), "");
}

#[test]
fn a_git_error_switches_back() {
    let f = Fixture::with_conflict();
    let before = f.git("rev-parse feature");
    let mut plan = plan(&f);
    let missing = "1".repeat(40);
    plan.commits[0].id = Oid::from_str(&missing).unwrap();
    let mut session = BackportSession::start(plan).unwrap();
    let error = session.next().unwrap_err();
    let report = session.fail(&error);
    assert_eq!(switched_back(&report), "feature");
    assert_eq!(report.branch_fate, BranchFate::Removed);
    assert_eq!(f.git("rev-parse HEAD"), before);
}

#[test]
fn an_error_while_committing_leaves_nothing_behind() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    let mut session = start(&f);
    f.git("config --unset user.name");
    f.git("config --unset user.email");
    let error = session.next().unwrap_err();
    let report = session.fail(&error);
    assert_eq!(switched_back(&report), "feature");
    assert_eq!(f.git("status --porcelain"), "");
}

#[test]
fn submodules_do_not_get_in_the_way() {
    for workspace in [Workspace::Repository, Workspace::Worktree] {
        let f = Fixture::with_conflict();
        let other = Fixture::new();
        let url = other.repo().display().to_string();
        f.git(&format!("-c protocol.file.allow=always submodule add -q {url} sub"));
        f.commit("Add submodule");
        // `release` has an older commit of the submodule than `main` and `feature`.
        f.git("switch -q release");
        fs::write(
            f.repo().join(".gitmodules"),
            format!("[submodule \"sub\"]\n\tpath = sub\n\turl = {url}\n"),
        )
        .unwrap();
        let main = other.git("rev-parse main");
        f.git("add .gitmodules");
        f.git(&format!("update-index --add --cacheinfo 160000,{main},sub"));
        git_in(&f.repo(), &["commit", "-q", "-m", "Old submodule"]);
        f.git("switch -q feature");
        other.commit("Newer");
        git_in(&f.repo().join("sub"), &["fetch", "-q", "origin", "feature"]);
        git_in(&f.repo().join("sub"), &["checkout", "-q", "FETCH_HEAD"]);
        f.commit("Update submodule");
        let mut plan = BackportPlan { workspace, ..f.plan() };
        plan.commits.retain(|commit| commit.subject != "Add submodule");
        plan.commits.retain(|commit| commit.subject != "Update submodule");

        // Aborted
        let before = state(&f);
        let mut session = BackportSession::start(plan.clone()).unwrap();
        conflict(&mut session);
        let status = session.resolution_status().unwrap();
        assert!(status.other_changes.is_empty(), "{status:?}");
        let report = session.abort();
        drop(session);
        assert_eq!(state(&f), before, "{report:?}");

        // Completed
        let mut session = BackportSession::start(plan).unwrap();
        let folder = conflict(&mut session).folder;
        fs::write(folder.join("a.txt"), "both\n").unwrap();
        session.continue_after_resolve(false).unwrap();
        assert_eq!(finish(&mut session).applied(), 2);
        let changed = f.git(&format!("diff --name-only release {BACKPORT}"));
        assert_eq!(changed, "a.txt\nb.txt");
    }
}

#[test]
fn a_submodule_missing_on_the_target_stays_in_place() {
    let f = Fixture::new();
    let other = Fixture::new();
    let url = other.repo().display().to_string();
    f.git(&format!("-c protocol.file.allow=always submodule add -q {url} sub"));
    f.commit("Add submodule");
    f.git("branch -f main feature");
    f.write("a.txt", &lines(&[(5, "feature")]));
    f.commit("Change five");
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q release");
    f.write("a.txt", &lines(&[(5, "release")]));
    f.commit("Release five");
    f.git("-c advice.detachedHead=false switch -q feature");
    let before = state(&f);

    let mut session = start(&f);
    conflict(&mut session);
    assert_eq!(switched_back(&session.abort()), "feature");
    assert_eq!(state(&f), before);
    drop(session);

    let mut session = start(&f);
    conflict(&mut session);
    f.write("a.txt", "both\n");
    session.continue_after_resolve(false).unwrap();
    finish(&mut session);
    let changed = f.git(&format!("diff --name-only release {BACKPORT}"));
    assert_eq!(changed, "a.txt\nb.txt");
    assert!(f.repo().join("sub/a.txt").exists());
}

#[test]
fn files_git_does_not_look_at_prevent_a_backport() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let f = Fixture::with_conflict();
        f.git(&format!("update-index {flag} gone.txt"));
        f.write("gone.txt", "private\n");
        assert_eq!(f.git("status --porcelain"), "");
        let error = refusal(&f);
        assert!(matches!(error, Error::NeedsWorktree(_)), "{error}");
        assert!(error.to_string().contains("gone.txt"), "{error}");
        assert_eq!(read(&f, "gone.txt"), "private\n");
        // In a worktree, they are not at risk.
        conflict(&mut f.start());
        assert_eq!(read(&f, "gone.txt"), "private\n");
    }
}

#[test]
fn encodings_and_global_filters_prevent_a_backport() {
    let f = Fixture::with_conflict();
    f.write(".gitattributes", "*.rc text working-tree-encoding=UTF-8\n");
    f.commit("Harmless attribute");
    assert!(f.open().check_checkout(&local("release")).is_ok());
    f.write(".gitattributes", "*.rc text working-tree-encoding=UTF-16LE\n");
    f.commit("Attribute");
    let error = refusal(&f);
    assert!(error.to_string().contains("UTF-16LE"), "{error}");

    let f = Fixture::with_conflict();
    let attributes = f.dir.path().join("attributes");
    fs::write(&attributes, "*.bin filter=lfs\n").unwrap();
    f.git("config filter.lfs.clean cat");
    assert!(f.open().check_checkout(&local("release")).is_ok());
    f.git(&format!("config core.attributesFile {}", attributes.display()));
    let error = refusal(&f);
    assert!(error.to_string().contains("Git LFS"), "{error}");
}

#[test]
fn a_staged_file_the_target_deleted_does_not_stay_behind() {
    for skip in [false, true] {
        let f = Fixture::new();
        f.write("gone.txt", "two\n");
        f.commit("Change gone");
        f.git("switch -q release");
        f.git("rm -q gone.txt");
        f.commit("Delete gone");
        f.git("switch -q feature");
        let before = state(&f);

        let mut session = start(&f);
        conflict(&mut session);
        f.write("gone.txt", "both\n");
        f.git("add gone.txt");
        let report = if skip {
            session.skip().unwrap();
            assert_eq!(f.git("status --porcelain"), "");
            finish(&mut session)
        } else {
            session.abort()
        };
        assert_eq!(switched_back(&report), "feature");
        assert_eq!(state(&f), before);
        assert_eq!(read(&f, "gone.txt"), "two\n");
    }
}

#[test]
fn a_submodule_conflict_is_decided_by_choosing_a_version() {
    for workspace in [Workspace::Repository, Workspace::Worktree] {
        let f = Fixture::new();
        let other = Fixture::new();
        let url = other.repo().display().to_string();
        let versions = ["main", "release", "feature"].map(|branch| {
            other.git(&format!("switch -q {branch}"));
            other.commit(branch)
        });
        f.git(&format!("-c protocol.file.allow=always submodule add -q {url} sub"));
        let set = |version: &str, message: &str| {
            git_in(&f.repo().join("sub"), &["checkout", "-q", version]);
            f.commit(message);
        };
        set(&versions[0], "Add submodule");
        f.git("branch -f main feature");
        f.git("branch -f release feature");
        f.write("b.txt", "b\n");
        set(&versions[2], "Update submodule and add b");
        f.git("switch -q release");
        set(&versions[1], "Other version");
        f.git("switch -q feature");
        f.git("submodule -q update");
        let before = state(&f);
        let plan = BackportPlan { workspace, ..f.plan() };

        for (side, version) in [(Side::Target, 1), (Side::Commit, 2)] {
            let mut session = BackportSession::start(plan.clone()).unwrap();
            let conflict = conflict(&mut session);
            let files: Vec<_> = conflict.files.iter().map(|f| (&*f.path, f.kind)).collect();
            assert_eq!(files, [("sub", ConflictKind::Submodule)]);
            for accept_markers in [false, true] {
                let error = session.continue_after_resolve(accept_markers).unwrap_err();
                assert!(matches!(error, Error::UndecidedSubmodule(_)), "{error}");
            }
            assert!(session.choose_submodule("b.txt", side).is_err());

            // Can be changed until the end.
            for side in [Side::Target, Side::Commit, side] {
                session.choose_submodule("sub", side).unwrap();
                let status = session.resolution_status().unwrap();
                let expected = match side {
                    Side::Target => FileState::TargetVersion,
                    Side::Commit => FileState::CommitVersion,
                };
                assert_eq!(status.files, [expected]);
                assert!(status.other_changes.is_empty(), "{status:?}");
            }
            session.continue_after_resolve(false).unwrap();
            let report = finish(&mut session);
            assert_eq!(report.applied(), 1);
            let committed = f.git(&format!("rev-parse {BACKPORT}:sub"));
            assert_eq!(committed, versions[version]);
            assert_eq!(f.git(&format!("show {BACKPORT}:b.txt")), "b");
            f.git("switch -q feature");
            f.git("submodule -q update");
            f.git(&format!("branch -D {BACKPORT}"));
        }

        // Aborting after a choice
        let mut session = BackportSession::start(plan.clone()).unwrap();
        conflict(&mut session);
        session.choose_submodule("sub", Side::Commit).unwrap();
        session.abort();
        drop(session);
        f.git("submodule -q update");
        assert_eq!(state(&f), before);

        // Too late after a commit in a terminal
        let mut session = BackportSession::start(plan).unwrap();
        let folder = conflict(&mut session).folder;
        session.choose_submodule("sub", Side::Commit).unwrap();
        git_in(&folder, &["commit", "-q", "-m", "Mine"]);
        let error = session.choose_submodule("sub", Side::Target).unwrap_err();
        assert!(matches!(error, Error::AlreadyCommitted), "{error}");
    }
}

#[test]
fn a_protected_file_that_was_staged_is_not_committed() {
    let f = with_ignored_files();
    let mut session = start(&f);
    conflict(&mut session);
    f.write("a.txt", "both\n");
    f.write("new.txt", "mine\n");
    // `release` does not ignore them.
    f.git("add .env out");
    let staged = || ["status --porcelain", "ls-files -s"].map(|args| f.git(args));
    let before = staged();
    for _ in 0..2 {
        let error = session.continue_after_resolve(false).unwrap_err();
        assert!(
            matches!(&error, Error::ProtectedFiles(files) if *files == [".env", "out/deep/file"]),
            "{error}"
        );
        assert!(error.hint().is_some());
        assert_eq!(staged(), before);
        assert_eq!(session.resolution_status().unwrap().other_changes, ["new.txt"]);
    }

    f.git("restore --staged .env out");
    session.continue_after_resolve(false).unwrap();
    assert_eq!(finish(&mut session).applied(), 2);
    assert_ignored_files_are_untouched(&f);
}

#[test]
fn a_file_kept_after_skipping_is_not_committed_when_staged() {
    let f = Fixture::with_conflict();
    f.write("a.txt", &lines(&[(5, "again")]));
    f.commit("Change five again");
    let mut session = start(&f);
    conflict(&mut session);
    f.write("notes.txt", "mine\n");
    session.skip().unwrap();
    conflict(&mut session);
    f.write("a.txt", "both\n");
    f.git("add notes.txt");
    assert!(matches!(
        session.continue_after_resolve(false),
        Err(Error::ProtectedFiles(files)) if files == ["notes.txt"]
    ));
    assert_eq!(read(&f, "notes.txt"), "mine\n");
}

#[test]
fn a_commit_can_add_files_to_an_ignored_folder() {
    let f = with_ignored_files();
    f.write("a.txt", &lines(&[(5, "again")]));
    f.write("out/new.txt", "from the commit\n");
    f.git("add -f out/new.txt");
    f.commit("Force");
    let mut plan = plan(&f);
    plan.commits.retain(|commit| commit.subject == "Force");
    // Without the commit, the whole folder is ignored.
    f.git("switch -q main");
    let mut session = BackportSession::start(plan).unwrap();
    conflict(&mut session);
    f.write("a.txt", "both\n");
    session.continue_after_resolve(false).unwrap();
    assert_eq!(finish(&mut session).applied(), 1);
    assert_eq!(f.git(&format!("show {BACKPORT}:out/new.txt")), "from the commit");
    assert_eq!(read(&f, "out/deep/file"), "built\n");
}
