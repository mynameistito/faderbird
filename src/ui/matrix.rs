//! Stage send switches without touching the session or the live worker.
use super::*;
use crate::model::{CaptureState, SendPatch};
use route_status::AMBER;

const SOURCE: f32 = 222.;
const GAP: f32 = 8.;

#[derive(Default)]
pub(super) struct Matrix {
    page: usize,
    patches: Vec<SendPatch>,
    reviewing: bool,
    notice: Option<(String, u32)>,
}

pub(super) fn open(s: &mut State) {
    s.number = None;
    s.source_edit.clear();
    s.desk.close_picker();
    s.desk.matrix = Some(Matrix::default());
}

fn close(s: &mut State) {
    s.desk.matrix = None;
}

fn stage(s: &mut State, patch: &SendPatch) {
    let (Some(i), Some(j)) = (input_index(s, &patch.input), output_index(s, &patch.output)) else {
        return;
    };
    let Some(matrix) = &mut s.desk.matrix else {
        return;
    };
    if matrix.reviewing || s.session.inputs[i].sends.get(j) != Some(&patch.expected_enabled) {
        return;
    }
    matrix.notice = None;
    if let Some(index) = matrix.pending(&patch.input, &patch.output) {
        matrix.patches.remove(index);
    } else {
        matrix.patches.push(patch.clone());
    }
}

fn begin_review(s: &mut State) {
    let Some(mut matrix) = s.desk.matrix.take() else {
        return;
    };
    for patch in &mut matrix.patches {
        if patch.enabled {
            patch.expected_capture =
                input_index(s, &patch.input).and_then(|i| crate::signal::capture_review(s, i));
        }
    }
    matrix.reviewing = !matrix.patches.is_empty();
    s.desk.matrix = Some(matrix);
}

impl State {
    pub(crate) fn observe_send_review(&mut self) {
        let Some(matrix) = self.desk.matrix.as_ref().filter(|m| m.reviewing) else {
            return;
        };
        let changed = matrix.patches.iter().any(|patch| {
            patch.enabled
                && patch.expected_capture
                    != input_index(self, &patch.input)
                        .and_then(|i| crate::signal::capture_review(self, i))
        });
        if changed && let Some(matrix) = &mut self.desk.matrix {
            matrix.reviewing = false;
            matrix.notice = Some((
                "Microphone capture changed. Review the pending sends again.".into(),
                AMBER,
            ));
        }
    }
}

fn apply(s: &mut State) {
    // A committed edit discards any open draft. Keep this one aside so a
    // rejected review can be corrected without losing the other switches.
    let Some(mut matrix) = s.desk.matrix.take() else {
        return;
    };
    if matrix.reviewing {
        matrix.reviewing = false;
        matrix.notice = Some(match s.apply_sends(&matrix.patches) {
            Ok(()) => {
                matrix.patches.clear();
                ("Changes applied to the mix.".into(), GREEN)
            }
            Err(e) => (format!("Nothing applied. {e}"), AMBER),
        });
    }
    s.desk.matrix = Some(matrix);
}

fn state_label(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
}

fn change(patch: &SendPatch) -> String {
    format!(
        "{} → {}",
        state_label(patch.expected_enabled),
        state_label(patch.enabled)
    )
}

fn repeated_names<'a>(
    devices: impl Iterator<Item = &'a Device>,
) -> std::collections::HashSet<&'a str> {
    let mut seen = std::collections::HashSet::new();
    devices
        .map(|d| d.name.as_str())
        .filter(|name| !seen.insert(*name))
        .collect()
}

fn device_label(device: &Device, index: usize, detail: &str, duplicate: bool) -> El {
    let mut caption = bar()
        .gap(6.)
        .child(mono(format!("{:02}  {detail}", index + 1), MUTED));
    if duplicate {
        caption = caption.child(mono(&device.id, DIM).grow(1.).truncate_middle());
    }
    col()
        .gap(3.)
        .help(format!("{}\n{}", device.name, device.id))
        .child(caption)
        .child(label(&device.name, 14., 600., WHITE).w_full().max_lines(2))
}

