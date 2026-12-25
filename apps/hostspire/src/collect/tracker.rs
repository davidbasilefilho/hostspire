//! Sessions: when a program becomes substantial, how long its session lasts and what it records.
//!
//! The tracker is fed one [`Moment`] per tick and says which sessions opened, which go on and
//! which closed. It reads no clock and no file of its own (the [`Environment`] does that), so a
//! script of moments reproduces a day in a test.
//!
//! A program becomes substantial when the person uses it (foreground for a while within a
//! window) or when the machine works for it (a share of the CPU or the GPU for a while), and
//! the session is dated back to when that began. The session goes on through gaps up to a
//! grace period and ends at the last time the program was seen.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::model::{ActivityKind, Event, EventKind, Metric, Reading, Sample, SessionOutcome};
use hostspire_platform::{Foreground, ProcessDetails, ProcessInfo};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::collect::classify::{Environment, Found, SystemEnvironment, classify};
use crate::collect::config::{ActivityConfig, Rules};
use crate::collect::games::GameLibrary;
use crate::collect::grid;
use crate::collect::known;
use crate::collect::metrics;
use crate::collect::privacy::Redactor;
use crate::collect::session::{Context, Program, SeriesPoint, SeriesValue, SessionRecord};
use crate::collect::stats::Accumulator;

/// The metrics of the series stored with a session.
const MAIN_METRICS: &[Metric] = &[
    Metric::CpuUtil,
    Metric::CpuClock,
    Metric::CpuTemp,
    Metric::CpuPower,
    Metric::MemUsed,
    Metric::MemTmpfs,
    Metric::SwapUsed,
    Metric::SwapIn,
    Metric::SwapOut,
    Metric::CpuStall,
    Metric::DiskStall,
    Metric::DiskStallFull,
    Metric::MemStall,
    Metric::MemStallFull,
    Metric::DiskRead,
    Metric::DiskWrite,
    Metric::DiskReadLatency,
    Metric::DiskWriteLatency,
    Metric::DiskQueue,
    Metric::HardFaults,
    Metric::PageReads,
    Metric::CompressedFaults,
    Metric::DirectReclaims,
    Metric::CpuInterrupt,
    Metric::CpuDpc,
    Metric::CpuLimit,
    Metric::NetReceive,
    Metric::NetSend,
    Metric::GpuUtil,
    Metric::GpuMemUsed,
    Metric::GpuMemShared,
    Metric::GpuMemEvicted,
    Metric::GpuMemUtil,
    Metric::GpuEngineUtil,
    Metric::GpuTemp,
    Metric::GpuHotspotTemp,
    Metric::GpuPower,
    Metric::GpuClock,
    Metric::GpuMemClock,
    Metric::GpuFan,
    Metric::FrameRate,
    Metric::ProcessCpu,
    Metric::ProcessMem,
    Metric::ProcessGpu,
    Metric::ProcessSwap,
    Metric::ProcessFaults,
    Metric::ProcessGpuMem,
    Metric::ProcessDiskRead,
    Metric::ProcessDiskWrite,
    Metric::ProcessIoRead,
    Metric::ProcessIoWrite,
];

/// Readings that are too many to keep for a session: one for each core.
fn per_core(metric: Metric) -> bool {
    matches!(metric, Metric::CpuCoreUtil | Metric::CpuCoreClock)
}

/// How long a closed session stays available for events that arrive late, in seconds.
const RECENT_SECONDS: f64 = 600.0;
/// How long before the end of a session an event of its program still belongs to it.
const LINK_BEFORE_SECONDS: f64 = 60.0;
/// How long after the end of a session an event of its program still belongs to it. Logs are
/// written and read after the fact.
const LINK_AFTER_SECONDS: f64 = 180.0;

/// What the tracker is told about one tick.
#[derive(Debug, Clone, Copy)]
pub struct Moment<'a> {
    /// When the tick was taken.
    pub at: OffsetDateTime,
    /// The readings of the tick.
    pub sample: &'a Sample,
    /// Every process of the tick.
    pub processes: &'a [ProcessInfo],
    /// The program in the foreground, when the system says.
    pub foreground: Option<&'a Foreground>,
}

/// A session that goes on, as of one tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    /// The session.
    pub id: Uuid,
    /// The program, as [`Program::key`] names it.
    pub key: String,
    /// Whether the program is in the foreground.
    pub foreground: bool,
    /// The CPU of its processes, in percent of the machine, when measured.
    pub cpu_percent: Option<f64>,
    /// The memory of its processes.
    pub memory_bytes: u64,
    /// The GPU of its processes, in percent, when measured.
    pub gpu_percent: Option<f64>,
    /// How many processes belong to it.
    pub processes: u32,
}

/// What changed in the sessions at one tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    /// Sessions that opened. Their start is dated back, so it is before the moment of the tick.
    pub opened: Vec<SessionRecord>,
    /// Sessions that opened earlier and whose program is still running.
    pub continuing: Vec<Live>,
    /// Sessions that ended.
    pub closed: Vec<SessionRecord>,
}

/// One tick of a program that is not (yet) a session: what the person or the machine did with it.
#[derive(Debug, Clone, Copy)]
struct Mark {
    at: OffsetDateTime,
    seconds: f64,
    foreground: bool,
    busy: bool,
}

/// What one tick measured of the processes of a program.
#[derive(Debug, Clone, Copy)]
struct Measure {
    cpu: Option<f64>,
    memory: u64,
    gpu: Option<f64>,
    details: ProcessDetails,
    foreground: bool,
    processes: u32,
    born: Option<OffsetDateTime>,
    /// Whether the frames that the display showed since the tick before are the program's: it is a
    /// game that was in front then and is now.
    owns_frames: bool,
}

type Series = (Metric, Option<String>);

/// A session that is open.
struct Open {
    id: Uuid,
    program: Program,
    started_at: OffsetDateTime,
    last_seen: OffsetDateTime,
    total: f64,
    foreground: f64,
    stats: BTreeMap<Series, Accumulator>,
    /// The part of `stats` that was read while the program had the foreground, kept for games only.
    front: BTreeMap<Series, Accumulator>,
    /// Sum and count of the main metrics since the last point of the series.
    pending: BTreeMap<Series, (f64, u32)>,
    series: Vec<SeriesPoint>,
    /// The time between two points of the series. It starts at the configured period and doubles
    /// each time [`grid::bound`] merges the points, so that the series never passes
    /// [`grid::MOST_POINTS`] points per metric.
    series_seconds: f64,
    last_point: OffsetDateTime,
    context: Context,
    /// When the program last crashed. It may have been started again since.
    crashed: Option<OffsetDateTime>,
}

impl Open {
    /// Takes one value; `front` says that it counts as one of the time in the foreground too.
    fn add(&mut self, metric: Metric, label: Option<&String>, value: f64, front: bool) {
        let series = (metric, label.cloned());
        if MAIN_METRICS.contains(&metric) {
            let slot = self.pending.entry(series.clone()).or_insert((0.0, 0));
            slot.0 += value;
            slot.1 += 1;
        }
        if front {
            accumulate(&mut self.front, series.clone(), value);
        }
        accumulate(&mut self.stats, series, value);
    }

