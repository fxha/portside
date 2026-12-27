//! Backports on real repositories, checked with the `git` command line.

mod common;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use common::*;
use portside_core::*;

#[test]
fn a_clean_backport_leaves_the_checkout_and_target_alone() {
    let f = Fixture::new();
    f.write("a.txt", &lines(&[(2, "two")]));
    let first = f.commit("Change two");
    f.write("b.txt", "b\n");
    f.commit("Add b");
    let release = f.git("rev-parse release");
    f.write("a.txt", "uncommitted work\n");
    f.write("untracked.txt", "mine\n");
    let status = f.git("status --porcelain --branch");

    let report = finish(&mut f.start());

    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!((report.applied(), report.skipped()), (2, 0));
    assert_eq!(report.branch_fate, BranchFate::Kept);
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Change two", "Add b"]);
    assert_eq!(
        f.git(&format!("show {BACKPORT}:a.txt")),
        lines(&[(2, "two")]).trim_end()
    );
    assert_eq!(
        f.git(&format!("log -1 --format=%an,%cn {BACKPORT}")),
        "Ann Author,Committer"
    );
    assert_eq!(
        f.git(&format!("log -1 --format=%ad {BACKPORT}~1")),
        f.git(&format!("log -1 --format=%ad {first}"))
    );

    assert_eq!(f.git("rev-parse release"), release);
    assert_eq!(f.git("status --porcelain --branch"), status);
    assert_eq!(
        fs::read_to_string(f.repo().join("a.txt")).unwrap(),
        "uncommitted work\n"
    );
    assert_eq!(f.git("worktree list --porcelain").matches("worktree ").count(), 1);
    f.git("fsck --strict");
}

#[test]
fn the_origin_note_matches_git_cherry_pick_x() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b\n\nWhy.\n\nReviewed-by: R <r@example.com>");
    let mut session = BackportSession::start(BackportPlan {
        note_origin: true,
        ..f.plan()
    })
    .unwrap();
    finish(&mut session);

    f.git("switch -q -c by-git release");
    f.git("cherry-pick -x feature");
    assert_eq!(
        f.git(&format!("log -1 --format=%B {BACKPORT}")),
        f.git("log -1 --format=%B by-git")
    );
}

#[test]
fn merge_commits_and_commits_on_the_reference_are_left_out() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q main");
    f.write("c.txt", "c\n");
    f.commit("On main");
    f.git("switch -q feature");
    f.git("merge -q --no-edit main");
    f.write("d.txt", "d\n");
    f.commit("Add d");

    let list = f.commits();
    let subjects: Vec<_> = list.commits.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["Add b", "Add d"]);
    assert_eq!(list.merge_commits, 1);
    assert_eq!(finish(&mut f.start()).applied(), 2);
}

#[test]
fn an_empty_list_says_why() {
    let f = Fixture::new();
    let reason = |source: &str, reference: &str| {
        f.open()
            .commits_to_backport(&local(source), &local(reference), &local("release"))
            .unwrap()
            .empty_reason(&local(source), &local(reference))
    };
    assert_eq!(reason("feature", "main"), Some(EmptyReason::AlreadyMerged));
    assert_eq!(reason("feature", "feature"), Some(EmptyReason::SameBranch));
    f.write("b.txt", "b\n");
    f.commit("Add b");
    assert_eq!(reason("feature", "main"), None);
}

#[test]
fn changes_already_on_the_target_are_marked_and_skipped() {
    let f = Fixture::new();
    f.write("a.txt", &lines(&[(6, "six")]));
    f.commit("Change six");
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q release");
    // Shifts the lines, so the patch is the same but its position is not.
    f.write("a.txt", &format!("zero\n{}", lines(&[])));
    f.commit("Release only");
    f.git("cherry-pick feature~1");
    f.git("switch -q feature");

    let marks: Vec<_> = f.commits().commits.iter().map(|c| c.on_target).collect();
    assert_eq!(marks, [true, false]);
    let report = finish(&mut f.start());
    assert_eq!(report.items[0].status, CommitStatus::SkippedEmpty);
    assert_eq!((report.applied(), report.skipped()), (1, 1));
}

#[test]
fn a_backport_without_any_change_leaves_no_branch() {
    let f = Fixture::new();
    f.commit("Empty");
    let report = finish(&mut f.start());
    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!(report.branch_fate, BranchFate::Removed);
    assert_eq!(f.git("branch --list backport/*"), "");
}

#[test]
fn only_selected_commits_are_applied() {
    let f = Fixture::new();
    for name in ["b", "c", "d"] {
        f.write(name, name);
        f.commit(name);
    }
    let mut plan = f.plan();
    plan.commits.remove(1);
    finish(&mut BackportSession::start(plan).unwrap());
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["b", "d"]);

    let empty = BackportPlan {
        commits: vec![],
        ..f.plan()
    };
    assert!(matches!(BackportSession::start(empty), Err(Error::NothingSelected)));
}

