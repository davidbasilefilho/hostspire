//! What the person can change about which software is recorded, and when.

use crate::model::ActivityKind;

use crate::collect::known;

/// When a program counts as substantial, and how sessions bridge gaps.
///
/// A program is substantial when the person is using it (it stays in the foreground for
/// [`use_seconds`](ActivityConfig::use_seconds) within
/// [`use_window_seconds`](ActivityConfig::use_window_seconds)) or when the machine is working
/// for it (a notable share of the CPU or the GPU for a while, in the foreground or not).
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityConfig {
    /// Foreground time that makes a program substantial. The default is 60 s.
    pub use_seconds: f64,
    /// The span in which that foreground time must fall. The default is 5 minutes.
    pub use_window_seconds: f64,
    /// Share of the machine's CPU that counts as work, in percent. The default is 10.
    pub work_cpu_percent: f64,
    /// Share of the GPU that counts as work, in percent. The default is 15.
    pub work_gpu_percent: f64,
    /// How long that share is kept to count; it must fall in twice that time. The default is
    /// 30 s.
    pub work_seconds: f64,
    /// Share of the machine's CPU that counts as work for a build, in percent. Compilers are
    /// known to do real work, so the bar is lower. The default is 2.
    pub build_cpu_percent: f64,
    /// How long a build keeps that share to count. The default is 5 s.
    pub build_seconds: f64,
    /// How long a session tolerates the program being gone before it ends. The default is 15 s.
    pub grace_seconds: f64,
    /// The same for a program that stays open in the background, where the person is rarely in
    /// front of it. The default is 5 minutes.
    pub background_grace_seconds: f64,
    /// Share of its time in the background above which a program counts as one that stays open
    /// in the background (between 0 and 1). The default is one half.
    pub background_share: f64,
    /// The longest time between two ticks that counts. A longer gap (a suspended machine, a
    /// stopped service) was not observed and counts for nothing, so that it does not turn into
    /// hours of activity. The default is 30 s.
    pub max_step_seconds: f64,
    /// How soon before it became substantial a program that was started counts as begun: a
    /// session is dated back to the launch when the launch was this close. The default is two
    /// minutes.
    pub launch_seconds: f64,
    /// The time between two points of the series stored with a session. The default is 10 s. A
    /// session that would pass 20 000 points of a metric has its neighbouring points merged and
    /// its own period doubled, as often as it takes, so this is where each session starts.
    pub series_seconds: f64,
}

impl Default for ActivityConfig {
    fn default() -> Self {
        ActivityConfig {
            use_seconds: 60.0,
            use_window_seconds: 300.0,
            work_cpu_percent: 10.0,
            work_gpu_percent: 15.0,
            work_seconds: 30.0,
            build_cpu_percent: 2.0,
            build_seconds: 5.0,
            grace_seconds: 15.0,
            background_grace_seconds: 300.0,
            background_share: 0.5,
            max_step_seconds: 30.0,
            launch_seconds: 120.0,
            series_seconds: 10.0,
        }
    }
}

/// What a rule does with the executables it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// The executables are never recorded, whatever they do.
    Exclude,
    /// The executables are one program with this name and category, recorded even when they
    /// would be left out by default (a launcher, an updater). With one executable this renames
    /// it; with several it groups them.
    Program {
        /// The name the program is recorded under.
        name: String,
        /// How the program is categorised.
        kind: ActivityKind,
    },
}

/// A rule about executables, named by file name without the extension and ignoring case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The executables the rule applies to, as `game` for `game.exe`.
    pub executables: Vec<String>,
    /// What to do with them.
    pub effect: Effect,
}

impl Rule {
    /// A rule that excludes `executables`.
    #[must_use]
    pub fn exclude(executables: &[&str]) -> Rule {
        Rule {
            executables: executables.iter().map(|name| known::plain(name)).collect(),
            effect: Effect::Exclude,
        }
    }

    /// A rule that records `executables` as one program.
    #[must_use]
    pub fn program(executables: &[&str], name: &str, kind: ActivityKind) -> Rule {
        Rule {
            executables: executables.iter().map(|name| known::plain(name)).collect(),
            effect: Effect::Program {
                name: name.to_owned(),
                kind,
            },
        }
    }
}

/// The rules, in order; the first that names an executable applies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    rules: Vec<Rule>,
}

impl Rules {
    /// Rules to apply in order.
    #[must_use]
    pub fn new(rules: Vec<Rule>) -> Rules {
        Rules {
            rules: rules
                .into_iter()
                .map(|rule| Rule {
                    executables: rule
                        .executables
                        .iter()
                        .map(|name| known::plain(name))
                        .collect(),
                    effect: rule.effect,
                })
                .collect(),
        }
    }

    /// The position and rule that apply to the executable `name` (lowercase, without extension).
    pub(in crate::collect) fn find(&self, name: &str) -> Option<(usize, &Rule)> {
        self.rules
            .iter()
            .enumerate()
            .find(|(_, rule)| rule.executables.iter().any(|executable| executable == name))
    }

    /// The rule at `position`, as [`find`](Rules::find) returned it.
    pub(in crate::collect) fn get(&self, position: usize) -> Option<&Rule> {
        self.rules.get(position)
    }
}
