use super::*;
use crate::{Channel, Device, Fx, ui};
use serde_json::json;
use std::time::Duration;

fn call_tool(s: &mut State, name: &str, args: Value) -> Result<Value> {
    let (tx, rx) = oneshot::channel();
    tools::Tool::parse(name, args)?.dispatch(s, tx);
    rx.blocking_recv()?
}

fn live_reports(s: &mut State) -> std::sync::mpsc::Sender<Result<crate::audio::Meters>> {
    let (reports, rx) = std::sync::mpsc::channel();
    let mut engine = crate::audio::test_engine_for(&s.session);
    engine.report = rx;
    s.engine = Some(engine);
    reports
}

#[test]
fn pending_capture_reports_precede_diagnostic_and_edit_responses() -> Result<()> {
    let mut s = diagnostic_state();
    s.session.inputs[0].fallback = Some(Device {
        id: "backup".into(),
        name: "Headset".into(),
    });
    let reports = live_reports(&mut s);
    let mut primary = crate::audio::Meters::for_session(&s.session);
    primary.frames = 480;
    let mut backup = primary.clone();
    backup.inputs[0].backup = true;
    for (name, args) in [
        ("get_status", json!({})),
        ("check_signal", json!({"input":"mic"})),
        ("set_output", json!({"output":"phones", "gain_db":-6})),
        ("set_input", json!({"input":"mic", "mute":true})),
        (
            "set_send",
            json!({"input":"mic", "output":"phones", "enabled":false}),
        ),
    ] {
        s.meters = primary.clone();
        reports.send(Ok(backup.clone()))?;
        let response = call_tool(&mut s, name, args)?;
        let result = if name == "check_signal" {
            &response
        } else {
            &response["inputs"][0]
        };
        assert_eq!(result["active_source"]["id"], "backup", "{name}");
        assert_eq!(result["using_fallback"], true, "{name}");
    }
    Ok(())
}

fn diagnostic_state() -> State {
    let mut s = State::test_state();
    let mic = Device {
        id: "mic".into(),
        name: "Studio".into(),
    };
    s.devices.inputs.push(mic.clone());
    s.session.add_bus(Device {
        id: "phones".into(),
        name: "Headphones".into(),
    });
    let mut channel = Channel::new(mic, 1);
    channel.sends[0] = true;
    s.session.inputs.push(channel);
    s
}

fn reports(s: &mut State) -> Result<Value> {
    let status = call_tool(s, "get_status", json!({}))?;
    let signal = call_tool(s, "check_signal", json!({"input":"mic"}))?;
    for key in ["running", "stopping", "microphone", "autosave"] {
        assert_eq!(status[key], signal[key], "{key}");
    }
    for key in ["why_silent", "first_quiet_effect"] {
        assert_eq!(status["inputs"][0][key], signal[key], "{key}");
    }
    if let Some(j) = s.session.main_output() {
        assert_eq!(signal["routes"][j]["why_silent"], signal["why_silent"]);
    }
    Ok(signal)
}

#[test]
fn reports_distinguish_stopping_standby_and_offline_inputs() -> Result<()> {
    let mut s = diagnostic_state();
    let (release, wait) = std::sync::mpsc::channel();
    s.retiring = Some(std::thread::spawn(move || {
        let _ = wait.recv();
    }));
    let closing = reports(&mut s)?;
    assert_eq!(closing["running"], false);
    assert_eq!(closing["stopping"], true);
    assert_eq!(closing["routes"][0]["status"], "Stopping");
    assert_eq!(closing["why_silent"]["status"], "Stopping");
    assert!(!closing["notes"].to_string().contains("Start the mix"));
    release.send(())?;
    s.retiring.take().unwrap().join().unwrap();
    let standby = reports(&mut s)?;
    assert_eq!(standby["running"], false);
    assert_eq!(standby["stopping"], false);
    assert_eq!(standby["microphone"]["configured"], false);
    assert_eq!(standby["why_silent"]["status"], "Standby");
    s.devices.inputs.clear();
    let missing = reports(&mut s)?;
    assert_eq!(missing["why_silent"]["status"], "Standby · Offline");
    assert!(
        missing["why_silent"]["summary"]
            .as_str()
            .unwrap()
            .contains("Reconnect")
    );

    let _reports = live_reports(&mut s);
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.frames = 480;
    s.meters.inputs[0].offline = true;
    let offline = reports(&mut s)?;
    assert_eq!(offline["running"], true);
    assert_eq!(offline["why_silent"]["status"], "Input offline");
    assert!(
        offline["why_silent"]["summary"]
            .as_str()
            .unwrap()
            .contains("Reconnect")
    );
    assert!(offline["first_quiet_effect"].is_null());
    Ok(())
}

#[test]
fn reports_follow_effect_order_and_avoid_stale_meter_diagnoses() -> Result<()> {
    let mut s = diagnostic_state();
    s.session.add_bus(Device {
        id: "monitor".into(),
        name: "Monitor".into(),
    });
    let ch = &mut s.session.inputs[0];
    for stage in &mut ch.stages {
        stage.on = matches!(stage.kind, Fx::Compress | Fx::Eq);
    }
    ch.stages.reverse();
    let _reports = live_reports(&mut s);
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.frames = 480;
    let meter = &mut s.meters.inputs[0];
    meter.audible = true;
    meter.raw = 0.3;
    for kind in [Fx::Limit, Fx::Eq, Fx::Compress] {
        meter.levels[kind as usize].before = 0.2;
    }
    let quiet = reports(&mut s)?;
    assert_eq!(quiet["first_quiet_effect"], "Compress");
    assert_eq!(quiet["why_silent"]["action"], "Tune Compressor");
    assert_eq!(quiet["why_silent"]["output"], "phones");
    assert!(
        quiet["why_silent"]["summary"]
            .as_str()
            .unwrap()
            .contains("Compressor")
    );
    assert_eq!(quiet["routes"][1]["why_silent"]["status"], "Send off");
    assert_eq!(quiet["routes"][1]["why_silent"]["output"], "monitor");
    s.session.inputs[0].source.name = "New input".into();
    let stale = reports(&mut s)?;
    assert!(stale["first_quiet_effect"].is_null());
    assert_eq!(stale["why_silent"]["status"], "Updating meters");
    assert_eq!(stale["routes"][0]["passing"], false);
    assert_eq!(stale["routes"][0]["status"], "Updating meters");
    assert!(!stale["notes"].to_string().contains("gain"));
    s.engine = None;
    s.session.remove_bus(1);
    s.session.remove_bus(0);
    let no_output = reports(&mut s)?;
    assert_eq!(no_output["why_silent"]["status"], "No output");
    assert!(no_output["why_silent"]["output"].is_null());
    Ok(())
}

