//! Output loudness and read-only checks shared by the desktop and MCP.
use crate::{
    Fx, State,
    audio::{InputMeter, Meters},
    dsp::{Block, db, readout_db as level},
    model::{CaptureReview, CaptureState, OutputMode},
    ui::{MicrophoneStatus, why_silent_summary},
};
use anyhow::Result;
use ebur128::{EbuR128, Mode};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Default, Serialize)]
pub struct Loudness {
    pub momentary_lufs: Option<f32>,
    pub short_term_lufs: Option<f32>,
    pub true_peak_dbtp: Option<f32>,
    pub protection_db: f32,
    // Report this separately from limiting, after accounting for pending edits.
    #[serde(skip)]
    pub duck_reduction_db: f32,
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
            self.value.true_peak_dbtp = level(p);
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

// The same -80 dBFS floor as the editor graphs. This is a level indicator,
// never a voice detector or a claim about a downstream application.
pub(crate) const FLOOR: f32 = 0.0001;
pub(crate) const MONO_QUIET: &str = "Mono quiet";
pub(crate) const DUCK_QUIET: &str = "Media ducked";

pub(crate) fn input_meters_fresh(s: &State, i: usize) -> bool {
    Routes::new(s).input_fresh(i)
}

/// Share session-wide checks only while borrowing the same immutable state.
pub(crate) struct Routes<'a> {
    state: &'a State,
    current: std::cell::OnceCell<bool>,
    solo: std::cell::OnceCell<bool>,
    returns: std::cell::OnceCell<Vec<bool>>,
}

impl<'a> Routes<'a> {
    pub(crate) fn new(state: &'a State) -> Self {
        Self {
            state,
            current: Default::default(),
            solo: Default::default(),
            returns: Default::default(),
        }
    }

    fn meters_current(&self) -> bool {
        let s = self.state;
        *self.current.get_or_init(|| {
            s.engine.is_some() && s.meters.frames > 0 && s.meters.matches(&s.session)
        })
    }

    fn input_fresh(&self, i: usize) -> bool {
        let s = self.state;
        self.meters_current()
            && i < s.meters.inputs.len()
            && (s.meters.audition_input() == Some(i))
                == (s.selected == i && s.active_preset_preview().is_some())
    }
}

pub(crate) fn live_capture(meters: &Meters, i: usize) -> CaptureState {
    match meters.inputs.get(i) {
        Some(m) if meters.frames > 0 => {
            if m.offline {
                CaptureState::Offline
            } else if m.backup {
                CaptureState::Backup
            } else {
                CaptureState::Primary
            }
        }
        _ => CaptureState::Starting,
    }
}

pub(crate) fn capture_review(s: &State, i: usize) -> Option<CaptureReview> {
    let input = s.session.inputs.get(i)?;
    let fallback = input.fallback.as_ref()?;
    let state = if s.engine.is_none() {
        CaptureState::Standby
    } else if !input_meters_fresh(s, i) {
        CaptureState::Starting
    } else {
        live_capture(&s.meters, i)
    };
    Some(CaptureReview {
        fallback_id: fallback.id.clone(),
        state,
        revision: s
            .capture_revisions
            .get(&input.source.id)
            .copied()
            .unwrap_or_default(),
    })
}

pub(crate) fn first_quiet_effect(s: &State, i: usize) -> Option<Fx> {
    quiet_effect(&Routes::new(s), i)
}

fn quiet_effect(routes: &Routes<'_>, i: usize) -> Option<Fx> {
    let s = routes.state;
    if !routes.input_fresh(i) || s.meters.audition_input() == Some(i) {
        return None;
    }
    let meter = &s.meters.inputs[i];
    if meter.offline || !meter.audible || meter.raw < FLOOR || meter.peak >= FLOOR {
        return None;
    }
    s.session.inputs[i].stages.iter().find_map(|stage| {
        let level = meter.levels[stage.kind as usize];
        (stage.on && level.before >= FLOOR && level.after < FLOOR).then_some(stage.kind)
    })
}

