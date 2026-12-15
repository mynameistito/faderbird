//! Console client. Faderbird's stdio bridge owns authentication and port discovery.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
};

fn desktop_exe() -> Result<PathBuf> {
    let cli = env::current_exe()?;
    #[cfg(windows)]
    {
        let name = cli.file_name().context("Missing Faderbird command name")?;
        if name.eq_ignore_ascii_case("faderbird-cli.exe") {
            return Ok(cli.with_file_name("Faderbird.exe"));
        }
        ensure!(
            name.eq_ignore_ascii_case("faderbird.exe"),
            "Run the installed faderbird command or the bundled faderbird-cli.exe"
        );
        Ok(
            PathBuf::from(env::var_os("LOCALAPPDATA").context("Local app data unavailable")?)
                .join(r"Programs\Faderbird\Faderbird.exe"),
        )
    }
    #[cfg(unix)]
    Ok(cli.with_file_name("faderbird"))
}

struct Client {
    child: Child,
    reader: BufReader<ChildStdout>,
    id: u64,
    tools: Vec<Value>,
}
impl Drop for Client {
    fn drop(&mut self) {
        self.child.stdin.take();
        let _ = self.child.wait();
    }
}
impl Client {
    fn open() -> Result<Self> {
        let mut child = Command::new(desktop_exe()?)
            .arg("--mcp-stdio")
            .stdout(Stdio::piped())
            .stdin(Stdio::piped())
            .spawn()
            .context("Install the Faderbird desktop app first")?;
        let reader = BufReader::new(child.stdout.take().context("Missing MCP pipe")?);
        let mut client = Self {
            child,
            reader,
            id: 0,
            tools: Vec::new(),
        };
        client.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"faderbird","version":env!("CARGO_PKG_VERSION")}}))?;
        client.rpc("notifications/initialized", json!({}))?;
        client.tools =
            serde_json::from_value(client.rpc("tools/list", json!({}))?["tools"].take())?;
        Ok(client)
    }
    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        let mut msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        let notification = method.starts_with("notifications/");
        if !notification {
            msg["id"] = json!(self.id)
        }
        let input = self.child.stdin.as_mut().context("MCP proxy closed")?;
        writeln!(input, "{msg}")?;
        input.flush()?;
        if notification {
            return Ok(Value::Null);
        }
        let mut line = String::new();
        ensure!(
            self.reader.read_line(&mut line)? > 0,
            "Faderbird proxy stopped"
        );
        let mut reply: Value = serde_json::from_str(&line)?;
        ensure!(reply["id"] == self.id, "Unexpected response ID");
        if let Some(err) = reply.get("error") {
            bail!("{}", err["message"].as_str().unwrap_or("MCP error"))
        }
        Ok(reply["result"].take())
    }
    fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        let mut r = self.rpc("tools/call", json!({"name":name,"arguments":args}))?;
        if r["isError"] == true {
            bail!(
                "{}",
                r["content"][0]["text"].as_str().unwrap_or("Tool failed")
            )
        }
        Ok(r["structuredContent"].take())
    }
    fn execute(&mut self, mut words: Vec<String>, interactive: bool) -> Result<()> {
        let json_mode = words.iter().any(|w| w == "--json");
        words.retain(|w| w != "--json");
        let cmd = words.first().map(String::as_str).unwrap_or("help");
        if matches!(cmd, "--help" | "-h" | "help") && words.len() <= 1 {
            println!("{HELP}");
            for tool in &self.tools {
                let n = tool["name"].as_str().unwrap_or_default();
                println!("  {:24} {}", alias(n), n);
            }
            return Ok(());
        }
        if cmd == "tools"
            || cmd == "list"
            || cmd == "search"
            || cmd == "cli" && words.get(1).is_some_and(|w| w == "search")
        {
            let q = words[if cmd == "cli" { 2 } else { 1 }..]
                .join(" ")
                .to_lowercase();
            let mut matches = Vec::new();
            for tool in &self.tools {
                let n = tool["name"].as_str().unwrap_or_default();
                let text = format!("{} {tool}", alias(n)).to_lowercase();
                let score = q
                    .split_whitespace()
                    .filter(|term| text.contains(term))
                    .count();
                if q.is_empty() || score > 0 {
                    matches.push((
                        score,
                        json!({"command":alias(n),"tool":n,"description":tool["description"]}),
                    ))
                }
            }
            matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            let found: Vec<_> = matches
                .into_iter()
                .take(if q.is_empty() { usize::MAX } else { 5 })
                .map(|(_, v)| v)
                .collect();
            return print_value(&json!(found), json_mode);
        }
        let schema = cmd == "schema";
        let help = cmd == "help" || words.iter().any(|w| w == "--help" || w == "-h");
        let raw = cmd == "call";
        if schema || cmd == "help" || raw {
            words.remove(0);
        }
        let tool = self
            .tools
            .iter()
            .find(|tool| {
                let n = tool["name"].as_str().unwrap_or_default();
                words.first().is_some_and(|w| w == n)
                    || (!raw
                        && alias(n).split_whitespace().eq(words
                            .iter()
                            .take(alias(n).split_whitespace().count())
                            .map(String::as_str)))
            })
            .context("Unknown command. Try 'help' or 'search microphone'.")?;
        let name = tool["name"]
            .as_str()
            .context("Missing tool name")?
            .to_string();
        if schema || help {
            return print_value(tool, json_mode);
        }
        let count = if words[0] == name {
            1
        } else {
            alias(&name).split_whitespace().count()
        };
        let tail = &words[count..];
        let args = if tail.first().is_some_and(|w| w.starts_with('{') || w == "-") {
            ensure!(tail.len() == 1, "Pass a single JSON object");
            if tail[0] == "-" {
                ensure!(!interactive, "Use inline JSON in the interactive prompt");
                serde_json::from_reader(io::stdin().lock())?
            } else {
                serde_json::from_str(&tail[0])
                    .context("Quote the JSON object or use command flags")?
            }
        } else {
            flags(&tool["inputSchema"], tail)?
        };
        ensure!(args.is_object(), "Expected a JSON object");
        if name == "replace_input" && args["restore_sends"] == true {
            ensure!(
                tool["inputSchema"]["properties"]["expected_sends"].is_object(),
                "Update Faderbird before restoring sends. This server cannot check reviewed destinations."
            );
        }
        let result =
            call_with_resolution(&name, args, raw, |tool, params| self.call(tool, params))?;
        if matches!(
            name.as_str(),
            "get_status"
                | "check_signal"
                | "set_input"
                | "set_mix"
                | "set_output"
                | "set_send"
                | "set_sends"
                | "add_input"
                | "remove_input"
                | "add_output"
                | "remove_output"
                | "set_echo_reference"
                | "connect_microphone"
        ) {
            write_report(&mut io::stdout().lock(), &name, &result, json_mode)?;
        } else if !json_mode && result["presets"].is_array() {
            if let Some(problem) = result["problem"].as_str() {
                eprintln!("{problem}");
            }
            for preset in result["presets"].as_array().unwrap() {
                println!(
                    "{:2} {:9} {:32}  {}",
                    if preset["matches"] == true { "*" } else { "" },
                    if preset["built_in"] == true {
                        "Built-in"
                    } else {
                        "Saved"
                    },
                    preset["name"].as_str().unwrap_or_default(),
                    preset["description"].as_str().unwrap_or_default()
                );
            }
            if let Some(name) = result["alternate"].as_str() {
                println!("Swap A/B   {name}");
            }
        } else if !json_mode && result["stages"].is_array() {
            if let Some(name) = result["preset"].as_str() {
                println!("Preset   {name}");
            }
            for (idx, stage) in result["stages"].as_array().unwrap().iter().enumerate() {
                let params = stage["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        format!(
                            "{}={}{}",
                            p["name"].as_str().unwrap_or_default(),
                            number(&p["value"]),
                            p["unit"].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("  ");
                println!(
                    "{:2}  {:4} {:12} {}",
                    idx + 1,
                    if stage["enabled"] == true {
                        "on"
                    } else {
                        "off"
                    },
                    stage["effect"].as_str().unwrap_or_default(),
                    params
                );
                if let Some(points) = stage["response_preview"].as_array() {
                    for row in points.chunks(6) {
                        let mut frequencies = "         EQ · Hz".to_string();
                        let mut gains = "         Gain dB".to_string();
                        for p in row {
                            let hz = number(&p["hz"]);
                            let width = 7.max(hz.len() + 1);
                            if let Some(db) = p["gain_db"].as_f64() {
                                frequencies.push_str(&format!("{hz:>width$}"));
                                let shown = if db.abs() < 0.05 { 0.0 } else { db };
                                gains.push_str(&format!("{shown:>+width$.1}"));
                            }
                        }
                        println!("{frequencies}\n{gains}");
                    }
                }
            }
            if !result["plugin"].is_null() {
                println!("VST3  {}  {}", result["plugin"], result["controls"])
            }
        } else {
            print_value(&result, json_mode)?
        }
        Ok(())
    }
}
fn number(v: &Value) -> String {
    v.as_f64()
        .map(|v| (v as f32).to_string())
        .unwrap_or_else(|| "silent".into())
}
fn duck_status(output: &Value) -> String {
    match output["duck_db"].as_f64() {
        None => String::new(),
        Some(0.) => "  duck off".into(),
        Some(_) => format!(
            "  duck {} dB  live reduction {:.1} dB",
            number(&output["duck_db"]),
            output["duck_reduction_db"].as_f64().unwrap_or(0.)
        ),
    }
}
fn write_report(out: &mut impl Write, name: &str, s: &Value, json_mode: bool) -> io::Result<()> {
    if json_mode {
        return writeln!(out, "{s}");
    }
    let state = if s["stopping"] == true {
        "Stopping"
    } else if s["running"] == true {
        "Live"
    } else {
        "Standby"
    };
    write!(out, "Faderbird  |  {state}")?;
    if let Some(url) = s["mcp_url"].as_str() {
        write!(out, "  |  {url}")?;
    }
    writeln!(out)?;
    let mic = &s["microphone"];
    if let Some(state) = mic["state"].as_str() {
        let usage = if mic["configured"] == false {
            " (not in mix)"
        } else {
            ""
        };
        writeln!(out, "  Faderbird Mic  {}{usage}", state.replace('_', " "))?;
    }
    if let Some(state) = s["autosave"]["state"].as_str() {
        write!(out, "  Autosave  {state}")?;
        if let Some(message) = s["autosave"]["message"].as_str() {
            write!(out, "  {message}")?;
        }
        writeln!(out)?;
    }
    for e in [&s["error"], &mic["error"]] {
        if let Some(msg) = e.as_str().filter(|v| !v.is_empty()) {
            writeln!(out, "  {msg}")?;
        }
    }
    if name == "check_signal" {
        write_signal(out, s)
    } else {
        write_status(out, s)
    }
}

