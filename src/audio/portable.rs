//! Core Audio and ALSA devices share the same 48 kHz processing graph as WASAPI.
use super::*;
use cpal::{
    Device as Endpoint, FromSample, Sample, SampleFormat, SizedSample, Stream,
    SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub fn init() -> Result<()> {
    Ok(())
}
pub(super) fn app_start(_: u32) -> Option<u64> {
    None // Process loopback is only supported by WASAPI.
}
pub fn pressed(_: u8) -> bool {
    false
}
pub fn set_volume(_: String, _: Option<f32>, _: Option<bool>) -> Result<Volume> {
    anyhow::bail!("Use the output gain in Routing or your system volume controls.")
}
fn device(d: Endpoint) -> Option<Device> {
    Some(Device {
        id: d.id().ok()?.to_string(),
        name: d.description().ok()?.name().to_owned(),
    })
}
pub(super) fn headphones(desc: &cpal::DeviceDescription) -> bool {
    use cpal::{DeviceType, InterfaceType};
    if matches!(
        desc.interface_type(),
        InterfaceType::Virtual | InterfaceType::Aggregate
    ) {
        return false;
    }
    match desc.device_type() {
        DeviceType::Headphones | DeviceType::Headset => true,
        // Core Audio and ALSA often expose only a descriptive endpoint name.
        DeviceType::Unknown if !cfg!(windows) => {
            let name = desc.name().to_lowercase();
            ["headphones", "headset", "earbuds"]
                .iter()
                .any(|kind| name.contains(kind))
                && !["virtual", "monitor", "sink"]
                    .iter()
                    .any(|kind| name.contains(kind))
        }
        _ => false,
    }
}
pub fn scan() -> Result<Devices> {
    let host = cpal::default_host();
    let mut devices = Devices {
        inputs: host.input_devices()?.filter_map(device).collect(),
        ..Devices::default()
    };
    for endpoint in host.output_devices()? {
        if let (Ok(id), Ok(desc)) = (endpoint.id(), endpoint.description()) {
            let id = id.to_string();
            if headphones(&desc) {
                devices.headphones.insert(id.clone());
            }
            devices.outputs.push(Device {
                id,
                name: desc.name().to_owned(),
            });
        }
    }
    Ok(devices)
}
fn open(d: &Device, input: bool) -> Result<(Endpoint, SupportedStreamConfig)> {
    let ep = cpal::default_host()
        .device_by_id(&d.id.parse()?)
        .context("Device disconnected")?;
    let ranges: Vec<_> = if input {
        ep.supported_input_configs()?.collect()
    } else {
        ep.supported_output_configs()?.collect()
    };
    let cfg = ranges
        .into_iter()
        .filter_map(|c| c.try_with_sample_rate(48000))
        .filter(|c| {
            matches!(
                c.sample_format(),
                SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16
            ) && c.channels() > 0
        })
        .min_by_key(|c| {
            (
                c.channels().abs_diff(2),
                c.sample_format() != SampleFormat::F32,
            )
        })
        .context("Choose a device supporting 48 kHz float or 16-bit audio")?;
    Ok((ep, cfg))
}
// Keep allocation outside the real-time callback. The observed period
// controls the refill watermark, including devices with variable periods.
const LIMIT: usize = 65536;
fn target(period: usize) -> Result<usize> {
    ensure!(
        period <= (LIMIT - 2 * N) / 2,
        "Audio device period too large ({period} frames)"
    );
    Ok(2 * period.max(N) + N)
}
fn queue_limit(period: usize, master_period: usize) -> Result<usize> {
    // A secondary sink receives a whole master refill in one burst.
    Ok((target(period.max(master_period))? + 3 * N).min(LIMIT))
}
#[test]
fn refill_covers_large_device_periods() {
    assert_eq!(target(128).unwrap(), N * 3);
    for period in [512, 2048, 4096, 16384] {
        let fill = target(period).unwrap().div_ceil(N) * N;
        assert!(fill >= 2 * period && fill <= LIMIT);
        assert!(queue_limit(N, period).unwrap() >= fill);
        assert!(queue_limit(period, N).unwrap() >= fill);
    }
    assert!(target(LIMIT).is_err());
}
type Queue = Arc<Mutex<VecDeque<Frame>>>;
struct Port {
    _stream: Option<Stream>,
    frames: Queue,
    period: Arc<AtomicUsize>,
    errors: Receiver<cpal::StreamError>,
}
impl Port {
    fn start(d: &Device, input: bool) -> Result<Self> {
        let (ep, cfg) = open(d, input)?;
        match cfg.sample_format() {
            SampleFormat::F32 => Self::build::<f32>(ep, cfg, input),
            SampleFormat::I16 => Self::build::<i16>(ep, cfg, input),
            SampleFormat::U16 => Self::build::<u16>(ep, cfg, input),
            _ => anyhow::bail!("Unsupported sample format"),
        }
    }
    fn build<T: SizedSample + FromSample<f32>>(
        ep: Endpoint,
        cfg: SupportedStreamConfig,
        input: bool,
    ) -> Result<Self>
    where
        f32: FromSample<T>,
    {
        let channels = cfg.channels() as usize;
        let frames = Arc::new(Mutex::new(VecDeque::<Frame>::with_capacity(LIMIT)));
        let q = frames.clone();
        let period = Arc::new(AtomicUsize::new(N));
        let observed = period.clone();
        let (tx, errors) = mpsc::sync_channel(1);
        let err = move |e| {
            let _ = tx.try_send(e);
        };
        let stream = if input {
            ep.build_input_stream(
                &cfg.config(),
                move |data: &[T], _| {
                    let Ok(mut buf) = q.try_lock() else { return };
                    for frame in data.chunks_exact(channels) {
                        let left = f32::from_sample(frame[0]);
                        let right = frame.get(1).copied().map(f32::from_sample).unwrap_or(left);
                        if buf.len() == LIMIT {
                            buf.pop_front();
                        }
                        buf.push_back([left, right]);
                    }
                },
                err,
                None,
            )?
        } else {
            ep.build_output_stream(
                &cfg.config(),
                move |data: &mut [T], _| {
                    observed.fetch_max(data.len() / channels, Ordering::Relaxed);
                    data.fill(T::EQUILIBRIUM);
                    let Ok(mut buf) = q.try_lock() else { return };
                    for frame in data.chunks_exact_mut(channels) {
                        let Some([l, r]) = buf.pop_front() else { break };
                        if channels == 1 {
                            frame[0] = T::from_sample((l + r) * 0.5);
                        } else {
                            frame[0] = T::from_sample(l);
                            frame[1] = T::from_sample(r);
                        }
                    }
                },
                err,
                None,
            )?
        };
        stream.play()?;
        Ok(Self {
            _stream: Some(stream),
            frames,
            period,
            errors,
        })
    }
    fn check(&mut self) -> Result<()> {
        if let Ok(e) = self.errors.try_recv() {
            // CPAL 0.17's ALSA stream drop joins a writer that can still be
            // retrying a failed device. Don't block the healthy mix on it.
            #[cfg(target_os = "linux")]
            if let Some(stream) = self._stream.take() {
                self.frames.lock().unwrap().clear();
                thread::spawn(move || drop(stream));
            }
            return Err(e.into());
        }
        Ok(())
    }
}
pub(super) struct Source(Port, CaptureGate);
impl Source {
    pub(super) fn new(d: &Device) -> Result<Self> {
        Ok(Self(Port::start(d, true)?, CaptureGate::default()))
    }
    pub(super) fn observe_gate(&mut self, open: bool) {
        if !open {
            self.1.closed = true;
        } else if self.1.closed
            && let Ok(queue) = self.0.frames.try_lock()
        {
            // Count the blocked prefix at unmute so callbacks arriving before
            // playback refills are preserved. An in-flight callback keeps the
            // gate closed until we can take a consistent snapshot.
            self.1.begin(true, queue.len());
        }
    }
    pub(super) fn capture(&mut self, open: bool) -> Result<Option<CapturePacket>> {
        self.0.check()?;
        let mut q = self.0.frames.lock().unwrap();
        Ok(capture_packet(&mut q, &mut self.1, open))
    }
}

fn capture_packet(
    q: &mut VecDeque<Frame>,
    gate: &mut CaptureGate,
    open: bool,
) -> Option<CapturePacket> {
    gate.begin(open, q.len());
    if q.len() < N {
        return None;
    }
    let mut raw = SILENCE;
    for frame in &mut raw {
        *frame = q.pop_front().unwrap();
    }
    Some(CapturePacket {
        raw,
        blocked: gate.consume(N),
    })
}

#[cfg(test)]
fn buffered_source() -> (Source, Queue) {
    let q = Queue::default();
    let port = Port {
        _stream: None,
        frames: q.clone(),
        period: Arc::new(AtomicUsize::new(4096)),
        errors: mpsc::channel().1,
    };
    (Source(port, CaptureGate::default()), q)
}

#[test]
fn playback_wait_cannot_reopen_an_input_without_an_echo_reference() -> Result<()> {
    let mut ch = Channel::new(Device::default(), 0);
    ch.stages
        .iter_mut()
        .find(|s| s.kind == Fx::Echo)
        .unwrap()
        .on = true;
    let (mut source, q) = buffered_source();
    assert!(source.capture(false)?.is_none());
    source.observe_gate(input_open(&ch, false, false, false));
    q.lock().unwrap().extend([[0.25; 2]; N]);
    let recovered = source
        .capture(input_open(&ch, true, false, false))?
        .unwrap();
    assert_eq!(recovered.blocked, N);
    q.lock().unwrap().extend([[0.5; 2]; N]);
    assert_eq!(source.capture(true)?.unwrap().blocked, 0);
    Ok(())
}

#[test]
fn gate_closures_between_playback_refills_protect_the_whole_callback() {
    for reason in ["mute", "solo", "hold"] {
        let mut channel = Channel::new(Device::default(), 0);
        let (mut source, q) = buffered_source();
        channel.mute = reason == "mute";
        channel.key = if reason == "hold" { 0x76 } else { 0 };
        channel.talk = false;
        source.observe_gate(input_open(
            &channel,
            true,
            reason == "solo",
            reason == "hold",
        ));
        // A complete capture callback arrives while playback is still full.
        q.lock().unwrap().extend([[0.5; 2]; 4096]);
        channel.mute = false;
        source.observe_gate(input_open(&channel, true, false, false));
        q.lock().unwrap().extend([[0.25; 2]; 2 * N]);
        for _ in 0..4096 / N {
            let packet = source.capture(true).unwrap().unwrap();
            assert_eq!(packet.blocked, N, "{reason}");
        }
        let packet = source.capture(true).unwrap().unwrap();
        assert_eq!(packet.blocked, 4096 % N);
        assert_eq!(packet.raw[packet.blocked], [0.25; 2]);
        assert_eq!(source.capture(true).unwrap().unwrap().blocked, 0);
    }
}

#[test]
fn callback_reserve_and_partial_block_stay_out_of_the_reopened_mix() {
    let mut q = VecDeque::from([[0.25; 2]; N + 17]);
    let mut gate = CaptureGate::default();
    let muted = capture_packet(&mut q, &mut gate, false).unwrap();
    assert_eq!(muted.raw, [[0.25; 2]; N]);
    assert_eq!(muted.blocked, 0);
    q.extend([[0.5; 2]; 23]);
    assert!(capture_packet(&mut q, &mut gate, true).is_none());
    q.extend([[0.75; 2]; 2 * N]);
    let packet = capture_packet(&mut q, &mut gate, true).unwrap();
    assert_eq!(packet.blocked, 40);
    assert_eq!(packet.raw[0], [0.25; 2]);
    assert_eq!(packet.raw[39], [0.5; 2]);
    assert_eq!(packet.raw[40], [0.75; 2]);
    assert_eq!(capture_packet(&mut q, &mut gate, true).unwrap().blocked, 0);
}
pub(super) struct Sink(Port, Instant);
impl Sink {
    pub(super) fn new(d: &Device) -> Result<Self> {
        Ok(Self(Port::start(d, false)?, Instant::now()))
    }
    pub(super) fn wait(&mut self) -> Result<bool> {
        self.0.check()?;
        if self.0.frames.lock().unwrap().len() >= target(self.0.period.load(Ordering::Relaxed))? {
            ensure!(
                self.1.elapsed() < Duration::from_secs(1),
                "Playback stalled"
            );
            thread::sleep(Duration::from_millis(2));
            return Ok(true);
        }
        self.1 = Instant::now();
        Ok(false)
    }
    pub(super) fn period(&self) -> usize {
        self.0.period.load(Ordering::Relaxed)
    }
    pub(super) fn write(&mut self, block: &Block, master_period: usize) -> Result<()> {
        self.0.check()?;
        let mut q = self.0.frames.lock().unwrap();
        if q.len() + N > queue_limit(self.period(), master_period)? {
            ensure!(
                self.1.elapsed() < Duration::from_secs(1),
                "Playback stalled"
            );
            q.drain(..N);
        } else {
            self.1 = Instant::now();
        }
        q.extend(block);
        Ok(())
    }
}
