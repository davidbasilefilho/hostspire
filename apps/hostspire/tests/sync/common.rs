//! Helpers shared by the tests: an isolated git, bare remotes, machines and a fake store.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use time::{Duration, macros::datetime};

use super::model::{
    HourDocument, Inventory, MachineDocument, Metric, MinuteRollup, OffsetDateTime, SYNC_FORMAT,
    SeriesStats, Stats, Uuid,
};
use super::sync::{
    Config, HourFile, InventoryFile, Outcome, Pending, Published, Setup, Source, SyncError,
    Synchroniser,
};

/// The moment every step runs at.
pub const NOW: OffsetDateTime = datetime!(2026-03-02 12:00 UTC);

/// Midnight of the day of the test data.
pub const START: OffsetDateTime = datetime!(2026-03-02 00:00 UTC);

/// A directory removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> TempDir {
        let path =
            std::env::temp_dir().join(format!("hostspire-{label}-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A path as git writes it in configuration files and addresses: forward slashes.
pub fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A set of names, for comparing with what a listing printed.
pub fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The names directly inside a folder.
pub fn entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// Every file under a folder, as a path with forward slashes.
pub fn walk(root: &Path) -> BTreeSet<String> {
    fn visit(root: &Path, dir: &Path, files: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let kind = fs::symlink_metadata(&path).unwrap().file_type();
            if kind.is_dir() {
                visit(root, &path, files);
            } else {
                files.insert(slash(path.strip_prefix(root).unwrap()));
            }
        }
    }
    let mut files = BTreeSet::new();
    visit(root, root, &mut files);
    files
}

fn run(mut command: Command, input: Option<&[u8]>) -> Vec<u8> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().unwrap();
    if let Some(bytes) = input {
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// An isolated git: no configuration of the person or the system, a personal identity that
/// hostspire must never use, and a folder for repositories.
pub struct World {
    pub dir: TempDir,
    pub env: Vec<(OsString, OsString)>,
}

impl World {
    /// `extra_config` is appended to the global git configuration of the world.
    pub fn new(label: &str, extra_config: &str) -> World {
        let dir = TempDir::new(label);
        let home = dir.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let config = dir.path().join("gitconfig");
        fs::write(
            &config,
            format!(
                "[user]\n\tname = Alice Personal\n\temail = alice@example.org\n[init]\n\tdefaultBranch = main\n{extra_config}"
            ),
        )
        .unwrap();
        let env = vec![
            (OsString::from("GIT_CONFIG_GLOBAL"), config.into_os_string()),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("HOME"), home.clone().into_os_string()),
            (OsString::from("USERPROFILE"), home.clone().into_os_string()),
            (OsString::from("XDG_CONFIG_HOME"), home.into_os_string()),
        ];
        World { dir, env }
    }

    /// Adds to the global git configuration of the world, for what git runs from now on.
    pub fn append_config(&self, text: &str) {
        let path = self.dir.path().join("gitconfig");
        let mut config = fs::read_to_string(&path).unwrap();
        config.push_str(text);
        fs::write(&path, config).unwrap();
    }

    fn command(&self, repo: Option<&Path>) -> Command {
        let mut command = Command::new("git");
        if let Some(repo) = repo {
            command.arg("--git-dir").arg(repo);
        }
        for (name, value) in &self.env {
            command.env(name, value);
        }
        command
    }

    /// An empty bare repository, standing for the data repository on a host.
    pub fn bare_remote(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(format!("{name}.git"));
        let mut command = self.command(None);
        command
            .args(["init", "--bare", "--quiet", "--initial-branch=main"])
            .arg(&path);
        run(command, None);
        path
    }

    /// The address of a local bare repository, as the test transport accepts it.
    pub fn url(&self, repo: &Path) -> String {
        let path = slash(repo);
        if path.starts_with('/') {
            format!("file://{path}")
        } else {
            format!("file:///{path}")
        }
    }

    /// The text git prints for a command run in a bare repository.
    pub fn git(&self, repo: &Path, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.git_bytes(repo, args))
            .trim()
            .to_owned()
    }

    pub fn git_bytes(&self, repo: &Path, args: &[&str]) -> Vec<u8> {
        let mut command = self.command(Some(repo));
        command.args(args);
        run(command, None)
    }

    /// Whether a git command succeeds, for questions such as "does this object exist".
    pub fn git_succeeds(&self, repo: &Path, args: &[&str]) -> bool {
        let mut command = self.command(Some(repo));
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.status().unwrap().success()
    }

    fn with_index(&self, repo: &Path, index: &Path, args: &[&str], input: Option<&[u8]>) -> String {
        let mut command = self.command(Some(repo));
        command.env("GIT_INDEX_FILE", index).args(args);
        String::from_utf8_lossy(&run(command, input))
            .trim()
            .to_owned()
    }

    /// Writes a commit made by somebody else: the files are `(path, mode, content)`, with the given
    /// parents. Nothing points at it yet.
    pub fn commit(&self, repo: &Path, files: &[(&str, &str, &[u8])], parents: &[&str]) -> String {
        let index = repo.join("test-index");
        let _ = fs::remove_file(&index);
        for (path, mode, bytes) in files {
            let oid = self.with_index(
                repo,
                &index,
                &["hash-object", "-w", "--stdin"],
                Some(*bytes),
            );
            let entry = format!("{mode},{oid},{path}");
            self.with_index(
                repo,
                &index,
                &["update-index", "--add", "--cacheinfo", entry.as_str()],
                None,
            );
        }
        let tree = self.with_index(repo, &index, &["write-tree"], None);
        let _ = fs::remove_file(&index);
        let mut args = vec!["commit-tree", tree.as_str(), "-m", "forged"];
        for parent in parents {
            args.push("-p");
            args.push(*parent);
        }
        self.git(repo, &args)
    }

    /// Makes a branch of a bare repository point at a commit.
    pub fn point(&self, repo: &Path, branch: &str, commit: &str) {
        let reference = format!("refs/heads/{branch}");
        self.git(repo, &["update-ref", reference.as_str(), commit]);
    }

    /// The files of a revision, as paths.
    pub fn files(&self, repo: &Path, revision: &str) -> BTreeSet<String> {
        self.git(repo, &["ls-tree", "-r", "--name-only", revision])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The content of one file of a revision.
    pub fn blob(&self, repo: &Path, revision: &str, path: &str) -> Vec<u8> {
        let spec = format!("{revision}:{path}");
        self.git_bytes(repo, &["cat-file", "blob", spec.as_str()])
    }
}

/// One closed hour of one machine, with one minute of data and a session detail, so that what is
/// published is not an empty document.
pub fn hour_file(machine: Uuid, hour: i64, revision: u32) -> HourFile {
    let start = START + Duration::hours(hour);
    HourFile {
        revision,
        document: HourDocument {
            format: SYNC_FORMAT,
            machine,
            hour: start,
            minutes: vec![MinuteRollup {
                minute: start,
                series: vec![SeriesStats {
                    metric: Metric::CpuUtil,
                    label: None,
                    stats: Stats {
                        count: 60,
                        sum: 3000.0,
                        min: 10.0,
                        max: 90.0,
                    },
                    p05: None,
                    p95: None,
                    foreground: None,
                }],
            }],
            sessions: Vec::new(),
            events: Vec::new(),
        },
        session_details: vec![serde_json::json!({"program": "game:100", "foreground_seconds": 42})],
    }
}

pub fn hour_files(machine: Uuid, hours: &[(i64, u32)]) -> Vec<HourFile> {
    hours
        .iter()
        .map(|(hour, revision)| hour_file(machine, *hour, *revision))
        .collect()
}

pub fn summary(machine: Uuid) -> MachineDocument {
    MachineDocument {
        format: SYNC_FORMAT,
        machine,
        display_name: "Desk".to_owned(),
        os: "Example OS 1".to_owned(),
        cpu: "Example CPU".to_owned(),
        gpus: vec!["Example GPU".to_owned()],
        hostspire_version: "0.1.0".to_owned(),
    }
}

/// A store that hands the same documents out until they are confirmed.
#[derive(Default)]
pub struct Fake {
    pub hours: Vec<HourFile>,
    pub inventories: Vec<InventoryFile>,
    pub acknowledged: Vec<Published>,
    /// How many times the documents were taken for a publication.
    pub pending_calls: usize,
    /// Fail the next confirmation, as a store that is busy would.
    pub fail_next_confirmation: bool,
    /// What the store says it still holds back after handing the documents out.
    pub remaining: usize,
}

impl Fake {
    fn documents(&self, machine: Uuid) -> Pending {
        Pending {
            machine: summary(machine),
            hours: self.hours.clone(),
            inventories: self.inventories.clone(),
        }
    }
}

/// An inventory that tells itself apart by the processor it names.
pub fn inventory_file(at: OffsetDateTime, cpu: &str) -> InventoryFile {
    let mut inventory = Inventory::default();
    inventory.cpu.model = cpu.to_owned();
    InventoryFile { at, inventory }
}

impl Source for Fake {
    type Error = std::io::Error;

    fn pending(&mut self, machine: Uuid, _now: OffsetDateTime) -> Result<Pending, Self::Error> {
        self.pending_calls += 1;
        Ok(self.documents(machine))
    }

    fn remaining(&self) -> usize {
        self.remaining
    }

    fn preview(&mut self, machine: Uuid, _now: OffsetDateTime) -> Result<Pending, Self::Error> {
        Ok(self.documents(machine))
    }

    fn published(&mut self, published: &Published) -> Result<(), Self::Error> {
        if self.fail_next_confirmation {
            self.fail_next_confirmation = false;
            return Err(std::io::Error::other("the store is busy"));
        }
        self.hours.retain(|file| {
            !published
                .hours
                .contains(&(file.document.hour, file.revision))
        });
        self.inventories
            .retain(|file| !published.inventories.contains(&file.at));
        self.acknowledged.push(published.clone());
        Ok(())
    }
}

/// One machine: its folder, its identity, its synchroniser and its store.
pub struct Machine {
    pub id: Uuid,
    pub dir: TempDir,
    pub sync: Synchroniser,
    pub source: Fake,
}

impl Machine {
    /// A new machine with `(hour, revision)` files waiting, synchronising with `remote`.
    pub fn new(world: &World, remote: &str, label: &str, hours: &[(i64, u32)]) -> Machine {
        Machine::with_id(world, remote, label, Uuid::new_v4(), hours)
    }

    /// A machine with a given id, for the same machine in another folder.
    pub fn with_id(
        world: &World,
        remote: &str,
        label: &str,
        id: Uuid,
        hours: &[(i64, u32)],
    ) -> Machine {
        let dir = TempDir::new(label);
        let config = Config::new(dir.path().join("sync"), remote).test_transport(world.env.clone());
        Machine {
            id,
            sync: Synchroniser::open(config).unwrap(),
            source: Fake {
                hours: hour_files(id, hours),
                ..Fake::default()
            },
            dir,
        }
    }

    /// A machine with nothing to publish that reads other machines' files up to `max_file_bytes`.
    pub fn reader(world: &World, remote: &str, label: &str, max_file_bytes: u64) -> Machine {
        let id = Uuid::new_v4();
        let dir = TempDir::new(label);
        let config = Config::new(dir.path().join("sync"), remote)
            .max_file_bytes(max_file_bytes)
            .test_transport(world.env.clone());
        Machine {
            id,
            sync: Synchroniser::open(config).unwrap(),
            source: Fake::default(),
            dir,
        }
    }

    pub fn setup(&self) -> Result<Setup, SyncError> {
        self.sync.setup(NOW)
    }

    pub fn publish(&mut self) -> Result<Outcome, SyncError> {
        self.sync.publish(self.id, &mut self.source, NOW)
    }

    /// The branch of the machine, without `refs/heads/`.
    pub fn branch(&self) -> String {
        format!("machines/{}", self.id)
    }

    /// The local repository of the machine, for looking at what it holds.
    pub fn repo(&self) -> PathBuf {
        self.dir.path().join("sync").join("repo.git")
    }
}

/// What the tests record of the events of the library.
#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<String>>);

impl Capture {
    pub fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push_str(&fields.0);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}
