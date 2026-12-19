use crate::{
    dsp::*,
    microphone::Feed,
    model::{Bus, Channel, Device, Fx, OutputMode, Session},
    signal::Analyzer,
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread,
    time::Instant,
};
#[cfg(all(windows, not(feature = "portable")))]
#[path = "audio/windows.rs"]
mod backend;
#[cfg(any(not(windows), feature = "portable"))]
#[path = "audio/portable.rs"]
mod backend;
#[cfg(test)]
mod benchmark;
mod capture;
pub mod compare;
pub mod self_test;
use backend::{Sink, Source};
pub use backend::{scan, set_volume};
use capture::{Capture, Path, Slot};

#[derive(Clone, Copy, serde::Serialize)]
pub struct Volume {
    pub percent: f32,
    pub mute: bool,
}
#[derive(Default)]
pub struct Devices {
    pub inputs: Vec<Device>,
    pub outputs: Vec<Device>,
    pub headphones: std::collections::BTreeSet<String>,
    pub apps: Vec<Device>,
    pub paused_apps: Vec<Device>,
    pub volumes: std::collections::BTreeMap<String, Volume>,
}
#[cfg(test)]
pub(crate) fn test_player_id() -> String {
    let pid = std::process::id();
    #[cfg(all(windows, not(feature = "portable")))]
    return format!("pid:{pid}:{}", backend::app_start(pid).unwrap());
    #[cfg(any(not(windows), feature = "portable"))]
    format!("loopback:test-{pid}")
}
#[cfg(test)]
pub(crate) fn test_engine() -> Engine {
    test_engine_for(&Session::default())
}
#[cfg(test)]
pub(crate) fn test_engine_for(session: &Session) -> Engine {
    Engine {
        submitted: Arc::new(session.clone()),
        capture_generation: Arc::default(),
        edit: 0,
        duck_edits: Vec::new(),
        taps: mpsc::channel().0,
        update: mpsc::channel().0,
        report: mpsc::channel().1,
        worker: thread::spawn(|| {}),
    }
}

// The creation time travels with the ID, so refreshing the device list
// cannot change the meaning of a selection held by another client.
pub(crate) fn check_app(device: &Device) -> Result<()> {
    if let Some(raw) = device.id.strip_prefix("pid:") {
        let selected = raw
            .split_once(':')
            .and_then(|(pid, start)| Some((pid.parse::<u32>().ok()?, start.parse::<u64>().ok()?)));
        ensure!(
            selected.is_some_and(|(pid, start)| backend::app_start(pid) == Some(start)),
            "App closed or restarted. Refresh and re-add it in Mixer."
        );
    }
    Ok(())
}
impl Devices {
    pub fn playback_outputs(&self) -> impl Iterator<Item = &Device> {
        self.outputs.iter().filter(|d| d.playback_output())
    }
    pub fn physical_playback(&self) -> impl Iterator<Item = &Device> {
        self.playback_outputs().filter(|d| !d.cable())
    }
    pub fn new_channel(&self, device: Device, outputs: usize) -> Result<Channel> {
        if device.app().is_some() {
            ensure!(
                self.apps
                    .iter()
                    .chain(&self.paused_apps)
                    .any(|d| d.id == device.id),
                "App selection expired. Refresh and re-add it in Mixer."
            );
        }
        check_app(&device)?;
        let mut ch = Channel::new(device, outputs);
        ch.sends.fill(false);
        Ok(ch)
    }
    pub fn loopbacks(&self) -> Vec<Device> {
        if !cfg!(all(windows, not(feature = "portable"))) {
            return vec![];
        }
        self.physical_playback().map(Device::loopback).collect()
    }
}

// A successful write can still discard older audio. Only the local queue
// is observable here. Playback at the device remains unconfirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteStatus {
    Continuous,
    EvictedOldest,
}

enum Destination {
    Playback(Sink),
    #[cfg(windows)]
    Virtual(crate::microphone::Writer),
}
impl Destination {
    fn new(d: &Device, feed: Option<&Arc<Feed>>) -> Result<Self> {
        if d.is_mixer() {
            #[cfg(not(windows))]
            {
                let _ = feed;
                anyhow::bail!("Use a physical or installed virtual playback destination");
            }
            #[cfg(windows)]
            Ok(Self::Virtual(
                feed.context("Wait for Faderbird Mic or retry in Routing")?
                    .writer(),
            ))
        } else {
            Ok(Self::Playback(Sink::new(d)?))
        }
    }
    fn write(&mut self, block: &Block, master_period: usize) -> Result<WriteStatus> {
        match self {
            Self::Playback(sink) => sink.write(block, master_period),
            #[cfg(windows)]
            Self::Virtual(writer) => {
                writer.write(block);
                Ok(WriteStatus::Continuous)
            }
        }
    }
}

fn write_output<S>(
    sink: &mut Slot<S>,
    device: &Device,
    master: bool,
    now: Instant,
    open: impl FnOnce(&Device) -> Result<S>,
    render: impl FnOnce() -> Block,
    write: impl FnOnce(&mut S, &Block) -> Result<WriteStatus>,
) -> Result<Option<(Block, WriteStatus)>> {
    let write_block = |stream: &mut S| {
        let block = render();
        let status = write(stream, &block)?;
        Ok((block, status))
    };
    if master {
        let stream = sink.stream.as_mut().context("Main output unavailable")?;
        write_block(stream)
            .with_context(|| device.name.clone())
            .map(Some)
    } else {
        Ok(sink.use_stream(now, || open(device), write_block))
    }
}

// The capture queue can hold more than one mixer block. Frames already
// buffered when a gate reopens are still valid for raw meters and Compare.
#[derive(Default)]
struct CaptureGate {
    closed: bool,
    remaining: usize,
}
impl CaptureGate {
    fn begin(&mut self, open: bool, queued: usize) {
        if !open {
            self.remaining = 0;
        } else if self.closed {
            // The callback may have filled the reserve since our last tick.
            self.remaining = queued;
        }
        self.closed = !open;
    }
    fn consume(&mut self, count: usize) -> usize {
        let blocked = count.min(self.remaining);
        self.remaining -= blocked;
        blocked
    }
}
struct CapturePacket {
    raw: Block,
    blocked: usize,
}

impl Source {
    fn packet(&mut self) -> Result<Option<Block>> {
        Ok(self.capture(true)?.map(|packet| packet.raw))
    }
    fn read(&mut self) -> Result<Block> {
        Ok(self.packet()?.unwrap_or(SILENCE))
    }
}
// A mixer loopback and comparison playback must never own the same
// endpoint, even while routing edits or cancellation are in flight.
// Only open/close operations use the registry. No lock crosses device I/O.
static MONITORS: std::sync::Mutex<std::collections::BTreeMap<String, MonitorUse>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

enum MonitorUse {
    Playback,
    Capture(usize),
}

struct MonitorLease(String);

impl MonitorLease {
    fn playback(id: &str) -> Result<Self> {
        let mut active = MONITORS.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            !active.contains_key(id),
            "Headphones in use by speaker capture, Echo or comparison playback. Try again shortly."
        );
        active.insert(id.to_owned(), MonitorUse::Playback);
        Ok(Self(id.to_owned()))
    }

    // Speaker capture and the Echo reference may share the same endpoint.
    fn capture(id: &str) -> Result<Self> {
        let mut active = MONITORS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = active
            .entry(id.to_owned())
            .or_insert(MonitorUse::Capture(0));
        let MonitorUse::Capture(count) = entry else {
            anyhow::bail!("Waiting for comparison playback to finish")
        };
        *count += 1;
        Ok(Self(id.to_owned()))
    }
}

impl Drop for MonitorLease {
    fn drop(&mut self) {
        let mut active = MONITORS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(MonitorUse::Capture(count)) = active.get_mut(&self.0)
            && *count > 1
        {
            *count -= 1;
        } else {
            active.remove(&self.0);
        }
    }
}

struct InputStream {
    // Fields drop in declaration order. Close capture before releasing the ID.
    source: Source,
    _monitor: Option<MonitorLease>,
}

impl InputStream {
    fn open(device: &Device) -> Result<Self> {
        Self::open_with_monitor(device, device.playback_id())
    }

    fn open_with_monitor(device: &Device, endpoint: Option<&str>) -> Result<Self> {
        let monitor = endpoint.map(MonitorLease::capture).transpose()?;
        Ok(Self {
            source: Source::new(device)?,
            _monitor: monitor,
        })
    }
}

struct Input {
    capture: Capture<InputStream>,
    fx: Chain,
    block: Block,
    raw: f32,
    processed: BlockPeaks,
}
impl Input {
    fn new(c: &Channel) -> Result<Self> {
        Ok(Self {
            capture: Capture::new(c, Instant::now(), InputStream::open),
            fx: Chain::new(c)?,
            block: SILENCE,
            raw: 0.,
            processed: BlockPeaks::default(),
        })
    }
    fn tick(
        &mut self,
        c: &Channel,
        solo: bool,
        reference: Option<&Block>,
        tap: &mut Option<compare::LiveTap>,
        meter: &mut InputMeter,
        capture_revision: &AtomicU64,
    ) -> Result<bool> {
        let before = self.capture.path;
        let pressed = backend::pressed(c.key);
        let open = input_open(c, reference.is_some(), solo, pressed);
        let mut received = false;
        let mut blocked = 0;
        self.block = self
            .capture
            .read(c, Instant::now(), InputStream::open, |stream| {
                let packet = stream.source.capture(open)?;
                received = packet.is_some();
                Ok(packet.map(|p| {
                    blocked = p.blocked;
                    p.raw
                }))
            });
        meter.set_path(self.capture.path, capture_revision);
        // Do not mistake the mixer's clock padding for a microphone packet.
        compare::LiveTap::offer(
            tap,
            &c.source.id,
            self.capture.path,
            received.then_some(&self.block),
        );
        if self.capture.path == Path::Offline {
            return Ok(false);
        }
        if self.capture.path != before {
            self.fx.reset_capture(c);
        }
        self.raw = capture_peak(&self.block);
        self.block[..blocked].fill([0.; 2]);
        let (processed, audible) =
            process_input(&mut self.fx, c, &mut self.block, reference, solo, pressed)?;
        self.processed = processed;
        Ok(audible)
    }
}

fn capture_peak(block: &Block) -> f32 {
    let value = peak(block);
    if value.is_finite() {
        return value;
    }
    // An infinite peak would never decay. Keep valid samples from either channel.
    block
        .iter()
        .flatten()
        .filter(|sample| sample.is_finite())
        .fold(0f32, |peak, sample| peak.max(sample.abs()))
}

fn observe_capture_gates(inputs: &mut [Input], session: &Session, reference_ready: bool) {
    let solo = session.inputs.iter().any(|ch| ch.solo);
    for (input, ch) in inputs.iter_mut().zip(&session.inputs) {
        let open = input_open(ch, reference_ready, solo, backend::pressed(ch.key));
        for stream in input.capture.streams_mut() {
            stream.source.observe_gate(open);
        }
    }
}

// The detector sees the same post-DSP, post-mute blocks as the mix. Test each
// mic send independently so two quiet mics cannot add up to a false trigger.
#[derive(Default)]
struct Ducking {
    attenuation: f32, // fraction of media amplitude removed
    hold_frames: usize,
}

