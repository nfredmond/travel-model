//! The on-disk cache. The caller supplies the root directory. Files live at
//! `<root>/<dataset id>/<vintage>/<file name>`, each with a
//! `<file name>.prov.json` sidecar holding its provenance record. Directory
//! listings and index files live under `<root>/_index/`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};
use crate::provenance::ProvenanceRecord;

/// Whether the session may use the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    Online,
    /// Use only the cache and report exactly what is missing.
    Offline,
}

/// The cache directory.
#[derive(Clone, Debug)]
pub struct Cache {
    root: PathBuf,
}

/// Metadata kept beside a cached index file (directory listing, version file).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct IndexMeta {
    pub url: String,
    pub retrieved_utc: String,
    pub retrieved_unix: i64,
    /// Legacy indexes have no digest. Check their syntax before reuse.
    #[serde(default)]
    pub sha256: Option<String>,
}

fn check_component(c: &str) -> Result<()> {
    let ok = !c.is_empty()
        && c != "."
        && c != ".."
        && c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if ok {
        Ok(())
    } else {
        Err(DataError::Invalid(format!(
            "cache path part {c:?} may contain only letters, digits, '.', '-', and '_'"
        )))
    }
}

impl Cache {
    /// Opens (and creates) a cache at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|e| DataError::io(&root, &e))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where a dataset file lives.
    pub fn path_for(&self, dataset_id: &str, vintage: &str, file_name: &str) -> Result<PathBuf> {
        check_component(dataset_id)?;
        check_component(vintage)?;
        check_component(file_name)?;
        Ok(self.root.join(dataset_id).join(vintage).join(file_name))
    }

    /// A path relative to the root, with forward slashes, for the ledger.
    pub fn relative(&self, p: &Path) -> String {
        let rel = p.strip_prefix(&self.root).unwrap_or(p);
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The sidecar path for a cached file.
    pub fn sidecar_path(p: &Path) -> PathBuf {
        let mut name = p.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        name.push(".prov.json");
        p.with_file_name(name)
    }

    /// The provenance record saved beside a cached file, if any.
    pub fn load_sidecar(p: &Path) -> Option<ProvenanceRecord> {
        let text = std::fs::read_to_string(Self::sidecar_path(p)).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub(crate) fn save_sidecar(p: &Path, rec: &ProvenanceRecord) -> Result<()> {
        let json = serde_json::to_string_pretty(rec).expect("record serializes");
        write_atomic(&Self::sidecar_path(p), json.as_bytes())
    }

    /// Where an index file (listing or version file) for a URL is kept. The
    /// name is the URL with every character outside `[A-Za-z0-9.-]` replaced.
    /// Index URLs never carry an API key.
    pub(crate) fn index_path(&self, url: &str) -> PathBuf {
        let stripped = url
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        let mut name: String = stripped
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if name.len() > 180 {
            let h = crate::sha256::sha256_hex(url.as_bytes());
            name.truncate(150);
            name.push('_');
            name.push_str(&h[..16]);
        }
        self.root.join("_index").join(name)
    }

    pub(crate) fn index_meta_path(p: &Path) -> PathBuf {
        let mut name = p.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        name.push(".meta.json");
        p.with_file_name(name)
    }
}

/// Writes a file through a temporary name and a rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| DataError::io(dir, &e))?;
    }
    // Independent download lanes can refresh the same listing concurrently.
    // Each writer must finish and sync its own temporary file before publish.
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut name = crate::fetch::part_path(path).into_os_string();
    name.push(format!(".{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    let tmp = PathBuf::from(name);
    let mut file = std::fs::File::create_new(&tmp).map_err(|e| DataError::io(&tmp, &e))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            DataError::io(path, &e)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_validation() {
        let dir = std::env::temp_dir().join(format!("tm-data-cache-{}", std::process::id()));
        let c = Cache::new(&dir).unwrap();
        let p = c
            .path_for(
                "lodes8-wac-vt-S000-JT00",
                "2024",
                "vt_wac_S000_JT00_2024.csv.gz",
            )
            .unwrap();
        assert_eq!(
            c.relative(&p),
            "lodes8-wac-vt-S000-JT00/2024/vt_wac_S000_JT00_2024.csv.gz"
        );
        assert!(c.path_for("..", "2024", "x").is_err());
        assert!(c.path_for("a/b", "2024", "x").is_err());
        assert!(c.path_for("a", "2024", "x?key=1").is_err());
        assert!(
            Cache::sidecar_path(&p)
                .to_string_lossy()
                .ends_with(".csv.gz.prov.json")
        );
        let ip = c.index_path("https://lehd.ces.census.gov/data/lodes/LODES8/vt/wac/");
        assert_eq!(
            ip.file_name().unwrap().to_string_lossy(),
            "lehd.ces.census.gov_data_lodes_LODES8_vt_wac_"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
