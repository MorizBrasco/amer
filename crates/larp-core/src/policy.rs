// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Rule #1, enforced at runtime: game-derived data never lands in the repo.
//!
//! Everything larp produces from the user's files (converted assets,
//! prepared images, shader caches, crash dumps) is as much "from the game"
//! as the files themselves. Every tool that writes such output must call
//! [`ensure_outside_repo`] on the destination first.

use std::path::{Component, Path, PathBuf};

/// Marker file at the root of the source tree.
pub const ROOT_MARKER: &str = ".larp-root";

/// The source tree this binary was compiled from (omitted from release binaries so builder paths never embed).
#[cfg(any(test, debug_assertions))]
fn compiled_workspace_root() -> Option<PathBuf> {
    // crates/larp-core -> workspace root
    Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."))
}

#[cfg(not(any(test, debug_assertions)))]
fn compiled_workspace_root() -> Option<PathBuf> {
    None
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the larp source tree \
         ({root}). Keep game files, caches and outputs outside the repository"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Returns `Ok` only if `path` is outside every larp source tree.
///
/// `path` does not have to exist yet. Two checks are made:
/// 1. it is not below the source tree this binary was built from;
/// 2. none of its ancestors contains the [`ROOT_MARKER`] file (catches
///    other clones/copies of the repository).
pub fn ensure_outside_repo(path: &Path) -> Result<(), PolicyError> {
    let resolved = resolve(path)?;

    if let Some(workspace_root) = compiled_workspace_root()
        && let Ok(root) = std::fs::canonicalize(workspace_root)
        && root.join(ROOT_MARKER).is_file()
        && resolved.starts_with(&root)
    {
        return Err(PolicyError::InsideRepo {
            path: path.to_path_buf(),
            root,
        });
    }

    for ancestor in resolved.ancestors() {
        if ancestor.join(ROOT_MARKER).is_file() {
            return Err(PolicyError::InsideRepo {
                path: path.to_path_buf(),
                root: ancestor.to_path_buf(),
            });
        }
    }
    Ok(())
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the
/// rest, so that paths which do not exist yet can still be compared.
fn resolve(path: &Path) -> Result<PathBuf, PolicyError> {
    resolve_by(path, &|existing| std::fs::canonicalize(existing))
}

fn resolve_by(path: &Path, canonical: &dyn Fn(&Path) -> std::io::Result<PathBuf>) -> Result<PathBuf, PolicyError> {
    // Windows cannot say it for a drive its mount manager does not know, a RAM disk for example. What is there is taken as it is then.
    let canonicalize = |existing: &Path| match canonical(existing) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound && existing.exists() => std::path::absolute(existing),
        done => done,
    };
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
        match canonicalize(existing) {
            Ok(mut out) => {
                // A parent step can bring us back to an existing directory.
                // Follow links there before checking the resulting ancestors.
                let mut recheck = false;
                for component in rest.into_iter().rev() {
                    if component == Component::ParentDir {
                        out.pop();
                        recheck = true;
                    } else {
                        out.push(component);
                        if recheck {
                            match canonicalize(&out) {
                                Ok(canon) => out = canon,
                                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                    recheck = false
                                }
                                Err(source) => return Err(PolicyError::Io { path: out, source }),
                            }
                        }
                    }
                }
                return Ok(out);
            }
            // The last component may be `..` (after a directory that does
            // not exist), which `file_name` does not return.
            Err(source) => match (existing.parent(), existing.components().next_back()) {
                (Some(parent), Some(last)) => {
                    rest.push(last);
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

#[cfg(test)]
mod tests {
    use super::{PolicyError, ROOT_MARKER, ensure_outside_repo, resolve_by};
    use crate::Scratch;
    use std::path::Path;

    fn inside(path: &Path) -> bool {
        matches!(
            ensure_outside_repo(path),
            Err(PolicyError::InsideRepo { .. })
        )
    }

    #[test]
    fn the_tree_this_was_built_from_is_refused() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(inside(here));
        assert!(inside(&here.join("src").join("policy.rs")));
        assert!(inside(&here.join("not").join("there").join("yet")));
        assert!(inside(
            &here.join("..").join("..").join("target").join("cache")
        ));
    }

    #[test]
    fn a_path_outside_any_tree_is_allowed_whether_or_not_it_exists() {
        let scratch = Scratch::new("outside");
        ensure_outside_repo(&scratch.0).unwrap();
        ensure_outside_repo(&scratch.0.join("not").join("there").join("yet")).unwrap();
    }

    #[test]
    fn a_drive_windows_cannot_name_is_as_good_as_any() {
        const INCORRECT_FUNCTION: i32 = 1;
        let scratch = Scratch::new("drive");
        let fails = |_: &Path| Err(std::io::Error::from_raw_os_error(INCORRECT_FUNCTION));
        for path in [scratch.0.clone(), scratch.0.join("not").join("there").join("yet")] {
            assert_eq!(resolve_by(&path, &fails).unwrap(), path);
        }
        // One that is not there at all is said so.
        let gone = |_: &Path| Err(std::io::ErrorKind::NotFound.into());
        assert!(matches!(resolve_by(&scratch.0, &gone), Err(PolicyError::Io { .. })));
    }

    #[test]
    fn another_copy_of_the_tree_is_refused_by_its_marker() {
        let scratch = Scratch::new("copy");
        let copy = scratch.0.join("copy");
        std::fs::create_dir_all(copy.join("crates")).unwrap();
        std::fs::write(copy.join(ROOT_MARKER), b"").unwrap();
        assert!(inside(&copy));
        assert!(inside(&copy.join("crates")));
        assert!(inside(&copy.join("target").join("cache").join("ab")));
        ensure_outside_repo(&scratch.0.join("beside")).unwrap();
        // A directory named like the marker is not the marker.
        let other = scratch.0.join("other");
        std::fs::create_dir_all(other.join(ROOT_MARKER)).unwrap();
        ensure_outside_repo(&other.join("cache")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_after_a_missing_directory_still_resolve_to_the_marked_tree() {
        let scratch = Scratch::new("alias");
        let copy = scratch.0.join("copy");
        std::fs::create_dir_all(copy.join("child")).unwrap();
        std::fs::write(copy.join(ROOT_MARKER), b"").unwrap();
        std::os::unix::fs::symlink(copy.join("child"), scratch.0.join("alias")).unwrap();
        assert!(inside(&scratch.0.join("missing/../alias/cache")));
        assert!(inside(&scratch.0.join("missing/../alias/../cache")));
    }

    #[test]
    fn parent_steps_after_a_missing_directory_are_followed() {
        let scratch = Scratch::new("dots");
        let copy = scratch.0.join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join(ROOT_MARKER), b"").unwrap();

        // Out of the copy and back to the scratch directory.
        ensure_outside_repo(&scratch.0.join("missing").join("..").join("cache")).unwrap();
        ensure_outside_repo(&copy.join("missing").join("..").join("..").join("cache")).unwrap();
        // From outside into the copy.
        let into = scratch
            .0
            .join("missing")
            .join("..")
            .join("copy")
            .join("cache");
        assert!(inside(&into));
        assert!(inside(
            &copy.join("missing").join("deeper").join("..").join("..")
        ));
        assert!(inside(&copy.join("missing").join(".").join("cache")));
    }
}
