//! Official OPM Binary Repository (`opm-index.toml`) schema, validation,
//! caching, mirror fallback, search, dependency-aware resolution, and publishing helpers.
//!
//! Designed primarily for GitHub-backed repositories while keeping provider URLs generic.

use crate::download::{build_secure_http_client, validate_https_url};
use opm_config::RepositorySourceConfig;
use reqwest::Url;
use reqwest::blocking::Client;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const INDEX_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_INDEX_TTL_SECS: u64 = 24 * 60 * 60;
pub const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;
pub const INDEX_FILENAME: &str = "opm-index.toml";

/// Root `opm-index.toml` document.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepositoryIndex {
    pub format_version: u32,
    pub repository: IndexMetadata,
    #[serde(default)]
    pub packages: Vec<IndexPackageEntry>,
}

/// Metadata describing a repository index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexMetadata {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub provider: String,
    pub url: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub ttl_seconds: u64,
    #[serde(default)]
    pub mirrors: Vec<String>,
}

/// Package record inside `opm-index.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexPackageEntry {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub versions: Vec<IndexPackageVersion>,
}

/// Specific published version of a package in a repository index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexPackageVersion {
    pub version: String,
    #[serde(default)]
    pub yanked: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub runtime_dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub optional_dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub build_dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub required_assets: Vec<String>,
    #[serde(default)]
    pub manifest_url: Option<String>,
    #[serde(default)]
    pub manifest_sha256: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<IndexArtifact>,
}

/// Platform-specific precompiled artifact metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexArtifact {
    pub os: String,
    pub arch: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub compatible_opm: Option<String>,
}

/// Resolved match from one or more configured repositories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIndexPackage {
    pub repo_name: String,
    pub repo_priority: u32,
    pub repo_trust: String,
    pub package: IndexPackageEntry,
    pub version: IndexPackageVersion,
    pub artifact: IndexArtifact,
}

/// Search hit returned by `search_indexes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSearchHit {
    pub repo_name: String,
    pub priority: u32,
    pub name: String,
    pub latest_version: String,
    pub description: Option<String>,
    pub compatible: bool,
    pub artifact_filename: Option<String>,
}

/// Cache entry status for diagnostics and `opm repo verify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedIndexInfo {
    pub repo_name: String,
    pub cache_path: PathBuf,
    pub synced_at_unix: Option<u64>,
    pub stale: bool,
    pub package_count: usize,
    pub error: Option<String>,
}

impl RepositoryIndex {
    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != INDEX_FORMAT_VERSION {
            return Err(format!(
                "Unsupported repository index format version: {}",
                self.format_version
            ));
        }
        validate_safe_name(&self.repository.name, "repository name")?;
        if self.repository.provider.trim().is_empty() {
            return Err("Repository provider cannot be empty".into());
        }
        let repo_url = Url::parse(&self.repository.url)
            .map_err(|e| format!("Invalid repository URL '{}': {e}", self.repository.url))?;
        validate_https_url(&repo_url)?;
        for mirror in &self.repository.mirrors {
            let m =
                Url::parse(mirror).map_err(|e| format!("Invalid mirror URL '{mirror}': {e}"))?;
            validate_https_url(&m)?;
        }

