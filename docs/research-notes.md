# Research notes: source facts the ports depend on

The [December 2026 methods review](methods-review.md) covers the evidence for the development milestone, updated upstream releases, data quality, calibration, forecast testing and professional workflows. The version-specific port record below stays tied to the original sources.

The initial source review on November 14, 2026 used [ActivitySim 1.6.0](https://github.com/ActivitySim/activitysim/tree/8ca6741c83e44e70fbfe718cb91066dece989805) and [AequilibraE 1.7.2](https://github.com/AequilibraE/aequilibrae/tree/2fe3537715f9e5ae191112a98915cec620c707a5). Paths are relative to each package folder. "Inferred" marks a conclusion drawn from other source material. The original notes support [the acceptance plan](plan.md). The [coverage section](#coverage-and-limits-december-12-2026) describes the later work.

## ActivitySim

### prototype_mtc example

- 34 steps in `examples/prototype_mtc/configs/settings.yaml:186-220`. The first 29 run from `initialize_landuse` through `trip_mode_choice`. The last five write outputs.
- Data in the repository: 25 zones, 5,000 households, 8,212 persons. `skims.omx` holds 826 matrices, 25 by 25: DIST, DISTBIKE, DISTWALK and period-specific matrices for EA, AM, MD, PM and EV.
- Period breakpoints `[0,3,5,9,14,18,24]`, right-closed bins (`configs/network_los.yaml:30-34`, `core/los.py:643-649`).
- Defaults that matter: `rng_base_seed` 0; `households_sample_size` 100000; `use_shadow_pricing` False; sharrow off; explicit error terms off; `sample_method` resolves to `inverse_cdf`; destination `SAMPLE_SIZE` 30, clamped to 25 alternatives; `skip_failed_choices` True (new in 1.6).
- Regression data: `examples/prototype_mtc/test/regress/final_trips.csv`, 79 trips from 10 households. ActivitySim's test compares with pandas defaults, rtol 1e-5 and atol 1e-8.
- Reference environment: Python 3.10 or 3.11. The lock file pins pandas 2.1.0 for Python 3.12 and later, which has no wheels there.

### Random numbers (`core/random.py`)

- `hash32(s)` is the low 32 bits of the MD5 of the UTF-8 string (`:27-40`).
- Row seed: `(base_seed + hash32(channel) + hash32(step_name) + row_index) % 2^32` (`:107-109`).
- Each draw call seeds one NumPy `RandomState` per row with that integer, discards `offset` doubles, then draws (`:198-210`). Integer seeding is MT19937 `init_genrand`. A double is `((a>>5)*67108864 + (b>>6)) / 2^53`.
- Offsets count draw calls, not uniforms consumed. `normal_for_df` advances by `size` even though the legacy polar method uses a variable number of uniforms (`:571-591`).
- Global streams seed with the array `[base_seed, hash32(step)]`, which uses `init_by_array` (`:731-732`). Household sampling uses `choice(n, size, replace=False)` from that stream (`abm/tables/households.py:73-76`).
- In 1.6, `assign_variables` rewrites `rng.lognormal_for_df(df, ...)` calls into one broadcast normal block, then `exp(z*sigma+mu)` (`core/assign.py:310-341`).
- Channels: households, persons, tours (extended by each tour-frequency step), joint_tour_participants, trips.
- IDs feed seeds. `tour_id = person_id * n_possible + flavor_position`; `trip_id = tour_id * (2*max_trips_per_leg) + leg_offset + trip_num`; `participant_id = tour_id * 100 + PNUM` (`abm/models/util/canonical_ids.py:349,408-414,475-477,45`).
- Checked by reimplementation: the vectors in `core/test/test_random.py:69-83` and the 10-household regression sample both reproduce.

### Numerical traps

- Spec coefficients are cast to float32 (`core/simulate.py:550`), then used in a float64 dot product (`:770-772`). Nest coefficients stay float64.
- Interaction models add `(value * coefficient)` term by term in spec order (`core/interaction_simulate.py:342,366`).
- Skims are held as float32 even though the file is float64 (`core/los.py:72`).
- `utils_to_probs`: with `skip_failed_choices` True the overflow shift is off (`core/logit.py:363`). Then exp, zero anything at or below 1e-300, divide by the row sum, NaN to zero, clip to [0,1] (`:382-443`).
- `make_choices` uses one uniform per row; the chooser subtracts probabilities in order and tests `z <= 0` (`core/choosing.py:7-28`). Rows whose probabilities miss 1 by more than 0.001 get choice -99.
- Nested logit: leaf `exp(u / product_of_coefficients)`, node `exp(coef * log(sum))`, logsum `log(root)` (`core/simulate.py:1181-1227,1610`).
- Sampling: `sample_size` uniforms per chooser, sorted, walked against the running probability with strict `>` (`core/choosing.py:120-140`). Probabilities are stored float32. Duplicates collapse into `pick_count`.
- Padding utility for ragged samples is -999 (`core/interaction_sample_simulate.py:289`).
- Hidden draws: location-choice and scheduling logsums run the tour-mode-choice preprocessor, which makes six lognormal draws and advances offsets (`abm/models/util/logsums.py:338-349`).
- Joint tour participation redraws until the composition is valid. Trip scheduling iterates up to 100 times. Trip purpose and destination reruns failures up to five times.
- Inferred, to measure first: float32 arithmetic paths under NumPy 2 promotion and numexpr; summation order in the BLAS dot product; stability of multi-key sorts in CDAP ranking.

### Expression evaluation rules

- Simulate specs: a leading `@` means Python `eval`; otherwise pandas `eval` (`core/simulate.py:723-728`).
- Annotation specs: every row is Python `eval` (`core/assign.py:358-389`). Targets starting with a lowercase underscore are temporary columns; `_UPPER` targets are temporary scalars.
- Interaction specs allow `_name@expression` temporaries (`core/interaction_simulate.py:291-307`).
- Coefficient cells: 6,508 names, 487 numbers, 63 expressions such as `2 * coef_x`.

## AequilibraE

### Sioux Falls

- `reference_files/sioux_falls.zip`, opened with `create_example(path, "sioux_falls")`. 76 one-way links, 24 nodes, all centroids. Demand total 360,600.
- Fields: `capacity_ab`, integer `free_flow_time` 2 to 10, BPR `b` 0.15 and `power` 4.
- Because every node is a centroid, centroid blocking must be off, and compression changes nothing.
- Multiclass demand `demand_mc` has cores car, trucks, motorcycle with PCE 1, 2.5, 0.2.
- Few tests pin exact numbers. Reference values come from our own pinned runs.

### Graph and paths

- Forward rows for links with direction not -1, reversed rows for direction not 1, concatenated, then sorted by `(a_node, b_node)` (`paths/graph.py:223-298`). Centroids are indexed first.
- Dijkstra with a 4-ary heap (`paths/cython/basic_path_finding.pyx:276-352`, `paths/cython/pq_4ary_heap.pyx`). A label is replaced only on strict improvement (`:346`).
- Heap tie rules: sift-up swaps only when the parent is strictly greater; sift-down scans children 4, 3, 2, 1 with strict less-than; extract-min swaps root with last leaf.
- Centroid blocking redirects edges leaving any centroid to the origin, then restores the origin's own edges (`basic_path_finding.pyx:169-185`).
- Skims are float64, infinity when unreachable, zero on the diagonal, accumulated in scan order.
- Loads accumulate per destination in index order into per-thread buffers that are summed at the end. Reference runs need one core.

### Assignment (`paths/linear_approximation.py`)

- Iteration 1 is all-or-nothing. Iteration 2 is always a Frank-Wolfe step.
- MSA step is `1/iteration`.
- Frank-Wolfe step: SciPy `root_scalar` on the derivative with bracket `[0,1]` (`:866-869`), which selects `brentq`. No sign change gives a step of 1, or `0.01/iteration` when the derivative at zero is non-negative.
- Conjugate and biconjugate step: SciPy bounded `minimize_scalar` with `xatol` 1e-4 and `maxiter` 10 (`:795-803`). The upper bound is 1 for conjugate and `min(1, 1/sqrt(iteration))` for biconjugate.
- Conjugate direction coefficient is clipped to [0, 0.99999] (`:155-185`). Biconjugate coefficients are at `:193-242`.
- A failed conjugate or biconjugate step is redone as a Frank-Wolfe step.
- Relative gap uses costs from before the cost refresh and flows from after the update, and is skipped when the step is exactly 1 (`:908-942`).
- Loads are multiplied by PCE after loading and divided at the end (`:561,678`).
- BPR: `t0 * (1 + alpha * (v/c)^beta)`. Every derivative returns the free-flow time, not zero, when flow is zero or less (`paths/cython/bpr.pyx:50-78`).
- SciPy is not pinned upstream. Pin it in the reference environment.

### How the regional network differs from the source tool

- AequilibraE computes frequency-weighted expected transit costs and uses zero for unreachable cells (`paths/cython/public_transport.pyx:358-371`). The engine tests that method separately. The regional model uses a schedule-based transit search.
- The OpenStreetMap importer copies raw `maxspeed`, halves lanes on two-way links, and never sets capacity (`project/network/osm/osm_builder.py:274-315`).

### License notices to carry

- `LICENSE.TXT`: MIT with an added clause requiring reference to the software in documentation.
- `pq_4ary_heap.pyx:9-34` and the Dijkstra kernel: François Pacull, MIT, 2022.

## prototype_mtc inputs a data pipeline must produce

- Land use (`settings.yaml:65-89`): DISTRICT, SD, county_id, TOTHH, TOTPOP, TOTACRE, RESACRE, CIACRE, TOTEMP, AGE0519, RETEMPN, FPSEMPN, HEREMPN, OTHEMPN, AGREMPN, MWTEMPN, PRKCST, OPRKCST, area_type, HSENROLL, COLLFTE, COLLPTE, TOPOLOGY, TERMINAL.
- Dollar year: income in 2000 dollars, parking in year-2000 cents. Income segments break at 30, 60, and 100 thousand. Median values of time $6.01, $8.81, $10.44, $12.86 per hour (`settings.yaml:261-265`). Auto operating cost 18.29 cents per mile.
- `county_id` 1 through 9 switches on Bay Area constants (`auto_ownership.yaml:9-17`).
- `rural_threshold: 6` with area types 0 to 5 means no zone is treated as rural (`settings.yaml:251-253`).
- Skims: SOV, HOV2, HOV3 and toll versions with TIME, DIST, BTOLL, VTOLL; DISTWALK, DISTBIKE; 15 transit path sets with TOTIVT, KEYIVT, FERRYIVT, IWAIT, XWAIT, WAUX, DTIM, DDIST, FAR, BOARDS. Transit times are stored as minutes times 100.

## Reproducing the tests

See [the reference procedure](../reference/README.md) for the pinned checkouts, fixture builders, source checks and fresh comparisons.

## Corrections found while porting

- Destination sample size is clamped per segment to the zones with a positive size term, not to the 25 zones. In the 100-household trace the sampler drew 6 per chooser for university, 2 for high school, and 25 for grade school.
- The six lognormal draws in the logsum preprocessor happen once per distinct person in the sample, not once per sampled row.
- The period label for hour 0 differs by code path: ActivitySim's scalar path gives EV and wraps negative hours; its Series path gives no period for hour 0 or for hours above 24.
- Household sampling uses its own stream, seeded `[base_seed, hash32("sample_households")]`, not the step's global stream.
- pandas-eval rows follow numexpr's type rules, not NumPy's. See `dtype-census.md`, section 3.
- `np.sum` across a row is pairwise for row-contiguous arrays. The choice kernels reproduce that order.
- The Frank-Wolfe step uses `brentq`; the conjugate and biconjugate steps minimize a trapezoid approximation of the objective with the bounded minimizer, and its 10-iteration cap counts function evaluations.
- Trip destination samples from every zone and removes zero-size zones through a -999 utility. The per-segment clamp above applies to tour and location choice only.
- Trip scheduling runs all 100 passes in the full example runs. In a later pass, an inbound trip whose tour's outbound trips are not being rescheduled gets no earliest period, and stays unscheduled until the last pass assigns its latest period.
- `tour_mode` categories end up sorted because tour mode choice writes the column twice; `trip_mode` categories keep spec order.
- Joint tour IDs are formed under a temporary point person, so they must be rebuilt from the `joint_tour_frequency` checkpoint, not from final tables.
- pandas `DataFrame.sum(axis=1)` adds left to right for a mixed-type frame and switches to pairwise only when the frame holds a NaN. NumPy's own row sum is pairwise.
- CDAP ranks children by person type ascending, so driving-age children come first; the docstring says youngest first.

## Coverage and limits, December 12, 2026

The [comparison ledger](parity-ledger.md) is the case inventory. A named engine step means a callable implementation for the documented inputs. It does not mean every setting or combination has upstream proof. The [planner guide](planner-guide.md) lists the options available on the run screen.

### ActivitySim 1.6.0

The main tests load the published `prototype_mtc` inputs and compare intermediate tables, choices, draws, tours, trips and matrices. The two 5,000-household seeds and the small upstream regression case exercise the chain. Other cases isolate sample order, shadow prices, explicit error terms, missing rows, empty segments and stopping behavior.

| Area | Additional evidence and boundaries |
| --- | --- |
| Worker and household models | Work from home, telecommuting, pass subsidy and ownership, vehicle choice and allocation, and school escorting have separate tests. The pass and day-status cases do not supply locally estimated parameters. |
| Tours | Initialization, ID repair, probabilistic scheduling, combined joint frequency and composition, and participation have targeted comparisons. Some specs are synthetic. The pinned combined example contains a syntax error, recorded as a rejection. |
| Joint origin and destination | The implementation covers one-zone sampling and full samples, with MNL mode-logsum fixtures. It rejects two-zone presampling, explicit error terms for this step, multi-index sample export, pseudo-trip and park-and-ride logsums. It supplies no new visitor population. |
| Parking | Parking destination choice, sparse simulation, explicit errors, adjusted matrices and restoration of true endpoints have tests. The two pinned parking examples require an explicit `AUTO_MODES` list. Sample-table export, adaptive chunk training and nondefault pruning are outside this port. |
| Park and ride | Lot selection, occupancy, resampling and capacity iteration cover the tested tour, at-work and location-logsum callers. These optional methods differ from the regional transit and road loading procedure. |
| Trip timing | The alternative scheduling and departure steps include the ARC preprocessing forms used in the fixtures. Adaptive chunking and household removal after failed choices with skipping enabled remain outside those tests. |
| Input checks | The extended example checks highway link IDs, direction, length, lane counts, facility name and missing skim references. Tests compare 27 highway cases in addition to the household, person and land use cases. General Python schemas and Pydantic validation remain outside the engine. |
| Household accessibility | The extended MTC model builds prototype households, people and tours, computes work, school and nonmandatory destination scores and matches them to simulated people. The tests cover supplied templates and products of attribute levels, weighted samples and complete destination sets. See the [scope below](#household-accessibility). |
| File output | The supported CSV settings include table selection, index sorting, label decoding, checkpoint inventory and first appearance of fields in the data dictionary. The native trip matrix files have their own format. Tests compare the contents with the upstream OMX files. |
| Summaries | The donor workflow tests preparation, classifications, grouped statistics, exported indexes and the 47 expressions. Tied quantiles reproduce the order of the pinned NumPy Windows wheel, including its partition and MSVC sort paths. The tests include 250,003-row cases. Unsupported choices include boolean and infinite quantile inputs, fewer than two nonmissing ranks and some categorical mappings. |

The bounded expression evaluator is specific to supported forms. General Python evaluation, unrestricted YAML workflows, Sharrow, estimation, arbitrary multi-zone models, the full set of university and visitor extensions and every output writer are outside these claims. See [the dispatcher](../crates/tm-abm/src/steps/mod.rs), [the expression inventory](expression-coverage.md) and [the data-type notes](dtype-census.md). Matching choices does not promise identical transcendental function bits on every platform. See decision 145.

### From raw inputs to reports

The [base model test](../crates/tm-abm/tests/model_chain_parity.rs) follows all 34 steps for both 5,000-household seeds and the ten-household regression case. After the 29 choice steps it checks two data dictionaries, used and unused travel tables, five period matrix files, eight final CSVs and 24 summaries. The checkpoint CSV lists the checkpoints present when the file is written. Its row count can differ from the final number of model steps.

The [reference observer](../reference/activitysim/run_activitysim_usage.py) records the two groups that [ActivitySim prints without a separator](https://github.com/ActivitySim/activitysim/blob/8ca6741c83e44e70fbfe718cb91066dece989805/activitysim/core/steps/output.py#L26-L62). Each group is compared separately because Python set order varies. A lookup by matrix name and period does not remove a plain name from the unused set. A restart records only subsequent lookups. A complete dictionary needs a fresh run with output recording enabled from the start.

The summary workflow rebuilds joins at the final checkpoint. Both [fixture generation](../reference/activitysim/build_summary_pipeline.py) and the [native summary tests](../crates/tm-abm/tests/summary_pipeline_parity.rs) load the donor's travel period settings. The first two time ranges both use EA. Substituting a separate period scheme would change which travel times the summaries use. Tests exercise the supplied YAML classifications and 152 preprocessor assignments. The native implementation retains source categories and handles the donor's many-to-one and partial trip mode maps. It rejects complete one-to-one categorical maps because the subsequent missing-value replacement can depend on category identity and order. General HDF5 and Parquet output and multiprocess estimation bundles remain outside this workflow.

### Household accessibility

The [extended example builder](../reference/activitysim/build_disaggregate_fixtures.py) runs the published model and variations of its inputs. Two cases follow all 39 steps with and without shadow pricing. The remaining cases isolate the prototype population, sampling, accessibility and matching steps. The scores summarize the attractiveness of available destinations under the supplied model. They are neither observed travel times nor evidence of access for a specific local household.

The tested scope uses one zone system, exact household attributes and the nearest sampled origin by the outbound `DIST` skim. A distance tie that would depend on Python set order stops the calculation. The method preserves missing matches. It excludes clustering, approximate joins, custom suffixes, adaptive chunking and alternative error or sampling methods in this calculation. The [published product builder](https://github.com/ActivitySim/activitysim/blob/8ca6741c83e44e70fbfe718cb91066dece989805/activitysim/abm/models/disaggregate_accessibility.py#L524-L557) evaluates a row filter without assigning the filtered table. The native port preserves that behavior. A configured product may contain at most 50 million cells per table.

### AequilibraE 1.7.2

The engine includes graph and path routines, A*, skims, volume-delay functions, all-or-nothing and equilibrium assignments, multiclass loading, selected-link analysis, route choice, transit graphs, frequency-based transit assignment and subarea methods. The comparison cases include Sioux Falls, Coquimbo and small networks with known edge conditions. The app builds its own regional networks from public data.

- Assignment path capture stores compact connector IDs and exclusive end offsets. The upstream table uses reverse path order. Empty slices can mean self, unreachable or unscanned. The native persistence format has its own reader and writer. It does not provide general AequilibraE project or OMX interchange.
- The legacy subarea routine preserves the reference behavior, including the defects in decision 146. The separate ordered method counts visits along a route. It supports a polygon with holes, multiple crossings within a link, exits and reentry, and neutral boundary nodes. Tests clip actual routes independently. Overlaps along the boundary, unresolved precision and multipolygon unions are not inferred.
- The road assignment can share a search tree when the class costs and routing rules permit it. Path capture and incompatible cases retain separate searches. External gate routing is a regional extension with its own conservation and direction checks.

### Matrix distribution is an optional library method

The [distribution implementation](../crates/tm-net/src/distribution.rs) and [builder](../reference/aequilibrae/build_distribution.py) compare single-threaded IPF, the public wrapper, three gravity applications and exponential and power calibration. The default regional model still uses ActivitySim destination choices. The calibration test checks the pinned implementation. It does not recommend using those coefficients.

- The compiled `ipf_core.pyx` routine can skip zero-target rows and ignore zero factors in its error measure. It can report zero change with a positive margin still unserved. Inspect actual row and column residuals. The public wrapper can widen float32 matrices to float64. Outside balance tolerance it can record a vector error and still run. Gravity rejects an imbalance.
- In `AequilibraeMatrix`, `rows()` sums along axis 0 and `columns()` along axis 1. The calibration routine therefore takes its totals in an order a caller might reverse. The application cutoff tests unscaled seed flows. Calibration also applies a cutoff to observed costs.
- In [gravity_calibration.py](https://github.com/AequilibraE/aequilibrae/blob/2fe3537715f9e5ae191112a98915cec620c707a5/aequilibrae/distribution/gravity_calibration.py#L174-L178), both terms use the same coefficient. A repeated coefficient can satisfy the source stop rule while mean costs differ. In the Sioux Falls test, the observed mean cost was 8.81, compared with 7.69 for the exponential result and 9.94 for the power result. The native result exposes the residual separately. Gamma calibration remains unsupported.

### What the regional comparisons can show

The demand audit checks household and person counts, joint tour rosters, activities, mode shares and zone totals against the output tables. It counts each member of a joint trip once and converts resident auto trips to vehicles using the model pack's occupancy assumptions. With the working files, it looks up each trip's distance in the original directional table. It then computes vehicle miles and compares trip lengths by origin. With the exports alone, it can check the regional mean against a weighted average of zone means.

The optional working-file check also distinguishes the final assignment from the average across iterations. For an average of two full assignments, it recovers both sets of traffic loads and independently routes the zone pairs to check the two reported changes. A longer average cannot identify the preceding assignment. The audit retains the original thresholds in the [plan](plan.md#regional-feedback-audit-added-december-12-2026).

The [regional audit](../reference/audit_region.py) checks the saved files independently of the engine readers. It compares the sample schedule with the iteration record, checks each reported assignment gap against its period target and reconstructs each stopping decision. It verifies that a sample or a new phase resets the count of assignments in the average. The test uses recorded changes in traffic and travel time. It does not recalculate intermediate road assignments. It reconciles vehicle totals, boundary flows, mapped links, route statistics and, when requested, donor inputs and original Census job records. These checks establish internal consistency. The road check reconciles total vehicle flows by direction and period with the road map. It multiplies each directional volume-to-capacity ratio by hourly capacity and the assignment hours for that period. The total must match the daily traffic by class in passenger car equivalents. A single-unit truck counts as 1.5 and a combination truck as 2. It separately checks the share of in-region lane miles above a ratio of 1.0.

Predictive accuracy still depends on local observations, coverage, transferability of behavioral assumptions, years and units. The regional loop is an integration of the two methods. Neither source program supplies an end-to-end reference answer for that loop.
