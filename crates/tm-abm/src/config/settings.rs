//! Finding config files across an ordered list of folders, and settings
//! inheritance, as `core/configuration/filesystem.py` does it.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result, bail};
use crate::yaml::{self, Mapping, Value};

/// An ordered list of config folders. A file is taken from the first folder
/// that has it (`FileSystem._cascading_input_file_path`, filesystem.py:452).
#[derive(Clone, Debug)]
pub struct ConfigDirs {
    dirs: Vec<PathBuf>,
}

/// A settings file after inheritance: the merged values and the files they
/// came from, in reading order (ActivitySim's `source_file_paths`).
#[derive(Clone, Debug)]
pub struct SettingsFile {
    pub values: Mapping,
    pub source_files: Vec<PathBuf>,
}

impl SettingsFile {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }
}

/// Python truthiness of a YAML value.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::Str(s) => !s.is_empty(),
        Value::Seq(s) => !s.is_empty(),
        Value::Map(m) => !m.is_empty(),
    }
}

/// `backfill_settings` (filesystem.py:701): start from `backfill` and
/// overwrite with `settings`, so keys keep `backfill`'s order and keys only in
/// `settings` follow.
fn backfill(settings: &Mapping, backfill: &Mapping) -> Mapping {
    let mut out = backfill.clone();
    for (k, v) in settings.iter() {
        out.insert(k.clone(), v.clone());
    }
    out
}

impl ConfigDirs {
    /// Folders in search order. Each must exist, and none may repeat
    /// (filesystem.py:47-54, :708-710).
    pub fn new<P: AsRef<Path>>(dirs: &[P]) -> Result<ConfigDirs> {
        let dirs: Vec<PathBuf> = dirs.iter().map(|d| d.as_ref().to_path_buf()).collect();
        if dirs.is_empty() {
            bail!("no config folders given");
        }
        for (i, d) in dirs.iter().enumerate() {
            if !d.is_dir() {
                bail!("config directory {} does not exist", d.display());
            }
            if dirs[..i].contains(d) {
                bail!(
                    "repeating file names not allowed in config_dir list: {}",
                    d.display()
                );
            }
        }
        Ok(ConfigDirs { dirs })
    }

    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// The first folder's copy of `file_name`, if any.
    pub fn find(&self, file_name: &str) -> Option<PathBuf> {
        self.dirs
            .iter()
            .map(|d| d.join(file_name))
            .find(|p| p.is_file())
    }

    /// Like [`ConfigDirs::find`], failing with the folders searched.
    pub fn require(&self, file_name: &str) -> Result<PathBuf> {
        self.find(file_name).ok_or_else(|| {
            let dirs: Vec<String> = self.dirs.iter().map(|d| d.display().to_string()).collect();
            Error::new(format!("file '{file_name}' not in {dirs:?}"))
        })
    }

    /// `FileSystem.read_settings_file` (filesystem.py:654) without a validator:
    /// read `file_name` (".yaml" added if missing) from the first folder that
    /// has it, and keep reading later folders while the file just read sets
    /// `inherit_settings: true`. Values from earlier folders win. A string
    /// `inherit_settings` switches the chain to that file; `include_settings`
    /// reads another file in place of this one.
    pub fn read_settings_file(&self, file_name: &str, mandatory: bool) -> Result<SettingsFile> {
        let (mut values, sources) =
            self.read_settings_inner(file_name, mandatory, &[], &self.dirs)?;
        values.remove("source_file_paths");
        values.remove("inherit_settings");
        values.remove("include_settings");
        Ok(SettingsFile {
            values,
            source_files: sources,
        })
    }

