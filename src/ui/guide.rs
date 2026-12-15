//! Optional "First call" guided checklist and contextual "Why silent?" diagnosis.
use super::*;
use crate::audio::Meters;
use crate::signal::{FLOOR, Route, Routes};

pub(super) const TAB: usize = 8;

const AMBER: u32 = 0xf0c574;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Step {
    #[default]
    ChooseMic,
    ConnectOutput,
    ReviewRouting,
    StartMix,
    VerifySignal,
    SelectInCallApp,
}

impl Step {
    const ALL: [Self; 6] = [
        Self::ChooseMic,
        Self::ConnectOutput,
        Self::ReviewRouting,
        Self::StartMix,
        Self::VerifySignal,
        Self::SelectInCallApp,
    ];

    fn index(self) -> usize {
        match self {
            Self::ChooseMic => 0,
            Self::ConnectOutput => 1,
            Self::ReviewRouting => 2,
            Self::StartMix => 3,
            Self::VerifySignal => 4,
            Self::SelectInCallApp => 5,
        }
    }

    fn prev(self) -> Option<Self> {
        self.index().checked_sub(1).map(|i| Self::ALL[i])
    }

    fn next(self) -> Option<Self> {
        Self::ALL.get(self.index() + 1).copied()
    }

    fn title(self) -> &'static str {
        match self {
            Self::ChooseMic => "Choose your microphone",
            Self::ConnectOutput => "Connect an output",
            Self::ReviewRouting => "Review mute and send",
            Self::StartMix => "Start the mix",
            Self::VerifySignal => "Speak and verify signal",
            Self::SelectInCallApp => "Select endpoint in your call app",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::ChooseMic => "Choose mic",
            Self::ConnectOutput => "Output setup",
            Self::ReviewRouting => "Mute & send",
            Self::StartMix => "Start mix",
            Self::VerifySignal => "Verify signal",
            Self::SelectInCallApp => "Call app",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Verification {
    input_id: String,
    output_id: String,
    edit: u64,
    frame: u64,
}

#[derive(Default)]
pub(crate) struct Guide {
    step: Step,
    input_id: Option<String>,
    output_id: Option<String>,
    skipped: [bool; 6],
    verified: Option<Verification>,
    signal_output: Option<String>,
    confirmed_endpoint: Option<String>,
}

impl Guide {
    pub(crate) fn clear_verified(&mut self) {
        self.verified = None;
    }

    pub(crate) fn capture_changed(&mut self, id: &str) {
        if self
            .verified
            .as_ref()
            .is_some_and(|proof| proof.input_id == id)
        {
            self.clear_verified();
        }
    }

    pub(super) fn set_signal_output(&mut self, id: String) {
        self.signal_output = Some(id);
    }

    pub(super) fn selected_signal_output(&self, session: &crate::model::Session) -> Option<usize> {
        session
            .outputs
            .iter()
            .position(|b| Some(b.device.id.as_str()) == self.signal_output.as_deref())
            .or_else(|| session.main_output())
    }

    fn selected_input(&self, session: &crate::model::Session) -> Option<usize> {
        let id = self.input_id.as_deref()?;
        session.inputs.iter().position(|ch| ch.source.id == id)
    }

    fn selected_output(&self, session: &crate::model::Session) -> Option<usize> {
        let id = self.output_id.as_deref()?;
        session.outputs.iter().position(|b| b.device.id == id)
    }

    fn is_latched(&self, input_id: &str, output_id: &str, meters: &Meters, j: usize) -> bool {
        self.verified.as_ref().is_some_and(|proof| {
            proof.input_id == input_id
                && proof.output_id == output_id
                && proof.edit == meters.edit
                && meters.delivered_since(j, proof.frame)
        })
    }
}

impl State {
    pub(crate) fn reset_guide_after_session_load(&mut self) {
        self.guide = Guide::default();
        if self.tab == TAB {
            // Bind the new defaults once. Ordinary route edits must keep the selected IDs.
            open(self);
        }
    }
}

pub(super) fn open(s: &mut State) {
    let input_id = s
        .session
        .inputs
        .get(s.selected)
        .map(|c| c.source.id.clone());
    let output_id = s
        .desk
        .selected(&s.session)
        .or_else(|| s.session.main_output())
        .map(|j| s.session.outputs[j].device.id.clone());
    open_at(s, Step::ChooseMic, input_id, output_id);
}

fn open_at(s: &mut State, step: Step, input_id: Option<String>, output_id: Option<String>) {
    s.number = None;
    s.desk.close_picker();
    s.guide.confirmed_endpoint = None;
    s.guide.step = step;
    if s.guide.input_id != input_id || s.guide.output_id != output_id {
        s.guide.clear_verified();
    }
    s.guide.input_id = input_id;
    s.guide.output_id = output_id;
    s.tab = TAB;
}

fn first_call_current(routes: &Routes<'_>, i: usize, j: usize) -> bool {
    let s = routes.state();
    routes.meters_fresh(i, j)
        && s.engine.as_ref().is_some_and(|e| e.edit == s.meters.edit)
        && s.meters.audition_input().is_none()
        // The guide can verify only the two IDs the user is reviewing.
        && s.guide.input_id.as_deref() == Some(s.session.inputs[i].source.id.as_str())
        && s.guide.output_id.as_deref() == Some(s.session.outputs[j].device.id.as_str())
}

pub(crate) fn observe(s: &mut State) {
    let verifying = s.tab == TAB && s.guide.step == Step::VerifySignal;
    if !verifying && s.guide.verified.is_none() {
        return;
    }
    let Some(i) = s.guide.selected_input(&s.session) else {
        s.guide.clear_verified();
        return;
    };
    let Some(j) = s.guide.selected_output(&s.session) else {
        s.guide.clear_verified();
        return;
    };
    // Keep checking a latched route even on the call app step.
    if !signal_verified(&Routes::new(s), i, j).2 {
        s.guide.clear_verified();
        return;
    }
    let in_id = &s.session.inputs[i].source.id;
    let out_id = &s.session.outputs[j].device.id;
    if !s.guide.is_latched(in_id, out_id, &s.meters, j) {
        s.guide.verified = verifying.then(|| Verification {
            input_id: in_id.clone(),
            output_id: out_id.clone(),
            edit: s.meters.edit,
            frame: s.meters.frames,
        });
    }
}

fn short_name(d: &Device) -> &str {
    let name = d.name.trim();
    if d.app().is_some() {
        let file = name.split('·').next().unwrap_or(name).trim();
        return file.strip_suffix(".exe").unwrap_or(file);
    }
    name.strip_prefix("Microphone (")
        .and_then(|n| n.strip_suffix(')'))
        .or_else(|| name.strip_prefix("Playback · "))
        .unwrap_or(name)
}

fn backup_name<'a>(routes: &Routes<'a>, i: usize) -> Option<&'a str> {
    let meter = routes.live_input(i)?;
    (meter.backup && !meter.offline).then(|| {
        routes.state().session.inputs[i]
            .fallback
            .as_ref()
            .map_or("Backup microphone", short_name)
    })
}

fn capture_name(routes: &Routes<'_>, i: usize) -> String {
    match backup_name(routes, i) {
        Some(name) => format!("{name} (backup)"),
        None => short_name(&routes.state().session.inputs[i].source).into(),
    }
}

