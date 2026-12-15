//! The run state (tables, random streams, settings) and the step runner,
//! as ActivitySim 1.6.0's `workflow.State` keeps them (`core/workflow/`).
//!
//! A [`Pipeline`] holds:
//!
//! - the configuration (pack folders plus override layers) and the input
//!   data folders;
//! - the model tables by name, each marked "edited" when added until the
//!   next checkpoint writes it (`State.add_table`, `existing_table_status`,
//!   `core/workflow/state.py:906-940`);
//! - the random streams ([`tm_core::rng::Random`]) and the map from index
//!   name to channel (`Random.index_to_channel`);
//! - the skims and time periods (`network_los`);
//! - the global constants (`constants.yaml`) and the top-level settings as
//!   expression values, for [`crate::host::ModelHost`];
//! - the households skipped after failed choices (`skip_failed_choices`).
//!
//! Steps run through [`Pipeline::run_model`] (a step from
//! [`crate::steps::step_function`]) or [`Pipeline::run_step`] (any
//! function), which begin and end the random-stream step around it and add a
//! checkpoint afterward, as `Runner.by_name` does
//! (`core/workflow/runner.py:305-370`). A checkpoint records which tables
//! were written at it; the tables themselves stay in the pipeline, which
//! keeps only their current version.
//!
//! Tables that ActivitySim creates on first use (`@workflow.table`
//! functions such as `land_use`, `households`, `persons`, `accessibility`,
//! `person_windows`) are created the same way here: [`Pipeline::dataframe`]
//! calls [`crate::steps::tables::create`] for a table that does not exist yet.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tm_core::rng::Random;
use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::Config;
use crate::error::{Error, Result, bail};
use crate::host::{ModelHost, mapping_names};
use crate::inputs::{InputReader, ReadNotes};
use crate::los::{self, SkimStore, TimePeriods};

/// `RANDOM_CHANNELS` (`abm/models/util/canonical_ids.py:16-23`): tables
/// that get a random channel when they are loaded from a checkpoint, in this
/// order (`core/workflow/checkpoint.py:847-854`).
pub const RANDOM_CHANNELS: [&str; 6] = [
    "households",
    "persons",
    "tours",
    "joint_tour_participants",
    "trips",
    "vehicles",
];

/// One checkpoint: its name (the step's name) and the tables written at it,
/// in the order they were first added to the pipeline
/// (`Checkpoints.add`, `core/workflow/checkpoint.py:618-656`).
#[derive(Clone, Debug, PartialEq)]
pub struct Checkpoint {
    pub name: String,
    pub tables: Vec<String>,
    /// True when the checkpoint was restored from outside (its tables were
    /// loaded, not written by a step here).
    pub restored: bool,
}

/// A step: a function of the run state.
pub type StepFn = fn(&mut Pipeline) -> Result<()>;

/// The run state of one model run.
pub struct Pipeline {
    config: Config,
    data_dirs: Vec<PathBuf>,
    globals: BTreeMap<String, Value>,
    settings_names: BTreeMap<String, Value>,
    time_periods: TimePeriods,
    skims: Option<SkimStore>,
    offset_preprocessing: bool,
    tables: BTreeMap<String, Table>,
    /// `existing_table_status`: table name and whether it changed since the
    /// last checkpoint, in order of first addition.
    status: Vec<(String, bool)>,
    checkpoints: Vec<Checkpoint>,
    rng: Random,
    /// Index name to random channel.
    channels: BTreeMap<String, String>,
    step: Option<String>,
    /// `households_sliced` (`abm/tables/households.py:96`).
    pub(crate) households_sliced: bool,
    /// `skipped_household_ids`: trace label to household IDs, in order.
    skipped: Vec<(String, Vec<i64>)>,
    last_updated_skipped_count: usize,
    /// The timetable expressions see as `tt` and the overlap helpers read
    /// (see [`crate::scheduling::expressions`]), while a step holds one here.
    timetable: Option<tm_timetable::TimeTable>,
    /// Size term matrices expressions see by name (`size_terms` in trip
    /// destination), while a step holds them here.
    size_terms: Vec<(String, Rc<crate::size_terms::DataFrameMatrix>)>,
    /// Folder for files steps write (`write_trip_matrices`); `None` keeps
    /// results in memory only.
    output_dir: Option<PathBuf>,
    pub(crate) output_history: Option<crate::steps::output::History>,
    /// The trip matrices `write_trip_matrices` built, kept for assignment.
    trip_matrices: Option<Rc<crate::trips::matrices::TripMatrices>>,
    /// What shadow pricing did in each location step run so far.
    shadow_pricing: Vec<crate::location::shadow_pricing::ShadowPricingReport>,
    /// What the work-from-home model did each time it ran.
    work_from_home: Vec<crate::steps::work_from_home::WorkFromHomeReport>,
    /// See [`Pipeline::set_no_destination_for_empty_segments`].
    no_destination_for_empty_segments: bool,
    /// Location choice segments skipped because no zone had a positive size
    /// term, in the order met.
    empty_segments: Vec<EmptySegment>,
    /// See [`Pipeline::set_skip_models_without_choosers`].
    skip_models_without_choosers: bool,
    /// Models that made no choice for want of a chooser, in the order met.
    models_without_choosers: Vec<String>,
}