// A gate may close because an earlier effect has already silenced its input.
fn gate_blocked(routes: &Routes<'_>, i: usize, meter: &InputMeter) -> bool {
    !meter.gate_open
        && routes.state.session.inputs[i].active(Fx::Gate)
        && quiet_effect(routes, i).is_none_or(|fx| fx == Fx::Gate)
}

#[derive(Clone, Copy)]
pub struct Route {
    pub label: &'static str,
    pub passing: bool,
    pub signal_present: bool,
    pub contribution: f32,
    pub duck_reduction_db: f32,
}

fn ducking_current(routes: &Routes<'_>, j: usize) -> bool {
    let s = routes.state;
    let bus = &s.session.outputs[j];
    bus.duck_db > 0.
        && !bus.mute
        && s.engine
            .as_ref()
            .is_some_and(|engine| engine.media_current(&s.meters, j))
        && routes.meters_current()
        && s.meters.output_error(j).is_none()
}

pub fn duck_reduction_db(s: &State, j: usize) -> f32 {
    Routes::new(s).duck_reduction_db(j)
}

fn measured_reduction(s: &State, j: usize) -> f32 {
    s.meters.loudness.get(j).map_or(0., |m| m.duck_reduction_db)
}

pub(crate) fn live_input(s: &State, i: usize) -> Option<&InputMeter> {
    input_meters_fresh(s, i).then(|| &s.meters.inputs[i])
}

// The primary ID remains the address for controls during failover.
pub(crate) fn active_source<'a>(
    ch: &'a crate::Channel,
    meter: Option<&InputMeter>,
) -> Option<&'a crate::Device> {
    if meter.filter(|m| !m.offline)?.backup {
        ch.fallback.as_ref()
    } else {
        Some(&ch.source)
    }
}

// Never release a solo automatically. Doing so could put an unrelated
// microphone on a call just because a music player exited.
pub fn offline_app_solo(s: &State) -> Option<usize> {
    s.session
        .inputs
        .iter()
        .zip(&s.meters.inputs)
        .position(|(ch, m)| ch.solo && ch.source.app().is_some() && m.offline)
}

pub fn route(s: &State, i: usize, j: usize) -> Route {
    Routes::new(s).route(i, j)
}

