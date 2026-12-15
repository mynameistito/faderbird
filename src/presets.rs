//! Portable voice tuning. Device-dependent effects stay in their original slots.
use crate::{
    model::{Channel, Fx, ORDER, Session, Stage},
    storage::{read_optional, write_atomic},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::LazyLock};

fn portable(kind: Fx) -> bool {
    !matches!(kind, Fx::Echo | Fx::Plugin)
}

pub(crate) fn tuning(ch: &Channel) -> impl Iterator<Item = &Stage> {
    ch.stages.iter().filter(|s| portable(s.kind))
}

fn write_portable(stages: &mut [Stage], next: &[Stage]) {
    for (slot, stage) in stages.iter_mut().filter(|s| portable(s.kind)).zip(next) {
        slot.clone_from(stage);
    }
}

#[derive(Clone, PartialEq)]
pub struct Preview {
    pub source_id: String,
    pub preset: String,
    stages: Vec<Stage>,
    baseline: Vec<Stage>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    stages: Vec<Stage>,
    // Identity of this save within the open library, independent of list order.
    #[serde(skip)]
    pub(crate) revision: u64,
    #[serde(skip)]
    pub description: &'static str,
}

impl Preset {
    fn factory(name: &str, description: &'static str, settings: &[(Fx, &[f32])]) -> Self {
        let stages = ORDER
            .into_iter()
            .filter(|&kind| portable(kind))
            .map(|kind| {
                let mut stage = Stage::new(kind);
                let params = settings.iter().find(|(fx, _)| *fx == kind);
                stage.on = params.is_some();
                if let Some((_, values)) = params {
                    stage.values = values.to_vec();
                }
                stage
            })
            .collect();
        Self {
            name: name.into(),
            stages,
            revision: 0,
            description,
        }
    }
    pub fn built_in(&self) -> bool {
        !self.description.is_empty()
    }
    pub fn effects(&self) -> impl Iterator<Item = Fx> + '_ {
        self.stages.iter().filter(|s| s.on).map(|s| s.kind)
    }
    pub fn matches(&self, ch: &Channel) -> bool {
        tuning(ch).eq(&self.stages)
    }
    fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        let mut expected = ORDER.into_iter().filter(|&fx| portable(fx));
        ensure!(
            self.stages.len() == expected.clone().count()
                && expected.all(|kind| self.stages.iter().any(|s| s.kind == kind)),
            "Preset has missing or duplicate effects"
        );
        for stage in &self.stages {
            let params = stage.kind.params();
            ensure!(
                stage.values.len() == params.len()
                    && stage
                        .values
                        .iter()
                        .zip(params)
                        .all(|(v, p)| (p.1..=p.2).contains(v)),
                "Invalid {} settings in {}",
                stage.kind.name(),
                self.name
            );
        }
        Ok(())
    }
}

pub static FACTORY: LazyLock<[Preset; 3]> = LazyLock::new(|| {
    use Fx::*;
    [
        Preset::factory(
            "Clear speech",
            "Crisp presence and even speech levels.",
            &[
                (HighPass, &[85.]),
                (Expand, &[-46., 1.7, 130.]),
                (Eq, &[285., -2., 0.9, 3100., 2., 0.9, 7800., 1., 0.8]),
                (DeEss, &[6000., -26., 4.]),
                (Compress, &[-23., 3., 7., 115., 4.]),
                (Limit, &[-2., 85.]),
            ],
        ),
        Preset::factory(
            "Warm voice",
            "More body with gentle compression.",
            &[
                (HighPass, &[70.]),
                (Eq, &[160., 1.5, 0.8, 480., -1.5, 1., 6200., -0.5, 0.8]),
                (DeEss, &[5800., -27., 3.]),
                (Compress, &[-21., 2.5, 12., 160., 3.]),
                (Limit, &[-2., 95.]),
            ],
        ),
        Preset::factory(
            "Busy room",
            "Noise suppression and a soft expander.",
            &[
                (HighPass, &[100.]),
                (Suppression, &[]),
                (Expand, &[-43., 2., 145.]),
                (Compress, &[-22., 3., 9., 130., 3.]),
                (Limit, &[-2., 85.]),
            ],
        ),
    ]
});

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= 32
            && !name.chars().any(char::is_control),
        "Enter a preset name of 1–32 characters."
    );
    Ok(())
}

#[derive(Default)]
pub struct Library {
    path: PathBuf,
    saved: Vec<Preset>,
    last_revision: u64,
    pub problem: Option<String>,
}

