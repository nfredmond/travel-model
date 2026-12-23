# Travel Model 0.1.0 verification and limits

This record describes the 0.1.0 Windows preview. For current work, start with the [0.2.0 development handoff](milestone.md). Its tests and publication status are separate.

December 14, 2026 · Windows 11 x64 · Model build `10e6d4951b1b4682bb76eb0af7d2cb67`

**Regional estimates are uncalibrated.** The model uses travel behavior borrowed from the San Francisco Bay Area. Use local observations to assess a result before relying on it. The [planner guide](planner-guide.md) explains how to inspect coverage, convergence, traffic counts and sources.

## Agreement with source software

On December 13, 2026, the publishers listed [ActivitySim 1.6.0](https://github.com/ActivitySim/activitysim/releases/tag/v1.6.0) and [AequilibraE 1.7.2](https://github.com/AequilibraE/aequilibrae/releases/tag/v1.7.2) as their latest stable releases. The reference builds use those releases at commits `8ca6741c` and `2fe35377`.

The clean Windows build passed 1,443 Rust tests in 150 test groups with zero failures. The standard run excluded 25 tests, including live downloads, analyses requiring specific saved studies, subprocess helpers and examples. Another 41 tests checked the reference setup, numerical settings, model identity and independent regional audit. Workspace formatting and Clippy passed with warnings treated as errors.

One test can make several comparisons, and each comparison can cover many values. The app includes the [comparison ledger](parity-ledger.md) from run `bf087764b15944f89e7509e108c5eed8`. The clean rebuild used separate checkouts of both source projects, fresh test data and an empty Rust build folder. It added two regression tests for county selection. Its report for run `b75c1e4ed0a04fa7957602ea29a9d4ef` matched the embedded report apart from the run identifier. A separate check reconciled each row with the underlying test records. The following counts describe one run.

| Reference | Comparisons | Values checked |
| --- | ---: | ---: |
| ActivitySim | 28,798 | 706,360,152 |
| AequilibraE | 693 | 4,388,865 |
| Supporting libraries and independent route clipping | 24 | 123,754 |
| Batched demand compared with one pass through the same population | 10 | 13,334,448 |
| **Total** | **29,525** | **724,207,219** |

The [acceptance criteria](plan.md#tolerances-stated-before-any-port) require exact identifiers, choices and many path results. They allow specified numerical differences for other results. The default example exercises all 34 configured steps, including reports, for two 5,000-household runs. Additional cases use published examples, adapted settings and synthetic inputs to isolate particular calculations and failure conditions. See [coverage and limits](research-notes.md#coverage-and-limits-december-12-2026).

One rounding difference remains. In the optional explicit error term calculation, 34,594 of 1,794,312 sine values differed from NumPy by one step between representable values. The two sample runs still matched ActivitySim's travel mode choices. The [diagnostic](../crates/tm-abm/tests/eet_nested_logit_math.rs) keeps the intermediate difference visible. The ledger does not claim exact agreement for those sine values.

### Repeating the reference examples

Three separate ActivitySim builds generated the 48 [MTC example cases](../reference/activitysim/build_fixtures.py). Of these cases, 43 produced final tables and five cover partial workflows or early stops. Across the three builds, 3,600 files matched byte for byte. They included six inputs, 2,261 intermediate tables, 301 final model tables and 1,032 summaries totaling 693,460,719 bytes per build.

The 43 checkpoint tables also matched on 23,139 model fields. Each rebuild produced 1,413 new timestamps. The three cases that track travel table use each identified the same 171 used keys and 21 unused names. The check compared each group separately because ActivitySim can print the names in a different order. These checks establish that the reference examples repeat. The ledger above measures agreement between the Rust model and the reference calculations.

### Where reference files differ

Two clean builds each produced 25,758 reference files across 22 groups. Of these, 24,022 matched byte for byte at the same path. Another 935 trace files had matching contents and different generated names. The remaining files included logs, timestamps, temporary variable names, column order and storage details. For example, 222 matrix files differed on disk but matched on all 5,199 stored datasets, including names, dimensions, types, values and attributes.

The raw reference outputs also confirmed three limits on the comparison with AequilibraE.

- All six Sioux Falls route choice cases returned the same routes with one and four workers. Changing the worker count changed some loads by up to `2.55e-11`. The [reference builder](../reference/aequilibrae/build_fixtures.py) uses one worker for the comparison values.
- In four files from the Sioux Falls variant, select-link values differed only on the two dead-end links removed from the compact graph. The [select-link test](../crates/tm-net/tests/select_link_parity.rs) identifies these links as 1001 and 1002. Rust assigns zero to them.
- The changed transit labels in two Coquimbo cases belonged to destinations with no graph vertex. AequilibraE does not calculate a label there. The [transit test](../crates/tm-net/tests/transit_assignment_parity.rs) checks for the missing vertex before excluding the label.

## First visit on Windows

On December 14, the per-user installer passed a first visit on Windows 11 with an isolated profile, an empty download cache and no Census key. The test selected Washington County, Vermont, reviewed the data, checked the size, started a standard run and exported a daily traffic map. It required no file edits. The session took about 21 minutes on this computer, including 14 minutes fetching data after starting the run. The three rounds of demand and assignment took about 3 minutes and 19 seconds.

The initial estimate of 54 zones matched the completed model. The test compared nine displayed fields for each of the 106 source records with the saved records. An independent check verified the 106 input files, recounted trips and checked the stopping decision. The results screen and exported map both identified the estimates as uncalibrated.

The package verifier checked 273 files in each distribution and rejected 32 deliberate defects. The portable executable and installed copy passed the startup check. The installed app registered both shortcuts with the expected app ID. Removal cleared the program files, uninstall entry and shortcuts. Windows retained the last installation folder preference. The existing app profile inventories stayed unchanged. The MSI check read its contents and installation settings without installing it.

## Regional checks

The regional model joins household synthesis, travel choices, boundary estimates, transit and road assignment. Neither source tool supplies a complete reference result for this combination. The [independent audit](../reference/audit_region.py) checks the saved files, recounts trips, reads the Census job records, checks mapped traffic and reconstructs the stopping decision from the iteration results.

The runs below used the standard model, seed 1, and public data without the optional private school survey. A joint trip counts once per traveler. The convergence test requires both changes in traffic and travel times to fall below 2 percent on comparable full-population iterations. All five assignments also have to meet their respective gap targets.

| Study area | Zones | Households | People | Person trips | Iterations | Convergence |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Lamoille County, VT | 15 | 12,440 | 26,094 | 82,167 | 3 | Met |
| Washington County, VT | 54 | 26,978 | 59,576 | 189,776 | 3 | Met |
| Sullivan County, NH and Windsor County, VT | 101 | 42,381 | 100,177 | 310,449 | 3 | Met |

The Lamoille study used the preceding build. The Washington and two-state studies used the build identified above.

### Traffic on matched roads

The comparison uses vehicle miles traveled (VMT) on the matched lengths of Highway Performance Monitoring System (HPMS) sections. The model estimates a weekday. HPMS reports annual average daily traffic, including weekends. States may adjust older observations to the reporting year. These differences affect the comparison.

The comparison groups adjacent sections with the same count and road characteristics. It requires a road match along at least half of each group and uses the same matched miles on both sides. It excludes groups with counts used directly to set demand. Other shared inputs limit the independence of the comparison.

| Study area | HPMS year | Routes | Sections | Count-based VMT | Modeled VMT | Difference |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Lamoille County, VT | 2025 | 18 | 65 | 542,167 | 441,553 | -18.6% |
| Washington County, VT | 2025 | 124 | 253 | 1,271,837 | 1,188,302 | -6.6% |
| Sullivan County, NH and Windsor County, VT | 2025 | 145 | 372 | 2,511,730 | 3,002,487 | +19.5% |

The Washington County result lacks the southern Interstate 89 gateway. With the [corrected rule](milestone.md#gateway-correction), the difference is +2.9% on the same sections. The current engine also matches more freeway sections and gives +3.2%. The Sullivan and Windsor result lacks a gateway on New Hampshire Route 10A. With both corrections, its difference is +20.1%. The figures above are kept as published.

Convergence describes the stability of the calculation. It does not measure agreement with local counts. Check the modeled boundary, road matches, truck estimates, through traffic and service dates before interpreting a difference.

### Repeatability

The installed app completed Washington County with automatic worker selection. A second run used the portable ZIP and the same 106 cached files. The test stopped that process during the third iteration, opened the study again and finished with one worker. The app retained seven stages and two completed iterations. All 40 repeatable files matched byte for byte (112,846,369 bytes). Of 44 recorded files, only `timings.json` differed. Both runs produced the signature `a92f4843da8da900172ae3690e658dbc80fa459daa02a7b5bd5a970ca6cace27`.

For this check, use the [audit script on main](https://github.com/nfredmond/travel-model/blob/main/reference/audit_region.py). The original v0.1.0 script rejects the desktop app’s automatic worker setting when comparing saved runs. This affects the separate Python check only.

The two-state study used 142 source files from 23 publishers. The audit verified each file against its recorded checksum and found a year in every source record. The four-worker run produced the results signature `698c7149d3005cb31eafc24a987c58a6713af1a55c2dccf9219b9dd0b2102b5a`. Resuming the completed study with the county codes reversed or with one code repeated preserved all 40 repeatable files and the signature.

In the preceding build, one worker and four workers produced byte-identical results for all 40 repeatable files. The current build sorts county codes in the summary, which changes the signature. All 37 input and result files matched the earlier four-worker run byte for byte.

The signature excludes execution time, provenance, notices and comparisons with observations that can change. Retain the original cache, donor pack, settings, seed and build to repeat a study. A new download can change the inputs even when the counties stay the same.

## Reproduction and scope

Follow the [reference instructions](../reference/README.md) to build the examples and audit a study. The [Windows build instructions](../apps/desktop/README.md) describe the separate desktop and installer checks. The [decision log](decisions.md) records the reasons for implementation changes.

These cases cover selected regions. Source availability, incomplete transit feeds, disconnected roads and computer memory can limit other studies. The application uses whole counties or county equivalents and one zone system. It does not provide every ActivitySim or AequilibraE workflow, a comprehensive visitor model or local estimates of travel behavior coefficients.
