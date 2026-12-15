//! Regions (sets of counties) and the national county list for a region
//! picker, read from the Census Bureau's Gazetteer counties file.

use std::collections::BTreeSet;
use std::fmt;
use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta};
use crate::session::{DataSession, FileSpec};
use crate::vintage::YearChoice;

/// State FIPS code, USPS abbreviation, and name for the 50 states, the
/// District of Columbia, and Puerto Rico.
pub const STATES: [(&str, &str, &str); 52] = [
    ("01", "AL", "Alabama"),
    ("02", "AK", "Alaska"),
    ("04", "AZ", "Arizona"),
    ("05", "AR", "Arkansas"),
    ("06", "CA", "California"),
    ("08", "CO", "Colorado"),
    ("09", "CT", "Connecticut"),
    ("10", "DE", "Delaware"),
    ("11", "DC", "District of Columbia"),
    ("12", "FL", "Florida"),
    ("13", "GA", "Georgia"),
    ("15", "HI", "Hawaii"),
    ("16", "ID", "Idaho"),
    ("17", "IL", "Illinois"),
    ("18", "IN", "Indiana"),
    ("19", "IA", "Iowa"),
    ("20", "KS", "Kansas"),
    ("21", "KY", "Kentucky"),
    ("22", "LA", "Louisiana"),
    ("23", "ME", "Maine"),
    ("24", "MD", "Maryland"),
    ("25", "MA", "Massachusetts"),
    ("26", "MI", "Michigan"),
    ("27", "MN", "Minnesota"),
    ("28", "MS", "Mississippi"),
    ("29", "MO", "Missouri"),
    ("30", "MT", "Montana"),
    ("31", "NE", "Nebraska"),
    ("32", "NV", "Nevada"),
    ("33", "NH", "New Hampshire"),
    ("34", "NJ", "New Jersey"),
    ("35", "NM", "New Mexico"),
    ("36", "NY", "New York"),
    ("37", "NC", "North Carolina"),
    ("38", "ND", "North Dakota"),
    ("39", "OH", "Ohio"),
    ("40", "OK", "Oklahoma"),
    ("41", "OR", "Oregon"),
    ("42", "PA", "Pennsylvania"),
    ("44", "RI", "Rhode Island"),
    ("45", "SC", "South Carolina"),
    ("46", "SD", "South Dakota"),
    ("47", "TN", "Tennessee"),
    ("48", "TX", "Texas"),
    ("49", "UT", "Utah"),
    ("50", "VT", "Vermont"),
    ("51", "VA", "Virginia"),
    ("53", "WA", "Washington"),
    ("54", "WV", "West Virginia"),
    ("55", "WI", "Wisconsin"),
    ("56", "WY", "Wyoming"),
    ("72", "PR", "Puerto Rico"),
];

/// A two-digit state FIPS code.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StateFips(String);

impl StateFips {
    pub fn new(code: &str) -> Result<Self> {
        if STATES.iter().any(|(f, _, _)| *f == code) {
            Ok(Self(code.to_string()))
        } else {
            Err(DataError::Invalid(format!(
                "{code:?} is not a state FIPS code"
            )))
        }
    }
    pub fn code(&self) -> &str {
        &self.0
    }
    /// Uppercase USPS abbreviation, for example `VT`.
    pub fn usps(&self) -> &'static str {
        STATES
            .iter()
            .find(|(f, _, _)| *f == self.0)
            .map(|s| s.1)
            .unwrap_or("")
    }
    /// Lowercase USPS abbreviation, as LODES and PUMS file names use.
    pub fn usps_lower(&self) -> String {
        self.usps().to_ascii_lowercase()
    }
    pub fn name(&self) -> &'static str {
        STATES
            .iter()
            .find(|(f, _, _)| *f == self.0)
            .map(|s| s.2)
            .unwrap_or("")
    }
}

