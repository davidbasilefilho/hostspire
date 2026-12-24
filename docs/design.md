# Hostspire design

Hostspire is a background telemetry service for a person's own computers. It answers three questions: what is in this machine, how is it performing while I do real work (games, builds, everyday use), and is it stable. Data stays on the machine in SQLite and can be synchronised to a Git repository the person owns, where several machines share one repository without ever conflicting.

A graphical app, `hostspire-desktop`, with live and historical charts comes later and is out of scope here. It will be written in Rust with the Rune UI framework and will use the `hostspire` library to read data, so that library's public surface stays small: types, queries and live readings. The database is safe to read while the service writes.

## Principles

- **Honest data.** A reading that is unavailable is absent, never zero. Each metric records its source. The CLI says which sources are missing and why.
- **Cheap.** Target on an 8-core desktop at the default 2 s interval: under 1% of total CPU on average and under 80 MB of memory. Expensive queries (installed software, inventory) run rarely.
- **Unprivileged.** The service runs as the logged-in user. It never asks for elevation, never installs or loads a kernel driver, and never changes a hardware setting.
- **Private by default.** It never records command lines, window titles, file contents, environment variables, IP or MAC addresses, user names or home paths. Serial numbers are not collected. Project names stay local unless the person opts in.
- **Never touches another program.** It only observes from outside: it never reads or writes the memory of another process, injects code, installs a hook or draws over a window. On Windows it opens a process with the limited query right and nothing more, so that games with anti-cheat see nothing unusual. What cannot be known that way, such as the working directory of a program on Windows, stays unknown.
- **Unsafe code in one place.** `hostspire` forbids `unsafe`. `hostspire-platform` denies it everywhere except in files named `ffi.rs`. Dependencies are not restricted.
- **Survives failure.** One failing collector never stops the others. A crash or power cut is itself recorded as an event and loses little: the last few seconds of the readings, at most a minute of the statistics of a session that was open, and at most five minutes of its series, which the readings still hold.

## Layout

A monorepo and one Cargo workspace, edition 2024, with one version in `[workspace.package]`, ZeroVer (`0.Y.Z`). `apps/` holds what people run and `crates/` the libraries behind it.

| Package | Responsibility |
|---|---|
| `apps/hostspire` | Library and executables. Everything that is the same on every system: data model, activity classification and sessions, SQLite storage, rollups and retention, Git synchronisation, the async daemon (tokio), configuration and CLI, each in its own module. The daemon and CLI sit behind a default Cargo feature that a library user turns off. A second windowless executable, `hostspired`, runs the daemon on Windows without a console window. |
| `crates/hostspire-platform` | Everything that depends on the operating system, behind one safe interface that is identical on Windows, Linux and macOS: inventory, sensors, processes, foreground application, stability logs and service installation. One module per system; Cargo compiles only the current one and its dependencies. |

Two packages and no more until a real need appears. Parsing of system output is separate from the calls that obtain it, so fixtures test it on any system. Repository checks are ordinary tests of `apps/hostspire`.


## Collection

**Inventory** (at start, then every 6 h; stored only when it changes): OS edition and build, kernel, architecture, uptime, CPU model and core counts, motherboard, BIOS version and date, memory modules (size, rated and configured speed), GPUs with driver version and VRAM, disks (model, type, size), displays (resolution, refresh rate), Secure Boot and memory integrity state where readable without elevation, installed software (name and version), developer toolchains found on `PATH`. A changed BIOS, driver, OS build, memory speed or hardware part produces a `change` event with the old and new value, so a performance shift can be tied to its cause.

**Samples** (default every 2 s):

