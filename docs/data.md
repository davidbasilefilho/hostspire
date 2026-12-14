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
| Processor | `cpu.util`, `cpu.core.util`, `cpu.clock`, `cpu.core.clock`, `cpu.temp`, `cpu.power`, `cpu.voltage`, `cpu.load1` |
| Memory | `mem.used`, `mem.available`, `swap.used` |
| Disks | `disk.read`, `disk.write`, `disk.free` |
| Network | `net.rx`, `net.tx` |
| Graphics card | `gpu.util`, `gpu.mem.used`, `gpu.temp`, `gpu.temp.hotspot`, `gpu.temp.mem`, `gpu.power`, `gpu.clock`, `gpu.clock.mem`, `gpu.fan` |
| Other sensors | `sensor.temp`, `sensor.fan`, `battery.charge`, `battery.power` |
| Programs | `process.cpu`, `process.mem`, `process.gpu`, `app.fps` |
