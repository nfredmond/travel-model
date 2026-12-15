"""Check the actual ActivitySim reference process before building fixtures."""
import hashlib
import os
import unittest
from unittest.mock import patch

import numpy as np

import build_large_quantiles as quantiles


class ReferenceProfileTests(unittest.TestCase):
    def test_pinned_four_lane_result(self):
        quantiles.check_runtime(full_build=True)
        # Captured on Windows x64 with NumPy 2.2.6, default AVX2 dispatch,
        # no CPU overrides. Repeated keys exercise the unstable partition order.
        keys = (np.arange(4097, dtype=np.int64) * 8923) % 7
        order = np.argsort(keys, kind="quicksort").astype("<i8")
        self.assertEqual(hashlib.sha256(order.tobytes()).hexdigest(),
                         "e8fc6fd5c8f0a761b3fb74590564d70a15296399356f97cf4beb88d204a5d275")

    def test_rejects_a_different_dispatch(self):
        simd = np._core._multiarray_umath
        for change in ({"AVX2": False}, {"AVX512_SKX": True}):
            with self.subTest(change=change), patch.dict(simd.__cpu_features__, change), \
                    self.assertRaisesRegex(RuntimeError, "AVX2 profile"):
                quantiles.check_runtime(full_build=False)
        with patch.dict(os.environ, {"NPY_ENABLE_CPU_FEATURES": "AVX2"}), \
                self.assertRaisesRegex(RuntimeError, "CPU override"):
            quantiles.check_runtime(full_build=False)

    def test_requires_each_blas_library_to_match(self):
        valid = dict(user_api="blas", internal_api="openblas", architecture="Haswell", num_threads=1)
        for libraries in ([], [valid, dict(valid, num_threads=2)], [dict(valid, architecture="SkylakeX")]):
            with self.subTest(libraries=libraries), \
                    patch.object(quantiles, "threadpool_info", return_value=libraries), \
                    self.assertRaisesRegex(RuntimeError, "single-threaded OpenBLAS"):
                quantiles.check_runtime(full_build=True)


if __name__ == "__main__":
    unittest.main()
