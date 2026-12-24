//! The program in front, as the compositor says.
//!
//! Wayland has no way for a program to ask which window has the focus, on purpose, so only the
//! compositor can tell. Hyprland answers on a socket of the person who runs it. Of its answer only
//! the process id of the window is kept: the title, which is in the same answer, is skipped while
//! the text is read and goes nowhere.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

use crate::source::ForegroundSource;

/// The two questions, in one request. The second tells that the screen is locked, when the window
/// that had the focus still counts as active and nobody uses it.
const QUESTIONS: &[u8] = b"[[BATCH]]j/activewindow;j/locked";

/// What hostspire keeps of the answers. Every other field is skipped.
#[derive(Debug, Default, Deserialize)]
struct Answer {
    /// The process of the window; absent when no window has the focus, and -1 when the compositor
    /// does not know it.
    pid: Option<i64>,
    locked: Option<bool>,
}

/// The process of the window in front, from the answers of Hyprland: `None` when no window has the
/// focus or the screen is locked. An error when the text holds no answer.
pub(crate) fn parse_answers(text: &[u8]) -> Result<Option<u32>, String> {
    let mut pid = None;
    let mut locked = false;
    let mut answers = 0;
    for answer in serde_json::Deserializer::from_slice(text).into_iter::<Answer>() {
        // The error of the parser could quote the text, so it is not repeated.
        let answer = answer.map_err(|_| "Hyprland answered something else than JSON".to_owned())?;
        answers += 1;
        pid = pid.or(answer.pid);
        locked |= answer.locked.unwrap_or(false);
    }
    if answers == 0 {
        return Err("Hyprland gave no answer".to_owned());
    }
    Ok(pid
        .filter(|_| !locked)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0))
}

/// The sockets of the instances of Hyprland under `runtime`, the instance `signature` names first
/// and then the newest. An instance that crashed leaves its folder behind, and the service can have
/// started before the compositor, so the environment alone does not tell which one runs.
pub(crate) fn sockets(runtime: &Path, signature: Option<&str>) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(runtime.join("hypr")) else {
        return Vec::new();
    };
    let mut found: Vec<(bool, Option<SystemTime>, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let named = signature.is_some_and(|name| entry.file_name().to_string_lossy() == name);
            let socket = entry.path().join(".socket.sock");
            let made = fs::symlink_metadata(&socket).ok()?.modified().ok();
            Some((named, made, socket))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .rev()
        .map(|(_, _, socket)| socket)
        .collect()
}

/// Sends `question` to the socket and reads the answer to its end. A compositor that hangs is given
/// up after a moment, so that it does not hold back the other readings.
#[cfg(unix)]
fn ask(socket: &Path, question: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const PATIENCE: Duration = Duration::from_millis(250);
    /// More than the answers can be, titles included.
    const MOST_BYTES: u64 = 256 * 1024;

    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(question)?;
    let mut answer = Vec::with_capacity(4096);
    stream.take(MOST_BYTES).read_to_end(&mut answer)?;
    Ok(answer)
}

/// The tests compile this module on Windows too, which has no such socket in the library.
#[cfg(not(unix))]
fn ask(_socket: &Path, _question: &[u8]) -> std::io::Result<Vec<u8>> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The window in front, from Hyprland.
pub(crate) struct Hyprland {
    runtime: Option<PathBuf>,
    signature: Option<String>,
    /// The socket that answered last.
    socket: Option<PathBuf>,
}

impl Hyprland {
    /// `runtime` is the folder that the session keeps its sockets in.
    pub(crate) fn new(runtime: Option<PathBuf>, signature: Option<String>) -> Hyprland {
        Hyprland {
            runtime,
            signature,
            socket: None,
        }
    }
}

