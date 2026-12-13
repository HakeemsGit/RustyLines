//! RustyLines counts the lines of code in a folder, by language and by
//! contributor, and shows them in an interactive terminal view.

mod git;
mod languages;
mod scan;
mod themes;
mod tui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

use crate::themes::Theme;

/// Count the lines of code in a folder, by language and by contributor.
///
/// Files your .gitignore lists, and hidden files, are skipped. Contributors
/// come from git blame, so they appear only inside a git repository.
#[derive(Debug, Parser)]
#[command(version)]
struct Cli {
    /// The folder to count.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// The color theme.
    #[arg(long, value_enum, default_value_t = Theme::Zinc)]
    theme: Theme,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let stats = match scan::scan(&cli.path) {
        Ok(stats) => stats,
        Err(err) => {
            eprintln!("rustylines: {err}");
            return ExitCode::FAILURE;
        }
    };

    match tui::run(stats, cli.theme) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rustylines: {err}");
            ExitCode::FAILURE
        }
    }
}
