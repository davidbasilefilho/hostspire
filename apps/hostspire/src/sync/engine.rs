//! Setup and publication: everything this machine writes to the data repository.
//!
//! The repository has one branch per machine, `machines/<id>`, written only by that machine, and
//! `main`, written once by setup. A publication is a fast-forward of the machine's own branch and is
//! never forced, so there is nothing to merge and nothing to conflict. Reading the other machines is
//! in the `pull` module.
//!
//! A step is passive. It does one pass of work and returns; it starts no thread that outlives it,
//! sleeps and does not schedule anything. The daemon's supervisor decides when to call it again, with
//! what delay, and when to give up on a call that takes too long (see [`Cancel`]).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use time::Duration as Span;

use super::documents::{
    DEFAULT_MAX_FILE_BYTES, MACHINE_FILE, MARKER, MOST_REVISION, README, README_TEXT, branch_name,
    hour_path, inventory_bytes, inventory_path, machine_bytes, marker_bytes, marker_format,
};
use super::error::io;
use super::git::{Cancel, Fetched, Git, Listing, Pushed};
use super::pull::tracking;
use super::{OffsetDateTime, Pending, Published, SYNC_FORMAT, Source, SyncError, Uuid, remote};

/// The branch that holds the marker.
const MAIN: &str = "refs/heads/main";

/// The commit of `main` whose marker was checked, so a step does not fetch `main` again while the
/// remote still points at it.
const VERIFIED_MAIN: &str = "refs/hostspire/main";

/// Where `main` is fetched to before its marker is checked.
const CANDIDATE_MAIN: &str = "refs/hostspire/main-candidate";

/// The largest marker file that is read.
const MAX_MARKER_BYTES: u64 = 4096;

/// How many bytes of hour files one step writes at most, so catching up after weeks offline takes
/// several steps and each stays small. The first file past the limit finishes the batch.
const BATCH_BYTES: usize = 16 * 1024 * 1024;

/// How many paths are looked up in one command when a document has to move to a free one.
const LOOKAHEAD: usize = 8;

/// How many times that is done for one document, so a branch full of taken paths ends in an error
/// and not in a long loop.
const MOST_LOOKUPS: usize = 8;

/// Where the data repository is and how to reach it.
#[derive(Debug, Clone)]
pub struct Config {
    pub(super) dir: PathBuf,
    pub(super) remote: String,
    pub(super) network_timeout: Duration,
    pub(super) git: PathBuf,
    pub(super) max_file_bytes: u64,
    pub(super) local_remotes: bool,
    pub(super) git_env: Vec<(OsString, OsString)>,
}

impl Config {
    /// A configuration with the defaults: a 30 second limit on stalled network calls, `git` found on
    /// the `PATH`, and files of up to 64 MiB read from other machines.
    ///
    /// `dir` is the folder the synchronisation owns: it holds the repositories and the lock, and
    /// never a checked-out file. `remote` is the address of the data repository.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, remote: impl Into<String>) -> Config {
        Config {
            dir: dir.into(),
            remote: remote.into(),
            network_timeout: Duration::from_secs(30),
            git: PathBuf::from("git"),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            local_remotes: false,
            git_env: Vec::new(),
        }
    }

    /// How long a network call may make no progress before git gives up: git's own low-speed limit
    /// and the ssh connect timeout and keep-alive. Calls that git cannot bound, such as a connection
    /// that is never answered, end only through [`Cancel`].
    #[must_use]
    pub fn network_timeout(mut self, timeout: Duration) -> Config {
        self.network_timeout = timeout;
        self
    }

    /// The `git` program, when it is not on the `PATH`.
    #[must_use]
    pub fn git_program(mut self, program: impl Into<PathBuf>) -> Config {
        self.git = program.into();
        self
    }

    /// The largest file of another machine that is read, in bytes, at most 64 MiB. A larger file is
    /// skipped and reported.
    #[must_use]
    pub fn max_file_bytes(mut self, bytes: u64) -> Config {
        self.max_file_bytes = bytes.min(DEFAULT_MAX_FILE_BYTES);
        self
    }

    /// Test transport: accepts local bare repositories and a loopback `http` server as remotes, and
    /// sets the environment of every git command, so a test can isolate git from the configuration of
    /// the person. Only builds with the `test-transport` feature have this; no production build does.
    #[cfg(feature = "test-transport")]
    #[must_use]
    pub fn test_transport(mut self, git_env: Vec<(OsString, OsString)>) -> Config {
        self.local_remotes = true;
        self.git_env = git_env;
        self
    }
}

