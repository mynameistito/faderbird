use anyhow::{Context, Result, ensure};
use std::{env, fs, path::PathBuf, process::Command};

fn bundled() -> Result<PathBuf> {
    let path = env::current_exe()?
        .canonicalize()?
        .with_file_name(format!("faderbird-cli{}", env::consts::EXE_SUFFIX));
    ensure!(path.is_file(), "Reinstall Faderbird with the bundled CLI");
    Ok(path)
}
fn installed() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        // Only the public copy looks up its desktop in the standard location.
        // Do not claim or update it from an unrelated side-by-side installation.
        let standard =
            PathBuf::from(env::var_os("LOCALAPPDATA").context("Local app data unavailable")?)
                .join(r"Programs\Faderbird\Faderbird.exe");
        let current = env::current_exe()?.canonicalize()?;
        ensure!(
            standard
                .canonicalize()
                .is_ok_and(|p| p.as_os_str().eq_ignore_ascii_case(current.as_os_str())),
            "Install the public command from the standard Windows installation. Use Open CLI in this copy."
        );
    }
    Ok(PathBuf::from(
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .context("Home directory not found")?,
    )
    .join(".local")
    .join("bin")
    .join(format!("faderbird{}", env::consts::EXE_SUFFIX)))
}
pub fn available() -> bool {
    let Ok(dest) = installed() else { return false };
    #[cfg(windows)]
    {
        let Ok(source) = bundled() else { return false };
        owned_command(&dest, &source, &receipt()).unwrap_or(false)
    }
    #[cfg(unix)]
    {
        dest.canonicalize().is_ok_and(|p| {
            env::current_exe()
                .and_then(fs::canonicalize)
                .is_ok_and(|desktop| desktop == p)
        }) && bundled().is_ok()
    }
}

pub fn should_update() -> bool {
    available() || installed().is_ok_and(|p| legacy_cli(&p).is_some())
}

// Only migrate a recognizable copy of our own previous console command.
fn legacy_cli(dest: &std::path::Path) -> Option<PathBuf> {
    let path = dest.with_file_name(format!("voxarcctl{}", env::consts::EXE_SUFFIX));
    let mark = "VoxArc CLI   •   voxarcctl <command> [options] [--json]".as_bytes();
    (path.symlink_metadata().ok()?.is_file()
        && fs::read(&path).ok()?.windows(mark.len()).any(|b| b == mark))
    .then_some(path)
}

#[cfg(unix)]
pub fn dispatch() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let mut args = env::args_os().skip(1).peekable();
    if let Some(first) = args.peek() {
        let arg = first.to_string_lossy();
        if !arg.starts_with('-') || matches!(&*arg, "--help" | "-h" | "--version" | "--json") {
            return Err(Command::new(bundled()?).args(args).exec().into());
        }
    }
    Ok(())
}
#[cfg(windows)]
fn receipt() -> PathBuf {
    crate::model::Session::path().with_file_name("cli.sha256")
}

#[cfg(windows)]
fn owned_command(
    dest: &std::path::Path,
    source: &std::path::Path,
    receipt: &std::path::Path,
) -> Result<bool> {
    use sha2::{Digest, Sha256};
    if !dest.symlink_metadata()?.is_file() {
        return Ok(false);
    }
    let bytes = fs::read(dest)?;
    if fs::read(receipt).is_ok_and(|digest| digest == Sha256::digest(&bytes)[..]) {
        return Ok(true);
    }
    Ok(bytes == fs::read(source)?)
}

#[cfg(windows)]
fn stage_command(dest: &std::path::Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut temp =
        tempfile::NamedTempFile::new_in(dest.parent().context("Invalid command folder")?)?;
    temp.write_all(bytes)?;
    Ok(temp)
}