fn write_diagnosis(out: &mut impl Write, data: &Value) -> io::Result<()> {
    let diagnosis = &data["why_silent"];
    if let Some(summary) = diagnosis["summary"].as_str() {
        let status = diagnosis["status"].as_str().unwrap_or_default();
        write!(out, "    Why silent?  {status}  {summary}")?;
        if let Some(action) = diagnosis["action"].as_str() {
            write!(out, "  [{action}]")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn write_quiet_effect(out: &mut impl Write, data: &Value) -> io::Result<()> {
    if let Some(effect) = data["first_quiet_effect"].as_str() {
        writeln!(out, "    First quiet effect  {effect}")?;
    }
    Ok(())
}

fn write_backup(out: &mut impl Write, input: &Value) -> io::Result<()> {
    let device = &input["active_source"];
    if input["using_fallback"] == true
        && let (Some(name), Some(id)) = (device["name"].as_str(), device["id"].as_str())
    {
        writeln!(out, "    Capturing from backup  {name}  [{id}]")?;
    }
    Ok(())
}

fn write_signal(out: &mut impl Write, result: &Value) -> io::Result<()> {
    let measure = |n: &Value| {
        n.as_f64()
            .map_or_else(|| "—".to_owned(), |x| format!("{x:.1}"))
    };
    writeln!(
        out,
        "{}   raw {} dB   processed {} dB   after mute {} dB",
        result["name"].as_str().unwrap_or_default(),
        measure(&result["raw_peak_db"]),
        measure(&result["processed_peak_db"]),
        measure(&result["post_mute_peak_db"])
    )?;
    writeln!(
        out,
        "Reduction   compressor {} dB   limiter {} dB",
        measure(&result["compression_db"]),
        measure(&result["limiting_db"])
    )?;
    write_backup(out, result)?;
    write_quiet_effect(out, result)?;
    if result["routes"].as_array().is_none_or(Vec::is_empty) {
        write_diagnosis(out, result)?;
    }
    for route in result["routes"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "{}   {}   {}   input est. {} dB   mix {} LUFS (3s)   {} dBTP",
            route["name"].as_str().unwrap_or_default(),
            route["mode"].as_str().unwrap_or_default(),
            route["status"].as_str().unwrap_or_else(|| {
                if route["send"] == false {
                    "send off"
                } else if route["mute"] == true {
                    "muted"
                } else if route["passing"] == true {
                    "routed"
                } else {
                    "blocked"
                }
            }),
            measure(&route["contribution_peak_db"]),
            measure(&route["mix"]["short_term_lufs"]),
            measure(&route["mix"]["true_peak_dbtp"])
        )?;
        if let Some(db) = route["duck_reduction_db"].as_f64().filter(|db| *db >= 0.05) {
            writeln!(out, "  Media ducking   {db:.1} dB reduction")?;
        }
        write_diagnosis(out, route)?;
    }
    for note in result["notes"].as_array().into_iter().flatten() {
        writeln!(out, "• {}", note.as_str().unwrap_or_default())?
    }
    Ok(())
}

fn write_status(out: &mut impl Write, s: &Value) -> io::Result<()> {
    for list in ["inputs", "outputs"] {
        for ch in s[list].as_array().into_iter().flatten() {
            let name = ch["name"].as_str().unwrap_or_default();
            let level = ch["peak_db"]
                .as_f64()
                .map(|n| format!("{n:.1} dB"))
                .unwrap_or_else(|| "silent".into());
            let state = if ch["mute"] == true {
                "mute"
            } else if ch["solo"] == true {
                "solo"
            } else {
                "on"
            };
            let availability = if ch["offline"] == true
                && ch["id"].as_str().is_some_and(|id| id.starts_with("pid:"))
            {
                if ch["solo"] == true {
                    "  offline (solo on, clear all solos to hear blocked inputs)"
                } else {
                    "  offline (re-add app)"
                }
            } else if ch["offline"] == true && list == "outputs" {
                "  offline"
            } else if ch["offline"] == true {
                if ch["replacement_candidate"].is_object() {
                    "  check mic ID (input replace)"
                } else {
                    "  reconnecting"
                }
            } else if ch["using_fallback"] == true {
                "  backup mic"
            } else {
                ""
            };
            let details = if list == "inputs" {
                format!("{availability}  -> {}", ch["sends"])
            } else if let Some(mode) = ch["mode"].as_str() {
                format!("{availability}  {mode}{}", duck_status(ch))
            } else {
                format!("{availability}{}", duck_status(ch))
            };
            writeln!(
                out,
                "  {:6} {:30} {:4}   gain {:>5} dB   {:>10}{}",
                list,
                name,
                state,
                number(&ch["gain_db"]),
                level,
                details
            )?;
            if list == "inputs" {
                write_backup(out, ch)?;
                write_diagnosis(out, ch)?;
                write_quiet_effect(out, ch)?;
            }
            let stereo = &ch[if list == "inputs" {
                "processed_stereo"
            } else {
                "stereo"
            }];
            if stereo.is_object() {
                let value = |key: &str| {
                    stereo[key]
                        .as_f64()
                        .map_or_else(|| "-inf".into(), |n| format!("{n:.1}"))
                };
                writeln!(
                    out,
                    "    {}L {}  R {} dBFS   hold {} / {}",
                    if list == "inputs" { "pre-mute " } else { "" },
                    value("left_db"),
                    value("right_db"),
                    value("left_hold_db"),
                    value("right_hold_db")
                )?;
            }
            if let Some(error) = ch["output_error"].as_str() {
                writeln!(out, "    {error}")?
            }
        }
    }
    if let Some(error) = s["echo_reference_error"].as_str() {
        writeln!(out, "  Waiting for echo reference. {error}")?
    }
    Ok(())
}
fn print_value(v: &Value, compact: bool) -> Result<()> {
    if compact {
        println!("{v}")
    } else {
        println!("{}", serde_json::to_string_pretty(v)?)
    }
    Ok(())
}
fn alias(n: &str) -> &str {
    match n {
        "list_profiles" => "profile list",
        "save_profile" => "profile save",
        "recall_profile" => "profile recall",
        "delete_profile" => "profile delete",
        "replace_input" => "input replace",
        "preview_preset" => "preset preview",
        "finish_preset_preview" => "preset finish",
        "get_status" => "status",
        "check_signal" => "check",
        "list_devices" => "devices",
        "set_mix" => "mix set",
        "connect_microphone" => "mic connect",
        "add_input" => "input add",
        "remove_input" => "input remove",
        "set_input" => "input set",
        "add_output" => "output add",
        "remove_output" => "output remove",
        "set_output" => "output set",
        "set_send" => "send set",
        "set_sends" => "send apply",
        "set_echo_reference" => "echo set",
        "list_presets" => "preset list",
        "save_preset" => "preset save",
        "apply_preset" => "preset apply",
        "swap_preset" => "preset swap",
        "delete_preset" => "preset delete",
        "get_chain" => "chain",
        "set_effect" => "effect set",
        "move_effect" => "effect move",
        "set_plugin" => "plugin set",
        "get_broadcast" => "broadcast status",
        "route_broadcast_mix" => "broadcast mix",
        "set_playback_volume" => "volume set",
        "set_broadcast_device" => "broadcast device",
        "set_broadcast_effect" => "broadcast effect",
        "set_broadcast_resolution" => "broadcast resolution",
        other => other,
    }
}

fn call_with_resolution(
    name: &str,
    mut args: Value,
    raw: bool,
    mut call: impl FnMut(&str, Value) -> Result<Value>,
) -> Result<Value> {
    if !raw && name != "set_sends" {
        resolve(name, &mut args, &mut call)?;
    }
    call(name, args)
}

fn resolve(
    name: &str,
    args: &mut Value,
    mut lookup: impl FnMut(&str, Value) -> Result<Value>,
) -> Result<()> {
    // Mode patches must reach the server with the exact destination ID.
    if name == "set_output" && args.get("mode").is_some() {
        return Ok(());
    }
    let tool = match name {
        "add_input" | "add_output" | "set_echo_reference" | "set_playback_volume" => "list_devices",
        _ => "get_status",
    };
    let mut response = None;
    for (field, list) in [("input", "inputs"), ("output", "outputs")] {
        let Some(query) = args[field].as_str() else {
            continue;
        };
        if query == "none" || query.starts_with('{') || query.contains(':') {
            continue;
        }
        let devices = match &response {
            Some(devices) => devices,
            None => response.insert(lookup(tool, json!({}))?),
        };
        let id = if tool == "list_devices" {
            let keys: &[&str] = if field == "input" {
                &[
                    "microphones",
                    "applications",
                    "paused_applications",
                    "loopbacks",
                ]
            } else {
                &["playback"]
            };
            let options = keys
                .iter()
                .flat_map(|key| devices[*key].as_array().into_iter().flatten());
            let virtual_mic = devices
                .get("virtual_microphone")
                .filter(|mic| name == "add_output" && mic.is_object());
            find_device(options.chain(virtual_mic), query)?
        } else {
            let options = devices[list].as_array().context("Missing mixer devices")?;
            find_device(options.iter(), query)?
        };
        args[field] = json!(id);
    }
    Ok(())
}

fn find_device<'a>(
    devices: impl Iterator<Item = &'a Value> + Clone,
    query: &str,
) -> Result<&'a str> {
    if let Some(d) = devices.clone().find(|d| d["id"] == query) {
        return d["id"].as_str().context("Missing ID");
    }
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let needle = norm(query);
    ensure!(!needle.is_empty(), "Specify a device");
    let mut hits =
        devices.filter(|d| norm(d["name"].as_str().unwrap_or_default()).contains(&needle));
    let found = hits
        .next()
        .context("No matching device. Use status --json or devices.")?;
    ensure!(
        hits.next().is_none(),
        "Ambiguous device. Specify its full ID."
    );
    found["id"].as_str().context("Missing ID")
}

