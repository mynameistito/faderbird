//! Decoupled background discovery for audio devices and VST3 plug-ins.
use crate::audio::{Devices, Volume};
use anyhow::{Context, Result};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

#[derive(Default)]
pub struct DeviceScan {
    pub devices: Devices,
    pub broadcast_detected: bool,
}

type ScanFn<T> = Arc<dyn Fn() -> Result<T> + Send + Sync>;

struct InFlight<T> {
    generation: u64,
    rx: Receiver<Result<T>>,
}

struct Slot<T: Send + 'static> {
    run: ScanFn<T>,
    thread_name: &'static str,
    stopped_error: &'static str,
    generation: u64,
    in_flight: Option<InFlight<T>>,
    // A full refresh can overtake one UI worker. Keep draining that worker
    // even while a newer scan is running, without applying its result.
    superseded: Option<Receiver<Result<T>>>,
    // Protect a full refresh's result until both scans finish or its callers cancel.
    reserved: bool,
    queued: bool,
    error: Option<String>,
}

impl<T: Send + 'static> Slot<T> {
    fn new(thread_name: &'static str, stopped_error: &'static str, run: ScanFn<T>) -> Self {
        Self {
            run,
            thread_name,
            stopped_error,
            generation: 0,
            in_flight: None,
            superseded: None,
            reserved: false,
            queued: false,
            error: None,
        }
    }

    fn scanning(&self) -> bool {
        self.queued
            || self
                .in_flight
                .as_ref()
                .is_some_and(|flight| flight.generation == self.generation)
    }

    fn active(&self) -> bool {
        self.in_flight.is_some() || self.superseded.is_some() || self.queued || self.reserved
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn spawn(&mut self) -> Option<InFlight<T>> {
        self.queued = false;
        self.error = None;
        self.generation += 1;
        let generation = self.generation;
        let run = Arc::clone(&self.run);
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name(self.thread_name.into())
            .spawn(move || {
                let _ = tx.send(run());
            }) {
            Ok(_) => Some(InFlight { generation, rx }),
            Err(error) => {
                self.error = Some(format!("Could not start scan: {error}"));
                None
            }
        }
    }

    fn request(&mut self) {
        if self.reserved {
            self.queued = true;
            return;
        }
        if self.in_flight.is_some() {
            self.error = None;
            self.queued = true;
        } else {
            self.in_flight = self.spawn();
        }
    }

    fn can_start_refresh(&self) -> bool {
        !self.reserved && (self.in_flight.is_none() || self.superseded.is_none())
    }

    fn start_refresh(&mut self) {
        if let Some(worker) = self.in_flight.take() {
            self.superseded = Some(worker.rx);
        }
        self.reserved = true;
        self.in_flight = self.spawn();
    }

    fn refresh_finished(&self) -> bool {
        self.reserved && self.in_flight.is_none()
    }

    fn run_sync(&mut self) -> Result<T> {
        self.generation += 1;
        self.queued = false;
        match (self.run)() {
            Ok(value) => {
                self.error = None;
                Ok(value)
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                Err(error)
            }
        }
    }

    fn poll(&mut self) -> (Option<T>, bool) {
        if let Some(rx) = &self.superseded
            && !matches!(rx.try_recv(), Err(TryRecvError::Empty))
        {
            self.superseded = None;
        }
        let Some(flight) = &self.in_flight else {
            let queued = !self.reserved && self.queued;
            if queued {
                self.in_flight = self.spawn();
            }
            return (None, queued);
        };
        let outcome = match flight.rx.try_recv() {
            Err(TryRecvError::Empty) => return (None, false),
            Err(TryRecvError::Disconnected) => Err(self.stopped_error.to_string()),
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(format!("{error:#}")),
        };
        let current = flight.generation == self.generation;
        self.in_flight = None;
        let queued = !self.reserved && self.queued;
        let value = if current {
            match outcome {
                Ok(value) => {
                    self.error = None;
                    Some(value)
                }
                Err(error) => {
                    self.error = Some(error);
                    None
                }
            }
        } else {
            None
        };
        if queued {
            self.in_flight = self.spawn();
        }
        (value, current || queued)
    }
}

