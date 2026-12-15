"""Generate random-number fixtures for the tm-core parity tests.

Run with the pinned ActivitySim reference environment (NumPy 2.2.6), after
`build_fixtures.py` has produced fixtures/prototype_mtc/seed0_all:

    reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_rng_fixtures.py --out fixtures/rng

Every 64-bit float is written twice: `bits`, the IEEE 754 bit pattern as 16
hex digits (what the Rust tests compare), and `value`, Python's shortest
round-trip repr (for people reading the file).

Files written:

- mt19937_raw.csv: raw 32-bit MT19937 outputs after NumPy's legacy seeding.
- uniforms.csv: `RandomState(seed).rand()` after skipping `skip` doubles.
- array_seed_uniforms.csv: uniforms from array seeds, including the global
  stream seed `[base_seed, hash32(step)]` of every prototype_mtc step.
- numpy_scripts.csv and numpy_script_values.csv: sequences of RandomState
  calls (normal, lognormal, uniform, reseed, permutation, choice) and their
  results, to exercise the cached second normal and the shuffle.
- household_sample.csv, households_file_order.csv, override_hh_ids.csv: the
  household sampling that yields ActivitySim's regression-test households.
- hash32.csv: `hash32` of the channel names and every prototype_mtc step.
- streams_calls.csv, streams_inputs.csv, streams_values.csv: realistic
  sequences of calls on the real `activitysim.core.random.Random` class with
  real IDs from the seed-0 run, and every result.
"""

from __future__ import annotations

import argparse
import json
import struct
import tempfile
from importlib.metadata import version
from pathlib import Path

import numpy as np
import pandas as pd

from activitysim.core import assign, workflow
from activitysim.core.random import Random, hash32

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
EXAMPLE = HERE.parent / "upstream" / "activitysim" / "activitysim" / "examples" / "prototype_mtc"
SEED0 = ROOT / "fixtures" / "prototype_mtc" / "seed0_all" / "output"

U32_MAX = 2**32 - 1


def bits(x: float) -> str:
    return "%016x" % struct.unpack("<Q", struct.pack("<d", float(x)))[0]


def model_steps() -> list[str]:
    import yaml

    settings = yaml.safe_load((EXAMPLE / "configs" / "settings.yaml").read_text(encoding="utf-8"))
    return list(settings["models"])


# ---------------------------------------------------------------- raw NumPy


def write_mt19937_raw(out: Path) -> None:
    rows = []
    int_seeds = [0, 1, 5489, 2**31 - 1, 2**31, U32_MAX]
    array_seeds = [[0x123, 0x234, 0x345, 0x456], [0, hash32("sample_households")], list(range(700))]
    for seed in int_seeds:
        bg = np.random.MT19937()
        bg._legacy_seeding(seed)
        for k, v in enumerate(bg.random_raw(1300)):
            rows.append(("int", str(seed), k, int(v)))
    for seed in array_seeds:
        bg = np.random.MT19937()
        bg._legacy_seeding(seed)
        for k, v in enumerate(bg.random_raw(1300)):
            rows.append(("array", ";".join(map(str, seed)), k, int(v)))
    pd.DataFrame(rows, columns=["seed_kind", "seed", "k", "u32"]).to_csv(out / "mt19937_raw.csv", index=False)


def write_uniforms(out: Path) -> None:
    seeds = [0, 1, 2, 3, 42, 5489, 123456789, 2**31 - 1, 2**31, 2**32 - 3, 2**32 - 2, U32_MAX]
    skips = [0, 1, 2, 311, 312, 313, 623, 624, 1000, 4999]
    rows = []
    for seed in seeds:
        for skip in skips:
            rs = np.random.RandomState(seed)
            if skip:
                rs.rand(skip)
            for k, v in enumerate(rs.rand(5)):
                rows.append((seed, skip, k, bits(v), repr(float(v))))
    pd.DataFrame(rows, columns=["seed", "skip", "k", "bits", "value"]).to_csv(out / "uniforms.csv", index=False)


