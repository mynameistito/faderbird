use super::*;

#[test]
fn preset_actions_apply_committed_tuning_ends_audition_once_without_saving() -> Result<()> {
    let mut s = diagnostic_state();
    let apply = json!({"input":"mic","name":"Clear speech"});
    call_tool(&mut s, "apply_preset", apply.clone())?;
    let committed = s.session.clone();
    assert!(s.save.take().is_some());
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    call_tool(
        &mut s,
        "preview_preset",
        json!({"input":"mic","name":"Warm voice"}),
    )?;
    assert_eq!(updates.try_recv()?.audition, Some(0));
    s.history[0].after = 0.4;
    s.error = "Existing error".into();
    let chain = call_tool(&mut s, "apply_preset", apply.clone())?;
    assert_eq!(chain["preset"], "Clear speech");
    assert!(s.preset_preview.is_none());
    assert_eq!(s.history[0].after, 0.);
    assert_eq!(s.error, "Existing error");
    assert!(updates.try_recv()? == committed);
    assert!(updates.try_recv().is_err());
    assert!(s.session == committed && s.save.is_none());

    call_tool(&mut s, "apply_preset", apply)?;
    assert!(updates.try_recv().is_err());
    assert!(s.session == committed && s.save.is_none());
    Ok(())
}

#[test]
fn preset_actions_apply_only_ends_matching_validated_auditions() -> Result<()> {
    let mut s = send_fixture();
    let other = json!({"input":s.session.inputs[1].source.id,"name":"Clear speech"});
    let apply = json!({"input":"mic","name":"Clear speech"});
    call_tool(&mut s, "apply_preset", apply.clone())?;
    s.save = None;
    call_tool(
        &mut s,
        "preview_preset",
        json!({"input":"mic","name":"Warm voice"}),
    )?;
    let preview = s.active_preset_preview().unwrap().clone();
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);

    call_tool(&mut s, "apply_preset", other.clone())?;
    assert_eq!(updates.try_recv()?.audition, Some(0));
    assert!(s.save.take().is_some());
    call_tool(&mut s, "apply_preset", other)?;
    assert!(s.active_preset_preview() == Some(&preview));
    assert!(updates.try_recv().is_err() && s.save.is_none());

    let echo = s.session.inputs[1]
        .stages
        .iter()
        .position(|stage| stage.kind == Fx::Echo)
        .unwrap();
    s.session.inputs[1].stages[echo].on = true;
    let error = call_tool(&mut s, "apply_preset", apply).unwrap_err();
    assert!(error.to_string().contains("echo reference"));
    assert!(s.active_preset_preview() == Some(&preview));
    assert!(updates.try_recv().is_err() && s.save.is_none());
    s.session.inputs[1].stages[echo].on = false;

    call_tool(
        &mut s,
        "apply_preset",
        json!({"input":"mic","name":"Busy room"}),
    )?;
    assert!(s.preset_preview.is_none());
    assert!(updates.try_recv()? == s.session);
    assert!(updates.try_recv().is_err() && s.save.is_some());
    Ok(())
}

fn press_action(rt: &mut rune::Runtime<State>, key: &str) -> (f32, f32) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
    rt.pointer_down(x, y);
    (x, y)
}

fn release_action(rt: &mut rune::Runtime<State>, (x, y): (f32, f32), redraw: bool) {
    if redraw {
        rt.frame(0.02);
    }
    rt.pointer_up(x, y);
    rt.frame(0.02);
}

fn replace_during_confirmation(
    rt: &mut rune::Runtime<State>,
    key: &str,
    replace: impl FnOnce(&mut State),
) {
    // Deliver the press from the old frame after MCP has replaced its target.
    let point = press_action(rt, key);
    rt.update(|s, _| {
        s.error = "Existing error".into();
        replace(s);
    });
    release_action(rt, point, false);
    assert!(rt.find(key).is_none());
    assert_eq!(rt.state.error, "Existing error");
}

fn preset_action_state() -> State {
    let mut s = diagnostic_state();
    s.session.inputs.push(Channel::new(
        Device {
            id: "second".into(),
            name: "Headset".into(),
        },
        1,
    ));
    s.set_tab(ui::TUNE);
    s.set_inspector(crate::Inspector::Presets);
    s
}

fn audition(s: &mut State, input: &str, name: &str) {
    let args = json!({"input":input,"name":name});
    let next = call_tool(s, "preview_preset", args.clone()).unwrap();
    assert_eq!(next["preset_preview"], args);
}

fn apply_preset(s: &mut State, input: &str, name: &str) {
    call_tool(s, "apply_preset", json!({"input":input,"name":name})).unwrap();
}

