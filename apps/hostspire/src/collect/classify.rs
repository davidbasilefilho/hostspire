//! From the processes of one tick to the programs a person runs.
//!
//! The processes form a tree, and the tree says what belongs together. A process joins its
//! parent when it is the same executable or lives in the parent's own install folder, which
//! keeps a browser with fifty processes one application. A host (a terminal, a shell, an editor,
//! a process supervisor, a container or remote shell, a game launcher) starts programs on the
//! person's behalf, so only its own helpers stay with it and every other child starts an
//! activity of its own. A compiler, package manager or build driver roots a build, and
//! everything under it, whatever the executable, belongs to the build.
//!
//! Hosts, build tools and system components are named in [`crate::collect::known`]; structure decides
//! everything else.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::model::{Activity, ActivityKind};
use hostspire_platform::{ExecutableInfo, ProcessInfo};

use crate::collect::config::{Effect, Rules};
use crate::collect::games::{GameLibrary, normalise};
use crate::collect::known;
use crate::collect::session::Program;

/// The longest chain of parents followed; a longer one is a loop.
const MAX_ANCESTORS: usize = 256;

/// What the classifier asks of the world outside the process list, so that tests can answer.
pub trait Environment {
    /// The project of a working directory: the base name of the enclosing Git root, when there
    /// is one.
    fn project_of(&mut self, cwd: &Path) -> Option<String>;

    /// What the executable says about itself.
    fn describe(&mut self, exe: &Path) -> ExecutableInfo;
}

/// The real world: folders and executables on this machine. Answers are remembered, because
/// neither a project nor an executable changes between two ticks.
#[derive(Debug, Default)]
pub struct SystemEnvironment {
    projects: HashMap<PathBuf, Option<String>>,
    executables: HashMap<PathBuf, ExecutableInfo>,
}

/// The most answers remembered of each kind.
const REMEMBERED: usize = 4096;

impl Environment for SystemEnvironment {
    fn project_of(&mut self, cwd: &Path) -> Option<String> {
        if self.projects.len() >= REMEMBERED {
            self.projects.clear();
        }
        self.projects
            .entry(cwd.to_path_buf())
            .or_insert_with(|| project_name(cwd, |folder| folder.join(".git").exists()))
            .clone()
    }

    fn describe(&mut self, exe: &Path) -> ExecutableInfo {
        if self.executables.len() >= REMEMBERED {
            self.executables.clear();
        }
        self.executables
            .entry(exe.to_path_buf())
            .or_insert_with(|| hostspire_platform::executable_info(exe))
            .clone()
    }
}

/// The base name of the nearest folder above `cwd`, or `cwd` itself, that `is_root` accepts.
pub(in crate::collect) fn project_name(
    cwd: &Path,
    is_root: impl Fn(&Path) -> bool,
) -> Option<String> {
    cwd.ancestors()
        .find(|folder| is_root(folder))
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
}

/// A program found running in one tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The program, with the name it has before its executable is asked for a product name.
    pub program: Program,
    /// An executable of the program, to ask for its version and product name.
    pub exe: Option<PathBuf>,
    /// Whether the name should become the product name of `exe` when it states one.
    pub name_from_product: bool,
    /// The positions in the list of processes that belong to the program. Components that are
    /// not recorded (crash handlers, updaters) are not among them.
    pub members: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tag {
    Rule(usize),
    Game(usize),
}

struct Node<'a> {
    info: &'a ProcessInfo,
    /// Lowercase name of the executable without extension.
    name: String,
    /// The normalised path of the executable.
    exe: Option<String>,
    /// The folder of the executable, when it is its own.
    install: Option<String>,
    game: Option<usize>,
    rule: Option<usize>,
    excluded: bool,
    ignored: bool,
    build: bool,
    host: bool,
}

