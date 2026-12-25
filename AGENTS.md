# AGENTS.md

Rules for changing this repository. The architecture is `docs/design.md` and the tooling, branches and releases are `docs/development.md`; read them first, and read the code before changing it. This file holds only what neither shows.

## Commands

`mise.toml` is the source of commands; never spell out a cargo command line in a workflow, hook or document.

Before a push, run the quick checks of what you changed (`mise run fmt:check`, `mise run lint`, and the tests of the change with `mise run test -- <filter>`), and leave the full matrix to CI. On the maintainer's machine they must not get in the way of what the maintainer is doing, so run them at low priority, one at a time, and leave a long compile to CI. A build on a machine that hostspire is measuring shows up in its readings.

## Conventions

The full list is `docs/design.md#conventions`. The ones that go wrong silently:

- Library errors are typed with `thiserror`. No `unwrap`, `expect`, `panic`, `todo`, `dbg!` or printing outside tests; the lints deny them. Only the CLI's `output` module may print.
- Never add `allow` or `expect` attributes for the lints of `Cargo.toml`, the documentation lints included. Fix the cause. A repository test fails on them, except `unsafe` in `ffi.rs` files of `hostspire-platform`.
- Every public item has rustdoc, with `# Errors` and `# Panics` where they apply.
- Storage and documents hold UTC; local time appears only on screen. A metric, state, event or job has one name everywhere. Platform code has the same module names and signatures on both systems.
- Never record command lines, window titles, user names, home paths, network addresses or serial numbers, in data or in logs.

## Tests

Every test earns its place: it protects a behavior someone relies on, and it fails for a plausible mistake that no other test catches. Write no test for the language, a dependency, a constant, a getter or a derived trait, none that repeats the implementation, and no variation that reaches the same behavior with other values. Leave to the compiler, jactionlint and the hooks what they already catch. State in the test, in one line, the mistake it catches. A test that calls the system carries `#[cfg_attr(miri, ignore)]`; one that registers something on the machine is `#[ignore]`.

## Git

- Work branches target `dev`; only `dev` targets `main`. Merge by squash. The pull request title is a Conventional Commit and becomes the commit.
- The manifest holds the plain next version `0.Y.Z`, in `[workspace.package]` and in the internal dependencies of `[workspace.dependencies]`. Never write a development number: `dev.yml` derives `0.Y.Z-dev.N` and writes it only inside the jobs that build and publish. A pull request that changes more than documentation keeps the version higher than the one on `main`, so the first change after a release raises it. Versions are ZeroVer.
- Never push a tag to release, and never edit or delete a release tag. A release comes only from a merge into `dev` or `main`.

## Workflows and scripts

- Pin every action to a full commit SHA with its version in a comment. jactionlint enforces it, and fix its findings rather than ignoring them; a rule that stays off needs a written reason.
- Untrusted text (titles, branch names, commit messages) reaches a script only through `env:`, never inside `run:`. Give a job only the permissions it needs, with a comment for each write.
- Logic that a workflow needs lives in `.github/scripts` as bash code that shellcheck accepts, so that a test can run it.
- No step or job repeats work that another one already did; see the table in `docs/development.md`.

## README

`README.md` keeps exactly these sections in this order: `hostspire`, `How do I install it?`, `Why hostspire?`, `Development`, `Special thanks`, `License`. Detail goes to `docs/`, which the README links to and does not repeat.
