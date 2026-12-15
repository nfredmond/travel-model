//! Stage 7, skims: the 826 matrices the donor model reads, from the road,
//! walk, and bicycle networks and the transit timetable.
//!
//! **How a region without toll roads or carpool lanes fills the road skims.**
//! The donor's specs make the toll modes available only where the value toll
//! is positive (`sovtoll_available`, `hov2toll_available`, and
//! `hov3toll_available` test `*TOLL_VTOLL > 0` in
//! `tour_mode_choice_annotate_choosers_preprocessor.csv` and
//! `trip_mode_choice_annotate_trips_preprocessor.csv`), and every other mode
//! where its time is positive. So, for each period:
//!
//! - `SOV_TIME` and `SOV_DIST` are the car time and distance on the
//!   shortest-time path at that period's link times; `HOV2_*` and `HOV3_*`
//!   equal them (no carpool lanes);
//! - `SOVTOLL_*`, `HOV2TOLL_*`, `HOV3TOLL_*` time and distance equal the
//!   non-toll ones and `*_VTOLL` is 0, so the toll modes are never
//!   available, which is how the example's own skims fill them (every
//!   `*TOLL_VTOLL` in `skims.omx` is 0 and every toll time equals the
//!   non-toll time);
//! - `*_BTOLL` (bridge tolls) are 0.
//!
//! The plain `DIST` is the free-flow car distance, fixed for the run. Four
//! specs divide by it (the drive-to-transit access ratio in tour and trip
//! mode choice), so it must be positive: intrazonal distance is half the
//! nearest neighbor's, and any value at or below 0.01 mile is raised to
//! 0.01 mile. `DISTWALK` and `DISTBIKE` are network distances; a pair the
//! walk or bicycle network does not connect takes the car distance.
//!
//! Transit skims come from `tm-transit` under the 718 names the specs read;
//! a region with no usable feed gets zeros, which makes every transit mode
//! unavailable. Drive access to transit (`DRV_*_WLK_*` going out and
//! `WLK_*_DRV_*` coming home) follows Travel Model One's rules on the
//! free-flow car skim, from OpenStreetMap park-and-ride lots and the stops
//! of premium routes (see [`crate::transit`]; decision 129). One road skim
//! serves every period's drive to the lot, and kiss-and-ride is not built.
//!
//! Before the run, [`check_spec_skims`] reads every spec in the pack and
//! stops the run if one names a skim the set lacks.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tm_abm::los::{SkimSource, SkimValues};
use tm_roadnet::CarSkims;

use crate::context::{RunContext, read_file, write_file, write_with};
use crate::regionbuild::RegionState;
use crate::tables::{CsvOut, add_constant_columns};
use crate::{MODEL_STATUS, Result, RunError, Stage};

/// The model's five time periods, as `network_los.yaml` labels them.
pub const PERIODS: [&str; 5] = ["EA", "AM", "MD", "PM", "EV"];

/// Storage for the base regional skim cells alone, in bytes. The free-flow,
/// bicycle and walk distances and five periods of car time and distance
/// each have a float64 source and a float32 demand buffer. Shared mode
/// names and zero toll matrices do not add another array. Transit, network
/// data, households and temporary working memory are additional.
pub fn base_skim_bytes(zones: usize) -> Option<u64> {
    let n = u64::try_from(zones).ok()?;
    let per_pair = ((3 + 2 * PERIODS.len()) * (size_of::<f64>() + size_of::<f32>())) as u64;
    n.checked_mul(n)?.checked_mul(per_pair)
}

/// Smallest distance a skim cell may hold, miles.
pub const MIN_DIST_MI: f64 = 0.01;

/// Smallest car time a skim cell may hold, minutes.
pub const MIN_TIME_MIN: f64 = 0.01;

/// Every skim the demand model reads.
#[derive(Clone, Debug)]
pub struct SkimSet {
    pub zone_ids: Vec<i64>,
    /// Car time and distance by period, in [`PERIODS`] order.
    pub car: Vec<CarSkims>,
    /// Free-flow car distance (`DIST`).
    pub dist: Vec<f64>,
    pub walk: Vec<f64>,
    pub bike: Vec<f64>,
    /// Transit skims by name (`WLK_LOC_WLK_TOTIVT__AM`, ...); names with no
    /// matrix are zero.
    pub transit: Vec<(String, Vec<f64>)>,
    pub transit_names: Vec<String>,
    /// Walking distance from each zone to its nearest stop, miles; 0 where
    /// no stop is within walking distance.
    pub access_miles: Vec<f64>,
    /// Zone pairs with a drive access path, by path and period.
    pub drive_pairs: Vec<DrivePairs>,
}

impl SkimSet {
    pub fn zones(&self) -> usize {
        self.zone_ids.len()
    }

    fn period(&self, p: &str) -> Option<usize> {
        PERIODS.iter().position(|x| *x == p)
    }

