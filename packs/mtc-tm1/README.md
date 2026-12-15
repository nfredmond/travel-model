# Metropolitan Transportation Commission Travel Model One

The app borrows a model from the San Francisco Bay Area. Every regional run is **uncalibrated**, including a run in the Bay Area. Local data replace the example population and network. They do not establish the accuracy of the borrowed coefficients.

## What the pack contains

The 156 files in `configs/` match the [ActivitySim 1.6.0 prototype_mtc configuration](https://github.com/ActivitySim/activitysim/tree/8ca6741c83e44e70fbfe718cb91066dece989805/activitysim/examples/prototype_mtc/configs) byte for byte. The unused `legacy-1.1.3` folder and example data are excluded. See [the manifest](pack.json) for source files, modifications, regional limits and unresolved questions. [ActivitySim's license](LICENSE.txt) applies to its files.

The base configuration has no work-from-home step. Regional runs add `options/work_from_home/` from ActivitySim's MWCOG example. The target is the share of workers who work at home in American Community Survey table B08301, when available. A target used to build the model cannot independently test that same result.

A run can add one of three further options. Their configuration files overlap, so unsupported pairs stop with an explanation.

| Option | What to review |
| --- | --- |
| Telecommuting frequency | MWCOG coefficients and regional assumptions, including the unverified dollar year for income terms |
| Vehicle choice and allocation | A 2017 fleet and cost assumptions, with no constraint against two simultaneous uses of the same vehicle |
| School escorting | The regional override counts an empty passenger list as zero children. The donor expression counts one. The reference tests cover both versions. |

## Base model units

MTC documents [household income](https://github.com/BayAreaMetro/modeling-website/wiki/PopSynHousehold) in year-2000 dollars. [Zone data](https://github.com/BayAreaMetro/modeling-website/wiki/TazData) use $30,000, $60,000 and $100,000 income thresholds and year-2000 cents per hour for parking. [Model properties](https://github.com/BayAreaMetro/modeling-website/wiki/PropertiesFile) give values of time in year-2000 dollars per hour. These sources were checked December 12, 2026.

The properties identify a BATS 2000 file for trip departure proportions. The estimation survey and year for the entire coefficient set remain unverified. The base units do not establish the price year of every optional model.

## Reproducing a run

Use the complete pack from the same build. The run records a SHA-256 digest of all pack files, including this note. Regional changes belong in separate overrides. The source comparison tests check the donor bytes against Git objects at the pinned commit and test the documented changes to the option files.
