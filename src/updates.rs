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

pub const RELEASES: &str = "https://github.com/mynameistito/voxarc/releases/latest";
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
        let file = format!("VoxArc-{version}-{}", platform()?.0);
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
        let folder = builder.prefix("voxarc-update-").tempdir()?;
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

    fn install(self) -> Result<Screen> {
        let _verified = self.verify()?;
        let path = self.path();
        #[cfg(windows)]
        installer(&path)
            .spawn()
            .context("Could not start Windows setup")?;
        #[cfg(not(windows))]
        {
            let status = installer(&path).status().context("Could not open the system installer. Download the package from Releases on GitHub.")?;
            ensure!(
                status.success(),
                "Your desktop could not open the package. Use Releases on GitHub to install it manually."
            );
        }
        // The platform installer still needs the file after this process exits.
        let _ = self.folder.keep();
        Ok(Screen::Started(path))
    }
}

fn installer(path: &Path) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new(path);
        cmd.args(["/SP-", "/SILENT", "/NORESTART", "/VOXARCUPDATE=1"]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(if cfg!(target_os = "macos") {
            "/usr/bin/open"
        } else {
            "/usr/bin/xdg-open"
        });
        cmd.arg(path);
        cmd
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
    pub visible: bool,
    pub screen: Screen,
    task: Option<Receiver<Result<Screen>>>,
}

impl Updates {
    pub fn show(&mut self) {
        if matches!(
            self.screen,
            Screen::Idle | Screen::Error(_) | Screen::Current
        ) {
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
        action: impl FnOnce() -> Result<Screen> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        self.screen = Screen::Busy(label);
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
            let current = Version::parse(CURRENT)?;
            Ok(match github::latest()?.offer(&current)? {
                Some(offer) => Screen::Available(offer),
                None => Screen::Current,
            })
        });
    }
    pub fn download(&mut self) {
        if matches!(self.screen, Screen::Available(_))
            && let Screen::Available(offer) = std::mem::take(&mut self.screen)
        {
            self.start("Downloading and verifying the installer…", move || {
                Ok(Screen::Ready(offer.download()?))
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
    pub fn poll(&mut self, tx: &mut rune::Tx) -> bool {
        let Some(rx) = self.task.as_ref() else {
            return false;
        };
        self.screen = match rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Screen::Error("Update worker stopped. Please try again.".into())
            }
            Ok(Err(error)) => Screen::Error(format!("{error:#}")),
            Ok(Ok(screen)) => screen,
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
