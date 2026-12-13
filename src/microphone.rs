//! A capture-only USB Audio Class 2 device. Windows sees a microphone, with no
//! corresponding playback endpoint for desktop sound to leak into the mix.
use crate::dsp::{Block, N, SILENCE};
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use usbip_audio::{
    Clock, MonotonicClock, Server,
    uac2::{Uac2Config, Uac2Device, Uac2Streams},
    usbip_exe,
};
use wasapi::{DeviceEnumerator, Direction};

const RATE: u64 = 48_000;
const SLOTS: usize = 16;
const LEAD: u64 = 2;
const BUS: &str = "1-1";
pub const NAME: &str = "VoxArc Mic";
const CREATE_NO_WINDOW: u32 = 0x08000000;
const SETUP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/usbip-setup.bin"));
pub fn installed() -> bool {
    usbip_exe::find().is_some_and(|p| p.is_file())
}
pub fn setup(verify_only: bool) -> Result<()> {
    let folder = std::env::temp_dir().join(format!(
        "VoxArc-{}-{}",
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
    clock: Arc<MonotonicClock>,
    slots: Mutex<Vec<Slot>>,
}
impl Feed {
    fn new() -> Self {
        Self {
            clock: Arc::new(MonotonicClock::new()),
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
    fn now(&self) -> u64 {
        self.clock.now_ns() / 10_000_000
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
}
impl Uac2Streams for Feed {
    fn playback(&self, _: u64, _: &[i32]) {}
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
        let delay = deadline.saturating_sub(self.feed.clock.now_ns());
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
    server: Server,
    exe: PathBuf,
    port: u32,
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
impl Microphone {
    // Called on a dedicated COM worker. The server stays alive across mix
    // restarts and routing changes, including Stop mix and Start mix.
    pub fn attach() -> Result<Self> {
        wasapi::initialize_mta().ok()?;
        let exe = usbip_exe::find()
            .context("Install usbip-win2 to use VoxArc Mic, then retry in Routing")?;
        ensure!(
            endpoint()?.is_none(),
            "VoxArc Mic already exists. Close the other VoxArc window and retry."
        );
        let feed = Arc::new(Feed::new());
        let server = Server::start(0, feed.clock.clone())?;
        let device = Self::device(feed.clone())?;
        server.add(BUS, Arc::new(device));
        Self::attach_server(feed, server, exe)
    }
    fn device(feed: Arc<Feed>) -> Result<Uac2Device<Arc<Feed>>> {
        let config = Uac2Config {
            // pid.codes test pair for this local build. Allocate a product
            // ID before distributing publicly. Keep the device serial stable.
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0101,
            manufacturer: "VoxArc".into(),
            product: NAME.into(),
            serial: "VoxArcMic01".into(),
            sample_rate: RATE as u32,
            playback_channels: 0,
            capture_channels: 2,
            playback_name: None,
            capture_name: None,
            capture_connector: false,
        };
        Uac2Device::new(config, feed).map_err(anyhow::Error::msg)
    }
    fn attach_server(feed: Arc<Feed>, server: Server, exe: PathBuf) -> Result<Self> {
        let response = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "--tcp-port",
                &server.port().to_string(),
                "attach",
                "--remote",
                "127.0.0.1",
                "--bus-id",
                BUS,
                "--once",
                "--terse",
            ])
            .output()?;
        let stdout = String::from_utf8_lossy(&response.stdout);
        ensure!(
            response.status.success(),
            "VoxArc Mic attach failed: {stdout} {}",
            String::from_utf8_lossy(&response.stderr)
        );
        let port = stdout
            .trim()
            .parse()
            .context("usbip did not report its port")?;
        let mut mic = Self {
            feed,
            server,
            exe,
            port,
            endpoint: String::new(),
        };
        for _ in 0..100 {
            if let Some(name) = endpoint()? {
                mic.endpoint = name;
                return Ok(mic);
            }
            thread::sleep(Duration::from_millis(150))
        }
        Err(anyhow!(
            "Windows did not activate VoxArc Mic. Check USBip and retry in Routing."
        ))
    }
}
// usbip-win2 prints a zero-padded port header and the remote URI on a later line.
fn owns_port(list: &str, port: u32, tcp_port: u16) -> bool {
    let uri = format!("usbip://127.0.0.1:{tcp_port}/{BUS}");
    let mut current = None;
    for line in list.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix("Port ") {
            current = header
                .split_once(':')
                .and_then(|(n, _)| n.parse::<u32>().ok());
        } else if current == Some(port) && line.split_whitespace().any(|s| s == uri) {
            return true;
        }
    }
    false
}
impl Drop for Microphone {
    fn drop(&mut self) {
        // Never detach another program's devices. A lost connection may
        // already have freed and reassigned this port.
        let status = Command::new(&self.exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("port")
            .output();
        if let Ok(output) = status
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if owns_port(&text, self.port, self.server.port()) {
                let _ = Command::new(&self.exe)
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["detach", "--port", &self.port.to_string()])
                    .output();
            }
        }
        self.server.remove(BUS);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
        let engine = crate::audio::start(mix.clone(), Some(feed.clone()));
        let mut frames = 0;
        let mut appended = false;
        for i in 0..9 {
            if i == 2 {
                mix.add_bus(Device {
                    id: "missing-speakers".into(),
                    name: "Speakers".into(),
                });
                engine
                    .update
                    .send((mix.clone(), Some(feed.clone())))
                    .unwrap();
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

    #[test]
    fn detach_only_our_port() {
        let ports = "Port 01: in use\n  -> usbip://127.0.0.1:51234/1-1\nPort 02: in use\n  -> usbip://127.0.0.1:51235/1-1";
        assert!(owns_port(ports, 1, 51234));
        assert!(!owns_port(ports, 1, 51235));
        assert!(!owns_port(ports, 2, 51234));
        assert!(!owns_port(ports, 1, 5123));
        assert!(!owns_port(&ports.replace("1-1", "1-10"), 1, 51234));
    }
    /// Check the full USB/IP -> Windows USB audio -> WASAPI path on an
    /// isolated serial so the user's running microphone stays silent.
    #[test]
    #[ignore = "requires usbip-win2 and briefly attaches a second test mic"]
    fn windows_tone() {
        use wasapi::{SampleType, StreamMode, WaveFormat};
        wasapi::initialize_mta().ok().unwrap();
        let feed = Arc::new(Feed::new());
        let server = Server::start(0, feed.clock.clone()).unwrap();
        let mut cfg = Microphone::device(feed.clone()).unwrap().config().clone();
        cfg.serial = "VoxArcAudioProbe02".into();
        cfg.product = "VoxArc Audio Probe".into();
        cfg.product_id = 0x0002;
        let device = Uac2Device::new(cfg, feed.clone()).unwrap();
        server.add(BUS, Arc::new(device));
        let exe = usbip_exe::find().unwrap();
        let port = usbip_exe::attach(&exe, server.port(), BUS).unwrap();
        let devices = DeviceEnumerator::new().unwrap();
        let d = (0..100)
            .find_map(|_| {
                thread::sleep(Duration::from_millis(100));
                let list = devices.get_device_collection(Direction::Capture).unwrap();
                (&list).into_iter().flatten().find(|d| {
                    d.get_friendlyname()
                        .is_ok_and(|s| s.contains("VoxArc Audio Probe"))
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
        usbip_exe::detach(&exe, port).unwrap();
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
    fn usb_capture_is_stereo_48k_and_silent_after_stop() {
        use usbip_audio::{IsoTiming, Setup, UsbDevice};
        let feed = Arc::new(Feed::new());
        let device = Microphone::device(feed.clone()).unwrap();
        assert_eq!(device.config().playback_channels, 0);
        let descriptor = device.device_descriptor();
        let name = device
            .control(
                Setup {
                    request_type: 0x80,
                    request: 6,
                    value: 0x300 + descriptor[15] as u16,
                    index: 0x409,
                    length: 255,
                },
                &[],
            )
            .unwrap();
        assert_eq!(
            String::from_utf16(
                &name[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| u16::from_le_bytes(*p))
                    .collect::<Vec<_>>()
            )
            .unwrap(),
            "VoxArc Mic"
        );
        let mut writer = feed.writer();
        let timing = IsoTiming {
            start_ns: (writer.next + LEAD) * 10_000_000,
            packet_ns: 125_000,
        };
        writer.write(&[[0.25, -0.5]; N]);
        let mut data = vec![];
        let packets = device.iso_in(0x82, timing, &[48; 80], &mut data);
        assert_eq!(packets, vec![48; 80]);
        assert_eq!(data.len(), N * 8);
        for frame in data.as_chunks::<8>().0 {
            assert_eq!(frame[..4], (1i32 << 29).to_le_bytes());
            assert_eq!(frame[4..], (-(1i32 << 30)).to_le_bytes());
        }
        drop(writer);
        data.clear();
        device.iso_in(0x82, timing, &[48; 80], &mut data);
        assert!(data.iter().all(|&v| v == 0));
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
