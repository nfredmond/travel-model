# Travel model app design and acceptance criteria

## Development update, December 23, 2026

The [roadmap](roadmap.md) sets the order of work after the first Windows preview. Review the [capability matrix](capabilities.md) before treating a library method as a regional feature. The [0.2.0 development milestone](milestone.md) protects original study records, separates target fit from evaluation and tests local weekday evidence before project editing. The numerical requirements below remain in force.

This document preserves the design proposed November 14, 2026, including its original scope, research and numerical criteria. Later dated additions identify new acceptance criteria. See the [decision log](decisions.md), [coverage notes](research-notes.md), [comparison ledger](parity-ledger.md) and [original Windows preview checks](handoff.md).

## Implementation update, December 12, 2026

The Windows app runs the regional model from county selection through a results map. Its Rust engine combines demand and traffic assignment, with an option to resume after interruption. The public-data pipeline and regional estimates require their own checks. Agreement with ActivitySim or AequilibraE applies only to specified calculations and inputs.

The regional model uses one zone system and borrowed coefficients. It reports uncalibrated results even after an optional adjustment to local targets. Engine options extend beyond the controls on the Run screen. The original schedule, cost estimates, component counts and open decisions below describe the proposal.

## Bottom line

One Rust program can do this, built in five gated stages. The engine ports two things and proves each against its source: AequilibraE 1.7.2's road kernels on Sioux Falls, and ActivitySim 1.6.0's `prototype_mtc` model chain on its 25-zone example. The rest of what the app needs is new code with its own tests, because neither tool supplies it: population synthesis, a network built from OpenStreetMap, transit skims, external travel, the feedback loop, and the data fetchers.

Both hard questions have answers.

1. **Expressions.** A native Rust parser and evaluator runs ActivitySim's spec files as written. A census of the example found 2,906 expressions that use a bounded vocabulary.
2. **Coefficients.** The app borrows one complete public model (MTC Travel Model One, as shipped in `prototype_mtc`) and runs it whole. Every result carries an "uncalibrated" label, and a reality-check panel shows how the outputs compare with local public data.

## What I checked first

- **Versions.** ActivitySim v1.6.0 (released 2026-09-17, commit `8ca6741c`) and AequilibraE v1.7.2 (released 2026-10-20, commit `2fe35377`) are still the latest releases. Both match the attached plans.
- **This machine.** Rust and the Microsoft C++ build tools are not installed. WebView2, Node 24, pnpm, uv, and Python 3.13 are. Installing the Rust toolchain is step zero and needs one administrator prompt.
- **Sources.** I read both repositories at the pinned tags and ran six research reads: each repository, other open source tools, public data, coefficient transfer, and the app stack. I spot-checked the endpoints and source lines this plan relies on.

## The two hard questions

### Expressions: a native evaluator, sized by a census

ActivitySim's utility specs are Python expressions in CSV files. The census of `prototype_mtc/configs` counted 67 expression files and 2,906 expressions.

- 1,319 expressions go through pandas `eval`. They contain no function calls, only columns, literals, arithmetic, comparisons, and `&`, `|`, `~`.
- 1,587 go through Python `eval`. They use five NumPy functions, about 20 pandas methods, about 15 helpers that ActivitySim injects (`reindex`, `setting`, `other_than`, skim wrappers, timetable calls), and a short hard tail: 8 lambdas, 19 dict comprehensions, 2 merges.

The engine parses this subset into a typed tree and evaluates it over columns. It follows NumPy 2 type promotion, because skims are 32-bit floats and coefficients are rounded to 32-bit before use. An expression the evaluator cannot run stops the build with the file and row. It never runs a different equation in its place. The census script becomes a gate: every expression in a bundled model must parse and evaluate.

I rejected translating specs to Rust ahead of time with Python tooling. That creates a second source of truth, and it blocks loading another donor model later.

### Coefficients: borrow one model whole, label it, and show the gap