impl Ducking {
    fn mix<'a>(
        &mut self,
        bus: &Bus,
        sources: impl Iterator<Item = (&'a Block, f32, bool)>,
        gains: &mut [f32; N],
    ) -> Block {
        let mut out = SILENCE;
        let mut media = SILENCE;
        let mut has_media = false;
        let mut triggers = [false; N];
        let threshold = amp(-36.);
        for (block, send_db, is_media) in sources {
            let scale = amp(send_db);
            if is_media {
                has_media = true;
                add_send(&mut media, block, scale);
            } else {
                for ((y, x), trigger) in out.iter_mut().zip(block).zip(&mut triggers) {
                    let [l, r] = x.map(|s| s * scale);
                    // A mic can disappear when a mono bus sums opposite phases.
                    let level = match bus.mode {
                        OutputMode::Mono => mono([l, r]).abs(),
                        OutputMode::Stereo | OutputMode::Swap => l.abs().max(r.abs()),
                    };
                    *trigger |= level > threshold;
                    y[0] += l;
                    y[1] += r;
                }
            }
        }
        if !has_media {
            *self = Self::default();
            return out;
        }
        // One-pole attack (8 ms) and release (120 ms), holding across short
        // speech gaps. Advance once per stereo frame, never once per source.
        let target = 1. - amp(-bus.duck_db);
        let attack = 1. - (-1f32 / (48. * 8.)).exp();
        let release = (-1f32 / (48. * 120.)).exp();
        for (((y, music), trigger), applied) in out.iter_mut().zip(media).zip(triggers).zip(gains) {
            if trigger {
                self.hold_frames = 48 * 180;
            }
            if self.hold_frames > 0 {
                self.hold_frames -= 1;
                self.attenuation += attack * (target - self.attenuation);
            } else {
                self.attenuation *= release;
                if self.attenuation < 1e-6 {
                    self.attenuation = 0.;
                }
            }
            let gain = 1. - self.attenuation;
            *applied = gain;
            y[0] += music[0] * gain;
            y[1] += music[1] * gain;
        }
        out
    }

    fn reduction_db(&self) -> f32 {
        if self.attenuation == 0. {
            0.
        } else {
            -db(1. - self.attenuation)
        }
    }
}

fn input_open(c: &Channel, reference_ready: bool, solo: bool, pressed: bool) -> bool {
    (reference_ready || !c.active(Fx::Echo)) && c.audible(solo, pressed)
}

fn process_input(
    chain: &mut Chain,
    c: &Channel,
    block: &mut Block,
    reference: Option<&Block>,
    solo: bool,
    pressed: bool,
) -> Result<(BlockPeaks, bool)> {
    let blocked = reference.is_none() && c.active(Fx::Echo);
    if blocked {
        // Never process mic samples recorded without an echo reference.
        *block = SILENCE;
    }
    let audible = input_open(c, reference.is_some(), solo, pressed);
    chain.run_for_mix(c, block, reference.unwrap_or(&SILENCE), audible)?;
    let processed = BlockPeaks::measure(block);
    if !audible {
        *block = SILENCE;
    }
    Ok((processed, audible))
}

fn mono([left, right]: Frame) -> f32 {
    // Sum first to retain the original rounding, including subnormal samples.
    let sum = left + right;
    if sum.is_finite() {
        return sum * 0.5;
    }
    // A damaged lane counts as silence. Two finite lanes can also overflow
    // their sum even though the midpoint itself is representable.
    let [left, right] = [left, right].map(|x| if x.is_finite() { x } else { 0. });
    left.midpoint(right)
}

fn add_send(out: &mut Block, block: &Block, scale: f32) {
    // Contiguous slices let the compiler vectorize across stereo frames.
    for (y, x) in out.as_flattened_mut().iter_mut().zip(block.as_flattened()) {
        *y += x * scale
    }
}

// One stereo-linked limiter and media envelope per output.
struct Ceiling {
    gain: f32,
    ducking: Ducking,
}
impl Default for Ceiling {
    fn default() -> Self {
        Self {
            gain: 1.,
            ducking: Ducking::default(),
        }
    }
}
impl Ceiling {
    fn mix_routed<'a>(
        &mut self,
        session: &Session,
        bus: usize,
        blocks: impl Iterator<Item = (&'a Block, Path)> + Clone,
        meters: Option<&mut Meters>,
    ) -> Block {
        let output = &session.outputs[bus];
        let sources = blocks
            .clone()
            .zip(&session.inputs)
            .filter(|(_, ch)| ch.sends[bus]);
        if !output.mute && output.duck_db > 0. {
            // A fallback is a microphone even on an app or playback channel.
            let sends = sources.filter(|((_, path), _)| *path != Path::Offline).map(
                |((block, path), ch)| {
                    let media = path == Path::Primary && ch.source.media();
                    (block, ch.send_gain[bus], media)
                },
            );
            let mut gains = [1.; N];
            let out = self.ducking.mix(output, sends, &mut gains);
            if let Some(meters) = meters {
                meters.measure_media(session, bus, blocks, &gains);
            }
            self.limit(output, out)
        } else {
            // Preserve the original addition order and rounding when disabled.
            self.mix(
                output,
                sources.map(|((block, _), ch)| (block, ch.send_gain[bus])),
            )
        }
    }
    fn mix<'a>(&mut self, bus: &Bus, sources: impl Iterator<Item = (&'a Block, f32)>) -> Block {
        self.ducking = Ducking::default();
        let mut out = SILENCE;
        if bus.mute {
            self.gain = 1.;
            return out;
        }
        for (block, db) in sources {
            add_send(&mut out, block, amp(db));
        }
        self.limit(bus, out)
    }
    fn limit(&mut self, bus: &Bus, mut out: Block) -> Block {
        const LIMIT: f32 = 0.988;
        let gain = amp(bus.gain);
        // The linked limiter must see the final channel layout.
        match bus.mode {
            OutputMode::Stereo => {}
            OutputMode::Mono => {
                for frame in &mut out {
                    *frame = [mono(*frame); 2];
                }
            }
            OutputMode::Swap => {
                for frame in &mut out {
                    frame.swap(0, 1);
                }
            }
        }
        // Sends, sums and mono conversion can overflow. Clear only the bad
        // samples in one vectorizable pass before they affect linked gain.
        for sample in out.as_flattened_mut() {
            *sample = if sample.is_finite() { *sample } else { 0. };
        }
        // At exact unity there is no recovery to advance. If the loudest
        // sample fits, every frame needs only the bus gain.
        if self.gain == 1. && peak(&out) * gain <= LIMIT {
            if gain != 1. {
                for sample in out.as_flattened_mut() {
                    *sample *= gain;
                }
            }
            return out;
        }
        let recovery = 1. - (-1f32 / (48. * 85.)).exp();
        for frame in &mut out {
            let peak = frame[0].abs().max(frame[1].abs()) * gain;
            self.gain = (self.gain + recovery * (1. - self.gain)).min(LIMIT / peak.max(LIMIT));
            for y in frame {
                *y *= gain * self.gain
            }
        }
        out
    }
}

#[derive(Default, Clone, Copy)]
struct BlockPeaks {
    stereo: Frame,
    mono: f32,
}
impl BlockPeaks {
    fn measure(block: &Block) -> Self {
        // Independent peaks lose phase and timing. Measure the signed average
        // in the same pass so all mono sends can share one reading per input.
        let mut peaks = Self::default();
        for &frame in block {
            peaks.stereo[0] = peaks.stereo[0].max(frame[0].abs());
            peaks.stereo[1] = peaks.stereo[1].max(frame[1].abs());
            peaks.mono = peaks.mono.max(mono(frame).abs());
        }
        peaks
    }
}

#[derive(Default, Clone, Copy)]
pub struct StereoMeter {
    pub level: Frame,
    pub held: Frame,
    hold_frames: [usize; 2],
}

impl StereoMeter {
    fn update(&mut self, peaks: Frame) -> f32 {
        for (i, peak) in peaks.into_iter().enumerate() {
            self.level[i] = peak.max(self.level[i] * 0.94);
            if peak >= self.held[i] {
                self.held[i] = peak;
                self.hold_frames[i] = 48_000;
            } else if self.hold_frames[i] > 0 {
                self.hold_frames[i] = self.hold_frames[i].saturating_sub(N);
            } else {
                self.held[i] = self.level[i].max(self.held[i] * 0.97);
            }
        }
        self.level[0].max(self.level[1])
    }
}

// First Call needs the primary's actual peaks since the last report or edit.
// Display levels can keep decaying across both boundaries.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowPeaks {
    pub raw: f32,
    pub stereo: f32,
    pub mono: f32,
}

#[derive(Default, Clone)]
pub struct InputMeter {
    pub capture_error: Option<Arc<str>>,
    pub raw: f32,
    pub processed: f32,
    pub stereo: StereoMeter,
    pub peak: f32,
    pub mono_peak: f32,
    pub(crate) window: WindowPeaks,
    pub gate_open: bool,
    pub backup: bool,
    pub offline: bool,
    pub(crate) capture_changes: u64,
    pub audible: bool,
    pub plugin_meter_dry: bool,
    pub levels: StageLevels,
}
impl InputMeter {
    fn reset_levels(&mut self) {
        // A preview or dry insert can change the meters on the same stream.
        *self = Self {
            offline: self.offline,
            backup: self.backup,
            capture_changes: self.capture_changes,
            capture_error: self.capture_error.take(),
            ..Default::default()
        };
    }
    fn set_path(&mut self, path: Path, latest: &AtomicU64) {
        let offline = path == Path::Offline;
        let backup = path == Path::Backup;
        if (self.offline, self.backup) != (offline, backup) {
            // Publish before DSP or a possibly dropped report. The worker is
            // the only writer, and the report copies this exact revision.
            let capture_changes = self.capture_changes.wrapping_add(1);
            latest.store(capture_changes, Ordering::Release);
            *self = Self {
                offline,
                backup,
                capture_changes,
                ..Default::default()
            };
        }
    }
    fn update_block(&mut self, raw: f32, peaks: BlockPeaks, audible: bool) {
        self.raw = raw.max(self.raw * 0.94);
        self.update_peaks(peaks, audible);
        if !self.backup && !self.offline {
            self.window.raw = self.window.raw.max(raw);
            if audible {
                self.window.stereo = self.window.stereo.max(peaks.stereo[0]).max(peaks.stereo[1]);
                self.window.mono = self.window.mono.max(peaks.mono);
            }
        }
    }
    fn update_peaks(&mut self, peaks: BlockPeaks, audible: bool) {
        self.audible = audible;
        self.processed = self.stereo.update(peaks.stereo);
        if audible {
            self.peak = peaks.stereo[0].max(peaks.stereo[1]).max(self.peak * 0.94);
            self.mono_peak = peaks.mono.max(self.mono_peak * 0.94);
        } else {
            self.peak = 0.;
            self.mono_peak = 0.;
        }
    }
}
#[derive(Default, Clone, Copy)]
pub(crate) struct MediaPeak {
    pub stereo: f32,
    pub mono: f32,
}

