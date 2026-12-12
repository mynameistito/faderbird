//! Portable voice tuning. Device-dependent effects stay in their original slots.
use crate::model::{Channel, Fx, ORDER, Session, Stage};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf, sync::LazyLock};

fn portable(kind: Fx) -> bool {
    !matches!(kind, Fx::Echo | Fx::Plugin)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    stages: Vec<Stage>,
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
        ch.stages
            .iter()
            .filter(|s| portable(s.kind))
            .eq(&self.stages)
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

pub struct Library {
    path: PathBuf,
    saved: Vec<Preset>,
    pub problem: Option<String>,
}

impl Default for Library {
    fn default() -> Self {
        Self::open(Session::path().with_file_name("presets.json"))
    }
}

impl Library {
    fn open(path: PathBuf) -> Self {
        let mut library = Self {
            path,
            saved: vec![],
            problem: None,
        };
        let load = |lib: &mut Self| -> Result<()> {
            if !lib.path.try_exists()? {
                return Ok(());
            }
            let saved: Vec<Preset> = serde_json::from_slice(&fs::read(&lib.path)?)?;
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
        let next = Preset {
            name: name.into(),
            stages: ch
                .stages
                .iter()
                .filter(|s| portable(s.kind))
                .cloned()
                .collect(),
            description: "",
        };
        next.validate()?;
        let mut saved = self.saved.clone();
        if let Some(old) = existing {
            saved.retain(|p| p.name != old.name);
        }
        saved.insert(0, next);
        self.commit(saved)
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
            "Repair presets.json and reopen VoxArc before saving."
        );
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        fs::create_dir_all(self.path.parent().context("Invalid preset path")?)?;
        let mut file = fs::File::create_new(&tmp)?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec_pretty(&saved)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &self.path)?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        self.saved = saved;
        Ok(())
    }
    pub fn apply(&self, ch: &mut Channel, name: Option<&str>) -> Result<()> {
        let before: Vec<_> = ch
            .stages
            .iter()
            .filter(|s| portable(s.kind))
            .cloned()
            .collect();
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
        for (slot, stage) in ch.stages.iter_mut().filter(|s| portable(s.kind)).zip(next) {
            slot.clone_from(stage);
        }
        ch.alternate = Some(before.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dsp::{Chain, SILENCE, peak},
        model::Device,
    };

    #[test]
    fn presets_roundtrip_and_keep_device_controls_out_of_the_library() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "voxarc-presets-{:016x}.json",
            getrandom::u64().unwrap()
        ));
        let mut library = Library::open(path.clone());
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
        assert!(Library::open(path.clone()).find("My desk").is_none());
        fs::write(&path, b"broken")?;
        let mut broken = Library::open(path.clone());
        assert!(broken.problem.is_some() && broken.save(&mic, "Desk", false).is_err());
        assert_eq!(fs::read(&path)?, b"broken");
        fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn built_in_sounds_work_on_an_existing_dsp_chain() -> Result<()> {
        let mut ch = Channel::new(Device::default(), 1);
        let mut dsp = Chain::new(&ch)?;
        let library = Library {
            path: PathBuf::new(),
            saved: vec![],
            problem: None,
        };
        for preset in FACTORY.iter() {
            preset.validate()?;
            library.apply(&mut ch, Some(&preset.name))?;
            let mut signal = 0_f32;
            for step in 0..80 {
                let mut block = std::array::from_fn(|i| {
                    let time = (i + step * crate::dsp::N) as f32 / 48000.;
                    [(time * std::f32::consts::TAU * 200.).sin() * 0.22; 2]
                });
                dsp.run(&ch, &mut block, &SILENCE)?;
                assert!(block.iter().flatten().all(|v| v.is_finite()));
                signal = signal.max(peak(&block));
            }
            assert!(
                (0.001..=0.80).contains(&signal),
                "{} peak {signal}",
                preset.name
            );
        }
        Ok(())
    }
}