impl Matrix {
    pub(super) fn discard(&mut self) {
        if !self.patches.is_empty() {
            self.patches.clear();
            self.reviewing = false;
            self.notice = Some((
                "Pending sends discarded. Review the current mix before editing.".into(),
                AMBER,
            ));
        }
    }

    fn pending(&self, input: &str, output: &str) -> Option<usize> {
        self.patches
            .iter()
            .position(|p| p.input == input && p.output == output)
    }

    fn cell(&self, s: &State, i: usize, j: usize, width: f32) -> El {
        let ch = &s.session.inputs[i];
        let input = &ch.source;
        let output = &s.session.outputs[j].device;
        let on = ch.sends[j];
        let gain = ch.send_gain[j];
        let display_gain = (gain * 100.).round() / 100.;
        let patch = SendPatch {
            input: input.id.clone(),
            output: output.id.clone(),
            expected_enabled: on,
            enabled: !on,
            expected_capture: None,
        };
        let pending = self.pending(&input.id, &output.id).is_some();
        let (status, color, fill, border) = if pending {
            (change(&patch), AMBER, 0x362c24, AMBER)
        } else if on {
            ("On".into(), GREEN, 0x1c302e, 0x34574c)
        } else {
            ("Off".into(), MUTED, RAISED, LINE)
        };
        bar()
            .key(format!("matrixSend{}|{}", input.id, output.id))
            .size(width, 54.)
            .px(12.)
            .radius(8.)
            .fill(c(fill))
            .border(1., c(border))
            .hover(c(0x353641))
            .role("switch")
            .label(format!(
                "Stage send from input {} {} to output {} {}, {}{status}, {gain} dB",
                i + 1,
                input.name,
                j + 1,
                output.name,
                if pending { "pending " } else { "" }
            ))
            .checked(if pending { !on } else { on })
            .focusable(true)
            .focus_ring(2., 1., c(WHITE))
            .on_press(move |s: &mut State| stage(s, &patch))
            .child(label(status, 14., 650., color))
            .child(space())
            .child(mono(
                format!("{display_gain} dB"),
                if on || pending { WHITE } else { MUTED },
            ))
    }

    pub(super) fn view(&self, s: &State, width: f32) -> El {
        // The outer Mixer page keeps its navigation key across all three views.
        // Give the grid and review distinct identities for focus and automation.
        let content = if self.reviewing {
            self.review(s).key("matrixReviewPanel")
        } else {
            self.grid(s, width).key("matrixGrid")
        };
        col().grow(1.).child(content)
    }