#[test]
fn a_root_commit_can_be_backported() {
    let f = Fixture::new();
    f.git("switch -q --orphan feature-root");
    f.write("root.txt", "root\n");
    f.commit("Root");
    let commits = f
        .open()
        .commits_to_backport(&local("feature-root"), &local("main"), &local("release"))
        .unwrap()
        .commits;
    let plan = BackportPlan { commits, ..f.plan() };
    let report = finish(&mut BackportSession::start(plan).unwrap());
    assert_eq!(report.applied(), 1);
    assert_eq!(f.git(&format!("show {BACKPORT}:root.txt")), "root");
    assert_eq!(f.git(&format!("show {BACKPORT}:gone.txt")), "one");
}

#[test]
fn a_conflict_is_resolved_by_hand() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let conflict = conflict(&mut session);
    assert_eq!(conflict.index, 0);
    assert_eq!(conflict.files.len(), 1);
    assert_eq!(conflict.files[0].path, "a.txt");
    assert_eq!(conflict.files[0].kind, ConflictKind::BothModified);

    let file = conflict.folder.join("a.txt");
    let content = fs::read_to_string(&file).unwrap();
    assert!(content.contains("<<<<<<< release\nrelease\n=======\nfeature\n>>>>>>> "));

    // Continuing without resolving is refused and changes nothing.
    assert_eq!(session.resolution_status().unwrap().files, [FileState::HasMarkers]);
    assert!(matches!(
        session.continue_after_resolve(false),
        Err(Error::UnresolvedMarkers(files)) if files == ["a.txt"]
    ));
    assert!(matches!(session.next(), Err(Error::WrongState(_))));

    fs::write(&file, lines(&[(5, "release")])).unwrap();
    assert_eq!(session.resolution_status().unwrap().files, [FileState::TargetVersion]);
    fs::write(&file, lines(&[(5, "feature")])).unwrap();
    assert_eq!(session.resolution_status().unwrap().files, [FileState::CommitVersion]);
    fs::write(&file, lines(&[(5, "both")])).unwrap();
    fs::write(conflict.folder.join("a.txt.orig"), "backup").unwrap();
    let status = session.resolution_status().unwrap();
    assert_eq!(status.files, [FileState::Edited]);
    assert_eq!(status.other_changes, ["a.txt.orig"]);

    assert_eq!(session.continue_after_resolve(false).unwrap(), Step::Advanced(0));
    let report = finish(&mut session);
    assert!(matches!(
        report.items[0].status,
        CommitStatus::Applied { resolved: true, .. }
    ));
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Change five", "Add b"]);
    assert_eq!(
        f.git(&format!("show {BACKPORT}:a.txt")),
        lines(&[(5, "both")]).trim_end()
    );
    // Everything in the worktree is part of the resolution, as announced.
    assert_eq!(f.git(&format!("show {BACKPORT}~1:a.txt.orig")), "backup");
    f.git("fsck --strict");
}

#[test]
fn markers_can_be_accepted_and_an_unchanged_result_is_skipped() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    conflict(&mut session);
    session.continue_after_resolve(true).unwrap();
    assert_eq!(finish(&mut session).applied(), 2);
    assert!(f.git(&format!("show {BACKPORT}:a.txt")).contains("<<<<<<<"));

    f.git(&format!("branch -D {BACKPORT}"));
    let mut session = f.start();
    let conflict = conflict(&mut session);
    fs::write(conflict.folder.join("a.txt"), lines(&[(5, "release")])).unwrap();
    session.continue_after_resolve(false).unwrap();
    let report = finish(&mut session);
    assert_eq!(report.items[0].status, CommitStatus::SkippedEmpty);
}

#[test]
fn a_file_deleted_on_the_target_can_be_kept_or_deleted() {
    for keep in [true, false] {
        let f = Fixture::new();
        f.write("gone.txt", "two\n");
        f.write("b.txt", "b\n");
        f.commit("Change gone");
        f.git("switch -q release");
        f.git("rm -q gone.txt");
        f.commit("Delete gone");
        f.git("switch -q feature");

        let mut session = f.start();
        let conflict = conflict(&mut session);
        assert_eq!(conflict.files[0].kind, ConflictKind::DeletedOnTarget);
        let file = conflict.folder.join("gone.txt");
        if keep {
            fs::write(&file, "two\n").unwrap();
        } else {
            let _ = fs::remove_file(&file);
            assert_eq!(session.resolution_status().unwrap().files, [FileState::Deleted]);
        }
        session.continue_after_resolve(false).unwrap();
        assert_eq!(finish(&mut session).applied(), 1);
        let files = f.git(&format!("ls-tree --name-only {BACKPORT}"));
        assert_eq!(files.contains("gone.txt"), keep);
        assert!(files.contains("b.txt"));
    }
}

#[test]
fn a_file_deleted_by_the_commit_and_binary_files_conflict_too() {
    let f = Fixture::new();
    f.git("rm -q gone.txt");
    f.write("image.bin", "\0feature");
    f.commit("Delete gone, add image");
    f.git("switch -q release");
    f.write("gone.txt", "changed\n");
    f.write("image.bin", "\0release");
    f.commit("Change gone, add image");
    f.git("switch -q feature");

    let mut session = f.start();
    let conflict = conflict(&mut session);
    let kinds: Vec<_> = conflict.files.iter().map(|c| (c.path.as_str(), c.kind)).collect();
    assert!(kinds.contains(&("gone.txt", ConflictKind::DeletedInCommit)));
    assert!(kinds.contains(&("image.bin", ConflictKind::BothAdded)));
    fs::remove_file(conflict.folder.join("gone.txt")).unwrap();
    fs::write(conflict.folder.join("image.bin"), "\0feature").unwrap();
    session.continue_after_resolve(false).unwrap();
    finish(&mut session);
    let files = f.git(&format!("ls-tree --name-only {BACKPORT}"));
    assert_eq!(files, "a.txt\nimage.bin");
}