/// What [`Synchroniser::setup`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    /// The remote was empty. `main` now holds the marker and a README, and is never written again.
    Created,
    /// The remote already is a hostspire data repository, and nothing was written to it.
    Existing,
}

/// How a publication ended, when it did not fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The remote holds what was published, and the store was told. Nothing was pushed when there
    /// was nothing new.
    Synchronised {
        /// How many hour and inventory files this step added to the branch of the machine.
        files: usize,
        /// How many closed hours wait for a later step, because a step publishes a limited amount
        /// and the store hands over a limited amount too. Call again without delay while it is
        /// above zero.
        remaining: usize,
    },
    /// The remote could not be reached. Offline is normal: what was exported stays pending and the
    /// next step pushes it.
    Offline,
}

impl Outcome {
    /// Whether data still waits for a later step.
    #[must_use]
    pub fn needs_retry(&self) -> bool {
        match self {
            Outcome::Offline => true,
            Outcome::Synchronised { remaining, .. } => *remaining > 0,
        }
    }
}

/// The remote, as far as it can be used.
enum Remote {
    Offline,
    /// A hostspire data repository, with the commit of each of its branches by full name.
    Ready(BTreeMap<String, String>),
}

/// Whether the marker of `main` could be checked.
enum Verified {
    Yes,
    Offline,
}

/// The commit a publication continues from.
struct Base {
    tip: Option<String>,
}

/// What a publication writes, and what it can tell the store afterwards.
struct Plan {
    files: Vec<(String, Vec<u8>)>,
    published: Published,
    added: usize,
    remaining: usize,
}

/// Where a document goes on the branch.
enum Place {
    /// Exactly this content is already on the branch, so nothing is written.
    Present,
    /// A path that nothing holds and nothing in this step takes.
    Free(String),
}

/// Holds the lock of the folder while a command runs.
///
/// The lock belongs to the open file, and a child process that is forked on another thread at this
/// moment holds a copy of the descriptor until it executes its program, which would keep the folder
/// locked after its owner is gone. So the lock is released explicitly when it is dropped: unlocking
/// frees it for every copy of the descriptor.
pub(super) struct Lock {
    file: File,
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file frees the lock as well; a failure here leaves nothing more to do.
        let _ = self.file.unlock();
    }
}

impl Lock {
    fn acquire(dir: &Path) -> Result<Lock, SyncError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))
            .map_err(io("the synchronisation lock could not be opened"))?;
        match file.try_lock() {
            Ok(()) => Ok(Lock { file }),
            Err(TryLockError::WouldBlock) => Err(SyncError::Busy),
            Err(TryLockError::Error(error)) => {
                Err(io("the synchronisation lock could not be taken")(error))
            }
        }
    }
}

/// Sets the address in a repository and checks it again as git will use it, after `insteadOf`
/// rewrites, for fetching and for pushing.
pub(super) fn prepare(git: &Git, config: &Config) -> Result<(), SyncError> {
    remote::validate(&config.remote, config.local_remotes)?;
    git.ok(
        "config",
        &["config", "remote.origin.url", config.remote.as_str()],
    )?;
    for push in [false, true] {
        let mut args = vec!["remote", "get-url"];
        if push {
            args.push("--push");
        }
        args.push("origin");
        let address = git.ok("remote", &args)?.text();
        remote::validate(&address, config.local_remotes)?;
    }
    Ok(())
}

/// Removes the lock files and half-written packs that a git command leaves behind when it is
/// ended, as [`Cancel`] does to a call that takes too long.
///
/// The caller holds the lock of the folder, so no git command of the folder is running and every
/// such file is stale. Git never removes them by itself, and one of them stops every later update
/// of the ref it guards. Failing to remove one costs nothing more than the next step failing as
/// before, so failures are only logged.
pub(super) fn clear_stale(repository: &Path) {
    for name in [
        "shallow.lock",
        "packed-refs.lock",
        "config.lock",
        "HEAD.lock",
    ] {
        remove_stale(&repository.join(name));
    }
    remove_locks(&repository.join("refs"), 0);
    if let Ok(entries) = fs::read_dir(repository.join("objects").join("pack")) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("tmp_pack_") {
                remove_stale(&entry.path());
            }
        }
    }
}

