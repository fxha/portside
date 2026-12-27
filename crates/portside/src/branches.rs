//! The branches in a dropdown: local ones first, with a search that suits long names.

use std::ops::Range;

use gpui_kit::component::searchable_list::{SearchableListDelegate, SearchableListItem};
use gpui_kit::component::{IndexPath, Size, StyleSized as _};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, SharedString, Task, Window};
use portside_core::{BranchInfo, BranchKind, BranchRef};

use crate::branch_name::BranchName;
use crate::ui;

#[derive(Debug, Clone)]
pub struct BranchItem {
    reference: BranchRef,
    name: String,
    short_name: String,
}

impl BranchItem {
    fn rank(&self, query: &str) -> Rank {
        let names = [&self.name, &self.short_name].map(|name| name.to_lowercase());
        if names.iter().any(|name| name == query) {
            Rank::Exact
        } else if names.iter().any(|name| name.starts_with(query)) {
            Rank::Start
        } else {
            Rank::Part
        }
    }
}

/// How well a branch fits what was typed, the best first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Exact,
    Start,
    Part,
}

impl SearchableListItem for BranchItem {
    type Value = BranchRef;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(BranchName::new("branch", self.title()).into_any_element())
    }

    fn render(&self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.render_highlighted("", window, cx)
    }

    fn render_highlighted(&self, query: &str, _: &mut Window, cx: &mut App) -> impl IntoElement {
        ui::branch("branch", self.title(), cx).matches(match_ranges(&self.name, query))
    }

    fn value(&self) -> &BranchRef {
        &self.reference
    }

    /// Every word has to occur, in any order.
    fn matches(&self, query: &str) -> bool {
        let name = self.name.to_lowercase();
        query.to_lowercase().split_whitespace().all(|word| name.contains(word))
    }
}

