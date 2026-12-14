//! Console client. VoxArc's stdio bridge owns authentication and port discovery.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
};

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
        #[cfg(windows)]
        let installed = std::path::PathBuf::from(
            env::var_os("LOCALAPPDATA").context("Local app data unavailable")?,
        )
        .join("Programs/VoxArc/VoxArc.exe");
        #[cfg(windows)]
        let exe = if cfg!(debug_assertions)
            && env::current_exe()?
                .file_stem()
                .is_some_and(|n| n == "voxarc-cli")
        {
            env::current_exe()?.with_file_name("voxarc.exe")
        } else {
            installed
        };
        #[cfg(unix)]
        let exe = env::current_exe()?.with_file_name("voxarc");
        let mut child = Command::new(exe)
            .arg("--mcp-stdio")
            .stdout(Stdio::piped())
            .stdin(Stdio::piped())
            .spawn()
            .context("Install the VoxArc desktop app first")?;
        let reader = BufReader::new(child.stdout.take().context("Missing MCP pipe")?);
        let mut client = Self {
            child,
            reader,
            id: 0,
            tools: Vec::new(),
        };
        client.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"voxarc","version":env!("CARGO_PKG_VERSION")}}))?;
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
            "VoxArc proxy stopped"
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
    fn resolve(&mut self, name: &str, args: &mut Value) -> Result<()> {
        for (field, list) in [("input", "inputs"), ("output", "outputs")] {
            let Some(query) = args[field].as_str() else {
                continue;
            };
            if query == "none" || query.starts_with('{') || query.contains(':') {
                continue;
            }
            let options = if name == "add_input"
                || name == "add_output"
                || name == "set_echo_reference"
                || name == "set_playback_volume"
            {
                let d = self.call("list_devices", json!({}))?;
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
                let mut opts = keys
                    .iter()
                    .flat_map(|k| d[*k].as_array().into_iter().flatten().cloned())
                    .collect::<Vec<_>>();
                if name == "add_output" && d["virtual_microphone"].is_object() {
                    opts.push(d["virtual_microphone"].clone())
                }
                opts
            } else {
                self.call("get_status", json!({}))?[list]
                    .as_array()
                    .context("Missing mixer devices")?
                    .clone()
            };
            args[field] = json!(find_device(&options, query)?);
        }
        Ok(())
    }
    fn execute(&mut self, mut words: Vec<String>, interactive: bool) -> Result<()> {
        #[cfg(windows)]
        if words.first().is_some_and(|word| word == "ui") {
            return desktop(&words[1..]);
        }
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
        let mut args = if tail.first().is_some_and(|w| w.starts_with('{') || w == "-") {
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
                "Update VoxArc before restoring sends. This server cannot check reviewed destinations."
            );
        }
        if !raw {
            self.resolve(&name, &mut args)?
        }
        let result = self.call(&name, args)?;
        if matches!(
            name.as_str(),
            "get_status"
                | "check_signal"
                | "set_input"
                | "set_mix"
                | "set_output"
                | "set_send"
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
    write!(out, "VoxArc  |  {state}")?;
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
        writeln!(out, "  VoxArc Mic  {}{usage}", state.replace('_', " "))?;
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
    write_quiet_effect(out, result)?;
    if result["routes"].as_array().is_none_or(Vec::is_empty) {
        write_diagnosis(out, result)?;
    }
    for route in result["routes"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "{}   {}   input est. {} dB   mix {} LUFS (3s)   {} dBTP",
            route["name"].as_str().unwrap_or_default(),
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
            let sends = if list == "inputs" {
                format!("{availability}  -> {}", ch["sends"])
            } else {
                availability.to_owned()
            };
            writeln!(
                out,
                "  {:6} {:30} {:4}   gain {:>5} dB   {:>10}{}",
                list,
                name,
                state,
                number(&ch["gain_db"]),
                level,
                sends
            )?;
            if list == "inputs" {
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
fn find_device<'a>(devices: &'a [Value], query: &str) -> Result<&'a str> {
    if let Some(d) = devices.iter().find(|d| d["id"] == query) {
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
    let mut hits = devices
        .iter()
        .filter(|d| norm(d["name"].as_str().unwrap_or_default()).contains(&needle));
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
            ensure!(
                args[group].is_object() && args[group].get(k).is_none(),
                "Duplicate or invalid --{key}"
            );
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
        let value = if let Some(options) = prop["enum"].as_array() {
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
const HELP: &str = r#"VoxArc CLI   •   voxarc <command> [options] [--json]

  voxarc status
  voxarc ui list                    (Windows desktop controls)
  voxarc profile list
  voxarc input replace --input C1U --replacement DEVICE_ID
  voxarc input replace --input OLD_ID --replacement NEW_ID --restore-sends true --expected-send voxarc:mic
  voxarc check --input C1U
  voxarc chain --input C1U
  voxarc preset list --input C1U
  voxarc preset save --input C1U --name "Desk mic"
  voxarc preset apply --input C1U --name "Clear speech"
  voxarc preset swap --input C1U
  voxarc effect set --input C1U --effect Expand --param Release=137.5
  voxarc input set --input C1U --gain-db -6
  voxarc send set --input C1U --output voxarc:mic --enabled true --gain-db -3
  voxarc volume set --output Headphones --percent 40
  voxarc broadcast mix
  voxarc broadcast effect --effect noise_removal --enabled true --param strength=0.65
  voxarc cli search "microphone gain"
  voxarc schema effect set
  voxarc call get_status '{}'

Use --help after a command for its exact schema. Use --json for scripts.
Use --param 'Low gain=-1.5' for spaced names. Repeat --param as needed.
Replacement disables sends by default. To restore, review status --json first.
Repeat --expected-send for every active destination ID on the old input.
Use an ID or unique name for input and output. Raw calls require exact IDs.
Use a single dash in place of a JSON object to read it from stdin.
Use shell for a connected session. Type exit to leave.

Commands                 MCP tool"#;
#[cfg(windows)]
fn desktop(args: &[String]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const USAGE: &str = "voxarc ui list | press ID | set ID VALUE | focus ID | scroll ID. Use name:LABEL for an exact, unique accessible name.";
    if args.is_empty() || args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    ensure!(
        matches!(args, [op] if op == "list")
            || matches!(args, [op, _] if matches!(op.as_str(), "press" | "focus" | "scroll"))
            || matches!(args, [op, _, _] if op == "set"),
        "{USAGE}"
    );
    let shell = std::path::PathBuf::from(env::var_os("SystemRoot").context("Missing SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    // A fixed script receives JSON on stdin. Labels and field values are never code.
    let mut child = Command::new(shell)
        .env_remove("PSModulePath")
        .creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("desktop.ps1"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    writeln!(
        child.stdin.take().context("Missing desktop pipe")?,
        "{}",
        json!({"args":args})
    )?;
    let result = child.wait_with_output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    io::stdout().write_all(&result.stdout)?;
    Ok(())
}

fn run() -> Result<()> {
    let words = env::args().skip(1).collect::<Vec<_>>();
    #[cfg(windows)]
    if words.first().is_some_and(|word| word == "ui") {
        return desktop(&words[1..]);
    }
    if words == ["--version"] {
        println!("voxarc {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let mut client = Client::open()?;
    if words != ["shell"] {
        return client.execute(words, false);
    }
    println!(
        "VoxArc CLI  •  {} tools  •  help, status, chain --input C1U, exit",
        client.tools.len()
    );
    if let Err(e) = client.execute(vec!["status".into()], true) {
        eprintln!("{e}")
    }
    let mut input = io::stdin().lock().lines();
    loop {
        print!("\nvoxarc> ");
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
        if let Err(e) = client.execute(args, true) {
            eprintln!("Error  {e:#}")
        }
    }
    Ok(())
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("voxarc  {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            assert!(text.contains("VoxArc Mic  offline"));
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
    fn exact_effect_args() -> Result<()> {
        let schema = json!({"properties":{"input":{"type":"string"},"effect":{"enum":["Expand"]},"parameters":{},"enabled":{}}});
        let words=shlex::split("--input C1U --effect expand --param Release=137.5 --param Threshold=-42 --enabled true").unwrap();
        assert_eq!(
            flags(&schema, &words)?,
            json!({"input":"C1U","effect":"Expand","parameters":{"Release":137.5,"Threshold":-42},"enabled":true})
        );
        assert!(flags(&schema, &["--unknown".into(), "true".into()]).is_err());
        Ok(())
    }
    #[test]
    fn devices_are_unambiguous() {
        let devices = [
            json!({"id":"1","name":"Microphone (C-1U)"}),
            json!({"id":"2","name":"Microphone (G321)"}),
        ];
        assert_eq!(find_device(&devices, "c1u").unwrap(), "1");
        assert!(find_device(&devices, "microphone").is_err());
        assert!(find_device(&devices, "").is_err());
    }
}
