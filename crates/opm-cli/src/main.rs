mod operations;
mod platform;
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use opm_config::OpmConfig;
use std::fs;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "opm",
    version,
    about = "OPM - Open Package Manager",
    long_about = "A configurable software distribution and package management ecosystem."
)]
struct Cli {
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Display host platform information
    Target,

    /// Validate a package manifest
    Validate { manifest: PathBuf },

    /// Validate an OPM configuration
    ConfigCheck,
}

fn load_config(path: Option<PathBuf>) -> Result<OpmConfig> {
    let Some(path) = path else {
        return Ok(OpmConfig::default());
    };

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Cannot read configuration: {}", path.display()))?;

    OpmConfig::parse(&content)
        .map_err(anyhow::Error::msg)
        .context("Invalid OPM configuration")
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    let config = load_config(cli.config)?;
    let personality = platform::detect_personality(&config);

    match cli.command {
        Some(Commands::Target) => {
            println!("Operating system: {}", opm_core::host_os());
            println!("Architecture: {}", opm_core::host_architecture());
            println!("Personality: {}", personality);
        }

        Some(Commands::Validate { manifest }) => {
            let content = fs::read_to_string(&manifest)
                .with_context(|| format!("Cannot read {}", manifest.display()))?;

            let package = opm_core::parse_manifest(&content).context("Invalid manifest syntax")?;

            package.validate().map_err(anyhow::Error::msg)?;

            println!("Package manifest is valid.");
            println!("Name: {}", package.package.name);
            println!("Version: {}", package.package.version);
            println!("Compatible with host: {}", package.supports_host());
            println!("Dependencies: {}", package.dependencies.len());
        }

        Some(Commands::ConfigCheck) => {
            println!("Configuration is valid.");
            println!("Personality: {}", personality);
            println!("Default interface: {}", config.interface.default_mode);
            println!("Learning mode: {}", config.interface.learning_mode);
            println!("Configured commands: {}", config.commands.len());
            println!("Configured shortcuts: {}", config.shortcuts.len());
        }

        None => {
            println!("OPM - Open Package Manager");
            println!("Version: {}", env!("CARGO_PKG_VERSION"));
            println!("Personality: {}", personality);
            println!("Interface: {}", config.interface.default_mode);
            println!();
            println!("Try 'opm --help' to see available commands.");
        }
    }

    Ok(())
}