    /// Replaces the car skims of every period.
    pub fn set_car(&mut self, car: Vec<CarSkims>) {
        assert_eq!(car.len(), PERIODS.len());
        self.car = car.into_iter().map(clean_car).collect();
    }
}

/// Raises car times and distances to their floors (a zero would make a mode
/// unavailable or divide by zero).
pub fn clean_car(mut c: CarSkims) -> CarSkims {
    for t in c.time_min.iter_mut() {
        if *t < MIN_TIME_MIN {
            *t = MIN_TIME_MIN;
        }
    }
    for d in c.distance_mi.iter_mut() {
        if *d < MIN_DIST_MI {
            *d = MIN_DIST_MI;
        }
    }
    c
}

impl SkimSource for SkimSet {
    fn shape(&self) -> (usize, usize) {
        (self.zones(), self.zones())
    }

    /// Zone IDs are 1 to N in order, so the store maps them by offset.
    fn zone_ids(&self) -> Option<Vec<i64>> {
        Some(self.zone_ids.clone())
    }

    fn matrix_names(&self) -> Vec<String> {
        let mut v = vec!["DIST".to_string(), "DISTBIKE".into(), "DISTWALK".into()];
        for base in ["SOV", "HOV2", "HOV3"] {
            for toll in ["", "TOLL"] {
                for f in ["TIME", "DIST", "BTOLL"].iter().chain(if toll.is_empty() {
                    [].iter()
                } else {
                    ["VTOLL"].iter()
                }) {
                    for p in PERIODS {
                        v.push(format!("{base}{toll}_{f}__{p}"));
                    }
                }
            }
        }
        v.extend(self.transit_names.iter().cloned());
        v
    }

    fn read_matrix(&self, name: &str) -> tm_abm::Result<Vec<f64>> {
        match self.matrix_values(name)? {
            SkimValues::Owned(m) => Ok(m),
            SkimValues::Borrowed(m) => Ok(m.to_vec()),
            SkimValues::Zero => Ok(vec![0.0; self.zones() * self.zones()]),
        }
    }

    fn matrix_values(&self, name: &str) -> tm_abm::Result<SkimValues<'_>> {
        use SkimValues::{Borrowed, Zero};
        match name {
            "DIST" => return Ok(Borrowed(&self.dist)),
            "DISTWALK" => return Ok(Borrowed(&self.walk)),
            "DISTBIKE" => return Ok(Borrowed(&self.bike)),
            _ => {}
        }
        let Some((base, period)) = name.split_once("__") else {
            return Err(tm_abm::Error::new(format!("no skim '{name}'")));
        };
        if base.starts_with("SOV") || base.starts_with("HOV") {
            let Some(pi) = self.period(period) else {
                return Err(tm_abm::Error::new(format!("no skim '{name}'")));
            };
            let field = base.rsplit('_').next().unwrap_or("");
            let car = &self.car[pi];
            return match field {
                "TIME" => Ok(Borrowed(&car.time_min)),
                "DIST" => Ok(Borrowed(&car.distance_mi)),
                "BTOLL" | "VTOLL" => Ok(Zero),
                _ => Err(tm_abm::Error::new(format!("no skim '{name}'"))),
            };
        }
        if self.transit_names.iter().any(|t| t == name) {
            return Ok(self
                .transit
                .iter()
                .find(|(t, _)| t == name)
                .map_or(Zero, |(_, m)| Borrowed(m)));
        }
        Err(tm_abm::Error::new(format!("no skim '{name}'")))
    }
}

/// A skim name a spec reads: a plain name, or a name the spec looks up by
/// time period (`odt_skims['SOV_TIME']`), or a name with a fixed period.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SkimReference {
    pub file: String,
    pub name: String,
    pub period: Option<String>,
}

fn quoted_at(s: &str, mut i: usize) -> Option<(String, usize)> {
    let b = s.as_bytes();
    while i < b.len() && b[i] == b' ' {
        i += 1;
    }
    let q = *b.get(i)?;
    if q != b'\'' && q != b'"' {
        return None;
    }
    let end = s[i + 1..].find(q as char)? + i + 1;
    Some((s[i + 1..end].to_string(), end + 1))
}

/// `'NAME'` or `('NAME', 'PERIOD')` starting at `i`.
fn key_at(s: &str, i: usize) -> Option<(String, Option<String>)> {
    let b = s.as_bytes();
    let mut j = i;
    while j < b.len() && b[j] == b' ' {
        j += 1;
    }
    if b.get(j) == Some(&b'(') {
        let (name, k) = quoted_at(s, j + 1)?;
        let rest = s[k..].trim_start();
        let rest = rest.strip_prefix(',')?;
        let off = s.len() - rest.len();
        let (period, _) = quoted_at(s, off)?;
        return Some((name, Some(period)));
    }
    quoted_at(s, j).map(|(n, _)| (n, None))
}