No complete public coefficient set exists for a small or rural region. The evidence supports borrowing with care.

- FHWA's *Guide for Travel Model Transfer* (2014) says to transfer whole model components, and that updating constants with local aggregate data beats no updating. Activity generation, scheduling, and auto ownership transfer better than mode and location choice.
- SEMCOG started from the MTC model and MWCOG started from SEMCOG. Borrowing is how ActivitySim agencies begin.
- `prototype_mtc` is BSD-3-Clause, documented, and has regression data in the repository.

The plan has three levels.

1. **Borrowed, uncalibrated (the default).** The MTC set runs unchanged except for inputs that cannot apply elsewhere. Bay Area county constants are switched off by giving zones a county code outside 1 through 9. Incomes and costs are converted to year-2000 dollars with CPI-U, because the model's income segments and values of time are in 2000 dollars. Every deviation is listed in the app.
2. **Reality check (always on).** The app shows model outputs beside public observed data: ACS vehicles available, commute mode, and travel time; LODES home-to-work flows; HPMS traffic counts; NTD transit boardings. Published guideline ranges from FHWA, the California Transportation Commission, and Florida DOT appear beside the comparison. The app shows no pass or fail badge.
3. **Adjusted to local public data (later stage).** An optional step shifts constants and distance terms to match ACS and LODES targets. Time and cost coefficients stay fixed. Results are then labeled "borrowed coefficients, constants adjusted to [sources]". They are still not locally estimated, and the app says so.

Donor models load as "model packs": a config folder plus a manifest that records the survey, year, region, dollar year, and license. Oregon's SimOR model is a better future donor for small Western regions (2023 to 2024 survey, mid-size MPOs, external travel models). It is GPL-3.0 and still in development, so it waits.

Limits the app must state plainly: no public source observes local non-work destinations or non-work mode shares, and `prototype_mtc` has no work-from-home model.

## Design

### Engine

One Cargo workspace. The engine reads ActivitySim's YAML and CSV configs directly, so the bundled model is the upstream `prototype_mtc` configuration.

| Part | Job | Origin |
|---|---|---|
| Core | Typed column tables, stable IDs, deterministic math, random number streams | Ported from ActivitySim and NumPy |
| Expressions | Parser and evaluator for spec files | New code, proven against ActivitySim |
| Choice | Multinomial and nested logit, sampling, logsums | Ported from ActivitySim |
| Demand | The 29 model steps of `prototype_mtc`, from initialization through trip mode choice, plus trip matrices | Ported from ActivitySim |
| Network | Graph, shortest paths, skims, BPR, all-or-nothing, MSA, Frank-Wolfe, conjugate and biconjugate Frank-Wolfe, multiclass | Ported from AequilibraE |
| Transit | GTFS to schedule-based skims with RAPTOR | New |
| Loop | Demand, assignment by period, skim averaging, convergence, run manifest | New |

**Feedback loop.** Neither tool has one. The loop starts from free-flow road skims and GTFS transit skims. It runs the demand model, builds vehicle trip tables for the five MTC time periods, assigns each period, and averages the new skims with the old by the method of successive averages. It repeats until skims and link volumes change by less than a stated percent or an iteration cap is reached. Each household keeps the same random stream in every iteration and every scenario. That keeps simulation noise from swamping small scenario differences, which matters most in small regions.

**Transit skims are new, not ported.** AequilibraE's transit model is frequency-based (Spiess-Florian optimal strategies). It returns expected values and suits frequent urban service. Small agencies run 30 to 60 minute headways, where schedule-based paths are the better method. The app uses RAPTOR on GTFS, the method Conveyal's R5 (MIT license) uses.

### Data

Every source is fetched over plain HTTPS with no account. The Census Data API has required a key for data queries since May 12, 2026, so the app reads Census bulk files instead.

