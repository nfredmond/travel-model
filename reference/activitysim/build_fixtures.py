"""Generate prototype_mtc reference outputs from ActivitySim for parity tests.

Run with the pinned reference environment (see reference/setup.py):

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc

Each case runs the unmodified upstream configs with a small override file on
top. Every step's tables are kept as Parquet checkpoints, so the Rust engine
can be compared step by step. The `regress10` case repeats ActivitySim's own
regression test and checks it against the expected file in the source tree,
which proves the reference environment before anything is compared to it.
For regress10, seed0_all and seed1_all, run_activitysim_usage.py records
the original skim getter's results and verifies the boundary between the
two unlabeled sets in the upstream text report.

The `sp_*` cases turn shadow pricing on for all 5,000 households. A case may
also carry a `shadow_pricing.yaml` override (with `inherit_settings: True`,
so only the listed keys differ from the pack) and a folder of saved shadow
prices copied from another case's last iteration (the warm start). After
each shadow-pricing case the builder counts the iterations from the
per-iteration files ActivitySim writes to `output/trace`, and stops if a
location model ran only once, because a single pass proves nothing about
the iteration loop. Run the shadow-pricing cases with, for example:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases sp_seed0 sp_seed1 sp_daysim_seed0 sp_simulation_seed0 sp_warm_seed0

`sp_warm_seed0` reads its saved prices from `sp_seed0`, so `sp_seed0` must
run first (in the same call or before). The manifest keeps the entries of
cases not rerun. Concurrent partial builders must use distinct cases and
`--skip-inputs`. Each writer locks, rereads, and atomically merges the latest
manifest after its cases finish.

The `wfh_*` cases turn on the pack's work-from-home option
(`packs/mtc-tm1/options/work_from_home`). Its files are copied to
<case>/configs_option and searched between the override folder and the
example's configs, as a run searches them. A case may add a
`work_from_home.yaml` override (with `inherit_settings: True`) that sets the
target-share loop. After each case the builder reads the loop's log lines
from `output/activitysim.log` (abm/models/work_from_home.py:119-185), stops
if the loop did not end the way the case is meant to end, and records each
iteration in the manifest. Run them with:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases wfh_seed0 wfh_seed1 wfh_exhausted_seed0 wfh_plain_seed0

The `tc_*` cases turn on the pack's telecommute-frequency option
(`packs/mtc-tm1/options/telecommute_frequency`). Its files are copied to
<case>/configs_option_tc. In the `tc_wfh_*` cases the work-from-home option
is on too, with the target of `wfh_seed0`, and the option's combined folder
(`with_work_from_home`, copied to <case>/configs_option_tc_combined) is
searched first, as a run searches it:

    -c configs_override -c configs_option_tc_combined -c configs_option_tc -c configs_option -c <example>/configs

After each case the builder counts the choices in final_persons.csv and
records them in the manifest. Run them with:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases tc_wfh_seed0 tc_wfh_seed1 tc_seed0

The `veh_*` cases turn on the pack's vehicles option
(`packs/mtc-tm1/options/vehicles`). Its files are copied to
<case>/configs_option_veh. In the `veh_wfh_*` cases the work-from-home option
is on too, with the target of `wfh_seed0`, and the option's combined folder
(`with_work_from_home`, copied to <case>/configs_option_veh_combined) is
searched first. The `veh_eet_*` cases add explicit error terms. After each
case the builder counts vehicles by body and fuel type and the vehicle each
tour used, and records them in the manifest. Run them with:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases veh_seed0 veh_seed1 veh_wfh_seed0 veh_wfh_seed1 veh_eet_seed0 veh_eet_seed1

The `se_*` cases turn on the pack's school escorting option
(`packs/mtc-tm1/options/school_escorting`). Its files are copied to
<case>/configs_option_se. In the `se_wfh_*` cases the work-from-home option
is on too, with the target of `wfh_seed0`, and the option's combined folder
(`with_work_from_home`, copied to <case>/configs_option_se_combined) is
searched first. The `se_eet_*` cases add explicit error terms. ActivitySim
keeps list-valued and mixed-type columns in the tables school escorting adds,
and writes a table to a pickle when Parquet refuses one of its columns
(core/workflow/checkpoint.py:263-271); the builder writes a readable copy of
each to <case>/output/school_escorting_tables (see `normalize_side_tables`). After each case it
counts the escort bundles and trips and records them in the manifest. Run
them with:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases se_seed0 se_seed1 se_wfh_seed0 se_wfh_seed1 se_eet_seed0 se_eet_seed1

`se_none_seed0` forces the no-escorting alternative in all three stages.
ActivitySim creates empty escort tables, then stops in non-mandatory tour
scheduling on an unordered categorical comparison. The builder records
that expected stop and preserves the preceding checkpoints and side tables.

The `eet_*` cases run the pack's configs with explicit error terms on:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases eet_seed0 eet_seed1

The `sp_eet_*` cases add shadow pricing (ctramp as the pack ships it, and
the simulation method at two seeds):

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc --skip-inputs --cases sp_eet_seed0 sp_eet_simulation_seed0 sp_eet_simulation_seed1
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from importlib.metadata import version
from pathlib import Path

import numpy as np
import pandas as pd

HERE = Path(__file__).resolve().parent
EXAMPLE = HERE.parent / "upstream" / "activitysim" / "activitysim" / "examples" / "prototype_mtc"

OUTPUT_TABLES = [
    "checkpoints",
    "accessibility",
    "land_use",
    "households",
    "persons",
    "tours",
    "trips",
    "joint_tour_participants",
]

# Settings common to every case. Zone IDs stay as given (no recoding), as in
# ActivitySim's own regression test, so checkpoint tables carry real zone IDs.
COMMON = {
    "inherit_settings": True,
    "recode_pipeline_columns": False,
    "use_shadow_pricing": False,
    "chunk_size": 0,
    "chunk_training_mode": "disabled",
    "multiprocess": False,
    "sharrow": False,
    "checkpoints": True,
    "checkpoint_format": "parquet",
    "cleanup_pipeline_after_run": False,
    "want_dest_choice_sample_tables": False,
    "output_tables": {
        "h5_store": False,
        "action": "include",
        "prefix": "final_",
        "sort": True,
        "tables": OUTPUT_TABLES,
    },
}

CASES = {
    # All 5,000 example households, two seeds.
    "seed0_all": {"households_sample_size": 0, "rng_base_seed": 0},
    "seed1_all": {"households_sample_size": 0, "rng_base_seed": 1},
    # ActivitySim's own regression case: 10 sampled households, seed 0.
    "regress10": {"households_sample_size": 10, "rng_base_seed": 0},
    # Shadow pricing on, all 5,000 households. The pack's own
    # shadow_pricing.yaml: ctramp, MAX_ITERATIONS 10, size tables not scaled.
    # Unscaled desired sizes (jobs and enrollment) far exceed the 5,000
    # households' workers and students, so the fit test fails every pass and
    # the loop runs all 10 iterations.
    "sp_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    "sp_seed1": {"households_sample_size": 0, "rng_base_seed": 1, "use_shadow_pricing": True},
    # The daysim method, with size tables scaled to the choosers so modeled
    # and desired sizes are comparable.
    "sp_daysim_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # The simulation method (closes over-assigned zones and redraws a sample
    # of their choosers), with targets taken from land use columns.
    "sp_simulation_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # Warm start: ctramp from the shadow prices sp_seed0 ended with.
    "sp_warm_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # ctramp with size tables scaled to the choosers: the shadow pricing
    # settings a real run uses. With 5,000 households the pack's 5 percent
    # tolerance is never met, so all 10 iterations run.
    "sp_scaled_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # ctramp and daysim that converge before the last iteration (thresholds
    # picked from trial runs), so a True fit test is on record for both.
    "sp_ctramp_converge_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    "sp_daysim_converge_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # The simulation method with a TARGET_THRESHOLD above five zones' jobs.
    "sp_simulation_threshold_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # Size table scaling only (the run stops after initialize_households),
    # with university size terms cut so their total is below 1.
    "size_guard_seed0": {
        "households_sample_size": 0,
        "rng_base_seed": 0,
        "use_shadow_pricing": True,
        "models": ["initialize_landuse", "initialize_households"],
    },
    # Input columns a real run carries and the example does not.
    "access_dist_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "sampled_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    # Households chosen so some steps have no choosers, with the shadow
    # pricing settings a real run uses.
    "one_person_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    "no_workers_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    "no_students_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    "dorm_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_shadow_pricing": True},
    # A 10-household sample with shadow pricing asked for: ActivitySim warns
    # that ctramp needs a full run and runs location choice without it.
    "sample10_sp_seed0": {"households_sample_size": 10, "rng_base_seed": 0, "use_shadow_pricing": True},
    # The work-from-home option with a target share (see WORK_FROM_HOME).
    "wfh_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "wfh_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    "wfh_exhausted_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    # The option as the pack ships it: no target, one simulation.
    "wfh_plain_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    # The telecommute-frequency option with the work-from-home option and
    # its target (see TELECOMMUTE), two seeds; and alone.
    "tc_wfh_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "tc_wfh_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    "tc_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    # The vehicles option (see VEHICLES): alone at two seeds, with the
    # work-from-home option and its target at two seeds, and with explicit
    # error terms at two seeds.
    "veh_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "veh_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    "veh_wfh_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "veh_wfh_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    "veh_eet_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_explicit_error_terms": True},
    "veh_eet_seed1": {"households_sample_size": 0, "rng_base_seed": 1, "use_explicit_error_terms": True},
    # The school escorting option (see SCHOOL_ESCORTING): alone at two
    # seeds, with the work-from-home option and its target at two seeds, and
    # with explicit error terms at two seeds.
    "se_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "se_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    "se_wfh_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "se_wfh_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    # The regional app changes one expression. Keep the unmodified cases above
    # so a regression in the reference implementation stays visible.
    "se_regional_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    "se_regional_seed1": {"households_sample_size": 0, "rng_base_seed": 1},
    "se_regional_eet_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_explicit_error_terms": True},
    "se_eet_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_explicit_error_terms": True},
    "se_eet_seed1": {"households_sample_size": 0, "rng_base_seed": 1, "use_explicit_error_terms": True},
    # Force the valid no-escorting alternative at all three stages.
    "se_none_seed0": {"households_sample_size": 0, "rng_base_seed": 0},
    # Explicit error terms (use_explicit_error_terms, added in ActivitySim
    # 1.6, core/configuration/top.py:784-795): choices by drawn Gumbel error
    # terms instead of one uniform draw against cumulative probabilities.
    # sample_method is left unset, so location sampling uses `poisson`
    # (top.py:797-805).
    "eet_seed0": {"households_sample_size": 0, "rng_base_seed": 0, "use_explicit_error_terms": True},
    "eet_seed1": {"households_sample_size": 0, "rng_base_seed": 1, "use_explicit_error_terms": True},
    # Explicit error terms with shadow pricing: the pack's ctramp settings,
    # and the simulation method (the one a real run uses) at two seeds. With
    # the setting on, location choice resets each chooser's random offsets
    # before every pass after the first, and the simulation method draws the
    # persons to re-run from a channel of its own
    # (abm/models/location_choice.py:1074-1085,
    # abm/tables/shadow_pricing.py:705-741, :944-956).
    "sp_eet_seed0": {
        "households_sample_size": 0,
        "rng_base_seed": 0,
        "use_shadow_pricing": True,
        "use_explicit_error_terms": True,
    },
    "sp_eet_simulation_seed0": {
        "households_sample_size": 0,
        "rng_base_seed": 0,
        "use_shadow_pricing": True,
        "use_explicit_error_terms": True,
    },
    "sp_eet_simulation_seed1": {
        "households_sample_size": 0,
        "rng_base_seed": 1,
        "use_shadow_pricing": True,
        "use_explicit_error_terms": True,
    },
}

# The pack's work-from-home option folder. Its settings.yaml adds
# work_from_home to the model list; its other files are the component's
# configs and the CDAP files that keep a worker at home off mandatory tours.
WFH_OPTION = HERE.parent.parent / "packs" / "mtc-tm1" / "options" / "work_from_home"
WFH_OPTION_FILES = sorted(p.name for p in WFH_OPTION.glob("*") if p.suffix in (".csv", ".yaml"))

# Work-from-home cases: the work_from_home.yaml override (None for the
# option as shipped) and how the target-share loop must end: "converged"
# (inside the tolerance after two or more iterations), "exhausted" (every
# iteration outside the tolerance), or "single" (no target, one pass).
# 0.198 is the share of Chittenden County, Vermont workers who worked from
# home in ACS 2020-2024 table B08301. The tolerances and iteration counts
# were picked so each case ends the way it is meant to.
#
# A case that sets a target runs ActivitySim through run_activitysim_wfh.py,
# which types WORK_FROM_HOME_COEFFICIENT_CONSTANT as the coefficient name the
# loop looks up (ActivitySim 1.6.0 declares it a float and so rejects every
# setting that would run the loop; see that file). Nothing else changes.
WFH_TARGET = 0.198
WFH_RUNNER = HERE / "run_activitysim_wfh.py"
WORK_FROM_HOME = {
    "wfh_seed0": (
        {
            "WORK_FROM_HOME_ITERATIONS": 10,
            "WORK_FROM_HOME_TARGET_PERCENT": WFH_TARGET,
            "WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE": 0.01,
            "WORK_FROM_HOME_COEFFICIENT_CONSTANT": "coef_work_from_home_constant",
        },
        "converged",
    ),
    "wfh_seed1": (
        {
            "WORK_FROM_HOME_ITERATIONS": 10,
            "WORK_FROM_HOME_TARGET_PERCENT": WFH_TARGET,
            "WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE": 0.01,
            "WORK_FROM_HOME_COEFFICIENT_CONSTANT": "coef_work_from_home_constant",
        },
        "converged",
    ),
    "wfh_exhausted_seed0": (
        {
            "WORK_FROM_HOME_ITERATIONS": 3,
            "WORK_FROM_HOME_TARGET_PERCENT": WFH_TARGET,
            "WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE": 0.0,
            "WORK_FROM_HOME_COEFFICIENT_CONSTANT": "coef_work_from_home_constant",
        },
        "exhausted",
    ),
    "wfh_plain_seed0": (None, "single"),
}
SE_REGIONAL = ("se_regional_seed0", "se_regional_seed1", "se_regional_eet_seed0")
for _case in ("tc_wfh_seed0", "tc_wfh_seed1", "veh_wfh_seed0", "veh_wfh_seed1", "se_wfh_seed0", "se_wfh_seed1", *SE_REGIONAL):
    WORK_FROM_HOME[_case] = WORK_FROM_HOME["wfh_seed0"]

# The pack's telecommute-frequency option folder and the folder it adds in
# front of every option folder when the work-from-home option is on too.
TC_OPTION = HERE.parent.parent / "packs" / "mtc-tm1" / "options" / "telecommute_frequency"
TC_OPTION_FILES = sorted(p.name for p in TC_OPTION.glob("*") if p.suffix in (".csv", ".yaml"))
TC_COMBINED = TC_OPTION / "with_work_from_home"
TC_COMBINED_FILES = sorted(p.name for p in TC_COMBINED.glob("*") if p.suffix in (".csv", ".yaml"))
# Telecommute cases: whether the work-from-home option is on too.
TELECOMMUTE = {"tc_wfh_seed0": True, "tc_wfh_seed1": True, "tc_seed0": False}

# The pack's vehicles option folder (vehicle_type_choice and
# vehicle_allocation from prototype_mtc_extended, and the mode choice files
# that read the allocated vehicle's operating cost) and the folder it adds in
# front of every option folder when the work-from-home option is on too.
VEH_OPTION = HERE.parent.parent / "packs" / "mtc-tm1" / "options" / "vehicles"
VEH_OPTION_FILES = sorted(p.name for p in VEH_OPTION.glob("*") if p.suffix in (".csv", ".yaml"))
VEH_COMBINED = VEH_OPTION / "with_work_from_home"
VEH_COMBINED_FILES = sorted(p.name for p in VEH_COMBINED.glob("*") if p.suffix in (".csv", ".yaml"))
# Vehicle cases: whether the work-from-home option is on too.
VEHICLES = {
    "veh_seed0": False,
    "veh_seed1": False,
    "veh_wfh_seed0": True,
    "veh_wfh_seed1": True,
    "veh_eet_seed0": False,
    "veh_eet_seed1": False,
}

# The pack's school escorting option folder (school_escorting from
# prototype_mtc_extended, and the files of later steps that keep the escort
# tours and trips it schedules) and the folder it adds in front of every
# option folder when the work-from-home option is on too.
SE_OPTION = HERE.parent.parent / "packs" / "mtc-tm1" / "options" / "school_escorting"
SE_OPTION_FILES = sorted(p.name for p in SE_OPTION.glob("*") if p.suffix in (".csv", ".yaml"))
SE_COMBINED = SE_OPTION / "with_work_from_home"
SE_COMBINED_FILES = sorted(p.name for p in SE_COMBINED.glob("*") if p.suffix in (".csv", ".yaml"))
# School escorting cases: whether the work-from-home option is on too.
SCHOOL_ESCORTING = {
    **{case: True for case in SE_REGIONAL},
    "se_seed0": False,
    "se_seed1": False,
    "se_wfh_seed0": True,
    "se_wfh_seed1": True,
    "se_eet_seed0": False,
    "se_eet_seed1": False,
    "se_none_seed0": False,
}

# The targets of the simulation method, as in prototype_mtc_extended. Segments
# sharing a target are combined (all four income segments share total
# employment).
SIMULATION_TARGETS = {
    "workplace_segmentation_targets": {
        "work_low": "TOTEMP",
        "work_med": "TOTEMP",
        "work_high": "TOTEMP",
        "work_veryhigh": "TOTEMP",
    },
    "school_segmentation_targets": {
        "university": "COLLFTE",
        "highschool": "HSENROLL",
        "gradeschool": "AGE0519",
    },
}

# shadow_pricing.yaml overrides. inherit_settings fills every other key from
# the pack's file.
SHADOW_PRICING = {
    "sp_daysim_seed0": {
        "SHADOW_PRICE_METHOD": "daysim",
        "SCALE_SIZE_TABLE": True,
    },
    "sp_simulation_seed0": {
        "SHADOW_PRICE_METHOD": "simulation",
        # Segments sharing a target are combined (all four income segments
        # share total employment), as in prototype_mtc_extended.
        "workplace_segmentation_targets": {
            "work_low": "TOTEMP",
            "work_med": "TOTEMP",
            "work_high": "TOTEMP",
            "work_veryhigh": "TOTEMP",
        },
        "school_segmentation_targets": {
            "university": "COLLFTE",
            "highschool": "HSENROLL",
            "gradeschool": "AGE0519",
        },
    },
    "sp_warm_seed0": {
        # Iterate from the loaded prices instead of the pack's single pass.
        "MAX_ITERATIONS_SAVED": 3,
    },
    "sp_scaled_seed0": {"SCALE_SIZE_TABLE": True},
    "sp_ctramp_converge_seed0": {
        # Half damping, and a fit test loose enough to pass: school on
        # iteration 2, workplace on iteration 4.
        "SCALE_SIZE_TABLE": True,
        "DAMPING_FACTOR": 0.5,
        "SIZE_THRESHOLD": 20,
        "PERCENT_TOLERANCE": 30,
        "FAIL_THRESHOLD": 4,
    },
    "sp_daysim_converge_seed0": {
        # An absolute tolerance that binds for desired sizes above 50, and a
        # fit test that passes: school on iteration 6, workplace on iteration 7.
        "SHADOW_PRICE_METHOD": "daysim",
        "SCALE_SIZE_TABLE": True,
        "DAYSIM_ABSOLUTE_TOLERANCE": 5,
        "SIZE_THRESHOLD": 20,
        "PERCENT_TOLERANCE": 40,
        "FAIL_THRESHOLD": 1,
    },
    "sp_simulation_threshold_seed0": {
        # Five zones have 5,000 jobs or fewer, so the threshold exempts them
        # from the workplace fit test and from resampling. Every school
        # target is below it, so school passes on its first iteration.
        "SHADOW_PRICE_METHOD": "simulation",
        "TARGET_THRESHOLD": 5000,
        **SIMULATION_TARGETS,
    },
    "size_guard_seed0": {"SCALE_SIZE_TABLE": True},
    "sp_eet_simulation_seed0": {"SHADOW_PRICE_METHOD": "simulation", **SIMULATION_TARGETS},
    "sp_eet_simulation_seed1": {"SHADOW_PRICE_METHOD": "simulation", **SIMULATION_TARGETS},
    "one_person_seed0": {"SCALE_SIZE_TABLE": True},
    "no_workers_seed0": {"SCALE_SIZE_TABLE": True},
    "no_students_seed0": {"SCALE_SIZE_TABLE": True},
    "dorm_seed0": {"SCALE_SIZE_TABLE": True},
}

# Warm-start cases: the case whose last-iteration shadow prices are copied to
# <case>/data_saved/<SAVED_SHADOW_PRICE_TABLE_NAME> as a second data folder.
SAVED_PRICES_FROM = {"sp_warm_seed0": "sp_seed0"}

# model_selector -> SAVED_SHADOW_PRICE_TABLE_NAME in the pack's location settings.
SAVED_PRICE_FILES = {"workplace": "workplace_shadow_prices.csv", "school": "school_shadow_prices.csv"}

# Cases about the shadow pricing loop: each location model must run at least
# this many iterations (2 unless listed), or the case proves nothing about it.
MUST_ITERATE = [c for c in CASES if c.startswith("sp_")]
MIN_ITERATIONS = {"sp_simulation_threshold_seed0": {"school": 1}}

# Input columns a case keeps beyond the example's keep_columns.
KEEP_COLUMNS = {
    "access_dist_seed0": {"land_use": ["access_dist_transit"]},
    "sampled_seed0": {"households": ["sample_rate"]},
}


def input_table_list(extra: dict[str, list[str]]) -> list:
    """The example's input_table_list with more kept columns. An override
    replaces a settings list whole, so the list is restated."""
    import yaml

    settings = yaml.safe_load((EXAMPLE / "configs" / "settings.yaml").read_text(encoding="utf-8"))
    tables = settings["input_table_list"]
    for table in tables:
        table["keep_columns"] = list(table["keep_columns"]) + extra.get(table["tablename"], [])
    return tables


def read_rows(path: Path) -> tuple[list[str], list[list[str]]]:
    with open(path, newline="", encoding="utf-8") as f:
        rows = list(csv.reader(f))
    return rows[0], rows[1:]


def write_rows(path: Path, header: list[str], rows: list[list[str]]) -> None:
    with open(path, "w", newline="", encoding="utf-8") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(header)
        writer.writerows(rows)


def keep_households(data: Path, keep, sample_rate: str | None = None) -> dict:
    """Write households.csv and persons.csv holding only the households
    `keep(household, its persons)` accepts. Rows are copied as text, in file
    order, with no value changed; `sample_rate` adds that column to
    households with one value."""
    hh_head, hh = read_rows(EXAMPLE / "data" / "households.csv")
    pp_head, pp = read_rows(EXAMPLE / "data" / "persons.csv")
    members: dict[str, list[dict]] = {}
    for row in pp:
        person = dict(zip(pp_head, row))
        members.setdefault(person["household_id"], []).append(person)
    hh_id = hh_head.index("HHID")
    kept = [row for row in hh if keep(dict(zip(hh_head, row)), members.get(row[hh_id], []))]
    ids = {row[hh_id] for row in kept}
    persons = [row for row in pp if row[pp_head.index("household_id")] in ids]
    if sample_rate is not None:
        hh_head = hh_head + ["sample_rate"]
        kept = [row + [sample_rate] for row in kept]
    write_rows(data / "households.csv", hh_head, kept)
    write_rows(data / "persons.csv", pp_head, persons)
    return {"households": len(kept), "persons": len(persons)}


def is_student(person: dict) -> bool:
    """annotate_persons.csv: university students, school and driving-age
    children, anyone 5 or younger, and part-time workers, non-workers, and
    retirees whose pstudent says they attend school."""
    ptype = int(person["ptype"])
    if ptype in (3, 6, 7, 8) or int(person["age"]) <= 5:
        return True
    return ptype != 1 and int(person["pstudent"]) in (1, 2)


def is_worker(person: dict) -> bool:
    return int(person["pemploy"]) in (1, 2)


def add_access_distance(data: Path) -> dict:
    """land_use.csv with an access_dist_transit column (miles to transit):
    0 in every fifth zone, where walk to transit is then unavailable, and
    0.10 to 0.40 elsewhere."""
    head, rows = read_rows(EXAMPLE / "data" / "land_use.csv")
    taz = head.index("TAZ")
    out = []
    for row in rows:
        zone = int(row[taz])
        miles = 0.0 if zone % 5 == 0 else round(0.1 + 0.05 * (zone % 7), 2)
        out.append(row + [repr(miles)])
    write_rows(data / "land_use.csv", head + ["access_dist_transit"], out)
    return {"land_use": len(out), "zones_without_walk_access": sum(1 for r in out if r[-1] == "0.0")}


# Cases with changed inputs: the files are written to <case>/data, which the
# run searches before the example's data folder. Only rows are dropped and
# columns added; no value of the example is changed.
INPUT_VARIANTS = {
    "access_dist_seed0": add_access_distance,
    # Two households in five, with the share drawn as their sample_rate, as a
    # sampled iteration of a real run writes them.
    "sampled_seed0": lambda data: keep_households(data, lambda h, ps: int(h["HHID"]) % 5 < 2, sample_rate="0.4"),
    "one_person_seed0": lambda data: keep_households(data, lambda h, ps: len(ps) == 1),
    "no_workers_seed0": lambda data: keep_households(data, lambda h, ps: not any(is_worker(p) for p in ps)),
    "no_students_seed0": lambda data: keep_households(data, lambda h, ps: not any(is_student(p) for p in ps)),
    # One person, a university student who does not work: a dormitory.
    "dorm_seed0": lambda data: keep_households(
        data, lambda h, ps: len(ps) == 1 and int(ps[0]["ptype"]) == 3 and not is_worker(ps[0])
    ),
}


def scale_size_terms(override: Path, selector: str, segment: str, factor: float) -> None:
    """destination_choice_size_terms.csv with one segment's coefficients
    multiplied by `factor`; every other line is copied."""
    lines = (EXAMPLE / "configs" / "destination_choice_size_terms.csv").read_text(encoding="utf-8").splitlines()
    out = []
    for line in lines:
        fields = line.split(",")
        if fields[:2] == [selector, segment]:
            fields = fields[:2] + [repr(float(x) * factor) for x in fields[2:]]
        out.append(",".join(fields))
    (override / "destination_choice_size_terms.csv").write_text("\n".join(out) + "\n", encoding="utf-8")


# Cases ActivitySim itself does not finish, and the step it stops in. Three
# of its kernels assert that they are given at least one chooser
# (simple_simulate, core/simulate.py:1861; simple_simulate_logsums, :2191;
# interaction_simulate, core/interaction_simulate.py:1048), and some steps
# call them without first checking. With no worker, free_parking stops; with
# no household of two or more persons, joint_tour_frequency stops. The
# checkpoints written before the stop are kept: they are the reference for
# the steps that ran, and the stop itself is what the engine must repeat.
EXPECTED_STOP = {
    "dorm_seed0": "free_parking",
    "no_workers_seed0": "free_parking",
    "one_person_seed0": "joint_tour_frequency",
    # Upstream's empty escort-tour object columns become unordered
    # categoricals in scheduling's interaction frame; comparisons fail.
    "se_none_seed0": "non_mandatory_tour_scheduling",
}


def describe_stop(log: Path, output: Path) -> dict:
    """Where ActivitySim stopped: the model step in the last traceback, the
    error and the line that raised it, and the last checkpoint written."""
    lines = log.read_text(encoding="utf-8", errors="replace").splitlines()
    frames = [i for i, line in enumerate(lines) if line.lstrip().startswith('File "')]
    if not frames:
        raise SystemExit(f"{log}: the run failed without a traceback")
    last = frames[-1]
    frame = re.search(r'File "(.*?)", line (\d+), in (\w+)', lines[last])
    step = None
    for i in reversed(frames):
        m = re.search(r'abm[\\/]models[\\/]\w+\.py", line \d+, in (\w+)', lines[i])
        if m:
            step = m.group(1)
            break
    source = Path(frame.group(1))
    checkpoints = pd.read_parquet(output / "pipeline.parquetpipeline" / "checkpoints.parquet")
    return {
        "step": step,
        "error": lines[last + 2].strip(),
        "raised_at": f"{source.parent.name}/{source.name}:{frame.group(2)}",
        "function": frame.group(3),
        "statement": lines[last + 1].strip(),
        "last_checkpoint": str(checkpoints["checkpoint_name"].iloc[-1]),
    }


# Config files a case overrides besides the two settings files.
CONFIG_FILES = {
    # University size terms total 7,853 in the example; cut to 0.785, below
    # the 1 that add_size_tables takes as the least total to scale by.
    "size_guard_seed0": lambda override: scale_size_terms(override, "school", "university", 1e-4),
}


def trace_iterations(output: Path, selector: str, what: str = "modeled_size") -> dict[int, Path]:
    """The per-iteration trace files ActivitySim wrote for a model:
    `shadow_price_<selector>_<what>_<iteration>-<run id>.csv`, by iteration."""
    found = {}
    prefix = f"shadow_price_{selector}_{what}_"
    for path in (output / "trace").glob(f"{prefix}*.csv"):
        stem = path.stem[len(prefix):]
        it = stem.split("-")[0]
        if it.isdigit():
            if int(it) in found:
                raise SystemExit(f"{output}: two trace files for {selector} {what} iteration {it}")
            found[int(it)] = path
    return found


def copy_saved_prices(out: Path, name: str) -> Path | None:
    source = SAVED_PRICES_FROM.get(name)
    if source is None:
        return None
    src_output = out / source / "output"
    saved = out / name / "data_saved"
    saved.mkdir(parents=True)
    for selector, file_name in SAVED_PRICE_FILES.items():
        files = trace_iterations(src_output, selector, "shadow_prices")
        if not files:
            raise SystemExit(f"{name}: run {source} first; it has no {selector} shadow price trace files")
        last = max(files)
        shutil.copy2(files[last], saved / file_name)
        print(f"{name}: {file_name} from {source} iteration {last}", flush=True)
    return saved


def write_yaml(settings: dict, path: Path) -> None:
    import yaml

    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(yaml.safe_dump(settings, sort_keys=False), encoding="utf-8")


WFH_RUNNING = re.compile(r"Running work_from_home with (\d+) persons iteration (\d+)$")
WFH_SHARE = re.compile(
    r"Running work_from_home iteration (\d+) choosers (\d+) current percent (\S+) target percent (\S+)"
)
WFH_CONVERGED = re.compile(r"Running work_from_home iteration (\d+) converged with coefficient (\S+)")
WFH_NEW_COEF = re.compile(r"Running work_from_home iteration (\d+) new coefficient for next iteration (\S+)")


def work_from_home_log(log: Path, expect: str) -> dict:
    """The target-share loop as ActivitySim logged it
    (abm/models/work_from_home.py:119-185): each iteration's chooser count
    and, with a target, its share working from home and the constant it
    moves to, as the log prints them (%f, six decimals). Stops unless the
    loop ended as `expect` says."""
    runs, shares, converged, new_coef = [], [], [], []
    for line in log.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.rstrip()
        if m := WFH_RUNNING.search(line):
            runs.append({"iteration": int(m.group(2)), "choosers": int(m.group(1))})
        elif m := WFH_SHARE.search(line):
            shares.append((int(m.group(1)), int(m.group(2)), m.group(3), m.group(4)))
        elif m := WFH_CONVERGED.search(line):
            converged.append((int(m.group(1)), m.group(2)))
        elif m := WFH_NEW_COEF.search(line):
            new_coef.append((int(m.group(1)), m.group(2)))
    if not runs or [r["iteration"] for r in runs] != list(range(len(runs))):
        raise SystemExit(f"{log}: work_from_home iterations are not 0..n: {runs}")
    iterations = []
    for r in runs:
        it = dict(r)
        for i, n, share, target in shares:
            if i == r["iteration"]:
                if n != r["choosers"]:
                    raise SystemExit(f"{log}: iteration {i} counts {n} filtered choosers of {r['choosers']}")
                it.update(current_percent=share, target_percent=target)
        for i, c in new_coef:
            if i == r["iteration"]:
                it["new_coefficient"] = c
        for i, c in converged:
            if i == r["iteration"]:
                it["converged_with_coefficient"] = c
        iterations.append(it)
    n = len(runs)
    if expect == "single":
        ok = n == 1 and not shares and not converged and not new_coef
    elif expect == "converged":
        ok = n >= 2 and [i for i, _ in converged] == [n - 1] and len(new_coef) == n - 1 and len(shares) == n
    elif expect == "exhausted":
        ok = n >= 2 and not converged and len(new_coef) == n and len(shares) == n
    else:
        raise SystemExit(f"unknown expectation {expect}")
    if not ok:
        raise SystemExit(f"{log}: the work_from_home loop did not end as '{expect}': {iterations}")
    return {"ends": expect, "iterations": iterations}


def vehicle_summary(pipeline: Path) -> dict:
    """What the vehicle steps chose, from the last checkpoint: vehicles by
    body type and by fuel type, the allocation of each occupancy level, and
    the vehicle each tour used. Stops unless every body type and fuel type
    was chosen and some tours use a household vehicle and some the
    non-household one, so the case exercises both."""
    checkpoints = pd.read_parquet(pipeline / "checkpoints.parquet")
    last = checkpoints.iloc[-1]
    vehicles = pd.read_parquet(pipeline / "vehicles" / f"{last['vehicles']}.parquet")
    tours = pd.read_parquet(pipeline / "tours" / f"{last['tours']}.parquet")
    parts = vehicles["vehicle_type"].astype(str).str.split("_")
    body = parts.str[0].value_counts().sort_index()
    fuel = parts.str[2].value_counts().sort_index()
    out = {
        "counts": {
            "vehicles": int(len(vehicles)),
            "body_type": {k: int(v) for k, v in body.items()},
            "fuel_type": {k: int(v) for k, v in fuel.items()},
        }
    }
    for col in [c for c in tours.columns if c.startswith("vehicle_occup_")] + ["selected_vehicle"]:
        s = tours[col].astype(object)
        out["counts"][col] = {
            "household_vehicle": int((s.notna() & (s != "non_hh_veh")).sum()),
            "non_hh_veh": int((s == "non_hh_veh").sum()),
            "none": int(s.isna().sum()),
        }
    if len(body) < 5 or len(fuel) < 5:
        raise SystemExit(f"{pipeline}: not every body and fuel type was chosen: {out}")
    sel = out["counts"].get("selected_vehicle")
    if not sel or sel["household_vehicle"] == 0 or sel["non_hh_veh"] == 0:
        raise SystemExit(f"{pipeline}: tours do not use both household and non-household vehicles: {out}")
    return out


# The tables school escorting adds. ActivitySim keeps list-valued and
# mixed-type object columns in them, which the Rust tests cannot read as is.
SE_SIDE_TABLES = ["escort_bundles", "school_escort_tours", "school_escort_trips"]


def normalize_side_tables(pipeline: Path, dest: Path) -> list[str]:
    """Write a readable copy of every saved version of the school escorting
    tables to dest/<table>/<checkpoint>.parquet. ActivitySim's own files
    stay as written: Parquet, or a pickle when Parquet refused a column
    (core/workflow/checkpoint.py:263-271). In the copy, a column of lists or
    arrays (the bundles' child orders) becomes strings of the values joined
    by '_'; an object column of mixed types whose values are all numbers or
    text that reads as a number (the escort trips' zones, some from
    `str.split`, some from the home zone) becomes float64; an object column
    with no value becomes float64 NaN; any other mixed column becomes
    strings. Missing values stay missing, and the index is kept. Returns the
    files written."""
    if dest.exists():
        shutil.rmtree(dest)
    done = []

    def missing(v):
        return v is None or v is pd.NA or (isinstance(v, float) and np.isnan(v))

    def number(v):
        try:
            return float(v)
        except (TypeError, ValueError):
            return None

    for table in SE_SIDE_TABLES:
        for f in sorted((pipeline / table).glob("*")):
            if f.name.endswith(".pickle.gz"):
                df = pd.read_pickle(f)
                checkpoint = f.name[: -len(".pickle.gz")]
            elif f.suffix == ".parquet":
                df = pd.read_parquet(f)
                checkpoint = f.stem
            else:
                continue
            for c in df.columns:
                if df[c].dtype != object:
                    continue
                vals = df[c].tolist()
                present = [v for v in vals if not missing(v)]
                if any(isinstance(v, (list, tuple, np.ndarray)) for v in present):
                    df[c] = [None if missing(v) else "_".join(str(int(x)) for x in v) for v in vals]
                elif not present:
                    df[c] = np.full(len(vals), np.nan)
                elif len({type(v) for v in present}) > 1:
                    if all(not isinstance(v, bool) and number(v) is not None for v in present):
                        df[c] = np.array([np.nan if missing(v) else number(v) for v in vals], dtype="float64")
                    else:
                        df[c] = [None if missing(v) else str(v) for v in vals]
            out = dest / table / f"{checkpoint}.parquet"
            out.parent.mkdir(parents=True, exist_ok=True)
            df.to_parquet(out)
            done.append(f"{table}/{checkpoint}.parquet from {f.name}")
    return done


def school_escort_summary(pipeline: Path, *, expect_empty: bool = False) -> dict:
    """What school escorting chose, from the last checkpoint: households
    escorting in each stage, bundles by direction, escort type, and
    chauffeur number, children escorted, pure escort tours, and escort trips
    by direction. Requires both directions and escort types, or confirms
    zero escort choices and trips when expect_empty is set."""
    checkpoints = pd.read_parquet(pipeline / "checkpoints.parquet")
    last = checkpoints.iloc[-1]
    hh = pd.read_parquet(pipeline / "households" / f"{last['households']}.parquet")
    bundles = pd.read_parquet(pipeline / "escort_bundles" / f"{last['escort_bundles']}.parquet")
    tours = pd.read_parquet(pipeline / "tours" / f"{last['tours']}.parquet")
    trips_path = pipeline / "trips" / f"{last.get('trips', '')}.parquet"
    if expect_empty and not trips_path.exists():
        trips = pd.DataFrame({"school_escort_direction": pd.Series(dtype=object)})
    else:
        trips = pd.read_parquet(trips_path)
    out = {"households_escorting": {}}
    for stage in ("outbound", "inbound", "outbound_cond"):
        out["households_escorting"][stage] = int((hh[f"school_escorting_{stage}"] > 1).sum())
    key = (
        bundles["school_escort_direction"].astype(str)
        + " "
        + bundles["escort_type"].astype(str)
        + " chauffeur "
        + bundles["chauf_num"].astype(str)
    )
    out["bundles"] = {k: int(v) for k, v in key.value_counts().sort_index().items()}
    out["children_escorted"] = int(bundles["num_escortees"].astype(int).sum())
    escort = tours["tour_type"].astype(str) == "escort"
    pe = escort & (
        (tours["school_esc_outbound"].astype(object) == "pure_escort")
        | (tours["school_esc_inbound"].astype(object) == "pure_escort")
    )
    out["pure_escort_tours"] = int(pe.sum())
    se = trips[trips["school_escort_direction"].notna()]
    out["school_escort_trips"] = {
        direction: int((se["school_escort_direction"] == direction).sum())
        for direction in ("inbound", "outbound")
    }
    if expect_empty:
        if len(bundles) or len(se) or any(out["households_escorting"].values()):
            raise SystemExit(f"{pipeline}: expected no escorting: {out}")
    elif len({k.split()[0] for k in out["bundles"]}) < 2 or len({k.split()[1] for k in out["bundles"]}) < 2:
        raise SystemExit(f"{pipeline}: bundles lack a direction or an escort type: {out}")
    return out


def run_case(name: str, out: Path) -> dict:
    case_dir = out / name
    if case_dir.exists():
        shutil.rmtree(case_dir)
    override = case_dir / "configs_override"
    settings = {**COMMON, **CASES[name]}
    if name in KEEP_COLUMNS:
        settings["input_table_list"] = input_table_list(KEEP_COLUMNS[name])
    write_yaml(settings, override / "settings.yaml")
    if name in SHADOW_PRICING:
        write_yaml({"inherit_settings": True, **SHADOW_PRICING[name]}, override / "shadow_pricing.yaml")
    if name in CONFIG_FILES:
        CONFIG_FILES[name](override)
    if name == "se_none_seed0":
        # -10000 underflows exp to zero for every bundle alternative.
        # Keep all alternatives and upstream consistency checks intact.
        for stage in ("outbound", "inbound", "outbound_cond"):
            (override / f"school_escorting_{stage}.csv").write_text(
                "Description,Expression,coefficient\nno escorting,nbundles > 0,-10000\n",
                encoding="utf-8",
            )
    option = None
    tc_dirs = []
    veh_dirs = []
    if name in VEHICLES:
        if VEHICLES[name] != (name in WORK_FROM_HOME):
            raise SystemExit(f"{name}: VEHICLES and WORK_FROM_HOME disagree on the work-from-home option")
        if VEHICLES[name]:
            combined = case_dir / "configs_option_veh_combined"
            combined.mkdir(parents=True)
            for f in VEH_COMBINED_FILES:
                shutil.copy2(VEH_COMBINED / f, combined / f)
            veh_dirs.append(combined)
        veh = case_dir / "configs_option_veh"
        veh.mkdir(parents=True)
        for f in VEH_OPTION_FILES:
            shutil.copy2(VEH_OPTION / f, veh / f)
        veh_dirs.append(veh)
    se_dirs = []
    if name in SCHOOL_ESCORTING:
        if SCHOOL_ESCORTING[name] != (name in WORK_FROM_HOME):
            raise SystemExit(f"{name}: SCHOOL_ESCORTING and WORK_FROM_HOME disagree on the work-from-home option")
        if SCHOOL_ESCORTING[name]:
            combined = case_dir / "configs_option_se_combined"
            combined.mkdir(parents=True)
            for f in SE_COMBINED_FILES:
                shutil.copy2(SE_COMBINED / f, combined / f)
            se_dirs.append(combined)
        se = case_dir / "configs_option_se"
        se.mkdir(parents=True)
        for f in SE_OPTION_FILES:
            shutil.copy2(SE_OPTION / f, se / f)
        se_dirs.append(se)
        if name in SE_REGIONAL:
            # An empty list splits into [''] upstream, so every unescorted
            # trip is barred from driving alone. Use zero for an empty list.
            filename = "trip_mode_choice_annotate_trips_preprocessor.csv"
            orig = (se / filename).read_text(encoding="utf-8")
            old = "num_escortees,df.escort_participants.fillna('').apply(lambda x: len(x.split('_')))"
            new = (
                "_participant_count,df.escort_participants.fillna('').apply(lambda x: len(x.split('_')))\n"
                ''',num_escortees,"np.where(df.escort_participants.fillna('') == '', 0, _participant_count)"'''
            )
            if orig.count(old) != 1:
                raise ValueError("expected exactly one school escort passenger count")
            (override / filename).write_text(orig.replace(old, new), encoding="utf-8", newline="\n")
    if name in TELECOMMUTE:
        if TELECOMMUTE[name] != (name in WORK_FROM_HOME):
            raise SystemExit(f"{name}: TELECOMMUTE and WORK_FROM_HOME disagree on the work-from-home option")
        if TELECOMMUTE[name]:
            combined = case_dir / "configs_option_tc_combined"
            combined.mkdir(parents=True)
            for f in TC_COMBINED_FILES:
                shutil.copy2(TC_COMBINED / f, combined / f)
            tc_dirs.append(combined)
        tc = case_dir / "configs_option_tc"
        tc.mkdir(parents=True)
        for f in TC_OPTION_FILES:
            shutil.copy2(TC_OPTION / f, tc / f)
        tc_dirs.append(tc)
    if name in WORK_FROM_HOME:
        option = case_dir / "configs_option"
        option.mkdir(parents=True)
        for f in WFH_OPTION_FILES:
            shutil.copy2(WFH_OPTION / f, option / f)
        wfh_override, _ = WORK_FROM_HOME[name]
        if wfh_override is not None:
            write_yaml({"inherit_settings": True, **wfh_override}, override / "work_from_home.yaml")
    saved = copy_saved_prices(out, name)
    data = None
    inputs = None
    if name in INPUT_VARIANTS:
        data = case_dir / "data"
        data.mkdir(parents=True)
        inputs = INPUT_VARIANTS[name](data)
        print(f"{name}: inputs {inputs}", flush=True)
    output = case_dir / "output"
    output.mkdir(parents=True)

    wfh_target = name in WORK_FROM_HOME and WORK_FROM_HOME[name][0] is not None
    observe_usage = name in ("regress10", "seed0_all", "seed1_all")
    if observe_usage:
        runner = [str(HERE / "run_activitysim_usage.py")]
    elif wfh_target:
        runner = [str(WFH_RUNNER)]
    else:
        runner = ["-m", "activitysim"]
    cmd = [
        sys.executable,
        *runner,
        "run",
        "-c",
        str(override),
    ]
    for d in tc_dirs + veh_dirs + se_dirs:
        # The telecommute, vehicles, or school escorting option's folders,
        # before the work-from-home folder.
        cmd += ["-c", str(d)]
    if option is not None:
        # The option folder, searched after the case's overrides and before
        # the example's configs, as a run searches it.
        cmd += ["-c", str(option)]
    cmd += ["-c", str(EXAMPLE / "configs")]
    if data is not None:
        # The first data folder that has a file wins.
        cmd += ["-d", str(data)]
    cmd += ["-d", str(EXAMPLE / "data")]
    if saved is not None:
        cmd += ["-d", str(saved)]
    cmd += ["-o", str(output)]
    print("+", " ".join(cmd), flush=True)
    start = time.time()
    with open(case_dir / "run.log", "w", encoding="utf-8") as log:
        done = subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT, text=True)
    elapsed = time.time() - start
    stop = None
    if done.returncode != 0:
        tail = (case_dir / "run.log").read_text(encoding="utf-8", errors="replace")[-3000:]
        if name not in EXPECTED_STOP:
            raise SystemExit(f"case {name} failed with exit code {done.returncode}\n{tail}")
        stop = describe_stop(case_dir / "run.log", output)
        if stop["step"] != EXPECTED_STOP[name]:
            raise SystemExit(f"case {name}: expected a stop in {EXPECTED_STOP[name]}, found {stop}\n{tail}")
        print(f"{name}: ActivitySim stops: {stop}", flush=True)
    elif name in EXPECTED_STOP:
        raise SystemExit(f"case {name}: expected ActivitySim to stop in {EXPECTED_STOP[name]}, and it finished")

    counts = {}
    for table in OUTPUT_TABLES:
        path = output / f"final_{table}.csv"
        if path.exists():
            counts[table] = int(sum(1 for _ in open(path, encoding="utf-8")) - 1)
    print(f"{name}: {elapsed:.0f} s, rows {counts}", flush=True)
    result = {"settings": CASES[name], "seconds": round(elapsed, 1), "rows": counts}
    if observe_usage:
        observed = json.loads((output / "skim_sets.json").read_text(encoding="utf-8"))
        result["skim_groups"] = {k: len(v) for k, v in observed.items()}
    if name in SHADOW_PRICING:
        result["shadow_pricing_override"] = SHADOW_PRICING[name]
    if name in SAVED_PRICES_FROM:
        result["saved_shadow_prices_from"] = SAVED_PRICES_FROM[name]
    if stop is not None:
        result["activitysim_stops"] = stop
    if inputs is not None:
        result["inputs"] = inputs
    if name in KEEP_COLUMNS:
        result["keep_columns_added"] = KEEP_COLUMNS[name]
    if name in WORK_FROM_HOME:
        wfh_override, expect = WORK_FROM_HOME[name]
        loop = work_from_home_log(output / "activitysim.log", expect)
        print(f"{name}: work_from_home {loop}", flush=True)
        result["work_from_home"] = {
            "option_files": WFH_OPTION_FILES,
            "override": wfh_override,
            "runner": WFH_RUNNER.name if wfh_override is not None else "python -m activitysim",
            **loop,
        }
    if name in TELECOMMUTE:
        persons = pd.read_csv(output / "final_persons.csv", keep_default_na=False)
        counts_tc = {str(k): int(v) for k, v in persons["telecommute_frequency"].value_counts().sort_index().items()}
        print(f"{name}: telecommute_frequency {counts_tc}", flush=True)
        if len([k for k in counts_tc if k]) < 4:
            raise SystemExit(f"{name}: not every telecommute alternative was chosen: {counts_tc}")
        result["telecommute_frequency"] = {
            "option_files": TC_OPTION_FILES,
            "combined_files": TC_COMBINED_FILES if TELECOMMUTE[name] else [],
            "with_work_from_home": TELECOMMUTE[name],
            "choices": counts_tc,
        }
    if name in VEHICLES:
        result["vehicles"] = vehicle_summary(output / "pipeline.parquetpipeline")
        result["vehicles"].update(
            option_files=VEH_OPTION_FILES,
            combined_files=VEH_COMBINED_FILES if VEHICLES[name] else [],
            with_work_from_home=VEHICLES[name],
        )
        print(f"{name}: vehicles {result['vehicles']['counts']}", flush=True)
    if name in SCHOOL_ESCORTING:
        pipeline = output / "pipeline.parquetpipeline"
        rewritten = normalize_side_tables(pipeline, output / "school_escorting_tables")
        print(f"{name}: school escorting tables {rewritten}", flush=True)
        result["school_escorting"] = school_escort_summary(pipeline, expect_empty=name == "se_none_seed0")
        result["school_escorting"].update(
            empty_passenger_list_counts_as_zero=name in SE_REGIONAL,
            option_files=SE_OPTION_FILES,
            combined_files=SE_COMBINED_FILES if SCHOOL_ESCORTING[name] else [],
            with_work_from_home=SCHOOL_ESCORTING[name],
            side_tables=rewritten,
        )
        print(f"{name}: school escorting {result['school_escorting']}", flush=True)
    if name in CONFIG_FILES:
        result["config_files_overridden"] = sorted(
            p.name for p in override.iterdir() if p.name not in ("settings.yaml", "shadow_pricing.yaml")
        )
    if CASES[name].get("use_shadow_pricing"):
        iterations = {}
        for selector in SAVED_PRICE_FILES:
            its = sorted(trace_iterations(output, selector))
            if its != list(range(1, len(its) + 1)):
                raise SystemExit(f"{name}: {selector} trace iterations are not 1..n: {its}")
            if not its and name not in MUST_ITERATE:
                # The model did not run (a shortened model list).
                continue
            iterations[selector] = len(its)
            need = MIN_ITERATIONS.get(name, {}).get(selector, 2) if name in MUST_ITERATE else 1
            if len(its) < need:
                raise SystemExit(
                    f"{name}: {selector} shadow pricing ran {len(its)} iteration(s), fewer than the {need} the case needs"
                )
        print(f"{name}: shadow pricing iterations {iterations}", flush=True)
        result["shadow_pricing_iterations"] = iterations
    return result


def check_regression(out: Path) -> dict:
    """Compare the regress10 trips with the expected file shipped in ActivitySim's source tree."""
    expected = pd.read_csv(EXAMPLE / "test" / "regress" / "final_trips.csv")
    actual = pd.read_csv(out / "regress10" / "output" / "final_trips.csv")
    pd.testing.assert_frame_equal(actual[expected.columns], expected, check_dtype=False)
    print(f"regress10 matches ActivitySim's expected final_trips.csv ({len(expected)} trips)", flush=True)
    return {"expected_file": "examples/prototype_mtc/test/regress/final_trips.csv", "trips": int(len(expected)), "matches": True}


def export_inputs(out: Path) -> dict:
    """Copy the input tables and convert the OMX skims to Parquet, so the Rust tests need no HDF5."""
    import openmatrix as omx
    import pyarrow as pa
    import pyarrow.parquet as pq

    inputs = out / "inputs"
    if inputs.exists():
        shutil.rmtree(inputs)
    inputs.mkdir(parents=True)
    for name in ["households.csv", "persons.csv", "land_use.csv", "override_hh_ids.csv"]:
        shutil.copy2(EXAMPLE / "data" / name, inputs / name)

    with omx.open_file(str(EXAMPLE / "data" / "skims.omx"), "r") as f:
        names = sorted(f.list_matrices())
        shape = tuple(int(s) for s in f.shape())
        mappings = {m: [int(v) for v in f.mapping(m).keys()] for m in f.list_mappings()}
        n_o, n_d = shape
        columns = {
            "origin_index": np.repeat(np.arange(n_o, dtype=np.int32), n_d),
            "destination_index": np.tile(np.arange(n_d, dtype=np.int32), n_o),
        }
        dtypes = set()
        for name in names:
            values = np.asarray(f[name])
            dtypes.add(str(values.dtype))
            columns[name] = values.reshape(-1)
    pq.write_table(pa.table(columns), inputs / "skims.parquet", compression="zstd")
    meta = {"shape": list(shape), "matrices": len(names), "file_dtypes": sorted(dtypes), "mappings": mappings}
    (inputs / "skims.json").write_text(json.dumps(meta, indent=1), encoding="utf-8")
    print(f"skims: {len(names)} matrices, shape {shape}, dtypes {sorted(dtypes)}", flush=True)
    return meta


def read_manifest(path: Path) -> dict:
    """Read existing metadata, failing before any replacement if it is damaged."""
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}
    manifest = json.loads(text)
    if not isinstance(manifest, dict) or not isinstance(manifest.get("cases", {}), dict):
        raise ValueError(f"{path}: manifest and cases must be JSON objects")
    return manifest


