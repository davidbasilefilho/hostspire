//! The configuration file: what a missing file, a misspelt key and a value out of range do.

use hostspire::config::{Config, ConfigError};
use hostspire::paths::Paths;

// Mistake caught: a typo in a key being ignored, so that the setting silently stays at its
// default, or an error that does not say which key was meant.
#[test]
fn a_key_that_does_not_exist_is_refused_with_the_closest_one_that_does() {
    match Config::parse("[sampling]\ninterval_secs = 5\n") {
        Err(ConfigError::UnknownKey { key, suggestion }) => {
            assert_eq!(key, "sampling.interval_secs");
            assert_eq!(suggestion.as_deref(), Some("sampling.interval_seconds"));
        }
        other => panic!("expected an unknown key, got {other:?}"),
    }
    match Config::parse("update = \"auto\"\n") {
        Err(ConfigError::UnknownKey { key, suggestion }) => {
            assert_eq!(key, "update");
            assert_eq!(suggestion.as_deref(), Some("updates"));
        }
        other => panic!("expected an unknown key, got {other:?}"),
    }
}

// Mistake caught: a first start without a configuration file failing instead of starting with
// the defaults.
#[test]
#[cfg_attr(miri, ignore)]
fn without_a_file_the_defaults_apply() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    assert!(!paths.config_file().exists());

    let config = Config::load(&paths).unwrap();

    assert_eq!(config, Config::default());
}

// Mistake caught: a value the scheduler cannot work with reaching it, such as an interval of zero
// seconds, instead of being refused where the person can read why.
#[test]
fn a_value_the_service_cannot_work_with_is_refused_with_its_key() {
    match Config::parse("[sampling]\ninterval_seconds = 0\n") {
        Err(ConfigError::Invalid { key, .. }) => assert_eq!(key, "sampling.interval_seconds"),
        other => panic!("expected an invalid value, got {other:?}"),
    }
}

// Mistake caught: "keep for ever" written as the largest number, which reaches past the dates the
// store can name and makes every packing panic.
#[test]
fn a_retention_past_a_hundred_years_is_refused_and_a_hundred_years_is_not() {
    for key in ["raw_days", "rollup_days"] {
        match Config::parse(&format!("[storage]\n{key} = 4294967295\n")) {
            Err(ConfigError::Invalid { key: refused, .. }) => {
                assert_eq!(refused, format!("storage.{key}"));
            }
            other => panic!("expected an invalid value, got {other:?}"),
        }
        assert!(Config::parse(&format!("[storage]\n{key} = 36500\n")).is_ok());
    }
}
