//! The collector: one object that reads the machine tick after tick and says what it found.

use crate::model::{Event, Inventory, ProcessUsage, Sample};
use hostspire_platform::{Sampler, SamplerConfig, Tick};
use time::OffsetDateTime;

use crate::collect::classify::Environment;
use crate::collect::config::{ActivityConfig, Rules};
use crate::collect::games::GameLibrary;
use crate::collect::inventory::{self, InventoryCollection};
use crate::collect::known;
use crate::collect::metrics;
use crate::collect::privacy::Redactor;
use crate::collect::report::SourceReport;
use crate::collect::session::SessionRecord;
use crate::collect::tracker::{Moment, Tracker, Update};

/// Where the readings of a tick come from: the platform's sampler, or a script in a test.
pub trait TickSource {
    /// Reads the machine once.
    fn tick(&mut self) -> Tick;
}

impl TickSource for Sampler {
    fn tick(&mut self) -> Tick {
        Sampler::tick(self)
    }
}

/// How the collector behaves.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectorConfig {
    /// When a program is substantial and how long a session tolerates a gap.
    pub activity: ActivityConfig,
    /// What the person wants included, excluded, renamed or grouped.
    pub rules: Rules,
    /// How many of the biggest users of CPU, of memory and of GPU each tick reports. The default
    /// is 8.
    pub top_processes: usize,
    /// How the platform's sampler is set up. The working directory is read only for the build
    /// tools, which the collector adds to the list itself.
    pub sampler: SamplerConfig,
    /// How often, in seconds, the games installed are read again; `None` reads them once. The
    /// default is an hour.
    pub game_refresh_seconds: Option<i64>,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        CollectorConfig {
            activity: ActivityConfig::default(),
            rules: Rules::default(),
            top_processes: 8,
            sampler: SamplerConfig::default(),
            game_refresh_seconds: Some(3600),
        }
    }
}

/// What one tick found.
///
/// Nothing in it identifies the person or the machine: readings carry labels without names, the
/// usage lists file names only, and processes themselves (paths, working directories) stay in
/// the collector.
#[derive(Debug, Clone, PartialEq)]
pub struct Collected {
    /// The readings of the tick. What could not be read is absent.
    pub sample: Sample,
    /// The biggest users of CPU, memory and GPU, by executable.
    pub usage: Vec<ProcessUsage>,
    /// The sessions that opened, go on and closed.
    pub sessions: Update,
    /// Which sources work and why the others do not.
    pub report: SourceReport,
}

/// Reads the machine and follows what runs on it.
pub struct Collector<S = Sampler> {
    source: S,
    tracker: Tracker,
    redactor: Redactor,
    config: CollectorConfig,
    refresh_games: bool,
    games_loaded: Option<OffsetDateTime>,
    games_report: SourceReport,
}

impl Collector<Sampler> {
    /// A collector of this machine. The first tick only measures: rates need two readings.
    #[must_use]
    pub fn new(config: CollectorConfig) -> Collector<Sampler> {
        let mut sampler = config.sampler.clone();
        for tool in known::BUILD_TOOLS {
            if !sampler.working_directory_of.iter().any(|name| name == tool) {
                sampler.working_directory_of.push((*tool).to_owned());
            }
        }
        let tracker = Tracker::new(config.activity.clone(), config.rules.clone());
        let mut collector = Collector {
            source: Sampler::new(sampler),
            tracker,
            redactor: Redactor::for_this_machine(),
            config,
            refresh_games: true,
            games_loaded: None,
            games_report: SourceReport::default(),
        };
        collector.tracker.set_redactor(collector.redactor.clone());
        collector
    }
}

impl<S: TickSource> Collector<S> {
    /// A collector of `source` that asks `environment` about folders and executables and knows
    /// `games`, which it never reads again. For tests and for programs that bring their own
    /// readings.
    #[must_use]
    pub fn with_source(
        source: S,
        config: CollectorConfig,
        environment: Box<dyn Environment + Send>,
        games: GameLibrary,
        redactor: Redactor,
    ) -> Collector<S> {
        let mut tracker = Tracker::new(config.activity.clone(), config.rules.clone())
            .with_environment(environment);
        tracker.set_games(games);
        tracker.set_redactor(redactor.clone());
        Collector {
            source,
            tracker,
            redactor,
            config,
            refresh_games: false,
            games_loaded: None,
            games_report: SourceReport::default(),
        }
    }

