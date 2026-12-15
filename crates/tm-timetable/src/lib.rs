//! Person and tour time windows, ported from ActivitySim 1.6.0
//! `core/timetable.py`, `abm/tables/time_windows.py`, and
//! `abm/models/util/overlap.py`.
//!
//! ActivitySim (BSD 3-Clause, Copyright (c) Zephyr Foundation; text in
//! `licenses/ActivitySim-BSD-3-Clause.txt`) is the source of every rule here.
//! Comments cite `file:line` in `reference/upstream/activitysim/activitysim`
//! where a line mirrors a specific upstream rule.
//!
//! - [`TimeTable`]: one row of time windows per person (or per joint tour, or
//!   per parent tour for at-work subtours), one column per time period, each
//!   cell a window state code ([`I_EMPTY`], [`I_START`], [`I_END`],
//!   [`I_START_END`], [`I_MIDDLE`]). Tours are written into it as tdd
//!   footprints with a bitwise or.
//! - [`TddAlts`] and [`create_timetable_windows`]: the tour departure and
//!   duration alternatives, and an empty window table padded by one period
//!   at each end of the day.
//! - [`overlap`]: the household and person time-window overlap helpers and
//!   the run-length helpers they use.
//!
//! Arrays go in and out plain: row ids and periods as `i64`, windows as
//! row-major `i8`, two-dimensional results as a [`Grid`]. Integer results
//! keep upstream's NumPy types (`i32` run lengths, `i64` counts, `u8` block
//! lengths, `bool` state tests).

pub mod overlap;

use std::collections::HashMap;
use std::fmt;

// ---------------------------------------------------------------------------
// window states
// ---------------------------------------------------------------------------

/// Period not used by any tour (`core/timetable.py:22`).
pub const I_EMPTY: i8 = 0x0;
/// A tour ends in this period (`core/timetable.py:23`).
pub const I_END: i8 = 0x4;
/// A tour starts in this period (`core/timetable.py:24`).
pub const I_START: i8 = 0x2;
/// A tour is under way through this whole period (`core/timetable.py:25`).
pub const I_MIDDLE: i8 = 0x7;
/// A tour starts and another ends (or one tour starts and ends) in this
/// period (`core/timetable.py:26`). The codes are chosen so that
/// `I_START | I_END == I_START_END` and anything or-ed with `I_MIDDLE` is
/// `I_MIDDLE`.
pub const I_START_END: i8 = 0x6;
/// Shift applied to the existing window state before adding the footprint
/// state in the collision test (`core/timetable.py:28`).
pub const I_BIT_SHIFT: u32 = 3;

/// `(footprint state, existing window state)` pairs that make a tour
/// unavailable (`core/timetable.py:30-40`).
pub const COLLISIONS: [(i8, i8); 9] = [
    (I_START, I_START),
    (I_END, I_END),
    (I_MIDDLE, I_MIDDLE),
    (I_START, I_MIDDLE),
    (I_MIDDLE, I_START),
    (I_END, I_MIDDLE),
    (I_MIDDLE, I_END),
    (I_START_END, I_MIDDLE),
    (I_MIDDLE, I_START_END),
];

/// `COLLISIONS` folded into one code each, `a + (b << I_BIT_SHIFT)`
/// (`core/timetable.py:42`).
pub const COLLISION_LIST: [i64; 9] = collision_list();

const fn collision_list() -> [i64; 9] {
    let mut out = [0i64; 9];
    let mut k = 0;
    while k < 9 {
        let (a, b) = COLLISIONS[k];
        out[k] = a as i64 + ((b as i64) << I_BIT_SHIFT);
        k += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// errors
// ---------------------------------------------------------------------------

/// Where ActivitySim raises (a `KeyError` from its id mappings, an
/// `AssertionError`, a NumPy shape error), the port returns one of these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimetableError {
    /// A window row id that is not in the table (`FastMapping` raises
    /// `KeyError`, `core/fast_mapping.py:11`).
    UnknownRowId(i64),
    /// A period that is not a column of the table (`KeyError` in the period
    /// mapping).
    UnknownPeriod(i64),
    /// A tdd alternative id outside the alternatives.
    UnknownTdd(i64),
    /// Two inputs that must be the same length are not.
    LengthMismatch {
        what: &'static str,
        expected: usize,
        found: usize,
    },
    /// The same window row id appears twice in one assignment
    /// (`core/timetable.py:536`, `:604`).
    DuplicateRowIds,
    /// A tdd footprint does not span the table's periods. Upstream builds a
    /// ragged array (`core/timetable.py:379`) or fails to broadcast at
    /// `:544`.
    FootprintWidth {
        tdd: usize,
        expected: usize,
        found: usize,
    },
    /// `replace_table` on a table created without a name
    /// (`core/timetable.py:459`).
    NoTableName,
    /// `replace_table` during a transaction (`core/timetable.py:460-469`).
    InTransaction,
    /// `rollback` without `begin_transaction` (`core/timetable.py:401`).
    NoTransaction,
    /// An array shape that upstream rejects (for example the run-length
    /// encoder on a table with fewer than two periods, or
    /// `calculate_consecutive` with no available period at all, where NumPy
    /// raises on an empty maximum).
    Shape(String),
}

impl fmt::Display for TimetableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimetableError::UnknownRowId(id) => {
                write!(f, "window row id {id} is not in the timetable")
            }
            TimetableError::UnknownPeriod(p) => {
                write!(f, "period {p} is not a column of the timetable")
            }
            TimetableError::UnknownTdd(t) => write!(f, "tdd alternative {t} does not exist"),
            TimetableError::LengthMismatch {
                what,
                expected,
                found,
            } => write!(f, "{what}: expected {expected} values, found {found}"),
            TimetableError::DuplicateRowIds => {
                write!(
                    f,
                    "a window row id appears more than once in one assignment"
                )
            }
            TimetableError::FootprintWidth {
                tdd,
                expected,
                found,
            } => write!(
                f,
                "footprint of tdd {tdd} spans {found} periods, the table has {expected}"
            ),
            TimetableError::NoTableName => write!(f, "the timetable has no table name"),
            TimetableError::InTransaction => {
                write!(f, "attempt to replace_table while in transaction")
            }
            TimetableError::NoTransaction => write!(f, "rollback without a transaction"),
            TimetableError::Shape(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for TimetableError {}

pub type Result<T> = std::result::Result<T, TimetableError>;

fn same_len(what: &'static str, expected: usize, found: usize) -> Result<()> {
    if expected == found {
        Ok(())
    } else {
        Err(TimetableError::LengthMismatch {
            what,
            expected,
            found,
        })
    }
}

// ---------------------------------------------------------------------------
// plain arrays
// ---------------------------------------------------------------------------

/// A row-major two-dimensional array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grid<T> {
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<T>,
}

impl<T: Copy> Grid<T> {
    pub fn new(rows: usize, cols: usize, data: Vec<T>) -> Result<Grid<T>> {
        same_len("grid data", rows * cols, data.len())?;
        Ok(Grid { rows, cols, data })
    }

    pub fn row(&self, r: usize) -> &[T] {
        &self.data[r * self.cols..(r + 1) * self.cols]
    }

    pub fn get(&self, r: usize, c: usize) -> T {
        self.data[r * self.cols + c]
    }
}

/// Tour departure and duration alternatives (`abm/tables/time_windows.py:16-29`):
/// one start and end period per alternative, `duration = end - start`, all
/// narrowed to int8. Alternative ids are positions, as upstream requires
/// (`core/timetable.py:378`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TddAlts {
    pub start: Vec<i8>,
    pub end: Vec<i8>,
    pub duration: Vec<i8>,
}

