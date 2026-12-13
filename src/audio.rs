use crate::{
    dsp::*,
    microphone::Feed,
    model::{Bus, Channel, Device, Fx, Session},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::Arc,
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
mod capture;
use backend::{Sink, Source};
pub use backend::{scan, set_volume};
use capture::{Capture, Path};

#[derive(Clone, Copy, serde::Serialize)]
pub struct Volume {
    pub percent: f32,
    pub mute: bool,
}
#[derive(Default)]
pub struct Devices {
    pub inputs: Vec<Device>,
    pub outputs: Vec<Device>,
    pub apps: Vec<Device>,
    pub volumes: std::collections::BTreeMap<String, Volume>,
}
impl Devices {
    pub fn loopbacks(&self) -> Vec<Device> {
        if !cfg!(all(windows, not(feature = "portable"))) {
            return vec![];
        }
        self.outputs
            .iter()
            .filter(|d| !d.cable() && !d.name.contains("16ch"))
            .map(Device::loopback)
            .collect()
    }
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
                feed.context("Wait for VoxArc Mic or retry in Routing")?
                    .writer(),
            ))
        } else {
            Ok(Self::Playback(Sink::new(d)?))
        }
    }
    fn write(&mut self, block: &Block, master_period: usize) -> Result<()> {
        match self {
            Self::Playback(sink) => sink.write(block, master_period),
            #[cfg(windows)]
            Self::Virtual(writer) => {
                writer.write(block);
                Ok(())
            }
        }
    }
}
impl Source {
    fn read(&mut self) -> Result<Block> {
        Ok(self.packet()?.unwrap_or(SILENCE))
    }
}
struct Input {
    capture: Capture<Source>,
    fx: Chain,
    block: Block,
    raw: f32,
    processed: f32,
}
impl Input {
    fn new(c: &Channel) -> Result<Self> {
        Ok(Self {
            capture: Capture::new(c, Instant::now(), Source::new)?,
            fx: Chain::new(c)?,
            block: SILENCE,
            raw: 0.,
            processed: 0.,
        })
    }
    fn tick(&mut self, c: &Channel, solo: bool, reference: &Block) -> Result<bool> {
        let before = self.capture.path;
        self.block = self
            .capture
            .read(c, Instant::now(), Source::new, Source::packet)?;
        if self.capture.path == Path::Offline {
            return Ok(false);
        }
        if self.capture.path != before {
            self.fx.reset_capture(c);
        }
        self.raw = peak(&self.block);
        self.fx.run(c, &mut self.block, reference)?;
        self.processed = peak(&self.block);
        let pressed = backend::pressed(c.key);
        let audible = c.audible(solo, pressed);
        if !audible {
            self.block = SILENCE
        }
        Ok(audible)
    }
}
// One envelope per output. A loud left sample must attenuate both channels equally.
struct Ceiling(f32);
impl Default for Ceiling {
    fn default() -> Self {
        Self(1.)
    }
}
impl Ceiling {
    fn mix<'a>(&mut self, bus: &Bus, sources: impl Iterator<Item = (&'a Block, f32)>) -> Block {
        let mut out = SILENCE;
        if bus.mute {
            self.0 = 1.;
            return out;
        }
        for (block, db) in sources {
            let scale = amp(db);
            for (y, x) in out.iter_mut().flatten().zip(block.iter().flatten()) {
                *y += x * scale
            }
        }
        let gain = amp(bus.gain);
        let recovery = 1. - (-1f32 / (48. * 85.)).exp();
        for frame in &mut out {
            let peak = frame[0].abs().max(frame[1].abs()) * gain;
            self.0 = (self.0 + recovery * (1. - self.0)).min(0.988 / peak.max(0.988));
            for y in frame {
                *y *= gain * self.0
            }
        }
        out
    }
}