/// A location choice segment with choosers but no zone with a positive size
/// term, whose choosers were given no destination
/// (see [`Pipeline::set_no_destination_for_empty_segments`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmptySegment {
    /// The step's trace label with its shadow pricing pass, for example
    /// `school_location.i1`.
    pub trace_label: String,
    /// The segment, for example `university`.
    pub segment: String,
    /// Choosers in the segment in that pass.
    pub choosers: usize,
}

impl Pipeline {
    /// A run state for `config`, reading input tables from `data_dirs`
    /// (searched in order). Sets the base seed from `rng_base_seed`
    /// (`core/random.py:830`) and reads `constants.yaml` and the network
    /// settings. Skims are added with [`Pipeline::set_skims`].
    pub fn new<P: AsRef<Path>>(config: Config, data_dirs: &[P]) -> Result<Pipeline> {
        let data_dirs: Vec<PathBuf> = data_dirs.iter().map(|d| d.as_ref().to_path_buf()).collect();
        for d in &data_dirs {
            if !d.is_dir() {
                bail!("data directory {} does not exist", d.display());
            }
        }
        let globals = mapping_names(&config.global_constants()?);
        let settings_names = mapping_names(config.settings().raw());
        let time_periods = config.network_settings()?.time_periods;
        let mut rng = Random::new();
        let seed = match config.settings().rng_base_seed()? {
            Some(s) => s,
            None => bail!(
                "rng_base_seed is null, which asks for an unrepeatable seed; set an integer seed"
            ),
        };
        let Ok(seed) = u32::try_from(seed) else {
            bail!("rng_base_seed {seed} is outside 0..2^32");
        };
        rng.set_base_seed(seed)
            .map_err(|e| Error::new(e.to_string()))?;
        if config.settings().sharrow()? {
            bail!(
                "sharrow is on in settings; this engine runs ActivitySim's non-sharrow path only"
            );
        }
        Ok(Pipeline {
            config,
            data_dirs,
            globals,
            settings_names,
            time_periods,
            skims: None,
            offset_preprocessing: false,
            tables: BTreeMap::new(),
            status: Vec::new(),
            checkpoints: Vec::new(),
            rng,
            channels: BTreeMap::new(),
            step: None,
            households_sliced: false,
            skipped: Vec::new(),
            last_updated_skipped_count: 0,
            timetable: None,
            size_terms: Vec::new(),
            output_dir: None,
            output_history: None,
            trip_matrices: None,
            shadow_pricing: Vec::new(),
            work_from_home: Vec::new(),
            no_destination_for_empty_segments: false,
            empty_segments: Vec::new(),
            skip_models_without_choosers: false,
            models_without_choosers: Vec::new(),
        })
    }

    /// A run option outside ActivitySim, off by default. ActivitySim stops
    /// location choice with "No destination with available size terms" when
    /// a segment has choosers but no zone with a positive size term (for
    /// example university students in a region with no college enrollment;
    /// `location_choice.py:526-528`). When this is on, the segment's choosers
    /// are skipped instead, so they keep the "no destination" value (-1) that
    /// non-choosers get, and the segment is recorded in
    /// [`Pipeline::empty_segments`]. Every pass that has such a segment is
    /// recorded. Runs proven against ActivitySim leave it off.
    pub fn set_no_destination_for_empty_segments(&mut self, on: bool) {
        self.no_destination_for_empty_segments = on;
    }

    pub fn no_destination_for_empty_segments(&self) -> bool {
        self.no_destination_for_empty_segments
    }

    /// Segments skipped under [`Pipeline::set_no_destination_for_empty_segments`].
    pub fn empty_segments(&self) -> &[EmptySegment] {
        &self.empty_segments
    }