#[test]
fn skipping_discards_everything_the_commit_left_behind() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let conflict = conflict(&mut session);
    fs::write(conflict.folder.join("notes.txt"), "scratch").unwrap();
    assert_eq!(session.skip().unwrap(), Step::Advanced(0));
    let report = finish(&mut session);
    assert_eq!(report.items[0].status, CommitStatus::SkippedByUser);
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Add b"]);
    assert_eq!(f.git(&format!("diff --name-only release {BACKPORT}")), "b.txt");
}

#[test]
fn a_resolution_committed_in_a_terminal_is_accepted() {
    for command in [&["commit", "-q", "--no-edit"][..], &["cherry-pick", "--continue"]] {
        let f = Fixture::with_conflict();
        let mut session = f.start();
        let conflict = conflict(&mut session);
        fs::write(conflict.folder.join("a.txt"), lines(&[(5, "both")])).unwrap();
        git_in(&conflict.folder, &["add", "a.txt"]);
        git_in(&conflict.folder, command);

        fs::write(conflict.folder.join("more.txt"), "more").unwrap();
        assert!(matches!(
            session.continue_after_resolve(false),
            Err(Error::UncommittedAfterCommit)
        ));
        fs::remove_file(conflict.folder.join("more.txt")).unwrap();
        session.continue_after_resolve(false).unwrap();
        let report = finish(&mut session);
        assert_eq!(report.applied(), 2);
        assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Change five", "Add b"]);
    }
}

#[test]
fn switching_the_worktree_to_another_branch_is_noticed() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let conflict = conflict(&mut session);
    git_in(&conflict.folder, &["reset", "-q", "--hard"]);
    git_in(&conflict.folder, &["switch", "-q", "-c", "elsewhere"]);
    assert!(matches!(
        session.continue_after_resolve(false),
        Err(Error::UnexpectedHead(_))
    ));
    assert!(matches!(session.skip(), Err(Error::UnexpectedHead(_))));
}

#[test]
fn aborting_keeps_applied_commits_until_the_branch_is_discarded() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.write("a.txt", &lines(&[(5, "feature")]));
    f.commit("Change five");
    f.git("switch -q release");
    f.write("a.txt", &lines(&[(5, "release")]));
    f.commit("Release five");
    f.git("switch -q feature");

    let mut session = f.start();
    conflict(&mut session);
    let report = session.abort();
    assert_eq!(report.outcome, Outcome::Aborted { index: 1 });
    assert_eq!(report.items[1].status, CommitStatus::Pending);
    assert_eq!((report.applied(), report.branch_fate), (1, BranchFate::Kept));
    assert_eq!(report.leftover_worktree, None);
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Add b"]);
    assert!(f.open().leftover_worktrees(&f.worktrees()).unwrap().is_empty());

    assert_eq!(report.discard_branch(&f.open()).unwrap(), BranchFate::Removed);
    assert_eq!(f.git("branch --list backport/*"), "");
}

#[test]
fn aborting_before_the_first_commit_removes_the_branch() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    conflict(&mut session);
    assert_eq!(session.abort().branch_fate, BranchFate::Removed);
    assert_eq!(f.git("branch --list backport/*"), "");
}

#[test]
fn an_existing_branch_is_only_replaced_on_request() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git(&format!("switch -q -c {BACKPORT} release"));
    f.write("precious.txt", "p\n");
    let precious = f.commit("Precious");
    f.git("switch -q feature");

    let existing = f.open().existing_branch(BACKPORT).unwrap().unwrap();
    assert_eq!(existing.unique_commits, 1);
    assert_eq!(existing.checked_out_at, None);
    assert_eq!(existing.suggested_name, format!("{BACKPORT}-2"));
    assert_eq!(f.open().existing_branch("other").unwrap(), None);
    assert!(matches!(BackportSession::start(f.plan()), Err(Error::BranchExists(_))));
    assert_eq!(f.git(&format!("rev-parse {BACKPORT}")), precious);

    let plan = BackportPlan {
        overwrite: true,
        ..f.plan()
    };
    let report = finish(&mut BackportSession::start(plan.clone()).unwrap());
    assert!(report.replaced_branch);
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["Add b"]);
    assert_eq!(report.discard_branch(&f.open()).unwrap(), BranchFate::Restored);
    assert_eq!(f.git(&format!("rev-parse {BACKPORT}")), precious);

    f.git(&format!("switch -q {BACKPORT}"));
    let checked_out = f.open().existing_branch(BACKPORT).unwrap().unwrap();
    assert!(checked_out.checked_out_at.is_some());
    assert!(matches!(
        BackportSession::start(plan),
        Err(Error::BranchCheckedOut { .. })
    ));
    assert_eq!(f.git("status --porcelain"), "");
}

