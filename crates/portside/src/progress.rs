use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::progress::Progress as ProgressBar;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Div, EventEmitter, FontWeight, ScrollStrategy, Task,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use portside_core::{
    BackportSession, CommitStatus, Conflict, ConflictKind, Error, FileState, Item, Report, ResolutionStatus, Side,
    Step, Workspace,
};

use crate::home::short_path;
use crate::theme::Palette as _;
use crate::ui::{self, Failure, RowState};

/// How often the files are checked while the developer resolves a conflict.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

pub enum ProgressEvent {
    Finished(Box<Report>),
}

impl EventEmitter<ProgressEvent> for Progress {}

enum Phase {
    Running,
    /// Waiting for a decision.
    Conflict(Conflict),
    /// The developer edits the files.
    Resolving {
        conflict: Conflict,
        status: ResolutionStatus,
        _poll: Task<()>,
    },
}

/// A running backport. The session is only used on background threads, one step at a time.
pub struct Progress {
    session: Arc<Mutex<BackportSession>>,
    /// The user's own checkout is in use.
    in_repository: bool,
    items: Vec<Item>,
    position: usize,
    target: String,
    phase: Phase,
    /// A step or the clean-up is running.
    busy: bool,
    abort_requested: bool,
    /// The backport is over and what it used is being cleaned up.
    finishing: bool,
    /// The developer has committed the resolution of the conflict in a terminal.
    committed: bool,
    error: Option<Failure>,
    step_task: Task<()>,
    scroll: UniformListScrollHandle,
}

