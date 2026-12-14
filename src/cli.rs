use anyhow::{Context, Result, ensure};
use std::{env, fs, path::PathBuf, process::Command};

fn bundled() -> Result<PathBuf> {
    let path = env::current_exe()?
        .canonicalize()?
        .with_file_name(format!("voxarc-cli{}", env::consts::EXE_SUFFIX));
    ensure!(path.is_file(), "Reinstall VoxArc with the bundled CLI");
    Ok(path)
}
fn installed() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .context("Home directory not found")?,
    )
    .join(format!(".local/bin/voxarc{}", env::consts::EXE_SUFFIX)))
}
pub fn available() -> bool {
    installed().is_ok_and(|p| p.is_file())
}

pub fn should_update() -> bool {
    installed().is_ok_and(|p| p.is_file() || legacy_cli(&p).is_some())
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
pub fn install() -> Result<String> {
    #[cfg(windows)]
    let source = bundled()?;
    let dest = installed()?;
    let folder = dest.parent().context("Invalid command folder")?;
    fs::create_dir_all(folder)?;
    #[cfg(windows)]
    {
        use std::io::Write;
        let bytes = fs::read(source)?;
        if dest.try_exists()? {
            let existing = fs::read(&dest)?;
            if existing != bytes {
                // Never replace another application's command.
                let mark = "VoxArc CLI   •   voxarc <command> [options] [--json]".as_bytes();
                ensure!(
                    existing.windows(mark.len()).any(|part| part == mark),
                    "Another voxarc.exe exists in {}",
                    folder.display()
                );
                let temp = dest.with_extension(format!("{}.tmp", std::process::id()));
                let mut file = fs::File::create_new(&temp)?;
                let result = (|| -> Result<()> {
                    file.write_all(&bytes)?;
                    drop(file);
                    fs::rename(&temp, &dest)
                        .context("Close other VoxArc CLI sessions before updating")?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = fs::remove_file(temp);
                }
                result?;
            }
        } else {
            fs::File::create_new(&dest)?.write_all(&bytes)?;
        }
    }
    #[cfg(unix)]
    {
        bundled()?;
        let desktop = env::current_exe()?.canonicalize()?;
        if !dest.try_exists()? {
            std::os::unix::fs::symlink(desktop, &dest)?;
        } else {
            ensure!(
                dest.canonicalize()? == desktop,
                "Another voxarc command is installed"
            );
        }
    }
    // A help string can suggest an upgrade, but cannot prove ownership of a user file.
    let on_path = env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|p| p.as_os_str().eq_ignore_ascii_case(folder.as_os_str()))
    });
    Ok(if on_path {
        "Installed voxarc for your account.".into()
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
        // Request a real console even when VoxArc was launched from a terminal.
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

    #[test]
    fn migration_only_recognizes_the_previous_voxarc_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir
            .path()
            .join(format!("voxarc{}", env::consts::EXE_SUFFIX));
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