#[test]
fn bad_branch_names_are_refused_before_anything_changes() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    let start = |branch: &str| {
        BackportSession::start(BackportPlan {
            branch: branch.into(),
            overwrite: true,
            ..f.plan()
        })
        .err()
        .unwrap()
    };
    assert!(matches!(start("has space"), Error::InvalidBranchName(_)));
    assert!(matches!(start(""), Error::InvalidBranchName(_)));
    assert!(matches!(start("release"), Error::BranchInUse(_)));
    assert!(matches!(start("feature"), Error::BranchInUse(_)));
    assert!(matches!(start("main/nested"), Error::Git { .. }));
    assert!(!f.worktrees().exists());

    f.git("config --unset user.email");
    assert!(matches!(start("fine"), Error::NoIdentity));
}

#[test]
fn a_crashed_backport_leaves_a_worktree_that_can_be_removed() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let conflict = conflict(&mut session);
    fs::write(conflict.folder.join("a.txt"), "resolved").unwrap();
    let repo = f.open();
    // It is in use as long as the session lives.
    assert!(repo.leftover_worktrees(&f.worktrees()).unwrap().is_empty());
    drop(session);

    let leftovers = repo.leftover_worktrees(&f.worktrees()).unwrap();
    assert_eq!(leftovers.len(), 1);
    assert_eq!(leftovers[0].branch.as_deref(), Some(BACKPORT));
    assert!(leftovers[0].contents.unwrap().changed_files >= 1);
    repo.remove_leftover(&f.worktrees(), &leftovers[0]).unwrap();
    assert!(!conflict.folder.exists());
    assert!(repo.leftover_worktrees(&f.worktrees()).unwrap().is_empty());
    assert_eq!(f.git("worktree list --porcelain").matches("worktree ").count(), 1);

    // Worktrees elsewhere are never touched, even with a matching name.
    let foreign = f.dir.path().join("portside-foreign");
    f.git(&format!("worktree add -q {} main", foreign.display()));
    assert!(repo.leftover_worktrees(&f.worktrees()).unwrap().is_empty());
    assert!(foreign.exists());
}

#[test]
fn branches_know_their_remote_and_the_default_reference() {
    let f = Fixture::new();
    let clone = f.dir.path().join("clone");
    git_in(f.dir.path(), &["clone", "-q", "repo", "clone"]);
    f.git("switch -q main");
    f.write("new.txt", "n");
    f.commit("New on main");
    f.git("switch -q release");
    f.commit("New on release");
    git_in(&clone, &["branch", "-q", "--track", "release", "origin/release"]);
    git_in(&clone, &["fetch", "-q"]);

    let repo = Repo::open(&clone).unwrap();
    assert_eq!(repo.name(), "clone");
    assert_eq!(repo.current_branch(), Some(local("feature")));
    let branches = repo.branches().unwrap();
    assert!(branches.iter().all(|branch| branch.name != "origin/HEAD"));
    let release = branches.iter().find(|b| b.name == "origin/release").unwrap();
    assert_eq!(
        (release.short_name.as_str(), &release.reference),
        ("release", &remote("origin/release"))
    );
    assert_eq!(
        repo.upstream_lag(&local("release")),
        Some(UpstreamLag {
            upstream: remote("origin/release"),
            commits: 1
        })
    );
    assert_eq!(repo.upstream_lag(&local("feature")), None);
    // The clone's HEAD was on `feature`, so that is the remote's default branch.
    assert_eq!(repo.default_reference(&branches), Some(remote("origin/feature")));

    let original = f.open();
    let branches = original.branches().unwrap();
    assert_eq!(original.default_reference(&branches), Some(local("main")));
}

#[test]
fn a_remote_branch_works_as_source_and_target() {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q main");
    git_in(f.dir.path(), &["clone", "-q", "repo", "clone"]);
    let clone = f.dir.path().join("clone");
    git_in(&clone, &["config", "user.name", "C"]);
    git_in(&clone, &["config", "user.email", "c@example.com"]);
    let commits = Repo::open(&clone)
        .unwrap()
        .commits_to_backport(
            &remote("origin/feature"),
            &remote("origin/main"),
            &remote("origin/release"),
        )
        .unwrap()
        .commits;
    let plan = BackportPlan {
        repository: clone.clone(),
        source: remote("origin/feature"),
        target: remote("origin/release"),
        commits,
        ..f.plan()
    };
    assert_eq!(finish(&mut BackportSession::start(plan).unwrap()).applied(), 1);
    let log = git_in(&clone, &["log", "--format=%s", &format!("origin/release..{BACKPORT}")]);
    assert_eq!(log, "Add b");
}

#[test]
fn folders_without_a_usable_repository_are_reported() {
    let f = Fixture::new();
    assert!(matches!(Repo::open(f.dir.path()), Err(Error::NotARepository(_))));
    // Even if they are in a repository.
    for path in ["--help", "a.txt"].map(|name| f.repo().join(name)) {
        let error = Repo::open(&path).err().unwrap();
        assert!(matches!(&error, Error::NotAFolder(refused) if *refused == path));
        assert!(error.hint().is_some());
    }
    git_in(f.dir.path(), &["init", "-q", "--bare", "bare.git"]);
    assert!(matches!(
        Repo::open(&f.dir.path().join("bare.git")),
        Err(Error::BareRepository(_))
    ));
    // A folder inside the repository opens the repository.
    let nested = f.repo().join("nested");
    fs::create_dir(&nested).unwrap();
    assert_eq!(Repo::open(&nested).unwrap().name(), "repo");
}

