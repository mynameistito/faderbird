//! Private, in-memory microphone comparison. Only this page can start capture.
use super::*;
use crate::audio::compare::Lab;

pub(crate) const TAB: usize = 9;

#[derive(Default)]
pub(crate) struct Comparison {
    lab: Lab,
    input: Option<Channel>,
    output: Option<String>,
    stage: Option<Fx>,
    pending: bool,
    confirm_stop: bool,
    error: String,
}

impl Comparison {
    pub(crate) fn busy(&self) -> bool {
        self.lab.busy()
    }

    pub(crate) fn discard(&mut self) {
        self.lab.clear();
        self.input = None;
        self.output = None;
        self.stage = None;
        self.confirm_stop = false;
        self.pending = false;
        self.error.clear();
    }

    fn render(&mut self) {
        let Some(ch) = &self.input else { return };
        self.pending = false;
        self.error.clear();
        if let Err(e) = self.lab.render(ch, self.stage) {
            self.error = format!("{e:#}");
        }
    }
}

fn standby(s: &State) -> bool {
    s.engine.is_none()
        && !s.start_when_ready
        && s.retiring
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
}

fn eligible(d: &Device) -> bool {
    crate::audio::compare::check_selection(d).is_ok()
}

fn listen_output(s: &State, d: &Device) -> bool {
    s.devices.headphones.contains(&d.id)
        && eligible(d)
        && !d.name.to_lowercase().contains("nvidia broadcast")
}

pub(super) fn open_button(ch: &Channel) -> El {
    if !eligible(&ch.source) {
        return fine(format!(
            "{} active",
            ch.stages.iter().filter(|st| st.on).count()
        ));
    }
    let id = ch.source.id.clone();
    button("Compare", false, move |s| {
        let Some(i) = input_index(s, &id) else { return };
        s.select(i);
        s.set_tab(TAB);
        s.source_edit.clear_input();
        s.comparison.discard();
        s.comparison.input = Some(s.session.inputs[i].clone());
        s.refresh_devices();
    })
    .key("openCompare")
    .label("Record and compare microphone audio")
}

pub(crate) fn poll(s: &mut State) -> bool {
    let cmp = &mut s.comparison;
    if let Some(ch) = &cmp.input
        && (s.tab != TAB || !s.session.inputs.iter().any(|x| x.source.id == ch.source.id))
    {
        cmp.discard();
        if s.tab == TAB {
            s.set_tab(TUNE);
            s.error = "The input was removed. The comparison was cleared.".into();
        }
        return true;
    }
    let mut changed = false;
    if cmp.confirm_stop && s.engine.is_none() {
        cmp.confirm_stop = false;
        changed = true;
    }
    if let Some(old) = &cmp.input
        && let Some(current) = s
            .session
            .inputs
            .iter()
            .find(|c| c.source.id == old.source.id)
        && current != old
    {
        if current.stages != old.stages
            || current.gain != old.gain
            || current.mono != old.mono
            || current.pan != old.pan
            || current.delay != old.delay
        {
            if cmp
                .stage
                .is_some_and(|fx| !current.stages.iter().any(|st| st.on && st.kind == fx))
            {
                cmp.stage = None;
            }
            if !cmp.lab.recording() {
                cmp.lab.stop();
                cmp.pending = cmp.lab.duration() > 0.;
            }
        }
        cmp.input = Some(current.clone());
        changed = true;
    }
    if !cmp.busy() && !cmp.pending {
        return changed;
    }
    if let Err(e) = cmp.lab.poll() {
        cmp.error = format!("{e:#}");
        cmp.pending = false;
    } else if cmp.pending && !cmp.busy() {
        if cmp.lab.duration() > 0. {
            cmp.render();
        } else {
            cmp.pending = false;
        }
    }
    true
}