/// Removes the `.lock` files under a folder of refs, at most a few folders deep.
fn remove_locks(folder: &Path, depth: usize) {
    const DEEPEST: usize = 8;
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if depth < DEEPEST {
                remove_locks(&path, depth + 1);
            }
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "lock")
        {
            remove_stale(&path);
        }
    }
}

fn remove_stale(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => tracing::debug!("a stale git lock or temporary file was removed"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            tracing::debug!(%error, "a stale git lock or temporary file could not be removed")
        }
    }
}

fn missing(command: &'static str) -> SyncError {
    SyncError::Git {
        command,
        detail: "a ref is missing after it was written".to_owned(),
    }
}

/// The synchronisation of one machine with the data repository.
#[derive(Debug)]
pub struct Synchroniser {
    pub(super) config: Config,
    pub(super) git: Git,
    pub(super) cancel: Cancel,
}

impl Synchroniser {
    /// Checks the configuration. Nothing is created and no network call is made.
    ///
    /// # Errors
    ///
    /// [`SyncError::InvalidRemote`] when the address is not accepted.
    pub fn open(config: Config) -> Result<Synchroniser, SyncError> {
        remote::validate(&config.remote, config.local_remotes)?;
        let cancel = Cancel::new();
        let git = Git::new(&config, config.dir.join("repo.git"), cancel.clone());
        Ok(Synchroniser {
            config,
            git,
            cancel,
        })
    }

    /// A token with which the supervisor can end a step that takes too long, from any thread. A
    /// cancelled synchroniser stays cancelled; open another for the next step.
    #[must_use]
    pub fn cancel_token(&self) -> Cancel {
        self.cancel.clone()
    }

    /// Takes the lock of the folder and makes the local repository ready: created on first use, with
    /// the address set and checked.
    pub(super) fn begin(&self) -> Result<Lock, SyncError> {
        if self.cancel.is_cancelled() {
            return Err(SyncError::Cancelled);
        }
        fs::create_dir_all(&self.config.dir)
            .map_err(io("the synchronisation folder could not be created"))?;
        let lock = Lock::acquire(&self.config.dir)?;
        self.git.init("main")?;
        clear_stale(&self.config.dir.join("repo.git"));
        prepare(&self.git, &self.config)?;
        Ok(lock)
    }

    /// Lists the branches of the remote and checks that it is a hostspire data repository.
    fn connect(&self) -> Result<Remote, SyncError> {
        let heads = match self.git.ls_remote()? {
            Listing::Offline => return Ok(Remote::Offline),
            Listing::Heads(heads) => heads,
        };
        if heads.is_empty() {
            return Err(SyncError::NotSetUp);
        }
        match self.verify_main(&heads)? {
            Verified::Yes => Ok(Remote::Ready(heads)),
            Verified::Offline => Ok(Remote::Offline),
        }
    }

    /// Like [`Synchroniser::connect`], for a command that asked for the remote and so treats being
    /// offline as an error.
    pub(super) fn online(&self) -> Result<BTreeMap<String, String>, SyncError> {
        match self.connect()? {
            Remote::Offline => Err(SyncError::Offline),
            Remote::Ready(heads) => Ok(heads),
        }
    }

    /// Checks the marker on `main`, fetching `main` only when it is not the commit checked before.
    fn verify_main(&self, heads: &BTreeMap<String, String>) -> Result<Verified, SyncError> {
        let Some(main) = heads.get(MAIN) else {
            return Err(SyncError::ForeignRemote);
        };
        if self.git.rev_parse(VERIFIED_MAIN)?.as_deref() == Some(main.as_str()) {
            return Ok(Verified::Yes);
        }
        let refspec = format!("+{MAIN}:{CANDIDATE_MAIN}");
        if self.git.fetch(&[refspec], None)? == Fetched::Offline {
            return Ok(Verified::Offline);
        }
        let spec = format!("{CANDIDATE_MAIN}:{MARKER}");
        let marker = self.git.small_blob(&spec, MAX_MARKER_BYTES)?;
        match marker.as_deref().and_then(marker_format) {
            None | Some(0) => Err(SyncError::ForeignRemote),
            Some(found) if found > SYNC_FORMAT => Err(SyncError::NewerFormat {
                found,
                supported: SYNC_FORMAT,
            }),
            Some(_) => {
                let tip = self
                    .git
                    .rev_parse(CANDIDATE_MAIN)?
                    .ok_or_else(|| missing("fetch"))?;
                self.git.set_ref(VERIFIED_MAIN, &tip)?;
                Ok(Verified::Yes)
            }
        }
    }

