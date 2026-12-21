mod operations;
mod platform;
mod terminal;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use opm_config::OpmConfig;
use std::fs;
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
        #[arg(long, conflicts_with = "build")]
        check: bool,

        #[arg(long, conflicts_with = "check")]
        build: bool,

        #[arg(long, default_value = "opm.toml")]
        manifest: PathBuf,

        #[arg(long, default_value = "opm-changelog.toml")]
        changelog: PathBuf,

        #[arg(long)]
        output_dir: Option<PathBuf>,

        #[arg(long, value_name = "OWNER/REPOSITORY")]
        repository: Option<String>,
    },

    /// Build and optionally publish an OPM self-release
    Release {
        /// Validate release configuration without building
        #[arg(long, conflicts_with = "build")]
        check: bool,

        /// Build the release archive and checksum
        #[arg(long, conflicts_with = "check")]
        build: bool,

        /// Changelog file for this OPM version
        #[arg(long, default_value = "opm-changelog.toml")]
        changelog: PathBuf,

        /// Directory for release artifacts
        #[arg(long)]
        output_dir: Option<PathBuf>,

        /// Publish to OWNER/REPOSITORY (requires OPM_GITHUB_TOKEN)
        #[arg(long, value_name = "OWNER/REPOSITORY")]
        repository: Option<String>,
    },

    /// Install a package from a GitHub OWNER/REPOSITORY release
    Install {
        repository: String,
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// List installed packages
    List {
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Remove an installed package
    Remove {
        name: String,
        #[arg(long)]
        root: Option<PathBuf>,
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

    /// Check for and install OPM self-updates with changelog preview
    SelfUpdate {
        /// Check and display available updates without modifying anything
        #[arg(long, conflicts_with_all = ["changelog", "yes", "source"])]
        check: bool,

        /// Perform the update without interactive confirmation (explicit consent)
        #[arg(long, short = 'y', conflicts_with_all = ["check", "changelog"])]
        yes: bool,

        /// Display available release notes without installing anything
        #[arg(long, conflicts_with_all = ["check", "yes", "source"])]
        changelog: bool,

        /// Build and install OPM from a local source checkout
        #[arg(long)]
        source: Option<PathBuf>,
    },
}

fn run_release(
    check: bool,
    changelog_path: PathBuf,
    output_dir: Option<PathBuf>,
    repository: Option<String>,
) -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    let package_name = "opm";
    let operating_system = opm_core::host_os();
    let architecture = opm_core::host_architecture();

    if !matches!(operating_system, "android" | "linux")
        || !matches!(architecture, "aarch64" | "x86_64")
    {
        bail!(
            "Self-release builds currently support Android/Linux AArch64 and x86_64. Host: {operating_system}-{architecture}"
        );
    }

    let changelog_content = fs::read_to_string(&changelog_path)
        .with_context(|| format!("Cannot read changelog: {}", changelog_path.display()))?;

    let changelog = opm_core::changelog::PackageChangelog::from_toml(&changelog_content)
        .map_err(anyhow::Error::msg)
        .context("Invalid or incomplete OPM release changelog")?;

    if changelog.package != package_name {
        bail!(
            "Release changelog package must be 'opm', found '{}'.",
            changelog.package
        );
    }

    if changelog.version != version {
        bail!(
            "Release changelog version '{}' does not match this build '{}'.",
            changelog.version,
            version
        );
    }

    println!("OPM release configuration is valid.");
    println!("Package: {package_name}");
    println!("Version: {version}");
    println!("Target: {operating_system}-{architecture}");
    println!("Changelog: valid");

    if check {
        println!("Build: not performed (--check)");
        println!("Upload: not performed (--check)");
        return Ok(());
    }

    let root = std::env::current_dir().context("Cannot determine project directory")?;
    let output_dir = output_dir.unwrap_or_else(|| root.join("dist").join("releases"));
    fs::create_dir_all(&output_dir)
        .with_context(|| format!("Cannot create output directory: {}", output_dir.display()))?;

    let archive_name = format!("{package_name}-{version}-{operating_system}-{architecture}.tar.gz");
    let archive_path = output_dir.join(&archive_name);
    let checksum_path = output_dir.join(format!("{archive_name}.sha256"));

    if archive_path.exists() || checksum_path.exists() {
        bail!(
            "Release artifact already exists in {}. Choose another --output-dir; existing files will not be overwritten.",
            output_dir.display()
        );
    }

    println!();
    println!("Building optimized OPM executable...");

    let status = Command::new("cargo")
        .args(["build", "--release", "-p", "opm"])
        .current_dir(&root)
        .status()
        .context("Could not start Cargo. Is Rust installed and available on PATH?")?;

    if !status.success() {
        bail!("Cargo release build failed.");
    }

    let executable = root.join("target").join("release").join("opm");
    if !executable.is_file() {
        bail!(
            "Cargo completed, but the expected executable was not found: {}",
            executable.display()
        );
    }

    let stage = root
        .join("target")
        .join(format!(".opm-release-stage-{}", std::process::id()));

    if stage.exists() {
        bail!(
            "Release staging directory already exists: {}",
            stage.display()
        );
    }

    fs::create_dir_all(stage.join("payload").join("bin"))
        .context("Could not create release staging directory")?;

    let build_result = (|| -> Result<opm_core::package_archive::PackageArchive> {
        fs::copy(&executable, stage.join("payload").join("bin").join("opm"))
            .context("Could not stage the OPM executable")?;

        opm_core::package_archive::build_package_archive(
            &stage.join("payload"),
            &output_dir,
            package_name,
            version,
            operating_system,
            architecture,
        )
        .map_err(anyhow::Error::msg)
        .context("Could not create OPM release archive")
    })();

    let cleanup_result = fs::remove_dir_all(&stage);
    let archive = build_result?;
    cleanup_result.context("Release archive was created, but staging cleanup failed")?;

    println!("Release archive created.");
    println!("Archive: {}", archive.archive_path.display());
    println!("Checksum: {}", archive.checksum_path.display());
    println!("Size: {} bytes", archive.size);
    println!("SHA-256: {}", archive.sha256);

    if let Some(repository) = repository {
        let (owner, repo) = repository
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("Repository must use OWNER/REPOSITORY format."))?;

        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            bail!("Repository must use OWNER/REPOSITORY format.");
        }

        let token = std::env::var("OPM_GITHUB_TOKEN")
            .context("OPM_GITHUB_TOKEN is not set. Configure your GitHub token first.")?;

        if token.trim().is_empty() {
            bail!("OPM_GITHUB_TOKEN is empty.");
        }

        let assets = [
            opm_core::providers::github::ReleaseAsset {
                path: archive.archive_path.clone(),
            },
            opm_core::providers::github::ReleaseAsset {
                path: archive.checksum_path.clone(),
            },
            opm_core::providers::github::ReleaseAsset {
                path: changelog_path,
            },
        ];

        let tag = format!("v{version}");
        let title = format!("OPM {version}");
        let body = format!(
            "OPM {version} release for {operating_system}-{architecture}.\n\nSHA-256: {}\n\nThe release changelog is attached.",
            archive.sha256
        );

        println!();
        println!("Publishing OPM release...");

        let provider = opm_core::providers::github::GitHubReleaseProvider::new()
            .map_err(anyhow::Error::msg)?;

        let release = provider
            .publish_release(owner, repo, &tag, &title, &body, &token, &assets)
            .map_err(anyhow::Error::msg)?;

        println!("Release published successfully.");
        println!("Tag: {}", release.tag);
        println!("Release: {}", release.url);
    } else {
        println!("Upload: not performed (no --repository supplied)");
    }

    Ok(())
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfUpdateMode {
    Interactive,
    Check,
    Yes,
    Changelog,
}