// Retire only the image we actually verified. A path check followed by
// replace-on-rename could overwrite a different program installed in between.
#[cfg(windows)]
fn retire_command(
    dest: &std::path::Path,
    receipt: &std::path::Path,
) -> Result<tempfile::NamedTempFile> {
    use sha2::{Digest, Sha256};
    use std::{
        io::Read,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FileDispositionInfo, SetFileInformationByHandle,
    };
    let mut file = fs::File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dest)
        .context("Close other Faderbird CLI sessions before updating")?;
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular file at {}",
        dest.display()
    );
    let mut old = Vec::new();
    file.read_to_end(&mut old)?;
    ensure!(
        fs::read(receipt).is_ok_and(|digest| digest == Sha256::digest(&old)[..]),
        "Another faderbird.exe exists at {}",
        dest.display()
    );
    let backup = stage_command(dest, &old)?;
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the exclusive file handle and the disposition structure both
    // remain live for this synchronous call. Only this handle is marked.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(backup)
}

#[cfg(windows)]
fn install_command(
    dest: &std::path::Path,
    source: &std::path::Path,
    receipt: &std::path::Path,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(source)?;
    let dir = receipt.parent().context("Invalid receipt folder")?;
    fs::create_dir_all(dir)?;
    let proof = stage_command(receipt, &Sha256::digest(&bytes))?;
    let temp = stage_command(dest, &bytes)?;
    if !dest.try_exists()? {
        temp.persist_noclobber(dest)?;
    } else if !dest.symlink_metadata()?.is_file() || fs::read(dest)? != bytes {
        let backup = retire_command(dest, receipt)?;
        publish_upgrade(dest, temp, backup)?;
    }
    proof.persist(receipt)?;
    Ok(())
}

#[cfg(windows)]
fn publish_upgrade(
    dest: &std::path::Path,
    temp: tempfile::NamedTempFile,
    backup: tempfile::NamedTempFile,
) -> Result<()> {
    if let Err(err) = temp.persist_noclobber(dest) {
        // Never clobber a concurrent install, even during rollback.
        if let Err(restore) = backup.persist_noclobber(dest) {
            let (_, path) = restore.file.keep()?;
            anyhow::bail!(
                "Could not update faderbird.exe: {err}. Previous command saved at {}",
                path.display()
            );
        }
        return Err(err.into());
    }
    Ok(())
}

fn same_command_folder(entry: &std::path::Path, folder: &std::path::Path) -> bool {
    if !cfg!(windows) {
        return entry == folder;
    }
    // Compare Windows path components without probing every PATH directory.
    // The configured directory may mix slashes or end in a separator.
    entry.components().count() == folder.components().count()
        && entry
            .components()
            .zip(folder.components())
            .all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
}

