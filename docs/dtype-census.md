# Dtype census: what prototype_mtc computes, and in which types

Measured November 14, 2026 from one instrumented run of ActivitySim 1.6.0 `prototype_mtc` (100 sampled households, seed 0, steps `initialize_landuse` through `trip_mode_choice`) with NumPy 2.2.6, pandas 2.3.2, numexpr 2.13.0, numba 0.62.0, Python 3.10.22, OpenBLAS 0.3.29, on a Windows 11 PC whose CPU offers AVX2 and FMA3 but not AVX-512. The hooks recorded 25,401 calls, which evaluated 36,871 expression rows. Regenerate with `reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_trace_fixtures.py`. Counts below come from `fixtures/prototype_mtc/trace/census.json`; per-call data are in the step folders beside it. "Inferred" marks anything read from source and not observed in the run.

Spec rows are 0-based positions among the CSV data rows as `pandas.read_csv(comment="#")` reads them. "Pandas-eval row" means a simulate or interaction row without a leading `@`; every other row, and every annotation row, runs through Python `eval`.

## 1. Result types by spec file

Each expression is counted once per spec file, by the dtype of its raw result before any cast. Seven annotation rows returned different types in different calls (a Series in one segment, a Python scalar in another); they appear under "other."

| Spec file | Path | Rows | float32 | float64 | float16 | integer | bool | other |
|---|---|--:|--:|--:|--:|--:|--:|---|
| accessibility.csv | assign | 35 | 22 | 10 |  |  | 3 |  |
| annotate_households.csv | assign | 22 |  | 3 |  | 12 | 4 | function 1; Python float 2 |
| annotate_households_cdap.csv | assign | 7 |  |  |  | 6 | 1 |  |
| annotate_households_workplace.csv | assign | 1 | 1 |  |  |  |  |  |
| annotate_landuse.csv | assign | 4 |  | 3 |  |  | 1 |  |
| annotate_persons.csv | assign | 29 |  |  |  | 8 | 21 |  |
| annotate_persons_after_hh.csv | assign | 2 |  | 2 |  |  |  |  |
| annotate_persons_cdap.csv | assign | 4 |  |  |  |  | 4 |  |
| annotate_persons_jtp.csv | assign | 1 |  |  |  | 1 |  |  |
| annotate_persons_mtf.csv | assign | 6 |  |  |  | 2 | 2 | function 2 |
| annotate_persons_nmtf.csv | assign | 8 |  |  |  | 8 |  |  |
| annotate_persons_school.csv | assign | 4 | 4 |  |  |  |  |  |
| annotate_persons_workplace.csv | assign | 24 | 18 | 1 |  | 2 | 3 |  |
| atwork_subtour_destination.csv | interaction | 9 | 5 | 3 |  |  | 1 |  |
| atwork_subtour_destination_sample.csv | interaction | 7 | 5 | 1 |  |  | 1 |  |
| atwork_subtour_frequency.csv | simple | 22 |  | 3 |  | 9 | 10 |  |
| atwork_subtour_frequency_annotate_tours_preprocessor.csv | assign | 5 |  |  |  | 3 | 1 | DataFrame 1 |
| auto_ownership.csv | simple | 29 |  | 14 |  | 5 | 10 |  |
| cdap_indiv_and_hhsize1.csv | simple | 48 |  | 10 |  |  | 38 |  |
| CDAP interaction spec, built in code | simple | 578 |  | 15 |  | 3 | 560 |  |
| CDAP fixed proportions (`eval_variables`) | simple | 8 |  |  |  |  | 8 |  |
| free_parking.csv | simple | 8 |  |  |  |  | 8 |  |
| free_parking_annotate_persons_preprocessor.csv | assign | 1 |  |  |  | 1 |  |  |
| joint_tour_composition.csv | simple | 21 | 3 | 7 |  | 1 | 10 |  |
| joint_tour_composition_annotate_households_preprocessor.csv | assign | 18 |  | 9 | 3 | 3 | 1 | DataFrame 1; function 1 |
| joint_tour_frequency.csv | simple | 70 | 11 | 43 |  | 6 | 10 |  |
| joint_tour_frequency_annotate_households_preprocessor.csv | assign | 29 |  | 16 | 3 | 4 | 2 | DataFrame 1; function 3 |
| joint_tour_participation.csv | simple | 52 | 4 |  |  | 4 | 44 |  |
| joint_tour_participation_annotate_participants_preprocessor.csv | assign | 22 |  |  | 3 | 3 | 15 | DataFrame 1 |
| joint_tour_scheduling_annotate_tours_preprocessor.csv | assign | 5 | 3 |  |  | 2 |  |  |
| mandatory_tour_frequency.csv | simple | 98 |  | 8 |  | 16 | 74 |  |
| non_mandatory_tour_destination.csv | interaction | 9 | 5 | 3 |  |  | 1 |  |
| non_mandatory_tour_destination_sample.csv | interaction | 7 | 5 | 1 |  |  | 1 |  |
| non_mandatory_tour_frequency.csv | interaction | 188 |  | 31 |  | 83 | 74 |  |
| non_mandatory_tour_frequency_annotate_persons_preprocessor.csv | assign | 16 |  | 1 |  | 10 | 4 | DataFrame 1 |
| non_mandatory_tour_scheduling_annotate_tours_preprocessor.csv | assign | 2 |  |  |  | 2 |  |  |
| school_location.csv | interaction | 11 | 6 | 3 |  | 1 | 1 |  |
| school_location_sample.csv | interaction | 9 | 6 | 1 |  | 1 | 1 |  |
| stop_frequency_annotate_tours_preprocessor.csv | assign | 37 | 1 | 6 |  | 18 | 9 | category 2; function 1 |
| stop_frequency_atwork.csv | simple | 11 | 1 | 2 |  | 4 | 4 |  |
| stop_frequency_eatout.csv | simple | 20 | 1 |  |  | 4 | 15 |  |
| stop_frequency_escort.csv | simple | 16 | 1 |  |  | 4 | 11 |  |
| stop_frequency_othdiscr.csv | simple | 17 | 1 |  |  | 4 | 12 |  |
| stop_frequency_othmaint.csv | simple | 25 | 1 |  |  | 8 | 16 |  |
| stop_frequency_school.csv | simple | 14 | 1 |  |  | 5 | 8 |  |
| stop_frequency_shopping.csv | simple | 20 | 1 |  |  | 6 | 13 |  |
| stop_frequency_social.csv | simple | 20 | 1 |  |  | 4 | 15 |  |
| stop_frequency_univ.csv | simple | 13 |  | 1 |  | 6 | 6 |  |
| stop_frequency_work.csv | simple | 28 | 1 |  |  | 13 | 14 |  |
| tour_mode_choice.csv | simple | 309 | 94 | 93 |  | 6 | 116 |  |
| tour_mode_choice_annotate_choosers_preprocessor.csv | assign | 76 | 3 | 27 |  | 11 | 24 | bool or Python bool 6; category or str 1; Python bool 2; Python float 2 |
| tour_scheduling_atwork.csv | interaction | 45 | 4 |  |  | 12 | 29 |  |
| tour_scheduling_atwork_preprocessor.csv | assign | 2 | 2 |  |  |  |  |  |
| tour_scheduling_joint.csv | interaction | 57 | 1 |  |  | 16 | 40 |  |
| tour_scheduling_nonmandatory.csv | interaction | 83 | 1 | 1 |  | 18 | 63 |  |
| tour_scheduling_school.csv | interaction | 54 | 1 | 2 |  | 10 | 41 |  |
| tour_scheduling_work.csv | interaction | 61 | 2 | 3 |  | 9 | 47 |  |
| trip_destination.csv | interaction | 15 | 8 | 4 |  |  | 3 |  |
| trip_destination_annotate_trips_preprocessor.csv | assign | 8 |  | 1 |  | 2 | 3 | `<U2` 1; category 1 |
| trip_destination_sample.csv | interaction | 14 | 8 | 1 |  |  | 5 |  |
| trip_mode_choice.csv | simple | 355 | 59 | 177 |  | 2 | 116 | Python float 1 |
| trip_mode_choice_annotate_trips_preprocessor.csv | assign | 79 | 3 | 21 |  | 5 | 45 | category 1; Python bool 2; Python float 2 |
| trip_purpose_annotate_trips_preprocessor.csv | assign | 3 |  |  |  | 2 |  | object 1 |
| workplace_location.csv | interaction | 13 | 8 | 3 |  | 1 | 1 |  |
| workplace_location_sample.csv | interaction | 11 | 8 | 1 |  | 1 | 1 |  |