impl TddAlts {
    /// Alternatives from start and end periods as read from
    /// `tour_departure_and_duration_alternatives.csv`. The duration is
    /// `end - start` (`abm/tables/time_windows.py:24`), and every column is
    /// cast to int8 the way NumPy's `astype(np.int8)` casts
    /// (`time_windows.py:27`), which wraps values outside -128..127.
    pub fn new(start: &[i64], end: &[i64]) -> Result<TddAlts> {
        same_len("tdd alternative ends", start.len(), end.len())?;
        Ok(TddAlts {
            start: start.iter().map(|&s| s as i8).collect(),
            end: end.iter().map(|&e| e as i8).collect(),
            duration: start
                .iter()
                .zip(end)
                .map(|(&s, &e)| (e - s) as i8)
                .collect(),
        })
    }

    /// Alternatives with all three columns given (for example as recorded).
    pub fn from_columns(start: Vec<i8>, end: Vec<i8>, duration: Vec<i8>) -> Result<TddAlts> {
        same_len("tdd alternative ends", start.len(), end.len())?;
        same_len("tdd alternative durations", start.len(), duration.len())?;
        Ok(TddAlts {
            start,
            end,
            duration,
        })
    }

    pub fn len(&self) -> usize {
        self.start.len()
    }

    pub fn is_empty(&self) -> bool {
        self.start.is_empty()
    }
}

/// A window table: one row per window row id, one column per period,
/// row-major int8 state codes. ActivitySim holds it as a DataFrame whose
/// columns are the periods as strings (`core/timetable.py:313-314`); the
/// periods here are the integers those strings name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Windows {
    pub row_ids: Vec<i64>,
    pub periods: Vec<i64>,
    pub values: Vec<i8>,
}

impl Windows {
    pub fn new(row_ids: Vec<i64>, periods: Vec<i64>, values: Vec<i8>) -> Result<Windows> {
        same_len("window values", row_ids.len() * periods.len(), values.len())?;
        Ok(Windows {
            row_ids,
            periods,
            values,
        })
    }

    pub fn n_rows(&self) -> usize {
        self.row_ids.len()
    }

    pub fn n_periods(&self) -> usize {
        self.periods.len()
    }

    pub fn row(&self, r: usize) -> &[i8] {
        let n = self.periods.len();
        &self.values[r * n..(r + 1) * n]
    }
}

/// An empty (all available) window table with one row per `row_ids`
/// (`core/timetable.py:282-322`, used for persons at
/// `abm/tables/time_windows.py:58-66`).
///
/// The periods run from the earliest alternative start minus one to the
/// latest end plus one: one padding period at each end of the day
/// (`core/timetable.py:311`). Every cell is 0 (`UNSCHEDULED`, `:316`).
pub fn create_timetable_windows(row_ids: &[i64], tdd_alts: &TddAlts) -> Windows {
    // core/timetable.py:311: range(start.min() - 1, end.max() + 2)
    let min_start = tdd_alts.start.iter().map(|&s| i64::from(s)).min();
    let max_end = tdd_alts.end.iter().map(|&e| i64::from(e)).max();
    let periods: Vec<i64> = match (min_start, max_end) {
        (Some(lo), Some(hi)) => (lo - 1..hi + 2).collect(),
        _ => Vec::new(),
    };
    let values = vec![I_EMPTY; row_ids.len() * periods.len()];
    Windows {
        row_ids: row_ids.to_vec(),
        periods,
        values,
    }
}

// ---------------------------------------------------------------------------
// the timetable
// ---------------------------------------------------------------------------