impl fmt::Display for StateFips {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A county by state and county FIPS codes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CountyFips {
    pub state: StateFips,
    county: String,
}

impl CountyFips {
    /// `state` is two digits, `county` three.
    pub fn new(state: &str, county: &str) -> Result<Self> {
        let state = StateFips::new(state)?;
        if county.len() != 3 || !county.bytes().all(|b| b.is_ascii_digit()) {
            return Err(DataError::Invalid(format!(
                "{county:?} is not a three-digit county FIPS code"
            )));
        }
        Ok(Self {
            state,
            county: county.to_string(),
        })
    }

    /// From a five-digit GEOID such as `50007`.
    pub fn from_geoid(geoid: &str) -> Result<Self> {
        // Digits are checked before the text is sliced: a five-byte string
        // with a multi-byte character has no boundary at byte 2.
        if geoid.len() != 5 || !geoid.bytes().all(|b| b.is_ascii_digit()) {
            return Err(DataError::Invalid(format!(
                "{geoid:?} is not a five-digit county GEOID"
            )));
        }
        Self::new(&geoid[..2], &geoid[2..])
    }

    pub fn county(&self) -> &str {
        &self.county
    }

    /// Five-digit GEOID.
    pub fn geoid(&self) -> String {
        format!("{}{}", self.state.code(), self.county)
    }
}

/// A study region: a named set of counties.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub name: String,
    counties: BTreeSet<CountyFips>,
}

impl Region {
    pub fn new(
        name: impl Into<String>,
        counties: impl IntoIterator<Item = CountyFips>,
    ) -> Result<Self> {
        let counties: BTreeSet<CountyFips> = counties.into_iter().collect();
        if counties.is_empty() {
            return Err(DataError::Invalid(
                "a region needs at least one county".into(),
            ));
        }
        Ok(Self {
            name: name.into(),
            counties,
        })
    }

    /// Counties in GEOID order.
    pub fn counties(&self) -> impl Iterator<Item = &CountyFips> {
        self.counties.iter()
    }

    /// States the region touches, in FIPS order.
    pub fn states(&self) -> BTreeSet<StateFips> {
        self.counties.iter().map(|c| c.state.clone()).collect()
    }

    /// Counties in one state.
    pub fn counties_in(&self, state: &StateFips) -> Vec<&CountyFips> {
        self.counties.iter().filter(|c| &c.state == state).collect()
    }

    /// True when a GEOID (county, tract, block group, or block) lies in the region.
    pub fn contains_geoid(&self, geoid: &str) -> bool {
        // `get` returns `None` instead of panicking when bytes 2 to 5 are
        // not whole characters.
        let Some(county) = geoid.get(2..5) else {
            return false;
        };
        self.counties
            .iter()
            .any(|c| geoid.starts_with(c.state.code()) && county == c.county())
    }
}

/// A longitude and latitude in decimal degrees.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LonLat {
    pub lon: f64,
    pub lat: f64,
}

/// One county for the region picker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountyInfo {
    pub fips: CountyFips,
    pub usps: String,
    pub name: String,
    pub land_area_m2: i64,
    pub water_area_m2: i64,
    /// Census internal point (NAD83 degrees as published).
    pub internal_point: LonLat,
}

/// The national county list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountyList {
    pub year: u16,
    /// Sorted by GEOID.
    pub counties: Vec<CountyInfo>,
}

impl CountyList {
    pub fn find(&self, geoid: &str) -> Option<&CountyInfo> {
        self.counties
            .binary_search_by(|c| c.fips.geoid().as_str().cmp(geoid))
            .ok()
            .map(|i| &self.counties[i])
    }

    /// Case-insensitive search on "name, state" for a picker.
    pub fn search(&self, text: &str) -> Vec<&CountyInfo> {
        let t = text.to_lowercase();
        self.counties
            .iter()
            .filter(|c| {
                format!("{}, {}, {}", c.name, c.usps, c.fips.state.name())
                    .to_lowercase()
                    .contains(&t)
            })
            .collect()
    }
}

