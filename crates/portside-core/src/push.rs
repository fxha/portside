//! Pushing the backport branch with the installed `git`, which logs in the way
//! the developer has set it up.

use std::io::ErrorKind;
use std::process::{Command, Stdio};

use git2::BranchType;

use crate::{BranchKind, BranchRef, Error, Repo, Result};

/// A flag of the Windows function that starts programs.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Pull,
    /// What GitLab calls it.
    Merge,
}

/// The web page that creates a pull request, or shows the existing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestLink {
    pub url: String,
    pub kind: RequestKind,
}

impl Repo {
    /// Where a backport to `target` is pushed to. None without a suitable remote.
    pub fn push_remote(&self, target: &BranchRef) -> Option<String> {
        let remotes = self.git.remotes().ok()?;
        let remotes: Vec<_> = remotes.iter().flatten().collect();
        let known = |name: &String| remotes.contains(&name.as_str());
        let config = self.git.config().ok();
        config
            .and_then(|config| config.get_string("remote.pushDefault").ok())
            .filter(known)
            .or_else(|| self.on_remote(target).0.filter(known))
            .or_else(|| Some("origin".to_owned()).filter(known))
            .or_else(|| match remotes[..] {
                [only] => Some(only.to_owned()),
                _ => None,
            })
    }

    /// Pushes `branch` and finds the page for a pull request to `target`.
    /// Never replaces a different branch on the remote.
    pub fn push(&self, remote: &str, branch: &str, target: &BranchRef) -> Result<Option<RequestLink>> {
        let mut git = Command::new("git");
        // Without it, a console window flashes up.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut git, CREATE_NO_WINDOW);
        let output = git
            .arg("-C")
            .arg(self.path())
            .args(["push", "--set-upstream", "--", remote])
            .arg(format!("refs/heads/{branch}:refs/heads/{branch}"))
            // Nobody would see a question in the terminal. Dialogs still work.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("SSH_ASKPASS_REQUIRE", "force")
            // Messages are shown and searched in English.
            .env("LC_ALL", "C.UTF-8")
            .env("LANGUAGE", "en")
            .stdin(Stdio::null())
            .output()
            .map_err(|source| match source.kind() {
                ErrorKind::NotFound => Error::GitMissing,
                _ => Error::Io {
                    action: "Starting git",
                    path: self.path().to_owned(),
                    source,
                },
            })?;
        let messages = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(failure(remote, branch, &messages));
        }

        let (target_remote, target) = self.on_remote(target);
        // In a fork, the page has to offer the branches of the other repository.
        let target = target_remote.is_none_or(|name| name == remote).then_some(target);
        let page = page_from_messages(&messages).or_else(|| {
            let remote = self.git.find_remote(remote).ok()?;
            let url = remote.pushurl().ok().flatten().or_else(|| remote.url().ok());
            page_from_address(url?, branch)
        });
        Ok(page.map(|page| request_link(&page, branch, target.as_deref())))
    }

    /// The remote that has `branch` and the name it has there.
    fn on_remote(&self, branch: &BranchRef) -> (Option<String>, String) {
        let short = |full: &str| {
            let remote = self.git.branch_remote_name(full).ok()?;
            let remote = remote.as_str().ok()?.to_owned();
            let name = full.strip_prefix(&format!("refs/remotes/{remote}/"))?;
            Some((Some(remote.clone()), name.to_owned()))
        };
        let full = match branch.kind() {
            BranchKind::Local => self
                .git
                .find_branch(branch.name(), BranchType::Local)
                .and_then(|local| local.upstream())
                .ok()
                .and_then(|upstream| upstream.get().name().ok().map(str::to_owned)),
            BranchKind::Remote => Some(branch.as_str().to_owned()),
        };
        full.and_then(|full| short(&full))
            .unwrap_or_else(|| (None, branch.name().to_owned()))
    }
}

