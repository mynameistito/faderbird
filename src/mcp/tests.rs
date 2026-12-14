use super::*;
use crate::{Channel, Device, Fx, ui};
use serde_json::json;
use std::time::Duration;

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
        let (tx, rx) = oneshot::channel();
        tools::Tool::parse(name, args)?.dispatch(&mut state, tx);
        state.save = None;
        rx.blocking_recv()?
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
    let path = std::env::temp_dir().join(format!("voxarc-mcp-test-{}.json", std::process::id()));
    let mut server = Control {
        handle: Some(app.handle()),
        port: TextEdit::new(free_port().to_string()),
        ..Default::default()
    };
    server.configure(true, false, &path)?;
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
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 35);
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
    server.configure(false, false, &path)?;
    assert!(request(&server.url()).send_json(&list).is_err());
    let saved: Config = serde_json::from_slice(&fs::read(&path)?)?;
    assert!(!saved.enabled);
    assert_eq!(saved.port, server.config.port);
    fs::remove_file(path)?;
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
    let mut call = |name: &str, args: Value| {
        let (tx, rx) = oneshot::channel();
        tools::Tool::parse(name, args)?.dispatch(&mut s, tx);
        s.save = None;
        rx.blocking_recv()?
    };
    let status = call("get_status", json!({}))?;
    assert_eq!(status["inputs"][0]["processed_stereo"]["left_db"], 0.);
    assert!(status["inputs"][0]["processed_stereo"]["right_db"].is_null());
    assert_eq!(status["outputs"][0]["stereo"]["right_hold_db"], 0.);
    assert_eq!(status["inputs"][0]["replacement_candidate"]["id"], "new");
    call("save_profile", json!({"name":"Desk"}))?;
    assert!(call("save_profile", json!({"name":"Desk"})).is_err());
    assert_eq!(
        call("list_profiles", json!({"name":"Desk"}))?["review"]["missing_sources"],
        1
    );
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
    call("recall_profile", json!({"name":"Desk","confirm":true}))?;
    let restored = call(
        "replace_input",
        json!({"input":"old","replacement":"new","restore_sends":true}),
    )?;
    assert_eq!(restored["inputs"][0]["sends"], json!(["voxarc:mic"]));
    assert!(call("delete_profile", json!({"name":"Desk","confirm":false})).is_err());
    call("delete_profile", json!({"name":"Desk","confirm":true}))?;
    assert_eq!(call("list_profiles", json!({}))?["profiles"], json!([]));
    Ok(())
}
