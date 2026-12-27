use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Div, Entity, EventEmitter, PathPromptOptions, SharedString, Subscription, Task, TestSupportExt as _,
    Window, div, rems,
};
use portside_core::{DEFAULT_BRANCH_TEMPLATE, ThemePreference, Workspace, branch_name};

use crate::home::short_path;
use crate::state::AppState;
use crate::ui;

const THEMES: [(&str, ThemePreference); 3] = [
    ("System", ThemePreference::System),
    ("Light", ThemePreference::Light),
    ("Dark", ThemePreference::Dark),
];

const WORKSPACES: [(&str, Workspace); 2] = [
    ("Separate worktree", Workspace::Worktree),
    ("Selected repository", Workspace::Repository),
];

type Choice = Entity<SelectState<SearchableVec<SharedString>>>;

pub struct Close;

impl EventEmitter<Close> for SettingsView {}

/// Every change is saved right away.
pub struct SettingsView {
    theme: Choice,
    workspace: Choice,
    repository: Entity<InputState>,
    template: Entity<InputState>,
    /// The default folder does not exist.
    missing: bool,
    /// None if the default folder is not being checked.
    folder_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = AppState::global(cx).settings.clone();
        let theme = choice(&THEMES, settings.theme, window, cx);
        let workspace = choice(&WORKSPACES, settings.workspace, window, cx);
        let path = settings.default_repository.as_deref().map(short_path);
        let repository = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("~/projects")
                .default_value(path.unwrap_or_default())
        });
        let template = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(DEFAULT_BRANCH_TEMPLATE)
                .default_value(settings.branch_template)
        });

        let subscriptions = vec![
            cx.subscribe_in(
                &theme,
                window,
                |_, _, event: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                    let SelectEvent::Confirm(Some(name)) = event else {
                        return;
                    };
                    if let Some((_, theme)) = THEMES.iter().find(|(known, _)| name == known) {
                        AppState::update(window, cx, |settings| settings.theme = *theme);
                    }
                },
            ),
            cx.subscribe_in(
                &workspace,
                window,
                |_, _, event: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                    let SelectEvent::Confirm(Some(name)) = event else {
                        return;
                    };
                    if let Some((_, workspace)) = WORKSPACES.iter().find(|(known, _)| name == known) {
                        AppState::update(window, cx, |settings| settings.workspace = *workspace);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(&repository, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let path = expand(input.read(cx).value().trim());
                    AppState::update(window, cx, |settings| settings.default_repository = path);
                    this.check_folder(cx);
                }
            }),
            cx.subscribe_in(&template, window, |_, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let template = input.read(cx).value().trim().to_owned();
                    AppState::update(window, cx, |settings| settings.branch_template = template);
                    cx.notify();
                }
            }),
            // The folder may have been created meanwhile.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.check_folder(cx);
                }
            }),
        ];
        let mut this = Self {
            theme,
            workspace,
            repository,
            template,
            missing: false,
            folder_task: None,
            _subscriptions: subscriptions,
        };
        this.check_folder(cx);
        this
    }

    /// Checks one folder at a time, as each check on a drive that hangs blocks a thread.
    fn check_folder(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(folder) = AppState::global(cx).settings.default_repository.clone() else {
            self.missing = false;
            return;
        };
        if self.folder_task.is_some() {
            return;
        }
        self.folder_task = Some(cx.spawn(async move |this, cx| {
            let checked = folder.clone();
            let missing = cx.background_spawn(async move { !checked.is_dir() }).await;
            let _ = this.update(cx, |this, cx| {
                this.folder_task = None;
                if AppState::global(cx).settings.default_repository.as_ref() == Some(&folder) {
                    this.missing = missing;
                    cx.notify();
                } else {
                    this.check_folder(cx);
                }
            });
        }));
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(Close);
    }

    fn open_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = AppState::global(cx).worktree_root.clone();
        // It does not exist before the first backport.
        match std::fs::create_dir_all(&folder) {
            Ok(()) => cx.open_with_system(&folder),
            Err(error) => {
                let message = format!("{} could not be created: {error}", short_path(&folder));
                window.push_notification(Notification::error(message), cx);
            }
        }
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                this.repository.update(cx, |input, cx| {
                    input.set_value(short_path(&path), window, cx);
                });
                AppState::update(window, cx, |settings| {
                    settings.default_repository = Some(path);
                });
                this.check_folder(cx);
            });
        })
        .detach();
    }
}

