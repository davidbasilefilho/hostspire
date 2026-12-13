//! The frame rate, which a helper process reads.
//!
//! The AMD driver library leaks about four handles a second while it samples frame rates, and a
//! process cannot take them back. So the service never loads it. It starts a copy of its own
//! program as a helper, which the caller names with [`FpsHelper`] and which calls
//! [`run_fps_helper`]: the helper loads the library and says the frame rate once a second on its
//! standard output, one number a line, `0` when the driver reports none. It ends when its standard
//! input closes, which also happens when the service ends in any way, so it never outlives the
//! service.
//!
//! The service replaces the helper with a fresh one every ten minutes, starting the new one before
//! it ends the old, so that what the library leaked goes with the old process: the handles of the
//! helper never pass what ten minutes hold, and the service holds none of them. A helper that
//! cannot be started, ends or says nothing for ten seconds costs the frame rate and nothing else:
//! the source says why, the service waits with growing delays and starts another, and after five
//! failures it leaves the frame rate alone until tracking is turned off and on again, which is the
//! next time a game is in the foreground. The helper starts and ends with
//! [`Sampler::set_fps_tracking`](crate::Sampler::set_fps_tracking), and runs below normal priority
//! on Windows, so that it never takes time from the game.
//!
//! Reading a tick never waits for the helper: a thread of its own reads the helper's output and
//! keeps the last number, and a tick takes that number.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::command;
use crate::os;
use crate::source::{Context, Source};
use crate::types::{Observation, Quantity, SourceStatus};

const NAME: &str = "amd.adlx";
const PROVIDES: &[Quantity] = &[Quantity::Fps];

/// The program that reads the frame rate and the one argument that makes it do so.
///
/// The program is a copy of the caller's own executable: it calls [`run_fps_helper`] when it is
/// started with `argument`, and does not run the service. The platform has no frame rate without
/// it.
#[derive(Clone, PartialEq, Eq)]
pub struct FpsHelper {
    /// The executable to start.
    pub program: PathBuf,
    /// The argument it is started with, and the only one.
    pub argument: String,
}

impl fmt::Debug for FpsHelper {
    /// Leaves the program out: its path can hold the name of the user, and a configuration is
    /// written to logs with `{:?}`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FpsHelper")
            .field("argument", &self.argument)
            .finish_non_exhaustive()
    }
}