fn record(s: &mut State) {
    if s.tab != TAB || s.comparison.busy() || s.comparison.lab.duration() > 0. {
        return;
    }
    if s.engine.is_some() {
        s.comparison.confirm_stop = true;
        return;
    }
    if !standby(s) {
        return;
    }
    let cmp = &mut s.comparison;
    let Some(ch) = &cmp.input else { return };
    if !eligible(&ch.source)
        || !s.session.inputs.iter().any(|c| c.source.id == ch.source.id)
        || !s.devices.inputs.iter().any(|d| d.id == ch.source.id)
    {
        cmp.error = "Microphone unavailable. Reconnect it and refresh devices.".into();
        return;
    }
    cmp.error.clear();
    match cmp.lab.record(&ch.source) {
        Ok(()) => cmp.pending = true,
        Err(e) => cmp.error = format!("{e:#}"),
    }
}

fn play(s: &mut State, after: bool) {
    if s.tab != TAB || !standby(s) || s.comparison.busy() {
        return;
    }
    poll(s);
    if s.comparison.busy() {
        s.comparison.error = "Tuning changed. Press Play again when processing finishes.".into();
        return;
    }
    if !s.comparison.lab.ready() || s.comparison.input.is_none() {
        return;
    }
    let Some(output) = s
        .devices
        .outputs
        .iter()
        .find(|d| listen_output(s, d) && Some(&d.id) == s.comparison.output.as_ref())
    else {
        s.comparison.error = "Choose a connected headphone output before playing the take.".into();
        return;
    };
    let cmp = &mut s.comparison;
    cmp.error.clear();
    if let Err(e) = cmp.lab.play(output, after) {
        cmp.error = format!("{e:#}")
    }
}

fn stage_button(s: &State, stage: Option<Fx>) -> El {
    let name = stage.map_or("Whole chain", Fx::name);
    button(name, s.comparison.stage == stage, move |s| {
        let cmp = &mut s.comparison;
        if cmp.busy() || cmp.stage == stage {
            return;
        }
        cmp.stage = stage;
        if cmp.lab.duration() > 0. {
            cmp.render()
        }
    })
    .key(format!("compareStage{stage:?}"))
}

fn controls(s: &State, ch: &Channel) -> El {
    let cmp = &s.comparison;
    let mut stages = scroll("compareStages").gap(6.).child(stage_button(s, None));
    for stage in &ch.stages {
        if stage.on && !matches!(stage.kind, Fx::Echo | Fx::Plugin) {
            stages = stages.child(stage_button(s, Some(stage.kind)));
        }
    }
    let mut outputs = scroll("compareOutputs").gap(6.);
    let mut count = 0;
    for d in s.devices.outputs.iter().filter(|d| listen_output(s, d)) {
        let id = d.id.clone();
        count += 1;
        outputs = outputs.child(
            button(&d.name, cmp.output.as_ref() == Some(&id), move |s| {
                if !s.comparison.busy() {
                    s.comparison.output = Some(id.clone());
                    s.comparison.error.clear();
                }
            })
            .key(format!("compareOut{}", d.id)),
        );
    }
    if count == 0 {
        outputs =
            outputs.child(fine("No headphones detected. Connect a headset and refresh.").wrap())
    }
    panel()
        .w(296.)
        .gap(10.)
        .child(cap("COMPARE"))
        .child(stages)
        .child(fine("Only enabled effects appear. Echo cancellation and VST3 are skipped.").wrap())
        .child(line())
        .child(bar().child(cap("LISTEN ON")).child(space()).child(button(
            "Refresh",
            false,
            State::refresh_devices,
        )))
        .child(outputs)
        .child(
            fine("Only detected headphones and headsets appear. Check the output before playing.")
                .wrap(),
        )
}