pub struct Discovery {
    devices: Slot<DeviceScan>,
    // Volume edits since this scan started. None invalidates a stale reading
    // when a failed write left the endpoint's actual state unknown.
    volume_edits: std::collections::BTreeMap<String, Option<Volume>>,
    plugins: Slot<Vec<PathBuf>>,
}

impl Discovery {
    pub fn new() -> Self {
        Self::build(
            Arc::new(|| {
                let devices = crate::audio::scan()?;
                let broadcast_detected = crate::broadcast::detected();
                Ok(DeviceScan {
                    devices,
                    broadcast_detected,
                })
            }),
            Arc::new(scan_plugins),
        )
    }

    #[cfg(test)]
    pub fn noop() -> Self {
        Self::build(
            Arc::new(|| Ok(DeviceScan::default())),
            Arc::new(|| Ok(Vec::new())),
        )
    }

    #[cfg(test)]
    pub fn with_scanners(
        devices: impl Fn() -> Result<DeviceScan> + Send + Sync + 'static,
        plugins: impl Fn() -> Result<Vec<PathBuf>> + Send + Sync + 'static,
    ) -> Self {
        Self::build(Arc::new(devices), Arc::new(plugins))
    }

    #[cfg(test)]
    pub fn with_plugin_roots(roots: [PathBuf; 2]) -> Self {
        Self::with_scanners(
            || Ok(DeviceScan::default()),
            move || scan_plugins_in(roots.clone()),
        )
    }

    fn build(devices: ScanFn<DeviceScan>, plugins: ScanFn<Vec<PathBuf>>) -> Self {
        Self {
            volume_edits: Default::default(),
            devices: Slot::new(
                "faderbird-devices",
                "Audio device scan stopped. Try again.",
                devices,
            ),
            plugins: Slot::new("faderbird-vst3", "VST3 scan stopped. Try again.", plugins),
        }
    }

    pub fn request_devices(&mut self) {
        self.devices.request();
    }

    pub fn request_plugins(&mut self) {
        self.plugins.request();
    }

    // Later callers need a new pair of scans. The caller queues their
    // replies together and starts that pair after taking the current result.
    pub fn start_refresh(&mut self) -> bool {
        if !self.devices.can_start_refresh() || !self.plugins.can_start_refresh() {
            return false;
        }
        self.volume_edits.clear();
        self.devices.start_refresh();
        self.plugins.start_refresh();
        true
    }

    // With no live callers, either completed slot can service UI requests
    // while we continue to poll its partner. A new pair still needs both.
    pub fn release_finished(&mut self) {
        if self.devices.refresh_finished() {
            self.devices.reserved = false;
        }
        if self.plugins.refresh_finished() {
            self.plugins.reserved = false;
        }
    }

    pub fn finish_refresh(&mut self) -> Option<Result<(), String>> {
        if !self.devices.refresh_finished() || !self.plugins.refresh_finished() {
            return None;
        }
        self.release_finished();
        let error = self.devices.error().or_else(|| self.plugins.error());
        Some(error.map_or(Ok(()), |e| Err(e.to_owned())))
    }

    pub fn scan_plugins_sync(&mut self) -> Result<Vec<PathBuf>> {
        self.plugins.run_sync()
    }

    pub fn poll_devices(&mut self) -> (Option<DeviceScan>, bool) {
        let (mut scan, changed) = self.devices.poll();
        if changed {
            for (id, volume) in std::mem::take(&mut self.volume_edits) {
                // Windows can enumerate an output even when reading its level fails.
                if let Some(scan) = &mut scan
                    && scan.devices.outputs.iter().any(|output| output.id == id)
                {
                    if let Some(level) = volume {
                        scan.devices.volumes.insert(id, level);
                    } else {
                        scan.devices.volumes.remove(&id);
                    }
                }
            }
        }
        (scan, changed)
    }

    pub fn volume_edited(&mut self, id: &str, level: Option<Volume>) {
        if self.devices.scanning() {
            self.volume_edits.insert(id.to_owned(), level);
        }
    }

    pub fn poll_plugins(&mut self) -> (Option<Vec<PathBuf>>, bool) {
        self.plugins.poll()
    }

