//! Model packs: a donor model's unmodified config folder plus a manifest that
//! records where it came from and how far its results can be trusted.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, Result};

/// The manifest file name inside a pack folder.
pub const MANIFEST_FILE: &str = "pack.json";

/// `pack.json`. Facts not established by a source are written as
/// `[VERIFY: ...]` placeholders, never guessed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackManifest {
    pub name: String,
    pub title: String,
    pub status: String,
    pub source: PackSource,
    pub license: PackLicense,
    pub coefficients_origin: String,
    pub estimation_survey: String,
    pub region: String,
    pub dollar_year: serde_json::Value,
    pub zone_system: ZoneSystem,
    pub time_periods: Vec<TimePeriodNote>,
    pub known_limits: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    /// Config folders a run may add in front of `configs/`, each off unless
    /// the run turns it on.
    #[serde(default)]
    pub options: Vec<PackOption>,
}

/// An optional config folder inside the pack, searched before `configs/`
/// when a run turns it on (`activitysim run -c option -c configs`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackOption {
    pub name: String,
    pub title: String,
    /// Folder relative to the pack root.
    pub path: String,
    /// Whether a run uses the option when it says nothing about it.
    pub default_on: bool,
    /// Model steps the option adds to the pack's model list.
    pub adds_steps: Vec<String>,
    pub source: PackSource,
    pub license: PackLicense,
    /// Where each config file came from and how it differs from upstream.
    pub files: Vec<PackOptionFile>,
    /// Folders searched before this option's own when other options are on
    /// too, holding the files that both options change.
    #[serde(default)]
    pub combined: Vec<PackOptionCombination>,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// A config folder of a [`PackOption`] for use with other options: the
/// files two options both change, merged. It is searched before every
/// option folder when this option and all of `with` are on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackOptionCombination {
    /// The other options that must be on.
    pub with: Vec<String>,
    /// Folder relative to the pack root.
    pub path: String,
    /// Where each config file came from and how it differs from upstream.
    pub files: Vec<PackOptionFile>,
}

/// One config file of a [`PackOption`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackOptionFile {
    pub file: String,
    /// Path in the source repository at `source.commit`, or `None` for a
    /// file written for the option.
    pub upstream: Option<String>,
    /// `"none"` for a byte-for-byte copy; otherwise what changed.
    pub change: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackSource {
    pub repository: String,
    pub tag: String,
    pub commit: String,
    pub path: String,
    pub excluded: Vec<String>,
    pub modified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackLicense {
    pub spdx: String,
    pub holder: String,
    pub file: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ZoneSystem {
    pub id: i64,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimePeriodNote {
    pub label: String,
    pub bins: Vec<String>,
}

/// A model pack on disk.
#[derive(Clone, Debug)]
pub struct Pack {
    root: PathBuf,
    pub manifest: PackManifest,
}

impl Pack {
    /// Open a pack folder and read its manifest.
    pub fn open(root: impl AsRef<Path>) -> Result<Pack> {
        let root = root.as_ref().to_path_buf();
        let path = root.join(MANIFEST_FILE);
        let text = crate::error::read_text(&path)?;
        let manifest: PackManifest = serde_json::from_str(&text)
            .map_err(|e| Error::new(format!("bad manifest: {e}")).in_file(&path))?;
        Ok(Pack { root, manifest })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The pack's config folder.
    pub fn configs_dir(&self) -> PathBuf {
        self.root.join("configs")
    }

    /// The pack's configuration alone.
    pub fn config(&self) -> Result<Config> {
        Config::open(&[self.configs_dir()])
    }

    /// The pack's configuration under one or more override folders, searched
    /// first, as `activitysim run -c override -c configs` does.
    pub fn config_with_overrides<P: AsRef<Path>>(&self, overrides: &[P]) -> Result<Config> {
        let mut dirs: Vec<PathBuf> = overrides.iter().map(|p| p.as_ref().to_path_buf()).collect();
        dirs.push(self.configs_dir());
        Config::open(&dirs)
    }

    /// An option by name.
    pub fn option(&self, name: &str) -> Option<&PackOption> {
        self.manifest.options.iter().find(|o| o.name == name)
    }

    /// The config folder of an option, to pass to
    /// [`Pack::config_with_overrides`] after the run's own override folder.
    pub fn option_dir(&self, name: &str) -> Result<PathBuf> {
        let option = self.option(name).ok_or_else(|| {
            Error::new(format!(
                "pack {} has no option '{name}'",
                self.manifest.name
            ))
        })?;
        let dir = self.root.join(&option.path);
        if !dir.is_dir() {
            return Err(Error::new(format!(
                "option '{name}' folder {} is missing",
                dir.display()
            )));
        }
        Ok(dir)
    }

    /// The config folders of a set of options, in search order, to pass to
    /// [`Pack::config_with_overrides`] after the run's own override folder.
    ///
    /// Combined folders (see [`PackOptionCombination`]) whose options are
    /// all on come first, then each option's folder in the order given.
    /// Two options that both change a config file need a combined folder
    /// that has it; otherwise the first folder's copy would silently drop
    /// the other option's change, so this returns an error.
    pub fn option_dirs(&self, names: &[&str]) -> Result<Vec<PathBuf>> {
        for (i, n) in names.iter().enumerate() {
            if names[..i].contains(n) {
                return Err(Error::new(format!("option '{n}' is named twice")));
            }
        }
        let options: Vec<&PackOption> = names
            .iter()
            .map(|n| {
                self.option(n).ok_or_else(|| {
                    Error::new(format!("pack {} has no option '{n}'", self.manifest.name))
                })
            })
            .collect::<Result<_>>()?;
        let mut combined: Vec<&PackOptionCombination> = Vec::new();
        for o in &options {
            for c in &o.combined {
                if c.with.iter().all(|w| names.contains(&w.as_str())) {
                    combined.push(c);
                }
            }
        }
        for (i, a) in options.iter().enumerate() {
            for b in &options[i + 1..] {
                for f in &a.files {
                    if !b.files.iter().any(|g| g.file == f.file) {
                        continue;
                    }
                    let covered = combined
                        .iter()
                        .any(|c| c.files.iter().any(|g| g.file == f.file));
                    if !covered {
                        return Err(Error::new(format!(
                            "options '{}' and '{}' both change {}, and the pack has no combined folder for them",
                            a.name, b.name, f.file
                        )));
                    }
                }
            }
        }
        let mut dirs = Vec::new();
        for path in combined
            .iter()
            .map(|c| c.path.as_str())
            .chain(options.iter().map(|o| o.path.as_str()))
        {
            let dir = self.root.join(path);
            if !dir.is_dir() {
                return Err(Error::new(format!(
                    "option folder {} is missing",
                    dir.display()
                )));
            }
            dirs.push(dir);
        }
        Ok(dirs)
    }

    /// The label every result from this pack must carry.
    pub fn results_label(&self) -> String {
        format!("{}: {}", self.manifest.title, self.manifest.status)
    }
}