fn save_preset(s: &mut State, input: &str, name: &str, replace: bool) -> Result<Value> {
    call_tool(
        s,
        "save_preset",
        json!({"input":input,"name":name,"replace":replace}),
    )
}

fn check_stale_action(
    rt: &mut rune::Runtime<State>,
    key: &str,
    redraw: bool,
    edit: impl FnOnce(&mut State),
) {
    let point = press_action(rt, key);
    rt.update(|s, _| {
        edit(s);
        s.error = "Existing error".into();
    });
    let session = rt.state.session.clone();
    let preview = rt.state.active_preset_preview().cloned();
    let draft = rt.state.preset_name.text.clone();
    let deadline = rt.state.save.expect("pending autosave");
    // Count only publications caused by releasing the old button.
    let (tx, updates) = std::sync::mpsc::channel();
    rt.state.live_sink = Some(tx);
    release_action(rt, point, redraw);
    assert!(
        rt.state.session == session,
        "{key} changed the mix (redraw={redraw})"
    );
    assert!(rt.state.active_preset_preview() == preview.as_ref());
    assert_eq!(rt.state.preset_name.text, draft);
    assert_eq!(rt.state.save, Some(deadline));
    assert_eq!(rt.state.error, "Existing error");
    assert!(updates.try_recv().is_err());
    rt.state.live_sink = None;
    assert_eq!(
        rt.elements()
            .iter()
            .filter(|el| el.key.as_deref() == Some(key))
            .count(),
        1,
        "{key} should leave one current button"
    );
}

#[test]
fn preset_actions_keep_and_revert_only_finish_the_displayed_audition() -> Result<()> {
    run_confirmation_test(|| {
        for key in ["keepPresetPreview", "revertPresetPreview"] {
            for (input, name) in [
                ("second", "Clear speech"),
                ("mic", "Warm voice"),
                ("mic", "Clear speech"),
            ] {
                for redraw in [false, true] {
                    let mut s = preset_action_state();
                    call_tool(&mut s, "set_input", json!({"input":"mic","gain_db":-3}))?;
                    audition(&mut s, "mic", "Clear speech");
                    let mut rt = action_runtime(s);
                    check_stale_action(&mut rt, key, redraw, |s| {
                        if input == "mic" && name == "Clear speech" {
                            // A new audition can even return to the same name and source.
                            audition(s, "mic", "Busy room");
                        }
                        audition(s, input, name);
                    });
                    let mut expected = rt.state.session.clone();
                    if key == "keepPresetPreview" {
                        rt.state
                            .presets
                            .apply(&mut expected.inputs[rt.state.selected], Some(name))?;
                    }
                    rt.click(key);
                    assert!(rt.state.preset_preview.is_none());
                    assert!(rt.state.session == expected);
                }
            }
        }
        Ok(())
    })
}

#[test]
fn preset_actions_revert_cannot_cancel_a_replaced_sound_on_the_same_mic() -> Result<()> {
    run_confirmation_test(|| {
        for redraw in [false, true] {
            let dir = tempfile::tempdir()?;
            let mut s = preset_action_state();
            s.presets = crate::presets::Library::open(dir.path().join("presets.json"));
            apply_preset(&mut s, "second", "Warm voice");
            save_preset(&mut s, "second", "Desk", false)?;
            audition(&mut s, "mic", "Desk");
            let mut rt = action_runtime(s);
            check_stale_action(&mut rt, "revertPresetPreview", redraw, |s| {
                apply_preset(s, "second", "Busy room");
                save_preset(s, "second", "Desk", true).unwrap();
                audition(s, "mic", "Desk");
            });

            let point = press_action(&mut rt, "revertPresetPreview");
            rt.update(|s, _| {
                s.presets.problem = Some("Read only".into());
                assert!(save_preset(s, "second", "Desk", true).is_err());
                s.presets.problem = None;
                save_preset(s, "second", "Other", false).unwrap();
            });
            release_action(&mut rt, point, redraw);
            assert!(rt.state.preset_preview.is_none());
        }
        Ok(())
    })
}

