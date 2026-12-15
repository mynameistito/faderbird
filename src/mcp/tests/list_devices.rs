use super::*;
use crate::{
    Devices,
    audio::Volume,
    discovery::{DeviceScan, Discovery, ScanGate},
};
use std::time::Instant;

type Response = oneshot::Receiver<Result<Value>>;

pub(super) fn dispatch(s: &mut State, name: &str) -> Response {
    let (tx, rx) = oneshot::channel();
    tools::Tool::parse(name, json!({})).unwrap().dispatch(s, tx);
    rx
}

fn assert_pending(rx: &mut Response) {
    assert!(matches!(
        rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
}

fn poll_until(s: &mut State, done: impl Fn(&State) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        s.poll(0., &mut rune::Tx::default());
        if done(s) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out polling list_devices");
        thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn finish(s: &mut State, mut rx: Response) -> Result<Value> {
    poll_until(s, |s| !s.discovery.active());
    rx.try_recv().expect("completed scan must send its reply")
}

fn scan(id: &str) -> DeviceScan {
    let device = |id: &str, name: &str| Device {
        id: id.into(),
        name: name.into(),
    };
    DeviceScan {
        devices: Devices {
            inputs: vec![device(id, "Desk")],
            apps: vec![device("playing", "Music")],
            paused_apps: vec![device("paused", "Movie")],
            outputs: vec![device("out", "Phones")],
            volumes: [(
                "out".into(),
                Volume {
                    percent: 30.,
                    mute: false,
                },
            )]
            .into(),
            ..Default::default()
        },
        broadcast_detected: true,
    }
}

fn gated_state() -> (State, ScanGate<DeviceScan>, ScanGate<Vec<PathBuf>>) {
    let (devices, device_gate) = ScanGate::pair();
    let (plugins, plugin_gate) = ScanGate::pair();
    let mut s = State::test_state();
    s.discovery = Discovery::with_scanners(devices, plugins);
    s.devices = scan("cached").devices;
    s.plugins = vec!["Cached.vst3".into()];
    (s, device_gate, plugin_gate)
}

#[test]
fn status_and_edits_stay_responsive_until_both_scans_finish() -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    s.error = "Unrelated mixer error".into();
    let mut rx = dispatch(&mut s, "list_devices");
    let device_scan = devices.next();
    let plugin_scan = plugins.next();
    assert_pending(&mut rx);
    assert_eq!(
        dispatch(&mut s, "get_status").try_recv()??["error"],
        s.error
    );
    assert_eq!(s.devices.inputs[0].id, "cached");
    assert_eq!(s.plugins, vec![PathBuf::from("Cached.vst3")]);
    call_tool(
        &mut s,
        "set_playback_volume",
        json!({"output":"out","percent":72,"mute":true}),
    )?;
    device_scan.send(Ok(scan("fresh"))).unwrap();
    poll_until(&mut s, |s| !s.discovery.devices_scanning());
    assert_eq!(s.devices.inputs[0].id, "fresh");
    assert!(s.nv_detected);
    assert_eq!(s.devices.volumes["out"].percent, 72.);
    assert_pending(&mut rx);
    plugin_scan.send(Ok(vec!["Fresh.vst3".into()])).unwrap();
    let loopbacks = if cfg!(all(windows, not(feature = "portable"))) {
        json!([{"id":"loopback:out","name":"Playback · Phones"}])
    } else {
        json!([])
    };
    assert_eq!(
        finish(&mut s, rx)?,
        json!({
            "microphones": [{"id":"fresh","name":"Desk"}],
            "applications": [{"id":"playing","name":"Music"}],
            "paused_applications": [{"id":"paused","name":"Movie"}],
            "playback": [{"id":"out","name":"Phones"}],
            "loopbacks": loopbacks,
            "volumes": {"out":{"percent":72.0,"mute":true}},
            "virtual_microphone": cfg!(windows).then(Device::virtual_mic),
            "plugins": ["Fresh.vst3"],
        })
    );
    assert_eq!(s.error, "Unrelated mixer error");
    Ok(())
}

#[test]
fn missing_volume_reads_keep_edits_only_for_outputs_still_present() -> Result<()> {
    for mcp in [false, true] {
        let (mut s, devices, plugins) = gated_state();
        s.devices.outputs.push(Device {
            id: "gone".into(),
            name: "Dock".into(),
        });
        s.devices
            .volumes
            .insert("gone".into(), s.devices.volumes["out"]);
        let rx = if mcp {
            Some(dispatch(&mut s, "list_devices"))
        } else {
            s.refresh_devices();
            None
        };
        let release = devices.next();
        for id in ["out", "gone"] {
            if mcp {
                call_tool(
                    &mut s,
                    "set_playback_volume",
                    json!({"output":id,"percent":64,"mute":true}),
                )?;
            } else {
                s.set_volume(id.into(), Some(64.), Some(true))?;
            }
        }
        let mut partial = scan("fresh");
        partial.devices.volumes.clear();
        release.send(Ok(partial)).unwrap();
        let expected = json!({"out":{"percent":64.0,"mute":true}});
        if let Some(rx) = rx {
            plugins.next().send(Ok(vec![])).unwrap();
            assert_eq!(finish(&mut s, rx)?["volumes"], expected);
        } else {
            poll_until(&mut s, |s| !s.discovery.active());
            plugins.assert_idle();
        }
        assert_eq!(json!(s.devices.volumes), expected);
        let level = call_tool(
            &mut s,
            "set_playback_volume",
            json!({"output":"out","mute":false}),
        )?;
        assert_eq!(level, json!({"percent":64.0,"mute":false}));
        assert!(s.set_volume("gone".into(), None, Some(false)).is_err());
    }
    Ok(())
}

fn fail_second_volume_change(s: &mut State, readable: bool) {
    let mut live = s.devices.volumes["out"];
    s.test_workers.as_mut().unwrap().volume = Some(Box::new(move |id, percent, mute| {
        assert_eq!(id, "out");
        match (percent, mute) {
            (Some(_), Some(true)) => {
                live.mute = true;
                anyhow::bail!("level failed");
            }
            (Some(value), Some(false)) => {
                live.percent = value.round();
                anyhow::bail!("unmute failed");
            }
            (Some(value), None) => live.percent = value.round(),
            (None, Some(value)) => live.mute = value,
            (None, None) => anyhow::ensure!(readable, "readback failed"),
        }
        Ok(live)
    }));
}

#[test]
fn volume_toggle_uses_the_live_mute_after_a_failed_level_write() -> Result<()> {
    run_confirmation_test(|| {
        let mut s = State::test_state();
        s.tab = 1;
        s.devices = scan("mic").devices;
        fail_second_volume_change(&mut s, true);
        let mut rt = action_runtime(s);
        let err = call_tool(
            &mut rt.state,
            "set_playback_volume",
            json!({"output":"out", "percent":70, "mute":true}),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "level failed");
        assert_eq!(
            json!(rt.state.devices.volumes["out"]),
            json!({"percent":30.0,"mute":true})
        );
        rt.click("volumeMuteout");
        assert_eq!(
            rt.state.volume_calls.as_deref().unwrap(),
            &[
                ("out".into(), Some(70.), Some(true)),
                ("out".into(), None, None),
                ("out".into(), None, Some(false)),
            ]
        );
        assert!(!rt.state.devices.volumes["out"].mute);
        Ok(())
    })
}

fn check_failed_unmute(readable: bool) -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    let snapshot = |percent| {
        let mut scan = scan("mic");
        let devices = &mut scan.devices;
        devices.outputs.push(Device {
            id: "other".into(),
            name: "Dock".into(),
        });
        devices
            .volumes
            .insert("other".into(), devices.volumes["out"]);
        devices.volumes.insert(
            "out".into(),
            Volume {
                percent,
                mute: true,
            },
        );
        scan
    };
    s.devices = snapshot(30.).devices;
    fail_second_volume_change(&mut s, readable);
    s.session.add_bus(s.devices.outputs[0].clone());
    s.session
        .inputs
        .push(Channel::new(s.devices.inputs[0].clone(), 1));
    let _reports = live_reports(&mut s);
    call_tool(
        &mut s,
        "preview_preset",
        json!({"input":"mic","name":"Busy room"}),
    )?;
    let preview = s.active_preset_preview().unwrap().clone();
    let before = s.session.clone();
    let edit = s.engine.as_ref().unwrap().edit;
    let (tx, updates) = std::sync::mpsc::channel();
    s.live_sink = Some(tx);
    let rx = dispatch(&mut s, "list_devices");
    let release = devices.next();
    // A prior successful edit must also be superseded by the new evidence.
    s.set_volume("out".into(), Some(45.), None)?;
    let err = call_tool(
        &mut s,
        "set_playback_volume",
        json!({"output":"out", "percent":63.4, "mute":false}),
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "unmute failed");
    let mut expected = json!({"other":{"percent":30.0,"mute":false}});
    if readable {
        expected["out"] = json!({"percent":63.0,"mute":true});
    }
    assert_eq!(json!(s.devices.volumes), expected);
    release.send(Ok(snapshot(30.))).unwrap();
    plugins.next().send(Ok(vec![])).unwrap();
    assert_eq!(finish(&mut s, rx)?["volumes"], expected);
    assert_eq!(json!(s.devices.volumes), expected);
    if !readable {
        assert!(s.set_volume("out".into(), None, Some(false)).is_err());
        let rx = dispatch(&mut s, "list_devices");
        devices.next().send(Ok(snapshot(63.))).unwrap();
        plugins.next().send(Ok(vec![])).unwrap();
        expected["out"] = json!({"percent":63.0,"mute":true});
        assert_eq!(finish(&mut s, rx)?["volumes"], expected);
    }
    let retry = call_tool(
        &mut s,
        "set_playback_volume",
        json!({"output":"out","mute":false}),
    )?;
    assert_eq!(retry, json!({"percent":63.0,"mute":false}));
    assert_eq!(
        s.volume_calls.as_deref().unwrap(),
        &[
            ("out".into(), Some(45.), None),
            ("out".into(), Some(63.4), Some(false)),
            ("out".into(), None, None),
            ("out".into(), None, Some(false)),
        ]
    );
    assert!(s.session == before && s.save.is_none());
    assert!(s.active_preset_preview() == Some(&preview));
    assert_eq!(s.engine.as_ref().unwrap().edit, edit);
    assert!(updates.try_recv().is_err());
    Ok(())
}

#[test]
fn volume_after_failed_unmute_supersedes_an_older_scan() -> Result<()> {
    check_failed_unmute(true)
}

#[test]
fn volume_with_failed_readback_stays_unknown_until_a_fresh_scan() -> Result<()> {
    check_failed_unmute(false)
}

#[test]
fn later_callers_share_one_fresh_pair_and_canceled_callers_are_pruned() -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    s.refresh_devices();
    s.refresh_plugins();
    let old_devices = devices.next();
    let old_plugins = plugins.next();

    let mut first = dispatch(&mut s, "list_devices");
    let first_devices = devices.next();
    let first_plugins = plugins.next();
    let mut later: Vec<_> = (0..8).map(|_| dispatch(&mut s, "list_devices")).collect();
    drop(dispatch(&mut s, "list_devices"));
    first_plugins.send(Ok(vec!["One.vst3".into()])).unwrap();
    poll_until(&mut s, |s| !s.discovery.plugins_scanning());
    assert_pending(&mut first);
    assert_eq!(s.mcp.next_device_replies.len(), later.len());
    later.push(dispatch(&mut s, "list_devices"));
    devices.assert_idle();
    plugins.assert_idle();

    first_devices.send(Ok(scan("one"))).unwrap();
    poll_until(&mut s, |s| s.devices.inputs[0].id == "one");
    let data = first.try_recv()??;
    assert_eq!(data["microphones"][0]["id"], "one");
    assert_eq!(data["plugins"], json!(["One.vst3"]));
    let next_devices = devices.next();
    let next_plugins = plugins.next();
    for rx in &mut later {
        assert_pending(rx);
    }
    next_devices.send(Ok(scan("two"))).unwrap();
    next_plugins.send(Ok(vec!["Two.vst3".into()])).unwrap();
    poll_until(&mut s, |s| {
        !s.discovery.devices_scanning() && !s.discovery.plugins_scanning()
    });
    for mut rx in later {
        let data = rx.try_recv()??;
        assert_eq!(data["microphones"][0]["id"], "two");
        assert_eq!(data["plugins"], json!(["Two.vst3"]));
    }
    assert!(s.mcp.device_replies.is_empty());
    assert!(s.mcp.next_device_replies.is_empty());

    // Neither batch needed the older UI workers, even with both slots occupied.
    old_devices
        .send(Err(anyhow::anyhow!("stale failure")))
        .unwrap();
    old_plugins.send(Ok(vec!["Old.vst3".into()])).unwrap();
    poll_until(&mut s, |s| !s.discovery.active());
    assert!(s.discovery.devices_error().is_none());
    assert_eq!(s.devices.inputs[0].id, "two");
    assert_eq!(s.plugins, vec![PathBuf::from("Two.vst3")]);
    devices.assert_idle();
    plugins.assert_idle();
    Ok(())
}

