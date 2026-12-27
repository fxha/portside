use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, Size, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, ElementId, Entity, EventEmitter, PathPromptOptions, ScrollHandle,
    Subscription, Task, TestSupportExt as _, Window, div, px, relative, rems,
};
use portside_core::{BranchInfo, BranchRef, CommitList, Contents, EmptyReason, Leftover, Repo, UpstreamLag};

use crate::app::OpenSettings;
use crate::branches::BranchList;
use crate::state::AppState;
use crate::ui::{self, Failure, Tone};

/// The select for the reference is smaller than the others.
const REFERENCE_SIZE: Size = Size::Small;

/// What the user chose to backport.
#[derive(Clone)]
pub struct Selection {
    pub repository: PathBuf,
    pub source: BranchInfo,
    pub target: BranchInfo,
    pub list: CommitList,
    /// Git is set up to sign commits, which Portside cannot do.
    pub signs_commits: bool,
}

pub enum HomeEvent {
    Review(Box<Selection>),
}

impl EventEmitter<HomeEvent> for Home {}

struct Repository {
    path: PathBuf,
    name: String,
    branches: Vec<BranchInfo>,
    signs_commits: bool,
    leftovers: Vec<Leftover>,
}

struct Loaded {
    repository: Repository,
    source: Option<BranchRef>,
    reference: Option<BranchRef>,
}

