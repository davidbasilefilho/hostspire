//! The command line: every command and option, as the help shows them.

use clap::builder::{NonEmptyStringValueParser, RangedU64ValueParser};
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};

/// A count of things to show: showing none would look as if there were none.
fn at_least_one() -> RangedU64ValueParser<usize> {
    RangedU64ValueParser::new().range(1..)
}

/// When the output uses colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorChoice {
    /// On a terminal that shows colour, unless `NO_COLOR` is set.
    Auto,
    /// Always.
    Always,
    /// Never.
    Never,
}

/// The format of `export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormat {
    /// One JSON array with one item on each line.
    Json,
    /// One table of rows with fixed column names.
    Csv,
}

/// hostspire: what is in your computers, how they perform while you work and play, and whether
/// they are stable.
#[derive(Debug, Parser)]
#[command(name = "hostspire", version, disable_help_subcommand = true)]
pub struct Cli {
    /// Say more on standard error; repeat for more detail.
    #[arg(short, long, action = ArgAction::Count, global = true)]
    pub verbose: u8,
    /// Print the result as one JSON object with the same fields for every command.
    #[arg(long, global = true)]
    pub json: bool,
    /// When to use colour. NO_COLOR removes it and FORCE_COLOR forces it.
    #[arg(long, value_enum, default_value_t = ColorChoice::Auto, global = true)]
    pub color: ColorChoice,
    /// Use only ASCII characters, whatever the locale says.
    #[arg(long, global = true)]
    pub ascii: bool,
    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// What hostspire can do.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Choose what is recorded, whether it updates itself and whether the machines share it, in a few questions
    Setup(SetupWizardArgs),
    /// Record in this terminal until you press Ctrl+C, without installing the service
    Run,
    /// Show whether the service runs, what each of its jobs does and what needs your attention
    Status,
    /// Show what the machine is made of
    Inventory(InventoryArgs),
    /// Print live readings of this machine, one line each time
    Watch(WatchArgs),
    /// List sessions of games, builds and applications, or follow one program through its history
    Sessions(SessionsArgs),
    /// List crashes, hangs, hardware errors, changes and markers
    Events(EventsArgs),
    /// Compare two periods, or follow one program across its sessions
    Report(ReportArgs),
    /// Add a marker to the timeline, such as a change of BIOS setting
    Mark(MarkArgs),
    /// Check which sources work on this machine and why the others do not
    Doctor,
    /// Write everything that is stored, as JSON or CSV
    Export(ExportArgs),
    /// Share the data with your other machines through a Git repository you own
    Sync(SyncArgs),
    /// Install and control the background service
    Service(ServiceArgs),
    /// Show where the configuration is and what it says
    Config(ConfigArgs),
}

/// When hostspire records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RecordChoice {
    /// From every login, with the service that `service install` registers.
    Always,
    /// Only while `hostspire run` is open; no service is installed.
    OnRequest,
}

/// Options of `setup`. Every answer has a flag, so that the same setup runs without a person.
#[derive(Debug, Args)]
pub struct SetupWizardArgs {
    /// When to record: always, from every login (recommended), or only when you run `hostspire run`
    #[arg(long, value_enum, value_name = "WHEN")]
    pub record: Option<RecordChoice>,
    /// Install new stable versions automatically
    #[arg(long, conflicts_with = "no_auto_update")]
    pub auto_update: bool,
    /// Only report new versions in `hostspire status`
    #[arg(long)]
    pub no_auto_update: bool,
    /// Share with your other machines through the repository at this address
    #[arg(
        long,
        value_name = "ADDRESS",
        value_parser = NonEmptyStringValueParser::new(),
        conflicts_with_all = ["create", "no_sync"]
    )]
    pub remote: Option<String>,
    /// Share through a new private repository, made with the GitHub CLI
    #[arg(long, value_name = "NAME", conflicts_with = "no_sync")]
    pub create: Option<String>,
    /// Keep the data on this machine only
    #[arg(long)]
    pub no_sync: bool,
    /// Let readings of single programs outside sessions leave this machine
    #[arg(long, conflicts_with = "no_share_programs")]
    pub share_programs: bool,
    /// Keep readings of single programs on this machine
    #[arg(long)]
    pub no_share_programs: bool,
    /// Let the project names of builds leave this machine
    #[arg(long, conflicts_with = "no_share_projects")]
    pub share_projects: bool,
    /// Keep the project names of builds on this machine
    #[arg(long)]
    pub no_share_projects: bool,
    /// Take the present settings, or the defaults, for every answer that no flag gives, and do not ask for the confirmation
    #[arg(short, long)]
    pub yes: bool,
}

