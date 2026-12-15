//! Gathers every public input for a region and builds the seed and the
//! controls.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use tm_data::acs::{AcsLevel, AcsOptions, AcsSource};
use tm_data::cpi::CpiU;
use tm_data::pums::FIRST_PUMS_YEAR_WITH_2020_PUMAS;
use tm_data::{DataSession, Notice, Region, YearChoice};

use crate::controls::{self, ControlInputs, Controls, IncomeBreak, Reconcile};
use crate::error::{Result, SynthError, info, warning};
use crate::seed::{self, Seed};
use crate::synth::{SynthOptions, Synthesis, synthesize};

/// The model pack's income segment breaks, in year-2000 dollars:
/// `annotate_households.csv` cuts `income_in_thousands` at 30, 60, and 100
/// (`packs/mtc-tm1/configs/annotate_households.csv`, row `income_segment`).
pub const MODEL_INCOME_BREAKS_2000: [f64; 3] = [30_000.0, 60_000.0, 100_000.0];

/// The model pack's dollar year (`packs/mtc-tm1/pack.json`, `dollar_year`).
pub const MODEL_DOLLAR_YEAR: u16 = 2000;

/// ACS tables the controls use.
pub const CONTROL_TABLES: [&str; 5] = ["B11001", "B11016", "B19001", "B01001", "B08202"];

/// ACS table of the group quarters population, read by tract.
pub const GROUP_QUARTERS_TABLE: &str = "B26001";

/// Last year of the first ACS 5-year release whose PUMS file names its one
/// PUMA column for the 2020 definition: the 2020 to 2024 release ("PUMA:
/// Public use microdata area code (PUMA) based on 2020 Census definition",
/// PUMS 2020-2024 data dictionary, March 5, 2026).
pub const FIRST_YEAR_PUMA_COLUMN_IS_2020: u16 = 2024;

/// Settings for gathering inputs.
#[derive(Clone, Copy, Debug)]
pub struct PrepareOptions {
    /// ACS release (the last year of the five-year span). `Latest` means the
    /// newest release that has both the ACS summary file and the PUMS
    /// records; controls and seed always come from the same release.
    pub year: YearChoice,
    pub acs_source: AcsSource,
    pub range_requests: bool,
    /// Synthesize people in noninstitutional group quarters (default true).
    pub include_group_quarters: bool,
    /// Which ACS table gives way where household size and population
    /// disagree (default: keep the population).
    pub reconcile: Reconcile,
}

impl Default for PrepareOptions {
    fn default() -> Self {
        Self {
            year: YearChoice::Latest,
            acs_source: AcsSource::SummaryFile,
            range_requests: true,
            include_group_quarters: true,
            reconcile: Reconcile::default(),
        }
    }
}

/// Everything synthesis needs, with the notices the planner should see.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prepared {
    pub seed: Seed,
    pub controls: Controls,
    /// Last year of the ACS and PUMS five-year span.
    pub acs_year: u16,
    pub cpi: CpiU,
    /// Multiply ACS dollars by this to get year-2000 dollars.
    pub income_factor_to_2000: f64,
    pub income_breaks: Vec<IncomeBreak>,
    /// 2020 Census residents of the zones left out of the population.
    pub institutional_gq_omitted_2020: i64,
    pub noninstitutional_gq_2020: i64,
    /// Noninstitutional group quarters residents the controls ask for
    /// (whole residents per zone and type), after scaling to the ACS years.
    pub noninstitutional_gq_controlled: f64,
    pub notices: Vec<Notice>,
}

/// Refuses an ACS and PUMS release whose PUMS records cannot be placed with
/// the 2020 tract to PUMA file: 5-year files that end before
/// [`FIRST_PUMS_YEAR_WITH_2020_PUMAS`] code every record with a 2010 PUMA,
/// under a column that is also named `PUMA`. Many 2010 and 2020 codes are
/// the same number for different areas, so nothing downstream would notice.
pub fn check_release(last_year: u16) -> Result<()> {
    if last_year < FIRST_PUMS_YEAR_WITH_2020_PUMAS {
        return Err(SynthError::Invalid(format!(
            "the {} to {last_year} ACS release cannot be used: its PUMS records are coded with 2010 PUMAs, and \
             the tract to PUMA file this program reads is for 2020 PUMAs. The first release with 2020 PUMA \
             codes is {} to {FIRST_PUMS_YEAR_WITH_2020_PUMAS}",
            last_year.saturating_sub(4),
            FIRST_PUMS_YEAR_WITH_2020_PUMAS - 4,
        )));
    }
    Ok(())
}

