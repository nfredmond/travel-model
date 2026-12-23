# Study evaluation record

Use this template before you inspect modeled values. Save the completed copy **outside** the model folder. Record the date, author, approver and version. Keep a new dated copy with each amendment. The [local evaluation guide](local-evaluation.md) describes the calculations.

## 1. Decision and limits

| Record before modeling | Study entry |
| --- | --- |
| Decision maker, question, alternatives and date | |
| Existing conditions year, analysis period and travel markets | |
| Smallest difference that could change the decision, with units | |
| Required geographic detail and populations affected | |
| Consequence of a wrong answer and evidence needed | |
| Unsupported outcomes that must stay out of the report | |
| Reviewers, authority to release data and retention plan | |

Do not use weekday volumes to infer queue length, crash reduction, induced demand or policy effectiveness. A link estimate can be unreliable even if total vehicle miles agree. If the question requires unmodeled behavior or finer geography, change the method before proceeding.

## 2. Data and geography

1. List whole counties, source vintages, reporting zones, stations, major destinations and routes cut by the boundary. Draw a second, larger area if a major destination or gateway sits outside. Keep a common interior evaluation area.
2. List each input, provider, download date, period, unit, coverage, license, corrections and file hash. Identify proxies, missing states, mismatched years and agreements that require a person's decision.
3. Reconcile total residents, group quarters, households, workers, jobs and school enrollment against controls. Identify which quantities were constrained. Record sample and disclosure limits.
4. Check network continuity and prohibited moves on the routes used in the decision. Check lane and speed sources, connectors, disconnected zones and directions. For transit, record calendars, missing operators, fares, access assumptions and differences between scheduled trips and actual service.
5. Record how the evidence relates to the model. Choose **input**, **fit target**, **related diagnostic**, **reserved observation** or **unavailable**. Record every applicable use. A correlation between two sources may remain even when their file names differ.

## 3. Decide what counts as useful agreement

Set criteria for this decision before measuring fit. Cite an agency requirement or justify the tolerance from observed variation and the consequence of error. Give the metric, denominator, weighting, minimum coverage, decision rule and response to failure. The software's numerical tolerances serve a different purpose.

| Evidence | Examples to specify |
| --- | --- |
| Household and person | Comparisons by household size, income, vehicle access, age, work status and geography. Check weighted survey definitions and effective samples. |
| Activities and trips | Trips per person, participation and nontravel, purpose, mode, trip length and time distributions. Include the share outside each reported range. |
| Work patterns | Resident versus workplace denominators, external shares, district flows, direction, time of day and distance. Compare totals before looking at the distribution. |
| Roads | Number of independent sites, excluded movements, signed bias, absolute error and percent RMSE by class, volume band and geography. Include complete screenlines and direction. |
| Travel time and congestion | Matched route, day and peak period, travel time and speed distributions, VMT and vehicle hours with consistent network coverage. Do not treat volume divided by capacity as measured delay. |
| Transit | Operator, mode, period, boarding, linked trip and transfer definitions. Check service coverage before route comparisons. |
| Access and equity | Opportunity definition, travel time and cost threshold, zone size, service day and subgroup sample quality. Suppress unsupported small cells. |
| Forecast response | Previously observed change, timing, control area, affected groups, confounders and an independent estimate of the expected range. |

Some checks require external analysis. See the [capability matrix](capabilities.md). In particular, local import currently covers daily roadway movements only.

## 4. Reserve observations

- Name a custodian. Record the sampling frame, known omissions, dates, vehicle definition, source rights, seasonal or event exclusions and matching rules. For permanent counters keep lane coverage, all 24 distinct local hours and provenance for both directions.
- Reserve complete groups by corridor, market, day or geography as appropriate. Keep parallel roads, both directions and repeated days together. Record a rationale for how well the reserved data cover the intended use. No split percentage works everywhere.
- Check overlaps with assigned boundary volumes, road-class defaults, fitted data and earlier studies. Trace each station to the selected road and movement without inspecting its model estimate. Save a dated map, CSV and SHA-256. The software checks roles within one file. Only a custodian can protect records across files and earlier reviews.
- Have the custodian keep a separate unopened file for a blind review. The desktop withholds reserved values from the first comparison. Anyone with the source CSV can still read them, and the full report contains both roles. If any reserved values inform a change, retire that set and obtain new independent observations.

## 5. Freeze the experiment

| Required item | Study entry |
| --- | --- |
| Application version, build and pack identity | |
| Cache inventory and data vintage exceptions | |
| Common assumptions and explicit changes | |
| Borrowed or adjusted baseline and reason | |
| Seeds in order, number of pairs, reason for sample size | |
| Worker settings and platform repeat checks | |
| Convergence measures, stopping limits and handling of failures | |
| Calibration sequence and limits on changes | |
| Prior ranges, sensitivity cases and anticipated signs | |
| How to handle mixed evidence, missing outcomes and multiple comparisons | |
| Rules for extending, abandoning or repeating the experiment | |

Run the borrowed case first. Investigate data and boundary errors before adjusting behavior. Record each hypothesis, changed parameter, units, scientific basis, reviewer, rationale, expected response and stopping rule. Keep failed attempts. Do not edit recorded results or overwrite a baseline. Each adjusted study fits its own constants. A project scenario needs a separate test with coefficients held fixed.

## 6. Record every attempt

| ID, seed and role | Inputs and result hashes | Convergence and missing data | Measures by group and geography | Exclusions, warnings and disposition |
| --- | --- | --- | --- | --- |
| | | | | |

Check repeated runs of the same configuration for identical results. Summarize paired changes across seeds, including unfavorable signs and unsettled runs. Evaluate day-to-day variation separately. Retain actual measurement uncertainty, survey margins, network assumptions and boundary effects as distinct sources of uncertainty. State where they remain unknown.

For a boundary test, keep the same interior observation sites and days. Rematch links from actual geography. Compare coverage, cross-boundary jobs, traffic by direction, resident distances and the conclusion. The paired adjustment tool intentionally refuses runs with different boundaries. Do this test separately.

## 7. Disposition

Choose **suitable for the stated use**, **limited to specified uses**, **additional evidence needed** or **unsuitable**. Give each failure, unresolved assumption, distributional impact and conflicting result. State what would change the decision. Distinguish software agreement, calibration and genuinely independent observations. Have a second analyst reproduce the key result before relying on it. Record approval and distribution rights separately.
