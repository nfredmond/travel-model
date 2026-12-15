//! Fetches what a region needs through a [`DataSession`] and builds the zone
//! system and the land-use table, then writes the outputs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tm_data::acs::{AcsData, AcsOptions};
use tm_data::lodes::{LodesOptions, LodesWorkplace};
use tm_data::provenance::Severity;
use tm_data::schools::{
    Colleges, NCES_DATA_USAGE_AGREEMENT, NCES_DATA_USAGE_AGREEMENT_URL, PrivateSchools,
    PublicSchools, School, SchoolOptions,
};
use tm_data::tiger::TigerLayer;
use tm_data::{DataSession, Region, YearChoice};

use crate::error::{Error, Result};
use crate::geojson::{GeoJsonOptions, GeoJsonSummary, centroids_geojson, zones_geojson};
use crate::landuse::{
    EnrollmentPoint, LandUseInputs, LandUseTable, PopulationTotals, build_land_use,
};
use crate::notice::{NoticeKind, ZoneNotice, push_notice};
use crate::output::{land_use_csv, notices_json};
use crate::zones::{JobsByBlock, ZoneSystem, build_zone_system};

/// What to fetch and how.
#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    /// TIGER/Line release for block groups and blocks.
    pub tiger_year: YearChoice,
    pub lodes: LodesOptions,
    pub acs: AcsOptions,
    pub schools: SchoolOptions,
    /// IPEDS fall year.
    pub college_year: YearChoice,
    /// Per-zone totals from the synthetic population; they win over ACS.
    pub population: Option<BTreeMap<u32, PopulationTotals>>,
}

impl JobsByBlock {
    /// From a workplace-only LODES request.
    pub fn from_workplace(w: &[LodesWorkplace]) -> Result<Self> {
        let tables: Vec<(&tm_data::lodes::LodesTable, String)> = w
            .iter()
            .map(|s| (&s.wac_blocks, format!("{} {}", s.state.name(), s.year)))
            .collect();
        Self::from_tables(&tables)
    }
}

/// TIGER/Line block groups and 2020 blocks of the same release year, and
/// LODES jobs by block, then the zone system.
pub fn fetch_zone_system(
    s: &mut DataSession,
    region: &Region,
    tiger_year: YearChoice,
    lodes: LodesOptions,
) -> Result<(ZoneSystem, JobsByBlock)> {
    let bgs = s.tiger_boundaries(TigerLayer::BlockGroup, region, tiger_year)?;
    let blocks = s.tiger_blocks(region, YearChoice::Year(bgs.year))?;
    let jobs = JobsByBlock::from_workplace(&s.lodes_workplace(region, lodes)?)?;
    let zs = build_zone_system(region, &bgs, &blocks, Some(&jobs))?;
    Ok((zs, jobs))
}

/// Everything built for a region.
#[derive(Clone, Debug)]
pub struct RegionBuild {
    pub zones: ZoneSystem,
    pub jobs: JobsByBlock,
    pub acs: AcsData,
    pub public_schools: PublicSchools,
    pub private_schools: Option<PrivateSchools>,
    pub colleges: Colleges,
    pub high_school_points: Vec<EnrollmentPoint>,
    pub college_points: Vec<EnrollmentPoint>,
    pub land_use: LandUseTable,
    /// Zone notices, land-use notices, and school notices, sorted.
    pub notices: Vec<ZoneNotice>,
}

/// How many of the largest enrollments the review notice lists.
pub const LARGEST_SCHOOLS_LISTED: usize = 10;

/// A public and a private record are taken as one school when they are in
/// the same county, within this many meters, and share a name.
pub const SAME_SCHOOL_WITHIN_M: f64 = 150.0;

/// A school name reduced to what tells schools apart: upper case, without
/// punctuation, and without the words nearly every school name has.
fn school_name_key(name: &str) -> String {
    name.to_uppercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            !w.is_empty()
                && !matches!(
                    *w,
                    "THE" | "SCHOOL" | "HIGH" | "ACADEMY" | "CHARTER" | "INC" | "OF"
                )
        })
        .collect()
}

