#[path = "apps.rs"]
mod apps;
use super::*;
use crate::microphone::NAME;
use std::{collections::VecDeque, time::Duration};
use wasapi::{
    AudioCaptureClient, AudioClient, AudioRenderClient, DeviceEnumerator, DeviceState, Direction,
    Handle, SampleType, SessionState, StreamMode, WaveFormat,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

pub(super) fn headphones(id: &str) -> Result<bool> {
    use windows::{
        Win32::{
            Media::Audio::{
                Headphones, Headset, IMMDeviceEnumerator, MMDeviceEnumerator,
                PKEY_AudioEndpoint_FormFactor,
            },
            System::Com::{
                CLSCTX_ALL, CoCreateInstance, STGM_READ, StructuredStorage::PropVariantToUInt32,
            },
        },
        core::HSTRING,
    };
    // SAFETY: discovery and playback initialize COM on their own threads.
    // The endpoint ID lives through GetDevice and PROPVARIANT owns the returned value.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDevice(&HSTRING::from(id))?;
        let properties = device.OpenPropertyStore(STGM_READ)?;
        let value = properties.GetValue(&PKEY_AudioEndpoint_FormFactor)?;
        let form = PropVariantToUInt32(&value)? as i32;
        Ok(form == Headphones.0 || form == Headset.0)
    }
}

pub fn scan() -> Result<Devices> {
    thread::spawn(|| {
        wasapi::initialize_mta().ok()?;
        let e = DeviceEnumerator::new()?;
        let mut result = Devices::default();
        let tree = apps::ProcessTree::snapshot();
        for dir in [Direction::Capture, Direction::Render] {
            for dev in (&e.get_device_collection(dir)?).into_iter().flatten() {
                let d = Device {
                    id: dev.get_id()?,
                    name: dev
                        .get_friendlyname()?
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .replace(" )", ")"),
                };
                if dir == Direction::Capture {
                    if d.name.contains(NAME) || d.name.contains("BloodMixer") {
                        continue;
                    }
                    result.inputs.push(d);
                    continue;
                }
                if let Ok(volume) = master(&dev, None, None) {
                    result.volumes.insert(d.id.clone(), volume);
                }
                if headphones(&d.id).unwrap_or(false) {
                    result.headphones.insert(d.id.clone());
                }
                result.outputs.push(d);
                if let Ok(sessions) = dev
                    .get_iaudiosessionmanager()
                    .and_then(|m| m.get_audiosessionenumerator())
                {
                    for ctrl in (&sessions).into_iter().flatten() {
                        let playing = match ctrl.get_state() {
                            Ok(SessionState::Active) => true,
                            Ok(SessionState::Inactive) => false,
                            _ => continue,
                        };
                        let Ok(pid) = ctrl.get_process_id() else {
                            continue;
                        };
                        if pid == 0 || pid == std::process::id() {
                            continue;
                        }
                        let label = ctrl.get_session_identifier().unwrap_or_default();
                        let Some((pid, start, file)) = tree.player(pid, &label) else {
                            continue;
                        };
                        if pid != std::process::id() {
                            record_app(
                                &mut result,
                                Device {
                                    id: format!("pid:{pid}:{start}"),
                                    name: format!("{file}  ·  {pid}"),
                                },
                                playing,
                            );
                        }
                    }
                }
            }
        }
        result.apps.sort_by_cached_key(|d| d.name.to_lowercase());
        result
            .paused_apps
            .sort_by_cached_key(|d| d.name.to_lowercase());
        Ok(result)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("Device scan failed"))?
}
pub(super) fn app_start(pid: u32) -> Option<u64> {
    apps::player_start(pid)
}

// One process tree may own active and inactive sessions on several devices.
// Any playing session wins, regardless of enumeration order.
fn record_app(devices: &mut Devices, app: Device, playing: bool) {
    if devices.apps.iter().any(|d| d.id == app.id) {
        return;
    }
    if playing {
        devices.paused_apps.retain(|d| d.id != app.id);
        devices.apps.push(app);
    } else if !devices.paused_apps.iter().any(|d| d.id == app.id) {
        devices.paused_apps.push(app);
    }
}

#[test]
fn active_session_wins_over_all_its_idle_helpers() {
    let app = Device {
        id: "pid:1234:5678".into(),
        name: "Music.exe".into(),
    };
    let mut devices = Devices::default();
    for playing in [false, false, true, true, false] {
        record_app(&mut devices, app.clone(), playing);
        assert_eq!(devices.apps.len() + devices.paused_apps.len(), 1);
    }
    assert!(devices.paused_apps.is_empty());
    assert_eq!(devices.apps[0].id, "pid:1234:5678");
}

fn stream(dev: &Device, dir: Direction) -> Result<AudioClient> {
    let mut client = if let Some(pid) = dev.app() {
        check_app(dev)?;
        let client = AudioClient::new_application_loopback_client(pid, true)?;
        // Activation is asynchronous in WASAPI. Drop the unused client if
        // the player was replaced during that call.
        check_app(dev)?;
        client
    } else {
        let device = DeviceEnumerator::new()?.get_device(dev.playback_id().unwrap_or(&dev.id))?;
        ensure!(
            matches!(device.get_state()?, DeviceState::Active),
            "Device disconnected"
        );
        device.get_iaudioclient()?
    };
    let format = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
    let mode = if dir == Direction::Render {
        StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 400000,
        }
    } else {
        StreamMode::PollingShared {
            autoconvert: true,
            buffer_duration_hns: 800000,
        }
    };
    client.initialize_client(&format, dir, mode, None)?;
    Ok(client)
}
pub(super) struct Source {
    _client: AudioClient,
    player: Option<apps::Player>,
    capture: AudioCaptureClient,
    buf: Vec<u8>,
    buffer: CaptureBuffer,
}

