use super::*;

fn backup_fixture() -> State {
    let device = |id: &str| Device {
        id: id.into(),
        name: id.into(),
    };
    let mut session = crate::Session::default();
    session.add_bus(Device::virtual_mic());
    session.add_bus(device("phones"));
    for (primary, backup) in [("mic", "backup"), ("other", "other-backup")] {
        let mut input = Channel::new(device(primary), 2);
        input.fallback = Some(device(backup));
        session.inputs.push(input);
    }
    let devices = crate::Devices {
        inputs: ["mic", "backup", "spare", "other", "other-backup"]
            .map(device)
            .into(),
        ..Default::default()
    };
    let mut s = State::with_store(
        session,
        devices,
        crate::session_store::SessionStore::ephemeral(),
    );
    s.discovery = crate::discovery::Discovery::noop();
    s
}

fn mic_review(s: &mut State) -> Result<Value> {
    let status = call_tool(s, "get_status", json!({}))?;
    let mic = status["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ch| ch["id"] == "mic")
        .unwrap();
    Ok(mic["capture_review"].clone())
}

fn reviewed_reroute(review: &Value) -> Value {
    json!({"patches":[
        {"input":"mic","output":"voxarc:mic","expected_enabled":true,"enabled":false},
        {"input":"mic","output":"phones","expected_enabled":false,"enabled":true,
         "expected_capture":review}
    ]})
}

#[test]
fn backup_standby_round_trips_and_removal_invalidate_review() -> Result<()> {
    let mut s = backup_fixture();
    let mut approval = mic_review(&mut s)?;
    assert_eq!(
        approval,
        json!({"fallback_id":"backup","state":"standby","revision":0})
    );
    for change in ["spare", "none"] {
        for id in [change, "backup"] {
            call_tool(&mut s, "set_input", json!({"input":"mic","fallback_id":id}))?;
        }
        let current = mic_review(&mut s)?;
        assert_eq!(
            current["revision"],
            approval["revision"].as_u64().unwrap() + 2
        );
        let before = s.session.clone();
        s.save = None;
        assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&approval)).is_err());
        assert!(s.session == before && s.save.is_none());
        approval = current;
    }
    let removed = s.session.inputs.remove(0);
    s.changed();
    s.session.inputs.push(removed);
    s.changed();
    assert_ne!(mic_review(&mut s)?, approval);
    assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&approval)).is_err());
    Ok(())
}

#[test]
fn backup_review_survives_reordering_failed_edits_and_other_mics() -> Result<()> {
    let mut s = backup_fixture();
    let approval = mic_review(&mut s)?;
    s.session.inputs.swap(0, 1);
    s.changed();
    assert!(
        call_tool(
            &mut s,
            "set_input",
            json!({"input":"mic","fallback_id":"mic"})
        )
        .is_err()
    );
    call_tool(
        &mut s,
        "set_input",
        json!({"input":"other","fallback_id":"spare"}),
    )?;
    call_tool(&mut s, "set_input", json!({"input":"mic","gain_db":-5}))?;
    assert_eq!(mic_review(&mut s)?, approval);
    call_tool(&mut s, "set_sends", reviewed_reroute(&approval))?;
    assert_eq!(s.session.inputs[1].sends, [false, true]);
    Ok(())
}

#[test]
fn backup_launch_profile_recall_and_retry_track_the_saved_ids() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let mut initial = backup_fixture();
    crate::session_store::save_to(&path, &initial.session)?;
    let mut s = State::init_from(
        path.clone(),
        std::mem::take(&mut initial.devices),
        Default::default(),
        String::new(),
    );
    s.discovery = crate::discovery::Discovery::noop();
    let original = mic_review(&mut s)?;
    s.save_profile("Original", false)?;
    call_tool(
        &mut s,
        "set_input",
        json!({"input":"mic","fallback_id":"spare"}),
    )?;
    assert_eq!(mic_review(&mut s)?["revision"], 1);
    let spare = s.session.clone();
    s.recall_profile("Original")?;
    let recalled = mic_review(&mut s)?;
    assert_eq!(recalled["revision"], 2);
    assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&original)).is_err());

    std::fs::write(&path, b"invalid")?;
    s.retry_session_load();
    assert!(s.session_store.is_blocked());
    assert_eq!(mic_review(&mut s)?, recalled);
    for session in [&spare, &initial.session] {
        crate::session_store::save_to(&path, session)?;
        s.retry_session_load();
        assert!(!s.session_store.is_blocked() && s.save.is_none());
    }
    let current = mic_review(&mut s)?;
    assert_eq!(current["revision"], 4);
    assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&recalled)).is_err());
    call_tool(&mut s, "set_sends", reviewed_reroute(&current))?;
    Ok(())
}