| Input | Source | Latest found | Access |
|---|---|---|---|
| Zones and boundaries | Census TIGER/Line block groups, tracts, blocks, counties | TIGER 2026 | `www2.census.gov/geo/tiger/` |
| Household and person controls | ACS 5-year table-based summary file | 2020 to 2024 | `www2.census.gov`, one national file per table (about 50 to 190 MB) |
| Seed households and persons | ACS PUMS 5-year | 2020 to 2024 | `www2.census.gov`, by state |
| Jobs by sector, home-to-work flows | LEHD LODES 8.5 | 2024 | `lehd.ces.census.gov`, by state |
| Block population and housing | 2020 Census fields in TIGER block files | 2020 | `www2.census.gov` |
| Roads, paths | OpenStreetMap, Geofabrik state extracts | Daily | Vermont 46 MB, California 1.34 GB |
| Transit | GTFS feeds through the Mobility Database catalog | Daily | `files.mobilitydatabase.org/feeds_v2.csv` |
| Schools and colleges | NCES EDGE locations and enrollment, IPEDS | 2024-25, 2024 | `nces.ed.gov` |
| Traffic counts (validation) | FHWA HPMS | 2025 | `geo.dot.gov` feature services |
| Transit boardings (validation) | FTA National Transit Database | Monthly | `data.transportation.gov` |
| Price index | BLS CPI-U | Monthly | BLS public API v1 |
| Region picker | Counties, BTS MPO boundaries, Census places | 2026 | TIGER, NTAD |
| Place search order | Census city and town population estimates (`sub-est<year>.csv`) | Annual | `www2.census.gov/programs-surveys/popest/datasets/` |

Data rules:

- **Vintage discovery.** The app reads directory listings to find the latest year. It does not hard-code release years. The 2021 to 2025 ACS release date is still "to be determined" on the Census schedule.
- **Provenance ledger.** Each dataset records its source URL, year, retrieval date, checksum, license, and required attribution. The ledger appears in the app and travels with every export.
- **Licenses.** A road network exported from OpenStreetMap stays under the Open Database License. Only 185 of 1,712 US feeds in the Mobility Database catalog state a license, so each feed's terms are shown as found.
- **Known gaps, shown to the user.** LODES has no workplace data for Michigan after 2021 or Alaska after 2016; the app uses the latest year available and shows it. No public nationwide source exists for parking cost, observed speeds, or local-road counts. Parking cost defaults to zero with a visible note.

