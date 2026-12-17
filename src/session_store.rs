//! Persistent session storage, recovery gating, and independent autosave warnings.
use crate::{model::Session, storage::write_atomic};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub enum LoadOutcome {
    Loaded(Session),
    Missing,
    Failed(String),
}

impl std::fmt::Debug for LoadOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loaded(_) => f.write_str("Loaded(..)"),
            Self::Missing => f.write_str("Missing"),
            Self::Failed(err) => f.debug_tuple("Failed").field(err).finish(),
        }
    }
}

pub fn parse_session(bytes: &[u8]) -> Result<Session> {
    let mut session: Session = serde_json::from_slice(bytes).context("Invalid session JSON")?;
    session.validate_and_normalize()?;
    Ok(session)
}

pub fn load_from(path: &Path) -> LoadOutcome {
    match fs::read(path) {
        Ok(bytes) => match parse_session(&bytes) {
            Ok(session) => LoadOutcome::Loaded(session),
            Err(err) => LoadOutcome::Failed(format!("{err:#}")),
        },
        Err(err) if err.kind() == ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Err(meta_err) if meta_err.kind() == ErrorKind::NotFound => LoadOutcome::Missing,
            Ok(_) => LoadOutcome::Failed(format!(
                "Session link target is missing at {}",
                path.display()
            )),
            Err(meta_err) => {
                LoadOutcome::Failed(format!("Could not inspect {}: {meta_err}", path.display()))
            }
        },
        Err(err) => LoadOutcome::Failed(format!("Could not read {}: {err}", path.display())),
    }
}

pub fn save_to(path: &Path, session: &Session) -> Result<()> {
    let mut saved = session.clone();
    saved.inputs.retain(|ch| ch.source.app().is_none());
    let bytes = serde_json::to_vec_pretty(&saved)?;
    write_atomic(path, &bytes)
}

