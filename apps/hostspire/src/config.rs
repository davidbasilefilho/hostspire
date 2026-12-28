//! The configuration: one TOML file where every key has a default and a documentation.
//!
//! A missing file means the defaults. A key that does not exist is an error that names the closest
//! one that does, because a misspelt key silently ignored is a setting that never takes effect.
//! [`Config::to_toml`] writes every key with its documentation, which is what `config show`
//! prints and what the service writes when `service install --auto-update` changes a setting.
//!
//! The list of keys and their documentation is one table, `SECTIONS`, which both writing and the
//! detection of unknown keys read; a test checks that it names exactly the keys of
//! [`Config`].

use std::io;
use std::time::Duration;

use hostspire_platform::SamplerConfig;
use serde::{Deserialize, Serialize};

use crate::collect::{ActivityConfig, CollectorConfig, Rule, Rules};
use crate::model::ActivityKind;
use crate::paths::Paths;
use crate::store::RetentionPolicy;

/// What the service does about new versions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    /// Never looks for a new version. A newer installed command is still noticed.
    Off,
    /// Looks once a day and only reports a new version in `hostspire status`.
    #[default]
    Notify,
    /// Looks once a day and installs a new stable release with `cargo binstall` when no game or
    /// build is running, if hostspire was installed that way.
    Auto,
}

/// How much the service writes in its log files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Only what failed.
    Error,
    /// What failed and what is unusual.
    Warn,
    /// What the service does: starts, stops, updates and failures.
    #[default]
    Info,
    /// What it does in detail.
    Debug,
    /// Everything.
    Trace,
}

/// What a rule does with its executables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    /// The executables are never recorded.
    #[default]
    Exclude,
    /// The executables are recorded as one program.
    Program,
}

/// The category of a program recorded by a rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleCategory {
    /// A game.
    Game,
    /// A build.
    Build,
    /// Any other application.
    #[default]
    App,
}

/// How often the machine is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SamplingSettings {
    /// Seconds between two readings of the machine. The default is 2.
    pub interval_seconds: u32,
    /// Seconds between two readings of the free space of the volumes. The default is 60.
    pub disk_space_interval_seconds: u32,
    /// How many of the biggest users of CPU, memory and GPU each reading records. The default
    /// is 8.
    pub top_processes: u32,
}

impl Default for SamplingSettings {
    fn default() -> Self {
        SamplingSettings {
            interval_seconds: 2,
            disk_space_interval_seconds: 60,
            top_processes: 8,
        }
    }
}

/// When a program counts as something the person is doing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivitySettings {
    /// Foreground time that makes a program substantial, in seconds. The default is 60.
    pub use_seconds: f64,
    /// The span in which that foreground time must fall, in seconds. The default is 300.
    pub use_window_seconds: f64,
    /// The share of the machine's CPU that counts as work, in percent. The default is 10.
    pub work_cpu_percent: f64,
    /// The share of the GPU that counts as work, in percent. The default is 15.
    pub work_gpu_percent: f64,
    /// How long that share must last to count, in seconds. The default is 30.
    pub work_seconds: f64,
    /// The share of the machine's CPU that counts as work for a build, in percent. The default
    /// is 2.
    pub build_cpu_percent: f64,
    /// How long a build must keep that share to count, in seconds. The default is 5.
    pub build_seconds: f64,
    /// How long a session tolerates its program being gone, in seconds. The default is 15.
    pub grace_seconds: f64,
    /// The same for a program that stays open in the background, in seconds. The default is 300.
    pub background_grace_seconds: f64,
}

impl Default for ActivitySettings {
    fn default() -> Self {
        let defaults = ActivityConfig::default();
        ActivitySettings {
            use_seconds: defaults.use_seconds,
            use_window_seconds: defaults.use_window_seconds,
            work_cpu_percent: defaults.work_cpu_percent,
            work_gpu_percent: defaults.work_gpu_percent,
            work_seconds: defaults.work_seconds,
            build_cpu_percent: defaults.build_cpu_percent,
            build_seconds: defaults.build_seconds,
            grace_seconds: defaults.grace_seconds,
            background_grace_seconds: defaults.background_grace_seconds,
        }
    }
}

