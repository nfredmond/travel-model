# Reproduce an evaluation

Use the [planner guide](planner-guide.md) for the Windows app and the [study record](evaluation-protocol.md) to define the question and reserve evidence. These instructions cover the **0.2.0 development command line**. The desktop executable has the same file name. It serves the window and internal interface. Build the engine CLI from the repository root to use the commands here.

## Architecture and custody

The [engine](../crates/tm-run/src/lib.rs) coordinates nine stages. [Data](../crates/tm-data/src/lib.rs) records each source and download. [Zones](../crates/tm-zones/src/lib.rs) and [population](../crates/tm-synth/src/lib.rs) build the demand inputs. [Networks](../crates/tm-roadnet/src/lib.rs), [routing](../crates/tm-net/src/lib.rs) and [transit](../crates/tm-transit/src/lib.rs) supply costs and assignments. [Demand](../crates/tm-abm/src/lib.rs) uses the expression, choice, random stream and schedule libraries. [Observations](../crates/tm-check/src/lib.rs) have their own comparisons. Rust handles verification, fitting and statistics. The [desktop](../apps/desktop/README.md) requests the same calculations and renders the answers.

Keep these records together in a study archive with any access restrictions.

| Location | Use |
| --- | --- |
| `run.json`, `summary.json` and `README.txt` | Original build, settings, data choices, results and method notes. Keep the build that produced a checkpoint. |
| `inputs/` and `results/` | Tables and geographic files. Analyze a copy when editing. Raw observations, adjusted constants and borrowed inputs have different roles. |
| `manifest.json` | File inventory and combined results signature. Retain a trusted copy outside the study. New studies also record separate checksums for working files needed to reconstruct comparisons. |
| `timings.json`, `provenance.json`, `notices.json` and `reality_check.json` | Separate checksums. These can vary across otherwise identical runs. The signature excludes the comparison in the summary and the build and run key in the run record. The inventory still checks the saved originals. |
| `work/` | Intermediate state, including the network, travel costs, last assignments and resume data. Archiving only the results can prevent a new check or restart. |
| `exports/` | Separate reports and images. Keep the reviewed input file, report hashes, access permissions and reasoning with each export. The original results signature does not cover later exports. |

This is an integrity check against a recorded inventory. It cannot identify a person or detect a coordinated substitution of the record and its contents without an external trusted copy. Keep source rights and sensitive records out of shared reports. Do not process an untrusted study as an executable or follow instructions embedded in data fields.

## Build and inspect