#[test]
fn preset_actions_replace_only_overwrites_the_displayed_save() -> Result<()> {
    run_confirmation_test(|| {
        for redraw in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("presets.json");
            let mut s = preset_action_state();
            s.presets = crate::presets::Library::open(path.clone());
            save_preset(&mut s, "second", "Écho", false)?;
            s.presets = crate::presets::Library::open(path.clone());
            apply_preset(&mut s, "mic", "Warm voice");
            apply_preset(&mut s, "second", "Busy room");
            let mut rt = action_runtime(s);
            rt.click("presetName");
            for part in ["  é", "CHO  "] {
                rt.key(rune::Key::Text(part.into()).into());
                rt.frame(0.02);
            }
            assert!(rt.find_by_role("button", "Replace").is_ok());
            check_stale_action(&mut rt, "savePreset", redraw, |s| {
                save_preset(s, "second", "Écho", true).unwrap();
            });
            assert!(!fs::read_to_string(&path)?.contains("\"revision\""));
            let saved = crate::presets::Library::open(path.clone());
            assert!(
                saved
                    .find("Écho")
                    .unwrap()
                    .matches(&rt.state.session.inputs[1])
            );
            assert_eq!(rt.state.preset_name.text, "  éCHO  ");

            // A new Replace can still commit across unrelated and failed writes.
            let point = press_action(&mut rt, "savePreset");
            rt.update(|s, _| {
                assert!(save_preset(s, "second", "Écho", false).is_err());
                s.presets.problem = Some("Read only".into());
                assert!(save_preset(s, "second", "Écho", true).is_err());
                s.presets.problem = None;
                save_preset(s, "second", "Other", false).unwrap();
                apply_preset(s, "second", "Clear speech");
                save_preset(s, "second", "Other", true).unwrap();
                call_tool(s, "set_input", json!({"input":"mic","gain_db":-6})).unwrap();
            });
            release_action(&mut rt, point, redraw);
            let saved = crate::presets::Library::open(path);
            assert!(
                saved
                    .find("Écho")
                    .unwrap()
                    .matches(&rt.state.session.inputs[0])
            );
            assert!(rt.state.preset_name.text.is_empty());
            assert!(rt.state.error.is_empty());
        }
        Ok(())
    })
}

#[test]
fn preset_actions_replace_rechecks_the_draft_and_source() -> Result<()> {
    run_confirmation_test(|| {
        for redraw in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("presets.json");
            let mut s = preset_action_state();
            s.presets = crate::presets::Library::open(path.clone());
            save_preset(&mut s, "mic", "Desk", false)?;
            let original = s.session.inputs[0].clone();
            apply_preset(&mut s, "mic", "Warm voice");
            apply_preset(&mut s, "second", "Busy room");
            audition(&mut s, "mic", "Clear speech");
            s.preset_name = TextEdit::new("Desk");
            let mut rt = action_runtime(s);

            check_stale_action(&mut rt, "savePreset", redraw, |s| {
                s.preset_name = TextEdit::new("DESK");
            });
            check_stale_action(&mut rt, "savePreset", redraw, |s| {
                audition(s, "second", "Clear speech");
                s.preset_name = TextEdit::new("DESK");
            });
            check_stale_action(&mut rt, "savePreset", redraw, |s| {
                apply_preset(s, "second", "Warm voice");
            });
            let saved = crate::presets::Library::open(path);
            assert!(saved.find("Desk").unwrap().matches(&original));
        }
        Ok(())
    })
}

#[test]
fn preset_actions_recall_only_loads_the_reviewed_profile() -> Result<()> {
    run_confirmation_test(|| {
        for (redraw, replacement) in [(false, "Desk"), (true, "Desk"), (true, "  dESK  ")] {
            let dir = tempfile::tempdir()?;
            let mut s = diagnostic_state();
            s.profiles = crate::profiles::Library::open(dir.path().join("profiles.json"));
            let save = |s: &mut State, name: &str, replace: bool| {
                call_tool(s, "save_profile", json!({"name":name,"replace":replace}))
            };
            save(&mut s, "Desk", false)?;
            s.session.inputs[0].gain = -6.;
            s.open_profiles();
            let mut rt = action_runtime(s);
            rt.click("selectProfile0");
            check_stale_action(&mut rt, "confirmRecallProfile", redraw, |s| {
                assert_eq!(save(s, replacement, true).unwrap()["replaced"], true);
                // The working mix has diverged from both saved versions.
                call_tool(s, "set_input", json!({"input":"mic","gain_db":-12})).unwrap();
            });
            assert_eq!(rt.state.tab, ui::PROFILES);
            assert!(rt.find("profileReviewPanel").is_some());
            assert!(rt.elements().iter().any(|el| {
                el.text
                    .as_deref()
                    .is_some_and(|line| line.starts_with("Gain -6 dB"))
            }));

            if !redraw {
                rt.click("closeProfileReview");
                rt.click("selectProfile0");
            }
            let point = press_action(&mut rt, "confirmRecallProfile");
            rt.update(|s, _| {
                assert!(save(s, "Desk", false).is_err());
                s.profiles.problem = Some("Read only".into());
                assert!(save(s, "Desk", true).is_err());
                s.profiles.problem = None;
                save(s, "Other", false).unwrap();
                save(s, "Other", true).unwrap();
                call_tool(s, "delete_profile", json!({"name":"Other","confirm":true})).unwrap();
            });
            release_action(&mut rt, point, redraw);
            assert_eq!(rt.state.tab, 0);
            assert_eq!(rt.state.session.inputs[0].gain, -6.);
            assert!(rt.state.error.is_empty());
        }
        Ok(())
    })
}