Files with no row in this table did not run with 100 households (for example the probabilistic `trip_purpose` and `trip_scheduling` tables have no expressions).

### Every float32 result, grouped by cause

All 310 float32 results trace back to a skim lookup, except 18 that come from float16 columns. The full text of each row is in `census.json` under `float32_expressions`.

| Cause | Count | Spec file: rows |
|---|--:|---|
| Skim lookup inside the expression (skims are float32) | 218 | tour_mode_choice.csv: 5, 16, 25, 35, 45, 54, 63, 64, 68, 69, 73–77, 80, 86–92, 95, 101–106, 109, 115–120, 123, 129–134, 137, 145–150, 153, 155, 162–169, 172, 174, 181–187, 190, 192, 199–205, 208, 210, 217–223, 226, 228, 232, 237, 242, 311; trip_mode_choice.csv: 5, 16, 25, 35, 45, 54, 63, 64, 68, 69, 73–77, 80, 86–92, 95, 101–106, 109, 115–120, 123, 129–134, 137, 148, 159, 175, 188, 206, 218, 235, 247, 255, 264, 276, 287, 292, 297; accessibility.csv: 0, 4, 8, 9, 11, 12, 19, 20, 22, 23, 30; annotate_persons_workplace.csv: 0, 3, 4, 8, 9, 12, 13, 15–19; annotate_persons_school.csv: 0–2; tour_mode_choice_annotate_choosers_preprocessor.csv: 54–56; trip_mode_choice_annotate_trips_preprocessor.csv: 76–78; joint_tour_scheduling_annotate_tours_preprocessor.csv: 1, 2; tour_scheduling_atwork_preprocessor.csv: 0, 1; stop_frequency_annotate_tours_preprocessor.csv: 2; the five destination and five sample specs (school, workplace, non-mandatory, atwork, trip): row 0, plus rows 1–4 in the non-mandatory and atwork pairs and row 1 in the trip pair |
| Arithmetic on an earlier float32 target or temp in the same spec | 55 | accessibility.csv: 1, 5, 10, 13, 14, 16, 21, 24, 25, 27, 32; annotate_persons_workplace.csv: 5, 11, 20–23; annotate_persons_school.csv: 3; joint_tour_scheduling_annotate_tours_preprocessor.csv: 3; school_location.csv and school_location_sample.csv: 1–5 (`_DIST` clips); workplace_location.csv and workplace_location_sample.csv: 1–7; trip_destination.csv: 5–10; trip_destination_sample.csv: 8–13 |
| float32 column of the chooser or interaction table (itself from a skim) | 18 | stop_frequency_*.csv `distance_in_miles` (9 files, one row each); tour_scheduling_atwork.csv: 28–31; tour_scheduling_joint.csv: 1; tour_scheduling_nonmandatory.csv: 6; tour_scheduling_school.csv: 0; tour_scheduling_work.csv: 0, 1 |
| float16 column widened to float32 by numexpr | 18 | joint_tour_frequency.csv: 14–16, 28–30, 38, 39, 63–65; joint_tour_composition.csv: 15–17; joint_tour_participation.csv: 50–53 |
| float32 column of a helper table | 1 | annotate_households_workplace.csv: 0 (`persons.work_auto_savings_ratio.groupby(...).sum()...fillna(0.0)`) |