#[test]
fn backup_full_queue_hides_stale_attribution_and_levels_until_a_fresh_report() -> Result<()> {
    use std::sync::mpsc::{self, TrySendError};

    fn read(s: &mut State) -> Result<(Value, Value)> {
        let mut query = |name: &str, args| {
            let (response, walks) =
                crate::signal::count_topology_checks(|| call_tool(s, name, args));
            assert_eq!(walks, 1, "{name}");
            response
        };
        let status = query("get_status", json!({}))?;
        let signal = query("check_signal", json!({"input":"mic"}))?;
        assert_eq!(status["inputs"][1]["active_source"]["id"], "other");
        let input = &status["inputs"][0];
        assert_eq!(input["id"], "mic");
        assert_eq!(input["fallback"]["id"], "backup");
        assert_eq!(signal["input"], "mic");
        for key in [
            "active_source",
            "using_fallback",
            "why_silent",
            "first_quiet_effect",
        ] {
            assert_eq!(input[key], signal[key], "{key}");
        }
        assert_eq!(signal["routes"][0]["why_silent"], input["why_silent"]);
        Ok((input.clone(), signal))
    }

    let mut s = backup_fixture();
    let (reports, rx) = mpsc::sync_channel(1);
    let mut engine = crate::audio::test_engine_for(&s.session);
    engine.report = rx;
    s.engine = Some(engine);
    let mut worker = crate::audio::Meters::for_session(&s.session);
    let set_levels = |meter: &mut crate::audio::InputMeter, peak| {
        meter.audible = true;
        meter.raw = peak;
        meter.processed = peak;
        meter.stereo.level = [peak; 2];
        meter.peak = peak;
        meter.mono_peak = peak;
    };
    worker.frames = 4 * crate::dsp::N as u64;
    set_levels(&mut worker.inputs[0], 1.);
    reports.try_send(Ok(worker.clone()))?;
    let (primary, signal) = read(&mut s)?;
    assert_eq!(primary["active_source"]["id"], "mic");
    assert_eq!(signal["routes"][0]["signal_present"], true);

    // Each switch is hidden by a single queued report from the old microphone.
    for (backup, id, state, peak) in [
        (true, "backup", "backup", 0.25),
        (false, "mic", "primary", 0.5),
    ] {
        worker.frames += 4 * crate::dsp::N as u64;
        reports.try_send(Ok(worker.clone()))?;
        worker.test_backup(0, backup);
        worker.frames += 4 * crate::dsp::N as u64;
        set_levels(&mut worker.inputs[0], peak);
        assert!(matches!(
            reports.try_send(Ok(worker.clone())),
            Err(TrySendError::Full(_))
        ));
        let (stale, signal) = read(&mut s)?;
        assert_eq!(stale["capture_review"]["state"], "starting");
        assert_eq!(stale["active_source"], Value::Null);
        assert_eq!(stale["using_fallback"], false);
        assert!(stale["peak_db"].is_null());
        assert!(stale["processed_stereo"]["left_db"].is_null());
        assert_eq!(signal["audible"], false);
        for key in [
            "raw_peak_db",
            "processed_peak_db",
            "post_mute_peak_db",
            "first_quiet_effect",
        ] {
            assert!(signal[key].is_null(), "{key}");
        }
        assert_eq!(
            signal["notes"],
            json!(["Waiting for updated meter readings."])
        );
        assert_eq!(signal["why_silent"]["status"], "Updating meters");
        let route = &signal["routes"][0];
        assert_eq!(route["status"], "Updating meters");
        assert_eq!(route["passing"], false);
        assert_eq!(route["signal_present"], false);
        assert!(route["contribution_peak_db"].is_null());

        worker.frames += 4 * crate::dsp::N as u64;
        reports.try_send(Ok(worker.clone()))?;
        let (current, signal) = read(&mut s)?;
        assert_eq!(current["capture_review"]["state"], state);
        assert_eq!(current["active_source"]["id"], id);
        assert_eq!(current["using_fallback"], backup);
        assert_eq!(signal["raw_peak_db"], json!(crate::dsp::readout_db(peak)));
        assert_eq!(signal["routes"][0]["signal_present"], true);
        assert_eq!(signal["why_silent"]["status"], "Signal passing");
        assert_eq!(
            signal["notes"]
                .to_string()
                .contains("Live levels come from backup."),
            backup
        );
    }
    Ok(())
}

