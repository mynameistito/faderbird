use super::*;

fn persistence_devices(mic_id: &str) -> crate::Devices {
    crate::Devices {
        inputs: vec![Device {
            id: mic_id.into(),
            name: "USB mic".into(),
        }],
        outputs: vec![Device {
            id: "phones".into(),
            name: "Headphones".into(),
        }],
        ..Default::default()
    }
}

fn desk_session() -> Session {
    let devices = persistence_devices("mic-a");
    let mut session = Session::default();
    session.add_bus(devices.outputs[0].clone());
    let mut mic = Channel::new(devices.inputs[0].clone(), 1);
    mic.gain = -3.;
    mic.sends[0] = true;
    mic.send_gain[0] = -4.;
    session.inputs.push(mic);
    session
}

fn open_persistence_session(path: &std::path::Path, mic_id: &str) -> State {
    State::init_from(
        path.to_owned(),
        persistence_devices(mic_id),
        Default::default(),
        String::new(),
    )
}

fn assert_desk_mix(status: &Value) {
    let mic = &status["inputs"][0];
    assert_eq!(mic["id"], "mic-a");
    assert_eq!(mic["gain_db"], -3.);
    assert_eq!(status["outputs"][0]["id"], "phones");
    assert_eq!(mic["send_gain_db"]["phones"], -4.);
    assert_eq!(mic["sends"], json!(["phones"]));
}

#[test]
fn persistence_flow_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    crate::session_store::save_to(&path, &desk_session())?;
    let mut s = open_persistence_session(&path, "mic-a");
    let saved = call_tool(&mut s, "save_profile", json!({"name":"Desk"}))?;
    assert_eq!(saved["name"], "Desk");
    let initial = call_tool(&mut s, "get_status", json!({}))?;
    assert_desk_mix(&initial);
    assert_eq!(initial["autosave"]["state"], "idle");
    assert!(s.save.is_none());

    let input = call_tool(&mut s, "set_input", json!({"input":"mic-a","gain_db":-9}))?;
    assert_eq!(input["autosave"]["state"], "pending");
    assert!(s.save.is_some());
    let send = call_tool(
        &mut s,
        "set_send",
        json!({"input":"mic-a","output":"phones","enabled":false,"gain_db":-8}),
    )?;
    assert_eq!(send["autosave"]["state"], "pending");
    let edited = s.session.clone();
    let deadline = s.save.expect("pending autosave after set_send");
    assert!(
        call_tool(
            &mut s,
            "set_send",
            json!({"input":"mic-a","output":"phones","enabled":true,"gain_db":13}),
        )
        .is_err()
    );
    assert!(s.session == edited);
    assert_eq!(s.save, Some(deadline));
    drop(s);

    let mut s = open_persistence_session(&path, "mic-b");
    let status = call_tool(&mut s, "get_status", json!({}))?;
    let mic = &status["inputs"][0];
    assert_eq!(mic["id"], "mic-a");
    assert_eq!(mic["replacement_candidate"]["id"], "mic-b");
    assert_eq!(mic["gain_db"], -9.);
    assert_eq!(status["outputs"][0]["id"], "phones");
    assert_eq!(mic["send_gain_db"]["phones"], -8.);
    assert_eq!(mic["sends"], json!([]));
    assert_eq!(status["running"], false);
    assert_eq!(status["stopping"], false);
    assert_eq!(status["autosave"]["state"], "idle");

    let desk = call_tool(&mut s, "list_profiles", json!({"name":"Desk"}))?;
    assert_eq!(desk["profiles"], json!(["Desk"]));
    assert_eq!(desk["review"]["missing_sources"], 1);
    assert_eq!(desk["review"]["sources"][0]["gain"], -3.);
    assert_eq!(desk["review"]["destinations"][0]["send_count"], 1);
    assert!(s.save.is_none());
    let recalled = call_tool(
        &mut s,
        "recall_profile",
        json!({"name":"Desk","confirm":true}),
    )?;
    assert_desk_mix(&recalled);
    assert_eq!(recalled["autosave"]["state"], "pending");
    assert!(s.save.is_some());
    drop(s);

    let mut s = open_persistence_session(&path, "mic-b");
    let status = call_tool(&mut s, "get_status", json!({}))?;
    assert_desk_mix(&status);
    assert_eq!(status["autosave"]["state"], "idle");
    let reopened = call_tool(&mut s, "list_profiles", json!({"name":"Desk"}))?;
    assert_eq!(reopened, desk);
    assert!(crate::profiles::matches_session(&s.session)(
        s.profiles.find("Desk").unwrap()
    ));
    Ok(())
}

#[test]
fn persistence_flow_repair() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let broken = b"{\"inputs\":[";
    fs::write(&path, broken)?;
    let edit_blocked = || -> Result<State> {
        let mut s = open_persistence_session(&path, "mic-b");
        assert!(s.session_store.is_blocked());
        let edit = call_tool(&mut s, "set_input", json!({"input":"mic-b","gain_db":-9}))?;
        assert_eq!(edit["inputs"][0]["id"], "mic-b");
        assert_eq!(edit["inputs"][0]["gain_db"], -9.);
        assert_eq!(edit["autosave"]["state"], "paused");
        assert_eq!(edit["autosave"]["pending"], false);
        assert!(s.save.is_none());
        Ok(s)
    };
    drop(edit_blocked()?);
    assert_eq!(fs::read(&path)?, broken);

    let mut s = edit_blocked()?;
    // Compact JSON makes even a rewrite of the same mix by autosave detectable.
    let repaired = serde_json::to_vec(&desk_session())?;
    fs::write(&path, &repaired)?;
    s.retry_session_load();
    let status = call_tool(&mut s, "get_status", json!({}))?;
    assert_desk_mix(&status);
    assert_eq!(status["autosave"]["state"], "idle");
    assert!(!s.session_store.is_blocked());
    assert!(s.save.is_none());
    drop(s);
    assert_eq!(fs::read(&path)?, repaired);
    Ok(())
}