#[test]
fn a_git_error_ends_the_backport_with_a_report() {
    let f = Fixture::new();
    for name in ["b", "c"] {
        f.write(name, name);
        f.commit(name);
    }
    let mut session = f.start();
    assert_eq!(session.next().unwrap(), Step::Advanced(0));
    let list = f.git("worktree list --porcelain");
    let worktree = list
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .nth(1)
        .unwrap();
    let git_dir = git_in(Path::new(worktree), &["rev-parse", "--absolute-git-dir"]);
    // Another Git process is working on the index.
    fs::write(Path::new(&git_dir).join("index.lock"), "").unwrap();

    let error = session.next().unwrap_err();
    let report = session.fail(&error);
    assert!(
        matches!(&report.outcome, Outcome::Failed { index: 1, error } if error.contains("Applying the commit failed")),
        "{report:?}"
    );
    assert_eq!((report.applied(), report.branch_fate), (1, BranchFate::Kept));
    assert_eq!(report.items[1].status, CommitStatus::Pending);
    assert_eq!(f.subjects(&format!("release..{BACKPORT}")), ["b"]);
    assert_eq!(report.leftover_worktree, None);
    assert_eq!(f.git("worktree list --porcelain").matches("worktree ").count(), 1);
}

#[test]
fn other_encodings_are_converted_to_utf_8() {
    // "Größe prüfen" by "Jörg", with and without a note about the encoding.
    for encoding in [Some("ISO-8859-1"), None] {
        let f = Fixture::new();
        f.write("b.txt", "b\n");
        f.git("add -A");
        let tree = f.git("write-tree");
        let parent = f.git("rev-parse HEAD");
        let mut commit = format!("tree {tree}\nparent {parent}\nauthor J").into_bytes();
        commit.extend(b"\xf6rg <j@example.com> 1700000000 +0100\n");
        commit.extend(b"committer C <c@example.com> 1700000000 +0100\n");
        if let Some(encoding) = encoding {
            commit.extend(format!("encoding {encoding}\n").as_bytes());
        }
        commit.extend(b"\nGr\xf6\xdfe pr\xfcfen\n\nW\xe4re gut.\n");
        fs::write(f.dir.path().join("commit"), commit).unwrap();
        let id = f.git("hash-object -t commit -w ../commit");
        f.git(&format!("reset -q --hard {id}"));

        let listed = &f.commits().commits[0];
        assert_eq!(listed.subject, "Größe prüfen");
        assert_eq!(listed.author, "Jörg");
        finish(&mut f.start());
        assert_eq!(
            f.git(&format!("cat-file commit {BACKPORT}"))
                .split_once("\n\n")
                .unwrap()
                .1,
            "Größe prüfen\n\nWäre gut."
        );
        let author = f.git(&format!("log -1 --format=%an,%ae,%at {BACKPORT}"));
        assert_eq!(author, "Jörg,j@example.com,1700000000");
    }
}

#[test]
fn a_worktree_that_cannot_be_created_leaves_nothing_behind() {
    for existing in [false, true] {
        let f = Fixture::new();
        f.write("b.txt", "b\n");
        f.commit("Add b");
        f.git("switch -q release");
        f.write("lost.txt", "lost\n");
        f.commit("Add lost");
        let blob = f.git("rev-parse release:lost.txt");
        f.git("switch -q feature");
        if existing {
            f.git(&format!("switch -q -c {BACKPORT} main"));
            f.write("precious.txt", "p\n");
            f.commit("Precious");
            f.git("switch -q feature");
        }
        let plan = BackportPlan {
            overwrite: existing,
            ..f.plan()
        };
        // Checking out the target fails half-way.
        let object = f.repo().join(".git/objects");
        fs::remove_file(object.join(&blob[..2]).join(&blob[2..])).unwrap();
        let before = f.git("for-each-ref");

        for _ in 0..2 {
            let error = BackportSession::start(plan.clone()).err().unwrap();
            assert!(error.to_string().starts_with("Creating the worktree"), "{error}");
            assert_eq!(f.git("for-each-ref"), before);
            assert_eq!(f.git("worktree list").lines().count(), 1);
            let folder = fs::read_dir(f.worktrees()).unwrap().next().unwrap();
            // Only the lock file, which proves nothing any more.
            for left in fs::read_dir(folder.unwrap().path()).unwrap() {
                let left = left.unwrap().path();
                assert!(left.extension().is_some_and(|extension| extension == "lock"));
                assert_eq!(fs::read_to_string(left).unwrap(), "");
            }
        }
    }
}

#[test]
fn a_worktree_with_someone_elses_work_is_not_cleaned_up() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let folder = conflict(&mut session).folder;
    fs::write(folder.join("notes.txt"), "mine\n").unwrap();
    drop(session);
    // The worktree of a crashed backport no longer has the branch.
    git_in(&folder, &["cherry-pick", "--quit"]);
    git_in(&folder, &["symbolic-ref", "HEAD", "refs/heads/elsewhere"]);
    f.git(&format!("branch -D {BACKPORT}"));
    assert!(BackportSession::start(f.plan()).is_err());
    let notes = fs::read_to_string(folder.join("notes.txt")).unwrap();
    assert_eq!(notes, "mine\n");
    assert_eq!(f.git("worktree list").lines().count(), 2);
}