/// Every skim the pack's spec files read.
pub fn spec_skim_references(configs: &Path) -> Result<Vec<SkimReference>> {
    let mut out = BTreeSet::new();
    let mut files: Vec<_> = std::fs::read_dir(configs)
        .map_err(|e| RunError::io(configs, e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "csv"))
        .collect();
    files.sort();
    for f in files {
        let text = String::from_utf8_lossy(&read_file(&f)?).into_owned();
        let fname = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let b = text.as_bytes();
        for (i, _) in text.match_indices("skim") {
            // The identifier this occurrence ends: ...skims or skim_od/skim_do.
            let mut e = i + 4;
            while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'_') {
                e += 1;
            }
            let ident = &text[i..e];
            if !(ident == "skims" || ident == "skim_od" || ident == "skim_do") {
                continue;
            }
            let rest = &text[e..];
            let key_start = if rest.starts_with('[') {
                Some(e + 1)
            } else if rest.starts_with(".reverse(") {
                Some(e + 9)
            } else if rest.starts_with(".max(") {
                Some(e + 5)
            } else {
                None
            };
            if let Some(k) = key_start
                && let Some((name, period)) = key_at(&text, k)
            {
                out.insert(SkimReference {
                    file: fname.clone(),
                    name,
                    period,
                });
            }
        }
        for (i, _) in text.match_indices("lookup(") {
            // The last argument before the closing parenthesis.
            let args = &text[i + 7..];
            let mut depth = 0i32;
            let mut end = None;
            for (k, ch) in args.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' if depth == 0 => {
                        end = Some(k);
                        break;
                    }
                    ')' => depth -= 1,
                    _ => {}
                }
            }
            let Some(end) = end else { continue };
            let inner = &args[..end];
            // Split on the last top-level comma.
            let mut d = 0i32;
            let mut last = None;
            for (k, ch) in inner.char_indices() {
                match ch {
                    '(' => d += 1,
                    ')' => d -= 1,
                    ',' if d == 0 => last = Some(k),
                    _ => {}
                }
            }
            let Some(c) = last else { continue };
            let off = i + 7 + c + 1;
            if let Some((name, period)) = key_at(&text, off) {
                out.insert(SkimReference {
                    file: fname.clone(),
                    name,
                    period,
                });
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// Stops the run when a spec reads a skim the set does not have. A name
/// read by period must exist for every period.
pub fn check_spec_skims(configs: &Path, names: &[String]) -> Result<usize> {
    let have: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let refs = spec_skim_references(configs)?;
    let mut missing = Vec::new();
    for r in &refs {
        let ok = match &r.period {
            Some(p) => have.contains(format!("{}__{p}", r.name).as_str()),
            None => {
                have.contains(r.name.as_str())
                    || PERIODS
                        .iter()
                        .all(|p| have.contains(format!("{}__{p}", r.name).as_str()))
            }
        };
        if !ok {
            missing.push(format!(
                "{} reads {}{}",
                r.file,
                r.name,
                r.period
                    .as_ref()
                    .map(|p| format!(" for {p}"))
                    .unwrap_or_default()
            ));
        }
    }
    if missing.is_empty() {
        Ok(refs.len())
    } else {
        Err(RunError::stage(
            Stage::BuildSkims,
            format!(
                "the model's specs read skims the run does not build: {}",
                missing.join("; ")
            ),
        ))
    }
}

// ------------------------------------------------------------ matrix files

/// A block of cells fits on the stack. A full set of skims can be several
/// gigabytes, so the save and resume paths never create another full copy.
const BLOCK_CELLS: usize = 2048;

fn matrix_cells(path: &Path, zones: usize) -> Result<usize> {
    zones
        .checked_mul(zones)
        .ok_or_else(|| RunError::io(path, "matrix dimensions overflow"))
}

/// Writes named f64 matrices: a JSON header line, then little-endian values.
pub fn write_matrices(path: &Path, zones: &[i64], mats: &[(&str, &[f64])]) -> Result<()> {
    let cells = matrix_cells(path, zones.len())?;
    if let Some((name, values)) = mats.iter().find(|(_, m)| m.len() != cells) {
        return Err(RunError::io(
            path,
            format!(
                "matrix '{name}' has {} values, expected {cells}",
                values.len()
            ),
        ));
    }
    let header = serde_json::json!({
        "zones": zones,
        "names": mats.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
    });
    write_with(path, |writer| {
        writer.write_all(header.to_string().as_bytes())?;
        writer.write_all(b"\n")?;
        let mut bytes = [0_u8; BLOCK_CELLS * 8];
        for (_, values) in mats {
            for block in values.chunks(BLOCK_CELLS) {
                for (chunk, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(block) {
                    *chunk = value.to_le_bytes();
                }
                writer.write_all(&bytes[..block.len() * 8])?;
            }
        }
        Ok(())
    })
}

pub type NamedMatrices = (Vec<i64>, Vec<(String, Vec<f64>)>);

pub fn read_matrices(path: &Path) -> Result<NamedMatrices> {
    let io = |e| RunError::io(path, e);
    let file = std::fs::File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    let mut reader = BufReader::new(file);
    let mut header = Vec::new();
    // A damaged checkpoint with no newline must not put the binary body
    // into the header buffer. Check the declared dimensions before allocation.
    reader
        .by_ref()
        .take(16 * 1024 * 1024)
        .read_until(b'\n', &mut header)
        .map_err(io)?;
    if !header.ends_with(b"\n") {
        return Err(RunError::io(path, "missing or oversized matrix header"));
    }
    #[derive(Deserialize)]
    struct Header {
        zones: Vec<i64>,
        names: Vec<String>,
    }
    let Header { zones, names } =
        serde_json::from_slice(&header).map_err(|e| RunError::io(path, e))?;
    let cells = matrix_cells(path, zones.len())?;
    let expected = cells
        .checked_mul(names.len())
        .and_then(|n| n.checked_mul(8))
        .and_then(|n| n.checked_add(header.len()));
    if expected.map(|n| n as u64) != Some(size) {
        return Err(RunError::io(
            path,
            "the matrix file length differs from its header",
        ));
    }
    let mut out = Vec::with_capacity(names.len());
    let mut bytes = [0_u8; BLOCK_CELLS * 8];
    for name in names {
        let mut matrix = Vec::new();
        matrix
            .try_reserve_exact(cells)
            .map_err(|_| RunError::io(path, format!("not enough memory to restore '{name}'")))?;
        while matrix.len() < cells {
            let width = (cells - matrix.len()).min(BLOCK_CELLS) * 8;
            let block = &mut bytes[..width];
            reader.read_exact(block).map_err(io)?;
            matrix.extend(
                block
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|&chunk| f64::from_le_bytes(chunk)),
            );
        }
        out.push((name, matrix));
    }
    Ok((zones, out))
}

#[derive(Serialize, Deserialize)]
struct SkimMeta {
    transit_names: Vec<String>,
    access_miles: Vec<f64>,
    #[serde(default)]
    drive_pairs: Vec<DrivePairs>,
}

fn save(ctx: &RunContext<'_>, s: &SkimSet) -> Result<()> {
    let mut mats: Vec<(&str, &[f64])> = vec![
        ("CAR_FF_TIME", &s.car[0].time_min),
        ("CAR_FF_DIST", &s.car[0].distance_mi),
        ("DIST", &s.dist),
        ("DISTWALK", &s.walk),
        ("DISTBIKE", &s.bike),
    ];
    for (n, m) in &s.transit {
        mats.push((n, m));
    }
    write_matrices(&ctx.state_path("skims.bin"), &s.zone_ids, &mats)?;
    crate::context::write_json(
        &ctx.state_path("skims_meta.json"),
        &SkimMeta {
            transit_names: s.transit_names.clone(),
            access_miles: s.access_miles.clone(),
            drive_pairs: s.drive_pairs.clone(),
        },
    )
}

fn load(ctx: &RunContext<'_>) -> Result<SkimSet> {
    read_saved(
        &ctx.state_path("skims.bin"),
        &ctx.state_path("skims_meta.json"),
    )
}

/// Reads the skims a skims stage saved (`work/state/skims.bin` and
/// `skims_meta.json` in a run folder): free-flow road skims in every period
/// and the transit skims.
pub fn read_saved(bin: &Path, meta: &Path) -> Result<SkimSet> {
    let (zones, mats) = read_matrices(bin)?;
    let meta: SkimMeta = crate::context::read_json(meta)?;
    let mut it = mats.into_iter();
    let mut take = |want: &str| -> Result<Vec<f64>> {
        match it.next() {
            Some((n, m)) if n == want => Ok(m),
            _ => Err(RunError::io(bin, format!("expected {want}"))),
        }
    };
    let ff = CarSkims {
        zone_ids: zones.clone(),
        time_min: take("CAR_FF_TIME")?,
        distance_mi: take("CAR_FF_DIST")?,
    };
    let dist = take("DIST")?;
    let walk = take("DISTWALK")?;
    let bike = take("DISTBIKE")?;
    let transit: Vec<(String, Vec<f64>)> = it.collect();
    Ok(SkimSet {
        zone_ids: zones,
        car: vec![ff; PERIODS.len()],
        dist,
        walk,
        bike,
        transit,
        transit_names: meta.transit_names,
        access_miles: meta.access_miles,
        drive_pairs: meta.drive_pairs,
    })
}

/// Replaces non-finite cells (no path) with the car distance; returns how
/// many cells were replaced.
fn fill_from(m: &mut [f64], car: &[f64]) -> usize {
    let mut n = 0;
    for (x, &c) in m.iter_mut().zip(car) {
        if !x.is_finite() {
            *x = c;
            n += 1;
        }
    }
    for x in m.iter_mut() {
        if *x < MIN_DIST_MI {
            *x = MIN_DIST_MI;
        }
    }
    n
}

pub fn skims_stage(ctx: &mut RunContext<'_>, st: &mut RegionState, resumed: bool) -> Result<()> {
    let stage = Stage::BuildSkims;
    if resumed && let Ok(s) = load(ctx) {
        st.skims = Some(s);
        return Ok(());
    }
    let zm = st.zone_model();
    let zone_ids = zm.zone_ids();
    let z = zone_ids.len();
    let expect: Vec<i64> = (1..=z as i64).collect();
    if zone_ids != expect {
        return Err(RunError::stage(
            stage,
            "zones must be numbered 1 to N in order",
        ));
    }
    ctx.step("free-flow car skims", 0, 3);
    let ff = zm
        .free_flow_skims()
        .map_err(|e| RunError::stage(stage, format!("car skims: {e}")))?;
    if let Some(k) = ff.time_min.iter().position(|t| !t.is_finite()) {
        return Err(RunError::stage(
            stage,
            format!("no car path from zone {} to zone {}", k / z + 1, k % z + 1),
        ));
    }
    let ff = clean_car(ff);
    let mut walk = zm
        .walk_distance()
        .map_err(|e| RunError::stage(stage, format!("walk skims: {e}")))?
        .distance_mi;
    let mut bike = zm
        .bike_distance()
        .map_err(|e| RunError::stage(stage, format!("bicycle skims: {e}")))?
        .distance_mi;
    let wf = fill_from(&mut walk, &ff.distance_mi);
    let bf = fill_from(&mut bike, &ff.distance_mi);
    if wf + bf > 0 {
        ctx.warning(
            "skims-walk-bike",
            format!(
                "{wf} zone pairs have no walking path and {bf} no bicycle path on the OpenStreetMap networks; their DISTWALK and DISTBIKE are the car distance."
            ),
        );
    }
    let mut dist = ff.distance_mi.clone();
    let raised = dist.iter().filter(|d| **d <= MIN_DIST_MI).count();
    for d in dist.iter_mut() {
        if *d < MIN_DIST_MI {
            *d = MIN_DIST_MI;
        }
    }
    ctx.info(
        "skims-road",
        format!(
            "Road skims for the five periods (EA, AM, MD, PM, EV) start at free-flow times and are updated by the feedback loop. The region is skimmed with no toll roads and no carpool lanes: HOV2 and HOV3 skims equal the drive-alone skims, the toll skims equal the non-toll ones with value toll 0 (so the donor's pay-toll modes are never available, as in the example's own skims), and bridge tolls are 0. DIST is the free-flow car distance on the shortest-time path, fixed for the run; {raised} cells at or below {MIN_DIST_MI} mile were raised to {MIN_DIST_MI} mile because mode choice divides by it. Car times below {MIN_TIME_MIN} minute are raised to {MIN_TIME_MIN} minute, because a zero time makes a car mode unavailable."
        ),
    );

    // Transit.
    ctx.step("transit skims", 1, 3);
    let (transit, transit_names, access, drive_pairs) = transit_skims(ctx, st, &ff)?;
    let skims = SkimSet {
        zone_ids: zone_ids.clone(),
        car: vec![ff; PERIODS.len()],
        dist,
        walk,
        bike,
        transit,
        transit_names,
        access_miles: access,
        drive_pairs,
    };

    // The specs read only names the set has.
    let configs = ctx.opts.pack_dir.join("configs");
    let n = check_spec_skims(&configs, &skims.matrix_names())?;
    ctx.info(
        "skims-check",
        format!(
            "{} skim matrices are built; the pack's specs read {n} distinct skim references, and every one is among them.",
            skims.matrix_names().len()
        ),
    );

    // land_use.csv with the walk distance to transit.
    ctx.step("land-use table with walk distance to transit", 2, 3);
    let base = read_file(&ctx.paths.state_path_land_use_base())?;
    let lu = add_column(&base, "access_dist_transit", &skims.access_miles)
        .map_err(|e| RunError::stage(stage, e))?;
    let lu = add_constant_columns(&lu, &[("model_status", MODEL_STATUS)])
        .map_err(|e| RunError::stage(stage, e))?;
    write_file(&ctx.paths.inputs.join("land_use.csv"), lu)?;
    write_skim_summary(ctx, &skims)?;
    save(ctx, &skims)?;
    st.skims = Some(skims);
    Ok(())
}

/// Adds a numeric column, one value per data row, to CSV text.
fn add_column(text: &[u8], name: &str, values: &[f64]) -> std::result::Result<Vec<u8>, String> {
    let mut r = csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(text);
    let mut w = csv::Writer::from_writer(Vec::new());
    for (k, rec) in r.records().enumerate() {
        let rec = rec.map_err(|e| e.to_string())?;
        let mut out: Vec<String> = rec.iter().map(str::to_string).collect();
        if k == 0 {
            out.push(name.into());
        } else {
            let v = values
                .get(k - 1)
                .ok_or_else(|| format!("more rows than {name} values"))?;
            out.push(v.to_string());
        }
        w.write_record(&out).map_err(|e| e.to_string())?;
    }
    w.into_inner().map_err(|e| e.to_string())
}

/// Zone pairs with a drive access path on the class's own mode, by path
/// and period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DrivePairs {
    pub path: String,
    pub period: String,
    pub pairs_with_path: usize,
}

