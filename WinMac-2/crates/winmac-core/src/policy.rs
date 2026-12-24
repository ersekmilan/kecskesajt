//! Rule #1, enforced at runtime: game-derived data never lands in the repo.
//!
//! Everything WinMac produces from the user's files (converted assets,
//! prepared images, shader caches, crash dumps) is as much "from the game"
//! as the files themselves. Every tool that writes such output must call
//! [`ensure_outside_repo`] on the destination first. The static half of the
//! rule is `cargo xtask policy`, which checks what git tracks.

use std::path::{Component, Path, PathBuf};

/// Marker file at the root of the source tree.
pub const ROOT_MARKER: &str = ".winmac-root";

/// The source tree this binary was compiled from.
fn compiled_workspace_root() -> PathBuf {
    // crates/winmac-core -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the WinMac source tree \
         ({root}). Keep game files, caches and outputs outside the repository \
         (see docs/asset-policy.md)"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// WinMac's macOS launch scripts place the gitignored Wine prefix at
/// `<repo>/target/wineprefix-play`, where Wine stores `C:\users\...\AppData\Local\winmac`.
/// Native macOS offline prebuilding accesses that same `drive_c` path directly.
fn is_gitignored_wineprefix_drive_c(resolved: &Path, repo_root: &Path) -> bool {
    let Ok(rel) = resolved.strip_prefix(repo_root) else {
        return false;
    };
    let mut comps = rel.components();
    matches!(
        (comps.next(), comps.next(), comps.next()),
        (
            Some(Component::Normal(t)),
            Some(Component::Normal(p)),
            Some(Component::Normal(d)),
        ) if t == "target"
            && p.to_str().is_some_and(|s| s.starts_with("wineprefix"))
            && d == "drive_c"
    )
}

/// Returns `Ok` only if `path` is outside every WinMac source tree (except
/// WinMac's own gitignored `<repo>/target/wineprefix*/drive_c/...` prefix).
///
/// `path` does not have to exist yet. Two checks are made:
/// 1. it is not below the source tree this binary was built from;
/// 2. none of its ancestors contains the [`ROOT_MARKER`] file (catches
///    other clones/copies of the repository).
pub fn ensure_outside_repo(path: &Path) -> Result<(), PolicyError> {
    let resolved = resolve(path)?;

    // Check the innermost enclosing `.winmac-root` first so a checkout nested
    // inside another WinMac checkout can still use its own gitignored
    // `<repo>/target/wineprefix*/drive_c/...` prefix while still rejecting a
    // clone nested inside `drive_c`.
    for ancestor in resolved.ancestors() {
        if ancestor.join(ROOT_MARKER).is_file() {
            if is_gitignored_wineprefix_drive_c(&resolved, ancestor) {
                return Ok(());
            }
            return Err(PolicyError::InsideRepo {
                path: path.to_path_buf(),
                root: ancestor.to_path_buf(),
            });
        }
    }

    if let Ok(root) = std::fs::canonicalize(compiled_workspace_root())
        && root.join(ROOT_MARKER).is_file()
        && resolved.starts_with(&root)
        && !is_gitignored_wineprefix_drive_c(&resolved, &root)
    {
        return Err(PolicyError::InsideRepo {
            path: path.to_path_buf(),
            root,
        });
    }
    Ok(())
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the
/// rest, so that paths which do not exist yet can still be compared.
fn resolve(path: &Path) -> Result<PathBuf, PolicyError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };

    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => {
                let mut out = canon;
                for component in rest.iter().rev() {
                    out.push(component);
                }
                return Ok(normalize(&out));
            }
            Err(source) => match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_os_string());
                    existing = parent;
                }
                // `file_name()` is None for a trailing `..`; keep it so `normalize` resolves it.
                (Some(parent), None) if existing.ends_with("..") => {
                    rest.push("..".into());
                    existing = parent;
                }
                _ => {
                    return Err(PolicyError::Io {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            },
        }
    }
}

