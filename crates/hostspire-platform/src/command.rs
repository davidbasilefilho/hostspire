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
}

fn drain<R: Read + Send + 'static>(stream: Option<R>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(stream) = stream {
            // A failed read leaves what was read so far, which is all that can be used.
            let _ = stream.take(MAX_OUTPUT).read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Runs `program` with `arguments` and waits at most `timeout`. The program is never run
/// through a shell, so the arguments cannot be interpreted as commands.
pub(crate) fn run(
    program: &Path,
    arguments: &[&str],
    timeout: Duration,
) -> Result<Captured, String> {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    Ok(Captured {
        success: status.success(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn file_name(program: &Path) -> String {
    program.file_name().map_or_else(
        || "the program".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}