#[test]
fn quiet_diagnoses_follow_the_first_effect_and_only_the_previewed_channel() -> Result<()> {
    let mut s = diagnostic_state();
    let mut other = s.session.inputs[0].clone();
    other.source.id = "other".into();
    other.stages.sort_by_key(|stage| stage.kind != Fx::Expand);
    other.stages[0].on = true;
    s.session.inputs.push(other);
    let _reports = live_reports(&mut s);
    let quiet = |session: &crate::Session| {
        let mut meters = crate::audio::Meters::for_session(session);
        meters.frames = 480;
        for meter in &mut meters.inputs {
            meter.audible = true;
            meter.raw = 0.00056;
        }
        meters.inputs[1].levels[Fx::Expand as usize].before = 0.00056;
        meters
    };
    s.meters = quiet(&s.session);
    s.set_tab(ui::TUNE);
    s.set_inspector(crate::Inspector::Presets);
    s.start_preset_preview("Busy room");
    let preview = s.live_session(false);
    assert_eq!(preview.audition, Some(0));
    assert!(!preview.inputs[0].active(Fx::Gate));
    assert_eq!(reports(&mut s)?["why_silent"]["status"], "Updating meters");
    s.meters = quiet(&preview);
    let current = reports(&mut s)?;
    assert_eq!(current["why_silent"]["status"], "Preview quiet");
    assert!(current["why_silent"]["action"].is_null());
    assert!(!current["notes"].to_string().contains("Gate closed"));
    let other = call_tool(&mut s, "check_signal", json!({"input":"other"}))?;
    assert_eq!(other["first_quiet_effect"], "Expand");
    assert_eq!(other["why_silent"]["action"], "Tune Expander");
    assert!(!other["notes"].to_string().contains("Gate closed"));
    s.cancel_preset_preview();
    assert_eq!(reports(&mut s)?["why_silent"]["status"], "Updating meters");
    s.meters = quiet(&s.session);
    assert_eq!(reports(&mut s)?["why_silent"]["status"], "Gate closed");
    Ok(())
}

#[test]
fn reports_expose_autosave_health_without_local_errors_or_confirmations() -> Result<()> {
    use crate::session_store::SessionStore;
    let mut s = diagnostic_state();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("local-only-session");
    s.session_store = SessionStore::open(path.clone()).0;
    assert_eq!(reports(&mut s)?["autosave"]["state"], "idle");
    s.schedule_save();
    let pending = reports(&mut s)?;
    assert_eq!(pending["autosave"]["state"], "pending");
    assert_eq!(pending["autosave"]["pending"], true);
    std::fs::create_dir(&path)?;
    s.retry_session_save();
    assert!(s.session_save_warning().is_some());
    let retrying = reports(&mut s)?;
    assert_eq!(retrying["autosave"]["state"], "retrying");
    assert_eq!(retrying["autosave"]["pending"], true);
    assert!(!retrying.to_string().contains("local-only-session"));
    std::fs::remove_dir(&path)?;
    s.retry_session_save();
    assert_eq!(reports(&mut s)?["autosave"]["state"], "idle");

    std::fs::remove_file(&path)?;
    std::fs::create_dir(&path)?;
    s.session_store = SessionStore::open(path).0;
    s.session_store.confirm_replace = true;
    assert!(
        s.session_store
            .load_error()
            .unwrap()
            .contains("local-only-session")
    );
    let paused = reports(&mut s)?;
    assert_eq!(paused["autosave"]["state"], "paused");
    assert_eq!(paused["autosave"]["pending"], false);
    assert!(!paused.to_string().contains("local-only-session"));
    assert!(!paused.to_string().contains("confirm_replace"));
    assert!(s.session_store.confirm_replace);
    Ok(())
}

fn send_fixture() -> State {
    let mut s = State::test_state();
    s.session.add_bus(Device::virtual_mic());
    s.session.add_bus(Device {
        id: "phones".into(),
        name: "Headphones".into(),
    });
    s.session.outputs[1].mute = true;
    let player = crate::audio::test_player_id();
    for id in ["mic", player.as_str()] {
        let mut ch = Channel::new(
            Device {
                id: id.into(),
                name: "Audio".into(),
            },
            2,
        );
        ch.solo = id == "mic";
        ch.mute = !ch.solo;
        ch.gain = -3.;
        ch.send_gain = vec![-5.5, -12.25];
        s.session.inputs.push(ch);
    }
    s
}

#[test]
fn dry_insert_meter_is_identified_on_all_level_reports() -> Result<()> {
    let mut s = send_fixture();
    let reports = live_reports(&mut s);
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.frames = 480;
    s.selected = 0;
    s.fx = crate::Fx::Plugin;
    for dry in [true, false] {
        for level in &mut s.history {
            level.after = 0.4;
        }
        let mut report = s.meters.clone();
        report.inputs[0].plugin_meter_dry = dry;
        reports.send(Ok(report))?;
        assert!(s.drain_reports());
        assert!(s.history.iter().all(|level| level.after == 0.));
        let status = call_tool(&mut s, "get_status", json!({}))?;
        assert_eq!(status["inputs"][0]["plugin_meter_dry"], dry);
        for tool in ["check_signal", "get_chain"] {
            let report = call_tool(&mut s, tool, json!({"input":"mic"}))?;
            assert_eq!(report["plugin_meter_dry"], dry, "{tool}");
        }
    }
    Ok(())
}

