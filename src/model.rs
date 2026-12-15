use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub enum Fx {
    HighPass,
    Echo,
    Suppression,
    Dereverb,
    Gate,
    Expand,
    Eq,
    DeEss,
    Compress,
    Agc,
    Normalize,
    LowPass,
    Pitch,
    Drive,
    Reverb,
    Plugin,
    Limit,
}
use Fx::*;
pub const ORDER: [Fx; 17] = [
    HighPass,
    Echo,
    Suppression,
    Dereverb,
    Gate,
    Expand,
    Eq,
    DeEss,
    Compress,
    Agc,
    Normalize,
    LowPass,
    Pitch,
    Drive,
    Reverb,
    Plugin,
    Limit,
];
pub type Param = (&'static str, f32, f32, f32, &'static str);
impl Fx {
    pub fn name(self) -> &'static str {
        match self {
            HighPass => "High-pass filter",
            Echo => "Echo cancellation",
            Suppression => "Noise suppression",
            Dereverb => "De-reverb",
            Gate => "Noise gate",
            Expand => "Expander",
            Eq => "Parametric EQ",
            DeEss => "De-esser",
            Compress => "Compressor",
            Agc => "Auto gain",
            Normalize => "Normalisation",
            LowPass => "Low-pass filter",
            Pitch => "Pitch shift",
            Drive => "Overdrive",
            Reverb => "Reverb",
            Plugin => "VST3 insert",
            Limit => "Limiter",
        }
    }
    pub fn params(self) -> &'static [Param] {
        match self {
            Gate => &[
                ("Threshold", -80., -10., -44., "dB"),
                ("Hysteresis", 0., 18., 6., "dB"),
                ("Attack", 1., 40., 3., "ms"),
                ("Hold", 0., 600., 90., "ms"),
                ("Release", 5., 700., 120., "ms"),
            ],
            HighPass => &[("Cutoff", 20., 400., 80., "Hz")],
            LowPass => &[("Cutoff", 1500., 21000., 15500., "Hz")],
            Compress => &[
                ("Threshold", -55., 0., -18., "dB"),
                ("Ratio", 1., 16., 3., ":1"),
                ("Attack", 1., 100., 8., "ms"),
                ("Release", 10., 700., 140., "ms"),
                ("Makeup", 0., 24., 3., "dB"),
            ],
            Expand => &[
                ("Threshold", -80., -10., -45., "dB"),
                ("Ratio", 1., 8., 2., ":1"),
                ("Release", 10., 600., 120., "ms"),
            ],
            Limit => &[
                ("Ceiling", -24., 0., -1., "dB"),
                ("Release", 10., 500., 80., "ms"),
            ],
            Eq => &[
                ("Low frequency", 30., 500., 140., "Hz"),
                ("Low gain", -15., 15., 0., "dB"),
                ("Low Q", 0.2, 8., 0.8, ""),
                ("Mid frequency", 200., 5000., 1200., "Hz"),
                ("Mid gain", -15., 15., 0., "dB"),
                ("Mid Q", 0.2, 8., 1., ""),
                ("High frequency", 2000., 18000., 6500., "Hz"),
                ("High gain", -15., 15., 0., "dB"),
                ("High Q", 0.2, 8., 0.8, ""),
            ],
            DeEss => &[
                ("Frequency", 2500., 12000., 5500., "Hz"),
                ("Threshold", -60., 0., -28., "dB"),
                ("Reduction", 0., 24., 9., "dB"),
            ],
            Echo => &[("Render delay", 0., 500., 40., "ms")],
            Suppression => &[],
            Dereverb => &[
                ("Tail reduction", 0., 95., 55., "%"),
                ("Decay", 60., 1400., 350., "ms"),
            ],
            Agc => &[
                ("RMS target", -36., -8., -20., "dB"),
                ("Max boost", 0., 24., 12., "dB"),
            ],
            Normalize => &[("Peak target", -24., 0., -6., "dB")],
            Pitch => &[("Transpose", -12., 12., 3., "st")],
            Drive => &[("Drive", 1., 25., 5., "×")],
            Reverb => &[("Wet", 0., 70., 18., "%"), ("Feedback", 0., 85., 45., "%")],
            Plugin => &[("Wet", 0., 100., 100., "%")],
        }
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Stage {
    pub kind: Fx,
    pub on: bool,
    pub values: Vec<f32>,
}
impl Stage {
    pub fn new(kind: Fx) -> Self {
        Self {
            kind,
            on: matches!(kind, HighPass | Gate | Compress | Limit),
            values: kind.params().iter().map(|p| p.3).collect(),
        }
    }
}
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
}
impl Device {
    pub fn virtual_mic() -> Self {
        Self {
            id: "voxarc:mic".into(),
            name: crate::microphone::NAME.into(),
        }
    }
    pub fn is_mixer(&self) -> bool {
        self.id == "voxarc:mic"
    }
    fn is_mixer_or_legacy(&self) -> bool {
        self.is_mixer() || self.id == "blood:mic"
    }
    pub fn playback_output(&self) -> bool {
        !self.is_mixer_or_legacy() && !self.name.to_ascii_lowercase().contains("16ch")
    }
    pub fn cable(&self) -> bool {
        let n = self.name.to_lowercase();
        n.contains("cable") && !n.contains("16ch")
    }
    pub fn loopback(&self) -> Self {
        Self {
            id: format!("loopback:{}", self.id),
            name: format!("Playback · {}", self.name),
        }
    }
    pub fn playback_id(&self) -> Option<&str> {
        self.id.strip_prefix("loopback:")
    }
    pub fn media(&self) -> bool {
        self.app().is_some() || self.playback_id().is_some()
    }
    pub fn app(&self) -> Option<u32> {
        self.id
            .strip_prefix("pid:")?
            .split(':')
            .next()?
            .parse()
            .ok()
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Channel {
    pub source: Device,
    pub fallback: Option<Device>,
    pub gain: f32,
    pub pan: f32,
    pub delay: f32,
    pub mute: bool,
    pub solo: bool,
    pub mono: bool,
    pub stages: Vec<Stage>,
    // An A/B comparison lives only for the lifetime of this input.
    #[serde(skip)]
    pub alternate: Option<std::sync::Arc<[Stage]>>,
    pub sends: Vec<bool>,
    #[serde(default)]
    pub send_gain: Vec<f32>,
    pub plugin: Option<PathBuf>,
    #[serde(default)]
    pub controls: std::collections::BTreeMap<u32, f32>,
    pub key: u8,
    pub talk: bool,
}
impl Channel {
    pub fn new(source: Device, n: usize) -> Self {
        let mut sends = vec![false; n];
        if n > 0 && !source.media() {
            sends[0] = true
        }
        Self {
            mono: !source.media(),
            alternate: None,
            stages: ORDER
                .into_iter()
                .map(|fx| {
                    let mut stage = Stage::new(fx);
                    if source.media() {
                        stage.on = fx == Limit;
                    }
                    stage
                })
                .collect(),
            source,
            fallback: None,
            gain: 0.,
            pan: 0.,
            delay: 0.,
            mute: false,
            solo: false,
            send_gain: vec![0.; n],
            sends,
            plugin: None,
            controls: Default::default(),
            key: 0,
            talk: true,
        }
    }
    pub fn active(&self, fx: Fx) -> bool {
        self.stages.iter().any(|s| s.on && s.kind == fx)
    }
    pub(crate) fn set_send(&mut self, output: usize, enabled: bool) -> Result<()> {
        let Some(send) = self.sends.get_mut(output) else {
            anyhow::bail!("Channel sends do not match output count.");
        };
        // An app channel can outlive the process. Leave stale routes removable.
        if enabled && !*send {
            crate::audio::check_app(&self.source)?;
        }
        *send = enabled;
        Ok(())
    }
    pub fn audible(&self, solo: bool, pressed: bool) -> bool {
        !self.mute && (!solo || self.solo) && (self.key == 0 || self.talk == pressed)
    }
    pub const PUSH_KEYS: [(u8, &'static str); 5] = [
        (0, "Off"),
        (0x76, "F7"),
        (0x77, "F8"),
        (0x78, "F9"),
        (0x79, "F10"),
    ];
    pub fn push_key_name(&self) -> Option<&'static str> {
        Self::PUSH_KEYS
            .into_iter()
            .find_map(|(key, name)| (self.key == key).then_some(name))
    }
    pub(crate) fn select_plugin(&mut self, path: Option<PathBuf>) -> Result<()> {
        let insert = self
            .stages
            .iter_mut()
            .find(|stage| stage.kind == Plugin)
            .context("Missing insert")?;
        if path.is_none() || self.plugin != path {
            self.controls.clear();
        }
        self.plugin = path;
        insert.on = false;
        Ok(())
    }
    pub fn disable_plugin(&mut self) -> bool {
        let mut disabled = false;
        for stage in &mut self.stages {
            if stage.kind == Plugin && stage.on {
                stage.on = false;
                disabled = true;
            }
        }
        disabled
    }
    pub fn validate_stages(&self) -> Result<()> {
        ensure!(
            self.stages.len() == ORDER.len(),
            "Channel effect chain has missing or duplicate effects."
        );
        for fx in ORDER {
            let stage =
                self.stages.iter().find(|s| s.kind == fx).ok_or_else(|| {
                    anyhow::anyhow!("Channel effect chain is missing {}.", fx.name())
                })?;
            let params = fx.params();
            ensure!(
                stage.values.len() == params.len()
                    && stage
                        .values
                        .iter()
                        .zip(params)
                        .all(|(v, p)| v.is_finite() && (p.1..=p.2).contains(v)),
                "Invalid {} settings.",
                fx.name()
            );
        }
        Ok(())
    }
}
#[derive(
    Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    #[default]
    Stereo,
    Mono,
    Swap,
}
impl OutputMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Stereo => "Stereo",
            Self::Mono => "Mono",
            Self::Swap => "Swap L/R",
        }
    }
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Bus {
    pub device: Device,
    pub gain: f32,
    pub mute: bool,
    #[serde(default)]
    pub mode: OutputMode,
    #[serde(default)]
    pub duck_db: f32,
}
impl Bus {
    pub const MAX_DUCK_DB: f32 = 24.;