    pub(crate) fn record_empty_segment(&mut self, seg: EmptySegment) {
        self.empty_segments.push(seg);
    }

    /// A run option outside ActivitySim, off by default. ActivitySim stops
    /// with an `AssertionError` when a model that does not check first is
    /// given no chooser (`simple_simulate` asserts `len(choosers) > 0`,
    /// `core/simulate.py:1861`): `free_parking` when no person has a
    /// workplace, `joint_tour_frequency` when no household has two or more
    /// persons. The engine stops in the same steps (proven on
    /// `no_workers_seed0`, `dorm_seed0`, and `one_person_seed0`).
    ///
    /// That is right for a region and wrong for a part of one, such as a
    /// batch of households that are all dormitory residents. With this on,
    /// such a model makes no choice: it writes what it writes in a full run
    /// for the households and persons who take no part in it, and its name
    /// is recorded in [`Pipeline::models_without_choosers`]. Run this way, a
    /// part of the population gets the rows ActivitySim gives the same
    /// households in its run of all of them (proven for three such parts
    /// against `seed0_all`).
    pub fn set_skip_models_without_choosers(&mut self, on: bool) {
        self.skip_models_without_choosers = on;
    }

    pub fn skip_models_without_choosers(&self) -> bool {
        self.skip_models_without_choosers
    }

    /// Models skipped under [`Pipeline::set_skip_models_without_choosers`].
    pub fn models_without_choosers(&self) -> &[String] {
        &self.models_without_choosers
    }

    /// A model found no chooser (`why` says which kind). Stops, as
    /// ActivitySim does, unless
    /// [`Pipeline::set_skip_models_without_choosers`] is on; then the model
    /// is recorded and the caller goes on without making choices.
    pub(crate) fn model_without_choosers(&mut self, trace_label: &str, why: &str) -> Result<()> {
        if !self.skip_models_without_choosers {
            bail!("{trace_label}: simple_simulate needs at least one chooser, and {why}");
        }
        self.models_without_choosers.push(trace_label.to_string());
        Ok(())
    }

    /// Record a model that, under
    /// [`Pipeline::set_skip_models_without_choosers`], wrote what a full run
    /// writes although it had no chooser.
    pub(crate) fn note_model_without_choosers(&mut self, trace_label: &str) {
        self.models_without_choosers.push(trace_label.to_string());
    }

    /// `filesystem.get_data_file_path(name, mandatory=False)`
    /// (`core/configuration/filesystem.py:597-634`): the file in the first
    /// data folder that has it, or `None`.
    pub fn data_file_path(&self, file_name: &str) -> Option<PathBuf> {
        self.data_dirs
            .iter()
            .map(|d| d.join(file_name))
            .find(|p| p.is_file())
    }

    /// What shadow pricing did in each school or workplace location step
    /// run so far, in run order: the iterations, and at each iteration the
    /// modeled size, the shadow prices, and the share of zones outside
    /// tolerance. See [`crate::location::shadow_pricing::ShadowPricingReport::summary`].
    pub fn shadow_pricing_reports(
        &self,
    ) -> &[crate::location::shadow_pricing::ShadowPricingReport] {
        &self.shadow_pricing
    }

    /// Keep a location step's shadow pricing report.
    pub(crate) fn push_shadow_pricing_report(
        &mut self,
        report: crate::location::shadow_pricing::ShadowPricingReport,
    ) {
        self.shadow_pricing.push(report);
    }

    /// What `work_from_home` did each time it ran, in run order: the
    /// workers who chose, each pass of the target-share loop, and the share
    /// that resulted. See [`crate::steps::work_from_home::WorkFromHomeReport`].
    pub fn work_from_home_reports(&self) -> &[crate::steps::work_from_home::WorkFromHomeReport] {
        &self.work_from_home
    }

    pub(crate) fn push_work_from_home_report(
        &mut self,
        report: crate::steps::work_from_home::WorkFromHomeReport,
    ) {
        self.work_from_home.push(report);
    }

    /// The folder steps write files to, if one is set.
    pub fn output_dir(&self) -> Option<&Path> {
        self.output_dir.as_deref()
    }

