"""Export the trip matrices ActivitySim wrote (OMX, which is HDF5) to Parquet.

Run with the pinned reference environment after build_fixtures.py:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/export_trip_matrices.py --fixtures fixtures/prototype_mtc

The Rust side has no HDF5 reader by design. For each fixture case this reads
the existing `output/trips_*.omx` files (it does not rerun the model and does
not change any existing fixture file) and writes, under
`<case>/trip_matrices/`:

- `<stem>.parquet`: one row per origin-destination cell in row-major order,
  with `origin` and `destination` (zone IDs from the file's zone mapping)
  and one float64 column per matrix, in the order the OMX file lists them;
- `<stem>.json`: the source file, the zone mapping's name and its zone IDs in
  matrix order, the shape, and the matrix names in file order.

HDF5 lists matrices sorted by name, so the order write_trip_matrices created
them in is not recoverable from the file.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np
import openmatrix as omx
import pandas as pd

# Every fixture case ActivitySim ran to the end. (size_guard_seed0 stops
# after initialize_households by its model list, and dorm_seed0,
# no_workers_seed0, and one_person_seed0 are populations ActivitySim does
# not finish; none of them writes trip matrices.)
CASES = [
    "seed0_all",
    "seed1_all",
    "regress10",
    "sp_seed0",
    "sp_seed1",
    "sp_daysim_seed0",
    "sp_simulation_seed0",
    "sp_warm_seed0",
    "sp_scaled_seed0",
    "sp_ctramp_converge_seed0",
    "sp_daysim_converge_seed0",
    "sp_simulation_threshold_seed0",
    "sample10_sp_seed0",
    "access_dist_seed0",
    "sampled_seed0",
    "no_students_seed0",
    "eet_seed0",
    "eet_seed1",
    "sp_eet_seed0",
    "sp_eet_simulation_seed0",
    "sp_eet_simulation_seed1",
]


def export_file(omx_path: Path, out_dir: Path) -> dict:
    f = omx.open_file(str(omx_path), "r")
    try:
        shape = tuple(int(x) for x in f.shape())
        names = list(f.list_matrices())
        mappings = list(f.list_mappings())
        if len(mappings) != 1:
            raise SystemExit(f"{omx_path}: expected one zone mapping, found {mappings}")
        mapping_name = mappings[0]
        mapping = f.mapping(mapping_name)  # zone ID -> matrix position
        zones = [None] * len(mapping)
        for zone, pos in mapping.items():
            zones[int(pos)] = int(zone)
        if any(z is None for z in zones) or shape != (len(zones), len(zones)):
            raise SystemExit(f"{omx_path}: zone mapping does not cover the matrix shape")
        n = len(zones)
        zone_arr = np.asarray(zones, dtype=np.int64)
        frame = pd.DataFrame(
            {
                "origin": np.repeat(zone_arr, n),
                "destination": np.tile(zone_arr, n),
            }
        )
        for name in names:
            data = np.asarray(f[name], dtype=np.float64)
            if data.shape != (n, n):
                raise SystemExit(f"{omx_path}: matrix {name} has shape {data.shape}")
            frame[name] = data.reshape(-1)
    finally:
        f.close()
    out_dir.mkdir(parents=True, exist_ok=True)
    stem = omx_path.stem
    frame.to_parquet(out_dir / f"{stem}.parquet", index=False)
    meta = {
        "source_file": omx_path.name,
        "mapping_name": mapping_name,
        "zones": zones,
        "shape": list(shape),
        "matrices": names,
    }
    (out_dir / f"{stem}.json").write_text(json.dumps(meta, indent=1) + "\n", encoding="utf-8")
    return meta


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--fixtures", default="fixtures/prototype_mtc", type=Path)
    parser.add_argument("--cases", nargs="*", default=CASES)
    args = parser.parse_args()
    for case in args.cases:
        output = args.fixtures / case / "output"
        files = sorted(output.glob("trips_*.omx"))
        if not files:
            raise SystemExit(f"{output}: no trips_*.omx files")
        out_dir = args.fixtures / case / "trip_matrices"
        for path in files:
            meta = export_file(path, out_dir)
            print(
                f"{case}/{path.name}: {len(meta['matrices'])} matrices, "
                f"{len(meta['zones'])} zones -> {out_dir / (path.stem + '.parquet')}"
            )


if __name__ == "__main__":
    main()