The float16 columns are `log_time_window_overlap_*`, made by `np.log1p(time_window_overlap_*)` on int8 columns in three preprocessors. NumPy returns float16 for a float ufunc on int8.

## 2. Promotion rules observed

Python `eval` rows follow NumPy 2 (NEP 50) rules. Pandas-eval rows follow numexpr plus pandas rules, covered in section 3.

| Case | Result | Example from the run |
|---|---|---|
| float32 with a Python float | float32; the float is rounded to float32 first | annotate_persons_workplace.csv row 23, `(work_auto_savings / 120.0).clip(-1.0, 1.0)` |
| float32 with a Python int | float32 | school_location.csv row 2, `@(_DIST-1).clip(0,1)` |
| float32 with an int64 column | float64 | accessibility.csv row 2, `df.RETEMPN * _decay` |
| float32 with an int8 column | float32 | tour_scheduling_work.csv row 0, `roundtrip_auto_time_to_work * start` |
| float32 with a float64 column | float64 | measured directly; specs mix the two only inside larger float64 expressions |
| float32 with a NumPy float64 scalar | float64, value equals float64 math | not observed: every settings constant visible to an expression was a Python int or float (19,821 float and 5,919 int bindings); measured directly |
| Comparison of float32 with a Python float | bool, compared in float32 | accessibility.csv row 31, `_nmDist <= maximum_walk_distance` (3.0) |
| `np.where(bool, float32, Python int)` | float32 | annotate_persons_workplace.csv row 5 |
| `np.where(bool, Python int, Python int)` | int64 | annotate_persons.csv, `np.where(is_gradeschool, SCHOOL_SEGMENT_GRADE, ...)` |
| `np.minimum(float32, float32)` | float32 | annotate_persons_workplace.csv row 21 |
| `np.minimum(np.log(uint32 / float32), 60)` | float64 | school_location.csv row 10, sample correction factor |
| `np.log1p(int8)` | float16 | joint_tour_frequency_annotate_households_preprocessor.csv |
| `np.log1p(int64)` | float64 | non_mandatory_tour_frequency_annotate_persons_preprocessor.csv, `np.log1p(max_window)` |
| `np.exp(float32 * Python float)` | float32 | accessibility.csv row 1 |
| `.clip` on float32, float64, int64 | dtype kept | `_DIST.clip(0,1)`; `df.income_in_thousands.clip(0, 30)`; `df.num_workers.clip(upper=3)` |
| `.groupby().sum().reindex().fillna(0.0)` on float32 | float32 | annotate_households_workplace.csv row 0 |
| `.astype(int)` then groupby sum, reindex, fillna | int8 after `assign_in_place` | annotate_households_cdap.csv rows 0–3 |
| bool * bool | bool (logical and) | tour_scheduling_nonmandatory.csv row 25, `@(_is_othmaint) * (df.start < 7)` |
| bool * float32 | float32 | trip_destination.csv row 8, `@df.outbound * _od_DIST` |
| bool * int64 (numexpr) | int64 | non_mandatory_tour_frequency.csv, `medium_high_income * eatout` |