    /// Prepares the remote: checks that it is empty or already a hostspire data repository, and when
    /// it is empty writes the marker and a README to `main`. `main` is never written again.
    ///
    /// # Errors
    ///
    /// [`SyncError::Offline`] when the remote cannot be reached, [`SyncError::ForeignRemote`] when it
    /// has content without the marker, [`SyncError::NewerFormat`], [`SyncError::PushRefused`] when it
    /// does not let this machine create `main`, [`SyncError::InvalidRemote`] when the address, after
    /// `insteadOf` rewrites, is not accepted, [`SyncError::Authentication`], [`SyncError::Busy`],
    /// [`SyncError::Cancelled`] and git or file failures.
    pub fn setup(&self, now: OffsetDateTime) -> Result<Setup, SyncError> {
        let _lock = self.begin()?;
        let heads = match self.git.ls_remote()? {
            Listing::Offline => return Err(SyncError::Offline),
            Listing::Heads(heads) => heads,
        };
        if heads.is_empty() {
            self.create_main(now)?;
            return Ok(Setup::Created);
        }
        match self.verify_main(&heads)? {
            Verified::Yes => Ok(Setup::Existing),
            Verified::Offline => Err(SyncError::Offline),
        }
    }

    fn create_main(&self, now: OffsetDateTime) -> Result<(), SyncError> {
        let tip = match self.git.rev_parse(MAIN)? {
            Some(tip) => tip,
            None => {
                let files = vec![
                    (MARKER.to_owned(), marker_bytes()),
                    (README.to_owned(), README_TEXT.as_bytes().to_vec()),
                ];
                self.git.commit_files(
                    MAIN,
                    None,
                    &files,
                    "hostspire: mark this repository",
                    now.unix_timestamp(),
                )?;
                self.git
                    .rev_parse(MAIN)?
                    .ok_or_else(|| missing("fast-import"))?
            }
        };
        match self.git.push(&format!("{MAIN}:{MAIN}"))? {
            Pushed::Accepted => self.git.set_ref(VERIFIED_MAIN, &tip),
            Pushed::Offline => Err(SyncError::Offline),
            Pushed::Protected => Err(SyncError::PushRefused),
            Pushed::Stale => Err(SyncError::Git {
                command: "push",
                detail:
                    "the remote got its first branch while this one was being made; run setup again"
                        .to_owned(),
            }),
        }
    }

    /// Publishes what the store has pending to the branch of this machine, `machines/<id>`.
    ///
    /// The documents are written as plain JSON straight into Git objects, once, and a published file
    /// is never changed: a document whose path is already on the branch with exactly the same
    /// content is not written again, so a retry after an interruption renders nothing twice, and one
    /// whose path holds different content (as after a restored backup, where the store hands out
    /// an hour that the branch already has in another form) is written at the next free revision,
    /// or the next free second for an inventory, and never dropped. The branch only moves forward.
    /// When the remote has commits this machine does not know, the step continues from the remote
    /// tip and keeps its files. The store is told what was published only after the push
    /// succeeded, or when the remote already had it. An unreachable remote is [`Outcome::Offline`],
    /// not an error, and then nothing is rendered or changed.
    ///
    /// A step publishes a limited amount, and so does the store; [`Outcome::Synchronised`] says how
    /// much waits for the next step.
    ///
    /// # Errors
    ///
    /// [`SyncError::NotSetUp`] when the remote is empty, [`SyncError::ForeignRemote`],
    /// [`SyncError::NewerFormat`], [`SyncError::PushRefused`], [`SyncError::Busy`] when another step
    /// runs in the folder, [`SyncError::InvalidRemote`] when the address, after `insteadOf`
    /// rewrites, is not accepted, [`SyncError::Authentication`] when the remote refuses the
    /// credentials, [`SyncError::Cancelled`], and git, file or store failures.
    /// [`SyncError::is_retryable`] says whether trying later is worth it.
    pub fn publish<S: Source>(
        &self,
        machine: Uuid,
        source: &mut S,
        now: OffsetDateTime,
    ) -> Result<Outcome, SyncError> {
        let _lock = self.begin()?;
        let heads = match self.connect()? {
            Remote::Offline => return Ok(Outcome::Offline),
            Remote::Ready(heads) => heads,
        };
        let own_ref = format!("refs/heads/{}", branch_name(machine));
        let remote_tip = heads.get(&own_ref).cloned();
        let Some(base) = self.base(machine, &own_ref, remote_tip.as_deref())? else {
            return Ok(Outcome::Offline);
        };
        let pending = source
            .pending(machine, now)
            .map_err(|error| SyncError::Source(Box::new(error)))?;
        let plan = self.plan(&base, &pending)?;
        let mut tip = base.tip;
        if !plan.files.is_empty() {
            self.git.commit_files(
                &own_ref,
                tip.as_deref(),
                &plan.files,
                "hostspire: publish",
                now.unix_timestamp(),
            )?;
            tip = Some(
                self.git
                    .rev_parse(&own_ref)?
                    .ok_or_else(|| missing("fast-import"))?,
            );
        }
        if let Some(tip) = &tip
            && remote_tip.as_deref() != Some(tip.as_str())
        {
            match self.git.push(&format!("{own_ref}:{own_ref}"))? {
                Pushed::Accepted => self.git.compact(),
                Pushed::Offline => return Ok(Outcome::Offline),
                Pushed::Protected => return Err(SyncError::PushRefused),
                Pushed::Stale => {
                    return Err(SyncError::Git {
                        command: "push",
                        detail: "the remote did not take the update; the next step looks at the remote again"
                            .to_owned(),
                    });
                }
            }
        }
        if !plan.published.hours.is_empty() || !plan.published.inventories.is_empty() {
            source
                .published(&plan.published)
                .map_err(|error| SyncError::Source(Box::new(error)))?;
        }
        let remaining = plan.remaining + source.remaining();
        tracing::info!(
            files = plan.added,
            remaining,
            "published to the branch of this machine"
        );
        Ok(Outcome::Synchronised {
            files: plan.added,
            remaining,
        })
    }

