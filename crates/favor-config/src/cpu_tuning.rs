//! What a person set for the processor: the lowest and the highest frequency of each part, turbo,
//! and who decides how eagerly the cores speed up; the speed of the memory beside it. One set for the computer, kept by the root
//! service `favor-power --service` (`system/cpu-tuning.toml`); programs ask the service and never
//! write the file.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The limits of the cores that share one clock, in kHz; `None`: as the processor itself has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuLimit {
    /// The first of these cores, by the number the kernel gives it.
    pub cpu: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// How a handheld runs, as its maker's own system calls it for games; above the power mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MakerMode {
    Saver,
    Balance,
    Strong,
    /// The highest frequencies all the time, also at rest.
    Full,
}

/// Who gets the warmth where the processor and the graphics share one chip. The other one takes what
/// is left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Graphics,
    Processor,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuTuningConfig {
    /// The processor this was set for: numbers of one mean nothing to another.
    pub processor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turbo: Option<bool>,
    /// `None`: the power mode decides. The same for the energy preference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub governor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preference: Option<String>,
    /// `None`: as the power mode decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maker: Option<MakerMode>,
    /// `None`: as the system finds best.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// The speed the memory is held at, in kB/s; `None`: the kernel chooses by the load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<u32>,
    pub limits: Vec<CpuLimit>,
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system").join("cpu-tuning.toml")
}

impl CpuTuningConfig {
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    /// Nothing is set: the processor and the power mode decide everything.
    pub fn is_free(&self) -> bool {
        self.turbo.is_none() && self.governor.is_none() && self.preference.is_none() && self.maker.is_none() && self.priority.is_none() && self.memory.is_none() && self.limits.is_empty()
    }

    pub fn limit(&self, cpu: u32) -> Option<&CpuLimit> {
        self.limits.iter().find(|l| l.cpu == cpu)
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let p = path(root);
        if self.is_free() {
            return match fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = p.with_extension("toml.tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::rename(tmp, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_and_gone_when_nothing_is_set() {
        let t = tempfile::tempdir().unwrap();
        assert!(CpuTuningConfig::load(t.path()).is_free());
        let c = CpuTuningConfig {
            processor: "A processor".into(),
            turbo: Some(false),
            memory: Some(8_368_000),
            limits: vec![CpuLimit { cpu: 0, min: None, max: Some(3_000_000) }, CpuLimit { cpu: 4, min: Some(800_000), max: None }],
            ..Default::default()
        };
        c.save(t.path()).unwrap();
        let read = CpuTuningConfig::load(t.path());
        assert_eq!(read, c);
        assert_eq!(read.limit(4).unwrap().min, Some(800_000));
        CpuTuningConfig { processor: "A processor".into(), ..Default::default() }.save(t.path()).unwrap();
        assert!(!path(t.path()).exists());
        // Broken by hand: nothing is forced on the processor.
        fs::write(path(t.path()), "limits = 5").unwrap();
        assert!(CpuTuningConfig::load(t.path()).is_free());
    }
}