/// True when a private record and a public record describe one school: same
/// county, within [`SAME_SCHOOL_WITHIN_M`], and one name key equal to or
/// (when longer than six characters) contained in the other. On the 2023-24
/// PSS and 2024-25 CCD this finds nine schools in the country, with 810
/// private grade 9 to 12 students (checked 2026-11-15).
fn same_school(private: &School, public: &School) -> bool {
    if private.county_geoid != public.county_geoid {
        return false;
    }
    let d = crate::geom::LocalProjection::new(private.location.lat)
        .distance_m(private.location, public.location);
    if d > SAME_SCHOOL_WITHIN_M {
        return false;
    }
    let (a, b) = (
        school_name_key(&private.name),
        school_name_key(&public.name),
    );
    !a.is_empty()
        && !b.is_empty()
        && (a == b || (a.len() > 6 && b.contains(&a)) || (b.len() > 6 && a.contains(&b)))
}

fn place(s: &School) -> String {
    if s.city.is_empty() {
        s.id.clone()
    } else {
        format!("{}, {}", s.city, s.id)
    }
}

/// High school enrollment points from public and private schools: every
/// school with grade 9 to 12 students that students travel to. Left out,
/// each with a notice: public schools the CCD classes as exclusively
/// virtual, and private records that repeat a public school. Returns the
/// points and notices.
pub fn high_school_points(
    public: &PublicSchools,
    private: Option<&PrivateSchools>,
) -> (Vec<EnrollmentPoint>, Vec<ZoneNotice>) {
    let mut pts = Vec::new();
    let mut notices = Vec::new();
    let mut incomplete = Vec::new();
    let mut no_record = Vec::new();
    // (name and place, students, kind) of every school counted.
    let mut counted: Vec<(String, i64, &str, String)> = Vec::new();
    let mut virtual_out: Vec<(&School, i64)> = Vec::new();
    let mut mostly_virtual: Vec<(&School, i64)> = Vec::new();
    let mut no_code = 0usize;
    let mut counted_public: Vec<&School> = Vec::new();
    for s in &public.schools {
        if s.grades_9_12_incomplete {
            incomplete.push(format!("{} ({})", s.name, s.id));
        }
        match s.grades_9_12 {
            Some(n) if n > 0 => {
                if s.is_fully_virtual() {
                    virtual_out.push((s, n));
                    continue;
                }
                if s.is_primarily_virtual() {
                    mostly_virtual.push((s, n));
                }
                if matches!(
                    s.virtual_status.as_deref(),
                    None | Some("MISSING") | Some("Not reported")
                ) {
                    no_code += 1;
                }
                counted_public.push(s);
                counted.push((
                    format!("{} ({})", s.name, place(s)),
                    n,
                    "public",
                    s.id.clone(),
                ));
                pts.push(EnrollmentPoint {
                    id: format!("NCES {}", s.id),
                    name: s.name.clone(),
                    location: s.location,
                    county_geoid: s.county_geoid.clone(),
                    enrollment: n as f64,
                    part_time: 0.0,
                });
            }
            Some(_) => {}
            None => no_record.push(format!("{} ({})", s.name, s.id)),
        }
    }
    if !incomplete.is_empty() || !no_record.is_empty() {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-high-school-unreported",
                NoticeKind::DataGap,
                Severity::Warning,
                format!(
                    "In the {} Common Core of Data, {} public schools in the region leave one or more grade 9 to 12 \
                     counts blank (not reported or suppressed), so HSENROLL counts only what they report{}; {} schools \
                     have no membership record and add nothing{}.",
                    public.membership_year,
                    incomplete.len(),
                    if incomplete.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", incomplete.join("; "))
                    },
                    no_record.len(),
                    if no_record.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", no_record.join("; "))
                    }
                ),
            )
            .columns(&["HSENROLL"]),
        );
    }
    let list = |v: &[(&School, i64)]| {
        v.iter()
            .map(|(s, n)| format!("{} ({}): {n} students", s.name, place(s)))
            .collect::<Vec<_>>()
            .join("; ")
    };
    match &public.characteristics {
        Some(release) => push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-high-school-virtual",
                NoticeKind::Decision,
                if virtual_out.is_empty() {
                    Severity::Info
                } else {
                    Severity::Warning
                },
                format!(
                    "{} public schools that the Common Core of Data classes as exclusively virtual are left out of \
                     HSENROLL, because their students do not travel to the address the school is listed at{}. {} \
                     schools classed as primarily virtual are counted{}. {no_code} schools with grade 9 to 12 students \
                     carry no virtual code (missing or not reported) and are counted.",
                    virtual_out.len(),
                    if virtual_out.is_empty() {
                        String::new()
                    } else {
                        format!(
                            ": {}; {} students in all",
                            list(&virtual_out),
                            virtual_out.iter().map(|(_, n)| n).sum::<i64>()
                        )
                    },
                    mostly_virtual.len(),
                    if mostly_virtual.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", list(&mostly_virtual))
                    }
                ),
            )
            .columns(&["HSENROLL"])
            .source(format!(
                "NCES Common Core of Data, school characteristics file {release}, field VIRTUAL"
            )),
        ),
        None => push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-high-school-virtual",
                NoticeKind::DataGap,
                Severity::Warning,
                format!(
                    "The Common Core of Data has no virtual-school code for {}, so a school that teaches only online \
                     is counted at the address it is listed at. Check the list of the largest schools.",
                    public.membership_year
                ),
            )
            .columns(&["HSENROLL"]),
        ),
    }

    let mut doubles = Vec::new();
    if let Some(p) = private {
        for s in &p.schools {
            let Some(n) = s.grades_9_12.filter(|n| *n > 0) else {
                continue;
            };
            if let Some(twin) = counted_public.iter().find(|t| same_school(s, t)) {
                doubles.push(format!(
                    "{} (PSS {}, {n} students) is also {} (NCES {}, {} students)",
                    s.name,
                    s.id,
                    twin.name,
                    twin.id,
                    twin.grades_9_12.unwrap_or(0)
                ));
                continue;
            }
            counted.push((
                format!("{} ({})", s.name, place(s)),
                n,
                "private",
                s.id.clone(),
            ));
            pts.push(EnrollmentPoint {
                id: format!("PSS {}", s.id),
                name: s.name.clone(),
                location: s.location,
                county_geoid: s.county_geoid.clone(),
                enrollment: n as f64,
                part_time: 0.0,
            });
        }
        if !doubles.is_empty() {
            push_notice(
                &mut notices,
                ZoneNotice::new(
                    "landuse-schools-double-listed",
                    NoticeKind::Decision,
                    Severity::Info,
                    format!(
                        "{} schools are in both the public (CCD) and private (PSS) files: same county, within {:.0} \
                         meters, and the same name apart from words such as School and Academy. The private record is \
                         left out so the students are counted once: {}.",
                        doubles.len(),
                        SAME_SCHOOL_WITHIN_M,
                        doubles.join("; ")
                    ),
                )
                .columns(&["HSENROLL"]),
            );
        }
        let in_region = p
            .schools
            .iter()
            .filter(|s| s.grades_9_12.is_some_and(|n| n > 0))
            .count();
        let gap = match p.response.as_slice() {
            [states, nation, ..] => {
                let pct = |r: &tm_data::schools::PssResponse| {
                    if r.grades_9_12_estimated > 0.0 {
                        100.0 * r.grades_9_12_in_file as f64 / r.grades_9_12_estimated
                    } else {
                        0.0
                    }
                };
                format!(
                    "In {}, the file holds {} schools with {} students in grades 9 to 12; NCES's weights put the \
                     totals at about {:.0} schools and {:.0} students, so the file holds about {:.0} percent of that \
                     enrollment ({:.0} percent for {}).",
                    states.area,
                    states.schools_in_file,
                    states.grades_9_12_in_file,
                    states.schools_estimated,
                    states.grades_9_12_estimated,
                    pct(states),
                    pct(nation),
                    nation.area
                )
            }
            _ => "This file carries no weights, so the size of the gap is not known.".to_string(),
        };
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-private-school-response",
                NoticeKind::DataGap,
                Severity::Warning,
                format!(
                    "The Private School Survey {} public-use file lists only the schools that answered the survey. \
                     {gap} A school that did not answer is missing from HSENROLL, and its students are not moved to \
                     other schools; the counts are not scaled up, because that would put students at the wrong \
                     schools. {in_region} private schools with grades 9 to 12 are in the file for this region. Add \
                     any private high school you know of that the list of schools lacks.",
                    p.survey_year
                ),
            )
            .columns(&["HSENROLL"])
            .source(format!(
                "NCES Private School Survey {}, public-use file, final weight PFNLWT",
                p.survey_year
            )),
        );
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-private-schools-agreement",
                NoticeKind::Decision,
                Severity::Info,
                format!(
                    "Private schools are included because the user accepted the NCES Data Usage Agreement for the \
                     Private School Survey. {NCES_DATA_USAGE_AGREEMENT} Full text: {NCES_DATA_USAGE_AGREEMENT_URL}"
                ),
            )
            .columns(&["HSENROLL"]),
        );
    } else {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-private-schools-missing",
                NoticeKind::DataGap,
                Severity::Warning,
                format!(
                    "Private schools are not included in HSENROLL: the NCES Data Usage Agreement for the Private \
                     School Survey was not accepted. To include them, read the agreement and accept it. \
                     {NCES_DATA_USAGE_AGREEMENT} Full text: {NCES_DATA_USAGE_AGREEMENT_URL}"
                ),
            )
            .columns(&["HSENROLL"]),
        );
    }

    // The largest enrollments, for a planner to check by eye: the highest
    // count first, and the lower school ID first on a tie.
    counted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.3.cmp(&b.3)));
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-high-school-largest",
            NoticeKind::Info,
            Severity::Info,
            format!(
                "{} schools are counted in HSENROLL. The largest grade 9 to 12 enrollments: {}. A school for adults, \
                 or one that teaches online, can report a large enrollment at one address without carrying a virtual \
                 code. If a school on this list is not one students travel to each day, take it out.",
                counted.len(),
                if counted.is_empty() {
                    "none".to_string()
                } else {
                    counted
                        .iter()
                        .take(LARGEST_SCHOOLS_LISTED)
                        .map(|(name, n, kind, _)| format!("{name}, {kind}: {n}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                }
            ),
        )
        .columns(&["HSENROLL"]),
    );
    (pts, notices)
}

