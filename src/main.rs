use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;

use clap::{Parser, ValueEnum};

use didwhat::report::{self, Options, Report};
use didwhat::{discover, git, render};

/// What did I do? Your commits across every git repository under a folder,
/// grouped by day.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Folders to scan for git repositories
    #[arg(default_value = ".")]
    paths: Vec<PathBuf>,

    /// Start of the period: anything git understands (2026-09-15, yesterday,
    /// "2 weeks ago"). Without a time of day it starts at midnight
    #[arg(short, long, default_value = "7 days ago")]
    since: String,

    /// End of the period, same formats as --since. Without a time of day it
    /// runs to the end of that day
    #[arg(short, long)]
    until: Option<String>,

    /// Who counts as you: a name or email pattern, repeatable. Defaults to
    /// each repository's own user.name and user.email
    #[arg(short, long = "author", value_name = "PATTERN")]
    authors: Vec<String>,

    /// Run `git fetch --all` in every repository first
    #[arg(short, long)]
    fetch: bool,

    /// How many folder levels to search for repositories
    #[arg(long, default_value_t = 3)]
    depth: usize,

    /// What to print: the Markdown report, JSON, or one line per commit
    #[arg(long, value_enum, default_value_t = Format::Markdown)]
    format: Format,

    /// Short for --format=short: one line per commit, `date [repo] subject`,
    /// for a standup or a chat message
    #[arg(long, conflicts_with_all = ["format", "json"])]
    short: bool,

    /// Short for --format=json
    #[arg(long, conflicts_with = "format")]
    json: bool,

    /// Group the commits by day and then by repository, or by repository and
    /// then by day. Markdown and short output; the JSON is per repository
    #[arg(long, value_enum, default_value_t = GroupBy::Day)]
    group_by: GroupBy,

    /// Write the report to this file instead of printing it
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,

    /// Files listed under each commit; 0 leaves them out
    #[arg(long, default_value_t = 8, value_name = "N")]
    max_files: usize,

    /// Also list merges made by other people, and your own merges that only
    /// bring another branch in (`Merge branch 'main' into …`)
    #[arg(long)]
    merges: bool,

    /// Leave out uncommitted and unpushed work
    #[arg(long)]
    no_status: bool,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Markdown,
    Json,
    Short,
}

#[derive(Clone, Copy, ValueEnum)]
enum GroupBy {
    Day,
    Repo,
}

impl From<GroupBy> for render::GroupBy {
    fn from(group_by: GroupBy) -> Self {
        match group_by {
            GroupBy::Day => render::GroupBy::Day,
            GroupBy::Repo => render::GroupBy::Repo,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let format = if cli.short {
        Format::Short
    } else if cli.json {
        Format::Json
    } else {
        cli.format
    };

    if !git::is_available() {
        eprintln!("didwhat: git was not found on PATH");
        return ExitCode::from(2);
    }

    let mut repos: Vec<(String, PathBuf)> = Vec::new();
    for root in &cli.paths {
        if !root.is_dir() {
            eprintln!("didwhat: {} is not a folder", root.display());
            return ExitCode::from(2);
        }
        for repo in discover::find_repos(root, cli.depth) {
            if !repos.iter().any(|(_, seen)| *seen == repo) {
                repos.push((discover::display_name(root, &repo), repo));
            }
        }
    }
    if repos.is_empty() {
        eprintln!(
            "didwhat: no git repositories found (searched {} levels deep)",
            cli.depth
        );
        return ExitCode::from(1);
    }

    // Checked before whole_day adds a time of day: git parses "monday
    // 00:00:00" as today at midnight, which hides that it ignored "monday".
    let first_repo = &repos[0].1;
    for date in std::iter::once(&cli.since).chain(&cli.until) {
        if let Err(e) = git::check_date(first_repo, date) {
            eprintln!("didwhat: {e}");
            return ExitCode::from(2);
        }
    }

    let options = Options {
        since: git::whole_day(&cli.since, false),
        until: cli.until.as_deref().map(|u| git::whole_day(u, true)),
        authors: cli.authors.clone(),
        fetch: cli.fetch,
        merges: cli.merges,
        // The short format has no status sections, so don't read status.
        status: !cli.no_status && format != Format::Short,
        max_files: cli.max_files,
    };

    eprintln!(
        "didwhat: {} {} {}…",
        if cli.fetch {
            "fetching and reading"
        } else {
            "reading"
        },
        repos.len(),
        if repos.len() == 1 {
            "repository"
        } else {
            "repositories"
        }
    );
    let reports = thread::scope(|scope| {
        let handles: Vec<_> = repos
            .iter()
            .map(|(name, path)| {
                let options = &options;
                scope.spawn(move || report::collect(path, name, options))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a repository scan panicked"))
            .collect()
    });

    let report = Report {
        since: cli.since,
        until: cli.until,
        authors: cli.authors,
        repos: reports,
    };
    let text = match format {
        Format::Markdown => render::markdown(&report, cli.group_by.into()),
        Format::Json => render::json(&report),
        Format::Short => {
            // The other formats carry warnings in the report; here they would
            // be lost, so they go to stderr with the progress line.
            for repo in &report.repos {
                for warning in &repo.warnings {
                    eprintln!("didwhat: {}: {warning}", repo.name);
                }
            }
            let text = render::short(&report, cli.group_by.into());
            if text.is_empty() {
                eprintln!("didwhat: no commits in this period");
            }
            text
        }
    };

    match cli.output {
        Some(path) => {
            if let Err(e) = fs::write(&path, format!("{text}\n")) {
                eprintln!("didwhat: could not write {}: {e}", path.display());
                return ExitCode::from(2);
            }
            eprintln!("didwhat: report written to {}", path.display());
        }
        None if text.is_empty() => {}
        None => println!("{text}"),
    }
    ExitCode::SUCCESS
}