        let mut pkg_names = BTreeSet::new();
        for pkg in &self.packages {
            validate_safe_name(&pkg.name, "package name")?;
            if !pkg_names.insert(&pkg.name) {
                return Err(format!(
                    "Duplicate package '{}' in repository index",
                    pkg.name
                ));
            }
            let mut seen_versions = BTreeSet::new();
            for ver in &pkg.versions {
                Version::parse(&ver.version)
                    .map_err(|_| format!("Invalid version '{}' for '{}'", ver.version, pkg.name))?;
                if !seen_versions.insert(&ver.version) {
                    return Err(format!(
                        "Duplicate version '{}' for package '{}'",
                        ver.version, pkg.name
                    ));
                }
                for (dep, req) in ver
                    .runtime_dependencies
                    .iter()
                    .chain(ver.optional_dependencies.iter())
                    .chain(ver.build_dependencies.iter())
                {
                    validate_safe_name(dep, "dependency name")?;
                    VersionReq::parse(req).map_err(|_| {
                        format!(
                            "Invalid dependency version req '{req}' for '{dep}' in {} {}",
                            pkg.name, ver.version
                        )
                    })?;
                }
                if let Some(murl) = &ver.manifest_url {
                    let parsed = Url::parse(murl)
                        .map_err(|e| format!("Invalid manifest_url '{murl}': {e}"))?;
                    validate_https_url(&parsed)?;
                }
                if let Some(msha) = &ver.manifest_sha256 {
                    if !is_valid_sha256(msha) {
                        return Err(format!(
                            "Invalid manifest_sha256 for {} {}",
                            pkg.name, ver.version
                        ));
                    }
                }
                for art in &ver.artifacts {
                    if art.os.trim().is_empty() || art.arch.trim().is_empty() {
                        return Err(format!(
                            "Artifact OS/arch cannot be empty for {} {}",
                            pkg.name, ver.version
                        ));
                    }
                    if art.filename.trim().is_empty()
                        || art.filename.contains('/')
                        || art.filename.contains("..")
                    {
                        return Err(format!("Unsafe artifact filename '{}'", art.filename));
                    }
                    let u = Url::parse(&art.url)
                        .map_err(|e| format!("Invalid artifact URL '{}': {e}", art.url))?;
                    validate_https_url(&u)?;
                    for mirror in &art.mirrors {
                        let mu = Url::parse(mirror)
                            .map_err(|e| format!("Invalid artifact mirror URL '{mirror}': {e}"))?;
                        validate_https_url(&mu)?;
                    }
                    if !is_valid_sha256(&art.sha256) {
                        return Err(format!(
                            "Invalid SHA-256 for artifact {} in {} {}",
                            art.filename, pkg.name, ver.version
                        ));
                    }
                    if art.size == 0 {
                        return Err(format!("Artifact size cannot be zero for {}", art.filename));
                    }
                    if let Some(compat) = &art.compatible_opm {
                        VersionReq::parse(compat).map_err(|_| {
                            format!("Invalid compatible_opm '{compat}' for {}", art.filename)
                        })?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn from_toml(content: &str) -> Result<Self, String> {
        let index: Self =
            toml::from_str(content).map_err(|e| format!("Invalid index TOML: {e}"))?;
        index.validate()?;
        Ok(index)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    /// Insert or update a package version/artifact entry deterministically (used by release publishing).
    pub fn upsert_artifact(
        &mut self,
        package_name: &str,
        description: Option<&str>,
        license: Option<&str>,
        source_repo: Option<&str>,
        version_str: &str,
        artifact: IndexArtifact,
        runtime_dependencies: BTreeMap<String, String>,
        required_assets: Vec<String>,
    ) -> Result<(), String> {
        validate_safe_name(package_name, "package name")?;
        Version::parse(version_str).map_err(|_| format!("Invalid version '{version_str}'"))?;

        let pkg = if let Some(existing) = self.packages.iter_mut().find(|p| p.name == package_name)
        {
            if let Some(d) = description {
                existing.description = Some(d.to_string());
            }
            if let Some(l) = license {
                existing.license = Some(l.to_string());
            }
            if let Some(r) = source_repo {
                existing.repository = Some(r.to_string());
            }
            existing
        } else {
            self.packages.push(IndexPackageEntry {
                name: package_name.to_string(),
                description: description.map(str::to_string),
                homepage: None,
                license: license.map(str::to_string),
                repository: source_repo.map(str::to_string),
                versions: Vec::new(),
            });
            self.packages.last_mut().unwrap()
        };

        let ver = if let Some(existing) = pkg.versions.iter_mut().find(|v| v.version == version_str)
        {
            existing
        } else {
            pkg.versions.push(IndexPackageVersion {
                version: version_str.to_string(),
                yanked: false,
                published_at: Some(now_unix_string()),
                runtime_dependencies,
                optional_dependencies: BTreeMap::new(),
                build_dependencies: BTreeMap::new(),
                required_assets,
                manifest_url: None,
                manifest_sha256: None,
                artifacts: Vec::new(),
            });
            pkg.versions.last_mut().unwrap()
        };

        if let Some(existing_art) = ver
            .artifacts
            .iter_mut()
            .find(|a| a.os == artifact.os && a.arch == artifact.arch)
        {
            *existing_art = artifact;
        } else {
            ver.artifacts.push(artifact);
        }

        ver.artifacts
            .sort_by(|a, b| (&a.os, &a.arch).cmp(&(&b.os, &b.arch)));
        pkg.versions.sort_by(|a, b| {
            let va = Version::parse(&a.version).ok();
            let vb = Version::parse(&b.version).ok();
            vb.cmp(&va)
        });
        self.packages.sort_by(|a, b| a.name.cmp(&b.name));
        self.repository.updated_at = now_unix_string();
        self.validate()
    }
}

/// Validate that a repository name contains only safe lowercase ASCII slug characters.
pub fn validate_repository_name(name: &str) -> Result<(), String> {
    validate_safe_name(name, "repository name")
}

/// Directory storing cached repository indexes and sync timestamps.
pub fn repo_cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("repositories")
}

/// Cache path for a validated repository index name.
pub fn cached_index_path_checked(data_dir: &Path, repo_name: &str) -> Result<PathBuf, String> {
    validate_repository_name(repo_name)?;
    Ok(repo_cache_dir(data_dir).join(format!("{repo_name}.toml")))
}

/// Cache sync timestamp sidecar path for a validated repository name.
pub fn cached_index_synced_path_checked(
    data_dir: &Path,
    repo_name: &str,
) -> Result<PathBuf, String> {
    validate_repository_name(repo_name)?;
    Ok(repo_cache_dir(data_dir).join(format!("{repo_name}.synced")))
}

/// Cache path for a named repository index (returns validated path or safe fallback if invalid).
pub fn cached_index_path(data_dir: &Path, repo_name: &str) -> PathBuf {
    cached_index_path_checked(data_dir, repo_name)
        .unwrap_or_else(|_| repo_cache_dir(data_dir).join("__invalid_repo__.toml"))
}

/// Fetch and validate an index using an HTTPS-only client with mirror fallback.
pub fn fetch_index(source: &RepositorySourceConfig) -> Result<RepositoryIndex, String> {
    let client = build_secure_http_client(Duration::from_secs(30))?;
    fetch_index_with_client(&client, source, validate_https_url)
}

/// Fetch and validate an index using a provided client and URL validator (mockable for tests).
pub fn fetch_index_with_client<V>(
    client: &Client,
    source: &RepositorySourceConfig,
    validate_url: V,
) -> Result<RepositoryIndex, String>
where
    V: Fn(&Url) -> Result<(), String>,
{
    let mut urls = vec![source.url.as_str()];
    for mirror in &source.mirrors {
        urls.push(mirror.as_str());
    }

    let mut errors = Vec::new();
    for raw_url in urls {
        let parsed = match Url::parse(raw_url) {
            Ok(u) => u,
            Err(e) => {
                errors.push(format!("{raw_url}: invalid URL ({e})"));
                continue;
            }
        };
        if let Err(e) = validate_url(&parsed) {
            errors.push(format!("{raw_url}: {e}"));
            continue;
        }
        let resp = match client.get(parsed).send() {
            Ok(r) => r,
            Err(e) => {
                errors.push(format!("{raw_url}: request failed ({e})"));
                continue;
            }
        };
        if let Err(e) = validate_url(resp.url()) {
            errors.push(format!("{raw_url}: redirect rejected ({e})"));
            continue;
        }
        if !resp.status().is_success() {
            errors.push(format!("{raw_url}: HTTP {}", resp.status()));
            continue;
        }
        let mut bytes = Vec::new();
        if let Err(e) = resp
            .take((MAX_INDEX_BYTES as u64) + 1)
            .read_to_end(&mut bytes)
        {
            errors.push(format!("{raw_url}: read failed ({e})"));
            continue;
        }
        if bytes.len() > MAX_INDEX_BYTES {
            errors.push(format!("{raw_url}: index exceeds size limit"));
            continue;
        }
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => {
                errors.push(format!("{raw_url}: index is not valid UTF-8"));
                continue;
            }
        };
        match RepositoryIndex::from_toml(&text) {
            Ok(idx) => return Ok(idx),
            Err(e) => errors.push(format!("{raw_url}: {e}")),
        }
    }

    Err(format!(
        "Failed to fetch valid index for repository '{}': {}",
        source.name,
        errors.join(" | ")
    ))
}

/// Atomically persist a validated repository index in `data_dir/repositories/`.
pub fn save_cached_index(
    data_dir: &Path,
    repo_name: &str,
    index: &RepositoryIndex,
) -> Result<PathBuf, String> {
    validate_safe_name(repo_name, "repository name")?;
    let content = index.to_toml()?;
    let dir = repo_cache_dir(data_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create repo cache dir: {e}"))?;
    let path = dir.join(format!("{repo_name}.toml"));
    let tmp = dir.join(format!(".{repo_name}.{}.tmp", std::process::id()));
    fs::write(&tmp, content).map_err(|e| format!("Cannot write temp index: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Cannot finalize cached index: {e}")
    })?;
    let meta_path = dir.join(format!("{repo_name}.synced"));
    let _ = fs::write(meta_path, now_unix().to_string());
    Ok(path)
}

/// Load a cached index for `repo_name`.
pub fn load_cached_index(data_dir: &Path, repo_name: &str) -> Result<RepositoryIndex, String> {
    let path = cached_index_path_checked(data_dir, repo_name)?;
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Cached index unavailable for '{repo_name}': {e}"))?;
    RepositoryIndex::from_toml(&content)
}

/// Inspect cached index metadata and staleness for diagnostics.
pub fn inspect_cached_index(data_dir: &Path, source: &RepositorySourceConfig) -> CachedIndexInfo {
    let path = match cached_index_path_checked(data_dir, &source.name) {
        Ok(p) => p,
        Err(err) => {
            return CachedIndexInfo {
                repo_name: source.name.clone(),
                cache_path: repo_cache_dir(data_dir),
                synced_at_unix: None,
                stale: true,
                package_count: 0,
                error: Some(err),
            };
        }
    };
    let synced_at = cached_index_synced_path_checked(data_dir, &source.name)
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    if !path.exists() {
        return CachedIndexInfo {
            repo_name: source.name.clone(),
            cache_path: path,
            synced_at_unix: synced_at,
            stale: true,
            package_count: 0,
            error: Some("Index not synced yet".into()),
        };
    }

    match load_cached_index(data_dir, &source.name) {
        Ok(idx) => {
            let ttl = if idx.repository.ttl_seconds == 0 {
                DEFAULT_INDEX_TTL_SECS
            } else {
                idx.repository.ttl_seconds
            };
            let stale = synced_at.is_none_or(|t| now_unix().saturating_sub(t) > ttl);
            CachedIndexInfo {
                repo_name: source.name.clone(),
                cache_path: path,
                synced_at_unix: synced_at,
                stale,
                package_count: idx.packages.len(),
                error: None,
            }
        }
        Err(e) => CachedIndexInfo {
            repo_name: source.name.clone(),
            cache_path: path,
            synced_at_unix: synced_at,
            stale: true,
            package_count: 0,
            error: Some(e),
        },
    }
}

/// Resolve the best compatible package across enabled repositories ordered by priority.
pub fn resolve_from_indexes(
    data_dir: &Path,
    sources: &[RepositorySourceConfig],
    package_name: &str,
    target_os: &str,
    target_arch: &str,
    version_req: Option<&VersionReq>,
    opm_version: Option<&str>,
) -> Result<ResolvedIndexPackage, String> {
    let mut ordered: Vec<&RepositorySourceConfig> = sources.iter().filter(|s| s.enabled).collect();
    ordered.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.name.cmp(&b.name))
    });

