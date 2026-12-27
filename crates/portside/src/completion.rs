use std::ops::Range;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClipboardItem, Context, EventEmitter, UniformListScrollHandle, Window, div, uniform_list};
use portside_core::{
    BranchFate, BranchInfo, CheckoutFate, CommitStatus, Outcome, Repo, Report, RequestKind, RequestLink,
};

use crate::home::short_path;
use crate::ui::{self, Failure, RowState, Tone};

pub struct NewBackport;

impl EventEmitter<NewBackport> for Completion {}

/// The way of the backport branch to a remote.
enum Push {
    /// There is no remote or no finished backport.
    Unavailable,
    Ready(String),
    Running(String),
    Done {
        remote: String,
        link: Option<RequestLink>,
    },
}

pub struct Completion {
    report: Report,
    repository: PathBuf,
    target: BranchInfo,
    /// The user still has to say what happens to the branch of an aborted backport.
    undecided: bool,
    push: Push,
    error: Option<Failure>,
    scroll: UniformListScrollHandle,
}

impl Completion {
    pub fn new(report: Report, repository: PathBuf, target: BranchInfo) -> Self {
        let remote = (report.outcome == Outcome::Completed && report.applied() > 0)
            .then(|| Repo::open(&repository).ok()?.push_remote(&target.reference))
            .flatten();
        Self {
            push: remote.map_or(Push::Unavailable, Push::Ready),
            undecided: report.outcome != Outcome::Completed
                && report.branch_fate == BranchFate::Kept
                && report.applied() > 0,
            report,
            repository,
            target,
            error: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn new_backport(&mut self, cx: &mut Context<Self>) {
        cx.emit(NewBackport);
    }

    fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Push::Ready(remote) = &self.push else {
            return;
        };
        let remote = remote.clone();
        self.push = Push::Running(remote.clone());
        self.error = None;
        let (repository, target) = (self.repository.clone(), self.target.reference.clone());
        let branch = self.report.branch.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn({
                    let (remote, branch) = (remote.clone(), branch.clone());
                    async move { Repo::open(&repository)?.push(&remote, &branch, &target) }
                })
                .await;
            let _ = cx.update(|window, cx| match this.upgrade() {
                Some(this) => this.update(cx, |this, cx| {
                    match result {
                        Ok(link) => this.push = Push::Done { remote, link },
                        Err(error) => {
                            this.push = Push::Ready(remote);
                            this.error = Some(error.into());
                        }
                    }
                    cx.notify();
                }),
                // The user has moved on to the next backport.
                None => window.push_notification(
                    match result {
                        Ok(_) => Notification::success(format!("{branch} was pushed to {remote}")),
                        Err(error) => Notification::error(format!("{branch}: {error}")).autohide(false),
                    },
                    cx,
                ),
            });
        })
        .detach();
        cx.notify();
    }

    fn render_push(&self, cx: &Context<Self>) -> Option<Button> {
        match &self.push {
            Push::Unavailable | Push::Done { link: None, .. } => None,
            Push::Ready(remote) | Push::Running(remote) => Some(
                Button::new("push")
                    .label(format!("Push to {remote}"))
                    .loading(matches!(self.push, Push::Running(_)))
                    .on_click(cx.listener(|this, _, window, cx| this.push(window, cx))),
            ),
            Push::Done { link: Some(link), .. } => {
                let url = link.url.clone();
                Some(
                    Button::new("create-request")
                        .label(match link.kind {
                            RequestKind::Pull => "Create pull request",
                            RequestKind::Merge => "Create merge request",
                        })
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            }
        }
    }

    /// Where the branch is, and what can be done with it.
    fn branch_status(&self) -> String {
        let checked_out = (self.report.checkout == CheckoutFate::OnBackportBranch)
            .then(|| "Checked out in your repository".to_owned());
        let pushed = match &self.push {
            Push::Unavailable => None,
            Push::Running(remote) => Some(format!("Pushing to {remote}…")),
            Push::Ready(_) => Some("Push it to create a pull request".to_owned()),
            Push::Done { remote, .. } => Some(format!("Pushed to {remote}")),
        };
        let parts: Vec<_> = checked_out.into_iter().chain(pushed).collect();
        parts.join(". ")
    }

    fn discard_branch(&mut self, cx: &mut Context<Self>) {
        let result = Repo::open(&self.repository).and_then(|repo| self.report.discard_branch(&repo));
        match result {
            Ok(BranchFate::Kept) => {
                self.undecided = false;
                self.error = Some(Failure {
                    message: "The branch has new commits, so it was kept".into(),
                    hint: None,
                });
            }
            Ok(fate) => {
                self.report.branch_fate = fate;
                self.undecided = false;
                self.error = None;
            }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    fn headline(&self) -> (IconName, String, String) {
        let report = &self.report;
        let total = report.items.len();
        let (applied, skipped) = (report.applied(), report.skipped());
        match &report.outcome {
            Outcome::Completed if applied == 0 => (
                IconName::Info,
                "Nothing to backport".into(),
                format!("All commits were skipped, so {} needs no changes", self.target.name),
            ),
            Outcome::Completed => (
                IconName::CircleCheck,
                "Backport complete".into(),
                match skipped {
                    0 => format!("{} applied", ui::count(applied, "commit")),
                    _ => format!("{} applied, {skipped} skipped", ui::count(applied, "commit")),
                },
            ),
            Outcome::Aborted { index } => (
                IconName::CircleX,
                "Backport aborted".into(),
                format!("You stopped at commit {} of {total}", index + 1),
            ),
            Outcome::Failed { index, .. } => (
                IconName::CircleX,
                "Backport failed".into(),
                format!("Git reported an error at commit {} of {total}", index + 1),
            ),
        }
    }

    /// What the backport did not change, or what it put back.
    fn unchanged(&self) -> String {
        let target = &self.target.name;
        match &self.report.checkout {
            CheckoutFate::Untouched => format!("{target} and your checkout are unchanged."),
            CheckoutFate::SwitchedBack(previous) => {
                format!("{target} is unchanged and your repository is back on {previous}.")
            }
            CheckoutFate::OnBackportBranch | CheckoutFate::NotSwitchedBack { .. } => {
                format!("{target} is unchanged.")
            }
        }
    }

    fn render_branch(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let report = &self.report;
        let applied = report.applied();
        if report.branch_fate != BranchFate::Kept {
            let text = match report.branch_fate {
                BranchFate::Restored => "The backport branch is back to what it was before.",
                _ if applied > 0 => "The backport branch was deleted.",
                _ => "No commits were applied, so no backport branch was created.",
            };
            return ui::panel(cx)
                .flex_shrink_0()
                .child(format!("{text} {}", self.unchanged()))
                .into_any_element();
        }

        let name = report.branch.clone();
        let status = self.branch_status();
        let push = self.render_push(cx);
        ui::panel(cx)
            .flex_shrink_0()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::GitBranch).small())
                    .child(ui::mono(name.clone(), cx).flex_1().min_w_0().truncate())
                    .child(
                        Button::new("copy-branch")
                            .label("Copy name")
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                                window.push_notification("Branch name copied", cx);
                            }),
                    )
                    .children(push),
            )
            .when(!status.is_empty(), |this| this.child(ui::hint(status, cx)))
            .when(self.undecided, |this| {
                let (discard, consequence) = if report.replaced_branch {
                    (
                        "Restore previous branch",
                        "You can also put back the branch it replaced.",
                    )
                } else {
                    ("Delete branch", "")
                };
                this.child(format!(
                    "This branch holds the {} applied before the backport stopped. {} {consequence}",
                    ui::count(applied, "commit"),
                    self.unchanged()
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("keep-branch").label("Keep branch").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.undecided = false;
                                cx.notify();
                            },
                        )))
                        .child(
                            Button::new("discard-branch")
                                .label(discard)
                                .text_color(theme.danger)
                                .on_click(cx.listener(|this, _, _, cx| this.discard_branch(cx))),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Render for Completion {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, title, detail) = self.headline();
        let theme = cx.theme();
        let color = match self.report.outcome {
            Outcome::Completed if self.report.applied() > 0 => theme.success,
            Outcome::Completed => theme.muted_foreground,
            _ => theme.danger,
        };
        let total = self.report.items.len();
        // Scrolls if the window is too small, so the buttons are always in reach.
        let body = ui::scroll_body("completion-body")
            .gap_4()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Icon::new(icon).large().text_color(color))
                    .child(
                        v_flex()
                            .child(ui::heading(title))
                            .child(div().text_color(theme.muted_foreground).child(detail)),
                    ),
            )
            .when_some(
                match &self.report.outcome {
                    Outcome::Failed { error, .. } => Some(error.clone()),
                    _ => None,
                },
                |this, error| this.child(ui::notice("git-error", Tone::Danger, error, None, cx).flex_shrink_0()),
            )
            .child(self.render_branch(cx))
            .map(|this| match &self.report.checkout {
                CheckoutFate::NotSwitchedBack { previous, error } => this.child(
                    ui::notice(
                        "not-switched-back",
                        Tone::Warning,
                        format!("Your repository could not be switched back to {previous}"),
                        Some(error.clone().into()),
                        cx,
                    )
                    .flex_shrink_0(),
                ),
                _ => this,
            })
            .when_some(self.report.leftover_worktree.as_ref(), |this, worktree| {
                this.child(
                    ui::notice(
                        "leftover-worktree",
                        Tone::Warning,
                        format!("The temporary worktree {} was not removed", short_path(&worktree.path)),
                        Some(worktree.error.clone().into()),
                        cx,
                    )
                    .flex_shrink_0(),
                )
            })
            .when_some(self.error.as_ref(), |this, error| {
                this.child(ui::failure("branch-error", error, cx).flex_shrink_0())
            })
            .child(ui::list_box(total, 2, cx).child(ui::commit_rows(
                uniform_list(
                    "report-commits",
                    total,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .map(|ix| {
                                let item = &this.report.items[ix];
                                let state = match item.status {
                                    CommitStatus::Pending => RowState::NotApplied,
                                    status => RowState::Done(status),
                                };
                                ui::commit_row(ix, &item.commit, state, cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                ),
                total,
                &self.scroll,
            )));
        v_flex().size_full().gap_4().child(body).child(
            ui::footer().child(div().flex_1()).child(
                Button::new("new-backport")
                    .primary()
                    .label("New backport")
                    .on_click(cx.listener(|this, _, _, cx| this.new_backport(cx))),
            ),
        )
    }
}
