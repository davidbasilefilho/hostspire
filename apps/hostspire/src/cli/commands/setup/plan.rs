//! The decisions of `hostspire setup`, apart from the drawing and from what it changes: which
//! questions are asked and in which order, what each answer defaults to, what the answers add up
//! to and how that is told in the summary.
//!
//! Nothing here touches a terminal, a file or the network. A question that a flag already answered
//! is not asked; `--yes` takes the present setting or the default for every answer that is left;
//! where nothing may be asked and an answer is still missing, the error names every flag that
//! would give it.

use crate::cli::ask::Prompter;
use crate::cli::error::CliError;
use crate::cli::pick;

/// When hostspire records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Record {
    /// From every login: the service is installed.
    Always,
    /// Only when `hostspire run` is open: no service is installed.
    OnRequest,
}

/// Whether the machines share their data, and through what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sharing {
    /// Nothing is shared: the data stays on this machine.
    Off,
    /// The repository that the configuration already names stays.
    Keep,
    /// A new private repository is made with the GitHub CLI, under this name.
    Create(String),
    /// The repository at this address is used.
    Address(String),
}

/// The answers that flags already gave.
#[derive(Debug, Clone, Default)]
pub struct Given {
    /// `--record`.
    pub record: Option<Record>,
    /// `--auto-update` or `--no-auto-update`.
    pub auto_update: Option<bool>,
    /// `--no-sync`, `--create` or `--remote`.
    pub sharing: Option<Sharing>,
    /// `--share-programs` or `--no-share-programs`.
    pub programs: Option<bool>,
    /// `--share-projects` or `--no-share-projects`.
    pub projects: Option<bool>,
    /// `--yes`.
    pub yes: bool,
}

/// What is set now, which a second run offers as the defaults.
#[derive(Debug, Clone, Copy)]
pub struct Present {
    /// The service is registered for this data folder.
    pub registered: bool,
    /// An earlier setup was finished, so a service that is missing is what the person chose.
    pub set_up: bool,
    /// The configuration says `updates = "auto"`.
    pub auto_update: bool,
    /// The configuration names a repository.
    pub remote_set: bool,
    /// Readings of single programs are shared.
    pub programs: bool,
    /// Project names are shared.
    pub projects: bool,
}

/// Everything that the answers decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// When to record.
    pub record: Record,
    /// Whether the service installs new stable versions.
    pub auto_update: bool,
    /// Whether and through what the machines share.
    pub sharing: Sharing,
    /// Whether readings of single programs leave this machine.
    pub programs: bool,
    /// Whether project names leave this machine.
    pub projects: bool,
}

/// The flags that give an answer, for the error that names what is missing.
const RECORD_FLAG: &str = "--record always|on-request";
const UPDATES_FLAG: &str = "--auto-update or --no-auto-update";
const SHARING_FLAG: &str = "--no-sync, --create NAME or --remote ADDRESS";
const PROGRAMS_FLAG: &str = "--share-programs or --no-share-programs";
const PROJECTS_FLAG: &str = "--share-projects or --no-share-projects";

/// The questions of one run, with who answers them.
struct Questions {
    prompter: Option<Box<dyn Prompter>>,
    yes: bool,
    missing: Vec<&'static str>,
}

impl Questions {
    /// A yes or no that a flag, `--yes`, the person or, failing all three, the default answers; in
    /// the last case `flag` is written down as missing.
    fn yes_no(
        &mut self,
        given: Option<bool>,
        flag: &'static str,
        title: &str,
        help: &str,
        default: bool,
    ) -> Result<bool, CliError> {
        if let Some(answer) = given {
            return Ok(answer);
        }
        if self.yes {
            return Ok(default);
        }
        match self.prompter.as_mut() {
            Some(prompter) => Ok(prompter.confirm(title, help, default)?),
            None => {
                self.missing.push(flag);
                Ok(default)
            }
        }
    }

    fn record(&mut self, given: Option<Record>, present: &Present) -> Result<Record, CliError> {
        if let Some(answer) = given {
            return Ok(answer);
        }
        // Without a service after an earlier setup, the person chose to record only on request.
        let default = if present.set_up && !present.registered {
            Record::OnRequest
        } else {
            Record::Always
        };
        if self.yes {
            return Ok(default);
        }
        let Some(prompter) = self.prompter.as_mut() else {
            self.missing.push(RECORD_FLAG);
            return Ok(default);
        };
        let options = [
            "Always, from every login (recommended)".to_owned(),
            "Only when I ask, with `hostspire run`".to_owned(),
        ];
        let at = prompter.select(
            "When should hostspire record?",
            "Recording from every login keeps one history of what you play, build and work on. It runs as a service of your user and needs no administrator rights.",
            &options,
            usize::from(default == Record::OnRequest),
        )?;
        Ok(if at == 0 {
            Record::Always
        } else {
            Record::OnRequest
        })
    }

