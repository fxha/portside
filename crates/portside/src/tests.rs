//! Uses the real window content on real repositories, with simulated input.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use gpui_kit::test::{TestAppContextExt as _, TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Decorations, ElementId, ExternalPaths, FileDropEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Role, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    point, px, size,
};
use portside_core::{BackportPlan, BackportSession, BranchRef, Repo, Settings, Workspace};
use tempfile::TempDir;

use crate::state::AppState;

/// In test time. Every 10 ms draw a frame, so a long timeout makes failures very slow.
const TIMEOUT: Duration = Duration::from_secs(3);
const BACKPORT: &str = "backport/feature-to-release";
/// The smallest size the window can have.
const SMALLEST: Size<Pixels> = size(px(620.), px(520.));

struct Fixture {
    dir: TempDir,
}

impl Fixture {
    /// `feature` adds a file, changes `a.txt` and adds another file.
    /// With `conflict`, `release` changes `a.txt` as well.
    fn new(conflict: bool) -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(fixture.repo()).unwrap();
        fixture.git("init -q -b main");
        fixture.git("config user.name Dev");
        fixture.git("config user.email dev@example.com");
        fixture.commit("a.txt", "one\n", "Initial");
        fixture.git("branch release");
        fixture.git("switch -q -c feature");
        fixture.commit("b.txt", "b\n", "Add b");
        fixture.commit("a.txt", "feature\n", "Change a");
        fixture.commit("c.txt", "c\n", "Add c");
        if conflict {
            fixture.git("switch -q release");
            fixture.commit("a.txt", "release\n", "Release a");
            fixture.git("switch -q feature");
        }
        fixture
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    /// Adds a remote that names the page for a pull request.
    fn add_remote(&self) -> PathBuf {
        let path = self.dir.path().join("origin.git");
        self.git(&format!("init -q --bare {}", path.display()));
        self.git(&format!("remote add origin {}", path.display()));
        let hook = path.join("hooks/post-receive");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho '  https://git.example/o/r/pull/new/x'\n").unwrap();
        git(&path, &["config", "core.hooksPath", "hooks"]);
        let status = Command::new("chmod").arg("+x").arg(hook).status().unwrap();
        assert!(status.success());
        path
    }

    /// Adds a branch of `origin` as if it had been fetched.
    fn add_remote_branch(&self, name: &str, commit: &str) {
        let path = self.repo().join(".git/refs/remotes/origin").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{commit}\n")).unwrap();
    }

    /// Changes the settings before the app starts.
    fn set(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings();
        change(&mut settings);
        settings.save(&self.dir.path().join("settings.toml")).unwrap();
    }

    fn settings(&self) -> Settings {
        Settings::load(&self.dir.path().join("settings.toml")).unwrap()
    }

    fn git(&self, args: &str) -> String {
        git(&self.repo(), &args.split(' ').collect::<Vec<_>>())
    }

    fn commit(&self, file: &str, content: &str, message: &str) {
        fs::write(self.repo().join(file), content).unwrap();
        self.git("add -A");
        git(&self.repo(), &["commit", "-q", "-m", message]);
    }

    fn backported(&self) -> Vec<String> {
        self.git(&format!("log --reverse --format=%s release..{BACKPORT}"))
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The temporary worktree of the running backport.
    fn worktree(&self) -> PathBuf {
        let list = self.git("worktree list --porcelain");
        let mut paths = list.lines().filter_map(|l| l.strip_prefix("worktree "));
        paths.nth(1).expect("a backport is running").into()
    }

    async fn open<'a>(&self, cx: &'a mut TestAppContext) -> Driver<'a> {
        self.open_at(Some(self.repo()), cx).await
    }

    async fn open_at<'a>(&self, path: Option<PathBuf>, cx: &'a mut TestAppContext) -> Driver<'a> {
        self.open_with(path, WindowOptions::default(), cx).await
    }

    async fn open_small<'a>(&self, path: Option<PathBuf>, cx: &'a mut TestAppContext) -> Driver<'a> {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), SMALLEST))),
            ..WindowOptions::default()
        };
        self.open_with(path, options, cx).await
    }

    async fn open_with<'a>(
        &self,
        path: Option<PathBuf>,
        options: WindowOptions,
        cx: &'a mut TestAppContext,
    ) -> Driver<'a> {
        let state = AppState::load(self.dir.path().join("settings.toml"), self.dir.path().join("worktrees"));
        let opened = cx.update(|cx| {
            crate::init(state, cx);
            gpui_kit::open_window(options, cx, move |window, cx| crate::build(path, window, cx))
        });
        let (window, _) = opened.await.unwrap();
        Driver { window, cx }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim_end().to_owned()
}

struct Driver<'a> {
    window: AnyWindowHandle,
    cx: &'a mut TestAppContext,
}

