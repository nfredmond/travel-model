//! Seed records: PUMS households and people in noninstitutional group
//! quarters, with the MTC codes the model needs.
//!
//! As in MTC's `create_seed_population.py` (lines 330-386), each person in
//! noninstitutional group quarters (`TYPEHUGQ` 3) becomes a one-person unit
//! weighted by the person weight `PWGTP`, because group quarters records
//! carry a housing weight of zero. Vacant units (`NP` 0) and institutional
//! group quarters (`TYPEHUGQ` 2) are dropped.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_data::Notice;
use tm_data::pums::{PumsState, PumsTable};

use crate::error::{Result, SynthError, info, warning};
use crate::recode::{self, GqType};

/// Household-file columns the synthesizer reads (besides `SERIALNO`,
/// `PUMA`, and `WGTP`, which are always kept).
pub const HOUSEHOLD_COLUMNS: [&str; 7] = ["ADJINC", "NP", "TYPEHUGQ", "HHT", "HINCP", "VEH", "TEN"];

/// Person-file columns the synthesizer reads (besides `SERIALNO`, `PUMA`,
/// and `PWGTP`).
pub const PERSON_COLUMNS: [&str; 10] = [
    "SPORDER", "ADJINC", "AGEP", "SEX", "ESR", "SCHG", "WKHP", "WKWN", "MIL", "PINCP",
];

/// What a seed unit is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum UnitKind {
    Household,
    GroupQuarters(GqType),
}

impl UnitKind {
    /// MTC's `gqtype`: 0 for a household, 1 to 3 for group quarters.
    pub fn gqtype(self) -> u8 {
        match self {
            UnitKind::Household => 0,
            UnitKind::GroupQuarters(g) => g.code(),
        }
    }
}

/// One seed person, with PUMS fields as published (`None` for a blank) and
/// MTC codes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeedPerson {
    pub sporder: u32,
    pub age: u32,
    pub sex: u8,
    pub esr: Option<u8>,
    pub schg: Option<u8>,
    pub wkhp: Option<u32>,
    pub wkwn: Option<u32>,
    pub mil: Option<u8>,
    pub pemploy: u8,
    pub pstudent: u8,
    pub ptype: u8,
}

/// One seed unit: a household, or one person in noninstitutional group
/// quarters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeedUnit {
    pub serial: String,
    /// Two-digit state FIPS code.
    pub state: String,
    /// Five-digit PUMA code.
    pub puma: String,
    pub kind: UnitKind,
    /// PUMS weight: `WGTP` for a household, `PWGTP` for group quarters.
    pub weight: f64,
    /// Persons (`NP`; 1 for group quarters).
    pub size: u32,
    /// PUMS `HHT` (1 to 7); 0 for group quarters.
    pub hht: u8,
    /// PUMS `TEN` (1 to 4); `None` for group quarters.
    pub tenure: Option<u8>,
    /// PUMS `VEH` (0 to 6, 6 meaning six or more); `None` for group quarters.
    pub vehicles: Option<u8>,
    /// Income in dollars of the ACS release's last year: `HINCP x ADJINC /
    /// 1,000,000` for a household, `PINCP x ADJINC / 1,000,000` for a person
    /// in group quarters (MTC's rule, `create_seed_population.py:285-297`).
    pub income_acs: f64,
    /// Employed persons (`ESR` 1, 2, 4, 5): the model's `workers` column.
    pub workers: u32,
    /// Persons at work in the reference week (`ESR` 1, 4): the ACS worker
    /// definition the B08202 control uses.
    pub workers_at_work: u32,
    /// The unit's persons are `persons[first_person..first_person + size]`.
    pub first_person: usize,
}

/// Seed units and persons for the PUMAs the region needs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seed {
    /// Sorted by state, PUMA, serial number.
    pub units: Vec<SeedUnit>,
    pub persons: Vec<SeedPerson>,
    pub notices: Vec<Notice>,
}

impl Seed {
    pub fn persons_of(&self, unit: &SeedUnit) -> &[SeedPerson] {
        &self.persons[unit.first_person..unit.first_person + unit.size as usize]
    }
}

struct Cols {
    idx: BTreeMap<&'static str, usize>,
}