/// Checks the PUMA column a PUMS file was read with against its release.
/// `Ok(None)` when every record carries a 2020 PUMA; a warning when only
/// some do (`PUMA20` in the releases that end in 2022 and 2023); an error
/// when the column holds 2010 codes.
pub fn check_puma_column(last_year: u16, column: &str, state: &str) -> Result<Option<Notice>> {
    match column {
        "PUMA" if last_year >= FIRST_YEAR_PUMA_COLUMN_IS_2020 => Ok(None),
        "PUMA20" => Ok(Some(warning(format!(
            "The {} to {last_year} PUMS file for state {state} codes areas with two columns. Only records \
             from 2022 on carry a 2020 PUMA code (column PUMA20); earlier records are not used, so the seed \
             is smaller than a full five-year file.",
            last_year.saturating_sub(4)
        )))),
        _ => Err(SynthError::Invalid(format!(
            "the {} to {last_year} PUMS file for state {state} codes areas in column {column}, which holds \
             2010 PUMAs; this program places block groups with the 2020 tract to PUMA file",
            last_year.saturating_sub(4)
        ))),
    }
}

/// The release to use, named by its last year: the caller's year, or the
/// newest release that has both the ACS summary-file tables and the PUMS
/// files for the region's states. The Census Bureau publishes the summary
/// file first (2020 to 2024: January 29, 2026) and the PUMS files weeks
/// later (March 5, 2026); in between, the newest summary file has no seed
/// records to go with it.
fn common_release(
    session: &mut DataSession,
    region: &Region,
    choice: YearChoice,
    tables: &[&str],
) -> Result<(u16, Option<Notice>)> {
    if let YearChoice::Year(y) = choice {
        return Ok((y, None));
    }
    let acs = session.acs_year(tables, YearChoice::Latest)?.year;
    let pums = session.pums_year(region, YearChoice::Latest)?.year;
    if acs == pums {
        return Ok((acs, None));
    }
    let y = acs.min(pums);
    let other_has_it = if acs > pums {
        session.acs_has_year(tables, y)?
    } else {
        session.pums_has_year(region, y)?
    };
    let span = |y: u16| format!("{} to {y}", y.saturating_sub(4));
    if !other_has_it {
        return Err(SynthError::Invalid(format!(
            "the newest ACS 5-year summary file covers {} and the newest PUMS files cover {}, and the {} \
             release is not published for both, so controls and seed records cannot come from one release",
            span(acs),
            span(pums),
            span(y)
        )));
    }
    let (ahead, behind) = if acs > pums {
        (
            "ACS 5-year summary file",
            "PUMS household and person records",
        )
    } else {
        (
            "PUMS household and person records",
            "ACS 5-year summary file",
        )
    };
    Ok((
        y,
        Some(warning(format!(
            "The newest {ahead} covers {}, but the newest {behind} cover {}. Controls and seed records must \
             come from the same release, so the population uses {} for both. Run again after the Census \
             Bureau publishes the rest of the newer release.",
            span(acs.max(pums)),
            span(y),
            span(y)
        ))),
    ))
}

