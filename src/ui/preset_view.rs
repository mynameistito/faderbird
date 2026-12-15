use super::*;

fn save(s: &mut State, replace: bool) {
    let Some(ch) = s.session.inputs.get(s.selected) else {
        return;
    };
    s.remove_preset = None;
    match s.presets.save(ch, &s.preset_name.text, replace) {
        Ok(()) => {
            s.preset_name = rune::TextEdit::new(String::new());
            s.error.clear();
            s.sync_preset_preview();
        }
        Err(e) => s.error = format!("{e:#}"),
    }
}

fn replacement_revision(s: &State) -> Option<u64> {
    s.presets
        .find(&s.preset_name.text)
        .filter(|p| !p.built_in())
        .map(|p| p.revision)
}

fn save_button(s: &State, ch: &Channel) -> El {
    let source = ch.source.id.clone();
    let tuning = s.preset_tuning_revision;
    let draft = s.preset_name.text.clone();
    let target = replacement_revision(s);
    let label = if target.is_some() { "Replace" } else { "Save" };
    // Rune resolves a held press by path after a redraw. Change the button's
    // path with the displayed choice, leaving the text field's focus intact.
    let key = format!("presetSave{target:?}|{tuning}|{source:?}|{draft:?}");
    let action = button(label, false, move |s| {
        if s.tab == TUNE
            && s.inspector == Inspector::Presets
            && s.preset_tuning_revision == tuning
            && s.session
                .inputs
                .get(s.selected)
                .is_some_and(|ch| ch.source.id == source)
            && s.preset_name.text == draft
            && replacement_revision(s) == target
        {
            save(s, target.is_some());
        }
    });
    bar().key(key).child(action.key("savePreset"))
}

fn apply(s: &mut State, name: Option<&str>) {
    let Some(ch) = s.session.inputs.get_mut(s.selected) else {
        return;
    };
    match s.presets.apply(ch, name) {
        Ok(()) => s.preset_applied(),
        Err(e) => {
            s.error = format!("{e:#}");
            s.sync_preset_preview();
        }
    }
}

