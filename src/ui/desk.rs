//! Mix one destination at a time or review sends across the whole mix.
use super::*;

const SIDE: f32 = 260.;
const BUTTONS: f32 = 100.;
const EDIT: f32 = 66.;
const SWITCH: f32 = 34.;

#[derive(Clone, Copy, PartialEq)]
enum Picker {
    Mic,
    App,
    Playback,
    Output,
}

#[derive(Default)]
pub(crate) struct Desk {
    destination: Option<String>,
    pub(super) matrix: Option<matrix::Matrix>,
    picker: Option<Picker>,
    show_paused: bool,
    pub(super) routing_paused: bool,
    #[cfg(test)]
    pub(super) test_virtual_mic: Option<route_status::VirtualMicProbe>,
}

impl Desk {
    pub(crate) fn close_picker(&mut self) {
        self.matrix = None;
        self.picker = None;
        self.show_paused = false;
        self.routing_paused = false;
    }

    pub(crate) fn discard_pending_sends(&mut self) {
        if let Some(matrix) = &mut self.matrix {
            matrix.discard();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.destination = None;
        self.close_picker();
    }

    pub(super) fn select_destination(&mut self, id: String) {
        self.destination = Some(id);
    }

    pub(super) fn open_app_picker(&mut self) {
        self.show_paused = false;
        self.picker = Some(Picker::App);
    }

    pub(super) fn selected(&self, session: &crate::model::Session) -> Option<usize> {
        session
            .outputs
            .iter()
            .position(|b| Some(b.device.id.as_str()) == self.destination.as_deref())
            .or_else(|| session.main_output())
    }
}

fn routing(s: &mut State) {
    s.number = None;
    s.source_edit.clear();
    s.desk.close_picker();
    s.refresh_devices();
    s.tab = 1;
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

fn source(s: &State, i: usize, width: f32, check: El) -> El {
    let ch = &s.session.inputs[i];
    let d = &ch.source;
    let m = s.meters.inputs.get(i).cloned().unwrap_or_default();
    let (kind, color) = if m.offline && d.app().is_some() {
        ("OFFLINE".into(), 0xf0c574)
    } else if (m.offline || missing_mic(s, ch)) && s.mic_replacement(ch).is_some() {
        ("CHECK MIC ID".into(), 0xf0c574)
    } else if m.offline {
        ("RETRYING".into(), 0xf0c574)
    } else if m.backup {
        ("BACKUP MIC".into(), 0xf0c574)
    } else if missing_mic(s, ch) {
        ("OFFLINE".into(), 0xf0c574)
    } else if let Some(pid) = d.app() {
        (format!("APP  ·  {pid}"), MUTED)
    } else if d.media() {
        ("PLAYBACK".into(), MUTED)
    } else {
        ("MIC".into(), MUTED)
    };
    col()
        .w(width)
        .gap(5.)
        .child(label(short_name(d), 15., 650., WHITE).max_lines(1))
        .child(
            bar()
                .gap(5.)
                .child(mono(format!("{:02}", i + 1), RED))
                .child(mono(kind, color).grow(1.).max_lines(1))
                .child(check),
        )
}

fn picker_button(s: &State, kind: Picker, name: &str, key: &str) -> El {
    button(name, s.desk.picker == Some(kind), move |s| {
        s.number = None;
        s.source_edit.clear();
        if s.desk.picker == Some(kind) {
            s.desk.close_picker()
        } else {
            s.refresh_devices();
            s.desk.show_paused = false;
            s.desk.picker = Some(kind);
        }
    })
    .key(key)
}

pub(super) fn tune_mic_picker(s: &State) -> Option<El> {
    (s.desk.picker == Some(Picker::Mic)).then(|| picker_panel(s, Picker::Mic).w(304.))
}

pub(super) fn tune_add_mic() -> El {
    button("+ Mic", false, |s| {
        s.number = None;
        s.source_edit.clear();
        s.refresh_devices();
        s.desk.picker = Some(Picker::Mic);
    })
    .key("tuneAddMic")
}

fn picker_row(d: &Device, key: String, info: El, added: bool) -> El {
    bar()
        .key(key)
        .px(10.)
        .py(10.)
        .role("button")
        .focusable(true)
        .label(&d.name)
        .radius(8.)
        .fill(c(RAISED))
        .hover(c(LINE))
        .child(info)
        .child(if added {
            label("Added", 12., 600., GREEN)
        } else {
            label("+", 18., 600., WHITE)
        })
}

fn picker_sidebar(s: &State, name: &str, actions: El) -> El {
    let side = panel()
        .w(SIDE)
        .child(
            bar()
                .child(title(name))
                .child(space())
                .child(button("Done", false, |s| s.desk.close_picker()).key("deskPickerDone")),
        )
        .child(actions);
    if s.discovery.devices_scanning() {
        side.child(fine("Scanning devices…").key("deskScanStatus").wrap())
    } else if let Some(error) = s.discovery.devices_error() {
        side.child(
            label(format!("Device refresh failed. {error}"), 12., 500., RED)
                .key("deskScanError")
                .wrap(),
        )
    } else {
        side
    }
}

fn pick_source(s: &mut State, kind: Picker, id: &str, tx: &mut rune::Tx) {
    if let Some(i) = input_index(s, id) {
        s.error.clear();
        s.select(i);
    } else {
        let loopbacks;
        let (items, paused) = match kind {
            Picker::Mic => (s.devices.inputs.as_slice(), &[][..]),
            Picker::App => (s.devices.apps.as_slice(), s.devices.paused_apps.as_slice()),
            Picker::Playback => {
                loopbacks = s.devices.loopbacks();
                (loopbacks.as_slice(), &[][..])
            }
            Picker::Output => return,
        };
        let Some(device) = items
            .iter()
            .chain(paused)
            .find(|d| d.id == id && !d.cable())
            .cloned()
        else {
            s.error = "That source is no longer available. Refresh devices and try again.".into();
            return;
        };
        s.error.clear();
        add_input(s, &device);
        if input_index(s, id).is_none() {
            return;
        }
    }
    s.desk.close_picker();
    let row = if s.tab == TUNE {
        "channel"
    } else {
        "deskChannel"
    };
    tx.scroll_into_view(format!("{row}{id}"));
}

fn picker_panel(s: &State, kind: Picker) -> El {
    let loopbacks;
    let (name, items, hint) = match kind {
        Picker::App => (
            "Add an app",
            &s.devices.apps,
            "Start playback or show paused apps. App channels last until Faderbird closes.",
        ),
        Picker::Mic => (
            "Add a mic",
            &s.devices.inputs,
            "Connect your microphone, then refresh.",
        ),
        Picker::Playback => {
            loopbacks = s.devices.loopbacks();
            (
                "Speaker audio",
                &loopbacks,
                "Capture everything playing on a device. Keep calls off their own return.",
            )
        }
        Picker::Output => return output_picker(s),
    };
    let mut list = scroll("deskSources").gap(7.);
    let show = kind == Picker::App && s.desk.show_paused;
    let paused = if show {
        s.devices.paused_apps.as_slice()
    } else {
        &[]
    };
    for d in items.iter().chain(paused).filter(|d| !d.cable()) {
        let id = d.id.clone();
        let added = input_index(s, &id).is_some();
        let mut info = col().grow(1.).gap(3.).child(body(short_name(d)).wrap());
        if let Some(pid) = d.app() {
            let status = if paused.contains(d) {
                "PAUSED  ·  "
            } else {
                ""
            };
            info = info.child(mono(format!("{status}PID {pid}"), MUTED));
        }
        if kind == Picker::Mic
            && let Some((i, ch)) = s
                .session
                .inputs
                .iter()
                .enumerate()
                .find(|(_, ch)| s.mic_replacement(ch).is_some_and(|mic| mic.id == id))
        {
            let target = ch.source.id.clone();
            let candidate = id.clone();
            list = list.child(
                label(
                    format!(
                        "{} matches channel {:02} by name but has a different ID.",
                        short_name(d),
                        i + 1
                    ),
                    12.,
                    550.,
                    0xf0c574,
                )
                .wrap(),
            );
            if !source_edit::is_standby(s) {
                list = list.child(
                    fine("Stop the mix to review this mic. + adds a separate channel.").wrap(),
                );
            } else {
                list = list.child(
                    button("Review replacement", false, move |s| {
                        source_edit::review_mic(s, &target, &candidate);
                    })
                    .key(format!("reviewMic{id}")),
                );
            }
        }
        list = list.child(
            picker_row(d, format!("pick-{id}"), info, added)
                .on_press(move |s: &mut State, tx: &mut rune::Tx| pick_source(s, kind, &id, tx)),
        )
    }
    if items.iter().chain(paused).all(Device::cable) && !s.discovery.devices_scanning() {
        list = list.child(fine("No matching sources.").wrap())
    }
    let mut actions =
        bar().child(button("Refresh", false, State::refresh_devices).key("deskRescan"));
    if kind == Picker::App && !s.devices.paused_apps.is_empty() {
        actions = actions.child(
            button(
                if show { "Hide paused" } else { "Show paused" },
                show,
                |s| {
                    s.desk.show_paused = !s.desk.show_paused;
                },
            )
            .key("deskPaused"),
        );
    }
    picker_sidebar(
        s,
        name,
        col().gap(14.).child(fine(hint).wrap()).child(actions),
    )
    .child(list)
    .child(line())
    .child(fine("New channels start with all sends off.").wrap())
}

fn pick_output(s: &mut State, id: &str, tx: &mut rune::Tx) {
    s.error.clear();
    if output_index(s, id).is_none() {
        let mic = Device::virtual_mic();
        if id == mic.id {
            if !route_status::VirtualMicFacts::availability(s).0 {
                s.error = "Faderbird Mic is available on Windows.".into();
                return;
            }
            if let Err(e) = s.check_mic_output() {
                s.error = e.to_string();
                return;
            }
            s.session.add_bus(mic);
            s.changed();
        } else if !add_playback_output(s, id) {
            return;
        }
    }
    s.desk.select_destination(id.into());
    s.desk.close_picker();
    tx.scroll_into_view(format!("deskOutput{id}"));
}

fn output_picker(s: &State) -> El {
    let (supported, connected) = route_status::VirtualMicFacts::availability(s);
    let mut side = picker_sidebar(
        s,
        "Add an output",
        bar().child(button("Refresh", false, State::refresh_devices).key("deskRescan")),
    );
    let mut list = scroll("deskOutputPicker").gap(7.);
    let mut shown = std::collections::HashSet::new();
    let virtual_mic = supported.then(Device::virtual_mic);
    for d in virtual_mic.iter().chain(
        s.devices
            .playback_outputs()
            .filter(|d| shown.insert(d.id.as_str())),
    ) {
        let id = d.id.clone();
        list = list.child(
            picker_row(
                d,
                format!("deskPickOutput{id}"),
                body(&d.name).grow(1.).wrap(),
                output_index(s, &id).is_some(),
            )
            .on_press(move |s: &mut State, tx: &mut rune::Tx| pick_output(s, &id, tx)),
        );
    }
    if shown.is_empty() && !s.discovery.devices_scanning() {
        list = list.child(fine("No playback devices found.").wrap());
    }
    side = side.child(list).child(line());
    if supported && !connected {
        side = side
            .child(button("Faderbird Mic setup in Routing", false, routing).key("deskMicSetup"));
    }
    side.child(fine("New outputs start with all sends off.").wrap())
}

fn output_modes(bus: &crate::model::Bus) -> El {
    let mut modes = bar()
        .gap(6.)
        .role("radiogroup")
        .focus_group()
        .label(format!("Channel mode for {}", bus.device.name));
    for mode in [OutputMode::Stereo, OutputMode::Mono, OutputMode::Swap] {
        let id = bus.device.id.clone();
        let selected = mode == bus.mode;
        modes = modes.child(
            button(mode.name(), selected, move |s| {
                if let Some(j) = output_index(s, &id)
                    && s.session.outputs[j].mode != mode
                {
                    s.session.outputs[j].mode = mode;
                    s.changed();
                }
            })
            .key(format!("deskMode{mode:?}{}", bus.device.id))
            .role("radio")
            .checked(selected)
            .focus_selected(selected)
            .px(4.)
            .w(70.),
        );
    }
    modes
}

fn outputs(s: &State, bus: Option<usize>, status: &ViewStatus<'_>) -> El {
    let mut side = panel().w(SIDE).gap(6.).child(
        bar()
            .child(title("Outputs"))
            .child(space())
            .child(picker_button(s, Picker::Output, "+ Add", "deskAddOutput")),
    );
    let Some(j) = bus else {
        return side.child(fine("Add a destination to start routing channels.").wrap());
    };
    let mut choices = scroll("deskOutputs").gap(6.);
    for (index, b) in s.session.outputs.iter().enumerate() {
        let selected = index == j;
        let name = &b.device.name;
        let id = b.device.id.clone();
        let status = status.output(index);
        let count = s.session.inputs.iter().filter(|ch| ch.sends[index]).count();
        choices = choices.child(
            col()
                .key(format!("deskOutput{id}"))
                .gap(5.)
                .px(12.)
                .py(6.)
                .radius(9.)
                .fill(c(if selected { 0x2b2129 } else { RAISED }))
                .border(1., c(if selected { 0x994353 } else { LINE }))
                .hover(c(0x353641))
                .role("button")
                .label(name)
                .focusable(true)
                .on_press(move |s: &mut State| {
                    s.number = None;
                    s.source_edit.clear();
                    s.desk.destination = Some(id.clone());
                })
                .child(
                    bar()
                        .gap(7.)
                        .child(el().size(7., 7.).radius(4.).fill(c(if selected {
                            RED
                        } else {
                            DIM
                        })))
                        .child(label(name, 14., 650., WHITE).grow(1.).wrap().max_lines(2))
                        .child(source_edit::output_remove_button(s, b).px(6.).h(26.)),
                )
                .child(meters::output(s, index, status, SIDE - 66.))
                .child(
                    bar()
                        .child(fine(format!(
                            "{count} {}",
                            if count == 1 { "send" } else { "sends" }
                        )))
                        .child(space())
                        .child(
                            status
                                .badge()
                                .key(format!("deskOutputStatus{}", b.device.id)),
                        ),
                ),
        )
    }
    let bus = &s.session.outputs[j];
    let reduction = status.routes.duck_reduction_db(j);
    let reading = if bus.duck_db == 0. {
        "Off".to_owned()
    } else {
        format!("{reduction:.1} dB")
    };
    side = side
        .child(choices)
        .child(line())
        .child(
            col()
                .gap(3.)
                .child(cap("SELECTED OUTPUT"))
                .child(body(&bus.device.name).wrap().max_lines(2)),
        )
        .child(output_modes(bus))
        .child(slider(
            s,
            format!("deskMaster{}", bus.device.id),
            ("Gain", -48., 12., 0., "dB"),
            bus.gain,
            SIDE - 36.,
            output_gain(bus.device.id.clone()),
        ))
        .child(
            col()
                .gap(3.)
                .child(slider(
                    s,
                    format!("deskDuck{}", bus.device.id),
                    ("Duck media", 0., crate::model::Bus::MAX_DUCK_DB, 0., "dB"),
                    bus.duck_db,
                    SIDE - 36.,
                    output_ducking(bus.device.id.clone()),
                ))
                .child(
                    bar().child(fine("Live reduction")).child(space()).child(
                        mono(reading, if reduction >= 0.05 { GREEN } else { MUTED })
                            .key(format!("deskDuckLive{}", bus.device.id)),
                    ),
                ),
        )
        .child(
            button(
                if bus.mute {
                    "Unmute output"
                } else {
                    "Mute output"
                },
                bus.mute,
                toggle_output_mute(bus.device.id.clone()),
            )
            .key(format!("deskMasterMute{}", bus.device.id)),
        );
    side
}

struct Columns {
    source: f32,
    level: f32,
}
impl Columns {
    fn new(width: f32) -> Self {
        // Window gutters, panel gap and padding, row insets and five column gaps.
        let available = width - 40. - 14. - SIDE - 38. - 24. - 50. - BUTTONS - SWITCH - EDIT;
        let source = (available * 0.34).min(270.).floor();
        Self {
            source,
            level: ((available - source) * 0.5).floor(),
        }
    }

    fn header(&self, name: &str) -> El {
        let alias = name
            .strip_prefix("Headphones (")
            .or_else(|| name.strip_prefix("Speakers ("))
            .and_then(|name| name.strip_suffix(')'))
            .unwrap_or(name);
        bar()
            .px(12.)
            .child(cap("SOURCE").w(self.source))
            .child(cap("INPUT GAIN").w(self.level))
            .child(cap("CHANNEL").w(BUTTONS))
            .child(
                cap(&format!("SEND TO {}", alias.to_uppercase()))
                    .w(SWITCH + 10. + self.level)
                    .max_lines(1),
            )
    }
}

fn channel(
    s: &State,
    routes: &crate::signal::Routes<'_>,
    i: usize,
    target: Option<usize>,
    columns: &Columns,
) -> El {
    let ch = &s.session.inputs[i];
    let m = s.meters.inputs.get(i).cloned().unwrap_or_default();
    // Rune follows a held control across rebuilds. A removed row must not
    // hand its drag to the device that moves into the same list index.
    let id = &ch.source.id;
    let solo_id = id.clone();
    let check_id = id.clone();
    let check = button("Check", false, move |s| {
        let Some(i) = input_index(s, &check_id) else {
            return;
        };
        s.select(i);
        navigate(s, 4);
    })
    .key(format!("deskCheck{id}"))
    .label(format!("Check signal for {}", ch.source.name))
    .px(6.)
    .h(21.);
    let w = columns.level;
    let mut strip = bar()
        .child(source(s, i, columns.source, check))
        .child(fader(
            s,
            format!("deskGain{id}"),
            ("Input gain", -36., 24., 0., "dB"),
            ch.gain,
            w,
            Some((
                mono(
                    readout(m.processed),
                    if m.processed >= 0.93 {
                        RED
                    } else if m.processed > 0.0001 {
                        GREEN
                    } else {
                        MUTED
                    },
                ),
                true,
            )),
            input_gain(id.clone()),
        ))
        .child(
            bar()
                .gap(6.)
                .w(BUTTONS)
                .child(
                    button("Mute", ch.mute, toggle_input_mute(id.clone()))
                        .px(7.)
                        .w(49.)
                        .key(format!("deskMute{id}")),
                )
                .child(
                    button("Solo", ch.solo, move |s| {
                        if let Some(i) = input_index(s, &solo_id) {
                            s.session.inputs[i].solo ^= true;
                            s.changed()
                        }
                    })
                    .px(7.)
                    .w(45.)
                    .key(format!("deskSolo{id}")),
                ),
        );
    if let Some(j) = target {
        let dest = &s.session.outputs[j].device.id;
        let send = route_status::SendStatus::for_route(routes, i, j);
        strip = strip
            .child(send_switch(s, i, j).key(format!("deskSend{id}|{dest}")))
            .child(fader(
                s,
                format!("deskLevel{id}|{dest}"),
                ("Send level", -60., 12., 0., "dB"),
                ch.send_gain[j],
                w,
                Some((send.caption(true, None), send.enabled)),
                send_gain(id.clone(), dest.clone()),
            ));
    } else {
        strip = strip.child(space());
    }
    let source_id = id.clone();
    let controls = strip.child(
        col()
            .w(EDIT)
            .gap(4.)
            .child(
                button("Tune", false, move |s| {
                    let Some(i) = input_index(s, &source_id) else {
                        return;
                    };
                    s.source_edit.clear();
                    s.select(i);
                    s.set_tab(TUNE);
                    s.desk.close_picker();
                    s.inspector = Inspector::Effect
                })
                .key(format!("deskTune{id}"))
                .px(6.)
                .h(26.)
                .w(EDIT),
            )
            .child(
                source_edit::input_remove_button(ch, "Remove", format!("deskRemove{id}"))
                    .px(6.)
                    .w(EDIT)
                    .h(26.),
            ),
    );
    let width = columns.source + 2. * w + BUTTONS + SWITCH + EDIT + 50.;
    col()
        .key(format!("deskChannel{id}"))
        .px(12.)
        .py(11.)
        .radius(10.)
        .fill(c(RAISED))
        .gap(8.)
        .child(controls)
        .child(meters::stereo(m.stereo, width, true))
}

pub(super) fn view(s: &State, width: f32, status: &ViewStatus<'_>) -> El {
    if let Some(matrix) = &s.desk.matrix {
        return matrix.view(s, width);
    }
    let bus = s.desk.selected(&s.session);
    let mut actions = bar()
        .child(title("Channels"))
        .child(mono(s.session.inputs.len().to_string(), MUTED))
        .child(space())
        .child(button("Matrix", false, matrix::open).key("deskMatrix"))
        .child(
            button("Profiles", false, |s| {
                s.source_edit.clear();
                s.open_profiles()
            })
            .label("Mix profiles")
            .key("deskProfiles"),
        )
        .child(picker_button(s, Picker::Mic, "+ Mic", "deskAddMic"));
    if cfg!(all(windows, not(feature = "portable"))) {
        actions = actions
            .child(picker_button(s, Picker::App, "+ App", "deskAddApp"))
            .child(picker_button(
                s,
                Picker::Playback,
                "+ Speaker audio",
                "deskAddPlayback",
            ));
    }
    let columns = Columns::new(width);
    let mut desk = panel().grow(1.).child(actions);
    if let Some(confirm) = source_edit::input_removal_confirm(s).or_else(|| {
        s.session
            .outputs
            .iter()
            .enumerate()
            .find_map(|(i, b)| source_edit::output_removal_confirm(s, i, b))
    }) {
        desk = desk.child(confirm);
    }
    if s.session.inputs.is_empty() {
        desk = desk
            .child(
                col()
                    .grow(1.)
                    .center()
                    .gap(8.)
                    .child(title("Add your first channel"))
                    .child(fine(
                        "Choose a source above, then turn on its send to an output.",
                    )),
            )
            .child(line())
            .child(
                bar()
                    .child(
                        fine("New to Faderbird? Walk through setting up your first call.")
                            .grow(1.)
                            .wrap(),
                    )
                    .child(
                        button("First call", false, |s| {
                            s.source_edit.clear();
                            guide::open(s)
                        })
                        .key("deskFirstCall"),
                    ),
            );
    } else {
        let mut channels = scroll("deskChannels").gap(8.);
        for i in 0..s.session.inputs.len() {
            channels = channels.child(channel(s, &status.routes, i, bus, &columns))
        }
        let footer = if let Some(i) = crate::signal::offline_app_solo(s) {
            let app = &s.session.inputs[i].source;
            let id = app.id.clone();
            bar()
                .child(
                    label(
                        format!(
                            "CH {:02} · {} is offline. Clear all solos to hear blocked inputs.",
                            i + 1,
                            short_name(app)
                        ),
                        13.,
                        600.,
                        0xf0c574,
                    )
                    .grow(1.)
                    .wrap(),
                )
                .child(
                    button("Clear solo", false, move |s| {
                        if let Some(index) = crate::signal::offline_app_solo(s)
                            && s.session.inputs[index].source.id == id
                        {
                            s.session.inputs[index].solo = false;
                            s.changed();
                        }
                    })
                    .key(format!("deskClearSolo{}", app.id)),
                )
        } else {
            bar()
                .child(
                    fine("Select an output to edit its sends. Choose Check to trace a channel to that output.")
                        .grow(1.)
                        .wrap(),
                )
                .child(button("First call", false, |s| {s.source_edit.clear();guide::open(s)}).key("deskFirstCall"))
        };
        desk = desk
            .child(line())
            .child(columns.header(bus.map_or("…", |j| s.session.outputs[j].device.name.as_str())))
            .child(channels)
            .child(line())
            .child(footer);
    }
    let side = match s.desk.picker {
        Some(kind) => picker_panel(s, kind),
        None => outputs(s, bus, status),
    };
    row().grow(1.).gap(14.).child(desk).child(side)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Session;

    fn mixer(s: State) -> rune::Runtime<State> {
        rune::Runtime::new(
            s,
            super::super::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        )
    }

    fn device(id: &str, name: &str) -> Device {
        Device {
            id: id.into(),
            name: name.into(),
        }
    }

    fn click_while_changing(
        rt: &mut rune::Runtime<State>,
        key: &str,
        change: impl FnOnce(&mut State),
    ) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        rt.pointer_down(x, y);
        rt.update(|s, _| change(s));
        rt.pointer_up(x, y);
        rt.frame(0.02);
    }

    #[test]
    fn changed_mic_id_opens_review_without_adding_or_enabling_sends() {
        let mut s = State::test_state();
        s.session.add_bus(Device::virtual_mic());
        let mut ch = Channel::new(device("old", "USB Mic"), 1);
        ch.sends[0] = true;
        ch.mute = true;
        s.session.inputs.push(ch);
        s.devices.inputs.push(device("new", "USB Mic"));
        s.desk.picker = Some(Picker::Mic);
        let mut rt = mixer(s);
        rt.click("reviewMicnew");
        assert!(rt.find("replaceProposedSource").is_some());
        assert_eq!(rt.state.session.inputs[0].source.id, "old");
        rt.click("confirmReplaceSource");
        assert_eq!(rt.state.session.inputs.len(), 1);
        let ch = &rt.state.session.inputs[0];
        assert_eq!(ch.source.id, "new");
        assert!(ch.mute);
        assert!(!ch.sends[0]);
    }

    #[test]
    fn mic_hints_require_unique_names_and_a_missing_saved_id() {
        let mut s = State::test_state();
        s.session.inputs.push(Channel::new(device("old", "Mic"), 0));
        s.devices.inputs.push(device("new", "Mic"));
        assert!(s.mic_replacement(&s.session.inputs[0]).is_some());
        s.devices.inputs.push(device("other", "Mic"));
        assert!(s.mic_replacement(&s.session.inputs[0]).is_none());
        s.devices.inputs[1] = device("old", "Renamed");
        assert!(s.mic_replacement(&s.session.inputs[0]).is_none());
        s.devices.inputs.pop();
        s.session
            .inputs
            .push(Channel::new(device("other", "Mic"), 0));
        assert!(s.mic_replacement(&s.session.inputs[0]).is_none());
    }

    #[test]
    fn ducking_edits_only_the_selected_output_and_fits_the_minimum_window() {
        let mut s = State::test_state();
        s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
            supported: true,
            driver_installed: true,
            connected: true,
        });
        s.session.add_bus(Device::virtual_mic());
        s.session
            .add_bus(device("phones", "Headphones (USB Audio Device)"));
        s.session.inputs.push(Channel::new(device("mic", "Mic"), 2));
        let mut player = Channel::new(device("loopback:player", "Music"), 2);
        player.sends.fill(true);
        player.send_gain = vec![-6., -3.];
        s.session.inputs.push(player);
        let before = s.session.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        s.live_sink = Some(tx);
        let mut rt = mixer(s);
        rt.click("deskOutputphones");
        let check_layout = |rt: &rune::Runtime<State>| {
            let elements = rt.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|el| el.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{key} missing"))
                    .rect
            };
            let list = rect("deskOutputs");
            let last = rect("deskOutputphones");
            assert!(
                last[1] + last[3] <= list[1] + list[3],
                "Output card clipped: {last:?} in {list:?}"
            );
            let mut bottom = 0.;
            for key in [
                "deskOutputs",
                "deskMasterphonesTrack",
                "deskDuckphonesValue",
                "deskDuckphonesTrack",
                "deskDuckLivephones",
                "deskMasterMutephones",
                "footerBar",
            ] {
                let [x, y, w, h] = rect(key);
                assert!(
                    x >= 0. && w > 0. && x + w <= 1070.,
                    "{key} outside window: {:?}",
                    rect(key)
                );
                assert!(
                    y >= bottom && h > 0. && y + h <= 650.,
                    "{key} overlaps or overflows: {:?}",
                    rect(key)
                );
                bottom = y + h;
            }
        };
        check_layout(&rt);
        rt.click("deskDuckphones");
        rt.key(rune::Key::Text("24.1".into()).into());
        rt.click("applyNumber");
        assert!(rt.state.number.as_ref().is_some_and(|n| n.invalid));
        assert!(rt.state.session == before);
        assert!(rx.try_recv().is_err());
        check_layout(&rt);
        rt.click("cancelNumber");
        rt.click("deskDuckphones");
        rt.key(rune::Key::Text("12.4".into()).into());
        rt.click("applyNumber");
        let mut expected = before;
        expected.outputs[1].duck_db = 12.4;
        assert!(rt.state.session == expected);
        assert!(rx.try_recv().unwrap() == expected);
        assert!(rt.state.save.take().is_some());
        assert!(rt.accessibility_action(
            "deskDuckphonesTrack",
            rune::accesskit::Action::SetValue,
            Some(rune::accesskit::ActionData::NumericValue(12.4))
        ));
        rt.frame(0.02);
        assert!(rt.state.session == expected);
        assert!(rt.state.save.is_none());
        assert!(rx.try_recv().is_err());
        rt.update(|s, _| {
            s.engine = Some(crate::audio::test_engine());
            s.meters = crate::audio::Meters::for_session(&s.session);
            s.meters.frames = crate::dsp::N as u64;
            s.meters.loudness[1].duck_reduction_db = 7.5;
        });
        rt.frame(0.02);
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.key.as_deref() == Some("deskDuckLivephones")
                    && el.text.as_deref() == Some("7.5 dB"))
        );
        check_layout(&rt);
        rt.click("deskOutputvoxarc:mic");
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.key.as_deref() == Some("deskDuckLivevoxarc:mic")
                    && el.text.as_deref() == Some("Off"))
        );
        assert_eq!(
            output_ducking("phones".into())(&mut rt.state, 6.),
            FaderEdit::Rejected
        );
        assert!(rt.state.session == expected);
    }

    #[test]
    fn output_picker_adds_selects_and_preserves_existing_sends() {
        let mut s = State::test_state();
        let speakers = device("speakers", "Speakers");
        let phones = device("phones", "Headphones (USB Audio Device)");
        s.session.add_bus(speakers.clone());
        let mut ch = Channel::new(device("source", "Microphone"), 1);
        ch.send_gain[0] = -7.5;
        s.session.inputs.push(ch);
        s.devices.outputs = vec![
            speakers,
            phones.clone(),
            phones,
            device("cable", "CABLE Input"),
            device("lower", "Speakers (16ch)"),
            device("upper", "CABLE Input (16CH)"),
            device("mixed", "USB 16Ch"),
            device("blood:mic", "Legacy mic"),
            device("voxarc:mic", "Duplicate mic"),
        ];
        let mut rt = mixer(s);

        rt.click("deskAddOutput");
        assert_eq!(rt.state.tab, 0);
        assert!(rt.find("deskScanStatus").is_some());
        assert!(rt.find("deskPickOutputcable").is_some());
        for id in ["lower", "upper", "mixed", "blood:mic"] {
            assert!(rt.find(&format!("deskPickOutput{id}")).is_none());
        }
        assert!(rt.find_all_by_role("button", "Duplicate mic").is_empty());
        assert_eq!(
            rt.find_all_by_role("button", "Headphones (USB Audio Device)")
                .len(),
            1
        );
        let elements = rt.elements();
        let speaker = elements
            .iter()
            .find(|el| el.key.as_deref() == Some("deskPickOutputspeakers"))
            .unwrap();
        let prefix = format!("{}/", speaker.path);
        assert!(
            elements
                .iter()
                .any(|el| { el.path.starts_with(&prefix) && el.text.as_deref() == Some("Added") })
        );
        rt.update(|s, _| s.discovery = crate::discovery::Discovery::noop());
        rt.click("deskRescan");
        assert!(rt.state.discovery.devices_scanning());
        rt.click("deskPickerDone");
        assert!(rt.find("deskOutputPicker").is_none());
        assert_eq!(rt.state.session.outputs.len(), 1);

        rt.click("deskAddOutput");
        rt.click("deskPickOutputphones");
        assert_eq!(rt.state.tab, 0);
        assert!(rt.find("deskOutputPicker").is_none());
        assert!(rt.find("deskMasterMutephones").is_some());
        assert_eq!(rt.state.desk.selected(&rt.state.session), Some(1));
        assert_eq!(rt.state.session.outputs.len(), 2);
        assert_eq!(rt.state.session.inputs[0].sends, [true, false]);
        assert_eq!(rt.state.session.inputs[0].send_gain, [-7.5, 0.]);
        rt.click("deskChecksource");
        assert_eq!(
            rt.state.guide.selected_signal_output(&rt.state.session),
            Some(1)
        );
        rt.click("nav0");
        assert!(rt.find("deskMasterMutephones").is_some());

        rt.click("deskAddOutput");
        rt.click("deskPickOutputspeakers");
        assert_eq!(rt.state.desk.selected(&rt.state.session), Some(0));
        assert_eq!(rt.state.session.outputs.len(), 2);
        rt.click("removeOutputphones");
        rt.click("confirmRemoveOutputphones");
        assert_eq!(rt.state.session.inputs[0].sends, [true]);
        assert_eq!(rt.state.session.inputs[0].send_gain, [-7.5]);

        rt.click("deskAddOutput");
        rt.click("deskPickOutputcable");
        assert_eq!(rt.state.session.outputs[1].device.id, "cable");
        assert_eq!(rt.state.session.inputs[0].sends, [true, false]);
        assert_eq!(rt.state.session.inputs[0].send_gain, [-7.5, 0.]);
    }

    #[test]
    fn output_picker_resolves_ids_again_before_adding() {
        let mut s = State::test_state();
        s.devices.outputs = vec![device("gone", "Old output"), device("reused", "USB output")];
        let mut rt = mixer(s);

        rt.click("deskAddOutput");
        click_while_changing(&mut rt, "deskPickOutputgone", |s| {
            s.devices.outputs.remove(0);
        });
        assert!(rt.state.session.outputs.is_empty());
        assert!(rt.state.error.contains("no longer available"));
        assert!(rt.find("deskOutputPicker").is_some());

        for name in ["CABLE Input (16ch)", "Speakers (16CH)", "USB 16cH"] {
            click_while_changing(&mut rt, "deskPickOutputreused", |s| {
                s.devices.outputs[0].name = name.into();
            });
            assert!(rt.state.session.outputs.is_empty());
            assert!(rt.state.error.contains("no longer available"));
            assert!(rt.find("deskPickOutputreused").is_none());

            rt.update(|s, _| s.devices.outputs[0].name = "USB output".into());
            rt.frame(0.02);
        }

        click_while_changing(&mut rt, "deskPickOutputreused", |s| {
            s.session.add_bus(device("reused", "USB output"));
            s.session.outputs[0].gain = -6.;
        });
        assert_eq!(rt.state.session.outputs.len(), 1);
        assert_eq!(rt.state.session.outputs[0].gain, -6.);
        assert_eq!(rt.state.desk.selected(&rt.state.session), Some(0));
        assert!(rt.state.error.is_empty());
        assert_eq!(rt.state.tab, 0);
    }

    const ROUTING_SIZES: [(f32, f32); 2] = [(1070., 650.), (1440., 900.)];
    const CONFERENCE_MIC: &str =
        "Microphone (Conference Room USB Audio Interface – Channels 1 and 2)";
    const PLAYER: &str = "Música de São Paulo – Écoute au casque 🎧 · Студийный монитор";

    fn routing_picker(size: (f32, f32), extra: usize) -> rune::Runtime<State> {
        let mut s = State::test_state();
        s.tab = 1;
        s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
            supported: cfg!(windows),
            driver_installed: true,
            connected: false,
        });
        s.desk.routing_paused = true;
        for i in 0..extra {
            s.devices.inputs.push(device(&format!("mic{i}"), "Mic"));
            s.devices.outputs.push(device(&format!("out{i}"), "Output"));
        }
        let mic = device("conference", CONFERENCE_MIC);
        s.session.inputs.push(Channel::new(mic.clone(), 0));
        s.devices.inputs.extend([mic, device("desk", "Desk mic")]);
        s.devices.apps.push(device("music", PLAYER));
        s.devices
            .paused_apps
            .push(device("paused", &"LongAppName".repeat(30)));
        s.devices.outputs.extend([
            device(
                "display",
                "Conference Room Display Audio (Digital High Definition Audio)",
            ),
            device("phones", "Headphones"),
            device(
                "usb",
                "ÉcouteursUSBStudioMonitorStreamingAudioInterfaceChannel42",
            ),
        ]);
        let mut rt = rune::Runtime::new(s, super::super::view, size, rune::Env::new(true, 1.));
        rt.frame(0.);
        rt
    }

    fn routing_row<'a>(
        elements: &'a [rune::ElementInfo],
        key: &str,
    ) -> (&'a rune::ElementInfo, &'a rune::ElementInfo) {
        let (i, row) = elements
            .iter()
            .enumerate()
            .find(|(_, e)| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key} missing"));
        let text = elements
            .iter()
            .find(|e| e.parent == Some(i) && e.text.is_some())
            .unwrap_or_else(|| panic!("{key} missing label"));
        (row, text)
    }

    #[test]
    fn routing_labels_fit_their_buttons() {
        for size in ROUTING_SIZES {
            let mut rt = routing_picker(size, 0);
            let frame = rt.frame_snapshot(0.02).snapshot;
            let elements = rt.elements();
            let check = |key: &str, expected: &str| {
                let (row, text) = routing_row(&elements, key);
                let [x, y, w, h] = row.rect;
                let [left, top, right, bottom] = row.inset;
                let [tx, ty, tw, th] = text.rect;
                let [width, height] = text.text_size.unwrap();
                // text_cut misses a centered label clipped by the picker at both ends.
                assert!(
                    tx >= x + left
                        && tx + tw <= x + w - right
                        && ty >= y + top
                        && ty + th <= y + h - bottom,
                    "{key}: {:?} in {:?} inset {:?}",
                    text.rect,
                    row.rect,
                    row.inset
                );
                assert!(
                    width <= tw && height <= th,
                    "{key}: {width}×{height} in {tw}×{th}"
                );
                assert_eq!(row.role, "button");
                assert!(row.focusable && !row.disabled && !row.inert);
                assert_eq!(row.accessible_name.as_deref(), Some(expected));
                assert_eq!(text.text, row.accessible_name);
                assert_eq!(text.text_cut, key == "routingSource-paused", "{key}");
                let selected = expected.starts_with('✓');
                assert_eq!(text.text_color, Some(c(if selected { RED } else { WHITE })));
                if key == "routingSource-desk" || key.ends_with("phones") {
                    assert_eq!(h, 32.);
                    assert!((tx + tw / 2. - (x + w / 2.)).abs() < 0.5);
                } else {
                    assert!(h > 32. && h <= 64., "{key}: {h}");
                }
                if matches!(
                    key,
                    "routingSource-conference" | "routingSource-paused" | "routingAddOutputdisplay"
                ) {
                    assert_eq!(text.visible, text.rect, "{key}");
                }
            };
            check("routingSource-conference", &format!("✓  {CONFERENCE_MIC}"));
            check("routingSource-desk", "+  Desk mic");
            check("routingSource-music", &format!("+  {PLAYER}"));
            let paused = &rt.state.devices.paused_apps[0].name;
            check("routingSource-paused", &format!("+  {paused} · Paused"));
            for Device { id, name } in &rt.state.devices.outputs {
                check(&format!("routingAddOutput{id}"), &format!("+   {name}"));
                if cfg!(windows) {
                    check(&format!("routingEcho{id}"), name);
                }
                if cfg!(all(windows, not(feature = "portable"))) {
                    check(
                        &format!("routingSource-loopback:{id}"),
                        &format!("+  {name}"),
                    );
                }
            }

            // ElementInfo.text keeps the full value even when the painted text is elided.
            assert!(frame.commands.iter().any(|cmd| {
                let rune::PaintCommand::Text(run) = cmd else {
                    return false;
                };
                run.line_index == 0
                    && run.display[run.bytes.clone()].contains("LongApp")
                    && run.display.starts_with("+  ")
                    && run.display.contains('…')
                    && run.display.ends_with(" · Paused")
            }));
            for picker in ["source-picker", "bus-picker"] {
                let i = elements
                    .iter()
                    .position(|e| e.key.as_deref() == Some(picker))
                    .unwrap();
                let mut bottom = 0.;
                for row in elements.iter().filter(|e| e.parent == Some(i)) {
                    assert!(row.rect[1] >= bottom, "{} overlaps previous row", row.path);
                    bottom = row.rect[1] + row.rect[3];
                }
            }
        }
    }

    fn press_wrapped_row(rt: &mut rune::Runtime<State>, picker: &str, key: &str, next: &str) {
        let (x, y) = rt.find(picker).unwrap();
        let before = rt.scroll_offset_f64(picker).unwrap().1;
        rt.wheel_began();
        rt.wheel(x, y, y - rt.find(key).unwrap().1);
        rt.wheel_ended();
        rt.frame(0.3);
        rt.settle_all();
        rt.frame(0.02);
        assert!(rt.scroll_offset_f64(picker).unwrap().1 > before, "{key}");

        let elements = rt.elements();
        let (row, text) = routing_row(&elements, key);
        assert_eq!(row.rect, row.visible, "{key}");
        let [x, y, w, h] = row.rect;
        let [tx, ty, _, th] = text.rect;
        let line = text.text_style.as_ref().unwrap().line_height;
        assert!(th >= 1.5 * line, "{key} did not wrap");
        let second = (tx + 8., ty + 1.5 * line);
        for ((px, py), expected) in [
            ((x + 4., y + 4.), key),
            ((x + w - 4., y + h - 4.), key),
            (second, key),
            (rt.find(next).unwrap(), next),
        ] {
            let hit = rt
                .element_at_with(px, py, rune::Pick::new().interactive(true))
                .unwrap();
            assert_eq!(hit.key(), Some(expected));
        }
        rt.pointer_down(second.0, second.1);
        rt.pointer_up(second.0, second.1);
        rt.frame(0.02);
    }

    #[test]
    fn routing_labels_select_sources_after_scrolling() {
        for size in ROUTING_SIZES {
            let mut rt = routing_picker(size, 16);
            press_wrapped_row(
                &mut rt,
                "source-picker",
                "routingSource-music",
                "routingSource-paused",
            );
            assert_eq!(rt.state.session.inputs[1].source.id, "music");
            rt.focus_by_role("button", &format!("✓  {PLAYER}"));
            rt.key(rune::Key::Tab.into());
            rt.frame(0.02);
            assert_eq!(rt.presented_focus_key(), Some("routingSource-paused"));
            rt.key(rune::Key::Text(" ".into()).into());
            rt.frame(0.02);
            assert_eq!(rt.state.session.inputs[2].source.id, "paused");

            if cfg!(all(windows, not(feature = "portable"))) {
                press_wrapped_row(
                    &mut rt,
                    "source-picker",
                    "routingSource-loopback:display",
                    "routingSource-loopback:phones",
                );
                assert_eq!(rt.state.session.inputs[3].source.id, "loopback:display");
            }
        }
    }

    #[test]
    fn routing_labels_select_destinations_after_scrolling() {
        for size in ROUTING_SIZES {
            let mut rt = routing_picker(size, 16);
            press_wrapped_row(
                &mut rt,
                "bus-picker",
                "routingAddOutputdisplay",
                "routingAddOutputphones",
            );
            assert_eq!(rt.state.session.outputs[0].device.id, "display");
            rt.click("routingAddOutputphones");
            assert_eq!(rt.state.session.outputs[1].device.id, "phones");
            if cfg!(windows) {
                press_wrapped_row(
                    &mut rt,
                    "bus-picker",
                    "routingEchodisplay",
                    "routingEchophones",
                );
                assert_eq!(rt.state.session.reference.as_ref().unwrap().id, "display");
            }
        }
    }

    #[test]
    fn routing_labels_keep_output_mixes_reachable() {
        for size in ROUTING_SIZES {
            let mut rt = routing_picker(size, 0);
            let devices = rt.presented("bus-picker").unwrap().0;
            assert!(devices[0] + devices[2] <= size.0);
            rt.click("routingSource-paused");
            let app = "LongAppName".repeat(30);
            assert_eq!(rt.state.session.inputs[1].source.name, app);
            for id in ["display", "phones", "usb"] {
                rt.click(&format!("routingAddOutput{id}"));
                assert_eq!(rt.state.session.outputs.last().unwrap().device.id, id);
            }
            rt.settle_all();
            rt.frame(0.02);
            assert_eq!(rt.presented("bus-picker").unwrap().0, devices);

            let send = "routingSendpaused|usb";
            let (x, y) = rt.find("buses").unwrap();
            rt.wheel_began();
            rt.wheel(x, y, y - rt.find(send).unwrap().1);
            rt.wheel_ended();
            rt.frame(0.3);
            rt.settle_all();
            rt.frame(0.02);
            assert!(rt.scroll_offset_f64("buses").unwrap().1 > 0.);

            let elements = rt.elements();
            let [left, _, width, _] = rt.presented("buses").unwrap().0;
            let check_name = |key: &str, name: &str| {
                let action = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap();
                let text = elements
                    .iter()
                    .find(|e| e.parent == action.parent && e.text.as_deref() == Some(name))
                    .unwrap_or_else(|| panic!("Missing name beside {key}"));
                let [tx, _, tw, th] = text.rect;
                let [ax, _, aw, _] = action.rect;
                let [w, h] = text.text_size.unwrap();
                assert!(
                    tx >= left && tx + tw <= ax && ax + aw <= left + width,
                    "{key}: {:?} beside {:?}",
                    text.rect,
                    action.rect
                );
                assert!(w <= tw && h <= th, "{key}: {w}×{h} in {tw}×{th}");
                assert_eq!(text.accessible_name.as_deref(), Some(name));
                (text, action)
            };
            for bus in &rt.state.session.outputs {
                let Device { id, name } = &bus.device;
                let (title, _) = check_name(&format!("removeOutput{id}"), name);
                assert!(!title.text_cut, "{id}");
                if id == "phones" {
                    assert_eq!(
                        title.rect[3],
                        title.text_style.as_ref().unwrap().line_height
                    );
                }
            }
            let (mic, _) = check_name("routingSendconference|usb", CONFERENCE_MIC);
            assert!(!mic.text_cut);
            let (text, switch) = check_name(send, &app);
            let line = text.text_style.as_ref().unwrap().line_height;
            assert!(text.text_cut && text.rect[3] <= (3. * line).ceil());
            assert_eq!(text.visible, text.rect);
            assert_eq!(switch.visible, switch.rect);
            let usb = &rt.state.session.outputs[2].device.name;
            assert_eq!(switch.accessible_name, Some(format!("Send {app} to {usb}")));
            let (x, y) = rt.find(send).unwrap();
            let hit = rt
                .element_at_with(x, y, rune::Pick::new().interactive(true))
                .unwrap();
            assert_eq!(hit.key(), Some(send));
            rt.click(send);
            assert_eq!(rt.state.session.inputs[0].sends, [false; 3]);
            assert_eq!(rt.state.session.inputs[1].sends, [false, false, true]);
        }
    }

    fn playback_picker(tab: usize) -> rune::Runtime<State> {
        let mut s = State::test_state();
        s.tab = tab;
        s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
            supported: cfg!(windows),
            driver_installed: true,
            connected: false,
        });
        s.session.add_bus(device("saved", "Saved output (16CH)"));
        let mut mic = Channel::new(device("mic", "Microphone"), 1);
        mic.send_gain[0] = -6.;
        s.session.inputs.push(mic);
        s.devices.outputs = vec![
            device("speakers", "Speakers"),
            device("cable", "CABLE Input"),
            device("lower", "Speakers (16ch)"),
            device("upper", "CABLE Input (16CH)"),
            device("voxarc:mic", "Duplicate mic"),
            device("blood:mic", "Legacy mic"),
        ];
        let mut rt = rune::Runtime::new(
            s,
            super::super::view,
            (1220., 1200.),
            rune::Env::new(true, 1.),
        );
        rt.frame(0.);
        rt
    }

    #[test]
    fn playback_selection_rechecks_routing_and_guide_outputs() {
        for (tab, prefix) in [(1, "routingAddOutput"), (guide::TAB, "guideAddOutput")] {
            let mut rt = playback_picker(tab);
            if tab == guide::TAB {
                rt.click("guideStep1");
                assert!(rt.find("guidePickOutputsaved").is_some());
            } else {
                assert!(rt.find("busCardsaved").is_some());
            }
            for id in ["lower", "upper", "voxarc:mic", "blood:mic"] {
                assert!(rt.find(&format!("{prefix}{id}")).is_none());
            }
            let before = rt.state.session.clone();
            click_while_changing(&mut rt, &format!("{prefix}speakers"), |s| {
                s.devices.outputs[0].name = "Speakers (16CH)".into();
            });
            assert!(rt.state.session == before);
            assert!(rt.state.error.contains("no longer available"));
            assert!(rt.find(&format!("{prefix}speakers")).is_none());

            rt.click(&format!("{prefix}cable"));
            assert_eq!(rt.state.session.outputs[1].device.id, "cable");
            assert_eq!(rt.state.session.inputs[0].sends, [true, false]);
            assert_eq!(rt.state.session.inputs[0].send_gain, [-6., 0.]);
        }
    }

    #[cfg(all(windows, not(feature = "portable")))]
    #[test]
    fn playback_selection_rechecks_routing_loopbacks_and_echo() {
        let mut rt = playback_picker(1);
        for prefix in ["routingSource-loopback:", "routingEcho"] {
            for id in ["cable", "lower", "upper", "voxarc:mic", "blood:mic"] {
                assert!(rt.find(&format!("{prefix}{id}")).is_none());
            }
            let before = rt.state.session.clone();
            let key = format!("{prefix}speakers");
            click_while_changing(&mut rt, &key, |s| {
                s.devices.outputs[0].name = "CABLE Input".into();
            });
            assert!(rt.state.session == before);
            assert!(rt.find(&key).is_none());
            rt.update(|s, _| s.devices.outputs[0].name = "Speakers".into());
            rt.frame(0.02);
            rt.click(&key);
        }
        assert_eq!(rt.state.session.inputs[1].source.id, "loopback:speakers");
        assert_eq!(rt.state.session.inputs[1].sends, [false]);
        assert_eq!(
            rt.state.session.reference.as_ref(),
            Some(&rt.state.devices.outputs[0])
        );
    }

    #[test]
    fn virtual_mic_picker_checks_support_and_live_mix_before_adding() {
        let mut s = State::test_state();
        let probe = |supported| route_status::VirtualMicProbe {
            supported,
            driver_installed: false,
            connected: false,
        };
        s.desk.test_virtual_mic = Some(probe(false));
        s.devices.outputs.push(Device::virtual_mic());
        let mut rt = mixer(s);

        rt.click("deskAddOutput");
        assert!(rt.find("deskPickOutputvoxarc:mic").is_none());
        assert!(rt.find("deskMicSetup").is_none());
        rt.update(|s, _| {
            s.desk.test_virtual_mic = Some(probe(true));
            s.engine = Some(crate::audio::test_engine());
        });
        rt.click("deskPickOutputvoxarc:mic");
        assert!(rt.state.session.outputs.is_empty());
        assert!(rt.state.error.contains("before adding it to a live mix"));
        assert!(rt.find("deskMicSetup").is_some());
        assert!(rt.state.attaching.is_none());
        assert!(!rt.state.configuring_mic());

        rt.update(|s, _| s.engine = None);
        rt.click("deskPickOutputvoxarc:mic");
        assert_eq!(rt.state.session.outputs.len(), 1);
        assert!(rt.state.session.outputs[0].device.is_mixer());
        assert!(rt.find("deskMasterMutevoxarc:mic").is_some());
        assert!(rt.state.attaching.is_none());
        assert!(!rt.state.configuring_mic());
        assert_eq!(rt.state.tab, 0);

        rt.click("deskAddOutput");
        rt.click("deskMicSetup");
        assert_eq!(rt.state.tab, 1);
        assert!(rt.state.desk.picker.is_none());
        assert!(rt.state.attaching.is_none());
    }

    #[test]
    fn source_picker_resolves_existing_and_discovered_ids_again() {
        let mut s = State::test_state();
        let first = device("first", "First mic");
        let second = device("second", "Second mic");
        s.session.inputs.push(Channel::new(first.clone(), 0));
        s.session.inputs.push(Channel::new(second.clone(), 0));
        s.devices.inputs = vec![first, second, device("candidate", "USB mic")];
        let mut rt = mixer(s);

        rt.click("deskAddMic");
        click_while_changing(&mut rt, "pick-second", |s| s.session.inputs.swap(0, 1));
        assert_eq!(
            rt.state.session.inputs[rt.state.selected].source.id,
            "second"
        );
        assert!(rt.state.desk.picker.is_none());

        rt.click("deskAddMic");
        click_while_changing(&mut rt, "pick-candidate", |s| {
            s.devices.inputs.pop();
        });
        assert_eq!(rt.state.session.inputs.len(), 2);
        assert!(rt.state.error.contains("no longer available"));
        assert!(rt.find("deskSources").is_some());

        rt.update(|s, _| s.devices.inputs.push(device("candidate", "USB mic")));
        rt.frame(0.02);
        click_while_changing(&mut rt, "pick-candidate", |s| {
            s.devices.inputs[2].name = "Renamed USB mic".into();
        });
        assert_eq!(rt.state.session.inputs[2].source.name, "Renamed USB mic");
        assert_eq!(rt.state.selected, 2);
        assert!(rt.state.error.is_empty());
    }

    #[test]
    fn output_mode_controls_follow_device_ids_at_minimum_size() {
        let mut s = State::test_state();
        s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
            supported: true,
            driver_installed: true,
            connected: true,
        });
        s.session.add_bus(Device::virtual_mic());
        s.session
            .add_bus(device("phones", "Headphones (USB Audio)"));
        s.session.outputs[1].gain = -3.;
        let mic = device("voice", "Desk mic");
        s.devices.inputs.push(mic.clone());
        let mut voice = Channel::new(mic, 2);
        voice.sends[1] = true;
        voice.send_gain[1] = -9.;
        s.session.inputs.push(voice);
        let mut music = Channel::new(device("loopback:player", "Playback · Music"), 2);
        music.sends[1] = true;
        music.send_gain[1] = -6.;
        s.session.inputs.push(music);
        let mut expected = s.session.clone();
        let (updates, live) = std::sync::mpsc::channel();
        s.live_sink = Some(updates);
        let mut rt = mixer(s);
        rt.click("deskOutputphones");
        let elements = rt.elements();
        let rect = |key: &str| {
            elements
                .iter()
                .find(|el| el.key.as_deref() == Some(key))
                .unwrap()
                .rect
        };
        let mut right = 0.;
        for name in ["Stereo", "Mono", "Swap"] {
            let [x, y, w, h] = rect(&format!("deskMode{name}phones"));
            assert!(x >= right && x + w <= 1070.);
            assert!(y > 0. && y + h <= rect("deskMasterphonesValue")[1]);
            right = x + w;
        }
        let [_, y, _, h] = rect("deskMasterMutephones");
        assert!(y + h <= 650.);
        rt.click("deskModeMonophones");
        expected.outputs[1].mode = OutputMode::Mono;
        assert!(rt.state.session == expected);
        assert!(live.try_recv().unwrap() == expected);
        rt.click("deskModeMonophones");
        assert!(live.try_recv().is_err());
        rt.click("deskOutputvoxarc:mic");
        rt.click("deskModeSwapvoxarc:mic");
        expected.outputs[0].mode = OutputMode::Swap;
        assert!(rt.state.session == expected);
        assert!(rt.elements().iter().any(|el| {
            el.key.as_deref() == Some("mainOutMode")
                && el.text.as_deref().is_some_and(|t| t.ends_with("Swap L/R"))
        }));
        rt.click("deskModeStereovoxarc:mic");
        expected.outputs[0].mode = OutputMode::Stereo;
        assert!(rt.state.session == expected);

        // A replacement in the same slot must never receive a stale click.
        click_while_changing(&mut rt, "deskModeSwapvoxarc:mic", |s| {
            s.session.remove_bus(0);
        });
        expected.remove_bus(0);
        assert!(rt.state.session == expected);
        assert!(rt.find("deskModeMonophones").is_some());
    }

    #[test]
    fn minimum_window_keeps_number_edits_and_sends_on_their_own_rows() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.session.add_bus(Device {
                    id: "speaker".into(),
                    name: "Speakers (Output)".into(),
                });
                s.session.add_bus(Device::virtual_mic());
                for id in ["one", "two", "three"] {
                    s.session.inputs.push(Channel::new(
                        Device {
                            name: format!("Mic {id}"),
                            id: id.into(),
                        },
                        2,
                    ));
                }
                // Use the current process on WASAPI so the picker exercises
                // a real, verified ID. Other backends use synthetic media.
                let id = crate::audio::test_player_id();
                let app = Device {
                    id: id.clone(),
                    name: "Player.exe · 1234".into(),
                };
                s.devices.apps.clear();
                s.devices.paused_apps = vec![app];
                s.desk.picker = Some(Picker::App);
                let mut rt = rune::Runtime::new(
                    s,
                    super::super::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);
                let tap = |rt: &mut rune::Runtime<State>, key: &str| {
                    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(0.02);
                    rt.state.save = None;
                };
                assert!(rt.find(&format!("pick-{id}")).is_none());
                tap(&mut rt, "deskPaused");
                tap(&mut rt, &format!("pick-{id}"));
                assert_eq!(rt.state.session.inputs[3].sends, [false, false]);
                assert_eq!(
                    rt.find("deskGainoneTrack").unwrap().0,
                    rt.find(&format!("deskGain{id}Track")).unwrap().0
                );
                let pos = rt.find(&format!("deskLevel{id}|voxarc:micValue")).unwrap();
                tap(&mut rt, &format!("deskLevel{id}|voxarc:mic"));
                rt.key(rune::Key::Text("-8.75".into()).into());
                rt.frame(0.02);
                assert_eq!(
                    rt.find(&format!("deskLevel{id}|voxarc:micValue")).unwrap(),
                    pos
                );
                tap(&mut rt, "applyNumber");
                assert_eq!(rt.state.session.inputs[3].send_gain, [0., -8.75]);
                assert_eq!(rt.state.session.inputs[3].sends, [false, false]);
                tap(&mut rt, &format!("deskSend{id}|voxarc:mic"));
                tap(&mut rt, &format!("deskMute{id}"));
                tap(&mut rt, &format!("deskSolo{id}"));
                tap(&mut rt, "deskOutputspeaker");
                tap(&mut rt, "deskMasterMutespeaker");
                assert!(rt.state.session.outputs[0].mute);
                assert!(!rt.state.session.outputs[1].mute);
                assert!(rt.find(&format!("deskLevel{id}|speaker")).is_some());
                assert!(rt.find(&format!("deskLevel{id}|voxarc:mic")).is_none());
                let app = &rt.state.session.inputs[3];
                assert!(app.mute && app.solo);
                assert_eq!(app.sends, [false, true]);
                assert_eq!(app.gain, 0.);
                assert_eq!(rt.state.session.inputs[0].sends, [true, false]);
                // MCP can remove a source between pointer events. The old
                // drag must be cancelled, not applied to the newly first row.
                let (x, y) = rt.find("deskGainoneTrack").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_move(x + 22., y);
                rt.update(|s, _| {
                    s.session.inputs.remove(0);
                    s.select(0);
                    s.changed();
                });
                rt.frame(0.02);
                rt.pointer_move(x + 48., y);
                rt.pointer_up(x + 48., y);
                rt.frame(0.02);
                rt.state.save = None;
                assert_eq!(rt.state.session.inputs[0].gain, 0.);
                rt.update(|s, _| {
                    s.session.inputs[2].source.id = "pid:1234:5678".into();
                    s.meters.inputs.resize_with(3, Default::default);
                    s.meters.inputs[2].offline = true;
                });
                rt.frame(0.02);
                assert!(rt.state.session.inputs[2].solo);
                tap(&mut rt, "deskClearSolopid:1234:5678");
                assert!(!rt.state.session.inputs[2].solo);
                assert!(rt.state.session.inputs[2].mute);
                assert!(rt.find("deskClearSolopid:1234:5678").is_none());
                tap(&mut rt, "deskTunepid:1234:5678");
                assert_eq!(rt.state.selected, 2);
                assert_eq!(rt.state.tab, TUNE);
            })
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn output_removal_scrolls_all_senders_without_moving_actions() {
        let mut s = State::test_state();
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        for i in 0..16 {
            let mut ch = Channel::new(
                Device {
                    id: format!("mic{i}"),
                    name: format!("Studio microphone {i} with a long endpoint name"),
                },
                1,
            );
            ch.sends[0] = true;
            s.session.inputs.push(ch);
        }
        let mut rt = rune::Runtime::new(
            s,
            super::super::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        );
        rt.click("removeOutputphones");
        let actions = rt.find("confirmRemoveOutputphones").unwrap();
        let top = rt.find("outputRemovalSendersphones").unwrap().1;
        rt.update(|_, tx| tx.scroll_into_view("outputRemovalSendermic15"));
        rt.frame(0.3);
        let last = rt.find("outputRemovalSendermic15").unwrap().1;
        assert!((last - top).abs() < 33.);
        assert_eq!(rt.find("confirmRemoveOutputphones"), Some(actions));
        assert!(actions.1 < 650.);
        rt.click("cancelRemoveOutputphones");
        assert_eq!(rt.state.session.outputs.len(), 1);
    }

    #[test]
    fn removing_from_mixer_keeps_the_other_destination_and_sends() {
        let mut s = State::test_state();
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.add_bus(Device::virtual_mic());
        for id in ["offline", "active"] {
            let mut ch = Channel::new(
                Device {
                    id: id.into(),
                    name: id.into(),
                },
                2,
            );
            ch.sends = vec![false, true];
            ch.send_gain = vec![-10., -3.];
            s.session.inputs.push(ch);
        }
        s.desk.select_destination("voxarc:mic".into());
        let mut rt = rune::Runtime::new(
            s,
            super::super::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        );
        rt.click("removeOutputphones");
        assert_eq!(rt.state.desk.selected(&rt.state.session), Some(1));
        rt.click("footerRouting");
        assert!(rt.find("confirmRemoveOutputphones").is_none());
        rt.click("nav0");
        rt.click("removeOutputphones");
        rt.click("cancelRemoveOutputphones");
        assert_eq!(rt.state.session.outputs.len(), 2);
        rt.click("deskRemoveoffline");
        assert!(rt.find("confirmRemoveInput").is_some());
        rt.click("removeOutputphones");
        assert!(rt.find("confirmRemoveInput").is_none());
        rt.click("confirmRemoveOutputphones");
        rt.click("deskRemoveoffline");
        rt.click("confirmRemoveInput");
        assert_eq!(rt.state.tab, 0);
        assert_eq!(rt.state.session.outputs.len(), 1);
        assert!(rt.state.session.outputs[0].device.is_mixer());
        assert_eq!(rt.state.session.inputs.len(), 1);
        let remaining = &rt.state.session.inputs[0];
        assert_eq!(remaining.source.id, "active");
        assert_eq!(remaining.sends, [true]);
        assert_eq!(remaining.send_gain, [-3.]);

        // Starting without an input redirects to Routing. Do not carry a
        // pending output removal into the device setup screen.
        rt.update(|s, _| {
            s.session.inputs.clear();
            s.session.remove_bus(0);
            s.session.add_bus(device("phones", "Headphones"));
        });
        rt.click("removeOutputphones");
        assert!(rt.find("confirmRemoveOutputphones").is_some());
        rt.click("headerAction");
        assert_eq!(rt.state.tab, 1);
        assert!(rt.find("confirmRemoveOutputphones").is_none());
        assert_eq!(rt.state.session.outputs[0].device.id, "phones");
    }

    #[test]
    fn check_opens_signal_for_the_clicked_input_and_selected_output() {
        let mut s = State::test_state();
        s.session.add_bus(Device::virtual_mic());
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        for (i, (id, name)) in [
            ("one", "Desk mic"),
            ("two", "Microphone (USB Audio Interface Microphone Input)"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut ch = Channel::new(
                Device {
                    id: id.into(),
                    name: name.into(),
                },
                2,
            );
            ch.sends[i] = true;
            ch.send_gain = vec![-10., -3.];
            s.session.inputs.push(ch);
        }
        let session = s.session.clone();
        let mut rt = rune::Runtime::new(
            s,
            super::super::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        );
        rt.frame(0.);
        assert_eq!(rt.state.selected, 0);
        assert_eq!(rt.state.desk.selected(&rt.state.session), Some(0));
        assert!(rt.find("deskCheckone").is_some());
        assert!(rt.find("deskTunetwo").is_some());
        assert!(rt.find("deskRemovetwo").is_some());
        rt.click("deskOutputphones");
        rt.click("removeOutputphones");
        rt.click("deskGaintwo");
        assert!(rt.state.number.is_some());
        assert!(rt.find("confirmRemoveOutputphones").is_some());
        rt.update(|s, _| s.desk.picker = Some(Picker::Mic));
        rt.frame(0.02);

        rt.click("deskChecktwo");

        assert_eq!(rt.state.tab, 4);
        assert_eq!(rt.state.selected, 1);
        assert_eq!(
            rt.state.guide.selected_signal_output(&rt.state.session),
            Some(1)
        );
        assert!(rt.find("whySilentCard").is_some());
        assert!(rt.state.number.is_none());
        assert!(rt.state.desk.picker.is_none());
        assert!(
            source_edit::output_removal_confirm(&rt.state, 1, &rt.state.session.outputs[1])
                .is_none()
        );
        assert!(rt.state.session == session);
        assert!(rt.state.save.is_none());
    }

    #[test]
    fn output_selection_follows_device_after_removal() {
        let mut s = Session::default();
        let desk = Desk {
            destination: Some("speaker".into()),
            ..Default::default()
        };
        assert_eq!(desk.selected(&s), None);
        s.add_bus(Device::default());
        s.add_bus(Device::virtual_mic());
        s.add_bus(Device {
            id: "speaker".into(),
            name: "Speakers".into(),
        });
        assert_eq!(s.main_output(), Some(1));
        assert_eq!(Desk::default().selected(&s), Some(1));
        assert_eq!(desk.selected(&s), Some(2));
        s.remove_bus(0);
        assert_eq!(desk.selected(&s), Some(1));
        s.remove_bus(1);
        assert_eq!(desk.selected(&s), Some(0));
    }
}
