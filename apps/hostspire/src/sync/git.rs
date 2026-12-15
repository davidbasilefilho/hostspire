//! Runs `git` and `gh` as child processes: hardened, without prompts, and cancellable.
//!
//! Nothing here sleeps or retries. The only thread is a helper that feeds the input of one command
//! and ends with it, so a large input cannot wait forever on a full pipe. Nothing is written to
//! disk to feed a command. Network limits are git's own (`http.lowSpeed*`, the ssh connect timeout
//! and keep-alive), and a [`Cancel`] token lets the daemon's supervisor end a call that does not
//! finish within the time limit it owns.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::error::io;
use super::redact::redact;
use super::{Config, SyncError};

/// Windows: do not open a console window for a child of a service.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Words of a rejection that mean the remote refuses the branch by policy and not by a race.
const POLICY_WORDS: &[&str] = &[
    "declined",
    "protected",
    "denied",
    "not allowed",
    "rule violations",
    "permission",
    "forbidden",
];

/// Lets the owner of the schedule end a synchronisation that is taking too long.
///
/// A clone of the token can be kept by the supervisor, on any thread. [`Cancel::cancel`] ends the
/// command that is running, with the processes it started, and makes the step return
/// [`SyncError::Cancelled`]. Once cancelled, a token stays cancelled.
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    inner: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    cancelled: bool,
    running: Option<u32>,
}

impl Cancel {
    /// A token that has not been cancelled.
    #[must_use]
    pub fn new() -> Cancel {
        Cancel::default()
    }

    /// Cancels the step: the command that is running ends, and no other command starts.
    pub fn cancel(&self) {
        let running = {
            let mut state = self.state();
            state.cancelled = true;
            state.running
        };
        if let Some(pid) = running {
            kill_tree(pid);
        }
    }

    /// Whether [`Cancel::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.state().cancelled
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the running child; false when the token was cancelled before it started.
    fn started(&self, pid: u32) -> bool {
        let mut state = self.state();
        if state.cancelled {
            false
        } else {
            state.running = Some(pid);
            true
        }
    }

    fn finished(&self) {
        self.state().running = None;
    }
}

fn kill_tree(pid: u32) {
    let mut command = kill_command(pid);
    detach(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The child may have ended already; there is nothing more to do then.
    let _ = command.status();
}

/// The command that ends a process and the processes it started.
#[cfg(windows)]
fn kill_command(pid: u32) -> Command {
    let pid = pid.to_string();
    let mut command = Command::new("taskkill");
    command.args(["/PID", pid.as_str(), "/T", "/F"]);
    command
}

#[cfg(not(windows))]
fn kill_command(pid: u32) -> Command {
    let group = format!("-{pid}");
    let mut command = Command::new("kill");
    command.args(["-KILL", "--", group.as_str()]);
    command
}

/// Makes a child killable as a tree and keeps it from opening a window.
pub(super) fn detach(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = command;
    }
}

/// What a command printed and how it ended.
#[derive(Debug)]
pub(super) struct Output {
    pub(super) code: Option<i32>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: String,
}

impl Output {
    pub(super) fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// The standard output as trimmed text.
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }
}

/// What a command reads from its standard input.
#[derive(Debug, Clone, Copy)]
pub(super) enum Input<'a> {
    /// Nothing: the command can never wait for a person.
    None,
    /// Bytes of any size, written from memory while the command's output is read, so neither side
    /// can wait for the other on a full pipe. Nothing is left on disk.
    Bytes(&'a [u8]),
}