impl Driver<'_> {
    async fn until(&mut self, id: impl Into<ElementId>) {
        let id = id.into();
        self.cx
            .wait_for(self.window, TIMEOUT, |window, _| {
                window
                    .try_find(id.clone())
                    .is_some_and(|element| element.visible() && element.disabled() != Some(true))
            })
            .await;
    }

    async fn click(&mut self, id: impl Into<ElementId>) {
        let id = id.into();
        self.until(id.clone()).await;
        self.update(|window, cx| window.click(id, cx));
    }

    async fn click_label(&mut self, label: &str) {
        self.cx
            .wait_for(self.window, TIMEOUT, |window, _| {
                window.try_find_by_label(label).is_some()
            })
            .await;
        self.update(|window, cx| {
            let position = window.find_by_label(label).bounds().center();
            window.drag(position, position, cx);
        });
    }

    /// A closing dialog fades out in real time and swallows clicks until it is gone.
    fn dialog_closed(&mut self) {
        std::thread::sleep(Duration::from_millis(400));
        self.update(|window, cx| window.render_frame(cx));
    }

    fn update<R>(&mut self, update: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> R) -> R {
        let result = self
            .cx
            .update_window(self.window, |_, window, cx| update(window, cx))
            .unwrap();
        self.cx.run_until_parked();
        result
    }

    fn press(&mut self, key: &str) {
        self.update(|window, cx| window.press(key, cx));
    }

    /// Waits until the first screen has opened a repository, or has none to open.
    async fn settled(&mut self) {
        self.cx
            .wait_for(self.window, TIMEOUT, |window, _| {
                ["review", "open-repository"]
                    .iter()
                    .any(|id| window.try_find(*id).is_some())
            })
            .await;
        // The list is already there while Portside checks what to open.
        self.cx.run_until_parked();
    }

    fn exists(&mut self, id: impl Into<ElementId>) -> bool {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        })
    }

    /// Drags something from another application over the middle of the window.
    fn drag_over(&mut self, path: Option<&Path>) {
        let position = point(px(300.), px(300.));
        let paths = ExternalPaths(path.map(Path::to_owned).into_iter().collect());
        self.file_drop(FileDropEvent::Entered { position, paths });
        self.file_drop(FileDropEvent::Pending { position });
    }

    fn drop_here(&mut self) {
        let position = point(px(300.), px(300.));
        self.file_drop(FileDropEvent::Submit { position });
    }

    fn file_drop(&mut self, event: FileDropEvent) {
        VisualTestContext::from_window(self.window, self.cx).simulate_event(event);
    }

    /// The scrolling area clips at its edges, and a focus ring is 3 pixels wide.
    fn assert_room_for_focus_rings(&mut self, body: &'static str, controls: &[&'static str]) {
        self.update(|window, _| {
            let body = window.find(body).bounds();
            for id in controls {
                let control = window.find(*id).bounds();
                let room = [
                    control.left() - body.left(),
                    body.right() - control.right(),
                    control.top() - body.top(),
                ];
                assert!(room.iter().all(|room| f32::from(*room) >= 3.), "{id}: {room:?}");
            }
        });
    }

    fn height(&mut self, id: &'static str) -> f32 {
        self.update(|window, _| window.find(id).bounds().size.height.into())
    }

    async fn choose(&mut self, select: &'static str, branch: &str) {
        self.click(select).await;
        self.update(|window, cx| window.input(branch, cx));
        self.press("enter");
    }

    fn value(&mut self, id: &'static str) -> String {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.find(id).value().expect("it has a value").to_owned()
        })
    }

    /// The branches an open menu shows, from top to bottom.
    fn rows(&mut self) -> Vec<String> {
        self.update(|window, cx| {
            window.render_frame(cx);
            let mut rows = window.find_all_by_role(Role::ListItem);
            rows.retain(|row| row.visible());
            rows.sort_by(|a, b| f32::from(a.bounds().top()).total_cmp(&b.bounds().top().into()));
            rows.iter().filter_map(|row| row.label().map(str::to_owned)).collect()
        })
    }

    /// Goes from the start to the running backport.
    async fn start(&mut self) {
        self.choose("target", "release").await;
        self.click("review").await;
        self.click("start").await;
    }
}

#[gpui_kit::test]
async fn a_clean_backport_runs_from_start_to_end(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.until("new-backport").await;
    assert_eq!(fixture.backported(), ["Add b", "Change a", "Add c"]);
    assert_eq!(
        fixture.settings().recent_repositories,
        [fixture.repo().canonicalize().unwrap()]
    );

    app.click("new-backport").await;
    app.until("review").await;
}

#[gpui_kit::test]
async fn only_ticked_commits_are_backported(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;

    app.click("select-all").await;
    assert_eq!(app.update(|window, _| window.find("start").disabled()), Some(true));
    app.click(("select-commit", 0usize)).await;
    app.click(("select-commit", 2usize)).await;
    app.click("note-origin").await;
    app.click("start").await;
    app.until("new-backport").await;
    assert_eq!(fixture.backported(), ["Add b", "Add c"]);
    let message = fixture.git(&format!("log -1 --format=%B {BACKPORT}"));
    assert_eq!(message, "Add c");
}

#[gpui_kit::test]
async fn the_commit_list_is_as_high_as_its_rows(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    for commits in [1, 2, 3] {
        fixture.git(&format!("branch -f main feature~{commits}"));
        fixture.git("branch -f release feature~3");
        if commits > 1 {
            fixture.git(&format!("branch -D {BACKPORT}"));
        }
        let mut app = fixture.open(cx).await;
        app.choose("target", "release").await;
        app.click("review").await;
        app.until("start").await;
        // One more row for the header.
        assert_eq!(app.height("commit-list"), 40. * (commits + 1) as f32 + 2.);
        app.click("start").await;
        app.until("new-backport").await;
        assert_eq!(app.height("commit-list"), 40. * commits as f32 + 2.);
    }
}

#[gpui_kit::test]
async fn focus_rings_are_not_cut_off(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.until("source").await;
    app.assert_room_for_focus_rings("home-body", &["source", "reference", "target"]);
    app.click("settings").await;
    app.until("theme").await;
    app.assert_room_for_focus_rings(
        "settings-body",
        &[
            "theme",
            "reopen-last",
            "browse",
            "workspace",
            "open-workspace",
            "branch-template",
            "default-note-origin",
        ],
    );
    app.click("close-settings").await;
    app.choose("target", "release").await;
    app.click("review").await;
    app.until("start").await;
    app.assert_room_for_focus_rings("commits-body", &["branch-name", "note-origin"]);
}

#[gpui_kit::test]
async fn a_conflict_is_resolved_in_the_worktree(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.click("resolve").await;

    // Continuing too early asks, and declining leaves everything as it was.
    app.click("continue").await;
    app.click_label("Keep resolving").await;
    app.dialog_closed();
    app.until("continue").await;

    fs::write(fixture.worktree().join("a.txt"), "both\n").unwrap();
    app.click("continue").await;
    app.until("new-backport").await;
    assert_eq!(fixture.backported(), ["Add b", "Change a", "Add c"]);
    assert_eq!(fixture.git(&format!("show {BACKPORT}:a.txt")), "both");
}

#[gpui_kit::test]
async fn a_conflicting_commit_can_be_skipped(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.click("skip").await;
    app.until("new-backport").await;
    assert_eq!(fixture.backported(), ["Add b", "Add c"]);
}

#[gpui_kit::test]
async fn an_aborted_backport_can_be_discarded(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.click("abort").await;
    app.click_label("Keep going").await;
    app.dialog_closed();
    app.until("resolve").await;

    app.click("abort").await;
    // The dialog's button has the same name as the one behind it.
    app.press("tab");
    app.press("enter");
    app.until("discard-branch").await;
    assert_eq!(fixture.backported(), ["Add b"]);
    app.click("discard-branch").await;
    assert_eq!(fixture.git("branch --list backport/*"), "");
    assert!(!app.exists("discard-branch"));
}

#[gpui_kit::test]
async fn a_backport_can_be_aborted_while_resolving(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.click("resolve").await;
    app.until("continue").await;
    app.click("abort").await;
    // The dialog's button has the same name as the one behind it.
    app.press("tab");
    app.press("enter");
    app.until("discard-branch").await;
    assert_eq!(fixture.backported(), ["Add b"]);
    assert_eq!(fixture.git("worktree list").lines().count(), 1);
}