fn self_update_from_source(source: PathBuf, yes: bool) -> Result<()> {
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

    if !yes {
        let mut stdin = std::io::stdin().lock();
        let mut stdout = std::io::stdout();
        let approved = terminal::prompt_confirmation(
            "\nWould you like to replace the installed OPM binary? [Y/n] ",
            true,
            &mut stdin,
            &mut stdout,
        )
        .context("Failed to read confirmation input")?;
        if !approved {
            println!(
                "{}",
                opm_core::personality::line(opm_core::personality::Event::SelfUpdateDeclined)
            );
            return Ok(());
        }
    }

    let installed =
        std::env::current_exe().context("Cannot locate the installed OPM executable")?;

    if installed.file_name().and_then(|name| name.to_str()) != Some("opm") {
        bail!(
            "Refusing to replace an unexpected executable: {}",
            installed.display()
        );
    }

    let expected_version = version_text
        .strip_prefix("opm ")
        .unwrap_or(&version_text)
        .trim()
        .to_string();

    let started = std::time::Instant::now();
    let replacement = opm_core::self_update::replace_executable_safely(
        &installed,
        &candidate,
        &candidate_hash,
        |path| {
            opm_core::self_update::verify_executable_version(path, &expected_version).map(|_| ())
        },
    )
    .map_err(|error| {
        if error.contains("restored cleanly") {
            eprintln!(
                "{}",
                opm_core::personality::line(opm_core::personality::Event::SelfUpdateRollback)
            );
        }
        anyhow::Error::msg(error)
    })?;

    let caps = terminal::TerminalCaps::detect_stdout();
    terminal::show_completion_animation(
        env!("CARGO_PKG_VERSION"),
        &expected_version,
        &replacement.new_sha256,
        started.elapsed().as_secs_f64(),
        &caps,
    );

    Ok(())
}