/// ActivitySim's `TimeTable` (`core/timetable.py:325-817`).
///
/// Window rows are addressed by id (person id, joint tour id, or parent tour
/// id), periods by their period number. Ids map to rows the way
/// `FastMapping` builds its dict (`core/timetable.py:356-363`): when an id
/// repeats, the last row wins.
#[derive(Clone, Debug)]
pub struct TimeTable {
    windows_table_name: Option<String>,
    row_ids: Vec<i64>,
    periods: Vec<i64>,
    n_periods: usize,
    windows: Vec<i8>,
    window_row_ix: HashMap<i64, usize>,
    time_ix: HashMap<i64, usize>,
    tdd_footprints: Vec<i64>,
    n_tdds: usize,
    checkpoint: Option<Vec<i8>>,
}

impl TimeTable {
    /// `TimeTable(windows_df, tdd_alts_df, table_name)` (`core/timetable.py:337-382`).
    ///
    /// Builds the footprint of every tdd alternative over the table's
    /// periods (`:365-379`): `I_EMPTY` before the start, then `I_START`,
    /// `duration - 1` periods of `I_MIDDLE`, and `I_END` when the duration is
    /// positive, or a single `I_START_END` when it is zero, then `I_EMPTY`
    /// to the end of the day.
    pub fn new(
        windows: Windows,
        tdd_alts: &TddAlts,
        table_name: Option<&str>,
    ) -> Result<TimeTable> {
        let n_periods = windows.periods.len();
        same_len(
            "window values",
            windows.row_ids.len() * n_periods,
            windows.values.len(),
        )?;
        let mut window_row_ix = HashMap::with_capacity(windows.row_ids.len());
        for (i, &id) in windows.row_ids.iter().enumerate() {
            window_row_ix.insert(id, i);
        }
        let mut time_ix = HashMap::with_capacity(n_periods);
        for (j, &p) in windows.periods.iter().enumerate() {
            time_ix.insert(p, j);
        }
        // core/timetable.py:366-367
        let min_period = windows.periods.iter().copied().min().unwrap_or(0);
        let max_period = windows.periods.iter().copied().max().unwrap_or(0);
        let mut tdd_footprints = Vec::with_capacity(tdd_alts.len() * n_periods);
        for k in 0..tdd_alts.len() {
            let start = i64::from(tdd_alts.start[k]);
            let end = i64::from(tdd_alts.end[k]);
            let duration = i64::from(tdd_alts.duration[k]);
            // Python string repetition by a negative count is empty.
            let reps = |n: i64| n.max(0) as usize;
            let mut fp: Vec<i64> = Vec::with_capacity(n_periods);
            // core/timetable.py:370
            fp.extend(std::iter::repeat_n(
                i64::from(I_EMPTY),
                reps(start - min_period),
            ));
            if duration > 0 {
                // core/timetable.py:371
                fp.push(i64::from(I_START));
                fp.extend(std::iter::repeat_n(i64::from(I_MIDDLE), reps(duration - 1)));
                // core/timetable.py:372
                fp.push(i64::from(I_END));
            } else {
                fp.push(i64::from(I_START_END));
            }
            // core/timetable.py:373
            fp.extend(std::iter::repeat_n(
                i64::from(I_EMPTY),
                reps(max_period - end),
            ));
            if fp.len() != n_periods {
                return Err(TimetableError::FootprintWidth {
                    tdd: k,
                    expected: n_periods,
                    found: fp.len(),
                });
            }
            tdd_footprints.extend(fp);
        }
        Ok(TimeTable {
            windows_table_name: table_name.map(str::to_string),
            row_ids: windows.row_ids,
            periods: windows.periods,
            n_periods,
            windows: windows.values,
            window_row_ix,
            time_ix,
            tdd_footprints,
            n_tdds: tdd_alts.len(),
            checkpoint: None,
        })
    }

    pub fn table_name(&self) -> Option<&str> {
        self.windows_table_name.as_deref()
    }

    /// Window row ids, in table order.
    pub fn row_ids(&self) -> &[i64] {
        &self.row_ids
    }

    /// Periods of the columns, in order (the first and last are padding).
    pub fn periods(&self) -> &[i64] {
        &self.periods
    }

    pub fn n_periods(&self) -> usize {
        self.n_periods
    }

    /// The window array, row-major (`self.windows`).
    pub fn windows(&self) -> &[i8] {
        &self.windows
    }

    /// The footprint of every tdd alternative, row-major over the periods
    /// (`self.tdd_footprints`, int64 as upstream's `astype(int)` at
    /// `core/timetable.py:379`).
    pub fn tdd_footprints(&self) -> Grid<i64> {
        Grid {
            rows: self.n_tdds,
            cols: self.n_periods,
            data: self.tdd_footprints.clone(),
        }
    }

    /// The window table as it stands (`get_windows_df`,
    /// `core/timetable.py:441-447`).
    pub fn get_windows_df(&self) -> Windows {
        Windows {
            row_ids: self.row_ids.clone(),
            periods: self.periods.clone(),
            values: self.windows.clone(),
        }
    }

    /// Start a transaction: keep a copy of the windows to roll back to
    /// (`core/timetable.py:384-398`). The estimation loggers are not ported.
    pub fn begin_transaction(&mut self) {
        self.checkpoint = Some(self.windows.clone());
    }

    /// Restore the windows saved by [`TimeTable::begin_transaction`]
    /// (`core/timetable.py:400-407`).
    pub fn rollback(&mut self) -> Result<()> {
        let saved = self
            .checkpoint
            .take()
            .ok_or(TimetableError::NoTransaction)?;
        self.windows = saved;
        Ok(())
    }