    fn grid(&self, s: &State, width: f32) -> El {
        let inputs = &s.session.inputs;
        let outputs = &s.session.outputs;
        let mut header = bar().child(title("Send matrix")).child(space());
        let pending = self.patches.len();
        let exit = button(
            if pending == 0 {
                "Back to rows"
            } else {
                "Cancel"
            },
            false,
            close,
        )
        .key("matrixClose")
        .label(if pending == 0 {
            "Back to channel rows"
        } else {
            "Cancel all pending sends"
        });
        if inputs.is_empty() || outputs.is_empty() {
            let hint = match (inputs.is_empty(), outputs.is_empty()) {
                (true, true) => "Add a channel and an output in Mixer to start routing.",
                (true, false) => "Add a channel in Mixer to send audio to your outputs.",
                _ => "Add an output in Mixer to choose where to send your channels.",
            };
            return panel().grow(1.).child(header.child(exit)).child(
                col()
                    .grow(1.)
                    .center()
                    .gap(10.)
                    .child(title("No sends to show"))
                    .child(body(hint))
                    .child(button("Back to Mixer", true, close).key("matrixEmptyBack")),
            );
        }

        // Leave room for the window gutters, panel, and vertical scrollbar.
        let available = width - 40. - 38. - 12. - SOURCE;
        let count = outputs
            .len()
            .min((available / 184.).floor().max(1.) as usize);
        let page = self.page.min((outputs.len() - 1) / count);
        let start = page * count;
        let end = (start + count).min(outputs.len());
        let cell_width = (available / (end - start) as f32).floor() - GAP;
        if count < outputs.len() {
            header = header.child(mono(
                format!("Outputs {}–{end} of {}", start + 1, outputs.len()),
                MUTED,
            ));
            if page > 0 {
                header = header.child(page_button("Previous", "matrixPrevious", page - 1));
            }
            if end < outputs.len() {
                header = header.child(page_button("Next", "matrixNext", page + 1));
            }
        }
        let duplicate_outputs = repeated_names(outputs.iter().map(|bus| &bus.device));
        let mut columns = bar().gap(GAP).child(cap("INPUT").w(SOURCE));
        for (j, bus) in outputs.iter().enumerate().take(end).skip(start) {
            let detail = if bus.mute {
                "OUTPUT · MUTED"
            } else {
                "OUTPUT"
            };
            let duplicate = duplicate_outputs.contains(bus.device.name.as_str());
            columns = columns.child(device_label(&bus.device, j, detail, duplicate).w(cell_width));
        }
        let duplicate_inputs = repeated_names(inputs.iter().map(|ch| &ch.source));
        let mut rows = scroll("matrixRows").gap(GAP);
        for (i, ch) in inputs.iter().enumerate() {
            let detail = match (ch.mute, ch.solo) {
                (true, true) => "MUTED · SOLO",
                (true, false) => "MUTED",
                (false, true) => "SOLO",
                _ if ch.source.app().is_some() => "APP",
                _ if ch.source.media() => "PLAYBACK",
                _ => "MIC",
            };
            let duplicate = duplicate_inputs.contains(ch.source.name.as_str());
            let mut row = bar()
                .gap(GAP)
                .key(format!("matrixInput{}", ch.source.id))
                .child(device_label(&ch.source, i, detail, duplicate).w(SOURCE));
            for j in start..end {
                row = row.child(self.cell(s, i, j, cell_width));
            }
            rows = rows.child(row);
        }
        let mut footer = bar();
        if let Some((text, color)) = &self.notice {
            footer = footer.child(
                label(text, 13., 550., *color)
                    .key("matrixNotice")
                    .grow(1.)
                    .wrap(),
            );
        } else {
            footer = footer.child(fine("Select a send to stage a change. Select it again to undo. The mix stays unchanged until Apply.").grow(1.).wrap());
        }
        if pending > 0 {
            footer = footer
                .child(mono(format!("{pending} pending"), AMBER).key("matrixPending"))
                .child(button("Review changes", true, begin_review).key("matrixReview"));
        }
        panel()
            .grow(1.)
            .child(header.child(exit))
            .child(line())
            .child(columns)
            .child(rows)
            .child(line())
            .child(footer.h(32.))
    }

    fn review(&self, s: &State) -> El {
        let mut changes = scroll("matrixChanges").gap(GAP);
        for patch in &self.patches {
            let (Some(i), Some(j)) = (input_index(s, &patch.input), output_index(s, &patch.output))
            else {
                return panel()
                    .grow(1.)
                    .center()
                    .child(title("The mix changed. Review the current sends again."))
                    .child(button("Back to Mixer", true, close));
            };
            let ch = &s.session.inputs[i];
            let bus = &s.session.outputs[j];
            let mut input = review_device(&ch.source, i, "Input");
            if let Some(backup) = &ch.fallback {
                input = input
                    .child(body(format!("Backup · {}", backup.name)).wrap())
                    .child(mono(&backup.id, MUTED).wrap());
            }
            if let Some(review) = &patch.expected_capture {
                let (status, color) = match review.state {
                    CaptureState::Standby => ("Standby", MUTED),
                    CaptureState::Starting => ("Waiting for capture", AMBER),
                    CaptureState::Offline => ("Reconnecting", AMBER),
                    CaptureState::Primary => ("Using primary", GREEN),
                    CaptureState::Backup => ("Using backup", AMBER),
                };
                input = input.child(label(status, 13., 600., color));
            }
            changes = changes.child(
                bar()
                    .padding(14.)
                    .radius(9.)
                    .fill(c(RAISED))
                    .child(input)
                    .child(mono("→", MUTED))
                    .child(review_device(&bus.device, j, "Output"))
                    .child(mono(format!("{} dB", ch.send_gain[j]), WHITE).w(98.).wrap())
                    .child(label(change(patch), 15., 650., AMBER).w(90.)),
            );
        }
        panel().grow(1.)
            .child(bar()
                .child(title("Review sends"))
                .child(mono(format!("{} pending", self.patches.len()), AMBER))
                .child(space())
                .child(button("Edit matrix", false, |s| {
                    if let Some(matrix) = &mut s.desk.matrix {
                        matrix.reviewing = false;
                    }
                }).key("matrixEdit"))
                .child(button("Cancel", false, close).key("matrixCancel")))
            .child(line())
            .child(changes)
            .child(line())
            .child(bar()
                // Keep Apply away from the button that opened this review.
                .child(button("Apply", true, apply).key("matrixApply").label("Apply all pending sends"))
                .child(body(if s.engine.is_some() {
                    "The mix is live. Applying these changes can send audio to other apps immediately."
                } else {
                    "These sends take effect when you start the mix. Gains, mute and solo stay unchanged."
                }).grow(1.).wrap()))
    }
}

