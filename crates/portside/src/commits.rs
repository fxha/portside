use std::ops::Range;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, EventEmitter, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div,
    px, uniform_list,
};
use portside_core::{
    BackportPlan, BackportSession, BranchInfo, BranchRef, Error, ExistingBranch, Repo, Workspace, branch_name,
};

use crate::home::{Selection, short_path};
use crate::state::AppState;
use crate::ui::{self, Failure, Tone};

pub enum CommitsEvent {
    Back,
    /// Collect the session with [`Commits::take_session`].
    Started,
}

impl EventEmitter<CommitsEvent> for Commits {}

pub struct Commits {
    selection: Selection,
    selected: Vec<bool>,
    branch: Entity<InputState>,
    workspace: Workspace,
    note_origin: bool,
    starting: bool,
    /// The start has passed its checks and can take a while.
    creating: bool,
    /// The user wants to quit, but Git is still at work.
    quit_requested: bool,
    error: Option<Failure>,
    session: Option<Box<BackportSession>>,
    scroll: UniformListScrollHandle,
    start_task: Task<()>,
    _check_task: Task<()>,
    _subscription: Subscription,
}

enum Started {
    Session(Box<BackportSession>),
    BranchExists(ExistingBranch),
}

impl Commits {
    pub fn new(selection: Selection, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = &AppState::global(cx).settings;
        let note_origin = settings.note_origin;
        let workspace = settings.workspace;
        let name = branch_name(
            &settings.branch_template,
            &selection.source.short_name,
            &selection.target.short_name,
        );
        let branch = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let subscription = cx.subscribe(&branch, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        });
        // Better now than after the commits have been chosen.
        let check = match workspace {
            Workspace::Worktree => Task::ready(()),
            Workspace::Repository => {
                let repository = selection.repository.clone();
                let target = selection.target.reference.clone();
                cx.spawn(async move |this, cx| {
                    let check = cx
                        .background_spawn(async move { Repo::open(&repository)?.check_checkout(&target) })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if let Err(error) = check
                            && !this.starting
                        {
                            this.error = Some(error.into());
                            cx.notify();
                        }
                    });
                })
            }
        };
        Self {
            selected: vec![true; selection.list.commits.len()],
            selection,
            branch,
            workspace,
            note_origin,
            starting: false,
            creating: false,
            quit_requested: false,
            error: None,
            session: None,
            scroll: UniformListScrollHandle::new(),
            start_task: Task::ready(()),
            _check_task: check,
            _subscription: subscription,
        }
    }

    /// The session that was just started and its target.
    pub fn take_session(&mut self) -> Option<(BackportSession, BranchInfo)> {
        let session = self.session.take()?;
        Some((*session, self.selection.target.clone()))
    }

    fn selected_count(&self) -> usize {
        self.selected.iter().filter(|selected| **selected).count()
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let all = self.selected_count() == self.selected.len();
        self.selected.fill(!all);
        cx.notify();
    }

    pub fn back(&mut self, cx: &mut Context<Self>) {
        if !self.starting {
            cx.emit(CommitsEvent::Back);
        }
    }

    /// Quits as soon as the backport being started is undone. Returns whether
    /// there is one.
    pub fn quit_after_start(&mut self, cx: &mut Context<Self>) -> bool {
        self.quit_requested = self.starting;
        cx.notify();
        self.starting
    }

    /// Ends a start that was interrupted to quit. Stays open if something could
    /// not be put back, so that the user learns about it.
    fn quit_unless(&mut self, failure: Option<Failure>, cx: &mut Context<Self>) {
        self.starting = false;
        self.creating = false;
        self.quit_requested = false;
        match failure {
            Some(failure) => self.error = Some(failure),
            None => cx.quit(),
        }
        cx.notify();
    }

    /// Starts with the name in the input field.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.branch.read(cx).value().trim().to_owned();
        self.start_with(branch, false, window, cx);
    }

    fn start_with(&mut self, branch: String, overwrite: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting || self.selected_count() == 0 {
            return;
        }
        self.starting = true;
        self.error = None;
        let commits = self.selection.list.commits.iter().zip(&self.selected);
        let plan = BackportPlan {
            repository: self.selection.repository.clone(),
            workspace: self.workspace,
            worktree_root: AppState::global(cx).worktree_root.clone(),
            source: self.selection.source.reference.clone(),
            target: self.selection.target.reference.clone(),
            branch,
            commits: commits
                .filter(|(_, selected)| **selected)
                .map(|(commit, _)| commit.clone())
                .collect(),
            note_origin: self.note_origin,
            overwrite,
        };
        self.start_task = cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_spawn({
                    let plan = plan.clone();
                    async move { check(&plan) }
                })
                .await;
            // Nothing to undo yet.
            if this.read_with(cx, |this, _| this.quit_requested).unwrap_or(false) {
                let _ = this.update(cx, |this, cx| this.quit_unless(None, cx));
                return;
            }
            let started = match checked {
                Ok(None) => {
                    // Not before, so that it does not flash up ahead of a question or an error.
                    let _ = this.update(cx, |this, cx| {
                        this.creating = true;
                        cx.notify();
                    });
                    cx.background_spawn(async move { BackportSession::start(plan) })
                        .await
                        .map(|session| Started::Session(Box::new(session)))
                }
                Ok(Some(existing)) => Ok(Started::BranchExists(existing)),
                Err(error) => Err(error),
            };
            if this.read_with(cx, |this, _| this.quit_requested).unwrap_or(false) {
                let failure = match started {
                    Ok(Started::Session(mut session)) => {
                        let report = cx.background_spawn(async move { session.abort() }).await;
                        ui::left_behind(&report)
                    }
                    Err(error @ Error::NotRestored { .. }) => Some(error.into()),
                    _ => None,
                };
                let _ = this.update(cx, |this, cx| this.quit_unless(failure, cx));
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.starting = false;
                this.creating = false;
                match started {
                    Ok(Started::Session(session)) => {
                        this.session = Some(session);
                        cx.emit(CommitsEvent::Started);
                    }
                    Ok(Started::BranchExists(existing)) => {
                        this.ask_about_existing_branch(existing, window, cx);
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn ask_about_existing_branch(&mut self, existing: ExistingBranch, window: &mut Window, cx: &mut Context<Self>) {
        let commits = cx.weak_entity();
        let question = cx.new(|_| BranchQuestion {
            existing,
            overwrite: false,
            commits,
        });
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm = question.clone();
            let on_enter = question.clone();
            dialog
                .title("Backport branch already exists")
                .w(px(520.))
                .child(question.clone())
                .on_ok(move |_, window, cx| {
                    BranchQuestion::answer(&on_enter, window, cx);
                    true
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-existing")
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("confirm-existing").primary().label("Continue").on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                                BranchQuestion::answer(&confirm, window, cx);
                            },
                        )),
                )
        });
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let commit = &self.selection.list.commits[ix];
        div()
            .id(("commit", ix))
            .w_full()
            .h(px(ui::ROW_HEIGHT))
            .px_3()
            .flex()
            .items_center()
            .when(ix > 0, |this| this.border_t_1().border_color(theme.border))
            .hover(|this| this.bg(theme.muted))
            .child(
                Checkbox::new(("select-commit", ix))
                    .w_full()
                    .checked(self.selected[ix])
                    .accessibility_label(format!("{} {}", commit.short_id, commit.subject))
                    .on_click(cx.listener(move |this, checked, _, cx| {
                        this.selected[ix] = *checked;
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .pl_1()
                            .gap_3()
                            .child(
                                ui::mono(commit.short_id.clone(), cx)
                                    .flex_shrink_0()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(commit.subject.clone()))
                            .when(commit.on_target, |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded(px(5.))
                                        .bg(theme.muted)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Already on target"),
                                )
                            })
                            .child(
                                ui::hint(
                                    format!("{}, {}", commit.author, ui::date(commit.time, commit.utc_offset)),
                                    cx,
                                )
                                .flex_shrink_0()
                                .max_w(px(220.))
                                .truncate(),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// What can be found out quickly, before the start. Returns the branch the
/// user has to be asked about.
fn check(plan: &BackportPlan) -> portside_core::Result<Option<ExistingBranch>> {
    if plan.workspace == Workspace::Repository {
        // No point in asking if the backport cannot start anyway.
        Repo::open(&plan.repository)?.check_checkout(&plan.target)?;
    }
    if !plan.overwrite
        && let Some(existing) = Repo::open(&plan.repository)?.existing_branch(&plan.branch)?
        && ![&plan.source, &plan.target].contains(&&BranchRef::local(&plan.branch))
    {
        return Ok(Some(existing));
    }
    Ok(None)
}

impl Render for Commits {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.creating {
            let title = match self.workspace {
                Workspace::Worktree => "Creating the worktree",
                Workspace::Repository => "Switching to the backport branch",
            };
            return ui::loading("starting", title, cx)
                .child(if self.quit_requested {
                    "Portside quits once this is undone."
                } else {
                    "This can take a while in large repositories."
                })
                .into_any_element();
        }
        let total = self.selected.len();
        let selected = self.selected_count();
        let theme = cx.theme();
        let list = ui::list_box(total + 1, 3, cx)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(ui::ROW_HEIGHT))
                    .px_3()
                    .bg(theme.muted)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Checkbox::new("select-all")
                            .flex_1()
                            .label(format!("{selected} of {} selected", ui::count(total, "commit")))
                            .checked(selected == total)
                            .indeterminate(selected > 0 && selected < total)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                    )
                    .child(ui::hint("Oldest first", cx)),
            )
            .child(ui::commit_rows(
                uniform_list(
                    "commits",
                    total,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
                    }),
                ),
                total,
                &self.scroll,
            ));

        // Scrolls if the window is too small, so the buttons are always in reach.
        let body = ui::scroll_body("commits-body")
            .gap_4()
            .child(
                v_flex()
                    .flex_shrink_0()
                    .child(ui::heading("Choose commits"))
                    .child(ui::route(&self.selection.source.name, &self.selection.target.name, cx)),
            )
            .child(list)
            .child(
                v_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .child(ui::label("Backport branch"))
                    .child(
                        Input::new(&self.branch)
                            .id("branch-name")
                            .aria_label("Backport branch")
                            .font_family(theme.mono_font_family.clone())
                            .disabled(self.starting),
                    ),
            )
            .child(
                Checkbox::new("note-origin")
                    .flex_shrink_0()
                    .label("Add “cherry picked from commit …” to messages")
                    .checked(self.note_origin)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.note_origin = *checked;
                        cx.notify();
                    })),
            )
            // An error is more urgent.
            .when(
                self.workspace == Workspace::Repository && self.error.is_none(),
                |this| {
                    this.child(
                        ui::notice(
                            "in-repository",
                            Tone::Info,
                            "Your repository will switch to the backport branch",
                            Some("The commits are applied there, as chosen in the settings.".into()),
                            cx,
                        )
                        .flex_shrink_0(),
                    )
                },
            )
            .when(self.selection.signs_commits, |this| {
                this.child(
                    ui::notice(
                        "unsigned",
                        Tone::Info,
                        "The backported commits will not be signed",
                        Some("Git is set up to sign your commits, but Portside cannot do that yet.".into()),
                        cx,
                    )
                    .flex_shrink_0(),
                )
            });
        v_flex()
            .size_full()
            .gap_4()
            .child(body)
            .when_some(self.error.as_ref(), |this, error| {
                this.child(ui::failure("start-error", error, cx).flex_shrink_0())
            })
            .child(
                ui::footer()
                    .child(
                        Button::new("back")
                            .label("Back")
                            .disabled(self.starting)
                            .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("start")
                            .primary()
                            .label(if selected == 0 {
                                "Select a commit".to_owned()
                            } else {
                                format!("Backport {}", ui::count(selected, "commit"))
                            })
                            .disabled(selected == 0)
                            .loading(self.starting)
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

/// The content of the dialog about an existing backport branch.
struct BranchQuestion {
    existing: ExistingBranch,
    overwrite: bool,
    commits: WeakEntity<Commits>,
}

impl BranchQuestion {
    fn answer(question: &Entity<Self>, window: &mut Window, cx: &mut gpui_kit::App) {
        let (commits, existing, overwrite) = {
            let this = question.read(cx);
            (this.commits.clone(), this.existing.clone(), this.overwrite)
        };
        let branch = if overwrite {
            existing.name
        } else {
            existing.suggested_name
        };
        let _ = commits.update(cx, |commits, cx| {
            commits.branch.update(cx, |input, cx| {
                input.set_value(branch.clone(), window, cx);
            });
            commits.start_with(branch, overwrite, window, cx);
        });
    }
}

impl Render for BranchQuestion {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let existing = &self.existing;
        let (consequence, color) = match (&existing.checked_out_at, existing.unique_commits) {
            (Some(path), _) => (
                format!("Not possible: it is checked out in {}", short_path(path)),
                theme.muted_foreground,
            ),
            (None, 0) => (
                "All of its commits also exist on other branches".to_owned(),
                theme.muted_foreground,
            ),
            (None, 1) => ("1 commit exists only there and would be lost".to_owned(), theme.danger),
            (None, n) => (format!("{n} commits exist only there and would be lost"), theme.danger),
        };
        v_flex()
            .gap_4()
            .text_sm()
            .child(ui::mono(existing.name.clone(), cx))
            .child(
                RadioGroup::vertical("existing-branch")
                    .gap_3()
                    .selected_index(Some(usize::from(self.overwrite)))
                    .on_click(cx.listener(|this, ix, _, cx| {
                        this.overwrite = *ix == 1;
                        cx.notify();
                    }))
                    .child(
                        Radio::new("rename").label("Use a different name").child(
                            ui::mono(existing.suggested_name.clone(), cx)
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        ),
                    )
                    .child(
                        Radio::new("overwrite")
                            .label("Overwrite the existing branch")
                            .disabled(existing.checked_out_at.is_some())
                            .child(div().text_xs().text_color(color).child(consequence)),
                    ),
            )
    }
}