impl<'a> Node<'a> {
    fn new(info: &'a ProcessInfo, games: &GameLibrary, rules: &Rules) -> Node<'a> {
        let name = match &info.exe {
            Some(exe) => {
                let stem = known::stem(exe);
                if stem.is_empty() {
                    known::plain(&info.name)
                } else {
                    stem
                }
            }
            None => known::plain(&info.name),
        };
        let (rule, excluded) = match rules.find(&name) {
            Some((position, found)) => match &found.effect {
                Effect::Exclude => (None, true),
                Effect::Program { .. } => (Some(position), false),
            },
            None => (None, false),
        };
        let ignored = excluded
            || (rule.is_none() && known::is_ignored_by_default(&name, info.exe.as_deref()));
        Node {
            info,
            exe: info
                .exe
                .as_ref()
                .map(|path| normalise(&path.to_string_lossy())),
            install: info.exe.as_deref().and_then(known::install_folder),
            game: info.exe.as_deref().and_then(|path| games.find_index(path)),
            build: known::is_build_tool(&name),
            host: known::is_host(&name),
            name,
            rule,
            excluded,
            ignored,
        }
    }

    /// The program a game library or a rule says this is, if either does.
    fn tag(&self) -> Option<Tag> {
        self.rule
            .map(Tag::Rule)
            .or_else(|| self.game.map(Tag::Game))
    }
}

/// The same executable, or, when a path is unknown, the same name.
fn same_program(a: &Node<'_>, b: &Node<'_>) -> bool {
    match (&a.exe, &b.exe) {
        (Some(x), Some(y)) => x == y,
        _ => a.name == b.name,
    }
}

/// Whether `child` stays with its `parent`.
fn together(parent: &Node<'_>, child: &Node<'_>) -> bool {
    if same_program(parent, child) {
        return true;
    }
    // A game of a library and a program a rule names are their own activity, wherever they were
    // started from; their helpers carry the same tag and stay.
    if parent.tag().is_some() || child.tag().is_some() {
        return parent.tag() == child.tag();
    }
    let (Some(folder), Some(child_folder)) = (&parent.install, &child.install) else {
        return false;
    };
    let below = child_folder
        .strip_prefix(folder.as_str())
        .is_some_and(|rest| rest.starts_with('/'));
    if parent.host {
        // A host has helpers of its own beside it only when they are hosts too (one terminal in
        // two executables); a program bundled below its folder is part of it. Anything else in
        // the folder is a tool that the host started.
        below || (child_folder == folder && child.host)
    } else {
        below || child_folder == folder
    }
}

/// The depth of every process: the length of the chain of parents above it.
fn depths(parents: &[Option<usize>]) -> Vec<usize> {
    parents
        .iter()
        .enumerate()
        .map(|(start, _)| {
            let mut depth = 0;
            let mut current = start;
            while let Some(parent) = parents[current] {
                depth += 1;
                current = parent;
                if depth >= MAX_ANCESTORS {
                    break;
                }
            }
            depth
        })
        .collect()
}

/// The index of the parent of every process that has one in the list. A parent that started
/// after its child is a process id that was reused, not a parent.
fn parents(processes: &[ProcessInfo]) -> Vec<Option<usize>> {
    let position: HashMap<u32, usize> = processes
        .iter()
        .enumerate()
        .map(|(index, process)| (process.pid, index))
        .collect();
    processes
        .iter()
        .enumerate()
        .map(|(index, process)| {
            let parent = *position.get(&process.parent?)?;
            if parent == index {
                return None;
            }
            match (processes[parent].started_at, process.started_at) {
                (Some(parent_start), Some(child_start)) if parent_start > child_start => None,
                _ => Some(parent),
            }
        })
        .collect()
}

/// Finds the programs among `processes`: every group that is worth recording, with the
/// positions of its processes. Groups of the same program (two windows, two executables of one
/// rule) are one. The result is in the order of the program keys.
#[must_use]
pub fn classify(
    processes: &[ProcessInfo],
    games: &GameLibrary,
    rules: &Rules,
    environment: &mut dyn Environment,
) -> Vec<Found> {
    let nodes: Vec<Node<'_>> = processes
        .iter()
        .map(|process| Node::new(process, games, rules))
        .collect();
    let parent = parents(processes);
    let depth = depths(&parent);
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&index| depth[index]);

