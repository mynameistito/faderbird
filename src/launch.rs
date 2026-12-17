//! Only the window and in-memory view state belong on the launch thread.
use crate::{
    Devices, Session, StartupFlags, State, audio, broadcast, cli,
    discovery::DeviceScan,
    presets, profiles,
    session_store::{LoadOutcome, SessionStore},
};
use rune::AppHandle;
use std::{path::PathBuf, thread};

pub(super) enum Startup {
    Loading,
    Ready,
    Failed(StartupFailure),
}

pub(super) enum StartupFailure {
    Spawn(std::io::Error),
    Panicked,
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum CliUpgrade {
    Skip,
    Refresh,
    Update,
}

#[cfg(windows)]
fn cli_upgrade(
    args: impl IntoIterator<Item = impl AsRef<str>>,
    should_update: impl FnOnce() -> bool,
) -> CliUpgrade {
    let mut action = CliUpgrade::Skip;
    for arg in args {
        match arg.as_ref() {
            "--login" => return CliUpgrade::Skip,
            "--updated" => action = CliUpgrade::Update,
            "--setup" if action != CliUpgrade::Update => action = CliUpgrade::Refresh,
            _ => {}
        }
    }
    if action == CliUpgrade::Update && !should_update() {
        return CliUpgrade::Skip;
    }
    action
}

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
        #[cfg(windows)]
        let upgrade = match cli_upgrade(std::env::args().skip(1), cli::should_update) {
            CliUpgrade::Skip => Ok(()),
            CliUpgrade::Refresh => cli::refresh(),
            CliUpgrade::Update => cli::install().map(drop),
        };
        #[cfg(windows)]
        let error = match upgrade {
            Ok(()) => String::new(),
            Err(e) => {
                format!("Faderbird could not refresh the CLI. Use Reinstall CLI to try again. {e}")
            }
        };
        #[cfg(not(windows))]
        let error = String::new();
        let devices = audio::scan();
        let broadcast_detected = broadcast::detected();
        let flags = StartupFlags::parse(std::env::args().skip(1));
        let mut launch = Self::load(Session::path(), devices, broadcast_detected, flags, error);
        launch.cli_installed = cli::available();
        launch
    }

    fn load(
        path: PathBuf,
        devices: anyhow::Result<Devices>,
        broadcast_detected: bool,
        flags: StartupFlags,
        mut error: String,
    ) -> Self {
        let mut report = |e: anyhow::Error| {
            if !error.is_empty() {
                error.push(' ');
            }
            error.push_str(&e.to_string());
        };
        let scan_ok = devices.is_ok();
        let scan = DeviceScan {
            devices: devices.unwrap_or_else(|e| {
                report(e);
                Devices::default()
            }),
            broadcast_detected,
        };
        let presets = presets::Library::open(path.with_file_name("presets.json"));
        let profiles = profiles::Library::open(path.with_file_name("profiles.json"));
        let (store, outcome) = SessionStore::open(path);
        let missing = matches!(outcome, LoadOutcome::Missing);
        let mut session = match outcome {
            LoadOutcome::Loaded(session) => session,
            LoadOutcome::Missing | LoadOutcome::Failed(_) => State::default_session(&scan.devices),
        };
        // A failed scan can supply a placeholder, but cannot seed a new mix.
        if !store.is_blocked() && (!missing || scan_ok) {
            let migrated = flags.migrate_mic && session.migrate_main();
            if (migrated || flags.setup && missing)
                && let Err(e) = store.save(&session)
            {
                report(e);
            }
        }
        Self {
            scan,
            start_mix: (flags.start_mix || (!missing && !flags.setup && store.resume_mix()))
                && scan_ok
                && !store.is_blocked()
                && error.is_empty(),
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
        state.startup = Startup::Loading;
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
        self.backup_ids = Self::backup_ids(&launch.session);
        self.session = launch.session;
        self.session_store = launch.store;
        self.presets = launch.presets;
        self.profiles = launch.profiles;
        self.mcp.cli_installed = launch.cli_installed;
        self.error = launch.error;
        self.start_when_ready = launch.start_mix;
        self.startup = Startup::Ready;
    }

    pub(super) fn start_desktop(&mut self, control: AppHandle<Self>) {
        // Let plug-in discovery run independently. A slow VST3 folder should
        // never hold up the saved mix, its endpoints or the control server.
        self.refresh_plugins();
        let worker = thread::Builder::new()
            .name("faderbird-startup".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(Launch::read)
                    .map(|launch| (launch, control.clone()))
                    .map_err(|_| StartupFailure::Panicked);
                control.update(move |s, _| s.finish_desktop(result));
            });
        if let Err(e) = worker {
            self.finish_desktop(Err(StartupFailure::Spawn(e)));
        }
    }

    fn finish_desktop(&mut self, result: Result<(Launch, AppHandle<Self>), StartupFailure>) {
        let (launch, handle) = match result {
            Ok(ready) => ready,
            Err(failure) => {
                #[cfg(windows)]
                if let Some(tray) = &self.desktop.tray {
                    tray.restore_if_hidden();
                }
                self.startup = Startup::Failed(failure);
                self.start_when_ready = false;
                return;
            }
        };
        self.apply_launch(launch);
        if self.nv_detected {
            let error = std::mem::take(&mut self.error);
            self.nvidia(broadcast::Action::Refresh);
            self.error = error;
        }
        // No command or automatic start can act on an empty placeholder.
        self.mcp.init(handle);
        if cfg!(windows) {
            self.attach();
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
        state.apply_launch(Launch::load(path, Ok(devices), false, flags, error));
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, session_store, ui};

    #[cfg(windows)]
    #[test]
    fn cli_upgrade_launch() {
        use CliUpgrade::{Refresh, Skip, Update};
        for (args, eligible, expected) in [
            (&[][..], None, Skip),
            (&["--start-mix"], None, Skip),
            (&["--login"], None, Skip),
            (&["--setup", "--login"], None, Skip),
            (&["--login", "--updated"], None, Skip),
            (&["--setup"], None, Refresh),
            (&["--updated"], Some(false), Skip),
            (&["--updated"], Some(true), Update),
            (&["--setup", "--updated"], Some(true), Update),
            (&["--updated", "--setup"], Some(false), Skip),
        ] {
            let action = cli_upgrade(args, || eligible.expect("unexpected update check"));
            assert_eq!(action, expected, "{args:?}");
        }
    }

    #[test]
    fn startup_scan_failure_leaves_missing_session_unsaved_and_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let flags = StartupFlags::parse(["--setup", "--migrate-mic", "--start-mix"]);
        let launch = Launch::load(
            path.clone(),
            Err(anyhow::anyhow!("Device scan failed")),
            false,
            flags,
            String::new(),
        );
        let mut state = State::loading();
        state.apply_launch(launch);
        assert_eq!(state.error, "Device scan failed");
        assert!(!state.start_when_ready);
        assert!(!state.session_store.is_blocked());
        drop(state);
        assert!(matches!(
            session_store::load_from(&path),
            LoadOutcome::Missing
        ));
    }

    #[test]
    fn startup_scan_failure_session_retry_skips_untouched_placeholder() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let corrupt = b"{broken";
        std::fs::write(&path, corrupt)?;
        let flags = StartupFlags::parse(["--setup", "--migrate-mic", "--start-mix"]);
        let mut state = State::loading();
        state.apply_launch(Launch::load(
            path.clone(),
            Err(anyhow::anyhow!("Device scan failed")),
            false,
            flags,
            String::new(),
        ));
        assert!(state.session_store.is_blocked() && state.save.is_none());
        assert!(state.session.inputs.is_empty() && !state.start_when_ready);
        assert_eq!(std::fs::read(&path)?, corrupt);

        std::fs::remove_file(&path)?;
        state.retry_session_load();
        assert!(!state.session_store.is_blocked());
        assert_eq!(state.error, "Device scan failed");
        assert!(!state.start_when_ready);
        let pending = state.save;
        drop(state);
        assert!(!path.try_exists()?);
        assert!(pending.is_none());

        let devices = Devices {
            inputs: vec![Device {
                id: "mic".into(),
                name: "USB mic".into(),
            }],
            ..Default::default()
        };
        let reopened = State::init_from(path.clone(), devices, flags, String::new());
        assert_eq!(reopened.session.inputs[0].source.id, "mic");
        assert!(matches!(
            session_store::load_from(&path),
            LoadOutcome::Loaded(session) if session == reopened.session
        ));
        Ok(())
    }

    #[test]
    fn startup_scan_empty_success_allows_setup_even_with_a_cli_warning() {
        for warning in ["", "Reinstall CLI."] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.json");
            let flags = StartupFlags::parse(["--setup", "--start-mix"]);
            let state = State::init_from(path.clone(), Devices::default(), flags, warning.into());
            assert_eq!(state.error, warning);
            assert_eq!(state.start_when_ready, warning.is_empty());
            assert!(matches!(
                session_store::load_from(&path),
                LoadOutcome::Loaded(session) if session.inputs.is_empty()
            ));
        }
    }

    #[test]
    fn startup_scan_failure_preserves_saved_mix_and_allows_requested_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut saved = Session::default();
        saved.add_bus(Device {
            id: "old".into(),
            name: "CABLE Input".into(),
        });
        saved.outputs[0].gain = -6.;
        session_store::save_to(&path, &saved).unwrap();
        for migrate_mic in [false, true] {
            let flags = StartupFlags {
                migrate_mic,
                setup: true,
                start_mix: true,
            };
            let launch = Launch::load(
                path.clone(),
                Err(anyhow::anyhow!("Device scan failed")),
                false,
                flags,
                "Reinstall CLI.".into(),
            );
            assert!(!launch.start_mix);
            assert!(launch.error.contains("Reinstall CLI."));
            assert!(launch.error.contains("Device scan failed"));
            if migrate_mic {
                saved.outputs[0].device = Device::virtual_mic();
            }
            assert!(launch.session == saved);
            assert!(matches!(
                session_store::load_from(&path),
                LoadOutcome::Loaded(session) if session == saved
            ));
        }
    }

    fn with_loading_mix(check: impl FnOnce(&mut rune::Runtime<State>) + Send + 'static) {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let mut state = State::loading();
                state.discovery = crate::discovery::Discovery::noop();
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
                assert!(rt.find("startupReopen").is_none());
                assert!(rt.find("deskAddMic").is_none());
                check(&mut rt);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn restart_requires_a_saved_running_mix_and_successful_scan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let load = |args: Vec<&str>, devices| {
            Launch::load(
                path.clone(),
                devices,
                false,
                StartupFlags::parse(args),
                String::new(),
            )
        };
        let store = SessionStore::open(path.clone()).0;
        store.remember_mix(true).unwrap();
        assert!(!load(vec![], Ok(Devices::default())).start_mix);
        session_store::save_to(&path, &Session::default()).unwrap();
        assert!(load(vec![], Ok(Devices::default())).start_mix);
        assert!(load(vec!["--login"], Ok(Devices::default())).start_mix);
        assert!(!load(vec!["--setup"], Ok(Devices::default())).start_mix);
        assert!(!load(vec![], Err(anyhow::anyhow!("offline"))).start_mix);
        store.remember_mix(false).unwrap();
        assert!(!load(vec!["--login"], Ok(Devices::default())).start_mix);
    }

    #[test]
    fn first_frame_is_read_only_until_the_saved_mix_is_ready() {
        with_loading_mix(|rt| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.json");
            let mut devices = Devices::default();
            for id in ["first", "second"] {
                devices.inputs.push(Device {
                    id: id.into(),
                    name: id.into(),
                });
            }
            let mut session = State::default_session(&devices);
            session.inputs[0].mute = true;
            session.inputs[1].mute = false;
            session_store::save_to(&path, &session).unwrap();
            let flags = StartupFlags::parse(["--login", "--start-mix"]);
            let launch = Launch::load(path, Ok(devices), false, flags, String::new());
            rt.update(|s, _| s.apply_launch(launch));
            assert!(matches!(rt.state.startup, Startup::Ready));
            assert!(!rt.state.start_when_ready);
            assert_eq!(rt.state.selected, 1);
            assert!(rt.state.session.inputs[0].mute);
            assert!(!rt.state.session.inputs[1].mute);
            rt.frame(0.02);
            assert!(rt.find("deskAddMic").is_some());
        });
    }

    fn assert_fatal_startup(failure: StartupFailure) {
        with_loading_mix(move |rt| {
            rt.update(|s, tx| {
                s.finish_desktop(Err(failure));
                assert!(!s.poll(0., tx));
            });
            rt.frame(0.02);
            assert!(matches!(rt.state.startup, Startup::Failed(_)));
            assert!(rt.find("loadingMix").is_some());
            assert!(rt.find("startupReopen").is_some());
            for key in ["headerAction", "deskAddMic", "navigation", "dismissError"] {
                assert!(rt.find(key).is_none(), "unexpected control {key}");
            }
            assert!(!rt.state.start_when_ready);
            assert!(rt.state.engine.is_none());
            assert!(!rt.state.mcp.running());
            assert!(rt.state.attaching.is_none());
            assert!(rt.state.mic.is_none());
            #[cfg(windows)]
            {
                let mut hides = 0;
                let response = rt.state.close_request(|_| {
                    hides += 1;
                    true
                });
                assert!(matches!(response, rune::CloseResponse::Close));
                assert_eq!(hides, 0);
            }
        });
    }

    #[test]
    fn startup_fatal_spawn_failure_is_read_only_and_closes() {
        assert_fatal_startup(StartupFailure::Spawn(std::io::Error::other("spawn failed")));
    }

    #[test]
    fn startup_fatal_worker_panic_is_read_only_and_closes() {
        assert_fatal_startup(StartupFailure::Panicked);
    }

    #[cfg(windows)]
    #[test]
    fn startup_fatal_close_override_spares_loading_and_recoverable_warnings() {
        let mut state = State::loading();
        let mut hides = 0;
        let mut hide = |_: &crate::desktop::Desktop| {
            hides += 1;
            true
        };
        assert!(matches!(
            state.close_request(&mut hide),
            rune::CloseResponse::Defer
        ));

        let dir = tempfile::tempdir().unwrap();
        state.apply_launch(Launch::load(
            dir.path().join("session.json"),
            Err(anyhow::anyhow!("Device scan failed")),
            false,
            StartupFlags::default(),
            String::new(),
        ));
        assert_eq!(state.error, "Device scan failed");
        state.tab = ui::COMPARE;
        assert!(matches!(
            state.close_request(|_| false),
            rune::CloseResponse::Close
        ));
        assert_eq!(state.tab, ui::COMPARE);
        assert!(matches!(
            state.close_request(&mut hide),
            rune::CloseResponse::Defer
        ));
        assert_eq!(state.tab, ui::TUNE);
        assert_eq!(hides, 2);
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
        assert!(matches!(state.startup, Startup::Ready));
        assert!(!state.start_when_ready);
        assert_eq!(state.error, "Device scan failed");
    }
}