/// A span of time. Dates and times without an offset are in the time zone of this computer.
#[derive(Debug, Clone, Args)]
pub struct PeriodArgs {
    /// Start of the period: a date such as 2026-03-01, a date and time such as 2026-03-01T20:00,
    /// or how long ago, such as 90m, 12h, 7d or 2w
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// End of the period, in the same forms; the default is now
    #[arg(long, value_name = "WHEN")]
    pub until: Option<String>,
}

/// Options of `inventory`.
#[derive(Debug, Args)]
pub struct InventoryArgs {
    /// List every installed program instead of counting them
    #[arg(long)]
    pub software: bool,
}

/// Options of `watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Seconds between two lines; the default is the sampling interval of the configuration
    #[arg(long, value_name = "SECONDS")]
    pub interval: Option<u32>,
    /// Stop after this many lines
    #[arg(long, value_name = "N")]
    pub count: Option<u32>,
}

/// Options of `sessions`.
#[derive(Debug, Args)]
pub struct SessionsArgs {
    /// Follow one program through its whole history, by name or by key
    #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    pub app: Option<String>,
    /// Read the data of another machine, as listed by `sync machines` and fetched by `sync pull`; without an id, a terminal asks which
    #[arg(long, value_name = "ID", num_args = 0..=1)]
    pub machine: Option<Option<String>>,
    /// The period; the default is the last 7 days, or the whole history with --app
    #[command(flatten)]
    pub period: PeriodArgs,
    /// The metric whose mean is shown for each session, such as app.fps
    #[arg(long, value_name = "METRIC")]
    pub metric: Option<String>,
    /// Show at most this many sessions, the newest; the default is 20, and all of them with --json
    #[arg(long, value_name = "N", value_parser = at_least_one())]
    pub limit: Option<usize>,
}

/// Options of `events`.
#[derive(Debug, Args)]
pub struct EventsArgs {
    /// Read the data of another machine, as listed by `sync machines` and fetched by `sync pull`; without an id, a terminal asks which
    #[arg(long, value_name = "ID", num_args = 0..=1)]
    pub machine: Option<Option<String>>,
    /// The period; the default is the last 7 days
    #[command(flatten)]
    pub period: PeriodArgs,
    /// Show at most this many events, the newest; the default is 50, and all of them with --json
    #[arg(long, value_name = "N", value_parser = at_least_one())]
    pub limit: Option<usize>,
}

/// Options of `report`.
#[derive(Debug, Args)]
pub struct ReportArgs {
    /// Follow one program through its whole history, by name or by key
    #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    pub app: Option<String>,
    /// Read the data of another machine, as listed by `sync machines` and fetched by `sync pull`; without an id, a terminal asks which
    #[arg(long, value_name = "ID", num_args = 0..=1)]
    pub machine: Option<Option<String>>,
    /// The first period as START..END, in the forms of --since; the default is the week before the last
    #[arg(
        long,
        value_name = "START..END",
        requires = "second",
        conflicts_with = "around"
    )]
    pub first: Option<String>,
    /// The second period as START..END; the default is the last 7 days
    #[arg(
        long,
        value_name = "START..END",
        requires = "first",
        conflicts_with = "around"
    )]
    pub second: Option<String>,
    /// Compare the period before this moment with the period after it, such as when you changed a setting
    #[arg(long, value_name = "WHEN")]
    pub around: Option<String>,
    /// How long each period is with --around, such as 3d or 12h; the default is 7d
    #[arg(long, value_name = "DURATION", requires = "around")]
    pub window: Option<String>,
}

