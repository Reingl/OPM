use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::fs;

#[derive(Parser)]
#[command(name = "opm", version, about = "Universal Package Manager")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Display host platform information
    Target,

    /// Validate a package manifest
    Validate { manifest: String },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Target => {
            println!("Operating system: {}", opm_core::host_os());
            println!("Architecture: {}", opm_core::host_architecture());
        }

        Commands::Validate { manifest } => {
            let content =
                fs::read_to_string(&manifest).with_context(|| format!("Cannot read {manifest}"))?;

            let package = opm_core::parse_manifest(&content).context("Invalid manifest syntax")?;

            package.validate().map_err(anyhow::Error::msg)?;

            println!("Package manifest is valid.");
            println!("Name: {}", package.package.name);
            println!("Version: {}", package.package.version);

            if let Some(ref description) = package.package.description {
                println!("Description: {description}");
            }

            println!("Compatible with host: {}", package.supports_host());

            println!("Dependencies: {}", package.dependencies.len());
        }
    }

    Ok(())
}
