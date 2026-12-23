# Desktop app

This source builds the **0.2.0 development preview**. The [distribution guide](../../docs/distribution.md) covers the public download, prior studies, upgrade checks and signing options. See the [development record](../../docs/milestone.md) for tests and open issues.

For the Windows walkthrough, see the [planner guide](../../docs/planner-guide.md). The Tauri 2 app uses Rust and TypeScript. A run models one weekday. Review the local evidence in every case.

The engine uses methods from ActivitySim 1.6.0 and AequilibraE 1.7.2. See the [source comparisons](../../docs/parity-ledger.md) and [third-party notices](../../THIRD-PARTY-NOTICES.md).

1. **Pick a region.** Search counties, MPOs, and places, or click counties on a map, and end with a named set of whole counties. An MPO's counties are found by measuring how much of each county lies inside the MPO boundary; a place's counties come from the 2020 Census place-by-county list.
2. **Review the data found.** For the chosen region, every dataset the model inputs read, with source, year, size, terms, and the gaps and notices the data layer raised; then download what is missing, with progress, cancel, and resume.
3. **Run the model.** Start a run of the region with a seed, watch its nine named stages, stop it, and resume it, also after the app was closed. Earlier runs are listed, and a run folder made by the command line can be opened by its path.
4. **Results.** One finished run, read from its run folder: an overview of totals, a map of road volumes and zone measures, charts, the reality check, data sources, the donor model and what is not modeled, and the run's notices. The model status label stays in view on every results view and is drawn into every saved map image.
5. **About.** Version, status, where the app keeps its files, the parity ledger, and the license notices of the bundled map packages.

A run is `tm_run::run`, the same call the `travel-model` command line makes, so the app and the command line write the same run folder. Every result is uncalibrated: the coefficients are borrowed from MTC Travel Model One. The app downloads public data only when the planner opens a screen that needs it, presses Download, or starts a run. It has no updater and no telemetry.

| Part | Version |
|---|---|
| Tauri (Rust crate) | 2.12.5 |
| tauri-build | 2.7.4 |
| Tauri CLI (`@tauri-apps/cli`) | 2.12.4 |
| Vite | 8.3.8 |
| TypeScript | 7.0.2 |
| MapLibre GL JS (`maplibre-gl`, BSD-3-Clause) | 6.16.0 |
| Rust | 1.100.0, from the repository's `rust-toolchain.toml` |

The front end is plain TypeScript with no interface framework. Its one runtime package is MapLibre GL JS, which draws the county map from Census outlines the app downloads itself: no map tiles, no glyph server, and no map account. The front end calls the Rust side through `window.__TAURI__`, which Tauri injects (`app.withGlobalTauri`), so `@tauri-apps/api` is not needed. The Rust side uses the repository's `tm-data` crate for every download.

## Layout

| Path | Contents |
|---|---|
| `index.html`, `src/` | Front end: page markup, `main.ts` (navigation, about page), `region.ts` (screen 1), `data.ts` (screen 2), `run.ts` (screen 3), `results.ts` with `results-maps.ts` and `results-check.ts` (screen 4), `resultmap.ts` (the results map and the saved image), `charts.ts` (SVG charts), `ledger.ts`, `map.ts`, `api.ts` (the one call function and the response shapes), `dom.ts`, `styles.css` |
| `src-tauri/` | Rust side, its own Cargo workspace (the root workspace excludes `apps/`) |
| `src-tauri/build.rs` | Embeds `docs/parity-ledger.md` and the front end's license notices at build time |
| `src-tauri/src/ledger.rs` | Reads the ledger Markdown into sections and rows, with unit tests |
| `src-tauri/src/api.rs` | The commands of screens 1 and 2, background tasks, saved settings and region |
| `src-tauri/src/api/runs.rs` | The commands of screens 3 and 4: start, resume, and list runs, read a run folder, save a map image; tests in `api/runs/tests.rs` |
| `src-tauri/src/server.rs` | Browser mode: a local HTTP server on the standard library, one thread per connection |
| `src-tauri/src/instance.rs` | The one-copy-per-data-folder lock (`state\instance.lock`) |
| `test-output/` | Screenshots from browser-mode checks (git-ignored) |
| `src-tauri/tauri.conf.json` | Window, security policy, and installer settings |
| `src-tauri/icons/` | Icons generated from `assets/icon.svg` |
| `scripts/self-test.ps1` | Runs `--self-test` and checks its exit code and output |
| `scripts/third-party-notices.mjs` | Writes the license notices of the bundled npm packages (`pnpm notices`) |

## Run in development

Requires Node 24, pnpm, the Rust toolchain, the Visual Studio 2022 C++ build tools, and the WebView2 runtime (part of Windows 11). See `CLAUDE.md` at the repository root if `cargo` is not found.

```powershell
cd apps/desktop
pnpm install --frozen-lockfile
pnpm tauri dev
```

`pnpm tauri dev` starts Vite on port 1420 and opens a debug build of the app that loads the page from Vite. Other checks:

