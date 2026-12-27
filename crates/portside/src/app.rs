use std::path::PathBuf;

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, TitleBar, WindowExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, ClickEvent, Context, Decorations, DragMoveEvent, Entity, ExternalPaths, FocusHandle, InputEvent as _,
    KeyBinding, Subscription, Window, actions, div, rems,
};
use portside_core::ThemePreference;

use crate::commits::{Commits, CommitsEvent};
use crate::completion::{Completion, NewBackport};
use crate::home::{Home, HomeEvent, Selection};
use crate::progress::{Progress, ProgressEvent};
use crate::settings::{Close, SettingsView};
use crate::state::AppState;
use crate::theme;
use crate::ui;

actions!(
    portside,
    [
        /// Go to the previous screen.
        Back,
        OpenRepository,
        OpenSettings,
        /// The highlighted button of the current screen.
        Primary,
        Quit,
        Reload,
    ]
);

const CONTEXT: &str = "Portside";

/// Cmd on macOS, Ctrl elsewhere.
macro_rules! shortcut {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Back, Some(CONTEXT)),
        KeyBinding::new(shortcut!("o"), OpenRepository, Some(CONTEXT)),
        KeyBinding::new(shortcut!(","), OpenSettings, Some(CONTEXT)),
        KeyBinding::new(shortcut!("enter"), Primary, Some(CONTEXT)),
        // A closed select would open instead.
        KeyBinding::new(shortcut!("enter"), Primary, Some("Portside > Select")),
        KeyBinding::new(shortcut!("q"), Quit, Some(CONTEXT)),
        KeyBinding::new(shortcut!("r"), Reload, Some(CONTEXT)),
        KeyBinding::new("f5", Reload, Some(CONTEXT)),
    ]);
}

enum Screen {
    Home,
    Commits(Entity<Commits>),
    Progress(Entity<Progress>),
    Completion(Entity<Completion>),
    Settings(Entity<SettingsView>),
}

/// The window's content: one screen at a time.
pub struct Portside {
    home: Entity<Home>,
    screen: Screen,
    /// Where the current backport was started.
    repository: PathBuf,
    focus: FocusHandle,
    screen_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Portside {
    pub fn new(open: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        theme::apply(AppState::global(cx).settings.theme, window, cx);
        let home = cx.new(|cx| Home::new(open, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&home, window, |this, _, event, window, cx| {
                let HomeEvent::Review(selection) = event;
                this.review(selection, window, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                if AppState::global(cx).settings.theme == ThemePreference::System {
                    theme::apply(ThemePreference::System, window, cx);
                }
            }),
        ];

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        if let Some(error) = AppState::global(cx).load_error() {
            let message = format!("{error}. Default settings are used.");
            window.defer(cx, |window, cx| {
                window.push_notification(Notification::warning(message).autohide(false), cx);
            });
        }

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut subscriptions = subscriptions;
        // A loading screen can replace the focused control, and shortcuts need a focused element.
        subscriptions.push(cx.on_focus_lost(window, |this, window, cx| this.focus.focus(window, cx)));
        Self {
            home,
            screen: Screen::Home,
            repository: PathBuf::new(),
            focus,
            screen_subscription: None,
            _subscriptions: subscriptions,
        }
    }

    fn go(&mut self, screen: Screen, subscription: Option<Subscription>, window: &mut Window, cx: &mut Context<Self>) {
        self.screen = screen;
        self.screen_subscription = subscription;
        // The focused control is gone, and shortcuts need a focused element.
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn go_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Screen::Home, None, window, cx);
        self.home.update(cx, |home, cx| home.reload(window, cx));
    }

    fn review(&mut self, selection: &Selection, window: &mut Window, cx: &mut Context<Self>) {
        self.repository = selection.repository.clone();
        let commits = cx.new(|cx| Commits::new(selection.clone(), window, cx));
        let subscription = cx.subscribe_in(&commits, window, Self::on_commits_event);
        self.go(Screen::Commits(commits), Some(subscription), window, cx);
    }

    fn on_commits_event(
        &mut self,
        commits: &Entity<Commits>,
        event: &CommitsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CommitsEvent::Back => self.go(Screen::Home, None, window, cx),
            CommitsEvent::Started => {
                let Some((session, target)) = commits.update(cx, |commits, _| commits.take_session()) else {
                    return;
                };
                let progress = cx.new(|cx| Progress::new(session, target.name.clone(), window, cx));
                let subscription = cx.subscribe_in(&progress, window, move |this, _, event, window, cx| {
                    let ProgressEvent::Finished(report) = event;
                    let completion =
                        cx.new(|_| Completion::new((**report).clone(), this.repository.clone(), target.clone()));
                    let subscription = cx.subscribe_in(&completion, window, |this, _, _: &NewBackport, window, cx| {
                        this.go_home(window, cx);
                    });
                    window.close_all_dialogs(cx);
                    this.go(Screen::Completion(completion), Some(subscription), window, cx);
                });
                self.go(Screen::Progress(progress), Some(subscription), window, cx);
            }
        }
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        // Elsewhere, leaving the screen would lose the selection or the running backport.
        if !matches!(self.screen, Screen::Home) {
            return;
        }
        self.home.update(cx, |home, _| home.cancel_review());
        let settings = cx.new(|cx| SettingsView::new(window, cx));
        let subscription = cx.subscribe_in(&settings, window, |this, _, _: &Close, window, cx| {
            this.go(Screen::Home, None, window, cx);
            this.home.update(cx, |home, cx| home.refresh_known(cx));
        });
        self.go(Screen::Settings(settings), Some(subscription), window, cx);
    }

