use anyhow::{Context, Result, ensure};
use std::{env, fs, io::Write, path::PathBuf, process::Command};

fn bundled() -> Result<PathBuf> {
    let path = env::current_exe()?.with_file_name(format!("voxarcctl{}", env::consts::EXE_SUFFIX));
    ensure!(
        path.is_file(),
        "Reinstall VoxArc with the bundled voxarcctl"
    );
    Ok(path)
}
fn installed() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .context("Home directory not found")?,
    )
    .join(format!(".local/bin/voxarcctl{}", env::consts::EXE_SUFFIX)))
}
pub fn available() -> bool {
    installed().is_ok_and(|p| p.is_file())
}
pub fn install() -> Result<String> {
    let source = bundled()?;
    let dest = installed()?;
    let folder = dest.parent().context("Invalid command folder")?;
    fs::create_dir_all(folder)?;
    let bytes = fs::read(source)?;
    if dest.try_exists()? {
        let existing = fs::read(&dest)?;
        if existing != bytes {
            // Never replace another application's command.
            let mark = b"voxarcctl <command> [options] [--json]";
            ensure!(
                existing.windows(mark.len()).any(|part| part == mark),
                "Another voxarcctl.exe exists in {}",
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
        let link = folder.join("voxarc");
        let source = env::current_exe()?;
        if !link.try_exists()? {
            std::os::unix::fs::symlink(source, link)?;
        } else {
            ensure!(
                link.canonicalize()? == source,
                "Another voxarc command is installed"
            );
        }
    }
    let on_path = env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|p| p.as_os_str().eq_ignore_ascii_case(folder.as_os_str()))
    });
    Ok(if on_path {
        "Installed voxarcctl for your account.".into()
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