#[test]
fn canceled_batches_do_not_launch_unneeded_scans() {
    let (mut s, devices, plugins) = gated_state();
    let first = dispatch(&mut s, "list_devices");
    let current_devices = devices.next();
    let current_plugins = plugins.next();
    let next = dispatch(&mut s, "list_devices");
    drop((first, next));
    s.poll(0., &mut rune::Tx::default());
    assert!(s.mcp.device_replies.is_empty());
    assert!(s.mcp.next_device_replies.is_empty());
    current_devices.send(Ok(scan("one"))).unwrap();
    current_plugins.send(Ok(vec![])).unwrap();
    poll_until(&mut s, |s| !s.discovery.active());
    devices.assert_idle();
    plugins.assert_idle();
}

#[test]
fn cancel_releases_devices_while_plugins_are_blocked() -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    s.refresh_devices();
    s.refresh_plugins();
    let old_devices = devices.next();
    let old_plugins = plugins.next();
    let canceled = dispatch(&mut s, "list_devices");
    let blocked = plugins.next();
    devices.next().send(Ok(scan("first"))).unwrap();
    poll_until(&mut s, |s| s.devices.inputs[0].id == "first");
    let mut queued = dispatch(&mut s, "list_devices");
    drop(canceled);
    s.poll(0., &mut rune::Tx::default());

    s.refresh_devices();
    devices.next().send(Ok(scan("manual"))).unwrap();
    poll_until(&mut s, |s| s.devices.inputs[0].id == "manual");
    let mut later = dispatch(&mut s, "list_devices");
    assert_pending(&mut queued);
    assert_pending(&mut later);
    devices.assert_idle();
    plugins.assert_idle();

    blocked.send(Ok(vec!["First.vst3".into()])).unwrap();
    poll_until(&mut s, |s| s.mcp.device_replies.len() == 2);
    devices.next().send(Ok(scan("fresh"))).unwrap();
    plugins.next().send(Ok(vec!["Fresh.vst3".into()])).unwrap();
    poll_until(&mut s, |s| s.mcp.device_replies.is_empty());
    for mut rx in [queued, later] {
        let data = rx.try_recv()??;
        assert_eq!(data["microphones"][0]["id"], "fresh");
        assert_eq!(data["plugins"], json!(["Fresh.vst3"]));
    }
    old_devices.send(Ok(scan("old"))).unwrap();
    old_plugins.send(Ok(vec!["Old.vst3".into()])).unwrap();
    poll_until(&mut s, |s| !s.discovery.active());
    assert_eq!(s.devices.inputs[0].id, "fresh");
    assert_eq!(s.plugins, vec![PathBuf::from("Fresh.vst3")]);
    devices.assert_idle();
    plugins.assert_idle();
    Ok(())
}

