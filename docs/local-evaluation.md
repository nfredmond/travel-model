# Local evaluation guide

**Development build only.** Open **Results** to see what the model reproduced, which observations influenced it and what a local count can tell you. The [Windows v0.1.0 prerelease](https://github.com/nfredmond/travel-model/releases/tag/v0.1.0) predates the new counts and paired reviews. Both versions produce **uncalibrated weekday estimates**.

A countywide match can hide a bad assignment. For example, two roads with errors of +300 and −300 vehicles have zero mean bias. Each road still misses its count by 300 vehicles. A project that moves traffic between those roads needs more evidence than their total.

## Study protocol

Write down the intended decision, area, time period and minimum useful resolution before opening the results. Use the [protocol template](evaluation-protocol.md). Record exclusions and failed runs as you go. Keep the same study plan through review. [FHWA's 2010 manual](https://rosap.ntl.bts.gov/view/dot/55924/dot_55924_DS1.pdf), sections 2.1 to 2.3, recommends specifying the validation plan early and relating expectations to the intended use.

1. **Scope.** Confirm whole counties and the routes and transit markets they cover. A city search can include a large area outside the city. If a major employment center sits just outside, include a larger boundary test. Use the same interior corridors for both comparisons.
2. **Data.** Record vintages and definitions. Inspect **Data sources** and open **Files to check** for missing reuse terms. A feed listed in the inventory can have been checked and discarded. Review notices for service dates, agencies and gaps. Check the right to distribute local observations and source files before sharing a study.
3. **Split.** Assign complete corridors or clusters to calibration or holdout before inspecting model estimates. Reserve all directions, related roads and days together. Keep a dated copy of the plan and the exact observation file with its hash. Identify any fitting data that also enter population, land use or boundary demand.
4. **Baseline.** Run the standard model first. Keep the same input cache, donor pack and settings for all paired runs. Separate repeatability tests with the same seed from sensitivity tests with different seeds. Never edit `inputs` or `results`.
5. **Acceptance.** Set local criteria by application, road type and geography before review. Specify how to treat coverage, data uncertainty, convergence, contrary findings and missing information. A pass on one test does not override a material failure elsewhere.

## Saved evidence

In **Overview**, check the model status, file check, assignment and feedback separately. The file check compares saved bytes with the original inventory. It cannot establish authorship or authenticity. Keep a trusted copy of the manifest and the model signature outside the run. Restore the original files if verification fails.

A stable result can disagree with observed traffic. Assignment tests the stopping conditions for network loading. Feedback tests whether successive demand and travel time estimates settled. Compare only complete runs, and flag missed or unknown stopping conditions before interpreting any difference.

Open **Reality check**. Review out-commuting as a share of resident primary jobs and in-commuting as a share of jobs in the area. Those figures have different denominators. A LODES primary job does not establish daily travel. Missing workplace states can understate travel out of the region. Check unmatched jobs, unrouted vehicles, estimated station volumes and earlier source years.

Expand **Where residents work and local workers live**. Look for large employment centers or residential areas just outside the boundary. Search by name, state abbreviation or five-digit county code. This table uses only recorded jobs across the boundary. For example, if residents hold 400 jobs elsewhere and 100 are in one county, its outbound share is 25%. The inbound share uses all recorded local jobs held by nonresidents. Each job follows the year of the workplace file. If a local workplace file records a home in an area without a corresponding workplace file, the table keeps incoming jobs and leaves the reverse direction unavailable. Check older years, unavailable directions and any county name changes. Earlier studies may lack the table.

Choose a second boundary using the employment patterns, road and transit connections, major destinations and the planning question. Save a new study. Hold the seed, pack, common input years and model settings fixed. Match the same physical counters and travel directions before viewing either assignment. Link numbers can change. Compare both results with the same observations. A larger region changes the population, zones and network, so a change in regionwide mileage alone cannot establish an improvement.

The resident model locates work inside the region. It later changes the trips loaded on roads and transit and adds external travel. Resident tours and assigned traffic therefore describe different populations. An apparently short commute can reflect a clipped boundary. Test the geography before changing workplace preferences.

### Boundary demand

**Check the gateways against a map first.** Version 0.1.0 can add a false gateway or drop a real one where a road crosses the boundary more than once. It can affect any road class, including an Interstate. The development version [corrects this rule](milestone.md#gateway-correction). The check is still needed there because the map data ends about 5 kilometers past the county line.

1. On a map, list the main roads that cross the region's boundary. Mark each one that crosses more than once, even if the crossings are far apart.
2. Look for each road in `results/external_stations.csv`. Use its road name and coordinates. Do not filter by `class`, which can come from the traffic count.
3. If a road leads away from the region and has no station where it finally leaves, the model dropped a real gateway. In **Notices**, read the entry about roads that leave and come back. Check whether the outside stretch meets another road that leads away or serves a community. The development version gives a gateway there to freeways, expressways and principal arterials, and to a smaller road only if it carries the number or name of the returning road.
4. If a road only leaves and returns, with nothing outside that adds traffic, its station is false. Check unnamed roads too.
5. Read any notice that counts at a station disagree. It appears when the highest is at least 1.5 times the lowest. Confirm the right count with the agency that publishes it.
6. Read any warning about a station outside the counties or a road that runs 5 miles or more outside. The first can carry a typical volume or none. The second leaves out traffic to the places it passes. Adding the neighboring county to the study addresses both. Check whether a station outside the counties repeats one at the county line under another road number.
7. Read any warning about a station that may stand for both ends of a road. The road can cross only a corner of the study area. Its whole count then enters the model as traffic to, from or through the area.
8. Do not rely on traffic near a wrong or missing station. Matching the adjustment targets does not rule out either error.

In **Reality check**, expand **Boundary trip estimates and count inputs**. A through trip starts and ends outside the region and crosses the modeled boundary twice. A commuter, nonwork driver or truck with one end inside contributes one crossing. The station inputs mix counts and estimates. The trip figures describe selected components of demand in the last iteration. They are neither observed weekday movements nor a breakdown of miles on a particular road.

Expand **How the model paired through traffic**. The target is the assumed number of through vehicles at each station per day. Each trip uses two stations. In a fictional example, one station has a target of 300 and its only eligible partner has a target of 100. The pair can carry at most 100 through trips. That accounts for 200 of 400 targeted crossings. The other 200 crossings stay available for other traffic. They are not an observation of 200 missing trips.

Check `class`, `class_from`, `through_target`, `through_assigned` and nonwork vehicle trips in `results/external_stations.csv`. The model limits through pairs to freeways or expressways, including Interstates, and principal arterials. A region served solely by lower-class roads can receive zero through demand by construction. Check for short, plausible routes on other roads as [Report 716 recommends](methods-review.md#what-the-model-borrows-from-report-716). Even eligible roads need suitable partners. Remaining car volume after through traffic and commuting helps set nonwork trips. Matching a station count can therefore hide a wrong split between travelers stopping here and those passing through.

The table requires a verified study. The station count, total daily volume and twice the number of through trips must agree with the summary. A missing or inconsistent table is unavailable. A warning appears when the shortfall is visible at one decimal place. That display precision is not a test of fit.

Check the route against station pairs, trip origins and destinations or a larger boundary. A daily count alone cannot separate these markets. If conclusions depend on the split, report that uncertainty before interpreting changes to the road.

## Adjustment results

Run again with **Adjust constants and distance terms to local data** enabled. The model shifts selected constants and a workplace distance factor, then repeats traffic feedback. It retains the donor's other behavioral assumptions. This is a calibration exercise. It does not estimate local preferences from a new household survey.

| Target | Denominator and reference | Numerical stopping rule |
| --- | --- | --- |
| Five vehicle shares | Occupied households, excluding group quarters. ACS B25044, zero through four or more vehicles | Each absolute difference ≤ 0.5 percentage points |
| Five commute shares | Workers in the included groups. ACS B08301 and model shares each rescaled across drive alone, carpool, transit, bicycle and walk | Each absolute difference ≤ 0.5 percentage points |
| Mean work distance | LODES jobs with both ends inside the region. Straight-line miles | Absolute relative difference ≤ 2 percent, with positive observed mean |

Read **Final model** first. The fixed travel time pass can meet a tolerance and lose it after congestion changes. Compare each target with the initial and last fixed-time values. Review large changes in equivalent minutes, zero simulated shares with positive observations and missing sources. No adjustment is complete unless all 11 requested targets have usable values and meet their tolerances. An unavailable value cannot count as a match.

When a public observation is updated, keep the original fit and the later comparison separate. A later ACS release can share four survey years with the original five-year estimate. Even a revised figure published for the same period can differ from what the model fitted. A warning identifies original targets that the comparison cannot confirm. Such observations can still share data with the adjustment.

These tolerances govern the algorithm. They do not measure survey uncertainty. [Census ACS accuracy guidance](https://www2.census.gov/programs-surveys/acs/tech_docs/accuracy/MultiyearACSAccuracyofData2024.pdf) reports 90 percent margins of error. Check sample reliability for the same geography, years and denominator. Do not reuse the margin for an original share on a rescaled five-mode share. Sampling errors can be correlated. LODES has different coverage and disclosure limitations.

## Weekday counts

Open **Local counts**. Choose a local UTF-8 CSV or paste text. **Insert header** fills an empty text box. Use the file selector when the original file hash matters. Pasting can change line endings. Each file is limited to 2,000 records and 384 KiB. No observation is uploaded or used to update the model.

```csv
site,source,date,hours,group,screenline,role,osm_way_id,link_id,a_node,b_node,direction,weekday_vehicles
S1,Example,2025-04-15,24,West,Creek,holdout,77,1,2,3,AB,1250
S1,Example,2025-04-15,24,West,Creek,holdout,77,1,2,3,BA,908
```

The example is fictional. Replace all fields with checked records.

| Fields | Entry rules |
| --- | --- |
| `site`, `source` | Use a unique station label and a traceable source. Give separate carriageways distinct site IDs. Use the same site, source, date, group, role and identifiers for both directions on one link. |
| `date`, `hours` | Enter one complete Monday through Friday in local time as YYYY-MM-DD and 24 hours. One year per file. Check for holidays, construction, unusual events, clock changes and seasonal effects independently. |
| `group`, `screenline` | Name the sampling group. Keep a screenline blank unless the records cover its intended movements. Use a single date, group, role and spelling per named screenline. |
| `role` | Use `calibration` for observations available for diagnosis or fitting and `holdout` for reserved observations. No group, link or shared OSM way may straddle roles in one review. Splitting a file cannot enforce separation between files. |
| `osm_way_id`, `link_id`, `a_node`, `b_node` | Copy positive integer IDs from `inputs/network_links.csv`. Pick the OpenStreetMap way at the count location from the link's list. Preserve A and B order. Confirm the road, intersection side, ramps and parallel links on the map. Recheck matches after a network change. |
| `direction` | AB goes from A to B. BA goes from B to A. Use `total` for both directions on one two-way link. A one-way link accepts AB. Never enter a total and one of its component directions. |
| `weekday_vehicles` | Whole vehicles for that movement over all 24 hours, including trucks. A zero is an observation. Never substitute a missing count, passenger car equivalents, a peak hour, an annual average or a factored estimate. |

Select **Review observations**. Verify the identities and roles, retain the SHA-256 with the protocol, then choose **Compare with this study**. Review exclusions first. An excluded road contributes no model estimate to the statistics. The app separately counts confirmed links and observations omitted because the model cannot assign trips there. Two directions can count as two observations on a single link. Missing these roads can make the errors look smaller. Use **Show link** for an available candidate, including mismatches. Confirm the match before drawing conclusions.

A holdout on a boundary station link is excluded. A different link sharing a way with a station is flagged for investigation. Shared sources or nearby sites can still make a comparison dependent. Earlier road tables lack the assignment eligibility field. Check zero flows against network connectivity. The software cannot certify independence, verify a date was representative, or discover an omitted crossing.

Review calibration records first. The desktop marks holdout values **Reserved** in the plan and hides pasted text after review. The first comparison displays only calibration results. You can export the calibration map at this stage. Freeze the model before you open **Review holdout observations**. The app then checks the study and full report again and displays reserved results separately. **Save full report as JSON** includes **both roles** and appears inside that section when the file contains holdouts.

These steps reduce accidental exposure. The original CSV, pasted text and command-line plan can reveal the values. Keep reserved observations in separate custody for a blind evaluation. If a finding changes the model, record that use and obtain new holdouts.

### Map the differences

Choose **Map calibration differences**. The equivalent holdout control appears after you open the reserved results. The map shows only matched records for that role. Check the number matched against the number submitted. A missing road can be an exclusion. Look it up in the table.

1. Choose **A to B**, **B to A** or **Two-way total**. The letters name the endpoints of each link. They do not indicate a common compass direction. Single arrows follow travel. A double arrow denotes a total.
2. Choose **Site**, a numbered label or an arrow. The list starts with the largest absolute difference. Use the list for nearby sites whose labels do not fit. Check the node order, source, date and warnings. A negative number means the model assigned fewer vehicles than were counted. A positive number means more. The line marks the segment. The CSV supplies no counter coordinates.
3. Choose **Fit all** to see the selected movement across the network. Press Escape or choose **Back to counts** to return. The ordinary **Maps** tab retains its own layer and view. Its PNG omits count annotations. Export the matched lines separately for GIS.

### When a counted road has no modeled traffic

Check the movement and date first. Confirm that the segment existed, was open and had the same direction during the count. A model link may combine several OpenStreetMap ways. Verify which way passes the station. The link table can confirm membership but cannot locate the counter.

Use **Show link** to inspect the segment, connecting roads and parallel routes on the daily traffic map. That layer combines directions. Check whether the study marks the road as available for assignment. A connected road can carry zero vehicles if modeled trips take other routes or the zones connect to the network on the wrong side of the site. Compare free-flow and congested times, route continuity, zone connections and the study boundary. Keep matched zeros in the error summary. Document the miss before changing any behavioral parameter.

One-way ramps may carry boundary traffic even where they fall outside the main connected road network. New studies include these connections in the road eligibility check. A road in the routing buffer remains outside the count area. If the table marks a road unavailable despite assigned traffic, preserve that run and create a new baseline with the corrected build. The [developer route checks](evidence-tools.md#independent-development-checks) test internal and station trips separately.

## Interpretation

Each matched record gets equal weight. Read the directional and two-way summaries separately. The app groups errors by role and model road class. A direction is an observation, so two directions at one location are related. Report both coverage and sample size. Small samples and partial screenlines cannot support general accuracy claims.

- **Difference** equals modeled minus observed vehicles. Positive values indicate overestimation. **Mean bias** averages those signed differences. Percent bias divides their sum by the sum of observed counts and multiplies by 100.
- **Mean absolute error** averages absolute differences. **Root mean square error** takes the square root of the mean squared difference. Both use vehicles per weekday. Percent RMSE divides RMSE by the mean observed count and multiplies by 100. A zero denominator gives no percentage.
- **Screenline** totals include only the specified movements. One missing match suppresses both totals for that line. Check for duplicate crossings and roads left out of the file. A sum can conceal offsetting directional errors.
- **HPMS** compares weekday assignments with annual average daily traffic on matched road lengths. The latter includes weekends and can include counts advanced from an earlier year. Excluding direct boundary inputs still leaves possible shared road-class estimates.

## GIS review

Use **Save matched calibration links as GeoJSON** or the corresponding control inside the holdout review. The file goes to `exports`. Keep the JSON report for observations that could not be mapped. Link geometry represents a road segment, not a surveyed counter location. Each feature carries the study and file identities, role, source, date, movement, modeled and counted volumes and signed error.

In QGIS, add the GeoJSON as a vector layer. In ArcGIS Pro, use **JSON To Features** and choose **Polyline** for GeoJSON. Coordinates are WGS 84 longitude and latitude. Keep long identifiers as integers or text. Filter `direction` before symbolizing. AB and BA overlap and point in opposite directions. Total lines follow the stored A to B geometry and represent both directions. Use distinct colors on either side of zero for `difference` and width for `absolute_error`. Label units and show how many submitted records were mapped. Retain road attribution, local count credits and the uncalibrated status on every figure.

## Repeated seeds

In **Overview**, open **Compare adjustment across random seeds**. Open any missing folders through **Run** first. Include exactly one borrowed and one adjusted run per seed and at least two seeds. The open study counts toward the selection. The app reports other finished runs in these counties left unselected. It has not checked whether they are compatible. The app verifies run files and requires compatible builds, source inventories, settings, networks, zones and HPMS comparison coverage. Within a seed it also compares common input files. It does not know which seeds you promised to include. Check the list against your protocol.

Each change equals adjusted minus borrowed at the same seed. Each adjusted run refits its constants. The mean and sample standard deviation describe the paired changes. The observed range is not a forecast interval. Two pairs permit arithmetic but say little about variability. Add prespecified pairs appropriate to the decision, document convergence for each run and retain unsuccessful attempts. An unavailable value suppresses the average for that measure. A fall from 1% transit to zero is a decrease of 1 percentage point. The app shows zero only when a complete trip inventory supports it. Check every missing target change before concluding that no gap increased.

Look for opposing changes in matched vehicle miles and section RMSE. A total can improve when large positive and negative road errors cancel. Under **Absolute gaps from adjustment targets**, a positive change means a worse fit. Expand each seed and save the paired JSON report. Review all denominators, causal limits and contrary evidence before selecting a case.

## Further evidence

A defensible forecast requires more than paired adjustment. Test response to a known change, verify travel times and select a holdout that represents the geography and use. Existing studies cannot establish the effects of a proposed road, land use change, fare policy or new transit service. The [roadmap](roadmap.md) describes the tests planned for those decisions.