#[test]
fn a_commit_made_in_a_terminal_is_not_lost() {
    for workspace in [Workspace::Worktree, Workspace::Repository] {
        let f = Fixture::with_conflict();
        let plan = BackportPlan { workspace, ..f.plan() };
        let mut session = BackportSession::start(plan).unwrap();
        let folder = conflict(&mut session).folder;
        fs::write(folder.join("a.txt"), "both\n").unwrap();
        git_in(&folder, &["add", "a.txt"]);
        git_in(&folder, &["cherry-pick", "--continue"]);
        let commit = git_in(&folder, &["rev-parse", "HEAD"]);

        assert!(session.skip().is_err());
        assert_eq!(f.git(&format!("rev-parse {BACKPORT}")), commit);

        let report = session.abort();
        assert_eq!((report.applied(), report.branch_fate), (1, BranchFate::Kept));
        assert_eq!(f.git(&format!("rev-parse {BACKPORT}")), commit);
        let discarded = report.discard_branch(&f.open()).unwrap();
        assert_eq!(discarded, BranchFate::Removed);
    }
}

fn start_in(f: &Fixture, workspace: Workspace) -> BackportSession {
    BackportSession::start(BackportPlan { workspace, ..f.plan() }).unwrap()
}

/// Where the running backport works.
fn folder(f: &Fixture, workspace: Workspace) -> PathBuf {
    match workspace {
        Workspace::Repository => f.repo(),
        Workspace::Worktree => {
            let list = f.git("worktree list --porcelain");
            let mut paths = list.lines().filter_map(|line| line.strip_prefix("worktree "));
            paths.nth(1).unwrap().into()
        }
    }
}

#[test]
fn another_branch_at_the_same_commit_is_left_alone() {
    for workspace in [Workspace::Worktree, Workspace::Repository] {
        let f = Fixture::new();
        for name in ["b", "c"] {
            f.write(name, name);
            f.commit(name);
        }
        let mut session = start_in(&f, workspace);
        session.next().unwrap();
        let folder = folder(&f, workspace);
        // Not `git switch`: libgit2 leaves CHERRY_PICK_HEAD behind in worktrees.
        git_in(&folder, &["branch", "elsewhere"]);
        git_in(&folder, &["symbolic-ref", "HEAD", "refs/heads/elsewhere"]);
        let before = f.git("for-each-ref");

        let error = session.next().unwrap_err();
        assert!(matches!(error, Error::UnexpectedHead(_)), "{error}");
        assert_eq!(f.git("for-each-ref"), before);
        assert_eq!(git_in(&folder, &["status", "--porcelain"]), "");
        let report = session.fail(&error);
        assert_eq!((report.applied(), report.branch_fate), (1, BranchFate::Kept));
        assert_eq!(f.git("for-each-ref"), before);
    }
}

#[test]
fn a_branch_that_was_moved_is_not_built_upon() {
    for workspace in [Workspace::Worktree, Workspace::Repository] {
        let f = Fixture::new();
        for name in ["b", "c"] {
            f.write(name, name);
            f.commit(name);
        }
        let mut session = start_in(&f, workspace);
        session.next().unwrap();
        let folder = folder(&f, workspace);
        git_in(&folder, &["commit", "-q", "--allow-empty", "-m", "Mine"]);
        let before = f.git("for-each-ref");

        let error = session.next().unwrap_err();
        assert!(matches!(error, Error::BranchMoved { .. }), "{error}");
        session.fail(&error);
        assert_eq!(f.git("for-each-ref"), before);
    }
}

#[test]
fn nothing_is_reset_after_the_branch_was_moved() {
    for workspace in [Workspace::Worktree, Workspace::Repository] {
        let f = Fixture::with_conflict();
        let mut session = start_in(&f, workspace);
        let folder = conflict(&mut session).folder;
        git_in(&folder, &["reset", "-q", "--hard", "HEAD~1"]);
        fs::write(folder.join("a.txt"), "new work\n").unwrap();
        let before = f.git("for-each-ref");

        for error in [
            session.skip().unwrap_err(),
            session.continue_after_resolve(true).unwrap_err(),
        ] {
            assert!(matches!(error, Error::BranchMoved { .. }), "{error}");
        }
        let report = session.abort();
        assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap(), "new work\n");
        assert_eq!(f.git("for-each-ref"), before);
        match workspace {
            Workspace::Worktree => assert!(report.leftover_worktree.is_some()),
            Workspace::Repository => {
                assert!(matches!(report.checkout, CheckoutFate::NotSwitchedBack { .. }));
            }
        }
    }
}

#[test]
fn a_worktree_used_for_another_branch_is_kept() {
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let folder = conflict(&mut session).folder;
    git_in(&folder, &["cherry-pick", "--abort"]);
    git_in(&folder, &["switch", "-q", "-c", "elsewhere"]);
    fs::write(folder.join("notes.txt"), "mine\n").unwrap();
    let report = session.abort();
    assert!(report.leftover_worktree.is_some());
    assert_eq!(fs::read_to_string(folder.join("notes.txt")).unwrap(), "mine\n");
}