impl Library {
    pub(crate) fn open(path: PathBuf) -> Self {
        let mut library = Self {
            path,
            ..Self::default()
        };
        let load = |lib: &mut Self| -> Result<()> {
            let Some(bytes) = read_optional(&lib.path)? else {
                return Ok(());
            };
            let saved: Vec<Preset> = serde_json::from_slice(&bytes)?;
            for preset in saved {
                preset.validate()?;
                ensure!(lib.find(&preset.name).is_none(), "Duplicate preset name");
                lib.saved.push(preset);
            }
            Ok(())
        };
        if let Err(e) = load(&mut library) {
            library.saved.clear();
            library.problem = Some(format!("Cannot read presets.json. {e}"));
        }
        library
    }
    pub fn iter(&self) -> impl Iterator<Item = &Preset> {
        self.saved.iter().chain(FACTORY.iter())
    }
    pub fn find(&self, name: &str) -> Option<&Preset> {
        let key = name.trim().to_lowercase();
        self.iter().find(|p| p.name.to_lowercase() == key)
    }
    pub fn current(&self, ch: &Channel) -> Option<&str> {
        self.iter().find(|p| p.matches(ch)).map(|p| p.name.as_str())
    }
    pub fn alternate(&self, ch: &Channel) -> Option<&str> {
        let before = ch.alternate.as_deref()?;
        Some(
            self.iter()
                .find(|p| p.stages == before)
                .map_or("Previous tuning", |p| p.name.as_str()),
        )
    }
    pub fn save(&mut self, ch: &Channel, name: &str, replace: bool) -> Result<()> {
        let name = name.trim();
        validate_name(name)?;
        let existing = self.find(name);
        ensure!(
            existing.is_none_or(|p| !p.built_in()),
            "Choose a name other than a built-in preset."
        );
        ensure!(
            existing.is_none() || replace,
            "That name is in use. Confirm replacement or choose another name."
        );
        let revision = self.last_revision.wrapping_add(1);
        let next = Preset {
            name: name.into(),
            revision,
            stages: tuning(ch).cloned().collect(),
            description: "",
        };
        next.validate()?;
        let mut saved = self.saved.clone();
        if let Some(old) = existing {
            saved.retain(|p| p.name != old.name);
        }
        saved.insert(0, next);
        self.commit(saved)?;
        self.last_revision = revision;
        Ok(())
    }
    pub fn remove(&mut self, name: &str) -> Result<()> {
        let old = self.find(name).context("Unknown preset")?;
        ensure!(!old.built_in(), "Built-in presets cannot be removed.");
        let mut saved = self.saved.clone();
        saved.retain(|p| p.name != old.name);
        self.commit(saved)
    }
    fn commit(&mut self, saved: Vec<Preset>) -> Result<()> {
        ensure!(
            self.problem.is_none(),
            "Repair presets.json and reopen Faderbird before saving."
        );
        write_atomic(&self.path, &serde_json::to_vec_pretty(&saved)?)?;
        self.saved = saved;
        Ok(())
    }
    pub fn apply(&self, ch: &mut Channel, name: Option<&str>) -> Result<()> {
        let before: Vec<_> = tuning(ch).cloned().collect();
        let next = match name {
            Some(name) => self
                .find(name)
                .context("Unknown preset. Check list_presets.")?
                .stages
                .as_slice(),
            None => ch
                .alternate
                .as_deref()
                .context("Apply a preset before comparing.")?,
        };
        if before == next {
            return Ok(());
        }
        write_portable(&mut ch.stages, next);
        ch.alternate = Some(before.into());
        Ok(())
    }
    pub fn preview(&self, ch: &Channel, name: &str) -> Result<Option<Preview>> {
        let preset = self
            .find(name)
            .context("Unknown preset. Check list_presets.")?;
        if preset.matches(ch) {
            return Ok(None);
        }
        Ok(Some(Preview {
            source_id: ch.source.id.clone(),
            preset: preset.name.clone(),
            stages: preset.stages.clone(),
            baseline: ch.stages.clone(),
        }))
    }
    pub fn preview_valid(&self, ch: &Channel, preview: &Preview) -> bool {
        ch.source.id == preview.source_id
            && ch.stages == preview.baseline
            && self
                .find(&preview.preset)
                .is_some_and(|preset| preset.stages == preview.stages && !preset.matches(ch))
    }
    pub fn overlay_preview(
        &self,
        session: &mut Session,
        selected: usize,
        preview: &Preview,
    ) -> bool {
        let Some(ch) = session.inputs.get_mut(selected) else {
            return false;
        };
        if !self.preview_valid(ch, preview) {
            return false;
        }
        write_portable(&mut ch.stages, &preview.stages);
        true
    }
    pub fn commit_preview(&self, ch: &mut Channel, preview: &Preview) -> Result<bool> {
        if !self.preview_valid(ch, preview) {
            return Ok(false);
        }
        self.apply(ch, Some(&preview.preset))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Device;
    use std::fs;

    #[test]
    fn presets_roundtrip_and_keep_device_controls_out_of_the_library() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.json");
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_none());
        assert!(library.saved.is_empty());
        assert!(!path.exists());
        for preset in FACTORY.iter() {
            preset.validate()?;
        }
        let mut mic = Channel::new(Device::default(), 1);
        mic.stages.swap(0, 4);
        mic.stages[0].values[0] = -38.5;
        mic.plugin = Some("private-path.vst3".into());
        mic.controls.insert(1, 0.45);
        library.save(&mic, "My desk", false)?;
        assert!(library.save(&mic, "my desk", false).is_err());
        assert!(library.save(&mic, "Clear speech", true).is_err());
        let saved = fs::read_to_string(&path)?;
        assert!(!saved.contains("private-path"));
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_none());
        let mut headset = Channel::new(Device::default(), 2);
        headset.stages.swap(1, 7);
        headset.stages[7].on = true;
        headset.stages[15].on = true;
        headset.plugin = Some("local.vst3".into());
        headset.gain = -8.;
        headset.mute = true;
        headset.sends = vec![false, true];
        let original = headset.clone();
        library.apply(&mut headset, Some("my desk"))?;
        assert!(library.find("My desk").unwrap().matches(&headset));
        assert!(headset.stages[0] == mic.stages[0]);
        assert!(
            headset.stages[7] == original.stages[7] && headset.stages[15] == original.stages[15]
        );
        assert_eq!(headset.plugin, original.plugin);
        assert!(headset.controls.is_empty() && headset.mute && headset.gain == -8.);
        assert_eq!(headset.sends, [false, true]);
        library.apply(&mut headset, None)?;
        assert!(headset.stages == original.stages);
        library.apply(&mut headset, None)?;
        assert!(library.find("My desk").unwrap().matches(&headset));
        assert!(mic.alternate.is_none());
        assert!(!serde_json::to_string(&headset)?.contains("alternate"));
        library.remove("my desk")?;
        assert!(Library::open(path).find("My desk").is_none());
        Ok(())
    }

    #[test]
    fn corrupt_or_unreadable_store_blocks_preset_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.json");
        let mic = Channel::new(Device::default(), 1);
        fs::write(&path, b"broken")?;
        let mut broken = Library::open(path.clone());
        assert!(broken.problem.is_some());
        assert!(broken.save(&mic, "Desk", false).is_err());
        assert!(broken.saved.is_empty());
        assert_eq!(fs::read(&path)?, b"broken");

        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        let mut unreadable = Library::open(path.clone());
        assert!(unreadable.problem.is_some());
        assert!(unreadable.save(&mic, "Desk", false).is_err());
        assert!(unreadable.saved.is_empty());
        assert!(path.is_dir());
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn dangling_link_blocks_preset_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.json");
        if !crate::storage::try_dangling_link(&path)? {
            return Ok(());
        }
        let mic = Channel::new(Device::default(), 1);
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_some());
        assert!(library.save(&mic, "Desk", false).is_err());
        assert!(library.saved.is_empty());
        assert_eq!(fs::read_link(&path)?, PathBuf::from("missing.json"));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn stale_pid_file_does_not_block_or_get_removed_by_preset_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.json");
        let stale = dir
            .path()
            .join(format!("presets.{}.tmp", std::process::id()));
        fs::write(&stale, b"keep me")?;
        let mic = Channel::new(Device::default(), 1);
        let mut library = Library::open(path.clone());
        library.save(&mic, "Desk", false)?;
        library.save(&mic, "Desk", true)?;
        assert!(Library::open(path).find("Desk").unwrap().matches(&mic));
        assert_eq!(fs::read(stale)?, b"keep me");
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn failed_rename_preserves_presets_and_cleans_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("presets.json");
        let original = dir.path().join("original.json");
        let mic = Channel::new(Device::default(), 1);
        Library::open(path.clone()).save(&mic, "Desk", false)?;
        let bytes = fs::read(&path)?;
        let mut library = Library::open(path.clone());
        assert!(library.problem.is_none());
        assert_eq!(library.saved.len(), 1);

        fs::rename(&path, &original)?;
        fs::create_dir(&path)?;
        assert!(library.save(&mic, "New", false).is_err());
        assert_eq!(serde_json::to_vec_pretty(&library.saved)?, bytes);
        assert!(path.is_dir());
        assert_eq!(fs::read(original)?, bytes);
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn preview_overlay_keeps_original_device_state_and_ab_until_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut library = Library::open(dir.path().join("presets.json"));
        let mut custom_source = Channel::new(
            Device {
                id: "donor".into(),
                name: "Donor".into(),
            },
            1,
        );
        custom_source
            .stages
            .iter_mut()
            .find(|s| s.kind == Fx::HighPass)
            .unwrap()
            .values[0] = 115.;
        library.save(&custom_source, "Studio", false)?;

        let mut session = Session::default();
        session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        session.add_bus(Device::virtual_mic());
        session.reference = Some(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        let mut ch = Channel::new(
            Device {
                id: "mic-1".into(),
                name: "Microphone (Mic 1)".into(),
            },
            2,
        );
        // Establish an existing A/B alternate before previewing.
        library.apply(&mut ch, Some("Busy room"))?;
        ch.stages.swap(0, 4);
        ch.stages
            .iter_mut()
            .find(|s| s.kind == Fx::Eq)
            .unwrap()
            .values[1] = 4.5;
        let echo_index = ch.stages.iter().position(|s| s.kind == Fx::Echo).unwrap();
        let plugin_index = ch.stages.iter().position(|s| s.kind == Fx::Plugin).unwrap();
        ch.stages[echo_index].on = true;
        ch.stages[plugin_index].on = true;
        ch.plugin = Some("local.vst3".into());
        ch.controls.insert(7, 0.72);
        ch.gain = -6.5;
        ch.pan = 0.25;
        ch.delay = 35.;
        ch.mute = true;
        ch.solo = true;
        ch.sends = vec![false, true];
        ch.send_gain = vec![-3., -8.];
        session.inputs.push(ch);

        let original_session = session.clone();
        let original_alternate = session.inputs[0].alternate.clone();

        // Consecutive previews never mutate the committed session or A/B alternate.
        for name in ["Clear speech", "Warm voice", "Studio"] {
            let preview = library.preview(&session.inputs[0], name)?.unwrap();
            let mut live = session.clone();
            assert!(library.overlay_preview(&mut live, 0, &preview));
            assert!(library.find(name).unwrap().matches(&live.inputs[0]));
            assert!(
                live.inputs[0].stages[echo_index] == original_session.inputs[0].stages[echo_index]
            );
            assert!(
                live.inputs[0].stages[plugin_index]
                    == original_session.inputs[0].stages[plugin_index]
            );
            assert_eq!(live.inputs[0].plugin, original_session.inputs[0].plugin);
            assert_eq!(live.inputs[0].controls, original_session.inputs[0].controls);
            assert_eq!(live.inputs[0].gain, -6.5);
            assert_eq!(live.inputs[0].pan, 0.25);
            assert_eq!(live.inputs[0].delay, 35.);
            assert!(live.inputs[0].mute && live.inputs[0].solo);
            assert_eq!(live.inputs[0].sends, [false, true]);
            assert_eq!(live.inputs[0].send_gain, [-3., -8.]);
            assert_eq!(live.reference, original_session.reference);
            assert!(live.outputs == original_session.outputs);
            assert!(live.inputs[0].alternate == original_alternate);
            assert!(session == original_session);
            assert!(session.inputs[0].alternate == original_alternate);
        }

        // Source identity, concurrent stage edits, and library mutations invalidate preview.
        let studio_preview = library.preview(&session.inputs[0], "Studio")?.unwrap();
        let mut wrong_source = session.clone();
        wrong_source.inputs[0].source.id = "mic-2".into();
        assert!(!library.preview_valid(&wrong_source.inputs[0], &studio_preview));
        assert!(!library.overlay_preview(&mut wrong_source, 0, &studio_preview));
        assert!(!library.commit_preview(&mut wrong_source.inputs[0], &studio_preview)?);

        let mut edited = session.inputs[0].clone();
        edited.stages.swap(2, 3);
        assert!(!library.preview_valid(&edited, &studio_preview));

        library.remove("Studio")?;
        assert!(!library.preview_valid(&session.inputs[0], &studio_preview));

        // Commit preview applies the previewed preset and sets A/B directly to original tuning.
        let warm_preview = library.preview(&session.inputs[0], "Warm voice")?.unwrap();
        assert!(library.commit_preview(&mut session.inputs[0], &warm_preview)?);
        assert!(
            library
                .find("Warm voice")
                .unwrap()
                .matches(&session.inputs[0])
        );
        assert!(
            session.inputs[0].stages[echo_index] == original_session.inputs[0].stages[echo_index]
        );
        assert!(
            session.inputs[0].stages[plugin_index]
                == original_session.inputs[0].stages[plugin_index]
        );
        assert_eq!(session.inputs[0].plugin, original_session.inputs[0].plugin);
        assert_eq!(session.inputs[0].sends, [false, true]);
        library.apply(&mut session.inputs[0], None)?;
        assert!(session.inputs[0].stages == original_session.inputs[0].stages);
        library.apply(&mut session.inputs[0], None)?;
        assert!(
            library
                .find("Warm voice")
                .unwrap()
                .matches(&session.inputs[0])
        );

        Ok(())
    }
}