Python float constants matter here. In 2,000 recorded skim values, `x * 0.1` differs from float64 math rounded to float32 in 415 values, because 0.1 is first rounded to float32.

## 3. Pandas-eval rows all ran on numexpr

All 6,521 pandas-eval rows (5,333 simple, 1,180 interaction, 8 `eval_variables`) ran on the numexpr engine. None fell back to the Python engine. pandas uses numexpr whenever it is installed and `compute.use_numexpr` is on; it switches to Python only for extension dtypes, which includes categoricals (pandas `core/computation/eval.py:341-358`, inferred). No spec set a compute option.

The trace re-evaluated every row with the Python engine. Values matched in all 6,521 rows. Dtypes differed in four patterns, because numexpr has no int8, int16, or float16, and pandas casts numexpr's output to its own computed type (`core/computation/align.py:193`):

| Rows | numexpr computes | Final dtype | NumPy (Python engine) | Example |
|--:|---|---|---|---|
| 152 | int32 | int64 | int8 | `(ptype == 1) * (num_young_children)` |
| 89 | int32 | int32 | int8 | `num_children_16_to_17` |
| 18 | float32 | float32 | float16 | `log_time_window_overlap_adult` |
| 8 | float32 | float64 | float32 | `(ptype == 1) * roundtrip_auto_time_to_work` |
| 153 | int32 | int64 | int64 | the literal `1` |