def write_array_seed_uniforms(out: Path) -> None:
    cases = []
    for base in (0, 1):
        for step in model_steps():
            cases.append((f"global base{base} {step}", [base, hash32(step)], 0, 3))
    cases += [
        ("one element", [0], 0, 5),
        ("max element", [U32_MAX], 0, 5),
        ("max pair", [U32_MAX, U32_MAX], 0, 5),
        ("three elements", [1, 2, 3], 0, 5),
        ("reference key", [0x123, 0x234, 0x345, 0x456], 0, 5),
        ("700 elements", list(range(700)), 0, 5),
        ("700 elements skip", list(range(700)), 1000, 5),
        ("sample_households base0 skip", [0, hash32("sample_households")], 313, 5),
    ]
    rows = []
    for name, seed, skip, n in cases:
        rs = np.random.RandomState(seed)
        if skip:
            rs.rand(skip)
        for k, v in enumerate(rs.rand(n)):
            rows.append((name, ";".join(map(str, seed)), skip, k, bits(v), repr(float(v))))
    pd.DataFrame(rows, columns=["case", "seed", "skip", "k", "bits", "value"]).to_csv(
        out / "array_seed_uniforms.csv", index=False
    )


def run_script(rs: np.random.RandomState, script: str):
    """Run a script of RandomState calls. Ops are separated by '|', arguments by ':'.

    rand:n            rand(n)                               -> uniform
    std:n             standard_normal(n)                    -> normal
    normal:loc:scale  normal(loc, scale) with size=None      -> normal
    normal:loc:scale:n normal(loc, scale, size=n)           -> normal
    lognormal:m:s     lognormal(m, s) with size=None         -> lognormal
    lognormal:m:s:n   lognormal(m, s, size=n)               -> lognormal
    seed:s            seed(s)
    perm:n            permutation(n)                        -> int
    choice:pop:size   choice(pop, size, replace=False)      -> int
    choice_arr:pop:size  choice(np.arange(pop), size, replace=False) -> int
    """
    out = []
    for op_index, op in enumerate(script.split("|")):
        name, *args = op.split(":")
        if name == "rand":
            vals, kind = rs.rand(int(args[0])), "uniform"
        elif name == "std":
            vals, kind = rs.standard_normal(int(args[0])), "normal"
        elif name in ("normal", "lognormal"):
            f = rs.normal if name == "normal" else rs.lognormal
            a, b = float(args[0]), float(args[1])
            vals = [f(a, b)] if len(args) == 2 else f(a, b, size=int(args[2]))
            kind = name
        elif name == "seed":
            rs.seed(int(args[0]))
            continue
        elif name == "perm":
            vals, kind = rs.permutation(int(args[0])), "int"
        elif name == "choice":
            vals, kind = rs.choice(int(args[0]), int(args[1]), replace=False), "int"
        elif name == "choice_arr":
            vals, kind = rs.choice(np.arange(int(args[0])), int(args[1]), replace=False), "int"
        else:
            raise ValueError(op)
        for k, v in enumerate(np.asarray(vals).ravel()):
            out.append((op_index, k, kind, v))
    return out