/// The part of Git's messages that says what went wrong.
fn failure(remote: &str, branch: &str, messages: &str) -> Error {
    const MAX_LINES: usize = 6;
    if messages.contains("(non-fast-forward)") || messages.contains("(fetch first)") {
        return Error::PushRejected {
            remote: remote.to_owned(),
            branch: branch.to_owned(),
        };
    }
    let noise = [
        "hint:",
        "To ",
        "error: failed to push some refs",
        "Please make sure you have the correct access rights",
        "and the repository exists.",
    ];
    let lines: Vec<_> = messages
        .lines()
        .map(|line| line.strip_prefix("remote:").unwrap_or(line).trim())
        .filter(|line| !line.is_empty() && !noise.iter().any(|noise| line.starts_with(noise)))
        .collect();
    Error::Push {
        remote: remote.to_owned(),
        message: if lines.is_empty() {
            "git did not say why".to_owned()
        } else {
            lines[lines.len().saturating_sub(MAX_LINES)..].join("\n")
        },
    }
}

/// The page GitHub, GitLab, Gitea and others name in their reply to a push.
fn page_from_messages(messages: &str) -> Option<String> {
    messages
        .lines()
        .filter_map(|line| line.strip_prefix("remote:"))
        .flat_map(str::split_whitespace)
        .filter(|word| word.starts_with("https://") || word.starts_with("http://"))
        .find(|url| {
            ["/pull/", "/pulls/", "/pull-requests", "/merge_requests/", "/compare/"]
                .iter()
                .any(|part| url.contains(part))
        })
        .map(str::to_owned)
}

/// The same page, for remotes whose address gives away the server.
fn page_from_address(address: &str, branch: &str) -> Option<String> {
    let (host, path) = match address.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        // git@github.com:owner/repository.git
        None => address.split_once(':')?,
    };
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    let path = path.trim_matches('/').trim_end_matches(".git");
    let branch = encoded(branch);
    match host {
        "github.com" | "ssh.github.com" => Some(format!("https://github.com/{path}/pull/new/{branch}")),
        "gitlab.com" | "altssh.gitlab.com" => Some(format!(
            "https://gitlab.com/{path}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}"
        )),
        _ => None,
    }
}

/// Servers suggest their default branch as the target, so the real one is filled in.
fn request_link(page: &str, branch: &str, target: Option<&str>) -> RequestLink {
    let kind = if page.contains("/merge_requests/") {
        RequestKind::Merge
    } else {
        RequestKind::Pull
    };
    let github = page.split_once("/pull/new/");
    let gitlab = page.contains("/merge_requests/new") && !page.contains("target_branch");
    let url = match (target.map(encoded), github) {
        (Some(target), Some((repository, _))) => {
            let branch = encoded(branch);
            format!("{repository}/compare/{target}...{branch}?quick_pull=1")
        }
        (Some(target), None) if gitlab => {
            let separator = if page.contains('?') { '&' } else { '?' };
            format!("{page}{separator}merge_request%5Btarget_branch%5D={target}")
        }
        _ => page.to_owned(),
    };
    RequestLink { url, kind }
}

