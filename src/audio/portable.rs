//! Core Audio and ALSA devices share the same 48 kHz processing graph as WASAPI.
use super::*;
use cpal::{
    Device as Endpoint, FromSample, Sample, SampleFormat, SizedSample, Stream,
    SupportedStreamConfig, SupportedStreamConfigRange,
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
    let cfg = if input {
        select_config(ep.supported_input_configs()?)
    } else {
        select_config(ep.supported_output_configs()?)
    }
    .context("Choose a device supporting 48 kHz float or 16-bit audio")?;
    Ok((ep, cfg))
}

fn select_config(
    ranges: impl IntoIterator<Item = SupportedStreamConfigRange>,
) -> Option<SupportedStreamConfig> {
    ranges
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
}

#[cfg(test)]
mod portable_config {
    use super::*;
    use cpal::{
        SampleFormat::{F32, F64, I16, I32, U16},
        SupportedBufferSize,
    };

    fn range(
        channels: u16,
        format: SampleFormat,
        min: u32,
        max: u32,
    ) -> SupportedStreamConfigRange {
        SupportedStreamConfigRange::new(channels, min, max, SupportedBufferSize::Unknown, format)
    }

    #[test]
    fn selects_exactly_48_khz_for_each_supported_format() {
        for format in [F32, I16, U16] {
            for (min, max) in [(48000, 48000), (44100, 96000)] {
                let candidate = range(2, format, min, max);
                let selected = select_config([candidate]).unwrap();
                assert_eq!(selected, candidate.with_sample_rate(48000));
            }
        }
    }

    #[test]
    fn rejects_empty_or_unsupported_ranges() {
        assert!(select_config([]).is_none());
        let valid = range(1, U16, 48000, 48000);
        for invalid in [
            range(0, F32, 48000, 48000),
            range(2, I32, 48000, 48000),
            range(2, F64, 48000, 48000),
            range(2, F32, 44100, 47999),
            range(2, F32, 48001, 96000),
        ] {
            assert!(select_config([invalid]).is_none(), "{invalid:?}");
            let selected = select_config([invalid, valid]).unwrap();
            assert_eq!(selected, valid.with_sample_rate(48000));
        }
    }

    #[test]
    fn prefers_distance_to_stereo_then_float_and_keeps_the_first_tie() {
        let mono = range(1, I16, 48000, 48000);
        let mono_float = range(1, F32, 48000, 48000);
        let signed = range(2, I16, 48000, 48000);
        let unsigned = range(2, U16, 48000, 48000);
        let float = range(2, F32, 48000, 48000);
        let three = range(3, F32, 48000, 48000);
        let surround = range(6, F32, 48000, 48000);
        for (first, second, expected) in [
            (three, unsigned, unsigned),
            (surround, mono, mono),
            (mono, three, three),
            (signed, float, float),
            (three, mono_float, three),
            (mono_float, three, mono_float),
            (unsigned, signed, unsigned),
            (signed, unsigned, signed),
        ] {
            let selected = select_config([first, second]).unwrap();
            assert_eq!(selected, expected.with_sample_rate(48000));
        }
    }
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

fn frame_queue() -> Queue {
    Arc::new(Mutex::new(VecDeque::with_capacity(LIMIT)))
}

fn push_input<T: Sample>(buf: &mut VecDeque<Frame>, channels: usize, data: &[T])
where
    f32: FromSample<T>,
{
    for frame in data.chunks_exact(channels) {
        let left = f32::from_sample(frame[0]);
        let right = frame.get(1).copied().map(f32::from_sample).unwrap_or(left);
        if buf.len() == LIMIT {
            buf.pop_front();
        }
        buf.push_back([left, right]);
    }
}

fn pop_output<T: Sample + FromSample<f32>>(
    buf: &mut VecDeque<Frame>,
    channels: usize,
    data: &mut [T],
) {
    for frame in data.chunks_exact_mut(channels) {
        let Some([l, r]) = buf.pop_front() else { break };
        if channels == 1 {
            frame[0] = T::from_sample((l + r) * 0.5);
        } else {
            frame[0] = T::from_sample(l);
            frame[1] = T::from_sample(r);
        }
    }
}

fn input_callback<T: Sample>(q: &Queue, channels: usize, data: &[T])
where
    f32: FromSample<T>,
{
    let Ok(mut buf) = q.try_lock() else { return };
    push_input(&mut buf, channels, data);
}

fn output_callback<T: Sample + FromSample<f32>>(
    q: &Queue,
    observed: &AtomicUsize,
    channels: usize,
    data: &mut [T],
) {
    observed.fetch_max(data.len() / channels, Ordering::Relaxed);
    // Silence extra channels, partial frames and underruns even if the queue is busy.
    data.fill(T::EQUILIBRIUM);
    let Ok(mut buf) = q.try_lock() else { return };
    pop_output(&mut buf, channels, data);
}

#[cfg(test)]
mod portable_samples {
    use super::*;

