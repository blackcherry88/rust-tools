use anyhow::Result;
use clap::Parser;

/// Example tool: prints a greeting.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Who to greet.
    #[arg(default_value = "world")]
    name: String,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    println!("{}", common::greet(&cli.name)?);
    Ok(())
}