impl Progress {
    pub fn new(session: BackportSession, target: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            in_repository: session.workspace() == Workspace::Repository,
            items: session.items().to_vec(),
            position: 0,
            session: Arc::new(Mutex::new(session)),
            target,
            phase: Phase::Running,
            busy: false,
            abort_requested: false,
            finishing: false,
            committed: false,
            error: None,
            step_task: Task::ready(()),
            scroll: UniformListScrollHandle::new(),
        };
        this.step(BackportSession::next, window, cx);
        this
    }

    fn step(
        &mut self,
        step: impl FnOnce(&mut BackportSession) -> portside_core::Result<Step> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.committed = false;
        self.error = None;
        let session = Arc::clone(&self.session);
        self.step_task = cx.spawn_in(window, async move |this, cx| {
            let (result, items, position) = cx
                .background_spawn(async move {
                    let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
                    let result = step(&mut session);
                    (result, session.items().to_vec(), session.position())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.items = items;
                this.position = position;
                this.step_done(result, window, cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn step_done(&mut self, result: portside_core::Result<Step>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(Step::Finished(report)) => cx.emit(ProgressEvent::Finished(Box::new(report))),
            Ok(_) if self.abort_requested => self.abort(cx),
            Ok(Step::Advanced(_)) => {
                self.phase = Phase::Running;
                self.scroll.scroll_to_item(self.position, ScrollStrategy::Nearest);
                self.step(BackportSession::next, window, cx);
            }
            Ok(Step::Conflict(conflict)) => {
                self.scroll.scroll_to_item(conflict.index, ScrollStrategy::Nearest);
                self.phase = Phase::Conflict(conflict);
            }
            Err(Error::UnresolvedMarkers(files)) if !self.abort_requested => {
                self.ask_about_markers(files, window, cx);
            }
            // Applying a commit failed, so the backport cannot go on.
            Err(error) if matches!(self.phase, Phase::Running) => {
                self.finish(move |session| session.fail(&error), cx);
            }
            // The developer can still fix the files, skip or abort.
            Err(error) => {
                self.error = Some(error.into());
                if self.abort_requested {
                    self.abort(cx);
                }
            }
        }
    }

    fn finish(&mut self, finish: impl FnOnce(&mut BackportSession) -> Report + Send + 'static, cx: &mut Context<Self>) {
        self.busy = true;
        self.finishing = true;
        self.phase = Phase::Running;
        let session = Arc::clone(&self.session);
        self.step_task = cx.spawn(async move |this, cx| {
            let report = cx
                .background_spawn(async move { finish(&mut session.lock().unwrap_or_else(PoisonError::into_inner)) })
                .await;
            let _ = this.update(cx, |_, cx| {
                cx.emit(ProgressEvent::Finished(Box::new(report)));
            });
        });
        cx.notify();
    }

    /// Stops after the current step.
    pub fn abort(&mut self, cx: &mut Context<Self>) {
        self.abort_requested = true;
        if !self.busy {
            self.finish(BackportSession::abort, cx);
        }
        cx.notify();
    }

    /// The last step completes the backport, whatever is asked in the meantime.
    fn in_last_step(&self) -> bool {
        matches!(self.phase, Phase::Running) && self.position >= self.items.len()
    }

    /// Only the end is left: the last step, a failure or an abort.
    fn is_leaving(&self) -> bool {
        self.in_last_step() || self.finishing || self.abort_requested
    }

    fn render_leaving(&self, cx: &App) -> AnyElement {
        let last_step = !self.finishing && self.in_last_step();
        // An abort only starts to clean up after the step that is running.
        if !self.finishing && !last_step {
            return ui::loading("waiting-for-step", "Aborting", cx)
                .child("Waiting for the current step to finish.")
                .into_any_element();
        }
        let title = if self.abort_requested && !last_step {
            "Aborting"
        } else {
            "Finishing"
        };
        // A completed backport stays checked out in the user's repository.
        let detail = if !self.in_repository {
            Some("Removing the temporary worktree. This can take a while in large repositories.")
        } else if self.finishing || self.applied() == 0 {
            Some("Switching your repository back to the branch it was on.")
        } else {
            None
        };
        ui::loading("leaving", title, cx).children(detail).into_any_element()
    }

    fn applied(&self) -> usize {
        let applied = |item: &&Item| matches!(item.status, CommitStatus::Applied { .. });
        self.items.iter().filter(applied).count()
    }

    /// Finds out about a commit made in a terminal. Without the files open for
    /// editing, nothing else does.
    pub fn check_committed(&mut self) {
        if !self.busy
            && let Ok(session) = self.session.try_lock()
        {
            self.committed = session.is_committed();
        }
    }

    /// What aborting now would leave behind.
    pub fn abort_consequence(&self) -> String {
        let mut text = match self.applied() + usize::from(self.committed) {
            0 => "No commits were applied yet, so no backport branch is left behind.".to_owned(),
            1 => "The commit applied so far stays on the backport branch.".to_owned(),
            n => format!("The {n} commits applied so far stay on the backport branch."),
        };
        if matches!(self.phase, Phase::Resolving { .. }) && !self.committed {
            text += " Your conflict resolution is lost.";
        }
        if self.in_repository {
            text += " Your repository goes back to the branch it was on.";
        }
        text
    }

    pub fn confirm_abort(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.abort_requested || window.has_active_dialog(cx) {
            return;
        }
        self.check_committed();
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let description = this
                .read_with(cx, |this, _| this.abort_consequence())
                .unwrap_or_default();
            let this = this.clone();
            dialog
                .title("Abort the backport?")
                .description(description)
                .ok_text("Abort backport")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Keep going")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.abort(cx));
                    true
                })
        });
    }

    fn resolve_manually(&mut self, cx: &mut Context<Self>) {
        let Phase::Conflict(conflict) = &self.phase else {
            return;
        };
        let conflict = conflict.clone();
        let session = Arc::clone(&self.session);
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let session = Arc::clone(&session);
                let status = cx
                    .background_spawn(async move {
                        let session = session.lock().unwrap_or_else(PoisonError::into_inner);
                        session.resolution_status()
                    })
                    .await;
                let updated = this.update(cx, |this, cx| {
                    if let Ok(status) = &status {
                        this.committed = status.committed;
                    }
                    if let (Phase::Resolving { status: shown, .. }, Ok(status)) = (&mut this.phase, status)
                        && *shown != status
                    {
                        *shown = status;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        });
        self.phase = Phase::Resolving {
            conflict,
            status: ResolutionStatus::default(),
            _poll: poll,
        };
        cx.notify();
    }

    fn choose_submodule(&mut self, path: String, side: Side, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let session = Arc::clone(&self.session);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
                    session.choose_submodule(&path, side)?;
                    session.resolution_status()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Phase::Resolving { status, .. } = &mut this.phase else {
                    return;
                };
                match result {
                    Ok(new) => {
                        *status = new;
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The versions of a submodule to choose from.
    fn submodule_buttons(&self, ix: usize, path: &str, state: Option<FileState>, cx: &mut Context<Self>) -> Div {
        let button = |id, label, side, chosen, cx: &mut Context<Self>| {
            let path = path.to_owned();
            Button::new((id, ix))
                .small()
                .label(label)
                .selected(state == Some(chosen))
                .disabled(self.busy)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choose_submodule(path.clone(), side, cx);
                }))
        };
        h_flex()
            .flex_shrink_0()
            .gap_2()
            .child(button(
                "submodule-target",
                "Target's version",
                Side::Target,
                FileState::TargetVersion,
                cx,
            ))
            .child(button(
                "submodule-commit",
                "Commit's version",
                Side::Commit,
                FileState::CommitVersion,
                cx,
            ))
    }

    fn back_to_options(&mut self, cx: &mut Context<Self>) {
        if let Phase::Resolving { conflict, .. } = &self.phase {
            self.phase = Phase::Conflict(conflict.clone());
            self.error = None;
            cx.notify();
        }
    }

    fn continue_after_resolve(&mut self, accept_markers: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.step(
            move |session| session.continue_after_resolve(accept_markers),
            window,
            cx,
        );
    }

    /// The action behind the highlighted button, for the keyboard.
    pub fn primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Running => {}
            Phase::Conflict(_) => self.resolve_manually(cx),
            Phase::Resolving { .. } => self.continue_after_resolve(false, window, cx),
        }
    }

    fn ask_about_markers(&mut self, files: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let this = this.clone();
            dialog
                .title("Some conflicts are not resolved")
                .description(
                    v_flex()
                        .gap_2()
                        .child("These files still contain conflict markers:")
                        .children(files.iter().map(|file| ui::mono(file.clone(), cx)))
                        .child("Commit them only if the markers are meant to be there."),
                )
                .ok_text("Commit anyway")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Keep resolving")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.continue_after_resolve(true, window, cx);
                    });
                    true
                })
        });
    }

    fn render_conflict(&self, conflict: &Conflict, cx: &mut Context<Self>) -> Div {
        let files = conflict.files.len();
        warning_box(cx)
            .child(
                h_flex()
                    .gap_2()
                    .text_color(cx.theme().warning)
                    .font_weight(FontWeight::MEDIUM)
                    .child(Icon::new(IconName::TriangleAlert).small())
                    .child(if files == 1 {
                        "1 file needs your decision".to_owned()
                    } else {
                        format!("{files} files need your decision")
                    }),
            )
            .child(file_list(cx, "conflict-files").children(
                conflict.files.iter().map(|file| {
                    file_row(cx, file.path.clone()).child(ui::hint(kind_text(file.kind, &self.target), cx))
                }),
            ))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("resolve")
                            // The main button, in a colour that stands out from
                            // the box. The theme only uses it here.
                            .warning()
                            .label("Resolve manually")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.resolve_manually(cx))),
                    )
                    .child(
                        Button::new("skip")
                            .label("Skip commit")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.step(BackportSession::skip, window, cx);
                            })),
                    )
                    .child(Button::new("abort").label("Abort backport").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.confirm_abort(window, cx);
                        },
                    ))),
            )
    }

    fn render_resolving(&self, conflict: &Conflict, status: &ResolutionStatus, cx: &mut Context<Self>) -> Div {
        let submodules: Vec<_> = conflict
            .files
            .iter()
            .enumerate()
            .map(|(ix, file)| {
                let state = status.files.get(ix).copied();
                (file.kind == ConflictKind::Submodule).then(|| self.submodule_buttons(ix, &file.path, state, cx))
            })
            .collect();
        let theme = cx.theme();
        let path = conflict.folder.clone();
        let copy = path.display().to_string();
        let states = conflict
            .files
            .iter()
            .enumerate()
            .map(|(ix, file)| (file, status.files.get(ix).copied()))
            .zip(submodules);
        warning_box(cx)
            .child(if self.in_repository {
                "Edit the files in your repository, then continue. Portside stages and commits all changes in it."
            } else {
                "Edit the files in this folder, then continue. Portside stages and commits everything in it."
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(ui::mono(short_path(&path), cx).flex_1().min_w_0().truncate())
                    .child(
                        Button::new("copy-path")
                            .icon(IconName::Copy)
                            .tooltip("Copy path")
                            .accessibility_label("Copy path")
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                window.push_notification("Path copied", cx);
                            }),
                    )
                    .child(
                        Button::new("open-folder")
                            .label("Open folder")
                            .on_click(move |_, _, cx| cx.open_with_system(&path)),
                    ),
            )
            .child(
                file_list(cx, "resolving-files").children(states.map(|((file, state), buttons)| {
                    let open = matches!(state, Some(FileState::HasMarkers | FileState::Undecided));
                    // A tick only for files the developer worked on. The others
                    // just say what will happen, in case that is not intended.
                    let icon = match state {
                        Some(FileState::HasMarkers | FileState::Undecided) => {
                            Some((IconName::TriangleAlert, theme.warning))
                        }
                        Some(FileState::Edited) => Some((IconName::Check, theme.success)),
                        _ => None,
                    };
                    // The selected button already says which version is used.
                    let is_chosen =
                        buttons.is_some() && matches!(state, Some(FileState::TargetVersion | FileState::CommitVersion));
                    file_row(cx, file.path.clone())
                        .when_some(state.filter(|_| !is_chosen), |this, state| {
                            this.child(
                                ui::hint(state_text(state), cx).when(open, |this| this.text_color(theme.warning)),
                            )
                            .child(
                                h_flex()
                                    .w_4()
                                    .flex_shrink_0()
                                    .children(icon.map(|(icon, color)| Icon::new(icon).small().text_color(color))),
                            )
                        })
                        .children(buttons)
                })),
            )
            .when(!status.other_changes.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(ui::hint("Other changes that will also be committed", cx))
                        .child(
                            file_list(cx, "untracked-files")
                                .children(status.other_changes.iter().map(|path| file_row(cx, path.clone()))),
                        ),
                )
            })
    }
}

