//! Pieces shared by the screens.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, spinner::Spinner, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Div, ElementId, FontWeight, Hsla, ScrollHandle, SharedString, Stateful, TestSupportExt as _,
    UniformList, UniformListScrollHandle, Window, div, point, px, relative, rems,
};
use portside_core::{CheckoutFate, CommitInfo, CommitStatus, Error, Report};

use crate::branch_name::BranchName;
use crate::home::short_path;
use crate::theme::Palette as _;

pub const ROW_HEIGHT: f32 = 40.;

/// An error as it is shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: SharedString,
    pub hint: Option<SharedString>,
}

impl From<&Error> for Failure {
    fn from(error: &Error) -> Self {
        Self {
            message: error.to_string().into(),
            hint: error.hint().map(Into::into),
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        (&error).into()
    }
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_xl()
        .line_height(relative(1.3))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

pub fn label(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::MEDIUM).child(text.into())
}

pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// Branches, hashes and paths.
pub fn mono(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(cx.theme().mono_font_size)
        .child(text.into())
}

/// A branch name that is shortened if there is no room for it.
pub fn branch(id: &'static str, name: impl Into<SharedString>, cx: &App) -> BranchName {
    BranchName::new(id, name).text_size(cx.theme().mono_font_size)
}

/// "`source` to `target`" below a heading.
pub fn route(source: &str, target: &str, cx: &App) -> Div {
    h_flex()
        .gap_1p5()
        .min_w_0()
        .text_color(cx.theme().muted_foreground)
        .child(branch("route-source", source.to_owned(), cx))
        .child(div().flex_shrink_0().child("to"))
        .child(branch("route-target", target.to_owned(), cx))
}

/// A bordered container for `rows` rows. In a small window it shrinks until
/// only `visible` of them show.
pub fn list_box(rows: usize, visible: usize, cx: &App) -> impl ParentElement + Styled + IntoElement {
    const BORDERS: f32 = 2.;
    v_flex()
        .id("commit-list")
        .test_support()
        .flex_shrink(1.)
        .min_h(px(ROW_HEIGHT * rows.min(visible) as f32 + BORDERS))
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius_lg)
        .overflow_hidden()
}

pub fn panel(cx: &App) -> Div {
    v_flex().p_4().rounded(cx.theme().radius_lg).bg(cx.theme().muted)
}

/// Commit rows as high as their number needs, or scrolling if there is less room.
pub fn commit_rows(list: UniformList, total: usize, scroll: &UniformListScrollHandle) -> Div {
    div()
        .relative()
        .flex_shrink(1.)
        .min_h_0()
        .h(px(ROW_HEIGHT * total as f32))
        .child(list.track_scroll(scroll).size_full())
        .vertical_scrollbar(scroll)
}

/// The part of a screen that scrolls if the window is too small for it.
///
/// Scrolling clips at the sides as well, but focus rings are drawn outside of
/// their controls. The padding gives them room, and the margin makes up for it,
/// so that the content stays aligned with the rest of the screen.
pub fn scroll_body(id: &'static str) -> impl StatefulInteractiveElement + ParentElement + Styled + IntoElement {
    const ROOM: f32 = 4.;
    v_flex()
        .id(id)
        .overflow_y_scroll()
        .test_support()
        .flex_1()
        .min_h_0()
        .m(px(-ROOM))
        .p(px(ROOM))
}

/// A row that `scroll` moves into view when the keyboard focus enters it.
pub fn revealed_row(id: impl Into<ElementId>, scroll: &ScrollHandle, window: &mut Window, cx: &mut App) -> Div {
    let state = window.use_keyed_state(id, cx, |_, cx| (cx.focus_handle(), Rc::new(Cell::new(false))));
    let (focus, had_focus) = state.read(cx).clone();
    let scroll = scroll.clone();
    div()
        .on_children_prepainted({
            let focus = focus.clone();
            move |children, window, cx| {
                let has_focus = focus.contains_focused(window, cx);
                // Only once, so that the user can still scroll away.
                if had_focus.replace(has_focus) || !has_focus || !window.last_input_was_keyboard() {
                    return;
                }
                let Some(row) = children.first() else { return };
                let view = scroll.bounds();
                let hidden = (row.bottom() - view.bottom()).max(px(0.)) - (view.top() - row.top()).max(px(0.));
                if hidden != px(0.) {
                    scroll.set_offset(scroll.offset() - point(px(0.), hidden));
                    window.on_next_frame(|window, _| window.refresh());
                }
            }
        })
        .track_focus(&focus)
}

/// Stands in for a screen while Git may take a while, so that the window does
/// not look stuck. Children explain what is going on.
pub fn loading(id: &'static str, title: &'static str, cx: &App) -> impl ParentElement + Styled + IntoElement {
    let theme = cx.theme();
    v_flex()
        .id(id)
        .test_support()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px(rems(3.))
        .text_center()
        .text_color(theme.muted_foreground)
        .child(Spinner::new().large().color(theme.primary))
        .child(heading(title).text_color(theme.foreground))
}

/// What a backport could not put back, if anything.
pub fn left_behind(report: &Report) -> Option<Failure> {
    if let CheckoutFate::NotSwitchedBack { previous, error } = &report.checkout {
        return Some(Failure {
            message: format!("Your repository could not be switched back to {previous}").into(),
            hint: Some(error.clone().into()),
        });
    }
    report.leftover_worktree.as_ref().map(|worktree| Failure {
        message: format!("The temporary worktree {} was not removed", short_path(&worktree.path)).into(),
        hint: Some(worktree.error.clone().into()),
    })
}