/// Core consent-driven self-update flow parameterized by provider and I/O for testability.
fn run_self_update_flow(
    provider: &dyn opm_core::self_update::UpdateSource,
    installed_version: &str,
    mode: SelfUpdateMode,
    caps: &terminal::TerminalCaps,
    reader: &mut impl std::io::BufRead,
    writer: &mut impl std::io::Write,
    installer: impl FnOnce(
        &opm_core::self_update::UpdatePlan,
        &opm_core::audit::UpstreamReleaseAsset,
        &str,
    ) -> Result<(String, f64)>,
) -> Result<()> {
    use opm_core::audit::AuditStatus;
    use opm_core::personality::{Event, line};

    let spinner = terminal::Spinner::start(&format!("{}", line(Event::SelfUpdateCheck)));
    let plan = opm_core::self_update::check_for_update(provider, installed_version);
    spinner.finish(plan.status != AuditStatus::CheckFailed);

    if mode == SelfUpdateMode::Changelog {
        println!("{}", terminal::render_changelog_only(&plan, caps));
        if plan.status == AuditStatus::CheckFailed {
            bail!(
                "{}",
                plan.error
                    .as_deref()
                    .unwrap_or("Failed to retrieve release notes.")
            );
        }
        return Ok(());
    }

    println!("{}", terminal::render_update_preview(&plan, caps));

    match plan.status {
        AuditStatus::CheckFailed => {
            bail!(
                "{} Normal package commands remain unaffected.",
                plan.error
                    .as_deref()
                    .unwrap_or("Could not check for OPM updates.")
            );
        }
        AuditStatus::UpToDate | AuditStatus::InstalledVersionNewer => {
            return Ok(());
        }
        AuditStatus::UpdateAvailable => {}
    }

    if mode == SelfUpdateMode::Check {
        return Ok(());
    }

    if !plan.compatible {
        bail!(
            "{}",
            plan.incompatibility_reason
                .as_deref()
                .unwrap_or("This release does not provide a compatible build for your platform.")
        );
    }

    if !plan.checksum_available {
        bail!(
            "{}",
            plan.error.as_deref().unwrap_or(
                "Release does not provide a SHA-256 checksum for this platform asset. Refusing to install an unverified binary."
            )
        );
    }

    let asset = plan
        .asset
        .as_ref()
        .context("No compatible release asset selected.")?;
    let available_version = plan
        .available_version
        .as_deref()
        .context("Missing available release version.")?;

    if mode == SelfUpdateMode::Interactive {
        let approved = terminal::prompt_confirmation(
            "\nWould you like to update OPM? [Y/n] ",
            true,
            reader,
            writer,
        )
        .context("Cannot read confirmation response")?;

        if !approved {
            println!();
            println!("{}", line(Event::SelfUpdateDeclined));
            return Ok(());
        }
    } else {
        println!();
        println!("Proceeding without prompt (--yes specified as explicit consent).");
    }

    let (new_sha256, elapsed_secs) = installer(&plan, asset, available_version)?;

    println!();
    terminal::show_completion_animation(
        installed_version,
        available_version,
        &new_sha256,
        elapsed_secs,
        caps,
    );

    Ok(())
}

