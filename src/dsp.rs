use crate::model::{Channel, Fx, Fx::*, Stage};
use anyhow::{Context, Result, ensure};
use sonora::{AudioProcessing, Config, StreamConfig};
use std::f32::consts::TAU;
use vst3_host::{AudioBuffers, Plugin as Vst};

pub const N: usize = 480;
pub type Frame = [f32; 2];
pub type Block = [Frame; N];
pub const SILENCE: Block = [[0.; 2]; N];
pub fn amp(db: f32) -> f32 {
    10f32.powf(db / 20.)
}
pub const LEVEL_READOUT_MIN: f32 = 0.00001;
pub fn db(x: f32) -> f32 {
    20. * x.max(LEVEL_READOUT_MIN).log10()
}
pub fn readout_db(x: f32) -> Option<f32> {
    (x >= LEVEL_READOUT_MIN).then(|| db(x))
}
pub fn peak(x: &Block) -> f32 {
    // Independent lanes let the compiler vectorize the comparisons. Starting
    // at +0 and selecting only larger magnitudes keeps NaNs out of each lane.
    const LANES: usize = 16;
    let (chunks, tail) = x.as_flattened().as_chunks::<LANES>();
    let mut peaks = [0f32; LANES];
    for chunk in chunks {
        for (p, s) in peaks.iter_mut().zip(chunk) {
            let sample = s.abs();
            *p = if sample > *p { sample } else { *p };
        }
    }
    peaks
        .into_iter()
        .chain(tail.iter().map(|s| s.abs()))
        .fold(0., f32::max)
}
fn coeff(ms: f32) -> f32 {
    1. - (-1. / (48. * ms)).exp()
}
fn smooth(x: &mut f32, target: f32, k: f32) {
    *x += k * (target - *x)
}
fn finite_or_zero(x: f32) -> f32 {
    if x.is_finite() { x } else { 0. }
}
fn mono_sample([left, right]: Frame, gain: f32) -> f32 {
    // A bad channel must not erase its healthy partner in the downmix.
    finite_or_zero((finite_or_zero(left) + finite_or_zero(right)) * 0.5 * gain)
}
fn blend_insert(mut dry: f32, sample: f32, wet: f32) -> f32 {
    smooth(&mut dry, finite_or_zero(sample), wet);
    finite_or_zero(dry)
}
// Stop recursive tails at -400 dBFS, well before subnormal rounding can
// stall decay. Clean state once per block except for delay-line writes.
const STATE_FLOOR: f32 = 1e-20;
fn flush_tiny(x: f32) -> f32 {
    if x.abs() < STATE_FLOOR { 0. } else { x }
}
fn level(f: Frame) -> f32 {
    f[0].abs().max(f[1].abs())
}

#[derive(Default, Clone, Copy)]
struct Biquad {
    z1: Frame,
    z2: Frame,
}
impl Biquad {
    fn design(hz: f32, q: f32, gain: f32) -> (f32, f32, f32) {
        let (sin, cos) = (TAU * hz / 48000.).sin_cos();
        (cos, sin / (2. * q), amp(gain * 0.5))
    }
    fn filter(&mut self, b: &mut Block, kind: Fx, hz: f32, q: f32, gain: f32) {
        let start = *self;
        let input = *b;
        self.process::<false>(b, kind, hz, q, gain);
        // A non-finite y reaches z1 immediately. A bad z2 reaches it on the
        // next sample. Since z1 stays non-finite until reset, we can check
        // once per block and replay only damaged blocks.
        if self.z1.iter().chain(&self.z2).any(|x| !x.is_finite()) {
            *self = start;
            *b = input;
            self.process::<true>(b, kind, hz, q, gain);
        }
        self.flush_tiny_state();
    }
    // Audio EQ Cookbook, transposed direct form II.
    fn process<const CHECKED: bool>(
        &mut self,
        b: &mut Block,
        kind: Fx,
        hz: f32,
        q: f32,
        gain: f32,
    ) {
        let (cos, alpha, a) = Self::design(hz, q, gain);
        let (u, v, w) = match kind {
            HighPass => ((1. + cos) * 0.5, -(1. + cos), (1. + cos) * 0.5),
            LowPass => ((1. - cos) * 0.5, 1. - cos, (1. - cos) * 0.5),
            _ => (1. + alpha * a, -2. * cos, 1. - alpha * a),
        };
        let norm = (1. + alpha / a).recip();
        for frame in b {
            for (i, x) in frame.iter_mut().enumerate() {
                let y = u * norm * *x + self.z1[i];
                self.z1[i] = (v * *x + 2. * cos * y) * norm + self.z2[i];
                self.z2[i] = (w * *x - (1. - alpha / a) * y) * norm;
                *x = y;
                // The feedback products can overflow while y is still finite.
                // Drop that sample before it can poison the next stage.
                if CHECKED && (!self.z1[i].is_finite() || !self.z2[i].is_finite()) {
                    self.z1[i] = 0.;
                    self.z2[i] = 0.;
                    *x = 0.;
                }
            }
        }
    }
    fn flush_tiny_state(&mut self) {
        // Keep both state values of a ringing channel together.
        for (a, b) in self.z1.iter_mut().zip(&mut self.z2) {
            if a.abs() < STATE_FLOOR && b.abs() < STATE_FLOOR {
                *a = 0.;
                *b = 0.;
            }
        }
    }
}

/// Combined EQ gain in dB at a frequency in Hz, independent of input level and bypass.
pub fn eq_response(values: &[f32]) -> impl Fn(f32) -> f32 {
    let bands: Vec<_> = values
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[hz, gain, q]| Biquad::design(hz, q, gain))
        .collect();
    move |hz| {
        let (sin, cos) = (TAU * hz / 48000.).sin_cos();
        // Evaluate each peaking filter on the unit circle. Squared magnitudes
        // avoid complex arithmetic, and gains in dB add across the cascade.
        bands
            .iter()
            .map(|&(center, alpha, a)| {
                let x = (cos - center).powi(2);
                let y = alpha * sin;
                10. * ((x + (y * a).powi(2)) / (x + (y / a).powi(2))).log10()
            })
            .sum()
    }
}