#[test]
fn cancel_releases_queued_plugins_while_devices_are_blocked() -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    let mut canceled = dispatch(&mut s, "list_devices");
    let blocked = devices.next();
    plugins.next().send(Ok(vec!["First.vst3".into()])).unwrap();
    poll_until(&mut s, |s| !s.discovery.plugins_scanning());
    s.refresh_plugins();
    s.poll(0., &mut rune::Tx::default());
    plugins.assert_idle();
    assert_pending(&mut canceled);
    drop(canceled);
    // One tick observes the cancellation, the next services the UI queue.
    s.poll(0., &mut rune::Tx::default());
    s.poll(0., &mut rune::Tx::default());
    plugins.next().send(Ok(vec!["Manual.vst3".into()])).unwrap();
    poll_until(&mut s, |s| !s.discovery.plugins_scanning());
    assert_eq!(s.plugins, vec![PathBuf::from("Manual.vst3")]);

    let mut later = dispatch(&mut s, "list_devices");
    assert_pending(&mut later);
    devices.assert_idle();
    plugins.assert_idle();
    blocked.send(Ok(scan("first"))).unwrap();
    poll_until(&mut s, |s| !s.mcp.device_replies.is_empty());
    devices.next().send(Ok(scan("fresh"))).unwrap();
    plugins.next().send(Ok(vec!["Fresh.vst3".into()])).unwrap();
    let data = finish(&mut s, later)?;
    assert_eq!(data["microphones"][0]["id"], "fresh");
    assert_eq!(data["plugins"], json!(["Fresh.vst3"]));
    devices.assert_idle();
    plugins.assert_idle();
    Ok(())
}

