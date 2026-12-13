# Using hostspire

## Install and check

```sh
cargo binstall hostspire
hostspire service install
hostspire doctor
```

`service install` registers the service for your user and starts it. It starts again at every login, needs no administrator rights and refuses to run as root. `doctor` lists every source of readings on your machine, and why the others do not work.

To try it without installing anything, `hostspire watch` prints live readings, and `hostspire run` records in the terminal until you press Ctrl+C.

`hostspire status` shows whether the service runs, what each of its jobs does, and the next step when something needs you.

## Follow a game, a build or a program

A program counts once you really use it: a minute in the foreground, or enough work for the processor or the graphics card. Games come from your Steam and Epic libraries, builds from their compiler or package manager, and everything else is an application.

```sh
hostspire sessions                           # the last 7 days
hostspire sessions --app "Example Game"      # every session of one program
hostspire sessions --app "Example Game" --metric gpu.temp
```

With `--app` you see the total time, the number of sessions and how the main readings changed between the first and the latest one. A `-` means that the reading could not be taken then. It is never zero.

## Before and after a change

Changes to the BIOS, the drivers, the system and the hardware are noticed on their own. Mark the ones that only you know about:

```sh
hostspire mark "Curve Optimizer -5"
hostspire report --around 2026-03-01T20:00 --window 3d
hostspire report --first 2026-02-01..2026-02-08 --second 2026-03-01..2026-03-08
```

Without options, `report` compares the last 7 days with the 7 before. Add `--app` to compare one program only, which is fairer than comparing everything you did.

## Stability

```sh
hostspire events --since 30d
```

The list holds crashes and hangs of programs, system crashes, hardware errors, graphics resets, disk errors, memory exhaustion and shutdowns that were not clean, beside the changes and marks of the same days. The first reading goes 7 days back.

## Times and output

- `--since` and `--until` take a date (`2026-03-01`), a date and time (`2026-03-01T20:00`) or how long ago (`90m`, `12h`, `7d`, `2w`).
- Every command but `run` takes `--json`, and `export` only in its JSON format, with the same outer fields: `hostspire`, `schema`, `command`, `generated_at`, `data` and `notes`. Times in it are UTC.
- Results go to standard output, everything else to standard error. Colours are left out of a pipe and with `NO_COLOR`.

| Exit code | Meaning |
|---|---|
| 0 | Done |
| 1 | Something failed, the database was busy for too long, or what you named was not found |
| 2 | The command line is wrong |
| 3 | The configuration cannot be used |
| 4 | Another instance is already recording |
| 5 | The database cannot be used |

## Configuration

`hostspire config show` prints every key with its meaning and its value, and `hostspire config path` where to save the file. Remove a key to get its default. The service reads the file when it starts, so restart it after a change with `hostspire service restart`.

The last part of the file holds rules, for a program that should never be recorded or that is seen as several:

```toml
[[rules]]
executables = ["example-launcher"]
action = "exclude"

[[rules]]
executables = ["editor", "editor-helper"]
action = "program"
name = "Example Editor"
category = "app"
```

## Updates

The service runs its own copy, so you can update at any time:

```sh
cargo binstall hostspire
```

It notices the new version, waits until no game or build runs, and restarts. If the new version does not work in its first two starts, the service returns to the one before and skips that version. `hostspire status` tells you about new versions. With `hostspire service install --auto-update` the service installs them itself, stable ones only.

The installed command is followed only inside your home folder, in folders that nobody else can write. `status` says so when that is not the case.

## Remove it

```sh
hostspire service uninstall
cargo uninstall hostspire
```

The data stays. Delete the folders named in [The data](data.md#where-it-is) to remove it too.