#[test]
fn backup_full_queue_hides_a_round_trip_until_a_fresh_report() -> Result<()> {
    use std::sync::mpsc::{self, TrySendError};

    let mut s = backup_fixture();
    let (reports, rx) = mpsc::sync_channel(1);
    let (tx, updates) = mpsc::channel();
    let mut engine = crate::audio::test_engine_for(&s.session);
    engine.report = rx;
    engine.update = tx;
    s.engine = Some(engine);
    let mut worker = crate::audio::Meters::for_session(&s.session);
    worker.frames = 480;
    reports.try_send(Ok(worker.clone()))?;
    let approval = mic_review(&mut s)?;
    assert_eq!(approval["state"], "primary");
    let before = s.session.clone();

    // The only queued report still says primary and predates both switches.
    reports.try_send(Ok(worker.clone()))?;
    for backup in [true, false] {
        worker.test_backup(0, backup);
        assert!(matches!(
            reports.try_send(Ok(worker.clone())),
            Err(TrySendError::Full(_))
        ));
    }
    assert_eq!(worker.inputs[0].capture_changes, 2);
    assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&approval)).is_err());
    assert_eq!(s.meters.inputs[0].capture_changes, 0);
    let waiting = mic_review(&mut s)?;
    assert_eq!(waiting["state"], "starting");
    assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&waiting)).is_err());
    assert!(s.session == before && s.save.is_none() && updates.try_recv().is_err());

    reports.try_send(Ok(worker.clone()))?;
    let current = mic_review(&mut s)?;
    assert_eq!(current["state"], "primary");
    assert_ne!(current["revision"], approval["revision"]);
    assert!(call_tool(&mut s, "set_sends", reviewed_reroute(&approval)).is_err());
    assert!(s.session == before && s.save.is_none() && updates.try_recv().is_err());

    // An unreported switch on another primary must not block this approval.
    worker.test_backup(1, true);
    call_tool(&mut s, "set_sends", reviewed_reroute(&current))?;
    assert_eq!(s.session.inputs[0].sends, [false, true]);
    assert!(*updates.try_recv()?.0 == s.session && updates.try_recv().is_err());
    Ok(())
}

#[test]
fn backup_missing_live_snapshot_blocks_enabling_but_allows_disabling() -> Result<()> {
    let mut s = backup_fixture();
    let _reports = live_reports(&mut s);
    let before = s.session.clone();
    let waiting = mic_review(&mut s)?;
    assert_eq!(waiting["fallback_id"], "backup");
    assert_eq!(waiting["state"], "starting");
    let mut batch = reviewed_reroute(&waiting);
    assert!(call_tool(&mut s, "set_sends", batch.clone()).is_err());
    batch["patches"][1]
        .as_object_mut()
        .unwrap()
        .remove("expected_capture");
    assert!(call_tool(&mut s, "set_sends", batch.clone()).is_err());
    assert!(s.session == before && s.save.is_none());
    batch["patches"].as_array_mut().unwrap().pop();
    call_tool(&mut s, "set_sends", batch)?;
    assert_eq!(s.session.inputs[0].sends, [false, false]);
    Ok(())
}