#[derive(Default, Clone)]
pub struct InputMeter {
    pub capture_error: Option<Arc<str>>,
    pub raw: f32,
    pub processed: f32,
    pub peak: f32,
    pub gate_open: bool,
    pub backup: bool,
    pub offline: bool,
    pub audible: bool,
    pub levels: StageLevels,
}
#[derive(Default, Clone)]
pub struct Meters {
    // Compare reports with the same topology that caused the worker to
    // open these devices. Only the setup snapshot is shared across reports.
    setup: Arc<Session>,
    pub controls: Vec<std::sync::Arc<[(u32, String, f32)]>>,
    pub inputs: Vec<InputMeter>,
    pub outputs: Vec<f32>,
    pub loudness: Vec<crate::signal::Loudness>,
    pub frames: u64,
}
impl Meters {
    fn for_session(s: &Session) -> Self {
        Self {
            setup: Arc::new(s.clone()),
            inputs: vec![InputMeter::default(); s.inputs.len()],
            outputs: vec![0.; s.outputs.len()],
            loudness: vec![Default::default(); s.outputs.len()],
            ..Default::default()
        }
    }
    pub fn matches(&self, s: &Session) -> bool {
        topology(&self.setup, s)
    }
}
pub struct Engine {
    pub update: Sender<Session>,
    pub report: Receiver<Result<Meters>>,
    worker: thread::JoinHandle<()>,
}
impl Engine {
    // Dropping both channels requests shutdown and releases blocked sends.
    // The UI only polls completion; device teardown can block indefinitely.
    pub fn retire(self) -> thread::JoinHandle<()> {
        self.worker
    }
}
pub fn start(session: Session, feed: Option<Arc<Feed>>) -> Engine {
    let (update, rx) = mpsc::channel();
    let (tx, report) = mpsc::sync_channel(4);
    let worker = thread::Builder::new()
        .name("VoxArc mixer".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            if let Err(e) = run(session, rx, &tx, feed) {
                let _ = tx.send(Err(e));
            }
        })
        .expect("audio worker");
    Engine {
        update,
        report,
        worker,
    }
}
fn topology(a: &Session, b: &Session) -> bool {
    a.inputs.len() == b.inputs.len()
        && a.outputs.len() == b.outputs.len()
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
fn run(
    mut s: Session,
    rx: Receiver<Session>,
    tx: &SyncSender<Result<Meters>>,
    feed: Option<Arc<Feed>>,
) -> Result<()> {
    backend::init()?;
    'setup: loop {
        ensure!(!s.playback_cycle(), "Playback would feed back into itself");
        ensure!(
            !s.inputs.is_empty() && !s.outputs.is_empty(),
            "Select at least one input and one output in Routing"
        );
        let mut reference = if s.inputs.iter().any(|c| c.active(Fx::Echo)) {
            Some(
                Source::new(
                    s.reference
                        .as_ref()
                        .context("Choose an echo reference in Routing")?,
                )
                .context("Echo reference")?,
            )
        } else {
            None
        };
        let mut inputs = s
            .inputs
            .iter()
            .map(|ch| Input::new(ch).with_context(|| ch.source.name.clone()))
            .collect::<Result<Vec<_>>>()?;
        let mut sinks = s
            .outputs
            .iter()
            .map(|b| {
                Destination::new(&b.device, feed.as_ref()).with_context(|| b.device.name.clone())
            })
            .collect::<Result<Vec<_>>>()?;
        let master = s.main_output().context("Choose an output in Routing")?;
        let mut meters = (0..sinks.len())
            .map(|_| crate::signal::Analyzer::new())
            .collect::<Result<Vec<_>>>()?;
        let mut ceilings: Vec<_> = (0..sinks.len()).map(|_| Ceiling::default()).collect();
        let mut stats = Meters {
            controls: inputs.iter().map(|i| i.fx.controls().into()).collect(),
            ..Meters::for_session(&s)
        };
        loop {
            loop {
                match rx.try_recv() {
                    Ok(next) => {
                        let same = topology(&s, &next);
                        s = next;
                        if !same {
                            continue 'setup;
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            let master_period = match &mut sinks[master] {
                #[cfg(windows)]
                Destination::Virtual(writer) => {
                    writer.pace();
                    N
                }
                Destination::Playback(sink) => {
                    if sink.wait()? {
                        continue;
                    }
                    sink.period()
                }
            };
            let far = if let Some(r) = &mut reference {
                r.read()?
            } else {
                SILENCE
            };
            let solo = s.inputs.iter().any(|c| c.solo);
            for ((input, c), m) in inputs.iter_mut().zip(&s.inputs).zip(&mut stats.inputs) {
                let audible = input
                    .tick(c, solo, &far)
                    .with_context(|| c.source.name.clone())?;
                if input.capture.path == Path::Offline {
                    *m = InputMeter {
                        offline: true,
                        capture_error: input.capture.error().cloned(),
                        ..Default::default()
                    };
                    continue;
                }
                let backup = input.capture.path == Path::Backup;
                if m.backup != backup || m.offline {
                    *m = InputMeter {
                        backup,
                        ..Default::default()
                    };
                }
                m.capture_error = input.capture.error().cloned();
                m.audible = audible;
                m.raw = input.raw.max(m.raw * 0.94);
                m.processed = input.processed.max(m.processed * 0.94);
                m.peak = if m.audible {
                    peak(&input.block).max(m.peak * 0.94)
                } else {
                    0.
                };
                m.gate_open = c.active(Fx::Gate) && input.fx.open;
                for (window, block) in m.levels.iter_mut().zip(&input.fx.levels) {
                    window.before = window.before.max(block.before);
                    window.after = window.after.max(block.after);
                    window.reduction_db = window.reduction_db.max(block.reduction_db);
                }
            }
            for (i, (sink, bus)) in sinks.iter_mut().zip(&s.outputs).enumerate() {
                let block = ceilings[i].mix(
                    bus,
                    inputs
                        .iter()
                        .zip(&s.inputs)
                        .filter(|(_, ch)| ch.sends[i])
                        .map(|(x, ch)| (&x.block, ch.send_gain[i])),
                );
                stats.loudness[i] = meters[i].push(&block, ceilings[i].0)?;
                stats.outputs[i] = peak(&block).max(stats.outputs[i] * 0.94);
                sink.write(&block, master_period)
                    .with_context(|| bus.device.name.clone())?;
            }
            stats.frames += N as u64;
            if stats.frames.is_multiple_of(4 * N as u64) {
                let _ = tx.try_send(Ok(stats.clone()));
                for input in &mut stats.inputs {
                    input.levels = StageLevels::default()
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
    let mut s = State::init();
    s.session = Session::default();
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
        report: mpsc::channel().1,
        worker: thread::spawn(|| {}),
    });
    s.waiting = Some(mpsc::channel().1);
    s.reads_mic = true;
    s.begin_refresh();
    assert!(s.feedback(&s.session));
    assert_eq!(changes.try_recv().unwrap().inputs[0].sends, [false, true]);
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Refreshing");
    s.session.inputs[0].gain = -6.;
    s.changed();
    s.save = None;
    let edited = changes.try_recv().unwrap();
    assert_eq!(edited.inputs[0].gain, -6.);
    assert_eq!(edited.inputs[0].sends, [false, true]);
    s.waiting = None;
    s.nv.devices = physical;
    s.update_live();
    let restored = changes.try_recv().unwrap();
    assert_eq!(restored.inputs[0].gain, -6.);
    assert_eq!(restored.inputs[0].sends, [true, true]);
}

#[test]
fn check_signal_separates_a_quiet_input_from_a_loud_mix() {
    let mut s = crate::State::init();
    s.session = Session::default();
    s.session.add_bus(Device::virtual_mic());
    s.session.inputs.push(Channel::new(Device::default(), 1));
    s.engine = Some(Engine {
        update: mpsc::channel().0,
        report: mpsc::channel().1,
        worker: thread::spawn(|| {}),
    });
    s.meters = Meters::for_session(&s.session);
    s.meters.frames = N as u64;
    s.meters.outputs[0] = 0.9;
    s.meters.inputs[0].audible = true;
    let reading = crate::signal::report(&s, 0);
    let route = &reading["routes"][0];
    assert_eq!(route["passing"], true);
    assert_eq!(route["signal_present"], false);
    assert_eq!(route["status"], "Input quiet");
    assert!(route["mix_peak_db"].as_f64().unwrap() > -1.);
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
    s.session.inputs[0].mute = true;
    assert!(!crate::signal::route(&s, 0, 0).passing);
    s.session.inputs[0].sends[0] = false;
    assert_eq!(crate::signal::route(&s, 0, 0).label, "Send off");
}

#[test]
fn meter_reports_follow_devices_across_live_routing_edits() {
    let mut s = crate::State::init();
    s.waiting = None;
    s.session = Session::default();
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
        update: mpsc::channel().0,
        report,
        worker: thread::spawn(|| {}),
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
    fresh.inputs[0].backup = true;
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