fn action_button(
    s: impl Into<String>,
    active: bool,
    f: impl Fn(&mut State, &mut rune::Tx) + 'static,
) -> El {
    let name = s.into();
    bar()
        .px(12.)
        .h(32.)
        .center()
        .radius(7.)
        .fill(c(if active { WINE } else { RAISED }))
        .border(1., c(if active { 0x75404b } else { LINE }))
        .hover(c(0x353641))
        .role("button")
        .label(&name)
        .focusable(true)
        .on_press(f)
        .child(label(name, 13., 600., if active { RED } else { WHITE }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DiagnosisKind {
    NoOutput,
    SendOff,
    OutputMuted,
    Stopping,
    StandbySetup,
    StandbyInputMuted,
    StandbySoloBlocked,
    StandbyOffline,
    Standby,
    Refreshing,
    InputMuted,
    SoloBlocked,
    WaitingForMeters,
    OutputOffline,
    AppOffline,
    InputOffline,
    EchoOffline,
    PushKey,
    Blocked,
    InputQuiet,
    GateClosed,
    ChainQuiet,
    MonoQuiet,
    MediaDucked,
    LowSend,
    Passing,
}

#[derive(Clone)]
enum FixAction {
    Mixer {
        output_id: Option<String>,
        input_id: Option<String>,
        open_app_picker: bool,
    },
    Routing,
    Broadcast,
    TuneEffect(Fx),
    InputSettings,
    Guide(Step),
}

struct Diagnosis {
    kind: DiagnosisKind,
    status: &'static str,
    color: u32,
    summary: String,
    action: Option<(String, FixAction)>,
}

fn no_output() -> Diagnosis {
    Diagnosis {
        kind: DiagnosisKind::NoOutput,
        status: "No output",
        color: AMBER,
        summary: "No output destination is configured yet. Add Faderbird Mic or a playback output in Routing.".into(),
        action: Some(("Open Routing".into(), FixAction::Routing)),
    }
}

fn waiting_for_meters() -> Diagnosis {
    Diagnosis {
        kind: DiagnosisKind::WaitingForMeters,
        status: "Updating meters",
        color: MUTED,
        summary: "Waiting for fresh live readings matching the current routing. Hold on before judging silence.".into(),
        action: None,
    }
}

pub(crate) fn why_silent_summary(
    routes: &Routes<'_>,
    i: usize,
    target: Option<(usize, Route)>,
    mic: &MicrophoneStatus<'_>,
) -> Value {
    let diagnosis = match target {
        Some((j, route)) => diagnose_route(routes, i, j, route, Some(mic)),
        None => no_output(),
    };
    json!({
        "output": target.map(|(j, _)| &routes.state().session.outputs[j].device.id),
        "status": diagnosis.status,
        "summary": diagnosis.summary,
        "action": diagnosis.action.map(|(label, _)| label),
    })
}

#[cfg(test)]
fn diagnose(s: &State, i: usize, j: usize) -> Diagnosis {
    let status = ViewStatus::new(s);
    diagnose_route(
        &status.routes,
        i,
        j,
        status.routes.route(i, j),
        status.configured_microphone(),
    )
}

fn diagnose_route(
    routes: &Routes<'_>,
    i: usize,
    j: usize,
    route: Route,
    mic: Option<&MicrophoneStatus<'_>>,
) -> Diagnosis {
    let s = routes.state();
    let ch = &s.session.inputs[i];
    let bus = &s.session.outputs[j];
    let in_id = ch.source.id.clone();
    let out_id = bus.device.id.clone();
    let in_name = capture_name(routes, i);
    let out_name = short_name(&bus.device);

    // Static session / engine checks do not depend on live meter frames.
    match route.label {
        "Send off" => {
            return Diagnosis {
                kind: DiagnosisKind::SendOff,
                status: "Send off",
                color: AMBER,
                summary: format!(
                    "{in_name} is not sending to {out_name}. Review and enable its send in Mixer."
                ),
                action: Some((
                    "Open Mixer to review send".into(),
                    FixAction::Mixer {
                        output_id: Some(out_id),
                        input_id: Some(in_id),
                        open_app_picker: false,
                    },
                )),
            };
        }
        "Output muted" => {
            return Diagnosis {
                kind: DiagnosisKind::OutputMuted,
                status: "Output muted",
                color: AMBER,
                summary: format!(
                    "{out_name} is muted. Review and unmute the output in Mixer to pass audio."
                ),
                action: Some((
                    "Open Mixer to review output".into(),
                    FixAction::Mixer {
                        output_id: Some(out_id),
                        input_id: Some(in_id),
                        open_app_picker: false,
                    },
                )),
            };
        }
        "Stopping" => {
            return Diagnosis {
                kind: DiagnosisKind::Stopping,
                status: "Stopping",
                color: MUTED,
                summary: "Audio devices are closing. Wait for standby before starting the mix or replacing a source.".into(),
                action: None,
            };
        }
        "Standby" => {
            if let Some((status, summary)) = mic.and_then(MicrophoneStatus::standby_issue) {
                return Diagnosis {
                    kind: DiagnosisKind::StandbySetup,
                    status,
                    color: AMBER,
                    summary: summary.into(),
                    action: Some(("Open Routing".into(), FixAction::Routing)),
                };
            }
            if ch.mute {
                return Diagnosis {
                    kind: DiagnosisKind::StandbyInputMuted,
                    status: "Standby · Muted",
                    color: AMBER,
                    summary: format!(
                        "The mix is in standby and {in_name} is muted. Review mute in Mixer, then click Start mix."
                    ),
                    action: Some((
                        "Open Mixer to review mute".into(),
                        FixAction::Mixer {
                            output_id: Some(out_id),
                            input_id: Some(in_id),
                            open_app_picker: false,
                        },
                    )),
                };
            }
            if !ch.solo && routes.any_solo() {
                return Diagnosis {
                    kind: DiagnosisKind::StandbySoloBlocked,
                    status: "Standby · Solo",
                    color: AMBER,
                    summary: "The mix is in standby and another channel is soloed. Review solos in Mixer, then click Start mix.".into(),
                    action: Some((
                        "Open Mixer to review solos".into(),
                        FixAction::Mixer {
                            output_id: Some(out_id),
                            input_id: Some(in_id),
                            open_app_picker: false,
                        },
                    )),
                };
            }
            if missing_mic(s, ch) {
                return Diagnosis {
                    kind: DiagnosisKind::StandbyOffline,
                    status: "Standby · Offline",
                    color: AMBER,
                    summary: format!(
                        "{in_name} was not found in the last device scan. Reconnect it and refresh in Routing."
                    ),
                    action: Some(("Open Routing".into(), FixAction::Routing)),
                };
            }
            return Diagnosis {
                kind: DiagnosisKind::Standby,
                status: "Standby",
                color: AMBER,
                summary: "The mix is in standby. Click Start mix in the top-right bar to pass audio and read live levels.".into(),
                action: Some((
                    "Open First call guide".into(),
                    FixAction::Guide(Step::StartMix),
                )),
            };
        }
        "Refreshing" => {
            return Diagnosis {
                kind: DiagnosisKind::Refreshing,
                status: "Refreshing",
                color: AMBER,
                summary: "Broadcast return routes pause briefly while Faderbird confirms NVIDIA Broadcast's microphone.".into(),
                action: Some((
                    if s.nv_detected {
                        "Open NVIDIA Broadcast"
                    } else {
                        "Open Routing"
                    }
                    .into(),
                    FixAction::Broadcast,
                )),
            };
        }
        "Input muted" => {
            return Diagnosis {
                kind: DiagnosisKind::InputMuted,
                status: "Input muted",
                color: AMBER,
                summary: format!(
                    "{in_name} is muted. Raw and chain meters still move, but nothing reaches {out_name}."
                ),
                action: Some((
                    "Open Mixer to review mute".into(),
                    FixAction::Mixer {
                        output_id: Some(out_id),
                        input_id: Some(in_id),
                        open_app_picker: false,
                    },
                )),
            };
        }
        "Solo blocked" => {
            let summary = if crate::signal::offline_app_solo(s).is_some() {
                "An offline app channel still has Solo on. Clear solos in Mixer to hear this input."
                    .into()
            } else {
                format!(
                    "Another channel is soloed, blocking {in_name}. Review Solo buttons in Mixer."
                )
            };
            return Diagnosis {
                kind: DiagnosisKind::SoloBlocked,
                status: "Solo blocked",
                color: AMBER,
                summary,
                action: Some((
                    "Open Mixer to review solos".into(),
                    FixAction::Mixer {
                        output_id: Some(out_id),
                        input_id: Some(in_id),
                        open_app_picker: false,
                    },
                )),
            };
        }
        _ => {}
    }

    // Never make quiet, gate, offline, or passing claims from stale or uninitialized meters.
    if !routes.meters_fresh(i, j) || matches!(route.label, "Starting" | "Updating meters") {
        return waiting_for_meters();
    }

    match route.label {
        "Output offline" => {
            let detail = s
                .meters
                .output_error(j)
                .map(|err| format!(" ({err})"))
                .unwrap_or_default();
            Diagnosis {
                kind: DiagnosisKind::OutputOffline,
                status: "Output offline",
                color: AMBER,
                summary: format!(
                    "{out_name} is offline{detail}. Reconnect it or pick another output in Routing."
                ),
                action: Some(("Open Routing".into(), FixAction::Routing)),
            }
        }
        "Offline" => Diagnosis {
            kind: DiagnosisKind::AppOffline,
            status: "App offline",
            color: AMBER,
            summary: format!("{in_name} stopped or restarted. Re-add the app source in Mixer."),
            action: Some((
                "Add app in Mixer".into(),
                FixAction::Mixer {
                    output_id: Some(out_id),
                    input_id: None,
                    open_app_picker: true,
                },
            )),
        },
        "Check mic ID" => Diagnosis {
            kind: DiagnosisKind::InputOffline,
            status: "Check mic ID",
            color: AMBER,
            summary: format!(
                "{in_name} has a different device ID. In Standby, open + Mic and review the replacement."
            ),
            action: Some((
                "Open Mixer".into(),
                FixAction::Mixer {
                    output_id: Some(out_id),
                    input_id: Some(in_id),
                    open_app_picker: false,
                },
            )),
        },
        "Reconnecting" => {
            let detail = s.meters.inputs[i]
                .capture_error
                .as_deref()
                .map(|err| format!(" ({err})"))
                .unwrap_or_default();
            Diagnosis {
                kind: DiagnosisKind::InputOffline,
                status: "Input offline",
                color: AMBER,
                summary: format!(
                    "{in_name} is unavailable{detail}. Reconnect it or choose another source in Routing."
                ),
                action: Some(("Open Routing".into(), FixAction::Routing)),
            }
        }
        "Echo offline" => {
            let detail = s
                .meters
                .reference_error
                .as_deref()
                .map(|err| format!(" ({err})"))
                .unwrap_or_default();
            Diagnosis {
                kind: DiagnosisKind::EchoOffline,
                status: "Echo offline",
                color: AMBER,
                summary: format!(
                    "Echo cancellation is waiting for its speaker reference{detail}. Update it in Routing."
                ),
                action: Some(("Open Routing".into(), FixAction::Routing)),
            }
        }
        "Push key" => {
            let summary = if ch.talk {
                format!(
                    "Hold-to-talk is blocking {in_name}. Hold the push key to speak or change it in Input settings."
                )
            } else {
                format!(
                    "Hold-to-mute is blocking {in_name}. Release the push key or change it in Input settings."
                )
            };
            Diagnosis {
                kind: DiagnosisKind::PushKey,
                status: "Push key",
                color: AMBER,
                summary,
                action: Some(("Open Input settings".into(), FixAction::InputSettings)),
            }
        }
        "Blocked" => Diagnosis {
            kind: DiagnosisKind::Blocked,
            status: "Blocked",
            color: AMBER,
            summary: format!(
                "{in_name} is currently blocked. Check push key, mute, solo and device settings."
            ),
            action: Some(("Open Input settings".into(), FixAction::InputSettings)),
        },
        "Input quiet" => Diagnosis {
            kind: DiagnosisKind::InputQuiet,
            status: "Input quiet",
            color: AMBER,
            summary: format!(
                "Route is open, but raw capture on {in_name} is below −80 dBFS. Speak and check mic hardware mute or input device."
            ),
            action: Some(("Check devices in Routing".into(), FixAction::Routing)),
        },
        "Preview quiet" => Diagnosis {
            kind: DiagnosisKind::ChainQuiet,
            status: "Preview quiet",
            color: AMBER,
            summary: format!(
                "The preset preview on {in_name} is quiet. Keep or cancel it before checking the saved effects."
            ),
            action: None,
        },
        "Gate closed" => Diagnosis {
            kind: DiagnosisKind::GateClosed,
            status: "Gate closed",
            color: AMBER,
            summary: format!(
                "Raw audio is arriving on {in_name}, but the noise gate is closed. Lower the gate threshold while speaking."
            ),
            action: Some(("Tune Noise gate".into(), FixAction::TuneEffect(Fx::Gate))),
        },
        "Chain quiet" => {
            if let Some(fx) = routes.first_quiet_effect(i) {
                Diagnosis {
                    kind: DiagnosisKind::ChainQuiet,
                    status: "Chain quiet",
                    color: AMBER,
                    summary: format!(
                        "Raw audio is present, but signal drops below −80 dBFS at {}.",
                        fx.name()
                    ),
                    action: Some((format!("Tune {}", fx.name()), FixAction::TuneEffect(fx))),
                }
            } else {
                Diagnosis {
                    kind: DiagnosisKind::ChainQuiet,
                    status: "Chain quiet",
                    color: AMBER,
                    summary: format!(
                        "Raw audio is present on {in_name}, but post-chain level is below −80 dBFS. Check input gain and effects."
                    ),
                    action: Some((
                        "Open Mixer to check gain".into(),
                        FixAction::Mixer {
                            output_id: Some(out_id),
                            input_id: Some(in_id),
                            open_app_picker: false,
                        },
                    )),
                }
            }
        }
        crate::signal::MONO_QUIET => Diagnosis {
            kind: DiagnosisKind::MonoQuiet,
            status: crate::signal::MONO_QUIET,
            color: AMBER,
            summary: format!(
                "Averaging left and right puts {in_name} below −80 dBFS on {out_name}. Opposite signals can cancel. Try Stereo in the Mixer."
            ),
            action: Some((
                "Check output mode".into(),
                FixAction::Mixer {
                    output_id: Some(out_id),
                    input_id: Some(in_id),
                    open_app_picker: false,
                },
            )),
        },
        crate::signal::DUCK_QUIET => Diagnosis {
            kind: DiagnosisKind::MediaDucked,
            status: crate::signal::DUCK_QUIET,
            color: AMBER,
            summary: format!(
                "Media ducking is lowering {in_name} by {:.1} dB on {out_name}. Check again after speech stops or reduce Duck media.",
                route.duck_reduction_db
            ),
            action: Some((
                "Review ducking".into(),
                FixAction::Mixer {
                    output_id: Some(out_id),
                    input_id: Some(in_id),
                    open_app_picker: false,
                },
            )),
        },
        "Low send" => Diagnosis {
            kind: DiagnosisKind::LowSend,
            status: "Low send",
            color: AMBER,
            summary: format!(
                "Processed signal is present, but send ({} dB) + output ({} dB) gain puts {out_name} below −80 dBFS.",
                ch.send_gain[j], bus.gain
            ),
            action: Some((
                "Adjust send in Mixer".into(),
                FixAction::Mixer {
                    output_id: Some(out_id),
                    input_id: Some(in_id),
                    open_app_picker: false,
                },
            )),
        },
        "Signal" => Diagnosis {
            kind: DiagnosisKind::Passing,
            status: "Signal passing",
            color: GREEN,
            summary: format!(
                "{in_name} is reaching {out_name} at {}. If your call app is still quiet, confirm its selected microphone.",
                readout(route.contribution)
            ),
            action: Some((
                "Call app setup".into(),
                FixAction::Guide(Step::SelectInCallApp),
            )),
        },
        _ => Diagnosis {
            kind: DiagnosisKind::WaitingForMeters,
            status: "Checking",
            color: MUTED,
            summary: "Checking live signal status.".into(),
            action: None,
        },
    }
}

fn run_fix_action(action: FixAction, s: &mut State, tx: &mut rune::Tx) {
    s.number = None;
    s.desk.close_picker();
    match action {
        FixAction::Mixer {
            output_id,
            input_id,
            open_app_picker,
        } => {
            if let Some(id) = output_id {
                s.desk.select_destination(id);
            }
            if open_app_picker && cfg!(all(windows, not(feature = "portable"))) {
                s.desk.open_app_picker();
            }
            s.tab = 0;
            if let Some(id) = input_id {
                tx.scroll_into_view(format!("deskChannel{id}"));
            }
        }
        FixAction::Routing => {
            s.tab = 1;
        }
        FixAction::Broadcast => {
            s.tab = if s.nv_detected { 2 } else { 1 };
        }
        FixAction::TuneEffect(fx) => {
            s.fx = fx;
            s.inspector = Inspector::Effect;
            s.history.fill(Default::default());
            s.tab = TUNE;
        }
        FixAction::InputSettings => {
            s.inspector = Inspector::Input;
            s.tab = TUNE;
        }
        FixAction::Guide(step) => {
            let in_id = s
                .session
                .inputs
                .get(s.selected)
                .map(|c| c.source.id.clone());
            let out_id = s
                .guide
                .selected_signal_output(&s.session)
                .map(|j| s.session.outputs[j].device.id.clone());
            open_at(s, step, in_id, out_id);
        }
    }
}

/// Contextual "Why silent?" diagnosis panel embedded at the top of Signal check's output panel.
pub(super) fn why_silent(s: &State, status: &ViewStatus<'_>) -> El {
    if s.selected >= s.session.inputs.len() {
        return el();
    }
    let selected_bus = s.guide.selected_signal_output(&s.session);
    let diagnosis = match selected_bus {
        Some(j) => diagnose_route(
            &status.routes,
            s.selected,
            j,
            status.routes.route(s.selected, j),
            status.configured_microphone(),
        ),
        None => no_output(),
    };

    let destination =
        selected_bus.map_or("No output", |j| short_name(&s.session.outputs[j].device));
    let target_line = format!(
        "{}  →  {destination}",
        capture_name(&status.routes, s.selected)
    );

    let mut card = col()
        .key("whySilentCard")
        .padding(12.)
        .gap(8.)
        .radius(9.)
        .fill(c(if diagnosis.kind == DiagnosisKind::Passing {
            0x1d2926
        } else {
            0x252028
        }))
        .border(
            1.,
            c(if diagnosis.kind == DiagnosisKind::Passing {
                0x336958
            } else if diagnosis.color == AMBER {
                0x755c35
            } else {
                LINE
            }),
        )
        .child(
            bar()
                .child(cap("WHY SILENT?"))
                .child(space())
                .child(mono(diagnosis.status, diagnosis.color).key("whySilentStatus")),
        )
        .child(fine(target_line).wrap());

    if s.session.outputs.len() > 1 {
        let mut picker = col().gap(4.);
        for (j, bus) in s.session.outputs.iter().enumerate() {
            let active = selected_bus == Some(j);
            let id = bus.device.id.clone();
            let name = short_name(&bus.device);
            picker = picker.child(
                bar()
                    .key(format!("signalTarget{id}"))
                    .h(26.)
                    .px(9.)
                    .radius(6.)
                    .fill(c(if active { WINE } else { RAISED }))
                    .border(1., c(if active { 0x854152 } else { LINE }))
                    .hover(c(0x353641))
                    .role("button")
                    .label(format!("Diagnose {name}"))
                    .focusable(true)
                    .on_press(move |s: &mut State| {
                        s.desk.select_destination(id.clone());
                        s.guide.set_signal_output(id.clone());
                    })
                    .child(
                        label(name, 12., 600., if active { WHITE } else { MUTED })
                            .grow(1.)
                            .max_lines(1),
                    )
                    .child(mono(
                        if active { "SELECTED" } else { "CHECK" },
                        if active { RED } else { DIM },
                    )),
            );
        }
        card = card.child(picker);
    }

    card = card.child(
        label(diagnosis.summary, 13., 500., WHITE)
            .key("whySilentSummary")
            .wrap(),
    );

    if let Some((action_label, action)) = diagnosis.action {
        card = card.child(
            action_button(
                action_label,
                diagnosis.kind != DiagnosisKind::Passing,
                move |s, tx| run_fix_action(action.clone(), s, tx),
            )
            .key("signalFixAction"),
        );
    }

    card
}

fn output_ready(s: &State, j: usize) -> bool {
    let Some(bus) = s.session.outputs.get(j) else {
        return false;
    };
    if bus.device.is_mixer() {
        cfg!(windows) && s.mic.is_some()
    } else {
        s.meters.output_error(j).is_none()
            && (s.engine.is_some() || s.devices.outputs.iter().any(|d| d.id == bus.device.id))
    }
}

fn routing_ready(routes: &Routes<'_>, i: usize, j: usize) -> bool {
    let s = routes.state();
    let Some(ch) = s.session.inputs.get(i) else {
        return false;
    };
    let Some(bus) = s.session.outputs.get(j) else {
        return false;
    };
    let solo_blocked = !ch.solo && routes.any_solo();
    ch.sends[j] && !ch.mute && !bus.mute && !solo_blocked
}

fn signal_verified(routes: &Routes<'_>, i: usize, j: usize) -> (bool, bool, bool) {
    if !first_call_current(routes, i, j) {
        return (false, false, false);
    }
    verify_current_route(routes.state(), i, j, routes.first_call_route(i, j))
}

fn verify_current_route(s: &State, i: usize, j: usize, route: Route) -> (bool, bool, bool) {
    let meter = &s.meters.inputs[i];
    if s.session.inputs[i].source.media() || meter.offline || meter.backup {
        return (false, false, false);
    }
    let raw_present = meter.window.raw >= FLOOR;
    let route_present = route.passing && route.signal_present;
    let in_id = s.session.inputs[i].source.id.as_str();
    let out_id = s.session.outputs[j].device.id.as_str();
    let verified = (raw_present && route_present)
        || (route.passing && s.guide.is_latched(in_id, out_id, &s.meters, j));
    (raw_present, route_present, verified)
}

fn step_ready(
    routes: &Routes<'_>,
    step: Step,
    input: Option<usize>,
    output: Option<usize>,
) -> bool {
    let s = routes.state();
    match step {
        Step::ChooseMic => input.is_some_and(|i| {
            let ch = &s.session.inputs[i];
            !ch.source.media()
                && !missing_mic(s, ch)
                && !routes.live_input(i).is_some_and(|m| m.offline || m.backup)
        }),
        Step::ConnectOutput => output.is_some_and(|j| output_ready(s, j)),
        Step::ReviewRouting => match (input, output) {
            (Some(i), Some(j)) => routing_ready(routes, i, j),
            _ => false,
        },
        Step::StartMix => input.is_some() && output.is_some() && s.engine.is_some(),
        Step::VerifySignal => match (input, output) {
            (Some(i), Some(j)) => signal_verified(routes, i, j).2,
            _ => false,
        },
        Step::SelectInCallApp => match (input, output) {
            (Some(i), Some(j)) => {
                let device = &s.session.outputs[j].device;
                (device.is_mixer()
                    || device.cable()
                    || s.guide.confirmed_endpoint.as_deref() == Some(device.id.as_str()))
                    && signal_verified(routes, i, j).2
                    && output_ready(s, j)
            }
            _ => false,
        },
    }
}

fn step_choose_mic(routes: &Routes<'_>, selected_input: Option<usize>) -> El {
    let s = routes.state();
    let mut content = col().gap(12.).child(
        fine("Pick the microphone you will speak into. Adding a mic keeps all sends off until you turn them on in Step 3.")
            .wrap(),
    );

    if !s.session.inputs.is_empty() {
        content = content.child(cap("IN YOUR MIXER"));
        for (i, ch) in s.session.inputs.iter().enumerate() {
            let active = selected_input == Some(i);
            let id = ch.source.id.clone();
            let meter = routes.live_input(i);
            let badge = if meter.is_some_and(|m| m.backup && !m.offline) {
                ("BACKUP MIC", AMBER)
            } else if missing_mic(s, ch) || meter.is_some_and(|m| m.offline) {
                ("OFFLINE", AMBER)
            } else if active {
                ("SELECTED", GREEN)
            } else if ch.source.media() {
                ("MEDIA", MUTED)
            } else {
                ("MIC", MUTED)
            };
            content = content.child(
                bar()
                    .key(format!("guidePickExisting{id}"))
                    .px(12.)
                    .py(10.)
                    .radius(8.)
                    .fill(c(if active { WINE } else { RAISED }))
                    .border(1., c(if active { 0x854152 } else { LINE }))
                    .hover(c(0x353641))
                    .role("button")
                    .label(short_name(&ch.source))
                    .focusable(true)
                    .on_press(move |s: &mut State| {
                        let Some(i) = input_index(s, &id) else {
                            return;
                        };
                        s.select(i);
                        s.guide.input_id = Some(id.clone());
                        s.guide.skipped[Step::ChooseMic.index()] = false;
                        s.guide.clear_verified();
                    })
                    .child(mono(
                        format!("{:02}", i + 1),
                        if active { RED } else { DIM },
                    ))
                    .child(body(short_name(&ch.source)).grow(1.).wrap())
                    .child(mono(badge.0, badge.1)),
            );
        }
    }

    let available: Vec<_> = s
        .devices
        .inputs
        .iter()
        .filter(|d| !d.cable() && !s.session.inputs.iter().any(|ch| ch.source.id == d.id))
        .collect();

    content = content.child(line()).child(cap("ADD MICROPHONE"));
    if available.is_empty() {
        content = content.child(
            fine("All detected microphones are already listed above, or no microphones were found yet.")
                .wrap(),
        );
    } else {
        for dev in available {
            let device = dev.clone();
            let id = dev.id.clone();
            content = content.child(
                bar()
                    .key(format!("guideAddMic{id}"))
                    .px(12.)
                    .py(10.)
                    .radius(8.)
                    .fill(c(RAISED))
                    .border(1., c(LINE))
                    .hover(c(0x353641))
                    .role("button")
                    .label(format!("Add {}", short_name(dev)))
                    .focusable(true)
                    .on_press(move |s: &mut State| {
                        add_input(s, &device);
                        if s.session.inputs.iter().any(|ch| ch.source.id == device.id) {
                            s.guide.input_id = Some(device.id.clone());
                            s.guide.skipped[Step::ChooseMic.index()] = false;
                        }
                    })
                    .child(body(short_name(dev)).grow(1.).wrap())
                    .child(mono("+ ADD", WHITE)),
            );
        }
    }

    content.child(
        bar()
            .child(button("Refresh devices", false, State::refresh_devices).key("guideRefreshMics"))
            .child(button("Open Routing", false, |s| s.tab = 1).key("guideOpenRouting")),
    )
}

fn step_connect_output(s: &State, status: &ViewStatus<'_>, selected_output: Option<usize>) -> El {
    let mut content = col().gap(12.);

    if cfg!(windows) {
        content = content
            .child(cap("FADERBIRD MIC (WINDOWS VIRTUAL MICROPHONE)"))
            .child(
                fine("Use Faderbird Mic to send your processed voice straight into Discord, Zoom, Teams or OBS, or pick a portable playback/cable output below.")
                    .wrap(),
            );
        let has_virtual_bus = s.session.outputs.iter().any(|b| b.device.is_mixer());
        if let Some(mic) = &s.mic {
            content = content.child(
                col()
                    .padding(12.)
                    .gap(6.)
                    .radius(8.)
                    .fill(c(0x1d2926))
                    .border(1., c(0x336958))
                    .child(
                        bar()
                            .child(mono("CONNECTED", GREEN))
                            .child(space())
                            .child(body(&mic.endpoint)),
                    )
                    .child(fine("Faderbird Mic is ready for your call app.").wrap()),
            );
        } else if s.attaching.is_some() {
            content = content.child(
                fine(if s.installing {
                    "Setting up Faderbird Mic… Approve Windows setup when prompted."
                } else {
                    "Connecting Faderbird Mic…"
                })
                .wrap(),
            );
        } else if !status.driver_installed() {
            content = content
                .child(
                    fine("Windows will ask for administrator approval. USB devices briefly reconnect. Finish calls and file transfers before installing the driver.")
                        .wrap(),
                )
                .child(
                    button("Install driver and connect", true, State::install_driver)
                        .key("guideInstallDriver"),
                );
            if !s.mic_error.is_empty() && !s.mic_error.contains("Install the Faderbird Mic driver")
            {
                content = content.child(label(&s.mic_error, 12., 500., RED).wrap());
            }
        } else {
            if !s.mic_error.is_empty() {
                content = content.child(label(&s.mic_error, 12., 500., AMBER).wrap());
            }
            content = content.child(
                button("Connect Faderbird Mic", false, State::attach).key("guideConnectMic"),
            );
        }
        if !has_virtual_bus {
            content = content.child(
                button("+ Add Faderbird Mic output", false, |s| {
                    if let Err(e) = s.check_mic_output() {
                        s.error = e.to_string();
                        return;
                    }
                    s.error.clear();
                    let virtual_mic = Device::virtual_mic();
                    let id = virtual_mic.id.clone();
                    s.session.add_bus(virtual_mic);
                    s.guide.output_id = Some(id.clone());
                    s.guide.set_signal_output(id.clone());
                    s.desk.select_destination(id);
                    s.guide.skipped[Step::ConnectOutput.index()] = false;
                    s.changed();
                })
                .key("guideAddVirtualMic"),
            );
        }
        content = content.child(line());
    } else {
        content = content.child(
            fine("Faderbird Mic is Windows-only. Choose a portable playback or virtual cable output for your call app.")
                .wrap(),
        );
    }

    if !s.session.outputs.is_empty() {
        if selected_output.is_none() {
            content = content.child(fine("Pick an output below to check your mix.").wrap());
        }
        content = content.child(cap("CONFIGURED OUTPUTS"));
        for (j, bus) in s.session.outputs.iter().enumerate() {
            let active = selected_output == Some(j);
            let id = bus.device.id.clone();
            let ready = output_ready(s, j);
            let (badge, color) = if !ready {
                ("NOT CONNECTED", AMBER)
            } else if active {
                ("SELECTED", GREEN)
            } else {
                ("READY", MUTED)
            };
            content = content.child(
                bar()
                    .key(format!("guidePickOutput{id}"))
                    .px(12.)
                    .py(10.)
                    .radius(8.)
                    .fill(c(if active { WINE } else { RAISED }))
                    .border(1., c(if active { 0x854152 } else { LINE }))
                    .hover(c(0x353641))
                    .role("button")
                    .label(&bus.device.name)
                    .focusable(true)
                    .on_press(move |s: &mut State| {
                        if output_index(s, &id).is_none() {
                            return;
                        }
                        s.guide.output_id = Some(id.clone());
                        s.guide.set_signal_output(id.clone());
                        s.desk.select_destination(id.clone());
                        s.guide.skipped[Step::ConnectOutput.index()] = false;
                        s.guide.clear_verified();
                    })
                    .child(body(&bus.device.name).grow(1.).wrap())
                    .child(mono(badge, color)),
            );
        }
        if s.session.outputs.iter().any(|b| b.device.is_mixer())
            && s.mic.is_none()
            && selected_output.is_some_and(|j| !s.session.outputs[j].device.is_mixer())
        {
            content = content.child(
                label(
                    "Note: Faderbird Mic is also in your outputs while offline. Connect it or remove it in Routing before starting the mix.",
                    12.,
                    500.,
                    AMBER,
                )
                .wrap(),
            );
        }
    }

    let available: Vec<_> = s
        .devices
        .playback_outputs()
        .filter(|d| output_index(s, &d.id).is_none())
        .collect();

    content = content
        .child(line())
        .child(cap("ADD PORTABLE / PLAYBACK OUTPUT"));
    if available.is_empty() {
        content = content.child(
            fine("All detected playback outputs are already configured, or open Routing to scan devices.")
                .wrap(),
        );
    } else {
        for dev in available {
            let id = dev.id.clone();
            content = content.child(
                bar()
                    .key(format!("guideAddOutput{id}"))
                    .px(12.)
                    .py(10.)
                    .radius(8.)
                    .fill(c(RAISED))
                    .border(1., c(LINE))
                    .hover(c(0x353641))
                    .role("button")
                    .label(format!("Add {}", dev.name))
                    .focusable(true)
                    .on_press(move |s: &mut State| {
                        if !add_playback_output(s, &id) {
                            return;
                        }
                        s.guide.output_id = Some(id.clone());
                        s.guide.set_signal_output(id.clone());
                        s.desk.select_destination(id.clone());
                        s.guide.skipped[Step::ConnectOutput.index()] = false;
                    })
                    .child(body(&dev.name).grow(1.).wrap())
                    .child(mono("+ ADD", WHITE)),
            );
        }
    }

    content.child(
        bar()
            .child(
                button("Refresh devices", false, State::refresh_devices).key("guideRefreshOutputs"),
            )
            .child(button("Open Routing", false, |s| s.tab = 1).key("guideOpenRouting")),
    )
}

fn missing_selection(guide: &Guide, input: Option<usize>, output: Option<usize>) -> El {
    let mut content = col().gap(12.);
    if input.is_none() {
        let message = if guide.input_id.is_some() {
            "Your selected microphone is no longer in the mix."
        } else {
            "Choose the microphone you want to check."
        };
        content = content.child(
            bar().child(body(message).grow(1.).wrap()).child(
                button("Step 1 · Choose mic", true, |s| {
                    s.guide.step = Step::ChooseMic;
                })
                .key("guideChooseMic"),
            ),
        );
    }
    if output.is_none() {
        let message = if guide.output_id.is_some() {
            "Your selected output is no longer in the mix."
        } else {
            "Choose where to send the mix."
        };
        content = content.child(
            bar().child(body(message).grow(1.).wrap()).child(
                button("Step 2 · Choose output", true, |s| {
                    s.guide.step = Step::ConnectOutput;
                })
                .key("guideChooseOutput"),
            ),
        );
    }
    content
}

fn step_review_routing(s: &State, i: usize, j: usize) -> El {
    let ch = &s.session.inputs[i];
    let bus = &s.session.outputs[j];
    let solo_blocked = !ch.solo && s.session.inputs.iter().any(|other| other.solo);
    let out_id = bus.device.id.clone();
    let in_id = ch.source.id.clone();
    let device_label = |prefix: &str, device: &Device| {
        body(format!("{prefix} {}", short_name(device))).wrap_anywhere()
    };

    let mut content = col()
        .gap(12.)
        .child(
            fine("Faderbird never unmutes or turns on sends automatically. Confirm each setting below before going live.")
                .wrap(),
        )
        .child(
            col()
                .padding(12.)
                .gap(10.)
                .radius(9.)
                .fill(c(RAISED))
                .child(
                    bar()
                        .child(
                            col()
                                .grow(1.)
                                .gap(2.)
                                .child(device_label("Input mute ·", &ch.source))
                                .child(fine(if ch.mute {
                                    "Muted — audio will not leave this channel."
                                } else {
                                    "Unmuted — channel can pass audio."
                                })),
                        )
                        .child(mono(
                            if ch.mute { "MUTED" } else { "UNMUTED" },
                            if ch.mute { AMBER } else { GREEN },
                        ))
                        .child(
                            button(
                                if ch.mute { "Unmute input" } else { "Mute input" },
                                ch.mute,
                                toggle_input_mute(in_id.clone()),
                            )
                            .key("guideToggleInputMute"),
                        ),
                )
                .child(line())
                .child(
                    bar()
                        .child(
                            col()
                                .grow(1.)
                                .gap(2.)
                                .child(device_label("Send to", &bus.device))
                                .child(fine(format!("Send level: {} dB", ch.send_gain[j]))),
                        )
                        .child(mono(
                            if ch.sends[j] { "ON" } else { "OFF" },
                            if ch.sends[j] { GREEN } else { AMBER },
                        ))
                        .child(send_switch(s, i, j).key("guideSendSwitch")),
                )
                .child(line())
                .child(
                    bar()
                        .child(
                            col()
                                .grow(1.)
                                .gap(2.)
                                .child(device_label("Output mute ·", &bus.device))
                                .child(fine(format!("Output gain: {} dB", bus.gain))),
                        )
                        .child(mono(
                            if bus.mute { "MUTED" } else { "UNMUTED" },
                            if bus.mute { AMBER } else { GREEN },
                        ))
                        .child(
                            button(
                                if bus.mute {
                                    "Unmute output"
                                } else {
                                    "Mute output"
                                },
                                bus.mute,
                                toggle_output_mute(out_id.clone()),
                            )
                            .key("guideToggleOutputMute"),
                        ),
                ),
        );

    if solo_blocked {
        let out_id_clone = out_id.clone();
        let in_id_clone = in_id.clone();
        content = content.child(
            bar()
                .padding(12.)
                .radius(8.)
                .fill(c(0x2b241d))
                .border(1., c(0x755c35))
                .child(
                    label(
                        "Another input has Solo enabled, which blocks this mic. Review solos in Mixer.",
                        13.,
                        500.,
                        AMBER,
                    )
                    .grow(1.)
                    .wrap(),
                )
                .child(
                    action_button("Review in Mixer", false, move |s, tx| {
                        run_fix_action(
                            FixAction::Mixer {
                                output_id: Some(out_id_clone.clone()),
                                input_id: Some(in_id_clone.clone()),
                                open_app_picker: false,
                            },
                            s,
                            tx,
                        );
                    })
                    .key("guideReviewMixer"),
                ),
        );
    }

    if ch.key != 0 {
        content = content.child(
            bar()
                .padding(12.)
                .radius(8.)
                .fill(c(0x2b241d))
                .border(1., c(0x755c35))
                .child(
                    label(
                        if ch.talk {
                            "Hold-to-talk push key is enabled on this input."
                        } else {
                            "Hold-to-mute push key is enabled on this input."
                        },
                        13.,
                        500.,
                        AMBER,
                    )
                    .grow(1.)
                    .wrap(),
                )
                .child(
                    button("Input settings", false, move |s| {
                        let Some(i) = input_index(s, &in_id) else {
                            return;
                        };
                        s.select(i);
                        s.inspector = Inspector::Input;
                        s.tab = TUNE;
                    })
                    .key("guideReviewPushKey"),
                ),
        );
    }

    let other_sends: Vec<_> = s
        .session
        .outputs
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx != j && ch.sends[*idx])
        .map(|(_, b)| short_name(&b.device))
        .collect();
    if !other_sends.is_empty() {
        content = content.child(
            fine(format!(
                "Also sending to: {}. Confirm this is intentional.",
                other_sends.join(", ")
            ))
            .wrap(),
        );
    }

    content
}

fn step_start_mix(routes: &Routes<'_>, i: usize, j: usize) -> El {
    let s = routes.state();
    let live = s.engine.is_some();
    let needs_mic =
        !live && s.mic.is_none() && s.session.outputs.iter().any(|b| b.device.is_mixer());
    let has_loop = s.session.playback_cycle() || s.feedback(&s.session);
    let summary_route = format!(
        "{}  →  {}",
        capture_name(routes, i),
        short_name(&s.session.outputs[j].device)
    );

    let mut content = col()
        .gap(12.)
        .child(
            fine("Faderbird starts audio only when you explicitly click Start mix in the top-right corner.")
                .wrap(),
        )
        .child(
            col()
                .key("guideStartStatus")
                .padding(14.)
                .gap(8.)
                .radius(9.)
                .fill(c(if live { 0x1d2926 } else { RAISED }))
                .border(1., c(if live { 0x336958 } else { LINE }))
                .child(
                    bar()
                        .child(cap("MIXER ENGINE"))
                        .child(space())
                        .child(mono(
                            if live {
                                "LIVE"
                            } else if s.retiring.is_some() {
                                "STOPPING"
                            } else {
                                "STANDBY"
                            },
                            if live { GREEN } else { AMBER },
                        )),
                )
                .child(body(summary_route).wrap())
                .child(
                    fine(if live {
                        "The mix is running. Continue to Step 5 to speak and verify both input and route contribution."
                    } else if needs_mic {
                        "Connect Faderbird Mic in Step 2 (or remove it in Routing) before clicking Start mix."
                    } else if has_loop {
                        "A feedback loop was detected. Remove the return send in Routing before starting."
                    } else {
                        "Use the Start mix button in the top-right bar whenever you are ready to go live."
                    })
                    .wrap(),
                ),
        );

    if needs_mic {
        content = content.child(
            bar()
                .child(
                    button("Back to Step 2 · Output setup", true, |s| {
                        s.guide.step = Step::ConnectOutput
                    })
                    .key("guideFixSetup"),
                )
                .child(button("Open Routing", false, |s| s.tab = 1)),
        );
    } else if has_loop {
        content = content.child(button("Open Routing", true, |s| s.tab = 1).key("guideFixSetup"));
    }

    content
}

fn step_verify_signal(s: &State, status: &ViewStatus<'_>, i: usize, j: usize) -> El {
    let ch = &s.session.inputs[i];
    let bus = &s.session.outputs[j];
    let fresh = first_call_current(&status.routes, i, j);
    let meter_in = if fresh {
        s.meters.inputs[i].clone()
    } else {
        Default::default()
    };
    let route = status.routes.first_call_route(i, j);
    let contribution = if fresh {
        status.routes.route(i, j).contribution
    } else {
        0.
    };
    let (raw_present, route_present, verified) = if fresh {
        verify_current_route(s, i, j, route)
    } else {
        (false, false, false)
    };
    let diagnosis = if !fresh && route.passing {
        waiting_for_meters()
    } else {
        diagnose_route(&status.routes, i, j, route, status.configured_microphone())
    };

    let (input_badge, input_color) = if !fresh {
        ("WAITING", MUTED)
    } else if meter_in.backup {
        ("BACKUP MIC", AMBER)
    } else if raw_present {
        ("SIGNAL DETECTED", GREEN)
    } else {
        ("QUIET", AMBER)
    };

    let (route_badge, route_color) = if !fresh {
        ("WAITING", MUTED)
    } else if meter_in.backup && route.signal_present {
        ("BACKUP SIGNAL", AMBER)
    } else if route_present {
        ("SIGNAL REACHING OUTPUT", GREEN)
    } else {
        (route.label, AMBER)
    };

    let mut content = col()
        .gap(12.)
        .child(
            fine("Speak at normal volume. Both your raw microphone input AND its own contribution to the chosen output must be present.")
                .wrap(),
        )
        .child(
            col()
                .key("guideVerifyInput")
                .padding(12.)
                .gap(8.)
                .radius(9.)
                .fill(c(RAISED))
                .child(
                    bar()
                        .child(body(format!("1. Input capture · {}", capture_name(&status.routes, i))).grow(1.).wrap())
                        .child(mono(input_badge, input_color)),
                )
                .child(
                    bar()
                        .child(meter(meter_in.raw, 360.))
                        .child(space())
                        .child(mono(if fresh { readout(meter_in.raw) } else { "—".into() }, WHITE)),
                ),
        )
        .child(
            col()
                .key("guideVerifyRoute")
                .padding(12.)
                .gap(8.)
                .radius(9.)
                .fill(c(RAISED))
                .child(
                    bar()
                        .child(
                            body(format!("2. Route contribution · {}", short_name(&bus.device)))
                                .grow(1.)
                                .wrap(),
                        )
                        .child(mono(route_badge, route_color)),
                )
                .child(
                    bar()
                        .child(meter_range(contribution, 360., 80.))
                        .child(space())
                        .child(mono(if fresh { readout(contribution) } else { "—".into() }, WHITE)),
                ),
        );

    if verified {
        content = content.child(
            col()
                .key("guideVerifiedBanner")
                .padding(12.)
                .gap(4.)
                .radius(8.)
                .fill(c(0x1d2926))
                .border(1., c(0x336958))
                .child(mono("VERIFIED", GREEN))
                .child(
                    body(format!(
                        "{} is capturing voice and contributing to {}. Continue to select the endpoint in your call app.",
                        short_name(&ch.source),
                        short_name(&bus.device)
                    ))
                    .wrap(),
                ),
        );
    } else {
        let mut help = col()
            .padding(12.)
            .gap(8.)
            .radius(8.)
            .fill(c(0x252028))
            .border(
                1.,
                c(if diagnosis.color == AMBER {
                    0x755c35
                } else {
                    LINE
                }),
            )
            .child(
                bar()
                    .child(cap("DIAGNOSIS"))
                    .child(space())
                    .child(mono(diagnosis.status, diagnosis.color)),
            )
            .child(label(diagnosis.summary, 13., 500., WHITE).wrap());

        let mut actions = bar();
        if let Some((action_label, action)) = diagnosis.action
            && !matches!(action, FixAction::Guide(_))
        {
            actions = actions.child(
                action_button(action_label, true, move |s, tx| {
                    run_fix_action(action.clone(), s, tx);
                })
                .key("guideVerifyFix"),
            );
        } else if s.engine.is_none() {
            actions = actions.child(
                button("Back to Step 4 · Start mix", true, |s| {
                    s.guide.step = Step::StartMix
                })
                .key("guideVerifyFix"),
            );
        }
        actions = actions.child(open_signal_button(s, i, j));
        help = help.child(actions);
        content = content.child(help);
    }

    content
}

fn open_signal_button(s: &State, i: usize, j: usize) -> El {
    let source = s.session.inputs[i].source.id.clone();
    let out_id = s.session.outputs[j].device.id.clone();
    button("Open Signal check", false, move |s| {
        let Some(i) = input_index(s, &source) else {
            return;
        };
        if output_index(s, &out_id).is_none() {
            return;
        }
        s.select(i);
        s.guide.set_signal_output(out_id.clone());
        s.tab = 4;
    })
    .key("guideOpenSignal")
}

fn step_select_call_app(s: &State, i: usize, j: usize) -> El {
    let device = &s.session.outputs[j].device;
    let (heading, name, hint) = match device {
        d if d.is_mixer() && s.nv.through_mix() => (
            "SELECT IN YOUR CALL APP",
            "Microphone (NVIDIA Broadcast)",
            "Faderbird Mic feeds NVIDIA Broadcast. Select its microphone in the call app.",
        ),
        d if d.is_mixer() => (
            "SELECT IN YOUR CALL APP",
            s.mic
                .as_ref()
                .map_or("Microphone (Faderbird Mic)", |m| m.endpoint.as_str()),
            "Choose this microphone in the call app. Keep Faderbird open and the mix running.",
        ),
        d if d.cable() => (
            "VIRTUAL CABLE",
            d.name.as_str(),
            "Faderbird sends to this playback endpoint. Choose the cable’s matching recording endpoint as the microphone in your call app.",
        ),
        d => (
            "PLAYBACK OUTPUT",
            d.name.as_str(),
            "Headphones and speakers are for listening only. For a virtual output, select its matching recording device as the microphone in your call app. Otherwise, return to Output setup and choose a virtual cable or Faderbird Mic on Windows.",
        ),
    };
    let mut content = col()
        .gap(12.)
        .child(
            col()
                .key("guideEndpoint")
                .padding(14.)
                .gap(8.)
                .radius(9.)
                .fill(c(RAISED))
                .child(cap(heading))
                .child(label(name, 16., 650., WHITE).wrap())
                .child(body(hint).wrap()),
        )
        .child(fine("Run your call app’s microphone test to confirm it receives the mix.").wrap());

    if !device.is_mixer() && !device.cable() {
        let id = device.id.clone();
        let confirmed = s.guide.confirmed_endpoint.as_ref() == Some(&id);
        content = content.child(
            bar().child(
                button(
                    if confirmed {
                        "Recording device confirmed · Undo"
                    } else {
                        "I selected the matching recording device"
                    },
                    confirmed,
                    move |s| s.guide.confirmed_endpoint = (!confirmed).then(|| id.clone()),
                )
                .key("guideConfirmEndpoint"),
            ),
        );
    }
    content.child(bar().child(open_signal_button(s, i, j)))
}

pub(super) fn view(s: &State, status: &ViewStatus<'_>) -> El {
    let input = s.guide.selected_input(&s.session);
    let output = s.guide.selected_output(&s.session);
    let current = s.guide.step;

    let mut steps = scroll("guideSteps").gap(6.);
    for step in Step::ALL {
        let idx = step.index();
        let active = step == current;
        let ready = step_ready(&status.routes, step, input, output);
        let skipped = s.guide.skipped[idx];
        let (status, color) = if ready {
            ("READY", GREEN)
        } else if skipped {
            ("SKIPPED", MUTED)
        } else if active {
            ("NOW", AMBER)
        } else {
            ("PENDING", DIM)
        };
        steps = steps.child(
            bar()
                .key(format!("guideStep{idx}"))
                .px(10.)
                .py(9.)
                .radius(8.)
                .fill(c(if active { WINE } else { RAISED }))
                .border(1., c(if active { 0x854152 } else { LINE }))
                .hover(c(0x353641))
                .role("button")
                .label(step.title())
                .focusable(true)
                .on_press(move |s: &mut State| {
                    s.guide.step = step;
                })
                .child(mono(
                    format!("{:02}", idx + 1),
                    if active { RED } else { DIM },
                ))
                .child(
                    label(
                        step.short(),
                        13.,
                        600.,
                        if active || ready { WHITE } else { MUTED },
                    )
                    .grow(1.)
                    .max_lines(1),
                )
                .child(mono(status, color)),
        );
    }

    let left = panel()
        .w(292.)
        .child(
            bar()
                .child(title("First call"))
                .child(space())
                .child(mono(format!("{} / 6", current.index() + 1), MUTED)),
        )
        .child(fine("Optional checklist. Nothing activates or unmutes automatically.").wrap())
        .child(steps)
        .child(
            button("Close guide", false, |s| {
                s.number = None;
                s.tab = 0;
            })
            .key("guideClose"),
        );

    let ready = step_ready(&status.routes, current, input, output);
    let mut body_content = match (current, input, output) {
        (Step::ChooseMic, ..) => step_choose_mic(&status.routes, input),
        (Step::ConnectOutput, ..) => step_connect_output(s, status, output),
        (_, None, _) | (_, _, None) => missing_selection(&s.guide, input, output),
        (Step::ReviewRouting, Some(i), Some(j)) => step_review_routing(s, i, j),
        (Step::StartMix, Some(i), Some(j)) => step_start_mix(&status.routes, i, j),
        (Step::VerifySignal, Some(i), Some(j)) => step_verify_signal(s, status, i, j),
        (Step::SelectInCallApp, Some(i), Some(j)) => step_select_call_app(s, i, j),
    };
    if let Some(i) = input
        && let Some(backup) = backup_name(&status.routes, i)
    {
        let primary = short_name(&s.session.inputs[i].source);
        let warning = format!(
            "Using {backup} as the backup mic. Reconnect {primary} and speak again to verify it."
        );
        body_content = col()
            .gap(12.)
            .child(
                label(warning, 13., 500., AMBER)
                    .key("guideBackupWarning")
                    .wrap(),
            )
            .child(body_content);
    }

    let mut footer = bar();
    if let Some(prev) = current.prev() {
        footer = footer.child(button("Back", false, move |s| s.guide.step = prev).key("guideBack"));
    }
    footer = footer.child(space());

    if let Some(next) = current.next() {
        let idx = current.index();
        footer = footer
            .child(
                button("Skip", false, move |s| {
                    s.guide.skipped[idx] = true;
                    s.guide.step = next;
                })
                .key("guideSkip"),
            )
            .child(
                button("Next", ready, move |s| {
                    s.guide.skipped[idx] = false;
                    s.guide.step = next;
                })
                .key("guideNext"),
            );
    } else {
        footer = footer.child(
            button("Finish · Open Mixer", true, |s| {
                s.number = None;
                s.tab = 0;
            })
            .key("guideFinish"),
        );
    }

    let right = panel()
        .grow(1.)
        .child(
            bar()
                .child(
                    col()
                        .grow(1.)
                        .gap(3.)
                        .child(cap(&format!("STEP {:02} OF 06", current.index() + 1)))
                        .child(title(current.title())),
                )
                .child(mono(
                    if ready { "READY" } else { "MANUAL CHECK" },
                    if ready { GREEN } else { AMBER },
                )),
        )
        .child(line())
        .child(scroll(&format!("guideContent{}", current.index())).child(body_content))
        .child(line())
        .child(footer);

    row().grow(1.).gap(14.).child(left).child(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{InputMeter, WindowPeaks, WriteStatus};
    use crate::dsp::N;
    use crate::model::OutputMode;

    fn step_ready(s: &State, step: Step, input: Option<usize>, output: Option<usize>) -> bool {
        super::step_ready(&Routes::new(s), step, input, output)
    }

    fn tap(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        rt.state.save = None;
    }

    fn min_runtime(state: State) -> rune::Runtime<State> {
        let mut rt = rune::Runtime::new(
            state,
            super::super::view,
            (1070., 650.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        rt.frame(0.);
        rt
    }

    mod first_call_width {
        use super::*;
        use rune::{ElementInfo, Env, Pick, Runtime};

        const SIZES: [(f32, f32); 2] = [(1070., 650.), (1440., 900.)];
        const MIC: &str =
            "Microphone (Ngā reo o te ao · 収録スタジオ · Émission spéciale · USB Audio Interface)";
        const OUT: &str =
            "Headphones (Te Whanganui-a-Tara · 音声インターフェース · Studio USB 48 kHz)";

        fn review(mic: &str, output: &str) -> State {
            let mut s = State::test_state();
            s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
                supported: cfg!(windows),
                driver_installed: false,
                connected: false,
            });
            // The second input and output share names with the defaults but have distinct IDs.
            let pair = |kind: &str, name: &str| {
                ["a", "b"].map(|id| Device {
                    id: format!("{kind}-{id}"),
                    name: name.into(),
                })
            };
            for device in pair("mic", mic) {
                s.devices.inputs.push(device.clone());
                s.session.inputs.push(Channel::new(device, 0));
            }
            for device in pair("out", output) {
                s.devices.outputs.push(device.clone());
                s.session.add_bus(device);
            }
            s.session.inputs[1].mute = true;
            s.session.outputs[1].mute = true;
            open_at(
                &mut s,
                Step::ReviewRouting,
                Some("mic-b".into()),
                Some("out-b".into()),
            );
            s
        }

        fn visible(rt: &Runtime<State>, e: &ElementInfo) {
            let [x, y, w, h] = e.rect;
            let (width, height) = rt.viewport();
            let in_window = x >= 0. && y >= 0. && x + w <= width && y + h <= height;
            let unclipped = w <= e.visible[2] + 0.01 && h <= e.visible[3] + 0.01;
            assert!(
                w > 0. && h > 0. && e.opacity > 0. && in_window && unclipped,
                "{} clipped at {width}×{height}: {:?}, visible {:?}",
                e.path,
                e.rect,
                e.visible
            );
        }

        fn keyed<'a>(elements: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
            elements
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
        }

        fn reachable(rt: &Runtime<State>, key: &str) {
            let elements = rt.elements();
            let e = keyed(&elements, key);
            visible(rt, e);
            let [x, y, w, h] = e.rect;
            let (cx, cy) = (x + w / 2., y + h / 2.);
            for (x, y) in [
                (cx, cy),
                (x + 1., cy),
                (x + w - 1., cy),
                (cx, y + 1.),
                (cx, y + h - 1.),
            ] {
                let hit = rt.element_at_with(x, y, Pick::new().interactive(true));
                assert_eq!(hit.as_ref().and_then(|e| e.key()), Some(key), "at {x}, {y}");
            }
        }

        #[test]
        fn review_controls_and_navigation() {
            let token = "StudioUSB48kHz".repeat(32);
            for size in SIZES {
                for (mic, output) in [
                    (MIC, "Phones"),
                    ("Mic", OUT),
                    (MIC, OUT),
                    (&token, &token),
                    ("Mic", "Phones"),
                ] {
                    let mut s = review(mic, output);
                    let (tx, updates) = std::sync::mpsc::channel();
                    s.live_sink = Some(tx);
                    let mut expected = s.session.clone();
                    let mut rt = Runtime::new(s, crate::ui::view, size, Env::new(true, 1.));
                    rt.frame(0.);
                    let input = short_name(&expected.inputs[1].source);
                    for (key, label) in [
                        ("guideToggleInputMute", format!("Input mute · {input}")),
                        ("guideToggleOutputMute", format!("Output mute · {output}")),
                        ("guideSendSwitch", format!("Send to {output}")),
                    ] {
                        rt.update(|_, tx| tx.scroll_into_view(key));
                        rt.frame(0.02);
                        rt.settle_all();
                        rt.frame(0.02);
                        reachable(&rt, key);
                        let text = rt.find_by_role_in("guideContent2", "text", &label).unwrap();
                        let [w, h] = text.text_size.unwrap();
                        assert!(text.wrap && !text.text_cut);
                        assert!(w <= text.rect[2] + 1. && h <= text.rect[3] + 1., "{label}");
                        assert!(rt.state.session == expected && rt.state.save.is_none());
                        assert!(rt.state.engine.is_none() && updates.try_recv().is_err());
                    }
                    for key in ["guideBack", "guideSkip", "guideNext", "footerRouting"] {
                        reachable(&rt, key);
                    }
                    for on in [true, false] {
                        rt.click("guideSendSwitch");
                        expected.inputs[1].sends[1] = on;
                        assert!(rt.state.session == expected && rt.state.save.take().is_some());
                        assert!(
                            updates.try_recv().unwrap() == expected && updates.try_recv().is_err()
                        );
                        assert!(rt.state.engine.is_none());
                    }
                    rt.click("guideNext");
                    assert_eq!(rt.state.guide.step, Step::StartMix);
                    assert!(rt.state.session == expected && rt.state.save.is_none());
                    assert!(rt.state.engine.is_none() && updates.try_recv().is_err());
                }
            }
        }

        #[test]
        fn footer_keeps_name_meter_status_mode_and_routing_in_view() {
            let token = "USB".repeat(80);
            for size in SIZES {
                for output in [OUT, &token, "Phones"] {
                    let mut s = review("Mic", output);
                    s.session.outputs[0].mode = OutputMode::Swap;
                    s.engine = Some(crate::audio::test_engine_for(&s.session));
                    let mut rt = Runtime::new(s, crate::ui::view, size, Env::new(true, 1.));
                    rt.frame(0.);
                    reachable(&rt, "footerRouting");
                    let elements = rt.elements();
                    let prefix = format!("{}/", keyed(&elements, "footerBar").path);
                    let mut footer = elements.iter().filter(|e| e.path.starts_with(&prefix));
                    let name = footer.find(|e| e.text.as_deref() == Some(output)).unwrap();
                    assert_eq!(name.accessible_name.as_deref(), Some(output));
                    assert!(name.truncate && !name.wrap);
                    if output != OUT {
                        assert_eq!(name.text_cut, output == token);
                    }
                    let meter = footer
                        .find(|e| e.label.as_deref().is_some_and(|s| s.starts_with("Left ")))
                        .unwrap();
                    let mut right = 0.;
                    for item in [
                        name,
                        meter,
                        keyed(&elements, "mainOutStatus"),
                        keyed(&elements, "mainOutMode"),
                        keyed(&elements, "footerRouting"),
                    ] {
                        visible(&rt, item);
                        assert!(item.rect[0] >= right, "overlap at {}", item.path);
                        right = item.rect[0] + item.rect[2];
                    }
                }
            }
        }
    }

    #[test]
    fn first_call_checklist_at_min_window_without_auto_activation() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.devices.inputs = vec![
                    Device {
                        id: "mic-a".into(),
                        name: "Microphone (USB Studio)".into(),
                    },
                    Device {
                        id: "mic-b".into(),
                        name: "Microphone (Headset)".into(),
                    },
                ];
                s.devices.outputs = vec![
                    Device {
                        id: "phones".into(),
                        name: "Headphones (DAC)".into(),
                    },
                    Device {
                        id: "cable".into(),
                        name: "CABLE Input (VB-Audio)".into(),
                    },
                ];

                let mut rt = min_runtime(s);
                // Discoverable in empty Mixer footer.
                assert_eq!(rt.state.tab, 0);
                tap(&mut rt, "deskFirstCall");
                assert_eq!(rt.state.tab, TAB);
                assert_eq!(rt.state.guide.step, Step::ChooseMic);
                assert!(rt.state.engine.is_none());

                // Step 1: Choose mic without auto-enabling sends or starting mix.
                tap(&mut rt, "guideAddMicmic-a");
                assert_eq!(rt.state.session.inputs.len(), 1);
                assert_eq!(rt.state.session.inputs[0].source.id, "mic-a");
                assert!(rt.state.session.inputs[0].sends.is_empty());
                assert!(rt.state.engine.is_none());
                assert!(step_ready(&rt.state, Step::ChooseMic, Some(0), None));
                let mic = rt.state.devices.inputs.remove(0);
                assert!(!step_ready(&rt.state, Step::ChooseMic, Some(0), None));
                rt.state.devices.inputs.insert(0, mic);
                tap(&mut rt, "guideNext");
                assert_eq!(rt.state.guide.step, Step::ConnectOutput);

                // Step 2: Add portable/playback outputs without auto-enabling sends.
                tap(&mut rt, "guideAddOutputphones");
                tap(&mut rt, "guideAddOutputcable");
                tap(&mut rt, "guidePickOutputphones");
                assert_eq!(rt.state.session.outputs.len(), 2);
                assert_eq!(rt.state.session.inputs[0].sends, [false, false]);
                assert!(rt.state.engine.is_none());

                // Easy back and skip without side effects.
                tap(&mut rt, "guideBack");
                assert_eq!(rt.state.guide.step, Step::ChooseMic);
                tap(&mut rt, "guideSkip");
                assert_eq!(rt.state.guide.step, Step::ConnectOutput);
                assert!(rt.state.guide.skipped[Step::ChooseMic.index()]);
                tap(&mut rt, "guideNext");
                assert_eq!(rt.state.guide.step, Step::ReviewRouting);

                // Step 3: No automatic unmuting or send enabling.
                rt.update(|s, _| {
                    s.session.inputs[0].mute = true;
                    s.session.outputs[0].mute = true;
                });
                rt.frame(0.02);
                assert!(rt.state.session.inputs[0].mute);
                assert!(rt.state.session.outputs[0].mute);
                assert_eq!(rt.state.session.inputs[0].sends, [false, false]);
                assert!(!step_ready(
                    &rt.state,
                    Step::ReviewRouting,
                    Some(0),
                    Some(0)
                ));

                // Explicit manual toggles by the user.
                tap(&mut rt, "guideToggleInputMute");
                assert!(!rt.state.session.inputs[0].mute);
                tap(&mut rt, "guideSendSwitch");
                assert_eq!(rt.state.session.inputs[0].sends, [true, false]);
                tap(&mut rt, "guideToggleOutputMute");
                assert!(!rt.state.session.outputs[0].mute);
                assert!(step_ready(&rt.state, Step::ReviewRouting, Some(0), Some(0)));
                assert!(rt.state.engine.is_none());

                // Step 4: Entering StartMix never auto-starts the engine.
                tap(&mut rt, "guideNext");
                assert_eq!(rt.state.guide.step, Step::StartMix);
                assert!(rt.state.engine.is_none());
                assert!(!step_ready(&rt.state, Step::StartMix, Some(0), Some(0)));

                // Skipping Step 4 works cleanly and back returns to Step 4.
                tap(&mut rt, "guideSkip");
                assert_eq!(rt.state.guide.step, Step::VerifySignal);
                assert!(rt.state.engine.is_none());
                tap(&mut rt, "guideBack");
                assert_eq!(rt.state.guide.step, Step::StartMix);

                // Simulate explicit start via engine fixture.
                rt.update(|s, _| {
                    s.engine = Some(crate::audio::test_engine());
                });
                rt.frame(0.02);
                assert!(step_ready(&rt.state, Step::StartMix, Some(0), Some(0)));
                tap(&mut rt, "guideNext");
                assert_eq!(rt.state.guide.step, Step::VerifySignal);

                // Step 5a: Zero frames -> not verified, no quiet claim.
                assert!(rt.find("guideVerifiedBanner").is_none());
                assert_eq!(
                    diagnose(&rt.state, 0, 0).kind,
                    DiagnosisKind::WaitingForMeters
                );

                // Step 5b: Stale meters (topology mismatch with non-zero frames) -> not verified, no quiet claim.
                rt.update(|s, _| {
                    let mut stale = Meters::default();
                    stale.frames = N as u64;
                    stale.inputs.push(crate::audio::InputMeter {
                        raw: 0.3,
                        processed: 0.3,
                        peak: 0.3,
                        gate_open: true,
                        audible: true,
                        ..Default::default()
                    });
                    stale.outputs.push(0.3);
                    s.meters = stale;
                });
                rt.frame(0.02);
                assert!(!Routes::new(&rt.state).meters_fresh(0, 0));
                assert!(rt.find("guideVerifiedBanner").is_none());
                assert_eq!(
                    diagnose(&rt.state, 0, 0).kind,
                    DiagnosisKind::WaitingForMeters
                );

                // Step 5c: Fresh meters with loud bus mix from elsewhere, quiet selected mic -> NOT verified.
                rt.update(|s, _| {
                    s.session.inputs[0].fallback = Some(s.devices.inputs[1].clone());
                    let mut fresh = first_call_report(s, 0., 0.);
                    fresh.outputs[0] = 0.9;
                    s.meters = fresh;
                });
                rt.frame(0.02);
                assert!(rt.find("guideVerifiedBanner").is_none());
                assert!(!step_ready(&rt.state, Step::VerifySignal, Some(0), Some(0)));

                // Step 5d: Raw mic present but gate closed -> input detected, route NOT verified.
                rt.update(|s, _| {
                    set_mic_levels(&mut s.meters.inputs[0], 0.25, 0.);
                    s.meters.inputs[0].gate_open = false;
                });
                rt.frame(0.02);
                assert!(rt.find("guideVerifiedBanner").is_none());
                assert!(!step_ready(&rt.state, Step::VerifySignal, Some(0), Some(0)));

                // Step 5e: Raw + peak present, but send gain too low -> route NOT verified.
                rt.update(|s, _| {
                    s.meters.inputs[0].gate_open = true;
                    set_mic_levels(&mut s.meters.inputs[0], 0.25, 0.01);
                    s.session.inputs[0].send_gain[0] = -60.;
                });
                rt.frame(0.02);
                assert!(rt.find("guideVerifiedBanner").is_none());
                assert!(!step_ready(&rt.state, Step::VerifySignal, Some(0), Some(0)));

                // Step 5f: Both raw input AND route contribution present -> verified!
                rt.update(|s, _| {
                    s.session.inputs[0].send_gain[0] = 0.;
                    set_mic_levels(&mut s.meters.inputs[0], 0.25, 0.2);
                    s.meters.inputs[0].gate_open = true;
                    s.meters.inputs[0].audible = true;
                    observe(s);
                });
                rt.frame(0.02);
                assert!(
                    rt.state
                        .guide
                        .is_latched("mic-a", "phones", &rt.state.meters, 0)
                );
                assert!(rt.find("guideVerifiedBanner").is_some());
                assert!(step_ready(&rt.state, Step::VerifySignal, Some(0), Some(0)));

                // A switch can start and end between two draws. Returning
                // to a silent primary must not revive an earlier success.
                rt.update(|s, _| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    s.engine.as_mut().unwrap().report = rx;
                    let mut worker = s.meters.clone();
                    worker.test_backup(0, true);
                    tx.send(Ok(worker.clone())).unwrap();
                    worker.test_backup(0, false);
                    worker.inputs[0].audible = true;
                    tx.send(Ok(worker)).unwrap();
                    assert!(s.drain_reports());
                    assert!(!signal_verified(&Routes::new(s), 0, 0).2);
                    set_mic_levels(&mut s.meters.inputs[0], 0.25, 0.2);
                    observe(s);
                    assert!(s.guide.is_latched("mic-a", "phones", &s.meters, 0));
                });

                // Step 6: Select endpoint in call app, then finish back to Mixer.
                tap(&mut rt, "guideNext");
                assert_eq!(rt.state.guide.step, Step::SelectInCallApp);
                assert!(rt.find("guideEndpoint").is_some());
                assert!(!step_ready(
                    &rt.state,
                    Step::SelectInCallApp,
                    Some(0),
                    Some(0)
                ));
                tap(&mut rt, "guideConfirmEndpoint");
                assert!(step_ready(
                    &rt.state,
                    Step::SelectInCallApp,
                    Some(0),
                    Some(0)
                ));

                // Failover on the final step must revoke even a latched success.
                rt.update(|s, _| {
                    s.meters.test_backup(0, true);
                    s.meters.inputs[0].audible = true;
                    s.meters.inputs[0].raw = 0.25;
                    s.meters.inputs[0].peak = 0.2;
                    assert!(!signal_verified(&Routes::new(s), 0, 0).2);
                    observe(s);
                });
                rt.frame(0.02);
                assert!(rt.state.guide.verified.is_none());
                assert!(rt.find("guideBackupWarning").is_some());
                for step in [Step::ChooseMic, Step::VerifySignal, Step::SelectInCallApp] {
                    assert!(!step_ready(&rt.state, step, Some(0), Some(0)));
                }
                tap(&mut rt, "guideBack");
                rt.update(|s, _| observe(s));
                rt.frame(0.02);
                assert!(rt.find("guideVerifiedBanner").is_none());
                assert!(rt.state.guide.verified.is_none());
                assert!(
                    diagnose(&rt.state, 0, 0)
                        .summary
                        .contains("Headset (backup)")
                );
                let report = crate::signal::report(&rt.state, 0);
                assert_eq!(report["input"], "mic-a");
                assert_eq!(report["active_source"]["id"], "mic-b");
                assert_eq!(report["active_source"]["name"], "Microphone (Headset)");
                assert_eq!(report["using_fallback"], true);
                assert_eq!(report["routes"][0]["passing"], true);
                assert_eq!(report["routes"][0]["signal_present"], true);

                // The primary must contribute again before verification resumes.
                rt.update(|s, _| {
                    s.meters.test_backup(0, false);
                    s.meters.inputs[0].audible = true;
                    observe(s);
                });
                rt.frame(0.02);
                assert!(rt.find("guideBackupWarning").is_none());
                assert!(rt.find("guideVerifiedBanner").is_none());
                let report = crate::signal::report(&rt.state, 0);
                assert_eq!(report["active_source"]["id"], "mic-a");
                assert_eq!(report["using_fallback"], false);
                assert_eq!(report["routes"][0]["signal_present"], false);
                rt.update(|s, _| {
                    set_mic_levels(&mut s.meters.inputs[0], 0.25, 0.2);
                    observe(s);
                });
                rt.frame(0.02);
                assert!(rt.find("guideVerifiedBanner").is_some());
                assert!(
                    rt.state
                        .guide
                        .is_latched("mic-a", "phones", &rt.state.meters, 0)
                );
                tap(&mut rt, "guideNext");
                tap(&mut rt, "guideConfirmEndpoint");
                assert!(!step_ready(
                    &rt.state,
                    Step::SelectInCallApp,
                    Some(0),
                    Some(0)
                ));
                tap(&mut rt, "guideFinish");
                assert_eq!(rt.state.tab, 0);

                // Discoverable in populated Mixer footer too, and Close returns to Mixer.
                tap(&mut rt, "deskFirstCall");
                assert_eq!(rt.state.tab, TAB);
                tap(&mut rt, "guideClose");
                assert_eq!(rt.state.tab, 0);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn why_silent_diagnoses_all_blockers_and_navigates_without_mutating() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.tab = 4;
                s.session.inputs.push(Channel::new(
                    Device {
                        id: "mic-1".into(),
                        name: "Microphone (Studio)".into(),
                    },
                    0,
                ));
                let mut rt = min_runtime(s);

                // 1. Setup: no outputs configured -> Routing.
                assert!(rt.find("whySilentCard").is_some());
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 1);

                // Add Faderbird Mic + Headphones and an app input.
                rt.update(|s, _| {
                    s.session.add_bus(Device::virtual_mic());
                    s.session.add_bus(Device {
                        id: "phones".into(),
                        name: "Headphones".into(),
                    });
                    s.session.inputs.push(Channel::new(
                        Device {
                            id: "pid:99:1".into(),
                            name: "Music.exe · 99".into(),
                        },
                        2,
                    ));
                    s.tab = 4;
                });
                rt.frame(0.02);

                // Switch destination inside Signal check to Headphones.
                tap(&mut rt, "signalTargetphones");
                assert_eq!(
                    rt.state.guide.selected_signal_output(&rt.state.session),
                    Some(1)
                );

                // 2. Send off (mic-1 -> phones) -> navigates to Mixer on phones, never enables send.
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::SendOff);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 0);
                assert_eq!(rt.state.desk.selected(&rt.state.session), Some(1));
                assert!(!rt.state.session.inputs[0].sends[1]);

                // 3. Output muted -> navigates to Mixer on phones, never unmutes.
                rt.update(|s, _| {
                    s.session.inputs[0].sends[1] = true;
                    s.session.outputs[1].mute = true;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::OutputMuted);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 0);
                assert_eq!(rt.state.desk.selected(&rt.state.session), Some(1));
                assert!(rt.state.session.outputs[1].mute);

                // 4. Standby with Faderbird Mic not connected -> Setup needed -> Routing.
                rt.update(|s, _| {
                    s.session.outputs[1].mute = false;
                    s.session.inputs[0].sends[0] = true;
                    s.tab = 4;
                });
                rt.frame(0.02);
                tap(&mut rt, "signalTargetvoxarc:mic");
                assert_eq!(diagnose(&rt.state, 0, 0).kind, DiagnosisKind::StandbySetup);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 1);
                assert!(rt.state.engine.is_none());

                // Go live with fixture engine & select phones.
                rt.update(|s, _| {
                    s.engine = Some(crate::audio::test_engine());
                    s.guide.set_signal_output("phones".into());
                    s.session.inputs[0].mute = true;
                    s.tab = 4;
                });
                rt.frame(0.02);

                // 5. Input muted -> Mixer, never unmutes.
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::InputMuted);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 0);
                assert!(rt.state.session.inputs[0].mute);

                // 6. Solo blocked -> Mixer, never clears solo.
                rt.update(|s, _| {
                    s.session.inputs[0].mute = false;
                    s.session.inputs[1].solo = true;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::SoloBlocked);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 0);
                assert!(rt.state.session.inputs[1].solo);

                // 7. Stale meters -> WaitingForMeters (no quiet claim, no misleading fix button).
                rt.update(|s, _| {
                    s.session.inputs[1].solo = false;
                    let mut stale = Meters::default();
                    stale.frames = N as u64;
                    stale.inputs.resize_with(2, || crate::audio::InputMeter {
                        audible: true,
                        ..Default::default()
                    });
                    stale.outputs = vec![0., 0.];
                    s.meters = stale;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(
                    diagnose(&rt.state, 0, 1).kind,
                    DiagnosisKind::WaitingForMeters
                );
                assert!(rt.find("signalFixAction").is_none());

                // 8. Gate closed (fresh meters) -> Tune directly on Fx::Gate.
                rt.update(|s, _| {
                    let mut fresh = Meters::for_session(&s.session);
                    fresh.frames = N as u64;
                    fresh.inputs[0].audible = true;
                    fresh.inputs[0].raw = 0.25;
                    fresh.inputs[0].peak = 0.0;
                    fresh.inputs[0].gate_open = false;
                    s.meters = fresh;
                    s.fx = Fx::Compress;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::GateClosed);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, TUNE);
                assert_eq!(rt.state.fx, Fx::Gate);
                assert!(rt.state.inspector == Inspector::Effect);

                // 9. Chain quiet at Compressor -> Tune directly on Fx::Compress.
                rt.update(|s, _| {
                    s.meters.inputs[0].gate_open = true;
                    s.meters.inputs[0].levels[Fx::Compress as usize].before = 0.2;
                    s.meters.inputs[0].levels[Fx::Compress as usize].after = 0.0;
                    s.fx = Fx::Gate;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::ChainQuiet);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, TUNE);
                assert_eq!(rt.state.fx, Fx::Compress);

                // 10. Low send -> Mixer on phones, gain unchanged.
                rt.update(|s, _| {
                    s.meters.inputs[0].peak = 0.01;
                    s.session.inputs[0].send_gain[1] = -60.;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::LowSend);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 0);
                assert_eq!(rt.state.desk.selected(&rt.state.session), Some(1));
                assert_eq!(rt.state.session.inputs[0].send_gain[1], -60.);

                // 11. Push key -> Tune with Inspector::Input, push key unchanged.
                rt.update(|s, _| {
                    s.session.inputs[0].send_gain[1] = 0.;
                    s.session.inputs[0].key = 0x77;
                    s.meters.inputs[0].audible = false;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::PushKey);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, TUNE);
                assert!(rt.state.inspector == Inspector::Input);
                assert_eq!(rt.state.session.inputs[0].key, 0x77);

                // 12. Input offline / Reconnecting -> Routing.
                rt.update(|s, _| {
                    s.meters.inputs[0].offline = true;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::InputOffline);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 1);

                let mut candidate = rt.state.session.inputs[0].source.clone();
                candidate.id = "replacement".into();
                rt.update(|s, _| s.devices.inputs = vec![candidate]);
                let hint = diagnose(&rt.state, 0, 1);
                assert_eq!(hint.kind, DiagnosisKind::InputOffline);
                assert_eq!(hint.status, "Check mic ID");
                assert!(matches!(hint.action, Some((_, FixAction::Mixer { .. }))));

                // 13. Echo offline -> Routing.
                rt.update(|s, _| {
                    s.session.inputs[0].key = 0;
                    s.session.inputs[0]
                        .stages
                        .iter_mut()
                        .find(|fx| fx.kind == Fx::Echo)
                        .unwrap()
                        .on = true;
                    let mut fresh = Meters::for_session(&s.session);
                    fresh.frames = N as u64;
                    fresh.reference_error = Some("Reference unplugged".into());
                    s.meters = fresh;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::EchoOffline);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 1);

                // 14. Output offline -> Routing.
                rt.update(|s, _| {
                    s.meters.reference_error = None;
                    s.meters.output_errors[1] = Some("Headphones disconnected".into());
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::OutputOffline);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 1);

                // 15. App offline -> Mixer (with App picker on native Windows).
                rt.update(|s, _| {
                    s.meters.output_errors[1] = None;
                    s.session.inputs[1].sends[1] = true;
                    s.meters.inputs[1].offline = true;
                    s.tab = 4;
                });
                rt.frame(0.02);
                tap(&mut rt, "signalInputpid:99:1");
                assert_eq!(rt.state.selected, 1);
                assert_eq!(diagnose(&rt.state, 1, 1).kind, DiagnosisKind::AppOffline);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 0);

                // 16. Input quiet (fresh meters) -> Routing.
                rt.update(|s, _| {
                    s.select(0);
                    s.session.inputs[0]
                        .stages
                        .iter_mut()
                        .find(|fx| fx.kind == Fx::Echo)
                        .unwrap()
                        .on = false;
                    let mut fresh = Meters::for_session(&s.session);
                    fresh.frames = N as u64;
                    fresh.inputs[0].audible = true;
                    s.meters = fresh;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::InputQuiet);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, 1);

                // 17. Passing signal -> Call app setup step in First call guide.
                rt.update(|s, _| {
                    s.meters.inputs[0].raw = 0.3;
                    s.meters.inputs[0].peak = 0.2;
                    s.meters.inputs[0].gate_open = true;
                    s.meters.inputs[0].audible = true;
                    s.tab = 4;
                });
                rt.frame(0.02);
                assert_eq!(diagnose(&rt.state, 0, 1).kind, DiagnosisKind::Passing);
                tap(&mut rt, "signalFixAction");
                assert_eq!(rt.state.tab, TAB);
                assert_eq!(rt.state.guide.step, Step::SelectInCallApp);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    fn first_call_state() -> State {
        let mut s = State::test_state();
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.inputs.push(Channel::new(
            Device {
                id: "mic".into(),
                name: "Mic".into(),
            },
            1,
        ));
        s.engine = Some(crate::audio::test_engine_for(&s.session));
        open(&mut s);
        s.guide.step = Step::VerifySignal;
        s
    }

    fn set_mic_levels(input: &mut InputMeter, raw: f32, peak: f32) {
        input.raw = raw;
        input.peak = peak;
        input.mono_peak = peak;
        input.window = WindowPeaks {
            raw,
            stereo: peak,
            mono: peak,
        };
    }

    fn first_call_report(s: &State, raw: f32, peak: f32) -> Meters {
        let mut report = Meters::for_session(&s.session);
        report.edit = s.engine.as_ref().unwrap().edit;
        report.frames = 4 * N as u64;
        report.inputs[0].audible = true;
        set_mic_levels(&mut report.inputs[0], raw, peak);
        report
    }

    #[test]
    fn first_call_session_retry_needs_fresh_speech_on_the_new_route() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        std::fs::write(&path, b"{broken")?;
        let mut s = first_call_state();
        s.session_store = crate::session_store::SessionStore::open(path.clone()).0;
        assert!(s.session_store.is_blocked());
        s.meters = first_call_report(&s, 0.4, 0.3);
        observe(&mut s);
        assert!(s.guide.verified.is_some());
        s.guide.confirmed_endpoint = s.guide.output_id.clone();
        s.engine = None;
        s.retry_session_load();
        assert!(s.session_store.is_blocked());
        assert_eq!(s.guide.step, Step::VerifySignal);

        let mut repaired = s.session.clone();
        repaired.inputs[0].source.id = "new-mic".into();
        repaired.outputs[0].device.id = "new-phones".into();
        s.devices.inputs.push(repaired.inputs[0].source.clone());
        s.devices.outputs.push(repaired.outputs[0].device.clone());
        let bytes = serde_json::to_vec(&repaired)?;
        std::fs::write(&path, &bytes)?;
        s.retry_session_load();
        assert!(!s.session_store.is_blocked() && s.session == repaired);
        assert!(s.engine.is_none() && !s.start_when_ready && s.save.is_none());
        assert_eq!(s.tab, TAB);
        assert_eq!(s.guide.step, Step::ChooseMic);
        assert!(s.guide.verified.is_none() && s.guide.confirmed_endpoint.is_none());
        assert_eq!(s.meters.frames, 0);
        let input = s.guide.selected_input(&s.session);
        let output = s.guide.selected_output(&s.session);
        assert_eq!((input, output), (Some(0), Some(0)));
        assert!(step_ready(&s, Step::ChooseMic, input, output));
        assert!(step_ready(&s, Step::ConnectOutput, input, output));

        // Advance without reselecting either of the displayed rows.
        s.engine = Some(crate::audio::test_engine_for(&s.session));
        s.guide.step = Step::VerifySignal;
        s.meters = first_call_report(&s, 0., 0.);
        assert_unverified(&mut s);
        s.meters = first_call_report(&s, 0.4, 0.3);
        s.meters.frames *= 2;
        assert!(Routes::new(&s).first_call_route(0, 0).signal_present);
        observe(&mut s);
        assert!(step_ready(&s, Step::VerifySignal, input, output));
        assert!(s.guide.is_latched("new-mic", "new-phones", &s.meters, 0));
        assert!(!step_ready(&s, Step::SelectInCallApp, input, output));
        assert!(s.save.is_none());
        drop(s);
        assert_eq!(std::fs::read(path)?, bytes);
        Ok(())
    }

    #[test]
    fn first_call_session_retry_selects_defaults_only_in_the_open_guide() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        for tab in [4, TAB] {
            std::fs::write(&path, b"{broken")?;
            let mut s = first_call_state();
            s.engine = None;
            s.tab = tab;
            s.session_store = crate::session_store::SessionStore::open(path.clone()).0;
            s.desk.select_destination("phones".into());
            // Both original IDs still exist, but neither is the displayed default.
            let mut repaired = s.session.clone();
            repaired.add_bus(Device::virtual_mic());
            let mut mic = repaired.inputs[0].clone();
            mic.source.id = "primary".into();
            mic.sends[1] = true;
            repaired.inputs[0].mute = true;
            repaired.inputs.push(mic);
            crate::session_store::save_to(&path, &repaired)?;

            s.retry_session_load();
            assert_eq!(s.tab, tab);
            assert_eq!(s.selected, 1);
            assert_eq!(s.session.main_output(), Some(1));
            if tab == TAB {
                assert_eq!(s.guide.input_id.as_deref(), Some("primary"));
                assert_eq!(
                    s.guide.output_id.as_ref(),
                    Some(&s.session.outputs[1].device.id)
                );
            } else {
                assert!(s.guide.input_id.is_none() && s.guide.output_id.is_none());
            }
            assert!(s.engine.is_none() && !s.start_when_ready && s.save.is_none());
        }
        Ok(())
    }

    fn first_call_outputs() -> (State, impl FnMut([f32; 4], bool)) {
        first_call_outputs_with(|_| Ok(WriteStatus::Continuous))
    }

    fn first_call_outputs_with(
        write_secondary: impl FnMut(&crate::dsp::Block) -> anyhow::Result<WriteStatus>,
    ) -> (State, impl FnMut([f32; 4], bool)) {
        let mut s = first_call_state();
        s.session.add_bus(Device {
            id: "monitor".into(),
            name: "Monitor".into(),
        });
        s.session.inputs[0].sends[1] = true;
        s.guide.output_id = Some("monitor".into());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut engine = crate::audio::test_engine_for(&s.session);
        engine.report = rx;
        s.engine = Some(engine);
        let window = crate::audio::test_output_worker(s.session.clone(), tx, write_secondary);
        (s, window)
    }

    #[test]
    fn first_call_playback_queue_eviction_requires_new_speech_only_on_the_affected_output() {
        let next = std::cell::Cell::new(WriteStatus::Continuous);
        let (mut s, mut window) =
            first_call_outputs_with(|_| Ok(next.replace(WriteStatus::Continuous)));
        window([0.4, 0., 0., 0.], false);
        assert!(s.drain_reports());
        assert!(s.guide.verified.is_some());

        // Keep the speech report queued so the next report is dropped.
        // The shared stamp must retire both observed and queued evidence.
        window([0.3; 4], false);
        next.set(WriteStatus::EvictedOldest);
        window([0.; 4], false);
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.drain_reports());
        assert_eq!(s.meters.frames, 8 * N as u64);
        assert!(s.meters.inputs[0].window.raw > FLOOR);
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_none());

        window([0.; 4], false);
        assert!(s.drain_reports());
        assert!(s.meters.window_delivered(1));
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);

        // The write succeeds and retains its meters, but the affected
        // window cannot verify even if the following blocks contain speech.
        next.set(WriteStatus::EvictedOldest);
        window([0.4; 4], false);
        assert!(s.drain_reports());
        assert!(s.meters.output_error(1).is_none());
        assert!(s.meters.outputs[1] > FLOOR);
        assert!(!s.meters.window_delivered(1));
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        s.guide.output_id = Some("phones".into());
        assert!(signal_verified(&Routes::new(&s), 0, 0).2);
        s.guide.output_id = Some("monitor".into());

        window([0.4, 0., 0., 0.], false);
        assert!(s.drain_reports());
        assert!(signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_some());
    }

    #[test]
    fn first_call_requires_delivery_to_the_selected_output_throughout_the_window() {
        let (mut s, mut window) = first_call_outputs();
        // Speech coincides with a failed write and a retry delay. Both writes
        // after reopening succeed, but carry only silence.
        window([0.4, 0.3, 0., 0.], true);
        assert!(s.drain_reports());
        assert!(s.meters.output_error(1).is_none());
        assert_eq!(s.meters.outputs[1], 0.);
        assert!(s.meters.outputs[0] > FLOOR);
        assert!(s.meters.inputs[0].window.stereo >= FLOOR);
        assert!(Routes::new(&s).route(0, 1).signal_present);
        assert_eq!(
            Routes::new(&s).first_call_route(0, 1).label,
            "Updating meters"
        );
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_none());
        s.guide.output_id = Some("phones".into());
        assert!(signal_verified(&Routes::new(&s), 0, 0).2);
        s.guide.output_id = Some("monitor".into());

        window([0.; 4], false);
        assert!(s.drain_reports());
        assert!(Routes::new(&s).route(0, 1).signal_present);
        assert_eq!(Routes::new(&s).first_call_route(0, 1).label, "Input quiet");
        assert_eq!(
            signal_verified(&Routes::new(&s), 0, 1),
            (false, false, false)
        );
        assert!(s.guide.verified.is_none());

        window([0.4, 0., 0., 0.], false);
        assert!(s.drain_reports());
        assert!(signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_some());

        // A mixed window revokes even a latched success. The common input
        // peaks cannot establish which blocks reached this particular output.
        s.guide.step = Step::SelectInCallApp;
        window([0.4; 4], true);
        assert!(s.drain_reports());
        assert!(s.meters.outputs[1] > FLOOR);
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_none());
    }

    #[test]
    fn first_call_dropped_output_failure_invalidates_queued_speech_and_latch() {
        let (mut s, mut window) = first_call_outputs();
        window([0.3; 4], false);
        assert!(s.drain_reports());
        assert!(s.guide.verified.is_some());
        window([0.3; 4], false);
        window([0.3, 0.3, 0., 0.], true);
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.drain_reports());
        assert_eq!(s.meters.frames, 8 * N as u64);
        assert!(s.meters.inputs[0].window.raw > FLOOR);
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_none());

        window([0.; 4], false);
        assert!(s.drain_reports());
        assert!(Routes::new(&s).first_call_route(0, 1).passing);
        assert!(!signal_verified(&Routes::new(&s), 0, 1).2);
        window([0.3; 4], false);
        assert!(s.drain_reports());
        assert!(signal_verified(&Routes::new(&s), 0, 1).2);
        assert!(s.guide.verified.is_some());
    }

    #[test]
    fn first_call_latch_requires_continuous_delivery_between_observed_reports() {
        for (j, id) in [(0, "phones"), (1, "monitor")] {
            let (mut s, mut window) = first_call_outputs();
            s.guide.output_id = Some(id.into());
            window([0.3; 4], false);
            assert!(s.drain_reports());
            assert!(s.guide.verified.is_some());
            s.guide.step = Step::SelectInCallApp;

            // Skip the entire interruption. The next observed window is
            // silent and fully delivered on both destinations.
            window([0.3, 0.3, 0., 0.], true);
            s.engine
                .as_ref()
                .unwrap()
                .report
                .try_recv()
                .unwrap()
                .unwrap();
            window([0.; 4], false);
            assert!(s.drain_reports());
            assert_eq!(s.meters.frames, 12 * N as u64);
            assert!(Routes::new(&s).first_call_route(0, j).passing);
            assert_eq!(signal_verified(&Routes::new(&s), 0, j).2, j == 0);
            assert_eq!(s.guide.verified.is_some(), j == 0);
        }
    }

    #[test]
    fn first_call_silent_new_send_ignores_decaying_display_peaks() {
        let mut s = first_call_state();
        s.session.inputs[0].sends[0] = false;
        s.changed();
        s.meters = first_call_report(&s, 0.4, 0.3);
        observe(&mut s);
        assert!(s.guide.verified.is_none());

        // Speech stopped before the send was enabled. Only the display tails
        // remain in the first report for the new route.
        s.session.inputs[0].sends[0] = true;
        s.changed();
        let mut quiet = first_call_report(&s, 0., 0.);
        quiet.inputs[0].raw = s.meters.inputs[0].raw * 0.94;
        quiet.inputs[0].peak = s.meters.inputs[0].peak * 0.94;
        s.meters = quiet;
        assert!(crate::signal::route(&s, 0, 0).signal_present);
        assert!(
            !signal_verified(&Routes::new(&s), 0, 0).2,
            "silent send must be unverified"
        );
        observe(&mut s);
        assert!(s.guide.verified.is_none());
    }

    #[test]
    fn first_call_queued_speech_before_send_off_on_cannot_verify() {
        let mut s = first_call_state();
        let (tx, rx) = std::sync::mpsc::channel();
        s.engine.as_mut().unwrap().report = rx;
        tx.send(Ok(first_call_report(&s, 0.4, 0.3))).unwrap();
        for enabled in [false, true] {
            s.session.inputs[0].sends[0] = enabled;
            s.changed();
        }
        assert!(s.drain_reports());
        assert!(
            s.guide.verified.is_none(),
            "an old report must stay unverified"
        );
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);

        // Speech at the floor in the first block of the new revision counts
        // even if three silent blocks have already lowered the display.
        let mut fresh = first_call_report(&s, FLOOR, FLOOR);
        assert!(fresh.edit > s.meters.edit);
        fresh.inputs[0].raw *= 0.94_f32.powi(3);
        fresh.inputs[0].peak *= 0.94_f32.powi(3);
        tx.send(Ok(fresh)).unwrap();
        assert!(s.drain_reports());
        assert!(!crate::signal::route(&s, 0, 0).signal_present);
        assert!(s.guide.is_latched("mic", "phones", &s.meters, 0));
    }

    #[test]
    fn first_call_queued_speech_latches_through_silence_until_capture_changes() {
        let mut s = first_call_state();
        let (tx, rx) = std::sync::mpsc::channel();
        s.engine.as_mut().unwrap().report = rx;
        let mut quiet = first_call_report(&s, 0., 0.);
        quiet.frames *= 2;
        tx.send(Ok(first_call_report(&s, 0.4, 0.3))).unwrap();
        tx.send(Ok(quiet.clone())).unwrap();
        assert!(s.drain_reports());
        assert_eq!(
            signal_verified(&Routes::new(&s), 0, 0),
            (false, false, true)
        );
        assert_eq!(s.guide.step, Step::VerifySignal);

        // Both switches took place between delivered reports.
        s.guide.step = Step::SelectInCallApp;
        quiet.test_backup(0, true);
        quiet.test_backup(0, false);
        quiet.inputs[0].audible = true;
        assert_eq!(quiet.inputs[0].capture_changes, 2);
        tx.send(Ok(quiet)).unwrap();
        assert!(s.drain_reports());
        assert!(first_call_current(&Routes::new(&s), 0, 0));
        assert!(s.guide.verified.is_none());
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);
    }

    #[test]
    fn first_call_rejects_latched_and_queued_speech_after_dropped_backup_reports() {
        use std::sync::mpsc::{self, TrySendError};

        let mut s = first_call_state();
        s.session.inputs[0].fallback = Some(Device {
            id: "backup".into(),
            name: "Backup".into(),
        });
        let (tx, rx) = mpsc::sync_channel(1);
        s.engine.as_mut().unwrap().report = rx;
        let mut worker = first_call_report(&s, 0.4, 0.3);
        tx.try_send(Ok(worker.clone())).unwrap();
        assert!(s.drain_reports());
        worker.frames += 4 * N as u64;
        set_mic_levels(&mut worker.inputs[0], 0., 0.);
        tx.try_send(Ok(worker.clone())).unwrap();
        assert!(s.drain_reports());
        assert_eq!(
            signal_verified(&Routes::new(&s), 0, 0),
            (false, false, true)
        );

        // A speech window fills the queue before both path switches.
        worker.frames += 4 * N as u64;
        set_mic_levels(&mut worker.inputs[0], 0.4, 0.3);
        tx.try_send(Ok(worker.clone())).unwrap();
        for backup in [true, false] {
            worker.test_backup(0, backup);
            worker.frames += 4 * N as u64;
            assert!(matches!(
                tx.try_send(Ok(worker.clone())),
                Err(TrySendError::Full(_))
            ));
        }
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);
        assert!(s.drain_reports());
        assert!(s.meters.inputs[0].window.raw >= FLOOR);
        assert_eq!(
            signal_verified(&Routes::new(&s), 0, 0),
            (false, false, false)
        );
        assert!(s.guide.verified.is_none());

        worker.inputs[0].audible = true;
        worker.frames += 4 * N as u64;
        tx.try_send(Ok(worker.clone())).unwrap();
        assert!(s.drain_reports());
        assert!(first_call_current(&Routes::new(&s), 0, 0));
        assert!(crate::signal::route(&s, 0, 0).passing);
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);
        assert!(s.guide.verified.is_none());

        worker.frames += 4 * N as u64;
        set_mic_levels(&mut worker.inputs[0], 0.4, 0.3);
        tx.try_send(Ok(worker)).unwrap();
        assert!(s.drain_reports());
        assert_eq!(signal_verified(&Routes::new(&s), 0, 0), (true, true, true));
        assert!(s.guide.is_latched("mic", "phones", &s.meters, 0));
    }

    #[test]
    fn first_call_latch_cannot_cross_a_new_engine_revision() {
        let mut s = first_call_state();
        s.meters = first_call_report(&s, 0.4, 0.3);
        observe(&mut s);
        assert!(s.guide.verified.is_some());
        // Temporary live updates can publish without going through changed().
        s.update_live();
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);
        s.meters = first_call_report(&s, 0., 0.);
        observe(&mut s);
        assert!(s.guide.verified.is_none());
    }

    fn assert_unverified(s: &mut State) {
        assert!(!signal_verified(&Routes::new(s), 0, 0).2);
        observe(s);
        assert!(s.guide.verified.is_none());
    }

    #[test]
    fn first_call_requires_selected_ids_and_a_microphone() {
        let mut s = first_call_state();
        s.meters = first_call_report(&s, 0.4, 0.3);
        observe(&mut s);
        assert!(s.guide.verified.is_some());
        s.tab = 0;
        s.guide.input_id = Some("removed mic".into());
        assert_unverified(&mut s);
        open(&mut s);
        s.guide.step = Step::VerifySignal;
        observe(&mut s);
        assert!(s.guide.verified.is_some());
        s.guide.output_id = Some("removed output".into());
        assert_unverified(&mut s);

        for id in ["pid:42:123", "loopback:speakers"] {
            s.session.inputs[0].source.id = id.into();
            open(&mut s);
            s.guide.step = Step::VerifySignal;
            s.meters = first_call_report(&s, 0.4, 0.3);
            assert!(crate::signal::route(&s, 0, 0).signal_present);
            assert_unverified(&mut s);
        }
    }

    #[test]
    fn first_call_does_not_count_another_loud_source_or_a_preview() {
        let mut s = first_call_state();
        s.session.inputs.push(Channel::new(
            Device {
                id: "other".into(),
                name: "Other microphone".into(),
            },
            1,
        ));
        s.meters = first_call_report(&s, 0., 0.);
        s.meters.inputs[1].audible = true;
        set_mic_levels(&mut s.meters.inputs[1], 0.9, 0.9);
        s.meters.outputs[0] = 0.9;
        assert!(crate::signal::route(&s, 1, 0).signal_present);
        assert!(!signal_verified(&Routes::new(&s), 1, 0).2);
        assert_unverified(&mut s);

        let mut preview = s.session.clone();
        preview.audition = Some(1);
        s.meters = Meters::for_session(&preview);
        s.meters.frames = 4 * N as u64;
        s.meters.inputs[0].audible = true;
        set_mic_levels(&mut s.meters.inputs[0], 0.4, 0.3);
        assert!(Routes::new(&s).meters_fresh(0, 0));
        assert_unverified(&mut s);
    }

    #[test]
    fn first_call_requires_a_passing_primary_route_even_with_loud_peaks() {
        let mut s = first_call_state();
        s.meters = first_call_report(&s, 0.4, 0.3);
        s.meters.test_backup(0, true);
        s.meters.inputs[0].audible = true;
        set_mic_levels(&mut s.meters.inputs[0], 0.4, 0.3);
        assert_unverified(&mut s);
        s.meters.test_backup(0, false);
        s.meters.inputs[0].audible = true;
        set_mic_levels(&mut s.meters.inputs[0], 0.4, 0.3);
        s.meters.inputs[0].offline = true;
        assert_unverified(&mut s);
        s.meters.inputs[0].offline = false;
        s.meters.inputs[0].audible = false;
        assert_unverified(&mut s);
        s.meters.inputs[0].audible = true;
        s.session.inputs[0].mute = true;
        assert_unverified(&mut s);
        s.session.inputs[0].mute = false;
        s.session.outputs[0].mute = true;
        assert_unverified(&mut s);
        s.session.outputs[0].mute = false;
        observe(&mut s);
        assert!(s.guide.verified.is_some());
        s.meters.output_errors[0] = Some("offline".into());
        assert_unverified(&mut s);
    }

    #[test]
    fn first_call_uses_window_raw_and_post_gain_peaks_in_the_output_mode() {
        let mut s = first_call_state();
        s.meters = first_call_report(&s, 0.4, 0.3);
        s.meters.inputs[0].window.raw = FLOOR / 2.;
        assert_eq!(
            signal_verified(&Routes::new(&s), 0, 0),
            (false, true, false)
        );
        s.meters.inputs[0].window.raw = FLOOR;
        s.meters.inputs[0].window.stereo = 0.01;
        s.session.inputs[0].send_gain[0] = -24.;
        s.session.outputs[0].gain = -24.;
        assert_eq!(
            signal_verified(&Routes::new(&s), 0, 0),
            (true, false, false)
        );
        assert_unverified(&mut s);
        s.session.inputs[0].send_gain[0] = 0.;
        s.session.outputs[0].gain = 0.;

        // Opposite phases cancel on the mono bus despite a loud display tail.
        s.meters.inputs[0].window.mono = 0.;
        s.session.outputs[0].mode = OutputMode::Mono;
        assert_unverified(&mut s);
        s.meters.inputs[0].window.stereo = FLOOR;
        for mode in [OutputMode::Stereo, OutputMode::Swap] {
            s.session.outputs[0].mode = mode;
            assert_eq!(signal_verified(&Routes::new(&s), 0, 0), (true, true, true));
        }
        s.session.outputs[0].mode = OutputMode::Mono;
        s.meters.inputs[0].window.mono = FLOOR;
        observe(&mut s);
        assert!(s.guide.verified.is_some());
    }

    #[test]
    fn observe_latches_only_on_fresh_verified_route_and_clears_on_change() {
        let mut s = first_call_state();

        // Stale meters never latch.
        s.meters.frames = N as u64;
        let fresh = first_call_report(&s, 0.4, 0.3);
        s.meters.inputs.clone_from(&fresh.inputs);
        s.meters.outputs.push(0.3);
        observe(&mut s);
        assert!(s.guide.verified.is_none());

        // Fresh meters with both input and route contribution latch verification.
        s.tab = 0;
        s.meters = fresh.clone();
        observe(&mut s);
        assert!(s.guide.verified.is_none());
        s.tab = TAB;
        s.guide.step = Step::VerifySignal;
        let mut preview = s.session.clone();
        preview.audition = Some(0);
        s.meters = Meters::for_session(&preview);
        s.meters.frames = fresh.frames;
        s.meters.inputs.clone_from(&fresh.inputs);
        observe(&mut s);
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);
        assert!(s.guide.verified.is_none());
        s.meters = fresh;
        observe(&mut s);
        assert_eq!(
            s.guide.verified,
            Some(Verification {
                input_id: "mic".to_owned(),
                output_id: "phones".to_owned(),
                edit: s.meters.edit,
                frame: s.meters.frames,
            })
        );

        // Pausing speech while still live and passing keeps the latch.
        set_mic_levels(&mut s.meters.inputs[0], 0., 0.);
        observe(&mut s);
        assert!(signal_verified(&Routes::new(&s), 0, 0).2);

        // Muting / changing routing immediately clears the latch.
        s.session.inputs[0].mute = true;
        s.changed();
        s.save = None;
        assert!(s.guide.verified.is_none());
        assert!(!signal_verified(&Routes::new(&s), 0, 0).2);
    }
}
