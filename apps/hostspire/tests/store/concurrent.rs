//! Another process can read the database while the service writes it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::common::{TempDir, at, open, reading, sample};
use super::model::Metric;
use super::store::{Period, Store};

const ROLE: &str = "HOSTSPIRE_TEST_READER_DB";
const DONE: &str = "done";
const MINUTES: i64 = 300;

fn whole() -> Period {
    Period::new(at(0, 0, 0), at(24, 0, 0)).unwrap()
}

/// Runs in the reader process of the test below, and does nothing in an ordinary run.
#[test]
#[cfg_attr(miri, ignore)]
fn reader_process() {
    let Some(db) = std::env::var_os(ROLE).map(PathBuf::from) else {
        return; // an ordinary run of the test binary, not the reader
    };
    let done = db.with_file_name(DONE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last = 0;
    let mut reads = 0;
    loop {
        let finished = done.exists();
        let store =
            Store::open_read_only(&db).expect("a reader is never refused or blocked by the writer");
        let summary = store
            .summary(whole())
            .expect("a read sees a consistent committed state");
        assert!(
            summary.minutes >= last,
            "committed data disappeared: {} then {}",
            last,
            summary.minutes
        );
        // Each batch of the writer holds one reading per minute of a pair, so they are always seen together.
        let counts: Vec<u64> = summary
            .series
            .iter()
            .map(|series| series.stats.count)
            .collect();
        assert!(
            counts.windows(2).all(|pair| pair[0] == pair[1]),
            "a half-written batch was visible: {counts:?}"
        );
        last = summary.minutes;
        reads += 1;
        if finished {
            break;
        }
        assert!(Instant::now() < deadline, "the writer never finished");
    }
    println!("reader saw {last} minutes in {reads} reads");
    assert_eq!(last, MINUTES as u64);
}

fn spawn_reader(db: &Path) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{}::reader_process", module_name()),
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ROLE, db)
        .spawn()
        .unwrap()
}

/// The test name without the crate, which is how the harness is asked to run one test.
fn module_name() -> &'static str {
    module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, rest)| rest)
}

/// Catches a database that blocks another process, or shows it half of a batch, while the service writes.
#[test]
#[cfg_attr(miri, ignore)]
fn a_second_process_reads_while_the_service_writes() {
    let dir = TempDir::new("concurrent");
    let mut store = open(&dir);
    let mut reader = spawn_reader(&dir.db());

    // Commit one small batch per minute while the reader is busy.
    for minute in 0..MINUTES {
        let when = at(1, minute, 0);
        store
            .record_samples(&[sample(
                when,
                vec![
                    reading(Metric::CpuUtil, None, minute as f64),
                    reading(Metric::MemUsed, None, 1.0),
                ],
            )])
            .unwrap();
        if minute % 50 == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    std::fs::write(dir.path().join(DONE), "").unwrap();

    let status = reader.wait().unwrap();
    assert!(status.success(), "the reader process failed: {status}");
    let journal: String = rusqlite::Connection::open(dir.db())
        .unwrap()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal, "wal");
}
