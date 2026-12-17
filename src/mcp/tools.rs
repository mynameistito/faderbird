use super::{Reply, State};
use crate::{
    Action, Channel, Device, Fx, Session,
    dsp::readout_db as db,
    model::{ORDER, OutputMode, SendPatch, Stage},
    presets::tuning,
};
use anyhow::{Context, Result, bail, ensure};
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Microphone,
    Speaker,
    Camera,
}
#[derive(Deserialize, JsonSchema)]
enum Key {
    Off,
    F7,
    F8,
    F9,
    F10,
}

// Omission keeps the current setting. An explicit null is not a mode.
fn output_mode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<OutputMode>, D::Error> {
    let name = String::deserialize(d)?;
    OutputMode::deserialize(serde::de::value::StringDeserializer::new(name)).map(Some)
}

// Generate discovery and argument decoding from the same definitions.
macro_rules! tools {
    ($($id:ident $name:literal $read:literal $description:literal {$($(#[$attr:meta])* $field:ident:$ty:ty),*}),* $(,)?)=>{
        $(
            #[derive(Deserialize,JsonSchema)]
            #[serde(deny_unknown_fields)]
            pub(super) struct $id { $($(#[$attr])* $field:$ty),* }
        )*
        pub(super) enum Tool { $($id($id)),* }
        impl Tool {
            pub(super) fn parse(name:&str,args:Value)->Result<Self>{
                // Serde can also decode a struct positionally. Routing consent
                // requires the named fields advertised by the tool schema.
                if name == "set_sends" {
                    ensure!(
                        args["patches"].as_array().is_some_and(|items| items.iter().all(|p| {
                            p.is_object() && (p["expected_capture"].is_null() || p["expected_capture"].is_object())
                        })),
                        "Provide an array of send patch objects."
                    );
                }
                Ok(match name {
                    $($name=>Self::$id(serde_json::from_value(args)?),)*
                    _=>bail!("Unknown Faderbird tool")
                })
            }
            fn name(&self)->&'static str { match self {$(Self::$id(_)=>$name),*} }
        }
        pub(super) fn catalog()->&'static Vec<Value>{
            static TOOLS:OnceLock<Vec<Value>>=OnceLock::new();
            TOOLS.get_or_init(||vec![$(json!({
                "name":$name,"description":$description,"inputSchema":schema::<$id>(),
                "annotations":{"readOnlyHint":$read,"openWorldHint":false}
            })),*])
        }
    }
}
fn schema<T: JsonSchema>() -> Value {
    let mut settings = SchemaSettings::draft2020_12();
    settings.inline_subschemas = true;
    let mut schema = settings.into_generator().into_root_schema_for::<T>();
    schema.remove("$schema");
    schema.remove("title");
    schema.into()
}
tools! {
    Profiles "list_profiles" true "List saved mixes. Supply a name to review devices, sends, output modes and missing hardware against the latest scan." {name:Option<String>},
    SaveProfile "save_profile" false "Save the current mix. App channels are excluded. Set replace=true to overwrite." {name:String,replace:Option<bool>},
    RecallProfile "recall_profile" false "Replace the current mix in standby, including session-only apps. Review with list_profiles first." {name:String,confirm:bool},
    DeleteProfile "delete_profile" false "Delete a named mix profile with confirm=true." {name:String,confirm:bool},
    ReplaceInput "replace_input" false "Replace a microphone or app in standby by exact device ID from list_devices. Keeps tuning and mute. Sends default off. To restore, set restore_sends=true and pass this input's reviewed get_status sends array as expected_sends. Any change to the active destination IDs cancels replacement." {input:String,replacement:String,restore_sends:Option<bool>,expected_sends:Option<Vec<String>>},
    Preview "preview_preset" false "Audition a preset on the selected input in Tune without saving. Can immediately change live sound." {input:String,name:String},
    FinishPreview "finish_preset_preview" false "Keep or cancel the named preset audition on this input." {input:String,name:String,keep:bool},
    Signal "check_signal" true "Trace one input with per-route Why silent guidance, first quiet effect, stopping, virtual mic readiness and autosave state. Passing means the route is open. Signal_present measures this input at −80 dBFS or above after send gain, media ducking, channel mode and output gain, before summing and limiting. LUFS and true peak cover the entire mix." {input:String},
    Status "get_status" true "Read running and stopping, virtual mic readiness, autosave, MCP and Broadcast state, device IDs, gains, mute, solo, fallback, offline inputs, active sends, output modes, main output Why silent guidance, first quiet effect and stereo levels with one-second peak hold. Outputs include configured duck_db and live duck_reduction_db. Input processed_stereo is before mute. When plugin_meter_dry is true the insert and downstream meters exclude VST3 processing. Null dB indicates silence." {},
    Devices "list_devices" true "Scan available microphones, playing applications, outputs and installed VST3 plug-ins. Paused players appear separately in paused_applications. Use the returned IDs for changes." {},
    Mix "set_mix" false "Start or stop live processing. Starting can transmit routed audio to other apps. Stop leaves Faderbird Mic connected and silent." {running:bool},
    Connect "connect_microphone" false "Retry attaching Faderbird Mic using the installed driver. Poll get_status for completion." {},
    AddInput "add_input" false "Add a microphone, application or speaker loopback by device ID. Starts with all sends off. Application routes last for this session only." {input:String},
    RemoveInput "remove_input" false "Remove a mixer input and its processing chain by source ID." {input:String},
    Input "set_input" false "Patch an input by ID. Gain -36..24 dB, pan -1..1, delay 0..1000 ms. Use fallback_id 'none' to clear. hold_to_talk false means hold to mute." {input:String,gain_db:Option<f32>,mute:Option<bool>,solo:Option<bool>,mono:Option<bool>,pan:Option<f32>,delay_ms:Option<f32>,fallback_id:Option<String>,key:Option<Key>,hold_to_talk:Option<bool>},
    AddOutput "add_output" false "Add a playback destination or voxarc:mic with all sends off." {output:String},
    RemoveOutput "remove_output" false "Remove a mix destination and its sends. Stop the mix before removing the last one." {output:String},
    Output "set_output" false "Patch gain (-48..12 dB), mute, mode or duck_db (0..24 dB, 0 disables) by exact output ID. stereo preserves channels, mono averages both sides and swap exchanges left and right. Audible microphone sends above -36 dBFS lower only app and playback sends on that output." {
        output:String,gain_db:Option<f32>,mute:Option<bool>,duck_db:Option<f32>,
        #[serde(default, deserialize_with = "output_mode")]
        #[schemars(with = "OutputMode")]
        mode:Option<OutputMode>
    },
    Send "set_send" false "Route one source to one destination or remove that send. Use voxarc:mic for the virtual mic. Set enabled or gain (-60..12 dB) independently. Avoid sending a call app back to itself." {input:String,output:String,enabled:Option<bool>,gain_db:Option<f32>},
    Sends "set_sends" false "Apply send switches together. Use exact input and output IDs from get_status. Set expected_enabled to whether inputs[].sends contains the output ID, and enabled to the desired state. To enable a send with a backup mic, copy capture_review into expected_capture. A changed capture, stale switch, duplicate, missing or unsafe route rejects the entire batch. Can transmit live audio. Gains, mute and solo stay unchanged." {patches:Vec<SendPatch>},
    Reference "set_echo_reference" false "Set the playback device used for echo cancellation. Use 'none' to clear after disabling Echo." {output:String},
    Presets "list_presets" true "List built-in and saved sounds. Pass an input ID to see current and alternate tunings for that source." {input:Option<String>},
    SavePreset "save_preset" false "Save the portable effects on one input under a local name (1-32 characters). Use replace only to overwrite a saved preset. Excludes device gain, sends, echo and plug-ins." {input:String,name:String,replace:Option<bool>},
    ApplyPreset "apply_preset" false "Apply a preset to one input and keep its previous tuning for A/B comparison. Does not change gain, mute, routing, echo cancellation or VST3." {input:String,name:String},
    SwapPreset "swap_preset" false "Swap the current and previous tuning of this input. The previous tuning is available only in this session." {input:String},
    DeletePreset "delete_preset" false "Delete a saved preset by name with confirm=true. Leaves the live sound unchanged. Built-in presets cannot be removed." {name:String,confirm:bool},
    Chain "get_chain" true "Read the ordered effects, parameter names, units, ranges, defaults and current values, VST3 controls and EQ response_preview points in Hz and dB. EQ preview includes all three bands even when bypassed." {input:String},
    Effect "set_effect" false "Patch a single stage using parameter names from get_chain. Reset restores default parameter values before applying a patch." {input:String,effect:Fx,enabled:Option<bool>,parameters:Option<BTreeMap<String,f32>>,reset:Option<bool>},
    Move "move_effect" false "Move a stage to an absolute position in this input's chain (1 through 17)." {input:String,effect:Fx,position:usize},
    Plugin "set_plugin" false "Select a trusted VST3 path returned by list_devices or 'none' to clear. Selecting bypasses it until set_effect enables Plugin. Automation uses discovered control IDs and normalized 0..1 values." {input:String,path:Option<String>,controls:Option<BTreeMap<u32,f32>>},
    Broadcast "get_broadcast" true "Refresh NVIDIA Broadcast devices and effect settings using the current connection." {},
    Through "route_broadcast_mix" false "Use Faderbird Mic as NVIDIA Broadcast input over local HTTP. Select Microphone (NVIDIA Broadcast) in the receiving app. Never send the return to Faderbird Mic." {},
    Volume "set_playback_volume" false "Change Windows master volume (0..100 percent) or mute for a playback endpoint, affecting all apps." {output:String,percent:Option<f32>,mute:Option<bool>},
    NvDevice "set_broadcast_device" false "Change NVIDIA Broadcast's active device by kind and ID from get_broadcast." {kind:Kind,device_id:String},
    NvEffect "set_broadcast_effect" false "Change an NVIDIA effect by ID and resolve conflicting effects. Use parameters from get_broadcast. File paths are not accepted." {effect:String,enabled:bool,parameters:Option<BTreeMap<String,Value>>},
    Resolution "set_broadcast_resolution" false "Select a resolution and frame rate listed for the active NVIDIA camera." {device_id:String,width:u32,height:u32,frame_rate:f64},
}

fn status(s: &State) -> Value {
    let mic = crate::ui::MicrophoneStatus::from_state(s);
    let routes = crate::signal::Routes::new(s);
    let inputs:Vec<_>=s.session.inputs.iter().enumerate().map(|(i,ch)|{
        let meter = routes.live_input(i);
        let m = meter.cloned().unwrap_or_default();
        let sends = crate::ui::active_send_ids(&s.session.outputs, ch);
        let gains: BTreeMap<_,_>=s.session.outputs.iter().zip(&ch.send_gain).map(|(o,g)|(&o.device.id,g)).collect();
        json!({"send_gain_db":gains,"id":ch.source.id,"name":ch.source.name,"gain_db":ch.gain,"mute":ch.mute,"solo":ch.solo,
            "active_source":crate::signal::active_source(ch, meter),
            "capture_review":routes.capture_review(i),
            "why_silent":routes.main_diagnosis(i, &mic),"first_quiet_effect":routes.first_quiet_effect(i),
            "mono":ch.mono,"pan":ch.pan,"delay_ms":ch.delay,"fallback":ch.fallback,"using_fallback":m.backup,"offline":m.offline,"capture_error":m.capture_error.as_deref(),
            "key":ch.push_key_name().unwrap_or("Invalid"),"hold_to_talk":ch.talk,
            "plugin_meter_dry":m.plugin_meter_dry,
            "processed_stereo":crate::signal::stereo(m.stereo),"replacement_candidate":s.mic_replacement(ch),"gate_open":m.gate_open,"peak_db":db(m.peak),"sends":sends})
    }).collect();
    let outputs: Vec<_> = s
        .session
        .outputs
        .iter()
        .enumerate()
        .map(|(i, o)| {
            json!({
                "id":o.device.id,"name":o.device.name,"gain_db":o.gain,"mute":o.mute,"mode":o.mode,
                "duck_db":o.duck_db,"duck_reduction_db":routes.duck_reduction_db(i),
                "offline":s.meters.output_error(i).is_some(),"output_error":s.meters.output_error(i),
                "stereo":crate::signal::stereo(s.meters.stereo_outputs.get(i).copied().unwrap_or_default()),"loudness":s.meters.loudness.get(i),"peak_db":db(s.meters.outputs.get(i).copied().unwrap_or_default())
            })
        })
        .collect();
    crate::signal::with_readiness(
        s,
        &mic,
        json!({"preset_preview":s.active_preset_preview().map(|p| json!({"input":p.source_id,"name":p.preset})), "frames":s.meters.frames,"inputs":inputs,"outputs":outputs,
        "echo_reference":s.session.reference,"echo_reference_error":s.meters.reference_error.as_deref(),"error":s.error,
        "broadcast":s.nv.transport,"broadcast_detected":s.nv_detected,"broadcast_mix":s.nv.through_mix(),"mcp_url":s.mcp.url()}),
    )
}
fn input_index(session: &Session, id: &str) -> Result<usize> {
    session
        .inputs
        .iter()
        .position(|c| c.source.id == id)
        .context("Unknown input ID. Check get_status.")
}
fn output_index(session: &Session, id: &str) -> Result<usize> {
    session
        .outputs
        .iter()
        .position(|o| o.device.id == id || (id == "blood:mic" && o.device.is_mixer()))
        .context("Unknown output ID. Check get_status.")
}
fn presets(s: &State, input: Option<&Channel>) -> Value {
    let entries: Vec<_> = s
        .presets
        .iter()
        .map(|p| {
            json!({
                "name":p.name, "built_in":p.built_in(), "description":p.description,
                "effects":p.effects().collect::<Vec<_>>(), "matches":input.map(|ch| p.matches(ch)),
            })
        })
        .collect();
    json!({"presets":entries, "problem":s.presets.problem,
           "current":input.and_then(|ch|s.presets.current(ch)),
           "alternate":input.and_then(|ch|s.presets.alternate(ch))})
}
fn chain(s: &State, id: &str) -> Result<Value> {
    let i = input_index(&s.session, id)?;
    let ch = &s.session.inputs[i];
    let meter = crate::signal::Routes::new(s).live_input(i);
    let stages:Vec<_>=ch.stages.iter().map(|stage|{
        let parameters:Vec<_>=stage.kind.params().iter().zip(&stage.values).map(|(p,value)|
            json!({"name":p.0,"min":p.1,"max":p.2,"default":p.3,"unit":p.4,"value":value})
        ).collect();
        let level=meter.map(|m|m.levels[stage.kind as usize]).unwrap_or_default();
        let mut data = json!({"effect":stage.kind,"name":stage.kind.name(),"enabled":stage.on,"parameters":parameters,
            "gain_reduction_db":level.reduction_db,"input_peak_db":db(level.before),"output_peak_db":db(level.after)});
        if stage.kind == Fx::Eq {
            let response = crate::dsp::eq_response(&stage.values);
            let mut frequencies = vec![63., 125., 250., 500., 1000., 2000., 4000., 8000., 16000.];
            frequencies.extend(stage.values.iter().step_by(3).copied());
            frequencies.sort_by(f32::total_cmp);
            frequencies.dedup();
            data["response_preview"] = Value::Array(frequencies.into_iter()
                .map(|hz| json!({"hz":hz, "gain_db":response(hz)})).collect());
        }
        data
    }).collect();
    let controls:Vec<_>=s.meters.controls.get(i).into_iter().flat_map(|c|c.iter()).map(|(id,name,default)|
        json!({"id":id,"name":name,"value":ch.controls.get(id).unwrap_or(default)})).collect();
    Ok(
        json!({"input":id,"stages":stages,"plugin":ch.plugin,"controls":controls,
        "plugin_meter_dry":meter.is_some_and(|m| m.plugin_meter_dry),
        "preset":s.presets.current(ch),"alternate":s.presets.alternate(ch)}),
    )
}
fn bounded(value: f32, min: f32, max: f32) -> Result<f32> {
    ensure!(
        (min..=max).contains(&value),
        "Value must be between {min} and {max}"
    );
    Ok(value)
}
fn nv_state(s: &State) -> Value {
    json!({"mix_input":s.nv.through_mix(),"transport":s.nv.transport,"devices":s.nv.devices,"effects":s.nv.state})
}
enum Outcome {
    Data(Value),
    WaitNv,
    WaitAudio,
    WaitDevices,
}
impl Tool {
    pub(super) fn dispatch(self, s: &mut State, tx: Reply) {
        s.mcp.calls += 1;
        s.mcp.last_tool = self.name().into();
        let result = match self.run(s) {
            Ok(Outcome::WaitNv) => {
                s.mcp.nv_reply = Some(tx);
                return;
            }
            Ok(Outcome::WaitAudio) => {
                s.mcp.start_reply = Some(tx);
                return;
            }
            Ok(Outcome::WaitDevices) => {
                s.mcp.next_device_replies.push(tx);
                start_next_devices(s);
                return;
            }
            Ok(Outcome::Data(data)) => Ok(data),
            Err(e) => Err(e),
        };
        let _ = tx.send(result);
    }
    fn run(self, s: &mut State) -> Result<Outcome> {
        use Outcome::*;
        // Edits return live state too. Consume queued capture transitions
        // before the command can change the topology those reports refer to.
        s.drain_reports();
        let data = match self {
            Self::Status(_) => status(s),
            Self::Sends(a) => {
                s.apply_sends(&a.patches)?;
                status(s)
            }
            Self::Profiles(a) => {
                let names = s.profiles.iter().map(|p| &p.name).collect::<Vec<_>>();
                let review = a
                    .name
                    .as_deref()
                    .map(|name| {
                        let p = s.profiles.find(name).context("Unknown profile")?;
                        Ok::<_, anyhow::Error>(crate::profiles::review(
                            p,
                            &s.devices,
                            s.mic.is_some(),
                        ))
                    })
                    .transpose()?;
                json!({"profiles":names, "review":review, "error":s.profiles.problem})
            }
            Self::SaveProfile(a) => {
                let previous = s.profiles.find(&a.name).map(|p| p.name.clone());
                let summary = s.save_profile(&a.name, a.replace.unwrap_or(false))?;
                if let Some(name) = previous {
                    s.profiles_ui.profile_changed(&name, Some(&summary.name));
                }
                json!(summary)
            }
            Self::RecallProfile(a) => {
                ensure!(a.confirm, "Confirm recall with confirm=true");
                s.recall_profile(&a.name)?;
                status(s)
            }
            Self::DeleteProfile(a) => {
                ensure!(a.confirm, "Confirm deletion with confirm=true");
                let removed = s.profiles.remove(&a.name)?;
                s.profiles_ui.profile_changed(&removed, None);
                json!({"deleted":a.name})
            }
            Self::ReplaceInput(a) => {
                crate::ui::replace_input(
                    s,
                    a.input,
                    &a.replacement,
                    a.restore_sends.unwrap_or(false),
                    a.expected_sends,
                )?;
                status(s)
            }
            Self::Preview(a) => {
                let index = input_index(&s.session, &a.input)?;
                s.presets.preview(&s.session.inputs[index], &a.name)?;
                s.set_tab(crate::ui::TUNE);
                s.select(index);
                s.set_inspector(crate::Inspector::Presets);
                s.start_preset_preview(&a.name);
                ensure!(s.error.is_empty(), "{}", s.error);
                status(s)
            }
            Self::FinishPreview(a) => {
                let preset = s.presets.find(&a.name).context("Unknown preset")?;
                ensure!(
                    s.active_preset_preview()
                        .is_some_and(|p| p.source_id == a.input && p.preset == preset.name),
                    "No matching active preview"
                );
                if a.keep {
                    s.keep_preset_preview();
                } else {
                    s.cancel_preset_preview();
                }
                status(s)
            }
            Self::Signal(a) => crate::signal::report(s, input_index(&s.session, &a.input)?),
            Self::Devices(_) => return Ok(WaitDevices),
            Self::Volume(a) => {
                if let Some(percent) = a.percent {
                    bounded(percent, 0., 100.)?;
                }
                json!(s.set_volume(a.output, a.percent, a.mute)?)
            }
            Self::Presets(a) => {
                let index = a
                    .input
                    .as_deref()
                    .map(|id| input_index(&s.session, id))
                    .transpose()?;
                presets(s, index.map(|i| &s.session.inputs[i]))
            }
            Self::SavePreset(a) => {
                let ch = &s.session.inputs[input_index(&s.session, &a.input)?];
                let pending_delete = s
                    .presets
                    .find(&a.name)
                    .is_some_and(|p| s.remove_preset.as_ref() == Some(&p.name));
                s.presets.save(ch, &a.name, a.replace.unwrap_or(false))?;
                if pending_delete {
                    s.remove_preset = None;
                }
                presets(s, Some(ch))
            }
            Self::DeletePreset(a) => {
                ensure!(a.confirm, "Confirm deletion with confirm=true");
                s.presets.remove(&a.name)?;
                s.remove_preset = None;
                presets(s, None)
            }
            Self::Chain(args) => chain(s, &args.input)?,
            Self::Connect(_) => {
                ensure!(cfg!(windows), "USB microphone requires Windows");
                s.attach();
                status(s)
            }
            Self::Mix(args) => {
                s.start_when_ready = false;
                if !args.running && s.engine.is_none() {
                    s.persist_mix_intent(false, std::time::Instant::now())?;
                }
                if args.running != s.engine.is_some() {
                    if args.running {
                        ensure!(
                            !s.session.inputs.is_empty() && !s.session.outputs.is_empty(),
                            "Select inputs and outputs first"
                        );
                    }
                    s.toggle();
                    ensure!(s.error.is_empty(), "{}", s.error);
                    if args.running {
                        return Ok(WaitAudio);
                    }
                }
                status(s)
            }
            Self::Broadcast(_)
            | Self::Through(_)
            | Self::NvDevice(_)
            | Self::NvEffect(_)
            | Self::Resolution(_) => {
                ensure!(
                    s.waiting.is_none(),
                    "Broadcast request in progress. Retry shortly."
                );
                let action = self.nv_action(s)?;
                s.nvidia(action);
                ensure!(s.waiting.is_some(), "{}", s.error);
                return Ok(WaitNv);
            }
            _ => {
                let mut next = s.session.clone();
                let editing_inputs = matches!(&self, Self::AddInput(_) | Self::RemoveInput(_));
                let applying_preset = matches!(&self, Self::ApplyPreset(_) | Self::SwapPreset(_));
                let edited = match &self {
                    Self::ApplyPreset(a) => Some(a.input.clone()),
                    Self::SwapPreset(a) => Some(a.input.clone()),
                    Self::Effect(a) => Some(a.input.clone()),
                    Self::Move(a) => Some(a.input.clone()),
                    Self::Plugin(a) => Some(a.input.clone()),
                    _ => None,
                };
                self.edit(&mut next, s)?;
                s.validate_mix_edit(&next, edited.is_some())?;
                if s.session != next {
                    let selected = s.selected_in(&next.inputs);
                    if let Some(i) = selected
                        && edited.as_ref() == Some(&next.inputs[i].source.id)
                    {
                        if !tuning(&s.session.inputs[s.selected]).eq(tuning(&next.inputs[i])) {
                            s.preset_tuning_revision = s.preset_tuning_revision.wrapping_add(1);
                        }
                        if applying_preset {
                            s.history.fill(Default::default());
                        }
                    }
                    s.session = next;
                    if editing_inputs {
                        s.inputs_changed(selected, 0);
                    } else {
                        s.changed();
                    }
                } else if applying_preset
                    && s.active_preset_preview()
                        .is_some_and(|preview| edited.as_ref() == Some(&preview.source_id))
                {
                    // Reapplying the committed tuning ends only this input's audition.
                    s.cancel_preset_preview();
                }
                if let Some(id) = edited {
                    chain(s, &id)?
                } else {
                    status(s)
                }
            }
        };
        Ok(Data(data))
    }

    fn edit(self, session: &mut Session, s: &State) -> Result<()> {
        let input = |id: &str| input_index(&s.session, id);
        let output = |id: &str| output_index(&s.session, id);
        let mic = |id: &str| {
            s.devices
                .inputs
                .iter()
                .find(|d| d.id == id && !d.cable())
                .cloned()
                .context("Unknown microphone. Run list_devices.")
        };
        let playback = |id: &str| {
            s.devices
                .playback_outputs()
                .find(|d| d.id == id)
                .cloned()
                .context("Choose an output from list_devices without 16ch in its name.")
        };
        match self {
            Self::AddInput(a) => {
                ensure!(input(&a.input).is_err(), "Input already present");
                let dev = if let Some(d) = s
                    .devices
                    .apps
                    .iter()
                    .chain(&s.devices.paused_apps)
                    .chain(s.devices.loopbacks().iter())
                    .find(|d| d.id == a.input)
                {
                    d.clone()
                } else {
                    ensure!(
                        !a.input.starts_with("pid:"),
                        "App selection expired. Run list_devices and choose the full app ID."
                    );
                    mic(&a.input)?
                };
                session
                    .inputs
                    .push(s.devices.new_channel(dev, session.outputs.len())?);
            }
            Self::RemoveInput(a) => {
                session.inputs.remove(input(&a.input)?);
            }
            Self::AddOutput(a) => {
                ensure!(output(&a.output).is_err(), "Output already present");
                session.add_bus(
                    if cfg!(windows)
                        && (a.output == Device::virtual_mic().id || a.output == "blood:mic")
                    {
                        s.check_mic_output()?;
                        Device::virtual_mic()
                    } else {
                        playback(&a.output)?
                    },
                );
            }
            Self::RemoveOutput(a) => session.remove_bus(output(&a.output)?),
            Self::Send(a) => {
                let c = &mut session.inputs[input(&a.input)?];
                let i = output(&a.output)?;
                ensure!(
                    a.enabled.is_some() || a.gain_db.is_some(),
                    "Set enabled or gain_db"
                );
                if let Some(enabled) = a.enabled {
                    c.set_send(i, enabled)?;
                }
                if let Some(db) = a.gain_db {
                    c.send_gain[i] = bounded(db, -60., 12.)?;
                }
            }
            Self::Reference(a) => {
                ensure!(
                    cfg!(all(windows, not(feature = "portable"))) || a.output == "none",
                    "Echo loopback requires Windows"
                );
                session.reference = if a.output == "none" {
                    None
                } else {
                    let dev = playback(&a.output)?;
                    ensure!(
                        !dev.cable(),
                        "Choose physical playback for the echo reference"
                    );
                    Some(dev)
                }
            }
            Self::Output(a) => {
                let bus = &mut session.outputs[output(&a.output)?];
                if let Some(mode) = a.mode {
                    ensure!(
                        bus.device.id == a.output,
                        "Use the exact output ID from get_status."
                    );
                    bus.mode = mode;
                }
                if let Some(g) = a.gain_db {
                    bus.gain = bounded(g, -48., 12.)?
                }
                if let Some(m) = a.mute {
                    bus.mute = m
                }
                if let Some(db) = a.duck_db {
                    bus.duck_db = bounded(db, 0., crate::model::Bus::MAX_DUCK_DB)?;
                }
            }
            Self::Input(a) => {
                let ch = &mut session.inputs[input(&a.input)?];
                if let Some(v) = a.gain_db {
                    ch.gain = bounded(v, -36., 24.)?
                }
                if let Some(v) = a.pan {
                    ch.pan = bounded(v, -1., 1.)?
                }
                if let Some(v) = a.delay_ms {
                    ch.delay = bounded(v, 0., 1000.)?
                }
                if let Some(v) = a.mute {
                    ch.mute = v
                }
                if let Some(v) = a.solo {
                    ch.solo = v
                }
                if let Some(v) = a.mono {
                    ch.mono = v
                }
                if let Some(v) = a.hold_to_talk {
                    ch.talk = v
                }
                if let Some(v) = a.key {
                    ensure!(
                        cfg!(all(windows, not(feature = "portable"))) || matches!(v, Key::Off),
                        "Global push keys require Windows"
                    );
                    ch.key = match v {
                        Key::Off => 0,
                        Key::F7 => 0x76,
                        Key::F8 => 0x77,
                        Key::F9 => 0x78,
                        Key::F10 => 0x79,
                    }
                }
                if let Some(id) = a.fallback_id {
                    ensure!(id != a.input, "Backup must be a different microphone");
                    ch.fallback = if id == "none" { None } else { Some(mic(&id)?) };
                }
            }
            Self::ApplyPreset(a) => s
                .presets
                .apply(&mut session.inputs[input(&a.input)?], Some(&a.name))?,
            Self::SwapPreset(a) => s
                .presets
                .apply(&mut session.inputs[input(&a.input)?], None)?,
            Self::Effect(a) => {
                let index = input(&a.input)?;
                let ch = &mut session.inputs[index];
                let (stage, fx) = ch
                    .stages
                    .iter_mut()
                    .enumerate()
                    .find(|(_, f)| f.kind == a.effect)
                    .context("Missing stage")?;
                if let Some(on) = a.enabled {
                    fx.on = on
                }
                if a.reset == Some(true) {
                    fx.values = Stage::new(a.effect).values
                }
                let mut seen = std::collections::HashSet::new();
                for (key, v) in a.parameters.unwrap_or_default() {
                    let (i, p) = a
                        .effect
                        .params()
                        .iter()
                        .enumerate()
                        .find(|(_, p)| p.0.eq_ignore_ascii_case(&key))
                        .context("Unknown parameter. Check get_chain.")?;
                    ensure!(seen.insert(i), "Duplicate parameter: {}", p.0);
                    fx.values[i] = bounded(v, p.1, p.2).with_context(|| key)?;
                }
                // Changing an active insert can end an audition and reopen the plug-in.
                // Compare the final stage so no-op patches and bypass need no file access.
                if fx.kind == Fx::Plugin && fx.on && *fx != s.session.inputs[index].stages[stage] {
                    s.check_plugin_enable(ch.plugin.as_deref())?;
                }
            }
            Self::Move(a) => {
                ensure!(
                    (1..=ORDER.len()).contains(&a.position),
                    "Invalid chain position"
                );
                let stages = &mut session.inputs[input(&a.input)?].stages;
                let index = stages
                    .iter()
                    .position(|f| f.kind == a.effect)
                    .context("Missing stage")?;
                let fx = stages.remove(index);
                stages.insert(a.position - 1, fx);
            }
            Self::Plugin(a) => {
                let i = input(&a.input)?;
                let ch = &mut session.inputs[i];
                if let Some(path) = a.path {
                    ensure!(
                        a.controls.is_none(),
                        "Set controls after enabling the selected plugin"
                    );
                    let plugin = if path == "none" {
                        None
                    } else {
                        Some(
                            s.plugins
                                .iter()
                                .find(|p| p.to_str() == Some(&path))
                                .context("Use an exact scanned VST3 path")?
                                .clone(),
                        )
                    };
                    ch.select_plugin(plugin)?;
                }
                for (id, v) in a.controls.unwrap_or_default() {
                    ensure!(
                        ch.active(Fx::Plugin)
                            && s.meters
                                .controls
                                .get(i)
                                .is_some_and(|controls| controls.iter().any(|p| p.0 == id)),
                        "Unknown control. Enable the insert, start mixing and check get_chain."
                    );
                    ch.controls.insert(id, bounded(v, 0., 1.)?);
                }
            }
            _ => bail!("Expected a mixer edit"),
        }
        Ok(())
    }
    fn nv_action(self, s: &mut State) -> Result<Action> {
        Ok(match self {
            Self::Broadcast(_) => Action::Refresh,
            Self::Through(_) => s.broadcast_mix()?,
            Self::NvDevice(a) => {
                let kind = match a.kind {
                    Kind::Camera => "camera",
                    Kind::Speaker => "speaker",
                    Kind::Microphone => "microphone",
                };
                ensure!(
                    s.nv.devices[format!("{kind}s")]
                        .as_array()
                        .is_some_and(|l| l.iter().any(|d| d["id"] == a.device_id)),
                    "Unknown device. Refresh get_broadcast."
                );
                Action::Device(kind.to_string(), a.device_id)
            }
            Self::NvEffect(a) => {
                let effect = ["microphone", "camera", "speaker"]
                    .iter()
                    .map(|k| &s.nv.state[*k][&a.effect])
                    .find(|v| v["enabled"].is_boolean())
                    .context("Unknown effect. Refresh get_broadcast.")?;
                let params = a.parameters.unwrap_or_default();
                for (k, v) in &params {
                    ensure!(
                        effect.get(k).is_some()
                            && match k.as_str() {
                                "strength" | "warmth" | "zoom" =>
                                    v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)),
                                "micProfile" => matches!(
                                    v.as_str(),
                                    Some("default" | "bright" | "full" | "warm")
                                ),
                                "mode" => matches!(v.as_str(), Some("performance" | "quality")),
                                "model" => matches!(
                                    v.as_str(),
                                    Some("performance" | "balanced" | "quality")
                                ),
                                "faceTracking" => v.is_boolean(),
                                "multiplier" => matches!(v.as_u64(), Some(2 | 4)),
                                "outputHeight" =>
                                    matches!(v.as_u64(), Some(720 | 1080 | 1440 | 2160)),
                                _ => false,
                            },
                        "Unsupported NVIDIA parameter or value for {k}"
                    );
                }
                ensure!(
                    a.enabled || params.is_empty(),
                    "Set parameters while enabling the effect"
                );
                Action::Effect(
                    a.effect,
                    a.enabled,
                    if params.is_empty() {
                        Value::Null
                    } else {
                        json!(params)
                    },
                )
            }
            Self::Resolution(a) => {
                let size = s.nv.devices["cameras"]
                    .as_array()
                    .and_then(|c| {
                        c.iter()
                            .find(|v| v["active"] == true && v["id"] == a.device_id)
                    })
                    .and_then(|c| c["availableResolutions"].as_array())
                    .and_then(|list| {
                        list.iter().find(|r| {
                            r["width"] == a.width
                                && r["height"] == a.height
                                && r["frameRate"].as_f64() == Some(a.frame_rate)
                        })
                    })
                    .context("Choose an available resolution on the active camera")?;
                Action::Resolution(a.device_id, size.clone())
            }
            _ => bail!("Expected an NVIDIA command"),
        })
    }
}

fn start_next_devices(s: &mut State) {
    if s.mcp.device_replies.is_empty()
        && !s.mcp.next_device_replies.is_empty()
        && s.discovery.start_refresh()
    {
        s.mcp.device_replies = std::mem::take(&mut s.mcp.next_device_replies);
    }
}

fn finish_devices(s: &mut State) {
    s.mcp.device_replies.retain(|tx| !tx.is_closed());
    s.mcp.next_device_replies.retain(|tx| !tx.is_closed());
    if s.mcp.device_replies.is_empty() {
        s.discovery.release_finished();
    } else if let Some(outcome) = s.discovery.finish_refresh()
        && let Some(last) = s.mcp.device_replies.pop()
    {
        let result = outcome.map(|()| {
            // Clients resolve volume names from playback. Omitting a 16ch endpoint
            // can turn an ambiguous name into a match for the wrong device.
            let playback = s
                .devices
                .outputs
                .iter()
                .filter(|d| !d.is_mixer() && d.id != "blood:mic");
            json!({
                "microphones": s.devices.inputs,
                "applications": s.devices.apps,
                "paused_applications": s.devices.paused_apps,
                "playback": playback.collect::<Vec<_>>(),
                "loopbacks": s.devices.loopbacks(),
                "volumes": s.devices.volumes,
                "virtual_microphone": cfg!(windows).then(Device::virtual_mic),
                "plugins": s.plugins,
            })
        });
        for tx in s.mcp.device_replies.drain(..) {
            let _ = tx.send(result.clone().map_err(anyhow::Error::msg));
        }
        let _ = last.send(result.map_err(anyhow::Error::msg));
    }
    start_next_devices(s);
}

pub(super) fn finish(s: &mut State) {
    finish_devices(s);
    if s.waiting.is_none()
        && let Some(tx) = s.mcp.nv_reply.take()
    {
        let _ = tx.send(if s.nv.transport.is_empty() {
            Err(anyhow::anyhow!("{}", s.nv_error))
        } else {
            Ok(nv_state(s))
        });
    }
    if (s.engine.is_none() || s.meters.frames > 0)
        && let Some(tx) = s.mcp.start_reply.take()
    {
        let _ = tx.send(if s.engine.is_none() {
            Err(anyhow::anyhow!("Could not start mix. {}", s.error))
        } else {
            Ok(status(s))
        });
    }
}

#[test]
fn status_reports_only_supported_push_keys() {
    let mut state = State::test_state();
    state
        .session
        .inputs
        .push(Channel::new(Device::default(), 0));
    for (key, name) in [
        (0, "Off"),
        (1, "Invalid"),
        (0x76, "F7"),
        (0x77, "F8"),
        (0x78, "F9"),
        (0x79, "F10"),
        (255, "Invalid"),
    ] {
        state.session.inputs[0].key = key;
        assert_eq!(status(&state)["inputs"][0]["key"], name);
    }
}