    fn read_settings_inner(
        &self,
        file_name: &str,
        mandatory: bool,
        include_stack: &[PathBuf],
        dir_list: &[PathBuf],
    ) -> Result<(Mapping, Vec<PathBuf>)> {
        if file_name.split_whitespace().count() > 1 {
            bail!(
                "settings file name '{file_name}' carries suffix arguments (-s/-r), which are not supported"
            );
        }
        let file_name = if file_name.to_lowercase().ends_with(".yaml") {
            file_name.to_string()
        } else {
            format!("{file_name}.yaml")
        };
        let mut settings = Mapping::new();
        let mut sources: Vec<PathBuf> = include_stack.to_vec();
        for dir in dir_list {
            let path = dir.join(&file_name);
            if !path.exists() {
                continue;
            }
            if sources.contains(&path) {
                bail!(
                    "read_settings_file - recursion in reading '{}' after loading: {:?}",
                    path.display(),
                    sources
                );
            }
            let mut s = match yaml::load_file(&path)? {
                Value::Null => Mapping::new(),
                Value::Map(m) => m,
                other => bail!(
                    "{}: settings file is a {}, not a mapping",
                    path.display(),
                    other.type_name()
                ),
            };
            settings = backfill(&settings, &s);
            sources.push(path.clone());

            if let Some(include) = s.get("include_settings").filter(|v| truthy(v)).cloned() {
                if s.len() > 1 {
                    bail!(
                        "{}: 'include_settings' must appear alone in settings file.",
                        path.display()
                    );
                }
                let Some(include_name) = include.as_str() else {
                    bail!("{}: include_settings must name a file", path.display());
                };
                let (inc, inc_sources) =
                    self.read_settings_inner(include_name, true, &sources, &self.dirs)?;
                sources = inc_sources;
                s = inc;
                settings = backfill(&settings, &s);
            }

            let inherit = s
                .get("inherit_settings")
                .cloned()
                .unwrap_or(Value::Bool(false));
            if !truthy(&inherit) {
                break;
            }
            if let Value::Str(inherit_name) = inherit {
                let target = dir.join(&inherit_name);
                if sources.contains(&target) {
                    bail!("circular inheritance of {inherit_name}: {sources:?}");
                }
                let (inh, inh_sources) =
                    self.read_settings_inner(&inherit_name, true, &sources, dir_list)?;
                sources = inh_sources;
                settings = backfill(&settings, &inh);
                break;
            }
        }
        if !sources.is_empty() {
            settings.insert(Value::Str("source_file_paths".into()), Value::Null);
        }
        if mandatory && settings.is_empty() {
            let dirs: Vec<String> = dir_list.iter().map(|d| d.display().to_string()).collect();
            bail!("settings file '{file_name}' not found in {dirs:?}");
        }
        settings.remove("inherit_settings");
        settings.remove("include_settings");
        Ok((settings, sources))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tm-abm-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (f, text) in files {
            std::fs::write(d.join(f), text).unwrap();
        }
        d
    }

    #[test]
    fn inheritance_backfills_and_orders_keys_like_activitysim() {
        let a = dir(
            "a",
            &[(
                "settings.yaml",
                "inherit_settings: true\nb: override\nz: only_a\n",
            )],
        );
        let b = dir("b", &[("settings.yaml", "a: 1\nb: base\nc: 3\n")]);
        let dirs = ConfigDirs::new(&[&a, &b]).unwrap();
        let s = dirs.read_settings_file("settings", true).unwrap();
        let keys: Vec<_> = s
            .values
            .keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        assert_eq!(keys, ["a", "b", "c", "z"]);
        assert_eq!(s.get("b").unwrap().as_str(), Some("override"));
        assert_eq!(s.source_files.len(), 2);
    }

    #[test]
    fn without_inherit_the_first_file_wins_alone() {
        let a = dir("c", &[("m.yaml", "x: 1\n")]);
        let b = dir("d", &[("m.yaml", "x: 2\ny: 2\n")]);
        let dirs = ConfigDirs::new(&[&a, &b]).unwrap();
        let s = dirs.read_settings_file("m.yaml", false).unwrap();
        assert_eq!(s.values.len(), 1);
        assert!(dirs.read_settings_file("missing", true).is_err());
        assert!(
            dirs.read_settings_file("missing", false)
                .unwrap()
                .values
                .is_empty()
        );
    }

    #[test]
    fn include_settings_reads_the_named_file() {
        let a = dir(
            "e",
            &[
                ("m.yaml", "include_settings: other.yaml\n"),
                ("other.yaml", "k: v\n"),
            ],
        );
        let dirs = ConfigDirs::new(&[&a]).unwrap();
        let s = dirs.read_settings_file("m", true).unwrap();
        assert_eq!(s.get("k").unwrap().as_str(), Some("v"));
        assert_eq!(s.source_files.len(), 2);
    }
}
