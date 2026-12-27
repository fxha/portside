# Portside: notes for coding agents

Portside is a desktop app that backports commits from one Git branch to another. [README.md](README.md) describes what it does for the user, its limits and what is needed to build it. Read it before changing behaviour, and update it when behaviour changes.

## Commands

```sh
cargo test --workspace                                   # needs the `git` command line
cargo test -p portside-core --test checkout              # one test file
cargo test -p portside a_conflict_is_resolved            # tests by name
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

Run the tests, Clippy and the format check before you call a change finished. GitHub runs the same checks for every pull request, see [ci.yml](.github/workflows/ci.yml).

To start the app without touching the settings of the person you work for:

```sh
PORTSIDE_CONFIG_DIR=/tmp/portside/config PORTSIDE_DATA_DIR=/tmp/portside/data cargo run -- /path/to/repository
```

Use a throwaway repository for this, never a real one. With `--features driver`, a debug build can be operated by a script, including clicks and screenshots, see GPUI Kit's [driver](https://gpui-kit.com/docs/driver/).

## Structure

| Path | Content |
| --- | --- |
| `crates/portside-core` | The Git part. Synchronous, knows nothing about the interface. |
| `src/backport.rs` | `BackportSession`, which applies one commit per call and stops at conflicts |
| `src/worktree.rs`, `src/checkout.rs` | The two places to work in: a temporary worktree or the user's own checkout |
| `src/push.rs` | Runs the installed `git push` and finds the page for a pull request |
| `src/error.rs` | Every error, with its message and a hint |
| `crates/portside` | The interface, built with GPUI Kit |
| `src/app.rs` | The window: which screen is shown, shortcuts, quitting |
| `src/home.rs`, `commits.rs`, `progress.rs`, `completion.rs`, `settings.rs` | One screen each. They report to `app.rs` with events. |
| `src/ui.rs` | Pieces shared by the screens |
| `src/state.rs` | The settings in memory. Change them only with `AppState::update`. |
| `themes/portside.json`, `src/theme.rs` | All colours, for light and dark |

## Do not lose the user's work

This is the most important rule. Portside works in repositories with changes that may exist nowhere else.

- In the user's checkout, never overwrite or delete anything Git could not bring back. That includes ignored files, untracked files, and changes `git status` does not show.
- If a start fails, a backport is aborted or the app quits, put everything back: branch, checkout and worktree. If that is not possible, say so instead of ignoring the error.
- Only delete a worktree folder inside Portside's own folder, and only if Portside created it. The record in the lock file next to the worktree proves that, its name does not. Never delete a lock file, as another window could be about to use it. A leftover one can contain work.
- `libgit2` differs from `git`. For example, it does not run filters or hooks, sign commits or support `working-tree-encoding`. Refuse what would go wrong with `Error::NeedsWorktree`.
- Before a running backport changes anything, check that its branch is checked out at the expected commit (`expect_head`).
- Never force a push.

## Code

- Use `git2` for everything except pushing. Pushing uses the installed `git`, so that the user's login and SSH set-up work.
- Pass existing branches as `BranchRef`, the full name. `BranchInfo::name` is only for display, as a local and a remote branch can share it.
- Git work that can take noticeable time runs on a background thread (`cx.background_spawn`). Before using a result, check that it still fits what the screen shows.
- Report failures as `portside_core::Error`, with a message a developer understands and, if there is something to do about it, a hint. In libgit2 calls, name the failed step with `.during("…")`. Use `expect` only for what cannot happen.
- Avoid new dependencies. Their licenses have to be accepted in `about.toml`, or the release fails. Do not add debug info for dependencies to the profiles in `Cargo.toml`.
- Comments say why, not what. Text in the code and the interface is English, in plain words and sentence case.

## Interface

- Desktop only, flat, with rounded corners inside a normal square window. No gradients.
- Inter for text, the mono font (`ui::mono`) for branches, hashes and paths. Orange is the main colour.
- Every change has to work in light and dark, and in the smallest window (620 × 520). Buttons stay visible there: long content goes into `ui::scroll_body`, buttons into `ui::footer`.
- Take colours from the theme, never write them into a screen.
- Everything has to work with the keyboard. Ctrl+Enter (Cmd+Enter on macOS) presses the highlighted button. Give buttons that only have an icon an `accessibility_label`.
- Look at the running app after a visual change. The tests do not notice bad colours or cut-off text.

## Tests

- Fix a bug by first writing a test that fails because of it.
- Core tests (`crates/portside-core/tests`) use real repositories from `common::Fixture` and check the result with `git`, not with Portside's own code. Test both `Workspace::Worktree` and `Workspace::Repository` where it matters.
- Interface tests (`crates/portside/src/tests.rs`) click through the real window. They find elements by `id`; an element that is not a control needs `.test_support()` for that.
- Tests must not depend on the developer's Git configuration or change anything outside their temporary folder. Create repositories and run `git` through the fixtures. The core fixture also hides the configuration from libgit2, the one for the interface does not.

## Commits

Short subject in the imperative, such as "Stop cutting off focus rings at the sides". If needed, a body that explains the reason.