```powershell
pnpm build                      # type check and build the front end into dist/
node --test "scripts/*.test.mjs"
node scripts/third-party-notices.mjs --check
node scripts/rust-notices.mjs --check --require-complete
cd src-tauri
Remove-Item Env:\TM_PACK_DIR -ErrorAction SilentlyContinue # exercise resource discovery
cargo test --locked             # commands, browser-mode server, ledger parser
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

## The parity ledger in the window

`src-tauri/build.rs` reads `docs/parity-ledger.md` from the repository root when the app is compiled and embeds it in the binary. The [workspace verification script](../../scripts/verify-parity.ps1) generates it from a fresh complete test run. Use the [reference instructions](../../reference/README.md) to check or update it. If the file is missing or has no rows, the window says "No comparisons recorded yet." The window shows only what the file contains.

Rebuild the app after generating a reviewed ledger. About and the model details page retrieve 50 comparisons at a time. Search matches words in the source and row. The release self-test checks the embedded bytes and row count against the file.

`TM_PARITY_LEDGER`, if set at build time, names a different file to embed. It exists to test the table rendering and is not used by the workflows.

## Where the app keeps files

| What | Default | Override |
|---|---|---|
| Downloaded public data (the cache) | `%LOCALAPPDATA%\io.github.nfredmond.travel-model\data-cache` | `TM_DATA_CACHE` |
| Settings, the chosen region, the download marker, the list of run folders opened from elsewhere (`opened-runs.json`), the instance lock | `%LOCALAPPDATA%\io.github.nfredmond.travel-model\state` | `TM_APP_DIR` (the folder that holds `state`, `runs`, and `data-cache`) |
| Model runs: one folder for each run, and one record file beside it | `%LOCALAPPDATA%\io.github.nfredmond.travel-model\runs` | `TM_APP_DIR` |
| The model pack (`packs/mtc-tm1`), read only | `packs\mtc-tm1` in the install folder | `TM_PACK_DIR` |

The app identifier sets the folder name. The About page lists the three folders. A cache folder can be copied to another computer, which then works offline for the same regions.

**The model pack.** A run needs the model pack. Both installers carry it as a resource (`bundle.resources` in `tauri.conf.json` maps `packs/mtc-tm1/` into the install folder), and the build copies it beside the binary, so `target/release/travel-model.exe` finds it too. The app looks in `TM_PACK_DIR`, then in `packs/mtc-tm1` in its resource folder, then in the same folder beside the program or in a parent folder (a development build finds the repository's copy that way). With no pack, the run screen says so and offers no run.

**One copy per data folder.** The first copy to start takes a lock on `state\instance.lock` and holds it until the process ends; the operating system releases it on exit or crash. A second `--serve` on the same folder prints one line of JSON with the error to standard error and exits with code 3. A second window opens but refuses every command with a message that names the folder. `--self-test` does not take the lock. If the lock file cannot be created, the app runs and prints a warning.

## Browser mode

```powershell
travel-model.exe --serve                 # any free port; opens the default browser
travel-model.exe --serve --port 47811 --no-browser
```

The same binary serves the same front end and the same commands to a normal browser, for locked-down PCs where the window cannot start and for automated interface checks. It opens no window. It prints `{"serving":"http://127.0.0.1:<port>/?session=<key>"}` and writes the same address to `state\browser-mode.json`. Stop it by ending the process. The server is standard-library Rust in `src-tauri/src/server.rs`; no web framework is used.

What the server accepts:

- **Addresses.** It listens on 127.0.0.1, and on `[::1]` at the same port when that address is free. It answers only requests whose `Host` is `127.0.0.1:<port>`, or `[::1]:<port>` or `localhost:<port>` when it holds the IPv6 address too. Any other `Host` gets 421.
- **Session key.** Each start makes a new 64-hex-digit key. Every command must carry it in the `X-TM-Token` header, or the server answers 401. The page reads the key from `?session=` in the address it was opened with and keeps it for the tab, so a reload works; a new tab opened without the key shows a message asking for the printed address. Page files need no key.
- **Commands.** `POST /api/<command>` with `Content-Type: application/json` and, when the browser sends one, a local `Origin`. Anything else gets 403, 405, or 415.
- **Limits.** Each connection has its own thread. A request must arrive in full within 5 seconds of the connection opening (408 after that), the answer must be taken within 30 seconds, and at most 32 connections are open at once (503 beyond that). An idle or slow connection does not delay any other request.
- **Files.** A path is percent-decoded, then each segment may hold only ASCII letters, digits, `.`, `_`, and `-`, with no leading or trailing dot and no Windows device name. A path that is not a file of the front end gets 404.
- **Errors inside a command.** A command that panics answers 500 with `{"error": "..."}` and the server keeps running. The window gets a rejected promise the same way.

## Commands

The window calls the Tauri command `api` with `{ cmd, args }`; browser mode posts `args` as JSON to `/api/<cmd>`. Both run `api::AppState::dispatch`. Errors come back as a rejected promise (window) or HTTP 400 with `{"error": "..."}` (browser).

| Command | Arguments | Returns |
|---|---|---|
| `app_info` | none | `name`, `version`, `identifier`, `mode` (`desktop` or `browser`), `ledger`, `cache_dir`, `state_dir`, `runs_dir`, `offline`, `has_third_party_notices` |
| `ledger_page` | `source`, `query`, `offset` | Up to 50 filtered rows, grouped by source, in report order. Empty strings select all sources and queries. |
| `third_party_notices` | none | `text`: the license notices of the bundled npm packages |
| `settings_set` | `offline` and/or `accept_nces_data_usage_agreement` (each true or false) | both settings |
| `picker_load` | optional `retry_missing` | Starts or resumes the background lookup. An active lookup returns its current status. Retrying keeps the county list usable and respects the current network setting. |
| `picker_status` | none | `loaded` means the county list is searchable. `partial` means the app still has optional sources to check. Returns `job`, `county_year`, `county_count`, `population_year`, `place_population_year`, `mpo_compiled`, `mpo_count`, `place_year`, `place_count`, `outline_year`, `map_year`, `problems`, `island_areas_note` and `sources` as available. |
| `picker_pause` | none | Stops only an active picker job. The current county list stays searchable. |
| `picker_map` | none | `counties` and `states`: GeoJSON FeatureCollections with `geoid` and `name` properties |
| `picker_map_detail` | `bounds` (west, south, east, north) | Detailed outlines for a local window if available |
| `picker_search` | `text` | `hits`: up to 8 of each kind, `{kind, id, label, population}`, kind `county`, `mpo`, or `place`; `county_matches`, `mpo_matches`, `place_matches` (every match, including those not in `hits`); `per_kind`; `note` (set when the search names an Island Area or a retired Connecticut county code) |
| `picker_expand` | `kind`, `id` | `name`, `counties` (pre-checked) and `left_out` (each `{geoid, can_add, name, share, overlap_m2, reason}`), `method` (how the list was made), `outline` (GeoJSON, MPOs only). `can_add` is false for a county code that is no longer in the county list |
| `county_facts` | `geoids` (list) | `counties` in selection order (`{geoid, name, usps, state, land_area_m2, population}`), `default_name` in county code order, `population` (sum, or null if any county lacks one), `population_year`, `land_area_m2`, `land_area_year` |
| `region_get` | none | `region` (`{name, counties}` or null), `interrupted` (`{region, started_utc}` or null) |
| `region_set` | `name`, `counties` (five-digit GEOIDs) | `region`. Refuses an empty list, a code that is not in the loaded county list, a name over 120 characters, and any change while a check or download runs |
| `data_plan` | none | Starts a check of the saved region; returns `data_status` |
| `data_prioritize_zones` | `check_id`, `region` | Stops the matching online check when the region needs block group files. Wait for that job to finish before requesting the boundaries. |
| `data_fetch_zones` | `region` from the displayed check | Downloads missing Census block group boundaries for the selected states and checks all sources again. The app rejects a region that has changed. |
| `data_fetch` | none | Starts a download followed by a check; refused when offline |
| `data_status` | none | `job`, `report`, `region`, `zone_preview`, `offline`, `interrupted`, `cache_dir`, `nces` (`{accepted, agreement}`) |
| `job_status` | none | `job` |
| `job_cancel` | none | `cancelled`: true when a task was running and was told to stop, false when nothing was running. This is how a run is stopped |
| `run_status` | none | `job` (the running or last task of any kind), `run` (the run started or resumed since the app opened, or null; see below), `region`, `offline`, `include_private_schools`, `pack_found`, `pack_dir`, `runs_dir`, `cache_dir`, `default_seed` (1), `max_seed`, `stages` (the nine stages, each `{id, title, does, typical}`), `times_source`, `model_status`, `zone_preview` (estimated count, year and base table bytes if known), `run_options` |
| `run_start` | `seed` (0 to 4,294,967,295, default 1) and optional booleans `single_worker`, `adjust_constants`, `telecommute`, `vehicles`, `school_escorting`, `mtc_volume_delay`, `explicit_error_terms` | Starts a run of the saved region in a new folder under the runs folder; returns `run_status`. Refused with no region, with no model pack, and while any task runs |
| `run_resume` | `id` (a run the app started) and optional `single_worker` | Continues that run from its last finished stage, with the seed, region name, and private-school choice it began with; returns `run_status`. Refused for a finished run and for a run another build began |
| `runs_list` | none | `runs` (see below), `runs_dir` |
| `run_open` | `path` (a full path; quotes around it are dropped) | `run`: the entry for that folder, which must hold a `run.json` this program wrote. A folder outside the runs folder is remembered in `state\opened-runs.json` |
| `run_forget` | `dir` | `removed`: true when the folder was on the list of opened folders. Nothing in the folder changes |
| `run_results` | `dir` (a finished run folder) | `dir`, `model_status`, `run` (`run.json`), `finished_utc` (from the run timings when available), `integrity` (saved file checks), `summary` (including a reconstructed target assessment where applicable), `through_pairing` (verified station crossings or null), `notices`, `provenance` (`{about, records, notices}`), `timings` (`{stages}`), `reality_check` (see below), `zones` (`{file, columns, rows}` from `results/zone_summary.csv`), `pack` (saved donor description and installed status) |
| `run_geojson` | `dir`, `layer` (`links`, `zones`, or `centroids`) | `file` (the path inside the run folder) and `geojson`, as the run wrote it |
| `counts_prepare` | `csv` text | Site identities, roles, totals by role and exact CSV SHA-256. Reserved vehicle counts are null. No model values. |
| `run_counts` | `dir`, `expected_results_sha256`, `csv`, `csv_sha256` | Check both roles together. Return the calibration `review`, number of `reserved` records and full `report_sha256`. Supply that digest and `review_holdout: true` for a separate holdout view. A digest and `map_role` request the matching single-role GeoJSON without saving. |
| `run_export_counts` | The same inputs plus `report_sha256` and optional `map_role` | Recompute and compare the full digest before saving JSON in `exports`. A map role of `calibration` or `holdout` selects just the matched GeoJSON lines for that role. A holdout map or any export containing reserved records also requires `review_holdout: true`. |
| `run_pairs` | `dir`, `expected_results_sha256`, `other_dirs` | Reverified report for at least two complete borrowed and adjusted pairs, with `report_sha256`. |
| `run_export_pairs` | The same inputs plus `report_sha256` | Recompute and save the matching JSON report in `exports`. |
| `run_show_folder` | `dir` (a run folder) | `opened`: the folder shown in File Explorer |
| `run_export_image` | `dir`, `name`, `png_base64` (PNG, optional data URL prefix, up to 24 MB), `expected_results_sha256` (the open run's signature, or null if the image carries the file warning) | Returns `path`, `folder` and `bytes`. The image goes into `exports` in the run folder. In browser mode this command allows up to 33 MB. Other commands allow 1 MB. |

A `job` is `{id, kind, state, message, region, steps, file_label, bytes_done, bytes_total, error}`, where `kind` is `picker`, `plan`, `fetch`, or `run`, `state` is `running`, `done`, `failed`, or `cancelled`, `message` is a whole sentence the screen shows as written, and `steps` is a list of `{id, title, state}`. One task runs at a time; starting another while one runs is refused. A task that panics ends as `failed` with the panic's message. A download in which any source failed ends as `failed`.

## Runs

**One run at a time, on its own thread.** `run_start` and `run_resume` call `tm_run::run` on a new thread, as the app's one background task. The engine's types are not `Send`, so everything the run builds stays on that thread; the page asks `run_status` once a second and draws what comes back. A run and a data check or download never run together.

**Worker choice.** The saved record holds the single-worker preference. Each eligible run can resume with one worker after an interruption. This changes parallelism and keeps the model settings and seed. The preview on the Run screen counts Census block groups with land in the selected counties when the boundaries are cached. Its base estimate is 156 bytes per zone pair. The estimate omits routing, transit, population and temporary demand calculations.

**Progress.** `run` in `run_status` is `{id, dir, region, seed, single_worker, resumed, state, started_utc, seconds, earlier_seconds, stages, current, iterations, max_iterations, converge_percent, downloads, notices, warning_count, warnings, failure, results_sha256}`. `stages` holds the nine stages, each `{id, title, state, seconds, message, done, total}`, where `state` is `waiting`, `running`, `done`, `kept` (finished by an earlier attempt and read back), `failed`, or `stopped`, and `message` is the run's own latest progress line. `iterations` lists the feedback iterations finished so far, each `{iteration, sample_share, households_simulated, volume_change_percent, skim_change_percent, converged}`; on a resumed run it starts with the iterations the earlier attempt finished. `downloads` maps active download slots to their labels and byte counts.

**Failures.** `failure` is `{kind, stage, message, missing, missing_count, advice, see_data_screen}`. `kind` follows `tm_run::RunError`: `usage` (the request cannot run as asked), `data` (public data missing or not downloadable; `missing` lists up to 50 files), `stage` (a builder or the model failed), `cancelled`, `file` (a file could not be read or written), or `internal` (a panic). `message` is the run's own text. `advice` says whether trying again will help, and `see_data_screen` is true when the data screen is where the problem is fixed.

**Where runs live.** A run started by the app is the folder `runs\<id>`, exactly as `tm-run` writes it, where `<id>` is the region's name and the UTC start time (`chittenden-county-vt-20261115-213045`). The app's own record of the run is `runs\<id>.json`, beside the folder and not in it, because `tm-run` starts only in an empty folder: `{id, region_name, counties, seed, include_private_schools, created_utc, state, ended_utc, seconds, failure}`. It also records enabled options, including `single_worker`. A run that is refused before it writes anything leaves neither a folder nor a record.

**The list of runs.** Each entry of `runs` is `{id, dir, source, region_name, counties, seed, single_worker, state, finished, stages_done, stage_count, next_stage, created_utc, ended_utc, seconds, failure, can_resume, resume_note}`. `source` is `app` or `opened`. `state` is `running`, `finished`, `cancelled`, `failed`, `interrupted` (the record still says running but nothing runs: the app closed or the computer stopped), or `missing` (an opened folder that is gone). A run is `finished` when its folder holds `run.json`, `summary.json`, and `manifest.json`, the last file a run writes. `stages_done` counts the stage markers in `work\done` that match both the run key and the stage.

**Resume.** A stopped, failed, or interrupted run of the app's own continues from its last finished stage, and inside the feedback loop from its last finished iteration. `tm-run` resumes a folder only on the build that began it (`build` in `run.json` against `tm_run::BUILD_ID`), so a run begun by another build is listed with the reason and no Resume. The app does not resume a folder made by the command line; it says to use the command line with `--resume`.

**Stopping.** `job_cancel` sets the run's cancel flag, and the run stops between steps, which can take a minute inside the demand model. If the process ends before the app marks a run complete, the next start reports a saved `running` record as interrupted. The app flushes settings, run records, images and stage checkpoints before replacing their prior files. Resume requires intact records for the same run and build. A disk failure can still require restoring a backup or starting again.

## The results screen

See [local evaluation](../../docs/local-evaluation.md) for the workflow and [evidence tools](../../docs/evidence-tools.md) for the supported data formats. The app reads the original comparison from the study. Later CLI comparisons are separate exports. The 0.2.0 app reconstructs target status for older runs in memory. Missing observations remain unavailable. The local comparison panels require a verified run.

The interface keeps [count review](src/results-counts.ts) and [seed review](src/results-pairs.ts) separate. Their shared [display helpers](src/evidence.ts) handle role descriptions, boundary coverage and warnings. The Rust commands recalculate every export. Changing a selection clears its previous report. The desktop reads an explicitly selected local CSV or pasted text. Browser mode sends that text only to the local app process. The [role check](src-tauri/src/api/runs/count_review.rs) limits accidental disclosure. The original CSV remains available to its owner. Keep blind evaluations in separate custody.

The [station check](src-tauri/src/api/runs/stations.rs) compares `results/external_stations.csv` with the inventory and summary. Each through trip accounts for two distinct station ends. A station cannot have more paired crossings than trips or a larger target than its daily input. Missing or inconsistent evidence withholds the breakdown.

The [count map](src/count-map.ts) temporarily reuses the current map and its network. The [overlay](src/count-overlay.ts) draws signed differences and arrows on the existing label canvas. Each view has one role and movement. Rust has already reversed the BA geometry. The site list includes all matched records for the selected movement, even if some labels do not fit. Closing the dialog restores the ordinary layer, camera and keyboard focus. PNG export is unavailable during count review.

The screen opens a finished run folder. MapLibre draws roads and zones from `results/link_volumes.geojson` and `inputs/zones.geojson`. The app draws labels locally without an external tile or glyph service. The route comparison under Reality check opens an example link on the daily map and can return keyboard focus to the same route.

**Compare with a saved run** in Overview lists other finished runs with the same county codes. The app reads both folders again with `run_results` and checks their files before calculating differences. It reports changes in seeds, settings, model packs, software builds, source files and convergence separately from the results signatures. The comparison leaves both runs unchanged.

Roads show daily or period totals and the highest directional volume-to-capacity ratio. The five periods use common volume breaks. The daily view uses separate volume breaks and the highest ratio across all periods. The map, table and PNG use the same selection. The road table reports direction from the Boolean `two_way` field. It shows Unknown for old maps that lack the field. A period with missing or invalid values stays unavailable. The tables work without WebGL.

- **Saved files.** `run_results` checks the recorded file list, file sizes, hashes, model label and repeatable signature each time the run opens. On success `integrity` includes `verified: true`, `files` and `results_sha256`. On failure it includes `verified: false` and `problem`. A readable run can still open with a warning above the results and on exported maps. A missing required table can prevent display. The check reads files without changing the saved manifest. It ignores `work`, exports, unrelated files outside the model folders and interrupted writes ending in `.partial`.
- **Label.** The run's `model_status` text is shown above the tabs in a bar that stays in view while any view scrolls, and it is drawn across the top of the map in every saved image, with the title, legend, sources, and OpenStreetMap attribution.
- **Reality check.** `reality_check.json` in the run folder is shown as its tables stand: `{computed, problem, model_label, comparisons, not_run, unobserved}`. With no file, `computed` is false and the view says the check has not been computed; a file that cannot be read gives `problem`. The view has no pass or fail mark, color, or wording, and prints each guideline range as its source words it. The file's `traffic_detail` (the section matches behind the traffic comparison) is not sent to the page.
- **Colors.** Road links and zones use five classes with colors along the viridis colormap by Stéfan van der Walt and Nathaniel Smith, released under CC0 (https://bids.github.io/colormap/, read 2026-11-15); two ends of the dark-scheme road ramp are the app's own. Lightness changes steadily from class to class, road lines also widen with each class, and zones with no value are hatched, so no reading depends on telling hues apart. Measured luminance and contrast are in `src/resultmap.ts`. A saved image always uses the light colors and leaves out the mark around a selected road or zone.
- **Charts.** Mode shares, trips by purpose, and convergence by iteration are SVG drawn by `src/charts.ts` at the width of their box, with a table beside each.
- **Saved images.** Before saving a map from a verified run, Rust checks the files again and compares the results signature with the one the window opened. A change blocks the export. A run opened with a file warning keeps that warning on the image. The desktop and browser modes both save images in the run's `exports` folder.

A `report` is built from the data layer's `tm_data::gather::GatherReport`: `steps` (`{id, title, state, missing, error, note, not_sized}`), `records` (provenance records), `notices`, `to_download` (`{what, url, cache_path, size_bytes, size_note, is_listing, range_read}`), `known_bytes`, `unknown_sizes`, `range_read_files`, `size_probe_failures`, `size_probe_error`, `not_sized_steps`, `download_errors` (`{id, title, error, when_utc}` from the last download, for sources still incomplete), `complete` (false when the check was stopped part-way), `offline`, `created_utc`.

The data screen shows whatever records and notices the data layer returns. A new source appears on it when one step is added to `tm_data::gather::model_input_steps_with`; the front end needs no change.

**How a check works.** Every step runs against the cache, so cached files are read and missing ones are listed. A missing directory listing or catalog is read online (unless the planner chose offline mode) and the step runs again. Then each missing file's size is asked of its server with a one-byte range request; after three requests in a row fail, the rest are not sent and the screen says the servers could not be reached. A check downloads no data file. Cached files are checked by size during a check and re-hashed when a download re-uses them.

**What the total means.** The total on the Download button is the sum of the sizes servers reported. It is shown as "at least" when a server gave no size, when sizes could not be asked, or when a source needs files that cannot be listed until an earlier file is downloaded; the screen names those sources. A source stops at its first missing file, so three things keep the list close to what a download fetches:

- Sources with one set of files per state (LODES, PUMS, the redistricting file, HPMS) are checked state by state, and the ACS tables county by county. For multistate regions the app can use smaller state extracts when they cover the study area. The download estimate follows the same selection.
- Until the TIGER/Line county file is downloaded, the OpenStreetMap and transit sources are listed from the 1:500,000 county outlines the region picker already holds, and the screen says so.
- National ACS tables are read with range requests, usually well under 1 MB per table. They are listed with the whole file's size but are not counted in the total.

On a first run for Chittenden County, Vermont (2026-11-15), the screen quoted "at least 773.3 MB" for 89 files. The same files plus the ones the screen named as not yet listed measured about 814 MB in a complete cache built the same day, so the quote was about 5 percent low. Most of the gap is the public school locations file (30 MB), which the school source asks for only after its first file is downloaded.

**Connecticut.** In 2022 Connecticut replaced its eight counties with nine planning regions. A region is named by the planning regions (09110 to 09190), and `region_set` saves it like any other. The sources that still use the former county codes are converted as they are read (`tm_data::county_change`), and the run's notices say how.

**Private schools.** The Private School Survey is distributed under the NCES Data Usage Agreement. The data screen shows the agreement text, and the survey is added to the sources only after the planner checks the box that accepts it (`accept_nces_data_usage_agreement`).

**Resume.** Files that finished stay in the cache. The OpenStreetMap extract is downloaded with a resumable transfer that saves its place every 2 seconds or 64 MiB, so after a cancel, a lost connection, closing the window, or an ended process it continues from the bytes already saved, in the same run or a later one. Other files that were part-way through start over. While a download runs, `state\download-in-progress.json` names its region; if the app closes first, the data screen says a download for that region stopped and offers to continue. A finished check that finds nothing left to download for that region removes the record.

## Third-party notices for the front end

`scripts/third-party-notices.mjs` (`pnpm notices`) writes `licenses/MapLibre-GL-JS-and-npm-dependencies.txt` at the repository root. It lists the 25 packages in the application dependency graph as of December 13, 2026, with their license texts. Run it after `pnpm install` and whenever the lock file changes. The command `node scripts/third-party-notices.mjs --check` exits 1 for an outdated file. Both installers and the portable copy keep this file under `licenses/`. The build also embeds the text for the About screen.

## The `--self-test` flag

```powershell
pwsh -File apps/desktop/scripts/self-test.ps1 -Exe apps/desktop/src-tauri/target/release/travel-model.exe
```

`travel-model.exe --self-test` builds the app the same way a normal start does (configuration, embedded front end, ledger, command handlers, event loop) but opens no window. The main window is declared with `"create": false` in `tauri.conf.json`. A normal start creates that window. The self-test returns a single JSON record containing the product, version, identifier, engine build identity, report presence, SHA-256 and row count. The PowerShell wrapper rejects a missing or stale report or an unexpected version.

If the app cannot be built, it prints a JSON error to standard error and exits 1.

**Reading the output on Windows.** Release builds use the Windows GUI subsystem, so no console window opens beside the app. A GUI program does not get a console, and PowerShell does not wait for it when it is called directly: `& travel-model.exe --self-test` returns at once, prints nothing in an interactive console, and leaves `$LASTEXITCODE` unchanged. Redirecting standard output fixes all three. Windows hands the program the pipe or file as its standard output, and PowerShell waits for the program to exit and records its exit code. Either form works:

```powershell
$out = & .\travel-model.exe --self-test | Out-String; $LASTEXITCODE
Start-Process .\travel-model.exe --self-test -WindowStyle Hidden -Wait -PassThru -RedirectStandardOutput out.txt
```

`scripts/self-test.ps1` uses the first form and is what both workflows run. The app does not attach to the parent console itself, because that needs a Windows API call through `unsafe` code, which this project forbids. Debug builds use the console subsystem, so `--self-test` prints directly there.

## Build and check release packages locally

Use PowerShell 7 from the repository root. Generate notices before building so both installers carry the current files:

```powershell
node apps/desktop/scripts/rust-notices.mjs --check --require-complete
cd apps/desktop
node scripts/third-party-notices.mjs --check
pwsh -File scripts/build-release.ps1
cd ../..
pwsh -File apps/desktop/scripts/package-release.ps1
```

The build writes `travel-model.exe`, `bundle/nsis/Travel Model_<version>_x64-setup.exe`, and `bundle/msi/Travel Model_<version>_x64_en-US.msi` under `apps/desktop/src-tauri/target/release/`. For the binary alone, add `-NoBundle` to the build command. The release script asks Rust to replace local directory prefixes with short names and checks the binary for remaining paths to the checkout and user profile.

The packaging script uses existing outputs. It checks the product, publisher and version in the executable, recomputes the model build ID with the engine's own Rust build script, runs the non-GUI self-test against that ID and the current ledger, and checks both inventories of notices. It copies resources from Tauri's `bundle.resources` map, writes the portable ZIP, extracts it to a fresh folder and compares each file's SHA-256 with the source. It checks the installer names and versions, the NSIS privilege level, the MSI publisher and upgrade code, and the contents of both installers. The scripts use the existing 7-Zip CLI and read the MSI database and cabinet without registering an installation.

By default, assets and extracted copies stay under `target/review-packaging/` in new folders. `-OutputDir <empty-folder>` chooses the asset folder. `-BuildDir <release-folder>` selects different build outputs. `-PortableOnly` packages and checks the portable ZIP when installers have not been rebuilt. It does not certify installer contents. The scripts add no dependencies; they require PowerShell 7, Node, Cargo with cached dependencies, and 7-Zip for installer checks.

Each package includes the executable, `START-HERE.txt`, the complete `packs/mtc-tm1/` tree including every option and its license, both project licenses, `THIRD-PARTY-NOTICES.md` and every file under `licenses/`. The package check rejects duplicate source mappings, missing or changed files and extra pack files. The script verifies the candidate packages before copying them into the release folder.

`SHA256SUMS.txt` records the checksum of each download, including the content manifest. Use `CONTENTS-SHA256.txt` to check the files inside the portable ZIP. The ZIP includes a copy of that manifest. Extract the whole ZIP before running the executable. WebView2 must already be available.

Tauri sets a three-byte identifier inside the executable for each distribution format. The portable build retains `UNK`. Per-user setup writes `NSS`, and the all-users installer writes `MSI`. The verifier derives the expected executable hash for each installer from the release build in memory. It requires a single original marker, checks the full executable against the expected hash and checks every resource against its source.

To check a package again without rebuilding:

```powershell
pwsh -File apps/desktop/scripts/verify-package.ps1 -PortableZip <portable.zip>
pwsh -File apps/desktop/scripts/verify-package.ps1 -Setup <setup.exe> -Msi <installer.msi>
pwsh -File apps/desktop/scripts/verify-package.ps1 -Directory <installed-folder> -Installed
pwsh -File apps/desktop/scripts/test-packaging.ps1
```

Use `-Installed` for the default per-user silent installation. It checks the uninstall entry and both shortcut targets and app IDs. Omit the switch for a directory that contains only the staged payload. For MSI, the verifier reads the platform, installation scope, product name, publisher, version, upgrade code and Start menu app ID from the installer database.

The last command checks unchanged inputs and 36 deliberate defects, including swapped installer markers, altered executable bytes, incorrect product identities, incorrect MSI removal shortcuts and local build paths in two text encodings. It uses private copies under `target/review-packaging/` and leaves the source pack and build outputs unchanged.

The build ID covers the engine sources, manifests and lockfiles. It detects stale binaries but does not authenticate the build, cover the desktop interface code or establish how the installer behaves on a different Windows configuration. Test a model run separately. The workflow also runs `--self-test` on the installed copy.

### Installer settings

- **Setup `.exe` (NSIS), current user.** It installs to `%LOCALAPPDATA%\Travel Model`, writes its uninstall entry under `HKEY_CURRENT_USER`, and requests `asInvoker`. Silent install uses `/S`; silent uninstall uses `uninstall.exe /S`.
- **`.msi` (WiX), per machine.** It needs administrator rights and supports IT deployment to all users. Local content checks extract it without installing it.
- **WebView2.** Both installers embed Microsoft's bootstrapper. A machine without WebView2 still needs internet access to fetch the runtime. Windows 11 includes WebView2. The portable ZIP includes no bootstrapper.
- **Installer tools.** The first Tauri build downloads NSIS, its Tauri plugin, WiX, and the WebView2 bootstrapper into `%LOCALAPPDATA%\tauri`. WiX 3 also needs the Windows VBScript optional feature.

### Rust dependency notices

`node apps/desktop/scripts/rust-notices.mjs` reads locked, offline Cargo metadata for `x86_64-pc-windows-msvc` and cached crate files. It writes `licenses/Rust-crates.txt`; `--check` rejects a stale file. The inventory includes reachable build dependencies and procedural macros, so it can list crates that contribute no code to the executable. It excludes dev-only dependency edges. Nested third-party license and notice files are retained. No license tool or package is added.

The notice generator uses reviewed upstream license text for four crates whose archives lacked it. These are `alloc-stdlib 0.3.0`, `webview2-com 0.39.1`, `webview2-com-macros 0.8.1` and `webview2-com-sys 0.39.1`. The reviewed files and their sources are recorded under [licenses](../../licenses/). Use `--check --require-complete` to reject stale or missing notices.

Five existing crates declare MPL-2.0: `cssparser`, `cssparser-macros`, `dtoa-short`, `option-ext`, and `selectors`. Their entries include source archive URLs. `selectors` supplies an MPL header without a full license file; the generator includes that header and the MPL text from the cached `cssparser` crate, with provenance. These are existing dependencies. This inventory is not a legal review of license obligations or of the Rust toolchain, Windows, WebView2 runtime, or bootstrapper.

## What the release workflow does

`.github/workflows/release.yml` runs on a `v*` tag on a GitHub-hosted Windows runner:

1. Runs the reusable CI checks with freshly built reference cases, verifies the comparison report and checks the tag against the desktop Cargo and npm versions.
2. Checks both inventories of notices, then builds the app and both installers.
3. Runs the binary's non-GUI `--self-test`.
4. Runs `package-release.ps1`. It checks the portable ZIP after a fresh extraction and compares NSIS and MSI payloads with the source resources and binary, including model-pack options and licenses.
5. Reports signature status. Signing remains an owner decision.
6. Silently installs NSIS on the runner, checks the per-user registry entry, Start menu and desktop shortcuts, compares all installed app resources, runs `--self-test`, uninstalls, and checks cleanup. The separate manifest check confirms `asInvoker`; the runner's administrator account alone would not establish that.
7. Requires complete Rust license texts, then attaches both installers, the portable ZIP, `CONTENTS-SHA256.txt`, and `SHA256SUMS.txt` to a draft release. A person publishes the draft. Reruns update draft assets and release text and refuse to change a published release.

The workflow gives only the release job permission to write release assets. The [CI workflow](../../.github/workflows/ci.yml) builds the app without installers on pull requests. Repository branch pushes and the release verification job also build the installers and exercise [fresh installs and upgrades](scripts/test-upgrade.ps1) on a disposable GitHub-hosted Windows runner. Never run that script on a personal installation. Use [package extraction and controls](#build-and-check-release-packages-locally) for local verification. Any draft is a prerelease pending an explicit publication decision.

## Windows upgrade identity

The product name is **Travel Model**. The app identifier is `io.github.nfredmond.travel-model` and the package publisher is `nfredmond`. The publisher field is a label. These development builds are unsigned.

NSIS uses the product name for the install directory, shortcut and uninstall entry. MSI uses the fixed x64 upgrade code `ebaa37c8-2d4b-5560-b2a7-1690bddd8f58`. Tauri generated that code for Travel Model. Keep these values stable across releases so upgrades find existing installations, saved runs and downloaded inputs. The app leaves earlier development profiles alone. To view an earlier run, open its run folder from the Run screen.

## Open decisions for the owner

1. **Code signing.** Builds are unsigned. Windows SmartScreen warns before running them, and Smart App Control on Windows 11 can block them. The release workflow has a commented hook where a signing step goes, using Tauri's `bundle.windows.signCommand`. Review current eligibility, fees and identity requirements before selecting a provider. No signing dependency is added until the owner chooses.
2. **Choosing a run folder.** The run screen takes the path of a run folder as text, because a folder dialog needs `tauri-plugin-dialog`, a new dependency. The same holds for saving a map image: it goes to the run folder's `exports` folder instead of a Save dialog.