fn self_update_github(mode: SelfUpdateMode) -> Result<()> {
    use opm_core::download::DownloadStage;
    use opm_core::personality::{DownloadResult, Event, download_reaction, line};
    use opm_core::providers::github::download_release_asset_with_stage;
    use opm_core::self_update::{
        DEFAULT_OPM_OWNER, DEFAULT_OPM_REPOSITORY, StagingDir, ensure_executable_permissions,
        extract_binary_from_tar_gz, replace_executable_safely, resolve_expected_sha256,
        verify_executable_version,
    };
    use std::time::Instant;

    let provider = opm_core::providers::github::GitHubUpdateSource::new(
        DEFAULT_OPM_OWNER,
        DEFAULT_OPM_REPOSITORY,
    )
    .map_err(anyhow::Error::msg)?;

    let caps = terminal::TerminalCaps::detect_stdout();
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout();

    run_self_update_flow(
        &provider,
        env!("CARGO_PKG_VERSION"),
        mode,
        &caps,
        &mut stdin,
        &mut stdout,
        |plan, asset, available_version| {
            let started = Instant::now();

            let checksum_spinner = terminal::Spinner::start("Resolving release SHA-256 checksum");
            let expected_sha256 =
                resolve_expected_sha256(&provider, asset, plan.checksum_asset.as_ref());
            checksum_spinner.finish(expected_sha256.is_ok());
            let expected_sha256 = expected_sha256.map_err(anyhow::Error::msg)?;

            let staging = StagingDir::create("opm-self-update").map_err(anyhow::Error::msg)?;
            let download_path = staging.path().join(&asset.name);

            println!();
            println!("{}", line(Event::DownloadStarted));

            let dl_started = Instant::now();
            let mut bar: Option<terminal::ProgressBar> = None;
            let mut verification_spinner: Option<terminal::Spinner> = None;
            let mut transferred = 0u64;

            let dl_result = download_release_asset_with_stage(
                &asset.download_url,
                &download_path,
                &expected_sha256,
                |current, total| {
                    transferred = current;
                    if let Some(total) = total.filter(|size| *size > 0) {
                        let progress = bar.get_or_insert_with(|| {
                            terminal::ProgressBar::new("Downloading", total)
                        });

                        let elapsed = dl_started.elapsed().as_secs_f64().max(0.001);
                        let speed = current as f64 / elapsed;
                        let remaining = total.saturating_sub(current);
                        let eta = if speed > 0.0 {
                            remaining as f64 / speed
                        } else {
                            0.0
                        };

                        let detail = format!(
                            "{} / {}  {:.2} MB/s  ETA {:.0}s",
                            opm_core::self_update::format_bytes(current),
                            opm_core::self_update::format_bytes(total),
                            speed / 1_048_576.0,
                            eta
                        );
                        progress.update(current, &detail);
                    }
                },
                |stage| match stage {
                    DownloadStage::Verifying => {
                        verification_spinner =
                            Some(terminal::Spinner::start("Verifying SHA-256 integrity"));
                    }
                },
            );

            let dl_elapsed = dl_started.elapsed().as_secs_f64().max(0.001);
            if let Some(spinner) = verification_spinner.take() {
                spinner.finish(dl_result.is_ok());
            }

            let speed = transferred as f64 / dl_elapsed;
            let reaction_result = match &dl_result {
                Ok(_) => DownloadResult::Success,
                Err(error) if error.contains("SHA-256 mismatch") => {
                    DownloadResult::ChecksumRejected
                }
                Err(_) => DownloadResult::TransferFailed,
            };
            println!(
                "{}",
                download_reaction(None, speed, dl_elapsed, reaction_result)
            );

            let receipt = dl_result.map_err(anyhow::Error::msg)?;

            let lower_name = asset.name.to_ascii_lowercase();
            let candidate_path = if lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz")
            {
                let extract_dir = staging.path().join("extracted");
                fs::create_dir_all(&extract_dir).context("Cannot create extraction directory")?;

                let extract_spinner =
                    terminal::Spinner::start("Extracting verified release archive");
                let extracted =
                    extract_binary_from_tar_gz(&receipt.path, &extract_dir, opm_core::host_os());
                extract_spinner.finish(extracted.is_ok());
                extracted.map_err(anyhow::Error::msg)?
            } else {
                ensure_executable_permissions(&receipt.path).map_err(anyhow::Error::msg)?;
                receipt.path
            };

            let candidate_hash =
                opm_core::receipts::sha256_file(&candidate_path).map_err(anyhow::Error::msg)?;

            let preflight = terminal::Spinner::start("Validating replacement executable");
            let preflight_res = verify_executable_version(&candidate_path, available_version);
            preflight.finish(preflight_res.is_ok());
            preflight_res.map_err(anyhow::Error::msg)?;

            let installed =
                std::env::current_exe().context("Cannot locate the installed OPM executable")?;

            let installed_name = installed
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if installed_name != "opm" && installed_name != "opm.exe" {
                bail!(
                    "Refusing to replace an unexpected executable: {}",
                    installed.display()
                );
            }

            let swap_spinner =
                terminal::Spinner::start("Replacing executable safely (with backup)");
            let swap_result =
                replace_executable_safely(&installed, &candidate_path, &candidate_hash, |path| {
                    verify_executable_version(path, available_version).map(|_| ())
                });
            swap_spinner.finish(swap_result.is_ok());

            let report = swap_result.map_err(|error| {
                if error.contains("restored cleanly") {
                    eprintln!("{}", line(Event::SelfUpdateRollback));
                }
                anyhow::Error::msg(error)
            })?;

            if !report.backup_cleaned {
                eprintln!(
                    "Note: Update succeeded, but the temporary backup file could not be removed automatically."
                );
            }

            Ok((report.new_sha256, started.elapsed().as_secs_f64()))
        },
    )
}

