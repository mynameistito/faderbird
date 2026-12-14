#![cfg_attr(windows, windows_subsystem = "windows")]
mod audio;
mod broadcast;
mod cli;
#[cfg(windows)]
mod desktop;
mod discovery;
mod dsp;
mod launch;
mod mcp;
#[cfg(windows)]
mod microphone;
#[cfg(not(windows))]
#[path = "microphone_unavailable.rs"]
mod microphone;
mod model;
mod presets;
mod profiles;
mod session_store;
mod signal;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod tray;
mod ui;
mod updates;

use audio::{Devices, Engine, Meters};
use broadcast::{Action, Broadcast};
use microphone::Microphone;
use model::{Channel, Device, Fx, Session};
use rune::{AppSpec, Tx};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Inspector {
    Effect,
    Input,
    Presets,
}

#[derive(Default, Clone, Copy)]
struct StartupFlags {
    migrate_mic: bool,
    setup: bool,
    start_mix: bool,
}

impl StartupFlags {
    fn parse(args: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut flags = Self::default();
        let mut login = false;
        for arg in args {
            match arg.as_ref() {
                "--migrate-mic" => flags.migrate_mic = true,
                "--setup" => flags.setup = true,
                "--start-mix" => flags.start_mix = true,
                "--login" => login = true,
                _ => {}
            }
        }
        flags.start_mix &= !login;
        flags
    }
}

#[cfg(test)]
type VolumeCall = (String, Option<f32>, Option<bool>);

struct State {
    loading: bool,
    #[cfg(windows)]
    desktop: desktop::Desktop,
    mcp: mcp::Control,
    session: Session,
    session_store: session_store::SessionStore,
    devices: Devices,
    discovery: discovery::Discovery,
    engine: Option<Engine>,
    retiring: Option<thread::JoinHandle<()>>,
    mic: Option<Microphone>,
    attaching: Option<Receiver<anyhow::Result<Microphone>>>,
    mic_error: String,
    installing: bool,
    start_when_ready: bool,
    meters: Meters,
    // A mic keeps its revision if rows move or it is removed and re-added.
    capture_revisions: HashMap<String, u64>,
    live_edit: u64,
    duck_edits: Vec<u64>,
    tab: usize,
    desk: ui::Desk,
    guide: ui::Guide,
    self_test: ui::SelfTest,
    comparison: ui::Comparison,
    source_edit: ui::SourceEdit,
    credits: ui::Credits,
    updates: updates::Updates,
    selected: usize,
    fx: Fx,
    inspector: Inspector,
    eq_band: usize,
    eq_levels: bool,
    presets: presets::Library,
    preset_name: rune::TextEdit,
    remove_preset: Option<String>,
    profiles: profiles::Library,
    profiles_ui: ui::Profiles,
    preset_preview: Option<presets::Preview>,
    #[cfg(test)]
    live_sink: Option<mpsc::Sender<Session>>,
    nv: Broadcast,
    waiting: Option<Receiver<anyhow::Result<Broadcast>>>,
    nv_detected: bool,
    nv_error: String,
    restore_broadcast: bool,
    refresh_after_attach: bool,
    pending_mic: Option<String>,
    reads_mic: bool,
    section: usize,
    error: String,
    save: Option<Instant>,
    plugins: Vec<PathBuf>,
    drag: Option<ui::StageDrag>,
    history: [dsp::StageLevel; 80],
    number: Option<ui::NumberEdit>,
    #[cfg(test)]
    volume_calls: Option<Vec<VolumeCall>>,
}
// A failed autosave still represents unsaved user edits. Keep it pending
// with a backoff, including when an update needs to flush it immediately.
fn save_pending(
    pending: &mut Option<Instant>,
    save: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if pending.is_some() {
        if let Err(error) = save() {
            *pending = Some(Instant::now() + Duration::from_secs(5));
            return Err(error);
        }
        *pending = None;
    }
    Ok(())
}

impl State {
    fn default_session(devices: &Devices) -> Session {
        let mut s = Session::default();
        if cfg!(windows) {
            s.add_bus(Device::virtual_mic());
        }
        for mic in devices
            .inputs
            .iter()
            .filter(|d| !d.cable() && !d.name.contains("NVIDIA Broadcast"))
        {
            let mut ch = Channel::new(mic.clone(), s.outputs.len());
            ch.mute = !s.inputs.is_empty();
            s.inputs.push(ch);
        }
        s
    }

    fn initial_selected(session: &Session) -> usize {
        let solo = session.inputs.iter().any(|ch| ch.solo);
        session
            .inputs
            .iter()
            .position(|ch| {
                !ch.mute
                    && (!solo || ch.solo)
                    && session
                        .outputs
                        .iter()
                        .zip(&ch.sends)
                        .any(|(bus, &send)| send && !bus.mute && bus.device.is_mixer())
            })
            .or_else(|| {
                session
                    .inputs
                    .iter()
                    .position(|ch| !ch.mute && (!solo || ch.solo))
            })
            .unwrap_or(0)
    }

    #[cfg(test)]
    fn test_state() -> Self {
        // Unit tests provide their own inputs. Don't open real audio, load
        // a user's saved session or make a Broadcast request on test threads.
        let mut state = Self::with_store(
            Session::default(),
            Devices::default(),
            session_store::SessionStore::ephemeral(),
        );
        state.discovery = discovery::Discovery::noop();
        state.volume_calls = Some(Vec::new());
        state
    }