    fn check_input<T: Sample>(left: T, right: T)
    where
        f32: FromSample<T>,
    {
        let q = frame_queue();
        input_callback(&q, 1, &[left, right]);
        assert_eq!(*q.lock().unwrap(), [[-0.5; 2], [0.25; 2]]);

        q.lock().unwrap().clear();
        input_callback(&q, 2, &[left, right, right, left, right]);
        assert_eq!(*q.lock().unwrap(), [[-0.5, 0.25], [0.25, -0.5]]);

        q.lock().unwrap().clear();
        let pad = T::EQUILIBRIUM;
        let surround = [left, right, pad, pad, right, left, pad, pad, left, right];
        input_callback(&q, 4, &surround);
        assert_eq!(*q.lock().unwrap(), [[-0.5, 0.25], [0.25, -0.5]]);
    }

    #[test]
    fn input_duplicates_mono_and_takes_the_first_two_channels_of_complete_frames() {
        check_input(-0.5_f32, 0.25);
        check_input(-16384_i16, 8192);
        check_input(16384_u16, 40960);
    }

    #[test]
    fn input_evicts_only_the_oldest_frame_at_the_limit_without_growing() {
        let q = frame_queue();
        let mut buf = q.lock().unwrap();
        let capacity = buf.capacity();
        buf.extend([[0.25; 2], [0.5; 2]]);
        buf.resize(LIMIT - 1, [0.0; 2]);
        push_input(&mut buf, 1, &[-0.5_f32, -0.25]);
        assert_eq!(buf.capacity(), capacity);
        assert_eq!(buf.len(), LIMIT);
        assert_eq!(buf[0], [0.5; 2]);
        assert_eq!(buf[LIMIT - 2], [-0.5; 2]);
        assert_eq!(buf[LIMIT - 1], [-0.25; 2]);
    }

    fn check_output<T: Sample + FromSample<f32> + std::fmt::Debug>(
        left: T,
        right: T,
        average: T,
        silence: T,
    ) {
        let q = frame_queue();
        let observed = AtomicUsize::new(0);
        let frame = [-0.5, 0.25];
        let reversed = [0.25, -0.5];
        q.lock().unwrap().push_back(frame);
        let mut mono = [left; 2];
        output_callback(&q, &observed, 1, &mut mono);
        assert_eq!(mono, [average, silence]);

        q.lock().unwrap().extend([frame, reversed, frame, reversed]);
        let mut stereo = [average; 5];
        output_callback(&q, &observed, 2, &mut stereo);
        assert_eq!(stereo, [left, right, right, left, silence]);
        assert_eq!(*q.lock().unwrap(), [frame, reversed]);

        let mut surround = [average; 12];
        output_callback(&q, &observed, 4, &mut surround);
        assert_eq!(&surround[..4], &[left, right, silence, silence]);
        assert_eq!(&surround[4..8], &[right, left, silence, silence]);
        assert_eq!(&surround[8..], &[silence; 4]);
        assert_eq!(observed.load(Ordering::Relaxed), 3);
        assert!(q.lock().unwrap().is_empty());
    }

    #[test]
    fn output_averages_mono_and_silences_extra_channels_partial_frames_and_underruns() {
        check_output(-0.5_f32, 0.25, -0.125, 0.0);
        check_output(-16384_i16, 8192, -4096, 0);
        check_output(16384_u16, 40960, 28672, 32768);
    }

