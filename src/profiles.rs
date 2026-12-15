//! Named full-mix profiles stored atomically alongside `session.json`.
use crate::{
    audio::Devices,
    model::{Channel, OutputMode, Session},
    storage::{read_optional, write_atomic},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const FORMAT_VERSION: u32 = 1;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    pub name: String,
    pub session: Session,
}

#[derive(Serialize, Deserialize)]
struct Store {
    version: u32,
    profiles: Vec<Profile>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SaveSummary {
    pub name: String,
    pub replaced: bool,
    pub excluded_apps: usize,
    pub bypassed_plugins: usize,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SourceReview {
    pub name: String,
    pub kind: &'static str,
    pub available: bool,
    pub gain: f32,
    pub mute: bool,
    pub solo: bool,
    pub active_effects: usize,
    pub hotkey: Option<String>,
    pub fallback: Option<(String, bool)>,
    pub sends: Vec<String>,
    pub has_plugin: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct DestinationReview {
    pub name: String,
    pub is_mixer: bool,
    pub available: bool,
    pub gain: f32,
    pub duck_db: f32,
    pub mute: bool,
    pub mode: OutputMode,
    pub send_count: usize,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ReferenceReview {
    pub name: String,
    pub available: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Review {
    pub sources: Vec<SourceReview>,
    pub destinations: Vec<DestinationReview>,
    pub reference: Option<ReferenceReview>,
    pub missing_sources: usize,
    pub missing_fallbacks: usize,
    pub missing_destinations: usize,
    pub missing_reference: bool,
    pub bypassed_plugins: usize,
}

impl Review {
    pub fn missing_count(&self) -> usize {
        self.missing_sources
            + self.missing_fallbacks
            + self.missing_destinations
            + usize::from(self.missing_reference)
    }
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= 32
            && !name.chars().any(char::is_control),
        "Enter a profile name of 1–32 characters."
    );
    Ok(())
}

fn sanitize(session: &Session) -> (Session, usize, usize) {
    let mut snap = session.clone();
    let before = snap.inputs.len();
    snap.inputs.retain(|ch| ch.source.app().is_none());
    let excluded_apps = before - snap.inputs.len();
    snap.broadcast_mix = false;
    snap.refresh_virtual_mic();
    let mut bypassed_plugins = 0;
    for ch in &mut snap.inputs {
        ch.alternate = None;
        if ch.fallback.as_ref().is_some_and(|d| d.app().is_some()) {
            ch.fallback = None;
        }
        if ch.disable_plugin() {
            bypassed_plugins += 1;
        }
    }
    (snap, excluded_apps, bypassed_plugins)
}

pub fn snapshot(session: &Session) -> Result<(Session, usize, usize)> {
    let (snap, excluded_apps, bypassed_plugins) = sanitize(session);
    ensure!(
        !snap.inputs.is_empty() || !snap.outputs.is_empty(),
        "Add at least one persistent source or destination before saving a profile. App audio is session-only."
    );
    snap.validate_snapshot()?;
    Ok((snap, excluded_apps, bypassed_plugins))
}

fn key_label(ch: &Channel) -> Option<String> {
    if ch.key == 0 {
        return None;
    }
    let key = ch.push_key_name()?;
    Some(if ch.talk {
        format!("Hold {key} to talk")
    } else {
        format!("Hold {key} to mute")
    })
}

pub fn review(profile: &Profile, devices: &Devices, mic_connected: bool) -> Review {
    let loopbacks = devices.loopbacks();
    let mut sources = Vec::with_capacity(profile.session.inputs.len());
    let mut missing_sources = 0;
    let mut missing_fallbacks = 0;
    let mut bypassed_plugins = 0;

    for ch in &profile.session.inputs {
        let is_playback = ch.source.playback_id().is_some();
        let available = if is_playback {
            loopbacks.iter().any(|d| d.id == ch.source.id)
        } else {
            devices.inputs.iter().any(|d| d.id == ch.source.id)
        };
        if !available {
            missing_sources += 1;
        }
        let fallback = ch.fallback.as_ref().map(|fb| {
            let fb_available = devices.inputs.iter().any(|d| d.id == fb.id);
            if !fb_available {
                missing_fallbacks += 1;
            }
            (fb.name.clone(), fb_available)
        });
        let sends = profile
            .session
            .outputs
            .iter()
            .zip(&ch.sends)
            .filter(|(_, on)| **on)
            .map(|(bus, _)| bus.device.name.clone())
            .collect();
        let has_plugin = ch.plugin.is_some();
        if has_plugin {
            bypassed_plugins += 1;
        }
        sources.push(SourceReview {
            name: ch.source.name.clone(),
            kind: if is_playback { "PLAYBACK" } else { "MIC" },
            available,
            gain: ch.gain,
            mute: ch.mute,
            solo: ch.solo,
            active_effects: ch.stages.iter().filter(|s| s.on).count(),
            hotkey: key_label(ch),
            fallback,
            sends,
            has_plugin,
        });
    }

    let mut destinations = Vec::with_capacity(profile.session.outputs.len());
    let mut missing_destinations = 0;
    for (i, bus) in profile.session.outputs.iter().enumerate() {
        let is_mixer = bus.device.is_mixer();
        let available = if is_mixer {
            cfg!(windows) && mic_connected
        } else {
            devices.outputs.iter().any(|d| d.id == bus.device.id)
        };
        if !available {
            missing_destinations += 1;
        }
        let send_count = profile
            .session
            .inputs
            .iter()
            .filter(|ch| ch.sends.get(i).copied().unwrap_or(false))
            .count();
        destinations.push(DestinationReview {
            name: bus.device.name.clone(),
            is_mixer,
            available,
            gain: bus.gain,
            duck_db: bus.duck_db,
            mute: bus.mute,
            mode: bus.mode,
            send_count,
        });
    }

    let mut missing_reference = false;
    let reference = profile.session.reference.as_ref().map(|ref_dev| {
        let available = cfg!(all(windows, not(feature = "portable")))
            && devices.outputs.iter().any(|d| d.id == ref_dev.id);
        if !available {
            missing_reference = true;
        }
        ReferenceReview {
            name: ref_dev.name.clone(),
            available,
        }
    });

    Review {
        sources,
        destinations,
        reference,
        missing_sources,
        missing_fallbacks,
        missing_destinations,
        missing_reference,
        bypassed_plugins,
    }
}

pub(crate) fn matches_session(session: &Session) -> impl Fn(&Profile) -> bool {
    let snap = sanitize(session).0;
    move |profile| profile.session == snap
}

#[derive(Default)]
pub struct Library {
    path: PathBuf,
    saved: Vec<Profile>,
    pub problem: Option<String>,
}

impl Library {
    pub fn open(path: PathBuf) -> Self {
        let mut library = Self {
            path,
            ..Self::default()
        };
        let load = |lib: &mut Self| -> Result<()> {
            let Some(bytes) = read_optional(&lib.path)? else {
                return Ok(());
            };
            let store: Store = serde_json::from_slice(&bytes)?;
            ensure!(
                store.version == FORMAT_VERSION,
                "Unsupported profiles.json version {} (expected {}).",
                store.version,
                FORMAT_VERSION
            );
            for mut profile in store.profiles {
                validate_name(&profile.name)?;
                ensure!(
                    lib.find(&profile.name).is_none(),
                    "Duplicate profile name: {}",
                    profile.name
                );
                profile.session.validate_snapshot()?;
                profile.session.broadcast_mix = false;
                profile.session.refresh_virtual_mic();
                for ch in &mut profile.session.inputs {
                    ch.alternate = None;
                    ch.disable_plugin();
                }
                lib.saved.push(profile);
            }
            Ok(())
        };
        if let Err(e) = load(&mut library) {
            library.saved.clear();
            library.problem = Some(format!("Cannot read profiles.json. {e}"));
        }
        library
    }

    pub fn iter(&self) -> impl Iterator<Item = &Profile> {
        self.saved.iter()
    }

    pub fn len(&self) -> usize {
        self.saved.len()
    }

    pub fn is_empty(&self) -> bool {
        self.saved.is_empty()
    }

    pub fn find(&self, name: &str) -> Option<&Profile> {
        let key = name.trim().to_lowercase();
        self.saved.iter().find(|p| p.name.to_lowercase() == key)
    }

    pub fn save(&mut self, session: &Session, name: &str, replace: bool) -> Result<SaveSummary> {
        let name = name.trim();
        validate_name(name)?;
        let existing = self.find(name).map(|p| p.name.clone());
        ensure!(
            existing.is_none() || replace,
            "A profile named \"{}\" already exists. Confirm overwrite or choose another name.",
            existing.as_deref().unwrap_or(name)
        );
        let (snap, excluded_apps, bypassed_plugins) = snapshot(session)?;
        let mut saved = self.saved.clone();
        if let Some(old) = &existing {
            saved.retain(|p| p.name != *old);
        }
        saved.insert(
            0,
            Profile {
                name: name.into(),
                session: snap,
            },
        );
        self.commit(saved)?;
        Ok(SaveSummary {
            name: name.into(),
            replaced: existing.is_some(),
            excluded_apps,
            bypassed_plugins,
        })
    }

    pub fn remove(&mut self, name: &str) -> Result<String> {
        let old = self.find(name).context("Unknown profile.")?.name.clone();
        let mut saved = self.saved.clone();
        saved.retain(|p| p.name != old);
        self.commit(saved)?;
        Ok(old)
    }

    pub fn prepare_recall(&self, name: &str) -> Result<Session> {
        let profile = self.find(name).context("Unknown profile.")?;
        let mut next = profile.session.clone();
        next.broadcast_mix = false;
        for ch in &mut next.inputs {
            ch.alternate = None;
            ch.disable_plugin();
        }
        next.validate_snapshot()?;
        Ok(next)
    }

    fn commit(&mut self, saved: Vec<Profile>) -> Result<()> {
        ensure!(
            self.problem.is_none(),
            "Repair or remove profiles.json and reopen Faderbird before saving profiles."
        );
        let store = Store {
            version: FORMAT_VERSION,
            profiles: saved,
        };
        write_atomic(&self.path, &serde_json::to_vec_pretty(&store)?)?;
        self.saved = store.profiles;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Device, Fx, Stage};
    use std::fs;

    fn sample_session() -> Session {
        let mut s = Session::default();
        s.add_bus(Device::virtual_mic());
        s.outputs[0].gain = -3.5;
        s.outputs[0].duck_db = 12.5;
        s.add_bus(Device {
            id: "headphones".into(),
            name: "Headphones (USB)".into(),
        });
        s.outputs[1].gain = -6.0;
        s.outputs[1].mute = true;
        s.reference = Some(Device {
            id: "headphones".into(),
            name: "Headphones (USB)".into(),
        });
        s.broadcast_mix = true;

        let mut mic = Channel::new(
            Device {
                id: "mic-1".into(),
                name: "Microphone (C-1U)".into(),
            },
            2,
        );
        mic.gain = 4.5;
        mic.pan = -0.25;
        mic.delay = 15.0;
        mic.mute = false;
        mic.solo = true;
        mic.mono = true;
        mic.key = 0x77;
        mic.talk = false;
        mic.fallback = Some(Device {
            id: "mic-backup".into(),
            name: "Microphone (Webcam)".into(),
        });
        mic.sends = vec![true, true];
        mic.send_gain = vec![-2.0, -9.5];
        mic.stages.swap(0, 4);
        mic.stages
            .iter_mut()
            .find(|st| st.kind == Fx::Echo)
            .unwrap()
            .on = true;
        mic.stages
            .iter_mut()
            .find(|st| st.kind == Fx::Plugin)
            .unwrap()
            .on = true;
        mic.plugin = Some(PathBuf::from("C:/VST3/TDR Nova.vst3"));
        mic.controls.insert(7, 0.42);
        mic.alternate = Some(vec![Stage::new(Fx::HighPass)].into());
        s.inputs.push(mic);

        let mut app = Channel::new(
            Device {
                id: "pid:4242:987654321".into(),
                name: "Discord.exe · 4242".into(),
            },
            2,
        );
        app.sends = vec![false, true];
        s.inputs.push(app);

        let mut loopback = Channel::new(
            Device {
                id: "speakers".into(),
                name: "Speakers (Desk)".into(),
            }
            .loopback(),
            2,
        );
        loopback.sends = vec![true, false];
        loopback.send_gain = vec![-12.0, 0.0];
        s.inputs.push(loopback);
        s
    }

    #[test]
    fn voxarc_profile_refreshes_mic_on_open_and_recall() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        fs::write(&path, br#"{"version":1,"profiles":[{"name":"Desk","session":{
            "inputs":[],"outputs":[{"device":{"id":"voxarc:mic","name":"VoxArc Mic"},"gain":-3,"mute":true}]
        }}]}"#)?;
        let library = Library::open(path);
        assert_eq!(
            library.find("Desk").unwrap().session.outputs[0].device,
            Device::virtual_mic()
        );
        let recalled = library.prepare_recall("Desk")?;
        assert_eq!(recalled.outputs[0].device, Device::virtual_mic());
        assert_eq!(recalled.outputs[0].gain, -3.);
        assert!(recalled.outputs[0].mute);
        Ok(())
    }