pub struct Home {
    repository: Option<Repository>,
    /// Recent repositories that are gone.
    missing: Vec<PathBuf>,
    /// Repositories directly inside the default folder and not among the
    /// recent ones. None while Portside still looks for them.
    nearby: Option<Vec<PathBuf>>,
    nearby_folder: Option<PathBuf>,
    known_scroll: ScrollHandle,
    source: Entity<SelectState<BranchList>>,
    reference: Entity<SelectState<BranchList>>,
    target: Entity<SelectState<BranchList>>,
    lag: Option<UpstreamLag>,
    empty: Option<EmptyReason>,
    error: Option<Failure>,
    loading: bool,
    /// The repository being loaded, if it is not the one shown.
    opening: Option<PathBuf>,
    /// The leftover worktree being removed. Nothing else starts meanwhile.
    removing: Option<PathBuf>,
    /// The user wants to quit, but the removal is not done.
    quit_requested: bool,
    reviewing: bool,
    /// None if no check is running.
    known_task: Option<Task<()>>,
    load_task: Task<()>,
    review_task: Task<()>,
    lag_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Home {
    pub fn new(open: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut select = || {
            let none = BranchList::new(&[], Size::Medium);
            cx.new(|cx| SelectState::new(none, None, window, cx).searchable(true))
        };
        let (source, reference, target) = (select(), select(), select());
        let mut subscriptions: Vec<_> = [&source, &reference, &target]
            .map(|state| {
                cx.subscribe_in(state, window, |this, _, _: &SelectEvent<BranchList>, _, cx| {
                    this.selection_changed(cx);
                })
            })
            .into();
        // A drive may have been connected meanwhile. If one hangs, more checks would hang as well.
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.nearby.is_some() && this.known_task.is_none() {
                this.refresh_known(cx);
            }
        }));
        let mut this = Self {
            repository: None,
            missing: Vec::new(),
            nearby: None,
            nearby_folder: None,
            known_scroll: ScrollHandle::new(),
            source,
            reference,
            target,
            lag: None,
            empty: None,
            error: None,
            loading: false,
            opening: None,
            removing: None,
            quit_requested: false,
            reviewing: false,
            known_task: None,
            load_task: Task::ready(()),
            review_task: Task::ready(()),
            lag_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.open_first(open, window, cx);
        this
    }

    /// Opens the requested repository. Without one, the settings decide.
    fn open_first(&mut self, open: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = open {
            return self.load(path, window, cx);
        }
        let settings = &AppState::global(cx).settings;
        let last = settings.recent_repositories.first();
        let last = last.filter(|_| settings.reopen_last_repository).cloned();
        let candidates: Vec<_> = last.iter().chain(&settings.default_repository).cloned().collect();
        self.loading = last.is_some();
        self.opening = last;
        // Choosing another repository replaces this task.
        self.load_task = cx.spawn_in(window, async move |this, cx| {
            for path in candidates {
                let checked = path.clone();
                if cx.background_spawn(async move { is_repository(&checked) }).await {
                    let _ = this.update_in(cx, |this, window, cx| this.load(path, window, cx));
                    return;
                }
                // A repository that has been moved away is not worth an error at startup.
                let _ = this.update(cx, |this, cx| {
                    this.loading = false;
                    this.opening = None;
                    cx.notify();
                });
            }
            let _ = this.update(cx, |this, cx| this.refresh_known(cx));
        });
    }

    /// Checks which of the known repositories are there.
    pub fn refresh_known(&mut self, cx: &mut Context<Self>) {
        let settings = &AppState::global(cx).settings;
        let recent = settings.recent_repositories.clone();
        let folder = settings.default_repository.clone();
        if self.nearby_folder != folder {
            self.nearby = None;
            self.nearby_folder.clone_from(&folder);
        }
        if folder.is_none() {
            self.nearby = Some(Vec::new());
        }
        // A network drive can take its time.
        self.known_task = Some(cx.spawn(async move |this, cx| {
            let (missing, nearby) = cx
                .background_spawn(async move { find_known(&recent, folder.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.missing = missing;
                this.nearby = Some(nearby);
                this.known_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn nearby(&self) -> &[PathBuf] {
        self.nearby.as_deref().unwrap_or_default()
    }

    /// The repository itself is not touched.
    fn forget(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        AppState::update(window, cx, |settings| settings.forget_repository(path));
        self.error = None;
        if self.nearby().is_empty() {
            // It may be in the default folder.
            self.nearby = None;
        }
        self.refresh_known(cx);
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(repository) = &self.repository {
            return self.load(repository.path.clone(), window, cx);
        }
        self.error = None;
        self.refresh_known(cx);
    }

    pub fn open_dropped(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = paths.first() {
            return self.load(path.clone(), window, cx);
        }
        // A web link, for example.
        self.error = Some(Failure {
            message: "Only folders on this computer can be dropped here".into(),
            hint: None,
        });
        cx.notify();
    }

    pub fn is_removing(&self) -> bool {
        self.removing.is_some()
    }

    /// Presses the highlighted button.
    pub fn primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.repository.is_some() {
            self.review(window, cx);
        } else if !self.loading {
            self.choose_folder(window, cx);
        }
    }

    pub fn load(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.removing.is_some() {
            return;
        }
        self.cancel_review();
        let shown = self.repository.as_ref().map(|repository| &repository.path);
        self.opening = (shown != Some(&path)).then(|| path.clone());
        self.loading = true;
        self.error = None;
        let worktree_root = AppState::global(cx).worktree_root.clone();
        self.load_task = cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_spawn(async move { read_repository(&path, &worktree_root) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                this.opening = None;
                match loaded {
                    Ok(loaded) => this.show(loaded, window, cx),
                    Err(error) => this.error = Some(error.into()),
                }
                this.refresh_known(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn show(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        let Loaded {
            repository,
            source,
            reference,
        } = loaded;
        let path = repository.path.clone();
        let same = self.repository.as_ref().is_some_and(|old| old.path == path);
        let branches = &repository.branches;
        for (state, default, size) in [
            (&self.source, source, Size::Medium),
            (&self.reference, reference, REFERENCE_SIZE),
            (&self.target, None, Size::Medium),
        ] {
            // Reloading keeps what the user chose.
            let current = state.read(cx).selected_value().cloned().filter(|_| same);
            let value = current
                .filter(|value| branches.iter().any(|branch| branch.reference == *value))
                .or(default);
            state.update(cx, |state, cx| {
                state.set_items(BranchList::new(branches, size), window, cx);
                // Also ends a search, which the new items know nothing about. No branch has an
                // empty name, so that selects none.
                state.set_selected_value(&value.unwrap_or_default(), window, cx);
            });
        }
        self.repository = Some(repository);
        AppState::update(window, cx, |settings| settings.remember_repository(&path));
        self.selection_changed(cx);
    }

    /// Its result would not belong to what the user sees any more.
    pub fn cancel_review(&mut self) {
        self.review_task = Task::ready(());
        self.reviewing = false;
    }

    fn selection_changed(&mut self, cx: &mut Context<Self>) {
        self.cancel_review();
        self.lag_task = Task::ready(());
        self.empty = None;
        self.lag = None;
        self.error = None;
        if let (Some(repository), Some(target)) = (&self.repository, self.branch(&self.target, cx)) {
            let path = repository.path.clone();
            self.lag_task = cx.spawn(async move |this, cx| {
                let lag = cx
                    .background_spawn(async move { Repo::open(&path).ok()?.upstream_lag(&target.reference) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.lag = lag;
                    cx.notify();
                });
            });
        }
        cx.notify();
    }

    /// The name the lists show for `reference`.
    fn display_name<'a>(&'a self, reference: &'a BranchRef) -> &'a str {
        let mut branches = self.repository.iter().flat_map(|repository| &repository.branches);
        branches
            .find(|branch| branch.reference == *reference)
            .map_or_else(|| reference.name(), |branch| &branch.name)
    }

    fn branch(&self, state: &Entity<SelectState<BranchList>>, cx: &App) -> Option<BranchInfo> {
        let reference = state.read(cx).selected_value()?;
        let branches = &self.repository.as_ref()?.branches;
        branches.iter().find(|branch| branch.reference == *reference).cloned()
    }

    /// The chosen source, reference and target, or what is still missing.
    fn choice(&self, cx: &App) -> Result<[BranchInfo; 3], &'static str> {
        let source = self.branch(&self.source, cx).ok_or("Choose the branch to backport")?;
        let reference = self
            .branch(&self.reference, cx)
            .ok_or("Choose the branch to compare the source to")?;
        let target = self
            .branch(&self.target, cx)
            .ok_or("Choose the branch to backport to")?;
        if source.reference == target.reference {
            return Err("Source and target are the same branch");
        }
        Ok([source, reference, target])
    }

    /// Reads the commits and moves on to the next screen if there are any.
    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(repository), Ok([source, reference, target])) = (&self.repository, self.choice(cx)) else {
            return;
        };
        if self.reviewing || self.loading || self.removing.is_some() {
            return;
        }
        self.reviewing = true;
        self.empty = None;
        self.error = None;
        let path = repository.path.clone();
        let signs_commits = repository.signs_commits;
        self.review_task = cx.spawn_in(window, async move |this, cx| {
            let references = [&source, &reference, &target].map(|branch| branch.reference.clone());
            let list = cx
                .background_spawn({
                    let path = path.clone();
                    let [source, reference, target] = references.clone();
                    async move { Repo::open(&path)?.commits_to_backport(&source, &reference, &target) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.reviewing = false;
                match list {
                    Ok(list) => match list.empty_reason(&references[0], &references[1]) {
                        Some(reason) => this.empty = Some(reason),
                        None => cx.emit(HomeEvent::Review(Box::new(Selection {
                            repository: path,
                            source,
                            target,
                            list,
                            signs_commits,
                        }))),
                    },
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.removing.is_some() {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open repository".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = paths.await else { return };
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Some(paths)) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.load(path, window, cx);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    this.error = Some(Failure {
                        message: format!("The folder dialog could not be opened: {error}").into(),
                        hint: Some("Start Portside with a path: portside <repository>".into()),
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn confirm_leftover_removal(&mut self, leftover: Leftover, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let this = this.clone();
            let leftover = leftover.clone();
            dialog
                .title("Remove the leftover worktree?")
                .description(
                    v_flex()
                        .gap_2()
                        .child(ui::mono(leftover.path.display().to_string(), cx))
                        .child(removal_consequence(leftover.contents)),
                )
                .ok_text("Remove worktree")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .cancel_text("Cancel")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let leftover = leftover.clone();
                    let _ = this.update(cx, |this, cx| this.remove_leftover(leftover, window, cx));
                    true
                })
        });
    }

    fn remove_leftover(&mut self, leftover: Leftover, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = &self.repository else {
            return;
        };
        if self.removing.is_some() {
            return;
        }
        let path = repository.path.clone();
        let root = AppState::global(cx).worktree_root.clone();
        self.cancel_review();
        // Its result would clear the error of a removal that fails.
        self.load_task = Task::ready(());
        self.loading = false;
        self.error = None;
        self.removing = Some(leftover.path.clone());
        // Deleting a large worktree takes a while.
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { Repo::open(&path)?.remove_leftover(&root, &leftover) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.removing = None;
                let quit = std::mem::take(&mut this.quit_requested);
                match result {
                    Ok(()) if quit => cx.quit(),
                    Ok(()) => this.reload(window, cx),
                    // Stays open, so that the user learns about it.
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Quits as soon as the leftover worktree is gone. Returns whether one is
    /// being removed.
    pub fn quit_after_removal(&mut self, cx: &mut Context<Self>) -> bool {
        self.quit_requested = self.removing.is_some();
        cx.notify();
        self.quit_requested
    }

    fn render_repository(&self, repository: &Repository, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .gap_3()
            .px_3()
            .py_2p5()
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .child(Icon::new(IconName::Folder).text_color(theme.primary))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(ui::label(repository.name.clone()))
                    .child(
                        ui::mono(short_path(&repository.path), cx)
                            .text_xs()
                            .truncate()
                            .text_color(theme.muted_foreground),
                    ),
            )
            .child(
                Button::new("reload")
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .tooltip("Reload branches")
                    .accessibility_label("Reload branches")
                    .loading(self.loading)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            )
            .child(self.render_change_menu(cx))
    }

    /// Known repositories first, so the folder dialog is rarely needed.
    fn render_change_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = self.repository.as_ref().map(|repository| &repository.path);
        let current = self.opening.as_ref().or(shown);
        let recent: Vec<_> = AppState::global(cx)
            .settings
            .recent_repositories
            .iter()
            .filter(|path| Some(*path) != current && !self.missing.contains(path))
            .cloned()
            .collect();
        let nearby: Vec<_> = self
            .nearby()
            .iter()
            .filter(|path| Some(*path) != current && !recent.contains(path))
            .cloned()
            .collect();
        let this = cx.weak_entity();
        Button::new("change-repository")
            .label("Change…")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |mut menu, _, _| {
                for (title, paths) in [("Recent", &recent), ("In your default folder", &nearby)] {
                    if paths.is_empty() {
                        continue;
                    }
                    menu = menu.label(title);
                    for path in paths {
                        let (this, path) = (this.clone(), path.clone());
                        menu = menu.item(PopupMenuItem::new(short_path(&path)).on_click(move |_, window, cx| {
                            let path = path.clone();
                            let _ = this.update(cx, |this, cx| this.load(path, window, cx));
                        }));
                    }
                    menu = menu.separator();
                }
                let this = this.clone();
                menu.item(PopupMenuItem::new("Open folder…").on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.choose_folder(window, cx));
                }))
            })
    }

    /// The known repositories, or an introduction if there are none.
    fn render_start(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let error = self.error.as_ref().map(|error| {
            // Outside of the scrolling part, as a long list would hide it.
            div().flex_shrink_0().pt_4().child(ui::failure("home-error", error, cx))
        });
        let open_folder = Button::new("open-repository")
            .primary()
            .label("Open folder…")
            .on_click(cx.listener(|this, _, window, cx| this.choose_folder(window, cx)));
        let recent = AppState::global(cx).settings.recent_repositories.clone();
        let screen = v_flex().size_full();
        if recent.is_empty() && self.nearby.as_ref().is_some_and(Vec::is_empty) {
            return screen
                .child(render_header(""))
                .child(ui::scroll_body("home-body").child(render_introduction(open_folder, cx)))
                .children(error)
                .into_any_element();
        }
        let recent: Vec<_> = recent
            .iter()
            .enumerate()
            .map(|(ix, path)| self.render_recent(ix, path, cx))
            .collect();
        let looking = self.nearby.is_none().then(|| render_looking(cx));
        let nearby: Vec<_> = self
            .nearby()
            .iter()
            .enumerate()
            .map(|(ix, path)| inset(self.render_open_button(("nearby", ix), path, cx)).into_any_element())
            .chain(looking)
            .collect();
        let sections = [("Recent", recent), ("In your default folder", nearby)];
        screen
            .child(render_header("Open a repository"))
            .child(
                ui::scroll_body("home-body")
                    .track_scroll(&self.known_scroll)
                    .gap_5()
                    .children(
                        sections
                            .into_iter()
                            .filter(|(_, rows)| !rows.is_empty())
                            .map(|(title, rows)| render_section(title, rows, &self.known_scroll, window, cx)),
                    ),
            )
            .children(error)
            .child(
                ui::footer()
                    .pt_4()
                    .child(ui::hint("Or drop a folder here", cx).flex_1())
                    .child(open_folder),
            )
            .into_any_element()
    }

    fn render_recent(&self, ix: usize, path: &PathBuf, cx: &mut Context<Self>) -> AnyElement {
        let row = if self.missing.contains(path) {
            h_flex()
                .id(("missing", ix))
                .test_support()
                .size_full()
                .px_3()
                .pr_12()
                .child(render_known(path, true, cx))
                .into_any_element()
        } else {
            let open = self.render_open_button(("recent", ix), path, cx).pr_11();
            inset(open).into_any_element()
        };
        let forgotten = path.clone();
        let remove = Button::new(("forget", ix))
            .ghost()
            .small()
            .icon(IconName::Close)
            .text_color(cx.theme().muted_foreground)
            .tooltip("Remove from the list")
            .accessibility_label("Remove from the list")
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // The next row has moved here since the first click.
                if event.click_count() == 1 {
                    this.forget(&forgotten, window, cx);
                }
            }));
        // Lies on the row, so that all of it is highlighted, but is not part of its button.
        let remove = h_flex()
            .absolute()
            .top_0()
            .right_2()
            .h_full()
            .child(div().block_mouse_except_scroll().child(remove));
        div().relative().size_full().child(row).child(remove).into_any_element()
    }

    fn render_open_button(&self, id: impl Into<ElementId>, path: &Path, cx: &mut Context<Self>) -> Button {
        let opened = path.to_owned();
        Button::new(id)
            .ghost()
            .size_full()
            .px_2()
            .accessibility_label(format!("Open {}", short_path(path)))
            .on_click(cx.listener(move |this, _, window, cx| this.load(opened.clone(), window, cx)))
            .child(render_known(path, false, cx))
    }

    fn render_branches(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let select = |state: &Entity<SelectState<BranchList>>, placeholder: &'static str| {
            Select::new(state)
                .font_family(mono.clone())
                .placeholder(placeholder)
                .search_placeholder("Search branches")
                .highlight_matches(true)
                .menu_max_h(rems(24.))
                .empty(|_, cx| {
                    ui::hint("No branch matches", cx)
                        .id("no-branch-matches")
                        .test_support()
                        .py_6()
                        .text_center()
                })
        };
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(ui::label("Source branch").flex_1())
                            .child(ui::hint("compared to", cx))
                            .child(
                                div().w(rems(18.)).child(
                                    select(&self.reference, "Reference branch")
                                        .id("reference")
                                        .with_size(REFERENCE_SIZE)
                                        // Long names need more room than the select has here.
                                        .menu_width(rems(32.))
                                        .accessibility_label("Reference branch"),
                                ),
                            ),
                    )
                    .child(
                        select(&self.source, "Choose a branch")
                            .id("source")
                            .accessibility_label("Source branch"),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(ui::label("Target branch"))
                    .child(
                        select(&self.target, "Choose a branch")
                            .id("target")
                            .accessibility_label("Target branch"),
                    )
                    .when_some(self.lag.as_ref(), |this, lag| {
                        this.child(ui::notice(
                            "lag",
                            Tone::Warning,
                            format!(
                                "Your local branch is {} behind {}",
                                ui::count(lag.commits, "commit"),
                                self.display_name(&lag.upstream)
                            ),
                            Some("Pull it first or choose the remote branch as the target.".into()),
                            cx,
                        ))
                    }),
            )
    }

    fn render_leftovers(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let leftovers = self.repository.iter().flat_map(|r| &r.leftovers);
        leftovers
            .enumerate()
            .map(|(ix, leftover)| {
                let branch = leftover.branch.as_deref().unwrap_or("an unknown branch");
                let removal = leftover.clone();
                let path = leftover.path.clone();
                ui::notice(
                    "leftover",
                    Tone::Warning,
                    format!("The backport on {branch} was interrupted"),
                    Some(match leftover.contents.map(unsaved_work) {
                        None => "Its worktree could not be checked and may contain uncommitted changes.".into(),
                        Some(work) if work.is_empty() => {
                            "Its worktree was not cleaned up. The branch is not affected.".into()
                        }
                        Some(work) => format!("Its worktree still has {}.", work.join(" and ")).into(),
                    }),
                    cx,
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_shrink_0()
                        .child(
                            Button::new(("open-leftover", ix))
                                .small()
                                .label("Open folder")
                                .on_click(move |_, _, cx| cx.open_with_system(&path)),
                        )
                        .child(
                            Button::new(("remove-leftover", ix))
                                .small()
                                .label("Remove…")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_leftover_removal(removal.clone(), window, cx);
                                })),
                        ),
                )
                .into_any_element()
            })
            .collect()
    }

    fn render_empty(&self, reason: EmptyReason, cx: &App) -> impl IntoElement {
        let name = |state| self.branch(state, cx).map(|b| b.name).unwrap_or_default();
        let (source, reference) = (name(&self.source), name(&self.reference));
        let (message, detail) = match reason {
            EmptyReason::SameBranch => (
                format!("{source} is compared to itself"),
                "Compare it to the branch it was created from.",
            ),
            EmptyReason::AlreadyMerged => (
                format!("{reference} already contains every commit of {source}"),
                "If it was merged, compare it to a branch that does not have these commits yet, such as an older release.",
            ),
            EmptyReason::OnlyMergeCommits => (
                format!("{source} only adds merge commits to {reference}"),
                "Merge commits are not backported.",
            ),
        };
        ui::notice("empty", Tone::Info, message, Some(detail.into()), cx)
    }
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path = |path: &Path, cx: &App| ui::mono(short_path(path), cx).max_w_full();
        if let Some(removing) = &self.removing {
            return ui::loading("removing", "Removing the leftover worktree", cx)
                .child(path(removing, cx))
                .when(self.quit_requested, |this| {
                    this.child("Portside quits once it is gone.")
                })
                .into_any_element();
        }
        if let Some(opening) = &self.opening {
            // Keeps a way out, as reading a repository can hang on a network drive.
            let path = path(opening, cx);
            let menu = self.render_change_menu(cx);
            let loading = ui::loading("opening", "Opening the repository", cx)
                .flex_1()
                .min_h_0()
                .child(path)
                .child(menu);
            return v_flex()
                .size_full()
                .child(render_header("New backport"))
                .child(loading)
                .into_any_element();
        }
        let Some(repository) = &self.repository else {
            return self.render_start(window, cx);
        };
        let choice = self.choice(cx);
        let summary = match &choice {
            Ok([source, _, target]) => ui::route(&source.name, &target.name, cx).into_any_element(),
            Err(missing) => div()
                .text_color(cx.theme().muted_foreground)
                .child(*missing)
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(render_header("New backport"))
            .child(
                ui::scroll_body("home-body")
                    .gap_5()
                    .child(self.render_repository(repository, cx))
                    .children(self.render_leftovers(cx))
                    .map(|this| {
                        if repository.branches.is_empty() {
                            this.child(ui::notice(
                                "no-branches",
                                Tone::Info,
                                "This repository has no commits yet",
                                None,
                                cx,
                            ))
                        } else {
                            this.child(self.render_branches(cx))
                        }
                    })
                    .when_some(self.empty, |this, reason| this.child(self.render_empty(reason, cx)))
                    .when_some(self.error.as_ref(), |this, error| {
                        this.child(ui::failure("home-error", error, cx))
                    }),
            )
            .child(
                ui::footer().child(div().flex_1().min_w_0().child(summary)).child(
                    Button::new("review")
                        .primary()
                        .label("Review commits")
                        .loading(self.reviewing)
                        .disabled(choice.is_err() || self.loading)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.review(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

/// Work in a leftover worktree that exists nowhere else.
fn unsaved_work(contents: Contents) -> Vec<String> {
    let mut work = Vec::new();
    if contents.changed_files > 0 {
        let files = ui::count(contents.changed_files, "file");
        work.push(format!("{files} with uncommitted changes"));
    }
    if contents.lost_commits > 0 {
        let commits = ui::count(contents.lost_commits, "commit");
        work.push(format!("{commits} without a branch"));
    }
    work
}

/// What removing a leftover worktree would destroy.
fn removal_consequence(contents: Option<Contents>) -> String {
    let Some(contents) = contents else {
        return "Its contents could not be checked. Uncommitted changes in it would be lost.".to_owned();
    };
    let mut lost = unsaved_work(contents);
    if contents.ignored_files {
        lost.push("files that Git ignores".to_owned());
    }
    if lost.is_empty() {
        "It contains no uncommitted changes.".to_owned()
    } else {
        format!("This will be lost: {}.", lost.join(", "))
    }
}

/// A bordered list of repositories below its title.
fn render_section(
    title: &'static str,
    rows: Vec<AnyElement>,
    scroll: &ScrollHandle,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let border = cx.theme().border;
    let rows: Vec<_> = rows
        .into_iter()
        .enumerate()
        .map(|(ix, row)| {
            ui::revealed_row((title, ix), scroll, window, cx)
                .h(px(ui::ROW_HEIGHT))
                .when(ix > 0, |this| this.border_t_1().border_color(border))
                .child(row)
        })
        .collect();
    v_flex().flex_shrink_0().gap_1p5().child(ui::hint(title, cx)).child(
        v_flex()
            .border_1()
            .border_color(border)
            .rounded(cx.theme().radius_lg)
            .overflow_hidden()
            .children(rows),
    )
}

/// Leaves room for the focus ring, which the border of the list would cut off.
fn inset(button: Button) -> impl IntoElement {
    div().size_full().p_1().child(button)
}

/// The name and the path of a repository in one line.
fn render_known(path: &Path, missing: bool, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let (icon, color) = if missing {
        (IconName::FolderX, theme.warning)
    } else {
        (IconName::Folder, theme.primary)
    };
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    h_flex()
        .w_full()
        .min_w_0()
        .gap_3()
        .child(Icon::new(icon).flex_shrink_0().text_color(color))
        .child(
            ui::label(name.into_owned())
                .flex_shrink_0()
                .max_w(relative(0.5))
                .truncate()
                .when(missing, |this| this.text_color(muted)),
        )
        .child(
            ui::mono(short_path(path), cx)
                .text_xs()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(muted),
        )
        .when(missing, |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.warning)
                    .child("Not found"),
            )
        })
}

/// Stands in for the repositories in the default folder.
fn render_looking(cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .id("looking")
        .test_support()
        .size_full()
        .px_3()
        .gap_3()
        .text_color(theme.muted_foreground)
        .child(Spinner::new().color(theme.primary))
        .child("Looking for repositories")
        .into_any_element()
}

/// What Portside does, for someone who has not opened a repository yet.
fn render_introduction(open_folder: Button, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .id("introduction")
        .test_support()
        // Unlike centering, this does not cut off the top in a small window.
        .my_auto()
        .flex_shrink_0()
        .items_center()
        .gap_6()
        .child(
            v_flex()
                .items_center()
                .gap_1()
                .child(Icon::new(IconName::GitBranch).large().text_color(theme.primary))
                .child(ui::heading("Backport commits"))
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child("Copy commits from one branch to another."),
                ),
        )
        .child(render_branch_picture(cx))
        .child(
            v_flex()
                .items_center()
                .gap_2()
                .child(open_folder)
                .child(ui::hint("Or drop a repository here", cx)),
        )
}

/// Two commits of one branch and their copies on another.
fn render_branch_picture(cx: &App) -> impl IntoElement {
    const WIDTH: f32 = 340.;
    const BRANCHES: [(&str, f32); 2] = [("feature", 20.), ("release", 70.)];
    const LINE_START: f32 = 80.;
    const SHARED: f32 = 120.;
    const BACKPORTED: [f32; 2] = [190., 260.];
    const RADIUS: f32 = 6.;
    let theme = cx.theme();
    let commit = |x: f32, y: f32, color| {
        div()
            .absolute()
            .left(px(x - RADIUS))
            .top(px(y - RADIUS))
            .size(px(2. * RADIUS))
            .rounded_full()
            .bg(color)
    };
    let branch = |(name, y): (&'static str, f32)| {
        div()
            .child(
                ui::mono(name, cx)
                    .absolute()
                    .left_0()
                    .top(px(y - 10.))
                    .line_height(px(20.))
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .absolute()
                    .left(px(LINE_START))
                    .right_0()
                    .top(px(y - 1.))
                    .h(px(2.))
                    .bg(theme.input),
            )
            .child(commit(SHARED, y, theme.input))
            .children(BACKPORTED.map(|x| commit(x, y, theme.primary)))
    };
    let [(_, from), (_, to)] = BRANCHES;
    let copy = |x: f32| {
        div()
            .absolute()
            .left(px(x))
            .top(px(from + RADIUS + 4.))
            .h(px(to - from - 2. * (RADIUS + 4.)))
            .border_l_1()
            .border_dashed()
            .border_color(theme.primary)
    };
    div()
        .relative()
        .w(px(WIDTH))
        .h(px(90.))
        .children(BRANCHES.map(branch))
        .children(BACKPORTED.map(copy))
}

fn render_header(title: &'static str) -> impl IntoElement {
    h_flex().pb_4().child(ui::heading(title).flex_1()).child(
        Button::new("settings")
            .ghost()
            .icon(IconName::Settings)
            .tooltip_with_action("Settings", &OpenSettings, Some("Portside"))
            .accessibility_label("Settings")
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(OpenSettings), cx);
            }),
    )
}

