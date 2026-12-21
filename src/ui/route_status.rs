//! Shared destination, header, and per-send route state across Mixer, Routing, and MAIN OUT.
use super::*;
use crate::model::Bus;

pub(super) const AMBER: u32 = 0xf0c574;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VirtualMicProbe {
    pub supported: bool,
    pub driver_installed: bool,
    pub connected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct VirtualMicFacts {
    pub supported: bool,
    pub driver_installed: bool,
    pub connected: bool,
    #[serde(rename = "connecting")]
    pub attaching: bool,
    pub installing: bool,
}

impl VirtualMicFacts {
    pub(super) fn availability(s: &State) -> (bool, bool) {
        #[cfg(test)]
        if let Some(probe) = s.desk.test_virtual_mic {
            return (probe.supported, probe.connected);
        }
        (cfg!(windows), s.mic.is_some())
    }

    fn from_state(s: &State) -> Self {
        let (supported, connected) = Self::availability(s);
        #[cfg(not(test))]
        let driver_installed = connected || crate::microphone::installed();
        #[cfg(test)]
        let driver_installed = s
            .desk
            .test_virtual_mic
            .map_or(connected, |probe| probe.driver_installed);
        Self {
            supported,
            driver_installed,
            connected,
            attaching: s.attaching.is_some(),
            installing: s.configuring_mic(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum VirtualMicState {
    Unsupported,
    SetupNeeded,
    Installing,
    Connecting,
    Offline,
    Connected,
}

#[derive(serde::Serialize)]
pub(crate) struct MicrophoneStatus<'a> {
    #[serde(flatten)]
    facts: VirtualMicFacts,
    state: VirtualMicState,
    configured: bool,
    error: &'a str,
}

impl<'a> MicrophoneStatus<'a> {
    pub(crate) fn from_state(s: &'a State) -> Self {
        let facts = VirtualMicFacts::from_state(s);
        Self {
            facts,
            state: VirtualMicState::resolve(facts),
            configured: s.session.outputs.iter().any(|b| b.device.is_mixer()),
            error: &s.mic_error,
        }
    }

    pub(super) fn standby_issue(&self) -> Option<(&'static str, &'static str)> {
        if !self.configured {
            return None;
        }
        let guidance = match self.state {
            VirtualMicState::Unsupported => {
                "Faderbird Mic requires Windows. Choose a playback output in Routing."
            }
            VirtualMicState::SetupNeeded => {
                "Set up Faderbird Mic or remove it in Routing before starting the mix."
            }
            VirtualMicState::Installing => {
                "Wait for Faderbird Mic setup to finish before starting the mix."
            }
            VirtualMicState::Connecting => {
                "Wait for Faderbird Mic to connect before starting the mix."
            }
            VirtualMicState::Offline => {
                "Faderbird Mic is offline. Reconnect it or remove it in Routing before starting the mix."
            }
            VirtualMicState::Connected => return None,
        };
        Some((self.state.label(), guidance))
    }
}

impl VirtualMicState {
    fn label(self) -> &'static str {
        match self {
            Self::Unsupported => "Unavailable",
            Self::SetupNeeded => "Setup needed",
            Self::Installing => "Setting up…",
            Self::Connecting => "Connecting…",
            Self::Offline => "Offline",
            Self::Connected => "Connected",
        }
    }

    pub(super) fn resolve(facts: VirtualMicFacts) -> Self {
        if !facts.supported {
            Self::Unsupported
        } else if facts.connected {
            Self::Connected
        } else if facts.attaching && facts.installing {
            Self::Installing
        } else if facts.attaching {
            Self::Connecting
        } else if !facts.driver_installed {
            Self::SetupNeeded
        } else {
            Self::Offline
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum OutputStatus {
    SetupNeeded,
    Installing,
    Connecting,
    Unavailable,
    Offline,
    Stopping,
    Muted { live: bool, connected_mic: bool },
    ConnectedStandby,
    Standby,
    Quiet,
    Signal(f32),
}

impl OutputStatus {
    pub(super) fn for_bus(
        bus: &Bus,
        live: bool,
        stopping: bool,
        output_error: bool,
        peak: f32,
        vmic: Option<VirtualMicState>,
    ) -> Self {
        let is_mic = vmic.is_some();
        if live {
            if output_error {
                return Self::Offline;
            }
            if vmic == Some(VirtualMicState::Unsupported) {
                return Self::Unavailable;
            }
            if bus.mute {
                return Self::Muted {
                    live: true,
                    connected_mic: is_mic,
                };
            }
            return if peak >= LEVEL_READOUT_MIN {
                Self::Signal(peak)
            } else {
                Self::Quiet
            };
        }
        if stopping {
            return Self::Stopping;
        }
        if let Some(vmic) = vmic
            && vmic != VirtualMicState::Connected
        {
            return Self::from_unavailable_mic(vmic);
        }
        if bus.mute {
            return Self::Muted {
                live: false,
                connected_mic: is_mic,
            };
        }
        if is_mic {
            Self::ConnectedStandby
        } else {
            Self::Standby
        }
    }

    fn from_unavailable_mic(vmic: VirtualMicState) -> Self {
        match vmic {
            VirtualMicState::Unsupported => Self::Unavailable,
            VirtualMicState::SetupNeeded => Self::SetupNeeded,
            VirtualMicState::Installing => Self::Installing,
            VirtualMicState::Connecting => Self::Connecting,
            VirtualMicState::Offline => Self::Offline,
            VirtualMicState::Connected => Self::ConnectedStandby,
        }
    }

    pub(super) fn color(self) -> u32 {
        match self {
            Self::SetupNeeded
            | Self::Installing
            | Self::Connecting
            | Self::Unavailable
            | Self::Offline => AMBER,
            Self::Muted { .. } => RED,
            Self::ConnectedStandby => GREEN,
            Self::Stopping | Self::Standby | Self::Quiet => MUTED,
            Self::Signal(p) => {
                if p >= 0.93 {
                    RED
                } else {
                    GREEN
                }
            }
        }
    }

    pub(super) fn text(self) -> String {
        match self {
            Self::SetupNeeded => VirtualMicState::SetupNeeded.label().into(),
            Self::Installing => VirtualMicState::Installing.label().into(),
            Self::Connecting => VirtualMicState::Connecting.label().into(),
            Self::Unavailable => VirtualMicState::Unsupported.label().into(),
            Self::Offline => VirtualMicState::Offline.label().into(),
            Self::Stopping => "Stopping…".into(),
            Self::Muted { .. } => "Muted".into(),
            Self::ConnectedStandby => "Connected · Standby".into(),
            Self::Standby => "Standby".into(),
            Self::Quiet => "Live · Quiet".into(),
            Self::Signal(p) => readout(p),
        }
    }

    pub(super) fn badge(self) -> El {
        match self {
            Self::Signal(_) => mono(self.text(), self.color()),
            _ => label(self.text(), 12., 600., self.color()).max_lines(1),
        }
    }
}

/// Driver discovery is synchronous on Windows. Probe only on demand, once per view.
pub(super) struct ViewStatus<'a> {
    state: &'a State,
    mic: std::cell::OnceCell<MicrophoneStatus<'a>>,
    pub(super) routes: crate::signal::Routes<'a>,
}

impl<'a> ViewStatus<'a> {
    pub(super) fn new(state: &'a State) -> Self {
        Self {
            state,
            mic: Default::default(),
            routes: crate::signal::Routes::new(state),
        }
    }

    fn microphone(&self) -> &MicrophoneStatus<'a> {
        self.mic
            .get_or_init(|| MicrophoneStatus::from_state(self.state))
    }

    pub(super) fn configured_microphone(&self) -> Option<&MicrophoneStatus<'a>> {
        self.state
            .session
            .outputs
            .iter()
            .any(|bus| bus.device.is_mixer())
            .then(|| self.microphone())
    }

    pub(super) fn driver_installed(&self) -> bool {
        self.microphone().facts.driver_installed
    }

    pub(super) fn output(&self, index: usize) -> OutputStatus {
        let s = self.state;
        let bus = &s.session.outputs[index];
        let peak = s.meters.outputs.get(index).copied().unwrap_or_default();
        OutputStatus::for_bus(
            bus,
            s.engine.is_some(),
            s.retiring.is_some(),
            s.meters.output_error(index).is_some(),
            peak,
            bus.device.is_mixer().then(|| self.microphone().state),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeaderAction {
    Start,
    Stop,
    OpenRouting,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeaderStatus {
    pub dot: u32,
    pub status: &'static str,
    pub status_color: u32,
    pub cta: &'static str,
    pub cta_label: &'static str,
    pub action: HeaderAction,
}

impl ViewStatus<'_> {
    pub(super) fn header(&self) -> HeaderStatus {
        let s = self.state;
        let main_status = s.session.main_output().map(|i| self.output(i));
        header_from(
            s.engine.is_some(),
            s.retiring.is_some(),
            s.session.outputs.is_empty(),
            self.configured_microphone(),
            main_status,
        )
    }
}

fn header_from(
    live: bool,
    stopping: bool,
    no_outputs: bool,
    vmic: Option<&MicrophoneStatus<'_>>,
    main_status: Option<OutputStatus>,
) -> HeaderStatus {
    if live {
        let (dot, status, status_color) = match main_status {
            Some(OutputStatus::Offline) => (AMBER, "Live · Offline", AMBER),
            Some(OutputStatus::Muted { .. }) => (RED, "Live · Muted", RED),
            _ => (GREEN, "Live", MUTED),
        };
        return HeaderStatus {
            dot,
            status,
            status_color,
            cta: "Stop mix",
            cta_label: "Stop mix",
            action: HeaderAction::Stop,
        };
    }
    if stopping {
        return HeaderStatus {
            dot: DIM,
            status: "Stopping…",
            status_color: MUTED,
            cta: "Stopping…",
            cta_label: "Stopping mix",
            action: HeaderAction::Disabled,
        };
    }
    if no_outputs {
        return HeaderStatus {
            dot: DIM,
            status: "No output",
            status_color: MUTED,
            cta: "Choose output",
            cta_label: "Choose an output in Routing",
            action: HeaderAction::OpenRouting,
        };
    }
    if let Some(mic) = vmic {
        let vmic = mic.state;
        let (cta, cta_label) = match vmic {
            VirtualMicState::SetupNeeded => ("Set up mic", "Set up Faderbird Mic"),
            VirtualMicState::Installing => (vmic.label(), "Setting up Faderbird Mic"),
            VirtualMicState::Connecting => (vmic.label(), "Connecting Faderbird Mic"),
            VirtualMicState::Offline if mic.error == crate::STALE_MIC => {
                ("Repair mic", "Open Routing to repair Faderbird Mic")
            }
            VirtualMicState::Offline => ("Connect mic", "Connect Faderbird Mic"),
            VirtualMicState::Unsupported => ("Choose output", "Choose an output in Routing"),
            VirtualMicState::Connected => {
                let (dot, status, status_color) = match main_status {
                    Some(OutputStatus::Muted {
                        connected_mic: true,
                        ..
                    }) => (RED, "Connected · Muted", RED),
                    _ => (GREEN, "Connected · Standby", MUTED),
                };
                return HeaderStatus {
                    dot,
                    status,
                    status_color,
                    cta: "Start mix",
                    cta_label: "Start mix",
                    action: HeaderAction::Start,
                };
            }
        };
        return HeaderStatus {
            dot: AMBER,
            status: vmic.label(),
            status_color: AMBER,
            cta,
            cta_label,
            action: HeaderAction::OpenRouting,
        };
    }
    let (dot, status, status_color) = match main_status {
        Some(OutputStatus::Muted { .. }) => (RED, "Standby · Muted", RED),
        _ => (DIM, "Standby", MUTED),
    };
    HeaderStatus {
        dot,
        status,
        status_color,
        cta: "Start mix",
        cta_label: "Start mix",
        action: HeaderAction::Start,
    }
}

pub(super) struct SendStatus {
    pub enabled: bool,
    pub route: crate::signal::Route,
}

impl SendStatus {
    pub(super) fn for_route(
        routes: &crate::signal::Routes<'_>,
        input: usize,
        output: usize,
    ) -> Self {
        Self {
            enabled: routes.enabled(input, output),
            route: routes.route(input, output),
        }
    }

    pub(super) fn is_blocker(&self) -> bool {
        self.enabled
            && !self.route.passing
            && !matches!(
                self.route.label,
                "Send off" | "Standby" | "Stopping" | "Starting"
            )
    }

    pub(super) fn color(&self) -> u32 {
        if self.route.signal_present {
            GREEN
        } else if self.is_blocker() {
            AMBER
        } else {
            MUTED
        }
    }

    pub(super) fn compact_label(&self) -> &'static str {
        match self.route.label {
            "Output muted" => "Out muted",
            "Input muted" => "Muted",
            "Solo blocked" => "Soloed out",
            "Input quiet" => "Quiet",
            "Reconnecting" => "Retrying",
            "Output offline" => "Out offline",
            "Send off" => "Off",
            other => other,
        }
    }

    pub(super) fn caption(&self, compact: bool, key: Option<String>) -> El {
        let color = self.color();
        let el = if self.route.signal_present {
            mono(readout(self.route.contribution), color)
        } else {
            let text = if compact {
                self.compact_label()
            } else {
                self.route.label
            };
            label(text, 12., 550., color).max_lines(1)
        };
        match key {
            Some(key) => el.key(key),
            None => el,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{Engine, Meters},
        dsp::N,
        model::Channel,
    };
    use std::{sync::mpsc, thread};

    use crate::audio::Update as EngineUpdate;

    fn text_of(rt: &rune::Runtime<State>, key: &str) -> String {
        let elements = rt.elements();
        let node = elements
            .iter()
            .find(|el| el.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("element with key {key:?} missing"));
        if let Some(text) = &node.text {
            return text.clone();
        }
        let prefix = format!("{}/", node.path);
        elements
            .iter()
            .filter(|el| el.path.starts_with(&prefix))
            .filter_map(|el| el.text.as_deref())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn element_by_key(rt: &rune::Runtime<State>, key: &str) -> rune::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("element with key {key:?} missing"))
    }

    fn tap(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        rt.state.save = None;
    }

    fn mock_engine() -> (Engine, mpsc::Receiver<EngineUpdate>) {
        let mut engine = crate::audio::test_engine();
        let (update, rx) = mpsc::channel();
        engine.update = update;
        (engine, rx)
    }

    fn header_runtime(connected: bool) -> rune::Runtime<State> {
        let mut s = State::test_state();
        s.session.add_bus(Device::virtual_mic());
        s.desk.test_virtual_mic = Some(VirtualMicProbe {
            supported: true,
            driver_installed: true,
            connected,
        });
        rune::Runtime::new(
            s,
            |s, _| top(s, &ViewStatus::new(s)),
            (1070., 650.),
            rune::Env::new(true, 1.),
        )
    }

    fn assert_header_action(rt: &rune::Runtime<State>, key: &str, text: &str, focusable: bool) {
        assert_eq!(text_of(rt, "headerAction"), text);
        let surface = element_by_key(rt, "headerAction");
        let button = element_by_key(rt, key);
        let status = element_by_key(rt, "headerStatus").rect;
        assert!(
            status[0] + status[2] <= surface.rect[0],
            "{text}: status {status:?} overlaps action {:?}",
            surface.rect
        );
        assert!(surface.rect[0] + surface.rect[2] <= 1070.);
        assert_eq!(button.focusable, focusable);
        assert_eq!(button.role == "button", focusable);
        assert_eq!(button.rect, surface.rect);
        assert_eq!(button.rect[3], 38.);
        assert_eq!(button.opacity, 1.);
        let prefix = format!("{}/", surface.path);
        for el in rt
            .elements()
            .iter()
            .filter(|el| el.path.starts_with(&prefix))
        {
            assert!(!el.exiting, "old header element still present: {}", el.path);
            if el.focusable || el.focused {
                assert!(focusable);
                assert_eq!(el.key.as_deref(), Some(key));
            }
        }
    }

    #[test]
    fn mix_header_disables_stopping_then_opens_routing() {
        let mut rt = header_runtime(false);
        let (release, wait) = mpsc::channel::<()>();
        rt.update(|s, _| {
            s.retiring = Some(thread::spawn(move || {
                let _ = wait.recv();
            }));
            s.error = "Keep this message".into();
        });
        rt.frame(0.);
        assert_header_action(&rt, "headerStopping", "Stopping…", false);
        tap(&mut rt, "headerAction");
        assert_eq!(rt.state.tab, 0);
        assert_eq!(rt.state.error, "Keep this message");
        assert!(rt.state.engine.is_none());
        assert!(rt.state.stopping());

        release.send(()).unwrap();
        rt.update(|s, _| s.retiring.take().unwrap().join().unwrap());
        rt.frame(0.02);
        assert_header_action(&rt, "headerRouting", "Connect mic", true);
        tap(&mut rt, "headerAction");
        assert_eq!(rt.state.tab, 1);
        assert!(rt.state.attaching.is_none());
    }

    #[test]
    fn stranded_mic_opens_repair_without_restarting_usbip() {
        let mut rt = header_runtime(false);
        rt.update(|s, _| s.mic_error = crate::STALE_MIC.into());
        rt.frame(0.);
        assert_header_action(&rt, "headerRouting", "Repair mic", true);
        tap(&mut rt, "headerAction");
        assert_eq!(rt.state.tab, 1);
        assert!(rt.state.attaching.is_none());
    }

    #[test]
    fn mix_header_current_presses_stop_and_validate_start() {
        let mut rt = header_runtime(true);
        rt.update(|s, _| s.engine = Some(crate::audio::test_engine_for(&s.session)));
        rt.frame(0.);
        rt.click("headerAction");
        assert!(rt.state.engine.is_none());
        assert_header_action(&rt, "headerStopping", "Stopping…", false);
        rt.update(|s, _| s.retiring.take().unwrap().join().unwrap());
        rt.frame(0.02);
        assert_header_action(&rt, "headerStart", "Start mix", true);

        // An incomplete session exercises Start without opening a device.
        rt.click("headerAction");
        assert!(rt.state.error.contains("input"));
        assert_eq!(rt.state.tab, 1);
    }

    #[test]
    fn mix_header_ignores_stale_start_and_stop_presses() {
        check_stale_presses(false);
        check_stale_presses(true);
    }

    fn check_stale_presses(redraw: bool) {
        let mut rt = header_runtime(true);
        rt.frame(0.);
        assert_header_action(&rt, "headerStart", "Start mix", true);
        let (x, y) = rt.find("headerAction").unwrap();
        rt.pointer_down(x, y);
        rt.update(|s, _| s.engine = Some(crate::audio::test_engine_for(&s.session)));
        if redraw {
            rt.frame(0.02);
            assert_header_action(&rt, "headerStop", "Stop mix", true);
        }
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert!(rt.state.engine.is_some());
        assert!(rt.state.retiring.is_none());

        assert_header_action(&rt, "headerStop", "Stop mix", true);
        let (x, y) = rt.find("headerAction").unwrap();
        rt.pointer_down(x, y);
        rt.update(|s, _| {
            s.engine.take().unwrap().retire().join().unwrap();
            s.start_when_ready = true;
        });
        if redraw {
            rt.frame(0.02);
            assert_header_action(&rt, "headerStart", "Start mix", true);
        }
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert!(rt.state.engine.is_none());
        assert!(rt.state.start_when_ready);
        assert!(rt.state.error.is_empty());
        assert_eq!(rt.state.tab, 0);
        assert_header_action(&rt, "headerStart", "Start mix", true);
    }

    #[test]
    fn routing_off_send_gain_edits_and_blocker_text_at_minimum_window() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.desk.test_virtual_mic = Some(VirtualMicProbe {
                    supported: true,
                    driver_installed: true,
                    connected: true,
                });
                s.session.add_bus(Device::virtual_mic());
                s.session.add_bus(Device {
                    id: "speaker".into(),
                    name: "Speakers".into(),
                });
                let mic1 = Channel::new(
                    Device {
                        id: "mic1".into(),
                        name: "Mic One".into(),
                    },
                    2,
                );
                let mut mic2 = Channel::new(
                    Device {
                        id: "mic2".into(),
                        name: "Mic Two".into(),
                    },
                    2,
                );
                mic2.sends.fill(false);
                s.session.inputs.push(mic1);
                s.session.inputs.push(mic2);
                let (engine, updates) = mock_engine();
                s.engine = Some(engine);
                s.tab = 1;

                let mut rt = rune::Runtime::new(
                    s,
                    super::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);

                // Off-send fader is always rendered, clearly dimmed vs an enabled send, and shows "Send off".
                assert_eq!(text_of(&rt, "routingRoutemic2|voxarc:mic"), "Send off");
                assert_eq!(
                    element_by_key(&rt, "sendGainmic2|voxarc:mic").fill,
                    c(0x262830)
                );
                assert_eq!(
                    element_by_key(&rt, "sendGainmic1|voxarc:mic").fill,
                    c(0x303139)
                );

                // Typing a new send level with the send OFF saves gain without enabling or transmitting.
                let value_pos = rt.find("sendGainmic2|voxarc:micValue").unwrap();
                tap(&mut rt, "sendGainmic2|voxarc:mic");
                rt.key(rune::Key::Text("-11.5".into()).into());
                rt.frame(0.02);
                assert_eq!(rt.find("sendGainmic2|voxarc:micValue"), Some(value_pos));
                tap(&mut rt, "applyNumber");
                assert_eq!(rt.state.session.inputs[1].send_gain[0], -11.5);
                assert_eq!(rt.state.session.inputs[1].sends, [false, false]);
                let typed_updates: Vec<_> = updates.try_iter().collect();
                assert!(!typed_updates.is_empty());
                assert!(
                    typed_updates
                        .iter()
                        .all(|(sess, _, _)| !sess.inputs[1].sends[0])
                );
                assert_eq!(
                    typed_updates.last().unwrap().0.inputs[1].send_gain[0],
                    -11.5
                );
                let off_route = crate::signal::route(&rt.state, 1, 0);
                assert_eq!(off_route.label, "Send off");
                assert!(!off_route.passing && off_route.contribution == 0.);
                assert_eq!(text_of(&rt, "routingRoutemic2|voxarc:mic"), "Send off");

                // Dragging the off-send slider also adjusts gain without enabling or transmitting.
                let (tx, ty) = rt.find("sendGainmic2|voxarc:micTrack").unwrap();
                rt.pointer_down(tx, ty);
                rt.pointer_move(tx + 36., ty);
                rt.pointer_up(tx + 36., ty);
                rt.frame(0.02);
                rt.state.save = None;
                assert_ne!(rt.state.session.inputs[1].send_gain[0], -11.5);
                assert_eq!(rt.state.session.inputs[1].sends, [false, false]);
                let drag_updates: Vec<_> = updates.try_iter().collect();
                assert!(!drag_updates.is_empty());
                assert!(
                    drag_updates
                        .iter()
                        .all(|(sess, _, _)| !sess.inputs[1].sends[0])
                );

                // Off-send on a secondary output is also present and dimmed.
                assert_eq!(text_of(&rt, "routingRoutemic1|speaker"), "Send off");
                assert_eq!(
                    element_by_key(&rt, "sendGainmic1|speaker").fill,
                    c(0x262830)
                );

                // Verify live signal::route blocker labels and colors on the enabled Routing send.
                let mut now = 1.;
                let mut settle = |rt: &mut rune::Runtime<State>| {
                    now += 1.;
                    rt.frame(now);
                    now += 1.;
                    rt.frame(now);
                };
                rt.update(|s, _| {
                    s.meters = Meters::for_session(&s.session);
                    s.meters.frames = N as u64;
                    s.meters.outputs[0] = 0.25;
                    s.meters.inputs[0].audible = true;
                    s.meters.inputs[0].raw = 0.25;
                    s.meters.inputs[0].peak = 0.25;
                });
                settle(&mut rt);
                let sig = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert!(sig.text.as_deref().unwrap_or_default().contains("dB"));
                assert_eq!(sig.text_color, Some(c(GREEN)));

                rt.update(|s, _| s.session.inputs[0].mute = true);
                settle(&mut rt);
                let muted = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(muted.text.as_deref(), Some("Input muted"));
                assert_eq!(muted.text_color, Some(c(AMBER)));

                rt.update(|s, _| {
                    s.session.inputs[0].mute = false;
                    s.session.inputs[1].solo = true;
                });
                settle(&mut rt);
                let solo = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(solo.text.as_deref(), Some("Solo blocked"));
                assert_eq!(solo.text_color, Some(c(AMBER)));

                rt.update(|s, _| {
                    s.session.inputs[1].solo = false;
                    s.session.outputs[0].mute = true;
                });
                settle(&mut rt);
                let out_muted = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(out_muted.text.as_deref(), Some("Output muted"));
                assert_eq!(out_muted.text_color, Some(c(AMBER)));

                rt.update(|s, _| {
                    s.session.outputs[0].mute = false;
                    s.meters.output_errors[0] = Some("Lost".into());
                });
                settle(&mut rt);
                let out_off = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(out_off.text.as_deref(), Some("Output offline"));
                assert_eq!(out_off.text_color, Some(c(AMBER)));

                rt.update(|s, _| {
                    s.meters.output_errors[0] = None;
                    s.session.inputs[0]
                        .stages
                        .iter_mut()
                        .find(|fx| fx.kind == Fx::Echo)
                        .unwrap()
                        .on = true;
                    s.meters = Meters::for_session(&s.session);
                    s.meters.frames = N as u64;
                    s.meters.inputs[0].audible = true;
                    s.meters.reference_error = Some("Unplugged".into());
                });
                settle(&mut rt);
                let echo_off = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(echo_off.text.as_deref(), Some("Echo offline"));
                assert_eq!(echo_off.text_color, Some(c(AMBER)));

                rt.update(|s, _| {
                    s.meters.reference_error = None;
                    s.meters.inputs[0].raw = 0.;
                    s.meters.inputs[0].peak = 0.;
                });
                settle(&mut rt);
                let quiet = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(quiet.text.as_deref(), Some("Input quiet"));
                assert_eq!(quiet.text_color, Some(c(MUTED)));

                rt.update(|s, _| s.engine = None);
                settle(&mut rt);
                let standby = element_by_key(&rt, "routingRoutemic1|voxarc:mic");
                assert_eq!(standby.text.as_deref(), Some("Standby"));
                assert_eq!(standby.text_color, Some(c(MUTED)));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn routing_rechecks_topology_between_views() {
        let mut s = State::test_state();
        for id in ["left", "right"] {
            s.session.add_bus(Device {
                id: id.into(),
                name: id.into(),
            });
        }
        let mut input = Channel::new(
            Device {
                id: "mic".into(),
                name: "Mic".into(),
            },
            2,
        );
        input.sends.fill(true);
        s.session.inputs.push(input);
        let (engine, _updates) = mock_engine();
        s.engine = Some(engine);
        s.meters = Meters::for_session(&s.session);
        s.meters.frames = N as u64;
        s.meters.inputs[0].audible = true;

        let routes = crate::signal::Routes::new(&s);
        assert!(routes.route(0, 0).passing);
        assert!(routes.route(0, 1).passing);
        s.session.outputs[1].device.id = "replacement".into();
        let routes = crate::signal::Routes::new(&s);
        assert_eq!(routes.route(0, 0).label, "Updating meters");
        assert_eq!(routes.route(0, 1).label, "Updating meters");
    }

    #[test]
    fn playback_only_status_skips_driver_discovery() {
        let mut s = State::test_state();
        s.session.add_bus(Device {
            id: "speaker".into(),
            name: "Speakers".into(),
        });
        let mut input = Channel::new(Device::default(), 1);
        input.sends[0] = true;
        s.session.inputs.push(input);
        s.selected = 0;
        let view = ViewStatus::new(&s);
        assert_eq!(view.header().status, "Standby");
        assert_eq!(view.output(0), OutputStatus::Standby);
        let _ = guide::why_silent(&s, &view);
        assert!(view.mic.get().is_none());
    }

    #[test]
    fn virtual_mic_report_and_standby_guidance_follow_the_header() {
        let mut s = State::test_state();
        s.session.add_bus(Device::virtual_mic());
        s.devices.inputs.push(Device::default());
        s.session.inputs.push(Channel::new(Device::default(), 1));
        s.session.inputs[0].sends[0] = true;
        let probe = |supported, driver_installed, connected| {
            Some(VirtualMicProbe {
                supported,
                driver_installed,
                connected,
            })
        };
        let check = |s: &State, expected: &str| {
            let report = crate::signal::report(s, 0);
            let mic = &report["microphone"];
            assert_eq!(mic["configured"], true);
            assert_eq!(mic["state"], expected);
            assert_eq!(mic["connecting"], s.attaching.is_some());
            assert_eq!(mic["installing"], s.configuring_mic());
            assert_eq!(mic["connected"], expected == "connected");
            let status = if expected == "connected" {
                "Standby"
            } else {
                ViewStatus::new(s).header().status
            };
            assert_eq!(report["why_silent"]["status"], status);
        };
        s.desk.test_virtual_mic = probe(false, false, false);
        check(&s, "unsupported");
        s.desk.test_virtual_mic = probe(true, false, false);
        check(&s, "setup_needed");
        let (_tx, rx) = mpsc::channel();
        s.attaching = Some(rx);
        s.mic_action = crate::MicAction::Install;
        check(&s, "installing");
        s.mic_action = crate::MicAction::Connect;
        check(&s, "connecting");
        s.attaching = None;
        s.desk.test_virtual_mic = probe(true, true, false);
        check(&s, "offline");
        s.desk.test_virtual_mic = probe(true, true, true);
        check(&s, "connected");
    }

    #[test]
    fn status_transitions_stay_consistent_across_header_mixer_and_main_out() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                // Keep NVIDIA Broadcast tab visible to test the tightest header layout at 1070px.
                s.nv_detected = true;
                s.desk.test_virtual_mic = Some(VirtualMicProbe {
                    supported: true,
                    driver_installed: false,
                    connected: false,
                });

                let mut rt = rune::Runtime::new(
                    s,
                    super::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);

                // 1. No outputs configured.
                assert_eq!(text_of(&rt, "headerStatus"), "No output");
                assert_eq!(text_of(&rt, "headerAction"), "Choose output");
                assert_eq!(text_of(&rt, "mainOutStatus"), "No output");
                tap(&mut rt, "headerAction");
                assert_eq!(rt.state.tab, 1);

                // 2. Windows with Speakers + Faderbird Mic: Setup needed.
                rt.update(|s, _| {
                    s.tab = 0;
                    s.session.add_bus(Device {
                        id: "speaker".into(),
                        name: "Speakers".into(),
                    });
                    s.session.add_bus(Device::virtual_mic());
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Setup needed");
                assert_eq!(text_of(&rt, "headerAction"), "Set up mic");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Setup needed");
                assert_eq!(text_of(&rt, "deskOutputStatusspeaker"), "Standby");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Setup needed");
                tap(&mut rt, "headerAction");
                assert_eq!(rt.state.tab, 1);

                // 3. Installing driver.
                let (_tx1, rx1) = mpsc::channel();
                rt.update(|s, _| {
                    s.tab = 0;
                    s.attaching = Some(rx1);
                    s.mic_action = crate::MicAction::Install;
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Setting up…");
                assert_eq!(text_of(&rt, "headerAction"), "Setting up…");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Setting up…");
                assert_eq!(text_of(&rt, "deskOutputStatusspeaker"), "Standby");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Setting up…");

                // 4. Connecting virtual mic.
                rt.update(|s, _| s.mic_action = crate::MicAction::Connect);
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Connecting…");
                assert_eq!(text_of(&rt, "headerAction"), "Connecting…");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Connecting…");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Connecting…");

                // 5. Driver installed, mic offline/failed attach.
                rt.update(|s, _| {
                    s.attaching = None;
                    s.desk.test_virtual_mic = Some(VirtualMicProbe {
                        supported: true,
                        driver_installed: true,
                        connected: false,
                    });
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Offline");
                assert_eq!(text_of(&rt, "headerAction"), "Connect mic");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Offline");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Offline");

                // 6. Connected standby (and verify zero overlap/overflow at 1070x650).
                rt.update(|s, _| {
                    s.desk.test_virtual_mic = Some(VirtualMicProbe {
                        supported: true,
                        driver_installed: true,
                        connected: true,
                    });
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Connected · Standby");
                assert_eq!(text_of(&rt, "headerAction"), "Start mix");
                assert_eq!(
                    text_of(&rt, "deskOutputStatusvoxarc:mic"),
                    "Connected · Standby"
                );
                assert_eq!(text_of(&rt, "deskOutputStatusspeaker"), "Standby");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Connected · Standby");
                let status_rect = element_by_key(&rt, "headerStatus").rect;
                let action_rect = element_by_key(&rt, "headerAction").rect;
                assert!(status_rect[0] + status_rect[2] <= action_rect[0]);
                assert!(action_rect[0] + action_rect[2] <= 1070.);
                let card_rect = element_by_key(&rt, "deskOutputvoxarc:mic").rect;
                let badge_rect = element_by_key(&rt, "deskOutputStatusvoxarc:mic").rect;
                assert!(badge_rect[0] >= card_rect[0]);
                assert!(badge_rect[0] + badge_rect[2] <= card_rect[0] + card_rect[2]);

                // 7. Muted in standby.
                rt.update(|s, _| s.session.outputs[1].mute = true);
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Connected · Muted");
                assert_eq!(text_of(&rt, "headerAction"), "Start mix");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Muted");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Muted");

                // 8. Stopping.
                let (release, wait_stop) = mpsc::channel::<()>();
                rt.update(|s, _| {
                    s.session.outputs[1].mute = false;
                    s.retiring = Some(thread::spawn(move || {
                        let _ = wait_stop.recv();
                    }));
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Stopping…");
                assert_eq!(text_of(&rt, "headerAction"), "Stopping…");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Stopping…");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Stopping…");
                let _ = release.send(());

                // 9. Live quiet (must never look disconnected or standby).
                let (engine, _updates) = mock_engine();
                rt.update(|s, _| {
                    if let Some(handle) = s.retiring.take() {
                        let _ = handle.join();
                    }
                    s.engine = Some(engine);
                    s.meters = Meters::default();
                    s.meters.frames = N as u64;
                    s.meters.outputs = vec![0., 0.];
                    s.meters.output_errors = vec![None, None];
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Live");
                assert_eq!(text_of(&rt, "headerAction"), "Stop mix");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Live · Quiet");
                assert_eq!(text_of(&rt, "deskOutputStatusspeaker"), "Live · Quiet");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Live · Quiet");

                // 10. Live active signal on main out while secondary output stays quiet.
                rt.update(|s, _| s.meters.outputs[1] = 0.25);
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Live");
                assert!(text_of(&rt, "deskOutputStatusvoxarc:mic").contains("dB"));
                assert_eq!(text_of(&rt, "deskOutputStatusspeaker"), "Live · Quiet");
                assert!(text_of(&rt, "mainOutStatus").contains("dB"));

                // 11. Live muted.
                rt.update(|s, _| s.session.outputs[1].mute = true);
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Live · Muted");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Muted");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Muted");

                // 12. Live output offline error overrides muted.
                rt.update(|s, _| s.meters.output_errors[1] = Some("Lost".into()));
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Live · Offline");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Offline");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Offline");

                // 13. Physical destination only ignores uninstalled/disconnected virtual mic.
                rt.update(|s, _| {
                    s.engine = None;
                    s.meters = Meters::default();
                    s.session.remove_bus(1);
                    s.desk.test_virtual_mic = Some(VirtualMicProbe {
                        supported: true,
                        driver_installed: false,
                        connected: false,
                    });
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Standby");
                assert_eq!(text_of(&rt, "headerAction"), "Start mix");
                assert_eq!(text_of(&rt, "deskOutputStatusspeaker"), "Standby");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Standby");

                // 14. Non-Windows platform with virtual mic never asks to install a Windows driver.
                rt.update(|s, _| {
                    s.session.add_bus(Device::virtual_mic());
                    s.desk.test_virtual_mic = Some(VirtualMicProbe {
                        supported: false,
                        driver_installed: false,
                        connected: false,
                    });
                });
                rt.frame(0.02);
                assert_eq!(text_of(&rt, "headerStatus"), "Unavailable");
                assert_eq!(text_of(&rt, "headerAction"), "Choose output");
                assert_eq!(text_of(&rt, "deskOutputStatusvoxarc:mic"), "Unavailable");
                assert_eq!(text_of(&rt, "mainOutStatus"), "Unavailable");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn routing_show_paused_toggle_matches_mixer_at_minimum_window() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.session.add_bus(Device {
                    id: "speaker".into(),
                    name: "Speakers".into(),
                });
                let id = crate::audio::test_player_id();
                let app = Device {
                    id: id.clone(),
                    name: "Player.exe · 1234".into(),
                };
                s.devices.apps.clear();
                s.devices.paused_apps = vec![app];
                s.tab = 1;

                let mut rt = rune::Runtime::new(
                    s,
                    super::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);

                let source_key = format!("routingSource-{id}");
                assert_eq!(text_of(&rt, "routingPaused"), "Show paused");
                assert!(rt.find(&source_key).is_none());

                tap(&mut rt, "routingPaused");
                assert_eq!(text_of(&rt, "routingPaused"), "Hide paused");
                assert!(rt.find(&source_key).is_some());
                assert!(text_of(&rt, &source_key).contains("Paused"));

                // Adding a paused app starts with all sends OFF and does not duplicate on re-click.
                tap(&mut rt, &source_key);
                assert_eq!(rt.state.session.inputs.len(), 1);
                assert_eq!(rt.state.session.inputs[0].source.id, id);
                assert_eq!(rt.state.session.inputs[0].sends, [false]);
                assert_eq!(rt.state.tab, 1);

                tap(&mut rt, &source_key);
                assert_eq!(rt.state.session.inputs.len(), 1);
                assert_eq!(rt.state.tab, TUNE);

                // Toggling Hide paused removes paused apps from the Routing list.
                rt.update(|s, _| {
                    s.tab = 1;
                    s.desk.routing_paused = true;
                });
                rt.frame(0.02);
                assert!(rt.find(&source_key).is_some());
                tap(&mut rt, "routingPaused");
                assert_eq!(text_of(&rt, "routingPaused"), "Show paused");
                assert!(rt.find(&source_key).is_none());

                // When no paused apps exist, the toggle is omitted just like Mixer.
                rt.update(|s, _| s.devices.paused_apps.clear());
                rt.frame(0.02);
                assert!(rt.find("routingPaused").is_none());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
