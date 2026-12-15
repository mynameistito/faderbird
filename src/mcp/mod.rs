mod protocol;
#[cfg(test)]
mod tests;
mod tools;

use crate::{Session, State};
use anyhow::{Context, Result, ensure};
use rune::{AppHandle, TextEdit};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(windows)]
use std::ptr;
use std::{
    fs,
    io::Write,
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    thread,
};
use tokio::sync::oneshot;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

pub use protocol::stdio;
pub(crate) fn finish(s: &mut State) {
    tools::finish(s)
}
pub type Reply = oneshot::Sender<Result<Value>>;

const DEFAULT_PORT: u16 = 47381;

#[derive(Serialize, Deserialize, Clone)]
struct Config {
    port: u16,
    enabled: bool,
    protected_key: Vec<u8>,
}
#[cfg(windows)]
fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI reads input for the duration of this call. On success it
    // allocates output with LocalAlloc. Copy it before freeing it once.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(data)
    }
}
impl Config {
    fn path() -> PathBuf {
        Session::path().with_file_name("mcp.json")
    }
    fn load() -> Result<Self> {
        Ok(serde_json::from_slice(&fs::read(Self::path())?)?)
    }
    fn save(&self, path: &std::path::Path) -> Result<()> {
        let parent = path.parent().context("Invalid MCP settings path")?;
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(&serde_json::to_vec(self)?)?;
        tmp.as_file().sync_all()?;
        // PersistError owns the temporary file. Drop it before returning a warning.
        tmp.persist(path).map_err(std::io::Error::from)?;
        Ok(())
    }
    fn generate(&mut self) -> Result<()> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|_| anyhow::anyhow!("System random generator failed"))?;
        #[cfg(windows)]
        {
            self.protected_key = protect(&key, true)?;
        }
        #[cfg(unix)]
        {
            self.protected_key = key.to_vec();
        }
        Ok(())
    }
    fn token(&self) -> Result<String> {
        #[cfg(windows)]
        let key = protect(&self.protected_key, false)?;
        #[cfg(unix)]
        let key = &self.protected_key;
        ensure!(key.len() == 32, "Invalid key. Reset it in Faderbird.");
        Ok(key.iter().map(|n| format!("{n:02x}")).collect())
    }
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
}

struct Listener {
    shutdown: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
    key: tokio::sync::watch::Sender<String>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.shutdown.take();
        if let Some(thread) = self.worker.take() {
            let _ = thread.join();
        }
    }
}
impl Listener {
    fn start(port: u16, key: String, handle: AppHandle<State>) -> Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("Cannot listen on port {port}"))?;
        socket.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(socket)?
        };
        let (tx, rx) = oneshot::channel();
        let (key, auth) = tokio::sync::watch::channel(key);
        let worker = thread::Builder::new()
            .name("faderbird-mcp".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let router = protocol::router(port, auth, handle);
                    tokio::select! {
                        _ = rx => (),
                        _ = axum::serve(listener,router) => (),
                    }
                })
            })?;
        Ok(Self {
            shutdown: Some(tx),
            worker: Some(worker),
            key,
        })
    }
}