/// Runs a prepared command to its end, or until the token is cancelled.
pub(super) fn exec(
    mut command: Command,
    input: Input<'_>,
    cancel: &Cancel,
) -> Result<Output, SyncError> {
    if cancel.is_cancelled() {
        return Err(SyncError::Cancelled);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    match input {
        Input::None => {
            command.stdin(Stdio::null());
        }
        Input::Bytes(_) => {
            command.stdin(Stdio::piped());
        }
    }
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            SyncError::ProgramMissing
        } else {
            io("a program could not be started")(error)
        }
    })?;
    if !cancel.started(child.id()) {
        // Cancelled between the check above and the start.
        let _ = child.kill();
        let _ = child.wait();
        return Err(SyncError::Cancelled);
    }
    let output = std::thread::scope(|scope| {
        if let Input::Bytes(bytes) = input
            && let Some(mut stdin) = child.stdin.take()
        {
            let feeder = std::thread::Builder::new().spawn_scoped(scope, move || {
                // A command that stops reading closes the pipe; how it ended says why.
                let _ = stdin.write_all(bytes);
            });
            if let Err(error) = feeder {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        child.wait_with_output()
    });
    cancel.finished();
    let output = output.map_err(io("waiting for a program failed"))?;
    if cancel.is_cancelled() {
        return Err(SyncError::Cancelled);
    }
    Ok(Output {
        code: output.status.code(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// How a failed network command is to be understood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    /// The remote could not be reached; being offline is normal.
    Offline,
    /// The remote refused the credentials.
    Authentication,
    /// Anything else.
    Other,
}

/// Reads the message of a failed git command.
pub(super) fn classify(stderr: &str) -> Failure {
    const AUTHENTICATION: &[&str] = &[
        "authentication failed",
        "permission denied",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "invalid username or password",
        "returned error: 401",
        "returned error: 403",
        "host key verification failed",
    ];
    const OFFLINE: &[&str] = &[
        "could not resolve host",
        "could not resolve hostname",
        "failed to connect",
        "couldn't connect",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "operation too slow",
        "network is unreachable",
        "no route to host",
        "connection reset",
        "connection closed",
        "unexpected disconnect",
        "early eof",
        "remote end hung up",
        "rpc failed",
        "timed out",
    ];
    let text = stderr.to_ascii_lowercase();
    // A damaged object makes the other side hang up too; that is a problem of the branch, not of the
    // network.
    if text.contains("fsck") {
        Failure::Other
    } else if AUTHENTICATION.iter().any(|word| text.contains(word)) {
        Failure::Authentication
    } else if OFFLINE.iter().any(|word| text.contains(word)) {
        Failure::Offline
    } else {
        Failure::Other
    }
}

/// The error for a command of the local repository that failed, without address or credential.
///
/// It is never an authentication error: a command that talks to no remote has no credential to
/// refuse, and words such as "permission denied" in the message of a local command mean a folder
/// or file the person's system protects, which signing in cannot fix.
pub(super) fn failure(command: &'static str, output: &Output) -> SyncError {
    SyncError::Git {
        command,
        detail: redact(&output.stderr),
    }
}

/// The error for a command that talks to the remote and failed, without address or credential.
/// A refused credential is told apart, because the person can fix it.
pub(super) fn remote_failure(command: &'static str, output: &Output) -> SyncError {
    match classify(&output.stderr) {
        Failure::Authentication => SyncError::Authentication,
        Failure::Offline | Failure::Other => failure(command, output),
    }
}

fn damaged(what: &'static str) -> SyncError {
    SyncError::Git {
        command: what,
        detail: "git printed something that could not be read".to_owned(),
    }
}

/// How the remote answered a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pushed {
    /// The remote took the commits.
    Accepted,
    /// The remote branch holds commits this machine does not know; the next step continues from them.
    Stale,
    /// The remote refuses the branch by policy.
    Protected,
    /// The remote could not be reached.
    Offline,
}

/// What the remote lists.
#[derive(Debug)]
pub(super) enum Listing {
    /// The remote could not be reached.
    Offline,
    /// The branches of the remote and the commit each points to, by full name (`refs/heads/...`).
    Heads(BTreeMap<String, String>),
}

/// How a fetch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fetched {
    /// The refs are up to date.
    Done,
    /// The remote could not be reached.
    Offline,
}

/// One file of a tree, as git lists it.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub(super) mode: String,
    pub(super) kind: String,
    pub(super) oid: String,
    pub(super) size: Option<u64>,
    pub(super) path: String,
}

/// The most a tree listing may print, so a hostile tree cannot fill the memory.
const MAX_LISTING_BYTES: usize = 64 * 1024 * 1024;

/// The most the number of packs may reach before they are packed into one.
const MAX_PACKS: u32 = 32;

/// One git repository, driven through plumbing commands.
#[derive(Debug, Clone)]
pub(super) struct Git {
    program: PathBuf,
    dir: PathBuf,
    timeout_secs: u64,
    local: bool,
    env: Vec<(OsString, OsString)>,
    cancel: Cancel,
}

impl Git {
    pub(super) fn new(config: &Config, dir: PathBuf, cancel: Cancel) -> Git {
        Git {
            program: config.git.clone(),
            dir,
            timeout_secs: config.network_timeout.as_secs().max(1),
            local: config.local_remotes,
            env: config.git_env.clone(),
            cancel,
        }
    }

    /// Git with every setting that keeps it quiet, local and bounded. Settings are given on the
    /// command line, so no configuration file of the person can turn them back on.
    fn base(&self) -> Command {
        let mut command = Command::new(&self.program);
        for setting in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "core.untrackedCache=false",
            "gc.auto=0",
            "maintenance.auto=false",
            "fetch.fsckObjects=true",
            "transfer.fsckObjects=true",
            "http.lowSpeedLimit=1000",
            "user.name=hostspire",
            "user.email=hostspire@localhost",
            "commit.gpgSign=false",
        ] {
            command.arg("-c").arg(setting);
        }
        command
            .arg("-c")
            .arg(format!("http.lowSpeedTime={}", self.timeout_secs));
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
        ] {
            command.env_remove(name);
        }
        let protocols = if self.local {
            "https:ssh:file:http"
        } else {
            "https:ssh"
        };
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_ASKPASS", "")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .env("GIT_ALLOW_PROTOCOL", protocols)
            .env(
                "GIT_SSH_COMMAND",
                format!(
                    "ssh -o BatchMode=yes -o ConnectTimeout={} -o ServerAliveInterval=15 -o ServerAliveCountMax=2",
                    self.timeout_secs
                ),
            )
            .env("GIT_AUTHOR_NAME", "hostspire")
            .env("GIT_AUTHOR_EMAIL", "hostspire@localhost")
            .env("GIT_COMMITTER_NAME", "hostspire")
            .env("GIT_COMMITTER_EMAIL", "hostspire@localhost");
        for (name, value) in &self.env {
            command.env(name, value);
        }
        detach(&mut command);
        command
    }

    fn command(&self) -> Command {
        let mut command = self.base();
        command.arg("--git-dir").arg(&self.dir);
        command
    }

    /// Runs a command and returns what it printed, whatever its exit status.
    pub(super) fn run(&self, args: &[&str], input: Input<'_>) -> Result<Output, SyncError> {
        let mut command = self.command();
        command.args(args);
        exec(command, input, &self.cancel)
    }

    /// Runs a command that has to succeed.
    pub(super) fn ok(&self, name: &'static str, args: &[&str]) -> Result<Output, SyncError> {
        self.ok_with(name, args, Input::None)
    }

    pub(super) fn ok_with(
        &self,
        name: &'static str,
        args: &[&str],
        input: Input<'_>,
    ) -> Result<Output, SyncError> {
        let output = self.run(args, input)?;
        if output.success() {
            Ok(output)
        } else {
            Err(failure(name, &output))
        }
    }

    /// Creates the repository on first use. It is bare, has no hooks and no templates.
    pub(super) fn init(&self, branch: &str) -> Result<(), SyncError> {
        if self.dir.join("HEAD").is_file() {
            return Ok(());
        }
        let mut command = self.base();
        command.args([
            "init",
            "--bare",
            "--quiet",
            "--object-format=sha1",
            "--template=",
        ]);
        command.arg(format!("--initial-branch={branch}"));
        command.arg(&self.dir);
        let output = exec(command, Input::None, &self.cancel)?;
        if output.success() {
            Ok(())
        } else {
            Err(failure("init", &output))
        }
    }

    /// The commit a name points to, if it exists.
    pub(super) fn rev_parse(&self, name: &str) -> Result<Option<String>, SyncError> {
        let spec = format!("{name}^{{commit}}");
        let output = self.run(
            &["rev-parse", "--verify", "--quiet", spec.as_str()],
            Input::None,
        )?;
        match output.code {
            Some(0) => Ok(Some(output.text())),
            Some(1) => Ok(None),
            _ => Err(failure("rev-parse", &output)),
        }
    }

    /// Whether `ancestor` is `descendant` or lies in its history.
    pub(super) fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, SyncError> {
        let output = self.run(
            &["merge-base", "--is-ancestor", ancestor, descendant],
            Input::None,
        )?;
        match output.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failure("merge-base", &output)),
        }
    }

    /// The object name git gives these bytes as a file, without storing them.
    pub(super) fn hash_blob(&self, bytes: &[u8]) -> Result<String, SyncError> {
        Ok(self
            .ok_with(
                "hash-object",
                &["hash-object", "--stdin"],
                Input::Bytes(bytes),
            )?
            .text())
    }

    /// The contents of blobs, in the order asked.
    pub(super) fn blobs(&self, oids: &[&str]) -> Result<Vec<Vec<u8>>, SyncError> {
        let mut list = String::new();
        for oid in oids {
            list.push_str(oid);
            list.push('\n');
        }
        let output = self.ok_with(
            "cat-file",
            &["cat-file", "--batch"],
            Input::Bytes(list.as_bytes()),
        )?;
        let data = output.stdout;
        let mut blobs = Vec::with_capacity(oids.len());
        let mut position = 0;
        for _ in oids {
            let rest = data.get(position..).ok_or_else(|| damaged("cat-file"))?;
            let newline = rest
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or_else(|| damaged("cat-file"))?;
            let header = std::str::from_utf8(&rest[..newline]).map_err(|_| damaged("cat-file"))?;
            let mut fields = header.split(' ');
            let (_, kind, size) = (fields.next(), fields.next(), fields.next());
            let (Some("blob"), Some(size)) = (kind, size) else {
                return Err(damaged("cat-file"));
            };
            let size: usize = size.parse().map_err(|_| damaged("cat-file"))?;
            let start = position + newline + 1;
            let end = start
                .checked_add(size)
                .filter(|end| *end <= data.len())
                .ok_or_else(|| damaged("cat-file"))?;
            blobs.push(data[start..end].to_vec());
            position = end + 1;
        }
        Ok(blobs)
    }

    /// Lists the branches of the remote.
    pub(super) fn ls_remote(&self) -> Result<Listing, SyncError> {
        let output = self.run(&["ls-remote", "--heads", "--refs", "origin"], Input::None)?;
        if !output.success() {
            return match classify(&output.stderr) {
                Failure::Offline => Ok(Listing::Offline),
                Failure::Authentication | Failure::Other => {
                    Err(remote_failure("ls-remote", &output))
                }
            };
        }
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let heads = text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(oid, name)| (name.trim().to_owned(), oid.trim().to_owned()))
            .collect();
        Ok(Listing::Heads(heads))
    }

    /// Fetches branches into refs of this repository, without their history and without tags. With a
    /// `filter`, objects the filter names are left on the remote, if the remote supports it.
    pub(super) fn fetch(
        &self,
        refspecs: &[String],
        filter: Option<&str>,
    ) -> Result<Fetched, SyncError> {
        let mut args: Vec<String> = [
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--depth=1",
        ]
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
        if let Some(filter) = filter {
            args.push(format!("--filter={filter}"));
        }
        args.push("origin".to_owned());
        args.extend(refspecs.iter().cloned());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self.run(&args, Input::None)?;
        if output.success() {
            return Ok(Fetched::Done);
        }
        match classify(&output.stderr) {
            Failure::Offline => Ok(Fetched::Offline),
            Failure::Authentication | Failure::Other => Err(remote_failure("fetch", &output)),
        }
    }

    /// Points a ref at a commit, whatever it pointed at.
    pub(super) fn set_ref(&self, name: &str, new: &str) -> Result<(), SyncError> {
        self.ok("update-ref", &["update-ref", name, new])
            .map(|_| ())
    }

    /// Whether the repository has this commit.
    pub(super) fn has_commit(&self, oid: &str) -> Result<bool, SyncError> {
        let spec = format!("{oid}^{{commit}}");
        let output = self.run(&["cat-file", "-e", spec.as_str()], Input::None)?;
        Ok(output.success())
    }

    /// Every file of a commit, with its mode, kind, object and size, without reading any content.
    pub(super) fn tree(&self, commit: &str) -> Result<Vec<Entry>, SyncError> {
        let output = self.ok("ls-tree", &["ls-tree", "-r", "-z", "-l", commit])?;
        if output.stdout.len() > MAX_LISTING_BYTES {
            return Err(SyncError::Document("the tree is too large".to_owned()));
        }
        let mut entries = Vec::new();
        for record in output.stdout.split(|byte| *byte == 0) {
            if record.is_empty() {
                continue;
            }
            let text = String::from_utf8_lossy(record);
            let (meta, path) = text.split_once('\t').ok_or_else(|| damaged("ls-tree"))?;
            let mut fields = meta.split_whitespace();
            let (Some(mode), Some(kind), Some(oid), Some(size)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(damaged("ls-tree"));
            };
            entries.push(Entry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                oid: oid.to_owned(),
                size: size.parse().ok(),
                path: path.to_owned(),
            });
        }
        Ok(entries)
    }

    /// The object of each of these paths that is a file in the commit. Paths that are not there are
    /// left out.
    pub(super) fn find(
        &self,
        commit: &str,
        paths: &[String],
    ) -> Result<BTreeMap<String, String>, SyncError> {
        let mut found = BTreeMap::new();
        if paths.is_empty() {
            return Ok(found);
        }
        let mut list = String::new();
        for path in paths {
            list.push_str(commit);
            list.push(':');
            list.push_str(path);
            list.push('\n');
        }
        let output = self.ok_with(
            "cat-file",
            &["cat-file", "--batch-check"],
            Input::Bytes(list.as_bytes()),
        )?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        for (path, line) in paths.iter().zip(text.lines()) {
            let mut fields = line.split(' ');
            if let (Some(oid), Some("blob")) = (fields.next(), fields.next()) {
                found.insert(path.clone(), oid.to_owned());
            }
        }
        Ok(found)
    }

    /// The content of one file, `None` when it is not there or is larger than `limit`.
    pub(super) fn small_blob(&self, spec: &str, limit: u64) -> Result<Option<Vec<u8>>, SyncError> {
        let size = self.run(&["cat-file", "-s", spec], Input::None)?;
        if !size.success() {
            return Ok(None);
        }
        match size.text().parse::<u64>() {
            Ok(size) if size <= limit => {}
            _ => return Ok(None),
        }
        let blob = self.run(&["cat-file", "blob", spec], Input::None)?;
        Ok(blob.success().then_some(blob.stdout))
    }

    /// Writes one commit that adds `files` to `parent` (or to nothing, for the first commit), with the
    /// contents going straight into Git's object store and nothing written to a working folder. The
    /// branch `reference` moves to the commit only when it was at `parent` (or absent).
    pub(super) fn commit_files(
        &self,
        reference: &str,
        parent: Option<&str>,
        files: &[(String, Vec<u8>)],
        message: &str,
        when: i64,
    ) -> Result<(), SyncError> {
        let identity = format!("hostspire <hostspire@localhost> {when} +0000");
        let mut stream = Vec::new();
        put(&mut stream, &format!("commit {reference}\n"));
        put(&mut stream, &format!("author {identity}\n"));
        put(&mut stream, &format!("committer {identity}\n"));
        put(&mut stream, &format!("data {}\n{message}\n", message.len()));
        if let Some(parent) = parent {
            put(&mut stream, &format!("from {parent}\n"));
        }
        for (path, bytes) in files {
            put(
                &mut stream,
                &format!("M 100644 inline {path}\ndata {}\n", bytes.len()),
            );
            stream.extend_from_slice(bytes);
            stream.push(b'\n');
        }
        put(&mut stream, "\ndone\n");
        self.ok_with(
            "fast-import",
            &["fast-import", "--quiet", "--done"],
            Input::Bytes(&stream),
        )
        .map(|_| ())
    }

    /// Packs the many small packs that commits leave into one, once there are too many. Failing to
    /// do so costs speed, not data, so it is only logged.
    pub(super) fn compact(&self) {
        let counted = match self.ok("count-objects", &["count-objects", "-v"]) {
            Ok(output) => output.text(),
            Err(error) => {
                tracing::debug!(%error, "the packs could not be counted");
                return;
            }
        };
        let packs = counted
            .lines()
            .find_map(|line| line.strip_prefix("packs:"))
            .and_then(|number| number.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if packs <= MAX_PACKS {
            return;
        }
        let repacked = self.ok(
            "repack",
            &[
                "-c",
                "repack.writeBitmaps=false",
                "repack",
                "-a",
                "-d",
                "-q",
            ],
        );
        if let Err(error) = repacked {
            tracing::warn!(%error, "the packs could not be merged");
        }
    }

    /// Pushes one refspec without forcing, and says how the remote answered.
    pub(super) fn push(&self, refspec: &str) -> Result<Pushed, SyncError> {
        let output = self.run(
            &[
                "push",
                "--porcelain",
                "--no-verify",
                "--no-follow-tags",
                "origin",
                refspec,
            ],
            Input::None,
        )?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let refused: Vec<&str> = text.lines().filter(|line| line.starts_with('!')).collect();
        if output.success() && refused.is_empty() {
            return Ok(Pushed::Accepted);
        }
        if let Some(line) = refused.first() {
            let lower = line.to_ascii_lowercase();
            let by_policy = lower.contains("[remote rejected]")
                && POLICY_WORDS.iter().any(|w| lower.contains(w));
            return Ok(if by_policy {
                Pushed::Protected
            } else {
                Pushed::Stale
            });
        }
        match classify(&output.stderr) {
            Failure::Offline => Ok(Pushed::Offline),
            Failure::Authentication | Failure::Other => Err(remote_failure("push", &output)),
        }
    }
}

