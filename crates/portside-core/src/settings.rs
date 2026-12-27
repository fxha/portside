use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::worktree::Lock;
use crate::{Error, Result};

pub const DEFAULT_BRANCH_TEMPLATE: &str = "backport/{source}-to-{target}";
const MAX_RECENT: usize = 8;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// Where commits are applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Workspace {
    /// A temporary worktree, so the user's checkout stays as it is.
    #[default]
    Worktree,
    /// The user's checkout, which has to be clean.
    Repository,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemePreference,
    /// Open the last used repository at startup instead of the default one.
    pub reopen_last_repository: bool,
    /// A repository to open at startup, or a folder in which to look for one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_repository: Option<PathBuf>,
    pub workspace: Workspace,
    /// Name of new backport branches, with `{source}` and `{target}`.
    pub branch_template: String,
    /// Add "(cherry picked from commit …)" to backported commits.
    pub note_origin: bool,
    /// Most recently used first.
    pub recent_repositories: Vec<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            reopen_last_repository: false,
            default_repository: None,
            workspace: Workspace::Worktree,
            branch_template: DEFAULT_BRANCH_TEMPLATE.to_owned(),
            note_origin: true,
            recent_repositories: Vec::new(),
        }
    }
}

impl Settings {
    /// `settings.toml` in the user's configuration directory.
    pub fn default_path() -> PathBuf {
        directory("PORTSIDE_CONFIG_DIR", |dirs| dirs.config_dir()).join("settings.toml")
    }

    /// Where the temporary worktrees go.
    pub fn default_worktree_root() -> PathBuf {
        directory("PORTSIDE_DATA_DIR", |dirs| dirs.data_local_dir()).join("worktrees")
    }

    /// Reads the settings. A missing file means default settings.
    pub fn load(path: &Path) -> Result<Self> {
        let error = |message: String| Error::Settings {
            path: path.to_owned(),
            message,
        };
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| error(e.message().to_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(error(e.to_string())),
        }
    }

    /// Waits until no other Portside window changes the settings in `path`, and
    /// keeps them from doing so until the result is dropped. None if the folder
    /// is not writable, in which case saving fails as well.
    #[must_use]
    pub fn lock(path: &Path) -> Option<impl Sized + use<>> {
        fs::create_dir_all(path.parent()?).ok()?;
        Lock::wait(&path.with_extension("toml.lock")).ok()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let io = |source| Error::Io {
            action: "Saving the settings",
            path: path.to_owned(),
            source,
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        let text = toml::to_string_pretty(self).expect("settings contain only plain values");
        // Renaming replaces the file in one step, so a crash cannot truncate it.
        let temporary = path.with_extension("toml.new");
        fs::write(&temporary, text).map_err(io)?;
        fs::rename(&temporary, path).map_err(io)
    }

    pub fn remember_repository(&mut self, path: &Path) {
        self.recent_repositories.retain(|recent| recent != path);
        self.recent_repositories.insert(0, path.to_owned());
        self.recent_repositories.truncate(MAX_RECENT);
    }

    pub fn forget_repository(&mut self, path: &Path) {
        self.recent_repositories.retain(|recent| recent != path);
    }
}

/// Fills in the template for new backport branches.
///
/// Slashes in the branch names become dashes, so that only the template
/// decides about the folders of the new branch.
pub fn branch_name(template: &str, source: &str, target: &str) -> String {
    let template = if template.trim().is_empty() {
        DEFAULT_BRANCH_TEMPLATE
    } else {
        template.trim()
    };
    let (source, target) = (source.replace('/', "-"), target.replace('/', "-"));
    // Split first: a source branch may itself contain the text "{target}".
    template
        .split("{source}")
        .map(|part| part.replace("{target}", &target))
        .collect::<Vec<_>>()
        .join(&source)
}

fn directory(variable: &str, choose: impl Fn(&ProjectDirs) -> &Path) -> PathBuf {
    if let Some(path) = std::env::var_os(variable).filter(|path| !path.is_empty()) {
        return path.into();
    }
    ProjectDirs::from("", "", "portside")
        .map(|dirs| choose(&dirs).to_owned())
        .unwrap_or_else(|| std::env::temp_dir().join("portside"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_follow_the_template() {
        assert_eq!(
            branch_name(DEFAULT_BRANCH_TEMPLATE, "feature/a", "release/1"),
            "backport/feature-a-to-release-1"
        );
        assert_eq!(
            branch_name("{target}/{source}", "team/a/b", "release"),
            "release/team-a-b"
        );
        assert_eq!(branch_name("bp-{target}", "a", "b"), "bp-b");
        assert_eq!(branch_name("  ", "a", "b"), "backport/a-to-b");
        assert_eq!(branch_name("{source}/{target}", "{target}", "b"), "{target}/b");
    }

    #[test]
    fn settings_survive_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/settings.toml");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());

        let mut settings = Settings {
            theme: ThemePreference::Dark,
            default_repository: Some("/work".into()),
            reopen_last_repository: true,
            workspace: Workspace::Repository,
            note_origin: false,
            ..Default::default()
        };
        settings.remember_repository(Path::new("/work/a"));
        settings.remember_repository(Path::new("/work/b"));
        settings.remember_repository(Path::new("/work/a"));
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.recent_repositories,
            [PathBuf::from("/work/a"), PathBuf::from("/work/b")]
        );
    }

    #[test]
    fn only_the_given_repository_is_forgotten() {
        let mut settings = Settings::default();
        for path in ["/work/a", "/work/a/nested", "/work/b"] {
            settings.remember_repository(Path::new(path));
        }
        settings.forget_repository(Path::new("/work/a"));
        settings.forget_repository(Path::new("/work/unknown"));
        assert_eq!(
            settings.recent_repositories,
            [PathBuf::from("/work/b"), PathBuf::from("/work/a/nested")]
        );
    }

    #[test]
    fn unknown_or_missing_keys_are_fine_but_broken_files_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "theme = \"light\"\nfuture = 1\n").unwrap();
        let settings = Settings::load(&path).unwrap();
        assert_eq!(settings.theme, ThemePreference::Light);
        assert_eq!(settings.workspace, Workspace::Worktree);
        assert!(settings.note_origin && !settings.reopen_last_repository);

        fs::write(&path, "theme = 3").unwrap();
        assert!(matches!(Settings::load(&path), Err(Error::Settings { .. })));
    }
}