    #[test]
    fn contention_preserves_the_queue_and_observes_the_period_while_silent() {
        let q = frame_queue();
        let observed = AtomicUsize::new(0);
        let mut held = q.lock().unwrap();
        held.push_back([-0.5, 0.25]);
        input_callback(&q, 1, &[0.75_f32]);
        let mut data = [0_u16; 7];
        output_callback(&q, &observed, 2, &mut data);
        assert_eq!(data, [32768; 7]);
        assert_eq!(*held, [[-0.5, 0.25]]);
        assert_eq!(observed.load(Ordering::Relaxed), 3);
        drop(held);

        output_callback(&q, &observed, 2, &mut data[..2]);
        assert_eq!(&data[..2], &[16384, 40960]);
        assert_eq!(observed.load(Ordering::Relaxed), 3);
    }
}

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
        let frames = frame_queue();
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
                move |data: &[T], _| input_callback(&q, channels, data),
                err,
                None,
            )?
        } else {
            ep.build_output_stream(
                &cfg.config(),
                move |data: &mut [T], _| output_callback(&q, &observed, channels, data),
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
fn buffered_port(period: usize) -> (Port, Queue) {
    let q = frame_queue();
    let port = Port {
        _stream: None,
        frames: q.clone(),
        period: Arc::new(AtomicUsize::new(period)),
        errors: mpsc::channel().1,
    };
    (port, q)
}

#[cfg(test)]
fn buffered_source() -> (Source, Queue) {
    let (port, q) = buffered_port(4096);
    (Source(port, CaptureGate::default()), q)
}

#[test]
fn first_call_idle_playback_queue_eviction_revokes_queued_speech() -> Result<()> {
    let mut session = Session::default();
    for id in ["main", "monitor"] {
        session.add_bus(Device {
            id: id.into(),
            name: id.into(),
        });
    }
    let mut mic = Channel::new(Device::default(), 2);
    mic.sends.fill(true);
    session.inputs.push(mic);
    let (port, queue) = buffered_port(N);
    let period = port.period.clone();
    let mut monitor = Destination::Playback(Sink(port, Instant::now()));
    let (tx, rx) = mpsc::sync_channel(1);
    let mut window = test_output_worker(session, tx, |block| monitor.write(block, N));

    window([0.4, 0., 0., 0.], false);
    assert_eq!(queue.lock().unwrap().front(), Some(&[0.4; 2]));
    // Leave both the playback queue and the one-report channel undrained.
    window([0.; 4], false);
    let queued = rx.try_recv()??;
    assert_eq!(queued.frames, 4 * N as u64);
    assert_eq!(queued.inputs[0].window.raw, 0.4);
    let frames = queue.lock().unwrap();
    assert_eq!(frames.len(), 6 * N);
    assert!(frames.iter().all(|frame| *frame == [0.; 2]));
    assert!(queued.window_delivered(0));
    assert!(
        !queued.window_delivered(1),
        "evicted speech still counts for the idle output"
    );
    drop(frames);
    for _ in 0..6 {
        let mut output = [1_f32; 2 * N];
        output_callback(&queue, &period, 2, &mut output);
        assert_eq!(output, [0.; 2 * N]);
    }
    assert!(queue.lock().unwrap().is_empty());
    window([0.; 4], false);
    let clean = rx.try_recv()??;
    assert!(clean.window_delivered(1));
    assert!(clean.output_error(1).is_none());
    Ok(())
}

#[test]
fn playback_queue_eviction_keeps_the_stall_deadline() -> Result<()> {
    let (port, queue) = buffered_port(N);
    let mut sink = Sink(port, Instant::now());
    for _ in 0..6 {
        assert_eq!(sink.write(&SILENCE, N)?, WriteStatus::Continuous);
    }
    let last_progress = sink.1;
    assert_eq!(sink.write(&[[0.3; 2]; N], N)?, WriteStatus::EvictedOldest);
    assert_eq!(sink.1, last_progress);
    sink.1 = Instant::now() - Duration::from_secs(2);
    assert_eq!(
        sink.write(&SILENCE, N).unwrap_err().to_string(),
        "Playback stalled"
    );
    let frames = queue.lock().unwrap();
    assert_eq!(frames.len(), 6 * N);
    assert_eq!(frames.back(), Some(&[0.3; 2]));
    Ok(())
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
    pub(super) fn write(&mut self, block: &Block, master_period: usize) -> Result<WriteStatus> {
        self.0.check()?;
        let mut q = self.0.frames.lock().unwrap();
        let status = if q.len() + N > queue_limit(self.period(), master_period)? {
            ensure!(
                self.1.elapsed() < Duration::from_secs(1),
                "Playback stalled"
            );
            q.drain(..N);
            WriteStatus::EvictedOldest
        } else {
            self.1 = Instant::now();
            WriteStatus::Continuous
        };
        q.extend(block);
        Ok(status)
    }
}
