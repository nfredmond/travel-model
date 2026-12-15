//! End-of-run exports in ActivitySim 1.6.0, core/steps/output.py.
//! The pipeline stores first-seen column names and table versions, never
//! copies of prior populations. The regional assignment workflow only
//! consumes in-memory matrices and leaves output tracking off.

mod history;
mod tables;

pub(crate) use history::History;
pub use history::write_data_dictionary;
pub use tables::write_tables;

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result, bail};
use crate::los::SkimKey;
use crate::pipeline::Pipeline;

/// Output settings are file names, relative to the designated run folder.
/// Apply Windows file name rules on every platform.
fn destination(p: &Pipeline, name: &str) -> Result<PathBuf> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|rest| rest.chars().count() == 1 && "0123456789¹²³".contains(rest));
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || device
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        bail!("invalid output file name {name:?}");
    }
    let dir = p
        .output_dir()
        .ok_or_else(|| Error::new("set an output directory before running output steps"))?;
    Ok(dir.join(name))
}

// Stream to a fresh sibling. A late decode or write error must not truncate
// an earlier export. Renaming also avoids opening destinations through links.
fn save(
    p: &Pipeline,
    name: &str,
    write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = destination(p, name)?;
    let tmp = path.with_file_name(format!(
        ".tm-output-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let err = |e| Error::new(format!("cannot write output: {e}")).in_file(&path);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(err)?;
    let mut stream = BufWriter::new(std::fs::File::create_new(&tmp).map_err(err)?);
    let result = write(&mut stream)
        .and_then(|_| stream.flush())
        .and_then(|_| stream.get_ref().sync_all());
    drop(stream);
    if let Err(e) = result.and_then(|_| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err(e));
    }
    Ok(())
}

fn quoted(field: &str) -> String {
    format!("\"{}\"", field.replace('"', "\"\""))
}

fn python_string(k: &str) -> String {
    let quote = if k.contains('\'') && !k.contains('"') {
        '"'
    } else {
        '\''
    };
    let escaped = k
        .replace('\\', "\\\\")
        .replace(quote, &format!("\\{quote}"))
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("{quote}{escaped}{quote}")
}

/// The source iterates two Python sets. Sort within each for repeatable files.
/// As in core/steps/output.py:32, a resumed model reports only lookups
/// in this run. Refuse to silently omit steps that ran with tracking off.
pub fn track_skim_usage(p: &mut Pipeline) -> Result<()> {
    History::require_tracking(p)?;
    let (used, unused) = p
        .skims()
        .ok_or_else(|| Error::new("track_skim_usage requires skims"))?
        .usage()?;
    save(p, "skim_usage.txt", |w| {
        writeln!(w, "\n### skim_dict usage")?;
        for key in used {
            match key {
                SkimKey::Plain(k) => writeln!(w, "{k}")?,
                SkimKey::Period(k, t) => {
                    writeln!(w, "({}, {})", python_string(&k), python_string(&t))?
                }
            }
        }
        for k in unused {
            writeln!(w, "{k}")?;
        }
        Ok(())
    })
}