type TransitParts = (
    Vec<(String, Vec<f64>)>,
    Vec<String>,
    Vec<f64>,
    Vec<DrivePairs>,
);

fn transit_skims(
    ctx: &mut RunContext<'_>,
    st: &RegionState,
    ff: &CarSkims,
) -> Result<TransitParts> {
    let stage = Stage::BuildSkims;
    let z = st.zones().len();
    let names = tm_transit::skim_names(
        &tm_transit::mtc_tm1_periods(),
        &["AM".to_string(), "MD".to_string(), "PM".to_string()],
    );
    let zero = || (Vec::new(), names.clone(), vec![0.0; z], Vec::new());
    let Some(inp) = crate::transit::prepare(ctx, st, stage, true)? else {
        ctx.warning(
            "transit",
            "No GTFS feed serves the region, so every transit skim is zero and no transit mode is available.",
        );
        return Ok(zero());
    };
    let feeds = inp.feed_inputs();
    let skimmer = match tm_transit::TransitSkimmer::new(&feeds, &inp.zones, inp.opts.clone()) {
        Ok(s) => s,
        Err(e) => {
            ctx.warning(
                "transit",
                format!("Transit skims could not be built ({e}), so every transit skim is zero and no transit mode is available."),
            );
            return Ok(zero());
        }
    };
    let walk = skimmer.straight_line_walk(&inp.zones);
    // Drive access: park-and-ride lots and premium-route stations, reached
    // on the free-flow car skim (Travel Model One's rules; decision 129).
    let lots = crate::transit::park_and_ride_lots(ctx, st)?;
    let road = tm_transit::RoadSkim {
        time_min: &ff.time_min,
        distance_mi: &ff.distance_mi,
        label: "free-flow car times and distances from the run's road network, one skim for every period",
    };
    let drive = skimmer.drive_access(&inp.zones, &lots, road, &tm_transit::DriveParams::default());
    let drive = crate::transit::save_drive_access(ctx, &drive)?;
    write_file(
        &ctx.paths.inputs.join("park_and_ride_lots.csv"),
        crate::transit::lots_csv(&drive),
    )?;
    let sk = skimmer.skim_for_demand(&inp.zones, &walk, Some(&drive));
    for n in &sk.notices {
        ctx.notice(crate::notice::from_transit(stage.id(), n));
    }
    let drive_pairs: Vec<DrivePairs> = sk
        .drive_summaries
        .iter()
        .map(|d| DrivePairs {
            path: d.path.clone(),
            period: d.summary.period.clone(),
            pairs_with_path: d.summary.pairs_with_path,
        })
        .collect();
    // Classes with no service.
    let mut none = Vec::new();
    for c in tm_transit::PathClass::ALL {
        let any = sk
            .summaries
            .iter()
            .any(|s| s.mode == c.code() && s.pairs_with_path > 0);
        if !any {
            none.push(format!("{} ({})", c.label(), c.code()));
        }
    }
    if !none.is_empty() {
        ctx.info(
            "transit-classes",
            format!(
                "No zone pair has a path for these transit classes in any period, so their skims are zero and the modes are never available: {}.",
                none.join(", ")
            ),
        );
    }
    // Walk distance to the nearest stop, for land_use.access_dist_transit.
    let mut raised = 0usize;
    let access: Vec<f64> = sk
        .zone_access_miles
        .iter()
        .map(|a| match a {
            Some(d) if *d < MIN_DIST_MI => {
                raised += 1;
                MIN_DIST_MI
            }
            Some(d) => *d,
            None => 0.0,
        })
        .collect();
    let with = access.iter().filter(|a| **a > 0.0).count();
    ctx.info(
        "transit-access",
        format!(
            "The donor's tour mode choice reads each zone's walking distance to transit from land_use.access_dist_transit when the column exists (tour_mode_choice_annotate_choosers_preprocessor.csv rows _origin_distance_to_transit and _destination_distance_to_transit) and otherwise assumes a 1/3-mile walk everywhere (shortWalk); walk to transit is available only where the distance is above 0. The run writes the column: {with} of {z} zones have a stop within walking distance (the walk distance to the nearest stop, miles; {raised} zones with a stop under {MIN_DIST_MI} mile get {MIN_DIST_MI}); the other {} zones get 0, so walk to transit is not available there. Trip mode choice does not read the column; its preprocessor sets walk to transit available everywhere and uses shortWalk (trip_mode_choice_annotate_trips_preprocessor.csv), and the class skims, which are zero where no stop is in reach, still decide availability.",
            z - with
        ),
    );
    Ok((sk.matrices, names, access, drive_pairs))
}

