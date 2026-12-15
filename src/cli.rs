use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use std::path::Path;
use std::{env, fs, path::PathBuf, process::Command};

fn bundled_path() -> Result<PathBuf> {
    Ok(env::current_exe()?
        .canonicalize()?
        .with_file_name(format!("faderbird-cli{}", env::consts::EXE_SUFFIX)))
}
fn bundled() -> Result<PathBuf> {
    let path = bundled_path()?;
    ensure!(path.is_file(), "Reinstall Faderbird with the bundled CLI");
    Ok(path)
}

#[cfg(windows)]
fn standard_desktop(current: &Path, standard: &Path) -> Result<bool> {
    let current = current.canonicalize()?;
    Ok(standard
        .canonicalize()
        .is_ok_and(|p| p.as_os_str().eq_ignore_ascii_case(current.as_os_str())))
}

fn installed() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        // Only the public copy looks up its desktop in the standard location.
        // Do not claim or update it from an unrelated side-by-side installation.
        let standard =
            PathBuf::from(env::var_os("LOCALAPPDATA").context("Local app data unavailable")?)
                .join(r"Programs\Faderbird\Faderbird.exe");
        ensure!(
            standard_desktop(&env::current_exe()?, &standard)?,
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

#[cfg(windows)]
pub fn should_update() -> bool {
    available() || installed().is_ok_and(|p| legacy_cli(&p).is_some())
}

// Only migrate a recognizable copy of our own previous console command.
#[cfg(any(windows, test))]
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
#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallMode {
    AllowCreate,
    ReplaceOnly,
}

#[cfg(windows)]
pub fn refresh() -> Result<()> {
    let Ok(dest) = installed() else { return Ok(()) };
    refresh_command(&dest, &bundled_path()?, &receipt(), install_command)
}

