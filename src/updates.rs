//! User-initiated updates only. No update action is exposed over CLI or MCP.
mod github;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

pub const RELEASES: &str = "https://github.com/mynameistito/faderbird/releases/latest";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
}

pub struct Offer {
    pub version: Version,
    pub notes: String,
    asset: Asset,
    hash: String,
}

fn platform() -> Result<(&'static str, &'static [u8])> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("windows-x64-setup.exe", b"MZ")),
        ("macos", "aarch64") => Ok(("macos-arm64.pkg", b"xar!")),
        ("linux", "x86_64") => Ok(("linux-amd64.deb", b"!<arch>\n")),
        _ => bail!("No automatic installer for this platform. See Releases on GitHub."),
    }
}

impl Release {
    fn offer(self, current: &Version) -> Result<Option<Offer>> {
        let version = Version::parse(
            self.tag_name
                .strip_prefix('v')
                .context("Unexpected release tag")?,
        )?;
        ensure!(
            !self.draft && !self.prerelease && version.pre.is_empty() && version.build.is_empty(),
            "Expected a stable release"
        );
        if &version <= current {
            return Ok(None);
        }
        let file = format!("Faderbird-{version}-{}", platform()?.0);
        let mut matches = self.assets.into_iter().filter(|a| a.name == file);
        let asset = matches
            .next()
            .context("No installer for this platform in the latest release")?;
        ensure!(
            matches.next().is_none()
                && asset.id > 0
                && asset.state == "uploaded"
                && (1024..=512 * 1024 * 1024).contains(&asset.size),
            "Unexpected release asset"
        );
        let hash = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("GitHub has no valid SHA-256 for this installer")?
            .to_ascii_lowercase();
        Ok(Some(Offer {
            version,
            notes: self.body.unwrap_or_default().chars().take(4000).collect(),
            asset,
            hash,
        }))
    }
}

fn cache_dir() -> PathBuf {
    crate::model::Session::path().with_file_name("updates")
}

// Handed-off installers must survive app exit. On the next manual check,
// expire only week-old installer files in Faderbird's own staging folders.
fn expire_packages(root: &Path) {
    let (Ok(entries), Ok((platform, _))) = (std::fs::read_dir(root), platform()) else {
        return;
    };
    for dir in entries.flatten() {
        let folder = dir.file_name();
        let folder = folder.to_string_lossy();
        let prefix = if folder.starts_with("faderbird-update-") {
            "Faderbird-"
        } else if folder.starts_with("voxarc-update-") {
            "VoxArc-"
        } else {
            continue;
        };
        if !dir.file_type().is_ok_and(|ty| ty.is_dir()) {
            continue;
        }
        let Ok(contents) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        let mut removed = false;
        for entry in contents.flatten() {
            let name = entry.file_name();
            let Some(version) = name
                .to_str()
                .and_then(|s| s.strip_prefix(prefix))
                .and_then(|s| s.strip_suffix(platform))
                .and_then(|s| s.strip_suffix('-'))
            else {
                continue;
            };
            if Version::parse(version).is_ok()
                && entry.file_type().is_ok_and(|ty| ty.is_file())
                && entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() >= 7 * 86400)
            {
                removed |= std::fs::remove_file(entry.path()).is_ok();
            }
        }
        if removed {
            let _ = std::fs::remove_dir(dir.path());
        }
    }
}

pub struct Package {
    pub offer: Offer,
    folder: tempfile::TempDir,
}
impl Offer {
    pub fn filename(&self) -> &str {
        &self.asset.name
    }
    pub fn mb(&self) -> f64 {
        self.asset.size as f64 / 1_000_000.
    }
    fn download(self) -> Result<Package> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let cache = cache_dir();
        std::fs::create_dir_all(&cache)?;
        let folder = builder.prefix("faderbird-update-").tempdir_in(cache)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(folder.path().join(self.filename()))?;
        github::asset(&mut file, self.asset.id, self.asset.size)?;
        file.sync_all()?;
        drop(file);
        let package = Package {
            offer: self,
            folder,
        };
        package.verify()?;
        Ok(package)
    }
}

impl Package {
    fn path(&self) -> PathBuf {
        self.folder.path().join(self.offer.filename())
    }
    // Reopen and re-check at installation time too. The user could have left
    // the update screen open for hours after downloading the installer.
    fn verify(&self) -> Result<File> {
        let path = self.path();
        ensure!(path.symlink_metadata()?.is_file(), "Installer was replaced");
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1); // Deny writes and deletion through process launch.
        }
        let file = options.open(path)?;
        ensure!(
            file.metadata()?.len() == self.offer.asset.size,
            "Installer size mismatch"
        );
        let mut input = BufReader::new(file);
        let mut sha = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let magic = platform()?.1;
        input.read_exact(&mut buffer[..magic.len()])?;
        ensure!(
            &buffer[..magic.len()] == magic,
            "Incorrect installer format"
        );
        sha.update(magic);
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            sha.update(&buffer[..n]);
        }
        let digest = format!("{:x}", sha.finalize());
        ensure!(
            digest == self.offer.hash,
            "Installer SHA-256 mismatch. Discarded the download."
        );
        Ok(input.into_inner())
    }

    fn install(self) -> Result<Completed> {
        let verified = self.verify()?;
        if cfg!(windows) {
            // The final save must observe edits made while hashing. Keep the
            // verified handle locked until the UI hands off to Windows setup.
            return Ok(Completed::Launch(self, verified));
        }
        // macOS and Linux wait for the OS launcher on this worker.
        Ok(Completed::Show(self.launch()?))
    }

    fn launch(self) -> Result<Screen> {
        let path = self.path();
        #[cfg(windows)]
        installer(&path)
            .spawn()
            .context("Could not start Windows setup")?;
        #[cfg(target_os = "macos")]
        {
            let status = Command::new("/usr/bin/open").arg(&path).status()
                .context("Could not open the system installer. Download the package from Releases on GitHub.")?;
            ensure!(
                status.success(),
                "Your desktop could not open the package. Use Releases on GitHub to install it manually."
            );
        }
        #[cfg(target_os = "linux")]
        open_deb(&path);
        // The platform installer still needs the file after this process exits.
        let _ = self.folder.keep();
        Ok(Screen::Started(path))
    }
}