    fn sharing(&mut self, given: Option<Sharing>, present: &Present) -> Result<Sharing, CliError> {
        if let Some(answer) = given {
            return Ok(answer);
        }
        let default = if present.remote_set {
            Sharing::Keep
        } else {
            Sharing::Off
        };
        if self.yes {
            return Ok(default);
        }
        let Some(prompter) = self.prompter.as_mut() else {
            self.missing.push(SHARING_FLAG);
            return Ok(default);
        };
        let mut kinds = Vec::new();
        let mut options = Vec::new();
        if present.remote_set {
            kinds.push(Sharing::Keep);
            options.push("Yes, with the repository that is set now".to_owned());
        }
        kinds.push(Sharing::Off);
        options.push(if present.remote_set {
            "No, stop sharing; the repository stays as it is".to_owned()
        } else {
            "No, keep the data on this machine".to_owned()
        });
        kinds.push(Sharing::Create(String::new()));
        options.push("Yes, make a private repository with the GitHub CLI".to_owned());
        kinds.push(Sharing::Address(String::new()));
        options.push("Yes, use an address that I have".to_owned());
        // The repository that is set, when there is one, comes first; otherwise "no" does.
        let at = prompter.select(
            "Share the data with your other machines?",
            "They share one private Git repository that you own, and each machine writes only its own branch.",
            &options,
            0,
        )?;
        Ok(match kinds.swap_remove(at) {
            Sharing::Create(_) => Sharing::Create(pick::repository_name(prompter.as_mut())?),
            Sharing::Address(_) => Sharing::Address(pick::repository_address(prompter.as_mut())?),
            other => other,
        })
    }
}

/// Works out the plan: for each answer in order, the flag, then `--yes`, then the person, then
/// the present setting or the default.
///
/// With `prompter` set to `None` an answer that is missing is a usage error that names every flag
/// that would give one; with a person to ask nothing is ever missing.
///
/// # Errors
///
/// [`CliError::Usage`] when answers are missing where nothing may be asked,
/// [`CliError::Cancelled`] when the person cancels a question, and [`CliError::Io`] when the
/// terminal fails.
pub fn decide(
    given: &Given,
    present: &Present,
    prompter: Option<Box<dyn Prompter>>,
) -> Result<Plan, CliError> {
    let mut questions = Questions {
        prompter,
        yes: given.yes,
        missing: Vec::new(),
    };
    let record = questions.record(given.record, present)?;
    let auto_update = questions.yes_no(
        given.auto_update,
        UPDATES_FLAG,
        "Install new versions automatically?",
        "Once a day the service looks for a new stable version and installs it while no game or build runs. If not, `hostspire status` only tells you that one exists.",
        present.auto_update,
    )?;
    let sharing = questions.sharing(given.sharing.clone(), present)?;
    // Only a repository can receive them, so nothing is asked about what leaves without one.
    let shared = sharing != Sharing::Off;
    let programs = if shared {
        questions.yes_no(
            given.programs,
            PROGRAMS_FLAG,
            "May readings of single programs leave this machine?",
            "Besides sessions, the readings of each program outside them. The files are plain JSON in your repository. Sessions, events and the average, peak and low of each minute are shared either way.",
            present.programs,
        )?
    } else {
        given.programs.unwrap_or(present.programs)
    };
    let projects = if shared {
        questions.yes_no(
            given.projects,
            PROJECTS_FLAG,
            "May the names of your projects leave this machine?",
            "The names of the projects that you build, taken from their folders.",
            present.projects,
        )?
    } else {
        given.projects.unwrap_or(present.projects)
    };
    if !questions.missing.is_empty() {
        return Err(CliError::usage(
            format!(
                "setup needs an answer where nothing can be asked; give {}",
                questions.missing.join(", ")
            ),
            "or add --yes to take the present settings and the defaults for what is left",
        ));
    }
    Ok(Plan {
        record,
        auto_update,
        sharing,
        programs,
        projects,
    })
}

