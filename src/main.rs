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
mod storage;
#[cfg(windows)]
mod tray;
mod ui;
mod updates;

use audio::{Devices, Engine, Meters};
use broadcast::{Action, Broadcast};
use launch::Startup;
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

const STALE_MIC: &str = "Windows still lists Faderbird Mic, but USBip has no active devices. In Settings → Routing, choose Restart USBip and connect. Windows will ask for approval.";
const MIC_OFFLINE: &str = "Faderbird Mic is offline. Open Settings → Routing to reconnect.";
const MIC_CONNECTING: &str = "Faderbird Mic is connecting. Try again in a moment.";

#[derive(Clone, Copy, PartialEq)]
enum MicAction {
    Connect,
    Install,
    Repair,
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
#[cfg(test)]
type TestVolume =
    Box<dyn FnMut(&str, Option<f32>, Option<bool>) -> anyhow::Result<audio::Volume> + Send>;

#[cfg(test)]
#[derive(Default)]
struct TestWorkers {
    attach: Option<mpsc::Sender<anyhow::Result<Microphone>>>,
    reports: Option<mpsc::Sender<anyhow::Result<Meters>>>,
    volume: Option<TestVolume>,
}

struct State {
    startup: Startup,
    #[cfg(windows)]
    desktop: desktop::Desktop,
    mcp: mcp::Control,
    session: Session,
    session_store: session_store::SessionStore,
    devices: Devices,
    discovery: discovery::Discovery,
    #[cfg(test)]
    test_workers: Option<TestWorkers>,
    engine: Option<Engine>,
    retiring: Option<thread::JoinHandle<()>>,
    mic: Option<Microphone>,
    resuming_feed: Option<std::sync::Arc<microphone::Feed>>,
    attaching: Option<Receiver<anyhow::Result<Microphone>>>,
    mic_error: String,
    mic_action: MicAction,
    start_when_ready: bool,
    resume_write_due: Option<Instant>,
    stop_retry_due: Option<Instant>,
    meters: Meters,
    // A mic keeps its revision if rows move or it is removed and re-added.
    capture_revisions: HashMap<String, u64>,
    backup_ids: HashMap<String, Option<String>>,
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
    preset_tuning_revision: u64,
    remove_preset: Option<String>,
    profiles: profiles::Library,
    profiles_ui: ui::Profiles,
    preset_preview: Option<presets::Preview>,
    preset_preview_revision: u64,
    #[cfg(test)]
    live_sink: Option<mpsc::Sender<Session>>,
    nv: Broadcast,
    waiting: Option<Receiver<anyhow::Result<Broadcast>>>,
    nv_detected: bool,
    nv_error: String,
    restore_broadcast: bool,
    refresh_after_attach: bool,
    pending_mic: Option<String>,
    pending_mix_choice: Option<bool>,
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
        state.test_workers = Some(TestWorkers::default());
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
            startup: Startup::Ready,
            mcp: mcp::Control::default(),
            backup_ids: Self::backup_ids(&session),
            session,
            session_store,
            devices,
            discovery: discovery::Discovery::new(),
            #[cfg(test)]
            test_workers: None,
            engine: None,
            retiring: None,
            mic: None,
            resuming_feed: None,
            attaching: None,
            mic_error: String::new(),
            mic_action: MicAction::Connect,
            start_when_ready: false,
            resume_write_due: None,
            stop_retry_due: None,
            meters: Meters::default(),
            capture_revisions: HashMap::new(),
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
            preset_tuning_revision: 0,
            remove_preset: None,
            profiles: profiles::Library::default(),
            profiles_ui: ui::Profiles::default(),
            preset_preview: None,
            preset_preview_revision: 0,
            #[cfg(test)]
            live_sink: None,
            nv: Broadcast::default(),
            waiting: None,
            nv_detected: false,
            nv_error: String::new(),
            restore_broadcast: false,
            refresh_after_attach: false,
            pending_mic: None,
            pending_mix_choice: None,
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
    fn configuring_mic(&self) -> bool {
        self.mic_action != MicAction::Connect
    }
    fn mic_progress(&self) -> &'static str {
        match self.mic_action {
            MicAction::Connect => "Connecting Faderbird Mic…",
            MicAction::Install => "Setting up Faderbird Mic… Approve Windows setup when prompted.",
            MicAction::Repair => {
                "Restarting USBip… Approve the Windows prompt to reconnect Faderbird Mic."
            }
        }
    }
    fn attach(&mut self) {
        self.connect(MicAction::Connect)
    }
    fn install_driver(&mut self) {
        if self.engine.is_some() {
            self.error = "Stop the mix before installing the USB driver.".into();
            return;
        }
        if self.stopping() {
            self.error =
                "Audio devices are still closing. Try installing the driver again in a moment."
                    .into();
            return;
        }
        self.connect(MicAction::Install)
    }
    fn repair_mic(&mut self) {
        if self.mic_error != STALE_MIC {
            return;
        }
        if self.engine.is_some() || self.stopping() {
            self.error =
                "Stop the mix and wait for audio devices to close before restarting USBip.".into();
            return;
        }
        self.connect(MicAction::Repair)
    }
    #[cfg(windows)]
    fn resume_mic(&mut self) {
        if self.mic.as_ref().is_some_and(Microphone::suspended) {
            self.resuming_feed = self.mic.take().map(|mic| mic.feed);
            self.attach();
        }
    }
    fn connect(&mut self, action: MicAction) {
        if self.attaching.is_some() || self.mic.is_some() {
            return;
        }
        self.mic_action = action;
        if matches!(self.error.as_str(), MIC_OFFLINE | STALE_MIC) {
            self.error.clear();
        }
        self.mic_error.clear();
        let (tx, rx) = mpsc::channel();
        self.attaching = Some(rx);
        #[cfg(test)]
        if let Some(workers) = &mut self.test_workers {
            workers.attach = Some(tx);
            return;
        }
        let resume = self.resuming_feed.clone();
        thread::spawn(move || {
            let result = (|| {
                if action == MicAction::Install && !microphone::installed() {
                    microphone::setup(false)?
                }
                Microphone::attach(action == MicAction::Repair, resume)
            })();
            let _ = tx.send(result);
        });
    }
    fn has_mix_output(&self) -> bool {
        self.session.outputs.iter().any(|b| b.device.is_mixer())
    }
    fn validate_broadcast_mic(&self, id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.pending_mic.is_none(),
            "Refresh Broadcast to confirm the previous microphone change first."
        );
        anyhow::ensure!(
            !Self::session_feedback(&self.session, &self.nv, Some(id)),
            "That microphone would feed Broadcast back into itself. Select a physical mic instead."
        );
        Ok(())
    }
    fn broadcast_mix(&self) -> anyhow::Result<Action> {
        self.broadcast_mix_action(self.mic.is_some())
    }
    fn broadcast_mix_action(&self, mic_attached: bool) -> anyhow::Result<Action> {
        anyhow::ensure!(
            mic_attached && self.has_mix_output(),
            "Connect Faderbird Mic and add it in Routing first."
        );
        let id = self
            .nv
            .mix_device()
            .and_then(|d| d["id"].as_str())
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("Refresh Broadcast to find Faderbird Mic."))?;
        self.validate_broadcast_mic(id)?;
        Ok(Action::Device("microphone".into(), id.into()))
    }
    fn queue_broadcast_refresh(&mut self) {
        self.refresh_after_attach = self.nv_detected;
        self.restore_broadcast = self.refresh_after_attach
            && self.session.broadcast_mix
            && self.has_mix_output()
            && self.pending_mic.is_none();
    }
    fn invalidate_broadcast_intent(&mut self) {
        self.pending_mix_choice = None;
        self.restore_broadcast = false;
    }
    fn endpoint_volume(
        &mut self,
        id: &str,
        percent: Option<f32>,
        mute: Option<bool>,
    ) -> anyhow::Result<audio::Volume> {
        #[cfg(test)]
        if let Some(calls) = &mut self.volume_calls {
            calls.push((id.to_owned(), percent, mute));
            if let Some(volume) = self.test_workers.as_mut().and_then(|w| w.volume.as_mut()) {
                return volume(id, percent, mute);
            }
            let current = self.devices.volumes[id];
            return Ok(audio::Volume {
                percent: percent.unwrap_or(current.percent).round(),
                mute: mute.unwrap_or(current.mute),
            });
        }
        audio::set_volume(id.to_owned(), percent, mute)
    }
    fn set_volume(
        &mut self,
        id: String,
        percent: Option<f32>,
        mute: Option<bool>,
    ) -> anyhow::Result<audio::Volume> {
        anyhow::ensure!(
            self.devices.volumes.contains_key(&id),
            "Choose a Windows speaker or headphone endpoint."
        );
        let result = self.endpoint_volume(&id, percent, mute);
        let observed = match &result {
            Ok(level) => Some(*level),
            Err(_) if percent.is_none() && mute.is_none() => return result,
            // An earlier setter may have succeeded. With both fields absent the
            // endpoint only reads its current state. Keep the original error.
            Err(_) => self.endpoint_volume(&id, None, None).ok(),
        };
        self.discovery.volume_edited(&id, observed);
        if let Some(level) = observed {
            self.devices.volumes.insert(id, level);
        } else {
            self.devices.volumes.remove(&id);
        }
        result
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
        let Some(tx) = self.begin_broadcast(&action) else {
            return;
        };
        let nv = self.nv.clone();
        thread::spawn(move || {
            let _ = tx.send(broadcast::request(nv, action));
        });
    }
    fn begin_broadcast(
        &mut self,
        action: &Action,
    ) -> Option<mpsc::Sender<anyhow::Result<Broadcast>>> {
        if self.waiting.is_some() {
            return None;
        }
        if let Action::Device(kind, id) = action
            && kind == "microphone"
        {
            if let Err(error) = self.validate_broadcast_mic(id) {
                self.error = error.to_string();
                return None;
            }
            self.restore_broadcast = false;
            self.pending_mic = Some(id.clone());
            // A later refresh may find a different device under the same ID.
            self.pending_mix_choice = self.has_mix_output().then(|| {
                self.nv
                    .mix_device()
                    .is_some_and(|mic| mic["id"] == id.as_str())
            });
        }
        let (tx, rx) = mpsc::channel();
        self.reads_mic = matches!(action, Action::Refresh)
            || matches!(action, Action::Device(kind, _) if kind == "microphone");
        self.waiting = Some(rx);
        self.error.clear();
        if matches!(action, Action::Refresh) {
            self.begin_refresh();
        }
        self.nv_error.clear();
        Some(tx)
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
        self.reset_selection(i);
        self.sync_preset_preview();
    }
    fn reset_selection(&mut self, i: usize) {
        self.remove_preset = None;
        self.selected = i;
        self.history.fill(dsp::StageLevel::default());
        self.number = None;
        self.drag = None;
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
    fn close_request(
        &mut self,
        hide_on_close: impl FnOnce(&desktop::Desktop) -> bool,
    ) -> rune::CloseResponse {
        // Hiding the only window would leave a failed startup running in the tray.
        if matches!(self.startup, Startup::Failed(_)) {
            return rune::CloseResponse::Close;
        }
        if hide_on_close(&self.desktop) {
            self.on_tray_hide();
            rune::CloseResponse::Defer
        } else {
            rune::CloseResponse::Close
        }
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
                    self.preset_preview_revision = self.preset_preview_revision.wrapping_add(1);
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
            Ok(true) => self.preset_applied(),
            Ok(false) => self.cancel_preset_preview(),
            Err(e) => {
                self.error = format!("{e:#}");
                self.sync_preset_preview();
            }
        }
    }
    fn preset_applied(&mut self) {
        self.preset_tuning_revision = self.preset_tuning_revision.wrapping_add(1);
        self.preset_preview = None;
        self.remove_preset = None;
        self.history.fill(dsp::StageLevel::default());
        self.error.clear();
        self.changed();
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
        let next = self.profiles.prepare_recall(name)?;
        anyhow::ensure!(
            !self.feedback(&next),
            "Feedback risk. Choose a physical mic in Broadcast and refresh devices before recalling this profile."
        );
        self.apply_recalled_session(next);
        Ok(())
    }
    fn apply_recalled_session(&mut self, mut next: Session) {
        self.invalidate_broadcast_intent();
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
    }
    fn check_plugin_enable(&self, selected: Option<&std::path::Path>) -> anyhow::Result<()> {
        let Some(path) = self.plugins.iter().find(|p| Some(p.as_path()) == selected) else {
            anyhow::bail!("Select an installed VST3 effect before enabling this insert.");
        };
        // Failed scans retain the last catalog, including during a retry.
        // Check only the chosen file or bundle when turning the insert on.
        anyhow::ensure!(
            path.metadata().is_ok_and(|m| m.is_file() || m.is_dir()),
            "VST3 effect unavailable at {}. Rescan VST3 folders or select another effect.",
            path.display()
        );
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
                && let Err(error) = self.check_plugin_enable(ch.plugin.as_deref())
            {
                self.error = error.to_string();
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
    fn set_fallback(&mut self, source_id: &str, fallback: Option<&Device>) {
        let Some(ch) = self.session.inputs.get(self.selected) else {
            return;
        };
        if ch.source.id != source_id || ch.fallback.as_ref() == fallback {
            return;
        }
        let mut next = self.session.clone();
        next.inputs[self.selected].fallback = fallback.cloned();
        if let Err(e) = self.validate_mix_edit(&next, false) {
            self.error = format!("{e:#}");
            return;
        }
        self.error.clear();
        self.session = next;
        self.changed();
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
            // Check as late as possible. A mic can still switch after this
            // validation, including before the worker receives the edit.
            signal::validate_live_sends(self, &next)?;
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
        if let session_store::LoadOutcome::Loaded(session) =
            self.session_store.retry_load(&mut self.save)
        {
            self.invalidate_broadcast_intent();
            self.session = session;
            self.track_backup_changes();
            self.desk.reset();
            self.source_edit.clear();
            self.meters = Meters::default();
            self.select(Self::initial_selected(&self.session));
            self.reset_guide_after_session_load();
            self.inspector = Inspector::Effect;
            self.update_live();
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
    fn backup_ids(session: &Session) -> HashMap<String, Option<String>> {
        session
            .inputs
            .iter()
            .map(|ch| {
                (
                    ch.source.id.clone(),
                    ch.fallback.as_ref().map(|d| d.id.clone()),
                )
            })
            .collect()
    }
    fn track_backup_changes(&mut self) {
        // Fader moves and row reordering need no new map or ID copies.
        if self.backup_ids.len() == self.session.inputs.len()
            && self.session.inputs.iter().all(|ch| {
                self.backup_ids
                    .get(&ch.source.id)
                    .is_some_and(|old| old.as_ref() == ch.fallback.as_ref().map(|d| &d.id))
            })
        {
            return;
        }
        let next = Self::backup_ids(&self.session);
        for (id, previous) in &self.backup_ids {
            if next.get(id).and_then(Option::as_ref) != previous.as_ref() {
                let revision = self.capture_revisions.entry(id.clone()).or_default();
                *revision = revision.wrapping_add(1);
            }
        }
        self.backup_ids = next;
    }
    fn changed(&mut self) {
        self.track_backup_changes();
        // A late confirmation still matters for feedback, even if the original
        // route is gone. Re-adding the output cannot revive the old choice.
        if !self.has_mix_output() {
            self.invalidate_broadcast_intent();
        }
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
        if let Some(engine) = &mut self.engine {
            let feed = self
                .mic
                .as_ref()
                .map(|m| &m.feed)
                .or(self.resuming_feed.as_ref());
            engine.publish(next, feed.cloned());
        }
    }
    fn persist_mix_intent(&mut self, running: bool, now: Instant) -> anyhow::Result<()> {
        const WARNING: &str = "Could not save mixer restart preference. Retrying automatically.";
        // Only confirmed audio supersedes a pending Stop. A failed start must
        // still leave the next launch in standby.
        self.stop_retry_due = None;
        if running {
            self.resume_write_due = None;
        }
        let result = self.session_store.remember_mix(running);
        if result.is_err() {
            let retry = Some(now + Duration::from_secs(5));
            if running {
                self.resume_write_due = retry;
            } else {
                self.stop_retry_due = retry;
            }
            if self.error.is_empty() {
                self.error = WARNING.into();
            }
        } else if self.error == WARNING {
            self.error.clear();
        }
        result
    }
    fn persist_running_mix(&mut self, now: Instant) {
        if self.resume_write_due.is_some_and(|due| now >= due) {
            let _ = self.persist_mix_intent(true, now);
        }
    }
    fn retry_stop(&mut self, now: Instant) -> bool {
        if self.stop_retry_due.is_some_and(|due| now >= due) {
            let _ = self.persist_mix_intent(false, now);
            return true;
        }
        false
    }
    fn retire_engine(&mut self) {
        self.resume_write_due = None;
        if let Some(engine) = self.engine.take() {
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
            "Connect Faderbird Mic before adding it to a live mix."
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
            let _ = self.persist_mix_intent(false, Instant::now());
            return;
        }
        if self.configuring_mic() {
            self.error = if self.mic_action == MicAction::Repair {
                "Wait for USBip to restart before starting the mix."
            } else {
                "Wait for the USB driver installation to finish before starting the mix."
            }
            .into();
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
                    MIC_CONNECTING
                } else if self.mic_error == STALE_MIC {
                    STALE_MIC
                } else {
                    MIC_OFFLINE
                }
                .into();
                return;
            }
            self.resume_write_due = Some(Instant::now());
            let initial = self.start_session();
            self.desk.discard_pending_sends();
            #[cfg(test)]
            if let Some(workers) = &mut self.test_workers {
                let mut engine = audio::test_engine_for(&initial);
                let (tx, rx) = mpsc::channel();
                workers.reports = Some(tx);
                engine.report = rx;
                self.engine = Some(engine);
                return;
            }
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
    fn drain_reports(&mut self) -> bool {
        let mut draw = false;
        let mut stopped = false;
        while let Some(e) = &self.engine {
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
                    // Speech and the following silence can arrive in one draw.
                    ui::observe_guide(self);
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
            draw = true
        } else if draw {
            self.persist_running_mix(Instant::now());
            self.observe_send_review();
        }
        draw
    }
    fn broadcast_failed(&mut self, error: String) {
        self.nv.transport.clear();
        if self.reads_mic {
            self.nv.devices = serde_json::Value::Null;
        }
        self.nv_error = error;
    }
    fn confirmed_mic(&self) -> Option<&serde_json::Value> {
        if !self.reads_mic || self.nv.transport.is_empty() {
            return None;
        }
        self.nv.devices["microphones"]
            .as_array()?
            .iter()
            .find(|m| m["active"] == true)
    }
    fn poll_broadcast(&mut self, detected: impl FnOnce() -> bool) -> bool {
        let Some(rx) = &self.waiting else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(nv)) => {
                self.nv_detected = true;
                self.nv = nv;
                // An HTTP error may follow a successful switch. Only a fresh device
                // list with a confirmed active mic can retire the pending guard.
                if let Some(active) = self.confirmed_mic()
                    && let Some(id) = self.pending_mic.as_deref()
                {
                    let confirmed = active["id"] == id;
                    self.pending_mic = None;
                    if let Some(through_mix) = self.pending_mix_choice.take()
                        && confirmed
                        && self.has_mix_output()
                        && self.nv.through_mix() == through_mix
                        && self.session.broadcast_mix != through_mix
                    {
                        self.session.broadcast_mix = through_mix;
                        self.schedule_save();
                    }
                }
            }
            Ok(Err(e)) => {
                self.broadcast_failed(format!("Broadcast • {e:#}"));
                self.nv_detected = detected();
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.broadcast_failed("Broadcast worker stopped".into());
            }
            Err(mpsc::TryRecvError::Empty) => return false,
        }
        self.waiting = None;
        self.update_live();
        true
    }
    fn finish_requests(
        &mut self,
        detected: impl FnOnce() -> bool,
        mic_attached: bool,
        dispatch: impl FnOnce(&mut Self, Action),
    ) -> bool {
        let completed = self.poll_broadcast(detected);
        let mut draw = completed | self.drain_reports();
        // Only one Broadcast request can run at a time. Its MCP sender stays
        // pending until finish, even when the client has dropped the receiver.
        let broadcast_from_mcp = self.mcp.nv_reply.is_some();
        // Reply with the completed request before a follow-up replaces its result.
        mcp::finish(self);
        // Manual requests dismiss old errors. Automatic work must keep startup
        // warnings and errors just drained unless dispatch raises a new error.
        let dispatch_follow_up = |s: &mut Self, action| {
            let error = std::mem::take(&mut s.error);
            dispatch(s, action);
            if s.error.is_empty() {
                s.error = error;
            }
        };
        // Broadcast can switch to a physical mic while the virtual endpoint is absent.
        // Refresh its device list after attachment and restore only an explicit mix choice.
        if self.waiting.is_none() && self.refresh_after_attach {
            self.refresh_after_attach = false;
            dispatch_follow_up(self, Action::Refresh);
        } else if completed && self.restore_broadcast && self.confirmed_mic().is_some() {
            // get_broadcast can confirm a choice, but only a fresh automatic
            // or UI refresh can initiate a switch.
            if !self.session.broadcast_mix || !self.has_mix_output() || self.nv.through_mix() {
                self.restore_broadcast = false;
            } else if !broadcast_from_mcp
                && let Ok(action) = self.broadcast_mix_action(mic_attached)
            {
                self.restore_broadcast = false;
                dispatch_follow_up(self, action);
            }
        }
        if self.start_when_ready && self.attaching.is_none() && self.waiting.is_none() {
            self.start_when_ready = false;
            if self.error.is_empty() && !self.session_store.is_blocked() {
                self.toggle();
            }
            draw = true;
        }
        draw
    }
    fn poll(&mut self, _now: f64, tx: &mut Tx) -> bool {
        if !matches!(self.startup, Startup::Ready) {
            return false;
        }
        let mut draw = self.retiring.is_some() && !self.stopping();
        // Apply successful scans independently before mcp::finish replies to the batch.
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
                    self.mic_action = crate::MicAction::Connect;
                    match result {
                        Ok(mic) => {
                            #[cfg(windows)]
                            if let Some(tray) = &self.desktop.tray {
                                tray.track_mic(&mic);
                            }
                            self.mic = Some(mic);
                            self.queue_broadcast_refresh();
                        }
                        Err(e) => self.mic_error = format!("{e:#}"),
                    }
                    draw = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.attaching = None;
                    self.mic_action = crate::MicAction::Connect;
                    self.mic_error = "USB worker stopped".into();
                    draw = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if self.attaching.is_none() && self.error == MIC_CONNECTING {
                self.error.clear();
            }
            if self.attaching.is_none()
                && self.resuming_feed.take().is_some()
                && self.mic.is_none()
                && self.has_mix_output()
                && self.engine.is_some()
            {
                self.retire_engine();
                self.error = if self.mic_error == STALE_MIC {
                    STALE_MIC
                } else {
                    MIC_OFFLINE
                }
                .into();
            }
        }
        draw |= self.finish_requests(broadcast::detected, self.mic.is_some(), Self::nvidia);
        #[cfg(windows)]
        if let Some(tray) = &self.desktop.tray {
            tray.set_live(self.engine.is_some());
        }
        draw |= ui::poll_comparison(self);
        draw |= self.sync_preset_preview();
        draw |= self.retry_stop(Instant::now());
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
        } else if let Some(due) = self.stop_retry_due {
            tx.wake_after(due.saturating_duration_since(Instant::now()))
        }
        draw
    }
}
impl Drop for State {
    fn drop(&mut self) {
        if self.stop_retry_due.is_some() {
            let _ = self.session_store.remember_mix(false);
        }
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
        eprintln!("faderbird  {error:#}");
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
    let _ = rune::set_app_icon(include_bytes!("../assets/brand/faderbird.png").as_slice());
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
        ..AppSpec::new("Faderbird", (1220., 810.), State::init, ui::view)
    });
    let handle = app.handle();
    #[cfg(windows)]
    let app = app.on_close_request(|s, _| {
        s.close_request(|desktop| desktop.tray.as_ref().is_some_and(tray::Tray::hide_on_close))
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
    fn sign_in_ignores_explicit_start_flag() {
        assert!(!StartupFlags::parse(["--login"]).start_mix);
        assert!(!StartupFlags::parse(["--login", "--start-mix"]).start_mix);
        assert!(!StartupFlags::parse(["--start-mix", "--login"]).start_mix);
        let update = StartupFlags::parse(["--updated", "--start-mix"]);
        assert!(update.start_mix);
    }

    fn broadcast_mics(active: &str) -> Broadcast {
        Broadcast {
            transport: "HTTP".into(),
            devices: serde_json::json!({"microphones": [
                {"id": "physical", "name": "USB mic", "active": active == "physical"},
                {"id": "mix", "name": microphone::NAME, "active": active == "mix"}
            ]}),
            ..Default::default()
        }
    }

    fn broadcast_state() -> State {
        let mut s = State::test_state();
        s.session.add_bus(Device::virtual_mic());
        s.session.inputs.push(Channel::new(
            Device {
                id: "physical".into(),
                name: "USB mic".into(),
            },
            1,
        ));
        s.nv = broadcast_mics("physical");
        s
    }

    fn broadcast_sender(s: &mut State, reads_mic: bool) -> mpsc::Sender<anyhow::Result<Broadcast>> {
        let action = if reads_mic {
            Action::Refresh
        } else {
            Action::Effect("studio_voice".into(), true, serde_json::Value::Null)
        };
        s.begin_broadcast(&action).unwrap()
    }

    fn choose_mic(s: &mut State, id: &str) -> mpsc::Sender<anyhow::Result<Broadcast>> {
        s.begin_broadcast(&Action::Device("microphone".into(), id.into()))
            .unwrap()
    }

    #[test]
    fn broadcast_confirmation_waits_for_a_fresh_active_mic_to_release_the_guard() {
        let mut s = broadcast_state();
        drop(choose_mic(&mut s, "mix"));
        assert!(s.poll_broadcast(|| unreachable!()));
        for (reads_mic, active) in [(false, true), (true, false), (true, true)] {
            let tx = broadcast_sender(&mut s, reads_mic);
            assert!(!s.poll_broadcast(|| unreachable!()));
            assert!(s.waiting.is_some());
            assert_eq!(s.pending_mic.as_deref(), Some("mix"));
            tx.send(Ok(broadcast_mics(if active { "mix" } else { "" })))
                .unwrap();
            assert!(s.poll_broadcast(|| unreachable!()));
            assert!(s.waiting.is_none());
            assert!(s.nv_detected && s.nv_error.is_empty());
            assert_eq!(s.nv.transport, "HTTP");
            let confirmed = reads_mic && active;
            assert_eq!(s.pending_mic.is_none(), confirmed);
            assert_eq!(s.session.broadcast_mix, confirmed);
            assert_eq!(s.save.is_some(), confirmed);
        }
    }

    #[test]
    fn broadcast_confirmation_cannot_restore_a_removed_or_readded_mix() {
        for readd in [false, true] {
            let mut s = broadcast_state();
            s.session.broadcast_mix = true;
            let tx = choose_mic(&mut s, "mix");
            s.session.remove_bus(0);
            s.changed();
            if readd {
                s.session.add_bus(Device::virtual_mic());
                s.changed();
            }
            assert!(!s.session.broadcast_mix && s.save.take().is_some());
            assert_eq!(s.pending_mic.as_deref(), Some("mix"));
            let (live, updates) = mpsc::channel();
            s.live_sink = Some(live);
            tx.send(Ok(broadcast_mics("mix"))).unwrap();
            assert!(s.poll_broadcast(|| unreachable!()));
            assert!(s.nv.through_mix() && s.nv_detected && s.pending_mic.is_none());
            assert_eq!(s.nv.transport, "HTTP");
            assert!(!s.session.broadcast_mix && s.save.is_none());
            assert!(updates.try_recv().unwrap() == s.session);
        }
    }

    #[test]
    fn broadcast_confirmation_cannot_overwrite_a_recalled_session() {
        for (saved, target) in [(false, "mix"), (true, "physical")] {
            let mut s = broadcast_state();
            s.session.broadcast_mix = saved;
            let tx = choose_mic(&mut s, target);
            s.apply_recalled_session(s.session.clone());
            assert_eq!(s.pending_mic.as_deref(), Some(target));
            assert!(s.save.take().is_some());
            tx.send(Ok(broadcast_mics(target))).unwrap();
            assert!(s.poll_broadcast(|| unreachable!()));
            assert!(s.pending_mic.is_none() && s.save.is_none());
            assert_eq!(s.session.broadcast_mix, saved);
        }
    }

    fn blocked_broadcast_session(path: &std::path::Path) -> anyhow::Result<State> {
        std::fs::write(path, b"{broken")?;
        let mut s = session_with_test_mic(path);
        assert!(s.session_store.is_blocked());
        s.session.add_bus(Device::virtual_mic());
        s.nv = broadcast_mics("physical");
        Ok(s)
    }

    #[test]
    fn session_retry_broadcast_confirmation_cannot_overwrite_repair() -> anyhow::Result<()> {
        for (saved, target) in [(false, "mix"), (true, "physical")] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("session.json");
            let mut s = blocked_broadcast_session(&path)?;
            let tx = choose_mic(&mut s, target);

            let mut repaired = s.session.clone();
            repaired.inputs[0].gain = -3.;
            repaired.broadcast_mix = saved;
            let bytes = serde_json::to_vec(&repaired)?;
            std::fs::write(&path, &bytes)?;
            s.retry_session_load();
            assert!(!s.session_store.is_blocked() && s.session == repaired);
            assert_eq!(s.pending_mic.as_deref(), Some(target));
            assert!(s.validate_broadcast_mic("physical").is_err());
            assert!(s.save.is_none());

            tx.send(Ok(broadcast_mics(target))).unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(s.pending_mic.is_none());
            assert_eq!(s.nv.through_mix(), target == "mix");
            assert_eq!(s.session.broadcast_mix, saved);
            assert!(s.save.is_none());
            drop(s);
            assert_eq!(std::fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn session_retry_broadcast_restore_cannot_outlive_replaced_session() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut s = blocked_broadcast_session(&path)?;
        s.session.broadcast_mix = true;
        s.changed();
        let refresh = queued_refresh(&mut s);
        assert!(s.restore_broadcast && s.save.is_none());

        // Both mixes prefer the virtual mic, so checking the new flag alone
        // cannot distinguish this old attachment request from a fresh one.
        let mut repaired = s.session.clone();
        repaired.inputs[0].mute = true;
        session_store::save_to(&path, &repaired)?;
        s.retry_session_load();
        assert!(!s.session_store.is_blocked() && s.session == repaired);
        refresh.send(Ok(broadcast_mics("physical"))).unwrap();
        assert!(finish_without_dispatch(&mut s));
        assert!(!s.restore_broadcast && s.pending_mic.is_none());
        assert!(s.session == repaired && s.save.is_none());
        Ok(())
    }

    #[test]
    fn session_retry_broadcast_choice_survives_when_the_mix_is_kept() -> anyhow::Result<()> {
        for confirm_while_blocked in [true, false] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("session.json");
            let mut s = blocked_broadcast_session(&path)?;
            let tx = choose_mic(&mut s, "mix");
            s.retry_session_load();
            assert!(s.session_store.is_blocked() && s.save.is_none());
            if !confirm_while_blocked {
                std::fs::remove_file(&path)?;
                s.retry_session_load();
                assert!(!s.session_store.is_blocked() && s.save.is_none());
            }
            tx.send(Ok(broadcast_mics("mix"))).unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(s.session.broadcast_mix && s.pending_mic.is_none());
            if confirm_while_blocked {
                assert!(s.save.is_none());
                assert_eq!(std::fs::read(&path)?, b"{broken");
                std::fs::remove_file(&path)?;
                s.retry_session_load();
            }
            assert!(s.save.is_some());
            drop(s);
            assert!(matches!(
                session_store::load_from(&path),
                session_store::LoadOutcome::Loaded(session) if session.broadcast_mix
            ));
        }
        Ok(())
    }

    #[test]
    fn broadcast_confirmation_of_another_mic_only_releases_the_guard() {
        let mut s = broadcast_state();
        choose_mic(&mut s, "physical")
            .send(Err(anyhow::anyhow!("unconfirmed switch")))
            .unwrap();
        assert!(s.poll_broadcast(|| true));
        assert_eq!(s.pending_mic.as_deref(), Some("physical"));
        broadcast_sender(&mut s, true)
            .send(Ok(broadcast_mics("mix")))
            .unwrap();
        assert!(s.poll_broadcast(|| unreachable!()));
        assert!(s.pending_mic.is_none() && s.nv.through_mix());
        assert!(!s.session.broadcast_mix && s.save.is_none());
    }

    #[test]
    fn broadcast_confirmation_cannot_reverse_a_choice_when_an_id_is_reused() {
        for (saved, target, active) in [(false, "physical", "mix"), (true, "mix", "physical")] {
            let mut s = broadcast_state();
            s.session.broadcast_mix = saved;
            drop(choose_mic(&mut s, target));
            assert!(s.poll_broadcast(|| unreachable!()));
            let mut fresh = broadcast_mics(active);
            fresh.devices["microphones"][0]["id"] = "mix".into();
            fresh.devices["microphones"][1]["id"] = "physical".into();
            broadcast_sender(&mut s, true).send(Ok(fresh)).unwrap();
            assert!(s.poll_broadcast(|| unreachable!()));
            assert!(s.pending_mic.is_none() && s.save.is_none());
            assert_eq!(s.nv.through_mix(), !saved);
            assert_eq!(s.session.broadcast_mix, saved);
        }
    }

    #[test]
    fn broadcast_request_error_rechecks_detection() {
        let mut s = State::test_state();
        s.nv.transport = "HTTP".into();
        s.nv.devices = serde_json::json!({"microphones": []});
        s.pending_mic = Some("mix".into());
        broadcast_sender(&mut s, true)
            .send(Err(anyhow::anyhow!("request failed")))
            .unwrap();
        assert!(s.poll_broadcast(|| true));
        assert!(s.waiting.is_none() && s.nv.transport.is_empty());
        assert!(s.nv.devices.is_null() && s.nv_detected);
        assert_eq!(s.nv_error, "Broadcast • request failed");
        assert_eq!(s.pending_mic.as_deref(), Some("mix"));
    }

    #[test]
    fn broadcast_worker_disconnect_finishes_the_request() {
        let devices = serde_json::json!({"microphones": [{"name": "USB mic", "active": true}]});
        for reads_mic in [false, true] {
            let mut s = State::test_state();
            let (live, updates) = mpsc::channel();
            s.live_sink = Some(live);
            s.nv.transport = "HTTP".into();
            s.nv.devices = devices.clone();
            s.nv_detected = true;
            s.pending_mic = Some("mix".into());
            s.refresh_after_attach = true;
            s.start_when_ready = true;
            drop(broadcast_sender(&mut s, reads_mic));
            if reads_mic {
                assert!(updates.try_recv().unwrap() == s.session);
            }

            assert!(s.poll_broadcast(|| panic!("disconnect must not probe Broadcast")));
            assert!(s.waiting.is_none() && s.nv.transport.is_empty());
            assert_eq!(s.nv_error, "Broadcast worker stopped");
            if reads_mic {
                assert!(s.nv.devices.is_null());
            } else {
                assert_eq!(s.nv.devices, devices);
            }
            assert_eq!(s.pending_mic.as_deref(), Some("mix"));
            assert!(s.nv_detected && s.refresh_after_attach && s.start_when_ready);
            assert!(updates.try_recv().unwrap() == s.session);
            assert!(!s.poll_broadcast(|| unreachable!()));
            assert!(updates.try_recv().is_err());
        }
    }

    #[test]
    fn broadcast_disconnect_does_not_resume_an_unconfirmed_return() {
        let mut s = State::test_state();
        s.session.add_bus(Device::virtual_mic());
        s.session.inputs.push(Channel::new(
            Device {
                id: "nv".into(),
                name: "NVIDIA Broadcast".into(),
            },
            1,
        ));
        let (live, updates) = mpsc::channel();
        s.live_sink = Some(live);
        let tx = broadcast_sender(&mut s, true);
        assert!(!updates.try_recv().unwrap().inputs[0].sends[0]);

        drop(tx);
        assert!(s.poll_broadcast(|| unreachable!()));
        assert!(s.error.contains("Feedback risk"));
        assert!(updates.try_recv().is_err());
        assert!(s.session.inputs[0].sends[0]);
    }

    #[test]
    fn broadcast_reply_precedes_queued_refresh_and_auto_start_waits() {
        for success in [false, true] {
            let mut s = broadcast_state();
            let (tx, mut reply) = tokio::sync::oneshot::channel();
            s.mcp.nv_reply = Some(tx);
            s.nv_detected = true;
            s.session.broadcast_mix = true;
            s.start_when_ready = true;
            let worker = broadcast_sender(&mut s, true);
            s.queue_broadcast_refresh();
            assert!(!s.finish_requests(|| unreachable!(), true, |_, _| unreachable!()));
            assert!(s.mcp.nv_reply.is_some() && s.refresh_after_attach);

            let devices = serde_json::json!({"microphones": [{"name": "USB mic", "active": true}]});
            if success {
                worker
                    .send(Ok(Broadcast {
                        transport: "HTTP".into(),
                        devices: devices.clone(),
                        ..Default::default()
                    }))
                    .unwrap();
            }
            drop(worker);

            let mut refresh = None;
            assert!(s.finish_requests(
                || unreachable!(),
                true,
                |s, action| {
                    assert!(matches!(action, Action::Refresh));
                    assert!(s.mcp.nv_reply.is_none());
                    let result = reply.try_recv().unwrap();
                    if success {
                        assert_eq!(result.unwrap()["devices"], devices);
                    } else {
                        assert_eq!(result.unwrap_err().to_string(), "Broadcast worker stopped");
                    }
                    refresh = Some(broadcast_sender(s, true));
                }
            ));
            assert!(refresh.is_some() && !s.refresh_after_attach);
            assert!(s.restore_broadcast && s.start_when_ready);

            refresh
                .unwrap()
                .send(Ok(broadcast_mics("physical")))
                .unwrap();
            let mut restore = None;
            assert!(s.finish_requests(|| unreachable!(), true, |s, action| {
                assert!(matches!(&action, Action::Device(kind, id) if kind == "microphone" && id == "mix"));
                restore = s.begin_broadcast(&action);
            }));
            assert!(!s.restore_broadcast && s.start_when_ready);
            // Keep the mock in standby when the last request completes.
            s.error = "standby".into();
            restore.unwrap().send(Ok(broadcast_mics("mix"))).unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(!s.start_when_ready && s.engine.is_none());
            assert!(s.nv.through_mix() && s.pending_mic.is_none() && s.save.is_none());
        }
    }

    fn physical_mix() -> State {
        let mut s = State::test_state();
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.inputs.push(Channel::new(Device::default(), 1));
        s
    }

    #[test]
    fn restart_marker_retries_after_backoff_and_stops_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("session.running");
        std::fs::create_dir(&marker).unwrap();
        let mut s = physical_mix();
        s.session_store = session_store::SessionStore::open(dir.path().join("session.json")).0;
        s.toggle();
        let now = Instant::now();
        s.persist_running_mix(now);
        assert!(s.error.contains("Retrying"));
        std::fs::remove_dir(&marker).unwrap();
        s.persist_running_mix(now + Duration::from_secs(1));
        assert!(!marker.exists());
        s.persist_running_mix(now + Duration::from_secs(5));
        assert!(s.session_store.resume_mix());
        assert!(s.error.is_empty());
        assert!(s.resume_write_due.is_none());
    }

    #[test]
    fn stop_retries_without_audio_and_flushes_on_exit() {
        for exit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let marker = dir.path().join("session.running");
            std::fs::create_dir(&marker).unwrap();
            let mut s = physical_mix();
            s.session_store = session_store::SessionStore::open(dir.path().join("session.json")).0;
            s.toggle();
            s.toggle();
            assert!(s.engine.is_none());
            let due = s.stop_retry_due.unwrap();
            std::fs::remove_dir(&marker).unwrap();
            std::fs::write(&marker, b"1").unwrap();
            assert!(!s.retry_stop(due - Duration::from_secs(1)));
            assert!(s.session_store.resume_mix());
            if !exit {
                assert!(s.retry_stop(due));
                assert!(s.stop_retry_due.is_none());
                assert!(s.error.is_empty());
                assert!(!marker.exists());
            }
            drop(s);
            assert!(!marker.exists());
        }
    }

    #[test]
    fn remember_only_confirmed_audio_until_explicit_stop() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = physical_mix();
        s.session_store = session_store::SessionStore::open(dir.path().join("session.json")).0;
        s.toggle();
        assert!(!s.session_store.resume_mix());
        s.test_workers
            .as_ref()
            .unwrap()
            .reports
            .as_ref()
            .unwrap()
            .send(Ok(Meters::for_session(&s.session)))
            .unwrap();
        assert!(s.drain_reports());
        assert!(s.session_store.resume_mix());
        s.toggle();
        assert!(!s.session_store.resume_mix());
    }

    #[test]
    fn mix_install_blocks_physical_start_until_setup_finishes() {
        let mut s = physical_mix();
        s.install_driver();
        s.start_when_ready = true;
        let mut rt = rune::Runtime::new(s, ui::view, (1070., 650.), rune::Env::new(true, 1.));
        rt.update(|s, tx| {
            s.poll(0., tx);
        });
        assert!(rt.state.start_when_ready);
        assert!(rt.state.engine.is_none());

        rt.click("headerAction");
        assert!(rt.state.error.contains("driver installation"));
        assert!(rt.state.configuring_mic() && rt.state.attaching.is_some());
        assert!(rt.state.engine.is_none());
        assert!(!rt.state.start_when_ready);
        assert_eq!(rt.state.tab, 0);

        // Once setup ends, a physical mix can run even if the mic never connected.
        rt.update(|s, tx| {
            let worker = s.test_workers.as_mut().unwrap().attach.take().unwrap();
            worker.send(Err(anyhow::anyhow!("No mic"))).unwrap();
            s.poll(0., tx);
        });
        assert!(!rt.state.configuring_mic());
        assert!(rt.state.engine.is_none());
        rt.click("headerAction");
        assert!(rt.state.engine.is_some());
        assert!(rt.state.error.is_empty());
    }

    #[test]
    fn mix_install_automatic_start_obeys_the_installation_flag() {
        let mut s = physical_mix();
        // Exercise the automatic start path independently of the attachment wait.
        s.mic_action = crate::MicAction::Install;
        s.start_when_ready = true;
        let mut rt = rune::Runtime::new(s, ui::view, (1070., 650.), rune::Env::new(true, 1.));
        rt.update(|s, tx| {
            s.poll(0., tx);
        });
        assert!(rt.state.error.contains("driver installation"));
        assert!(rt.state.engine.is_none());
        assert!(!rt.state.start_when_ready);
    }

    #[test]
    fn mix_install_rejects_setup_but_allows_plain_attach_during_playback() {
        let mut s = physical_mix();
        s.engine = Some(audio::test_engine_for(&s.session));
        s.install_driver();
        assert!(s.error.contains("Stop the mix"));
        assert!(s.engine.is_some());
        assert!(!s.configuring_mic() && s.attaching.is_none());

        s.error.clear();
        s.attach();
        assert!(s.error.is_empty());
        assert!(s.engine.is_some());
        assert!(!s.configuring_mic() && s.attaching.is_some());

        s.toggle();
        s.retiring.take().unwrap().join().unwrap();
        s.toggle();
        assert!(s.engine.is_some() && s.attaching.is_some());
    }

    #[test]
    fn stranded_mic_explains_repair_and_clears_only_mic_errors() {
        let mut s = physical_mix();
        s.session.add_bus(Device::virtual_mic());
        s.mic_error = STALE_MIC.into();
        s.toggle();
        assert_eq!(s.error, STALE_MIC);
        s.repair_mic();
        assert!(s.error.is_empty() && s.configuring_mic());

        let mut s = physical_mix();
        s.error = "Unrelated error".into();
        s.attach();
        assert_eq!(s.error, "Unrelated error");
    }

    #[test]
    fn mic_repair_requires_a_stale_endpoint_and_idle_mixer() {
        let mut s = physical_mix();
        s.repair_mic();
        assert!(s.attaching.is_none());
        s.mic_error = STALE_MIC.into();
        s.engine = Some(audio::test_engine_for(&s.session));
        s.repair_mic();
        assert!(s.attaching.is_none() && s.error.contains("Stop the mix"));
        s.toggle();
        s.retiring.take().unwrap().join().unwrap();
        s.repair_mic();
        assert!(s.configuring_mic() && s.attaching.is_some() && s.mic_error.is_empty());
        assert!(s.mic_progress().contains("Restarting USBip"));
        s.toggle();
        assert!(s.engine.is_none() && s.error.contains("USBip to restart"));
    }

    #[test]
    fn mix_install_waits_for_retirement() {
        let mut s = physical_mix();
        let (release, wait) = mpsc::channel::<()>();
        s.retiring = Some(thread::spawn(move || {
            let _ = wait.recv();
        }));
        s.install_driver();
        assert!(s.error.contains("still closing"));
        assert!(!s.configuring_mic() && s.attaching.is_none());
        assert!(s.stopping());

        release.send(()).unwrap();
        s.retiring.take().unwrap().join().unwrap();
        s.install_driver();
        assert!(s.configuring_mic() && s.attaching.is_some());
    }

    fn finish_without_dispatch(s: &mut State) -> bool {
        s.finish_requests(
            || false,
            true,
            |_, _| panic!("unexpected Broadcast dispatch"),
        )
    }

    fn queued_refresh(s: &mut State) -> mpsc::Sender<anyhow::Result<Broadcast>> {
        s.nv_detected = true;
        s.queue_broadcast_refresh();
        let mut refresh = None;
        s.finish_requests(
            || unreachable!(),
            true,
            |s, action| {
                assert!(matches!(action, Action::Refresh));
                refresh = s.begin_broadcast(&action);
            },
        );
        refresh.unwrap()
    }

    #[test]
    fn broadcast_automatic_refresh_preserves_same_poll_speaker_failure() {
        let mut s = broadcast_state();
        s.session.outputs[0].device = Device {
            id: "speakers".into(),
            name: "Speakers".into(),
        };
        let (reports, rx) = mpsc::channel();
        let mut engine = audio::test_engine_for(&s.session);
        engine.report = rx;
        s.engine = Some(engine);
        reports
            .send(Err(anyhow::anyhow!("Speaker output failed")))
            .unwrap();

        // Drain the report and initialize the attachment refresh in one poll.
        let refresh = queued_refresh(&mut s);
        assert!(s.engine.is_none() && s.waiting.is_some());
        assert_eq!(s.error, "Speaker output failed");
        refresh
            .send(Err(anyhow::anyhow!("refresh failed")))
            .unwrap();
        assert!(finish_without_dispatch(&mut s));
        assert_eq!(s.error, "Speaker output failed");
        assert_eq!(s.nv_error, "Broadcast • refresh failed");

        // An explicit retry still dismisses the old errors.
        let _manual = broadcast_sender(&mut s, true);
        assert!(s.error.is_empty() && s.nv_error.is_empty());
    }

    #[test]
    fn broadcast_automatic_refresh_and_restore_preserve_the_startup_gate() {
        let mut s = broadcast_state();
        let warning = "Device discovery failed";
        s.error = warning.into();
        s.session.broadcast_mix = true;
        s.start_when_ready = true;
        let refresh = queued_refresh(&mut s);
        let after_refresh = s.error.clone();
        assert!(s.start_when_ready && s.waiting.is_some());
        refresh.send(Ok(broadcast_mics("physical"))).unwrap();

        let mut restore = None;
        assert!(s.finish_requests(|| unreachable!(), true, |s, action| {
            assert!(matches!(&action, Action::Device(kind, id) if kind == "microphone" && id == "mix"));
            restore = s.begin_broadcast(&action);
        }));
        let after_restore = s.error.clone();
        assert!(s.start_when_ready && s.waiting.is_some());
        // Only dispatch sees a simulated attachment. Even a broken gate cannot
        // start audio with the virtual output disconnected in the test state.
        assert!(s.has_mix_output() && s.mic.is_none());
        restore.unwrap().send(Ok(broadcast_mics("mix"))).unwrap();
        assert!(finish_without_dispatch(&mut s));
        assert!(!s.start_when_ready && s.engine.is_none());
        assert_eq!(
            [
                after_refresh.as_str(),
                after_restore.as_str(),
                s.error.as_str()
            ],
            [warning; 3]
        );
        assert_eq!(s.tab, 0);
    }

    #[test]
    fn broadcast_automatic_refresh_keeps_new_feedback_errors_visible() {
        let mut s = broadcast_state();
        s.error = "Device discovery failed".into();
        s.session.inputs[0].source = s.session.outputs[0].device.loopback();
        s.live_sink = Some(mpsc::channel().0);
        let _refresh = queued_refresh(&mut s);
        assert!(s.error.contains("Loop detected"));
    }

    #[test]
    fn broadcast_restore_waits_for_fresh_complete_data_and_dispatches_once() {
        let mut missing_mix = broadcast_mics("physical");
        missing_mix.devices["microphones"]
            .as_array_mut()
            .unwrap()
            .pop();
        let mut missing_id = broadcast_mics("physical");
        missing_id.devices["microphones"][1]["id"] = serde_json::Value::Null;
        for result in [
            None,
            Some(Err(anyhow::anyhow!("refresh failed"))),
            Some(Ok(broadcast_mics(""))),
            Some(Ok(missing_mix)),
            Some(Ok(missing_id)),
        ] {
            let mut s = broadcast_state();
            s.session.broadcast_mix = true;
            let refresh = queued_refresh(&mut s);
            if let Some(result) = result {
                refresh.send(result).unwrap();
            }
            drop(refresh);
            assert!(finish_without_dispatch(&mut s));
            assert!(s.restore_broadcast && s.waiting.is_none());
            assert!(!finish_without_dispatch(&mut s));

            // An effect response can carry the old, apparently complete device list.
            broadcast_sender(&mut s, false)
                .send(Ok(broadcast_mics("physical")))
                .unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(!finish_without_dispatch(&mut s));
            assert!(s.restore_broadcast && s.save.is_none());

            // A get_broadcast read cannot authorize a write, even if the client left.
            for connected in [true, false] {
                let query = broadcast_sender(&mut s, true);
                let (tx, rx) = tokio::sync::oneshot::channel();
                s.mcp.nv_reply = Some(tx);
                let reply = connected.then_some(rx);
                assert!(!finish_without_dispatch(&mut s));
                let mut snapshot = broadcast_mics("physical");
                snapshot.devices["microphones"][1]["id"] = "query-only".into();
                query.send(Ok(snapshot.clone())).unwrap();
                assert!(finish_without_dispatch(&mut s));
                if let Some(mut reply) = reply {
                    let result = reply.try_recv().unwrap().unwrap();
                    assert_eq!(result["devices"], snapshot.devices);
                    assert_eq!(result["mix_input"], false);
                }
                assert!(s.mcp.nv_reply.is_none() && s.waiting.is_none());
                assert!(s.restore_broadcast && s.pending_mic.is_none());
                assert!(s.session.broadcast_mix && s.save.is_none());
                assert!(!finish_without_dispatch(&mut s));
            }

            // Only an independent refresh can restore, using its own device list.
            let mut fresh = broadcast_mics("physical");
            fresh.devices["microphones"][1]["id"] = "reconnected".into();
            broadcast_sender(&mut s, true)
                .send(Ok(fresh.clone()))
                .unwrap();
            let mut restore = None;
            assert!(s.finish_requests(|| unreachable!(), true, |s, action| {
                assert!(matches!(&action, Action::Device(kind, id) if kind == "microphone" && id == "reconnected"));
                restore = s.begin_broadcast(&action);
            }));
            assert!(!s.restore_broadcast && s.waiting.is_some());
            assert!(!finish_without_dispatch(&mut s));
            // Even an unconfirmed restore must never be replayed.
            drop(restore.unwrap());
            assert!(finish_without_dispatch(&mut s));
            assert_eq!(s.pending_mic.as_deref(), Some("reconnected"));
            // A canceled query still supplies fresh confirmation for the guard.
            s.mcp.nv_reply = Some(tokio::sync::oneshot::channel().0);
            broadcast_sender(&mut s, true).send(Ok(fresh)).unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(s.pending_mic.is_none() && !s.restore_broadcast);
            assert!(!finish_without_dispatch(&mut s));
        }
    }

    #[test]
    fn broadcast_manual_mic_choice_cancels_restore_before_confirmation() {
        for success in [false, true] {
            let mut s = broadcast_state();
            s.session.broadcast_mix = true;
            queued_refresh(&mut s).send(Ok(broadcast_mics(""))).unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(s.restore_broadcast);
            let manual = choose_mic(&mut s, "physical");
            assert!(!s.restore_broadcast && s.session.broadcast_mix);
            if success {
                manual.send(Ok(broadcast_mics("physical"))).unwrap();
            }
            drop(manual);
            assert!(finish_without_dispatch(&mut s));
            assert_eq!(s.session.broadcast_mix, !success);
            assert_eq!(s.save.is_some(), success);
            broadcast_sender(&mut s, true)
                .send(Ok(broadcast_mics("physical")))
                .unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(!s.session.broadcast_mix && s.save.is_some());
            assert!(s.pending_mic.is_none() && !s.restore_broadcast);
        }
    }

    #[test]
    fn broadcast_restore_requires_a_current_unsatisfied_preference() {
        for (saved, active) in [(false, "physical"), (true, "mix")] {
            let mut s = broadcast_state();
            s.session.broadcast_mix = saved;
            queued_refresh(&mut s)
                .send(Ok(broadcast_mics(active)))
                .unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert!(!s.restore_broadcast && s.save.is_none());
            broadcast_sender(&mut s, true)
                .send(Ok(broadcast_mics("physical")))
                .unwrap();
            assert!(finish_without_dispatch(&mut s));
            assert_eq!(s.session.broadcast_mix, saved);
        }
    }

    #[test]
    fn broadcast_restore_rechecks_attachment_and_routing() {
        let mut s = broadcast_state();
        s.session.broadcast_mix = true;
        queued_refresh(&mut s)
            .send(Ok(broadcast_mics("physical")))
            .unwrap();
        assert!(s.finish_requests(|| unreachable!(), false, |_, _| unreachable!()));
        assert!(!finish_without_dispatch(&mut s));

        s.session.inputs[0].source.name = "NVIDIA Broadcast".into();
        broadcast_sender(&mut s, true)
            .send(Ok(broadcast_mics("physical")))
            .unwrap();
        assert!(finish_without_dispatch(&mut s));
        s.session.remove_bus(0);
        s.changed();
        s.session.add_bus(Device::virtual_mic());
        s.changed();
        assert!(!s.restore_broadcast && !s.session.broadcast_mix);
        broadcast_sender(&mut s, true)
            .send(Ok(broadcast_mics("physical")))
            .unwrap();
        assert!(finish_without_dispatch(&mut s));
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

    fn check_fallback_feedback(pending: bool) {
        for indirect in [false, true] {
            let mut s = State::test_state();
            s.session.add_bus(Device::virtual_mic());
            s.session.add_bus(Device {
                id: "phones".into(),
                name: "Headphones".into(),
            });
            let mut primary = Channel::new(
                Device {
                    id: "primary".into(),
                    name: "USB mic".into(),
                },
                2,
            );
            primary.sends = vec![!indirect, indirect];
            s.session.inputs.push(primary);
            if indirect {
                let mut capture = Channel::new(s.session.outputs[1].device.loopback(), 2);
                capture.sends[0] = true;
                s.session.inputs.push(capture);
            }
            s.nv.devices = serde_json::json!({"microphones":[
                {"id":"mix","name":microphone::NAME,"active":!pending},
                {"id":"physical","name":"USB mic","active":pending}
            ]});
            s.pending_mic = pending.then(|| "mix".into());
            s.engine = Some(audio::test_engine_for(&s.session));
            s.tab = ui::TUNE;
            s.inspector = Inspector::Presets;
            s.start_preset_preview("Clear speech");
            let preview = s.active_preset_preview().unwrap().clone();
            let edit = s.engine.as_ref().unwrap().edit;
            let before = s.session.clone();
            let deadline = Instant::now() + Duration::from_secs(10);
            s.save = Some(deadline);
            let (tx, updates) = mpsc::channel();
            s.live_sink = Some(tx);

            let backup = Device {
                id: "nv".into(),
                name: "Microphone (NVIDIA Broadcast)".into(),
            };
            s.set_fallback("primary", Some(&backup));

            assert!(s.error.contains("Broadcast"), "{}", s.error);
            assert!(s.session == before);
            assert_eq!(s.engine.as_ref().unwrap().edit, edit);
            assert!(s.retiring.is_none());
            assert_eq!(s.save, Some(deadline));
            assert!(s.active_preset_preview() == Some(&preview));
            assert!(matches!(updates.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
    }

    #[test]
    fn fallback_feedback_rejects_active_broadcast_returns() {
        check_fallback_feedback(false);
    }

    #[test]
    fn fallback_feedback_rejects_pending_broadcast_returns() {
        check_fallback_feedback(true);
    }

    #[test]
    fn broadcast_return_is_never_sent_back_to_the_mix() {
        let mut session = Session::default();
        session.add_bus(Device::virtual_mic());
        let nv = Broadcast {
            devices: serde_json::json!({"microphones":[{"id":"mix","name":"Microphone (Faderbird Mic)","active":true},{"id":"mic","name":"Microphone (C-1U)","active":false}]}),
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

    fn session_with_test_mic(path: &std::path::Path) -> State {
        let devices = Devices {
            inputs: vec![Device {
                id: "mic-1".into(),
                name: "USB Mic".into(),
            }],
            ..Default::default()
        };
        State::init_from(
            path.to_owned(),
            devices,
            StartupFlags::default(),
            String::new(),
        )
    }

    #[test]
    fn session_retry_missing_saves_blocked_edits_on_drop() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        std::fs::write(&path, b"{broken")?;
        let mut state = session_with_test_mic(&path);
        assert!(state.session_store.is_blocked());
        assert!(!state.session.inputs[0].mute);
        state.session.inputs[0].mute = true;
        state.changed();
        assert!(state.save.is_none());

        std::fs::remove_file(&path)?;
        state.retry_session_load();
        assert!(!state.session_store.is_blocked());
        assert!(state.session.inputs[0].mute);
        assert!(state.save.is_some());
        drop(state);

        let saved = match session_store::load_from(&path) {
            session_store::LoadOutcome::Loaded(session) => session,
            other => panic!("expected saved session, got {other:?}"),
        };
        assert_eq!(saved.inputs[0].source.id, "mic-1");
        assert!(saved.inputs[0].mute);
        Ok(())
    }

    #[test]
    fn session_retry_repeated_failures_keep_edits_without_inputs() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let corrupt = b"{broken";
        std::fs::write(&path, corrupt)?;
        let mut state = State::init_from(
            path.clone(),
            Devices::default(),
            StartupFlags::default(),
            String::new(),
        );
        assert!(state.session.inputs.is_empty());
        state.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        state.changed();
        for _ in 0..2 {
            state.retry_session_load();
            assert!(state.session_store.is_blocked() && state.save.is_none());
            assert_eq!(std::fs::read(&path)?, corrupt);
        }

        std::fs::remove_file(&path)?;
        state.retry_session_load();
        assert!(!state.session_store.is_blocked() && state.save.is_some());
        drop(state);
        assert!(matches!(
            session_store::load_from(&path),
            session_store::LoadOutcome::Loaded(session)
                if session.outputs.iter().any(|bus| bus.device.id == "phones")
        ));
        Ok(())
    }

    #[test]
    fn session_retry_keeps_edits_paused_during_playback_and_teardown() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        std::fs::write(&path, b"{broken")?;
        let mut state = session_with_test_mic(&path);
        state.session.inputs[0].mute = true;
        state.changed();
        std::fs::remove_file(&path)?;

        state.engine = Some(audio::test_engine_for(&state.session));
        state.retry_session_load();
        assert!(state.session_store.is_blocked() && state.save.is_none());
        state.engine = None;
        let (release, wait) = mpsc::channel::<()>();
        state.retiring = Some(thread::spawn(move || {
            let _ = wait.recv();
        }));
        state.retry_session_load();
        assert!(state.session_store.is_blocked() && state.save.is_none());
        assert!(!path.try_exists()?);
        release.send(()).unwrap();
        state.retiring.take().unwrap().join().unwrap();

        state.retry_session_load();
        assert!(!state.session_store.is_blocked() && state.save.is_some());
        Ok(())
    }

    #[test]
    fn session_retry_repair_or_backup_clears_blocked_edits() -> anyhow::Result<()> {
        for backup in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("session.json");
            std::fs::write(&path, b"{broken")?;
            let mut state = session_with_test_mic(&path);
            state.session.inputs[0].mute = true;
            state.changed();
            assert!(state.session_store.is_blocked() && state.save.is_none());
            if backup {
                state.session_store.confirm_replace = true;
                state.recover_session_with_backup();
                assert_eq!(
                    std::fs::read(dir.path().join("session.backup-1.json"))?,
                    b"{broken"
                );
            } else {
                let mut repaired = state.session.clone();
                repaired.inputs[0].mute = false;
                session_store::save_to(&path, &repaired)?;
                state.retry_session_load();
                assert!(state.session == repaired);
            }
            assert!(!state.session_store.is_blocked() && state.save.is_none());

            // The next recovery has a mic but no edits of its own.
            std::fs::write(&path, b"{broken again")?;
            state.retry_session_load();
            assert!(state.session_store.is_blocked());
            std::fs::remove_file(&path)?;
            state.retry_session_load();
            assert!(!state.session_store.is_blocked() && state.save.is_none());
            drop(state);
            assert!(!path.try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn session_retry_controls_failed_then_repaired_load() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let corrupt = b"{corrupt session bytes\x00";
        std::fs::write(&path, corrupt)?;
        let mut state = session_with_test_mic(&path);
        assert!(state.session_store.is_blocked());
        state.session.inputs[0].gain = -6.;
        state.changed();

        state.retry_session_load();
        assert!(state.session_store.is_blocked());
        assert_eq!(state.session.inputs[0].gain, -6.);
        assert!(state.save.is_none());
        assert_eq!(std::fs::read(&path)?, corrupt);

        let mut repaired = state.session.clone();
        repaired.inputs[0].gain = -3.;
        session_store::save_to(&path, &repaired)?;
        let repaired_bytes = std::fs::read(&path)?;
        state.retry_session_load();
        assert!(!state.session_store.is_blocked());
        assert_eq!(state.session.inputs[0].gain, -3.);
        assert!(state.save.is_none());
        drop(state);
        assert_eq!(std::fs::read(&path)?, repaired_bytes);
        Ok(())
    }

    #[test]
    fn session_retry_controls_initially_missing_stays_clean() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut state = session_with_test_mic(&path);
        assert!(!state.session_store.is_blocked());
        assert!(state.save.is_none());
        assert!(!path.try_exists()?);

        state.retry_session_load();
        assert!(state.save.is_none());
        drop(state);
        assert!(!path.try_exists()?);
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
    fn ui_refresh_decouples_plugins_keeps_cache_and_handles_retry_and_list_devices() {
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
                let wait_while = |rt: &mut rune::Runtime<State>, busy: fn(&State) -> bool| {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while busy(&rt.state) {
                        assert!(Instant::now() < deadline, "timed out waiting for discovery");
                        rt.update(|s, tx| {
                            s.poll(0., tx);
                        });
                        rt.frame(0.02);
                        thread::sleep(Duration::from_millis(5));
                    }
                };
                let wait_idle = |rt: &mut rune::Runtime<State>| {
                    wait_while(rt, |s| s.discovery.active());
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

                // 5. A full refresh finishes while an older UI scan is still blocked.
                let (entered, release) = arm(&device_gate);
                rt.update(|s, _| s.refresh_devices());
                entered
                    .recv_timeout(Duration::from_secs(3))
                    .expect("refresh_devices should start device scan");
                rt.update(|s, _| assert!(s.discovery.start_refresh()));
                wait_while(&mut rt, |s| {
                    s.discovery.devices_scanning() || s.discovery.plugins_scanning()
                });
                assert!(rt.state.discovery.active(), "older UI scan is still gated");
                let fresh_device = rt.state.devices.inputs[0].id.clone();
                let fresh_plugins = rt.state.plugins.clone();
                assert_eq!(fresh_device, "mic-6");
                assert_eq!(fresh_plugins, vec![PathBuf::from("Fresh3.vst3")]);
                assert!(rt.state.error.is_empty());
                release.send(()).unwrap();
                wait_idle(&mut rt);
                assert_eq!(rt.state.devices.inputs[0].id, fresh_device);
                assert_eq!(rt.state.plugins, fresh_plugins);
                assert!(rt.state.error.is_empty());
            })
            .unwrap()
            .join()
            .unwrap()
    }
}
