//! Decoupled background discovery for audio devices and VST3 plug-ins.
use crate::audio::Devices;
use anyhow::Result;
use std::{
    path::PathBuf,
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
        self.in_flight.is_some() || self.queued
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn spawn(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        let run = Arc::clone(&self.run);
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name(self.thread_name.into())
            .spawn(move || {
                let _ = tx.send(run());
            }) {
            Ok(_) => {
                self.in_flight = Some(InFlight { generation, rx });
            }
            Err(error) => {
                self.error = Some(format!("Could not start scan: {error}"));
            }
        }
    }

    fn request(&mut self) {
        self.error = None;
        if self.in_flight.is_some() {
            self.queued = true;
        } else {
            self.spawn();
        }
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
        let Some(flight) = &self.in_flight else {
            if self.queued {
                self.queued = false;
                self.spawn();
                return (None, true);
            }
            return (None, false);
        };
        let outcome = match flight.rx.try_recv() {
            Err(TryRecvError::Empty) => return (None, false),
            Err(TryRecvError::Disconnected) => Err(self.stopped_error.to_string()),
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(format!("{error:#}")),
        };
        let generation = flight.generation;
        self.in_flight = None;
        let current = generation == self.generation;
        let queued = std::mem::take(&mut self.queued);
        let value = if current {
            match outcome {
                Ok(value) => {
                    self.error = None;
                    Some(value)
                }
                Err(error) => {
                    if !queued {
                        self.error = Some(error);
                    }
                    None
                }
            }
        } else {
            None
        };
        if queued {
            self.spawn();
        }
        (value, current || queued)
    }
}

pub struct Discovery {
    devices: Slot<DeviceScan>,
    // Windows volume edits completed after the current scan started.
    volume_edits: std::collections::BTreeMap<String, crate::audio::Volume>,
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
            Arc::new(|| Ok(scan_plugins())),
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

    pub fn scan_devices_sync(&mut self) -> Result<DeviceScan> {
        self.volume_edits.clear();
        self.devices.run_sync()
    }

    pub fn scan_plugins_sync(&mut self) -> Result<Vec<PathBuf>> {
        self.plugins.run_sync()
    }

    pub fn poll_devices(&mut self) -> (Option<DeviceScan>, bool) {
        let (mut scan, changed) = self.devices.poll();
        if changed {
            for (id, volume) in std::mem::take(&mut self.volume_edits) {
                if let Some(level) = scan.as_mut().and_then(|s| s.devices.volumes.get_mut(&id)) {
                    *level = volume;
                }
            }
        }
        (scan, changed)
    }

    pub fn volume_edited(&mut self, id: &str, level: crate::audio::Volume) {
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

fn walk_plugins(path: PathBuf, out: &mut Vec<PathBuf>, depth: usize) {
    if depth == 0 {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("vst3"))
            {
                out.push(path);
            } else if entry.file_type().is_ok_and(|f| f.is_dir()) {
                walk_plugins(path, out, depth - 1);
            }
        }
    }
}

fn scan_plugins_in(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut result = vec![];
    for root in roots {
        walk_plugins(root, &mut result, 5);
    }
    result.sort();
    result
}

pub fn scan_plugins() -> Vec<PathBuf> {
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
        let mut discovery = Discovery::with_scanners(
            || {
                let mut scan = DeviceScan::default();
                scan.devices.volumes.insert(
                    "out".into(),
                    crate::audio::Volume {
                        percent: 30.,
                        mute: false,
                    },
                );
                Ok(scan)
            },
            || Ok(vec![]),
        );
        for edited in [true, false] {
            discovery.request_devices();
            if edited {
                let level = crate::audio::Volume {
                    percent: 72.,
                    mute: true,
                };
                discovery.volume_edited("out", level);
                discovery.volume_edited("removed", level);
            }
            wait_until(|| {
                let Some(scan) = discovery.poll_devices().0 else {
                    return false;
                };
                assert_eq!(scan.devices.volumes.len(), 1);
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
    fn sync_scan_invalidates_older_in_flight_async_result_and_error() {
        let d_enter = Arc::new(Barrier::new(2));
        let d_release = Arc::new(Barrier::new(2));
        let d_calls = Arc::new(AtomicUsize::new(0));
        let p_enter = Arc::new(Barrier::new(2));
        let p_release = Arc::new(Barrier::new(2));
        let p_calls = Arc::new(AtomicUsize::new(0));

        let de = Arc::clone(&d_enter);
        let dr = Arc::clone(&d_release);
        let dc = Arc::clone(&d_calls);
        let pe = Arc::clone(&p_enter);
        let pr = Arc::clone(&p_release);
        let pc = Arc::clone(&p_calls);

        let mut discovery = Discovery::with_scanners(
            move || {
                let n = dc.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    de.wait();
                    dr.wait();
                    Ok(device_scan("stale"))
                } else {
                    Ok(device_scan("fresh-sync"))
                }
            },
            move || {
                let n = pc.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    pe.wait();
                    pr.wait();
                    bail!("stale plugin failure")
                } else {
                    Ok(vec![PathBuf::from("Fresh.vst3")])
                }
            },
        );

        discovery.request_devices();
        discovery.request_plugins();
        d_enter.wait();
        p_enter.wait();

        // Synchronous scans supersede both in-flight background scans.
        let sync_devices = discovery.scan_devices_sync().unwrap();
        let sync_plugins = discovery.scan_plugins_sync().unwrap();
        assert_eq!(sync_devices.devices.inputs[0].id, "fresh-sync");
        assert_eq!(sync_plugins, vec![PathBuf::from("Fresh.vst3")]);
        assert!(!discovery.devices_scanning());
        assert!(!discovery.plugins_scanning());

        d_release.wait();
        p_release.wait();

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
    fn scan_plugins_in_finds_nested_vst3_sorted_within_depth() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir_all(root.join("Sub/Deep"))?;
        std::fs::create_dir_all(root.join("Bundle.VST3/Contents"))?;
        std::fs::write(root.join("Sub/Alpha.vst3"), b"")?;
        std::fs::write(root.join("Sub/Ignore.dll"), b"")?;
        std::fs::create_dir_all(root.join("1/2/3/4/5"))?;
        std::fs::write(root.join("1/2/3/4/5/TooDeep.vst3"), b"")?;

        let found = scan_plugins_in([root.to_path_buf(), root.join("missing")]);
        assert_eq!(
            found,
            vec![root.join("Bundle.VST3"), root.join("Sub/Alpha.vst3")]
        );
        Ok(())
    }
}