#[gpui_kit::test]
async fn an_existing_branch_is_kept_unless_overwritten(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    fixture.git(&format!("switch -q -c {BACKPORT} main"));
    fixture.commit("own.txt", "x", "Precious");
    fixture.git("switch -q feature");
    let precious = fixture.git(&format!("rev-parse {BACKPORT}"));

    let mut app = fixture.open(cx).await;
    // The search also finds the newer backport branch, but prefers the exact name.
    app.choose("target", "release").await;
    app.click("review").await;
    app.click("start").await;
    app.click("cancel-existing").await;
    app.dialog_closed();
    app.until("start").await;
    app.click("start").await;
    app.click("confirm-existing").await;
    app.dialog_closed();
    app.until("new-backport").await;
    assert_eq!(fixture.git(&format!("rev-parse {BACKPORT}")), precious);
    let second = fixture.git(&format!("log --format=%s release..{BACKPORT}-2"));
    assert_eq!(second, "Add c\nChange a\nAdd b");

    app.click("new-backport").await;
    app.click("review").await;
    app.click("start").await;
    app.click("overwrite").await;
    app.click("confirm-existing").await;
    app.dialog_closed();
    app.until("new-backport").await;
    assert_eq!(fixture.backported(), ["Add b", "Change a", "Add c"]);
}

#[gpui_kit::test]
async fn an_invalid_branch_name_is_reported(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;
    app.click("branch-name").await;
    app.press("end");
    app.update(|window, cx| window.input("..x", cx));
    app.click("start").await;
    app.until("start").await;
    assert_eq!(fixture.git("branch --list backport/*"), "");
    assert!(!app.exists("resolve") && !app.exists("new-backport"));
}

#[gpui_kit::test]
async fn nothing_to_backport_is_explained_on_the_first_screen(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    fixture.git("branch -f main feature");
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;
    app.until("review").await;
    assert!(!app.exists("start"));
}

#[gpui_kit::test]
async fn a_branch_is_found_among_hundreds(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let (old, new) = (fixture.git("rev-parse main"), fixture.git("rev-parse feature"));
    for n in 0..300 {
        fixture.add_remote_branch(&format!("feature/{n}"), &new);
    }
    let wanted = "origin/feature/PROJ-1234-retry-failed-Payments";
    fixture.add_remote_branch(wanted.strip_prefix("origin/").unwrap(), &old);

    let mut app = fixture.open(cx).await;
    app.click("target").await;
    let rows = app.rows();
    assert_eq!(rows[0], "feature");
    assert!(
        rows[1..3].iter().all(|row| ["main", "release"].contains(&row.as_str())),
        "{rows:?}"
    );
    assert!(rows[3].starts_with("origin/"), "{rows:?}");

    app.update(|window, cx| window.input("payments proj", cx));
    assert_eq!(app.rows(), [wanted]);
    app.press("enter");
    app.click("target").await;
    // The menu opens at the chosen branch, although it is far down the list.
    assert!(app.rows().iter().any(|row| row == wanted));

    app.update(|window, cx| window.input("nothing like this", cx));
    assert!(app.rows().is_empty());
    assert!(app.exists("no-branch-matches"));
}

#[gpui_kit::test]
async fn long_branch_names_have_room_and_a_tooltip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let name = format!("feature/{}", "very-long-name-".repeat(10));
    fixture.add_remote_branch(&name, &fixture.git("rev-parse main"));
    let window_size = SMALLEST;
    let mut app = fixture.open_small(Some(fixture.repo()), cx).await;

    app.click("reference").await;
    let label = format!("origin/{name}");
    app.update(|window, cx| {
        window.render_frame(cx);
        let trigger = window.find("reference").bounds();
        let row = window.find_by_label(&label).bounds();
        assert!(row.size.width > trigger.size.width * 1.5, "{row:?} {trigger:?}");
        assert!(
            row.left() >= px(0.) && row.right() <= window_size.width,
            "outside of the window: {row:?}"
        );
        let position = row.origin + point(px(40.), row.size.height / 2.);
        window.pointer_move(position, None, cx);
    });
    app.until("branch-tooltip").await;
    let tooltip = app.update(|window, _| window.find("branch-tooltip").bounds());
    assert!(
        tooltip.left() >= px(0.) && tooltip.right() <= window_size.width,
        "outside of the window: {tooltip:?}"
    );
    assert!(tooltip.size.height > px(30.), "the name wraps: {tooltip:?}");

    // The name of this branch is already there in full.
    app.update(|window, cx| {
        let row = window.find_by_label("release").bounds();
        window.pointer_move(row.origin + point(px(20.), row.size.height / 2.), None, cx);
    });
    app.cx.executor().advance_clock(Duration::from_secs(2));
    assert!(!app.exists("branch-tooltip"));
}

#[gpui_kit::test]
async fn the_arrow_keys_reach_remote_branches(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    fixture.add_remote_branch("release", &fixture.git("rev-parse release"));
    let mut app = fixture.open(cx).await;

    app.click("target").await;
    assert_eq!(app.rows(), ["feature", "main", "release", "origin/release"]);
    for _ in 0..4 {
        app.press("down");
    }
    app.press("enter");
    assert_eq!(app.value("target"), "origin/release");

    app.click("target").await;
    app.press("up");
    app.press("enter");
    assert_eq!(app.value("target"), "release");
}

#[gpui_kit::test]
async fn an_exact_remote_name_beats_similar_local_ones(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    fixture.add_remote_branch("old/1", &fixture.git("rev-parse release"));
    fixture.git("remote add origin /nowhere");
    fixture.git("branch backport/feature-to-old/1 feature");
    let mut app = fixture.open(cx).await;
    app.choose("target", "old/1").await;
    assert_eq!(app.value("target"), "origin/old/1");
}

#[gpui_kit::test]
async fn reloading_ends_a_search(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.click("target").await;
    app.update(|window, cx| window.input("rel", cx));
    assert_eq!(app.rows(), ["release"]);

    app.press("f5");
    app.cx
        .wait_for(app.window, TIMEOUT, |window, _| {
            window.find_all_by_role(Role::ListItem).len() == 3
        })
        .await;
    // Would be added to the old search if that was still there.
    app.update(|window, cx| window.input("main", cx));
    assert_eq!(app.rows(), ["main"]);
}

#[gpui_kit::test]
async fn a_long_target_fits_while_a_backport_runs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    fixture.git(&format!("branch long-target-{} release", "very-long-name-".repeat(10)));
    let mut app = fixture.open_small(Some(fixture.repo()), cx).await;
    app.choose("target", "long-target").await;
    app.click("review").await;
    app.click("start").await;
    app.until("resolve").await;
    let [body, target] =
        app.update(|window, _| ["progress-body", "progress-target"].map(|id| window.find(id).bounds()));
    assert!(target.right() <= body.right(), "{target:?} {body:?}");
}