    /// Set the folder steps write files to (`None`: write no files).
    /// Set this before the first step for checkpoint lineage and skim usage.
    pub fn set_output_dir(&mut self, dir: Option<PathBuf>) {
        if dir.is_some() != self.output_dir.is_some() {
            if let Some(skims) = &mut self.skims {
                skims.track_usage(dir.is_some());
            }
            self.output_history = dir.as_ref().map(|_| {
                crate::steps::output::History::new(
                    self.checkpoints.last().is_some_and(|c| !c.restored),
                )
            });
        }
        self.output_dir = dir;
    }

    /// The trip matrices from `write_trip_matrices`, once it has run.
    pub fn trip_matrices(&self) -> Option<Rc<crate::trips::matrices::TripMatrices>> {
        self.trip_matrices.clone()
    }

    /// Keep the trip matrices a step built.
    pub fn set_trip_matrices(&mut self, m: crate::trips::matrices::TripMatrices) {
        self.trip_matrices = Some(Rc::new(m));
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn data_dirs(&self) -> &[PathBuf] {
        &self.data_dirs
    }

    /// Skim time periods from `network_los.yaml`.
    pub fn time_periods(&self) -> &TimePeriods {
        &self.time_periods
    }

    // ------------------------------------------------------------------
    // skims
    // ------------------------------------------------------------------

    /// Use these skims (`network_los`). When the land use zone IDs were
    /// recoded to zero-based, the skims are looked up with offset 0
    /// (`core/los.py:282-290`).
    pub fn set_skims(&mut self, mut skims: SkimStore) {
        if self.offset_preprocessing {
            skims.set_offset_int(0);
        }
        skims.track_usage(self.output_dir.is_some());
        self.skims = Some(skims);
    }

    /// Load every skim matrix of `source` for the configured time periods
    /// (`SkimStore::load`) and use them.
    pub fn load_skims(&mut self, source: &dyn los::SkimSource) -> Result<()> {
        let store = SkimStore::load(source, &self.time_periods.labels)?;
        self.set_skims(store);
        Ok(())
    }

    pub fn skims(&self) -> Option<&SkimStore> {
        self.skims.as_ref()
    }

    /// `settings.offset_preprocessing`: set when the land use index was
    /// recoded to zero-based.
    pub fn set_offset_preprocessing(&mut self, on: bool) {
        self.offset_preprocessing = on;
        if on && let Some(s) = self.skims.as_mut() {
            s.set_offset_int(0);
        }
    }

    pub fn offset_preprocessing(&self) -> bool {
        self.offset_preprocessing
    }

    // ------------------------------------------------------------------
    // settings and constants
    // ------------------------------------------------------------------

    /// `constants.yaml` as expression names.
    pub fn globals(&self) -> &BTreeMap<String, Value> {
        &self.globals
    }

    /// The top-level settings as expression values (what `setting(name)`
    /// returns).
    pub fn setting(&self, name: &str) -> Option<&Value> {
        self.settings_names.get(name)
    }

    /// `settings.skip_failed_choices` (default true in 1.6).
    pub fn skip_failed_choices(&self) -> Result<bool> {
        self.config.settings().skip_failed_choices()
    }

    // ------------------------------------------------------------------
    // random streams
    // ------------------------------------------------------------------

    pub fn rng(&self) -> &Random {
        &self.rng
    }

    pub fn rng_mut(&mut self) -> &mut Random {
        &mut self.rng
    }

    /// `Random.add_channel(channel_name, df)` (`core/random.py:761-800`):
    /// create or extend the channel with the table's row IDs, and map the
    /// table's index name to it.
    pub fn add_channel(&mut self, channel: &str, table: &Table) -> Result<()> {
        let index_name = table.index_name().to_string();
        if let Some(existing) = self.channels.get(&index_name)
            && existing != channel
        {
            bail!("index '{index_name}' already belongs to channel '{existing}', not '{channel}'");
        }
        self.rng
            .add_channel(channel, table.index())
            .map_err(|e| Error::new(e.to_string()).context(format!("channel '{channel}'")))?;
        self.channels.insert(index_name, channel.to_string());
        Ok(())
    }

    /// `Random.drop_channel(channel_name)` (`core/random.py:802-828`): drop
    /// the channel and every index name mapped to it. Returns whether it
    /// existed.
    pub fn drop_channel(&mut self, channel: &str) -> bool {
        self.channels.retain(|_, c| c != channel);
        self.rng.drop_channel(channel)
    }

    /// The channel for frames indexed by `index_name`
    /// (`Random.get_channel_for_df`).
    pub fn channel_for_index(&self, index_name: &str) -> Result<&str> {
        self.channels
            .get(index_name)
            .map(String::as_str)
            .ok_or_else(|| Error::new(format!("no random channel for index '{index_name}'")))
    }

    // ------------------------------------------------------------------
    // expressions
    // ------------------------------------------------------------------

    /// A host for expression evaluation, with the global constants bound.
    /// Bind the call's own names on it before evaluating.
    pub fn host(&mut self) -> ModelHost<'_> {
        let mut host = ModelHost::new(
            &self.globals,
            &self.settings_names,
            self.skims.as_ref(),
            &self.time_periods,
            &mut self.rng,
            &self.channels,
        )
        .with_timetable(self.timetable.as_ref());
        for (name, matrix) in &self.size_terms {
            host.bind_size_terms(name, matrix.clone());
        }
        host
    }