/// The parts of `name` that match a word of `query`, sorted and without overlaps.
fn match_ranges(name: &str, query: &str) -> Vec<Range<usize>> {
    // Unlike `to_lowercase`, this keeps every character at its position.
    let (name, query) = (name.to_ascii_lowercase(), query.to_ascii_lowercase());
    let mut found: Vec<_> = query
        .split_whitespace()
        .flat_map(|word| name.match_indices(word).map(|(start, word)| start..start + word.len()))
        .collect();
    found.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in found {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

struct Section {
    kind: BranchKind,
    branches: Vec<BranchItem>,
    /// Indices of the branches that are shown, in their order.
    shown: Vec<usize>,
}

impl Section {
    fn new(kind: BranchKind, branches: &[BranchInfo]) -> Self {
        let branches: Vec<_> = branches
            .iter()
            .filter(|branch| branch.reference.kind() == kind)
            .map(|branch| BranchItem {
                reference: branch.reference.clone(),
                name: branch.name.clone(),
                short_name: branch.short_name.clone(),
            })
            .collect();
        Self {
            kind,
            shown: (0..branches.len()).collect(),
            branches,
        }
    }

    fn search(&mut self, query: &str) {
        self.shown = (0..self.branches.len())
            .filter(|ix| self.branches[*ix].matches(query))
            .collect();
        if !query.is_empty() {
            // Equally good matches keep their order.
            self.shown.sort_by_cached_key(|ix| self.branches[*ix].rank(query));
        }
    }
}

/// Keeps the order of the branches it is created from within each section.
pub struct BranchList {
    sections: [Section; 2],
    size: Size,
}

impl BranchList {
    /// `size` is the one of the select, so that the headings line up with the names.
    pub fn new(branches: &[BranchInfo], size: Size) -> Self {
        Self {
            sections: [BranchKind::Local, BranchKind::Remote].map(|kind| Section::new(kind, branches)),
            size,
        }
    }

    fn search(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        for section in &mut self.sections {
            section.search(&query);
        }
        // Enter chooses the first branch, which has to be the one whose whole name was typed.
        self.sections.sort_by_key(|section| {
            let first = section.shown.first().map(|ix| &section.branches[*ix]);
            let exact = first.is_some_and(|branch| branch.rank(&query) == Rank::Exact);
            (!exact, section.kind == BranchKind::Remote)
        });
    }
}

impl SearchableListDelegate for BranchList {
    type Item = BranchItem;

    fn sections_count(&self, _: &App) -> usize {
        self.sections.len()
    }

    fn items_count(&self, section: usize) -> usize {
        self.sections.get(section).map_or(0, |section| section.shown.len())
    }

    fn item(&self, ix: IndexPath) -> Option<&BranchItem> {
        let section = self.sections.get(ix.section)?;
        section.branches.get(*section.shown.get(ix.row)?)
    }

    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        BranchItem: SearchableListItem<Value = V>,
        V: PartialEq,
    {
        self.sections.iter().enumerate().find_map(|(ix, section)| {
            let row = section
                .shown
                .iter()
                .position(|shown| section.branches[*shown].value() == value)?;
            Some(IndexPath::new(row).section(ix))
        })
    }

    fn perform_search(&mut self, query: &str, _: &mut Window, _: &mut App) -> Task<()> {
        self.search(query);
        Task::ready(())
    }

    fn render_section_header(&self, section: usize, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let title = match self.sections.get(section)?.kind {
            BranchKind::Local => "Local",
            BranchKind::Remote => "Remote",
        };
        Some(ui::hint(title, cx).py_1().list_px(self.size).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(name: &str) -> BranchRef {
        if name.starts_with("origin/") {
            BranchRef::remote(name)
        } else {
            BranchRef::local(name)
        }
    }

    /// Names with a slash after `origin` are remote branches.
    fn list(names: &[&str]) -> BranchList {
        let branches: Vec<_> = names
            .iter()
            .map(|name| {
                let short = name.strip_prefix("origin/");
                BranchInfo {
                    name: (*name).to_owned(),
                    short_name: short.unwrap_or(name).to_owned(),
                    reference: reference(name),
                    updated: 0,
                }
            })
            .collect();
        BranchList::new(&branches, Size::Medium)
    }

    fn shown(list: &BranchList, section: usize) -> Vec<&str> {
        (0..list.items_count(section))
            .map(|row| list.item(IndexPath::new(row).section(section)).unwrap().name.as_str())
            .collect()
    }

    #[test]
    fn local_branches_are_separate_and_keep_their_order() {
        let mut list = list(&["origin/b", "b", "origin/a", "a"]);
        assert_eq!(shown(&list, 0), ["b", "a"]);
        assert_eq!(shown(&list, 1), ["origin/b", "origin/a"]);
        list.search("a");
        list.search("");
        assert_eq!(shown(&list, 0), ["b", "a"]);
    }

    #[test]
    fn every_word_has_to_occur() {
        let mut list = list(&["feature/PROJ-1-Payment-retries", "payment", "retries"]);
        list.search("  RETR pay ");
        assert_eq!(shown(&list, 0), ["feature/PROJ-1-Payment-retries"]);
        list.search("remote");
        assert!(shown(&list, 0).is_empty());
    }

    #[test]
    fn the_best_matches_come_first() {
        let names = [
            "backport/to-release",
            "release/2",
            "release/1",
            "fix-release",
            "release",
            "origin/old-release",
            "origin/release",
        ];
        let mut list = list(&names);
        list.search("Release");
        assert_eq!(
            shown(&list, 0),
            [
                "release",
                "release/2",
                "release/1",
                "backport/to-release",
                "fix-release"
            ]
        );
        assert_eq!(shown(&list, 1), ["origin/release", "origin/old-release"]);
    }

    #[test]
    fn a_section_with_the_exact_name_comes_first() {
        let mut list = list(&["backport/to-old", "old-x", "both", "origin/old", "origin/both"]);
        list.search("ol");
        assert_eq!(shown(&list, 0), ["old-x", "backport/to-old"]);
        list.search("Old");
        assert_eq!(shown(&list, 0), ["origin/old"]);
        assert_eq!(shown(&list, 1), ["old-x", "backport/to-old"]);
        list.search("both");
        assert_eq!(shown(&list, 0), ["both"]);
        list.search("origin/both");
        assert_eq!(shown(&list, 0), ["origin/both"]);
        list.search("");
        assert_eq!(shown(&list, 0), ["backport/to-old", "old-x", "both"]);
    }

    #[test]
    fn positions_belong_to_what_is_shown() {
        let mut list = list(&["a", "b", "origin/a", "origin/b"]);
        let position = |list: &BranchList, name: &str| list.position(&reference(name));
        assert_eq!(position(&list, "origin/b"), Some(IndexPath::new(1).section(1)));
        list.search("b");
        assert_eq!(position(&list, "origin/b"), Some(IndexPath::new(0).section(1)));
        assert_eq!(position(&list, "a"), None);
    }

    #[test]
    fn matches_are_marked_once() {
        assert_eq!(match_ranges("fix/Payment-pay", "pay aym"), [4..8, 12..15]);
        assert_eq!(match_ranges("größe/Pay-pay", "pay"), [8..11, 12..15]);
        assert!(match_ranges("main", "").is_empty());
        // Finds more than it marks, but never splits a character.
        assert_eq!(match_ranges("ÄÖ/a-a", "äö a"), [5..6, 7..8]);
    }
}