/// Percent-encodes a branch name. Slashes stay, as they are allowed everywhere here.
fn encoded(branch: &str) -> String {
    branch
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BRANCH: &str = "backport/a-to-b";

    fn link(messages: &str, target: Option<&str>) -> Option<RequestLink> {
        page_from_messages(messages).map(|page| request_link(&page, BRANCH, target))
    }

    fn pull(url: &str) -> Option<RequestLink> {
        let (url, kind) = (url.to_owned(), RequestKind::Pull);
        Some(RequestLink { url, kind })
    }

    fn merge(url: &str) -> Option<RequestLink> {
        let (url, kind) = (url.to_owned(), RequestKind::Merge);
        Some(RequestLink { url, kind })
    }

    #[test]
    fn github_compares_with_the_target() {
        let messages = "\
remote: \n\
remote: GitHub found 2 vulnerabilities, visit https://github.example/o/r/security/dependabot\n\
remote: Create a pull request for 'backport/a-to-b' on GitHub by visiting:        \n\
remote:      https://github.example/o/r/pull/new/backport/a-to-b        \n\
remote: \n\
To github.example:o/r.git\n * [new branch]      backport/a-to-b -> backport/a-to-b\n";
        assert_eq!(
            link(messages, Some("release/1")),
            pull("https://github.example/o/r/compare/release/1...backport/a-to-b?quick_pull=1")
        );
        assert_eq!(
            link(messages, None),
            pull("https://github.example/o/r/pull/new/backport/a-to-b")
        );
    }

    #[test]
    fn gitlab_gets_the_target_as_well() {
        for path in ["/-", ""] {
            let page = format!(
                "https://gitlab.example/g/p{path}/merge_requests/new?merge_request%5Bsource_branch%5D=backport%2Fa-to-b"
            );
            let messages = format!(
                "remote: \nremote: To create a merge request for backport/a-to-b, visit:\nremote:   {page}\nremote: \n"
            );
            assert_eq!(
                link(&messages, Some("release/1")),
                merge(&format!("{page}&merge_request%5Btarget_branch%5D=release/1"))
            );
            assert_eq!(link(&messages, None), merge(&page));
        }
        let existing = "https://gitlab.example/g/p/-/merge_requests/7";
        let messages = format!("remote: View merge request for x:\nremote:   {existing}\n");
        assert_eq!(link(&messages, Some("release/1")), merge(existing));
    }

    #[test]
    fn links_of_other_servers_stay_as_they_are() {
        for url in [
            "https://gitea.example/o/r/compare/main...backport/a-to-b",
            "http://gitea.example:3000/o/r/pulls/3",
            "https://bitbucket.org/o/r/pull-requests/new?source=backport/a-to-b&t=1",
        ] {
            let messages = format!("remote: Create a pull request:\nremote:   {url}\n");
            assert_eq!(link(&messages, Some("release/1")), pull(url));
        }
        for messages in [
            "",
            "remote: Welcome to https://git.example/help\n",
            "remote: file:///o/r/pull/new/x\n",
            // Not from the server
            "https://github.example/o/r/pull/new/x\n",
        ] {
            assert_eq!(link(messages, Some("release/1")), None);
        }
    }

    #[test]
    fn known_servers_need_no_message() {
        for address in [
            "git@github.com:o/r.git",
            "github.com:o/r",
            "ssh://git@ssh.github.com:443/o/r.git",
            "https://user:secret@github.com/o/r.git",
            "https://github.com/o/r/",
        ] {
            assert_eq!(
                page_from_address(address, "a#b").as_deref(),
                Some("https://github.com/o/r/pull/new/a%23b"),
                "{address}"
            );
        }
        assert_eq!(
            page_from_address("git@gitlab.com:group/sub/p.git", BRANCH).as_deref(),
            Some(
                "https://gitlab.com/group/sub/p/-/merge_requests/new?merge_request%5Bsource_branch%5D=backport/a-to-b"
            )
        );
        for address in [
            "/srv/git/github.com/r.git",
            "../r",
            "git@github.com.example:o/r.git",
            "https://git.example/o/r.git",
        ] {
            assert_eq!(page_from_address(address, BRANCH), None, "{address}");
        }
    }

    #[test]
    fn special_characters_are_encoded() {
        assert_eq!(encoded("fix/#1 & ü%"), "fix/%231%20%26%20%C3%BC%25");
        let page = "https://github.com/o/r/pull/new/x";
        assert_eq!(
            Some(request_link(page, "a&b", Some("v1+x"))),
            pull("https://github.com/o/r/compare/v1%2Bx...a%26b?quick_pull=1")
        );
    }

    #[test]
    fn failures_are_shortened_to_the_reason() {
        let message = |messages: &str| failure("origin", BRANCH, messages).to_string();
        assert_eq!(
            message(
                "git@github.com: Permission denied (publickey).\n\
                 fatal: Could not read from remote repository.\n\n\
                 Please make sure you have the correct access rights\n\
                 and the repository exists.\n"
            ),
            "Pushing to origin failed:\n\
             git@github.com: Permission denied (publickey).\n\
             fatal: Could not read from remote repository."
        );
        assert_eq!(
            message(
                "remote: error: GH006: Protected branch update failed        \n\
                 To github.com:o/r.git\n ! [remote rejected] x -> x (protected branch hook declined)\n\
                 error: failed to push some refs to 'github.com:o/r.git'\n"
            ),
            "Pushing to origin failed:\n\
             error: GH006: Protected branch update failed\n\
             ! [remote rejected] x -> x (protected branch hook declined)"
        );
        assert!(matches!(
            failure("origin", BRANCH, " ! [rejected] x -> x (fetch first)\n"),
            Error::PushRejected { .. }
        ));
    }
}
