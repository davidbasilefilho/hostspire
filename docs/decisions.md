# Decisions

Standing choices with their reasons, so they are not argued again without new facts. Checked on 2026-12-12.

| Topic | Decision | Why | Look again when |
|---|---|---|---|
| Database | SQLite through `rusqlite`, bundled | One service writes while the desktop app reads, history must survive 400 days, and SQLite does both maturely on the three systems. Writing a sample takes about 0.05 ms in compact blocks | |
| Turso | Not now | Access from several processes, in-place `VACUUM` and deletes in some table kinds are experimental, and corruption reports are open. It reads the same file format, and only the store module touches the database, so a later move stays contained | It reaches 1.0 with stable access from several processes |
| Storage layout | Compact blocks per metric, not one row per reading | A simulated day of 60 readings every 2 s took 5.6 MB instead of 51.6 MB, and reading one metric for a day 1.4 ms instead of 14 ms | |
| Build cache in CI | Mr Boxington, never in release builds | It reuses the real compiler's output, works on the three systems and can be removed by changing one word. Releases compile from scratch so that a poisoned cache cannot reach a published binary | |
| Blaze | Not used | It replaces `rustc`, so its result does not prove that hostspire builds for the people who install it. Tests reported as passed when they failed is an open issue | It is stable on Windows and Linux x64, for local use only |
| Workflow linter | jactionlint instead of actionlint | It covers the same checks and adds security rules, which matter for workflows that publish | |
| Service management | The system's own per-user mechanism, not Pitchfork | People should not need another program to keep one process running | |
| Monitoring programs | None required or read | CPU temperature on Windows needs a kernel driver, so it is reported as unavailable | Windows offers it to ordinary programs |
| Frame rate on Windows | The count of frames that Windows keeps for each display, not the driver library of a vendor | Over 44 minutes of a game the count gave a reading every second and agreed with the driver's number. The driver's library gave one for 72% of the time, and impossible values, when it was started anew each time the game came to the front, leaked handles and existed for one vendor | Frames are timed one by one |
| Packages | Two: `hostspire` and `hostspire-platform` | The boundary that matters is what depends on the operating system. Cargo already compiles only the current system's code | The library outgrows the application |
| Updates | Through `cargo binstall`, started by the service when the owner opts in | A self-written updater would be a second way to replace executables, with its own security to maintain | |
| Synced files | Plain JSON, not compressed | Anyone can read them on the Git host. In a simulated day of 60 series Git itself brought them to 0.45 MB, against 0.41 MB with zstd at level 19 | |
| Sync branches | One branch per machine, no merges | A shared branch needs a fetch, a merge and a retry whenever two machines push, a fallback when it is protected, and every machine downloads the data of all. With its own branch a machine only ever fast-forwards, and the others are fetched on request | |
| Questions of the command line | The `demand` library, behind the `app` feature, where colour and Unicode are on; plain lines elsewhere. Nothing is asked without a terminal on standard input and standard error | A guided setup helps a person and must never hold a script. Plain lines keep `--color never`, `NO_COLOR`, `--ascii` and non-UTF-8 locales exact, and are what a screen reader handles best | `demand` follows `--color`, `NO_COLOR` and `--ascii` by itself, or a question needs more than a choice or a line of text |
| Progress of slow steps | One line on standard error before the wait, only on a terminal, not a spinner | Nothing redraws, a log keeps it, and no animation API had to be relied on | A step takes long enough that a person cannot tell it from a hang |
