//! PUMS fields to the MTC Travel Model One codes the model pack reads.
//!
//! The rules are MTC's own, from `bay_area/create_seed_population.py` in
//! `BayAreaMetro/populationsim` (master at commit `6d47afb1`, 2026-10-29;
//! BSD-3-Clause), lines cited below. The code here is a rewrite, not a copy.
//! One substitution: MTC's script reads `WKW` (weeks worked, in six
//! categories); PUMS files from 2019 on publish `WKWN` (weeks worked, 1 to
//! 52) instead. MTC's full-time test, `WKW` 1 to 4, is "27 to 52 weeks"
//! (PUMS data dictionary), so it becomes `WKWN >= 27`.
//!
//! Codes (`packs/mtc-tm1/configs/constants.yaml`):
//! - `pemploy`: 1 full-time worker, 2 part-time worker, 3 not in the labor
//!   force (or unemployed), 4 under 16.
//! - `pstudent`: 1 preschool through grade 12, 2 college or graduate
//!   school, 3 not a student.
//! - `ptype`: 1 full-time worker, 2 part-time worker, 3 university student,
//!   4 non-working adult, 5 non-working senior, 6 driving-age student,
//!   7 non-driving-age student, 8 child too young for school.
//! - `HHT`: PUMS `HHT` (1 to 7) for households; 0 for group quarters, as
//!   MTC's `postprocess_recode.py` line 208 does.

use serde::{Deserialize, Serialize};

/// Noninstitutional group quarters type, MTC's `gqtype` (1 to 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum GqType {
    /// College or university student housing.
    College = 1,
    /// Military quarters.
    Military = 2,
    /// Other noninstitutional facilities.
    OtherNoninstitutional = 3,
}

impl GqType {
    pub fn code(self) -> u8 {
        self as u8
    }
    pub fn label(self) -> &'static str {
        match self {
            GqType::College => "college or university student housing",
            GqType::Military => "military quarters",
            GqType::OtherNoninstitutional => "other noninstitutional group quarters",
        }
    }
}

/// Employed: PUMS `ESR` 1, 2, 4, or 5 (civilian or armed forces, at work or
/// with a job but not at work). MTC's worker count
/// (`create_seed_population.py:197-198`).
pub fn employed(esr: Option<u8>) -> bool {
    matches!(esr, Some(1 | 2 | 4 | 5))
}

/// At work during the ACS reference week: `ESR` 1 or 4. This is the ACS
/// journey-to-work definition of a worker ("members of the Armed Forces and
/// civilians who were at work during the reference week", 2024 ACS Subject
/// Definitions, Journey to Work, p. 104), which tables in the B08 series,
/// including B08202, tabulate.
pub fn at_work(esr: Option<u8>) -> bool {
    matches!(esr, Some(1 | 4))
}

/// `pemploy` (`create_seed_population.py:227-233`).
pub fn pemploy(esr: Option<u8>, wkhp: Option<u32>, wkwn: Option<u32>) -> u8 {
    // Order follows the script: later assignments win.
    let mut v = 0u8; // MTC starts from 999, which every branch below replaces.
    if employed(esr) {
        v = 2;
        if wkwn.is_some_and(|w| w >= 27) && wkhp.is_some_and(|h| h >= 35) {
            v = 1;
        }
    }
    if esr.is_none() {
        v = 4;
    }
    if matches!(esr, Some(3 | 6)) {
        v = 3;
    }
    v
}

/// `pstudent` from `SCHG` (`create_seed_population.py:254-256`).
pub fn pstudent(schg: Option<u8>) -> u8 {
    match schg {
        Some(1..=14) => 1,
        Some(15 | 16) => 2,
        _ => 3,
    }
}

/// `ptype` (`create_seed_population.py:259-267`), applied in the script's
/// order so later rules override earlier ones.
pub fn ptype(age: u32, pemploy: u8, pstudent: u8) -> u8 {
    let mut t = 5;
    if age < 65 {
        t = 4;
    }
    if pemploy == 2 {
        t = 2;
    }
    if pstudent == 1 {
        t = 6;
    }
    if pstudent == 2 || (age >= 20 && pstudent == 1) {
        t = 3;
    }
    if pemploy == 1 {
        t = 1;
    }
    if age <= 15 {
        t = 7;
    }
    if age < 6 && pstudent == 3 {
        t = 8;
    }
    t
}

