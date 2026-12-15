//! The model steps, in the order ActivitySim runs them.
//!
//! Implemented (`prototype_mtc` names):
//!
//! | Step | Upstream |
//! |---|---|
//! | `initialize_landuse` | `abm/models/initialize.py:116-142` |
//! | `initialize_households` | `abm/models/initialize.py:145-186` |
//! | `compute_accessibility` | `abm/models/accessibility.py:208-302` |
//! | `school_location` | `abm/models/location_choice.py:1292-1338` (in [`crate::location`]) |
//! | `workplace_location` | `abm/models/location_choice.py:1243-1289` (in [`crate::location`]) |
//! | `work_from_home` | `abm/models/work_from_home.py:58-223` (not in `prototype_mtc`; the pack's `options/work_from_home` adds it) |
//! | `auto_ownership_simulate` | `abm/models/auto_ownership.py:33-124` |
//! | `vehicle_type_choice` | `abm/models/vehicle_type_choice.py:591-722` (not in `prototype_mtc`; the pack's `options/vehicles` adds it) |
//! | `free_parking` | `abm/models/free_parking.py:33-145` |
//! | `telecommute_frequency` | `abm/models/telecommute_frequency.py:32-132` (not in `prototype_mtc`; the pack's `options/telecommute_frequency` adds it) |
//! | `cdap_simulate` | `abm/models/cdap.py:51-280` (in [`cdap`]) |
//! | `mandatory_tour_frequency` | `abm/models/mandatory_tour_frequency.py:65-204` |
//! | `mandatory_tour_scheduling` | `abm/models/mandatory_scheduling.py:20-104` |
//! | `school_escorting` | `abm/models/school_escorting.py:450-740` (not in `prototype_mtc`; the pack's `options/school_escorting` adds it) |
//! | `joint_tour_frequency` | `abm/models/joint_tour_frequency.py:35-226` |
//! | `joint_tour_composition` | `abm/models/joint_tour_composition.py:43-165` |
//! | `joint_tour_participation` | `abm/models/joint_tour_participation.py:353-548` |
//! | `joint_tour_scheduling` | `abm/models/joint_tour_scheduling.py:29-167` |
//! | `joint_tour_destination` | `abm/models/joint_tour_destination.py:18-124` (engine in [`crate::destination`]) |
//! | `non_mandatory_tour_frequency` | `abm/models/non_mandatory_tour_frequency.py:184-525` |
//! | `non_mandatory_tour_destination` | `abm/models/non_mandatory_destination.py:17-153` (engine in [`crate::destination`]) |
//! | `non_mandatory_tour_scheduling` | `abm/models/non_mandatory_scheduling.py:19-90` |
//! | `vehicle_allocation` | `abm/models/vehicle_allocation.py:102-291` (not in `prototype_mtc`; the pack's `options/vehicles` adds it) |
//! | `tour_mode_choice_simulate` | `abm/models/tour_mode_choice.py:210-476` (mode choice in [`crate::mode`]) |
//! | `atwork_subtour_frequency` | `abm/models/atwork_subtour_frequency.py:44-174` |
//! | `atwork_subtour_destination` | `abm/models/atwork_subtour_destination.py:18-130` (engine in [`crate::destination`]) |
//! | `atwork_subtour_scheduling` | `abm/models/atwork_subtour_scheduling.py:27-151` |
//! | `atwork_subtour_mode_choice` | `abm/models/atwork_subtour_mode_choice.py:20-154` (mode choice in [`crate::mode`]) |
//! | `trip_purpose` | `abm/models/trip_purpose.py:296-373` |
//! | `trip_destination` | `abm/models/trip_destination.py:1604-1780` |
//! | `trip_purpose_and_destination` | `abm/models/trip_purpose_and_destination.py:61-271` |
//! | `trip_mode_choice` | `abm/models/trip_mode_choice.py:56-344` (mode choice in [`crate::mode`]) |
//! | `stop_frequency` | `abm/models/stop_frequency.py:68-327` (trip creation in [`crate::trips`]) |
//! | `trip_scheduling` | `abm/models/trip_scheduling.py:462-696` (probabilities in [`crate::trips::probabilistic_scheduling`]) |
//! | `write_trip_matrices` | `abm/models/trip_matrices.py:55-456` (matrices in [`crate::trips::matrices`]) |
//!
//! Shared machinery a step builds on:
//!
//! - [`tables`]: the tables ActivitySim creates on first use (land use,
//!   households with sampling, persons, accessibility, person windows) and
//!   the `households_merged` and `persons_merged` joins.
//! - [`expressions`]: `compute_columns`, `assign_columns`,
//!   `annotate_preprocessors`, `annotate_tables`, and `assign_in_place`.
//! - [`simulate`]: `simple_simulate` for multinomial logit models.
//! - [`size_tables`]: destination size terms and the size tables
//!   `add_size_tables` writes in `initialize_households`.
//! - [`school_escort_expressions`]: the preprocessor rows of the school
//!   escorting option that the expression evaluator does not run.
//! - [`vehicle_expressions`]: the spec rows of the vehicles option that the
//!   expression evaluator does not run.