@contextmanager
def manifest_lock(path: Path, *, timeout: float = 60):
    """Serialize cooperating writers. A crashed writer's lock needs manual review."""
    lock = path.with_name(path.name + ".lock")
    deadline = time.monotonic() + timeout
    while True:
        try:
            handle = lock.open("x", encoding="utf-8")
        except FileExistsError:
            if time.monotonic() >= deadline:
                raise TimeoutError(f"{lock}: manifest update locked; check the writer before removing its lock")
            time.sleep(0.05)
        else:
            break
    try:
        with handle:
            handle.write(f"pid={os.getpid()}\n")
        yield
    finally:
        lock.unlink()


def merge_manifest(path: Path, updates: dict) -> dict:
    """Merge completed work into the latest manifest under a short write lock.

    Only rerun cases and explicitly supplied metadata change. The temporary
    file stays beside the destination so os.replace publishes one complete file.
    Concurrent builders must use distinct cases and --skip-inputs.
    """
    with manifest_lock(path):
        latest = read_manifest(path)
        merged = {**latest, **updates, "cases": {**latest.get("cases", {}), **updates.get("cases", {})}}
        temporary = None
        try:
            with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent,
                                             prefix=".manifest-", suffix=".tmp", delete=False) as stream:
                temporary = Path(stream.name)
                json.dump(merged, stream, indent=1)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, path)
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)
        return merged


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--cases", nargs="*", default=list(CASES), choices=list(CASES))
    parser.add_argument(
        "--skip-inputs",
        action="store_true",
        help="keep the existing inputs folder (and its skims entry in the manifest) instead of exporting it again",
    )
    args = parser.parse_args()
    out: Path = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)

    manifest_path = out / "manifest.json"
    previous = read_manifest(manifest_path)
    if args.skip_inputs:
        if "skims" not in previous:
            raise SystemExit("--skip-inputs needs a manifest from an earlier full export")
    else:
        skims = export_inputs(out)
        skims_meta = {k: v for k, v in skims.items() if k != "mappings"}
    # Accumulate only this invocation's work. Read other cases again at commit.
    results = {}
    for name in args.cases:
        results[name] = run_case(name, out)

    manifest = {
        "tool": "activitysim",
        "example": "prototype_mtc",
        "versions": {p: version(p) for p in ["activitysim", "numpy", "pandas", "numexpr", "numba", "sharrow", "pyarrow"]},
        "python": sys.version.split()[0],
        "platform": platform.platform(),
        "machine": platform.machine(),
        "common_settings": COMMON,
        "cases": results,
    }
    if "regress10" in args.cases:
        manifest["upstream_regression_check"] = check_regression(out)
    if not args.skip_inputs:
        manifest["skims"] = skims_meta
    merge_manifest(manifest_path, manifest)
    print(f"wrote fixtures to {out}")


if __name__ == "__main__":
    main()