    #[test]
    fn legacy_profile_outputs_recall_in_stereo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        fs::write(&path, br#"{"version":1,"profiles":[{"name":"Desk","session":{
            "inputs":[],"outputs":[{"device":{"id":"headphones","name":"Headphones"},"gain":-3,"mute":true}]
        }}]}"#)?;
        let library = Library::open(path);
        let recalled = library.prepare_recall("Desk")?;
        assert_eq!(recalled.outputs[0].mode, OutputMode::Stereo);
        assert_eq!(recalled.outputs[0].gain, -3.);
        assert!(recalled.outputs[0].mute);
        Ok(())
    }

    #[test]
    fn roundtrip_preserves_output_modes_and_excludes_ephemeral_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_none());
        assert!(library.is_empty());
        assert!(!path.exists());

        let mut session = sample_session();
        session.outputs[0].mode = OutputMode::Swap;
        session.outputs[1].mode = OutputMode::Mono;
        let summary = library.save(&session, "  Streaming  ", false)?;
        assert_eq!(summary.name, "Streaming");
        assert!(!summary.replaced);
        assert_eq!(summary.excluded_apps, 1);
        assert_eq!(summary.bypassed_plugins, 1);

        // Duplicate name without replace is rejected.
        assert!(library.save(&session, "streaming", false).is_err());

        let raw = fs::read_to_string(&path)?;
        assert!(raw.contains("\"version\": 1"));
        assert!(!raw.contains("pid:4242"));
        assert!(!raw.contains("alternate"));

        // Reopen from disk and prepare recall.
        let mut reopened = Library::open(path.clone());
        assert!(reopened.problem.is_none());
        assert_eq!(reopened.len(), 1);
        let profile = reopened.find("streaming").unwrap();
        assert!(matches_session(&session)(profile));

        let recalled = reopened.prepare_recall("STREAMING")?;
        assert!(matches_session(&recalled)(profile));
        assert!(!recalled.broadcast_mix);
        assert_eq!(recalled.outputs.len(), 2);
        assert_eq!(recalled.outputs[0].mode, OutputMode::Swap);
        assert_eq!(recalled.outputs[1].mode, OutputMode::Mono);
        assert_eq!(recalled.outputs[0].gain, -3.5);
        assert_eq!(recalled.outputs[0].duck_db, 12.5);
        assert_eq!(recalled.outputs[1].duck_db, 0.);
        assert_eq!(recalled.outputs[1].gain, -6.0);
        assert!(recalled.outputs[1].mute);
        assert_eq!(recalled.reference, session.reference);
        assert_eq!(recalled.inputs.len(), 2);

        let mic = &recalled.inputs[0];
        assert_eq!(mic.source.id, "mic-1");
        assert_eq!(mic.gain, 4.5);
        assert_eq!(mic.pan, -0.25);
        assert_eq!(mic.delay, 15.0);
        assert!(mic.solo && mic.mono);
        assert_eq!(mic.key, 0x77);
        assert!(!mic.talk);
        assert_eq!(mic.fallback.as_ref().unwrap().id, "mic-backup");
        assert_eq!(mic.sends, [true, true]);
        assert_eq!(mic.send_gain, [-2.0, -9.5]);
        assert_eq!(mic.stages[0].kind, Fx::Gate);
        assert!(mic.active(Fx::Echo));
        assert!(!mic.active(Fx::Plugin));
        assert_eq!(mic.plugin, Some(PathBuf::from("C:/VST3/TDR Nova.vst3")));
        assert_eq!(mic.controls.get(&7), Some(&0.42));
        assert!(mic.alternate.is_none());

        assert_eq!(recalled.inputs[1].source.id, "loopback:speakers");
        assert_eq!(recalled.inputs[1].send_gain, [-12.0, 0.0]);

        // Overwrite and remove work atomically.
        let replaced = reopened.save(&session, "Streaming", true)?;
        assert!(replaced.replaced);
        reopened.remove("streaming")?;
        assert!(Library::open(path).is_empty());
        Ok(())
    }

    #[test]
    fn matching_profiles_ignore_only_ephemeral_mix_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut library = Library::open(dir.path().join("profiles.json"));
        let mut session = sample_session();
        session.inputs[0].fallback = None;
        library.save(&session, "Streaming", false)?;
        let recalled = library.prepare_recall("Streaming")?;
        library.save(&recalled, "Podcast", false)?;
        let mut quiet = session.clone();
        quiet.inputs[0].gain = -12.0;
        library.save(&quiet, "Quiet", false)?;

        let matching_names = |live: &Session| {
            let matches = matches_session(live);
            library
                .iter()
                .filter(|profile| matches(profile))
                .map(|profile| profile.name.as_str())
                .collect::<Vec<_>>()
        };
        let equivalents = ["Podcast", "Streaming"];
        assert_eq!(matching_names(&session), equivalents);
        assert_eq!(matching_names(&recalled), equivalents);

        let mut without_app = session.clone();
        without_app.inputs.remove(1);
        assert_eq!(matching_names(&without_app), equivalents);

        let mut app_fallback = session.clone();
        app_fallback.inputs[0].fallback = Some(session.inputs[1].source.clone());
        assert_eq!(matching_names(&app_fallback), equivalents);

        let mut bypassed = session.clone();
        assert!(bypassed.inputs[0].disable_plugin());
        assert_eq!(matching_names(&bypassed), equivalents);

        let mut without_broadcast = session.clone();
        without_broadcast.broadcast_mix = false;
        assert_eq!(matching_names(&without_broadcast), equivalents);

        let mut without_alternate = session.clone();
        without_alternate.inputs[0].alternate = None;
        assert_eq!(matching_names(&without_alternate), equivalents);

        assert_eq!(matching_names(&quiet), ["Quiet"]);
        session.outputs[0].mode = OutputMode::Mono;
        assert!(matching_names(&session).is_empty());
        Ok(())
    }

    #[test]
    fn legacy_profiles_default_to_no_ducking_and_invalid_edits_leave_the_file_intact() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        let (mut session, _, _) = snapshot(&sample_session())?;
        let mut store =
            serde_json::json!({"version":1,"profiles":[{"name":"Old","session":session}]});
        let outputs = store["profiles"][0]["session"]["outputs"]
            .as_array_mut()
            .unwrap();
        for bus in outputs {
            bus.as_object_mut().unwrap().remove("duck_db");
        }
        let original = serde_json::to_vec(&store)?;
        fs::write(&path, &original)?;
        let mut library = Library::open(path.clone());
        let old = library.prepare_recall("Old")?;
        assert!(old.outputs.iter().all(|bus| bus.duck_db == 0.));
        session.outputs[0].duck_db = 24.5;
        assert!(library.save(&session, "Old", true).is_err());
        assert!(library.prepare_recall("Old")? == old);
        assert_eq!(fs::read(&path)?, original);

        store["profiles"][0]["session"]["outputs"][1]["duck_db"] = serde_json::json!(-1);
        let invalid = serde_json::to_vec(&store)?;
        fs::write(&path, &invalid)?;
        let broken = Library::open(path.clone());
        assert!(broken.problem.is_some());
        assert!(broken.prepare_recall("Old").is_err());
        assert_eq!(fs::read(&path)?, invalid);
        Ok(())
    }

    #[test]
    fn preserves_unreadable_or_incompatible_store_without_overwriting() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        let valid = sample_session();

        // Corrupt JSON is preserved untouched.
        fs::write(&path, b"{not valid json")?;
        let mut broken = Library::open(path.clone());
        assert!(broken.problem.is_some());
        assert!(broken.is_empty());
        assert!(broken.save(&valid, "Clean", false).is_err());
        assert_eq!(fs::read(&path)?, b"{not valid json");

        // Unsupported version is rejected and preserved untouched.
        let future = br#"{"version": 99, "profiles": []}"#;
        fs::write(&path, future)?;
        let mut incompatible = Library::open(path.clone());
        assert!(
            incompatible
                .problem
                .as_deref()
                .is_some_and(|m| m.contains("version 99"))
        );
        assert!(incompatible.save(&valid, "Clean", false).is_err());
        assert_eq!(fs::read(&path)?, future);

        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        let mut unreadable = Library::open(path.clone());
        assert!(unreadable.problem.is_some());
        assert!(unreadable.save(&valid, "Clean", false).is_err());
        assert!(unreadable.is_empty());
        assert!(path.is_dir());
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn dangling_link_blocks_profile_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        if !crate::storage::try_dangling_link(&path)? {
            return Ok(());
        }
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_some());
        assert!(library.save(&sample_session(), "Desk", false).is_err());
        assert!(library.is_empty());
        assert_eq!(fs::read_link(&path)?, PathBuf::from("missing.json"));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn failed_rename_preserves_profiles_and_cleans_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        let original = dir.path().join("original.json");
        let session = sample_session();
        Library::open(path.clone()).save(&session, "Desk", false)?;
        let bytes = fs::read(&path)?;
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_none());
        assert_eq!(library.len(), 1);
        let saved = library.saved.clone();

        fs::rename(&path, &original)?;
        fs::create_dir(&path)?;
        assert!(library.save(&session, "New", false).is_err());
        assert!(library.saved == saved);
        assert!(path.is_dir());
        assert_eq!(fs::read(original)?, bytes);
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn rejects_feedback_cycles_invalid_shape_and_duplicate_ids() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.json");
        let mut library = Library::open(path.clone());

        // App-only mix cannot be saved as an empty profile.
        let mut app_only = Session::default();
        app_only.inputs.push(Channel::new(
            Device {
                id: "pid:99:123".into(),
                name: "Player.exe · 99".into(),
            },
            0,
        ));
        assert!(library.save(&app_only, "Apps", false).is_err());

        // Direct and indirect loopback feedback cycles are rejected.
        let mut cycle = Session::default();
        let spk = Device {
            id: "spk".into(),
            name: "Speakers".into(),
        };
        cycle.add_bus(spk.clone());
        let mut lb = Channel::new(spk.loopback(), 1);
        lb.sends[0] = true;
        cycle.inputs.push(lb);
        assert!(library.save(&cycle, "Loop", false).is_err());

        let mut indirect = Session::default();
        let a = Device {
            id: "out-a".into(),
            name: "Out A".into(),
        };
        let b = Device {
            id: "out-b".into(),
            name: "Out B".into(),
        };
        indirect.add_bus(a.clone());
        indirect.add_bus(b.clone());
        let mut lb_a = Channel::new(a.loopback(), 2);
        lb_a.sends = vec![false, true];
        let mut lb_b = Channel::new(b.loopback(), 2);
        lb_b.sends = vec![true, false];
        indirect.inputs.push(lb_a);
        indirect.inputs.push(lb_b);
        assert!(library.save(&indirect, "IndirectLoop", false).is_err());

        // Echo active without reference, out-of-range gain, invalid key and duplicate stages are rejected.
        let mut no_ref = sample_session();
        no_ref.reference = None;
        assert!(library.save(&no_ref, "NoRef", false).is_err());

        let mut bad_gain = sample_session();
        bad_gain.inputs[0].gain = 99.0;
        assert!(library.save(&bad_gain, "BadGain", false).is_err());

        let mut bad_key = sample_session();
        bad_key.inputs[0].key = 0x41;
        assert!(library.save(&bad_key, "BadKey", false).is_err());

        let mut bad_stages = sample_session();
        bad_stages.inputs[0].stages.pop();
        assert!(library.save(&bad_stages, "BadStages", false).is_err());

        // Session-only app ID injected directly into profiles.json is rejected and file preserved.
        let app_store = Store {
            version: FORMAT_VERSION,
            profiles: vec![Profile {
                name: "InjectedApp".into(),
                session: sample_session(),
            }],
        };
        let app_bytes = serde_json::to_vec_pretty(&app_store)?;
        fs::write(&path, &app_bytes)?;
        let rejected_app = Library::open(path.clone());
        assert!(rejected_app.problem.is_some());
        assert_eq!(fs::read(&path)?, app_bytes);
        fs::remove_file(&path)?;

        // Duplicate input IDs are rejected.
        let mut dup_inputs = Session::default();
        dup_inputs.add_bus(Device::virtual_mic());
        dup_inputs.inputs.push(Channel::new(
            Device {
                id: "same".into(),
                name: "Mic A".into(),
            },
            1,
        ));
        dup_inputs.inputs.push(Channel::new(
            Device {
                id: "same".into(),
                name: "Mic B".into(),
            },
            1,
        ));
        assert!(library.save(&dup_inputs, "DupIn", false).is_err());

        // Simulate malformed stored data that bypassed add_bus.
        let mut dup_outputs = sample_session();
        dup_outputs.outputs[1].device.id = dup_outputs.outputs[0].device.id.clone();
        assert!(library.save(&dup_outputs, "DupOut", false).is_err());

        // Mismatched sends length / Echo without reference / tampered Plugin on disk.
        let mut bad_shape = sample_session();
        bad_shape.inputs.retain(|ch| ch.source.app().is_none());
        bad_shape.inputs[0].sends.pop();
        let store = Store {
            version: FORMAT_VERSION,
            profiles: vec![Profile {
                name: "Broken".into(),
                session: bad_shape,
            }],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store)?)?;
        let broken = Library::open(path.clone());
        assert!(broken.problem.is_some());

        // Hand-edited profiles.json with Plugin.on = true must keep Plugin bypassed on load & recall.
        let mut with_plugin = sample_session();
        with_plugin.inputs.retain(|ch| ch.source.app().is_none());
        with_plugin.inputs[0]
            .stages
            .iter_mut()
            .find(|st| st.kind == Fx::Plugin)
            .unwrap()
            .on = true;
        let store = Store {
            version: FORMAT_VERSION,
            profiles: vec![Profile {
                name: "PluginCheck".into(),
                session: with_plugin,
            }],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store)?)?;
        let loaded = Library::open(path);
        assert!(loaded.problem.is_none());
        let recalled = loaded.prepare_recall("PluginCheck")?;
        assert!(!recalled.inputs[0].active(Fx::Plugin));
        Ok(())
    }

    #[test]
    fn review_reports_missing_devices_without_substitution() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut library = Library::open(dir.path().join("profiles.json"));
        let session = sample_session();
        library.save(&session, "Desk", false)?;
        let profile = library.find("Desk").unwrap();

        let devices = Devices {
            inputs: vec![Device {
                id: "other-mic".into(),
                name: "Microphone (Other)".into(),
            }],
            outputs: vec![Device {
                id: "headphones".into(),
                name: "Headphones (USB)".into(),
            }],
            ..Default::default()
        };

        let report = review(profile, &devices, false);
        assert_eq!(report.destinations[0].duck_db, 12.5);
        assert_eq!(report.destinations[1].duck_db, 0.);
        assert_eq!(report.sources.len(), 2);
        assert!(!report.sources[0].available);
        assert_eq!(
            report.sources[0].fallback,
            Some(("Microphone (Webcam)".into(), false))
        );
        assert_eq!(report.sources[0].hotkey.as_deref(), Some("Hold F8 to mute"));
        assert_eq!(
            report.sources[0].sends,
            [crate::microphone::NAME, "Headphones (USB)"]
        );
        assert!(!report.sources[1].available);
        assert_eq!(report.missing_sources, 2);
        assert_eq!(report.missing_fallbacks, 1);
        assert_eq!(report.destinations.len(), 2);
        assert!(!report.destinations[0].available);
        assert!(report.destinations[1].available);
        assert_eq!(report.missing_destinations, 1);
        assert_eq!(report.bypassed_plugins, 1);

        // Recalling preserves exact saved device IDs without substituting `other-mic`.
        let recalled = library.prepare_recall("Desk")?;
        assert_eq!(recalled.inputs[0].source.id, "mic-1");
        assert_eq!(
            recalled.inputs[0].fallback.as_ref().unwrap().id,
            "mic-backup"
        );
        Ok(())
    }
}