// Allow ordinary jitter, but don't replay the reserve after a pause longer
// than the 80 ms capture buffer. A paused loopback can stay open indefinitely.
const CAPTURE_GAP: Duration = Duration::from_millis(100);

#[derive(Default)]
struct CaptureBuffer {
    queue: VecDeque<Frame>,
    last_packet: Option<Instant>,
    gate: CaptureGate,
    primed: bool,
    phase: f32,
}
impl Source {
    pub(super) fn new(dev: &Device) -> Result<Self> {
        let player = dev
            .app()
            .map(|pid| apps::Player::open(pid).context("Player closed"))
            .transpose()?;
        let client = stream(dev, Direction::Capture)?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        Ok(Self {
            _client: client,
            player,
            capture,
            buf: vec![0; 9600 * 8],
            buffer: CaptureBuffer {
                queue: VecDeque::with_capacity(9600),
                ..Default::default()
            },
        })
    }
    pub(super) fn observe_gate(&mut self, open: bool) {
        // WASAPI packets remain on the device until the next poll.
        self.buffer.gate.closed |= !open;
    }
    pub(super) fn capture(&mut self, open: bool) -> Result<Option<CapturePacket>> {
        if let Some(player) = &self.player {
            ensure!(
                player.running(),
                "Player closed. Re-add the app to resume capture."
            );
        }
        self.buffer.poll(Instant::now(), open, |queue| {
            while self.capture.get_next_packet_size()?.unwrap_or(0) > 0 {
                let (n, _) = self.capture.read_from_device(&mut self.buf)?;
                if n == 0 {
                    break;
                }
                for f in self.buf[..n as usize * 8].as_chunks::<8>().0 {
                    queue.push_back([
                        f32::from_le_bytes(f[..4].try_into()?),
                        f32::from_le_bytes(f[4..].try_into()?),
                    ]);
                }
            }
            Ok(())
        })
    }
}