    fn with_store(
        session: Session,
        devices: Devices,
        session_store: session_store::SessionStore,
    ) -> Self {
        let selected = Self::initial_selected(&session);
        Self {
            #[cfg(windows)]
            desktop: desktop::Desktop::default(),
            loading: false,
            mcp: mcp::Control::default(),
            session,
            session_store,
            devices,
            discovery: discovery::Discovery::new(),
            engine: None,
            retiring: None,
            mic: None,
            attaching: None,
            mic_error: String::new(),
            installing: false,
            start_when_ready: false,
            meters: Meters::default(),
            capture_revisions: HashMap::new(),
            live_edit: 0,
            duck_edits: Vec::new(),
            tab: 0,
            desk: ui::Desk::default(),
            guide: ui::Guide::default(),
            self_test: ui::SelfTest::default(),
            comparison: ui::Comparison::default(),
            source_edit: ui::SourceEdit::default(),
            credits: ui::Credits::default(),
            updates: updates::Updates::default(),
            selected,
            fx: Fx::Compress,
            inspector: Inspector::Effect,
            eq_band: 0,
            eq_levels: false,
            presets: presets::Library::default(),
            preset_name: rune::TextEdit::new(String::new()),
            remove_preset: None,
            profiles: profiles::Library::default(),
            profiles_ui: ui::Profiles::default(),
            preset_preview: None,
            #[cfg(test)]
            live_sink: None,
            nv: Broadcast::default(),
            waiting: None,
            nv_detected: false,
            nv_error: String::new(),
            restore_broadcast: false,
            refresh_after_attach: false,
            pending_mic: None,
            reads_mic: false,
            section: 0,
            error: String::new(),
            save: None,
            plugins: Vec::new(),
            drag: None,
            history: [dsp::StageLevel::default(); 80],
            number: None,
            #[cfg(test)]
            volume_calls: None,
        }
    }
    fn attach(&mut self) {
        self.connect(false)
    }
    fn install_driver(&mut self) {
        if self.engine.is_some() {
            self.error = "Stop the mix before installing the USB driver.".into();
            return;
        }
        self.connect(true)
    }
    fn connect(&mut self, install: bool) {
        if self.attaching.is_some() || self.mic.is_some() {
            return;
        }
        self.installing = install;
        self.mic_error.clear();
        let (tx, rx) = mpsc::channel();
        self.attaching = Some(rx);
        thread::spawn(move || {
            let result = (|| {
                if install && !microphone::installed() {
                    microphone::setup(false)?
                }
                Microphone::attach()
            })();
            let _ = tx.send(result);
        });
    }
    fn broadcast_mix(&self) -> anyhow::Result<Action> {
        anyhow::ensure!(
            self.mic.is_some() && self.session.outputs.iter().any(|b| b.device.is_mixer()),
            "Connect VoxArc Mic and add it in Routing first."
        );
        let id = self
            .nv
            .mix_device()
            .and_then(|d| d["id"].as_str())
            .ok_or_else(|| anyhow::anyhow!("Refresh Broadcast to find VoxArc Mic."))?;
        Ok(Action::Device("microphone".into(), id.into()))
    }
    fn set_volume(
        &mut self,
        id: String,
        percent: Option<f32>,
        mute: Option<bool>,
    ) -> anyhow::Result<audio::Volume> {
        let current =
            self.devices.volumes.get(&id).copied().ok_or_else(|| {
                anyhow::anyhow!("Choose a Windows speaker or headphone endpoint.")
            })?;
        #[cfg(test)]
        if let Some(calls) = &mut self.volume_calls {
            calls.push((id.clone(), percent, mute));
            let level = audio::Volume {
                percent: percent.unwrap_or(current.percent).round(),
                mute: mute.unwrap_or(current.mute),
            };
            self.discovery.volume_edited(&id, level);
            self.devices.volumes.insert(id, level);
            return Ok(level);
        }
        let _ = current;
        let level = audio::set_volume(id.clone(), percent, mute)?;
        self.discovery.volume_edited(&id, level);
        self.devices.volumes.insert(id, level);
        Ok(level)
    }
    fn begin_refresh(&mut self) {
        // Invalidate before allowing any new routes or starts.
        self.nv.devices = serde_json::Value::Null;
        self.update_live();
    }
    fn refreshing(&self) -> bool {
        self.waiting.is_some() && self.reads_mic && self.nv.devices.is_null()
    }
    fn paused_returns(session: &Session) -> Session {
        // Pause existing returns in the worker only, preserving saved routes.
        let mut safe = session.clone();
        let returns = Self::virtual_returns(session);
        for ch in safe
            .inputs
            .iter_mut()
            .filter(|ch| Self::broadcast_input(ch))
        {
            for (&returns, send) in returns.iter().zip(&mut ch.sends) {
                if returns {
                    *send = false;
                }
            }
        }
        safe
    }
    fn virtual_returns(session: &Session) -> Vec<bool> {
        session.routes_to(|device| device.is_mixer() || device.cable())
    }
    fn nvidia(&mut self, action: Action) {
        if self.waiting.is_some() {
            return;
        }
        if let Action::Device(kind, id) = &action
            && kind == "microphone"
        {
            if self.pending_mic.is_some() {
                self.error =
                    "Refresh Broadcast to confirm the previous microphone change first.".into();
                return;
            }
            if Self::session_feedback(&self.session, &self.nv, Some(id)) {
                self.error="That microphone would feed Broadcast back into itself. Select a physical mic instead.".into();
                return;
            }
            self.pending_mic = Some(id.clone());
        }
        let (tx, rx) = mpsc::channel();
        self.reads_mic = matches!(&action, Action::Refresh)
            || matches!(&action,Action::Device(kind,_) if kind=="microphone");
        self.waiting = Some(rx);
        self.error.clear();
        if matches!(&action, Action::Refresh) {
            self.begin_refresh();
        }
        let nv = self.nv.clone();
        self.nv_error.clear();
        thread::spawn(move || {
            let _ = tx.send(broadcast::request(nv, action));
        });
    }
    // A friendly name can suggest a replacement, never authorize a route.
    fn mic_replacement(&self, ch: &Channel) -> Option<&Device> {
        let source = &ch.source;
        if source.media()
            || source.cable()
            || source.name.trim().is_empty()
            || self.devices.inputs.iter().any(|d| d.id == source.id)
            || self
                .session
                .inputs
                .iter()
                .filter(|c| !c.source.media() && c.source.name == source.name)
                .count()
                != 1
        {
            return None;
        }
        let mut matches = self
            .devices
            .inputs
            .iter()
            .filter(|d| d.name == source.name && !d.cable() && !d.media());
        let candidate = matches.next()?;
        if matches.next().is_some()
            || self
                .session
                .inputs
                .iter()
                .any(|c| c.source.id == candidate.id)
        {
            return None;
        }
        Some(candidate)
    }
    fn select(&mut self, i: usize) {
        if self.selected != i {
            self.preset_name = rune::TextEdit::new(String::new());
            self.source_edit.clear_input();
        }
        self.remove_preset = None;
        self.selected = i;
        self.history.fill(dsp::StageLevel::default());
        self.number = None;
        self.drag = None;
        self.sync_preset_preview();
    }
    fn active_preset_preview(&self) -> Option<&presets::Preview> {
        if self.tab != ui::TUNE || self.inspector != Inspector::Presets {
            return None;
        }
        let preview = self.preset_preview.as_ref()?;
        let ch = self.session.inputs.get(self.selected)?;
        self.presets.preview_valid(ch, preview).then_some(preview)
    }
    fn revalidate_preset_preview(&mut self) -> bool {
        if self.preset_preview.is_some() && self.active_preset_preview().is_none() {
            self.preset_preview = None;
            self.guide.clear_verified();
            self.history.fill(dsp::StageLevel::default());
            return true;
        }
        false
    }
    fn sync_preset_preview(&mut self) -> bool {
        if self.revalidate_preset_preview() {
            self.update_live();
            return true;
        }
        false
    }
    #[cfg(windows)]
    fn on_tray_hide(&mut self) {
        // Leave only the committed mix running while the window is hidden.
        self.desk.discard_pending_sends();
        self.cancel_preset_preview();
        if self.tab == ui::COMPARE {
            self.set_tab(ui::TUNE);
        }
    }
    fn cancel_preset_preview(&mut self) {
        if self.preset_preview.take().is_some() {
            self.guide.clear_verified();
            self.history.fill(dsp::StageLevel::default());
            self.update_live();
        }
    }
    fn start_preset_preview(&mut self, name: &str) {
        if self.tab != ui::TUNE || self.inspector != Inspector::Presets {
            return;
        }
        let Some(ch) = self.session.inputs.get(self.selected) else {
            return;
        };
        match self.presets.preview(ch, name) {
            Ok(next) => {
                self.remove_preset = None;
                self.error.clear();
                if self.preset_preview != next {
                    self.preset_preview = next;
                    self.guide.clear_verified();
                    self.history.fill(dsp::StageLevel::default());
                    self.update_live();
                }
            }
            Err(e) => self.error = format!("{e:#}"),
        }
    }
    fn keep_preset_preview(&mut self) {
        let Some(preview) = self.active_preset_preview().cloned() else {
            self.sync_preset_preview();
            return;
        };
        let Some(ch) = self.session.inputs.get_mut(self.selected) else {
            self.cancel_preset_preview();
            return;
        };
        match self.presets.commit_preview(ch, &preview) {
            Ok(true) => {
                self.preset_preview = None;
                self.remove_preset = None;
                self.history.fill(dsp::StageLevel::default());
                self.error.clear();
                self.changed();
            }
            Ok(false) => self.cancel_preset_preview(),
            Err(e) => {
                self.error = format!("{e:#}");
                self.sync_preset_preview();
            }
        }
    }
    fn set_tab(&mut self, tab: usize) {
        if self.tab != tab {
            self.source_edit.clear();
            self.desk.close_picker();
        }
        if self.tab == ui::COMPARE && tab != ui::COMPARE {
            self.comparison.discard();
        }
        self.tab = tab;
        self.sync_preset_preview();
    }
    fn set_inspector(&mut self, inspector: Inspector) {
        self.inspector = inspector;
        self.sync_preset_preview();
    }
    fn live_session(&self, paused_returns: bool) -> Session {
        let mut next = if paused_returns {
            Self::paused_returns(&self.session)
        } else {
            self.session.clone()
        };
        if let Some(preview) = self.active_preset_preview() {
            next.audition = self
                .presets
                .overlay_preview(&mut next, self.selected, preview)
                .then_some(self.selected);
        }
        next
    }
    fn start_session(&mut self) -> Session {
        self.revalidate_preset_preview();
        self.live_session(false)
    }
    fn open_profiles(&mut self) {
        self.number = None;
        self.desk.close_picker();
        self.profiles_ui.clear_confirmations();
        self.tab = ui::PROFILES;
    }
    fn save_profile(&mut self, name: &str, replace: bool) -> anyhow::Result<profiles::SaveSummary> {
        profiles::validate_name(name.trim())?;
        if let Ok((candidate, _, _)) = profiles::snapshot(&self.session) {
            anyhow::ensure!(
                !self.feedback(&candidate),
                "Feedback risk. Choose a physical mic in Broadcast and refresh devices before saving this profile."
            );
        }
        self.profiles.save(&self.session, name, replace)
    }
    fn check_standby(live: bool, stopping: bool) -> anyhow::Result<()> {
        anyhow::ensure!(!live, "Stop the mix before recalling a profile.");
        anyhow::ensure!(
            !stopping,
            "Audio devices are still closing. Try recalling again in a moment."
        );
        Ok(())
    }
    fn recall_profile(&mut self, name: &str) -> anyhow::Result<()> {
        let stopping = self.stopping();
        Self::check_standby(self.engine.is_some(), stopping)?;
        let mut next = self.profiles.prepare_recall(name)?;
        anyhow::ensure!(
            !self.feedback(&next),
            "Feedback risk. Choose a physical mic in Broadcast and refresh devices before recalling this profile."
        );
        next.broadcast_mix =
            self.session.broadcast_mix && next.outputs.iter().any(|b| b.device.is_mixer());
        self.session = next;
        self.preset_name = rune::TextEdit::new(String::new());
        self.select(Self::initial_selected(&self.session));
        self.inspector = Inspector::Effect;
        self.eq_band = 0;
        self.meters = Meters::default();
        self.start_when_ready = false;
        self.desk.reset();
        self.source_edit.clear();
        self.guide = ui::Guide::default();
        self.profiles_ui.reset_after_recall();
        self.tab = 0;
        self.error.clear();
        self.changed();
        Ok(())
    }
    fn toggle_stage(&mut self, source_id: &str, kind: Fx) {
        let Some(ch) = self
            .session
            .inputs
            .get(self.selected)
            .filter(|ch| ch.source.id == source_id)
        else {
            return;
        };
        let Some(index) = ch.stages.iter().position(|stage| stage.kind == kind) else {
            return;
        };
        let stage = &ch.stages[index];
        if !stage.on {
            if stage.kind == Fx::Echo && self.session.reference.is_none() {
                self.error = if cfg!(windows) {
                    "Choose an echo reference in Routing first."
                } else {
                    "Echo reference capture requires Windows."
                }
                .into();
                return;
            }
            if stage.kind == Fx::Plugin
                && !ch
                    .plugin
                    .as_ref()
                    .is_some_and(|path| self.plugins.contains(path))
            {
                self.error = "Select an installed VST3 effect before enabling this insert.".into();
                return;
            }
        }
        self.error.clear();
        self.session.inputs[self.selected].stages[index].on ^= true;
        self.changed()
    }
    fn validate_mix_edit(&self, next: &Session, editing_chain: bool) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.engine.is_none() || (!next.inputs.is_empty() && !next.outputs.is_empty()),
            "Stop the mix before removing its last input or output"
        );
        anyhow::ensure!(
            next.reference.is_some() || !next.inputs.iter().any(|ch| ch.active(Fx::Echo)),
            "Choose an echo reference before enabling Echo"
        );
        anyhow::ensure!(
            !next.playback_cycle(),
            "Playback would feed back into itself"
        );
        anyhow::ensure!(
            !self.feedback(next) || (self.refreshing() && editing_chain),
            "This would route NVIDIA Broadcast back into itself"
        );
        Ok(())
    }
    fn apply_sends(&mut self, patches: &[model::SendPatch]) -> anyhow::Result<()> {
        // Both a click and an MCP call can precede the next UI poll.
        if patches
            .iter()
            .any(|p| p.enabled && p.expected_capture.is_some())
        {
            self.drain_reports();
        }
        let next = self
            .session
            .with_sends(patches, |i| signal::capture_review(self, i))?;
        // A reroute can remove a return and enable another in either order.
        // Only the complete graph may reach the worker or the session store.
        self.validate_mix_edit(&next, false)?;
        if next != self.session {
            self.session = next;
            self.changed();
        }
        Ok(())
    }
    fn feedback(&self, session: &Session) -> bool {
        Self::guarded_feedback(session, &self.nv, self.pending_mic.as_deref())
    }
    fn guarded_feedback(session: &Session, nv: &Broadcast, pending: Option<&str>) -> bool {
        Self::session_feedback(session, nv, None)
            || pending.is_some_and(|id| Self::session_feedback(session, nv, Some(id)))
    }
    fn broadcast_input(ch: &Channel) -> bool {
        let is_nv = |d: &Device| d.name.contains("NVIDIA Broadcast");
        is_nv(&ch.source) || ch.fallback.as_ref().is_some_and(is_nv)
    }
    fn session_feedback(session: &Session, nv: &Broadcast, selected: Option<&str>) -> bool {
        let name = nv.devices["microphones"]
            .as_array()
            .and_then(|list| {
                list.iter().find(|d| {
                    if let Some(id) = selected {
                        d["id"] == id
                    } else {
                        d["active"] == true
                    }
                })
            })
            .and_then(|d| d["name"].as_str())
            .unwrap_or_default()
            .trim();
        // Missing or stale device information cannot rule out a return loop.
        // System Default can silently change to either virtual endpoint even
        // after confirmation. A Broadcast return requires a fixed physical mic.
        let dynamic = name.is_empty() || name.contains("System Default");
        if !session.inputs.iter().any(Self::broadcast_input) {
            return false;
        }
        let cable = dynamic || name.to_lowercase().contains("cable");
        let mic = dynamic || name.contains(microphone::NAME);
        let returns = session.routes_to(|d| (cable && d.cable()) || (mic && d.is_mixer()));
        session.inputs.iter().any(|ch| {
            Self::broadcast_input(ch)
                && ch
                    .sends
                    .iter()
                    .zip(&returns)
                    .any(|(&send, &reaches)| send && reaches)
        })
    }
    fn stop_feedback(&mut self) -> bool {
        if self.session.playback_cycle() {
            self.retire_engine();
            self.meters = Meters::default();
            self.error = "Loop detected. Remove the return send in Routing.".into();
            return true;
        }
        if !self.feedback(&self.session) {
            return false;
        }
        self.retire_engine();
        self.meters = Meters::default();
        self.error =
            "Feedback risk. Choose a physical mic in Broadcast and refresh devices.".into();
        true
    }
    fn schedule_save(&mut self) {
        self.session_store.schedule(&mut self.save);
    }
    fn session_save_warning(&self) -> Option<&str> {
        self.save
            .is_some()
            .then(|| self.session_store.save_error())
            .flatten()
    }
    fn retry_session_load(&mut self) {
        if self.engine.is_some() || self.stopping() {
            self.error = "Stop the mix before loading the saved session.".into();
            return;
        }
        match self.session_store.retry_load() {
            session_store::LoadOutcome::Loaded(session) => {
                self.session = session;
                self.desk.reset();
                self.source_edit.clear();
                self.guide = ui::Guide::default();
                self.meters = Meters::default();
                self.save = None;
                self.select(Self::initial_selected(&self.session));
                self.inspector = Inspector::Effect;
                self.update_live();
            }
            session_store::LoadOutcome::Missing => {
                self.save = None;
            }
            session_store::LoadOutcome::Failed(_) => {}
        }
    }
    fn recover_session_with_backup(&mut self) {
        if self.session_store.backup_and_replace(&self.session).is_ok() {
            self.save = None;
        }
    }
    fn retry_session_save(&mut self) {
        if self.save.is_some() {
            let _ = self.session_store.flush_now(&mut self.save, &self.session);
        }
    }
    fn changed(&mut self) {
        self.desk.discard_pending_sends();
        self.number = None;
        self.guide.clear_verified();
        self.schedule_save();
        self.update_live();
    }
    fn update_live(&mut self) {
        self.revalidate_preset_preview();
        let has_engine = self.engine.is_some();
        #[cfg(test)]
        let has_sink = self.live_sink.is_some();
        #[cfg(not(test))]
        let has_sink = false;
        if !has_engine && !has_sink {
            return;
        }
        if has_engine && self.meters.frames > 0 && !self.meters.matches(&self.session) {
            self.meters = Meters::default();
            self.history.fill(Default::default());
        }
        // Until the read completes, apply edits to the same temporary mix.
        // Playback cycles still stop the worker. Starts always use stop_feedback.
        let paused = self.refreshing() && !self.session.playback_cycle();
        if !paused && self.stop_feedback() {
            return;
        }
        let next = self.live_session(paused);
        self.comparison.guard_playback(&next);
        #[cfg(test)]
        if let Some(sink) = &self.live_sink {
            let _ = sink.send(next.clone());
        }
        if let Some(engine) = &self.engine {
            // An edit can undo a pending change before its meter report arrives.
            // Keep waiting for the newest edit on that output even if the final
            // controls match the old report again.
            self.live_edit += 1;
            self.duck_edits.resize(next.outputs.len(), 0);
            for (j, edit) in self.duck_edits.iter_mut().enumerate() {
                if next.outputs[j].duck_db == 0.
                    || self.meters.edit < *edit
                    || self.meters.media_mix_changed(&next, j)
                {
                    *edit = self.live_edit;
                }
            }
            let _ = engine.update.send((
                next.into(),
                self.mic.as_ref().map(|m| m.feed.clone()),
                self.live_edit,
            ));
        }
    }
    fn retire_engine(&mut self) {
        if let Some(engine) = self.engine.take() {
            self.live_edit = 0;
            self.duck_edits.clear();
            self.desk.discard_pending_sends();
            self.retiring = Some(engine.retire());
        }
    }
    fn stopping(&mut self) -> bool {
        if self
            .retiring
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            self.retiring = None;
        }
        self.retiring.is_some()
    }
    fn check_mic_output(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.engine.is_none() || self.mic.is_some(),
            "Connect VoxArc Mic before adding it to a live mix."
        );
        Ok(())
    }
    fn incomplete_mix(&self) -> Option<&'static str> {
        if self.session.inputs.is_empty() && self.session.outputs.is_empty() {
            Some("Add at least one input and one output in Routing before starting the mix.")
        } else if self.session.inputs.is_empty() {
            Some("Add at least one input in Routing before starting the mix.")
        } else if self.session.outputs.is_empty() {
            Some("Add at least one output in Routing before starting the mix.")
        } else if self.session.inputs.iter().any(|c| c.active(Fx::Echo))
            && self.session.reference.is_none()
        {
            Some("Choose an echo reference in Routing before starting the mix.")
        } else {
            None
        }
    }
    fn toggle(&mut self) {
        if self.engine.is_none() && self.comparison.busy() {
            self.error = "Stop recording or playback before starting the mix.".into();
            return;
        }
        self.start_when_ready = false;
        self.error.clear();
        self.guide.clear_verified();
        self.meters = Meters::default();
        self.history.fill(dsp::StageLevel::default());
        if self.engine.is_some() {
            self.retire_engine();
            return;
        }
        if self.stopping() {
            self.error = "Audio devices are still closing. Try starting again in a moment.".into();
            return;
        }
        if let Some(guidance) = self.incomplete_mix() {
            self.set_tab(1);
            self.error = guidance.into();
            return;
        }
        if !self.stop_feedback() {
            if self.session.outputs.iter().any(|b| b.device.is_mixer()) && self.mic.is_none() {
                self.set_tab(1);
                self.error = if self.attaching.is_some() {
                    "VoxArc Mic is connecting. Try again in a moment."
                } else {
                    "VoxArc Mic is offline. Open Routing to reconnect."
                }
                .into();
                return;
            }
            let initial = self.start_session();
            self.desk.discard_pending_sends();
            self.engine = Some(audio::start(
                initial,
                self.mic.as_ref().map(|m| m.feed.clone()),
            ))
        }
    }
    fn apply_devices(&mut self, scan: discovery::DeviceScan) {
        self.devices = scan.devices;
        self.nv_detected = scan.broadcast_detected
            || !self.nv.transport.is_empty()
            || self
                .devices
                .inputs
                .iter()
                .any(|d| d.name.contains("NVIDIA Broadcast"));
    }
    fn refresh_devices(&mut self) {
        self.discovery.request_devices();
    }
    fn refresh_plugins(&mut self) {
        self.discovery.request_plugins();
    }
    fn refresh(&mut self) {
        let mut error = None;
        match self.discovery.scan_devices_sync() {
            Ok(scan) => self.apply_devices(scan),
            Err(e) => error = Some(e.to_string()),
        }
        match self.discovery.scan_plugins_sync() {
            Ok(plugins) => self.plugins = plugins,
            Err(e) if error.is_none() => error = Some(e.to_string()),
            Err(_) => {}
        }
        match error {
            Some(e) => self.error = e,
            None => self.error.clear(),
        }
    }
    fn drain_reports(&mut self) -> bool {
        let mut draw = false;
        let mut observed = false;
        if let Some(e) = &self.engine {
            let mut stopped = false;
            loop {
                match e.report.try_recv() {
                    Ok(Ok(stats)) if !stats.matches(&self.session) => continue,
                    Ok(Ok(stats)) => {
                        draw = true;
                        let dry_insert = |meters: &Meters| {
                            meters
                                .inputs
                                .get(self.selected)
                                .is_some_and(|m| m.plugin_meter_dry)
                        };
                        if self.meters.capture_identity(self.selected)
                            != stats.capture_identity(self.selected)
                            || dry_insert(&self.meters) != dry_insert(&stats)
                        {
                            self.history.fill(Default::default());
                        }
                        // A fallback and recovery can both happen between draws.
                        // Preserve every transition for pending UI and MCP approvals.
                        for (i, input) in self.session.inputs.iter().enumerate() {
                            if self.meters.capture_identity(i) == stats.capture_identity(i) {
                                continue;
                            }
                            self.guide.capture_changed(&input.source.id);
                            if input.fallback.is_some() {
                                let revision = self
                                    .capture_revisions
                                    .entry(input.source.id.clone())
                                    .or_default();
                                *revision = revision.wrapping_add(1);
                            }
                        }
                        self.meters = stats;
                        observed = true;
                        self.history.rotate_left(1);
                        self.history[79] = self
                            .meters
                            .inputs
                            .get(self.selected)
                            .map(|m| m.levels[self.fx as usize])
                            .unwrap_or_default()
                    }
                    Ok(Err(e)) => {
                        self.error = format!("{e:#}");
                        stopped = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.error = "Audio worker stopped".into();
                        stopped = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if stopped {
                self.retire_engine();
                self.refresh_devices();
                self.meters = Meters::default();
                self.history.fill(dsp::StageLevel::default());
                self.guide.clear_verified();
                observed = false;
                draw = true
            }
        }
        if observed {
            ui::observe_guide(self);
            self.observe_send_review();
        }
        draw
    }
    fn poll(&mut self, _now: f64, tx: &mut Tx) -> bool {
        if self.loading {
            return false;
        }
        let mut draw = self.retiring.is_some() && !self.stopping();
        let (devices, devices_changed) = self.discovery.poll_devices();
        if let Some(scan) = devices {
            self.apply_devices(scan);
        }
        let (plugins, plugins_changed) = self.discovery.poll_plugins();
        if let Some(plugins) = plugins {
            self.plugins = plugins;
        }
        draw |= devices_changed || plugins_changed;
        if let Some(rx) = &self.attaching {
            match rx.try_recv() {
                Ok(result) => {
                    self.attaching = None;
                    self.installing = false;
                    match result {
                        Ok(mic) => {
                            self.mic = Some(mic);
                            self.refresh_after_attach = self.nv_detected;
                        }
                        Err(e) => self.mic_error = format!("{e:#}"),
                    }
                    draw = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.attaching = None;
                    self.installing = false;
                    self.mic_error = "USB worker stopped".into();
                    draw = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.waiting
            && let Ok(data) = rx.try_recv()
        {
            self.waiting = None;
            draw = true;
            match data {
                Ok(nv) => {
                    self.nv_detected = true;
                    self.nv = nv;
                    // An HTTP error may follow a successful switch. Only a fresh device
                    // list with a confirmed active mic can retire the pending guard.
                    if self.reads_mic
                        && self.nv.devices["microphones"]
                            .as_array()
                            .is_some_and(|mics| mics.iter().any(|m| m["active"] == true))
                        && self.pending_mic.take().is_some()
                    {
                        self.session.broadcast_mix = self.nv.through_mix();
                        self.schedule_save();
                    }
                }
                Err(e) => {
                    self.nv.transport.clear();
                    if self.reads_mic {
                        self.nv.devices = serde_json::Value::Null;
                    }
                    self.nv_error = format!("Broadcast • {e:#}");
                    self.nv_detected = broadcast::detected();
                }
            }
            self.update_live();
        }
        // Broadcast can switch to a physical mic while the virtual endpoint is absent.
        // Refresh its device list after attachment and restore only an explicit mix choice.
        if self.waiting.is_none() && self.refresh_after_attach {
            self.refresh_after_attach = false;
            self.restore_broadcast = self.session.broadcast_mix;
            self.nvidia(Action::Refresh);
        } else if self.waiting.is_none() && self.restore_broadcast {
            self.restore_broadcast = false;
            if !self.nv.transport.is_empty()
                && !self.nv.through_mix()
                && let Ok(action) = self.broadcast_mix()
            {
                self.nvidia(action);
            }
        }
        if self.start_when_ready && self.attaching.is_none() && self.waiting.is_none() {
            self.start_when_ready = false;
            if self.error.is_empty() && !self.session_store.is_blocked() {
                self.toggle();
            }
            draw = true;
        }
        draw |= self.drain_reports();
        mcp::finish(self);
        #[cfg(windows)]
        if let Some(tray) = &self.desktop.tray {
            tray.set_live(self.engine.is_some());
        }
        draw |= ui::poll_comparison(self);
        draw |= self.sync_preset_preview();
        draw |= self.session_store.flush_due(&mut self.save, &self.session);
        // Broadcast and MCP callbacks above can still edit this session.
        // Flush the final state before handing off to Windows setup.
        let session = &self.session;
        let save = &mut self.save;
        let store = &mut self.session_store;
        draw |= self
            .updates
            .poll(tx, || store.flush_for_update(save, session));
        if self.engine.is_some()
            || self.updates.busy()
            || self.retiring.is_some()
            || self.waiting.is_some()
            || self.save.is_some()
            || self.attaching.is_some()
            || self.comparison.busy()
            || self.discovery.active()
        {
            tx.wake_after(Duration::from_millis(35))
        }
        draw
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.session_store
            .flush_on_exit(&mut self.save, &self.session);
    }
}

#[cfg(windows)]
fn attach_terminal() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: The documented parent selector takes no pointers. This only
    // joins an existing console. Windows preserves redirected standard I/O
    // supplied with STARTF_USESTDHANDLES.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    #[cfg(unix)]
    if let Err(error) = cli::dispatch() {
        eprintln!("voxarc  {error:#}");
        std::process::exit(1);
    }
    if std::env::args().nth(1).as_deref() == Some("--install-cli") {
        #[cfg(windows)]
        attach_terminal();
        match cli::install() {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("{e:#}");
                std::process::exit(1)
            }
        }
        return;
    }
    if std::env::args().any(|a| a == "--mcp-stdio") {
        if mcp::stdio().is_err() {
            std::process::exit(1)
        }
        return;
    }
    if std::env::args().any(|a| a == "--self-test") {
        #[cfg(windows)]
        attach_terminal();
        std::process::exit(audio::self_test::run_cli());
    }
    #[cfg(windows)]
    let _owner = if rune::is_headless() {
        None
    } else {
        match tray::claim_desktop() {
            Ok(Some(owner)) => Some(owner),
            Ok(None) => return,
            Err(error) => {
                tray::show_launch_error(&error);
                std::process::exit(1);
            }
        }
    };
    #[cfg(windows)]
    let _desktop = updates::desktop_lock();
    #[cfg(windows)]
    rune::set_app_icon_resource(1);
    #[cfg(not(windows))]
    let _ = rune::set_app_icon(include_bytes!("../assets/voxarc.png").as_slice());
    let app = rune::App::new(AppSpec {
        min_size: Some((1070., 650.)),
        poll: Some(State::poll),
        scenes: &[
            ("routing", |s| s.tab = 1),
            ("signal", |s| s.tab = 4),
            ("tune", |s| s.tab = ui::TUNE),
            ("presets", |s| {
                s.tab = ui::TUNE;
                s.inspector = Inspector::Presets
            }),
            ("profiles", |s| s.tab = ui::PROFILES),
            ("about", |s| s.tab = 5),
            ("mcp", |s| s.tab = 3),
            ("broadcast", |s| {
                s.tab = 2;
                if rune::is_headless()
                    && let Ok(nv) = broadcast::request(Broadcast::default(), Action::Refresh)
                {
                    s.nv = nv;
                    s.waiting = None
                }
            }),
        ],
        ..AppSpec::new("VoxArc", (1220., 810.), State::init, ui::view)
    });
    let handle = app.handle();
    #[cfg(windows)]
    let app = app.on_close_request(|s, _| {
        if s.desktop
            .tray
            .as_ref()
            .is_some_and(tray::Tray::hide_on_close)
        {
            s.on_tray_hide();
            rune::CloseResponse::Defer
        } else {
            rune::CloseResponse::Close
        }
    });
    app.on_ready(move |_window| {
        if rune::is_headless() {
            return;
        }
        #[cfg(windows)]
        let window = _window.clone();
        let control = handle.clone();
        handle.update(move |s, _| {
            #[cfg(windows)]
            s.desktop.init(&window, &control);
            s.start_desktop(control);
        })
    })
    .on_quit(|s, _| {
        s.preset_preview = None;
        s.retire_engine();
        s.mic = None;
        s.session_store.flush_on_exit(&mut s.save, &s.session);
    })
    .run()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sign_in_never_starts_transmitting() {
        assert!(!StartupFlags::parse(["--login"]).start_mix);
        assert!(!StartupFlags::parse(["--login", "--start-mix"]).start_mix);
        assert!(!StartupFlags::parse(["--start-mix", "--login"]).start_mix);
        let update = StartupFlags::parse(["--updated", "--start-mix"]);
        assert!(update.start_mix);
    }

    #[test]
    fn broadcast_return_requires_a_confirmed_microphone() {
        let mut session = Session::default();
        session.add_bus(Device {
            id: "cable".into(),
            name: "CABLE Input (VB-Audio Virtual Cable)".into(),
        });
        session.inputs.push(Channel::new(
            Device {
                id: "nv".into(),
                name: "Microphone (NVIDIA Broadcast)".into(),
            },
            1,
        ));
        // The first request is outstanding or failed. Neither confirms a mic.
        let mut nv = Broadcast::default();
        assert!(State::guarded_feedback(&session, &nv, None));
        nv.devices = serde_json::json!({"microphones":[{"name":"C-1U","active":false}]});
        assert!(State::guarded_feedback(&session, &nv, None));
        nv.devices["microphones"][0]["active"] = true.into();
        assert!(!State::guarded_feedback(&session, &nv, None));
        session.inputs[0].sends[0] = false;
        assert!(!State::guarded_feedback(
            &session,
            &Broadcast::default(),
            None
        ));
    }
    #[test]
    fn broadcast_refresh_pauses_only_branches_that_reach_a_virtual_return() {
        let mut session = Session::default();
        for id in ["phones", "monitor", "cable"] {
            session.add_bus(Device {
                id: id.into(),
                name: id.into(),
            });
        }
        let mut ch = Channel::new(
            Device {
                id: "primary".into(),
                name: "USB Mic".into(),
            },
            3,
        );
        ch.fallback = Some(Device {
            id: "nv".into(),
            name: "NVIDIA Broadcast".into(),
        });
        ch.sends = vec![true, true, false];
        session.inputs.push(ch);
        let mut capture = Channel::new(session.outputs[0].device.loopback(), 3);
        capture.sends[2] = true;
        session.inputs.push(capture);
        let mut nv = Broadcast::default();
        assert!(State::session_feedback(&session, &nv, None));
        nv.devices = serde_json::json!({"microphones":[{"active":true,"name":"Physical mic"}]});
        assert!(!State::session_feedback(&session, &nv, None));
        let safe = State::paused_returns(&session);
        assert_eq!(safe.inputs[0].sends, [false, true, false]);
        assert_eq!(safe.inputs[1].sends, session.inputs[1].sends);
        assert!(session.inputs[0].sends[0]);
    }
    #[test]
    fn broadcast_return_is_never_sent_back_to_the_mix() {
        let mut session = Session::default();
        session.add_bus(Device::virtual_mic());
        let nv = Broadcast {
            devices: serde_json::json!({"microphones":[{"id":"mix","name":"Microphone (VoxArc Mic)","active":true},{"id":"mic","name":"Microphone (C-1U)","active":false}]}),
            ..Default::default()
        };
        let mut input = Channel::new(
            Device {
                id: "nv".into(),
                name: "Microphone (NVIDIA Broadcast)".into(),
            },
            1,
        );
        input.mute = true;
        session.inputs.push(input);
        assert!(State::session_feedback(&session, &nv, None));
        assert!(!State::session_feedback(&session, &nv, Some("mic")));
        let mut switching = nv.clone();
        switching.devices["microphones"][0]["active"] = false.into();
        switching.devices["microphones"][1]["active"] = true.into();
        assert!(!State::guarded_feedback(&session, &switching, None));
        assert!(State::guarded_feedback(&session, &switching, Some("mix")));
        assert!(State::guarded_feedback(&session, &nv, Some("mic")));
        switching.devices["microphones"][0]["name"] = "System Default < C-1U >".into();
        assert!(State::guarded_feedback(&session, &switching, Some("mix")));
        switching.devices["microphones"][0]["active"] = true.into();
        switching.devices["microphones"][1]["active"] = false.into();
        assert!(State::guarded_feedback(&session, &switching, None));
        session.inputs[0].sends[0] = false;
        assert!(!State::guarded_feedback(&session, &switching, Some("mix")));
        assert!(!State::session_feedback(&session, &nv, None));
    }
    #[test]
    fn mouse_controls() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut s = State::test_state();
                s.session.inputs.push(Channel::new(
                    model::Device {
                        name: "Input".into(),
                        id: "mock".into(),
                    },
                    0,
                ));
                s.session.add_bus(Device {
                    name: "Headphones".into(),
                    id: "phones".into(),
                });
                s.session.add_bus(Device::virtual_mic());
                let mut rt = rune::Runtime::new(
                    s,
                    ui::view,
                    (1220., 810.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);
                let (x, y) = rt.find("deskTunemock").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);
                assert_eq!(rt.state.tab, ui::TUNE);
                let (x, y) = rt.find("stagemock|Gate").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);
                let (x, y) = rt.find("gripmock|Gate").unwrap();
                let (_, next_y) = rt.find("gripmock|Expand").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_move(x, next_y);
                rt.pointer_up(x, next_y);
                rt.frame(0.02);
                rt.state.save = None;
                assert_eq!(rt.state.session.inputs[0].stages[5].kind, Fx::Gate);
                let (x, y) = rt.find("parammock|Gate|0Track").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_move(x + 75., y);
                rt.pointer_up(x + 75., y);
                rt.frame(0.02);
                rt.state.save = None;
                assert!(rt.state.session.inputs[0].stages[5].values[0] > -40.);
                let (x, y) = rt.find("inputMutemock").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);
                rt.state.save = None;
                assert!(rt.state.session.inputs[0].mute);
                for enabled in [true, false] {
                    let (x, y) = rt.find("micSendmock").unwrap();
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(0.02);
                    rt.state.save = None;
                    let channel = &rt.state.session.inputs[0];
                    assert_eq!(channel.sends, [false, enabled]);
                    assert!(channel.mute);
                }
                for element in ["stagemock|Expand", "parammock|Expand|2"] {
                    let (x, y) = rt.find(element).unwrap();
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(0.02);
                }
                assert!(rt.find("numberField").is_some());
                rt.key(rune::Key::Text("137.5".into()).into());
                rt.key(rune::Key::Enter.into());
                rt.frame(0.02);
                rt.state.save = None;
                assert_eq!(rt.state.session.inputs[0].stages[4].values[2], 137.5);
                assert!(rt.state.number.is_none());
                let (x, y) = rt.find("dynamicsGraphmock|Expand").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_move(x, y - 10.);
                rt.pointer_up(x, y - 10.);
                rt.frame(0.02);
                rt.state.save = None;
                assert!((rt.state.session.inputs[0].stages[4].values[0] + 30.).abs() < 1.);
                let (x, y) = rt.find("stagemock|Eq").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);
                let origin = rt.find("parammock|Eq|1Value").unwrap();
                let track = rt.find("parammock|Eq|1Track").unwrap();
                for (typed, action, expected) in [
                    ("-0.5", "applyNumber", -0.5),
                    ("1", "cancelNumber", -0.5),
                    ("1", "applyNumber", 1.0),
                ] {
                    rt.pointer_down(origin.0, origin.1);
                    rt.pointer_up(origin.0, origin.1);
                    rt.frame(0.02);
                    rt.key(rune::Key::Text(typed.into()).into());
                    rt.frame(0.02);
                    assert_eq!(rt.find("parammock|Eq|1Value"), Some(origin));
                    assert_eq!(rt.find("parammock|Eq|1Track"), Some(track));
                    let (x, y) = rt.find(action).unwrap();
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(0.02);
                    rt.state.save = None;
                    assert!(rt.state.number.is_none());
                    let eq = rt.state.session.inputs[0]
                        .stages
                        .iter()
                        .find(|fx| fx.kind == Fx::Eq)
                        .unwrap();
                    assert_eq!(eq.values[1], expected);
                }
            })
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn unreadable_session_blocks_setup_migration_autostart_update_and_drop() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let corrupt = b"{\"inputs\": [broken";
        std::fs::write(&path, corrupt)?;

        let make_devices = || {
            let mut devices = Devices::default();
            devices.inputs.push(Device {
                id: "mic-1".into(),
                name: "USB Mic".into(),
            });
            devices
        };
        let flags = StartupFlags {
            migrate_mic: true,
            setup: true,
            start_mix: true,
        };
        let mut state = State::init_from(path.clone(), make_devices(), flags, String::new());
        assert!(state.session_store.is_blocked());
        assert!(!state.start_when_ready);
        assert_eq!(std::fs::read(&path)?, corrupt);

        // Edits, autosave flushes, update flush, and Drop must never overwrite the file.
        state.session.inputs[0].mute = true;
        state.changed();
        assert!(state.save.is_none());
        state.save = Some(Instant::now() - Duration::from_secs(1));
        assert!(
            !state
                .session_store
                .flush_due(&mut state.save, &state.session)
        );
        assert!(state.save.is_none());
        state.save = Some(Instant::now());
        assert!(
            state
                .session_store
                .flush_for_update(&mut state.save, &state.session)
                .is_err()
        );
        state.save = Some(Instant::now());
        drop(state);
        assert_eq!(std::fs::read(&path)?, corrupt);

        // Missing file still initializes cleanly with --setup and --start-mix.
        let fresh_path = dir.path().join("fresh.json");
        let fresh = State::init_from(fresh_path.clone(), make_devices(), flags, String::new());
        assert!(!fresh.session_store.is_blocked());
        assert!(fresh.start_when_ready);
        assert!(matches!(
            session_store::load_from(&fresh_path),
            session_store::LoadOutcome::Loaded(_)
        ));
        Ok(())
    }

    #[test]
    fn footer_recovery_and_independent_autosave_warning_preserve_unrelated_errors() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("session.json");

                // Write an invalid-schema session containing a session-only app input.
                let mut invalid = Session::default();
                invalid.add_bus(Device::virtual_mic());
                invalid.inputs.push(Channel::new(
                    Device {
                        id: "pid:777:app".into(),
                        name: "Session App".into(),
                    },
                    invalid.outputs.len(),
                ));
                let invalid_bytes = serde_json::to_vec(&invalid).unwrap();
                std::fs::write(&path, &invalid_bytes).unwrap();

                let state = State::init_from(
                    path.clone(),
                    Devices::default(),
                    StartupFlags::default(),
                    "Audio worker stopped".into(),
                );
                assert!(state.session_store.is_blocked());

                let mut rt = rune::Runtime::new(
                    state,
                    ui::view,
                    (1220., 810.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                let click = |rt: &mut rune::Runtime<State>, key: &str| {
                    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing key {key}"));
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(0.02);
                };

                rt.frame(0.);
                assert!(rt.find("sessionRecoveryBanner").is_some());
                assert!(rt.find("retrySessionLoad").is_some());
                assert!(rt.find("recoverSession").is_some());
                assert!(rt.find("dismissError").is_some());

                // Dismissing an unrelated error leaves the recovery banner persistent.
                click(&mut rt, "dismissError");
                assert!(rt.state.error.is_empty());
                assert!(rt.find("sessionRecoveryBanner").is_some());
                assert_eq!(std::fs::read(&path).unwrap(), invalid_bytes);

                // Repairing the file and clicking Retry load restores it cleanly.
                let mut repaired = Session::default();
                repaired.add_bus(Device::virtual_mic());
                repaired.inputs.push(Channel::new(
                    Device {
                        id: "mic-repaired".into(),
                        name: "Repaired Mic".into(),
                    },
                    repaired.outputs.len(),
                ));
                session_store::save_to(&path, &repaired).unwrap();
                click(&mut rt, "retrySessionLoad");
                assert!(!rt.state.session_store.is_blocked());
                assert!(rt.find("sessionRecoveryBanner").is_none());
                assert_eq!(rt.state.session.inputs[0].source.id, "mic-repaired");

                // Test explicit Back up & replace with inline confirmation.
                let corrupt = b"{still-corrupt";
                std::fs::write(&path, corrupt).unwrap();
                rt.update(|s, _| s.retry_session_load());
                assert!(rt.state.session_store.is_blocked());
                rt.frame(0.02);
                click(&mut rt, "recoverSession");
                assert!(rt.find("cancelRecoverSession").is_some());
                assert!(rt.find("confirmRecoverSession").is_some());
                assert_eq!(std::fs::read(&path).unwrap(), corrupt);
                click(&mut rt, "cancelRecoverSession");
                assert!(rt.find("recoverSession").is_some());
                assert_eq!(std::fs::read(&path).unwrap(), corrupt);
                click(&mut rt, "recoverSession");
                click(&mut rt, "confirmRecoverSession");
                assert!(!rt.state.session_store.is_blocked());
                assert!(rt.find("sessionRecoveryBanner").is_none());
                assert_eq!(
                    std::fs::read(dir.path().join("session.backup-1.json")).unwrap(),
                    corrupt
                );
                assert!(matches!(
                    session_store::load_from(&path),
                    session_store::LoadOutcome::Loaded(_)
                ));

                // Independent autosave retry warning: retry success clears ONLY the
                // autosave warning and preserves unrelated errors.
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
                rt.update(|s, _| {
                    s.session.inputs[0].mute = true;
                    s.changed();
                    s.save = Some(Instant::now() - Duration::from_secs(1));
                    assert!(s.session_store.flush_due(&mut s.save, &s.session));
                    assert!(s.session_save_warning().is_some());
                    assert!(s.error.is_empty());
                    s.error = "Loop detected.".into();
                });
                rt.frame(0.02);
                assert!(rt.find("sessionSaveWarning").is_some());
                assert!(rt.find("retrySessionSave").is_some());
                assert!(rt.find("dismissError").is_some());

                std::fs::remove_dir(&path).unwrap();
                click(&mut rt, "retrySessionSave");
                assert!(rt.state.session_save_warning().is_none());
                assert!(rt.find("sessionSaveWarning").is_none());
                assert_eq!(rt.state.error, "Loop detected.");
                assert!(rt.find("dismissError").is_some());
                let saved = match session_store::load_from(&path) {
                    session_store::LoadOutcome::Loaded(s) => s,
                    other => panic!("expected saved session, got {other:?}"),
                };
                assert!(saved.inputs[0].mute);
            })
            .unwrap()
            .join()
            .unwrap()
    }
    #[test]
    fn ui_refresh_decouples_plugins_keeps_cache_and_handles_failure_retry() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        struct GateSlot {
            entered: mpsc::SyncSender<()>,
            release: mpsc::Receiver<()>,
        }
        type Gate = Arc<Mutex<Option<GateSlot>>>;
        fn arm(gate: &Gate) -> (mpsc::Receiver<()>, mpsc::SyncSender<()>) {
            let (entered_tx, entered_rx) = mpsc::sync_channel(1);
            let (release_tx, release_rx) = mpsc::sync_channel(1);
            *gate.lock().unwrap() = Some(GateSlot {
                entered: entered_tx,
                release: release_rx,
            });
            (entered_rx, release_tx)
        }

        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let device_calls = Arc::new(AtomicUsize::new(0));
                let plugin_calls = Arc::new(AtomicUsize::new(0));
                let device_gate: Gate = Arc::new(Mutex::new(None));
                let plugin_gate: Gate = Arc::new(Mutex::new(None));
                let device_fail = Arc::new(AtomicBool::new(false));
                let plugin_fail = Arc::new(AtomicBool::new(false));

                let d_calls = Arc::clone(&device_calls);
                let d_gate = Arc::clone(&device_gate);
                let d_fail = Arc::clone(&device_fail);
                let p_calls = Arc::clone(&plugin_calls);
                let p_gate = Arc::clone(&plugin_gate);
                let p_fail = Arc::clone(&plugin_fail);

                let discovery = discovery::Discovery::with_scanners(
                    move || {
                        let n = d_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        let slot = d_gate.lock().unwrap().take();
                        if let Some(slot) = slot {
                            let _ = slot.entered.send(());
                            let _ = slot.release.recv_timeout(Duration::from_secs(3));
                        }
                        if d_fail.load(Ordering::SeqCst) {
                            anyhow::bail!("fake device error {n}");
                        }
                        Ok(discovery::DeviceScan {
                            devices: Devices {
                                inputs: vec![Device {
                                    id: format!("mic-{n}"),
                                    name: format!("Mic {n}"),
                                }],
                                ..Default::default()
                            },
                            broadcast_detected: false,
                        })
                    },
                    move || {
                        let n = p_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        let slot = p_gate.lock().unwrap().take();
                        if let Some(slot) = slot {
                            let _ = slot.entered.send(());
                            let _ = slot.release.recv_timeout(Duration::from_secs(3));
                        }
                        if p_fail.load(Ordering::SeqCst) {
                            anyhow::bail!("fake vst3 error {n}");
                        }
                        Ok(vec![PathBuf::from(format!("Fresh{n}.vst3"))])
                    },
                );

                let mut session = Session::default();
                session.inputs.push(Channel::new(
                    Device {
                        id: "cached".into(),
                        name: "Cached Mic".into(),
                    },
                    0,
                ));
                let initial_devices = Devices {
                    inputs: vec![Device {
                        id: "cached".into(),
                        name: "Cached Mic".into(),
                    }],
                    ..Default::default()
                };
                let mut state = State::with_store(
                    session,
                    initial_devices,
                    session_store::SessionStore::ephemeral(),
                );
                state.discovery = discovery;
                state.plugins = vec![PathBuf::from("Cached.vst3")];

                let mut rt = rune::Runtime::new(
                    state,
                    ui::view,
                    (1220., 810.),
                    rune::Env {
                        system_dark: true,
                        scale: 1.,
                    },
                );
                rt.frame(0.);

                let tap = |rt: &mut rune::Runtime<State>, key: &str| {
                    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(0.02);
                };
                let wait_idle = |rt: &mut rune::Runtime<State>| {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while rt.state.discovery.active() {
                        assert!(Instant::now() < deadline, "timed out waiting for discovery");
                        rt.update(|s, tx| {
                            s.poll(0., tx);
                        });
                        rt.frame(0.02);
                        thread::sleep(Duration::from_millis(5));
                    }
                };

                // 1. Opening Mixer + Mic picker scans devices off the UI thread,
                // keeps cached devices visible while scanning, and never walks plugins.
                let (entered, release) = arm(&device_gate);
                tap(&mut rt, "deskAddMic");
                entered
                    .recv_timeout(Duration::from_secs(3))
                    .expect("deskAddMic should start device scan");
                assert!(rt.find("deskScanStatus").is_some());
                assert!(rt.find("pick-cached").is_some());
                assert_eq!(plugin_calls.load(Ordering::SeqCst), 0);
                release.send(()).unwrap();
                wait_idle(&mut rt);
                assert!(rt.find("deskScanStatus").is_none());
                assert!(rt.find("pick-mic-1").is_some());
                assert_eq!(plugin_calls.load(Ordering::SeqCst), 0);

                // 2. Device refresh failure keeps cached devices and shows an error; retry recovers.
                device_fail.store(true, Ordering::SeqCst);
                tap(&mut rt, "deskRescan");
                wait_idle(&mut rt);
                assert!(rt.find("deskScanError").is_some());
                assert!(rt.find("pick-mic-1").is_some());
                assert_eq!(rt.state.devices.inputs[0].id, "mic-1");

                device_fail.store(false, Ordering::SeqCst);
                tap(&mut rt, "deskRescan");
                wait_idle(&mut rt);
                assert!(rt.find("deskScanError").is_none());
                assert!(rt.find("pick-mic-3").is_some());
                assert_eq!(plugin_calls.load(Ordering::SeqCst), 0);

                // 3. Opening Routing and refreshing Routing only scans devices, never plugins.
                let (entered, release) = arm(&device_gate);
                tap(&mut rt, "nav1");
                entered
                    .recv_timeout(Duration::from_secs(3))
                    .expect("nav1 should start device scan");
                assert!(rt.find("routingScanStatus").is_some());
                assert_eq!(rt.state.devices.inputs[0].id, "mic-3");
                release.send(()).unwrap();
                wait_idle(&mut rt);
                assert!(rt.find("routingScanStatus").is_none());
                assert_eq!(rt.state.devices.inputs[0].id, "mic-4");
                assert_eq!(plugin_calls.load(Ordering::SeqCst), 0);

                // 4. Explicit VST3 rescan only runs plugin scan, shows scanning/error,
                // preserves cached plugins on failure, and replaces them on retry.
                let devices_before_vst3 = device_calls.load(Ordering::SeqCst);
                tap(&mut rt, "nav6");
                rt.update(|_, tx| tx.scroll_into_view("stagecached|Plugin"));
                rt.frame(0.02);
                tap(&mut rt, "stagecached|Plugin");

                let (entered, release) = arm(&plugin_gate);
                plugin_fail.store(true, Ordering::SeqCst);
                tap(&mut rt, "rescanPlugins");
                entered
                    .recv_timeout(Duration::from_secs(3))
                    .expect("rescanPlugins should start plugin scan");
                assert!(rt.find("pluginScanStatus").is_some());
                assert_eq!(rt.state.plugins, vec![PathBuf::from("Cached.vst3")]);
                release.send(()).unwrap();
                wait_idle(&mut rt);
                assert!(rt.find("pluginScanStatus").is_none());
                assert!(rt.find("pluginScanError").is_some());
                assert_eq!(rt.state.plugins, vec![PathBuf::from("Cached.vst3")]);
                assert_eq!(device_calls.load(Ordering::SeqCst), devices_before_vst3);

                plugin_fail.store(false, Ordering::SeqCst);
                tap(&mut rt, "rescanPlugins");
                wait_idle(&mut rt);
                assert!(rt.find("pluginScanError").is_none());
                assert_eq!(rt.state.plugins, vec![PathBuf::from("Fresh2.vst3")]);
                assert_eq!(device_calls.load(Ordering::SeqCst), devices_before_vst3);

                // 5. Synchronous full refresh (MCP list_devices) stays fresh and
                // discards any older in-flight async device scan.
                let (entered, release) = arm(&device_gate);
                rt.update(|s, _| s.refresh_devices());
                entered
                    .recv_timeout(Duration::from_secs(3))
                    .expect("refresh_devices should start device scan");
                rt.update(|s, _| s.refresh());
                let fresh_device = rt.state.devices.inputs[0].id.clone();
                let fresh_plugins = rt.state.plugins.clone();
                assert_eq!(fresh_device, "mic-6");
                assert_eq!(fresh_plugins, vec![PathBuf::from("Fresh3.vst3")]);
                assert!(rt.state.error.is_empty());
                release.send(()).unwrap();
                wait_idle(&mut rt);
                assert_eq!(rt.state.devices.inputs[0].id, fresh_device);
                assert_eq!(rt.state.plugins, fresh_plugins);
            })
            .unwrap()
            .join()
            .unwrap()
    }
}
