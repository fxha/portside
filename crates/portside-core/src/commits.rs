use std::borrow::Cow;
use std::collections::HashSet;

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use git2::{Commit, Oid, Sort};

use crate::error::During;
use crate::{BranchRef, Repo, Result};

/// Comparing patches reads every changed file, so very long histories are cut off.
const MAX_COMPARED_COMMITS: usize = 2_000;
const ORIGIN_NOTE: &str = "(cherry picked from commit ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub id: Oid,
    pub short_id: String,
    pub subject: String,
    pub author: String,
    /// Author time in seconds since the epoch.
    pub time: i64,
    /// The author's offset from UTC in minutes.
    pub utc_offset: i32,
    /// The target already contains the same change.
    pub on_target: bool,
}

/// Why there is nothing to backport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyReason {
    SameBranch,
    /// The reference already contains every commit of the source.
    AlreadyMerged,
    OnlyMergeCommits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitList {
    /// Oldest first, the order in which they are applied.
    pub commits: Vec<CommitInfo>,
    pub merge_commits: usize,
}

impl CommitList {
    pub fn empty_reason(&self, source: &BranchRef, reference: &BranchRef) -> Option<EmptyReason> {
        if !self.commits.is_empty() {
            None
        } else if source == reference {
            Some(EmptyReason::SameBranch)
        } else if self.merge_commits > 0 {
            Some(EmptyReason::OnlyMergeCommits)
        } else {
            Some(EmptyReason::AlreadyMerged)
        }
    }
}

impl Repo {
    /// The commits of `source` that `reference` does not contain, without merge commits.
    pub fn commits_to_backport(
        &self,
        source: &BranchRef,
        reference: &BranchRef,
        target: &BranchRef,
    ) -> Result<CommitList> {
        const ACTION: &str = "Reading the commits";
        let source = self.tip_id(source)?;
        let reference = self.tip_id(reference)?;
        let target = self.tip_id(target)?;

        let mut walk = self.git.revwalk().during(ACTION)?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::REVERSE).during(ACTION)?;
        walk.push(source).during(ACTION)?;
        walk.hide(reference).during(ACTION)?;

        let mut found = Vec::new();
        let mut merge_commits = 0;
        for id in walk {
            let commit = self.git.find_commit(id.during(ACTION)?).during(ACTION)?;
            if commit.parent_count() > 1 {
                merge_commits += 1;
            } else {
                found.push(commit);
            }
        }

        let on_target = if found.is_empty() {
            OnTarget::default()
        } else {
            self.changes_on_target(source, target)?
        };
        let commits = found
            .iter()
            .map(|commit| {
                let already_there = on_target.origins.contains(&commit.id().to_string())
                    || self.git.graph_descendant_of(target, commit.id()) == Ok(true)
                    || commit.id() == target
                    || (!on_target.patches.is_empty()
                        && self
                            .patch_id(commit)
                            .is_some_and(|patch| on_target.patches.contains(&patch)));
                describe(commit, already_there)
            })
            .collect();
        Ok(CommitList { commits, merge_commits })
    }

    /// Fingerprints of the changes only the target has.
    fn changes_on_target(&self, source: Oid, target: Oid) -> Result<OnTarget> {
        const ACTION: &str = "Comparing with the target";
        let mut walk = self.git.revwalk().during(ACTION)?;
        walk.push(target).during(ACTION)?;
        walk.hide(source).during(ACTION)?;
        let mut result = OnTarget::default();
        for id in walk.take(MAX_COMPARED_COMMITS) {
            let commit = self.git.find_commit(id.during(ACTION)?).during(ACTION)?;
            if commit.parent_count() > 1 {
                continue;
            }
            result.patches.extend(self.patch_id(&commit));
            let message = String::from_utf8_lossy(commit.message_raw_bytes());
            result.origins.extend(
                message
                    .lines()
                    .filter_map(|line| line.strip_prefix(ORIGIN_NOTE)?.strip_suffix(')'))
                    .map(str::to_owned),
            );
        }
        Ok(result)
    }

    /// Identifies a change independently of the commit it is in. Empty commits have none.
    fn patch_id(&self, commit: &Commit<'_>) -> Option<Oid> {
        let tree = commit.tree().ok()?;
        let parent = commit.parent(0).ok().and_then(|parent| parent.tree().ok());
        let diff = self.git.diff_tree_to_tree(parent.as_ref(), Some(&tree), None).ok()?;
        if diff.deltas().len() == 0 {
            return None;
        }
        diff.patchid(None).ok()
    }
}

#[derive(Default)]
struct OnTarget {
    patches: HashSet<Oid>,
    /// Commits named by a "(cherry picked from commit …)" line.
    origins: HashSet<String>,
}

/// Decodes text from `commit`, which is not UTF-8 in some old repositories.
pub(crate) fn decode(commit: &Commit<'_>, text: &[u8]) -> String {
    let named = commit.message_encoding().ok().flatten();
    let named = named.and_then(|name| Encoding::for_label(name.as_bytes()));
    // Without a correct label, the most common old encoding is the best guess.
    // It has a character for every byte, so nothing gets lost.
    named
        .into_iter()
        .chain([UTF_8, WINDOWS_1252])
        .find_map(|encoding| encoding.decode_without_bom_handling_and_without_replacement(text))
        .map_or_else(|| String::from_utf8_lossy(text).into_owned(), Cow::into_owned)
}

fn describe(commit: &Commit<'_>, on_target: bool) -> CommitInfo {
    let id = commit.id();
    let author = commit.author();
    CommitInfo {
        id,
        short_id: id.to_string()[..7].to_owned(),
        subject: commit
            .summary_bytes()
            .map(|summary| decode(commit, summary))
            .unwrap_or_default(),
        author: decode(commit, author.name_bytes()),
        time: author.when().seconds(),
        utc_offset: author.when().offset_minutes(),
        on_target,
    }
}

/// Appends the note `git cherry-pick -x` adds.
pub(crate) fn with_origin_note(message: &str, id: Oid) -> String {
    let message = message.trim_end();
    let last_paragraph = message.rsplit_once("\n\n").map(|(_, last)| last);
    // A note directly follows existing trailers. The subject is not one of
    // them, even though "fix: something" looks like it.
    let follows_trailers = last_paragraph.is_some_and(|paragraph| {
        paragraph.lines().all(|line| {
            line.starts_with(ORIGIN_NOTE)
                || line.split_once(": ").is_some_and(|(key, _)| {
                    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
        })
    });
    let separator = if follows_trailers { "\n" } else { "\n\n" };
    format!("{message}{separator}{ORIGIN_NOTE}{id})\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(message: &str) -> String {
        let id = Oid::from_str("0123456789abcdef0123456789abcdef01234567").unwrap();
        with_origin_note(message, id).replace(&id.to_string(), "ID")
    }

    #[test]
    fn the_origin_note_gets_its_own_paragraph() {
        assert_eq!(
            note("fix: subject\n"),
            "fix: subject\n\n(cherry picked from commit ID)\n"
        );
        assert_eq!(
            note("Subject\n\nBody text."),
            "Subject\n\nBody text.\n\n(cherry picked from commit ID)\n"
        );
    }

    #[test]
    fn the_origin_note_joins_existing_trailers() {
        assert_eq!(
            note("Subject\n\nSigned-off-by: A <a@example.com>\n"),
            "Subject\n\nSigned-off-by: A <a@example.com>\n(cherry picked from commit ID)\n"
        );
    }
}
