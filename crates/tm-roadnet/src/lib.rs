//! The model's road, walk, and bicycle networks, built from OpenStreetMap.
//!
//! This is new code, not a port: neither ActivitySim nor AequilibraE builds a
//! network with capacities from OpenStreetMap. Its tests are independent
//! (plan, "New pieces"): every zone reaches every other by car, and an
//! attribute coverage report says how much rests on defaults.
//!
//! Use, in order:
//!
//! 1. [`build_network`] turns `tm-data`'s raw OpenStreetMap extract
//!    ([`tm_data::osm::OsmNetworkData`]) into car, walk, and bicycle networks.
//!    Car links get length, free-flow speed, lanes, hourly capacity,
//!    facility class, area type, BPR parameters, geometry, OpenStreetMap way
//!    IDs, and flags saying which values were tagged and which are defaults.
//! 2. [`connect_zones`] adds zone connectors and prepares `tm-net` graphs.
//! 3. [`ZoneModel::free_flow_skims`], [`ZoneModel::car_skims`],
//!    [`ZoneModel::walk_distance`], [`ZoneModel::bike_distance`], and
//!    [`ZoneModel::assign`] give the run loop its skims and assignments.
//! 4. [`report`] gives the coverage report, the link table, and GeoJSON.
//!
//! Every default comes from a published table named in [`sources`] and
//! [`defaults`], from the region's own tagged links ([`speeds`]), or from a
//! judgment of this builder that a notice states; every network carries
//! [`sources::Notice`]s that tell the planner what was assumed. Values with
//! no published source are marked `[VERIFY: ...]`.
//!
//! OpenStreetMap data is under the Open Database License; a network built
//! from it and shared must stay under the ODbL, with the attribution in
//! [`RoadNetwork::osm_attribution`].

pub mod build;
pub mod defaults;
pub mod geom;
pub mod outside;
pub mod report;
pub mod skims;
pub mod sources;
pub mod speeds;
pub mod station_gates;
pub mod tags;
pub mod zones;

pub use build::{
    AkcelikCurve, AreaTypeZone, BoundaryCrossing, BuildOptions, CarLink, CleaningReport, DirAttrs,
    ModeNetwork, PathLink, RoadNetwork, RoadNode, SpeedSource, VolumeDelayCurves, build_network,
};
pub use defaults::{AreaType, FacilityClass, Terrain};
pub use geom::{LonLat, Polygon};
pub use outside::{OutsideRoads, OutsideStretch, road_ids, takes_station};
pub use skims::{
    CarSkims, DistanceSkim, LinkTimes, LinkVolume, PeriodAssignment, PeriodAssignmentInput,
    SkimError, VehicleClass, congested_link_times,
};
pub use sources::{Notice, Severity, Source, SourceId};
pub use speeds::TypicalSpeed;
pub use station_gates::{DirectedStationCrossing, LinkDirection, StationGate, StationMovement};
pub use tags::Mode;
pub use tm_net::Algorithm;
pub use zones::{
    Connector, ConnectorIssue, ConnectorOptions, Reachability, StationInput, ZoneError, ZoneInput,
    ZoneModel, connect_zones, connect_zones_with_station_gates, connect_zones_with_stations,
    connect_zones_with_terminal_stations,
};