    /// `replace_table` (`core/timetable.py:449-473`): the table name and the
    /// windows the caller saves to the pipeline. Refused during a transaction
    /// and for a table created without a name.
    pub fn replace_table(&self) -> Result<(String, Windows)> {
        let name = self
            .windows_table_name
            .clone()
            .ok_or(TimetableError::NoTableName)?;
        if self.checkpoint.is_some() {
            return Err(TimetableError::InTransaction);
        }
        Ok((name, self.get_windows_df()))
    }

    // ---- id and period mapping --------------------------------------------

    /// Row position of a window row id (`window_row_ix`).
    pub fn row_ix(&self, window_row_id: i64) -> Result<usize> {
        self.window_row_ix
            .get(&window_row_id)
            .copied()
            .ok_or(TimetableError::UnknownRowId(window_row_id))
    }

    /// Column position of a period (`time_ix`).
    pub fn time_col_ix(&self, period: i64) -> Result<usize> {
        self.time_ix
            .get(&period)
            .copied()
            .ok_or(TimetableError::UnknownPeriod(period))
    }

    fn row_ixs(&self, window_row_ids: &[i64]) -> Result<Vec<usize>> {
        window_row_ids.iter().map(|&id| self.row_ix(id)).collect()
    }

    fn window_row(&self, row_ix: usize) -> &[i8] {
        &self.windows[row_ix * self.n_periods..(row_ix + 1) * self.n_periods]
    }

    fn footprint(&self, tdd: i64) -> Result<&[i64]> {
        let k = usize::try_from(tdd)
            .ok()
            .filter(|&k| k < self.n_tdds)
            .ok_or(TimetableError::UnknownTdd(tdd))?;
        Ok(&self.tdd_footprints[k * self.n_periods..(k + 1) * self.n_periods])
    }

    // ---- slices -----------------------------------------------------------

    /// Window rows for `window_row_ids`, in that order
    /// (`slice_windows_by_row_id`, `core/timetable.py:420-428`).
    pub fn slice_windows_by_row_id(&self, window_row_ids: &[i64]) -> Result<Grid<i8>> {
        let mut data = Vec::with_capacity(window_row_ids.len() * self.n_periods);
        for &id in window_row_ids {
            data.extend_from_slice(self.window_row(self.row_ix(id)?));
        }
        Ok(Grid {
            rows: window_row_ids.len(),
            cols: self.n_periods,
            data,
        })
    }

    /// One window cell per `(window_row_ids[i], periods[i])`
    /// (`slice_windows_by_row_id_and_period`, `core/timetable.py:430-439`).
    pub fn slice_windows_by_row_id_and_period(
        &self,
        window_row_ids: &[i64],
        periods: &[i64],
    ) -> Result<Vec<i8>> {
        // NumPy broadcasts the two index arrays; equal lengths is the only
        // shape the callers use.
        same_len("periods", window_row_ids.len(), periods.len())?;
        let mut out = Vec::with_capacity(window_row_ids.len());
        for (&id, &p) in window_row_ids.iter().zip(periods) {
            let r = self.row_ix(id)?;
            let c = self.time_col_ix(p)?;
            out.push(self.windows[r * self.n_periods + c]);
        }
        Ok(out)
    }

    // ---- availability -----------------------------------------------------

    /// Whether each tour's tdd footprint fits the window row it would go
    /// into (`tour_available`, `core/timetable.py:475-516`, kernel
    /// `_fast_tour_available` at `:53-90`).
    ///
    /// For every period, `footprint + (window << I_BIT_SHIFT)` is tested
    /// against [`COLLISION_LIST`] (`:80-87`); one hit makes the tour
    /// unavailable. Tdd ids are cast to int32 first (`:492`).
    pub fn tour_available(&self, window_row_ids: &[i64], tdds: &[i64]) -> Result<Vec<bool>> {
        same_len("tdds", window_row_ids.len(), tdds.len())?;
        let mut out = vec![true; tdds.len()];
        for k in 0..tdds.len() {
            // core/timetable.py:492 astype(np.int32)
            let fp = self.footprint(i64::from(tdds[k] as i32))?;
            let windows = self.window_row(self.row_ix(window_row_ids[k])?);
            // core/timetable.py:80: tour_footprints + (windows << I_BIT_SHIFT)
            let collides = fp.iter().zip(windows).any(|(&f, &w)| {
                let x = f + (i64::from(w) << I_BIT_SHIFT);
                COLLISION_LIST.contains(&x)
            });
            if collides {
                out[k] = false;
            }
        }
        Ok(out)
    }

    /// Write tours into their window rows: each row becomes
    /// `window | footprint(tdd)` (`assign`, `core/timetable.py:518-544`).
    ///
    /// At tour boundaries the or merges states: a new tour starting in the
    /// period where an earlier tour ends turns `I_END` into `I_START_END`;
    /// any state or-ed with `I_MIDDLE` is `I_MIDDLE`. A window row id may
    /// appear only once per call (`:536`), so a person's tours are assigned
    /// one tour number at a time. Tdd ids are cast with `astype(int)`
    /// (`:539`).
    pub fn assign(&mut self, window_row_ids: &[i64], tdds: &[i64]) -> Result<()> {
        // core/timetable.py:533
        same_len("tdds", window_row_ids.len(), tdds.len())?;
        // core/timetable.py:536
        check_unique(window_row_ids)?;
        let row_ixs = self.row_ixs(window_row_ids)?;
        let mut footprints = Vec::with_capacity(tdds.len());
        for &t in tdds {
            footprints.push(self.footprint(t)?.to_vec());
        }
        let n = self.n_periods;
        for (r, fp) in row_ixs.into_iter().zip(footprints) {
            for (c, f) in fp.into_iter().enumerate() {
                // core/timetable.py:544: np.bitwise_or of int8 windows and
                // int64 footprints, stored back into the int8 array.
                let w = &mut self.windows[r * n + c];
                *w = (i64::from(*w) | f) as i8;
            }
        }
        Ok(())
    }

