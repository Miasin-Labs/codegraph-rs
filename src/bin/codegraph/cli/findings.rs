use super::Subcommand;

/// `codegraph findings` — verdicts on rule findings, kept across projects.
#[derive(Subcommand)]
pub(crate) enum FindingsCommands {
    /// Judge a finding `analyze rules` reported, by its id: tp, fp or
    /// wontfix (later sweeps hide fp and wontfix)
    Judge {
        /// The finding's id (or a unique prefix of it)
        #[arg(value_name = "finding-id")]
        id: String,
        /// tp, fp or wontfix
        #[arg(value_name = "verdict")]
        verdict: String,
        /// Why
        #[arg(long, value_name = "text")]
        note: Option<String>,
        /// Who judges (default: $USER)
        #[arg(long, value_name = "name")]
        by: Option<String>,
        /// Project path
        #[arg(short = 'p', long, value_name = "path")]
        path: Option<String>,
    },
    /// The verdicts of every project, newest first
    List {
        /// Only this rule's
        #[arg(long, value_name = "rule-id")]
        rule: Option<String>,
        /// Only tp, fp or wontfix
        #[arg(long, value_name = "verdict")]
        verdict: Option<String>,
    },
    /// Per-rule precision from the verdicts across projects
    Stats,
}
