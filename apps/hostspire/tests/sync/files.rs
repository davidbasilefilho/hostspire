//! The plain JSON file of one hour.

use time::Duration;

use super::common::START;
use super::model::{HourDocument, Metric, MinuteRollup, SYNC_FORMAT, SeriesStats, Stats, Uuid};
use super::sync::HourFile;

fn series(metric: Metric, label: Option<&str>, sum: f64, p95: Option<f64>) -> SeriesStats {
    SeriesStats {
        metric,
        label: label.map(str::to_owned),
        stats: Stats {
            count: 60,
            sum,
            min: 0.1,
            max: 99.9,
        },
        p05: None,
        p95,
        foreground: None,
    }
}

#[test]
fn an_hour_file_is_readable_and_reads_back_exactly() {
    // Catches a number that changes when written and read, a column that slips when a minute has no
    // data, a series that is not on a line of its own, and a time or a metric that is not readable.
    let machine = Uuid::new_v4();
    let minute = |at: i64| START + Duration::minutes(at);
    let file = HourFile {
        revision: 0,
        document: HourDocument {
            format: SYNC_FORMAT,
            machine,
            hour: START,
            minutes: vec![
                MinuteRollup {
                    minute: minute(0),
                    series: vec![
                        series(Metric::CpuCoreUtil, Some("0"), 3012.5, Some(97.5)),
                        series(Metric::CpuUtil, None, 0.1 + 0.2, None),
                        series(Metric::MemUsed, None, 17_179_869_184.0, None),
                    ],
                },
                MinuteRollup {
                    minute: minute(1),
                    series: vec![series(Metric::CpuUtil, None, 1.0e-3, None)],
                },
                MinuteRollup {
                    minute: minute(3),
                    series: vec![
                        series(Metric::CpuCoreUtil, Some("0"), 0.7, Some(0.7)),
                        series(Metric::CpuUtil, None, 5999.999, None),
                    ],
                },
            ],
            sessions: Vec::new(),
            events: Vec::new(),
        },
        session_details: vec![serde_json::json!({"program": "game:100", "foreground_seconds": 42})],
    };

    let bytes = file.encode().unwrap();
    assert_eq!(HourFile::decode(0, &bytes).unwrap(), file);

    let text = String::from_utf8(bytes).unwrap();
    assert!(
        text.contains("\"hour\": \"2026-03-02T00:00:00Z\""),
        "{text}"
    );
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("{\"metric\""))
        .collect();
    assert_eq!(lines.len(), 3, "one line for each series:\n{text}");
    assert!(lines[1].starts_with("{\"metric\":\"cpu.util\",\"start\":\"2026-03-02T00:00:00Z\""));
    assert!(
        lines[1].contains("\"count\":[60,60,null,60]"),
        "{}",
        lines[1]
    );
    assert!(lines[1].contains("0.30000000000000004"), "{}", lines[1]);
}
