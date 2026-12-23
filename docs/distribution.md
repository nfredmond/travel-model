# Windows distribution and upgrade guide

**Keep the build that created a paused run.** Complete the run there or keep it and its data together until you can resume with that build. A new engine can open a finished study without being able to resume its checkpoint. The current public download is the [0.1.0 Windows preview](https://github.com/nfredmond/travel-model/releases/tag/v0.1.0). The 0.2.0 source is a development preview. Consult the [test record](milestone.md) for the checks completed on each build.

## Installation choices

| Choice | Intended use | Upgrade |
| --- | --- | --- |
| Setup EXE | One Windows account. Installation under the current user's local application data. | Close Travel Model. Run the newer setup for the same account and check the version in About. |
| MSI | Managed x64 machines. Installation under Program Files. | Have the administrator upgrade the existing machine installation with the new x64 MSI. Keep the upgrade code. |
| Portable ZIP | A separate program folder. Extract the entire ZIP and keep the model pack, instructions and licenses beside the program. | Extract the new ZIP to a different empty folder. Keep the old folder until the checks below pass. |

The portable program uses the same default data folder as the installers. It does not isolate studies by itself. Do not mix installer types to update a single installation. A per-user application can coexist with a machine registration and leave two shortcuts or two versions. Review the install and data folders in About before removing anything.

### Download checks

1. Use the release page. Check the tag, prerelease label, operating system and architecture. Download the chosen asset and `SHA256SUMS.txt` for **that tag**. In PowerShell from the download folder, use the actual file name. For example, for the public setup program run `Get-FileHash -Algorithm SHA256 -LiteralPath .\travel-model_0.1.0_x64-setup.exe`. Match every digit to the line with that exact file name. Stop if it differs.
2. For the portable program, retain `CONTENTS-SHA256.txt` with the extracted files. Check the resources against that list. Re-extract from a verified archive if a pack or license file is missing. The app and the command-line model have the same executable name and different functions.
3. The development packages are unsigned. A checksum detects a difference from the published file. It cannot identify the publisher if both the asset and its checksum were replaced. Follow local Windows security policy. If execution is blocked, consult the administrator. Do not disable those protections.
4. The desktop requires Microsoft Edge WebView2. The installer embeds the bootstrapper. A computer without the runtime may need internet access to install it. Check the installed runtime, pack, cache and data rights before planning offline use. A fresh region requires public downloads.

### Study retention and recovery

1. Close every copy and back up the complete data folder, including `runs`, `state` and `data-cache`, plus any study folders opened elsewhere. The default is `%LOCALAPPDATA%\io.github.nfredmond.travel-model`. Check About for overrides. Protect the backup and do not publish it. Keep separately trusted copies of study manifests, source terms and the original program.
2. After upgrading, confirm the application version, cache location, saved settings and list of runs. Open a previously completed run from disk. Compare its results signature with the stored record, inspect the map and original observations, and check representative source dates. An earlier study may lack an assignment membership flag or the working checksums now required for a new comparison. See [repeat comparisons](evidence-tools.md#repeat-the-public-comparison).
3. If anything differs, stop before starting or resuming a run. Keep both versions, the failed copy and the original backup. Diagnose the version, pack and file inventory using a copy in an isolated profile. Restore to a separate folder. Avoid replacing the only copy of a newer study with an old backup.
4. Removing an application and deleting user data are separate decisions. Use Windows Installed apps or the organization's managed removal process. Avoid any option to remove saved data while studies must be retained. Check the backup, saved files, shortcuts and registration after removal. For the portable build, remove only a program folder you have confirmed contains no studies.

## Candidate verification

Maintain the product name **Travel Model**, identifier `io.github.nfredmond.travel-model`, executable `travel-model.exe`, package publisher `nfredmond` and MSI upgrade code `ebaa37c8-2d4b-5560-b2a7-1690bddd8f58`. The package publisher string is metadata. The package version must agree with both Rust workspaces, the JavaScript manifest, executable metadata, installers, release tag and instructions. Treat a development build as a prerelease even when Windows uses a three-part numeric version. Choose a higher three-part Windows version before distributing a different build to anyone who received an earlier installer. Reusing a version can prevent MSI upgrades. Test the upgrade from each distributed version.

- Follow the [engine reference workflow](../reference/README.md) and [desktop build instructions](../apps/desktop/README.md). Check the inventories of complete third-party notices. Inspect the executable for local paths. Verify all candidate hashes, embedded ledger bytes, model identity, x64 scope, pack completeness, expected files and unsigned status. Record sizes. Run negative controls on disposable copies. Check for unexpected research data, credentials and developer runtimes.
- The [CI workflow](../.github/workflows/ci.yml) exercises [installation and upgrade](../apps/desktop/scripts/test-upgrade.ps1) on disposable GitHub-hosted Windows machines for repository branch pushes and release verification. It checks both published 0.1.0 installer hashes first. Each installer family has a fresh install, a same-family upgrade, a self-test and a removal check. File markers in a study, the cache and settings detect unintended deletions. The script refuses ordinary local execution. Do not simulate the runner's environment on a personal machine.
- Markers test retention. Separately reopen completed earlier studies. Exercise cancellation, the original build's resume, offline startup and export on an isolated profile. Repeat with a standard user, a machine managed by an administrator, non-ASCII paths and high display scaling. Record any endpoint security blocks. A hosted administrator test cannot establish these outcomes.
- A release tag triggers a new verification and draft process. Review the exact draft assets and notes, state every remaining limitation and obtain explicit publication approval. A branch check or unsigned binary alone does not authorize distribution.

## Signing options

Prices below are estimates in US dollars before tax, checked December 23, 2026 UTC. No account, application or purchase is required to use the current model.

| Option | Estimated service cost | Conditions and tradeoff |
| --- | ---: | --- |
| Unsigned preview | $0 | The user can compare hashes. Windows may warn or block execution, and some organizations require an approved signature. |
| [SignPath Foundation](https://signpath.org/terms) | $0 if accepted | The foundation signs eligible public open-source projects under its publisher identity. Review all component licenses, including the bootstrapper, documented releases, automated build origin, member authentication, code review, attribution and manual approval. Eligibility is undetermined. |
| [Microsoft Artifact Signing](https://azure.microsoft.com/en-us/pricing/details/artifact-signing/) | Basic $9.99 a month for up to 5,000 signatures. Premium $99.99 for up to 100,000. | [Public Trust identity validation](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart) supports individual developers in the US and Canada under the stated billing and identity conditions. Review which personal details appear on the certificate profile. Confirm current rates and identity requirements before proceeding. |

Microsoft lists the base fees in the [Azure retail API under Trusted Signing](https://prices.azure.com/api/retail/prices?$filter=serviceName%20eq%20%27Trusted%20Signing%27) and monthly quotas on its pricing page. These figures exclude extra usage, billing terms and engineering time.

First check whether the foundation's conditions fit the build and desired publisher. If the project's own identity is required, compare the individual certificate exposure and recurring fee with the benefit to users on managed systems. Any application, signing service or payment requires an owner decision. Neither option guarantees acceptance by every organization.

Before changing the pipeline, sign an isolated test build with authorization. Verify publisher, timestamp, trust chain and file coverage on a clean machine. The current payload check allows only the three-byte installer marker in an otherwise identical executable. Signed payloads need a verification design that recognizes the authorized signature and still fails for changed code or resources. Generate release checksums after signing.

## Other platforms

The shared engine and front end provide a starting point. Windows-specific packaging, local paths, file locking, fonts, WebView behavior and math results remain test requirements. First run the locked engine and identical reference cases on a second platform, then compare seed and thread signatures and the first divergent calculation. Test the desktop, local data location, updates and removal separately. Linux needs a supported WebKitGTK stack and packaging target. macOS requires a separate distribution and notarization decision. Neither platform has a supported public build.
