//! Only the window and in-memory view state belong on the launch thread.
use crate::{
    Devices, Session, StartupFlags, State, audio, broadcast, cli,
    discovery::DeviceScan,
    presets, profiles,
    session_store::{LoadOutcome, SessionStore},
};
use rune::AppHandle;
use std::{path::PathBuf, thread};

struct Launch {
    scan: DeviceScan,
    store: SessionStore,
    session: Session,
    presets: presets::Library,
    profiles: profiles::Library,
    cli_installed: bool,
    start_mix: bool,
    error: String,
}

impl Launch {
    fn read() -> Self {
        let mut error = String::new();
        if cfg!(windows)
            && std::env::args().any(|a| a == "--updated")
            && cli::should_update()
            && let Err(e) = cli::install()
        {
            error = format!("Faderbird updated. Use Reinstall CLI to refresh your command. {e}");
        }
        let devices = audio::scan().unwrap_or_else(|e| {
            error = e.to_string();
            Devices::default()
        });
        let scan = DeviceScan {
            devices,
            broadcast_detected: broadcast::detected(),
        };
        let flags = StartupFlags::parse(std::env::args().skip(1));
        let mut launch = Self::load(Session::path(), scan, flags, error);
        launch.cli_installed = cli::available();
        launch
    }

    fn load(path: PathBuf, scan: DeviceScan, flags: StartupFlags, mut error: String) -> Self {
        let presets = presets::Library::open(path.with_file_name("presets.json"));
        let profiles = profiles::Library::open(path.with_file_name("profiles.json"));
        let (store, outcome) = SessionStore::open(path);
        let missing = matches!(outcome, LoadOutcome::Missing);
        let mut session = match outcome {
            LoadOutcome::Loaded(session) => session,
            LoadOutcome::Missing | LoadOutcome::Failed(_) => State::default_session(&scan.devices),
        };
        if !store.is_blocked() {
            let migrated = flags.migrate_mic && session.migrate_main();
            if (migrated || flags.setup && missing)
                && let Err(e) = store.save(&session)
            {
                error = e.to_string();
            }
        }
        Self {
            scan,
            start_mix: flags.start_mix && !store.is_blocked() && error.is_empty(),
            store,
            session,
            presets,
            profiles,
            cli_installed: false,
            error,
        }
    }
}

impl State {
    fn loading() -> Self {
        let mut state = Self::with_store(
            Session::default(),
            Devices::default(),
            SessionStore::ephemeral(),
        );
        state.loading = true;
        state
    }

    pub(super) fn init() -> Self {
        let mut state = Self::loading();
        // Rune's headless tools render a snapshot without a desktop ready event.
        if rune::is_headless() {
            state.apply_launch(Launch::read());
            state.start_when_ready = false;
            state.plugins = state.discovery.scan_plugins_sync().unwrap_or_default();
        }
        state
    }

    fn apply_launch(&mut self, launch: Launch) {
        self.apply_devices(launch.scan);
        self.selected = Self::initial_selected(&launch.session);
        self.session = launch.session;
        self.session_store = launch.store;
        self.presets = launch.presets;
        self.profiles = launch.profiles;
        self.mcp.cli_installed = launch.cli_installed;
        self.error = launch.error;
        self.start_when_ready = launch.start_mix;
        self.loading = false;
    }

    pub(super) fn start_desktop(&mut self, control: AppHandle<Self>) {
        // Let plug-in discovery run independently. A slow VST3 folder should
        // never hold up the saved mix, its endpoints or the control server.
        self.refresh_plugins();
        let worker = thread::Builder::new()
            .name("faderbird-startup".into())
            .spawn(move || {
                let launch = std::panic::catch_unwind(Launch::read);
                let handle = control.clone();
                control.update(move |s, _| {
                    let Ok(launch) = launch else {
                        s.error = "Could not load the mixer. Close Faderbird and try again.".into();
                        return;
                    };
                    s.apply_launch(launch);
                    if s.nv_detected {
                        let error = std::mem::take(&mut s.error);
                        s.nvidia(broadcast::Action::Refresh);
                        s.error = error;
                    }
                    // No command or automatic start can act on an empty placeholder.
                    s.mcp.init(handle);
                    if cfg!(windows) {
                        s.attach();
                    }
                });
            });
        if let Err(e) = worker {
            self.error = format!("Could not start the mixer. Reopen Faderbird. {e}");
        }
    }

    #[cfg(test)]
    pub(crate) fn init_from(
        path: PathBuf,
        devices: Devices,
        flags: StartupFlags,
        error: String,
    ) -> Self {
        let mut state = Self::loading();
        state.apply_launch(Launch::load(
            path,
            DeviceScan {
                devices,
                broadcast_detected: false,
            },
            flags,
            error,
        ));
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, ui};

    #[test]
    fn first_frame_is_read_only_until_the_saved_mix_is_ready() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("session.json");
                let state = State::loading();
                assert!(state.session.inputs.is_empty());
                assert!(!state.start_when_ready);
                assert!(!state.mcp.running());
                let mut rt = rune::Runtime::new(
                    state,
                    ui::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);
                assert!(rt.find("loadingMix").is_some());
                assert!(rt.find("deskAddMic").is_none());
                let mut scan = DeviceScan::default();
                for id in ["first", "second"] {
                    scan.devices.inputs.push(Device {
                        id: id.into(),
                        name: id.into(),
                    });
                }
                let mut session = State::default_session(&scan.devices);
                session.inputs[0].mute = true;
                session.inputs[1].mute = false;
                crate::session_store::save_to(&path, &session).unwrap();
                let flags = StartupFlags::parse(["--login", "--start-mix"]);
                let launch = Launch::load(path, scan, flags, String::new());
                rt.update(|s, _| s.apply_launch(launch));
                assert!(!rt.state.loading);
                assert!(!rt.state.start_when_ready);
                assert_eq!(rt.state.selected, 1);
                assert!(rt.state.session.inputs[0].mute);
                assert!(!rt.state.session.inputs[1].mute);
                rt.frame(0.02);
                assert!(rt.find("deskAddMic").is_some());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn startup_error_cannot_become_a_delayed_automatic_start() {
        let dir = tempfile::tempdir().unwrap();
        let state = State::init_from(
            dir.path().join("session.json"),
            Devices::default(),
            StartupFlags::parse(["--start-mix"]),
            "Device scan failed".into(),
        );
        assert!(!state.loading);
        assert!(!state.start_when_ready);
        assert_eq!(state.error, "Device scan failed");
    }
}
