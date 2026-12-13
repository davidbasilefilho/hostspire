//! Runs a program by its full path, with a time limit and bounded output.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Upper bound on what is kept of each output stream.
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;

/// What a finished program printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Captured {
    /// Whether it exited with status zero.
    pub success: bool,
    /// Standard output, lossily decoded.
    pub stdout: String,
    /// Standard error, lossily decoded.
    pub stderr: String,
    /// Standard output was longer than what is kept, so its end is missing. The program is then
    /// likely to report a failure, because nobody read the rest.
    pub cut: bool,
}

fn drain<R: Read + Send + 'static>(stream: Option<R>) -> thread::JoinHandle<(String, bool)> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(stream) = stream {
            // A failed read leaves what was read so far, which is all that can be used.
            let _ = stream.take(MAX_OUTPUT).read_to_end(&mut bytes);
        }
        let cut = bytes.len() as u64 >= MAX_OUTPUT;
        (String::from_utf8_lossy(&bytes).into_owned(), cut)
    })
}

/// The process creation flag that gives a console program a console without a window. The service
/// has no console of its own, so Windows would open a window for every program it runs.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A command that runs `program`, with no window. Every program this crate starts is started
/// from here, so the flag is set once.
#[cfg(windows)]
fn command(program: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// A command that runs `program`.
#[cfg(not(windows))]
fn command(program: &Path) -> Command {
    Command::new(program)
}

/// The process creation flag for a priority below normal.
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY: u32 = 0x0000_4000;

/// A command for a helper that runs beside the service for as long as it lives: no window and, on
/// Windows, a priority below normal, so that it never takes time from the program that the person
/// is using. Other systems have no helper to run this way, so they keep the priority they have.
#[cfg(windows)]
pub(crate) fn background(program: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut process = command(program);
    // The flags replace those that `command` set, so the window flag is named again.
    process.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY);
    process
}

/// A command for a helper that runs beside the service; see the Windows version.
#[cfg(not(windows))]
pub(crate) fn background(program: &Path) -> Command {
    command(program)
}

/// How a program is started besides its arguments.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Setup<'a> {
    /// The folder it runs in; `None` keeps the folder of this process.
    pub directory: Option<&'a Path>,
    /// Variables it gets in addition to the environment this process has.
    pub environment: &'a [(&'a str, &'a str)],
}

/// Runs `program` with `arguments` and waits at most `timeout`. The program is never run
/// through a shell, so the arguments cannot be interpreted as commands. On Windows it gets no
/// window.
pub(crate) fn run(
    program: &Path,
    arguments: &[&str],
    timeout: Duration,
) -> Result<Captured, String> {
    run_with(program, arguments, timeout, Setup::default())
}

/// As [`run`], in the folder and with the variables of `setup`.
pub(crate) fn run_with(
    program: &Path,
    arguments: &[&str],
    timeout: Duration,
    setup: Setup<'_>,
) -> Result<Captured, String> {
    let mut process = command(program);
    process
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(directory) = setup.directory {
        process.current_dir(directory);
    }
    for (name, value) in setup.environment {
        process.env(name, value);
    }
    let mut child = process
        .spawn()
        .map_err(|error| format!("{} could not be started: {error}", file_name(program)))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} did not answer in time", file_name(program)));
            }
            Err(error) => {
                return Err(format!(
                    "{} could not be waited for: {error}",
                    file_name(program)
                ));
            }
        }
    };
    let (stdout, cut) = stdout.join().unwrap_or_default();
    let (stderr, _) = stderr.join().unwrap_or_default();
    Ok(Captured {
        success: status.success(),
        stdout,
        stderr,
        cut,
    })
}

fn file_name(program: &Path) -> String {
    program.file_name().map_or_else(
        || "the program".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}