fn flags(schema: &Value, words: &[String]) -> Result<Value> {
    let mut args = json!({});
    let mut iter = words.iter();
    while let Some(opt) = iter.next() {
        let flag = opt
            .strip_prefix("--")
            .context("Expected --option value or one JSON object")?;
        let (key, raw) = if let Some(pair) = flag.split_once('=') {
            pair
        } else {
            (flag, iter.next().context("Missing flag value")?.as_str())
        };
        let key = key.replace('-', "_");
        if key == "expected_send" {
            ensure!(
                schema["properties"]["expected_sends"].is_object(),
                "This command does not support --expected-send"
            );
            ensure!(!raw.is_empty(), "Expected a destination ID");
            if args.get("expected_sends").is_none() {
                args["expected_sends"] = json!([]);
            }
            let sends = args["expected_sends"]
                .as_array_mut()
                .context("Expected an array of destination IDs")?;
            ensure!(
                !sends.iter().any(|id| id == raw),
                "Duplicate --expected-send"
            );
            sends.push(json!(raw));
            continue;
        }
        if key == "param" || key == "control" {
            let group = if key == "param" {
                "parameters"
            } else {
                "controls"
            };
            ensure!(
                schema["properties"][group].is_object(),
                "This command does not support --{key}"
            );
            let (k, v) = raw.split_once('=').context("Expected name=value")?;
            ensure!(!k.is_empty() && !v.is_empty(), "Expected name=value");
            if args[group].is_null() {
                args[group] = json!({})
            }
            let unique = args[group].as_object().is_some_and(|values| {
                if key == "param" {
                    !values.keys().any(|name| name.eq_ignore_ascii_case(k))
                } else {
                    !values.contains_key(k)
                }
            });
            ensure!(unique, "Duplicate or invalid --{key}");
            args[group][k] = serde_json::from_str(v).unwrap_or_else(|_| json!(v));
            continue;
        }
        let prop = &schema["properties"][&key];
        ensure!(prop.is_object(), "Unknown flag --{flag}. Try --help");
        ensure!(args.get(&key).is_none(), "Repeated flag --{flag}");
        let is_text = prop["type"] == "string"
            || prop["type"]
                .as_array()
                .is_some_and(|ty| ty.iter().any(|v| v == "string"));
        let value = if key == "mode" {
            ensure!(
                prop["enum"]
                    .as_array()
                    .is_some_and(|modes| modes.iter().any(|mode| mode == raw)),
                "Expected --mode stereo, mono or swap"
            );
            json!(raw)
        } else if let Some(options) = prop["enum"].as_array() {
            options
                .iter()
                .find(|x| x.as_str().is_some_and(|s| s.eq_ignore_ascii_case(raw)))
                .cloned()
                .unwrap_or_else(|| json!(raw))
        } else if is_text {
            json!(raw)
        } else {
            serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
        };
        args[key] = value;
    }
    Ok(args)
}
const HELP: &str = r#"Faderbird CLI   •   faderbird <command> [options] [--json]

  faderbird status
  faderbird self-test                  (offline audio checks)
  faderbird ui list                    (local desktop controls)
  faderbird ui open                    (Windows only)
  faderbird ui --help
  faderbird profile list
  faderbird input replace --input C1U --replacement DEVICE_ID
  faderbird input replace --input OLD_ID --replacement NEW_ID --restore-sends true --expected-send voxarc:mic
  faderbird check --input C1U
  faderbird chain --input C1U
  faderbird preset list --input C1U
  faderbird preset save --input C1U --name "Desk mic"
  faderbird preset apply --input C1U --name "Clear speech"
  faderbird preset swap --input C1U
  faderbird effect set --input C1U --effect Expand --param Release=137.5
  faderbird input set --input C1U --gain-db -6
  faderbird output set --output DEVICE_ID --mode mono
  faderbird output set --output voxarc:mic --duck-db 12
  faderbird send set --input C1U --output voxarc:mic --enabled true --gain-db -3
  faderbird send apply '{"patches":[{"input":"INPUT_ID","output":"voxarc:mic","expected_enabled":false,"enabled":true}]}'
  faderbird volume set --output Headphones --percent 40
  faderbird broadcast mix
  faderbird broadcast effect --effect noise_removal --enabled true --param strength=0.65
  faderbird cli search "microphone gain"
  faderbird schema effect set
  faderbird call get_status '{}'

