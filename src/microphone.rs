//! A capture-only USB Audio Class 2 device. Windows sees a microphone, with no
//! corresponding playback endpoint for desktop sound to leak into the mix.
use crate::dsp::{Block, N, SILENCE};
use anyhow::{Context, Result, ensure};
use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use usbip::Server;
use wasapi::{DeviceEnumerator, Direction};
mod controller;
mod uac2;
mod usbip;

const SLOTS: usize = 16;
const LEAD: u64 = 2;
const BUS: &str = "1-1";
pub const NAME: &str = "Faderbird Mic";
const CREATE_NO_WINDOW: u32 = 0x08000000;
const SETUP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/usbip-setup.bin"));
pub fn installed() -> bool {
    controller::path().is_ok()
}
pub fn setup(verify_only: bool) -> Result<()> {
    let folder = std::env::temp_dir().join(format!(
        "Faderbird-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&folder)?;
    let package = folder.join("USBip-0.9.8.1-x64.exe");
    let result = (|| {
        if !SETUP.is_empty() {
            std::fs::write(&package, SETUP)?;
        }
        let powershell =
            PathBuf::from(std::env::var_os("SystemRoot").context("Missing SystemRoot")?)
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let script = format!(
            "$VerifyOnly = ${verify_only}\n{}",
            include_str!("setup.ps1")
        );
        let out = Command::new(powershell)
            // A developer shell may export PowerShell 7 module paths to 5.1.
            .env_remove("PSModulePath")
            .current_dir(&folder)
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(())
    })();
    let _ = std::fs::remove_file(package);
    let _ = std::fs::remove_dir(folder);
    result
}

// Timestamp the slots with the USB clock, so starting a recording after a
// long idle never replays samples that were mixed before the app connected.
struct Slot {
    index: u64,
    samples: Block,
}
pub struct Feed {
    clock: std::time::Instant,
    slots: Mutex<Vec<Slot>>,
}
impl Feed {
    fn new() -> Self {
        Self {
            clock: std::time::Instant::now(),
            slots: Mutex::new(
                (0..SLOTS)
                    .map(|_| Slot {
                        index: u64::MAX,
                        samples: SILENCE,
                    })
                    .collect(),
            ),
        }
    }
    fn now_ns(&self) -> u64 {
        self.clock.elapsed().as_nanos() as u64
    }
    fn now(&self) -> u64 {
        self.now_ns() / 10_000_000
    }
    fn publish(&self, index: u64, samples: &Block) {
        let mut slots = self.slots.lock().unwrap();
        let slot = &mut slots[index as usize % SLOTS];
        slot.index = index;
        slot.samples = *samples;
    }
    pub fn writer(self: &Arc<Self>) -> Writer {
        Writer {
            feed: self.clone(),
            next: self.now(),
        }
    }

    fn capture(&self, frame: u64, samples: &mut [i32]) {
        let slots = self.slots.lock().unwrap();
        for (i, stereo) in samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let pos = frame + i as u64;
            let index = pos / N as u64;
            let slot = &slots[index as usize % SLOTS];
            if slot.index == index {
                *stereo = slot.samples[pos as usize % N]
                    .map(|x| ((x.clamp(-1., 1.) * 2147483648.) as i32) & !255)
            } else {
                *stereo = [0; 2]
            }
        }
    }
}
pub struct Writer {
    feed: Arc<Feed>,
    next: u64,
}
impl Writer {
    pub fn pace(&mut self) {
        let now = self.feed.now();
        if now > self.next + 1 {
            self.next = now
        }
        let deadline = self.next * 10_000_000;
        let delay = deadline.saturating_sub(self.feed.now_ns());
        if delay > 0 {
            thread::sleep(Duration::from_nanos(delay))
        }
    }
    pub fn write(&mut self, b: &Block) {
        self.feed.publish(self.next + LEAD, b);
        self.next += 1;
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        for slot in self.feed.slots.lock().unwrap().iter_mut() {
            slot.index = u64::MAX
        }
    }
}
pub struct Microphone {
    pub feed: Arc<Feed>,
    pub endpoint: String,
    server: Arc<Mutex<Option<Server>>>,
}

// The window can release the loopback socket synchronously during suspend,
// without borrowing Rune's state or keeping a retired attachment alive.
#[derive(Default)]
pub(crate) struct SuspendHandle(std::sync::Weak<Mutex<Option<Server>>>);

impl SuspendHandle {
    pub(crate) fn suspend(&self) {
        if let Some(slot) = self.0.upgrade() {
            let server = slot.lock().unwrap().take();
            drop(server);
        }
    }
}
fn check_controller(repair: bool) -> Result<()> {
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").context("Missing SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = format!("$Repair = ${repair}\n{}", include_str!("repair-mic.ps1"));
    let out = Command::new(powershell)
        .env_remove("PSModulePath")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

fn endpoint() -> Result<Option<String>> {
    let devices = DeviceEnumerator::new()?.get_device_collection(Direction::Capture)?;
    for d in (&devices).into_iter().flatten() {
        let name = d.get_friendlyname()?;
        if name.contains(NAME) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}
// WASAPI enumeration can fail while Windows rebuilds the device list on wake.
// Keep the last error if the device list never becomes readable.
fn wait_for_device<T>(
    retries: usize,
    interval: Duration,
    mut probe: impl FnMut() -> Result<T>,
    ready: impl Fn(&T) -> bool,
) -> Result<T> {
    for _ in 0..retries {
        if let Ok(value) = probe()
            && ready(&value)
        {
            return Ok(value);
        }
        thread::sleep(interval);
    }
    probe()
}

impl Microphone {
    pub(crate) fn suspend_handle(&self) -> SuspendHandle {
        SuspendHandle(Arc::downgrade(&self.server))
    }

    pub(crate) fn suspended(&self) -> bool {
        self.server.lock().unwrap().is_none()
    }

    // Called on a dedicated COM worker. The server stays alive across mix
    // restarts and routing changes, including Stop mix and Start mix.
    pub fn attach(repair: bool, resume: Option<Arc<Feed>>) -> Result<Self> {
        wasapi::initialize_mta().ok()?;
        // Windows can still be removing the old endpoint on wake or a quick relaunch.
        // Repair needs the first readable result, even if the mic is already gone.
        let existing = wait_for_device(20, Duration::from_millis(100), endpoint, |found| {
            repair || (found.is_none() && (resume.is_none() || installed()))
        })?;
        if existing.is_some() {
            check_controller(repair).context("Windows already lists Faderbird Mic")?;
            ensure!(repair, "{}", crate::STALE_MIC);
            ensure!(
                wait_for_device(
                    50,
                    Duration::from_millis(100),
                    || { Ok(endpoint()?.is_none() && installed()) },
                    |ready| *ready
                )?,
                "USBip is still restarting. Retry Connect in Routing."
            );
        }
        let feed = resume.unwrap_or_else(|| Arc::new(Feed::new()));
        let server = Server::start(feed.clone(), uac2::MIC)?;
        controller::attach(server.port)
            .context("Could not connect Faderbird Mic to the USB/IP controller")?;
        let endpoint = wait_for_device(99, Duration::from_millis(150), endpoint, Option::is_some)?
            .context("Windows did not activate Faderbird Mic. Check USBip and retry in Routing.")?;
        Ok(Self {
            feed,
            server: Arc::new(Mutex::new(Some(server))),
            endpoint,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn repair_accepts_the_first_readable_presence_result() {
        for found in [None, Some(NAME)] {
            let mut probes = [Err(anyhow!("not ready")), Ok(found)].into_iter();
            let result = wait_for_device(3, Duration::ZERO, || probes.next().unwrap(), |_| true);
            assert_eq!(result.unwrap(), found);
        }
    }

    #[test]
    fn wake_retries_transient_audio_errors_but_preserves_a_persistent_failure() {
        let mut probes = [Err(anyhow!("not ready")), Ok(None), Ok(Some(NAME))].into_iter();
        let result = wait_for_device(
            3,
            Duration::ZERO,
            || probes.next().unwrap(),
            Option::is_some,
        )
        .unwrap();
        assert_eq!(result, Some(NAME));

        let mut calls = 0;
        let error = wait_for_device::<()>(
            2,
            Duration::ZERO,
            || {
                calls += 1;
                Err(anyhow!("audio error {calls}"))
            },
            |_| true,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "audio error 3");
    }

    fn local_mic(feed: Arc<Feed>) -> Microphone {
        let server = Server::start(feed.clone(), uac2::MIC).unwrap();
        Microphone {
            feed,
            endpoint: NAME.into(),
            server: Arc::new(Mutex::new(Some(server))),
        }
    }

    #[test]
    fn failed_wake_stops_only_a_mix_using_the_missing_mic() {
        for uses_mic in [true, false] {
            let mut s = crate::State::test_state();
            s.session.add_bus(if uses_mic {
                crate::model::Device::virtual_mic()
            } else {
                crate::model::Device::default()
            });
            let mut engine = crate::audio::test_engine_for(&s.session);
            let (_reports, receiver) = std::sync::mpsc::channel();
            engine.report = receiver;
            s.engine = Some(engine);
            let mic = local_mic(Arc::new(Feed::new()));
            mic.suspend_handle().suspend();
            s.mic = Some(mic);
            s.resume_mic();
            let worker = s.test_workers.as_mut().unwrap().attach.take().unwrap();
            worker.send(Err(anyhow!(crate::STALE_MIC))).unwrap();
            let mut rt =
                rune::Runtime::new(s, crate::ui::view, (1070., 650.), rune::Env::new(true, 1.));
            rt.update(|s, tx| {
                s.poll(0., tx);
            });
            assert_eq!(rt.state.engine.is_none(), uses_mic);
            assert!(rt.state.resuming_feed.is_none());
            assert_eq!(rt.state.mic_error, crate::STALE_MIC);
        }
    }

    #[test]
    fn sleep_releases_only_our_socket_and_wake_reuses_the_feed_once() {
        use std::net::{Ipv4Addr, TcpStream};
        let feed = Arc::new(Feed::new());
        let mic = local_mic(feed.clone());
        let port = mic.server.lock().unwrap().as_ref().unwrap().port;
        let handle = mic.suspend_handle();
        let mut state = crate::State::test_state();
        state.mic = Some(mic);
        state.resume_mic();
        assert!(state.attaching.is_none());
        handle.suspend();
        handle.suspend();
        assert!(std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
        state.resume_mic();
        assert!(state.mic.is_none() && state.attaching.is_some());
        assert!(Arc::ptr_eq(state.resuming_feed.as_ref().unwrap(), &feed));
        let worker = state.test_workers.as_mut().unwrap().attach.take().unwrap();
        state.resume_mic();
        assert!(state.test_workers.as_ref().unwrap().attach.is_none());
        let restored = local_mic(feed.clone());
        let new_port = restored.server.lock().unwrap().as_ref().unwrap().port;
        worker.send(Ok(restored)).unwrap();
        let mut rt = rune::Runtime::new(
            state,
            crate::ui::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        );
        rt.update(|s, tx| {
            s.poll(0., tx);
        });
        handle.suspend();
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, new_port)).is_ok());
        assert!(rt.state.resuming_feed.is_none());
        assert!(Arc::ptr_eq(&rt.state.mic.as_ref().unwrap().feed, &feed));
        assert!(rt.state.engine.is_none());
    }

    #[cfg(not(feature = "portable"))]
    #[test]
    fn missing_headset_keeps_the_in_memory_virtual_output_running() {
        use crate::model::{Channel, Device, Fx, Session};
        let mut mix = Session::default();
        let missing = Device {
            id: "absent-headset".into(),
            name: "Headset".into(),
        };
        mix.add_bus(Device::virtual_mic());
        mix.add_bus(missing.clone());
        mix.reference = Some(missing.clone());
        let mut mic = Channel::new(
            Device {
                id: "absent-mic".into(),
                name: "Mic".into(),
            },
            2,
        );
        mic.stages
            .iter_mut()
            .find(|s| s.kind == Fx::Echo)
            .unwrap()
            .on = true;
        mix.inputs.push(mic);
        mix.inputs.push(Channel::new(missing.loopback(), 2));
        let feed = Arc::new(Feed::new());
        let mut engine = crate::audio::start(mix.clone(), Some(feed.clone()));
        let mut frames = 0;
        let mut appended = false;
        for i in 0..9 {
            if i == 2 {
                mix.add_bus(Device {
                    id: "missing-speakers".into(),
                    name: "Speakers".into(),
                });
                engine.publish(mix.clone(), Some(feed.clone()));
            }
            let meters = engine
                .report
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert!(meters.frames > frames);
            frames = meters.frames;
            assert!(meters.output_error(0).is_none());
            assert!(meters.output_error(1).is_some());
            assert_eq!(meters.outputs[1], 0.);
            assert!(meters.reference_error.is_some());
            assert!(meters.inputs[1].offline);
            if meters.matches(&mix) && i >= 2 {
                assert!(meters.output_error(2).is_some());
                appended = true;
            }
        }
        assert!(appended);
        engine.retire().join().unwrap();
    }

    /// Check the full USB/IP -> Windows USB audio -> WASAPI path on an
    /// isolated serial so the user's running microphone stays silent.
    #[test]
    #[ignore = "requires usbip-win2 and briefly attaches a second test mic"]
    fn windows_tone() {
        use wasapi::{SampleType, StreamMode, WaveFormat};
        wasapi::initialize_mta().ok().unwrap();
        let feed = Arc::new(Feed::new());
        let server = Server::start(
            feed.clone(),
            uac2::Identity {
                serial: "FaderbirdAudioProbe02",
                name: "Faderbird Audio Probe",
                pid: 2,
            },
        )
        .unwrap();
        controller::attach(server.port).unwrap();
        let devices = DeviceEnumerator::new().unwrap();
        let d = (0..100)
            .find_map(|_| {
                thread::sleep(Duration::from_millis(100));
                let list = devices.get_device_collection(Direction::Capture).unwrap();
                (&list).into_iter().flatten().find(|d| {
                    d.get_friendlyname()
                        .is_ok_and(|s| s.contains("Faderbird Audio Probe"))
                })
            })
            .expect("probe did not enumerate");
        let mut client = d.get_iaudioclient().unwrap();
        // Raw capture isolates the driver from Windows microphone noise suppression.
        client
            .set_properties(
                wasapi::AudioClientProperties::new().set_option(wasapi::StreamOption::Raw),
            )
            .unwrap();
        let format = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
        client
            .initialize_client(
                &format,
                Direction::Capture,
                StreamMode::PollingShared {
                    autoconvert: true,
                    buffer_duration_hns: 800000,
                },
                None,
            )
            .unwrap();
        let capture = client.get_audiocaptureclient().unwrap();
        client.start_stream().unwrap();
        let mut writer = feed.writer();
        let tone: Block =
            std::array::from_fn(|i| [0.01 * (i as f32 * std::f32::consts::TAU / 48.).sin(); 2]);
        let mut buf = vec![0u8; 9600 * 8];
        let mut peaks = vec![];
        for i in 0..115 {
            writer.pace();
            writer.write(if (10..90).contains(&i) {
                &tone
            } else {
                &SILENCE
            });
            while capture.get_next_packet_size().unwrap().unwrap_or(0) > 0 {
                let (n, _) = capture.read_from_device(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                let mut bins = [0f32; 2];
                for (j, f) in buf[..n as usize * 8].as_chunks::<8>().0.iter().enumerate() {
                    let (s, c) = (j as f32 * std::f32::consts::TAU / 48.).sin_cos();
                    let x = f32::from_le_bytes(f[..4].try_into().unwrap());
                    bins[0] += s * x;
                    bins[1] += c * x;
                }
                peaks.push(bins[0].hypot(bins[1]) * 2. / n as f32);
            }
        }
        client.stop_stream().unwrap();
        drop(capture);
        drop(client);
        drop(d);
        drop(server);
        assert!(
            (0..50).any(|_| {
                thread::sleep(Duration::from_millis(100));
                let list = devices.get_device_collection(Direction::Capture).unwrap();
                !(&list).into_iter().flatten().any(|dev| {
                    dev.get_friendlyname()
                        .is_ok_and(|s| s.contains("Faderbird Audio Probe"))
                })
            }),
            "one-shot microphone remained attached"
        );
        let active = peaks.iter().filter(|&&p| p > 0.001).count();
        eprintln!(
            "1 kHz tone detected in {active} of {} packets. Peak {}",
            peaks.len(),
            peaks.iter().copied().fold(0f32, f32::max)
        );
        assert!(active > 45);
        assert!(peaks.last().unwrap() < &0.00001);
    }
    #[test]
    #[ignore = "verifies the pinned driver package without installing it"]
    fn verify_package() {
        setup(true).unwrap()
    }
    #[test]
    fn reads_across_blocks_and_expires() {
        let feed = Arc::new(Feed::new());
        let mut samples = [1; 4];
        feed.publish(0, &[[0.25, -0.25]; N]);
        feed.publish(1, &[[0.5, -0.5]; N]);
        feed.capture(N as u64 - 1, &mut samples);
        assert_eq!(samples, [1 << 29, -(1 << 29), 1 << 30, -(1 << 30)]);
        feed.capture((N * SLOTS) as u64, &mut samples);
        assert_eq!(samples, [0; 4]);
        drop(feed.writer());
        feed.capture(0, &mut samples);
        assert_eq!(samples, [0; 4]);
    }
}