/// How long data is kept and how often it is packed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageSettings {
    /// Days that raw readings are kept, at most 36 500. The default is 7.
    pub raw_days: u32,
    /// Days that minute rollups are kept, at most 36 500. The default is 400.
    pub rollup_days: u32,
    /// Minutes between two packings of finished hours. The default is 10.
    pub pack_interval_minutes: u32,
}

impl Default for StorageSettings {
    fn default() -> Self {
        StorageSettings {
            raw_days: 7,
            rollup_days: 400,
            pack_interval_minutes: 10,
        }
    }
}

/// How often the system logs are read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StabilitySettings {
    /// Minutes between two readings of the system logs. The default is 5.
    pub interval_minutes: u32,
}

impl Default for StabilitySettings {
    fn default() -> Self {
        StabilitySettings {
            interval_minutes: 5,
        }
    }
}

/// How often the hardware and software of the machine are read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InventorySettings {
    /// Hours between two readings of the inventory. The default is 6.
    pub interval_hours: u32,
}

impl Default for InventorySettings {
    fn default() -> Self {
        InventorySettings { interval_hours: 6 }
    }
}

/// How this machine shares its data with the others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncSettings {
    /// The address of the data repository. Empty, the default, keeps everything on this machine.
    pub remote: String,
    /// Minutes between two synchronisations. The default is 15.
    pub interval_minutes: u32,
    /// The name other machines show for this one. Empty, the default, gives a generated name.
    pub machine_name: String,
    /// Whether per-executable readings outside sessions are shared. The default is false.
    pub include_processes: bool,
    /// Whether the project names of build sessions are shared. The default is false.
    pub include_projects: bool,
}

impl Default for SyncSettings {
    fn default() -> Self {
        SyncSettings {
            remote: String::new(),
            interval_minutes: 15,
            machine_name: String::new(),
            include_processes: false,
            include_projects: false,
        }
    }
}

/// The log files of the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingSettings {
    /// How much is written. The default is `info`.
    pub level: LogLevel,
    /// Days of log files kept. The default is 7.
    pub keep_days: u32,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        LoggingSettings {
            level: LogLevel::Info,
            keep_days: 7,
        }
    }
}

/// A rule about executables. The first rule that names an executable applies.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleSettings {
    /// File names without the extension, such as `game` for `game.exe`; case is ignored.
    pub executables: Vec<String>,
    /// What to do with them.
    pub action: RuleAction,
    /// The name of the program, for [`RuleAction::Program`].
    pub name: String,
    /// The category of the program, for [`RuleAction::Program`].
    pub category: RuleCategory,
}

/// Everything the service and the command line can be told in the configuration file.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// What the service does about new versions.
    pub updates: UpdateMode,
    /// How often the machine is read.
    pub sampling: SamplingSettings,
    /// When a program counts as something the person is doing.
    pub activity: ActivitySettings,
    /// How long data is kept.
    pub storage: StorageSettings,
    /// How often the system logs are read.
    pub stability: StabilitySettings,
    /// How often the inventory is read.
    pub inventory: InventorySettings,
    /// How this machine shares its data.
    pub sync: SyncSettings,
    /// The log files.
    pub logging: LoggingSettings,
    /// Rules about executables.
    pub rules: Vec<RuleSettings>,
}

