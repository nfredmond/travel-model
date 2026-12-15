# Work-from-home option

This folder adds ActivitySim's `work_from_home` model to the MTC Travel Model One pack. It is off by default. A run turns it on by searching this folder after its own override folder and before `configs/`, as `activitysim run -c <run overrides> -c options/work_from_home -c configs` does.

The model decides, for each worker, whether the worker works from home on the modeled day. A worker at home has `workplace_zone_id` set to -1, makes no work tour, and gets no free-parking choice. Without the option, every worker in `prototype_mtc` goes to a workplace, so commute trips are overstated wherever people work from home.

## Source and license

All files come from ActivitySim v1.6.0, commit `8ca6741c83e44e70fbfe718cb91066dece989805`, or are written for this option. ActivitySim's examples are under the BSD 3-Clause License, copyright Zephyr Foundation; the text is in `LICENSE.txt`. `pack.json` lists each file with its upstream path and what changed, and a test in `crates/tm-abm/tests/pack_integrity.rs` checks every copied file against the pinned commit.

| File | From | Change |
|---|---|---|
| `settings.yaml` | written for the option | `prototype_mtc`'s model list with `work_from_home` after `workplace_location`, where `prototype_mwcog` and `production_semcog` run it. `inherit_settings: True` takes every other setting from the pack. |
| `work_from_home.yaml` | `examples/prototype_mwcog/configs/work_from_home.yaml` | Two preprocessors instead of one (the `SEX` file below, then MWCOG's); `WORK_FROM_HOME_CHOOSER_FILTER: is_worker` added; comments rewritten. |
| `work_from_home.csv` | `examples/prototype_mwcog/configs/work_from_home.csv` | none |
| `work_from_home_coeffs.csv` | `examples/prototype_mwcog/configs/work_from_home_coeffs.csv` | none |
| `work_from_home_annotate_persons_preprocessor.csv` | `examples/prototype_mwcog/configs/work_from_home_annotate_persons_preprocessor.csv` | none |
| `work_from_home_annotate_persons_sex.csv` | written for the option | `SEX = df.sex`. MWCOG's files read `SEX`; `prototype_mtc` persons carry `sex`. |
| `cdap_indiv_and_hhsize1.csv` | `examples/prototype_mtc/configs/cdap_indiv_and_hhsize1.csv` | Trailing blank line removed; lines 65 and 66 of MWCOG's `cdap_indiv_and_hhsize1.csv` appended. They give full- and part-time workers at home a utility of -999 for the mandatory pattern. |
| `cdap_fixed_relative_proportions.csv` | `examples/production_semcog/configs/cdap_fixed_relative_proportions.csv` | none. This is MTC's table with full- and part-time workers split by `work_from_home`; workers at home get no mandatory share, and their other two shares are rescaled to sum to 1. It covers household members past the fifth. |

## Why MWCOG's files

MWCOG and SEMCOG ship the same coefficients. SEMCOG adds a second constant (`coef_calibration_p2`, -0.6284, labeled "Phase2 calibration temp") and puts its household terms in the utility file. MWCOG keeps those terms in an annotate-persons preprocessor, so this option exercises the preprocessor code. When a run sets a target share, the loop re-solves the work-from-home constant, so the regional constant would not survive anyway.

## Setting the share from local data

The model alone puts 8.0 percent of `prototype_mtc`'s workers at home (347 of 4,361 at seed 0, in the `wfh_seed0` reference run). To match a region, a run writes `work_from_home.yaml` in its override folder:

```yaml
inherit_settings: True
WORK_FROM_HOME_ITERATIONS: 10
WORK_FROM_HOME_TARGET_PERCENT: 0.198        # the region's share, as a fraction
WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE: 0.005
WORK_FROM_HOME_COEFFICIENT_CONSTANT: coef_work_from_home_constant
```

Each pass simulates every worker, counts the share at home, and adds `ln(target / share)` to the constant until the share is within the tolerance or the passes run out. The last pass's choices stand either way, and the run reports which happened.

ActivitySim 1.6.0 declares `WORK_FROM_HOME_COEFFICIENT_CONSTANT` a number but looks it up as a coefficient name (`abm/models/work_from_home.py:42` and `:168-179`; its documentation, `docs/dev-guide/components/work_from_home.md`, calls the setting "the name of the coefficient to adjust"), so ActivitySim itself rejects these settings. The engine reads the setting as a name. The reference runs that prove the loop change only that declaration (`reference/activitysim/run_activitysim_wfh.py`).

## What the results mean

The coefficients ship with ActivitySim's MWCOG and SEMCOG examples; upstream does not say which survey they were estimated from ([VERIFY: survey, region, and year]). They are uncalibrated for any region this pack runs. With a target, the share at home matches the region's, but which workers stay home still follows MWCOG's coefficients. The model decides whether a worker works from home on the whole day; it does not model part-day telecommuting.