/// The worktree of a backport that crashed.
fn leftover(f: &Fixture) -> Leftover {
    let mut session = f.start();
    conflict(&mut session);
    drop(session);
    f.open().leftover_worktrees(&f.worktrees()).unwrap().remove(0)
}

fn leftovers(f: &Fixture) -> Vec<Leftover> {
    f.open().leftover_worktrees(&f.worktrees()).unwrap()
}

#[test]
fn a_worktree_portside_did_not_create_is_never_removed() {
    // Neither the place nor the name proves anything.
    let f = Fixture::with_conflict();
    let ours = leftover(&f);
    let foreign = ours.path.with_file_name("portside-foreign");
    f.git(&format!("worktree add -q {} main", foreign.display()));
    assert_eq!(leftovers(&f), std::slice::from_ref(&ours));
    let fake = Leftover {
        name: "portside-foreign".into(),
        path: foreign.clone(),
        ..ours
    };
    for lock_file in [false, true] {
        if lock_file {
            // As earlier versions left it behind.
            fs::write(format!("{}.lock", foreign.display()), "").unwrap();
        }
        assert_eq!(leftovers(&f).len(), 1);
        let error = f.open().remove_leftover(&f.worktrees(), &fake).unwrap_err();
        assert!(matches!(error, Error::NotOurWorktree(_)), "{error}");
        assert!(foreign.join("a.txt").exists());
    }
}

#[test]
fn something_else_in_place_of_a_worktree_is_not_removed() {
    // A clone at the same path
    let f = Fixture::with_conflict();
    let ours = leftover(&f);
    fs::remove_dir_all(&ours.path).unwrap();
    git_in(f.dir.path(), &["clone", "-q", "repo", ours.path.to_str().unwrap()]);
    assert!(leftovers(&f).is_empty());
    let error = f.open().remove_leftover(&f.worktrees(), &ours).unwrap_err();
    assert!(matches!(error, Error::NotOurWorktree(_)), "{error}");
    assert!(ours.path.join("a.txt").exists());

    // The worktree was moved, and there is a folder in its old place.
    let f = Fixture::with_conflict();
    let ours = leftover(&f);
    let moved = ours.path.with_file_name("mine");
    f.git(&format!("worktree move {} {}", ours.path.display(), moved.display()));
    fs::create_dir(&ours.path).unwrap();
    assert!(leftovers(&f).is_empty());
    assert!(f.open().remove_leftover(&f.worktrees(), &ours).is_err());
    assert!(ours.path.exists() && moved.join("a.txt").exists());

    // Git does not know the worktree any more, while the backport still runs.
    let f = Fixture::with_conflict();
    let mut session = f.start();
    let folder = conflict(&mut session).folder;
    f.git(&format!("worktree remove --force {}", folder.display()));
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("notes.txt"), "mine\n").unwrap();
    assert!(session.abort().leftover_worktree.is_some());
    assert!(folder.join("notes.txt").exists());
}

#[test]
fn a_leftover_that_changed_since_it_was_shown_is_not_removed() {
    let f = Fixture::with_conflict();
    let shown = leftover(&f);
    fs::write(shown.path.join("notes.txt"), "mine\n").unwrap();
    let error = f.open().remove_leftover(&f.worktrees(), &shown).unwrap_err();
    assert!(matches!(error, Error::WorktreeChanged(_)), "{error}");
    assert!(shown.path.join("notes.txt").exists());

    let shown = leftovers(&f).remove(0);
    f.open().remove_leftover(&f.worktrees(), &shown).unwrap();
    assert!(!shown.path.exists() && leftovers(&f).is_empty());
}

#[test]
fn what_a_leftover_contains_is_reported() {
    let f = Fixture::with_conflict();
    let folder = leftover(&f).path;
    let contents = || leftovers(&f)[0].contents;
    git_in(&folder, &["reset", "-q", "--hard"]);
    assert_eq!(contents(), Some(Contents::default()));

    fs::write(f.repo().join(".git/info/exclude"), "*.log\n").unwrap();
    fs::write(folder.join("debug.log"), "x").unwrap();
    let ignored = Contents {
        changed_files: 0,
        ignored_files: true,
        ..Contents::default()
    };
    assert_eq!(contents(), Some(ignored));
    fs::write(folder.join("new.txt"), "x").unwrap();
    assert_eq!(contents().unwrap().changed_files, 1);

    let git_dir = git_in(&folder, &["rev-parse", "--absolute-git-dir"]);
    fs::write(Path::new(&git_dir).join("index"), "broken").unwrap();
    assert_eq!(contents(), None);
    // The user can still decide to remove it.
    let unknown = leftovers(&f).remove(0);
    f.open().remove_leftover(&f.worktrees(), &unknown).unwrap();
    assert!(!folder.exists());
}

#[test]
fn a_leftover_whose_folder_is_gone_can_be_cleaned_up() {
    let f = Fixture::with_conflict();
    fs::remove_dir_all(leftover(&f).path).unwrap();
    let gone = leftovers(&f).remove(0);
    assert_eq!(gone.contents, Some(Contents::default()));
    f.open().remove_leftover(&f.worktrees(), &gone).unwrap();
    assert_eq!(f.git("worktree list").lines().count(), 1);
    // The branch name can be used again.
    f.git(&format!("branch -D {BACKPORT}"));
    conflict(&mut f.start());
}

