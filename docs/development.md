# Development

How to build, check and release hostspire. The architecture is in [design.md](design.md), the contribution rules in [AGENTS.md](../AGENTS.md).

## Tools

[mise](https://mise.jdx.dev) installs every tool at the version `mise.toml` pins, with the exact version and checksum of each in `mise.lock`. Run `mise install` once. `mise.toml` is the only place that spells out a command line: the git hooks, CI and this page call its tasks.

| Task | What it does |
|---|---|
| `mise run fmt`, `fmt:check` | Format the workspace, or check the format |
| `mise run lint` | Clippy over every package (`lint:rust`), then jactionlint and shellcheck (`lint:ci`) |
| `mise run test` | Every test on this system; extra arguments go to the harness, as in `mise run test -- --skip repository::` |
| `mise run test:compile` | Compile every test without running it (the cache refresh of `dev` uses it) |
| `mise run test:service` | The ignored service conformance suite of `hostspire-platform`: it registers a real per-user service on this machine |
| `mise run doc` | Build the documentation; a warning or a broken link fails |
| `mise run build` | The release build of every package |
| `mise run install:check` | `cargo install --locked` of hostspire from this checkout into `target/install-check` |
| `mise run deny` | Dependency advisories, licenses and sources (`deny.toml`; needs the network) |
| `mise run publish:check` | Package both crates in publishing order and verify them, without uploading |
| `mise run miri`, `asan` | The tests of `hostspire-platform` under Miri and AddressSanitizer, on the dated nightly |
| `mise run verify` | Format check, lint, tests, documentation and the release build |

The tasks that compile (`lint:rust`, `test`, `test:compile`, `test:service`, `build`, `install:check`) run through [Mr Boxington](https://github.com/jdx/mr-boxington), `mbx`, which caches compiled work. The command is the single `cargo` variable of `[vars]` in `mise.toml`; set it to `"cargo"` to run Cargo itself, which gives the same results. Nothing depends on `mbx` for correctness, and releases never use it.

The Rust series is `1.100`: `mise.toml`, `rust-toolchain.toml` and `rust-version` in `Cargo.toml` name it, and a test fails when they disagree. Moving to the next series means editing all three, then `mise lock --platform windows-x64,windows-arm64,linux-x64,linux-arm64,macos-x64,macos-arm64`. The nightly for Miri and AddressSanitizer is `NIGHTLY_TOOLCHAIN` in `mise.toml`, dated so that a broken nightly never breaks a build; nothing else uses it.

The maintainer's own machine is the exception: hostspire measures it while it is used, so nothing is compiled, linted with Clippy or tested there, and the CI run of a pushed branch takes the place of `mise run verify`.

hk 2.16 and `mbx` are not published for Intel macOS, so the git hooks and the cache need an Apple silicon, Linux or Windows machine.

On Windows, paths over 260 characters fail inside a deep checkout. Point `CARGO_TARGET_DIR` at a short folder such as `C:\t\hostspire`.

### Git hooks

`mise run hooks:install` installs them with hk. A commit runs formatting and Clippy on staged Rust files, jactionlint on staged workflows and shellcheck on staged scripts, and checks the message for Conventional Commits. Tests, documentation and builds belong to CI and `mise run verify`. `mise run hooks:validate` checks `hk.pkl`.

### Conventions that tools enforce

- The workspace lints in `Cargo.toml` deny unsafe code, undocumented items, errors and panics, `unwrap`, `expect`, `panic`, `todo`, `dbg` and printing. Tests may use them (`clippy.toml`). Only the CLI's `output` module may print, and only `ffi.rs` files of `hostspire-platform` may allow `unsafe`. Never silence a lint with an attribute anywhere else: a test fails.
- A package inherits the workspace lints with `[lints] workspace = true`. `hostspire-platform` restates them, because its `ffi.rs` files opt in to unsafe code, and must restate every workspace lint at the same level, `unsafe_code` at `deny`.
- A test that calls the system carries `#[cfg_attr(miri, ignore)]`, so Miri runs everything that can be separated from the system. A test that registers something on the machine, such as the service conformance suite in `crates/hostspire-platform/tests/service.rs`, is `#[ignore]`, and `mise run test:service` runs it.
- Every test earns its place (design, "Quality gates"). The repository checks in `apps/hostspire/tests/repository.rs` cover only what no other tool does.

## Branches and versions

Work branches target `dev` by pull request, merged by squash with a Conventional Commits title. Only `dev` may open a pull request into `main`. Both branches require the `pull-request` and `validation` checks, with the branch up to date, so the squash commit has exactly the tree that was tested.

The version is ZeroVer. The manifest always holds the plain next version `0.Y.Z`, in `[workspace.package]` and in the internal dependencies of `[workspace.dependencies]`, which `mise run test` checks. There is no bump tool: edit both. Nobody writes a development number.

- **Into `dev`:** the version must be higher than the one on `main`, which is the latest release. The `pull-request` check fails otherwise, in the pull request's own checks and not after the merge. A pull request that changes only documentation (`docs/` and `AGENTS.md`) is exempt, because it releases nothing; so the first change to anything else after a release raises the version.
- **Into `main`:** the release pull request from `dev` carries a version higher than the one on `main`.
- **On `dev`:** every push that releases gets the version `0.Y.Z-dev.N`, where `N` is the number of first-parent commits of the pushed commit. It always rises, a rerun gives the same value, and nobody maintains it. The workflow writes it into `Cargo.toml` and `Cargo.lock` (`version.sh apply`) only inside the jobs that build and publish; the commit itself keeps the plain version, so the tag `hostspire-0.Y.Z-dev.N` points at a tree that says `0.Y.Z`.

Cargo takes the newest stable version by default and never a pre-release, so `cargo binstall hostspire` follows `main` and `cargo binstall hostspire --version ">=0.2.0-dev, <0.2.0"` takes the newest development version of `0.2.0`. Numeric identifiers compare as numbers, so `dev.10` follows `dev.9`, and `0.2.0-dev.N` sorts below `0.2.0`.

## What each event runs

Nothing runs twice for the same content. `validated.sh` finds proof that a Git tree passed: a run of this repository's own validation whose `validation` job recorded it, on the commit, its parent or the head of the pull request it merged. No proof, or none that can be read, means validating.

| Event | Jobs that run | Notes |
|---|---|---|
| Pull request into `dev`, code changed | `pull-request`, `changes`, `check`, `build` on Windows, Linux and macOS, `validation`; `miri` and `asan` on the three systems when anything outside `apps/` and documentation changed | A newer commit cancels the older run of the same pull request. Each `build` restores and saves the build cache of the pull request, and uploads its release binary as a test build for 3 days; nothing from a pull request is published |
| Pull request into `dev`, documentation only (`docs/`, `AGENTS.md`) | `pull-request`, `changes`, `validation` | The required checks still report, and the version rule does not apply |
| Pull request edited (title, description, base) | `pull-request` | It is a workflow of its own, so it never cancels, reruns or hides the builds: for a required check GitHub reads only the newest run of a workflow |
| Pull request from `dev` into `main` | `pull-request`, `changes`, `validation` | `dev` already validated this tree. With no proof, everything runs |
| Push to `dev`: squash of a pull request that was up to date | `lookup`, `plan`, `package` for six targets, `attest`, `release`, `binstall`; `crates` when `CRATES_PUBLISH_ENABLED` is true; `cache` on three systems when `Cargo.lock`, a `Cargo.toml`, `mise.toml` or `mise.lock` changed | The pre-release `0.Y.Z-dev.N` |
| Push to `dev`: no proof for the tree | the same, after `validation` | |
| Push to `dev`: main merged back, or documentation only | `lookup` | No release, no validation and no cache refresh |
| Push to `main`: the release | `lookup`, `plan`, `package` for six targets, `attest`, `release`, `binstall`, `crates` when enabled | `validation` too, when no proof exists |
| Push to `main`, and every Monday | `plan`, and `apply` when the settings differ | It waits for the owner's approval before it changes a setting |
| Push to `dev` or `main` | `reconcile` | It is a workflow of its own, so a failed release does not block it, nor the other way around |

A tag never starts a release, and release tags cannot be updated or deleted. The only way to release is a merge into `dev` or `main`.

For an ordinary change that touches `apps/` only, the pull request runs 7 jobs (13 when it touches the platform package, 3 when it changes documentation only), and each release adds 3 on the release pull request. Merging into `dev` runs 12 jobs, 13 with crates publishing on, and 3 more `cache` jobs when the dependencies changed; the release on `main` runs 12, 13 with crates publishing on, and the push back into `dev` runs 2. `plan` of the settings adds one.

### Jobs

- `pull-request` (Linux, once): the title, the branches and the version, with the [`check-pull-request`](https://github.com/davidbasilefilho/worker-app/blob/main/docs/check-pull-request.md) action of Worker App. `branch-model.sh` and `version.sh plain` add the two rules that the action does not have: `dev` takes only work branches and no other branch takes pull requests, and the version is ZeroVer.
- `check` (Linux, once): format, jactionlint and shellcheck, hk, `cargo deny`, rustdoc, and the dry-run packaging of both crates, which builds them from the files crates.io would receive.
- `build` (each system): Clippy for that system's own modules, `mise run test` (the repository checks run on Linux only), the service conformance suite from the same compilation, then the install from source that `cargo install --locked` performs. On Windows those two run side by side, because the suite mostly waits there. That release build is the binary a pull request uploads; nothing is built twice.
- `miri` and `asan` (each system): `hostspire-platform` only. AddressSanitizer on Windows needs the runtime that Visual Studio ships and reports without failing the run.
- Every check of `check` and `build` runs even when an earlier one failed, and no matrix leg cancels another, so one run reports everything that is wrong, with each system's own compiler errors.
- `cache` (`dev` only, each system): refreshes the build cache that pull requests read. See "Build cache".
- `package` (release only): an archive for each of Windows x64 and arm64, Linux x64 and arm64, and macOS x64 and arm64. Cross-architecture archives are built only here, from a clean checkout with no build cache. On `dev`, the job first sets the development version.
- `binstall` (release only): `cargo binstall` installs the release that was just created, for each target.

## Releases

A push to protected `main` or `dev` releases, in this order, so that the archives exist before anything points at them:

1. `plan` reads the version and the existing tags. `main` releases the plain version of the manifest, which must be higher than every stable release. `dev` derives `0.Y.Z-dev.N` from the history (it checks out all of it), which must be higher than every release, so a `dev` whose manifest is not above `main`'s fails here as a safety net for what the pull request check missed.
2. `package` builds `hostspire-<target>-<version>.tar.gz` (`.zip` on Windows) and its `.sha256`. The archive holds one folder, `hostspire-<target>-<version>`, with the executables, `LICENSE` and `README.md`.
3. `attest` signs build provenance for every archive.
4. `release` creates the tag `hostspire-<version>`, one tag for both packages, and the GitHub release with generated notes. A `dev` release is a pre-release and never the latest.
5. `binstall` runs `cargo-binstall` from the version `mise.lock` pins, with `--manifest-path apps/hostspire`, an exact `--version`, one `--targets` value at a time, and compiling and the third-party quick-install archives disabled. It reads the manifest of the checkout instead of crates.io, so it needs no published crate and does not wait for `CRATES_PUBLISH_ENABLED`; a missing, misnamed or mislaid archive fails it.
6. `crates` publishes `hostspire-platform`, then `hostspire`, to crates.io through trusted publishing, only when the repository variable `CRATES_PUBLISH_ENABLED` is `true`. On `dev` it first sets the development version in its own checkout.

Rerunning after a partial failure completes only what is missing. An existing tag on the same commit, a release asset or a published crate version is accepted after checking that it matches; a mismatch fails, because a published version is never replaced. A crate version published by hand from the same commit is accepted (see "Publishing to crates.io").

### Metadata for cargo binstall

`apps/hostspire/Cargo.toml` carries `[package.metadata.binstall]`, which matches the archives above and the tag scheme: `pkg-url`, `bin-dir` and `pkg-fmt`, with one `cfg(windows)` override for the `zip` format. The keys are those of cargo-binstall's [SUPPORT.md](https://github.com/cargo-bins/cargo-binstall/blob/main/SUPPORT.md); change the manifest and the archive layout of `package.sh` together, and `binstall` fails when they disagree.

### Reconcile

After a release, `reconcile.yml` puts `main` back into `dev` with the [`squash-reconcile`](https://github.com/davidbasilefilho/worker-app/blob/main/docs/squash-reconcile.md) action of Worker App, so the next release never conflicts. The merge changes no file, and the push is never forced. If `main` holds something `dev` never had, the run fails and changes nothing; bring it into `dev` with a pull request.

After a push to `dev` it does the same if `main` is still missing there. It then updates the open pull requests that hold work already squashed, and comments on one that has a real conflict.

The push needs a credential that the `dev` ruleset lets bypass its pull request rule: a token of the GitHub App `davidbasilefilho-squash-reconcile`, which expires after an hour. Only the `reconcile` environment, which only `main` and `dev` may use, holds the App's key.

## One-time repository setup

The owner runs this once, before the [settings](#settings) that the repository applies by itself. The JSON files are in `.github/rulesets`.

```sh
repo=davidbasilefilho/hostspire

# Actions: a read-only token by default, only the actions in use, every action pinned to a commit.
gh api --method PUT repos/$repo/actions/permissions/workflow --input .github/rulesets/workflow-token.json
gh api --method PUT repos/$repo/actions/permissions --input .github/rulesets/actions-permissions.json
gh api --method PUT repos/$repo/actions/permissions/selected-actions --input .github/rulesets/actions-allowed.json

# Environments, each limited to the branches that may use it.
for pair in crates-stable:main crates-dev:dev reconcile:main reconcile:dev; do
  env=${pair%%:*}; branch=${pair##*:}
  gh api --method PUT repos/$repo/environments/$env --input .github/rulesets/environment.json
  gh api --method POST repos/$repo/environments/$env/deployment-branch-policies -f name=$branch -f type=branch
done

# Optional: immutable releases make a published release's assets and tag permanent.
gh api --method PUT repos/$repo/immutable-releases
```

The allowed actions are `jdx/mise-action`, `jdx/mr-boxington-action`, `rust-lang/crates-io-auth-action`, `davidbasilefilho/worker-app/apply-settings`, `davidbasilefilho/worker-app/check-pull-request`, `davidbasilefilho/worker-app/squash-reconcile` and `oven-sh/setup-bun`, which the two before it use, besides GitHub's own; every workflow pins each of them to a commit.

### Settings

The merge settings and the rulesets are in `.github/settings.json`: squash merges only, the title of the pull request becomes the commit, merged branches are deleted, and release tags cannot be updated or deleted. After a push to `main`, and once a week, `settings.yml` compares the file with GitHub through the [`apply-settings`](https://github.com/davidbasilefilho/worker-app/blob/main/docs/apply-settings.md) action of Worker App and shows each difference in the summary of the run. Nothing changes until the owner approves the run in the `settings` environment. Change the file, not the settings on GitHub.

The `dev` ruleset has no linear history rule, because reconcile pushes a merge commit. The rulesets forbid deleting `dev` and `main`, so deleting merged branches never touches them. A ruleset can only require checks that have run before, and the list stays `pull-request` and `validation`.

The action uses a GitHub App of its own, with write access to administration. Its `SETTINGS_APP_CLIENT_ID` and `SETTINGS_APP_PRIVATE_KEY` are secrets of the `settings` environment, which only `main` may use and which waits for the owner's approval.

### The reconcile App

The App has write access to contents, pull requests and workflows, and is installed on this repository. Its `APP_CLIENT_ID` and `APP_PRIVATE_KEY` are secrets of the `reconcile` environment, and `dev.json` names it as a bypass actor. The [setup guide](https://github.com/davidbasilefilho/worker-app/blob/main/docs/setup.md) has every step, and how to replace the key.

### Publishing to crates.io

crates.io accepts trusted publishing only for a crate that already exists, and it forbids publishing a crate only to reserve its name. So the first real release is published by hand, and every later one by the pipeline:

1. **Release without publishing.** Leave `CRATES_PUBLISH_ENABLED` unset. Merge the first release pull request into `main`. The pipeline creates the tag `hostspire-0.Y.Z` and the GitHub release with the archives, and `binstall` proves that they install; `crates` is skipped.
2. **Publish by hand, from that tag.** Use the tag of a stable release, not of a development one: a development tag holds the plain version, and the pipeline derives its development number. Create a temporary API token for your account on crates.io, with the scope to publish new crates and a short expiry, then:

   ```sh
   git fetch --tags
   git checkout hostspire-0.Y.Z
   export CARGO_REGISTRY_TOKEN=<the temporary token>
   cargo publish --locked --no-verify --package hostspire-platform
   cargo publish --locked --no-verify --package hostspire
   ```

   `hostspire-platform` goes first, because `hostspire` depends on it; if crates.io does not list it yet when the second command starts, wait a minute and run that command again. Run both from a clean checkout of the tag, so that each crate records exactly that commit. `--no-verify` is what the pipeline does too: `check` already built both crates from their packaged files. Then revoke the token and clear it from your shell.
3. **Set up trusted publishing.** For **each** crate, open its settings on crates.io, "Trusted Publishing", and add two GitHub configurations, with owner `davidbasilefilho` and repository `hostspire`:
   - workflow `stable.yml`, environment `crates-stable`
   - workflow `dev.yml`, environment `crates-dev`
4. **Turn publishing on,** once the owner has approved it: `gh variable set CRATES_PUBLISH_ENABLED --body true --repo davidbasilefilho/hostspire`.
5. Rerun the `Stable` run of that release (Actions, "Re-run all jobs"), or just release the next version. The `crates` job finds both versions on crates.io and accepts them: either the registry's checksum is that of the crate this commit packages, or the crate says in its `.cargo_vcs_info.json` that it was packaged from this commit, which covers a different cargo or line endings on your machine. A version published from any other commit fails the job, because a published version is never replaced.

While the variable is unset or not `true`, the `crates` job is skipped and releases still produce the archives and the `binstall` check.

## Build cache

Pull requests build with [Mr Boxington](https://github.com/jdx/mr-boxington) and its action, `jdx/mr-boxington-action`, which restores the compiled dependencies of the nearest earlier build and saves them in the GitHub Actions cache. The `build` jobs use the GitHub backend, and the action runs after the compiler is installed, because its key follows the compiler on `PATH`. The `mbx` it uses is the one mise pins.

- A pull request from this repository saves its own entry, in the scope of that pull request (`save-on-pull-request`). Forks never save.
- The default branch, `main`, saves after a push. `dev` is protected and not the default branch, so the `cache` job of `dev.yml` saves for it (`save-on-protected-branch`), only after a push that changed `Cargo.lock`, a `Cargo.toml`, `mise.toml` or `mise.lock`, or when the changed files cannot be read. It compiles what `build` compiles (`lint:rust`, `test:compile`, `install:check`) and nothing else: no validation, no release.
- The key of the entry includes the `RUST*` and `CARGO_*` variables of the job. `validation.yml` and the `cache` job set the same ones (`CARGO_TERM_COLOR`, `RUST_BACKTRACE`); change one and you change the other, or the entry of `dev` is never read.
- Release builds (`package`, `crates`, `binstall`) use neither the action nor `mbx`, so a poisoned cache can never reach a published binary. The jobs of `check`, `miri` and `asan` use no cache either: the first compiles little, and the other two build with a dated nightly and sanitizer flags that the key does not describe.
- A change of the version in the root `Cargo.toml` changes the digest the key is built from, so the first pull request after a release starts a new entry.
