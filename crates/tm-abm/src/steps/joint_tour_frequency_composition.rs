//! Combined joint frequency and composition, ActivitySim 1.6.0
//! `abm/models/joint_tour_frequency_composition.py:30-233`.
//! Uses the existing interaction kernel and canonical tour machinery.

use std::collections::BTreeMap;
use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{LogitSettings, ModelSettings};
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::interaction_simulate::{
    InteractionChoices, InteractionSimulateCall, interaction_simulate,
};
use crate::pandas_csv::CsvColumn;
use crate::pipeline::{Pipeline, rename_table};
use crate::scheduling::expressions::overlap_locals;
use crate::steps::expressions::{annotate_tables, assign_columns};
use crate::steps::joint_tour_frequency::{
    bool_values, int_values, rows_in_households, with_person_timetable,
};
use crate::steps::tables::households_merged;
use crate::tours::frequency::{
    AltLabel, FrequencyAlts, JointTourAltsStructure, process_joint_tours_frequency_composition,
};
use crate::tours::table::extend_table;

const STEP: &str = "joint_tour_frequency_composition";
const FILE: &str = "joint_tour_frequency_composition.yaml";

/// Prepared interaction results, available for numerical parity and tracing.
/// This does not append tours or write household choices. It consumes chooser
/// random draws, so callers must not call it twice in the same model step.
pub struct CombinedSimulation {
    pub choosers: Table,
    pub alternatives: Table,
    pub choices: InteractionChoices,
    households: Table,
    persons: Table,
    raw: ModelSettings,
    locals: Vec<(String, Value)>,
}

fn validate_keys(raw: &ModelSettings) -> Result<()> {
    // JointTourFreqCompSettings(extra="forbid"), tour_frequency.py:640-646;
    // inherited fields in core/configuration/{base,logit}.py.
    const KEYS: &[&str] = &[
        "SPEC",
        "COEFFICIENTS",
        "CONSTANTS",
        "LOGIT_TYPE",
        "NESTS",
        "preprocessor",
        "ALTS_PREPROCESSOR",
        "ALTS_TABLE_STRUCTURE",
        "annotate_trips",
        "annotate_tours",
        "annotate_vehicles",
        "annotate_persons",
        "annotate_households",
        "compute_settings",
        "sharrow_skip",
    ];
    for (key, _) in raw.values.iter() {
        let name = key.as_str().unwrap_or_default();
        if !KEYS.contains(&name) {
            bail!("{FILE}: unknown setting '{name}' (ActivitySim forbids extra keys)");
        }
    }
    Ok(())
}

fn read_alternatives(p: &Pipeline) -> Result<Table> {
    // simulate.read_model_alts(..., set_index="alt"), core/simulate.py:111-131.
    let f = p
        .config()
        .csv("joint_tour_frequency_composition_alternatives.csv")?;
    let index = f.position("alt").or_else(|| f.position("Alt"));
    let Some(index) = index else {
        bail!("combined alternatives have no alt column");
    };
    let CsvColumn::Int(ids) = &f.columns[index] else {
        bail!("combined alternatives require integer alternative IDs");
    };
    let mut t = Table::new("alternatives", "alt", ids.clone());
    for (j, (name, col)) in f.names.iter().zip(&f.columns).enumerate() {
        if j == index {
            continue;
        }
        let col = match col {
            CsvColumn::Int(v) => Column::I64(v.clone()),
            CsvColumn::Float(v) => Column::F64(v.clone()),
            CsvColumn::Bool(v) => Column::Bool(v.clone()),
            CsvColumn::Str(v) => Column::Str(v.clone()),
        };
        t.set(name, col)?;
    }
    Ok(t)
}

fn with_overlap<T>(
    p: &mut Pipeline,
    needed: bool,
    f: impl FnOnce(&mut Pipeline) -> Result<T>,
) -> Result<T> {
    // Do not require a timetable for models without preprocessing/annotations.
    if needed {
        with_person_timetable(p, f)
    } else {
        f(p)
    }
}

/// Prepare household and alternative preprocessors, then run the interaction
/// model (`joint_tour_frequency_composition.py:47-128`). Numeric alternative
/// labels, rather than zero-based positions, are the household choices.
pub fn simulate_joint_tour_frequency_composition(p: &mut Pipeline) -> Result<CombinedSimulation> {
    let raw = p.config().model_settings(FILE)?;
    validate_keys(&raw)?;
    let mut logit_raw = raw.clone();
    logit_raw.values.remove("preprocessor");
    let settings = LogitSettings::from_settings(&logit_raw)?;
    let mut alternatives = read_alternatives(p)?;
    let households = households_merged(p)?;
    let mask = bool_values(&households, "participates_in_jtf_model")?;
    let rows: Vec<usize> = (0..households.len()).filter(|&r| mask[r]).collect();
    let mut choosers = households.take(&rows);
    let persons = p.dataframe("persons")?;
    let persons = persons.take(&rows_in_households(&persons, choosers.index())?);
    let spec = p.config().spec(&settings.spec)?;
    let coefficients = p
        .config()
        .coefficients(&settings.coefficients.clone().unwrap_or_default())?;
    let matrix = p.config().coefficient_matrix(&spec, &coefficients)?;
    let constants: Vec<_> = mapping_names(&settings.constants).into_iter().collect();
    let mut locals = vec![(
        "persons".into(),
        Value::Frame(Rc::new(Frame::from_table(&persons))),
    )];
    locals.extend(overlap_locals(&["hh_time_window_overlap"]));
    locals.extend(constants.iter().cloned());
    let preprocessors = raw.preprocessors("preprocessor")?;
    with_overlap(p, !preprocessors.is_empty(), |p| {
        for pre in &preprocessors {
            assign_columns(p, &mut choosers, pre, &locals)?;
        }
        Ok(())
    })?;
    for pre in raw.preprocessors("ALTS_PREPROCESSOR")? {
        assign_columns(p, &mut alternatives, &pre, &constants)?;
    }
    let choices = interaction_simulate(
        p,
        &InteractionSimulateCall {
            choosers: &Frame::from_table(&choosers),
            alternatives: &Frame::from_table(&alternatives),
            spec: &matrix,
            uses_skims: false,
            locals: &constants,
            sample_size: None,
            trace_label: STEP,
        },
    )?;
    Ok(CombinedSimulation {
        choosers,
        alternatives,
        choices,
        households,
        persons,
        raw,
        locals,
    })
}