fn put(stream: &mut Vec<u8>, text: &str) {
    stream.extend_from_slice(text.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a message of git read as the wrong kind of failure: being offline must stay silent, a
    /// refused credential must be reported, and a damaged object must never look like the network.
    #[test]
    fn the_messages_of_git_are_told_apart() {
        for (message, expected) in [
            (
                "fatal: unable to access 'x': Could not resolve host: example.org",
                Failure::Offline,
            ),
            (
                "fatal: unable to access 'x': Failed to connect to 127.0.0.1 port 1",
                Failure::Offline,
            ),
            (
                "fatal: Authentication failed for 'x'",
                Failure::Authentication,
            ),
            (
                "git@example.org: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                Failure::Authentication,
            ),
            (
                "error: fsck error in packed object\nfatal: the remote end hung up unexpectedly",
                Failure::Other,
            ),
            ("fatal: not a git repository", Failure::Other),
        ] {
            assert_eq!(classify(message), expected, "{message}");
        }
    }

    /// Catches a local command that fails with a protected folder reported as a refused credential,
    /// which sends the person to sign in again while nothing is wrong with the remote.
    #[test]
    fn only_a_command_of_the_remote_can_fail_with_a_refused_credential() {
        let output = Output {
            code: Some(128),
            stdout: Vec::new(),
            stderr: "fatal: could not create file: Permission denied".to_owned(),
        };
        assert!(matches!(
            failure("update-ref", &output),
            SyncError::Git { .. }
        ));
        assert!(matches!(
            remote_failure("push", &output),
            SyncError::Authentication
        ));
    }
}
