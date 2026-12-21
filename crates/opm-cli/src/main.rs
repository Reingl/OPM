mod operations;
mod platform;
mod terminal;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use opm_config::OpmConfig;
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Command;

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

    /// Validate a package before publishing
    Publish {
        #[arg(long)]
        check: bool,

        #[arg(long, default_value = "opm.toml")]
        manifest: PathBuf,

        #[arg(long, default_value = "opm-changelog.toml")]
        changelog: PathBuf,
    },

    /// Download and verify a package artifact
    Download {
        url: String,
        destination: PathBuf,
        #[arg(long)]
        sha256: String,
    },

    /// Validate an OPM configuration
    ConfigCheck,

    /// Update OPM from a local source checkout
    SelfUpdate {
        #[arg(long)]
        source: PathBuf,
    },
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

fn validate_publish_files(
    manifest_path: &PathBuf,
    changelog_path: &PathBuf,
) -> Result<(String, String)> {
    let manifest_content = fs::read_to_string(manifest_path)
        .with_context(|| format!("Cannot read manifest: {}", manifest_path.display()))?;

    let manifest =
        opm_core::parse_manifest(&manifest_content).context("Invalid manifest syntax")?;

    manifest.validate().map_err(anyhow::Error::msg)?;

    let changelog_content = fs::read_to_string(changelog_path).with_context(|| {
        format!(
            "Cannot read required changelog: {}",
            changelog_path.display()
        )
    })?;

    let changelog = opm_core::changelog::PackageChangelog::from_toml(&changelog_content)
        .map_err(anyhow::Error::msg)
        .context("Invalid or incomplete changelog")?;

    changelog
        .validate_for_manifest(&manifest)
        .map_err(anyhow::Error::msg)?;

    Ok((
        manifest.package.name.clone(),
        manifest.package.version.clone(),
    ))
}