    /// Hold size term matrices for expressions, each bound under its name
    /// by [`Pipeline::host`] (see [`ModelHost::bind_size_terms`]), returning
    /// the ones held before.
    pub fn set_size_terms(
        &mut self,
        size_terms: Vec<(String, Rc<crate::size_terms::DataFrameMatrix>)>,
    ) -> Vec<(String, Rc<crate::size_terms::DataFrameMatrix>)> {
        std::mem::replace(&mut self.size_terms, size_terms)
    }

    /// Hold `timetable` for expressions (`tt` and the overlap helpers),
    /// returning the one held before.
    pub fn set_timetable(
        &mut self,
        timetable: Option<tm_timetable::TimeTable>,
    ) -> Option<tm_timetable::TimeTable> {
        std::mem::replace(&mut self.timetable, timetable)
    }

    /// The timetable held for expressions, if any.
    pub fn timetable(&self) -> Option<&tm_timetable::TimeTable> {
        self.timetable.as_ref()
    }

    pub fn timetable_mut(&mut self) -> Option<&mut tm_timetable::TimeTable> {
        self.timetable.as_mut()
    }

    // ------------------------------------------------------------------
    // tables
    // ------------------------------------------------------------------

    pub fn has_table(&self, name: &str) -> bool {
        self.tables.contains_key(name)
    }

    /// Table names in order of first addition.
    pub fn table_names(&self) -> Vec<String> {
        self.status
            .iter()
            .filter(|(n, _)| self.tables.contains_key(n))
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// A table that exists already.
    pub fn table(&self, name: &str) -> Result<&Table> {
        self.tables
            .get(name)
            .ok_or_else(|| Error::new(format!("no table '{name}' in the pipeline")))
    }

    /// `state.get_dataframe(name)`: a copy of the table, created by its
    /// table function first if it does not exist yet.
    pub fn dataframe(&mut self, name: &str) -> Result<Table> {
        if !self.tables.contains_key(name) {
            crate::steps::tables::create(self, name)?;
        }
        Ok(self.table(name)?.clone())
    }

    /// [`Pipeline::dataframe`] as an expression frame.
    pub fn frame(&mut self, name: &str) -> Result<Rc<Frame>> {
        let t = self.dataframe(name)?;
        Ok(Rc::new(Frame::from_table(&t)))
    }

    /// `state.add_table(name, df)` (`core/workflow/state.py:906-978`): store
    /// the table under its own name, mark it to be written at the next
    /// checkpoint, and drop rows of skipped households.
    pub fn add_table(&mut self, table: Table) -> Result<()> {
        let name = table.name().to_string();
        self.store(table, true);
        if self.skipped.is_empty() {
            return Ok(());
        }
        let ids = self.skipped_household_ids();
        let needs_cleaning = {
            let t = self.table(&name)?;
            household_mask(t, &ids)?.is_some_and(|m| m.iter().any(|&b| b))
        };
        if needs_cleaning {
            self.update_table(Some(&name))?;
        }
        let count = ids.len();
        if count > self.last_updated_skipped_count {
            self.update_table(None)?;
            self.last_updated_skipped_count = count;
        }
        Ok(())
    }

    fn store(&mut self, table: Table, salient: bool) {
        let name = table.name().to_string();
        match self.status.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = slot.1 || salient,
            None => self.status.push((name.clone(), salient)),
        }
        self.tables.insert(name, table);
    }

    /// Disaggregate accessibility may trigger table functions while
    /// evaluating a prototype. Discard just those temporary tables before
    /// adding the scores, preserving preexisting checkpoint state.
    pub(crate) fn retain_tables(&mut self, prior: &[String]) {
        self.status.retain(|(key, _)| prior.contains(key));
        self.tables.retain(|key, _| prior.contains(key));
    }