impl CaptureBuffer {
    fn poll(
        &mut self,
        now: Instant,
        open: bool,
        receive: impl FnOnce(&mut VecDeque<Frame>) -> Result<()>,
    ) -> Result<Option<CapturePacket>> {
        if self
            .last_packet
            .is_some_and(|last| now.duration_since(last) >= CAPTURE_GAP)
        {
            self.queue.clear();
            // Drop the stale prefix, but a closed gate still protects the
            // device packets that arrive with the next poll.
            self.gate.remaining = 0;
            self.phase = 0.;
            self.primed = false;
            self.last_packet = None;
        }
        let q = &mut self.queue;
        let before = q.len();
        receive(q)?;
        if q.len() > before {
            self.last_packet = Some(now);
        }
        if q.len() > N * 5 {
            let discard = q.len() - 2 * N;
            q.drain(..discard);
            self.gate.consume(discard);
        }
        self.gate.begin(open, q.len());
        if q.len() < N + 2 || (!self.primed && q.len() < N * 2) {
            self.primed = false;
            return Ok(None);
        }
        self.primed = true;
        // Independent USB clocks drift. Nudge the read rate to keep about one block in reserve.
        let step = 1. + ((q.len() as f32 - 960.) * 0.000001).clamp(-0.001, 0.001);
        let mut out = SILENCE;
        let mut blocked = 0;
        for f in &mut out {
            // A fractional frame depends on both samples at the front.
            blocked += usize::from(self.gate.remaining != 0);
            for (i, x) in f.iter_mut().enumerate() {
                *x = q[0][i] + (q[1][i] - q[0][i]) * self.phase
            }
            self.phase += step;
            while self.phase >= 1. {
                self.phase -= 1.;
                q.pop_front();
                self.gate.consume(1);
            }
        }
        Ok(Some(CapturePacket { raw: out, blocked }))
    }
}

#[cfg(test)]
mod capture_buffer_tests {
    use super::*;

    const OLD: Frame = [0.25, -0.25];
    const NEW: Frame = [-0.75, 0.75];

    fn poll(buffer: &mut CaptureBuffer, now: Instant, frame: Frame, n: usize) -> Option<Block> {
        buffer
            .poll(now, true, |queue| {
                queue.extend(std::iter::repeat_n(frame, n));
                Ok(())
            })
            .unwrap()
            .map(|packet| packet.raw)
    }

    #[test]
    fn queued_mute_keeps_raw_samples_but_excludes_them_on_reopen() -> Result<()> {
        for reserve in [N, N + 37, 2 * N] {
            let mut buf = CaptureBuffer::default();
            let mut tick = |open: bool, frames: usize, sample: Frame| {
                buf.poll(Instant::now(), open, |queue| {
                    queue.extend(std::iter::repeat_n(sample, frames));
                    Ok(())
                })
            };
            let muted = tick(false, N + reserve, OLD)?.unwrap();
            assert_eq!(muted.blocked, 0);
            assert_eq!(muted.raw, [OLD; N]);
            let mut fresh = false;
            for _ in 0..6 {
                let mut packet = tick(true, N, NEW)?.unwrap();
                if !fresh && packet.blocked > 0 {
                    assert!(packet.raw.iter().any(|&f| f != [0.; 2]));
                }
                packet.raw[..packet.blocked].fill([0.; 2]);
                assert!(packet.raw.iter().all(|&f| f == [0.; 2] || f == NEW));
                fresh |= packet.raw.contains(&NEW);
            }
            assert!(fresh);
        }
        Ok(())
    }

    #[test]
    fn a_gap_during_mute_keeps_the_gate_closed_until_the_first_new_packet() -> Result<()> {
        let mut buffer = CaptureBuffer::default();
        let start = Instant::now();
        let mut tick = |ms: u64, open, value, n| {
            buffer.poll(start + Duration::from_millis(ms), open, |queue| {
                queue.extend(std::iter::repeat_n(value, n));
                Ok(())
            })
        };
        assert!(tick(0, false, OLD, 2 * N)?.is_some());
        for ms in [10, 30, 60, 90] {
            assert!(tick(ms, false, OLD, 0)?.is_none());
        }
        assert!(tick(100, true, OLD, N)?.is_none());
        let first = tick(110, true, NEW, N)?.unwrap();
        assert_eq!(first.raw, [OLD; N]);
        assert_eq!(first.blocked, N);
        let second = tick(120, true, NEW, N)?.unwrap();
        assert_eq!(second.raw, [NEW; N]);
        assert_eq!(second.blocked, 0);
        Ok(())
    }