    /// Limit each row to the time inside one parent tour
    /// (`assign_subtour_mask`, `core/timetable.py:546-581`), for at-work
    /// subtours.
    ///
    /// Every row must be named (`:568`). All windows are cleared (`:572`),
    /// the parent tours are assigned (`:573`), and then each row is
    /// overwritten with `I_MIDDLE` wherever the parent footprint is
    /// `I_EMPTY` and 0 elsewhere (`:581`), so the padding periods become
    /// unavailable too.
    pub fn assign_subtour_mask(&mut self, window_row_ids: &[i64], tdds: &[i64]) -> Result<()> {
        // core/timetable.py:568 compares with len(window_row_ix), the number
        // of distinct ids.
        same_len(
            "subtour mask window row ids",
            self.window_row_ix.len(),
            window_row_ids.len(),
        )?;
        same_len("tdds", window_row_ids.len(), tdds.len())?;
        // core/timetable.py:572
        self.windows.fill(0);
        // core/timetable.py:573
        self.assign(window_row_ids, tdds)?;
        let row_ixs = self.row_ixs(window_row_ids)?;
        let n = self.n_periods;
        for (k, r) in row_ixs.into_iter().enumerate() {
            let fp = self.footprint(tdds[k])?.to_vec();
            for (c, f) in fp.into_iter().enumerate() {
                // core/timetable.py:581: (tour_footprints == 0) * I_MIDDLE
                self.windows[r * n + c] = if f == 0 { I_MIDDLE } else { 0 };
            }
        }
        Ok(())
    }

    /// Or whole window rows into the table (`assign_footprints`,
    /// `core/timetable.py:583-609`). Used to build a joint tour's windows
    /// from the windows of its participants. `footprints` has one row per
    /// id and one column per period.
    pub fn assign_footprints(
        &mut self,
        window_row_ids: &[i64],
        footprints: &Grid<i8>,
    ) -> Result<()> {
        // core/timetable.py:598
        same_len("footprint rows", window_row_ids.len(), footprints.rows)?;
        // core/timetable.py:601
        same_len("footprint periods", self.n_periods, footprints.cols)?;
        // core/timetable.py:604
        check_unique(window_row_ids)?;
        let row_ixs = self.row_ixs(window_row_ids)?;
        let n = self.n_periods;
        for (k, r) in row_ixs.into_iter().enumerate() {
            for c in 0..n {
                // core/timetable.py:609
                self.windows[r * n + c] |= footprints.get(k, c);
            }
        }
        Ok(())
    }

    /// 1 where both window rows are not `I_MIDDLE`, else 0
    /// (`pairwise_available`, `core/timetable.py:611-615`). int64, as
    /// NumPy's `(bool) * 1`.
    pub fn pairwise_available(
        &self,
        window1_row_ids: &[i64],
        window2_row_ids: &[i64],
    ) -> Result<Grid<i64>> {
        same_len(
            "second window row ids",
            window1_row_ids.len(),
            window2_row_ids.len(),
        )?;
        let a = self.individually_available(window1_row_ids)?;
        let b = self.individually_available(window2_row_ids)?;
        let data = a.data.iter().zip(&b.data).map(|(x, y)| x * y).collect();
        Ok(Grid {
            rows: a.rows,
            cols: a.cols,
            data,
        })
    }

    /// 1 where the window row is not `I_MIDDLE`, else 0
    /// (`individually_available`, `core/timetable.py:617-618`). The padding
    /// periods count too.
    pub fn individually_available(&self, window_row_ids: &[i64]) -> Result<Grid<i64>> {
        let w = self.slice_windows_by_row_id(window_row_ids)?;
        Ok(Grid {
            rows: w.rows,
            cols: w.cols,
            data: w.data.iter().map(|&x| i64::from(x != I_MIDDLE)).collect(),
        })
    }

    // ---- adjacent windows -------------------------------------------------

    /// Number of available periods (not `I_MIDDLE`) running from the period
    /// before (`before`) or after the given period up to the first
    /// unavailable one (`adjacent_window_run_length`,
    /// `core/timetable.py:620-653`, kernel `_available_run_length_2` at
    /// `:163-204`). The padding periods always count as unavailable.
    pub fn adjacent_window_run_length(
        &self,
        window_row_ids: &[i64],
        periods: &[i64],
        before: bool,
    ) -> Result<Vec<i32>> {
        // core/timetable.py:636
        same_len("periods", window_row_ids.len(), periods.len())?;
        let mut out = Vec::with_capacity(window_row_ids.len());
        for (&id, &p) in window_row_ids.iter().zip(periods) {
            let row = self.window_row(self.row_ix(id)?);
            let t = self.time_col_ix(p)?;
            out.push(run_length_in_row(row, t, before));
        }
        Ok(out)
    }

    /// Available periods immediately before each period
    /// (`adjacent_window_before`, `core/timetable.py:655-675`; MTC TM1
    /// `@@getAdjWindowBeforeThisPeriodAlt`).
    pub fn adjacent_window_before(
        &self,
        window_row_ids: &[i64],
        periods: &[i64],
    ) -> Result<Vec<i32>> {
        self.adjacent_window_run_length(window_row_ids, periods, true)
    }