fn point_persons(persons: &Table) -> Result<Table> {
    let hh = int_values(persons, "household_id")?;
    let (ids, person_ids, rows) = if persons.has("PNUM") {
        let pnum = int_values(persons, "PNUM")?;
        let rows: Vec<usize> = (0..persons.len()).filter(|&r| pnum[r] == 1).collect();
        (
            rows.iter().map(|&r| hh[r]).collect(),
            rows.iter().map(|&r| persons.index()[r]).collect(),
            rows,
        )
    } else {
        // :148-158: sort_index().groupby(..., as_index=False).first().
        // Its fresh RangeIndex becomes person_id. Preserve that upstream
        // behavior, even though those ordinals are not source person IDs.
        let mut first: BTreeMap<i64, usize> = BTreeMap::new();
        let mut rows: Vec<usize> = (0..persons.len()).collect();
        rows.sort_by_key(|&r| persons.index()[r]);
        for r in rows {
            first.entry(hh[r]).or_insert(r);
        }
        (
            first.keys().copied().collect(),
            (0..first.len() as i64).collect(),
            first.values().copied().collect(),
        )
    };
    let mut out = Table::new("temp_point_persons", "household_id", ids);
    out.set("person_id", Column::I64(person_ids))?;
    out.set("home_zone_id", persons.column("home_zone_id")?.take(&rows))?;
    Ok(out)
}

fn downcast(values: Vec<i64>) -> Column {
    // pd.to_numeric(..., downcast="integer"), :194-197, signed first.
    if values.iter().all(|&v| i8::try_from(v).is_ok()) {
        Column::I8(values.into_iter().map(|v| v as i8).collect())
    } else if values.iter().all(|&v| i16::try_from(v).is_ok()) {
        Column::I16(values.into_iter().map(|v| v as i16).collect())
    } else if values.iter().all(|&v| i32::try_from(v).is_ok()) {
        Column::I32(values.into_iter().map(|v| v as i32).collect())
    } else {
        Column::I64(values)
    }
}

/// Run the combined step. The surrounding pipeline supplies the named random
/// step and household channel; new tours extend the existing tours channel.
pub fn joint_tour_frequency_composition(p: &mut Pipeline) -> Result<()> {
    let sim = simulate_joint_tour_frequency_composition(p)?;
    let structure = JointTourAltsStructure::from_settings(&sim.raw)?;
    // Only structural columns enter tour expansion. Other alternative columns
    // may hold float utilities or strings used by the interaction spec.
    let columns: Vec<String> = structure
        .purpose_columns
        .iter()
        .chain(&structure.composition_columns)
        .cloned()
        .collect();
    let cols = columns
        .iter()
        .map(|n| int_values(&sim.alternatives, n))
        .collect::<Result<Vec<_>>>()?;
    let alts = FrequencyAlts {
        labels: sim
            .alternatives
            .index()
            .iter()
            .copied()
            .map(AltLabel::Int)
            .collect(),
        columns,
        values: (0..sim.alternatives.len())
            .map(|r| cols.iter().map(|c| c[r]).collect())
            .collect(),
    };
    let choices: Vec<_> = sim
        .choices
        .choices
        .iter()
        .copied()
        .map(AltLabel::Int)
        .collect();
    let tours = process_joint_tours_frequency_composition(
        p,
        sim.choosers.index(),
        &choices,
        &alts,
        &structure,
        &point_persons(&sim.persons)?,
    )?;
    // :186-189: append without recasting tour_type to the frequency columns.
    extend_table(p, "tours", tours.clone())?;
    p.add_channel("tours", &tours)?;
    let mut households = sim.households;
    let positions = sim.choosers.positions_by_id()?;
    households.set(
        STEP,
        downcast(
            households
                .index()
                .iter()
                .map(|id| positions.get(id).map_or(0, |&r| sim.choices.choices[r]))
                .collect(),
        ),
    )?;
    let mut counts = BTreeMap::<i64, i64>::new();
    for hh in int_values(&tours, "household_id")? {
        *counts.entry(hh).or_default() += 1;
    }
    households.set(
        "num_hh_joint_tours",
        Column::I8(
            households
                .index()
                .iter()
                .map(|id| counts.get(id).copied().unwrap_or(0) as i8)
                .collect(),
        ),
    )?;
    // Upstream writes households_merged, including joined columns (:207).
    rename_table(&mut households, "households");
    p.add_table(households)?;
    let annotations = ["trips", "tours", "vehicles", "persons", "households"]
        .iter()
        .map(|name| Ok((*name, sim.raw.preprocessor(&format!("annotate_{name}"))?)))
        .collect::<Result<Vec<_>>>()?;
    with_overlap(p, annotations.iter().any(|(_, pre)| pre.is_some()), |p| {
        let refs: Vec<_> = annotations
            .iter()
            .map(|(name, pre)| (*name, pre.as_ref()))
            .collect();
        annotate_tables(p, &refs, &sim.locals)
    })
}
