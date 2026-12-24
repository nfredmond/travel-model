# Travel Model 0.2.0 development handoff

**December 23, 2026 UTC.** Use this build to examine a baseline, preserve prior evidence and identify problems that warrant a local investigation. All regional estimates remain **uncalibrated**. A general project editor and evidence of forecast accuracy remain open. The [public Windows preview](https://github.com/nfredmond/travel-model/releases/tag/v0.1.0) is still 0.1.0. The production website still describes that version.

## Start here

1. **For a study**, read the [planner guide](planner-guide.md), define the decision in the [evaluation record](evaluation-protocol.md) and follow the [local evaluation steps](local-evaluation.md).
2. **For a technical review**, start with the [capabilities and evidence](capabilities.md), [methods and dated sources](methods-review.md) and [independent strategic review](strategy-review.md). Then read [decisions 190 onward](decisions.md#december-22-2026).
3. **For development**, see the [commands and file contracts](evidence-tools.md), [reference checks](../reference/README.md), [desktop build](../apps/desktop/README.md) and [Windows verification](distribution.md). The [previous handoff](handoff.md) records the original prerelease. Use the [roadmap](roadmap.md) for proposed work.

## What changed

| Planning question | What to use | What can still go wrong |
| --- | --- | --- |
| Is this the study I reviewed? | Verify the inventory. A new public comparison goes to a separate dated folder with its sources, original signature, build identities, donor digest and four file hashes. | Keep a separate trusted copy. A local checksum cannot prove authorship. Older studies lack working checksums. A requested exploratory comparison must say so. |
| Did the adjustment survive congestion feedback? | Inspect all 11 expected ownership, commute mode and commute distance targets at three stages. Check missing, missed and matched targets separately. A later comparison names any original target it cannot confirm. | The model reuses some of the same observations. Matching the targets cannot establish performance at a corridor or predict the effect of a change. |
| Does the study include the relevant travel? | Check incoming and outgoing jobs, outside counties, source years, station counts, through traffic, unplaced trips and unrouted demand. | An internal workplace is still chosen before replacement trips are loaded. Through traffic can be zero by construction. No automatic boundary selection was added. |
| Which roads disagree? | Review a dated weekday count file, confirm the physical links and direction, and inspect the signed differences on the map. Export matched lines by role and all exclusions in the report. Roads the model cannot assign trips to are counted beside the errors. | The planner must verify location and prior use. The same road can have a new number after the region changes. A reserved label cannot prove the data were withheld. |
| Does the apparent improvement persist? | Compare complete borrowed and adjusted runs for each seed. Review signed changes, ranges, sample variation, convergence and contrary changes across 19 measures. The app says how many other finished runs in the same counties were left out. | The adjustment refits each seed. This does not estimate project effects, survey error or transfer uncertainty. |
| What can I download? | The website source explains the first run, compares all previously published tests and links to the original Windows downloads and checksums. | The revised website is a preview. All packages remain unsigned. A new public release requires a separate decision. |

## Verification record

The engine, desktop and website have separate checks. Development studies used isolated profiles, public or fictional data and no Census key. The model pack and numerical stopping rules are unchanged. No new package dependency is required. No research data or unapproved study outputs belong in this repository.

### Engine and comparisons

- On Windows x64, 1,501 Rust tests passed across 151 groups. The standard suite ignored 25 tests. Formatting and strict Clippy passed. The run checked the pinned source revisions and reused matching reference fixtures. All 29,525 comparisons in fresh run `240b9a3665114fe796495f64e2690a66` matched the [embedded ledger](parity-ledger.md). They include 10 internal comparisons. The upstream cases remain pinned to ActivitySim 1.6.0 and AequilibraE 1.7.2. See the [breakdown](capabilities.md#what-the-tests-establish). No new upstream method was ported.
- The development engine identity is `485ec925e63d0226a1724a452ab29c93`. The studies described below under this heading and the next used earlier development engines. The gateway results name the rule they used. Four reference setup tests, one build identity test and 50 independent audit tests passed separately. Python is used for these development checks only. Matching the example calculations cannot establish that a selected region, network or traveler response is representative.
- An intermediate full run exposed an empty-folder command that returned the wrong exit code. The command now reports an unfinished study before attempting verification. The repeat checks reject an altered result, a changed working input, an incorrect donor and a change during observation gathering. The [independent export audit](../reference/audit_comparison.py) verified two later checks and one earlier study's reconstruction against their receipts and caches. It rejected a one-byte change to an exported digest and kept the earlier working files labeled unverified.
- Two uninterrupted Windows runs used identical sources, settings, engine and seed with one and four workers. The independent audit verified both inventories. A separate comparison found identical bytes in every repeatable file. This test does not cover other operating systems.
- The adjustment tests distinguish an observed zero, an empty target list and a target lost after feedback. Count tests cover contradictory movements, duplicate observations, shared roads across roles, boundary inputs, zero denominators, screenline gaps, stale plans and altered maps. The seed tests reject missing pairs, duplicate seeds and changed inputs.
- Five pairs from the same intermediate engine exercised the adjustment procedure. Reversing all ten run folders preserved the report bytes. The independent calculation checked all 19 measures. Previously inspected cases and public counts were diagnostic. No new regional accuracy claim follows.
- A separate boundary experiment fixed interior sites and directions before reading the enlarged area's volumes. It exposed a road flag that omitted station-connected one-way approaches. The corrected export uses the same eligibility rule as the public highway comparison. A separate audit checks directed reachability from the actual zone and station connections. Test loaded roads as controls when investigating a zero.

### Desktop and GIS

- The desktop build passed TypeScript checks, 63 front-end tests, Rust formatting, strict Clippy and 72 Rust tests. The four website tests ran separately. An initial count review exposed reserved values in its input table. A failing command test reproduced it. The corrected desktop verifies the full file but returns only calibration results until a separate holdout request. A stale digest blocks maps and exports.
- The released 0.1.0 portable build created an offline study. The packaged development app reopened it on the same isolated profile, including the original comparison, roads, zones and centroids. All 488 original files, including settings and cached inputs, retained their recorded hashes. This test covers a completed study. Resume a checkpoint in its original build.
- In a separate cancellation test on the same engine, the packaged app stopped in about 0.8 seconds after the request, including polling. Another instance reused seven stages and one completed iteration. The one-worker result reproduced the results signature of an uninterrupted four-worker command-line run. Cancellation time varies by stage. This observation does not establish an upper bound.
- In browser mode, the portable build read a fictional seven-record count file by paste and by file selection. The file's UTF-8 signature and Windows line endings survived a separate byte check. Five reserved values stayed hidden in the plan. The initial comparison showed the two calibration rows. Keyboard opening exposed the five reserved records, including two exclusions. Closing removed those results and the full export control. Separate files with only one role also passed. An independent calculation reproduced both saved reports and both map layers.
- The packaged app reviewed six saved studies in browser mode. With four selected, it said that two other finished runs in the same counties were left out. It showed an adverse change in one-vehicle households and a mileage error that improved while the RMSE worsened. Selecting half a pair disabled the review. A deliberately incomplete fictional copy left 1 of 33 target changes unavailable, and the app withheld the averages that depended on it. Transit and work distance matched the independent calculation. These studies came from the previous engine build, `349061a8962381fc7ff5d7f1259ce89d`.
- A fictional network confirmed the excluded-road warning on screen. It counted one road and two directional observations omitted from the errors and kept a connected road with zero flow in the statistics. The panel fit at 1,440 and 320 CSS pixels. A summary without its iterations is refused with an explanation, and no earlier study's name stays on the page. An automated test opens both kinds of file on the actual results screen. Run comparisons also refuse the incomplete file. A reopened older study keeps each target label whose table, year and values match the original and loses only a changed one. The warning for an unconfirmed target has automated tests only. It has not been viewed in the packaged app.
- Map checks covered opposite directions on one road, coincident observations, daily and directional layers, stale exports, keyboard focus and restoration of the prior view. An intentional arrow reversal failed the direction test. County search covered state abbreviations, accents, five-digit codes, no matches and new rows by keyboard. Station and county labels stayed visible through horizontal and vertical scrolling. In the wider study, both stations with positive through targets appeared before stations with zero targets. These checks used light and dark themes and widths of 1,440, 480 and 320 CSS pixels. Native Windows scaling, screen reader and managed deployment checks remain separate.
- The QGIS 3.44.15 and ArcGIS Pro 3.7.3 data libraries read the exported geometry and attributes. The test checked direction, matching, role, coordinate reference system and field names. This was a data check. Native layout and print review remain open. Review source rights separately before sharing.

### Distribution and website

- The [package checks](distribution.md#candidate-verification) matched 273 files in each local Windows x64 payload. The portable ZIP contained 12,382,817 bytes, setup EXE 10,388,741 and MSI 14,183,782. The app self-test verified the version, identifier, ledger and engine identity. The checks found license text for 287 Rust crates and 25 JavaScript packages. The controls rejected all 36 deliberate defects. The packages are unsigned. Sizes and checksums can change on rebuild.
- Local verification extracted the installers without installing them. A separate disposable Windows job tests installation, same-family upgrade and removal. It passed on the revision before the gateway correction. Check its result on this revision before using an installer. Its profile markers test retention. The saved-study check above verifies actual study compatibility.
- The website tests exercise download links, claims, map controls and failure recovery. A protected preview on the existing Vercel project was checked at 1,440, 390 and 320 CSS pixels. The preview used the tracked release images and screenshot. The existing release page, assets and checksum list were checked. The live site and the 0.1.0 release notes changed only to add the gateway warning. The release files and access controls are unchanged.

## Gateway correction

**This version corrects the gateway rule. The 0.1.0 download still has the error.** In 0.1.0, the model could add a false gateway or drop a real one where a road crossed the region's boundary more than once. Every road class that can have a gateway was affected.

The model now follows each road outside the region from the place where it crosses. If the road leads away, the crossing stays a gateway. If the road comes back, it does not. A freeway, expressway or principal arterial that leaves from a stretch outside gets its own gateway there, unless it already has one at the county line. Tests on fictional networks cover 29 groups of cases, each with several numberings of the map data. Most run on all five road classes that can have a gateway. The rest cover layouts that apply to some classes only.

Three reviewers tested this rule three times and found faults that the tests had missed. In the first round, a bridge inside an outside interchange could become a gateway, and the numbering of the map data could split one freeway into two gateways. In the second, a road that changed its name outside could get two gateways. An interchange with a roundabout at each ramp end could lose its gateway. In the third, side roads confused the rule where a road went on as a local street, and two numbered roads with one street name were read as one road. Each layout is now a test or a limit listed below. The rule passes every test.

**Washington County, Vermont.** Two complete runs used the same files, seed and settings. Only the engine changed. Both converged.

| Measure | Old rule | Corrected rule |
| --- | ---: | ---: |
| Gateways | 23 | 24 |
| Interstate 89 gateway at the southern edge | Missing | 18,284 vehicles a day, from its own count |
| Through trips a day | 923 | 13,021 |
| Miles driven on counted roads, against counts | -6.6% | +2.9% |
| Percent RMSE on the same sections | 73.5 | 71.8 |
| Miles driven on Interstate 89, against counts | +3.9% | +38.1% |

The old rule reproduces the published -6.6%. That result therefore included the missing gateway. The overall comparison is now closer, and Interstate 89 is too busy. The model estimates commuting and through traffic separately. At the southern gateway the two add up to more than the count. The missing gateway had hidden this.

**Road counts on separate bridges.** The model looked only 60 meters away for the other side of a divided road. Freeways on separate bridges or with wide medians lost their counts, and their gateways used a typical value instead. The search now extends to 300 meters for a road of the same class with the same number or name. In Washington County, matched freeway sections rose from 314 to all 331. Assigned volumes did not change, but the comparison now covers more freeway. With both corrections, the difference on counted roads is +3.2% and on Interstate 89 +37.2%. The table above keeps the same sections before and after. The run warns when the highest count on a gateway's route within 1,000 meters is at least 1.5 times the lowest.

**Sullivan County, NH and Windsor County, VT.** Two complete runs compared the earlier engine with both corrections together. Both converged. The corrected rule restored the northern gateway on New Hampshire Route 10A, with a count of 12,491 vehicles a day. The northern Interstate 89 gateway now uses its own count of 14,272 instead of a typical 17,033. Matched freeway sections rose from 783 to all 942, so the later comparison covers more road. The run also warns that Vermont Route 132 runs 9.8 miles outside before it returns. The model leaves out traffic to the places along that stretch.

| Measure | Earlier engine | Both corrections |
| --- | ---: | ---: |
| Miles driven on counted roads, against counts | +19.6% | +20.1% |
| Percent RMSE | 104 | 108 |

Agreement with counts did not improve here. A correct boundary does not make the borrowed travel behavior fit the region.

Both study areas were run again after each round of corrections. Every volume and count comparison stayed the same. Only warnings and notices changed. The two-county run now names New Hampshire Route 123 as one gateway that may stand for both ends of a road.

**Remaining limits**

- The map data ends about 5 kilometers past the county line. A road that returns farther out counts as leading away.
- A road that changes its name counts as returning only within 2 kilometers. If it changes at an outside junction, both crossings stay gateways even over a shorter distance. If it then crosses a stretch that returns and leads away, it gets a second gateway there, and its traffic can be loaded twice. The warning for a gateway outside the counties asks for this check. A road that carries two numbers counts as returning if the number straight ahead returns. The other number then gets a gateway at the outside junction, without the count at the county line. Crossings also stay gateways on a road that takes another number through an outside junction and then returns under its own.
- A road that keeps its number or name counts as returning at any distance within the mapped area. US 302 in Orange County, Vermont runs 11.5 miles outside and passes through a town. The model leaves out traffic to and from such places. A warning names each road that runs 5 miles or more outside.
- One roadway of a divided road can cross a corner of the county while the other stays outside. Its entry and exit are now separate gateways. Neither allows a round trip on its own, so the run usually leaves both out and names them. Traffic on that roadway is missing. If it enters and leaves on the same side, the two can still become one false gateway.
- A road that passes through a small corner of the study area has its two ends within 2 kilometers of each other. They are one gateway, and its whole count is treated as traffic to, from or through the study area. Interstate 80 crosses a corner of one California county this way. A warning names each such gateway. Of the 17 areas, 10 have at least one.
- The two roadways of a very wide divided road can join outside and go on only as a local street. If they lie more than 300 meters apart, the road is read as returning, and a real gateway is lost.
- A divided road that turns back very sharply, by more than 135 degrees, at an outside junction or roundabout is not followed around the turn. Its crossings stay gateways.
- At a crossroads, an unnamed road can be read as going on along another unnamed road. If that one returns to the counties, a real gateway is lost. The notice lists the road as returning.
- A main road that ends a short distance outside counts as leading away.
- A divided road that turns back within 300 meters of where it left, after a long loop outside, is read as a turnaround. Its crossings stay gateways.
- A gateway on an outside stretch can sit on a road that never enters the study counties. The model loads counts for those counties only, so the gateway can take a typical volume or none. It also treats all traffic on that road as bound to, from or through the study area. A warning names each one with its volume. None appeared in the 17 areas checked, so only fictional networks test that part of the rule.
- A smaller road that leaves from an outside stretch gets no gateway unless it carries the number or name of the returning road. If it gets none, a road from the county that ends on that stretch keeps its gateway, because it can still lead there. Notices name each road that leaves and returns and each road that ends on one of those.
- Ramps and slip roads that cross the boundary beside a gateway carry traffic that the model does not count there.
- Only these two study areas have complete before and after runs. In 15 others, only the gateway lists were compared. Those lists showed both restored and removed gateways.

Keep using the [gateway check](local-evaluation.md#boundary-demand) for every study.

## Independent review

Three review rounds on the earlier engine ended without approval. In the last round, one reviewer approved and two requested changes. Both requests concerned the description of this defect and the instructions for planners. The text and the gateway check were corrected afterward. One of the four planned reviewers was unavailable for the last two rounds.

A new review of the gateway correction began on December 23 with three reviewers. The fourth was still unavailable. All three requested changes in each of three rounds, which is the limit for one review. In the last round they scored the work 8, 8 and 7 out of 10, below the required 9. Two of them called the new rule clearly better than the old one. All three reproduced more layouts that failed. Decisions [223 to 238](decisions.md) record the corrections. **The version with the last corrections has passed the tests but has not been reviewed.** Every round found road layouts that the tests had missed, so others probably remain.

## Next decisions

1. Decide whether the changed engine needs a new independent review before release. Then examine why commuting and through traffic together exceed the count on Interstate 89. The public website and the 0.1.0 release page have carried a warning about the old rule since December 23.
2. Before publishing, verify the exact revision, both Windows installer paths, accessibility and the download experience. Confirm the [distribution checklist](distribution.md) and any outstanding independent review objections. Keep the earlier download available.
3. For a local application, decide whether the observation set is suitable. Exclude direct and indirect calibration inputs before claiming any independent test. Resolve unrealistic route access, missing markets and large directional errors before fitting more terms.
4. The proposed experiment after that is a reversible one-direction road closure with fixed coefficients, an unmodified control, a disconnected case and a measured detour. Follow the [acceptance tests](roadmap.md). No project impact, induced demand, safety or policy forecast has been demonstrated.
5. Retain separate histories for studies, downloadable software and research evidence. Preserve earlier work, app identity, donor configuration and source vintages. Obtain explicit authorization for publication, paid signing, new dependencies or external services.