struct Insert {
    plugin: Vst,
    audio: AudioBuffers,
    applied: std::collections::BTreeMap<u32, f32>,
}
impl Insert {
    fn open(c: &Channel) -> Result<Self> {
        let path = c
            .plugin
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Choose a VST3 effect first"))?;
        ensure!(
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("vst3")),
            "Select a VST3 bundle"
        );
        let mut plugin = vst3_host::simple::load_plugin_with_settings(path, 48000., N)?;
        plugin.start_processing()?;
        Ok(Self {
            plugin,
            applied: Default::default(),
            audio: AudioBuffers::new(2, 2, N, 48000.),
        })
    }
    fn run(&mut self, b: &mut Block, wet: f32, ch: &Channel) -> Result<()> {
        for (&id, &value) in &ch.controls {
            if self.applied.get(&id) != Some(&value) {
                self.plugin.set_parameter(id, value.clamp(0., 1.) as f64)?;
                self.applied.insert(id, value);
            }
        }
        self.audio.clear();
        for (i, f) in b.iter().enumerate() {
            for (j, x) in f.iter().enumerate() {
                self.audio.inputs[j][i] = *x
            }
        }
        self.plugin.process_audio(&mut self.audio)?;
        for (i, f) in b.iter_mut().enumerate() {
            for (j, x) in f.iter_mut().enumerate() {
                *x = blend_insert(*x, self.audio.outputs[j][i], wet)
            }
        }
        Ok(())
    }
}
fn speech(echo: bool) -> AudioProcessing {
    AudioProcessing::builder()
        .config(Config {
            echo_canceller: echo.then(Default::default),
            noise_suppression: (!echo).then(Default::default),
            ..Default::default()
        })
        .capture_config(StreamConfig::new(48000, 2))
        .render_config(StreamConfig::new(48000, 1))
        .build()
}
fn enhance(
    ap: &mut AudioProcessing,
    b: &mut Block,
    reference: Option<(&Block, i32)>,
) -> Result<()> {
    if let Some((r, delay)) = reference {
        let far = r.map(|f| mono_sample(f, 1.));
        ap.process_render_f32(&[&far], &mut [&mut [0.; N]])?;
        ap.set_stream_delay_ms(delay)?;
    }
    let (mut l, mut r) = ([0.; N], [0.; N]);
    ap.process_capture_f32(&[&b.map(|f| f[0]), &b.map(|f| f[1])], &mut [&mut l, &mut r])?;
    for (i, f) in b.iter_mut().enumerate() {
        *f = [l[i], r[i]]
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Live,
    MeterOnly,
    // Keep draining effects with internal buffers until fresh input arrives.
    AwaitingInput,
}
impl Output {
    // The live processor must never see blocked speech, and its residual
    // output must never enter the downstream effects while it drains.
    fn process_live(
        self,
        b: &mut Block,
        process: impl FnOnce(&mut Block) -> Result<()>,
    ) -> Result<()> {
        if self == Self::Live {
            process(b)
        } else {
            let mut silence = SILENCE;
            process(&mut silence)
        }
    }
}

// Sonora owns overlap buffers with no allocation-free reset. Keep blocked
// samples in an independent meter path and advance the live path with silence.
struct Speech {
    live: AudioProcessing,
    meter: AudioProcessing,
    meter_drain: u8,
}
impl Speech {
    fn new(echo: bool) -> Self {
        Self {
            live: speech(echo),
            meter: speech(echo),
            meter_drain: 0,
        }
    }
    fn run(
        &mut self,
        b: &mut Block,
        reference: Option<(&Block, i32)>,
        output: Output,
    ) -> Result<()> {
        output.process_live(b, |input| enhance(&mut self.live, input, reference))?;
        if output == Output::MeterOnly {
            enhance(&mut self.meter, b, reference)?;
            // Drain 300 ms of overlap and filter tails after a mute.
            // The isolated meter can then sleep until it has input again.
            self.meter_drain = 30;
        } else if self.meter_drain > 0 {
            let mut silence = SILENCE;
            enhance(&mut self.meter, &mut silence, reference)?;
            self.meter_drain -= 1;
        }
        Ok(())
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct StageLevel {
    pub before: f32,
    pub after: f32,
    pub reduction_db: f32,
}
pub type StageLevels = [StageLevel; crate::model::ORDER.len()];

// Writes always restart at zero, so only the prefix written since the last
// reset is readable. Even the one-second sync delay resets in constant time.
struct History<const LEN: usize> {
    frames: Vec<Frame>,
    head: usize,
    valid: usize,
}
impl<const LEN: usize> History<LEN> {
    fn new() -> Self {
        Self {
            frames: vec![[0.; 2]; LEN],
            head: 0,
            valid: 0,
        }
    }
    fn clear(&mut self) {
        self.head = 0;
        self.valid = 0;
    }
    fn take_cleared(&mut self) -> Self {
        self.clear();
        Self {
            frames: std::mem::take(&mut self.frames),
            ..*self
        }
    }
    fn read(&self, index: usize) -> Frame {
        if index < self.valid {
            self.frames[index]
        } else {
            [0.; 2]
        }
    }
    fn past(&self, frames: usize) -> Frame {
        self.read((self.head + LEN - frames) % LEN)
    }
    fn push(&mut self, frame: Frame) {
        self.frames[self.head] = frame;
        self.valid = self.valid.max(self.head + 1);
        self.head = (self.head + 1) % LEN;
    }
}

pub struct Chain {
    pub levels: StageLevels,
    bypassed: [bool; crate::model::ORDER.len()],
    hp: Biquad,
    lp: Biquad,
    eq: [Biquad; 3],
    sibilance: Biquad,
    split: Frame,
    gate: f32,
    hold: usize,
    pub open: bool,
    comp: f32,
    exp: f32,
    limit: f32,
    ess: f32,
    rms_gain: f32,
    norm: f32,
    tail: f32,
    early: f32,
    output: Output,
    delay: History<48001>,
    room: History<4093>,
    pitch: History<2048>,
    phase: f32,
    noise: Option<Speech>,
    echo: Option<Speech>,
    insert: Option<Insert>,
}
pub(crate) fn delay_frames(c: &Channel) -> usize {
    (c.delay.clamp(0., 1000.) * 48.) as usize
}

impl Chain {
    pub fn plugin_meter_dry(&self) -> bool {
        self.insert.is_some() && self.output != Output::Live
    }
    pub fn controls(&self) -> Vec<(u32, String, f32)> {
        self.insert
            .as_ref()
            .and_then(|v| v.plugin.get_parameters().ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.is_read_only && p.can_automate)
            .map(|p| (p.id, p.name, p.value as f32))
            .collect()
    }
    pub fn new(c: &Channel) -> Result<Self> {
        let insert = c.active(Plugin).then(|| Insert::open(c)).transpose()?;
        Ok(Self::fresh(c, insert, None))
    }
    pub fn update_preview(&mut self, before: &Channel, after: &Channel) -> Result<()> {
        // Keep changes only A/B metadata. Switching sounds must clear every
        // delay line, including tails owned by the VST3 instance.
        if before.stages != after.stages {
            *self = Self::new(after)?;
        }
        Ok(())
    }
    pub fn reset_capture(&mut self, c: &Channel) {
        // Reset Faderbird's delay lines and envelopes without reloading a VST
        // binary or losing the plug-in's live parameter state on a mic swap.
        *self = Self::fresh(c, self.insert.take(), Some(self));
    }
    fn fresh(c: &Channel, insert: Option<Insert>, reuse: Option<&mut Self>) -> Self {
        let (delay, room, pitch) = match reuse {
            Some(old) => (
                old.delay.take_cleared(),
                old.room.take_cleared(),
                old.pitch.take_cleared(),
            ),
            None => (History::new(), History::new(), History::new()),
        };
        let mut chain = Self {
            levels: StageLevels::default(),
            bypassed: [true; crate::model::ORDER.len()],
            hp: Default::default(),
            lp: Default::default(),
            eq: [Biquad::default(); 3],
            sibilance: Default::default(),
            split: [0.; 2],
            gate: 0.,
            hold: 0,
            open: false,
            comp: 1.,
            exp: 1.,
            limit: 1.,
            ess: 0.,
            rms_gain: 1.,
            norm: 1.,
            tail: 0.,
            early: 0.,
            output: Output::Live,
            delay,
            room,
            pitch,
            phase: 0.,
            noise: None,
            echo: None,
            insert,
        };
        chain.configure(c);
        chain
    }
    // Build the processors when the configuration changes, never on a
    // mute or push-key transition in the block processor.
    fn prepare_speech(&mut self, c: &Channel) {
        for (kind, state) in [(Suppression, &mut self.noise), (Echo, &mut self.echo)] {
            let enabled = c.active(kind);
            if enabled != state.is_some() {
                *state = enabled.then(|| Speech::new(kind == Echo));
            }
        }
    }
    pub(crate) fn configure(&mut self, c: &Channel) {
        self.prepare_speech(c);
        // An entire off/on pair can arrive between two mixer blocks.
        for fx in &c.stages {
            self.update_bypass(fx);
        }
    }
    fn update_bypass(&mut self, fx: &Stage) -> bool {
        let bypassed = !fx.on || (matches!(fx.kind, Pitch | Reverb) && fx.values[0] == 0.);
        // Both edits and renders observe this transition. Clear history only once.
        let previous = &mut self.bypassed[fx.kind as usize];
        if *previous == bypassed {
            return bypassed;
        }
        *previous = bypassed;
        if bypassed {
            match fx.kind {
                HighPass => self.hp = Biquad::default(),
                LowPass => self.lp = Biquad::default(),
                Eq => self.eq.fill(Biquad::default()),
                DeEss => {
                    self.sibilance = Biquad::default();
                    self.split = [0.; 2];
                    self.ess = 0.;
                }
                Gate => {
                    self.open = false;
                    self.hold = 0;
                    self.gate = 0.;
                }
                Compress => self.comp = 1.,
                Expand => self.exp = 1.,
                Limit => self.limit = 1.,
                Agc => self.rms_gain = 1.,
                Normalize => self.norm = 1.,
                Dereverb => {
                    self.early = 0.;
                    self.tail = 0.;
                }
                Pitch => {
                    self.pitch.clear();
                    self.phase = 0.;
                }
                Reverb => self.room.clear(),
                _ => {}
            }
        }
        bypassed
    }
    fn update_output(&mut self, audible: bool, input_peak: f32) {
        if self.output == Output::MeterOnly && audible {
            // The meters kept running while blocked. Drop all buffered samples
            // before the first reopened block, even if the delay has changed.
            self.delay.clear();
            self.room.clear();
            self.pitch.clear();
            self.phase = 0.;
            self.hp = Biquad::default();
            self.lp = Biquad::default();
            self.eq.fill(Biquad::default());
            self.sibilance = Biquad::default();
            self.split = [0.; 2];
        }
        self.output = if !audible {
            Output::MeterOnly
        } else if self.output != Output::Live && input_peak == 0. {
            Output::AwaitingInput
        } else {
            Output::Live
        };
    }
    pub fn run(&mut self, c: &Channel, b: &mut Block, reference: &Block) -> Result<()> {
        // Offline renders (including Compare) deliberately ignore mixer gates.
        self.prepare_speech(c);
        self.run_for_mix(c, b, reference, true)
    }
    pub(crate) fn run_for_mix(
        &mut self,
        c: &Channel,
        b: &mut Block,
        reference: &Block,
        audible: bool,
    ) -> Result<()> {
        let gain = amp(c.gain);
        if c.mono {
            for f in &mut *b {
                *f = [mono_sample(*f, gain); 2];
            }
        } else {
            for x in b.as_flattened_mut() {
                *x = finite_or_zero(*x * gain);
            }
        }
        // Measure in signal order, before downstream effects, mute and sends.
        // Index by effect so reordering cannot move the meter to another stage.
        let mut before = peak(b);
        self.update_output(audible, before);
        for fx in &c.stages {
            let bypassed = self.update_bypass(fx);
            let meter = &mut self.levels[fx.kind as usize];
            meter.before = before;
            meter.reduction_db = 0.;
            if bypassed {
                meter.after = before;
                continue;
            }
            let p = &fx.values;
            match fx.kind {
                Gate => {
                    let (high, low) = (amp(p[0]), amp(p[0] - p[1]));
                    let (attack, release) = (coeff(p[2]), coeff(p[4]));
                    for f in &mut *b {
                        if level(*f) >= if self.open { low } else { high } {
                            self.hold = (48. * p[3]) as usize;
                            self.open = true
                        } else if self.hold > 0 {
                            self.hold -= 1
                        } else {
                            self.open = false
                        }
                        if self.open {
                            smooth(&mut self.gate, 1., attack)
                        } else {
                            smooth(&mut self.gate, 0., release)
                        }
                        for x in f {
                            *x *= self.gate
                        }
                    }
                    self.gate = flush_tiny(self.gate);
                }
                HighPass => self.hp.filter(b, HighPass, p[0], 0.707, 0.),
                LowPass => self.lp.filter(b, LowPass, p[0], 0.707, 0.),
                Eq => {
                    for (filter, band) in self.eq.iter_mut().zip(p.as_chunks::<3>().0) {
                        filter.filter(b, Eq, band[0], band[2], band[1])
                    }
                }
                Suppression => self
                    .noise
                    .as_mut()
                    .context("Noise suppression not initialized")?
                    .run(b, None, self.output)?,
                Echo => self
                    .echo
                    .as_mut()
                    .context("Echo cancellation not initialized")?
                    .run(b, Some((reference, p[0] as i32)), self.output)?,
                Compress | Expand | Limit => {
                    let (env, atk, rel, makeup) = match fx.kind {
                        Compress => (&mut self.comp, coeff(p[2]), coeff(p[3]), amp(p[4])),
                        Expand => (&mut self.exp, coeff(p[2]), coeff(2.), 1.),
                        _ => (&mut self.limit, 1., coeff(p[1]), 1.),
                    };
                    let threshold = amp(p[0]);
                    let mut min_gain = 1f32;
                    for f in &mut *b {
                        let x = level(*f).max(1e-7) / threshold;
                        let target = match fx.kind {
                            Compress if x > 1. => x.powf(1. / p[1] - 1.),
                            Compress => 1.,
                            Expand => flush_tiny(x.min(1.).powf(p[1] - 1.)),
                            _ => x.max(1.).recip(),
                        };
                        smooth(env, target, if target < *env { atk } else { rel });
                        min_gain = min_gain.min(*env);
                        for x in f {
                            *x *= *env * makeup
                        }
                    }
                    *env = flush_tiny(*env);
                    meter.reduction_db = -db(min_gain);
                }
                Agc | Normalize => {
                    const DOWNWARD_RATE: f32 = 0.35;
                    let (meter, env, max) = if fx.kind == Agc {
                        (
                            (b.iter().flatten().map(|x| x * x).sum::<f32>() / (2 * N) as f32)
                                .sqrt(),
                            &mut self.rms_gain,
                            amp(p[1]),
                        )
                    } else {
                        (before, &mut self.norm, 4.)
                    };
                    if meter > 0.003 {
                        let target = (amp(p[0]) / meter).min(max);
                        smooth(
                            env,
                            target,
                            if target < *env { DOWNWARD_RATE } else { 0.012 },
                        )
                    } else if fx.kind == Agc && *env > max {
                        // Quiet input holds gain unless the user lowered the ceiling.
                        let held = *env;
                        smooth(env, max, DOWNWARD_RATE);
                        // The last step can round back to the same float.
                        if *env == held {
                            *env = max;
                        }
                    }
                    for x in b.iter_mut().flatten() {
                        *x *= *env
                    }
                }
                DeEss => {
                    let mut high = *b;
                    self.sibilance.filter(&mut high, HighPass, p[0], 0.707, 0.);
                    let (threshold, cut) = (amp(p[1]), 1. - amp(-p[2]));
                    let g = (0.5 * TAU * p[0] / 48000.).tan();
                    let split = g / (1. + g);
                    for (f, h) in b.iter_mut().zip(high) {
                        let target = if level(h) > threshold { cut } else { 0. };
                        smooth(
                            &mut self.ess,
                            target,
                            if target > 0. { 0.08 } else { 0.0006 },
                        );
                        // Complementary one-pole split. Subtracting the phase-shifted
                        // detector signal directly could boost frequencies below the split.
                        for (sample, low) in f.iter_mut().zip(&mut self.split) {
                            let v = (*sample - *low) * split;
                            *sample -= (*sample - (*low + v)) * self.ess;
                            *low += 2. * v;
                        }
                    }
                    self.split = self.split.map(flush_tiny);
                    self.ess = flush_tiny(self.ess);
                }
                Dereverb => {
                    // Attenuate late energy relative to the short direct-sound envelope.
                    let decay = coeff(p[1]);
                    for f in &mut *b {
                        let x = level(*f);
                        smooth(&mut self.early, x, 0.004);
                        self.tail = self.early.max(self.tail * (1. - decay));
                        let ratio = self.early / (self.tail + 1e-6);
                        for x in f {
                            *x *= 1. - (1. - ratio) * p[0] * 0.01
                        }
                    }
                    self.early = flush_tiny(self.early);
                    self.tail = flush_tiny(self.tail);
                }
                Drive => {
                    for x in b.iter_mut().flatten() {
                        *x = (*x * p[0]).tanh()
                    }
                }
                Pitch => {
                    let step = (1. - 2f32.powf(p[0] / 12.)) / 1920.;
                    for f in &mut *b {
                        let head = self.pitch.head;
                        self.pitch.push(*f);
                        *f = [0.; 2];
                        for phase in [self.phase, (self.phase + 0.5).fract()] {
                            let pos = (head as f32 + 2048. - phase * 1920.) % 2048.;
                            let w = 0.5 - 0.5 * (TAU * phase).cos();
                            let a = self.pitch.read(pos as usize);
                            let z = self.pitch.read((pos as usize + 1) % 2048);
                            for (j, x) in f.iter_mut().enumerate() {
                                *x += w * (a[j] + (z[j] - a[j]) * pos.fract())
                            }
                        }
                        self.phase = (self.phase + step).rem_euclid(1.)
                    }
                }
                Reverb => {
                    for f in &mut *b {
                        let tap = [self.room.past(3017)[0], self.room.past(4093)[1]];
                        self.room.push(std::array::from_fn(|j| {
                            flush_tiny(f[j] + tap[j] * p[1] * 0.01)
                        }));
                        for (x, y) in f.iter_mut().zip(tap) {
                            smooth(x, y, p[0] * 0.01)
                        }
                    }
                }
                Plugin => {
                    if let Some(v) = &mut self.insert {
                        // Keep one plug-in instance. While blocked its meters
                        // see the dry signal and the insert receives silence.
                        self.output
                            .process_live(b, |input| v.run(input, p[0] * 0.01, c))?
                    }
                }
            }
            before = peak(b);
            meter.after = before;
        }
        let n = delay_frames(c);
        for f in b {
            self.delay
                .push([f[0] * (1. - c.pan.max(0.)), f[1] * (1. + c.pan.min(0.))]);
            *f = self.delay.past(n + 1);
            for x in f {
                if !x.is_finite() {
                    *x = 0.
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Device;
    fn channel(k: Fx) -> Channel {
        let mut c = Channel::new(Device::default(), 1);
        for s in &mut c.stages {
            s.on = s.kind == k
        }
        c
    }

    #[test]
    #[ignore = "timing only, run in release mode with --ignored --nocapture"]
    fn benchmark_dsp_chain() -> Result<()> {
        use std::{hint::black_box, time::Instant};
        for (name, source, amplitude) in [
            ("quiet voice", Device::default(), 0.001),
            ("active voice", Device::default(), 0.6),
            ("stereo media", Device::default().loopback(), 1.),
        ] {
            let c = Channel::new(source, 1);
            let mut chain = Chain::new(&c)?;
            // Both tones complete whole cycles in 20 blocks. Copy fresh input
            // on each pass while keeping the filters and envelopes warm.
            let blocks: [Block; 20] = std::array::from_fn(|j| {
                std::array::from_fn(|i| {
                    let t = TAU * (j * N + i) as f32 / 48000.;
                    [amplitude * (215. * t).sin(), amplitude * (345. * t).sin()]
                })
            });
            let mut run = |count| -> Result<()> {
                for input in black_box(&blocks).iter().cycle().take(count) {
                    let mut block = *input;
                    chain.run_for_mix(black_box(&c), &mut block, &SILENCE, true)?;
                    black_box((&block, &chain.levels));
                }
                Ok(())
            };
            run(200)?;
            let mut times = [0; 9];
            for time in &mut times {
                let start = Instant::now();
                run(2000)?;
                *time = start.elapsed().as_nanos() / 2000;
            }
            times.sort_unstable();
            eprintln!("{name}: {} ns/block", times[4]);
        }
        Ok(())
    }

    fn scalar_peak(b: &Block) -> f32 {
        b.iter().flatten().fold(0f32, |p, s| p.max(s.abs()))
    }

    #[test]
    fn input_gain_matches_scalar_samples_and_meters() -> Result<()> {
        let tiny = f32::from_bits(1);
        let frames = [
            [0., -0.],
            [-0.; 2],
            [tiny, -tiny],
            [f32::MIN_POSITIVE, -tiny],
            [f32::NAN, 0.25],
            [-0.5, f32::NAN],
            [f32::INFINITY, -0.125],
            [0.375, f32::NEG_INFINITY],
            [f32::MAX, 0.25],
            [-0.5, -f32::MAX],
            [f32::MAX; 2],
            [1., -1.],
            [-1.; 2],
            [0.75, -1e-20],
            [0.7, -0.2],
        ];
        let mixed: Block = std::array::from_fn(|i| frames[i % frames.len()]);
        let mut c = Channel::new(Device::default(), 1);
        for stage in &mut c.stages {
            stage.on = false;
        }
        let mut chain = Chain::new(&c)?;
        let clean = |x: f32| if x.is_finite() { x } else { 0. };
        for mono in [false, true] {
            c.mono = mono;
            for (gain_db, mut block) in [
                (0., [[-0.; 2]; N]),
                (0., [[tiny, 3. * tiny]; N]),
                (-6., mixed),
                (0., mixed),
                (12., mixed),
                (f32::NAN, mixed),
                (f32::INFINITY, mixed),
                (f32::NEG_INFINITY, mixed),
            ] {
                c.gain = gain_db;
                let gain = amp(gain_db);
                let expected = block.map(|[l, r]| {
                    if mono {
                        [clean((clean(l) + clean(r)) * 0.5 * gain); 2]
                    } else {
                        [clean(l * gain), clean(r * gain)]
                    }
                });
                let peak = scalar_peak(&expected);
                chain.run_for_mix(&c, &mut block, &SILENCE, true)?;
                for (i, (got, want)) in block.iter().zip(expected).enumerate() {
                    assert_eq!(
                        got.map(f32::to_bits),
                        want.map(f32::to_bits),
                        "mono={mono} gain={gain_db} frame {i}"
                    );
                }
                for meter in chain.levels {
                    assert_eq!(
                        [meter.before, meter.after, meter.reduction_db].map(f32::to_bits),
                        [peak, peak, 0.].map(f32::to_bits),
                        "mono={mono} gain={gain_db}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn peak_matches_scalar_bits() {
        let check = |b: &Block| assert_eq!(peak(b).to_bits(), scalar_peak(b).to_bits());
        check(&SILENCE);
        check(&[[-0.; 2]; N]);
        check(&[[f32::NAN; 2]; N]);
        let mut stereo = std::array::from_fn(|i| {
            let t = i as f32 * 0.1;
            [0.75 * t.sin(), -t.cos()]
        });
        check(&stereo);
        stereo[0] = [f32::NEG_INFINITY, f32::NAN];
        check(&stereo);
        stereo[0] = [f32::NAN, 0.];
        stereo[N - 1][1] = f32::INFINITY;
        check(&stereo);
        // Cover every lane and both block edges, including NaNs after the peak.
        for i in 0..2 * N {
            let mut block = [[f32::NAN; 2]; N];
            block.as_flattened_mut()[i] = -0.75;
            assert_eq!(peak(&block).to_bits(), scalar_peak(&block).to_bits(), "{i}");
        }
    }

    fn scalar_stage(kind: Fx, p: &[f32], b: &mut Block, env: &mut f32) -> StageLevel {
        let before = scalar_peak(b);
        let mut reduction_db = 0.;
        if kind == Normalize {
            if before > 0.003 {
                let target = (amp(p[0]) / before).min(4.);
                smooth(env, target, if target < *env { 0.35 } else { 0.012 });
            }
            for x in b.iter_mut().flatten() {
                *x *= *env;
            }
        } else {
            let attack = coeff(p[2]);
            let (release, makeup) = match kind {
                Compress => (coeff(p[3]), amp(p[4])),
                Expand => (coeff(2.), 1.),
                _ => unreachable!(),
            };
            let threshold = amp(p[0]);
            let mut min_gain = 1f32;
            for f in &mut *b {
                let x = level(*f).max(1e-7) / threshold;
                let target = if kind == Compress {
                    x.max(1.).powf(1. / p[1] - 1.)
                } else {
                    flush_tiny(x.min(1.).powf(p[1] - 1.))
                };
                smooth(env, target, if target < *env { attack } else { release });
                min_gain = min_gain.min(*env);
                for x in f {
                    *x *= *env * makeup;
                }
            }
            *env = flush_tiny(*env);
            reduction_db = -db(min_gain);
        }
        StageLevel {
            before,
            after: scalar_peak(b),
            reduction_db,
        }
    }

    #[test]
    fn dynamics_match_scalar_bits_across_mute() -> Result<()> {
        for kind in [Normalize, Compress, Expand] {
            let mut c = channel(kind);
            c.mono = false;
            let p = &c.stages.iter().find(|s| s.kind == kind).unwrap().values;
            let threshold = if kind == Normalize { 0.003 } else { amp(p[0]) };
            let mut chain = Chain::new(&c)?;
            let mut env = 1.;
            for (amplitude, output) in [
                (0.001, Output::Live),
                (threshold, Output::Live),
                (0.04, Output::Live),
                (0.95, Output::Live),
                (0.0001, Output::MeterOnly),
                (0.75, Output::MeterOnly),
                (0., Output::AwaitingInput),
                (0.02, Output::Live),
                (threshold, Output::Live),
            ] {
                let mut block = std::array::from_fn(|i| {
                    let t = i as f32 / (N - 1) as f32;
                    [amplitude * t, amplitude * (t - 1.) * 0.5]
                });
                let mut expected = block;
                let reference = scalar_stage(kind, p, &mut expected, &mut env);
                chain.run_for_mix(&c, &mut block, &SILENCE, output != Output::MeterOnly)?;
                assert!(chain.output == output);
                for (i, (f, want)) in block.iter().zip(expected).enumerate() {
                    assert_eq!(
                        f.map(f32::to_bits),
                        want.map(f32::to_bits),
                        "{kind:?} amplitude {amplitude} frame {i}"
                    );
                }
                let actual = match kind {
                    Normalize => chain.norm,
                    Compress => chain.comp,
                    Expand => chain.exp,
                    _ => unreachable!(),
                };
                let meter = chain.levels[kind as usize];
                assert_eq!(
                    [actual, meter.before, meter.after, meter.reduction_db].map(f32::to_bits),
                    [
                        env,
                        reference.before,
                        reference.after,
                        reference.reduction_db
                    ]
                    .map(f32::to_bits),
                    "{kind:?} amplitude {amplitude}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn speech_meters_do_not_replay_a_previous_mute_interval() -> Result<()> {
        for echo in [true, false] {
            let mut speech = Speech::new(echo);
            let reference = echo.then_some((&SILENCE, 0));
            let mut impulse = SILENCE;
            impulse[N - 1] = [0.9; 2];
            for mut input in [impulse, [[1.; 2]; N]] {
                speech.run(&mut input, reference, Output::MeterOnly)?;
                for output in [Output::AwaitingInput, Output::Live] {
                    for _ in 0..16 {
                        let mut silent = SILENCE;
                        speech.run(&mut silent, reference, output)?;
                    }
                }
                assert_eq!(speech.meter_drain, 0);
                let mut silent = SILENCE;
                speech.run(&mut silent, reference, Output::MeterOnly)?;
                assert!(
                    peak(&silent) < 0.00001,
                    "echo={echo} peak={}",
                    peak(&silent)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn bypass_discards_effect_history() -> Result<()> {
        for kind in [Pitch, Reverb] {
            let mut active = channel(kind);
            active.delay = 10.;
            let mut off = active.clone();
            off.stages.iter_mut().find(|s| s.kind == kind).unwrap().on = false;
            let mut zero = active.clone();
            zero.stages
                .iter_mut()
                .find(|s| s.kind == kind)
                .unwrap()
                .values[0] = 0.;
            for (mode, middle) in [("active", &active), ("off", &off), ("zero", &zero)] {
                let mut chain = Chain::new(&active)?;
                let mut impulse = SILENCE;
                impulse[N - 1] = [0.75; 2];
                chain.run(&active, &mut impulse, &SILENCE)?;
                let mut bypass = SILENCE;
                chain.run(middle, &mut bypass, &SILENCE)?;
                let mut tail = 0f32;
                for _ in 0..12 {
                    let mut block = SILENCE;
                    chain.run(&active, &mut block, &SILENCE)?;
                    tail = tail.max(peak(&block));
                }
                assert_eq!(tail > 0., mode == "active", "{kind:?} {mode}: {tail}");
            }
        }
        for kind in [HighPass, LowPass, Eq, DeEss] {
            let mut active = channel(kind);
            active.delay = 0.;
            active.mono = false;
            let stage = active.stages.iter_mut().find(|s| s.kind == kind).unwrap();
            match kind {
                Eq => {
                    let (bands, _) = stage.values.as_chunks_mut::<3>();
                    for (band, gain) in bands.iter_mut().zip([6., -5., 4.]) {
                        band[1] = gain;
                    }
                }
                DeEss => stage.values[1] = -50.,
                _ => {}
            }
            let mut off = active.clone();
            off.stages.iter_mut().find(|s| s.kind == kind).unwrap().on = false;
            let mut impulse = SILENCE;
            impulse[N - 1] = [0.75, -0.5];
            let mut chain = Chain::new(&active)?;
            let mut input = impulse;
            chain.run(&active, &mut input, &SILENCE)?;
            let mut tail = SILENCE;
            chain.run(&active, &mut tail, &SILENCE)?;
            assert!(peak(&tail) > 0., "{kind:?} lost its uninterrupted tail");

            // Probe immediately on reopening, before silence can drain the split.
            let mut probe = SILENCE;
            probe[0] = [-0.25, 0.125];
            for mut expected in [SILENCE, probe] {
                let mut input = impulse;
                chain.run(&active, &mut input, &SILENCE)?;
                let mut bypass = SILENCE;
                chain.run(&off, &mut bypass, &SILENCE)?;
                let mut reopened = expected;
                chain.run(&active, &mut reopened, &SILENCE)?;
                Chain::new(&active)?.run(&active, &mut expected, &SILENCE)?;
                assert_eq!(reopened, expected, "{kind:?} retained bypassed history");
            }
        }
        Ok(())
    }
    #[test]
    fn queued_bypass_discards_history_without_an_intervening_block() -> Result<()> {
        let mut stale = Vec::new();
        for (kind, zero) in [
            (HighPass, false),
            (LowPass, false),
            (Eq, false),
            (DeEss, false),
            (Gate, false),
            (Pitch, false),
            (Pitch, true),
            (Reverb, false),
            (Reverb, true),
        ] {
            let mut active = channel(kind);
            active.mono = false;
            if kind == Eq {
                active.stages.iter_mut().find(|s| s.on).unwrap().values[4] = 6.;
            }
            let mut middle = active.clone();
            let stage = middle.stages.iter_mut().find(|s| s.on).unwrap();
            if zero {
                stage.values[0] = 0.;
            } else {
                stage.on = false;
            }
            let mut probe = SILENCE;
            probe[0] = [0.004, -0.002]; // Below a fresh gate's opening threshold.
            for first in [SILENCE, probe] {
                let mut chain = Chain::new(&active)?;
                let mut fresh = Chain::new(&active)?;
                let mut impulse = SILENCE;
                impulse[N - 1] = [0.75, -0.5];
                chain.run_for_mix(&active, &mut impulse, &SILENCE, true)?;
                chain.configure(&middle);
                chain.configure(&active);

                // Cover both reverb taps as well as the first reopened sample.
                for i in 0..10 {
                    let mut block = if i == 0 { first } else { SILENCE };
                    let mut expected = block;
                    chain.run_for_mix(&active, &mut block, &SILENCE, true)?;
                    fresh.run_for_mix(&active, &mut expected, &SILENCE, true)?;
                    if kind == Gate {
                        assert!(!fresh.open && !chain.open);
                    }
                    if block != expected {
                        stale.push((kind, zero, peak(&first), i));
                        break;
                    }
                }
            }
        }
        assert!(
            stale.is_empty(),
            "stale (effect, zero, probe, block): {stale:?}"
        );
        Ok(())
    }

    #[test]
    fn queued_gate_bypass_keeps_active_reverb() -> Result<()> {
        let mut active = channel(Gate);
        active
            .stages
            .iter_mut()
            .find(|s| s.kind == Reverb)
            .unwrap()
            .on = true;
        let mut middle = active.clone();
        for stage in &mut middle.stages {
            match stage.kind {
                Gate => stage.on = false,
                Reverb => stage.values[0] = 30.,
                _ => {}
            }
        }
        let mut chain = Chain::new(&active)?;
        let mut uninterrupted = Chain::new(&active)?;
        for fx in [&mut chain, &mut uninterrupted] {
            let mut impulse = SILENCE;
            impulse[N - 1] = [0.75; 2];
            fx.run_for_mix(&active, &mut impulse, &SILENCE, true)?;
            assert!(fx.open);
        }
        chain.configure(&middle);
        chain.configure(&active);

        // A closed gate feeds silence into the still-ringing room.
        let mut heard = false;
        for _ in 0..10 {
            let mut block = [[0.004; 2]; N];
            let mut expected = SILENCE;
            chain.run_for_mix(&active, &mut block, &SILENCE, true)?;
            uninterrupted.run_for_mix(&active, &mut expected, &SILENCE, true)?;
            assert_eq!((chain.open, chain.hold, chain.gate), (false, 0, 0.));
            assert!(block == expected);
            heard |= peak(&expected) > 0.;
        }
        assert!(heard);
        Ok(())
    }

    fn render_constant(chain: &mut Chain, c: &Channel, input: f32) -> Result<Block> {
        let mut block = [[input; 2]; N];
        chain.run_for_mix(c, &mut block, &SILENCE, true)?;
        Ok(block)
    }

    #[test]
    fn dynamics_bypass_restores_fresh_output_and_reduction() -> Result<()> {
        for (kind, warm, probe) in [
            (Agc, 0.015, 0.001),
            (Normalize, 0.015, 0.001),
            (Expand, 0.0001, 0.035),
            (Compress, 0.9, 0.02),
            (Limit, 0.9, 0.02),
            (Dereverb, 0.9, 0.02),
        ] {
            let mut active = channel(kind);
            if kind == Limit {
                active.stages.iter_mut().find(|s| s.on).unwrap().values[0] = -12.;
            }
            let mut off = active.clone();
            off.stages.iter_mut().find(|s| s.on).unwrap().on = false;
            let mut reopened = active.clone();
            if kind == Agc {
                reopened.stages.iter_mut().find(|s| s.on).unwrap().values[1] = 0.;
            }
            for bypass_blocks in [0, 200] {
                let mut chain = Chain::new(&active)?;
                for _ in 0..600 {
                    render_constant(&mut chain, &active, warm)?;
                }
                chain.configure(&off);
                for _ in 0..bypass_blocks {
                    assert!(render_constant(&mut chain, &off, 0.)? == SILENCE);
                }
                chain.configure(&reopened);
                let mut fresh = Chain::new(&reopened)?;
                for i in 0..400 {
                    let block = render_constant(&mut chain, &reopened, probe)?;
                    let expected = render_constant(&mut fresh, &reopened, probe)?;
                    assert!(
                        block == expected,
                        "{kind:?}, bypassed {bypass_blocks}, block {i}"
                    );
                    assert_eq!(
                        chain.levels[kind as usize].reduction_db,
                        fresh.levels[kind as usize].reduction_db,
                        "{kind:?}, bypassed {bypass_blocks}, block {i}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn dynamics_agc_releases_excess_gain_on_quiet_input_and_silence() -> Result<()> {
        for (quiet, max_db) in [(0.001, 0.), (0., 6.)] {
            let mut c = channel(Agc);
            let mut chain = Chain::new(&c)?;
            for _ in 0..600 {
                render_constant(&mut chain, &c, 0.015)?;
            }
            let initial = chain.rms_gain;
            assert!(db(initial) > 11.9);
            c.stages.iter_mut().find(|s| s.on).unwrap().values[1] = max_db;
            chain.configure(&c);
            assert_eq!(chain.rms_gain, initial);
            let max = amp(max_db);
            for _ in 0..400 {
                let before = chain.rms_gain;
                let block = render_constant(&mut chain, &c, quiet)?;
                let step = before + 0.35 * (max - before);
                if step < before {
                    assert_eq!(chain.rms_gain, step);
                }
                assert!((max..=before).contains(&chain.rms_gain));
                assert!(block == [[quiet * chain.rms_gain; 2]; N]);
            }
            assert_eq!(chain.rms_gain, max, "after four seconds, quiet={quiet}");
            assert!(render_constant(&mut chain, &c, 0.001)? == [[0.001 * max; 2]; N]);
        }
        Ok(())
    }

    #[test]
    fn dynamics_agc_holds_in_range_and_preserves_attack_and_release() -> Result<()> {
        let mut c = channel(Agc);
        let mut chain = Chain::new(&c)?;
        let mut expected = 1.;
        // Powers of two give exact RMS levels for the above-threshold blocks.
        for (input, max_db) in [
            (0.015625, 12.),
            (0.001, 6.),
            (0., 6.),
            (0.5, 6.),
            (0., 0.),
            (0.001, 0.),
            (0.03125, 12.),
            (0.5, 12.),
        ] {
            c.stages.iter_mut().find(|s| s.on).unwrap().values[1] = max_db;
            chain.configure(&c);
            if input > 0.003 {
                let target = (amp(-20.) / input).min(amp(max_db));
                let k = if target < expected { 0.35 } else { 0.012 };
                expected += k * (target - expected);
            }
            let block = render_constant(&mut chain, &c, input)?;
            assert_eq!(chain.rms_gain, expected);
            assert!(block == [[input * expected; 2]; N]);
        }
        Ok(())
    }

    #[test]
    fn dynamics_agc_bypass_preserves_uninterrupted_compression() -> Result<()> {
        let single = channel(Compress);
        let mut both = single.clone();
        both.stages.iter_mut().find(|s| s.kind == Agc).unwrap().on = true;
        let mut chain = Chain::new(&both)?;
        let mut control = Chain::new(&single)?;
        render_constant(&mut chain, &both, 0.9)?;
        render_constant(&mut control, &single, 0.9)?;
        assert!(control.comp < 1.);
        chain.configure(&single);
        for input in [0.02, 0., 0.001, 0.9] {
            let block = render_constant(&mut chain, &single, input)?;
            let expected = render_constant(&mut control, &single, input)?;
            assert!(block == expected);
            assert_eq!(chain.comp, control.comp);
        }
        Ok(())
    }

    #[test]
    fn downmix_and_insert_isolate_bad_samples() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(mono_sample([bad, 0.5], 1.), 0.25);
            assert_eq!(mono_sample([-0.25, bad], 1.), -0.125);
            assert_eq!(mono_sample([0.5, 0.25], bad), 0.);
            assert_eq!(blend_insert(0.5, bad, 0.25), 0.375);
            assert_eq!(blend_insert(0.5, bad, 1.), 0.);
        }
        assert_eq!(mono_sample([f32::MAX; 2], 1.), 0.);
        assert_eq!(blend_insert(f32::MAX, -f32::MAX, 0.5), 0.);
        let [left, right] = [0.7, -0.2];
        assert_eq!(mono_sample([left, right], 1.3), (left + right) * 0.5 * 1.3);
        assert_eq!(blend_insert(left, right, 0.3), left + 0.3 * (right - left));
    }

    #[test]
    fn nonfinite_capture_recovers_without_poisoning_filters_or_meters() -> Result<()> {
        let mut damaged = SILENCE;
        damaged[N - 4] = [f32::MAX, 0.]; // Overflow after gain.
        damaged[N - 3] = [f32::NAN, 0.125];
        damaged[N - 2] = [-0.25, f32::INFINITY];
        damaged[N - 1] = [f32::NEG_INFINITY, 0.5];
        let mut clean = SILENCE;
        clean[N - 3] = [0., 0.125];
        clean[N - 2] = [-0.25, 0.];
        clean[N - 1] = [0., 0.5];
        let mut probe = SILENCE;
        probe[0] = [0.25, -0.125];
        for mono in [false, true] {
            let mut c = channel(HighPass);
            c.mono = mono;
            c.gain = 12.;
            let mut chain = Chain::new(&c)?;
            let mut control = Chain::new(&c)?;
            for (mut input, mut expected) in [(damaged, clean), (probe, probe)] {
                chain.run(&c, &mut input, &SILENCE)?;
                control.run(&c, &mut expected, &SILENCE)?;
                assert!(peak(&expected) > 0.);
                assert_eq!(input, expected, "mono={mono}");
                assert!(chain.levels.iter().all(|level| {
                    level.before.is_finite()
                        && level.after.is_finite()
                        && level.reduction_db.is_finite()
                }));
            }
        }
        Ok(())
    }

    #[test]
    fn biquad_replay_matches_checked_output_and_state() {
        for (kind, hz, q, gain) in [
            (HighPass, 80., 0.707, 0.),
            (LowPass, 15500., 0.707, 0.),
            (Eq, 1200., 1., 6.),
            (Eq, 1200., 1., -6.),
            // At a quarter of the sample rate only z2 overflows on the bad sample.
            (Eq, 12000., 0.2, -15.),
        ] {
            let mut filter = Biquad::default();
            let mut checked = filter;
            let mut compare = |mut block: Block| {
                let mut expected = block;
                checked.process::<true>(&mut expected, kind, hz, q, gain);
                checked.flush_tiny_state();
                filter.filter(&mut block, kind, hz, q, gain);
                let bits = |f: Frame| f.map(f32::to_bits);
                for (i, (&f, &e)) in block.iter().zip(&expected).enumerate() {
                    assert_eq!(bits(f), bits(e), "{kind:?} gain={gain} frame {i}");
                }
                assert_eq!(bits(filter.z1), bits(checked.z1), "{kind:?} z1");
                assert_eq!(bits(filter.z2), bits(checked.z2), "{kind:?} z2");
                (block, filter)
            };
            let mut t = 0f32;
            let mut signal = || {
                std::array::from_fn(|_| {
                    t += 1.;
                    [0.5 * (0.13 * t).sin(), 0.25 * (0.37 * t).cos()]
                })
            };
            for at in [0, N / 2, N - 1] {
                for lanes in [[true, false], [false, true], [true, true]] {
                    // Carry both channels' history through alternating clean and damaged blocks.
                    let (_, prior) = compare(signal());
                    assert!(
                        prior
                            .z1
                            .into_iter()
                            .chain(prior.z2)
                            .all(|x| x.is_finite() && x != 0.)
                    );
                    let mut damaged = signal();
                    for (i, bad) in lanes.into_iter().enumerate() {
                        if bad {
                            damaged[at][i] = [f32::MAX, -f32::MAX][i];
                        }
                    }
                    let (recovered, _) = compare(damaged);
                    for (bad, x) in lanes.into_iter().zip(recovered[at]) {
                        if bad {
                            assert_eq!(x, 0., "{kind:?} did not overflow at {at}");
                        }
                    }
                }
            }
            compare(signal());
        }
    }

    #[test]
    fn high_pass_overflow_does_not_poison_either_channel_or_later_stages() -> Result<()> {
        let mut c = channel(HighPass);
        c.mono = false;
        for stage in &mut c.stages {
            stage.on |= matches!(stage.kind, DeEss | LowPass | Reverb);
        }
        for bad in [f32::MAX, -f32::MAX] {
            for (lane, index) in [(0, N / 2), (1, N - 1)] {
                let mut chain = Chain::new(&c)?;
                let mut control = Chain::new(&c)?;
                let mut clean = SILENCE;
                clean[index - 1][1 - lane] = -0.25;
                clean[index][1 - lane] = 0.5;
                if index + 1 < N {
                    clean[index + 1] = [0.25, -0.125];
                }
                let mut damaged = clean;
                damaged[index][lane] = bad;
                let mut probe = SILENCE;
                probe[0] = [0.125, -0.25];
                for i in 0..12 {
                    let (mut input, mut expected) = match i {
                        0 => (damaged, clean),
                        1 => (probe, probe),
                        _ => (SILENCE, SILENCE),
                    };
                    chain.run(&c, &mut input, &SILENCE)?;
                    control.run(&c, &mut expected, &SILENCE)?;
                    assert!(chain.hp.z1[lane].is_finite() && chain.hp.z2[lane].is_finite());
                    assert!(chain.levels.iter().all(|level| {
                        level.before.is_finite()
                            && level.after.is_finite()
                            && level.reduction_db.is_finite()
                    }));
                    assert!(input.iter().flatten().all(|x| x.is_finite()));
                    assert!(input == expected, "bad={bad}, lane={lane}, block {i}");
                    if i == 1 {
                        assert_ne!(input[0][lane], 0.);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn high_pass_preserves_large_finite_signals() -> Result<()> {
        let mut c = channel(HighPass);
        c.mono = false;
        let scale = |b: Block| b.map(|f| f.map(|x| x * 2f32.powi(127)));
        let mut normal = SILENCE;
        normal[0] = [0.75, -0.5];
        let mut large = scale(normal);
        Chain::new(&c)?.run(&c, &mut normal, &SILENCE)?;
        Chain::new(&c)?.run(&c, &mut large, &SILENCE)?;
        assert!(large == scale(normal));
        Ok(())
    }

    #[test]
    #[ignore = "requires the vst3-rs example gain binary in target/plugin-test"]
    fn plugin_gain() {
        #[cfg(windows)]
        wasapi::initialize_mta().ok().unwrap();
        let mut c = channel(Plugin);
        c.plugin = Some(std::fs::canonicalize("target/plugin-test/gain.vst3").unwrap());
        let mut fx = Chain::new(&c).unwrap();
        assert_eq!(fx.controls()[0].1, "Gain");
        c.controls.insert(0, 0.5);
        let mut b = [[0.4; 2]; N];
        fx.run(&c, &mut b, &SILENCE).unwrap();
        assert!((b[10][0] - 0.2).abs() < 0.0001);
        fx.update_preview(&c, &c).unwrap();
        assert_eq!(fx.insert.as_ref().unwrap().applied.get(&0), Some(&0.5));

        // Reverting a portable edit must also replace the preview-fed insert.
        let mut restored = c.clone();
        restored.stages.swap(0, 1);
        fx.update_preview(&c, &restored).unwrap();
        assert!(fx.insert.as_ref().unwrap().applied.is_empty());
        let mut b = [[0.4; 2]; N];
        fx.run(&restored, &mut b, &SILENCE).unwrap();
        assert!((b[10][0] - 0.2).abs() < 0.0001);
    }
    #[test]
    #[ignore = "set FADERBIRD_TEST_VST3 to a trusted stereo VST3 effect"]
    fn external_insert() {
        #[cfg(windows)]
        wasapi::initialize_mta().ok().unwrap();
        let mut c = channel(Plugin);
        c.plugin = Some(
            std::fs::canonicalize(
                std::env::var_os("FADERBIRD_TEST_VST3").expect("Set FADERBIRD_TEST_VST3"),
            )
            .unwrap(),
        );
        let mut fx = Chain::new(&c).unwrap();
        let controls = fx.controls();
        eprintln!("{} controls, first {:?}", controls.len(), controls.first());
        assert!(!controls.is_empty());
        let mut max = 0f32;
        for _ in 0..120 {
            let mut b = std::array::from_fn(|i| [(TAU * i as f32 / 48.).sin() * 0.1; 2]);
            fx.run(&c, &mut b, &SILENCE).unwrap();
            assert!(b.iter().flatten().all(|x| x.is_finite()));
            max = max.max(peak(&b));
        }
        eprintln!("Test output peak {max}");
        assert!(max > 0.001 && max < 1.);
    }
    #[test]
    fn expander_levels_are_pre_mute_and_pre_gate() {
        let mut c = channel(Expand);
        c.mute = true;
        let mut chain = Chain::new(&c).unwrap();
        let mut b = SILENCE;
        for _ in 0..140 {
            b = [[amp(-55.); 2]; N];
            chain.run(&c, &mut b, &SILENCE).unwrap();
        }
        let meter = chain.levels[Expand as usize];
        assert!((db(meter.before) + 55.).abs() < 0.01);
        assert!((db(meter.after) + 65.).abs() < 0.1);
        assert_eq!(meter.after, peak(&b));
        // A gate moved ahead of the expander can suppress its entire input.
        c.stages.iter_mut().find(|f| f.kind == Gate).unwrap().on = true;
        b = [[amp(-55.); 2]; N];
        chain.run(&c, &mut b, &SILENCE).unwrap();
        assert_eq!(chain.levels[Expand as usize].before, 0.);
        assert!(chain.levels[Gate as usize].before > 0.);
    }
    #[test]
    fn recursive_states_settle_to_zero() -> Result<()> {
        let mut c = channel(Gate);
        for stage in &mut c.stages {
            stage.on = matches!(stage.kind, Gate | Expand | DeEss | Dereverb | HighPass);
            if stage.kind == Expand {
                stage.values[..2].copy_from_slice(&[-10., 8.]);
            } else if stage.kind == DeEss {
                stage.values[0] = 2500.;
            }
        }
        let mut chain = Chain::new(&c)?;
        // Start near the end of a long release to keep the test short.
        chain.gate = 1e-19;
        chain.exp = 1e-19;
        chain.ess = 1e-19;
        chain.early = 1e-19;
        chain.tail = 1e-19;
        chain.split = [1e-19, -1e-19];
        chain.hp.z1 = [1e-19, -1e-19];
        chain.hp.z2 = [-1e-19, 1e-19];
        for _ in 0..150 {
            let mut block = SILENCE;
            chain.run(&c, &mut block, &SILENCE)?;
        }
        assert_eq!(chain.gate, 0.);
        assert_eq!(chain.exp, 0.);
        assert_eq!(chain.ess, 0.);
        assert_eq!(chain.early, 0.);
        assert_eq!(chain.tail, 0.);
        assert_eq!(chain.split, [0.; 2]);
        assert_eq!(chain.hp.z1, [0.; 2]);
        assert_eq!(chain.hp.z2, [0.; 2]);
        Ok(())
    }
    #[test]
    fn reverb_feedback_preserves_quiet_audio_then_stops() -> Result<()> {
        let c = channel(Reverb);
        let mut chain = Chain::new(&c)?;
        let mut impulse = SILENCE;
        impulse[0] = [1e-9; 2];
        chain.run(&c, &mut impulse, &SILENCE)?;
        // Allow 40 trips through the longer feedback path at 45% feedback.
        for i in 1..=40 * 4093 / N {
            let mut echoes = SILENCE;
            chain.run(&c, &mut echoes, &SILENCE)?;
            if i == 6 {
                assert!((echoes[3017 - 6 * N][0] - 1.8e-10).abs() < 1e-16);
            }
        }
        assert!(chain.room.frames.iter().all(|f| *f == [0.; 2]));
        Ok(())
    }
    #[test]
    fn gate_bypass_reopens_like_a_fresh_gate() -> Result<()> {
        let active = channel(Gate);
        let mut off = active.clone();
        off.stages.iter_mut().find(|s| s.kind == Gate).unwrap().on = false;
        let mut chain = Chain::new(&active)?;
        let mut loud = [[0.1; 2]; N];
        chain.run(&active, &mut loud, &SILENCE)?;
        assert!(chain.open && chain.hold > 0 && chain.gate > 0.);

        // Between the default thresholds, an open gate stays open past its hold.
        let probe = [[0.004; 2]; N];
        for _ in 0..10 {
            let mut quiet = probe;
            chain.run(&active, &mut quiet, &SILENCE)?;
            assert!(chain.open && peak(&quiet) > 0.);
        }
        let mut silence = SILENCE;
        chain.run(&off, &mut silence, &SILENCE)?;
        let mut reopened = probe;
        chain.run(&active, &mut reopened, &SILENCE)?;
        let mut fresh = Chain::new(&active)?;
        let mut expected = probe;
        fresh.run(&active, &mut expected, &SILENCE)?;
        assert_eq!(expected, SILENCE);
        assert_eq!(
            (chain.open, chain.hold, chain.gate),
            (fresh.open, fresh.hold, fresh.gate)
        );
        assert_eq!(reopened, expected);
        Ok(())
    }
    #[test]
    fn gate_hold_and_release() {
        let c = channel(Gate);
        let mut fx = Chain::new(&c).unwrap();
        for (input, n, open) in [
            (0.001, 4, false),
            (0.1, 3, true),
            (0.001, 4, true),
            (0.001, 120, false),
        ] {
            let mut b = SILENCE;
            for _ in 0..n {
                b = [[input; 2]; N];
                fx.run(&c, &mut b, &SILENCE).unwrap()
            }
            assert_eq!(fx.open, open);
            assert_eq!(peak(&b) > input * 0.5, open);
        }
    }
    #[test]
    fn filters_and_deesser_follow_frequency() {
        let response = |kind: Fx, hz: f32| {
            let mut c = channel(kind);
            if kind == Eq {
                let eq = c.stages.iter_mut().find(|s| s.kind == Eq).unwrap();
                eq.values[4] = 6.;
            }
            let mut chain = Chain::new(&c).unwrap();
            let tone: Block =
                std::array::from_fn(|i| [(TAU * hz * i as f32 / 48000.).sin() * 0.5; 2]);
            let rms = |x: &Block| (x.iter().map(|v| v[0] * v[0]).sum::<f32>() / N as f32).sqrt();
            let mut b = SILENCE;
            for _ in 0..20 {
                b = tone;
                chain.run(&c, &mut b, &SILENCE).unwrap();
            }
            db(rms(&b) / rms(&tone))
        };
        assert!((response(Eq, 1200.) - 6.).abs() < 0.05);
        assert!(response(HighPass, 100.) < -1. && response(HighPass, 1000.).abs() < 0.1);
        assert!(response(LowPass, 20000.) < -8.);
        assert!(response(DeEss, 1000.).abs() < 0.1);
        assert!(response(DeEss, 4000.) <= 0.);
        assert!(response(DeEss, 12000.) < -4.);
    }
    #[test]
    fn eq_preview_matches_audio_with_overlapping_bands() {
        let mut ch = channel(Eq);
        let stage = ch.stages.iter_mut().find(|s| s.kind == Eq).unwrap();
        assert_eq!(eq_response(&stage.values)(1000.), 0.);
        stage.values = vec![300., -5., 0.7, 600., 6., 1.2, 8000., 4., 3.];
        let mut chain = Chain::new(&ch).unwrap();
        let response = eq_response(&ch.stages.iter().find(|s| s.kind == Eq).unwrap().values);
        for hz in [100., 300., 400., 600., 1000., 8000., 18000.] {
            let tone: Block =
                std::array::from_fn(|i| [(TAU * hz * i as f32 / 48000.).sin() * 0.1; 2]);
            let mut output = SILENCE;
            for _ in 0..20 {
                output = tone;
                chain.run(&ch, &mut output, &SILENCE).unwrap();
            }
            let energy = |b: &Block| b.iter().map(|v| v[0].powi(2)).sum::<f32>();
            let measured = 10. * (energy(&output) / energy(&tone)).log10();
            assert!(
                (measured - response(hz)).abs() < 0.05,
                "{hz} Hz: {measured} dB"
            );
        }
    }
    #[test]
    fn compressor_meter_excludes_makeup() {
        let c = channel(Compress);
        let mut chain = Chain::new(&c).unwrap();
        for _ in 0..90 {
            let mut b = [[amp(-6.); 2]; N];
            chain.run(&c, &mut b, &SILENCE).unwrap();
        }
        let level = chain.levels[Compress as usize];
        assert!((level.reduction_db - 8.).abs() < 0.05);
        assert!((db(level.after) + 11.).abs() < 0.05);
    }
    #[test]
    fn check_processing() {
        for k in crate::model::ORDER {
            if k == Plugin {
                continue;
            }
            let c = channel(k);
            let mut fx = Chain::new(&c).unwrap();
            for _ in 0..6 {
                let mut b = [[1.5, -0.1]; N];
                fx.run(&c, &mut b, &SILENCE).unwrap();
                assert!(b.iter().flatten().all(|x| x.is_finite()));
                if k == Limit {
                    assert!(peak(&b) <= amp(-1.) + 0.00001)
                }
            }
        }
    }
    #[test]
    fn keep_preserves_delayed_audio_and_revert_discards_it() {
        let mut preview = channel(HighPass);
        preview.delay = 10.;
        let original = channel(Gate);
        for keep in [true, false] {
            let mut chain = Chain::new(&preview).unwrap();
            let mut block = [[0.4; 2]; N];
            chain.run(&preview, &mut block, &SILENCE).unwrap();
            assert_eq!(block, SILENCE);
            let mut committed = if keep {
                preview.clone()
            } else {
                original.clone()
            };
            committed.delay = preview.delay;
            committed.alternate = Some(original.stages.clone().into());
            chain.update_preview(&preview, &committed).unwrap();
            chain.run(&committed, &mut block, &SILENCE).unwrap();
            assert_eq!(peak(&block) > 0., keep);
        }
    }

    #[test]
    fn delay_and_balance() {
        let mut c = channel(Pitch);
        c.stages.clear();
        c.delay = 10.;
        c.pan = -1.;
        let mut fx = Chain::new(&c).unwrap();
        let storage = |chain: &Chain| {
            [&chain.delay.frames, &chain.room.frames, &chain.pitch.frames]
                .map(|frames| (frames.as_ptr(), frames.capacity()))
        };
        let original = storage(&fx);
        let mut b = [[0.4; 2]; N];
        fx.run(&c, &mut b, &SILENCE).unwrap();
        assert_eq!(b, SILENCE);
        fx.run(&c, &mut b, &SILENCE).unwrap();
        assert_eq!(b, [[0.4, 0.]; N]);
        fx.run(&c, &mut b, &SILENCE).unwrap();
        fx.reset_capture(&c);
        assert_eq!(storage(&fx), original);
        fx.run(&c, &mut b, &SILENCE).unwrap();
        assert_eq!(b, SILENCE, "previous mic leaked through the delay");

        let mut c = channel(Pitch);
        c.delay = 10.;
        for stage in &mut c.stages {
            stage.on = matches!(stage.kind, HighPass | Gate | DeEss | Pitch | Reverb);
        }
        let mut speech = c.clone();
        for stage in &mut speech.stages {
            stage.on |= matches!(stage.kind, Echo | Suppression);
        }
        let tone = std::array::from_fn(|i| [(TAU * i as f32 / 6.).sin() * 0.5; 2]);
        for _ in 0..3 {
            // Fill the pitch and room buffers, then swap during a mute.
            for _ in 0..10 {
                b = tone;
                fx.run(&c, &mut b, &SILENCE).unwrap();
            }
            assert!(peak(&b) > 0.);
            fx.configure(&speech);
            fx.run_for_mix(&speech, &mut b, &SILENCE, false).unwrap();
            fx.reset_capture(&speech);
            assert_eq!(storage(&fx), original);
            assert_eq!((fx.delay.valid, fx.room.valid, fx.pitch.valid), (0, 0, 0));
            assert_eq!((fx.phase, fx.gate, fx.ess), (0., 0., 0.));
            assert!(!fx.open && fx.output == Output::Live);
            assert_eq!(fx.noise.as_ref().unwrap().meter_drain, 0);
            assert_eq!(fx.echo.as_ref().unwrap().meter_drain, 0);
            for level in fx.levels {
                assert_eq!(
                    (level.before, level.after, level.reduction_db),
                    (0., 0., 0.)
                );
            }
            for _ in 0..14 {
                b = SILENCE;
                fx.run(&c, &mut b, &SILENCE).unwrap();
                assert_eq!(b, SILENCE, "previous mic leaked after a capture reset");
            }
        }
    }
}
