//! Where the user's files live.
//!
//! Resolution order for each value: environment variable, then the config
//! file (`WINMAC_CONFIG`, else `./winmac.toml`), then the default.
//! See `winmac.example.toml` at the repository root.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title.
    pub game_dir: Option<PathBuf>,
    /// Root for all derived data. Always outside the repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep (persistent local storage). Never
    /// inside the cache, which may be deleted at any time.
    pub data_dir: PathBuf,
    /// Other titles used to exercise platform-level code.
    pub test_titles: Vec<PathBuf>,
    /// The user's copy of AMD FidelityFX for PC (the folder with its
    /// upscaler DLL), which replaces a title's console build.
    pub fidelityfx_dir: Option<PathBuf>,
    /// The user's title profile (`crate::profile`). `WINMAC_TITLE_PROFILE` is
    /// read there, as it can also turn profiles off.
    pub title_profile: Option<PathBuf>,
    /// The config file that was read, if any.
    pub source: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    paths: FilePaths,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePaths {
    game_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    #[serde(default)]
    test_titles: Vec<PathBuf>,
    fidelityfx_dir: Option<PathBuf>,
    title_profile: Option<PathBuf>,
}

impl Config {
    /// Loads configuration from the environment and the config file.
    pub fn load() -> Result<Self> {
        let explicit = explicit_config_path(|k| std::env::var_os(k));
        let path = explicit
            .clone()
            .unwrap_or_else(|| PathBuf::from("winmac.toml"));
        let file = if path.is_file() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            Some((path, text))
        } else if let Some(p) = explicit {
            anyhow::bail!(
                "WINMAC_CONFIG points at {}, which does not exist",
                p.display()
            );
        } else {
            None
        };
        let (source, parsed) = match file {
            Some((path, text)) => {
                let parsed: FileConfig =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                (Some(path), parsed)
            }
            None => (None, FileConfig::default()),
        };
        Self::resolve(parsed.paths, source, |k| std::env::var_os(k))
    }

    fn resolve(
        file: FilePaths,
        source: Option<PathBuf>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self> {
        let env_path = |k: &str| {
            env(k)
                .filter(|v| !v.is_empty())
                .map(|v| normalize_host_path(PathBuf::from(v)))
        };
        let test_titles = match env("WINMAC_TEST_TITLES") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .map(normalize_host_path)
                .collect(),
            _ => file
                .test_titles
                .into_iter()
                .map(normalize_host_path)
                .collect(),
        };
        let cache_dir = env_path("WINMAC_CACHE_DIR")
            .or_else(|| file.cache_dir.map(normalize_host_path))
            .map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("WINMAC_DATA_DIR")
            .or_else(|| file.data_dir.map(normalize_host_path))
            .map_or_else(|| default_dir("data"), Ok)?;
        Ok(Config {
            game_dir: env_path("WINMAC_GAME_DIR").or_else(|| file.game_dir.map(normalize_host_path)),
            cache_dir,
            data_dir,
            test_titles,
            fidelityfx_dir: env_path("WINMAC_FIDELITYFX_DIR")
                .or_else(|| file.fidelityfx_dir.map(normalize_host_path)),
            title_profile: file.title_profile.map(normalize_host_path),
            source,
        })
    }

    /// Returns `<cache>/<sub>`, creating it, after checking the asset policy.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking the asset policy.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

/// Translates Wine drive paths (`Z:\...` and `C:\...` when `WINEPREFIX` is
/// set) into native macOS POSIX paths so native macOS tools share the exact
/// same config files and environment variables as Wine `winmac.exe`.
pub fn normalize_host_path(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        normalize_host_path_with(path, std::env::var_os("WINEPREFIX").as_deref())
    }
    #[cfg(not(target_os = "macos"))]
    {
        path
    }
}

#[cfg(any(target_os = "macos", test))]
fn normalize_host_path_with(path: PathBuf, wineprefix: Option<&std::ffi::OsStr>) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let bytes = text.as_bytes();
    if bytes.len() >= 3 && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/') {
        let drive = bytes[0].to_ascii_lowercase();
        let rest = text[2..].replace('\\', "/");
        if drive == b'z' {
            return PathBuf::from(rest);
        }
        if drive == b'c'
            && let Some(prefix) = wineprefix.filter(|v| !v.is_empty())
        {
            let trimmed = rest.trim_start_matches('/');
            return PathBuf::from(prefix).join("drive_c").join(trimmed);
        }
    }
    path
}