- CPU: total and per core utilisation, frequency; load average where it exists.
- Memory and swap: used, available, total. On Linux also where the memory went: the files kept in memory (`statfs` of each tmpfs), the shared memory (`/proc/meminfo`) and what the compressed swap takes (`mm_stat` of zram).
- Waiting: the share of the time in which programs waited for the processor, a disk or memory, from the pressure files of Linux (`/proc/pressure`). The counts are read and not the averages beside them, so that a wait of milliseconds is in the reading of its tick. It is the most direct measure of a stutter that a system offers without elevation; Windows and macOS have none.
- Disk: read and write throughput, free space per volume (free space every minute).
- Network: received and sent throughput, the total of the physical interfaces only.
- GPU: utilisation, VRAM used, temperature, power, clocks, fan, hot spot. Sources: NVML for NVIDIA; the AMD driver library (`atiadlxx.dll`, ADL PMLog) on Windows; `amdgpu` hwmon and sysfs on Linux; Windows performance counters as the vendor-neutral fallback and for per-process GPU use. On Linux the use of the engines and of the memory by each program comes from what the driver says about its open devices (`/proc/<pid>/fdinfo`): the names of the open files are looked through every 10 s for those of the graphics devices, and only these are read in between. A device that a child inherited counts once, for the oldest process that has it, because the driver counts it once. macOS gives the GPU use of a process only through a walk of all its devices, so it is read every 10 s there, and a process keeps its last reading, the mean over that time, in between.
- Programs: processor, memory and GPU of every process, and on Linux its swap (`/proc/<pid>/status`, every 10 s), its major faults (`/proc/<pid>/stat`), its disk traffic and its video memory. They are added up by executable, and the biggest users of each are stored. A session has those of its own program.
- The program in front: from the system on Windows and macOS. Wayland tells no program, so on Linux the compositor is asked; Hyprland is the one supported. Its answer holds the title of the window, which is skipped while the answer is read. While the screen is locked nothing is in front.
- Stalls, the counters that explain a stutter: how long disk reads and writes take and how many requests wait for the disks (`disk.latency.read`, `disk.latency.write`, `disk.queue`), how often pages are read from a disk each second (`mem.faults.hard`), the time the processor spends in interrupts and in deferred procedure calls (`cpu.interrupt`, `cpu.dpc`), the limit on its performance (`cpu.limit`), the system memory the graphics cards use (`gpu.mem.shared`) and the use of each type of graphics engine (`gpu.engine.util`, labelled with the type, the busiest engine of that type on any card; never one series for each process). Each is one value for the whole machine, so that it means the same on one disk and on five. Sources: on Windows the performance counters (`PhysicalDisk`, `Memory`, `Processor Information`, `GPU Adapter Memory` and `GPU Engine`), which Windows formats as the type of each counter demands and which need no elevation; on Linux `/proc/diskstats` for the physical disks, `/proc/vmstat` for the major faults, the swap and the direct reclaims, with the sectors read from zram taken from the faults, because the kernel counts a page unpacked from memory as a major fault, `/proc/stat` for the interrupts and soft interrupts (the Linux form of deferred procedure calls) and the files of `amdgpu` in sysfs for the shared memory. What Linux or macOS give no ordinary program is reported as unavailable with the reason: the processor limit on Linux, the engines of a card whose driver does not tell them, and all of them on macOS for now. A tick starts no process; a latency is absent while no disk did that kind of operation, never zero.
- Frames: how many the display of the window in front was given since the tick before, from the graphics kernel of Windows (`D3DKMTQueryStatistics`), without elevation, driver library or handle on the game. It is kept only when the same game was in front at both ends of the tick. Linux and macOS offer an ordinary program nothing like it.
- Sensors: Linux `hwmon` including CPU temperature, and the power of the CPU from its energy counter where the person may read it; macOS through `sysinfo` components. Windows gives the CPU temperature and voltage only to a kernel driver, so there they are reported as unavailable; the package power comes from the Energy Meter counters of Windows, which need no elevation. No other monitoring program is required or read.
- Battery when present.

**Processes** (same tick, only what matters is stored): the top consumers of CPU, memory and GPU, aggregated by executable name, with a small configurable limit.

## Activities and sessions

The service works out what the person is really running, so that all the time spent in one program, such as every hour played of one game, can be found and analysed later. Any substantial software counts, not a fixed list.

A program is substantial when the person is using it or the machine is working for it:

