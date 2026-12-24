//! Stage 8, the feedback loop between the demand model and the road
//! network. Neither source tool has one.
//!
//! The loop runs warm-up iterations on a sample of households, then
//! iterations on every household. Each iteration k:
//!
//! 1. writes the household sample for the iteration (see
//!    [`crate::demand`]) and, when the shadow pricing settings read saved
//!    prices, puts the previous iteration's prices in the iteration's data
//!    folder;
//! 2. runs the 29 model steps and the trip matrices with the current skims
//!    (free-flow road skims and the transit skims in iteration 1);
//! 3. turns the matrices into vehicle trips by period and assigns each
//!    period ([`crate::assign`]);
//! 4. averages the link volumes (see below), computes congested times from
//!    the average, and skims the road network again for the next iteration;
//! 5. in a full-population iteration after the first, measures convergence.
//!
//! **What is averaged.** Link volumes, by the method of successive averages,
//! over iterations of one kind. The warm-up iterations average among
//! themselves. Switching between a sample and the full population resets
//! both the average and the comparison with the previous assignment,
//! so the volumes the run reports, and the skims later iterations read, hold
//! no sampled iteration: a sample of a small county expanded four times
//! over carries sampling error that an average would otherwise keep at full
//! weight.
//!
//! **Convergence.** Measured between two successive full-population
//! iterations on what each one assigned, not on the average: the sum of
//! absolute differences in link volumes over the sum of the earlier
//! iteration's volumes, and the same for road skim times at each
//! iteration's own assigned volumes, in percent, across all five periods.
//! (The change in an average of k iterations is the raw change divided by
//! k, so it falls below any threshold as k grows whether or not anything
//! has settled.) Every household keeps its random streams in every
//! iteration, so two full-population iterations differ only through the
//! skims and the shadow prices they read. The loop stops after a
//! full-population iteration in which both measures are below
//! `converge_percent` and all five assignments meet their gap targets,
//! or after `max_iterations`. With fewer than two
//! full-population iterations convergence is not tested, and the run says
//! so. Results come from the last iteration: its households, persons,
//! tours, and trips, and the volumes averaged over the full-population
//! iterations.
//!
//! Every household keeps its random streams in every iteration: the engine
//! seeds each household, person, tour, and trip stream from the base seed,
//! the channel, the step, and the row's ID, never its position, and the run
//! keeps IDs and the base seed fixed (see the `same_streams` test).

use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::assign::{self, PeriodVolumes};
use crate::context::{RunContext, read_json, write_json};
use crate::demand::{self, Batching, ShadowPricingSummary};
use crate::outputs::ResultStats;
use crate::regionbuild::RegionState;
use crate::skims::PERIODS;
use crate::{FeedbackOptions, Result, RunError, RunEvent, Stage};

/// One period's assignment, for the record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeriodAssignmentRecord {
    pub period: String,
    /// All vehicle classes in the demand matrices, including their diagonals.
    pub vehicle_trips: f64,
    /// The diagonal cells have no road path. Older runs did not save them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intrazonal_vehicle_trips: Option<f64>,
    pub iterations: usize,
    /// An assignment capped before its first gap calculation has no gap.
    pub final_relative_gap: Option<f64>,
    pub converged: bool,
}

/// One feedback iteration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IterationRecord {
    pub iteration: usize,
    /// Share of households simulated; below 1 in a warm-up iteration.
    pub sample_share: f64,
    pub households_simulated: usize,
    pub persons_simulated: usize,
    pub assignment: Vec<PeriodAssignmentRecord>,
    /// A full-population iteration after the first: the difference between
    /// the link volumes this iteration assigned and those the previous
    /// full-population iteration assigned, percent of the earlier volumes.
    pub volume_change_percent: Option<f64>,
    /// New traffic following an assignment with zero traffic has no finite
    /// percentage change. Keep that case distinct from the first iteration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub volume_change_from_zero: bool,
    /// The same for road skim times, each at its own iteration's assigned
    /// volumes.
    pub skim_change_percent: Option<f64>,
    /// Iterations in the averaged link volumes after this one. The first
    /// full-population iteration starts the average over, at 1.
    pub iterations_averaged: usize,
    pub shadow_pricing: Vec<ShadowPricingSummary>,
    /// Location segments whose choosers got no destination in the region:
    /// (model, segment, persons).
    pub segments_without_destination: Vec<(String, String, usize)>,
    pub households_skipped: usize,
    /// How the household steps were split into batches.
    pub batching: Batching,
    /// Both changes were below the threshold and all periods met their gaps.
    pub converged: bool,
    /// External and truck travel in the iteration (see [`crate::external`]).
    #[serde(default)]
    pub external: Option<ExternalRecord>,
    /// What the work-from-home step did (see [`crate::work_from_home`]).
    #[serde(default)]
    pub work_from_home: Option<Box<crate::work_from_home::WorkFromHomeRecord>>,
    /// In a run that adjusts its constants: which constants the iteration
    /// ran with ([`Phase::label`]). Absent in every other run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Phase>,
}

fn stable_changes(vol: Option<f64>, skim: Option<f64>, threshold: f64) -> bool {
    let valid = 0.0..threshold;
    threshold.is_finite()
        && matches!((vol, skim), (Some(v), Some(s)) if valid.contains(&v) && valid.contains(&s))
}

fn met_gap(r: &PeriodAssignmentRecord, p: usize) -> bool {
    r.period == PERIODS[p]
        && r.converged
        && r.final_relative_gap
            .is_some_and(|g| (0.0..=assign::RELATIVE_GAP[p]).contains(&g))
}

fn periods_converged(records: &[PeriodAssignmentRecord]) -> bool {
    records.len() == PERIODS.len() && records.iter().enumerate().all(|(p, r)| met_gap(r, p))
}

fn converged(
    vol: Option<f64>,
    skim: Option<f64>,
    threshold: f64,
    assignments: &[PeriodAssignmentRecord],
) -> bool {
    stable_changes(vol, skim, threshold) && periods_converged(assignments)
}

impl IterationRecord {
    pub fn feedback_stable(&self, threshold: f64) -> bool {
        !self.volume_change_from_zero
            && stable_changes(
                self.volume_change_percent,
                self.skim_change_percent,
                threshold,
            )
    }

    pub fn assignment_converged(&self) -> bool {
        periods_converged(&self.assignment)
    }
}

/// Which loop of a run an iteration belongs to. A run with borrowed
/// coefficients alone has one loop; a run that adjusts its constants runs
/// the loop with the borrowed constants, adjusts them against the final
/// congested skims, and runs the loop again (see [`crate::adjust`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    #[serde(rename = "borrowed coefficients only")]
    Only,
    #[serde(rename = "borrowed constants")]
    Borrowed,
    #[serde(rename = "adjusted constants")]
    Adjusted,
}

impl Phase {
    /// What [`IterationRecord::phase`] holds: nothing in a run with
    /// borrowed coefficients alone.
    pub fn label(self) -> Option<Phase> {
        (self != Phase::Only).then_some(self)
    }
}

/// External and truck travel in one iteration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternalRecord {
    /// Daily vehicle trips by component, in component order.
    pub components: Vec<(String, f64)>,
    /// Vehicle trip ends actually sent to assignment, in station order.
    /// Includes both ends of a through trip and excludes unplaced trips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub station_trip_ends: Vec<f64>,
    /// Daily vehicle trips by assignment class, every class.
    pub vehicle_trips_by_class: Vec<(String, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_ride: Option<crate::drive_access::Record>,
    /// Resident vehicle trips on work tours and at-work subtours taken out
    /// of the road loading for workers LODES places outside the region.
    pub resident_vehicle_trips_removed: f64,
    /// Resident vehicle trips on non-work tours taken out of the road
    /// loading for residents' non-work trips across the edge (decision
    /// 147): asked for, and what the zones' own trips could give.
    #[serde(default)]
    pub resident_nonwork_removal: crate::external::NonworkRemoval,
    /// Trips a gravity model could not place.
    pub unplaced: crate::external::Unplaced,
}

/// What the loop leaves for the outputs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeedbackResult {
    pub iterations: Vec<IterationRecord>,
    pub converged: bool,
    /// Whether two full-population iterations ran, so convergence was
    /// tested at all.
    pub convergence_tested: bool,
    /// Volumes by period averaged over the full-population iterations, in
    /// [`PERIODS`] order.
    pub volumes: Vec<PeriodVolumes>,
    /// Full-population iterations in the average.
    pub iterations_averaged: usize,
    pub stats: Option<ResultStats>,
    /// ACS B08301 for the region, which set the work-from-home target;
    /// `None` when it could not be read.
    #[serde(default)]
    pub work_from_home_acs: Option<crate::work_from_home::CommuteAcs>,
    /// What the constant adjustment did, in a run that made one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjustment: Option<crate::adjust::AdjustRecord>,
}

