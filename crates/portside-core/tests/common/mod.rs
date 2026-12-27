//! Repositories to backport in.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

use portside_core::*;
use tempfile::TempDir;

pub struct Fixture {
    pub dir: TempDir,
}

impl Fixture {
    /// `main` and `release` share one commit with `a.txt` (lines 1 to 9) and `gone.txt`.
    pub fn new() -> Self {
        // The developer's own Git configuration must not influence the tests.
        static ISOLATE: Once = Once::new();
        #[expect(unsafe_code, reason = "git2 has no safe function for this")]
        // SAFETY: every test creates its fixture before it uses libgit2 and `call_once` makes the other tests wait.
        ISOLATE.call_once(|| unsafe {
            for level in [
                git2::ConfigLevel::Global,
                git2::ConfigLevel::XDG,
                git2::ConfigLevel::System,
            ] {
                git2::opts::set_search_path(level, "/nonexistent").unwrap();
            }
        });
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(fixture.repo()).unwrap();
        fixture.git("init -q -b main");
        fixture.git("config user.name Committer");
        fixture.git("config user.email committer@example.com");
        fixture.write("a.txt", &lines(&[]));
        fixture.write("gone.txt", "one\n");
        fixture.commit("Initial");
        fixture.git("branch release");
        fixture.git("switch -q -c feature");
        fixture
    }

    pub fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.dir.path().join("worktrees")
    }

    pub fn git(&self, args: &str) -> String {
        git_in(&self.repo(), &args.split(' ').collect::<Vec<_>>())
    }

    pub fn write(&self, name: &str, content: &str) {
        fs::write(self.repo().join(name), content).unwrap();
    }

    pub fn commit(&self, message: &str) -> String {
        self.git("add -A");
        let author = "--author=Ann Author <ann@example.com>";
        git_in(&self.repo(), &["commit", "-q", "--allow-empty", "-m", message, author]);
        self.git("rev-parse HEAD")
    }

    pub fn commits(&self) -> CommitList {
        self.open()
            .commits_to_backport(&local("feature"), &local("main"), &local("release"))
            .unwrap()
    }

    pub fn open(&self) -> Repo {
        Repo::open(&self.repo()).unwrap()
    }

    pub fn plan(&self) -> BackportPlan {
        BackportPlan {
            repository: self.repo(),
            workspace: Workspace::Worktree,
            worktree_root: self.worktrees(),
            source: local("feature"),
            target: local("release"),
            branch: "backport/feature-to-release".into(),
            commits: self.commits().commits,
            note_origin: false,
            overwrite: false,
        }
    }

    pub fn start(&self) -> BackportSession {
        BackportSession::start(self.plan()).unwrap()
    }

    pub fn subjects(&self, range: &str) -> Vec<String> {
        self.git(&format!("log --reverse --format=%s {range}"))
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Commits that change line 5 on both sides, followed by a harmless one.
    pub fn with_conflict() -> Self {
        let fixture = Self::new();
        fixture.write("a.txt", &lines(&[(5, "feature")]));
        fixture.commit("Change five");
        fixture.write("b.txt", "b\n");
        fixture.commit("Add b");
        fixture.git("switch -q release");
        fixture.write("a.txt", &lines(&[(5, "release")]));
        fixture.commit("Release five");
        fixture.git("switch -q feature");
        fixture
    }
}

pub fn local(name: &str) -> BranchRef {
    BranchRef::local(name)
}

pub fn remote(name: &str) -> BranchRef {
    BranchRef::remote(name)
}

pub fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim_end().to_owned()
}

/// Nine numbered lines, some of them replaced.
pub fn lines(changes: &[(usize, &str)]) -> String {
    (1..10)
        .map(|n| {
            changes
                .iter()
                .find(|(line, _)| *line == n)
                .map_or_else(|| format!("{n}\n"), |(_, text)| format!("{text}\n"))
        })
        .collect()
}

pub fn conflict(session: &mut BackportSession) -> Conflict {
    loop {
        match session.next().unwrap() {
            Step::Advanced(_) => {}
            Step::Conflict(conflict) => return conflict,
            Step::Finished(_) => panic!("finished without a conflict"),
        }
    }
}

pub fn finish(session: &mut BackportSession) -> Report {
    loop {
        match session.next().unwrap() {
            Step::Advanced(_) => {}
            Step::Conflict(conflict) => panic!("unexpected {conflict:?}"),
            Step::Finished(report) => return report,
        }
    }
}

pub const BACKPORT: &str = "backport/feature-to-release";