#[derive(Default, Clone)]
pub struct Meters {
    // Share the session that produced the report, including live route edits.
    // The worker never has to copy the full session for a meter update.
    setup: Arc<Session>,
    // Input indices identify the same primaries for this stream generation.
    // All its reports share the latest revisions, even when the queue fills.
    capture_generation: u64,
    capture_revisions: Arc<[AtomicU64]>,
    // A missed write or queue eviction invalidates First Call's input
    // peaks for only the affected destination.
    window_start: u64,
    last_missed_frame: Arc<[AtomicU64]>,
    pub controls: Vec<std::sync::Arc<[(u32, String, f32)]>>,
    pub inputs: Vec<InputMeter>,
    pub outputs: Vec<f32>,
    pub stereo_outputs: Vec<StereoMeter>,
    pub output_errors: Vec<Option<Arc<str>>>,
    pub reference_error: Option<Arc<str>>,
    pub loudness: Vec<crate::signal::Loudness>,
    // Flat output-major storage, allocated alongside the other meters.
    pub(crate) media: Vec<Option<MediaPeak>>,
    pub(crate) edit: u64,
    pub frames: u64,
}
impl Meters {
    pub(crate) fn for_session(s: &Session) -> Self {
        let mut meters = Self {
            setup: Arc::new(s.clone()),
            capture_revisions: s.inputs.iter().map(|_| AtomicU64::new(0)).collect(),
            inputs: vec![InputMeter::default(); s.inputs.len()],
            ..Default::default()
        };
        meters.resize_outputs();
        meters
    }
    fn resize_outputs(&mut self) {
        let count = self.setup.outputs.len();
        self.outputs.resize(count, 0.);
        self.stereo_outputs.resize(count, StereoMeter::default());
        self.loudness.resize(count, Default::default());
        self.media.resize(count * self.inputs.len(), None);
        self.output_errors.resize(count, None);
        // Appending outputs also starts a new edit, retiring previous proof.
        self.last_missed_frame = (0..count).map(|_| AtomicU64::new(0)).collect();
    }
    pub(crate) fn delivered_since(&self, j: usize, frame: u64) -> bool {
        self.last_missed_frame
            .get(j)
            .is_some_and(|last| last.load(Ordering::Acquire) <= frame)
    }
    pub(crate) fn window_delivered(&self, j: usize) -> bool {
        self.delivered_since(j, self.window_start)
    }
    fn begin_edit(&mut self, revision: u64) {
        // No part of a measurement may be attributed to a later revision,
        // including an off/on pair drained before the next block.
        self.edit = revision;
        self.window_start = self.frames;
        for input in &mut self.inputs {
            input.window = WindowPeaks::default();
        }
    }
    fn finish_block(&mut self, tx: &SyncSender<Result<Meters>>) {
        self.frames += N as u64;
        if self.frames.is_multiple_of(4 * N as u64) {
            let _ = tx.try_send(Ok(self.clone()));
            // A full queue drops this window, never carry it into the next one.
            self.window_start = self.frames;
            for input in &mut self.inputs {
                input.window = WindowPeaks::default();
                input.levels = StageLevels::default();
            }
        }
    }
    // The end-of-block reduction cannot be applied to a decaying input peak.
    // A releasing envelope would amplify a reading from an earlier block.
    fn measure_media<'a>(
        &mut self,
        s: &Session,
        j: usize,
        blocks: impl Iterator<Item = (&'a Block, Path)>,
        gains: &[f32; N],
    ) {
        let offset = j * s.inputs.len();
        for (i, ((block, path), ch)) in blocks.zip(&s.inputs).enumerate() {
            let entry = &mut self.media[offset + i];
            if !ch.sends[j]
                || !ch.source.media()
                || path != Path::Primary
                || !self.inputs[i].audible
            {
                *entry = None;
                continue;
            }
            let peaks = entry.get_or_insert_default();
            peaks.stereo *= 0.94;
            peaks.mono *= 0.94;
            for (&frame, &gain) in block.iter().zip(gains) {
                peaks.stereo = peaks.stereo.max(frame[0].abs().max(frame[1].abs()) * gain);
                peaks.mono = peaks.mono.max(mono(frame).abs() * gain);
            }
        }
    }
    fn reset_input_levels(&mut self, i: usize) {
        self.inputs[i].reset_levels();
        // The new chain may have much lower gain. Discard the old reading on
        // every destination without disturbing the other inputs or the hold.
        for bus in self.media.chunks_exact_mut(self.inputs.len()) {
            bus[i] = None;
        }
    }
    fn edit_output(&mut self, j: usize, next: &Session, ceiling: &mut Ceiling) {
        let bus = &next.outputs[j];
        let reset = bus.mute || bus.duck_db == 0.;
        if reset {
            ceiling.ducking = Ducking::default();
        }
        if reset || media_mix_changed(&self.setup, next, j) {
            self.clear_media(j);
        }
    }
    fn clear_media(&mut self, j: usize) {
        let count = self.inputs.len();
        self.media[j * count..(j + 1) * count].fill(None);
    }
    fn update_output(
        &mut self,
        i: usize,
        written: Option<&(Block, WriteStatus)>,
        error: Option<&Arc<str>>,
        ceiling: &mut Ceiling,
        meter: &mut Analyzer,
        new_meter: impl FnOnce() -> Result<Analyzer>,
    ) -> Result<()> {
        if !matches!(written, Some((_, WriteStatus::Continuous))) {
            // Invalidate the current window and any queued readings even
            // if the report containing the discontinuity is dropped.
            self.last_missed_frame[i].store(self.frames + N as u64, Ordering::Release);
        }
        let Some((block, _)) = written else {
            self.outputs[i] = 0.;
            self.stereo_outputs[i] = StereoMeter::default();
            self.loudness[i] = Default::default();
            self.clear_media(i);
            self.output_errors[i] = error.cloned();
            *ceiling = Ceiling::default();
            return Ok(());
        };
        if self.output_errors[i].take().is_some() {
            *meter = new_meter()?;
        }
        self.loudness[i] = meter.push(block, ceiling.gain)?;
        self.loudness[i].duck_reduction_db = ceiling.ducking.reduction_db();
        if self.setup.outputs[i].mute {
            self.stereo_outputs[i] = StereoMeter::default();
        }
        self.outputs[i] = self.stereo_outputs[i].update(BlockPeaks::measure(block).stereo);
        Ok(())
    }
    pub(crate) fn media_peak(&self, i: usize, j: usize) -> Option<MediaPeak> {
        self.media.get(j * self.inputs.len() + i).copied().flatten()
    }
    pub(crate) fn capture_identity(&self, i: usize) -> Option<(bool, bool, u64, u64)> {
        self.inputs.get(i).filter(|_| self.frames > 0).map(|m| {
            (
                m.offline,
                m.backup,
                self.capture_generation,
                m.capture_changes,
            )
        })
    }
    #[cfg(test)]
    pub(crate) fn test_backup(&mut self, i: usize, backup: bool) {
        let path = if backup { Path::Backup } else { Path::Primary };
        self.inputs[i].set_path(path, &self.capture_revisions[i]);
    }
    pub fn output_error(&self, i: usize) -> Option<&str> {
        self.output_errors.get(i).and_then(Option::as_deref)
    }
    pub fn audition_input(&self) -> Option<usize> {
        self.setup.audition
    }
    pub fn matches(&self, s: &Session) -> bool {
        topology(&self.setup, s)
    }
}
// A feed can attach after a playback-only mix was started. Keep it paired
// with the exact routing edit that adds the virtual output.
pub(crate) type Update = (Arc<Session>, Option<Arc<Feed>>, u64);
pub struct Engine {
    submitted: Arc<Session>,
    capture_generation: Arc<AtomicU64>,
    pub(crate) edit: u64,
    duck_edits: Vec<u64>,
    taps: Sender<compare::LiveTap>,
    pub update: Sender<Update>,
    pub report: Receiver<Result<Meters>>,
    worker: thread::JoinHandle<()>,
}
impl Engine {
    pub(crate) fn publish(&mut self, next: Session, feed: Option<Arc<Feed>>) {
        // Compare consecutive submissions, even while reports are in flight.
        // A quick off/on must invalidate the older report, but a headphone
        // edit must not extend the wait for an earlier speaker edit.
        self.edit += 1;
        self.duck_edits.resize(next.outputs.len(), 0);
        for (j, edit) in self.duck_edits.iter_mut().enumerate() {
            if next.outputs[j].duck_db > 0. && media_mix_changed(&self.submitted, &next, j) {
                *edit = self.edit;
            }
        }
        self.submitted = Arc::new(next);
        let _ = self.update.send((self.submitted.clone(), feed, self.edit));
    }
    pub(crate) fn media_current(&self, meters: &Meters, j: usize) -> bool {
        self.duck_edits
            .get(j)
            .is_none_or(|edit| meters.edit >= *edit)
    }
    pub(crate) fn capture_current(&self, meters: &Meters, i: usize) -> bool {
        let Some((_, _, generation, revision)) = meters.capture_identity(i) else {
            return false;
        };
        meters.capture_revisions.get(i).is_some_and(|latest| {
            latest.load(Ordering::Acquire) == revision
                && self.capture_generation.load(Ordering::Acquire) == generation
        })
    }
    // Dropping both channels requests shutdown and releases blocked sends.
    // The UI only polls completion; device teardown can block indefinitely.
    pub fn retire(self) -> thread::JoinHandle<()> {
        self.worker
    }
}
const MIXER_STACK_BYTES: usize = 8 * 1024 * 1024;

pub fn start(session: Session, feed: Option<Arc<Feed>>) -> Engine {
    let (taps, requests) = mpsc::channel();
    let (update, rx) = mpsc::channel();
    let (tx, report) = mpsc::sync_channel(4);
    let submitted = Arc::new(session);
    let initial = submitted.clone();
    let capture_generation = Arc::new(AtomicU64::new(0));
    let generation = capture_generation.clone();
    let worker = thread::Builder::new()
        .name("Faderbird mixer".into())
        .stack_size(MIXER_STACK_BYTES)
        .spawn(move || {
            if let Err(e) = run(initial, rx, &tx, feed, requests, &generation) {
                generation.fetch_add(1, Ordering::Release);
                let _ = tx.send(Err(e));
            }
        })
        .expect("audio worker");
    Engine {
        submitted,
        capture_generation,
        edit: 0,
        duck_edits: Vec::new(),
        taps,
        update,
        report,
        worker,
    }
}
// Each microphone can drive the detector. A change to any of this bus's
// sends can therefore change the measured contribution of every media send.
fn media_mix_changed(prev: &Session, next: &Session, j: usize) -> bool {
    if prev.outputs.get(j) != next.outputs.get(j) || prev.inputs.len() != next.inputs.len() {
        return true;
    }
    let solo = |s: &Session| s.inputs.iter().any(|ch| ch.solo);
    solo(prev) != solo(next)
        || prev.inputs.iter().zip(&next.inputs).any(|(a, b)| {
            if !a.sends[j] || !b.sends[j] {
                return a.sends[j] != b.sends[j];
            }
            a.send_gain[j] != b.send_gain[j]
                || a.mute != b.mute
                || a.solo != b.solo
                || a.gain != b.gain
                || a.pan != b.pan
                || a.mono != b.mono
                || a.delay != b.delay
                || a.key != b.key
                || a.talk != b.talk
                || a.source != b.source
                || a.fallback != b.fallback
                || a.plugin != b.plugin
                || a.controls != b.controls
                || a.stages != b.stages
        })
}

fn topology(a: &Session, b: &Session) -> bool {
    a.outputs.len() == b.outputs.len() && can_keep_streams(a, b)
}

// New outputs are appended with their sends disabled. Existing capture,
// DSP and playback streams can stay open, even when the clock changes.
fn can_keep_streams(a: &Session, b: &Session) -> bool {
    a.inputs.len() == b.inputs.len()
        && a.outputs.len() <= b.outputs.len()
        && a.outputs
            .iter()
            .zip(&b.outputs)
            .all(|(l, r)| l.device == r.device)
        && a.inputs.iter().zip(&b.inputs).all(|(l, r)| {
            l.source == r.source
                && l.fallback == r.fallback
                && l.plugin == r.plugin
                && l.active(Fx::Plugin) == r.active(Fx::Plugin)
                && l.active(Fx::Echo) == r.active(Fx::Echo)
        })
        && a.reference == b.reference
}
// Called only when streams are reusable, so input indices are stable.
fn preview_transitions(a: &Session, b: &Session) -> impl Iterator<Item = usize> {
    (0..a.inputs.len()).filter(move |&i| {
        (a.audition == Some(i) || b.audition == Some(i))
            && (a.audition != b.audition || a.inputs[i].stages != b.inputs[i].stages)
    })
}