#[gpui_kit::test]
async fn long_names_leave_room_for_the_rest_of_the_line(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let long = "very-long-name-".repeat(10);
    fixture.git(&format!("branch long-source-{long} feature"));
    fixture.git(&format!("branch long-target-{long} release"));

    let mut app = fixture.open_small(Some(fixture.repo()), cx).await;
    let mut full = None;
    for (source, target) in [
        ("feature", "release"),
        ("feature", "long-target"),
        ("long-source", "release"),
        ("long-source", "long-target"),
    ] {
        app.choose("source", source).await;
        app.choose("target", target).await;
        app.until("review").await;
        let [from, to, review] =
            app.update(|window, _| ["route-source", "route-target", "review"].map(|id| window.find(id).bounds()));
        assert!(
            from.right() < to.left() && to.right() < review.left(),
            "{source} to {target}: {from:?} {to:?} {review:?}"
        );
        // Only the long name gives way.
        let (short_from, short_to) = *full.get_or_insert((from.size.width, to.size.width));
        assert!(
            from.size.width >= short_from && to.size.width >= short_to,
            "{source} to {target}"
        );
    }

    app.click("review").await;
    app.until("start").await;
    let [body, from, to] =
        app.update(|window, _| ["commits-body", "route-source", "route-target"].map(|id| window.find(id).bounds()));
    assert!(
        from.right() < to.left() && to.right() <= body.right(),
        "{from:?} {to:?} {body:?}"
    );
}

#[gpui_kit::test]
async fn the_keyboard_is_enough(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let command = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    let primary = format!("{command}-enter");
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;

    app.press(&format!("{command}-,"));
    app.until("theme").await;
    app.press("escape");
    app.until("review").await;
    app.press(&primary);
    app.until("start").await;
    app.press("escape");
    app.until("review").await;
    app.press(&primary);
    app.until("start").await;
    app.press(&primary);
    app.until("resolve").await;
    app.press(&primary);
    app.until("continue").await;
    fs::write(fixture.worktree().join("a.txt"), "both\n").unwrap();
    app.press(&primary);
    app.until("new-backport").await;
    app.press(&primary);
    app.until("review").await;
}

#[gpui_kit::test]
async fn settings_are_saved_and_used(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.click("settings").await;
    app.click("default-note-origin").await;
    app.click("branch-template").await;
    app.press("end");
    app.update(|window, cx| window.input("-x", cx));
    app.click("close-settings").await;
    let settings = fixture.settings();
    assert!(!settings.note_origin);
    assert_eq!(settings.branch_template, "backport/{source}-to-{target}-x");

    app.start().await;
    app.until("new-backport").await;
    let message = fixture.git(&format!("log -1 --format=%B {BACKPORT}-x"));
    assert_eq!(message, "Add c");
}

#[gpui_kit::test]
async fn a_backport_is_pushed_and_leads_to_a_pull_request(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let remote = fixture.add_remote();
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.until("push").await;
    assert_eq!(git(&remote, &["branch"]), "");

    // A failure is shown and the button stays.
    let moved = remote.with_extension("moved");
    fs::rename(&remote, &moved).unwrap();
    app.click("push").await;
    app.until("branch-error").await;
    app.until("push").await;
    fs::rename(&moved, &remote).unwrap();

    app.click("push").await;
    app.until("create-request").await;
    assert!(!app.exists("push") && !app.exists("branch-error"));
    assert_eq!(git(&remote, &["branch"]).trim(), BACKPORT);
    app.click("create-request").await;
    assert_eq!(
        app.cx.opened_url(),
        Some(format!(
            "https://git.example/o/r/compare/release...{BACKPORT}?quick_pull=1"
        ))
    );
}

#[gpui_kit::test]
async fn pushing_is_only_offered_when_it_makes_sense(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    // Without a remote
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.until("new-backport").await;
    assert!(!app.exists("push"));

    // After an abort
    let fixture = Fixture::new(true);
    fixture.add_remote();
    let mut app = fixture.open(app.cx).await;
    app.start().await;
    app.click("abort").await;
    app.press("tab");
    app.press("enter");
    app.until("discard-branch").await;
    assert!(!app.exists("push"));
}

/// Commits are applied in the repository itself.
fn work_in_repository(fixture: &Fixture) {
    let settings = Settings {
        workspace: Workspace::Repository,
        ..Default::default()
    };
    settings.save(&fixture.dir.path().join("settings.toml")).unwrap();
}

#[gpui_kit::test]
async fn a_backport_can_run_in_the_repository_itself(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.click("settings").await;
    app.click("workspace").await;
    app.press("down");
    app.press("enter");
    app.click("close-settings").await;
    assert_eq!(fixture.settings().workspace, Workspace::Repository);

    app.start().await;
    app.click("resolve").await;
    app.until("continue").await;
    assert_eq!(fixture.git("branch --show-current"), BACKPORT);
    fs::write(fixture.repo().join("a.txt"), "both\n").unwrap();
    app.click("continue").await;
    app.until("new-backport").await;
    assert!(!app.exists("not-switched-back"));
    assert_eq!(fixture.backported(), ["Add b", "Change a", "Add c"]);
    assert_eq!(fixture.git("branch --show-current"), BACKPORT);
    assert_eq!(fixture.git("status --porcelain"), "");
    assert_eq!(fixture.git("worktree list").lines().count(), 1);
}

#[gpui_kit::test]
async fn aborting_in_the_repository_switches_back(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    work_in_repository(&fixture);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.click("resolve").await;
    app.until("continue").await;
    app.click("abort").await;
    app.press("tab");
    app.press("enter");
    app.click("discard-branch").await;
    assert_eq!(fixture.git("branch --show-current"), "feature");
    assert_eq!(fixture.git("branch --list backport/*"), "");
    assert_eq!(fixture.git("status --porcelain"), "");
}

#[gpui_kit::test]
async fn uncommitted_files_block_the_repository_until_they_are_gone(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    work_in_repository(&fixture);
    let new_file = fixture.repo().join("new.txt");
    fs::write(&new_file, "mine\n").unwrap();
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;
    // Reported right away, and again on every attempt.
    app.until("start-error").await;
    app.click("start").await;
    app.until("start-error").await;
    app.until("start").await;
    assert_eq!(fixture.git("branch --show-current"), "feature");
    assert_eq!(fixture.git("branch --list backport/*"), "");

    fs::remove_file(new_file).unwrap();
    app.click("start").await;
    app.until("new-backport").await;
    assert_eq!(fixture.backported(), ["Add b", "Change a", "Add c"]);
}