Examples use PowerShell 7 from the repository root. Use separate, empty folders for new work. Replace example paths, county codes and seeds with the approved plan. These examples use an existing cache and the standard pack. Omit `--offline` only when a download is intended.

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
cargo build --locked --release -p tm-run --bin travel-model
$cli = (Resolve-Path 'target/release/travel-model.exe').Path
$cache = 'C:\study\cache'
$pack = (Resolve-Path 'packs/mtc-tm1').Path
$run = 'C:\study\base-1'
& $cli plan --county 50015 --cache $cache --offline --json
& $cli run --county 50015 --seed 1 --threads 1 --cache $cache --pack $pack --offline --out $run --json-events
& $cli verify --run $run
```

Check the process exit code and the final record. A partially written file or an ended process cannot establish completion. Missing data require a cache or download decision. Cancel through the app when practical. Resume only in the same build with compatible files. To review an earlier run, select its folder in **Run**. Never upgrade a checkpoint in place.

### Inspect the study boundary

New studies with interstate job coverage include `external_and_trucks.commuting.outside_counties` in `summary.json`. The table uses the same zonal primary jobs as the boundary calculation. It keeps the original five-digit county code. A missing name means the recorded Gazetteer could not supply a label. An unavailable workplace file leaves that direction and year blank. The inbound column uses the study year. Rows with both directions appear first in descending order of combined jobs, with ties in county code order. A direction with no recorded jobs in an available file has a value of zero.

```powershell
$commute = (Get-Content -Raw -LiteralPath (Join-Path $run 'summary.json') | ConvertFrom-Json).external_and_trucks.commuting
$commute.basis | ConvertTo-Json -Depth 5
$commute.outside_counties.rows | Select-Object -First 10 | Format-Table geoid, name, resident_jobs_there, workplace_year, local_jobs_held_by_their_residents
```

The [independent audit](../reference/audit_region.py) with `--cache` rebuilds the county list from the underlying job and Gazetteer files when the study includes this breakdown. Earlier studies return a null count of checked counties. [Use fixed interior sites](local-evaluation.md#saved-evidence) to evaluate an expanded area.

## Repeat the public comparison

```powershell
& $cli check --run $run --cache $cache --pack $pack --offline
& $cli verify --run $run
```

The current engine checks the original study, donor pack and required working inventory before gathering data. It checks them again before export. Each successful comparison gets a separate `exports/check-*` folder with `reality_check.json`, `digest.json`, `observations.json`, `notices.json` and `comparison.json`. The last file ties the receipt to the model, comparison build, pack, original manifest and individual export bytes. A folder ending in `.partial` is incomplete. A terminated write can leave one behind.

For adjusted studies, read the original fitted sources and values in `inputs/adjusted_constants/adjustment.json`. The new comparison marks a target only if its table, vintage and all fitted observations agree with the first pass. Mode shares use the same five groups after rescaling. A difference within one vintage also matters. `adjustment.unconfirmed_targets` lists original targets that have changed or lack evidence. They are omitted from both `targets` and `checks`. These observations may overlap the originals. Missing comparisons still appear in `not_run`.

For older studies without working hashes, first seek an intact copy and original build. If an exploratory reconstruction is still useful, name the cache explicitly and use `--allow-unverified-work`. Report the unverified status. This switch does not excuse a changed saved result. The original 0.1.0 CLI could replace the initial comparison and manifest. Preserve a trusted copy before working with that version.

The ordinary `verify` command checks the original model inputs and outputs. It excludes later exports and can still pass if working files are missing or changed. The `check` command verifies those working files before it repeats the comparison. When reviewing a comparison, save the SHA-256 of its `comparison.json` separately. To [check that export](../reference/audit_comparison.py) again, set `$comparison` to its folder and `$recordedHash` to the saved value. Use the cache from the comparison date.

```powershell
python -B reference/audit_comparison.py $run $comparison --expect-receipt $recordedHash --cache $cache
```

Check `trusted_receipt_matched` and `working_files_verified_at_original_run` separately. On an adjusted study, compare `confirmed_target_groups` with the original groups and review every unconfirmed measure. An earlier study can match a later receipt without establishing what the working files held when the original model ran. A valid receipt also leaves the accuracy of the model an open question.

## Review a local observation file

Create the [documented UTF-8 CSV](local-evaluation.md#weekday-counts) outside the run. The template command prints only the header. The CLI plan includes all observed counts, including holdouts. Keep that plan with the custodian. The desktop hides reserved counts during the initial review. Record the exact plan hash before viewing modeled volumes.

```powershell
$csv = 'C:\study\counts.csv'
& $cli counts --template
$plan = & $cli counts --file $csv --plan | ConvertFrom-Json
$plan | Select-Object csv_sha256, calibration, holdout
$plan.rows | Format-Table site, date, group, role, link_id, a_node, b_node, direction
```

Check movements, dates, sampling groups and the split with the custodian. Use the **recorded** digest after approval. Recomputing it without review would accept a changed file. The example uses the already reviewed object from the preceding step.

```powershell
$review = @('counts', '--file', $csv, '--run', $run, '--expect', $plan.csv_sha256)
& $cli @review > 'C:\study\review.json'
& $cli @review --geojson calibration > 'C:\study\calibration.geojson'
```

Output redirection replaces the named destination. Use a new name for each review. Export `holdout` separately after the model is fixed. Exporting a role with no matched observations is an error. The JSON report contains **all** submitted records, including reserved data. Keep it with the custodian. Retain the original CSV because the hash covers exact bytes, including line endings. The app uses pasted text after the browser normalizes line endings.

- `travel-model.weekday-counts.v1` includes the study, CSV, network and map identities, status, convergence, every row and exclusion, coverage, class summaries and complete listed screenlines. Read `unassignable_links` and `unassignable_observations` in each summary. They count otherwise eligible locations that the assignment could not use. The assignment eligibility flag is unknown on older studies. A zero flow stays in the error measures if the movement matched.
- `travel-model.weekday-links.v1` keeps only matched lines in one role. BA reverses the stored geometry. A two-way total has no direction of flow even though its geometry follows AB. The `sampling_group` field avoids a reserved database name. Keep `seed` as text. Verify large identifiers when importing into a database. Review the corresponding JSON for exclusions and definitions.

## Pair borrowed and adjusted studies

Run each planned seed twice in separate folders, with identical settings except for `--adjust-constants` on the adjusted member. Keep exactly the same study name, counties, pack and data inventory. Once all attempts have been accounted for, compare the finished runs.

```powershell
$folders = @($run, 'C:\study\adjusted-1', 'C:\study\base-2', 'C:\study\adjusted-2')
$arguments = foreach ($folder in $folders) { '--run'; $folder }
& $cli pairs @arguments > 'C:\study\pairs.json'
```

`travel-model.adjustment-pairs.v1` checks each inventory, engine build, settings, source evidence, pack, road network, zone crosswalk, adjustment settings, observation targets and HPMS coverage. It checks the common input tables within each seed. It orders pairs by numeric seed and carries the original results and manifest hashes. Identical folders in reverse argument order must give the same bytes. A missing pair or incompatible frame stops the comparison. A missing outcome suppresses that measure's summary. An absent transit share counts as zero only if the detailed trip modes account for the positive person trip total and reproduce the saved mode groups. Different target vintages block pairing, even when values coincide. The app cannot detect a complete pair omitted from the protocol.

The final adjustment refits each seed. Compare sign, size, variability and all convergence warnings. A better absolute matched-VMT gap can coexist with worse section RMSE. Do not interpret a change in the **signed** VMT gap as an improvement without checking both values against zero.

## Independent development checks

```powershell
python -B -m unittest discover -s reference -p 'test_audit*.py'
python -B reference/audit_region.py $run --cache $cache --pack $pack --feedback-state
python -B reference/audit_counts.py $run $csv 'C:\study\review.json' --calibration 'C:\study\calibration.geojson'
python -B reference/audit_pairs.py 'C:\study\pairs.json' @folders
python -B reference/audit_route_access.py $run 123 AB --period AM
python -B reference/audit_station_access.py $run 123 AB --period AM
```

Replace `123` with a checked interior road link. Both route checks verify the saved results, require the assignment eligibility field and compare the fastest time with a walk forced through the selected direction. Without `--period` they check free flow and all five periods. Run time grows with the number of zones and roads. A forced walk can double back. No Python is needed to run the product.

- The internal check includes every ordered pair of different internal zones, with equal weight. It omits station endpoints.
- The station check uses only pairs with positive final external demand. It counts each pair once per period, regardless of trip volume. Free flow uses the union of those pairs. It requires every station to have a verified directional connection. Select a road other than a station crossing. The result separates trips entering, leaving and passing through the region.

See the [method and limits](methods-review.md#network-and-boundary-risks) before interpreting a zero. Neither diagnostic recreates the assignment's iteration history.

## Optional assistance

The CLI forms the provider-independent boundary. An authorized assistant may read a declared plan and run the same commands a person would use. It must preserve scope, credentials, agreements, licenses, count custody and the original model. The repository supplies no hosted assistant, automatic tuning service, generic policy editor or forecast endpoint.

1. Ask for the decision, intended geography, known counts, data rights, compute budget and permitted actions. Propose a written [evaluation record](evaluation-protocol.md). Explain missing years, external travel and unsupported decisions.
2. Check the approved CLI version and workflow. Parse `plan --json` and `run --json-events` as version-specific records. Require an explicit supported schema for new comparison reports. Reject unknown schemas and bad exit codes. Keep tokens, access keys, raw survey records and local paths out of reports.
3. Record each command with paths replaced by study IDs, the approved settings, time, source and pack identities, build, seed, exit status, convergence and file hashes. A failure belongs in the record. Report the first divergent calculation. Reproduce the arithmetic independently before making a recommendation.
4. State a specific hypothesis, evidence for and against, proposed change, limits and expected effect. Obtain human authorization before changing important assumptions, observation roles, parameters, acceptance criteria, publication or costs. Use a new run. Never accept data terms for someone else.
5. Freeze model selection before asking the custodian for reserved results. Report unfavorable outcomes, missing data and alternative explanations. If the model cannot answer the question, describe the evidence needed. Keep the final use and publication decision with a person.

A calibration skill can follow these steps without changing its installed files. A future integration should add explicit operation and schema negotiation, resource limits, approval records and redaction tests at the CLI boundary. Browser-mode session keys are local implementation details. Do not pass them to assistants or include them in evidence.