impl ForegroundSource for Hyprland {
    fn pid(&mut self) -> Result<Option<u32>, String> {
        if let Some(answer) = self
            .socket
            .as_deref()
            .and_then(|socket| ask(socket, QUESTIONS).ok())
        {
            return parse_answers(&answer);
        }
        self.socket = None;
        let candidates = self
            .runtime
            .as_deref()
            .map(|runtime| sockets(runtime, self.signature.as_deref()))
            .unwrap_or_default();
        if candidates.is_empty() {
            return Err(
                "the window in front is read from Hyprland, which is not running; Wayland tells no program about it and hostspire does not read other desktops yet"
                    .to_owned(),
            );
        }
        for socket in candidates {
            if let Ok(answer) = ask(&socket, QUESTIONS) {
                self.socket = Some(socket);
                return parse_answers(&answer);
            }
        }
        Err("Hyprland does not answer on its socket".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mistake caught: the program behind a locked screen counted as used all night, an empty
    // workspace taken for a failure of the source, or a process id of -1 wrapped into a real one.
    #[test]
    fn the_window_in_front_is_its_process_and_nothing_while_locked_or_empty() {
        let window =
            r#"{"address": "0x1", "title": "A {private} title", "pid": 4321, "xwayland": false}"#;
        let answers = |first: &str, locked: bool| {
            parse_answers(format!("{first}\n\n\n{{\n\"locked\": {locked}\n}}\n\n").as_bytes())
        };
        assert_eq!(answers(window, false), Ok(Some(4321)));
        assert_eq!(answers(window, true), Ok(None));
        assert_eq!(answers("{}", false), Ok(None));
        assert_eq!(answers(r#"{"pid": -1}"#, false), Ok(None));
        assert!(parse_answers(b"").is_err());
        let error = parse_answers(b"unknown request: private").expect_err("not JSON");
        assert!(!error.contains("private"), "the answer is not repeated");
    }

    // Mistake caught: the folder of an instance that crashed hiding the one that runs, or the
    // instance of this session passed over for a newer one.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_instance_of_the_session_is_asked_first_and_folders_without_a_socket_never() {
        let runtime = tempfile::tempdir().expect("a folder");
        for instance in ["first", "second", "crashed"] {
            fs::create_dir_all(runtime.path().join("hypr").join(instance)).expect("a folder");
        }
        for instance in ["first", "second"] {
            let socket = runtime
                .path()
                .join("hypr")
                .join(instance)
                .join(".socket.sock");
            fs::write(socket, "").expect("a file in place of the socket");
        }
        let instances = |signature: Option<&str>| -> Vec<String> {
            sockets(runtime.path(), signature)
                .iter()
                .filter_map(|socket| socket.parent()?.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(instances(Some("first"))[0], "first");
        assert_eq!(instances(Some("second"))[0], "second");
        assert_eq!(instances(None).len(), 2);
        assert!(sockets(&runtime.path().join("none"), None).is_empty());
    }

    // Mistake caught: a request that Hyprland does not see the end of, or an answer read only up
    // to the first write, by a compositor that answers in two parts.
    #[test]
    #[cfg(unix)]
    #[cfg_attr(miri, ignore)]
    fn a_compositor_that_answers_in_parts_is_heard_to_the_end() {
        use std::io::{Read, Write};

        let runtime = tempfile::tempdir().expect("a folder");
        let folder = runtime.path().join("hypr/instance");
        fs::create_dir_all(&folder).expect("a folder");
        let listener =
            std::os::unix::net::UnixListener::bind(folder.join(".socket.sock")).expect("a socket");
        let compositor = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a client");
            let mut question = vec![0; QUESTIONS.len()];
            stream.read_exact(&mut question).expect("the question");
            stream.write_all(b"{\"pid\": 77, ").expect("one part");
            stream
                .write_all(b"\"title\": \"x\"}\n\n\n{\"locked\": false}")
                .expect("the other");
            question
        });
        let mut source = Hyprland::new(Some(runtime.path().to_path_buf()), None);
        assert_eq!(source.pid(), Ok(Some(77)));
        assert_eq!(compositor.join().expect("no panic"), QUESTIONS);
    }
}