#[test]
fn send_batch_updates_once_and_preserves_the_live_session() -> Result<()> {
    let mut s = send_fixture();
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    let before = call_tool(&mut s, "get_status", json!({}))?;
    assert_eq!(before["inputs"][0]["sends"], json!(["voxarc:mic"]));
    assert_eq!(before["inputs"][1]["sends"], json!([]));
    let mut expected = s.session.clone();
    expected.inputs[0].sends[0] = false;
    expected.inputs[1].sends[1] = true;
    let batch = json!({"patches":[
        {"input":"mic","output":"voxarc:mic","expected_enabled":true,"enabled":false},
        {"input":s.session.inputs[1].source.id,"output":"phones","expected_enabled":false,"enabled":true}
    ]});
    let after = call_tool(&mut s, "set_sends", batch.clone())?;
    assert_eq!(after["inputs"][0]["sends"], json!([]));
    assert_eq!(after["inputs"][1]["sends"], json!(["phones"]));
    assert_eq!(after["inputs"][1]["send_gain_db"]["phones"], -12.25);
    assert!(s.session == expected);
    assert!(updates.try_recv()? == expected);
    assert!(s.save.take().is_some());
    assert!(
        call_tool(&mut s, "set_sends", batch)
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    assert!(s.session == expected && s.save.is_none());
    assert!(updates.try_recv().is_err());
    Ok(())
}

#[test]
fn send_batch_rejects_invalid_or_stale_cells_without_committing_a_valid_prefix() {
    let mut s = send_fixture();
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    let before = s.session.clone();
    let valid = json!({"input":"mic","output":"phones","expected_enabled":false,"enabled":true});
    for invalid in [
        valid.clone(),
        json!(["mic", "voxarc:mic", true, false]),
        json!({"input":"mic","output":"phones","expected_enabled":true,"enabled":false}),
        json!({"input":"mic","output":"voxarc:mic","expected_enabled":false,"enabled":true}),
        json!({"input":"removed","output":"phones","expected_enabled":false,"enabled":true}),
        json!({"input":"mic","output":"gone","expected_enabled":false,"enabled":true}),
        json!({"input":"mic","output":"blood:mic","expected_enabled":true,"enabled":false}),
        json!({"input":"Audio","output":"phones","expected_enabled":false,"enabled":true}),
        json!({"input":"","output":"phones","expected_enabled":false,"enabled":true}),
        json!({"input":"mic","output":"voxarc:mic","enabled":false}),
        json!({"input":"mic","output":"voxarc:mic","expected_enabled":true,"enabled":false,"gain_db":0}),
    ] {
        let args = json!({"patches":[valid,invalid]});
        assert!(call_tool(&mut s, "set_sends", args).is_err(), "{invalid}");
        assert!(s.session == before && s.save.is_none());
    }
    assert!(call_tool(&mut s, "set_sends", json!({"patches":[]})).is_err());
    s.session.inputs[0].sends.pop();
    assert!(call_tool(&mut s, "set_sends", json!({"patches":[valid]})).is_err());
    assert!(s.save.is_none() && updates.try_recv().is_err());
}

#[test]
fn send_batch_rejects_a_reused_app_pid_but_can_still_turn_it_off() -> Result<()> {
    let mut s = send_fixture();
    let stale = format!("pid:{}:0", std::process::id());
    s.session.inputs[1].source.id.clone_from(&stale);
    s.session.inputs[1].sends[0] = true;
    let before = s.session.clone();
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    let patch = json!({"input":stale,"output":"phones","expected_enabled":false,"enabled":true});
    let args = json!({"patches":[
        {"input":"mic","output":"voxarc:mic","expected_enabled":true,"enabled":false},
        patch
    ]});
    assert!(call_tool(&mut s, "set_sends", args).is_err());
    assert!(
        call_tool(
            &mut s,
            "set_send",
            json!({"input":stale,"output":"phones","enabled":true})
        )
        .is_err()
    );
    assert!(s.session == before && s.save.is_none() && updates.try_recv().is_err());
    let remove =
        json!({"input":stale,"output":"voxarc:mic","expected_enabled":true,"enabled":false});
    call_tool(&mut s, "set_sends", json!({"patches":[remove]}))?;
    assert_eq!(s.session.inputs[1].sends, [false, false]);
    assert!(s.session.inputs[0].sends[0]);
    assert!(updates.try_recv()? == s.session && updates.try_recv().is_err());
    Ok(())
}

#[test]
fn send_batch_follows_exact_ids_after_reordering() -> Result<()> {
    let mut s = send_fixture();
    let batch = json!({"patches":[
        {"input":"mic","output":"voxarc:mic","expected_enabled":true,"enabled":false},
        {"input":s.session.inputs[1].source.id,"output":"phones","expected_enabled":false,"enabled":true}
    ]});
    s.session.inputs.swap(0, 1);
    s.session.outputs.swap(0, 1);
    for ch in &mut s.session.inputs {
        ch.sends.swap(0, 1);
        ch.send_gain.swap(0, 1);
    }
    let status = call_tool(&mut s, "set_sends", batch)?;
    assert_eq!(status["inputs"][0]["id"], crate::audio::test_player_id());
    assert_eq!(status["inputs"][0]["sends"], json!(["phones"]));
    assert_eq!(status["inputs"][0]["send_gain_db"]["phones"], -12.25);
    assert_eq!(status["inputs"][1]["sends"], json!([]));
    Ok(())
}

#[test]
fn send_batch_requires_the_reviewed_backup_identity_and_live_source() -> Result<()> {
    let mut s = send_fixture();
    s.session.inputs[0].fallback = Some(Device {
        id: "backup".into(),
        name: "Second mic".into(),
    });
    let mut other = s.session.inputs[0].clone();
    other.source.id = "other".into();
    other.fallback.as_mut().unwrap().id = "other-backup".into();
    s.session.inputs.push(other);
    let reports = live_reports(&mut s);
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.frames = 480;
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    let before = s.session.clone();
    let status = call_tool(&mut s, "get_status", json!({}))?;
    let primary = &status["inputs"][0]["capture_review"];
    assert_eq!(
        *primary,
        json!({"fallback_id":"backup","state":"primary","revision":0})
    );
    let mut batch = json!({"patches":[
        {"input":"mic","output":"voxarc:mic","expected_enabled":true,"enabled":false},
        {"input":"mic","output":"phones","expected_enabled":false,"enabled":true}
    ]});
    assert!(call_tool(&mut s, "set_sends", batch.clone()).is_err());
    let mut backup = s.meters.clone();
    backup.inputs[0].backup = true;
    // MCP can run before the next UI poll. Even a complete round trip
    // through the fallback invalidates the original approval.
    reports.send(Ok(backup.clone()))?;
    reports.send(Ok(s.meters.clone()))?;
    batch["patches"][1]["expected_capture"] = primary.clone();
    assert!(call_tool(&mut s, "set_sends", batch.clone()).is_err());
    assert!(s.session == before && updates.try_recv().is_err() && s.save.is_none());
    let recovered = call_tool(&mut s, "get_status", json!({}))?;
    let recovered = &recovered["inputs"][0]["capture_review"];
    assert_eq!(recovered["state"], "primary");
    assert_ne!(recovered, primary);

    reports.send(Ok(backup))?;
    for invalid in [
        recovered.clone(),
        json!({"fallback_id":"old","state":"backup","revision":3}),
        json!(["backup", "backup", 3]),
    ] {
        batch["patches"][1]["expected_capture"] = invalid;
        assert!(call_tool(&mut s, "set_sends", batch.clone()).is_err());
        assert!(s.session == before && updates.try_recv().is_err() && s.save.is_none());
    }
    let current = call_tool(&mut s, "get_status", json!({}))?;
    assert_eq!(current["inputs"][0]["capture_review"]["state"], "backup");
    assert_eq!(current["inputs"][0]["id"], "mic");
    assert_eq!(current["inputs"][0]["active_source"]["id"], "backup");
    let signal = call_tool(&mut s, "check_signal", json!({"input":"mic"}))?;
    assert_eq!(
        signal["active_source"],
        current["inputs"][0]["active_source"]
    );
    batch["patches"][1]["expected_capture"] = current["inputs"][0]["capture_review"].clone();
    // A switch on another mic must not invalidate this review.
    let mut unrelated = s.meters.clone();
    unrelated.inputs[2].backup = true;
    reports.send(Ok(unrelated))?;
    call_tool(&mut s, "set_sends", batch)?;
    assert!(s.meters.inputs[2].backup);
    assert_eq!(s.session.inputs[0].sends, [false, true]);
    assert!(updates.try_recv()? == s.session && updates.try_recv().is_err());
    Ok(())
}

#[test]
fn backup_review_follows_the_mic_when_an_earlier_row_is_removed() -> Result<()> {
    let mut s = send_fixture();
    let mut mic = s.session.inputs[0].clone();
    mic.source.id = "reviewed".into();
    mic.fallback = Some(Device {
        id: "backup".into(),
        name: "Backup".into(),
    });
    s.session.inputs[1] = mic;
    let reports = live_reports(&mut s);
    let mut primary = crate::audio::Meters::for_session(&s.session);
    primary.frames = 480;
    reports.send(Ok(primary.clone()))?;
    assert!(s.drain_reports());
    let status = call_tool(&mut s, "get_status", json!({}))?;
    let approval = &status["inputs"][1]["capture_review"];
    let batch = json!({"patches":[
        {"input":"reviewed","output":"phones","expected_enabled":false,"enabled":true,
          "expected_capture":approval}
    ]});

    let mut backup = primary.clone();
    backup.inputs[1].backup = true;
    reports.send(Ok(backup))?;
    reports.send(Ok(primary))?;
    assert!(s.drain_reports());
    s.session.inputs.remove(0);
    s.meters = Default::default();
    let mut moved = crate::audio::Meters::for_session(&s.session);
    moved.frames = 480;
    reports.send(Ok(moved))?;
    let before = s.session.clone();
    assert!(call_tool(&mut s, "set_sends", batch).is_err());
    assert!(s.session == before && s.save.is_none());
    let current = call_tool(&mut s, "get_status", json!({}))?;
    assert_ne!(&current["inputs"][0]["capture_review"], approval);
    Ok(())
}

#[test]
fn send_batch_guards_the_final_playback_graph_and_pending_broadcast_device() -> Result<()> {
    let mut s = send_fixture();
    s.session.add_bus(Device {
        id: "speakers".into(),
        name: "Speakers".into(),
    });
    for bus in &s.session.outputs[1..] {
        s.session
            .inputs
            .push(Channel::new(bus.device.loopback(), 3));
    }
    let mut nv = Channel::new(
        Device {
            id: "nv".into(),
            name: "NVIDIA Broadcast".into(),
        },
        3,
    );
    nv.sends.fill(false);
    nv.mute = true;
    s.session.inputs.push(nv);
    s.nv.devices = json!({"microphones":[
        {"id":"physical","name":"USB mic","active":true},
        {"id":"mix","name":"Faderbird Mic","active":false}
    ]});
    s.pending_mic = Some("mix".into());
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    let before = s.session.clone();
    let send = json!({"input":"loopback:phones","output":"speakers","expected_enabled":false,"enabled":true});
    let reverse = json!({"input":"loopback:speakers","output":"phones","expected_enabled":false,"enabled":true});
    let feedback =
        json!({"input":"nv","output":"voxarc:mic","expected_enabled":false,"enabled":true});
    for (route, problem) in [(&reverse, "Playback"), (&feedback, "Broadcast")] {
        let result = call_tool(&mut s, "set_sends", json!({"patches":[send,route]}));
        assert!(result.unwrap_err().to_string().contains(problem));
        assert!(s.session == before && s.save.is_none() && updates.try_recv().is_err());
    }
    let monitor = json!({"input":"nv","output":"phones","expected_enabled":false,"enabled":true});
    let to_mic = json!({"input":"loopback:speakers","output":"voxarc:mic","expected_enabled":false,"enabled":true});
    let indirect = json!({"patches":[monitor,send,to_mic]});
    for pending in [true, false] {
        if !pending {
            s.pending_mic = None;
            s.nv.devices["microphones"][0]["active"] = false.into();
            s.nv.devices["microphones"][1]["active"] = true.into();
        }
        let error = call_tool(&mut s, "set_sends", indirect.clone()).unwrap_err();
        assert!(error.to_string().contains("Broadcast"));
        assert!(s.session == before && s.save.is_none() && updates.try_recv().is_err());
    }
    // Enabling the first patch alone would create a cycle. The second breaks it.
    s.session.inputs[3].sends[1] = true;
    let remove = json!({"input":"loopback:speakers","output":"phones","expected_enabled":true,"enabled":false});
    call_tool(&mut s, "set_sends", json!({"patches":[send,remove]}))?;
    assert!(s.session.inputs[2].sends[2] && !s.session.inputs[3].sends[1]);
    assert!(updates.try_recv()? == s.session && updates.try_recv().is_err());
    Ok(())
}

#[test]
fn ducked_routes_wait_for_their_own_mix_after_live_edits() -> Result<()> {
    let mut s = State::test_state();
    for id in ["speakers", "phones"] {
        s.session.add_bus(Device {
            id: id.into(),
            name: id.into(),
        });
        s.session.outputs.last_mut().unwrap().duck_db = 24.;
    }
    for id in ["loopback:player", "mic"] {
        let mut ch = Channel::new(
            Device {
                id: id.into(),
                name: id.into(),
            },
            2,
        );
        ch.sends.fill(true);
        s.session.inputs.push(ch);
    }
    let reports = live_reports(&mut s);
    let measure = |s: &State| {
        let mut m = crate::audio::Meters::for_session(&s.session);
        m.frames = crate::dsp::N as u64;
        m.edit = s.engine.as_ref().unwrap().edit;
        m.inputs[0].audible = true;
        m.inputs[0].peak = 0.2;
        for j in 0..2 {
            m.loudness[j].duck_reduction_db = 6.;
            m.media[2 * j] = Some(crate::audio::MediaPeak {
                stereo: 0.1,
                mono: 0.1,
            });
        }
        m
    };
    s.meters = measure(&s);
    let report = |s: &mut State| call_tool(s, "check_signal", json!({"input":"loopback:player"}));
    assert_eq!(report(&mut s)?["routes"][0]["status"], "Signal");
    let stale = s.meters.clone();
    call_tool(
        &mut s,
        "set_send",
        json!({"input":"loopback:player","output":"speakers","enabled":false}),
    )?;
    call_tool(
        &mut s,
        "set_send",
        json!({"input":"loopback:player","output":"speakers","enabled":true}),
    )?;
    reports.send(Ok(stale))?;
    for (tool, patch) in [
        ("", json!({})),
        (
            "set_send",
            json!({"input":"loopback:player","output":"speakers","gain_db":-6}),
        ),
        (
            "set_send",
            json!({"input":"mic","output":"speakers","gain_db":-12}),
        ),
        ("set_output", json!({"output":"speakers","mode":"mono"})),
        ("set_output", json!({"output":"speakers","duck_db":6})),
        ("set_output", json!({"output":"speakers","gain_db":-2})),
    ] {
        if !tool.is_empty() {
            call_tool(&mut s, tool, patch)?;
        }
        let paths = &report(&mut s)?["routes"];
        assert_eq!(paths[0]["status"], "Updating meters");
        assert_eq!(paths[0]["signal_present"], false);
        assert!(paths[0]["contribution_peak_db"].is_null());
        assert_eq!(paths[1]["status"], "Signal");
        assert_eq!(paths[1]["duck_reduction_db"], 6.);
        reports.send(Ok(measure(&s)))?;
        assert_eq!(report(&mut s)?["routes"][0]["status"], "Signal");
    }
    // While speakers are waiting, an edit on headphones must not prolong
    // their wait. The first report is current only for speakers.
    call_tool(
        &mut s,
        "set_output",
        json!({"output":"speakers","gain_db":-4}),
    )?;
    let first = measure(&s);
    for gain in [-2, -3, -4] {
        call_tool(
            &mut s,
            "set_output",
            json!({"output":"phones","gain_db":gain}),
        )?;
    }
    reports.send(Ok(first))?;
    let paths = &report(&mut s)?["routes"];
    assert_eq!(paths[0]["status"], "Signal");
    assert_eq!(paths[0]["duck_reduction_db"], 6.);
    assert_eq!(paths[1]["status"], "Updating meters");
    reports.send(Ok(measure(&s)))?;
    assert_eq!(report(&mut s)?["routes"][1]["status"], "Signal");
    s.save = None;
    Ok(())
}

#[test]
fn output_ducking_patches_are_atomic_and_signalreports_follow_the_active_source() -> Result<()> {
    let tool = tools::catalog()
        .iter()
        .find(|t| t["name"] == "set_output")
        .unwrap();
    assert!(tool["inputSchema"]["properties"]["duck_db"].is_object());
    let mut s = State::test_state();
    s.session.add_bus(Device::virtual_mic());
    s.session.add_bus(Device {
        id: "phones".into(),
        name: "Headphones".into(),
    });
    for id in ["mic", "pid:7:123", "loopback:player"] {
        let mut ch = Channel::new(
            Device {
                id: id.into(),
                name: id.into(),
            },
            2,
        );
        ch.sends.fill(true);
        ch.send_gain = vec![-6., 0.];
        s.session.inputs.push(ch);
    }
    let (updates, rx) = std::sync::mpsc::channel();
    s.live_sink = Some(updates);
    let reports = live_reports(&mut s);
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.frames = crate::dsp::N as u64;
    for m in &mut s.meters.inputs {
        m.audible = true;
        m.raw = 0.1;
        m.peak = 0.1;
    }
    let call = |s: &mut State, name: &str, args: Value| {
        let (tx, reply) = oneshot::channel();
        tools::Tool::parse(name, args)?.dispatch(s, tx);
        reply.blocking_recv()?
    };
    let original = s.session.clone();
    for invalid in [json!(-1), json!(24.1), json!("NaN"), json!(true)] {
        assert!(
            call(
                &mut s,
                "set_output",
                json!({"output":"voxarc:mic","gain_db":-3,"mute":true,"duck_db":invalid})
            )
            .is_err()
        );
        assert!(s.session == original && s.save.is_none());
        assert!(rx.try_recv().is_err());
    }
    let changed = call(
        &mut s,
        "set_output",
        json!({"output":"voxarc:mic","gain_db":-3,"duck_db":24}),
    )?;
    assert_eq!(changed["outputs"][0]["duck_db"], 24.);
    assert_eq!(changed["outputs"][1]["duck_db"], 0.);
    assert_eq!(changed["outputs"][0]["duck_reduction_db"], 0.);
    let mut expected = original;
    expected.outputs[0].gain = -3.;
    expected.outputs[0].duck_db = 24.;
    assert!(rx.try_recv()? == expected);

    s.meters.edit = s.engine.as_ref().unwrap().edit;
    s.meters.loudness[0].duck_reduction_db = 9.5;
    let reduced = |db: f32| {
        let peak = crate::dsp::amp(db - 9.5);
        Some(crate::audio::MediaPeak {
            stereo: peak,
            mono: peak,
        })
    };
    s.meters.media[1] = reduced(-20.);
    s.meters.media[2] = reduced(-20.);
    let status = call(&mut s, "get_status", json!({}))?;
    assert_eq!(status["outputs"][0]["duck_reduction_db"], 9.5);
    assert_eq!(status["outputs"][1]["duck_reduction_db"], 0.);
    for (id, reduction) in [("mic", 0.), ("pid:7:123", 9.5), ("loopback:player", 9.5)] {
        let report = call(&mut s, "check_signal", json!({"input":id}))?;
        let route = &report["routes"][0];
        assert_eq!(route["duck_db"], 24.);
        assert_eq!(route["duck_reduction_db"], reduction);
        assert!((route["contribution_peak_db"].as_f64().unwrap() + 29. + reduction).abs() < 0.01);
        assert_eq!(report["routes"][1]["duck_reduction_db"], 0.);
        assert_eq!(report["routes"][1]["contribution_peak_db"], -20.);
    }
    s.meters.inputs[1].backup = true;
    assert_eq!(crate::signal::route(&s, 1, 0).duck_reduction_db, 0.);
    s.meters.inputs[2].peak = crate::dsp::amp(-65.);
    s.meters.media[2] = reduced(-65.);
    let quiet = call(&mut s, "check_signal", json!({"input":"loopback:player"}))?;
    assert_eq!(quiet["routes"][0]["signal_present"], false);
    assert_eq!(quiet["routes"][1]["signal_present"], true);
    assert_eq!(quiet["routes"][0]["why_silent"]["status"], "Media ducked");
    assert_eq!(quiet["routes"][0]["why_silent"]["action"], "Review ducking");
    assert!(quiet["notes"].to_string().contains("ducking"));
    let muted = call(
        &mut s,
        "set_output",
        json!({"output":"voxarc:mic","mute":true}),
    )?;
    assert_eq!(muted["outputs"][0]["duck_db"], 24.);
    assert_eq!(muted["outputs"][0]["duck_reduction_db"], 0.);
    assert_eq!(crate::signal::route(&s, 2, 0).duck_reduction_db, 0.);
    let disabled = call(
        &mut s,
        "set_output",
        json!({"output":"voxarc:mic","mute":false,"duck_db":0}),
    )?;
    assert_eq!(disabled["outputs"][0]["duck_reduction_db"], 0.);
    assert_eq!(disabled["outputs"][0]["gain_db"], -3.);
    let restored = call(
        &mut s,
        "set_output",
        json!({"output":"voxarc:mic", "duck_db":3}),
    )?;
    assert_eq!(restored["outputs"][0]["duck_reduction_db"], 0.);
    let mut report = s.meters.clone();
    reports.send(Ok(report.clone()))?;
    assert_eq!(
        call(&mut s, "get_status", json!({}))?["outputs"][0]["duck_reduction_db"],
        0.
    );
    report.edit = s.engine.as_ref().unwrap().edit;
    report.loudness[0].duck_reduction_db = 2.5;
    reports.send(Ok(report))?;
    assert_eq!(
        call(&mut s, "get_status", json!({}))?["outputs"][0]["duck_reduction_db"],
        2.5
    );
    call(
        &mut s,
        "set_output",
        json!({"output":"voxarc:mic","mute":true}),
    )?;
    let unmuted = call(
        &mut s,
        "set_output",
        json!({"output":"voxarc:mic","mute":false}),
    )?;
    assert_eq!(unmuted["outputs"][0]["duck_reduction_db"], 0.);
    assert!(s.session.inputs == expected.inputs);
    s.save = None;
    Ok(())
}

#[test]
fn mixer_commands_are_atomic() {
    let mut state = State::test_state();
    state.session.add_bus(Device::virtual_mic());
    state.session.inputs.push(Channel::new(
        Device {
            id: "mic".into(),
            name: "Example".into(),
        },
        1,
    ));
    state.session.inputs.push(Channel::new(
        Device {
            id: "headset".into(),
            name: "G321".into(),
        },
        1,
    ));
    let mut call = |name: &str, args: Value| {
        let result = call_tool(&mut state, name, args);
        state.save = None;
        result
    };
    assert!(
        call(
            "set_input",
            json!({"input":"mic","mute":true,"gain_db":-5,"delay_ms":1001})
        )
        .is_err()
    );
    let status = call("get_status", json!({})).unwrap();
    assert_eq!(status["inputs"][0]["gain_db"], 0.0);
    assert_eq!(status["inputs"][0]["mute"], false);
    let routed = call(
        "set_send",
        json!({"input":"mic","output":"voxarc:mic","enabled":false}),
    )
    .unwrap();
    assert_eq!(routed["inputs"][0]["sends"], json!([]));
    assert!(call("set_send", json!({"input":"mic","output":"voxarc:mic"})).is_err());
    let adjusted = call(
        "set_send",
        json!({"input":"mic","output":"voxarc:mic","gain_db":-6}),
    )
    .unwrap();
    assert_eq!(adjusted["inputs"][0]["sends"], json!([]));
    assert_eq!(adjusted["inputs"][0]["send_gain_db"]["voxarc:mic"], -6.);
    let report = call("check_signal", json!({"input":"mic"})).unwrap();
    assert_eq!(report["routes"][0]["send"], false);
    assert_eq!(report["routes"][0]["passing"], false);
    assert!(
        report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("No sends"))
    );
    assert!(call("check_signal", json!({"input":"unknown"})).is_err());
    assert!(
        call(
            "set_send",
            json!({"input":"mic","output":"voxarc:mic","gain_db":99,"enabled":true})
        )
        .is_err()
    );
    let updated = call(
        "set_send",
        json!({"input":"mic","output":"voxarc:mic","gain_db":-8,"enabled":true}),
    )
    .unwrap();
    assert_eq!(updated["inputs"][0]["send_gain_db"]["voxarc:mic"], -8.);
    assert_eq!(updated["inputs"][1]["send_gain_db"]["voxarc:mic"], 0.);
    assert!(
        call(
            "set_effect",
            json!({"input":"mic","effect":"Gate","parameters":{"Threshold":-100}})
        )
        .is_err()
    );
    call(
        "set_effect",
        json!({"input":"mic","effect":"Gate","parameters":{"Threshold":-39}}),
    )
    .unwrap();
    call(
        "move_effect",
        json!({"input":"mic","effect":"Gate","position":1}),
    )
    .unwrap();
    let chain = call("get_chain", json!({"input":"mic"})).unwrap();
    assert_eq!(chain["stages"][0]["effect"], json!(Fx::Gate));
    assert_eq!(chain["stages"][0]["parameters"][0]["value"], -39.0);
    let other = call("get_chain", json!({"input":"headset"})).unwrap();
    assert_eq!(other["stages"][0]["effect"], json!(Fx::HighPass));
    assert_eq!(other["stages"][4]["parameters"][0]["value"], -44.);
    assert!(
        call(
            "set_effect",
            json!({"input":"mic","effect":"Echo","enabled":true})
        )
        .is_err()
    );
    assert!(call("set_plugin", json!({"input":"mic","path":"unknown.vst3"})).is_err());
    assert!(call("set_input", json!({"input":"mic","muted":true})).is_err());
    assert!(call("missing", json!({})).is_err());
    call("set_input", json!({"input":"mic","mute":true})).unwrap();
    let list = call("list_presets", json!({"input":"mic"})).unwrap();
    assert!(
        list["presets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Clear speech")
    );
    let before = call("get_chain", json!({"input":"mic"})).unwrap();
    let staged = call("apply_preset", json!({"input":"mic","name":"Clear speech"})).unwrap();
    assert!(staged["alternate"].is_string());
    assert_ne!(staged["stages"], before["stages"]);
    assert_eq!(
        call("get_chain", json!({"input":"headset"})).unwrap(),
        other
    );
    assert_eq!(
        call("swap_preset", json!({"input":"mic"})).unwrap()["stages"],
        before["stages"]
    );
    assert!(call("swap_preset", json!({"input":"headset"})).is_err());
    assert!(call("get_status", json!({})).unwrap()["inputs"][0]["mute"] == true);
}