/// The config file explicitly named by the environment, if any. An empty
/// `WINMAC_CONFIG` means unset, like the other path variables.
fn explicit_config_path(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    env("WINMAC_CONFIG")
        .filter(|v| !v.is_empty())
        .map(|v| normalize_host_path(PathBuf::from(v)))
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `%LOCALAPPDATA%/winmac/<name>` (on macOS with `WINEPREFIX`, matches Wine's
/// `drive_c/users/<crossover|$USER>/AppData/Local/winmac/<name>`; elsewhere
/// the XDG or home cache).
fn default_dir(name: &str) -> Result<PathBuf> {
    default_dir_with(name, |k| std::env::var_os(k))
}

fn default_dir_with(
    name: &str,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf> {
    if let Some(local) = env("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Ok(normalize_host_path(PathBuf::from(local)).join("winmac").join(name));
    }
    #[cfg(target_os = "macos")]
    if let Some(prefix) = env("WINEPREFIX").filter(|v| !v.is_empty()) {
        let users = PathBuf::from(prefix).join("drive_c").join("users");
        let crossover = users.join("crossover");
        let user_dir = if crossover.is_dir() {
            crossover
        } else if let Some(u) = env("USER").filter(|v| !v.is_empty())
            && users.join(&u).is_dir()
        {
            users.join(u)
        } else {
            crossover
        };
        return Ok(user_dir
            .join("AppData")
            .join("Local")
            .join("winmac")
            .join(name));
    }
    let base = env("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("cannot determine a user directory; set WINMAC_CACHE_DIR and WINMAC_DATA_DIR")?;
    Ok(base.join("winmac").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn environment_overrides_file() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            cache_dir: Some("cache-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "WINMAC_GAME_DIR").then(|| OsString::from("from-env"));
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-env"));
        assert_eq!(cfg.cache_dir, PathBuf::from("cache-from-file"));
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "WINMAC_GAME_DIR").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-file"));
    }

    #[test]
    fn empty_test_titles_env_is_ignored() {
        let file = FilePaths {
            test_titles: vec!["from-file".into()],
            ..Default::default()
        };
        let env = |k: &str| (k == "WINMAC_TEST_TITLES").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.test_titles, vec![PathBuf::from("from-file")]);
    }

    #[test]
    fn test_titles_env_splits_paths() {
        let value = std::env::join_paths(["first", "second"]).unwrap();
        let file = FilePaths::default();
        let env = |k: &str| (k == "WINMAC_TEST_TITLES").then(|| value.clone());
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(
            cfg.test_titles,
            vec![PathBuf::from("first"), PathBuf::from("second")]
        );
    }

    #[test]
    fn empty_config_env_is_ignored() {
        let empty = |k: &str| (k == "WINMAC_CONFIG").then(OsString::new);
        assert_eq!(explicit_config_path(empty), None);
        let set = |k: &str| (k == "WINMAC_CONFIG").then(|| OsString::from("custom.toml"));
        assert_eq!(
            explicit_config_path(set),
            Some(PathBuf::from("custom.toml"))
        );
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../winmac.example.toml");
        let parsed: FileConfig = toml::from_str(text).unwrap();
        assert!(parsed.paths.game_dir.is_some());
    }

    #[test]
    fn cache_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        let cfg = Config {
            cache_dir: inside,
            ..Default::default()
        };
        assert!(cfg.cache_subdir("x").is_err());
    }

    #[test]
    fn data_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let cfg = Config {
            data_dir: inside,
            ..Default::default()
        };
        assert!(cfg.data_subdir("x").is_err());
    }

    #[test]
    fn wine_drive_paths_normalize_to_posix() {
        assert_eq!(
            normalize_host_path_with(PathBuf::from(r"Z:\Users\alice\Game"), None),
            PathBuf::from("/Users/alice/Game")
        );
        assert_eq!(
            normalize_host_path_with(
                PathBuf::from(r"C:\users\crossover\AppData\Local\winmac\cache"),
                Some(std::ffi::OsStr::new("/tmp/pfx"))
            ),
            PathBuf::from("/tmp/pfx/drive_c/users/crossover/AppData/Local/winmac/cache")
        );
        assert_eq!(
            normalize_host_path_with(PathBuf::from("/Users/alice/Game"), None),
            PathBuf::from("/Users/alice/Game")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn default_dir_uses_wineprefix_crossover_profile() {
        let dir = tempfile::tempdir().unwrap();
        let crossover = dir.path().join("drive_c/users/crossover");
        std::fs::create_dir_all(&crossover).unwrap();
        let pfx = dir.path().as_os_str().to_os_string();
        let got = default_dir_with("cache", |k| (k == "WINEPREFIX").then(|| pfx.clone())).unwrap();
        assert_eq!(got, crossover.join("AppData/Local/winmac/cache"));
    }
}
