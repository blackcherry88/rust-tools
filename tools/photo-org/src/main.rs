use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use chrono_tz::Tz;
use clap::{Parser, Subcommand};
use photo_org::capture_date::DEFAULT_TIME_ZONE;
use photo_org::media::{MediaExtension, MediaSelection};
use photo_org::organize::{self, DuplicateScope, organize};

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
    /// Files whose content already exists anywhere in DEST are skipped.
    /// Existing media files in DEST are preserved.
    Organize {
        source: PathBuf,
        dest: PathBuf,
        /// Show what would be copied without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Time zone (IANA name) that decides each file's yyyy/mm folder.
        ///
        /// Use the same zone every time you add to a library, wherever you run
        /// the tool, so files from the same moment always land in the same folder.
        #[arg(long, value_name = "ZONE", default_value_t = DEFAULT_TIME_ZONE, value_parser = parse_time_zone)]
        timezone: Tz,
        /// Copy only files with these extensions, for example: --only jpg,jpeg,gif
        ///
        /// Matching is exact and case-insensitive, so jpg does not include jpeg.
        /// Duplicates are still checked against every file, whatever its type.
        #[arg(long, value_name = "EXT", value_delimiter = ',')]
        only: Vec<MediaExtension>,
        /// Look for duplicates only in each file's own yyyy/mm folder.
        ///
        /// By default every file anywhere in DEST is compared. With --local,
        /// only the target folders are listed, which is faster on a large
        /// library, but a photo already filed under another month is copied again.
        #[arg(long)]
        local: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Organize {
            source,
            dest,
            dry_run,
            timezone,
            only,
            local,
        } => run_organize(
            &source,
            &dest,
            organize::Options {
                dry_run,
                time_zone: timezone,
                selection: MediaSelection::only(only),
                duplicate_scope: if local {
                    DuplicateScope::DateFolder
                } else {
                    DuplicateScope::Library
                },
            },
        ),
    }
}

fn run_organize(source: &Path, dest: &Path, options: organize::Options) -> Result<()> {
    let time_zone = options.time_zone;
    let copied_verb = if options.dry_run {
        "would copy"
    } else {
        "copied"
    };

    let summary = organize(source, dest, options, |event| match event {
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
        summary.copied, summary.duplicates, summary.failed, time_zone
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