#[test]
fn output_modes_are_exact_atomic_patches() -> Result<()> {
    let schema = &tools::catalog()
        .iter()
        .find(|t| t["name"] == "set_output")
        .unwrap()["inputSchema"];
    assert_eq!(schema["required"], json!(["output"]));
    assert_eq!(
        schema["properties"]["mode"]["enum"],
        json!(["stereo", "mono", "swap"])
    );

    let mut s = State::test_state();
    s.session.add_bus(Device::virtual_mic());
    for id in ["usb-A", "usb-B"] {
        s.session.add_bus(Device {
            id: id.into(),
            name: "Headphones".into(),
        });
    }
    let mut ch = Channel::new(Device::default(), 3);
    ch.sends[2] = true;
    ch.send_gain[2] = -4.;
    s.session.inputs.push(ch);
    let (updates, live) = std::sync::mpsc::channel();
    s.live_sink = Some(updates);
    let mut call = |name: &str, args: Value| {
        let (tx, rx) = oneshot::channel();
        tools::Tool::parse(name, args)?.dispatch(&mut s, tx);
        s.save = None;
        rx.blocking_recv()?
    };
    let before = call("get_status", json!({}))?;
    assert_eq!(before["outputs"][2]["mode"], "stereo");
    for invalid in [
        json!("reverse"),
        json!("Mono"),
        json!(false),
        json!(null),
        json!({"mono":null}),
    ] {
        assert!(
            call(
                "set_output",
                json!({
                    "output":"usb-B","mode":invalid,"mute":true,"gain_db":-6
                })
            )
            .is_err()
        );
    }
    for id in ["Headphones", "usb", "usb-b", "blood:mic"] {
        assert!(call("set_output", json!({"output":id,"mode":"mono","mute":true})).is_err());
    }
    assert!(
        call(
            "set_output",
            json!({"output":"usb-B","mode":"swap","gain_db":13})
        )
        .is_err()
    );
    assert_eq!(call("get_status", json!({}))?, before);
    assert!(live.try_recv().is_err());

    let patched = call(
        "set_output",
        json!({
            "output":"usb-B","mode":"mono","mute":true,"gain_db":-6
        }),
    )?;
    assert_eq!(patched["outputs"][2]["mode"], "mono");
    assert_eq!(patched["outputs"][2]["mute"], true);
    assert_eq!(patched["outputs"][2]["gain_db"], -6.);
    assert_eq!(patched["outputs"][0], before["outputs"][0]);
    assert_eq!(patched["outputs"][1], before["outputs"][1]);
    assert_eq!(patched["inputs"], before["inputs"]);
    let update = live.try_recv()?;
    assert_eq!(update.outputs[2].mode, crate::model::OutputMode::Mono);
    assert_eq!(update.inputs[0].sends, [true, false, true]);
    assert_eq!(update.inputs[0].send_gain, [0., 0., -4.]);
    let unmuted = call("set_output", json!({"output":"usb-B","mute":false}))?;
    assert_eq!(unmuted["outputs"][2]["mode"], "mono");
    for mode in ["swap", "stereo"] {
        call("set_output", json!({"output":"usb-B","mode":mode}))?;
        let status = call("get_status", json!({}))?;
        assert_eq!(status["outputs"][2]["mode"], mode);
        assert_eq!(status["outputs"][2]["gain_db"], -6.);
        assert_eq!(status["outputs"][2]["mute"], false);
    }
    Ok(())
}

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn test_app() -> rune::App<State> {
    rune::App::new(rune::AppSpec::new(
        "MCP test",
        (1220., 810.),
        State::test_state,
        ui::view,
    ))
}

