//! Published guideline ranges shown beside the comparisons, each with its
//! document, table, and page. Every numeric value here was read in the source
//! PDF on 2026-11-15, by the author and again by an independent reviewer
//! (text extracted and checked against the rendered page). One entry holds
//! no value of its own: the Caltrans deviation allowances are not printed in
//! the 2024 Guidelines, so they stay a `[VERIFY: ...]` placeholder. None of
//! these documents treats its ranges as a pass or fail test, and they were
//! written for regional models calibrated to local data, not for a borrowed,
//! uncalibrated model; the app quotes them as context, with the documents'
//! own cautions ([`CAUTIONS`], [`TRIP_LENGTH_CAUTIONS`], [`TRANSIT_CAUTIONS`])
//! beside every comparison that shows a value.
//!
//! Sources:
//!
//! - FHWA, *Travel Model Validation and Reasonableness Checking Manual*,
//!   second edition, FHWA-HEP-10-042, Cambridge Systematics, September 24,
//!   2010. <https://rosap.ntl.bts.gov/view/dot/55924/dot_55924_DS1.pdf>
//! - Florida Department of Transportation, *Validation Guidance*, revised
//!   January 2026. The PDF prints only that title and date; FDOT's file name
//!   places it in the Travel Demand Modeling (TDM) Manual.
//!   <https://fdotwww.blob.core.windows.net/sitefinity/docs/default-source/planning/fto/transportation-forecasting-research-hub-documents/fdot-tdmm-documents/travel-demand-modeling-(tdm)-manual_validationguidance.pdf>
//! - FDOT Systems Planning Office, *FSUTMS-Cube Framework Phase II, Model
//!   Calibration and Validation Standards, Final Report*, Cambridge
//!   Systematics, October 2, 2008 (read from the Internet Archive copy; the
//!   original host now serves an unrelated site).
//!   <https://web.archive.org/web/20170225210123id_/http://www.fsutmsonline.net/images/uploads/reports/FR2_FDOT_Model_CalVal_Standards_Final_Report_10.2.08.pdf>
//! - California Transportation Commission, *2024 Regional Transportation
//!   Plan Guidelines for Metropolitan Planning Organizations*, adopted
//!   January 26, 2024.
//!   <https://catc.ca.gov/-/media/ctc-media/documents/programs/transportation-planning/adopted-2024-rtp-guidelines-for-mpos.pdf>

use serde::{Deserialize, Serialize};

/// Where a guideline is printed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub document: String,
    pub publisher: String,
    pub year: u16,
    /// Table or section, printed page, and PDF page.
    pub location: String,
    pub url: String,
}

/// One published range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Guideline {
    /// The measure, for example "Percent root mean square error".
    pub measure: String,
    /// The group it applies to, for example "Volume group 5,000 to 10,000".
    pub applies_to: String,
    /// The range as printed, in words.
    pub range: String,
    /// Upper bound of the range in the measure's unit, where it has one.
    pub upper: Option<f64>,
    /// Lower bound, where it has one (a correlation of at least 0.88).
    pub lower: Option<f64>,
    pub citation: Citation,
}

const FHWA_URL: &str = "https://rosap.ntl.bts.gov/view/dot/55924/dot_55924_DS1.pdf";
const FDOT26_URL: &str = "https://fdotwww.blob.core.windows.net/sitefinity/docs/default-source/planning/fto/transportation-forecasting-research-hub-documents/fdot-tdmm-documents/travel-demand-modeling-(tdm)-manual_validationguidance.pdf";
const FDOT08_URL: &str = "https://web.archive.org/web/20170225210123id_/http://www.fsutmsonline.net/images/uploads/reports/FR2_FDOT_Model_CalVal_Standards_Final_Report_10.2.08.pdf";
const CTC_URL: &str = "https://catc.ca.gov/-/media/ctc-media/documents/programs/transportation-planning/adopted-2024-rtp-guidelines-for-mpos.pdf";

pub fn fhwa_2010(location: &str) -> Citation {
    Citation {
        document: "Travel Model Validation and Reasonableness Checking Manual, second edition (FHWA-HEP-10-042)".into(),
        publisher: "Federal Highway Administration, Travel Model Improvement Program".into(),
        year: 2010,
        location: location.into(),
        url: FHWA_URL.into(),
    }
}