impl Routes<'_> {
    pub(crate) fn duck_reduction_db(&self, j: usize) -> f32 {
        if !ducking_current(self, j) {
            return 0.;
        }
        measured_reduction(self.state, j)
    }

    pub(crate) fn enabled(&self, i: usize, j: usize) -> bool {
        self.state.session.inputs[i].sends[j]
    }

    pub(crate) fn route(&self, i: usize, j: usize) -> Route {
        let s = self.state;
        let ch = &s.session.inputs[i];
        let bus = &s.session.outputs[j];
        let meter = s.meters.inputs.get(i).cloned().unwrap_or_default();
        let paused = s.refreshing()
            && State::broadcast_input(ch)
            && self
                .returns
                .get_or_init(|| State::virtual_returns(&s.session))[j];
        // A newly enabled media send needs its first post-duck measurement.
        // Falling back to its input level can report audio the listener never heard.
        let media = bus.duck_db > 0. && ch.source.media() && !meter.backup;
        let peaks = if media && ducking_current(self, j) {
            s.meters.media_peak(i, j)
        } else {
            None
        };
        let blocked = if !ch.sends[j] {
            Some("Send off")
        } else if bus.mute {
            Some("Output muted")
        } else if s.retiring.is_some() {
            Some("Stopping")
        } else if s.engine.is_none() {
            Some("Standby")
        } else if paused {
            Some("Refreshing")
        } else if ch.mute {
            Some("Input muted")
        } else if !ch.solo
            && *self
                .solo
                .get_or_init(|| s.session.inputs.iter().any(|other| other.solo))
        {
            Some("Solo blocked")
        } else if s.meters.frames == 0 || s.meters.inputs.get(i).is_none() {
            Some("Starting")
        } else if !self.input_fresh(i) || j >= s.meters.outputs.len() {
            Some("Updating meters")
        } else if s.meters.output_error(j).is_some() {
            Some("Output offline")
        } else if meter.offline && ch.source.app().is_some() {
            Some("Offline")
        } else if meter.offline && s.mic_replacement(ch).is_some() {
            Some("Check mic ID")
        } else if meter.offline {
            Some("Reconnecting")
        } else if ch.active(Fx::Echo) && s.meters.reference_error.is_some() {
            Some("Echo offline")
        } else if ch.key != 0 && !meter.audible {
            Some("Push key")
        } else if !meter.audible {
            Some("Blocked")
        } else if media && peaks.is_none() {
            Some("Updating meters")
        } else {
            None
        };
        if let Some(label) = blocked {
            return Route {
                label,
                passing: false,
                signal_present: false,
                contribution: 0.,
                duck_reduction_db: 0.,
            };
        }
        // Estimate this source alone before summing and bus limiting. A loud
        // second input must not make an otherwise silent mic appear healthy.
        let duck_reduction_db = if media { measured_reduction(s, j) } else { 0. };
        let gain = crate::dsp::amp(ch.send_gain[j] + bus.gain);
        let (peak, measured) = match bus.mode {
            OutputMode::Mono => (meter.mono_peak, peaks.map(|m| m.mono)),
            OutputMode::Stereo | OutputMode::Swap => (meter.peak, peaks.map(|m| m.stereo)),
        };
        let contribution = measured.unwrap_or(peak) * gain;
        let signal_present = contribution >= FLOOR;
        let label = if signal_present {
            "Signal"
        } else if bus.mode == OutputMode::Mono
            && peaks.map_or(meter.peak, |m| m.stereo) * gain >= FLOOR
        {
            MONO_QUIET
        } else if duck_reduction_db > 0. && peak * gain >= FLOOR {
            DUCK_QUIET
        } else if meter.raw < FLOOR {
            "Input quiet"
        } else if meter.peak >= FLOOR {
            "Low send"
        } else if s.meters.audition_input() == Some(i) {
            "Preview quiet"
        } else if gate_blocked(self, i, &meter) {
            "Gate closed"
        } else {
            "Chain quiet"
        };
        Route {
            label,
            passing: true,
            signal_present,
            contribution,
            duck_reduction_db,
        }
    }
}

pub(crate) const DRY_PLUGIN_NOTE: &str =
    "VST3 receives silence. The insert and downstream meters use the dry signal.";