fn trace(cmp: &Comparison, width: f32, after: bool) -> El {
    let index = usize::from(after);
    let color = if after { GREEN } else { BEFORE };
    let name = if after { "After" } else { "Before" };
    let peaks = cmp.lab.peaks();
    let peak = peaks.iter().map(|pair| pair[index]).fold(0., f32::max);
    let mut chart = el().size(width, 68.).radius(6.).fill(c(BG));
    for tick in 1..10 {
        chart = chart.child(
            el().size(1., 68.)
                .absolute(width * tick as f32 / 10., 0.)
                .fill(c(0x23242d)),
        );
    }
    chart = chart.child(el().size(width, 1.).absolute(0., 34.).fill(c(LINE)));
    if cmp.lab.ready() {
        let dx = width / peaks.len().max(1) as f32;
        for (i, pair) in peaks.iter().enumerate() {
            let h = ((db(pair[index]) + 72.) / 72.).clamp(0., 1.) * 32.;
            if h > 0. {
                chart = chart.child(
                    el().size((dx - 1.).max(1.), 2. * h)
                        .absolute(i as f32 * dx, 34. - h)
                        .fill(c(color)),
                );
            }
        }
        if cmp.lab.playing().is_some() {
            let x =
                (cmp.lab.position() / cmp.lab.duration().max(0.01)).clamp(0., 1.) * (width - 2.);
            chart = chart.child(el().size(2., 68.).absolute(x, 0.).fill(c(WHITE)));
        }
    }
    let mut heading = bar().child(label(name, 15., 650., color)).child(space());
    if cmp.lab.ready() {
        heading = heading.child(mono(format!("Peak {}FS", readout(peak)), color));
        if !cmp.busy() {
            heading = heading.child(
                button(format!("Play {name}"), false, move |s| play(s, after))
                    .key(format!("play{name}")),
            );
        } else if cmp.lab.playing() == Some(after) {
            heading = heading.child(mono("PLAYING", GREEN));
        }
    }
    col().gap(4.).child(heading.h(32.)).child(chart)
}

