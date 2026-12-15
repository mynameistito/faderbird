//! Shared file operations for persistent stores.
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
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

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("Invalid storage path")?;
    fs::create_dir_all(parent)?;
    let name = path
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
                if let Err(err) = written.and_then(|()| fs::rename(&tmp, path)) {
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
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;
    #[cfg(windows)]
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

    let Err(err) = symlink("missing.json", path) else {
        return Ok(true);
    };
    let unsupported = err.kind() == ErrorKind::Unsupported;
    #[cfg(windows)]
    let unsupported = unsupported || err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32);
    if unsupported {
        eprintln!("Skipping dangling link check: {err}");
        return Ok(false);
    }
    Err(err.into())
}
