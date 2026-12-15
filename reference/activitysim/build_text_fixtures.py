"""Capture the text operations used in the input tour and ARC parking specs."""
import argparse
import json
from pathlib import Path

import numpy as np
import pandas as pd


def cases():
    # The duplicate index, missing label and expanding case conversions test
    # label alignment separately from the order of a NumPy result.
    indexes = [41, 33, 17, 41, 8, 23, 75, 83]
    data = ["aBc", "Straße", None, "İ", "ΟΣ", "la gare", "MANDATORY", "mandatory"]
    mask = [True, False, True, True, False, False, True, False]
    for size in (0, 1, len(data)):
        for categorical in (False, True):
            text = data[:size]
            index = indexes[:size]
            free = mask[:size]
            s = pd.Series(text, index=index, dtype=object)
            if categorical:
                s = pd.Series(pd.Categorical(s, ordered=True), index=index)
            flag = pd.Series(free, index=index, dtype=bool)
            expressions = {
                "df.text.str.lower()": s.str.lower(),
                "df.text.str.upper()": s.str.upper(),
                "df.text.str.lower().str.upper()": s.str.lower().str.upper(),
                "np.where(df.flag, 'free', 'pay')": np.where(flag, "free", "pay"),
                "np.where(df.flag, df.text, 'outside')": np.where(flag, s, "outside"),
                "np.where(df.flag, df.text, df.text.str.upper())": np.where(flag, s, s.str.upper()),
                "np.where(df.text.str.lower() == 'mandatory', np.where(df.flag, 'mandatory_free', 'mandatory_pay'), 'nonmandatory')":
                    np.where(s.str.lower() == "mandatory", np.where(flag, "mandatory_free", "mandatory_pay"), "nonmandatory"),
            }
            for expression, expected in expressions.items():
                values = [None if pd.isna(v) else str(v) for v in expected]
                yield {
                    "expression": expression, "input": text, "index": index,
                    "categorical": categorical, "flag": free, "expected": values,
                    "result_index": expected.index.tolist() if isinstance(expected, pd.Series) else None,
                    "result_dtype": str(expected.dtype),
                }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    versions = (pd.__version__, np.__version__)
    if versions != ("2.3.2", "2.2.6"):
        raise ValueError(f"Use the ActivitySim reference environment, found {versions}")
    records = list(cases())
    args.out.mkdir(exist_ok=True, parents=True)
    (args.out / "cases.json").write_text(
        json.dumps(records, ensure_ascii=False, indent=2, allow_nan=False) + "\n",
        encoding="utf-8", newline="\n")
    print(f"Recorded {len(records)} pandas and NumPy results")


if __name__ == "__main__":
    main()
