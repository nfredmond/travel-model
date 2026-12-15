<img src="apps/desktop/src-tauri/icons/128x128.png" width="64" height="64" alt="">

# Travel Model

A Windows 11 app for estimating weekday travel in a US county or group of counties. Choose a study area, review the public data, start a run and inspect roads and zones on a map. The app downloads missing inputs. It requires no configuration edits, Python installation, account or API key.

**All regional estimates are uncalibrated.** The app borrows travel behavior from the San Francisco Bay Area. Review the local counts, missed data and model limitations before using a result. Matching the source software on example inputs cannot establish local accuracy.

## Run the app

Look for the free Windows preview under [Releases](https://github.com/nfredmond/travel-model/releases). Choose the setup EXE for your Windows account. For a portable copy, extract the entire ZIP and open `travel-model.exe`. Keep the accompanying folders together. The MSI is for managed installations.

**The preview is unsigned.** Windows may block it. Follow your agency's software policy. Check the download against `SHA256SUMS.txt` before opening it.

[First-run guide](docs/first-run.txt) · [Planner guide](docs/planner-guide.md) · [Verification and limits](docs/handoff.md)

1. Choose a small county for a first run. A place or MPO search suggests whole counties. Confirm the boundary before downloading.
2. Review source years, terms and expected downloads. Start online. Use the standard model first.
3. Select **See the results** and **Maps**. Inspect daily and period traffic volumes, directions, volume-to-capacity ratios and zone measures. Compare selected routes with observed traffic under **Reality check**. Review convergence and notices before saving a map.

## What the model does

- Builds zones from Census block groups, synthesizes households and people from public records and prepares land use. It reads Census TIGER/Line, ACS tables and microdata, LEHD LODES, school data, OpenStreetMap and public transit schedules. The run records its sources and vintages. Coverage, agency terms and service dates vary.
- Uses a native Rust implementation of the [ActivitySim 1.6.0](https://github.com/ActivitySim/activitysim/tree/v1.6.0) `prototype_mtc` choice sequence. It evaluates the supported expressions, generates activities, tours, destinations, times and modes, and converts person trips to vehicle demand. Regional runs add work from home, trucks and travel across the study boundary. Optional household models include hybrid work, vehicles and school escorting.
- Uses methods from [AequilibraE 1.7.2](https://github.com/AequilibraE/aequilibrae/tree/v1.7.2) for network paths, travel-time tables and traffic assignment. Five road assignments feed updated travel times back into demand. The regional transit model uses public timetables. The coupled model, population synthesis, boundary estimates and public-data preparation have their own assumptions and tests.
- Displays results alongside available ACS, LODES, Highway Performance Monitoring System and National Transit Database observations. Some observations also inform the model. Regional differences can be large even when every numerical check passes.

The county selector covers the US. Download availability, network connectivity, transit coverage and computer memory limit which regions can finish. Large regions require tables that grow with the square of the zone count. A missing transit feed can make a service disappear from the model. The app does not provide a comprehensive visitor model, a general Python workflow runner or every upstream interface.

## Reproduce the checks

The [comparison ledger](docs/parity-ledger.md) lists the cases, tolerances and measured differences. The [original plan](docs/plan.md) records acceptance criteria. [Research notes](docs/research-notes.md) distinguish the default model, optional engine capabilities and gaps. The [decision log](docs/decisions.md) records changes and their reasons.

Use PowerShell 7, Git, Python, uv and the pinned Rust MSVC toolchain. From the repository root, build the two isolated test environments, then generate fixtures and compare the complete workspace against the embedded report.

```powershell
python reference/setup.py
pwsh -File scripts/verify-parity.ps1 -BuildFixtures -CheckEmbedded -Jobs 2
```

See [reference setup](reference/README.md) for pin checks, fresh reports and independent regional audits. See [desktop development and packaging](apps/desktop/README.md) for the separate Tauri build and installer checks. No Python or upstream test data ships in the desktop package.

## Licenses and data

This project's code is available under [Apache 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT). See [third-party notices](THIRD-PARTY-NOTICES.md), [dependency licenses](licenses/) and [model pack notes](packs/mtc-tm1/README.md). This independent project uses methods and code from ActivitySim and AequilibraE. Neither project endorses it.

Downloaded data retain their own terms. Credit [© OpenStreetMap contributors](https://www.openstreetmap.org/copyright) on maps that use those data. Review the run's source list and feed licenses before sharing data or figures.