/// Why the configuration cannot be used. Every message says what is wrong and what to do.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file exists and cannot be read.
    #[error("the configuration file cannot be read: {0}; check that it is a file you can read")]
    Read(#[source] io::Error),
    /// The text is not TOML.
    #[error("the configuration is not valid TOML{}: {message}; fix it and try again", at_line(.line))]
    Syntax {
        /// The line of the problem, when the parser says.
        line: Option<usize>,
        /// What the parser found, without the text around it.
        message: String,
    },
    /// A key that does not exist.
    #[error("the configuration has an unknown key `{key}`{}; fix the spelling or remove it", did_you_mean(.suggestion))]
    UnknownKey {
        /// The key as written, with its section: `sampling.interval_secs`.
        key: String,
        /// The closest key that exists, when one is close.
        suggestion: Option<String>,
    },
    /// A value of the wrong kind or an unknown name.
    #[error(
        "the configuration has a value that cannot be used: {0}; see `hostspire config show` for the keys and their values"
    )]
    Type(String),
    /// A value outside what the service can work with.
    #[error("the configuration key `{key}` {problem}; change it and try again")]
    Invalid {
        /// The key, with its section.
        key: String,
        /// What is wrong with it.
        problem: &'static str,
    },
    /// The configuration cannot be written as TOML.
    #[error("the configuration cannot be written: {0}")]
    Write(String),
}

fn at_line(line: &Option<usize>) -> String {
    line.map(|line| format!(" (line {line})"))
        .unwrap_or_default()
}

fn did_you_mean(suggestion: &Option<String>) -> String {
    suggestion
        .as_ref()
        .map(|key| format!(", did you mean `{key}`?"))
        .unwrap_or_default()
}

/// One key of the file: its name and what it does.
struct Key {
    name: &'static str,
    doc: &'static str,
}

/// One `[section]` of the file.
struct Section {
    name: &'static str,
    doc: &'static str,
    keys: &'static [Key],
}

/// The most days that data may be kept: a hundred years.
const MOST_DAYS: u32 = 36_500;

const HEADER: &str = "hostspire configuration. Every key is shown with its default; remove a key to get the default.\nThe service reads this file when it starts.";

const ROOT: &[Key] = &[Key {
    name: "updates",
    doc: "What the service does about new versions.\n`off` never looks, `notify` reports a new version in `hostspire status`,\n`auto` installs new stable releases with `cargo binstall` when no game or build is running.",
}];

const SECTIONS: &[Section] = &[
    Section {
        name: "sampling",
        doc: "How often the machine is read.",
        keys: &[
            Key {
                name: "interval_seconds",
                doc: "Seconds between two readings of the machine.",
            },
            Key {
                name: "disk_space_interval_seconds",
                doc: "Seconds between two readings of the free space of the volumes.",
            },
            Key {
                name: "top_processes",
                doc: "How many of the biggest users of CPU, memory and GPU each reading records.",
            },
        ],
    },
    Section {
        name: "activity",
        doc: "When a program counts as something you are doing.",
        keys: &[
            Key {
                name: "use_seconds",
                doc: "Foreground time that makes a program substantial, in seconds.",
            },
            Key {
                name: "use_window_seconds",
                doc: "The span in which that foreground time must fall, in seconds.",
            },
            Key {
                name: "work_cpu_percent",
                doc: "The share of the machine's CPU that counts as work, in percent.",
            },
            Key {
                name: "work_gpu_percent",
                doc: "The share of the GPU that counts as work, in percent.",
            },
            Key {
                name: "work_seconds",
                doc: "How long that share must last to count, in seconds.",
            },
            Key {
                name: "build_cpu_percent",
                doc: "The share of the machine's CPU that counts as work for a build, in percent.",
            },
            Key {
                name: "build_seconds",
                doc: "How long a build must keep that share to count, in seconds.",
            },
            Key {
                name: "grace_seconds",
                doc: "How long a session tolerates its program being gone, in seconds.",
            },
            Key {
                name: "background_grace_seconds",
                doc: "The same for a program that stays open in the background, in seconds.",
            },
        ],
    },
    Section {
        name: "storage",
        doc: "How long data is kept. Sessions, events and inventories are kept for ever.",
        keys: &[
            Key {
                name: "raw_days",
                doc: "Days that raw readings are kept.",
            },
            Key {
                name: "rollup_days",
                doc: "Days that minute rollups are kept.",
            },
            Key {
                name: "pack_interval_minutes",
                doc: "Minutes between two packings of finished hours, which also deletes what is older than the above.",
            },
        ],
    },
    Section {
        name: "stability",
        doc: "Crashes, hardware errors and resets, read from the system logs.",
        keys: &[Key {
            name: "interval_minutes",
            doc: "Minutes between two readings of the system logs.",
        }],
    },
    Section {
        name: "inventory",
        doc: "The hardware and software of this machine. It is stored only when it changed.",
        keys: &[Key {
            name: "interval_hours",
            doc: "Hours between two readings of the inventory.",
        }],
    },
    Section {
        name: "sync",
        doc: "Sharing data with your other machines through a Git repository.",
        keys: &[
            Key {
                name: "remote",
                doc: "The address of the data repository. Empty keeps everything on this machine.",
            },
            Key {
                name: "interval_minutes",
                doc: "Minutes between two synchronisations.",
            },
            Key {
                name: "machine_name",
                doc: "The name other machines show for this one. Empty gives a generated name.",
            },
            Key {
                name: "include_processes",
                doc: "Whether per-executable readings outside sessions are shared.",
            },
            Key {
                name: "include_projects",
                doc: "Whether the project names of build sessions are shared.",
            },
        ],
    },
    Section {
        name: "logging",
        doc: "The log files of the service.",
        keys: &[
            Key {
                name: "level",
                doc: "`error`, `warn`, `info`, `debug` or `trace`.",
            },
            Key {
                name: "keep_days",
                doc: "Days of log files kept.",
            },
        ],
    },
];