/// College enrollment points: full-time and part-time students who take at
/// least one course in person. Students enrolled only in distance education
/// are taken out in proportion, since IPEDS has no full-time and part-time
/// split for them.
pub fn college_points(c: &Colleges) -> (Vec<EnrollmentPoint>, Vec<ZoneNotice>) {
    let mut pts = Vec::new();
    let mut notices = Vec::new();
    let mut unlocated = Vec::new();
    let (mut all, mut online) = (0i64, 0i64);
    let mut listed = Vec::new();
    for col in &c.colleges {
        let total = col.full_time + col.part_time;
        all += total;
        online += col.exclusively_distance.min(total);
        let share = col.in_person_share();
        listed.push(format!(
            "{} (IPEDS {}), {}: {:.0} full-time and {:.0} part-time counted, {} online-only left out",
            col.name,
            col.unitid,
            if col.address.is_empty() {
                "no address in IPEDS"
            } else {
                col.address.as_str()
            },
            col.full_time as f64 * share,
            col.part_time as f64 * share,
            col.exclusively_distance.min(total)
        ));
        match col.location {
            Some(p) => pts.push(EnrollmentPoint {
                id: format!("IPEDS {}", col.unitid),
                name: col.name.clone(),
                location: p,
                county_geoid: col.county_geoid.clone(),
                enrollment: col.full_time as f64 * share,
                part_time: col.part_time as f64 * share,
            }),
            None => unlocated.push(format!("{} ({total} students)", col.name)),
        }
    }
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-college-distance",
            NoticeKind::Estimate,
            Severity::Info,
            format!(
                "Of {all} students IPEDS counts at the region's colleges in fall {}, {online} take only distance \
                 education courses and are left out of COLLFTE and COLLPTE. IPEDS does not split them by full-time and \
                 part-time status, so each college's full-time and part-time counts are reduced by the same share. \
                 IPEDS files for this year are {}.",
                c.fall_year, c.release
            ),
        )
        .columns(&["COLLFTE", "COLLPTE"]),
    );
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-college-list",
            NoticeKind::Estimate,
            if listed.is_empty() {
                Severity::Info
            } else {
                Severity::Warning
            },
            format!(
                "IPEDS reports one address and one enrollment count per institution, whatever campuses it has. Each \
                 of the region's {} colleges is placed at the address below with all its in-person students. A campus \
                 somewhere else gets none of them, and a college based outside the region adds nothing here even if \
                 it has a campus inside. Check the addresses against where students attend: {}.",
                listed.len(),
                if listed.is_empty() {
                    "no college with fall enrollment is based in the region".to_string()
                } else {
                    listed.join("; ")
                }
            ),
        )
        .columns(&["COLLFTE", "COLLPTE"])
        .source(format!(
            "NCES IPEDS, institutional characteristics (HD) and fall enrollment (EF A, EF A DIST), fall {}",
            c.fall_year
        )),
    );
    if !unlocated.is_empty() {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-college-unlocated",
                NoticeKind::DataGap,
                Severity::Warning,
                format!(
                    "{} colleges have no coordinates in IPEDS and are left out: {}.",
                    unlocated.len(),
                    unlocated.join("; ")
                ),
            )
            .columns(&["COLLFTE", "COLLPTE"]),
        );
    }
    (pts, notices)
}