- it stays in the foreground for a while (default 60 s in total within 5 minutes), or
- it keeps a notable share of the CPU or the GPU (default 10% of the machine's CPU or 15% of the GPU for 30 s), in the foreground or not, such as a build, a render, an emulator, a local model or a virtual machine.

The operating system's own components, drivers, launchers, updaters, overlays and crash handlers do not count unless a rule includes them. Thresholds and rules are configurable: include, exclude, rename, or group several executables as one program.

Detection decides *whether* something is recorded; a category only describes it:

- `game`: inside a Steam library (`steamapps/common`, libraries read from `libraryfolders.vdf`, name from the app manifest), an Epic install (from its manifests or, on Linux, from the list of Legendary, which Heroic uses), or a rule.
- `build`: rooted in a compiler, package manager or build driver. The project is the base name of the enclosing Git root. A short build counts too, from 5 s.
- `app`: everything else. The name comes from the executable's own product name, then from its file name.

A process tree is one activity: a `cargo build` with twenty `rustc` children is one build, and a browser with fifty processes is one application. Several activities can run at once, and each is measured on its own. A program keeps a stable identity across sessions, updates and restarts, so its history adds up.

A session opens when an activity becomes substantial, dated back to when it began, tolerates gaps up to a grace period (default 15 s, and 5 minutes for a program that stays open in the background), and records its foreground time apart from its total time, which counts only while the program runs. It stores:

- duration and, per metric, count, mean, min, max, p05 and p95, plus the activity's own CPU, memory and GPU; for a game also the same over its time in the foreground alone, which is what it is judged by;
- a time series of the main metrics every 10 s, kept as long as the session, so a long play session can be examined from start to end; the counters that explain a stutter are among them, each type of graphics engine as a series of its own;
- what surrounded it: driver, system and program version, and the events that happened during it.

The history of one program is a first-class question: total and foreground time, every session, the trend across sessions, and the comparison of two periods, versions or drivers.

## Stability

Events carry a stable deduplication key, so re-reading a log never duplicates them. Reading resumes from a stored cursor.

- **Unclean shutdown**: a heartbeat with a clean-shutdown flag, combined with the boot time, distinguishes a machine that went down from a service that was killed. When the log of the system reports the same shutdown, the two become one event.
- **Windows** (Event Log, no elevation): WHEA hardware errors, Kernel-Power 41, bug checks, display driver resets, application crashes and hangs, disk errors.
- **Linux** (journal, as far as the user can read): machine checks, EDAC, out-of-memory kills, kernel oops, GPU resets, I/O errors, core dumps.
- **macOS**: crash, hang and panic reports.
- An application crash is linked to the session it ended.

`hostspire mark "text"` adds a manual marker such as "Curve Optimizer -5", and `hostspire report` compares any two periods, so a change can be judged by before and after.

## Storage and retention

Raw samples are kept for 7 days, minute rollups for 400 days; inventory, sessions with their 10 s series, and events are kept. What is too old is judged by the readings themselves and not by the clock alone, so a clock that jumps ahead deletes nothing. Rollups store count, sum, min and max so that they can be merged into longer periods without error. Migrations are forward only and a newer schema is refused with a clear message. The first release that changes the schema must therefore keep a copy of the database before it migrates, and put it back when its update is undone: the previous version could not open the new one.

## Synchronisation

One dedicated Git repository, one branch per machine. Each machine pushes only its own branch, so there is nothing to merge and nothing to conflict:

```
main                              written once by setup
  .hostspire-data                 marker and format version
  README.md                       what this repository is and how to read it

machines/<machine-id>             written only by that machine
  machine.json                    display name, OS, hardware summary
  inventory/<timestamp>.json      one file per change
  hours/YYYY/MM/DD/HH.json        minute rollups, sessions and events of one closed UTC hour
```

- The machine id is a random UUID created on first run. A hardware fingerprint hash kept only locally detects a cloned disk and issues a new id, and with it a new branch.
- An hour file is immutable once published. Late data for a published hour goes to a new `HH.<n>.json` file, and so does anything else that would change one.
- A push is always a fast-forward of the machine's own branch and never forced. If the remote branch holds commits this machine does not know, as after a restored backup, the machine continues from the remote tip and keeps its files. If it cannot, it stops synchronising and says so; it never rewrites the branch.
- **Other machines are fetched only on request.** Synchronising uploads and downloads nothing else. `sync machines` lists the machines of the repository, and `sync pull <machine>` or `sync pull --all` fetches their current files without their history. `sessions`, `events` and `report` then take `--machine`.
- **Data stays compressed on disk.** The service's clone has no checked-out files: it writes and reads Git objects, which Git compresses. JSON is produced once, at the cheapest moment. Nothing from the remote is written as a file; links and unexpected paths are ignored, and sizes are limited.
- Files are plain JSON that a person can read on the Git host by choosing the machine's branch: named metrics, values in their real units, times in ISO 8601, and one series, session or event per line. Git compresses what it stores and sends, so compressing the files first would only hide them.
- The service works in its own clone inside its data directory and never touches another repository. It refuses a remote that has content without the `.hostspire-data` marker.
- Git runs without prompts and uses the person's existing credential helper. Commits use a neutral `hostspire` identity, set per command, so no personal address enters the data repository. Accepted remotes are `https://host/path` without credentials, query or fragment, `ssh://` and `user@host:path`; local paths, `file://`, `http://`, `git://`, `ext::` and a host starting with `-` are refused, after `insteadOf` rewrites are applied. Git runs with hooks, the file system monitor and terminal prompts off, and a timeout on every network call. `sync setup --create` makes a private repository and never a public one.
- Each step hands over a bounded amount, so a backlog of months neither fills the memory nor holds the database. A name that only a newer version knows is skipped and counted, never a failure.
- Default interval 15 minutes, with exponential backoff. Being offline is normal and never an error that stops collection. Only exported hours are marked as synced, after the push succeeded.
- Raw samples, process names outside sessions and project names are not synced unless enabled.

## Service

The daemon has one contract. What differs between systems is only how it is registered, and that is hidden behind `hostspire-platform`.

### Background jobs

Everything the daemon does continuously is a job: sampling, process tracking, stability events, inventory, rollups and retention, synchronisation. Every job implements the same trait and is run by the same supervisor, so no job starts a thread, sleeps, retries or stops in its own way.

- A job declares its name, its interval, its time limit, and whether the daemon can live without it. It implements one step of work and, when it holds something unsaved, how to finish.
- The supervisor owns the schedule, cancellation, time limits, restarts and status. A job that fails or panics is logged, counted and restarted after a growing delay, from 1 s up to 5 min, and the delay resets after it works again. It never affects another job. Only a failure of storage stops the daemon.
- Missed ticks are skipped, not accumulated, for example after sleep. Waking up is recorded, so a gap is never mistaken for a crash.
- Blocking work runs on the blocking pool. Jobs exchange data through bounded channels, never through shared locks held across an await.

### Life cycle

`starting`, `running`, `degraded` (some job is failing), `stopping`, `stopped`. The same states, names and meanings appear in storage, in `hostspire status`, in `--json` and in the logs.

1. **Start:** take the single instance lock, load the configuration, open and migrate storage, note how the previous run ended, start the jobs. A second instance exits with its own code and changes nothing.
2. **Run:** write a heartbeat, publish the state of every job.
3. **Stop:** one path for Ctrl+C, `SIGTERM`, Windows session end and `service stop`, which asks the daemon through a request in its data folder before the system ends it, because a Windows program without a console hears no signal. Cancel the jobs, let each finish, close open sessions, save, mark the shutdown as clean. The whole stop takes at most 10 s, or 4 s when Windows ends the session, which waits no longer. After that it exits and the next start recovers what was left.

Exit codes are fixed and documented: success, failure, wrong usage, invalid configuration, already running, storage unavailable. Only a failure leads to a restart by the system.

### Registration

`hostspire service install [--auto-update] | uninstall | start | stop | restart | status` behaves the same everywhere:

| Guarantee | Windows | Linux | macOS |
|---|---|---|---|
| Mechanism | Scheduled Task | `systemd --user` unit | LaunchAgent |
| Starts | at logon | at login | at login |
| Runs as | the user, limited rights | the user | the user |
| After a failure | starts again within a minute | starts again after 30 s, at most 3 times in 10 min | starts again after 30 s |
| Priority | below normal | below normal | background |
| Window or console | none | none | none |

Installing registers the service and starts it. Installing twice updates the registration and changes nothing else. `stop` keeps it stopped until `start`, across logins too on Windows, where the task is disabled meanwhile. Uninstalling removes it and keeps the data. `status` compares the registration with what this version expects and says how to repair a stale path after an upgrade. A per-user service can see the foreground application and the person's Git credentials, which a system service cannot, and needs no elevation.

One conformance test suite runs against the real mechanism of each system in CI, with the same steps and the same expected results: install, start, status, kill and recover, stop cleanly, install again, uninstall.

### Updates

Updating needs one command at most, and the service takes care of itself.

- **The service runs its own copy.** `service install` copies the executable to a fixed place in the data folder and registers that copy. The installed command is therefore never in use, so `cargo binstall hostspire` can replace it at any time, on Windows too.
- **It notices a new version.** When the installed command changes, the daemon checks that it runs and reports a higher version, stops cleanly, puts the new copy in place by renaming, and starts again. A restart loses no data and is never taken for a crash.
- **It can fetch new versions.** With `updates = "auto"` the daemon looks for a stable release once a day and installs it by running `cargo binstall`, the same official route a person uses, only if the command was installed that way. It waits until no game or build is running. With `"notify"`, the default, it only reports the new version in `hostspire status`; with `"off"` it never looks. hostspire downloads and replaces no executable on its own.
- **It goes back when an update fails.** The previous copy is kept. If the new one does not reach `running` in its first two starts, the service returns to the previous copy, skips that version and records an event.
- Every update is an event with both versions, so that a change in readings can be traced to it. A development version is never installed automatically over a stable one.

## CLI

`hostspire setup` (the first step after the installation), `hostspire run` (foreground), `status`, `inventory`, `watch`, `sessions`, `events`, `report`, `mark`, `doctor` (which sources work and why others do not), `export`, `sync setup | preview | now | status | machines | pull`, `service …`, `config path | show`. `sessions` and `report` accept `--app <name>` to follow one program through its whole history, such as every session of one game. Read commands accept `--json`.

**Questions.** `setup` asks, in order, when to record, whether new versions install themselves, whether the machines share through a private Git repository, and only then what of the data may leave; it ends with a summary and one confirmation, and only then makes the repository, writes the configuration and installs the service, or removes it when recording is only on request, with the functions that `sync setup`, `service install` and `service uninstall` use. Every answer has a flag and `--yes` takes the rest. A few other commands ask where a person would otherwise get an error: the program for `--app`, the machine for `--machine` and `sync pull`, the repository for `sync setup`, the text for `mark` and a confirmation for `service uninstall`. A question is asked only when standard input and standard error are terminals, the terminal is not `dumb` and the result is not JSON; elsewhere a missing answer is a usage error (exit 2) that names the flag. Questions go to standard error. What is asked, the defaults and what the answers change (`cli/commands/setup/plan.rs`) are separate from how a question is drawn (`cli/ask`): the `demand` library draws where colour and Unicode are on, and plain lines answer where they are off, so `--color never`, `NO_COLOR`, `--ascii` and a locale that is not UTF-8 hold for the questions too. A cancelled question ends with exit 1 and changes nothing.

Nothing is stored that its owner cannot check. `export` writes everything the database holds, readings included, as JSON or CSV, for one period, program or metric or for all of it. `sync preview` prints exactly what the next synchronisation would publish, and sends nothing.

## Known limits

- Frames are counted, not timed: the frame rate is an average over a tick, includes generated frames and says nothing about single frames that came late. Timing every frame needs a right that the person grants once on Windows, and is not collected yet.
- Hostspire observes; it does not generate load. It is not a stress test.

## Conventions

One way to do each thing, across both packages:

- **Errors:** typed errors with `thiserror` in library code, each saying what failed and what to do. No `unwrap`, `expect` or `panic` outside tests, enforced by lints.
- **Logs:** `tracing` with named fields, one logger set up in one place, to a rotating file for the daemon and to standard error for the CLI. The privacy rules apply to logs.
- **Time:** UTC in storage and documents, local time only on screen. Durations use a monotonic clock.
- **Configuration:** one TOML file, every key with a default, documented and validated at start; an unknown key is an error that names the closest valid one.
- **Paths:** the data, configuration and log folders come from one function, following each system's convention.
- **Output:** every read command has the same `--json` envelope and the same exit codes.
- **Names:** a metric, state, event or job has one name everywhere.
- **Platform code:** the same module names and function signatures on the three systems, so a missing one fails to compile.

## Quality gates

`mise.toml` is the source of commands and pins tools to a release series that still receives fixes (`rust = "1.100"`), with exact versions in `mise.lock`. `hk` runs formatting and linting on commit. Type checks, tests, documentation and builds are validated in CI on Windows, Linux and macOS. Lints deny `unsafe`, undocumented public items, undocumented errors and panics, and every Clippy warning.

Every test earns its place: it protects a behavior someone relies on, and it would fail for a plausible mistake that no other test catches. Cases in a table differ in the behavior they reach, not only in their values. Nothing tests the language, a dependency, a constant, a getter or a derived trait, and nothing repeats the implementation. One test of real behavior is worth more than several of its parts. Coverage is not a goal.

CI does no work twice. Each check, test and build has one job that owns it, and its result is reused: a commit whose content already passed validation is not validated again when it reaches `dev` or `main`, and the build that is tested is the build that is uploaded.

## Branches and releases

Work branches target `dev` through pull requests merged by squash, whose Conventional Commits title becomes the commit. Only `dev` may open a pull request into `main`. The manifest always holds the plain next version `0.Y.Z`, and a pull request that changes more than documentation must keep it higher than `main`'s, in the pull request's own checks. After a release, a workflow merges `main` back into `dev`, so the next release never conflicts.

Cargo has no distribution tags; pre-release versions are its equivalent. A plain `cargo install` or `cargo binstall` takes the newest stable version, like `latest`, and never a pre-release, which must be asked for:

| Channel | Source | Version | Install |
|---|---|---|---|
| stable | `main` | `0.Y.Z` | `cargo binstall hostspire` |
| dev | `dev` | `0.Y.Z-dev.<n>` | `cargo binstall hostspire --version ">=0.Y.Z-dev, <0.Y.Z"` takes the newest pre-release of that version |

Nobody writes a development number. On `dev` the release workflow derives `<n>` as the number of first-parent commits of the pushed commit, so it always rises and a rerun gives the same value, and writes the version into the manifests and the lockfile only inside the jobs that build and publish.

Each release builds archives for every supported target with checksums and build provenance, and then installs the release it just created with `cargo binstall`, for every target, to prove that it can be installed. A published version is never replaced.

## Unsafe code

Only files named `ffi.rs` inside `hostspire-platform` may contain `unsafe`. Their rules, all checked by lints or CI:

- Their interface to the rest of the package is entirely safe: no `unsafe fn`, raw pointer, handle or foreign type crosses it. Each function returns owned Rust values or an error, and a missing library or device is an ordinary result.
- They are small and do one thing: call the system and copy the answer. Parsing, classification and policy live in safe code. Prefer a maintained safe crate over a new binding.
- Each `unsafe` block holds one operation and a `SAFETY` comment that says why it is sound. Every handle and library has an owner that releases it exactly once.
- Data from outside is untrusted: lengths are checked before use, versions and sizes are validated, and buffers are initialised.
- Vendor libraries load only from the system directory by full path, never from the working directory or `PATH`.
- The same safe interface exists on Windows, Linux and macOS. Where a system has nothing to offer, it says so.

Tests run the code that can be separated from the system under Miri, feed malformed buffers with property tests, run the real calls under AddressSanitizer, and repeat open, read and close many times to catch leaks. A repository check fails when `unsafe` is allowed in any file not named `ffi.rs`, when `hostspire` stops forbidding it, or when a package does not inherit or restate the workspace lints.
