//! In-memory comparison from a live input or a dedicated standby stream.

use super::backend::{self, Sink, Source};
use crate::{
    dsp::{Block, Chain, Frame, N, SILENCE},
    model::{Channel, Device, Fx},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU32, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const RATE: usize = 48_000;
const MAX_SECONDS: usize = 10;
const MAX_FRAMES: usize = MAX_SECONDS * RATE;
const RECORD_LIMIT: Duration = Duration::from_secs(MAX_SECONDS as u64);
const IO_GRACE: Duration = Duration::from_secs(3);
const MAX_PEAKS: usize = 160;
const PLAYBACK_PEAK: f32 = 0.25;
const TIMEOUT: &str = "Voice comparison timed out";

type Take = Arc<[Frame]>;

/// Poll from the UI to collect results and observe when a cancelled stream closes.
#[derive(Default)]
pub struct Lab {
    take: Option<Take>,
    rendered: Option<Comparison>,
    job: Option<Job>,
    #[cfg(test)]
    synthetic_endpoint: bool,
}

struct Comparison {
    before: Take,
    after: Take,
    peaks: Vec<[f32; 2]>,
    playback_gain: f32,
}

#[derive(Clone, Copy)]
enum Operation {
    Record,
    Render,
    Play(bool),
}

enum Completed {
    Recorded(Option<Take>),
    Rendered(Comparison),
    Played,
}

struct Control {
    deadline: Instant,
    stopped: AtomicBool,
    progress_frames: AtomicUsize,
    capture_peaks: [AtomicU32; MAX_PEAKS],
}

impl Control {
    fn new(timeout: Duration) -> Self {
        Self {
            deadline: Instant::now() + timeout,
            stopped: AtomicBool::new(false),
            progress_frames: AtomicUsize::new(0),
            capture_peaks: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    fn running(&self) -> Result<bool> {
        if self.stopped.load(Relaxed) {
            return Ok(false);
        }
        ensure!(Instant::now() < self.deadline, "{TIMEOUT}");
        Ok(true)
    }
}

struct Job {
    operation: Operation,
    control: Arc<Control>,
    result: Option<Receiver<Result<Completed>>>,
    worker: JoinHandle<()>,
}

impl Job {
    fn discard(&mut self) {
        self.control.stopped.store(true, Relaxed);
        self.result = None;
    }
}

// Only the comparison worker waits for samples. A stalled reader or lost
// primary mic ends the take instead of blocking audio or capturing a fallback.
pub(super) struct LiveTap {
    pub(super) id: String,
    blocks: mpsc::SyncSender<Block>,
    started: bool,
}

impl LiveTap {
    pub(super) fn offer(
        slot: &mut Option<Self>,
        id: &str,
        path: super::Path,
        packet: Option<&Block>,
    ) {
        let Some(tap) = slot.as_mut().filter(|t| t.id == id) else {
            return;
        };
        if path != super::Path::Primary {
            *slot = None;
            return;
        }
        // Keep gaps on the timeline only after the first real packet.
        tap.started |= packet.is_some();
        if tap.started
            && tap
                .blocks
                .try_send(packet.copied().unwrap_or(SILENCE))
                .is_err()
        {
            *slot = None;
        }
    }
}

fn collect_live(
    control: &Control,
    id: String,
    requests: mpsc::Sender<LiveTap>,
) -> Result<Option<Take>> {
    if !control.running()? {
        return Ok(None);
    }
    let (blocks, audio) = mpsc::sync_channel(32);
    requests
        .send(LiveTap {
            id,
            blocks,
            started: false,
        })
        .map_err(|_| anyhow::anyhow!("The live mix stopped. Record again in standby."))?;
    collect_take(control, || match audio.try_recv() {
        Ok(block) => Ok(Some(block)),
        Err(TryRecvError::Empty) => Ok(None),
        Err(TryRecvError::Disconnected) => {
            bail!("Live capture interrupted. Check the original microphone and record again.")
        }
    })
}

impl Lab {
    pub fn record(&mut self, mic: &Device, engine: Option<&super::Engine>) -> Result<()> {
        self.require_idle()?;
        check_selection(mic)?;
        let mic = mic.clone();
        let live = engine.map(|engine| engine.taps.clone());
        #[cfg(test)]
        let validate = !self.synthetic_endpoint;
        #[cfg(not(test))]
        let validate = true;
        self.start(Operation::Record, RECORD_LIMIT + IO_GRACE, move |control| {
            let take = if let Some(requests) = live {
                if validate {
                    let _audio = AudioThread::init()?;
                    check_endpoint(&mic, true).context("Check live comparison microphone")?;
                }
                collect_live(control, mic.id, requests)?
            } else {
                record_take(&mic, control)?
            };
            Ok(Completed::Recorded(take))
        })?;
        self.take = None;
        self.rendered = None;
        Ok(())
    }

    pub fn render(&mut self, channel: &Channel, stage: Option<Fx>) -> Result<()> {
        self.require_idle()?;
        let raw = self.take.clone().context("Record a mic take first")?;
        let (before, after) = render_channels(channel, stage)?;
        self.start(Operation::Render, RECORD_LIMIT, move |control| {
            render_take(raw, before.as_ref(), &after, control).map(Completed::Rendered)
        })?;
        self.rendered = None;
        Ok(())
    }

    pub fn play(&mut self, output: &Device, after: bool) -> Result<()> {
        self.require_idle()?;
        check_selection(output)?;
        let comparison = self
            .rendered
            .as_ref()
            .context("Render a comparison first")?;
        let take = if after {
            &comparison.after
        } else {
            &comparison.before
        }
        .clone();
        let gain = comparison.playback_gain;
        let output = output.clone();
        let timeout = Duration::from_secs_f32(seconds(take.len())) + IO_GRACE;
        self.start(Operation::Play(after), timeout, move |control| {
            play_take(&output, &take, gain, control)?;
            Ok(Completed::Played)
        })
    }

    fn require_idle(&mut self) -> Result<()> {
        self.poll()?;
        ensure!(!self.busy(), "Voice comparison is busy");
        Ok(())
    }

    fn start(
        &mut self,
        operation: Operation,
        timeout: Duration,
        run: impl FnOnce(&Control) -> Result<Completed> + Send + 'static,
    ) -> Result<()> {
        let control = Arc::new(Control::new(timeout));
        let worker_control = control.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("Faderbird voice comparison".into())
            .spawn(move || {
                let _ = tx.send(run(&worker_control));
            })?;
        self.job = Some(Job {
            operation,
            control,
            result: Some(rx),
            worker,
        });
        Ok(())
    }

    /// Stop capture or playback. Poll to receive the captured take.
    pub fn stop(&mut self) {
        if let Some(job) = &self.job
            && matches!(job.operation, Operation::Record | Operation::Play(_))
        {
            job.control.stopped.store(true, Relaxed);
        }
    }

    /// Discard the take and rendered audio, including any pending worker result.
    pub fn clear(&mut self) {
        if let Some(job) = &mut self.job {
            job.discard();
        }
        self.take = None;
        self.rendered = None;
    }

    pub fn poll(&mut self) -> Result<()> {
        let Some(job) = &mut self.job else {
            return Ok(());
        };
        let Some(result) = &job.result else {
            // A timed-out or cancelled OS call may still be tearing down its stream.
            if job.worker.is_finished() {
                self.job = None;
            }
            return Ok(());
        };
        let completed = match result.try_recv() {
            Ok(completed) => completed,
            Err(TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("Voice comparison worker exited"))
            }
            Err(TryRecvError::Empty) => {
                if Instant::now() >= job.control.deadline {
                    job.discard();
                    bail!("{TIMEOUT}");
                }
                return Ok(());
            }
        };
        self.job = None;
        match completed? {
            Completed::Recorded(take) => self.take = take,
            Completed::Rendered(rendered) => self.rendered = Some(rendered),
            Completed::Played => (),
        }
        Ok(())
    }

    /// Remains busy until polling observes stream teardown, even after clear.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn recording(&self) -> bool {
        self.active_job()
            .is_some_and(|job| matches!(job.operation, Operation::Record))
    }

    pub fn playing(&self) -> Option<bool> {
        match self.active_job().map(|job| job.operation) {
            Some(Operation::Play(after)) => Some(after),
            _ => None,
        }
    }

    fn active_job(&self) -> Option<&Job> {
        self.job.as_ref().filter(|job| job.result.is_some())
    }

    pub fn duration(&self) -> f32 {
        if let Some(job) = self.active_job()
            && matches!(job.operation, Operation::Record)
        {
            return seconds(job.control.progress_frames.load(Acquire));
        }
        if let Some(pair) = &self.rendered {
            return seconds(pair.after.len());
        }
        self.take.as_ref().map_or(0., |take| seconds(take.len()))
    }

    /// Seconds submitted to the endpoint, with the endpoint's buffer latency.
    pub fn position(&self) -> f32 {
        if let Some(job) = self.active_job()
            && matches!(job.operation, Operation::Play(_))
        {
            return seconds(job.control.progress_frames.load(Relaxed));
        }
        0.
    }

    pub fn recording_peaks(&self) -> Option<impl ExactSizeIterator<Item = f32> + '_> {
        let job = self.active_job()?;
        matches!(job.operation, Operation::Record).then(|| {
            // Publish only bins already reached, including genuine silence.
            let frames = job.control.progress_frames.load(Acquire);
            let count = (frames * MAX_PEAKS).div_ceil(MAX_FRAMES);
            job.control.capture_peaks[..count]
                .iter()
                .map(|p| f32::from_bits(p.load(Relaxed)))
        })
    }

    pub fn ready(&self) -> bool {
        self.rendered.is_some()
    }

    /// Each pair gives the before and after peaks over the same time interval.
    pub fn peaks(&self) -> &[[f32; 2]] {
        self.rendered
            .as_ref()
            .map_or(&[], |rendered| rendered.peaks.as_slice())
    }

    #[cfg(test)]
    pub fn simulate_live_input(&mut self, engine: &mut super::Engine) {
        let (tx, rx) = mpsc::channel::<LiveTap>();
        engine.taps = tx;
        self.synthetic_endpoint = true;
        engine.worker = thread::spawn(move || {
            // Test setup can spend longer than IO_GRACE rendering the first
            // frame. Wait for Record or for the test engine to drop its sender.
            if let Ok(tap) = rx.recv() {
                let id = tap.id.clone();
                let mut active = Some(tap);
                while active.is_some() {
                    LiveTap::offer(
                        &mut active,
                        &id,
                        super::Path::Primary,
                        Some(&[[0.1, -0.1]; N]),
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });
    }

    #[cfg(test)]
    pub fn test_take(&mut self) {
        self.clear();
        self.take = Some(
            (0..RATE)
                .map(|i| {
                    let amplitude = if i < RATE / 2 { 0.001 } else { 0.15 };
                    let phase = std::f32::consts::TAU * 220. * seconds(i);
                    [phase.sin() * amplitude; 2]
                })
                .collect(),
        );
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.clear();
    }
}

fn seconds(frames: usize) -> f32 {
    frames as f32 / RATE as f32
}

pub(crate) fn check_selection(device: &Device) -> Result<()> {
    let id = device.id.to_ascii_lowercase();
    ensure!(
        !id.trim().is_empty()
            && !id.starts_with("pid:")
            && !id.starts_with("loopback:")
            && !device.is_mixer()
            && id != "blood:mic",
        "Choose a local microphone or playback endpoint"
    );
    check_endpoint_name(&device.name)
}

fn check_endpoint_name(name: &str) -> Result<()> {
    let name = name.to_ascii_lowercase();
    ensure!(
        ![
            "faderbird mic",
            "voxarc mic",
            "bloodmixer",
            "cable",
            "loopback",
            "monitor",
            "stereo mix"
        ]
        .iter()
        .any(|excluded| name.contains(excluded)),
        "Voice comparison requires a local endpoint without virtual microphone, cable or loopback routing"
    );
    Ok(())
}

#[cfg(all(windows, not(feature = "portable")))]
fn check_endpoint(device: &Device, input: bool) -> Result<()> {
    use wasapi::{DeviceEnumerator, Direction};
    let endpoint = DeviceEnumerator::new()?.get_device(&device.id)?;
    let direction = if input {
        Direction::Capture
    } else {
        Direction::Render
    };
    ensure!(
        endpoint.get_direction() == direction,
        "Choose an endpoint for the requested audio direction"
    );
    ensure!(
        input || backend::headphones(&device.id)?,
        "Reconnect headphones and refresh devices"
    );
    check_endpoint_name(&endpoint.get_friendlyname()?)
}

#[cfg(any(not(windows), feature = "portable"))]
fn check_endpoint(device: &Device, input: bool) -> Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let endpoint = cpal::default_host()
        .device_by_id(&device.id.parse()?)
        .context("Device disconnected")?;
    // Source and Sink open only their respective stream direction on this backend.
    let desc = endpoint.description()?;
    ensure!(
        input || backend::headphones(&desc),
        "Reconnect headphones and refresh devices"
    );
    check_endpoint_name(desc.name())
}

struct AudioThread;

impl AudioThread {
    fn init() -> Result<Self> {
        backend::init()?;
        Ok(Self)
    }
}

#[cfg(all(windows, not(feature = "portable")))]
impl Drop for AudioThread {
    fn drop(&mut self) {
        // SAFETY: The worker initialized COM and dropped its audio stream first.
        unsafe { wasapi::deinitialize() };
    }
}

fn record_take(device: &Device, control: &Control) -> Result<Option<Take>> {
    if !control.running()? {
        return Ok(None);
    }
    let _audio = AudioThread::init()?;
    check_endpoint(device, true).context("Check comparison microphone")?;
    if !control.running()? {
        return Ok(None);
    }
    let mut source = Source::new(device).context("Open comparison microphone")?;
    collect_take(control, || source.packet())
}

fn collect_take(
    control: &Control,
    mut packet: impl FnMut() -> Result<Option<Block>>,
) -> Result<Option<Take>> {
    let opened = Instant::now();
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    while frames.len() < MAX_FRAMES && opened.elapsed() < RECORD_LIMIT && control.running()? {
        if let Some(block) = packet()? {
            // Assign a block to the bin containing its last sample, so the
            // rightmost displayed bin always contains recorded data.
            let bin = (frames.len() + block.len() - 1) * MAX_PEAKS / MAX_FRAMES;
            control.capture_peaks[bin].fetch_max(linear_peak(&block).to_bits(), Relaxed);
            frames.extend_from_slice(&block);
            control.progress_frames.store(frames.len(), Release);
        } else {
            thread::sleep(Duration::from_millis(2));
        }
    }
    ensure!(
        !frames.is_empty() || control.stopped.load(Relaxed),
        "No audio received from the comparison microphone"
    );
    Ok((!frames.is_empty()).then(|| frames.into()))
}

fn render_channels(channel: &Channel, stage: Option<Fx>) -> Result<(Option<Channel>, Channel)> {
    let mut after = channel.clone();
    after
        .stages
        .retain(|s| s.on && !matches!(s.kind, Fx::Echo | Fx::Plugin));
    after.plugin = None;
    let before = if let Some(kind) = stage {
        let index = after
            .stages
            .iter()
            .position(|s| s.kind == kind)
            .with_context(|| format!("Enable a supported effect to compare {}", kind.name()))?;
        // Input gain and mono are upstream. Pan and delay are after the effect chain.
        after.pan = 0.;
        after.delay = 0.;
        after.stages.truncate(index + 1);
        let mut before = after.clone();
        before.stages.pop();
        Some(before)
    } else {
        None
    };
    ensure!(
        after
            .stages
            .iter()
            .all(|s| s.values.len() == s.kind.params().len()),
        "Invalid effect settings"
    );
    Ok((before, after))
}

fn render_take(
    raw: Take,
    before: Option<&Channel>,
    after: &Channel,
    control: &Control,
) -> Result<Comparison> {
    // Flush the channel delay without extending the original take on later renders.
    let delay = crate::dsp::delay_frames(after);
    let raw = if delay == 0 {
        raw
    } else {
        let mut padded = raw.to_vec();
        padded.resize(raw.len() + delay, [0.; 2]);
        padded.into()
    };
    let after = process(&raw, after, control)?;
    let before = match before {
        Some(channel) => process(&raw, channel, control)?,
        None => raw,
    };
    let count = before.len().min(MAX_PEAKS);
    let mut peaks = Vec::with_capacity(count);
    let mut peak = PLAYBACK_PEAK;
    for i in 0..count {
        ensure!(control.running()?, "Voice comparison cancelled");
        let range = i * before.len() / count..(i + 1) * before.len() / count;
        let pair = [
            linear_peak(&before[range.clone()]),
            linear_peak(&after[range]),
        ];
        peak = peak.max(pair[0]).max(pair[1]);
        peaks.push(pair);
    }
    Ok(Comparison {
        before,
        after,
        peaks,
        playback_gain: PLAYBACK_PEAK / peak,
    })
}

fn process(raw: &[Frame], channel: &Channel, control: &Control) -> Result<Take> {
    ensure!(control.running()?, "Voice comparison cancelled");
    let mut chain = Chain::new(channel)?;
    let mut rendered = Vec::with_capacity(raw.len());
    for frames in raw.chunks(N) {
        ensure!(control.running()?, "Voice comparison cancelled");
        let mut block = SILENCE;
        for (dst, src) in block.iter_mut().zip(frames) {
            *dst = src.map(finite);
        }
        chain.run(channel, &mut block, &SILENCE)?;
        rendered.extend_from_slice(&block[..frames.len()]);
    }
    Ok(rendered.into())
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0. }
}

fn linear_peak(frames: &[Frame]) -> f32 {
    frames
        .iter()
        .flatten()
        .fold(0., |peak, &x| peak.max(finite(x).abs()))
}

fn playback_block(frames: &[Frame], gain: f32) -> Block {
    let mut block = SILENCE;
    for (dst, src) in block.iter_mut().zip(frames) {
        *dst = src.map(|x| finite(x) * gain);
    }
    block
}

fn play_take(device: &Device, take: &[Frame], gain: f32, control: &Control) -> Result<()> {
    if !control.running()? {
        return Ok(());
    }
    let _audio = AudioThread::init()?;
    check_endpoint(device, false).context("Check comparison playback endpoint")?;
    if !control.running()? {
        return Ok(());
    }
    // Retain ownership through the final write, drain and Sink destruction.
    let _monitor = super::MonitorLease::playback(&device.id)?;
    let mut sink = Sink::new(device).context("Open comparison playback endpoint")?;
    for frames in take.chunks(N) {
        if !write_when_ready(&mut sink, &playback_block(frames, gain), control)? {
            break;
        }
        control.progress_frames.fetch_add(frames.len(), Relaxed);
    }
    // The sink has no drain API. Refill with silence long enough for both
    // its software queue and the endpoint's buffered audio to run out.
    // Cancellation stops speech writes, but must not cancel the silence drain.
    let drain = Control::new(IO_GRACE);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs_f32(seconds(2 * sink.period().max(N) + 4 * N))
        && write_when_ready(&mut sink, &SILENCE, &drain)?
    {}
    Ok(())
}

fn write_when_ready(sink: &mut Sink, block: &Block, control: &Control) -> Result<bool> {
    loop {
        if !control.running()? {
            return Ok(false);
        }
        if !sink.wait()? {
            break;
        }
    }
    if !control.running()? {
        return Ok(false);
    }
    sink.write(block, sink.period())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finish(lab: &mut Lab) -> Result<()> {
        let clock = Control::new(RECORD_LIMIT);
        while lab.busy() {
            clock.running()?;
            lab.poll()?;
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    #[test]
    fn selected_gate_uses_preceding_gain_and_effects() -> Result<()> {
        use crate::model::Stage;
        let mut lab = Lab::default();
        lab.test_take();
        let raw = lab.take.clone().unwrap();
        let mut channel = Channel::new(Device::default(), 0);
        channel.stages = [Fx::Echo, Fx::Drive, Fx::Gate, Fx::Plugin, Fx::Limit]
            .into_iter()
            .map(|kind| Stage {
                on: true,
                ..Stage::new(kind)
            })
            .collect();
        channel.stages[2].values[0] = -10.;
        channel.stages[4].values[0] = -24.;
        channel.gain = 6.;
        channel.pan = -1.;
        channel.delay = 250.;
        lab.render(&channel, Some(Fx::Gate))?;
        finish(&mut lab)?;
        assert!(lab.ready());
        assert_eq!(lab.duration(), 1.);
        assert_eq!(lab.peaks().len(), MAX_PEAKS);
        assert!(lab.peaks()[0][0] > 0.005);
        assert_eq!(lab.peaks()[0][1], 0.);
        assert!(lab.peaks()[100][1] > 0.5);
        let rendered = lab.rendered.as_ref().unwrap();
        assert_eq!(rendered.before[100][0], rendered.before[100][1]);

        lab.render(&channel, None)?;
        finish(&mut lab)?;
        let rendered = lab.rendered.as_ref().unwrap();
        assert_eq!(lab.duration(), 1.25);
        assert_eq!(&rendered.before[..RATE], &*raw);
        assert!(Arc::ptr_eq(&raw, lab.take.as_ref().unwrap()));
        assert!(lab.peaks()[0][0] > 0.);
        assert_eq!(lab.peaks()[90][1], 0.);
        assert!(lab.peaks()[130][1] > 0.);
        assert!(
            rendered.after[RATE / 2..]
                .iter()
                .all(|frame| frame[1] == 0.)
        );
        assert!(lab.render(&channel, Some(Fx::Plugin)).is_err());
        assert!(lab.render(&channel, Some(Fx::Echo)).is_err());
        assert!(lab.render(&channel, Some(Fx::Eq)).is_err());
        lab.clear();
        assert!(!lab.ready());
        assert_eq!(lab.duration(), 0.);
        assert!(lab.peaks().is_empty());
        Ok(())
    }

    #[test]
    fn live_take_reaches_render_without_opening_another_device() -> Result<()> {
        let mut lab = Lab::default();
        let (tx, rx) = mpsc::channel();
        lab.start(Operation::Record, RECORD_LIMIT, move |ctrl| {
            Ok(Completed::Recorded(collect_live(ctrl, "desk".into(), tx)?))
        })?;
        let mut tap = Some(rx.recv_timeout(Duration::from_secs(2))?);
        let deadline = Instant::now() + Duration::from_secs(3);
        let block = [[0.2, -0.12]; N];
        LiveTap::offer(&mut tap, "desk", super::super::Path::Primary, Some(&block));
        while lab.recording_peaks().unwrap().next() != Some(0.2) {
            ensure!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(lab.recording_peaks().unwrap().len(), 1);
        assert_eq!(lab.duration(), 0.01);
        for _ in 0..6 {
            LiveTap::offer(
                &mut tap,
                "desk",
                super::super::Path::Primary,
                Some(&SILENCE),
            );
        }
        while lab.recording_peaks().unwrap().len() < 2 {
            ensure!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(
            lab.recording_peaks().unwrap().collect::<Vec<_>>(),
            [0.2, 0.]
        );
        lab.stop();
        finish(&mut lab)?;
        assert_eq!(&lab.take.as_ref().unwrap()[..N], &block);
        let channel = Channel::new(
            Device {
                id: "desk".into(),
                name: "Desk".into(),
            },
            0,
        );
        lab.render(&channel, None)?;
        finish(&mut lab)?;
        assert!(lab.ready());
        assert!(lab.peaks().iter().any(|p| p[0] > 0. && p[1] > 0.));
        Ok(())
    }

    #[test]
    fn cancelled_playback_reserves_headphones_until_worker_teardown() -> Result<()> {
        use super::super::MonitorLease;
        let id = "test-reserved-headphones";
        let (ready, opened) = mpsc::channel();
        let (release, drain) = mpsc::channel();
        let mut lab = Lab::default();
        lab.start(Operation::Play(true), RECORD_LIMIT, move |_| {
            let _lease = MonitorLease::playback(id)?;
            ready.send(())?;
            drain.recv_timeout(IO_GRACE)?;
            Ok(Completed::Played)
        })?;
        opened.recv_timeout(IO_GRACE)?;
        lab.clear();
        assert!(MonitorLease::capture(id).is_err());
        let _other = MonitorLease::playback("other-test-output")?;
        release.send(())?;
        finish(&mut lab)?;
        let loopback = MonitorLease::capture(id)?;
        let echo = MonitorLease::capture(id)?;
        assert!(MonitorLease::playback(id).is_err());
        drop(loopback);
        assert!(MonitorLease::playback(id).is_err());
        drop(echo);
        assert!(MonitorLease::playback(id).is_ok());
        Ok(())
    }

    #[test]
    fn live_tap_ignores_padding_until_a_real_even_silent_packet() {
        use super::super::Path;
        let (blocks, audio) = mpsc::sync_channel(2);
        let mut tap = Some(LiveTap {
            id: "mic".into(),
            blocks,
            started: false,
        });
        LiveTap::offer(&mut tap, "mic", Path::Primary, None);
        assert!(audio.try_recv().is_err());
        LiveTap::offer(&mut tap, "mic", Path::Primary, Some(&SILENCE));
        assert_eq!(audio.try_recv().unwrap(), SILENCE);
        LiveTap::offer(&mut tap, "mic", Path::Primary, None);
        assert_eq!(audio.try_recv().unwrap(), SILENCE);
    }

    #[test]
    fn live_tap_selects_raw_primary_and_never_waits_for_the_reader() {
        use super::super::Path;
        let (blocks, audio) = mpsc::sync_channel(1);
        let mut tap = Some(LiveTap {
            id: "mic".into(),
            blocks,
            started: false,
        });
        LiveTap::offer(&mut tap, "other", Path::Primary, Some(&SILENCE));
        assert!(audio.try_recv().is_err());
        let block = [[0.12, -0.25]; N];
        LiveTap::offer(&mut tap, "mic", Path::Primary, Some(&block));
        LiveTap::offer(&mut tap, "mic", Path::Primary, Some(&SILENCE));
        assert!(tap.is_none());
        assert_eq!(audio.try_recv().unwrap(), block);
        for path in [Path::Offline, Path::Backup] {
            let (blocks, audio) = mpsc::sync_channel(1);
            let mut tap = Some(LiveTap {
                id: "mic".into(),
                blocks,
                started: false,
            });
            LiveTap::offer(&mut tap, "mic", path, Some(&block));
            assert!(tap.is_none());
            assert!(audio.try_recv().is_err());
        }
    }

    #[test]
    fn stop_keeps_raw_packets_and_capture_is_bounded() -> Result<()> {
        let mut lab = Lab::default();
        let (first_tx, first_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let block = [[0.125, -0.25]; N];
        lab.start(Operation::Record, RECORD_LIMIT, move |control| {
            let mut first = true;
            collect_take(control, || {
                assert!(std::mem::take(&mut first));
                first_tx.send(())?;
                stop_rx.recv_timeout(Duration::from_secs(2))?;
                Ok(Some(block))
            })
            .map(Completed::Recorded)
        })?;
        first_rx.recv_timeout(Duration::from_secs(2))?;
        assert!(lab.recording());
        lab.stop();
        stop_tx.send(())?;
        finish(&mut lab)?;
        assert!(!lab.recording());
        assert_eq!(lab.duration(), 0.01);
        assert_eq!(lab.take.as_deref(), Some(block.as_slice()));

        let control = Control::new(RECORD_LIMIT);
        let take = collect_take(&control, || Ok(Some(block)))?.unwrap();
        assert_eq!(take.len(), MAX_FRAMES);
        assert_eq!(take.last(), Some(&block[0]));
        Ok(())
    }

    #[test]
    fn clear_and_watchdog_discard_pending_results() -> Result<()> {
        for timeout in [RECORD_LIMIT, Duration::ZERO] {
            let mut lab = Lab::default();
            let (tx, rx) = mpsc::channel();
            lab.start(Operation::Record, timeout, move |control| {
                rx.recv_timeout(Duration::from_secs(2))?;
                assert!(!control.running()?);
                Ok(Completed::Recorded(Some(Arc::from(SILENCE))))
            })?;
            if timeout.is_zero() {
                assert_eq!(lab.poll().unwrap_err().to_string(), TIMEOUT);
            } else {
                lab.clear();
            }
            assert!(lab.busy());
            assert!(!lab.recording());
            assert!(lab.job.as_ref().unwrap().control.stopped.load(Relaxed));
            tx.send(())?;
            finish(&mut lab)?;
            assert_eq!(lab.duration(), 0.);
            assert!(lab.take.is_none());
        }
        Ok(())
    }

    #[test]
    fn dropping_lab_cancels_its_worker() -> Result<()> {
        let mut lab = Lab::default();
        let (tx, rx) = mpsc::channel();
        lab.start(Operation::Play(false), RECORD_LIMIT, move |control| {
            tx.send(control.stopped.load(Relaxed))?;
            while control.running()? {
                thread::sleep(Duration::from_millis(1));
            }
            tx.send(control.stopped.load(Relaxed))?;
            Ok(Completed::Played)
        })?;
        assert!(!rx.recv_timeout(Duration::from_secs(2))?);
        drop(lab);
        assert!(rx.recv_timeout(Duration::from_secs(2))?);
        Ok(())
    }

    #[test]
    fn only_local_endpoint_selections_are_accepted() {
        let mut lab = Lab::default();
        for (id, name) in [
            ("", "Default"),
            ("voxarc:mic", "Renamed"),
            ("local-id", "Microphone (Faderbird Mic)"),
            ("local-id", "Microphone (VoxArc Mic)"),
            ("local-id", "CABLE Input (16ch)"),
            ("pid:stale", "Player"),
            ("loopback:local-id", "Headphones"),
            ("local-id", "Stereo Mix"),
            ("local-id", "Monitor of Built-in Audio"),
        ] {
            let device = Device {
                id: id.into(),
                name: name.into(),
            };
            assert!(lab.play(&device, true).is_err());
            assert!(lab.record(&device, None).is_err());
            assert!(!lab.busy());
        }
        let headphones = Device {
            id: "local-id".into(),
            name: "Headphones".into(),
        };
        assert!(check_selection(&headphones).is_ok());
    }

    #[test]
    fn waveform_and_playback_share_time_and_stereo_gain() -> Result<()> {
        let mut channel = Channel::new(Device::default(), 0);
        channel.stages.clear();
        channel.mono = false;
        channel.gain = 20.;
        let raw = Arc::from([[0.1, -0.025], [0., 0.]]);
        let rendered = render_take(raw, None, &channel, &Control::new(RECORD_LIMIT))?;
        assert_eq!(rendered.peaks, [[0.1, 1.], [0., 0.]]);
        assert_eq!(rendered.playback_gain, 0.25);
        channel.delay = 1000.;
        let delayed = render_take(
            rendered.before.clone(),
            None,
            &channel,
            &Control::new(RECORD_LIMIT),
        )?;
        assert_eq!(delayed.before.len(), RATE + 2);
        assert_eq!(delayed.after.len(), delayed.before.len());
        assert_eq!(&delayed.after[RATE..], &*rendered.after);
        assert_eq!(linear_peak(&delayed.before[2..]), 0.);
        let before = playback_block(&rendered.before, rendered.playback_gain);
        let after = playback_block(&rendered.after, rendered.playback_gain);
        assert_eq!(before[0], [0.025, -0.00625]);
        assert_eq!(after[0], [0.25, -0.0625]);
        assert_eq!(after[1..], SILENCE[1..]);
        assert_eq!(playback_block(&[[f32::NAN, f32::INFINITY]], 1.), SILENCE);

        let mut lab = Lab::default();
        let (tx, rx) = mpsc::channel();
        lab.start(Operation::Play(true), RECORD_LIMIT, move |control| {
            control.progress_frames.store(N, Relaxed);
            tx.send(())?;
            while control.running()? {
                thread::sleep(Duration::from_millis(1));
            }
            Ok(Completed::Played)
        })?;
        rx.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(lab.playing(), Some(true));
        assert_eq!(lab.position(), 0.01);
        lab.stop();
        finish(&mut lab)?;
        assert_eq!(lab.playing(), None);
        assert_eq!(lab.position(), 0.);
        Ok(())
    }
}