    // The root of the group each process belongs to. A parent is decided before its children.
    let mut owner: Vec<usize> = (0..nodes.len()).collect();
    let mut decided = vec![false; nodes.len()];
    for &index in &order {
        owner[index] = match parent[index] {
            Some(above) if decided[above] => {
                let root = owner[above];
                if nodes[root].build {
                    // Everything under a build tool is the build.
                    root
                } else if nodes[index].build {
                    index
                } else if together(&nodes[above], &nodes[index]) {
                    root
                } else {
                    index
                }
            }
            _ => index,
        };
        decided[index] = true;
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &index in &order {
        groups.entry(owner[index]).or_default().push(index);
    }

    let mut found: Vec<Found> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for (root, members) in groups {
        if nodes[root].excluded {
            continue;
        }
        let kept: Vec<usize> = members
            .into_iter()
            .filter(|&member| !nodes[member].ignored)
            .collect();
        let Some(program) = resolve(&nodes, root, &kept, games, rules, environment) else {
            continue;
        };
        match by_key.get(&program.program.key) {
            Some(&existing) => {
                found[existing].members.extend(program.members);
                if found[existing].exe.is_none() {
                    found[existing].exe = program.exe;
                }
            }
            None => {
                by_key.insert(program.program.key.clone(), found.len());
                found.push(program);
            }
        }
    }
    found.sort_by(|a, b| a.program.key.cmp(&b.program.key));
    found
}

/// The program a group is, from the processes of it that are worth recording.
fn resolve(
    nodes: &[Node<'_>],
    root: usize,
    members: &[usize],
    games: &GameLibrary,
    rules: &Rules,
    environment: &mut dyn Environment,
) -> Option<Found> {
    let first = *members.first()?;
    let exe = members
        .iter()
        .find_map(|&member| nodes[member].info.exe.clone());
    let found = |key: String, activity: Activity, name_from_product: bool| Found {
        program: Program {
            key,
            activity,
            version: None,
        },
        exe: exe.clone(),
        name_from_product,
        members: members.to_vec(),
    };

    if let Some(position) = members.iter().find_map(|&member| nodes[member].rule) {
        let rule = rules.get(position)?;
        let Effect::Program { name, kind } = &rule.effect else {
            return None;
        };
        let executable = rule
            .executables
            .first()
            .cloned()
            .unwrap_or_else(|| nodes[first].name.clone());
        return Some(found(
            format!("rule:{}", name.trim().to_lowercase().replace(' ', "-")),
            Activity {
                kind: *kind,
                name: name.clone(),
                executable,
                project: None,
            },
            false,
        ));
    }
    if let Some(index) = members.iter().find_map(|&member| nodes[member].game) {
        let game = games.games().get(index)?;
        return Some(found(
            game.key(),
            Activity {
                kind: ActivityKind::Game,
                name: game.name.clone(),
                executable: nodes[first].name.clone(),
                project: None,
            },
            false,
        ));
    }
    if nodes[root].build {
        let tool = nodes[root].name.clone();
        let project = nodes[root]
            .info
            .cwd
            .as_deref()
            .and_then(|cwd| environment.project_of(cwd));
        return Some(found(
            format!("build:{}:{tool}", project.as_deref().unwrap_or("?")),
            Activity {
                kind: ActivityKind::Build,
                name: tool.clone(),
                executable: tool,
                project,
            },
            false,
        ));
    }
    let name = nodes[first].name.clone();
    Some(found(
        format!("app:{name}"),
        Activity {
            kind: ActivityKind::App,
            name: name.clone(),
            executable: name,
            project: None,
        },
        true,
    ))
}

#[cfg(test)]
mod tests {
    use crate::model::OffsetDateTime;

    use super::*;
    use crate::collect::config::Rule;
    use crate::collect::games::{Game, Store};

    struct Fake;

    impl Environment for Fake {
        fn project_of(&mut self, cwd: &Path) -> Option<String> {
            project_name(cwd, |folder| folder.ends_with("example-project"))
        }

        fn describe(&mut self, _exe: &Path) -> ExecutableInfo {
            ExecutableInfo::default()
        }
    }

    fn process(pid: u32, parent: u32, exe: &str) -> ProcessInfo {
        let name = exe.rsplit(['/', '\\']).next().unwrap_or(exe).to_owned();
        ProcessInfo {
            pid,
            parent: Some(parent),
            name,
            exe: Some(PathBuf::from(exe)),
            cwd: None,
            started_at: None,
            cpu_percent: None,
            memory_bytes: 0,
            gpu_percent: None,
            disk_read_bytes: None,
            disk_written_bytes: None,
        }
    }

    fn keys(found: &[Found]) -> Vec<&str> {
        found.iter().map(|f| f.program.key.as_str()).collect()
    }

    fn run(processes: &[ProcessInfo], games: &GameLibrary, rules: &Rules) -> Vec<Found> {
        classify(processes, games, rules, &mut Fake)
    }

    const EXPLORER: &str = r"C:\Windows\explorer.exe";
    const BROWSER: &str = r"C:\Apps\Example Browser\browser.exe";

    // Mistake caught: the processes of a browser counted as fifty programs, or its crash handler
    // counted among its own use, or the desktop that started it counted as a program.
    #[test]
    fn a_browser_with_many_processes_is_one_application() {
        let mut processes = vec![process(1, 0, EXPLORER), process(10, 1, BROWSER)];
        for pid in 11..61 {
            processes.push(process(pid, 10, BROWSER));
        }
        processes.push(process(
            70,
            10,
            r"C:\Apps\Example Browser\crashpad_handler.exe",
        ));
        let found = run(&processes, &GameLibrary::default(), &Rules::default());
        assert_eq!(keys(&found), vec!["app:browser"]);
        assert_eq!(
            found[0].members.len(),
            51,
            "the crash handler is not a member"
        );
        assert_eq!(found[0].program.activity.kind, ActivityKind::App);
    }

    // Mistake caught: a host swallowing the programs it starts. A build started from an
    // editor's terminal and a game started from a launcher must each be an activity of their
    // own, the editor must keep its own helpers, and the launcher must not be recorded.
    #[test]
    fn hosts_keep_their_helpers_and_not_the_programs_they_start() {
        let game_folder = r"C:\Program Files (x86)\Steam\steamapps\common\Example Game";
        let games = GameLibrary::new(vec![Game::new(
            Store::Steam,
            "1000",
            "Example Game",
            game_folder,
        )]);
        let mut cargo = process(40, 30, r"C:\Users\someone\.cargo\bin\cargo.exe");
        cargo.cwd = Some(PathBuf::from("/work/example-project/crates/part"));
        let processes = vec![
            process(1, 0, EXPLORER),
            // An editor with two helpers of its own and a terminal below it.
            process(10, 1, r"C:\Apps\Example Editor\code.exe"),
            process(11, 10, r"C:\Apps\Example Editor\code.exe"),
            process(12, 10, r"C:\Apps\Example Editor\code.exe"),
            process(20, 10, r"C:\Program Files\PowerShell\7\pwsh.exe"),
            process(30, 20, r"C:\Program Files\PowerShell\7\pwsh.exe"),
            // The build the shell started: the driver and three compilers.
            cargo,
            process(
                41,
                40,
                r"C:\Users\someone\.rustup\toolchains\stable\bin\rustc.exe",
            ),
            process(
                42,
                40,
                r"C:\Users\someone\.rustup\toolchains\stable\bin\rustc.exe",
            ),
            process(43, 41, r"C:\Windows\System32\cmd.exe"),
            // A launcher with a helper, and the game it started.
            process(50, 1, r"C:\Program Files (x86)\Steam\steam.exe"),
            process(51, 50, r"C:\Program Files (x86)\Steam\steamwebhelper.exe"),
            process(52, 50, &format!(r"{game_folder}\game.exe")),
            process(53, 52, &format!(r"{game_folder}\bin\worker.exe")),
        ];
        let found = run(&processes, &games, &Rules::default());
        assert_eq!(
            keys(&found),
            vec![
                "app:code",
                "app:pwsh",
                "build:example-project:cargo",
                "steam:1000"
            ]
        );
        let members = |key: &str| {
            found
                .iter()
                .find(|f| f.program.key == key)
                .map(|f| f.members.clone())
                .unwrap_or_default()
        };
        assert_eq!(
            members("app:code"),
            vec![1, 2, 3],
            "the editor and its two helpers"
        );
        assert_eq!(
            members("app:pwsh"),
            vec![4, 5],
            "the shell tree, apart from the build"
        );
        assert_eq!(
            members("build:example-project:cargo"),
            vec![6, 7, 8],
            "the driver and its compilers; the system's command shell is not recorded"
        );
        assert_eq!(
            members("steam:1000"),
            vec![12, 13],
            "the game and its worker"
        );
        let build = found
            .iter()
            .find(|f| f.program.key.starts_with("build:"))
            .expect("build");
        assert_eq!(
            build.program.activity.project.as_deref(),
            Some("example-project")
        );
        assert_eq!(build.program.activity.kind, ActivityKind::Build);
    }

    // Mistake caught: a launcher, an updater, an overlay or a system component recorded as the
    // software the person uses.
    #[test]
    fn launchers_updaters_and_system_components_are_not_recorded() {
        let processes = vec![
            process(1, 0, EXPLORER),
            process(
                2,
                1,
                r"C:\Program Files\Epic Games\Launcher\Portal\Binaries\EpicGamesLauncher.exe",
            ),
            process(3, 1, r"C:\Apps\Example Tool\example_updater.exe"),
            process(4, 1, r"C:\Windows\System32\svchost.exe"),
            process(5, 1, r"C:\Apps\Example Tool\overlay.exe"),
            process(6, 1, r"C:\Apps\Example Tool\tool.exe"),
        ];
        let found = run(&processes, &GameLibrary::default(), &Rules::default());
        assert_eq!(keys(&found), vec!["app:tool"]);
    }

    // Mistake caught: rules that do nothing, or that can not rescue a program the defaults leave
    // out, or that cannot group the executables of one program into one activity.
    #[test]
    fn rules_exclude_rename_and_group() {
        let processes = vec![
            process(1, 0, EXPLORER),
            process(2, 1, r"C:\Apps\Suite\suite_main.exe"),
            process(3, 1, r"C:\Apps\Suite\suite_render.exe"),
            process(4, 1, r"C:\Apps\Noisy\noisy.exe"),
            process(5, 1, r"C:\Apps\Tool\tool_updater.exe"),
        ];
        let rules = Rules::new(vec![
            Rule::program(
                &["suite_main.exe", "suite_render"],
                "Example Suite",
                ActivityKind::App,
            ),
            Rule::exclude(&["Noisy"]),
            Rule::program(&["tool_updater"], "Tool Updater", ActivityKind::App),
        ]);
        let found = run(&processes, &GameLibrary::default(), &rules);
        assert_eq!(
            keys(&found),
            vec!["rule:example-suite", "rule:tool-updater"]
        );
        assert_eq!(found[0].members, vec![1, 2]);
        assert_eq!(found[0].program.activity.name, "Example Suite");
        assert_eq!(found[0].program.activity.executable, "suite_main");
    }

    // Mistake caught: the history of a game split because it was updated, moved to another
    // library or run on another system; the identity must be the store's, not a path.
    #[test]
    fn a_game_keeps_its_identity_across_updates_and_folders() {
        let game = |folder: &str, exe: &str| {
            let games = GameLibrary::new(vec![Game::new(
                Store::Steam,
                "1000",
                "Example Game",
                folder,
            )]);
            let processes = vec![process(1, 0, EXPLORER), process(2, 1, exe)];
            run(&processes, &games, &Rules::default())
        };
        let before = game(
            r"C:\Steam\steamapps\common\Example Game",
            r"C:\Steam\steamapps\common\Example Game\game.exe",
        );
        let after = game(
            r"D:\Library\steamapps\common\Example Game",
            r"D:\Library\steamapps\common\Example Game\bin\game.exe",
        );
        assert_eq!(before[0].program, after[0].program);
        assert_eq!(before[0].program.key, "steam:1000");
    }

    // Mistake caught: a tool started by a program outside its folder merged into the program, or
    // a loop of parents (a reused process id) hanging or merging unrelated processes.
    #[test]
    fn strangers_and_loops_do_not_merge() {
        let processes = vec![
            process(1, 0, EXPLORER),
            process(2, 1, r"C:\Apps\One\one.exe"),
            process(3, 2, r"C:\Apps\Other\other.exe"),
            process(10, 11, r"C:\Apps\LoopA\a.exe"),
            process(11, 10, r"C:\Apps\LoopB\b.exe"),
        ];
        let found = run(&processes, &GameLibrary::default(), &Rules::default());
        assert_eq!(keys(&found), vec!["app:a", "app:b", "app:one", "app:other"]);
    }

    // Mistake caught: a parent that started after its child (a reused process id) treated as the
    // parent, which would put a program of the same folder into the activity of a stranger.
    #[test]
    fn a_parent_younger_than_its_child_is_not_a_parent() {
        let early = OffsetDateTime::UNIX_EPOCH;
        let late = early + time::Duration::hours(1);
        let mut parent = process(2, 1, r"C:\Apps\Suite\main.exe");
        parent.started_at = Some(late);
        let mut child = process(3, 2, r"C:\Apps\Suite\tool.exe");
        child.started_at = Some(early);
        let processes = [process(1, 0, EXPLORER), parent.clone(), child.clone()];
        let found = run(&processes, &GameLibrary::default(), &Rules::default());
        assert_eq!(keys(&found), vec!["app:main", "app:tool"]);

        // The same two processes, with the parent the older one, are one program.
        parent.started_at = Some(early);
        child.started_at = Some(late);
        let processes = [process(1, 0, EXPLORER), parent, child];
        let found = run(&processes, &GameLibrary::default(), &Rules::default());
        assert_eq!(keys(&found), vec!["app:main"]);
    }

    // Mistake caught: the project taken from the wrong folder, or a path with no Git root given
    // a name anyway.
    #[test]
    fn the_project_is_the_base_name_of_the_git_root() {
        let is_root = |folder: &Path| folder.ends_with("example-project");
        assert_eq!(
            project_name(Path::new("/work/example-project/crates/part"), is_root),
            Some("example-project".to_owned())
        );
        assert_eq!(project_name(Path::new("/work/other"), is_root), None);
    }
}
