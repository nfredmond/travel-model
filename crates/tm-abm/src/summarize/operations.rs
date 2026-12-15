//! Deterministic pandas summary operations. Reference: ActivitySim 1.6.0
//! `abm/models/summarize.py:73-230`, and its shipped `summarize.csv`.

use super::{Cell, SummaryTable as Data};
use crate::{Error, Result};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) struct Key(pub Vec<Cell>);
impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Key {}
impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        key_cmp(&self.0, &other.0)
    }
}

pub(super) fn key_cmp(a: &[Cell], b: &[Cell]) -> Ordering {
    a.iter()
        .zip(b)
        .map(|(a, b)| a.cmp(b))
        .find(|o| *o != Ordering::Equal)
        .unwrap_or_else(|| a.len().cmp(&b.len()))
}

pub(super) fn select(d: &Data, names: &[Cell], series: bool) -> Result<Data> {
    let positions: Vec<usize> = names.iter().map(|n| d.position(n)).collect::<Result<_>>()?;
    // A projection copies only the selected cells and index. The donor
    // repeatedly selects one column from the full trip and tour join.
    Ok(Data {
        columns: names.to_vec(),
        rows: d
            .rows
            .iter()
            .map(|r| positions.iter().map(|&i| r[i].clone()).collect())
            .collect(),
        index: d.index.clone(),
        index_names: d.index_names.clone(),
        series,
        name: if series { Some(names[0].text()) } else { None },
        categories: positions
            .iter()
            .enumerate()
            .filter_map(|(i, p)| d.categories.get(p).map(|v| (i, v.clone())))
            .collect(),
        index_categories: d.index_categories.clone(),
    })
}

pub(super) fn series(
    index: Vec<Vec<Cell>>,
    index_names: Vec<Option<String>>,
    values: Vec<Cell>,
    name: Option<String>,
) -> Data {
    Data {
        columns: vec![name.clone().map_or(Cell::Int(0), Cell::Text)],
        rows: values.into_iter().map(|v| vec![v]).collect(),
        index,
        index_names,
        series: true,
        name,
        categories: BTreeMap::new(),
        index_categories: BTreeMap::new(),
    }
}

pub(super) fn aggregate(values: &[Cell], method: &str, compensated: bool) -> Result<Cell> {
    let vals: Vec<_> = values.iter().filter(|v| !v.missing()).collect();
    match method {
        "count" => return Ok(Cell::Int(vals.len() as i64)),
        "nunique" => {
            let unique: BTreeSet<Key> = vals.into_iter().map(|v| Key(vec![v.clone()])).collect();
            return Ok(Cell::Int(unique.len() as i64));
        }
        "min" | "max" => {
            return Ok(vals
                .into_iter()
                .cloned()
                .reduce(|a, b| {
                    if (a.cmp(&b) == Ordering::Greater) == (method == "min") {
                        b
                    } else {
                        a
                    }
                })
                .unwrap_or(Cell::Null));
        }
        "sum" | "mean" => {}
        _ => {
            return Err(Error::new(format!(
                "unsupported summary reduction '{method}'"
            )));
        }
    }
    if method == "sum"
        && vals
            .iter()
            .all(|v| matches!(v, Cell::Int(_) | Cell::Bool(_)))
    {
        let mut sum = 0i64;
        for v in vals {
            let n = match v {
                Cell::Int(n) => *n,
                Cell::Bool(b) => i64::from(*b),
                _ => unreachable!(),
            };
            sum = sum
                .checked_add(n)
                .ok_or_else(|| Error::new("summary integer sum overflow is unsupported"))?;
        }
        return Ok(Cell::Int(sum));
    }
    let mut sum = 0.;
    let mut correction = 0.;
    for v in &vals {
        let n = v.number()?;
        let adjusted = if compensated { n - correction } else { n };
        let next = sum + adjusted;
        correction = (next - sum) - adjusted;
        if correction.is_nan() {
            correction = 0.;
        }
        sum = next;
    }
    if method == "mean" {
        sum /= vals.len() as f64;
    }
    Ok(Cell::numeric(sum))
}

pub(super) fn reduce(d: &Data, method: &str) -> Result<super::engine::Val<'static>> {
    let values: Vec<Cell> = (0..d.columns.len())
        .map(|i| {
            aggregate(
                &d.rows.iter().map(|r| r[i].clone()).collect::<Vec<_>>(),
                method,
                false,
            )
        })
        .collect::<Result<_>>()?;
    if d.series {
        return Ok(super::engine::Val::Scalar(values[0].clone()));
    }
    Ok(super::engine::Val::owned(series(
        d.columns.iter().cloned().map(|c| vec![c]).collect(),
        vec![None],
        values,
        None,
    )))
}