    fn tick(&mut self, at: OffsetDateTime, seconds: f64, measure: &Measure, readings: &[Reading]) {
        self.last_seen = at;
        self.total += seconds;
        if measure.foreground {
            self.foreground += seconds;
        }
        let front = measure.foreground && is_game(&self.program);
        for reading in readings.iter().filter(|reading| !per_core(reading.metric)) {
            // The frames are those of the display, whichever program drew them.
            if reading.metric == Metric::FrameRate && !measure.owns_frames {
                continue;
            }
            self.add(reading.metric, reading.label.as_ref(), reading.value, front);
        }
        if let Some(cpu) = measure.cpu {
            self.add(Metric::ProcessCpu, None, cpu, front);
        }
        self.add(Metric::ProcessMem, None, measure.memory as f64, front);
        if let Some(gpu) = measure.gpu {
            self.add(Metric::ProcessGpu, None, gpu, front);
        }
        for (metric, value) in metrics::details(&measure.details) {
            self.add(metric, None, value, front);
        }
        if (at - self.last_point).as_seconds_f64() >= self.series_seconds {
            let values = std::mem::take(&mut self.pending)
                .into_iter()
                .filter(|(_, (_, count))| *count > 0)
                .map(|((metric, label), (sum, count))| SeriesValue {
                    metric,
                    label,
                    value: sum / f64::from(count),
                })
                .collect();
            self.series.push(SeriesPoint { at, values });
            self.last_point = at;
            grid::bound(&mut self.series, &mut self.series_seconds);
        }
    }

    /// Moves the session `by` a time back, with the clock that was set back.
    fn move_back(&mut self, by: time::Duration) {
        self.started_at -= by;
        self.last_seen -= by;
        self.last_point -= by;
        self.crashed = self.crashed.map(|at| at - by);
        for point in &mut self.series {
            point.at -= by;
        }
    }

    /// How long the program may be gone before the session ends. A program that stays open in
    /// the background is gone for longer without having ended.
    fn grace(&self, config: &ActivityConfig) -> f64 {
        let background = self.total >= config.use_seconds
            && (self.total - self.foreground) / self.total >= config.background_share;
        if background {
            config.background_grace_seconds
        } else {
            config.grace_seconds
        }
    }

    fn record(&self, ended_at: Option<OffsetDateTime>, outcome: SessionOutcome) -> SessionRecord {
        self.summary(ended_at, outcome, self.series.clone())
    }

    /// The session as it is, without its series: what a session that goes on costs to look at.
    fn progress(&self) -> SessionRecord {
        self.summary(None, SessionOutcome::Open, Vec::new())
    }

    fn summary(
        &self,
        ended_at: Option<OffsetDateTime>,
        outcome: SessionOutcome,
        series: Vec<SeriesPoint>,
    ) -> SessionRecord {
        SessionRecord {
            id: self.id,
            program: self.program.clone(),
            started_at: self.started_at,
            ended_at,
            outcome,
            total_seconds: self.total,
            foreground_seconds: self.foreground,
            stats: self
                .stats
                .iter()
                .map(|(series, accumulator)| {
                    accumulator.series(series.0, series.1.clone(), self.front.get(series))
                })
                .collect(),
            series,
            series_seconds: self.series_seconds,
            context: self.context.clone(),
        }
    }

    fn live(&self, measure: &Measure) -> Live {
        Live {
            id: self.id,
            key: self.program.key.clone(),
            foreground: measure.foreground,
            cpu_percent: measure.cpu,
            memory_bytes: measure.memory,
            gpu_percent: measure.gpu,
            processes: measure.processes,
        }
    }
}

fn accumulate(into: &mut BTreeMap<Series, Accumulator>, series: Series, value: f64) {
    match into.get_mut(&series) {
        Some(accumulator) => accumulator.add(value),
        None => {
            into.insert(series, Accumulator::new(value));
        }
    }
}

fn sum(total: Option<f64>, value: Option<f64>) -> Option<f64> {
    match (total, value) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
    }
}

