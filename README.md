# hostspire

hostspire is a watchtower for your own computers. It runs quietly in the background and records what is in the machine, how it performs while you play, build and work, and whether it is stable.

It knows what you were doing when something happened: the game that was running, the build that took twice as long, the driver that changed the day before the crashes began. Your data stays on your machine, and several machines can share one private Git repository without ever conflicting.

It runs on Windows, Linux and macOS.

## How do I install it?

There is no published release yet. Until the first one, build it from a checkout with a current Rust toolchain:

```sh
cargo install --path apps/hostspire
```

Once released, [cargo-binstall](https://github.com/cargo-bins/cargo-binstall) is the recommended way. It downloads the ready-made binary for your system in seconds:

```sh
cargo binstall hostspire
```

Without it, Cargo compiles hostspire from source, which needs a current Rust toolchain:

```sh
cargo install hostspire --locked
```

Then install the service for your user, which needs no administrator rights, and check which sources your machine offers:

```sh
hostspire service install
hostspire doctor
```

Development versions are pre-releases, which Cargo never picks on its own. Ask for the newest one of an upcoming version with a range:

```sh
cargo binstall hostspire --version ">=0.2.0-dev, <0.2.0"
```

## Why hostspire?

- **Performance with context.** Games, builds and applications become sessions with their own averages, peaks and duration, so you compare real work and not isolated numbers.
- **Before and after.** Changes to the BIOS, drivers, hardware and system are noticed on their own, and `hostspire mark` adds yours. `hostspire report` compares any two periods.
- **Stability you can look up.** Crashes, hangs, hardware errors, graphics resets and unexpected shutdowns are collected in one timeline and tied to what was running.
- **Many machines, no conflicts.** Each machine writes only to its own folder of a Git repository you own ([design](docs/design.md#synchronisation)).
- **Private by default.** It never records command lines, window titles, user names, home paths or network addresses.
- **Honest readings.** What a machine cannot provide is shown as unavailable with the reason, never as zero.
- **Unprivileged.** No administrator rights, no kernel driver and no setting of your hardware is ever changed.

## Development

The contributing rules are in [AGENTS.md](AGENTS.md). The tooling, the branch model and releases are in [docs/development.md](docs/development.md), and the architecture is in [docs/design.md](docs/design.md).

```sh
mise install        # the pinned Rust series, hk and the other tools
mise run verify     # format check, lint, tests and documentation
```

`mise.toml` is the source of commands. Commits follow Conventional Commits.

## Special thanks

- [HolyAgent](https://github.com/davidbasilefilho/holyagent), whose telemetry sync and release pipeline shaped this project's.
- [sysinfo](https://github.com/GuillaumeGomez/sysinfo), [Tokio](https://tokio.rs), [rusqlite](https://github.com/rusqlite/rusqlite) and [SQLite](https://sqlite.org), the software hostspire is built on.
- [mise](https://mise.jdx.dev), [hk](https://hk.jdx.dev) and [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), which keep development and installation simple.

## License

hostspire is licensed under the Apache License 2.0. See [LICENSE](LICENSE).