def write_numpy_scripts(out: Path) -> None:
    scripts = {
        "odd then uniform then cached": "std:1|rand:1|std:1|std:1",
        "two odd blocks": "normal:0.0:1.0:3|normal:0.0:1.0:3",
        "even block": "normal:0.0:1.0:4|rand:2",
        "reseed clears cache": "std:1|seed:99|std:2",
        "reseed same seed": "std:3|seed:7|std:3",
        "loc and scale": "normal:5.5:2.25:5|normal:-3.0:0.0:3|normal:1e+300:1e-300:2|normal:0.1:0.7",
        "scalar normals": "normal:0.0:1.0|normal:2.0:3.0|normal:-1.0:0.5|rand:1|normal:0.0:1.0",
        "lognormal": "lognormal:0.5:0.25:5|lognormal:-1.0:2.0|lognormal:3.2:0.75:3|lognormal:0.0:0.0:2",
        "interleaved": "rand:3|std:3|rand:2|std:1|lognormal:0.0:1.0:2|std:1|rand:1",
        "permutations": "perm:0|perm:1|perm:2|perm:10|perm:257|rand:2",
        "choice then uniform": "choice:65537:5|rand:3|choice:65536:5|rand:3|choice:4097:5|rand:2",
        "choice array form": "choice_arr:25:10|choice:25:10|choice_arr:7:7",
        "choice zero size": "choice:10:0|rand:1|choice:1:1|choice:2:1|choice:3:2",
    }
    seeds = [0, 1, 12345, U32_MAX]
    cases = [(f"{name} / seed {seed}", str(seed), script) for name, script in scripts.items() for seed in seeds]
    # Many standard normals and lognormals, for the largest relative difference.
    cases += [(f"normals 1000 / seed {s}", str(s), "std:1000") for s in range(50)]
    cases += [(f"lognormals 1000 / seed {s}", str(s), "lognormal:1.5:0.8:1000") for s in range(10)]
    # Choice without replacement over a range of populations and sizes.
    for pop in [1, 2, 3, 5, 10, 25, 100, 1000, 4097, 5000]:
        for size in sorted({0, 1, pop // 2, pop}):
            for seed in [0, 1, U32_MAX]:
                cases.append((f"choice {pop} {size} / seed {seed}", str(seed), f"choice:{pop}:{size}|rand:1"))
    # The household sample of ActivitySim's regression test, from the array seed.
    hh_seed = f"0;{hash32('sample_households')}"
    cases.append(("sample_households base0", hh_seed, "choice:5000:10"))

    script_rows, value_rows = [], []
    for case, seed, script in cases:
        seed_val = [int(s) for s in seed.split(";")] if ";" in seed else int(seed)
        rs = np.random.RandomState(seed_val)
        script_rows.append((case, seed, script))
        for op_index, k, kind, v in run_script(rs, script):
            if kind == "int":
                value_rows.append((case, op_index, k, kind, "", str(int(v))))
            else:
                value_rows.append((case, op_index, k, kind, bits(v), repr(float(v))))
    pd.DataFrame(script_rows, columns=["case", "seed", "script"]).to_csv(out / "numpy_scripts.csv", index=False)
    pd.DataFrame(value_rows, columns=["case", "op", "k", "kind", "bits", "value"]).to_csv(
        out / "numpy_script_values.csv", index=False
    )


def write_household_sample(out: Path) -> None:
    # ActivitySim reads households.csv in file order (input_table_list, settings.yaml:20-24).
    hh = pd.read_csv(EXAMPLE / "data" / "households.csv", usecols=["HHID"])
    pd.DataFrame({"household_id": hh.HHID}).to_csv(out / "households_file_order.csv", index=False)
    override = pd.read_csv(EXAMPLE / "data" / "override_hh_ids.csv")
    override.to_csv(out / "override_hh_ids.csv", index=False)
    rows = []
    for base in (0, 1):
        rng = Random()
        rng.set_base_seed(base)
        prng = rng.get_external_rng("sample_households")
        for size in (10, 100):
            # Each sample draws from a fresh external stream, as households.py does.
            prng = rng.get_external_rng("sample_households")
            idx = prng.choice(len(hh), size=size, replace=False)
            for k, pos in enumerate(idx):
                rows.append((base, len(hh), size, k, int(pos), int(hh.HHID.values[pos])))
    df = pd.DataFrame(rows, columns=["base_seed", "total", "sample_size", "k", "position", "household_id"])
    df.to_csv(out / "household_sample.csv", index=False)
    got = df[(df.base_seed == 0) & (df.sample_size == 10)].household_id.tolist()
    assert got == override.household_id.tolist(), "sample does not reproduce override_hh_ids.csv"


def write_hash32(out: Path) -> None:
    names = ["households", "persons", "tours", "joint_tour_participants", "trips", "vehicles", "tour_legs"]
    names += ["pnr_lot_choice", "sample_households", "test_step", "test_step2", "test_step3", "wrap"]
    names += model_steps()
    names += ["", "a", "ü", "x" * 55, "x" * 56, "x" * 63, "x" * 64, "x" * 65, "x" * 200]
    import hashlib

    rows = [(json.dumps(n), hash32(n), hashlib.md5(n.encode("utf8")).hexdigest()) for n in names]
    pd.DataFrame(rows, columns=["name_json", "hash32", "md5"]).to_csv(out / "hash32.csv", index=False)


# --------------------------------------------------------- ActivitySim streams

INDEX_NAMES = {
    "households": "household_id",
    "persons": "person_id",
    "tours": "tour_id",
    "joint_tour_participants": "participant_id",
    "trips": "trip_id",
    "wrap": "wrap_id",
}


def frame(channel: str, ids, **cols) -> pd.DataFrame:
    # A column keeps pandas from calling the frame empty (core/random.py:130 warns on that).
    cols = cols or {"_": np.zeros(len(ids))}
    return pd.DataFrame(cols, index=pd.Index(np.asarray(ids, dtype=np.int64), name=INDEX_NAMES[channel]))


class Recorder:
    """Drives a real activitysim.core.random.Random and writes every call and result."""

    def __init__(self, case: str, base_seed: int):
        self.case = case
        self.rng = Random()
        self.calls, self.inputs, self.values = [], [], []
        self.n = 0
        self.state = None
        self._call("set_base_seed", n=base_seed)
        self.rng.set_base_seed(base_seed)

    def _call(self, op, channel="", step="", n="", size="", mu="", sigma="", broadcast="", scale="", pop="", lines=""):
        self.n += 1
        self.calls.append((self.case, self.n, op, channel, step, n, size, mu, sigma, broadcast, scale, pop, lines))
        return self.n

    def _ids(self, call, ids, mu=None, sigma=None, line=-1):
        for pos, i in enumerate(ids):
            m = "" if mu is None else bits(mu[pos])
            s = "" if sigma is None else bits(sigma[pos])
            self.inputs.append((self.case, call, pos, int(i), line, m, s))

    def _floats(self, call, arr, kind):
        arr = np.asarray(arr, dtype=np.float64)
        arr2 = arr.reshape(arr.shape[0], -1) if arr.ndim else arr.reshape(1, 1)
        for pos in range(arr2.shape[0]):
            for k in range(arr2.shape[1]):
                v = arr2[pos, k]
                self.values.append((self.case, call, pos, k, kind, bits(v), repr(float(v))))

    def _ints(self, call, arr, kind, width=1):
        arr = np.asarray(arr).reshape(-1, width)
        for pos in range(arr.shape[0]):
            for k in range(arr.shape[1]):
                self.values.append((self.case, call, pos, k, kind, "", str(int(arr[pos, k]))))

    def begin_step(self, step):
        self._call("begin_step", step=step)
        self.rng.begin_step(step)

    def end_step(self, step):
        self._call("end_step", step=step)
        self.rng.end_step(step)

    def add_channel(self, channel, ids):
        c = self._call("add_channel", channel=channel)
        self._ids(c, ids)
        self.rng.add_channel(channel, frame(channel, ids))

    def drop_channel(self, channel):
        self._call("drop_channel", channel=channel)
        self.rng.drop_channel(channel)

    def random(self, channel, ids, n):
        c = self._call("random", channel=channel, n=n)
        self._ids(c, ids)
        self._floats(c, self.rng.random_for_df(frame(channel, ids), n=n), "uniform")

    def random_stable(self, channel, ids, positions, n_total):
        c = self._call("random_stable", channel=channel, n=n_total, lines=";".join(map(str, positions)))
        self._ids(c, ids)
        df = pd.DataFrame(
            np.zeros((len(ids), len(positions))), index=pd.Index(ids, name=INDEX_NAMES[channel], dtype=np.int64)
        )
        r = self.rng.random_for_df_stable_alt_positions(df, np.asarray(positions), n_total)
        self._floats(c, r, "uniform")

    def normal(self, channel, ids, mu, sigma, size=None):
        per_row = not np.isscalar(mu)
        c = self._call(
            "normal",
            channel=channel,
            size="" if size is None else size,
            mu="per_row" if per_row else bits(mu),
            sigma="per_row" if per_row else bits(sigma),
        )
        self._ids(c, ids, mu if per_row else None, sigma if per_row else None)
        r = self.rng.normal_for_df(frame(channel, ids), mu=mu, sigma=sigma, size=size)
        self._floats(c, r, "normal")

    def normal_broadcast(self, channel, ids, mu, sigma, size=None):
        per_row = not np.isscalar(mu)
        c = self._call(
            "normal_broadcast",
            channel=channel,
            size="" if size is None else size,
            mu="per_row" if per_row else bits(mu),
            sigma="per_row" if per_row else bits(sigma),
        )
        self._ids(c, ids, mu if per_row else None, sigma if per_row else None)
        r = self.rng.normal_for_df(frame(channel, ids), mu=mu, sigma=sigma, broadcast=True, size=size)
        self._floats(c, np.asarray(r), "normal")

    def lognormal(self, channel, ids, mu, sigma, broadcast=False, scale=False):
        per_row = not np.isscalar(mu)
        c = self._call(
            "lognormal",
            channel=channel,
            mu="per_row" if per_row else bits(mu),
            sigma="per_row" if per_row else bits(sigma),
            broadcast=int(broadcast),
            scale=int(scale),
        )
        self._ids(c, ids, mu if per_row else None, sigma if per_row else None)
        r = self.rng.lognormal_for_df(frame(channel, ids), mu=mu, sigma=sigma, broadcast=broadcast, scale=scale)
        self._floats(c, np.asarray(r), "lognormal")

    def choice(self, channel, ids, pop, size):
        c = self._call("choice", channel=channel, pop=pop, size=size)
        self._ids(c, ids)
        # interaction_dataset passes a = np.arange(numalts) (core/logit.py:850-855).
        r = self.rng.choice_for_df(frame(channel, ids), np.arange(pop), size, replace=False)
        self._ints(c, r, "int", width=size if size else 1)

    def global_rand(self, n):
        c = self._call("global_rand", n=n)
        self._floats(c, self.rng.get_global_rng().rand(n).reshape(1, -1), "uniform")

    def global_choice(self, pop, size):
        c = self._call("global_choice", pop=pop, size=size)
        self._ints(c, self.rng.get_global_rng().choice(pop, size=size, replace=False), "int", width=size)

    def external_choice(self, name, pop, size):
        c = self._call("external_choice", step=name, pop=pop, size=size)
        self._ints(c, self.rng.get_external_rng(name).choice(pop, size=size, replace=False), "int", width=size)

    def reset_offsets(self, channel, ids):
        c = self._call("reset_offsets", channel=channel)
        self._ids(c, ids)
        self.rng.reset_offsets_for_df(frame(channel, ids))

    def reset_offsets_for_step(self, step):
        self._call("reset_offsets_for_step", step=step)
        self.rng.reset_offsets_for_step(step)

    def snapshot(self, channel):
        """Row IDs, seeds, and offsets of a channel, in row_states order."""
        c = self._call("snapshot", channel=channel)
        rs = self.rng.channels[channel].row_states
        for pos, (i, seed, off) in enumerate(zip(rs.index, rs.row_seed, rs.offset)):
            self.values.append((self.case, c, pos, 0, "id", "", str(int(i))))
            self.values.append((self.case, c, pos, 1, "seed", "", str(int(seed))))
            self.values.append((self.case, c, pos, 2, "offset", "", str(int(off))))

    def assign_lognormal(self, channel, ids, lines):
        """Run real assign_variables on a spec of `rng.lognormal_for_df(df, ...)` lines.

        `lines` is a list of (mu_array, sigma_array, scale). Each becomes the
        expression `rng.lognormal_for_df(df, mu=df.mu{j}, sigma=df.sigma{j}[, broadcast=True, scale=True])`,
        which assign.py rewrites into one broadcast normal block.
        """
        if self.state is None:
            tmp = Path(tempfile.mkdtemp())
            for d in ("configs", "data", "output"):
                (tmp / d).mkdir()
            self.state = workflow.State.make_default(working_dir=tmp)
        self.state._context["prng"] = self.rng
        c = self._call("assign_lognormal", channel=channel, n=len(lines), lines=";".join(str(int(s)) for _, _, s in lines))
        cols, exprs, targets = {}, [], []
        for j, (mu, sigma, scale) in enumerate(lines):
            cols[f"mu{j}"] = mu
            cols[f"sigma{j}"] = sigma
            extra = ", broadcast=True, scale=True" if scale else ""
            exprs.append(f"rng.lognormal_for_df(df, mu=df.mu{j}, sigma=df.sigma{j}{extra})")
            targets.append(f"x{j}")
            self._ids(c, ids, mu, sigma, line=j)
        spec = pd.DataFrame({"description": targets, "target": targets, "expression": exprs})
        df = frame(channel, ids, **cols)
        result, _, _ = assign.assign_variables(self.state, spec, df, {})
        self._floats(c, result[targets].to_numpy(), "lognormal")


def per_row(ids, a, b, c):
    ids = np.asarray(ids, dtype=np.int64)
    return (ids % a) / b + c


def drive(case: str, base_seed: int, t: dict) -> Recorder:
    hh, persons, tours, trips, participants = t["hh"], t["persons"], t["tours"], t["trips"], t["participants"]
    tour_ids = tours.tour_id.to_numpy()
    mandatory = tours[tours.tour_category == "mandatory"].tour_id.to_numpy()
    joint = tours[tours.tour_category == "joint"].tour_id.to_numpy()
    non_mandatory = tours[tours.tour_category == "non_mandatory"].tour_id.to_numpy()
    atwork = tours[tours.tour_category == "atwork"].tour_id.to_numpy()
    r = Recorder(case, base_seed)

    # Household-level step with the global stream and the annotate_households lognormal.
    r.begin_step("initialize_households")
    r.add_channel("households", hh)
    r.add_channel("persons", persons)
    r.external_choice("sample_households", len(hh), 10)
    r.global_rand(3)
    r.global_choice(100, 5)
    r.global_rand(2)
    vot = t["median_vot"]
    r.assign_lognormal("households", hh, [(np.log(vot * 1.0), np.full(len(hh), 0.6), False)])
    r.snapshot("households")
    every3 = persons[::3]
    r.random("persons", every3, 1)
    r.random("persons", every3, 1)
    r.random("persons", persons, 3)
    r.snapshot("persons")
    r.end_step("initialize_households")

    # Location choice: draws, a destination sample, normals, and an offset reset.
    r.begin_step("school_location")
    sub = persons[::-1][:3000]
    r.random("persons", sub, 1)
    r.choice("persons", sub, 25, 10)
    r.random("persons", sub, 1)
    r.normal("persons", sub, per_row(sub, 97, 50.0, -1.0), per_row(sub, 13, 10.0, 0.1))
    r.normal("persons", sub, 0.0, 1.0, size=3)
    r.random("persons", sub, 2)
    r.snapshot("persons")
    r.reset_offsets("persons", sub[:500])
    r.random("persons", sub, 1)
    r.snapshot("persons")
    r.end_step("school_location")

    # The tours channel grows step by step, including mid-step.
    r.begin_step("mandatory_tour_frequency")
    r.add_channel("tours", mandatory)
    r.random("tours", mandatory, 1)
    r.snapshot("tours")
    r.end_step("mandatory_tour_frequency")

    r.begin_step("joint_tour_frequency")
    r.random("tours", mandatory[:1000], 1)
    r.add_channel("tours", joint)
    mixed = np.concatenate([joint[::-1], mandatory[1000:1300]])
    r.random("tours", mixed, 2)
    r.snapshot("tours")
    r.end_step("joint_tour_frequency")

    r.begin_step("joint_tour_participation")
    r.add_channel("joint_tour_participants", participants)
    r.random("joint_tour_participants", participants, 1)
    r.random("joint_tour_participants", participants, 1)
    r.snapshot("joint_tour_participants")
    r.drop_channel("joint_tour_participants")
    r.add_channel("joint_tour_participants", participants)
    r.random("joint_tour_participants", participants, 1)
    r.snapshot("joint_tour_participants")
    r.drop_channel("joint_tour_participants")
    r.end_step("joint_tour_participation")

    r.begin_step("non_mandatory_tour_frequency")
    r.add_channel("tours", non_mandatory)
    r.random("tours", non_mandatory, 1)
    r.end_step("non_mandatory_tour_frequency")

    r.begin_step("atwork_subtour_frequency")
    r.add_channel("tours", atwork)
    r.random("tours", tour_ids, 1)
    r.snapshot("tours")
    r.end_step("atwork_subtour_frequency")

    # Tour mode choice: lognormals in every form, and the 1.6 assign.py rewrite
    # on a chooser table with repeated IDs (as in location-choice logsums).
    r.begin_step("tour_mode_choice_simulate")
    r.lognormal("tours", tour_ids, per_row(tour_ids, 97, 50.0, -1.0), per_row(tour_ids, 13, 10.0, 0.1))
    rep = np.repeat(tour_ids[:2000], 3)
    r.lognormal("tours", rep, per_row(rep, 7, 1.0, 5.0), per_row(rep, 5, 2.0, 1.0), broadcast=True, scale=True)
    r.lognormal("tours", tour_ids[:500], 1.2, 0.4, broadcast=False, scale=True)
    inter = np.tile(tour_ids[2000:2600], 2)
    r.normal_broadcast("tours", inter, per_row(inter, 97, 50.0, -1.0), per_row(inter, 13, 10.0, 0.1))
    r.normal_broadcast("tours", inter, 0.5, 2.0, size=4)
    r.normal("tours", tour_ids[3000:3500], 0.0, 1.0, size=2)
    lines = []
    for j in range(6):
        mean = per_row(rep, 7 + j, 1.0, 3.0 + j)
        sd = per_row(rep, 5, 4.0, 0.5 + 0.1 * j)
        lines.append((mean, sd, True))
    r.assign_lognormal("tours", rep, lines)
    r.snapshot("tours")
    r.add_channel("trips", trips[:400])
    r.random("trips", trips[:400], 1)
    r.drop_channel("trips")
    r.end_step("tour_mode_choice_simulate")

    r.begin_step("stop_frequency")
    r.add_channel("trips", trips)
    r.random("trips", trips, 1)
    r.random_stable("trips", trips[::7], [4, 0, 9, 2, 4], 10)
    r.snapshot("trips")
    r.end_step("stop_frequency")

    r.begin_step("trip_destination")
    tsub = trips[1::5]
    r.choice("trips", tsub, 25, 24)
    r.random("trips", tsub, 5)
    r.global_choice(len(trips), 50)
    r.reset_offsets_for_step("trip_destination")
    r.random("trips", tsub[:100], 1)
    r.end_step("trip_destination")

    # IDs chosen so the row seed wraps past 2^32, plus a negative and a large ID.
    step = "trip_scheduling"
    k = (base_seed + hash32("wrap") + hash32(step)) % 2**32
    wrap_ids = [2**32 - k + d for d in range(-3, 4)] + [-1, -2, 2**40 + 5]
    assert len(set(wrap_ids)) == len(wrap_ids)
    r.begin_step(step)
    r.add_channel("wrap", wrap_ids)
    r.random("wrap", wrap_ids, 3)
    r.normal("wrap", wrap_ids, 0.0, 1.0, size=2)
    r.snapshot("wrap")
    r.end_step(step)

    # Reusing a step name reproduces the earlier draws.
    r.begin_step("school_location")
    r.random("persons", sub, 1)
    r.end_step("school_location")
    return r


def write_streams(out: Path) -> None:
    hh_df = pd.read_csv(SEED0 / "final_households.csv", usecols=["household_id", "median_value_of_time"])
    t = {
        "hh": hh_df.household_id.to_numpy(),
        "median_vot": hh_df.median_value_of_time.to_numpy(dtype=np.float64),
        "persons": pd.read_csv(SEED0 / "final_persons.csv", usecols=["person_id"]).person_id.to_numpy(),
        "tours": pd.read_csv(SEED0 / "final_tours.csv", usecols=["tour_id", "tour_category"]),
        "trips": pd.read_csv(SEED0 / "final_trips.csv", usecols=["trip_id"]).trip_id.to_numpy(),
        "participants": pd.read_csv(
            SEED0 / "final_joint_tour_participants.csv", usecols=["participant_id"]
        ).participant_id.to_numpy(),
    }
    calls, inputs, values = [], [], []
    for case, base in [("base0", 0), ("base1", 1), ("base_max", U32_MAX)]:
        r = drive(case, base, t)
        calls += r.calls
        inputs += r.inputs
        values += r.values
    pd.DataFrame(
        calls,
        columns=["case", "call", "op", "channel", "step", "n", "size", "mu", "sigma", "broadcast", "scale", "pop", "lines"],
    ).to_csv(out / "streams_calls.csv", index=False)
    pd.DataFrame(inputs, columns=["case", "call", "pos", "id", "line", "mu_bits", "sigma_bits"]).to_csv(
        out / "streams_inputs.csv", index=False
    )
    pd.DataFrame(values, columns=["case", "call", "pos", "k", "kind", "bits", "value"]).to_csv(
        out / "streams_values.csv", index=False
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--out", type=Path, default=ROOT / "fixtures" / "rng")
    args = parser.parse_args()
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    assert np.__version__ == "2.2.6", f"expected NumPy 2.2.6, found {np.__version__}"
    if not SEED0.exists():
        raise SystemExit(f"missing {SEED0}; run build_fixtures.py first")

    write_mt19937_raw(out)
    write_uniforms(out)
    write_array_seed_uniforms(out)
    write_numpy_scripts(out)
    write_household_sample(out)
    write_hash32(out)
    write_streams(out)
    manifest = {
        "numpy": np.__version__,
        "pandas": pd.__version__,
        "activitysim": version("activitysim"),
        "source_run": str(SEED0.relative_to(ROOT)).replace("\\", "/"),
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=1), encoding="utf-8")
    for f in sorted(out.iterdir()):
        print(f"{f.name}: {f.stat().st_size:,} bytes")


if __name__ == "__main__":
    main()
