//! Reading the other machines: which machines the repository has, fetching their current files, and
//! reading their documents from Git objects.
//!
//! Nothing from the remote is ever written as a file. A fetch brings the current commit of a branch,
//! without its history, into a private ref namespace of the local repository, and documents are read
//! from the objects. A path that hostspire does not write, a link, a file over the size limit, and a
//! file of an unknown format are left out; the rest of the machine is read all the same.

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use super::documents::{
    Document, Kind, MACHINE_FILE, Skipped, branch_name, classify, decode_machine,
};
use super::engine::{Synchroniser, clear_stale, prepare};
use super::git::{Fetched, Git};
use super::{SyncError, Uuid};

/// The ref a machine's branch is fetched to.
pub(super) fn tracking(machine: Uuid) -> String {
    format!("refs/hostspire/machines/{machine}")
}

/// The largest `machine.json` read to find a name.
const MAX_MACHINE_BYTES: u64 = 64 * 1024;

/// How many files are read from the repository by one command.
const CHUNK_FILES: usize = 256;

/// How many bytes are read from the repository by one command, unless one file is larger.
const CHUNK_BYTES: u64 = 16 * 1024 * 1024;

/// A machine of the data repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineInfo {
    /// The machine id, which names its branch.
    pub id: Uuid,
    /// The name the person gave the machine, when it could be read.
    pub name: Option<String>,
    /// Whether the current files of the machine were pulled to this computer.
    pub pulled: bool,
}

/// Which machines [`Synchroniser::pull`] fetches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// These machines.
    Machines(Vec<Uuid>),
    /// Every machine of the repository except this one.
    AllBut(Uuid),
}

/// What [`Synchroniser::pull`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pulled {
    /// The machines whose current files are now on this computer.
    pub fetched: Vec<Uuid>,
    /// The machines whose branch could not be fetched, for instance because it is damaged. The others
    /// were fetched all the same.
    pub failed: Vec<Uuid>,
    /// The machines that were asked for and are not in the repository.
    pub missing: Vec<Uuid>,
}

/// What [`Synchroniser::documents`] left out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadReport {
    /// Files of the expected kind that could not be used, with the reason.
    pub skipped: Vec<Skipped>,
    /// How many entries of the branch were ignored without being read: links, folders that hostspire
    /// does not write, and paths it never uses.
    pub ignored: usize,
    /// How many entries of the files that were read were left out because they hold a name this
    /// version does not know: a metric, an event kind or severity, an activity kind or a session
    /// outcome that a newer version added. The rest of those files was read.
    pub unknown: usize,
}

/// A file of a pulled branch that will be read.
struct Wanted {
    kind: Kind,
    path: String,
    oid: String,
    size: u64,
}

/// The machines the remote has, from the names of its branches.
fn machine_ids(heads: &BTreeMap<String, String>) -> Vec<Uuid> {
    heads
        .keys()
        .filter_map(|name| name.strip_prefix("refs/heads/machines/"))
        .filter_map(|id| {
            Uuid::parse_str(id)
                .ok()
                .filter(|parsed| parsed.to_string() == id)
        })
        .collect()
}

/// Whether a failure concerns one machine's branch and must not stop the others.
fn isolated(error: &SyncError) -> bool {
    matches!(error, SyncError::Git { .. } | SyncError::Document(_))
}