/// Parses a Gazetteer counties file. Recent files are pipe-delimited; older
/// ones are tab-delimited with trailing spaces in the header. Columns are
/// found by name.
pub fn parse_gazetteer_counties(text: &str) -> Result<Vec<CountyInfo>> {
    let file = "Gazetteer counties file";
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DataError::parse(file, "the file is empty"))?;
    let delim = if header.contains('|') { '|' } else { '\t' };
    let cols: Vec<String> = header.split(delim).map(|c| c.trim().to_string()).collect();
    let idx = |name: &str| {
        cols.iter()
            .position(|c| c == name)
            .ok_or_else(|| DataError::parse(file, format!("no {name} column")))
    };
    let (i_usps, i_geoid, i_name) = (idx("USPS")?, idx("GEOID")?, idx("NAME")?);
    let (i_aland, i_awater) = (idx("ALAND")?, idx("AWATER")?);
    let (i_lat, i_lon) = (idx("INTPTLAT")?, idx("INTPTLONG")?);
    let mut out = Vec::new();
    for (n, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(delim).map(str::trim).collect();
        let get = |i: usize| {
            f.get(i)
                .copied()
                .ok_or_else(|| DataError::parse(file, format!("line {} is short", n + 2)))
        };
        let num = |i: usize| -> Result<i64> {
            get(i)?
                .parse()
                .map_err(|_| DataError::parse(file, format!("line {}: bad number", n + 2)))
        };
        let deg = |i: usize| -> Result<f64> {
            get(i)?
                .parse()
                .map_err(|_| DataError::parse(file, format!("line {}: bad coordinate", n + 2)))
        };
        out.push(CountyInfo {
            fips: CountyFips::from_geoid(get(i_geoid)?)?,
            usps: get(i_usps)?.to_string(),
            name: get(i_name)?.to_string(),
            land_area_m2: num(i_aland)?,
            water_area_m2: num(i_awater)?,
            internal_point: LonLat {
                lon: deg(i_lon)?,
                lat: deg(i_lat)?,
            },
        });
    }
    out.sort_by_key(|c| c.fips.geoid());
    Ok(out)
}

const GAZ_ROOT: &str = "https://www2.census.gov/geo/docs/maps-data/data/gazetteer/";