    let host_opm = opm_version.and_then(|v| Version::parse(v).ok());

    for src in ordered {
        let Ok(index) = load_cached_index(data_dir, &src.name) else {
            continue;
        };
        let Some(pkg) = index.packages.iter().find(|p| p.name == package_name) else {
            continue;
        };

        let mut compatible_versions: Vec<(&IndexPackageVersion, &IndexArtifact, Version)> =
            Vec::new();
        for ver in &pkg.versions {
            if ver.yanked {
                continue;
            }
            let Ok(parsed_ver) = Version::parse(&ver.version) else {
                continue;
            };
            if let Some(req) = version_req {
                if !req.matches(&parsed_ver) {
                    continue;
                }
            }
            if let Some(art) = ver.artifacts.iter().find(|a| {
                a.os == target_os
                    && a.arch == target_arch
                    && match (&a.compatible_opm, &host_opm) {
                        (Some(r), Some(hv)) => {
                            VersionReq::parse(r).is_ok_and(|req| req.matches(hv))
                        }
                        _ => true,
                    }
            }) {
                compatible_versions.push((ver, art, parsed_ver));
            }
        }

        compatible_versions.sort_by(|a, b| b.2.cmp(&a.2));
        if let Some((ver, art, _)) = compatible_versions.first() {
            return Ok(ResolvedIndexPackage {
                repo_name: src.name.clone(),
                repo_priority: src.priority,
                repo_trust: if src.kind.is_empty() {
                    "custom".into()
                } else {
                    src.kind.clone()
                },
                package: pkg.clone(),
                version: (*ver).clone(),
                artifact: (*art).clone(),
            });
        }
    }

