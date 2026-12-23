//! A later comparison belongs to the original study but must not replace
//! anything it recorded. Recheck the evidence before publishing the export.

use super::{
    CHECK_FILE, CheckOptions, Digest, RealityCheck, Result, RunError, RunNotice, write_check_file,
    write_json,
};
use crate::context::{check_member, folder_digest, read_json};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// Fixed names only. Check parent directories as well as files, including
/// optional state that could otherwise be added after the run finished.
pub(crate) fn observation_inputs(root: &Path) -> Result<Value> {
    let mut records = serde_json::Map::new();
    for name in [
        "work",
        "work/state",
        "work/feedback",
        "work/state/zones.json",
        "work/state/network.json",
        "work/state/fetch.json",
        "work/state/external.json",
        "work/feedback/state.json",
        "work/resume.json",
    ] {
        let path = root.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(RunError::io(&path, e)),
        };
        check_member(root, &path, &meta)?;
        if meta.is_file() != name.ends_with(".json") {
            return Err(RunError::Usage(format!("Unexpected file type for {name}.")));
        }
        if meta.is_file() {
            let (sha, size) =
                tm_data::sha256::sha256_file(&path).map_err(|e| RunError::io(&path, e))?;
            records.insert(name.into(), json!({"sha256":sha, "bytes":size}));
        }
    }
    Ok(Value::Object(records))
}

#[derive(PartialEq)]
pub(super) struct Evidence {
    pub results: String,
    pub verified_work: bool,
    manifest: String,
    work: Value,
    pack: String,
    original_build: Value,
    status: String,
}

impl Evidence {
    pub fn read(opts: &CheckOptions, legacy: bool) -> Result<Self> {
        let root = &opts.run_dir;
        let (run, saved, manifest) = crate::outputs::verify_manifest(root, legacy)?;
        let work = observation_inputs(root)?;
        let verified_work = match saved.get("observation_inputs") {
            Some(files) if files == &work => true,
            Some(files) => {
                let path = files.as_object().into_iter().flat_map(|m| m.keys())
                    .chain(work.as_object().unwrap().keys())
                    .find(|&name| files.get(name) != work.get(name));
                return Err(RunError::Usage(format!(
                    "Cannot repeat the comparison. {} differs from the original observation inputs.",
                    path.map_or("The saved work", String::as_str)
                )));
            }
            None if legacy && opts.cache_dir.is_some() => false,
            None => return Err(RunError::Usage(
                "This earlier run has no checksums for the working files. To export a comparison labeled unverified, supply --allow-unverified-work and --cache FOLDER. The original study stays unchanged.".into(),
            )),
        };
        let record: Value = read_json(&root.join("run.json"))?;
        let pack = folder_digest(&opts.pack_dir)?;
        if record["model_pack"]["sha256_of_files"].as_str() != Some(pack.as_str()) {
            return Err(RunError::Usage(
                "Use --pack to select the exact model pack recorded by this study.".into(),
            ));
        }
        Ok(Self {
            results: run.results_sha256,
            manifest,
            work,
            verified_work,
            pack,
            original_build: record["build"].clone(),
            status: record["model_status"].as_str().unwrap().to_owned(),
        })
    }

    pub fn publish(
        &self,
        root: &Path,
        rc: &RealityCheck,
        digest: &Digest,
        notices: &[RunNotice],
        ledger: &tm_data::Ledger,
    ) -> Result<PathBuf> {
        // Never write through an existing file, partial file or redirected folder.
        let parent = root.join("exports");
        match fs::create_dir(&parent) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(&parent).map_err(|e| RunError::io(&parent, e))?;
                check_member(root, &parent, &meta)?;
                if !meta.is_dir() {
                    return Err(RunError::Usage(
                        "The study's exports path is not a folder.".into(),
                    ));
                }
            }
            Err(e) => return Err(RunError::io(&parent, e)),
        }
        let now = tm_data::utc::now_rfc3339();
        let stamp = now.replace(':', "");
        let name = format!("check-{stamp}-{}", std::process::id());
        for index in 1..=1000 {
            let out = parent.join(format!("{name}-{index}"));
            if out.try_exists().map_err(|e| RunError::io(&out, e))? {
                continue;
            }
            let pending = parent.join(format!("{name}-{index}.partial"));
            match fs::create_dir(&pending) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(RunError::io(&pending, e)),
            }
            write_check_file(&pending, rc)?;
            write_json(&pending.join("digest.json"), digest)?;
            write_json(
                &pending.join("notices.json"),
                &crate::outputs::notices_json(notices, &self.status),
            )?;
            let mut sources = crate::outputs::provenance_json(ledger, &self.status);
            sources["about"] = json!(
                "Public data read for this comparison only. See the original study for model inputs."
            );
            write_json(&pending.join("observations.json"), &sources)?;
            let mut files = Vec::new();
            for name in [
                CHECK_FILE,
                "digest.json",
                "notices.json",
                "observations.json",
            ] {
                let path = pending.join(name);
                let (sha, size) =
                    tm_data::sha256::sha256_file(&path).map_err(|e| RunError::io(&path, e))?;
                files.push(json!({"path": name, "sha256":sha, "bytes":size}));
            }
            write_json(
                &pending.join("comparison.json"),
                &json!({
                    "about":"Later observations against a fixed model. Input data and model results have not been refreshed.",
                    "checked_utc":now, "original_manifest_sha256": self.manifest,
                    "results_sha256":self.results, "model_status":self.status,
                    "model_build":self.original_build, "comparison_build":crate::BUILD_ID,
                    "pack_sha256":self.pack, "working_files_verified":self.verified_work,
                    "observation_inputs":self.work, "files":files
                }),
            )?;
            fs::rename(&pending, &out).map_err(|e| RunError::io(&out, e))?;
            return Ok(out.join(CHECK_FILE));
        }
        Err(RunError::Usage(
            "Cannot create a new comparison folder.".into(),
        ))
    }
}