#[tokio::test]
async fn guest_rejection_waits_for_the_request_body() {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;

    let app = test_app();
    let router = protocol::router(
        DEFAULT_PORT,
        tokio::sync::watch::channel("test".into()).1,
        app.handle(),
    );
    let (polled, mut started) = oneshot::channel();
    let (release, body) = oneshot::channel::<&'static str>();
    let request = Request::post("/mcp")
        .header(header::HOST, format!("127.0.0.1:{DEFAULT_PORT}"))
        .header(header::CONTENT_LENGTH, 2)
        .body(Body::from_stream(futures_util::stream::once(async move {
            polled.send(()).unwrap();
            body.await
        })))
        .unwrap();
    let mut response = std::pin::pin!(router.oneshot(request));
    // Poll once with headers available but JSON withheld. Neither step
    // depends on the scheduler separating two writes to a TCP socket.
    assert!(
        response
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
            .is_pending()
    );
    started.try_recv().unwrap();
    release.send("{}").unwrap();
    let reply = response.await.unwrap();
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(reply.headers()[header::WWW_AUTHENTICATE], "Bearer");
}

// Both requests must receive a complete response on the same connection.
fn split_guest_post(port: u16) -> Result<()> {
    use std::io::{Read, Write};
    let mut socket = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.set_nodelay(true)?;
    let host = format!("127.0.0.1:{port}");
    write!(
        socket,
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Length: 2\r\n\r\n"
    )?;
    write!(
        socket,
        "{{}}GET /mcp HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut replies = String::new();
    socket.read_to_string(&mut replies)?;
    assert_eq!(replies.matches("HTTP/1.1 401").count(), 2, "{replies}");
    Ok(())
}

#[test]
fn authenticated_http_and_rebind() -> Result<()> {
    let app = test_app();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mcp.json");
    let old_tmp = path.with_extension("json.tmp");
    fs::write(&old_tmp, b"pre-existing file")?;
    // Persisting a file over a directory fails even with elevated permissions.
    let unwritable = dir.path().join("blocked.json");
    fs::create_dir(&unwritable)?;
    let mut server = Control {
        handle: Some(app.handle()),
        port: TextEdit::new(free_port().to_string()),
        ..Default::default()
    };
    server.configure(true, false, &path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o077, 0);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    let auth = format!("Bearer {}", server.config.token()?);
    let url = server.url();
    split_guest_post(server.config.port).context("split guest request")?;
    let request = |url: &str| {
        agent
            .post(url)
            .header("Authorization", &auth)
            .header("Accept", "application/json, text/event-stream")
    };
    let list = json!({"jsonrpc":"2.0","id":"client","method":"tools/list"});
    assert_eq!(
        agent
            .post(&url)
            .send_json(&list)
            .context("guest response")?
            .status(),
        401
    );
    assert_eq!(
        request(&url)
            .header("Origin", "https://example.org")
            .send_json(&list)
            .context("origin rejection")?
            .status(),
        403
    );
    assert_eq!(
        request(&url)
            .header("MCP-Protocol-Version", "bad")
            .send_json(&list)
            .context("version rejection")?
            .status(),
        400
    );
    assert_eq!(
        agent
            .get(&url)
            .header("Authorization", &auth)
            .call()
            .context("unsupported method")?
            .status(),
        405
    );
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}});
    let result: Value = request(&url)
        .send_json(&init)
        .context("initialize")?
        .body_mut()
        .read_json()?;
    assert_eq!(result["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        request(&url)
            .send_json(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .context("initialized notification")?
            .status(),
        202
    );
    let body: Value = request(&url)
        .send_json(&list)
        .context("tools list")?
        .body_mut()
        .read_json()?;
    assert_eq!(body["id"], "client");
    let catalog = body["result"]["tools"].as_array().unwrap();
    assert_eq!(catalog.len(), 36);
    let sends = catalog
        .iter()
        .find(|tool| tool["name"] == "set_sends")
        .unwrap();
    assert_eq!(sends["annotations"]["readOnlyHint"], false);
    let patch = &sends["inputSchema"]["properties"]["patches"]["items"];
    assert_eq!(patch["additionalProperties"], false);
    assert_eq!(
        patch["required"],
        json!(["input", "output", "expected_enabled", "enabled"])
    );
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    server.port = TextEdit::new(occupied.local_addr()?.port().to_string());
    assert!(server.configure(true, false, &path).is_err());
    assert_eq!(server.url(), url);
    assert_eq!(
        request(&url)
            .send_json(&list)
            .context("original listener after a failed bind")?
            .status(),
        200
    );
    server.port = TextEdit::new(free_port().to_string());
    assert!(server.configure(true, false, &unwritable).is_err());
    assert_eq!(server.url(), url);
    assert_eq!(
        request(&url)
            .send_json(&list)
            .context("original listener after a failed settings write")?
            .status(),
        200
    );
    server.configure(true, false, &path)?;
    assert_ne!(url, server.url());
    assert!(request(&url).send_json(&list).is_err());
    assert_eq!(
        request(&server.url())
            .send_json(&list)
            .context("new listener after a successful bind")?
            .status(),
        200
    );
    server.configure(true, true, &path)?;
    assert_eq!(
        request(&server.url())
            .send_json(&list)
            .context("rotated key response")?
            .status(),
        401
    );
    let warning = server.configure(false, false, &unwritable).unwrap_err();
    assert!(warning.to_string().contains("server stopped"));
    assert!(warning.to_string().contains("may restart"));
    assert!(server.stop_pending);
    assert!(!server.running());
    assert!(request(&server.url()).send_json(&list).is_err());
    assert!(serde_json::from_slice::<Config>(&fs::read(&path)?)?.enabled);

    server.configure(false, false, &path)?;
    assert!(!server.stop_pending);
    assert!(!server.running());
    let saved: Config = serde_json::from_slice(&fs::read(&path)?)?;
    assert!(!saved.enabled);
    assert_eq!(saved.port, server.config.port);
    assert_eq!(fs::read(old_tmp)?, b"pre-existing file");
    assert_eq!(fs::read_dir(dir.path())?.count(), 3);
    Ok(())
}

#[test]
fn remote_eq_preserves_history_and_reports_narrow_peaks() -> Result<()> {
    let mut s = State::test_state();
    s.session.inputs = vec![Channel::new(Device::default(), 0)];
    s.select(0);
    s.fx = Fx::Eq;
    s.history[0].before = 0.3;
    let args = json!({"input":"","effect":"Eq","enabled":true,
                      "parameters":{"Mid frequency":3000.5,"Mid gain":15,"Mid Q":8}});
    let (tx, rx) = oneshot::channel();
    tools::Tool::parse("set_effect", args)?.dispatch(&mut s, tx);
    s.save = None;
    let chain = rx.blocking_recv()??;
    assert_eq!(s.history[0].before, 0.3);
    let stages = chain["stages"].as_array().unwrap();
    let eq = stages.iter().find(|v| v["effect"] == "Eq").unwrap();
    let preview = eq["response_preview"].as_array().unwrap();
    let center = preview.iter().find(|v| v["hz"] == 3000.5).unwrap();
    assert!((center["gain_db"].as_f64().unwrap() - 15.).abs() < 0.01);
    Ok(())
}

#[test]
fn profile_replacement_preview_and_stereo_commands_share_mixer_state() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = State::test_state();
    s.profiles = crate::profiles::Library::open(dir.path().join("profiles.json"));
    s.session.add_bus(Device::virtual_mic());
    let mut ch = Channel::new(
        Device {
            id: "old".into(),
            name: "USB mic".into(),
        },
        1,
    );
    ch.mute = true;
    ch.sends[0] = true;
    ch.gain = -5.;
    s.session.inputs.push(ch);
    s.devices.inputs.push(Device {
        id: "new".into(),
        name: "USB mic".into(),
    });
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.inputs[0].stereo.level = [1., 0.];
    s.meters.stereo_outputs[0].held = [0., 1.];
    let _reports = live_reports(&mut s);
    s.meters.frames = 480;
    let status = call_tool(&mut s, "get_status", json!({}))?;
    assert_eq!(status["inputs"][0]["processed_stereo"]["left_db"], 0.);
    assert!(status["inputs"][0]["processed_stereo"]["right_db"].is_null());
    assert_eq!(status["outputs"][0]["stereo"]["right_hold_db"], 0.);
    assert_eq!(status["inputs"][0]["active_source"]["id"], "old");
    s.engine = None;
    let mut call = |name: &str, args: Value| {
        let result = call_tool(&mut s, name, args);
        s.save = None;
        result
    };
    let status = call("get_status", json!({}))?;
    assert!(status["inputs"][0]["active_source"].is_null());
    assert!(status["inputs"][0]["processed_stereo"]["left_db"].is_null());
    assert_eq!(status["inputs"][0]["replacement_candidate"]["id"], "new");
    call(
        "set_output",
        json!({"output":"voxarc:mic","mode":"swap","duck_db":12.5}),
    )?;
    call("save_profile", json!({"name":"Desk"}))?;
    assert!(call("save_profile", json!({"name":"Desk"})).is_err());
    call(
        "set_output",
        json!({"output":"voxarc:mic","mode":"stereo","duck_db":0}),
    )?;
    let review = call("list_profiles", json!({"name":"Desk"}))?;
    assert_eq!(review["review"]["missing_sources"], 1);
    assert_eq!(review["review"]["destinations"][0]["mode"], "swap");
    assert_eq!(review["review"]["destinations"][0]["duck_db"], 12.5);
    assert!(call("replace_input", json!({"input":"old","replacement":"gone"})).is_err());
    let replaced = call("replace_input", json!({"input":"old","replacement":"new"}))?;
    assert_eq!(replaced["inputs"][0]["mute"], true);
    assert_eq!(replaced["inputs"][0]["gain_db"], -5.);
    assert_eq!(replaced["inputs"][0]["sends"], json!([]));
    let preview = call(
        "preview_preset",
        json!({"input":"new","name":"clear speech"}),
    )?;
    assert_eq!(preview["preset_preview"]["input"], "new");
    assert!(
        call(
            "finish_preset_preview",
            json!({"input":"old","name":"Clear speech","keep":true})
        )
        .is_err()
    );
    call(
        "finish_preset_preview",
        json!({"input":"new","name":"clear speech","keep":false}),
    )?;
    assert!(call("recall_profile", json!({"name":"Desk","confirm":false})).is_err());
    let recalled = call("recall_profile", json!({"name":"Desk","confirm":true}))?;
    assert_eq!(recalled["outputs"][0]["mode"], "swap");
    assert_eq!(recalled["outputs"][0]["duck_db"], 12.5);
    assert_eq!(recalled["outputs"][0]["duck_reduction_db"], 0.);
    let restored = call(
        "replace_input",
        json!({"input":"old","replacement":"new","restore_sends":true,
            "expected_sends":recalled["inputs"][0]["sends"]}),
    )?;
    assert_eq!(restored["inputs"][0]["sends"], json!(["voxarc:mic"]));
    assert!(call("delete_profile", json!({"name":"Desk","confirm":false})).is_err());
    call("delete_profile", json!({"name":"Desk","confirm":true}))?;
    assert_eq!(call("list_profiles", json!({}))?["profiles"], json!([]));
    Ok(())
}