#[cfg(windows)]
fn refresh_command(
    dest: &Path,
    source: &Path,
    receipt: &Path,
    install: impl FnOnce(&Path, &[u8], &Path, InstallMode) -> Result<()>,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    // Setup may refresh an existing opt-in, but cannot establish ownership
    // from a matching bundle or migrate a legacy command.
    let Some(proof) = read_regular_file(receipt)? else {
        return Ok(());
    };
    if proof.len() != 32 {
        return Ok(());
    }
    let Some(old) = read_regular_file(dest)? else {
        return Ok(());
    };
    if proof == Sha256::digest(&old)[..] {
        let bytes = fs::read(source)?;
        if bytes != old {
            install(dest, &bytes, receipt, InstallMode::ReplaceOnly)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn read_regular_file(path: &Path) -> Result<Option<Vec<u8>>> {
    use std::{io::Read, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let mut file = match fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !single_regular_file(&file)? {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

#[cfg(windows)]
fn single_regular_file(file: &fs::File) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file and writable information buffer live through the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(info.nNumberOfLinks == 1
        && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0)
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
    dest: &Path,
    receipt: &Path,
    bytes: &[u8],
    mode: InstallMode,
) -> Result<Option<tempfile::NamedTempFile>> {
    use sha2::{Digest, Sha256};
    use std::{
        io::Read,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FileDispositionInfo, SetFileInformationByHandle,
    };
    let file = fs::File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dest);
    let mut file = match file {
        Err(e) if mode == InstallMode::ReplaceOnly && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        result => result.context("Close other Faderbird CLI sessions before updating")?,
    };
    ensure!(
        file.metadata()?.is_file()
            && (mode == InstallMode::AllowCreate || single_regular_file(&file)?),
        "Expected a regular file at {}",
        dest.display()
    );
    let mut old = Vec::new();
    file.read_to_end(&mut old)?;
    // Another process may have finished the refresh while we staged the bundle.
    if mode == InstallMode::ReplaceOnly && old == bytes {
        return Ok(None);
    }
    let proof = match mode {
        InstallMode::AllowCreate => fs::read(receipt).ok(),
        InstallMode::ReplaceOnly => read_regular_file(receipt)?,
    };
    ensure!(
        proof.is_some_and(|digest| digest == Sha256::digest(&old)[..]),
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
    Ok(Some(backup))
}

#[cfg(windows)]
fn install_bundle(dest: &Path, source: &Path, receipt: &Path) -> Result<()> {
    install_command(dest, &fs::read(source)?, receipt, InstallMode::AllowCreate)
}

#[cfg(windows)]
fn install_command(dest: &Path, bytes: &[u8], receipt: &Path, mode: InstallMode) -> Result<()> {
    use sha2::{Digest, Sha256};
    if mode == InstallMode::AllowCreate {
        fs::create_dir_all(receipt.parent().context("Invalid receipt folder")?)?;
    }
    let proof = stage_command(receipt, &Sha256::digest(bytes))?;
    let temp = stage_command(dest, bytes)?;
    if mode == InstallMode::AllowCreate && !dest.try_exists()? {
        temp.persist_noclobber(dest)?;
    } else if mode == InstallMode::ReplaceOnly
        || !dest.symlink_metadata()?.is_file()
        || fs::read(dest)? != bytes
    {
        let Some(backup) = retire_command(dest, receipt, bytes, mode)? else {
            return Ok(());
        };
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
    install_bundle(&dest, &source, &receipt())?;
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
        install_bundle(&dest, &source, &receipt)?;
        let staged = stage_command(&dest, b"upgrade")?;
        // Swapped after staging but before retiring the old file.
        fs::write(&dest, b"desktop")?;
        assert!(retire_command(&dest, &receipt, b"upgrade", InstallMode::AllowCreate).is_err());
        assert_eq!(fs::read(&dest)?, b"desktop");
        // Claimed between retirement and publication.
        fs::write(&dest, b"first")?;
        let backup =
            retire_command(&dest, &receipt, b"upgrade", InstallMode::AllowCreate)?.unwrap();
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
        assert!(install_bundle(&dest, &source, &receipt).is_err());
        fs::copy(&source, &dest)?;
        install_bundle(&dest, &source, &receipt)?;
        fs::write(&source, b"second")?;
        install_bundle(&dest, &source, &receipt)?;
        assert_eq!(fs::read(&dest)?, b"second");
        fs::write(&dest, b"unrelated")?;
        assert!(!owned_command(&dest, &source, &receipt)?);
        assert!(install_bundle(&dest, &source, &receipt).is_err());
        assert_eq!(fs::read(&dest)?, b"unrelated");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn cli_upgrade_files() -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let dir = tempfile::tempdir()?;
        let desktop = dir.path().join("Faderbird.exe");
        let custom = dir.path().join("custom.exe");
        let source = dir.path().join("faderbird-cli.exe");
        let dest = dir.path().join("bin/faderbird.exe");
        let receipt = dir.path().join("cli.sha256");
        let legacy = dest.with_file_name("voxarcctl.exe");
        let link = dest.with_file_name("linked.exe");
        fs::write(&desktop, b"desktop")?;
        fs::copy(&desktop, &custom)?;
        assert!(standard_desktop(&desktop, &desktop)?);
        assert!(!standard_desktop(&custom, &desktop)?);

        let skip = || {
            refresh_command(&dest, &source, &receipt, |_, _, _, _| {
                panic!("setup attempted an unexpected install")
            })
        };
        fs::write(&source, b"new")?;
        fs::write(&receipt, Sha256::digest(b"old"))?;
        skip()?;
        assert!(!dest.parent().unwrap().try_exists()?);
        fs::create_dir(dest.parent().unwrap())?;
        fs::write(
            &legacy,
            "VoxArc CLI   •   voxarcctl <command> [options] [--json]",
        )?;
        assert_eq!(legacy_cli(&dest), Some(legacy.clone()));
        skip()?;
        assert!(!dest.try_exists()?);
        fs::remove_file(legacy)?;

        fs::create_dir(&dest)?;
        skip()?;
        fs::remove_dir(&dest)?;
        fs::write(&dest, b"foreign")?;
        skip()?;
        assert_eq!(fs::read(&dest)?, b"foreign");
        fs::write(&dest, b"old")?;
        fs::hard_link(&dest, &link)?;
        skip()?;
        fs::remove_file(&link)?;
        fs::hard_link(&receipt, &link)?;
        skip()?;
        fs::remove_file(&link)?;
        fs::write(&receipt, b"bad digest")?;
        skip()?;
        assert_eq!(fs::read(&receipt)?, b"bad digest");
        fs::remove_file(&receipt)?;
        skip()?;
        fs::copy(&source, &dest)?;
        skip()?;
        assert!(!receipt.try_exists()?);

        fs::write(&dest, b"old")?;
        fs::write(&receipt, Sha256::digest(b"old"))?;
        refresh_command(&dest, &source, &receipt, install_command)?;
        assert_eq!(fs::read(&dest)?, b"new");
        assert_eq!(fs::read(&receipt)?, Sha256::digest(b"new")[..]);
        skip()?;

        // A competing upgrade finished first. Hold its receipt open to catch a rewrite.
        fs::write(&source, b"next")?;
        refresh_command(&dest, &source, &receipt, |dest, bytes, receipt, mode| {
            fs::write(dest, bytes)?;
            fs::write(receipt, Sha256::digest(bytes))?;
            let _guard = fs::File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(receipt)?;
            install_command(dest, bytes, receipt, mode)
        })?;
        assert_eq!(fs::read(&dest)?, b"next");

        // Revalidate a command that changed after the eligibility check.
        fs::write(&source, b"latest")?;
        let result = refresh_command(&dest, &source, &receipt, |dest, bytes, receipt, mode| {
            fs::write(dest, b"another program")?;
            install_command(dest, bytes, receipt, mode)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&dest)?, b"another program");
        assert_eq!(fs::read(&receipt)?, Sha256::digest(b"next")[..]);

        // A removal between the eligibility check and installation is an opt-out.
        fs::write(&dest, b"next")?;
        refresh_command(&dest, &source, &receipt, |dest, bytes, receipt, mode| {
            fs::remove_file(dest)?;
            install_command(dest, bytes, receipt, mode)
        })?;
        assert!(!dest.try_exists()?);
        assert_eq!(fs::read(&receipt)?, Sha256::digest(b"next")[..]);
        Ok(())
    }

    #[test]
    fn migration_only_recognizes_the_legacy_voxarcctl_command() -> Result<()> {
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