    /// The commit to continue from: this machine's own branch when the remote's tip is in its
    /// history, otherwise the remote's tip, which is fetched without its history. `None` when the
    /// remote could not be reached for that.
    fn base(
        &self,
        machine: Uuid,
        own_ref: &str,
        remote_tip: Option<&str>,
    ) -> Result<Option<Base>, SyncError> {
        let own = self.git.rev_parse(own_ref)?;
        let Some(remote_tip) = remote_tip else {
            return Ok(Some(Base { tip: own }));
        };
        if let Some(own) = &own {
            let ahead = own == remote_tip
                || (self.git.has_commit(remote_tip)? && self.git.is_ancestor(remote_tip, own)?);
            if ahead {
                return Ok(Some(Base {
                    tip: Some(own.clone()),
                }));
            }
        }
        let tracked = tracking(machine);
        let refspec = format!("+{own_ref}:{tracked}");
        if self.git.fetch(&[refspec], None)? == Fetched::Offline {
            return Ok(None);
        }
        let tip = self
            .git
            .rev_parse(&tracked)?
            .ok_or_else(|| missing("fetch"))?;
        self.git.set_ref(own_ref, &tip)?;
        Ok(Some(Base { tip: Some(tip) }))
    }

    /// Decides which pending documents become files.
    ///
    /// A path is never overwritten, and the content of a path that exists is always compared. A
    /// document whose path holds exactly its content is already published. One whose path holds
    /// anything else, or is taken by another document of this step, goes to the next free revision
    /// (the next free second, for an inventory), and the store is told about it under its own
    /// identity. Hours past the byte budget of a step wait for the next one.
    fn plan(&self, base: &Base, pending: &Pending) -> Result<Plan, SyncError> {
        let tip = base.tip.as_deref();
        let hour_paths: Vec<String> = pending
            .hours
            .iter()
            .map(|file| hour_path(file.document.hour, file.revision))
            .collect();
        let inventory_paths: Vec<String> = pending
            .inventories
            .iter()
            .map(|file| inventory_path(file.at))
            .collect();
        let mut wanted = vec![MACHINE_FILE.to_owned()];
        wanted.extend(hour_paths.iter().cloned());
        wanted.extend(inventory_paths.iter().cloned());
        let existing = match tip {
            Some(tip) => self.git.find(tip, &wanted)?,
            None => BTreeMap::new(),
        };
        let mut plan = Plan {
            files: Vec::new(),
            published: Published {
                hours: Vec::new(),
                inventories: Vec::new(),
            },
            added: 0,
            remaining: 0,
        };

        let summary = machine_bytes(&pending.machine)?;
        let unchanged = match existing.get(MACHINE_FILE) {
            Some(oid) => *oid == self.git.hash_blob(&summary)?,
            None => false,
        };
        if !unchanged {
            plan.files.push((MACHINE_FILE.to_owned(), summary));
        }

        // The paths this step writes, which the branch does not hold yet.
        let mut taken: BTreeSet<String> = BTreeSet::new();
        let mut budget = 0;
        for (file, own) in pending.hours.iter().zip(hour_paths) {
            let identity = (file.document.hour, file.revision);
            let held = existing.get(&own);
            if held.is_none() && !taken.contains(&own) {
                if budget >= BATCH_BYTES {
                    plan.remaining += 1;
                    continue;
                }
                let content = file.encode()?;
                budget += content.len();
                taken.insert(own.clone());
                plan.files.push((own, content));
                plan.published.hours.push(identity);
                plan.added += 1;
                continue;
            }
            let content = file.encode()?;
            let oid = self.git.hash_blob(&content)?;
            if held == Some(&oid) {
                plan.published.hours.push(identity);
                continue;
            }
            if budget >= BATCH_BYTES {
                plan.remaining += 1;
                continue;
            }
            let hour = file.document.hour;
            let later = (file.revision.saturating_add(1)..=MOST_REVISION)
                .map(|revision| hour_path(hour, revision));
            match self.next_free(tip, &taken, later, &oid)? {
                Place::Present => plan.published.hours.push(identity),
                Place::Free(path) => {
                    budget += content.len();
                    taken.insert(path.clone());
                    plan.files.push((path, content));
                    plan.published.hours.push(identity);
                    plan.added += 1;
                }
            }
        }
        for (file, own) in pending.inventories.iter().zip(inventory_paths) {
            let content = inventory_bytes(pending.machine.machine, file)?;
            let held = existing.get(&own);
            let place = if held.is_none() && !taken.contains(&own) {
                Place::Free(own)
            } else {
                let oid = self.git.hash_blob(&content)?;
                if held == Some(&oid) {
                    Place::Present
                } else {
                    let at = file.at;
                    let later = (1_i64..)
                        .filter_map(|seconds| at.checked_add(Span::seconds(seconds)))
                        .map(inventory_path);
                    self.next_free(tip, &taken, later, &oid)?
                }
            };
            if let Place::Free(path) = place {
                taken.insert(path.clone());
                plan.files.push((path, content));
                plan.added += 1;
            }
            plan.published.inventories.push(file.at);
        }
        Ok(plan)
    }