#[test]
fn preset_actions_confirm_preset_delete_survives_only_unrelated_or_failed_saves() -> Result<()> {
    run_confirmation_test(|| {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.json");
        let mut s = diagnostic_state();
        s.presets = crate::presets::Library::open(path.clone());
        let save = |s: &mut State, name: &str, replace: bool| {
            call_tool(
                s,
                "save_preset",
                json!({"input":"mic","name":name,"replace":replace}),
            )
        };
        save(&mut s, "Other", false)?;
        save(&mut s, "Écho", false)?;
        let original = s.session.inputs[0].clone();
        s.presets
            .apply(&mut s.session.inputs[0], Some("Busy room"))?;
        s.set_tab(ui::TUNE);
        s.set_inspector(crate::Inspector::Presets);
        let mut rt = rune::Runtime::new(s, ui::view, (1220., 810.), rune::Env::new(true, 1.));
        rt.click("deletePreset0");

        assert!(save(&mut rt.state, "  éCHO  ", false).is_err());
        rt.state.presets.problem = Some("Read only".into());
        assert!(save(&mut rt.state, "Écho", true).is_err());
        rt.state.presets.problem = None;
        save(&mut rt.state, "Other", true)?;
        assert_eq!(rt.state.remove_preset.as_deref(), Some("Écho"));
        let saved = crate::presets::Library::open(path.clone());
        assert!(saved.find("Écho").unwrap().matches(&original));
        assert!(
            saved
                .find("Other")
                .unwrap()
                .matches(&rt.state.session.inputs[0])
        );

        replace_during_confirmation(&mut rt, "confirmDeletePreset", |s| {
            save(s, "  éCHO  ", true).unwrap();
            assert!(s.remove_preset.is_none());
        });
        let saved = crate::presets::Library::open(path);
        let replaced = saved.find("Écho").unwrap();
        assert_eq!(replaced.name, "éCHO");
        assert!(replaced.matches(&rt.state.session.inputs[0]));
        Ok(())
    })
}

#[test]
fn preset_actions_confirm_profile_delete_and_overwrite_recheck_the_saved_target() -> Result<()> {
    run_confirmation_test(|| {
        for (key, replacement) in [
            ("confirmDeleteProfile", "Écho"),
            ("confirmDeleteProfile", "  éCHO  "),
            ("confirmOverwriteProfile", "Écho"),
            ("confirmOverwriteProfile", "  éCHO  "),
        ] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("profiles.json");
            let mut s = diagnostic_state();
            s.profiles = crate::profiles::Library::open(path.clone());
            let save = |s: &mut State, name: &str, replace: bool| {
                call_tool(s, "save_profile", json!({"name":name,"replace":replace}))
            };
            save(&mut s, "Other", false)?;
            save(&mut s, "Écho", false)?;
            let original = s.session.clone();
            s.session.inputs[0].gain = -6.;
            s.open_profiles();
            let mut rt = rune::Runtime::new(s, ui::view, (1220., 810.), rune::Env::new(true, 1.));
            rt.click("selectProfile0");
            if key == "confirmDeleteProfile" {
                rt.click("deleteProfile0");
            } else {
                rt.click("profileName");
                rt.key(rune::Key::Text("écho".into()).into());
                rt.frame(0.02);
                rt.click("saveProfile");
            }
            assert!(rt.find(key).is_some());
            rt.update(|s, _| {
                assert!(save(s, "  éCHO  ", false).is_err());
                s.profiles.problem = Some("Read only".into());
                assert!(save(s, "Écho", true).is_err());
                s.profiles.problem = None;
                save(s, "Other", true).unwrap();
            });
            rt.frame(0.02);
            let saved = crate::profiles::Library::open(path.clone());
            assert!(crate::profiles::matches_session(&original)(
                saved.find("Écho").unwrap()
            ));
            assert!(crate::profiles::matches_session(&rt.state.session)(
                saved.find("Other").unwrap()
            ));

            replace_during_confirmation(&mut rt, key, |s| {
                let result = save(s, replacement, true).unwrap();
                assert_eq!(result["replaced"], true);
                // A stale overwrite would persist this later mix.
                s.session.inputs[0].gain = -12.;
            });
            assert!(rt.find("profileReviewPanel").is_some());
            let saved = crate::profiles::Library::open(path);
            let replaced = saved.find("Écho").unwrap();
            assert_eq!(replaced.name, replacement.trim());
            assert_eq!(replaced.session.inputs[0].gain, -6.);
        }
        Ok(())
    })
}