pub(super) fn group(
    d: &Data,
    keys: &[Cell],
    selected: Option<(&[Cell], bool)>,
    method: &str,
) -> Result<Data> {
    if keys.is_empty() {
        return Err(Error::new("summary groupby requires at least one key"));
    }
    let positions = keys
        .iter()
        .map(|k| d.position(k))
        .collect::<Result<Vec<_>>>()?;
    let mut grouped: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
    for (i, row) in d.rows.iter().enumerate() {
        let key: Vec<Cell> = positions.iter().map(|&p| row[p].clone()).collect();
        if key.iter().any(Cell::missing) {
            continue;
        }
        grouped.entry(Key(key)).or_default().push(i);
    }
    let mut groups: Vec<(Vec<Cell>, Vec<usize>)> =
        grouped.into_iter().map(|(k, v)| (k.0, v)).collect();
    // pandas defaults to observed=False for categorical keys. Build the full
    // product in sorted key order, including unobserved category combinations.
    if positions.iter().any(|p| d.categories.contains_key(p)) {
        let mut product = vec![vec![]];
        for p in &positions {
            let mut levels = d.categories.get(p).cloned().unwrap_or_else(|| {
                // pandas factorizes each grouper independently, before rows
                // with a missing value in another key are dropped. Such a
                // level still appears in the categorical Cartesian product.
                let mut v: Vec<Cell> = d.rows.iter().map(|r| r[*p].clone()).collect();
                v.sort_by(Cell::cmp);
                v.dedup();
                v
            });
            levels.retain(|v| !v.missing());
            if product
                .len()
                .checked_mul(levels.len())
                .is_none_or(|n| n > 1_000_000)
            {
                return Err(Error::new(
                    "summary categorical group product exceeds 1000000 groups",
                ));
            }
            product = product
                .into_iter()
                .flat_map(|prefix| {
                    levels.iter().map(move |v| {
                        let mut k = prefix.clone();
                        k.push(v.clone());
                        k
                    })
                })
                .collect();
        }
        let mut seen = groups
            .iter()
            .map(|(k, _)| Key(k.clone()))
            .collect::<BTreeSet<_>>();
        for key in product {
            if seen.insert(Key(key.clone())) {
                groups.push((key, vec![]));
            }
        }
    }
    groups.sort_by(|(a, _), (b, _)| {
        for (n, p) in positions.iter().enumerate() {
            let c = if let Some(levels) = d.categories.get(p) {
                levels
                    .iter()
                    .position(|v| v == &a[n])
                    .cmp(&levels.iter().position(|v| v == &b[n]))
            } else {
                a[n].cmp(&b[n])
            };
            if c != Ordering::Equal {
                return c;
            }
        }
        Ordering::Equal
    });
    let (columns, is_series) = if method == "size" {
        (vec![Cell::Int(0)], true)
    } else if let Some((names, s)) = selected {
        (names.to_vec(), s)
    } else {
        (
            d.columns
                .iter()
                .filter(|n| !keys.contains(n))
                .cloned()
                .collect(),
            false,
        )
    };
    let selected_positions = if method == "size" {
        vec![]
    } else {
        columns
            .iter()
            .map(|c| d.position(c))
            .collect::<Result<Vec<_>>>()?
    };
    let mut rows = Vec::new();
    for (_, members) in &groups {
        if method == "size" {
            rows.push(vec![Cell::Int(members.len() as i64)]);
        } else {
            rows.push(
                selected_positions
                    .iter()
                    .map(|&p| {
                        aggregate(
                            &members
                                .iter()
                                .map(|&i| d.rows[i][p].clone())
                                .collect::<Vec<_>>(),
                            method,
                            true,
                        )
                    })
                    .collect::<Result<_>>()?,
            );
        }
    }
    let name = if is_series && method != "size" {
        Some(columns[0].text())
    } else {
        None
    };
    let index_categories = positions
        .iter()
        .enumerate()
        .filter_map(|(i, p)| d.categories.get(p).map(|v| (i, v.clone())))
        .collect();
    Ok(Data {
        columns,
        rows,
        index: groups.into_iter().map(|(k, _)| k).collect(),
        index_names: keys.iter().map(|k| Some(k.text())).collect(),
        series: is_series,
        name,
        categories: BTreeMap::new(),
        index_categories,
    })
}

