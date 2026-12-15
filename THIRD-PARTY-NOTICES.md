# Third-party notices

This project ports methods and, where licenses allow, code from other open source projects. Each entry names what was taken, where it lives here, and the license. Full license texts are in `licenses/`.

## ActivitySim

- Source: https://github.com/ActivitySim/activitysim, version 1.6.0 (commit `8ca6741c`).
- License: BSD 3-Clause, Copyright (c) Zephyr Foundation. Text: `licenses/ActivitySim-BSD-3-Clause.txt`.
- Used for: the activity-based demand model that the engine ports, and its `prototype_mtc` configuration files.
- This project is independent of ActivitySim and the Zephyr Foundation and is not endorsed by them.

## Summary tables

The ranking fallback in `crates/tm-abm/src/summarize/sort/fallback.rs` adapts [the Microsoft C++ Standard Library at 8eca13a3](https://github.com/microsoft/STL/blob/8eca13a3bfd44300c848bb93153cded88168aea4/stl/inc/algorithm) to safe Rust. Copyright (c) Microsoft Corporation. The distribution includes the Apache 2.0 license with LLVM exception in `licenses/Microsoft-STL-Apache-2.0-WITH-LLVM-exception.txt`.

The interval and quantile calculations in `crates/tm-abm/src/summarize/` follow [pandas 2.3.2](https://github.com/pandas-dev/pandas/blob/v2.3.2/pandas/core/reshape/tile.py). The pandas copyright and BSD 3-Clause terms below apply to these calculations. The distribution includes `licenses/pandas-BSD-3-Clause.txt`.

## Intel x86-simd-sort

The native summary engine reproduces the ordering of tied values in the NumPy 2.2.6 AVX2 sorting network. Its scalar implementation in `crates/tm-abm/src/summarize/sort.rs` follows [Intel x86-simd-sort at 9a1b616d](https://github.com/intel/x86-simd-sort/blob/9a1b616d5cd4eaf49f7664fb86ccc1d18bad2b8d/src/xss-network-keyvaluesort.hpp). Copyright (c) 2022, Intel. All rights reserved. The distribution includes the full BSD 3-Clause notice in `licenses/Intel-x86-simd-sort-BSD-3-Clause.txt`.

## AequilibraE

- Source: https://github.com/AequilibraE/aequilibrae, version 1.7.2 (commit `2fe35377`).
- License: MIT with an added clause, Copyright (c) 2014-, AequilibraE Developers. Text: `licenses/AequilibraE-MIT-with-clause.txt`.
- The added clause requires a reference to AequilibraE in all documentation for work developed with it. This file, the plan, and the app's "about this model" panel carry that reference.
- The engine ports graph building, paths, skims, volume-delay functions, traffic and transit assignment, route choice and subarea analysis. Optional distribution routines follow AequilibraE's `distribution/cython/ipf_core.pyx`, `ipf.py`, `gravity_application.py` and `gravity_calibration.py`.
- This project is independent of AequilibraE and is not endorsed by its developers.

Entries for code ported from files with their own author notices (for example the 4-ary heap by François Pacull, MIT), and for routines ported from SciPy and NumPy (both BSD 3-Clause), are added below as each port lands.


## Random number generation

The demand engine reproduces ActivitySim's random draws, which come from NumPy's legacy `RandomState`. The code in `crates/tm-core/src/rng/` is ported from the sources below; each file carries the notices that apply to it.

- **MT19937 (Mersenne Twister).** Source: `mt19937ar.c` (2002/1/26) by Makoto Matsumoto and Takuji Nishimura, http://www.math.sci.hiroshima-u.ac.jp/m-mat/MT/MT2002/CODES/mt19937ar.c. License: BSD 3-Clause, Copyright (C) 1997-2002 Makoto Matsumoto and Takuji Nishimura. Text: `licenses/MT19937-BSD-3-Clause.txt`. Used for: `crates/tm-core/src/rng/mt19937.rs`. The published test output `mt19937ar.out` is included as test data in `crates/tm-core/tests/data/`.
- **NumPy.** Source: https://github.com/numpy/numpy, tag v2.2.6: `numpy/random/mtrand.pyx`, `_mt19937.pyx`, `_common.pyx`, `src/mt19937/mt19937.c` and `mt19937.h`, `src/legacy/legacy-distributions.c`, `src/distributions/distributions.c`. License: BSD 3-Clause, Copyright (c) 2005-2024 NumPy Developers. Text: `licenses/NumPy-BSD-3-Clause.txt`. The `numpy/random` package is also under Kevin Sheppard's NCSA or BSD 3-Clause dual license (`licenses/NumPy-random-NCSA-BSD-3-Clause.txt`), and its MT19937 component carries the notices of Jean-Sebastien Roy, Matsumoto and Nishimura, Richard J. Wagner and Magnus Jonsson (the bounded-integer rejection method), and Isaku Wada (the 53-bit double constants) (`licenses/NumPy-random-mt19937-notice.txt`). Used for: legacy seeding, uniform doubles, the polar-method normal with its cached value, lognormal, `random_interval`, shuffle, permutation, and choice without replacement, in `crates/tm-core/src/rng/mt19937.rs` and `numpy.rs`.
- **MD5.** Written from RFC 1321 (Rivest, 1992); no code copied. Used for ActivitySim's `hash32` in `crates/tm-core/src/hash.rs`.
- **libm.** The `libm` crate 0.2.16 (MIT), a Rust port of musl's math library, supplies `exp`, `ln`, `log1p`, `expm1`, and `pow` in `crates/tm-core/src/math.rs`.

## Ported kernels

- **4-ary heap and Dijkstra kernel (François Pacull).** Source: AequilibraE 1.7.2 `aequilibrae/paths/cython/pq_4ary_heap.pyx` and the `path_finding` kernel in `basic_path_finding.pyx`, which AequilibraE took from https://github.com/Edsger-dev/priority_queues. License: MIT, Copyright (c) 2022 Architecture & Performance (author François Pacull). The full notice is kept in `crates/tm-net/src/heap.rs`. Used for: `crates/tm-net/src/heap.rs` and `path_finding` in `crates/tm-net/src/paths.rs`.
- **SciPy.** Source: https://github.com/scipy/scipy, tag v1.18.1: `scipy/optimize/Zeros/brentq.c` (Charles Harris), the wrapper logic in `scipy/optimize/_zerosmodule.c`, `_zeros_py.py`, and `_root_scalar.py`, and `_minimize_scalar_bounded` in `scipy/optimize/_optimize.py`. License: BSD 3-Clause, Copyright (c) 2001-2002 Enthought, Inc. 2003, SciPy Developers. Text: `licenses/SciPy-BSD-3-Clause.txt`. Used for: `brentq`, `root_scalar_brentq`, and `minimize_scalar_bounded` in `crates/tm-net/src/optimize.rs`, which pick AequilibraE's step sizes.
- **NumPy pairwise summation.** The summation order of `np.sum` for float64 arrays (`DOUBLE_pairwise_sum` in `numpy/_core/src/umath/loops_utils.h.src`), reproduced in `crates/tm-net/src/numsum.rs` and `crates/tm-choice/src/numsum.rs`. License: BSD 3-Clause, NumPy Developers. Text: `licenses/NumPy-BSD-3-Clause.txt`.
- **BPR2 and INRETS volume-delay functions (Arthur Evrard).** Source: AequilibraE 1.7.2 `aequilibrae/paths/cython/bpr2.pyx` and `inrets.pyx`, contributed by Arthur Evrard. License: MIT with AequilibraE's added clause, Copyright (c) 2021 Arthur Evrard. The full notice is kept in `crates/tm-net/src/vdf.rs`. Used for: `bpr2`, `delta_bpr2`, `inrets`, and `delta_inrets` in `crates/tm-net/src/vdf.rs`. The conical and Akcelik functions, select-link analysis, and connectivity analysis are ported from AequilibraE 1.7.2 under its license (see the AequilibraE entry).
- **Microsoft C++ Standard Library shuffle.** Source: https://github.com/microsoft/STL, `stl/inc/algorithm`: `_Random_shuffle1`, `_Rng_from_urng` (before pull request 5735), and `_Rng_from_urng_v2` (Lemire's method, after it). License: Apache-2.0 WITH LLVM-exception, Copyright (c) Microsoft Corporation. Text: `licenses/Microsoft-STL-Apache-2.0-WITH-LLVM-exception.txt`. The notice is kept in `crates/tm-net/src/route_choice.rs`. Used for: `msvc_shuffle`, which reproduces the queue order of AequilibraE's route-limited BFS-LE on Windows. AequilibraE's route choice (`route_choice.py`, `route_choice_set.pyx`, and related files) is ported under its license (see the AequilibraE entry).
- **AequilibraE transit assignment.** `hyperpath.pyx`, `public_transport.pyx`, `optimal_strategies.py`, `transit_graph_builder.py`, and the transit parts of the assignment classes are ported under AequilibraE's license (see the AequilibraE entry) in `crates/tm-net/src/transit/`, which also uses the Pacull heap. Methods only, nothing copied: Spiess and Florian (1989); the JTS centroid method; PROJ's Web Mercator formulas.

## Network and transit builders

- **OSRM profiles.** Source: https://github.com/Project-OSRM/osrm-backend, v26.11.0 (commit `00338a142ace7c0b92d74c630e230f074296ab30`), `profiles/car.lua`, `foot.lua`, `bicycle.lua`, `lib/obstacles.lua`, and `lib/way_handlers.lua`. License: BSD 2-Clause, Copyright (c) Project OSRM contributors. Text: `licenses/OSRM-BSD-2-Clause.txt`. Used for: the access, highway, barrier, and one-way tag lists in `crates/tm-roadnet/src/tags.rs` and the ramp speeds in `crates/tm-roadnet/src/defaults.rs`. The notice is kept in `tags.rs`.
- **FHWA default tables.** Free-flow speeds, capacities per lane, and volume-delay parameters in `crates/tm-roadnet/src/defaults.rs` are values from FHWA, *Sample Methodologies for Regional Emissions Analysis in Small Urban and Rural Areas* (a US Government work). They are cited as facts; no text is copied.
- **PopulationSim and MTC's population scripts.** `crates/tm-synth` rewrites the list-balancing method of PopulationSim 0.10.0 (BSD 3-Clause, https://github.com/ActivitySim/populationsim) and follows the person and household coding rules in MTC's `bay_area/create_seed_population.py` (https://github.com/BayAreaMetro/populationsim, BSD 3-Clause). No code is copied; the rules are cited by line in `crates/tm-synth/src/recode.rs`.
- **R5 and Travel Model One.** `crates/tm-transit` uses the range-RAPTOR method of Conveyal R5 (MIT) and the transit path classes of MTC's Travel Model One `TransitSkims.job`. No code is copied.
- **MTC Travel Model One network tables.** Capacities for ramps and local streets, fallback speeds, and the freeway volume-delay curve in `crates/tm-roadnet/src/defaults.rs` are values from `SpeedCapacity_1hour.block` and `SpeedFlowCurve.block` in https://github.com/BayAreaMetro/travel-model-one (commit `69217ac37f4d59f2a70a699da2c1800daac249f6`). The repository states no license. Values are cited as facts; no file is copied.
- **Deflate64.** `crates/tm-data/src/deflate64.rs` is an altered version of Mark Adler's `puff.c` 2.3 (zlib `contrib/puff`), ported to Rust as a streaming reader and extended for Deflate64. License: zlib, Copyright (C) 2002-2013 Mark Adler. Text: `licenses/zlib-puff.txt`.

## Desktop app front end

- **MapLibre GL JS and its npm dependencies.** The front end bundles MapLibre GL JS 6.16.0 (BSD 3-Clause), https://github.com/maplibre/maplibre-gl-js, and 24 npm packages under the MIT, ISC, BSD 2-Clause, BSD 3-Clause, and MIT OR Apache-2.0 licenses. `licenses/MapLibre-GL-JS-and-npm-dependencies.txt` lists each with its license text (one package's notice comes from its README), and `apps/desktop/scripts/third-party-notices.mjs` generates it. The installers and portable package include that file under `licenses/`. The About screen shows the embedded text.

## Model packs

- **MTC Travel Model One pack (`packs/mtc-tm1/`).** Source: ActivitySim, https://github.com/ActivitySim/activitysim, tag v1.6.0 (commit `8ca6741c83e44e70fbfe718cb91066dece989805`), folder `activitysim/examples/prototype_mtc/configs`, copied unmodified except that the unused `legacy-1.1.3` subfolder is left out. License: BSD 3-Clause, Copyright (c) Zephyr Foundation. Text: `packs/mtc-tm1/LICENSE.txt` and `licenses/ActivitySim-BSD-3-Clause.txt`. The coefficients derive from the Metropolitan Transportation Commission's Travel Model One for the San Francisco Bay Area. Results from this pack outside the Bay Area are uncalibrated and are labeled so. Neither MTC nor the Zephyr Foundation endorses this project.
- **Work-from-home option (`packs/mtc-tm1/options/work_from_home/`).** Source: ActivitySim v1.6.0 (commit `8ca6741c83e44e70fbfe718cb91066dece989805`), files from `examples/prototype_mwcog/configs`, `examples/production_semcog/configs`, and `examples/prototype_mtc/configs`, some unchanged and some edited as listed in the option's README and `pack.json`. License: BSD 3-Clause, Copyright (c) Zephyr Foundation. Text: `packs/mtc-tm1/options/work_from_home/LICENSE.txt` and `licenses/ActivitySim-BSD-3-Clause.txt`.
- **Telecommute-frequency option (`packs/mtc-tm1/options/telecommute_frequency/`).** Source: ActivitySim v1.6.0 (commit `8ca6741c83e44e70fbfe718cb91066dece989805`), files from `examples/prototype_mwcog/configs` and `examples/prototype_mtc/configs`, some unchanged and some edited as listed in the option's README and `pack.json`. License: BSD 3-Clause, Copyright (c) Zephyr Foundation. Text: `packs/mtc-tm1/options/telecommute_frequency/LICENSE.txt` and `licenses/ActivitySim-BSD-3-Clause.txt`.
- **Vehicles option (`packs/mtc-tm1/options/vehicles/`).** Source: ActivitySim v1.6.0 (commit `8ca6741c83e44e70fbfe718cb91066dece989805`), files from `examples/prototype_mtc_extended/configs`, including `vehicle_type_data.csv` (EPA, NHTS, and AAA 2017 values as upstream documents them), and edited copies of `examples/prototype_mtc/configs` mode choice files, as listed in the option's README and `pack.json`. License: BSD 3-Clause, Copyright (c) Zephyr Foundation. Text: `packs/mtc-tm1/options/vehicles/LICENSE.txt` and `licenses/ActivitySim-BSD-3-Clause.txt`.
- **School escorting option (`packs/mtc-tm1/options/school_escorting/`).** Source: ActivitySim v1.6.0 (commit `8ca6741c83e44e70fbfe718cb91066dece989805`), files from `activitysim/examples/prototype_mtc_extended/configs` and `activitysim/examples/prototype_mtc/configs`, some unchanged and some edited as listed in `packs/mtc-tm1/pack.json`. Includes the settings overlay in `with_work_from_home/`. License: BSD 3-Clause, Copyright (c) Zephyr Foundation. Text: `packs/mtc-tm1/options/school_escorting/LICENSE.txt` and `licenses/ActivitySim-BSD-3-Clause.txt`. The borrowed coefficients remain uncalibrated outside their source region; the pack manifest records upstream behavior and limits.
- **pandas CSV parsing rules, used to read pack files.** ActivitySim reads every spec, coefficient, and input table with pandas, and the values it gets depend on pandas' parser. `crates/tm-abm/src/pandas_csv.rs` ports the tokenizer state machine, `str_to_int64`, and `precise_xstrtod` from `pandas/_libs/src/parser/tokenizer.c`, and header and type inference rules from `pandas/_libs/parsers.pyx`, pandas tag v2.3.2. License: BSD 3-Clause, Copyright (c) 2008-2011 AQR Capital Management, LLC, Lambda Foundry, Inc. and PyData Development Team, and (c) 2011-2023 open source contributors. Text: `licenses/pandas-BSD-3-Clause.txt`. pandas' tokenizer states that it combines elements of Python's built-in csv module (Python Software Foundation License, `licenses/pandas-PSF-LICENSE.txt`) and Warren Weckesser's textreader (BSD 3-Clause).
- **saphyr-parser 0.3.4** (MIT OR Apache-2.0), https://github.com/saphyr-rs/saphyr, is a dependency of `crates/tm-abm` for YAML syntax. The YAML 1.1 typing rules in `crates/tm-abm/src/yaml.rs` follow PyYAML 6.0.3 (MIT, Copyright (c) 2017-2021 Ingy döt Net, (c) 2006-2016 Kirill Simonov); they are reimplemented from its resolver patterns and constructor behavior, not copied.

## Rust crates

`licenses/Rust-crates.txt` contains the generated Windows x64 desktop dependency notices, including license texts and nested third-party notices from the cached crates. The locked, offline Cargo graph includes runtime and build dependencies and procedural macros; it excludes dev-only edges. This conservative source inventory does not establish which crates contribute code to an executable. It also retains the Pacull and Evrard notices from the ported Rust source.

The desktop resource configuration includes the entire `licenses/` directory in packages. These source files describe the current notice resources; existing installers must be rebuilt and checked against them. Generate the inventory with `node apps/desktop/scripts/rust-notices.mjs`. Check freshness and reject missing license texts with `node apps/desktop/scripts/rust-notices.mjs --check --require-complete`.

Four crates omit license text from their published crate directories. Their original upstream notices are vendored in `licenses/rust-upstream/`, with revisions, Cargo source paths, original manifest hashes, and license hashes in `licenses/rust-upstream-notices.json`. The generator verifies those records against the cache before including them.

- `alloc-stdlib` 0.3.0: BSD 3-Clause, Copyright (c) 2016 Dropbox, Inc. Source: https://github.com/dropbox/rust-alloc-no-stdlib/blob/0a81fd6928ea3b33c8cd484aa4575d50ffb98012/LICENSE.
- `webview2-com` 0.39.1 and `webview2-com-sys` 0.39.1: MIT, Copyright (c) 2021 Bill Avery. Source: https://github.com/wravery/webview2-rs/blob/edc2caf886175ccaebe86078c9cfe1ae2a187328/LICENSE.
- `webview2-com-macros` 0.8.1: MIT, Copyright (c) 2021 Bill Avery. Source: https://github.com/wravery/webview2-rs/blob/dffa41a8a46d3f5565eefbff2de57d38d399f158/LICENSE.

The MPL entries include versioned crate source archive URLs. Their covered source files remain available under MPL-2.0. The inventory does not cover the Rust toolchain, Windows, the WebView2 runtime, the installer bootstrapper, or npm packages. The WebView2 binding notices above do not license Microsoft's runtime or bootstrapper. Frontend npm notices are listed separately above. This source review does not verify installed packages or resolve those separate runtime and toolchain terms.

The engine and data layer use these direct dependencies:

- `libm` (MIT), `csv` (Unlicense OR MIT), `serde` and `serde_json` (MIT OR Apache-2.0).
- `saphyr-parser` (MIT OR Apache-2.0), YAML syntax.
- `ureq` (MIT OR Apache-2.0), HTTP client, with `rustls` (Apache-2.0 OR ISC OR MIT), `ring` (Apache-2.0 AND ISC), `rustls-webpki` (ISC), and `webpki-roots` (CDLA-Permissive-2.0).
- `zip` (MIT), `flate2` (MIT OR Apache-2.0), `shapefile` (MIT).
- `osmpbf` (MIT OR Apache-2.0), OpenStreetMap PBF reader, with `protobuf` (MIT), `rayon` (MIT OR Apache-2.0), and `memmap2` (MIT OR Apache-2.0).
- Test tooling only: `parquet`, `arrow-array`, `arrow-schema` (Apache-2.0).