pub struct Control {
    pub cli_installed: bool,
    pub stop_pending: bool,
    opening_cli: bool,
    config: Config,
    handle: Option<AppHandle<State>>,
    listener: Option<Listener>,
    pub port: TextEdit,
    pub notice: String,
    pub problem: String,
    pub last_tool: String,
    pub calls: u64,
    pub nv_reply: Option<Reply>,
    pub start_reply: Option<Reply>,
    // Calls arriving after either scan started need a fresh pair of scans.
    device_replies: Vec<Reply>,
    next_device_replies: Vec<Reply>,
}
impl Default for Control {
    fn default() -> Self {
        Self {
            cli_installed: false,
            stop_pending: false,
            opening_cli: false,
            config: Config {
                port: DEFAULT_PORT,
                enabled: true,
                protected_key: vec![],
            },
            port: TextEdit::new(DEFAULT_PORT.to_string()),
            handle: None,
            listener: None,
            notice: String::new(),
            problem: String::new(),
            last_tool: String::new(),
            calls: 0,
            nv_reply: None,
            start_reply: None,
            device_replies: Vec::new(),
            next_device_replies: Vec::new(),
        }
    }
}
impl Control {
    pub fn install_cli(&mut self) {
        match crate::cli::install() {
            Ok(message) => {
                self.notice = message;
                self.cli_installed = true;
            }
            Err(e) => self.notice = format!("CLI install failed. {e:#}"),
        }
    }
    pub fn open_cli(&mut self) {
        if !self.running() {
            self.apply(true, false);
            if !self.running() {
                return;
            }
        }
        if self.opening_cli {
            return;
        }
        let Some(handle) = self.handle.clone() else {
            return;
        };
        self.opening_cli = true;
        self.notice = "Opening CLI…".into();
        // Terminal may wait for macOS Automation consent.
        thread::spawn(move || {
            let result = crate::cli::open();
            handle.update(move |s, _| {
                s.mcp.opening_cli = false;
                s.mcp.notice = match result {
                    Ok(()) => "CLI launched.".into(),
                    Err(e) => format!("Could not open CLI. {e:#}"),
                };
            });
        });
    }
    pub fn init(&mut self, handle: AppHandle<State>) {
        self.handle = Some(handle);
        if Config::path().exists() {
            match Config::load() {
                Ok(c) => self.config = c,
                Err(e) => {
                    self.problem = format!("Could not read MCP settings. Apply to reset them. {e}");
                    return;
                }
            }
        }
        self.port = TextEdit::new(self.config.port.to_string());
        self.apply(self.config.enabled, false);
    }
    pub fn running(&self) -> bool {
        self.listener.is_some()
    }
    pub fn url(&self) -> String {
        self.config.url()
    }
    pub fn apply(&mut self, enabled: bool, rotate: bool) {
        self.notice.clear();
        self.problem.clear();
        if let Err(e) = self.configure(enabled, rotate, &Config::path()) {
            self.problem = format!("{e:#}");
        } else if rotate {
            self.notice = "Key replaced. Update direct HTTP clients.".into()
        }
    }
    fn configure(&mut self, enabled: bool, rotate: bool, path: &std::path::Path) -> Result<()> {
        if !enabled {
            // Stop even on a read-only filesystem. Keep the last saved config
            // until the write succeeds so another stop retries the save.
            self.listener = None;
            self.stop_pending = self.config.enabled;
        }
        let mut next = self.config.clone();
        next.enabled = enabled;
        if enabled && !rotate {
            next.port = self
                .port
                .text
                .trim()
                .parse()
                .context("Enter a port between 1024 and 65535")?;
            ensure!(next.port >= 1024, "Port must be between 1024 and 65535");
        }
        if next.protected_key.is_empty() || rotate {
            next.generate()?
        }
        // Bind before committing, leaving the live listener untouched on failure.
        let new = if enabled && (!self.running() || next.port != self.config.port) {
            Some(Listener::start(
                next.port,
                next.token()?,
                self.handle.clone().context("App not ready")?,
            )?)
        } else {
            None
        };
        if next.port != self.config.port
            || next.enabled != self.config.enabled
            || next.protected_key != self.config.protected_key
        {
            next.save(path).context(if !enabled && self.config.enabled {
                "MCP server stopped. Could not save the disabled setting. The server may restart when Faderbird reopens."
            } else {
                "Could not save MCP settings."
            })?;
        }
        if new.is_some() {
            self.listener = new
        } else if rotate && let Some(active) = &self.listener {
            active.key.send_replace(next.token()?);
        }
        self.config = next;
        self.stop_pending = false;
        self.port = TextEdit::new(self.config.port.to_string());
        Ok(())
    }
    pub fn copy(&mut self, key: bool) {
        let copied = (|| -> Result<()> {
            let text = if key {
                self.config.token()?
            } else {
                self.url()
            };
            arboard::Clipboard::new()?.set_text(text)?;
            Ok(())
        })();
        self.notice = match copied {
            Ok(()) if key => "Key copied. Keep it private.",
            Ok(()) => "URL copied.",
            Err(_) => "Clipboard unavailable. Try again.",
        }
        .into();
    }
}
