//! Compact self-test strip and results panel inside Signal check.
use super::*;
use crate::audio::self_test::{self, Report};

#[derive(Default)]
pub(crate) struct SelfTest {
    report: Option<Report>,
    open: bool,
}

impl SelfTest {
    pub(super) fn open(&self) -> bool {
        self.open
    }

    pub(super) fn run(&mut self, open: bool) {
        self.report = Some(self_test::run());
        self.open = open;
    }

    pub(super) fn close(&mut self) {
        self.open = false;
    }
}

fn status_badge(report: Option<&Report>) -> (String, u32) {
    match report {
        Some(r) if r.passed() => (
            format!("PASS {}/{}", r.passed_count(), r.checks.len()),
            GREEN,
        ),
        Some(r) => (format!("FAIL {}/{}", r.failed_count(), r.checks.len()), RED),
        None => ("NOT RUN".into(), MUTED),
    }
}

pub(super) fn strip(s: &State) -> El {
    let (badge, color) = status_badge(s.self_test.report.as_ref());
    let summary = match &s.self_test.report {
        Some(r) if r.passed() => "In-memory DSP & bus mix verified · No hardware verified",
        Some(_) => "One or more in-memory checks failed · Open report for details",
        None => "Verify DSP chain, sends, mute, solo, gain & limiters · No hardware verified",
    };
    let mut row = bar()
        .key("selfTestStrip")
        .px(14.)
        .h(46.)
        .radius(10.)
        .fill(c(PANEL))
        .border(1., c(LINE))
        .child(cap("SELF-TEST"))
        .child(mono(badge, color))
        .child(fine(summary).grow(1.).max_lines(1));
    if s.self_test.report.is_some() {
        row = row
            .child(button("View report", false, |s| s.self_test.open = true).key("viewSelfTest"));
    }
    row.child(button("Run self-test", false, |s| s.self_test.run(true)).key("runSelfTest"))
}

pub(super) fn panel(s: &State, closable: bool) -> El {
    let (badge, badge_color) = status_badge(s.self_test.report.as_ref());
    let mut head = bar()
        .child(title("Audio self-test"))
        .child(mono(badge, badge_color))
        .child(space())
        .child(
            button("Run self-test", true, move |s| s.self_test.run(closable)).key("runSelfTest"),
        );
    if closable {
        head = head
            .child(button("Back to signal", false, |s| s.self_test.close()).key("closeSelfTest"));
    }

    let limitation = col()
        .padding(10.)
        .gap(4.)
        .radius(8.)
        .fill(c(BG))
        .border(1., c(LINE))
        .child(mono("LIMITATION · NO HARDWARE VERIFIED", 0xf0c574))
        .child(fine(self_test::LIMITATION).wrap());

    let mut content = scroll("self-test-checks").gap(6.);
    if let Some(report) = &s.self_test.report {
        let name_width = if closable { 200. } else { 172. };
        for check in &report.checks {
            let (tag, tag_color, border_color) = if check.passed {
                ("PASS", GREEN, LINE)
            } else {
                ("FAIL", RED, 0x75404b)
            };
            content = content.child(
                bar()
                    .key(format!("selfTestCheck_{}", check.id))
                    .padding(10.)
                    .radius(8.)
                    .fill(c(RAISED))
                    .border(1., c(border_color))
                    .child(mono(tag, tag_color).w(40.))
                    .child(body(check.name).w(name_width))
                    .child(mono(&check.detail, MUTED).grow(1.).wrap()),
            );
        }
    } else {
        content = content
            .child(
                body("Run a deterministic in-memory check of Faderbird's audio engine.")
                    .wrap()
                    .mt(4.),
            )
            .child(
                fine("Tests silence floor, voice DSP chain (HPF, gate, EQ, compressor, limiter), send routing, input/send/bus gain, mute, solo isolation, bus summing, loudness, and stereo ceiling limiting.")
                    .wrap(),
            )
            .child(
                fine("No live routing, recording, audio devices, drivers, VST3 plugins, or network calls are touched.")
                    .wrap(),
            );
    }

    super::panel()
        .grow(1.)
        .child(head)
        .child(limitation)
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Channel, Device};

    #[test]
    fn empty_signal_check_runs_self_test_without_side_effects_at_min_size() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.tab = 4;
                let before_session = s.session.clone();
                let mut rt = rune::Runtime::new(
                    s,
                    crate::ui::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);
                assert!(rt.find("emptyOpenMixer").is_some());
                let (x, y) = rt.find("runSelfTest").expect("run button in empty state");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);

                assert!(rt.state.session == before_session);
                assert!(rt.state.save.is_none());
                assert!(rt.state.engine.is_none());
                assert!(
                    rt.state
                        .self_test
                        .report
                        .as_ref()
                        .is_some_and(Report::passed)
                );
                assert!(rt.find("selfTestCheck_silence").is_some());
                assert!(rt.find("selfTestCheck_limiter_ceiling").is_some());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn populated_signal_check_toggles_compact_self_test_at_min_size() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.session.add_bus(Device::virtual_mic());
                s.session.inputs.push(Channel::new(
                    Device {
                        id: "mic".into(),
                        name: "Desk Mic".into(),
                    },
                    1,
                ));
                let before_session = s.session.clone();
                let mut rt = rune::Runtime::new(
                    s,
                    crate::ui::view,
                    (1070., 650.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);
                assert!(
                    rt.find("runSelfTest").is_none() && rt.find("selfTestStrip").is_none(),
                    "self-test must not occupy Mixer or the top header"
                );
                let (x, y) = rt.find("nav4").expect("Signal check nav tab");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);

                assert!(rt.find("selfTestStrip").is_some());
                assert!(rt.find("viewSelfTest").is_none());

                let (x, y) = rt.find("runSelfTest").expect("run button in strip");
                assert!((0.0..1070.0).contains(&x) && (0.0..650.0).contains(&y));
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);

                assert!(rt.state.self_test.open());
                assert!(rt.find("selfTestCheck_dsp_chain").is_some());
                assert!(rt.find("selfTestCheck_bus_mixing").is_some());

                rt.click("nav4");
                assert!(rt.state.self_test.open());
                assert!(rt.find("selfTestCheck_bus_mixing").is_some());

                let (x, y) = rt.find("closeSelfTest").expect("close report button");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);

                assert!(!rt.state.self_test.open());
                assert!(rt.find("selfTestStrip").is_some());
                let (x, y) = rt.find("viewSelfTest").expect("view report button");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);
                assert!(rt.state.self_test.open());
                assert!(rt.find("selfTestCheck_silence").is_some());
                rt.click("nav0");
                rt.click("nav4");
                assert!(!rt.state.self_test.open());
                assert!(rt.find("viewSelfTest").is_some());

                assert!(rt.state.session == before_session);
                assert!(rt.state.save.is_none());
                assert!(rt.state.engine.is_none());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
