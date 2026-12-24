//! Runs the program against a home folder of its own, and fills the database that it reads.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;
use time::Duration;
use time::macros::datetime;

use super::model::{
    Activity, ActivityKind, Event, EventKind, Inventory, Metric, OffsetDateTime, Reading, Sample,
    SeriesStats, Session, SessionOutcome, Severity, Stats, Uuid,
};
use super::store::{SessionDetail, SessionRecord, SessionSeries, Store, Track};

/// The game that most tests follow.
pub const ORBIT: &str = "Orbit Racer";

/// What one run of the program left.
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// A home folder of its own, so that nothing of the person who runs the tests is read or changed.
pub struct Home {
    root: TempDir,
}

impl Home {
    pub fn empty() -> Home {
        Home {
            root: tempfile::tempdir().unwrap(),
        }
    }

    /// The program with this home's folders, without colour.
    pub fn command(&self, args: &[&str]) -> Command {
        let root = self.root.path();
        let mut command = Command::new(env!("CARGO_BIN_EXE_hostspire"));
        command
            .args(args)
            .stdin(Stdio::null())
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("LOCALAPPDATA", root.join("local"))
            .env("APPDATA", root.join("roaming"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("NO_COLOR", "1")
            .env_remove("FORCE_COLOR");
        command
    }

    /// Runs the program to its end.
    pub fn run(&self, args: &[&str]) -> Run {
        let output = self.command(args).output().unwrap();
        Run {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// Runs the program with `--json`, which has to succeed and print one JSON value on stdout.
    pub fn envelope(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let run = self.run(&all);
        assert_eq!(run.code, 0, "`{}` failed: {}", args.join(" "), run.stderr);
        serde_json::from_str(&run.stdout).unwrap_or_else(|error| {
            panic!(
                "the output of `{}` is not one JSON value ({error}): {}",
                args.join(" "),
                run.stdout
            )
        })
    }

    fn path_of(&self, key: &str) -> PathBuf {
        let envelope = self.envelope(&["config", "path"]);
        PathBuf::from(envelope["data"][key].as_str().unwrap())
    }

    /// The folder that the program keeps its data in.
    pub fn data_dir(&self) -> PathBuf {
        self.path_of("data_dir")
    }

    /// Where the program looks for its configuration file.
    pub fn config_file(&self) -> PathBuf {
        self.path_of("config_file")
    }

    /// The database of the program, made when it does not exist.
    pub fn store(&self) -> Store {
        let dir = self.data_dir();
        fs::create_dir_all(&dir).unwrap();
        Store::open(dir.join("hostspire.db")).unwrap()
    }
}

/// One session of a game or another program, with the means of what was read during it.
pub struct Played {
    pub id: u128,
    pub program: &'static str,
    pub name: &'static str,
    pub start: OffsetDateTime,
    pub minutes: i64,
    pub cpu: f64,
    pub gpu_temp: Option<f64>,
    pub version: &'static str,
}

fn mean_of(metric: Metric, mean: f64) -> SeriesStats {
    SeriesStats {
        metric,
        label: None,
        stats: Stats {
            count: 100,
            sum: mean * 100.0,
            min: mean - 5.0,
            max: mean + 5.0,
        },
        p05: None,
        p95: None,
        foreground: None,
    }
}

pub fn session(played: &Played) -> SessionRecord {
    let mut stats = vec![mean_of(Metric::CpuUtil, played.cpu)];
    stats.extend(played.gpu_temp.map(|value| mean_of(Metric::GpuTemp, value)));
    let session = Session {
        id: Uuid::from_u128(played.id),
        activity: Activity {
            kind: ActivityKind::Game,
            name: played.name.to_owned(),
            executable: format!("{}.exe", played.program),
            project: None,
        },
        started_at: played.start,
        ended_at: Some(played.start + Duration::minutes(played.minutes)),
        outcome: SessionOutcome::Ended,
        stats,
    };
    let mut detail = SessionDetail::new(played.program);
    detail.foreground_seconds = played.minutes.unsigned_abs() * 30;
    detail.program_version = Some(played.version.to_owned());
    SessionRecord { session, detail }
}

/// Three evenings of one game, a week apart. The temperature of the graphics card could be read in
/// the first two and not in the third.
pub fn orbit_evenings() -> Vec<Played> {
    vec![
        Played {
            id: 1,
            program: "orbit",
            name: ORBIT,
            start: datetime!(2026-03-02 20:00 UTC),
            minutes: 60,
            cpu: 40.0,
            gpu_temp: Some(60.0),
            version: "1.0",
        },
        Played {
            id: 2,
            program: "orbit",
            name: ORBIT,
            start: datetime!(2026-03-09 20:00 UTC),
            minutes: 30,
            cpu: 50.0,
            gpu_temp: Some(60.0),
            version: "1.1",
        },
        Played {
            id: 3,
            program: "orbit",
            name: ORBIT,
            start: datetime!(2026-03-16 20:00 UTC),
            minutes: 90,
            cpu: 60.0,
            gpu_temp: None,
            version: "1.1",
        },
    ]
}

/// A session of another program, with a series whose middle point was unavailable.
fn notes_session() -> SessionRecord {
    let mut record = session(&Played {
        id: 4,
        program: "notes",
        name: "Quiet Notes",
        start: datetime!(2026-03-03 09:00 UTC),
        minutes: 20,
        cpu: 5.0,
        gpu_temp: None,
        version: "3.2",
    });
    record.detail.series = Some(SessionSeries {
        start: datetime!(2026-03-03 09:00 UTC),
        interval_seconds: 10,
        tracks: vec![Track::new(
            Metric::GpuTemp,
            None,
            &[Some(61.0), None, Some(62.0)],
        )],
    });
    record
}

/// The summary of the second event has a comma, quotes and a line break: the things that break a
/// table of text when they are written without care.
pub const AWKWARD: &str = "fan curve, \"quiet\"\nsecond line";

fn events() -> Vec<Event> {
    let event = |key: &str, at, kind, severity, summary: &str| Event {
        key: key.to_owned(),
        at,
        kind,
        severity,
        source: "test".to_owned(),
        summary: summary.to_owned(),
        executable: None,
        session: None,
    };
    vec![
        event(
            "crash",
            datetime!(2026-03-02 20:30 UTC),
            EventKind::AppCrash,
            Severity::Error,
            "orbit.exe stopped working",
        ),
        event(
            "note",
            datetime!(2026-03-02 21:00 UTC),
            EventKind::Marker,
            Severity::Info,
            AWKWARD,
        ),
    ]
}

/// A reading every second from 20:10 on the first evening. The processor is always read; the
/// temperature of the graphics card fails every third time.
pub fn samples(count: u32) -> Vec<Sample> {
    (0..count)
        .map(|tick| {
            let mut readings = vec![Reading {
                metric: Metric::CpuUtil,
                label: None,
                value: 40.0 + f64::from(tick % 50),
            }];
            if tick % 3 != 2 {
                readings.push(Reading {
                    metric: Metric::GpuTemp,
                    label: None,
                    value: 60.0 + f64::from(tick % 20),
                });
            }
            Sample {
                at: datetime!(2026-03-02 20:10 UTC) + Duration::seconds(i64::from(tick)),
                readings,
            }
        })
        .collect()
}

/// How many readings of each kind `seed` stores.
pub const CPU_READINGS: usize = 30;
pub const GPU_READINGS: usize = 20;

/// Fills the database with everything the program reads: sessions, events, an inventory and
/// readings.
pub fn seed(home: &Home) {
    let mut store = home.store();
    for played in orbit_evenings() {
        store.record_session(&session(&played)).unwrap();
    }
    store.record_session(&notes_session()).unwrap();
    store.record_events(&events(), None).unwrap();
    let inventory = Inventory {
        memory_total_bytes: Some(17_179_869_184),
        ..Inventory::default()
    };
    let _ = store
        .record_inventory(datetime!(2026-03-02 19:00 UTC), &inventory)
        .unwrap();
    store.record_samples(&samples(30)).unwrap();
}
