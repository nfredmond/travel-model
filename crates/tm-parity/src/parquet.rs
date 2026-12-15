//! Reading Parquet fixtures (ActivitySim checkpoints and trace dumps) into
//! `tm_core::table::Column` values, keeping every column's exact type.
//!
//! This is test tooling. It reads whole files into memory and panics, with the
//! file and column named, on anything it does not understand.

use std::fs::File;
use std::path::Path;

use arrow_array::cast::AsArray;
use arrow_array::types::{
    Float16Type, Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type,
    UInt16Type, UInt32Type, UInt64Type,
};
use arrow_array::{Array, ArrayRef};
use arrow_schema::DataType;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use tm_core::table::Column;

use crate::fixtures;

/// A Parquet file as named columns, in file order.
#[derive(Debug, Clone)]
pub struct Frame {
    pub names: Vec<String>,
    pub columns: Vec<Column>,
    source: String,
}

impl Frame {
    pub fn len(&self) -> usize {
        self.columns.first().map_or(0, Column::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    pub fn column(&self, name: &str) -> &Column {
        let i = self
            .names
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| {
                panic!(
                    "no column '{name}' in {} (have {:?})",
                    self.source, self.names
                )
            });
        &self.columns[i]
    }

    /// A numeric or boolean column widened to f64.
    pub fn f64(&self, name: &str) -> Vec<f64> {
        self.column(name)
            .to_f64()
            .unwrap_or_else(|| panic!("column '{name}' of {} is not numeric", self.source))
    }

    /// An integer or boolean column as i64.
    pub fn i64(&self, name: &str) -> Vec<i64> {
        self.column(name).to_i64().unwrap_or_else(|| {
            panic!(
                "column '{name}' of {} is not an integer column",
                self.source
            )
        })
    }
}

impl Frame {
    /// Turn the frame into a `Table`, using the integer column `index_column`
    /// as its index and keeping the other columns in file order. This is how
    /// an ActivitySim checkpoint table (which stores its index as a column)
    /// becomes a model table.
    pub fn into_table(self, name: &str, index_column: &str) -> tm_core::table::Table {
        let position = self
            .names
            .iter()
            .position(|n| n == index_column)
            .unwrap_or_else(|| {
                panic!(
                    "no index column '{index_column}' in {} (have {:?})",
                    self.source, self.names
                )
            });
        let index = self.columns[position].to_i64().unwrap_or_else(|| {
            panic!(
                "index column '{index_column}' of {} is not an integer column",
                self.source
            )
        });
        let mut table = tm_core::table::Table::new(name, index_column, index);
        for (i, (column_name, column)) in self.names.into_iter().zip(self.columns).enumerate() {
            if i != position {
                table
                    .set(&column_name, column)
                    .unwrap_or_else(|e| panic!("{}: {e}", self.source));
            }
        }
        table
    }
}

/// Read a Parquet fixture given a path relative to the fixture root.
pub fn read(relative: &str) -> Frame {
    read_path(&fixtures::path(relative))
}

pub fn read_path(path: &Path) -> Frame {
    let source = path.display().to_string();
    let file = File::open(path).unwrap_or_else(|e| panic!("cannot open {source}: {e}"));
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap_or_else(|e| panic!("cannot read {source}: {e}"));
    let schema = builder.schema().clone();
    let reader = builder
        .with_batch_size(1 << 20)
        .build()
        .unwrap_or_else(|e| panic!("cannot read {source}: {e}"));

    let names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let mut columns: Vec<Option<Column>> = vec![None; names.len()];
    for batch in reader {
        let batch = batch.unwrap_or_else(|e| panic!("bad record batch in {source}: {e}"));
        for (i, name) in names.iter().enumerate() {
            let part = convert(batch.column(i), &source, name);
            columns[i] = Some(match columns[i].take() {
                None => part,
                Some(existing) => append(existing, part, &source, name),
            });
        }
    }
    let columns = columns
        .into_iter()
        .zip(schema.fields())
        .map(|(c, field)| c.unwrap_or_else(|| empty_like(field.data_type(), &source, field.name())))
        .collect();
    Frame {
        names,
        columns,
        source,
    }
}

fn no_nulls(array: &dyn Array, source: &str, name: &str) {
    assert!(
        array.null_count() == 0,
        "column '{name}' of {source} has {} nulls in a type that cannot hold them here",
        array.null_count()
    );
}

fn convert(array: &ArrayRef, source: &str, name: &str) -> Column {
    macro_rules! ints {
        ($arrow:ty, $variant:ident) => {{
            no_nulls(array.as_ref(), source, name);
            Column::$variant(array.as_primitive::<$arrow>().values().to_vec())
        }};
    }
    match array.data_type() {
        DataType::Boolean => {
            no_nulls(array.as_ref(), source, name);
            Column::Bool(array.as_boolean().values().iter().collect())
        }
        DataType::Int8 => ints!(Int8Type, I8),
        DataType::Int16 => ints!(Int16Type, I16),
        DataType::Int32 => ints!(Int32Type, I32),
        DataType::Int64 => ints!(Int64Type, I64),
        DataType::UInt8 => ints!(UInt8Type, U8),
        DataType::UInt16 => ints!(UInt16Type, U16),
        DataType::UInt32 => ints!(UInt32Type, U32),
        DataType::UInt64 => ints!(UInt64Type, U64),
        // A null float is pandas NaN.
        DataType::Float16 => Column::F16(
            array
                .as_primitive::<Float16Type>()
                .iter()
                .map(|v| v.map_or(f32::NAN, |h| h.to_f32()))
                .collect(),
        ),
        DataType::Float32 => Column::F32(
            array
                .as_primitive::<Float32Type>()
                .iter()
                .map(|v| v.unwrap_or(f32::NAN))
                .collect(),
        ),
        DataType::Float64 => Column::F64(
            array
                .as_primitive::<Float64Type>()
                .iter()
                .map(|v| v.unwrap_or(f64::NAN))
                .collect(),
        ),
        DataType::Utf8 => Column::Str(
            array
                .as_string::<i32>()
                .iter()
                .map(|v| v.map(str::to_string))
                .collect(),
        ),
        DataType::LargeUtf8 => Column::Str(
            array
                .as_string::<i64>()
                .iter()
                .map(|v| v.map(str::to_string))
                .collect(),
        ),
        DataType::Utf8View => Column::Str(
            array
                .as_string_view()
                .iter()
                .map(|v| v.map(str::to_string))
                .collect(),
        ),
        // pandas writes an object column with no values (the columns of an
        // empty `DataFrame(columns=...)`) as Arrow null: missing strings.
        DataType::Null => Column::Str(vec![None; array.len()]),
        // A timestamp (the `timestamp` column of ActivitySim's
        // checkpoints.parquet) as its raw integer count of time units.
        DataType::Timestamp(..) => {
            no_nulls(array.as_ref(), source, name);
            let data = array.to_data();
            let values = data.buffers()[0].typed_data::<i64>();
            Column::I64(values[data.offset()..data.offset() + data.len()].to_vec())
        }
        DataType::Dictionary(_, value_type) => {
            let dict = array.as_any_dictionary();
            let categories: Vec<String> = match value_type.as_ref() {
                DataType::Utf8 => dict
                    .values()
                    .as_string::<i32>()
                    .iter()
                    .map(|v| v.unwrap_or("").to_string())
                    .collect(),
                DataType::LargeUtf8 => dict
                    .values()
                    .as_string::<i64>()
                    .iter()
                    .map(|v| v.unwrap_or("").to_string())
                    .collect(),
                other => {
                    panic!("column '{name}' of {source}: dictionary of {other} is not supported")
                }
            };
            let keys = dict.normalized_keys();
            let codes = (0..array.len())
                .map(|row| {
                    if array.is_null(row) {
                        -1
                    } else {
                        i32::try_from(keys[row]).expect("category code fits i32")
                    }
                })
                .collect();
            // Arrow keeps the "ordered" flag on the schema field, not the
            // array. No current comparison needs it, so it is not carried.
            Column::Cat {
                codes,
                categories,
                ordered: false,
            }
        }
        other => panic!(
            "column '{name}' of {source}: Arrow type {other} is not supported by the fixture reader"
        ),
    }
}

fn empty_like(data_type: &DataType, source: &str, name: &str) -> Column {
    match data_type {
        DataType::Boolean => Column::Bool(Vec::new()),
        DataType::Int8 => Column::I8(Vec::new()),
        DataType::Int16 => Column::I16(Vec::new()),
        DataType::Int32 => Column::I32(Vec::new()),
        DataType::Int64 => Column::I64(Vec::new()),
        DataType::UInt8 => Column::U8(Vec::new()),
        DataType::UInt16 => Column::U16(Vec::new()),
        DataType::UInt32 => Column::U32(Vec::new()),
        DataType::UInt64 => Column::U64(Vec::new()),
        DataType::Float16 => Column::F16(Vec::new()),
        DataType::Float32 => Column::F32(Vec::new()),
        DataType::Float64 => Column::F64(Vec::new()),
        DataType::Timestamp(..) => Column::I64(Vec::new()),
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View | DataType::Null => {
            Column::Str(Vec::new())
        }
        DataType::Dictionary(..) => Column::Cat {
            codes: Vec::new(),
            categories: Vec::new(),
            ordered: false,
        },
        other => panic!(
            "column '{name}' of {source}: Arrow type {other} is not supported by the fixture reader"
        ),
    }
}

fn append(existing: Column, part: Column, source: &str, name: &str) -> Column {
    macro_rules! join {
        ($variant:ident, $a:expr, $b:expr) => {{
            let mut a = $a;
            a.extend($b);
            Column::$variant(a)
        }};
    }
    match (existing, part) {
        (Column::Bool(a), Column::Bool(b)) => join!(Bool, a, b),
        (Column::I8(a), Column::I8(b)) => join!(I8, a, b),
        (Column::I16(a), Column::I16(b)) => join!(I16, a, b),
        (Column::I32(a), Column::I32(b)) => join!(I32, a, b),
        (Column::I64(a), Column::I64(b)) => join!(I64, a, b),
        (Column::U8(a), Column::U8(b)) => join!(U8, a, b),
        (Column::U16(a), Column::U16(b)) => join!(U16, a, b),
        (Column::U32(a), Column::U32(b)) => join!(U32, a, b),
        (Column::U64(a), Column::U64(b)) => join!(U64, a, b),
        (Column::F16(a), Column::F16(b)) => join!(F16, a, b),
        (Column::F32(a), Column::F32(b)) => join!(F32, a, b),
        (Column::F64(a), Column::F64(b)) => join!(F64, a, b),
        (Column::Str(a), Column::Str(b)) => join!(Str, a, b),
        (
            Column::Cat {
                mut codes,
                categories,
                ordered,
            },
            Column::Cat {
                codes: more,
                categories: other,
                ..
            },
        ) => {
            assert!(
                categories == other,
                "column '{name}' of {source}: dictionary differs between record batches, which this reader does not merge"
            );
            codes.extend(more);
            Column::Cat {
                codes,
                categories,
                ordered,
            }
        }
        _ => panic!("column '{name}' of {source}: type changes between record batches"),
    }
}
