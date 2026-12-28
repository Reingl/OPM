//! CLI handlers for `opm github` (Phase 3) and `opm repo` (Phase 4).

use crate::audio;
use crate::terminal::{self, TerminalCaps};
use crate::tui;
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use opm_config::{OpmConfig, RepositorySourceConfig};
use opm_core::github_search::{ClassifiedKind, GitHubSearchClient, RankedRepository, SearchFilter};
use opm_core::providers::github::GitHubRepositoryInspector;
use opm_core::repo_analysis::{GitHubRepoSpec, RepositoryInspector, analyze_repository};
use opm_core::repository::{
    cached_index_path_checked, cached_index_synced_path_checked, fetch_index, inspect_cached_index,
    save_cached_index, search_indexes, validate_repository_name,
};
use std::fs;
use std::path::Path;

#[derive(Subcommand)]
pub enum GithubCommands {
    /// Discover public GitHub repositories using natural-language queries
    Search {
        /// Search description or keywords
        query: String,
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        topic: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        has_releases: bool,
        #[arg(long)]
        include_archived: bool,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },

    /// Inspect and classify a GitHub repository in detail
    Info {
        /// OWNER/REPOSITORY or https://github.com/OWNER/REPOSITORY
        repository: String,
    },

    /// Refine the most recent GitHub search while preserving previous filters
    Refine {
        /// Refinement instruction (e.g. "in rust with releases for android limit:5")
        refinement: String,
    },
}

#[derive(Subcommand)]
pub enum RepoCommands {
    /// List configured binary repositories and sync status
    List,

    /// Add a repository source to OPM configuration
    Add {
        name: String,
        url: String,
        #[arg(long, default_value_t = 50)]
        priority: u32,
        #[arg(long, default_value = "custom")]
        kind: String,
        #[arg(long = "mirror")]
        mirrors: Vec<String>,
    },

    /// Remove a configured repository source
    Remove { name: String },

    /// Synchronize and cache repository indexes
    Sync {
        /// Optional specific repository name (syncs all enabled when omitted)
        name: Option<String>,
    },

    /// Search packages across cached repository indexes
    Search { query: String },

    /// Verify cached repository index integrity and staleness
    Verify {
        /// Optional specific repository name
        name: Option<String>,
    },
}