/// The buttons at the bottom of a screen.
pub fn footer() -> Div {
    h_flex().flex_shrink_0().gap_2().pt_2()
}

/// Covers the home screen while something is dragged over the window.
pub fn drop_frame(cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .id("drop-frame")
        .test_support()
        .absolute()
        .inset_2()
        .items_center()
        .justify_center()
        .gap_3()
        .border_2()
        .border_dashed()
        .border_color(theme.primary)
        .rounded(theme.radius_lg)
        .bg(theme.background)
        .child(Icon::new(IconName::FolderOpen).large().text_color(theme.primary))
        .child(heading("Drop to open the repository"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Warning,
    Danger,
}

/// A message inside a screen: what happened and what to do about it.
pub fn notice(
    id: &'static str,
    tone: Tone,
    message: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> impl ParentElement + Styled + IntoElement {
    let theme = cx.theme();
    let (surface, color, icon) = match tone {
        Tone::Info => (theme.muted, theme.muted_foreground, IconName::Info),
        Tone::Warning => (theme.warning_surface(), theme.warning, IconName::TriangleAlert),
        Tone::Danger => (theme.danger_surface(), theme.danger, IconName::CircleX),
    };
    h_flex()
        .id(id)
        .test_support()
        .items_start()
        .gap_2()
        .px_3()
        .py_2p5()
        .rounded(theme.radius)
        .bg(surface)
        .child(Icon::new(icon).small().mt(px(2.)).flex_shrink_0().text_color(color))
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap_0p5()
                .child(message.into())
                .when_some(detail, |this, detail| {
                    this.child(div().text_color(theme.muted_foreground).child(detail))
                }),
        )
}

pub fn failure(id: &'static str, failure: &Failure, cx: &App) -> impl ParentElement + Styled + IntoElement {
    notice(id, Tone::Danger, failure.message.clone(), failure.hint.clone(), cx)
}

/// How a commit is shown while and after a backport runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    Done(CommitStatus),
    Current,
    Conflict,
    NotApplied,
}

/// One commit: status icon, hash, subject and status in words.
pub fn commit_row(ix: usize, commit: &CommitInfo, state: RowState, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let (icon, color, text): (AnyElement, Hsla, _) = match state {
        RowState::Current => (
            Spinner::new().small().color(theme.primary).into_any_element(),
            theme.primary,
            "Applying",
        ),
        RowState::Conflict => (
            status_icon(IconName::TriangleAlert, theme.warning),
            theme.warning,
            "Conflict",
        ),
        RowState::NotApplied => (status_icon(IconName::CircleDashed, muted), muted, "Not applied"),
        RowState::Done(CommitStatus::Pending) => (status_icon(IconName::CircleDashed, muted), muted, "Waiting"),
        RowState::Done(CommitStatus::Applied { resolved, .. }) => (
            status_icon(IconName::Check, theme.success),
            theme.success,
            if resolved {
                "Applied, resolved by you"
            } else {
                "Applied"
            },
        ),
        RowState::Done(CommitStatus::SkippedEmpty) => {
            (status_icon(IconName::Minus, muted), muted, "Skipped, no changes")
        }
        RowState::Done(CommitStatus::SkippedByUser) => (status_icon(IconName::Minus, muted), muted, "Skipped by you"),
    };
    h_flex()
        .id(("commit", ix))
        .w_full()
        .h(px(ROW_HEIGHT))
        .px_3()
        .gap_3()
        .when(ix > 0, |this| this.border_t_1().border_color(theme.border))
        .when(state == RowState::Current, |this| this.bg(theme.current_surface()))
        .when(state == RowState::Conflict, |this| this.bg(theme.warning_surface()))
        .child(h_flex().w_4().flex_shrink_0().child(icon))
        .child(mono(commit.short_id.clone(), cx).flex_shrink_0().text_color(muted))
        .child(div().flex_1().min_w_0().truncate().child(commit.subject.clone()))
        .child(div().flex_shrink_0().text_xs().text_color(color).child(text))
}

fn status_icon(icon: IconName, color: Hsla) -> AnyElement {
    Icon::new(icon).small().text_color(color).into_any_element()
}

/// "1 commit", "2 commits".
pub fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// The day a commit was made, in the author's time zone.
pub fn date(seconds: i64, offset_minutes: i32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // Converts days since 1970 to a date, counting years from March so that
    // the leap day comes last (Howard Hinnant's `civil_from_days`).
    let days = (seconds + i64::from(offset_minutes) * 60).div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = (month_from_march + 2) % 12;
    let year = year_of_era + era * 400 + i64::from(month < 2);
    format!("{day} {} {year}", MONTHS[month as usize])
}

#[cfg(test)]
mod tests {
    use super::{count, date};

    #[test]
    fn dates_use_the_authors_time_zone() {
        assert_eq!(date(0, 0), "1 Jan 1970");
        assert_eq!(date(-1, 0), "31 Dec 1969");
        assert_eq!(date(951_782_400, 0), "29 Feb 2000");
        assert_eq!(date(1_798_066_800, 0), "23 Dec 2026");
        assert_eq!(date(1_798_066_800, 10 * 60), "24 Dec 2026");
    }

    #[test]
    fn counts_are_pluralised() {
        assert_eq!(count(0, "commit"), "0 commits");
        assert_eq!(count(1, "commit"), "1 commit");
        assert_eq!(count(2, "file"), "2 files");
    }
}
