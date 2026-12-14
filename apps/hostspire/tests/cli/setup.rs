//! `setup` and the questions of the other commands. The program is run without a terminal, so it
//! must never ask: flags and `--yes` answer everything, and what is missing ends with code 2.

use super::common::Home;

fn config_of(home: &Home) -> serde_json::Value {
    home.envelope(&["config", "show"])["data"]["config"].clone()
}

// Mistake caught: a setup that guesses the answers it was not given, asks on an input that nobody
// reads, or names only the first missing flag, so that a script has to be fixed one run at a time.
#[test]
#[cfg_attr(miri, ignore)]
fn without_a_terminal_setup_asks_nothing_and_names_every_flag_it_lacks() {
    let home = Home::empty();

    for args in [
        &["setup"][..],
        &["setup", "--json"],
        &["setup", "--record", "always"],
    ] {
        let run = home.run(args);

        assert_eq!(run.code, 2, "`{}`: {}", args.join(" "), run.stderr);
        assert!(
            run.stdout.is_empty(),
            "`{}` printed {}",
            args.join(" "),
            run.stdout
        );
        for flag in ["--auto-update", "--no-sync", "--yes"] {
            assert!(
                run.stderr.contains(flag),
                "`{}` does not name {flag}: {}",
                args.join(" "),
                run.stderr
            );
        }
    }
    assert!(
        !home.config_file().exists(),
        "a setup that was refused wrote the configuration"
    );
}

// Mistake caught: flags that do not decide the setup, or a second run with --yes that starts again
// from the defaults and turns off what the first run chose, such as the automatic updates.
#[test]
#[cfg_attr(miri, ignore)]
fn flags_run_the_setup_and_a_second_run_with_yes_keeps_what_was_set() {
    let home = Home::empty();

    let first = home.envelope(&[
        "setup",
        "--record",
        "on-request",
        "--auto-update",
        "--no-sync",
    ]);

    assert_eq!(first["command"], "setup");
    assert_eq!(first["data"]["recording"], "on-request");
    assert!(first["data"]["service"].is_null(), "{first}");
    assert_eq!(first["data"]["sharing"], "off");
    assert_eq!(config_of(&home)["updates"], "auto");

    let second = home.envelope(&["setup", "--yes", "--record", "on-request"]);

    assert_eq!(second["data"]["automatic_updates"], true, "{second}");
    assert_eq!(config_of(&home)["updates"], "auto");
}

// Mistake caught: a command that lacks an answer failing with a code other than 2 or with a
// message that does not name what to write, or one that succeeds today starting to ask.
#[test]
#[cfg_attr(miri, ignore)]
fn a_command_that_lacks_an_answer_ends_with_code_2_and_names_it_where_nobody_can_answer() {
    let home = Home::empty();

    for (args, named) in [
        (&["mark"][..], "mark"),
        (&["sessions", "--machine"], "--machine"),
        (&["events", "--machine"], "--machine"),
        (&["sync", "pull"], "--all"),
    ] {
        let run = home.run(args);

        assert_eq!(run.code, 2, "`{}`: {}", args.join(" "), run.stderr);
        assert!(run.stdout.is_empty(), "{}", run.stdout);
        assert!(
            run.stderr.contains(named),
            "`{}` does not name {named}: {}",
            args.join(" "),
            run.stderr
        );
    }

    let marked = home.run(&["mark", "Curve Optimizer -5"]);

    assert_eq!(marked.code, 0, "{}", marked.stderr);
}