    #[test]
    fn short_jitter_preserves_the_reserve_and_clock_correction() {
        let mut buffer = CaptureBuffer::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(poll(&mut buffer, start, OLD, 9 * N / 4), Some([OLD; N]));
        assert_eq!(poll(&mut buffer, at(10), OLD, 0), Some([OLD; N]));
        let phase = buffer.phase;
        assert!(phase > 0.);
        assert!(poll(&mut buffer, at(20), OLD, 0).is_none());
        assert_eq!(buffer.phase, phase);
        let resumed = poll(&mut buffer, at(30), NEW, 7 * N / 4).unwrap();
        assert_eq!(resumed[0], OLD);
        assert_eq!(resumed[N - 1], NEW);
    }

    #[test]
    fn a_long_gap_discards_stale_frames_before_repriming() {
        for idle_polls in [false, true] {
            let mut buffer = CaptureBuffer::default();
            let start = Instant::now();
            assert_eq!(poll(&mut buffer, start, OLD, 9 * N / 4), Some([OLD; N]));
            if idle_polls {
                for ms in [10, 20, 60, 90] {
                    poll(&mut buffer, start + Duration::from_millis(ms), OLD, 0);
                }
            }
            assert!(!buffer.queue.is_empty());
            assert!(buffer.phase > 0.);
            let resume = start + CAPTURE_GAP;
            assert!(poll(&mut buffer, resume, NEW, 3 * N / 2).is_none());
            assert_eq!(buffer.queue.len(), 3 * N / 2);
            assert_eq!(buffer.phase, 0.);
            assert!(!buffer.primed);
            assert_eq!(
                poll(&mut buffer, resume + Duration::from_millis(10), NEW, N / 2),
                Some([NEW; N])
            );
        }
    }
}

fn queue_playback(queue: &mut VecDeque<Frame>, block: &Block) -> WriteStatus {
    queue.extend(block);
    if queue.len() > 5 * N {
        queue.drain(..N);
        WriteStatus::EvictedOldest
    } else {
        WriteStatus::Continuous
    }
}

#[test]
fn playback_queue_reports_a_dropped_block_without_losing_the_new_write() {
    let mut queue = VecDeque::with_capacity(8 * N);
    for value in 1..=5 {
        assert_eq!(
            queue_playback(&mut queue, &[[value as f32; 2]; N]),
            WriteStatus::Continuous
        );
    }
    assert_eq!(queue.len(), 5 * N);
    assert_eq!(queue.front(), Some(&[1.; 2]));
    assert_eq!(
        queue_playback(&mut queue, &[[6.; 2]; N]),
        WriteStatus::EvictedOldest
    );
    assert_eq!(queue.len(), 5 * N);
    assert_eq!(queue.front(), Some(&[2.; 2]));
    assert_eq!(queue.back(), Some(&[6.; 2]));

    // The render client can consume a partial block between writes.
    queue.drain(..N - 1);
    assert_eq!(
        queue_playback(&mut queue, &[[7.; 2]; N]),
        WriteStatus::EvictedOldest
    );
    assert_eq!(queue.len(), 4 * N + 1);
    assert_eq!(queue.front(), Some(&[3.; 2]));
    queue.pop_front();
    assert_eq!(
        queue_playback(&mut queue, &[[8.; 2]; N]),
        WriteStatus::Continuous
    );
    assert_eq!(queue.front(), Some(&[4.; 2]));
    assert_eq!(queue.back(), Some(&[8.; 2]));
}

