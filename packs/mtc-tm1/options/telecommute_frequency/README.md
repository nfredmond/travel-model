# Telecommute-frequency option

This folder adds ActivitySim's `telecommute_frequency` model to the MTC Travel Model One pack. It is off by default. A run turns it on by searching this folder after its own override folder and before `configs/`, as `activitysim run -c <run overrides> -c options/telecommute_frequency -c configs` does.

The model decides, for each worker with a workplace, how many days a week the worker telecommutes: none, 1 day, 2 to 3 days, or 4 days. It runs after `free_parking` and before CDAP, where ActivitySim's MWCOG and SEMCOG examples run it. Workers without a workplace, including workers the work-from-home option keeps at home, get `""`.

The choice is a weekly habit, not a statement about the modeled day. It changes the modeled day through three later models:

- CDAP: telecommuters lean toward the non-mandatory and home patterns (MWCOG's three rows).
- Non-mandatory tour frequency: full-time and part-time workers and university students who telecommute make more or fewer non-mandatory tours (MWCOG's six rows).
- Stop frequency: on a day without a work tour, a telecommuter's non-mandatory tours make fewer stops (MWCOG's 18 rows, three per purpose, with the change described below).

## Source and license

All files come from ActivitySim v1.6.0, commit `8ca6741c83e44e70fbfe718cb91066dece989805`, or are written for this option. ActivitySim's examples are under the BSD 3-Clause License, copyright Zephyr Foundation; the text is in `LICENSE.txt`. `pack.json` lists each file with its upstream path and what changed, and a test in `crates/tm-abm/tests/pack_integrity.rs` rebuilds every derived file from the pinned commit and checks it byte for byte.

| File | From | Change |
|---|---|---|
| `settings.yaml` | written for the option | `prototype_mtc`'s model list with `telecommute_frequency` after `free_parking`. `inherit_settings: True` takes every other setting from the pack. |
| `telecommute_frequency.yaml` | `prototype_mwcog/configs/telecommute_frequency.yaml` | Preprocessor added; comments rewritten. |
| `telecommute_frequency.csv`, `telecommute_frequency_coeffs.csv` | `prototype_mwcog/configs/` | none |
| `telecommute_frequency_annotate_persons_preprocessor.csv` | written for the option | `SEX`, `has_young_children`, and `has_children_6_to_12`, which MWCOG's spec reads and `prototype_mtc` persons lack. |
| `annotate_households.csv` | `prototype_mtc/configs/annotate_households.csv` | MWCOG's line 26 appended: `num_children_6_to_12`. |
| `cdap_indiv_and_hhsize1.csv` | `prototype_mtc/configs/` | Trailing blank line removed; MWCOG's lines 61 to 63 appended. |
| `non_mandatory_tour_frequency.csv` and the `PTYPE_FULL`, `PTYPE_PART`, `PTYPE_UNIVERSITY` coefficient files | `prototype_mtc/configs/` | MWCOG's six rows (lines 218 to 223) and their coefficients appended. |
| `stop_frequency_<purpose>.csv` and `stop_frequency_coefficients_<purpose>.csv`, for eatout, escort, othdiscr, othmaint, shopping, and social | `prototype_mtc/configs/` | MWCOG's three rows per purpose, with the missing Description field restored, and their 45 coefficients appended. |
| `with_work_from_home/settings.yaml` | written for the option | The model list with both `work_from_home` and `telecommute_frequency`. |
| `with_work_from_home/cdap_indiv_and_hhsize1.csv` | `prototype_mtc/configs/` | MWCOG's telecommute rows (61 to 63) and work-from-home rows (65 and 66), in MWCOG's order. |

## Why MWCOG's files

MWCOG and SEMCOG ship the same telecommute coefficients apart from the calibration constants. SEMCOG's spec reads `naics_category`, an industry column `prototype_mtc` persons do not have, and SEMCOG adds rows downstream to CDAP only. MWCOG's spec reads columns this pack has or can derive in three lines, and MWCOG also adds rows to non-mandatory tour frequency and stop frequency. MWCOG's occupation rows are commented out in its own spec and stay that way here.

## With the work-from-home option

Both options change `settings.yaml` (the model list) and `cdap_indiv_and_hhsize1.csv`. With both on, the run searches `with_work_from_home/` first, then this folder, then `options/work_from_home`, then `configs/`. `Pack::option_dirs` returns the folders in that order and refuses the pair if the combined folder is missing.

## The stop frequency rows

MWCOG's telecommute rows in its stop frequency specs have 18 fields against the header's 19: the Description field is missing, so each expression sits in the Description column and the Expression column is empty. ActivitySim 1.6.0 drops spec rows with an empty Expression (`activitysim/core/simulate.py:179`), so in MWCOG's own runs these rows never apply. This option restores the field. The coefficient names confirm the intended alignment: `coef_telecommute1_k` falls on alternative k, and its value depends only on that alternative's total stops (1 stop: -0.126; 2 or 3: -0.301; 4 or more: -0.611). The consequence: telecommuters' stops respond in this option and do not in MWCOG's runs. Removing the six stop frequency files and their coefficient files from this folder returns MWCOG's behavior.

## What the results mean

The coefficients ship with ActivitySim's MWCOG and SEMCOG examples; upstream does not say which survey they were estimated from ([VERIFY: survey, region, and year]). They are uncalibrated for any region this pack runs, and MWCOG's calibration constants were set for the Washington region. The income terms break at 60, 100, and 150 thousand dollars, while this pack's incomes are in year-2000 dollars; MWCOG's dollar year is not stated ([VERIFY: dollar year of MWCOG's income terms]). The American Community Survey counts workers who usually work at home but not the days others telecommute, so no ACS table can set this model's shares. With both options on in `prototype_mtc` at seed 0, 597 of 3,499 workers with a workplace telecommute one or more days a week (the `tc_wfh_seed0` reference run).
