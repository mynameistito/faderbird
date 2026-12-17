//! Windows preferences belong to the current user, not to a saved mix.
use crate::startup;
use anyhow::Result;

pub(crate) struct Preference {
    pub enabled: bool,
    pub error: String,
    write: fn(bool) -> Result<()>,
}

impl Preference {
    fn new(value: Result<bool>, fallback: bool, write: fn(bool) -> Result<()>) -> Self {
        let (enabled, error) = match value {
            Ok(value) => (value, String::new()),
            Err(error) => (fallback, format!("Could not read this setting. {error:#}")),
        };
        Self {
            enabled,
            error,
            write,
        }
    }

    pub fn toggle(&mut self) {
        let value = !self.enabled;
        match (self.write)(value) {
            Ok(()) => {
                self.enabled = value;
                self.error.clear();
            }
            Err(error) => self.error = format!("Could not save this setting. {error:#}"),
        }
    }
}

pub(crate) struct Desktop {
    pub minimized: Preference,
    pub login: Preference,
    pub close_to_tray: Preference,
    pub tray_error: String,
    pub tray: Option<crate::tray::Tray>,
}

impl Default for Desktop {
    fn default() -> Self {
        // A state without an attached desktop (including UI fixtures) never writes to Windows.
        Self {
            minimized: Preference::new(Ok(false), false, |_| Ok(())),
            login: Preference::new(Ok(false), false, |_| Ok(())),
            close_to_tray: Preference::new(Ok(true), true, |_| Ok(())),
            tray_error: String::new(),
            tray: None,
        }
    }
}

impl Desktop {
    pub fn init(&mut self, window: &rune::WindowHandle, app: &rune::AppHandle<crate::State>) {
        self.minimized = Preference::new(startup::minimized(), false, startup::set_minimized);
        self.login = Preference::new(startup::enabled(), false, startup::set_enabled);
        self.close_to_tray =
            Preference::new(startup::close_to_tray(), true, startup::set_close_to_tray);
        match crate::tray::install(window, app) {
            Ok(tray) => {
                tray.set_close_to_tray(self.close_to_tray.enabled);
                if self.minimized.enabled && std::env::args_os().any(|arg| arg == "--login") {
                    tray.hide_to_tray();
                }
                self.tray = Some(tray);
            }
            Err(e) => {
                self.tray_error = format!(
                    "The tray icon is unavailable. Closing the window will quit Faderbird. {e:#}"
                )
            }
        }
    }

    pub fn toggle_login(&mut self) {
        self.login.toggle();
    }

    pub fn toggle_close(&mut self) {
        self.close_to_tray.toggle();
        if let Some(tray) = &mut self.tray {
            tray.set_close_to_tray(self.close_to_tray.enabled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_read_preserves_each_default_and_shows_the_error() {
        for fallback in [true, false] {
            let pref = Preference::new(Err(anyhow::anyhow!("Access denied")), fallback, |_| {
                panic!("unexpected write")
            });
            assert_eq!(pref.enabled, fallback);
            assert!(pref.error.contains("Access denied"));
        }
    }

    #[test]
    fn failed_preference_write_keeps_previous_value() {
        let mut pref = Preference::new(Ok(true), true, |_| anyhow::bail!("Read only"));
        pref.toggle();
        assert!(pref.enabled);
        assert!(pref.error.contains("Read only"));
        pref.write = |_| Ok(());
        pref.toggle();
        assert!(!pref.enabled);
        assert!(pref.error.is_empty());
    }
}