    Err(format!(
        "Package '{package_name}' not found (or no compatible {target_os}-{target_arch} artifact) in enabled repositories."
    ))
}

/// Ordered installation step produced by transitive repository dependency resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRepoInstall {
    pub resolved: ResolvedIndexPackage,
    pub explicit: bool,
}

/// Available upgrade discovered by comparing installed OPM packages against cached indexes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRepoUpgrade {
    pub name: String,
    pub installed_version: String,
    pub available_version: String,
    pub repo_name: String,
    pub repo_priority: u32,
}

/// Resolve a package and its transitive runtime dependencies from enabled cached indexes
/// in topological install order (dependencies before dependents), rejecting dependency cycles
/// and incompatible already-installed versions.
pub fn resolve_install_plan_from_indexes(
    data_dir: &Path,
    sources: &[RepositorySourceConfig],
    package_name: &str,
    version_req: Option<&VersionReq>,
    installed: &BTreeMap<String, Version>,
    target_os: &str,
    target_arch: &str,
    opm_version: Option<&str>,
) -> Result<Vec<PlannedRepoInstall>, String> {
    fn visit(
        data_dir: &Path,
        sources: &[RepositorySourceConfig],
        name: &str,
        req: Option<&VersionReq>,
        explicit: bool,
        installed: &BTreeMap<String, Version>,
        target_os: &str,
        target_arch: &str,
        opm_version: Option<&str>,
        visiting: &mut Vec<String>,
        visited: &mut BTreeSet<String>,
        plan: &mut Vec<PlannedRepoInstall>,
    ) -> Result<(), String> {
        if visited.contains(name) {
            return Ok(());
        }
        if let Some(pos) = visiting.iter().position(|n| n == name) {
            let mut cycle = visiting[pos..].to_vec();
            cycle.push(name.to_string());
            return Err(format!(
                "Circular dependency detected: {}",
                cycle.join(" -> ")
            ));
        }

        // Already satisfied by an installed package when resolving a dependency.
        if !explicit {
            if let Some(installed_ver) = installed.get(name) {
                match req {
                    Some(r) if r.matches(installed_ver) => {
                        visited.insert(name.to_string());
                        return Ok(());
                    }
                    None => {
                        visited.insert(name.to_string());
                        return Ok(());
                    }
                    Some(r) => {
                        return Err(format!(
                            "Dependency conflict for '{name}': installed {installed_ver} does not satisfy {r}"
                        ));
                    }
                }
            }
        }

        let resolved = resolve_from_indexes(
            data_dir,
            sources,
            name,
            target_os,
            target_arch,
            req,
            opm_version,
        )?;

        visiting.push(name.to_string());
        for (dep_name, dep_req_str) in &resolved.version.runtime_dependencies {
            let dep_req = VersionReq::parse(dep_req_str).map_err(|_| {
                format!(
                    "Invalid dependency requirement '{dep_req_str}' for '{dep_name}' in '{name}'"
                )
            })?;
            visit(
                data_dir,
                sources,
                dep_name,
                Some(&dep_req),
                false,
                installed,
                target_os,
                target_arch,
                opm_version,
                visiting,
                visited,
                plan,
            )?;
        }
        visiting.pop();
        visited.insert(name.to_string());
        plan.push(PlannedRepoInstall { resolved, explicit });
        Ok(())
    }

    let mut visiting = Vec::new();
    let mut visited = BTreeSet::new();
    let mut plan = Vec::new();
    visit(
        data_dir,
        sources,
        package_name,
        version_req,
        true,
        installed,
        target_os,
        target_arch,
        opm_version,
        &mut visiting,
        &mut visited,
        &mut plan,
    )?;
    Ok(plan)
}