#[test]
fn replacement_requires_the_exact_reviewed_active_destinations() -> Result<()> {
    let mut s = State::test_state();
    let device = |id: &str| Device {
        id: id.into(),
        name: id.into(),
    };
    s.session.add_bus(device("phones"));
    s.session.add_bus(Device::virtual_mic());
    s.session.add_bus(device("monitor"));
    let mut ch = Channel::new(device("old"), 3);
    ch.sends = vec![true, false, false];
    ch.send_gain = vec![-2., -4., -8.];
    s.session.inputs.push(ch);
    s.devices.inputs.push(device("new"));

    let mut args = json!({"input":"old","replacement":"new","restore_sends":true});
    assert!(
        call_tool(&mut s, "replace_input", args.clone())
            .unwrap_err()
            .to_string()
            .contains("expected_sends")
    );
    let reviewed = call_tool(&mut s, "get_status", json!({}))?;
    args["expected_sends"] = reviewed["inputs"][0]["sends"].clone();
    assert_eq!(args["expected_sends"], json!(["phones"]));

    // A new send, a removed send, and a different send with the same count all invalidate consent.
    for sends in [[true, true, false], [false; 3], [false, true, false]] {
        s.session.inputs[0].sends = sends.into();
        let before = s.session.clone();
        let error = call_tool(&mut s, "replace_input", args.clone()).unwrap_err();
        assert!(error.to_string().contains("Send destinations changed"));
        assert!(s.session == before);
        assert!(s.save.is_none());
    }

    s.session.inputs[0].sends = vec![true, true, false];
    args["expected_sends"] = json!(["phones", "phones"]);
    assert!(call_tool(&mut s, "replace_input", args.clone()).is_err());
    let reviewed = call_tool(&mut s, "get_status", json!({}))?;
    args["expected_sends"] = reviewed["inputs"][0]["sends"].clone();
    args["expected_sends"].as_array_mut().unwrap().reverse();
    let result = call_tool(&mut s, "replace_input", args)?;
    assert_eq!(result["inputs"][0]["id"], "new");
    assert_eq!(
        result["inputs"][0]["sends"],
        json!(["phones", "voxarc:mic"])
    );
    assert_eq!(s.session.inputs[0].send_gain, [-2., -4., -8.]);
    assert!(s.engine.is_none());
    Ok(())
}
