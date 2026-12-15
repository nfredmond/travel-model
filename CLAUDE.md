# Project conventions

One Rust travel model app: an activity-based demand engine ported from ActivitySim 1.6.0, road network kernels ported from AequilibraE 1.7.2, a feedback loop, public-data fetchers, and a desktop app for planners with no modeling staff. Read `docs/plan.md` first, then `docs/decisions.md` and `docs/research-notes.md`.

## Rules that do not bend

1. **Prove every ported piece.** A port is done only when a parity test compares it with the source tool on the same inputs, under the tolerance in `docs/plan.md` (constants in `tm_parity::tolerances`), and records the result with `tm_parity::ledger::check`. Never loosen a tolerance to make a test pass. If a criterion cannot be met, stop, find the first diverging value, and report it.
2. **Same seed, same answer.** Output must not depend on thread count, hash-map iteration order, or the operating system's math library. Sum in a fixed order. Use the math wrappers in `tm_core::math` for `exp`, `ln` and related operations.
3. **No Python in the shipped app.** Python lives only under `reference/`, which builds fixtures.
4. **Respect licenses.** Copy code only from permissively licensed sources, keep the author's notice in the file, and add the license text to `licenses/` and an entry to `THIRD-PARTY-NOTICES.md`. GPL, LGPL, AGPL, and EPL code may inform a method but is never copied.
5. **Honest results.** Results from borrowed coefficients are labeled uncalibrated. Every dataset shows its source and year. Never describe a planned or partial feature as complete.
6. **No reference data in git.** `fixtures/`, `reference/upstream/`, and `parity/` are ignored. Do not commit upstream example data, OpenStreetMap extracts, or generated fixtures.

## Project authority

Carry the owner's requested work through implementation, testing and release preparation. Choose the design, order of work and verification methods. Resolve routine problems directly and record material decisions in `docs/decisions.md`. After an interruption, check the working tree and the last completed tests before resuming.

For this project, make focused commits, manage the project remote, push reviewed changes and prepare release drafts as needed for the requested work. Follow the owner's stated publication scope. Practical authority over this repository does not extend to unrelated accounts, other projects, paid services or changes to the host computer.

## Working in this repository

- Toolchain: Rust 1.100.0 (pinned in `rust-toolchain.toml`), MSVC target. If `cargo` is not found or reports no default toolchain, the shell predates the install. Set `RUSTUP_HOME=C:\ProgramData\rust\rustup`, `CARGO_HOME=C:\ProgramData\rust\cargo`, and put `C:\ProgramData\rust\cargo\bin` on `PATH`.
- Use PowerShell 7 and the locked workspace. Run `python -B reference/setup.py`, then `pwsh -File scripts/verify-parity.ps1 -BuildFixtures -CheckEmbedded -Jobs 2` from the repository root. Omit `-BuildFixtures` when reusing matching inputs. See `reference/README.md` for source and dependency checks.
- Use a fresh ledger and a unique run identifier for each verification. Generate `docs/parity-ledger.md` only with `scripts/verify-parity.ps1 -Report docs/parity-ledger.md` after reviewing the changes. Recheck it with `-CheckEmbedded`. Never publish a partial or stale report.
- The desktop app uses its own Cargo workspace and lockfile. Follow `apps/desktop/README.md` for the TypeScript tests, strict Rust checks, license inventory, binary self-test and package verification.
- Upstream source to port from is under `reference/upstream/`. Cite `file:line` in comments where a line of Rust mirrors a specific upstream rule, especially tie-breaking, casts, and clipping constants.
- `unsafe` is forbidden workspace-wide.
- Secrets: a Census API key may be in `.env` as `CENSUS_API_KEY` (git-ignored; see `.env.example`). Use it for development checks only. Never print it, log it, commit it, or build it into the app or a fixture. The app must work with no key.
- Dependencies: keep them few. The plan lists the intended libraries. Anything else needs the owner's approval, so implement small algorithms (MD5, MT19937, Brent) in-house with test vectors.
- Before reporting a check as passed, show it could have failed: break the code or the expected value once and watch the test fail.
- Check status and recent commits first. Review each file in the proposed change and stage it by path. Preserve other contributors' work. Keep private data, credentials, local test material and build products out of source control. Never rewrite shared history to resolve a conflict.

## Writing

Documents and interface text are written for transportation planners: plain, active, specific, with the number and its source. No em dashes. Record each change to the plan in `docs/decisions.md` in two or three lines.