    /// Tables changed since the last checkpoint, in order of first addition
    /// (`uncheckpointed_table_names`).
    pub fn uncheckpointed_table_names(&self) -> Vec<String> {
        self.status
            .iter()
            .filter(|(n, edited)| *edited && self.tables.contains_key(n))
            .map(|(n, _)| n.clone())
            .collect()
    }

    // ------------------------------------------------------------------
    // input tables
    // ------------------------------------------------------------------

    /// `read_input_table(state, tablename)` (`core/input.py`), with tables
    /// already in the pipeline available to `recode_columns`.
    pub fn read_input_table(&self, tablename: &str) -> Result<(Table, ReadNotes)> {
        let reader = InputReader::new(&self.config, &self.data_dirs)?;
        let loaded = |name: &str| self.tables.get(name).cloned();
        reader.read(tablename, &loaded)
    }

    /// Whether `input_table_list` has an entry for the table.
    pub fn has_input_table(&self, tablename: &str) -> Result<bool> {
        Ok(self
            .config
            .settings()
            .input_table_list()?
            .iter()
            .any(|t| t.tablename == tablename))
    }

    // ------------------------------------------------------------------
    // steps and checkpoints
    // ------------------------------------------------------------------

    /// The step running now, if any.
    pub fn current_step(&self) -> Option<&str> {
        self.step.as_deref()
    }