pub(super) fn reset_index(d: &Data) -> Result<Data> {
    let mut names: Vec<String> = d
        .index_names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            n.clone().unwrap_or_else(|| {
                if d.index_names.len() == 1 {
                    "index".into()
                } else {
                    format!("level_{i}")
                }
            })
        })
        .collect();
    let mut columns: Vec<Cell> = names.drain(..).map(Cell::Text).collect();
    if d.series {
        columns.push(Cell::Text(d.name.clone().unwrap_or_else(|| "0".into())));
    } else {
        columns.extend(d.columns.clone());
    }
    let rows = d
        .rows
        .iter()
        .zip(&d.index)
        .map(|(r, k)| {
            let mut out = k.clone();
            out.extend(r.clone());
            out
        })
        .collect();
    let mut out = Data::new(vec![], vec![])?;
    out.columns = columns;
    out.rows = rows;
    out.categories = d.index_categories.clone();
    for (p, c) in &d.categories {
        out.categories.insert(d.index_names.len() + p, c.clone());
    }
    out.index = (0..d.rows.len())
        .map(|i| vec![Cell::Int(i as i64)])
        .collect();
    out.validate()?;
    Ok(out)
}

pub(super) fn transpose(d: &Data) -> Result<Data> {
    if d.series || d.index_names.len() != 1 {
        return Err(Error::new(
            "summary transpose requires a DataFrame with one index level",
        ));
    }
    let out = Data {
        columns: d.index.iter().map(|k| k[0].clone()).collect(),
        rows: (0..d.columns.len())
            .map(|j| d.rows.iter().map(|r| r[j].clone()).collect())
            .collect(),
        index: d.columns.iter().cloned().map(|c| vec![c]).collect(),
        index_names: vec![None],
        series: false,
        name: None,
        categories: BTreeMap::new(),
        index_categories: BTreeMap::new(),
    };
    out.validate()?;
    Ok(out)
}

pub(super) fn unstack(d: &Data, level: i64) -> Result<Data> {
    if !d.series || d.index_names.len() != 2 || ![-1, 1, -2, 0].contains(&level) {
        return Err(Error::new(
            "summary unstack supports Series with two index levels",
        ));
    }
    let col_level = if level < 0 {
        (2 + level) as usize
    } else {
        level as usize
    };
    let row_level = 1 - col_level;
    let mut columns: Vec<Cell> = d.index.iter().map(|k| k[col_level].clone()).collect();
    let cmp_level = |level: usize, a: &Cell, b: &Cell| {
        if let Some(levels) = d.index_categories.get(&level) {
            levels
                .iter()
                .position(|v| v == a)
                .cmp(&levels.iter().position(|v| v == b))
        } else {
            a.cmp(b)
        }
    };
    columns.sort_by(|a, b| cmp_level(col_level, a, b));
    columns.dedup();
    let mut index: Vec<Cell> = d.index.iter().map(|k| k[row_level].clone()).collect();
    index.sort_by(|a, b| cmp_level(row_level, a, b));
    index.dedup();
    let rows = index
        .iter()
        .map(|key| {
            columns
                .iter()
                .map(|col| {
                    d.index
                        .iter()
                        .position(|k| &k[row_level] == key && &k[col_level] == col)
                        .map_or(Cell::Null, |i| d.rows[i][0].clone())
                })
                .collect()
        })
        .collect();
    let index_categories = d
        .index_categories
        .get(&row_level)
        .map(|v| (0, v.clone()))
        .into_iter()
        .collect();
    Ok(Data {
        columns,
        rows,
        index: index.into_iter().map(|k| vec![k]).collect(),
        index_names: vec![d.index_names[row_level].clone()],
        series: false,
        name: None,
        categories: BTreeMap::new(),
        index_categories,
    })
}

