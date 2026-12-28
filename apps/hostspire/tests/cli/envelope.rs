//! What every command prints, and where.

use serde_json::Value;

use super::common::{Home, ORBIT, seed};

fn assert_envelope(value: &Value, command: &str) {
    let fields = value.as_object().expect("the envelope is an object");
    let mut names: Vec<&str> = fields.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "command",
            "data",
            "generated_at",
            "hostspire",
            "notes",
            "schema"
        ],
        "fields of the envelope of `{command}`"
    );
    assert_eq!(value["command"], command);
    assert_eq!(value["schema"], 1);
    assert!(value["hostspire"].as_str().is_some_and(|v| !v.is_empty()));
    assert!(
        value["generated_at"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z')),
        "the time of the envelope is UTC"
    );
    assert!(
        value["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().all(Value::is_string))
    );
}

// Mistake caught: a command that prints anything but the envelope on stdout under --json, or one
// whose envelope has other fields than the rest, which breaks every script that reads them all.
#[test]
#[cfg_attr(miri, ignore)]
fn every_command_prints_the_same_envelope_and_nothing_else_on_stdout() {
    let home = Home::empty();
    seed(&home);
    let commands: [(&[&str], &str); 10] = [
        (&["status"], "status"),
        (&["sessions"], "sessions"),
        (&["sessions", "--app", ORBIT], "sessions"),
        (&["events", "--since", "2026-01-01"], "events"),
        (&["report"], "report"),
        (&["report", "--app", ORBIT], "report"),
        (&["export"], "export"),
        (&["config", "path"], "config path"),
        (&["config", "show"], "config show"),
        (&["sync", "status"], "sync status"),
    ];
    for (args, command) in commands {
        assert_envelope(&home.envelope(args), command);
    }
    assert_envelope(&home.envelope(&["sync", "preview"]), "sync preview");
}

// Mistake caught: guidance mixed into the result on stdout, so that `hostspire status | grep` finds
// the advice as data; or colour escapes reaching a pipe.
#[test]
#[cfg_attr(miri, ignore)]
fn text_results_go_to_stdout_and_guidance_goes_to_stderr_without_colour() {
    let home = Home::empty();

    let run = home.run(&["status"]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(
        run.stdout.contains("Service"),
        "the result is on stdout: {}",
        run.stdout
    );
    assert!(
        run.stderr.contains("hostspire service") || run.stderr.contains("hostspire run"),
        "the next step is on stderr: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("Nothing has been recorded"),
        "{}",
        run.stdout
    );
    assert!(!run.stdout.contains('\u{1b}') && !run.stderr.contains('\u{1b}'));
}

// Mistake caught: a command that fails when nothing was ever recorded, instead of saying so and
// naming what to do, which is what every first run looks like.
#[test]
#[cfg_attr(miri, ignore)]
fn with_nothing_recorded_the_commands_say_so_and_end_well() {
    let home = Home::empty();

    for args in [&["sessions"][..], &["events"], &["report"], &["export"]] {
        let envelope = home.envelope(args);
        assert!(
            envelope["notes"][0]
                .as_str()
                .is_some_and(|note| note.contains("hostspire")),
            "`{}` names a next step: {envelope}",
            args.join(" ")
        );
    }
    let status = home.envelope(&["status"]);
    assert_eq!(status["data"]["database"]["exists"], false);
    assert_eq!(status["data"]["daemon"]["running"], false);
}
