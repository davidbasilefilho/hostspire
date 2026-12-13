//! How the program ends when it cannot do what was asked.

use std::fs;

use super::common::{Home, ORBIT, seed};

// Mistake caught: a mistake in the command line ending with the code of a failure, or with a panic
// for a time that no calendar holds, or leaving a half-written result on stdout, so that a script
// cannot tell a typo from a broken machine; or a count of none and an empty name being taken, which
// look like an empty history and like every program.
#[test]
#[cfg_attr(miri, ignore)]
fn a_mistake_in_the_command_line_ends_with_code_2_and_prints_nothing_on_stdout() {
    let home = Home::empty();

    for args in [
        &["sessions", "--since", "last tuesday-ish"][..],
        &["sessions", "--since", "99999999d"],
        &["events", "--since", "9999-12-31"],
        &["report", "--around", "9998-12-31", "--window", "7d"],
        &["sessions", "--limit", "0"],
        &["sessions", "--app", ""],
        &["status", "--no-such-flag"],
        &["export", "--format", "csv", "--json"],
        &["export", "--metric", "no.such.metric"],
        &["sync", "setup"],
        &["sync", "setup", "http://example.com/data.git"],
    ] {
        let run = home.run(args);

        assert_eq!(run.code, 2, "`{}`: {}", args.join(" "), run.stderr);
        assert!(
            run.stdout.is_empty(),
            "`{}` printed {}",
            args.join(" "),
            run.stdout
        );
        assert!(
            !run.stderr.trim().is_empty() && !run.stderr.contains("panicked"),
            "`{}` says: {}",
            args.join(" "),
            run.stderr
        );
    }
}

// Mistake caught: an unknown program or a wrong machine being reported as an empty result with code
// 0, which hides a misspelt name; or the error not saying which names exist.
#[test]
#[cfg_attr(miri, ignore)]
fn an_unknown_program_ends_with_code_1_and_lists_the_known_ones() {
    let home = Home::empty();
    seed(&home);

    let run = home.run(&["sessions", "--app", "no such game"]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert!(
        run.stderr.contains(ORBIT),
        "the known programs are named: {}",
        run.stderr
    );

    let run = home.run(&["sessions", "--machine", "not-an-id"]);

    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(
        run.stderr.contains("hostspire sync"),
        "the next step is named: {}",
        run.stderr
    );
}

// Mistake caught: a configuration that cannot be read being ignored in favour of the defaults, which
// would record with settings the person did not choose; or ending with a code that is not 3.
#[test]
#[cfg_attr(miri, ignore)]
fn a_configuration_that_cannot_be_used_ends_with_code_3_and_names_the_key() {
    let home = Home::empty();
    let file = home.config_file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "[sampling]\ninterval_seconds = 0\n").unwrap();

    let run = home.run(&["config", "show"]);

    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert!(run.stderr.contains("interval_seconds"), "{}", run.stderr);
}

// Mistake caught: a database that is not one being treated as empty, which would hide a damaged
// history behind "nothing recorded"; or ending with a code that is not 5.
#[test]
#[cfg_attr(miri, ignore)]
fn a_database_that_cannot_be_used_ends_with_code_5() {
    let home = Home::empty();
    let dir = home.data_dir();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("hostspire.db"),
        "this is text, not a database ".repeat(40),
    )
    .unwrap();

    for args in [&["events"][..], &["sessions"], &["export"]] {
        let run = home.run(args);

        assert_eq!(run.code, 5, "`{}`: {}", args.join(" "), run.stderr);
        assert!(
            run.stdout.is_empty(),
            "`{}` printed {}",
            args.join(" "),
            run.stdout
        );
    }
}