fn write_unique_backup(path: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("Invalid session path")?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session");
    let ext = path.extension().and_then(|e| e.to_str());
    let candidate = |tag: String| match ext {
        Some(ext) => parent.join(format!("{stem}.backup-{tag}.{ext}")),
        None => parent.join(format!("{stem}.backup-{tag}")),
    };
    let try_create = |backup: PathBuf| -> Result<Option<PathBuf>> {
        match fs::File::create_new(&backup) {
            Ok(mut file) => {
                let res = (|| -> Result<()> {
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    Ok(())
                })();
                drop(file);
                if let Err(err) = res {
                    let _ = fs::remove_file(&backup);
                    return Err(err);
                }
                Ok(Some(backup))
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(None),
            Err(err) => Err(err.into()),
        }
    };
    for n in 1..=1000u32 {
        if let Some(backup) = try_create(candidate(n.to_string()))? {
            return Ok(backup);
        }
    }
    for _ in 0..8 {
        let nonce = getrandom::u64().unwrap_or(0);
        if let Some(backup) = try_create(candidate(format!("{nonce:016x}")))? {
            return Ok(backup);
        }
    }
    bail!("Could not create a unique backup file")
}

pub struct SessionStore {
    path: Option<PathBuf>,
    load_error: Option<String>,
    deferred_save: bool,
    save_error: Option<String>,
    pub confirm_replace: bool,
}

impl SessionStore {
    pub fn open(path: PathBuf) -> (Self, LoadOutcome) {
        let outcome = load_from(&path);
        let load_error = match &outcome {
            LoadOutcome::Failed(msg) => Some(msg.clone()),
            LoadOutcome::Loaded(_) | LoadOutcome::Missing => None,
        };
        (
            Self {
                path: Some(path),
                load_error,
                deferred_save: false,
                save_error: None,
                confirm_replace: false,
            },
            outcome,
        )
    }

    pub fn ephemeral() -> Self {
        Self {
            path: None,
            load_error: None,
            deferred_save: false,
            save_error: None,
            confirm_replace: false,
        }
    }

    // Keep restart intent local, outside exported mixes and profiles.
    pub fn resume_mix(&self) -> bool {
        self.path.as_ref().is_some_and(|path| {
            fs::read(path.with_extension("running")).is_ok_and(|data| data == b"1")
        })
    }

    pub fn remember_mix(&self, running: bool) -> Result<()> {
        if let Some(path) = &self.path {
            let marker = path.with_extension("running");
            if running {
                write_atomic(&marker, b"1")?;
            } else if let Err(error) = fs::remove_file(marker)
                && error.kind() != ErrorKind::NotFound
            {
                return Err(error.into());
            }
        }
        Ok(())
    }

    pub fn is_blocked(&self) -> bool {
        self.load_error.is_some()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// Local errors can contain paths and file contents. Only expose recovery guidance.
    pub(crate) fn autosave_status(&self, pending: bool) -> serde_json::Value {
        let (state, message) = if self.is_blocked() {
            (
                "paused",
                Some("Session load failed. Review recovery options in Faderbird."),
            )
        } else if pending && self.save_error.is_some() {
            (
                "retrying",
                Some("Changes are unsaved. Faderbird will retry automatically."),
            )
        } else if pending {
            ("pending", None)
        } else {
            ("idle", None)
        };
        serde_json::json!({"state": state, "pending": pending, "message": message})
    }

    pub fn file_name(&self) -> &str {
        self.path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("session.json")
    }

    pub fn save(&self, session: &Session) -> Result<()> {
        ensure!(
            !self.is_blocked(),
            "Session autosave is paused because {} could not be loaded.",
            self.file_name()
        );
        let Some(path) = &self.path else {
            return Ok(());
        };
        save_to(path, session)
    }

    pub fn schedule(&mut self, pending: &mut Option<Instant>) {
        if self.is_blocked() {
            // Remember the edit without arming autosave over an unreadable file.
            self.deferred_save = true;
            *pending = None;
        } else {
            *pending = Some(Instant::now() + Duration::from_millis(350));
        }
    }

    pub fn flush_due(&mut self, pending: &mut Option<Instant>, session: &Session) -> bool {
        if self.is_blocked() {
            *pending = None;
            return self.save_error.take().is_some();
        }
        if pending.is_none() {
            return self.save_error.take().is_some();
        }
        if !pending.is_some_and(|when| Instant::now() >= when) {
            return false;
        }
        self.flush_now(pending, session).unwrap_or(true)
    }

    pub fn flush_now(&mut self, pending: &mut Option<Instant>, session: &Session) -> Result<bool> {
        if self.is_blocked() {
            *pending = None;
            self.save_error = None;
            bail!(
                "Session autosave is paused because {} could not be loaded.",
                self.file_name()
            );
        }
        let had_warning = self.save_error.is_some();
        let path = self.path.clone();
        match crate::save_pending(pending, || match path.as_deref() {
            Some(path) => save_to(path, session),
            None => Ok(()),
        }) {
            Ok(()) => {
                self.save_error = None;
                Ok(had_warning)
            }
            Err(err) => {
                self.save_error = Some(format!("Changes not saved. Retrying in 5 seconds. {err}"));
                Err(err)
            }
        }
    }

    pub fn flush_for_update(
        &mut self,
        pending: &mut Option<Instant>,
        session: &Session,
    ) -> Result<()> {
        ensure!(
            !self.is_blocked(),
            "Repair or replace {} before installing an update.",
            self.file_name()
        );
        self.flush_now(pending, session).map(|_| ())
    }

    pub fn flush_on_exit(&mut self, pending: &mut Option<Instant>, session: &Session) {
        if !self.is_blocked() && pending.is_some() {
            let _ = self.flush_now(pending, session);
        }
    }

    fn clear_recovery(&mut self) {
        self.load_error = None;
        self.deferred_save = false;
        self.save_error = None;
    }

    pub fn retry_load(&mut self, pending: &mut Option<Instant>) -> LoadOutcome {
        self.confirm_replace = false;
        let outcome = self.path.as_deref().map_or(LoadOutcome::Missing, load_from);
        match &outcome {
            LoadOutcome::Loaded(_) => {
                self.clear_recovery();
                *pending = None;
            }
            LoadOutcome::Missing => {
                // The current mix survives, but a startup placeholder isn't an edit.
                let edited = self.deferred_save;
                self.clear_recovery();
                if edited {
                    self.schedule(pending);
                }
            }
            LoadOutcome::Failed(err) => {
                self.load_error = Some(err.clone());
                self.deferred_save |= pending.take().is_some();
            }
        }
        outcome
    }

    pub fn backup_and_replace(&mut self, session: &Session) -> Result<Option<PathBuf>> {
        self.confirm_replace = false;
        let Some(path) = self.path.clone() else {
            self.clear_recovery();
            return Ok(None);
        };
        let backup = match fs::read(&path) {
            Ok(original_bytes) => match write_unique_backup(&path, &original_bytes) {
                Ok(backup_path) => Some(backup_path),
                Err(err) => {
                    let msg = format!(
                        "Could not back up {} before replacing it: {err}",
                        path.display()
                    );
                    self.load_error = Some(msg.clone());
                    bail!("{msg}");
                }
            },
            Err(err) if err.kind() == ErrorKind::NotFound => match fs::symlink_metadata(&path) {
                Err(meta_err) if meta_err.kind() == ErrorKind::NotFound => None,
                Ok(_) => {
                    let msg = format!(
                        "Could not back up {}: symlink target is missing",
                        path.display()
                    );
                    self.load_error = Some(msg.clone());
                    bail!("{msg}");
                }
                Err(meta_err) => {
                    let msg = format!("Could not inspect {}: {meta_err}", path.display());
                    self.load_error = Some(msg.clone());
                    bail!("{msg}");
                }
            },
            Err(err) => {
                let msg = format!(
                    "Could not back up {} before replacing it: {err}",
                    path.display()
                );
                self.load_error = Some(msg.clone());
                bail!("{msg}");
            }
        };
        if let Err(err) = save_to(&path, session) {
            let msg = if let Some(backup_path) = &backup {
                format!(
                    "Saved backup to {}, but could not write {}: {err}",
                    backup_path.display(),
                    path.display()
                )
            } else {
                format!("Could not write {}: {err}", path.display())
            };
            self.load_error = Some(msg.clone());
            bail!("{msg}");
        }
        self.clear_recovery();
        Ok(backup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Channel, Device, Fx, ORDER};
    use serde_json::{Value, json};

    fn sample_session() -> Session {
        let mut session = Session::default();
        session.add_bus(Device::virtual_mic());
        session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        let mut ch = Channel::new(
            Device {
                id: "mic-1".into(),
                name: "USB Mic".into(),
            },
            session.outputs.len(),
        );
        ch.gain = -4.5;
        ch.sends = vec![true, true];
        ch.send_gain = vec![-2.0, -9.0];
        ch.stages.swap(0, 4);
        ch.stages
            .iter_mut()
            .find(|s| s.kind == Fx::Gate)
            .unwrap()
            .values[0] = -38.0;
        session.inputs.push(ch);
        session
    }

    fn tmp_files(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "tmp"))
            .collect()
    }

    #[test]
    fn duplicate_devices_block_writes_after_legacy_migration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        for kind in ["input", "output"] {
            let mut session = sample_session();
            if kind == "input" {
                session.inputs.push(session.inputs[0].clone());
                session.inputs[1].source.name = "Renamed mic".into();
            } else {
                session.outputs[1].device.id = "blood:mic".into();
            }
            let bytes = serde_json::to_vec(&session)?;
            fs::write(&path, &bytes)?;
            let (store, outcome) = SessionStore::open(path.clone());
            assert!(
                matches!(outcome, LoadOutcome::Failed(msg) if msg.contains(&format!("Duplicate {kind} device ID")))
            );
            assert!(store.save(&Session::default()).is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    fn assert_blocked_until_repaired(bytes: &[u8], valid: &Value, case: &str) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        fs::write(&path, bytes)?;
        let (mut store, outcome) = SessionStore::open(path.clone());
        assert!(
            matches!(outcome, LoadOutcome::Failed(_)),
            "{case}: {outcome:?}"
        );
        assert!(store.is_blocked(), "{case}");
        assert!(store.save(&Session::default()).is_err(), "{case}");
        assert_eq!(fs::read(&path)?, bytes, "{case}");
        let mut pending = None;
        assert!(
            matches!(store.retry_load(&mut pending), LoadOutcome::Failed(_)),
            "{case}"
        );
        assert!(store.is_blocked(), "{case}");
        assert_eq!(fs::read(&path)?, bytes, "{case}");

        fs::write(&path, serde_json::to_vec(valid)?)?;
        let mut repaired = match store.retry_load(&mut pending) {
            LoadOutcome::Loaded(session) => session,
            other => panic!("failed to reload after repairing {case}: {other:?}"),
        };
        assert!(!store.is_blocked(), "{case}");
        repaired.validate_snapshot()?;
        repaired.inputs[0].mute = !repaired.inputs[0].mute;
        store.save(&repaired)?;
        assert!(parse_session(&fs::read(&path)?)? == repaired, "{case}");
        Ok(())
    }

    fn assert_invalid_setting(valid: &Value, field: &str, invalid: Value) -> Result<()> {
        let case = format!("{field} = {invalid}");
        let mut data = valid.clone();
        *data.pointer_mut(field).unwrap() = invalid;
        let bytes = serde_json::to_vec(&data)?;
        let profile: Session = serde_json::from_slice(&bytes)?;
        assert!(profile.validate_snapshot().is_err(), "{case}");
        assert_blocked_until_repaired(&bytes, valid, &case)
    }

    #[test]
    fn invalid_mixer_settings_block_writes_until_repaired() -> Result<()> {
        for (field, invalid, valid) in [
            ("/inputs/0/gain", -37, -36),
            ("/inputs/0/gain", 25, 24),
            ("/inputs/0/pan", -2, -1),
            ("/inputs/0/pan", 2, 1),
            ("/inputs/0/delay", -1, 0),
            ("/inputs/0/delay", 1001, 1000),
            ("/inputs/0/key", 1, 0),
            ("/inputs/0/key", 0x75, 0x76),
            ("/inputs/0/key", 0x7a, 0x79),
            ("/outputs/1/gain", -49, -48),
            ("/outputs/1/gain", 13, 12),
        ] {
            let mut data = json!(sample_session());
            *data.pointer_mut(field).unwrap() = json!(valid);
            assert_invalid_setting(&data, field, json!(invalid))?;
        }
        Ok(())
    }

    #[test]
    fn invalid_endpoints_block_writes_until_repaired() -> Result<()> {
        let mut valid = json!(sample_session());
        valid["inputs"][0]["fallback"] = json!({"id": "mic-2", "name": "Backup"});
        valid["reference"] = json!({"id": "phones", "name": "Headphones"});
        let cases: &[(&str, &[&str])] = &[
            (
                "/inputs/0/source",
                &[
                    "pid:42:app",
                    "voxarc:mic",
                    "blood:mic",
                    "loopback:",
                    "loopback: \t",
                ],
            ),
            ("/outputs/1/device", &["pid:42:app", "loopback:phones"]),
            (
                "/inputs/0/fallback",
                &[
                    "pid:42:app",
                    "loopback:phones",
                    "voxarc:mic",
                    "blood:mic",
                    "mic-1",
                ],
            ),
            (
                "/reference",
                &["pid:42:app", "loopback:phones", "voxarc:mic", "blood:mic"],
            ),
        ];
        for &(field, invalid_ids) in cases {
            let mut missing = valid.clone();
            missing
                .pointer_mut(field)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("id");
            let bytes = serde_json::to_vec(&missing)?;
            assert!(
                serde_json::from_slice::<Session>(&bytes).is_err(),
                "{field}"
            );
            assert_blocked_until_repaired(&bytes, &valid, &format!("{field} missing ID"))?;

            let id_field = format!("{field}/id");
            for id in ["", " \t"].iter().chain(invalid_ids) {
                assert_invalid_setting(&valid, &id_field, json!(id))?;
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_plugin_controls_block_writes_until_repaired() -> Result<()> {
        let mut valid = json!(sample_session());
        valid["inputs"][0]["controls"] = json!({"7": 0.0, "8": 1.0});
        assert_invalid_setting(&valid, "/inputs/0/controls/7", json!(-0.01))?;
        assert_invalid_setting(&valid, "/inputs/0/controls/8", json!(1.01))
    }

    #[test]
    fn missing_file_is_distinguished_from_malformed_and_invalid_schema() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");

        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Missing));
        assert!(!store.is_blocked());

        // Malformed JSON
        fs::write(&path, b"{not json")?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());
        assert_eq!(fs::read(&path)?, b"{not json");

        // Wrong top-level JSON shape
        fs::write(&path, b"[]")?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());

        // Missing effect (wrong stage count)
        let mut missing_stage = sample_session();
        missing_stage.inputs[0].stages.pop();
        let bytes = serde_json::to_vec(&missing_stage)?;
        fs::write(&path, &bytes)?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());
        assert_eq!(fs::read(&path)?, bytes);

        // Duplicate effect (same length as ORDER, missing one Fx)
        let mut dup_stage = sample_session();
        let first_kind = dup_stage.inputs[0].stages[0].kind;
        dup_stage.inputs[0].stages[1].kind = first_kind;
        fs::write(&path, serde_json::to_vec(&dup_stage)?)?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());

        // Wrong parameter count
        let mut bad_params = sample_session();
        bad_params.inputs[0]
            .stages
            .iter_mut()
            .find(|s| s.kind == Fx::Gate)
            .unwrap()
            .values
            .pop();
        fs::write(&path, serde_json::to_vec(&bad_params)?)?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());

        // Persisted session-only app input
        let mut app_session = sample_session();
        app_session.inputs.push(Channel::new(
            Device {
                id: "pid:4242:browser".into(),
                name: "Browser".into(),
            },
            app_session.outputs.len(),
        ));
        fs::write(&path, serde_json::to_vec(&app_session)?)?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());

        // Directory at session path
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        let (store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());
        Ok(())
    }

    #[test]
    fn roundtrip_keeps_old_compatible_sessions_plugin_bypass_and_session_only_apps() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");

        // Build an older-format session JSON without send_gain, controls, or broadcast_mix,
        // with legacy blood:mic output, short sends, out-of-range values, and Plugin enabled.
        let mut base = sample_session();
        let plugin = base.inputs[0]
            .stages
            .iter_mut()
            .find(|s| s.kind == Fx::Plugin)
            .unwrap();
        plugin.on = true;
        plugin.values[0] = 250.0; // out of range -> clamped to 100.0

        let old_json = json!({
            "inputs": [{
                "source": base.inputs[0].source,
                "fallback": null,
                "gain": -3.0,
                "pan": 0.25,
                "delay": 12.0,
                "mute": false,
                "solo": false,
                "mono": true,
                "stages": base.inputs[0].stages,
                "sends": [true],
                "plugin": "test.vst3",
                "key": 0x79,
                "talk": true
            }],
            "outputs": [
                { "device": { "id": "blood:mic", "name": "BloodMixer" }, "gain": -2.0, "mute": false },
                { "device": { "id": "phones", "name": "Headphones" }, "gain": 0.0, "mute": false }
            ],
            "reference": null
        });
        fs::write(&path, serde_json::to_vec_pretty(&old_json)?)?;

        let (store, outcome) = SessionStore::open(path.clone());
        assert!(!store.is_blocked());
        let mut loaded = match outcome {
            LoadOutcome::Loaded(s) => s,
            other => panic!("expected Loaded, got {other:?}"),
        };
        assert_eq!(loaded.outputs[0].device, Device::virtual_mic());
        assert_eq!(loaded.outputs[0].gain, -2.);
        assert_eq!(loaded.inputs[0].gain, -3.);
        assert_eq!(loaded.inputs[0].pan, 0.25);
        assert_eq!(loaded.inputs[0].delay, 12.);
        assert_eq!(loaded.inputs[0].key, 0x79);
        assert_eq!(loaded.inputs[0].sends, [true, false]);
        assert_eq!(loaded.inputs[0].send_gain, [0.0, 0.0]);
        assert!(!loaded.broadcast_mix);
        assert_eq!(loaded.inputs[0].stages.len(), ORDER.len());
        assert_eq!(loaded.inputs[0].stages[0].kind, Fx::Gate);
        let plugin_stage = loaded.inputs[0]
            .stages
            .iter()
            .find(|s| s.kind == Fx::Plugin)
            .unwrap();
        assert!(!plugin_stage.on);
        assert_eq!(plugin_stage.values[0], 100.0);

        // Enable Plugin in memory and add a session-only app, then roundtrip save/load.
        loaded.inputs[0]
            .stages
            .iter_mut()
            .find(|s| s.kind == Fx::Plugin)
            .unwrap()
            .on = true;
        loaded.inputs[0].send_gain = vec![-90.0, 25.0];
        loaded.inputs.push(Channel::new(
            Device {
                id: "pid:9001:music".into(),
                name: "Music Player".into(),
            },
            loaded.outputs.len(),
        ));
        store.save(&loaded)?;
        assert!(tmp_files(dir.path()).is_empty());

        let (reloaded_store, outcome) = SessionStore::open(path);
        assert!(!reloaded_store.is_blocked());
        let reloaded = match outcome {
            LoadOutcome::Loaded(s) => s,
            other => panic!("expected Loaded, got {other:?}"),
        };
        assert_eq!(reloaded.inputs.len(), 1);
        assert_eq!(reloaded.inputs[0].source.id, "mic-1");
        assert_eq!(reloaded.inputs[0].send_gain, [-60.0, 12.0]);
        assert!(
            !reloaded.inputs[0]
                .stages
                .iter()
                .find(|s| s.kind == Fx::Plugin)
                .unwrap()
                .on
        );
        Ok(())
    }

    #[test]
    fn corrupt_bytes_preserved_until_retry_load_or_backup_and_replace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let corrupt = b"{corrupt session bytes\x00";
        fs::write(&path, corrupt)?;

        let (mut store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        assert!(store.is_blocked());

        let fallback = sample_session();
        let mut pending = None;
        store.schedule(&mut pending);
        assert!(pending.is_none());
        assert!(store.save(&fallback).is_err());
        pending = Some(Instant::now() - Duration::from_secs(1));
        assert!(!store.flush_due(&mut pending, &fallback));
        assert!(pending.is_none());
        pending = Some(Instant::now());
        assert!(store.flush_for_update(&mut pending, &fallback).is_err());
        store.flush_on_exit(&mut pending, &fallback);
        assert_eq!(fs::read(&path)?, corrupt);

        // Retry while still corrupt preserves bytes and stays blocked.
        assert!(matches!(
            store.retry_load(&mut pending),
            LoadOutcome::Failed(_)
        ));
        assert!(pending.is_none());
        assert!(store.is_blocked());
        assert_eq!(fs::read(&path)?, corrupt);

        // Repair the file externally and retry load -> succeeds and unblocks.
        save_to(&path, &fallback)?;
        let reloaded = match store.retry_load(&mut pending) {
            LoadOutcome::Loaded(s) => s,
            other => panic!("expected Loaded on retry, got {other:?}"),
        };
        assert!(!store.is_blocked());
        assert_eq!(reloaded.inputs.len(), fallback.inputs.len());
        store.save(&reloaded)?;

        // Explicit backup & replace creates a non-clobbering backup before writing.
        let path2 = dir.path().join("broken.json");
        let corrupt2 = b"broken-v2-bytes";
        fs::write(&path2, corrupt2)?;
        let existing_backup = dir.path().join("broken.backup-1.json");
        fs::write(&existing_backup, b"keep-existing-backup")?;

        let (mut store2, outcome2) = SessionStore::open(path2.clone());
        assert!(matches!(outcome2, LoadOutcome::Failed(_)));
        let backup = store2.backup_and_replace(&fallback)?.unwrap();
        assert_eq!(backup, dir.path().join("broken.backup-2.json"));
        assert_eq!(fs::read(&existing_backup)?, b"keep-existing-backup");
        assert_eq!(fs::read(&backup)?, corrupt2);
        assert!(!store2.is_blocked());
        assert!(matches!(load_from(&path2), LoadOutcome::Loaded(_)));

        // Unreadable directory cannot be backed up -> stays blocked and untouched.
        let dir_path = dir.path().join("dir-session.json");
        fs::create_dir(&dir_path)?;
        let (mut store3, outcome3) = SessionStore::open(dir_path.clone());
        assert!(matches!(outcome3, LoadOutcome::Failed(_)));
        assert!(store3.backup_and_replace(&fallback).is_err());
        assert!(store3.is_blocked());
        assert!(dir_path.is_dir());
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn recovery_backs_up_the_linked_bytes_beside_the_session_link() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        if !crate::storage::try_dangling_link(&path)? {
            return Ok(());
        }
        let relative = fs::read_link(&path)?;
        let target = dir.path().join(&relative);
        let (mut store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Failed(_)));
        let fallback = sample_session();
        assert!(store.backup_and_replace(&fallback).is_err());
        assert!(store.is_blocked() && !target.exists());
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);

        fs::write(&target, b"broken")?;
        let backup = store.backup_and_replace(&fallback)?.unwrap();
        assert_eq!(backup, dir.path().join("session.backup-1.json"));
        assert_eq!(fs::read(backup)?, b"broken");
        assert_eq!(fs::read_link(&path)?, relative);
        assert!(!store.is_blocked());
        assert!(matches!(load_from(&target), LoadOutcome::Loaded(s) if s == fallback));
        assert!(tmp_files(dir.path()).is_empty());
        Ok(())
    }

    #[test]
    fn autosave_retry_clears_warning_after_transient_write_failure() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let session = sample_session();

        let (mut store, outcome) = SessionStore::open(path.clone());
        assert!(matches!(outcome, LoadOutcome::Missing));

        // Block writes by placing a directory at the target file path.
        fs::create_dir(&path)?;
        let mut pending = Some(Instant::now() - Duration::from_secs(1));
        assert!(store.flush_due(&mut pending, &session));
        assert!(
            store
                .save_error()
                .is_some_and(|m| m.contains("Changes not saved. Retrying in 5 seconds."))
        );
        assert!(pending.is_some_and(|when| when > Instant::now()));
        assert!(tmp_files(dir.path()).is_empty());

        // Unblock path and trigger retry -> succeeds and clears warning.
        fs::remove_dir(&path)?;
        pending = Some(Instant::now() - Duration::from_secs(1));
        assert!(store.flush_due(&mut pending, &session));
        assert!(store.save_error().is_none());
        assert!(pending.is_none());
        assert!(matches!(load_from(&path), LoadOutcome::Loaded(_)));
        assert!(tmp_files(dir.path()).is_empty());
        Ok(())
    }
}
