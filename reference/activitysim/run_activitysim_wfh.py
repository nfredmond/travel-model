"""Run ActivitySim 1.6.0 as `python -m activitysim` does, with one settings
type changed so the work-from-home target-share loop can be configured.

Usage (the arguments are those of `python -m activitysim`):

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/run_activitysim_wfh.py run -c ... -d ... -o ...

Why. `WorkFromHomeSettings.WORK_FROM_HOME_COEFFICIENT_CONSTANT` is declared a
float (abm/models/work_from_home.py:42), but the loop uses it as the name of
a coefficient: `coefficients_df.value[iterations_coefficient_constant]`
(:168, :177, :179), where the index holds the coefficient names from the
coefficients file. A name fails the settings check ("Input should be a valid
number"); a number passes it and then fails the lookup with a KeyError. So
in 1.6.0 no settings file can turn the loop on.

What changes. This script declares a subclass whose only difference is that
field, typed `str | None`, and puts it where ActivitySim looks the class up:
the module global the step reads (work_from_home.py:74) and the settings
checker's table (abm/models/settings_checker.py:294-297). The loop, the
coefficient arithmetic, the random draws, and every other step run as
shipped. Nothing in the upstream clone is edited.

The thread settings are those of activitysim/__main__.py:22-29, set before
any numerical library is imported, as there.
"""

from __future__ import annotations

import os
import sys


def main() -> None:
    if "--fast" not in sys.argv:
        for name in (
            "MKL_NUM_THREADS",
            "OMP_NUM_THREADS",
            "OPENBLAS_NUM_THREADS",
            "NUMBA_NUM_THREADS",
            "VECLIB_MAXIMUM_THREADS",
            "NUMEXPR_NUM_THREADS",
        ):
            os.environ[name] = "1"

    from activitysim.abm.models import settings_checker
    from activitysim.abm.models import work_from_home as wfh

    shipped = wfh.WorkFromHomeSettings
    field = shipped.model_fields["WORK_FROM_HOME_COEFFICIENT_CONSTANT"]
    if field.annotation is not float:
        raise SystemExit(
            f"WORK_FROM_HOME_COEFFICIENT_CONSTANT is typed {field.annotation!r}, not float; "
            "this patch was written for ActivitySim 1.6.0 and is no longer needed or no longer right"
        )

    class WorkFromHomeSettings(shipped):
        WORK_FROM_HOME_COEFFICIENT_CONSTANT: str | None = None
        """The coefficient the target-share loop adjusts, by name."""

    WorkFromHomeSettings.__name__ = shipped.__name__
    WorkFromHomeSettings.__qualname__ = shipped.__qualname__
    entry = settings_checker.CHECKER_SETTINGS["work_from_home"]
    if entry["settings_cls"] is not shipped:
        raise SystemExit("the settings checker does not use WorkFromHomeSettings for work_from_home")
    wfh.WorkFromHomeSettings = WorkFromHomeSettings
    entry["settings_cls"] = WorkFromHomeSettings

    sys.argv[0] = "activitysim"
    from activitysim.cli.main import main as cli_main

    cli_main()


if __name__ == "__main__":
    main()