    pub fn devices_scanning(&self) -> bool {
        self.devices.scanning()
    }

    pub fn plugins_scanning(&self) -> bool {
        self.plugins.scanning()
    }

    pub fn devices_error(&self) -> Option<&str> {
        self.devices.error()
    }

    pub fn plugins_error(&self) -> Option<&str> {
        self.plugins.error()
    }

    pub fn active(&self) -> bool {
        self.devices.active() || self.plugins.active()
    }
}

fn walk_plugins(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) -> Result<()> {
    if depth >= 5 {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Err(error) if depth == 0 && error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => {
            entries.with_context(|| format!("Could not read VST3 directory {}", dir.display()))?
        }
    };
    for entry in entries {
        let entry =
            entry.with_context(|| format!("Could not read VST3 entry in {}", dir.display()))?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("vst3"))
        {
            out.push(path);
        } else if entry
            .file_type()
            .with_context(|| format!("Could not determine file type of {}", path.display()))?
            .is_dir()
        {
            walk_plugins(&path, out, depth + 1)?;
        }
    }
    Ok(())
}

fn scan_plugins_in(roots: impl IntoIterator<Item = PathBuf>) -> Result<Vec<PathBuf>> {
    let mut result = vec![];
    for root in roots {
        walk_plugins(&root, &mut result, 0)?;
    }
    result.sort();
    Ok(result)
}

pub fn scan_plugins() -> Result<Vec<PathBuf>> {
    let mut roots = vec![];
    for root in ["CommonProgramFiles", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(root) {
            let mut path = PathBuf::from(dir);
            if root == "LOCALAPPDATA" {
                path.push("Programs/Common");
            }
            roots.push(path.join("VST3"));
        }
    }
    #[cfg(unix)]
    {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        if cfg!(target_os = "macos") {
            roots.push("/Library/Audio/Plug-Ins/VST3".into());
            roots.push(home.join("Library/Audio/Plug-Ins/VST3"));
        } else {
            roots.push("/usr/lib/vst3".into());
            roots.push("/usr/local/lib/vst3".into());
            roots.push(home.join(".vst3"));
        }
    }
    scan_plugins_in(roots)
}

#[cfg(test)]
pub(crate) struct ScanGate<T>(Receiver<mpsc::SyncSender<Result<T>>>);