    /// Available periods immediately after each period
    /// (`adjacent_window_after`, `core/timetable.py:677-697`; MTC TM1
    /// `@@adjWindowAfterThisPeriodAlt`).
    pub fn adjacent_window_after(
        &self,
        window_row_ids: &[i64],
        periods: &[i64],
    ) -> Result<Vec<i32>> {
        self.adjacent_window_run_length(window_row_ids, periods, false)
    }

    // ---- states -----------------------------------------------------------

    /// Whether each `(window row, period)` cell is one of `states`
    /// (`window_periods_in_states`, `core/timetable.py:699-724`, `np.isin`).
    pub fn window_periods_in_states(
        &self,
        window_row_ids: &[i64],
        periods: &[i64],
        states: &[i8],
    ) -> Result<Vec<bool>> {
        // core/timetable.py:720
        same_len("periods", window_row_ids.len(), periods.len())?;
        let cells = self.slice_windows_by_row_id_and_period(window_row_ids, periods)?;
        Ok(cells.iter().map(|w| states.contains(w)).collect())
    }

    /// Does an already scheduled tour end in this period? States `I_END` and
    /// `I_START_END` (`previous_tour_ends`, `core/timetable.py:726-746`; MTC
    /// TM1 `@@prevTourEndsThisDeparturePeriodAlt`).
    pub fn previous_tour_ends(&self, window_row_ids: &[i64], periods: &[i64]) -> Result<Vec<bool>> {
        self.window_periods_in_states(window_row_ids, periods, &[I_END, I_START_END])
    }

    /// Does an already scheduled tour begin in this period? States `I_START`
    /// and `I_START_END` (`previous_tour_begins`, `core/timetable.py:748-769`;
    /// MTC TM1 `@@prevTourBeginsThisArrivalPeriodAlt`).
    pub fn previous_tour_begins(
        &self,
        window_row_ids: &[i64],
        periods: &[i64],
    ) -> Result<Vec<bool>> {
        self.window_periods_in_states(window_row_ids, periods, &[I_START, I_START_END])
    }

    // ---- counts -----------------------------------------------------------

    /// Periods still available after a tour from `starts` to `ends` would be
    /// scheduled (`remaining_periods_available`, `core/timetable.py:771-797`;
    /// kernels at `:876-1032`; MTC TM1 `@@remainingPeriodsAvailableAlt`).
    ///
    /// Counts every column that is not `I_MIDDLE` (`:877-887`), subtracts the
    /// two padding columns whatever their state (`:934`), and subtracts
    /// `end - start - 1` when that is positive (`:935-937`): the start and
    /// end periods stay available.
    pub fn remaining_periods_available(
        &self,
        window_row_ids: &[i64],
        starts: &[i64],
        ends: &[i64],
    ) -> Result<Vec<i64>> {
        same_len("starts", window_row_ids.len(), starts.len())?;
        same_len("ends", window_row_ids.len(), ends.len())?;
        let mut out = Vec::with_capacity(window_row_ids.len());
        for i in 0..window_row_ids.len() {
            let row = self.window_row(self.row_ix(window_row_ids[i])?);
            out.push(remaining_periods_in_row(row, starts[i], ends[i]));
        }
        Ok(out)
    }

    /// Length of the longest run of available periods in each window row,
    /// padding excluded (`max_time_block_available`,
    /// `core/timetable.py:799-817`, kernels at `:820-857`). uint8, as
    /// upstream's result array.
    pub fn max_time_block_available(&self, window_row_ids: &[i64]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(window_row_ids.len());
        for &id in window_row_ids {
            let row = self.window_row(self.row_ix(id)?);
            // core/timetable.py:854: an int64 count stored into a uint8 array
            out.push(max_time_block_available_1(row) as u8);
        }
        Ok(out)
    }
}

