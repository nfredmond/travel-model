# Travel Model development roadmap

**December 23, 2026.** The next decision is whether a planner can trust the evidence attached to a saved baseline. The [0.2.0 development milestone](milestone.md) tackles this first. The next proposed experiment changes one road and measures the response across paired runs. A planner should eventually be able to build, evaluate, change and explain a US travel model without writing code, creating an account or hiring an AI service.

This is a sequence of acceptance tests. Version numbers after 0.2.0 are proposals. A publication decision is separate. The [capability matrix](capabilities.md) records current access and evidence. The [original numerical requirements](plan.md#tolerances-stated-before-any-port) still apply.

## Priority and tradeoffs

1. **Preserve evidence.** An edited trip table could acquire a fresh manifest. A later analyst could then rely on the wrong trips. Refuse a new comparison if the saved evidence changed, and keep the original observations.
2. **Make failures visible.** A county total can agree while road sections disagree. Modelers need final target status, missing values, direction, boundary inputs and convergence in the same review. A missing measure must stay missing.
3. **Test the geography.** Changing a preference coefficient cannot restore a missing crossing or put a zone connector on the correct side of a river. Diagnose unexpected zeros, unrealistic paths and external exposure before fitting.
4. **Test one change at a time.** A project comparison needs a fixed reference case, shared inputs and repeated seeds. Re-estimating each alternative can conceal the response. Start with the smallest road change that can disprove a modeling assumption.
5. **Expand coverage after measuring cost.** Dense matrices and repeated demand runs constrain large studies. Use measured stage peaks and real network sizes to decide which bottleneck to address. Preserve numerical agreement and show the resource implications before a download.

For similar risks, favor a workflow a planner can finish and reopen. Compare alternatives on elapsed time, accessibility, maintenance cost and the number of settings where they work. Preserve an unassisted path for every core action.

## 0.2.0 development milestone

| Decision | Acceptance evidence | Remaining limit |
| --- | --- | --- |
| Can I still trust this saved baseline? | Refuse edited tables and working files before downloads. Verify the donors and original inventory again before saving. Keep later observations in a separate directory. Reopen earlier studies and explicitly identify missing working checksums. | A manifest stored with its files cannot authenticate itself. Retain a separate trusted copy. |
| Did the adjustment still fit after traffic changed? | Report all 11 targets before adjustment, after the last fixed-cost pass and after feedback. Exercise missing targets, zero values and final drift. Identify the role of each observation. | Borrowed behavior and shared inputs still constrain interpretation. |
| Which roads disagree? | Check dated directional counts against confirmed links. Demonstrate exclusions, zero-volume errors, complete and incomplete screenlines, role separation, and readable GeoJSON in two GIS products. | The user must confirm the location, date, traffic definition and prior use. A reserved role alone cannot prove independence. |
| Does the result depend on the seed? | Compare complete pairs only. Reproduce the values, spread and adverse changes from the original tables. Reject changed sources or settings. Suppress incomplete summaries. | The comparison refits each adjusted seed. It cannot estimate the response to a project. |
| Can a new user evaluate the app? | Check desktop workflows on saved studies, the Windows package inventory, the public download links and the preview at narrow and wide widths. Show all previously released regional examples and their limitations. | Publication, installation on managed PCs and local predictive evidence have separate requirements. |

Use the [development record](milestone.md) to distinguish completed tests from pending ones. Before distributing a new build, follow the [Windows release checks](distribution.md).

## 0.3 proposal. Road changes and boundary tests

**First correction.** Correct the station rule so that it neither adds false gateways nor drops real ones. Follow each direction of travel before joining crossings. Test whether the outside stretch leads away before removing a station. Pass these cases on every eligible road class, with the same result under different node numbers:

- A full return, within and beyond 2 kilometers.
- Two directions that merge outside and continue.
- A return beyond 2 kilometers that meets a main road leading away.
- A road that leaves, returns and leaves for good, divided and undivided.
- A road without a name or number, and one that changes its name outside.
- Two crossings that share one point outside.
- A turnaround beyond a true gateway, and a road that weaves along the county line.
- Ramps that cross the boundary beside a station.

See the [known defect](milestone.md#known-defect).

**Decision.** Can the model identify a credible rerouting response to a closure? A closure provides an observable test. A prohibited movement must carry zero vehicles, displaced travel must be accounted for and an unaffected control should remain unchanged when its costs and demand stay fixed.

1. Record a baseline manifest, build, crosswalk, network, pack, observed data roles and fixed coefficients. Clone the scenario by reference. Store a versioned change file with the parent signature, affected link, ordered nodes, way, direction, prior value, new value, source and reason. Reject a stale match or contradictory changes. Keep the original run immutable.
2. Implement a one-direction closure on a small known network. Check a parallel detour, a bridge with no detour, an unaffected trip, both directions, a connector and a boundary crossing. An empty change file must reproduce the baseline. Account explicitly for unreachable demand. Reversing the edit must restore the original result.
3. Apply the change before building affected graphs and travel times. Invalidate dependent checkpoints and rerun downstream stages. Compare fixed demand with demand feedback separately. Use the same population and seeds within each pair. Hold calibration parameters fixed across each comparison.
4. Show signed link differences, a common map extent and scale, network changes, screenline totals, assigned miles, travel time, unmatched movements and the range across seeds. Export the changes and both source signatures. Flag a sign reversal or a result that depends on the seed.
5. Test a documented historical closure or reopening with dates, comparison roads, count uncertainty and a before-and-after protocol fixed first. Include inconclusive findings. Demonstrate route direction and sensitivity before reporting magnitudes. Do not infer queuing, safety or causal policy benefits from static assignment.

**Boundary experiment.** Fix the inner evaluation roads, counts, year and seed list. Compare a core county with a larger travel market. Report outbound and inbound jobs with coverage, station sources, through and commercial loading, unrouted trips and repeated boundary crossings. Separate weekday observations from annual averages. Trace zero-volume roads to component membership, direction, network coding, nearest connectors, path cost differences and external access. Where practical, repeat with alternative connector sets and plausible external shares, one factor at a time. Preserve every attempted run.

Use these tests to compare an added county, a routing buffer and an external destination representation. They answer different questions. Extra routing roads do not add outside workplaces. Present candidate county sets with the change in captured jobs, crossings, memory and data vintages. Recommend a boundary only after testing it on areas excluded from development. Do not auto-expand a study or change defaults on the basis of a single case.

## 0.4 proposal. Growth and service alternatives

| Work | Required tests before use |
| --- | --- |
| Base year, future no-build and build | Record regional controls, price year, growth source, effective dates and all changes relative to the same future reference. Prevent a comparison that silently mixes years or counts background growth twice. |
| Housing and jobs by zone and sector | Distinguish redistribution from net growth. Reconcile sums, balance households and people, check school and employment geography and test zero or negative capacities. Reproduce unchanged scenarios. Report suppressed and unmapped records. |
| Frequency, evening service and access | Verify service dates, feeder paths, walk and transfer assumptions on known journeys. Match route, boarding and linked-trip definitions. Test a removed trip, a missed transfer and a service change with no plausible effect. |
| Capacity, tolls, parking, remote work and active travel | Require a documented behavioral mechanism, available alternatives, signed cost changes and a range from independent evidence for each new option. Test direction, saturation, substitution, zero change and reversibility. Disable unsupported effects. |
| Mapping and exchange | Add comparison maps with a zero-centered scale, matched geometry and accessible tables. Round-trip feature counts, direction, missing values, identifiers, units, CRS and scenario IDs. Evaluate an open matrix exchange against a second reader before committing to a dependency. |

Claims about induced travel, development feedback, mode substitution or long-run elasticities require separate empirical tests. A calculated difference alone does not establish the cause.

## Study coverage before 1.0

Predeclare the selection, decision, input vintage, measures, exclusions, review groups, uncertainty and local acceptance criteria in the [evaluation record](evaluation-protocol.md). Do this before viewing the test results. Preserve the unfavorable cases and a record of data that could not be obtained. Publish a case only with its own approval.

| Setting | Largest risk | Required evidence |
| --- | --- | --- |
| Rural county and small city | Long out-commutes, few observations, sparse transit | Directional gateway counts, small-area survey uncertainty, school and job geography, no-service days |
| Suburban county and high-commuting edge | Internal workplace constraint | Nested boundary comparison, inbound and outbound travel, trip length distributions, station coverage |
| Urban core and transit-rich region | Transfers, parking, crowding and walk access | Agency journeys, boardings and transfers, screenlines, peak directional counts, subgroup checks and unresolved fare limits |
| Multicounty metropolitan region | Truncated paths, mixed vintages and memory | Cross-state flows, incomplete LODES sources, intercounty trips, reproducible resource estimates and safe interruption |
| Freight corridor or visitor center | Commercial and seasonal demand | Vehicle classification counts, weekday and seasonal profiles, special generators and explicit residual demand |
| River, mountain or coastal barrier | Connector and bridge placement | Known crossings, detours, prohibited movements, closure response and counts on competing routes |

Compare household and person travel rates, purposes, times, modes, distances, origin-destination patterns, accessibility and geography with compatible surveys. Separate observed trips from synthetic controls. Reserve whole corridors, agencies or survey groups where dependence would contaminate a random split. Rebuild a past year with information available at that time. Compare changes at a later date, including comparison sites and plausible confounders. Disclose when the evidence supports only a baseline.

## Engineering and release gates

- **Numerical evidence.** For each port, compare identical upstream inputs and log the first divergence. Keep ActivitySim 1.6.0 and AequilibraE 1.7.2 as separate fixed references. Evaluate AequilibraE 2 on a separate fixture set and ledger before considering migration. Do not combine row counts across incompatible versions.
- **Resource use.** Record stage time, peak memory, disk growth, network and zone sizes, cold and warm starts, cancellation latency and restart work. Compare one and several workers on the same inputs. Before changing storage, benchmark repeated identical runs on at least a small and a larger study and check the outputs. Refuse impossible allocations early. A base-table estimate alone cannot promise a run will fit.
- **Usability and access.** Observe first-time planners selecting a boundary, reading a data gap, canceling and reopening a run, reviewing a count mismatch and exporting a map. Record failures and repeat the tasks by keyboard, with a screen reader and at Windows scaling settings through 200%. Include narrow layouts, offline recovery and denied permissions.
- **Reproducibility.** Rebuild from locked sources, verify the embedded ledger, compare serial and parallel outputs and repeat on every platform proposed for support. Require a repeatable study archive, licenses, first-run instructions, a tested upgrade and recovery path and explicit publication approval.
- **Professional use.** Require independent scientific review of the intended decisions and evaluation evidence, a documented response to material objections and user testing in representative settings. The planner must be able to explain the largest disagreement and the finding that would reverse a recommendation. A stable version cannot qualify every local study.

Optional AI may propose a study protocol or explain recorded evidence through the [documented commands](evidence-tools.md). Keep consequential changes subject to human review. Defer a hosted service, automatic tuning, a second donor and broader platform support until a documented need and these tests justify them.