fn self_update(source: PathBuf) -> Result<()> {
    let source = source
        .canonicalize()
        .context("Cannot locate the source directory")?;

    let manifest = source.join("Cargo.toml");

    if !manifest.is_file() {
        bail!("No Cargo.toml found in {}", source.display());
    }

    println!("Checking source directory...");
    println!("Source: {}", source.display());

    println!();
    println!(
        "{}",
        opm_core::personality::line(opm_core::personality::Event::UpdateStarted)
    );

    let mut build_command = Command::new("cargo");
    build_command
        .arg("build")
        .arg("--release")
        .arg("-p")
        .arg("opm")
        .arg("--manifest-path")
        .arg(&manifest)
        .current_dir(&source);

    let build = terminal::run_with_spinner("Building replacement", &mut build_command)
        .context("Could not execute Cargo. Is Rust installed?")?;

    if !build.status.success() {
        bail!(
            "Build failed. The installed OPM was not changed.\n{}",
            String::from_utf8_lossy(&build.stderr)
        );
    }

    let candidate = source.join("target/release/opm");

    if !candidate.is_file() {
        bail!("Build succeeded, but the replacement executable was not found.");
    }

    println!("Build successful.");
    println!("Checking replacement...");

    let version = Command::new(&candidate)
        .arg("--version")
        .output()
        .context("Could not execute the replacement binary")?;

    if !version.status.success() {
        bail!("Replacement failed its version check.");
    }

    let version_text = String::from_utf8_lossy(&version.stdout).trim().to_string();

    if !version_text.starts_with("opm ") {
        bail!("Replacement returned an unexpected version string.");
    }

    let candidate_hash = opm_core::receipts::sha256_file(&candidate).map_err(anyhow::Error::msg)?;

    println!("Replacement: {version_text}");
    println!("SHA-256: {candidate_hash}");

    let installed =
        std::env::current_exe().context("Cannot locate the installed OPM executable")?;

    if installed.file_name().and_then(|name| name.to_str()) != Some("opm") {
        bail!(
            "Refusing to replace an unexpected executable: {}",
            installed.display()
        );
    }

    let parent = installed
        .parent()
        .context("Installed executable has no parent directory")?;

    let temporary = parent.join(format!(".opm.{}.update", std::process::id()));

    if temporary.exists() {
        bail!(
            "Temporary update file already exists: {}",
            temporary.display()
        );
    }

    println!();
    println!("Preparing safe replacement...");

    let replacement_result = (|| -> Result<()> {
        fs::copy(&candidate, &temporary).context("Could not copy replacement executable")?;

        let permissions = fs::metadata(&installed)
            .context("Cannot inspect installed executable permissions")?
            .permissions();

        fs::set_permissions(&temporary, permissions)
            .context("Cannot preserve executable permissions")?;

        File::open(&temporary)
            .context("Cannot open temporary replacement")?
            .sync_all()
            .context("Cannot sync replacement to storage")?;

        let temporary_hash =
            opm_core::receipts::sha256_file(&temporary).map_err(anyhow::Error::msg)?;

        if temporary_hash != candidate_hash {
            bail!("Replacement checksum mismatch. Installation cancelled.");
        }

        fs::rename(&temporary, &installed).context("Could not atomically replace installed OPM")?;

        Ok(())
    })();

    if replacement_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }

    replacement_result?;

    println!("Replacement installed.");
    println!("OPM successfully updated!");
    println!("{version_text}");

    Ok(())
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

        Some(Commands::Publish {
            check,
            manifest,
            changelog,
        }) => {
            if !check {
                bail!(
                    "Publishing is not implemented yet. Use `opm publish --check` \
                     to validate your package before publication."
                );
            }

            let (name, version) = validate_publish_files(&manifest, &changelog)?;

            println!("Publication validation passed.");
            println!("Package: {name}");
            println!("Version: {version}");
            println!("Manifest: valid");
            println!("Changelog: valid and matched");
            println!("Upload: not performed (--check)");
        }

        Some(Commands::Download {
            url,
            destination,
            sha256,
        }) => {
            use opm_core::download_history::{DownloadHistory, DownloadOutcome};
            use opm_core::personality::{DownloadResult, download_reaction};
            use std::time::Instant;

            let started = Instant::now();
            let mut bar = None;
            let mut unknown_size = false;
            let mut transferred = 0u64;

            let history_path = opm_core::paths::data_dir().join("download-history.sqlite3");

            let history = match fs::create_dir_all(history_path.parent().unwrap()) {
                Ok(()) => match DownloadHistory::open(&history_path) {
                    Ok(history) => Some(history),
                    Err(error) => {
                        eprintln!("Download history unavailable: {error}");
                        None
                    }
                },
                Err(error) => {
                    eprintln!("Cannot create OPM data directory: {error}");
                    None
                }
            };

            let previous_speed =
                history
                    .as_ref()
                    .and_then(|history| match history.last_successful() {
                        Ok(record) => record.map(|record| record.speed_bytes_per_sec),
                        Err(error) => {
                            eprintln!("Cannot read download history: {error}");
                            None
                        }
                    });

            println!(
                "{}",
                opm_core::personality::line(opm_core::personality::Event::DownloadStarted)
            );

            let mut verification_spinner: Option<terminal::Spinner> = None;

            let result = opm_core::download::download_file_with_stage(
                &url,
                &destination,
                &sha256,
                |current, total| {
                    transferred = current;

                    if let Some(total) = total.filter(|size| *size > 0) {
                        let progress = bar.get_or_insert_with(|| {
                            terminal::ProgressBar::new("Downloading", total)
                        });

                        let elapsed = started.elapsed().as_secs_f64().max(0.001);
                        let speed = current as f64 / elapsed;
                        let remaining = total.saturating_sub(current);

                        let eta = if speed > 0.0 {
                            remaining as f64 / speed
                        } else {
                            0.0
                        };

                        let detail = format!(
                            "{:.2}/{:.2} MB  {:.2} MB/s  ETA {:.0}s",
                            current as f64 / 1_048_576.0,
                            total as f64 / 1_048_576.0,
                            speed / 1_048_576.0,
                            eta
                        );

                        progress.update(current, &detail);
                    } else {
                        unknown_size = true;
                    }
                },
                |stage| match stage {
                    opm_core::download::DownloadStage::Verifying => {
                        println!("Making sure nobody messed with my files.");
                        verification_spinner =
                            Some(terminal::Spinner::start("Verifying download integrity"));
                    }
                },
            );

            let elapsed = started.elapsed();
            let elapsed_seconds = elapsed.as_secs_f64();
            let elapsed_ms = elapsed.as_millis() as u64;

            if let Some(spinner) = verification_spinner.take() {
                spinner.finish(result.is_ok());
            }

            let outcome = match &result {
                Ok(_) => DownloadOutcome::Success,
                Err(error) if error.contains("SHA-256 mismatch") => {
                    DownloadOutcome::ChecksumRejected
                }
                Err(_) => DownloadOutcome::TransferFailed,
            };

            if let Some(history) = &history {
                if let Err(error) = history.record(transferred, elapsed_ms, outcome) {
                    eprintln!("Could not save download history: {error}");
                }
            }

            let current_speed = transferred as f64 / elapsed_seconds.max(0.001);

            let reaction_result = match outcome {
                DownloadOutcome::Success => DownloadResult::Success,
                DownloadOutcome::TransferFailed => DownloadResult::TransferFailed,
                DownloadOutcome::ChecksumRejected => DownloadResult::ChecksumRejected,
            };

            println!(
                "{}",
                download_reaction(
                    previous_speed,
                    current_speed,
                    elapsed_seconds,
                    reaction_result,
                )
            );

            let receipt = result.map_err(anyhow::Error::msg)?;

            if unknown_size && bar.is_none() {
                println!("Downloaded {} bytes.", receipt.size);
            }

            println!("Download verified.");
            println!("File: {}", receipt.path.display());
            println!("Size: {} bytes", receipt.size);
            println!("SHA-256: {}", receipt.sha256);
            println!("Time: {:.2}s", elapsed_seconds);
            println!("Average speed: {:.2} MB/s", current_speed / 1_048_576.0);
        }
        Some(Commands::ConfigCheck) => {
            println!("Configuration is valid.");
            println!("Personality: {}", personality);
            println!("Default interface: {}", config.interface.default_mode);
            println!("Learning mode: {}", config.interface.learning_mode);
            println!("Configured commands: {}", config.commands.len());
            println!("Configured shortcuts: {}", config.shortcuts.len());
        }

        Some(Commands::SelfUpdate { source }) => {
            self_update(source)?;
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