/// The name in a `machine.json`, without control characters and at most 80 characters.
fn display_name(bytes: &[u8]) -> Option<String> {
    let document = decode_machine(bytes).ok()?;
    let name: String = document
        .display_name
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

impl Synchroniser {
    /// Lists the machines of the repository, with their names.
    ///
    /// The machines come from the branch names, which costs one call. A name is read from the
    /// `machine.json` of each branch with the smallest fetch that works: a fetch without history and,
    /// where the remote supports it, without file contents but one. Nothing else of another machine
    /// is downloaded, and a machine whose name cannot be read is listed without one.
    ///
    /// # Errors
    ///
    /// [`SyncError::Offline`] when the remote cannot be reached, [`SyncError::NotSetUp`],
    /// [`SyncError::ForeignRemote`], [`SyncError::NewerFormat`], [`SyncError::InvalidRemote`],
    /// [`SyncError::Authentication`], [`SyncError::Busy`], [`SyncError::Cancelled`] and git or file
    /// failures.
    pub fn machines(&self) -> Result<Vec<MachineInfo>, SyncError> {
        let _lock = self.begin()?;
        let heads = self.online()?;
        let ids = machine_ids(&heads);
        let names = self.names(&ids)?;
        let mut machines = Vec::with_capacity(ids.len());
        for id in ids {
            machines.push(MachineInfo {
                id,
                name: names.get(&id).cloned(),
                pulled: self.git.rev_parse(&tracking(id))?.is_some(),
            });
        }
        Ok(machines)
    }

    /// The names of the machines, read in a repository of their own so that the partial fetch cannot
    /// change how the files of the machines that are pulled are fetched.
    fn names(&self, ids: &[Uuid]) -> Result<BTreeMap<Uuid, String>, SyncError> {
        let mut names = BTreeMap::new();
        if ids.is_empty() {
            return Ok(names);
        }
        let folder = self.config.dir.join("names.git");
        let git = Git::new(&self.config, folder.clone(), self.cancel.clone());
        git.init("main")?;
        clear_stale(&folder);
        prepare(&git, &self.config)?;
        for id in ids {
            let reference = format!("refs/names/{id}");
            let refspec = format!("+refs/heads/{}:{reference}", branch_name(*id));
            match git.fetch(&[refspec], Some("blob:none")) {
                Ok(Fetched::Done) => {}
                Ok(Fetched::Offline) => return Err(SyncError::Offline),
                Err(error) if isolated(&error) => continue,
                Err(error) => return Err(error),
            }
            let spec = format!("{reference}:{MACHINE_FILE}");
            match git.small_blob(&spec, MAX_MACHINE_BYTES) {
                Ok(Some(bytes)) => {
                    if let Some(name) = display_name(&bytes) {
                        names.insert(*id, name);
                    }
                }
                Ok(None) => {}
                Err(error) if isolated(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(names)
    }

    /// Fetches the current files of other machines, without their history, into a private part of the
    /// local repository. A later pull brings only what is new, and one machine's pull does not fetch
    /// another's objects. Nothing is checked out.
    ///
    /// A machine whose branch cannot be fetched is reported in [`Pulled::failed`] and the others are
    /// still fetched.
    ///
    /// # Errors
    ///
    /// [`SyncError::Offline`] when the remote cannot be reached, [`SyncError::NotSetUp`],
    /// [`SyncError::ForeignRemote`], [`SyncError::NewerFormat`], [`SyncError::InvalidRemote`],
    /// [`SyncError::Authentication`], [`SyncError::Busy`], [`SyncError::Cancelled`] and git or file
    /// failures.
    pub fn pull(&self, selection: &Selection) -> Result<Pulled, SyncError> {
        let _lock = self.begin()?;
        let heads = self.online()?;
        let available = machine_ids(&heads);
        let mut pulled = Pulled::default();
        let wanted: Vec<Uuid> = match selection {
            Selection::Machines(ids) => {
                for id in ids {
                    if !available.contains(id) {
                        pulled.missing.push(*id);
                    }
                }
                ids.iter()
                    .copied()
                    .filter(|id| available.contains(id))
                    .collect()
            }
            Selection::AllBut(own) => available.into_iter().filter(|id| id != own).collect(),
        };
        for id in wanted {
            let refspec = format!("+refs/heads/{}:{}", branch_name(id), tracking(id));
            match self.git.fetch(&[refspec], None) {
                Ok(Fetched::Done) => pulled.fetched.push(id),
                Ok(Fetched::Offline) => return Err(SyncError::Offline),
                Err(error) if isolated(&error) => {
                    tracing::warn!(machine = %id, "the branch of a machine could not be fetched");
                    pulled.failed.push(id);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(pulled)
    }

    /// Reads the documents of a pulled machine from Git objects: its summary, its inventories and its
    /// hours, oldest first, one at a time, so a year of data is never in memory at once. `visit` can
    /// stop the reading by returning [`ControlFlow::Break`].
    ///
    /// Only paths that hostspire writes are read, as regular files and up to the size limit of the
    /// configuration. Everything else is ignored, and a file of an unknown format, a damaged file or a
    /// file about another machine or hour is skipped and reported in the result. An entry that holds
    /// a name a newer version added is left out of its file, which is read otherwise, and counted in
    /// [`ReadReport::unknown`]. This needs no
    /// network and does not take the lock, so it can run while a synchronisation does.
    ///
    /// # Errors
    ///
    /// [`SyncError::NotPulled`] when the machine was not pulled, and git failures.
    pub fn documents<F>(&self, machine: Uuid, mut visit: F) -> Result<ReadReport, SyncError>
    where
        F: FnMut(Document) -> ControlFlow<()>,
    {
        if !self.config.dir.join("repo.git").join("HEAD").is_file() {
            return Err(SyncError::NotPulled);
        }
        let tip = self
            .git
            .rev_parse(&tracking(machine))?
            .ok_or(SyncError::NotPulled)?;
        let mut read = ReadReport::default();
        let mut files: Vec<Wanted> = Vec::new();
        for entry in self.git.tree(&tip)? {
            let regular =
                entry.kind == "blob" && matches!(entry.mode.as_str(), "100644" | "100755");
            let kind = classify(&entry.path).filter(|_| regular);
            let Some(kind) = kind else {
                read.ignored += 1;
                continue;
            };
            match entry.size {
                Some(size) if size <= self.config.max_file_bytes => files.push(Wanted {
                    kind,
                    path: entry.path,
                    oid: entry.oid,
                    size,
                }),
                _ => read.skipped.push(Skipped {
                    path: entry.path,
                    reason: "larger than the limit",
                }),
            }
        }
        files.sort_by_key(|file| file.kind.key());

        let mut start = 0;
        while start < files.len() {
            let mut end = start;
            let mut bytes = 0;
            while end < files.len()
                && end - start < CHUNK_FILES
                && (end == start || bytes + files[end].size <= CHUNK_BYTES)
            {
                bytes += files[end].size;
                end += 1;
            }
            let chunk = &files[start..end];
            let oids: Vec<&str> = chunk.iter().map(|file| file.oid.as_str()).collect();
            let contents = self.git.blobs(&oids)?;
            for (file, content) in chunk.iter().zip(contents) {
                match Document::decode(machine, file.kind, &content) {
                    Ok((document, unknown)) => {
                        read.unknown += unknown;
                        if visit(document).is_break() {
                            return Ok(read);
                        }
                    }
                    Err(reason) => read.skipped.push(Skipped {
                        path: file.path.clone(),
                        reason,
                    }),
                }
            }
            start = end;
        }
        if !read.skipped.is_empty() || read.unknown > 0 {
            tracing::warn!(
                machine = %machine,
                skipped = read.skipped.len(),
                unknown = read.unknown,
                "files or entries of a machine were left out"
            );
        }
        Ok(read)
    }
}