/// `inputs/skims_summary.csv`: each skim's mean, minimum, and maximum.
fn write_skim_summary(ctx: &RunContext<'_>, s: &SkimSet) -> Result<()> {
    let mut out = CsvOut::new(&[
        "skim",
        "mean",
        "min",
        "max",
        "nonzero_cells",
        "model_status",
    ]);
    for name in s.matrix_names() {
        let matrix = s
            .matrix_values(&name)
            .map_err(|e| RunError::stage(Stage::BuildSkims, e))?;
        let m: &[f64] = match &matrix {
            SkimValues::Borrowed(values) => values,
            SkimValues::Owned(values) => values,
            SkimValues::Zero if s.zones() > 0 => &[0.0],
            SkimValues::Zero => &[],
        };
        let n = m.len() as f64;
        let mut sum = 0.0;
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut nz = 0usize;
        for &v in m {
            sum += v;
            lo = lo.min(v);
            hi = hi.max(v);
            nz += usize::from(v != 0.0);
        }
        out.row(&[
            name,
            (sum / n).to_string(),
            lo.to_string(),
            hi.to_string(),
            nz.to_string(),
            MODEL_STATUS.to_string(),
        ]);
    }
    write_file(&ctx.paths.inputs.join("skims_summary.csv"), out.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_matrices_match_the_original_bytes_and_reject_bad_checkpoints() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("tm-skims-{}-{nonce}.bin", std::process::id()));
        let zones: Vec<i64> = (1..=71).collect();
        let cells = zones.len() * zones.len();
        let mut first: Vec<f64> = (0..cells).map(|i| (i as f64 - 117.25) / 9.0).collect();
        first[BLOCK_CELLS - 1] = -0.0;
        first[BLOCK_CELLS] = f64::from_bits(0x7ff8_0000_0000_0123);
        first[cells - 1] = f64::INFINITY;
        let second = vec![3.25; cells];
        let mut expected = serde_json::json!({"zones": zones, "names": ["A", "B"]})
            .to_string()
            .into_bytes();
        expected.push(b'\n');
        for v in first.iter().chain(&second) {
            expected.extend_from_slice(&v.to_le_bytes());
        }
        write_matrices(&path, &zones, &[("A", &first), ("B", &second)]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        let (ids, mats) = read_matrices(&path).unwrap();
        assert_eq!(ids, zones);
        assert_eq!(mats.len(), 2);
        assert_eq!(mats[0].0, "A");
        assert_eq!(mats[0].1.len(), cells);
        assert!(
            mats[0]
                .1
                .iter()
                .zip(&first)
                .all(|(x, y)| x.to_bits() == y.to_bits())
        );
        assert_eq!(mats[1], ("B".to_string(), second));
        assert!(write_matrices(&path, &zones, &[("A", &first[..cells - 1])]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        for invalid in [
            &expected[..expected.len() - 1],
            b"no header",
            b"{}\n",
            b"{\"zones\":[],\"names\":[]}\nextra",
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(read_matrices(&path).is_err());
        }
        assert!(matrix_cells(&path, usize::MAX).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn spec_references_are_found() {
        let dir = std::env::temp_dir().join(format!("tm-run-specs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.csv"),
            "x,y\n1,\"@odt_skims['SOV_TIME'] + od_skims.reverse('DISTWALK') + skim_od[('SOVTOLL_TIME', 'AM')]\"\n2,\"skim_dict.lookup(p.h, p.w, ('WLK_TRN_WLK_IVT', 'MD'))/1 + skim_dict.lookup(a, b, 'DIST')\"\n",
        )
        .unwrap();
        let r = spec_skim_references(&dir).unwrap();
        let got: Vec<(String, Option<String>)> = r
            .iter()
            .map(|x| (x.name.clone(), x.period.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("DIST".to_string(), None),
                ("DISTWALK".to_string(), None),
                ("SOVTOLL_TIME".to_string(), Some("AM".to_string())),
                ("SOV_TIME".to_string(), None),
                ("WLK_TRN_WLK_IVT".to_string(), Some("MD".to_string())),
            ]
        );
        let ok: Vec<String> = [
            "DIST",
            "DISTWALK",
            "SOVTOLL_TIME__AM",
            "WLK_TRN_WLK_IVT__MD",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain(PERIODS.iter().map(|p| format!("SOV_TIME__{p}")))
        .collect();
        assert!(check_spec_skims(&dir, &ok).is_ok());
        let short: Vec<String> = ok
            .iter()
            .filter(|n| *n != "SOV_TIME__EV")
            .cloned()
            .collect();
        let e = check_spec_skims(&dir, &short).unwrap_err().to_string();
        assert!(e.contains("a.csv reads SOV_TIME"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn base_estimate_counts_distinct_periods_in_both_precisions() {
        assert_eq!(base_skim_bytes(1), Some(156));
        assert_eq!(base_skim_bytes(100), Some(1_560_000));
        assert_eq!(base_skim_bytes(10_000), Some(15_600_000_000));
        assert_eq!(base_skim_bytes(usize::MAX), None);
    }

    #[test]
    fn period_and_mode_aliases_preserve_asymmetric_distances_and_transit_service() {
        use tm_abm::los::{SkimKey, SkimStore};

        let mut set = SkimSet {
            zone_ids: vec![1, 2],
            car: (0..5)
                .map(|i| CarSkims {
                    zone_ids: vec![1, 2],
                    time_min: vec![0.5, 10.12 + f64::from(i), 20.34, 0.75],
                    distance_mi: vec![0.1, 30.65, 40.66 + f64::from(i), 0.25],
                })
                .collect(),
            dist: vec![1.0; 4],
            walk: vec![2.0; 4],
            bike: vec![3.0; 4],
            transit: vec![("WLK_LOC_WLK_TOTIVT__AM".into(), vec![0., 123., 456., 0.])],
            transit_names: vec![
                "WLK_LOC_WLK_TOTIVT__AM".into(),
                "WLK_LOC_WLK_TOTIVT__PM".into(),
            ],
            access_miles: vec![0.; 2],
            drive_pairs: Vec::new(),
        };
        let first = SkimStore::load(&set, &[]).unwrap();
        let trips = |key| first.lookup(&[1, 2], &[2, 1], &key).unwrap();
        for (base, value) in [("DIST", 1.), ("DISTWALK", 2.), ("DISTBIKE", 3.)] {
            assert_eq!(trips(SkimKey::plain(base)), [value; 2]);
        }
        for (i, period) in ["EA", "AM", "MD", "PM", "EV"].iter().enumerate() {
            for class in ["SOV", "SOVTOLL", "HOV2", "HOV2TOLL", "HOV3", "HOV3TOLL"] {
                assert_eq!(
                    trips(SkimKey::period(&format!("{class}_TIME"), period)),
                    [(10.12 + i as f64) as f32, 20.34]
                );
                assert_eq!(
                    trips(SkimKey::period(&format!("{class}_DIST"), period)),
                    [30.65, (40.66 + i as f64) as f32]
                );
            }
        }
        assert_eq!(
            trips(SkimKey::period("WLK_LOC_WLK_TOTIVT", "AM")),
            [123., 456.]
        );
        assert_eq!(trips(SkimKey::period("WLK_LOC_WLK_TOTIVT", "PM")), [0.; 2]);
        // A feedback update changes the next iteration only.
        set.car[1].time_min[1] = 55.5;
        let second = SkimStore::load(&set, &[]).unwrap();
        let key = SkimKey::period("SOV_TIME", "AM");
        assert_eq!(second.lookup(&[1], &[2], &key).unwrap(), [55.5]);
        assert_eq!(trips(key), [11.12, 20.34]);
    }

    #[test]
    fn the_pack_reads_only_skims_the_set_builds() {
        let configs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1/configs");
        let set = SkimSet {
            zone_ids: vec![1, 2],
            car: vec![
                CarSkims {
                    zone_ids: vec![1, 2],
                    time_min: vec![1.0; 4],
                    distance_mi: vec![1.0; 4],
                };
                5
            ],
            dist: vec![1.0; 4],
            walk: vec![1.0; 4],
            bike: vec![1.0; 4],
            transit: Vec::new(),
            transit_names: tm_transit::skim_names(
                &tm_transit::mtc_tm1_periods(),
                &["AM".to_string(), "MD".to_string(), "PM".to_string()],
            ),
            access_miles: vec![0.0; 2],
            drive_pairs: Vec::new(),
        };
        let names = set.matrix_names();
        assert_eq!(
            names.len(),
            826,
            "the example's skims.omx holds 826 matrices"
        );
        let n = check_spec_skims(&configs, &names).unwrap();
        assert!(n > 50, "found only {n} references");
        // Toll skims are unavailable, with positive time.
        assert_eq!(set.read_matrix("SOVTOLL_VTOLL__AM").unwrap(), vec![0.0; 4]);
        assert_eq!(set.read_matrix("HOV3TOLL_TIME__PM").unwrap(), vec![1.0; 4]);
        // All of the donor's names remain available even with no service.
        let store = tm_abm::los::SkimStore::load(&set, &[]).unwrap();
        assert_eq!(store.len(), names.len());
        for name in names {
            let key = match name.split_once("__") {
                Some((key, period)) => tm_abm::los::SkimKey::period(key, period),
                None => tm_abm::los::SkimKey::plain(&name),
            };
            let expected = if name.starts_with("DIST")
                || ((name.starts_with("SOV") || name.starts_with("HOV"))
                    && (name.contains("_TIME__") || name.contains("_DIST__")))
            {
                1.0
            } else {
                0.0
            };
            assert_eq!(
                store.lookup(&[1, 1, 2, 2], &[1, 2, 1, 2], &key).unwrap(),
                [expected; 4],
                "{name}"
            );
        }
    }
}