fn expand_shortcuts() -> Vec<std::ffi::OsString> {
    let mut input = std::env::args_os();
    let program = input.next().unwrap_or_default();
    let mut output = vec![program];

    for arg in input {
        let value = arg.to_str();

        match value {
            Some("-Pc") => {
                output.push("publish".into());
                output.push("--check".into());
            }
            Some("-Pb") => {
                output.push("publish".into());
                output.push("--build".into());
            }
            Some("-Pbr") => {
                output.push("publish".into());
                output.push("--build".into());
                output.push("--repository".into());
            }
            Some(value) if value.starts_with("-Pbr=") => {
                output.push("publish".into());
                output.push("--build".into());
                output.push("--repository".into());
                output.push(value[5..].into());
            }
            _ => output.push(arg),
        }
    }

    output
}

fn default_package_root() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("opm")
            .join("root")
    } else {
        PathBuf::from(".opm-root")
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse_from(expand_shortcuts());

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
            build,
            manifest,
            changelog,
            output_dir,
            repository,
        }) => {
            if !check && !build {
                bail!("Choose either `opm publish --check` or `opm publish --build`.");
            }

            if check && repository.is_some() {
                bail!("--repository cannot be used with --check.");
            }

            if repository.is_some() && !build {
                bail!("Publishing to GitHub requires --build.");
            }

            let (name, version) = validate_publish_files(&manifest, &changelog)?;

            println!("Publication validation passed.");
            println!("Package: {name}");
            println!("Version: {version}");
            println!("Manifest: valid");
            println!("Changelog: valid and matched");

            if check {
                println!("Upload: not performed (--check)");
            } else {
                let manifest_dir = manifest
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));

                let payload_dir = manifest_dir.join("payload");
                let output_dir = output_dir.unwrap_or_else(|| manifest_dir.join("dist"));

                let operating_system = opm_core::host_os();
                let architecture = opm_core::host_architecture();

                let content = fs::read_to_string(&manifest)?;
                let package = opm_core::parse_manifest(&content)?;

                if !package.supports_host() {
                    bail!("Package does not support this host: {operating_system}-{architecture}");
                }

                println!("Building package archive...");

                let archive = opm_core::package_archive::build_package_archive(
                    &payload_dir,
                    &output_dir,
                    &name,
                    &version,
                    operating_system,
                    architecture,
                )
                .map_err(anyhow::Error::msg)?;

                println!("Package archive created.");
                println!("Archive: {}", archive.archive_path.display());
                println!("Checksum: {}", archive.checksum_path.display());
                println!("Size: {} bytes", archive.size);
                println!("SHA-256: {}", archive.sha256);

                if let Some(repository) = repository {
                    let (owner, repo) = repository.split_once('/').ok_or_else(|| {
                        anyhow::anyhow!("Repository must use OWNER/REPOSITORY format.")
                    })?;

                    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
                        bail!("Repository must use OWNER/REPOSITORY format.");
                    }

                    let token = std::env::var("OPM_GITHUB_TOKEN")
                        .context("OPM_GITHUB_TOKEN is not set. Configure a GitHub token with repository Contents read/write permission.")?;

                    if token.trim().is_empty() {
                        bail!("OPM_GITHUB_TOKEN is empty.");
                    }

                    let tag = format!("{name}-v{version}");
                    let title = format!("{name} {version}");
                    let body = format!(
                        "OPM package release: {name} {version}\\n\\nSHA-256: {}\\n\\nThe package manifest and changelog are attached as release assets.",
                        archive.sha256
                    );

                    let assets = [
                        opm_core::providers::github::ReleaseAsset {
                            path: archive.archive_path.clone(),
                        },
                        opm_core::providers::github::ReleaseAsset {
                            path: archive.checksum_path.clone(),
                        },
                        opm_core::providers::github::ReleaseAsset {
                            path: manifest.clone(),
                        },
                        opm_core::providers::github::ReleaseAsset {
                            path: changelog.clone(),
                        },
                    ];

                    println!();
                    println!("Publishing GitHub draft and uploading assets...");

                    let provider = opm_core::providers::github::GitHubReleaseProvider::new()
                        .map_err(anyhow::Error::msg)?;

                    let total_upload_size = assets.iter().try_fold(0u64, |total, asset| {
                        let size = fs::metadata(&asset.path)?.len();
                        total.checked_add(size).ok_or_else(|| {
                            anyhow::anyhow!("Total release asset size is too large.")
                        })
                    })?;

                    let progress = std::sync::Arc::new(std::sync::Mutex::new(
                        terminal::ProgressBar::new("Uploading release", total_upload_size),
                    ));
                    let progress_callback = std::sync::Arc::clone(&progress);
                    let upload_started = std::time::Instant::now();

                    let release = provider
                        .publish_release_with_progress(
                            owner,
                            repo,
                            &tag,
                            &title,
                            &body,
                            &token,
                            &assets,
                            move |current, total| {
                                let elapsed = upload_started.elapsed().as_secs_f64().max(0.001);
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

                                if let Ok(mut bar) = progress_callback.lock() {
                                    bar.update(current, &detail);
                                }
                            },
                        )
                        .map_err(anyhow::Error::msg)?;

                    println!("Release published successfully.");
                    println!("Tag: {}", release.tag);
                    println!("Release: {}", release.url);
                } else {
                    println!("Upload: not performed (local build only)");
                }
            }
        }

        Some(Commands::Release {
            check,
            build,
            changelog,
            output_dir,
            repository,
        }) => {
            if !check && !build {
                bail!("Choose either `opm release --check` or `opm release --build`.");
            }
            if check && repository.is_some() {
                bail!("--repository cannot be used with --check.");
            }
            if repository.is_some() && !build {
                bail!("Publishing requires --build.");
            }

            run_release(check, changelog, output_dir, repository)?;
        }

        Some(Commands::Install { repository, root }) => {
            let root = root.unwrap_or_else(default_package_root);
            opm_core::package_manager::install_github(&repository, &root)
                .map_err(anyhow::Error::msg)?;
        }

        Some(Commands::List { root }) => {
            let root = root.unwrap_or_else(default_package_root);
            opm_core::package_manager::list_installed(&root).map_err(anyhow::Error::msg)?;
        }

        Some(Commands::Remove { name, root }) => {
            let root = root.unwrap_or_else(default_package_root);
            opm_core::package_manager::remove_package(&name, &root).map_err(anyhow::Error::msg)?;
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

        Some(Commands::SelfUpdate {
            check,
            yes,
            changelog,
            source,
        }) => {
            if let Some(source) = source {
                self_update_from_source(source, yes)?;
            } else {
                let mode = if check {
                    SelfUpdateMode::Check
                } else if changelog {
                    SelfUpdateMode::Changelog
                } else if yes {
                    SelfUpdateMode::Yes
                } else {
                    SelfUpdateMode::Interactive
                };
                self_update_github(mode)?;
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use opm_core::audit::{DetailedRelease, UpstreamRelease, UpstreamReleaseAsset};
    use opm_core::self_update::UpdateSource;
    use std::cell::Cell;
    use std::io::Cursor;

    struct FakeSource {
        release: DetailedRelease,
        changelog_toml: Option<String>,
    }

    impl UpdateSource for FakeSource {
        fn fetch_latest_release(&self) -> Result<Option<DetailedRelease>, String> {
            Ok(Some(self.release.clone()))
        }

        fn fetch_text_asset(&self, url: &str, _max_bytes: usize) -> Result<String, String> {
            if url.ends_with("opm-changelog.toml") {
                self.changelog_toml
                    .clone()
                    .ok_or_else(|| "missing changelog".into())
            } else {
                Err("unexpected asset".into())
            }
        }
    }

    fn fake_host_source(version: &str, with_checksum: bool) -> FakeSource {
        let os = opm_core::host_os();
        let arch = opm_core::host_architecture();
        let archive = format!("opm-{version}-{os}-{arch}.tar.gz");
        let mut assets = vec![
            UpstreamReleaseAsset {
                name: archive.clone(),
                size: 2_048_000,
                download_url: format!("https://example.com/{archive}"),
                content_type: None,
                digest: None,
            },
            UpstreamReleaseAsset {
                name: "opm-changelog.toml".into(),
                size: 400,
                download_url: "https://example.com/opm-changelog.toml".into(),
                content_type: None,
                digest: None,
            },
        ];

        if with_checksum {
            assets.push(UpstreamReleaseAsset {
                name: format!("{archive}.sha256"),
                size: 98,
                download_url: format!("https://example.com/{archive}.sha256"),
                content_type: None,
                digest: None,
            });
        }

        let changelog = format!(
            r#"
format_version = 1
package = "opm"
version = "{version}"
summary = "Test release {version}."

[changes]
features = ["Added preview mode"]
fixes = []
improvements = []
breaking_changes = ["Changed flag behavior"]
security = []
deprecated = []
removed = []
other = []
"#
        );

        FakeSource {
            release: DetailedRelease {
                release: UpstreamRelease {
                    version: version.into(),
                    title: Some(format!("OPM {version}")),
                    published_at: Some("2026-12-21T08:00:00Z".into()),
                    url: Some(format!(
                        "https://github.com/Reingl/OPM/releases/tag/v{version}"
                    )),
                    release_notes: String::new(),
                },
                assets,
            },
            changelog_toml: Some(changelog),
        }
    }

    #[test]
    fn declining_self_update_does_not_invoke_installer() {
        let source = fake_host_source("0.2.0", true);
        let installed = Cell::new(false);
        let mut prompt_out = Vec::new();

        run_self_update_flow(
            &source,
            "0.1.0",
            SelfUpdateMode::Interactive,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new("n\n"),
            &mut prompt_out,
            |_, _, _| {
                installed.set(true);
                Ok(("a".repeat(64), 0.1))
            },
        )
        .unwrap();

        assert!(
            !installed.get(),
            "Installer must not run when user declines"
        );
        assert!(
            String::from_utf8(prompt_out)
                .unwrap()
                .contains("Would you like to update OPM? [Y/n]")
        );
    }

    #[test]
    fn eof_on_interactive_prompt_does_not_invoke_installer() {
        let source = fake_host_source("0.2.0", true);
        let installed = Cell::new(false);
        let mut prompt_out = Vec::new();

        run_self_update_flow(
            &source,
            "0.1.0",
            SelfUpdateMode::Interactive,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new(""),
            &mut prompt_out,
            |_, _, _| {
                installed.set(true);
                Ok(("a".repeat(64), 0.1))
            },
        )
        .unwrap();

        assert!(
            !installed.get(),
            "Installer must not run on EOF without --yes"
        );
    }

    #[test]
    fn explicit_yes_skips_prompt_and_runs_installer() {
        let source = fake_host_source("0.2.0", true);
        let installed = Cell::new(false);
        let mut prompt_out = Vec::new();

        run_self_update_flow(
            &source,
            "0.1.0",
            SelfUpdateMode::Yes,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new(""),
            &mut prompt_out,
            |_, _, version| {
                assert_eq!(version, "0.2.0");
                installed.set(true);
                Ok(("b".repeat(64), 0.2))
            },
        )
        .unwrap();

        assert!(installed.get(), "Installer must run with explicit --yes");
        assert!(prompt_out.is_empty(), "--yes must not wait for a prompt");
    }

    #[test]
    fn check_and_changelog_modes_never_invoke_installer() {
        let source = fake_host_source("0.2.0", true);
        let mut prompt_out = Vec::new();

        for mode in [SelfUpdateMode::Check, SelfUpdateMode::Changelog] {
            let installed = Cell::new(false);
            run_self_update_flow(
                &source,
                "0.1.0",
                mode,
                &terminal::TerminalCaps::plain(62),
                &mut Cursor::new("y\n"),
                &mut prompt_out,
                |_, _, _| {
                    installed.set(true);
                    Ok(("c".repeat(64), 0.1))
                },
            )
            .unwrap();
            assert!(!installed.get());
        }
    }

    #[test]
    fn blocks_update_when_checksum_is_missing() {
        let source = fake_host_source("0.2.0", false);
        let installed = Cell::new(false);
        let mut prompt_out = Vec::new();

        let err = run_self_update_flow(
            &source,
            "0.1.0",
            SelfUpdateMode::Yes,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new("y\n"),
            &mut prompt_out,
            |_, _, _| {
                installed.set(true);
                Ok(("d".repeat(64), 0.1))
            },
        )
        .unwrap_err();

        assert!(!installed.get());
        assert!(err.to_string().contains("SHA-256 checksum"));
    }

    #[test]
    fn up_to_date_does_not_prompt_or_install() {
        let source = fake_host_source("0.1.0", true);
        let installed = Cell::new(false);
        let mut prompt_out = Vec::new();

        run_self_update_flow(
            &source,
            "0.1.0",
            SelfUpdateMode::Interactive,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new("y\n"),
            &mut prompt_out,
            |_, _, _| {
                installed.set(true);
                Ok(("e".repeat(64), 0.1))
            },
        )
        .unwrap();

        assert!(!installed.get());
        assert!(prompt_out.is_empty());
    }

    #[test]
    fn preserves_publish_shortcuts() {
        assert!(Cli::try_parse_from(["opm", "publish", "--check"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "publish", "--build"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "self-update", "--check"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "self-update", "--yes"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "self-update", "--changelog"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "self-update", "--check", "--yes"]).is_err());
    }
}