#[test]
fn queued_pair_waits_for_capacity_and_drains_both_superseded_ui_scans() -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    s.refresh_devices();
    let old = devices.next();
    let canceled = dispatch(&mut s, "list_devices");
    let blocked = plugins.next();
    devices.next().send(Ok(scan("first"))).unwrap();
    poll_until(&mut s, |s| !s.discovery.devices_scanning());
    drop(canceled);
    s.poll(0., &mut rune::Tx::default());
    s.refresh_devices();
    let manual = devices.next();
    let mut later = dispatch(&mut s, "list_devices");
    blocked.send(Ok(vec![])).unwrap();
    poll_until(&mut s, |s| !s.discovery.plugins_scanning());
    assert_pending(&mut later);
    devices.assert_idle();
    plugins.assert_idle();

    // The older worker frees a slot while the manual scan is still running.
    old.send(Ok(scan("obsolete"))).unwrap();
    poll_until(&mut s, |s| !s.mcp.device_replies.is_empty());
    assert_eq!(s.devices.inputs[0].id, "first");
    devices.next().send(Ok(scan("fresh"))).unwrap();
    plugins.next().send(Ok(vec!["Fresh.vst3".into()])).unwrap();
    poll_until(&mut s, |s| s.mcp.device_replies.is_empty());
    let data = later.try_recv()??;
    assert_eq!(data["microphones"][0]["id"], "fresh");
    assert_eq!(data["plugins"], json!(["Fresh.vst3"]));
    manual.send(Ok(scan("manual"))).unwrap();
    poll_until(&mut s, |s| !s.discovery.active());
    assert_eq!(s.devices.inputs[0].id, "fresh");
    devices.assert_idle();
    plugins.assert_idle();
    Ok(())
}

