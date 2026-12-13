use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
        self.id.strip_prefix("pid:")?.parse().ok()
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Channel {
    pub source: Device,
    // Windows can reuse process IDs. An app channel is valid for one
    // process instance and is never part of the persistent session.
    #[serde(skip)]
    pub app_started: Option<u64>,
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
            app_started: None,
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
    pub fn audible(&self, solo: bool, pressed: bool) -> bool {
        !self.mute && (!solo || self.solo) && (self.key == 0 || self.talk == pressed)
    }
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Bus {
    pub device: Device,
    pub gain: f32,
    pub mute: bool,
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub inputs: Vec<Channel>,
    pub outputs: Vec<Bus>,
    pub reference: Option<Device>,
    #[serde(default)]
    pub broadcast_mix: bool,
}
impl Session {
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
            .find(|b| b.device.is_mixer() || b.device.id == "blood:mic")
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
    pub fn save(&self) -> anyhow::Result<()> {
        let mut saved = self.clone();
        saved.inputs.retain(|ch| ch.source.app().is_none());
        let file = Self::path();
        std::fs::create_dir_all(file.parent().unwrap())?;
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&saved)?)?;
        std::fs::rename(tmp, file)?;
        Ok(())
    }
    pub fn load() -> Option<Self> {
        let mut s: Self = serde_json::from_slice(&std::fs::read(Self::path()).ok()?).ok()?;
        for ch in &mut s.inputs {
            if ch.source.app().is_some() || ch.stages.len() != ORDER.len() {
                return None;
            }
            ch.sends.resize(s.outputs.len(), false);
            ch.send_gain.resize(s.outputs.len(), 0.);
            for gain in &mut ch.send_gain {
                *gain = gain.clamp(-60., 12.)
            }
            for fx in ORDER {
                let stage = ch.stages.iter_mut().find(|x| x.kind == fx)?;
                if stage.values.len() != fx.params().len() {
                    return None;
                }
                for (v, p) in stage.values.iter_mut().zip(fx.params()) {
                    *v = v.clamp(p.1, p.2)
                }
                if fx == Plugin {
                    stage.on = false
                }
            }
        }
        if let Some(bus) = s.outputs.iter_mut().find(|b| b.device.id == "blood:mic") {
            bus.device = Device::virtual_mic();
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        s.inputs[1].sends[0] = true;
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
        s.add_bus(Device::default());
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