pub(super) fn merge(
    left: &Data,
    right: &Data,
    on: &str,
    suffix: bool,
    how_left: bool,
) -> Result<Data> {
    let key = left.position(&Cell::Text(on.into()))?;
    if right.index_names.len() != 1 {
        return Err(Error::new("summary merge requires a single right index"));
    }
    let overlaps: Vec<Cell> = left
        .columns
        .iter()
        .filter(|x| right.columns.contains(x))
        .cloned()
        .collect();
    if !suffix && !overlaps.is_empty() {
        return Err(Error::new(
            "summary merge overlapping columns requires explicit trip/tour merge",
        ));
    }
    let mut columns: Vec<Cell> = left
        .columns
        .iter()
        .map(|c| {
            if overlaps.contains(c) {
                Cell::Text(format!("{}_trip", c.text()))
            } else {
                c.clone()
            }
        })
        .collect();
    columns.extend(right.columns.iter().map(|c| {
        if overlaps.contains(c) {
            Cell::Text(format!("{}_tour", c.text()))
        } else {
            c.clone()
        }
    }));
    let mut out = Data::new(vec![], vec![])?;
    out.columns = columns;
    let mut right_positions: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
    for (i, k) in right.index.iter().enumerate() {
        right_positions.entry(Key(k.clone())).or_default().push(i);
    }
    for (i, r) in left.rows.iter().enumerate() {
        let matches = right_positions
            .get(&Key(vec![r[key].clone()]))
            .map_or(&[][..], Vec::as_slice);
        if matches.is_empty() && how_left {
            let mut row = Vec::with_capacity(out.columns.len());
            row.extend_from_slice(r);
            row.resize(out.columns.len(), Cell::Null);
            out.rows.push(row);
            out.index.push(left.index[i].clone());
        }
        for &j in matches {
            let mut row = Vec::with_capacity(out.columns.len());
            row.extend_from_slice(r);
            row.extend_from_slice(&right.rows[j]);
            out.rows.push(row);
            out.index.push(left.index[i].clone());
        }
    }
    out.index_names = left.index_names.clone();
    out.categories = left.categories.clone();
    for (j, c) in &right.categories {
        out.categories.insert(left.columns.len() + j, c.clone());
    }
    Ok(out)
}

pub(super) fn merge_trips(trips: &Data, tours: &Data) -> Result<Data> {
    // pandas drop(columns=...) raises for either absent source column.
    tours.position(&Cell::Text("person_id".into()))?;
    tours.position(&Cell::Text("household_id".into()))?;
    let names: Vec<_> = tours
        .columns
        .iter()
        .filter(|x| {
            ![
                Cell::Text("person_id".into()),
                Cell::Text("household_id".into()),
            ]
            .contains(x)
        })
        .cloned()
        .collect();
    merge(trips, &select(tours, &names, false)?, "tour_id", true, true)
}

/// Only `{rank}` quantile labels are currently supported. Upstream qcut ranks
/// sorted values with method=first; labels are ranks of *observed* intervals,
/// rather than the raw qcut code when some intervals are empty.
pub(super) fn quantiles(d: &Data, bins: usize, format: &str) -> Result<Data> {
    if !d.series || bins == 0 || bins > 10000 || format != "{rank}" {
        return Err(Error::new(
            "summary quantiles supports a Series, 1..10000 bins and label_format='{rank}'",
        ));
    }
    let positions =
        super::sort::positions(&d.rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>())?;
    let n = positions
        .iter()
        .filter(|&&i| !d.rows[i][0].missing())
        .count();
    if n < 2 {
        return Err(Error::new(
            "summary quantiles requires at least two nonmissing values",
        ));
    }
    // pandas 2.3.2 reshape/tile.py:336-338 uses linspace and quantile.
    // array_algos/quantile.py:97-100 converts to percent before NumPy
    // divides by 100. Preserve that rounding, including the exact endpoint.
    // On 8,212 observations the fifth of seven edges falls just below 5,866.
    let step = 1.0 / bins as f64;
    let upper = |b: usize| {
        if b == bins {
            n as f64
        } else {
            let fraction = (b as f64 * step * 100.0) / 100.0;
            // Interpolation between adjacent integer ranks has unit slope.
            1.0 + (n - 1) as f64 * fraction
        }
    };
    // Visit the ordered ranks and edges once. A jump over empty intervals
    // still advances the label by only one (summarize.py:construct_bin_labels).
    let mut b = 1;
    let mut edge = upper(b);
    let mut last = 0;
    let mut rank = 0_i64;
    let values = (0..positions.len())
        .map(|r| {
            if r >= n {
                return Cell::Text("nan".into());
            }
            while (r + 1) as f64 > edge && b < bins {
                b += 1;
                edge = upper(b);
            }
            if last != b {
                rank += 1;
                last = b;
            }
            if n < positions.len() {
                Cell::Text(format!("{rank}.0"))
            } else {
                Cell::Int(rank)
            }
        })
        .collect();
    Ok(series(
        positions.iter().map(|&i| d.index[i].clone()).collect(),
        d.index_names.clone(),
        values,
        None,
    ))
}

pub(super) fn spaced(d: &Data, lower: f64, interval: f64, format: &str) -> Result<Data> {
    super::classify::spaced(d, lower, interval, format)
}