pub fn notes(s: &State, i: usize) -> Vec<&str> {
    if s.engine.is_some() && !input_meters_fresh(s, i) {
        return vec!["Waiting for updated meter readings."];
    }
    let ch = &s.session.inputs[i];
    let meter = live_input(s, i);
    let m = meter.cloned().unwrap_or_default();
    let mut notes = vec![];
    if s.retiring.is_some() {
        notes.push("Wait for the mix to finish stopping.")
    } else if s.engine.is_none() {
        notes.push("Start the mix for live readings.")
    }
    if let Some(error) = meter.and_then(|meter| meter.capture_error.as_deref()) {
        notes.push(error);
    }
    if ch.source.app().is_some() && (m.offline || m.backup) {
        notes.push(if m.backup {
            "Backup mic active. Re-add the app to restore its audio."
        } else {
            "Source unavailable. Re-add it in Mixer."
        })
    } else if ch.source.playback_id().is_some() && (m.offline || m.backup) {
        notes.push(
            "Playback source unavailable. Faderbird will reconnect when the same device returns.",
        )
    } else if !m.backup && (m.offline || s.engine.is_none()) && s.mic_replacement(ch).is_some() {
        notes.push("A microphone with the same name has a different device ID. In Standby, open + Mic and review the replacement.")
    } else if m.offline {
        notes.push("Microphone unavailable. Faderbird will retry the saved device ID.")
    } else if m.backup {
        notes.push("Backup mic active. Faderbird will switch back when the primary returns.")
    }
    let reference_error = s
        .meters
        .reference_error
        .as_deref()
        .filter(|_| ch.active(Fx::Echo));
    if let Some(error) = reference_error {
        notes.push(
            "Waiting for the echo reference. Reconnect it or choose another device in Routing.",
        );
        notes.push(error);
    }
    if ch.solo && m.offline && ch.source.app().is_some() {
        notes.push(
            "This offline app still has Solo on. Clear all solos in Mixer to hear blocked inputs.",
        );
    }
    if m.plugin_meter_dry {
        notes.push(DRY_PLUGIN_NOTE);
    }
    if ch.mute {
        notes.push("Input muted. Meters before mute still show processing.")
    } else if !ch.solo && s.session.inputs.iter().any(|c| c.solo) {
        notes.push(if offline_app_solo(s).is_some() {
            "An offline app still has Solo on. Clear all solos in Mixer to hear blocked inputs."
        } else {
            "Another source is soloed."
        })
    } else if !m.offline
        && reference_error.is_none()
        && ch.key != 0
        && !m.audible
        && s.meters.frames > 0
        && s.engine.is_some()
    {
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
    if s.engine.is_some() && s.meters.frames > 0 && m.audible {
        // A positive send can bring a quiet pre-send signal above the floor.
        // Diagnose the destination before recommending upstream changes.
        let mut low_send = false;
        let mut mono_quiet = false;
        let mut duck_quiet = false;
        let mut signal_present = false;
        let routes = Routes::new(s);
        for j in 0..s.session.outputs.len() {
            let path = routes.route(i, j);
            signal_present |= path.signal_present;
            match path.label {
                MONO_QUIET => mono_quiet = true,
                DUCK_QUIET => duck_quiet = true,
                "Low send" => low_send = true,
                _ => {}
            }
        }
        if duck_quiet {
            notes.push("Media ducking is lowering the quiet send. Check again after the microphone goes quiet.");
        }
        if mono_quiet {
            notes.push("Mono averages left and right. Opposite phases can cancel. Try Stereo on the quiet output.");
        } else if !signal_present && !duck_quiet && m.raw < FLOOR {
            notes.push(
                "No raw signal above −80 dBFS. Speak and check the device mute and input level.",
            );
        } else if !signal_present && !duck_quiet && m.peak < FLOOR {
            if s.meters.audition_input() == Some(i) {
                notes.push("Finish the preset preview to check the saved chain.");
            } else if gate_blocked(&routes, i, &m) {
                notes.push("Gate closed. Check the threshold while speaking.");
            } else {
                notes.push("The raw signal is present. Check gain and the first quiet effect in the chain.");
            }
        }
        if low_send {
            notes.push("Check the send and output gain on the quiet route.");
        }
    }
    if s.meters.audition_input() == Some(i) {
        return notes;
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

pub fn stereo(m: crate::audio::StereoMeter) -> serde_json::Value {
    serde_json::json!({"left_db":level(m.level[0]), "right_db":level(m.level[1]),
        "left_hold_db":level(m.held[0]), "right_hold_db":level(m.held[1])})
}

pub(crate) fn with_readiness(s: &State, mic: &MicrophoneStatus<'_>, mut data: Value) -> Value {
    data["running"] = json!(s.engine.is_some());
    data["stopping"] = json!(s.retiring.is_some());
    data["microphone"] = json!(mic);
    data["autosave"] = s.session_store.autosave_status(s.save.is_some());
    data
}

pub(crate) fn main_diagnosis(s: &State, i: usize, mic: &MicrophoneStatus<'_>) -> Value {
    let target = s.session.main_output().map(|j| (j, route(s, i, j)));
    why_silent_summary(s, i, target, mic)
}

pub fn report(s: &State, i: usize) -> Value {
    let ch = &s.session.inputs[i];
    let mic = MicrophoneStatus::from_state(s);
    let meter = live_input(s, i);
    let m = meter.cloned().unwrap_or_default();
    let active_source = active_source(ch, meter);
    let backup_note = active_source
        .filter(|_| m.backup)
        .map(|device| format!("Live levels come from {}.", device.name));
    let mut notes = notes(s, i);
    notes.extend(backup_note.as_deref());
    let routes = Routes::new(s);
    let paths:Vec<_>=s.session.outputs.iter().enumerate().map(|(j,b)|{
        let path = routes.route(i,j);
        json!({"output":b.device.id,"name":b.device.name,"send":ch.sends[j],"mute":b.mute,"mode":b.mode,
        "why_silent":why_silent_summary(s, i, Some((j, path)), &mic),
        "duck_db":b.duck_db,"duck_reduction_db":path.duck_reduction_db,
        "output_error":s.meters.output_error(j),"send_gain_db":ch.send_gain[j],"output_gain_db":b.gain,"passing":path.passing,
        "status":path.label,"signal_present":path.signal_present,"contribution_peak_db":level(path.contribution),
        "mix_stereo":stereo(s.meters.stereo_outputs.get(j).copied().unwrap_or_default()),"mix_peak_db":level(s.meters.outputs.get(j).copied().unwrap_or_default()),"mix":s.meters.loudness.get(j)})
    }).collect();
    let why_silent = s
        .session
        .main_output()
        .map(|j| paths[j]["why_silent"].clone())
        .unwrap_or_else(|| why_silent_summary(s, i, None, &mic));
    with_readiness(
        s,
        &mic,
        json!({"input":ch.source.id,"name":ch.source.name,"active_source":active_source,"raw_peak_db":level(m.raw),
        "why_silent":why_silent,"first_quiet_effect":first_quiet_effect(s, i),
        "plugin_meter_dry":m.plugin_meter_dry,
        "processed_stereo":stereo(m.stereo),"processed_peak_db":level(m.processed),"post_mute_peak_db":level(m.peak),"audible":m.audible,
        "echo_reference_error":s.meters.reference_error.as_deref(),"offline":m.offline,"capture_error":m.capture_error.as_deref(),"using_fallback":m.backup,
        "compression_db":reduction(&m,Fx::Compress),"limiting_db":reduction(&m,Fx::Limit),
        "notes":notes,"routes":paths}),
    )
}
pub fn reduction(m: &InputMeter, kind: Fx) -> f32 {
    m.levels[kind as usize].reduction_db
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{N, SILENCE};

    #[test]
    fn active_source_requires_current_live_capture() {
        let mut s = State::test_state();
        let mut ch = crate::Channel::new(crate::Device::default(), 0);
        ch.fallback = Some(crate::Device {
            id: "backup".into(),
            name: "Headset".into(),
        });
        s.session.inputs.push(ch);
        s.meters = crate::audio::Meters::for_session(&s.session);
        s.meters.inputs[0].backup = true;
        s.meters.frames = N as u64;
        assert!(report(&s, 0)["active_source"].is_null());
        s.engine = Some(crate::audio::test_engine());
        let active = report(&s, 0);
        assert_eq!(active["active_source"]["id"], "backup");
        assert!(active["notes"].to_string().contains("Headset"));

        s.meters.inputs[0] = InputMeter {
            offline: true,
            ..Default::default()
        };
        assert!(report(&s, 0)["active_source"].is_null());
        s.meters.inputs[0].offline = false;
        s.meters.inputs[0].backup = true;
        s.session.inputs[0].fallback.as_mut().unwrap().id = "replacement".into();
        let stale = report(&s, 0);
        assert!(stale["active_source"].is_null());
        assert_eq!(stale["using_fallback"], false);
        assert!(!stale["notes"].to_string().contains("Headset"));
    }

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