/// The repository shown after starting with these settings.
async fn opened(path: Option<&Path>, change: impl FnOnce(&mut Settings), cx: &mut TestAppContext) -> Option<PathBuf> {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    fixture.set(change);
    let mut app = fixture.open_at(path.map(Path::to_owned), cx).await;
    app.settled().await;
    app.exists("review").then(|| {
        // Opening a repository puts it first.
        fixture.settings().recent_repositories[0].clone()
    })
}

#[gpui_kit::test]
async fn the_repository_opened_at_startup_follows_the_settings(cx: &mut TestAppContext) {
    let repositories = [(); 3].map(|()| Fixture::new(false));
    let [last, default, requested] = repositories
        .each_ref()
        .map(|fixture| fixture.repo().canonicalize().unwrap());
    let gone = PathBuf::from("/nonexistent/repository");
    let settings = |reopen, last: Option<&PathBuf>, default: Option<&PathBuf>| {
        let (last, default) = (last.cloned(), default.cloned());
        move |settings: &mut Settings| {
            settings.reopen_last_repository = reopen;
            settings.recent_repositories = last.into_iter().collect();
            settings.default_repository = default;
        }
    };
    let (l, d) = (Some(&last), Some(&default));

    for reopen in [true, false] {
        let shown = opened(Some(&requested), settings(reopen, l, d), cx).await;
        assert_eq!(shown.as_ref(), Some(&requested));
    }
    assert_eq!(opened(None, settings(true, l, d), cx).await.as_ref(), l);
    assert_eq!(opened(None, settings(true, Some(&gone), d), cx).await.as_ref(), d);
    assert_eq!(opened(None, settings(true, None, d), cx).await.as_ref(), d);
    assert_eq!(opened(None, settings(false, l, d), cx).await.as_ref(), d);
    assert_eq!(opened(None, settings(false, l, None), cx).await, None);
}

#[gpui_kit::test]
async fn without_a_repository_only_opening_one_is_offered(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open_at(None, cx).await;
    app.until("open-repository").await;
    assert!(!app.exists("review") && !app.exists("change-repository"));
}

/// Starts without opening one of the `recent` repositories.
async fn open_list<'a>(fixture: &Fixture, recent: &[PathBuf], cx: &'a mut TestAppContext) -> Driver<'a> {
    cx.executor().allow_parking();
    fixture.set(|settings| {
        settings.reopen_last_repository = false;
        settings.recent_repositories = recent.to_vec();
    });
    fixture.open_at(None, cx).await
}

#[gpui_kit::test]
async fn a_recent_repository_is_opened_from_the_list(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let other = Fixture::new(false);
    let recent = [&other, &fixture].map(|fixture| fixture.repo().canonicalize().unwrap());
    let mut app = open_list(&fixture, &recent, cx).await;
    app.until(("recent", 1_usize)).await;
    assert!(!app.exists("introduction"));
    app.click(("recent", 1_usize)).await;
    app.until("source").await;
    assert_eq!(fixture.settings().recent_repositories[0], recent[1]);
}

#[gpui_kit::test]
async fn the_list_works_with_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let gone = PathBuf::from("/nonexistent/repository");
    let repo = fixture.repo().canonicalize().unwrap();
    let mut app = open_list(&fixture, &[gone, repo.clone()], cx).await;
    app.until(("missing", 0_usize)).await;
    // The settings button comes first.
    app.press("tab");
    app.press("tab");
    app.press("enter");
    assert_eq!(fixture.settings().recent_repositories, [repo]);
    app.until(("recent", 0_usize)).await;
    app.press("shift-tab");
    app.press("enter");
    app.until("source").await;
}

#[gpui_kit::test]
async fn the_list_scrolls_to_the_focused_row(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let folder = fixture.dir.path().join("many");
    for ix in 10..30 {
        fs::create_dir_all(folder.join(format!("{ix}/.git"))).unwrap();
    }
    fixture.set(|settings| settings.default_repository = Some(folder));
    cx.executor().allow_parking();
    let mut app = fixture.open_small(None, cx).await;
    app.until(("nearby", 0_usize)).await;
    let is_inside = |app: &mut Driver, ix: usize| {
        app.update(|window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            let (view, row) = (window.find("home-body").bounds(), window.find(("nearby", ix)).bounds());
            row.top() >= view.top() && row.bottom() <= view.bottom()
        })
    };
    assert!(is_inside(&mut app, 0) && !is_inside(&mut app, 19));
    // The button at the bottom comes last.
    app.press("shift-tab");
    app.press("shift-tab");
    assert!(is_inside(&mut app, 19) && !is_inside(&mut app, 0));
    for _ in 0..19 {
        app.press("shift-tab");
    }
    assert!(is_inside(&mut app, 0) && !is_inside(&mut app, 19));
}

#[gpui_kit::test]
async fn removing_a_repository_from_the_list_leaves_it_alone(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let repo = fixture.repo().canonicalize().unwrap();
    let mut app = open_list(&fixture, std::slice::from_ref(&repo), cx).await;
    app.click(("forget", 0_usize)).await;
    app.until("introduction").await;
    assert!(!app.exists("source") && !app.exists(("recent", 0_usize)));
    assert!(fixture.settings().recent_repositories.is_empty());
    assert_eq!(fixture.git("status --porcelain"), "");

    let command = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    app.press(&format!("{command}-enter"));
    app.cx.simulate_path_prompt_response(|_| Some(vec![repo]));
    app.until("source").await;
}

#[gpui_kit::test]
async fn a_missing_repository_can_only_be_removed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let repo = fixture.repo().canonicalize().unwrap();
    let moved = fixture.dir.path().join("moved");
    let mut app = open_list(&fixture, std::slice::from_ref(&repo), cx).await;
    app.until(("recent", 0_usize)).await;

    fs::rename(&repo, &moved).unwrap();
    app.press("f5");
    app.until(("missing", 0_usize)).await;
    assert!(!app.exists(("recent", 0_usize)));
    app.click(("missing", 0_usize)).await;
    assert!(!app.exists("opening") && !app.exists("home-error"));

    fs::rename(&moved, &repo).unwrap();
    app.press("f5");
    app.until(("recent", 0_usize)).await;

    // Notices it as well if opening fails.
    fs::rename(&repo, &moved).unwrap();
    app.click(("recent", 0_usize)).await;
    app.until("home-error").await;
    app.until(("missing", 0_usize)).await;
    app.click(("forget", 0_usize)).await;
    app.until("introduction").await;
    assert!(!app.exists("home-error"));
    assert!(fixture.settings().recent_repositories.is_empty());
}

