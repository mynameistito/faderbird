use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::time::Duration;
const URL: &str = "http://127.0.0.1:18100/gateway";
pub fn detected() -> bool {
    cfg!(windows)
        && (std::path::Path::new(
            r"C:\Program Files\NVIDIA Corporation\NVIDIA Broadcast\NvBroadcastMCP.exe",
        )
        .is_file()
            || std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], 18100)),
                Duration::from_millis(100),
            )
            .is_ok())
}
#[derive(Default, Clone)]
pub struct Broadcast {
    pub devices: Value,
    pub state: Value,
    pub transport: String,
}
pub enum Action {
    Refresh,
    Effect(String, bool, Value),
    Device(String, String),
    Resolution(String, Value),
}
impl Broadcast {
    pub fn mix_device(&self) -> Option<&Value> {
        self.devices["microphones"].as_array()?.iter().find(|d| {
            d["name"].as_str().is_some_and(|n| {
                n.contains(crate::microphone::NAME) && !n.contains("System Default")
            })
        })
    }
    pub fn through_mix(&self) -> bool {
        self.mix_device().is_some_and(|d| d["active"] == true)
    }
}
struct Client(ureq::Agent);
impl Client {
    fn open() -> Result<Self> {
        let mut client = Self(
            ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(4)))
                .build()
                .into(),
        );
        client.rpc("initialize",json!({"protocolVersion":"2025-06-18","clientInfo":{"name":"Faderbird","version":env!("CARGO_PKG_VERSION")},"capabilities":{}}),1)?;
        client.rpc("notifications/initialized", json!({}), 0)?;
        Ok(client)
    }
    fn rpc(&mut self, method: &str, params: Value, id: u32) -> Result<Value> {
        let mut req = json!({"jsonrpc":"2.0","method":method,"params":params});
        if id != 0 {
            req["id"] = json!(id)
        }
        let response: Value = {
            let mut r = self
                .0
                .post(URL)
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2025-06-18")
                .send_json(&req)?;
            if id == 0 {
                return Ok(Value::Null);
            }
            let body = r.body_mut().read_to_string()?;
            serde_json::from_str(&body).or_else(|_| {
                body.lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .find_map(|l| {
                        serde_json::from_str::<Value>(l)
                            .ok()
                            .filter(|v| v["id"] == id)
                    })
                    .context("Invalid Broadcast response")
            })?
        };
        if let Some(err) = response.get("error") {
            bail!("{}", err["message"])
        }
        ensure!(response["id"] == id, "Unexpected response ID");
        Ok(response["result"].clone())
    }
    fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        let res = self.rpc("tools/call", json!({"name":name,"arguments":args}), 2)?;
        let msg = res["content"][0]["text"]
            .as_str()
            .unwrap_or("Broadcast request failed");
        ensure!(res["isError"] != true, "{msg}");
        if let Some(v) = res.get("structuredContent") {
            return Ok(v.clone());
        }
        Ok(serde_json::from_str(msg).unwrap_or_else(|_| json!({"message":msg})))
    }
}
pub fn conflicts(id: &str) -> &'static [&'static str] {
    match id {
        "studio_voice" => &["noise_removal", "room_echo_removal"],
        "room_echo_removal" | "noise_removal" => &["studio_voice"],
        "background_blur" => &["background_replace", "background_remove"],
        "background_replace" => &["background_blur", "background_remove"],
        "background_remove" => &["background_blur", "background_replace"],
        _ => &[],
    }
}
fn edit_effect(state: &Value, id: &str, on: bool, p: Value) -> Value {
    let mut changes = vec![];
    if on {
        for other in conflicts(id) {
            if ["microphone", "camera"]
                .iter()
                .any(|k| state[*k][*other]["enabled"] == true)
            {
                changes.push(json!({"effectId":other,"enabled":false}))
            }
        }
    }
    let mut change = json!({"effectId":id,"enabled":on});
    if on && !p.is_null() {
        change["params"] = p
    }
    changes.push(change);
    json!({"effects":changes})
}
fn validate_target(cached: &Broadcast, fresh: &Value, kind: &str, id: &str) -> Result<()> {
    let key = format!("{kind}s");
    let device = fresh[&key]
        .as_array()
        .and_then(|list| list.iter().find(|d| d["id"] == id))
        .context("Device disconnected")?;
    if kind == "microphone" {
        let name = device["name"].as_str().context("Unknown microphone")?;
        ensure!(
            cached.devices[&key]
                .as_array()
                .is_some_and(|list| list.iter().any(|d| d["id"] == id && d["name"] == name)),
            "Microphone changed. Refresh Broadcast before switching."
        );
    }
    Ok(())
}
pub fn request(mut data: Broadcast, action: Action) -> Result<Broadcast> {
    let mut client = Client::open()?;
    data.transport = "HTTP".into();
    match action {
        Action::Refresh => {
            data.devices = client.call("list_devices", json!({}))?;
            data.state = client.call("get_broadcast_state", json!({}))?;
        }
        Action::Effect(id, on, params) => {
            let result = client.call("set_effects", edit_effect(&data.state, &id, on, params))?;
            for key in ["camera", "microphone", "speaker"] {
                let state = if result["state"][key].is_object() {
                    &result["state"][key]
                } else {
                    &result[key]
                };
                if let Some(entries) = state.as_object() {
                    for (k, v) in entries {
                        data.state[key][k] = v.clone()
                    }
                }
            }
            ensure!(
                result["skippedEffects"]
                    .as_array()
                    .is_none_or(Vec::is_empty),
                "Broadcast skipped an effect. Refresh to check compatibility."
            );
            let found = ["camera", "microphone", "speaker"]
                .into_iter()
                .find(|k| data.state[*k][&id].is_object())
                .context("Unknown effect")?;
            if !result["state"][found][&id].is_object() && !result[found][&id].is_object() {
                bail!("Change sent. Refresh for current settings.")
            }
            ensure!(
                data.state[found][&id]["enabled"] == on,
                "Broadcast declined this change. Refresh for current settings."
            );
        }
        Action::Device(kind, id) => {
            let devices = client.call("list_devices", json!({}))?;
            validate_target(&data, &devices, &kind, &id)?;
            let r = client.call("set_active_device", json!({"kind":kind,"deviceId":id}))?;
            ensure!(
                !r["frameRateOptions"].is_array(),
                "Choose a frame rate in Broadcast"
            );
            data.devices = client.call("list_devices", json!({}))?;
            ensure!(
                data.devices[format!("{kind}s")]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|d| d["id"] == id && d["active"] == true)),
                "Broadcast did not confirm this device. Refresh to check."
            );
            data.state = client.call("get_broadcast_state", json!({}))?;
        }
        Action::Resolution(id, size) => {
            client.call("set_camera_resolution",json!({"deviceId":id,"width":size["width"],"height":size["height"],"frameRate":size["frameRate"]}))?;
            if let Some(camera) = data.devices["cameras"]
                .as_array_mut()
                .and_then(|v| v.iter_mut().find(|x| x["id"] == id))
            {
                camera["currentResolution"] = size
            }
        }
    }
    Ok(data)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changed_default_is_rejected_before_switch() {
        let cached = Broadcast {
            devices: json!({"microphones":[{"id":"default","name":"System Default < C-1U >"}]}),
            ..Default::default()
        };
        let fresh =
            json!({"microphones":[{"id":"default","name":"System Default < Faderbird Mic >"}]});
        assert!(validate_target(&cached, &fresh, "microphone", "default").is_err());
        assert!(validate_target(&cached, &cached.devices, "microphone", "default").is_ok());
    }
    #[test]
    fn explicit_mic_is_distinct_from_default_alias() {
        let b = Broadcast {
            devices: json!({"microphones":[{"id":"default","name":"System Default < Microphone (Faderbird Mic) >","active":true},{"id":"mix","name":"Microphone (Faderbird Mic)","active":false}]}),
            ..Default::default()
        };
        assert_eq!(b.mix_device().unwrap()["id"], "mix");
        assert!(!b.through_mix());
    }
    #[test]
    fn studio_conflict() {
        let req = edit_effect(
            &json!({"microphone":{"studio_voice":{"enabled":true}}}),
            "noise_removal",
            true,
            json!({"strength":0.6}),
        );
        assert_eq!(req["effects"][0]["enabled"], false);
        assert_eq!(req["effects"][1]["effectId"], "noise_removal");
    }
    #[test]
    #[ignore = "requires local NVIDIA Broadcast"]
    fn live() {
        let s = request(Broadcast::default(), Action::Refresh).unwrap();
        assert_eq!(s.transport, "HTTP");
        assert!(s.state["microphone"]["studio_voice"]["enabled"].is_boolean());
        assert!(s.devices["microphones"].is_array());
    }
}
