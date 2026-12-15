//! CSV files the model's input reader accepts.
//!
//! The engine reads `households.csv` and `persons.csv` the way
//! `pandas.read_csv` does (`tm-abm/src/pandas_csv.rs`) and keeps the columns
//! `input_table_list` names in `packs/mtc-tm1/configs/settings.yaml`. Extra
//! columns are allowed and dropped by the reader. Every value written here
//! is a whole number or a plain string with no comma or quote, so no quoting
//! is needed. A blank PUMS field is written as -9, MTC's convention
//! (`postprocess_recode.py`, line 194).
//!
//! # IDs
//!
//! `HHID` runs from 1 to H, the number of household rows (households and
//! one-person group quarters units). `PERID` starts at H + 1: no person ID
//! equals any household ID. The borrowed model's stop-frequency
//! preprocessor looks a household count up by person ID
//! (`stop_frequency_annotate_tours_preprocessor.csv`), so with overlapping
//! numbers one person's utility would depend on an unrelated household, and
//! results would depend on how a run batches households. With disjoint
//! numbers the lookup finds nothing for every person.
//!
//! # Columns the model reads
//!
//! - `income`: household income in year-2000 dollars.
//! - `workers`: employed persons in the household (PUMS `ESR` 1, 2, 4, 5),
//!   equal to the number of its persons with `pemploy` 1 or 2.
//! - `VEHICL`: PUMS `VEH` (0 to 6); -9 for group quarters.
//! - `HHT`: PUMS `HHT` (1 to 7); 0 for group quarters.
//! - `PNUM`: 1 for the first person, then in PUMS `SPORDER` order.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::error::{Result, SynthError};
use crate::synth::{Synthesis, ZoneTotals};

/// Household table columns, in order.
pub const HOUSEHOLD_HEADER: &str =
    "HHID,TAZ,income,PERSONS,HHT,VEHICL,workers,SERIALNO,PUMA,zone_geoid,gqtype,income_acs,TEN";

/// Person table columns, in order.
pub const PERSON_HEADER: &str =
    "PERID,household_id,age,PNUM,sex,pemploy,pstudent,ptype,SPORDER,ESR,SCHG,WKHP,WKWN";

/// Zone totals columns, in order.
pub const ZONE_TOTALS_HEADER: &str = "zone_index,TAZ,zone_geoid,TOTHH,HHPOP,GQPOP,model_households,TOTPOP,AGE0004,AGE0519,AGE2044,AGE4564,AGE65P,EMPRES,full_time_workers,part_time_workers,university_students,HHINCQ1,HHINCQ2,HHINCQ3,HHINCQ4";

/// Output settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CsvOptions {
    /// `TAZ` is the zone's position in the zone list plus this number
    /// (1 by default, so zones are numbered 1 to N).
    pub taz_base: i64,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self { taz_base: 1 }
    }
}

fn na<T: Into<i64>>(v: Option<T>) -> i64 {
    v.map(Into::into).unwrap_or(-9)
}

/// Writes the households table.
pub fn write_households<W: Write>(
    s: &Synthesis,
    opts: CsvOptions,
    mut w: W,
) -> std::io::Result<()> {
    writeln!(w, "{HOUSEHOLD_HEADER}")?;
    for h in &s.households {
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},{}{},{},{},{},{}",
            h.hhid,
            h.zone_index as i64 + opts.taz_base,
            h.income_2000,
            h.persons,
            h.hht,
            na(h.vehicles),
            h.workers,
            h.serialno,
            h.state,
            h.puma,
            h.zone_geoid,
            h.gqtype,
            h.income_acs,
            na(h.tenure)
        )?;
    }
    w.flush()
}

/// Writes the persons table.
pub fn write_persons<W: Write>(s: &Synthesis, mut w: W) -> std::io::Result<()> {
    writeln!(w, "{PERSON_HEADER}")?;
    for p in &s.persons {
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},{},{},{},{},{}",
            p.perid,
            p.household_id,
            p.age,
            p.pnum,
            p.sex,
            p.pemploy,
            p.pstudent,
            p.ptype,
            p.sporder,
            na(p.esr),
            na(p.schg),
            na(p.wkhp),
            na(p.wkwn)
        )?;
    }
    w.flush()
}

/// Writes per-zone totals.
pub fn write_zone_totals<W: Write>(
    totals: &[ZoneTotals],
    opts: CsvOptions,
    mut w: W,
) -> std::io::Result<()> {
    writeln!(w, "{ZONE_TOTALS_HEADER}")?;
    for t in totals {
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            t.zone_index,
            t.zone_index as i64 + opts.taz_base,
            t.geoid,
            t.households,
            t.household_persons,
            t.gq_persons,
            t.model_households,
            t.persons,
            t.age_0_4,
            t.age_5_19,
            t.age_20_44,
            t.age_45_64,
            t.age_65_plus,
            t.employed,
            t.full_time_workers,
            t.part_time_workers,
            t.university_students,
            t.income_q1,
            t.income_q2,
            t.income_q3,
            t.income_q4
        )?;
    }
    w.flush()
}

fn to_file(path: &Path, f: impl FnOnce(BufWriter<File>) -> std::io::Result<()>) -> Result<()> {
    let io = |e: std::io::Error| SynthError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    };
    let file = File::create(path).map_err(io)?;
    f(BufWriter::with_capacity(1 << 20, file)).map_err(io)
}

/// Writes `households.csv`, `persons.csv`, `zone_totals.csv`, and
/// `fit_report.csv` into a folder.
pub fn write_all(s: &Synthesis, dir: &Path, opts: CsvOptions) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| SynthError::Io {
        path: dir.display().to_string(),
        message: e.to_string(),
    })?;
    to_file(&dir.join("households.csv"), |w| {
        write_households(s, opts, w)
    })?;
    to_file(&dir.join("persons.csv"), |w| write_persons(s, w))?;
    to_file(&dir.join("zone_totals.csv"), |w| {
        write_zone_totals(&s.zone_totals, opts, w)
    })?;
    to_file(&dir.join("fit_report.csv"), |mut w| {
        w.write_all(s.fit.to_csv().as_bytes())?;
        w.flush()
    })
}
