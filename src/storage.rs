//! Shared file operations for persistent stores.
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// A missing link target must not be mistaken for a new, empty store.
pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Err(meta_err) if meta_err.kind() == ErrorKind::NotFound => Ok(None),
            Ok(_) => bail!("File link target is missing."),
            Err(meta_err) => Err(meta_err.into()),
        },
        Err(err) => Err(err.into()),
    }
}

// Follow the same link as a read, including relative targets and link chains.
fn linked_target(path: &Path) -> io::Result<Option<PathBuf>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_symlink() => {
            let target = path.canonicalize()?;
            if !target.symlink_metadata()?.is_file() {
                return Err(io::Error::other("Store link must point to a regular file"));
            }
            Ok(Some(target))
        }
        Ok(_) => Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_resolved(path, linked_target(path)?.as_deref(), bytes)
}

fn write_resolved(path: &Path, linked: Option<&Path>, bytes: &[u8]) -> Result<()> {
    let destination = linked.unwrap_or(path);
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("Invalid storage path")?;
    if linked.is_none() {
        fs::create_dir_all(parent)?;
    }
    let name = destination
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("store.json");
    let mut last_err = None;
    for _ in 0..8 {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let nonce = getrandom::u64().unwrap_or(0);
        let tmp = parent.join(format!(
            ".{name}.{}.{seq}.{nonce:016x}.tmp",
            std::process::id()
        ));
        match fs::File::create_new(&tmp) {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                // Close before rename or cleanup so Windows never rejects the handle.
                drop(file);
                let result = written.and_then(|()| {
                    // The link may have been removed or redirected during the write.
                    if linked_target(path)?.as_deref() != linked {
                        return Err(io::Error::other("Store link changed while saving"));
                    }
                    fs::rename(&tmp, destination)
                });
                if let Err(err) = result {
                    let _ = fs::remove_file(&tmp);
                    return Err(err.into());
                }
                return Ok(());
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => last_err = Some(err),
            Err(err) => return Err(err.into()),
        }
    }
    Err(last_err
        .map(anyhow::Error::from)
        .unwrap_or_else(|| anyhow::anyhow!("Could not allocate a temporary file")))
}

#[cfg(all(test, any(unix, windows)))]
pub(crate) fn try_dangling_link(path: &Path) -> Result<bool> {
    try_link(Path::new("missing.json"), path)
}

#[cfg(all(test, any(unix, windows)))]
fn try_link(target: &Path, path: &Path) -> Result<bool> {
    #[cfg(windows)]
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(target, path);
    #[cfg(windows)]
    let created = if path.parent().unwrap().join(target).is_dir() {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    };

    let Err(err) = created else {
        return Ok(true);
    };
    let unsupported = err.kind() == ErrorKind::Unsupported;
    #[cfg(windows)]
    let unsupported = unsupported || err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32);
    if unsupported {
        eprintln!("Skipping symlink check: {err}");
        return Ok(false);
    }
    Err(err.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_store_creates_parents_and_replaces_the_file_atomically() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = dir.path().join("new/store.json");
        write_atomic(&store, b"first")?;
        let original = dir.path().join("original");
        fs::hard_link(&store, &original)?;
        write_atomic(&store, b"second")?;
        assert_eq!(fs::read(original)?, b"first");
        assert_eq!(fs::read(&store)?, b"second");
        assert_eq!(fs::read_dir(store.parent().unwrap())?.count(), 1);
        Ok(())
    }

    #[test]
    fn removed_link_cancels_publication_and_cleans_up_the_staged_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("store.json");
        let target = dir.path().join("synced/data.json");
        write_atomic(&target, b"old")?;
        // Model a link removed after resolution, without racing a writer thread.
        let err = write_resolved(&path, Some(&target), b"new").unwrap_err();
        assert!(err.to_string().contains("link changed"));
        assert_eq!(fs::read(&target)?, b"old");
        assert_eq!(fs::read_dir(target.parent().unwrap())?.count(), 1);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn repeated_saves_follow_a_relative_link_into_another_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("store.json");
        let relative = Path::new("synced").join("data.json");
        let target = dir.path().join(&relative);
        write_atomic(&target, b"old")?;
        if !try_link(&relative, &path)? {
            return Ok(());
        }
        assert_eq!(read_optional(&path)?.unwrap(), b"old");
        for bytes in [b"one", b"two"] {
            write_atomic(&path, bytes)?;
            assert_eq!(fs::read_link(&path)?, relative);
            assert_eq!(read_optional(&path)?.unwrap(), bytes);
            assert_eq!(fs::read(&target)?, bytes);
            assert_eq!(fs::read_dir(target.parent().unwrap())?.count(), 1);
            assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        }
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn dangling_cyclic_and_directory_links_are_never_replaced() -> Result<()> {
        for target in ["missing.json", "store.json", "folder"] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("store.json");
            let folder = dir.path().join("folder");
            fs::create_dir(&folder)?;
            let target = Path::new(target);
            if !try_link(target, &path)? {
                return Ok(());
            }
            assert!(write_atomic(&path, b"new").is_err());
            assert_eq!(fs::read_link(&path)?, target);
            assert_eq!(fs::read_dir(dir.path())?.count(), 2);
            assert_eq!(fs::read_dir(folder)?.count(), 0);
        }
        Ok(())
    }
}