const RULES: &str = "rules";

const RULES_DOC: &str = "Rules about executables. The first rule that names an executable applies.";

const RULE_KEYS: &[Key] = &[
    Key {
        name: "executables",
        doc: "File names without the extension, such as `game` for `game.exe`; case is ignored.",
    },
    Key {
        name: "action",
        doc: "`exclude` never records them; `program` records them as one program.",
    },
    Key {
        name: "name",
        doc: "The name of the program, for `program`.",
    },
    Key {
        name: "category",
        doc: "`game`, `build` or `app`, for `program`.",
    },
];

const RULES_EXAMPLE: &str = "# [[rules]]\n# executables = [\"launcher\"]\n# action = \"exclude\"\n";

impl Config {
    /// The configuration of the user: the file when there is one, the defaults when there is not.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Read`] when the file exists and cannot be read, and what [`Config::parse`]
    /// returns for its text.
    pub fn load(paths: &Paths) -> Result<Config, ConfigError> {
        match std::fs::read_to_string(paths.config_file()) {
            Ok(text) => Config::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(error) => Err(ConfigError::Read(error)),
        }
    }

    /// The configuration that `text` says. A key it leaves out has its default.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Syntax`] when the text is not TOML, [`ConfigError::UnknownKey`] for a key that
    /// does not exist, [`ConfigError::Type`] for a value of the wrong kind and
    /// [`ConfigError::Invalid`] for one the service cannot work with.
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
            let line = error.span().map(|span| {
                1 + text
                    .as_bytes()
                    .iter()
                    .take(span.start)
                    .filter(|byte| **byte == b'\n')
                    .count()
            });
            ConfigError::Syntax {
                line,
                message: error.message().to_owned(),
            }
        })?;
        if let Some(error) = unknown_key(&table) {
            return Err(error);
        }
        let mut config: Config = table
            .try_into()
            .map_err(|error: toml::de::Error| ConfigError::Type(error.message().to_owned()))?;
        // Nothing but spaces is no address, for every reader of it.
        config.sync.remote = config.sync.remote.trim().to_owned();
        config.validate()?;
        Ok(config)
    }

    /// The configuration as a TOML file: every key with its value and its documentation.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Write`] when a value cannot be written, which does not happen for a
    /// configuration that [`Config::parse`] accepted.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        let table =
            toml::Table::try_from(self).map_err(|error| ConfigError::Write(error.to_string()))?;
        let mut out = String::new();
        push_comment(&mut out, HEADER);
        for key in ROOT {
            out.push('\n');
            push_key(&mut out, key, table.get(key.name));
        }
        for section in SECTIONS {
            out.push('\n');
            push_comment(&mut out, section.doc);
            out.push_str(&format!("[{}]\n", section.name));
            let values = table.get(section.name).and_then(toml::Value::as_table);
            for key in section.keys {
                push_key(
                    &mut out,
                    key,
                    values.and_then(|values| values.get(key.name)),
                );
            }
        }
        out.push('\n');
        push_comment(&mut out, RULES_DOC);
        match table.get(RULES).and_then(toml::Value::as_array) {
            Some(rules) if !rules.is_empty() => {
                for rule in rules {
                    out.push_str("[[rules]]\n");
                    for key in RULE_KEYS {
                        let value = rule.as_table().and_then(|rule| rule.get(key.name));
                        push_key(&mut out, key, value);
                    }
                    out.push('\n');
                }
            }
            _ => {
                for key in RULE_KEYS {
                    push_comment(&mut out, &format!("{}: {}", key.name, key.doc));
                }
                out.push_str(RULES_EXAMPLE);
            }
        }
        Ok(out)
    }

    /// How the collector is set up by this configuration.
    #[must_use]
    pub fn collector_config(&self) -> CollectorConfig {
        let activity = ActivityConfig {
            use_seconds: self.activity.use_seconds,
            use_window_seconds: self.activity.use_window_seconds,
            work_cpu_percent: self.activity.work_cpu_percent,
            work_gpu_percent: self.activity.work_gpu_percent,
            work_seconds: self.activity.work_seconds,
            build_cpu_percent: self.activity.build_cpu_percent,
            build_seconds: self.activity.build_seconds,
            grace_seconds: self.activity.grace_seconds,
            background_grace_seconds: self.activity.background_grace_seconds,
            ..ActivityConfig::default()
        };
        let rules = self
            .rules
            .iter()
            .map(|rule| {
                let executables: Vec<&str> = rule.executables.iter().map(String::as_str).collect();
                match rule.action {
                    RuleAction::Exclude => Rule::exclude(&executables),
                    RuleAction::Program => {
                        let kind = match rule.category {
                            RuleCategory::Game => ActivityKind::Game,
                            RuleCategory::Build => ActivityKind::Build,
                            RuleCategory::App => ActivityKind::App,
                        };
                        Rule::program(&executables, &rule.name, kind)
                    }
                }
            })
            .collect();
        CollectorConfig {
            activity,
            rules: Rules::new(rules),
            top_processes: usize::try_from(self.sampling.top_processes).unwrap_or(usize::MAX),
            sampler: SamplerConfig {
                slow_interval: Duration::from_secs(u64::from(
                    self.sampling.disk_space_interval_seconds,
                )),
                ..SamplerConfig::default()
            },
            ..CollectorConfig::default()
        }
    }

    /// How long the store keeps what it holds.
    #[must_use]
    pub fn retention(&self) -> RetentionPolicy {
        RetentionPolicy {
            raw: time::Duration::days(i64::from(self.storage.raw_days)),
            rollups: time::Duration::days(i64::from(self.storage.rollup_days)),
        }
    }

    /// Checks what the types do not: that each number is one the service can work with.
    fn validate(&self) -> Result<(), ConfigError> {
        let positive = |key: &str, value: u32| -> Result<(), ConfigError> {
            if value == 0 {
                return Err(ConfigError::Invalid {
                    key: key.to_owned(),
                    problem: "must be at least 1",
                });
            }
            Ok(())
        };
        let seconds = |key: &str, value: f64| -> Result<(), ConfigError> {
            let usable = value.is_finite() && value > 0.0;
            if usable {
                return Ok(());
            }
            Err(ConfigError::Invalid {
                key: key.to_owned(),
                problem: "must be a number above 0",
            })
        };
        let percent = |key: &str, value: f64| -> Result<(), ConfigError> {
            let usable = value.is_finite() && value > 0.0 && value <= 100.0;
            if usable {
                return Ok(());
            }
            Err(ConfigError::Invalid {
                key: key.to_owned(),
                problem: "must be a percentage above 0 and at most 100",
            })
        };
        positive("sampling.interval_seconds", self.sampling.interval_seconds)?;
        positive(
            "sampling.disk_space_interval_seconds",
            self.sampling.disk_space_interval_seconds,
        )?;
        let activity = &self.activity;
        seconds("activity.use_seconds", activity.use_seconds)?;
        seconds("activity.use_window_seconds", activity.use_window_seconds)?;
        percent("activity.work_cpu_percent", activity.work_cpu_percent)?;
        percent("activity.work_gpu_percent", activity.work_gpu_percent)?;
        seconds("activity.work_seconds", activity.work_seconds)?;
        percent("activity.build_cpu_percent", activity.build_cpu_percent)?;
        seconds("activity.build_seconds", activity.build_seconds)?;
        seconds("activity.grace_seconds", activity.grace_seconds)?;
        seconds(
            "activity.background_grace_seconds",
            activity.background_grace_seconds,
        )?;
        // A number of days that reaches past the dates the store can name would make every
        // packing panic, and a hundred years is as good as for ever.
        let days = |key: &str, value: u32| -> Result<(), ConfigError> {
            positive(key, value)?;
            if value > MOST_DAYS {
                return Err(ConfigError::Invalid {
                    key: key.to_owned(),
                    problem: "must be at most 36500 days",
                });
            }
            Ok(())
        };
        days("storage.raw_days", self.storage.raw_days)?;
        days("storage.rollup_days", self.storage.rollup_days)?;
        positive(
            "storage.pack_interval_minutes",
            self.storage.pack_interval_minutes,
        )?;
        positive(
            "stability.interval_minutes",
            self.stability.interval_minutes,
        )?;
        positive("inventory.interval_hours", self.inventory.interval_hours)?;
        positive("sync.interval_minutes", self.sync.interval_minutes)?;
        positive("logging.keep_days", self.logging.keep_days)?;
        for rule in &self.rules {
            if rule.executables.iter().all(|name| name.trim().is_empty()) {
                return Err(ConfigError::Invalid {
                    key: "rules.executables".to_owned(),
                    problem: "must name at least one executable",
                });
            }
            if rule.action == RuleAction::Program && rule.name.trim().is_empty() {
                return Err(ConfigError::Invalid {
                    key: "rules.name".to_owned(),
                    problem: "must say the name of the program when the action is `program`",
                });
            }
        }
        Ok(())
    }
}