/// Options of `mark`.
#[derive(Debug, Args)]
pub struct MarkArgs {
    /// What changed, such as "Curve Optimizer -5"
    #[arg(value_name = "TEXT")]
    pub text: Option<String>,
}

/// Options of `export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// The format of the output; --json is the same as --format json
    #[arg(long, value_enum, default_value_t = ExportFormat::Json)]
    pub format: ExportFormat,
    /// The period; the default is everything that is stored
    #[command(flatten)]
    pub period: PeriodArgs,
    /// Only the sessions of one program, and the events that ended them, by name or by key
    #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    pub app: Option<String>,
    /// Only one metric, such as cpu.temp: its readings and minutes, and the statistics and series of sessions
    #[arg(long, value_name = "METRIC")]
    pub metric: Option<String>,
}

/// The commands of `sync`.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// What to do.
    #[command(subcommand)]
    pub command: SyncCommand,
}

/// What `sync` can do.
#[derive(Debug, Subcommand)]
pub enum SyncCommand {
    /// Prepare the data repository and remember its address
    Setup(SetupArgs),
    /// Print exactly what the next synchronisation would publish; nothing is sent or changed
    Preview(PreviewArgs),
    /// Publish what waits, now
    Now,
    /// Show whether synchronisation is set up and what waits to be published
    Status,
    /// List the machines of the repository
    Machines,
    /// Fetch the current files of other machines, only when you ask
    Pull(PullArgs),
}

/// Options of `sync setup`.
#[derive(Debug, Args)]
pub struct SetupArgs {
    /// The address of an empty repository, or of one that hostspire already uses
    #[arg(value_name = "ADDRESS")]
    pub remote: Option<String>,
    /// Make a new private repository on GitHub with the GitHub CLI and use it; never a public one
    #[arg(long, value_name = "NAME", conflicts_with = "remote")]
    pub create: Option<String>,
}

/// Options of `sync preview`.
#[derive(Debug, Args)]
pub struct PreviewArgs {
    /// Only the path and size of each file, not its text
    #[arg(long)]
    pub list: bool,
}

/// Options of `sync pull`.
#[derive(Debug, Args)]
pub struct PullArgs {
    /// The machine to fetch, by the id that `sync machines` lists
    #[arg(value_name = "MACHINE", conflicts_with = "all")]
    pub machine: Option<String>,
    /// Fetch every other machine of the repository
    #[arg(long)]
    pub all: bool,
}

/// The commands of `service`.
#[derive(Debug, Args)]
pub struct ServiceArgs {
    /// What to do.
    #[command(subcommand)]
    pub command: ServiceCommand,
}

/// What `service` can do.
#[derive(Debug, Subcommand)]
pub enum ServiceCommand {
    /// Register the service for your user and start it
    Install(InstallArgs),
    /// Stop the service and remove its registration; the data stays
    Uninstall(UninstallArgs),
    /// Start the service
    Start,
    /// Stop the service and keep it stopped
    Stop,
    /// Stop the service and start it again
    Restart,
    /// Show whether the service is registered and running
    Status,
}

/// Options of `service uninstall`.
#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// Do not ask for a confirmation
    #[arg(short, long)]
    pub yes: bool,
}

/// Options of `service install`.
#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Let the service look for new stable versions every day and install them while no game or build runs
    #[arg(long)]
    pub auto_update: bool,
}

/// The commands of `config`.
#[derive(Debug, Args)]
pub struct ConfigArgs {
    /// What to do.
    #[command(subcommand)]
    pub command: ConfigCommand,
}

/// What `config` can do.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print where the configuration file is
    Path,
    /// Print the configuration in force, with every key and its documentation
    Show(ShowArgs),
}

/// Options of `config show`.
#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Print the address of the data repository too, which is hidden otherwise
    #[arg(long)]
    pub show_address: bool,
}
