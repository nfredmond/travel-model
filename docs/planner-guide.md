# Run a weekday travel model

The public [0.1.0 Windows preview](https://github.com/nfredmond/travel-model/releases/tag/v0.1.0) supports the baseline, maps and two-run comparison below. The [0.2.0 development preview](milestone.md) adds the local counts and paired seed tools. Check **About** for your version. Finish paused studies with the original app and pack. Keep backups of the studies, pack and input cache before upgrading.

Use this guide to get from a study area to a map and decide which estimates need local review. The model produces **uncalibrated** weekday estimates. Most travel decisions use coefficients borrowed from the San Francisco Bay Area. A result can match the source software exactly and still differ substantially from conditions in your community.

Travel Model uses methods from [ActivitySim 1.6.0](https://github.com/ActivitySim/activitysim/releases/tag/v1.6.0) for travel choices and [AequilibraE 1.7.2](https://github.com/AequilibraE/aequilibrae/releases/tag/v1.7.2) for network calculations. In **About**, choose either source and search the comparison report for a calculation such as **shortest path**. Use **Reality check** to compare a finished study with local observations.

## Before starting

Use the 64-bit Windows 11 app on a computer with internet access, free storage and room in memory. These development packages are unsigned. Follow your agency's Windows policy if a download or installation is blocked.

| Choose one download | How to start |
| --- | --- |
| Setup EXE | Install for your Windows account, then open **Travel Model** from Start. |
| Portable ZIP | Extract the entire ZIP and open `travel-model.exe`. Keep the adjoining folders with it. This copy requires the Microsoft Edge WebView2 Runtime. |
| MSI | Ask your IT staff to deploy this version if several people use the computer. It requires administrator rights. |

The SHA-256 values in `SHA256SUMS.txt` let IT staff check whether a downloaded file matches the release. They cannot establish who published it.

Start with one small county. Road and transit files can extend well beyond its boundary. The first download includes data the app can reuse in later studies. Allow time for the first run and keep the computer awake. Both installed and portable copies use the same local folders by default. **About** lists the paths. On Windows the default folder is `%LOCALAPPDATA%\io.github.nfredmond.travel-model`. The `runs` folder contains each study. The `data-cache` folder holds downloaded files. Keep both if you need to repeat a study. To review results from an older build, open the original run folder from **Run**.

## 1. Choose a study area

Search by county name or five-digit county code as soon as the Census county list loads. For example, enter **06057** for Nevada County, California. You can continue while the app loads the map and other lists. Returning to **Region** resumes an interrupted lookup.

You can also click a county on the map or search for a city or metropolitan planning organization (MPO) to find associated counties. If you enter a city while its list is loading, the app updates the matches when the list arrives. Confirm the final counties and give the area a recognizable name.

The model uses whole counties or county equivalents. A city search can include much of the surrounding area. Connecticut uses planning regions. For travel across a state line, include both sides if trips between the two communities are central to the study. Trips between two selected counties count as internal trips. The boundary model estimates trips crossing the edge of your selection.

Select **Review data**. If graphics are unavailable, use the search field and selected-county list.

If a connection fails, **Missing files and reasons** lists the affected sources. When the connection returns, select **Retry missing files**. If you are working offline, the button first asks you to turn off offline mode. The app keeps your counties and study area name.

## 2. Review public data

Checking file sizes across public servers can take several minutes. To estimate the size of the model first, select **Check model size** when it appears. The app gets the Census block group boundaries for the selected states and restarts the data check. It counts only block groups with land in the selected counties. You can see the estimate while the app checks the remaining files.

The estimate covers the base travel tables. It leaves out the network, transit, population, temporary work and memory that other programs use. If the tables alone approach the available memory, select fewer counties before starting the run.

Read the dates, terms and gaps by source. A run represents a composite weekday. The sources cover different years, and an extract date may differ from the year of the underlying observation.

| Source | What to check |
| --- | --- |
| Census TIGER/Line | County and block group boundaries, boundary changes and any missing geography |
| American Community Survey (ACS) and public use microdata | Five-year period, geography, household characteristics and sampling uncertainty |
| Census LEHD Origin-Destination Employment Statistics (LODES) | Workplace jobs versus primary jobs, coverage of neighboring states and years |
| School sources | Public school locations and the choice to include private schools |
| OpenStreetMap | Extract dates, connected roads, one-way links, crossings and assumed capacities |
| Transit schedules (GTFS) | Operators present, service dates and whether the selected weekday has service |
| Highway Performance Monitoring System (HPMS) and National Transit Database (NTD) | Count year, network coverage and whether the observation represents the modeled area |

Choose **Download** to prepare the cache first, or select **Review run settings** and let the run download missing files. A total marked “at least” leaves out some data, such as files with unknown sizes and portions of national tables. “Size unknown” means the app cannot yet estimate the transfer. The optional Private School Survey requires the NCES agreement. Accept it only if appropriate for the study.

For a repeat run with the same files, choose **Use downloaded files only and list any missing files**. If required data are missing, return online and check the source. Some missing sources produce notices and an estimate with limited coverage. Others prevent the run from finishing.

## 3. Run the model

For a first run, leave **Standard model** selected and record the seed. Select **Start the run**. The app synthesizes households and people, builds land use and networks, estimates daily travel, assigns vehicles in five periods and feeds congested times back into travel decisions.

When the Census block group file is already available, the screen estimates the memory for the base travel tables. Doubling the number of zones quadruples the number of zone pairs. The estimate excludes transit tables, networks, households, temporary choices and the rest of Windows. **Use one model worker** can lower peak memory. It cannot make every region fit.

### Optional settings

Change one setting at a time. Keep the study boundary, input files, app build, seed and remaining settings fixed, and save both runs.

| Setting | Interpretation |
| --- | --- |
| Standard model | Includes work from home, using the local ACS share when available. |
| Hybrid work | Adds the frequency of working remotely for workers with an outside workplace. |
| Household vehicles and fuel types | Models household vehicles and their allocation to tours. The borrowed fleet assumptions can differ from the local fleet. |
| School drop-offs and pickups | Links modeled escort trips and school tours. Check the school coverage first. |
| Adjust constants and distance terms to local data | Fits selected targets. Identify them in your report and reserve different observations for independent evaluation. |
| Test Bay Area road delay assumptions | Changes modeled delay as traffic approaches capacity. Check assignment convergence in every period. |
| Reduce random variation between scenarios | Uses explicit error terms in supported choices. Keep the same setting in both scenarios. |

The first four choices are alternatives. The remaining options are separate. A run with adjusted constants still carries the uncalibrated label. The app does not estimate a new set of local travel behavior coefficients.

### If interrupted

Select **Stop the run** and wait for the stop to finish. On the Run screen, choose **Resume the run** or **Resume with one worker**. Earlier runs also list eligible restarts. A resume reuses completed stages and feedback iterations. Work inside an incomplete stage may repeat. A changed build, pack or incompatible settings can require a new run. Keep the original run and data folders intact.

## 4. Inspect the results

Select **See the results**. The app checks the files when it opens the run. In **Overview**, look for the count of files that match the saved record and the results signature. If the check fails, read the file name or explanation. A partial copy, an edited table or an older file format can cause a warning. Keep the original, restore a complete copy or repeat the run before relying on the figures. Some damaged files may prevent the run from opening.

The following review order helps distinguish a model problem from a data gap.

1. **Overview and Notices.** Confirm the counties, seed, households, jobs, stops and boundary assumptions. Look for missing feeds, disconnected areas, fallback inputs and warnings. [Check the gateways against a map](local-evaluation.md#boundary-demand). A lack of modeled transit trips can reflect schedule coverage.
2. **Charts.** Inspect the convergence history. The standard loop starts with a 25 percent household sample, then runs the full population. It compares two full iterations. Both aggregate changes in assigned traffic and road travel times must be below 2 percent, and all five period assignments must meet their gap targets. The standard run stops by the fourth iteration even if it has not converged. Check that status before interpreting totals.
3. **Maps.** Choose a road measure and select a link. Use **Period** to compare the morning and afternoon peaks on that link. The table beside the map shows the same link across the day. Zone measures describe the full day or the underlying population and jobs.
4. **Reality check.** Review the observation year, geography, unit, sample size and coverage. Search the route table and choose **Show link** to see an example on the map. A route total may cover several sections. The example link represents one part of that route.
5. **Data sources and About this model.** Record the vintages, borrowed model, local changes, gaps and assumptions that affect the finding. Recheck local road and transit information before drawing a conclusion.

### Additional checks in the 0.2.0 development preview

1. In **Reality check**, look for jobs held outside the area and jobs held by nonresidents. Each share has a different denominator. Expand **Where residents work and local workers live** to [identify a county to test](local-evaluation.md#saved-evidence). A worker can appear in the resident model with an internal workplace even when the road calculation replaces that commute with a trip across the boundary. Open **How the model paired through traffic** to see [which stations lack partners](local-evaluation.md#boundary-demand). Each through trip accounts for two crossings.
2. After adjustment, review all 11 targets in **Final model**. Inspect misses, unavailable targets and changes since the last pass with travel times held fixed. A small gap here says little about traffic on a particular road.
3. In **Local counts**, review a CSV of 24-hour weekday observations. Keep related sites together. Confirm dates, groups and roles before comparison. Start with exclusions and large errors. Choose **Map calibration differences** to inspect one movement at a time. **Show link** opens the daily map with both directions combined. Save matched segments by role for QGIS or ArcGIS Pro. Freeze the model before opening **Review holdout observations**. The full JSON report includes reserved values.
4. In **Overview**, choose **Compare adjustment across random seeds**. Include both settings for every planned seed. Check the direction of change for individual targets and traffic measures. Large opposing road errors can cancel in the total.

See the [local evaluation guide](local-evaluation.md) for the CSV, formulas, privacy precautions and GIS instructions. Fill out an [evaluation record](evaluation-protocol.md) before inspecting the estimates.

### Read road volumes and congestion

**All day** adds traffic across five periods. Each period shows a total for the period. All five period maps use the same volume scale. The daily map has its own scale.

On a two-way link, the total includes both directions. A divided highway often has separate one-way links. Check **Direction** in the road table before comparing a volume with a count. Older maps can show **Unknown**. Check the `two_way` column in `results/link_volumes.csv` in that case.

**V/C** is the ratio of assigned traffic in passenger car equivalents to modeled capacity. The map uses the larger directional ratio for the selected period. **All day** shows the highest ratio across periods and directions. A ratio of 1.00 means that traffic equals the assumed capacity for that direction and period. It does not measure observed delay.

### Read the traffic comparison

The route table groups eligible HPMS sections by state, count year and route. Each section needs a match along at least half its length and a known role outside direct model inputs. The comparison uses matched length on both sides. A positive difference means that the model estimates more vehicle miles on those matched lengths. Excluding direct inputs does not guarantee independence because other counts and regional assumptions can influence the same traffic.

For example, an observed volume of 10,000 vehicles per day over two matched miles represents 20,000 vehicle miles per day. A model estimate of 12,000 vehicles per day on those same miles gives 24,000 vehicle miles, or 20 percent more. Check route continuity, ramps, count year and the study boundary before adjusting behavior. Do not compare the entire network's vehicle miles with only the counted roads.

## Save and explain a result

**Save PNG** writes a labeled map to `exports` in the run folder. **Open the run folder** gives access to the tables, geographic files, sources and run settings. The tables remain available if map graphics fail. Keep the model status, source notes and OpenStreetMap attribution with any figure.

The app checks a verified study again before saving the image. If a file changed while the map was open, reopen the study and check **Overview**. Restore a complete copy or repeat the run before using its results. A study opened with a file warning carries the warning onto the image.

Save the run folder and a copy of the matching data cache and model pack if the work must be repeated. Keep edited tables outside `inputs` and `results`. The app leaves exported maps and separate notes out of its file list. A checksum can tell you that a file changed after the run. It cannot establish who created the file or whether its contents reflect local travel.

## Compare two saved runs

Open the run you want to review. In **Overview**, expand **Compare with a saved run**. Choose the reference run and select **Compare**. The list includes other finished runs for the same counties. To add a run from another folder, open that folder from **Run**.

The app checks both folders again. Each difference equals the open run minus the reference run, before rounding. A negative trip difference means fewer trips in the open run. A transit share that rises from 3 percent to 4 percent changes by one percentage point. **Down <0.01** means the total fell by less than one hundredth of a unit.

For older studies, the app can sum vehicle trips by class. It shows **Unavailable** for missing measures and for total vehicle miles when the study did not distinguish all traffic from resident traffic.

For a repeatability check, use the same study area name, counties, data, settings and seed. The full **Results SHA-256** signatures should match across worker counts. Matching totals alone can hide changes in individual trips. The signature covers the saved model inputs and outputs, including the study area name. A different name can change the signature even when every trip matches. Timings, notices, download records and observed comparisons have separate checksums and may differ.

For a sensitivity check, change one setting at a time. Review the source lists and convergence of both runs. A difference between runs cannot establish a project effect if the seed, data or modeling method also changed.

When reporting a result, name the study area, modeled weekday, input years, unit, convergence status, observation coverage, major differences and unresolved limitations. Match the question to the evidence. A single run cannot establish a locally calibrated forecast, a project effect or regulatory compliance.

For more detail, see the [source checks](parity-ledger.md), [model limits](research-notes.md), [model pack](../packs/mtc-tm1/README.md) and [technical verification procedures](../reference/README.md).