fn run(
    mut s: Arc<Session>,
    rx: Receiver<Update>,
    tx: &SyncSender<Result<Meters>>,
    mut feed: Option<Arc<Feed>>,
    requests: Receiver<compare::LiveTap>,
    generation: &AtomicU64,
) -> Result<()> {
    backend::init()?;
    let mut tap = None;
    let mut edit = 0;
    'setup: loop {
        ensure!(
            !s.inputs.is_empty() && !s.outputs.is_empty(),
            "Select at least one input and one output in Routing"
        );
        let mut reference = if s.inputs.iter().any(|c| c.active(Fx::Echo)) {
            let device = s
                .reference
                .clone()
                .context("Choose an echo reference in Routing")?;
            Some((device, Slot::idle(Instant::now())))
        } else {
            None
        };
        let mut inputs = s
            .inputs
            .iter()
            .map(|ch| Input::new(ch).with_context(|| ch.source.name.clone()))
            .collect::<Result<Vec<_>>>()?;
        // Only a successful reference read can reopen Echo capture.
        let mut reference_ready = false;
        observe_capture_gates(&mut inputs, &s, reference_ready);
        let mut master = 0;
        let mut sinks = Vec::new();
        let mut meters = Vec::new();
        let mut ceilings: Vec<Ceiling> = Vec::new();
        let mut stats = Meters {
            edit,
            capture_generation: edit,
            controls: inputs.iter().map(|i| i.fx.controls().into()).collect(),
            ..Meters::for_session(&s)
        };
        loop {
            loop {
                match rx.try_recv() {
                    Ok((next, next_feed, revision)) => {
                        edit = revision;
                        stats.begin_edit(revision);
                        feed = next_feed;
                        if !can_keep_streams(&s, &next) {
                            // A rebuilt stream can reuse both the row and its
                            // initial path counter. Retire all old stamps first.
                            generation.store(edit, Ordering::Release);
                            s = next;
                            continue 'setup;
                        }
                        observe_capture_gates(&mut inputs, &next, reference_ready);
                        // Invalidate old peaks on each edit, even when an off/on
                        // pair arrives before the next block is rendered.
                        for (j, ceiling) in ceilings.iter_mut().enumerate() {
                            stats.edit_output(j, &next, ceiling);
                        }
                        // Apply every queued transition before rendering. A → B → Keep
                        // must discard A even if no block ran between B and Keep.
                        for i in preview_transitions(&s, &next) {
                            inputs[i]
                                .fx
                                .update_preview(&s.inputs[i], &next.inputs[i])
                                .with_context(|| next.inputs[i].source.name.clone())?;
                            stats.reset_input_levels(i);
                        }
                        for (input, ch) in inputs.iter_mut().zip(&next.inputs) {
                            input.fx.configure(ch);
                        }
                        stats.setup = next.clone();
                        s = next;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if sinks.len() < s.outputs.len() {
                ensure!(!s.playback_cycle(), "Playback would feed back into itself");
                master = s.main_output().context("Choose an output in Routing")?;
                for (i, bus) in s.outputs.iter().enumerate().skip(sinks.len()) {
                    let mut slot = Slot::idle(Instant::now());
                    if i == master {
                        slot.stream = Some(
                            Destination::new(&bus.device, feed.as_ref())
                                .with_context(|| bus.device.name.clone())?,
                        );
                    }
                    sinks.push(slot);
                    meters.push(Analyzer::new()?);
                    ceilings.push(Ceiling::default());
                }
                if stats.outputs.len() != sinks.len() {
                    stats.resize_outputs();
                }
            }
            let master_period = match sinks[master]
                .stream
                .as_mut()
                .context("Main output unavailable")?
            {
                #[cfg(windows)]
                Destination::Virtual(writer) => {
                    writer.pace();
                    N
                }
                Destination::Playback(sink) => {
                    if sink.wait()? {
                        observe_capture_gates(&mut inputs, &s, reference_ready);
                        continue;
                    }
                    sink.period()
                }
            };
            let now = Instant::now();
            let far = if let Some((device, slot)) = &mut reference {
                let block = slot.use_stream(
                    now,
                    || InputStream::open_with_monitor(device, Some(&device.id)),
                    |stream| stream.source.read(),
                );
                stats.reference_error = slot.error.clone();
                block
            } else {
                Some(SILENCE)
            };
            if let Ok(request) = requests.try_recv() {
                tap = Some(request);
            }
            reference_ready = far.is_some();
            if tap
                .as_ref()
                .is_some_and(|t| !s.inputs.iter().any(|c| c.source.id == t.id))
            {
                tap = None;
            }
            let solo = s.inputs.iter().any(|c| c.solo);
            for (i, (input, c)) in inputs.iter_mut().zip(&s.inputs).enumerate() {
                let m = &mut stats.inputs[i];
                let audible = input
                    .tick(
                        c,
                        solo,
                        far.as_ref(),
                        &mut tap,
                        m,
                        &stats.capture_revisions[i],
                    )
                    .with_context(|| c.source.name.clone())?;
                m.capture_error = input.capture.error().cloned();
                if m.offline {
                    continue;
                }
                let dry = input.fx.plugin_meter_dry();
                if m.plugin_meter_dry != dry {
                    stats.reset_input_levels(i);
                }
                let m = &mut stats.inputs[i];
                m.plugin_meter_dry = dry;
                m.update_block(input.raw, input.processed, audible);
                m.gate_open = c.active(Fx::Gate) && input.fx.open;
                for (window, block) in m.levels.iter_mut().zip(&input.fx.levels) {
                    window.before = window.before.max(block.before);
                    window.after = window.after.max(block.after);
                    window.reduction_db = window.reduction_db.max(block.reduction_db);
                }
            }
            for (i, (sink, bus)) in sinks.iter_mut().zip(&s.outputs).enumerate() {
                let written = write_output(
                    sink,
                    &bus.device,
                    i == master,
                    now,
                    |device| Destination::new(device, feed.as_ref()),
                    || {
                        ceilings[i].mix_routed(
                            &s,
                            i,
                            inputs
                                .iter()
                                .map(|input| (&input.block, input.capture.path)),
                            Some(&mut stats),
                        )
                    },
                    |dest, block| dest.write(block, master_period),
                )?;
                stats.update_output(
                    i,
                    written.as_ref(),
                    sink.error.as_ref(),
                    &mut ceilings[i],
                    &mut meters[i],
                    Analyzer::new,
                )?;
            }
            stats.finish_block(tx);
        }
    }
}

// Drive the real secondary retry and reporting paths without audio devices.
// Advance the clock to the retry deadline between blocks two and three.
#[cfg(test)]
pub(crate) fn test_output_worker(
    session: Session,
    tx: SyncSender<Result<Meters>>,
    mut write_secondary: impl FnMut(&Block) -> Result<WriteStatus>,
) -> impl FnMut([f32; 4], bool) {
    use std::time::Duration;

    let mut stats = Meters::for_session(&session);
    let mut now = Instant::now();
    let mut sinks = [Slot::idle(now), Slot::idle(now)];
    sinks[0].stream = Some(());
    let mut ceilings = [Ceiling::default(), Ceiling::default()];
    let mut analyzers = [Analyzer::new().unwrap(), Analyzer::new().unwrap()];
    move |levels, fail_secondary| {
        for (tick, level) in levels.into_iter().enumerate() {
            let block = [[level; 2]; N];
            stats.inputs[0].update_block(level, BlockPeaks::measure(&block), true);
            for (j, sink) in sinks.iter_mut().enumerate() {
                let written = write_output(
                    sink,
                    &session.outputs[j].device,
                    j == 0,
                    now,
                    |_| Ok(()),
                    || block,
                    |_, samples| {
                        assert_eq!(samples, &block);
                        if j == 0 {
                            return Ok(WriteStatus::Continuous);
                        }
                        ensure!(!(fail_secondary && tick == 0), "detached");
                        write_secondary(samples)
                    },
                )
                .unwrap();
                assert_eq!(written.is_none(), fail_secondary && j == 1 && tick < 2);
                if written.is_some() {
                    assert!(sink.stream.is_some() && sink.error.is_none());
                }
                stats
                    .update_output(
                        j,
                        written.as_ref(),
                        sink.error.as_ref(),
                        &mut ceilings[j],
                        &mut analyzers[j],
                        Analyzer::new,
                    )
                    .unwrap();
            }
            stats.finish_block(&tx);
            let delay = if fail_secondary && tick == 1 { 990 } else { 10 };
            now += Duration::from_millis(delay);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn output_retry_counts_renders_alongside_master_and_healthy_peer() -> Result<()> {
        let start = Instant::now();
        let devices = ["offline", "main", "phones"].map(|id| Device {
            id: id.into(),
            name: id.into(),
        });
        let mut sinks = devices.each_ref().map(|_| Slot::idle(start));
        sinks[1].stream = Some(devices[1].id.clone());
        let mut opens = [0; 3];
        let mut renders = [0; 3];
        let mut writes = [0; 3];
        for tick in 0..100 {
            let now = start + Duration::from_millis(10 * tick);
            for (i, sink) in sinks.iter_mut().enumerate() {
                let block = write_output(
                    sink,
                    &devices[i],
                    i == 1,
                    now,
                    |device| {
                        opens[i] += 1;
                        ensure!(device.id != "offline", "disconnected");
                        Ok(device.id.clone())
                    },
                    || {
                        renders[i] += 1;
                        [[tick as f32; 2]; N]
                    },
                    |id, block| {
                        assert_eq!(id, &devices[i].id);
                        assert_eq!(block[0], [tick as f32; 2]);
                        writes[i] += 1;
                        Ok(WriteStatus::Continuous)
                    },
                )?;
                assert_eq!(block.is_some(), i != 0);
            }
        }
        assert_eq!(opens, [1, 0, 1]);
        assert_eq!(renders, [0, 100, 100]);
        assert_eq!(writes, [0, 100, 100]);
        Ok(())
    }

    #[test]
    fn output_retry_keeps_master_write_errors_fatal() {
        let now = Instant::now();
        let mut sink = Slot::idle(now);
        sink.stream = Some(());
        let device = Device {
            id: "main".into(),
            name: "Main".into(),
        };
        let error = write_output(
            &mut sink,
            &device,
            true,
            now,
            |_| unreachable!(),
            || SILENCE,
            |_, _| anyhow::bail!("detached"),
        )
        .unwrap_err();
        assert_eq!(format!("{error:#}"), "Main: detached");
        assert!(sink.error.is_none());
    }

    #[test]
    fn output_retry_clears_failed_mix_and_analyzes_first_recovered_block() -> Result<()> {
        let mut s = Session::default();
        s.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.add_bus(Device::virtual_mic());
        s.outputs[0].duck_db = 12.;
        s.inputs.push(Channel::new(Device::default(), 2));
        let mut media = Channel::new(Device::default().loopback(), 2);
        media.sends[0] = true;
        s.inputs.push(media);

        let mut stats = Meters::for_session(&s);
        stats.inputs[1].audible = true;
        stats.outputs[0] = stats.stereo_outputs[0].update([0.8, 0.6]);
        stats.media[3] = Some(MediaPeak::default());
        let mut meter = Analyzer::new()?;
        for _ in 0..4 {
            stats.loudness[0] = meter.push(&[[0.8; 2]; N], 0.5)?;
        }
        assert!(stats.loudness[0].true_peak_dbtp.is_some());
        stats.loudness[0].momentary_lufs = Some(-12.);
        stats.loudness[0].short_term_lufs = Some(-18.);
        stats.loudness[0].duck_reduction_db = 6.;

        let start = Instant::now();
        let mut sink = Slot::idle(start);
        let mut ceiling = Ceiling::default();
        let (mut opens, mut renders, mut writes, mut resets) = (0, 0, 0, 0);
        let music = [[0.2, -0.1]; N];
        for tick in 0..104 {
            let block = write_output(
                &mut sink,
                &s.outputs[0].device,
                false,
                start + Duration::from_millis(10 * tick),
                |device| {
                    opens += 1;
                    assert_eq!(device.id, "phones");
                    Ok(device.id.clone())
                },
                || {
                    renders += 1;
                    let mic = if tick == 0 { &[[1.5; 2]; N] } else { &SILENCE };
                    ceiling.mix_routed(
                        &s,
                        0,
                        [(mic, Path::Primary), (&music, Path::Primary)].into_iter(),
                        Some(&mut stats),
                    )
                },
                |id, block| {
                    writes += 1;
                    assert_eq!(id, "phones");
                    ensure!(tick != 0, "detached");
                    assert_eq!(block, &music);
                    // Evicting queued audio after recovery must keep the
                    // stream, media levels and four-block analyzer history.
                    Ok(if tick == 102 {
                        WriteStatus::EvictedOldest
                    } else {
                        WriteStatus::Continuous
                    })
                },
            )?;
            if tick == 0 {
                assert!(ceiling.gain < 1. && ceiling.ducking.reduction_db() > 0.);
                assert!(stats.media_peak(1, 0).is_some());
            }
            stats.update_output(
                0,
                block.as_ref(),
                sink.error.as_ref(),
                &mut ceiling,
                &mut meter,
                || {
                    resets += 1;
                    Analyzer::new()
                },
            )?;
            assert!(stats.media_peak(1, 1).is_some());
            if tick < 100 {
                assert_eq!((opens, renders, writes, resets), (1, 1, 1, 0));
                assert_eq!(sink.error.as_deref(), Some("detached"));
                assert_eq!(stats.output_error(0), Some("detached"));
                assert_eq!(stats.outputs[0], 0.);
                assert_eq!(stats.stereo_outputs[0].level, [0.; 2]);
                assert_eq!(stats.stereo_outputs[0].held, [0.; 2]);
                assert!(stats.loudness[0].momentary_lufs.is_none());
                assert!(stats.loudness[0].short_term_lufs.is_none());
                assert!(stats.loudness[0].true_peak_dbtp.is_none());
                assert_eq!(stats.loudness[0].protection_db, 0.);
                assert_eq!(stats.loudness[0].duck_reduction_db, 0.);
                assert!(stats.media_peak(1, 0).is_none());
                assert_eq!(ceiling.gain, 1.);
                assert_eq!(ceiling.ducking.attenuation, 0.);
                assert_eq!(ceiling.ducking.hold_frames, 0);
            } else {
                let recovered = tick - 100 + 1;
                assert_eq!((opens, resets), (2, 1));
                assert_eq!((renders, writes), (1 + recovered, 1 + recovered));
                assert!(sink.error.is_none() && stats.output_error(0).is_none());
                assert_eq!(stats.outputs[0], 0.2);
                assert_eq!(stats.stereo_outputs[0].level, [0.2, 0.1]);
                assert_eq!(stats.media_peak(1, 0).unwrap().stereo, 0.2);
                assert_eq!(stats.loudness[0].protection_db, 0.);
                // A fresh analyzer reports its first true peak after four blocks.
                assert_eq!(stats.loudness[0].true_peak_dbtp.is_some(), recovered == 4);
            }
        }
        Ok(())
    }

    #[test]
    fn capture_peak_preserves_silence_and_finite_block_edges() {
        let mut block = SILENCE;
        assert_eq!(capture_peak(&block), 0.);
        block[0][0] = -0.75;
        assert_eq!(capture_peak(&block), 0.75);
        block[N - 1][1] = 1.25;
        assert_eq!(capture_peak(&block), 1.25);
    }

    #[test]
    fn capture_peak_keeps_the_healthy_stereo_partner() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut block = [[bad; 2]; N];
            assert_eq!(capture_peak(&block), 0.);
            block[0] = [bad, -0.75];
            block[N - 1] = [0.5, bad];
            assert_eq!(capture_peak(&block), 0.75);
            block[N - 1][0] = 1.25;
            assert_eq!(capture_peak(&block), 1.25);
        }
    }

    #[test]
    fn first_call_window_reports_early_peaks_and_discards_dropped_windows() {
        let mut meters = Meters::default();
        meters.inputs.push(InputMeter::default());
        let (tx, rx) = mpsc::sync_channel(1);
        let loud = BlockPeaks::measure(&[[-0.25, 0.75]; N]);
        let quiet = BlockPeaks::default();
        for peaks in [loud, quiet, quiet, quiet] {
            meters.inputs[0].update_block(peaks.stereo[1], peaks, true);
            meters.finish_block(&tx);
        }
        assert_eq!(meters.inputs[0].window, WindowPeaks::default());
        assert!(meters.inputs[0].peak > 0.);

        // Leave the first report queued so the next one is dropped.
        for _ in 0..4 {
            meters.inputs[0].update_block(1., loud, true);
            meters.finish_block(&tx);
        }
        let first = rx.try_recv().unwrap().unwrap();
        assert_eq!(first.frames, 4 * N as u64);
        assert_eq!(
            first.inputs[0].window,
            WindowPeaks {
                raw: 0.75,
                stereo: 0.75,
                mono: 0.25,
            }
        );
        for _ in 0..4 {
            meters.inputs[0].update_block(0., quiet, true);
            meters.finish_block(&tx);
        }
        let last = rx.try_recv().unwrap().unwrap();
        assert_eq!(last.frames, 12 * N as u64);
        let input = &last.inputs[0];
        assert_eq!(input.window, WindowPeaks::default());
        assert!(input.raw > 0. && input.peak > 0. && input.mono_peak > 0.);
    }

    #[test]
    fn first_call_delivery_restarts_with_the_input_window_on_edit() -> Result<()> {
        let mut session = Session::default();
        session.add_bus(Device::default());
        session.add_bus(Device::virtual_mic());
        session.inputs.push(Channel::new(Device::default(), 2));
        let mut meters = Meters::for_session(&session);
        let (tx, rx) = mpsc::sync_channel(1);
        let mut analyzer = Analyzer::new()?;
        let mut ceiling = Ceiling::default();
        let error = Arc::from("offline");
        let speech = [[0.5; 2]; N];

        // A missed write precedes the edit. Only the following three blocks
        // can contribute to the new revision's first verification window.
        meters.inputs[0].update_block(0.5, BlockPeaks::measure(&speech), true);
        meters.update_output(
            0,
            None,
            Some(&error),
            &mut ceiling,
            &mut analyzer,
            Analyzer::new,
        )?;
        meters.finish_block(&tx);
        assert!(!meters.window_delivered(0));
        meters.begin_edit(1);
        for _ in 0..3 {
            meters.inputs[0].update_block(0., BlockPeaks::default(), true);
            meters.update_output(
                0,
                Some(&(SILENCE, WriteStatus::Continuous)),
                None,
                &mut ceiling,
                &mut analyzer,
                Analyzer::new,
            )?;
            meters.finish_block(&tx);
        }
        let report = rx.try_recv()??;
        assert_eq!(report.edit, 1);
        assert!(report.window_delivered(0));
        assert!(report.output_error(0).is_none());
        assert_eq!(report.inputs[0].window, WindowPeaks::default());
        assert!(report.inputs[0].peak > 0.);

        // Appended destinations get their own delivery history.
        meters.begin_edit(2);
        session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        meters.setup = Arc::new(session);
        meters.resize_outputs();
        assert!(meters.window_delivered(2));
        meters.update_output(
            2,
            None,
            Some(&error),
            &mut ceiling,
            &mut analyzer,
            Analyzer::new,
        )?;
        assert!(meters.window_delivered(0));
        assert!(!meters.window_delivered(2));
        Ok(())
    }

    #[test]
    fn first_call_window_is_per_primary_and_resets_on_each_queued_edit() {
        let mut meters = Meters::default();
        meters.inputs.resize(2, InputMeter::default());
        let opposite = BlockPeaks::measure(&[[0.5, -0.5]; N]);
        let centered = BlockPeaks::measure(&[[0.25; 2]; N]);
        meters.inputs[0].update_block(0.75, opposite, true);
        meters.inputs[1].update_block(0.5, centered, false);
        assert_eq!(meters.inputs[0].window.stereo, 0.5);
        assert_eq!(meters.inputs[0].window.mono, 0.);
        assert_eq!(meters.inputs[1].window.raw, 0.5);
        assert_eq!(meters.inputs[1].window.stereo, 0.);
        assert_eq!(meters.inputs[1].window.mono, 0.);

        for revision in [1, 2] {
            meters.inputs[0].update_block(0.75, centered, true);
            assert_eq!(meters.inputs[0].window.mono, 0.25);
            let displayed = meters.inputs[0].peak;
            meters.begin_edit(revision);
            assert_eq!(meters.edit, revision);
            for input in &meters.inputs {
                assert_eq!(input.window, WindowPeaks::default());
            }
            assert_eq!(meters.inputs[0].raw, 0.75);
            assert_eq!(meters.inputs[0].peak, displayed);
        }
    }

    #[test]
    fn capture_peak_allows_raw_meter_to_decay_on_the_next_block() {
        let mut block = SILENCE;
        block[0] = [f32::NAN, -0.5];
        block[N - 1] = [f32::INFINITY, f32::NEG_INFINITY];
        let raw = capture_peak(&block);
        assert_eq!(raw, 0.5);
        let next = capture_peak(&[[0.125, -0.25]; N]);
        assert_eq!(next, 0.25);
        assert_eq!(next.max(raw * 0.94), 0.47);
    }

    #[test]
    fn first_call_window_does_not_survive_a_capture_round_trip() {
        let mut input = InputMeter::default();
        let latest = AtomicU64::new(0);
        let speech = BlockPeaks::measure(&[[0.5; 2]; N]);
        for path in [Path::Backup, Path::Offline] {
            input.update_block(0.75, speech, true);
            input.set_path(Path::Primary, &latest);
            assert_eq!(input.window.mono, 0.5);
            input.set_path(path, &latest);
            assert_eq!(input.window, WindowPeaks::default());
            if path == Path::Backup {
                input.update_block(0.75, speech, true);
                assert_eq!(input.window, WindowPeaks::default());
            }
            input.set_path(Path::Primary, &latest);
            assert_eq!(input.window, WindowPeaks::default());
        }
    }

    #[test]
    fn backup_round_trip_survives_a_dropped_meter_report() {
        let mut m = InputMeter::default();
        let latest = AtomicU64::new(0);
        m.set_path(Path::Primary, &latest);
        m.peak = 0.7;
        m.set_path(Path::Primary, &latest);
        assert_eq!(m.peak, 0.7);
        m.set_path(Path::Backup, &latest);
        m.set_path(Path::Primary, &latest);
        assert_eq!(m.capture_changes, 2);
        assert_eq!(latest.load(Ordering::Acquire), 2);
        assert_eq!(m.peak, 0.);
        m.set_path(Path::Offline, &latest);
        m.set_path(Path::Offline, &latest);
        assert_eq!(m.capture_changes, 3);
        assert_eq!(latest.load(Ordering::Acquire), 3);
    }
    #[test]
    fn backup_report_from_a_retired_generation_cannot_match_a_rebuilt_stream() {
        let mut session = Session::default();
        session.inputs.push(Channel::new(Device::default(), 0));
        let engine = test_engine_for(&session);
        let mut old = Meters::for_session(&session);
        old.frames = N as u64;
        assert!(engine.capture_current(&old, 0));
        engine.capture_generation.store(2, Ordering::Release);
        assert!(!engine.capture_current(&old, 0));
        let mut rebuilt = Meters::for_session(&session);
        rebuilt.capture_generation = 2;
        rebuilt.frames = N as u64;
        assert!(engine.capture_current(&rebuilt, 0));
        assert_ne!(old.capture_identity(0), rebuilt.capture_identity(0));
    }
    #[test]
    fn preview_resets_levels_without_changing_backup_review() {
        let mut input = InputMeter::default();
        let latest = AtomicU64::new(0);
        for path in [Path::Backup, Path::Primary, Path::Offline] {
            input.set_path(path, &latest);
            let identity = (input.offline, input.backup, input.capture_changes);
            input.peak = 0.5;
            input.reset_levels();
            assert_eq!(
                (input.offline, input.backup, input.capture_changes),
                identity
            );
            assert_eq!(input.peak, 0.);
        }
    }
    #[test]
    fn stereo_tracks_independent_transients_and_releases_after_one_second() {
        let mut meter = StereoMeter::default();
        let mut block = SILENCE;
        block[0][0] = -0.95;
        block[N - 1][1] = 0.1;
        assert_eq!(meter.update(BlockPeaks::measure(&block).stereo), 0.95);
        assert_eq!(meter.level, [0.95, 0.1]);
        for _ in 0..48_000 / N {
            meter.update([0., 0.2]);
        }
        assert_eq!(meter.held, [0.95, 0.2]);
        assert_eq!(meter.update([0., 0.2]), 0.2);
        assert!(meter.held[0] < 0.95);
    }
    #[test]
    fn keeping_a_quiet_second_preview_cannot_replay_the_first() -> Result<()> {
        let mut a = Session::default();
        let mut mic = Channel::new(Device::default(), 0);
        mic.delay = 30.;
        for stage in &mut mic.stages {
            stage.on = false;
        }
        a.inputs.push(mic);
        a.audition = Some(0);
        let mut b = a.clone();
        let gate = b.inputs[0]
            .stages
            .iter_mut()
            .find(|s| s.kind == Fx::Gate)
            .unwrap();
        gate.on = true;
        gate.values[0] = -10.;
        let mut kept = b.clone();
        kept.audition = None;
        for blocks_before_keep in [0, 1] {
            let mut fx = Chain::new(&a.inputs[0])?;
            fx.run(&a.inputs[0], &mut [[0.4; 2]; N], &SILENCE)?;
            for (from, to, blocks) in [(&a, &b, blocks_before_keep), (&b, &kept, 4)] {
                for i in preview_transitions(from, to) {
                    fx.update_preview(&from.inputs[i], &to.inputs[i])?;
                }
                for _ in 0..blocks {
                    let mut block = [[0.01; 2]; N];
                    fx.run(&to.inputs[0], &mut block, &SILENCE)?;
                    assert_eq!(block, SILENCE);
                }
            }
        }
        Ok(())
    }
    #[test]
    fn live_send_edits_drop_the_affected_media_peaks_without_resetting_the_hold() {
        let mut session = Session::default();
        for id in ["out", "phones"] {
            session.add_bus(Device {
                id: id.into(),
                name: id.into(),
            });
            session.outputs.last_mut().unwrap().duck_db = 24.;
        }
        let mut media = Channel::new(
            Device {
                id: "loopback:music".into(),
                name: "Music".into(),
            },
            2,
        );
        media.sends.fill(true);
        session.inputs.push(media);
        let mut meters = Meters::for_session(&session);
        meters.media.fill(Some(MediaPeak {
            stereo: 0.1,
            mono: 0.1,
        }));
        let mut ceilings = [Ceiling::default(), Ceiling::default()];
        ceilings[0].ducking.hold_frames = 120;
        for enabled in [false, true] {
            session.inputs[0].sends[0] = enabled;
            for (j, ceiling) in ceilings.iter_mut().enumerate() {
                meters.edit_output(j, &session, ceiling);
            }
            meters.setup = Arc::new(session.clone());
        }
        assert!(meters.media_peak(0, 0).is_none());
        assert_eq!(meters.media_peak(0, 1).unwrap().mono, 0.1);
        assert_eq!(ceilings[0].ducking.hold_frames, 120);
    }
    #[test]
    fn effect_edits_invalidate_the_duck_meter_only_where_the_source_is_sent() {
        let mut session = Session::default();
        for id in ["speakers", "phones"] {
            session.add_bus(Device {
                id: id.into(),
                name: id.into(),
            });
            session.outputs.last_mut().unwrap().duck_db = 12.;
        }
        let mut mic = Channel::new(Device::default(), 2);
        mic.sends = vec![true, false];
        session.inputs.push(mic);
        let mut engine = test_engine_for(&session);
        let mut meters = Meters::for_session(&session);
        let mut ceiling = Ceiling::default();
        for edit in 0..3 {
            let ch = &mut session.inputs[0];
            let stage = ch
                .stages
                .iter_mut()
                .find(|stage| stage.kind == Fx::Gate)
                .unwrap();
            match edit {
                0 => stage.on = !stage.on,
                1 => stage.values[0] += 1.,
                _ => {
                    ch.controls.insert(7, 0.75);
                }
            }
            engine.publish(session.clone(), None);
            assert!(!engine.media_current(&meters, 0), "edit {edit}");
            assert!(engine.media_current(&meters, 1));
            meters.media[0] = Some(MediaPeak {
                stereo: 0.2,
                mono: 0.1,
            });
            meters.edit_output(0, &session, &mut ceiling);
            assert!(meters.media_peak(0, 0).is_none());
            meters.setup = engine.submitted.clone();
            meters.edit = engine.edit;
            assert!(engine.media_current(&meters, 0));
        }
    }
    #[test]
    fn output_modes_preserve_routes_and_reuse_streams() {
        let mut s = Session::default();
        s.add_bus(Device::virtual_mic());
        s.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        let mut ch = Channel::new(Device::default(), 2);
        ch.sends[1] = true;
        ch.send_gain[1] = -6.;
        s.inputs.push(ch);
        s.outputs[1].gain = -3.;
        let original = s.clone();
        let block = [[0.75, -0.25]; N];
        let scale = amp(-6.) * amp(-3.);
        for (mode, expected) in [
            (OutputMode::Stereo, [0.75, -0.25]),
            (OutputMode::Mono, [0.25, 0.25]),
            (OutputMode::Swap, [-0.25, 0.75]),
        ] {
            s.outputs[1].mode = mode;
            assert!(topology(&original, &s));
            let mix = |s: &Session, j| {
                Ceiling::default().mix_routed(s, j, [(&block, Path::Primary)].into_iter(), None)
            };
            assert_eq!(mix(&s, 0), block);
            for [left, right] in mix(&s, 1) {
                assert!((left - expected[0] * scale).abs() < 1e-6);
                assert!((right - expected[1] * scale).abs() < 1e-6);
            }
            s.outputs[1].mute = true;
            assert_eq!(mix(&s, 1), SILENCE);
            s.outputs[1].mute = false;
            s.inputs[0].sends[1] = false;
            assert_eq!(mix(&s, 1), SILENCE);
            s.inputs[0].sends[1] = true;
        }
    }
    #[test]
    fn output_contribution_measures_mono_before_taking_the_peak() {
        let mut s = crate::State::test_state();
        s.session.add_bus(Device::virtual_mic());
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.outputs[1].mode = OutputMode::Mono;
        s.session.outputs[1].gain = -3.;
        let mut ch = Channel::new(Device::default(), 2);
        ch.sends[1] = true;
        ch.send_gain[1] = -6.;
        s.session.inputs.push(ch);
        s.engine = Some(test_engine());
        s.meters = Meters::for_session(&s.session);
        s.meters.frames = N as u64;
        s.meters.outputs[1] = 0.9; // Another input can still drive the mix.
        let opposite = [[0.5, -0.5]; N];
        let meter = &mut s.meters.inputs[0];
        meter.raw = 0.5;
        meter.update_peaks(BlockPeaks::measure(&opposite), true);
        let report = crate::signal::report(&s, 0);
        assert_eq!(report["routes"][0]["signal_present"], true);
        let route = &report["routes"][1];
        assert_eq!(route["mode"], "mono");
        assert_eq!(route["status"], "Mono quiet");
        assert_eq!(route["why_silent"]["status"], "Mono quiet");
        assert_eq!(route["why_silent"]["action"], "Check output mode");
        assert_eq!(route["passing"], true);
        assert_eq!(route["signal_present"], false);
        assert!(route["contribution_peak_db"].is_null());
        assert!(route["mix_peak_db"].as_f64().unwrap() > -1.);
        assert!(report["notes"].to_string().contains("Mono"));

        let mut panned = SILENCE;
        panned[0] = [0.5, 0.];
        panned[N - 1] = [0., -0.5];
        s.meters.inputs[0].update_peaks(BlockPeaks::measure(&panned), true);
        let mono = crate::signal::route(&s, 0, 1);
        assert!(mono.signal_present);
        assert!((mono.contribution - 0.25 * amp(-9.)).abs() < 1e-6);
        s.session.outputs[1].mode = OutputMode::Swap;
        let swap = crate::signal::route(&s, 0, 1);
        assert!((swap.contribution - 0.5 * amp(-9.)).abs() < 1e-6);
        let meter = &mut s.meters.inputs[0];
        meter.update_peaks(BlockPeaks::measure(&panned), false);
        assert_eq!((meter.peak, meter.mono_peak), (0., 0.));
        assert_eq!(meter.processed, 0.5);
    }
    #[test]
    fn mono_cancellation_advice_accounts_for_positive_send_gain() {
        let mut s = crate::State::test_state();
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.outputs[0].mode = OutputMode::Mono;
        let mut ch = Channel::new(Device::default(), 1);
        ch.mono = false;
        ch.gain = -26.;
        ch.sends[0] = true;
        ch.send_gain[0] = 12.;
        for stage in &mut ch.stages {
            stage.on = false;
        }
        s.session.inputs.push(ch);
        s.engine = Some(test_engine());
        s.meters = Meters::for_session(&s.session);
        s.meters.frames = N as u64;
        let meter = &mut s.meters.inputs[0];
        meter.raw = 0.001;
        let value = meter.raw * amp(-26.);
        meter.update_peaks(BlockPeaks::measure(&[[value, -value]; N]), true);
        assert!(meter.peak < crate::signal::FLOOR);
        let report = crate::signal::report(&s, 0);
        assert_eq!(report["routes"][0]["why_silent"]["status"], "Mono quiet");
        let notes = report["notes"].to_string();
        assert!(notes.contains("Try Stereo"), "{notes}");
        assert!(!notes.contains("first quiet effect"));
        s.session.outputs[0].mode = OutputMode::Stereo;
        assert!(crate::signal::route(&s, 0, 0).signal_present);
        assert!(crate::signal::notes(&s, 0).is_empty());
    }
    #[test]
    fn output_mode_precedes_the_linked_ceiling() {
        let mut bus = Bus {
            mode: OutputMode::Mono,
            ..Default::default()
        };
        let mut block = [[1.5, -1.5]; N];
        block[1] = [1.5, 0.];
        block[2] = [0., -0.5];
        block[N - 1] = [2., 1.];
        let mut ceiling = Ceiling::default();
        let mixed = ceiling.mix(&bus, [(&block, 0.)].into_iter());
        assert_eq!(mixed[0], [0.; 2]);
        assert_eq!(mixed[1], [0.75; 2]);
        assert_eq!(mixed[2], [-0.25; 2]);
        assert_eq!(mixed[N - 1][0], mixed[N - 1][1]);
        assert!((mixed[N - 1][0] - 0.988).abs() < 1e-6);
        bus.mode = OutputMode::Swap;
        let swapped = Ceiling::default().mix(&bus, [(&block, 0.)].into_iter());
        assert!((swapped[N - 1][0] - 0.494).abs() < 1e-6);
        assert!((swapped[N - 1][1] - 0.988).abs() < 1e-6);
    }

    fn check_limiter_bits(bus: &Bus, ceiling: &mut Ceiling, block: Block) {
        // Keep the protected scalar calculation independent of the block shortcut.
        let mut linked = ceiling.gain;
        let gain = amp(bus.gain);
        let recovery = 1. - (-1f32 / (48. * 85.)).exp();
        let out = ceiling.limit(bus, block);
        for (i, (input, actual)) in block.into_iter().zip(out).enumerate() {
            let layout = match bus.mode {
                OutputMode::Stereo => input,
                OutputMode::Mono => {
                    let [l, r] = input.map(|x| if x.is_finite() { f64::from(x) } else { 0. });
                    [((l + r) * 0.5) as f32; 2]
                }
                OutputMode::Swap => [input[1], input[0]],
            };
            let frame = layout.map(|x| if x.is_finite() { x } else { 0. });
            let peak = frame[0].abs().max(frame[1].abs()) * gain;
            linked = (linked + recovery * (1. - linked)).min(0.988 / peak.max(0.988));
            let expected = frame.map(|x| (x * (gain * linked)).to_bits());
            assert_eq!(
                actual.map(f32::to_bits),
                expected,
                "{:?} at {} dB, frame {i}",
                bus.mode,
                bus.gain
            );
        }
        assert_eq!(ceiling.gain.to_bits(), linked.to_bits());
    }

    #[test]
    fn block_limiter_matches_scalar_bits_at_the_ceiling() {
        for mode in [OutputMode::Stereo, OutputMode::Mono, OutputMode::Swap] {
            for gain in [-6., 0., 6.] {
                let bus = Bus {
                    gain,
                    mode,
                    ..Default::default()
                };
                let threshold = 0.988 / amp(gain);
                for level in [threshold.next_down(), threshold, threshold.next_up()] {
                    let mut block = [[0.125, -0.0625]; N];
                    block[0] = [-0.; 2];
                    block[1] = [0., -0.];
                    block[2] = [f32::NAN, -0.25];
                    block[N - 1] = [-level; 2];
                    check_limiter_bits(&bus, &mut Ceiling::default(), block);
                }
            }
        }
    }

    #[test]
    fn block_limiter_matches_scalar_bits_through_attack_and_recovery() {
        let quiet = [[0.125, -0.0625]; N];
        let mut transient = quiet;
        transient[N / 2] = [0., -4.];
        for mode in [OutputMode::Stereo, OutputMode::Mono, OutputMode::Swap] {
            let bus = Bus {
                mode,
                ..Default::default()
            };
            let mut ceiling = Ceiling::default();
            check_limiter_bits(&bus, &mut ceiling, transient);
            let reduced = ceiling.gain;
            check_limiter_bits(&bus, &mut ceiling, quiet);
            assert!(reduced < ceiling.gain && ceiling.gain < 1.);
            ceiling.gain = 1f32.next_down();
            check_limiter_bits(&bus, &mut ceiling, quiet);
        }
    }

    fn assert_limited(block: &Block) {
        for (i, frame) in block.iter().enumerate() {
            assert!(
                frame
                    .iter()
                    .all(|x| x.is_finite() && x.abs() <= 0.988 + 1e-6),
                "frame {i}: {frame:?}"
            );
        }
    }

    #[test]
    fn output_overflow_preserves_the_quiet_stereo_partner() {
        let mut block = SILENCE;
        block[11] = [f32::MAX, -0.025];
        block[12] = [0.05, f32::MIN];
        for (mode, right) in [(OutputMode::Stereo, 1), (OutputMode::Swap, 0)] {
            let bus = Bus {
                mode,
                ..Default::default()
            };
            let out = Ceiling::default().mix(&bus, [(&block, 12.)].into_iter());
            assert_limited(&out);
            assert_eq!(out[11][right], -0.025 * amp(12.));
            assert_eq!(out[12][1 - right], 0.05 * amp(12.));
        }
    }

    #[test]
    fn output_overflow_from_summed_extremes_and_opposite_infinities() {
        let bus = Bus::default();
        let mut clean = [[0., 0.025]; N];
        clean[0][1] = 2.; // The healthy side drives the limiter into recovery.
        let a = clean.map(|[_, right]| [f32::MAX, right]);
        for (left, db) in [(f32::MAX, 0.), (f32::MIN, 12.)] {
            let b = [[left, 0.]; N];
            let mut ceiling = Ceiling::default();
            let out = ceiling.mix(&bus, [(&a, db), (&b, db)].into_iter());
            assert_limited(&out);
            let mut control = Ceiling::default();
            let expected = control.mix(&bus, [(&clean, db)].into_iter());
            assert_eq!(ceiling.gain.to_bits(), control.gain.to_bits());
            for (frame, reference) in out.iter().zip(expected) {
                assert_eq!(frame.map(f32::to_bits), reference.map(f32::to_bits));
            }
        }
    }

    #[test]
    fn mono_send_overflow_preserves_partner_and_recovery() {
        let bus = Bus {
            mode: OutputMode::Mono,
            ..Default::default()
        };
        let scale = amp(12.);
        assert!((f32::MAX * scale).is_infinite());
        for bad in [
            f32::MAX,
            f32::MIN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ] {
            for lane in 0..2 {
                let mut block = [[0.03125; 2]; N];
                block[0][lane] = bad;
                block[0][1 - lane] = -0.125;
                block[2][lane] = bad;
                block[2][1 - lane] = 1.;

                let mut ceiling = Ceiling::default();
                let out = ceiling.mix(&bus, [(&block, 12.)].into_iter());
                assert_limited(&out);
                assert_eq!(out[0], [-0.125 * scale * 0.5; 2], "lane {lane}, {bad}");
                assert_eq!(out[1], [0.03125 * scale; 2]);
                assert!((out[2][0] - 0.988).abs() < 1e-6);
                assert!(0. < out[3][0] && out[3][0] < out[N - 1][0]);
                assert_eq!(BlockPeaks::measure(&out).mono, out[2][0]);

                // A missing lane contributes zero, even when its partner trips the limiter.
                block[0][lane] = 0.;
                block[2][lane] = 0.;
                let mut control = Ceiling::default();
                let expected = control.mix(&bus, [(&block, 12.)].into_iter());
                assert_eq!(ceiling.gain.to_bits(), control.gain.to_bits());
                for (frame, reference) in out.iter().zip(expected) {
                    assert_eq!(frame.map(f32::to_bits), reference.map(f32::to_bits));
                }
            }
        }
    }

    #[test]
    fn mono_average_preserves_ordinary_and_subnormal_bits() {
        let tiny = f32::from_bits(1);
        let frames = [
            [-0.; 2],
            [0., -0.],
            [tiny; 2],
            [-tiny, 0.],
            [tiny, 2. * tiny],
            [-tiny, -3. * tiny],
            [f32::MIN_POSITIVE, -tiny],
            [0.7, -0.2],
            [f32::MAX, f32::MIN],
        ];
        let bus = Bus {
            mode: OutputMode::Mono,
            ..Default::default()
        };
        let block = std::array::from_fn(|i| frames[i % frames.len()]);
        let out = Ceiling::default().limit(&bus, block);
        for ([l, r], frame) in block.into_iter().zip(out) {
            assert_eq!(frame.map(f32::to_bits), [((l + r) * 0.5).to_bits(); 2]);
        }
    }

    #[test]
    fn output_overflow_during_mono_averaging() {
        let bus = Bus {
            mode: OutputMode::Mono,
            ..Default::default()
        };
        let mut block = [[0.5, -0.25]; N];
        let ordinary = Ceiling::default().mix(&bus, [(&block, 0.)].into_iter());
        assert_eq!(ordinary, [[0.125; 2]; N]);

        for (pair, average) in [
            ([f32::MAX; 2], f32::MAX),
            ([f32::MIN; 2], f32::MIN),
            ([f32::MAX, f32::MAX * 0.5], f32::MAX * 0.75),
        ] {
            block[0] = pair;
            let mut ceiling = Ceiling::default();
            let out = ceiling.mix(&bus, [(&block, 0.)].into_iter());
            assert_limited(&out);
            assert!((out[0][0] - 0.988f32.copysign(average)).abs() < 1e-6);

            // The finite average must drive the same attack and recovery as one
            // channel carrying that level through the stereo limiter.
            let mut single = [[0.125, 0.]; N];
            single[0][0] = average;
            let mut control = Ceiling::default();
            let expected = control.limit(&Bus::default(), single);
            assert_eq!(ceiling.gain.to_bits(), control.gain.to_bits());
            assert!(0. < out[1][0] && out[1][0] < out[N - 1][0]);
            for (frame, reference) in out.iter().zip(expected) {
                assert_eq!(frame.map(f32::to_bits), [reference[0].to_bits(); 2]);
            }
            assert_eq!(BlockPeaks::measure(&block).mono, average.abs());
        }
    }

    #[test]
    fn output_overflow_when_adding_ducked_media() {
        let mut session = Session::default();
        session.add_bus(Device::virtual_mic());
        session.outputs[0].duck_db = 12.;
        session.inputs.push(Channel::new(Device::default(), 1));
        let mut media = Channel::new(Device::default().loopback(), 1);
        media.sends[0] = true;
        session.inputs.push(media);
        let mic = [[f32::MAX, 0.]; N];
        let music = [[f32::MAX, 0.125]; N];
        let mut ceiling = Ceiling::default();
        let out = ceiling.mix_routed(
            &session,
            0,
            [(&mic, Path::Primary), (&music, Path::Primary)].into_iter(),
            None,
        );
        assert_limited(&out);
        assert!(ceiling.ducking.attenuation > 0.);
        assert_eq!(out[N - 1][1], 0.125 * (1. - ceiling.ducking.attenuation));
    }

    #[test]
    fn output_overflow_does_not_poison_loudness() -> Result<()> {
        let bus = Bus::default();
        let mut ceiling = Ceiling::default();
        let mut analyzer = Analyzer::new()?;
        let mut block = SILENCE;
        block[11][0] = f32::MAX;
        let out = ceiling.mix(&bus, [(&block, 12.)].into_iter());
        let mut reading = analyzer.push(&out, ceiling.gain)?;
        let tone =
            std::array::from_fn(|i| [0.05 * (std::f32::consts::TAU * i as f32 / 48.).sin(); 2]);
        let mut unchanged = true;
        for _ in 0..399 {
            let clean = ceiling.mix(&bus, [(&tone, 0.)].into_iter());
            unchanged &= clean == tone;
            reading = analyzer.push(&clean, ceiling.gain)?;
        }
        let levels = [reading.momentary_lufs, reading.short_term_lufs];
        assert!(
            levels.into_iter().all(|l| l.is_some_and(f32::is_finite)),
            "{levels:?}"
        );
        assert!(unchanged);
        assert_eq!(ceiling.gain, 1.);
        Ok(())
    }

    #[test]
    fn sends_preserve_stereo_and_accumulation_order() {
        let mut out = [[0.1, -0.2]; N];
        let mut expected = out;
        let block = std::array::from_fn(|i| [i as f32 / N as f32, -(i as f32) / 777.]);
        for gain in [0.5, 0., amp(-3.), amp(6.)] {
            add_send(&mut out, &block, gain);
            for (frame, input) in expected.iter_mut().zip(block) {
                frame[0] += input[0] * gain;
                frame[1] += input[1] * gain;
            }
            assert_eq!(out, expected);
        }
    }

    #[test]
    #[ignore = "timing only, run in release mode with --ignored --nocapture"]
    fn benchmark_mixer_sends() {
        use std::hint::black_box;
        let blocks: [Block; 32] = std::array::from_fn(|j| {
            std::array::from_fn(|i| {
                let x = ((i + j) as f32 * 0.1).sin() * 0.05;
                [x, -0.5 * x]
            })
        });
        let bus = Bus::default();
        for count in [1, 8, 32] {
            let mut ceiling = Ceiling::default();
            let mut times = [0; 9];
            for time in &mut times {
                let start = Instant::now();
                for _ in 0..2000 {
                    let sources = black_box(&blocks[..count]).iter().map(|b| (b, -3.));
                    black_box(ceiling.mix(black_box(&bus), sources));
                }
                *time = start.elapsed().as_nanos() / 2000;
            }
            times.sort_unstable();
            eprintln!("{count} sends including limiter: {} ns/block", times[4]);
        }
    }

    #[test]
    fn sum_and_ceiling() {
        let a = [[0.8, -0.1]; N];
        let b = [[0.8, 0.3]; N];
        let x = Ceiling::default().mix(&Bus::default(), [(&a, 0.), (&b, 0.)].into_iter());
        assert!((peak(&x) - 0.988).abs() < 1e-5);
        assert!((x[0][1] / x[0][0] - 0.125).abs() < 1e-5);
        let mut ceiling = Ceiling::default();
        let _ = ceiling.mix(&Bus::default(), [(&a, 12.)].into_iter());
        let quiet = ceiling.mix(&Bus::default(), [(&a, 0.)].into_iter());
        assert!(quiet[0][0] < quiet[N - 1][0] && quiet[N - 1][0] < a[0][0]);
        assert_eq!(
            ceiling.mix(
                &Bus {
                    mute: true,
                    ..Default::default()
                },
                [(&a, 0.)].into_iter()
            ),
            SILENCE
        );
        assert!(
            (Ceiling::default().mix(&Bus::default(), [(&a, -6.)].into_iter())[0][0] - 0.401).abs()
                < 0.001
        );
        assert_eq!(
            Ceiling::default().mix(&Bus::default(), [(&a, 0.)].into_iter()),
            a
        );
    }
}

#[test]
fn stop_retires_writer_before_restart() {
    let (update, rx) = mpsc::channel();
    let (tx, report) = mpsc::sync_channel(0);
    let (done, retired) = mpsc::channel();
    let worker = thread::spawn(move || {
        assert!(rx.recv().is_err());
        assert!(tx.send(Ok(Meters::default())).is_err());
        done.send(()).unwrap();
    });
    let retiring = Engine {
        submitted: Arc::default(),
        capture_generation: Arc::default(),
        edit: 0,
        duck_edits: Vec::new(),
        taps: mpsc::channel().0,
        update,
        report,
        worker,
    }
    .retire();
    retiring.join().unwrap();
    retired.try_recv().unwrap();
}

#[test]
fn live_edits_during_refresh_keep_only_the_return_paused() {
    use crate::State;
    let mut s = State::test_state();
    s.session.add_bus(Device::virtual_mic());
    s.session.add_bus(Device {
        id: "monitor".into(),
        name: "Headphones".into(),
    });
    let mut source = Channel::new(
        Device {
            id: "nv".into(),
            name: "Microphone (NVIDIA Broadcast)".into(),
        },
        2,
    );
    source.sends.fill(true);
    s.session.inputs.push(source);
    let physical = serde_json::json!({"microphones":[{"active":true, "name":"C-1U"}]});
    s.nv.devices = physical.clone();
    let (update, changes) = mpsc::channel();
    s.engine = Some(Engine {
        update,
        ..test_engine_for(&s.session)
    });
    s.waiting = Some(mpsc::channel().1);
    s.reads_mic = true;
    s.begin_refresh();
    assert!(s.feedback(&s.session));
    assert_eq!(changes.try_recv().unwrap().0.inputs[0].sends, [false, true]);
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Refreshing");
    s.session.inputs[0].gain = -6.;
    s.changed();
    s.save = None;
    let (edited, _, _) = changes.try_recv().unwrap();
    assert_eq!(edited.inputs[0].gain, -6.);
    assert_eq!(edited.inputs[0].sends, [false, true]);
    s.waiting = None;
    s.nv.devices = physical;
    s.update_live();
    let (restored, _, _) = changes.try_recv().unwrap();
    assert_eq!(restored.inputs[0].gain, -6.);
    assert_eq!(restored.inputs[0].sends, [true, true]);
}

#[test]
fn check_signal_separates_a_quiet_input_from_a_loud_mix() {
    let mut s = crate::State::test_state();
    s.session.add_bus(Device::virtual_mic());
    s.session.inputs.push(Channel::new(Device::default(), 1));
    s.engine = Some(test_engine_for(&s.session));
    s.meters = Meters::for_session(&s.session);
    s.meters.frames = N as u64;
    s.meters.outputs[0] = 0.9;
    s.meters.inputs[0].audible = true;
    s.meters.inputs[0].stereo.level = [0.5, 1e-10];
    s.meters.stereo_outputs[0].held = [0., 1.];
    let reading = crate::signal::report(&s, 0);
    assert_eq!(
        reading["processed_stereo"]["left_db"],
        serde_json::json!(db(0.5))
    );
    assert!(reading["processed_stereo"]["right_db"].is_null());
    assert_eq!(reading["routes"][0]["mix_stereo"]["right_hold_db"], 0.);
    assert!(reading["routes"][0]["mix_stereo"]["left_hold_db"].is_null());
    let route = &reading["routes"][0];
    assert_eq!(route["passing"], true);
    assert_eq!(route["signal_present"], false);
    assert_eq!(route["status"], "Input quiet");
    assert!(route["mix_peak_db"].as_f64().unwrap() > -1.);
    s.meters.outputs[0] = 1e-10;
    s.meters.stereo_outputs[0].level = [1e-10, 0.];
    let quiet = crate::signal::report(&s, 0);
    assert!(quiet["routes"][0]["mix_peak_db"].is_null());
    assert!(quiet["routes"][0]["mix_stereo"]["left_db"].is_null());
    s.meters.outputs[0] = 0.9;
    s.meters.inputs[0].offline = true;
    s.meters.inputs[0].capture_error = Some("Unsupported input format".into());
    s.meters.inputs[0].audible = false;
    s.session.inputs[0].key = 112;
    let offline = crate::signal::report(&s, 0);
    assert_eq!(offline["offline"], true);
    assert_eq!(offline["routes"][0]["status"], "Reconnecting");
    assert_eq!(offline["routes"][0]["passing"], false);
    assert_eq!(offline["capture_error"], "Unsupported input format");
    assert_eq!(offline["notes"][0], "Unsupported input format");
    assert!(!offline["notes"].to_string().contains("Push key"));
    s.meters.inputs[0].capture_error = None;
    s.session.inputs[0].key = 0;
    s.meters.inputs[0].offline = false;
    s.meters.inputs[0].audible = true;
    s.meters.inputs[0].raw = 0.25;
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Gate closed");
    s.meters.inputs[0].gate_open = true;
    s.meters.inputs[0].peak = 0.1;
    s.session.inputs[0].send_gain[0] = -6.;
    s.session.outputs[0].gain = -3.;
    let active = crate::signal::route(&s, 0, 0);
    assert!(active.signal_present && (db(active.contribution) + 29.).abs() < 0.01);
    s.meters.output_errors[0] = Some("Monitor unavailable".into());
    let lost = crate::signal::report(&s, 0);
    assert_eq!(lost["routes"][0]["output_error"], "Monitor unavailable");
    assert_eq!(lost["routes"][0]["status"], "Output offline");
    assert_eq!(lost["routes"][0]["passing"], false);
    s.meters.output_errors[0] = None;
    s.meters.reference_error = Some("Headset unplugged".into());
    assert!(crate::signal::route(&s, 0, 0).passing);
    s.session.inputs[0]
        .stages
        .iter_mut()
        .find(|fx| fx.kind == Fx::Echo)
        .unwrap()
        .on = true;
    s.session.inputs[0].key = 112;
    // Echo changes the capture topology. Simulate a report from the new worker.
    s.meters.setup = Arc::new(s.session.clone());
    s.meters.inputs[0].audible = false;
    let blocked = crate::signal::report(&s, 0);
    assert_eq!(blocked["routes"][0]["status"], "Echo offline");
    assert!(!blocked["notes"].to_string().contains("Push key"));
    s.meters.reference_error = None;
    s.session.inputs[0].key = 0;
    s.meters.inputs[0].audible = true;
    s.session.inputs[0].mute = true;
    assert!(!crate::signal::route(&s, 0, 0).passing);
    s.session.inputs[0].sends[0] = false;
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Send off");
}

#[test]
fn exiting_a_soloed_player_never_transmits_a_blocked_mic() {
    let mut s = crate::State::test_state();
    s.session.add_bus(Device::virtual_mic());
    s.session.inputs.push(Channel::new(Device::default(), 1));
    let mut app = Channel::new(
        Device {
            id: "pid:7:123".into(),
            name: "Player".into(),
        },
        1,
    );
    app.sends[0] = true;
    app.solo = true;
    s.session.inputs.push(app.clone());
    app.source.id = "pid:8:456".into();
    s.session.inputs.push(app);
    s.engine = Some(test_engine_for(&s.session));
    s.meters = Meters::for_session(&s.session);
    s.meters.frames = N as u64;
    s.meters.inputs[1].offline = true;
    s.meters.inputs[2].offline = true;
    let solo = s.session.inputs.iter().any(|c| c.solo);
    assert!(!s.session.inputs[0].audible(solo, false));
    assert_eq!(crate::signal::route(&s, 1, 0).label, "Offline");
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Solo blocked");
    for index in 0..=2 {
        assert!(
            crate::signal::notes(&s, index)
                .iter()
                .any(|note| note.contains("Clear all solos"))
        );
    }
    assert_eq!(crate::signal::offline_app_solo(&s), Some(1));
    s.session.inputs[1].solo = false;
    assert_eq!(crate::signal::offline_app_solo(&s), Some(2));
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Solo blocked");
    s.session.inputs[2].solo = false;
    assert_eq!(crate::signal::offline_app_solo(&s), None);
}

#[test]
fn meter_reports_follow_devices_across_live_routing_edits() {
    let mut s = crate::State::test_state();
    for id in ["one", "two"] {
        let device = Device {
            id: id.into(),
            name: id.into(),
        };
        s.session.add_bus(device.clone());
        s.session
            .inputs
            .push(Channel::new(device, s.session.outputs.len()));
    }
    let (tx, report) = mpsc::channel();
    s.engine = Some(Engine {
        report,
        ..test_engine_for(&s.session)
    });
    let mut old = Meters::for_session(&s.session);
    old.frames = N as u64;
    old.inputs[0].audible = true;
    old.inputs[0].peak = 0.7;
    s.meters = old.clone();
    s.session.inputs.remove(0);
    s.update_live();
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Starting");
    tx.send(Ok(old)).unwrap();
    s.poll(0., &mut rune::Tx::default());
    assert!(s.meters.inputs.is_empty());
    let backup = |id: &str| {
        Some(Device {
            id: id.into(),
            ..Device::default()
        })
    };
    s.session.inputs[0].fallback = backup("backup-a");
    let mut fresh = Meters::for_session(&s.session);
    fresh.test_backup(0, true);
    fresh.inputs[0].audible = true;
    fresh.inputs[0].peak = 0.1;
    fresh.outputs[0] = 0.8;
    fresh.frames = N as u64;
    tx.send(Ok(fresh.clone())).unwrap();
    s.poll(0., &mut rune::Tx::default());
    assert_eq!(crate::signal::route(&s, 0, 0).contribution, 0.1);
    s.session.inputs[0].fallback = backup("backup-b");
    s.update_live();
    assert!(s.meters.inputs.is_empty());
    tx.send(Ok(fresh.clone())).unwrap();
    s.poll(0., &mut rune::Tx::default());
    assert!(s.meters.inputs.is_empty());

    s.session.inputs[0].fallback = backup("backup-a");
    s.session.remove_bus(0);
    s.session.add_bus(Device::virtual_mic());
    s.update_live();
    tx.send(Ok(fresh)).unwrap();
    s.poll(0., &mut rune::Tx::default());
    assert!(s.meters.outputs.is_empty());
}