    pub fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }

    pub fn last_checkpoint(&self) -> Option<&Checkpoint> {
        self.checkpoints.last()
    }

    /// Run a model step by its upstream name (see
    /// [`crate::steps::step_function`]).
    pub fn run_model(&mut self, name: &str) -> Result<()> {
        if name.contains('.') {
            bail!("step arguments ('{name}') are not supported");
        }
        let Some(f) = crate::steps::step_function(name) else {
            bail!("no model step named '{name}' is implemented");
        };
        self.run_step(name, f)
    }

    /// Run `f` as step `name`: begin the random-stream step, run, end the
    /// step, and add a checkpoint named `name` (`Runner.by_name`,
    /// `core/workflow/runner.py:249-370`). A step may run once per pipeline
    /// (`duplicate_step_execution: error`). On an error the step is ended
    /// and no checkpoint is added.
    pub fn run_step(
        &mut self,
        name: &str,
        f: impl FnOnce(&mut Pipeline) -> Result<()>,
    ) -> Result<()> {
        if self.checkpoints.iter().any(|c| c.name == name) {
            bail!("Cannot run model '{name}' more than once");
        }
        self.rng
            .begin_step(name)
            .map_err(|e| Error::new(e.to_string()))?;
        self.step = Some(name.to_string());
        let result = f(self).map_err(|e| e.context(format!("step {name}")));
        self.step = None;
        self.rng
            .end_step(name)
            .map_err(|e| Error::new(e.to_string()))?;
        result?;
        self.add_checkpoint(name);
        Ok(())
    }

    /// `Checkpoints.add(name)`: record the edited tables and clear their
    /// edited flags.
    pub fn add_checkpoint(&mut self, name: &str) {
        let tables = self.uncheckpointed_table_names();
        if let Some(history) = &mut self.output_history {
            history.observe(
                name,
                &tables,
                &self.tables,
                self.config.settings().get("checkpoints"),
            );
        }
        for (n, edited) in self.status.iter_mut() {
            if tables.contains(n) {
                *edited = false;
            }
        }
        self.checkpoints.push(Checkpoint {
            name: name.to_string(),
            tables,
            restored: false,
        });
    }

    /// Resume from tables saved at a checkpoint of another run
    /// (`Checkpoints.load`, `core/workflow/checkpoint.py:738-860`): add each
    /// table without marking it edited, register random channels for the
    /// tables in [`RANDOM_CHANNELS`] in that order, turn on
    /// `offset_preprocessing` when land use carries `_original_zone_id`, and
    /// record the checkpoint as the last one.
    pub fn restore_checkpoint(&mut self, name: &str, tables: Vec<Table>) -> Result<()> {
        if self.step.is_some() {
            bail!("cannot restore a checkpoint inside a step");
        }
        let mut names = Vec::new();
        for t in tables {
            names.push(t.name().to_string());
            self.store(t, false);
        }
        if let Ok(lu) = self.table("land_use")
            && lu.has("_original_zone_id")
        {
            self.set_offset_preprocessing(true);
        }
        for channel in RANDOM_CHANNELS {
            if names.iter().any(|n| n == channel) {
                let t = self.table(channel)?.clone();
                self.add_channel(channel, &t)?;
            }
        }
        self.checkpoints.push(Checkpoint {
            name: name.to_string(),
            tables: names,
            restored: true,
        });
        Ok(())
    }

    // ------------------------------------------------------------------
    // skipped households
    // ------------------------------------------------------------------

    /// Household IDs skipped so far, across trace labels, in order.
    pub fn skipped_household_ids(&self) -> Vec<i64> {
        let mut out: Vec<i64> = Vec::new();
        for (_, ids) in &self.skipped {
            out.extend(ids);
        }
        out
    }

    /// The `skip_failed_choices` branch of `report_bad_choices`
    /// (`core/logit.py:132-169`): add the households not already skipped
    /// under `trace_label`. Their rows leave every table at the next
    /// [`Pipeline::add_table`].
    pub fn record_skipped_households(&mut self, trace_label: &str, ids: &[i64]) {
        let already = self.skipped_household_ids();
        let mut new: Vec<i64> = Vec::new();
        for &id in ids {
            if !already.contains(&id) && !new.contains(&id) {
                new.push(id);
            }
        }
        if new.is_empty() {
            return;
        }
        // Python takes a set difference here, so the order within one call is
        // not defined upstream; ascending order is used.
        new.sort_unstable();
        match self.skipped.iter_mut().find(|(l, _)| l == trace_label) {
            Some(slot) => slot.1.extend(new),
            None => self.skipped.push((trace_label.to_string(), new)),
        }
    }

    /// `State.update_table` (`core/workflow/state.py:986-1092`): drop rows of
    /// skipped households from one table (or every table), saving dropped
    /// households in `households_skipped`.
    fn update_table(&mut self, name: Option<&str>) -> Result<()> {
        let ids = self.skipped_household_ids();
        if ids.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = match name {
            Some(n) => vec![n.to_string()],
            None => self.table_names(),
        };
        for table_name in names {
            if table_name == "households_skipped" {
                continue;
            }
            let Some(t) = self.tables.get(&table_name) else {
                continue;
            };
            let Some(mask) = household_mask(t, &ids)? else {
                continue;
            };
            if !mask.iter().any(|&b| b) {
                continue;
            }
            if table_name == "households" {
                let dropped: Vec<usize> = (0..mask.len()).filter(|&i| mask[i]).collect();
                let newly = t.take(&dropped);
                let remaining = mask.iter().filter(|&&b| !b).count();
                self.append_skipped_households(newly)?;
                let skipped_count = self.table("households_skipped")?.len();
                let fraction = skipped_fraction(
                    self.table("households_skipped")?,
                    self.table("households")?,
                    &mask,
                    skipped_count,
                    remaining,
                )?;
                let allowed = match self.setting("fraction_of_failed_choices_allowed") {
                    Some(v) => v.as_py_number().unwrap_or(0.001),
                    None => 0.001,
                };
                if fraction > allowed {
                    bail!(
                        "Too many households skipped: {:.2}% exceeds the allowed threshold of {:.2}%",
                        fraction * 100.0,
                        allowed * 100.0
                    );
                }
            }
            let t = self.tables.get(&table_name).expect("present");
            let keep: Vec<usize> = (0..mask.len()).filter(|&i| !mask[i]).collect();
            let kept = t.take(&keep);
            self.tables.insert(table_name, kept);
        }
        Ok(())
    }

    /// `pd.concat([households_skipped, newly_skipped], join="inner")`.
    fn append_skipped_households(&mut self, newly: Table) -> Result<()> {
        let existing = match self.tables.get("households_skipped") {
            Some(t) => t.clone(),
            None => {
                let mut t = newly.clone();
                rename_table(&mut t, "households_skipped");
                self.store(t, true);
                return Ok(());
            }
        };
        let columns: Vec<String> = existing
            .column_names()
            .iter()
            .filter(|c| newly.has(c))
            .cloned()
            .collect();
        let mut index = existing.index().to_vec();
        index.extend_from_slice(newly.index());
        let mut sorted = index.clone();
        sorted.sort_unstable();
        if sorted.windows(2).any(|w| w[0] == w[1]) {
            bail!("household_id is not unique in households_skipped");
        }
        let mut out = Table::new("households_skipped", existing.index_name(), index);
        for c in &columns {
            let a = existing.column(c)?;
            let b = newly.column(c)?;
            out.set(c, concat_columns(a, b)?)?;
        }
        self.store(out, true);
        Ok(())
    }
}