pub fn fdot_2026(location: &str) -> Citation {
    Citation {
        document: "Validation Guidance, revised January 2026 (FDOT file \"Travel Demand Modeling (TDM) Manual, Validation Guidance\")"
            .into(),
        publisher: "Florida Department of Transportation".into(),
        year: 2026,
        location: location.into(),
        url: FDOT26_URL.into(),
    }
}

pub fn fdot_2008(location: &str) -> Citation {
    Citation {
        document: "FSUTMS-Cube Framework Phase II, Model Calibration and Validation Standards, Final Report".into(),
        publisher: "Florida Department of Transportation, Systems Planning Office".into(),
        year: 2008,
        location: location.into(),
        url: FDOT08_URL.into(),
    }
}

pub fn ctc_2024(location: &str) -> Citation {
    Citation {
        document:
            "2024 Regional Transportation Plan Guidelines for Metropolitan Planning Organizations"
                .into(),
        publisher: "California Transportation Commission".into(),
        year: 2024,
        location: location.into(),
        url: CTC_URL.into(),
    }
}

fn g(
    measure: &str,
    applies: &str,
    range: &str,
    upper: Option<f64>,
    lower: Option<f64>,
    c: Citation,
) -> Guideline {
    Guideline {
        measure: measure.into(),
        applies_to: applies.into(),
        range: range.into(),
        upper,
        lower,
        citation: c,
    }
}

/// Volume groups for percent RMSE, from FDOT 2026 Table 6. The table does
/// not say which group a shared endpoint (5,000, 10,000, ...) belongs to;
/// this app puts it in the higher group. `None` as the upper bound means no
/// upper bound.
pub const VOLUME_GROUPS: [(f64, Option<f64>); 6] = [
    (0.0, Some(5_000.0)),
    (5_000.0, Some(10_000.0)),
    (10_000.0, Some(15_000.0)),
    (15_000.0, Some(20_000.0)),
    (20_000.0, Some(50_000.0)),
    (50_000.0, None),
];

/// FDOT 2026 Table 6 percent RMSE guideline for each of [`VOLUME_GROUPS`].
const RMSE_2026: [f64; 6] = [100.0, 45.0, 35.0, 30.0, 25.0, 20.0];

/// Label of a volume group, for example "5,000 to 10,000".
pub fn volume_group_label(i: usize) -> String {
    let (lo, hi) = VOLUME_GROUPS[i];
    match hi {
        Some(h) => format!(
            "{} to {}",
            crate::report::thousands(lo),
            crate::report::thousands(h)
        ),
        None => format!("{} or more", crate::report::thousands(lo)),
    }
}

/// The volume group of a count.
pub fn volume_group(count: f64) -> usize {
    VOLUME_GROUPS
        .iter()
        .rposition(|(lo, _)| count >= *lo)
        .unwrap_or(0)
}

/// Percent RMSE guidelines for one volume group: FDOT 2026 Table 6 and the
/// FDOT 2008 acceptable and preferable values where its groups line up.
pub fn rmse_for_group(i: usize) -> Vec<Guideline> {
    let label = format!("Daily count {} vehicles", volume_group_label(i));
    let mut v = vec![g(
        "Percent root mean square error",
        &label,
        &format!("{:.0} percent", RMSE_2026[i]),
        Some(RMSE_2026[i]),
        None,
        fdot_2026(
            "Table 6, Guidelines for Percentage RMSE by Volume Group, printed p. 23 (PDF p. 24)",
        ),
    )];
    // FDOT 2008 Table 2.11 groups: <5,000; 5,000-9,999; 10,000-14,999;
    // 15,000-19,999; then 20,000-29,999 and 30,000-49,999 (both inside the
    // 2026 group 20,000-50,000), 50,000-59,999 and 60,000+.
    let old: &[(&str, f64, f64)] = match i {
        0 => &[("less than 5,000", 100.0, 45.0)],
        1 => &[("5,000 to 9,999", 45.0, 35.0)],
        2 => &[("10,000 to 14,999", 35.0, 27.0)],
        3 => &[("15,000 to 19,999", 30.0, 25.0)],
        4 => &[
            ("20,000 to 29,999", 27.0, 15.0),
            ("30,000 to 49,999", 25.0, 15.0),
        ],
        _ => &[
            ("50,000 to 59,999", 20.0, 10.0),
            ("60,000 or more", 19.0, 10.0),
        ],
    };
    for (grp, acc, pref) in old {
        v.push(g(
            "Percent root mean square error",
            &format!("Daily count {grp} vehicles"),
            &format!("{acc:.0} percent acceptable, {pref:.0} percent preferable"),
            Some(*acc),
            None,
            fdot_2008("Table 2.11, Root Mean Square Error (RMSE), printed p. 2-21 (PDF p. 41)"),
        ));
    }
    v
}