fn measure(found: &Found, processes: &[ProcessInfo], foreground: Option<&Foreground>) -> Measure {
    let mut measure = Measure {
        cpu: None,
        memory: 0,
        gpu: None,
        details: ProcessDetails::default(),
        foreground: false,
        processes: 0,
        born: None,
        owns_frames: false,
    };
    for process in found
        .members
        .iter()
        .filter_map(|&position| processes.get(position))
    {
        measure.processes += 1;
        measure.cpu = sum(measure.cpu, process.cpu_percent);
        measure.memory = measure.memory.saturating_add(process.memory_bytes);
        measure.gpu = sum(measure.gpu, process.gpu_percent);
        measure.details = measure.details.and(process.details);
        if foreground.is_some_and(|front| front.pid == process.pid) {
            measure.foreground = true;
        }
        measure.born = match (measure.born, process.started_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    measure
}

/// Whether the machine works for the program in this tick.
fn is_busy(config: &ActivityConfig, build: bool, measure: &Measure) -> bool {
    let (cpu_bar, gpu_bar) = if build {
        (config.build_cpu_percent, f64::INFINITY)
    } else {
        (config.work_cpu_percent, config.work_gpu_percent)
    };
    measure.cpu.is_some_and(|cpu| cpu >= cpu_bar) || measure.gpu.is_some_and(|gpu| gpu >= gpu_bar)
}

/// How far back the marks of a program can matter.
fn horizon(config: &ActivityConfig) -> f64 {
    config
        .use_window_seconds
        .max(config.work_seconds * 2.0)
        .max(config.build_seconds * 2.0)
}

fn trim(marks: &mut VecDeque<Mark>, at: OffsetDateTime, horizon: f64) {
    while marks
        .front()
        .is_some_and(|mark| (at - mark.at).as_seconds_f64() > horizon)
    {
        marks.pop_front();
    }
}

/// When the activity began, if the marks say the program is substantial: foreground for
/// `use_seconds` within the window, or busy for the time a build or other work needs within
/// twice that time. The earlier of the two beginnings when both hold.
fn began(
    marks: &VecDeque<Mark>,
    at: OffsetDateTime,
    config: &ActivityConfig,
    build: bool,
) -> Option<OffsetDateTime> {
    let (work_needed, work_window) = if build {
        (config.build_seconds, config.build_seconds * 2.0)
    } else {
        (config.work_seconds, config.work_seconds * 2.0)
    };
    let within = |mark: &Mark, window: f64| (at - mark.at).as_seconds_f64() <= window;
    let start = |mark: &Mark| mark.at - time::Duration::seconds_f64(mark.seconds);

    let mut foreground = 0.0;
    let mut first_foreground = None;
    let mut busy = 0.0;
    let mut first_busy = None;
    for mark in marks {
        if mark.foreground && within(mark, config.use_window_seconds) {
            foreground += mark.seconds;
            first_foreground.get_or_insert_with(|| start(mark));
        }
        if mark.busy && within(mark, work_window) {
            busy += mark.seconds;
            first_busy.get_or_insert_with(|| start(mark));
        }
    }
    let by_use = if foreground >= config.use_seconds {
        first_foreground
    } else {
        None
    };
    let by_work = if busy >= work_needed {
        first_busy
    } else {
        None
    };
    match (by_use, by_work) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// A program that was launched shortly before it became substantial began when it was launched.
fn launched(
    began: OffsetDateTime,
    born: Option<OffsetDateTime>,
    config: &ActivityConfig,
) -> OffsetDateTime {
    match born {
        Some(born) if born <= began && (began - born).as_seconds_f64() <= config.launch_seconds => {
            born
        }
        _ => began,
    }
}

/// How many characters of a process name Linux keeps: its logs name a longer program by its
/// first 15 characters.
const PROCESS_NAME_LENGTH: usize = 15;

/// Whether the executable that an event names is the program's. The system may have cut the name
/// (Linux keeps 15 characters of one), and a log may have left out its spaces and symbols
/// (Windows), so only letters and digits are compared, and a name of 15 characters is the
/// beginning of a longer one.
fn same_executable(named: &str, executable: &str) -> bool {
    let named = known::plain(named);
    let cut = named.chars().count() == PROCESS_NAME_LENGTH;
    let squash = |text: &str| -> String { text.chars().filter(|c| c.is_alphanumeric()).collect() };
    let (named, executable) = (squash(&named), squash(executable));
    !named.is_empty() && (named == executable || (cut && executable.starts_with(&named)))
}

fn runs(event: &Event, program: &Program) -> bool {
    matches!(event.kind, EventKind::AppCrash | EventKind::AppHang)
        && event
            .executable
            .as_deref()
            .is_some_and(|name| same_executable(name, &program.activity.executable))
}

/// Whether an event of the program at `at` belongs to the end of the session that ended at `ended`:
/// a program that went on for longer after it was started again.
fn ended_with(at: OffsetDateTime, ended: OffsetDateTime) -> bool {
    (ended - at).as_seconds_f64() <= LINK_BEFORE_SECONDS
}

fn is_game(program: &Program) -> bool {
    program.activity.kind == ActivityKind::Game
}

/// How long the program ran from `began` to the tick at `at` that opens its session, which adds
/// its own `seconds`: the time the marks cover, and the time before the first of them back to
/// `began`, when the program was launched. The time it was closed is not in it, so the total of
/// a session is the time its program ran.
fn ran_before(
    marks: &VecDeque<Mark>,
    began: OffsetDateTime,
    at: OffsetDateTime,
    seconds: f64,
) -> f64 {
    let mut first_start = None;
    let mut ran = 0.0;
    for mark in marks.iter().filter(|mark| mark.at > began && mark.at < at) {
        let start = (mark.at - time::Duration::seconds_f64(mark.seconds)).max(began);
        first_start.get_or_insert(start);
        ran += (mark.at - start).as_seconds_f64();
    }
    let lead = first_start.unwrap_or(at - time::Duration::seconds_f64(seconds));
    ran + (lead - began).as_seconds_f64().max(0.0)
}

/// Follows the programs that run on the machine and records a session for each substantial one.
pub struct Tracker {
    config: ActivityConfig,
    rules: Rules,
    games: GameLibrary,
    environment: Box<dyn Environment + Send>,
    redactor: Redactor,
    system: Option<String>,
    driver: Option<String>,
    last_at: Option<OffsetDateTime>,
    candidates: HashMap<String, VecDeque<Mark>>,
    open: HashMap<String, Open>,
    recent: VecDeque<SessionRecord>,
    /// The key of the game that is in front, and of the one that was at the tick before.
    game_in_front: Option<String>,
    game_before: Option<String>,
}

impl std::fmt::Debug for Tracker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tracker")
            .field("open", &self.open.len())
            .field("candidates", &self.candidates.len())
            .finish_non_exhaustive()
    }
}

impl Tracker {
    /// A tracker with the thresholds and rules given, reading this machine.
    #[must_use]
    pub fn new(config: ActivityConfig, rules: Rules) -> Tracker {
        Tracker {
            config,
            rules,
            games: GameLibrary::default(),
            environment: Box::new(SystemEnvironment::default()),
            redactor: Redactor::default(),
            system: None,
            driver: None,
            last_at: None,
            candidates: HashMap::new(),
            open: HashMap::new(),
            recent: VecDeque::new(),
            game_in_front: None,
            game_before: None,
        }
    }

    /// Answers questions about folders and executables with `environment`, such as a fixture.
    #[must_use]
    pub fn with_environment(mut self, environment: Box<dyn Environment + Send>) -> Tracker {
        self.environment = environment;
        self
    }

    /// Removes identifying names from what the tracker returns.
    pub fn set_redactor(&mut self, redactor: Redactor) {
        self.redactor = redactor;
    }

    /// The games installed on the machine, which tell games from other software.
    pub fn set_games(&mut self, games: GameLibrary) {
        self.games = games;
    }

    /// The games the tracker knows of.
    #[must_use]
    pub fn games(&self) -> &GameLibrary {
        &self.games
    }

    /// The system and the GPU driver, which every session opened from now on records.
    pub fn set_context(&mut self, system: Option<String>, driver: Option<String>) {
        self.system = system;
        self.driver = driver;
    }

    /// Takes one tick into account.
    pub fn observe(&mut self, moment: Moment<'_>) -> Update {
        let at = moment.at;
        // A gap longer than a tick can reasonably take (a suspended machine, a stopped service)
        // was not observed, so it counts for nothing, and neither does a clock that went back.
        let seconds = match self.last_at {
            Some(last) => {
                let gap = (at - last).as_seconds_f64();
                if (0.0..=self.config.max_step_seconds).contains(&gap) {
                    gap
                } else {
                    0.0
                }
            }
            None => 0.0,
        };
        if let Some(last) = self.last_at.filter(|last| at < *last) {
            // The time the machine had was wrong. What goes on moves with it, or the series would
            // stop until the clock catches up and a session could end before it started.
            let by = last - at;
            self.open.values_mut().for_each(|open| open.move_back(by));
            for mark in self.candidates.values_mut().flatten() {
                mark.at -= by;
            }
        }
        self.last_at = Some(at);
        let found = classify(
            moment.processes,
            &self.games,
            &self.rules,
            self.environment.as_mut(),
        );
        let mut update = Update::default();
        let mut present: HashSet<&str> = HashSet::new();
        self.game_before = self.game_in_front.take();
        for item in &found {
            let key = item.program.key.as_str();
            present.insert(key);
            let mut measure = measure(item, moment.processes, moment.foreground);
            if measure.foreground && is_game(&item.program) {
                measure.owns_frames = self.game_before.as_deref() == Some(key);
                self.game_in_front = Some(key.to_owned());
            }
            if let Some(open) = self.open.get_mut(key) {
                open.tick(at, seconds, &measure, &moment.sample.readings);
                update.continuing.push(open.live(&measure));
                continue;
            }
            let build = item.program.activity.kind == ActivityKind::Build;
            let busy = is_busy(&self.config, build, &measure);
            // A program that has been of interest is marked on every tick it is seen, so that
            // the time it ran is known when it becomes a session.
            if measure.foreground || busy || self.candidates.contains_key(key) {
                self.candidates
                    .entry(item.program.key.clone())
                    .or_default()
                    .push_back(Mark {
                        at,
                        seconds,
                        foreground: measure.foreground,
                        busy,
                    });
            }
            let horizon = horizon(&self.config);
            let Some(marks) = self.candidates.get_mut(key) else {
                continue;
            };
            trim(marks, at, horizon);
            let Some(substantial) = began(marks, at, &self.config, build) else {
                continue;
            };
            let began = launched(substantial, measure.born, &self.config);
            let foreground_before: f64 = marks
                .iter()
                .filter(|mark| mark.foreground && mark.at < at && mark.at >= began)
                .map(|mark| mark.seconds)
                .sum();
            let ran = ran_before(marks, began, at, seconds);
            self.candidates.remove(key);

            let mut session = self.start(item, began, at, ran, foreground_before);
            session.tick(at, seconds, &measure, &moment.sample.readings);
            update
                .opened
                .push(session.record(None, SessionOutcome::Open));
            self.open.insert(item.program.key.clone(), session);
        }

        let gone: Vec<String> = self
            .open
            .iter()
            .filter(|(key, open)| {
                !present.contains(key.as_str())
                    && (at - open.last_seen).as_seconds_f64() > open.grace(&self.config)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            if let Some(open) = self.open.remove(&key) {
                let outcome = if open
                    .crashed
                    .is_some_and(|crash| ended_with(crash, open.last_seen))
                {
                    SessionOutcome::Crashed
                } else {
                    SessionOutcome::Ended
                };
                let record = open.record(Some(open.last_seen), outcome);
                self.recent.push_back(record.clone());
                update.closed.push(record);
            }
        }
        update.closed.sort_by_key(|record| record.started_at);

        let horizon = horizon(&self.config);
        self.candidates.retain(|_, marks| {
            trim(marks, at, horizon);
            !marks.is_empty()
        });
        while self.recent.front().is_some_and(|record| {
            record
                .ended_at
                .is_some_and(|ended| (at - ended).as_seconds_f64() > RECENT_SECONDS)
        }) {
            self.recent.pop_front();
        }
        update
    }

    /// Whether a game has the foreground, as of the last tick, also before its session opens.
    #[must_use]
    pub fn game_in_foreground(&self) -> bool {
        self.game_in_front.is_some()
    }

    /// Whether the same game had the foreground at the last tick and at the one before, so that the
    /// frames shown between them are its own. The frame rate is kept only then.
    #[must_use]
    pub fn frames_are_of_a_game(&self) -> bool {
        self.game_in_front.is_some() && self.game_in_front == self.game_before
    }

    /// Opens a session for `item`, dated back to `began`, with the `ran` seconds that the
    /// program ran before the tick that opens it.
    fn start(
        &mut self,
        item: &Found,
        began: OffsetDateTime,
        at: OffsetDateTime,
        ran: f64,
        foreground_before: f64,
    ) -> Open {
        let mut program = item.program.clone();
        if let Some(exe) = &item.exe {
            let info = self.environment.describe(exe);
            program.version = info
                .version
                .and_then(|version| self.redactor.version(&version));
            if item.name_from_product
                && let Some(product) = info.product_name.filter(|name| !name.trim().is_empty())
            {
                program.activity.name = product;
            }
        }
        program.key = self.redactor.names(&program.key);
        program.activity.name = self.redactor.names(&program.activity.name);
        program.activity.executable = self.redactor.names(&program.activity.executable);
        program.activity.project = program
            .activity
            .project
            .map(|project| self.redactor.names(&project));
        let context = Context {
            system: self.system.clone(),
            driver: self.driver.clone(),
            program_version: program.version.clone(),
            events: Vec::new(),
        };
        Open {
            id: Uuid::new_v4(),
            program,
            started_at: began,
            last_seen: at,
            // The tick that opens the session adds its own time.
            total: ran,
            foreground: foreground_before,
            stats: BTreeMap::new(),
            front: BTreeMap::new(),
            pending: BTreeMap::new(),
            series: Vec::new(),
            series_seconds: self.config.series_seconds,
            last_point: at,
            context,
            crashed: None,
        }
    }

    /// Ends every open session as interrupted at `at`: the service is stopping or the machine is
    /// shutting down, so nothing is known about what the program did next.
    pub fn interrupt(&mut self, at: OffsetDateTime) -> Vec<SessionRecord> {
        let mut records: Vec<SessionRecord> = std::mem::take(&mut self.open)
            .into_values()
            .map(|open| open.record(Some(at.max(open.last_seen)), SessionOutcome::Interrupted))
            .collect();
        records.sort_by_key(|record| record.started_at);
        self.candidates.clear();
        records
    }

    /// The sessions that are open now, with what they recorded so far.
    #[must_use]
    pub fn open_sessions(&self) -> Vec<SessionRecord> {
        let mut records: Vec<SessionRecord> = self
            .open
            .values()
            .map(|open| open.record(None, SessionOutcome::Open))
            .collect();
        records.sort_by_key(|record| record.started_at);
        records
    }

    /// The sessions that are open now, without their series: the same as [`Self::open_sessions`]
    /// for whoever only needs how long they have lasted and their statistics, and at a cost that
    /// does not grow with the time they last.
    #[must_use]
    pub fn open_progress(&self) -> Vec<SessionRecord> {
        let mut records: Vec<SessionRecord> = self.open.values().map(Open::progress).collect();
        records.sort_by_key(|record| record.started_at);
        records
    }

    /// Ties events to the sessions they happened in: an event that falls within a session is
    /// listed in its context, and a crash or hang of the program of a session is linked to it
    /// (`Event::session`) and makes a crash the outcome of the session. A session that already
    /// ended and is changed by an event is returned again, amended.
    pub fn note_events(&mut self, events: &mut [Event]) -> Vec<SessionRecord> {
        let mut amended: BTreeMap<Uuid, SessionRecord> = BTreeMap::new();
        for event in events.iter_mut() {
            for open in self.open.values_mut() {
                if event.at < open.started_at {
                    continue;
                }
                if !open.context.events.contains(&event.key) {
                    open.context.events.push(event.key.clone());
                }
                if runs(event, &open.program) {
                    event.session = Some(open.id);
                    if event.kind == EventKind::AppCrash {
                        open.crashed = open.crashed.max(Some(event.at));
                    }
                }
            }
            for record in &mut self.recent {
                let ended = record.ended_at.unwrap_or(record.started_at);
                if event.at < record.started_at
                    || (event.at - ended).as_seconds_f64() > LINK_AFTER_SECONDS
                {
                    continue;
                }
                let mut changed = false;
                if !record.context.events.contains(&event.key) {
                    record.context.events.push(event.key.clone());
                    changed = true;
                }
                if runs(event, &record.program) && ended_with(event.at, ended) {
                    event.session = Some(record.id);
                    if event.kind == EventKind::AppCrash {
                        record.outcome = SessionOutcome::Crashed;
                    }
                    changed = true;
                }
                if changed {
                    amended.insert(record.id, record.clone());
                }
            }
        }
        amended.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use crate::model::Severity;
    use hostspire_platform::ExecutableInfo;
    use time::Duration;

    use super::*;
    use crate::collect::games::{Game, Store};

    /// Answers with a version that depends on the folder, as an update would change it.
    struct Fake;

    impl Environment for Fake {
        fn project_of(&mut self, cwd: &Path) -> Option<String> {
            cwd.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        }

        fn describe(&mut self, exe: &Path) -> ExecutableInfo {
            let newer = exe.to_string_lossy().contains("Library");
            ExecutableInfo {
                product_name: None,
                version: Some(if newer { "2.0" } else { "1.0" }.to_owned()),
            }
        }
    }

    fn tracker() -> Tracker {
        Tracker::new(ActivityConfig::default(), Rules::default()).with_environment(Box::new(Fake))
    }

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + Duration::seconds(seconds)
    }

    fn process(pid: u32, parent: u32, exe: &str, cpu: f64, memory: u64) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent: Some(parent),
            name: exe.rsplit(['/', '\\']).next().unwrap_or(exe).to_owned(),
            exe: Some(PathBuf::from(exe)),
            cwd: None,
            started_at: None,
            cpu_percent: Some(cpu),
            memory_bytes: memory,
            gpu_percent: None,
            details: ProcessDetails::default(),
        }
    }

    const EXPLORER: &str = r"C:\Windows\explorer.exe";
    const APP: &str = r"C:\Apps\Example App\app.exe";

    fn desktop() -> ProcessInfo {
        process(1, 0, EXPLORER, 0.0, 1)
    }

    fn app(cpu: f64) -> Vec<ProcessInfo> {
        vec![desktop(), process(10, 1, APP, cpu, 1000)]
    }

    fn step(
        tracker: &mut Tracker,
        seconds: i64,
        processes: &[ProcessInfo],
        foreground: Option<u32>,
        readings: Vec<Reading>,
    ) -> Update {
        let sample = Sample {
            at: at(seconds),
            readings,
        };
        let front = foreground.map(|pid| Foreground {
            pid,
            name: String::new(),
        });
        tracker.observe(Moment {
            at: at(seconds),
            sample: &sample,
            processes,
            foreground: front.as_ref(),
        })
    }

    fn reading(metric: Metric, label: Option<&str>, value: f64) -> Reading {
        Reading::new(metric, label.map(str::to_owned), value).expect("a finite value")
    }

    /// Foreground from `from` to `to` every 2 s; the first update that opened a session.
    fn use_for(
        tracker: &mut Tracker,
        from: i64,
        to: i64,
        processes: &[ProcessInfo],
        foreground: u32,
    ) -> Option<(i64, SessionRecord)> {
        let mut opened = None;
        for seconds in (from..=to).step_by(2) {
            let update = step(tracker, seconds, processes, Some(foreground), Vec::new());
            if opened.is_none()
                && let Some(record) = update.opened.first()
            {
                opened = Some((seconds, record.clone()));
            }
        }
        opened
    }

    // Mistake caught: a program recorded before it counts (a minute of foreground use within
    // five), recorded late or dated from the moment it was recognised, a browser's processes
    // counted as several programs.
    #[test]
    fn a_browser_in_the_foreground_becomes_one_session_dated_back_to_its_first_use() {
        let browser = r"C:\Apps\Example Browser\browser.exe";
        let mut processes = vec![desktop(), process(10, 1, browser, 0.1, 1000)];
        for pid in 11..61 {
            processes.push(process(pid, 10, browser, 0.01, 1000));
        }
        let mut tracker = tracker();
        // Fifty-eight seconds of use are not enough.
        assert_eq!(use_for(&mut tracker, 0, 58, &processes, 10), None);
        let (opened_at, record) = use_for(&mut tracker, 60, 60, &processes, 10).expect("a session");
        assert_eq!(opened_at, 60);
        assert_eq!(record.started_at, at(0), "dated back to the first use");
        assert_eq!(record.foreground_seconds, 60.0);
        assert_eq!(record.total_seconds, 60.0);
        assert_eq!(record.program.key, "app:browser");
        assert_eq!(record.program.version.as_deref(), Some("1.0"));
        let update = step(&mut tracker, 62, &processes, Some(10), Vec::new());
        assert_eq!(update.continuing.len(), 1);
        assert_eq!(
            update.continuing[0].processes, 51,
            "one application, not fifty-one"
        );
        assert_eq!(update.opened.len(), 0);
    }

    // Mistake caught: foreground time that is scattered over more than the window still
    // counting, which would record every program that is glanced at now and then.
    #[test]
    fn use_must_fall_within_the_window() {
        let mut tracker = tracker();
        let processes = app(0.0);
        // Thirty seconds of use, five idle minutes, thirty seconds of use.
        assert_eq!(use_for(&mut tracker, 0, 30, &processes, 10), None);
        for seconds in (32..=330).step_by(2) {
            let update = step(&mut tracker, seconds, &processes, None, Vec::new());
            assert!(update.opened.is_empty());
        }
        assert_eq!(use_for(&mut tracker, 332, 362, &processes, 10), None);
    }

    // Mistake caught: work that goes on in the background not being noticed (a build in an
    // editor's terminal while the editor is in front), or a build that is not counted from 5 s.
    #[test]
    fn a_build_in_the_background_is_recorded_from_five_seconds_of_work() {
        let tree = |cpu: f64| {
            let mut cargo = process(40, 30, r"C:\Users\someone\.cargo\bin\cargo.exe", cpu, 100);
            cargo.cwd = Some(PathBuf::from("/work/example-project"));
            vec![
                desktop(),
                process(20, 1, r"C:\Apps\Example Editor\code.exe", 0.5, 1000),
                process(30, 20, r"C:\Program Files\PowerShell\7\pwsh.exe", 0.0, 10),
                cargo,
                process(
                    41,
                    40,
                    r"C:\Users\someone\.rustup\toolchains\stable\bin\rustc.exe",
                    cpu,
                    100,
                ),
                process(
                    42,
                    40,
                    r"C:\Users\someone\.rustup\toolchains\stable\bin\rustc.exe",
                    cpu,
                    100,
                ),
            ]
        };
        let mut tracker = tracker();
        let mut opened = Vec::new();
        for seconds in (0..=20).step_by(2) {
            // The editor is in the foreground all along; the build is not.
            let update = step(&mut tracker, seconds, &tree(1.5), Some(20), Vec::new());
            opened.extend(update.opened.into_iter().map(|record| (seconds, record)));
        }
        assert_eq!(
            opened.len(),
            1,
            "the editor has not been used for a minute: {opened:?}"
        );
        let (seconds, build) = &opened[0];
        assert_eq!(*seconds, 6);
        assert_eq!(build.program.key, "build:example-project:cargo");
        assert_eq!(build.program.activity.kind, ActivityKind::Build);
        assert_eq!(
            build.program.activity.project.as_deref(),
            Some("example-project")
        );
        assert_eq!(build.foreground_seconds, 0.0);
        assert_eq!(build.started_at, at(0));

        // When the build is over, the session ends where it was last seen, after the grace.
        let quiet = vec![desktop()];
        let mut closed = None;
        for seconds in (22..=60).step_by(2) {
            let update = step(&mut tracker, seconds, &quiet, None, Vec::new());
            if let Some(record) = update.closed.first() {
                closed = Some((seconds, record.clone()));
                break;
            }
        }
        let (seconds, record) = closed.expect("the build ends");
        assert_eq!(seconds, 36, "more than 15 s after it was last seen");
        assert_eq!(record.ended_at, Some(at(20)));
        assert_eq!(record.outcome, SessionOutcome::Ended);
    }

    // Mistake caught: a launcher, its helpers or an updater recorded because they sit in the
    // foreground or burn CPU, which would fill the history with software nobody chose to use.
    #[test]
    fn a_launcher_is_never_recorded() {
        let processes = vec![
            desktop(),
            process(50, 1, r"C:\Program Files (x86)\Steam\steam.exe", 30.0, 1000),
            process(
                51,
                50,
                r"C:\Program Files (x86)\Steam\steamwebhelper.exe",
                30.0,
                1000,
            ),
            process(52, 1, r"C:\Apps\Example App\app_updater.exe", 30.0, 1000),
        ];
        let mut tracker = tracker();
        for seconds in (0..=900).step_by(2) {
            let update = step(&mut tracker, seconds, &processes, Some(50), Vec::new());
            assert!(update.opened.is_empty() && update.continuing.is_empty());
        }
    }

    // Mistake caught: a session that ends at the first gap (a program that restarts a helper),
    // or never ends, or one that keeps a program that is open in the background for no longer
    // than a program in front.
    #[test]
    fn gaps_up_to_the_grace_period_do_not_end_a_session() {
        let mut tracker = tracker();
        let processes = app(1.0);
        let (_, opened) = use_for(&mut tracker, 0, 80, &processes, 10).expect("a session");

        // Ten seconds without the program: still the same session.
        for seconds in [82, 84, 86, 88, 90] {
            let update = step(&mut tracker, seconds, &[desktop()], None, Vec::new());
            assert!(update.closed.is_empty());
        }
        let update = step(&mut tracker, 92, &processes, Some(10), Vec::new());
        assert_eq!(update.continuing.len(), 1);
        assert_eq!(update.continuing[0].id, opened.id);

        // Sixteen seconds is too long for a program that was in the foreground.
        for seconds in (94..=106).step_by(2) {
            assert!(
                step(&mut tracker, seconds, &[desktop()], None, Vec::new())
                    .closed
                    .is_empty()
            );
        }
        let update = step(&mut tracker, 108, &[desktop()], None, Vec::new());
        assert_eq!(update.closed.len(), 1);
        assert_eq!(update.closed[0].id, opened.id);
        assert_eq!(update.closed[0].ended_at, Some(at(92)));
        assert_eq!(
            update.closed[0].total_seconds, 82.0,
            "eighty seconds before the gap and the step after it: the ten seconds closed do not count"
        );
    }

    // Mistake caught: the time a program was closed before its session opened counted as time it
    // ran, so that the total of a session exceeds the time the program ran.
    #[test]
    fn time_with_the_program_closed_before_the_session_opens_does_not_count() {
        let mut tracker = tracker();
        let processes = app(1.0);
        // Twenty seconds of use, twenty seconds with the program closed, then use again.
        assert_eq!(use_for(&mut tracker, 0, 20, &processes, 10), None);
        for seconds in (22..=40).step_by(2) {
            step(&mut tracker, seconds, &[desktop()], None, Vec::new());
        }
        let (opened_at, record) =
            use_for(&mut tracker, 42, 100, &processes, 10).expect("a session");
        assert_eq!(opened_at, 80, "a minute of use in all");
        assert_eq!(record.started_at, at(0));
        assert_eq!(record.foreground_seconds, 60.0);
        assert_eq!(record.total_seconds, 60.0);
    }

    // Mistake caught: a program that ran in the background before it was used counted only from
    // the time it was in front, which leaves out part of the time it ran.
    #[test]
    fn time_in_the_background_before_the_session_opens_counts() {
        let mut tracker = tracker();
        let processes = app(1.0);
        // Ten seconds in front, then forty in the background, then in front again until a minute
        // of use is reached.
        assert_eq!(use_for(&mut tracker, 0, 10, &processes, 10), None);
        for seconds in (12..=50).step_by(2) {
            step(&mut tracker, seconds, &processes, None, Vec::new());
        }
        let (opened_at, record) =
            use_for(&mut tracker, 52, 120, &processes, 10).expect("a session");
        assert_eq!(opened_at, 100, "a minute of use in all");
        assert_eq!(record.foreground_seconds, 60.0);
        assert_eq!(record.total_seconds, 100.0, "all the time it ran");
    }

    // Mistake caught: a crash that is not tied to its session because the log names the program
    // by its first fifteen characters (Linux) or without its spaces (Windows), or one tied to a
    // different program whose name merely begins the same.
    #[test]
    fn the_executable_of_an_event_is_matched_as_the_logs_write_it() {
        for (named, executable) in [
            ("App.EXE", "app"),
            ("averylongexecut", "averylongexecutablename"),
            ("gnome-system-mo", "gnome-system-monitor"),
            ("ExampleGame.exe", "example game"),
        ] {
            assert!(
                same_executable(named, executable),
                "{named} is {executable}"
            );
        }
        for (named, executable) in [
            ("other", "app"),
            ("averylongexecu", "averylongexecutablename"),
            ("tool", "tooling"),
            ("", ""),
        ] {
            assert!(
                !same_executable(named, executable),
                "{named} is not {executable}"
            );
        }
    }

    // Mistake caught: the averages of a game mixed with the time it spent behind another window,
    // which hides how it ran, or the frames of the display while another window is in front taken
    // for the game's or for that other program's.
    #[test]
    fn a_game_is_judged_by_its_time_in_front_and_owns_the_frame_rate_only_then() {
        let mut tracker = tracker();
        let folder = r"C:\Steam\steamapps\common\Example Game";
        tracker.set_games(GameLibrary::new(vec![Game::new(
            Store::Steam,
            "1000",
            "Example Game",
            folder,
        )]));
        let processes = vec![
            desktop(),
            process(60, 1, &format!(r"{folder}\game.exe"), 30.0, 500),
            process(10, 1, APP, 30.0, 1000),
        ];
        // Both sessions open after 30 s of work. The game is in front until 40 s and behind after.
        for seconds in (0..=80).step_by(2) {
            let (front, gpu) = if seconds <= 40 {
                (60, 90.0)
            } else {
                (10, 20.0)
            };
            let readings = vec![
                reading(Metric::GpuUtil, None, gpu),
                reading(Metric::FrameRate, None, gpu),
            ];
            step(&mut tracker, seconds, &processes, Some(front), readings);
        }
        let records = tracker.open_sessions();
        let find = |kind: ActivityKind, metric: Metric| {
            let record = records
                .iter()
                .find(|record| record.program.activity.kind == kind)
                .expect("a session");
            record.stats.iter().find(|series| series.metric == metric)
        };

        let gpu = find(ActivityKind::Game, Metric::GpuUtil).expect("the card");
        assert!(gpu.stats.mean() < 60.0, "the whole session is kept too");
        assert_eq!(gpu.judged().stats.mean(), 90.0);
        assert_eq!(gpu.judged().p95, Some(90.0));
        let frames = find(ActivityKind::Game, Metric::FrameRate).expect("frames");
        assert_eq!((frames.stats.min, frames.stats.max), (90.0, 90.0));

        let app = find(ActivityKind::App, Metric::GpuUtil).expect("the card");
        assert!(app.foreground.is_none(), "told apart for games only");
        assert!(find(ActivityKind::App, Metric::FrameRate).is_none());
    }

    // Mistake caught: the frame rate kept for a game that is not in front, or lost for one that is,
    // such as during the first minute, before its session opens, or shared by two games that take
    // turns in front.
    #[test]
    fn a_game_in_front_is_told_and_a_game_behind_another_program_is_not() {
        let mut tracker = tracker();
        let folder = r"C:\Steam\steamapps\common\Example Game";
        let other = r"C:\Steam\steamapps\common\Another Game";
        tracker.set_games(GameLibrary::new(vec![
            Game::new(Store::Steam, "1000", "Example Game", folder),
            Game::new(Store::Steam, "2000", "Another Game", other),
        ]));
        let processes = vec![
            desktop(),
            process(60, 1, &format!(r"{folder}\game.exe"), 30.0, 500),
            process(70, 1, &format!(r"{other}\other.exe"), 1.0, 500),
            process(10, 1, APP, 1.0, 1000),
        ];
        // The processor use of the game makes it substantial after 30 s.
        for seconds in (0..=28).step_by(2) {
            step(&mut tracker, seconds, &processes, Some(60), Vec::new());
            assert!(tracker.game_in_foreground(), "in front at {seconds}");
        }
        for seconds in (30..=70).step_by(2) {
            step(&mut tracker, seconds, &processes, Some(60), Vec::new());
        }
        assert!(tracker.game_in_foreground());
        assert!(tracker.frames_are_of_a_game());
        step(&mut tracker, 72, &processes, Some(70), Vec::new());
        assert!(tracker.game_in_foreground());
        assert!(
            !tracker.frames_are_of_a_game(),
            "shared with the other game"
        );
        step(&mut tracker, 74, &processes, Some(10), Vec::new());
        assert!(!tracker.game_in_foreground(), "another program is in front");
    }

    #[test]
    fn a_program_that_stays_open_in_the_background_gets_the_longer_grace() {
        let mut tracker = tracker();
        let busy = app(12.0);
        let mut id = None;
        for seconds in (0..=200).step_by(2) {
            let update = step(&mut tracker, seconds, &busy, None, Vec::new());
            if let Some(record) = update.opened.first() {
                id = Some(record.id);
            }
        }
        assert!(
            id.is_some(),
            "twelve percent of the machine for thirty seconds is work"
        );
        assert!(
            step(&mut tracker, 300, &[desktop()], None, Vec::new())
                .closed
                .is_empty()
        );
        let update = step(&mut tracker, 520, &[desktop()], None, Vec::new());
        assert_eq!(update.closed.len(), 1, "gone for more than five minutes");
        assert_eq!(update.closed[0].ended_at, Some(at(200)));
    }

    // Mistake caught: the history of a game split in two when it is updated or moved, so that
    // the hours played before and after cannot be added up or compared.
    #[test]
    fn the_same_game_after_an_update_joins_its_earlier_history() {
        let mut tracker = tracker();
        let before_folder = r"C:\Steam\steamapps\common\Example Game";
        let after_folder = r"D:\Library\steamapps\common\Example Game";
        tracker.set_games(GameLibrary::new(vec![Game::new(
            Store::Steam,
            "1000",
            "Example Game",
            before_folder,
        )]));
        let before = vec![
            desktop(),
            process(60, 1, &format!(r"{before_folder}\game.exe"), 30.0, 500),
        ];
        let mut first = None;
        for seconds in (0..=40).step_by(2) {
            let update = step(&mut tracker, seconds, &before, Some(60), Vec::new());
            first = first.or_else(|| update.opened.first().cloned());
        }
        let first = first.expect("played for a while");
        let mut closed = 0;
        for seconds in (42..=60).step_by(2) {
            closed += step(&mut tracker, seconds, &[desktop()], None, Vec::new())
                .closed
                .len();
        }
        assert_eq!(closed, 1, "the first session ended");

        // The game is updated and moves to another library; its executable is now in `bin`.
        tracker.set_games(GameLibrary::new(vec![Game::new(
            Store::Steam,
            "1000",
            "Example Game",
            after_folder,
        )]));
        let after = vec![
            desktop(),
            process(70, 1, &format!(r"{after_folder}\bin\game.exe"), 30.0, 500),
        ];
        let mut second = None;
        for seconds in (3600..=3640).step_by(2) {
            let update = step(&mut tracker, seconds, &after, Some(70), Vec::new());
            second = second.or_else(|| update.opened.first().cloned());
        }
        let second = second.expect("played again");
        assert_ne!(first.id, second.id, "a new session");
        assert_eq!(first.program.key, second.program.key);
        assert_eq!(
            first.program.activity, second.program.activity,
            "the model's activity is the same"
        );
        assert_eq!(first.program.version.as_deref(), Some("1.0"));
        assert_eq!(second.program.version.as_deref(), Some("2.0"));
        assert_eq!(second.context.program_version.as_deref(), Some("2.0"));
    }

    // Mistake caught: the figures of one activity added to those of another that runs at the
    // same time, or per-core readings that fill a session with hundreds of series.
    #[test]
    fn concurrent_activities_are_measured_on_their_own() {
        let mut tracker = tracker();
        let folder = r"C:\Steam\steamapps\common\Example Game";
        tracker.set_games(GameLibrary::new(vec![Game::new(
            Store::Steam,
            "1000",
            "Example Game",
            folder,
        )]));
        let mut cargo = process(40, 1, r"C:\Users\someone\.cargo\bin\cargo.exe", 6.0, 50);
        cargo.cwd = Some(PathBuf::from("/work/example-project"));
        let processes = vec![
            desktop(),
            process(60, 1, &format!(r"{folder}\game.exe"), 20.0, 100),
            cargo,
            process(
                41,
                40,
                r"C:\Users\someone\.rustup\toolchains\stable\bin\rustc.exe",
                6.0,
                50,
            ),
        ];
        for seconds in (0..=40).step_by(2) {
            let readings = vec![
                reading(Metric::CpuUtil, None, 50.0),
                reading(Metric::CpuCoreUtil, Some("0"), 40.0),
            ];
            step(&mut tracker, seconds, &processes, Some(60), readings);
        }
        let sessions = tracker.open_sessions();
        assert_eq!(sessions.len(), 2);
        let mean = |record: &SessionRecord, metric: Metric| {
            record
                .stats
                .iter()
                .find(|series| series.metric == metric)
                .map(|series| series.stats.mean())
        };
        let game = sessions
            .iter()
            .find(|s| s.program.key == "steam:1000")
            .expect("game");
        let build = sessions
            .iter()
            .find(|s| s.program.key.starts_with("build:"))
            .expect("build");
        assert_eq!(mean(game, Metric::ProcessCpu), Some(20.0));
        assert_eq!(mean(build, Metric::ProcessCpu), Some(12.0));
        assert_eq!(mean(game, Metric::ProcessMem), Some(100.0));
        assert_eq!(mean(build, Metric::ProcessMem), Some(100.0));
        assert!(game.foreground_seconds > 0.0);
        assert_eq!(build.foreground_seconds, 0.0);
        assert!(
            game.stats
                .iter()
                .all(|series| series.metric != Metric::CpuCoreUtil)
        );
    }

    // Mistake caught: statistics that do not match what was read (a count that drops values, a
    // p95 that is not the 95th percentile), a series that is not every ten seconds, or the
    // machine's metrics missing from the session.
    #[test]
    fn a_session_records_statistics_and_a_series_every_ten_seconds() {
        let mut tracker = tracker();
        let processes = app(1.0);
        let mut seconds_opened = None;
        for seconds in (0..=80).step_by(2) {
            let readings = vec![reading(Metric::CpuUtil, None, seconds as f64)];
            let update = step(&mut tracker, seconds, &processes, Some(10), readings);
            if seconds_opened.is_none() && !update.opened.is_empty() {
                seconds_opened = Some(seconds);
            }
        }
        assert_eq!(seconds_opened, Some(60));
        let record = tracker.open_sessions().remove(0);
        let cpu = record
            .stats
            .iter()
            .find(|series| series.metric == Metric::CpuUtil)
            .expect("the machine's CPU");
        // Readings of 60, 62, ..., 80 are the ones taken while the session was open.
        assert_eq!(cpu.stats.count, 11);
        assert_eq!(cpu.stats.min, 60.0);
        assert_eq!(cpu.stats.max, 80.0);
        assert_eq!(cpu.stats.mean(), 70.0);
        assert_eq!(cpu.p95, Some(80.0));
        let process_cpu = record
            .stats
            .iter()
            .find(|series| series.metric == Metric::ProcessCpu)
            .expect("the program's own CPU");
        assert_eq!(process_cpu.stats.mean(), 1.0);

        assert_eq!(record.series.len(), 2);
        assert_eq!(record.series[0].at, at(70));
        assert_eq!(record.series[1].at, at(80));
        let value = |point: &SeriesPoint| {
            point
                .values
                .iter()
                .find(|value| value.metric == Metric::CpuUtil)
                .map(|value| value.value)
        };
        assert_eq!(value(&record.series[0]), Some(65.0));
        assert_eq!(value(&record.series[1]), Some(76.0));
        assert_eq!(record.series_seconds, 10.0);
    }

    // Mistake caught: a counter that explains a stutter kept in the statistics only, so that a
    // spike of the disk or of the interrupts cannot be placed in the time of the session, or the
    // engines of the graphics card merged into one series instead of one for each type.
    #[test]
    fn the_counters_of_a_stutter_are_in_the_statistics_and_the_series_each_engine_apart() {
        let counters = [
            (Metric::DiskReadLatency, None, 4.0),
            (Metric::DiskWriteLatency, None, 6.0),
            (Metric::DiskQueue, None, 2.0),
            (Metric::HardFaults, None, 12.0),
            (Metric::CompressedFaults, None, 900.0),
            (Metric::DiskStall, None, 3.75),
            (Metric::MemStall, None, 2.75),
            (Metric::CpuInterrupt, None, 0.5),
            (Metric::CpuDpc, None, 1.5),
            (Metric::CpuLimit, None, 80.0),
            (Metric::GpuMemShared, None, 1e9),
            (Metric::GpuEngineUtil, Some("3D"), 90.0),
            (Metric::GpuEngineUtil, Some("Copy"), 5.0),
        ];
        let mut tracker = tracker();
        let processes = app(1.0);
        for seconds in (0..=80).step_by(2) {
            let readings = counters
                .iter()
                .map(|(metric, label, value)| reading(*metric, *label, *value))
                .collect();
            step(&mut tracker, seconds, &processes, Some(10), readings);
        }
        let record = tracker.open_sessions().remove(0);
        let point = record.series.last().expect("a point of the series");
        for (metric, label, value) in counters {
            let stats = record
                .stats
                .iter()
                .find(|series| series.metric == metric && series.label.as_deref() == label)
                .unwrap_or_else(|| panic!("{metric:?} {label:?} has no statistics"));
            assert_eq!(stats.stats.mean(), value);
            let kept = point
                .values
                .iter()
                .find(|kept| kept.metric == metric && kept.label.as_deref() == label)
                .unwrap_or_else(|| panic!("{metric:?} {label:?} is not in the series"));
            assert_eq!(kept.value, value);
        }
    }

    // Mistake caught: the series of a session that lasts for days growing with its length (in
    // memory and in every copy of the session), or a merge that loses the latest readings, puts
    // points out of order or changes values that did not change.
    #[test]
    fn a_session_of_days_keeps_at_most_twenty_thousand_points_up_to_its_last_reading() {
        let mut tracker = tracker();
        let processes = app(1.0);
        // 25 000 periods of ten seconds, a point of the series each.
        let end = 25_000 * 10;
        for seconds in (0..=end).step_by(10) {
            let readings = vec![reading(Metric::CpuUtil, None, 40.0)];
            step(&mut tracker, seconds, &processes, Some(10), readings);
        }

        let record = tracker.open_sessions().remove(0);

        assert!(
            record.series.len() <= 20_000,
            "{} points",
            record.series.len()
        );
        assert_eq!(
            record.series_seconds, 20.0,
            "one merge, which doubles the period"
        );
        assert!(record.series.windows(2).all(|pair| pair[0].at < pair[1].at));
        let last = record.series.last().expect("points");
        assert!(last.at >= at(end - 20), "the series reaches the end");
        assert!(record.series.iter().all(|point| {
            point
                .values
                .iter()
                .any(|value| value.metric == Metric::CpuUtil && value.value == 40.0)
        }));
        assert_eq!(tracker.open_progress()[0].series_seconds, 20.0);
        assert!(tracker.open_progress()[0].series.is_empty());
    }

    fn crash(key: &str, seconds: i64, executable: &str) -> Event {
        Event {
            key: key.to_owned(),
            at: at(seconds),
            kind: EventKind::AppCrash,
            severity: Severity::Error,
            source: "test".to_owned(),
            summary: "crashed".to_owned(),
            executable: Some(executable.to_owned()),
            session: None,
        }
    }

    // Mistake caught: a crash that is logged after the program is gone not being tied to its
    // session, a crash of another program being tied to it, or events that happened during the
    // session missing from its context.
    #[test]
    fn a_crash_is_linked_to_the_session_it_ended() {
        let mut tracker = tracker();
        let processes = app(1.0);
        let (_, opened) = use_for(&mut tracker, 0, 80, &processes, 10).expect("a session");
        for seconds in (82..=100).step_by(2) {
            step(&mut tracker, seconds, &[desktop()], None, Vec::new());
        }
        let mut events = vec![
            crash("early", -500, "app.exe"),
            crash("ours", 82, "App.EXE"),
            crash("other", 83, "other.exe"),
        ];
        let amended = tracker.note_events(&mut events);
        assert_eq!(amended.len(), 1);
        assert_eq!(amended[0].id, opened.id);
        assert_eq!(amended[0].outcome, SessionOutcome::Crashed);
        assert_eq!(events[0].session, None, "before the session started");
        assert_eq!(events[1].session, Some(opened.id));
        assert_eq!(events[2].session, None, "another program");
        assert_eq!(
            amended[0].context.events,
            vec!["ours".to_owned(), "other".to_owned()]
        );
    }

    // Mistake caught: a program that crashed, was started again within the grace period and ended
    // normally hours later recorded as crashed, or one that did end in a crash that was logged
    // while its session was open recorded as ended.
    #[test]
    fn only_a_crash_at_the_end_of_a_session_is_its_outcome() {
        for (crashed_at, outcome) in [(90, SessionOutcome::Ended), (300, SessionOutcome::Crashed)] {
            let mut tracker = tracker();
            let processes = app(1.0);
            assert!(use_for(&mut tracker, 0, 90, &processes, 10).is_some());
            if crashed_at == 90 {
                tracker.note_events(&mut [crash("ours", crashed_at, "app.exe")]);
            }
            use_for(&mut tracker, 92, 300, &processes, 10);
            if crashed_at == 300 {
                tracker.note_events(&mut [crash("ours", crashed_at, "app.exe")]);
            }
            let closed = step(&mut tracker, 330, &[desktop()], None, Vec::new()).closed;
            assert_eq!(closed.len(), 1);
            assert_eq!(closed[0].outcome, outcome, "crashed at {crashed_at}");
        }
    }

    // Mistake caught: a clock that is set back, as when it is corrected after the machine started,
    // stopping the series of an open session until the clock catches up, or leaving a session that
    // ends before it started.
    #[test]
    fn a_clock_set_back_moves_the_open_session_and_loses_none_of_it() {
        let mut tracker = tracker();
        let processes = app(1.0);
        let ahead = 3 * 3600;
        let (_, opened) =
            use_for(&mut tracker, ahead, ahead + 80, &processes, 10).expect("a session");
        assert_eq!(opened.started_at, at(ahead));
        // The clock is three hours back from here on.
        use_for(&mut tracker, 80, 120, &processes, 10);

        let update = step(&mut tracker, 150, &[desktop()], None, Vec::new());

        assert_eq!(update.closed.len(), 1);
        let record = &update.closed[0];
        assert_eq!(record.started_at, at(0));
        assert_eq!(record.ended_at, Some(at(120)));
        assert_eq!(record.total_seconds, 120.0);
        let points: Vec<OffsetDateTime> = record.series.iter().map(|point| point.at).collect();
        assert_eq!(points, [70, 80, 90, 100, 110, 120].map(at));
    }

    // Mistake caught: sessions that are lost when the service stops, or reported as having ended
    // normally when nothing is known about how they ended.
    #[test]
    fn stopping_interrupts_the_open_sessions() {
        let mut tracker = tracker();
        let processes = app(1.0);
        let (_, opened) = use_for(&mut tracker, 0, 80, &processes, 10).expect("a session");
        let records = tracker.interrupt(at(90));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, opened.id);
        assert_eq!(records[0].outcome, SessionOutcome::Interrupted);
        assert_eq!(records[0].ended_at, Some(at(90)));
        assert!(tracker.open_sessions().is_empty());
    }

    // Mistake caught: the time a machine slept or the service was stopped counted as use, which
    // would make a program that was in front for forty seconds substantial after a nap.
    #[test]
    fn a_pause_is_not_use() {
        let mut tracker = tracker();
        let processes = app(1.0);
        assert_eq!(use_for(&mut tracker, 0, 40, &processes, 10), None);
        // The machine sleeps for a hundred seconds; the program is in front when it wakes.
        for seconds in [140, 142] {
            let update = step(&mut tracker, seconds, &processes, Some(10), Vec::new());
            assert!(
                update.opened.is_empty(),
                "forty seconds of use and a nap are not a minute"
            );
        }
        // The clock going back counts for nothing either.
        assert!(
            step(&mut tracker, 100, &processes, Some(10), Vec::new())
                .opened
                .is_empty()
        );
    }
}