pub mod accessibility;
pub mod atwork_subtour_destination;
pub mod atwork_subtour_frequency;
pub mod atwork_subtour_mode_choice;
pub mod atwork_subtour_scheduling;
pub mod auto_ownership;
pub mod cdap;
pub mod disaggregate_accessibility;
pub mod expressions;
pub mod free_parking;
pub mod initialize;
pub mod initialize_tours;
pub mod joint_tour_composition;
pub mod joint_tour_destination;
pub mod joint_tour_frequency;
pub mod joint_tour_frequency_composition;
pub mod joint_tour_participation;
pub mod joint_tour_scheduling;
pub mod mandatory_scheduling;
pub mod mandatory_tour_frequency;
pub mod non_mandatory_destination;
pub mod non_mandatory_scheduling;
pub mod non_mandatory_tour_frequency;
pub mod output;
pub mod park_and_ride_lot_choice;
pub mod parking_location;
pub mod school_escort_expressions;
pub mod school_escorting;
pub mod simulate;
pub mod size_tables;
pub mod stop_frequency;
pub mod tables;
pub mod telecommute_frequency;
pub mod telecommute_status;
pub mod tour_mode_choice;
pub mod tour_od_choice;
pub mod tour_scheduling_probabilistic;
pub mod transit_pass_ownership;
pub mod transit_pass_subsidy;
pub mod trip_departure_choice;
pub mod trip_destination;
pub mod trip_matrices;
pub mod trip_mode_choice;
pub mod trip_purpose;
pub mod trip_purpose_and_destination;
pub mod trip_scheduling;
pub mod trip_scheduling_choice;
pub mod vehicle_allocation;
pub mod vehicle_expressions;
pub mod vehicle_type_choice;
pub mod work_from_home;

use crate::pipeline::StepFn;

/// The function that runs a step, by its upstream name.
pub fn step_function(name: &str) -> Option<StepFn> {
    Some(match name {
        "initialize_proto_population" => disaggregate_accessibility::initialize_proto_population,
        "compute_disaggregate_accessibility" => {
            disaggregate_accessibility::compute_disaggregate_accessibility
        }
        "add_size_tables" => size_tables::add_size_tables,
        "input_checker" => crate::input_checker::run,
        "summarize" => crate::summarize::step,
        "initialize_landuse" => initialize::initialize_landuse,
        "initialize_households" => initialize::initialize_households,
        "initialize_tours" => initialize_tours::initialize_tours,
        "tour_scheduling_probabilistic" => {
            tour_scheduling_probabilistic::tour_scheduling_probabilistic
        }
        "tour_od_choice" => tour_od_choice::tour_od_choice,
        "compute_accessibility" => accessibility::compute_accessibility,
        "school_location" => crate::location::school_location,
        "workplace_location" => crate::location::workplace_location,
        "work_from_home" => work_from_home::work_from_home,
        "auto_ownership_simulate" => auto_ownership::auto_ownership_simulate,
        "vehicle_type_choice" => vehicle_type_choice::vehicle_type_choice,
        "free_parking" => free_parking::free_parking,
        "park_and_ride_lot_choice" => park_and_ride_lot_choice::park_and_ride_lot_choice,
        "parking_location" => parking_location::parking_location,
        "telecommute_frequency" => telecommute_frequency::telecommute_frequency,
        "telecommute_status" => telecommute_status::telecommute_status,
        "transit_pass_subsidy" => transit_pass_subsidy::transit_pass_subsidy,
        "transit_pass_ownership" => transit_pass_ownership::transit_pass_ownership,
        "cdap_simulate" => cdap::cdap_simulate,
        "mandatory_tour_frequency" => mandatory_tour_frequency::mandatory_tour_frequency,
        "mandatory_tour_scheduling" => mandatory_scheduling::mandatory_tour_scheduling,
        "school_escorting" => school_escorting::school_escorting,
        "joint_tour_frequency" => joint_tour_frequency::joint_tour_frequency,
        "joint_tour_frequency_composition" => {
            joint_tour_frequency_composition::joint_tour_frequency_composition
        }
        "joint_tour_composition" => joint_tour_composition::joint_tour_composition,
        "joint_tour_participation" => joint_tour_participation::joint_tour_participation,
        "joint_tour_scheduling" => joint_tour_scheduling::joint_tour_scheduling,
        "joint_tour_destination" => joint_tour_destination::joint_tour_destination,
        "non_mandatory_tour_frequency" => {
            non_mandatory_tour_frequency::non_mandatory_tour_frequency
        }
        "non_mandatory_tour_destination" => {
            non_mandatory_destination::non_mandatory_tour_destination
        }
        "non_mandatory_tour_scheduling" => non_mandatory_scheduling::non_mandatory_tour_scheduling,
        "vehicle_allocation" => vehicle_allocation::vehicle_allocation,
        "tour_mode_choice_simulate" => tour_mode_choice::tour_mode_choice_simulate,
        "atwork_subtour_frequency" => atwork_subtour_frequency::atwork_subtour_frequency,
        "atwork_subtour_destination" => atwork_subtour_destination::atwork_subtour_destination,
        "atwork_subtour_scheduling" => atwork_subtour_scheduling::atwork_subtour_scheduling,
        "atwork_subtour_mode_choice" => atwork_subtour_mode_choice::atwork_subtour_mode_choice,
        "stop_frequency" => stop_frequency::stop_frequency,
        "trip_purpose" => trip_purpose::trip_purpose,
        "trip_destination" => trip_destination::trip_destination,
        "trip_purpose_and_destination" => {
            trip_purpose_and_destination::trip_purpose_and_destination
        }
        "trip_scheduling" => trip_scheduling::trip_scheduling,
        "trip_scheduling_choice" => trip_scheduling_choice::trip_scheduling_choice,
        "trip_departure_choice" => trip_departure_choice::trip_departure_choice,
        "trip_mode_choice" => trip_mode_choice::trip_mode_choice,
        "track_skim_usage" => output::track_skim_usage,
        "write_data_dictionary" => output::write_data_dictionary,
        "write_tables" => output::write_tables,
        "write_trip_matrices" => trip_matrices::write_trip_matrices,
        _ => return None,
    })
}