fn push_comment(out: &mut String, text: &str) {
    for line in text.lines() {
        out.push_str("# ");
        out.push_str(line);
        out.push('\n');
    }
}

fn push_key(out: &mut String, key: &Key, value: Option<&toml::Value>) {
    push_comment(out, key.doc);
    if let Some(value) = value {
        out.push_str(&format!("{} = {value}\n", key.name));
    }
}

/// The first key of `table` that `known` does not list.
fn first_unknown<'a>(table: &'a toml::Table, known: &[Key]) -> Option<&'a str> {
    table
        .keys()
        .map(String::as_str)
        .find(|name| !known.iter().any(|key| key.name == *name))
}

/// The first key of the file that does not exist, with the closest one that does.
fn unknown_key(table: &toml::Table) -> Option<ConfigError> {
    for (name, value) in table {
        let name = name.as_str();
        if let Some(section) = SECTIONS.iter().find(|section| section.name == name) {
            let Some(inner) = value.as_table() else {
                continue;
            };
            if let Some(bad) = first_unknown(inner, section.keys) {
                let pool = section.keys.iter().map(|key| key.name);
                return Some(ConfigError::UnknownKey {
                    key: format!("{}.{bad}", section.name),
                    suggestion: closest(bad, pool).map(|key| format!("{}.{key}", section.name)),
                });
            }
        } else if name == RULES {
            let Some(rules) = value.as_array() else {
                continue;
            };
            for rule in rules.iter().filter_map(toml::Value::as_table) {
                if let Some(bad) = first_unknown(rule, RULE_KEYS) {
                    let pool = RULE_KEYS.iter().map(|key| key.name);
                    return Some(ConfigError::UnknownKey {
                        key: format!("{RULES}.{bad}"),
                        suggestion: closest(bad, pool).map(|key| format!("{RULES}.{key}")),
                    });
                }
            }
        } else if !ROOT.iter().any(|key| key.name == name) {
            let mut pool: Vec<String> = ROOT.iter().map(|key| key.name.to_owned()).collect();
            pool.push(RULES.to_owned());
            for section in SECTIONS {
                pool.push(section.name.to_owned());
                pool.extend(
                    section
                        .keys
                        .iter()
                        .map(|key| format!("{}.{}", section.name, key.name)),
                );
            }
            return Some(ConfigError::UnknownKey {
                key: name.to_owned(),
                suggestion: closest(name, pool),
            });
        }
    }
    None
}

