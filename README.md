<p align="center">
  <img src="crates/portside/assets/icon/portside.svg" alt="Portside" width="96" height="96">
</p>
<h1 align="center">Portside</h1>
<p align="center">A desktop app that backports commits from one Git branch to another. Everything runs locally until you push the result.</p>

> [!NOTE]
> Portside is under active development and not yet stable.

How it works:

1. Open a repository and choose a source branch, the branch it is compared to and a target branch.
2. Choose which commits to backport. Merge commits are left out.
3. Portside creates a backport branch from the target and applies the commits one by one.
4. On a conflict, resolve it yourself, skip the commit or abort.
5. Push the backport branch and open the page for a pull request, if you like.

By default, Portside never touches your checkout. It works in a temporary Git worktree and removes it afterwards. Commits that change nothing on the target are skipped.

<table>
  <tr>
    <td align="center">
      <img src="docs/portside-ui-1.jpg" width="250" alt="Choose commits"/>
    </td>
    <td align="center">
      <img src="docs/portside-ui-2.jpg" width="250" alt="Conflict resolution"/>
    </td>
    <td align="center">
      <img src="docs/portside-ui-3.jpg" width="250" alt="Completion"/>
    </td>
  </tr>
</table>

### Working in the selected repository

In the settings, you can change "Apply commits in" to "Selected repository". Portside then switches your repository to the backport branch, which stays checked out after a successful backport. If you abort or an error occurs, it switches back to the branch you were on.

- A backport cannot start while there are modified, staged or untracked files, or while a merge, rebase or cherry-pick is in progress.
- Files that Git ignores are never committed, overwritten or deleted. If you stage one while resolving a conflict, Portside asks you to unstage it before it continues.
- If you check out another branch or move the backport branch in the meantime, Portside stops and leaves the repository as it is.
- Repositories with Git LFS, other Git filters, `working-tree-encoding`, a sparse checkout or files marked with `git update-index --assume-unchanged` or `--skip-worktree` need a separate worktree.
- If Portside is interrupted, for example by a crash, the repository stays on the backport branch.

### Pushing

"Push to origin" runs `git push` for the backport branch only, so your login, SSH configuration and hooks work as in a terminal. It needs the `git` command line and never replaces a different branch on the remote. Portside uses the first remote it finds in this order: `remote.pushDefault`, the one the target branch is on, `origin` or the only one there is.

After the push, "Create pull request" opens it in your browser, if supported. On GitHub and GitLab, the target branch is already filled in.

## Build and Run

```sh
cargo run --release
```

`portside <repository>` opens a repository directly. Without a path, Portside opens the default repository from the settings. You can also let it reopen the last one. If there is none to open, Portside lists the recent repositories and those in your default folder. You can also drop a folder onto the first screen to open it.

**Development dependencies:**

Building needs Rust 1.100 or later and a C compiler.

- On Linux, the development packages for `fontconfig`, `xkbcommon` (including `xkbcommon-x11`), Wayland and Vulkan driver are required.
- On Windows MSVC (Build Tools for Visual Studio) is required.

## Limits

- Portside does not sign commits or apply Git filters such as Git LFS. Git hooks only run when you push.
- Submodules are not initialized in the worktree. If both branches changed the same submodule, you choose the target's or the commit's version.
- Commit messages in another encoding are converted to UTF-8.
- Branches are used as they are locally. Fetch first if you need newer commits.

## Working Directory

| What | Location |
| --- | --- |
| Settings | `<config-directory>/portside/settings.toml` |
| Temporary worktrees | `<local-data-directory>/portside/worktrees/` |

"Open folder" next to "Workspace folder" in the settings shows the worktree folder in your file manager.

To use other folders, set the environment variables `PORTSIDE_CONFIG_DIR` and `PORTSIDE_DATA_DIR`.

## Development

- `crates/portside-core`: The Git part, without any user interface. `BackportSession` applies one commit per call.
- `crates/portside`: The user interface, built with [GPUI Kit](https://gpui-kit.com).

```sh
cargo test --workspace
```

The tests need the `git` command line. With `--features driver`, a debug build can be operated from a script through GPUI Kit's [driver](https://gpui-kit.com/docs/driver/).

To make a release, raise the version in `Cargo.toml` and run the "Release" workflow on GitHub.

## License

Portside is available under the [MIT License](LICENSE). The bundled fonts, Inter and JetBrains Mono, are under the SIL Open Font License, see `crates/portside/assets/fonts`.