pandas rounds a Python float constant to float32 when the other operand is float32 (`core/computation/expr.py:459`), so `x * 2.5` in pandas eval equals NumPy's float32 result bit for bit. Raw numexpr does not: `x * 2.5` comes back float64. One latent trap was measured directly and not seen in the specs: numexpr returns float32 for int32 or int64 times float32, where NumPy returns float64.

Ordinary Series arithmetic inside `@` rows can also use numexpr, but only at 1,000,000 elements or more (pandas `core/computation/expressions.py:42`). The gate was checked 104,653 times and never opened. Whether the 5,000-household run crosses it was not measured.

## 4. Widening, narrowing, and the dot product

Simple simulate (`core/simulate.py`):

1. Coefficients are narrowed to float32 (`:550`). In `auto_ownership_coefficients.csv`, 59 of 67 values change; `coef_cars1_density_10_up_workers` goes from -0.0152 to -0.015200000256299973.
2. Each raw result is written into a float64 matrix by position (`:712`, `:754`). float32, float16, integers, and bools widen exactly.
3. The float32 coefficients widen exactly to float64 (`:771`), and `np.dot` sums.
4. Nest coefficients are never narrowed (0.72 and 0.35 stay float64).

`np.dot` does not equal a left-to-right float64 sum. Across 104 calls and 158,173 utilities, 14 calls matched; 11,445 utilities differed, by at most 1.8e-12 (relative 4.9e-13). A 400-value sample of the largest trip mode choice call also failed to match a fused multiply-add chain (8 mismatches) or blocked sums of 64 to 320 terms (3 to 14).

`np.dot` also depends on the BLAS thread count. The largest recorded call (1,005 choosers, 289 rows, 21 alternatives) reproduced bit for bit only with one thread; 2, 4, 8, and all 24 threads changed 239 to 454 utilities. ActivitySim's command line sets one thread before NumPy loads (`activitysim/__main__.py:22-29`). An in-process run without that setting changed `mode_choice_logsum` by one ulp for 2 of 482 trips.

Math functions are not correctly rounded here. Against 40-digit decimal results, `np.exp` on float64 missed by one ulp in 96 of 20,000 utilities, and `np.log` in 7 of 7,180 logsums. These use the Windows C runtime on this AVX2 CPU; NumPy's own AVX-512 code would give other bits (inferred). `np.exp` on float32 missed in 888 of 2,000 values, by up to 2 ulps; float32 `np.log` missed in 201 of 2,000. numba's `log1p` in the accessibility kernel and float16 `np.log1p` matched in every case.

The accessibility kernel (`abm/models/accessibility.py:57-69`, numba) received float64 arrays and matched a float64 sum in all 10 calls.

## 5. Interaction path: float32 products, float64 sum

Each term is `(v * coefficient).astype("float")` (`core/interaction_simulate.py:342`). The coefficient comes from iterating a float32 Series (`:289`), so it is a Python float holding the float32 value. A float32 `v` therefore gives a float32 product, rounded before widening.

| Raw dtype | Term dtype | Rows | Example |
|---|---|--:|---|
| bool | float64 | 1,033 | `@df['size_term']==0` |
| int64 | float64 | 354 | `@df['shadow_price_utility_adjustment']` |
| float32 | float32 | 308 | `@_DIST.clip(0,1)` |
| float64 | float64 | 266 | `@(...).apply(np.log1p)` |
| int32 | float64 | 41 | `workplace_in_cbd * start` |
| int8 | float64 | 24 | `@(_is_shopping) * df.start` |

The running sum starts as float64 zeros (`:237`) and adds terms in spec order (`:366`). Rebuilding it this way matched all 93 calls bit for bit.

## 6. Kernel and checkpoint dtypes

