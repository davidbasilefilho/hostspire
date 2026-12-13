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

    /// Turns on or off the measurements that cost resources while they run, such as the frame
    /// rate of the AMD driver. The collector turns them on while a game with an open session is
    /// in the foreground and off otherwise. A source that has none ignores it, which is what the
    /// default does.
    fn set_fps_tracking(&mut self, _on: bool) {}
}

impl TickSource for Sampler {
    fn tick(&mut self) -> Tick {
        Sampler::tick(self)
    }

    fn set_fps_tracking(&mut self, on: bool) {
        Sampler::set_fps_tracking(self, on);
    }
}

/// The least time between two changes of frame rate tracking, in seconds: each change starts or
/// ends a helper process, so tracking is not switched at every flicker of the foreground.
const FPS_CHANGE_SECONDS: i64 = 10;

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
    /// tools, which the collector adds to the list itself, and for the Windows programs that run
    /// under Wine or Proton, which the sampler asks for on its own.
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
    /// Whether frame rate tracking is on, and when it was last switched.
    fps_on: bool,
    fps_changed: Option<OffsetDateTime>,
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
            fps_on: false,
            fps_changed: None,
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
            fps_on: false,
            fps_changed: None,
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
        self.follow_frame_rate(at);
        let mut report = SourceReport::from_statuses(&tick.sources, &self.redactor);
        report.merge(self.games_report.clone());
        Collected {
            sample,
            usage,
            sessions,
            report,
        }
    }

    /// Turns frame rate tracking on while a game with an open session has the foreground and off
    /// otherwise, at most once every [`FPS_CHANGE_SECONDS`]. It takes effect from the next tick.
    fn follow_frame_rate(&mut self, at: OffsetDateTime) {
        let wanted = self.tracker.game_in_foreground();
        if wanted == self.fps_on {
            return;
        }
        if self
            .fps_changed
            .is_some_and(|last| (at - last).whole_seconds() < FPS_CHANGE_SECONDS)
        {
            return;
        }
        self.source.set_fps_tracking(wanted);
        self.fps_on = wanted;
        self.fps_changed = Some(at);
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
        let problems = loaded.problems.clone();
        // A drive that is not connected or a manifest that is being rewritten leaves games out of
        // this reading; those the last reading knew of stay until a reading is complete.
        let library = loaded.keeping(self.tracker.games());
        self.tracker.set_games(library);
        let mut report = SourceReport::default();
        for store in ["steam", "epic"] {
            let name = format!("games.{store}");
            match problems.iter().find(|(problem, _)| *problem == store) {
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

    /// The sessions that are open now, without their series: what a caller that reports progress
    /// every minute needs, at a cost that does not grow with the time the sessions last. The
    /// series of a session comes with it when it closes, or from [`Collector::open_sessions`].
    #[must_use]
    pub fn open_progress(&self) -> Vec<SessionRecord> {
        self.tracker.open_progress()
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
    use crate::collect::games::{Game, Store};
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

    /// Serves the ticks it was given and remembers when it was asked to track frame rate.
    #[derive(Default)]
    struct Script {
        ticks: VecDeque<Tick>,
        tracking: Vec<bool>,
    }

    impl Script {
        fn of(ticks: VecDeque<Tick>) -> Script {
            Script {
                ticks,
                tracking: Vec::new(),
            }
        }
    }

    impl TickSource for Script {
        fn tick(&mut self) -> Tick {
            self.ticks.pop_front().unwrap_or(Tick {
                elapsed: None,
                observations: Vec::new(),
                processes: Vec::new(),
                foreground: None,
                logical_cores: 1,
                sources: Vec::new(),
            })
        }

        fn set_fps_tracking(&mut self, on: bool) {
            self.tracking.push(on);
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

    // Mistake caught: one failing source turning its readings into zeroes, or the reason for it
    // reaching the person with their own paths in it, or any value the collector returns carrying
    // a name, folder or product folder of the machine.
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
            Script::of(ticks),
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
        assert_eq!(
            opened.len(),
            1,
            "a session exists, so the check for names below covers one"
        );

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

    // Mistake caught: a progress report that still carries the series (its cost grows with every
    // minute of the session), or one that drops more than the series (statistics, times, outcome).
    #[test]
    fn the_progress_of_open_sessions_is_the_sessions_without_their_series() {
        let ticks: VecDeque<Tick> = (0..50)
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
                sources: Vec::new(),
            })
            .collect();
        let mut collector = Collector::with_source(
            Script::of(ticks),
            CollectorConfig::default(),
            Box::new(Fake),
            GameLibrary::default(),
            Redactor::default(),
        );
        for second in 0..50 {
            let _ = collector.tick(OffsetDateTime::UNIX_EPOCH + Duration::seconds(second * 2));
        }

        let mut full = collector.open_sessions();
        assert_eq!(full.len(), 1);
        assert!(
            !full[0].series.is_empty(),
            "the session has a series to leave out"
        );
        for record in &mut full {
            record.series.clear();
        }
        assert_eq!(collector.open_progress(), full);
    }

    // Mistake caught: frame rate never turned on (nothing called it), turned on for a game that
    // is not in front, or switched at every flicker of the foreground, which starts and ends a
    // helper process each time.
    #[test]
    fn frame_rate_follows_a_game_in_front_and_changes_at_most_once_every_ten_seconds() {
        let folder = r"C:\Steam\steamapps\common\Example Game";
        let game = |front: bool| Tick {
            elapsed: None,
            observations: Vec::new(),
            processes: vec![ProcessInfo {
                pid: 60,
                parent: None,
                name: "game.exe".to_owned(),
                exe: Some(PathBuf::from(format!(r"{folder}\game.exe"))),
                cwd: None,
                started_at: None,
                // Idle, so that only the minute in front opens the session.
                cpu_percent: Some(1.0),
                memory_bytes: 1000,
                gpu_percent: None,
                disk_read_bytes: None,
                disk_written_bytes: None,
            }],
            foreground: front.then(|| Foreground {
                pid: 60,
                name: String::new(),
            }),
            logical_cores: 4,
            sources: Vec::new(),
        };
        // In front for a minute (the session opens at 60 s), away for one tick, back, then away.
        let ticks: VecDeque<Tick> = (0..=60)
            .step_by(2)
            .map(|_| game(true))
            .chain([game(false)])
            .chain((64..=68).step_by(2).map(|_| game(true)))
            .chain((70..=90).step_by(2).map(|_| game(false)))
            .collect();
        let games = GameLibrary::new(vec![Game::new(
            Store::Steam,
            "1000",
            "Example Game",
            folder,
        )]);
        let mut collector = Collector::with_source(
            Script::of(ticks),
            CollectorConfig::default(),
            Box::new(Fake),
            games,
            Redactor::default(),
        );
        let mut changes = Vec::new();
        for second in (0..=90).step_by(2) {
            let known = collector.source.tracking.len();
            collector.tick(OffsetDateTime::UNIX_EPOCH + Duration::seconds(second));
            if collector.source.tracking.len() > known {
                changes.push((second, collector.source.tracking[known]));
            }
        }
        assert_eq!(
            changes,
            vec![(60, true), (70, false)],
            "on when the session opens, not off for the tick away, off ten seconds later"
        );
    }
}