Use --help after a command for its exact schema. Use --json for scripts.
Use --param 'Low gain=-1.5' for spaced names. Repeat --param as needed.
Replacement disables sends by default. To restore, review status --json first.
Repeat --expected-send for every active destination ID on the old input.
Use an ID or unique name for input and output. Raw calls, send apply and output mode changes
require exact IDs from status --json. Modes are stereo, mono and swap.
Use a single dash in place of a JSON object to read it from stdin.
Use shell for a connected session. Type exit to leave.

Commands                 MCP tool"#;

const UI_HELP: &str = "faderbird ui list | press ID | set ID VALUE | focus ID | scroll ID
Use a listed selector or name:LABEL for an exact, unique accessible name.
Open one Faderbird window first. Only faderbird ui open (Windows) starts or restores it.
Linux requires AT-SPI and Python gi. macOS requires Accessibility and Automation permission.";
const TEST_HELP: &str =
    "faderbird self-test   Run the offline audio checks without opening devices or MCP.";

fn self_test() -> Result<()> {
    // Pipe the report explicitly, including for the Windows GUI subsystem build.
    let result = Command::new(desktop_exe()?)
        .arg("--self-test")
        .output()
        .context("Install the Faderbird desktop app first")?;
    io::stdout().write_all(&result.stdout)?;
    io::stderr().write_all(&result.stderr)?;
    ensure!(
        result.status.success(),
        "Faderbird self-test failed ({})",
        result.status
    );
    Ok(())
}