    /// Reads the inventory of the machine, which is stored only when it changes. It also tells
    /// the collector which system and which GPU driver the sessions that open next ran on.
    pub fn inventory(&mut self) -> InventoryCollection {
        let collection = inventory::collect(&self.redactor);
        self.use_inventory(&collection.inventory);
        collection
    }

    /// Tells the collector which system and which GPU driver the sessions that open next run on.
    pub fn use_inventory(&mut self, inventory: &Inventory) {
        let system = [
            Some(inventory.os.name.as_str()),
            inventory
                .os
                .build
                .as_deref()
                .or(inventory.os.version.as_deref()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        let driver = inventory
            .gpus
            .iter()
            .find_map(|gpu| gpu.driver_version.clone());
        self.tracker
            .set_context((!system.is_empty()).then_some(system), driver);
    }

    /// Takes one tick, at `at`. One source that fails leaves its readings out and says why in the
    /// report; nothing stops the others.
    pub fn tick(&mut self, at: OffsetDateTime) -> Collected {
        self.refresh_games_if_due(at);
        let tick = self.source.tick();
        let sample = metrics::sample(&tick, at, &self.redactor);
        let usage = metrics::top_usage(&tick.processes, self.config.top_processes, &self.redactor);
        let sessions = self.tracker.observe(Moment {
            at,
            sample: &sample,
            processes: &tick.processes,
            foreground: tick.foreground.as_ref(),
        });
        let mut report = SourceReport::from_statuses(&tick.sources, &self.redactor);
        report.merge(self.games_report.clone());
        Collected {
            sample,
            usage,
            sessions,
            report,
        }
    }

    fn refresh_games_if_due(&mut self, at: OffsetDateTime) {
        let Some(every) = self.config.game_refresh_seconds else {
            if self.games_loaded.is_some() || !self.refresh_games {
                return;
            }
            self.reload_games(at);
            return;
        };
        let due = self
            .games_loaded
            .is_none_or(|loaded| (at - loaded).whole_seconds() >= every);
        if self.refresh_games && due {
            self.reload_games(at);
        }
    }

    fn reload_games(&mut self, at: OffsetDateTime) {
        let loaded = GameLibrary::load(&hostspire_platform::game_roots());
        self.tracker.set_games(loaded.library);
        let mut report = SourceReport::default();
        for store in ["steam", "epic"] {
            let name = format!("games.{store}");
            match loaded
                .problems
                .iter()
                .find(|(problem, _)| *problem == store)
            {
                Some((_, reason)) => report.note_unavailable(&name, reason, &self.redactor),
                None => report.note_working(&name),
            }
        }
        self.games_report = report;
        self.games_loaded = Some(at);
    }

    /// Ends every open session as interrupted: the service is stopping or the machine is
    /// shutting down.
    pub fn interrupt(&mut self, at: OffsetDateTime) -> Vec<SessionRecord> {
        self.tracker.interrupt(at)
    }

    /// Ties events to the sessions they happened in; see [`Tracker::note_events`].
    pub fn note_events(&mut self, events: &mut [Event]) -> Vec<SessionRecord> {
        self.tracker.note_events(events)
    }

    /// The sessions that are open now.
    #[must_use]
    pub fn open_sessions(&self) -> Vec<SessionRecord> {
        self.tracker.open_sessions()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};

    use crate::model::Metric;
    use hostspire_platform::{
        ExecutableInfo, Foreground, Observation, ProcessInfo, Quantity, SourceState, SourceStatus,
    };
    use time::Duration;

    use super::*;
    use crate::collect::report::Availability;

    struct Fake;

    impl Environment for Fake {
        fn project_of(&mut self, _cwd: &Path) -> Option<String> {
            None
        }

        fn describe(&mut self, _exe: &Path) -> ExecutableInfo {
            ExecutableInfo::default()
        }
    }

    struct Script(VecDeque<Tick>);

    impl TickSource for Script {
        fn tick(&mut self) -> Tick {
            self.0.pop_front().unwrap_or(Tick {
                elapsed: None,
                observations: Vec::new(),
                processes: Vec::new(),
                foreground: None,
                logical_cores: 1,
                sources: Vec::new(),
            })
        }
    }

    fn app() -> Vec<ProcessInfo> {
        vec![ProcessInfo {
            pid: 10,
            parent: None,
            name: "app.exe".to_owned(),
            exe: Some(PathBuf::from(r"C:\Apps\Example App\app.exe")),
            cwd: Some(PathBuf::from("/home/alice/canary-folder")),
            started_at: None,
            cpu_percent: Some(1.0),
            memory_bytes: 1000,
            gpu_percent: None,
            disk_read_bytes: None,
            disk_written_bytes: None,
        }]
    }

    // Mistake caught: one failing source stopping the others or turning its readings into
    // zeroes, the reason for it reaching the person with their own paths in it, or the pieces
    // (readings, usage, sessions, report) not agreeing with one another after a tick.
    #[test]
    fn a_failing_source_leaves_its_readings_out_and_says_why() {
        let ticks: VecDeque<Tick> = (0..32)
            .map(|_| Tick {
                elapsed: None,
                observations: vec![
                    Observation::new(Quantity::CpuUtil, None, 10.0).expect("finite"),
                ],
                processes: app(),
                foreground: Some(Foreground {
                    pid: 10,
                    name: String::new(),
                }),
                logical_cores: 8,
                sources: vec![
                    SourceStatus {
                        name: "cpu",
                        provides: &[Quantity::CpuUtil],
                        state: SourceState::Working,
                    },
                    SourceStatus {
                        name: "gpu.vendor",
                        provides: &[Quantity::GpuTemp],
                        state: SourceState::Unavailable {
                            reason: "cannot open /home/alice/lib/driver.so".to_owned(),
                        },
                    },
                ],
            })
            .collect();
        let redactor = Redactor::new(&hostspire_platform::Identity {
            user_names: vec!["alice".to_owned()],
            home_dirs: vec![PathBuf::from("/home/alice")],
            host_names: Vec::new(),
        });
        let mut collector = Collector::with_source(
            Script(ticks),
            CollectorConfig::default(),
            Box::new(Fake),
            GameLibrary::default(),
            redactor,
        );
        let mut opened = Vec::new();
        let mut last = None;
        for second in 0..32 {
            let collected =
                collector.tick(OffsetDateTime::UNIX_EPOCH + Duration::seconds(second * 2));
            opened.extend(collected.sessions.opened.clone());
            last = Some(collected);
        }
        let last = last.expect("ticks");
        let metrics: Vec<Metric> = last.sample.readings.iter().map(|r| r.metric).collect();
        assert_eq!(
            metrics,
            vec![Metric::CpuUtil],
            "no GPU reading, and not a zero one either"
        );
        assert_eq!(last.usage.len(), 1);
        assert_eq!(last.usage[0].executable, "app");
        assert_eq!(
            opened.len(),
            1,
            "a minute in the foreground opens one session"
        );
        assert_eq!(last.sessions.continuing.len(), 1);

        let gpu = last
            .report
            .get("gpu.vendor")
            .expect("the failing source is listed");
        assert_eq!(gpu.provides, vec![Metric::GpuTemp]);
        let Availability::Unavailable { reason } = &gpu.availability else {
            panic!("it does not work");
        };
        assert!(!reason.contains("alice"), "{reason}");
        assert_eq!(
            last.report.get("cpu").map(|line| line.availability.clone()),
            Some(Availability::Working)
        );

        // Nothing the collector returns names the person, the folders or the product folders of
        // the machine, whichever value it is in.
        let everything = format!("{last:?} {opened:?} {:?}", collector.open_sessions());
        for canary in ["alice", "/home", "Apps", "Example App", "canary-folder"] {
            assert!(!everything.contains(canary), "{canary} leaked");
        }
    }
}