- Logit: utilities, probabilities, and logsums are float64 in all 315 `utils_to_probs`, 62 `eval_nl_logsums`, and 20 `eval_nl` calls. `make_choices` returns int32 positions and float64 uniforms (705 calls, no -99 choices).
- Sampling: the chooser kernel stores `prob` as float32 (`core/choosing.py:124`, again at `core/interaction_sample.py:998`), `pick_count` as uint32 (`:1000`), alternatives as int32, uniforms as float64. All 37 samples used inverse CDF; the EET and Poisson samplers were never called.
- Skims: all 22,683 lookups returned float32. Origins and destinations arrived as int64, int32, or float64, and are truncated to int (`core/skim_dictionary.py:315-316`).
- Checkpoints: households carry 15 int8 columns, `auto_ownership` int32 (int64 before the step), and `hh_work_auto_savings_ratio` float32. Persons carry six float32 columns (distance and time to work and school, `work_auto_savings`, `work_auto_savings_ratio`), 12 int8, one int16, and two categoricals. Tours carry seven categoricals; `destination`, `tdd`, `start`, `end`, and `duration` turn from integers to float64 at `joint_tour_frequency`, and `origin` at `atwork_subtour_frequency`. The cause, concatenating tours that lack those columns, is inferred. Trips carry three categoricals and float64 logsums. No float16 column reaches a checkpoint. Full lists are in `index.json` under `checkpoints`.

## 7. Sorts the port must match

From source, in code paths the run used:

- CDAP worker and child selection sorts by household and person type, then takes the first two or three (`abm/models/util/cdap.py:112`, `:125`). Multi-column `sort_values` uses `np.lexsort` (pandas `core/sorting.py:366`), which is stable, so ties keep the persons table's row order. The rank sort by household, rank, and age (`:162-168`) is stable too; ranks are then assigned by position.
- Random tie-break ordering uses one uniform per person (`cdap.py:145-147`).
- The sampler sorts each chooser's uniforms with `np.argsort` inside numba (`core/choosing.py:127`), which is not stable. Ties need equal uniforms.
- Sample dedupe keeps the first draw of each alternative (`core/interaction_sample.py:963-973`), then orders rows by chooser and alternative (`:1168`).
- Tour and trip numbering uses `cumcount` in row order after `np.repeat` (`abm/models/util/tour_frequency.py:79-89`, `abm/models/util/trip.py:225-229`); tour rows come from `stack()` over the alternatives file's column order (`tour_frequency.py:60`). Joint tour candidates are numbered the same way (`abm/models/joint_tour_participation.py:66`).
- Scheduling logsums dedupe alternatives with `drop_duplicates`, keeping first occurrences (`abm/models/util/vectorize_tour_scheduling.py:378-381`).
- Inbound probabilistic scheduling reverses column order before choosing (`abm/models/util/probabilistic_scheduling.py:145`).
- `groupby` sorts group keys by default (pandas `core/frame.py:7402`).

## 8. Order, alignment, and categoricals

- Simulate rows enter the matrix by position; annotation rows are realigned by index label (`core/util.py:484-498`). All Series results in this run already had the chooser index, so neither path was tested by a mismatch.
- `assign_in_place` updates existing columns with `df.update` and restores the old dtype only when both sides agreed (`core/util.py:319-380`). New categories are merged with `sort_categories=True` (`:359`), so category codes follow sorted labels, not first appearance.
- `make_choices` returns positions into the probability columns, so alternative column order is part of the result.
- Probabilities from the sampler are float32, and the correction factor `np.log(pick_count/prob)` is computed from that float32 value.

## What this means for the evaluator

Bit-exact utilities are not reachable with a simple summation order or a correctly rounded math library; the measured gaps (1.8e-12 absolute for utilities, one or two ulps for exp and log) sit well inside the 1e-8 + 1e-6 times reference tolerance in `plan.md`. Dtype rules are reachable and must be exact: float32 products in interaction terms, Python constants rounded to float32, float16 from `log1p` on int8, and float32 coefficients.
