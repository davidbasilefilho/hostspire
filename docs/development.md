# Development

How to build, check and release hostspire. The architecture is in [design.md](design.md), the contribution rules in [AGENTS.md](../AGENTS.md).

## Tools

[mise](https://mise.jdx.dev) installs every tool at the version `mise.toml` pins, with the exact version and checksum of each in `mise.lock`. Run `mise install` once. `mise.toml` is the only place that spells out a command line: the git hooks, CI and this page call its tasks.

| Task | What it does |
|---|---|
| `mise run fmt`, `fmt:check` | Format the workspace, or check the format |
| `mise run lint` | Clippy over every package (`lint:rust`), then jactionlint and shellcheck (`lint:ci`) |
| `mise run test` | Every test on this system; extra arguments go to the harness, as in `mise run test -- --skip repository::` |
| `mise run test:service` | The ignored service conformance suite of `hostspire-platform`: it registers a real per-user service on this machine |
| `mise run doc` | Build the documentation; a warning or a broken link fails |
| `mise run build` | The release build of every package |
| `mise run install:check` | `cargo install --locked` of hostspire from this checkout into `target/install-check` |
| `mise run deny` | Dependency advisories, licenses and sources (`deny.toml`; needs the network) |
| `mise run publish:check` | Package both crates in publishing order and verify them, without uploading |
| `mise run miri`, `asan` | The tests of `hostspire-platform` under Miri and AddressSanitizer, on the dated nightly |
| `mise run verify` | Format check, lint, tests, documentation and the release build |

The Rust series is `1.100`: `mise.toml`, `rust-toolchain.toml` and `rust-version` in `Cargo.toml` name it, and a test fails when they disagree. Moving to the next series means editing all three, then `mise lock --platform windows-x64,windows-arm64,linux-x64,linux-arm64,macos-x64,macos-arm64`. The nightly for Miri and AddressSanitizer is `NIGHTLY_TOOLCHAIN` in `mise.toml`, dated so that a broken nightly never breaks a build; nothing else uses it.

hk 2.16 is not published for Intel macOS, so the git hooks need an Apple silicon, Linux or Windows machine.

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

The version is ZeroVer, `0.Y.Z`, in `[workspace.package]` and in the internal dependencies of `[workspace.dependencies]`, which `mise run test` checks. There is no bump tool: edit both.

- On `dev`: `0.Y.Z-dev.N`, with `N` counting up from 1. A pull request that changes code raises it, because a published version is never replaced and the push to `dev` releases it. Documentation-only changes need no new version and release nothing.
- Into `main`: `0.Y.Z`, higher than the version on `main`.

Cargo takes the newest stable version by default and never a pre-release, so `cargo binstall hostspire` follows `main` and `cargo binstall hostspire --version ">=0.2.0-dev, <0.2.0"` takes the newest development version of `0.2.0`. Numeric identifiers compare as numbers, so `dev.10` follows `dev.9`.

## What each event runs

Nothing runs twice for the same content. `validated.sh` finds proof that a Git tree passed: a run of this repository's own validation whose `validation` job recorded it, on the commit, its parent or the head of the pull request it merged. No proof, or none that can be read, means validating.

| Event | Jobs that run | Notes |
|---|---|---|
| Pull request into `dev`, code changed | `pull-request`, `changes`, `check`, `build` on Windows, Linux and macOS, `validation`; `miri` and `asan` on the three systems when anything outside `apps/` and documentation changed | A newer commit cancels the older run of the same pull request. Each `build` uploads its release binary as a test build for 3 days; nothing from a pull request is published |
| Pull request into `dev`, documentation only (`docs/`, `AGENTS.md`) | `pull-request`, `changes`, `validation` | The required checks still report |
| Pull request edited (title, description, base) | `pull-request` | It never cancels or reruns builds. The skipped gate is named `validation (not run on an edit)`, so it cannot stand in for the build result |
| Pull request from `dev` into `main` | `pull-request`, `changes`, `validation` | `dev` already validated this tree. With no proof, everything runs |
| Push to `dev`: squash of a pull request that was up to date | `lookup`, `plan`, `package` for six targets, `attest`, `release`; `crates` and `binstall` when `CRATES_PUBLISH_ENABLED` is true | The pre-release `0.Y.Z-dev.N` |
| Push to `dev`: no proof for the tree | the same, after `validation` | |
| Push to `dev`: main merged back, or documentation only | `lookup` | No release and no validation |
| Push to `main`: the release | `lookup`, `plan`, `package` for six targets, `attest`, `release`, `crates`, `binstall`, `reconcile` | `validation` too, when no proof exists. `reconcile` depends only on the push |

A tag never starts a release, and release tags cannot be updated or deleted. The only way to release is a merge into `dev` or `main`.

For an ordinary change that touches `apps/` only and has crates publishing on, the pull request runs 7 jobs (13 when it touches the platform package), merging it into `dev` runs 12, and each release adds 3 on the release pull request, 14 on `main` and 1 for the push back into `dev`.

### Jobs

- `check` (Linux, once): format, jactionlint and shellcheck, hk, `cargo deny`, rustdoc, and the dry-run packaging of both crates, which builds them from the files crates.io would receive.
- `build` (each system): Clippy for that system's own modules, `mise run test` (the repository checks run on Linux only), the service conformance suite from the same compilation, then the install from source that `cargo install --locked` performs. That release build is the binary a pull request uploads; nothing is built twice.
- `miri` and `asan` (each system): `hostspire-platform` only. AddressSanitizer on Windows needs the runtime that Visual Studio ships and reports without failing the run.
- `package` (release only): an archive for each of Windows x64 and arm64, Linux x64 and arm64, and macOS x64 and arm64. Cross-architecture archives are built only here, from a clean checkout with no compiler cache.

## Releases

A push to protected `main` or `dev` releases, in this order, so that `cargo binstall` finds binaries as soon as a version appears:

1. `plan` reads the version and the existing tags. `main` must carry a stable version higher than every stable release, `dev` a `0.Y.Z-dev.N` higher than every release. A stable version on `dev` releases nothing.
2. `package` builds `hostspire-<target>-<version>.tar.gz` (`.zip` on Windows) and its `.sha256`. The archive holds one folder, `hostspire-<target>-<version>`, with the executables, `LICENSE` and `README.md`.
3. `attest` signs build provenance for every archive.
4. `release` creates the tag `hostspire-<version>`, one tag for both packages, and the GitHub release with generated notes. A `dev` release is a pre-release and never the latest.
5. `crates` publishes `hostspire-platform`, then `hostspire`, to crates.io through trusted publishing, only when the repository variable `CRATES_PUBLISH_ENABLED` is `true`.
6. `binstall` checks that `cargo binstall` resolves the new version to the release archive of each target with source compilation disabled, so a missing or misnamed archive fails. It runs only after `crates`.

Rerunning after a partial failure completes only what is missing. An existing tag on the same commit, a release asset or a published crate version is accepted after checking that it matches; a mismatch fails, because a published version is never replaced.

### Metadata for cargo binstall

`apps/hostspire/Cargo.toml` carries this, which matches the archives above and the tag scheme:

```toml
[package.metadata.binstall]
pkg-url = "{ repo }/releases/download/hostspire-{ version }/{ name }-{ target }-{ version }{ archive-suffix }"
bin-dir = "{ name }-{ target }-{ version }/{ bin }{ binary-ext }"
pkg-fmt = "tgz"

[package.metadata.binstall.overrides.x86_64-pc-windows-msvc]
pkg-fmt = "zip"

[package.metadata.binstall.overrides.aarch64-pc-windows-msvc]
pkg-fmt = "zip"
```

### Reconcile

After a release, the `reconcile` job merges `main` into `dev` with a plain merge and a plain push, never a force push, so the next release never conflicts. It does nothing when `dev` already holds the commit, and it retries when `dev` moved. On a real conflict it leaves `dev` unchanged, opens an issue (or comments on the open one) and fails; resolve it in a pull request into `dev` that merges `main`, and merge that pull request without squashing.

The push needs a credential that the `dev` ruleset lets bypass its pull request rule, and only the `reconcile` environment, which only `main` may use, holds it: a deploy key with write access.

## One-time repository setup

Nothing here is applied by the repository; the owner runs it, once. The JSON files are in `.github/rulesets` and name `davidbasilefilho/hostspire`.

```sh
repo=davidbasilefilho/hostspire

# Settings: squash merges only, the pull request title becomes the commit, merged branches are deleted.
gh api --method PATCH repos/$repo --input .github/rulesets/repository.json

# Rulesets. Release tags cannot be updated or deleted; the tag is created by the release job.
gh api --method POST repos/$repo/rulesets --input .github/rulesets/main.json
gh api --method POST repos/$repo/rulesets --input .github/rulesets/dev.json
gh api --method POST repos/$repo/rulesets --input .github/rulesets/release-tags.json

# Actions: a read-only token by default, only the actions in use, every action pinned to a commit.
gh api --method PUT repos/$repo/actions/permissions/workflow --input .github/rulesets/workflow-token.json
gh api --method PUT repos/$repo/actions/permissions --input .github/rulesets/actions-permissions.json
gh api --method PUT repos/$repo/actions/permissions/selected-actions --input .github/rulesets/actions-allowed.json

# Environments, each limited to the branch that may use it.
for pair in crates-stable:main crates-dev:dev reconcile:main; do
  env=${pair%%:*}; branch=${pair##*:}
  gh api --method PUT repos/$repo/environments/$env --input .github/rulesets/environment.json
  gh api --method POST repos/$repo/environments/$env/deployment-branch-policies -f name=$branch -f type=branch
done

# Optional: immutable releases make a published release's assets and tag permanent.
gh api --method PUT repos/$repo/immutable-releases
```

The `dev` ruleset has no linear history rule, because reconcile pushes a merge commit. The rulesets forbid deleting `dev` and `main`, so deleting merged branches never touches them. To change a ruleset later, `PUT repos/$repo/rulesets/<id>` with the edited file, and the list of required checks stays `pull-request` and `validation`.

### The reconcile deploy key

```sh
ssh-keygen -t ed25519 -N "" -C hostspire-reconcile -f reconcile_key
gh repo deploy-key add reconcile_key.pub --title hostspire-reconcile --allow-write
gh secret set RECONCILE_DEPLOY_KEY --env reconcile < reconcile_key
rm reconcile_key reconcile_key.pub
```

The key is the one static credential in the pipeline, which jactionlint's `checkout-static-credentials` rule allows by name in `.github/jactionlint.yaml`. A GitHub App token, which expires, can replace it if the owner prefers to create an app.

### Publishing to crates.io

Trusted publishing replaces long-lived tokens: the `crates` job asks crates.io for a token that lasts 30 minutes, with the OIDC identity of the workflow. crates.io only accepts that for a crate that already exists, so each crate needs one manual step first.

1. Reserve each name by hand with an API token of your account, from an empty crate outside this repository: `cargo new --lib hostspire-platform`, add `description` and `license = "Apache-2.0"` to its manifest, `cargo publish`, then the same for `hostspire`. Use version `0.0.0`, so that the first real release does not collide with it: the pipeline fails when a published version differs from what it would publish.
2. For **each** crate, open its settings on crates.io, "Trusted Publishing", and add two GitHub configurations, with owner `davidbasilefilho` and repository `hostspire`:
   - workflow `stable.yml`, environment `crates-stable`
   - workflow `dev.yml`, environment `crates-dev`
3. Revoke the API token.
4. Set the variable that turns publishing on, once the owner has approved the first publication: `gh variable set CRATES_PUBLISH_ENABLED --body true --repo davidbasilefilho/hostspire`. While it is unset or not `true`, the `crates` and `binstall` jobs are skipped and releases still produce the archives.

The first published version of a new crate cannot come from the pipeline, which is why step 1 exists. Every later version does.

## Compiler cache

The compiler cache for CI is pending: no workflow restores or saves one yet, and release builds will never do either, so that a poisoned cache cannot reach a published binary.