/// Rows of a table that belong to skipped households: by the index when it
/// is `household_id`, else by a `household_id` column. `None` when the
/// table has neither.
fn household_mask(t: &Table, ids: &[i64]) -> Result<Option<Vec<bool>>> {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    let is_skipped = |id: i64| sorted.binary_search(&id).is_ok();
    if t.index_name() == "household_id" {
        return Ok(Some(t.index().iter().map(|&id| is_skipped(id)).collect()));
    }
    if t.has("household_id") {
        let Some(v) = t.column("household_id")?.to_i64() else {
            bail!("{}: household_id is not an integer column", t.name());
        };
        return Ok(Some(v.into_iter().map(is_skipped).collect()));
    }
    Ok(None)
}

/// The skipped fraction `update_table` tests, weighted by `1 / sample_rate`
/// when the households carry a nonzero `sample_rate`
/// (`core/workflow/state.py:1055-1082`).
fn skipped_fraction(
    skipped: &Table,
    households: &Table,
    mask: &[bool],
    skipped_count: usize,
    remaining: usize,
) -> Result<f64> {
    let mut fraction = skipped_count as f64 / (skipped_count + remaining) as f64;
    if households.has("sample_rate") && skipped.has("sample_rate") {
        let rates = households
            .column("sample_rate")?
            .to_f64()
            .ok_or_else(|| Error::new("sample_rate is not numeric"))?;
        if !rates.iter().all(|&r| r == 0.0) {
            let skipped_rates = skipped
                .column("sample_rate")?
                .to_f64()
                .ok_or_else(|| Error::new("sample_rate is not numeric"))?;
            let sw: f64 = skipped_rates
                .iter()
                .filter(|&&r| r > 0.0)
                .map(|&r| 1.0 / r)
                .sum();
            let rw: f64 = rates
                .iter()
                .zip(mask)
                .filter(|&(&r, &m)| !m && r > 0.0)
                .map(|(&r, _)| 1.0 / r)
                .sum();
            if sw + rw > 0.0 {
                fraction = sw / (sw + rw);
            }
        }
    }
    Ok(fraction)
}

fn concat_columns(a: &Column, b: &Column) -> Result<Column> {
    macro_rules! join {
        ($v:ident, $x:expr, $y:expr) => {{
            let mut out = $x.clone();
            out.extend($y.iter().cloned());
            Column::$v(out)
        }};
    }
    // An empty frame does not set the dtype of a concatenation (pandas 2.x).
    if a.is_empty() {
        return Ok(b.clone());
    }
    Ok(match (a, b) {
        (Column::Bool(x), Column::Bool(y)) => join!(Bool, x, y),
        (Column::I8(x), Column::I8(y)) => join!(I8, x, y),
        (Column::I16(x), Column::I16(y)) => join!(I16, x, y),
        (Column::I32(x), Column::I32(y)) => join!(I32, x, y),
        (Column::I64(x), Column::I64(y)) => join!(I64, x, y),
        (Column::F32(x), Column::F32(y)) => join!(F32, x, y),
        (Column::F64(x), Column::F64(y)) => join!(F64, x, y),
        (Column::Str(x), Column::Str(y)) => join!(Str, x, y),
        (x, y) => bail!(
            "concatenating a {} column with a {} column is not supported",
            x.dtype(),
            y.dtype()
        ),
    })
}

/// A copy of `t` under another name.
pub fn rename_table(t: &mut Table, name: &str) {
    let mut out = Table::new(name, t.index_name(), t.index().to_vec());
    for c in t.column_names() {
        out.set(c, t.column(c).expect("listed").clone())
            .expect("same length");
    }
    *t = out;
}

/// A table from an expression frame. An unnamed index becomes an empty
/// index name.
pub fn table_from_frame(name: &str, f: &Frame) -> Result<Table> {
    let mut t = Table::new(
        name,
        f.index.name.as_deref().unwrap_or(""),
        f.index.values.clone(),
    );
    for (n, c) in f.names.iter().zip(&f.columns) {
        if t.has(n) {
            bail!("frame for {name} has column '{n}' twice");
        }
        t.set(n, c.clone())?;
    }
    Ok(t)
}

/// An expression frame with this index and no columns.
pub fn empty_frame(index_name: Option<&str>, ids: Vec<i64>) -> Frame {
    Frame::new(Index::new(index_name, ids))
}