/// Both a local and a remote branch are called `origin/<name>`, for each of the
/// usual names. The local ones have the commits of other branches.
fn with_same_names() -> Fixture {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    f.git("switch -q release");
    f.write("release.txt", "r\n");
    f.commit("Release only");
    f.git("switch -q feature");
    for (name, other) in [("feature", "main"), ("main", "feature"), ("release", "feature")] {
        f.git(&format!("update-ref refs/remotes/origin/{name} {name}"));
        f.git(&format!("update-ref refs/heads/origin/{name} {other}"));
    }
    f
}

#[test]
fn branches_with_the_same_name_are_told_apart() {
    let f = with_same_names();
    let branches = f.open().branches().unwrap();
    let name = |reference| {
        branches
            .iter()
            .find(|b| b.reference == reference)
            .unwrap()
            .name
            .as_str()
    };
    assert_eq!(name(local("origin/main")), "heads/origin/main");
    assert_eq!(name(remote("origin/main")), "remotes/origin/main");
    assert_eq!(name(local("main")), "main");

    let subjects = |source, reference| {
        let list = f.open().commits_to_backport(&source, &reference, &local("release"));
        let commits = list.unwrap().commits;
        commits.into_iter().map(|commit| commit.subject).collect::<Vec<_>>()
    };
    assert_eq!(subjects(remote("origin/feature"), remote("origin/main")), ["Add b"]);
    assert!(subjects(local("origin/feature"), remote("origin/main")).is_empty());
    assert!(subjects(remote("origin/feature"), local("origin/main")).is_empty());

    let only_local = f
        .open()
        .commits_to_backport(&local("feature"), &local("main"), &remote("origin/gone"));
    assert!(matches!(only_local, Err(Error::BranchNotFound(_))));
}

#[test]
fn a_backport_starts_from_the_chosen_one_of_two_branches() {
    for workspace in [Workspace::Worktree, Workspace::Repository] {
        let f = with_same_names();
        let plan = BackportPlan {
            workspace,
            target: remote("origin/release"),
            ..f.plan()
        };
        f.open().check_checkout(&plan.target).unwrap();
        let report = finish(&mut BackportSession::start(plan).unwrap());
        assert_eq!(report.applied(), 1);
        assert_eq!(f.subjects(&format!("main..{BACKPORT}")), ["Release only", "Add b"]);
    }
}

#[test]
fn a_leftover_can_be_cleaned_up_after_all_worktrees_were_deleted() {
    // Along with the lock file that says who created it
    let f = Fixture::with_conflict();
    leftover(&f);
    fs::remove_dir_all(f.worktrees()).unwrap();
    let gone = leftovers(&f).remove(0);
    f.open().remove_leftover(&f.worktrees(), &gone).unwrap();
    assert_eq!(f.git("worktree list").lines().count(), 1);
}

#[cfg(unix)]
#[test]
fn a_removal_that_failed_can_be_repeated() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::with_conflict();
    let shown = leftover(&f);
    // The folder can be emptied, but not deleted.
    let parent = shown.path.parent().unwrap();
    let set_mode = |mode| fs::set_permissions(parent, fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o555);
    let result = f.open().remove_leftover(&f.worktrees(), &shown);
    set_mode(0o755);
    assert!(result.is_err());

    let shown = leftovers(&f).remove(0);
    f.open().remove_leftover(&f.worktrees(), &shown).unwrap();
    assert!(!shown.path.exists() && leftovers(&f).is_empty());
}

#[test]
fn a_removal_leaves_the_lock_file_to_other_windows() {
    let f = Fixture::with_conflict();
    let shown = leftover(&f);
    let path = format!("{}.lock", shown.path.display());
    // Another window opened it and is about to lock it.
    let mut opened = fs::File::options().write(true).open(&path).unwrap();
    f.open().remove_leftover(&f.worktrees(), &shown).unwrap();
    opened.write_all(b"record").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "record");
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_staged_does_not_hide_the_others() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::with_conflict();
    let mut session = f.start();
    let folder = conflict(&mut session).folder;
    fs::write(folder.join("a.txt"), "both\n").unwrap();
    fs::write(folder.join("notes.txt"), "mine\n").unwrap();
    let unreadable = folder.join("unreadable.txt");
    fs::write(&unreadable, "mine\n").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(session.continue_after_resolve(false).is_err());
    let status = session.resolution_status().unwrap();
    assert_eq!(status.other_changes, ["notes.txt", "unreadable.txt"]);
}

#[test]
fn commits_without_a_branch_are_reported_before_a_leftover_is_removed() {
    let f = Fixture::with_conflict();
    let folder = leftover(&f).path;
    let lost = || leftovers(&f)[0].contents.unwrap().lost_commits;
    assert_eq!(lost(), 0);
    git_in(&folder, &["cherry-pick", "--abort"]);
    git_in(&folder, &["switch", "-q", "--detach"]);
    assert_eq!(lost(), 0);
    for message in ["One", "Two"] {
        git_in(&folder, &["commit", "-q", "--allow-empty", "-m", message]);
    }
    assert_eq!(lost(), 2);
    let commit = git_in(&folder, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&folder).unwrap();
    assert_eq!(lost(), 2);
    f.git(&format!("branch rescued {commit}"));
    assert_eq!(lost(), 0);
}