fn warning_box(cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .flex_shrink_0()
        .gap_3()
        .p_4()
        .border_1()
        .border_color(theme.warning_border())
        .rounded(theme.radius_lg)
        .bg(theme.warning_surface())
}

/// Grows up to a few files, then scrolls.
fn file_list(_: &App, id: &'static str) -> gpui_kit::Stateful<Div> {
    v_flex().id(id).gap_1().max_h(px(150.)).overflow_y_scroll()
}

fn file_row(cx: &App, path: String) -> Div {
    h_flex()
        .flex_shrink_0()
        .gap_2()
        .child(ui::mono(path, cx).flex_1().min_w_0().truncate())
}

fn kind_text(kind: ConflictKind, target: &str) -> String {
    match kind {
        ConflictKind::BothModified => "Changed on both sides".into(),
        ConflictKind::BothAdded => "Added on both sides".into(),
        ConflictKind::DeletedOnTarget => format!("Deleted on {target}"),
        ConflictKind::DeletedInCommit => "Deleted by this commit".into(),
        ConflictKind::Moved => "Renamed or moved".into(),
        ConflictKind::Submodule => "Submodule with two versions".into(),
    }
}

fn state_text(state: FileState) -> &'static str {
    match state {
        FileState::HasMarkers => "Still has conflict markers",
        FileState::Undecided => "Choose a version",
        FileState::Deleted => "Will be deleted",
        FileState::TargetVersion => "Keeps the target's version",
        FileState::CommitVersion => "Takes the commit's version",
        FileState::Edited => "Edited",
    }
}