/// Guidelines for all counted links together.
pub fn all_links() -> Vec<Guideline> {
    vec![
        g(
            "Percent root mean square error",
            "All counted links",
            "40 percent",
            Some(40.0),
            None,
            fdot_2026("Table 6, printed p. 23 (PDF p. 24)"),
        ),
        g(
            "Percent root mean square error",
            "All counted links",
            "below 40 percent (\"encouraged\", not required)",
            Some(40.0),
            None,
            ctc_2024(
                "Section 3.3, Recommended Static Validation Thresholds, printed p. 55 (PDF p. 61)",
            ),
        ),
        g(
            "Correlation coefficient between model volumes and counts",
            "All counted links",
            "at least 0.88 (\"encouraged\", not required)",
            None,
            Some(0.88),
            ctc_2024(
                "Section 3.3, Recommended Static Validation Thresholds, printed p. 55 (PDF p. 61)",
            ),
        ),
        g(
            "Percent difference in vehicle miles traveled on counted links",
            "All counted links",
            "2 percent",
            Some(2.0),
            None,
            fdot_2026(
                "Table 4, Guidelines for Percentage Difference Between Modeled and Observed VMT by Functional Class, printed p. 23 (PDF p. 24)",
            ),
        ),
        g(
            "Percent of links with volume-to-count ratios within the Caltrans deviation allowance",
            "All counted links",
            "at least 75 percent; not computed here because the allowance values are not printed in the 2024 \
             Guidelines [VERIFY: Caltrans deviation allowance values, 2010 RTP Guidelines]",
            None,
            Some(75.0),
            ctc_2024(
                "Section 3.3, Recommended Static Validation Thresholds, printed p. 55 (PDF p. 61)",
            ),
        ),
    ]
}

/// Functional class groups for the VMT comparison, by HPMS functional
/// system (Item 1): 1 and 2 freeways and expressways; 3 other principal
/// arterials; 4 minor arterials; 5 and 6 collectors; 7 local.
pub fn fclass_group(f_system: u8) -> (&'static str, &'static str) {
    match f_system {
        1 | 2 => (
            "freeway",
            "Freeways and expressways (HPMS functional system 1 and 2)",
        ),
        3 => ("principal_arterial", "Other principal arterials (HPMS 3)"),
        4 => ("minor_arterial", "Minor arterials (HPMS 4)"),
        5 | 6 => ("collector", "Major and minor collectors (HPMS 5 and 6)"),
        _ => ("local", "Local roads (HPMS 7)"),
    }
}

/// VMT difference guidelines for a functional class group key.
pub fn vmt_for_class(key: &str) -> Vec<Guideline> {
    let (applies, now, fhwa90, fl08acc, fl08pref) = match key {
        "freeway" => ("Freeways and expressways", 7.0, 7.0, 7.0, 6.0),
        "principal_arterial" => ("Principal arterials", 10.0, 10.0, 15.0, 10.0),
        "minor_arterial" => ("Minor arterials", 15.0, 15.0, 15.0, 10.0),
        "collector" => ("Collectors", 20.0, 20.0, 25.0, 20.0),
        _ => return Vec::new(),
    };
    vec![
        g(
            "Percent difference in vehicle miles traveled, model against counts",
            applies,
            &format!("plus or minus {now:.0} percent"),
            Some(now),
            None,
            fdot_2026("Table 4, printed p. 23 (PDF p. 24)"),
        ),
        g(
            "Percent difference in vehicle miles traveled, model against counts",
            applies,
            &format!(
                "examples printed: FHWA 1990 plus or minus {fhwa90:.0} percent; Florida acceptable {fl08acc:.0}, \
                 preferable {fl08pref:.0} percent"
            ),
            Some(fhwa90),
            None,
            fhwa_2010(
                "Table 9.2, Example VMT Guidelines by Functional Class and Area Type, printed p. 9-19 (PDF p. 205)",
            ),
        ),
    ]
}