#[test]
fn failures_preserve_each_cache_prefer_device_errors_and_allow_retry() -> Result<()> {
    let (mut s, devices, plugins) = gated_state();
    s.error = "Unrelated mixer error".into();
    let rx = dispatch(&mut s, "list_devices");
    devices
        .next()
        .send(Err(anyhow::anyhow!("device failed")))
        .unwrap();
    plugins.next().send(Ok(vec!["One.vst3".into()])).unwrap();
    assert_eq!(finish(&mut s, rx).unwrap_err().to_string(), "device failed");
    assert_eq!(s.devices.inputs[0].id, "cached");
    assert_eq!(s.plugins, vec![PathBuf::from("One.vst3")]);

    let rx = dispatch(&mut s, "list_devices");
    devices.next().send(Ok(scan("two"))).unwrap();
    plugins
        .next()
        .send(Err(anyhow::anyhow!("plugin failed")))
        .unwrap();
    assert_eq!(finish(&mut s, rx).unwrap_err().to_string(), "plugin failed");
    assert_eq!(s.devices.inputs[0].id, "two");
    assert_eq!(s.plugins, vec![PathBuf::from("One.vst3")]);

    let mut rx = dispatch(&mut s, "list_devices");
    plugins
        .next()
        .send(Err(anyhow::anyhow!("plugins first")))
        .unwrap();
    poll_until(&mut s, |s| !s.discovery.plugins_scanning());
    assert_pending(&mut rx);
    devices
        .next()
        .send(Err(anyhow::anyhow!("devices last")))
        .unwrap();
    assert_eq!(finish(&mut s, rx).unwrap_err().to_string(), "devices last");
    assert_eq!(s.discovery.devices_error(), Some("devices last"));
    assert_eq!(s.discovery.plugins_error(), Some("plugins first"));
    assert_eq!(s.devices.inputs[0].id, "two");
    assert_eq!(s.plugins, vec![PathBuf::from("One.vst3")]);
    assert_eq!(s.error, "Unrelated mixer error");

    let rx = dispatch(&mut s, "list_devices");
    devices.next().send(Ok(scan("retry"))).unwrap();
    plugins.next().send(Ok(vec!["Retry.vst3".into()])).unwrap();
    let data = finish(&mut s, rx)?;
    assert_eq!(data["microphones"][0]["id"], "retry");
    assert_eq!(data["plugins"], json!(["Retry.vst3"]));
    assert!(s.discovery.devices_error().is_none());
    assert!(s.discovery.plugins_error().is_none());
    assert_eq!(s.error, "Unrelated mixer error");
    Ok(())
}

#[test]
fn disconnected_worker_releases_the_batch_for_retry() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut s = State::test_state();
    let fail = AtomicBool::new(true);
    s.discovery = Discovery::with_scanners(
        || Ok(scan("fresh")),
        move || {
            assert!(
                !fail.swap(false, Ordering::SeqCst),
                "simulated worker panic"
            );
            Ok(vec![])
        },
    );
    let rx = dispatch(&mut s, "list_devices");
    assert_eq!(
        finish(&mut s, rx).unwrap_err().to_string(),
        "VST3 scan stopped. Try again."
    );
    assert!(s.mcp.device_replies.is_empty());
    let rx = dispatch(&mut s, "list_devices");
    assert_eq!(finish(&mut s, rx)?["microphones"][0]["id"], "fresh");
    Ok(())
}
