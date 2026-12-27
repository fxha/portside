//! Pushing to local remotes whose hooks answer like real servers.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use common::*;
use portside_core::*;

/// Adds an empty remote that has `release`.
fn add_remote(f: &Fixture, name: &str) -> PathBuf {
    let path = f.dir.path().join(format!("{name}.git"));
    f.git(&format!("init -q --bare {}", path.display()));
    f.git(&format!("remote add {name} {}", path.display()));
    f.git(&format!("push -q {name} release"));
    path
}

fn hook(remote: &std::path::Path, name: &str, script: &str) {
    let path = remote.join("hooks").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn backported() -> Fixture {
    let f = Fixture::new();
    f.write("b.txt", "b\n");
    f.commit("Add b");
    finish(&mut f.start());
    f
}

fn branches(remote: &std::path::Path) -> String {
    git_in(remote, &["branch", "--format=%(refname:short)"])
}

#[test]
fn only_the_backport_branch_is_pushed_and_tracked() {
    let f = backported();
    let remote = add_remote(&f, "origin");
    hook(
        &remote,
        "post-receive",
        "echo \"Create a pull request for 'x' on GitHub by visiting:\"
         echo '     https://git.example/o/r/pull/new/x'",
    );
    // Would push every branch if Portside relied on it.
    f.git("config push.default matching");

    let link = f.open().push("origin", BACKPORT, &local("release")).unwrap();

    assert_eq!(
        link,
        Some(RequestLink {
            url: format!("https://git.example/o/r/compare/release...{BACKPORT}?quick_pull=1"),
            kind: RequestKind::Pull,
        })
    );
    assert_eq!(branches(&remote), format!("{BACKPORT}\nrelease"));
    let tips =
        [BACKPORT.to_owned(), format!("{BACKPORT}@{{upstream}}")].map(|name| git_in(&f.repo(), &["rev-parse", &name]));
    assert_eq!(tips[0], tips[1]);

    // Again, with nothing to do and therefore no answer
    assert_eq!(f.open().push("origin", BACKPORT, &local("release")).unwrap(), None);
}

#[test]
fn a_different_branch_on_the_remote_is_never_replaced() {
    let f = backported();
    let remote = add_remote(&f, "origin");
    f.git("commit -q --allow-empty -m Other");
    f.git(&format!("push -q origin feature:refs/heads/{BACKPORT}"));
    let before = git_in(&remote, &["for-each-ref"]);
    let error = f.open().push("origin", BACKPORT, &local("release")).unwrap_err();
    assert!(matches!(&error, Error::PushRejected { .. }), "{error}");
    assert!(error.hint().is_some());
    assert_eq!(git_in(&remote, &["for-each-ref"]), before);
}

#[test]
fn the_reason_of_a_failure_is_reported() {
    let f = backported();
    let remote = add_remote(&f, "origin");
    hook(&remote, "pre-receive", "echo 'Not on a Friday'; exit 1");
    let error = f.open().push("origin", BACKPORT, &local("release")).unwrap_err();
    assert!(error.to_string().contains("\nNot on a Friday\n"), "{error}");
    assert_eq!(branches(&remote), "release");

    // The developer's own hook
    hook(&f.repo().join(".git"), "pre-push", "echo 'Tests failed' >&2; exit 1");
    let error = f.open().push("origin", BACKPORT, &local("release")).unwrap_err();
    assert!(error.to_string().ends_with("\nTests failed"), "{error}");

    f.git("remote set-url origin /nonexistent");
    assert!(f.open().push("origin", BACKPORT, &local("release")).is_err());
}

#[test]
fn a_fork_keeps_the_link_of_the_server() {
    let f = backported();
    add_remote(&f, "upstream");
    let fork = add_remote(&f, "fork");
    let page = "https://git.example/me/r/pull/new/x";
    hook(&fork, "post-receive", &format!("echo '  {page}'"));
    let link = f.open().push("fork", BACKPORT, &remote("upstream/release")).unwrap();
    assert_eq!(link.unwrap().url, page);
}

#[test]
fn the_target_has_the_name_it_has_on_the_remote() {
    let f = backported();
    let server = add_remote(&f, "origin");
    hook(&server, "post-receive", "echo '  https://git.example/o/r/pull/new/x'");
    f.git("branch -q --track local-name origin/release");
    for (n, target) in [remote("origin/release"), local("local-name")].iter().enumerate() {
        let branch = format!("{BACKPORT}-{n}");
        f.git(&format!("branch {branch} {BACKPORT}"));
        let link = f.open().push("origin", &branch, target).unwrap().unwrap();
        assert!(link.url.contains("/compare/release..."), "{link:?}");
    }
}

#[test]
fn the_remote_follows_the_configuration_and_the_target() {
    let f = Fixture::new();
    let push_remote = |target| f.open().push_remote(&target);
    assert_eq!(push_remote(local("release")), None);
    add_remote(&f, "one");
    assert_eq!(push_remote(local("release")).as_deref(), Some("one"));
    add_remote(&f, "two");
    assert_eq!(push_remote(local("release")), None);
    assert_eq!(push_remote(remote("two/release")).as_deref(), Some("two"));
    add_remote(&f, "origin");
    assert_eq!(push_remote(local("release")).as_deref(), Some("origin"));
    assert_eq!(push_remote(remote("two/release")).as_deref(), Some("two"));
    f.git("branch -q --set-upstream-to=two/release release");
    assert_eq!(push_remote(local("release")).as_deref(), Some("two"));
    f.git("config remote.pushDefault one");
    assert_eq!(push_remote(local("release")).as_deref(), Some("one"));
    f.git("config remote.pushDefault gone");
    assert_eq!(push_remote(local("release")).as_deref(), Some("two"));
}

#[test]
fn a_local_branch_named_like_a_remote_one_does_not_decide_about_the_push() {
    let f = backported();
    let page = "echo '  https://git.example/o/r/pull/new/x'";
    for name in ["origin", "other"] {
        hook(&add_remote(&f, name), "post-receive", page);
    }
    f.git("branch -q --no-track other/release main");
    assert_eq!(f.open().push_remote(&remote("other/release")).as_deref(), Some("other"));
    assert_eq!(f.open().push_remote(&local("other/release")).as_deref(), Some("origin"));
    let link = f.open().push("other", BACKPORT, &remote("other/release")).unwrap();
    assert!(link.unwrap().url.contains("/compare/release..."));
}