/// Fetches (or reads from the cache) every input for the zones, which must
/// be census block groups in the region, and builds the seed and controls.
/// Tract zones are not supported yet.
pub fn prepare(
    session: &mut DataSession,
    region: &Region,
    zones: &[String],
    opts: &PrepareOptions,
) -> Result<Prepared> {
    if zones.is_empty() {
        return Err(SynthError::Invalid("the zone list is empty".into()));
    }
    for z in zones {
        if !region.contains_geoid(z) {
            return Err(SynthError::Invalid(format!(
                "zone {z} is not in the region ({})",
                region.name
            )));
        }
    }
    let mut notices = Vec::new();

    // The tract to PUMA file comes first: it is small, and a region the
    // 2020 file cannot place stops here with the reason, before any large
    // download. Connecticut's planning regions, which the file lists under
    // the former counties, are placed through the LODES block crosswalk
    // (`tm_data::county_change`).
    let tract_puma = session.tract_puma(region)?;
    let mut pumas: BTreeSet<(String, String)> = BTreeSet::new();
    for (i, z) in zones.iter().enumerate() {
        controls::check_zone_geoid(i, z)?;
        let p = tract_puma.puma_of_block_group(z).ok_or_else(|| {
            SynthError::Invalid(format!(
                "block group {z} is not in a tract of the region in the 2020 tract to PUMA file"
            ))
        })?;
        pumas.insert((z[..2].to_string(), p.to_string()));
    }

    // One release for controls and seed.
    let mut year_tables: Vec<&str> = CONTROL_TABLES.to_vec();
    year_tables.push(GROUP_QUARTERS_TABLE);
    let (y, release_note) = common_release(session, region, opts.year, &year_tables)?;
    check_release(y)?;
    notices.extend(release_note);

    let fixed = AcsOptions {
        year: YearChoice::Year(y),
        source: opts.acs_source,
        range_requests: opts.range_requests,
    };
    let acs = session.acs_tables(region, &CONTROL_TABLES, fixed)?;
    let workers_at_bg = acs.table("B08202").is_some_and(|t| {
        zones
            .iter()
            .all(|z| controls::has_row(t, AcsLevel::BlockGroup, z))
    });
    // Tract tables: the group quarters population (to bring the 2020 Census
    // group quarters counts to the ACS years) and, when the release has no
    // block-group rows for it, workers per household.
    let mut tract_tables: Vec<&str> = vec![GROUP_QUARTERS_TABLE];
    if !workers_at_bg {
        tract_tables.push("B08202");
    }
    let acs_tracts = session.acs_tract_tables(region, &tract_tables, fixed)?;
    let gq = session.group_quarters_2020(region)?;
    let cpi = session.cpi_u(&[MODEL_DOLLAR_YEAR, y])?;
    let to_acs = cpi
        .factor(MODEL_DOLLAR_YEAR, y)
        .ok_or_else(|| SynthError::Invalid(format!("no CPI-U value for {y}")))?;
    let breaks = controls::income_breaks(&MODEL_INCOME_BREAKS_2000, to_acs);

    // Seed records from the zones' PUMAs, from the PUMS release that
    // matches the ACS controls.
    let pums = session.pums_columns(
        region,
        YearChoice::Year(y),
        Some(&seed::HOUSEHOLD_COLUMNS),
        Some(&seed::PERSON_COLUMNS),
    )?;
    for st in &pums {
        notices.extend(check_puma_column(
            y,
            &st.households.puma_column,
            st.households.state.code(),
        )?);
        if st.persons.puma_column != st.households.puma_column {
            return Err(SynthError::Invalid(format!(
                "the PUMS household file for state {} codes areas in column {} and the person file in column {}",
                st.households.state.code(),
                st.households.puma_column,
                st.persons.puma_column
            )));
        }
    }
    let seed = seed::build_seed(&pums, &pumas, opts.include_group_quarters)?;
    drop(pums);

    let controls = controls::build_controls(&ControlInputs {
        zones,
        acs: &acs,
        acs_tracts: Some(&acs_tracts),
        group_quarters: Some(&gq),
        include_gq: opts.include_group_quarters,
        tract_puma: &tract_puma,
        income_breaks_acs: &breaks,
        seed: &seed,
        reconcile: opts.reconcile,
    })?;
    notices.extend(controls.notices.iter().cloned());
    notices.extend(seed.notices.iter().cloned());
    for (st, p) in &pumas {
        if !seed.units.iter().any(|u| &u.state == st && &u.puma == p) {
            notices.push(warning(format!(
                "PUMA {st}{p} has no PUMS household records in the {} release.",
                acs.vintage.describe()
            )));
        }
    }

    // Group quarters and dollars.
    let (mut inst, mut noninst) = (0i64, 0i64);
    for z in zones {
        if let Some(r) = gq.block_groups.get(z) {
            inst += r.institutional;
            noninst += r.noninstitutional;
        }
    }
    notices.push(info(format!(
        "People in institutional group quarters (correctional facilities, nursing facilities, and other \
         institutions) are not in the population, as in MTC's Travel Model One: {inst} residents of these \
         block groups on April 1, 2020 (2020 Census redistricting data, table P5)."
    )));
    let gq_specs = controls.gq_specs();
    let gq_controlled: f64 = controls
        .zone_targets
        .iter()
        .map(|t| gq_specs.iter().map(|&c| t[c].round()).sum::<f64>())
        .sum();
    if opts.include_group_quarters {
        notices.push(info(format!(
            "People in noninstitutional group quarters (college dormitories, military quarters, and other \
             noninstitutional facilities) are included as one-person households, as in MTC's Travel Model \
             One: {gq_controlled:.0} residents ({noninst} on April 1, 2020, in the 2020 Census redistricting \
             data, table P5, brought to the ACS years by tract)."
        )));
    } else {
        notices.push(warning(format!(
            "People in noninstitutional group quarters are switched off: {noninst} residents of these block \
             groups on April 1, 2020 (2020 Census redistricting data, table P5) are not in the population."
        )));
    }
    let factor_to_2000 = 1.0 / to_acs;
    notices.push(info(format!(
        "Household income is converted to {y} dollars with each PUMS record's ADJINC factor, then to \
         year-2000 dollars, the model's dollar year, with CPI-U: {MODEL_DOLLAR_YEAR} average {:.3}, {y} \
         average {:.3}, so one {y} dollar is {:.4} year-2000 dollars. Source: {}.",
        cpi.value(MODEL_DOLLAR_YEAR).unwrap_or(f64::NAN),
        cpi.value(y).unwrap_or(f64::NAN),
        factor_to_2000,
        cpi.source
    )));
    Ok(Prepared {
        seed,
        controls,
        acs_year: y,
        income_factor_to_2000: factor_to_2000,
        cpi,
        income_breaks: breaks,
        institutional_gq_omitted_2020: inst,
        noninstitutional_gq_2020: noninst,
        noninstitutional_gq_controlled: gq_controlled,
        notices,
    })
}