    /// The first of `candidates` that the branch does not hold and this step does not take, or
    /// [`Place::Present`] when one of them already holds exactly the content whose object name is
    /// `oid`. Candidates are looked up a few at a time, and only so many are tried.
    fn next_free(
        &self,
        tip: Option<&str>,
        taken: &BTreeSet<String>,
        candidates: impl Iterator<Item = String>,
        oid: &str,
    ) -> Result<Place, SyncError> {
        let mut candidates = candidates.take(LOOKAHEAD * MOST_LOOKUPS);
        loop {
            let batch: Vec<String> = candidates.by_ref().take(LOOKAHEAD).collect();
            if batch.is_empty() {
                return Err(SyncError::Document(
                    "no free path was found for a document that has to move".to_owned(),
                ));
            }
            let found = match tip {
                Some(tip) => self.git.find(tip, &batch)?,
                None => BTreeMap::new(),
            };
            for path in batch {
                match found.get(&path) {
                    Some(held) if held == oid => return Ok(Place::Present),
                    Some(_) => {}
                    None if taken.contains(&path) => {}
                    None => return Ok(Place::Free(path)),
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    /// Catches a lock that outlives its owner when a child process, forked meanwhile by another
    /// thread of the daemon, still holds a copy of the descriptor: the next step of the folder would
    /// find it busy.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_lock_is_free_again_even_when_a_child_holds_a_copy_of_its_descriptor() {
        let dir = std::env::temp_dir().join(format!("hostspire-lock-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let lock = Lock::acquire(&dir).unwrap();
        assert!(matches!(Lock::acquire(&dir), Err(SyncError::Busy)));

        // A child that keeps the descriptor open as its standard input, the way a fork does.
        let copy = lock.file.try_clone().unwrap();
        let mut child = Command::new("sh")
            .args(["-c", "sleep 30"])
            .stdin(Stdio::from(copy))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        drop(lock);
        let again = Lock::acquire(&dir);

        child.kill().unwrap();
        child.wait().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(again.is_ok());
    }
}