fn read_repository(path: &Path, worktree_root: &Path) -> portside_core::Result<Loaded> {
    let repo = Repo::open(path)?;
    let branches = repo.branches()?;
    let reference = repo.default_reference(&branches);
    let short_name = |reference: &BranchRef| {
        branches
            .iter()
            .find(|branch| branch.reference == *reference)
            .map(|branch| branch.short_name.as_str())
    };
    // The branch being worked on is the most likely one to backport.
    let source = repo
        .current_branch()
        .filter(|branch| reference.as_ref().and_then(short_name) != short_name(branch));
    Ok(Loaded {
        source,
        reference,
        repository: Repository {
            path: repo.path().to_owned(),
            name: repo.name(),
            signs_commits: repo.signs_commits(),
            leftovers: repo.leftover_worktrees(worktree_root)?,
            branches,
        },
    })
}

fn is_repository(path: &Path) -> bool {
    // `.git` is a file in linked worktrees and submodules.
    path.join(".git").exists()
}

/// The recent repositories that are gone, and the other ones in the default folder.
fn find_known(recent: &[PathBuf], folder: Option<&Path>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // The default folder can be reached through a link, but opening a repository resolves it.
    let resolved: Vec<_> = recent.iter().flat_map(|path| path.canonicalize()).collect();
    let is_recent = |path: &PathBuf| path.canonicalize().is_ok_and(|path| resolved.contains(&path));
    let missing = recent.iter().filter(|path| !is_repository(path)).cloned().collect();
    let nearby = folder.map(|folder| repositories_in(folder, |path| !is_recent(path)));
    (missing, nearby.unwrap_or_default())
}

fn repositories_in(folder: &Path, wanted: impl Fn(&PathBuf) -> bool) -> Vec<PathBuf> {
    const LIMIT: usize = 20;
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_repository(path) && wanted(path))
        .collect();
    found.sort();
    found.truncate(LIMIT);
    found
}

/// The path with the home directory written as `~`.
pub fn short_path(path: &Path) -> String {
    std::env::home_dir()
        .and_then(|home| {
            let rest = path.strip_prefix(home).ok()?;
            Some(Path::new("~").join(rest).display().to_string())
        })
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_a_removal_destroys_is_named() {
        let mut contents = Contents::default();
        assert_eq!(
            removal_consequence(Some(contents)),
            "It contains no uncommitted changes."
        );
        contents.lost_commits = 1;
        assert_eq!(
            removal_consequence(Some(contents)),
            "This will be lost: 1 commit without a branch."
        );
        contents.changed_files = 2;
        contents.ignored_files = true;
        assert_eq!(
            removal_consequence(Some(contents)),
            "This will be lost: 2 files with uncommitted changes, 1 commit without a branch, files that Git ignores."
        );
        assert!(removal_consequence(None).contains("could not be checked"));
    }
}
