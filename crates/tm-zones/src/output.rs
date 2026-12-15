//! Writers: `land_use.csv` for the engine and the notices file.
//!
//! The engine reads `land_use.csv` with pandas' rules (`tm-abm`'s
//! `pandas_csv`), which type a column from its text: a column whose every
//! value is a whole number with no decimal point becomes int64, anything else
//! float64. Columns that are floats in the MTC example (`TOTACRE`,
//! `RESACRE`, `CIACRE`, `PRKCST`, `OPRKCST`, `HSENROLL`, `COLLFTE`,
//! `COLLPTE`, `TERMINAL`) are therefore always written with a decimal point,
//! and integer columns never are.

use std::fmt::Write as _;

use crate::landuse::{LAND_USE_COLUMNS, LandUseTable};
use crate::notice::ZoneNotice;

/// A float with at least one decimal place, in Rust's shortest round-trip form.
fn float(x: f64) -> String {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{x:.1}")
    } else {
        format!("{x}")
    }
}

/// `land_use.csv` in the column order of the MTC example, comma-separated,
/// `\n` line endings, no index column.
pub fn land_use_csv(t: &LandUseTable) -> String {
    let mut s = LAND_USE_COLUMNS.join(",");
    s.push('\n');
    for r in &t.rows {
        let _ = writeln!(
            s,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            r.TAZ,
            r.DISTRICT,
            r.SD,
            r.COUNTY,
            r.TOTHH,
            r.TOTPOP,
            float(r.TOTACRE),
            float(r.RESACRE),
            float(r.CIACRE),
            r.TOTEMP,
            r.AGE0519,
            r.RETEMPN,
            r.FPSEMPN,
            r.HEREMPN,
            r.OTHEMPN,
            r.AGREMPN,
            r.MWTEMPN,
            float(r.PRKCST),
            float(r.OPRKCST),
            r.area_type,
            float(r.HSENROLL),
            float(r.COLLFTE),
            float(r.COLLPTE),
            r.TOPOLOGY,
            float(r.TERMINAL),
        );
    }
    s
}

/// Notices as pretty JSON, in their sorted order.
pub fn notices_json(notices: &[ZoneNotice]) -> String {
    serde_json::to_string_pretty(notices).expect("notices serialize")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landuse::{LandUseRow, LandUseTable};
    use tm_abm::pandas_csv::{CsvColumn, CsvOptions, read_str};

    fn row(taz: u32, acres: f64) -> LandUseRow {
        LandUseRow {
            TAZ: taz,
            DISTRICT: 1,
            SD: 1,
            COUNTY: 50007,
            TOTHH: 10,
            TOTPOP: 25,
            TOTACRE: acres,
            RESACRE: 3.0,
            CIACRE: 0.0,
            TOTEMP: 4,
            AGE0519: 5,
            RETEMPN: 1,
            FPSEMPN: 1,
            HEREMPN: 1,
            OTHEMPN: 1,
            AGREMPN: 0,
            MWTEMPN: 0,
            PRKCST: 0.0,
            OPRKCST: 0.0,
            area_type: 5,
            HSENROLL: 0.0,
            COLLFTE: 0.0,
            COLLPTE: 0.0,
            TOPOLOGY: 1,
            TERMINAL: 0.89742,
            area_type_density: 1.0,
        }
    }

    #[test]
    fn engine_reader_sees_the_example_column_types() {
        let t = LandUseTable {
            rows: vec![row(1, 20.0), row(2, 247.1054)],
            notices: vec![],
            geoids: vec![],
        };
        let text = land_use_csv(&t);
        assert!(text.starts_with("TAZ,DISTRICT,SD,COUNTY,TOTHH,TOTPOP,TOTACRE,"));
        assert!(text.contains(",20.0,3.0,0.0,"), "{text}");
        let frame = read_str(&text, CsvOptions::default()).unwrap();
        assert_eq!(frame.len(), 2);
        assert_eq!(frame.names, LAND_USE_COLUMNS);
        // The example land_use.csv's types, column by column.
        let floats = [
            "TOTACRE", "RESACRE", "CIACRE", "PRKCST", "OPRKCST", "HSENROLL", "COLLFTE", "COLLPTE",
            "TERMINAL",
        ];
        for name in LAND_USE_COLUMNS {
            let c = frame.column(name).unwrap();
            let want = if floats.contains(&name) {
                "float64"
            } else {
                "int64"
            };
            assert_eq!(c.dtype_name(), want, "{name}");
        }
        assert_eq!(
            frame.column("COUNTY"),
            Some(&CsvColumn::Int(vec![50007, 50007]))
        );
        assert_eq!(
            frame.column("TOTACRE"),
            Some(&CsvColumn::Float(vec![20.0, 247.1054]))
        );
    }

    /// The example table this crate's column types are measured against.
    /// Fixtures are built locally and are not in git; a missing fixture
    /// fails the test and never skips it.
    fn example_land_use(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| {
            panic!(
                "the prototype_mtc fixture {} cannot be read ({e}); build the fixtures with \
                 reference/activitysim/build_fixtures.py",
                path.display()
            )
        })
    }

    #[test]
    #[should_panic(expected = "fixture")]
    fn a_missing_fixture_fails_the_type_check() {
        example_land_use(std::path::Path::new("no/such/fixtures/land_use.csv"));
    }

    #[test]
    fn example_file_has_the_same_types() {
        // The engine's fixture types these columns the same way.
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/prototype_mtc/inputs/land_use.csv");
        let text = example_land_use(&p);
        let ex = read_str(&text, CsvOptions::default()).unwrap();
        let ours = read_str(
            &land_use_csv(&LandUseTable {
                rows: vec![row(1, 20.0)],
                notices: vec![],
                geoids: vec![],
            }),
            CsvOptions::default(),
        )
        .unwrap();
        for name in LAND_USE_COLUMNS {
            assert_eq!(
                ours.column(name).unwrap().dtype_name(),
                ex.column(name).unwrap().dtype_name(),
                "{name}"
            );
        }
    }

    #[test]
    fn floats_always_carry_a_decimal_point() {
        assert_eq!(float(0.0), "0.0");
        assert_eq!(float(12.0), "12.0");
        assert_eq!(float(0.25), "0.25");
        assert_eq!(float(5.89564), "5.89564");
    }
}
