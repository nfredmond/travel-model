//! What no public source this app reads observes, as structured text for
//! the app to show beside the comparisons. The plan (section "Coefficients:
//! borrow one model whole, label it, and show the gap") requires this list.

use serde::{Deserialize, Serialize};

/// One thing the reality check cannot check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnobservedItem {
    pub key: String,
    pub topic: String,
    /// What is not observed.
    pub gap: String,
    /// What the model does there instead.
    pub model_does: String,
    /// What the planner can do.
    pub planner_can: String,
}

fn item(key: &str, topic: &str, gap: &str, model_does: &str, planner_can: &str) -> UnobservedItem {
    UnobservedItem {
        key: key.into(),
        topic: topic.into(),
        gap: gap.into(),
        model_does: model_does.into(),
        planner_can: planner_can.into(),
    }
}

/// The list, in the order the app shows it.
pub fn unobserved() -> Vec<UnobservedItem> {
    vec![
        item(
            "nonwork_destinations",
            "Where people go for anything other than work",
            "No public source this app reads observes where residents go to shop, eat, visit, run errands, or take \
             children to school or activities. LODES and the ACS cover work trips only.",
            "Non-work destinations come from MTC Travel Model One's destination choice models, estimated on a San \
             Francisco Bay Area household travel survey [VERIFY: survey year; the model pack manifest still marks \
             it unverified], applied to this region's jobs and households.",
            "Treat non-work trip lengths and destinations as borrowed. A local household travel survey or \
             origin-destination data purchased from a vendor would be needed to check them.",
        ),
        item(
            "nonwork_modes",
            "How people travel for anything other than work",
            "No public source this app reads observes mode shares for shopping, school, social, or other non-work \
             trips in the region. The ACS asks about the trip to work only.",
            "Non-work modes come from the donor model's tour and trip mode choice models, unadjusted.",
            "Read non-work walk, bicycle, and transit shares as Bay Area behavior applied here.",
        ),
        item(
            "trip_rates",
            "How many trips people make",
            "No public source this app reads counts tours or trips per person per day for the region.",
            "Daily activity patterns and tour frequencies come from the donor model.",
            "Compare total vehicle miles with the counted roads (traffic comparison) as the only indirect check.",
        ),
        item(
            "time_of_day",
            "When people travel",
            "No public source this app reads observes departure times for the region's trips. ACS reports the time \
             workers leave home, which this version of the reality check does not compare.",
            "Departure times come from the donor model's scheduling models.",
            "Treat peak-period volumes and congestion as borrowed timing.",
        ),
        item(
            "work_from_home",
            "Working from home",
            "The ACS reports the share of workers who usually work from home (shown in the commute mode \
             comparison), but no public source this app reads says how often they still travel to a workplace.",
            "Each run's work-from-home step keeps the ACS share of workers at home for the whole model day, and \
             MWCOG's borrowed coefficients decide which workers; hybrid workers who commute on some days and not \
             others are not modeled.",
            "Treat the model's work tours as full-day commuters; where hybrid work is common, expect commute trips on \
             a given day to differ from both the model and the ACS's usual pattern.",
        ),
        item(
            "external_trucks_visitors",
            "Trucks, visitors, and through traffic",
            "Traffic counts include them, but no public source this app reads separates them by origin and \
             destination.",
            "The model has residents' travel only, so its volumes run low on every counted road until the external \
             and truck step exists.",
            "Read the traffic comparison with the truck share of counts and the LODES in-commuting share beside it.",
        ),
        item(
            "local_roads",
            "Traffic on local streets",
            "HPMS carries no traffic counts on local roads, and most rural minor collectors have none.",
            "Local streets carry assigned traffic in the model, with zone connectors standing in for driveways.",
            "Use local counts if the agency has them.",
        ),
        item(
            "transit_routes",
            "Transit boardings by route and stop",
            "NTD reports boardings by agency and mode, not by route or stop, and not transfers.",
            "The model reports linked transit trips; boardings by route are deferred (plan, \"Deferred\").",
            "Compare totals only, and use the agency's own route counts if available.",
        ),
        item(
            "parking_speeds",
            "Parking cost and observed speeds",
            "No public nationwide source gives parking cost or observed speeds by road (plan, \"Data\").",
            "Parking cost is zero, and free-flow speeds come from posted limits or FHWA default tables.",
            "Enter local parking costs where they matter; compare model times with local speed studies.",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_has_the_plan_items_and_plain_text() {
        let v = unobserved();
        let keys: Vec<&str> = v.iter().map(|i| i.key.as_str()).collect();
        assert!(keys.contains(&"nonwork_destinations"));
        assert!(keys.contains(&"nonwork_modes"));
        let mut seen = std::collections::BTreeSet::new();
        for i in &v {
            assert!(seen.insert(&i.key), "duplicate {}", i.key);
            for t in [&i.topic, &i.gap, &i.model_does, &i.planner_can] {
                assert!(!t.contains('\u{2014}'), "no em dashes: {t}");
                assert!(!t.is_empty());
            }
        }
    }
}
