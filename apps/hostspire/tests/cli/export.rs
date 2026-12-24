//! `export`: everything stored, as JSON or CSV, without losing or inventing a row.

use std::io::Read;
use std::process::Stdio;

use serde_json::Value;

use super::common::{AWKWARD, CPU_READINGS, GPU_READINGS, Home, ORBIT, samples, seed};
use super::model::Metric;

/// The columns of the CSV, as documented.
const COLUMNS: [&str; 26] = [
    "item",
    "time_utc",
    "end_utc",
    "session",
    "program",
    "name",
    "kind",
    "state",
    "executable",
    "project",
    "foreground_seconds",
    "program_version",
    "driver_version",
    "system_version",
    "metric",
    "label",
    "unit",
    "value",
    "count",
    "sum",
    "min",
    "max",
    "p05",
    "p95",
    "severity",
    "source",
    "text",
];

/// The place of a column in a row.
fn column(name: &str) -> usize {
    COLUMNS.iter().position(|known| *known == name).unwrap()
}

/// Reads CSV with quoted values, which may hold commas, quotes and line breaks.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, _) => cell.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut cell)),
            (false, '\n') => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            (false, _) => cell.push(c),
        }
    }
    assert!(
        !quoted && cell.is_empty() && row.is_empty(),
        "the text ends inside a row"
    );
    rows
}

fn items(envelope: &Value) -> &[Value] {
    envelope["data"]
        .as_array()
        .expect("the data of an export is an array")
}

/// How many items of a kind there are, of one metric when it is named.
fn count(rows: &[Value], item: &str, metric: Option<Metric>) -> usize {
    rows.iter()
        .filter(|row| row["item"] == item)
        .filter(|row| metric.is_none_or(|metric| row["metric"] == metric.name()))
        .count()
}

// Mistake caught: an export that loses a stored row, repeats one, or writes a reading that was never
// taken (the unavailable temperature as 0), which makes the data untrustworthy at its source.
#[test]
#[cfg_attr(miri, ignore)]
fn the_json_export_has_every_stored_item_once_and_no_invented_readings() {
    let home = Home::empty();
    seed(&home);

    let envelope = home.envelope(&["export"]);

    let rows = items(&envelope);
    assert_eq!(count(rows, "reading", Some(Metric::CpuUtil)), CPU_READINGS);
    assert_eq!(count(rows, "reading", Some(Metric::GpuTemp)), GPU_READINGS);
    assert_eq!(count(rows, "session", None), 4);
    assert_eq!(count(rows, "event", None), 2);
    assert_eq!(count(rows, "inventory", None), 1);
    assert!(
        count(rows, "minute", None) > 0,
        "the minutes are exported too"
    );
    for row in rows.iter().filter(|row| row["item"] == "reading") {
        let value = row["value"].as_f64().expect("a reading has a number");
        assert!(value >= 40.0, "no reading is zero: {row}");
        assert!(row["unit"].is_string(), "{row}");
        assert!(
            row["at"].as_str().is_some_and(|at| at.ends_with('Z')),
            "{row}"
        );
    }
}

// Mistake caught: CSV that shifts columns when a text holds a comma, quote or line break; column
// names that differ from the documented ones; or an unavailable point written as a value.
#[test]
#[cfg_attr(miri, ignore)]
fn the_csv_export_has_the_documented_columns_and_survives_awkward_text() {
    let home = Home::empty();
    seed(&home);

    let run = home.run(&["export", "--format", "csv"]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    let rows = parse_csv(&run.stdout);
    assert_eq!(rows[0], COLUMNS, "the header");
    assert!(
        rows.iter().all(|row| row.len() == COLUMNS.len()),
        "every row has every column"
    );
    let body = &rows[1..];
    let of = |item: &str| body.iter().filter(|row| row[0] == item).collect::<Vec<_>>();
    assert_eq!(of("reading").len(), CPU_READINGS + GPU_READINGS);
    assert_eq!(of("session").len(), 4);
    let events = of("event");
    assert_eq!(events.len(), 2);
    assert!(
        events.iter().any(|row| row[column("text")] == AWKWARD),
        "the awkward text comes back exactly: {events:?}"
    );

    let points = of("session_point");
    assert_eq!(points.len(), 3, "one row for each point of the series");
    assert_eq!(points[1][column("state")], "unavailable");
    assert_eq!(
        points[1][column("value")],
        "",
        "an unavailable point has no value, not 0"
    );
    let first: f64 = points[0][column("value")].parse().unwrap();
    assert!((first - 61.0).abs() < 1e-6, "{first}");

    let memory = of("inventory")
        .into_iter()
        .find(|row| row[column("name")] == "memory_total_bytes")
        .expect("the memory of the machine");
    assert_eq!(memory[column("text")], "17179869184");
}

// Mistake caught: a filter that exports another program's rows or another metric's readings, or a
// period that is ignored.
#[test]
#[cfg_attr(miri, ignore)]
fn the_export_can_be_limited_to_a_program_a_metric_or_a_period() {
    let home = Home::empty();
    seed(&home);

    let program = home.envelope(&["export", "--app", ORBIT]);
    let rows = items(&program);
    assert_eq!(count(rows, "session", None), 3);
    assert_eq!(
        count(rows, "reading", None),
        0,
        "readings belong to the machine, not a program"
    );

    let metric = home.envelope(&["export", "--metric", Metric::GpuTemp.name()]);
    let rows = items(&metric);
    assert_eq!(count(rows, "reading", Some(Metric::GpuTemp)), GPU_READINGS);
    assert_eq!(count(rows, "reading", Some(Metric::CpuUtil)), 0);

    let period = home.envelope(&["export", "--since", "2026-03-08", "--until", "2026-03-12"]);
    let rows = items(&period);
    assert_eq!(
        count(rows, "session", None),
        1,
        "only the evening of 9 March"
    );
    assert_eq!(count(rows, "event", None), 0);
}

// Mistake caught: a reader that closes the pipe, as `head` does, making the program print an error
// or end with a failure code.
#[test]
#[cfg_attr(miri, ignore)]
fn a_reader_that_closes_the_pipe_early_ends_the_export_quietly() {
    let home = Home::empty();
    home.store().record_samples(&samples(3000)).unwrap();
    let mut child = home
        .command(&["export"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut start = [0_u8; 64];
    stdout.read_exact(&mut start).unwrap();
    drop(stdout);

    let output = child.wait_with_output().unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