/// Fetches everything and builds the zone system and land-use table.
pub fn build_region(
    s: &mut DataSession,
    region: &Region,
    opts: &BuildOptions,
) -> Result<RegionBuild> {
    let (zones, jobs) = fetch_zone_system(s, region, opts.tiger_year, opts.lodes)?;
    let acs = s.acs_tables(region, &["B11001", "B01001"], opts.acs)?;
    let public = s.public_schools(region, opts.schools)?;
    let private = if opts.schools.accept_nces_data_usage_agreement {
        Some(s.private_schools(region, opts.schools)?)
    } else {
        None
    };
    let colleges = s.colleges(region, opts.college_year)?;
    let (hs_pts, mut notices) = high_school_points(&public, private.as_ref());
    let (col_pts, col_notices) = college_points(&colleges);
    let mut sources = vec![
        format!(
            "NCES Common Core of Data school membership {} and EDGE public school locations {}",
            public.membership_year, public.geocode_year
        ),
        format!(
            "NCES IPEDS fall {} enrollment ({}), directory, and distance education files",
            colleges.fall_year, colleges.release
        ),
    ];
    if let Some(p) = &private {
        sources.push(format!("NCES Private School Survey {}", p.survey_year));
    }
    let land_use = build_land_use(
        &zones,
        &LandUseInputs {
            acs: Some(&acs),
            population: opts.population.as_ref(),
            jobs: Some(&jobs),
            high_schools: Some(&hs_pts),
            colleges: Some(&col_pts),
            school_sources: &sources,
        },
    )?;
    for n in col_notices
        .into_iter()
        .chain(zones.notices.iter().cloned())
        .chain(land_use.notices.iter().cloned())
    {
        push_notice(&mut notices, n);
    }
    Ok(RegionBuild {
        zones,
        jobs,
        acs,
        public_schools: public,
        private_schools: private,
        colleges,
        high_school_points: hs_pts,
        college_points: col_pts,
        land_use,
        notices,
    })
}