fn page_button(name: &str, key: &str, page: usize) -> El {
    button(name, false, move |s| {
        if let Some(matrix) = &mut s.desk.matrix {
            matrix.page = page;
        }
    })
    .key(key)
    .label(format!("{name} outputs"))
}

fn review_device(device: &Device, index: usize, kind: &str) -> El {
    col()
        .grow(1.)
        .gap(4.)
        .child(body(format!("{kind} {:02} · {}", index + 1, device.name)).wrap())
        .child(mono(&device.id, MUTED).wrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn fixture() -> State {
        let mut s = State::test_state();
        s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
            supported: true,
            connected: true,
            driver_installed: true,
        });
        s.session.add_bus(Device::virtual_mic());
        for (id, name) in [
            ("phones", "Headphones (USB Audio)"),
            ("desk", "Speakers (Studio Monitor)"),
            ("usb", "Headphones (USB Audio)"),
            ("stream", "Stream mix"),
            ("record", "Recorder"),
        ] {
            s.session.add_bus(Device {
                id: id.into(),
                name: name.into(),
            });
        }
        s.session.outputs[2].mute = true;
        for i in 0..12 {
            let name = match i {
                0 | 1 => "Microphone (USB Studio)".to_owned(),
                2 => "Music.exe · 1234".to_owned(),
                _ => format!("Microphone (Studio {i})"),
            };
            let id = if i == 2 {
                "pid:1234:5678".into()
            } else {
                format!("mic{i}")
            };
            let mut ch = Channel::new(Device { id, name }, s.session.outputs.len());
            ch.sends[1] = i == 2;
            ch.send_gain[1] = -8.75;
            ch.send_gain[0] = -3.;
            ch.mute = i == 1;
            ch.solo = i == 0;
            s.devices.inputs.push(ch.source.clone());
            s.session.inputs.push(ch);
        }
        s
    }

    fn mixer(s: State) -> rune::Runtime<State> {
        rune::Runtime::new(s, crate::ui::view, (1070., 650.), rune::Env::new(true, 1.))
    }

    #[test]
    fn minimum_window_pages_and_scrolls_then_applies_all_reviewed_switches_once() {
        let mut s = fixture();
        let (tx, updates) = mpsc::channel();
        s.live_sink = Some(tx);
        let before = s.session.clone();
        let mut rt = mixer(s);
        rt.click("deskOutputphones");
        assert!(rt.find("deskLevelmic0|phones").is_some());
        rt.click("deskMatrix");
        assert!(rt.find("deskGainmic0").is_none());
        assert!(rt.find("matrixReview").is_none());
        assert!(rt.find("matrixSendmic0|record").is_none());
        let cell = rt.find_by_role("switch", "Stage send from input 1 Microphone (USB Studio) to output 2 Headphones (USB Audio), Off, -8.75 dB").unwrap();
        assert!(cell.focusable);
        assert!(cell.rect[0] + cell.rect[2] < 1070.);
        rt.click("matrixSendmic0|phones");
        assert!(rt.find_by_role("switch", "Stage send from input 1 Microphone (USB Studio) to output 2 Headphones (USB Audio), pending Off → On, -8.75 dB").is_ok());
        rt.click("matrixSendmic0|phones");
        assert!(rt.find("matrixReview").is_none());
        rt.click("matrixSendmic0|phones");
        rt.click("matrixSendpid:1234:5678|phones");
        rt.click("matrixNext");
        let review = rt.find("matrixReview").unwrap();
        assert!(review.0 < 1070. && review.1 < 650.);
        rt.update(|_, tx| tx.scroll_into_view("matrixInputmic11"));
        rt.frame(0.3);
        let last = rt.find("matrixSendmic11|record").unwrap();
        assert!(last.0 < 1070. && last.1 < review.1);
        rt.click("matrixSendmic11|record");
        assert_eq!(rt.find("matrixReview"), Some(review));
        rt.click("matrixReview");
        assert_ne!(rt.find("matrixApply"), Some(review));
        let elements = rt.elements();
        for id in ["mic0", "pid:1234:5678", "mic11", "phones", "record"] {
            assert!(
                elements.iter().any(|el| el.text.as_deref() == Some(id)),
                "{id}"
            );
        }
        assert!(rt.state.session == before && rt.state.save.is_none());
        assert!(updates.try_recv().is_err());
        rt.click("matrixApply");
        let mut expected = before;
        expected.inputs[0].sends[1] = true;
        expected.inputs[2].sends[1] = false;
        expected.inputs[11].sends[5] = true;
        assert!(rt.state.session == expected && rt.state.save.is_some());
        assert!(updates.try_recv().unwrap() == expected && updates.try_recv().is_err());
        assert!(rt.find("matrixApply").is_none() && rt.find("matrixPending").is_none());
        rt.click("matrixPrevious");
        rt.click("matrixClose");
        rt.click("deskSendmic0|phones");
        assert!(!rt.state.session.inputs[0].sends[1]);
        assert_eq!(rt.state.session.inputs[0].send_gain[1], -8.75);
        assert!(updates.try_recv().unwrap() == rt.state.session);
    }

    #[test]
    fn cancel_navigation_and_external_edits_discard_the_draft() {
        let mut rt = mixer(fixture());
        let before = rt.state.session.clone();
        for leave in ["matrixCancel", "nav4"] {
            rt.click("deskMatrix");
            rt.click("matrixSendmic0|phones");
            rt.click("nav0");
            assert!(rt.find("matrixReview").is_some());
            rt.click("matrixReview");
            rt.click("nav0");
            assert!(rt.find("matrixApply").is_some());
            rt.click("matrixEdit");
            rt.click("matrixReview");
            rt.click(leave);
            rt.click("nav0");
            assert!(rt.state.session == before && rt.state.save.is_none());
        }
        rt.click("deskMatrix");
        assert!(rt.find("matrixReview").is_none());
        rt.click("matrixSendmic0|phones");
        rt.click("matrixReview");
        let (x, y) = rt.find("matrixApply").unwrap();
        rt.pointer_down(x, y);
        rt.update(|s, _| {
            s.session.remove_bus(1);
            s.changed();
            s.save = None;
        });
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert!(rt.find("matrixNotice").is_some());
        assert!(rt.find("matrixApply").is_none() && rt.find("matrixReview").is_none());
        assert!(!rt.state.session.inputs[0].sends[1] && rt.state.save.is_none());
    }

    #[test]
    fn review_names_the_backup_and_rejects_a_capture_change_at_apply() {
        let mut s = fixture();
        s.session.inputs[0].fallback = Some(Device {
            id: "second-id".into(),
            name: "Backup mic".into(),
        });
        s.engine = Some(crate::audio::test_engine());
        s.meters = crate::audio::Meters::for_session(&s.session);
        s.meters.frames = 480;
        let before = s.session.clone();
        let (tx, updates) = mpsc::channel();
        s.live_sink = Some(tx);
        let mut rt = mixer(s);
        rt.click("deskMatrix");
        rt.click("matrixSendmic0|phones");
        rt.click("matrixReview");
        let contains = |rt: &rune::Runtime<State>, text: &str| {
            rt.elements()
                .iter()
                .any(|el| el.text.as_deref().is_some_and(|s| s.contains(text)))
        };
        assert!(contains(&rt, "second-id") && contains(&rt, "Backup mic"));
        assert!(contains(&rt, "Using primary"));

        // A fallback and recovery can both arrive before the next draw.
        let (reports, rx) = mpsc::channel();
        let mut backup = rt.state.meters.clone();
        backup.inputs[0].backup = true;
        reports.send(Ok(backup.clone())).unwrap();
        reports.send(Ok(rt.state.meters.clone())).unwrap();
        rt.update(move |s, tx| {
            s.engine.as_mut().unwrap().report = rx;
            s.poll(0., tx);
        });
        rt.frame(0.02);
        assert!(!rt.state.meters.inputs[0].backup);
        assert!(rt.find("matrixApply").is_none() && rt.find("matrixNotice").is_some());
        assert!(rt.state.session == before && updates.try_recv().is_err());
        rt.click("matrixReview");
        assert!(contains(&rt, "Using primary"));

        // Change between the last render and the press. Apply must check again.
        reports.send(Ok(backup)).unwrap();
        rt.click("matrixApply");
        assert!(
            rt.state.session == before && rt.state.save.is_none() && updates.try_recv().is_err()
        );
        assert!(rt.find("matrixApply").is_none() && rt.find("matrixNotice").is_some());
        rt.click("matrixReview");
        assert!(contains(&rt, "Using backup"));
        rt.click("matrixApply");
        assert!(rt.state.session.inputs[0].sends[1]);
        assert!(updates.try_recv().unwrap() == rt.state.session);

        // Disabling a send needs no capture approval. Keep both device IDs
        // visible without presenting a stale live status.
        rt.click("matrixSendmic0|phones");
        rt.click("matrixReview");
        assert!(contains(&rt, "second-id"));
        assert!(!contains(&rt, "Using backup"));
        rt.update(|s, _| s.meters.inputs[0].backup = false);
        rt.click("matrixApply");
        assert!(!rt.state.session.inputs[0].sends[1]);
        assert!(updates.try_recv().unwrap() == rt.state.session);
    }

    #[test]
    fn an_external_batch_only_invalidates_review_if_it_changes_the_mix() {
        let mut rt = mixer(fixture());
        rt.click("deskMatrix");
        rt.click("matrixSendmic0|phones");
        rt.click("matrixReview");
        let mut external = SendPatch {
            input: "mic1".into(),
            output: "usb".into(),
            expected_enabled: false,
            enabled: false,
            expected_capture: None,
        };
        rt.update(|s, _| s.apply_sends(std::slice::from_ref(&external)).unwrap());
        rt.frame(0.02);
        assert!(rt.find("matrixApply").is_some() && rt.state.save.is_none());
        external.enabled = true;
        rt.update(|s, _| s.apply_sends(&[external]).unwrap());
        rt.frame(0.02);
        assert!(rt.find("matrixApply").is_none() && rt.find("matrixReview").is_none());
        assert!(!rt.state.session.inputs[0].sends[1]);
        assert!(rt.state.session.inputs[1].sends[3]);
    }

    #[test]
    fn empty_matrix_returns_to_rows_and_unsafe_review_leaves_live_mix_untouched() {
        let mut s = fixture();
        s.session.inputs.clear();
        let mut rt = mixer(s);
        rt.click("deskMatrix");
        assert!(rt.find("matrixApply").is_none());
        rt.click("matrixEmptyBack");
        let (tx, updates) = mpsc::channel();
        rt.update(|s, _| {
            s.live_sink = Some(tx);
            s.session.inputs.push(Channel::new(
                s.session.outputs[1].device.loopback(),
                s.session.outputs.len(),
            ));
        });
        let before = rt.state.session.clone();
        rt.click("deskMatrix");
        rt.click("matrixSendloopback:phones|voxarc:mic");
        rt.click("matrixSendloopback:phones|phones");
        rt.click("matrixReview");
        rt.click("matrixApply");
        assert!(
            rt.state.session == before && rt.state.save.is_none() && updates.try_recv().is_err()
        );
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.key.as_deref() == Some("matrixNotice")
                    && el.text.as_deref().unwrap().contains("Playback"))
        );
        rt.click("matrixClose");
        assert!(rt.find("deskMatrix").is_some());
    }
}