pub fn install() -> Result<String> {
    #[cfg(windows)]
    let source = bundled()?;
    let dest = installed()?;
    let folder = dest.parent().context("Invalid command folder")?;
    fs::create_dir_all(folder)?;
    #[cfg(windows)]
    install_command(&dest, &source, &receipt())?;
    #[cfg(unix)]
    {
        bundled()?;
        let desktop = env::current_exe()?.canonicalize()?;
        if !dest.try_exists()? {
            std::os::unix::fs::symlink(desktop, &dest)?;
        } else {
            ensure!(
                dest.canonicalize()? == desktop,
                "Another faderbird command is installed"
            );
        }
    }
    // A help string can suggest an upgrade, but cannot prove ownership of a user file.
    let on_path = env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|p| same_command_folder(&p, folder)));
    Ok(if on_path {
        "Installed faderbird for your account.".into()
    } else {
        format!(
            "Installed at {}. Add its folder to your user PATH for other terminals.",
            dest.display()
        )
    })
}
pub fn open() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/usr/bin/osascript")
        .args(["-e", "on run argv", "-e", r#"tell application "Terminal" to do script ((quoted form of (item 1 of argv)) & " shell")"#, "-e", "end run", "--"])
        .arg(bundled()?)
        .output()?;
        ensure!(
            output.status.success(),
            "Terminal automation failed. Check System Settings → Privacy & Security → Automation. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    #[cfg(target_os = "linux")]
    Command::new("x-terminal-emulator")
        .arg("-e")
        .arg(bundled()?)
        .arg("shell")
        .spawn()?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Request a real console even when Faderbird was launched from a terminal.
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        Command::new(bundled()?)
            .arg("shell")
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn command_folder_accepts_windows_path_spelling() {
        let folder = PathBuf::from(r"C:\Users\A Name\.local/bin");
        for path in [
            r"C:\Users\A Name\.local\bin",
            r"c:/users/A Name/.LOCAL/bin/",
            r"C:\Users\A Name\.local\bin\",
        ] {
            assert!(same_command_folder(path.as_ref(), &folder), "{path}");
        }
        for path in [
            r"C:\Users\A Name\.local",
            r"D:\Users\A Name\.local\bin",
            r"C:\Users\A Name\.local\bin\subfolder",
            r"C:\Users\A Name\.local\binary",
        ] {
            assert!(!same_command_folder(path.as_ref(), &folder), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn command_folder_keeps_unix_path_case() {
        let folder = PathBuf::from("/home/User/.local/bin");
        assert!(same_command_folder(
            "/home/User/.local/bin/".as_ref(),
            &folder
        ));
        assert!(!same_command_folder(
            "/home/user/.local/bin".as_ref(),
            &folder
        ));
    }

    #[cfg(windows)]
    #[test]
    fn another_command_can_claim_the_name_during_an_upgrade() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("faderbird.exe");
        let source = dir.path().join("faderbird-cli.exe");
        let receipt = dir.path().join("cli.sha256");
        fs::write(&source, b"first")?;
        install_command(&dest, &source, &receipt)?;
        let staged = stage_command(&dest, b"upgrade")?;
        // Swapped after staging but before retiring the old file.
        fs::write(&dest, b"desktop")?;
        assert!(retire_command(&dest, &receipt).is_err());
        assert_eq!(fs::read(&dest)?, b"desktop");
        // Claimed between retirement and publication.
        fs::write(&dest, b"first")?;
        let backup = retire_command(&dest, &receipt)?;
        fs::write(&dest, b"desktop")?;
        let saved = backup.path().to_owned();
        assert!(publish_upgrade(&dest, staged, backup).is_err());
        assert_eq!(fs::read(saved)?, b"first");
        assert_eq!(fs::read(&dest)?, b"desktop");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn upgrades_only_the_recorded_command_or_an_identical_copy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("faderbird.exe");
        let source = dir.path().join("faderbird-cli.exe");
        let receipt = dir.path().join("cli.sha256");
        fs::write(&source, b"first")?;
        fs::write(
            &dest,
            "Faderbird CLI   •   faderbird <command> [options] [--json]",
        )?;
        assert!(install_command(&dest, &source, &receipt).is_err());
        fs::copy(&source, &dest)?;
        install_command(&dest, &source, &receipt)?;
        fs::write(&source, b"second")?;
        install_command(&dest, &source, &receipt)?;
        assert_eq!(fs::read(&dest)?, b"second");
        fs::write(&dest, b"unrelated")?;
        assert!(!owned_command(&dest, &source, &receipt)?);
        assert!(install_command(&dest, &source, &receipt).is_err());
        assert_eq!(fs::read(&dest)?, b"unrelated");
        Ok(())
    }

    #[test]
    fn migration_only_recognizes_the_previous_faderbird_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir
            .path()
            .join(format!("faderbird{}", env::consts::EXE_SUFFIX));
        let previous = dir
            .path()
            .join(format!("voxarcctl{}", env::consts::EXE_SUFFIX));
        assert!(legacy_cli(&dest).is_none());
        fs::write(&previous, "another program")?;
        assert!(legacy_cli(&dest).is_none());
        fs::write(
            &previous,
            "VoxArc CLI   •   voxarcctl <command> [options] [--json]",
        )?;
        assert_eq!(legacy_cli(&dest), Some(previous));
        Ok(())
    }
}
