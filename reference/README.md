# Reproduce the engine comparisons

Only developers running the comparisons need Python. None of these environments, upstream checkouts or example input files ships with the Windows app.

| Source | Revision | Test interpreter |
| --- | --- | --- |
| [ActivitySim 1.6.0](https://github.com/ActivitySim/activitysim/tree/8ca6741c83e44e70fbfe718cb91066dece989805) | `8ca6741c83e44e70fbfe718cb91066dece989805` | Python 3.10 in `reference/upstream/activitysim/.venv` |
| [AequilibraE 1.7.2](https://github.com/AequilibraE/aequilibrae/tree/2fe3537715f9e5ae191112a98915cec620c707a5) | `2fe3537715f9e5ae191112a98915cec620c707a5` | Python 3.12 in `reference/.venvs/aequilibrae` |

The ActivitySim checkout uses its own locked dependencies. AequilibraE runs from the compiled wheel with the versions in [requirements.txt](aequilibrae/requirements.txt). Its checkout supplies the matching source for inspection. The two environments use different pandas versions. Comparisons that exercise unstable sorting and tied quantiles target the pinned Windows wheels.

Rebuilding the ActivitySim examples requires an x64 processor with AVX2. NumPy can assign different positions to equal values on processors with wider vector instructions. Those positions affect which households fall in each quantile. The verification script selects [NumPy 2.2.6's AVX2 instructions](https://github.com/numpy/numpy/blob/v2.2.6/numpy/_core/tests/test_cpu_features.py#L193-L232) and single-threaded OpenBLAS with its Haswell kernels. It checks the loaded libraries and the ordering of 4,097 records against a run on an AVX2 computer with the default settings. The script restores the process settings after the ActivitySim builders finish. The Rust summary calculation reproduces that order in scalar code.

## First run

Use PowerShell 7 at the repository root on Windows x64. Install Git, uv, Python 3.11 or later for the driver and regional audit, the [pinned Rust toolchain](../rust-toolchain.toml) and MSVC build tools. Allow space for both checkouts, generated inputs, test binaries and a fresh comparison ledger. Building all fixtures can take hours.

```powershell
python -B reference/setup.py
python -B reference/setup.py --check-versions
pwsh -File scripts/verify-parity.ps1 -BuildFixtures -CheckEmbedded -Jobs 2
```

Setup checks the exact source revisions and rejects modified or unexpected files in the upstream trees. It checks both installed package lists against [locks](locks/). The editable ActivitySim path becomes a repository-relative name only after verifying the checkout. Investigate dependency differences before changing a version record.

The [verification script](../scripts/verify-parity.ps1) controls fixture order. It builds the Sioux Falls, transit, distribution, route, path, MTC, optional model, input, timing, summary and other test cases, then runs the locked Rust workspace tests. The main MTC builder also checks the small regression example against the upstream expected output. The builders run the source software. Their documentation distinguishes published examples, adapted configurations, synthetic edge cases and expected upstream errors.

On computers with limited memory, use `-Jobs 1`. The script limits concurrent Rust tests to two, or one with that setting, unless you set `RUST_TEST_THREADS` yourself. Each of the two full base runs includes all 5,000 households and all five output steps.

On Windows, `-MinimumFreeCommitMiB 6200` waits for at least 6,200 MiB of available committed memory capacity before starting each Python or Cargo command. This optional check stops after two hours of waiting. It cannot reserve memory, predict peak use or control the programs Cargo starts.

For the three base output cases, [the observer](activitysim/run_activitysim_usage.py) records the grouping of used and unused skim keys without changing the returned values. The [summary builder](activitysim/build_summary_pipeline.py) uses `--include-staged` to check both the small regression files and the sampled population. The [extended builder](activitysim/build_disaggregate_fixtures.py) and [CSV builder](activitysim/build_output_fixtures.py) use a fixed Python hash seed for reproducible captures. See the [coverage notes](../docs/research-notes.md) for configuration limits.

## Repeat a comparison

After the full build, reuse unchanged fixtures and clean checkouts with the following command.

```powershell
pwsh -File scripts/verify-parity.ps1 -CheckEmbedded -Jobs 2
```

Rebuild fixtures whenever a source, builder, reference dependency or model pack that supplies inputs changes. The setup script accepts `--check` for a source-only verification. An existing fixture cache does not require the two Python test environments for every Rust run.

Each run gets a new identifier and a fresh ledger under `target/parity-runs`. Tests fail on missing required fixtures. The report checks ledger identities and outcomes. The comparison with [the embedded report](../docs/parity-ledger.md) allows different run identifiers and line endings. A test count, a ledger row and the number of values compared are different measures.

When a reviewed change adds or corrects a test, regenerate the report from a complete passing run, inspect the changes, then repeat the check independently.

```powershell
pwsh -File scripts/verify-parity.ps1 -Report docs/parity-ledger.md -Jobs 2
pwsh -File scripts/verify-parity.ps1 -CheckEmbedded -Jobs 2
```

Do not replace the embedded report with output from a filtered test or reuse old comparison directories. Declare tolerances in [the plan](../docs/plan.md) and in `tm-parity` before extending a port. Inspect the first divergent input, intermediate quantity, choice or random draw when a test fails. The engine tests and packaging checks are separate. See the [desktop instructions](../apps/desktop/README.md).

## Audit a completed regional run

Use the paths shown by the desktop app. From the repository root the Rust command below reads a finished run, verifies all recorded model files and reports the repeatable results signature. A mismatch returns a nonzero status without updating the folder. The desktop app makes the same comparison when opening results.

```powershell
cargo run --locked -p tm-run --bin travel-model -- verify --run 'C:\study\run'
```

The development `check` command verifies the original manifest and writes a separate comparison under `exports/`. The published v0.1.0 command replaces the observations and manifest. Use a copy with that release. Neither command authenticates the person who created a run.

### Check the same study across worker counts and restarts

Use separate, empty output folders and the same downloaded files. The following commands use Lamoille County, Vermont, seed 1 and the standard pack. Prepare the cache with the app first. Run these commands from the repository root. Use a different cache path if **About** lists one.

```powershell
cargo build --locked --release -p tm-run --bin travel-model
$model = (Resolve-Path 'target/release/travel-model.exe').Path
$cache = Join-Path $env:LOCALAPPDATA 'io.github.nfredmond.travel-model/data-cache'
$study = @('run', '--county', '50015', '--seed', '1', '--cache', $cache, '--offline', '--pack', 'packs/mtc-tm1')
& $model @study --out runs/one --threads 1
& $model @study --out runs/four --threads 4
& $model @study --out runs/resume --threads 4 --stop-after build-skims
& $model @study --out runs/resume --threads 4 --resume
python -B reference/audit_region.py runs/one --repeat runs/four --repeat runs/resume
```

The audit verifies every folder against its own file inventory. It requires the same seed, build, model settings and recalculated results signature. It checks the order of all nine stages and reports the worker setting and stages reused in each final attempt. A `threads` value of zero means the app selected workers automatically. For this example, expect one, four and four workers. Only the last run should list any reused stages, seven through `build-skims`. The audit rejects identical timing records, including a copied folder. These checks cannot authenticate an execution history.

The signature covers the model inputs and results. It excludes timing, provenance, notices and comparisons with observations that can change. A different seed or setting defines a different study. To review that kind of difference, use **Compare with a saved run** in the app.

For a timing comparison, use only the two uninterrupted runs. A restart records just its final attempt. Check the build, seed, source files, cache state, iteration count and outputs first. Run one case at a time. Alternate the order across repetitions and record other workloads. Report elapsed time, peak process working set, output size and the spread across attempts. An automatic worker setting does not identify how many cores were busy.

Read the nine stage durations under `timings.stages` in `timings.json`. Under `timings.steps`, compare `iteration_total` and `traffic_assignment` by iteration. Assignment time is part of the iteration. A step summed over batches can overlap other work. Adding all step durations overstates elapsed time. Keep machine readings separate from model estimates and verify the results again after any optimization.

### Reconstruct model totals

For an independent check, replace the three example paths with the finished run, its matching data cache and the exact installed model pack. Use the standard library in Python 3.11 or later.

```powershell
python -B reference/audit_region.py 'C:\study\run' --cache 'C:\study\data-cache' --pack 'C:\study\packs\mtc-tm1' --require-routes
```

The [audit](audit_region.py) checks file sizes, original bytes and the model signature. It reconstructs totals for the first run named on the command line. It reconciles mapped traffic with the directional CSV, reconstructs passenger car equivalents from capacity, period hours and directional ratios, and checks the share of lane miles over capacity. It requires the Boolean `two_way` map field. The app can open older studies and marks missing directions as unknown.

The audit replays each stopping decision using the saved schedule, changes in traffic and travel times, and the assignment gaps for all five periods. It checks the switch to adjusted constants and counts successive full iterations in the final average. A study that missed a target can pass the audit if it reports that result correctly.

If the run still has its working files, add `--feedback-state` for a second check.

```powershell
python -B reference/audit_region.py 'C:\study\run' --feedback-state
```

The audit counts people and tours from the household and person tables and the joint tour rosters. It checks the trip records against the tours, recomputes mode and purpose totals, and compares departures and arrivals by zone. It checks resident auto trips before boundary adjustments separately from the final vehicle demand. For an archived study it weights each zone's mean trip length by the trips that started there.

With `--feedback-state`, the audit instead reads `DIST` in `work/state/skims.bin` to recompute trip lengths and resident vehicle miles from the ordered zone pairs. It also reads `work/feedback/state.json` and compares the saved assignments with the road and zone files. It rebuilds the average vehicle loads, passenger car equivalents and congested times for each road direction and period. When exactly two full assignments form the average, the prior load equals twice the mean minus the latest load. The audit then routes both sets of loads independently and checks both reported percentage changes.

A single assignment has no earlier assignment to compare. A longer average does not identify the penultimate assignment. In both cases the report sets `reconstructed_last_pair` to `false`. This check does not recreate the household decisions or solve the equilibrium assignment again. Omit the option for a study archived without its working files.

It also checks boundary flows and reconstructs the route table from matched sections. The optional cache check independently reads the original Census files for primary jobs and boundary flows. The pack check rehashes every file including optional configurations and compares the archived source, units, limitations and model status. A matching pack is required for this check. Older runs may lack the saved description.

With an intact copy of the data cache, add `--all-sources` to the command with `--cache`. The audit checks the source name, publisher, URL, vintage, retrieval date, terms and attribution in each record. It also verifies the size and SHA-256 of each recorded file. Records that share a file count once toward the byte total. The report lists dataset IDs with no four-digit year in their vintage. A download date or service period may differ from the date of the observation. A matching checksum establishes that the file agrees with the saved record. It cannot establish that a publisher's description is correct.

Use `--require-routes` only when testing a run expected to have an HPMS route comparison. Gaps in observed data can preclude that comparison. The audit checks arithmetic and provenance. It cannot establish calibration.

```powershell
python -B reference/test_setup.py -v
python -B -m unittest discover -s reference -p test_audit_region.py -v
```

The two source trees, Python environments, generated fixtures, caches and per-run ledgers stay outside version control. The published model configuration files and their license texts live in [the donor pack](../packs/mtc-tm1/README.md).

### Working files and repeated comparisons

A development build records the SHA-256 and size of each working file used to reconstruct a comparison under `observation_inputs` in the original manifest. The independent `--feedback-state` audit checks these records against fixed paths and reports earlier builds without them as unverified for this step. A normal results audit still works on an archive without the working folder. The repeatable signature excludes working files and later observations.

The development command `travel-model check --run FOLDER --offline --cache CACHE --pack packs/mtc-tm1` creates a separate folder under `exports/`. Keep the original manifest. Each comparison has a receipt in `comparison.json` with the original manifest hash, build identities, pack, model signature and checksums for its four files. The observations file records only the public data read for that comparison. An earlier study without working checksums also needs `--allow-unverified-work` and an explicit cache. This option cannot override a damaged output or a recorded working checksum mismatch. A partial export is incomplete. Repeat the command to create a fresh copy.

Use the [comparison audit](audit_comparison.py) to verify the original inventory, working files and one completed export. Supply the original study folder, the comparison folder and, if available, the SHA-256 of `comparison.json` from a separately kept record. The optional cache is the one used for the later observations. The program makes no requests and writes no study files.

```powershell
python -B reference/audit_comparison.py $run $comparison --expect-receipt $recordedHash --cache $comparisonCache
```

With no trusted hash, the audit checks consistency only. With no cache, it checks the saved inventory file but cannot confirm the source bytes. An earlier run can match a later receipt and still lack working checksums at the original date. Inspect `working_files_verified_at_original_run`. A value of `false` means the reconstruction remains unverified. The audit requires the working files and the 0.1.0 or later results signature format. For an adjusted study, `confirmed_target_groups` counts the labels in the report and digest that match the original dated source and first-pass observations. The audit reconstructs the five rescaled mode targets. It rejects a revised observation labeled as fitted. It does not recreate the transportation comparisons from raw source files.

### Audit a local count report

Use the same UTF-8 observation file the application read and the JSON it exported. If you pasted text into the app, use the normalized line endings from the text area. File selection preserves the original bytes.

```powershell
python -B reference/audit_counts.py runs/one observations.csv report.json
python -B -m unittest discover -s reference -p "test_audit*.py"
```

The [independent check](audit_counts.py) verifies the study, observation and network hashes. It rebuilds the match decisions, coverage, signed differences, absolute and squared errors, and screenline totals from the source files. It uses Python's standard library for development only. The report and CSV contain the supplied observations. Keep both outside version control. A passing audit cannot establish whether the station location, day, screenline or declared holdout is suitable.

Supply `--calibration FILE.geojson` or `--holdout FILE.geojson` to check a role-specific export. Read it in a GIS as well. Opposing directions can occupy the same line. See [GIS review](../docs/local-evaluation.md#gis-review).

### Audit repeated seeds and unexplained zeros

Use the complete list of study folders in the signed-off experiment, including both settings for each seed. The [paired check](audit_pairs.py) requires complete measurements. It checks the common input hashes, original settings, source inventory, observed values and vintages, original target labels, HPMS coverage, every pair and summary, and the seeds showing opposite changes in mileage and section error. It rebuilds data fingerprints from the saved JSON and preserves the spelling of floating-point numbers. A missing result needs review. Do not remove a seed to make the check pass.

```powershell
python -B reference/audit_pairs.py pairs.json runs/a1 runs/b1 runs/a2 runs/b2
python -B reference/audit_route_access.py runs/a1 123 AB --period AM
python -B reference/audit_station_access.py runs/a1 123 AB --period AM
```

Replace the example link, movement and period with one from the saved road table. The [route diagnostic](audit_route_access.py) asks whether any fastest path between different internal zones could contain that movement at the saved costs. It includes ties and all car connectors. The extra cost of forcing a movement is a lower bound because a walk can double back. The diagnostic excludes demand, external stations and earlier assignment iterations. A possible path need not carry any trips. See [the technical guide](../docs/evidence-tools.md) for the complete workflow.

The [station diagnostic](audit_station_access.py) checks the positive external origin and destination pairs from the final iteration. It requires verified directional station connections and an interior movement. It fixes each possible entry and exit in turn. The common station access costs then cancel. A tie can occur only on a less attractive crossing, so possible pairs are an upper bound. Read [the routing limits](../docs/methods-review.md#network-and-boundary-risks) alongside the results.

For new studies, the regional audit independently reconstructs the reachable links from zone connectors and station nodes with `--feedback-state`. It rejects a positive vehicle load on an unavailable road. With `--cache`, it also compares every reported outside county, name, workplace year and primary job count with Census files. An older study without a county table has no result for that check.
