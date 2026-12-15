//! `setup` and the questions of the other commands. The program is run without a terminal, so it
//! must never ask: flags and `--yes` answer everything, and what is missing ends with code 2.

use std::fs;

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

    let second = home.envelope(&["setup", "--yes"]);

    assert_eq!(second["data"]["recording"], "on-request", "{second}");
    assert_eq!(second["data"]["automatic_updates"], true, "{second}");
    assert_eq!(config_of(&home)["updates"], "auto");
}

// Mistake caught: a person who stops sharing while the address stays in the configuration, so that
// the service goes on publishing; or settings that nobody asked about being lost with it.
#[test]
#[cfg_attr(miri, ignore)]
fn stopping_the_sharing_empties_the_address_and_leaves_the_other_settings() {
    let home = Home::empty();
    let file = home.config_file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "updates = \"off\"\n[sync]\nremote = \"https://example.com/data.git\"\ninclude_processes = true\n",
    )
    .unwrap();

    let done = home.envelope(&["setup", "--yes", "--record", "on-request", "--no-sync"]);

    assert_eq!(done["data"]["sharing"], "off", "{done}");
    let config = config_of(&home);
    assert_eq!(config["sync"]["remote"], "");
    assert_eq!(config["sync"]["include_processes"], true);
    assert_eq!(config["updates"], "off");
}

// Mistake caught: the address of the data repository, which names its owner, in the output that people
// paste when they ask for help, as text or as JSON; or no way left to read it.
#[test]
#[cfg_attr(miri, ignore)]
fn the_configuration_is_shown_without_the_address_unless_it_is_asked_for() {
    let home = Home::empty();
    let file = home.config_file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "[sync]\nremote = \"https://example.com/someone/data.git\"\n",
    )
    .unwrap();

    for args in [&["config", "show"][..], &["config", "show", "--json"]] {
        let run = home.run(args);
        assert_eq!(run.code, 0, "{}", run.stderr);
        assert!(!run.stdout.contains("someone"), "{}", run.stdout);
        assert!(!run.stderr.contains("someone"), "{}", run.stderr);
    }

    let run = home.run(&["config", "show", "--show-address"]);
    assert!(
        run.stdout.contains("https://example.com/someone/data.git"),
        "{}",
        run.stdout
    );
}

// Mistake caught: a command that lacks an answer failing with a code other than 2 or with a
// message that does not name what to write, or one that succeeds today starting to ask.
#[test]
#[cfg_attr(miri, ignore)]
fn a_command_that_lacks_an_answer_ends_with_code_2_and_names_it_where_nobody_can_answer() {
    let home = Home::empty();

    for (args, named) in [
        (&["mark"][..], "no text"),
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