impl Plan {
    /// What will change, one line for each answer. A repository address is never repeated, because
    /// an address can hold a credential.
    #[must_use]
    pub fn summary(&self, present: &Present) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(match (self.record, present.registered) {
            (Record::Always, false) => {
                "Recording: always. The service is installed and starts at every login.".to_owned()
            }
            (Record::Always, true) => {
                "Recording: always. The service that is installed is updated and restarted."
                    .to_owned()
            }
            (Record::OnRequest, false) => {
                "Recording: only when you run `hostspire run`. No service is installed.".to_owned()
            }
            (Record::OnRequest, true) => {
                "Recording: only when you run `hostspire run`. The service that is installed is stopped and removed; the data stays."
                    .to_owned()
            }
        });
        lines.push(if self.auto_update {
            "Updates: new stable versions are installed automatically.".to_owned()
        } else {
            "Updates: new versions are not installed automatically.".to_owned()
        });
        lines.push(match &self.sharing {
            Sharing::Off if present.remote_set => {
                "Sharing: stops. The repository stays as it is and nothing more is published."
                    .to_owned()
            }
            Sharing::Off => "Sharing: none. The data stays on this machine.".to_owned(),
            Sharing::Keep => "Sharing: through the repository that is set now.".to_owned(),
            Sharing::Create(name) => {
                format!("Sharing: a private repository called {name} is made with the GitHub CLI.")
            }
            Sharing::Address(_) => {
                "Sharing: through the repository that you named. It must be empty or already used by hostspire."
                    .to_owned()
            }
        });
        if self.sharing != Sharing::Off {
            lines.push(format!(
                "Readings of single programs: {}.",
                if self.programs {
                    "shared"
                } else {
                    "stay on this machine"
                }
            ));
            lines.push(format!(
                "Project names: {}.",
                if self.projects {
                    "shared"
                } else {
                    "stay on this machine"
                }
            ));
        }
        lines.push(
            "The configuration file is written with every key and its documentation.".to_owned(),
        );
        lines
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::cli::ask::{Asked, Check};

    /// What the person does at one question.
    enum Reply {
        /// Presses Enter: the default is taken.
        Enter,
        Cancel,
        Yes(bool),
        Pick(usize),
        Text(&'static str),
    }

    /// A person that follows a script, and a record of what they were asked.
    struct Script {
        replies: VecDeque<Reply>,
        asked: Log,
    }

    impl Script {
        fn next(&mut self, title: &str) -> Result<Reply, Asked> {
            self.asked.borrow_mut().push(title.to_owned());
            match self.replies.pop_front() {
                Some(Reply::Cancel) | None => Err(Asked::Cancelled),
                Some(reply) => Ok(reply),
            }
        }
    }

    impl Prompter for Script {
        fn confirm(&mut self, title: &str, _: &str, default: bool) -> Result<bool, Asked> {
            Ok(match self.next(title)? {
                Reply::Yes(answer) => answer,
                _ => default,
            })
        }

        fn select(
            &mut self,
            title: &str,
            _: &str,
            _: &[String],
            default: usize,
        ) -> Result<usize, Asked> {
            Ok(match self.next(title)? {
                Reply::Pick(at) => at,
                _ => default,
            })
        }

        fn text(&mut self, title: &str, _: &str, _: Check) -> Result<String, Asked> {
            Ok(match self.next(title)? {
                Reply::Text(text) => text.to_owned(),
                _ => String::new(),
            })
        }
    }

    type Log = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

    fn person(replies: Vec<Reply>) -> (Option<Box<dyn Prompter>>, Log) {
        let asked = Log::default();
        let script = Script {
            replies: replies.into(),
            asked: asked.clone(),
        };
        (Some(Box::new(script)), asked)
    }

    fn nothing_set() -> Present {
        Present {
            registered: false,
            set_up: false,
            auto_update: false,
            remote_set: false,
            programs: false,
            projects: false,
        }
    }

    // Mistake caught: the questions asked in another order than the setup promises, or the question
    // about what leaves the machine asked when nothing is shared, which would make a person
    // answer about a repository they just declined.
    #[test]
    fn the_questions_come_in_order_and_what_may_leave_is_asked_only_with_sharing() {
        let (prompter, asked) = person(vec![Reply::Enter, Reply::Enter, Reply::Enter]);
        decide(&Given::default(), &nothing_set(), prompter).unwrap();
        assert_eq!(
            asked.borrow().len(),
            3,
            "record, updates and sharing only: {:?}",
            asked.borrow()
        );

        let (prompter, asked) = person(vec![
            Reply::Enter,
            Reply::Enter,
            Reply::Pick(1),
            Reply::Text("me/data"),
            Reply::Yes(true),
            Reply::Enter,
        ]);
        let plan = decide(&Given::default(), &nothing_set(), prompter).unwrap();
        let asked = asked.borrow();
        assert_eq!(plan.sharing, Sharing::Create("me/data".to_owned()));
        assert!(plan.programs && !plan.projects);
        let position = |word: &str| asked.iter().position(|title| title.contains(word)).unwrap();
        assert!(position("record") < position("automatically"));
        assert!(position("automatically") < position("Share the data"));
        assert!(position("Share the data") < position("single programs"));
        assert!(position("single programs") < position("projects"));
    }