pub(super) fn view(s: &State, width: f32) -> El {
    let cmp = &s.comparison;
    let Some(ch) = &cmp.input else {
        return panel().child(button("Back to Tune", false, |s| s.set_tab(TUNE)));
    };
    let graph_width = (width - 40. - 296. - 14. - 40.).max(200.);
    let mut actions = bar();
    if cmp.busy() {
        if cmp.lab.recording() || cmp.lab.playing().is_some() {
            actions = actions.child(
                button(
                    if cmp.lab.recording() {
                        "Stop recording"
                    } else {
                        "Stop playback"
                    },
                    true,
                    |s| s.comparison.lab.stop(),
                )
                .key("compareStop"),
            );
        } else {
            actions = actions.child(mono("Processing…", MUTED))
        }
    } else if cmp.confirm_stop && s.engine.is_some() {
        actions = actions
            .child(
                button("Cancel", false, |s| s.comparison.confirm_stop = false)
                    .key("cancelCompareStop"),
            )
            .child(
                button("Stop mix", true, |s| {
                    if s.tab == TAB && s.comparison.confirm_stop && s.engine.is_some() {
                        s.comparison.confirm_stop = false;
                        s.toggle();
                    }
                })
                .key("confirmCompareStop"),
            );
    } else if cmp.lab.duration() > 0. {
        actions = actions.child(
            button("Discard take", false, |s| {
                s.comparison.lab.clear();
                s.comparison.pending = false;
                s.comparison.error.clear();
            })
            .key("discardTake"),
        );
    } else if !s.devices.inputs.iter().any(|d| d.id == ch.source.id) {
        actions = actions
            .child(fine("Mic offline. Reconnect it, then refresh.").wrap())
            .child(button("Refresh", false, State::refresh_devices).key("compareReconnect"));
    } else if !standby(s) && s.engine.is_none() {
        actions = actions.child(mono("Waiting for audio devices…", MUTED));
    } else {
        actions = actions.child(button("Record take", true, record).key("recordTake"));
    }
    let mut detail = match cmp.stage {
        Some(fx) => format!(
            "{} · Same input up to this stage, then through it.",
            fx.name()
        ),
        None => {
            "Whole chain · Raw mic compared with the processed channel before sends.".to_string()
        }
    };
    if cmp.lab.ready() {
        let max = cmp
            .lab
            .peaks()
            .iter()
            .fold([0f32; 2], |a, v| [a[0].max(v[0]), a[1].max(v[1])]);
        if max[0] > 0. && max[1] > 0. {
            detail.push_str(&format!(
                "   Peak change {:+.1} dB",
                db(max[1]) - db(max[0])
            ));
        }
    }
    actions = actions
        .child(mono(
            if cmp.lab.ready() {
                format!("{:.1} s", cmp.lab.duration())
            } else {
                format!("{:.1} s / 10 s", cmp.lab.duration())
            },
            if cmp.lab.recording() { RED } else { MUTED },
        ))
        .child(space())
        .child(
            button(
                if cmp.lab.duration() > 0. {
                    "Discard & exit"
                } else {
                    "Back to Tune"
                },
                false,
                |s| s.set_tab(TUNE),
            )
            .key("compareExit"),
        );
    let mut body = scroll("compareBody")
        .gap(10.)
        .child(label(detail, 13., 550., WHITE).wrap())
        .child(trace(cmp, graph_width, false))
        .child(trace(cmp, graph_width, true))
        .child(
            bar()
                .child(mono("0 s", DIM))
                .child(space())
                .child(fine("Peak envelope · −72 to 0 dBFS"))
                .child(space())
                .child(mono(format!("{:.1} s", cmp.lab.duration()), DIM)),
        );
    if !cmp.error.is_empty() {
        body = body.child(label(&cmp.error, 13., 600., RED).wrap().key("compareError"));
    }
    let privacy = if cmp.confirm_stop && s.engine.is_some() {
        "Stopping silences all outputs, including calls. Then press Record take to start recording."
    } else if s.engine.is_some() && cmp.lab.duration() > 0. {
        "Stop the mix to play this take. Leaving Compare clears it."
    } else if s.engine.is_some() {
        "Recording requires standby. Record take asks before stopping your live mix."
    } else {
        "Recording uses this mic even when muted. Your take stays in memory and clears when you leave."
    };
    let content = panel()
        .grow(1.)
        .gap(10.)
        .child(bar().child(title("Voice comparison")).child(space()).child(
            label(format!("Record from: {}", ch.source.name), 14., 600., WHITE).max_lines(1),
        ))
        .child(actions)
        .child(fine(privacy).wrap())
        .child(line())
        .child(body);
    row()
        .grow(1.)
        .gap(14.)
        .child(controls(s, ch))
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            (0.0..1070.0).contains(&x) && (0.0..650.0).contains(&y),
            "{key} at {x},{y}"
        );
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.03);
    }

    fn finish(rt: &mut rune::Runtime<State>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.comparison.busy() || rt.state.comparison.pending {
            assert!(std::time::Instant::now() < deadline);
            rt.update(|s, _| {
                poll(s);
            });
            std::thread::yield_now();
        }
        rt.frame(0.03);
        assert!(
            rt.state.comparison.lab.ready(),
            "{}",
            rt.state.comparison.error
        );
    }

    #[test]
    fn live_record_requires_confirmation_and_a_separate_capture_click() {
        let mut s = State::test_state();
        let mic = Device {
            id: "headset".into(),
            name: "Microphone (G321 LIGHTSPEED)".into(),
        };
        s.devices.inputs.push(mic.clone());
        s.session.inputs.push(Channel::new(mic, 0));
        s.comparison.input = Some(s.session.inputs[0].clone());
        s.engine = Some(crate::audio::test_engine());
        s.tab = TAB;
        let original = s.session.clone();
        let mut rt = rune::Runtime::new(
            s,
            super::super::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        );
        rt.frame(0.);
        tap(&mut rt, "recordTake");
        assert!(rt.state.engine.is_some());
        assert!(!rt.state.comparison.busy());
        tap(&mut rt, "cancelCompareStop");
        assert!(rt.state.engine.is_some());
        tap(&mut rt, "recordTake");
        tap(&mut rt, "confirmCompareStop");
        assert!(rt.state.engine.is_none());
        rt.state.retiring.take().unwrap().join().unwrap();
        rt.update(|s, _| {
            poll(s);
        });
        rt.frame(0.03);
        assert!(rt.find("recordTake").is_some());
        assert!(!rt.state.comparison.busy());
        assert!(!rt.state.comparison.pending);
        assert!(rt.state.session == original);
    }

    #[test]
    fn local_comparison_keeps_one_take_and_clears_it_on_exit() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                let mut mic = Channel::new(
                    Device {
                        id: "test".into(),
                        name: "Desk mic".into(),
                    },
                    0,
                );
                for stage in &mut mic.stages {
                    stage.on = stage.kind == Fx::Gate;
                }
                mic.mute = true;
                s.session.inputs.push(mic);
                s.devices.outputs.push(Device::virtual_mic());
                s.devices.outputs.push(Device {
                    id: "nv".into(),
                    name: "Speakers (NVIDIA Broadcast)".into(),
                });
                s.devices.outputs.push(Device {
                    id: "feed".into(),
                    name: "Call Feed".into(),
                });
                s.tab = TUNE;
                let original = s.session.clone();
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
                tap(&mut rt, "openCompare");
                assert_eq!(rt.state.tab, TAB);
                assert!(rt.find("compareOutvoxarc:mic").is_none());
                assert!(rt.find("compareOutnv").is_none());
                assert!(rt.find("compareOutfeed").is_none());
                assert!(rt.find("compareReconnect").is_some());
                assert!(rt.find("recordTake").is_none());
                record(&mut rt.state);
                assert!(rt.state.comparison.error.contains("unavailable"));
                assert!(!rt.state.comparison.busy());
                rt.state.comparison.lab.test_take();
                rt.state.comparison.render();
                finish(&mut rt);
                let duration = rt.state.comparison.lab.duration();
                rt.state.session.inputs[0].solo = true;
                tap(&mut rt, "playBefore");
                assert!(rt.state.comparison.error.contains("headphone"));
                tap(&mut rt, "compareStageSome(Gate)");
                finish(&mut rt);
                assert_eq!(rt.state.comparison.stage, Some(Fx::Gate));
                assert_eq!(rt.state.comparison.lab.duration(), duration);
                tap(&mut rt, "compareStageNone");
                finish(&mut rt);
                tap(&mut rt, "compareStageSome(Gate)");
                finish(&mut rt);
                rt.update(|s, _| {
                    for stage in &mut s.session.inputs[0].stages {
                        stage.on = false;
                    }
                    s.session.inputs[0].delay = 100.;
                    play(s, true);
                    assert!(s.comparison.error.contains("Press Play again"));
                });
                finish(&mut rt);
                assert_eq!(rt.state.comparison.stage, None);
                assert!(rt.find("compareStageSome(Gate)").is_none());
                assert_eq!(rt.state.comparison.lab.duration(), duration + 0.1);
                rt.update(|s, _| {
                    s.session = original.clone();
                    poll(s);
                });
                finish(&mut rt);
                assert_eq!(rt.state.comparison.lab.duration(), duration);
                tap(&mut rt, "nav0");
                assert_eq!(rt.state.tab, 0);
                assert!(rt.state.comparison.input.is_none());
                assert!(!rt.state.comparison.lab.ready());
                assert_eq!(rt.state.comparison.lab.duration(), 0.);
                assert!(
                    rt.state.session == original
                        && rt.state.engine.is_none()
                        && rt.state.save.is_none()
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