/// Files written for a region.
#[derive(Clone, Debug)]
pub struct WrittenOutputs {
    pub land_use_csv: PathBuf,
    pub zones_geojson: PathBuf,
    pub centroids_geojson: PathBuf,
    pub crosswalk_csv: PathBuf,
    pub notices_json: PathBuf,
    pub geojson: GeoJsonSummary,
}

/// Writes `land_use.csv`, `zones.geojson`, `zone_centroids.geojson`,
/// `zone_crosswalk.csv`, and `zone_notices.json` into `dir`.
pub fn write_outputs(b: &RegionBuild, dir: &Path, geo: &GeoJsonOptions) -> Result<WrittenOutputs> {
    std::fs::create_dir_all(dir)?;
    let w = |name: &str, text: &str| -> Result<PathBuf> {
        let p = dir.join(name);
        std::fs::write(&p, text).map_err(|e| Error::new(format!("{}: {e}", p.display())))?;
        Ok(p)
    };
    let (gj, summary) = zones_geojson(&b.zones, geo);
    Ok(WrittenOutputs {
        land_use_csv: w("land_use.csv", &land_use_csv(&b.land_use))?,
        zones_geojson: w("zones.geojson", &gj)?,
        centroids_geojson: w(
            "zone_centroids.geojson",
            &centroids_geojson(&b.zones, geo.decimals),
        )?,
        crosswalk_csv: w("zone_crosswalk.csv", &b.zones.crosswalk_csv())?,
        notices_json: w("zone_notices.json", &notices_json(&b.notices))?,
        geojson: summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_data::region::LonLat;
    use tm_data::schools::{College, School};

    fn school(id: &str, g: Option<i64>, total: Option<i64>) -> School {
        School {
            id: id.into(),
            name: format!("School {id}"),
            county_geoid: "50007".into(),
            location: LonLat {
                lon: -73.0,
                lat: 44.0,
            },
            grades_9_12: g,
            grades_9_12_incomplete: false,
            total,
            city: "Burlington".into(),
            virtual_status: None,
        }
    }

    #[test]
    fn school_points_and_notices() {
        let mut partial = school("4", Some(120), Some(500));
        partial.grades_9_12_incomplete = true;
        let public = PublicSchools {
            membership_year: "2099-00".into(),
            geocode_year: "2099-00".into(),
            schools: vec![
                school("1", Some(300), Some(300)),
                school("2", Some(0), Some(250)),
                school("3", None, None),
                partial,
            ],
            without_membership: 1,
            characteristics: None,
        };
        let (pts, notices) = high_school_points(&public, None);
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].enrollment, 300.0);
        assert_eq!(pts[1].enrollment, 120.0);
        let ids: Vec<&str> = notices.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "landuse-high-school-largest",
                "landuse-high-school-unreported",
                "landuse-high-school-virtual",
                "landuse-private-schools-missing"
            ]
        );
        // The agreement a user must accept is in the notice that says
        // private schools are missing, with where to read it in full.
        let missing = &notices[3].message;
        assert!(
            missing.contains(NCES_DATA_USAGE_AGREEMENT)
                && missing.contains(NCES_DATA_USAGE_AGREEMENT_URL),
            "{missing}"
        );
        // No characteristics file: the virtual notice is a data gap.
        assert_eq!(notices[2].kind, NoticeKind::DataGap);
        let m = &notices[1].message;
        assert!(
            m.contains("1 public schools in the region leave") && m.contains("(School 4 (4))"),
            "{m}"
        );
        assert!(
            m.contains("1 schools have no membership record and add nothing (School 3 (3))"),
            "{m}"
        );
        assert!(
            !m.contains("School 2"),
            "a school without grades 9-12 is not a gap: {m}"
        );
        // Every school complete: no gap notice.
        let clean = PublicSchools {
            schools: vec![
                school("1", Some(300), Some(300)),
                school("2", Some(0), Some(250)),
            ],
            without_membership: 0,
            ..public.clone()
        };
        let (_, n) = high_school_points(&clean, None);
        assert!(n.iter().all(|x| x.id != "landuse-high-school-unreported"));
        let private = PrivateSchools {
            survey_year: "2099-00".into(),
            schools: vec![school("P", Some(40), Some(40))],
            response: vec![],
        };
        let (pts, notices) = high_school_points(&public, Some(&private));
        assert_eq!(pts.len(), 3, "two public high schools and one private");
        assert_eq!(pts[2].id, "PSS P");
        let ids: Vec<&str> = notices.iter().map(|n| n.id.as_str()).collect();
        assert!(!ids.contains(&"landuse-private-schools-missing"), "{ids:?}");
        assert!(
            ids.contains(&"landuse-private-schools-agreement"),
            "{ids:?}"
        );
        let gap = notices
            .iter()
            .find(|n| n.id == "landuse-private-school-response")
            .unwrap();
        assert!(
            gap.message.contains("carries no weights"),
            "{}",
            gap.message
        );
    }

    /// Notice text is one line of prose: no line break and no run of spaces
    /// (either means a string continuation went wrong in the source).
    fn clean_text(s: &str) -> bool {
        !s.contains('\n') && !s.contains("  ")
    }

    #[test]
    fn college_notices_are_clean_prose() {
        let c = Colleges {
            fall_year: 2099,
            release: "provisional".into(),
            colleges: vec![College {
                unitid: "1".into(),
                name: "Campus U".into(),
                address: "1 Campus Road, Burlington, VT 05401".into(),
                county_geoid: "50007".into(),
                location: Some(LonLat {
                    lon: -73.0,
                    lat: 44.0,
                }),
                sector: 1,
                full_time: 900,
                part_time: 100,
                exclusively_distance: 100,
            }],
        };
        let (_, notices) = college_points(&c);
        for n in &notices {
            assert!(clean_text(&n.message), "{}: {:?}", n.id, n.message);
        }
    }

    fn named(id: &str, name: &str, lon: f64, lat: f64, g: i64) -> School {
        School {
            name: name.into(),
            location: LonLat { lon, lat },
            ..school(id, Some(g), Some(g))
        }
    }

    #[test]
    fn virtual_schools_are_left_out_and_the_largest_are_listed() {
        let mut online = named("V", "Statewide Virtual Academy", -73.0, 44.0, 14_317);
        online.virtual_status = Some("FULLVIRTUAL".into());
        online.city = "Hallsville".into();
        let mut hybrid = named("H", "Hybrid High", -73.0, 44.0, 200);
        hybrid.virtual_status = Some("FACEVIRTUAL".into());
        let mut plain = named("A", "Town High School", -73.0, 44.0, 900);
        plain.virtual_status = Some("NOTVIRTUAL".into());
        let mut unknown = named("B", "Other High", -73.0, 44.0, 50);
        unknown.virtual_status = Some("MISSING".into());
        let public = PublicSchools {
            membership_year: "2099-00".into(),
            geocode_year: "2099-00".into(),
            schools: vec![plain, unknown, hybrid, online],
            without_membership: 0,
            characteristics: Some("2099-00 (v.1a)".into()),
        };
        let (pts, notices) = high_school_points(&public, None);
        // The exclusively virtual school adds nothing; the other three count.
        assert_eq!(
            pts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["NCES A", "NCES B", "NCES H"]
        );
        assert_eq!(pts.iter().map(|p| p.enrollment).sum::<f64>(), 1150.0);
        let v = notices
            .iter()
            .find(|n| n.id == "landuse-high-school-virtual")
            .unwrap();
        assert_eq!(
            (v.kind, v.severity),
            (NoticeKind::Decision, Severity::Warning)
        );
        assert!(
            v.message.starts_with("1 public schools")
                && v.message
                    .contains("Statewide Virtual Academy (Hallsville, V): 14317 students; 14317 students in all"),
            "{}",
            v.message
        );
        assert!(
            v.message
                .contains("1 schools classed as primarily virtual are counted: Hybrid High (Burlington, H): 200 students"),
            "{}",
            v.message
        );
        assert!(
            v.message
                .contains("1 schools with grade 9 to 12 students carry no virtual code")
        );
        assert!(v.sources[0].contains("2099-00 (v.1a)"));
        // The list of the largest schools, highest first.
        let l = notices
            .iter()
            .find(|n| n.id == "landuse-high-school-largest")
            .unwrap();
        assert!(
            l.message.contains(
                "3 schools are counted in HSENROLL. The largest grade 9 to 12 enrollments: Town High School \
                 (Burlington, A), public: 900; Hybrid High (Burlington, H), public: 200; Other High (Burlington, B), \
                 public: 50."
            ),
            "{}",
            l.message
        );
        assert!(!l.message.contains("Statewide Virtual"));
        assert!(notices.iter().all(|n| clean_text(&n.message)));
        // With no virtual school the notice is information, not a warning.
        let none = PublicSchools {
            schools: public.schools[..3].to_vec(),
            ..public.clone()
        };
        let (_, n) = high_school_points(&none, None);
        let v = n
            .iter()
            .find(|x| x.id == "landuse-high-school-virtual")
            .unwrap();
        assert_eq!(v.severity, Severity::Info);
        assert!(v.message.starts_with("0 public schools"), "{}", v.message);
    }

    #[test]
    fn a_school_in_both_files_counts_once_and_the_response_gap_is_stated() {
        // 0.001 degrees of latitude is 111 m.
        let public = PublicSchools {
            membership_year: "2099-00".into(),
            geocode_year: "2099-00".into(),
            schools: vec![named("N1", "Navajo Preparatory School", -108.2, 36.7, 297)],
            without_membership: 0,
            characteristics: Some("2099-00".into()),
        };
        let private = PrivateSchools {
            survey_year: "2098-99".into(),
            schools: vec![
                // The same school, 111 m away: left out.
                named("P1", "NAVAJO PREPARATORY SCHOOL", -108.2, 36.701, 282),
                // The same name 555 m away: another school.
                named("P2", "NAVAJO PREPARATORY SCHOOL", -108.2, 36.705, 60),
                // Another name at the same place: another school.
                named("P3", "ST MARY ACADEMY", -108.2, 36.7, 40),
            ],
            response: vec![
                tm_data::schools::PssResponse {
                    area: "New Mexico".into(),
                    schools_in_file: 120,
                    schools_estimated: 160.0,
                    grades_9_12_in_file: 3000,
                    grades_9_12_estimated: 4000.0,
                },
                tm_data::schools::PssResponse {
                    area: "the United States".into(),
                    schools_in_file: 22_510,
                    schools_estimated: 30_553.0,
                    grades_9_12_in_file: 1_103_957,
                    grades_9_12_estimated: 1_526_953.0,
                },
            ],
        };
        let (pts, notices) = high_school_points(&public, Some(&private));
        assert_eq!(
            pts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["NCES N1", "PSS P2", "PSS P3"]
        );
        assert_eq!(pts.iter().map(|p| p.enrollment).sum::<f64>(), 397.0);
        let d = notices
            .iter()
            .find(|n| n.id == "landuse-schools-double-listed")
            .unwrap();
        assert!(
            d.message.starts_with("1 schools are in both")
                && d.message.contains(
                    "NAVAJO PREPARATORY SCHOOL (PSS P1, 282 students) is also Navajo Preparatory School (NCES N1, 297 students)"
                ),
            "{}",
            d.message
        );
        let g = notices
            .iter()
            .find(|n| n.id == "landuse-private-school-response")
            .unwrap();
        assert_eq!(g.severity, Severity::Warning);
        assert!(
            g.message.contains(
                "In New Mexico, the file holds 120 schools with 3000 students in grades 9 to 12; NCES's weights put \
                 the totals at about 160 schools and 4000 students, so the file holds about 75 percent of that \
                 enrollment (72 percent for the United States)."
            ),
            "{}",
            g.message
        );
        assert!(
            g.message
                .contains("3 private schools with grades 9 to 12 are in the file for this region")
        );
        assert!(g.message.contains("not scaled up"));
        assert!(notices.iter().all(|n| clean_text(&n.message)));
        // The name rule: generic words and punctuation do not tell schools apart.
        assert_eq!(school_name_key("The St. Mary's Academy, Inc."), "STMARYS");
        assert_eq!(school_name_key("High School"), "");
        assert!(!same_school(
            &named("a", "High School", 0.0, 0.0, 1),
            &named("b", "School", 0.0, 0.0, 1)
        ));
    }

    #[test]
    fn colleges_lose_online_only_students_in_proportion() {
        let c = Colleges {
            fall_year: 2099,
            release: "provisional".into(),
            colleges: vec![
                College {
                    unitid: "1".into(),
                    name: "Campus U".into(),
                    address: "1 Campus Road, Burlington, VT 05401".into(),
                    county_geoid: "50007".into(),
                    location: Some(LonLat {
                        lon: -73.0,
                        lat: 44.0,
                    }),
                    sector: 1,
                    full_time: 900,
                    part_time: 100,
                    exclusively_distance: 100,
                },
                College {
                    unitid: "2".into(),
                    name: "Online U".into(),
                    address: "2 Office Park, Williston, VT 05495".into(),
                    county_geoid: "50007".into(),
                    location: Some(LonLat {
                        lon: -73.1,
                        lat: 44.1,
                    }),
                    sector: 2,
                    full_time: 5000,
                    part_time: 0,
                    exclusively_distance: 5000,
                },
                College {
                    unitid: "3".into(),
                    name: "Nowhere College".into(),
                    address: String::new(),
                    county_geoid: "50007".into(),
                    location: None,
                    sector: 2,
                    full_time: 10,
                    part_time: 0,
                    exclusively_distance: 0,
                },
            ],
        };
        let (pts, notices) = college_points(&c);
        assert_eq!(pts.len(), 2);
        assert!((pts[0].enrollment - 810.0).abs() < 1e-9);
        assert!((pts[0].part_time - 90.0).abs() < 1e-9);
        assert_eq!(pts[1].enrollment, 0.0);
        let d = notices
            .iter()
            .find(|n| n.id == "landuse-college-distance")
            .unwrap();
        assert!(d.message.contains("Of 6010 students"), "{}", d.message);
        assert!(d.message.contains("5100 take only distance"));
        assert!(notices.iter().any(|n| n.id == "landuse-college-unlocated"));
        // Every institution is listed with the one address IPEDS gives.
        let l = notices
            .iter()
            .find(|n| n.id == "landuse-college-list")
            .unwrap();
        assert_eq!(l.severity, Severity::Warning);
        assert!(
            l.message.contains(
                "Campus U (IPEDS 1), 1 Campus Road, Burlington, VT 05401: 810 full-time and 90 part-time counted, 100 \
                 online-only left out"
            ),
            "{}",
            l.message
        );
        assert!(l.message.contains("Online U (IPEDS 2), 2 Office Park, Williston, VT 05495: 0 full-time and 0 part-time counted, 5000 online-only left out"));
        assert!(
            l.message
                .contains("Nowhere College (IPEDS 3), no address in IPEDS")
        );
        assert!(
            l.message
                .contains("one address and one enrollment count per institution")
        );
    }
}