/// Compare installed OPM packages against enabled cached repository indexes and return
/// all compatible upgrades (strictly newer semantic versions, never downgrades).
pub fn find_available_upgrades(
    data_dir: &Path,
    sources: &[RepositorySourceConfig],
    installed: &BTreeMap<String, Version>,
    target_os: &str,
    target_arch: &str,
    opm_version: Option<&str>,
) -> Vec<AvailableRepoUpgrade> {
    let mut upgrades = Vec::new();
    for (name, installed_ver) in installed {
        let Ok(resolved) = resolve_from_indexes(
            data_dir,
            sources,
            name,
            target_os,
            target_arch,
            None,
            opm_version,
        ) else {
            continue;
        };
        let Ok(candidate_ver) = Version::parse(&resolved.version.version) else {
            continue;
        };
        if candidate_ver > *installed_ver {
            upgrades.push(AvailableRepoUpgrade {
                name: name.clone(),
                installed_version: installed_ver.to_string(),
                available_version: candidate_ver.to_string(),
                repo_name: resolved.repo_name,
                repo_priority: resolved.repo_priority,
            });
        }
    }
    upgrades
}

/// Search across all enabled cached repository indexes.
pub fn search_indexes(
    data_dir: &Path,
    sources: &[RepositorySourceConfig],
    query: &str,
    target_os: &str,
    target_arch: &str,
) -> Vec<IndexSearchHit> {
    let q = query.trim().to_ascii_lowercase();
    let mut ordered: Vec<&RepositorySourceConfig> = sources.iter().filter(|s| s.enabled).collect();
    ordered.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut hits = Vec::new();
    for src in ordered {
        let Ok(index) = load_cached_index(data_dir, &src.name) else {
            continue;
        };
        for pkg in index.packages {
            let haystack = format!(
                "{} {}",
                pkg.name.to_ascii_lowercase(),
                pkg.description
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            );
            if !q.is_empty() && !haystack.contains(&q) {
                continue;
            }
            let Some(latest) = pkg.versions.iter().find(|v| !v.yanked) else {
                continue;
            };
            let art = latest
                .artifacts
                .iter()
                .find(|a| a.os == target_os && a.arch == target_arch);
            hits.push(IndexSearchHit {
                repo_name: src.name.clone(),
                priority: src.priority,
                name: pkg.name,
                latest_version: latest.version.clone(),
                description: pkg.description,
                compatible: art.is_some(),
                artifact_filename: art.map(|a| a.filename.clone()),
            });
        }
    }
    hits
}