#[cfg(test)]
impl<T: Send + 'static> ScanGate<T> {
    // Each invocation gets a separate release channel, including overlapping
    // UI and full scans. A broken test can't leave the worker waiting forever.
    pub fn pair() -> (impl Fn() -> Result<T>, Self) {
        let (started, calls) = mpsc::sync_channel(2);
        let scan = move || {
            let (release, result) = mpsc::sync_channel(1);
            started.try_send(release).unwrap();
            result.recv_timeout(std::time::Duration::from_secs(10))?
        };
        (scan, Self(calls))
    }

    pub fn next(&self) -> mpsc::SyncSender<Result<T>> {
        self.0
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
    }

    pub fn assert_idle(&self) {
        assert!(matches!(self.0.try_recv(), Err(TryRecvError::Empty)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Device;
    use anyhow::bail;
    use std::{
        sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !predicate() {
            assert!(Instant::now() < deadline, "timed out waiting for scan");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn volume_edit_survives_an_older_scan_but_not_a_fresh_one() {
        let (devices, gate) = ScanGate::pair();
        let mut discovery = Discovery::with_scanners(devices, || Ok(vec![]));
        for edited in [true, false] {
            discovery.request_devices();
            let release = gate.next();
            let mut scan = DeviceScan::default();
            for id in ["out", "unreadable"] {
                scan.devices.outputs.push(Device {
                    id: id.into(),
                    ..Default::default()
                });
            }
            scan.devices.volumes.insert(
                "out".into(),
                crate::audio::Volume {
                    percent: 30.,
                    mute: false,
                },
            );
            if edited {
                let level = crate::audio::Volume {
                    percent: 72.,
                    mute: true,
                };
                for id in ["out", "unreadable", "removed"] {
                    discovery.volume_edited(id, Some(level));
                }
            }
            release.send(Ok(scan)).unwrap();
            wait_until(|| {
                let Some(scan) = discovery.poll_devices().0 else {
                    return false;
                };
                assert!(!scan.devices.volumes.contains_key("removed"));
                let unreadable = scan.devices.volumes.get("unreadable");
                assert_eq!(
                    unreadable.map(|v| (v.percent, v.mute)),
                    edited.then_some((72., true))
                );
                let level = scan.devices.volumes["out"];
                assert_eq!(level.mute, edited);
                assert_eq!(level.percent, if edited { 72. } else { 30. });
                true
            });
        }
    }

    fn device_scan(id: &str) -> DeviceScan {
        DeviceScan {
            devices: Devices {
                inputs: vec![Device {
                    id: id.into(),
                    name: format!("Mic {id}"),
                }],
                ..Default::default()
            },
            broadcast_detected: false,
        }
    }

    #[test]
    fn device_requests_never_trigger_plugin_scans_and_vice_versa() {
        let device_calls = Arc::new(AtomicUsize::new(0));
        let plugin_calls = Arc::new(AtomicUsize::new(0));
        let d_calls = Arc::clone(&device_calls);
        let p_calls = Arc::clone(&plugin_calls);
        let mut discovery = Discovery::with_scanners(
            move || {
                d_calls.fetch_add(1, Ordering::SeqCst);
                Ok(device_scan("mic-1"))
            },
            move || {
                p_calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![PathBuf::from("Alpha.vst3")])
            },
        );

        discovery.request_devices();
        assert!(discovery.devices_scanning());
        assert!(!discovery.plugins_scanning());
        let mut got_devices = None;
        wait_until(|| {
            let (scan, _) = discovery.poll_devices();
            if scan.is_some() {
                got_devices = scan;
                true
            } else {
                false
            }
        });
        assert_eq!(got_devices.unwrap().devices.inputs[0].id, "mic-1");
        assert_eq!(device_calls.load(Ordering::SeqCst), 1);
        assert_eq!(plugin_calls.load(Ordering::SeqCst), 0);
        assert!(!discovery.devices_scanning());
        assert!(!discovery.active());

        discovery.request_plugins();
        assert!(discovery.plugins_scanning());
        assert!(!discovery.devices_scanning());
        let mut got_plugins = None;
        wait_until(|| {
            let (plugins, _) = discovery.poll_plugins();
            if plugins.is_some() {
                got_plugins = plugins;
                true
            } else {
                false
            }
        });
        assert_eq!(got_plugins.unwrap(), vec![PathBuf::from("Alpha.vst3")]);
        assert_eq!(device_calls.load(Ordering::SeqCst), 1);
        assert_eq!(plugin_calls.load(Ordering::SeqCst), 1);
        assert!(!discovery.plugins_scanning());
        assert!(!discovery.active());
    }

    #[test]
    fn coalesces_concurrent_requests_and_bounds_workers_to_one() {
        let started = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let first_enter = Arc::new(Barrier::new(2));
        let first_release = Arc::new(Barrier::new(2));

        let s = Arc::clone(&started);
        let a = Arc::clone(&active);
        let m = Arc::clone(&max_active);
        let enter = Arc::clone(&first_enter);
        let release = Arc::clone(&first_release);

        let mut discovery = Discovery::with_scanners(
            move || {
                let n = s.fetch_add(1, Ordering::SeqCst) + 1;
                let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(now, Ordering::SeqCst);
                if n == 1 {
                    enter.wait();
                    release.wait();
                }
                a.fetch_sub(1, Ordering::SeqCst);
                Ok(device_scan(&format!("mic-{n}")))
            },
            || Ok(Vec::new()),
        );

        discovery.request_devices();
        first_enter.wait();

        // Burst many requests while the first worker is still in flight.
        for _ in 0..8 {
            discovery.request_devices();
        }
        assert!(discovery.devices_scanning());
        assert_eq!(started.load(Ordering::SeqCst), 1);

        first_release.wait();

        let mut results = Vec::new();
        wait_until(|| {
            let (scan, _) = discovery.poll_devices();
            if let Some(scan) = scan {
                results.push(scan.devices.inputs[0].id.clone());
            }
            !discovery.active()
        });

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(results, vec!["mic-1", "mic-2"]);
        assert!(!discovery.devices_scanning());
        assert!(discovery.devices_error().is_none());
    }

    #[test]
    fn full_refresh_bypasses_and_invalidates_older_ui_result_and_error() {
        let (devices, device_gate) = ScanGate::pair();
        let (plugins, plugin_gate) = ScanGate::pair();
        let mut discovery = Discovery::with_scanners(devices, plugins);

        discovery.request_devices();
        discovery.request_plugins();
        let old_devices = device_gate.next();
        let old_plugins = plugin_gate.next();
        discovery.request_devices();
        discovery.request_plugins();

        assert!(discovery.start_refresh());
        let fresh_devices = device_gate.next();
        let fresh_plugins = plugin_gate.next();
        for _ in 0..8 {
            assert!(!discovery.start_refresh());
        }
        device_gate.assert_idle();
        plugin_gate.assert_idle();
        fresh_devices.send(Ok(device_scan("fresh"))).unwrap();
        wait_until(|| {
            let Some(scan) = discovery.poll_devices().0 else {
                return false;
            };
            assert_eq!(scan.devices.inputs[0].id, "fresh");
            true
        });
        assert!(discovery.finish_refresh().is_none());
        fresh_plugins.send(Ok(vec!["Fresh.vst3".into()])).unwrap();
        wait_until(|| {
            let Some(plugins) = discovery.poll_plugins().0 else {
                return false;
            };
            assert_eq!(plugins, vec![PathBuf::from("Fresh.vst3")]);
            true
        });
        assert_eq!(discovery.finish_refresh(), Some(Ok(())));
        assert!(discovery.finish_refresh().is_none());
        assert!(!discovery.devices_scanning());
        assert!(!discovery.plugins_scanning());

        old_devices.send(Ok(device_scan("stale"))).unwrap();
        old_plugins
            .send(Err(anyhow::anyhow!("stale plugin failure")))
            .unwrap();

        wait_until(|| {
            let (d, d_changed) = discovery.poll_devices();
            let (p, p_changed) = discovery.poll_plugins();
            assert!(d.is_none(), "stale device scan must be discarded");
            assert!(p.is_none(), "stale plugin scan must be discarded");
            assert!(!d_changed);
            assert!(!p_changed);
            !discovery.active()
        });

        assert!(discovery.devices_error().is_none());
        assert!(discovery.plugins_error().is_none());
    }

    #[test]
    fn ui_retry_during_full_refresh_keeps_the_batch_error_and_runs_once() {
        let (devices, device_gate) = ScanGate::pair();
        let (plugins, plugin_gate) = ScanGate::pair();
        let mut discovery = Discovery::with_scanners(devices, plugins);
        assert!(discovery.start_refresh());
        device_gate
            .next()
            .send(Err(anyhow::anyhow!("busy")))
            .unwrap();
        let plugins = plugin_gate.next();
        wait_until(|| discovery.poll_devices().1);
        for _ in 0..8 {
            discovery.request_devices();
        }
        assert!(discovery.devices_scanning());
        assert!(discovery.finish_refresh().is_none());
        device_gate.assert_idle();
        plugins.send(Ok(vec![])).unwrap();
        wait_until(|| discovery.poll_plugins().1);
        assert_eq!(discovery.finish_refresh(), Some(Err("busy".into())));

        assert!(discovery.poll_devices().1);
        device_gate.next().send(Ok(device_scan("retry"))).unwrap();
        wait_until(|| {
            let Some(scan) = discovery.poll_devices().0 else {
                return false;
            };
            assert_eq!(scan.devices.inputs[0].id, "retry");
            true
        });
        assert!(discovery.devices_error().is_none());
        assert!(!discovery.active());
        plugin_gate.assert_idle();
        device_gate.assert_idle();
    }

    #[test]
    fn failure_and_worker_panic_record_error_and_retry_recovers() {
        let attempt = Arc::new(AtomicUsize::new(0));
        let a = Arc::clone(&attempt);
        let mut discovery = Discovery::with_scanners(
            move || match a.fetch_add(1, Ordering::SeqCst) {
                0 => bail!("WASAPI busy"),
                1 => panic!("simulated worker panic"),
                _ => Ok(device_scan("recovered")),
            },
            || Ok(Vec::new()),
        );

        // Attempt 1: error
        discovery.request_devices();
        wait_until(|| {
            let (scan, _) = discovery.poll_devices();
            assert!(scan.is_none());
            !discovery.active()
        });
        assert_eq!(discovery.devices_error(), Some("WASAPI busy"));

        // Attempt 2: worker panic -> disconnected error
        discovery.request_devices();
        assert!(discovery.devices_error().is_none());
        wait_until(|| {
            let (scan, _) = discovery.poll_devices();
            assert!(scan.is_none());
            !discovery.active()
        });
        assert!(
            discovery
                .devices_error()
                .is_some_and(|e| e.contains("stopped"))
        );

        // Attempt 3: success clears error and delivers value
        discovery.request_devices();
        assert!(discovery.devices_error().is_none());
        let mut recovered = None;
        wait_until(|| {
            let (scan, _) = discovery.poll_devices();
            if scan.is_some() {
                recovered = scan;
                true
            } else {
                false
            }
        });
        assert_eq!(recovered.unwrap().devices.inputs[0].id, "recovered");
        assert!(discovery.devices_error().is_none());
    }

    #[test]
    fn plugin_scan_retains_catalog_on_error_and_replaces_it_on_recovery() -> Result<()> {
        fn refresh(discovery: &mut Discovery, catalog: &mut Vec<PathBuf>) {
            discovery.request_plugins();
            wait_until(|| {
                let (plugins, changed) = discovery.poll_plugins();
                if let Some(plugins) = plugins {
                    *catalog = plugins;
                }
                changed
            });
        }

        let dir = tempfile::tempdir()?;
        let root = dir.path().join("plugins");
        let second_root = dir.path().join("optional");
        std::fs::create_dir(&root)?;
        let original = root.join("Original.vst3");
        let replacement = root.join("Replacement.vst3");
        std::fs::write(&original, b"")?;
        let mut discovery = Discovery::with_plugin_roots([root, second_root.clone()]);
        let mut catalog = Vec::new();
        refresh(&mut discovery, &mut catalog);
        assert_eq!(catalog, std::slice::from_ref(&original));
        assert!(discovery.plugins_error().is_none());

        std::fs::rename(&original, &replacement)?;
        std::fs::write(&second_root, b"")?;
        refresh(&mut discovery, &mut catalog);
        assert_eq!(catalog, [original]);
        let error = discovery.plugins_error().expect("invalid root should fail");
        assert!(
            error.contains(&second_root.display().to_string()),
            "{error}"
        );

        std::fs::remove_file(&second_root)?;
        refresh(&mut discovery, &mut catalog);
        assert_eq!(catalog, [replacement]);
        assert!(discovery.plugins_error().is_none());
        Ok(())
    }

    #[test]
    fn scan_plugins_in_finds_nested_vst3_sorted_within_depth() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir_all(root.join("Sub/Deep"))?;
        std::fs::create_dir_all(root.join("Bundle.VST3/Contents"))?;
        std::fs::write(root.join("Bundle.VST3/Contents/Hidden.vst3"), b"")?;
        std::fs::write(root.join("Sub/Alpha.vst3"), b"")?;
        let invalid_root = root.join("Sub/Ignore.dll");
        std::fs::write(&invalid_root, b"")?;
        std::fs::create_dir_all(root.join("1/2/3/4/5"))?;
        std::fs::write(root.join("1/2/3/4/AtLimit.vst3"), b"")?;
        std::fs::write(root.join("1/2/3/4/5/TooDeep.vst3"), b"")?;

        let found = scan_plugins_in([root.to_path_buf(), root.join("missing")])?;
        assert_eq!(
            found,
            vec![
                root.join("1/2/3/4/AtLimit.vst3"),
                root.join("Bundle.VST3"),
                root.join("Sub/Alpha.vst3"),
            ]
        );

        let error = scan_plugins_in([root.to_path_buf(), invalid_root.clone()]).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("Could not read VST3 directory {}", invalid_root.display())
        );
        assert!(error.downcast_ref::<std::io::Error>().is_some());
        Ok(())
    }
}
