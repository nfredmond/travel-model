"""Record the group boundary missing from ActivitySim 1.6.0 skim_usage.txt.

Use only from build_fixtures.py. core/steps/output.py:48-62 prints two
sets without a separator. Observe the original getter's two return values
at that step. Never change lookup requests, ordering or the returned set.
"""
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch


def main() -> None:
    output = Path(sys.argv[sys.argv.index("-o") + 1])
    # As in activitysim/__main__.py, set thread limits before importing NumPy.
    if "--fast" not in sys.argv:
        for name in (
            "MKL_NUM_THREADS", "OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS",
            "NUMBA_NUM_THREADS", "VECLIB_MAXIMUM_THREADS", "NUMEXPR_NUM_THREADS",
        ):
            os.environ[name] = "1"

    from activitysim.core.skim_dictionary import SkimDict
    from activitysim.cli.main import main as cli_main

    original = SkimDict.get_skim_usage
    calls = []

    def observe(skims):
        result = original(skims)
        unused = set(skims.skim_info.base_keys).difference(result)
        calls.append({"used": sorted(map(str, result)), "unused": sorted(map(str, unused))})
        return result

    sys.argv[0] = "activitysim"
    with patch.object(SkimDict, "get_skim_usage", observe):
        try:
            cli_main()
        except SystemExit as e:
            if e.code not in (None, 0):
                raise
    if len(calls) != 2 or calls[0] != calls[1]:
        raise RuntimeError("Expected the two matching get_skim_usage calls from track_skim_usage")
    groups = calls[0]
    usage = (output / "skim_usage.txt").read_text().splitlines()
    split = 2 + len(groups["used"])
    if (usage[:2] != ["", "### skim_dict usage"]
            or sorted(usage[2:split]) != groups["used"]
            or sorted(usage[split:]) != groups["unused"]):
        raise RuntimeError("ActivitySim skim_usage.txt differs from the observed key sets")
    (output / "skim_sets.json").write_text(json.dumps(groups, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