fn validate_safe_name(name: &str, label: &str) -> Result<(), String> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    {
        return Err(format!("Invalid {label}: '{name}'"));
    }
    Ok(())
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_unix_string() -> String {
    format!("unix:{}", now_unix())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn sample_index(name: &str, version: &str, url: &str) -> RepositoryIndex {
        RepositoryIndex {
            format_version: 1,
            repository: IndexMetadata {
                name: name.into(),
                description: Some("Official OPM repository".into()),
                provider: "github".into(),
                url: "https://github.com/Reingl/OPM".into(),
                updated_at: "unix:1".into(),
                ttl_seconds: 3600,
                mirrors: Vec::new(),
            },
            packages: vec![IndexPackageEntry {
                name: "hello".into(),
                description: Some("Greeting tool".into()),
                homepage: None,
                license: Some("MIT".into()),
                repository: Some("Reingl/hello".into()),
                versions: vec![IndexPackageVersion {
                    version: version.into(),
                    yanked: false,
                    published_at: Some("unix:1".into()),
                    runtime_dependencies: BTreeMap::new(),
                    optional_dependencies: BTreeMap::new(),
                    build_dependencies: BTreeMap::new(),
                    required_assets: Vec::new(),
                    manifest_url: None,
                    manifest_sha256: None,
                    artifacts: vec![IndexArtifact {
                        os: "android".into(),
                        arch: "aarch64".into(),
                        filename: format!("hello-{version}-android-aarch64.tar.gz"),
                        url: url.into(),
                        sha256: "a".repeat(64),
                        size: 2048,
                        mirrors: Vec::new(),
                        compatible_opm: Some(">=0.1.0".into()),
                    }],
                }],
            }],
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d =
            std::env::temp_dir().join(format!("opm-repo-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn validates_index_and_rejects_insecure_urls_and_bad_hashes() {
        let good = sample_index(
            "official",
            "1.0.0",
            "https://github.com/Reingl/hello/releases/download/v1.0.0/hello.tar.gz",
        );
        let toml_str = good.to_toml().unwrap();
        let parsed = RepositoryIndex::from_toml(&toml_str).unwrap();
        assert_eq!(parsed.packages.len(), 1);

        let mut bad_url = good.clone();
        bad_url.packages[0].versions[0].artifacts[0].url =
            "http://evil.example/hello.tar.gz".into();
        assert!(bad_url.validate().is_err());

        let mut bad_sha = good;
        bad_sha.packages[0].versions[0].artifacts[0].sha256 = "short".into();
        assert!(bad_sha.validate().is_err());
    }

    #[test]
    fn prioritizes_higher_priority_repo_and_searches_indexes() {
        let data = temp_dir("prio");
        let official = sample_index(
            "official",
            "1.0.0",
            "https://github.com/Reingl/hello/releases/download/v1.0.0/hello.tar.gz",
        );
        let community = sample_index(
            "community",
            "2.0.0",
            "https://github.com/other/hello/releases/download/v2.0.0/hello.tar.gz",
        );
        save_cached_index(&data, "official", &official).unwrap();
        save_cached_index(&data, "community", &community).unwrap();

        let sources = vec![
            RepositorySourceConfig {
                name: "community".into(),
                url: "https://github.com/other/index".into(),
                kind: "custom".into(),
                priority: 10,
                enabled: true,
                mirrors: Vec::new(),
            },
            RepositorySourceConfig {
                name: "official".into(),
                url: "https://github.com/Reingl/OPM".into(),
                kind: "official".into(),
                priority: 100,
                enabled: true,
                mirrors: Vec::new(),
            },
        ];

        let resolved = resolve_from_indexes(
            &data,
            &sources,
            "hello",
            "android",
            "aarch64",
            None,
            Some("0.1.12"),
        )
        .unwrap();
        assert_eq!(resolved.repo_name, "official");
        assert_eq!(resolved.version.version, "1.0.0");

        let hits = search_indexes(&data, &sources, "greet", "android", "aarch64");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].repo_name, "official");
        assert!(hits[0].compatible);

        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn fetches_index_with_mirror_fallback() {
        let valid_toml = sample_index(
            "official",
            "1.1.0",
            "https://github.com/Reingl/hello/releases/download/v1.1.0/hello.tar.gz",
        )
        .to_toml()
        .unwrap();

        let fail_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fail_addr = fail_listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = fail_listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });

        let ok_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ok_addr = ok_listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = ok_listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{valid_toml}",
                    valid_toml.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let src = RepositorySourceConfig {
            name: "official".into(),
            url: format!("http://{fail_addr}/opm-index.toml"),
            kind: "official".into(),
            priority: 100,
            enabled: true,
            mirrors: vec![format!("http://{ok_addr}/opm-index.toml")],
        };
        let client = Client::builder().build().unwrap();
        let idx = fetch_index_with_client(&client, &src, |_| Ok(())).unwrap();
        assert_eq!(idx.packages[0].versions[0].version, "1.1.0");
    }

    #[test]
    fn upserts_artifact_deterministically_for_publishing() {
        let mut idx = sample_index(
            "official",
            "0.1.12",
            "https://github.com/Reingl/OPM/releases/download/v0.1.12/opm.tar.gz",
        );
        idx.upsert_artifact(
            "opm",
            Some("Open Package Manager"),
            Some("MIT"),
            Some("Reingl/OPM"),
            "0.1.13",
            IndexArtifact {
                os: "linux".into(),
                arch: "x86_64".into(),
                filename: "opm-0.1.13-linux-x86_64.tar.gz".into(),
                url: "https://github.com/Reingl/OPM/releases/download/v0.1.13/opm-0.1.13-linux-x86_64.tar.gz".into(),
                sha256: "b".repeat(64),
                size: 12345,
                mirrors: Vec::new(),
                compatible_opm: None,
            },
            BTreeMap::new(),
            vec!["audio".into()],
        )
        .unwrap();
        assert!(idx.packages.iter().any(|p| p.name == "opm"));
    }

    #[test]
    fn resolves_transitive_deps_in_order_detects_cycles_and_finds_upgrades() {
        let data = temp_dir("deps");
        let make_pkg = |name: &str, ver: &str, deps: BTreeMap<String, String>| IndexPackageEntry {
            name: name.into(),
            description: None,
            homepage: None,
            license: Some("MIT".into()),
            repository: None,
            versions: vec![IndexPackageVersion {
                version: ver.into(),
                yanked: false,
                published_at: None,
                runtime_dependencies: deps,
                optional_dependencies: BTreeMap::new(),
                build_dependencies: BTreeMap::new(),
                required_assets: Vec::new(),
                manifest_url: None,
                manifest_sha256: None,
                artifacts: vec![IndexArtifact {
                    os: "android".into(),
                    arch: "aarch64".into(),
                    filename: format!("{name}-{ver}.tar.gz"),
                    url: format!(
                        "https://github.com/example/{name}/releases/download/v{ver}/{name}.tar.gz"
                    ),
                    sha256: "c".repeat(64),
                    size: 512,
                    mirrors: Vec::new(),
                    compatible_opm: None,
                }],
            }],
        };

        let idx = RepositoryIndex {
            format_version: 1,
            repository: IndexMetadata {
                name: "official".into(),
                description: None,
                provider: "github".into(),
                url: "https://github.com/Reingl/OPM".into(),
                updated_at: "unix:1".into(),
                ttl_seconds: 3600,
                mirrors: Vec::new(),
            },
            packages: vec![
                make_pkg(
                    "app",
                    "1.2.0",
                    BTreeMap::from([("mid".into(), "^1.0".into())]),
                ),
                make_pkg(
                    "mid",
                    "1.0.0",
                    BTreeMap::from([("base".into(), "^1.0".into())]),
                ),
                make_pkg("base", "1.1.0", BTreeMap::new()),
                make_pkg(
                    "cyc-a",
                    "1.0.0",
                    BTreeMap::from([("cyc-b".into(), "^1.0".into())]),
                ),
                make_pkg(
                    "cyc-b",
                    "1.0.0",
                    BTreeMap::from([("cyc-a".into(), "^1.0".into())]),
                ),
            ],
        };
        save_cached_index(&data, "official", &idx).unwrap();
        let sources = vec![RepositorySourceConfig {
            name: "official".into(),
            url: "https://github.com/Reingl/OPM".into(),
            kind: "official".into(),
            priority: 100,
            enabled: true,
            mirrors: Vec::new(),
        }];

        let plan = resolve_install_plan_from_indexes(
            &data,
            &sources,
            "app",
            None,
            &BTreeMap::new(),
            "android",
            "aarch64",
            Some("0.1.13"),
        )
        .unwrap();
        let names: Vec<&str> = plan
            .iter()
            .map(|s| s.resolved.package.name.as_str())
            .collect();
        assert_eq!(names, vec!["base", "mid", "app"]);
        assert!(!plan[0].explicit && !plan[1].explicit && plan[2].explicit);

        // Cycle must be rejected cleanly
        let err = resolve_install_plan_from_indexes(
            &data,
            &sources,
            "cyc-a",
            None,
            &BTreeMap::new(),
            "android",
            "aarch64",
            Some("0.1.13"),
        )
        .unwrap_err();
        assert!(err.contains("Circular dependency"));

        // Upgrade detection returns strictly newer versions
        let installed = BTreeMap::from([
            ("app".into(), Version::parse("1.0.0").unwrap()),
            ("mid".into(), Version::parse("1.0.0").unwrap()),
        ]);
        let upgrades =
            find_available_upgrades(&data, &sources, &installed, "android", "aarch64", None);
        assert_eq!(upgrades.len(), 1);
        assert_eq!(upgrades[0].name, "app");
        assert_eq!(upgrades[0].available_version, "1.2.0");

        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn rejects_unsafe_repository_names_across_cache_and_inspect() {
        let data = temp_dir("unsafe-repo-name");
        let idx = sample_index(
            "official",
            "1.0.0",
            "https://github.com/Reingl/OPM/releases/download/v1.0.0/opm.tar.gz",
        );

        for bad in [
            "",
            "../escape",
            "bad/name",
            "Upper",
            "has space",
            "..",
            ".hidden",
        ] {
            assert!(
                validate_repository_name(bad).is_err(),
                "expected err for {bad}"
            );
            assert!(cached_index_path_checked(&data, bad).is_err());
            assert!(cached_index_synced_path_checked(&data, bad).is_err());
            assert!(save_cached_index(&data, bad, &idx).is_err());
            assert!(load_cached_index(&data, bad).is_err());

            let src = RepositorySourceConfig {
                name: bad.into(),
                url: "https://github.com/Reingl/OPM".into(),
                kind: "custom".into(),
                priority: 10,
                enabled: true,
                mirrors: Vec::new(),
            };
            let info = inspect_cached_index(&data, &src);
            assert!(info.error.is_some(), "inspect should fail for {bad}");
            assert!(info.error.unwrap().contains("Invalid repository name"));
        }

        let _ = fs::remove_dir_all(data);
    }
}
