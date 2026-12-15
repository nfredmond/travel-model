//! Input tables named in `input_table_list`, read as
//! `core/input.py:read_from_table_info` reads them, into
//! `tm_core::table::Table` with the column types pandas gives them.
//!
//! What happens here: the CSV is read with pandas' rules, then
//! `drop_columns`, `rename_columns`, `recode_columns` (only when
//! `recode_pipeline_columns` is on), the index, and `keep_columns`, in that
//! order. What does not: household sampling and the persons filter that
//! follows it (`abm/tables/households.py`, `persons.py`), which belong to
//! the initialize steps, not to reading inputs. [`sort_land_use`] applies
//! the one reordering the land use table function does.

use std::path::{Path, PathBuf};

use tm_core::table::{Column, Table};

use crate::config::{Config, IndexCol, InputTableSettings};
use crate::error::{Error, Result, bail};
use crate::pandas_csv::{self, CsvColumn, CsvOptions};

/// `CANONICAL_TABLE_INDEX_NAMES` (`abm/models/util/canonical_ids.py:33`).
pub fn canonical_index_name(table: &str) -> Option<&'static str> {
    match table {
        "households" => Some("household_id"),
        "persons" => Some("person_id"),
        "tours" => Some("tour_id"),
        "joint_tour_participants" => Some("participant_id"),
        "trips" => Some("trip_id"),
        "land_use" => Some("zone_id"),
        "vehicles" => Some("vehicle_id"),
        _ => None,
    }
}

/// A table read from a file before its index is set: named columns in order.
struct Frame {
    names: Vec<String>,
    columns: Vec<Column>,
    rows: usize,
}

impl Frame {
    fn position(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }
}

pub(crate) fn to_column(c: CsvColumn) -> Column {
    match c {
        CsvColumn::Int(v) => Column::I64(v),
        CsvColumn::Float(v) => Column::F64(v),
        CsvColumn::Bool(v) => Column::Bool(v),
        CsvColumn::Str(v) => Column::Str(v),
    }
}

/// The input-table reader: config plus the data folders to search.
pub struct InputReader<'a> {
    config: &'a Config,
    data_dirs: Vec<PathBuf>,
}

/// What reading a table changed besides the table itself.
#[derive(Clone, Debug, Default)]
pub struct ReadNotes {
    /// The land use zone index was recoded to zero-based, so skims must be
    /// looked up with offset 0 (`settings.offset_preprocessing`).
    pub offset_preprocessing: bool,
}

