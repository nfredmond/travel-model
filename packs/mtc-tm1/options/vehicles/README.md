# Vehicles option

This folder adds ActivitySim's vehicle type choice and vehicle allocation models to the MTC Travel Model One pack. It is off by default. A run turns it on by searching this folder after its own override folder and before `configs/`, as `activitysim run -c <run overrides> -c options/vehicles -c configs` does.

The option adds two steps:

- `vehicle_type_choice`, after `auto_ownership_simulate`: each vehicle a household owns gets a body type (car, van, SUV, pickup, motorcycle), an age (1 to 20 years), and a fuel type (gas, diesel, hybrid, plug-in hybrid, battery electric). Vehicles are chosen one at a time within a household, so a second vehicle depends on the first.
- `vehicle_allocation`, after `non_mandatory_tour_scheduling`: for each tour, which of the household's vehicles, or a vehicle from outside the household, would be used by one person, by two, and by three or more (`vehicle_occup_1`, `vehicle_occup_2`, `vehicle_occup_3.5`).

Tour mode choice then prices driving with the allocated vehicle's operating cost instead of one regional cost per mile, and writes the vehicle each tour's chosen mode uses (`selected_vehicle`). At-work subtours and trips use their tour's vehicle. A tour on foot, by bike, by walk-access transit, or by taxi or ride hailing has no vehicle.

## Source and license

All files come from ActivitySim v1.6.0, commit `8ca6741c83e44e70fbfe718cb91066dece989805`: `examples/prototype_mtc_extended/configs` for the vehicle models, and `examples/prototype_mtc/configs` for the mode choice files the option edits. ActivitySim's examples are under the BSD 3-Clause License, copyright Zephyr Foundation; the text is in `LICENSE.txt`. `pack.json` lists each file with its upstream path and what changed, and `crates/tm-abm/tests/pack_integrity.rs` checks every file against the pinned commit.

| File | From | Change |
|---|---|---|
| `settings.yaml` | written for the option | `prototype_mtc`'s model list with the two steps where `prototype_mtc_extended` runs them. `inherit_settings: True` takes every other setting from the pack. |
| `vehicle_type_choice.yaml`, `vehicle_type_choice_op4.csv`, `vehicle_type_choice_op4_coefficients.csv`, `vehicle_type_choice_annotate_choosers_preprocessor.csv`, `vehicle_type_data.csv` | `prototype_mtc_extended` | none |
| `vehicle_allocation.yaml`, `vehicle_allocation.csv`, `vehicle_allocation_coefficients.csv`, `vehicle_allocation_annotate_choosers_preprocessor.csv` | `prototype_mtc_extended` | none |
| `tour_mode_choice.yaml`, `trip_mode_choice.yaml`, `annotate_tours_tour_mode_choice.csv` | `prototype_mtc_extended` | none. The two settings files are `prototype_mtc`'s with `vehicles` added to the preprocessor tables and, for tours, the setting that writes `selected_vehicle`. |
| `tour_mode_choice.csv` | `prototype_mtc` | The 11 rows that multiply a distance by `costPerMile` replaced by `prototype_mtc_extended`'s rows of the same label, which use the allocated vehicle's cost. |
| `trip_mode_choice.csv` | `prototype_mtc` | The 16 rows that multiply a distance by `costPerMile` replaced the same way. |
| `tour_mode_choice_annotate_choosers_preprocessor.csv` | `prototype_mtc` | `prototype_mtc_extended`'s 11 operating cost rows inserted after line 17. |
| `trip_mode_choice_annotate_trips_preprocessor.csv` | `prototype_mtc` | `prototype_mtc_extended`'s 3 rows for the tour's vehicle and its cost inserted after line 23. |
| `with_work_from_home/settings.yaml` | written for the option | The model list with `work_from_home` too. Searched first when both options are on. |

`prototype_mtc_extended` changes its mode choice files in other ways too (school escorting rows, transit scale factor written as 100). Those belong to models this option does not add and are left out.

## The vehicle type data

`vehicle_type_data.csv` has one row for each body type, fuel type, and model year from 1998 to 2017 (500 rows), with the number of makes and models on sale, fuel economy (MPG, or MPG equivalent for electric vehicles), electric range, new price in 2017 dollars, operating cost in cents per mile, and CO2 grams per mile. According to ActivitySim's documentation (`docs/dev-guide/components/vehicle_type_choice.md`), makes, models, MPG, and range come from the U.S. EPA; prices from the National Household Travel Survey; and the operating cost is fuel at $3.00 a gallon plus maintenance from AAA's 2017 "Your Driving Costs." The file ships with ActivitySim under the BSD 3-Clause License, so it can be shipped here with that notice.

`FLEET_YEAR: 2017` turns model years into ages. The modeled fleet is a 2017 fleet: no vehicle is newer than model year 2017, and electric ranges and prices are those of 2017. A later fleet year needs a newer data file, because ages that the file lacks drop out of the choice.

## Settings a region should change

`vehicle_type_choice.yaml` carries three Bay Area constants. A run for another region sets them in an override `vehicle_type_choice.yaml` with `inherit_settings: True`:

| Constant | Bay Area value | Meaning | Source for a region |
|---|---|---|---|
| `CBSA` | `SFO` | Turns on one region's constants (SFO, SAN, ATL, SEA, DET, MSP, DCA, OREG, OHIO). Any other value turns them all off. | The region's metropolitan area, if listed. |
| `MSA_POP` | 3,320,000 | Below 1 million, small-area terms apply. | Census population estimates for the metropolitan or micropolitan area. |
| `CHARGERS_PER_CAP` | 0.000721205 | Public charging availability for electric vehicles. | Public charging ports from the Alternative Fuels Data Center station locator, divided by population: [VERIFY: count ports or stations, and over what area]. |

## What the results mean

The coefficients ship with `prototype_mtc_extended`; upstream does not say which survey they were estimated from ([VERIFY: survey, regions, and year]). They are uncalibrated for any region this pack runs. The purchase price is segmented by household income at 25, 50, 100, and 150 thousand dollars, while the pack's incomes are in year-2000 dollars ([VERIFY: dollar year of those breaks]). Vehicles from outside the household are priced at `prototype_mtc`'s 18.29 cents per mile, while household vehicles carry the data file's 2017 costs.

Vehicle allocation does not keep two tours of one household from using the same vehicle at the same time.

## Engine notes

Several rows of the vehicle files use pandas string and group operations that the engine's expression evaluator does not have. The engine computes those rows natively (`crates/tm-abm/src/steps/vehicle_expressions.rs`) and recognizes them by their exact text, so an edited row is refused by name rather than guessed at. Every step matches ActivitySim 1.6.0 exactly at seeds 0 and 1, alone, with the work-from-home option, and with explicit error terms (`crates/tm-abm/tests/vehicles_parity.rs`).

The option cannot be combined with `options/telecommute_frequency` yet: both change the model list, and no combined folder holds both changes, so the engine refuses the pair.