/// Group quarters type for a person in noninstitutional group quarters
/// (`TYPEHUGQ` 3): college if attending college or graduate school, else
/// military if on active duty (`MIL` 1), else other
/// (`create_seed_population.py:371-374`).
pub fn gq_type(mil: Option<u8>, schg: Option<u8>) -> GqType {
    if matches!(schg, Some(15 | 16)) {
        GqType::College
    } else if mil == Some(1) {
        GqType::Military
    } else {
        GqType::OtherNoninstitutional
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn employment() {
        // Under 16: ESR blank.
        assert_eq!(pemploy(None, None, None), 4);
        // Full time needs 27+ weeks and 35+ hours.
        assert_eq!(pemploy(Some(1), Some(40), Some(52)), 1);
        assert_eq!(pemploy(Some(4), Some(35), Some(27)), 1);
        assert_eq!(pemploy(Some(1), Some(34), Some(52)), 2);
        assert_eq!(pemploy(Some(2), Some(40), Some(26)), 2);
        // Employed with no hours reported counts as part time, as in MTC's
        // script (a NaN comparison is false).
        assert_eq!(pemploy(Some(5), None, None), 2);
        // Unemployed and not in the labor force.
        assert_eq!(pemploy(Some(3), Some(40), Some(52)), 3);
        assert_eq!(pemploy(Some(6), None, None), 3);
        assert!(employed(Some(2)) && !at_work(Some(2)));
        assert!(employed(Some(4)) && at_work(Some(4)));
        assert!(!employed(Some(3)) && !employed(None));
    }

    #[test]
    fn students_and_person_types() {
        assert_eq!(pstudent(Some(1)), 1);
        assert_eq!(pstudent(Some(14)), 1);
        assert_eq!(pstudent(Some(15)), 2);
        assert_eq!(pstudent(Some(16)), 2);
        assert_eq!(pstudent(None), 3);

        assert_eq!(ptype(40, 1, 3), 1); // full-time worker
        assert_eq!(ptype(40, 1, 2), 1); // full-time worker who studies
        assert_eq!(ptype(40, 2, 3), 2); // part-time worker
        assert_eq!(ptype(21, 2, 2), 3); // part-time worker in college
        assert_eq!(ptype(19, 3, 2), 3); // college student
        assert_eq!(ptype(22, 3, 1), 3); // 20+ in grade school counts as university
        assert_eq!(ptype(40, 3, 3), 4); // non-working adult
        assert_eq!(ptype(70, 3, 3), 5); // non-working senior
        assert_eq!(ptype(70, 2, 3), 2); // senior working part time
        assert_eq!(ptype(17, 3, 1), 6); // driving-age student
        assert_eq!(ptype(17, 2, 1), 6); // working driving-age student
        assert_eq!(ptype(17, 3, 3), 4); // 16-19 not in school, not working
        assert_eq!(ptype(10, 4, 1), 7); // child in school
        assert_eq!(ptype(15, 4, 3), 7); // under 16 not in school is still 7
        assert_eq!(ptype(5, 4, 3), 8); // preschool age, not enrolled
        assert_eq!(ptype(4, 4, 1), 7); // in preschool
    }

    /// Each age break in MTC's rules, one year on either side
    /// (`create_seed_population.py:260-267`).
    #[test]
    fn person_type_age_breaks() {
        // Line 261: under 65 is a non-working adult, 65 and over a senior.
        assert_eq!(ptype(64, 3, 3), 4);
        assert_eq!(ptype(65, 3, 3), 5);
        // Line 264: 20 and over in preschool through grade 12 counts as a
        // university student; 19 is still a driving-age student.
        assert_eq!(ptype(19, 3, 1), 6);
        assert_eq!(ptype(20, 3, 1), 3);
        // Line 266: 15 and under is a non-driving-age student; 16 is not.
        assert_eq!(ptype(15, 4, 1), 7);
        assert_eq!(ptype(16, 3, 1), 6);
        assert_eq!(ptype(16, 3, 3), 4);
        // Line 267: under 6 and not enrolled is too young for school; 6 is
        // not, enrolled or not.
        assert_eq!(ptype(5, 4, 3), 8);
        assert_eq!(ptype(6, 4, 3), 7);
        assert_eq!(ptype(6, 4, 1), 7);
        // A full-time worker of 65 or 20 stays a full-time worker.
        assert_eq!(ptype(65, 1, 3), 1);
        assert_eq!(ptype(20, 1, 1), 1);
    }

    /// The hours and weeks breaks for full-time work, one unit on either
    /// side (`create_seed_population.py:229-231`; `WKW` 1 to 4 is 27 weeks
    /// or more).
    #[test]
    fn full_time_breaks() {
        assert_eq!(pemploy(Some(1), Some(35), Some(27)), 1);
        assert_eq!(pemploy(Some(1), Some(34), Some(27)), 2);
        assert_eq!(pemploy(Some(1), Some(35), Some(26)), 2);
        assert_eq!(pstudent(Some(0)), 3);
        assert_eq!(pstudent(Some(17)), 3);
    }

    #[test]
    fn group_quarters_types() {
        assert_eq!(gq_type(Some(4), Some(15)), GqType::College);
        assert_eq!(gq_type(Some(1), Some(16)), GqType::College);
        assert_eq!(gq_type(Some(1), None), GqType::Military);
        assert_eq!(gq_type(Some(4), None), GqType::OtherNoninstitutional);
        assert_eq!(gq_type(None, Some(12)), GqType::OtherNoninstitutional);
    }
}