fn check_unique(ids: &[i64]) -> Result<()> {
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    for &id in ids {
        if !seen.insert(id) {
            return Err(TimetableError::DuplicateRowIds);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// row kernels (the numba functions of core/timetable.py)
// ---------------------------------------------------------------------------

/// Availability of one window row as `_available_run_length_1/_2` build it
/// (`core/timetable.py:135-144`, `:176-186`): 0 in the two padding columns,
/// otherwise 1 unless the state is `I_MIDDLE`.
fn padded_availability(window_row: &[i8]) -> Vec<i8> {
    let n = window_row.len();
    let mut available = vec![1i8; n];
    if n > 0 {
        available[0] = 0;
        available[n - 1] = 0;
    }
    for j in 1..n.saturating_sub(1) {
        available[j] = i8::from(window_row[j] != I_MIDDLE);
    }
    available
}

/// The run-length rule shared by `_available_run_length`,
/// `_available_run_length_1`, and `_available_run_length_2`, for one row of
/// availability and the column index of the period.
///
/// Before (`core/timetable.py:147-151`): the first unavailable column is the
/// largest unavailable column index below `t`, or 0 when there is none, and
/// the run is `t - first_unavailable - 1`. At `t == 0` this gives -1, as
/// upstream does. After (`:152-159`): the smallest unavailable column index
/// above `t`, or the column count, and the run is
/// `first_unavailable - t - 1`.
fn run_length_from_available(available: &[i8], t: usize, before: bool) -> i32 {
    let n = available.len();
    let t = t as i64;
    if before {
        let mut first_unavailable = 0i64;
        for (j, &a) in available.iter().enumerate() {
            let j = j as i64;
            if j < t && a == 0 {
                first_unavailable = first_unavailable.max(j);
            }
        }
        (t - first_unavailable - 1) as i32
    } else {
        let mut first_unavailable = n as i64;
        for (j, &a) in available.iter().enumerate() {
            let j = j as i64;
            if j > t && a == 0 {
                first_unavailable = first_unavailable.min(j);
            }
        }
        (first_unavailable - t - 1) as i32
    }
}

fn run_length_in_row(window_row: &[i8], t: usize, before: bool) -> i32 {
    run_length_from_available(&padded_availability(window_row), t, before)
}

/// `_available_run_length` (`core/timetable.py:93-121`): run lengths from a
/// precomputed availability array (one row per entry of `time_col_ixs`, 1 =
/// available), with the period of each row given as its column index.
/// Unlike the window-based kernels it takes the availability as given,
/// padding included.
pub fn available_run_length(
    available: &Grid<i8>,
    before: bool,
    time_col_ixs: &[usize],
) -> Result<Vec<i32>> {
    same_len("time column indexes", available.rows, time_col_ixs.len())?;
    Ok((0..available.rows)
        .map(|r| run_length_from_available(available.row(r), time_col_ixs[r], before))
        .collect())
}

/// `_available_run_length_1` (`core/timetable.py:124-160`): one window row
/// and one period.
pub fn available_run_length_1(
    tt: &TimeTable,
    before: bool,
    window_row_id: i64,
    period: i64,
) -> Result<i32> {
    let row = tt.window_row(tt.row_ix(window_row_id)?);
    Ok(run_length_in_row(row, tt.time_col_ix(period)?, before))
}

/// `_available_run_length_2` (`core/timetable.py:163-204`): many window rows
/// and periods. Same as [`TimeTable::adjacent_window_run_length`].
pub fn available_run_length_2(
    tt: &TimeTable,
    before: bool,
    window_row_ids: &[i64],
    periods: &[i64],
) -> Result<Vec<i32>> {
    tt.adjacent_window_run_length(window_row_ids, periods, before)
}

/// `sharrow_tt_remaining_periods_available` for one window row
/// (`core/timetable.py:876-938`).
fn remaining_periods_in_row(window_row: &[i8], start: i64, end: i64) -> i64 {
    // core/timetable.py:877-887 _count_windows_that_are_not_middles
    let mut available = window_row.iter().filter(|&&w| w != I_MIDDLE).count() as i64;
    // core/timetable.py:934: don't count time window padding at both ends of day
    available -= 2;
    // core/timetable.py:935-937
    let this_block = end - start - 1;
    if this_block > 0 {
        available -= this_block;
    }
    available
}

/// `_max_time_block_available_1` (`core/timetable.py:820-845`): the longest
/// run of non-`I_MIDDLE` periods in one window row, skipping the first and
/// last (padding) columns.
pub fn max_time_block_available_1(window_row: &[i8]) -> i64 {
    let mut max_block_avail = 0i64;
    let mut current_block = 0i64;
    for i in 1..window_row.len().saturating_sub(1) {
        if window_row[i] != I_MIDDLE {
            current_block += 1;
        } else {
            current_block = 0;
        }
        if current_block > max_block_avail {
            max_block_avail = current_block;
        }
    }
    max_block_avail
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tdd alternatives of upstream's `core/test/test_timetable.py`:
    /// every start and end with 5 <= start <= end <= 10.
    fn test_alts() -> TddAlts {
        let mut s = Vec::new();
        let mut e = Vec::new();
        for start in 5..=10 {
            for end in start..=10 {
                s.push(start);
                e.push(end);
            }
        }
        TddAlts::new(&s, &e).unwrap()
    }

    fn table() -> TimeTable {
        let w = create_timetable_windows(&[0, 1, 2, 3, 4, 5], &test_alts());
        TimeTable::new(w, &test_alts(), Some("person_windows")).unwrap()
    }

    #[test]
    fn collision_codes() {
        assert_eq!(COLLISION_LIST, [18, 36, 63, 58, 23, 60, 39, 62, 55]);
    }

    #[test]
    fn windows_are_padded() {
        let w = create_timetable_windows(&[7, 9], &test_alts());
        assert_eq!(w.periods, (4..=11).collect::<Vec<_>>());
        assert_eq!(w.values, vec![0; 16]);
    }

    /// The footprints printed in upstream's `test_basic`.
    #[test]
    fn footprints_match_upstream_test() {
        let fp = table().tdd_footprints();
        let want: [[i64; 8]; 21] = [
            [0, 6, 0, 0, 0, 0, 0, 0],
            [0, 2, 4, 0, 0, 0, 0, 0],
            [0, 2, 7, 4, 0, 0, 0, 0],
            [0, 2, 7, 7, 4, 0, 0, 0],
            [0, 2, 7, 7, 7, 4, 0, 0],
            [0, 2, 7, 7, 7, 7, 4, 0],
            [0, 0, 6, 0, 0, 0, 0, 0],
            [0, 0, 2, 4, 0, 0, 0, 0],
            [0, 0, 2, 7, 4, 0, 0, 0],
            [0, 0, 2, 7, 7, 4, 0, 0],
            [0, 0, 2, 7, 7, 7, 4, 0],
            [0, 0, 0, 6, 0, 0, 0, 0],
            [0, 0, 0, 2, 4, 0, 0, 0],
            [0, 0, 0, 2, 7, 4, 0, 0],
            [0, 0, 0, 2, 7, 7, 4, 0],
            [0, 0, 0, 0, 6, 0, 0, 0],
            [0, 0, 0, 0, 2, 4, 0, 0],
            [0, 0, 0, 0, 2, 7, 4, 0],
            [0, 0, 0, 0, 0, 6, 0, 0],
            [0, 0, 0, 0, 0, 2, 4, 0],
            [0, 0, 0, 0, 0, 0, 6, 0],
        ];
        for (k, row) in want.iter().enumerate() {
            assert_eq!(fp.row(k), row, "tdd {k}");
        }
    }

    /// Upstream's `core/test/test_timetable.py::test_basic`, step by step.
    #[test]
    fn upstream_test_basic() {
        let mut tt = table();
        let n_alts = 21i64;
        let persons: Vec<i64> = (0..n_alts).flat_map(|_| 0..6).collect();
        let tdds: Vec<i64> = (0..n_alts)
            .flat_map(|t| std::iter::repeat_n(t, 6))
            .collect();
        assert!(
            tt.tour_available(&persons, &tdds)
                .unwrap()
                .iter()
                .all(|&a| a)
        );

        tt.assign(&[0, 1, 2, 3, 4, 5], &[0, 1, 2, 15, 16, 17])
            .unwrap();
        assert!(
            tt.tour_available(&[0, 1, 1, 0, 1, 3, 4], &[0, 0, 6, 1, 7, 3, 3])
                .unwrap()
                .iter()
                .all(|&a| a)
        );
        assert!(
            tt.tour_available(&[1, 5, 2, 2], &[1, 17, 6, 1])
                .unwrap()
                .iter()
                .all(|&a| !a)
        );
        assert_eq!(
            tt.tour_available(&[0, 1, 1, 5], &[0, 0, 1, 17]).unwrap(),
            [true, true, false, false]
        );

        // assigning overlapping END, START turns END into START_END
        assert!(tt.tour_available(&[2], &[13]).unwrap()[0]);
        assert_eq!(tt.windows()[2 * 8 + 3], I_END);
        tt.assign(&[2], &[13]).unwrap();
        assert_eq!(tt.windows()[2 * 8 + 3], I_START_END);

        let ends = tt
            .previous_tour_ends(&[0, 1, 2, 3, 4, 5, 2], &[5, 6, 9, 8, 9, 10, 7])
            .unwrap();
        assert!(ends.iter().all(|&x| x));
        assert!(
            tt.previous_tour_ends(&[0, 1, 2], &[9, 5, 8])
                .unwrap()
                .iter()
                .all(|&x| !x)
        );
        let begins = tt
            .previous_tour_begins(&[0, 1, 2, 3, 4, 5, 2], &[5, 5, 5, 8, 8, 8, 7])
            .unwrap();
        assert!(begins.iter().all(|&x| x));
        assert!(
            tt.previous_tour_begins(&[0, 1, 2], &[9, 6, 8])
                .unwrap()
                .iter()
                .all(|&x| !x)
        );
        assert_eq!(
            tt.adjacent_window_after(&[0, 1, 2, 3, 4, 5], &[5; 6])
                .unwrap(),
            [5, 5, 0, 5, 5, 3]
        );
        assert_eq!(
            tt.adjacent_window_before(&[0, 1, 2, 3, 4, 5], &[10; 6])
                .unwrap(),
            [5, 5, 1, 5, 5, 0]
        );
        assert_eq!(
            tt.remaining_periods_available(&[0, 1, 2, 3], &[9, 6, 9, 5], &[10, 10, 10, 9])
                .unwrap(),
            [6, 3, 4, 3]
        );
    }

    #[test]
    fn boundary_cases() {
        let tt = table();
        // before at the first (padding) column gives -1, as upstream
        assert_eq!(tt.adjacent_window_before(&[0], &[4]).unwrap(), [-1]);
        // after at the last (padding) column gives 0
        assert_eq!(tt.adjacent_window_after(&[0], &[11]).unwrap(), [0]);
        assert_eq!(tt.max_time_block_available(&[0]).unwrap(), [6]);
        assert_eq!(
            tt.tour_available(&[99], &[0]),
            Err(TimetableError::UnknownRowId(99))
        );
        assert_eq!(
            tt.previous_tour_ends(&[0], &[3]),
            Err(TimetableError::UnknownPeriod(3))
        );
    }

    #[test]
    fn duplicate_ids_refused() {
        let mut tt = table();
        assert_eq!(
            tt.assign(&[1, 1], &[0, 6]),
            Err(TimetableError::DuplicateRowIds)
        );
    }

    #[test]
    fn subtour_mask_and_transactions() {
        let mut tt = table();
        tt.begin_transaction();
        assert_eq!(tt.replace_table(), Err(TimetableError::InTransaction));
        // parent tour 5..7 (tdd 2) for every row
        tt.assign_subtour_mask(&[0, 1, 2, 3, 4, 5], &[2; 6])
            .unwrap();
        assert_eq!(tt.windows()[..8], [7, 0, 0, 0, 7, 7, 7, 7]);
        assert_eq!(tt.max_time_block_available(&[0]).unwrap(), [3]);
        tt.rollback().unwrap();
        assert!(tt.windows().iter().all(|&w| w == 0));
        assert_eq!(tt.rollback(), Err(TimetableError::NoTransaction));
        let (name, w) = tt.replace_table().unwrap();
        assert_eq!(name, "person_windows");
        assert_eq!(w.n_rows(), 6);
    }

    #[test]
    fn footprints_or_into_rows() {
        let mut tt = table();
        let fp = Grid::new(1, 8, vec![0, 2, 7, 4, 0, 0, 0, 0]).unwrap();
        tt.assign_footprints(&[3], &fp).unwrap();
        tt.assign_footprints(&[3], &fp).unwrap();
        assert_eq!(tt.windows()[24..32], [0, 2, 7, 4, 0, 0, 0, 0]);
        assert_eq!(
            tt.individually_available(&[3]).unwrap().data,
            [1, 1, 0, 1, 1, 1, 1, 1]
        );
    }
}