impl Cols {
    fn new(t: &PumsTable, names: &[&'static str]) -> Result<Self> {
        let mut idx = BTreeMap::new();
        for n in names {
            let i = t.column_index(n).ok_or_else(|| {
                SynthError::Invalid(format!(
                    "the PUMS {:?} file for state {} has no {n} column",
                    t.kind,
                    t.state.code()
                ))
            })?;
            idx.insert(*n, i);
        }
        Ok(Self { idx })
    }
    fn raw<'a>(&self, t: &'a PumsTable, row: usize, name: &str) -> &'a str {
        t.get_at(row, self.idx[name]).unwrap_or("").trim()
    }
}

fn parse_opt<T: std::str::FromStr>(s: &str, what: &str, serial: &str) -> Result<Option<T>> {
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<T>().map(Some).map_err(|_| {
        SynthError::Invalid(format!(
            "PUMS record {serial}: {what} value {s:?} is not a number"
        ))
    })
}

fn parse_req<T: std::str::FromStr>(s: &str, what: &str, serial: &str) -> Result<T> {
    parse_opt(s, what, serial)?
        .ok_or_else(|| SynthError::Invalid(format!("PUMS record {serial}: {what} is blank")))
}

/// Builds the seed from PUMS records in the PUMAs listed as
/// `(state FIPS, PUMA)`. Group quarters units are kept only when
/// `include_gq` is true.
pub fn build_seed(
    states: &[PumsState],
    pumas: &BTreeSet<(String, String)>,
    include_gq: bool,
) -> Result<Seed> {
    let mut units: Vec<SeedUnit> = Vec::new();
    let mut persons: Vec<SeedPerson> = Vec::new();
    let mut notices = Vec::new();
    let mut dropped_mismatch = 0usize;
    let mut gq_found_without_flag = 0usize;
    for st in states {
        let h = &st.households;
        let p = &st.persons;
        let state = h.state.code().to_string();
        let hc = Cols::new(h, &HOUSEHOLD_COLUMNS)?;
        let pc = Cols::new(p, &PERSON_COLUMNS)?;
        // Units in the wanted PUMAs, keyed by serial number.
        let mut by_serial: BTreeMap<&str, usize> = BTreeMap::new();
        let mut rows: Vec<usize> = Vec::new();
        for r in 0..h.len() {
            if !pumas.contains(&(state.clone(), h.puma(r).to_string())) {
                continue;
            }
            let serial = h.serial_no(r);
            let np: u32 = parse_req(hc.raw(h, r, "NP"), "NP", serial)?;
            let keep = match hc.raw(h, r, "TYPEHUGQ") {
                "1" => np > 0,
                "3" => {
                    if !include_gq {
                        gq_found_without_flag += 1;
                    }
                    include_gq
                }
                _ => false,
            };
            if keep {
                by_serial.insert(serial, rows.len());
                rows.push(r);
            }
        }
        // Person rows of each kept unit.
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
        for r in 0..p.len() {
            if let Some(&u) = by_serial.get(p.serial_no(r)) {
                members[u].push(r);
            }
        }
        for (u, &r) in rows.iter().enumerate() {
            let serial = h.serial_no(r);
            let np: u32 = parse_req(hc.raw(h, r, "NP"), "NP", serial)?;
            let mut m: Vec<(u32, usize)> = Vec::with_capacity(members[u].len());
            for &pr in &members[u] {
                m.push((parse_req(pc.raw(p, pr, "SPORDER"), "SPORDER", serial)?, pr));
            }
            m.sort();
            if m.len() != np as usize || m.windows(2).any(|w| w[0].0 == w[1].0) {
                dropped_mismatch += 1;
                continue;
            }
            let first_person = persons.len();
            let mut workers = 0;
            let mut at_work = 0;
            for &(sporder, pr) in &m {
                let age: u32 = parse_req(pc.raw(p, pr, "AGEP"), "AGEP", serial)?;
                let sex: u8 = parse_req(pc.raw(p, pr, "SEX"), "SEX", serial)?;
                let esr: Option<u8> = parse_opt(pc.raw(p, pr, "ESR"), "ESR", serial)?;
                let schg: Option<u8> = parse_opt(pc.raw(p, pr, "SCHG"), "SCHG", serial)?;
                let wkhp: Option<u32> = parse_opt(pc.raw(p, pr, "WKHP"), "WKHP", serial)?;
                let wkwn: Option<u32> = parse_opt(pc.raw(p, pr, "WKWN"), "WKWN", serial)?;
                let mil: Option<u8> = parse_opt(pc.raw(p, pr, "MIL"), "MIL", serial)?;
                let pe = recode::pemploy(esr, wkhp, wkwn);
                let ps = recode::pstudent(schg);
                workers += u32::from(recode::employed(esr));
                at_work += u32::from(recode::at_work(esr));
                persons.push(SeedPerson {
                    sporder,
                    age,
                    sex,
                    esr,
                    schg,
                    wkhp,
                    wkwn,
                    mil,
                    pemploy: pe,
                    pstudent: ps,
                    ptype: recode::ptype(age, pe, ps),
                });
            }
            let gq = hc.raw(h, r, "TYPEHUGQ") == "3";
            let (kind, weight, income_acs) = if gq {
                let (_, pr) = m[0];
                let pw = p.weight(pr) as f64;
                let adj: f64 = parse_req(pc.raw(p, pr, "ADJINC"), "ADJINC", serial)?;
                let inc: f64 = parse_opt(pc.raw(p, pr, "PINCP"), "PINCP", serial)?.unwrap_or(0.0);
                let person = &persons[first_person];
                (
                    UnitKind::GroupQuarters(recode::gq_type(person.mil, person.schg)),
                    pw,
                    inc * adj / 1_000_000.0,
                )
            } else {
                let adj: f64 = parse_req(hc.raw(h, r, "ADJINC"), "ADJINC", serial)?;
                let inc: f64 = parse_req(hc.raw(h, r, "HINCP"), "HINCP", serial)?;
                (
                    UnitKind::Household,
                    h.weight(r) as f64,
                    inc * adj / 1_000_000.0,
                )
            };
            units.push(SeedUnit {
                serial: serial.to_string(),
                state: state.clone(),
                puma: h.puma(r).to_string(),
                kind,
                weight,
                size: np,
                hht: if gq {
                    0
                } else {
                    parse_req(hc.raw(h, r, "HHT"), "HHT", serial)?
                },
                tenure: if gq {
                    None
                } else {
                    parse_opt(hc.raw(h, r, "TEN"), "TEN", serial)?
                },
                vehicles: if gq {
                    None
                } else {
                    parse_opt(hc.raw(h, r, "VEH"), "VEH", serial)?
                },
                income_acs,
                workers,
                workers_at_work: at_work,
                first_person,
            });
        }
    }
    if dropped_mismatch > 0 {
        notices.push(warning(format!(
            "{dropped_mismatch} PUMS housing records were left out of the seed because their person records did \
             not match the household size (NP)."
        )));
    }
    if gq_found_without_flag > 0 {
        notices.push(info(format!(
            "Group quarters are switched off: {gq_found_without_flag} PUMS records for people in \
             noninstitutional group quarters in the region's PUMAs were not used."
        )));
    }
    // Sort units by (state, PUMA, serial) and renumber persons to follow.
    let mut order: Vec<usize> = (0..units.len()).collect();
    order.sort_by(|&a, &b| {
        (&units[a].state, &units[a].puma, &units[a].serial).cmp(&(
            &units[b].state,
            &units[b].puma,
            &units[b].serial,
        ))
    });
    let mut out_units = Vec::with_capacity(units.len());
    let mut out_persons = Vec::with_capacity(persons.len());
    for i in order {
        let mut u = units[i].clone();
        let ps = &persons[u.first_person..u.first_person + u.size as usize];
        u.first_person = out_persons.len();
        out_persons.extend_from_slice(ps);
        out_units.push(u);
    }
    Ok(Seed {
        units: out_units,
        persons: out_persons,
        notices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_data::pums::{PumsKind, read_pums_csv};
    use tm_data::{StateFips, Vintage};

    const H: &str = "RT,SERIALNO,PUMA,ADJINC,WGTP,NP,TYPEHUGQ,HHT,HINCP,VEH,TEN\n\
        H,2024HU0000002,00100,1015250,20,2,1,1,50000,2,1\n\
        H,2024HU0000001,00100,1015250,10,1,1,6,-500,0,3\n\
        H,2024HU0000003,00100,1015250,15,0,1,,,,\n\
        H,2024GQ0000001,00100,1015250,0,1,3,,,,\n\
        H,2024GQ0000002,00100,1015250,0,1,2,,,,\n\
        H,2024HU0000009,00200,1015250,30,1,1,4,1000,1,3\n\
        H,2024HU0000010,00100,1015250,30,2,1,1,1000,1,3\n";
    const P: &str = "RT,SERIALNO,PUMA,SPORDER,ADJINC,PWGTP,AGEP,SEX,ESR,SCHG,WKHP,WKWN,MIL,PINCP\n\
        P,2024HU0000002,00100,2,1015250,21,8,2,,04,,,,\n\
        P,2024HU0000002,00100,1,1015250,20,40,1,1,,40,50,4,50000\n\
        P,2024HU0000001,00100,1,1015250,10,70,2,6,,,,4,-500\n\
        P,2024GQ0000001,00100,1,1015250,33,19,1,2,15,10,20,4,3000\n\
        P,2024GQ0000002,00100,1,1015250,40,85,2,6,,,,4,9000\n\
        P,2024HU0000009,00200,1,1015250,30,30,1,1,,40,52,4,1000\n\
        P,2024HU0000010,00100,1,1015250,30,30,1,1,,40,52,4,1000\n";

    fn state() -> Vec<PumsState> {
        let vt = StateFips::new("50").unwrap();
        let v = Vintage::span(2020, 2024);
        vec![PumsState {
            households: read_pums_csv(H.as_bytes(), "h", PumsKind::Household, vt.clone(), v)
                .unwrap(),
            persons: read_pums_csv(P.as_bytes(), "p", PumsKind::Person, vt, v).unwrap(),
        }]
    }

    fn pumas() -> BTreeSet<(String, String)> {
        [("50".to_string(), "00100".to_string())].into()
    }

    #[test]
    fn builds_households_and_group_quarters() {
        let s = build_seed(&state(), &pumas(), true).unwrap();
        // Vacant unit, institutional GQ, other PUMA, and the household whose
        // NP disagrees with its person records are left out.
        let serials: Vec<&str> = s.units.iter().map(|u| u.serial.as_str()).collect();
        assert_eq!(serials, ["2024GQ0000001", "2024HU0000001", "2024HU0000002"]);
        assert_eq!(s.notices.len(), 1, "{:?}", s.notices);
        let gq = &s.units[0];
        assert_eq!(gq.kind, UnitKind::GroupQuarters(GqType::College));
        assert_eq!(gq.weight, 33.0);
        assert_eq!(gq.hht, 0);
        assert_eq!(gq.vehicles, None);
        assert!((gq.income_acs - 3000.0 * 1.01525).abs() < 1e-9);
        assert_eq!((gq.workers, gq.workers_at_work), (1, 0));
        let fam = &s.units[2];
        assert_eq!(fam.kind, UnitKind::Household);
        assert_eq!(fam.weight, 20.0);
        assert_eq!(
            (fam.size, fam.hht, fam.vehicles, fam.tenure),
            (2, 1, Some(2), Some(1))
        );
        assert!((fam.income_acs - 50_762.5).abs() < 1e-9);
        let ps = s.persons_of(fam);
        // Persons follow SPORDER, not file order.
        assert_eq!((ps[0].sporder, ps[0].age, ps[0].ptype), (1, 40, 1));
        assert_eq!((ps[1].sporder, ps[1].age, ps[1].ptype), (2, 8, 7));
        assert_eq!(ps[1].pstudent, 1);
        let single = &s.units[1];
        assert!(single.income_acs < 0.0);
        assert_eq!(s.persons_of(single)[0].ptype, 5);
    }

    #[test]
    fn group_quarters_can_be_switched_off() {
        let s = build_seed(&state(), &pumas(), false).unwrap();
        assert_eq!(s.units.len(), 2);
        assert!(s.notices.iter().any(|n| n.message.contains("switched off")));
    }
}