/// Trip length guidelines (FHWA 2010 Section 6.2.4).
pub fn trip_length() -> Vec<Guideline> {
    vec![
        g(
            "Average trip length, model against observed",
            "Each trip purpose (here, home to work)",
            "generally within 5 percent",
            Some(5.0),
            None,
            fhwa_2010("Section 6.2.4, printed p. 6-15 (PDF p. 137)"),
        ),
        g(
            "Coincidence ratio of trip length distributions",
            "Each trip purpose (here, home to work)",
            "preferably at least 70 percent (0.70)",
            None,
            Some(0.70),
            fhwa_2010(
                "Section 6.2.4, printed p. 6-15 (PDF p. 137); formula in Section 6.2.2, printed p. 6-10 (PDF p. 132), \
                 with an example in Figure 6.4, printed p. 6-11",
            ),
        ),
    ]
}

/// The trip length guidelines as short cell text, in FHWA's own qualifiers.
pub const MEAN_LENGTH_CELL: &str = "generally within 5 percent (FHWA 2010, Section 6.2.4)";
pub const COINCIDENCE_CELL: &str = "preferably at least 0.70 (FHWA 2010, Section 6.2.4)";

/// The FHWA manual's statements that no numeric guideline exists.
pub fn no_numeric(measure: &str, location: &str, quote: &str) -> Guideline {
    g(measure, "All", quote, None, None, fhwa_2010(location))
}

pub fn vehicle_availability() -> Vec<Guideline> {
    vec![no_numeric(
        "Vehicle availability, model against Census data",
        "Section 4.1.4, printed p. 4-9 (PDF p. 83)",
        "No numeric range: \"There are no specific criteria guidelines\" (FHWA 2010).",
    )]
}

pub fn mode_share() -> Vec<Guideline> {
    vec![no_numeric(
        "Mode shares, model against observed",
        "Section 7.1.4, printed p. 7-9 (PDF p. 153)",
        "No numeric range: \"There are no applicable criteria guidelines for checks of mode choice\" (FHWA 2010).",
    )]
}

pub fn transit() -> Vec<Guideline> {
    vec![g(
        "Transit boardings, model against counts",
        "By transit mode",
        "within plus or minus 10 percent (\"encouraged\", not required); written for assigned boardings, which \
         this model does not yet produce",
        Some(10.0),
        None,
        ctc_2024(
            "Section 3.3, Recommended Transit Assignment Validation Thresholds, printed p. 55 (PDF p. 61)",
        ),
    )]
}

/// The caution every comparison with a guideline value carries.
pub const CALIBRATED_CAUTION: &str = "These ranges were written for regional models calibrated to local counts and \
     surveys. This model's coefficients are borrowed from the San Francisco Bay Area and have not been adjusted, so \
     the ranges show where a calibrated model would be expected to land. They are context for reading the gap, not a standard this model is held to.";

/// Words from the sources on how to read every range, shown with the
/// traffic comparison.
pub const CAUTIONS: [&str; 3] = [
    "FHWA (2010, printed p. 9-18): \"The guidelines in this section should not be construed as standards; matching \
     or exceeding the guidelines is not sufficient to determine the validity of a model.\"",
    "FDOT (2026, printed p. 4): the thresholds \"should be considered targets to help planners gauge the accuracy of \
     model results.\"",
    CALIBRATED_CAUTION,
];

/// Shown with every comparison that quotes the FHWA trip length guidelines
/// (commute travel time and commute distance).
pub const TRIP_LENGTH_CAUTIONS: [&str; 3] = [
    "FHWA (2010, Section 6.2.4, printed p. 6-15): \"the figures presented in this chapter are guidelines and are \
     not to be interpreted as absolute standards. Meeting every guideline does not ensure a validated model, nor \
     does missing a guideline imply that the model is not validated.\"",
    "FHWA wrote the two trip length guidelines for modeled trip lengths against a household travel survey, one trip \
     purpose at a time. Here they sit beside a different pair of measures, named in the notes above, so read them as \
     context only.",
    CALIBRATED_CAUTION,
];