#[cfg(windows)]
fn open_desktop() -> Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr::null};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW},
    };

    // A normal launch goes through tray::claim_desktop. Even with Stdio::null,
    // Command can pass the caller's original inheritable pipes to a long-lived
    // desktop, preventing scripts from seeing EOF. Disable all inheritance.
    let exe = desktop_exe()?;
    ensure!(
        exe.is_absolute(),
        "Expected an absolute Faderbird installation path"
    );
    let path: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut argv: Vec<_> = "Faderbird.exe\0".encode_utf16().collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: The executable and writable argv[0] are NUL terminated. Both
    // structs live through the call. Only a successful launch owns handles.
    unsafe {
        if CreateProcessW(
            path.as_ptr(),
            argv.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &startup,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error())
                .context("Install the Faderbird desktop app first");
        }
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    println!("{}", json!({"dispatched":true}));
    Ok(())
}

#[cfg(windows)]
fn powershell_command(script: &str) -> Result<Command> {
    use std::os::windows::process::CommandExt;
    let shell = PathBuf::from(env::var_os("SystemRoot").context("Missing SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(shell);
    command
        .env_remove("PSModulePath")
        .creation_flags(0x08000000)
        .args(["-NoProfile", "-NonInteractive", "-Command", script]);
    Ok(command)
}

#[cfg(windows)]
fn accessibility_command() -> Result<Command> {
    powershell_command(include_str!("desktop.ps1"))
}

#[cfg(target_os = "linux")]
fn accessibility_command() -> Result<Command> {
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-I", "-X", "utf8", "-c", include_str!("desktop.py")]);
    Ok(command)
}

#[cfg(target_os = "macos")]
fn accessibility_command() -> Result<Command> {
    let mut command = Command::new("/usr/bin/osascript");
    command.args(["-l", "JavaScript", "-e", include_str!("desktop.js")]);
    Ok(command)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn accessibility_command() -> Result<Command> {
    bail!("Desktop accessibility is unavailable on this platform")
}

fn desktop_request(args: &[String]) -> Result<Value> {
    let op = args.first().context(UI_HELP)?.as_str();
    let count = match op {
        "list" => 1,
        "press" | "focus" | "scroll" => 2,
        "set" => 3,
        _ => bail!(UI_HELP),
    };
    // An option-looking label or text field value is still data.
    ensure!(
        args.len() == count || (args.len() == count + 1 && args[count] == "--json"),
        UI_HELP
    );
    if op == "list" {
        return Ok(json!({"op":op}));
    }
    let (by, key) = match args[1].split_once(':') {
        Some((by @ ("name" | "node"), key)) => (by, key),
        _ => ("id", args[1].as_str()),
    };
    ensure!(
        !key.is_empty(),
        "Missing control ID or name. Run faderbird ui list."
    );
    Ok(json!({"op":op, "by":by, "key":key, "value":if op == "set" {args.get(2)} else {None}}))
}

fn desktop(args: &[String]) -> Result<()> {
    if args.is_empty() || matches!(args, [arg] if matches!(arg.as_str(), "--help" | "-h" | "help"))
    {
        println!("{UI_HELP}");
        return Ok(());
    }
    if args == ["open"] || args == ["open", "--json"] {
        #[cfg(windows)]
        return open_desktop();
        #[cfg(not(windows))]
        bail!("faderbird ui open is available only on Windows. Open Faderbird from your desktop.");
    }
    let mut request = desktop_request(args)?;
    request["exe"] = json!(desktop_exe()?);
    // The fixed interpreter script reads only data from stdin, never shell source.
    let mut command = accessibility_command()?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "Cannot start the accessibility helper {:?}",
                command.get_program()
            )
        })?;
    let written = writeln!(
        child.stdin.take().context("Missing desktop pipe")?,
        "{request}"
    );
    let result = child.wait_with_output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    written?;
    io::stdout().write_all(&result.stdout)?;
    Ok(())
}