    fn back(&mut self, _: &Back, _: &mut Window, cx: &mut Context<Self>) {
        match &self.screen {
            Screen::Commits(commits) => commits.update(cx, |commits, cx| commits.back(cx)),
            Screen::Settings(settings) => settings.update(cx, |settings, cx| settings.close(cx)),
            Screen::Home | Screen::Progress(_) | Screen::Completion(_) => {}
        }
    }

    fn primary(&mut self, _: &Primary, window: &mut Window, cx: &mut Context<Self>) {
        match &self.screen {
            Screen::Home => self.home.update(cx, |home, cx| home.primary(window, cx)),
            Screen::Commits(commits) => {
                commits.update(cx, |commits, cx| commits.start(window, cx));
            }
            Screen::Progress(progress) => {
                progress.update(cx, |progress, cx| progress.primary(window, cx));
            }
            Screen::Completion(completion) => {
                completion.update(cx, |completion, cx| completion.new_backport(cx));
            }
            Screen::Settings(_) => {}
        }
    }

    fn open_repository(&mut self, _: &OpenRepository, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.screen, Screen::Home) {
            self.home.update(cx, |home, cx| home.choose_folder(window, cx));
        }
    }

    fn reload(&mut self, _: &Reload, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.screen, Screen::Home) {
            self.home.update(cx, |home, cx| home.reload(window, cx));
        }
    }

    fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            cx.quit();
        }
    }

    /// Asks before a running backport is interrupted.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Whichever screen is shown: the removal started on the first one.
        if self.home.update(cx, |home, cx| home.quit_after_removal(cx)) {
            return false;
        }
        if let Screen::Commits(commits) = &self.screen {
            return commits.update(cx, |commits, cx| !commits.quit_after_start(cx));
        }
        let Screen::Progress(progress) = &self.screen else {
            return true;
        };
        if window.has_active_dialog(cx) {
            return false;
        }
        let progress = progress.clone();
        progress.update(cx, |progress, _| progress.check_committed());
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let consequence = progress.read(cx).abort_consequence();
            let progress = progress.clone();
            dialog
                .title("Abort the backport and quit?")
                .description(consequence)
                .ok_text("Abort and quit")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Keep going")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    // Quits once the worktree has been cleaned up.
                    cx.subscribe(&progress, |_, ProgressEvent::Finished(report), cx| {
                        // Otherwise the next screen says what is left to do.
                        if ui::left_behind(report).is_none() {
                            cx.quit();
                        }
                    })
                    .detach();
                    progress.update(cx, |progress, cx| progress.abort(cx));
                    true
                })
        });
        false
    }
}

impl Render for Portside {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Some Wayland desktops leave the title bar to the application.
        let needs_title_bar = matches!(window.window_decorations(), Decorations::Client { .. });
        let takes_drop =
            matches!(self.screen, Screen::Home) && !self.home.read(cx).is_removing() && !window.has_active_dialog(cx);
        let theme = cx.theme();
        v_flex()
            .size_full()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::primary))
            .on_action(cx.listener(Self::open_repository))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::reload))
            .on_action(cx.listener(Self::quit))
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .text_sm()
            .when(needs_title_bar, |this| {
                // Without this, its close button does not ask `may_close`.
                let close = cx.listener(|this, _: &ClickEvent, window, cx| {
                    if this.may_close(window, cx) {
                        window.remove_window();
                    }
                });
                this.child(TitleBar::new().on_close_window(close).child("Portside"))
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .justify_center()
                    .px_8()
                    .py_6()
                    .child(div().size_full().max_w(rems(52.)).map(|this| match &self.screen {
                        Screen::Home => this.child(self.home.clone()),
                        Screen::Commits(view) => this.child(view.clone()),
                        Screen::Progress(view) => this.child(view.clone()),
                        Screen::Completion(view) => this.child(view.clone()),
                        Screen::Settings(view) => this.child(view.clone()),
                    }))
                    .when(takes_drop, |this| {
                        this.on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                            this.home
                                .update(cx, |home, cx| home.open_dropped(paths.paths(), window, cx));
                        }))
                        .on_drag_move(|drag: &DragMoveEvent<ExternalPaths>, window, cx| {
                            // After a key press, GPUI ignores the pointer until the mouse moves, and
                            // does not count dragging a file as that. The drop would get lost.
                            if window.last_input_was_keyboard() {
                                let moved = drag.event.clone();
                                window.defer(cx, |window, cx| {
                                    window.dispatch_event(moved.to_platform_input(), cx);
                                });
                            }
                        })
                        .when(cx.has_active_drag(), |this| this.child(ui::drop_frame(cx)))
                    }),
            )
    }
}