/// Shown with the transit comparison.
pub const TRANSIT_CAUTIONS: [&str; 2] = [
    "California Transportation Commission (2024, Section 3.3, printed p. 55): \"MPOs are encouraged to meet the \
     recommended static validation and transit assignment validation thresholds listed below. Where a model does \
     not meet the thresholds, the MPO is encouraged to clearly document impediments.\"",
    CALIBRATED_CAUTION,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_groups_put_endpoints_in_the_higher_group() {
        assert_eq!(volume_group(0.0), 0);
        assert_eq!(volume_group(4_999.0), 0);
        assert_eq!(volume_group(5_000.0), 1);
        assert_eq!(volume_group(19_999.9), 3);
        assert_eq!(volume_group(20_000.0), 4);
        assert_eq!(volume_group(49_999.0), 4);
        assert_eq!(volume_group(50_000.0), 5);
        assert_eq!(volume_group(1e9), 5);
        assert_eq!(volume_group_label(1), "5,000 to 10,000");
        assert_eq!(volume_group_label(5), "50,000 or more");
    }

    /// A transcription lock, not a reading of the documents: the expected
    /// values below are the ones two readers saw in the PDFs on 2026-11-15
    /// (the review's page images are the evidence). It fails when any value,
    /// table number, or page in this file is edited without editing this
    /// list too.
    #[test]
    fn every_guideline_value_and_page_is_the_one_read_on_2026_11_15() {
        // FDOT 2026 Table 6 and FDOT 2008 Table 2.11 (acceptable, preferable).
        let want_2026 = [100.0, 45.0, 35.0, 30.0, 25.0, 20.0];
        let want_2008: [&[(f64, &str)]; 6] = [
            &[(100.0, "100 percent acceptable, 45 percent preferable")],
            &[(45.0, "45 percent acceptable, 35 percent preferable")],
            &[(35.0, "35 percent acceptable, 27 percent preferable")],
            &[(30.0, "30 percent acceptable, 25 percent preferable")],
            &[
                (27.0, "27 percent acceptable, 15 percent preferable"),
                (25.0, "25 percent acceptable, 15 percent preferable"),
            ],
            &[
                (20.0, "20 percent acceptable, 10 percent preferable"),
                (19.0, "19 percent acceptable, 10 percent preferable"),
            ],
        ];
        for (i, w) in want_2026.iter().enumerate() {
            let gs = rmse_for_group(i);
            assert_eq!(gs[0].upper, Some(*w));
            assert_eq!(gs[0].citation.year, 2026);
            assert!(gs[0].citation.location.contains("Table 6"));
            assert!(
                gs[0]
                    .citation
                    .location
                    .contains("printed p. 23 (PDF p. 24)")
            );
            assert_eq!(gs.len(), 1 + want_2008[i].len());
            for (g, (acc, words)) in gs[1..].iter().zip(want_2008[i]) {
                assert_eq!(g.citation.year, 2008);
                assert_eq!(g.upper, Some(*acc));
                assert_eq!(g.range, *words);
                assert!(g.citation.location.contains("Table 2.11"));
                assert!(g.citation.location.contains("printed p. 2-21 (PDF p. 41)"));
            }
        }
        // All links: FDOT 40 and 2; CTC below 40, at least 0.88, at least 75.
        let all = all_links();
        let nums: Vec<(Option<f64>, Option<f64>, u16)> = all
            .iter()
            .map(|g| (g.upper, g.lower, g.citation.year))
            .collect();
        assert_eq!(
            nums,
            vec![
                (Some(40.0), None, 2026),
                (Some(40.0), None, 2024),
                (None, Some(0.88), 2024),
                (Some(2.0), None, 2026),
                (None, Some(75.0), 2024),
            ]
        );
        for g in all.iter().filter(|g| g.citation.year == 2024) {
            assert!(g.citation.location.contains("Section 3.3"));
            assert!(g.citation.location.contains("printed p. 55 (PDF p. 61)"));
        }
        assert!(all[1].range.contains("\"encouraged\", not required"));
        assert!(
            all[4]
                .range
                .contains("[VERIFY: Caltrans deviation allowance values")
        );
        // VMT by class: FDOT 2026 Table 4, then FHWA 2010 Table 9.2 (FHWA
        // 1990; Florida acceptable and preferable).
        for (key, now, words) in [
            (
                "freeway",
                7.0,
                "FHWA 1990 plus or minus 7 percent; Florida acceptable 7, preferable 6 percent",
            ),
            (
                "principal_arterial",
                10.0,
                "FHWA 1990 plus or minus 10 percent; Florida acceptable 15, preferable 10 percent",
            ),
            (
                "minor_arterial",
                15.0,
                "FHWA 1990 plus or minus 15 percent; Florida acceptable 15, preferable 10 percent",
            ),
            (
                "collector",
                20.0,
                "FHWA 1990 plus or minus 20 percent; Florida acceptable 25, preferable 20 percent",
            ),
        ] {
            let v = vmt_for_class(key);
            assert_eq!(v[0].upper, Some(now), "{key}");
            assert!(v[0].citation.location.contains("Table 4"));
            assert_eq!(v[1].upper, Some(now), "{key}: FHWA 1990 equals FDOT 2026");
            assert!(v[1].range.ends_with(words), "{key}: {}", v[1].range);
            assert!(v[1].citation.location.contains("Table 9.2"));
            assert!(
                v[1].citation
                    .location
                    .contains("printed p. 9-19 (PDF p. 205)")
            );
        }
        assert!(vmt_for_class("local").is_empty());
        // Trip length: FHWA 2010 Section 6.2.4, with the formula's real place.
        let tl = trip_length();
        assert_eq!((tl[0].upper, tl[1].lower), (Some(5.0), Some(0.70)));
        assert!(tl[0].range.starts_with("generally"));
        assert!(tl[1].range.starts_with("preferably"));
        assert!(
            tl[1]
                .citation
                .location
                .contains("printed p. 6-15 (PDF p. 137)")
        );
        assert!(
            tl[1]
                .citation
                .location
                .contains("Section 6.2.2, printed p. 6-10 (PDF p. 132)")
        );
        assert!(
            !tl[1].citation.location.contains("Section 6.4"),
            "the manual has no Section 6.4"
        );
        // Transit: CTC plus or minus 10 percent by transit mode.
        let tr = transit();
        assert_eq!(tr[0].upper, Some(10.0));
        assert!(
            tr[0]
                .citation
                .location
                .contains("printed p. 55 (PDF p. 61)")
        );
        // No numeric range for vehicle availability or mode share.
        assert!(
            vehicle_availability()[0]
                .citation
                .location
                .contains("printed p. 4-9 (PDF p. 83)")
        );
        assert!(
            mode_share()[0]
                .citation
                .location
                .contains("printed p. 7-9 (PDF p. 153)")
        );
        assert_eq!(vehicle_availability()[0].upper, None);
        // The FDOT title is the one the PDF prints.
        assert!(
            fdot_2026("x")
                .document
                .starts_with("Validation Guidance, revised January 2026")
        );
        assert_eq!(
            fdot_2026("x").publisher,
            "Florida Department of Transportation"
        );
        assert_eq!(fclass_group(2).0, "freeway");
        assert_eq!(fclass_group(6).0, "collector");
    }

    #[test]
    fn every_caution_set_ends_with_the_calibrated_model_caution() {
        assert_eq!(CAUTIONS[2], CALIBRATED_CAUTION);
        assert_eq!(TRIP_LENGTH_CAUTIONS[2], CALIBRATED_CAUTION);
        assert_eq!(TRANSIT_CAUTIONS[1], CALIBRATED_CAUTION);
        assert!(TRIP_LENGTH_CAUTIONS[0].contains("not to be interpreted as absolute standards"));
        assert!(TRANSIT_CAUTIONS[0].contains("encouraged"));
        for c in CAUTIONS
            .iter()
            .chain(&TRIP_LENGTH_CAUTIONS)
            .chain(&TRANSIT_CAUTIONS)
        {
            assert!(!c.contains('\u{2014}'), "no em dashes: {c}");
        }
    }
}