#[gpui_kit::test]
async fn the_list_can_be_used_while_the_default_folder_is_checked(cx: &mut TestAppContext) {
    let [fixture, default] = [(); 2].map(|()| Fixture::new(false));
    let repo = fixture.repo().canonicalize().unwrap();
    fixture.set(|settings| settings.default_repository = Some(default.repo()));
    let mut app = open_list(&fixture, std::slice::from_ref(&repo), cx).await;
    at_once(&mut app, |window, cx| {
        assert!(window.try_find("looking").is_some());
        window.click(("recent", 0_usize), cx);
    });
    app.until("source").await;
    app.cx.run_until_parked();
    // The default repository would have been opened otherwise.
    assert_eq!(fixture.settings().recent_repositories, [repo]);
}

#[gpui_kit::test]
async fn known_repositories_never_give_way_to_the_introduction(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let folder = fixture.dir.path().canonicalize().unwrap();
    fixture.set(|settings| settings.default_repository = Some(folder.clone()));
    let mut app = open_list(&fixture, &[folder.join("repo")], cx).await;
    app.until(("recent", 0_usize)).await;
    app.cx.run_until_parked();
    at_once(&mut app, |window, cx| window.click(("forget", 0_usize), cx));
    run_until(&mut app, |app| {
        at_once(app, |window, _| {
            assert!(window.try_find("introduction").is_none());
            window.try_find(("nearby", 0_usize)).is_some()
        })
    });
}

#[gpui_kit::test]
async fn a_repository_that_is_back_can_be_opened(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let repo = fixture.repo().canonicalize().unwrap();
    let moved = fixture.dir.path().join("moved");
    fs::rename(&repo, &moved).unwrap();
    let mut app = open_list(&fixture, std::slice::from_ref(&repo), cx).await;
    app.until(("missing", 0_usize)).await;

    app.update(|window, _| window.activate_window());
    VisualTestContext::from_window(app.window, app.cx).deactivate_window();
    fs::rename(&moved, &repo).unwrap();
    assert!(app.exists(("missing", 0_usize)));
    app.update(|window, _| window.activate_window());
    app.click(("recent", 0_usize)).await;
    app.until("source").await;
}

#[gpui_kit::test]
async fn a_double_click_removes_one_repository(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let recent = ["a", "b", "c"].map(|name| Path::new("/nonexistent").join(name));
    let mut app = open_list(&fixture, &recent, cx).await;
    app.until(("missing", 0_usize)).await;
    let position = app.update(|window, _| window.find(("forget", 0_usize)).bounds().center());
    let mut window = VisualTestContext::from_window(app.window, app.cx);
    for click_count in [1, 2] {
        window.simulate_event(MouseDownEvent {
            position,
            click_count,
            button: MouseButton::Left,
            ..Default::default()
        });
        window.simulate_event(MouseUpEvent {
            position,
            click_count,
            button: MouseButton::Left,
            ..Default::default()
        });
    }
    assert_eq!(fixture.settings().recent_repositories, recent[1..]);
}

#[cfg(unix)]
#[gpui_kit::test]
async fn a_recent_repository_in_the_default_folder_is_listed_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let link = tempfile::tempdir().unwrap();
    let folder = link.path().join("projects");
    std::os::unix::fs::symlink(fixture.dir.path(), &folder).unwrap();
    fixture.set(|settings| settings.default_repository = Some(folder));
    let repo = fixture.repo().canonicalize().unwrap();
    let mut app = open_list(&fixture, &[repo], cx).await;
    app.until(("recent", 0_usize)).await;
    assert!(!app.exists(("nearby", 0_usize)));

    app.click(("forget", 0_usize)).await;
    app.until(("nearby", 0_usize)).await;
    assert!(!app.exists(("recent", 0_usize)) && !app.exists("introduction"));
    app.click(("nearby", 0_usize)).await;
    app.until("source").await;
}

#[gpui_kit::test]
async fn a_dropped_folder_is_opened(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let other = Fixture::new(false);
    let recent = |fixture: &Fixture| fixture.settings().recent_repositories[0].clone();
    let mut app = open_list(&fixture, &[], cx).await;
    app.until("introduction").await;

    app.drag_over(Some(&fixture.repo()));
    assert!(app.exists("drop-frame"));
    app.file_drop(FileDropEvent::Exited);
    assert!(!app.exists("drop-frame"));

    app.drag_over(Some(&fixture.repo()));
    app.drop_here();
    app.until("source").await;
    assert!(!app.exists("drop-frame"));
    assert_eq!(recent(&fixture), fixture.repo().canonicalize().unwrap());

    // Without a mouse movement since the last key press.
    app.press("tab");
    app.drag_over(Some(&other.repo()));
    app.drop_here();
    app.until("source").await;
    assert_eq!(recent(&fixture), other.repo().canonicalize().unwrap());
}

#[gpui_kit::test]
async fn a_drop_that_is_not_a_folder_is_reported(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let mut app = open_list(&fixture, &[], cx).await;
    app.until("introduction").await;
    app.drag_over(Some(&fixture.repo().join("a.txt")));
    app.drop_here();
    app.until("home-error").await;
    assert!(app.exists("introduction"));

    app.press("f5");
    assert!(!app.exists("home-error"));
    // What a web link looks like.
    app.drag_over(None);
    app.drop_here();
    app.until("home-error").await;
}

#[gpui_kit::test]
async fn other_screens_ignore_a_drop(cx: &mut TestAppContext) {
    let fixture = Fixture::new(false);
    let mut app = open_list(&fixture, &[], cx).await;
    app.click("settings").await;
    app.until("close-settings").await;
    app.drag_over(Some(&fixture.repo()));
    assert!(!app.exists("drop-frame"));
    app.drop_here();
    app.click("close-settings").await;
    app.until("introduction").await;
}

#[gpui_kit::test]
async fn an_argument_that_is_not_a_folder_is_reported(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open_at(Some("--help".into()), cx).await;
    app.until("home-error").await;
    assert!(app.exists("open-repository") && !app.exists("review"));
}

#[gpui_kit::test]
async fn the_chosen_one_of_two_branches_with_the_same_name_is_used(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    fixture.add_remote();
    fixture.add_remote_branch("release", &fixture.git("rev-parse release"));
    // Would leave nothing to backport.
    fixture.git("update-ref refs/heads/origin/release feature");
    let mut app = fixture.open(cx).await;
    app.click("target").await;
    app.update(|window, cx| window.input("origin/release", cx));
    assert_eq!(app.rows(), ["heads/origin/release", "remotes/origin/release"]);
    app.press("down");
    app.press("enter");
    assert_eq!(app.value("target"), "remotes/origin/release");

    // Survives a reload.
    app.press("f5");
    app.until("review").await;
    assert_eq!(app.value("target"), "remotes/origin/release");
    app.click("review").await;
    app.click("start").await;
    app.until("push").await;
    assert_eq!(fixture.backported(), ["Add b", "Change a", "Add c"]);
    app.click("push").await;
    app.click("create-request").await;
    let url = app.cx.opened_url().unwrap();
    assert!(url.contains("/compare/release..."), "{url}");
}