/// Removes `.` and resolves `..` lexically (only used on the non-existing tail).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_inside_this_repo() {
        let inside = compiled_workspace_root().join("cache").join("textures");
        assert!(matches!(
            ensure_outside_repo(&inside),
            Err(PolicyError::InsideRepo { .. })
        ));
        let sneaky = std::env::temp_dir().join("..").join("x"); // sanity: no panic
        let _ = ensure_outside_repo(&sneaky);
    }

    #[test]
    fn rejects_dotdot_escapes_back_into_repo() {
        let root = compiled_workspace_root();
        let path = root
            .join("crates")
            .join("..")
            .join("not-yet-created")
            .join("out");
        assert!(ensure_outside_repo(&path).is_err());
    }

    #[test]
    fn rejects_other_clones_via_marker() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(ROOT_MARKER), "").unwrap();
        assert!(ensure_outside_repo(&tmp.path().join("cache")).is_err());
    }

    #[test]
    fn accepts_gitignored_wineprefix_drive_c() {
        let p = compiled_workspace_root()
            .join("target")
            .join("wineprefix-play")
            .join("drive_c")
            .join("users/crossover/AppData/Local/winmac/cache/shaders");
        assert!(ensure_outside_repo(&p).is_ok());
    }

    #[test]
    fn rejects_other_paths_under_target() {
        let root = compiled_workspace_root();
        assert!(matches!(
            ensure_outside_repo(&root.join("target").join("should-not-write")),
            Err(PolicyError::InsideRepo { .. })
        ));
        assert!(matches!(
            ensure_outside_repo(&root.join("target").join("wineprefix-play").join("other")),
            Err(PolicyError::InsideRepo { .. })
        ));
        assert!(matches!(
            ensure_outside_repo(
                &root
                    .join("target")
                    .join("wineprefix-play")
                    .join("drive_c")
                    .join("..")
                    .join("..")
                    .join("escape")
            ),
            Err(PolicyError::InsideRepo { .. })
        ));
    }

    #[test]
    fn accepts_nested_checkout_wineprefix_drive_c() {
        let outer = tempfile::tempdir().unwrap();
        std::fs::write(outer.path().join(ROOT_MARKER), "").unwrap();
        let inner = outer.path().join("nested-pr");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join(ROOT_MARKER), "").unwrap();
        let cache = inner
            .join("target")
            .join("wineprefix-play")
            .join("drive_c")
            .join("users/crossover/AppData/Local/winmac/cache/metal");
        assert!(ensure_outside_repo(&cache).is_ok());
    }

    #[test]
    fn rejects_nested_checkout_outside_drive_c() {
        let outer = tempfile::tempdir().unwrap();
        std::fs::write(outer.path().join(ROOT_MARKER), "").unwrap();
        let inner = outer.path().join("nested-pr");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join(ROOT_MARKER), "").unwrap();
        assert!(matches!(
            ensure_outside_repo(&inner.join("cache")),
            Err(PolicyError::InsideRepo { .. })
        ));
        assert!(matches!(
            ensure_outside_repo(&inner.join("target").join("other")),
            Err(PolicyError::InsideRepo { .. })
        ));
    }

    #[test]
    fn rejects_clone_inside_wineprefix_drive_c() {
        let outer = tempfile::tempdir().unwrap();
        std::fs::write(outer.path().join(ROOT_MARKER), "").unwrap();
        let sneaky = outer
            .path()
            .join("target")
            .join("wineprefix-play")
            .join("drive_c")
            .join("inner-repo");
        std::fs::create_dir_all(&sneaky).unwrap();
        std::fs::write(sneaky.join(ROOT_MARKER), "").unwrap();
        assert!(matches!(
            ensure_outside_repo(&sneaky.join("cache")),
            Err(PolicyError::InsideRepo { .. })
        ));
    }

    #[test]
    fn accepts_unrelated_directories() {
        let tmp = tempfile::tempdir().unwrap();
        ensure_outside_repo(&tmp.path().join("does").join("not").join("exist")).unwrap();
    }

    #[test]
    fn resolves_dot_dot_in_a_path_that_does_not_exist_yet() {
        let base = std::env::temp_dir().join("winmac-policy-no-such");
        let path = base.join("a").join("..").join("b");
        let resolved = resolve(&path).expect("a `..` in the missing tail must resolve lexically");
        assert_eq!(resolved, resolve(&base.join("b")).unwrap());
    }
}