/// [`prepare`] then [`synthesize`], with the income factor filled in.
pub fn run(
    session: &mut DataSession,
    region: &Region,
    zones: &[String],
    prep: &PrepareOptions,
    synth: &SynthOptions,
) -> Result<(Prepared, Synthesis)> {
    let p = prepare(session, region, zones, prep)?;
    let opts = SynthOptions {
        income_factor_to_2000: Some(p.income_factor_to_2000),
        ..synth.clone()
    };
    let mut s = synthesize(&p.seed, &p.controls, &opts)?;
    let mut all = p.notices.clone();
    all.append(&mut s.notices);
    s.notices = all;
    Ok((p, s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_data::provenance::Severity;

    #[test]
    fn releases_coded_with_2010_pumas_are_refused() {
        // 2017 to 2021 and earlier: one PUMA column, 2010 definition.
        for y in [2019, 2021] {
            let e = check_release(y).unwrap_err().to_string();
            assert!(
                e.contains("2010 PUMAs") && e.contains("2018 to 2022"),
                "{e}"
            );
        }
        assert!(check_release(2022).is_ok());
        assert!(check_release(2024).is_ok());
    }

    #[test]
    fn puma_column_must_hold_2020_codes() {
        // 2020 to 2024 on: one column, 2020 definition, no notice.
        assert_eq!(check_puma_column(2024, "PUMA", "50").unwrap(), None);
        assert_eq!(check_puma_column(2025, "PUMA", "50").unwrap(), None);
        // 2018 to 2022 and 2019 to 2023: PUMA20 covers part of the file.
        let n = check_puma_column(2023, "PUMA20", "50").unwrap().unwrap();
        assert_eq!(n.severity, Severity::Warning);
        assert!(
            n.message.contains("PUMA20") && n.message.contains("2019 to 2023"),
            "{}",
            n.message
        );
        // A column of 2010 codes is refused, whatever it is called.
        assert!(check_puma_column(2023, "PUMA10", "50").is_err());
        let e = check_puma_column(2023, "PUMA", "50")
            .unwrap_err()
            .to_string();
        assert!(e.contains("2010 PUMAs"), "{e}");
        assert!(check_puma_column(2021, "PUMA", "50").is_err());
    }
}
