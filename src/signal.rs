//! Output loudness and read-only checks shared by the desktop and MCP.
use crate::{
    Fx, State,
    audio::InputMeter,
    dsp::{Block, db},
};
use anyhow::Result;
use ebur128::{EbuR128, Mode};
use serde::Serialize;

#[derive(Clone, Copy, Default, Serialize)]
pub struct Loudness {
    pub momentary_lufs: Option<f32>,
    pub short_term_lufs: Option<f32>,
    pub true_peak_dbtp: Option<f32>,
    pub protection_db: f32,
}
pub struct Analyzer {
    meter: EbuR128,
    blocks: u64,
    peaks: [f32; 300],
    value: Loudness,
}
impl Analyzer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            meter: EbuR128::new(2, 48000, Mode::S | Mode::TRUE_PEAK)?,
            blocks: 0,
            peaks: [0.; 300],
            value: Loudness::default(),
        })
    }
    pub fn push(&mut self, b: &Block, protection: f32) -> Result<Loudness> {
        self.meter.add_frames_f32(b.as_flattened())?;
        let peak = self
            .meter
            .prev_true_peak(0)?
            .max(self.meter.prev_true_peak(1)?) as f32;
        self.peaks[self.blocks as usize % 300] = peak;
        self.blocks += 1;
        self.value.protection_db = (-db(protection)).max(self.value.protection_db * 0.96);
        if self.blocks.is_multiple_of(4) {
            let p = self.peaks.iter().copied().fold(0., f32::max);
            self.value.true_peak_dbtp = (p > 0.).then(|| db(p));
            if self.blocks >= 40 {
                let m = self.meter.loudness_momentary()?;
                self.value.momentary_lufs = m.is_finite().then_some(m as f32);
            }
            if self.blocks >= 300 {
                let n = self.meter.loudness_shortterm()?;
                self.value.short_term_lufs = n.is_finite().then_some(n as f32);
            }
        }
        Ok(self.value)
    }
}

pub fn notes(s: &State, i: usize) -> Vec<&'static str> {
    let ch = &s.session.inputs[i];
    let m = s.meters.inputs.get(i).copied().unwrap_or_default();
    let mut notes = vec![];
    if s.engine.is_none() {
        notes.push("Start the mix for live readings.")
    }
    if m.backup {
        notes.push("Using the fallback microphone.")
    }
    if ch.mute {
        notes.push("Input muted. Meters before mute still show processing.")
    } else if !ch.solo && s.session.inputs.iter().any(|c| c.solo) {
        notes.push("Another source is soloed.")
    } else if ch.key != 0 && !m.audible && s.engine.is_some() {
        notes.push("Push key is blocking this input.")
    }
    if !ch.sends.contains(&true) {
        notes.push("No sends enabled. Choose an output in Routing.")
    } else if s
        .session
        .outputs
        .iter()
        .zip(&ch.sends)
        .all(|(o, on)| !on || o.mute)
    {
        notes.push("All selected outputs are muted.")
    }
    if m.raw >= 0.999 {
        notes.push("Input at full scale. Lower the device gain before processing.")
    }
    if ch.active(Fx::Gate) && !m.gate_open && m.raw > 0.001 {
        notes.push("Gate closed. Check the threshold while speaking.")
    }
    if ch.active(Fx::Agc) && ch.active(Fx::Normalize) {
        notes.push("Auto gain and normalisation are both adjusting level. Try one at a time.")
    }
    if ch.active(Fx::Limit)
        && ch
            .stages
            .iter()
            .rev()
            .find(|f| f.on)
            .is_some_and(|f| f.kind != Fx::Limit)
    {
        notes.push("Move the limiter after the final active effect to protect the output.")
    }
    if ch.active(Fx::Suppression)
        && s.nv.state["microphone"]["noise_removal"]["enabled"] == true
        && (ch.source.name.contains("NVIDIA Broadcast")
            || (s.nv.through_mix()
                && s.session
                    .outputs
                    .iter()
                    .zip(&ch.sends)
                    .any(|(b, on)| *on && b.device.is_mixer())))
    {
        notes.push("Two denoisers on the Broadcast path can dull consonants. Try just one.");
    }
    notes
}

pub fn report(s: &State, i: usize) -> serde_json::Value {
    use serde_json::json;
    let ch = &s.session.inputs[i];
    let m = s.meters.inputs.get(i).copied().unwrap_or_default();
    let level = |v: f32| (v > 0.).then(|| db(v));
    let paths:Vec<_>=s.session.outputs.iter().enumerate().map(|(j,b)|{
        let sent=ch.sends[j] && !b.mute && m.audible;
        json!({"output":b.device.id,"name":b.device.name,"send":ch.sends[j],"mute":b.mute,
        "send_gain_db":ch.send_gain[j],"output_gain_db":b.gain,"passing":sent,
        "mix_peak_db":level(s.meters.outputs.get(j).copied().unwrap_or_default()),"mix":s.meters.loudness.get(j)})
    }).collect();
    json!({"input":ch.source.id,"name":ch.source.name,"running":s.engine.is_some(),"raw_peak_db":level(m.raw),
        "processed_peak_db":level(m.processed),"post_mute_peak_db":level(m.peak),"audible":m.audible,
        "compression_db":reduction(&m,Fx::Compress),"limiting_db":reduction(&m,Fx::Limit),
        "notes":notes(s,i),"routes":paths})
}
pub fn reduction(m: &InputMeter, kind: Fx) -> f32 {
    m.levels[kind as usize].reduction_db
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{N, SILENCE};
    #[test]
    fn calibrated_stereo_and_silence() {
        let mut a = Analyzer::new().unwrap();
        let tone =
            std::array::from_fn(|i| [(std::f32::consts::TAU * i as f32 / 48.).sin() * 0.1; 2]);
        assert_eq!(tone.len(), N);
        for _ in 0..299 {
            assert!(a.push(&tone, 1.).unwrap().short_term_lufs.is_none());
        }
        let r = a.push(&tone, 1.).unwrap();
        assert!((r.short_term_lufs.unwrap() + 20.).abs() < 0.2);
        assert!((r.momentary_lufs.unwrap() + 20.).abs() < 0.2);
        assert!((r.true_peak_dbtp.unwrap() + 20.).abs() < 0.2);
        for _ in 0..320 {
            a.push(&SILENCE, 1.).unwrap();
        }
        assert!(a.value.true_peak_dbtp.is_none());
        assert!(a.value.short_term_lufs.is_none_or(|x| x < -80.));
    }
}