#[gpui_kit::test]
async fn quitting_while_a_backport_starts_undoes_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    for in_repository in [false, true] {
        let fixture = Fixture::new(false);
        if in_repository {
            work_in_repository(&fixture);
        }
        let mut app = fixture.open(cx).await;
        app.choose("target", "release").await;
        app.click("review").await;
        app.until("start").await;
        let quit = if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" };
        app.update(|window, cx| {
            window.click("start", cx);
            window.press(quit, cx);
        });
        app.until("start").await;
        assert!(!app.exists("new-backport"));
        assert_eq!(fixture.git("branch --list backport/*"), "");
        assert_eq!(fixture.git("branch --show-current"), "feature");
        assert_eq!(fixture.git("worktree list").lines().count(), 1);
    }
}

/// The worktree of an interrupted backport.
fn add_leftover(fixture: &Fixture) -> PathBuf {
    let [source, reference, target] = ["feature", "main", "release"].map(BranchRef::local);
    let repo = Repo::open(&fixture.repo()).unwrap();
    let commits = repo.commits_to_backport(&source, &reference, &target).unwrap().commits;
    let session = BackportSession::start(BackportPlan {
        repository: fixture.repo(),
        workspace: Workspace::Worktree,
        worktree_root: fixture.dir.path().join("worktrees"),
        source,
        target,
        branch: "old".into(),
        commits,
        note_origin: false,
        overwrite: false,
    });
    drop(session.unwrap());
    fixture.worktree()
}

#[gpui_kit::test]
async fn a_leftover_worktree_is_removed_in_the_background(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let path = add_leftover(&fixture);
    let mut app = fixture.open(cx).await;
    app.click(("remove-leftover", 0usize)).await;
    app.press("tab");
    app.update(|window, cx| {
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("removing").is_some());
        assert!(path.exists(), "removed on the UI thread");
    });
    app.until("source").await;
    assert!(!path.exists());
    assert!(!app.exists("removing"));
    assert_eq!(fixture.git("worktree list").lines().count(), 1);
}

#[gpui_kit::test]
async fn quitting_waits_until_a_leftover_is_removed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let path = add_leftover(&fixture);
    let mut app = fixture.open(cx).await;
    app.click(("remove-leftover", 0usize)).await;
    app.press("tab");
    // Not `update`, which would let the removal finish.
    app.cx
        .update_window(app.window, |_, window, cx| window.press("enter", cx))
        .unwrap();
    assert!(!VisualTestContext::from_window(app.window, app.cx).simulate_close());
    app.cx.run_until_parked();
    app.until("source").await;
    assert!(!path.exists());
}

#[gpui_kit::test]
async fn a_slow_start_is_shown_and_shortcuts_keep_working(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;
    // Starting from the name field, whose focus is lost with the screen.
    app.click("branch-name").await;
    let command = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    let press = |app: &mut Driver, key: String| {
        app.cx
            .update_window(app.window, |_, window, cx| window.press(&key, cx))
            .unwrap();
    };
    press(&mut app, format!("{command}-enter"));
    // One task at a time, to look at the screen in between.
    while !app
        .cx
        .update_window(app.window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("starting").is_some()
        })
        .unwrap()
    {
        assert!(app.cx.executor().tick(), "it was never shown");
    }
    press(&mut app, format!("{command}-q"));
    app.cx.run_until_parked();
    app.until("start").await;
    assert_eq!(fixture.git("branch --list backport/*"), "");
}

#[gpui_kit::test]
async fn cleaning_up_after_an_abort_is_shown(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.until("resolve").await;
    app.click("abort").await;
    app.press("tab");
    app.update(|window, cx| {
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("leaving").is_some());
    });
    app.until("discard-branch").await;
    assert!(!app.exists("leaving"));
}

/// Acts without letting background tasks run, unlike [`Driver::update`].
fn at_once<R>(app: &mut Driver, act: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> R) -> R {
    app.cx
        .update_window(app.window, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        })
        .unwrap()
}

/// Runs background tasks one at a time until `done`.
fn run_until(app: &mut Driver, mut done: impl FnMut(&mut Driver) -> bool) {
    while !done(app) {
        assert!(app.cx.executor().tick(), "it never happened");
    }
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
async fn the_title_bars_close_button_waits_for_a_removal(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    add_leftover(&fixture);
    let mut app = fixture.open(cx).await;
    let decorations = Decorations::Client {
        tiling: Default::default(),
    };
    app.cx.simulate_window_decorations_change(app.window, decorations);
    app.click(("remove-leftover", 0usize)).await;
    app.press("tab");
    at_once(&mut app, |window, cx| window.press("enter", cx));
    // The dialog fades out in real time.
    std::thread::sleep(Duration::from_millis(400));
    at_once(&mut app, |window, cx| window.click("close", cx));
    let open = app.cx.update_window(app.window, |_, _, _| ());
    assert!(open.is_ok(), "closed during the removal");
    app.cx.run_until_parked();
    app.until("source").await;
}

#[gpui_kit::test]
async fn a_reload_does_not_hide_that_a_removal_failed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let path = add_leftover(&fixture);
    let mut app = fixture.open(cx).await;
    app.until(("remove-leftover", 0usize)).await;
    at_once(&mut app, |window, cx| window.press("f5", cx));
    at_once(&mut app, |window, cx| window.click(("remove-leftover", 0usize), cx));
    at_once(&mut app, |window, cx| window.press("tab", cx));
    // Another window starts to use the worktree, so it cannot be removed.
    let lock = fs::File::open(format!("{}.lock", path.display())).unwrap();
    lock.lock().unwrap();
    at_once(&mut app, |window, cx| window.press("enter", cx));
    app.cx.run_until_parked();
    assert!(app.exists("home-error"));
}

#[gpui_kit::test]
async fn quitting_reports_a_checkout_that_could_not_be_restored(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    work_in_repository(&fixture);
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;
    app.until("start").await;
    let command = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    at_once(&mut app, |window, cx| window.click("start", cx));
    run_until(&mut app, |app| {
        at_once(app, |window, _| window.try_find("starting").is_some())
    });
    at_once(&mut app, |window, cx| window.press(&format!("{command}-q"), cx));
    run_until(&mut app, |_| fixture.git("branch --show-current") == BACKPORT);
    // In the way of switching back, as `feature` has this file.
    fs::write(fixture.repo().join("c.txt"), "mine\n").unwrap();
    app.cx.run_until_parked();
    app.until("start-error").await;
}

