//! Command-line interface parsed with `clap`, plus the exit helpers shared by
//! every command: exit 1 for store failures and exit 2 for usage errors.

use std::path::PathBuf;
use std::process::exit;

use clap::{Parser, Subcommand, ValueEnum};

use crate::store::StoreError;

const ENV_HELP: &str = "\
Environment:
  ZHIS_FILE        History file (default: ~/.local/share/zhis/history.jsonl)
  ZHIS_LIST_LIMIT  Max rows loaded by the zsh picker (unset means unlimited)
  XDG_STATE_HOME   Parent dir for zhis/preview-hidden (default: ~/.local/state)";

#[derive(Debug, Parser)]
#[command(
    name = "zhis",
    version,
    about = "Shell history for zsh, with each command's directory, exit status, and duration",
    after_help = ENV_HELP
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Shell {
    Zsh,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Print the shell integration script; use as `eval "$(zhis init)"`
    Init {
        /// Target shell
        #[arg(value_enum, default_value_t = Shell::Zsh)]
        shell: Shell,
        /// Keep default up/down arrow bindings instead of opening the picker
        #[arg(long)]
        no_arrow_binds: bool,
    },
    /// Print entries newest first, with running commands on top
    List {
        /// Restrict results to commands run in this exact directory
        #[arg(short, long, allow_hyphen_values = true)]
        dir: Option<String>,
        /// Max rows to return (`0` means unlimited)
        #[arg(short = 'n', long)]
        limit: Option<usize>,
        /// Collapse consecutive runs of identical commands to their newest entry
        #[arg(short, long)]
        uniq: bool,
    },
    /// Import a zsh `EXTENDED_HISTORY` file
    Import {
        /// Path to the zsh history file
        file: PathBuf,
    },
    /// Import newline-delimited JSON entries (reads stdin if FILE is omitted)
    ImportJsonl {
        /// Path to the JSONL file
        file: Option<PathBuf>,
    },
    /// [hook] Mark a command as started; reads command from stdin
    Begin {
        /// Calling shell's process id (`$$`)
        #[arg(long, value_parser = parse_positive_pid)]
        pid: i32,
        /// Working directory when the command started
        #[arg(short, long, allow_hyphen_values = true, default_value = "")]
        dir: String,
        /// Unix start timestamp in seconds (defaults to now)
        #[arg(long)]
        ts: Option<i64>,
    },
    /// [hook] Append a finished entry; reads command from stdin
    Add {
        /// Working directory when the command started
        #[arg(short, long, allow_hyphen_values = true, default_value = "")]
        dir: String,
        /// Command exit status (negative or omitted means unknown)
        #[arg(long, allow_hyphen_values = true)]
        exit: Option<i64>,
        /// Command duration in milliseconds
        #[arg(long, allow_hyphen_values = true)]
        ms: Option<i64>,
        /// Unix start timestamp in seconds (`0` or omitted defaults to now)
        #[arg(long, allow_hyphen_values = true)]
        ts: Option<i64>,
        /// Calling shell's process id (`$$`), cleared from `inflight/`
        #[arg(long, allow_hyphen_values = true)]
        pid: Option<i64>,
    },
    /// [picker] Print the full command for an entry
    Get {
        /// Entry ID emitted by `zhis list`
        #[arg(long, allow_hyphen_values = true)]
        id: String,
    },
    /// [picker] Print lines the preview needs; exit 1 means show no preview
    Fit {
        /// Entry ID emitted by `zhis list`
        #[arg(long, allow_hyphen_values = true)]
        id: String,
        /// Terminal width in columns (empty or small values fall back to 80)
        #[arg(long)]
        cols: Option<String>,
        /// Folded row count field (e.g. `×2` or `2`)
        #[arg(long)]
        count: Option<String>,
    },
    /// [picker] Delete an entry, or every entry with the same command
    Delete {
        /// Entry ID emitted by `zhis list`
        #[arg(long, allow_hyphen_values = true)]
        id: String,
        /// Delete every stored entry whose command matches
        #[arg(long)]
        all: bool,
    },
}

fn parse_positive_pid(s: &str) -> Result<i32, String> {
    let pid = s
        .parse::<i32>()
        .map_err(|_| format!("invalid process id \"{s}\""))?;
    if pid <= 0 {
        return Err(format!("process id must be positive, got {pid}"));
    }
    Ok(pid)
}

pub fn die_err(e: &StoreError) -> ! {
    eprintln!("zhis: {e}");
    exit(1);
}

pub fn die_usage(msg: &str) -> ! {
    eprintln!("zhis: {msg}");
    exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_flags_and_defaults() {
        let cli = Cli::try_parse_from(["zhis", "list", "-d", "/tmp", "-n", "25", "-u"]).unwrap();
        match cli.command {
            Commands::List { dir, limit, uniq } => {
                assert_eq!(dir.as_deref(), Some("/tmp"));
                assert_eq!(limit, Some(25));
                assert!(uniq);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["zhis", "init"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Init {
                shell: Shell::Zsh,
                no_arrow_binds: false
            }
        ));

        let cli = Cli::try_parse_from(["zhis", "init", "zsh", "--no-arrow-binds"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Init {
                shell: Shell::Zsh,
                no_arrow_binds: true
            }
        ));
    }

    #[test]
    fn rejects_missing_id_and_extra_positionals() {
        assert!(Cli::try_parse_from(["zhis", "get"]).is_err());
        assert!(Cli::try_parse_from(["zhis", "fit"]).is_err());
        assert!(Cli::try_parse_from(["zhis", "delete"]).is_err());
        assert!(Cli::try_parse_from(["zhis", "list", "extra"]).is_err());
        assert!(Cli::try_parse_from(["zhis", "begin", "--pid", "0"]).is_err());
    }

    #[test]
    fn allows_double_dash_and_negative_exit_status() {
        let cli = Cli::try_parse_from(["zhis", "import", "--", "-hist"]).unwrap();
        match cli.command {
            Commands::Import { file } => assert_eq!(file, PathBuf::from("-hist")),
            other => panic!("unexpected command: {other:?}"),
        }

        let cli = Cli::try_parse_from(["zhis", "add", "--dir", "/tmp", "--exit", "-1"]).unwrap();
        match cli.command {
            Commands::Add { exit, .. } => assert_eq!(exit, Some(-1)),
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