    // Mistake caught: a service installed and started at every login for a person who chose to
    // record only on request, because they ran the setup again with Enter or `--yes`.
    #[test]
    fn a_person_who_records_on_request_gets_no_service_from_a_second_run() {
        let before = Present {
            set_up: true,
            ..nothing_set()
        };
        let (prompter, _) = person(vec![Reply::Enter, Reply::Enter, Reply::Enter]);
        let entered = decide(&Given::default(), &before, prompter).unwrap();
        assert_eq!(entered.record, Record::OnRequest);

        let yes = Given {
            yes: true,
            ..Given::default()
        };
        let again = decide(&yes, &before, None).unwrap();
        assert_eq!(again.record, Record::OnRequest);
        let first = decide(&yes, &nothing_set(), None).unwrap();
        assert_eq!(first.record, Record::Always);
    }

    // Mistake caught: a second run that starts from the factory defaults and turns off what the
    // person had chosen, such as automatic updates or a repository, when they only press Enter.
    #[test]
    fn a_second_run_offers_the_present_settings_as_the_defaults() {
        let present = Present {
            registered: true,
            set_up: true,
            auto_update: true,
            remote_set: true,
            programs: true,
            projects: false,
        };
        let (prompter, _) = person(vec![
            Reply::Enter,
            Reply::Enter,
            Reply::Enter,
            Reply::Enter,
            Reply::Enter,
        ]);

        let plan = decide(&Given::default(), &present, prompter).unwrap();

        assert_eq!(
            plan,
            Plan {
                record: Record::Always,
                auto_update: true,
                sharing: Sharing::Keep,
                programs: true,
                projects: false,
            }
        );
    }

    // Mistake caught: a flag that is asked about again anyway, or `--yes` asking, or a flag losing
    // against the present setting, so that the same setup does not run without a person.
    #[test]
    fn flags_answer_first_and_yes_takes_the_defaults_for_the_rest_without_asking() {
        let given = Given {
            record: Some(Record::OnRequest),
            auto_update: Some(true),
            yes: true,
            ..Given::default()
        };

        let plan = decide(&given, &nothing_set(), None).unwrap();

        assert_eq!(plan.record, Record::OnRequest);
        assert!(plan.auto_update);
        assert_eq!(plan.sharing, Sharing::Off);
    }

    // Mistake caught: a setup without a person that guesses what the missing answers are, or names
    // only the first flag it lacks, so that a script is fixed one run at a time; or one that asks.
    #[test]
    fn without_a_person_every_missing_answer_is_named_in_one_usage_error() {
        let given = Given {
            record: Some(Record::Always),
            ..Given::default()
        };

        let error = decide(&given, &nothing_set(), None).unwrap_err();

        let CliError::Usage(text) = error else {
            panic!("a usage error was expected");
        };
        assert!(text.contains("--auto-update"), "{text}");
        assert!(text.contains("--no-sync"), "{text}");
        assert!(!text.contains("--record"), "that one was given: {text}");
        assert!(text.contains("--yes"), "{text}");
    }

    // Mistake caught: a cancelled question being taken as an answer, which would let the setup go
    // on to change things after the person said stop.
    #[test]
    fn cancelling_a_question_ends_the_decision_with_nothing_decided() {
        let (prompter, _) = person(vec![Reply::Enter, Reply::Cancel]);

        let outcome = decide(&Given::default(), &nothing_set(), prompter);

        assert!(matches!(outcome, Err(CliError::Cancelled)));
    }

    // Mistake caught: stopping to share being applied without a word, so that a person who answers
    // No at the question about sharing does not learn that their machines stop publishing.
    #[test]
    fn the_summary_says_when_sharing_stops_and_never_repeats_an_address() {
        let present = Present {
            remote_set: true,
            ..nothing_set()
        };
        let stop = Plan {
            record: Record::OnRequest,
            auto_update: false,
            sharing: Sharing::Off,
            programs: false,
            projects: false,
        };
        let named = Plan {
            sharing: Sharing::Address("https://example.com/secret-token/data.git".to_owned()),
            ..stop.clone()
        };

        let stopping = stop.summary(&present).join("\n");
        let naming = named.summary(&nothing_set()).join("\n");

        assert!(stopping.contains("Sharing: stops"), "{stopping}");
        assert!(!naming.contains("secret-token"), "{naming}");
    }
}