fn choice<T: PartialEq>(
    options: &[(&'static str, T)],
    current: T,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Choice {
    let selected = options.iter().position(|(_, value)| *value == current);
    let names: Vec<SharedString> = options.iter().map(|(name, _)| (*name).into()).collect();
    cx.new(|cx| {
        let selected = selected.map(IndexPath::new);
        SelectState::new(SearchableVec::new(names), selected, window, cx)
    })
}

/// Turns the text of the path field into a path, resolving `~`.
fn expand(text: &str) -> Option<PathBuf> {
    if text.is_empty() {
        return None;
    }
    let home = std::env::home_dir();
    Some(match (text.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => text.into(),
    })
}

/// A label with a description on the left and the control on the right.
fn row(name: &'static str, description: impl Into<SharedString>, cx: &App) -> Div {
    row_with(name, ui::hint(description, cx))
}

fn row_with(name: &'static str, description: impl IntoElement) -> Div {
    h_flex()
        .gap_6()
        .py_3()
        .child(v_flex().flex_1().min_w_0().child(ui::label(name)).child(description))
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let AppState {
            settings,
            worktree_root: worktrees,
            ..
        } = AppState::global(cx);
        let mono = cx.theme().mono_font_family.clone();
        let example = branch_name(&settings.branch_template, "feature/a", "release/1.0");
        let control = || div().w(rems(22.)).flex_shrink_0();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .pb_4()
                    .gap_1()
                    .child(
                        Button::new("close-settings")
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .tooltip("Back")
                            .accessibility_label("Back")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(ui::heading("Settings")),
            )
            .child(
                ui::scroll_body("settings-body")
                    .child(
                        row("Theme", "System follows your desktop", cx).child(
                            control().child(
                                Select::new(&self.theme)
                                    .id("theme")
                                    .accessibility_label("Theme"),
                            ),
                        ),
                    )
                    .child(
                        row(
                            "Reopen the last repository",
                            "Start with the repository you used last",
                            cx,
                        )
                        .child(
                            Checkbox::new("reopen-last")
                                .accessibility_label("Reopen the last repository")
                                .checked(settings.reopen_last_repository)
                                .on_click(cx.listener(|_, checked: &bool, window, cx| {
                                    let checked = *checked;
                                    AppState::update(window, cx, |settings| {
                                        settings.reopen_last_repository = checked;
                                    });
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        row_with(
                            "Default repository path",
                            if self.missing {
                                ui::hint("This folder does not exist", cx)
                                    .id("missing-folder")
                                    .test_support()
                                    .into_any_element()
                            } else if settings.reopen_last_repository {
                                ui::hint("Opened if there is no last repository. If it is a folder of repositories, they are listed on the first screen and under Change…", cx).into_any_element()
                            } else {
                                ui::hint("Opened at startup. If it is a folder of repositories, they are listed on the first screen and under Change…", cx).into_any_element()
                            },
                        )
                        .child(
                            control().child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.repository)
                                                .id("default-repository")
                                                .aria_label("Default repository path")
                                                .font_family(mono.clone()),
                                        ),
                                    )
                                    .child(
                                        Button::new("browse")
                                            .icon(IconName::FolderOpen)
                                            .tooltip("Choose a folder")
                                            .accessibility_label("Choose a folder")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.browse(window, cx);
                                            })),
                                    ),
                            ),
                        ),
                    )
                    .child(
                        row(
                            "Apply commits in",
                            match settings.workspace {
                                Workspace::Worktree => {
                                    "A temporary folder, so your checkout is never touched"
                                }
                                Workspace::Repository => {
                                    "Switches it to the backport branch. Not possible with uncommitted files"
                                }
                            },
                            cx,
                        )
                        .child(
                            control().child(
                                Select::new(&self.workspace)
                                    .id("workspace")
                                    .accessibility_label("Apply commits in"),
                            ),
                        ),
                    )
                    .child(
                        row(
                            "Workspace folder",
                            format!("Temporary worktrees are created in {}", short_path(worktrees)),
                            cx,
                        )
                        .child(
                            Button::new("open-workspace")
                                .icon(IconName::FolderOpen)
                                .label("Open folder")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_workspace(window, cx);
                                })),
                        ),
                    )
                    .child(
                        row(
                            "Backport branch name",
                            format!("For example {example}"),
                            cx,
                        )
                        .child(
                            control().child(
                                Input::new(&self.template)
                                    .id("branch-template")
                                    .aria_label("Backport branch name")
                                    .font_family(mono),
                            ),
                        ),
                    )
                    .child(
                        row(
                            "Note the original commit",
                            "Add “cherry picked from commit …” to messages by default",
                            cx,
                        )
                        .child(
                            Checkbox::new("default-note-origin")
                                .accessibility_label("Note the original commit")
                                .checked(settings.note_origin)
                                .on_click(cx.listener(|_, checked: &bool, window, cx| {
                                    let checked = *checked;
                                    AppState::update(window, cx, |settings| {
                                        settings.note_origin = checked;
                                    });
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        ui::hint(version(option_env!("PORTSIDE_COMMIT")), cx)
                            .id("version")
                            .test_support()
                            .pt_4()
                            .pb_2(),
                    ),
            )
    }
}

fn version(commit: Option<&str>) -> String {
    let version = env!("CARGO_PKG_VERSION");
    match commit {
        Some(commit) => format!("v{version} ({commit})"),
        None => format!("v{version}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_names_the_commit_if_it_is_known() {
        let number = env!("CARGO_PKG_VERSION");
        assert_eq!(version(None), format!("v{number}"));
        assert_eq!(version(Some("abc1234")), format!("v{number} (abc1234)"));
    }
}
