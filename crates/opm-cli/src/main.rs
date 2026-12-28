mod audio;
mod diagnostics_cmd;
mod ecosystem_cmd;
mod icons;
mod ide_tui;
mod operations;
mod platform;
mod startup;
mod terminal;
mod tui;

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

    /// Disable audio cues for this invocation
    #[arg(long, global = true)]
    no_audio: bool,

    /// Disable terminal animations and transitions for this invocation
    #[arg(long, global = true)]
    reduced_motion: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Display host platform information
    Target,

    /// Validate a package manifest
    Validate { manifest: PathBuf },

    /// Analyze any GitHub repository for installability, maintenance, and security
    Analyze {
        /// GitHub OWNER/REPOSITORY or https://github.com/OWNER/REPOSITORY URL
        repository: String,
    },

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

        /// Leave the created GitHub release as an unpublished draft
        #[arg(long)]
        draft: bool,

        /// Mark the GitHub release as a prerelease
        #[arg(long)]
        prerelease: bool,

        /// Update this local opm-index.toml after verified publication (never updated on failure or --check)
        #[arg(long, value_name = "FILE")]
        index_file: Option<PathBuf>,
    },

    /// Install a package from GitHub, the official repository index, or a local archive
    Install {
        /// GitHub OWNER/REPOSITORY, repository package name, or archive path (with --local)
        repository: String,
        #[arg(long)]
        root: Option<PathBuf>,
        /// Upgrade an already-installed package with backup and rollback
        #[arg(long)]
        upgrade: bool,
        /// Analyze repository before attempting installation
        #[arg(long)]
        analyze: bool,
        /// Install a local .tar.gz package archive
        #[arg(long)]
        local: bool,
        /// Optional external opm.toml manifest for --local installs
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Optional expected SHA-256 checksum for --local installs
        #[arg(long)]
        sha256: Option<String>,
        /// Install a verified prebuilt GitHub release asset for a non-OPM repository
        #[arg(long)]
        prebuilt: bool,
        /// Install from configured opm-index.toml binary repositories
        #[arg(long)]
        from_repo: bool,
    },

    /// List installed packages
    List {
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Display detailed metadata for an installed package
    Info {
        name: String,
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Verify integrity of an installed package against its SHA-256 receipt
    Verify {
        name: String,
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

    /// Manage native system packages via the host package manager (pkg, apt, pacman, dnf, apk, custom)
    Sys {
        #[command(subcommand)]
        command: Option<SysCommands>,
    },

    /// Launch the interactive OPM Terminal User Interface (TUI)
    Tui {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Inspect OPM executable, platform, config, database, receipts, audio, and cache health
    Doctor {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Audit SHA-256 integrity of all installed OPM-managed packages
    Audit {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Repair stale staging files and (with confirmation) inconsistent receipt metadata
    Repair {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
        /// Apply destructive repairs without prompting
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Inspect OPM cache, staging, and crash-report storage
    Cache {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Remove stale staging artifacts safely
    Clean {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
        /// Remove stale staging artifacts without prompting
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// List or view redacted OPM crash reports and diagnostic logs
    Logs {
        /// Maximum number of log entries to list
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Display the most recent crash report (redacted)
        #[arg(long)]
        latest: bool,
    },

    /// Discover, inspect, and refine searches across public GitHub repositories
    Github {
        #[command(subcommand)]
        command: ecosystem_cmd::GithubCommands,
    },

    /// Manage official and custom OPM binary repositories (opm-index.toml)
    Repo {
        #[command(subcommand)]
        command: ecosystem_cmd::RepoCommands,
    },

    /// Display Fastfetch-style host and OPM ecosystem system information
    #[command(alias = "fetch")]
    Sysinfo {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
    },

    /// Inspect preserved self-update recovery backups and manual restore commands
    Rollback,

    /// Upgrade installed OPM packages from configured binary repositories
    Upgrade {
        /// Optional OPM package root directory
        #[arg(long)]
        root: Option<PathBuf>,
        /// Only check and report available upgrades without installing
        #[arg(long)]
        check: bool,
        /// Apply upgrades without prompting for confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Launch the integrated OPM IDE or run IDE developer commands
    Ide {
        #[command(subcommand)]
        command: Option<ide_tui::IdeCommands>,
    },
}

#[derive(Subcommand)]
enum SysCommands {
    /// Search native system repositories
    Search { package: String },

    /// Show native package information
    Info { package: String },

    /// Install a native system package
    Install {
        package: String,
        /// Proceed without interactive confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Remove a native system package
    Remove {
        package: String,
        /// Proceed without interactive confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Update native package repository metadata
    Update {
        /// Proceed without interactive confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Upgrade installed native system packages
    Upgrade {
        /// Proceed without interactive confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// List installed native system packages
    List,

    /// Clean native package manager cache
    Clean {
        /// Proceed without interactive confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

fn run_release(
    check: bool,
    changelog_path: PathBuf,
    output_dir: Option<PathBuf>,
    repository: Option<String>,
    draft: bool,
    prerelease: bool,
    index_file: Option<PathBuf>,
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

    let build_result = (|| -> Result<(
        opm_core::package_archive::PackageArchive,
        opm_core::audio_assets::UnifiedArchiveReport,
    )> {
        fs::copy(&executable, stage.join("payload").join("bin").join("opm"))
            .context("Could not stage the OPM executable")?;

        let compatible_req = format!(">={version}, <1.0.0");
        let runtime_manifest = opm_core::runtime_assets::stage_runtime_assets(
            &root,
            &stage.join("payload"),
            version,
            &compatible_req,
            true,
        )
        .map_err(anyhow::Error::msg)
        .context("Could not stage required runtime assets")?;

        println!(
            "Staged {} runtime asset(s) across categories: {}.",
            runtime_manifest.assets.len(),
            runtime_manifest.categories.join(", ")
        );

        for doc in ["README.md", "LICENSE"] {
            let src = root.join(doc);
            if src.is_file() {
                fs::copy(&src, stage.join("payload").join(doc))
                    .with_context(|| format!("Could not stage {doc}"))?;
            } else {
                println!("Note: {doc} not found in project root; omitted from archive.");
            }
        }

        let archive = opm_core::package_archive::build_package_archive(
            &stage.join("payload"),
            &output_dir,
            package_name,
            version,
            operating_system,
            architecture,
        )
        .map_err(anyhow::Error::msg)
        .context("Could not create OPM release archive")?;

        let verified = opm_core::audio_assets::verify_unified_archive(&archive.archive_path, version)
            .map_err(anyhow::Error::msg)
            .context("Generated unified release archive failed verification")?;

        Ok((archive, verified))
    })();

    let cleanup_result = fs::remove_dir_all(&stage);
    let (archive, verified) = build_result?;
    cleanup_result.context("Release archive was created, but staging cleanup failed")?;

    println!("Unified release archive created and verified.");
    println!("Archive: {}", archive.archive_path.display());
    println!("Checksum: {}", archive.checksum_path.display());
    println!("Size: {} bytes", archive.size);
    println!("SHA-256: {}", archive.sha256);
    println!(
        "Verified contents: {} ({} bytes), {} audio asset(s), README={}, LICENSE={}",
        verified.binary_path,
        verified.binary_size,
        verified.verified_audio_files,
        verified.has_readme,
        verified.has_license
    );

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
                path: changelog_path.clone(),
            },
        ];

        let tag = format!("v{version}");
        let title = format!("OPM {version}");
        let changelog_markdown = render_changelog_markdown(&changelog_path)?;
        let body = format!(
            "{changelog_markdown}\n\n## Build Artifact\n\nTarget: `{operating_system}-{architecture}`\n\nSHA-256: `{}`",
            archive.sha256
        );

        println!();
        println!("Publishing OPM release...");

        let provider = opm_core::providers::github::GitHubReleaseProvider::new()
            .map_err(anyhow::Error::msg)?;

        let release = provider
            .publish_release_with_options(
                owner,
                repo,
                &tag,
                &title,
                &body,
                &token,
                &assets,
                opm_core::providers::github::PublishOptions { draft, prerelease },
                |_, _| {},
            )
            .map_err(anyhow::Error::msg)?;

        println!(
            "Release {} successfully.",
            if release.draft {
                "saved as draft"
            } else {
                "published"
            }
        );
        println!("Tag: {}", release.tag);
        println!("Verified assets: {}", release.verified_assets);
        println!("Release: {}", release.url);

        if let Some(index_path) = index_file {
            if release.draft {
                println!(
                    "Note: Release is a draft; repository index {} was NOT updated.",
                    index_path.display()
                );
            } else {
                let archive_filename = archive
                    .archive_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                let artifact_url = format!(
                    "https://github.com/{owner}/{repo}/releases/download/{tag}/{archive_filename}"
                );
                let mut idx = if index_path.exists() {
                    let raw = fs::read_to_string(&index_path).with_context(|| {
                        format!("Cannot read index file {}", index_path.display())
                    })?;
                    opm_core::repository::RepositoryIndex::from_toml(&raw)
                        .map_err(anyhow::Error::msg)?
                } else {
                    opm_core::repository::RepositoryIndex {
                        format_version: opm_core::repository::INDEX_FORMAT_VERSION,
                        repository: opm_core::repository::IndexMetadata {
                            name: repo.to_ascii_lowercase(),
                            description: Some("Official OPM binary repository".into()),
                            provider: "github".into(),
                            url: format!("https://github.com/{owner}/{repo}"),
                            updated_at: String::new(),
                            ttl_seconds: opm_core::repository::DEFAULT_INDEX_TTL_SECS,
                            mirrors: Vec::new(),
                        },
                        packages: Vec::new(),
                    }
                };
                idx.upsert_artifact(
                    package_name,
                    Some("Open Package Manager"),
                    Some("MIT"),
                    Some(&format!("{owner}/{repo}")),
                    version,
                    opm_core::repository::IndexArtifact {
                        os: operating_system.into(),
                        arch: architecture.into(),
                        filename: archive_filename,
                        url: artifact_url,
                        sha256: archive.sha256.clone(),
                        size: archive.size,
                        mirrors: Vec::new(),
                        compatible_opm: None,
                    },
                    std::collections::BTreeMap::new(),
                    vec!["audio".into(), "runtime".into()],
                )
                .map_err(anyhow::Error::msg)?;
                let rendered = idx.to_toml().map_err(anyhow::Error::msg)?;
                fs::write(&index_path, rendered)
                    .with_context(|| format!("Cannot write index file {}", index_path.display()))?;
                println!(
                    "Updated and verified repository index: {}",
                    index_path.display()
                );
            }
        }
    } else {
        println!("Upload: not performed (no --repository supplied)");
    }

    Ok(())
}

fn load_config(path: Option<PathBuf>) -> Result<OpmConfig> {
    let path = match path {
        Some(path) => path,
        None => {
            let Some(home) = std::env::var_os("HOME") else {
                return Ok(OpmConfig::default());
            };

            let default_path = PathBuf::from(home)
                .join(".config")
                .join("OPM")
                .join("config.toml");

            if !default_path.exists() {
                return Ok(OpmConfig::default());
            }

            default_path
        }
    };

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Cannot read configuration: {}", path.display()))?;

    let (config, warnings) = OpmConfig::parse_with_warnings(&content)
        .map_err(anyhow::Error::msg)
        .context("Invalid OPM configuration")?;

    for warning in warnings {
        eprintln!("Config warning: {warning}");
    }

    Ok(config)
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

fn render_changelog_markdown(path: &PathBuf) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Cannot read changelog: {}", path.display()))?;

    let changelog = opm_core::changelog::PackageChangelog::from_toml(&content)
        .map_err(anyhow::Error::msg)
        .context("Cannot render invalid changelog")?;

    Ok(changelog.to_markdown())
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

    let candidate_ver = opm_core::audit::parse_semver(&expected_version)
        .map_err(|e| anyhow::anyhow!("Invalid candidate version '{expected_version}': {e}"))?;
    let installed_ver = opm_core::audit::parse_semver(env!("CARGO_PKG_VERSION"))
        .map_err(|e| anyhow::anyhow!("Invalid installed version: {e}"))?;
    if candidate_ver < installed_ver {
        bail!(
            "Refusing to downgrade installed OPM v{installed_ver} to older source build v{candidate_ver}."
        );
    }

    let started = std::time::Instant::now();
    let replacement = opm_core::self_update::replace_executable_safely_with_cancellation(
        &installed,
        &candidate,
        &candidate_hash,
        |path| {
            opm_core::self_update::verify_executable_version(path, &expected_version).map(|_| ())
        },
        terminal::run_recovery_cancellation_gate,
        |event| match event {
            opm_core::self_update::RecoveryEvent::Started => terminal::show_recovery_progress(),
            opm_core::self_update::RecoveryEvent::Succeeded => {
                terminal::finish_recovery_success_transition()
            }
            opm_core::self_update::RecoveryEvent::Failed => terminal::close_recovery_progress(),
        },
    )
    .map_err(|failure| {
        if failure.rollback_restored {
            eprintln!(
                "{}",
                opm_core::personality::line(opm_core::personality::Event::SelfUpdateRollback)
            );
        }
        if failure.critical {
            let recovery = failure
                .recovery
                .as_deref()
                .unwrap_or("Manual recovery may be required.");
            if matches!(
                failure.code,
                opm_core::error::ErrorCode::RollbackFailed
                    | opm_core::error::ErrorCode::RecoveryAborted
            ) && !failure.rollback_restored
            {
                terminal::show_recovery_failure(
                    failure.code,
                    "SELF-UPDATE",
                    &failure.message,
                    recovery,
                );
            } else {
                terminal::show_critical_failure(
                    failure.code,
                    "SELF-UPDATE",
                    &failure.message,
                    recovery,
                );
            }
        }
        anyhow::Error::msg(failure.message)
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
        extract_binary_from_tar_gz, resolve_expected_sha256, verify_executable_version,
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
            let _op_ambience = audio::OperationAmbienceGuard::start();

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
                receipt.path.clone()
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
                terminal::Spinner::start("Replacing executable and runtime assets (with backup)");
            let archive_for_tx = (lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz"))
                .then_some(receipt.path.as_path());
            let target_share = opm_core::runtime_assets::default_share_install_dir(
                &installed,
                &opm_core::paths::data_dir(),
            );
            let swap_result = opm_core::self_update::replace_executable_with_assets_transaction(
                &installed,
                &candidate_path,
                &candidate_hash,
                archive_for_tx,
                &target_share,
                available_version,
                |path| verify_executable_version(path, available_version).map(|_| ()),
                terminal::run_recovery_cancellation_gate,
                |event| match event {
                    opm_core::self_update::RecoveryEvent::Started => {
                        terminal::show_recovery_progress()
                    }
                    opm_core::self_update::RecoveryEvent::Succeeded => {
                        terminal::finish_recovery_success_transition()
                    }
                    opm_core::self_update::RecoveryEvent::Failed => {
                        terminal::close_recovery_progress()
                    }
                },
            );
            swap_spinner.finish(swap_result.is_ok());
            let (report, installed_asset_count) = swap_result.map_err(|failure| {
                if failure.rollback_restored {
                    eprintln!("{}", line(Event::SelfUpdateRollback));
                }
                if failure.critical {
                    let recovery = failure
                        .recovery
                        .as_deref()
                        .unwrap_or("Manual recovery may be required.");
                    if matches!(
                        failure.code,
                        opm_core::error::ErrorCode::RollbackFailed
                            | opm_core::error::ErrorCode::RecoveryAborted
                    ) && !failure.rollback_restored
                    {
                        terminal::show_recovery_failure(
                            failure.code,
                            "SELF-UPDATE",
                            &failure.message,
                            recovery,
                        );
                    } else {
                        terminal::show_critical_failure(
                            failure.code,
                            "SELF-UPDATE",
                            &failure.message,
                            recovery,
                        );
                    }
                }
                anyhow::Error::msg(failure.message)
            })?;

            if let Some(count) = installed_asset_count {
                println!(
                    "Installed and verified {count} runtime asset(s) (incl. audio) in {}.",
                    target_share.display()
                );
            }

            if !report.backup_cleaned {
                eprintln!(
                    "Note: Update succeeded, but the temporary backup file could not be removed automatically."
                );
            }

            audio::completion();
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
    std::panic::set_hook(Box::new(|panic_info| {
        audio::stop_all();
        let mut detail = panic_info.to_string();

        if let Some(location) = panic_info.location() {
            detail.push_str(&format!(
                "\nLocation: {}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            ));
        }

        terminal::show_critical_failure(
            opm_core::error::ErrorCode::UnexpectedPanic,
            "UNEXPECTED RUST PANIC",
            &detail,
            "OPM encountered an unexpected internal panic. Preserve the crash report for diagnosis.",
        );
    }));

    let cli = Cli::parse_from(expand_shortcuts());

    let config_override_path = cli.config.clone();
    let mut config = load_config(cli.config)?;
    if cli.no_audio {
        config.audio.enabled = false;
        audio::force_disable();
    }
    if cli.reduced_motion {
        config.ui.reduced_motion = true;
    }
    terminal::configure_ui(config.ui.clone());
    audio::configure(config.audio.clone());
    let _preloaded_audio_assets = audio::preload_assets();

    if let Ok(test) = std::env::var("OPM_TEST_AUDIO") {
        if !audio::test_sound(&test) {
            eprintln!(
                "Unknown OPM_TEST_AUDIO value: {test}\nTry: all, tui-ambience, operation-ambience, nav, click, toggle, approved, unavailable, upload-successful, error-1, error-2, failure, invalid, missing, network, security, recovery, stage, completion, confirm, charging-chime"
            );
            std::process::exit(2);
        }
        return Ok(());
    }

    if std::env::var("OPM_TEST_RECOVERY_SCREEN").as_deref() == Ok("1") {
        terminal::show_recovery_failure(
            opm_core::error::ErrorCode::RecoveryFailed,
            "VISUAL TEST // AUTOMATIC RECOVERY",
            "The simulated recovery procedure could not restore the previous state.",
            "SIMULATION ONLY: Preserve the original backup and inspect the diagnostic information before attempting manual recovery.",
        );
        return Ok(());
    }

    if std::env::var("OPM_TEST_CRITICAL_SCREEN").as_deref() == Ok("1") {
        terminal::show_critical_failure(
            opm_core::error::ErrorCode::RollbackFailed,
            "VISUAL TEST // SELF-UPDATE ROLLBACK FAILURE",
            "The replacement executable failed verification and automatic rollback could not restore the previous binary.",
            "TEST BACKUP: /tmp/opm-visual-test-backup (simulation only; no file was created)",
        );
        return Ok(());
    }

    if std::env::var("OPM_TEST_RECOVERY_PROGRESS_SCREEN").as_deref() == Ok("1") {
        terminal::show_recovery_progress();
        std::thread::sleep(std::time::Duration::from_secs(5));
        terminal::close_recovery_progress();
        println!("RECOVERY TEST: BLUE SCREEN CLOSED");
        return Ok(());
    }

    if std::env::var("OPM_TEST_SECURITY_WARNING").as_deref() == Ok("1") {
        let mut stdin = std::io::stdin().lock();
        let mut stdout = std::io::stdout();
        let approved = terminal::security_confirmation(
            "Install repository build",
            "Repository is archived and no longer maintained",
            "It may contain unpatched vulnerabilities or unsafe build instructions.",
            &mut stdin,
            &mut stdout,
        )
        .context("Failed to read security confirmation")?;

        println!(
            "{}",
            if approved {
                "SECURITY TEST: APPROVED"
            } else {
                "SECURITY TEST: DECLINED"
            }
        );
        return Ok(());
    }

    let personality = platform::detect_personality(&config);

    match cli.command {
        Some(Commands::Target) => {
            println!("Operating system: {}", opm_core::host_os());
            println!("Architecture: {}", opm_core::host_architecture());
            println!("Personality: {}", personality);
        }

        Some(Commands::Validate { manifest }) => {
            let content = fs::read_to_string(&manifest)
                .map_err(|e| {
                    audio::missing();
                    anyhow::Error::from(e)
                })
                .with_context(|| format!("Cannot read {}", manifest.display()))?;

            let package = opm_core::parse_manifest(&content)
                .map_err(|e| {
                    audio::invalid();
                    anyhow::Error::from(e)
                })
                .context("Invalid manifest syntax")?;

            package.validate().map_err(|e| {
                audio::invalid();
                anyhow::Error::msg(e)
            })?;

            println!("Package manifest is valid.");
            println!("Name: {}", package.package.name);
            println!("Version: {}", package.package.version);
            println!("Compatible with host: {}", package.supports_host());
            println!("Dependencies: {}", package.dependencies.len());
        }

        Some(Commands::Analyze { repository }) => {
            use opm_core::providers::github::GitHubRepositoryInspector;
            use opm_core::repo_analysis::{
                GitHubRepoSpec, RepositoryInspector, analyze_repository,
            };

            let spec = GitHubRepoSpec::parse(&repository).map_err(|e| {
                audio::invalid();
                anyhow::Error::msg(e)
            })?;
            let caps = terminal::TerminalCaps::detect_stdout();
            let spinner = terminal::Spinner::start(&format!("Analyzing {}", spec.full_name()));
            let inspector = GitHubRepositoryInspector::new().map_err(anyhow::Error::msg)?;
            let snapshot = {
                let _op_ambience = audio::OperationAmbienceGuard::start();
                inspector.inspect(&spec, opm_core::host_os(), opm_core::host_architecture())
            };
            spinner.finish(snapshot.is_ok());

            let snapshot = snapshot.map_err(|e| {
                audio::network_unavailable();
                anyhow::Error::msg(e)
            })?;
            let analysis = analyze_repository(&snapshot);
            println!("{}", terminal::render_repo_analysis(&analysis, &caps));

            if analysis.security_status.is_blocked()
                || analysis.security_status.requires_acknowledgement()
            {
                audio::security_warning();
            } else {
                audio::stage_complete();
            }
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
                    let changelog_markdown = render_changelog_markdown(&changelog)?;
                    let body = format!(
                        "{changelog_markdown}\n\n## Package Artifact\n\nSHA-256: `{}`\n\nThe package manifest and TOML changelog are attached as release assets.",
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
            draft,
            prerelease,
            index_file,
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
            if check && index_file.is_some() {
                bail!("--index-file cannot be updated during --check.");
            }

            run_release(
                check, changelog, output_dir, repository, draft, prerelease, index_file,
            )?;
        }

        Some(Commands::Install {
            repository,
            root,
            upgrade,
            analyze,
            local,
            manifest,
            sha256,
            prebuilt,
            from_repo,
        }) => {
            use opm_core::providers::github::GitHubRepositoryInspector;
            use opm_core::repo_analysis::{
                GitHubRepoSpec, InstallStrategy, RepositoryInspector, analyze_repository,
            };

            let resolved_root = root
                .clone()
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            let options = opm_core::package_manager::InstallOptions { upgrade };

            if local {
                let mut panel =
                    terminal::InstallPanel::new(&repository, config.ui.adaptive_progress_color);
                let result = opm_core::unified_install::install_local_archive(
                    std::path::Path::new(&repository),
                    manifest.as_deref(),
                    sha256.as_deref(),
                    &resolved_root,
                    &options,
                    |event| panel.update(event),
                );
                match result {
                    Ok(()) => {
                        panel.finish_success();
                        return Ok(());
                    }
                    Err(err) => {
                        panel.finish_failure(&err.message);
                        return Err(anyhow::Error::msg(err.message));
                    }
                }
            }

            if from_repo || (!repository.contains('/') && !repository.contains("://")) {
                let mut panel =
                    terminal::InstallPanel::new(&repository, config.ui.adaptive_progress_color);
                let data_dir = opm_core::paths::data_dir();
                let result = opm_core::unified_install::install_from_repository(
                    &repository,
                    None,
                    &resolved_root,
                    &data_dir,
                    &config.repositories.sources,
                    &options,
                    |event| panel.update(event),
                );
                match result {
                    Ok(resolved) => {
                        panel.finish_success();
                        println!(
                            "Installed {} {} from repository '{}' (priority {}).",
                            resolved.package.name,
                            resolved.version.version,
                            resolved.repo_name,
                            resolved.repo_priority
                        );
                        return Ok(());
                    }
                    Err(err) => {
                        panel.finish_failure(&err.message);
                        return Err(anyhow::Error::msg(err.message));
                    }
                }
            }

            if prebuilt {
                let spec = GitHubRepoSpec::parse(&repository).map_err(|e| {
                    audio::invalid();
                    anyhow::Error::msg(e)
                })?;
                let mut panel = terminal::InstallPanel::new(
                    &spec.full_name(),
                    config.ui.adaptive_progress_color,
                );
                let result = opm_core::unified_install::install_github_prebuilt(
                    &spec.full_name(),
                    &resolved_root,
                    &options,
                    |event| panel.update(event),
                );
                match result {
                    Ok(()) => {
                        panel.finish_success();
                        return Ok(());
                    }
                    Err(err) => {
                        panel.finish_failure(&err.message);
                        return Err(anyhow::Error::msg(err.message));
                    }
                }
            }

            let spec = GitHubRepoSpec::parse(&repository).map_err(|e| {
                audio::invalid();
                anyhow::Error::msg(e)
            })?;
            let normalized_repo = spec.full_name();
            let root = resolved_root;

            if analyze {
                let caps = terminal::TerminalCaps::detect_stdout();
                let spinner = terminal::Spinner::start(&format!("Analyzing {}", spec.full_name()));
                let inspector = GitHubRepositoryInspector::new().map_err(anyhow::Error::msg)?;
                let snapshot =
                    inspector.inspect(&spec, opm_core::host_os(), opm_core::host_architecture());
                spinner.finish(snapshot.is_ok());
                let snapshot = snapshot.map_err(|e| {
                    audio::network_unavailable();
                    anyhow::Error::msg(e)
                })?;
                let analysis = analyze_repository(&snapshot);
                println!("{}", terminal::render_repo_analysis(&analysis, &caps));

                if analysis.security_status.is_blocked() {
                    audio::security_warning();
                    bail!("Installation blocked: {}", analysis.suitability_reason);
                }

                if !matches!(
                    analysis.install_strategy,
                    InstallStrategy::OpmNativeRelease { .. }
                ) {
                    bail!(
                        "Cannot auto-install {}: {}",
                        spec.full_name(),
                        analysis.suitability_reason
                    );
                }

                if analysis.requires_acknowledgement && config.install.confirm_warnings {
                    let mut stdin = std::io::stdin().lock();
                    let mut stdout = std::io::stdout();
                    let risk = analysis
                        .warnings
                        .first()
                        .map(String::as_str)
                        .unwrap_or(analysis.security_status.label());
                    let approved = terminal::security_confirmation(
                        &format!("Install {}", spec.full_name()),
                        risk,
                        "Proceed only if you understand and accept the reported maintenance/security status.",
                        &mut stdin,
                        &mut stdout,
                    )?;
                    if !approved {
                        println!("Installation cancelled.");
                        return Ok(());
                    }
                }
            }

            let mut panel =
                terminal::InstallPanel::new(&normalized_repo, config.ui.adaptive_progress_color);

            let options = opm_core::package_manager::InstallOptions { upgrade };
            let result = opm_core::package_manager::install_github_with_options(
                &normalized_repo,
                &root,
                &options,
                |event| panel.update(event),
            );

            match result {
                Ok(()) => panel.finish_success(),
                Err(error) => {
                    if error.critical {
                        panel.finish_critical_failure(
                            error.code,
                            &error.message,
                            error.recovery.as_deref().unwrap_or(
                                "Rollback could not be confirmed. Inspect the installation root before retrying."
                            ),
                        );
                    } else if matches!(
                        error.code,
                        opm_core::error::ErrorCode::InvalidManifest
                            | opm_core::error::ErrorCode::PackageNotFound
                    ) && !analyze
                    {
                        panel.finish_failure(&error.message);
                        // Automatically investigate ordinary GitHub repositories when no OPM release is present.
                        eprintln!(
                            "\nInvestigating {normalized_repo} as a general GitHub repository..."
                        );
                        if let Ok(inspector) = GitHubRepositoryInspector::new() {
                            if let Ok(snapshot) = inspector.inspect(
                                &spec,
                                opm_core::host_os(),
                                opm_core::host_architecture(),
                            ) {
                                let analysis = analyze_repository(&snapshot);
                                let caps = terminal::TerminalCaps::detect_stdout();
                                println!("{}", terminal::render_repo_analysis(&analysis, &caps));
                            }
                        }
                    } else {
                        panel.finish_failure(&error.message);
                    }
                    return Err(anyhow::Error::msg(error.message));
                }
            }
        }

        Some(Commands::List { root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            opm_core::package_manager::list_installed(&root).map_err(anyhow::Error::msg)?;
        }

        Some(Commands::Info { name, root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            let info = opm_core::package_manager::package_info(&name, &root).map_err(|e| {
                audio::missing();
                anyhow::Error::msg(e)
            })?;
            println!("Package: {}", info.record.name);
            println!("Version: {}", info.record.version);
            println!("Source: {}", info.record.source);
            if let Some(src_ref) = &info.record.source_reference {
                println!("Reference: {src_ref}");
            }
            if let Some(asset) = &info.record.release_asset {
                println!("Asset: {asset}");
            }
            if let Some(sha) = &info.record.sha256 {
                println!("SHA-256: {sha}");
            }
            println!("Installed at: {}", info.record.installed_at);
            println!(
                "Receipt: {}",
                if info.receipt_present {
                    "present"
                } else {
                    "missing"
                }
            );
            println!("Owned files: {}", info.owned_files.len());
            if !info.dependencies.is_empty() {
                println!("Dependencies:");
                for (dep, req, kind) in &info.dependencies {
                    println!("  - {dep} ({req}, {kind})");
                }
            }
            if !info.required_by.is_empty() {
                println!("Required by: {}", info.required_by.join(", "));
            }
        }

        Some(Commands::Verify { name, root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            let report =
                opm_core::package_manager::verify_installed(&name, &root).map_err(|e| {
                    audio::missing();
                    anyhow::Error::msg(e)
                })?;
            println!(
                "Package: {} {} (checked {} file(s), {} OK, receipt: {})",
                report.name,
                report.version,
                report.checked_files,
                report.ok_files,
                if report.receipt_present {
                    "present"
                } else {
                    "missing"
                }
            );
            if !report.missing_files.is_empty() {
                println!("Missing files: {}", report.missing_files.join(", "));
            }
            if !report.modified_files.is_empty() {
                println!("Modified files: {}", report.modified_files.join(", "));
            }
            if !report.symlink_violations.is_empty() {
                println!(
                    "Unexpected symlinks: {}",
                    report.symlink_violations.join(", ")
                );
            }
            if !report.is_ok() {
                audio::failure();
                bail!("Verification failed for {name}.");
            }
            println!("Verification passed.");
            audio::stage_complete();
        }

        Some(Commands::Remove { name, root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            let mut panel = terminal::UninstallPanel::new(&name);

            let result =
                opm_core::package_manager::remove_package_with_progress(&name, &root, |event| {
                    panel.update(event)
                });

            match result {
                Ok(summary) => {
                    panel.finish_success();
                    if !summary.cleanup_candidates.is_empty() {
                        println!(
                            "Unused automatic dependencies you may remove: {}",
                            summary.cleanup_candidates.join(", ")
                        );
                    }
                }
                Err(error) => {
                    panel.finish_failure(&error);
                    return Err(anyhow::Error::msg(error));
                }
            }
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

        Some(Commands::Sys { command }) => {
            run_sys_command(command, &config)?;
        }

        Some(Commands::Tui { root }) => {
            if !config.tui.enabled {
                bail!(
                    "OPM TUI is disabled in configuration ([tui] enabled = false). Enable it to launch `opm tui`."
                );
            }
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            let cfg_path = tui::default_config_path(config_override_path.as_deref());
            tui::run_tui(config, cfg_path, root, cli.no_audio)?;
        }

        Some(Commands::Doctor { root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            let cfg_path = tui::default_config_path(config_override_path.as_deref());
            diagnostics_cmd::cmd_doctor(&config, Some(&cfg_path), &root)?;
        }

        Some(Commands::Audit { root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            diagnostics_cmd::cmd_audit(&root)?;
        }

        Some(Commands::Repair { root, yes }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            diagnostics_cmd::cmd_repair(&root, yes)?;
        }

        Some(Commands::Cache { root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            diagnostics_cmd::cmd_cache(&root)?;
        }

        Some(Commands::Clean { root, yes }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            diagnostics_cmd::cmd_clean(&root, yes)?;
        }

        Some(Commands::Logs { limit, latest }) => {
            diagnostics_cmd::cmd_logs(limit, latest)?;
        }

        Some(Commands::Github { command }) => {
            ecosystem_cmd::run_github(command)?;
        }

        Some(Commands::Repo { command }) => {
            let cfg_path = tui::default_config_path(config_override_path.as_deref());
            let mut mutable_config = config;
            ecosystem_cmd::run_repo(command, &mut mutable_config, &cfg_path)?;
        }

        Some(Commands::Sysinfo { root }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            diagnostics_cmd::cmd_sysinfo(&config, &root)?;
        }

        Some(Commands::Rollback) => {
            diagnostics_cmd::cmd_rollback()?;
        }

        Some(Commands::Upgrade { root, check, yes }) => {
            let root = root
                .or_else(|| config.install.default_root.as_deref().map(PathBuf::from))
                .unwrap_or_else(default_package_root);
            diagnostics_cmd::cmd_upgrade(&config, &root, check, yes)?;
        }

        Some(Commands::Ide { command }) => {
            let root = config
                .install
                .default_root
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(default_package_root);
            ide_tui::dispatch_ide(command, config, root, cli.no_audio)?;
        }

        None => {
            let caps = terminal::TerminalCaps::detect_stdout();
            println!(
                "{}",
                startup::render_cli_banner(env!("CARGO_PKG_VERSION"), "", &caps)
            );
            println!("Personality: {}", personality);
            println!("Interface: {}", config.interface.default_mode);
            println!();
            println!("Try 'opm --help', 'opm sys', or 'opm tui'.");
        }
    }

    Ok(())
}

fn run_sys_command(command: Option<SysCommands>, config: &OpmConfig) -> Result<()> {
    use opm_core::sys_pm::{
        RealCommandRunner, SysErrorKind, SystemEnvironment, SystemOperation, build_execution_plan,
        detect_backend, execute_plan,
    };

    let caps = terminal::TerminalCaps::detect_stdout();
    let env = SystemEnvironment::detect_live();
    let detected = detect_backend(&env, &config.sys);

    let Some(cmd) = command else {
        println!(
            "{}",
            terminal::render_sys_status(
                &env,
                detected.as_ref(),
                &config.sys.backend,
                &config.sys.privilege_helper,
                &caps
            )
        );
        if let Err(err) = detected {
            audio::missing();
            bail!("{}", err);
        }
        return Ok(());
    };

    let backend = detected.map_err(|err| {
        audio::missing();
        anyhow::Error::msg(err.to_string())
    })?;

    let (op, package, yes) = match cmd {
        SysCommands::Search { package } => (SystemOperation::Search, Some(package), true),
        SysCommands::Info { package } => (SystemOperation::Info, Some(package), true),
        SysCommands::Install { package, yes } => (SystemOperation::Install, Some(package), yes),
        SysCommands::Remove { package, yes } => (SystemOperation::Remove, Some(package), yes),
        SysCommands::Update { yes } => (SystemOperation::Update, None, yes),
        SysCommands::Upgrade { yes } => (SystemOperation::Upgrade, None, yes),
        SysCommands::List => (SystemOperation::List, None, true),
        SysCommands::Clean { yes } => (SystemOperation::Clean, None, yes),
    };

    let plan = build_execution_plan(backend, op, package.as_deref(), &env, &config.sys).map_err(
        |err| {
            match err.kind {
                SysErrorKind::InvalidPackageName => audio::invalid(),
                SysErrorKind::PrivilegeEscalationMissing => audio::security_warning(),
                _ => audio::failure(),
            }
            anyhow::Error::msg(err.to_string())
        },
    )?;

    if op.is_mutating() {
        println!("{}", terminal::render_sys_plan(&plan, &caps));

        if !yes {
            let mut stdin = std::io::stdin().lock();
            let mut stdout = std::io::stdout();
            let approved = if plan.destructive || plan.needs_privileges {
                let risk = if plan.destructive {
                    format!(
                        "Will modify or remove native system packages/cache via {}.",
                        plan.backend.kind.display_name()
                    )
                } else {
                    format!(
                        "Requests elevated privileges to run `{}`.",
                        plan.display_command()
                    )
                };
                terminal::security_confirmation(
                    &format!("opm sys {}", op.label()),
                    &risk,
                    "Changes are executed directly by the host's native package manager.",
                    &mut stdin,
                    &mut stdout,
                )
                .context("Failed to read confirmation input")?
            } else {
                terminal::prompt_confirmation(
                    "\nProceed with native system operation? [Y/n] ",
                    true,
                    &mut stdin,
                    &mut stdout,
                )
                .context("Failed to read confirmation input")?
            };

            if !approved {
                println!("Operation cancelled.");
                return Ok(());
            }
        }
    }

    let runner = RealCommandRunner;
    let exec_result = if op.is_mutating() {
        let _op_ambience = audio::OperationAmbienceGuard::start();
        execute_plan(&plan, &runner)
    } else {
        execute_plan(&plan, &runner)
    };
    match exec_result {
        Ok(res) => {
            if op.is_read_only() {
                if !res.stdout.is_empty() {
                    print!("{}", res.stdout);
                }
                if !res.stderr.is_empty() {
                    eprint!("{}", res.stderr);
                }
            }
            if op.is_mutating() {
                audio::stage_complete();
            }
            Ok(())
        }
        Err(err) => {
            if let Some(native) = &err.native_output {
                if op.is_read_only() {
                    eprintln!("{native}");
                }
            }
            match err.kind {
                SysErrorKind::MissingPackage | SysErrorKind::MissingRepository => audio::missing(),
                SysErrorKind::NetworkFailure => audio::network_unavailable(),
                SysErrorKind::PermissionDenied | SysErrorKind::PrivilegeEscalationMissing => {
                    audio::security_warning()
                }
                SysErrorKind::InvalidPackageName => audio::invalid(),
                _ => audio::failure(),
            }
            eprintln!("{err}");
            bail!("System package operation failed ({}).", err.kind.label());
        }
    }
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
        assert!(Cli::try_parse_from(["opm", "sys"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "search", "ripgrep"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "info", "curl"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "install", "jq", "--yes"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "remove", "jq"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "update"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "upgrade"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "list"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "sys", "clean"]).is_ok());
        assert!(Cli::try_parse_from(["opm", "tui"]).is_ok());
    }

    #[test]
    fn yes_flag_never_downgrades_newer_installed_version() {
        let source = fake_host_source("0.1.12", true);
        let installed = Cell::new(false);
        let mut prompt_out = Vec::new();

        run_self_update_flow(
            &source,
            "0.1.13",
            SelfUpdateMode::Yes,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new("y\n"),
            &mut prompt_out,
            |_, _, _| {
                installed.set(true);
                Ok(("f".repeat(64), 0.1))
            },
        )
        .unwrap();

        assert!(
            !installed.get(),
            "--yes must never downgrade a newer installed version"
        );
        assert!(prompt_out.is_empty());

        // Also confirm v0.1.11 sees v0.1.12 as an update with --yes.
        run_self_update_flow(
            &source,
            "0.1.11",
            SelfUpdateMode::Yes,
            &terminal::TerminalCaps::plain(62),
            &mut Cursor::new(""),
            &mut prompt_out,
            |_, _, ver| {
                assert_eq!(ver, "0.1.12");
                installed.set(true);
                Ok(("f".repeat(64), 0.1))
            },
        )
        .unwrap();
        assert!(installed.get());
    }
}
