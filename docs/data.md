# The data

## What is recorded

| Data | When | Kept for |
|---|---|---|
| Readings of the processor, memory, disks, network and graphics card | every 2 s | 7 days, then as the average, the peak and the low of each minute for 400 days |
| Sessions of games, builds and applications, with the statistics and the curve of each reading | when you use a program | ever |
| Events: crashes, hangs, hardware errors, resets, unclean shutdowns, changes and your marks | when they happen | ever |
| Inventory: system, processor, board and BIOS, memory, graphics cards, disks, displays, developer tools and installed programs | every 6 hours, stored only when it changed | ever |

A typical machine writes about 6 MB a day of readings, and the whole database stays under 500 MB for readings and minutes. The [configuration](usage.md#configuration) changes the intervals and the days.

A reading that cannot be taken is left out, never stored as zero. `hostspire doctor` gives the reason for each. Three limits are worth knowing:

- Windows gives the temperature and voltage of the processor only to a kernel driver. hostspire never installs one, so they are unavailable there. The power of the processor is read from the Energy Meter counters of Windows, on machines that offer them.
- The frame rate is kept while a game is in the foreground, on Windows only. Windows counts the frames that it gives to each display, and hostspire reads the count of the display that the game is on, with any graphics card and without administrator rights. It is the number of frames shown, so those that the game or the driver generated between two drawn ones count too, and for a game in a window it is how often the whole display was drawn. Linux tells an ordinary program nothing about the frames of another.
- On Linux the program in front is known on Hyprland only. Wayland tells no program which window has the focus, so hostspire asks the compositor, and it speaks to no other yet. Elsewhere a program is recorded once it works the processor or the graphics card.

## What is never recorded

Command lines, window titles, the content of files, environment variables, user names, home folders, network addresses and serial numbers. Text that comes from the system, such as the message of a crash, is cleaned of them before it is stored, and so are the log files.

The name of an external disk is not recorded either: its free space is kept as `external 1`, `external 2` and so on, by the order of the folders where the disks are mounted, so the number of a disk can change when another one is plugged in.

hostspire reads no memory of other programs, changes nothing in them and draws nothing over them. It sends nothing anywhere, unless you [set up synchronisation](sync.md) or let it look for new versions.

The names of the programs you use are recorded, because the history is about them. So are the names of the projects you build, where the system tells them.

## Where it is

| System | Data | Configuration | Log files |
|---|---|---|---|
| Windows | `%LOCALAPPDATA%\hostspire` | `%APPDATA%\hostspire\config.toml` | `%LOCALAPPDATA%\hostspire\logs` |
| Linux | `~/.local/share/hostspire` | `~/.config/hostspire/config.toml` | `~/.local/state/hostspire` |

On Linux the `XDG_DATA_HOME`, `XDG_CONFIG_HOME` and `XDG_STATE_HOME` variables are followed. The folders can be read by your user alone.

## Taking it out

```sh
hostspire export > everything.json
hostspire export --format csv --app "Example Game" > game.csv
hostspire export --metric gpu.temp --since 30d
```

`export` writes everything that is stored, with named metrics, units and UTC times. It can run while the service records. In CSV the first column says what a row is. The statistics of a session are `session_stat` rows, and for a game `session_stat_foreground` rows hold the part that was read while it was in front.

The database itself, `hostspire.db`, is an SQLite file. Sessions, events and inventories can be read in it with any SQLite viewer. Readings are packed into compact blocks that only hostspire reads, which makes them about nine times smaller, so use `export` for those.

## Metrics

| Group | Names |
|---|---|
| Processor | `cpu.util`, `cpu.core.util`, `cpu.clock`, `cpu.core.clock`, `cpu.temp`, `cpu.power`, `cpu.voltage`, `cpu.load1`, `cpu.stall`, `cpu.interrupt`, `cpu.dpc`, `cpu.limit` |
| Memory | `mem.used`, `mem.available`, `mem.tmpfs`, `mem.shmem`, `mem.stall`, `mem.stall.full`, `mem.faults.hard`, `mem.faults.compressed`, `mem.reclaim.direct`, `swap.used`, `swap.in`, `swap.out`, `swap.compressed`, `swap.ratio` |
| Disks | `disk.read`, `disk.write`, `disk.free`, `disk.latency.read`, `disk.latency.write`, `disk.queue`, `disk.stall`, `disk.stall.full` |
| Network | `net.rx`, `net.tx` |
| Graphics card | `gpu.util`, `gpu.mem.used`, `gpu.mem.shared`, `gpu.mem.evicted`, `gpu.mem.util`, `gpu.engine.util`, `gpu.temp`, `gpu.temp.hotspot`, `gpu.temp.mem`, `gpu.power`, `gpu.power.limit`, `gpu.voltage`, `gpu.clock`, `gpu.clock.mem`, `gpu.fan` |
| Other sensors | `sensor.temp`, `sensor.fan`, `battery.charge`, `battery.power` |
| Programs | `process.cpu`, `process.mem`, `process.swap`, `process.faults`, `process.disk.read`, `process.disk.write`, `process.gpu`, `process.gpu.mem`, `app.fps` |

### Counters that explain a stutter

A stutter is often not a lack of processor or of graphics: it is a program that waits for memory or for a disk, a disk that answers late, a page that has to be read back, a processor busy with the hardware, a processor held back, or a graphics card that waits on one engine. These readings say which. Each is one value for the whole machine, and a session keeps them in its statistics and in its curve, each type of graphics engine as a series of its own.

| Name | Unit | Resolution kept | What it is |
|---|---|---|---|
| `cpu.stall`, `disk.stall`, `mem.stall` | % | 0.01 | The share of the time in which at least one program that had work waited for the processor, a disk or memory. Linux only. Nothing between two readings is missed: one wait of 75 ms in 2 seconds is 3.75% |
| `disk.stall.full`, `mem.stall.full` | % | 0.01 | The same when every program that had work was waiting, so the machine got nothing done |
| `disk.latency.read`, `disk.latency.write` | ms | 0.01 | The mean time of a read or a write over the tick and over all physical disks, weighted by the operations of each disk. Absent for a tick in which nothing was read or written, because no operation has no time |
| `disk.queue` | number | 0.01 | The requests waiting for the disks or served by them, averaged over the tick and added over the disks |
| `mem.faults.hard` | per second | 0.1 | How often a program waited for a page that had to be read from a disk, added over all programs. On Linux it is the major faults (`pgmajfault`) less those that compressed memory answered. On Windows it is the hard faults that the system counts for each process; those of a process that ended within the tick are missing. Versions up to `0.1.0-dev.11` kept `mem.page.reads` under this name on Windows |
| `mem.page.reads` | per second | 0.1 | How often Windows read from a disk to bring pages in (`Page Reads/sec`). One read can answer many faults, and the reads of files through the cache are among them, so a game that loads its files raises it. Windows only |
| `mem.faults.compressed` | per second | 0.1 | How often a page was unpacked from memory that Linux had compressed (zram or zswap). Linux calls these major faults too, but they cost the processor some microseconds and no disk |
| `mem.reclaim.direct` | per second | 0.1 | How often a program that asked for memory had to free some itself before it got it. Linux only |
| `swap.in`, `swap.out` | bytes per second | 256 | What came back from the swap and what went to it, whether the swap is on a disk or compressed in memory. Linux only |
| `cpu.interrupt` | % | 0.01 | The share of the time of all logical processors spent in hardware interrupts |
| `cpu.dpc` | % | 0.01 | The share spent in deferred procedure calls. On Linux it is the share in soft interrupts, which is the same work: what an interrupt leaves to be done after it |
| `cpu.limit` | % | 0.1 | How much of its full performance the processor may reach, the mean over the logical processors, as the Windows counter `% Performance Limit` reports it: 100 is no limit, and less means that power, heat or the power plan holds it back |
| `gpu.mem.shared` | bytes | 1 MiB | The system memory in use by the graphics cards, added over all of them. Windows reports it for any card; on Linux only AMD cards do |
| `gpu.engine.util` | % | 0.1 | The use of the busiest engine of one type on any card, labelled with the type: `3D`, `Compute`, `Copy` and `Video` on both systems. An engine that no program is using is 0. The number of types is bounded, never one series for each program. On Linux it is added up from what the driver says about each of your programs, so what the programs of other users do is missing. Windows also has the finer types that the driver names, such as `VideoDecode` and `VideoEncode`; Linux has not, because newer cards do both on one queue |
| `gpu.mem.evicted` | bytes | 1 MiB | The memory that your programs wanted on the graphics cards and that was moved to the system memory for lack of room. Every use of it is slow, so it should be 0. Linux with an AMD card only |

### Where the memory went

`mem.used` can be far more than all programs add up to. These readings say where the rest is:

| Name | Unit | Resolution kept | What it is |
|---|---|---|---|
| `mem.tmpfs` | bytes | 1 MiB | The size of the files that are kept in memory, such as those in `/tmp` on many systems. They belong to no program. What of them went to the swap is counted too. Linux only |
| `mem.shmem` | bytes | 1 MiB | The memory that those files and the memory shared between programs take now, without what is in the swap. Linux only |
| `swap.compressed` | bytes | 1 MiB | The memory that compressed pages take. On Linux they are a swap that is kept in memory (zram), and what they were before is in `swap.used`. On Windows they are its memory compression, which comes before the page file, so they are not in `swap.used` |
| `swap.ratio` | number | 0.01 | How many bytes of the swap fit in one of them. Absent while the swap is empty. Linux only |

### What each program takes

A tick keeps the biggest users of the processor, memory, the graphics card and the disks, 8 of each, and a session keeps those of its own program. A program is all the processes of one executable. It has its use of the processor (`process.cpu`), its memory (`process.mem`), its use of the graphics card (`process.gpu`) and these:

| Name | Unit | Resolution kept | What it is |
|---|---|---|---|
| `process.swap` | bytes | 1 MiB | The part of the program that is in the swap, read every 10 seconds. `process.mem` does not have it, so a program that was pushed out looks small there. Linux only |
| `process.faults` | per second | 0.1 | How often it waited for a page that was not in memory. On Linux a page that was unpacked from compressed memory counts too; Microsoft does not say whether it does on Windows. A game that does this often stutters |
| `process.disk.read`, `process.disk.write` | bytes per second | 256 | What it read from the disks and wrote to them. What came from the cache in memory is not there. Linux only |
| `process.io.read`, `process.io.write` | bytes per second | 256 | What it asked to read and write, from files, pipes and devices, whether a disk or the cache in memory answered. Files that a program maps into its memory are not there |
| `process.gpu.mem` | bytes | 1 MiB | The memory of the graphics card that it takes. Memory that two programs share counts for both |

Up to `0.1.0-dev.11`, on Linux, a program counted once more for each of its threads, so its `process.mem` and `process.cpu` from then are far too high.

`process.gpu` is the busiest engine of the card for that program. On Linux this and `process.gpu.mem` come from the driver, which gives them for AMD and Intel cards and for your own programs only. A program is found on the card within 10 seconds.

### What holds a graphics card back

A card whose `gpu.power` stays at `gpu.power.limit` is held back by its power. `gpu.mem.util` is how busy the controller of its memory is, and `gpu.voltage` the voltage of its core. An AMD card gives all three on Linux, and the last two on Windows. An NVIDIA card gives the first two on both.

The driver of AMD cards also has flags that say what limits the card. hostspire does not record them: on the card they were tried on, the one of the temperature was set most of the time while the card was idle at 51 °C.

### What only one system gives

A reading has the same name, unit and meaning on Windows and on Linux, so that two machines compare. Those that are not in this table are on both. Where a system gives an ordinary program no reading, it is unavailable, never zero, and `hostspire doctor` says why.

| Reading | Windows | Linux |
|---|---|---|
| `cpu.temp` | no: only a kernel driver reads it | yes |
| `cpu.power` | where the machine has an Energy Meter | where you may read the energy counter, which most systems keep for root |
| `cpu.load1` | no: Windows has no load average | yes |
| `cpu.limit` | yes | no: the kernel has no counter of it |
| `cpu.stall`, `disk.stall`, `mem.stall` and their `full` | no: Windows does not count waiting | yes |
| `mem.faults.compressed`, `mem.reclaim.direct`, `swap.in`, `swap.out`, `swap.ratio` | no: Windows counts these together with ordinary files, or not at all | yes |
| `mem.page.reads` | yes | no: Linux counts the faults and not the reads |
| `mem.tmpfs`, `mem.shmem` | no: Windows keeps no file system in memory | yes |
| `gpu.mem.shared` | any card | AMD cards |
| `gpu.mem.evicted` | no | AMD cards |
| `gpu.mem.util` | AMD and NVIDIA cards | AMD and NVIDIA cards |
| `gpu.power.limit` | NVIDIA cards | AMD and NVIDIA cards |
| `gpu.voltage` | AMD cards | AMD cards |
| `gpu.engine.util`, `process.gpu`, `process.gpu.mem` | any card | AMD and Intel cards, for your own programs |
| `process.swap`, `process.disk.read`, `process.disk.write` | no: Windows does not say it, or only to an administrator | your own programs |
| `process.io.read`, `process.io.write` | yes | your own programs |
| `sensor.temp`, `sensor.fan`, `battery.power` | no: Windows has no interface for them without elevation | yes |
| `app.fps` | yes, while a game is in front | no: a program is told nothing about the frames of another |
| The program in front | yes | on Hyprland |

Neither system tells an ordinary program the voltage of the processor (`cpu.voltage`).