/// The word of `pool` nearest to `word`, when it is near enough to be a misspelling of it.
fn closest<I, S>(word: &str, pool: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    pool.into_iter()
        .map(|candidate| (distance(word, candidate.as_ref()), candidate))
        .filter(|(edits, candidate)| {
            let longest = word.chars().count().max(candidate.as_ref().chars().count());
            *edits <= longest / 3 + 1
        })
        .min_by_key(|(edits, _)| *edits)
        .map(|(_, candidate)| candidate.as_ref().to_owned())
}

/// How many single-character edits turn `a` into `b`.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, right) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(left != *right))
                .min(row[j] + 1)
                .min(above + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn names(table: &toml::Table) -> BTreeSet<String> {
        table.keys().cloned().collect()
    }

    // Mistake caught: adding a field to a settings struct without listing it in the table of
    // keys, which would make the new key an "unknown key" error when someone writes it, and
    // leave it undocumented in what `config show` prints.
    #[test]
    fn the_table_of_keys_lists_exactly_the_keys_of_the_configuration() {
        let table = toml::Table::try_from(Config::default()).expect("serialises");
        let mut written = names(&table);
        written.remove(RULES);
        let mut listed: BTreeSet<String> = ROOT.iter().map(|key| key.name.to_owned()).collect();
        for section in SECTIONS {
            listed.insert(section.name.to_owned());
            let inner = table
                .get(section.name)
                .and_then(toml::Value::as_table)
                .expect("a section");
            let keys: BTreeSet<String> = section.keys.iter().map(|k| k.name.to_owned()).collect();
            assert_eq!(names(inner), keys, "keys of [{}]", section.name);
        }
        assert_eq!(written, listed);

        let rule = toml::Table::try_from(RuleSettings::default()).expect("serialises");
        let keys: BTreeSet<String> = RULE_KEYS.iter().map(|key| key.name.to_owned()).collect();
        assert_eq!(names(&rule), keys);
    }

    // Mistake caught: the written file not reading back as the configuration it came from, for
    // example a value written in a form the parser refuses, or a rule losing a field.
    #[test]
    fn the_written_file_reads_back_as_the_same_configuration() {
        let mut config = Config {
            updates: UpdateMode::Auto,
            ..Config::default()
        };
        config.sync.remote = "ssh://example.invalid/data.git".to_owned();
        config.logging.level = LogLevel::Debug;
        config.rules.push(RuleSettings {
            executables: vec!["launcher".to_owned(), "helper".to_owned()],
            action: RuleAction::Program,
            name: "My launcher".to_owned(),
            category: RuleCategory::Game,
        });
        let text = config.to_toml().expect("writes");
        assert_eq!(Config::parse(&text).expect("reads"), config);
        let defaults = Config::default().to_toml().expect("writes");
        assert_eq!(Config::parse(&defaults).expect("reads"), Config::default());
    }
}
