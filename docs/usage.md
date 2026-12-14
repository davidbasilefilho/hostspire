# Using hostspire

## Install and check

```sh
cargo binstall hostspire
hostspire setup
hostspire doctor
```

`setup` is the first step after the installation: see [Set up](#set-up). `doctor` lists every source of readings on your machine, and why the others do not work.

The shorter commands do the parts of `setup` one at a time, and stay for people who prefer them. `hostspire service install` registers the service for your user and starts it. It starts again at every login, needs no administrator rights and refuses to run as root. `hostspire sync setup` prepares the sharing, and the keys of the configuration file hold the rest.

To try it without installing anything, `hostspire watch` prints live readings, and `hostspire run` records in the terminal until you press Ctrl+C.

`hostspire status` shows whether the service runs, what each of its jobs does, and the next step when something needs you.

## Set up

`hostspire setup` asks these questions, in this order:

1. When to record: always, from every login (recommended), or only when you run `hostspire run`. The first installs the service, and the second stops and removes one that is installed; the data stays.
2. Whether new stable versions install themselves, while no game or build runs.
3. Whether your machines share their data through a private Git repository: no (the default), a new private repository that the GitHub CLI makes, or an address you have. Only when you share, it then asks whether readings of single programs and the names of your projects may leave this machine.

A configuration file that you wrote by hand before the first setup keeps its settings, and recording always is still what is offered. After a setup, a service that is missing is taken for your choice.

It ends with a summary of what will change and one confirmation. Nothing is written, installed or created before you confirm, and cancelling with Ctrl+C, Escape or by answering no leaves everything as it was and says so. Run it again at any time: it offers the settings you have now as the defaults, so pressing Enter changes nothing.

Every answer has a flag, so the same setup runs without a person:

| Answer | Flag |
|---|---|
| When to record | `--record always` or `--record on-request` |
| New versions | `--auto-update` or `--no-auto-update` |
| Sharing | `--no-sync`, `--create NAME` (a private repository, with the GitHub CLI) or `--remote ADDRESS` |
| Readings of single programs | `--share-programs` or `--no-share-programs` |
| Names of projects | `--share-projects` or `--no-share-projects` |
| Everything else | `--yes` takes the settings you have now, or the defaults, and skips the confirmation |

```sh
hostspire setup --yes --record always --auto-update --no-sync
```

### When nothing is asked

A question is asked only when standard input and standard error are both terminals, the terminal is not `dumb` and `--json` is not given. Everywhere else, in a script, a pipe or a scheduled task, nothing is ever asked: a command that lacks an answer ends with code 2 and names the flag to write, as it always did. `setup` names every missing flag at once. Without a terminal, a `setup` whose flags answer everything runs without a confirmation, because the flags are the decision.

Questions go to standard error, so that standard output holds the result alone. They are drawn with colour and a cursor you move with the arrow keys only where colour and Unicode are on. With `--color never`, `NO_COLOR`, `--ascii` or a locale that is not UTF-8 they are plain lines, answered by typing a number or `y` or `n` and Enter; there Ctrl+D cancels. Ctrl+C always stops, and Escape also stops where the keys are read one by one.

Other commands also ask on a terminal: the program when `--app` fits several, the machine when `--machine` has no id and for `sync pull` without one, the repository for `sync setup`, the text for `mark`, and a confirmation for `service uninstall`, which `--yes` skips. Only the last of them would also work without the question; it asks because it ends the recording. Commands that wait for seconds, such as those that reach the repository, say what they are doing on standard error.

## Follow a game, a build or a program

A program counts once you really use it: a minute in the foreground, or enough work for the processor or the graphics card. Games come from your Steam and Epic libraries, builds from their compiler or package manager, and everything else is an application.

```sh
hostspire sessions                           # the last 7 days
hostspire sessions --app "Example Game"      # every session of one program
hostspire sessions --app "Example Game" --metric gpu.temp
```

A session is listed when any part of it falls in the period. For a game, the mean covers only the time it was in the foreground, because a game behind another window draws less; `--json` and `export` hold both.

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
| 1 | Something failed, the database was busy for too long, what you named was not found, or you cancelled a question |
| 2 | The command line is wrong |
| 3 | The configuration cannot be used |
| 4 | Another instance is already recording |
| 5 | The database cannot be used |

## Configuration

`hostspire config show` prints every key with its meaning and its value, and `hostspire config path` where to save the file. The address of the data repository is hidden, because it names you and this output is often pasted elsewhere; `--show-address` prints it. Remove a key to get its default. The service reads the file when it starts, so restart it after a change with `hostspire service restart`.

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

It notices the new version, waits until no game or build runs, and restarts. If the new version does not work in its first two starts, the service returns to the one before and skips that version. `hostspire status` tells you about new versions. With automatic updates on, which `hostspire setup` asks about or `hostspire service install --auto-update` turns on, the service installs them itself, stable ones only.

The installed command is followed only inside your home folder, in folders that nobody else can write. `status` says so when that is not the case.

## Remove it

```sh
hostspire service uninstall
cargo uninstall hostspire
```

On a terminal `service uninstall` asks for a confirmation, which `--yes` skips. The data stays. Delete the folders named in [The data](data.md#where-it-is) to remove it too.