impl Render for Progress {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_leaving() {
            return self.render_leaving(cx);
        }
        let total = self.items.len();
        let current = (self.position + 1).min(total);
        let title = match &self.phase {
            Phase::Running => format!("Backporting {current} of {total}"),
            Phase::Conflict(_) => format!("Conflict in commit {current} of {total}"),
            Phase::Resolving { .. } => "Waiting for you to resolve".to_owned(),
        };
        let resolving = matches!(self.phase, Phase::Resolving { .. });
        // Scrolls if the window is too small, so the buttons are always in reach.
        let body = ui::scroll_body("progress-body")
            .gap_4()
            .child(v_flex().flex_shrink_0().child(ui::heading(title)).child(
                h_flex().gap_1p5().text_color(cx.theme().muted_foreground).map(|this| {
                    match self.items.get(self.position) {
                        Some(item) if resolving => this
                            .child(format!("Commit {current} of {total},"))
                            .child(ui::mono(item.commit.short_id.clone(), cx))
                            .child(div().min_w_0().truncate().child(item.commit.subject.clone())),
                        _ => this
                            .child("to")
                            .child(ui::branch("progress-target", self.target.clone(), cx)),
                    }
                }),
            ))
            .child(
                ProgressBar::new("progress")
                    .flex_shrink_0()
                    .accessibility_label("Backport progress")
                    .value(self.position as f32 / total.max(1) as f32 * 100.),
            )
            .map(|this| match &self.phase {
                Phase::Running => this,
                Phase::Conflict(conflict) => this.child(self.render_conflict(conflict, cx)),
                Phase::Resolving { conflict, status, .. } => this.child(self.render_resolving(conflict, status, cx)),
            })
            .child(ui::list_box(total, 2, cx).child(ui::commit_rows(
                uniform_list(
                    "progress-commits",
                    total,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .map(|ix| {
                                let item = &this.items[ix];
                                let state = match &this.phase {
                                    _ if ix != this.position => RowState::Done(item.status),
                                    Phase::Running => RowState::Current,
                                    _ => RowState::Conflict,
                                };
                                ui::commit_row(ix, &item.commit, state, cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                ),
                total,
                &self.scroll,
            )));
        v_flex()
            .size_full()
            .gap_4()
            .child(body)
            .when_some(self.error.as_ref(), |this, error| {
                this.child(ui::failure("step-error", error, cx).flex_shrink_0())
            })
            .child(match &self.phase {
                Phase::Running => ui::footer()
                    .child(
                        ui::hint(
                            if self.in_repository {
                                "Portside is working in your repository. Do not change files there until it is done."
                            } else {
                                "Your own checkout is not touched. Portside works in a separate worktree."
                            },
                            cx,
                        )
                        .flex_1(),
                    )
                    .child(
                        Button::new("abort")
                            .label("Abort")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_abort(window, cx);
                            })),
                    ),
                Phase::Conflict(_) => ui::footer(),
                Phase::Resolving { .. } => {
                    ui::footer()
                        .child(
                            Button::new("options")
                                .label("Back to options")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.back_to_options(cx))),
                        )
                        .child(Button::new("abort").label("Abort backport").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.confirm_abort(window, cx);
                            },
                        )))
                        .child(div().flex_1())
                        .child(
                            Button::new("continue")
                                .primary()
                                .label("All resolved, continue")
                                .loading(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.continue_after_resolve(false, window, cx);
                                })),
                        )
                }
            })
            .into_any_element()
    }
}