// One dispatch path for the public command and the connected shell. Local
// operations must never start a proxy or become tools/call arguments.
fn dispatch(words: Vec<String>, client: Option<&mut Client>) -> Result<()> {
    let args = match words.as_slice() {
        [flag, rest @ ..] if flag == "--json" => rest,
        args => args,
    };
    if let [cmd, tail @ ..] = args {
        if cmd == "ui" || (cmd == "help" && tail == ["ui"]) {
            return desktop(if cmd == "ui" { tail } else { &[] });
        }
        if cmd == "self-test" || (cmd == "help" && tail == ["self-test"]) {
            if cmd == "help" || tail == ["--help"] || tail == ["-h"] {
                println!("{TEST_HELP}");
                return Ok(());
            }
            ensure!(tail.is_empty(), TEST_HELP);
            return self_test();
        }
    }
    if words == ["--version"] {
        println!("faderbird {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    match client {
        Some(client) => client.execute(words, true),
        None => Client::open()?.execute(words, false),
    }
}

fn run() -> Result<()> {
    let words = env::args().skip(1).collect::<Vec<_>>();
    if words != ["shell"] {
        return dispatch(words, None);
    }
    let mut client = Client::open()?;
    println!(
        "Faderbird CLI  •  {} tools  •  help, status, chain --input C1U, exit",
        client.tools.len()
    );
    if let Err(e) = client.execute(vec!["status".into()], true) {
        eprintln!("{e}")
    }
    let mut input = io::stdin().lock().lines();
    loop {
        print!("\nfaderbird> ");
        io::stdout().flush()?;
        let Some(line) = input.next() else { break };
        let Some(args) = shlex::split(&line?) else {
            eprintln!("Check the quotes in your command.");
            continue;
        };
        if args.is_empty() {
            continue;
        }
        if args == ["exit"] || args == ["quit"] {
            break;
        }
        if let Err(e) = dispatch(args, Some(&mut client)) {
            eprintln!("Error  {e:#}")
        }
    }
    Ok(())
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("faderbird  {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_selectors_and_values_remain_data() -> Result<()> {
        let literal = "--json\n\"$(exit 7);' \\ \u{1f3a4}";
        for (selector, by, key) in [
            ("gain:3", "id", "gain:3"),
            ("name:Desk: mic", "name", "Desk: mic"),
            ("node:42.3:AXButton:OK", "node", "42.3:AXButton:OK"),
        ] {
            let request = desktop_request(&["set".into(), selector.into(), literal.into()])?;
            assert_eq!(
                request,
                json!({"op":"set","by":by,"key":key,"value":literal})
            );
            let encoded = request.to_string();
            assert_eq!(encoded.lines().count(), 1);
            assert_eq!(serde_json::from_str::<Value>(&encoded)?, request);
        }
        let from_shell = shlex::split("set 'name:Desk mic' --json").unwrap();
        assert_eq!(desktop_request(&from_shell)?["value"], "--json");
        assert_eq!(
            desktop_request(&shlex::split("set edit ''").unwrap())?["value"],
            ""
        );
        for operation in ["press", "focus", "scroll"] {
            let request = desktop_request(&[operation.into(), "nav0".into(), "--json".into()])?;
            assert_eq!(request["op"], operation);
            assert_eq!(request["key"], "nav0");
            assert!(request["value"].is_null());
        }
        assert_eq!(desktop_request(&["list".into()])?, json!({"op":"list"}));
        Ok(())
    }

    #[test]
    fn invalid_desktop_requests_fail_before_launch() {
        for invalid in [
            "",
            "unknown",
            "list extra",
            "open",
            "open extra",
            "press",
            "press name:",
            "focus node:",
            "scroll ''",
            "press id extra",
            "set name:One",
            "set id on extra",
        ] {
            assert!(
                desktop_request(&shlex::split(invalid).unwrap()).is_err(),
                "{invalid}"
            );
        }
        for invalid in [
            "self-test --mcp-stdio",
            "ui open extra",
            "ui set id",
            "--json ui press",
        ] {
            let error = dispatch(shlex::split(invalid).unwrap(), None).unwrap_err();
            assert!(error.to_string().starts_with("faderbird "), "{invalid}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_controls_slider() -> Result<()> {
        // Dot-source just the helper, before stdin, process discovery or UI Automation.
        let script = concat!(
            ". {\n",
            include_str!("desktop.ps1"),
            "\n} -FunctionsOnly\n",
            include_str!("desktop.test.ps1")
        );
        let output = powershell_command(script)?.output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout)?;
        assert_eq!(stdout.trim(), "slider fixture passed");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn atspi_fixture() -> Result<()> {
        // No imports of gi or contact with a session bus.
        let script = concat!(
            "__name__ = 'fixture'\n",
            include_str!("desktop.py"),
            "\n",
            include_str!("desktop.test.py")
        );
        let output = Command::new("/usr/bin/python3")
            .args(["-I", "-c", script])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_events_fixture() -> Result<()> {
        // Keep the real run() local to the fixture so osascript never sends an Apple event.
        let script = concat!(
            "function fixture() {\n",
            include_str!("desktop.js"),
            "\n",
            include_str!("desktop.test.js"),
            "\n}\nfixture()"
        );
        let output = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", script])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    fn status_and_check_render_readiness_and_keep_json_intact() -> Result<()> {
        let render = |name, data: &Value, json_mode| -> Result<String> {
            let mut out = Vec::new();
            write_report(&mut out, name, data, json_mode)?;
            Ok(String::from_utf8(out)?)
        };
        for name in ["get_status", "check_signal"] {
            let mut data = json!({
                "running":false, "stopping":true,
                "microphone":{"state":"offline","configured":true},
                "autosave":{"state":"retrying","pending":true,"message":"Changes are unsaved."}
            });
            let text = render(name, &data, false)?;
            assert!(text.contains("Stopping") && !text.contains("Standby"));
            assert!(text.contains("Faderbird Mic  offline"));
            assert!(text.contains("Autosave  retrying  Changes are unsaved."));
            data["stopping"] = json!(false);
            data["microphone"]["state"] = json!("setup_needed");
            data["autosave"] = json!({"state":"pending"});
            let stopped = render(name, &data, false)?;
            assert!(stopped.contains("Standby"));
            assert!(stopped.contains("setup needed"));
            assert!(stopped.contains("Autosave  pending"));

            let diagnosis = json!({"output":"phones","status":"Chain quiet","summary":"Check the compressor.","action":"Tune Compressor"});
            data["running"] = json!(true);
            data["microphone"]["state"] = json!("connected");
            if name == "get_status" {
                data["inputs"] = json!([{"why_silent":diagnosis,"first_quiet_effect":"Compress"}]);
            } else {
                data["routes"] = json!([{"why_silent":diagnosis}]);
                data["first_quiet_effect"] = json!("Compress");
            }
            let live = render(name, &data, false)?;
            assert!(live.contains("Live"));
            assert!(live.contains("Why silent?  Chain quiet  Check the compressor."));
            assert!(live.contains("[Tune Compressor]"));
            assert!(live.contains("First quiet effect  Compress"));
            assert_eq!(
                serde_json::from_str::<Value>(&render(name, &data, true)?)?,
                data
            );
        }
        Ok(())
    }

    #[test]
    fn status_and_check_identify_the_capturing_backup_when_names_match() -> Result<()> {
        let mic = json!({"id":"primary","name":"USB","using_fallback":true,
            "active_source":{"name":"USB","id":"second-id"}});
        let status = json!({"inputs":[mic]});
        for (name, value) in [("get_status", status), ("check_signal", mic)] {
            let mut out = Vec::new();
            write_report(&mut out, name, &value, false)?;
            assert!(String::from_utf8(out)?.contains("Capturing from backup  USB  [second-id]"));
        }
        Ok(())
    }

    #[test]
    fn replacement_flags_keep_reviewed_ids_verbatim() -> Result<()> {
        let schema =
            json!({"properties":{"restore_sends":{}, "expected_sends":{"type":["array","null"]}}});
        let words = shlex::split("--restore-sends true --expected-send voxarc:mic --expected-send '001' --expected-send='{A B}'").unwrap();
        assert_eq!(
            flags(&schema, &words)?,
            json!({"restore_sends":true,"expected_sends":["voxarc:mic","001","{A B}"]})
        );
        assert_eq!(
            flags(&schema, &["--expected-sends=[]".into()])?,
            json!({"expected_sends":[]})
        );
        assert!(flags(&json!({}), &["--expected-send=x".into()]).is_err());
        assert!(
            flags(
                &schema,
                &["--expected-send=x".into(), "--expected-send=x".into()]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn output_modes_use_the_output_patch_schema() -> Result<()> {
        assert_eq!(alias("set_output"), "output set");
        let schema = json!({"properties":{
            "output":{"type":"string"}, "mode":{"type":"string","enum":["stereo","mono","swap"]},
            "gain_db":{}, "mute":{}
        }});
        for mode in ["stereo", "mono", "swap"] {
            let words = shlex::split(&format!(
                "--output voxarc:mic --mode {mode} --gain-db -3 --mute false"
            ))
            .unwrap();
            assert_eq!(
                flags(&schema, &words)?,
                json!({"output":"voxarc:mic","mode":mode,"gain_db":-3,"mute":false})
            );
        }
        for args in ["--mode reverse", "--mode null", "--mode mono --mode swap"] {
            assert!(flags(&schema, &shlex::split(args).unwrap()).is_err());
        }
        Ok(())
    }
    #[test]
    fn output_ducking_uses_the_discovered_flag_and_reports_live_reduction() -> Result<()> {
        let schema =
            json!({"properties":{"output":{"type":"string"},"duck_db":{"type":["number","null"]}}});
        let words = shlex::split("--output voxarc:mic --duck-db 12.5").unwrap();
        assert_eq!(alias("set_output"), "output set");
        assert_eq!(
            flags(&schema, &words)?,
            json!({"output":"voxarc:mic","duck_db":12.5})
        );
        assert_eq!(
            duck_status(&json!({"duck_db":12.5,"duck_reduction_db":8.75})),
            "  duck 12.5 dB  live reduction 8.8 dB"
        );
        assert_eq!(duck_status(&json!({"duck_db":0})), "  duck off");
        assert_eq!(duck_status(&json!({})), "");
        Ok(())
    }

    #[test]
    fn exact_effect_args() -> Result<()> {
        let schema = json!({"properties":{"input":{"type":"string"},"effect":{"enum":["Expand"]},"parameters":{},"enabled":{}}});
        let words=shlex::split("--input C1U --effect expand --param Release=137.5 --param Threshold=-42 --enabled true").unwrap();
        assert_eq!(
            flags(&schema, &words)?,
            json!({"input":"C1U","effect":"Expand","parameters":{"Release":137.5,"Threshold":-42},"enabled":true})
        );
        for args in [
            "--param release=120 --param Release=130",
            "--param=Release=120 --param=rElEaSe=130",
            "--param Release=120 --param Release=130",
            r#"--parameters '{"Release":120}' --param release=130"#,
        ] {
            let error = flags(&schema, &shlex::split(args).unwrap()).unwrap_err();
            assert!(error.to_string().contains("Duplicate"), "{args}");
        }
        let plugin = json!({"properties":{"controls":{}}});
        let words = shlex::split("--control 7=0.25 --control=42=1").unwrap();
        assert_eq!(
            flags(&plugin, &words)?,
            json!({"controls":{"7":0.25,"42":1}})
        );
        let repeated = shlex::split("--control 7=0.25 --control 7=0.75").unwrap();
        assert!(flags(&plugin, &repeated).is_err());
        assert!(flags(&schema, &["--unknown".into(), "true".into()]).is_err());
        Ok(())
    }
    #[test]
    fn devices_are_unambiguous() {
        let devices = [
            json!({"id":"1","name":"Microphone (C-1U)"}),
            json!({"id":"2","name":"Microphone (G321)"}),
        ];
        assert_eq!(find_device(devices.iter(), "c1u").unwrap(), "1");
        assert!(find_device(devices.iter(), "microphone").is_err());
        assert!(find_device(devices.iter(), "").is_err());
    }

    fn resolve_once(
        name: &str,
        args: &mut Value,
        expected_tool: &str,
        mut response: Value,
    ) -> Result<()> {
        let mut calls = Vec::new();
        let result = resolve(name, args, |tool, params| {
            calls.push((tool.to_owned(), params));
            Ok(response.take())
        });
        assert_eq!(calls, [(expected_tool.to_owned(), json!({}))]);
        result
    }

    #[test]
    fn devices_are_unambiguous_with_an_exact_id() -> Result<()> {
        let mut args = json!({"input":"desk"});
        let status = json!({"inputs":[
            {"id":"other","name":"Desk mic"},
            {"id":"desk","name":"Microphone (C-1U)"}
        ]});
        resolve_once("set_input", &mut args, "get_status", status)?;
        assert_eq!(args, json!({"input":"desk"}));
        Ok(())
    }

    #[test]
    fn each_send_resolves_both_names_from_one_fresh_status() -> Result<()> {
        let mut calls = Vec::new();
        let mut lookup = |tool: &str, params: Value| {
            calls.push((tool.to_owned(), params));
            let n = calls.len();
            Ok(json!({
                "inputs":[{"id":format!("mic-{n}"),"name":"Microphone (C-1U)"}],
                "outputs":[{"id":format!("out-{n}"),"name":"Headphones"}]
            }))
        };
        for (input, output, expected_input, expected_output) in [
            ("c1u", "phones", "mic-1", "out-1"),
            ("{mic}", "phones", "{mic}", "out-2"),
            ("c1u", "voxarc:mic", "mic-3", "voxarc:mic"),
        ] {
            let mut args = json!({"input":input,"output":output,"enabled":true});
            resolve("set_send", &mut args, &mut lookup)?;
            assert_eq!(
                args,
                json!({"input":expected_input,"output":expected_output,"enabled":true})
            );
        }
        assert_eq!(calls, vec![("get_status".to_owned(), json!({})); 3]);
        Ok(())
    }

    #[test]
    fn literal_ids_modes_and_sentinels_skip_lookup() -> Result<()> {
        for (name, original) in [
            ("set_send", json!({"input":"{mic}","output":"voxarc:mic"})),
            ("set_output", json!({"output":"Speakers","mode":"mono"})),
            ("set_echo_reference", json!({"output":"none"})),
            ("set_send", json!({"input":false,"output":42})),
            ("get_status", json!({})),
        ] {
            let mut args = original.clone();
            resolve(name, &mut args, |tool, _| panic!("Unexpected {tool}"))?;
            assert_eq!(args, original);
        }
        Ok(())
    }

    #[test]
    fn send_reports_matching_errors_from_the_same_status() {
        for (output, expected) in [
            ("phones", "Ambiguous device. Specify its full ID."),
            (
                "missing",
                "No matching device. Use status --json or devices.",
            ),
            ("---", "Specify a device"),
            ("speakers", "Missing ID"),
        ] {
            let mut args = json!({"input":"c1u","output":output});
            let status = json!({
                "inputs":[{"id":"{mic}","name":"Microphone (C-1U)"}],
                "outputs":[
                    {"id":"a","name":"Headphones"},
                    {"id":"b","name":"Earphones"},
                    {"name":"Speakers"}
                ]
            });
            let error = resolve_once("set_send", &mut args, "get_status", status).unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
        let mut args = json!({"output":"Speakers"});
        let error = resolve_once("set_output", &mut args, "get_status", json!({})).unwrap_err();
        assert_eq!(error.to_string(), "Missing mixer devices");
    }

    #[test]
    fn input_discovery_searches_all_sources() -> Result<()> {
        for (query, id) in [
            ("desk", "{mic}"),
            ("player", "app:1"),
            ("browser", "app:2"),
            ("speaker", "loopback:3"),
        ] {
            let mut args = json!({"input":query});
            let devices = json!({
                "microphones":[{"id":"{mic}","name":"Desk mic"}],
                "applications":[{"id":"app:1","name":"Music Player"}],
                "paused_applications":[{"id":"app:2","name":"Browser"}],
                "loopbacks":[{"id":"loopback:3","name":"Speakers"}],
                "playback":[{"id":"playback:3","name":"Speakers"}]
            });
            resolve_once("add_input", &mut args, "list_devices", devices)?;
            assert_eq!(args, json!({"input":id}));
        }
        Ok(())
    }

    #[test]
    fn playback_volume_rejects_ambiguous_headphones_before_sending_an_edit() -> Result<()> {
        let wide = "{0.0.0.00000000}.{12345678-abcd-4321-9876-0123456789ab}";
        let devices = json!({"playback":[
            {"id":"usb","name":"Headphones (USB)"},
            {"id":wide,"name":"Headphones (USB 16CH)"}
        ]});
        let volume = "set_playback_volume";
        assert_eq!(alias(volume), "volume set");
        let schema = json!({"properties":{"output":{"type":"string"},"percent":{"type":"number"}}});
        let words = shlex::split("--output Headphones --percent 40").unwrap();
        // Resolve against all endpoints. The server checks routing eligibility by ID.
        for name in [volume, "add_output", "set_echo_reference"] {
            let args = if name == volume {
                flags(&schema, &words)?
            } else {
                json!({"output":"Headphones"})
            };
            let mut calls = Vec::new();
            let result = call_with_resolution(name, args, false, |tool, params| {
                calls.push((tool.to_owned(), params));
                Ok(devices.clone())
            });
            assert_eq!(calls, [("list_devices".to_owned(), json!({}))]);
            assert_eq!(
                result.unwrap_err().to_string(),
                "Ambiguous device. Specify its full ID."
            );

            for (query, id) in [
                ("16CH", wide),
                ("Headphones (USB 16ch)", wide),
                ("usb", "usb"),
            ] {
                let mut args = json!({"output":query});
                resolve_once(name, &mut args, "list_devices", devices.clone())?;
                assert_eq!(args["output"], id);
            }
            for id in [wide, "endpoint:usb:16"] {
                let mut args = json!({"output":id});
                resolve(name, &mut args, |tool, _| panic!("Unexpected {tool}"))?;
                assert_eq!(args["output"], id);
            }
        }
        Ok(())
    }

    #[test]
    fn only_add_output_discovers_the_virtual_microphone() -> Result<()> {
        let devices = json!({
            "playback":[{"id":"{out}","name":"Speakers"}],
            "virtual_microphone":{"id":"voxarc:mic","name":"Faderbird Mic"}
        });
        for name in ["add_output", "set_echo_reference", "set_playback_volume"] {
            let mut args = json!({"output":"speakers"});
            resolve_once(name, &mut args, "list_devices", devices.clone())?;
            assert_eq!(args, json!({"output":"{out}"}));

            let mut args = json!({"output":"faderbird"});
            let result = resolve_once(name, &mut args, "list_devices", devices.clone());
            if name == "add_output" {
                result?;
                assert_eq!(args, json!({"output":"voxarc:mic"}));
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "No matching device. Use status --json or devices."
                );
            }
        }
        Ok(())
    }

    #[test]
    fn lookup_failures_propagate_without_retry() {
        for (name, expected_tool) in [("set_send", "get_status"), ("add_input", "list_devices")] {
            let mut args = json!({"input":"desk","output":"phones"});
            let mut calls = Vec::new();
            let error = resolve(name, &mut args, |tool, params| {
                calls.push((tool.to_owned(), params));
                bail!("Lookup failed")
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "Lookup failed");
            assert_eq!(calls, [(expected_tool.to_owned(), json!({}))]);
        }
    }
}