#[cfg(windows)]
fn installer(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.args(["/SP-", "/SILENT", "/NORESTART", "/FADERBIRDUPDATE=1"]);
    cmd
}

#[cfg(target_os = "linux")]
fn open_deb(path: &Path) {
    let mut argument = std::ffi::OsString::from("--local-filename=");
    argument.push(path);
    let launched = Command::new("/usr/bin/gnome-software")
        .arg(argument)
        .spawn()
        .or_else(|_| Command::new("/usr/bin/gdebi-gtk").arg(path).spawn());
    // A desktop installer may stay open for the entire install. Show the
    // fallback command immediately so the user can quit Faderbird at any time.
    if let Ok(mut child) = launched {
        thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

#[cfg(any(target_os = "linux", test))]
pub fn apt_command(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let filename = path.to_str()?;
    if filename.chars().any(char::is_control) {
        return None;
    }
    Some(format!(
        "sudo apt install {}",
        shlex::try_quote(filename).ok()?
    ))
}

enum Completed {
    Show(Screen),
    Launch(Package, File),
}
impl Completed {
    fn finish(self, save: impl FnOnce() -> Result<()>) -> Result<Screen> {
        match self {
            Self::Show(screen) => Ok(screen),
            Self::Launch(package, _verified) => {
                save().context("Could not save the mix. Update canceled.")?;
                package.launch()
            }
        }
    }
}

#[derive(Default)]
pub enum Screen {
    #[default]
    Idle,
    Busy(&'static str),
    Current,
    Available(Offer),
    Ready(Package),
    Started(PathBuf),
    Error(String),
}
#[derive(Default)]
pub struct Updates {
    #[cfg(target_os = "linux")]
    pub clipboard: Option<arboard::Clipboard>,
    pub visible: bool,
    pub screen: Screen,
    task: Option<Receiver<Result<Completed>>>,
    #[cfg(test)]
    fake_workers: Option<Vec<mpsc::Sender<Result<Completed>>>>,
}

impl Updates {
    pub fn show(&mut self) {
        if matches!(self.screen, Screen::Idle | Screen::Current) {
            self.check();
        } else {
            self.visible = true;
        }
    }
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }
    fn start(
        &mut self,
        label: &'static str,
        action: impl FnOnce() -> Result<Completed> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        self.screen = Screen::Busy(label);
        #[cfg(test)]
        if let Some(workers) = &mut self.fake_workers {
            workers.push(tx);
            return;
        }
        thread::spawn(move || {
            let _ = tx.send(action());
        });
    }
    pub fn check(&mut self) {
        self.visible = true;
        if self.busy() {
            return;
        }
        self.start("Checking GitHub for a stable release…", || {
            expire_packages(&cache_dir());
            let current = Version::parse(CURRENT)?;
            Ok(Completed::Show(
                match github::latest()?.offer(&current)? {
                    Some(offer) => Screen::Available(offer),
                    None => Screen::Current,
                },
            ))
        });
    }
    pub fn download(&mut self) {
        if matches!(self.screen, Screen::Available(_))
            && let Screen::Available(offer) = std::mem::take(&mut self.screen)
        {
            self.start("Downloading and verifying the installer…", move || {
                Ok(Completed::Show(Screen::Ready(offer.download()?)))
            });
        }
    }
    pub fn install(&mut self) {
        if matches!(self.screen, Screen::Ready(_))
            && let Screen::Ready(package) = std::mem::take(&mut self.screen)
        {
            self.start("Verifying and opening the installer…", move || {
                package.install()
            });
        }
    }
    pub fn poll(&mut self, tx: &mut rune::Tx, save: impl FnOnce() -> Result<()>) -> bool {
        let Some(rx) = self.task.as_ref() else {
            return false;
        };
        self.screen = match rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Screen::Error("Update worker stopped. Please try again.".into())
            }
            Ok(result) => result
                .and_then(|done| done.finish(save))
                .unwrap_or_else(|error| Screen::Error(format!("{error:#}"))),
        };
        self.task = None;
        if cfg!(windows) && matches!(self.screen, Screen::Started(_)) {
            tx.quit();
        }
        true
    }
}

// Setup waits for live desktops to leave, while stdio proxy processes
// continue serving clients from their previous image during the upgrade.
#[cfg(windows)]
pub fn desktop_lock() -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::{Win32::System::Threading::CreateMutexW, w};
    // SAFETY: No security attributes or initial ownership. The name is a
    // static, null-terminated Windows string. The handle is owned exactly once.
    unsafe {
        let handle = CreateMutexW(
            std::ptr::null(),
            0,
            w!("VoxArcDesktop-21C53983-176E-47E0-BCF7-AD463E2CC011"),
        );
        (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
    }
}