pub fn run_github(command: GithubCommands) -> Result<()> {
    let state_path = opm_core::paths::data_dir().join("github-search-state.toml");
    let os = opm_core::host_os();
    let arch = opm_core::host_architecture();

    match command {
        GithubCommands::Search {
            query,
            language,
            topic,
            category,
            has_releases,
            include_archived,
            limit,
        } => {
            let mut filter = SearchFilter::from_natural_language(&query);
            if let Some(l) = language {
                filter.language = Some(l);
            }
            if let Some(t) = topic {
                filter.topic = Some(t);
            }
            if let Some(cat) = category {
                filter.category = Some(
                    ClassifiedKind::from_name(&cat)
                        .ok_or_else(|| anyhow::anyhow!("Unknown category '{cat}'"))?,
                );
            }
            if has_releases {
                filter.has_releases = true;
            }
            if include_archived {
                filter.exclude_archived = false;
            }
            filter.limit = limit.clamp(1, 30);

            execute_search(&filter, &state_path, os, arch)
        }

        GithubCommands::Refine { refinement } => {
            let previous = SearchFilter::load(&state_path).map_err(anyhow::Error::msg)?;
            let next = previous.refine(&refinement);
            println!("Refined query: {}", next.to_github_query());
            execute_search(&next, &state_path, os, arch)
        }

        GithubCommands::Info { repository } => {
            let spec = GitHubRepoSpec::parse(&repository).map_err(|e| {
                audio::invalid();
                anyhow::Error::msg(e)
            })?;
            let caps = TerminalCaps::detect_stdout();
            let spinner = terminal::Spinner::start(&format!("Inspecting {}", spec.full_name()));
            let inspector = GitHubRepositoryInspector::new().map_err(anyhow::Error::msg)?;
            let snapshot = {
                let _op = audio::OperationAmbienceGuard::start();
                inspector.inspect(&spec, os, arch)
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
            Ok(())
        }
    }
}

fn execute_search(filter: &SearchFilter, state_path: &Path, os: &str, arch: &str) -> Result<()> {
    let spinner = terminal::Spinner::start("Searching GitHub repositories");
    let client = GitHubSearchClient::new().map_err(anyhow::Error::msg)?;
    let results = {
        let _op = audio::OperationAmbienceGuard::start();
        client.search(filter, os, arch)
    };
    spinner.finish(results.is_ok());

    let results = results.map_err(|e| {
        audio::network_unavailable();
        anyhow::Error::msg(e)
    })?;

    if let Err(err) = filter.save(state_path) {
        eprintln!("Warning: could not persist search context: {err}");
    }

    if results.is_empty() {
        println!(
            "No matching repositories found for query: {}",
            filter.to_github_query()
        );
        return Ok(());
    }

    render_search_results(&results);
    audio::stage_complete();
    println!(
        "\nTip: refine with `opm github refine \"in rust with releases\"` or inspect with `opm github info OWNER/REPO`."
    );
    Ok(())
}

fn render_search_results(results: &[RankedRepository]) {
    println!("Found {} ranked repository match(es):\n", results.len());
    for (idx, r) in results.iter().enumerate() {
        let badge = if r.has_compatible_asset {
            "[COMPATIBLE BINARY]"
        } else if r.installable {
            "[INSTALLABLE]"
        } else {
            "[NON-SOFTWARE]"
        };
        println!(
            "{}. {}  {}  score={}  stars={}",
            idx + 1,
            r.full_name,
            badge,
            r.score,
            r.stars
        );
        println!(
            "   Kind: {} | Lang: {} | Latest: {}",
            r.kind.label(),
            r.language.as_deref().unwrap_or("n/a"),
            r.latest_tag.as_deref().unwrap_or("none")
        );
        if let Some(desc) = &r.description {
            println!("   {desc}");
        }
        if !r.reasons.is_empty() {
            println!("   Why: {}", r.reasons.join("; "));
        }
        if !r.risks.is_empty() {
            println!("   Risks: {}", r.risks.join("; "));
        }
    }
}

pub fn run_repo(command: RepoCommands, config: &mut OpmConfig, config_path: &Path) -> Result<()> {
    let data_dir = opm_core::paths::data_dir();
    let os = opm_core::host_os();
    let arch = opm_core::host_architecture();

    match command {
        RepoCommands::List => {
            if config.repositories.sources.is_empty() {
                println!("No binary repositories configured (direct GitHub mode active).");
                println!("Add one with: opm repo add official https://.../opm-index.toml");
                return Ok(());
            }
            for src in &config.repositories.sources {
                let info = inspect_cached_index(&data_dir, src);
                let state = if let Some(err) = &info.error {
                    format!("unsynced ({err})")
                } else if info.stale {
                    format!("stale ({} pkg)", info.package_count)
                } else {
                    format!("fresh ({} pkg)", info.package_count)
                };
                println!(
                    "- {} [priority={}, kind={}, enabled={}, {}]\n  URL: {}",
                    src.name, src.priority, src.kind, src.enabled, state, src.url
                );
            }
            Ok(())
        }

        RepoCommands::Add {
            name,
            url,
            priority,
            kind,
            mirrors,
        } => {
            validate_repository_name(&name).map_err(anyhow::Error::msg)?;
            if !url.starts_with("https://") {
                bail!("Repository URL must use HTTPS.");
            }
            for m in &mirrors {
                if !m.starts_with("https://") {
                    bail!("Mirror URL must use HTTPS: {m}");
                }
            }
            if config.repositories.sources.iter().any(|s| s.name == name) {
                bail!("Repository '{name}' already exists.");
            }
            config.repositories.sources.push(RepositorySourceConfig {
                name: name.clone(),
                url,
                kind,
                priority,
                enabled: true,
                mirrors,
            });
            persist_config(config, config_path)?;
            println!("Added repository '{name}'. Run `opm repo sync {name}` to fetch its index.");
            Ok(())
        }

        RepoCommands::Remove { name } => {
            validate_repository_name(&name).map_err(anyhow::Error::msg)?;
            let before = config.repositories.sources.len();
            config.repositories.sources.retain(|s| s.name != name);
            if config.repositories.sources.len() == before {
                bail!("Repository '{name}' not found.");
            }
            persist_config(config, config_path)?;
            if let Ok(cache_file) = cached_index_path_checked(&data_dir, &name) {
                let _ = fs::remove_file(cache_file);
            }
            if let Ok(synced_file) = cached_index_synced_path_checked(&data_dir, &name) {
                let _ = fs::remove_file(synced_file);
            }
            println!("Removed repository '{name}'.");
            Ok(())
        }

        RepoCommands::Sync { name } => {
            if let Some(ref n) = name {
                validate_repository_name(n).map_err(anyhow::Error::msg)?;
            }
            let targets: Vec<RepositorySourceConfig> = config
                .repositories
                .sources
                .iter()
                .filter(|s| s.enabled && name.as_deref().is_none_or(|n| s.name == n))
                .cloned()
                .collect();
            if targets.is_empty() {
                bail!("No matching enabled repositories to sync.");
            }
            let mut failures = Vec::new();
            for src in targets {
                print!("Syncing {}... ", src.name);
                match fetch_index(&src) {
                    Ok(idx) => {
                        save_cached_index(&data_dir, &src.name, &idx)
                            .map_err(anyhow::Error::msg)?;
                        println!("OK ({} package(s)).", idx.packages.len());
                    }
                    Err(err) => {
                        println!("FAILED.");
                        eprintln!("  {err}");
                        failures.push(src.name);
                    }
                }
            }
            if !failures.is_empty() {
                audio::network_unavailable();
                bail!("Failed to sync: {}", failures.join(", "));
            }
            audio::stage_complete();
            Ok(())
        }

        RepoCommands::Search { query } => {
            let hits = search_indexes(&data_dir, &config.repositories.sources, &query, os, arch);
            if hits.is_empty() {
                println!("No repository packages matched '{query}'.");
                return Ok(());
            }
            for hit in hits {
                let compat = if hit.compatible {
                    "compatible"
                } else {
                    "no artifact for host"
                };
                println!(
                    "- {} {} [repo={}, prio={}, {}]{}",
                    hit.name,
                    hit.latest_version,
                    hit.repo_name,
                    hit.priority,
                    compat,
                    hit.description
                        .as_deref()
                        .map(|d| format!("\n  {d}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }

        RepoCommands::Verify { name } => {
            if let Some(ref n) = name {
                validate_repository_name(n).map_err(anyhow::Error::msg)?;
            }
            let targets: Vec<&RepositorySourceConfig> = config
                .repositories
                .sources
                .iter()
                .filter(|s| name.as_deref().is_none_or(|n| s.name == n))
                .collect();
            if targets.is_empty() {
                println!("No repositories configured to verify.");
                return Ok(());
            }
            let mut had_err = false;
            for src in targets {
                let info = inspect_cached_index(&data_dir, src);
                if let Some(err) = info.error {
                    println!("[FAIL] {}: {err}", src.name);
                    had_err = true;
                } else if info.stale {
                    println!(
                        "[WARN] {}: stale cache ({} package(s))",
                        src.name, info.package_count
                    );
                } else {
                    println!(
                        "[OK]   {}: valid ({} package(s))",
                        src.name, info.package_count
                    );
                }
            }
            if had_err {
                bail!("One or more repository indexes failed verification.");
            }
            Ok(())
        }
    }
}

fn persist_config(config: &OpmConfig, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Cannot create {}", parent.display()))?;
    }
    let content = tui::serialize_config(config).map_err(anyhow::Error::msg)?;
    fs::write(path, content).with_context(|| format!("Cannot write {}", path.display()))
}