pub(super) struct Sink {
    client: AudioClient,
    render: AudioRenderClient,
    event: Handle,
    queue: VecDeque<Frame>,
}
impl Sink {
    pub(super) fn new(d: &Device) -> Result<Self> {
        let client = stream(d, Direction::Render)?;
        let event = client.set_get_eventhandle()?;
        let render = client.get_audiorenderclient()?;
        client.start_stream()?;
        Ok(Self {
            client,
            render,
            event,
            queue: VecDeque::with_capacity(8 * N),
        })
    }
    pub(super) fn period(&self) -> usize {
        N
    }
    pub(super) fn write(&mut self, b: &Block, _master_period: usize) -> Result<WriteStatus> {
        let status = queue_playback(&mut self.queue, b);
        let mut space = self.client.get_available_space_in_frames()? as usize;
        let mut buf = [0u8; N * 8];
        while space > 0 && !self.queue.is_empty() {
            let count = space.min(N).min(self.queue.len());
            for (slot, frame) in buf
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(self.queue.drain(..count))
            {
                slot[..4].copy_from_slice(&frame[0].to_le_bytes());
                slot[4..].copy_from_slice(&frame[1].to_le_bytes());
            }
            self.render.write_to_device(&buf[..count * 8], None)?;
            space -= count;
        }
        Ok(status)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MasterChange {
    Mute(bool),
    Level(f32),
}

fn apply_master_changes<E>(
    volume: Option<f32>,
    mute: Option<bool>,
    mut set: impl FnMut(MasterChange) -> Result<(), E>,
) -> Result<(), E> {
    // Mute before changing the level and only unmute once the level write succeeds.
    if mute == Some(true) {
        set(MasterChange::Mute(true))?;
    }
    if let Some(percent) = volume {
        set(MasterChange::Level(percent / 100.))?;
    }
    if mute == Some(false) {
        set(MasterChange::Mute(false))?;
    }
    Ok(())
}

fn master(dev: &wasapi::Device, volume: Option<f32>, mute: Option<bool>) -> Result<Volume> {
    use ::windows::Win32::{
        Media::Audio::Endpoints::IAudioEndpointVolume, System::Com::CLSCTX_ALL,
    };
    // SAFETY: This worker owns a live COM apartment and device. The optional event context is null.
    unsafe {
        let endpoint: IAudioEndpointVolume = dev.as_immdevice().Activate(CLSCTX_ALL, None)?;
        apply_master_changes(volume, mute, |change| match change {
            MasterChange::Mute(m) => endpoint.SetMute(m, std::ptr::null()),
            MasterChange::Level(n) => endpoint.SetMasterVolumeLevelScalar(n, std::ptr::null()),
        })?;
        Ok(Volume {
            percent: (100. * endpoint.GetMasterVolumeLevelScalar()?).round(),
            mute: endpoint.GetMute()?.as_bool(),
        })
    }
}
pub fn set_volume(id: String, volume: Option<f32>, mute: Option<bool>) -> Result<Volume> {
    thread::spawn(move || {
        init()?;
        let dev = DeviceEnumerator::new()?.get_device(&id)?;
        ensure!(
            dev.get_direction() == Direction::Render,
            "Choose a playback device"
        );
        master(&dev, volume, mute)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("Volume worker failed"))?
}
pub fn init() -> Result<()> {
    wasapi::initialize_mta().ok()?;
    Ok(())
}
pub fn pressed(key: u8) -> bool {
    // SAFETY: GetAsyncKeyState accepts a virtual key code, no pointers.
    key != 0 && unsafe { GetAsyncKeyState(i32::from(key)) } < 0
}
impl Sink {
    pub(super) fn wait(&self) -> Result<bool> {
        if self.client.get_current_padding()? >= N as u32 * 2 {
            self.event
                .wait_for_event(500)
                .context("Main output stalled")?;
            return Ok(true);
        }
        Ok(false)
    }
}
#[cfg(test)]
mod windows_controls_order {
    use super::{MasterChange, MasterChange::*, apply_master_changes};

    fn check(
        volume: Option<f32>,
        mute: Option<bool>,
        expected: &[MasterChange],
        fail: Option<MasterChange>,
    ) {
        let mut calls = Vec::new();
        let result = apply_master_changes(volume, mute, |change| {
            calls.push(change);
            if Some(change) == fail {
                Err(change)
            } else {
                Ok(())
            }
        });
        assert_eq!(calls, expected);
        assert_eq!(result.err(), fail);
    }

    #[test]
    fn mute_before_level_and_unmute_after_level() {
        check(Some(25.), Some(true), &[Mute(true), Level(0.25)], None);
        check(Some(25.), Some(false), &[Level(0.25), Mute(false)], None);
    }

    #[test]
    fn stop_at_the_first_error_and_propagate_either_failure() {
        for (mute, first, second) in [
            (true, Mute(true), Level(0.25)),
            (false, Level(0.25), Mute(false)),
        ] {
            check(Some(25.), Some(mute), &[first], Some(first));
            check(Some(25.), Some(mute), &[first, second], Some(second));
        }
    }

    #[test]
    fn single_setters_and_read_only() {
        check(Some(75.), None, &[Level(0.75)], None);
        check(None, Some(true), &[Mute(true)], None);
        check(None, Some(false), &[Mute(false)], None);
        check(None, None, &[], None);
    }
}

#[cfg(test)]
mod hardware_tests {
    use super::*;
    #[test]
    #[ignore = "reads the default Windows playback endpoint without sending audio"]
    fn speaker_capture() {
        init().unwrap();
        let dev = DeviceEnumerator::new()
            .unwrap()
            .get_default_device(Direction::Render)
            .unwrap();
        let id = dev.get_id().unwrap();
        let d = scan().unwrap();
        assert!(d.volumes.contains_key(&id));
        let loopback = d
            .loopbacks()
            .into_iter()
            .find(|d| d.playback_id() == Some(&id))
            .unwrap();
        let mut capture = Source::new(&loopback).unwrap();
        for _ in 0..15 {
            thread::sleep(std::time::Duration::from_millis(10));
            assert!(
                capture
                    .read()
                    .unwrap()
                    .iter()
                    .flatten()
                    .all(|x| x.is_finite())
            );
        }
    }
    #[test]
    #[ignore = "briefly opens local microphones with a muted cable output"]
    fn hardware() {
        wasapi::initialize_mta().ok().unwrap();
        for dir in [Direction::Capture, Direction::Render] {
            let d = DeviceEnumerator::new()
                .unwrap()
                .get_default_device(dir)
                .unwrap();
            eprintln!("Default {dir:?} = {}", d.get_friendlyname().unwrap());
        }
        let d = scan().unwrap();
        let mut s = Session::default();
        s.add_bus(d.outputs.iter().find(|d| d.cable()).unwrap().clone());
        let headphones = d
            .outputs
            .into_iter()
            .find(|d| d.name.contains("Headphones"))
            .unwrap();
        s.add_bus(headphones.clone());
        s.reference = Some(headphones);
        s.outputs[0].mute = true;
        s.outputs[1].mute = true;
        for mic in d.inputs.into_iter().filter(|x| !x.cable()) {
            s.inputs.push(Channel::new(mic, 2))
        }
        assert!(s.inputs.len() >= 2);
        s.inputs[0]
            .stages
            .iter_mut()
            .find(|f| f.kind == Fx::Echo)
            .unwrap()
            .on = true;
        let mut backup = Channel::new(Device::default(), 2);
        backup.fallback = Some(s.inputs[0].source.clone());
        s.inputs.push(backup);
        let e = start(s, None);
        for _ in 0..25 {
            let m = e
                .report
                .recv_timeout(std::time::Duration::from_secs(6))
                .unwrap()
                .unwrap();
            assert_eq!(m.outputs, [0., 0.]);
            assert!(m.inputs.last().unwrap().backup);
        }
    }
}

#[cfg(test)]
mod cable_test {
    use super::*;
    #[test]
    #[ignore = "sends a quiet 1 kHz test tone to VB-CABLE only"]
    fn round_trip() {
        let devices = scan().unwrap();
        wasapi::initialize_mta().ok().unwrap();
        let mut source = Source::new(
            devices
                .inputs
                .iter()
                .find(|d| d.name.starts_with("CABLE Output"))
                .unwrap(),
        )
        .unwrap();
        let mut sink = Sink::new(
            devices
                .outputs
                .iter()
                .find(|d| d.name.starts_with("CABLE Input"))
                .unwrap(),
        )
        .unwrap();
        let mut best = 0f32;
        let mut app = Source::new(&Device {
            id: test_player_id(),
            name: "Test".into(),
        })
        .unwrap();
        let mut app_peak = 0f32;
        for i in 0..70 {
            while sink.client.get_current_padding().unwrap() > N as u32 {
                sink.event.wait_for_event(500).unwrap()
            }
            let mut block = SILENCE;
            if (5..50).contains(&i) {
                for (j, f) in block.iter_mut().enumerate() {
                    *f = [0.01 * (j as f32 * std::f32::consts::TAU / 48.).sin(); 2]
                }
            }
            sink.write(&block, N).unwrap();
            app_peak = app_peak.max(peak(&app.read().unwrap()));
            let b = source.read().unwrap();
            let mut bins = [0f32; 2];
            for (j, f) in b.iter().enumerate() {
                let (s, c) = (j as f32 * std::f32::consts::TAU / 48.).sin_cos();
                bins[0] += s * f[0];
                bins[1] += c * f[0];
            }
            best = best.max(bins[0].hypot(bins[1]) * 2. / N as f32);
        }
        eprintln!("Received peak {best}");
        assert!(best > 0.0001);
        assert!(app_peak > 0.0001);
    }
}

#[cfg(test)]
mod virtual_mic_tests {
    use super::*;

    // Read from the same Windows endpoint as a calling app. Keep only the peak.
    #[test]
    #[ignore = "requires a connected Faderbird Mic in standby"]
    fn standby_capture() {
        assert!(
            capture_peak(80) < 0.00001,
            "Stop the mix before testing standby"
        );
    }

    #[test]
    #[ignore = "requires a live mix with an audible input"]
    fn live_capture() {
        assert!(capture_peak(350) > 0.0001, "Faderbird Mic returned silence");
    }

    fn capture_peak(intervals: usize) -> f32 {
        wasapi::initialize_mta().ok().unwrap();
        let e = DeviceEnumerator::new().unwrap();
        let devices = e.get_device_collection(Direction::Capture).unwrap();
        let dev = (&devices)
            .into_iter()
            .flatten()
            .find(|d| d.get_friendlyname().is_ok_and(|s| s.contains(NAME)))
            .expect("Faderbird Mic is not attached");
        let device = Device {
            id: dev.get_id().unwrap(),
            name: dev.get_friendlyname().unwrap(),
        };
        let client = stream(&device, Direction::Capture).unwrap();
        let capture = client.get_audiocaptureclient().unwrap();
        client.start_stream().unwrap();
        let mut data = vec![0; 8 * 9600];
        let mut count = 0;
        let mut peak = 0f32;
        for _ in 0..intervals {
            std::thread::sleep(std::time::Duration::from_millis(10));
            while capture.get_next_packet_size().unwrap().unwrap_or_default() > 0 {
                let (n, _) = capture.read_from_device(&mut data).unwrap();
                if n == 0 {
                    break;
                }
                count += n;
                for sample in data[..n as usize * 8].as_chunks::<4>().0 {
                    let value = f32::from_le_bytes(*sample);
                    assert!(value.is_finite());
                    peak = peak.max(value.abs());
                }
            }
        }
        client.stop_stream().unwrap();
        eprintln!(
            "{} returned {count} stereo frames, peak {peak:.6}",
            device.name
        );
        assert!(count > 12000);
        assert!(!scan().unwrap().inputs.contains(&device));
        peak
    }
}
