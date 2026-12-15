//! Trip matrices as `write_trip_matrices` builds them, and their on-disk
//! form.
//!
//! ActivitySim writes one OMX (HDF5) file per `MATRICES` entry. This engine
//! keeps the same grouping in memory ([`TripMatrices`], one [`MatrixFile`]
//! per entry) and writes each group as two plain files, so traffic
//! assignment and other tools can read them without an HDF5 library:
//!
//! - `<stem>.json`, the manifest: format name and version, the source file
//!   name from the settings, the zone mapping (its name and the zone ID of
//!   each row and column), the shape, and each matrix's name and byte offset
//!   in the data file;
//! - `<stem>.f64`, the data: every matrix in manifest order, each as
//!   `zones x zones` little-endian float64 values, row-major (origins are
//!   rows, destinations columns).
//!
//! `<stem>` is the configured file name without its extension
//! (`trips_ea.omx` gives `trips_ea.json` and `trips_ea.f64`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, bail};

/// The format name written in every manifest.
pub const FORMAT: &str = "tm-trip-matrices";
/// The manifest version this code writes and reads.
pub const VERSION: u32 = 1;

/// One group of matrices (one OMX file upstream).
#[derive(Clone, Debug, PartialEq)]
pub struct MatrixFile {
    /// The file name in the settings (`trips_ea.omx`).
    pub file_name: String,
    /// The name of the zone mapping (`zone_id`, or `ZONE` when the zone
    /// index is unnamed, `abm/models/trip_matrices.py:453`).
    pub mapping_name: String,
    /// The zone ID of each row and column, in matrix order.
    pub zones: Vec<i64>,
    /// Matrix names and values (`zones x zones`, row-major), in the order
    /// the settings first name them.
    pub matrices: Vec<(String, Vec<f64>)>,
}

impl MatrixFile {
    pub fn n_zones(&self) -> usize {
        self.zones.len()
    }

    /// A matrix by name.
    pub fn matrix(&self, name: &str) -> Option<&[f64]> {
        self.matrices
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_slice())
    }

    /// The file stem the matrices are written under.
    pub fn stem(&self) -> String {
        Path::new(&self.file_name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.file_name.clone())
    }
}

/// Every matrix group `write_trip_matrices` built, in settings order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TripMatrices {
    pub files: Vec<MatrixFile>,
}

impl TripMatrices {
    /// A group by its configured file name.
    pub fn file(&self, file_name: &str) -> Option<&MatrixFile> {
        self.files.iter().find(|f| f.file_name == file_name)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct ManifestMatrix {
    name: String,
    offset_bytes: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct ManifestMapping {
    name: String,
    zones: Vec<i64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Manifest {
    format: String,
    version: u32,
    source_file_name: String,
    data_file: String,
    dtype: String,
    byte_order: String,
    layout: String,
    shape: [usize; 2],
    mapping: ManifestMapping,
    matrices: Vec<ManifestMatrix>,
}

/// Write one group into `dir` as `<stem>.json` and `<stem>.f64`. Returns
/// the two paths.
pub fn write_matrix_file(dir: &Path, m: &MatrixFile) -> Result<(PathBuf, PathBuf)> {
    let n = m.n_zones();
    let stem = m.stem();
    let data_name = format!("{stem}.f64");
    let mut data: Vec<u8> = Vec::with_capacity(m.matrices.len() * n * n * 8);
    let mut entries = Vec::with_capacity(m.matrices.len());
    for (name, values) in &m.matrices {
        if values.len() != n * n {
            bail!(
                "matrix {name} of {} has {} values for {n} zones",
                m.file_name,
                values.len()
            );
        }
        entries.push(ManifestMatrix {
            name: name.clone(),
            offset_bytes: data.len() as u64,
        });
        for v in values {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    let manifest = Manifest {
        format: FORMAT.to_string(),
        version: VERSION,
        source_file_name: m.file_name.clone(),
        data_file: data_name.clone(),
        dtype: "float64".to_string(),
        byte_order: "little".to_string(),
        layout: "row-major; rows are origins, columns destinations, both in mapping order"
            .to_string(),
        shape: [n, n],
        mapping: ManifestMapping {
            name: m.mapping_name.clone(),
            zones: m.zones.clone(),
        },
        matrices: entries,
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| Error::new(format!("cannot create {}: {e}", dir.display())))?;
    let json_path = dir.join(format!("{stem}.json"));
    let data_path = dir.join(&data_name);
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|e| Error::new(format!("cannot encode manifest: {e}")))?;
    std::fs::write(&json_path, text)
        .map_err(|e| Error::new(format!("cannot write: {e}")).in_file(&json_path))?;
    std::fs::write(&data_path, data)
        .map_err(|e| Error::new(format!("cannot write: {e}")).in_file(&data_path))?;
    Ok((json_path, data_path))
}

/// Write every group into `dir`.
pub fn write_trip_matrices(dir: &Path, m: &TripMatrices) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for f in &m.files {
        let (a, b) = write_matrix_file(dir, f)?;
        out.push(a);
        out.push(b);
    }
    Ok(out)
}

/// Read one group back from its manifest (`<stem>.json`).
pub fn read_matrix_file(manifest_path: &Path) -> Result<MatrixFile> {
    let text = crate::error::read_text(manifest_path)?;
    let manifest: Manifest = serde_json::from_str(&text).map_err(|e| {
        Error::new(format!("not a trip matrix manifest: {e}")).in_file(manifest_path)
    })?;
    if manifest.format != FORMAT || manifest.version != VERSION {
        bail!(
            "{}: format {} version {}, expected {FORMAT} version {VERSION}",
            manifest_path.display(),
            manifest.format,
            manifest.version
        );
    }
    if manifest.dtype != "float64" || manifest.byte_order != "little" {
        bail!("{}: unsupported data type", manifest_path.display());
    }
    let n = manifest.mapping.zones.len();
    if manifest.shape != [n, n] {
        bail!(
            "{}: shape does not match the zone mapping",
            manifest_path.display()
        );
    }
    let data_path = manifest_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&manifest.data_file);
    let data = std::fs::read(&data_path)
        .map_err(|e| Error::new(format!("cannot read: {e}")).in_file(&data_path))?;
    let mut matrices = Vec::with_capacity(manifest.matrices.len());
    for entry in &manifest.matrices {
        let start = entry.offset_bytes as usize;
        let end = start + n * n * 8;
        if end > data.len() {
            bail!(
                "{}: matrix {} runs past the end",
                data_path.display(),
                entry.name
            );
        }
        let values: Vec<f64> = data[start..end]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| f64::from_le_bytes(*c))
            .collect();
        matrices.push((entry.name.clone(), values));
    }
    Ok(MatrixFile {
        file_name: manifest.source_file_name,
        mapping_name: manifest.mapping.name,
        zones: manifest.mapping.zones,
        matrices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_round_trip() {
        let m = MatrixFile {
            file_name: "trips_am.omx".into(),
            mapping_name: "zone_id".into(),
            zones: vec![1, 2],
            matrices: vec![
                ("A".into(), vec![0.0, 1.5, -2.0, 1e-300]),
                ("B".into(), vec![3.0, 0.1, 0.2, f64::MAX]),
            ],
        };
        let dir = std::env::temp_dir().join(format!("tm-abm-matrices-{}", std::process::id()));
        let (json, data) = write_matrix_file(&dir, &m).unwrap();
        assert!(json.ends_with("trips_am.json"));
        assert_eq!(std::fs::metadata(&data).unwrap().len(), 2 * 4 * 8);
        let back = read_matrix_file(&json).unwrap();
        assert_eq!(back, m);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
