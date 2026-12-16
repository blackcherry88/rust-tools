use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use chrono_tz::Tz;
use clap::{Parser, Subcommand};
use photo_org::capture_date::DEFAULT_TIME_ZONE;
use photo_org::organize::{self, organize};
use photo_org::reindex::{self, reindex};

/// Organize photos and videos into yyyy/mm folders, skipping duplicates by content.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Copy photos and videos from SOURCE (recursively) into DEST/yyyy/mm/.
    ///
    /// Files whose content already exists in their date folder are skipped.
    /// Existing media files in DEST are preserved.
    Organize {
        source: PathBuf,
        dest: PathBuf,
        /// Show what would be copied without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Save changed indexes every N successful copies and at the end.
        #[arg(long, value_name = "N", default_value_t = organize::DEFAULT_SAVE_EVERY)]
        save_every: NonZeroUsize,
        /// Time zone (IANA name) that decides each file's yyyy/mm folder.
        ///
        /// Use the same zone every time you add to a library, wherever you run
        /// the tool, so files from the same moment always land in the same folder.
        #[arg(long, value_name = "ZONE", default_value_t = DEFAULT_TIME_ZONE, value_parser = parse_time_zone)]
        timezone: Tz,
    },
    /// Create or update .sha256.json in DIR and every visible folder below it.
    Index {
        dir: PathBuf,
        /// Rehash every file, even when its size and modification time match.
        #[arg(long)]
        rebuild: bool,
        /// Scan and hash files without writing any indexes.
        #[arg(long)]
        dry_run: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Organize {
            source,
            dest,
            dry_run,
            save_every,
            timezone,
        } => run_organize(
            &source,
            &dest,
            organize::Options {
                dry_run,
                save_every,
                time_zone: timezone,
            },
        ),
        Command::Index {
            dir,
            rebuild,
            dry_run,
        } => run_index(&dir, rebuild, dry_run),
    }
}

fn run_organize(source: &Path, dest: &Path, options: organize::Options) -> Result<()> {
    let copied_verb = if options.dry_run {
        "would copy"
    } else {
        "copied"
    };

    let summary = organize(source, dest, options, |event| match event {
        organize::Event::Indexed { dir, stats } => {
            let (hashed, dropped) = (stats.hashed, stats.dropped);
            let verb = if options.dry_run {
                "would index"
            } else {
                "indexed"
            };
            println!(
                "{verb:<10} {} ({hashed} hashed, {dropped} dropped)",
                relative(&dir, dest)
            );
        }
        organize::Event::Copied {
            from,
            to,
            date_source,
        } => {
            let (from, to) = (relative(&from, source), relative(&to, dest));
            println!("{copied_verb:<10} {from} -> {to} (date from {date_source})");
        }
        organize::Event::Duplicate { from, existing } => {
            println!(
                "duplicate  {} (same as {})",
                relative(&from, source),
                relative(&existing, dest)
            );
        }
        organize::Event::Failed { path, error } => {
            eprintln!("error      {}: {error:#}", path.display());
        }
    })?;

    println!(
        "\n{} {copied_verb}, {} duplicates skipped, {} failed (dates in {})",
        summary.copied, summary.duplicates, summary.failed, options.time_zone
    );
    fail_if_any(summary.failed)
}

fn run_index(root: &Path, rebuild: bool, dry_run: bool) -> Result<()> {
    let mode = if rebuild {
        reindex::Mode::Rebuild
    } else {
        reindex::Mode::Update
    };

    let run = if dry_run { reindex::preview } else { reindex };
    let verb = if dry_run { "preview" } else { "indexed" };
    let summary = run(root, mode, |event| match event {
        reindex::Event::Indexed { dir, files, stats } => {
            let (hashed, dropped) = (stats.hashed, stats.dropped);
            println!(
                "{verb}  {} ({files} total, {hashed} hashed, {dropped} dropped)",
                relative(&dir, root)
            );
        }
        reindex::Event::Failed { path, error } => {
            eprintln!("error    {}: {error:#}", path.display());
        }
    })?;

    let noun = if summary.folders == 1 {
        "folder"
    } else {
        "folders"
    };
    println!(
        "\n{} {noun} checked, {} failed",
        summary.folders, summary.failed
    );
    fail_if_any(summary.failed)
}

/// Parses an IANA time zone name such as `America/Los_Angeles`.
fn parse_time_zone(name: &str) -> Result<Tz, String> {
    name.parse().map_err(|_| {
        format!("unknown time zone {name:?}; use an IANA name such as America/Los_Angeles")
    })
}

/// Shows `path` relative to `root` to keep output short, or in full if it is elsewhere.
fn relative(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rest) if rest.as_os_str().is_empty() => ".".to_owned(),
        Ok(rest) => rest.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

fn fail_if_any(failed: usize) -> Result<()> {
    if failed > 0 {
        bail!("{failed} item(s) could not be processed; see errors above");
    }
    Ok(())
}