New builders turn these into model inputs: zones (block groups by default, tracts for large regions), a land-use table in the MTC layout, a synthetic population (PopulationSim's list-balancing method, BSD-3), and a road, walk, and bicycle network with free-flow speeds and capacities from published FHWA default tables. AequilibraE's own OpenStreetMap importer never sets capacity, so the network builder is new.

### App

A desktop app built with Tauri 2: a Rust core and a TypeScript front end with MapLibre GL JS for maps. The same Rust API also serves the front end to a normal browser, which gives a fallback on locked-down PCs and makes automated interface tests practical. A command line runs the same jobs without a window.

This is the one place the app is not Rust. Pure-Rust interface toolkits are weaker today on maps, screen-reader support, and automated testing, and public agencies need accessible software.

The user sees four screens.

1. **Pick a region.** Search or click counties, an MPO area, or places.
2. **Review the data found.** Each dataset with its source, year, size, license, and any gap.
3. **Run.** Named stages, progress, cancel, and resume.
4. **Results.** A map of link volumes and zone measures, charts, the reality-check panel, a data sources panel, an "about this model" panel, and exports.

Honesty rules in the interface:

- The "uncalibrated" label stays on every results view and is written into every exported table and image.
- The "about this model" panel names the donor model, its survey year and region, every change made to it, and the parity ledger showing which engine pieces are proven against their source.
- The results screen lists what is not modeled.

The basemap is drawn from data the app already fetched (boundaries, water, roads), so maps work offline and need no map account.

### Distribution

The finished program lives in a public GitHub repository. Windows 11 users install it from the repository's Releases page.

- **Downloads.** Each release carries a setup `.exe` that installs for the current user with no administrator rights, an `.msi` for IT staff who deploy to all users, a portable `.zip`, and SHA-256 checksums. Tauri's bundler builds all three.
- **Build.** A GitHub Actions workflow builds and tests on a Windows runner and attaches the installers when a version tag is pushed. No installer is built by hand.
- **Clean-machine test.** The workflow installs the setup `.exe` silently on a fresh runner and runs a smoke test. A release cannot ship an installer that does not start.
- **WebView2.** Windows 11 includes it. The installer carries the small bootstrapper for a machine without it.
- **Signing.** Unsigned installers work, but Windows shows a SmartScreen warning, and Smart App Control on Windows 11 can block them. Two options exist before the first public release. Microsoft Artifact Signing costs about $120 per year and shows the owner's verified name as publisher. SignPath Foundation is free for open source and shows SignPath's name. Builds stay unsigned until the owner chooses.
- **Repository hygiene.** License files and third-party notices from the first commit. No upstream example data, OpenStreetMap extracts, generated fixtures, or credentials in the repository. The fixture builder fetches reference material at pinned versions.

The installer pipeline is built in stage 1, not at the end, so every later gate ships an installable build.

### Same seed, same answer

The contract: same inputs, same seed, and same app version give identical output files, at any thread count and on any supported operating system.

- Random streams follow ActivitySim's scheme: one stream per household, person, tour, or trip, seeded from the base seed, the table, the step name, and the row ID.
- Parallel sums use a fixed partition and merge order.
- Exponentials and logarithms use a software math library with identical results on every platform, not the operating system's.
- Tests compare output hashes across repeat runs, one thread against all threads, and a resumed run against an uninterrupted one.

## Tolerances, stated before any port

Reference runs use ActivitySim 1.6.0 and AequilibraE 1.7.2 in pinned Python environments that never ship. AequilibraE reference runs use one core, because its per-thread load buffers make multi-core results vary in the last digits.

| Ported piece | Test case | Criterion |
|---|---|---|
| Random draws | ActivitySim's own test vectors; draws dumped per step | Uniform and integer draws bit-exact; normal draws within 1e-14 of the size of their terms (1e-14 relative when the mean is zero, the only form ActivitySim calls) |
| Expression values | Each of 2,906 spec rows on dumped inputs | Integers, booleans, strings exact; floats within 1e-8 + 1e-6 × reference |
| Utilities, probabilities, logsums | `prototype_mtc`, 5,000 households | Floats within 1e-8 + 1e-6 × reference |
| IDs, row counts, and every choice, for each of 29 steps | `prototype_mtc`, 5,000 households, seeds 0 and 1 | Exact, zero mismatches |
| ActivitySim's regression file | `final_trips.csv`, 79 trips | Exact choices; floats at ActivitySim's own test tolerance |
| Graph build | Sioux Falls | Identical node and edge order |
| Shortest path trees | Sioux Falls, free-flow times (integer costs, many ties) | Identical predecessors and links |
| Skims | Sioux Falls | Within 1e-12 relative |
| All-or-nothing loads | Sioux Falls | Within 1e-9 relative |
| BPR values and derivatives | Grid of volume-to-capacity ratios, including zero flow | Within 1e-12 relative |
| MSA assignment | Sioux Falls, 50 iterations | Flows and gap each iteration within 1e-9 relative |
| Frank-Wolfe, conjugate, biconjugate | Sioux Falls, single and three-class | Level A: step size, gap, and flows each iteration within 1e-6 relative |

### Distribution checks added December 12, 2026

These criteria precede the distribution implementation and its reference runs. They apply to the optional matrix methods, separate from the activity-based regional model.

| Method | Criterion against AequilibraE 1.7.2 on one thread |
| --- | --- |
| Iterative proportional fitting (IPF) | Identical bits for every cell at the source precision (float32 or float64) and for the reported double-precision gap. Exact iteration index, support and stopping decision. |
| Exponential, power and gamma gravity application | Each finite input-derived value, seed cell, fitted cell and gap within 1e-12 absolute plus 1e-9 times the absolute reference value. Exact settings, zero patterns and iteration counts. |
| Exponential and power calibration | Same numerical criterion for parameters, mean costs, fitted matrices and reported errors. Exact trial count and stopping decision. |

Report residuals against the actual targets even when the source declares convergence. Test zero targets, impossible margins, a binding cutoff and an iteration limit. The regional model continues to use ActivitySim destination choices.

### Extended ActivitySim checks added December 12, 2026

These criteria precede the native disaggregate accessibility work and its reference runs. Use the pinned ActivitySim 1.6.0 example and independent runs on the same recorded input files. The result describes access for household types in the extended model. It does not change the regional coefficients or turn accessibility scores into minutes.

| Method | Criterion |
| --- | --- |
| Extended input checker | Compare the set of failed rules, their table and severity, and the accept or reject decision exactly. Include the highway table and skim names in the published example. Exclude diagnostic wording and Python deprecation warnings. |
| Prototype population and destination size tables | Match table names, identifiers, index order, row counts, categorical labels, integer and string values, and missing values exactly. Match sample order and uniform draw bits exactly. Use the existing normal draw rule for normal streams. |
| Workplace, school and nonmandatory travel accessibility | Match destinations, multiplicities, chooser order, household joins and published accessibility column names exactly. Use the existing `ACTIVITYSIM_FLOAT` limit of 1e-8 absolute plus 1e-6 times the absolute reference for each finite size, utility, probability, logsum and mean. Check missing values separately. Compare columns by name when the source uses unordered sets. |
| Transfer to the simulated population | Match the assigned zone, matched group, person ID, row order and missing observations exactly. Use the same floating point limit for resulting scores. |
| Output checks | Compare selected tables, field names, values, labels, order and index decoding on the same inputs. Ignore formatting differences in printed numbers only within the numerical limits above. Check unsupported settings and failed reference cases explicitly. Compare skim usage as two sets of names, used and unused. For the checkpoint inventory, compare names, table versions and row order exactly. Check timestamp format separately. Wall clock times differ between runs and do not describe travel. |

Record source defects and unsupported options. A passing source example does not establish support for every zone system, workflow or estimation setting.

### Regional feedback audit added December 12, 2026

For a completed run with its working files intact, compare the last assignment and average with the public directional road table and the stated class weights. If the average includes exactly two assignments, recover the previous load as twice the average minus the last load. Rebuild congested travel times and the two sets of zone travel times independently with a shortest path search. Compare both changes to the saved convergence record. A longer average cannot recover the penultimate assignment this way.

Use exact identifiers, directions, class lists, checkpoints and period targets. Use the existing regional audit limits for reordered sums and reconstructed values, 1e-10 relative or 1e-6 absolute. Apply the stopping rule to the recorded unrounded percentages. A change from zero traffic to positive traffic has no finite percentage and cannot demonstrate convergence. Two unchanged zero totals count as zero change.

### Regional demand audit added December 12, 2026

Recount the results from household, person, tour, joint participant and trip records independently of the Rust reporting code. Check unique identifiers, household links, zone membership, placements, person counts, person trips and purposes exactly. Count a joint trip once per participant. Compare departures and arrivals by zone and the source of every mode share. Use the same regional limits of 1e-10 relative or 1e-6 absolute for rates, weighted distances and vehicle equivalents. Check resident vehicle trips before boundary adjustments separately from the final road assignment.

### Original acceptance notes

- **Choice mismatches.** A mismatch passes only if it traces to a random draw within 1e-9 of a probability boundary. Each such case is logged. The expected count is zero. The float tolerance is ten times tighter in relative terms than ActivitySim's own regression test.
- **Level B for line-search methods.** AequilibraE picks step sizes with SciPy's Brent routines, capped at 10 iterations for the conjugate methods. I will port those routines (BSD-3). If a branch inside Brent still flips on rounding, the fallback criterion applies: both runs at relative gap 1e-5 or better, link-flow percent RMSE at or below 0.5 percent, and total vehicle time within 0.05 percent. Any use of Level B is logged in the parity ledger.

New pieces have no source tool to match, so they get independent tests.

| New piece | Test |
|---|---|
| Population synthesis | Household totals by zone exact; fit to every ACS control reported; repeatable by seed |
| Network builder | Every zone reaches every other by car; attribute coverage report |
| Transit skims | Stop-to-stop arrival times equal a brute-force timetable search |
| Feedback loop | Identical output hashes by seed and thread count; convergence measure reported each iteration |

## Scope

Behind the ported scope sit roughly 29,500 lines of ActivitySim Python and 6,800 lines of AequilibraE Python and Cython.

**Ported with parity tests.** From ActivitySim: the random number scheme, expression evaluation, logit kernels, interaction sampling, location choice with shadow pricing, CDAP, tour frequency and scheduling, joint tours, tour and trip mode choice, at-work subtours, stop frequency, the trip models, and trip matrices. From AequilibraE: graph build, the 4-ary heap Dijkstra, skims, all-or-nothing loading, BPR, the four equilibrium methods, and multiclass assignment; BPR2, conical, INRETS, and Akcelik volume-delay functions; select-link analysis; and connectivity analysis. Per-link volume-delay functions (no AequilibraE reference for mixed networks) and route choice (link penalization, BFS-LE, path-size logit, link loading). From ActivitySim, as pack options: work from home and telecommute frequency; explicit error terms in 20 of 29 steps.

**New with independent tests.** Feedback loop, population synthesis, land-use table, OpenStreetMap network builder, RAPTOR transit skims, data fetchers, provenance ledger, reality-check panel, the app.

**New since the first plan.** External stations, through trips, commuting across the edge, and trucks; transit boardings by route and stop; drive access to transit; constants adjustment to ACS and LODES (plan level 3), as an option.

**Deferred.** Scenario editing; OMX export; sub-area analysis; explicit error terms in the 9 remaining steps; frequency-based transit assignment; vehicle type choice, school escorting, and the other ActivitySim components in the 2026-11-16 survey in `docs/research-notes.md`; terrain from USGS elevation; macOS and Linux installers; a `winget` package; SimOR as a second pack.

**Dropped.** ActivitySim's estimation mode, sharrow, multiprocessing, chunking, HDF5 checkpoint compatibility, and multi-zone systems. AequilibraE's SpatiaLite project database, AEM matrix format, route choice, hyperpath transit assignment, GMNS exchange, and the QGIS interface. The attached plans treat these as required for complete parity. This app does not need them to give a small agency a working model.

## Order of work

Each stage ends at a gate with a short report and the parity ledger. I check in at each gate.

| Stage | Work | Gate |
|---|---|---|
| 0. Setup | Rust toolchain (one administrator prompt); workspace; two pinned reference environments; fixture builder; parity harness and ledger | Fixture builder produces full ActivitySim and AequilibraE reference outputs; an empty test suite runs |
| 1. Thin slice | Network kernels on Sioux Falls. Random streams, tables, expression engine, logit kernels, and the first six `prototype_mtc` steps through auto ownership. A bare app window and the release workflow | Every Sioux Falls row in the tolerance table passes; six steps match for 5,000 households; the workflow produces a setup `.exe` and `.msi` that install and start |
| 2. Full demand chain | The remaining 23 steps in model order, each gated on exact parity; shadow pricing | Final households, persons, tours, and trips match at seeds 0 and 1 |
| 3. First region | Fetchers and builders; feedback loop; command-line run for Nevada County, California | One command completes from an empty cache; two runs give identical hashes |
| 4. Second region | Chittenden County, Vermont, with no hand edits. Fixes go into general code, then both regions rerun | Same binary, different region, completes unattended |
| 5. App | Four screens, labels, panels, exports, accessibility pass; first public release | On Windows 11, the setup `.exe` from the Releases page installs without administrator rights, and a scripted first run picks a third region and reaches the results map |
| 6. Deepening | External and truck trips first, then constants adjustment, work from home, scenario editing, installers | Set at stage 5 |

Stages 1 and 2 are most of the engineering. "Done" as you defined it is the end of stage 5.

Region choices: Nevada County first because local knowledge is the best available check on an uncalibrated model. Chittenden County second because it is another state with different files, an MPO, and urban transit, and the Vermont OpenStreetMap extract is 46 MB.

## Keep, defer, drop

| Tool | Verdict | Reason |
|---|---|---|
| ActivitySim 1.6.0 (BSD-3) | Keep | The demand model being ported; configs and example data can be copied with notice |
| AequilibraE 1.7.2 (MIT plus a documentation-reference clause) | Keep | The network kernels being ported; cite it in app documentation |
| PopulationSim 0.10.0 (BSD-3) | Keep the method | List balancing and integerization, rewritten in Rust |
| R5 7.6 (MIT) | Keep the method | Schedule-based transit skims with RAPTOR |
| OSRM (BSD-2) | Keep the tables | OpenStreetMap tag-to-speed and access defaults |
| SciPy (BSD-3) | Keep two routines | Brent root finding and bounded minimization, needed for assignment parity |
| NumPy (BSD-3) | Keep the algorithms | Legacy `RandomState` seeding, uniform, normal, and permutation routines, needed for identical draws |
| TNTP Sioux Falls files | Tests only | No license; the repository limits use to academic research, so they are downloaded at test time and never shipped. AequilibraE's own Sioux Falls project is the primary fixture |
| RouteE Compass 0.19.5 (BSD-3, Rust) | Defer | A point-to-point energy router, not a skim engine |
| SimOR (GPL-3.0) | Defer | Best future donor for small Western regions; license and maturity need review |
| SUMO (EPL-2.0) | Defer | Possible export target for corridor work |
| MATSim, BEAM, DaySim, DTALite, osm2gmns (GPL) | Drop | Methods only; code cannot be copied into a permissively licensed app |
| POLARIS | Drop | Not under an open source license |
| OpenTripPlanner (LGPL), Valhalla | Drop | R5 covers the needed method under MIT |
| Overpass API | Drop | Rate limits rule out regional pulls; Geofabrik extracts instead |
| Census Data API | Drop | Requires a key; bulk files do not |

Rust libraries: `arrow` and `parquet` for tables on disk, `rayon`, `osmpbf`, `gtfs-structures`, `geo`, `rstar`, `proj4rs` (pure Rust), `shapefile`, `reqwest`, `rand_mt`. No C library dependencies beyond what Tauri needs. The fixture builder converts OMX skims to Parquet, so the shipped app needs no HDF5.

## Risks

1. **Exact-choice parity depends on NumPy and numexpr type behavior.** Float32 skims and coefficients mean the evaluator must reproduce NumPy's rounding path. I measure this first in the reference environment, before writing the evaluator.
2. **Step-size parity depends on SciPy internals.** Covered by porting the routines and by the Level B fallback.
3. **The donor is a Bay Area model from a survey around 2000.** It has no work-from-home step and no rural behavior of its own. The reality-check panel will show the cost of this. Expect visible misses on small-region mode share and trip length.
4. **Volumes will run low until stage 6.** ActivitySim models residents only. Trucks, visitors, and through trips are missing until the external and truck step exists. The results screen says so beside any count comparison.
5. **Reference environments.** ActivitySim's lock file needs Python 3.10 or 3.11 and pandas below 3. AequilibraE needs pandas 3 or later. They get separate environments.
6. **Agency PCs.** Default AppLocker rules block per-user installs, which is why each release also carries an `.msi`. Unsigned installers trigger SmartScreen and can be blocked by Smart App Control. Signing is the owner's decision and is needed before agencies can rely on the download.
7. **Scale.** The first releases target small and mid-size regions. A preflight estimate warns before a region too large for the machine.

## Choices I made that you may want to overrule

1. **License.** Our code under MIT or Apache-2.0 at the user's option, with upstream notices kept.
2. **Interface stack.** Tauri with a TypeScript front end, not a pure-Rust interface.
3. **Regions.** Nevada County, then Chittenden County.
4. **Toolchain location.** Rust under `C:\ProgramData\rust` for all users, installed with the Microsoft C++ build tools from one elevated script.
5. **Donor edits.** Only the county-constant switch and the dollar-year conversion. I leave the donor's `rural_threshold: 6` alone even though it means no zone is ever treated as rural, because the transfer guidance says to move a model whole.

## Decisions that are yours

1. **Windows identity, settled December 12, 2026.** The owner chose Travel Model and `io.github.nfredmond.travel-model`. Keep the installer name, identifier and MSI upgrade code stable.
2. **When the repository goes public.** I recommend the stage 1 gate, so the first public commit holds tested code and a working installer. Nothing is pushed anywhere until you say so.
3. **Code signing.** Microsoft Artifact Signing under your name, SignPath Foundation under theirs, or unsigned for early test builds.

## Sources

Checked November 14, 2026.

- ActivitySim v1.6.0: https://github.com/ActivitySim/activitysim/releases/tag/v1.6.0 (local clone at commit `8ca6741c`)
- AequilibraE v1.7.2: https://github.com/AequilibraE/aequilibrae/releases (local clone at commit `2fe35377`)
- FHWA, *Guide for Travel Model Transfer*, FHWA-HEP-15-006, 2014: https://rosap.ntl.bts.gov/view/dot/55895/dot_55895_DS1.pdf
- FHWA, *Travel Model Validation and Reasonableness Checking Manual*, second edition, 2010: https://rosap.ntl.bts.gov/view/dot/55924/dot_55924_DS1.pdf
- California Transportation Commission, 2024 RTP Guidelines for MPOs: https://catc.ca.gov/-/media/ctc-media/documents/programs/transportation-planning/adopted-2024-rtp-guidelines-for-mpos.pdf
- FHWA, *Quick Response Freight Methods*, third edition, 2019: https://ops.fhwa.dot.gov/publications/fhwahop19057/fhwahop19057.pdf
- FHWA, sample methodologies appendix with default speeds, capacities, and BPR parameters: https://www.fhwa.dot.gov/environMent/air_quality/conformity/research/sample_methodologies/emismeth07.cfm
- Census API key requirement: https://api.census.gov/data/missing_key.html (a keyless query redirects here)
- ACS summary file: https://www2.census.gov/programs-surveys/acs/summary_file/2024/table-based-SF/data/5YRData/
- LODES 8.5: https://lehd.ces.census.gov/data/lodes/LODES8/
- Geofabrik extracts: https://download.geofabrik.de/north-america/us/
- Mobility Database catalog: https://files.mobilitydatabase.org/feeds_v2.csv
- HPMS feature services: https://geo.dot.gov/server/rest/services/Hosted/
- OpenStreetMap license FAQ: https://osmfoundation.org/wiki/Licence/Licence_and_Legal_FAQ
- SimOR: https://github.com/OrMSC/SimOR
- Tauri 2 prerequisites: https://v2.tauri.app/start/prerequisites/

Not verified, and treated as open: NCHRP 716 and NCHRP 365 tables (the TRB site was unreachable); the vehicle occupancy factor for shared-ride 3+ trips and the period capacity factors used in assignment `[VERIFY: MTC Travel Model One documentation]`; installed size of the build tools.
