# The data

## What is recorded

| Data | When | Kept for |
|---|---|---|
| Readings of the processor, memory, disks, network and graphics card | every 2 s | 7 days, then as minute averages, peaks and lows for 400 days |
| Sessions of games, builds and applications, with the statistics and the curve of each reading | when you use a program | ever |
| Events: crashes, hangs, hardware errors, resets, unclean shutdowns, changes and your marks | when they happen | ever |
| Inventory: system, processor, board and BIOS, memory, graphics cards, disks, displays, developer tools and installed programs | every 6 hours, stored only when it changed | ever |

A typical machine writes about 6 MB a day of readings, and the whole database stays under 500 MB for readings and minutes. The [configuration](usage.md#configuration) changes the intervals and the days.

A reading that cannot be taken is left out, never stored as zero. `hostspire doctor` gives the reason for each. Two limits are worth knowing:

- Windows gives the temperature and voltage of the processor only to a kernel driver. hostspire never installs one, so they are unavailable there. The power of the processor is read from the Energy Meter counters of Windows, on machines that offer them.
- The frame rate is kept while a game is in the foreground, on Windows only. Windows counts the frames that it gives to each display, and hostspire reads the count of the display that the game is on, with any graphics card and without administrator rights. It is the number of frames shown, so those that the game or the driver generated between two drawn ones count too, and for a game in a window it is how often the whole display was drawn. Linux and macOS tell an ordinary program nothing about the frames of another.

## What is never recorded

Command lines, window titles, the content of files, environment variables, user names, home folders, network addresses and serial numbers. Text that comes from the system, such as the message of a crash, is cleaned of them before it is stored, and so are the log files.

hostspire reads no memory of other programs, changes nothing in them and draws nothing over them. It sends nothing anywhere, unless you [set up synchronisation](sync.md) or let it look for new versions.

The names of the programs you use are recorded, because the history is about them. So are the names of the projects you build, where the system tells them.

## Where it is

| System | Data | Configuration | Log files |
|---|---|---|---|
| Windows | `%LOCALAPPDATA%\hostspire` | `%APPDATA%\hostspire\config.toml` | `%LOCALAPPDATA%\hostspire\logs` |
| Linux | `~/.local/share/hostspire` | `~/.config/hostspire/config.toml` | `~/.local/state/hostspire` |
| macOS | `~/Library/Application Support/hostspire` | `~/Library/Application Support/hostspire/config.toml` | `~/Library/Logs/hostspire` |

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
| Processor | `cpu.util`, `cpu.core.util`, `cpu.clock`, `cpu.core.clock`, `cpu.temp`, `cpu.power`, `cpu.voltage`, `cpu.load1`, `cpu.interrupt`, `cpu.dpc`, `cpu.limit` |
| Memory | `mem.used`, `mem.available`, `swap.used`, `mem.faults.hard` |
| Disks | `disk.read`, `disk.write`, `disk.free`, `disk.latency.read`, `disk.latency.write`, `disk.queue` |
| Network | `net.rx`, `net.tx` |
| Graphics card | `gpu.util`, `gpu.mem.used`, `gpu.mem.shared`, `gpu.engine.util`, `gpu.temp`, `gpu.temp.hotspot`, `gpu.temp.mem`, `gpu.power`, `gpu.clock`, `gpu.clock.mem`, `gpu.fan` |
| Other sensors | `sensor.temp`, `sensor.fan`, `battery.charge`, `battery.power` |
| Programs | `process.cpu`, `process.mem`, `process.gpu`, `app.fps` |

### Counters that explain a stutter

A stutter is often not a lack of processor or of graphics: it is a disk that answers late, a page that has to be read back, a processor busy with the hardware, a processor held back, or a graphics card that waits on one engine. These readings say which. Each is one value for the whole machine, and a session keeps them in its statistics and in its curve, each type of graphics engine as a series of its own.

| Name | Unit | Resolution kept | What it is |
|---|---|---|---|
| `disk.latency.read`, `disk.latency.write` | ms | 0.01 | The mean time of a read or a write over the tick and over all physical disks, weighted by the operations of each disk. Absent for a tick in which nothing was read or written, because no operation has no time |
| `disk.queue` | number | 0.01 | The requests waiting for the disks or served by them, averaged over the tick and added over the disks |
| `mem.faults.hard` | per second | 0.1 | How often pages had to be read from a disk. Windows counts every paging read, those of files through the cache included (`Page Reads/sec`), so a game that loads its files raises it too. Linux counts only the faults that waited for a disk (`pgmajfault`). Compare a machine with itself, not the two systems |
| `cpu.interrupt` | % | 0.01 | The share of the time of all logical processors spent in hardware interrupts |
| `cpu.dpc` | % | 0.01 | The share spent in deferred procedure calls. On Linux it is the share in soft interrupts, which is the same work: what an interrupt leaves to be done after it |
| `cpu.limit` | % | 0.1 | How much of its full performance the processor may reach, the mean over the logical processors, as the Windows counter `% Performance Limit` reports it: 100 is no limit, and less means that power, heat or the power plan holds it back |
| `gpu.mem.shared` | bytes | 1 MiB | The system memory in use by the graphics cards, added over all of them. Windows reports it for any card; on Linux only AMD cards do |
| `gpu.engine.util` | % | 0.1 | The use of the busiest engine of one type on any card, labelled with the type, such as `3D`, `Copy` or `VideoDecode`. An engine that no program is using is 0. The number of types is bounded, never one series for each program |

Where a system gives no ordinary program a reading, it is unavailable and `hostspire doctor` says why:

- Windows: all of them are read from its performance counters, without elevation.
- Linux: `cpu.limit` and `gpu.engine.util` are unavailable, because the kernel has no counter of the first, and gives the second only through the files of the programs that use the card and the libraries of the vendors, which hostspire does not read. `gpu.mem.shared` needs an AMD card.
- macOS: none of them is read yet. It gives a program no interrupt time at all.
