# hostspire

hostspire is a watchtower for your own computers. It runs quietly in the background and records what is in the machine, how it performs while you play, build and work, and whether it is stable.

It knows what you were doing when something happened: the game that was running, the build that took twice as long, the driver that changed the day before the crashes began. Your data stays on your machine, and several machines can share one private Git repository without ever conflicting.

It runs on Windows, Linux and macOS.

## How do I install it?

Install it with [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), which downloads the ready-made binary for Windows, Linux or macOS:

```sh
cargo binstall hostspire
```

<details>
<summary>Install cargo-binstall first</summary>

These are its [official installers](https://github.com/cargo-bins/cargo-binstall#installation).

Windows, in PowerShell:

```powershell
Set-ExecutionPolicy Unrestricted -Scope Process; iex (iwr -UseBasicParsing "https://raw.githubusercontent.com/cargo-bins/cargo-binstall/main/install-from-binstall-release.ps1").Content
```

Linux and macOS:

```sh
curl -L --proto '=https' --tlsv1.2 -sSf https://raw.githubusercontent.com/cargo-bins/cargo-binstall/main/install-from-binstall-release.sh | bash
```

With [mise](https://mise.jdx.dev) or Homebrew: `mise use -g cargo-binstall` or `brew install cargo-binstall`.

</details>

Then run the setup, the first step after the installation, and check which sources your machine offers:

```sh
hostspire setup
hostspire doctor
```

`setup` asks when to record (from every login is recommended and needs no administrator rights), whether new versions install themselves, and whether your machines share their data through a private Git repository. It changes nothing until you confirm, and with flags or `--yes` the same setup runs without a person ([the flags](docs/usage.md#set-up)). The shorter commands stay: `hostspire service install` alone does the first part.

To update, run the first command again. The service notices the new version and restarts on its own once no game or build is running. If you answered yes to automatic updates, or run `hostspire service install --auto-update`, it also looks for new versions every day and installs them while no game or build is running.

<details>
<summary>Other ways to install</summary>

**From source.** Cargo compiles it, which needs a current Rust toolchain and a C compiler:

```sh
cargo install hostspire --locked
```

**Development versions.** They are pre-releases, which Cargo never picks on its own. Ask for the newest one of an upcoming version with a range:

```sh
cargo binstall hostspire --version ">=0.2.0-dev, <0.2.0"
```

</details>

> [!NOTE]
> There is no published release yet. Until the first one, these commands find nothing.

[Using hostspire](docs/usage.md) shows how to follow a game, compare two periods and change what is recorded. The other pages are in [docs](docs/README.md).

## Why hostspire?

- **Performance with context.** Games, builds and applications become sessions with their own averages, peaks and duration, so you compare real work and not isolated numbers.
- **Before and after.** Changes to the BIOS, drivers, hardware and system are noticed on their own, and `hostspire mark` adds yours. `hostspire report` compares any two periods.
- **Stability you can look up.** Crashes, hangs, hardware errors, graphics resets and unexpected shutdowns are collected in one timeline and tied to what was running.
- **Many machines, no conflicts.** Each machine has its own branch in a Git repository you own, and downloads another machine's data only when you ask ([sharing](docs/sync.md)).
- **Private by default.** It never records command lines, window titles, user names, home paths or network addresses ([the data](docs/data.md)).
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