pub(super) fn view(s: &State, ch: &Channel) -> El {
    let current = s.presets.current(ch).unwrap_or("Custom tuning");
    let previewing = s.active_preset_preview().map(|p| p.preset.as_str());
    let mut panel = panel()
        .w(362.)
        .child(bar().child(title("Voice presets")).child(space()).child(
            button("Done", false, |s| s.set_inspector(Inspector::Effect)).key("closePresets"),
        ))
        .child(
            bar()
                .child(mono(format!("CH {:02}", s.selected + 1), RED))
                .child(
                    body(
                        ch.source
                            .name
                            .trim_start_matches("Microphone (")
                            .trim_end_matches(')'),
                    )
                    .grow(1.)
                    .wrap(),
                ),
        )
        .child(fine("Gain, routing, echo cancellation and VST3 stay with this input.").wrap());
    if let Some(name) = previewing {
        let revision = s.preset_preview_revision;
        let finish = move |action: fn(&mut State)| {
            move |s: &mut State| {
                if s.preset_preview_revision == revision && s.active_preset_preview().is_some() {
                    action(s);
                }
            }
        };
        let hint = if s.engine.is_some() {
            "Auditioning live."
        } else {
            "Start mix to hear."
        };
        panel = panel.child(
            col()
                .key("presetPreviewCard")
                .instant_changes()
                .padding(10.)
                .gap(6.)
                .fill(c(WINE))
                .border(1., c(0xf0c574))
                .radius(9.)
                .child(
                    bar()
                        .child(mono("PREVIEW", 0xf0c574))
                        .child(body(name).grow(1.).wrap()),
                )
                .child(
                    bar()
                        .key(format!("previewActions{revision}"))
                        .gap(6.)
                        .child(fine(hint).grow(1.).wrap())
                        .child(
                            button("Keep", true, finish(State::keep_preset_preview))
                                .label(format!("Keep {name}"))
                                .key("keepPresetPreview"),
                        )
                        .child(
                            button("Revert", false, finish(State::cancel_preset_preview))
                                .label("Revert preview")
                                .key("revertPresetPreview"),
                        ),
                ),
        );
    }
    if let Some(previous) = s.presets.alternate(ch) {
        panel = panel.child(
            col()
                .padding(10.)
                .gap(6.)
                .fill(c(BG))
                .radius(9.)
                .child(
                    bar()
                        .child(mono("NOW", GREEN))
                        .child(body(current).grow(1.).wrap()),
                )
                .child(
                    bar()
                        .child(fine(previous).grow(1.).wrap())
                        .child(button("Swap A/B", false, |s| apply(s, None)).key("swapPreset")),
                ),
        );
    }
    let field = single_line_input(&s.preset_name, rune::tok::type_::BODY, 8.)
        .key("presetName")
        .label("Preset name")
        .placeholder("Name this sound", c(MUTED))
        .grow(1.)
        .h(34.)
        .radius(7.)
        .fill(c(BG))
        .border(1., c(LINE))
        .color(c(WHITE))
        .on_edit(|s: &mut State| &mut s.preset_name)
        .on_submit(|s: &mut State, _| save(s, false));
    panel = panel.child(
        bar()
            .key("presetSaveRow")
            .instant_changes()
            .child(field)
            .child(save_button(s, ch)),
    );
    let mut list = scroll("presets");
    if let Some(err) = &s.presets.problem {
        list = list.child(label(err, 13., 500., RED).wrap());
    }
    let mut group = None;
    for (i, preset) in s.presets.iter().enumerate() {
        if group != Some(preset.built_in()) {
            group = Some(preset.built_in());
            list = list.child(cap(if preset.built_in() {
                "BUILT-IN"
            } else {
                "SAVED"
            }));
        }
        let name = preset.name.clone();
        let active = preset.matches(ch);
        let is_preview = previewing == Some(name.as_str());
        let confirming_delete = !preset.built_in() && s.remove_preset.as_ref() == Some(&name);
        let mut entry = col()
            .radius(9.)
            .padding(10.)
            .gap(5.)
            .fill(c(if active || is_preview { WINE } else { RAISED }))
            .border(
                1.,
                c(if is_preview {
                    0xf0c574
                } else if active {
                    0x854152
                } else {
                    LINE
                }),
            );
        let head = if confirming_delete {
            let target = name.clone();
            bar()
                .gap(6.)
                .child(fine(format!("Delete {name}?")).grow(1.).wrap())
                .child(button("Cancel", false, |s| s.remove_preset = None))
                .child(
                    button("Delete", true, move |s| {
                        if s.remove_preset.as_ref() != Some(&target) {
                            return;
                        }
                        s.remove_preset = None;
                        match s.presets.remove(&target) {
                            Ok(()) => {
                                s.error.clear();
                                s.sync_preset_preview();
                            }
                            Err(e) => s.error = format!("{e:#}"),
                        }
                    })
                    .key("confirmDeletePreset"),
                )
        } else {
            let mut row_head = bar().gap(6.).child(body(&name).grow(1.).wrap());
            if active {
                row_head = row_head.child(mono("ACTIVE", GREEN));
            } else if is_preview {
                row_head = row_head.child(mono("PREVIEW", 0xf0c574));
            }
            if !preset.built_in() {
                let target = name.clone();
                row_head = row_head.child(
                    button("×", false, move |s| s.remove_preset = Some(target.clone()))
                        .label(format!("Delete {name}"))
                        .key(format!("deletePreset{i}")),
                );
            }
            row_head
        };
        let note = if preset.built_in() {
            preset.description.to_owned()
        } else {
            format!("{} active effects", preset.effects().count())
        };
        entry = entry.child(head).child(fine(note).wrap());
        if !active && !confirming_delete && !is_preview {
            let preview_target = name.clone();
            let apply_target = name.clone();
            let actions = bar()
                .gap(6.)
                .child(
                    button("Preview", false, move |s| {
                        s.start_preset_preview(&preview_target)
                    })
                    .label(format!("Preview {name}"))
                    .key(format!("previewPreset{i}")),
                )
                .child(
                    button("Apply", false, move |s| apply(s, Some(&apply_target)))
                        .label(format!("Apply {name}"))
                        .key(format!("applyPreset{i}")),
                );
            entry = entry.child(actions);
        }
        list = list.child(entry);
    }
    panel.child(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Session, presets::Library, save_pending};
    use std::{fs, path::PathBuf, sync::mpsc, thread, time::Instant};

    struct TempFile(PathBuf);
    impl TempFile {
        fn new(prefix: &str) -> Self {
            Self(std::env::temp_dir().join(format!(
                "faderbird-{prefix}-{:016x}.json",
                getrandom::u64().unwrap()
            )))
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn custom_channel(id: &str, name: &str, outputs: usize) -> Channel {
        let mut ch = Channel::new(
            Device {
                id: id.into(),
                name: name.into(),
            },
            outputs,
        );
        ch.stages.swap(0, 4);
        ch.stages
            .iter_mut()
            .find(|s| s.kind == Fx::Eq)
            .unwrap()
            .values[1] = 3.5;
        ch.stages
            .iter_mut()
            .find(|s| s.kind == Fx::HighPass)
            .unwrap()
            .values[0] = 92.;
        ch
    }

    fn drain_latest(rx: &mpsc::Receiver<Session>) -> Option<Session> {
        let mut latest = None;
        while let Ok(snapshot) = rx.try_recv() {
            latest = Some(snapshot);
        }
        latest
    }

    fn tap(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
    }

    fn fixture_state(presets_path: PathBuf) -> (State, mpsc::Receiver<Session>) {
        let mut s = State::test_state();
        s.presets = Library::open(presets_path);
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.add_bus(Device::virtual_mic());
        s.session.reference = Some(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });

        let mut saved_source = Channel::new(Device::default(), 2);
        saved_source
            .stages
            .iter_mut()
            .find(|fx| fx.kind == Fx::HighPass)
            .unwrap()
            .values[0] = 118.;
        s.presets.save(&saved_source, "Studio", false).unwrap();

        let mut mic_a = custom_channel("mic-a", "Microphone (Desk Mic)", 2);
        // Pre-populate an A/B alternate so we prove preview leaves A/B untouched.
        s.presets.apply(&mut mic_a, Some("Busy room")).unwrap();
        mic_a.stages.swap(0, 4);
        mic_a
            .stages
            .iter_mut()
            .find(|fx| fx.kind == Fx::Eq)
            .unwrap()
            .values[1] = 4.25;
        let echo_slot = mic_a
            .stages
            .iter()
            .position(|fx| fx.kind == Fx::Echo)
            .unwrap();
        let plugin_slot = mic_a
            .stages
            .iter()
            .position(|fx| fx.kind == Fx::Plugin)
            .unwrap();
        mic_a.stages[echo_slot].on = true;
        mic_a.stages[plugin_slot].on = true;
        mic_a.plugin = Some(PathBuf::from("local-insert.vst3"));
        mic_a.controls.insert(3, 0.65);
        mic_a.gain = -5.5;
        mic_a.pan = -0.2;
        mic_a.delay = 24.;
        mic_a.sends = vec![false, true];
        mic_a.send_gain = vec![-2., -7.];

        let mic_b = custom_channel("mic-b", "Microphone (Headset)", 2);
        s.session.inputs.push(mic_a);
        s.session.inputs.push(mic_b);
        s.select(0);
        s.tab = TUNE;
        s.inspector = Inspector::Presets;

        let (tx, rx) = mpsc::channel();
        s.live_sink = Some(tx);
        (s, rx)
    }

    #[test]
    fn rune_consecutive_preview_revert_keep_and_ab() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let presets_file = TempFile::new("presets-flow");
                let session_file = TempFile::new("session-flow");
                let (s, updates) = fixture_state(presets_file.0.clone());
                let original_session = s.session.clone();
                let original_stages = s.session.inputs[0].stages.clone();
                let original_alternate = s.session.inputs[0].alternate.clone();
                let echo_slot = original_stages
                    .iter()
                    .position(|fx| fx.kind == Fx::Echo)
                    .unwrap();
                let plugin_slot = original_stages
                    .iter()
                    .position(|fx| fx.kind == Fx::Plugin)
                    .unwrap();

                let mut rt = rune::Runtime::new(
                    s,
                    super::super::view,
                    (1220., 810.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);

                // Consecutive preview across saved + built-in presets.
                for (key, expected_name) in [
                    ("previewPreset0", "Studio"),
                    ("previewPreset1", "Clear speech"),
                ] {
                    tap(&mut rt, key);
                    assert!(rt.find("presetPreviewCard").is_some());
                    assert!(rt.find("keepPresetPreview").is_some());
                    assert!(rt.find("revertPresetPreview").is_some());

                    let live = drain_latest(&updates).expect("live snapshot for preview");
                    assert!(
                        rt.state
                            .presets
                            .find(expected_name)
                            .unwrap()
                            .matches(&live.inputs[0])
                    );
                    assert!(live.inputs[0].stages[echo_slot] == original_stages[echo_slot]);
                    assert!(live.inputs[0].stages[plugin_slot] == original_stages[plugin_slot]);
                    assert_eq!(live.inputs[0].plugin, original_session.inputs[0].plugin);
                    assert_eq!(live.inputs[0].controls, original_session.inputs[0].controls);
                    assert_eq!(live.inputs[0].gain, original_session.inputs[0].gain);
                    assert_eq!(live.inputs[0].sends, original_session.inputs[0].sends);
                    assert_eq!(
                        live.inputs[0].send_gain,
                        original_session.inputs[0].send_gain
                    );
                    assert!(live.outputs == original_session.outputs);
                    assert_eq!(live.reference, original_session.reference);
                    assert!(live.inputs[1] == original_session.inputs[1]);

                    // Start-of-engine snapshot stays synced with active preview.
                    let started = rt.state.start_session();
                    assert!(started == live);

                    // Committed state, A/B alternate, and autosave stay untouched.
                    assert!(rt.state.session == original_session);
                    assert!(rt.state.session.inputs[0].alternate == original_alternate);
                    assert!(rt.state.save.is_none());
                }

                // Revert restores live audio to original tuning without touching A/B or save.
                tap(&mut rt, "revertPresetPreview");
                assert!(rt.find("presetPreviewCard").is_none());
                let reverted = drain_latest(&updates).expect("live snapshot on revert");
                assert!(reverted == original_session);
                assert!(rt.state.start_session() == original_session);
                assert!(rt.state.session == original_session);
                assert!(rt.state.session.inputs[0].alternate == original_alternate);
                assert!(rt.state.save.is_none());

                // Consecutive preview again, then Keep commits ONLY the kept preset and sets A/B to original.
                tap(&mut rt, "previewPreset0");
                let _ = drain_latest(&updates).expect("preview Studio");
                tap(&mut rt, "previewPreset1");
                let _ = drain_latest(&updates).expect("preview Clear speech");
                tap(&mut rt, "keepPresetPreview");
                assert!(rt.find("presetPreviewCard").is_none());
                assert!(
                    rt.state
                        .presets
                        .find("Clear speech")
                        .unwrap()
                        .matches(&rt.state.session.inputs[0])
                );
                assert!(rt.state.session.inputs[0].stages[echo_slot] == original_stages[echo_slot]);
                assert!(
                    rt.state.session.inputs[0].stages[plugin_slot] == original_stages[plugin_slot]
                );
                assert_eq!(
                    rt.state.session.inputs[0].plugin,
                    original_session.inputs[0].plugin
                );
                assert_eq!(
                    rt.state.session.inputs[0].controls,
                    original_session.inputs[0].controls
                );
                assert_eq!(
                    rt.state.session.inputs[0].sends,
                    original_session.inputs[0].sends
                );
                assert!(rt.state.save.is_some());
                let committed_live = drain_latest(&updates).expect("live snapshot on keep");
                assert!(committed_live == rt.state.session);

                // Persisting after Keep writes the kept preset (without transient A/B).
                save_pending(&mut rt.state.save, || {
                    fs::write(
                        &session_file.0,
                        serde_json::to_vec_pretty(&rt.state.session)?,
                    )?;
                    Ok(())
                })
                .unwrap();
                let saved_text = fs::read_to_string(&session_file.0).unwrap();
                assert!(!saved_text.contains("alternate"));
                let persisted: Session = serde_json::from_str(&saved_text).unwrap();
                assert!(
                    rt.state
                        .presets
                        .find("Clear speech")
                        .unwrap()
                        .matches(&persisted.inputs[0])
                );

                // Swap A/B after Keep returns directly to the original custom tuning, not Studio.
                tap(&mut rt, "swapPreset");
                assert!(rt.state.session.inputs[0].stages == original_stages);
                assert!(drain_latest(&updates).unwrap().inputs[0].stages == original_stages);
                tap(&mut rt, "swapPreset");
                assert!(
                    rt.state
                        .presets
                        .find("Clear speech")
                        .unwrap()
                        .matches(&rt.state.session.inputs[0])
                );
                let _ = drain_latest(&updates);

                // Normal Apply while another preset is previewed cancels preview and commits Apply.
                tap(&mut rt, "previewPreset0");
                let _ = drain_latest(&updates);
                tap(&mut rt, "applyPreset2");
                assert!(rt.find("presetPreviewCard").is_none());
                assert!(
                    rt.state
                        .presets
                        .find("Warm voice")
                        .unwrap()
                        .matches(&rt.state.session.inputs[0])
                );
                assert_eq!(
                    rt.state.presets.alternate(&rt.state.session.inputs[0]),
                    Some("Clear speech")
                );

                rt.state.save = None;
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn rune_navigation_unrelated_edits_and_profile_save_never_overwrite_original() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let presets_file = TempFile::new("presets-nav");
                let session_file = TempFile::new("session-nav");
                let (s, updates) = fixture_state(presets_file.0.clone());
                let original_stages = s.session.inputs[0].stages.clone();
                let original_alternate = s.session.inputs[0].alternate.clone();

                let mut rt = rune::Runtime::new(
                    s,
                    super::super::view,
                    (1220., 810.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);

                // Navigation via Done, Presets toggle, effect row, tab switch, channel switch, Edit.
                let cancel_paths: [&str; 6] = [
                    "closePresets",
                    "openPresets",
                    "stagemic-a|Eq",
                    "nav0",
                    "inputTunemic-b",
                    "inputEditmic-a",
                ];
                for action in cancel_paths {
                    rt.update(|s, _| {
                        s.tab = TUNE;
                        s.select(0);
                        s.inspector = Inspector::Presets;
                    });
                    rt.frame(0.02);
                    let _ = drain_latest(&updates);

                    tap(&mut rt, "previewPreset1");
                    assert!(rt.state.active_preset_preview().is_some());
                    assert!(
                        rt.state
                            .presets
                            .find("Clear speech")
                            .unwrap()
                            .matches(&drain_latest(&updates).unwrap().inputs[0])
                    );

                    tap(&mut rt, action);
                    assert!(
                        rt.state.preset_preview.is_none(),
                        "{action} must cancel preview"
                    );
                    let restored = drain_latest(&updates)
                        .unwrap_or_else(|| panic!("{action} must restore live audio"));
                    assert!(restored.inputs[0].stages == original_stages);
                    assert!(rt.state.session.inputs[0].stages == original_stages);
                    assert!(rt.state.session.inputs[0].alternate == original_alternate);
                    assert!(rt.state.save.is_none());
                }

                // Unrelated edit (Mute) + autosave during preview never overwrites original tuning.
                rt.update(|s, _| {
                    s.tab = TUNE;
                    s.select(0);
                    s.inspector = Inspector::Presets;
                });
                rt.frame(0.02);
                tap(&mut rt, "previewPreset1");
                let _ = drain_latest(&updates);
                tap(&mut rt, "inputMutemic-a");
                assert!(rt.state.session.inputs[0].mute);
                assert!(rt.state.session.inputs[0].stages == original_stages);
                assert!(rt.state.save.is_some());
                let muted_live = drain_latest(&updates).unwrap();
                assert!(muted_live.inputs[0].mute);
                assert!(
                    rt.state
                        .presets
                        .find("Clear speech")
                        .unwrap()
                        .matches(&muted_live.inputs[0])
                );
                save_pending(&mut rt.state.save, || {
                    fs::write(
                        &session_file.0,
                        serde_json::to_vec_pretty(&rt.state.session)?,
                    )?;
                    Ok(())
                })
                .unwrap();
                let persisted: Session =
                    serde_json::from_slice(&fs::read(&session_file.0).unwrap()).unwrap();
                assert!(persisted.inputs[0].mute);
                assert!(persisted.inputs[0].stages == original_stages);

                // Saving a preset during preview captures original custom tuning, not the preview.
                tap(&mut rt, "presetName");
                rt.key(rune::Key::Text("Original backup".into()).into());
                rt.frame(0.02);
                tap(&mut rt, "savePreset");
                let reloaded = Library::open(presets_file.0.clone());
                assert!(
                    reloaded
                        .find("Original backup")
                        .unwrap()
                        .matches(&rt.state.session.inputs[0])
                );
                assert!(rt.state.session.inputs[0].stages == original_stages);

                // Deleting the currently previewed saved preset cancels preview cleanly.
                tap(&mut rt, "previewPreset1"); // index 0 is now "Original backup", index 1 is "Studio"
                assert_eq!(
                    rt.state.active_preset_preview().map(|p| p.preset.as_str()),
                    Some("Studio")
                );
                let _ = drain_latest(&updates);
                tap(&mut rt, "deletePreset1");
                tap(&mut rt, "confirmDeletePreset");
                assert!(rt.state.preset_preview.is_none());
                assert!(drain_latest(&updates).unwrap().inputs[0].stages == original_stages);

                // Closing while previewing never persists the transient preview.
                tap(&mut rt, "previewPreset1"); // "Clear speech"
                let _ = drain_latest(&updates);
                rt.state.save = Some(Instant::now());
                rt.state.preset_preview = None;
                save_pending(&mut rt.state.save, || {
                    fs::write(
                        &session_file.0,
                        serde_json::to_vec_pretty(&rt.state.session)?,
                    )?;
                    Ok(())
                })
                .unwrap();
                let on_close: Session =
                    serde_json::from_slice(&fs::read(&session_file.0).unwrap()).unwrap();
                assert!(on_close.inputs[0].stages == original_stages);
                rt.state.save = None;
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn hiding_to_tray_restores_the_committed_mix() {
        let file = TempFile::new("presets-tray");
        let (mut s, updates) = fixture_state(file.0.clone());
        let original = s.session.inputs[0].stages.clone();
        s.start_preset_preview("Studio");
        assert!(drain_latest(&updates).unwrap().inputs[0].stages != original);
        s.on_tray_hide();
        assert!(s.preset_preview.is_none());
        assert!(drain_latest(&updates).unwrap().inputs[0].stages == original);
        assert!(s.session.inputs[0].stages == original);
    }

    #[test]
    fn preview_revalidates_source_identity_and_cancels_on_concurrent_changes() {
        let presets_file = TempFile::new("presets-concurrent");
        let (mut s, updates) = fixture_state(presets_file.0.clone());
        let original_stages = s.session.inputs[0].stages.clone();
        let mic_b_stages = s.session.inputs[1].stages.clone();

        // Concurrent library replace (e.g. MCP save_preset replace=true) cancels on poll.
        s.start_preset_preview("Studio");
        assert!(
            s.presets
                .find("Studio")
                .unwrap()
                .matches(&drain_latest(&updates).unwrap().inputs[0])
        );
        let mut updated_studio = Channel::new(Device::default(), 2);
        updated_studio
            .stages
            .iter_mut()
            .find(|fx| fx.kind == Fx::HighPass)
            .unwrap()
            .values[0] = 140.;
        s.presets.save(&updated_studio, "Studio", true).unwrap();
        assert!(s.active_preset_preview().is_none());
        assert!(s.poll(0., &mut rune::Tx::default()));
        assert!(s.preset_preview.is_none());
        assert!(drain_latest(&updates).unwrap().inputs[0].stages == original_stages);

        // Concurrent library delete (e.g. MCP delete_preset) cancels on poll and restores audio.
        s.start_preset_preview("Studio");
        let _ = drain_latest(&updates);
        s.presets.remove("Studio").unwrap();
        assert!(s.active_preset_preview().is_none());
        assert!(s.poll(0., &mut rune::Tx::default()));
        assert!(s.preset_preview.is_none());
        assert!(drain_latest(&updates).unwrap().inputs[0].stages == original_stages);

        // Concurrent stage reorder (e.g. MCP move_effect) cancels preview and sends committed order.
        s.start_preset_preview("Clear speech");
        let _ = drain_latest(&updates);
        s.session.inputs[0].stages.swap(2, 3);
        let reordered = s.session.inputs[0].stages.clone();
        s.changed();
        s.save = None;
        assert!(s.preset_preview.is_none());
        assert!(drain_latest(&updates).unwrap().inputs[0].stages == reordered);

        // Concurrent stage edit (e.g. MCP set_effect) cancels preview and sends committed edit.
        s.start_preset_preview("Clear speech");
        let _ = drain_latest(&updates);
        s.session.inputs[0]
            .stages
            .iter_mut()
            .find(|fx| fx.kind == Fx::Gate)
            .unwrap()
            .values[0] = -31.;
        s.changed();
        s.save = None;
        assert!(s.preset_preview.is_none());
        let after_effect = drain_latest(&updates).unwrap();
        assert_eq!(
            after_effect.inputs[0]
                .stages
                .iter()
                .find(|fx| fx.kind == Fx::Gate)
                .unwrap()
                .values[0],
            -31.
        );

        // Concurrent preset apply/swap (e.g. MCP apply_preset / swap_preset) cancels preview and preserves A/B.
        let before_mcp_apply = s.session.inputs[0].stages.clone();
        s.start_preset_preview("Warm voice");
        let _ = drain_latest(&updates);
        s.presets
            .apply(&mut s.session.inputs[0], Some("Busy room"))
            .unwrap();
        s.changed();
        s.save = None;
        assert!(s.preset_preview.is_none());
        let after_mcp_apply = drain_latest(&updates).unwrap();
        assert!(
            s.presets
                .find("Busy room")
                .unwrap()
                .matches(&after_mcp_apply.inputs[0])
        );
        s.presets.apply(&mut s.session.inputs[0], None).unwrap();
        s.changed();
        s.save = None;
        assert!(s.session.inputs[0].stages == before_mcp_apply);
        let _ = drain_latest(&updates);

        // Concurrent source removal shifting mic-b into index 0 never overlays mic-a's preview onto mic-b.
        s.start_preset_preview("Warm voice");
        let _ = drain_latest(&updates);
        s.session.inputs.remove(0);
        s.update_live();
        assert!(s.preset_preview.is_none());
        let shifted = drain_latest(&updates).unwrap();
        assert_eq!(shifted.inputs[0].source.id, "mic-b");
        assert!(shifted.inputs[0].stages == mic_b_stages);
        assert!(s.start_session().inputs[0].stages == mic_b_stages);
        s.save = None;
    }
}