#[derive(Serialize, Deserialize)]
struct LoopState {
    iterations: Vec<IterationRecord>,
    /// The averaged volumes the next iteration's skims come from.
    volumes: Vec<PeriodVolumes>,
    /// Iterations in `volumes`, and whether they are full-population ones.
    averaged: usize,
    average_is_full: bool,
    /// What the last full-population iteration assigned, for the next
    /// convergence test.
    last_full_assigned: Option<Vec<PeriodVolumes>>,
    finished: bool,
    converged: bool,
    stats: Option<ResultStats>,
    #[serde(default)]
    work_from_home_acs: Option<crate::work_from_home::CommuteAcs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adjustment: Option<crate::adjust::AdjustRecord>,
}

/// The share of households iteration `k` (from 1) simulates: the warm-up
/// shares in order, then everyone; the last iteration allowed is always
/// everyone.
pub fn sample_share(opts: &FeedbackOptions, k: usize) -> f64 {
    if k >= opts.max_iterations {
        return 1.0;
    }
    opts.sample_shares
        .get(k - 1)
        .copied()
        .unwrap_or(1.0)
        .min(1.0)
}

/// Keep a partial sample distinct from zero or the full population.
pub fn sample_percent(share: f64) -> String {
    let p = share * 100.0;
    if p > 0.0 && p < 0.01 {
        return "<0.01".into();
    }
    if p > 99.99 && p < 100.0 {
        return ">99.99".into();
    }
    format!("{p:.2}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// The schedule in words, for the run's notices.
pub fn schedule_text(opts: &FeedbackOptions) -> String {
    (1..=opts.max_iterations)
        .map(|k| {
            let s = sample_share(opts, k);
            if s < 1.0 {
                format!("iteration {k}: {} percent (warm-up)", sample_percent(s))
            } else {
                format!("iteration {k}: every household")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn iter_dir(ctx: &RunContext<'_>, k: usize) -> PathBuf {
    ctx.paths.work.join(format!("iteration_{k}"))
}

pub fn feedback_stage(
    ctx: &mut RunContext<'_>,
    st: &mut RegionState,
    resumed_stage: bool,
) -> Result<()> {
    let stage = Stage::FeedbackLoop;
    let state_file = ctx.paths.work.join("feedback").join("state.json");
    let mut ls: LoopState = if ctx.opts.resume && state_file.is_file() {
        read_json(&state_file)?
    } else {
        LoopState::empty()
    };
    if resumed_stage && !ls.finished {
        return Err(RunError::stage(
            stage,
            "the loop's saved state is incomplete",
        ));
    }
    let net = st.network.take().expect("network");
    let zm = st.zone_model.take().expect("zone model");
    let xm = st.station_model.take();
    let mut skims = st.skims.take().expect("skims");
    let result = run_loop(
        ctx,
        st,
        &net,
        &zm,
        xm.as_ref(),
        &mut skims,
        &mut ls,
        &state_file,
    );
    st.network = Some(net);
    st.zone_model = Some(zm);
    st.station_model = xm;
    st.skims = Some(skims);
    st.students_recoded = result?;
    st.feedback = Some(ls.into_result());
    Ok(())
}

impl LoopState {
    fn empty() -> LoopState {
        LoopState {
            iterations: Vec::new(),
            volumes: Vec::new(),
            averaged: 0,
            average_is_full: false,
            last_full_assigned: None,
            finished: false,
            converged: false,
            stats: None,
            work_from_home_acs: None,
            adjustment: None,
        }
    }

    /// The loop with adjusted constants, starting where the loop with the
    /// borrowed constants ended: its iterations kept for the record (later
    /// ones are numbered after them), and its averaged volumes, so the first
    /// iteration reads the congested skims the constants were adjusted
    /// against. The first iteration with adjusted constants starts the
    /// average over, and convergence is tested only between iterations
    /// with adjusted constants.
    fn restart_after(borrowed: &LoopState) -> LoopState {
        LoopState {
            iterations: borrowed.iterations.clone(),
            volumes: borrowed.volumes.clone(),
            averaged: borrowed.averaged,
            average_is_full: false,
            last_full_assigned: None,
            finished: false,
            converged: false,
            stats: None,
            work_from_home_acs: borrowed.work_from_home_acs.clone(),
            adjustment: None,
        }
    }

    /// Average comparable assignments, keeping the latest full result
    /// separately for comparison with the next full iteration.
    fn update_volumes(&mut self, new_vols: Vec<PeriodVolumes>, full: bool) {
        if self.volumes.is_empty() || full != self.average_is_full {
            self.volumes = new_vols.clone();
            self.averaged = 1;
        } else {
            self.averaged += 1;
            let w = 1.0 / self.averaged as f64;
            for (a, n) in self.volumes.iter_mut().zip(&new_vols) {
                a.average_in(n, w);
            }
        }
        self.average_is_full = full;
        self.last_full_assigned = full.then_some(new_vols);
    }

    fn into_result(self) -> FeedbackResult {
        // The adjusted loop starts its own comparison. An earlier phase
        // cannot supply a second full iteration in the reported phase.
        let tested = self
            .iterations
            .last()
            .is_some_and(|r| r.volume_change_percent.is_some() && r.skim_change_percent.is_some());
        FeedbackResult {
            iterations: self.iterations,
            converged: self.converged,
            convergence_tested: tested,
            volumes: self.volumes,
            iterations_averaged: self.averaged,
            stats: self.stats,
            work_from_home_acs: self.work_from_home_acs,
            adjustment: self.adjustment,
        }
    }
}

/// What a finished loop left (`work/feedback/state.json` in a run folder),
/// for a job that reads a run folder without running the model again.
pub fn read_saved_result(state_file: &std::path::Path) -> Result<FeedbackResult> {
    let ls: LoopState = read_json(state_file)?;
    if !ls.finished {
        return Err(RunError::stage(
            Stage::FeedbackLoop,
            "the feedback loop in this run folder did not finish",
        ));
    }
    Ok(ls.into_result())
}

/// Road skim times at one iteration's own assigned volumes, by period.
fn skim_times_at(
    net: &tm_roadnet::RoadNetwork,
    zm: &tm_roadnet::ZoneModel,
    vols: &[PeriodVolumes],
) -> std::result::Result<Vec<Vec<f64>>, String> {
    let times = assign::period_link_times(net, vols)?;
    Ok(assign::car_skims(zm, &times)?
        .into_iter()
        .map(|c| crate::skims::clean_car(c).time_min)
        .collect())
}

/// Mean drive time over the periods, minutes, between every zone and
/// station of `am`, at the link times of `vols` (free flow when there are
/// none yet): what the external and truck gravity models read.
fn mean_times(
    net: &tm_roadnet::RoadNetwork,
    am: &tm_roadnet::ZoneModel,
    vols: &[PeriodVolumes],
) -> std::result::Result<Vec<f64>, String> {
    if vols.is_empty() {
        return am
            .free_flow_skims()
            .map(|s| s.time_min)
            .map_err(|e| e.to_string());
    }
    let mut sum: Vec<f64> = Vec::new();
    for (p, v) in vols.iter().enumerate() {
        let t = am
            .car_skims(&assign::link_times(net, v, p)?)
            .map_err(|e| e.to_string())?;
        if sum.is_empty() {
            sum = t.time_min;
        } else {
            for (a, b) in sum.iter_mut().zip(&t.time_min) {
                *a += b;
            }
        }
    }
    let k = vols.len() as f64;
    Ok(sum.into_iter().map(|x| x / k).collect())
}

/// Count vehicles before assignment consumes the matrices. Passenger car
/// equivalents affect congestion only. Stations are part of the matrix stride.
fn demand_totals(classes: &[tm_roadnet::VehicleClass], width: usize) -> (f64, f64) {
    let total = classes.iter().map(|c| c.trips.iter().sum::<f64>()).sum();
    let within = classes
        .iter()
        .map(|c| c.trips.iter().step_by(width + 1).sum::<f64>())
        .sum();
    (total, within)
}

/// Vehicle trips for one iteration's assignment: the resident classes, less
/// the work-tour travel of workers LODES places outside the region and the
/// residents' share of non-work trips across the edge (see
/// [`crate::external::nonwork_removal`]), on the `N x N` grid of zones and
/// stations, then the external and truck classes.
/// Returns the classes by period, the record, and the components.
#[allow(clippy::type_complexity)]
fn iteration_demand(
    resident: Vec<Vec<tm_roadnet::VehicleClass>>,
    ext: Option<&crate::external::ExternalSetup>,
    tables: Option<&[tm_core::table::Table]>,
    times: &dyn Fn() -> std::result::Result<Vec<f64>, String>,
    z: usize,
) -> std::result::Result<
    (
        Vec<Vec<tm_roadnet::VehicleClass>>,
        Option<ExternalRecord>,
        Vec<crate::external::Component>,
    ),
    String,
> {
    let Some(e) = ext else {
        return Ok((resident, None, Vec::new()));
    };
    let n = e.size();
    let tables = tables.ok_or("the iteration kept no tables to find work tours in")?;
    let removal = crate::external::work_tour_removal(tables, &e.out_share, z, &e.period_hours)?;
    let index = |label: &str| {
        e.period_hours
            .iter()
            .position(|(l, _)| l == label)
            .ok_or_else(|| format!("the pack's trip matrices have no period {label}"))
    };
    let (comps, unplaced) = crate::external::components(e, &times()?);
    let per = crate::external::by_period(&comps, &e.period_hours, n);
    let (nonwork, nonwork_rec) = crate::external::nonwork_removal(
        tables,
        &crate::external::nonwork_crossing_ends(&comps, z, n),
        crate::external::factors::NONWORK_RESIDENT_SHARE,
        z,
        &e.period_hours,
    )?;
    let mut removed = 0.0;
    let mut removed_nonwork = 0.0;
    let mut out = Vec::with_capacity(resident.len());
    for (p, classes) in resident.into_iter().enumerate() {
        let k = index(PERIODS[p])?;
        let mut v = Vec::new();
        for (c, mut vc) in classes.into_iter().enumerate() {
            let mut grid = vec![0.0; n * n];
            for i in 0..z {
                for j in 0..z {
                    let r = removal[k][c][i * z + j];
                    let a = vc.trips[i * z + j];
                    let kept = (a - r).max(0.0);
                    removed += a - kept;
                    // The non-work share comes out of what the work
                    // removal leaves.
                    let rn = nonwork[k][c][i * z + j];
                    let left = (kept - rn).max(0.0);
                    removed_nonwork += kept - left;
                    grid[i * n + j] = left;
                }
            }
            vc.trips = grid;
            v.push(vc);
        }
        for (c, (name, pce)) in crate::external::CLASSES.iter().enumerate() {
            v.push(tm_roadnet::VehicleClass {
                name: (*name).to_string(),
                pce: *pce,
                trips: per[k][c].clone(),
            });
        }
        out.push(v);
    }
    let names = assign::all_class_names();
    let by_class: Vec<(String, f64)> = names
        .iter()
        .enumerate()
        .map(|(c, name)| {
            let t: f64 = out.iter().map(|cs| cs[c].trips.iter().sum::<f64>()).sum();
            ((*name).to_string(), t)
        })
        .collect();
    let rec = ExternalRecord {
        components: crate::external::totals(&comps),
        station_trip_ends: crate::external::audit::station_demand(&out, z, n)?,
        vehicle_trips_by_class: by_class,
        park_ride: None,
        resident_vehicle_trips_removed: removed,
        resident_nonwork_removal: crate::external::NonworkRemoval {
            asked: nonwork_rec.asked,
            removed: removed_nonwork,
        },
        unplaced,
    };
    Ok((out, Some(rec), comps))
}

/// Writes `results/external_trips.csv` (crossing the boundary) and
/// `results/truck_trips.csv` (trucks and commercial vehicles inside it).
fn write_external_tables(
    ctx: &RunContext<'_>,
    e: &crate::external::ExternalSetup,
    comps: &[crate::external::Component],
) -> Result<()> {
    let (inside, crossing): (Vec<&crate::external::Component>, Vec<_>) =
        comps.iter().partition(|c| c.name.starts_with("internal_"));
    let status = ctx.model_status.as_str();
    crate::context::write_file(
        &ctx.paths.results.join("external_trips.csv"),
        crate::external::trips_csv(&crossing, &e.period_hours, e.size(), status),
    )?;
    crate::context::write_file(
        &ctx.paths.results.join("truck_trips.csv"),
        crate::external::trips_csv(&inside, &e.period_hours, e.size(), status),
    )?;
    crate::context::write_file(
        &ctx.paths.results.join("external_stations.csv"),
        crate::external::stations_csv(e, status),
    )
}

fn check_population_inputs(ctx: &mut RunContext<'_>) -> Result<()> {
    use tm_abm::input_checker::{Profile, check_inputs};
    use tm_abm::pack::Pack;
    let start = Instant::now();
    ctx.step("Check household, person and land use records", 0, 1);
    let dirs = demand::config_dirs(
        &ctx.opts.pack_dir,
        &ctx.paths.configs_override(),
        None,
        &crate::options::pack_options(ctx.opts),
    )?;
    let err = |e| {
        RunError::stage(
            Stage::FeedbackLoop,
            format!("The generated input tables failed their consistency check. {e}"),
        )
    };
    let config = Pack::open(&ctx.opts.pack_dir)
        .and_then(|pack| pack.config_with_overrides(&dirs))
        .map_err(err)?;
    let report =
        check_inputs(&config, &[&ctx.paths.inputs], Profile::SynthesizedRegion).map_err(err)?;
    if !report.passed() {
        let path = ctx.paths.work.join("input_errors.json");
        write_json(&path, &report)?;
        let issue = report
            .issues
            .iter()
            .find(|i| i.severity == tm_abm::input_checker::Severity::Error)
            .expect("an unsuccessful check has an error");
        return Err(RunError::stage(
            Stage::FeedbackLoop,
            format!(
                "The generated {} table failed {}. {}. See work/input_errors.json for all findings.",
                issue.table, issue.rule, issue.message
            ),
        ));
    }
    ctx.info("regional-input-check", "Before sampling, the model checked household and person identifiers, home zones, household size, worker counts, zone population, household totals and employment by sector. Group quarters count toward population and do not count as housing units. This check verifies consistency among model inputs. It does not measure local accuracy.");
    ctx.time_step(
        None,
        "check_population_inputs",
        start.elapsed().as_secs_f64(),
    );
    Ok(())
}

/// With the vehicles option on, writes `vehicle_type_choice.yaml` in the
/// override folder with the region's constants (see
/// [`crate::vehicles::regional_constants`]), raises a notice for each, and
/// returns the change for the run's list of changes to the donor model.
/// With it off, makes sure no such file is there.
fn write_vehicle_override(ctx: &mut RunContext<'_>, st: &RegionState) -> Result<Option<String>> {
    let file = ctx
        .paths
        .configs_override()
        .join("vehicle_type_choice.yaml");
    if !ctx.opts.vehicles {
        if file.exists() {
            std::fs::remove_file(&file).map_err(|e| RunError::io(&file, e))?;
        }
        return Ok(None);
    }
    let pop = st.population.as_ref().expect("population");
    let c = crate::vehicles::regional_constants(pop.persons, pop.acs_year);
    crate::context::write_file(&file, crate::vehicles::override_yaml(&c))?;
    for (name, value, source) in [
        ("CBSA", c.cbsa.clone(), &c.cbsa_source),
        ("MSA_POP", c.msa_pop.to_string(), &c.msa_pop_source),
        (
            "CHARGERS_PER_CAP",
            c.chargers_per_cap.to_string(),
            &c.chargers_per_cap_source,
        ),
    ] {
        ctx.warning(
            "vehicles-regional-constants",
            format!("Household vehicles, {name} {value}: {source}"),
        );
    }
    Ok(Some(format!(
        "vehicle_type_choice.yaml: inherit_settings True, with CONSTANTS CBSA {}, MSA_POP {}, and CHARGERS_PER_CAP {} for this region in place of the option's Bay Area values (SFO, 3320000, 0.000721205)",
        c.cbsa, c.msa_pop, c.chargers_per_cap
    )))
}

/// Runs the loop. Returns the students recoded before the first iteration
/// (segment, persons), for the list of changes.
#[allow(clippy::too_many_arguments)]
fn run_loop(
    ctx: &mut RunContext<'_>,
    st: &RegionState,
    net: &tm_roadnet::RoadNetwork,
    zm: &tm_roadnet::ZoneModel,
    xm: Option<&tm_roadnet::ZoneModel>,
    skims: &mut crate::skims::SkimSet,
    ls: &mut LoopState,
    state_file: &std::path::Path,
) -> Result<Vec<(String, usize)>> {
    let opts = ctx.opts.feedback.clone();
    let shadow = demand::RUN_SHADOW_PRICING;
    // The share of workers at home, from the ACS release of the population.
    let pop_year = st.population.as_ref().expect("population").acs_year;
    let mut s = ctx.session(false)?;
    let wfh_acs = crate::work_from_home::read_commute_acs(&mut s, st.region(), pop_year);
    ctx.take_ledger(&mut s);
    ls.work_from_home_acs = wfh_acs.as_ref().ok().cloned();
    let wfh_target = match &wfh_acs {
        Ok(a) => {
            ctx.info("work-from-home", crate::work_from_home::target_text(a));
            Some(a.work_from_home_share().0)
        }
        Err(e) => {
            ctx.warning(
                "work-from-home",
                format!(
                    "Work from home: ACS table {} could not be read from the data cache ({e}), so the work-from-home step has no target share and runs once with the constant of ActivitySim's MWCOG example, which puts about 8 percent of workers at home in ActivitySim's own example region; the share it gives this region is reported after the loop and is not checked against local data.",
                    crate::work_from_home::TABLE
                ),
            );
            None
        }
    };
    // The override folder (written once; same bytes every time).
    let changes = demand::write_overrides(
        &ctx.paths.configs_override(),
        &ctx.opts.pack_dir,
        ctx.opts.seed,
        &shadow,
        wfh_target,
        ctx.opts.explicit_error_terms,
    )?;
    let mut changes = changes;
    if let Some(c) = write_vehicle_override(ctx, st)? {
        changes.push(c);
    }
    if ctx.opts.school_escorting {
        crate::school_escorting::write_override(&ctx.opts.pack_dir, &ctx.paths.configs_override())?;
        changes.push(crate::school_escorting::CORRECTION.into());
        ctx.info("school-escorting", crate::school_escorting::TEXT);
    }
    // Read the complete generated inputs once, with the same settings
    // used by the demand run, before any sampling or student recoding.
    check_population_inputs(ctx)?;
    for c in &changes {
        ctx.info(
            "donor-settings",
            format!("Run setting changed from the pack: {c}."),
        );
    }
    if ctx.opts.telecommute {
        ctx.info(
            "telecommute-frequency",
            format!(
                "Telecommute frequency is on: the demand model searches the pack's options/telecommute_frequency/with_work_from_home, options/telecommute_frequency, and options/work_from_home, in that order, before configs/. {}",
                crate::options::TELECOMMUTE_TEXT
            ),
        );
    }
    if ctx.opts.vehicles {
        ctx.info(
            "vehicles",
            format!(
                "Household vehicles are on: the demand model searches the pack's options/vehicles/with_work_from_home, options/vehicles, and options/work_from_home, in that order, before configs/. {}",
                crate::vehicles::TEXT
            ),
        );
        ctx.info("vehicles-batches", crate::vehicles::BATCH_NOTE);
    }
    if ctx.opts.explicit_error_terms {
        ctx.info(
            "explicit-error-terms",
            format!(
                "Explicit error terms are on. {} {}",
                crate::options::EXPLICIT_ERROR_TERMS_TEXT,
                crate::options::EXPLICIT_ERROR_TERMS_LOGSUM_NOTE
            ),
        );
    }
    ctx.info(
        "vehicle-trips",
        "Vehicle trips come from the pack's trip matrices (write_trip_matrices.yaml): drive-alone person trips count once, shared ride 2 trips are divided by OCC_SHARED2 2.0, and shared ride 3+ trips by OCC_SHARED3 3.33, each times the tour's participants. MTC's own Travel Model One divides shared ride 3+ trips by 3.25 (model-files/scripts/assign/HwyAssign.job, line 288, read 2026-11-15); the run follows the pack. Three resident auto classes (drive alone, shared ride 2, shared ride 3+) each count as one passenger car equivalent. Park-and-ride road legs load separately where available. Walk, bicycle, transit passenger travel and taxi and ride-hail trips have no separate road demand. A vehicle trip that starts and ends in the same zone loads no link, and travel on zone connectors is not counted in assigned vehicle miles; the summary gives the share.",
    );
    ctx.info(
        "assignment",
        format!(
            "Each period is assigned to user equilibrium with biconjugate Frank-Wolfe, to Travel Model One's relative gaps (0.003 for EA and EV, 0.0005 for AM, MD, and PM) or {} iterations, whichever comes first. Travel Model One's own script runs Cube's standard equilibrium assignment (its faster setting, enhance = 2, is commented out at HwyAssign.job line 184); both methods solve for the same equilibrium, and the run uses the faster one. Period capacity is hourly capacity times the period's hours as Travel Model One sets them: EA 3, AM 4, MD 5, PM 4, EV 8 (model-files/scripts/assign/HwyAssign.job, \"the number of hours represented in the assignment\", read 2026-11-15).",
            opts.assignment_max_iterations
        ),
    );
    ctx.info(
        "household-sample",
        format!(
            "The loop warms up on a sample of households and then runs every household. Schedule, up to {} iterations: {}. A warm-up iteration's trip matrices are expanded by its sample rate, and its only job is to give the first full-population iteration congested road times at a fraction of the cost. Travel Model One samples too (15, 30, and 50 percent in its RunModel.bat, read 2026-11-15) and averages every iteration's volumes with equal weight; with about 2.7 million households its samples carry little sampling error. A county of 40,000 to 80,000 households does not have that room, so here the first full-population iteration starts the average of link volumes over, and reported volumes hold no sampled iteration. The sample is the same households in every run with the same seed, and smaller samples nest inside larger ones.",
            opts.max_iterations,
            schedule_text(&opts)
        ),
    );
    ctx.info(
        "convergence-measure",
        format!(
            "Convergence is measured between two successive full-population iterations, on what each one assigned and not on the average: the sum of absolute differences in link volumes over the earlier iteration's total, and the same for road skim times at each iteration's own volumes, across the five periods. The loop stops when both are below {} percent and all five assignments meet their relative gap targets, or at its iteration cap. (The change in an average of k iterations is the raw change divided by k, which falls below any threshold as k grows, so it is not used.) The reported link volumes average the final series of consecutive iterations that included every household.",
            opts.converge_percent
        ),
    );
    ctx.info(
        "parallel-households",
        format!(
            "The demand model runs in parallel engine instances. In school and workplace location choice under the ctramp method, each shadow pricing pass runs on batches of {} persons, while one engine keeps the shadow prices and measures the fit over every chooser; the simulation method's passes run in one engine. The {} later model steps run on batches of about {} households, by household ID (a last batch under half that size joins the one before it). Every household, person, tour, and trip draws from its own random streams, so the batched run makes the same choices as one engine running everyone: every ID, every count of rows, and every chosen zone, time, mode, and frequency is the same at any batch size and any thread count. One kind of value is not always identical between batch sizes: a logsum can differ in its last binary digit, because the engine adds the terms of a sampled choice in an order that depends on the widest sample in the batch (as ActivitySim does). That difference is about one part in ten quadrillion; it could change a choice only where a random draw falls within that distance of a probability boundary, and none did in the comparisons run (ActivitySim's example, and a county). One of the donor's specs reads across households: stop frequency looks up a household's count of shopping and maintenance tours by person ID (stop_frequency_annotate_tours_preprocessor.csv, num_hh_shop_tours and num_hh_maint_tours), so a person whose ID is also a household's ID reads that other household. Where no person's ID is a household's ID, the lookup finds nothing in any batching, as ActivitySim would on the same inputs. The run checks this before it batches and, if any person would read a household in another batch, runs every household in one batch and says so. Batch sizes are part of the run's settings; the thread count is not, and does not change results.{}",
            opts.choosers_per_chunk,
            24 + 2 * usize::from(ctx.opts.vehicles)
                + usize::from(ctx.opts.telecommute)
                + usize::from(ctx.opts.school_escorting),
            opts.households_per_chunk,
            if ctx.opts.vehicles {
                " With household vehicles on, one more value can differ between batch sizes in its last binary digit: the operating cost mode choice reads, which is averaged over the batch's vehicles (see the vehicles-batches notice). In ActivitySim's example with the option on, batches of about 1,666 households made every choice one engine made."
            } else {
                ""
            }
        ),
    );
    // Skims as the averaged volumes left them, before the seam reads them
    // (a resumed loop).
    set_skims_from(net, zm, skims, ls)?;
    // Seam: students with no school of their kind in the region (see
    // crate::seams). Done once, before the first iteration.
    let recoded = crate::seams::students_without_school(ctx, skims)?;
    if !ctx.opts.adjust_constants {
        iterate(
            ctx,
            st,
            net,
            zm,
            xm,
            skims,
            ls,
            state_file,
            &opts,
            Phase::Only,
        )?;
        report_loop(ctx, ls, Phase::Only);
        return Ok(recoded);
    }

    // Plan level 3 (see crate::adjust): the loop with the borrowed
    // constants, the adjustment against its final congested skims, and the
    // loop again with the adjusted constants.
    let borrowed_file = state_file.with_file_name("state_borrowed.json");
    let mut borrowed = if ctx.opts.resume && borrowed_file.is_file() {
        read_json(&borrowed_file)?
    } else {
        LoopState::empty()
    };
    iterate(
        ctx,
        st,
        net,
        zm,
        xm,
        skims,
        &mut borrowed,
        &borrowed_file,
        &opts,
        Phase::Borrowed,
    )?;
    report_loop(ctx, &borrowed, Phase::Borrowed);
    let mut record = crate::adjust::adjust_stage(ctx, st, skims)?;
    if ls.iterations.is_empty() {
        *ls = LoopState::restart_after(&borrowed);
    }
    let again = crate::adjust::loop_options(&opts, borrowed.iterations.len());
    iterate(
        ctx,
        st,
        net,
        zm,
        xm,
        skims,
        ls,
        state_file,
        &again,
        Phase::Adjusted,
    )?;
    crate::adjust::finish(ctx, st, &mut record)?;
    ls.adjustment = Some(record);
    write_json(state_file, ls)?;
    report_loop(ctx, ls, Phase::Adjusted);
    Ok(recoded)
}

/// Sets the road skims to the congested times of a loop's averaged volumes,
/// when it has any.
fn set_skims_from(
    net: &tm_roadnet::RoadNetwork,
    zm: &tm_roadnet::ZoneModel,
    skims: &mut crate::skims::SkimSet,
    ls: &LoopState,
) -> Result<()> {
    if !ls.volumes.is_empty() {
        let times = assign::period_link_times(net, &ls.volumes)
            .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
        let car =
            assign::car_skims(zm, &times).map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
        skims.set_car(car);
    }
    Ok(())
}

/// Runs the loop's iterations until it converges or reaches its cap,
/// saving its state after each iteration. `phase` [`Phase::Borrowed`] is
/// the first loop of a run that adjusts its constants: it writes no result
/// tables, because the loop with adjusted constants writes them.
#[allow(clippy::too_many_arguments)]
fn iterate(
    ctx: &mut RunContext<'_>,
    st: &RegionState,
    net: &tm_roadnet::RoadNetwork,
    zm: &tm_roadnet::ZoneModel,
    xm: Option<&tm_roadnet::ZoneModel>,
    skims: &mut crate::skims::SkimSet,
    ls: &mut LoopState,
    state_file: &std::path::Path,
    opts: &FeedbackOptions,
    phase: Phase,
) -> Result<()> {
    let stage = Stage::FeedbackLoop;
    let z = skims.zones();
    // Skims as the averaged volumes left them.
    set_skims_from(net, zm, skims, ls)?;
    let pop = st.population.as_ref().expect("population");
    let start = ls.iterations.len() + 1;
    let drive = if !ls.finished && skims.drive_pairs.iter().any(|p| p.pairs_with_path > 0) {
        Some(crate::drive_access::Router::prepare(ctx, st)?)
    } else {
        None
    };
    for k in start..=opts.max_iterations {
        if ls.finished {
            break;
        }
        ctx.check_cancel()?;
        let t_iter = Instant::now();
        let last = k == opts.max_iterations;
        let share = sample_share(opts, k);
        let full = share >= 1.0;
        let dir = iter_dir(ctx, k);
        let data = dir.join("data");
        std::fs::create_dir_all(&data).map_err(|e| RunError::io(&data, e))?;
        if !full {
            let (n, rate) = demand::write_sample(
                &ctx.paths.inputs,
                &data,
                &pop.household_ids,
                share,
                ctx.opts.seed,
            )?;
            ctx.step(
                format!("iteration {k}: {n} households sampled (rate {rate:.4})"),
                0,
                1,
            );
        } else {
            for f in ["households.csv", "persons.csv"] {
                let p = data.join(f);
                if p.exists() {
                    std::fs::remove_file(&p).map_err(|e| RunError::io(&p, e))?;
                }
            }
        }
        let data_dirs = vec![data.clone(), ctx.paths.inputs.clone()];
        let prices_out = iter_dir(ctx, k + 1).join("data");
        // Tables are kept every iteration: the work tours of workers who
        // work outside the region are found in them.
        let keep = full || st.external.is_some();
        let run = demand::run_demand(ctx, skims, &data_dirs, k, &prices_out, keep)?;
        if run.batching.persons_reading_another_batch > 0 {
            ctx.warning(
                "batching",
                format!(
                    "{} persons have an ID that is also the ID of a household in another batch than their own. The donor's stop frequency spec looks up a household count by person ID, so batches would change those persons' choices; every household ran in one batch instead, which gives the answer ActivitySim would give on these inputs and takes longer.",
                    run.batching.persons_reading_another_batch
                ),
            );
        }

        if !run.batching.models_without_choosers.is_empty() {
            let list: Vec<String> = run
                .batching
                .models_without_choosers
                .iter()
                .map(|(m, n)| format!("{m} in {n} of {} batches", run.batching.batches))
                .collect();
            ctx.info(
                "models-without-choosers",
                format!(
                    "Iteration {k}: some batches of households had no one for a model to choose for, and the model was skipped there: {}. ActivitySim stops when a model has no chooser, which the whole population never meets and a batch can (a batch of one-person group-quarters households has no household for joint tours). The skipped model makes no choice and leaves those households what a full-population run gives them.",
                    list.join("; ")
                ),
            );
        }

        // Vehicle trips and assignment.
        let t_assign = Instant::now();
        let matrices = run
            .matrices
            .as_ref()
            .ok_or_else(|| RunError::stage(stage, "the demand run wrote no trip matrices"))?;
        let resident: Vec<_> = PERIODS
            .iter()
            .map(|p| assign::vehicle_trips(matrices, p, z))
            .collect::<std::result::Result<_, _>>()
            .map_err(|e| RunError::stage(stage, e))?;
        let am = xm.unwrap_or(zm);
        let ext = st.external.as_ref();
        let (mut demand_by_period, mut ext_rec, comps) = iteration_demand(
            resident,
            ext,
            run.tables.as_deref(),
            &|| mean_times(net, am, &ls.volumes),
            z,
        )
        .map_err(|e| RunError::stage(stage, format!("external and truck travel: {e}")))?;
        let access = if let Some(router) = &drive {
            ctx.step(
                format!("iteration {k}: routing park-and-ride vehicles"),
                0,
                1,
            );
            let setup = ext
                .ok_or_else(|| RunError::stage(stage, "missing boundary setup for drive access"))?;
            let tables = run
                .tables
                .as_deref()
                .ok_or_else(|| RunError::stage(stage, "missing trip table for drive access"))?;
            let legs = router.route(tables, &setup.out_share)?;
            legs.append(&mut demand_by_period, z, setup.size())?;
            let record = ext_rec.as_mut().expect("external demand has a record");
            record.vehicle_trips_by_class.push((
                crate::drive_access::CLASS.into(),
                legs.record.routed_vehicle_legs,
            ));
            record.park_ride = Some(legs.record.clone());
            Some(legs)
        } else {
            None
        };
        let pce: Vec<f64> = demand_by_period
            .first()
            .map(|cs| cs.iter().map(|c| c.pce).collect())
            .unwrap_or_default();
        let vt: Vec<_> = demand_by_period
            .iter()
            .map(|cs| demand_totals(cs, am.zones.len()))
            .collect();
        ctx.step(
            format!("iteration {k}: traffic assignment, five periods"),
            0,
            1,
        );
        let assigned = assign::assign_periods(
            am,
            demand_by_period,
            opts.assignment_max_iterations,
            ctx.opts.threads,
        )
        .map_err(|e| RunError::stage(stage, format!("assignment: {e}")))?;
        ctx.time_step(
            Some(k),
            "traffic_assignment",
            t_assign.elapsed().as_secs_f64(),
        );
        let new_vols: Vec<PeriodVolumes> = assigned
            .iter()
            .map(|a| PeriodVolumes::from_assignment(a, &pce))
            .collect();

        // Convergence: this full-population iteration's own assignment
        // against the previous one's.
        let t_skim = Instant::now();
        let (mut vol_change, mut skim_change) = (None, None);
        if full && let Some(prev) = &ls.last_full_assigned {
            let change = volume_change_percent(prev, &new_vols);
            if change.is_nan() {
                return Err(RunError::stage(
                    stage,
                    "The two assignments have different shapes or invalid link volumes.",
                ));
            }
            // A zero starting total has no percentage denominator. Leave the
            // comparison untested and take another iteration if possible.
            vol_change = change.is_finite().then_some(change);
            let before = skim_times_at(net, zm, prev).map_err(|e| RunError::stage(stage, e))?;
            let after = skim_times_at(net, zm, &new_vols).map_err(|e| RunError::stage(stage, e))?;
            let b: Vec<&[f64]> = before.iter().map(Vec::as_slice).collect();
            let a: Vec<&[f64]> = after.iter().map(Vec::as_slice).collect();
            let change = assign::change_percent(&b, &a);
            if !change.is_finite() {
                return Err(RunError::stage(
                    stage,
                    "The two road travel time tables have no valid percentage comparison.",
                ));
            }
            skim_change = Some(change);
        }
        let assignment: Vec<_> = assigned
            .iter()
            .zip(&vt)
            .map(|(a, &(v, within))| PeriodAssignmentRecord {
                period: a.period.clone(),
                vehicle_trips: v,
                intrazonal_vehicle_trips: Some(within),
                iterations: a.iterations,
                final_relative_gap: a.final_gap.is_finite().then_some(a.final_gap),
                converged: a.converged,
            })
            .collect();
        let converged = converged(vol_change, skim_change, opts.converge_percent, &assignment);

        ls.update_volumes(new_vols, full);
        let times =
            assign::period_link_times(net, &ls.volumes).map_err(|e| RunError::stage(stage, e))?;
        let car = assign::car_skims(zm, &times).map_err(|e| RunError::stage(stage, e))?;
        skims.set_car(car);
        ctx.time_step(
            Some(k),
            "averaging_and_skims",
            t_skim.elapsed().as_secs_f64(),
        );
        let rec = IterationRecord {
            iteration: k,
            sample_share: share,
            households_simulated: run.households,
            persons_simulated: run.persons,
            assignment,
            volume_change_percent: vol_change,
            volume_change_from_zero: vol_change.is_none() && skim_change.is_some(),
            skim_change_percent: skim_change,
            iterations_averaged: ls.averaged,
            shadow_pricing: run.shadow_pricing.clone(),
            segments_without_destination: run.empty_segments.clone(),
            households_skipped: run.skipped_households,
            batching: run.batching.clone(),
            converged,
            external: ext_rec,
            work_from_home: run.work_from_home.clone().map(Box::new),
            phase: phase.label(),
        };
        ctx.emit(RunEvent::Iteration(rec.clone()));
        ctx.time_step(Some(k), "iteration_total", t_iter.elapsed().as_secs_f64());
        ls.iterations.push(rec);
        let finished = converged || last;
        if finished {
            if phase != Phase::Borrowed {
                let tables = run
                    .tables
                    .ok_or_else(|| RunError::stage(stage, "the last iteration kept no tables"))?;
                let stats = crate::outputs::write_result_tables(ctx, st, skims, &tables)?;
                if let Some(e) = ext {
                    write_external_tables(ctx, e, &comps)?;
                }
                if let Some(legs) = access {
                    crate::context::write_file(
                        &ctx.paths.results.join(crate::drive_access::FILE),
                        legs.csv(&ctx.model_status),
                    )?;
                    ctx.info("park-ride-road-legs", crate::drive_access::METHOD);
                    if legs.record.unrouted_vehicle_legs > 0.0 {
                        ctx.warning("park-ride-road-legs", format!("{:.1} park-and-ride vehicle trips could not be routed. They contribute no road traffic.", legs.record.unrouted_vehicle_legs));
                    }
                }
                ls.stats = Some(stats);
            }
            ls.finished = true;
            ls.converged = converged;
        }
        write_json(state_file, ls)?;
        if finished {
            break;
        }
    }
    if !ls.finished {
        return Err(RunError::stage(
            stage,
            "the loop ended without a final iteration",
        ));
    }
    Ok(())
}

/// Sum of absolute differences between two iterations' assigned link
/// volumes (every period, class, and direction) over the earlier
/// iteration's total, percent. See [`assign::change_percent`] for zero and invalid inputs.
pub fn volume_change_percent(earlier: &[PeriodVolumes], later: &[PeriodVolumes]) -> f64 {
    if earlier.len() != later.len() {
        return f64::NAN;
    }
    let mut o: Vec<&[f64]> = Vec::new();
    let mut n: Vec<&[f64]> = Vec::new();
    for (a, b) in earlier.iter().zip(later) {
        if a.ab.len() != b.ab.len() || a.ba.len() != b.ba.len() {
            return f64::NAN;
        }
        for (x, y) in a.ab.iter().zip(&b.ab).chain(a.ba.iter().zip(&b.ba)) {
            o.push(x);
            n.push(y);
        }
    }
    assign::change_percent(&o, &n)
}

/// Print a percentage without rounding past the stopping threshold
/// or hiding a small positive change as zero.
pub fn displayed_change(value: f64, threshold: f64) -> String {
    let text = format!("{value:.2}");
    let rounded: f64 = text.parse().expect("numeric percentage");
    if (value < threshold) != (rounded < threshold) || (value > 0.0 && rounded == 0.0) {
        value.to_string()
    } else {
        text
    }
}

fn report_loop(ctx: &mut RunContext<'_>, ls: &LoopState, phase: Phase) {
    let own = phase.label();
    let mine: Vec<&IterationRecord> = ls.iterations.iter().filter(|r| r.phase == own).collect();
    let n = mine.len();
    let last = *mine.last().expect("at least one iteration");
    let full = mine
        .iter()
        .rev()
        .take_while(|r| r.sample_share >= 1.0)
        .count();
    let threshold = ctx.opts.feedback.converge_percent;
    let measures: Vec<String> = mine
        .iter()
        .map(|r| {
            if r.sample_share < 1.0 {
                format!(
                    "iteration {} used {} percent of households for warm-up",
                    r.iteration,
                    sample_percent(r.sample_share)
                )
            } else {
                match (r.volume_change_percent, r.skim_change_percent) {
                    (Some(v), Some(s)) => format!(
                        "iteration {} (every household) changed link volumes by {} percent and road travel times by {} percent from the previous iteration",
                        r.iteration, displayed_change(v, threshold), displayed_change(s, threshold)
                    ),
                    (None, Some(s)) if r.volume_change_from_zero => format!(
                        "iteration {} added traffic after an iteration with zero assigned traffic, so no percentage change in volume is available. Road travel times changed by {} percent",
                        r.iteration, displayed_change(s, threshold)
                    ),
                    _ => format!(
                        "iteration {} (every household) had no comparable preceding iteration",
                        r.iteration
                    ),
                }
            }
        })
        .collect();
    if !last.assignment_converged() {
        let failed: Vec<String> = last
            .assignment
            .iter()
            .enumerate()
            .filter(|(p, a)| !met_gap(a, *p))
            .map(|(p, a)| {
                format!(
                    "{} ({} iterations, gap {}, target {})",
                    a.period,
                    a.iterations,
                    a.final_relative_gap
                        .map_or_else(|| "not measured".to_string(), |g| g.to_string()),
                    assign::RELATIVE_GAP[p]
                )
            })
            .collect();
        ctx.warning("assignment-convergence", format!(
            "In iteration {}, these periods missed their traffic assignment targets. {}. Road volumes and congestion estimates may change with more assignment iterations.",
            last.iteration, failed.join(", ")));
    }
    let head = if last.volume_change_from_zero {
        format!(
            "The run reached its cap of {n} iterations. The previous assignment had no traffic, so the model could not test convergence."
        )
    } else if full < 2 {
        format!(
            "After {n} iterations the run ended without two successive iterations on every household. The model could not test convergence at the end of the run. Allow more iterations (--max-iterations) to test it."
        )
    } else if ls.converged {
        format!(
            "The loop converged in {n} iterations. The final {full} iterations included every household. Link volumes and road travel times each changed by less than {threshold} percent. All five periods met their assignment gap targets in the last iteration."
        )
    } else if last.feedback_stable(threshold) {
        format!(
            "Link volumes and road travel times changed by less than {threshold} percent. The run stopped at {n} iterations without converging because one or more periods missed their assignment targets."
        )
    } else {
        format!(
            "The loop reached its cap of {n} iterations without converging. Link volumes or road travel times changed by at least {threshold} percent between the last two iterations on every household."
        )
    };
    let text = format!(
        "{head} By iteration: {}. Reported link volumes are the average of the {} full-population iteration(s).",
        measures.join("; "),
        ls.averaged
    );
    let text = match phase {
        Phase::Only => text,
        Phase::Borrowed => format!(
            "With the borrowed constants, before the adjustment: {} Its results are not reported; its final congested skims are what the constants were adjusted against.",
            text.replace(
                " Reported link volumes are the average of the",
                " Its link volumes are the average of the"
            )
        ),
        Phase::Adjusted => format!(
            "With the adjusted constants, the loop run again from the congested skims of the loop with the borrowed constants: {text}"
        ),
    };
    let topic = if phase == Phase::Borrowed {
        "feedback-borrowed-constants"
    } else {
        "feedback"
    };
    if ls.converged {
        ctx.info(topic, text);
    } else {
        ctx.warning(topic, text);
    }
    if phase == Phase::Borrowed {
        return;
    }
    for s in &last.shadow_pricing {
        ctx.info("location-fit", s.text.clone());
    }
    if let Some(w) = &last.work_from_home {
        let text = crate::work_from_home::result_text(w);
        if w.target.is_some() && !w.reached {
            ctx.warning("work-from-home", text);
        } else {
            ctx.info("work-from-home", text);
        }
    }
    if !last.shadow_pricing.is_empty() {
        ctx.info(
            "location-fit-measure",
            demand::fit_measure_note(&last.shadow_pricing),
        );
    }
    for (model, seg, persons) in &last.segments_without_destination {
        ctx.warning(
            "students-outside",
            format!(
                "{persons} persons in the {seg} segment of {model} have no zone in the region with a positive size term, so they get no usual location in the region (zone -1)."
            ),
        );
    }
    if last.households_skipped > 0 {
        ctx.warning(
            "households-skipped",
            format!(
                "{} households were dropped after a choice with no available alternative (skip_failed_choices).",
                last.households_skipped
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(max: usize, shares: &[f64]) -> FeedbackOptions {
        FeedbackOptions {
            max_iterations: max,
            sample_shares: shares.to_vec(),
            ..FeedbackOptions::default()
        }
    }

    #[test]
    fn the_schedule_warms_up_and_then_runs_everyone() {
        let o = FeedbackOptions::default();
        let shares: Vec<f64> = (1..=o.max_iterations)
            .map(|k| sample_share(&o, k))
            .collect();
        assert!(
            shares[0] < 1.0,
            "the default starts with a warm-up: {shares:?}"
        );
        let full = shares.iter().filter(|s| **s >= 1.0).count();
        assert!(
            full >= 2,
            "the default leaves at least two full-population iterations, so convergence can be tested: {shares:?}"
        );
        // The last iteration allowed always runs everyone.
        let o = options(2, &[0.25, 0.5, 0.75]);
        assert_eq!(sample_share(&o, 1), 0.25);
        assert_eq!(sample_share(&o, 2), 1.0);
        // No warm-up: everyone from the start.
        let o = options(3, &[]);
        assert_eq!(sample_share(&o, 1), 1.0);
        assert!(
            schedule_text(&options(3, &[0.25]))
                .starts_with("iteration 1: 25 percent (warm-up), iteration 2: every household")
        );
    }

    fn volumes(v: &[f64]) -> Vec<PeriodVolumes> {
        vec![PeriodVolumes {
            ab: vec![v.to_vec()],
            ba: vec![vec![0.0; v.len()]],
            pce: Vec::new(),
        }]
    }

    #[test]
    fn a_sample_interrupts_both_the_full_average_and_the_comparison() {
        let mut state = LoopState::empty();
        state.update_volumes(volumes(&[100.0]), true);
        state.update_volumes(volumes(&[30.0]), false);
        assert!(state.last_full_assigned.is_none());
        assert_eq!(state.averaged, 1);
        assert_eq!(state.volumes, volumes(&[30.0]));
        state.update_volumes(volumes(&[50.0]), false);
        assert_eq!(state.averaged, 2);
        assert_eq!(state.volumes, volumes(&[40.0]));
        state.update_volumes(volumes(&[80.0]), true);
        assert_eq!(state.averaged, 1);
        assert_eq!(state.volumes, volumes(&[80.0]));
        state.update_volumes(volumes(&[100.0]), true);
        assert_eq!(state.averaged, 2);
        assert_eq!(state.volumes, volumes(&[90.0]));
        assert_eq!(state.last_full_assigned, Some(volumes(&[100.0])));

        let mut adjusted = LoopState::restart_after(&state);
        assert!(adjusted.last_full_assigned.is_none());
        // Initial times still come from the prior phase.
        assert_eq!(adjusted.volumes, volumes(&[90.0]));
        adjusted.update_volumes(volumes(&[20.0]), true);
        assert_eq!(adjusted.averaged, 1);
        assert_eq!(adjusted.volumes, volumes(&[20.0]));
    }

    #[test]
    fn convergence_is_measured_on_what_was_assigned() {
        // Two full-population iterations assign the same volumes: no change,
        // whatever the iteration number.
        let a = volumes(&[100.0, 300.0]);
        assert_eq!(volume_change_percent(&a, &a), 0.0);
        // 10 and 30 vehicles moved of 400: 10 percent, not 10 / k.
        let b = volumes(&[110.0, 270.0]);
        assert_eq!(volume_change_percent(&a, &b), 10.0);
    }

    #[test]
    fn new_traffic_on_previously_empty_roads_is_not_stable() {
        let zero = volumes(&[0.0, 0.0]);
        let changed = volumes(&[0.0, 20.0]);
        assert_eq!(volume_change_percent(&zero, &zero), 0.0);
        let v = volume_change_percent(&zero, &changed);
        assert_eq!(v, f64::INFINITY);
        assert!(!stable_changes(Some(v), Some(0.1), 2.0));
        assert!(!stable_changes(None, Some(0.1), 2.0));
        assert_eq!(volume_change_percent(&changed, &zero), 100.0);
    }

    #[test]
    fn avoid_comparing_incompatible_or_invalid_assignments() {
        let old = volumes(&[10.0]);
        for bad in [volumes(&[10.0, 20.0]), volumes(&[f64::INFINITY]), vec![]] {
            assert!(volume_change_percent(&old, &bad).is_nan());
        }
        assert!(assign::change_percent(&[&[f64::NAN]], &[&[10.0]]).is_nan());
        assert!(assign::change_percent(&[&[1.0]], &[]).is_nan());
    }

    #[test]
    fn displayed_sample_keeps_a_partial_run_distinct() {
        assert_eq!(sample_percent(0.00001), "<0.01");
        assert_eq!(sample_percent(0.25), "25");
        assert_eq!(sample_percent(0.999), "99.9");
        assert_eq!(sample_percent(0.99999), ">99.99");
        assert_eq!(sample_percent(1.0), "100");
    }

    #[test]
    fn a_displayed_change_agrees_with_the_stopping_test() {
        assert_eq!(displayed_change(1.999, 2.0), "1.999");
        assert_eq!(displayed_change(0.001, 2.0), "0.001");
        assert_eq!(displayed_change(2.0, 2.0), "2.00");
        assert_eq!(displayed_change(2.003, 2.002), "2.003");
        assert_eq!(displayed_change(0.0, 2.0), "0.00");
    }

    #[test]
    fn only_finite_nonnegative_changes_can_meet_a_finite_target() {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
            assert!(!stable_changes(Some(invalid), Some(0.1), 2.0));
            assert!(!stable_changes(Some(0.1), Some(invalid), 2.0));
            assert!(!stable_changes(Some(0.1), Some(0.1), invalid));
        }
        assert!(!stable_changes(Some(2.0), Some(0.0), 2.0));
        assert!(stable_changes(Some(1.999), Some(0.0), 2.0));
    }

    #[test]
    fn road_trip_totals_include_all_classes_and_isolate_diagonal_cells() {
        let class = |name: &str, pce, trips| tm_roadnet::VehicleClass {
            name: name.into(),
            pce,
            trips,
        };
        // Two internal zones and one station. Keep fractional occupancy
        // weights and count a truck once, even when its PCE is two.
        let demand = [
            class("car", 1.0, vec![0.25, 1., 2., 3., 0.5, 4., 5., 6., 0.]),
            class("truck", 2.0, vec![8., 0., 0., 0., 1., 0., 0., 3., 0.]),
        ];
        assert_eq!(demand_totals(&demand, 3), (33.75, 9.75));
        assert_eq!(demand_totals(&demand[..1], 3), (21.75, 0.75));
    }

    #[test]
    fn stable_feedback_cannot_hide_a_capped_assignment() {
        let mut assignments: Vec<_> = PERIODS
            .iter()
            .enumerate()
            .map(|(p, label)| PeriodAssignmentRecord {
                period: label.to_string(),
                vehicle_trips: 100.0,
                intrazonal_vehicle_trips: None,
                iterations: 2,
                final_relative_gap: Some(assign::RELATIVE_GAP[p]),
                converged: true,
            })
            .collect();
        let stable = |a: &[PeriodAssignmentRecord]| converged(Some(0.0), Some(0.0), 1.0, a);
        assert!(stable(&assignments));
        assert!(!stable(&assignments[..4]));
        assert!(!converged(None, None, 1.0, &assignments));
        assert!(!converged(Some(1.0), Some(0.0), 1.0, &assignments));
        assignments[1].converged = false;
        assert!(!stable(&assignments));
        assignments[1].final_relative_gap = Some(0.01);
        assignments[1].converged = true;
        assert!(!stable(&assignments), "a stale flag cannot hide a high gap");
        assignments[1].iterations = 1;
        assignments[1].converged = false;
        assignments[1].final_relative_gap = None;
        let json = serde_json::to_vec(&assignments).unwrap();
        let reloaded: Vec<_> = serde_json::from_slice(&json).unwrap();
        assert_eq!(assignments, reloaded);
        assert!(!stable(&reloaded));
    }

    /// The assignment gets the resident classes less the out-commuters'
    /// work tours, on the grid of zones and stations, then the five
    /// external and truck classes with their passenger car equivalents.
    #[test]
    fn each_iteration_assigns_residents_less_out_commuters_plus_external_classes() {
        use tm_core::table::{Column, Table};
        let periods: Vec<(String, Vec<u32>)> = vec![
            ("EA".into(), vec![3, 4, 5]),
            ("AM".into(), vec![6, 7, 8, 9]),
            ("MD".into(), vec![10, 11, 12, 13, 14]),
            ("PM".into(), vec![15, 16, 17, 18]),
            ("EV".into(), vec![19, 20, 21, 22, 23, 0, 1, 2]),
        ];
        let setup = crate::external::ExternalSetup {
            zones: 2,
            out_share: vec![1.0, 0.0],
            truck_ends: vec![vec![0.0; 2]; 3],
            nonwork_weight: vec![0.0; 2],
            period_hours: periods,
            ..crate::external::ExternalSetup::default()
        };
        let mut hh = Table::new("households", "household_id", vec![1]);
        hh.set("home_zone_id", Column::I64(vec![1])).unwrap();
        hh.set("sample_rate", Column::F64(vec![1.0])).unwrap();
        let mut tours = Table::new("tours", "tour_id", vec![10]);
        tours
            .set("number_of_participants", Column::I64(vec![1]))
            .unwrap();
        let mut trips = Table::new("trips", "trip_id", vec![100]);
        let text = |v: &str| Column::Str(vec![Some(v.to_string())]);
        trips.set("household_id", Column::I64(vec![1])).unwrap();
        trips.set("tour_id", Column::I64(vec![10])).unwrap();
        trips.set("primary_purpose", text("work")).unwrap();
        trips.set("trip_mode", text("DRIVEALONEFREE")).unwrap();
        trips.set("depart", Column::F64(vec![7.0])).unwrap();
        trips.set("origin", Column::I64(vec![1])).unwrap();
        trips.set("destination", Column::I64(vec![2])).unwrap();
        let tables = vec![hh, tours, trips];
        let resident: Vec<Vec<tm_roadnet::VehicleClass>> = (0..5)
            .map(|p| {
                assign::CLASSES
                    .iter()
                    .map(|(name, _)| tm_roadnet::VehicleClass {
                        name: (*name).to_string(),
                        pce: 1.0,
                        trips: if p == 1 && *name == "drive_alone" {
                            vec![0.0, 3.0, 0.0, 0.0]
                        } else {
                            vec![0.0; 4]
                        },
                    })
                    .collect()
            })
            .collect();
        let times = || Ok(vec![5.0; 4]);
        let (out, rec, _) =
            iteration_demand(resident, Some(&setup), Some(&tables), &times, 2).unwrap();
        assert_eq!(out.len(), 5);
        assert_eq!(out[1].len(), 8, "three resident and five external classes");
        assert_eq!(
            out[1][0].trips,
            vec![0.0, 2.0, 0.0, 0.0],
            "one trip taken out"
        );
        let pce: Vec<f64> = out[1].iter().map(|c| c.pce).collect();
        assert_eq!(pce, vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.5, 2.0, 1.0]);
        let rec = rec.unwrap();
        assert_eq!(rec.resident_vehicle_trips_removed, 1.0);
        // Without external travel the resident classes pass unchanged.
        let again: Vec<Vec<tm_roadnet::VehicleClass>> =
            out.iter().map(|cs| cs[..3].to_vec()).collect();
        let (same, none, _) = iteration_demand(again.clone(), None, None, &times, 2).unwrap();
        assert_eq!(same, again);
        assert!(none.is_none());
    }

    /// Decision 147: the residents' share of the non-work trips across the
    /// edge comes out of the resident model's non-work tours in the zone
    /// where those trips end inside, up to all of that zone's.
    #[test]
    fn each_iteration_takes_residents_nonwork_crossings_out_of_their_tours() {
        use tm_core::table::{Column, Table};
        let periods: Vec<(String, Vec<u32>)> = vec![
            ("EA".into(), vec![3, 4, 5]),
            ("AM".into(), vec![6, 7, 8, 9]),
            ("MD".into(), vec![10, 11, 12, 13, 14]),
            ("PM".into(), vec![15, 16, 17, 18]),
            ("EV".into(), vec![19, 20, 21, 22, 23, 0, 1, 2]),
        ];
        let station = crate::external::stations::Station {
            id: 3,
            road: "US 1".into(),
            side: "east".into(),
            class: crate::external::factors::StationClass::PrincipalArterial,
            class_from: String::new(),
            location: tm_roadnet::LonLat { lon: 0.0, lat: 0.0 },
            links: Vec::new(),
            nodes: Vec::new(),
            offset_m: (0.0, 0.0),
            count: None,
            aadt: 100.0,
            single_unit: 0.0,
            combination: 0.0,
            volume_source: String::new(),
            road_key: None,
            heading: (1.0, 0.0),
            from_outside_stretch: false,
            both_ends: false,
        };
        let setup = crate::external::ExternalSetup {
            zones: 2,
            stations: vec![station],
            through: crate::external::through::ThroughTrips {
                stations: 1,
                trips: vec![0.0],
                target: vec![0.0],
                achieved: vec![0.0],
                ..Default::default()
            },
            split: vec![crate::external::StationSplit {
                nonwork: 10.0,
                ..Default::default()
            }],
            out_share: vec![0.0, 0.0],
            truck_ends: vec![vec![0.0; 2]; 3],
            // Every crossing non-work trip ends in zone 1.
            nonwork_weight: vec![1.0, 0.0],
            period_hours: periods,
            ..crate::external::ExternalSetup::default()
        };
        let mut hh = Table::new("households", "household_id", vec![1]);
        hh.set("home_zone_id", Column::I64(vec![1])).unwrap();
        hh.set("sample_rate", Column::F64(vec![1.0])).unwrap();
        let mut tours = Table::new("tours", "tour_id", vec![10, 11]);
        tours
            .set("number_of_participants", Column::I64(vec![1, 1]))
            .unwrap();
        let mut trips = Table::new("trips", "trip_id", vec![100, 101]);
        let text = |v: &[&str]| Column::Str(v.iter().map(|s| Some(s.to_string())).collect());
        trips.set("household_id", Column::I64(vec![1, 1])).unwrap();
        trips.set("tour_id", Column::I64(vec![10, 11])).unwrap();
        trips
            .set("primary_purpose", text(&["shopping", "work"]))
            .unwrap();
        trips
            .set("trip_mode", text(&["DRIVEALONEFREE", "DRIVEALONEFREE"]))
            .unwrap();
        trips.set("depart", Column::F64(vec![7.0, 7.0])).unwrap();
        trips.set("origin", Column::I64(vec![1, 1])).unwrap();
        trips.set("destination", Column::I64(vec![2, 2])).unwrap();
        let tables = vec![hh, tours, trips];
        let resident: Vec<Vec<tm_roadnet::VehicleClass>> = (0..5)
            .map(|p| {
                assign::CLASSES
                    .iter()
                    .map(|(name, _)| tm_roadnet::VehicleClass {
                        name: (*name).to_string(),
                        pce: 1.0,
                        trips: if p == 1 && *name == "drive_alone" {
                            vec![0.0, 3.0, 0.0, 0.0]
                        } else {
                            vec![0.0; 4]
                        },
                    })
                    .collect()
            })
            .collect();
        let times = || Ok(vec![5.0; 9]);
        let (out, rec, comps) =
            iteration_demand(resident, Some(&setup), Some(&tables), &times, 2).unwrap();
        let crossing: f64 = comps
            .iter()
            .filter(|c| c.name.starts_with("nonwork_crossing_"))
            .map(|c| c.daily.iter().sum::<f64>())
            .sum();
        assert!((crossing - 10.0).abs() < 1e-9, "{crossing}");
        // 0.424 x 10 = 4.24 asked of zone 1, whose one non-work car trip is
        // all it can give; the work trip stays.
        assert_eq!(out[1][0].trips[1], 2.0, "{:?}", out[1][0].trips);
        let rec = rec.unwrap();
        assert!(
            (rec.resident_nonwork_removal.asked
                - 10.0 * crate::external::factors::NONWORK_RESIDENT_SHARE)
                .abs()
                < 1e-9
        );
        assert_eq!(rec.resident_nonwork_removal.removed, 1.0);
        assert_eq!(rec.resident_vehicle_trips_removed, 0.0);
    }
}