impl DataSession {
    /// The national county list with names, land and water area, and
    /// internal points, from the Census Gazetteer counties file.
    pub fn county_list(&mut self, year: YearChoice) -> Result<CountyList> {
        let choice = self.discover_year(
            year,
            "a national Gazetteer counties file",
            GAZ_ROOT,
            "",
            "_Gazetteer/",
            |s, y| {
                let url = format!("{GAZ_ROOT}{y}_Gazetteer/");
                let l = s.index_text(&url, "Gazetteer year listing", Expect::Html)?;
                let want = format!("{y}_Gaz_counties_national.zip");
                Ok(l.names()
                    .contains(&want)
                    .then(|| format!("{want} is listed at {}", l.describe())))
            },
        )?;
        let y = choice.year;
        let file_name = format!("{y}_Gaz_counties_national.zip");
        let spec = FileSpec {
            dataset_id: "census-gazetteer-counties".into(),
            file_name: file_name.clone(),
            url: format!("{GAZ_ROOT}{y}_Gazetteer/{file_name}"),
            with_key: false,
            expect: Expect::Data,
            label: format!("{y} county list (Census Gazetteer)"),
            meta: DatasetMeta {
                title: format!("{y} Census Gazetteer counties file (national)"),
                publisher: CENSUS_PUBLISHER.into(),
                license: CENSUS_TERMS.into(),
                attribution: format!("Source: U.S. Census Bureau, {y} Gazetteer Files."),
                vintage: y.to_string(),
                vintage_method: choice.method,
            },
            checksum: None,
        };
        let files = self.ensure_files(&[spec])?;
        let f =
            std::fs::File::open(&files[0].path).map_err(|e| DataError::io(&files[0].path, &e))?;
        let mut zip =
            zip::ZipArchive::new(f).map_err(|e| DataError::parse(&file_name, e.to_string()))?;
        let mut text = String::new();
        let member = crate::archive::find_member(&zip, ".txt")
            .ok_or_else(|| DataError::parse(&file_name, "no .txt file inside"))?;
        zip.by_name(&member)
            .map_err(|e| DataError::parse(&file_name, e.to_string()))?
            .read_to_string(&mut text)
            .map_err(|e| DataError::parse(&file_name, e.to_string()))?;
        Ok(CountyList {
            year: y,
            counties: parse_gazetteer_counties(&text)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_basics() {
        let r = Region::new(
            "Test",
            [
                CountyFips::new("50", "007").unwrap(),
                CountyFips::new("36", "019").unwrap(),
                CountyFips::new("50", "007").unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(r.counties().count(), 2);
        let states: Vec<String> = r.states().iter().map(|s| s.code().to_string()).collect();
        assert_eq!(states, vec!["36", "50"]);
        assert!(r.contains_geoid("500070001001"));
        assert!(r.contains_geoid("500070001001023"));
        assert!(!r.contains_geoid("500110001001"));
        assert!(!r.contains_geoid("5000"));
        assert_eq!(StateFips::new("50").unwrap().usps_lower(), "vt");
        assert!(StateFips::new("03").is_err());
        assert!(CountyFips::new("50", "7").is_err());
        assert!(Region::new("empty", []).is_err());
    }

    /// A code that is five bytes long but not five ASCII digits is refused
    /// with an error. "1é23" is five bytes with a two-byte character across
    /// byte index 2, which used to panic in the slice.
    #[test]
    fn geoid_that_is_not_five_ascii_digits_is_an_error_not_a_panic() {
        for bad in [
            "1\u{e9}23",
            "\u{e9}123",
            "50\u{e9}7",
            "5000\u{b9}",
            "50 07",
            "5000a",
        ] {
            assert!(CountyFips::from_geoid(bad).is_err(), "{bad:?}");
        }
        assert_eq!(CountyFips::from_geoid("50007").unwrap().geoid(), "50007");
        let r = Region::new("Test", [CountyFips::new("50", "007").unwrap()]).unwrap();
        // Text that is not a GEOID never matches and never panics.
        assert!(!r.contains_geoid("50\u{e9}070001"));
        assert!(!r.contains_geoid("5\u{e9}0070"));
    }

    #[test]
    fn gazetteer_pipe_and_tab() {
        let pipe = "USPS|GEOID|GEOIDFQ|ANSICODE|NAME|ALAND|AWATER|ALAND_SQMI|AWATER_SQMI|INTPTLAT|INTPTLONG\n\
                    VT|50007|0500000US50007|01461760|Chittenden County|1394000000|300000000|538.2|115.8|44.46|-73.08\n\
                    NM|35013|0500000US35013|00929109|Do\u{f1}a Ana County|9863137637|17594321|3808.179|6.793|32.346505|-106.835319\n";
        let c = parse_gazetteer_counties(pipe).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].fips.geoid(), "35013");
        assert_eq!(c[0].name, "Do\u{f1}a Ana County");
        assert_eq!(c[1].land_area_m2, 1_394_000_000);
        assert_eq!(c[1].internal_point.lon, -73.08);

        let tab = "USPS\tGEOID\tANSICODE\tNAME\tALAND\tAWATER\tALAND_SQMI\tAWATER_SQMI\tINTPTLAT\tINTPTLONG   \n\
                   AL\t01001\t00161526\tAutauga County\t1539631459\t25677536\t594.455\t9.914\t32.532237\t-86.64644\n";
        let c = parse_gazetteer_counties(tab).unwrap();
        assert_eq!(c[0].fips.geoid(), "01001");
        assert_eq!(c[0].internal_point.lon, -86.64644);

        let list = CountyList {
            year: 2026,
            counties: parse_gazetteer_counties(pipe).unwrap(),
        };
        assert_eq!(list.find("50007").unwrap().name, "Chittenden County");
        assert_eq!(list.search("vermont").len(), 1);
        assert!(parse_gazetteer_counties("USPS|GEOID\nVT|50007\n").is_err());
    }
}
