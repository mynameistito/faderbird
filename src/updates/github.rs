//! Public releases use HTTPS directly. For private releases, let GitHub CLI
//! use its own login without reading a token or passing it on a command line.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::File,
    io::{self, Read, Seek},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const REPO: &str = "repos/mynameistito/faderbird/releases";
const LOGIN: &str = "For private releases, sign in to GitHub CLI with access to the Faderbird repository and try again.";

pub(super) fn latest() -> Result<super::Release> {
    let mut file = tempfile::tempfile()?;
    fetch(&mut file, None, 2 * 1024 * 1024)?;
    serde_json::from_reader(io::BufReader::new(file)).context("Invalid GitHub release details")
}

pub(super) fn asset(file: &mut File, id: u64, size: u64) -> Result<()> {
    fetch(file, Some(id), size)
}

fn fetch(file: &mut File, id: Option<u64>, limit: u64) -> Result<()> {
    let (endpoint, accept, timeout) = match id {
        Some(id) => (
            format!("{REPO}/assets/{id}"),
            "application/octet-stream",
            180,
        ),
        None => (format!("{REPO}/latest"), "application/vnd.github+json", 20),
    };
    let timeout = Duration::from_secs(timeout);
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(8)))
        .user_agent(concat!("Faderbird/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    // Only use fixed API routes. Release notes and asset URLs are untrusted.
    match agent
        .get(format!("https://api.github.com/{endpoint}"))
        .header("Accept", accept)
        .call()
    {
        Ok(response) => {
            let mut input = response.into_body().into_reader().take(limit + 1);
            io::copy(&mut input, file).context("GitHub download interrupted")?;
        }
        Err(ureq::Error::StatusCode(401 | 403 | 404 | 429)) => {
            authenticated(file, &endpoint, accept, limit, timeout)?;
        }
        Err(_) => bail!("Could not reach GitHub. Check your connection and try again."),
    }
    ensure!(
        file.metadata()?.len() <= limit,
        "GitHub response exceeded the download limit"
    );
    file.rewind()?;
    Ok(())
}

fn cli() -> Result<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<_> = env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .collect();
    // GUI apps launched from Finder don't inherit the interactive shell's PATH.
    if cfg!(unix) {
        dirs.extend([
            "/opt/homebrew/bin".into(),
            "/usr/local/bin".into(),
            "/usr/bin".into(),
        ]);
    } else if let Some(programs) = env::var_os("ProgramFiles") {
        dirs.push(PathBuf::from(programs).join("GitHub CLI"));
    }
    dirs.into_iter().map(|dir| dir.join(if cfg!(windows) {"gh.exe"} else {"gh"}))
        .find(|p| p.is_file()).context("Private releases require GitHub CLI. Install it and run gh auth login, or open Releases on GitHub.")
}

fn authenticated(
    file: &File,
    endpoint: &str,
    accept: &str,
    limit: u64,
    timeout: Duration,
) -> Result<()> {
    let mut cmd = Command::new(cli()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .args(["api", "--hostname", "github.com", "--method", "GET", "-H"])
        .arg(format!("Accept: {accept}"))
        .arg(endpoint)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start GitHub CLI")?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                ensure!(status.success(), "{LOGIN}");
                return Ok(());
            }
            Ok(None)
                if started.elapsed() < timeout
                    && file.metadata().is_ok_and(|m| m.len() <= limit) =>
            {
                thread::sleep(Duration::from_millis(80));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("GitHub CLI exceeded the time or size limit. Try again.");
            }
        }
    }
}
