//! `compute_accessibility` (`abm/models/accessibility.py`).

use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::assign;
use tm_expr::value::{Frame, Index};

use crate::error::{Error, Result, bail};
use crate::host::{numpy_function, skim_wrapper};
use crate::pipeline::Pipeline;
use crate::steps::expressions::assignment_rows;

/// `compute_accessibility` (`abm/models/accessibility.py:208-302`): build
/// one row per origin and destination zone, evaluate the accessibility spec
/// over it, and for each result column sum each origin's destinations and
/// take `log1p` (`_accumulate_accessibility`, `:57-69`). With `chunk_size`
/// 0 the origins form one chunk.
pub fn compute_accessibility(p: &mut Pipeline) -> Result<()> {
    let settings = p.config().accessibility()?;
    let rows = assignment_rows(p, &settings.spec)?;
    let land_use = p.dataframe("land_use")?;
    let accessibility = p.dataframe("accessibility")?;
    // accessibility.py:243-249
    if !accessibility.column_names().is_empty() {
        bail!(
            "accessibility table is not empty. Columns:{:?}",
            accessibility.column_names()
        );
    }
    if p.skims().is_none() {
        bail!("compute_accessibility needs skims (Pipeline::set_skims)");
    }

    // accessibility.py:103-131: orig repeats each origin, dest tiles the
    // destinations; land use columns are tiled, origin columns repeated.
    let orig_zones = accessibility.index().to_vec();
    let dest_zones = land_use.index().to_vec();
    let (no, nd) = (orig_zones.len(), dest_zones.len());
    let n = no * nd;
    let mut od = Frame::new(Index::new(None, (0..n as i64).collect()));
    od.set(
        "orig",
        Column::I64(
            orig_zones
                .iter()
                .flat_map(|&o| std::iter::repeat_n(o, nd))
                .collect(),
        ),
    );
    od.set(
        "dest",
        Column::I64((0..no).flat_map(|_| dest_zones.iter().copied()).collect()),
    );
    let tile: Vec<usize> = (0..no).flat_map(|_| 0..nd).collect();
    for c in &settings.land_use_columns {
        od.set(c, land_use.column(c)?.take(&tile));
    }
    if !settings.land_use_columns_orig.is_empty() {
        // The origins are the accessibility rows, matched to land use by zone.
        let by_id = land_use.positions_by_id()?;
        let orig_rows: Vec<usize> = orig_zones
            .iter()
            .map(|z| {
                by_id
                    .get(z)
                    .copied()
                    .ok_or_else(|| Error::new(format!("zone {z} not in land use")))
            })
            .collect::<Result<_>>()?;
        let repeat: Vec<usize> = orig_rows
            .iter()
            .flat_map(|&r| std::iter::repeat_n(r, nd))
            .collect();
        for c in &settings.land_use_columns_orig {
            od.set(
                &format!("landuse_orig_{c}"),
                land_use.column(c)?.take(&repeat),
            );
        }
    }
    let od = Rc::new(od);

    // accessibility.py:145-155: log, exp, network_los, CONSTANTS, and the
    // two skim wrappers, after the global constants.
    let constants = settings.constants.clone();
    let results = {
        let mut host = p.host();
        host.bind("log", numpy_function("log"))
            .bind("exp", numpy_function("exp"))
            .bind_network_los()
            .bind_mapping(&constants)
            .bind(
                "skim_od",
                skim_wrapper("orig", "dest", None, Some(od.clone())),
            )
            .bind(
                "skim_do",
                skim_wrapper("dest", "orig", None, Some(od.clone())),
            );
        let (out, _) = assign::assign_variables(&mut host, &rows, od, None)
            .map_err(|e| Error::new(e.to_string()).context(&settings.spec))?;
        out
    };

    // accessibility.py:172-179
    let mut out = accessibility;
    for (name, c) in results.names.iter().zip(&results.columns) {
        let Column::F64(v) = c else {
            bail!(
                "accessibility column {name} is {}; the kernel is ported for float64 only",
                c.dtype()
            );
        };
        let acc = tm_choice::accessibility::accumulate_accessibility(v, no, nd)
            .map_err(|e| Error::new(e.to_string()))?;
        out.set(name, Column::F64(acc))?;
    }
    p.add_table(out)
}