    fn validate_ducking(&self) -> Result<()> {
        ensure!(
            (0.0..=Self::MAX_DUCK_DB).contains(&self.duck_db),
            "Output '{}' ducking must be between 0 and {} dB.",
            self.device.name,
            Self::MAX_DUCK_DB
        );
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaptureState {
    Standby,
    Starting,
    Offline,
    Primary,
    Backup,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CaptureReview {
    pub fallback_id: String,
    pub state: CaptureState,
    pub revision: u64,
}

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SendPatch {
    pub input: String,
    pub output: String,
    pub expected_enabled: bool,
    pub enabled: bool,
    pub expected_capture: Option<CaptureReview>,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub inputs: Vec<Channel>,
    pub outputs: Vec<Bus>,
    pub reference: Option<Device>,
    #[serde(default)]
    pub broadcast_mix: bool,
    // Only set on the transient session sent to the audio worker.
    #[serde(skip)]
    pub audition: Option<usize>,
}
impl Session {
    pub(crate) fn refresh_virtual_mic(&mut self) {
        for bus in &mut self.outputs {
            if bus.device.is_mixer_or_legacy() {
                bus.device = Device::virtual_mic();
            }
        }
    }

    pub fn main_output(&self) -> Option<usize> {
        self.outputs
            .iter()
            .position(|b| b.device.is_mixer())
            .or_else(|| (!self.outputs.is_empty()).then_some(0))
    }
    /// Keep mix gain, mute, send indices and any headphone buses intact.
    pub fn migrate_main(&mut self) -> bool {
        if let Some(bus) = self
            .outputs
            .iter_mut()
            .find(|b| b.device.is_mixer_or_legacy())
        {
            let changed = bus.device != Device::virtual_mic();
            bus.device = Device::virtual_mic();
            return changed;
        }
        if let Some(main) = self.outputs.first_mut()
            && main.device.cable()
        {
            main.device = Device::virtual_mic();
            return true;
        }
        false
    }
    pub fn add_bus(&mut self, device: Device) {
        if self.outputs.iter().any(|bus| bus.device.id == device.id) {
            return;
        }
        self.outputs.push(Bus {
            device,
            ..Default::default()
        });
        for ch in &mut self.inputs {
            ch.send_gain.push(0.);
            ch.sends.push(false)
        }
    }
    pub fn remove_bus(&mut self, i: usize) {
        if self.outputs.remove(i).device.is_mixer() {
            self.broadcast_mix = false;
        }
        for ch in &mut self.inputs {
            ch.sends.remove(i);
            ch.send_gain.remove(i);
        }
    }
    /// Resolve against the current session, including session-only apps. Never
    /// substitute friendly names or legacy aliases for a reviewed device ID.
    pub(crate) fn with_sends(
        &self,
        patches: &[SendPatch],
        capture: impl Fn(usize) -> Option<CaptureReview>,
    ) -> Result<Self> {
        ensure!(!patches.is_empty(), "Provide at least one send patch.");
        let mut inputs = HashMap::new();
        let mut outputs = HashMap::new();
        for (i, ch) in self.inputs.iter().enumerate() {
            ensure!(
                inputs.insert(&ch.source.id, i).is_none(),
                "Duplicate input device ID."
            );
            ensure!(
                ch.sends.len() == self.outputs.len() && ch.send_gain.len() == self.outputs.len(),
                "Channel sends do not match output count."
            );
        }
        for (j, bus) in self.outputs.iter().enumerate() {
            ensure!(
                outputs.insert(&bus.device.id, j).is_none(),
                "Duplicate output device ID."
            );
        }
        let mut seen = HashSet::new();
        let mut next = self.clone();
        for (index, patch) in patches.iter().enumerate() {
            let number = index + 1;
            ensure!(
                !patch.input.trim().is_empty() && !patch.output.trim().is_empty(),
                "Send patch {number} requires exact input and output IDs."
            );
            let Some(&i) = inputs.get(&patch.input) else {
                anyhow::bail!("Unknown input ID in send patch {number}. Check get_status.");
            };
            let Some(&j) = outputs.get(&patch.output) else {
                anyhow::bail!("Unknown output ID in send patch {number}. Check get_status.");
            };
            ensure!(seen.insert((i, j)), "Duplicate send in patch {number}.");
            ensure!(
                self.inputs[i].sends[j] == patch.expected_enabled,
                "Send in patch {number} changed since review. Check get_status."
            );
            if patch.enabled && !patch.expected_enabled {
                ensure!(
                    patch.expected_capture == capture(i),
                    "Check the primary and backup for send {number}. Review the current capture again."
                );
            }
            next.inputs[i].set_send(j, patch.enabled)?;
        }
        Ok(next)
    }
    /// Mark every destination that can reach a target through playback capture.
    /// Work backwards so each bus is visited once, even for a cyclic draft.
    pub(crate) fn routes_to(&self, target: impl Fn(&Device) -> bool) -> Vec<bool> {
        let mut reaches: Vec<_> = self.outputs.iter().map(|bus| target(&bus.device)).collect();
        let mut pending: Vec<_> = (0..reaches.len()).filter(|&j| reaches[j]).collect();
        while let Some(to) = pending.pop() {
            for ch in &self.inputs {
                if ch.sends.get(to) == Some(&true)
                    && let Some(id) = ch.source.playback_id()
                    && let Some(from) = self.outputs.iter().position(|bus| bus.device.id == id)
                    && !reaches[from]
                {
                    reaches[from] = true;
                    pending.push(from);
                }
            }
        }
        reaches
    }
    // Follow active loopback sends between playback endpoints, including indirect cycles.
    pub fn playback_cycle(&self) -> bool {
        fn visit(s: &Session, index: usize, marks: &mut [u8]) -> bool {
            if marks[index] != 0 {
                return marks[index] == 1;
            }
            marks[index] = 1;
            let id = s.outputs[index].device.id.as_str();
            for ch in &s.inputs {
                if ch.source.playback_id() == Some(id)
                    && ch
                        .sends
                        .iter()
                        .enumerate()
                        .any(|(to, &on)| on && visit(s, to, marks))
                {
                    return true;
                }
            }
            marks[index] = 2;
            false
        }
        let mut marks = vec![0; self.outputs.len()];
        (0..marks.len()).any(|i| visit(self, i, &mut marks))
    }
    fn validate_mixer_settings(&self) -> Result<()> {
        for bus in &self.outputs {
            bus.validate_ducking()?;
            ensure!(
                bus.gain.is_finite() && (-48.0..=12.0).contains(&bus.gain),
                "Output gain out of range for '{}'.",
                bus.device.name
            );
        }
        for ch in &self.inputs {
            ensure!(
                ch.gain.is_finite() && (-36.0..=24.0).contains(&ch.gain),
                "Input gain out of range for '{}'.",
                ch.source.name
            );
            ensure!(
                ch.pan.is_finite() && (-1.0..=1.0).contains(&ch.pan),
                "Balance out of range for '{}'.",
                ch.source.name
            );
            ensure!(
                ch.delay.is_finite() && (0.0..=1000.0).contains(&ch.delay),
                "Sync delay out of range for '{}'.",
                ch.source.name
            );
            ensure!(
                ch.controls
                    .values()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
                "Plugin control value out of range."
            );
            ensure!(
                ch.push_key_name().is_some(),
                "Invalid push key binding for '{}'.",
                ch.source.name
            );
        }
        Ok(())
    }
    fn validate_endpoints(&self) -> Result<()> {
        let valid_reference_or_fallback = |device: &Device| {
            !device.id.trim().is_empty() && !device.media() && !device.is_mixer_or_legacy()
        };
        let mut seen_outputs = HashSet::with_capacity(self.outputs.len());
        for bus in &self.outputs {
            let id = bus.device.id.as_str();
            ensure!(!id.trim().is_empty(), "Output device is missing an ID.");
            ensure!(
                !bus.device.media(),
                "Output device {} is not a valid destination.",
                bus.device.name
            );
            let key = if id == "blood:mic" { "voxarc:mic" } else { id };
            ensure!(seen_outputs.insert(key), "Duplicate output device ID: {id}");
        }
        if let Some(ref_dev) = &self.reference {
            ensure!(
                valid_reference_or_fallback(ref_dev),
                "Invalid echo reference device."
            );
        }
        let mut seen_inputs = HashSet::with_capacity(self.inputs.len());
        for ch in &self.inputs {
            let id = ch.source.id.as_str();
            ensure!(!id.trim().is_empty(), "Input source is missing an ID.");
            ensure!(
                ch.source.app().is_none(),
                "Session-only app channels cannot be saved."
            );
            ensure!(
                !ch.source.is_mixer_or_legacy(),
                "Invalid input source ID: {id}"
            );
            if let Some(playback) = ch.source.playback_id() {
                ensure!(
                    !playback.trim().is_empty(),
                    "Loopback source is missing a playback ID."
                );
            }
            ensure!(seen_inputs.insert(id), "Duplicate input device ID: {id}");
            if let Some(fb) = &ch.fallback {
                ensure!(
                    valid_reference_or_fallback(fb) && fb.id != ch.source.id,
                    "Invalid fallback microphone."
                );
            }
        }
        Ok(())
    }
    pub fn validate_snapshot(&self) -> Result<()> {
        self.validate_endpoints()?;
        self.validate_mixer_settings()?;
        for ch in &self.inputs {
            ensure!(
                ch.sends.len() == self.outputs.len() && ch.send_gain.len() == self.outputs.len(),
                "Channel sends do not match output count."
            );
            ensure!(
                ch.send_gain
                    .iter()
                    .all(|g| g.is_finite() && (-60.0..=12.0).contains(g)),
                "Send gain out of range."
            );
            ch.validate_stages()?;
        }
        ensure!(
            self.reference.is_some() || !self.inputs.iter().any(|ch| ch.active(Echo)),
            "Echo cancellation requires an echo reference."
        );
        ensure!(
            !self.playback_cycle(),
            "Playback loop detected. Remove the return send first."
        );
        Ok(())
    }
    // Keep the original data directory so upgrades reuse sessions, profiles and MCP settings.
    pub fn path() -> PathBuf {
        #[cfg(not(windows))]
        {
            PathBuf::from(std::env::var_os("HOME").expect("Home directory"))
                .join(".config/voxarc/session.json")
        }
        #[cfg(windows)]
        PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
            .join("VoxArc/session.json")
    }
    pub(crate) fn validate_and_normalize(&mut self) -> Result<()> {
        self.validate_endpoints()?;
        self.validate_mixer_settings()?;
        for ch in &mut self.inputs {
            ensure!(
                ch.stages.len() == ORDER.len(),
                "Input '{}' has {} effects (expected {})",
                ch.source.name,
                ch.stages.len(),
                ORDER.len()
            );
            ch.sends.resize(self.outputs.len(), false);
            ch.send_gain.resize(self.outputs.len(), 0.);
            for gain in &mut ch.send_gain {
                ensure!(
                    gain.is_finite(),
                    "Input '{}' has non-finite send gain",
                    ch.source.name
                );
                *gain = gain.clamp(-60., 12.);
            }
            for fx in ORDER {
                let stage = ch.stages.iter_mut().find(|x| x.kind == fx).ok_or_else(|| {
                    anyhow::anyhow!("Input '{}' is missing effect {}", ch.source.name, fx.name())
                })?;
                ensure!(
                    stage.values.len() == fx.params().len(),
                    "Input '{}' has invalid parameter count for {}",
                    ch.source.name,
                    fx.name()
                );
                for (v, p) in stage.values.iter_mut().zip(fx.params()) {
                    ensure!(
                        v.is_finite(),
                        "Input '{}' has non-finite {} parameter",
                        ch.source.name,
                        fx.name()
                    );
                    *v = v.clamp(p.1, p.2);
                }
                if fx == Plugin {
                    stage.on = false;
                }
            }
        }
        self.refresh_virtual_mic();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str) -> Device {
        Device {
            id: id.into(),
            name: id.into(),
        }
    }

    #[test]
    fn plugin_controls_must_be_finite_and_normalized_in_sessions_and_profiles() -> Result<()> {
        let mut session = Session::default();
        session.add_bus(Device::virtual_mic());
        let mut mic = Channel::new(device("mic"), 1);
        mic.controls.extend([(7, 0.0), (8, 1.0)]);
        session.inputs.push(mic);
        session.validate_snapshot()?;
        session.validate_and_normalize()?;
        assert_eq!(session.inputs[0].controls[&7], 0.0);
        assert_eq!(session.inputs[0].controls[&8], 1.0);

        for invalid in [-0.01, 1.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            session.inputs[0].controls.insert(9, invalid);
            assert!(session.validate_snapshot().is_err(), "{invalid}");
            assert!(session.validate_and_normalize().is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn offline_endpoints_survive_session_and_profile_validation() -> Result<()> {
        let mut session = Session::default();
        session.add_bus(device("offline-phones"));
        let mut mic = Channel::new(device("offline-mic"), 1);
        mic.fallback = Some(device("offline-backup"));
        session.inputs.push(mic);
        session
            .inputs
            .push(Channel::new(device("offline-speakers").loopback(), 1));
        session.reference = Some(device("offline-reference"));

        let original = session.clone();
        session.validate_snapshot()?;
        session.validate_and_normalize()?;
        assert!(session == original);
        Ok(())
    }

    #[test]
    fn sessions_allow_incomplete_sends_and_echo_setup() -> Result<()> {
        let mut session = Session::default();
        session.add_bus(device("phones"));
        session.inputs.push(Channel::new(device("mic"), 0));
        assert!(session.validate_snapshot().is_err());
        session.validate_and_normalize()?;
        assert_eq!(session.inputs[0].sends, [false]);
        assert_eq!(session.inputs[0].send_gain, [0.0]);
        session.validate_snapshot()?;

        session.inputs[0]
            .stages
            .iter_mut()
            .find(|s| s.kind == Echo)
            .unwrap()
            .on = true;
        assert!(session.validate_snapshot().is_err());
        session.validate_and_normalize()?;
        assert!(session.inputs[0].active(Echo));
        assert!(session.reference.is_none());
        Ok(())
    }

    #[test]
    fn output_modes_default_to_stereo_and_round_trip() -> Result<()> {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "inputs": [], "outputs": [{
                "device": {"id":"phones", "name":"Headphones"}, "gain":-6, "mute":true
            }]
        }))?;
        session.validate_and_normalize()?;
        session.add_bus(Device::virtual_mic());
        assert!(session.outputs.iter().all(|b| b.mode == OutputMode::Stereo));
        for (mode, name) in [
            (OutputMode::Stereo, "stereo"),
            (OutputMode::Mono, "mono"),
            (OutputMode::Swap, "swap"),
        ] {
            session.outputs[0].mode = mode;
            let value = serde_json::to_value(&session)?;
            assert_eq!(value["outputs"][0]["mode"], name);
            assert!(serde_json::from_value::<Session>(value)? == session);
        }
        let mut value = serde_json::to_value(&session)?;
        value["outputs"][0]["mode"] = "unknown".into();
        assert!(serde_json::from_value::<Session>(value).is_err());
        Ok(())
    }
    #[test]
    fn saved_session_rejects_a_media_source_as_a_backup_mic() {
        let mut session = Session::default();
        session.add_bus(Device::virtual_mic());
        let mut mic = Channel::new(
            Device {
                id: "primary".into(),
                name: "Mic".into(),
            },
            1,
        );
        for id in ["loopback:phones", "pid:87:900"] {
            mic.fallback = Some(Device {
                id: id.into(),
                name: "Media".into(),
            });
            session.inputs = vec![mic.clone()];
            let bytes = serde_json::to_vec(&session).unwrap();
            assert!(crate::session_store::parse_session(&bytes).is_err(), "{id}");
        }
    }

    #[test]
    fn voxarc_session_keeps_the_virtual_route_and_refreshes_its_label() -> Result<()> {
        let saved = br#"{"inputs":[],"outputs":[{"device":{"id":"voxarc:mic","name":"VoxArc Mic"},"gain":-2.5,"mute":true,"duck_db":6}]}"#;
        let session = crate::session_store::parse_session(saved)?;
        let bus = &session.outputs[0];
        assert_eq!(bus.device.id, "voxarc:mic");
        assert_eq!(bus.device.name, "Faderbird Mic");
        assert_eq!(bus.gain, -2.5);
        assert!(bus.mute);
        assert_eq!(bus.duck_db, 6.);
        Ok(())
    }

    #[test]
    fn session_ducking_defaults_off_round_trips_and_rejects_invalid_amounts() -> Result<()> {
        use crate::session_store::{parse_session, save_to};
        let legacy = br#"{"inputs":[],"outputs":[{"device":{"id":"blood:mic","name":"Main"},"gain":-2.5,"mute":false}]}"#;
        let mut session = parse_session(legacy)?;
        assert!(session.outputs[0].device.is_mixer());
        assert_eq!(session.outputs[0].duck_db, 0.);
        session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        assert_eq!(session.outputs[1].duck_db, 0.);
        session.outputs[0].duck_db = 24.;
        session.outputs[1].duck_db = 3.75;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        save_to(&path, &session)?;
        assert!(parse_session(&std::fs::read(path)?)? == session);
        for invalid in [-0.01, 24.01, f32::INFINITY, f32::NAN] {
            session.outputs[0].duck_db = invalid;
            assert!(session.validate_and_normalize().is_err());
            assert!(session.validate_snapshot().is_err());
            assert!(parse_session(&serde_json::to_vec(&session)?).is_err());
        }
        Ok(())
    }

    #[test]
    fn rename_keeps_the_mix() {
        let mut s = Session::default();
        s.add_bus(Device {
            id: "blood:mic".into(),
            name: "BloodMixer".into(),
        });
        s.inputs.push(Channel::new(Device::default(), 1));
        s.inputs[0].send_gain[0] = -8.;
        assert!(s.migrate_main());
        assert_eq!(s.outputs[0].device, Device::virtual_mic());
        assert_eq!(s.inputs[0].send_gain, [-8.]);
        assert!(!s.migrate_main());
    }
    #[test]
    fn migrate_once_preserving_sends() {
        let mut session = Session::default();
        session.add_bus(Device {
            id: "old".into(),
            name: "CABLE Input".into(),
        });
        session.outputs[0].gain = -6.;
        session.add_bus(Device {
            id: "monitor".into(),
            name: "Headphones".into(),
        });
        session.inputs.push(Channel::new(Device::default(), 2));
        assert!(session.migrate_main());
        assert!(!session.migrate_main());
        assert!(session.outputs[0].device.is_mixer());
        assert_eq!(session.outputs[0].gain, -6.);
        assert_eq!(session.inputs[0].sends, [true, false]);
        assert_eq!(session.outputs[1].device.id, "monitor");
    }
    #[test]
    fn loopbacks_default_to_stereo_and_never_feed_themselves() {
        let mut s = Session::default();
        for id in ["a", "b"] {
            let dev = Device {
                id: id.into(),
                name: id.into(),
            };
            s.add_bus(dev.clone());
            s.inputs.push(Channel::new(dev.loopback(), s.outputs.len()));
        }
        assert!(!s.inputs[0].mono);
        assert_eq!(s.inputs[0].sends, [false, false]);
        s.inputs[0].sends[1] = true;
        s.inputs[0].send_gain[1] = -8.;
        assert!(!s.playback_cycle());
        s.validate_snapshot().unwrap();
        s.inputs[1].sends[0] = true;
        assert!(s.playback_cycle());
        assert!(s.validate_snapshot().is_err());
        s.validate_and_normalize().unwrap();
        assert!(s.playback_cycle());
        s.inputs[1].sends[0] = false;
        s.inputs[0].sends[0] = true;
        assert!(s.playback_cycle());
        s.remove_bus(0);
        assert_eq!(s.inputs[0].send_gain, [-8.]);
        assert!(!s.playback_cycle());
    }
    #[test]
    fn routing_and_hotkeys() {
        let mut s = Session::default();
        s.add_bus(Device::default());
        s.inputs.push(Channel::new(Device::default(), 1));
        s.add_bus(Device {
            name: "Renamed".into(),
            ..Default::default()
        });
        assert_eq!(s.outputs.len(), 1);
        assert_eq!(s.inputs[0].sends, [true]);
        s.add_bus(Device {
            id: "second".into(),
            ..Default::default()
        });
        assert_eq!(s.inputs[0].sends, [true, false]);
        s.remove_bus(0);
        let ch = &mut s.inputs[0];
        assert_eq!(ch.sends, [false]);
        ch.key = 0x77;
        assert!(!ch.audible(false, false));
        assert!(ch.audible(false, true));
        ch.talk = false;
        assert!(!ch.audible(false, true));
        assert!(ch.audible(false, false));
        assert!(!ch.audible(true, false));
        ch.solo = true;
        assert!(ch.audible(true, false));
        ch.mute = true;
        assert!(!ch.audible(true, false));
    }
}