#[gpui_kit::test]
async fn quitting_during_the_checks_does_not_start(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    work_in_repository(&fixture);
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.click("review").await;
    app.until("start").await;
    let switches = fixture.git("reflog");
    let command = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    app.update(|window, cx| {
        window.click("start", cx);
        window.press(&format!("{command}-q"), cx);
    });
    app.until("start").await;
    assert_eq!(fixture.git("reflog"), switches);
}

#[gpui_kit::test]
async fn aborting_during_a_step_says_that_it_waits_for_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.until("skip").await;
    at_once(&mut app, |window, cx| window.click("skip", cx));
    at_once(&mut app, |window, cx| window.click("abort", cx));
    at_once(&mut app, |window, cx| window.press("tab", cx));
    at_once(&mut app, |window, cx| window.press("enter", cx));
    assert!(at_once(&mut app, |window, _| window
        .try_find("waiting-for-step")
        .is_some()));
    app.cx.run_until_parked();
    app.until("discard-branch").await;
}

#[gpui_kit::test]
async fn another_repository_can_be_chosen_while_one_is_opening(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let other = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.until("source").await;
    let command = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    app.press(&format!("{command}-o"));
    app.cx.simulate_path_prompt_response(|_| Some(vec![other.repo()]));
    run_until(&mut app, |app| {
        at_once(app, |window, _| window.try_find("opening").is_some())
    });
    at_once(&mut app, |window, _| {
        for id in ["settings", "change-repository"] {
            assert!(window.try_find(id).is_some(), "{id}");
        }
    });
    app.until("source").await;
}

#[gpui_kit::test]
async fn the_workspace_folder_can_be_opened(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.click("settings").await;
    let folder = fixture.dir.path().join("worktrees");
    assert!(!folder.exists());
    app.click("open-workspace").await;
    // Created, so that there is something to show before the first backport.
    assert!(folder.is_dir());
    assert_eq!(app.cx.opened_path(), Some(folder));
}

#[gpui_kit::test]
async fn the_default_folder_is_checked_in_the_background(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let folder = fixture.dir.path().join("later");
    fixture.set(|settings| settings.default_repository = Some(folder.clone()));
    let mut app = fixture.open_at(None, cx).await;
    app.settled().await;
    at_once(&mut app, |window, cx| window.click("settings", cx));
    at_once(&mut app, |window, _| {
        assert!(window.try_find("default-repository").is_some());
        assert!(window.try_find("missing-folder").is_none(), "checked on the UI thread");
    });
    app.until("missing-folder").await;

    // Notices a folder that is created while the settings are open.
    app.update(|window, _| window.activate_window());
    VisualTestContext::from_window(app.window, app.cx).deactivate_window();
    fs::create_dir(&folder).unwrap();
    app.update(|window, _| window.activate_window());
    assert!(!app.exists("missing-folder"));

    app.click("default-repository").await;
    app.press("end");
    app.update(|window, cx| window.input("-x", cx));
    app.until("missing-folder").await;
    app.click("browse").await;
    app.cx.simulate_path_prompt_response(|_| Some(vec![folder]));
    app.cx.run_until_parked();
    assert!(!app.exists("missing-folder"));
}

#[gpui_kit::test]
async fn changes_from_another_window_are_kept(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.click("settings").await;
    let mut other = fixture.settings();
    other.workspace = Workspace::Repository;
    other.remember_repository(Path::new("/work/other"));
    other.save(&fixture.dir.path().join("settings.toml")).unwrap();
    app.click("default-note-origin").await;

    let settings = fixture.settings();
    assert!(!settings.note_origin);
    assert_eq!(settings.workspace, Workspace::Repository);
    assert_eq!(settings.recent_repositories, other.recent_repositories);
}

#[gpui_kit::test]
async fn a_changed_selection_is_not_reviewed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let mut app = fixture.open(cx).await;
    app.choose("target", "release").await;
    app.until("review").await;
    // In one go, so that the commits have not been read yet.
    app.update(|window, cx| {
        window.click("review", cx);
        window.click("reference", cx);
        window.render_frame(cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    app.until("review").await;
    assert!(!app.exists("start"));

    // The new selection can be reviewed.
    app.choose("reference", "main").await;
    app.click("review").await;
    app.until("start").await;
}

#[gpui_kit::test]
async fn the_version_of_a_submodule_can_be_chosen(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(false);
    let other = Fixture::new(false);
    let versions = ["main", "feature~1", "feature"].map(|v| other.git(&format!("rev-parse {v}")));
    let set = |version: &str| {
        fixture.git(&format!("update-index --add --cacheinfo 160000,{version},sub"));
        fixture.git("commit -q -m Submodule");
    };
    fs::create_dir(fixture.repo().join("sub")).unwrap();
    let url = other.repo().display().to_string();
    let modules = format!("[submodule \"sub\"]\n\tpath = sub\n\turl = {url}\n");
    fs::write(fixture.repo().join(".gitmodules"), modules).unwrap();
    fixture.git("add .gitmodules");
    set(&versions[0]);
    fixture.git("branch -f main feature");
    fixture.git("branch -f release feature");
    fixture.git("switch -q release");
    set(&versions[1]);
    fixture.git("switch -q feature");
    set(&versions[2]);

    let mut app = fixture.open(cx).await;
    app.start().await;
    app.click("resolve").await;
    app.click("continue").await;
    app.until("step-error").await;
    app.click(("submodule-commit", 0usize)).await;
    app.until("continue").await;
    assert!(!app.exists("step-error"));
    app.click("continue").await;
    app.until("new-backport").await;
    assert_eq!(fixture.git(&format!("rev-parse {BACKPORT}:sub")), versions[2]);
}

#[gpui_kit::test]
async fn aborting_after_a_commit_in_a_terminal_offers_to_delete_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(true);
    fixture.git("branch -f main feature~2");
    let mut app = fixture.open(cx).await;
    app.start().await;
    app.until("resolve").await;
    let worktree = fixture.worktree();
    fs::write(worktree.join("a.txt"), "both\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "By hand"]);

    // Skipping would throw the commit away.
    app.click("skip").await;
    app.until("step-error").await;
    assert_eq!(fixture.backported(), ["By hand"]);

    app.click("abort").await;
    app.press("tab");
    app.press("enter");
    app.click("discard-branch").await;
    assert_eq!(fixture.git("branch --list backport/*"), "");
}
