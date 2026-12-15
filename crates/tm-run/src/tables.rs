//! CSV writing: model tables as planners open them, and constant columns
//! (the status label) added to CSV text other crates write.
//!
//! Numbers are written with Rust's shortest round-trip formatting, which is
//! the same on every machine, so a file's bytes depend only on its values.

use std::io::Write;

use tm_core::table::{Column, Table};

/// Text of one cell. Floats use the shortest form that reads back to the
/// same value; NaN is an empty cell.
pub fn cell(c: &Column, row: usize) -> String {
    match c {
        Column::Bool(v) => if v[row] { "True" } else { "False" }.to_string(),
        Column::I8(v) => v[row].to_string(),
        Column::I16(v) => v[row].to_string(),
        Column::I32(v) => v[row].to_string(),
        Column::I64(v) => v[row].to_string(),
        Column::U8(v) => v[row].to_string(),
        Column::U16(v) => v[row].to_string(),
        Column::U32(v) => v[row].to_string(),
        Column::U64(v) => v[row].to_string(),
        Column::F16(v) | Column::F32(v) => float32(v[row]),
        Column::F64(v) => float(v[row]),
        Column::Str(v) => v[row].clone().unwrap_or_default(),
        Column::Cat {
            codes, categories, ..
        } => {
            let k = codes[row];
            if k < 0 {
                String::new()
            } else {
                categories[k as usize].clone()
            }
        }
    }
}

pub fn float(x: f64) -> String {
    if x.is_nan() {
        String::new()
    } else {
        x.to_string()
    }
}

fn float32(x: f32) -> String {
    if x.is_nan() {
        String::new()
    } else {
        x.to_string()
    }
}

/// Writes a model table as CSV: the index column first, then every column,
/// then `model_status`.
pub fn table_csv(t: &Table, status: &str) -> Vec<u8> {
    let mut w = csv::Writer::from_writer(Vec::new());
    let mut header: Vec<&str> = vec![t.index_name()];
    header.extend(t.column_names().iter().map(String::as_str));
    header.push("model_status");
    w.write_record(&header).expect("write to memory");
    let cols: Vec<&Column> = t
        .column_names()
        .iter()
        .map(|n| t.column(n).expect("listed"))
        .collect();
    let mut row: Vec<String> = Vec::with_capacity(cols.len() + 2);
    for r in 0..t.len() {
        row.clear();
        row.push(t.index()[r].to_string());
        for c in &cols {
            row.push(cell(c, r));
        }
        row.push(status.to_string());
        w.write_record(&row).expect("write to memory");
    }
    w.into_inner().expect("flush to memory")
}

/// Adds columns with one value in every row to CSV text.
pub fn add_constant_columns(text: &[u8], cols: &[(&str, &str)]) -> Result<Vec<u8>, String> {
    let mut r = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(false)
        .from_reader(text);
    let mut w = csv::Writer::from_writer(Vec::new());
    let mut first = true;
    for rec in r.records() {
        let rec = rec.map_err(|e| format!("reading CSV text: {e}"))?;
        let mut out: Vec<&str> = rec.iter().collect();
        for (name, value) in cols {
            out.push(if first { name } else { value });
        }
        first = false;
        w.write_record(&out).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())?;
    w.into_inner().map_err(|e| e.to_string())
}

/// A simple CSV builder for summary tables.
pub struct CsvOut {
    w: csv::Writer<Vec<u8>>,
}

impl CsvOut {
    pub fn new(header: &[&str]) -> Self {
        let mut w = csv::Writer::from_writer(Vec::new());
        w.write_record(header).expect("write to memory");
        CsvOut { w }
    }

    pub fn row<S: AsRef<str>>(&mut self, cells: &[S]) {
        self.w
            .write_record(cells.iter().map(|c| c.as_ref()))
            .expect("write to memory");
    }

    pub fn finish(self) -> Vec<u8> {
        let mut w = self.w;
        w.flush().expect("flush to memory");
        w.into_inner().expect("flush to memory")
    }
}

/// Writes bytes through a buffered file.
pub fn write_all(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(bytes)?;
    f.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_columns_are_appended() {
        let out = add_constant_columns(b"a,b\n1,2\n3,\"x,y\"\n", &[("s", "t u")]).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "a,b,s\n1,2,t u\n3,\"x,y\",t u\n"
        );
    }

    #[test]
    fn tables_write_index_columns_and_status() {
        let mut t = Table::new("x", "id", vec![2, 1]);
        t.set("v", Column::F64(vec![0.5, f64::NAN])).unwrap();
        t.set(
            "m",
            Column::Cat {
                codes: vec![1, -1],
                categories: vec!["A".into(), "B".into()],
                ordered: false,
            },
        )
        .unwrap();
        let s = String::from_utf8(table_csv(&t, "st")).unwrap();
        assert_eq!(s, "id,v,m,model_status\n2,0.5,B,st\n1,,,st\n");
    }
}
