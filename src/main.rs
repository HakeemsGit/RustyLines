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
/// Inside a git repository, git decides which files count, and each line is
/// credited to whoever last changed it (git blame). Outside one, hidden files
/// and files a .gitignore lists are skipped, and there are no contributors.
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