/// Why the frame rate helper ended.
#[derive(Debug, thiserror::Error)]
pub enum FpsHelperError {
    /// This system has no frame rate to read, or its driver does not start.
    #[error("the frame rate cannot be read: {0}")]
    Unavailable(String),
    /// A number could not be written to the program that started the helper.
    #[error("the frame rate could not be written: {0}")]
    Output(#[from] io::Error),
}

/// What the helper reads the frame rate from.
pub(crate) trait FrameRate {
    /// The frame rate of the application that is drawing, and `Ok(None)` when the driver reports
    /// none.
    fn read(&mut self) -> Result<Option<i32>, String>;
}

/// How often the helper says the frame rate.
const HELPER_PERIOD: Duration = Duration::from_secs(1);

/// How long a helper whose input ended has to end by itself before it ends whatever it does.
const HELPER_LEAVES: Duration = Duration::from_secs(2);

/// Reads the frame rate and says it once a second on standard output, one number a line (`0` when
/// the driver reports none), until standard input closes. The caller's program calls this when it
/// is started as the helper that [`FpsHelper`] names, and does nothing else.
///
/// # Errors
///
/// [`FpsHelperError::Unavailable`] when this system has no frame rate to read or its driver does
/// not start, and [`FpsHelperError::Output`] when a number cannot be written.
pub fn run_fps_helper() -> Result<(), FpsHelperError> {
    let mut reader = os::frame_rate().map_err(FpsHelperError::Unavailable)?;
    let ended = watch_input(io::stdin(), || {
        // `serve` hears the end of the input between two readings. A driver that never answers
        // keeps it from that, and nothing else would end a helper whose program is gone.
        thread::sleep(HELPER_LEAVES);
        std::process::exit(0);
    });
    serve(&mut *reader, &ended, io::stdout().lock(), HELPER_PERIOD)
}

/// Says what `reader` reads, one number a line every `period`, until `ended` is disconnected.
fn serve<W: Write>(
    reader: &mut dyn FrameRate,
    ended: &Receiver<()>,
    mut output: W,
    period: Duration,
) -> Result<(), FpsHelperError> {
    loop {
        let fps = reader.read().map_err(FpsHelperError::Unavailable)?;
        writeln!(output, "{}", fps.unwrap_or(0))?;
        output.flush()?;
        match ended.recv_timeout(period) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// A receiver that is disconnected when `input` ends, which is how the helper learns that the
/// program that started it is gone or has no more use for it. `then` runs after that, on the
/// thread that watched.
fn watch_input(
    mut input: impl Read + Send + 'static,
    then: impl FnOnce() + Send + 'static,
) -> Receiver<()> {
    let (sender, receiver) = mpsc::channel::<()>();
    // A thread that cannot be started drops the sender with its closure, which reads as the end of
    // the input: a helper that cannot watch its input ends rather than outlive its program.
    let _ = thread::Builder::new()
        .name("fps-input".to_owned())
        .spawn(move || {
            let kept = sender;
            let mut buffer = [0_u8; 64];
            loop {
                match input.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            drop(kept);
            then();
        });
    receiver
}

/// Accepts what a display can plausibly run at; anything else is a glitch, not a reading.
fn plausible(fps: i32) -> Option<f64> {
    (1..=2_000).contains(&fps).then(|| f64::from(fps))
}

/// How the helper is run and replaced.
#[derive(Debug, Clone, Copy)]
struct Policy {
    /// How long a helper lives before a fresh one replaces it.
    lifetime: Duration,
    /// How long a helper may say nothing before it counts as hung.
    silence: Duration,
    /// The wait after the first failure; each failure after it doubles the wait.
    first_delay: Duration,
    /// The longest wait.
    longest_delay: Duration,
    /// How many failures end the tries.
    failures: u32,
    /// How long a helper that was told to end has to do so before it is killed.
    leave: Duration,
}

impl Policy {
    const PRODUCT: Policy = Policy {
        lifetime: Duration::from_secs(10 * 60),
        silence: Duration::from_secs(10),
        first_delay: Duration::from_secs(2),
        longest_delay: Duration::from_secs(60),
        failures: 5,
        leave: Duration::from_secs(3),
    };

    /// The wait after the `failures`th failure.
    fn delay_after(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(16);
        self.first_delay
            .saturating_mul(1_u32 << doublings)
            .min(self.longest_delay)
    }
}

/// A number the helper said, and when it came.
#[derive(Debug, Clone, Copy)]
struct Said {
    fps: i32,
    at: Instant,
}

/// The last number the helper said.
type Latest = Arc<Mutex<Option<Said>>>;

fn locked(latest: &Latest) -> MutexGuard<'_, Option<Said>> {
    latest.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The most of a helper's output that is read. It says a few bytes a second and lives ten minutes,
/// so a helper that says more is broken, and the memory of the service does not follow it.
const MOST_OUTPUT: u64 = 1024 * 1024;

/// Reads the output of a helper on a thread of its own, which ends when the output does.
fn listen(output: ChildStdout, latest: Latest) -> io::Result<()> {
    thread::Builder::new()
        .name("fps-helper-output".to_owned())
        .spawn(move || {
            for line in BufReader::new(output.take(MOST_OUTPUT)).lines() {
                let Ok(line) = line else {
                    break;
                };
                // Anything that is not a number is not the helper's reading.
                if let Ok(fps) = line.trim().parse::<i32>() {
                    *locked(&latest) = Some(Said {
                        fps,
                        at: Instant::now(),
                    });
                }
            }
        })
        .map(|_| ())
}

/// A helper process that is running.
struct Helper {
    child: Child,
    /// Closing it is how the helper is asked to end.
    input: Option<ChildStdin>,
    latest: Latest,
    started: Instant,
}

impl Helper {
    fn start(helper: &FpsHelper, now: Instant) -> Result<Helper, String> {
        let mut child = command::background(&helper.program)
            .arg(&helper.argument)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("the frame rate helper could not be started: {error}"))?;
        let latest = Latest::default();
        let listening = child
            .stdout
            .take()
            .map(|output| listen(output, Arc::clone(&latest)));
        if !matches!(listening, Some(Ok(()))) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the output of the frame rate helper could not be read".to_owned());
        }
        Ok(Helper {
            input: child.stdin.take(),
            child,
            latest,
            started: now,
        })
    }

    fn said(&self) -> Option<Said> {
        *locked(&self.latest)
    }

    /// How long the helper has said nothing: since its last number, or since it started.
    fn silent_for(&self, now: Instant) -> Duration {
        now.duration_since(self.said().map_or(self.started, |said| said.at))
    }

    /// Whether the process is gone, or cannot be asked.
    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Asks the helper to end by closing its input.
    fn close_input(&mut self) {
        drop(self.input.take());
    }
}

impl Drop for Helper {
    /// A helper never outlives its handle: what was not asked to end, or did not, is killed.
    fn drop(&mut self) {
        self.close_input();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The frame rate, from a helper process that this source starts, watches and replaces.
pub(crate) struct FpsSource {
    helper: FpsHelper,
    policy: Policy,
    /// Whether the system can give a frame rate at all, and if not why.
    support: Result<(), String>,
    tracking: bool,
    current: Option<Helper>,
    /// Helpers that were told to end, with the moment they were.
    retiring: Vec<(Helper, Instant)>,
    /// Failures in this stretch of tracking.
    failures: u32,
    /// The earliest moment to start a helper again after a failure.
    retry_at: Option<Instant>,
    last_failure: Option<String>,
}

impl FpsSource {
    /// A source whose helper is `helper`. It starts nothing until tracking is turned on.
    pub(crate) fn new(helper: FpsHelper) -> FpsSource {
        FpsSource::with_policy(helper, Policy::PRODUCT, os::frame_rate_support())
    }

    fn with_policy(helper: FpsHelper, policy: Policy, support: Result<(), String>) -> FpsSource {
        FpsSource {
            helper,
            policy,
            support,
            tracking: false,
            current: None,
            retiring: Vec::new(),
            failures: 0,
            retry_at: None,
            last_failure: None,
        }
    }

    fn set_tracking(&mut self, on: bool, now: Instant) {
        if on == self.tracking {
            return;
        }
        self.tracking = on;
        if on {
            // A new stretch of tracking forgives the failures of the last one.
            self.failures = 0;
            self.retry_at = None;
            self.last_failure = None;
        } else if let Some(helper) = self.current.take() {
            self.retire(helper, now, false);
        }
    }

    fn given_up(&self) -> bool {
        self.failures >= self.policy.failures
    }

    /// Looks after the helpers: reaps those that ended, notices one that ended or went silent, and
    /// starts a helper when there is none or the one there is has lived its time. It never waits.
    fn maintain(&mut self, now: Instant) {
        self.reap(now);
        if !self.tracking || self.support.is_err() || self.given_up() {
            return;
        }
        self.watch(now);
        let due = match &self.current {
            None => true,
            Some(helper) => now.duration_since(helper.started) >= self.policy.lifetime,
        };
        if due && self.retry_at.is_none_or(|at| now >= at) {
            self.start(now);
        }
    }

    /// A helper that ended or said nothing for too long is a failure, and is gone.
    fn watch(&mut self, now: Instant) {
        let Some(helper) = &mut self.current else {
            return;
        };
        let reason = if helper.exited() {
            "the frame rate helper ended"
        } else if helper.silent_for(now) > self.policy.silence {
            "the frame rate helper said nothing for too long"
        } else {
            return;
        };
        if let Some(helper) = self.current.take() {
            self.retire(helper, now, true);
        }
        self.fail(now, reason.to_owned());
    }

    /// Starts a helper. The one that runs, if any, keeps running until the fresh one is up, so that
    /// no reading is missed between them.
    fn start(&mut self, now: Instant) {
        match Helper::start(&self.helper, now) {
            Ok(fresh) => {
                if let Some(old) = self.current.replace(fresh) {
                    self.retire(old, now, false);
                }
            }
            Err(reason) => self.fail(now, reason),
        }
    }

    fn fail(&mut self, now: Instant, reason: String) {
        self.failures += 1;
        self.retry_at = Some(now + self.policy.delay_after(self.failures));
        self.last_failure = Some(reason);
        if self.given_up()
            && let Some(helper) = self.current.take()
        {
            self.retire(helper, now, true);
        }
    }

    /// Asks `helper` to end, and kills it at once when `kill` says so. It is dropped, and killed if
    /// it still runs, when it has ended or has had [`Policy::leave`].
    fn retire(&mut self, mut helper: Helper, now: Instant, kill: bool) {
        helper.close_input();
        if kill {
            let _ = helper.child.kill();
        }
        self.retiring.push((helper, now));
    }

    fn reap(&mut self, now: Instant) {
        let leave = self.policy.leave;
        self.retiring
            .retain_mut(|(helper, since)| !helper.exited() && now.duration_since(*since) < leave);
    }
}

impl Source for FpsSource {
    fn set_fps_tracking(&mut self, on: bool) {
        self.set_tracking(on, Instant::now());
    }

    fn read(&mut self, context: &mut Context, out: &mut Vec<Observation>) -> SourceStatus {
        let now = Instant::now();
        self.maintain(now);
        if let Err(reason) = &self.support {
            return SourceStatus::unavailable(NAME, PROVIDES, reason.clone());
        }
        if !self.tracking {
            return SourceStatus::unavailable(
                NAME,
                PROVIDES,
                "the frame rate is read while a game that has a session open is in the foreground, and it is not now",
            );
        }
        let last_failure = self.last_failure.as_deref().unwrap_or("it is starting");
        if self.given_up() {
            return SourceStatus::unavailable(
                NAME,
                PROVIDES,
                format!(
                    "the frame rate helper failed {} times, so it is left alone until a game is next in the foreground: {last_failure}",
                    self.failures
                ),
            );
        }
        let Some(helper) = &self.current else {
            return SourceStatus::unavailable(
                NAME,
                PROVIDES,
                format!("the frame rate helper is not running: {last_failure}"),
            );
        };
        let heard = helper
            .said()
            .filter(|said| now.duration_since(said.at) <= self.policy.silence);
        if let Some(said) = heard
            && let Some(fps) = plausible(said.fps)
        {
            // The driver reports the frame rate of the system, not of one adapter; it is tied to
            // the only GPU when there is one.
            out.extend(Observation::new(Quantity::Fps, context.gpus.only(), fps));
        }
        SourceStatus::working(NAME, PROVIDES)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A reader that says what it was given, and hangs up the input of `serve` before its
    /// `hang_up_at`th reading.
    struct Scripted {
        readings: VecDeque<Result<Option<i32>, String>>,
        reads: usize,
        hang_up_at: usize,
        input: Option<mpsc::Sender<()>>,
    }

    impl FrameRate for Scripted {
        fn read(&mut self) -> Result<Option<i32>, String> {
            if self.reads == self.hang_up_at {
                drop(self.input.take());
            }
            self.reads += 1;
            self.readings.pop_front().unwrap_or(Ok(None))
        }
    }

    // Mistake caught: a number that is not one per line (the helper's reading cannot be told
    // from the next), a reading the driver does not give left out instead of said as 0, or a
    // helper that goes on when it can no longer read, so that nobody learns that it is useless.
    #[test]
    fn the_helper_says_one_number_a_line_and_ends_when_it_cannot_read() {
        let (hang_up, ended) = mpsc::channel::<()>();
        let mut reader = Scripted {
            readings: VecDeque::from([Ok(Some(60)), Ok(None), Ok(Some(61))]),
            reads: 0,
            hang_up_at: 2,
            input: Some(hang_up),
        };
        let mut output = Vec::new();
        serve(&mut reader, &ended, &mut output, Duration::from_millis(5)).expect("it ends cleanly");
        assert_eq!(String::from_utf8(output).expect("text"), "60\n0\n61\n");

        let (_kept, ended) = mpsc::channel::<()>();
        let mut failing = Scripted {
            readings: VecDeque::from([Err("no driver".to_owned())]),
            reads: 0,
            hang_up_at: usize::MAX,
            input: None,
        };
        let result = serve(
            &mut failing,
            &ended,
            Vec::<u8>::new(),
            Duration::from_millis(5),
        );
        assert!(matches!(result, Err(FpsHelperError::Unavailable(_))));
    }

    /// Says 60 for as long as it is asked to.
    struct Steady;

    impl FrameRate for Steady {
        fn read(&mut self) -> Result<Option<i32>, String> {
            Ok(Some(60))
        }
    }

    // Mistake caught: a helper that outlives the service, which would hold the driver and its
    // handles for as long as the machine runs: it must end when its input closes, the one thing
    // that still happens when the service is killed.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_helper_ends_when_its_input_closes() {
        let (input, hang_up) = io::pipe().expect("a pipe");
        let (then, went_on) = mpsc::channel::<()>();
        let ended = watch_input(input, move || {
            let _ = then.send(());
        });
        let (done, finished) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let mut output = Vec::new();
            let result = serve(&mut Steady, &ended, &mut output, Duration::from_millis(20));
            let _ = done.send(());
            (result.is_ok(), output)
        });

        thread::sleep(Duration::from_millis(150));
        assert!(
            finished.try_recv().is_err(),
            "the helper ended while its input was open"
        );
        drop(hang_up);
        assert!(
            finished.recv_timeout(Duration::from_secs(10)).is_ok(),
            "the helper did not end when its input closed"
        );
        assert!(
            went_on.recv_timeout(Duration::from_secs(10)).is_ok(),
            "nothing would end a helper whose driver does not answer"
        );
        let (cleanly, output) = worker.join().expect("the thread of the helper");
        assert!(cleanly);
        let output = String::from_utf8(output).expect("text");
        assert!(output.lines().count() >= 2);
        assert!(output.lines().all(|line| line == "60"));
    }

    // Mistake caught: a wait that stays the same after each failure, which starts a helper that
    // cannot work again and again, or one that overflows for a count nobody expects.
    #[test]
    fn the_wait_after_a_failure_grows_and_stops_growing() {
        let policy = Policy::PRODUCT;
        assert!(policy.delay_after(1) < policy.delay_after(2));
        assert!(policy.delay_after(2) < policy.delay_after(3));
        assert_eq!(policy.delay_after(u32::MAX), policy.longest_delay);
    }

    #[cfg(unix)]
    mod processes {
        use std::path::Path;

        use super::super::*;
        use crate::types::SourceState;

        /// Short times, so that the tests of a helper that is replaced, silent or dead take
        /// seconds and not minutes.
        fn quick() -> Policy {
            Policy {
                lifetime: Duration::from_millis(500),
                silence: Duration::from_millis(400),
                first_delay: Duration::from_millis(20),
                longest_delay: Duration::from_millis(100),
                failures: 5,
                leave: Duration::from_millis(300),
            }
        }

        /// The shell runs the script, so that no file written by this test is executed, which can
        /// fail while another test starts a program.
        fn shell(script: &Path) -> FpsHelper {
            FpsHelper {
                program: PathBuf::from("/bin/sh"),
                argument: script.to_string_lossy().into_owned(),
            }
        }

        fn script(folder: &Path, name: &str, body: &str) -> PathBuf {
            let path = folder.join(name);
            std::fs::write(&path, body).expect("write the script");
            path
        }

        /// Says `number` every 50 ms and ends when its input closes, as the real helper does.
        fn steady(counter: &Path, number: &str) -> String {
            format!(
                "echo started >> \"{counter}\"\nwhile :; do echo {number}; sleep 0.05; done &\nloop=$!\ncat > /dev/null\nkill $loop\n",
                counter = counter.display()
            )
        }

        fn spawned(counter: &Path) -> usize {
            std::fs::read_to_string(counter).map_or(0, |text| text.lines().count())
        }

        /// Looks after `source` until `done` holds or twenty seconds pass.
        fn until(source: &mut FpsSource, done: impl Fn(&FpsSource) -> bool) -> bool {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                source.maintain(Instant::now());
                if done(source) {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        }

        /// What the helper of `source` said last.
        fn said(source: &FpsSource) -> Option<i32> {
            source.current.as_ref()?.said().map(|said| said.fps)
        }

        fn tick(source: &mut FpsSource) -> (SourceStatus, Vec<Observation>) {
            let mut out = Vec::new();
            let status = source.read(&mut Context::default(), &mut out);
            (status, out)
        }

        // Mistake caught: a helper that is never replaced, so that its handles grow with the
        // time a game is played, or one that is ended before the fresh one is up (a gap in the
        // readings), or one that is left running after it was asked to end.
        #[test]
        #[cfg_attr(miri, ignore)]
        fn a_helper_is_replaced_by_a_fresh_one_and_the_old_one_ends_when_its_input_closes() {
            let folder = tempfile::tempdir().expect("temp dir");
            let counter = folder.path().join("started");
            // The number is the process id of the script, which tells the helpers apart.
            let path = script(folder.path(), "helper.sh", &steady(&counter, "$$"));
            let policy = Policy {
                // Only a helper that ends because its input closed leaves in time, and one that
                // is merely slow is not taken for a silent one.
                leave: Duration::from_secs(60),
                silence: Duration::from_secs(5),
                ..quick()
            };
            let mut source = FpsSource::with_policy(shell(&path), policy, Ok(()));
            source.set_tracking(true, Instant::now());

            assert!(until(&mut source, |source| said(source).is_some()));
            let first = said(&source).expect("a number");
            assert!(
                until(&mut source, |source| said(source)
                    .is_some_and(|pid| pid != first)),
                "the helper was never replaced"
            );
            assert_eq!(source.failures, 0, "a replacement is not a failure");
            // No further replacement, so that the old helpers are the only ones to end.
            source.policy.lifetime = Duration::from_secs(60);
            assert!(
                until(&mut source, |source| source.retiring.is_empty()),
                "the old helper did not end"
            );
        }

        // Mistake caught: the number of a helper that is not plausible (zero is what the helper
        // says when the driver reports none) taken for a frame rate, a number that is plausible
        // not given, or a tick that waits for the helper.
        #[test]
        #[cfg_attr(miri, ignore)]
        fn the_frame_rate_is_the_last_number_the_helper_said_when_it_is_plausible() {
            let folder = tempfile::tempdir().expect("temp dir");
            let counter = folder.path().join("started");
            // The helper is not replaced while the tick reads what it said.
            let policy = Policy {
                lifetime: Duration::from_secs(60),
                silence: Duration::from_secs(5),
                ..quick()
            };
            for (number, expected) in [("60", Some(60.0)), ("0", None)] {
                let path = script(folder.path(), "helper.sh", &steady(&counter, number));
                let mut source = FpsSource::with_policy(shell(&path), policy, Ok(()));
                source.set_tracking(true, Instant::now());
                assert!(until(&mut source, |source| said(source).is_some()));

                let (status, out) = tick(&mut source);

                assert_eq!(status.state, SourceState::Working);
                let frame_rates: Vec<f64> = out.iter().map(|reading| reading.value).collect();
                assert_eq!(frame_rates, expected.into_iter().collect::<Vec<f64>>());
            }
        }

        // Mistake caught: a helper that cannot be started, ends or goes silent stopping the tick
        // or the other sources, or tried again for ever, or never again after the one session in
        // which it failed.
        #[test]
        #[cfg_attr(miri, ignore)]
        fn a_helper_that_is_missing_dies_or_goes_silent_costs_the_frame_rate_and_nothing_else() {
            let folder = tempfile::tempdir().expect("temp dir");
            let counter = folder.path().join("started");
            let dies = script(
                folder.path(),
                "dies.sh",
                &format!("echo started >> \"{}\"\necho 60\n", counter.display()),
            );
            let hangs = script(
                folder.path(),
                "hangs.sh",
                &format!(
                    "echo started >> \"{}\"\necho 60\nexec sleep 60\n",
                    counter.display()
                ),
            );
            let missing = FpsHelper {
                program: folder.path().join("no-such-program"),
                argument: "--frame-rate".to_owned(),
            };
            for (what, helper) in [
                ("missing", missing),
                ("dies", shell(&dies)),
                ("hangs", shell(&hangs)),
            ] {
                let _ = std::fs::remove_file(&counter);
                let mut source = FpsSource::with_policy(helper, quick(), Ok(()));
                source.set_tracking(true, Instant::now());

                assert!(
                    until(&mut source, FpsSource::given_up),
                    "{what}: the tries never ended"
                );
                let (status, out) = tick(&mut source);
                assert!(
                    matches!(status.state, SourceState::Unavailable { .. }),
                    "{what}: the source says that it works"
                );
                assert!(out.is_empty(), "{what}: a reading came from nowhere");
                if what != "missing" {
                    thread::sleep(Duration::from_millis(400));
                    source.maintain(Instant::now());
                    assert_eq!(spawned(&counter), 5, "{what}: started after it gave up");
                }

                // The next stretch of tracking tries again.
                source.set_tracking(false, Instant::now());
                source.set_tracking(true, Instant::now());
                assert_eq!(source.failures, 0, "{what}: the failures were kept");
                assert!(
                    until(&mut source, |source| source.current.is_some()
                        || source.failures > 0),
                    "{what}: no new try"
                );
            }
        }
    }
}