impl<'a> InputReader<'a> {
    pub fn new<P: AsRef<Path>>(config: &'a Config, data_dirs: &[P]) -> Result<InputReader<'a>> {
        let data_dirs: Vec<PathBuf> = data_dirs.iter().map(|d| d.as_ref().to_path_buf()).collect();
        for d in &data_dirs {
            if !d.is_dir() {
                bail!("data directory {} does not exist", d.display());
            }
        }
        Ok(InputReader { config, data_dirs })
    }

    /// The first data folder's copy of a file (`get_data_file_path`).
    pub fn data_file(&self, name: &str) -> Result<PathBuf> {
        for d in &self.data_dirs {
            let p = d.join(name);
            if p.is_file() {
                return Ok(p);
            }
        }
        for alt in [".csv.gz", ".parquet"] {
            let stem = Path::new(name).with_extension("");
            let alt_name = format!("{}{alt}", stem.display());
            if self.data_dirs.iter().any(|d| d.join(&alt_name).is_file()) {
                bail!(
                    "input '{name}' exists only as '{alt_name}', a format this reader does not support yet"
                );
            }
        }
        bail!("file '{name}' not in data folders {:?}", self.data_dirs)
    }

    /// The `input_table_list` entry for a table.
    pub fn table_settings(&self, tablename: &str) -> Result<InputTableSettings> {
        let list = self.config.settings().input_table_list()?;
        if list.is_empty() {
            bail!("no input_table_list found in settings");
        }
        // The last matching entry wins (input.py:47-50).
        list.into_iter()
            .rfind(|t| t.tablename == tablename)
            .ok_or_else(|| {
                Error::new(format!(
                    "could not find info for for tablename {tablename} in settings file"
                ))
            })
    }

    /// `read_input_table(state, tablename)`. `loaded` supplies tables read
    /// earlier, for `recode_columns` entries of the form "table.column".
    pub fn read(
        &self,
        tablename: &str,
        loaded: &dyn Fn(&str) -> Option<Table>,
    ) -> Result<(Table, ReadNotes)> {
        let info = self.table_settings(tablename)?;
        self.read_with(&info, loaded)
            .map_err(|e| e.context(format!("input table '{tablename}'")))
    }

    pub(crate) fn read_with(
        &self,
        info: &InputTableSettings,
        loaded: &dyn Fn(&str) -> Option<Table>,
    ) -> Result<(Table, ReadNotes)> {
        let mut notes = ReadNotes::default();
        let tablename = info.tablename.as_str();
        let canonical = canonical_index_name(tablename);
        let index_col: Option<String> = match &info.index_col {
            IndexCol::NotSet => canonical.map(str::to_string),
            IndexCol::None => None,
            IndexCol::Name(n) => {
                if let Some(c) = canonical
                    && n != c
                {
                    bail!("{tablename} index_col {n} should be {c}");
                }
                Some(n.clone())
            }
        };
        if !info.dtypes.is_empty() {
            bail!("input table 'dtypes' overrides are not supported yet");
        }
        let Some(filename) = &info.filename else {
            bail!("no filename given (input_store / HDF5 inputs are not supported)");
        };
        if !filename.ends_with(".csv") {
            bail!("'{filename}': only CSV inputs are supported so far");
        }
        let path = self.data_file(filename)?;
        let csv = pandas_csv::read_file(&path, CsvOptions::default())?;
        let rows = csv.len();
        let mut df = Frame {
            names: csv.names,
            columns: csv.columns.into_iter().map(to_column).collect(),
            rows,
        };

        // drop_columns, errors="ignore"
        if let Some(drop) = &info.drop_columns {
            let keep: Vec<usize> = (0..df.names.len())
                .filter(|&i| !drop.contains(&df.names[i]))
                .collect();
            df.names = keep.iter().map(|&i| df.names[i].clone()).collect();
            df.columns = keep.iter().map(|&i| df.columns[i].clone()).collect();
        }
        // rename_columns: one simultaneous mapping over the labels.
        for name in df.names.iter_mut() {
            if let Some((_, to)) = info.rename_columns.iter().find(|(from, _)| from == name) {
                *name = to.clone();
            }
        }
        let mut keep_columns = info.keep_columns.clone();
        if !info.recode_columns.is_empty() && self.config.settings().recode_pipeline_columns()? {
            for (colname, instruction) in &info.recode_columns {
                self.recode(
                    &mut df,
                    tablename,
                    colname,
                    instruction,
                    canonical,
                    &mut keep_columns,
                    &mut notes,
                    loaded,
                )?;
            }
        }
        // set index
        let index: Vec<i64> = match &index_col {
            Some(ic) => {
                let Some(pos) = df.position(ic) else {
                    bail!(
                        "index_col '{ic}' not in {tablename} table! (columns {:?})",
                        df.names
                    );
                };
                let col = df.columns.remove(pos);
                df.names.remove(pos);
                let ids: Vec<i64> = match &col {
                    Column::I64(v) => v.clone(),
                    Column::F64(v) if canonical.is_some() && v.iter().all(|x| x.fract() == 0.0) => {
                        v.iter().map(|&x| x as i64).collect()
                    }
                    other => bail!(
                        "index column '{ic}' is {} and cannot become an int64 index",
                        other.dtype()
                    ),
                };
                let mut sorted = ids.clone();
                sorted.sort_unstable();
                if sorted.windows(2).any(|w| w[0] == w[1]) {
                    bail!("index column '{ic}' has duplicate values");
                }
                ids
            }
            None => (0..df.rows as i64).collect(),
        };
        let mut table = Table::new(tablename, index_col.as_deref().unwrap_or(""), index);
        let order: Vec<usize> = match &keep_columns {
            Some(keep) => {
                let missing: Vec<&String> =
                    keep.iter().filter(|k| df.position(k).is_none()).collect();
                if !missing.is_empty() {
                    bail!(
                        "Required columns missing from {tablename} table: {missing:?} (have {:?})",
                        df.names
                    );
                }
                keep.iter()
                    .map(|k| df.position(k).expect("checked"))
                    .collect()
            }
            None => (0..df.names.len()).collect(),
        };
        for &i in &order {
            let name = &df.names[i];
            if table.has(name) {
                bail!("duplicate columns names in {tablename}: {name}");
            }
            table.set(name, df.columns[i].clone())?;
        }
        Ok((table, notes))
    }

    #[allow(clippy::too_many_arguments)]
    fn recode(
        &self,
        df: &mut Frame,
        tablename: &str,
        colname: &str,
        instruction: &str,
        canonical: Option<&str>,
        keep_columns: &mut Option<Vec<String>>,
        notes: &mut ReadNotes,
        loaded: &dyn Fn(&str) -> Option<Table>,
    ) -> Result<()> {
        let Some(pos) = df.position(colname) else {
            bail!("recode_columns: no column '{colname}'");
        };
        let values = match &df.columns[pos] {
            Column::I64(v) => v.clone(),
            other => bail!(
                "recode_columns: column '{colname}' is {}, only int64 is supported",
                other.dtype()
            ),
        };
        let original = format!("_original_{colname}");
        if instruction == "zero-based" {
            if let Some(op) = df.position(&original) {
                // Already recoded: it must be 0..n.
                if values.iter().enumerate().any(|(i, &v)| v != i as i64) {
                    bail!("column already recoded as non-zero-based");
                }
                let _ = op;
            } else {
                let mut distinct = values.clone();
                distinct.sort_unstable();
                distinct.dedup();
                let recoded: Vec<i64> = values
                    .iter()
                    .map(|v| distinct.binary_search(v).expect("present") as i64)
                    .collect();
                df.names.push(original.clone());
                df.columns.push(Column::I64(values));
                df.columns[pos] = Column::I64(recoded);
                if let Some(keep) = keep_columns
                    && !keep.contains(&original)
                {
                    keep.push(original.clone());
                }
                if tablename == "land_use" && Some(colname) == canonical {
                    notes.offset_preprocessing = true;
                }
            }
        } else {
            let Some((source, lookup_col)) = instruction.split_once('.') else {
                bail!(
                    "recode instruction '{instruction}' is neither 'zero-based' nor 'table.column'"
                );
            };
            let Some(parent) = loaded(source) else {
                bail!("recode '{instruction}' needs table '{source}' to be loaded first");
            };
            let original_lookup = format!("_original_{lookup_col}");
            let map_col = match parent
                .column(&original_lookup)
                .or_else(|_| parent.column(lookup_col))
            {
                Ok(Column::I64(v)) => v.clone(),
                Ok(other) => bail!(
                    "recode: {source}.{lookup_col} is {}, only int64 is supported",
                    other.dtype()
                ),
                Err(_) => bail!(
                    "recode: table '{source}' has no column '{original_lookup}' or '{lookup_col}'"
                ),
            };
            // dict(zip(map_col, parent.index)): a repeated key keeps the last index.
            let mut pairs: Vec<(i64, i64)> = map_col
                .iter()
                .copied()
                .zip(parent.index().iter().copied())
                .collect();
            pairs.reverse();
            pairs.sort_by_key(|p| p.0); // stable: the last occurrence sorts first
            pairs.dedup_by_key(|p| p.0);
            let mut recoded = Vec::with_capacity(values.len());
            for v in &values {
                match pairs.binary_search_by_key(v, |p| p.0) {
                    Ok(i) => recoded.push(pairs[i].1),
                    Err(_) => bail!(
                        "recode '{instruction}': value {v} in '{colname}' has no match (pandas would leave None)"
                    ),
                }
            }
            df.columns[pos] = Column::I64(recoded);
        }
        Ok(())
    }
}

/// `abm/tables/landuse.py:21-22`: sort the land use table by zone ID if it is
/// not already increasing.
pub fn sort_land_use(table: Table) -> Table {
    if table.index().windows(2).all(|w| w[0] <= w[1]) {
        return table;
    }
    let mut order: Vec<usize> = (0..table.len()).collect();
    // The index is unique (checked on read), so the sort algorithm cannot matter.
    order.sort_by_key(|&i| table.index()[i]);
    table.take(&order)
}
